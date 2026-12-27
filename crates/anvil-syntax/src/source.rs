//! Source text, spans and diagnostics.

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
    pub notes: Vec<(Span, &'static str)>,
}

/// Diagnostics are boxed: recursive passes hold a result in every stack frame,
/// so an error stored inline would limit how deeply they can recurse.
impl Diagnostic {
    pub fn new(code: &'static str, span: Span, message: impl Into<String>) -> Box<Self> {
        Box::new(Diagnostic { code, span, message: message.into(), notes: Vec::new() })
    }

    pub fn note(mut self: Box<Self>, span: Span, text: &'static str) -> Box<Self> {
        self.notes.push((span, text));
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

/// Decode source bytes. On failure the valid prefix is returned for positions.
pub fn decode(data: &[u8]) -> Result<&str, (&str, Box<Diagnostic>)> {
    std::str::from_utf8(data).map_err(|error| {
        let at = error.valid_up_to();
        let prefix = std::str::from_utf8(&data[..at]).unwrap_or("");
        (prefix, Diagnostic::new("E0004", Span::new(at, at), "source is not valid UTF-8"))
    })
}
