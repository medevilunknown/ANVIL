//! Recursive descent parser, mirroring compiler/parsing.py.

use crate::ast::{Arm, Block, Case, Enum, Expr, ExprKind, Extern, Function, Import, Imported, Init, Name, Param, Program, Stmt, StmtKind, Struct, TypeNode};
use crate::lexer::{tokenize, Kind, Token};
use crate::source::{in_library, package, Diagnostic, Source, Span};

/// Bounds recursion here and in every later pass over the tree.
pub const MAX_DEPTH: usize = 128;

/// Weakest first. Comparisons do not chain.
const LEVELS: [&[&str]; 5] = [
    &["||"],
    &["&&"],
    &["==", "!=", "<", "<=", ">", ">="],
    &["+", "-"],
    &["*", "/", "%"],
];
const COMPARISON: usize = 2;
/// Two arrays of this size already exceed the usual stack.
const MAX_LENGTH: u32 = 1 << 24;
const LITERAL_LENGTH: &str = "the length of an array must be an integer literal";
const NOT_PUBLIC: &str = "a C function is private to its file, write a pub fn that calls it";

type Parsed<T> = Result<T, Box<Diagnostic>>;

/// The declarations of all files, as one program.
///
/// Files that are imported are added to the source.
pub fn parse(source: &mut Source) -> Parsed<Program> {
    let mut programs = Vec::new();
    while programs.len() < source.count() {
        let number = programs.len();
        let (text, start) = source.text(number);
        let program = file(text, start)?;
        for item in &program.imports {
            if source.of_library(number) && !in_library(&item.path) {
                let message = "a file of the library can only import others of the library, by name";
                return Err(Diagnostic::new("E0500", item.path_span, message));
            }
            source.request(number, &item.path)?;
        }
        programs.push(program);
    }
    let mut programs = programs.into_iter();
    let mut program = programs.next().expect("a program has a file");
    for Program { imports, externs, structs, enums, functions, span: _, problems: _, unknown: _, library: _ } in programs {
        program.imports.extend(imports);
        program.externs.extend(externs);
        program.structs.extend(structs);
        program.enums.extend(enums);
        program.functions.extend(functions);
    }
    Ok(program)
}

fn file(text: &str, start: usize) -> Parsed<Program> {
    Parser { tokens: tokenize(text, start)?, start, at: 0, nesting: 0 }.program()
}

/// A program of one file, for tests.
#[cfg(test)]
pub fn parse_text(text: &str) -> Parsed<Program> {
    file(text, 0)
}

/// Whether this is a path that cannot leave the folders of headers, and cannot end the line of C that it is put in.
fn is_header(path: &str) -> bool {
    path.split('/').all(|part| {
        part.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            && part.chars().all(|c| c.is_ascii_alphanumeric() || "_+.-".contains(c))
    })
}

struct Parser {
    /// Where the file starts.
    start: usize,
    tokens: Vec<Token>,
    at: usize,
    nesting: usize,
}

impl Parser {
    fn span(&self) -> Span {
        self.tokens[self.at].span
    }

    fn fail<T>(&self, message: impl Into<String>) -> Parsed<T> {
        Err(Diagnostic::new("E0100", self.span(), message))
    }

    fn too_deep<T>(&self, span: Span) -> Parsed<T> {
        Err(Diagnostic::new("E0101", span, format!("nesting exceeds {MAX_DEPTH} levels")))
    }

    fn at(&self, fixed: &str) -> bool {
        matches!(self.tokens[self.at].kind, Kind::Fixed(found) if found == fixed)
    }

    fn at_end(&self) -> bool {
        self.tokens[self.at].kind == Kind::End
    }

    fn accept(&mut self, fixed: &str) -> bool {
        let found = self.at(fixed);
        self.at += usize::from(found);
        found
    }

    fn expect(&mut self, fixed: &str) -> Parsed<Span> {
        let span = self.span();
        if self.accept(fixed) {
            Ok(span)
        } else {
            self.fail(format!("expected {fixed}"))
        }
    }

    fn accept_name(&mut self) -> Option<Name> {
        let Token { kind: Kind::Name(text), span } = &self.tokens[self.at] else { return None };
        let name = Name { text: text.clone(), span: *span };
        self.at += 1;
        Some(name)
    }

    fn name(&mut self) -> Parsed<Name> {
        match self.accept_name() {
            Some(name) => Ok(name),
            None => self.fail("expected identifier"),
        }
    }

