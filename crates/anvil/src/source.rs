//! Source text, spans and diagnostics.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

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
    /// As in an import: a path from the folder of the first file, or a name in the library.
    name: String,
    /// For the terminal and for tools, which can open it.
    path: String,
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
    /// Where imported files are. Without it, there are none.
    folder: Option<PathBuf>,
    library: Option<PathBuf>,
}

/// The module that the compiler has itself. No file is read for it.
pub const SYSTEM: &str = "system";

/// Whether an import means a file of the library. The paths of all others end in .mend.
pub fn in_library(name: &str) -> bool {
    !name.ends_with(".mend")
}

impl Source {
    pub fn new(library: Option<PathBuf>) -> Self {
        Source { library, ..Source::default() }
    }

    /// A program that starts with this file. Its others are found from the folder of this one.
    pub fn open(&mut self, path: &str, data: &[u8]) -> Result<(), Box<Diagnostic>> {
        let file = Path::new(path);
        self.folder = file.parent().map(Path::to_path_buf);
        let name = file.file_name().map_or(path.into(), |name| name.to_string_lossy());
        self.add(&name, path, data)
    }

    /// Add an imported file, unless it is here already or cannot be read.
    pub fn request(&mut self, name: &str) -> Result<(), Box<Diagnostic>> {
        if name == SYSTEM {
            return Ok(());
        }
        let library = in_library(name);
        let (folder, file) = if library { (&self.library, format!("{name}.mend")) } else { (&self.folder, name.into()) };
        let Some(folder) = folder.as_ref().filter(|_| self.numbered(name).is_none()) else { return Ok(()) };
        let Some(data) = read(folder, &file) else { return Ok(()) };
        let path = folder.join(file).display().to_string();
        self.add(name, &path, &data)
    }

    /// Why an imported file is not here.
    pub fn missing(&self, name: &str) -> String {
        match &self.library {
            _ if !in_library(name) => format!("cannot read {name} in the folder of {}", self.file_name(0)),
            None => format!("cannot import {name}, because there is no library"),
            Some(folder) => format!(
                "cannot read {name}.mend in the library folder {}, choose another one with --library",
                folder.display()
            ),
        }
    }

    /// Put a file behind the others. If it is not UTF-8, the valid part stays, for the position of the error.
    pub fn add(&mut self, name: &str, path: &str, data: &[u8]) -> Result<(), Box<Diagnostic>> {
        if !self.files.is_empty() {
            self.text.push('\n');
        }
        let start = self.text.len();
        self.files.push(File { name: name.into(), path: path.into(), start, before: self.lines.len() });
        let valid = std::str::from_utf8(data).map_err(|error| error.valid_up_to());
        let text = valid.or_else(|end| std::str::from_utf8(&data[..end])).unwrap_or("");
        self.text.push_str(text);
        let breaks = text.bytes().enumerate().filter(|&(_, byte)| byte == b'\n').map(|(at, _)| start + at + 1);
        self.lines.push(start);
        self.lines.extend(breaks);
        let end = self.text.len();
        valid.map(|_| ()).map_err(|_| Diagnostic::new("E0004", Span::new(end, end), "source is not valid UTF-8"))
    }

    /// The path of the first file.
    pub fn path(&self) -> &str {
        self.files.first().map_or("", |file| &file.path)
    }

    pub fn count(&self) -> usize {
        self.files.len()
    }

    pub fn file_name(&self, number: usize) -> &str {
        &self.files[number].name
    }

    /// The number of the file with this name.
    pub fn numbered(&self, name: &str) -> Option<usize> {
        self.files.iter().position(|file| file.name == name)
    }

    /// The text up to the end of a file, and where that file starts in it.
    pub fn text(&self, number: usize) -> (&str, usize) {
        let end = self.files.get(number + 1).map_or(self.text.len(), |next| next.start - 1);
        (&self.text[..end], self.files[number].start)
    }

    /// The name of each file, where it starts and how many lines are before it.
    pub fn files(&self) -> impl ExactSizeIterator<Item = (&str, usize, usize)> {
        self.files.iter().map(|file| (&*file.name, file.start, file.before))
    }

    /// The number of the file that has this offset.
    pub fn number(&self, offset: usize) -> usize {
        self.files.partition_point(|file| file.start <= offset) - 1
    }

    fn file(&self, offset: usize) -> &File {
        &self.files[self.number(offset)]
    }

    /// The path of the file, unless it is the first one.
    pub fn other_path(&self, offset: usize) -> Option<&str> {
        let file = self.file(offset);
        (file.start > 0).then_some(&*file.path)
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
    let (file, (line, column)) = (&source.file(span.start).path, source.position(span.start));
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

/// The bytes of a file, or None. Letters have to match exactly, also on systems that ignore their case.
fn read(folder: &Path, name: &str) -> Option<Vec<u8>> {
    let mut path = if folder.as_os_str().is_empty() { PathBuf::from(".") } else { folder.to_path_buf() };
    for part in name.split('/') {
        let mut entries = std::fs::read_dir(&path).ok()?;
        entries.find(|entry| entry.as_ref().is_ok_and(|entry| entry.file_name() == part))?.ok()?;
        path.push(part);
    }
    std::fs::read(path).ok()
}
