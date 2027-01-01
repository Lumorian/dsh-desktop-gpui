//! The complete run of a session: prompts, injected context, replies, calls
//! and compactions, with timing and usage. Chat shows what matters to read,
//! this view shows what happened.
use crate::{
    calls::{Calls, Status, number},
    timeline::{clip, s},
};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    ops::Range,
    sync::Arc,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    System,
    User,
    Context,
    Assistant,
    Tool,
    Compaction,
    Retry,
    Command,
}
impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "系统",
            Self::User => "用户",
            Self::Context => "上下文",
            Self::Assistant => "助手",
            Self::Tool => "工具",
            Self::Compaction => "压缩",
            Self::Retry => "重试",
            Self::Command => "指令",
        }
    }
    /// Text and background of the tag. The overview uses the text color.
    pub fn colors(self) -> (u32, u32) {
        match self {
            Self::System => (0x868e96, 0xf1f3f5),
            Self::User => (0x5b8def, 0xe9f0fe),
            Self::Context => (0x4caf7d, 0xe4f6ec),
            Self::Assistant => (0x8a6bb1, 0xf0e9f7),
            Self::Tool => (0xdb8a2e, 0xfdf1e3),
            Self::Compaction | Self::Retry | Self::Command => (0x64748b, 0xeef1f5),
        }
    }
    fn lane(self) -> u8 {
        match self {
            Self::Tool => 2,
            Self::Assistant | Self::Compaction | Self::Retry => 1,
            _ => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// Input tokens that no cache served.
    pub input: u64,
    pub output: u64,
    pub cached: u64,
    pub written: u64,
    pub reasoning: u64,
}

#[derive(Clone, Debug)]
pub struct Record {
    pub kind: Kind,
    pub seq: u64,
    pub turn: u64,
    pub step: u64,
    pub time: u64,
    pub text: String,
    pub detail: Arc<str>,
    pub call: Option<Arc<str>>,
    pub usage: Option<Usage>,
    pub first_token: Option<u64>,
    pub model: String,
    pub failed: bool,
}

fn texts(content: &Value) -> String {
    content
        .as_array()
        .into_iter()
        .flatten()
        .map(|block| match s(&block["type"]) {
            "text" | "reasoning" => s(&block["text"]).to_owned(),
            "image" | "file" => format!("[{}]", s(&block["attachment"]["name"])),
            _ => String::new(),
        })
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}
fn first_token(stream: &Value) -> Option<u64> {
    stream.as_array()?.iter().find_map(|part| {
        if s(&part["type"]).ends_with("-chunks") {
            return part["time0"].as_u64();
        }
        let delta = s(&part["chunk"]["type"]).ends_with("-delta");
        delta.then(|| part["time"].as_u64()).flatten()
    })
}

impl Record {
    pub fn read(e: &Value) -> Option<Self> {
        let d = &e["data"];
        let mut record = Self {
            kind: Kind::Context,
            seq: number(&e["seq"]),
            turn: number(&d["turn"]),
            step: number(&d["step"]),
            time: number(&e["time"]),
            text: String::new(),
            detail: "".into(),
            call: None,
            usage: None,
            first_token: None,
            model: String::new(),
            failed: false,
        };
        let mut label = "";
        let detail = match s(&e["type"]) {
            "system/message" => {
                record.kind = Kind::System;
                texts(&d["message"]["content"])
            }
            "developer/message" => {
                record.kind = Kind::System;
                texts(&d["message"]["content"])
            }
            "user/message" => {
                let kind = s(&d["source"]["kind"]);
                if matches!(kind, "user" | "" | "retry" | "user-question-reply") {
                    record.kind = Kind::User;
                } else {
                    label = kind;
                }
                texts(&d["content"])
            }
            "assistant/message" => {
                let message = &d["message"];
                record.kind = Kind::Assistant;
                record.model = s(&message["source"]["model"]).into();
                record.first_token = first_token(&d["stream"]);
                record.failed = d["interrupted"] == true;
                let usage = &d["usage"];
                record.usage = usage.is_object().then(|| Usage {
                    input: number(&usage["inputTokens"]),
                    output: number(&usage["outputTokens"]),
                    cached: number(&usage["cacheReadTokens"]),
                    written: number(&usage["cacheWriteTokens"]),
                    reasoning: number(&usage["reasoningTokens"]),
                });
                texts(&message["content"])
            }
            "tool/call" => {
                record.kind = Kind::Tool;
                record.call = Some(d["callId"].as_str()?.into());
                String::new()
            }
            "tool/result" => {
                record.kind = Kind::Tool;
                let id = &d["message"]["toolCallId"];
                record.call = Some(id.as_str()?.into());
                String::new()
            }
            "tool/ptc-dispatch-start" | "tool/ptc-dispatch" => {
                record.kind = Kind::Tool;
                record.call = Some(d["subCallId"].as_str()?.into());
                String::new()
            }
            "compaction/summary" => {
                record.kind = Kind::Compaction;
                texts(&d["summary"])
            }
            "compaction/end" if d["error"].is_string() => {
                record.kind = Kind::Compaction;
                record.failed = true;
                s(&d["error"]).into()
            }
            "llm/retry" => {
                record.kind = Kind::Retry;
                record.failed = true;
                let message = d["failure"]["message"]
                    .as_str()
                    .or_else(|| d["message"].as_str());
                message.unwrap_or("模型请求失败，等待重试").into()
            }
            "command/run" => {
                record.kind = Kind::Command;
                format!("/{}{}", s(&d["name"]), s(&d["args"]))
            }
            "turn/end" => {
                let error = d.pointer("/reason/error")?;
                record.kind = Kind::Retry;
                record.failed = true;
                let message = error["message"].as_str().map(str::to_owned);
                message.unwrap_or_else(|| error.to_string())
            }
            _ => return None,
        };
        let shown = detail
            .trim_start()
            .strip_prefix("<system-reminder>")
            .unwrap_or(&detail);
        record.text = clip(shown, 240);
        if !label.is_empty() {
            record.text = format!("{label} · {}", record.text);
        }
        if record.kind == Kind::Assistant && record.text.is_empty() {
            record.text = "（仅工具调用）".into();
        }
        record.detail = detail.into();
        Some(record)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    Turn(u64),
    Record { index: usize, depth: u8 },
}

/// One bar of the overview, in fractions of its width.
#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub index: usize,
    pub range: Range<f32>,
    /// End of the wait for the first token.
    pub token: Option<f32>,
    pub lane: u8,
}

#[derive(Default, Clone, Debug, PartialEq)]
pub struct Filter {
    pub query: String,
    pub folded: HashSet<u64>,
    pub hide_calls: bool,
    pub hide_nested: bool,
}

#[derive(Default, Debug)]
pub struct Trace {
    pub records: VecDeque<Record>,
    /// What the model knew about each tool, from which record on.
    schemas: HashMap<String, Vec<(u64, Arc<str>)>>,
    steps: HashMap<(u64, u64), u64>,
    calls: HashSet<Arc<str>>,
    /// Counts changes, so a view knows when its rows are out of date.
    pub version: u64,
    turn: u64,
}
impl Trace {
    /// Follow the turns of the session. User input and context do not name
    /// theirs, also at the start of a page.
    pub fn enter(&mut self, turn: u64, starts: bool) {
        if self.turn == 0 {
            self.version += 1;
            let before = turn - u64::from(starts);
            for record in self.records.iter_mut().filter(|record| record.turn == 0) {
                record.turn = before;
            }
        }
        self.turn = turn;
    }
    pub fn step(&mut self, turn: u64, step: u64, time: Option<u64>) {
        if let Some(time) = time {
            self.steps.insert((turn, step), time);
        }
    }
    pub fn push(&mut self, mut record: Record) {
        self.version += 1;
        if let Some(call) = &record.call
            && !self.calls.insert(call.clone())
        {
            return;
        }
        if record.turn == 0 {
            record.turn = self.turn;
        }
        self.records.push_back(record);
    }
    pub fn prepend(&mut self, mut older: Self) {
        self.version += 1;
        // A page of nothing but user input learns its turn from the other.
        if older.turn == 0 {
            older.enter(self.records.front().map_or(0, |next| next.turn), false);
        } else if self.turn == 0 {
            self.enter(older.turn, false);
        }
        self.records.retain(|record| {
            let call = record.call.as_ref();
            call.is_none_or(|call| !older.calls.contains(call))
        });
        for record in older.records.into_iter().rev() {
            self.records.push_front(record);
        }
        for (tool, known) in older.schemas {
            let newer = self.schemas.insert(tool.clone(), known);
            for (seq, schema) in newer.into_iter().flatten() {
                self.define(tool.clone(), seq, schema);
            }
        }
        self.steps.extend(older.steps);
        self.calls.extend(older.calls);
    }
    /// The tools of a request. A plugin can change them during a session.
    pub fn define(&mut self, tool: String, seq: u64, schema: Arc<str>) {
        let known = self.schemas.entry(tool).or_default();
        if known.last().is_none_or(|(_, last)| *last != schema) {
            known.push((seq, schema));
        }
    }
    /// The schema that was in effect at a record.
    pub fn schema(&self, tool: &str, seq: u64) -> Option<&Arc<str>> {
        let known = self.schemas.get(tool)?;
        let next = known.partition_point(|(from, _)| *from <= seq);
        Some(&known[next.checked_sub(1)?].1)
    }
    pub fn position(&self, seq: u64) -> Option<usize> {
        let index = self.records.partition_point(|record| record.seq < seq);
        (self.records.get(index)?.seq == seq).then_some(index)
    }
    /// When the work of a record started and ended, in epoch milliseconds.
    pub fn period(&self, record: &Record, calls: &Calls) -> (u64, Option<u64>) {
        match record.kind {
            Kind::Tool => {
                let call = record.call.as_ref().and_then(|id| calls.get(id));
                let start = call.and_then(|call| call.started).unwrap_or(record.time);
                (start, call.and_then(|call| call.ended))
            }
            Kind::Assistant => {
                let start = self.steps.get(&(record.turn, record.step));
                let start = start.copied().or(record.first_token).unwrap_or(record.time);
                (start.min(record.time), Some(record.time))
            }
            _ => (record.time, Some(record.time)),
        }
    }
    pub fn failed(&self, record: &Record, calls: &Calls) -> bool {
        record.failed
            || record
                .call
                .as_ref()
                .and_then(|id| calls.get(id))
                .is_some_and(|call| matches!(call.status, Status::Failed | Status::Interrupted))
    }
    /// Rows of the ledger. Nested calls follow the call that made them.
    pub fn entries(&self, calls: &Calls, filter: &Filter) -> Vec<Entry> {
        let query = filter.query.trim().to_lowercase();
        let matches =
            |record: &Record| {
                if query.is_empty() {
                    return true;
                }
                let call = record.call.as_ref().and_then(|id| calls.get(id));
                [record.detail.as_ref(), record.text.as_str()]
                    .into_iter()
                    .chain(call.into_iter().flat_map(|call| {
                        [call.name.as_str(), call.raw.as_ref(), call.output.as_ref()]
                    }))
                    .any(|text| contains(text, &query))
            };
        let positions: HashMap<_, _> = self
            .records
            .iter()
            .enumerate()
            .filter_map(|(i, record)| Some((record.call.clone()?, i)))
            .collect();
        let mut out = Vec::new();
        let mut turn = None;
        for (index, record) in self.records.iter().enumerate() {
            let call = record.call.as_ref().and_then(|id| calls.get(id));
            // Drawn below its parent, unless that is on an older page.
            if call
                .and_then(|call| call.parent.as_ref())
                .is_some_and(|parent| positions.contains_key(parent))
            {
                continue;
            }
            let mut rows = Vec::new();
            let mut open = vec![(index, 0_u8)];
            while let Some((index, depth)) = open.pop() {
                let record = &self.records[index];
                let hidden = query.is_empty()
                    && record.kind == Kind::Tool
                    && (filter.hide_calls || (filter.hide_nested && depth > 0));
                if !hidden && matches(record) {
                    rows.push(Entry::Record { index, depth });
                }
                if depth < 16
                    && let Some(call) = record.call.as_ref().and_then(|id| calls.get(id))
                {
                    let nested = call.children.iter().rev();
                    open.extend(nested.filter_map(|id| Some((*positions.get(id)?, depth + 1))));
                }
            }
            if rows.is_empty() {
                continue;
            }
            if turn != Some(record.turn) {
                turn = Some(record.turn);
                out.push(Entry::Turn(record.turn));
            }
            if query.is_empty() && filter.folded.contains(&record.turn) {
                continue;
            }
            out.extend(rows);
        }
        out
    }
    /// Bars of the overview. Equal widths show the order of work, recorded
    /// time shows where it went. Idle gaps between turns are cut out.
    pub fn spans(&self, calls: &Calls, by_time: bool) -> Vec<Span> {
        let count = self.records.len();
        if !by_time {
            let width = 1. / count.max(1) as f32;
            return self
                .records
                .iter()
                .enumerate()
                .map(|(index, record)| {
                    let start = index as f32 * width;
                    let (from, to) = self.period(record, calls);
                    let token = record.first_token.zip(to).and_then(|(token, to)| {
                        let whole = to.checked_sub(from).filter(|whole| *whole > 0)?;
                        Some(
                            start
                                + width * token.saturating_sub(from).min(whole) as f32
                                    / whole as f32,
                        )
                    });
                    Span {
                        index,
                        range: start..start + width,
                        token,
                        lane: record.kind.lane(),
                    }
                })
                .collect();
        }
        let mut order: Vec<_> = (0..count)
            .map(|index| {
                let (start, end) = self.period(&self.records[index], calls);
                (start, end.unwrap_or(start), index)
            })
            .collect();
        order.sort_unstable();
        let (mut covered, mut idle) = (order.first().map_or(0, |first| first.0), 0);
        let first = covered;
        let mut placed: Vec<_> = order
            .into_iter()
            .map(|(start, end, index)| {
                idle += start.saturating_sub(covered);
                covered = covered.max(end);
                (index, start - first - idle, end - first - idle, idle)
            })
            .collect();
        let whole = placed.iter().map(|span| span.2).max().unwrap_or(0).max(1) as f32;
        placed.sort_unstable();
        placed
            .into_iter()
            .map(|(index, start, end, idle)| {
                let record = &self.records[index];
                let token = record.first_token.map(|token| {
                    token.saturating_sub(first + idle).clamp(start, end) as f32 / whole
                });
                Span {
                    index,
                    range: start as f32 / whole..end as f32 / whole,
                    token,
                    lane: record.kind.lane(),
                }
            })
            .collect()
    }
    pub fn usage(&self) -> Usage {
        let mut total = Usage::default();
        for usage in self.records.iter().filter_map(|record| record.usage) {
            total.input += usage.input;
            total.output += usage.output;
            total.cached += usage.cached;
            total.written += usage.written;
            total.reasoning += usage.reasoning;
        }
        total
    }
}

/// Case-insensitive search without allocating a copy of a large output.
fn contains(text: &str, lowercase: &str) -> bool {
    if lowercase.is_ascii() {
        return text
            .as_bytes()
            .windows(lowercase.len())
            .any(|part| part.eq_ignore_ascii_case(lowercase.as_bytes()));
    }
    text.contains(lowercase) || text.to_lowercase().contains(lowercase)
}

pub fn millis(value: u64) -> String {
    match value {
        0..1000 => format!("{value} 毫秒"),
        1000..60_000 => format!("{:.1} 秒", value as f64 / 1000.),
        _ => format!("{} 分 {} 秒", value / 60_000, value / 1000 % 60),
    }
}
pub fn tokens(value: u64) -> String {
    match value {
        0..1000 => value.to_string(),
        1000..1_000_000 => format!("{:.1}K", value as f64 / 1e3),
        _ => format!("{:.2}M", value as f64 / 1e6),
    }
}
pub fn clock(time: u64, format: &str) -> String {
    jiff::Timestamp::from_millisecond(time as i64)
        .map(|time| {
            time.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime(format)
                .to_string()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeline::Timeline;
    use serde_json::json;
    fn session() -> Timeline {
        let mut seq = 0;
        let mut at = |time: u64, kind: &str, data: Value| {
            seq += 1;
            json!({"event":{"seq":seq,"time":time,"type":kind,"data":data}})
        };
        let call = |id: &str, name: &str| json!({"turn":1,"step":1,"callId":id,"name":name,"arguments":"{\"command\":\"LS\"}"});
        let result = |id: &str, failed: bool| json!({"turn":1,"step":1,"message":{"toolCallId":id,"isError":failed,"content":[{"type":"text","text":"Needle"}]}});
        let nested = |extra: Value| {
            let mut data = json!({"rootCallId":"a","parentCallId":"a","subCallId":"n","name":"read","arguments":{}});
            data.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            data
        };
        Timeline::read(&json!({"records":[
            at(1000, "turn/start", json!({"turn":1})),
            at(1000, "step/start", json!({"turn":1,"step":1})),
            at(1000, "system/message", json!({"turn":1,"step":1,"message":{"content":[{"type":"text","text":"你是助手"}]}})),
            at(1000, "user/message", json!({"content":[{"type":"text","text":"跑一下"}],"source":{"kind":"user"}})),
            at(1000, "user/message", json!({"content":[{"type":"text","text":"<system-reminder>\n目录"}],"source":{"kind":"runtime-context"}})),
            at(1400, "assistant/message", json!({"turn":1,"step":1,"message":{"source":{"model":"echo"},"content":[]},
                "usage":{"inputTokens":10,"outputTokens":4,"cacheReadTokens":6},
                "stream":[{"type":"chunk","time":1050,"chunk":{"type":"block-start"}},{"type":"tool-call-chunks","time0":1100}]})),
            at(1400, "tool/call", call("a", "run_code")),
            at(1420, "tool/ptc-dispatch-start", nested(json!({}))),
            at(1430, "tool/call", call("b", "bash")),
            at(1480, "tool/ptc-dispatch", nested(json!({"content":[],"isError":true}))),
            at(1500, "tool/result", result("a", false)),
            at(1600, "tool/result", result("b", false)),
            at(1600, "turn/end", json!({"turn":1})),
            at(9600, "turn/start", json!({"turn":2})),
            at(9600, "step/start", json!({"turn":2,"step":1})),
            at(9900, "assistant/message", json!({"turn":2,"step":1,"message":{"content":[{"type":"text","text":"完成"}]},"stream":[]})),
        ]}))
    }
    fn names(t: &Timeline, filter: &Filter) -> Vec<String> {
        t.trace
            .entries(&t.calls, filter)
            .iter()
            .map(|entry| match entry {
                Entry::Turn(turn) => format!("第{turn}轮"),
                Entry::Record { index, depth } => {
                    let record = &t.trace.records[*index];
                    let name = record.call.as_deref().unwrap_or(record.kind.label());
                    format!("{}{name}", "-".repeat(*depth as usize))
                }
            })
            .collect()
    }
    #[test]
    fn every_step_is_listed_with_nested_calls_below_their_parent() {
        let t = session();
        let all = names(&t, &Filter::default());
        assert_eq!(
            all,
            [
                "第1轮",
                "系统",
                "用户",
                "上下文",
                "助手",
                "a",
                "-n",
                "b",
                "第2轮",
                "助手"
            ]
        );
        assert_eq!(t.trace.records[2].text, "runtime-context · 目录");
        assert_eq!(t.trace.records[3].text, "（仅工具调用）");
        assert!(t.trace.failed(&t.trace.records[5], &t.calls));
        assert_eq!(
            t.trace.usage(),
            Usage {
                input: 10,
                output: 4,
                cached: 6,
                ..Usage::default()
            }
        );
    }
    #[test]
    fn folding_and_search() {
        let t = session();
        let fold = |turns: &[u64], calls, nested| Filter {
            folded: turns.iter().copied().collect(),
            hide_calls: calls,
            hide_nested: nested,
            ..Filter::default()
        };
        assert_eq!(
            names(&t, &fold(&[1], false, false)),
            ["第1轮", "第2轮", "助手"]
        );
        assert!(!names(&t, &fold(&[], true, false)).contains(&"b".into()));
        assert!(!names(&t, &fold(&[], false, true)).contains(&"-n".into()));
        let find = |query: &str| Filter {
            query: query.into(),
            folded: [1].into(),
            hide_calls: true,
            ..Filter::default()
        };
        assert_eq!(names(&t, &find("needle")), ["第1轮", "a", "b"]);
        assert_eq!(names(&t, &find("ls")), ["第1轮", "a", "b"]);
        assert_eq!(names(&t, &find("完成")), ["第2轮", "助手"]);
        assert!(names(&t, &find("没有")).is_empty());
    }
    #[test]
    fn overview_keeps_real_durations_and_drops_idle_time() {
        let t = session();
        let trace = &t.trace;
        let reply = &trace.records[3];
        assert_eq!(trace.period(reply, &t.calls), (1000, Some(1400)));
        let spans = trace.spans(&t.calls, true);
        assert_eq!(spans.len(), trace.records.len());
        // 600 ms of work in the first turn and 300 ms in the second one.
        let last = spans.last().unwrap();
        assert!(
            (last.range.start - 600. / 900.).abs() < 1e-3 && (last.range.end - 1.).abs() < 1e-3
        );
        assert!((spans[3].token.unwrap() - 100. / 900.).abs() < 1e-3);
        assert_eq!((spans[1].lane, spans[3].lane, spans[4].lane), (0, 1, 2));
        let equal = trace.spans(&t.calls, false);
        assert!((equal[4].range.start - 4. / equal.len() as f32).abs() < 1e-3);
        assert!(Trace::default().spans(&Calls::default(), true).is_empty());
    }
    #[test]
    fn a_call_keeps_the_schema_that_it_was_made_with() {
        let header = |seq: u64, version: u64| {
            json!({"event":{"seq":seq,"type":"request/header","data":{"header":{"tools":[
                {"name":"bash","version":version}]}}}})
        };
        let page = |records: Value| Timeline::read(&json!({"records":records}));
        let mut t = page(json!([header(20, 2), header(30, 2), header(40, 3)]));
        let version = |t: &Timeline, seq: u64| {
            let schema = t.trace.schema("bash", seq)?;
            serde_json::from_str::<Value>(schema).unwrap()["version"].as_u64()
        };
        assert_eq!(version(&t, 19), None, "it is on an older page");
        assert_eq!((version(&t, 25), version(&t, 41)), (Some(2), Some(3)));
        t.prepend(page(json!([header(1, 1), header(10, 2)])));
        let all = [0, 5, 15, 25, 41].map(|seq| version(&t, seq));
        assert_eq!(all, [None, Some(1), Some(2), Some(2), Some(3)]);
        assert_eq!(version(&t, 99), Some(3));
    }
    #[test]
    fn older_pages_replace_orphaned_results() {
        let mut newer = Timeline::read(&json!({"records":[
            {"event":{"seq":9,"time":9,"type":"tool/result","data":{"turn":1,"message":{"toolCallId":"a","content":[]}}}},
        ]}));
        newer.prepend(Timeline::read(&json!({"records":[
            {"event":{"seq":5,"time":5,"type":"tool/call","data":{"turn":1,"callId":"a","name":"bash","arguments":"{}"}}},
        ]})));
        let trace = &newer.trace;
        assert_eq!(trace.records.len(), 1);
        assert_eq!(trace.position(5), Some(0));
        assert_eq!(trace.position(9), None);
        assert_eq!(trace.period(&trace.records[0], &newer.calls), (5, Some(9)));
    }
}
