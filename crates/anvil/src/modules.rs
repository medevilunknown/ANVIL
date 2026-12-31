//! The files of a program: which names each one takes from others, and which it shows them. Mirrors
//! compiler/modules.py.
//!
//! After this pass a name means the same everywhere. In other files than the first it has the number of its file
//! behind it, as in half@1. No name in a program looks like that, so the later stages need not know about files.

use std::collections::{HashMap, HashSet};

use crate::ast::{Block, Expr, ExprKind, Import, Imported, Name, Param, Program, Stmt, StmtKind, TypeNode};
use crate::ir::Module;
use crate::layout::{Type, SQUARE_ROOT};
use crate::source::{Diagnostic, Source, Span, SYSTEM};

/// What the module system has. Its unique names have the name of the module behind them.
pub const STOP: &str = "stop@system";
pub const EXPECT: &str = "expect@system";
pub const FILE: &str = "File@system";
/// The functions that give a file which is open from the start, in the order of their numbers in the system.
pub const STANDARD: [&str; 3] = ["input@system", "output@system", "errors@system"];
pub const READ: &str = "read@system";
pub const WRITE: &str = "write@system";
/// The functions that open a file, by the number that the IR has for them.
pub const OPENING: [&str; 2] = ["open@system", "create@system"];
pub const IS_OPEN: &str = "is_open@system";
pub const PROBLEM: &str = "problem@system";
const SYSTEM_NAMES: [&str; 12] =
    [STOP, EXPECT, FILE, STANDARD[0], STANDARD[1], STANDARD[2], READ, WRITE, OPENING[0], OPENING[1], IS_OPEN, PROBLEM];

/// The unique name of something in the module system.
fn in_system(name: &str) -> Option<&'static str> {
    SYSTEM_NAMES.into_iter().find(|found| plain(found) == name)
}

fn unique(name: &str, number: usize) -> String {
    if number == 0 { name.into() } else { format!("{name}@{number}") }
}

/// The name as it is written in its file.
pub fn plain(name: &str) -> &str {
    name.split_once('@').map_or(name, |(name, _)| name)
}

/// The name as a part of names in C. There a number cannot come first in any other one.
pub fn in_c(name: &str) -> String {
    name.split_once('@').map_or(name.into(), |(name, number)| format!("{number}_{name}"))
}

/// Makes text for people of text with unique names. A file is mentioned only if several define the name.
pub struct Reader<'a> {
    source: &'a Source,
    several: HashSet<&'a str>,
}

impl<'a> Reader<'a> {
    pub fn of_program(source: &'a Source, program: &'a Program) -> Self {
        let externs = program.externs.iter().map(|item| &item.name);
        let structs = program.structs.iter().map(|item| &item.name);
        let enums = program.enums.iter().map(|item| &item.name);
        let names = externs.chain(structs).chain(enums).chain(program.functions.iter().map(|item| &item.name));
        let taken = program.imports.iter().filter(|item| item.path == SYSTEM).flat_map(|item| &item.names);
        Reader::new(source, names.map(|name| &*name.text).chain(taken.filter_map(|item| in_system(&item.name.text))))
    }

    pub fn of_module(source: &'a Source, module: &'a Module) -> Self {
        let externs = module.externs.iter().map(|item| &*item.name);
        let structs = module.structs.iter().map(|item| &*item.name);
        Reader::new(source, externs.chain(structs).chain(module.functions.iter().map(|item| &*item.name)))
    }

    fn new(source: &'a Source, names: impl Iterator<Item = &'a str>) -> Self {
        let (mut seen, mut several) = (HashMap::new(), HashSet::new());
        for name in names {
            if *seen.entry(plain(name)).or_insert(name) != name {
                several.insert(plain(name));
            }
        }
        Reader { source, several }
    }

