//! Source text, spans and diagnostics.

use std::borrow::Cow;

/// Half-open range of UTF-8 byte offsets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Span { start, end }
    }

    pub fn to(self, last: Span) -> Self {
        Span::new(self.start, last.end)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: &'static str,
    pub span: Span,
    pub message: String,
    /// Related places in the source, in the order they are shown.
    pub notes: Vec<(Span, Cow<'static, str>)>,
}

/// Diagnostics are boxed: recursive passes hold a result in every stack frame,
/// so an error stored inline would limit how deeply they can recurse.
impl Diagnostic {
    pub fn new(code: &'static str, span: Span, message: impl Into<String>) -> Box<Self> {
        Box::new(Diagnostic { code, span, message: message.into(), notes: Vec::new() })
    }

    pub fn note(mut self: Box<Self>, span: Span, text: impl Into<Cow<'static, str>>) -> Box<Self> {
        self.notes.push((span, text.into()));
        self
    }
}

/// Finds positions in a source text without scanning all of it each time.
pub struct Lines<'a> {
    text: &'a str,
    /// Where each line starts.
    starts: Vec<usize>,
}

impl<'a> Lines<'a> {
    pub fn new(text: &'a str) -> Self {
        let breaks = text.bytes().enumerate().filter(|&(_, byte)| byte == b'\n').map(|(at, _)| at + 1);
        Lines { text, starts: std::iter::once(0).chain(breaks).collect() }
    }

    /// One-based line and column. Columns count Unicode scalar values.
    pub fn position(&self, offset: usize) -> (usize, usize) {
        let line = self.starts.partition_point(|&start| start <= offset);
        (line, self.text[self.starts[line - 1]..offset].chars().count() + 1)
    }
}

/// More would scroll the first ones away. JSON output lists every error.
const MAX_SHOWN: usize = 20;

/// Show errors with excerpts of the source, up to a limit.
pub fn render(file: &str, text: &str, errors: &[Diagnostic]) -> String {
    let lines = Lines::new(text);
    let mut parts: Vec<_> = errors.iter().take(MAX_SHOWN).map(|error| show(file, &lines, error)).collect();
    match errors.len() - parts.len() {
        0 => {}
        1 => parts.push("1 more error".into()),
        hidden => parts.push(format!("{hidden} more errors")),
    }
    parts.join("\n\n")
}

fn show(file: &str, lines: &Lines, error: &Diagnostic) -> String {
    let mut parts = vec![quote(file, lines, error.span, &format!("error[{}]: {}", error.code, error.message))];
    parts.extend(error.notes.iter().map(|(span, note)| quote(file, lines, *span, &format!("note: {note}"))));
    parts.join("\n")
}

fn quote(file: &str, lines: &Lines, span: Span, message: &str) -> String {
    let (line, column) = lines.position(span.start);
    let begin = lines.starts[line - 1];
    let shown = lines.text[begin..].split('\n').next().unwrap_or("").trim_end_matches('\r');
    let end = begin + shown.len();
    // At least one caret, and none past the end of the line.
    let width = lines.text.get(span.start..span.end.min(end)).map_or(0, |marked| marked.chars().count()).max(1);
    // Reuse tabs so the caret lines up in a terminal.
    let before = &lines.text[begin..span.start.min(end)];
    let pad: String = before.chars().map(|c| if c == '\t' { '\t' } else { ' ' }).collect();
    let gutter = format!("{line:>3} | ");
    let margin = " ".repeat(gutter.len() - 2);
    format!("{file}:{line}:{column}: {message}\n{gutter}{shown}\n{margin}| {pad}{}", "^".repeat(width))
}

/// Decode source bytes. On failure the valid prefix is returned for positions.
pub fn decode(data: &[u8]) -> Result<&str, (&str, Box<Diagnostic>)> {
    std::str::from_utf8(data).map_err(|error| {
        let at = error.valid_up_to();
        let prefix = std::str::from_utf8(&data[..at]).unwrap_or("");
        (prefix, Diagnostic::new("E0004", Span::new(at, at), "source is not valid UTF-8"))
    })
}
