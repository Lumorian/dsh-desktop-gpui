//! Syntax colors from bat's TextMate grammars, the closest native match for
//! the Shiki grammars of dsh web. Work is done line by line, so a long block
//! can be cut into rows and still color a string that crosses the cut.
use std::{collections::HashMap, ops::Range, sync::LazyLock};
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};

// Deserializing takes tens of milliseconds. main() starts it off the UI thread.
static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);
/// Minified files put everything on one line. Those stay plain.
const MAX_LINE: usize = 4096;

pub fn warm_up() {
    std::thread::spawn(|| LazyLock::force(&SYNTAXES));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Comment,
    Keyword,
    Text,
    Constant,
    Name,
    Parameter,
    Tag,
    Added,
    Removed,
}
impl Tone {
    /// The palette of dsh web's light code theme.
    pub fn color(self) -> u32 {
        match self {
            Self::Comment => 0x6a737d,
            Self::Keyword => 0xd73a49,
            Self::Text => 0x032f62,
            Self::Constant => 0x005cc5,
            Self::Name => 0x6f42c1,
            Self::Parameter => 0xe36209,
            Self::Tag | Self::Added => 0x22863a,
            Self::Removed => 0xb31d28,
        }
    }
}
pub type Spans = Vec<(Range<usize>, Tone)>;

fn tone(scope: &str) -> Option<Tone> {
    // Longest prefix first where two entries overlap.
    const MAP: [(&str, Tone); 32] = [
        ("comment", Tone::Comment),
        ("string", Tone::Text),
        ("constant.character.escape", Tone::Constant),
        ("constant", Tone::Constant),
        ("support.constant", Tone::Constant),
        ("variable.language", Tone::Constant),
        ("variable.parameter", Tone::Parameter),
        ("variable.function", Tone::Name),
        ("variable.annotation", Tone::Name),
        ("keyword", Tone::Keyword),
        ("storage", Tone::Keyword),
        ("entity.name.tag", Tone::Tag),
        ("entity.name.section", Tone::Constant),
        ("entity.name", Tone::Name),
        ("entity.other.inherited-class", Tone::Name),
        ("entity.other.attribute-name", Tone::Name),
        ("support.function", Tone::Name),
        ("support.macro", Tone::Name),
        ("support.type.property-name", Tone::Constant),
        ("support.type", Tone::Name),
        ("support.class", Tone::Name),
        ("meta.mapping.key", Tone::Constant),
        ("markup.heading", Tone::Constant),
        ("markup.inserted", Tone::Added),
        ("markup.deleted", Tone::Removed),
        ("markup.raw", Tone::Constant),
        ("markup.underline.link", Tone::Text),
        ("meta.diff.header", Tone::Constant),
        ("meta.diff.range", Tone::Name),
        ("meta.annotation", Tone::Name),
        ("punctuation.definition.annotation", Tone::Name),
        ("invalid", Tone::Removed),
    ];
    MAP.iter()
        .find(|(prefix, _)| {
            scope
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
        })
        .map(|(_, tone)| *tone)
}

fn syntax(language: &str) -> Option<&'static SyntaxReference> {
    let name = language.trim().to_ascii_lowercase();
    // Fences may carry attributes, for example `rust,ignore` or `js {1,3}`.
    let name = name.split([',', ' ', '{', ':']).next()?;
    let name = match name {
        "" | "text" | "txt" | "plain" | "plaintext" | "log" | "output" => return None,
        "shell" | "shellscript" | "console" | "shell-session" | "zsh" => "bash",
        "golang" => "go",
        "jsonc" | "json5" | "jsonl" | "ndjson" => "json",
        "csharp" => "cs",
        "make" => "makefile",
        "patch" => "diff",
        "yml" => "yaml",
        "proto" => "protobuf",
        "docker" => "dockerfile",
        other => other,
    };
    SYNTAXES
        .find_syntax_by_token(name)
        .filter(|syntax| syntax.name != "Plain Text")
}

/// The language for a file, by extension or by a well-known name.
pub fn language_for(path: &str) -> &str {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((_, extension)) if !extension.is_empty() => extension,
        _ => name,
    }
}