    pub fn text(&self, text: &str) -> String {
        let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
        let (mut out, mut rest) = (String::new(), text);
        while let Some((before, after)) = rest.split_once('@') {
            let digits = after.len() - after.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            let name = &before[before.trim_end_matches(is_word).len()..];
            out += before;
            if let Some(after) = after.strip_prefix(SYSTEM).filter(|_| !name.is_empty()) {
                if self.several.contains(name) {
                    out += " of ";
                    out += SYSTEM;
                }
                rest = after;
                continue;
            }
            match after[..digits].parse::<usize>() {
                Ok(number) if !name.is_empty() => {
                    if self.several.contains(name) {
                        out += " of ";
                        out += self.source.file_name(number);
                    }
                    rest = &after[digits..];
                }
                _ => {
                    out.push('@');
                    rest = after;
                }
            }
        }
        out + rest
    }

    pub fn errors(&self, mut errors: Vec<Diagnostic>) -> Vec<Diagnostic> {
        for error in &mut errors {
            error.message = self.text(&error.message);
            for (_, note) in &mut error.notes {
                *note = self.text(note).into();
            }
        }
        errors
    }
}

/// What a file declares under a name.
#[derive(Clone, Copy)]
struct Declared<'a> {
    name: &'a Name,
    kind: Kind,
    public: bool,
    test: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A structure or an enumeration.
    Type,
    Function,
    Extern,
}

/// What each name means in a file.
type Meanings = HashMap<String, String>;

/// Make the names in the tree unique, and put into the tree what is wrong with the imports.
pub fn resolve(program: &mut Program, source: &Source) {
    if source.count() == 1 && program.imports.is_empty() {
        return;
    }
    let mut resolver = Resolver::new(program, source);
    resolver.run(program);
    let Resolver { meanings, errors, unknown, .. } = resolver;
    program.problems = errors;
    program.unknown = unknown;
    rename(program, source, &meanings);
}

struct Resolver<'a> {
    source: &'a Source,
    /// For each file: its imports, the first declaration of each name, and what each name means.
    imports: Vec<Vec<&'a Import>>,
    declared: Vec<HashMap<&'a str, Declared<'a>>>,
    meanings: Vec<Meanings>,
    /// The public names of each file, in order.
    public: Vec<Vec<&'a str>>,
    errors: Vec<Diagnostic>,
    unknown: Vec<String>,
}

impl<'a> Resolver<'a> {
    fn new(program: &'a Program, source: &'a Source) -> Self {
        let count = source.count();
        let mut found = Resolver {
            source,
            imports: vec![Vec::new(); count],
            declared: vec![HashMap::new(); count],
            meanings: vec![HashMap::new(); count],
            public: vec![Vec::new(); count],
            errors: Vec::new(),
            unknown: Vec::new(),
        };
        for item in &program.imports {
            found.imports[source.number(item.span.start)].push(item);
        }
        let externs = program.externs.iter().map(|item| (item.span, &item.name, Kind::Extern, false, false));
        let structs = program.structs.iter().map(|item| (item.span, &item.name, Kind::Type, item.public, false));
        let enums = program.enums.iter().map(|item| (item.span, &item.name, Kind::Type, item.public, false));
        let functions = program.functions.iter().map(|item| (item.span, &item.name, Kind::Function, item.public, item.test));
        let mut items: Vec<_> = externs.chain(structs).chain(enums).chain(functions).collect();
        items.sort_by_key(|(span, ..)| span.start);
        for (span, name, kind, public, test) in items {
            let number = source.number(span.start);
            let text = name.text.as_str();
            if !found.declared[number].contains_key(text) {
                found.declared[number].insert(text, Declared { name, kind, public, test });
                if public {
                    found.public[number].push(text);
                }
            }
            found.meanings[number].insert(text.into(), unique(text, number));
            if number > 0 && text == "main" && kind == Kind::Function {
                let message = "only the first file has a main function, remove this one or give it another name";
                found.fail("E0204", name.span, message);
            }
            if kind == Kind::Extern && source.package(number).is_some() {
                found.fail("E0506", name.span, format!("a package cannot call C, so {text} cannot be declared here"));
            }
        }
        found
    }