    fn enter(&mut self) -> Parsed<()> {
        self.nesting += 1;
        if self.nesting > MAX_DEPTH {
            return self.too_deep(self.span());
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.nesting -= 1;
    }

    fn program(&mut self) -> Parsed<Program> {
        let (mut imports, mut externs, mut structs) = (Vec::new(), Vec::new(), Vec::new());
        let (mut enums, mut functions) = (Vec::new(), Vec::new());
        while !self.at_end() {
            if self.at("import") {
                if !(externs.is_empty() && structs.is_empty() && enums.is_empty() && functions.is_empty()) {
                    return self.fail("imports stand at the top of a file");
                }
                imports.push(self.imported()?);
            } else if self.at("struct") || self.at("pub") && self.tokens[self.at + 1].kind == Kind::Fixed("struct") {
                structs.push(self.structure()?);
            } else if self.at("enum") || self.at("pub") && self.tokens[self.at + 1].kind == Kind::Fixed("enum") {
                enums.push(self.enumeration()?);
            } else if self.at("fn") || self.at("pub") {
                functions.push(self.function(self.span(), Vec::new())?);
            } else if self.at_word("extern") {
                externs.push(self.foreign(self.span(), Vec::new())?);
            } else if self.at("@") {
                let start = self.span();
                self.at += 1;
                if self.at_word("test") {
                    functions.push(self.test(start)?);
                } else if self.at_word("deny") {
                    let deny = self.denied()?;
                    functions.push(self.function(start, deny)?);
                } else if self.at_word("assume") {
                    let assume = self.effects(true)?;
                    if self.at("fn") {
                        return self.fail("a Mend function is checked, so it takes @deny instead of @assume");
                    }
                    if self.at("pub") {
                        return self.fail(NOT_PUBLIC);
                    }
                    if !self.at_word("extern") {
                        return self.fail("expected extern");
                    }
                    externs.push(self.foreign(start, assume)?);
                } else {
                    return self.fail("expected deny, assume or test after @");
                }
            } else {
                return self.fail("expected fn, struct, enum or extern");
            }
        }
        let span = Span::new(self.start, self.span().end);
        Ok(Program { span, imports, externs, structs, enums, functions, problems: Vec::new(), unknown: Vec::new(), library: false })
    }

    fn test(&mut self, start: Span) -> Parsed<Function> {
        self.at += 1;
        if self.at_word("extern") {
            return self.fail("a C function cannot be a test, write a test that calls it");
        }
        let mut deny = Vec::new();
        if self.accept("@") {
            if !self.at_word("deny") {
                return self.fail("expected deny after @");
            }
            deny = self.denied()?;
        }
        Ok(Function { test: true, ..self.function(start, deny)? })
    }

    fn denied(&mut self) -> Parsed<Vec<Name>> {
        let deny = self.effects(false)?;
        if self.at_word("extern") {
            return self.fail("a C function cannot be checked, so it takes @assume instead of @deny");
        }
        if self.at("@") && self.tokens[self.at + 1].kind == Kind::Name("test".into()) {
            return self.fail("write @test before the contract");
        }
        Ok(deny)
    }

    fn imported(&mut self) -> Parsed<Import> {
        let (start, mut names) = (self.expect("import")?, Vec::new());
        while names.is_empty() || self.accept(",") {
            let name = self.name()?;
            let renamed = self.at_word("as");
            self.at += usize::from(renamed);
            let alias = if renamed { Some(self.name()?) } else { None };
            names.push(Imported { span: name.span.to(alias.as_ref().map_or(name.span, |alias| alias.span)), name, alias });
        }
        if !self.at_word("from") {
            return self.fail("expected from and a library name or the path of a file");
        }
        self.at += 1;
        let Token { kind, span: path_span } = self.tokens[self.at].clone();
        let (path, valid) = match kind {
            Kind::Name(name) => (name, true),
            Kind::Str(path) => (path.clone(), is_header(&path) && path.ends_with(".mend")),
            _ => return self.fail("expected a library name or the path of a file in quotes"),
        };
        if !valid {
            let message = "a file to import is a relative path such as rows.mend, without ..";
            return Err(Diagnostic::new("E0500", path_span, message));
        }
        if package(&path).is_some() {
            let message = "import a package by its name, without quotes. Its other files are its own";
            return Err(Diagnostic::new("E0500", path_span, message));
        }
        self.at += 1;
        Ok(Import { span: start.to(path_span), names, path, path_span })
    }

    /// Whether a word follows that is special only here, and a name everywhere else.
    fn at_word(&self, word: &str) -> bool {
        matches!(&self.tokens[self.at].kind, Kind::Name(name) if name == word)
    }

    fn foreign(&mut self, start: Span, assume: Vec<Name>) -> Parsed<Extern> {
        self.at += 1;
        let Token { kind: Kind::Str(header), span } = &self.tokens[self.at] else {
            return self.fail("expected the name of a C header in quotes");
        };
        let header = header.clone();
        if !is_header(&header) {
            return Err(Diagnostic::new("E0100", *span, "a header is a relative path such as stdlib.h"));
        }
        self.at += 1;
        self.expect("fn")?;
        let (name, params, end, result) = self.signature()?;
        let end = result.as_ref().map_or(end, TypeNode::span);
        Ok(Extern { span: start.to(end), assume, header, name, params, result })
    }

    /// The name, the parameters, where they end, and the result.
    fn signature(&mut self) -> Parsed<(Name, Vec<Param>, Span, Option<TypeNode>)> {
        let name = self.name()?;
        self.expect("(")?;
        let params = self.declarations(")", true)?;
        let end = self.expect(")")?;
        let result = if self.accept("->") { Some(self.ty()?) } else { None };
        Ok((name, params, end, result))
    }

    fn structure(&mut self) -> Parsed<Struct> {
        let start = self.span();
        let public = self.accept("pub");
        self.expect("struct")?;
        let name = self.name()?;
        self.expect("{")?;
        if self.at("}") {
            return self.fail("a structure needs at least one field");
        }
        let fields = self.declarations("}", false)?;
        let end = self.expect("}")?;
        Ok(Struct { span: start.to(end), public, name, fields })
    }

    fn enumeration(&mut self) -> Parsed<Enum> {
        let start = self.span();
        let public = self.accept("pub");
        self.expect("enum")?;
        let name = self.name()?;
        self.expect("{")?;
        if self.at("}") {
            return self.fail("an enumeration needs at least one case");
        }
        let mut cases = Vec::new();
        while !self.at("}") {
            let name = self.name()?;
            let (mut span, mut fields) = (name.span, Vec::new());
            if self.accept("(") {
                if self.at(")") {
                    return self.fail("a case without fields has no parentheses");
                }
                fields = self.declarations(")", false)?;
                span = span.to(self.expect(")")?);
            }
            cases.push(Case { span, name, fields });
            if !self.accept(",") {
                break;
            }
        }
        let end = self.expect("}")?;
        Ok(Enum { span: start.to(end), public, name, cases })
    }

    /// Names with their types, up to a closing token. Those of a function can be marked with mut or move.
    fn declarations(&mut self, end: &str, marked: bool) -> Parsed<Vec<Param>> {
        let mut found = Vec::new();
        while !self.at(end) {
            let mutable = marked && self.accept("mut");
            let taken = marked && !mutable && self.accept("move");
            let name = self.name()?;
            self.expect(":")?;
            let ty = self.ty()?;
            found.push(Param { span: name.span.to(ty.span()), name: name.text, mutable, taken, ty });
            if !self.accept(",") {
                break;
            }
        }
        Ok(found)
    }

    fn function(&mut self, start: Span, deny: Vec<Name>) -> Parsed<Function> {
        let public = self.accept("pub");
        if public && self.at("@") {
            return self.fail("write pub after the contract, right before fn");
        }
        if public && self.at_word("extern") {
            return self.fail(NOT_PUBLIC);
        }
        self.expect("fn")?;
        let (name, params, _, result) = self.signature()?;
        let body = self.block()?;
        Ok(Function { span: start.to(body.span), test: false, deny, public, name, params, result, body })
    }

    /// The effects after deny, or after assume, where each has a no in front.
    fn effects(&mut self, claims: bool) -> Parsed<Vec<Name>> {
        self.at += 1;
        self.expect("(")?;
        let mut effects = Vec::new();
        while effects.is_empty() || !self.at(")") {
            if claims {
                if !self.at_word("no") {
                    return self.fail("expected no and an effect, as in @assume(no io)");
                }
                self.at += 1;
            }
            effects.push(self.name()?);
            if !self.accept(",") {
                break;
            }
        }
        self.expect(")")?;
        Ok(effects)
    }

    fn ty(&mut self) -> Parsed<TypeNode> {
        let start = self.span();
        if !self.accept("[") {
            return Ok(TypeNode::Named(self.name()?));
        }
        self.enter()?;
        let length = match self.tokens[self.at].kind {
            Kind::Int(length) => Some(self.length(length)?),
            Kind::Name(_) if !self.is_of(self.at + 1) && !self.is_of(self.at) => None,
            Kind::Fixed("[") if !self.is_of(self.at) => None,
            _ => return self.fail(LITERAL_LENGTH),
        };
        let element = Box::new(self.ty()?);
        self.leave();
        let end = self.expect("]")?;
        Ok(TypeNode::Array { span: start.to(end), length, element })
    }

    /// The length of an array and the word of. That word is not reserved.
    fn length(&mut self, value: u64) -> Parsed<u32> {
        let length = match u32::try_from(value) {
            Ok(length @ 1..=MAX_LENGTH) => length,
            _ => return Err(Diagnostic::new("E0306", self.span(), format!("an array has 1 to {MAX_LENGTH} elements"))),
        };
        self.at += 1;
        if !self.is_of(self.at) {
            return self.fail("expected of");
        }
        self.at += 1;
        Ok(length)
    }

    fn is_of(&self, at: usize) -> bool {
        matches!(&self.tokens[at].kind, Kind::Name(name) if name == "of")
    }

    fn block(&mut self) -> Parsed<Block> {
        self.enter()?;
        let start = self.expect("{")?;
        let mut statements = Vec::new();
        while !self.at("}") && !self.at_end() {
            statements.push(self.statement()?);
        }
        let end = self.expect("}")?;
        self.leave();
        Ok(Block { span: start.to(end), statements })
    }

    fn statement(&mut self) -> Parsed<Stmt> {
        let start = self.span();
        if self.accept("let") {
            let mutable = self.accept("mut");
            let name = self.name()?;
            let ty = if self.accept(":") { Some(self.ty()?) } else { None };
            self.expect("=")?;
            let value = self.given()?;
            let span = start.to(value.span);
            return Ok(Stmt { span, kind: StmtKind::Let { name, mutable, ty, value } });
        }
        if self.accept("print") {
            self.expect("(")?;
            let value = self.expression()?;
            let end = self.expect(")")?;
            return Ok(Stmt { span: start.to(end), kind: StmtKind::Print(value) });
        }
        if self.at("if") {
            return self.conditional();
        }
        if self.at("match") {
            return self.matched();
        }
        if self.accept("while") {
            let condition = self.expression()?;
            let body = self.block()?;
            let span = start.to(body.span);
            return Ok(Stmt { span, kind: StmtKind::While { condition, body } });
        }
        if self.accept("return") {
            if self.at("}") {
                return Ok(Stmt { span: start, kind: StmtKind::Return(None) });
            }
            let value = self.given()?;
            return Ok(Stmt { span: start.to(value.span), kind: StmtKind::Return(Some(value)) });
        }
        if let Some(name) = self.accept_name() {
            if self.at("(") {
                let (call, _) = self.call(name, None)?;
                if matches!(call.kind, ExprKind::Make { .. }) {
                    return Err(Diagnostic::new("E0100", call.span, "a value is not a statement"));
                }
                return Ok(Stmt { span: call.span, kind: StmtKind::Call(call) });
            }
            if self.at("[") || self.at(".") {
                let root = Expr { span: name.span, kind: ExprKind::Name(name.text) };
                let (place, _) = self.postfix(root, 1, false)?;
                self.expect("=")?;
                let value = self.given()?;
                return Ok(Stmt { span: start.to(value.span), kind: StmtKind::AssignPlace { place, value } });
            }
            if !self.accept("=") {
                return self.fail("expected =, [, . or ( after identifier");
            }
            let value = self.given()?;
            return Ok(Stmt { span: start.to(value.span), kind: StmtKind::Assign { name, value } });
        }
        self.fail("expected a statement or }")
    }

    fn conditional(&mut self) -> Parsed<Stmt> {
        let start = self.expect("if")?;
        let condition = self.expression()?;
        let then = self.block()?;
        let otherwise = if !self.accept("else") {
            None
        } else if self.at("if") {
            self.enter()?;
            let nested = self.conditional()?;
            self.leave();
            Some(Block { span: nested.span, statements: vec![nested] })
        } else {
            Some(self.block()?)
        };
        let span = start.to(otherwise.as_ref().map_or(then.span, |block| block.span));
        Ok(Stmt { span, kind: StmtKind::If { condition, then, otherwise } })
    }

    fn matched(&mut self) -> Parsed<Stmt> {
        let start = self.expect("match")?;
        let value = self.expression()?;
        self.enter()?;
        self.expect("{")?;
        let (mut arms, mut otherwise) = (Vec::new(), None);
        while !self.at("}") && !self.at_end() {
            if self.accept("else") {
                otherwise = Some(self.block()?);
                if !self.at("}") {
                    return self.fail("else is the last part of a match");
                }
                break;
            }
            let Some(name) = self.accept_name() else { return self.fail("expected the name of a case, else or }") };
            if self.at(".") {
                return self.fail("in a match, a case is written without its type");
            }
            let parts = if self.accept("(") { self.parts()? } else { Vec::new() };
            let body = self.block()?;
            arms.push(Arm { span: name.span.to(body.span), name, parts, body });
        }
        let end = self.expect("}")?;
        self.leave();
        Ok(Stmt { span: start.to(end), kind: StmtKind::Match { value, arms, otherwise } })
    }

    /// The fields of a case in a match, after the opening parenthesis.
    fn parts(&mut self) -> Parsed<Vec<Name>> {
        let mut parts = Vec::new();
        while parts.is_empty() || !self.at(")") {
            parts.push(self.name()?);
            if self.at(":") {
                return self.fail("in a match, the fields of a case are written without values");
            }
            if !self.accept(",") {
                break;
            }
        }
        self.expect(")")?;
        Ok(parts)
    }

    // Expression methods return the node and its tree depth. Operator chains build
    // deep trees without recursion, so nesting alone does not bound later passes.
    fn expression(&mut self) -> Parsed<Expr> {
        Ok(self.binary(0)?.0)
    }

    /// An expression, or a variable that is given away.
    fn given(&mut self) -> Parsed<Expr> {
        if self.at("move") { Ok(self.marked()?.0) } else { self.expression() }
    }

    fn operator(&mut self, level: usize) -> Option<&'static str> {
        match self.tokens[self.at].kind {
            Kind::Fixed(op) if LEVELS[level].contains(&op) => Some(op),
            _ => None,
        }
    }

