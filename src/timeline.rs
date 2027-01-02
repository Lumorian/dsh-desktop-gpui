//! Keep raw wire records (in particular, repeated LLM streams) out of the view.
use crate::{
    calls::{Call, Calls, Picture, Status, number},
    highlight::Painter,
    markdown::{self, Block, Marker},
    sheet,
    trace::{Record, Trace},
};
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

pub const PAGE: usize = 32;
pub const BLOCK: usize = 2048;
pub const LINES: usize = 32;
/// Streamed text before this size is parsed again for each batch.
const OPEN_TEXT: usize = 16 * 1024;

pub fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
/// JSON that JavaScript or a model has written. A text that was cut can have
/// half an emoji there, as the number of a character that does not exist.
pub fn parse(text: &str) -> serde_json::Result<Value> {
    serde_json::from_str(text).or_else(|e| match without_halves(text) {
        Some(text) => serde_json::from_str(&text),
        None => Err(e),
    })
}
/// The same JSON with U+FFFD for each half, if there is one.
fn without_halves(text: &str) -> Option<String> {
    let unit = |at: usize| {
        let digits = text.get(at..)?.strip_prefix("\\u")?.get(..4)?;
        u16::from_str_radix(digits, 16).ok()
    };
    let (mut whole, mut from, mut at) = (String::new(), 0, 0);
    while let Some(next) = text.get(at..).and_then(|rest| rest.find('\\')) {
        at += next;
        at += match (unit(at), unit(at + 6)) {
            (Some(0xd800..=0xdbff), Some(0xdc00..=0xdfff)) => 12,
            (Some(0xd800..=0xdfff), _) => {
                whole += &text[from..at];
                whole += "\\ufffd";
                from = at + 6;
                6
            }
            // What is escaped can be another backslash.
            _ => 2,
        };
    }
    (from > 0).then(|| whole + &text[from..])
}
/// The first line, cut to a size that is cheap to shape.
pub fn clip(text: &str, bytes: usize) -> String {
    let line = text
        .trim_start()
        .lines()
        .next()
        .unwrap_or_default()
        .trim_end();
    if line.len() <= bytes {
        return line.into();
    }
    format!("{}…", &line[..line.floor_char_boundary(bytes)])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    Thinking,
    Tool,
    Error,
    Note,
    Turn,
}

/// What a row draws instead of its plain text.
#[derive(Clone, Debug, Default)]
pub enum Content {
    #[default]
    Plain,
    Markdown(Arc<Block>),
    Call(Arc<str>),
    Pictures(Arc<[Picture]>),
    /// The card that a reply offers, named by its message.
    Offer(Arc<str>),
}

#[derive(Clone, Debug)]
pub struct Row {
    pub role: Role,
    pub label: String,
    /// Source text. Joining the rows of one message returns all of it.
    pub body: String,
    pub detail: Option<Arc<str>>,
    pub content: Content,
    pub turn: u64,
}

impl Row {
    pub fn new(role: Role, label: &str, body: &str) -> Self {
        Self {
            role,
            label: label.into(),
            body: body.into(),
            detail: None,
            content: Content::Plain,
            turn: 0,
        }
    }
    fn call(id: &Arc<str>) -> Self {
        Self {
            content: Content::Call(id.clone()),
            ..Self::new(Role::Tool, "工具", "")
        }
    }
    /// Whether both rows look the same, apart from colors.
    fn same(&self, other: &Self) -> bool {
        (self.role, &self.label, &self.detail) == (other.role, &other.label, &other.detail)
            && match (&self.content, &other.content) {
                // The first row of a block carries the source of all of it,
                // which grows although the row does not.
                (Content::Markdown(a), Content::Markdown(b)) => a.same(b),
                (Content::Plain, Content::Plain) => self.body == other.body,
                _ => false,
            }
    }
    /// Steps on the way to a reply. dsh web folds them when the turn ends.
    pub fn is_step(&self) -> bool {
        matches!(self.role, Role::Thinking | Role::Tool)
    }
}

