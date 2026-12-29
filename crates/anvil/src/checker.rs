//! Name resolution, type checking, mutability and return paths, mirroring
//! compiler/checker.py. Checking continues after an error. Which errors are
//! reported, and which are left out as consequences, must match exactly.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::Rc;

use crate::ast::{Block, Expr, ExprKind, Extern, Function, Init, Name, Param, Program, Stmt, StmtKind, Struct, TypeNode};
use crate::effects::Effect;
use crate::layout::{measure, measure_struct, Measure, Sizes, Type, LIMIT};
use crate::parser::MAX_DEPTH;
use crate::source::{Diagnostic, Span};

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

/// Check a parsed program. On failure, returns every error by position.
pub fn check(program: &Program) -> Result<Facts, Vec<Diagnostic>> {
    let mut report = Report::default();
    let mut items: Vec<_> = program.structs.iter().enumerate().map(|(at, item)| (&item.name, Item::Struct(at))).collect();
    items.extend(program.functions.iter().enumerate().map(|(at, item)| (&item.name, Item::Function(at))));
    // C functions are numbered after the others.
    let count = program.functions.len();
    items.extend(program.externs.iter().enumerate().map(|(at, item)| (&item.name, Item::Function(count + at))));
    items.sort_by_key(|(name, _)| name.span.start);
    let mut first: HashMap<&str, Span> = HashMap::new();
    for (Name { text, span }, item) in items {
        let kind = if matches!(item, Item::Struct(_)) { "structure" } else { "function" };
        let is_type = text == "unit" || Type::scalar(text).is_some();
        if Type::conversion(text).is_some() || kind == "structure" && is_type {
            report.fail("E0203", *span, format!("{text} is a built-in type"));
        } else if let Some(earlier) = first.get(text.as_str()) {
            report.names.insert(text, None);
            report.add(
                Diagnostic::new("E0203", *span, format!("duplicate {kind} {text}")).note(*earlier, "first defined here"),
            );
        } else {
            first.insert(text, *span);
            report.names.insert(text, Some(item));
        }
    }
    match program.functions.iter().find(|function| function.name.text == "main") {
        None => {
            let end = program.span.end;
            report.fail("E0204", Span::new(end, end), "expected a function named main");
        }
        Some(main) if !main.params.is_empty() || main.result.is_some() => {
            report.fail("E0204", main.name.span, "main takes no parameters and returns nothing");
        }
        Some(_) => {}
    }
    let structs = report.structures(&program.structs);
    // Signatures first, so calls may refer to functions defined later.
    let written = program.functions.iter().map(|f| (&f.name, &f.params, &f.result));
    let functions: Vec<Signature> = written
        .chain(program.externs.iter().map(|e| (&e.name, &e.params, &e.result)))
        .map(|(name, params, result)| Signature {
            name,
            params: params.iter().map(|p| (report.parameter(&p.ty), p.mutable)).collect(),
            result: result.as_ref().map_or(Some(Type::Unit), |ty| report.annotation(ty)),
        })
        .collect();
    for (function, signature) in program.externs.iter().zip(&functions[count..]) {
        report.foreign(function, signature);
    }
    for (function, signature) in program.functions.iter().zip(&functions) {
        for (param, (ty, _)) in function.params.iter().zip(&signature.params) {
            report.lendable(param, ty);
        }
        report.effects(&function.deny, "denied");
    }
    let mut checker = Checker {
        signature: None,
        functions: &functions,
        structs: &structs,
        scopes: Vec::new(),
        facts: Facts::default(),
        report,
        not_declared: HashSet::new(),
        no_binding: HashSet::new(),
        value_returned: false,
    };
    for (function, signature) in program.functions.iter().zip(&functions) {
        checker.function(function, signature);
    }
    let Checker { facts, report: Report { mut errors, .. }, .. } = checker;
    if errors.is_empty() {
        return Ok(facts);
    }
    // Stable, so errors at one place stay in the order they were found.
    errors.sort_by_key(|error| error.span.start);
    Err(errors)
}

