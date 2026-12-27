//! Name resolution, type checking, mutability and return paths, mirroring
//! compiler/checker.py. Checking continues after an error. Which errors are
//! reported, and which are left out as consequences, must match exactly.

use std::collections::{HashMap, HashSet};
use std::fmt;

use crate::ast::{Block, Expr, ExprKind, Function, Name, Program, Stmt, StmtKind, TypeNode};
use crate::effects::Effect;
use crate::source::{Diagnostic, Span};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Type {
    I64,
    Bool,
    Str,
    /// The result of a function that returns nothing. It has no name in source.
    Unit,
    Array(Array),
    /// A register that refers to an array. Only in the IR.
    Ref(Array),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Array {
    pub length: u32,
    pub element: Element,
}

/// The types an array can hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Element {
    I64,
    Bool,
    Str,
}

impl Element {
    pub fn ty(self) -> Type {
        match self {
            Element::I64 => Type::I64,
            Element::Bool => Type::Bool,
            Element::Str => Type::Str,
        }
    }
}

impl Type {
    pub fn array(self) -> Option<Array> {
        if let Type::Array(array) = self { Some(array) } else { None }
    }

    fn element(self) -> Option<Element> {
        [Element::I64, Element::Bool, Element::Str].into_iter().find(|element| element.ty() == self)
    }

    /// The type that an annotation names, or None if there is none.
    pub(crate) fn parse(node: &TypeNode) -> Option<Type> {
        match node {
            TypeNode::Named(name) => match name.text.as_str() {
                "i64" => Some(Type::I64),
                "bool" => Some(Type::Bool),
                "str" => Some(Type::Str),
                _ => None,
            },
            TypeNode::Array { length, element, .. } => {
                Type::parse(element)?.element().map(|element| Type::Array(Array { length: *length, element }))
            }
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Type::I64 => f.write_str("i64"),
            Type::Bool => f.write_str("bool"),
            Type::Str => f.write_str("str"),
            Type::Unit => f.write_str("unit"),
            Type::Array(Array { length, element }) => write!(f, "[{length} of {}]", element.ty()),
            Type::Ref(array) => write!(f, "&{}", Type::Array(*array)),
        }
    }
}

/// What later stages need to know about an accepted program. Spans work as
/// keys because an expression is always longer than its operands, and
/// parentheses do not make a node.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// The type of every expression.
    pub types: HashMap<Span, Type>,
    /// Every read or assignment of a binding, with the span that declared it.
    pub uses: HashMap<Span, Span>,
}

/// A type, or None if it is unknown because something was already reported.
/// Nothing more is said about such a value.
type Known = Option<Type>;

const NESTED: &str = "an array cannot hold arrays yet";

/// Check a parsed program. On failure, returns every error by position.
pub fn check(program: &Program) -> Result<Facts, Vec<Diagnostic>> {
    let mut report = Report::default();
    let mut first: HashMap<&str, usize> = HashMap::new();
    let mut names = HashMap::new();
    for (at, function) in program.functions.iter().enumerate() {
        let name = &function.name;
        let earlier = *first.entry(&name.text).or_insert(at);
        names.insert(name.text.as_str(), (earlier == at).then_some(at));
        if earlier != at {
            report.add(
                Diagnostic::new("E0203", name.span, format!("duplicate function {}", name.text))
                    .note(program.functions[earlier].name.span, "first defined here"),
            );
        }
    }
    match first.get("main").map(|&at| &program.functions[at]) {
        None => {
            let end = program.span.end;
            report.fail("E0204", Span::new(end, end), "expected a function named main");
        }
        Some(main) if !main.params.is_empty() || main.result.is_some() => {
            report.fail("E0204", main.name.span, "main takes no parameters and returns nothing");
        }
        Some(_) => {}
    }
    // Signatures first, so calls may refer to functions defined later.
    let functions: Vec<Signature> = program
        .functions
        .iter()
        .map(|function| Signature {
            name: &function.name,
            params: function.params.iter().map(|p| report.annotation(&p.ty)).collect(),
            result: function.result.as_ref().map_or(Some(Type::Unit), |ty| report.annotation(ty)),
        })
        .collect();
    for function in &program.functions {
        for (at, Name { text, span }) in function.deny.iter().enumerate() {
            if Effect::parse(text).is_none() {
                report.fail("E0206", *span, format!("unknown effect {text}, expected io, arithmetic or recursion"));
            } else if function.deny[..at].iter().any(|earlier| earlier.text == *text) {
                report.fail("E0206", *span, format!("{text} is denied twice"));
            }
        }
    }
    let mut checker = Checker {
        signature: None,
        functions: &functions,
        names,
        scopes: Vec::new(),
        facts: Facts::default(),
        report,
        no_function: HashSet::new(),
        no_binding: HashSet::new(),
        value_returned: false,
    };
    for (function, signature) in program.functions.iter().zip(&functions) {
        checker.function(function, signature);
    }
    let Checker { facts, report: Report(mut errors), .. } = checker;
    if errors.is_empty() {
        return Ok(facts);
    }
    // Stable, so errors at one place stay in the order they were found.
    errors.sort_by_key(|error| error.span.start);
    Err(errors)
}