    fn fail(&mut self, code: &'static str, span: Span, message: impl Into<String>) {
        self.errors.push(*Diagnostic::new(code, span, message));
    }

    fn run(&mut self, program: &'a Program) {
        self.circles();
        for number in 0..self.imports.len() {
            let mut places = HashMap::new();
            for item in self.imports[number].clone() {
                if self.source.clash(number, &item.path) {
                    let message = format!("{} is in the library and in packages, give the package another name", item.path);
                    self.fail("E0505", item.path_span, message);
                } else if item.path != SYSTEM && self.source.target(number, &item.path).is_none() {
                    self.fail("E0500", item.path_span, self.source.missing(number, &item.path));
                }
                for name in &item.names {
                    self.take(number, &item.path, name, &mut places);
                }
            }
        }
        for item in program.structs.iter().filter(|item| item.public) {
            self.shown("structure", &item.name, item.fields.iter().map(|field| &field.ty));
        }
        for item in program.enums.iter().filter(|item| item.public) {
            let fields = item.cases.iter().flat_map(|case| &case.fields);
            self.shown("enumeration", &item.name, fields.map(|field| &field.ty));
        }
        for item in program.functions.iter().filter(|item| item.public) {
            self.shown("function", &item.name, item.params.iter().map(|param| &param.ty).chain(&item.result));
        }
    }

    /// Report every import that closes a circle. Without recursion, because a chain of files can be long.
    fn circles(&mut self) {
        let mut done = vec![false; self.imports.len()];
        for root in 0..self.imports.len() {
            let mut stack = if done[root] { Vec::new() } else { vec![(root, 0)] };
            while let Some((number, next)) = stack.last_mut() {
                let (number, at) = (*number, *next);
                *next += 1;
                let Some(item) = self.imports[number].get(at).copied() else {
                    done[number] = true;
                    stack.pop();
                    continue;
                };
                let Some(target) = self.source.target(number, &item.path) else { continue };
                if let Some(start) = stack.iter().position(|(open, _)| *open == target) {
                    let circle = stack[start..].iter().map(|(open, _)| *open).chain([target]);
                    let circle: Vec<_> = circle.map(|open| self.source.file_name(open)).collect();
                    let message = if circle.len() == 2 {
                        format!("{} imports itself", circle[0])
                    } else {
                        format!("files import each other in a circle: {}", circle.join(", "))
                    };
                    self.fail("E0501", item.path_span, message);
                } else if !done[target] {
                    stack.push((target, 0));
                }
            }
        }
    }

    /// Give one imported name its meaning. places has the names imported before it, and where.
    fn take(&mut self, number: usize, path: &str, name: &'a Imported, places: &mut HashMap<&'a str, Span>) {
        let Name { text: local, span } = name.alias.as_ref().unwrap_or(&name.name);
        let target = self.source.target(number, path);
        let item = target.and_then(|target| self.wanted(target, path, &name.name));
        let found = match target {
            _ if path == SYSTEM => self.built_in(&name.name),
            Some(target) => item.map(|item| unique(&item.name.text, target)),
            None => None,
        };
        let is_type = local == "unit" || Type::scalar(local).is_some();
        if Type::conversion(local).is_some() || is_type && (item.is_some_and(|item| item.kind == Kind::Type) || found.as_deref() == Some(FILE)) {
            return self.fail("E0203", *span, format!("{local} is a built-in type"));
        }
        if local == SQUARE_ROOT {
            return self.fail("E0203", *span, format!("{local} is a built-in function"));
        }
        let earlier = self.declared[number].get(local.as_str()).map(|item| item.name.span).or(places.get(local.as_str()).copied());
        places.entry(local).or_insert(*span);
        if let Some(earlier) = earlier {
            let message = format!("{local} is already used in this file, write as and another name after it");
            self.errors.push(*Diagnostic::new("E0203", *span, message).note(earlier, "also defined here"));
        }
        match (earlier, found) {
            (None, Some(found)) => {
                self.meanings[number].insert(local.clone(), found);
            }
            // A use may mean either one, or nothing that is known.
            _ => {
                let meaning = self.meanings[number].entry(local.clone()).or_insert_with(|| unique(local, number));
                self.unknown.push(meaning.clone());
            }
        }
    }