#[cfg(test)]
thread_local! {
    /// Bytes that were colored, for tests that limit the work.
    pub static PAINTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Parser state at a line boundary.
#[derive(Clone, Debug)]
pub struct Painter {
    state: ParseState,
    scopes: ScopeStack,
    tones: HashMap<Scope, Option<Tone>>,
}
impl Painter {
    pub fn new(language: &str) -> Option<Self> {
        Some(Self {
            state: ParseState::new(syntax(language)?),
            scopes: ScopeStack::new(),
            tones: HashMap::new(),
        })
    }
    /// Add the colored ranges of one line, given with its line ending.
    fn line(&mut self, line: &str, base: usize, out: &mut Spans) {
        if line.len() > MAX_LINE {
            return;
        }
        // A line the grammar cannot parse keeps the scopes it started with.
        let Ok(operations) = self.state.parse_line(line, &SYNTAXES) else {
            return;
        };
        let mut start = 0;
        for (end, operation) in operations {
            self.push(start..end, base, out);
            let _ = self.scopes.apply(&operation);
            start = end;
        }
        self.push(start..line.len(), base, out);
    }
    fn push(&mut self, range: Range<usize>, base: usize, out: &mut Spans) {
        if range.is_empty() {
            return;
        }
        // The innermost scope with a color wins. Quotes of a string are
        // punctuation inside `string`, so they fall through to the string.
        let Some(tone) = self.scopes.scopes.iter().rev().find_map(|scope| {
            *self
                .tones
                .entry(*scope)
                .or_insert_with(|| tone(&scope.build_string()))
        }) else {
            return;
        };
        let range = base + range.start..base + range.end;
        match out.last_mut() {
            Some((last, previous)) if last.end == range.start && *previous == tone => {
                last.end = range.end;
            }
            _ => out.push((range, tone)),
        }
    }
    pub fn paint(&mut self, text: &str) -> Spans {
        let mut out = Vec::new();
        self.paint_on(text, 0, &mut out);
        out
    }
    /// Add the colors of text that starts at `base`.
    pub fn paint_on(&mut self, text: &str, mut base: usize, out: &mut Spans) {
        #[cfg(test)]
        PAINTED.set(PAINTED.get() + text.len());
        for line in text.split_inclusive('\n') {
            self.line(line, base, out);
            base += line.len();
        }
    }
}

#[cfg(test)]
fn paint(language: &str, text: &str) -> Spans {
    Painter::new(language).map_or_else(Vec::new, |mut painter| painter.paint(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn named<'a>(text: &'a str, spans: &Spans, wanted: Tone) -> Vec<&'a str> {
        spans
            .iter()
            .filter(|(_, tone)| *tone == wanted)
            .map(|(range, _)| text[range.clone()].trim())
            .collect()
    }
    #[test]
    fn common_languages_are_colored() {
        let text = "fn main() { let s = \"中文\"; } // 说明\n";
        let spans = paint("rust", text);
        assert!(named(text, &spans, Tone::Keyword).contains(&"fn"));
        assert_eq!(named(text, &spans, Tone::Text), ["\"中文\""]);
        assert_eq!(named(text, &spans, Tone::Comment), ["// 说明"]);
        for language in [
            "python",
            "ts",
            "tsx",
            "js",
            "json",
            "bash",
            "shell",
            "go",
            "java",
            "c",
            "cpp",
            "cs",
            "yaml",
            "toml",
            "html",
            "css",
            "sql",
            "diff",
            "ruby",
            "php",
            "swift",
            "kotlin",
            "lua",
            "dockerfile",
            "makefile",
            "vue",
            "graphql",
            "protobuf",
        ] {
            assert!(Painter::new(language).is_some(), "{language}");
        }
        // Its grammar needs a C regex engine. PowerShell stays plain.
        assert!(Painter::new("ps1").is_none());
        assert!(Painter::new("text").is_none());
        assert!(paint("no-such-language", "x").is_empty());
    }
    #[test]
    fn a_cut_inside_a_comment_keeps_its_color() {
        let mut painter = Painter::new("rust").unwrap();
        painter.paint("/* first\n");
        let rest = "still a comment */ let x = 1;\n";
        let spans = painter.paint(rest);
        assert_eq!(named(rest, &spans, Tone::Comment), ["still a comment */"]);
        assert!(named(rest, &spans, Tone::Keyword).contains(&"let"));
    }
    #[test]
    fn spans_stay_on_character_boundaries_and_skip_minified_lines() {
        let text = "x = '🦀' # 注释\n".repeat(20);
        let mut end = 0;
        for (range, _) in paint("python", &text) {
            assert!(range.start >= end && text.is_char_boundary(range.start));
            assert!(text.is_char_boundary(range.end));
            end = range.end;
        }
        assert!(paint("js", &"a=1;".repeat(4000)).is_empty());
    }
    #[test]
    fn language_comes_from_the_file_name() {
        assert_eq!(language_for("/a/b/main.rs"), "rs");
        assert_eq!(language_for("C:\\x\\Makefile"), "Makefile");
        assert_eq!(language_for(".gitignore"), "gitignore");
    }
}