#[derive(Default)]
struct Report(Vec<Diagnostic>);

impl Report {
    // Taking the box keeps large values out of the frames of recursive callers.
    #[allow(clippy::boxed_local)]
    fn add(&mut self, error: Box<Diagnostic>) {
        self.0.push(*error);
    }

    fn fail(&mut self, code: &'static str, span: Span, message: impl Into<String>) {
        self.add(Diagnostic::new(code, span, message));
    }

    /// The type an annotation names, reporting it if there is none.
    fn annotation(&mut self, node: &TypeNode) -> Known {
        let ty = Type::parse(node);
        if ty.is_none() {
            match node {
                TypeNode::Named(Name { text, span }) => {
                    self.fail("E0205", *span, format!("unknown type {text}, expected i64, bool or str"));
                }
                TypeNode::Array { element, .. } if matches!(**element, TypeNode::Array { .. }) => {
                    self.fail("E0205", element.span(), NESTED);
                }
                TypeNode::Array { element, .. } => {
                    self.annotation(element);
                }
            }
        }
        ty
    }
}

struct Signature<'a> {
    name: &'a Name,
    params: Vec<Known>,
    result: Known,
}

#[derive(Clone, Copy)]
struct Binding {
    ty: Known,
    mutable: bool,
    span: Span,
}

struct Checker<'a, 'f> {
    functions: &'f [Signature<'a>],
    /// Where each function is. None for a duplicate name, because a call may mean either.
    names: HashMap<&'a str, Option<usize>>,
    /// The function being checked.
    signature: Option<&'f Signature<'a>>,
    scopes: Vec<HashMap<&'a str, Binding>>,
    facts: Facts,
    report: Report,
    /// Unknown functions, reported once in the program.
    no_function: HashSet<&'a str>,
    /// Unknown bindings, reported once in a function.
    no_binding: HashSet<&'a str>,
    value_returned: bool,
}

impl<'a, 'f> Checker<'a, 'f> {
    fn function(&mut self, function: &'a Function, signature: &'f Signature<'a>) {
        self.signature = Some(signature);
        self.scopes = vec![HashMap::new()];
        self.no_binding.clear();
        self.value_returned = false;
        for (param, &ty) in function.params.iter().zip(&signature.params) {
            self.declare(&param.name, Binding { ty, mutable: false, span: param.name_span() });
        }
        let returned = self.block(&function.body);
        if let (false, Some(result)) = (returned, signature.result.filter(|ty| *ty != Type::Unit)) {
            let Name { text, span } = &function.name;
            self.report.fail("E0303", *span, format!("{text} can finish without returning {result}"));
        }
    }

    fn lookup(&mut self, name: &str) -> Option<&mut Binding> {
        self.scopes.iter_mut().rev().find_map(|scope| scope.get_mut(name))
    }

    fn declare(&mut self, name: &'a str, mut binding: Binding) {
        if let Some(&mut earlier) = self.lookup(name) {
            self.report.add(
                Diagnostic::new("E0201", binding.span, format!("duplicate binding {name}"))
                    .note(earlier.span, "first bound here"),
            );
            // Later uses may mean either one, so complain about neither.
            binding = Binding {
                ty: binding.ty.filter(|_| binding.ty == earlier.ty),
                mutable: binding.mutable || earlier.mutable,
                span: earlier.span,
            };
        }
        self.scopes.last_mut().expect("a function has a scope").insert(name, binding);
    }