    fn binary(&mut self, level: usize) -> Parsed<(Expr, usize)> {
        if level == LEVELS.len() {
            return self.unary();
        }
        let (mut left, mut depth) = self.binary(level + 1)?;
        while let Some(op) = self.operator(level) {
            self.at += 1;
            let (right, right_depth) = self.binary(level + 1)?;
            let span = left.span.to(right.span);
            let kind = ExprKind::Binary { op, left: Box::new(left), right: Box::new(right) };
            left = Expr { span, kind };
            depth = depth.max(right_depth) + 1;
            if depth > MAX_DEPTH {
                return self.too_deep(span);
            }
            if level == COMPARISON {
                if self.operator(level).is_some() {
                    return self.fail("comparisons cannot be chained, use && or parentheses");
                }
                break;
            }
        }
        Ok((left, depth))
    }

    fn unary(&mut self) -> Parsed<(Expr, usize)> {
        let start = self.span();
        let op = match self.tokens[self.at].kind {
            Kind::Fixed(op @ ("-" | "!")) => op,
            Kind::Fixed("new") => return self.new_array(),
            _ => {
                let (node, depth) = self.primary()?;
                return self.postfix(node, depth, true);
            }
        };
        self.at += 1;
        if op == "-" {
            if let Token { kind: Kind::Int(value), span } = self.tokens[self.at] {
                self.at += 1;
                let kind = ExprKind::Int(0i64.wrapping_sub_unsigned(value));
                return Ok((Expr { span: start.to(span), kind }, 1));
            }
            if let Token { kind: Kind::Float(bits), span } = self.tokens[self.at] {
                self.at += 1;
                return Ok((Expr { span: start.to(span), kind: ExprKind::Float(bits ^ 1 << 63) }, 1));
            }
        }
        self.enter()?;
        let (operand, depth) = self.unary()?;
        self.leave();
        if depth >= MAX_DEPTH {
            return self.too_deep(start);
        }
        let span = start.to(operand.span);
        Ok((Expr { span, kind: ExprKind::Unary { op, operand: Box::new(operand) } }, depth + 1))
    }