    /// The unique name of something in the module system, or None after reporting that it is not there.
    fn built_in(&mut self, name: &Name) -> Option<String> {
        let found = in_system(&name.text);
        if found.is_none() {
            self.absent(SYSTEM, name, &SYSTEM_NAMES.map(plain));
        }
        found.map(str::to_string)
    }

    fn absent(&mut self, path: &str, name: &Name, others: &[&str]) {
        let near = nearest(&name.text, others).map_or(String::new(), |near| format!(", did you mean {near}?"));
        self.fail("E0502", name.span, format!("{path} has no function or type {}{near}", name.text));
    }

    /// The declaration that an import names, or None after reporting that there is none.
    fn wanted(&mut self, target: usize, path: &str, name: &Name) -> Option<Declared<'a>> {
        let text = &name.text;
        let Some(item) = self.declared[target].get(text.as_str()).copied() else {
            let gives = |taken: &Imported| taken.alias.as_ref().unwrap_or(&taken.name).text == *text;
            let origin = self.imports[target].iter().find(|other| other.path != path && other.names.iter().any(gives));
            if let Some(origin) = origin {
                self.fail("E0502", name.span, format!("{path} only imports {text}, import it from {}", origin.path));
            } else {
                let public = self.public[target].clone();
                self.absent(path, name, &public);
            }
            return None;
        };
        if !item.public {
            let hint = match item.kind {
                Kind::Extern => "a C function is private to its file, write a pub fn that calls it",
                _ if item.test => "only tests of its own file can call a test",
                _ => "write pub before it to let other files use it",
            };
            let error = Diagnostic::new("E0503", name.span, format!("{text} is private to {path}"));
            self.errors.push(*error.note(item.name.span, hint));
        }
        Some(item)
    }

    /// Other files have to be able to write the types of what they can use.
    fn shown<'t>(&mut self, kind: &str, name: &Name, types: impl Iterator<Item = &'t TypeNode>) {
        let (number, mut seen) = (self.source.number(name.span.start), HashSet::new());
        for mut node in types {
            while let TypeNode::Array { element, .. } = node {
                node = element;
            }
            let TypeNode::Named(Name { text, span }) = node else { continue };
            let Some(inside) = self.declared[number].get(text.as_str()) else { continue };
            if inside.kind == Kind::Type && !inside.public && seen.insert(text) {
                let message = format!("the public {kind} {} mentions {text}, which is private", name.text);
                self.errors.push(*Diagnostic::new("E0504", *span, message).note(inside.name.span, "write pub before it"));
            }
        }
    }
}

/// The name that needs the fewest letters added, removed or replaced, if they are few.
pub fn nearest<'a>(name: &str, others: &[&'a str]) -> Option<&'a str> {
    let (mut best, mut least) = (None, (name.len() / 3).max(1) + 1);
    for other in others {
        let mut row: Vec<_> = (0..=other.len()).collect();
        for (n, letter) in name.bytes().enumerate() {
            let mut before = std::mem::replace(&mut row[0], n + 1);
            for (m, wanted) in other.bytes().enumerate() {
                let found = (row[m + 1] + 1).min(row[m] + 1).min(before + usize::from(letter != wanted));
                before = std::mem::replace(&mut row[m + 1], found);
            }
        }
        if row[other.len()] < least {
            (best, least) = (Some(*other), row[other.len()]);
        }
    }
    best
}

