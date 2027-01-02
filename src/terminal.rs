//! A shell of a session. The process lives in the Harness, this side keeps a
//! screen in step with it and sends numbered input that is never replayed.
use crate::{
    harness::{Api, Cancel, Socket, open},
    sheet::{Ink, palette},
    timeline::s,
};
use alacritty_terminal::{
    Term,
    event::{Event, EventListener},
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point, Side},
    selection::{Selection, SelectionRange, SelectionType},
    term::{
        Config, Osc52, TermMode,
        cell::{Cell, Flags},
    },
    vte::ansi::{Color, CursorShape, NamedColor, Processor, Rgb},
};
use anyhow::{Result, bail};
use async_channel::Receiver;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    net::TcpStream,
    sync::{Arc, Mutex, mpsc},
    thread,
};
use tungstenite::{Message, WebSocket, protocol::Role};

pub const FOREGROUND: u32 = 0x24292e;
pub const BACKGROUND: u32 = 0xffffff;
const SELECTION: u32 = 0xcfe0ff;
const SCROLLBACK: usize = 5000;
/// Bytes under way at most, even if the Harness takes more.
const UNACKNOWLEDGED: usize = 32 * 1024;
/// Text of one frame at most.
const CHUNK: usize = 8 * 1024;
/// A frame with any character, or with a size, is not longer than this,
/// without what the connection adds.
const LEAST: usize = 80;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Info {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub running: bool,
    pub exit: Option<i64>,
    pub error: String,
    pub by_agent: bool,
    pub agent_controls: bool,
    pub released: bool,
    pub sandbox: String,
}
impl Info {
    pub fn read(v: &Value) -> Self {
        Self {
            id: s(&v["id"]).into(),
            title: s(&v["title"]).into(),
            cwd: s(&v["cwd"]).into(),
            running: v["state"] == "running",
            exit: v["exitCode"].as_i64(),
            error: s(&v["error"]).into(),
            by_agent: v["origin"] == "agent",
            agent_controls: v["control"] == "agent",
            released: v["agentReleased"] == true,
            sandbox: s(&v["sandboxMode"]).into(),
        }
    }
}

/// Answers of the emulator to the program, such as its cursor position.
#[derive(Clone, Default)]
struct Replies(Arc<Mutex<Vec<String>>>);
impl EventListener for Replies {
    fn send_event(&self, event: Event) {
        let text = match event {
            Event::PtyWrite(text) => text,
            Event::ColorRequest(index, format) => {
                let color = match index {
                    0..=255 => palette(index as u8),
                    257 => BACKGROUND,
                    _ => FOREGROUND,
                };
                format(Rgb {
                    r: (color >> 16) as u8,
                    g: (color >> 8) as u8,
                    b: color as u8,
                })
            }
            _ => return,
        };
        self.0.lock().unwrap().push(text);
    }
}

#[derive(Clone, Copy)]
struct Extent(usize, usize);
impl Dimensions for Extent {
    fn total_lines(&self) -> usize {
        self.1
    }
    fn screen_lines(&self) -> usize {
        self.1
    }
    fn columns(&self) -> usize {
        self.0
    }
}

/// Neighboring cells that share a style and one width per character.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub column: usize,
    pub columns: usize,
    pub text: String,
    pub ink: Ink,
    pub strike: bool,
    pub wide: bool,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cursor {
    pub column: usize,
    pub row: usize,
    pub shape: CursorShape,
    pub wide: bool,
}

/// What the settings of the Harness allow. It ends a terminal that gets more.
#[derive(Clone, Copy)]
pub struct Limits {
    /// Bytes of text in one frame.
    text: usize,
    columns: usize,
    rows: usize,
}
impl Limits {
    /// Without an answer, the usual ones apply.
    pub fn read(v: &Value) -> Self {
        let most = |key: &str, usual: usize| {
            v[key]
                .as_u64()
                .map_or(usual, |most| most.min(usual as u64) as usize)
        };
        Self {
            text: most("maxInputBytes", CHUNK),
            columns: most("maxCols", 500),
            rows: most("maxRows", 200),
        }
    }
    pub fn size(&self, columns: usize, rows: usize) -> (usize, usize) {
        (columns.min(self.columns).max(2), rows.min(self.rows).max(1))
    }
}

/// Ends text that is pasted in brackets.
const PASTED: &str = "\u{1b}[201~";

/// Text that waits for its turn. What comes before `at` was sent.
struct Input {
    text: String,
    at: usize,
    typed: bool,
}

pub struct Screen {
    term: Term<Replies>,
    parser: Processor,
    replies: Replies,
    pub info: Info,
    pub writable: bool,
    /// Set when frames were lost. Only a new attachment repairs the screen.
    pub broken: bool,
    /// Set when typed text was given up, or nobody knows whether it arrived.
    pub cut: bool,
    pub connected: bool,
    pub limits: Limits,
    output: u64,
    input: u64,
    /// Numbers and bytes of the frames that were not acknowledged yet.
    waiting: VecDeque<(u64, usize)>,
    /// The last one with typed text.
    typed: u64,
    queue: VecDeque<Input>,
    /// The process has not been told its size yet.
    resized: bool,
    /// Bytes that can be under way, and those that the connection adds to
    /// each frame.
    window: (usize, usize),
    size: (usize, usize),
}

fn emulator(size: (usize, usize)) -> (Term<Replies>, Replies) {
    let replies = Replies::default();
    let config = Config {
        scrolling_history: SCROLLBACK,
        // A program must not reach the clipboard on its own.
        osc52: Osc52::Disabled,
        ..Config::default()
    };
    let term = Term::new(config, &Extent(size.0, size.1), replies.clone());
    (term, replies)
}

/// The part of `text` that takes at most `room` bytes as JSON and `longest`
/// bytes by itself.
fn piece(text: &str, room: usize, longest: usize) -> &str {
    let (mut end, mut bytes) = (0, 0);
    for c in text.chars() {
        bytes += match c {
            '"' | '\\' | '\u{8}' | '\t' | '\n' | '\u{c}' | '\r' => 2,
            '\0'..='\u{1f}' => 6,
            _ => c.len_utf8(),
        };
        let next = end + c.len_utf8();
        if bytes > room || next > longest {
            break;
        }
        end = next;
    }
    &text[..end]
}

/// Columns and rows of the process.
fn extent(info: &Value) -> Option<(usize, usize)> {
    let read = |key: &str, least| Some(info[key].as_u64()?.clamp(least, 1000) as usize);
    Some((read("cols", 2)?, read("rows", 1)?))
}