/// A structure or function, by its position in the program.
#[derive(Clone, Copy)]
enum Item {
    Struct(usize),
    Function(usize),
}

#[derive(Default)]
struct Report<'a> {
    errors: Vec<Diagnostic>,
    /// None for a duplicate name, because a use may mean either one.
    names: HashMap<&'a str, Option<Item>>,
    sizes: Sizes,
}

struct Structure<'a> {
    name: &'a Name,
    /// Each name once, in order.
    fields: Vec<(&'a str, Known)>,
    /// Where each name is in fields.
    index: HashMap<&'a str, usize>,
    /// The type of each declaration, also of those with a name used before.
    written: Vec<Known>,
}

impl Structure<'_> {
    fn forget(&mut self, node: &Struct, at: usize) {
        self.written[at] = None;
        self.fields[self.index[node.fields[at].name.as_str()]].1 = None;
    }
}

impl<'a> Report<'a> {
    // Taking the box keeps large values out of the frames of recursive callers.
    #[allow(clippy::boxed_local)]
    fn add(&mut self, error: Box<Diagnostic>) {
        self.errors.push(*error);
    }

    fn fail(&mut self, code: &'static str, span: Span, message: impl Into<String>) {
        self.add(Diagnostic::new(code, span, message));
    }

    fn effects(&mut self, effects: &[Name], verb: &str) {
        for (at, Name { text, span }) in effects.iter().enumerate() {
            if Effect::parse(text).is_none() {
                self.fail("E0206", *span, format!("unknown effect {text}, expected io, arithmetic, recursion or copy"));
            } else if effects[..at].iter().any(|earlier| earlier.text == *text) {
                self.fail("E0206", *span, format!("{text} is {verb} twice"));
            }
        }
    }

    fn lendable(&mut self, param: &Param, ty: &Known) {
        if let (true, Some(ty)) = (param.mutable, ty.as_ref().filter(|ty| !ty.is_composite())) {
            let message = format!("mut lends an array or a structure, found {ty}. Return the new value instead");
            self.fail("E0307", param.name_span(), message);
        }
    }

    /// Check the declaration of a C function. The C compiler compares it with the header.
    fn foreign(&mut self, function: &Extern, signature: &Signature) {
        self.effects(&function.assume, "assumed");
        let other = |ty: &Known| ty.clone().filter(|ty| *ty != Type::Bool && ty.convertible().is_none());
        let is_list = |ty: &Type| ty.element().is_some_and(|element| element.convertible().is_some());
        let mut names: HashMap<&str, Span> = HashMap::new();
        for (param, (ty, _)) in function.params.iter().zip(&signature.params) {
            if let Some(ty) = other(ty).filter(|ty| !is_list(ty)) {
                let message = format!("only numbers, bool and arrays of numbers can be passed to C so far, found {ty}");
                self.fail("E0309", param.ty.span(), message);
            }
            self.lendable(param, ty);
            if let Some(earlier) = names.get(param.name.as_str()) {
                let message = format!("duplicate binding {}", param.name);
                self.add(Diagnostic::new("E0201", param.name_span(), message).note(*earlier, "first bound here"));
            }
            names.entry(&param.name).or_insert(param.name_span());
        }
        if let (Some(node), Some(ty)) = (&function.result, other(&signature.result)) {
            self.fail("E0309", node.span(), format!("only numbers and bool can come from C so far, found {ty}"));
        }
    }

