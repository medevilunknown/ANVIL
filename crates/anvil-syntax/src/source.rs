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

/// One-based line and column. Columns count Unicode scalar values.
pub fn position(text: &str, offset: usize) -> (usize, usize) {
    let before = &text[..offset];
    let line_start = before.rfind('\n').map_or(0, |at| at + 1);
    let line = before.bytes().filter(|&b| b == b'\n').count() + 1;
    (line, before[line_start..].chars().count() + 1)
}

/// Decode source bytes. On failure the valid prefix is returned for positions.
pub fn decode(data: &[u8]) -> Result<&str, (&str, Box<Diagnostic>)> {
    std::str::from_utf8(data).map_err(|error| {
        let at = error.valid_up_to();
        let prefix = std::str::from_utf8(&data[..at]).unwrap_or("");
        (prefix, Diagnostic::new("E0004", Span::new(at, at), "source is not valid UTF-8"))
    })
}