fn rename(program: &mut Program, source: &Source, meanings: &[Meanings]) {
    let within = |span: Span| {
        let number = source.number(span.start);
        Names { number, meanings: &meanings[number] }
    };
    for item in &mut program.externs {
        let names = within(item.span);
        names.function(&mut item.name);
        names.signature(&mut item.params, &mut item.result);
    }
    for item in &mut program.structs {
        let names = within(item.span);
        if item.name.text != "unit" {
            names.structure(&mut item.name);
        }
        names.signature(&mut item.fields, &mut None);
    }
    for item in &mut program.enums {
        let names = within(item.span);
        if item.name.text != "unit" {
            names.structure(&mut item.name);
        }
        item.cases.iter_mut().for_each(|case| names.signature(&mut case.fields, &mut None));
    }
    for item in &mut program.functions {
        let names = within(item.span);
        names.function(&mut item.name);
        names.signature(&mut item.params, &mut item.result);
        names.block(&mut item.body);
    }
}

/// Replaces the names in one file.
struct Names<'a> {
    number: usize,
    meanings: &'a Meanings,
}

impl Names<'_> {
    fn change(&self, name: &mut Name) {
        name.text = self.meanings.get(&name.text).cloned().unwrap_or_else(|| unique(&name.text, self.number));
    }

    fn structure(&self, name: &mut Name) {
        if Type::scalar(&name.text).is_none() {
            self.change(name);
        }
    }

    fn function(&self, name: &mut Name) {
        if Type::built_in(&name.text).is_none() {
            self.change(name);
        }
    }

    fn signature(&self, params: &mut [Param], result: &mut Option<TypeNode>) {
        params.iter_mut().map(|param| &mut param.ty).chain(result).for_each(|ty| self.ty(ty));
    }

    fn ty(&self, node: &mut TypeNode) {
        match node {
            TypeNode::Named(name) => self.structure(name),
            TypeNode::Array { element, .. } => self.ty(element),
        }
    }

    fn block(&self, block: &mut Block) {
        block.statements.iter_mut().for_each(|statement| self.statement(statement));
    }

    fn statement(&self, node: &mut Stmt) {
        match &mut node.kind {
            StmtKind::Let { ty, value, .. } => {
                if let Some(ty) = ty {
                    self.ty(ty);
                }
                self.expression(value);
            }
            StmtKind::Assign { value, .. } | StmtKind::Print(value) | StmtKind::Call(value) => self.expression(value),
            StmtKind::AssignPlace { place, value } => {
                self.expression(place);
                self.expression(value);
            }
            StmtKind::If { condition, then, otherwise } => {
                self.expression(condition);
                self.block(then);
                if let Some(otherwise) = otherwise {
                    self.block(otherwise);
                }
            }
            StmtKind::While { condition, body } => {
                self.expression(condition);
                self.block(body);
            }
            StmtKind::Match { value, arms, otherwise } => {
                self.expression(value);
                arms.iter_mut().map(|arm| &mut arm.body).chain(otherwise).for_each(|body| self.block(body));
            }
            StmtKind::Return(value) => value.iter_mut().for_each(|value| self.expression(value)),
        }
    }

    fn expression(&self, node: &mut Expr) {
        match &mut node.kind {
            ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) | ExprKind::Str(_) | ExprKind::Name(_) => {}
            ExprKind::Unary { operand: part, .. }
            | ExprKind::Fill { value: part, .. }
            | ExprKind::Lend(part)
            | ExprKind::Move(part) => self.expression(part),
            ExprKind::Field { base, owner, .. } => {
                if let Some(owner) = owner {
                    *owner = self.meanings.get(owner).cloned().unwrap_or_else(|| unique(owner, self.number));
                }
                self.expression(base);
            }
            ExprKind::Binary { left, right, .. } | ExprKind::Index { base: left, index: right } => {
                self.expression(left);
                self.expression(right);
            }
            ExprKind::New { length, value } => {
                if let Some(length) = length {
                    self.expression(length);
                }
                self.expression(value);
            }
            ExprKind::Array(parts) => parts.iter_mut().for_each(|part| self.expression(part)),
            ExprKind::Call { name, args } => {
                self.function(name);
                args.iter_mut().for_each(|arg| self.expression(arg));
            }
            ExprKind::Make { name, fields, .. } => {
                self.function(name);
                fields.iter_mut().for_each(|init| self.expression(&mut init.value));
            }
        }
    }
}
