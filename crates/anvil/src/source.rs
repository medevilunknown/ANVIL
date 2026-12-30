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

struct File {
    name: String,
    /// Offset of its first byte.
    start: usize,
    /// Lines in the files before it.
    before: usize,
}

/// The text of a program: one file after the other, with a line break between them.
///
/// Offsets count through all files, so a span is enough to know the file. The
/// first file has the main function.
#[derive(Default)]
pub struct Source {
    text: String,
    files: Vec<File>,
    /// Where each line starts.
    lines: Vec<usize>,
}

impl Source {
    /// Put a file behind the others. If it is not UTF-8, the valid part stays, for the position of the error.
    pub fn add(&mut self, name: &str, data: &[u8]) -> Result<(), Box<Diagnostic>> {
        if !self.files.is_empty() {
            self.text.push('\n');
        }
        let start = self.text.len();
        self.files.push(File { name: name.into(), start, before: self.lines.len() });
        let valid = std::str::from_utf8(data).map_err(|error| error.valid_up_to());
        let text = valid.or_else(|end| std::str::from_utf8(&data[..end])).unwrap_or("");
        self.text.push_str(text);
        let breaks = text.bytes().enumerate().filter(|&(_, byte)| byte == b'\n').map(|(at, _)| start + at + 1);
        self.lines.push(start);
        self.lines.extend(breaks);
        let end = self.text.len();
        valid.map(|_| ()).map_err(|_| Diagnostic::new("E0004", Span::new(end, end), "source is not valid UTF-8"))
    }

    /// The name of the first file.
    pub fn name(&self) -> &str {
        self.files.first().map_or("", |file| &file.name)
    }

    /// The text up to the end of each file, and where that file starts in it.
    pub fn texts(&self) -> impl Iterator<Item = (&str, usize)> {
        let ends = self.files.iter().skip(1).map(|file| file.start - 1).chain([self.text.len()]);
        self.files.iter().zip(ends).map(|(file, end)| (&self.text[..end], file.start))
    }

    /// The name of each file, where it starts and how many lines are before it.
    pub fn files(&self) -> impl ExactSizeIterator<Item = (&str, usize, usize)> {
        self.files.iter().map(|file| (&*file.name, file.start, file.before))
    }

    fn file(&self, offset: usize) -> &File {
        &self.files[self.files.partition_point(|file| file.start <= offset) - 1]
    }

    /// The name of the file, unless it is the first one.
    pub fn other_file(&self, offset: usize) -> Option<&str> {
        let file = self.file(offset);
        (file.start > 0).then_some(&*file.name)
    }

    /// The offset, counted from the start of its file.
    pub fn within(&self, offset: usize) -> usize {
        offset - self.file(offset).start
    }

    /// One-based line and column. Lines count through all files, columns count Unicode scalar values.
    pub fn flat(&self, offset: usize) -> (usize, usize) {
        let line = self.lines.partition_point(|&start| start <= offset);
        (line, self.text[self.lines[line - 1]..offset].chars().count() + 1)
    }

    /// One-based line and column in the file.
    pub fn position(&self, offset: usize) -> (usize, usize) {
        let (line, column) = self.flat(offset);
        (line - self.file(offset).before, column)
    }

    /// The position for people. Only other files than the first are named.
    pub fn at(&self, offset: usize) -> String {
        let (line, column) = self.position(offset);
        self.other_file(offset).map_or(String::new(), |name| format!("{name}:")) + &format!("{line}:{column}")
    }
}

/// More would scroll the first ones away. JSON output lists every error.
const MAX_SHOWN: usize = 20;

/// Show errors with excerpts of the source, up to a limit.
pub fn render(source: &Source, errors: &[Diagnostic]) -> String {
    let mut parts: Vec<_> = errors.iter().take(MAX_SHOWN).map(|error| show(source, error)).collect();
    match errors.len() - parts.len() {
        0 => {}
        1 => parts.push("1 more error".into()),
        hidden => parts.push(format!("{hidden} more errors")),
    }
    parts.join("\n\n")
}

fn show(source: &Source, error: &Diagnostic) -> String {
    let mut parts = vec![quote(source, error.span, &format!("error[{}]: {}", error.code, error.message))];
    parts.extend(error.notes.iter().map(|(span, note)| quote(source, *span, &format!("note: {note}"))));
    parts.join("\n")
}

fn quote(source: &Source, span: Span, message: &str) -> String {
    let (file, (line, column)) = (&source.file(span.start).name, source.position(span.start));
    let begin = source.lines[source.flat(span.start).0 - 1];
    let shown = source.text[begin..].split('\n').next().unwrap_or("").trim_end_matches('\r');
    let end = begin + shown.len();
    // At least one caret, and none past the end of the line.
    let width = source.text.get(span.start..span.end.min(end)).map_or(0, |marked| marked.chars().count()).max(1);
    // Reuse tabs so the caret lines up in a terminal.
    let before = &source.text[begin..span.start.min(end)];
    let pad: String = before.chars().map(|c| if c == '\t' { '\t' } else { ' ' }).collect();
    let gutter = format!("{line:>3} | ");
    let margin = " ".repeat(gutter.len() - 2);
    format!("{file}:{line}:{column}: {message}\n{gutter}{shown}\n{margin}| {pad}{}", "^".repeat(width))
}