    fn new_array(&mut self) -> Parsed<(Expr, usize)> {
        let start = self.expect("new")?;
        let (node, depth) = if self.at("[") { self.array(Some(start))? } else { self.primary()? };
        if matches!(node.kind, ExprKind::New { .. }) {
            return Ok((node, depth));
        }
        let (node, depth) = self.postfix(node, depth, true)?;
        if depth >= MAX_DEPTH {
            return self.too_deep(start);
        }
        let span = start.to(node.span);
        Ok((Expr { span, kind: ExprKind::New { length: None, value: Box::new(node) } }, depth + 1))
    }

    /// The parts of a value. With `made`, it can also be a new value of a case with fields.
    fn postfix(&mut self, mut node: Expr, mut depth: usize, made: bool) -> Parsed<(Expr, usize)> {
        loop {
            let base = node.span;
            if self.at("[") {
                let (index, index_depth, end) = self.subscript()?;
                let kind = ExprKind::Index { base: Box::new(node), index: Box::new(index) };
                node = Expr { span: base.to(end), kind };
                depth = depth.max(index_depth) + 1;
            } else if self.accept(".") {
                let Some(name) = self.accept_name() else { return self.fail("expected the name of a field") };
                let owner = if let ExprKind::Name(name) = &node.kind { Some(name.clone()) } else { None };
                if let (true, Some(text)) = (made && self.at("("), &owner) {
                    (node, depth) = self.call(Name { text: text.clone(), span: base }, Some(name))?;
                    continue;
                }
                node = Expr { span: base.to(name.span), kind: ExprKind::Field { base: Box::new(node), name, owner } };
                depth += 1;
            } else {
                return Ok((node, depth));
            }
            if depth > MAX_DEPTH {
                return self.too_deep(node.span);
            }
        }
    }