// No row can force shaping a complete file or thousands of blank lines.
pub fn split_point(text: &str) -> usize {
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

fn markdown_rows(text: &str, label: &str) -> Vec<Row> {
    markdown::parse(text)
        .into_iter()
        .enumerate()
        .map(|(i, (range, block))| Row {
            content: Content::Markdown(Arc::new(block)),
            ..Row::new(
                Role::Assistant,
                if i == 0 { label } else { "" },
                &text[range],
            )
        })
        .collect()
}

/// Color the code rows from `from` on. Rows before it already have theirs, and
/// `lines` are those that the first of them had.
fn color(
    rows: &mut [Row],
    painters: &mut Vec<Option<Painter>>,
    from: usize,
    mut lines: Option<markdown::Lines>,
) -> Option<markdown::Lines> {
    painters.truncate(from);
    let mut carry = from
        .checked_sub(1)
        .and_then(|i| painters.get(i).cloned().flatten());
    for row in &mut rows[from..] {
        // The other rows are new.
        let before = lines.take().filter(|_| painters.len() == from);
        if let Content::Markdown(block) = &mut row.content {
            lines = markdown::color_on(Arc::make_mut(block), &mut carry, before);
        } else {
            carry = None;
        }
        painters.push(carry.clone());
    }
    // Those of the last row, the only one that grows.
    lines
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

fn content(data: &Value, role: Role, label: &str, batch: &mut Batch) {
    let mut heading = label;
    let mut pictures = Vec::new();
    for block in data["content"].as_array().into_iter().flatten() {
        match s(&block["type"]) {
            "text" => {
                let text = s(&block["text"]);
                if role == Role::Assistant {
                    let mut rows = markdown_rows(text, heading);
                    color(&mut rows, &mut Vec::new(), 0, None);
                    batch.rows.extend(rows);
                } else {
                    blocks(text, role, heading, &mut batch.rows);
                }
                heading = "";
            }
            "reasoning" if !s(&block["text"]).trim().is_empty() => fold(
                &mut batch.rows,
                Role::Thinking,
                "思考",
                s(&block["text"]).trim().into(),
            ),
            "tool-call" => {
                if let Some(id) = block["id"].as_str() {
                    let call = Call::new(id, s(&block["name"]), s(&block["arguments"]), 0, 0);
                    batch.rows.push(Row::call(&call.id));
                    batch.calls.push(call);
                }
                // Text after a call starts a new paragraph group.
                heading = label;
            }
            "image" if Picture::read(block).is_some() => {
                pictures.extend(Picture::read(block));
            }
            "image" | "file" => {
                let name = block["attachment"]["name"]
                    .as_str()
                    .or_else(|| block["name"].as_str())
                    .unwrap_or(if block["type"] == "image" {
                        "图片"
                    } else {
                        "文件"
                    });
                batch.rows.push(Row::new(Role::Note, "附件", name));
            }
            _ => (),
        }
    }
    if !pictures.is_empty() {
        // Without a text, they are a message of their own.
        let mut row = Row::new(role, heading, "");
        row.content = Content::Pictures(pictures.into());
        batch.rows.push(row);
    }
}

fn text_blocks(v: &Value) -> String {
    match v.as_str() {
        Some(text) => text.into(),
        None => v
            .as_array()
            .into_iter()
            .flatten()
            .map(|block| s(&block["text"]))
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

/// What one record adds to the session. Built next to the JSON decoder.
#[derive(Default, Debug)]
pub struct Batch {
    pub rows: Vec<Row>,
    calls: Vec<Call>,
    /// Records that change a call without drawing a row.
    updates: Vec<Value>,
    record: Option<Record>,
    schemas: Vec<(String, Arc<str>)>,
    seq: u64,
    /// Changes what the model sees of the past, and nothing on screen.
    pub replacement: bool,
    turn: u64,
    step: u64,
    time: Option<u64>,
    edge: Edge,
}
#[derive(Default, Debug, PartialEq)]
enum Edge {
    #[default]
    None,
    Turn,
    Step,
    End {
        failed: bool,
    },
}

impl Batch {
    /// The call that ends with this record.
    pub fn result(&self) -> Option<Arc<str>> {
        let ended = self
            .calls
            .iter()
            .find(|call| call.status != Status::Running);
        ended.map(|call| call.id.clone())
    }
    pub fn read(e: &Value) -> Self {
        let d = &e["data"];
        let mut batch = Self {
            turn: number(&d["turn"]),
            step: number(&d["step"]),
            time: e["time"].as_u64(),
            seq: number(&e["seq"]),
            ..Self::default()
        };
        // Compaction writes replacement records for the model context. They
        // are not additional executions in the visible conversation.
        if e["surfaceOp"]["op"] == "replace"
            && matches!(
                s(&e["type"]),
                "tool/result" | "user/message" | "assistant/message"
            )
        {
            // They name the turn of the original, which is over.
            return Self {
                replacement: true,
                ..Self::default()
            };
        }
        batch.record = Record::read(e);
        match s(&e["type"]) {
            "turn/start" => batch.edge = Edge::Turn,
            "step/start" => batch.edge = Edge::Step,
            "user/message" if d["source"]["kind"] == "user-question-reply" => {
                let text = text_blocks(&d["content"]);
                let reply = parse(&text).unwrap_or_default();
                let sheet = sheet::questions(&reply, &text);
                blocks(sheet.copy.trim(), Role::User, "你", &mut batch.rows);
            }
            "user/message" if matches!(s(&d["source"]["kind"]), "user" | "") => {
                content(d, Role::User, "你", &mut batch);
            }
            "assistant/message" => {
                content(&d["message"], Role::Assistant, "DeepSeek", &mut batch);
                for call in &mut batch.calls {
                    (call.turn, call.step) = (batch.turn, batch.step);
                }
                let offers = |row: &&Row| matches!(&row.content, Content::Markdown(block) if block.is_card());
                let offers = batch.rows.iter().filter(offers).count();
                if let Some(id) = d["message"]["id"].as_str() {
                    // The Harness takes one card of a message. The others are
                    // only mentioned, under a name that it does not know.
                    let names = (0..offers).map(|i| match i {
                        0 => id.into(),
                        i => format!("{id}#{i}").into(),
                    });
                    batch.rows.extend(names.map(|id| Row {
                        content: Content::Offer(id),
                        ..Row::new(Role::Note, "推荐", "")
                    }));
                }
            }
            "tool/call" | "tool/result" => {
                if let Some(call) = Call::read(e) {
                    batch.rows.push(Row::call(&call.id));
                    batch.calls.push(call);
                }
            }
            "tool/ptc-dispatch-start" | "tool/ptc-dispatch" => batch.calls.extend(Call::read(e)),
            "approval/asked" | "approval/decided" => batch.updates.push(e.clone()),
            "request/header" => {
                for tool in d["header"]["tools"].as_array().into_iter().flatten() {
                    batch
                        .schemas
                        .push((s(&tool["name"]).into(), tool.to_string().into()));
                }
            }
            kind @ ("turn/end" | "assistant/attempt") => {
                let error = d
                    .pointer("/reason/error/message")
                    .or(d.pointer("/outcome/error/message"))
                    .or(d.pointer("/error/message"))
                    .or(d.get("error"))
                    .filter(|v| !v.is_null());
                if let Some(error) = error {
                    fold(
                        &mut batch.rows,
                        Role::Error,
                        "运行异常",
                        error
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| error.to_string()),
                    );
                }
                if kind == "turn/end" {
                    batch.edge = Edge::End {
                        failed: error.is_some(),
                    };
                }
            }
            "compaction/summary" => fold(
                &mut batch.rows,
                Role::Note,
                "上下文摘要",
                text_blocks(&d["summary"]),
            ),
            "command/run" => {
                let line = format!("/{}{}", s(&d["name"]), s(&d["args"]));
                fold(&mut batch.rows, Role::Note, "指令", line);
            }
            "command/done" if !s(&d["text"]).trim().is_empty() => {
                let (role, label) = if d["kind"] == "error" {
                    (Role::Error, "指令失败")
                } else {
                    (Role::Note, "指令结果")
                };
                fold(&mut batch.rows, role, label, s(&d["text"]).trim().into());
            }
            _ => (),
        }
        batch
    }
}

#[derive(Default, Debug, Clone)]
pub struct Turn {
    pub started: Option<u64>,
    pub ended: Option<u64>,
    pub failed: bool,
    pub steps: usize,
    /// Set when the user folds or unfolds the turn.
    pub open: Option<bool>,
    drawn: bool,
}
impl Turn {
    pub fn is_open(&self) -> bool {
        self.open.unwrap_or(self.ended.is_none())
    }
    pub fn millis(&self) -> Option<u64> {
        Some(self.ended?.saturating_sub(self.started?))
    }
}

#[derive(Debug)]
struct Stream {
    role: Role,
    text: String,
}

/// How the rest of an open reply continues the rows in front of it.
#[derive(Clone, Debug, Default)]
enum Rest {
    #[default]
    Block,
    /// Inside of a code block, which this line opened.
    Code(String),
    /// With this item of a list. The source can number all of them the same.
    Item(u64),
}
impl Rest {
    fn rows(&self, text: &str, label: &str) -> Vec<Row> {
        let mut rows = match self {
            // Parsed as if the code came right after its first line.
            Self::Code(line) => markdown_rows(&format!("{line}{text}"), label),
            _ => markdown_rows(text, label),
        };
        let mut blocks = rows.iter_mut().map_while(|row| match &mut row.content {
            Content::Markdown(block) => Some((&mut row.body, block)),
            _ => None,
        });
        match self {
            Self::Block => (),
            Self::Code(line) => {
                if let Some((body, block)) = blocks.next() {
                    body.drain(..line.len());
                    Arc::make_mut(block).continues();
                }
            }
            Self::Item(number) => {
                let mut first = None;
                for (_, block) in blocks.take_while(|(_, block)| block.indent > 0) {
                    if let (1, Some(Marker::Number(n))) = (block.indent, block.marker) {
                        let n = n - *first.get_or_insert(n) + number;
                        Arc::make_mut(block).marker = Some(Marker::Number(n));
                    }
                }
            }
        }
        rows
    }
}

/// Where the rest of an open reply starts, after rows that cannot change any
/// more. Without this, each batch would parse all of a long block again.
struct Cut {
    /// Rows and source bytes in front of it.
    rows: usize,
    bytes: usize,
    rest: Rest,
}
impl Cut {
    /// `rows` are all rows of `text`, the end of a reply, which continues what
    /// is in front of it.
    fn find(rows: &mut Vec<Row>, text: &str, before: &Rest) -> Option<Self> {
        let block = |row: &Row| match &row.content {
            Content::Markdown(block) => Some(block.clone()),
            _ => None,
        };
        // The last block of its own. An item of a list is as good.
        let open = rows.iter().rposition(|row| {
            block(row).is_some_and(|block| {
                let item = block.indent == 1 && block.marker.is_some();
                !row.body.is_empty()
                    && block.quote == 0
                    && (item || block.indent == 0 && block.marker.is_none())
            })
        })?;
        if open > 0 {
            return Some(Self {
                rows: open,
                bytes: rows[..open].iter().map(|row| row.body.len()).sum(),
                rest: match block(&rows[open])?.marker {
                    Some(Marker::Number(number)) => Rest::Item(number),
                    _ => Rest::Block,
                },
            });
        }
        let first = block(&rows[0])?;
        if first.plain_code().is_some() {
            return Self::code(rows, text, before);
        }
        // Tables and quotes are not that long, and need their beginning.
        let more = rows[1..].iter().any(|row| !row.body.is_empty());
        if more || !matches!(first.kind, markdown::Kind::Text(_)) {
            return None;
        }
        // A style that spans the cut shows when the reply is complete.
        let near = text.floor_char_boundary(text.len() - 2 * BLOCK);
        let bytes = text[..near].rfind([' ', '\n']).map_or(near, |at| at + 1);
        let label = std::mem::take(&mut rows[0].label);
        *rows = markdown_rows(&text[..bytes], &label);
        let done = rows.len();
        rows.extend(markdown_rows(&text[bytes..], ""));
        Some(Self {
            rows: done,
            bytes,
            rest: Rest::Block,
        })
    }
    fn code(rows: &mut [Row], text: &str, before: &Rest) -> Option<Self> {
        // The last two rows stay open. One of them is complete, and carries
        // the colors on to what comes next.
        let done = rows.len().checked_sub(2).filter(|done| *done > 0)?;
        let (line, mut bytes) = match before {
            Rest::Code(line) => (line.clone(), 0),
            _ => {
                let end = text.find('\n')? + 1;
                (text[..end].to_owned(), end)
            }
        };
        for row in &rows[..done] {
            let Content::Markdown(block) = &row.content else {
                return None;
            };
            // The code of an indented fence, for example, is not its source.
            let code = &block.plain_code()?.text;
            if !text[bytes..].starts_with(code.as_ref()) {
                return None;
            }
            bytes += code.len();
        }
        rows[0].body.truncate(bytes);
        rows[done].body = text[bytes..].into();
        Some(Self {
            rows: done,
            bytes,
            rest: Rest::Code(line),
        })
    }
}

/// The loaded part of a session. A history page has the same shape.
#[derive(Default, Debug)]
pub struct Timeline {
    pub rows: VecDeque<Row>,
    pub before: Option<u64>,
    pub last: Option<u64>,
    pub calls: Calls,
    pub turns: HashMap<u64, Turn>,
    pub trace: Trace,
    drawn: HashSet<Arc<str>>,
    turn: u64,
    // Rows of the reply that is not committed yet. The first `frozen` ones
    // are complete, the others are laid out again from `stream`.
    live: usize,
    frozen: usize,
    stream: Vec<Stream>,
    rest: Rest,
    painters: Vec<Option<Painter>>,
    /// The last live row, if it is code, with its complete lines.
    growing: Option<(usize, markdown::Lines)>,
    stale: bool,
}
pub type Page = Timeline;

/// How the measured list has to change after older rows arrived.
#[derive(Debug, Default, PartialEq)]
pub struct Prepended {
    /// Rows to drop first, in descending order. Their call or turn starts on
    /// the older page.
    pub removed: Vec<usize>,
    pub added: usize,
}

impl Timeline {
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
                page.commit(Batch::read(e));
            }
        }
        page
    }
    pub fn snapshot(value: &Value) -> Self {
        let mut result = Self::read(value);
        for chunk in value["assistantStream"]["activeAttempt"]["stream"]
            .as_array()
            .into_iter()
            .flatten()
        {
            result.delta(chunk);
        }
        result.settle();
        result
    }
    pub fn live_start(&self) -> usize {
        self.rows.len() - self.live
    }
    /// A user steer can arrive while the uncommitted assistant tail exists,
    /// so committed rows go in front of it.
    fn insert(&mut self, row: Row) {
        self.rows.insert(self.live_start(), row);
    }
    /// Draw the heading of the current turn once.
    fn head(&mut self) -> bool {
        if self.turn == 0 || self.turns.entry(self.turn).or_default().drawn {
            return false;
        }
        self.turns.get_mut(&self.turn).unwrap().drawn = true;
        let mut row = Row::new(Role::Turn, "", "");
        row.turn = self.turn;
        self.insert(row);
        true
    }
    /// Returns the first row whose measured height is no longer valid.
    pub fn commit(&mut self, batch: Batch) -> Option<usize> {
        let mut first = None;
        let mut touch = |at: usize| first = Some(first.map_or(at, |old: usize| old.min(at)));
        if batch.turn > 0 {
            self.turn = batch.turn;
            self.trace.enter(batch.turn, batch.edge == Edge::Turn);
        }
        match batch.edge {
            Edge::Turn => self.turns.entry(batch.turn).or_default().started = batch.time,
            Edge::Step => self.trace.step(batch.turn, batch.step, batch.time),
            Edge::End { failed } => {
                let turn = self.turns.entry(batch.turn).or_default();
                (turn.ended, turn.failed) = (batch.time, failed);
                let drawn = turn.drawn;
                self.calls.interrupt(batch.turn, batch.time);
                // The heading, and with it all steps below, changes.
                if drawn && let Some(at) = self.row_of_turn(batch.turn) {
                    touch(at);
                }
            }
            Edge::None => (),
        }
        for (name, schema) in batch.schemas {
            self.trace.define(name, batch.seq, schema);
        }
        for call in batch.calls {
            let root = {
                let id = call.id.clone();
                self.calls.merge(call);
                self.calls.root(&id)
            };
            if self.drawn.contains(&root)
                && let Some(at) = self.row_of_call(&root)
            {
                touch(at);
            }
        }
        for event in &batch.updates {
            if let Some(id) = self.calls.apply(event)
                && let Some(at) = self.row_of_call(&self.calls.root(&id))
            {
                touch(at);
            }
        }
        if let Some(record) = batch.record {
            self.trace.push(record);
        }
        for mut row in batch.rows {
            if let Content::Call(id) = &row.content
                && !self.drawn.insert(id.clone())
            {
                continue;
            }
            touch(self.live_start());
            if row.role != Role::User && row.role != Role::Note {
                self.head();
            }
            row.turn = self.turn;
            if row.is_step()
                && let Some(turn) = self.turns.get_mut(&self.turn)
            {
                turn.steps += 1;
            }
            self.insert(row);
        }
        first
    }
    fn row_of_turn(&self, turn: u64) -> Option<usize> {
        self.rows
            .iter()
            .rposition(|row| row.role == Role::Turn && row.turn == turn)
    }
    pub fn row_of_offer(&self, id: &str) -> Option<usize> {
        self.rows
            .iter()
            .rposition(|row| matches!(&row.content, Content::Offer(card) if card.as_ref() == id))
    }
    pub fn row_of_call(&self, id: &str) -> Option<usize> {
        self.rows
            .iter()
            .rposition(|row| matches!(&row.content, Content::Call(call) if call.as_ref() == id))
    }
    pub fn prepend(&mut self, page: Page) -> Prepended {
        let mut change = Prepended {
            added: page.rows.len(),
            ..Prepended::default()
        };
        for (i, row) in self.rows.iter().enumerate().rev() {
            let known = match &row.content {
                Content::Call(id) => page.drawn.contains(id),
                _ => row.role == Role::Turn && page.turns.get(&row.turn).is_some_and(|t| t.drawn),
            };
            if known {
                change.removed.push(i);
            }
        }
        for i in &change.removed {
            // The older page counts it.
            if let Some(row) = self.rows.remove(*i)
                && row.is_step()
                && let Some(turn) = self.turns.get_mut(&row.turn)
            {
                turn.steps -= 1;
            }
        }
        self.before = page.before;
        self.last = self.last.or(page.last);
        for (id, older) in page.turns {
            let turn = self.turns.entry(id).or_default();
            turn.started = older.started.or(turn.started);
            turn.ended = turn.ended.or(older.ended);
            turn.failed |= older.failed;
            turn.steps += older.steps;
            turn.drawn |= older.drawn;
        }
        self.trace.prepend(page.trace);
        self.calls.absorb(page.calls);
        let turns = &self.turns;
        self.calls
            .interrupt_ended(|turn| turns.get(&turn).and_then(|turn| turn.ended));
        self.drawn.extend(page.drawn);
        for row in page.rows.into_iter().rev() {
            self.rows.push_front(row);
        }
        change
    }
    /// Steps of a folded turn keep their place but take no space.
    pub fn hidden(&self, row: &Row) -> bool {
        row.is_step()
            && self
                .turns
                .get(&row.turn)
                .is_some_and(|turn| !turn.is_open())
    }
    /// All rows of the code block that starts here.
    pub fn code(&self, index: usize) -> String {
        let mut text = String::new();
        for (i, row) in self.rows.range(index..).enumerate() {
            let Content::Markdown(block) = &row.content else {
                break;
            };
            let markdown::Kind::Code(code) = &block.kind else {
                break;
            };
            if code.first && i > 0 {
                break;
            }
            text.push_str(&code.text);
        }
        text
    }
    /// The complete message that contains this row.
    pub fn copy_text(&self, index: usize) -> String {
        let Some(row) = self.rows.get(index) else {
            return String::new();
        };
        if let Content::Call(id) = &row.content {
            return self
                .calls
                .get(id)
                .map(|call| sheet::copy_of(call).to_string())
                .unwrap_or_default();
        }
        if let Some(text) = &row.detail {
            return text.to_string();
        }
        let mut start = index;
        while start > 0
            && self.rows[start].label.is_empty()
            && self.rows[start - 1].role == row.role
        {
            start -= 1;
        }
        let mut combined = self.rows[start].body.clone();
        for part in self.rows.range(start + 1..) {
            if !part.label.is_empty() || part.role != row.role {
                break;
            }
            combined.push_str(&part.body);
        }
        combined
    }
    /// Whether a message ends at this row. Its actions are drawn there.
    pub fn ends_message(&self, index: usize) -> bool {
        match (self.rows.get(index), self.rows.get(index + 1)) {
            (Some(row), Some(next)) => !next.label.is_empty() || next.role != row.role,
            _ => true,
        }
    }
    // First row whose measured height is no longer valid, if any.
    pub fn finish(&mut self) -> Option<usize> {
        self.stream.clear();
        self.rest = Rest::Block;
        self.painters.clear();
        self.growing = None;
        self.stale = false;
        self.frozen = 0;
        if self.live == 0 {
            return None;
        }
        let start = self.live_start();
        self.rows.truncate(start);
        self.live = 0;
        Some(start)
    }
    /// Collect streamed text. [`Self::settle`] lays it out once per batch.
    pub fn delta(&mut self, chunk: &Value) -> bool {
        let (role, text) = match s(&chunk["type"]) {
            "text-delta" => (Role::Assistant, s(&chunk["text"])),
            "reasoning-delta" => (Role::Thinking, s(&chunk["text"])),
            "tool-call-delta" => (Role::Tool, s(&chunk["name"])),
            _ => return false,
        };
        if text.is_empty() {
            return false;
        }
        match self.stream.last_mut() {
            Some(last) if last.role == role && role != Role::Tool => last.text.push_str(text),
            _ => self.stream.push(Stream {
                role,
                text: text.into(),
            }),
        }
        self.stale = true;
        true
    }
    pub fn settle(&mut self) -> Option<usize> {
        if !std::mem::take(&mut self.stale) {
            return None;
        }
        let mut changed = self.live_start();
        let headed = self.head();
        let start = self.live_start() + self.frozen;
        let mut fresh = Vec::new();
        let mut cut = None;
        for (i, part) in self.stream.iter().enumerate() {
            match part.role {
                Role::Assistant => {
                    let label = if i == 0 && self.frozen > 0 {
                        ""
                    } else {
                        "DeepSeek"
                    };
                    let rest = if i == 0 { &self.rest } else { &Rest::Block };
                    let mut rows = rest.rows(&part.text, label);
                    if i + 1 == self.stream.len() && part.text.len() > OPEN_TEXT {
                        let found = Cut::find(&mut rows, &part.text, rest);
                        cut = found.map(|cut| (fresh.len(), cut));
                    }
                    fresh.extend(rows);
                }
                Role::Thinking => {
                    let text = part.text.trim();
                    let last = text.lines().next_back().unwrap_or_default();
                    let from = last.len().saturating_sub(180);
                    let from = (from..=last.len()).find(|i| last.is_char_boundary(*i));
                    let mut row = Row::new(part.role, "正在思考", &last[from.unwrap_or(0)..]);
                    row.detail = (text.len() > row.body.len()).then(|| text.into());
                    fresh.push(row);
                }
                _ => fresh.push(Row::new(Role::Tool, "准备调用", &part.text)),
            }
        }
        for row in &mut fresh {
            row.turn = self.turn;
        }
        let same = self
            .rows
            .range(start..)
            .zip(&fresh)
            .take_while(|(old, new)| old.same(new))
            .count();
        // Unchanged rows keep the colors they already have.
        self.painters.resize(self.frozen + same, None);
        let mut painters = self.painters.split_off(self.frozen);
        let growing = self.growing.take();
        let growing = growing.filter(|(row, _)| *row == self.frozen + same);
        let lines = color(
            &mut fresh,
            &mut painters,
            same,
            growing.map(|(_, lines)| lines),
        );
        let last = (self.frozen + fresh.len()).wrapping_sub(1);
        self.growing = lines.map(|lines| (last, lines));
        self.painters.extend(painters);
        self.rows.truncate(start + same);
        self.live = self.frozen + fresh.len();
        // What cannot change any more is not laid out again.
        if let Some((before, cut)) = cut {
            let text = self.stream.pop().unwrap().text.split_off(cut.bytes);
            self.rest = cut.rest;
            self.frozen += before + cut.rows;
            self.stream.clear();
            self.stream.push(Stream {
                role: Role::Assistant,
                text,
            });
        }
        for (old, new) in self.rows.range_mut(start..).zip(&mut fresh) {
            // The first row of a block carries the source of all of it.
            old.body = std::mem::take(&mut new.body);
        }
        self.rows.extend(fresh.into_iter().skip(same));
        if !headed {
            changed = start + same;
        }
        Some(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn text(t: &mut Timeline, text: &str) -> Option<usize> {
        t.delta(&json!({"type":"text-delta","text":text}));
        t.settle()
    }
    fn event(seq: u64, kind: &str, data: Value) -> Value {
        json!({"event":{"seq":seq,"time":seq * 100,"type":kind,"data":data}})
    }
    #[test]
    fn half_an_emoji_can_be_read() {
        for (text, read) in [
            (r"a\ud83c", "a\u{fffd}"),
            (r"\udf89a\uD83C\udf89", "\u{fffd}a🎉"),
            (r"\ud83c\ud83c\udf89\n", "\u{fffd}🎉\n"),
            (r"\ud83c\u0041", "\u{fffd}A"),
            // Here the letters are meant.
            (r"\\ud83c\ud83c\\", "\\ud83c\u{fffd}\\"),
        ] {
            assert_eq!(parse(&format!(r#"["{text}"]"#)).unwrap(), json!([read]));
        }
        for broken in [r#"["\ud83c"#, r#"["\ud8"]"#, r#"["\ud83c\é"]"#] {
            assert!(parse(broken).is_err());
        }
        // A late reply is JSON inside of a message.
        let reply = r#"{"questions":[{"id":"q","question":"\ud83c？"}],"answers":[{"id":"q","selected":["好"]}]}"#;
        let reply = json!({"source":{"kind":"user-question-reply"},"content":[{"type":"text","text":reply}]});
        let page = json!({"records":[event(1, "user/message", reply)]});
        assert_eq!(
            shape(&Page::read(&page)),
            [(Role::User, "\u{fffd}？\n好".into())]
        );
    }
    fn reply(seq: u64, turn: u64, content: Value) -> Value {
        event(
            seq,
            "assistant/message",
            json!({"turn":turn,"step":1,"message":{"content":content}}),
        )
    }
    fn shape(t: &Timeline) -> Vec<(Role, String)> {
        t.rows
            .iter()
            .map(|row| {
                let text = match &row.content {
                    Content::Call(id) => format!("#{id}"),
                    _ => row.body.clone(),
                };
                (row.role, text)
            })
            .collect()
    }
    /// Only the end of a growing block may be colored and measured again.
    #[test]
    fn a_long_block_grows_at_its_end() {
        let text = |text: String| json!({"type":"text-delta","text":text});
        let line = |i: usize| format!("let value_{i} = {i}; // 计数\n");
        for open in ["```rust\n", ""] {
            let mut page = Timeline::default();
            page.delta(&text(format!("前言\n\n{open}")));
            page.delta(&text((0..400).map(line).collect()));
            page.settle();
            let rows = page.rows.len();
            page.delta(&text(line(400)));
            let changed = page.settle().unwrap();
            assert!(
                changed + 2 >= rows,
                "{open:?} started again at row {changed} of {rows}"
            );
            // What is kept still belongs to the complete source.
            let source = format!("前言\n\n{open}{}", (0..401).map(line).collect::<String>());
            assert_eq!(page.copy_text(page.rows.len() - 1), source);
            if !open.is_empty() {
                assert!(page.code(1).ends_with("let value_400 = 400; // 计数"));
            }
        }
    }
    /// Four turns in the order in which the Harness writes them. The last one
    /// was interrupted during a nested call. In the third, a call failed and
    /// left a nested one open.
    fn session() -> Vec<Value> {
        let mut log = Vec::new();
        let mut add = |kind: &str, data: Value| {
            let seq = log.len() as u64 + 1;
            log.push(event(seq, kind, data));
        };
        let words = |text: &str| json!([{"type":"text","text":text}]);
        for turn in 1..=4 {
            add("turn/start", json!({"turn":turn}));
            // Comes before the first step, and does not name its turn.
            add("compaction/summary", json!({"summary":words("摘要")}));
            for step in 1..=3 {
                add("step/start", json!({"turn":turn,"step":step}));
                if step != 2 {
                    let user = json!({"source":{"kind":"user"},"content":words("问")});
                    add("user/message", user);
                }
                let ids: Vec<_> = (0..3).map(|n| format!("{turn}-{step}-{n}")).collect();
                let calls = ids
                    .iter()
                    .map(|id| json!({"type":"tool-call","id":id,"name":"bash","arguments":"{}"}));
                let content: Vec<_> = calls.chain([words("好")[0].clone()]).collect();
                add(
                    "assistant/message",
                    json!({"turn":turn,"step":step,"message":{"content":content}}),
                );
                let cut = (turn, step) == (4, 3) || (turn, step) == (3, 1);
                for (n, id) in ids.iter().enumerate() {
                    let call =
                        json!({"turn":turn,"step":step,"callId":id,"name":"bash","arguments":"{}"});
                    add("tool/call", call);
                    if n == 0 {
                        let nested = json!({"rootCallId":id,"parentCallId":id,
                            "subCallId":format!("{id}-n"),"name":"read","arguments":{}});
                        add("tool/ptc-dispatch-start", nested.clone());
                        if !cut {
                            let mut done = nested;
                            done["content"] = words("子");
                            add("tool/ptc-dispatch", done);
                        }
                    }
                }
                for id in &ids {
                    let message = json!({"toolCallId":id,"isError":cut,"content":words("果")});
                    let result = json!({"turn":turn,"step":step,"message":message});
                    add("tool/result", result);
                }
            }
            add("turn/end", json!({"turn":turn}));
        }
        log
    }
    /// The Harness only starts a page at a message, so a call and its result
    /// are never on two pages.
    #[test]
    fn a_session_is_the_same_when_it_is_read_page_by_page() {
        let log = session();
        let read = |events: &[Value], more: bool| {
            Timeline::read(&json!({"records":events,"hasMore":more}))
        };
        let page = |before: Option<u64>, messages: usize| {
            let end = before.map_or(log.len(), |seq| seq as usize - 1);
            let starts = (0..end).rev().filter(|i| {
                matches!(
                    s(&log[*i]["event"]["type"]),
                    "user/message" | "assistant/message"
                )
            });
            let start = starts.take(messages).nth(messages - 1).unwrap_or(0);
            read(&log[start..end], start > 0)
        };
        let state = |t: &Timeline| {
            let trace = t.trace.records.iter().map(|record| {
                let call = record.call.as_ref().and_then(|id| t.calls.get(id));
                let call = call.map(|call| (call.id.clone(), call.status, call.ended));
                (record.seq, record.kind, record.turn, call)
            });
            let steps = |turn| {
                t.turns
                    .get(&turn)
                    .map(|turn| (turn.steps, turn.started, turn.ended))
            };
            (
                shape(t),
                trace.collect::<Vec<_>>(),
                (1..=4).map(steps).collect::<Vec<_>>(),
            )
        };
        let whole = state(&read(&log, false));
        assert_eq!(
            whole.1.iter().filter(|record| record.3.is_some()).count(),
            48
        );
        let started = |seq: u64| {
            let mut before = log[..seq as usize].iter().rev();
            before.find_map(|e| {
                e["event"]["type"]
                    .eq("turn/start")
                    .then(|| &e["event"]["data"]["turn"])
            })
        };
        let mut records = whole.1.iter();
        assert!(records.all(|(seq, _, turn, _)| started(*seq).unwrap() == turn));
        for messages in 1..=24 {
            let mut t = page(None, messages);
            while let Some(before) = t.before {
                t.prepend(page(Some(before), messages));
            }
            assert_eq!(state(&t), whole, "{messages} messages on a page");
        }
    }
    /// A code block grows line by line. What is written keeps its colors.
    #[test]
    fn a_growing_row_is_colored_at_its_end() {
        let line = |i: usize| match i % 5 {
            0 => format!("const text{i} = `多行 ${{x}}\n"),
            1 => "  仍在字符串里 // 不是注释\n".into(),
            2 => "`; /* 注释\n".into(),
            3 => "   还是注释 */ let y = 1\n".into(),
            _ => format!("function f{i}(a: number): string {{ return 'b' }}\n"),
        };
        // One line can take more than one row, which starts where it was cut.
        let long = format!("/* {}\n*/ let z = 1\n", "很长的注释".repeat(300));
        let lines: String = (0..90).map(line).collect();
        let source = format!("前言\n\n```ts\n{long}{lines}");
        let mut live = Timeline::default();
        let (mut at, mut most) = (0, 0);
        while at < source.len() {
            let step = if at < long.len() { 900 } else { 30 };
            let end = source.ceil_char_boundary((at + step).min(source.len()));
            live.delta(&json!({"type":"text-delta","text":&source[at..end]}));
            let before = crate::highlight::PAINTED.get();
            live.settle();
            if at > long.len() + 100 {
                most = most.max(crate::highlight::PAINTED.get() - before);
            }
            at = end;
        }
        assert!((30..200).contains(&most), "{most} bytes for one batch");
        let page =
            Page::read(&json!({"records":[reply(1, 0, json!([{"type":"text","text":source}]))]}));
        let colors = |t: &Timeline| {
            let codes = t.rows.iter().filter_map(|row| match &row.content {
                Content::Markdown(block) => block.plain_code(),
                _ => None,
            });
            let codes = codes.map(|code| (code.text.clone(), code.spans.clone()));
            codes.collect::<Vec<_>>()
        };
        assert!(colors(&live).len() > 3);
        assert_eq!(colors(&live), colors(&page));
        let (text, spans) = &colors(&live)[1];
        assert_eq!(spans[0], (0..text.len(), crate::highlight::Tone::Comment));
        // Another block of the same language starts over, whatever state the
        // last row of this one was in.
        let open = &source[..source.floor_char_boundary(3000)];
        let parts = [open, "\n```\n\n```ts\nlet b = 1"];
        let source = parts.concat();
        let mut live = Timeline::default();
        for part in parts {
            live.delta(&json!({"type":"text-delta","text":part}));
            live.settle();
        }
        let reply = reply(1, 0, json!([{"type":"text","text":source}]));
        let page = Page::read(&json!({"records":[reply]}));
        assert_eq!(colors(&live), colors(&page));
    }
    /// Coloring is slow, and the clipboard has no use for it.
    #[test]
    fn copying_a_call_colors_nothing() {
        let args = json!({"file_path":"a.rs","content":"fn a() {}"});
        let call = json!({"callId":"c","name":"write","arguments":args.to_string()});
        let call = json!({"seq":1,"type":"tool/call","data":call});
        let page = Page::read(&json!({"records":[{"event":call}]}));
        let before = crate::highlight::PAINTED.get();
        assert_eq!(page.copy_text(page.rows.len() - 1), "fn a() {}");
        assert_eq!(crate::highlight::PAINTED.get(), before);
    }
    /// However long a block is, a batch only costs its end.
    #[test]
    fn a_long_block_is_not_parsed_again_and_again() {
        let code = |i: usize| match i % 40 {
            0 => format!("/* 注释 {i}\n"),
            3 => "   结束 */\n".to_owned(),
            _ => format!("    let value_{i} = \"第 {i} 项的内容\"; // 计算\n"),
        };
        let odd = |i: usize| format!("{i} ``` 这一行不是代码的结尾，后面还有更多内容\n");
        let item = |i: usize| format!("{}. 第 {i} 项，**重点**与 `code`，以及说明\n", i + 1);
        let words = |i: usize| format!("第 {i} 句话说完了也没有换段，接着往下写 ");
        // The rows as they are drawn, and the code that the header copies.
        let looks = |t: &Timeline| {
            let rows = t.rows.iter().map(|row| {
                let Content::Markdown(block) = &row.content else {
                    panic!()
                };
                let mut block = block.as_ref().clone();
                if let markdown::Kind::Code(code) = &mut block.kind {
                    code.source = "".into();
                }
                block
            });
            let rows: Vec<_> = rows.collect();
            let head = rows
                .iter()
                .position(|row| row.plain_code().is_some_and(|code| code.first));
            (rows, head.map(|head| t.code(head)))
        };
        type Lines<'a> = &'a dyn Fn(usize) -> String;
        let kinds: [(&str, Lines, &str, bool); 4] = [
            ("```rust\n", &code, "```\n\n完。", true),
            ("~~~~ text\n", &odd, "~~~~\n", true),
            ("", &item, "\n结束", true),
            // A sentence without end is cut at other places in the end.
            ("", &words, "\n\n下一段", false),
        ];
        for (i, (open, line, close, exact)) in kinds.into_iter().enumerate() {
            let middle: String = (0..1300).map(line).collect();
            let source = format!("前言\n\n{open}{middle}{close}");
            assert!(source.len() > 4 * OPEN_TEXT, "{i}: {} bytes", source.len());
            let mut live = Timeline::default();
            let mut rest = source.as_str();
            let (mut most, mut batches) = (0, 0);
            while !rest.is_empty() {
                let end = rest.floor_char_boundary(rest.len().min(701));
                let before = markdown::PARSED.get();
                text(&mut live, &rest[..end]);
                most = most.max(markdown::PARSED.get() - before);
                rest = &rest[end..];
                batches += 1;
                if batches % 9 == 0 || rest.is_empty() {
                    let shown = &source[..source.len() - rest.len()];
                    assert_eq!(live.copy_text(live.rows.len() - 1), shown);
                }
            }
            let fits = OPEN_TEXT..3 * OPEN_TEXT;
            assert!(fits.contains(&most), "{i}: {most} bytes for one batch");
            let reply = reply(1, 0, json!([{"type":"text","text":source}]));
            let page = Page::read(&json!({"records":[reply]}));
            let (streamed, whole) = (looks(&live), looks(&page));
            if exact {
                assert_eq!(streamed.0.len(), whole.0.len());
                for (n, (a, b)) in streamed.0.iter().zip(&whole.0).enumerate() {
                    assert_eq!(a, b, "{i}: row {n}");
                }
            }
            assert_eq!(streamed.1, whole.1);
        }
        // All items have the same number in the source, and count on screen.
        let mut live = Timeline::default();
        for _ in 0..30 {
            text(&mut live, &"1. 每一项都写成一\n".repeat(40));
        }
        let numbers = live.rows.iter().filter_map(|row| match &row.content {
            Content::Markdown(block) => match block.marker {
                Some(Marker::Number(number)) => Some(number),
                _ => None,
            },
            _ => None,
        });
        assert!(numbers.eq(1..=1200) && live.frozen > 100);
        // A second block does not go into the first one.
        let mut live = Timeline::default();
        text(&mut live, &format!("```text\n{}", "old\n".repeat(4800)));
        text(&mut live, "```\n");
        live.delta(&json!({"type":"reasoning-delta","text":"想一想"}));
        text(&mut live, &format!("```rust\n{}", "new\n".repeat(4800)));
        text(&mut live, "new\n");
        let heads = (0..live.rows.len()).filter(|i| match &live.rows[*i].content {
            Content::Markdown(block) => block.plain_code().is_some_and(|code| code.first),
            _ => false,
        });
        let codes: Vec<_> = heads.map(|head| live.code(head)).collect();
        assert_eq!(codes.len(), 2);
        assert_eq!(codes[0].len(), "old\n".len() * 4800 - 1);
        assert!(codes[1].starts_with("new") && !codes[1].contains("old"));
        // Also when there is nothing in the first one.
        let mut live = Timeline::default();
        text(&mut live, "```\n```\n```rust\nnew\n```\n");
        assert_eq!((live.code(0), live.code(1)), ("".into(), "new".into()));
        // A quote needs its beginning, so it is not cut.
        let mut live = Timeline::default();
        text(&mut live, "前言\n\n");
        for _ in 0..12 {
            text(&mut live, &"> 引用的一行\n".repeat(100));
        }
        let quoted = live
            .rows
            .iter()
            .skip(1)
            .all(|row| matches!(&row.content, Content::Markdown(block) if block.quote == 1));
        assert!(quoted && live.rows.len() > 9);
    }
    /// Compaction can shorten the result of an old call at any time.
    #[test]
    fn a_replacement_does_not_go_back_to_its_turn() {
        let mut old = event(
            5,
            "tool/result",
            json!({"turn":1,"message":{"toolCallId":"a"}}),
        );
        old["event"]["surfaceOp"] = json!({"op":"replace","startSeq":2,"endSeq":2});
        let user = json!({"content":[{"type":"text","text":"问"}],"source":{"kind":"user"}});
        let t = Timeline::read(&json!({"records":[
            event(4, "turn/start", json!({"turn":2})),
            old,
            event(6, "user/message", user),
            reply(7, 2, json!([{"type":"text","text":"答"}])),
        ]}));
        assert!(t.trace.records.iter().all(|record| record.turn == 2));
        assert!(t.rows.iter().all(|row| row.turn == 2));
    }
    #[test]
    fn replacement_is_not_a_new_execution() {
        let original = json!({"type":"tool/result","seq":1,"surfaceOp":"append","data":{"message":{"toolCallId":"a","content":[{"type":"text","text":"ok"}]}}});
        let mut replaced = original.clone();
        replaced["seq"] = json!(2);
        replaced["surfaceOp"] = json!({"op":"replace","startSeq":1,"endSeq":1});
        let page = Page::read(&json!({"records":[{"event":original},{"event":replaced}]}));
        assert_eq!(page.rows.len(), 1);
        assert_eq!(page.last, Some(2));
        assert!(Batch::read(&replaced).rows.is_empty());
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
        assert_eq!(text(&mut t, ""), None);
        assert!(!t.delta(&json!({"type":"tool-start"})));
        let thought = json!({"type":"reasoning-delta","text":"推理"});
        for _ in 0..2 {
            assert!(t.delta(&thought));
            assert_eq!(t.settle(), Some(1));
        }
        assert_eq!(t.settle(), None);
        // Finished paragraphs stay valid while the last one grows.
        assert_eq!(text(&mut t, "一\n\n二"), Some(2));
        assert_eq!(text(&mut t, "二"), Some(3));
        assert_eq!(text(&mut t, "\n\n三"), Some(4));
        assert_eq!(text(&mut t, "三"), Some(4));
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
        t.settle();
        assert!(t.rows.len() > 20);
        t.finish();
        assert_eq!(t.rows.len(), 1);
        assert_eq!(t.rows[0].body, "old");
    }
    #[test]
    fn streamed_rows_match_the_committed_reply() {
        let paragraph = "说明 **重点** 与 `code`。\n\n```rust\nfn main() {\n    let s = \"中文\";\n}\n```\n\n- 一\n- 二\n\n";
        let source = format!(
            "{}{}```py\n{}",
            paragraph.repeat(400),
            "尾\n\n",
            "x = '''\n".repeat(70)
        );
        assert!(source.len() > 2 * OPEN_TEXT);
        let mut live = Timeline::default();
        let mut rest = source.as_str();
        while !rest.is_empty() {
            let end = rest.floor_char_boundary(rest.len().min(997));
            text(&mut live, &rest[..end]);
            rest = &rest[end..];
        }
        assert!(live.frozen > 100 && live.stream[0].text.len() < 2 * OPEN_TEXT);
        let page =
            Page::read(&json!({"records":[reply(1, 0, json!([{"type":"text","text":source}]))]}));
        let blocks = |t: &Timeline| {
            t.rows
                .iter()
                .map(|row| match &row.content {
                    Content::Markdown(block) => {
                        (row.label.clone(), row.body.clone(), (**block).clone())
                    }
                    _ => panic!(),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(blocks(&live), blocks(&page));
        assert_eq!(live.copy_text(live.rows.len() - 1), source);
        assert_eq!(live.copy_text(0), source);
    }
    #[test]
    fn live_turn_keeps_interleaved_user_input() {
        let mut t = Timeline::default();
        let long = "中文".repeat(3000);
        text(&mut t, &long);
        t.commit(Batch::read(
            &json!({"type":"user/message","data":{"content":[{"type":"text","text":"more"}]}}),
        ));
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
    fn a_call_and_its_result_share_one_row() {
        let text = "命令结果🌍".repeat(10000);
        let page = Page::read(&json!({"records":[
            event(1, "turn/start", json!({"turn":1})),
            event(2, "user/message", json!({"content":[{"type":"text","text":"跑"}],"source":{"kind":"user"}})),
            reply(3, 1, json!([{"type":"reasoning","text":"想"},{"type":"tool-call","id":"a","name":"bash","arguments":"{\"command\":\"ls\"}"}])),
            event(4, "tool/call", json!({"turn":1,"step":1,"callId":"a","name":"bash","arguments":"{\"command\":\"ls\"}"})),
            event(5, "tool/result", json!({"turn":1,"step":1,"message":{"toolCallId":"a","content":[{"type":"text","text":text}]}})),
            reply(6, 1, json!([{"type":"text","text":"好"}])),
            event(7, "turn/end", json!({"turn":1,"reason":{"kind":"completed"}})),
        ]}));
        assert_eq!(
            shape(&page),
            [
                (Role::User, "跑".into()),
                (Role::Turn, String::new()),
                (Role::Thinking, "想".into()),
                (Role::Tool, "#a".into()),
                (Role::Assistant, "好".into()),
            ]
        );
        assert_eq!(page.calls.get("a").unwrap().millis(), Some(100));
        assert_eq!(page.copy_text(3), text);
        // The finished turn folds its steps and nothing else.
        let hidden: Vec<_> = page.rows.iter().map(|row| page.hidden(row)).collect();
        assert_eq!(hidden, [false, false, true, true, false]);
        assert_eq!(page.turns[&1].millis(), Some(600));
        assert_eq!(page.turns[&1].steps, 2);
    }
    #[test]
    fn a_page_cut_between_call_and_result_joins_without_duplicates() {
        let mut newer = Page::read(&json!({"records":[
            event(5, "tool/result", json!({"turn":1,"step":1,"message":{"toolCallId":"a","content":[{"type":"text","text":"ok"}]}})),
            reply(6, 1, json!([{"type":"text","text":"好"}])),
        ]}));
        assert_eq!(newer.rows.len(), 3);
        let older = Page::read(&json!({"hasMore":true,"records":[
            event(3, "turn/start", json!({"turn":1})),
            event(4, "tool/call", json!({"turn":1,"step":1,"callId":"a","name":"bash","arguments":"{\"command\":\"ls\"}"})),
        ]}));
        let change = newer.prepend(older);
        assert_eq!(
            change,
            Prepended {
                removed: vec![1, 0],
                added: 2
            }
        );
        assert_eq!(
            shape(&newer),
            [
                (Role::Turn, String::new()),
                (Role::Tool, "#a".into()),
                (Role::Assistant, "好".into()),
            ]
        );
        let call = newer.calls.get("a").unwrap();
        assert_eq!((call.name.as_str(), call.output.as_ref()), ("bash", "ok"));
        assert_eq!((newer.before, newer.last), (Some(3), Some(6)));
        assert_eq!(newer.turns[&1].started, Some(300));
        assert_eq!(newer.turns[&1].steps, 1);
    }
    #[test]
    fn a_result_invalidates_from_its_own_row() {
        let mut t = Timeline::default();
        let calls = |id: &str| json!([{"type":"tool-call","id":id,"name":"bash","arguments":"{}"}]);
        t.commit(Batch::read(&reply(1, 1, calls("a"))["event"]));
        t.commit(Batch::read(&reply(2, 1, calls("b"))["event"]));
        text(&mut t, "下一步");
        let result = event(
            3,
            "tool/result",
            json!({"turn":1,"message":{"toolCallId":"b","content":[]}}),
        );
        assert_eq!(t.commit(Batch::read(&result["event"])), Some(2));
        let end = event(
            4,
            "turn/end",
            json!({"turn":1,"reason":{"error":{"message":"断开"}}}),
        );
        assert_eq!(t.commit(Batch::read(&end["event"])), Some(0));
        assert_eq!(t.calls.get("a").unwrap().status, Status::Interrupted);
        assert!(t.turns[&1].failed);
    }
    #[test]
    fn plugin_commands_questions_and_images_are_readable() {
        let answer = json!({"kind":"answer_to_pending_question","questions":[{"id":"q","question":"平台？"}],"answers":[{"id":"q","selected":["Linux"]}]});
        let image = json!({"type":"image","attachment":{"attachmentId":"sha256:1","width":4,"height":2,"name":"a.png"}});
        let page = Page::read(&json!({"records":[
            event(1, "command/run", json!({"commandId":"c","name":"goal","args":" 完成"})),
            event(2, "command/done", json!({"commandId":"c","kind":"error","text":"失败"})),
            event(3, "user/message", json!({"source":{"kind":"user-question-reply"},"content":[{"type":"text","text":answer.to_string()}]})),
            event(4, "user/message", json!({"source":{"kind":"user"},"content":[{"type":"text","text":"看"},image,{"type":"file","attachment":{"name":"b.txt"}}]})),
            event(5, "user/message", json!({"source":{"kind":"runtime-context"},"content":[{"type":"text","text":"隐藏"}]})),
            event(6, "compaction/summary", json!({"summary":[{"type":"text","text":"摘要"}]})),
        ]}));
        assert_eq!(
            shape(&page),
            [
                (Role::Note, "/goal 完成".into()),
                (Role::Error, "失败".into()),
                (Role::User, "平台？\nLinux".into()),
                (Role::User, "看".into()),
                (Role::Note, "b.txt".into()),
                (Role::User, String::new()),
                (Role::Note, "摘要".into()),
            ]
        );
        assert!(matches!(&page.rows[5].content, Content::Pictures(p) if p[0].width == 4.));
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
