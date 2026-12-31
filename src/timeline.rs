//! Keep raw wire records (in particular, repeated LLM streams) out of the view.
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::Arc;

pub const PAGE: usize = 32;
const BLOCK: usize = 2048;
const LINES: usize = 32;

pub fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    Thinking,
    Tool,
    Error,
    Note,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub role: Role,
    pub label: String,
    pub body: String,
    pub detail: Option<Arc<str>>,
}

impl Row {
    fn new(role: Role, label: &str, body: &str) -> Self {
        Self {
            role,
            label: label.into(),
            body: body.into(),
            detail: None,
        }
    }
}

// No row can force shaping a complete file or thousands of blank lines.
fn split_point(text: &str) -> usize {
    let mut end = text.floor_char_boundary(BLOCK.min(text.len()));
    if let Some((i, _)) = text[..end].match_indices('\n').nth(LINES - 1) {
        end = i + 1;
    } else if end < text.len()
        && let Some(i) = text[..end].rfind(['\n', ' '])
        && i > BLOCK / 2
    {
        end = i + 1;
    }
    end
}

fn blocks(mut text: &str, role: Role, mut label: &str, rows: &mut Vec<Row>) {
    while !text.is_empty() {
        let n = split_point(text);
        rows.push(Row::new(role, label, &text[..n]));
        label = "";
        text = &text[n..];
    }
}

/// A folded tool result can be a whole file. Bound each expansion to a
/// handful of slices, and keep the underlying text shared with the transcript.
pub struct Detail {
    pub title: String,
    pub text: Arc<str>,
    offsets: Vec<usize>,
    pub ranges: Vec<std::ops::Range<usize>>,
}
impl Detail {
    pub fn new(title: String, text: Arc<str>) -> Self {
        let mut detail = Self {
            title,
            text,
            offsets: vec![0],
            ranges: Vec::new(),
        };
        detail.read();
        detail
    }
    pub fn page(&self) -> usize {
        self.offsets.len()
    }
    fn end(&self) -> usize {
        self.ranges.last().map_or(0, |r| r.end)
    }
    pub fn has_next(&self) -> bool {
        self.end() < self.text.len()
    }
    pub fn advance(&mut self, forward: bool) {
        if forward && self.has_next() {
            self.offsets.push(self.end());
        } else if !forward && self.page() > 1 {
            self.offsets.pop();
        } else {
            return;
        }
        self.read();
    }
    fn read(&mut self) {
        self.ranges.clear();
        let mut start = *self.offsets.last().unwrap();
        while start < self.text.len() && self.ranges.len() < 16 {
            let end = start + split_point(&self.text[start..]);
            self.ranges.push(start..end);
            start = end;
        }
    }
}

fn fold(rows: &mut Vec<Row>, role: Role, label: &str, text: String) {
    let n = text.lines().next().unwrap_or("").len().min(180);
    let mut row = Row::new(role, label, &text[..text.floor_char_boundary(n)]);
    if row.body.len() < text.len() {
        row.detail = Some(text.into());
    }
    rows.push(row);
}

fn content(data: &Value, role: Role, label: &str, rows: &mut Vec<Row>) {
    let mut heading = label;
    for block in data["content"].as_array().into_iter().flatten() {
        match s(&block["type"]) {
            "text" => {
                blocks(s(&block["text"]), role, heading, rows);
                heading = "";
            }
            "reasoning" => fold(rows, Role::Thinking, "思考", s(&block["text"]).into()),
            "tool-call" => fold(
                rows,
                Role::Tool,
                &format!("调用  /  {}", s(&block["name"])),
                s(&block["arguments"]).to_owned(),
            ),
            "image" | "file" => {
                let name = block["attachment"]["name"]
                    .as_str()
                    .or_else(|| block["name"].as_str())
                    .unwrap_or(if block["type"] == "image" {
                        "图片"
                    } else {
                        "文件"
                    });
                rows.push(Row::new(Role::Note, "附件", name));
            }
            _ => (),
        }
    }
}