impl Screen {
    pub fn new(info: Info) -> Self {
        let size = (80, 24);
        let (term, replies) = emulator(size);
        Self {
            term,
            parser: Processor::new(),
            replies,
            info,
            writable: false,
            broken: false,
            cut: false,
            connected: false,
            limits: Limits::read(&Value::Null),
            output: 0,
            input: 0,
            waiting: VecDeque::new(),
            typed: 0,
            queue: VecDeque::new(),
            resized: false,
            window: (UNACKNOWLEDGED, 0),
            size,
        }
    }
    /// Input numbers start over, and unsent input is dropped.
    pub fn detach(&mut self) {
        self.connected = false;
        self.writable = false;
        self.broken = false;
        self.cut |= !self.settled();
        (self.input, self.typed) = (0, 0);
        self.waiting.clear();
        self.forget();
    }
    /// Whether every character fits. Otherwise the terminal can only be read,
    /// because the rest of a text could be another command.
    pub fn takes_input(&self) -> bool {
        let (most, envelope) = self.window;
        self.limits.text >= 4 && most.saturating_sub(envelope) >= LEAST
    }
    /// Nobody takes the rest.
    fn forget(&mut self) {
        self.cut |= self.queue.iter().any(|next| next.typed);
        self.queue.clear();
        self.resized = false;
    }
    /// An Agent has the terminal now, and typed text would take it back.
    fn give_up(&mut self) {
        // Without its end, the bracket would take in what the Agent writes.
        let begun = self.queue.front().filter(|next| next.typed && next.at > 0);
        let end = begun.and_then(|next| {
            let end = next.text.strip_suffix(PASTED)?.len();
            Some(next.text[end.max(next.at)..].to_owned())
        });
        let before = self.queue.len();
        self.queue.retain(|next| !next.typed);
        self.cut |= self.queue.len() < before;
        if let Some(text) = end {
            let typed = false;
            self.queue.push_front(Input { text, at: 0, typed });
        }
    }
    /// Whether everything that was typed has arrived.
    pub fn settled(&self) -> bool {
        let under_way = self.waiting.iter().any(|(n, _)| *n <= self.typed);
        !under_way && !self.queue.iter().any(|next| next.typed)
    }
    /// Whether nothing is on its way any more, answers of the terminal and the
    /// end of a bracket included.
    pub fn delivered(&self) -> bool {
        self.waiting.is_empty() && self.queue.is_empty()
    }
    /// Apply one frame. Returns the items to send back.
    pub fn frame(&mut self, v: &Value) -> Vec<Value> {
        match s(&v["type"]) {
            "snapshot" => {
                let info = &v["info"];
                self.size = extent(info).unwrap_or(self.size);
                (self.term, self.replies) = emulator(self.size);
                self.parser = Processor::new();
                self.info = Info::read(info);
                self.output = v["sequence"].as_u64().unwrap_or(0);
                let bytes = |key: &str| v["inputWindow"][key].as_u64().map(|n| n as usize);
                self.window = (
                    bytes("maxBytes").map_or(UNACKNOWLEDGED, |most| most.min(UNACKNOWLEDGED)),
                    bytes("frameOverheadBytes").unwrap_or(0),
                );
                self.writable = v["writable"] == true && self.takes_input();
                self.connected = true;
                self.parser
                    .advance(&mut self.term, s(&v["screen"]).as_bytes());
                // The screen is a recording. Nobody waits for these answers.
                self.replies.0.lock().unwrap().clear();
                Vec::new()
            }
            "output" => {
                let sequence = v["sequence"].as_u64().unwrap_or(0);
                if sequence != self.output + 1 {
                    self.broken = true;
                    return Vec::new();
                }
                self.output = sequence;
                self.parser
                    .advance(&mut self.term, s(&v["data"]).as_bytes());
                let replies = std::mem::take(&mut *self.replies.0.lock().unwrap());
                // Output alone makes no room for the text that waits.
                if !self.writable || replies.is_empty() {
                    return Vec::new();
                }
                let replies = replies.into_iter();
                replies.for_each(|text| self.enqueue(text, false));
                self.pump()
            }
            "state" => {
                let had = self.info.agent_controls;
                self.info = Info::read(&v["info"]);
                if self.info.agent_controls && !had {
                    self.give_up();
                }
                self.writable = v["writable"] == true && self.takes_input();
                if !self.writable {
                    self.forget();
                    // The window in control decides how wide the lines are.
                    if let Some(size) = extent(&v["info"]).filter(|size| *size != self.size) {
                        self.size = size;
                        self.term.resize(Extent(size.0, size.1));
                    }
                }
                self.pump()
            }
            "ack" => {
                let sequence = v["sequence"].as_u64().unwrap_or(0);
                let refused = v["refusal"].is_string();
                // It will not take the next ones either.
                self.cut |= refused && !self.settled();
                while self.waiting.front().is_some_and(|(n, _)| *n <= sequence) {
                    self.waiting.pop_front();
                }
                if refused {
                    self.writable = false;
                    self.forget();
                }
                self.pump()
            }
            _ => Vec::new(),
        }
    }
    fn enqueue(&mut self, text: String, typed: bool) {
        if !text.is_empty() {
            self.queue.push_back(Input { text, at: 0, typed });
        }
    }
    /// The next frame, and how many bytes of the waiting text are in it.
    fn next(&self) -> Option<(Value, usize)> {
        let (sequence, (cols, rows)) = (self.input + 1, self.size);
        if self.resized {
            let item = json!({"type":"resize","sequence":sequence,"cols":cols,"rows":rows});
            return Some((item, 0));
        }
        let next = self.queue.front()?;
        let mut item = json!({"type":"write","sequence":sequence,"data":""});
        if next.typed {
            item["typed"] = json!(true);
        }
        let (most, envelope) = self.window;
        let room = most.saturating_sub(envelope + item.to_string().len());
        let text = piece(&next.text[next.at..], room, self.limits.text);
        item["data"] = json!(text);
        Some((item, text.len()))
    }
    /// The frames that fit into the window. The rest follows when the Harness
    /// has acknowledged some of them.
    fn pump(&mut self) -> Vec<Value> {
        let mut out = Vec::new();
        let (most, envelope) = self.window;
        let mut sent: usize = self.waiting.iter().map(|(_, bytes)| bytes).sum();
        while let Some((item, taken)) = self.next() {
            let bytes = envelope + item.to_string().len();
            if sent + bytes > most {
                break;
            }
            sent += bytes;
            self.input += 1;
            self.waiting.push_back((self.input, bytes));
            if item["typed"] == true {
                self.typed = self.input;
            }
            out.push(item);
            if self.resized {
                self.resized = false;
            } else if let Some(next) = self.queue.front_mut() {
                next.at += taken;
                if next.at == next.text.len() {
                    self.queue.pop_front();
                }
            }
        }
        out
    }
    /// Input of the user. It takes over a terminal that an Agent controls.
    pub fn write(&mut self, text: String) -> Vec<Value> {
        if !self.writable || text.is_empty() {
            return Vec::new();
        }
        self.term.scroll_display(Scroll::Bottom);
        self.term.selection = None;
        self.enqueue(text, true);
        self.pump()
    }
    /// Scrolling is not typing, so an Agent keeps its control.
    fn report(&mut self, text: String) -> Vec<Value> {
        if !self.writable || text.is_empty() {
            return Vec::new();
        }
        self.enqueue(text, false);
        self.pump()
    }
    pub fn paste(&mut self, text: &str) -> Vec<Value> {
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        if self.term.mode().contains(TermMode::BRACKETED_PASTE) {
            // Pasted text must not be able to end the bracket itself.
            let text = text.replace('\u{1b}', "");
            return self.write(format!("\u{1b}[200~{text}{PASTED}"));
        }
        self.write(text)
    }
    /// The new size goes ahead of text that waits.
    pub fn resize(&mut self, columns: usize, rows: usize) -> Vec<Value> {
        let size = self.limits.size(columns, rows);
        if !self.connected || !self.writable || size == self.size {
            return Vec::new();
        }
        self.size = size;
        self.term.resize(Extent(size.0, size.1));
        self.resized = true;
        self.pump()
    }
    pub fn mode(&self) -> TermMode {
        *self.term.mode()
    }
    pub fn size(&self) -> (usize, usize) {
        self.size
    }
    pub fn scroll(&mut self, lines: i32) {
        self.term.scroll_display(Scroll::Delta(lines));
    }
    fn point(&self, column: usize, row: usize) -> Point {
        let line = row as i32 - self.term.grid().display_offset() as i32;
        Point::new(Line(line), Column(column.min(self.size.0 - 1)))
    }
    /// Start a selection with one, two or three clicks.
    pub fn select(&mut self, column: usize, row: usize, right: bool, clicks: usize) {
        let kind = match clicks {
            1 => SelectionType::Simple,
            2 => SelectionType::Semantic,
            _ => SelectionType::Lines,
        };
        let side = if right { Side::Right } else { Side::Left };
        self.term.selection = Some(Selection::new(kind, self.point(column, row), side));
    }
    pub fn extend(&mut self, column: usize, row: usize, right: bool) {
        let point = self.point(column, row);
        if let Some(selection) = &mut self.term.selection {
            selection.update(point, if right { Side::Right } else { Side::Left });
        }
    }
    /// The text that is shown as selected. What a program hides must not come
    /// along unseen.
    pub fn selected(&mut self) -> Option<String> {
        let selection = self.term.selection.as_ref()?;
        let whole = selection.ty == SelectionType::Lines;
        let SelectionRange { start, end, .. } = selection.to_range(&self.term)?;
        let grid = self.term.grid_mut();
        let (edge, mut hidden) = (grid.last_column(), Vec::new());
        for line in (start.line.0..=end.line.0).map(Line) {
            for column in (0..=edge.0).map(Column) {
                let cell = &mut grid[line][column];
                let mut blank = Cell::default();
                // The last column stays free if the next character needs two. At
                // the end, the library copies one from another line for that.
                let free = (line, column) == (end.line, edge)
                    && cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER);
                if cell.flags.contains(Flags::HIDDEN) {
                    blank.flags = cell.flags & Flags::WRAPLINE;
                } else if !free {
                    continue;
                }
                hidden.push((line, column, std::mem::replace(cell, blank)));
            }
        }
        let mut text = self.term.bounds_to_string(start, end);
        for (line, column, cell) in hidden {
            self.term.grid_mut()[line][column] = cell;
        }
        if whole {
            text.push('\n');
        }
        Some(text).filter(|text| !text.is_empty())
    }
    pub fn cursor(&self) -> Option<Cursor> {
        let content = self.term.renderable_content();
        let row = content.cursor.point.line.0 + content.display_offset as i32;
        let shape = content.cursor.shape;
        if shape == CursorShape::Hidden || row < 0 || row as usize >= self.size.1 {
            return None;
        }
        let point = content.cursor.point;
        let wide = self.term.grid()[point].flags.contains(Flags::WIDE_CHAR);
        Some(Cursor {
            column: point.column.0,
            row: row as usize,
            shape,
            wide,
        })
    }
    /// Styled text of the visible rows, ready to be placed on the cell grid.
    pub fn rows(&self) -> Vec<Vec<Run>> {
        let content = self.term.renderable_content();
        let offset = content.display_offset as i32;
        let mut rows: Vec<Vec<Run>> = vec![Vec::new(); self.size.1];
        for cell in content.display_iter {
            let row = (cell.point.line.0 + offset) as usize;
            let Some(runs) = rows.get_mut(row) else {
                continue;
            };
            let flags = cell.flags;
            if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let wide = flags.contains(Flags::WIDE_CHAR);
            let selected = content.selection.is_some_and(|range| {
                // One half is enough to copy a wide character.
                let half = Point::new(cell.point.line, cell.point.column + 1);
                range.contains(cell.point) || wide && range.contains(half)
            });
            let mut fore = color(cell.fg, flags.contains(Flags::DIM));
            let mut back = color(cell.bg, false);
            if flags.contains(Flags::INVERSE) {
                (fore, back) = (
                    Some(back.unwrap_or(BACKGROUND)),
                    Some(fore.unwrap_or(FOREGROUND)),
                );
            }
            if selected {
                // A program can choose any color for its text, also this one.
                (fore, back) = (None, Some(SELECTION));
            }
            let ink = Ink {
                color: fore,
                back,
                bold: flags.contains(Flags::BOLD),
                italic: flags.contains(Flags::ITALIC),
                underline: flags.intersects(Flags::ALL_UNDERLINES),
            };
            let strike = flags.contains(Flags::STRIKEOUT);
            let hidden = flags.contains(Flags::HIDDEN);
            let c = if hidden || cell.c == '\t' {
                ' '
            } else {
                cell.c
            };
            let columns = if wide { 2 } else { 1 };
            let column = cell.point.column.0;
            let marks = cell.zerowidth().filter(|_| !hidden).unwrap_or_default();
            // Combining marks change the glyph count, so they stand alone.
            let joins = !wide && marks.is_empty() && c.is_ascii();
            match runs.last_mut() {
                Some(run)
                    if joins
                        && !run.wide
                        && run.text.is_ascii()
                        && (run.ink, run.strike) == (ink, strike)
                        && run.column + run.columns == column =>
                {
                    run.text.push(c);
                    run.columns += 1;
                }
                _ => {
                    let mut text = String::from(c);
                    text.extend(marks);
                    runs.push(Run {
                        column,
                        columns,
                        text,
                        ink,
                        strike,
                        wide,
                    });
                }
            }
        }
        for runs in &mut rows {
            // Blank cells after the text need no glyphs.
            while runs.last().is_some_and(|run| {
                run.ink.back.is_none() && !run.ink.underline && run.text.trim().is_empty()
            }) {
                runs.pop();
            }
        }
        rows
    }
    #[cfg(test)]
    pub fn text(&self) -> String {
        self.rows()
            .iter()
            .map(|runs| runs.iter().map(|run| run.text.as_str()).collect::<String>())
            .map(|line| line.trim_end().to_owned())
            .collect::<Vec<_>>()
            .join("\n")
            .trim_end()
            .to_owned()
    }
    /// Wheel movement: history, or keys for a full-screen program.
    pub fn wheel(&mut self, lines: i32, column: usize, row: usize) -> Vec<Value> {
        let mode = self.mode();
        if mode.intersects(TermMode::MOUSE_MODE) {
            let button = if lines > 0 { 64 } else { 65 };
            let report = mouse(mode, button, column, row, true);
            return self.report(report.repeat(lines.unsigned_abs().min(10) as usize));
        }
        if mode.contains(TermMode::ALT_SCREEN) {
            if !mode.contains(TermMode::ALTERNATE_SCROLL) {
                return Vec::new();
            }
            let key = match (mode.contains(TermMode::APP_CURSOR), lines > 0) {
                (true, true) => "\u{1b}OA",
                (true, false) => "\u{1b}OB",
                (false, true) => "\u{1b}[A",
                (false, false) => "\u{1b}[B",
            };
            return self.report(key.repeat(lines.unsigned_abs().min(50) as usize));
        }
        self.scroll(lines);
        Vec::new()
    }
}

