//! Prepared lines for tool output: code, diffs, terminal colors and JSON.
//! Built once when a card or the inspector opens, then drawn as fixed-height
//! rows, so a long log costs no more per frame than a short one.
use crate::{
    calls::Call,
    highlight::{self, Painter},
    timeline::s,
};
use gpui::SharedString;
use serde_json::Value;
use similar::{ChangeTag, TextDiff};
use std::{ops::Range, sync::Arc};

/// Longer lines are cut on screen. Copying always returns the full text.
const WIDTH: usize = 2000;
const MAX_COLORED: usize = 512 * 1024;
/// A line diff is quadratic in the worst case.
const MAX_DIFF: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tint {
    #[default]
    Plain,
    Added,
    Removed,
    Muted,
    Error,
    Title,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ink {
    pub color: Option<u32>,
    pub back: Option<u32>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Line {
    pub number: Option<u32>,
    pub tint: Tint,
    pub text: SharedString,
    pub inks: Vec<(Range<usize>, Ink)>,
    /// The end is missing.
    pub cut: bool,
}
impl Line {
    fn new(text: &str, tint: Tint) -> Self {
        let text = text.trim_end_matches(['\n', '\r']);
        let mut shown = text.replace('\t', "    ");
        let cut = shown.len() > WIDTH;
        if cut {
            shown.truncate(shown.floor_char_boundary(WIDTH));
            shown.push('…');
        }
        Self {
            tint,
            cut,
            text: shown.into(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Sheet {
    pub lines: Vec<Line>,
    pub added: usize,
    pub removed: usize,
    /// Text for the clipboard.
    pub copy: Arc<str>,
}

impl Sheet {
    /// Whether the end of a line is missing.
    pub fn is_cut(&self) -> bool {
        self.lines.iter().any(|line| line.cut)
    }
    fn extend(&mut self, other: Self) {
        self.lines.extend(other.lines);
        self.added += other.added;
        self.removed += other.removed;
    }
    fn title(&mut self, text: &str) {
        self.lines.push(Line::new(text, Tint::Title));
    }
    pub fn plain(text: &str, tint: Tint) -> Self {
        Self {
            lines: text.lines().map(|line| Line::new(line, tint)).collect(),
            copy: text.into(),
            ..Self::default()
        }
    }
    pub fn code(text: &str, language: &str, first: Option<u32>) -> Self {
        let mut painter = (text.len() <= MAX_COLORED)
            .then(|| Painter::new(language))
            .flatten();
        let lines = text
            .split_inclusive('\n')
            .enumerate()
            .map(|(i, line)| {
                let mut row = colored(line, painter.as_mut(), Tint::Plain);
                row.number = first.map(|first| first + i as u32);
                row
            })
            .collect();
        Self {
            lines,
            copy: text.into(),
            ..Self::default()
        }
    }
    pub fn json(value: &Value) -> Self {
        let text = serde_json::to_string_pretty(value).unwrap_or_default();
        Self::code(&text, "json", None)
    }
    /// Arguments and results are JSON more often than not.
    pub fn json_or_text(text: &str) -> Self {
        match serde_json::from_str::<Value>(text) {
            Ok(value) if value.is_object() || value.is_array() => Self {
                copy: text.into(),
                ..Self::json(&value)
            },
            _ => Self::terminal(text),
        }
    }
    pub fn diff(old: &str, new: &str, language: &str) -> Self {
        let mut sheet = Self::default();
        if old.len() + new.len() > MAX_DIFF {
            for (text, tint) in [(old, Tint::Removed), (new, Tint::Added)] {
                sheet.lines.extend(Self::plain(text, tint).lines);
            }
        } else {
            let diff = TextDiff::from_lines(old, new);
            // Each side keeps its own parser state.
            let mut painters = [Painter::new(language), Painter::new(language)];
            let mut paint =
                |side: usize, line: &str, tint| colored(line, painters[side].as_mut(), tint);
            let mut hidden = 0;
            let changes: Vec<_> = diff.iter_all_changes().collect();
            for (i, change) in changes.iter().enumerate() {
                let text = change.value();
                let mut line = match change.tag() {
                    ChangeTag::Delete => paint(0, text, Tint::Removed),
                    ChangeTag::Insert => paint(1, text, Tint::Added),
                    ChangeTag::Equal => {
                        paint(0, text, Tint::Plain);
                        paint(1, text, Tint::Plain)
                    }
                };
                match change.tag() {
                    ChangeTag::Delete => sheet.removed += 1,
                    ChangeTag::Insert => sheet.added += 1,
                    ChangeTag::Equal => {
                        let near = changes[i.saturating_sub(3)..(i + 4).min(changes.len())]
                            .iter()
                            .any(|other| other.tag() != ChangeTag::Equal);
                        if !near {
                            hidden += 1;
                            continue;
                        }
                    }
                }
                if hidden > 0 {
                    let gap = format!("⋯ {hidden} 行未变化");
                    sheet.lines.push(Line::new(&gap, Tint::Muted));
                    hidden = 0;
                }
                line.number = change
                    .new_index()
                    .or(change.old_index())
                    .map(|index| index as u32 + 1);
                sheet.lines.push(line);
            }
            if hidden > 0 {
                let gap = format!("⋯ {hidden} 行未变化");
                sheet.lines.push(Line::new(&gap, Tint::Muted));
            }
        }
        sheet.copy = new.into();
        sheet
    }
    /// Command output with its SGR colors. Other control sequences are dropped.
    pub fn terminal(text: &str) -> Self {
        let mut pen = Ink::default();
        let lines = text
            .split_inclusive('\n')
            .map(|line| terminal_line(line, &mut pen))
            .collect();
        Self {
            lines,
            copy: plain_text(text).into(),
            ..Self::default()
        }
    }
}

fn colored(line: &str, painter: Option<&mut Painter>, tint: Tint) -> Line {
    let spans = painter.map_or_else(Vec::new, |painter| painter.paint(line));
    let mut row = Line::new(line, tint);
    // Expanding tabs moves the ranges. Tabs only lead a line in practice.
    let tabs = |at: usize| line[..at].matches('\t').count() * 3;
    let end = row.text.len();
    row.inks = spans
        .into_iter()
        .map(|(range, tone)| {
            let ink = Ink {
                color: Some(tone.color()),
                ..Ink::default()
            };
            let start = (range.start + tabs(range.start)).min(end);
            (start..(range.end + tabs(range.end)).min(end), ink)
        })
        .filter(|(range, _)| {
            !range.is_empty()
                && row.text.is_char_boundary(range.start)
                && row.text.is_char_boundary(range.end)
        })
        .collect();
    row
}

/// The 256 color palette, tuned for a white background in the first eight.
pub fn palette(index: u8) -> u32 {
    const BASE: [u32; 16] = [
        0x24292e, 0xc62828, 0x1a7f37, 0x9a6700, 0x0550ae, 0x8250df, 0x1b7c83, 0x6e7781, 0x57606a,
        0xd1242f, 0x2da44e, 0xbf8700, 0x218bff, 0xa475f9, 0x3192aa, 0x8c959f,
    ];
    match index {
        0..=15 => BASE[index as usize],
        16..=231 => {
            let index = index as u32 - 16;
            let level = |n: u32| if n == 0 { 0 } else { 55 + n * 40 };
            level(index / 36) << 16 | level(index / 6 % 6) << 8 | level(index % 6)
        }
        _ => (8 + (index as u32 - 232) * 10) * 0x010101,
    }
}

fn select_graphics(parameters: &str, pen: &mut Ink) {
    let mut codes = parameters
        .split([';', ':'])
        .map(|code| code.parse::<u16>().unwrap_or(0));
    while let Some(code) = codes.next() {
        let mut extended = || match codes.next() {
            Some(5) => codes.next().map(|index| palette(index.min(255) as u8)),
            Some(2) => {
                let mut channel = || codes.next().map(|value| value.min(255) as u32);
                Some(channel()? << 16 | channel()? << 8 | channel()?)
            }
            _ => None,
        };
        match code {
            0 => *pen = Ink::default(),
            1 => pen.bold = true,
            3 => pen.italic = true,
            4 => pen.underline = true,
            22 => pen.bold = false,
            23 => pen.italic = false,
            24 => pen.underline = false,
            30..=37 => pen.color = Some(palette(code as u8 - 30)),
            38 => pen.color = extended(),
            39 => pen.color = None,
            40..=47 => pen.back = Some(palette(code as u8 - 40)),
            48 => pen.back = extended(),
            49 => pen.back = None,
            90..=97 => pen.color = Some(palette(code as u8 - 82)),
            100..=107 => pen.back = Some(palette(code as u8 - 92)),
            _ => (),
        }
    }
}

/// Split off one escape sequence. Returns the parameters of an SGR sequence.
fn escape(rest: &str) -> (Option<&str>, &str) {
    let bytes = rest.as_bytes();
    match bytes.get(1) {
        Some(b'[') => {
            let end = bytes[2..].iter().position(|b| (0x40..=0x7e).contains(b));
            match end {
                Some(end) => {
                    let sgr = bytes[2 + end] == b'm' && rest.is_char_boundary(2 + end);
                    (sgr.then(|| &rest[2..2 + end]), &rest[3 + end..])
                }
                None => (None, ""),
            }
        }
        Some(b']') => {
            // It ends within its line, in one of two ways.
            let line = rest.find('\n').unwrap_or(rest.len());
            let (line, next) = rest.split_at(line);
            let short = line.find(['\u{7}', '\u{9c}']);
            let long = line[2..].find("\u{1b}\\").map(|end| end + 2);
            match (short, long) {
                (Some(end), long) if long.is_none_or(|long| end < long) => {
                    (None, rest[end..].trim_start_matches(['\u{7}', '\u{9c}']))
                }
                (_, Some(end)) => (None, &rest[end + 2..]),
                _ => (None, next),
            }
        }
        Some(b) if b.is_ascii() => (None, &rest[2..]),
        _ => (None, &rest[1..]),
    }
}

fn plain_text(text: &str) -> String {
    if !text.contains('\u{1b}') {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\u{1b}') {
        out.push_str(&rest[..at]);
        rest = escape(&rest[at..]).1;
    }
    out + rest
}

fn terminal_line(line: &str, pen: &mut Ink) -> Line {
    let line = line.trim_end_matches(['\n', '\r']);
    // Progress bars redraw one line. Only the last state is left on screen.
    let mut rest = line.rsplit('\r').next().unwrap_or(line);
    let mut text = String::new();
    let mut inks: Vec<(Range<usize>, Ink)> = Vec::new();
    while !rest.is_empty() {
        let end = rest.find('\u{1b}').unwrap_or(rest.len());
        let mut start = text.len();
        for c in rest[..end].chars() {
            match c {
                '\t' => text.push_str("    "),
                '\u{8}' => {
                    text.pop();
                    // Its color goes as well. What comes next has its own.
                    let end = text.len();
                    start = start.min(end);
                    while inks.last_mut().is_some_and(|(range, _)| {
                        range.end = range.end.min(end);
                        range.start == range.end
                    }) {
                        inks.pop();
                    }
                }
                c if !c.is_control() => text.push(c),
                _ => (),
            }
        }
        if *pen != Ink::default() && text.len() > start {
            inks.push((start..text.len(), *pen));
        }
        rest = &rest[end..];
        if !rest.is_empty() {
            let (graphics, next) = escape(rest);
            if let Some(parameters) = graphics {
                select_graphics(parameters, pen);
            }
            rest = next;
        }
    }
    let mut row = Line::new(&text, Tint::Plain);
    let end = row.text.len();
    // Only the start of a long line is drawn.
    inks.retain_mut(|(range, _)| {
        range.end = range.end.min(end);
        range.start < range.end
            && row.text.is_char_boundary(range.start)
            && row.text.is_char_boundary(range.end)
    });
    row.inks = inks;
    row
}

/// The complete arguments of a call, for reading. Escaped line breaks would
/// hide what a script does.
pub fn arguments(raw: &str) -> String {
    let Ok(Value::Object(fields)) = serde_json::from_str(raw) else {
        return raw.into();
    };
    let fields = fields.iter().map(|(name, value)| match value {
        Value::String(text) if text.contains('\n') => format!("{name}:\n{text}\n"),
        Value::String(text) => format!("{name}: {text}\n"),
        value => format!("{name}: {value:#}\n"),
    });
    fields.collect()
}

/// All of a call as text, for lines that are too long to be drawn. Some of
/// them come from what the tool reports beside its output.
pub fn whole(call: &Call) -> String {
    let more = call.meta.as_ref().map(|meta| arguments(&meta.to_string()));
    let parts = [
        arguments(&call.raw),
        plain_text(&call.output),
        more.unwrap_or_default(),
    ];
    let parts = parts.into_iter().filter(|part| !part.is_empty());
    parts.collect::<Vec<_>>().join("\n")
}

/// Everything one call has to show, in the order dsh web shows it.
pub fn of_call(call: &Call) -> Sheet {
    let args: Value = serde_json::from_str(&call.raw).unwrap_or_default();
    let empty = Value::Null;
    let meta = call.meta.as_deref().unwrap_or(&empty);
    let mut sheet = Sheet::default();
    let failed = matches!(call.status, crate::calls::Status::Failed);
    match call.name.as_str() {
        "bash" | "pwsh" | "run_code" | "cua_run_code" => {
            let (code, language) = match s(&args["command"]) {
                "" => (s(&args["code"]), code_language(s(&args["code"]))),
                command => (command, if call.name == "pwsh" { "ps1" } else { "bash" }),
            };
            sheet.extend(Sheet::code(code, language, None));
            if !call.output.is_empty() {
                sheet.title("输出");
                sheet.extend(Sheet::terminal(&call.output));
            }
        }
        _ if failed => {
            sheet.extend(Sheet::json_or_text(&call.raw));
            sheet.title("错误");
            let text = if call.output.trim().is_empty() {
                call.error.as_str()
            } else {
                &call.output
            };
            sheet.extend(Sheet::plain(text, Tint::Error));
        }
        "read" if meta["lines"].is_array() => {
            let lines = meta["lines"].as_array().unwrap();
            let text = lines
                .iter()
                .map(|line| s(&line["text"]))
                .collect::<Vec<_>>()
                .join("\n");
            let first = lines
                .first()
                .and_then(|line| line["number"].as_u64())
                .unwrap_or(1) as u32;
            let language = meta["lang"]
                .as_str()
                .unwrap_or_else(|| highlight::language_for(s(&meta["path"])));
            sheet = Sheet::code(&text, language, Some(first));
        }
        "write" | "edit" | "str_replace_editor" if !diffs(meta).is_empty() => {
            let many = diffs(meta).len() > 1;
            for diff in diffs(meta) {
                let path = s(&diff["path"]);
                if many {
                    sheet.title(path);
                }
                sheet.extend(Sheet::diff(
                    s(&diff["oldText"]),
                    s(&diff["newText"]),
                    highlight::language_for(path),
                ));
            }
        }
        // Before it ran, only the arguments describe the change.
        "edit" if args["old_string"].is_string() => {
            sheet = Sheet::diff(
                s(&args["old_string"]),
                s(&args["new_string"]),
                highlight::language_for(s(&args["file_path"])),
            );
        }
        "write" => {
            let text = s(&args["content"]);
            let language = highlight::language_for(s(&args["file_path"]));
            sheet = Sheet::diff("", text, language);
        }
        "apply_patch" => {
            for line in s(&args["input"]).lines() {
                let tint = match line.as_bytes().first() {
                    Some(b'+') => Tint::Added,
                    Some(b'-') => Tint::Removed,
                    Some(b'*' | b'@') => Tint::Muted,
                    _ => Tint::Plain,
                };
                sheet.added += usize::from(tint == Tint::Added);
                sheet.removed += usize::from(tint == Tint::Removed);
                sheet.lines.push(Line::new(line, tint));
            }
        }
        "grep" if meta["files"].is_array() => {
            for file in meta["files"].as_array().into_iter().flatten() {
                let path = s(&file["path"]);
                sheet.title(path);
                let mut painter = Painter::new(highlight::language_for(path));
                for found in file["matches"].as_array().into_iter().flatten() {
                    let mut line = colored(s(&found["line"]), painter.as_mut(), Tint::Plain);
                    line.number = found["lineNumber"].as_u64().map(|n| n as u32);
                    sheet.lines.push(line);
                }
            }
        }
        "todo_write" if args["todos"].is_array() => {
            for todo in args["todos"].as_array().into_iter().flatten() {
                let (sign, tint) = match s(&todo["status"]) {
                    "completed" => ("✓", Tint::Muted),
                    "in_progress" => ("▸", Tint::Title),
                    _ => ("○", Tint::Plain),
                };
                let text = format!("{sign}  {}", s(&todo["content"]));
                sheet.lines.push(Line::new(&text, tint));
            }
        }
        "ask_user_question" => sheet = questions(&args, &call.output),
        "exit_plan_mode" => {
            sheet = Sheet::code(s(&args["plan"]), "markdown", None);
            sheet.title("结果");
            sheet.extend(Sheet::terminal(&call.output));
        }
        _ => {
            if args != Value::Null && args != serde_json::json!({}) {
                sheet.title("参数");
                sheet.extend(Sheet::json(&args));
            }
            if !call.output.is_empty() {
                sheet.title("结果");
                sheet.extend(Sheet::json_or_text(&call.output));
            }
        }
    }
    if call.status == crate::calls::Status::Interrupted {
        sheet.title("已中断，未收到结果");
    }
    sheet.copy = copy_of(call);
    sheet
}

/// What the copy button of a call takes. Needs no colors, which are slow.
pub fn copy_of(call: &Call) -> Arc<str> {
    let args: Value = serde_json::from_str(&call.raw).unwrap_or_default();
    let meta = call.meta.as_deref().unwrap_or(&Value::Null);
    match call.name.as_str() {
        "bash" | "pwsh" | "run_code" | "cua_run_code" => plain_text(&call.output).into(),
        _ if call.status == crate::calls::Status::Failed => call.output.clone(),
        "read" if meta["lines"].is_array() => {
            let lines = meta["lines"].as_array().into_iter().flatten();
            let lines: Vec<_> = lines.map(|line| s(&line["text"])).collect();
            lines.join("\n").into()
        }
        "write" | "edit" | "str_replace_editor" if !diffs(meta).is_empty() => call.raw.clone(),
        "edit" if args["old_string"].is_string() => s(&args["new_string"]).into(),
        "write" => s(&args["content"]).into(),
        "apply_patch" => s(&args["input"]).into(),
        "todo_write" if args["todos"].is_array() => call.raw.clone(),
        "ask_user_question" => questions(&args, &call.output).copy,
        "exit_plan_mode" => s(&args["plan"]).into(),
        _ => call.output.clone(),
    }
}

fn diffs(meta: &Value) -> &[Value] {
    meta["diffs"].as_array().map_or(&[], Vec::as_slice)
}
fn code_language(code: &str) -> &'static str {
    let python = ["import ", "from ", "def ", "print("]
        .iter()
        .any(|word| code.lines().any(|line| line.starts_with(word)));
    if python && !code.contains("const ") {
        "python"
    } else {
        "ts"
    }
}

/// Questions with the recorded answers. Also reads late replies.
pub fn questions(args: &Value, output: &str) -> Sheet {
    let answers: Value = serde_json::from_str(output).unwrap_or_default();
    let mut sheet = Sheet::default();
    let mut copy = String::new();
    for question in args["questions"].as_array().into_iter().flatten() {
        let text = s(&question["question"]);
        sheet.title(text);
        copy.push_str(text);
        let answer = answers["answers"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|answer| answer["id"] == question["id"]);
        let mut values: Vec<_> = answer
            .and_then(|answer| answer["selected"].as_array())
            .into_iter()
            .flatten()
            .map(s)
            .collect();
        values.extend(answer.and_then(|answer| answer["custom"].as_str()));
        let text = match (answer, values.is_empty()) {
            (None, _) => "等待回答".to_owned(),
            (_, true) => "已跳过".into(),
            _ => values.join("、"),
        };
        sheet.lines.push(Line::new(&text, Tint::Plain));
        copy.push_str(&format!("\n{text}\n\n"));
    }
    sheet.copy = copy.into();
    sheet
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calls::Calls;
    use serde_json::json;
    fn text(sheet: &Sheet) -> Vec<&str> {
        sheet.lines.iter().map(|line| line.text.as_ref()).collect()
    }
    fn valid(sheet: &Sheet) {
        for line in &sheet.lines {
            let mut end = 0;
            for (range, _) in &line.inks {
                assert!(range.start >= end && range.end <= line.text.len());
                assert!(line.text.is_char_boundary(range.start));
                assert!(line.text.is_char_boundary(range.end));
                end = range.end;
            }
        }
    }
    #[test]
    fn arguments_are_complete_and_readable() {
        let long = "x".repeat(WIDTH * 2);
        let raw = json!({"command":format!("a\nb {long}"),"timeout":5}).to_string();
        assert_eq!(
            arguments(&raw),
            format!("command:\na\nb {long}\ntimeout: 5\n")
        );
        assert_eq!(
            arguments("{\"command\": \"unfinished"),
            "{\"command\": \"unfinished"
        );
        assert!(Line::new(&long, Tint::Plain).cut && !Line::new("x", Tint::Plain).cut);
    }
    #[test]
    fn terminal_colors_and_redraws() {
        let sheet = Sheet::terminal(
            "\u{1b}[32mok\u{1b}[0m \u{1b}[1;38;5;196m坏\u{1b}[m\u{1b}]0;title\u{7}\n10%\r100%\u{1b}[K\n\u{1b}[48;2;1;2;3mx",
        );
        assert_eq!(text(&sheet), ["ok 坏", "100%", "x"]);
        assert_eq!(
            sheet.lines[0].inks[0],
            (
                0..2,
                Ink {
                    color: Some(palette(2)),
                    ..Ink::default()
                }
            )
        );
        let red = &sheet.lines[0].inks[1];
        assert!(red.1.bold && red.1.color == Some(0xff0000) && red.0 == (3..6));
        assert_eq!(sheet.lines[2].inks[0].1.back, Some(0x010203));
        assert_eq!(sheet.copy.as_ref(), "ok 坏\n10%\r100%\nx");
        for broken in [
            "\u{1b}",
            "\u{1b}[",
            "\u{1b}[1;",
            "\u{1b}]0;x",
            "\u{1b}中",
            "a\u{8}\u{8}b",
            "\u{1b}[31m红\u{8}",
        ] {
            valid(&Sheet::terminal(broken));
        }
    }
    #[test]
    fn diffs_number_the_new_file_and_fold_context() {
        let old: String = (1..=20).map(|i| format!("line {i}\n")).collect();
        let new = old.replace("line 10\n", "line ten\nextra\n");
        let sheet = Sheet::diff(&old, &new, "txt");
        assert_eq!((sheet.added, sheet.removed), (2, 1));
        assert_eq!(sheet.lines[0].text, "⋯ 6 行未变化");
        assert_eq!(sheet.lines[1].text, "line 7");
        let added: Vec<_> = sheet
            .lines
            .iter()
            .filter(|l| l.tint == Tint::Added)
            .collect();
        assert_eq!((added[0].number, added[1].number), (Some(10), Some(11)));
        assert_eq!(sheet.lines.last().unwrap().text, "⋯ 7 行未变化");
        valid(&Sheet::diff(
            "fn a() {\n\tlet x = \"中\";\n}",
            "fn a() {\n\tlet y = 1;\n}",
            "rs",
        ));
    }
    #[test]
    fn recorded_tool_results_become_readable() {
        let show = |name: &str, args: Value, result: Value| {
            let mut calls = Calls::default();
            calls.apply(&json!({"type":"tool/call","data":{"callId":"a","name":name,"arguments":args.to_string()}}));
            let mut message =
                json!({"toolCallId":"a","content":[{"type":"text","text":result["text"]}]});
            message["isError"] = result["isError"].clone();
            calls.apply(
                &json!({"type":"tool/result","data":{"message":message,"meta":result["meta"]}}),
            );
            let sheet = of_call(calls.get("a").unwrap());
            valid(&sheet);
            sheet
        };
        let read = show(
            "read",
            json!({"file_path":"/a.rs"}),
            json!({"text":"<path>","meta":{"path":"/a.rs","lang":"rs","lines":[{"number":5,"text":"fn main() {"},{"number":6,"text":"}"}]}}),
        );
        assert_eq!(text(&read), ["fn main() {", "}"]);
        assert_eq!(read.lines[0].number, Some(5));
        assert!(!read.lines[0].inks.is_empty());

        let edit = show(
            "edit",
            json!({}),
            json!({"text":"updated","meta":{"diffs":[{"path":"/a.rs","oldText":"a\n","newText":"b\n"}]}}),
        );
        assert_eq!((edit.added, edit.removed), (1, 1));
        let write = show(
            "write",
            json!({"file_path":"a.md","content":"# 记录\n\n- x\n"}),
            json!({"text":"Created","meta":{"operation":"create","diffs":[]}}),
        );
        assert_eq!((write.added, write.removed), (3, 0));

        let grep = show(
            "grep",
            json!({"pattern":"x"}),
            json!({"text":"Found","meta":{"shape":"matches","files":[{"path":"a.rs","matches":[{"lineNumber":6,"line":"let x;"}]}]}}),
        );
        assert_eq!(text(&grep), ["a.rs", "let x;"]);
        let shell = show(
            "bash",
            json!({"command":"echo boom"}),
            json!({"text":"[stderr]\nboom\n[exit code: 3]"}),
        );
        assert_eq!(
            text(&shell),
            ["echo boom", "输出", "[stderr]", "boom", "[exit code: 3]"]
        );
        let failed = show(
            "todo_write",
            json!({"todos":[]}),
            json!({"text":"Error: invalid","isError":true}),
        );
        assert_eq!(failed.lines.last().unwrap().tint, Tint::Error);
        let asked = show(
            "ask_user_question",
            json!({"questions":[{"id":"a","question":"平台？"},{"id":"b","question":"备注？"}]}),
            json!({"text":"{\"answers\":[{\"id\":\"a\",\"selected\":[\"Linux\"],\"custom\":\"x64\"},{\"id\":\"b\",\"selected\":[]}]}"}),
        );
        assert_eq!(text(&asked), ["平台？", "Linux、x64", "备注？", "已跳过"]);
        let other = show("get_goal", json!({}), json!({"text":"{\"goal\":null}"}));
        assert!(text(&other).join("").contains("\"goal\": null"));
    }
    #[test]
    fn long_lines_are_cut_only_on_screen() {
        let log = "长".repeat(5000);
        let sheet = Sheet::terminal(&log);
        assert!(sheet.lines[0].text.len() < WIDTH + 8);
        assert_eq!(sheet.copy.as_ref(), log);
    }
    /// Titles and links end in two ways. Neither takes what follows with it.
    #[test]
    fn a_link_or_title_ends_where_it_ends() {
        let link = "\u{1b}]8;;http://a\u{1b}\\";
        let end = "\u{1b}]8;;\u{1b}\\";
        let title = "\u{1b}]0;title\u{7}";
        let output = format!("{link}link{end} one{title}\n{title}two\n\u{1b}]0;open\nthree");
        let text = "link one\ntwo\n\nthree";
        assert_eq!(plain_text(&output), text);
        let sheet = Sheet::terminal(&output);
        let lines: Vec<_> = sheet.lines.iter().map(|line| line.text.as_ref()).collect();
        assert_eq!(lines.join("\n"), text);
    }
    /// The text system stops the program when two colors overlap.
    #[test]
    fn a_backspace_also_takes_the_color_back() {
        let green = |text: &str| format!("\u{1b}[32m{text}\u{1b}[39m");
        let back = "\u{8}";
        for (output, text, colored) in [
            // A progress symbol that is drawn over itself.
            (
                format!(
                    "{}{back}{}{back}{} 完成",
                    green("⠋"),
                    green("⠙"),
                    green("✔")
                ),
                "✔ 完成",
                vec![(0, 3)],
            ),
            (format!("{}{back}好", green("中文")), "中好", vec![(0, 3)]),
            (format!("中文\u{1b}[32m{back}好"), "中好", vec![(3, 6)]),
            (
                format!("{}\u{1b}[31m文\u{1b}[39m{back}{back}a", green("中")),
                "a",
                vec![],
            ),
            (format!("{}{back}{back}{back}a", green("中文")), "a", vec![]),
        ] {
            let sheet = Sheet::terminal(&output);
            let line = &sheet.lines[0];
            let ranges: Vec<_> = line
                .inks
                .iter()
                .map(|(range, _)| (range.start, range.end))
                .collect();
            assert_eq!((line.text.as_ref(), ranges), (text, colored));
        }
    }
    #[test]
    fn a_cut_line_is_complete_in_the_full_text() {
        let long = format!("{}end", "x".repeat(5000));
        let mut read = Call::new("a", "read", r#"{"file_path":"a"}"#, 1, 1);
        let lines = json!({"lines":[{"number":1,"text":long}]});
        read.meta = Some(Arc::new(lines));
        let change = r#"{"file_path":"a","old_string":"old","new_string":"new"}"#;
        let mut edit = Call::new("b", "edit", change, 1, 1);
        let (old, new) = (format!("{long}\nold"), format!("{long}\nnew"));
        let diffs = json!({"diffs":[{"path":"a","oldText":old,"newText":new}]});
        edit.meta = Some(Arc::new(diffs));
        for call in [read, edit] {
            assert!(of_call(&call).is_cut());
            assert!(whole(&call).contains(&long), "{}", call.name);
        }
    }
}