    fn resolve(&mut self, name: &'a str, span: Span) -> Option<Binding> {
        let binding = self.lookup(name).copied();
        if let Some(binding) = binding {
            self.facts.uses.insert(span, binding.span);
        } else if self.no_binding.insert(name) {
            self.report.fail("E0200", span, format!("unknown binding {name}"));
        }
        binding
    }

    /// Check an expression against the type its place needs, if that is known.
    fn require(&mut self, node: &'a Expr, expected: Known) -> Known {
        self.require_unless(node, expected, None)
    }

    /// A value of type `also` is wrong too, but was reported with its neighbour.
    fn require_unless(&mut self, node: &'a Expr, expected: Known, also: Known) -> Known {
        let found = self.expression(node);
        if let (Some(ty), Some(wanted)) = (found, expected) {
            if ty != wanted && found != also {
                self.report.fail("E0300", node.span, format!("expected {wanted}, found {ty}"));
            }
        }
        found
    }

    /// Check an expression that has to produce something.
    fn value(&mut self, node: &'a Expr) -> Known {
        let ty = self.expression(node);
        if ty == Some(Type::Unit) {
            self.report.fail("E0300", node.span, "expected a value, found unit");
            return None;
        }
        ty
    }

    /// Check an expression that has to produce something an array can hold.
    fn element(&mut self, node: &'a Expr) -> Known {
        let ty = self.value(node)?;
        if ty.array().is_some() {
            self.report.fail("E0300", node.span, NESTED);
            return None;
        }
        Some(ty)
    }

    /// Check an index into a value of some type and return the type of the element.
    fn indexed(&mut self, ty: Known, span: Span, index: &'a Expr) -> Known {
        let array = ty.and_then(Type::array);
        if let (Some(ty), None) = (ty, array) {
            self.report.fail("E0300", span, format!("expected an array, found {ty}"));
        }
        self.require(index, Some(Type::I64));
        let Array { length, element } = array?;
        if let ExprKind::Int(value) = index.kind {
            if !(0..i64::from(length)).contains(&value) {
                self.report.fail("E0305", index.span, format!("index {value} is outside an array of {length}"));
            }
        }
        Some(element.ty())
    }

    /// Return whether every path through the block returns.
    fn block(&mut self, block: &'a Block) -> bool {
        self.scopes.push(HashMap::new());
        let (mut returned, mut reported) = (false, false);
        for statement in &block.statements {
            if returned && !reported {
                reported = true;
                self.report.fail("E0304", statement.span, "unreachable statement");
            }
            returned |= self.statement(statement);
        }
        self.scopes.pop();
        returned
    }

    fn statement(&mut self, node: &'a Stmt) -> bool {
        match &node.kind {
            StmtKind::Let { name, mutable, ty, value } => {
                let ty = match ty {
                    Some(annotation) => {
                        let ty = self.report.annotation(annotation);
                        self.require(value, ty);
                        ty
                    }
                    None => self.value(value),
                };
                self.declare(&name.text, Binding { ty, mutable: *mutable, span: name.span });
            }
            StmtKind::Assign { name, value } => {
                let ty = self.assigned(name);
                self.require(value, ty);
            }
            StmtKind::AssignItem { name, index, value } => {
                let ty = self.assigned(name);
                let element = self.indexed(ty, name.span, index);
                self.require(value, element);
            }
            StmtKind::Print(value) => {
                if let Some(ty @ Type::Array(_)) = self.value(value) {
                    self.report.fail("E0300", value.span, format!("print takes i64, bool or str, found {ty}"));
                }
            }
            StmtKind::Call(call) => {
                self.expression(call);
            }
            StmtKind::If { condition, then, otherwise } => {
                self.require(condition, Some(Type::Bool));
                let then = self.block(then);
                return otherwise.as_ref().is_some_and(|otherwise| self.block(otherwise)) && then;
            }
            StmtKind::While { condition, body } => {
                self.require(condition, Some(Type::Bool));
                self.block(body);
            }
            StmtKind::Return(value) => {
                self.returned(node.span, value.as_ref());
                return true;
            }
        }
        false
    }

    /// The type a binding takes, after checking that it can be assigned.
    fn assigned(&mut self, Name { text, span }: &'a Name) -> Known {
        let binding = self.resolve(text, *span)?;
        if !binding.mutable {
            self.report.add(
                Diagnostic::new("E0302", *span, format!("cannot assign to immutable binding {text}"))
                    .note(binding.span, "declare it with let mut to allow assignment"),
            );
            // One missing mut is one error.
            self.lookup(text)?.mutable = true;
        }
        binding.ty
    }

