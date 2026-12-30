//! Source text, spans and diagnostics.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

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
    /// A path from the folder of the first file, or a name in the library.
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
    /// The number of each file, by its name.
    numbers: HashMap<String, usize>,
    /// What an import without quotes means.
    named: HashMap<String, Named>,
    /// For a package that is checked alone: its name, and the folder that has the folder packages around it.
    own: Option<(String, PathBuf)>,
    /// The folder that has the folder packages, for each package.
    roots: HashMap<String, PathBuf>,
}

enum Named {
    /// The name of the file.
    File(String),
    /// It is in the library and in the packages.
    Clash,
    Missing,
}

/// Where a file can be: its name, its folder and its path there.
type Place<'a> = (String, Option<&'a Path>, String);

/// A file that is here already, or its folder, path and bytes.
struct Found {
    name: String,
    new: Option<(PathBuf, String, Vec<u8>)>,
}

/// The module that the compiler has itself. No file is read for it.
pub const SYSTEM: &str = "system";
/// The folder of the packages of a program, next to its first file.
pub const PACKAGES: &str = "packages";

/// Whether an import means a file of the library. The paths of all others end in .mend.
pub fn in_library(name: &str) -> bool {
    !name.ends_with(".mend")
}

/// The package that a file belongs to, from the name of the file.
pub fn package(name: &str) -> Option<&str> {
    name.strip_prefix(PACKAGES)?.strip_prefix('/')?.split('/').next()
}

/// The name of the main file of a package.
fn main_file(package: &str) -> String {
    format!("{PACKAGES}/{package}/{package}.mend")
}

/// The package that has this folder, if that is in a folder packages, and the folder around that one.
fn around(folder: &Path) -> Option<(String, PathBuf)> {
    let mut whole = PathBuf::new();
    for part in std::env::current_dir().ok()?.join(folder).components() {
        match part {
            Component::ParentDir => {
                whole.pop();
            }
            Component::CurDir => {}
            other => whole.push(other),
        }
    }
    let packages = whole.parent().filter(|parent| parent.file_name().is_some_and(|name| name == PACKAGES))?;
    Some((whole.file_name()?.to_str()?.into(), packages.parent()?.into()))
}

impl Source {
    pub fn new(library: Option<PathBuf>) -> Self {
        Source { library, ..Source::default() }
    }

    /// A program that starts with this file. Its others are found from the folder of this one.
    pub fn open(&mut self, path: &str, data: &[u8]) -> Result<(), Box<Diagnostic>> {
        let file = Path::new(path);
        self.folder = file.parent().map(Path::to_path_buf);
        self.own = self.folder.as_deref().and_then(around);
        let name = file.file_name().map_or(path.into(), |name| name.to_string_lossy());
        self.add(&name, path, data)
    }

    /// Add the file that an import in this file means, unless it is here already or cannot be read.
    pub fn request(&mut self, number: usize, path: &str) -> Result<(), Box<Diagnostic>> {
        if !in_library(path) {
            let name = self.inside(number) + path;
            let root = package(&name).and_then(|package| self.roots.get(package));
            let place = (name.clone(), root.or(self.folder.as_ref()).map(PathBuf::as_path), name);
            let found = self.first(vec![place]);
            self.enter(found)?;
        } else if self.of_library(number) {
            if path != SYSTEM {
                let found = self.first(vec![(path.into(), self.library.as_deref(), format!("{path}.mend"))]);
                self.enter(found)?;
            }
        } else if !self.named.contains_key(path) {
            let named = self.choose(path);
            let (named, found) = match named {
                (true, _) => (Named::Clash, None),
                (false, None) => (Named::Missing, None),
                (false, Some(found)) => (Named::File(found.name.clone()), Some(found)),
            };
            self.named.insert(path.into(), named);
            self.enter(found)?;
        }
        Ok(())
    }

    /// Find a name without quotes in the library or in the packages. The flag says whether it is in both.
    fn choose(&self, name: &str) -> (bool, Option<Found>) {
        let (file, inside) = (format!("{name}.mend"), main_file(name));
        let found = if name == SYSTEM {
            Some(Found { name: name.into(), new: None })
        } else {
            self.first(vec![(name.into(), self.library.as_deref(), file.clone())])
        };
        let folder = self.folder.as_deref();
        let mut places = vec![(inside.clone(), folder, inside.clone())];
        match &self.own {
            Some((own, _)) if own == name => places.push((file.clone(), folder, file)),
            Some((_, around)) => places.push((inside.clone(), Some(around), inside)),
            None => {}
        }
        let other = self.first(places);
        (found.is_some() && other.is_some(), found.or(other))
    }

    /// The first of these files that is here or can be read.
    fn first(&self, places: Vec<Place>) -> Option<Found> {
        places.into_iter().find_map(|(name, folder, path)| {
            if self.numbers.contains_key(&name) {
                return Some(Found { name, new: None });
            }
            let data = read(folder?, &path)?;
            Some(Found { name, new: Some((folder?.into(), path, data)) })
        })
    }

    fn enter(&mut self, found: Option<Found>) -> Result<(), Box<Diagnostic>> {
        let Some(Found { name, new: Some((folder, path, data)) }) = found else { return Ok(()) };
        let path = folder.join(path).display().to_string();
        if let Some(package) = package(&name) {
            self.roots.insert(package.into(), folder);
        }
        self.add(&name, &path, &data)
    }

    /// Whether a file is one of the library. The first one never counts as that.
    pub fn of_library(&self, number: usize) -> bool {
        number > 0 && in_library(self.file_name(number))
    }

    /// The package of a file. The first one never counts as being in one.
    pub fn package(&self, number: usize) -> Option<&str> {
        package(self.file_name(number)).filter(|_| number > 0)
    }

    /// What the names of the files in the same package start with.
    fn inside(&self, number: usize) -> String {
        self.package(number).map_or(String::new(), |package| format!("{PACKAGES}/{package}/"))
    }

    /// The number of the file that an import in this file means.
    pub fn target(&self, number: usize, path: &str) -> Option<usize> {
        if !in_library(path) {
            return self.numbers.get(&(self.inside(number) + path)).copied();
        }
        if self.of_library(number) {
            return self.numbers.get(path).copied();
        }
        match self.named.get(path)? {
            Named::File(name) => self.numbers.get(name).copied(),
            _ => None,
        }
    }

    /// Whether an import in this file could mean the library or a package.
    pub fn clash(&self, number: usize, name: &str) -> bool {
        matches!(self.named.get(name), Some(Named::Clash)) && !self.of_library(number)
    }

    /// Why an imported file is not here.
    pub fn missing(&self, number: usize, name: &str) -> String {
        let first = self.file_name(0);
        if !in_library(name) {
            let main = self.package(number).map_or(first.into(), main_file);
            return format!("cannot read {name} in the folder of {main}");
        }
        let library = match &self.library {
            None => "there is no library".into(),
            Some(folder) => format!("the library folder {} has no {name}.mend", folder.display()),
        };
        if self.of_library(number) {
            return format!("cannot find {name}: {library}");
        }
        format!("cannot find {name}: {library}, and the folder of {first} has no {}", main_file(name))
    }

    /// Put a file behind the others. If it is not UTF-8, the valid part stays, for the position of the error.
    pub fn add(&mut self, name: &str, path: &str, data: &[u8]) -> Result<(), Box<Diagnostic>> {
        if !self.files.is_empty() {
            self.text.push('\n');
        }
        let start = self.text.len();
        self.numbers.entry(name.into()).or_insert(self.files.len());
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