    /// An index in brackets, its depth and the closing bracket.
    fn subscript(&mut self) -> Parsed<(Expr, usize, Span)> {
        self.enter()?;
        self.expect("[")?;
        let (index, depth) = self.binary(0)?;
        self.leave();
        Ok((index, depth, self.expect("]")?))
    }

    fn primary(&mut self) -> Parsed<(Expr, usize)> {
        let span = self.span();
        if let Some(name) = self.accept_name() {
            if self.at("(") {
                return self.call(name, None);
            }
            return Ok((Expr { span, kind: ExprKind::Name(name.text) }, 1));
        }
        let kind = match &self.tokens[self.at].kind {
            Kind::Int(value) => match i64::try_from(*value) {
                Ok(value) => ExprKind::Int(value),
                Err(_) => {
                    let message = "integer literal does not fit in i64";
                    return Err(Diagnostic::new("E0003", span, message));
                }
            },
            Kind::Float(bits) => ExprKind::Float(*bits),
            Kind::Str(value) => ExprKind::Str(value.clone()),
            Kind::Fixed("true") => ExprKind::Bool(true),
            Kind::Fixed("false") => ExprKind::Bool(false),
            Kind::Fixed("(") => {
                self.at += 1;
                self.enter()?;
                let result = self.binary(0)?;
                self.leave();
                self.expect(")")?;
                return Ok(result);
            }
            Kind::Fixed("[") => return self.array(None),
            _ => return self.fail("expected an expression"),
        };
        self.at += 1;
        Ok((Expr { span, kind }, 1))
    }

