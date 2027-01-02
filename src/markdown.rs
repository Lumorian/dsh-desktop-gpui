//! Cut an assistant reply into display blocks. Parsing runs next to the JSON
//! decoder, so drawing a row costs about as much as drawing plain text, and no
//! block can force the list to shape a complete file.
use crate::highlight::{Painter, Spans};
use crate::sheet::visible;
use crate::timeline::{BLOCK, LINES, split_point};
use gpui::SharedString;
pub use pulldown_cmark::Alignment;
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use std::{borrow::Cow, ops::Range, sync::Arc};

/// Longer code stays plain. Coloring it would delay the whole page.
const MAX_COLORED: usize = 256 * 1024;
const TABLE_ROWS: usize = 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mark {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub link: bool,
    pub math: bool,
}

/// Inline text with byte ranges into `text`, ordered and without overlap.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rich {
    pub text: SharedString,
    pub marks: Vec<(Range<usize>, Mark)>,
    pub links: Vec<(Range<usize>, SharedString)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Marker {
    Bullet,
    Number(u64),
    Task(bool),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Code {
    pub lang: SharedString,
    pub text: SharedString,
    pub spans: Spans,
    /// The complete block, shared by all rows cut from it.
    pub source: Arc<str>,
    pub first: bool,
    pub last: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Table {
    pub head: Vec<Rich>,
    pub rows: Vec<Vec<Rich>>,
    pub align: Vec<Alignment>,
    /// Relative column widths, equal for all rows cut from one table.
    pub widths: Vec<f32>,
    pub first: bool,
    pub last: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Text(Rich),
    Heading(u8, Rich),
    Code(Code),
    Table(Table),
    Rule,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub kind: Kind,
    /// List nesting. The marker is drawn left of the text at this depth.
    pub indent: u8,
    pub quote: u8,
    pub marker: Option<Marker>,
}

/// Collects one run of inline events.
#[derive(Default)]
struct Inline {
    text: String,
    marks: Vec<(Range<usize>, Mark)>,
    links: Vec<(Range<usize>, SharedString)>,
    bold: u8,
    italic: u8,
    // `10~20` is a range in Chinese text. Only a double tilde strikes.
    strike: Vec<bool>,
    target: Vec<(usize, SharedString)>,
}
impl Inline {
    fn mark(&self) -> Mark {
        Mark {
            bold: self.bold > 0,
            italic: self.italic > 0,
            strike: self.strike.contains(&true),
            link: !self.target.is_empty(),
            ..Mark::default()
        }
    }
    fn push(&mut self, text: &str, mark: Mark) {
        if text.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(text);
        if mark == Mark::default() {
            return;
        }
        match self.marks.last_mut() {
            Some((range, previous)) if range.end == start && *previous == mark => {
                range.end = self.text.len();
            }
            _ => self.marks.push((start..self.text.len(), mark)),
        }
    }
    fn take(&mut self) -> Rich {
        let this = std::mem::take(self);
        let mut rich = Rich {
            text: this.text.trim_end().to_owned().into(),
            marks: this.marks,
            links: this.links,
        };
        let end = rich.text.len();
        rich.marks.retain_mut(|(range, _)| {
            range.end = range.end.min(end);
            range.start < range.end
        });
        rich.links.retain_mut(|(range, _)| {
            range.end = range.end.min(end);
            range.start < range.end
        });
        rich.strong_beside_punctuation()
    }
}

impl Rich {
    fn slice(&self, range: Range<usize>) -> Self {
        fn cut<T: Clone>(items: &[(Range<usize>, T)], by: &Range<usize>) -> Vec<(Range<usize>, T)> {
            items
                .iter()
                .filter(|(range, _)| range.start < by.end && range.end > by.start)
                .map(|(range, value)| {
                    let start = range.start.max(by.start) - by.start;
                    (start..range.end.min(by.end) - by.start, value.clone())
                })
                .collect()
        }
        Self {
            text: self.text[range.clone()].to_owned().into(),
            marks: cut(&self.marks, &range),
            links: cut(&self.links, &range),
        }
    }
    fn split(self) -> Vec<Self> {
        let mut parts = Vec::new();
        let mut start = 0;
        while start < self.text.len() {
            let end = start + split_point(&self.text[start..]);
            if start == 0 && end == self.text.len() {
                break;
            }
            parts.push(self.slice(start..end));
            start = end;
        }
        if parts.is_empty() {
            parts.push(self);
        }
        parts
    }
    /// CommonMark leaves `**重点：**说明` alone, because a closing marker after
    /// punctuation must be followed by a space. Chinese text has none. Apply
    /// the pairs the parser left over, as dsh web does.
    fn strong_beside_punctuation(self) -> Self {
        if !self.text.contains("**") {
            return self;
        }
        let literal = |at: usize| {
            !self
                .marks
                .iter()
                .any(|(range, mark)| range.contains(&at) && (mark.code || mark.math))
        };
        let stars: Vec<_> = self
            .text
            .match_indices("**")
            .map(|(at, _)| at)
            .filter(|at| literal(*at))
            .collect();
        let mut pairs = Vec::new();
        let mut open = None;
        for at in stars {
            match open {
                Some(start)
                    if !self.text[..at].ends_with(char::is_whitespace) && at > start + 2 =>
                {
                    pairs.push((start, at));
                    open = None;
                }
                None if !self.text[at + 2..].starts_with(char::is_whitespace) => open = Some(at),
                _ => (),
            }
        }
        if pairs.is_empty() {
            return self;
        }
        let mut out = Inline::default();
        let mut links = Vec::new();
        let copy = |out: &mut Inline, links: &mut Vec<_>, range: Range<usize>, bold: bool| {
            let part = self.slice(range);
            let base = out.text.len();
            let mut at = 0;
            for (range, mark) in &part.marks {
                let plain = Mark {
                    bold,
                    ..Mark::default()
                };
                out.push(&part.text[at..range.start], plain);
                out.push(
                    &part.text[range.clone()],
                    Mark {
                        bold: bold || mark.bold,
                        ..*mark
                    },
                );
                at = range.end;
            }
            out.push(
                &part.text[at..],
                Mark {
                    bold,
                    ..Mark::default()
                },
            );
            links.extend(
                part.links
                    .into_iter()
                    .map(|(range, url)| (base + range.start..base + range.end, url)),
            );
        };
        let mut at = 0;
        for (start, end) in pairs {
            copy(&mut out, &mut links, at..start, false);
            copy(&mut out, &mut links, start + 2..end, true);
            at = end + 2;
        }
        copy(&mut out, &mut links, at..self.text.len(), false);
        Self {
            text: out.text.into(),
            marks: out.marks,
            links,
        }
    }
}

#[derive(Default)]
struct Grid {
    align: Vec<Alignment>,
    head: Vec<Rich>,
    rows: Vec<Vec<Rich>>,
    row: Vec<Rich>,
}

#[derive(Default)]
struct Builder {
    // `None` continues the block before it.
    out: Vec<(Option<usize>, Block)>,
    lists: Vec<Option<u64>>,
    quote: u8,
    marker: Option<Marker>,
    start: Option<usize>,
    inline: Inline,
    heading: Option<u8>,
    code: Option<(SharedString, String)>,
    table: Option<Grid>,
    /// Write out the characters that are not seen.
    plain: bool,
}
impl Builder {
    fn shown<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if self.plain {
            visible(text)
        } else {
            text.into()
        }
    }
    fn emit(&mut self, kinds: impl IntoIterator<Item = Kind>) {
        let mut start = self.start.take();
        let mut marker = self.marker.take();
        for kind in kinds {
            self.out.push((
                start.take(),
                Block {
                    kind,
                    indent: self.lists.len() as u8,
                    quote: self.quote,
                    marker: marker.take(),
                },
            ));
        }
    }
    fn flush(&mut self) {
        let rich = self.inline.take();
        let heading = self.heading.take();
        if rich.text.is_empty() {
            return;
        }
        self.emit(rich.split().into_iter().map(|part| match heading {
            Some(level) => Kind::Heading(level, part),
            None => Kind::Text(part),
        }));
    }
    fn begin(&mut self, at: usize) {
        self.flush();
        self.start.get_or_insert(at);
    }
    fn finish_code(&mut self) {
        let Some((lang, text)) = self.code.take() else {
            return;
        };
        let text = text.strip_suffix('\n').unwrap_or(&text);
        let source: Arc<str> = text.into();
        let mut parts = Vec::new();
        let mut rest = text;
        loop {
            let end = split_point(rest);
            parts.push(&rest[..end]);
            rest = &rest[end..];
            if rest.is_empty() {
                break;
            }
        }
        let count = parts.len();
        let kinds: Vec<_> = parts
            .into_iter()
            .enumerate()
            .map(|(i, part)| {
                Kind::Code(Code {
                    lang: lang.clone(),
                    text: part.to_owned().into(),
                    spans: Vec::new(),
                    source: source.clone(),
                    first: i == 0,
                    last: i + 1 == count,
                })
            })
            .collect();
        self.emit(kinds);
    }
    fn finish_table(&mut self) {
        let Some(grid) = self.table.take() else {
            return;
        };
        let size = |row: &Vec<Rich>| row.iter().map(|cell| cell.text.len()).sum::<usize>();
        // A cell can hold a whole file. Give up the grid before the limit.
        if size(&grid.head) > BLOCK || grid.rows.iter().any(|row| size(row) > BLOCK) {
            let lines = std::iter::once(&grid.head)
                .chain(&grid.rows)
                .map(|row| {
                    row.iter()
                        .map(|cell| cell.text.as_ref())
                        .collect::<Vec<_>>()
                        .join(" | ")
                })
                .collect::<Vec<_>>()
                .join("\n");
            let rich = Rich {
                text: lines.into(),
                ..Rich::default()
            };
            self.emit(rich.split().into_iter().map(Kind::Text));
            return;
        }
        let mut widths = vec![3_f32; grid.head.len().max(1)];
        for row in std::iter::once(&grid.head).chain(&grid.rows) {
            for (width, cell) in widths.iter_mut().zip(row) {
                // CJK takes three bytes and two columns.
                let columns = cell
                    .text
                    .chars()
                    .take(64)
                    .map(|c| if c.is_ascii() { 1. } else { 2. })
                    .sum::<f32>();
                *width = width.max(columns.min(40.));
            }
        }
        let mut chunks: Vec<Vec<Vec<Rich>>> = vec![Vec::new()];
        let mut bytes = size(&grid.head);
        for row in grid.rows {
            let length = size(&row);
            let chunk = chunks.last_mut().unwrap();
            if chunk.len() == TABLE_ROWS || (!chunk.is_empty() && bytes + length > BLOCK) {
                chunks.push(vec![row]);
                bytes = length;
            } else {
                chunk.push(row);
                bytes += length;
            }
        }
        let count = chunks.len();
        let kinds: Vec<_> = chunks
            .into_iter()
            .enumerate()
            .map(|(i, rows)| {
                Kind::Table(Table {
                    head: if i == 0 {
                        grid.head.clone()
                    } else {
                        Vec::new()
                    },
                    rows,
                    align: grid.align.clone(),
                    widths: widths.clone(),
                    first: i == 0,
                    last: i + 1 == count,
                })
            })
            .collect();
        self.emit(kinds);
    }
    fn open(&mut self, tag: Tag, range: Range<usize>, source: &str) {
        match tag {
            Tag::Paragraph | Tag::HtmlBlock => self.begin(range.start),
            Tag::Heading { level, .. } => {
                self.begin(range.start);
                self.heading = Some(match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    HeadingLevel::H3 => 3,
                    _ => 4,
                });
            }
            Tag::BlockQuote(_) => {
                self.begin(range.start);
                self.quote = self.quote.saturating_add(1);
            }
            Tag::CodeBlock(kind) => {
                self.begin(range.start);
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => self.shown(info.trim()).into_owned(),
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some((lang.into(), String::new()));
            }
            Tag::List(first) => {
                self.begin(range.start);
                self.lists.push(first);
            }
            Tag::Item => {
                self.begin(range.start);
                self.marker = Some(match self.lists.last_mut() {
                    Some(Some(number)) => {
                        *number += 1;
                        Marker::Number(*number - 1)
                    }
                    _ => Marker::Bullet,
                });
            }
            Tag::Table(align) => {
                self.begin(range.start);
                self.table = Some(Grid {
                    align,
                    ..Grid::default()
                });
            }
            Tag::FootnoteDefinition(name) => {
                self.begin(range.start);
                self.inline.push(&format!("[{name}] "), Mark::default());
            }
            Tag::Strong => self.inline.bold = self.inline.bold.saturating_add(1),
            Tag::Emphasis => self.inline.italic = self.inline.italic.saturating_add(1),
            Tag::Strikethrough => {
                let double = source[range].starts_with("~~");
                if !double {
                    let mark = self.inline.mark();
                    self.inline.push("~", mark);
                }
                self.inline.strike.push(double);
            }
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                let at = self.inline.text.len();
                self.inline.target.push((at, dest_url.into_string().into()));
            }
            _ => (),
        }
    }
    fn close(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::HtmlBlock | TagEnd::Heading(_) => self.flush(),
            TagEnd::FootnoteDefinition => self.flush(),
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.quote = self.quote.saturating_sub(1);
            }
            TagEnd::CodeBlock => self.finish_code(),
            TagEnd::Item => {
                self.flush();
                if self.marker.is_some() {
                    self.emit([Kind::Text(Rich::default())]);
                }
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
            }
            TagEnd::TableCell => {
                let cell = self.inline.take();
                if let Some(grid) = &mut self.table {
                    grid.row.push(cell);
                }
            }
            TagEnd::TableHead => {
                if let Some(grid) = &mut self.table {
                    grid.head = std::mem::take(&mut grid.row);
                }
            }
            TagEnd::TableRow => {
                if let Some(grid) = &mut self.table {
                    let row = std::mem::take(&mut grid.row);
                    grid.rows.push(row);
                }
            }
            TagEnd::Table => self.finish_table(),
            TagEnd::Strong => self.inline.bold = self.inline.bold.saturating_sub(1),
            TagEnd::Emphasis => self.inline.italic = self.inline.italic.saturating_sub(1),
            TagEnd::Strikethrough => {
                if self.inline.strike.pop() == Some(false) {
                    let mark = self.inline.mark();
                    self.inline.push("~", mark);
                }
            }
            TagEnd::Link | TagEnd::Image => {
                if let Some((start, url)) = self.inline.target.pop() {
                    if self.inline.text.len() == start {
                        let text = self.shown(&url);
                        self.inline.push(
                            &text,
                            Mark {
                                link: true,
                                ..Mark::default()
                            },
                        );
                    }
                    // A picture in a link, such as a badge, leads where the
                    // link does.
                    if self.inline.target.is_empty() {
                        self.inline.links.push((start..self.inline.text.len(), url));
                    }
                }
            }
            _ => (),
        }
    }
    fn event(&mut self, event: Event, range: Range<usize>, source: &str) {
        let mark = self.inline.mark();
        match event {
            Event::Start(tag) => self.open(tag, range, source),
            Event::End(tag) => self.close(tag),
            Event::Text(text) => {
                let text = self.shown(&text);
                match &mut self.code {
                    Some((_, code)) => code.push_str(&text),
                    None => self.inline.push(&text, mark),
                }
            }
            Event::Code(text) => self.inline.push(&text, Mark { code: true, ..mark }),
            Event::InlineMath(text) | Event::DisplayMath(text) => {
                self.inline.push(text.trim(), Mark { math: true, ..mark });
            }
            Event::SoftBreak => self.inline.push(" ", mark),
            Event::HardBreak => self.inline.push("\n", mark),
            Event::InlineHtml(html) if html.to_ascii_lowercase().starts_with("<br") => {
                self.inline.push("\n", mark);
            }
            Event::Html(html) | Event::InlineHtml(html) => self.inline.push(&html, mark),
            Event::FootnoteReference(name) => self.inline.push(&format!("[{name}]"), mark),
            Event::TaskListMarker(done) => self.marker = Some(Marker::Task(done)),
            Event::Rule => {
                self.begin(range.start);
                self.emit([Kind::Rule]);
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Bytes that were parsed so far.
    pub static PARSED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Blocks with the source each one covers. Joining the ranges gives back the
/// complete source, so copying a reply returns the original Markdown.
pub fn parse(source: &str) -> Vec<(Range<usize>, Block)> {
    read(source, Builder::default())
}
fn read(source: &str, mut builder: Builder) -> Vec<(Range<usize>, Block)> {
    #[cfg(test)]
    PARSED.set(PARSED.get() + source.len());
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_MATH;
    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        builder.event(event, range, source);
    }
    builder.flush();
    // An empty quote or a lone link definition draws nothing. Show the source.
    if builder.out.is_empty() && !source.trim().is_empty() {
        builder.inline.push(source, Mark::default());
        builder.flush();
    }
    let mut out = builder.out;
    if let Some((start, _)) = out.first_mut() {
        *start = Some(0);
    }
    let mut end = source.len();
    let mut blocks: Vec<_> = out
        .into_iter()
        .rev()
        .map(|(start, block)| {
            let start = start.unwrap_or(end);
            let range = start..end;
            end = start;
            (range, block)
        })
        .collect();
    blocks.reverse();
    blocks
}

/// Color one block. `carry` holds the state between rows of the same code.
pub fn color(block: &mut Block, carry: &mut Option<Painter>) {
    color_on(block, carry, None);
}

/// The complete lines of a code row, which keep their colors while it grows.
#[derive(Debug)]
pub struct Lines {
    lang: SharedString,
    text: String,
    spans: Spans,
    /// The state behind them.
    painter: Painter,
}

/// The same for a row that had the lines `before` the last time. Returns the
/// lines that it has now.
pub fn color_on(
    block: &mut Block,
    carry: &mut Option<Painter>,
    before: Option<Lines>,
) -> Option<Lines> {
    let Kind::Code(code) = &mut block.kind else {
        *carry = None;
        return None;
    };
    if code.first {
        *carry = if code.source.len() <= MAX_COLORED {
            Painter::new(&code.lang)
        } else {
            None
        };
    }
    let painter = carry.as_mut()?;
    let mut lines = before
        .filter(|before| before.lang == code.lang && code.text.starts_with(&before.text))
        .unwrap_or_else(|| Lines {
            lang: code.lang.clone(),
            text: String::new(),
            spans: Vec::new(),
            painter: painter.clone(),
        });
    let (from, end) = (
        lines.text.len(),
        code.text.rfind('\n').map_or(0, |at| at + 1),
    );
    let new = &code.text[from..end];
    lines.painter.paint_on(new, from, &mut lines.spans);
    lines.text.push_str(new);
    // The last line can still change.
    painter.clone_from(&lines.painter);
    code.spans.clone_from(&lines.spans);
    painter.paint_on(&code.text[end..], end, &mut code.spans);
    Some(lines)
}

/// The first blocks of a text with their colors, which are slow for long code.
pub fn colored(source: &str, most: usize) -> Vec<Block> {
    paint(parse(source).into_iter().take(most))
}
/// The same for all of a text that the user agrees to. They see every
/// character, also one that it only names, such as `&#8203;`.
pub fn agreed(source: &str) -> Vec<Block> {
    let builder = Builder {
        plain: true,
        ..Builder::default()
    };
    paint(read(&visible(source), builder).into_iter())
}
fn paint(blocks: impl Iterator<Item = (Range<usize>, Block)>) -> Vec<Block> {
    let mut carry = None;
    let blocks = blocks.map(|(_, mut block)| {
        color(&mut block, &mut carry);
        block
    });
    blocks.collect()
}

impl Block {
    /// The code of this row, unless it stands in a list or a quote.
    pub fn plain_code(&self) -> Option<&Code> {
        match &self.kind {
            Kind::Code(code) if (self.indent, self.quote) == (0, 0) => Some(code),
            _ => None,
        }
    }
    /// Its code goes on from a row before it.
    pub fn continues(&mut self) {
        if let Kind::Code(code) = &mut self.kind {
            code.first = false;
        }
    }
    /// The complete code that this row is a part of.
    #[cfg(all(test, not(windows)))]
    pub fn source(&self) -> Option<&str> {
        match &self.kind {
            Kind::Code(code) => Some(&code.source),
            _ => None,
        }
    }
    /// The block in which a plugin offers a card. The Harness reads it.
    pub fn is_card(&self) -> bool {
        matches!(&self.kind, Kind::Code(code) if {
            let word = code.lang.split(|c: char| !(c.is_alphanumeric() || "_-".contains(c)));
            word.take(1).any(|word| word.eq_ignore_ascii_case("action-card"))
        })
    }
    /// Same drawing, apart from colors that depend on the rows before it.
    pub fn same(&self, other: &Self) -> bool {
        match (&self.kind, &other.kind) {
            (Kind::Code(a), Kind::Code(b)) => {
                (&a.lang, &a.text, a.first, a.last) == (&b.lang, &b.text, b.first, b.last)
                    && (self.indent, self.quote, self.marker)
                        == (other.indent, other.quote, other.marker)
            }
            _ => self == other,
        }
    }
    #[cfg(test)]
    fn size(&self) -> (usize, usize) {
        let text = match &self.kind {
            Kind::Text(rich) | Kind::Heading(_, rich) => rich.text.to_string(),
            Kind::Code(code) => code.text.to_string(),
            Kind::Table(table) => table
                .rows
                .iter()
                .map(|row| {
                    row.iter()
                        .map(|cell| cell.text.as_ref())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n"),
            Kind::Rule => String::new(),
        };
        (text.len(), text.lines().count())
    }
}

const _: () = assert!(TABLE_ROWS <= LINES);

#[cfg(test)]
mod tests {
    use super::*;
    fn blocks(source: &str) -> Vec<Block> {
        let parsed = parse(source);
        let joined: String = parsed
            .iter()
            .map(|(range, _)| &source[range.clone()])
            .collect();
        if !parsed.is_empty() || !source.trim().is_empty() {
            assert_eq!(joined, source, "source ranges must cover the whole reply");
        }
        parsed.into_iter().map(|(_, block)| block).collect()
    }
    fn rich(source: &str) -> Rich {
        match blocks(source).remove(0).kind {
            Kind::Text(rich) | Kind::Heading(_, rich) => rich,
            other => panic!("{other:?}"),
        }
    }
    fn marked(rich: &Rich, test: impl Fn(&Mark) -> bool) -> Vec<&str> {
        rich.marks
            .iter()
            .filter(|(_, mark)| test(mark))
            .map(|(range, _)| &rich.text[range.clone()])
            .collect()
    }

    #[test]
    fn inline_styles_keep_exact_ranges() {
        let text = rich("先看 **重点**，再跑 `cargo test`，见 [文档](https://a.b/c)。~~旧~~ *斜*");
        assert_eq!(text.text, "先看 重点，再跑 cargo test，见 文档。旧 斜");
        assert_eq!(marked(&text, |m| m.bold), ["重点"]);
        assert_eq!(marked(&text, |m| m.code), ["cargo test"]);
        assert_eq!(marked(&text, |m| m.strike), ["旧"]);
        assert_eq!(marked(&text, |m| m.italic), ["斜"]);
        assert_eq!(&text.text[text.links[0].0.clone()], "文档");
        assert_eq!(text.links[0].1, "https://a.b/c");
        // A badge leads where the link around it does.
        let badge = rich("[![构建](https://a.b/c.svg)](https://a.b/ci)");
        assert_eq!(badge.links, [(0..6, "https://a.b/ci".into())]);
        // Nobody writes this, but it must not stop the program.
        rich(&format!("{}a{}", "**".repeat(300), "**".repeat(300)));
    }
    /// The source of these has no character that is hidden.
    #[test]
    fn what_the_user_agrees_to_shows_every_character() {
        let odd = "a&#x202e;b&#8203;&NoBreak;c";
        let shown = r"a\u{202e}b\u{200b}\u{2060}c";
        let texts = |block: &Block| match &block.kind {
            Kind::Text(rich) | Kind::Heading(_, rich) => vec![rich.text.clone()],
            Kind::Code(code) => vec![code.lang.clone(), code.text.clone()],
            Kind::Table(table) => {
                let cells = table.head.iter().chain(table.rows.iter().flatten());
                cells.map(|cell| cell.text.clone()).collect()
            }
            Kind::Rule => Vec::new(),
        };
        for (source, times) in [
            (format!("x **{odd}** y"), 1),
            (format!("# {odd}"), 1),
            (format!("- [{odd}](http://a.b)"), 1),
            (format!("| {odd} |\n| - |\n| {odd} |"), 2),
            (format!("![](<{odd}>)"), 1),
            (format!("```{odd}\nx\n```"), 1),
        ] {
            let all: Vec<_> = agreed(&source).iter().flat_map(texts).collect();
            let all = all.join("\n");
            assert_eq!(all.matches(shown).count(), times, "{source}: {all}");
            assert!(!all.contains(['\u{202e}', '\u{200b}', '\u{2060}']), "{all}");
        }
        let bold = agreed(&format!("x **{odd}** y"));
        let Kind::Text(bold) = &bold[0].kind else {
            panic!("{bold:?}");
        };
        assert_eq!(marked(bold, |mark| mark.bold), [shown]);
        // In code, a name is only a name.
        for (text, shown) in [(odd, odd), ("a\u{202e}b", r"a\u{202e}b")] {
            let code = agreed(&format!("`{text}`\n\n```\n{text}\n```"));
            let all: Vec<_> = code.iter().flat_map(texts).collect();
            assert_eq!(all, [shown, "", shown]);
        }
    }
    #[test]
    fn chinese_punctuation_and_ranges() {
        let text = rich("**注意：**先备份。`a**b**c` 和 **“引用”**后文");
        assert_eq!(text.text, "注意：先备份。a**b**c 和 “引用”后文");
        assert_eq!(marked(&text, |m| m.bold), ["注意：", "“引用”"]);
        assert_eq!(marked(&text, |m| m.code), ["a**b**c"]);
        let text = rich("耗时 10~20 毫秒，偶尔 30~40 毫秒，2 ** 3");
        assert_eq!(text.text, "耗时 10~20 毫秒，偶尔 30~40 毫秒，2 ** 3");
        assert!(text.marks.is_empty());
    }
    #[test]
    fn nested_lists_keep_depth_numbers_and_tasks() {
        let list = blocks("3. 甲\n   - 乙\n   - [x] 丙\n4. 丁\n\n   续\n\n尾");
        let shape: Vec<_> = list
            .iter()
            .map(|b| match &b.kind {
                Kind::Text(rich) => (b.indent, b.marker, rich.text.as_ref()),
                _ => panic!(),
            })
            .collect();
        assert_eq!(
            shape,
            [
                (1, Some(Marker::Number(3)), "甲"),
                (2, Some(Marker::Bullet), "乙"),
                (2, Some(Marker::Task(true)), "丙"),
                (1, Some(Marker::Number(4)), "丁"),
                (1, None, "续"),
                (0, None, "尾"),
            ]
        );
    }
    #[test]
    fn long_code_is_cut_and_colored_across_rows() {
        let body = (0..100)
            .map(|i| format!("let x{i} = {i};\n"))
            .collect::<String>();
        let source = format!("前\n\n```rust\n/*\n{body}*/\nlet y = 1;\n```\n\n后");
        let mut parsed = parse(&source);
        let mut carry = None;
        for (_, block) in &mut parsed {
            color(block, &mut carry);
        }
        let codes: Vec<_> = parsed
            .iter()
            .filter_map(|(_, block)| match &block.kind {
                Kind::Code(code) => Some(code),
                _ => None,
            })
            .collect();
        assert_eq!(codes.len(), 4);
        assert!(codes[0].first && !codes[0].last && codes[3].last && !codes[3].first);
        let whole: String = codes.iter().map(|code| code.text.as_ref()).collect();
        assert_eq!(whole.trim_end(), codes[0].source.as_ref());
        // The comment opened in the first row and closes in the last one.
        assert_eq!(
            codes[1].spans,
            [(0..codes[1].text.len(), crate::highlight::Tone::Comment)]
        );
        assert!(
            codes[3]
                .spans
                .iter()
                .any(|(_, t)| *t == crate::highlight::Tone::Keyword)
        );
    }
    #[test]
    fn every_block_is_bounded() {
        let cell = "单元格内容".repeat(10);
        let table = format!("|a|b|\n|-|-|\n{}", format!("|{cell}|x|\n").repeat(200));
        let huge_cell = format!("|a|\n|-|\n|{}|\n", "长".repeat(4000));
        for source in [
            "中🙂a".repeat(20000),
            format!("```\n{}\n```", "日志🦀\n".repeat(5000)),
            format!("```\n{}\n```", "x".repeat(50000)),
            "- 项\n".repeat(3000),
            "> 引用\n".repeat(500),
            "a\\\n".repeat(2000),
            table,
            huge_cell,
        ] {
            for block in blocks(&source) {
                let (bytes, lines) = block.size();
                assert!(
                    bytes <= BLOCK && lines <= LINES,
                    "{bytes} bytes, {lines} lines"
                );
            }
        }
    }
    #[test]
    fn tables_keep_alignment_and_empty_cells() {
        let table = blocks("| 场景 | P95 |\n| --- | ---: |\n| 滚动 | **9.7** |\n| 空 | |\n");
        let Kind::Table(table) = &table[0].kind else {
            panic!()
        };
        assert_eq!(table.align, [Alignment::None, Alignment::Right]);
        assert_eq!(table.head[0].text, "场景");
        assert!(table.rows[0][1].marks[0].1.bold);
        assert_eq!(table.rows[1][1].text, "");
        assert!(table.first && table.last);
    }
    #[test]
    fn partial_and_odd_input_never_panics() {
        for source in [
            "",
            "\n\n",
            "```",
            "```rust\nfn",
            "|a|",
            "|a|\n|-|",
            "- ",
            "1.",
            "> ",
            "**",
            "****",
            "[a](",
            "![",
            "$x",
            "$$\nx\n$$",
            "<div>\n中\n</div>",
            "---",
            "# ",
            "[^1]: 注\n\n正文[^1]",
            "a  \nb",
            "*** x ***",
            "- - - a",
            "~~",
            "~a",
            "\u{0}",
            "\r\n\r\n```\r\nx\r\n```",
        ] {
            blocks(source);
        }
        assert_eq!(rich("[a]: https://a.b").text, "[a]: https://a.b");
        let text = "## 标题 **粗**\n\n1. 一\n   ```py\n   x = '''多\n   行'''\n   ```\n\n| a | b |\n|:-|-:|\n| 1 | 2 |\n\n> 引 `码`\n";
        for (at, _) in text.char_indices() {
            blocks(&text[..at]);
        }
    }
}