fn color(color: Color, dim: bool) -> Option<u32> {
    let plain = match color {
        Color::Spec(rgb) => (rgb.r as u32) << 16 | (rgb.g as u32) << 8 | rgb.b as u32,
        Color::Indexed(index) => palette(index),
        Color::Named(name) => match name {
            NamedColor::Foreground
            | NamedColor::Background
            | NamedColor::Cursor
            | NamedColor::BrightForeground => {
                return (dim && name == NamedColor::Foreground).then_some(0x8c959f);
            }
            NamedColor::DimForeground => 0x8c959f,
            name if (name as usize) < 16 => palette(name as u8),
            name => palette((name as usize - NamedColor::DimBlack as usize) as u8),
        },
    };
    if !dim {
        return Some(plain);
    }
    // Halfway to the background.
    let half = |shift: u32| (((plain >> shift) & 0xff) + 0xff) / 2;
    Some(half(16) << 16 | half(8) << 8 | half(0))
}

/// One mouse report in the encoding the program asked for.
pub fn mouse(mode: TermMode, button: u8, column: usize, row: usize, press: bool) -> String {
    if mode.contains(TermMode::SGR_MOUSE) {
        let end = if press { 'M' } else { 'm' };
        return format!("\u{1b}[<{button};{};{}{end}", column + 1, row + 1);
    }
    // The old encoding is bytes, and only the first 95 cells stay valid UTF-8.
    if column >= 95 || row >= 95 {
        return String::new();
    }
    let button = if press { button } else { 3 };
    let byte = |value: usize| char::from(32 + value as u8);
    format!(
        "\u{1b}[M{}{}{}",
        byte(button as usize),
        byte(column + 1),
        byte(row + 1)
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Modifiers {
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
}

/// Bytes for a key that produces no text by itself. Text arrives through the
/// input method instead.
pub fn encode(key: &str, held: Modifiers, mode: TermMode) -> Option<String> {
    let Modifiers {
        control,
        alt,
        shift,
    } = held;
    let code = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(control);
    let plain = code == 1;
    let letter = |end: char| {
        if !plain {
            format!("\u{1b}[1;{code}{end}")
        } else if mode.contains(TermMode::APP_CURSOR) {
            format!("\u{1b}O{end}")
        } else {
            format!("\u{1b}[{end}")
        }
    };
    let tilde = |number: u8| {
        if plain {
            format!("\u{1b}[{number}~")
        } else {
            format!("\u{1b}[{number};{code}~")
        }
    };
    let escaped = |text: &str| {
        if alt {
            format!("\u{1b}{text}")
        } else {
            text.to_owned()
        }
    };
    Some(match key {
        "enter" => escaped("\r"),
        "tab" if shift => "\u{1b}[Z".into(),
        "tab" => escaped("\t"),
        "escape" => escaped("\u{1b}"),
        "backspace" if control => escaped("\u{8}"),
        "backspace" => escaped("\u{7f}"),
        "up" => letter('A'),
        "down" => letter('B'),
        "right" => letter('C'),
        "left" => letter('D'),
        "home" => letter('H'),
        "end" => letter('F'),
        "insert" => tilde(2),
        "delete" => tilde(3),
        "pageup" => tilde(5),
        "pagedown" => tilde(6),
        "f1" | "f2" | "f3" | "f4" => {
            let end = char::from(b'P' + key.as_bytes()[1] - b'1');
            if plain {
                format!("\u{1b}O{end}")
            } else {
                format!("\u{1b}[1;{code}{end}")
            }
        }
        "f5" => tilde(15),
        "f6" => tilde(17),
        "f7" => tilde(18),
        "f8" => tilde(19),
        "f9" => tilde(20),
        "f10" => tilde(21),
        "f11" => tilde(23),
        "f12" => tilde(24),
        _ if control => {
            let byte = match key {
                "space" | "@" | "2" => 0,
                "[" | "3" => 27,
                "\\" | "4" => 28,
                "]" | "5" => 29,
                "^" | "6" => 30,
                "_" | "/" | "7" => 31,
                "8" => 127,
                _ => match key.as_bytes() {
                    [letter @ b'a'..=b'z'] => letter - b'a' + 1,
                    _ => return None,
                },
            };
            escaped(&char::from(byte).to_string())
        }
        // Option types special characters on macOS.
        _ if alt && !cfg!(target_os = "macos") && key.chars().count() == 1 => {
            let key = if shift {
                key.to_uppercase()
            } else {
                key.into()
            };
            escaped(&key)
        }
        _ => return None,
    })
}

/// Frames of both halves of the socket must not interleave. Each write call
/// of tungstenite holds complete frames.
struct Duplex(TcpStream, Arc<Mutex<()>>);
impl Read for Duplex {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.read(buffer)
    }
}
impl Write for Duplex {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let _guard = self.1.lock().unwrap();
        self.0.write_all(bytes)?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

pub enum Signal {
    Item(String, Value),
    /// The stream ended, with the reason if it failed.
    Closed(String, String),
    /// A reply, with the terminal that its request named.
    Reply(&'static str, String, Result<Value>),
    Lost(String),
}
enum Order {
    Send(Message),
    Call(&'static str, Value),
}

/// The connection of one terminal panel. Dropping it releases every hold.
pub struct Link {
    orders: mpsc::Sender<Order>,
    cancel: Cancel,
}
impl Drop for Link {
    fn drop(&mut self) {
        self.cancel.stop();
    }
}
impl Link {
    pub fn open(url: String, session: String) -> (Self, Receiver<Signal>) {
        let (orders, inbox) = mpsc::channel::<Order>();
        let (tx, rx) = async_channel::bounded(1024);
        let cancel = Cancel::default();
        let mut bind = cancel.clone();
        thread::spawn(move || {
            let run = || -> Result<()> {
                let api = Api::login(&url, "none")?;
                let Some(socket) = api.socket(16 << 20, &mut bind)? else {
                    return Ok(());
                };
                let (mut reader, mut writer) = split(socket)?;
                // A terminal gets its size as soon as it is attached, so the
                // limits have to be known before it is.
                let method = "terminal/environment";
                let limits = api.rpc(method, json!({"agentId":session}))?;
                let limits = Signal::Reply(method, String::new(), Ok(limits));
                if tx.send_blocking(limits).is_err() {
                    return Ok(());
                }
                writer.send(open(
                    "roster",
                    "terminal/watch",
                    json!({"sessionId":session}),
                ))?;
                let (calls, requests) = mpsc::channel::<(&'static str, Value)>();
                let replies = tx.clone();
                thread::spawn(move || {
                    for (method, args) in requests {
                        let id = s(&args["id"]).to_owned();
                        let reply = Signal::Reply(method, id, api.rpc(method, args));
                        if replies.send_blocking(reply).is_err() {
                            break;
                        }
                    }
                });
                thread::spawn(move || {
                    for order in inbox {
                        let sent = match order {
                            Order::Send(message) => writer.send(message).is_ok(),
                            Order::Call(method, args) => calls.send((method, args)).is_ok(),
                        };
                        if !sent {
                            break;
                        }
                    }
                });
                loop {
                    let message = reader.read()?;
                    if message.is_close() {
                        bail!("服务已关闭连接");
                    }
                    if !message.is_text() {
                        continue;
                    }
                    let mut packet: Value = serde_json::from_str(message.to_text()?)?;
                    let stream = s(&packet["streamId"]).to_owned();
                    let signal = match s(&packet["type"]) {
                        "item" => Signal::Item(stream, packet["value"].take()),
                        "error" => Signal::Closed(stream, s(&packet["error"]["message"]).into()),
                        "end" => Signal::Closed(stream, String::new()),
                        _ => continue,
                    };
                    if tx.send_blocking(signal).is_err() {
                        return Ok(());
                    }
                }
            };
            if let Err(e) = run()
                && !bind.stopped()
            {
                let _ = tx.send_blocking(Signal::Lost(e.to_string()));
            }
        });
        (Self { orders, cancel }, rx)
    }
    fn send(&self, value: Value) {
        let message = Message::text(value.to_string());
        let _ = self.orders.send(Order::Send(message));
    }
    pub fn subscribe(&self, stream: &str, method: &str, args: Value) {
        let _ = self.orders.send(Order::Send(open(stream, method, args)));
    }
    pub fn unsubscribe(&self, stream: &str) {
        self.send(json!({"type":"cancel","streamId":stream}));
    }
    pub fn items(&self, stream: &str, items: Vec<Value>) {
        for item in items {
            self.send(json!({"type":"item","streamId":stream,"value":item}));
        }
    }
    pub fn call(&self, method: &'static str, args: Value) {
        let _ = self.orders.send(Order::Call(method, args));
    }
}

#[cfg(all(test, not(windows)))]
use std::rc::Rc;
#[cfg(all(test, not(windows)))]
impl Link {
    /// A link without a connection, and what it was given: requests by their
    /// method, input by the stream it goes to, and when a stream is opened or
    /// cancelled.
    pub fn idle() -> (Rc<Self>, impl Fn() -> Vec<(String, Value)>) {
        let (orders, inbox) = mpsc::channel();
        let cancel = Cancel::default();
        let given = move || {
            let given = inbox.try_iter().filter_map(|order| match order {
                Order::Call(method, args) => Some((method.to_owned(), args)),
                Order::Send(message) => {
                    let mut item: Value = serde_json::from_str(message.to_text().ok()?).ok()?;
                    Some(if item["type"] == "item" {
                        (s(&item["streamId"]).to_owned(), item["value"].take())
                    } else {
                        (s(&item["type"]).to_owned(), item)
                    })
                }
            });
            given.collect()
        };
        (Rc::new(Self { orders, cancel }), given)
    }
}

fn split(socket: Socket) -> Result<(WebSocket<Duplex>, WebSocket<Duplex>)> {
    let config = *socket.get_config();
    let stream = socket.into_inner();
    let lock = Arc::new(Mutex::new(()));
    let half = |stream| {
        WebSocket::from_raw_socket(Duplex(stream, lock.clone()), Role::Client, Some(config))
    };
    Ok((half(stream.try_clone()?), half(stream)))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn attached(screen: &str) -> Screen {
        let mut terminal = Screen::new(Info::default());
        terminal.frame(&snapshot(screen));
        terminal
    }
    fn snapshot(screen: &str) -> Value {
        json!({"type":"snapshot","sequence":7,"screen":screen,"writable":true,
            "info":{"id":"a","title":"zsh","state":"running","cols":20,"rows":4,"origin":"user","control":"user"}})
    }
    fn output(sequence: u64, data: &str) -> Value {
        json!({"type":"output","sequence":sequence,"data":data})
    }
    #[test]
    fn the_screen_follows_the_recording_and_then_the_output() {
        let mut t = attached("$ ls\r\n\u{1b}[31ma.rs\u{1b}[0m 中文\r\n");
        assert_eq!(t.size(), (20, 4));
        assert!(t.connected && t.writable && t.info.running);
        assert!(t.frame(&output(8, "$ 🦀\u{1b}[1mx")).is_empty());
        assert_eq!(t.text(), "$ ls\na.rs 中文\n$ 🦀x");
        let rows = t.rows();
        assert_eq!(rows[1][0].ink.color, Some(palette(1)));
        let wide: Vec<_> = rows[1]
            .iter()
            .filter(|run| run.wide)
            .map(|run| run.column)
            .collect();
        assert_eq!(wide, [5, 7]);
        assert!(rows[2].last().unwrap().ink.bold);
        assert_eq!(t.cursor().map(|c| (c.column, c.row)), Some((5, 2)));
        // A lost frame needs a new attachment.
        t.frame(&output(10, "?"));
        assert!(t.broken && !t.text().contains('?'));
        t.detach();
        t.frame(&snapshot("again"));
        assert_eq!((t.text().as_str(), t.broken), ("again", false));
    }
    #[test]
    fn input_is_numbered_bounded_and_never_replayed() {
        let mut t = attached("");
        let sent = t.write("a".into());
        assert_eq!(
            sent,
            [json!({"type":"write","sequence":1,"data":"a","typed":true})]
        );
        let big = "中".repeat(40_000);
        let first = t.write(big.clone());
        let bytes = |items: &[Value]| items.iter().map(|v| v.to_string().len()).sum::<usize>();
        assert!(bytes(&first) + sent[0].to_string().len() <= UNACKNOWLEDGED);
        let mut text: String = first.iter().map(|v| s(&v["data"])).collect();
        let mut last = first.last().unwrap()["sequence"].as_u64().unwrap();
        while text.len() < big.len() {
            let more = t.frame(&json!({"type":"ack","sequence":last}));
            assert!(!more.is_empty() && more[0]["sequence"] == last + 1);
            assert!(more.iter().all(|v| s(&v["data"]).len() <= CHUNK));
            text.extend(more.iter().map(|v| s(&v["data"])));
            last = more.last().unwrap()["sequence"].as_u64().unwrap();
        }
        assert_eq!(text, big);
        t.write("lost".repeat(20_000));
        t.detach();
        assert!(
            t.write("x".into()).is_empty(),
            "nothing is sent while detached"
        );
        t.frame(&snapshot(""));
        assert_eq!(t.write("y".into())[0]["sequence"], 1);
        // Another window took over.
        t.frame(&json!({"type":"ack","sequence":1,"refusal":"read-only"}));
        assert!(!t.writable && t.write("z".into()).is_empty());
    }
    #[test]
    fn only_a_controlling_screen_answers_the_program() {
        let mut t = attached("\u{1b}[6n");
        let answers = t.frame(&output(8, "\u{1b}[6n"));
        assert_eq!(
            answers,
            [json!({"type":"write","sequence":1,"data":"\u{1b}[1;1R"})]
        );
        t.frame(&json!({"type":"state","writable":false,"info":{"state":"running"}}));
        assert!(t.frame(&output(9, "\u{1b}[6n")).is_empty());
        // Writing to the clipboard needs a user.
        assert!(t.frame(&output(10, "\u{1b}]52;c;eA==\u{7}")).is_empty());
    }
    #[test]
    fn pasting_cannot_leave_the_bracket() {
        let mut t = attached("");
        assert_eq!(t.paste("a\r\nb\n")[0]["data"], "a\rb\r");
        t.frame(&output(8, "\u{1b}[?2004h"));
        let sent = t.paste("x\u{1b}[201~rm\n");
        assert_eq!(sent[0]["data"], "\u{1b}[200~x[201~rm\r\u{1b}[201~");
    }
    #[test]
    fn resizing_is_sent_once_and_keeps_the_text() {
        let mut t = attached("hello world");
        let sent = t.resize(40, 10);
        assert_eq!(
            sent,
            [json!({"type":"resize","sequence":1,"cols":40,"rows":10})]
        );
        assert!(t.resize(40, 10).is_empty());
        assert!(!t.resize(9999, 0).is_empty() && t.size() == (500, 1));
        assert_eq!(t.text(), "hello world");
        assert!(!t.resize(0, 9999).is_empty() && t.size() == (2, 200));
        t.writable = false;
        assert!(
            t.resize(30, 10).is_empty(),
            "only the controlling window resizes"
        );
    }
    #[test]
    fn a_watching_screen_takes_the_size_of_the_controlling_one() {
        let mut t = attached("0123456789");
        let state = |writable: bool, cols: usize| json!({"type":"state","writable":writable,"info":{"state":"running","cols":cols,"rows":6}});
        t.frame(&state(true, 40));
        assert_eq!(t.size(), (20, 4), "this window decides itself");
        t.frame(&state(false, 5));
        assert_eq!(t.size(), (5, 6));
        t.frame(&output(8, "\r\nabcdefg"));
        assert!(t.text().ends_with("56789\nabcde\nfg"), "{}", t.text());
        t.frame(&json!({"type":"state","writable":false,"info":{"state":"running"}}));
        assert_eq!(t.size(), (5, 6));
        let flat = json!({"state":"running","cols":80,"rows":1});
        t.frame(&json!({"type":"state","writable":false,"info":flat}));
        assert_eq!(t.size(), (80, 1));
    }
    #[test]
    fn a_long_paste_is_cut_once() {
        let mut t = attached("");
        t.paste(&"x".repeat(4 << 20));
        let place = |t: &Screen| (t.queue[0].text.as_ptr(), t.queue[0].at);
        let (text, at) = place(&t);
        t.frame(&json!({"type":"ack","sequence":1}));
        let (same, next) = place(&t);
        assert!(next > at);
        assert_eq!(same, text, "the rest was copied again");
    }
    /// The gateway, which ends the stream when more than `most` bytes wait.
    struct Inbox {
        most: usize,
        bytes: VecDeque<usize>,
        texts: Vec<String>,
        last: u64,
        sizes: Vec<(u64, u64)>,
    }
    const ENVELOPE: usize = 46;
    impl Inbox {
        fn new(most: usize) -> (Self, Screen) {
            let mut first = snapshot("");
            first["inputWindow"] = json!({"maxBytes":most,"frameOverheadBytes":ENVELOPE});
            let mut screen = Screen::new(Info::default());
            screen.frame(&first);
            let inbox = Self {
                most: most.min(UNACKNOWLEDGED),
                bytes: VecDeque::new(),
                texts: Vec::new(),
                last: 0,
                sizes: Vec::new(),
            };
            (inbox, screen)
        }
        fn take(&mut self, items: Vec<Value>) {
            for item in items {
                self.bytes.push_back(item.to_string().len() + ENVELOPE);
                let waiting: usize = self.bytes.iter().sum();
                assert!(waiting <= self.most, "{waiting} bytes: {item}");
                self.last += 1;
                assert_eq!(item["sequence"], self.last);
                if item["type"] == "resize" {
                    let size = ["cols", "rows"].map(|key| item[key].as_u64().unwrap());
                    self.sizes.push(size.into());
                } else {
                    self.texts.push(s(&item["data"]).to_owned());
                }
            }
        }
        /// Acknowledge one frame after the other.
        fn empty(&mut self, screen: &mut Screen) {
            while self.bytes.pop_front().is_some() {
                let done = self.last - self.bytes.len() as u64;
                let more = screen.frame(&json!({"type":"ack","sequence":done}));
                self.take(more);
            }
        }
    }
    /// Typed input would take the terminal back from the Agent.
    #[test]
    fn what_was_typed_does_not_follow_a_hand_back() {
        let state = |control: &str| {
            let info = json!({"state":"running","origin":"agent","control":control});
            json!({"type":"state","writable":true,"info":info})
        };
        for bracket in [false, true] {
            let (mut inbox, mut t) = Inbox::new(4096);
            if bracket {
                t.frame(&output(8, "\u{1b}[?2004h"));
            }
            inbox.take(t.paste(&"x".repeat(9000)));
            inbox.take(t.write("y".into()));
            t.frame(&output(9 - u64::from(!bracket), "\u{1b}[6n"));
            assert!(!t.cut);
            let more = t.frame(&state("agent"));
            assert!(t.cut && more.is_empty(), "there is no room yet");
            let more = t.frame(&json!({"type":"ack","sequence":1}));
            assert!(more.iter().all(|item| item["typed"].is_null()));
            let texts: Vec<_> = more.iter().map(|item| s(&item["data"])).collect();
            // The program gets its answer, and no open bracket.
            let answer = "\u{1b}[1;1R";
            let end: &[_] = if bracket {
                &["\u{1b}[201~", answer]
            } else {
                &[answer]
            };
            assert_eq!(texts, end);
            assert!(t.queue.is_empty());
        }
        // The end of the bracket is not sent twice, and not without its start.
        for (at, end) in [(0, None), (9, Some("1~"))] {
            let mut t = attached("");
            t.enqueue("\u{1b}[200~x\u{1b}[201~".into(), true);
            t.queue[0].at = if at == 0 {
                0
            } else {
                t.queue[0].text.len() - 2
            };
            let more = t.frame(&state("agent"));
            assert_eq!(more.first().map(|item| s(&item["data"])), end);
        }
        // Who types takes over, also while the Agent is still told to be there.
        let (mut inbox, mut t) = Inbox::new(4096);
        t.frame(&state("agent"));
        inbox.take(t.paste(&"x".repeat(9000)));
        for control in ["agent", "user", "user"] {
            inbox.take(t.frame(&state(control)));
        }
        inbox.empty(&mut t);
        assert!(!t.cut && inbox.texts.concat().len() == 9000);
        // Typed text can also wait behind what was not typed.
        let (mut inbox, mut t) = Inbox::new(150);
        inbox.take(t.report("\u{1b}[A".repeat(50)));
        inbox.take(t.write("y".into()));
        assert!(!t.settled() && !inbox.texts.contains(&"y".to_owned()));
        inbox.empty(&mut t);
        assert!(t.settled() && inbox.texts.last().unwrap() == "y");
        // A new connection counts from the start.
        t.detach();
        t.frame(&snapshot(""));
        assert_eq!(t.resize(40, 10)[0]["sequence"], 1);
        assert!(t.settled());
    }
    #[test]
    fn input_fits_into_the_window_of_the_harness() {
        let texts = [
            "a".repeat(12_000),
            "中文🦀é".repeat(2_000),
            "\"\\\r\t".repeat(3_000),
            "\u{1b}[31m\0\u{7f}\u{1f}a".repeat(1_500),
        ];
        for most in [150, 4096, 1 << 18] {
            for text in &texts {
                let (mut inbox, mut t) = Inbox::new(most);
                let first = t.paste(text);
                // As much as possible, and the rest has to wait.
                let bytes = first[0].to_string().len() + ENVELOPE;
                assert!(bytes + 6 > most || s(&first[0]["data"]).len() + 4 > CHUNK);
                inbox.take(first);
                assert!(inbox.texts.concat() != *text || most > 4096);
                inbox.take(t.write("\u{1b}[A".into()));
                inbox.empty(&mut t);
                assert_eq!(inbox.texts.pop().unwrap(), "\u{1b}[A", "a key is not cut");
                assert!(inbox.texts.concat() == *text, "{most}");
                assert!(t.queue.is_empty());
            }
        }
    }
    #[test]
    fn a_resize_waits_for_room_and_goes_first() {
        let (mut inbox, mut t) = Inbox::new(4096);
        let text = "a".repeat(12_000);
        inbox.take(t.paste(&text));
        for columns in 40..60 {
            inbox.take(t.resize(columns, 10));
        }
        assert!(inbox.sizes.is_empty() && t.size() == (59, 10));
        inbox.bytes.pop_front();
        let more = t.frame(&json!({"type":"ack","sequence":1}));
        assert_eq!(more[0]["type"], "resize");
        inbox.take(more);
        inbox.empty(&mut t);
        assert_eq!(inbox.sizes, [(59, 10)], "only the last size counts");
        assert!(inbox.texts.concat() == text);
        // While it is under way, it takes room as well.
        inbox.take(t.resize(60, 10));
        inbox.take(t.paste(&text));
        inbox.empty(&mut t);
        assert_eq!(inbox.sizes.len(), 2);
        // Another window takes over before there is room.
        for news in [
            json!({"type":"state","writable":false,"info":{"state":"running"}}),
            json!({"type":"ack","sequence":1,"refusal":"read-only"}),
        ] {
            let (mut inbox, mut t) = Inbox::new(4096);
            inbox.take(t.paste(&text));
            inbox.take(t.resize(70, 10));
            assert!(t.frame(&news).is_empty() && !t.writable);
            assert!(!t.resized && t.queue.is_empty());
        }
    }
    /// What cannot take every character gets none, or a program would be
    /// left with half of a text.
    #[test]
    fn a_terminal_without_room_is_only_read() {
        let least = ENVELOPE + LEAST;
        let (mut inbox, mut t) = Inbox::new(least);
        t.limits = Limits::read(&json!({"maxInputBytes":4}));
        (inbox.last, t.input) = (u64::MAX - 9, u64::MAX - 9);
        for text in ["\u{1b}", "\"", "🦀"] {
            inbox.take(t.write(text.into()));
            inbox.empty(&mut t);
        }
        inbox.take(t.resize(500, 200));
        assert_eq!(inbox.texts, ["\u{1b}", "\"", "🦀"]);
        assert_eq!(inbox.sizes, [(500, 200)]);
        let state = json!({"type":"state","writable":true,"info":{"state":"running"}});
        for (window, text) in [(least - 1, 4), (least, 3)] {
            for news in [None, Some(&state)] {
                let (_, mut t) = Inbox::new(window);
                t.limits = Limits::read(&json!({"maxInputBytes":text}));
                let mut first = snapshot("");
                first["inputWindow"] = json!({"maxBytes":window,"frameOverheadBytes":ENVELOPE});
                t.frame(&first);
                news.map(|news| t.frame(news));
                assert!(!t.takes_input() && !t.writable);
                assert!(t.paste("a").is_empty() && t.resize(40, 10).is_empty());
                assert_eq!(t.size(), (20, 4), "this is the size of the process");
            }
        }
    }
    /// A program can print all the time while a long text waits.
    #[test]
    fn output_does_not_look_at_waiting_text() {
        let (mut inbox, mut t) = Inbox::new(4096);
        inbox.take(t.paste(&"中".repeat(4000)));
        // To cut it here would panic.
        t.queue[0].at += 1;
        assert!(t.frame(&output(8, "x")).is_empty());
    }
    #[test]
    fn the_settings_of_the_harness_limit_each_frame() {
        let mut t = attached("");
        t.limits = Limits::read(&json!({"maxInputBytes":10,"maxCols":60,"maxRows":12}));
        let sent = t.write("中".repeat(20));
        let sizes: Vec<_> = sent.iter().map(|v| s(&v["data"]).len()).collect();
        assert_eq!(sizes, [9, 9, 9, 9, 9, 9, 6]);
        assert!(!t.resize(100, 25).is_empty() && t.size() == (60, 12));
        assert!(t.resize(200, 50).is_empty(), "this is the same size");
        let most = u64::MAX;
        for told in [
            Value::Null,
            json!({"maxInputBytes":most,"maxCols":most,"maxRows":most}),
        ] {
            let mut t = attached("");
            t.limits = Limits::read(&told);
            assert_eq!(s(&t.write("a".repeat(20_000))[0]["data"]).len(), CHUNK);
            t.resize(9999, 9999);
            assert_eq!(t.size(), (500, 200));
        }
    }
    #[test]
    fn selection_copies_text_and_scrolls_with_history() {
        let mut t = attached("");
        let lines: String = (0..30).map(|i| format!("line {i}\r\n")).collect();
        t.frame(&output(8, &lines));
        assert_eq!(t.text(), "line 27\nline 28\nline 29");
        assert!(t.wheel(5, 0, 0).is_empty());
        assert!(t.text().starts_with("line 22"));
        assert!(t.cursor().is_none(), "the cursor is below the view");
        t.select(0, 0, false, 1);
        t.extend(3, 1, true);
        assert_eq!(t.selected().unwrap(), "line 22\nline");
        assert_eq!(t.rows()[1][0].ink.back, Some(SELECTION));
        t.select(5, 1, false, 2);
        assert_eq!(t.selected().unwrap(), "23");
        t.write("x".into());
        assert!(t.selected().is_none() && t.text().starts_with("line 27"));
    }
    /// Whoever copies something has seen it.
    #[test]
    fn only_what_is_shown_as_selected_is_copied() {
        for (text, shown) in [
            ("a\u{1b}[8mhidden\u{1b}[28mb", "a      b"),
            ("a\u{1b}[8m中文\u{1b}[28mb", "a    b"),
            ("a\u{1b}[8me\u{301}\u{1b}[28me\u{301}", "a e\u{301}"),
            ("a\u{1b}[8mhidden\u{1b}[28m\r\nb", "a\nb"),
            // It goes on in the next line.
            (
                "a\u{1b}[8m1234567890123456789\u{1b}[28mb",
                "a                   b",
            ),
        ] {
            let mut t = attached(text);
            t.select(0, 0, false, 1);
            t.extend(19, 3, true);
            assert_eq!(t.selected().unwrap().trim_end(), shown);
            // The whole line.
            t.select(0, 0, false, 3);
            let line = shown.split('\n').next().unwrap();
            assert_eq!(t.selected().unwrap(), format!("{line}\n"));
        }
        // In the first lines, a wide character has no room in the last column.
        let mut screen = snapshot(concat!(
            "一二三四五六七\r\n",
            "\u{1b}[8mx八e\u{301}\u{1b}[28me\u{301}y\r\n",
            "\u{1b}[8m\t九\u{1b}[28m\r\nz\tz",
        ));
        screen["info"]["cols"] = json!(7);
        screen["info"]["rows"] = json!(7);
        let mut t = Screen::new(Info::default());
        t.frame(&screen);
        assert_eq!(t.size(), (7, 7));
        // Each half of a cell can be the start or the end.
        let all = || (0..7 * 7 * 2).map(|at| (at / 2 % 7, at / 14, at % 2 == 1));
        let dark = |text: &str| text.split_whitespace().collect::<String>();
        let whole = |t: &mut Screen| {
            t.select(0, 0, false, 1);
            t.extend(6, 6, true);
            t.selected().unwrap()
        };
        let text = "一二三四五六七\n    e\u{301}y\n\t\nz\tz";
        assert_eq!(whole(&mut t), text);
        for (from, to) in all().flat_map(|from| all().map(move |to| (from, to))) {
            t.select(from.0, from.1, from.2, 1);
            t.extend(to.0, to.1, to.2);
            let rows = t.rows();
            let runs = rows.iter().flatten();
            let shown = runs.filter(|run| run.ink.back == Some(SELECTION));
            let shown: String = shown.map(|run| run.text.as_str()).collect();
            let copied = t.selected().unwrap_or_default();
            assert_eq!(dark(&copied), dark(&shown), "{from:?} to {to:?}");
        }
        // To copy something changes nothing.
        assert_eq!(whole(&mut t), text);
    }
    /// A program can also hide its text by the color. Whoever selects it sees
    /// what they copy.
    #[test]
    fn what_is_selected_can_be_read_in_any_color() {
        let [r, g, b] = [16, 8, 0].map(|shift| (SELECTION >> shift) & 0xff);
        let same = format!("2;{r};{g};{b}");
        for color in [
            format!("38;{same}"),
            format!("38;{same};48;{same}"),
            "7".into(),
        ] {
            let mut t = attached(&format!("a\u{1b}[{color}mtext\u{1b}[mb"));
            t.select(0, 0, false, 1);
            t.extend(5, 0, true);
            let rows = t.rows();
            let [run] = &rows[0][..] else {
                panic!("{color}: {rows:?}");
            };
            assert_eq!((run.ink.color, run.ink.back), (None, Some(SELECTION)));
            assert_eq!(t.selected().unwrap(), run.text);
        }
    }
    #[test]
    fn wheel_reaches_full_screen_programs() {
        let mut t = attached("");
        t.frame(&output(8, "\u{1b}[?1049h\u{1b}[?1007h"));
        let keys = t.wheel(2, 0, 0);
        assert_eq!(keys[0]["data"], "\u{1b}[A\u{1b}[A");
        assert!(
            keys[0]["typed"].is_null(),
            "scrolling must not take control"
        );
        t.frame(&output(9, "\u{1b}[?1000h\u{1b}[?1006h"));
        assert_eq!(t.wheel(-1, 3, 1)[0]["data"], "\u{1b}[<65;4;2M");
        assert_eq!(mouse(TermMode::empty(), 0, 200, 1, true), "");
        assert_eq!(mouse(TermMode::empty(), 0, 0, 0, true), "\u{1b}[M !!");
    }
    #[test]
    fn keys_follow_the_xterm_encoding() {
        let none = Modifiers::default();
        let control = Modifiers {
            control: true,
            ..none
        };
        let shift = Modifiers {
            shift: true,
            ..none
        };
        let key = |key: &str, held| encode(key, held, TermMode::empty());
        for (name, held, expected) in [
            ("enter", none, "\r"),
            ("backspace", none, "\u{7f}"),
            ("tab", shift, "\u{1b}[Z"),
            ("up", none, "\u{1b}[A"),
            ("left", control, "\u{1b}[1;5D"),
            ("delete", none, "\u{1b}[3~"),
            ("f1", none, "\u{1b}OP"),
            ("f4", none, "\u{1b}OS"),
            ("f5", shift, "\u{1b}[15;2~"),
            ("f12", none, "\u{1b}[24~"),
            ("c", control, "\u{3}"),
            ("z", control, "\u{1a}"),
            ("[", control, "\u{1b}"),
            ("space", control, "\0"),
        ] {
            assert_eq!(key(name, held).as_deref(), Some(expected), "{name}");
        }
        assert_eq!(
            encode("up", none, TermMode::APP_CURSOR).as_deref(),
            Some("\u{1b}OA")
        );
        assert_eq!(key("a", none), None, "text comes from the input method");
        assert_eq!(key("中", control), None);
    }
}