    /// Resolve the types of all fields and measure each structure after those inside it.
    fn structures(&mut self, nodes: &'a [Struct]) -> Vec<Structure<'a>> {
        let mut structs = Vec::new();
        for node in nodes {
            let mut found =
                Structure { name: &node.name, fields: Vec::new(), index: HashMap::new(), written: Vec::new() };
            let mut spans = Vec::new();
            for field in &node.fields {
                let ty = self.named(&field.ty);
                found.written.push(ty.clone());
                let Some(&earlier) = found.index.get(field.name.as_str()) else {
                    found.index.insert(&field.name, found.fields.len());
                    found.fields.push((&field.name, ty));
                    spans.push(field.name_span());
                    continue;
                };
                self.add(
                    Diagnostic::new("E0201", field.name_span(), format!("duplicate field {}", field.name))
                        .note(spans[earlier], "first declared here"),
                );
                let known = &mut found.fields[earlier].1;
                if *known != ty {
                    *known = None;
                }
            }
            structs.push(found);
        }
        // Without recursion, because a chain of structures can be long.
        let mut open = HashSet::new();
        for root in 0..nodes.len() {
            let name = nodes[root].name.text.as_str();
            let registered = matches!(self.names.get(name), Some(Some(Item::Struct(at))) if *at == root);
            if !registered || self.sizes.contains_key(name) {
                continue;
            }
            open.insert(root);
            let mut stack = vec![(root, 0)];
            while let Some((at, next)) = stack.last_mut() {
                let (at, field) = (*at, *next);
                *next += 1;
                if field == nodes[at].fields.len() {
                    let measure = self.measured(&nodes[at], &mut structs[at]);
                    self.sizes.insert(nodes[at].name.text.as_str().into(), measure);
                    open.remove(&at);
                    stack.pop();
                    continue;
                }
                let Some(Type::Struct(inner)) = structs[at].written[field].as_ref().map(Type::innermost) else { continue };
                let Some(Some(Item::Struct(inside))) = self.names.get(&**inner).copied() else {
                    unreachable!("a resolved name is a structure")
                };
                if open.contains(&inside) {
                    let message = format!("{inner} contains itself");
                    self.fail("E0208", nodes[at].fields[field].ty.span(), message);
                    structs[at].forget(&nodes[at], field);
                } else if !self.sizes.contains_key(inner) {
                    open.insert(inside);
                    stack.push((inside, 0));
                }
            }
        }
        structs
    }

    /// What a structure needs. Fields that were reported do not count.
    fn measured(&mut self, node: &Struct, found: &mut Structure) -> Measure {
        for (at, field) in node.fields.iter().enumerate() {
            if found.written[at].is_some() && self.fits(found.written[at].clone(), field.ty.span()).is_none() {
                found.forget(node, at);
            }
        }
        let measure = measure_struct(found.written.iter().flatten(), &self.sizes);
        if self.within_limits(&node.name.text, measure, node.name.span) {
            measure
        } else {
            Measure { size: 0, align: 1, depth: 0 }
        }
    }

    fn within_limits(&mut self, ty: impl fmt::Display, Measure { size, depth, .. }: Measure, span: Span) -> bool {
        if size > LIMIT {
            self.fail("E0306", span, format!("{ty} needs more than {LIMIT} bytes"));
        } else if depth > MAX_DEPTH {
            self.fail("E0101", span, format!("nesting exceeds {MAX_DEPTH} levels"));
        }
        size <= LIMIT && depth <= MAX_DEPTH
    }

    /// A type, or None after reporting that its values are too large.
    fn fits(&mut self, ty: Known, span: Span) -> Known {
        let ty = ty?;
        let measure = measure(&ty, &self.sizes);
        self.within_limits(&ty, measure, span).then_some(ty)
    }

    /// The type an annotation names, reporting it if there is none.
    fn named(&mut self, node: &TypeNode) -> Known {
        match node {
            TypeNode::Array { length: Some(length), element, .. } => Some(Type::array_of(*length, self.named(element)?)),
            TypeNode::Array { length: None, element, span } => {
                self.named(element);
                self.fail("E0311", *span, "only a parameter can be an array without a length so far");
                None
            }
            TypeNode::Named(Name { text, span }) => match self.names.get(text.as_str()) {
                _ if Type::scalar(text).is_some() => Type::scalar(text),
                Some(Some(Item::Struct(_))) => Some(Type::Struct(text.as_str().into())),
                Some(None) => None,
                _ => {
                    self.fail("E0205", *span, format!("unknown type {text}, expected i64, f64, u8, bool, str or a structure"));
                    None
                }
            },
        }
    }

    fn annotation(&mut self, node: &TypeNode) -> Known {
        let ty = self.named(node);
        self.fits(ty, node.span())
    }

    /// The type of a parameter, which can be an array of any length.
    fn parameter(&mut self, node: &TypeNode) -> Known {
        let TypeNode::Array { length: None, element, span } = node else { return self.annotation(node) };
        let element = self.named(element)?;
        let measure = measure(&Type::array_of(1, element.clone()), &self.sizes);
        let ty = Type::Any(Rc::new(element));
        self.within_limits(&ty, measure, *span).then_some(ty)
    }
}

struct Signature<'a> {
    name: &'a Name,
    /// Each with whether the caller lends a variable.
    params: Vec<(Known, bool)>,
    result: Known,
}