    /// An array. After the word new, its length can be any expression.
    fn array(&mut self, new: Option<Span>) -> Parsed<(Expr, usize)> {
        self.enter()?;
        let start = self.expect("[")?;
        if self.at("]") {
            return self.fail("an array needs at least one element");
        }
        let (kind, depth) = match self.tokens[self.at].kind {
            Kind::Int(length) if new.is_none() && self.is_of(self.at + 1) => {
                let length = self.length(length)?;
                let (value, depth) = self.binary(0)?;
                (ExprKind::Fill { length, value: Box::new(value) }, depth)
            }
            _ => {
                let (mut items, mut depth) = (Vec::new(), 0);
                while !self.at("]") {
                    let (item, item_depth) = self.binary(0)?;
                    depth = depth.max(item_depth);
                    if self.is_of(self.at) {
                        let Some(new) = new.filter(|_| items.is_empty()) else {
                            let message = format!("{LITERAL_LENGTH}, or write new before the array");
                            return Err(Diagnostic::new("E0100", item.span, message));
                        };
                        self.at += 1;
                        let (value, value_depth) = self.binary(0)?;
                        let end = self.expect("]")?;
                        self.leave();
                        depth = depth.max(value_depth);
                        if depth >= MAX_DEPTH {
                            return self.too_deep(start);
                        }
                        let kind = ExprKind::New { length: Some(Box::new(item)), value: Box::new(value) };
                        return Ok((Expr { span: new.to(end), kind }, depth + 1));
                    }
                    items.push(item);
                    if !self.accept(",") {
                        break;
                    }
                }
                (ExprKind::Array(items), depth)
            }
        };
        let end = self.expect("]")?;
        self.leave();
        if depth >= MAX_DEPTH {
            return self.too_deep(start);
        }
        Ok((Expr { span: start.to(end), kind }, depth + 1))
    }