pub fn event_rows(e: &Value, rows: &mut Vec<Row>) {
    // Compaction writes replacement records for the model context. They
    // are not additional executions in the visible conversation.
    if e["surfaceOp"]["op"] == "replace"
        && matches!(
            s(&e["type"]),
            "tool/result" | "user/message" | "assistant/message"
        )
    {
        return;
    }
    let d = &e["data"];
    match s(&e["type"]) {
        "user/message"
            if matches!(s(&d["source"]["kind"]), "user" | "" | "user-question-reply") =>
        {
            content(d, Role::User, "你", rows)
        }
        "assistant/message" => content(&d["message"], Role::Assistant, "DeepSeek", rows),
        "tool/result" => {
            let m = &d["message"];
            let body = m["content"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|b| s(&b["text"]))
                .collect::<Vec<_>>()
                .join("\n");
            fold(rows, Role::Tool, "工具结果", body)
        }
        "turn/end" | "assistant/attempt" => {
            let error = d
                .pointer("/reason/error/message")
                .or(d.pointer("/outcome/error/message"))
                .or(d.pointer("/error/message"))
                .or(d.get("error"));
            if let Some(error) = error.filter(|v| !v.is_null()) {
                fold(
                    rows,
                    Role::Error,
                    "运行异常",
                    error
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| error.to_string()),
                );
            }
        }
        "compaction/summary" => fold(rows, Role::Note, "上下文摘要", s(&d["summary"]).into()),
        _ => (),
    }
}

#[derive(Default, Debug)]
pub struct Page {
    pub rows: Vec<Row>,
    pub before: Option<u64>,
    pub last: Option<u64>,
}
impl Page {
    pub fn read(v: &Value) -> Self {
        let mut page = Self::default();
        for record in v["records"].as_array().into_iter().flatten() {
            let e = &record["event"];
            if let Some(seq) = e["seq"].as_u64() {
                if page.last.is_some_and(|last| seq <= last) {
                    continue;
                }
                if page.last.is_none() && v["hasMore"] == true {
                    page.before = Some(seq);
                }
                page.last = Some(seq);
                event_rows(e, &mut page.rows);
            }
        }
        page
    }
}