#[derive(Clone)]
struct Binding {
    ty: Known,
    mutable: bool,
    span: Span,
    param: bool,
}

struct Checker<'a, 'f> {
    functions: &'f [Signature<'a>],
    structs: &'f [Structure<'a>],
    /// The function being checked.
    signature: Option<&'f Signature<'a>>,
    scopes: Vec<HashMap<&'a str, Binding>>,
    facts: Facts,
    report: Report<'a>,
    /// Unknown functions and structures, reported once in the program.
    not_declared: HashSet<&'a str>,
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
        for (param, (ty, mutable)) in function.params.iter().zip(&signature.params) {
            let binding = Binding { ty: ty.clone(), mutable: *mutable, span: param.name_span(), param: true };
            self.declare(&param.name, binding);
        }
        let returned = self.block(&function.body);
        if let (false, Some(result)) = (returned, signature.result.as_ref().filter(|ty| **ty != Type::Unit)) {
            let Name { text, span } = &function.name;
            self.report.fail("E0303", *span, format!("{text} can finish without returning {result}"));
        }
    }

    fn lookup(&mut self, name: &str) -> Option<&mut Binding> {
        self.scopes.iter_mut().rev().find_map(|scope| scope.get_mut(name))
    }

    fn declare(&mut self, name: &'a str, mut binding: Binding) {
        if let Some(earlier) = self.lookup(name).cloned() {
            self.report.add(
                Diagnostic::new("E0201", binding.span, format!("duplicate binding {name}"))
                    .note(earlier.span, "first bound here"),
            );
            // Later uses may mean either one, so complain about neither.
            binding = Binding {
                ty: if binding.ty == earlier.ty { binding.ty } else { None },
                mutable: binding.mutable || earlier.mutable,
                span: earlier.span,
                param: earlier.param,
            };
        }
        self.scopes.last_mut().expect("a function has a scope").insert(name, binding);
    }

    fn resolve(&mut self, name: &'a str, span: Span) -> Option<Binding> {
        let binding = self.lookup(name).cloned();
        if let Some(binding) = &binding {
            self.facts.uses.insert(span, binding.span);
        } else if self.no_binding.insert(name) {
            self.report.fail("E0200", span, format!("unknown binding {name}"));
        }
        binding
    }

    /// Check an expression against the type its place needs, if that is known.
    fn require(&mut self, node: &'a Expr, expected: &Known) -> Known {
        self.require_unless(node, expected, &None)
    }

    /// A value of type `also` is wrong too, but was reported with its neighbour.
    fn require_unless(&mut self, node: &'a Expr, expected: &Known, also: &Known) -> Known {
        let found = self.expression(node);
        if let (Some(ty), Some(wanted)) = (&found, expected) {
            let fits = wanted.any_length().is_some_and(|element| ty.element() == Some(element));
            if ty != wanted && found != *also && !fits {
                self.mismatch(node.span, wanted, ty);
            }
        }
        found
    }

    fn mismatch(&mut self, span: Span, expected: &Type, found: &Type) {
        let mut message = format!("expected {expected}, found {found}");
        if expected.converts(found) {
            message += &format!(", convert it with {expected}(...)");
        }
        self.report.fail("E0300", span, message);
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

    /// Check an expression whose value gets a place of its own.
    fn kept(&mut self, node: &'a Expr) -> Known {
        let ty = self.value(node)?;
        if ty.any_length().is_some() {
            let message = "an array of any length can only be used during the call, not kept";
            self.report.fail("E0311", node.span, message);
            return None;
        }
        Some(ty)
    }

    /// Check an index into a value of some type and return the type of the element.
    fn indexed(&mut self, ty: &Known, span: Span, index: &'a Expr) -> Known {
        let element = ty.as_ref().and_then(Type::element);
        if let (Some(ty), None) = (&ty, element) {
            self.report.fail("E0300", span, format!("expected an array, found {ty}"));
        }
        self.require(index, &Some(Type::I64));
        let element = element?;
        if let ExprKind::Int(value) = index.kind {
            match ty.as_ref().and_then(Type::array) {
                Some(array) if !(0..i64::from(array.length)).contains(&value) => {
                    let message = format!("index {value} is outside an array of {}", array.length);
                    self.report.fail("E0305", index.span, message);
                }
                None if value < 0 => {
                    self.report.fail("E0305", index.span, format!("index {value} is outside every array"));
                }
                _ => {}
            }
        }
        Some(element.clone())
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
                        self.require(value, &ty);
                        ty
                    }
                    None => self.kept(value),
                };
                self.declare(&name.text, Binding { ty, mutable: *mutable, span: name.span, param: false });
            }
            StmtKind::Assign { name, value } => {
                let ty = self.resolve(&name.text, name.span).and_then(|binding| binding.ty);
                if ty.as_ref().and_then(Type::any_length).is_some() {
                    let message = format!("{} can have any length, so only its elements can be assigned", name.text);
                    self.report.fail("E0311", name.span, message);
                    self.expression(value);
                } else {
                    self.assign(&name.text, name.span, "assign to");
                    self.require(value, &ty);
                }
            }
            StmtKind::AssignPlace { place, value } => {
                let ty = self.place(place, "assign to");
                self.require(value, &ty);
            }
            StmtKind::Print(value) => {
                if let Some(ty) = self.value(value).filter(Type::is_composite) {
                    self.report.fail("E0300", value.span, format!("print takes a number, bool or str, found {ty}"));
                }
            }
            StmtKind::Call(call) => {
                self.expression(call);
            }
            StmtKind::If { condition, then, otherwise } => {
                self.require(condition, &Some(Type::Bool));
                let then = self.block(then);
                return otherwise.as_ref().is_some_and(|otherwise| self.block(otherwise)) && then;
            }
            StmtKind::While { condition, body } => {
                self.require(condition, &Some(Type::Bool));
                self.block(body);
            }
            StmtKind::Return(value) => {
                self.returned(node.span, value.as_ref());
                return true;
            }
        }
        false
    }

    /// Check that a binding can be changed.
    fn assign(&mut self, name: &str, span: Span, what: &str) {
        let Some(binding) = self.lookup(name) else { return };
        // One missing mut is one error.
        if !std::mem::replace(&mut binding.mutable, true) {
            let declared = binding.span;
            let hint = if !binding.param {
                "declare it with let mut to allow assignment"
            } else if binding.ty.as_ref().is_some_and(Type::is_composite) {
                "write mut before it to change the variable of the caller"
            } else {
                "a parameter cannot change, copy it to a let mut binding"
            };
            self.report.add(
                Diagnostic::new("E0302", span, format!("cannot {what} immutable binding {name}")).note(declared, hint),
            );
        }
    }

    /// The type of the part that is assigned or lent, after checking that it can be.
    fn place(&mut self, node: &'a Expr, what: &str) -> Known {
        let ty = self.expression(node);
        if let ExprKind::Field { base, name } = &node.kind {
            if ty.is_some() && self.facts.types[&base.span].element().is_some() {
                self.report.fail("E0302", name.span, "the length of an array cannot change");
                return None;
            }
        }
        let root = node.root().expect("the parser starts a place with a name");
        let ExprKind::Name(name) = &root.kind else { unreachable!("a root is a name") };
        self.assign(name, root.span, what);
        ty
    }

    fn returned(&mut self, span: Span, value: Option<&'a Expr>) {
        let signature = self.signature.expect("statements are inside a function");
        match (value, &signature.result) {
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
        self.facts.types.insert(node.span, ty.clone());
        Some(ty)
    }

    fn infer(&mut self, node: &'a Expr) -> Known {
        Some(match &node.kind {
            ExprKind::Int(_) => Type::I64,
            ExprKind::Float(_) => Type::F64,
            ExprKind::Bool(_) => Type::Bool,
            ExprKind::Str(_) => Type::Str,
            ExprKind::Name(name) => self.resolve(name, node.span)?.ty?,
            ExprKind::Unary { op, operand } => {
                if *op == "!" {
                    self.require(operand, &Some(Type::Bool));
                    return Some(Type::Bool);
                }
                let found = self.require_unless(operand, &Some(Type::I64), &Some(Type::F64));
                if found == Some(Type::F64) { Type::F64 } else { Type::I64 }
            }
            ExprKind::Binary { op: op @ ("==" | "!="), left, right } => {
                let mut ty = self.expression(left);
                if let Some(found) = ty.as_ref().filter(|ty| **ty != Type::Bool && ty.convertible().is_none()) {
                    let message = format!("{op} compares numbers or bool, found {found}");
                    self.report.fail("E0300", left.span, message);
                    ty = None;
                }
                self.require(right, &ty);
                Type::Bool
            }
            ExprKind::Binary { op, left, right } => {
                let found = self.expression(left);
                let operand = match *op {
                    "&&" | "||" => Type::Bool,
                    "<" | "<=" | ">" | ">=" if found == Some(Type::U8) => Type::U8,
                    "%" => Type::I64,
                    _ if found == Some(Type::F64) => Type::F64,
                    _ => Type::I64,
                };
                if let Some(ty) = found.as_ref().filter(|ty| **ty != operand) {
                    self.mismatch(left.span, &operand, ty);
                }
                let ty = if matches!(*op, "+" | "-" | "*" | "/" | "%") { operand.clone() } else { Type::Bool };
                self.require_unless(right, &Some(operand), &found);
                ty
            }
            ExprKind::Call { name, args } => self.call(name, args)?,
            ExprKind::Lend(place) => self.place(place, "lend")?,
            ExprKind::Make { name, fields } => self.make(name, fields)?,
            ExprKind::Array(items) => {
                // The first element whose type is known decides for the others.
                let mut ty = None;
                for item in items {
                    if ty.is_none() {
                        ty = self.kept(item);
                    } else {
                        self.require(item, &ty);
                    }
                }
                let length = u32::try_from(items.len()).expect("the source is not that long");
                self.report.fits(Some(Type::array_of(length, ty?)), node.span)?
            }
            ExprKind::Fill { length, value } => {
                let element = self.kept(value)?;
                self.report.fits(Some(Type::array_of(*length, element)), node.span)?
            }
            ExprKind::Index { base, index } => {
                let ty = self.expression(base);
                self.indexed(&ty, base.span, index)?
            }
            ExprKind::Field { base, name } => {
                let ty = self.expression(base)?;
                if let Type::Struct(owner) = &ty {
                    let Some(Some(Item::Struct(at))) = self.report.names.get(&**owner) else {
                        unreachable!("a known type is declared once")
                    };
                    return self.field(*at, name);
                }
                if ty.element().is_none() {
                    self.report.fail("E0300", base.span, format!("expected an array or a structure, found {ty}"));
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

    /// The structure or function behind a call, or None if it is not known.
    fn declared(&mut self, name: &'a Name, kind: &str) -> Option<Item> {
        match self.report.names.get(name.text.as_str()) {
            Some(item) => *item,
            None => {
                if self.not_declared.insert(&name.text) {
                    self.report.fail("E0202", name.span, format!("unknown {kind} {}", name.text));
                }
                None
            }
        }
    }

    /// Check u8(n), f64(n), i64(b) or i64(x).
    fn convert(&mut self, name: &'a Name, args: &'a [Expr], to: Type) -> Known {
        if let Some(arg) = args.first() {
            self.require_unless(arg, &to.convertible(), &(to == Type::I64).then_some(Type::F64));
            match arg.kind {
                ExprKind::Lend(_) => {
                    let message = format!("{} does not change this argument, remove mut", name.text);
                    self.report.fail("E0307", arg.span, message);
                }
                ExprKind::Int(value) if to == Type::U8 && !(0..=255).contains(&value) => {
                    let message = format!("{value} does not fit in u8, which goes from 0 to 255");
                    self.report.fail("E0310", arg.span, message);
                }
                _ => {}
            }
        }
        if args.len() != 1 {
            self.report.fail("E0301", name.span, format!("{} takes one value, found {}", name.text, args.len()));
            for arg in args.iter().skip(1) {
                self.expression(arg);
            }
        }
        Some(to)
    }

    fn call(&mut self, name: &'a Name, args: &'a [Expr]) -> Known {
        if let Some(to) = Type::conversion(&name.text) {
            return self.convert(name, args, to);
        }
        let (functions, structs) = (self.functions, self.structs);
        let mut params: &[(Known, bool)] = &[];
        let result = match self.declared(name, "function") {
            None => None,
            Some(Item::Struct(at)) => {
                let found = &structs[at];
                let more = if found.written.len() > 1 { ", ..." } else { "" };
                let message = format!("{0} is a structure, write {0}({1}: ...{more})", name.text, found.fields[0].0);
                self.report.add(Diagnostic::new("E0301", name.span, message).note(found.name.span, "defined here"));
                Some(Type::Struct(name.text.as_str().into()))
            }
            Some(Item::Function(at)) => {
                let callee = &functions[at];
                if callee.params.len() == args.len() {
                    params = &callee.params;
                } else {
                    let message = format!("{} takes {} arguments, found {}", name.text, callee.params.len(), args.len());
                    self.report.add(Diagnostic::new("E0301", name.span, message).note(callee.name.span, "defined here"));
                }
                callee.result.clone()
            }
        };
        for (at, arg) in args.iter().enumerate() {
            self.require(arg, params.get(at).map_or(&None, |(ty, _)| ty));
        }
        for (arg, (_, wanted)) in args.iter().zip(params) {
            let lent = matches!(arg.kind, ExprKind::Lend(_));
            if lent && !wanted {
                let message = format!("{} does not change this argument, remove mut", name.text);
                self.report.fail("E0307", arg.span, message);
            } else if *wanted && !lent {
                let hint = if arg.root().is_some() { "write mut before it" } else { "so it needs a variable" };
                self.report.fail("E0307", arg.span, format!("{} changes this argument, {hint}", name.text));
            }
        }
        if !params.is_empty() {
            self.alone(args);
        }
        result
    }

    /// Check that nothing else in a call refers to a variable that an argument lends.
    ///
    /// Then a function never has two names for something it can change.
    fn alone(&mut self, args: &'a [Expr]) {
        let mut lent = Vec::new();
        for (at, arg) in args.iter().enumerate() {
            collect_lent(arg, at, &mut lent);
        }
        if lent.is_empty() {
            return;
        }
        // The uses of each variable, by the span that declares it.
        let mut used: HashMap<Span, Vec<(usize, Span)>> = HashMap::new();
        for (at, arg) in args.iter().enumerate() {
            let Some(name) = arg.root() else { continue };
            let Some(declared) = self.facts.uses.get(&name.span) else { continue };
            let whole = self.facts.types.get(&arg.span).is_some_and(Type::is_composite);
            if whole || matches!(arg.kind, ExprKind::Lend(_)) {
                used.entry(*declared).or_default().push((at, name.span));
            }
        }
        for (at, node) in lent {
            let root = node.root().expect("the parser starts a place with a name");
            let uses = self.facts.uses.get(&root.span).and_then(|declared| used.get(declared));
            let Some((_, other)) = uses.and_then(|uses| uses.iter().find(|(n, _)| *n != at)) else { continue };
            let ExprKind::Name(name) = &root.kind else { unreachable!("a root is a name") };
            // One error for a call, because each use conflicts with the others.
            let message = format!("{name} is lent here and used by another argument");
            self.report.add(Diagnostic::new("E0308", node.span, message).note(*other, "also used here"));
            return;
        }
    }

    /// The type of a field that an expression names.
    fn field(&mut self, at: usize, name: &Name) -> Known {
        let found = &self.structs[at];
        if let Some(&number) = found.index.get(name.text.as_str()) {
            return found.fields[number].1.clone();
        }
        let message = format!("{} has no field {}", found.name.text, name.text);
        self.report.add(Diagnostic::new("E0207", name.span, message).note(found.name.span, "defined here"));
        None
    }

    fn make(&mut self, name: &'a Name, fields: &'a [Init]) -> Known {
        let at = match self.declared(name, "structure") {
            Some(Item::Struct(at)) => at,
            other => {
                let mut result = None;
                if let Some(Item::Function(at)) = other {
                    let callee = &self.functions[at];
                    let message = format!("{} is a function, its arguments have no names", name.text);
                    self.report.add(Diagnostic::new("E0301", name.span, message).note(callee.name.span, "defined here"));
                    result = callee.result.clone();
                }
                for init in fields {
                    self.expression(&init.value);
                }
                return result;
            }
        };
        let found = &self.structs[at];
        let mut given: HashMap<&str, Span> = HashMap::new();
        let mut wrong = false;
        for Init { name, value, .. } in fields {
            let earlier = given.get(name.text.as_str()).copied();
            wrong |= earlier.is_some() || !found.index.contains_key(name.text.as_str());
            if let Some(earlier) = earlier {
                let message = format!("{} is given twice", name.text);
                self.report.add(Diagnostic::new("E0301", name.span, message).note(earlier, "first given here"));
            }
            given.entry(&name.text).or_insert(name.span);
            let ty = self.field(at, name);
            self.require(value, &ty);
        }
        let missing: Vec<_> = found.fields.iter().map(|field| field.0).filter(|name| !given.contains_key(name)).collect();
        // A wrong name is probably the missing one.
        if !missing.is_empty() && !wrong {
            let message = format!("{} also needs {}", name.text, missing.join(", "));
            self.report.add(Diagnostic::new("E0301", name.span, message).note(found.name.span, "defined here"));
        }
        Some(Type::Struct(name.text.as_str().into()))
    }
}

/// All that an expression lends, from left to right, with the number of the argument it is in.
fn collect_lent<'a>(node: &'a Expr, at: usize, found: &mut Vec<(usize, &'a Expr)>) {
    if matches!(node.kind, ExprKind::Lend(_)) {
        found.push((at, node));
    }
    for part in node.children() {
        collect_lent(part, at, found);
    }
}