    /// A variable or a part of one after mut or move.
    fn marked(&mut self) -> Parsed<(Expr, usize)> {
        let start = self.span();
        let lent = self.accept("mut");
        if !lent {
            self.expect("move")?;
        }
        let span = self.span();
        let Some(name) = self.accept_name() else {
            return self.fail(if lent {
                "expected the variable to change after mut"
            } else {
                "expected the variable to give away after move"
            });
        };
        let (place, depth) = self.postfix(Expr { span, kind: ExprKind::Name(name.text) }, 1, false)?;
        if depth >= MAX_DEPTH {
            return self.too_deep(start);
        }
        let span = start.to(place.span);
        let kind = if lent { ExprKind::Lend(Box::new(place)) } else { ExprKind::Move(Box::new(place)) };
        Ok((Expr { span, kind }, depth + 1))
    }

    fn call(&mut self, name: Name, case: Option<Name>) -> Parsed<(Expr, usize)> {
        self.enter()?;
        self.expect("(")?;
        let named = matches!(self.tokens[self.at].kind, Kind::Name(_))
            && matches!(self.tokens[self.at + 1].kind, Kind::Fixed(":"));
        if let (Some(case), false) = (&case, named) {
            let message = format!("expected the name of a field and :, as in {}.{}(field: 1)", name.text, case.text);
            return self.fail(message);
        }
        let (mut args, mut fields, mut depth) = (Vec::new(), Vec::new(), 0);
        while !self.at(")") {
            let field = if named { Some(self.name()?) } else { None };
            if named {
                self.expect(":")?;
            }
            let (value, value_depth) = if self.at("move") || !named && self.at("mut") { self.marked()? } else { self.binary(0)? };
            match field {
                Some(name) => fields.push(Init { span: name.span.to(value.span), name, value }),
                None => args.push(value),
            }
            depth = depth.max(value_depth);
            if !self.accept(",") {
                break;
            }
        }
        let end = self.expect(")")?;
        self.leave();
        if depth >= MAX_DEPTH {
            return self.too_deep(name.span);
        }
        let span = name.span.to(end);
        let kind = if named { ExprKind::Make { name, case: case.map(Box::new), fields } } else { ExprKind::Call { name, args } };
        Ok((Expr { span, kind }, depth + 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence_and_spans() {
        let text = "fn main() { print(1 + 2 * 3) }";
        let program = parse_text(text).unwrap();
        let StmtKind::Print(value) = &program.functions[0].body.statements[0].kind else { panic!() };
        assert_eq!(&text[value.span.start..value.span.end], "1 + 2 * 3");
        let ExprKind::Binary { op: "+", right, .. } = &value.kind else { panic!() };
        assert!(matches!(right.kind, ExprKind::Binary { op: "*", .. }));
    }

    #[test]
    fn minimum_integer_needs_its_sign() {
        assert!(parse_text("fn main() { print(-9223372036854775808) }").is_ok());
        assert_eq!(parse_text("fn main() { print(9223372036854775808) }").unwrap_err().code, "E0003");
    }

    #[test]
    fn deep_input_is_rejected() {
        let text = format!("fn main() {{ print({}1{}) }}", "(".repeat(100_000), ")".repeat(100_000));
        assert_eq!(parse_text(&text).unwrap_err().code, "E0101");
    }
}