    fn returned(&mut self, span: Span, value: Option<&'a Expr>) {
        let signature = self.signature.expect("statements are inside a function");
        match (value, signature.result) {
            (None, Some(Type::Unit) | None) => {}
            (None, Some(result)) => {
                self.report.fail("E0300", span, format!("expected a {result} return value"));
            }
            (Some(value), Some(Type::Unit)) => {
                if !self.value_returned {
                    self.value_returned = true;
                    let message = format!("{} does not return a value", signature.name.text);
                    self.report.fail("E0300", value.span, message);
                }
                self.expression(value);
            }
            (Some(value), result) => {
                self.require(value, result);
            }
        }
    }

    fn expression(&mut self, node: &'a Expr) -> Known {
        let ty = self.infer(node)?;
        self.facts.types.insert(node.span, ty);
        Some(ty)
    }

    fn infer(&mut self, node: &'a Expr) -> Known {
        Some(match &node.kind {
            ExprKind::Int(_) => Type::I64,
            ExprKind::Bool(_) => Type::Bool,
            ExprKind::Str(_) => Type::Str,
            ExprKind::Name(name) => self.resolve(name, node.span)?.ty?,
            ExprKind::Unary { op, operand } => {
                let ty = if *op == "-" { Type::I64 } else { Type::Bool };
                self.require(operand, Some(ty));
                ty
            }
            ExprKind::Binary { op: op @ ("==" | "!="), left, right } => {
                let mut ty = self.expression(left);
                if let Some(found) = ty.filter(|ty| !matches!(ty, Type::I64 | Type::Bool)) {
                    let message = format!("{op} compares i64 or bool, found {found}");
                    self.report.fail("E0300", left.span, message);
                    ty = None;
                }
                self.require(right, ty);
                Type::Bool
            }
            ExprKind::Binary { op, left, right } => {
                let operand = if matches!(*op, "&&" | "||") { Type::Bool } else { Type::I64 };
                let found = self.require(left, Some(operand));
                self.require_unless(right, Some(operand), found);
                if matches!(*op, "+" | "-" | "*" | "/" | "%") { Type::I64 } else { Type::Bool }
            }
            ExprKind::Call { name, args } => self.call(name, args)?,
            ExprKind::Array(items) => {
                // The first element whose type is known decides for the others.
                let mut ty = None;
                for item in items {
                    if ty.is_none() {
                        ty = self.element(item);
                    } else {
                        self.require(item, ty);
                    }
                }
                let length = u32::try_from(items.len()).expect("the source is not that long");
                Type::Array(Array { length, element: ty?.element()? })
            }
            ExprKind::Fill { length, value } => {
                Type::Array(Array { length: *length, element: self.element(value)?.element()? })
            }
            ExprKind::Index { base, index } => {
                let ty = self.expression(base);
                self.indexed(ty, base.span, index)?
            }
            ExprKind::Field { base, name } => {
                let ty = self.expression(base)?;
                if ty.array().is_none() {
                    self.report.fail("E0300", base.span, format!("expected an array, found {ty}"));
                    return None;
                }
                if name.text != "len" {
                    self.report.fail("E0207", name.span, format!("an array has no field {}, only len", name.text));
                    return None;
                }
                Type::I64
            }
        })
    }

    fn call(&mut self, name: &'a Name, args: &'a [Expr]) -> Known {
        let functions = self.functions;
        let named = self.names.get(name.text.as_str()).copied();
        let callee = named.flatten().map(|at| &functions[at]);
        let mut params: &[Known] = &[];
        match callee {
            None => {
                if named.is_none() && self.no_function.insert(&name.text) {
                    self.report.fail("E0202", name.span, format!("unknown function {}", name.text));
                }
            }
            Some(callee) if callee.params.len() != args.len() => {
                let message = format!("{} takes {} arguments, found {}", name.text, callee.params.len(), args.len());
                self.report.add(Diagnostic::new("E0301", name.span, message).note(callee.name.span, "defined here"));
            }
            Some(callee) => params = &callee.params,
        }
        for (at, arg) in args.iter().enumerate() {
            self.require(arg, params.get(at).copied().flatten());
        }
        callee?.result
    }
}