#[derive(Default)]
pub struct Timeline {
    pub rows: VecDeque<Row>,
    pub before: Option<u64>,
    pub last: Option<u64>,
    live: usize,
}
impl Timeline {
    pub fn snapshot(value: &Value) -> Self {
        let page = Page::read(value);
        let mut result = Self {
            rows: page.rows.into(),
            before: page.before,
            last: page.last,
            live: 0,
        };
        for chunk in value["assistantStream"]["activeAttempt"]["stream"]
            .as_array()
            .into_iter()
            .flatten()
        {
            result.delta(chunk);
        }
        result
    }
    pub fn live_start(&self) -> usize {
        self.rows.len() - self.live
    }
    pub fn prepend(&mut self, page: Page) {
        self.before = page.before;
        for row in page.rows.into_iter().rev() {
            self.rows.push_front(row);
        }
    }
    pub fn commit(&mut self, rows: Vec<Row>) {
        // A user steer can arrive while the uncommitted assistant tail exists.
        if self.live == 0 || rows.is_empty() {
            self.rows.extend(rows);
            return;
        }
        let tail = self.rows.split_off(self.rows.len() - self.live);
        self.rows.extend(rows);
        self.rows.extend(tail);
    }
    pub fn copy_text(&self, index: usize) -> String {
        let Some(row) = self.rows.get(index) else {
            return String::new();
        };
        if let Some(text) = &row.detail {
            return text.to_string();
        }
        let mut combined = row.body.clone();
        for part in self.rows.range(index + 1..) {
            if !part.label.is_empty() || part.role != row.role {
                break;
            }
            combined.push_str(&part.body);
        }
        combined
    }
    // First row whose measured height is no longer valid, if any.
    pub fn finish(&mut self) -> Option<usize> {
        if self.live == 0 {
            return None;
        }
        let start = self.live_start();
        self.rows.truncate(start);
        self.live = 0;
        Some(start)
    }
    pub fn delta(&mut self, chunk: &Value) -> Option<usize> {
        let (role, label) = match s(&chunk["type"]) {
            "text-delta" => (Role::Assistant, "DeepSeek"),
            "reasoning-delta" => (Role::Thinking, "正在思考"),
            _ => return None,
        };
        let text = s(&chunk["text"]);
        if text.is_empty() {
            return None;
        }
        let mut tail = if self.live > 0 && self.rows.back().unwrap().role == role {
            self.live -= 1;
            self.rows.pop_back().unwrap()
        } else {
            Row::new(role, label, "")
        };
        let start = self.rows.len();
        tail.body.push_str(text);
        if tail.body.len() <= BLOCK && tail.body.lines().take(LINES + 1).count() <= LINES {
            self.rows.push_back(tail);
            self.live += 1;
        } else {
            let mut parts = vec![];
            blocks(&tail.body, role, &tail.label, &mut parts);
            self.live += parts.len();
            self.rows.extend(parts);
        }
        Some(start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn replacement_is_not_a_new_execution() {
        let original = json!({"type":"tool/result","seq":1,"surfaceOp":"append","data":{"message":{"content":[{"type":"text","text":"ok"}]}}});
        let mut replaced = original.clone();
        replaced["seq"] = json!(2);
        replaced["surfaceOp"] = json!({"op":"replace","startSeq":1,"endSeq":1});
        let page = Page::read(&json!({"records":[{"event":original},{"event":replaced}]}));
        assert_eq!(page.rows.len(), 1);
        assert_eq!(page.last, Some(2));
        let mut rows = vec![];
        event_rows(&replaced, &mut rows);
        assert!(rows.is_empty());
    }
    #[test]
    fn very_long_utf8_is_lossless() {
        let text = "中🙂a".repeat(20000) + &"\n".repeat(1000);
        let mut rows = vec![];
        blocks(&text, Role::User, "test", &mut rows);
        assert!(
            rows.iter()
                .all(|r| r.body.len() <= BLOCK && r.body.lines().count() <= LINES)
        );
        assert_eq!(
            text,
            rows.iter().map(|r| r.body.as_str()).collect::<String>()
        );
    }
    #[test]
    fn invalidation_starts_at_first_changed_row() {
        let mut t = Timeline::default();
        t.rows.push_back(Row::new(Role::User, "", "old"));
        assert_eq!(t.finish(), None);
        assert_eq!(t.delta(&json!({"type":"text-delta","text":""})), None);
        assert_eq!(t.delta(&json!({"type":"tool-start"})), None);
        let thought = json!({"type":"reasoning-delta","text":"推理"});
        assert_eq!(t.delta(&thought), Some(1));
        assert_eq!(t.delta(&thought), Some(1));
        assert_eq!(
            t.delta(&json!({"type":"text-delta","text":"a".repeat(BLOCK+1)})),
            Some(2)
        );
        assert_eq!(t.delta(&json!({"type":"text-delta","text":"b"})), Some(3));
        assert_eq!(t.finish(), Some(1));
        assert_eq!(t.finish(), None);
    }
    #[test]
    fn streaming_replaces_only_uncommitted_rows() {
        let mut t = Timeline::default();
        t.rows.push_back(Row::new(Role::User, "", "old"));
        for _ in 0..10000 {
            t.delta(&json!({"type":"text-delta","text":"回答"}));
        }
        assert!(t.rows.len() > 20);
        t.finish();
        assert_eq!(t.rows.len(), 1);
        assert_eq!(t.rows[0].body, "old");
    }
    #[test]
    fn live_turn_keeps_interleaved_user_input() {
        let mut t = Timeline::default();
        let long = "中文".repeat(3000);
        t.delta(&json!({"type":"text-delta","text":long}));
        t.commit(vec![Row::new(Role::User, "你", "more")]);
        assert_eq!(t.copy_text(1), long);
        t.finish();
        assert_eq!(t.copy_text(0), "more");
    }

    #[test]
    fn details_page_without_copying_the_entire_tool_log() {
        let text = "日志🦀\n".repeat(100000);
        let mut detail = Detail::new("Tool".into(), text.as_str().into());
        let mut recovered = String::new();
        loop {
            assert!(detail.ranges.len() <= 16);
            for r in &detail.ranges {
                recovered.push_str(&detail.text[r.clone()]);
            }
            if !detail.has_next() {
                break;
            }
            detail.advance(true);
        }
        assert_eq!(text, recovered);
        while detail.page() > 1 {
            detail.advance(false)
        }
        assert_eq!(detail.ranges[0].start, 0);
    }
    #[test]
    fn tool_result_collapses_without_losing_output() {
        let mut rows = Vec::new();
        let text = "命令结果🌍".repeat(10000);
        event_rows(
            &json!({"type":"tool/result","data":{"message":{"content":[{"type":"text","text":text}]}}}),
            &mut rows,
        );
        assert_eq!(rows.len(), 1);
        assert!(rows[0].body.len() <= 180);
        assert_eq!(rows[0].detail.as_deref(), Some(text.as_str()));
    }
    #[test]
    fn pagination_uses_log_seq_even_for_invisible_events() {
        let page = Page::read(&json!({"hasMore":true,"records":[
            {"event":{"seq":12,"type":"request/header"}},
            {"event":{"seq":13,"type":"assistant/message","data":{"message":{"content":[{"type":"text","text":"A"}]}}}},
            {"event":{"seq":13,"type":"assistant/message","data":{"message":{"content":[{"type":"text","text":"duplicate"}]}}}}
        ]}));
        assert_eq!(
            (page.before, page.last, page.rows.len()),
            (Some(12), Some(13), 1)
        );
    }
}
