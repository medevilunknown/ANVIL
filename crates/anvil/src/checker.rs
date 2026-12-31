//! Name resolution, type checking, mutability and return paths, mirroring
//! compiler/checker.py. Checking continues after an error. Which errors are
//! reported, and which are left out as consequences, must match exactly.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::Rc;

use crate::ast::{Arm, Block, Enum, Expr, ExprKind, Extern, Function, Init, Name, Param, Program, Stmt, StmtKind, Struct, TypeNode};
use crate::effects::Effect;
use crate::layout::{measure, measure_struct, shared, Measure, Sizes, Type, LIMIT, MOST_CASES, MOST_OWNED, SQUARE_ROOT};
use crate::modules::{nearest, plain, EXPECT, FILE, IS_OPEN, OPENING, PROBLEM, READ, STANDARD, STOP, WRITE};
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
    /// The number of the case that an expression such as State.start or the name in a match is.
    pub cases: HashMap<Span, usize>,
}

/// A type, or None if it is unknown because something was already reported.
/// Nothing more is said about such a value.
type Known = Option<Type>;

/// Check a parsed program. On failure, returns every error by position.
pub fn check(program: &Program) -> Result<Facts, Vec<Diagnostic>> {
    let mut report = Report { errors: program.problems.clone(), ..Report::default() };
    let mut items: Vec<_> = program.structs.iter().enumerate().map(|(at, item)| (&item.name, Item::Struct(at))).collect();
    items.extend(program.functions.iter().enumerate().map(|(at, item)| (&item.name, Item::Function(at))));
    items.extend(program.enums.iter().enumerate().map(|(at, item)| (&item.name, Item::Enum(at))));
    // C functions are numbered after the others.
    let count = program.functions.len();
    items.extend(program.externs.iter().enumerate().map(|(at, item)| (&item.name, Item::Function(count + at))));
    items.sort_by_key(|(name, _)| name.span.start);
    let mut first: HashMap<&str, Span> = HashMap::new();
    for (Name { text, span }, item) in items {
        let kind = match item {
            Item::Struct(_) => "structure",
            Item::Enum(_) => "enumeration",
            Item::Function(_) => "function",
        };
        let is_type = text == "unit" || Type::scalar(text).is_some();
        if Type::conversion(text).is_some() || kind != "function" && is_type {
            report.fail("E0203", *span, format!("{text} is a built-in type"));
        } else if text == SQUARE_ROOT {
            report.fail("E0203", *span, format!("{text} is a built-in function"));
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
    report.names.extend(program.unknown.iter().map(|name| (name.as_str(), None)));
    match program.functions.iter().find(|function| function.name.text == "main") {
        None if program.library => {}
        None => {
            let end = program.span.end;
            report.fail("E0204", Span::new(end, end), "expected a function named main");
        }
        Some(_) => {}
    }
    report.composite = program.enums.iter().map(Enum::is_composite).collect();
    let mut enums: Vec<_> = program.enums.iter().map(|node| report.enumeration(node)).collect();
    let structs = report.structures(&program.structs, &mut enums);
    // Signatures first, so calls may refer to functions defined later.
    let written = program.functions.iter().map(|f| (&f.name, f.test, &f.params, &f.result));
    let functions: Vec<Signature> = written
        .chain(program.externs.iter().map(|e| (&e.name, false, &e.params, &e.result)))
        .map(|(name, test, params, result)| Signature {
            name,
            test,
            params: params.iter().map(|p| (report.annotation(&p.ty), Mode::of(p))).collect(),
            result: result.as_ref().map_or(Some(Type::Unit), |ty| report.annotation(ty)),
        })
        .collect();
    for (function, signature) in program.externs.iter().zip(&functions[count..]) {
        report.foreign(function, signature);
    }
    let functions: Vec<_> = functions.into_iter().enumerate().map(|(at, f)| if at < count { f } else { f.not_taking() }).collect();
    for (function, signature) in program.functions.iter().zip(&functions) {
        for (param, (ty, _)) in function.params.iter().zip(&signature.params) {
            report.lendable(param, ty);
        }
        report.effects(&function.deny, "denied");
        if let Some(wrong) = wrong_test(function, signature, &report) {
            report.fail("E0209", function.name.span, wrong);
        }
    }
    if let Some((main, signature)) = program.functions.iter().zip(&functions).find(|(f, _)| f.name.text == "main" && !f.test) {
        // An unknown type was already reported.
        let arguments = Type::Any(Type::Str.into());
        let fits = signature.params.iter().zip(&main.params).all(|((ty, _), param)| {
            ty.as_ref().map_or(true, |ty| *ty == arguments) && Mode::of(param) == Mode::Look
        });
        if main.params.len() > 1 || main.result.is_some() || !fits {
            report.fail("E0204", main.name.span, "main takes nothing or one [str], and returns nothing");
        }
    }
    let mut checker = Checker {
        signature: None,
        functions: &functions,
        structs: &structs,
        enums: &enums,
        scopes: Vec::new(),
        facts: Facts::default(),
        report,
        not_declared: HashSet::new(),
        no_binding: HashSet::new(),
        value_returned: false,
        gone: Gone::new(),
        looked: HashMap::new(),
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

/// Why a function cannot be a test.
fn wrong_test(function: &Function, signature: &Signature, report: &Report) -> Option<&'static str> {
    let mut params = signature.params.iter();
    match function {
        Function { test: false, .. } => None,
        Function { name, .. } if name.text == "main" => Some("main cannot be a test"),
        Function { public: true, .. } => Some("a test is private to its file, remove pub"),
        _ if params.clone().any(|(_, mode)| *mode != Mode::Look) => Some("a test takes its parameters without mut or move"),
        _ if params.any(|(ty, _)| ty.as_ref().is_some_and(|ty| report.with_file(ty))) => {
            Some("no value can be chosen for a File")
        }
        _ if signature.params.iter().any(|(ty, _)| ty.as_ref().is_some_and(|ty| report.has_enum(ty))) => {
            Some("no value can be chosen for an enumeration yet")
        }
        Function { result: Some(_), .. } => Some("a test returns nothing, use expect to check something"),
        _ => None,
    }
}

/// A structure or function, by its position in the program.
#[derive(Clone, Copy)]
enum Item {
    Struct(usize),
    Enum(usize),
    Function(usize),
}

#[derive(Default)]
struct Report<'a> {
    errors: Vec<Diagnostic>,
    /// None for a duplicate name, because a use may mean either one.
    names: HashMap<&'a str, Option<Item>>,
    /// Whether each enumeration has a case with fields. Its type is that of a structure then.
    composite: Vec<bool>,
    sizes: Sizes,
    /// How many arrays and files each structure owns, for those that own any.
    owned: HashMap<Rc<str>, usize>,
    /// Those that own only files.
    only_files: HashSet<Rc<str>>,
    /// Every structure with a file in it.
    with_file: HashSet<Rc<str>>,
    /// Every structure with an enumeration in it.
    with_enum: HashSet<Rc<str>>,
}

struct Enumeration<'a> {
    name: &'a Name,
    /// Each case once, in order, with its number.
    cases: Vec<(&'a str, usize)>,
    /// The fields of every case, by its number.
    parts: Vec<Structure<'a>>,
}

impl Enumeration<'_> {
    fn number(&self, name: &str) -> Option<usize> {
        self.cases.iter().find(|(case, _)| *case == name).map(|(_, number)| *number)
    }
}

/// A structure, or a case of an enumeration.
struct Structure<'a> {
    name: &'a str,
    /// Where it is defined.
    span: Span,
    nodes: &'a [Param],
    /// Each name once, in order.
    fields: Vec<(&'a str, Known)>,
    /// Where each name is in fields.
    index: HashMap<&'a str, usize>,
    /// The type of each declaration, also of those with a name used before.
    written: Vec<Known>,
}

impl Structure<'_> {
    fn forget(&mut self, at: usize) {
        self.written[at] = None;
        self.fields[self.index[self.nodes[at].name.as_str()]].1 = None;
    }

    /// How a value is written, given the name to use.
    fn example(&self, name: &str) -> String {
        let more = if self.nodes.len() > 1 { ", ..." } else { "" };
        self.nodes.first().map_or(name.into(), |field| format!("{name}({}: ...{more})", field.name))
    }
}

/// What is measured as one: a structure, or an enumeration with a part for each case.
struct Whole<'a> {
    name: &'a Name,
    is_enum: bool,
    parts: Vec<Structure<'a>>,
}

impl Whole<'_> {
    /// All fields, each as the number of its part and its number there.
    fn fields(&self) -> Vec<(usize, usize)> {
        let parts = self.parts.iter().enumerate();
        parts.flat_map(|(part, found)| (0..found.nodes.len()).map(move |at| (part, at))).collect()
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
                self.fail("E0206", *span, format!("unknown effect {text}, expected io, arithmetic, recursion, copy, alloc or free"));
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
        if let (true, Some(ty)) = (param.taken, ty.as_ref().filter(|ty| !self.owns(ty))) {
            let message =
                format!("move takes an array of any length or a structure that owns one, found {ty}. Remove move");
            self.fail("E0307", param.name_span(), message);
        }
    }

    /// Whether a value of the type owns an array of any length or a file: it is one, or a structure with one inside.
    fn owns(&self, ty: &Type) -> bool {
        match ty {
            Type::Any(_) | Type::File => true,
            Type::Struct(name) => self.owned.contains_key(name),
            _ => false,
        }
    }

    fn with_file(&self, ty: &Type) -> bool {
        matches!(ty, Type::File) || matches!(ty, Type::Struct(name) if self.with_file.contains(name))
    }

    fn has_enum(&self, ty: &Type) -> bool {
        match ty.any_length().unwrap_or(ty).innermost() {
            Type::Enum(_) => true,
            Type::Struct(name) => self.with_enum.contains(name),
            _ => false,
        }
    }

    fn enumeration(&mut self, node: &'a Enum) -> Enumeration<'a> {
        let (mut cases, mut spans) = (Vec::new(), HashMap::new());
        for (number, case) in node.cases.iter().enumerate() {
            if let Some(earlier) = spans.get(&*case.name.text) {
                let error = Diagnostic::new("E0201", case.span, format!("duplicate case {}", case.name.text));
                self.add(error.note(*earlier, "first declared here"));
                continue;
            }
            spans.insert(&*case.name.text, case.span);
            cases.push((&*case.name.text, number));
        }
        let parts = node.cases.iter().map(|case| self.fields(&case.name.text, case.span, &case.fields)).collect();
        if node.cases.len() > MOST_CASES {
            self.fail("E0306", node.name.span, format!("{} has more than {MOST_CASES} cases", node.name.text));
        }
        Enumeration { name: &node.name, cases, parts }
    }

    fn enum_type(&self, at: usize, name: &str) -> Type {
        if self.composite[at] { Type::Struct(name.into()) } else { Type::Enum(name.into()) }
    }

    fn only_files(&self, ty: &Type) -> bool {
        matches!(ty, Type::File) || matches!(ty, Type::Struct(name) if self.only_files.contains(name))
    }

    /// Report an array with elements that own something.
    fn owner_inside(&mut self, ty: &Type, span: Span) -> bool {
        let element = ty.innermost();
        let owns = self.owns(element);
        if owns {
            let message = match element {
                Type::File => "a File cannot be inside an array yet".into(),
                Type::Struct(name) if self.only_files.contains(name) => {
                    format!("{name} owns a file, so it cannot be inside an array yet")
                }
                Type::Struct(name) => format!("{name} owns an array, so it cannot be inside another array yet"),
                _ => INSIDE.into(),
            };
            self.fail("E0311", span, message);
        }
        owns
    }

    /// Check the declaration of a C function. The C compiler compares it with the header.
    fn foreign(&mut self, function: &Extern, signature: &Signature) {
        self.effects(&function.assume, "assumed");
        let other = |ty: &Known| ty.clone().filter(|ty| *ty != Type::Bool && ty.convertible().is_none());
        let is_list = |ty: &Type| ty.element().is_some_and(|element| element.convertible().is_some());
        let mut names: HashMap<&str, Span> = HashMap::new();
        for (param, (ty, _)) in function.params.iter().zip(&signature.params) {
            if param.taken {
                self.fail("E0309", param.name_span(), "C cannot take an array for good, remove move");
            }
            if let Some(ty) = other(ty).filter(|ty| !is_list(ty)) {
                let message = format!("only numbers, bool and arrays of numbers can be passed to C so far, found {ty}");
                self.fail("E0309", param.ty.span(), message);
            }
            if !param.taken {
                self.lendable(param, ty);
            }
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

    /// Resolve the types of the fields of a structure or a case.
    fn fields(&mut self, name: &'a str, span: Span, nodes: &'a [Param]) -> Structure<'a> {
        let mut found = Structure { name, span, nodes, fields: Vec::new(), index: HashMap::new(), written: Vec::new() };
        let mut spans = Vec::new();
        for field in nodes {
            let ty = self.written(&field.ty);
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
        found
    }

    /// Measure each structure and each enumeration with fields after those inside it.
    fn structures(&mut self, nodes: &'a [Struct], enums: &mut [Enumeration<'a>]) -> Vec<Structure<'a>> {
        let mut wholes = Vec::new();
        for node in nodes {
            let part = self.fields(&node.name.text, node.name.span, &node.fields);
            wholes.push(Whole { name: &node.name, is_enum: false, parts: vec![part] });
        }
        // Where each enumeration with fields is among them.
        let mut places = HashMap::new();
        for (at, found) in enums.iter_mut().enumerate().filter(|(at, _)| self.composite[*at]) {
            places.insert(at, wholes.len());
            wholes.push(Whole { name: found.name, is_enum: true, parts: std::mem::take(&mut found.parts) });
        }
        let fields: Vec<_> = wholes.iter().map(Whole::fields).collect();
        let place = |item| match item {
            Some(Some(Item::Struct(at))) => Some(at),
            Some(Some(Item::Enum(at))) => places.get(&at).copied(),
            _ => None,
        };
        // Without recursion, because a chain of structures can be long.
        let mut open = HashSet::new();
        for root in 0..wholes.len() {
            let name = wholes[root].name.text.as_str();
            let registered = place(self.names.get(name).copied()) == Some(root);
            if !registered || self.sizes.contains_key(name) {
                continue;
            }
            open.insert(root);
            let mut stack = vec![(root, 0)];
            while let Some((at, next)) = stack.last_mut() {
                let (at, field) = (*at, *next);
                *next += 1;
                let Some(&(part, field)) = fields[at].get(field) else {
                    let measure = self.measured(&mut wholes[at], &fields[at]);
                    self.sizes.insert(wholes[at].name.text.as_str().into(), measure);
                    open.remove(&at);
                    stack.pop();
                    continue;
                };
                let holder = &mut wholes[at].parts[part];
                let inside = holder.written[field].as_ref().map(|ty| ty.any_length().unwrap_or(ty).innermost());
                let Some(Type::Struct(inner)) = inside else { continue };
                let inside = place(self.names.get(&**inner).copied()).expect("a resolved name is a structure");
                if open.contains(&inside) {
                    let message = format!("{inner} contains itself");
                    self.fail("E0208", holder.nodes[field].ty.span(), message);
                    holder.forget(field);
                } else if !self.sizes.contains_key(inner) {
                    open.insert(inside);
                    stack.push((inside, 0));
                }
            }
        }
        let mut rest = wholes.split_off(nodes.len());
        for (at, place) in places {
            enums[at].parts = std::mem::take(&mut rest[place - nodes.len()].parts);
        }
        wholes.into_iter().flat_map(|whole| whole.parts).collect()
    }

    /// What a structure needs, given all its fields. Those that were reported do not count.
    fn measured(&mut self, whole: &mut Whole, fields: &[(usize, usize)]) -> Measure {
        let name = whole.name;
        for (part, at) in fields {
            let holder = &mut whole.parts[*part];
            let Some(ty) = holder.written[*at].clone() else { continue };
            let span = holder.nodes[*at].ty.span();
            if self.sized(Some(ty), span).is_none() {
                holder.forget(*at);
            }
        }
        let types: Vec<_> = whole.parts.iter().flat_map(|part| part.written.iter().flatten()).collect();
        if whole.is_enum || types.iter().any(|ty| self.has_enum(ty)) {
            self.with_enum.insert(name.text.as_str().into());
        }
        // Cases share places, so an enumeration has fewer of them than fields.
        let places: Vec<_> = if whole.is_enum {
            let none = HashSet::new();
            let types = |part: &Structure| part.fields.iter().flat_map(|(_, ty)| ty).map(|ty| ty.in_ir(&none)).collect();
            shared(&whole.parts.iter().map(types).collect::<Vec<_>>()).0
        } else {
            types.iter().map(|ty| (*ty).clone()).collect()
        };
        let owned: usize = places.iter().map(|ty| match ty {
            Type::Any(_) | Type::File => 1,
            Type::Struct(name) => self.owned.get(name).copied().unwrap_or(0),
            _ => 0,
        }).sum();
        if owned > MOST_OWNED {
            self.fail("E0306", name.span, format!("{} owns more than {MOST_OWNED} arrays and files", name.text));
        } else if owned > 0 {
            self.owned.insert(name.text.as_str().into(), owned);
            if types.iter().filter(|ty| self.owns(ty)).all(|ty| self.only_files(ty)) {
                self.only_files.insert(name.text.as_str().into());
            }
            if types.iter().any(|ty| self.with_file(ty)) {
                self.with_file.insert(name.text.as_str().into());
            }
        }
        let measure = measure_struct(places.iter(), &self.sizes);
        if self.within_limits(&name.text, measure, name.span) {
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

    /// A type, or None after reporting that its values are too large, or that it is an array of owners.
    fn fits(&mut self, ty: Known, span: Span) -> Known {
        let ty = ty?;
        if ty.array().is_some() && self.owner_inside(&ty, span) {
            return None;
        }
        let measure = measure(&ty, &self.sizes);
        self.within_limits(&ty, measure, span).then_some(ty)
    }

    /// The same for a type that can be an array of any length.
    fn sized(&mut self, ty: Known, span: Span) -> Known {
        match ty {
            Some(Type::Any(element)) => self.unsized_array(Some((*element).clone()), span),
            ty => self.fits(ty, span),
        }
    }

    /// The type an annotation names, which can be an array of any length. Its size is not checked.
    fn written(&mut self, node: &TypeNode) -> Known {
        match node {
            TypeNode::Array { length: None, element, .. } => Some(Type::Any(Rc::new(self.named(element)?))),
            node => self.named(node),
        }
    }

    /// The type an annotation names, reporting it if there is none.
    fn named(&mut self, node: &TypeNode) -> Known {
        match node {
            TypeNode::Array { length: Some(length), element, .. } => Some(Type::array_of(*length, self.named(element)?)),
            TypeNode::Array { length: None, element, span } => {
                self.named(element);
                self.fail("E0311", *span, INSIDE);
                None
            }
            TypeNode::Named(Name { text, span }) => match self.names.get(text.as_str()) {
                _ if Type::scalar(text).is_some() => Type::scalar(text),
                _ if text == FILE => Some(Type::File),
                Some(Some(Item::Struct(_))) => Some(Type::Struct(text.as_str().into())),
                Some(Some(Item::Enum(at))) => Some(self.enum_type(*at, text)),
                Some(None) => None,
                _ => {
                    self.fail("E0205", *span, format!("unknown type {text}, expected i64, f64, u8, bool, str, a structure or an enumeration"));
                    None
                }
            },
        }
    }

    /// The type of a variable, a parameter or a result, which can be an array of any length.
    fn annotation(&mut self, node: &TypeNode) -> Known {
        let ty = self.written(node);
        self.sized(ty, node.span())
    }

    /// The type of an array of any length, or None after reporting that its elements are too large.
    fn unsized_array(&mut self, element: Known, span: Span) -> Known {
        let element = element?;
        if self.owner_inside(&element, span) {
            return None;
        }
        let measure = measure(&Type::array_of(1, element.clone()), &self.sizes);
        let ty = Type::Any(Rc::new(element));
        self.within_limits(&ty, measure, span).then_some(ty)
    }
}

const INSIDE: &str = "an array without a length cannot be inside another array yet";

/// What a function does with an argument, or what is written before one.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Look,
    Change,
    Take,
}

impl Mode {
    fn of(param: &Param) -> Mode {
        if param.taken {
            Mode::Take
        } else if param.mutable {
            Mode::Change
        } else {
            Mode::Look
        }
    }

    fn written(arg: &Expr) -> Mode {
        match arg.kind {
            ExprKind::Lend(_) => Mode::Change,
            ExprKind::Move(_) => Mode::Take,
            _ => Mode::Look,
        }
    }
}

/// The arrays that were given away on some path to this point, by the span that declares the variable: its name and
/// where that happened.
type Gone<'a> = HashMap<Span, (&'a str, Span)>;

struct Signature<'a> {
    name: &'a Name,
    /// Only another test can call it.
    test: bool,
    params: Vec<(Known, Mode)>,
    result: Known,
}

impl Signature<'_> {
    /// A C function only looks at an array that it should take, which was reported.
    fn not_taking(mut self) -> Self {
        for (_, mode) in self.params.iter_mut().filter(|(_, mode)| *mode == Mode::Take) {
            *mode = Mode::Look;
        }
        self
    }
}

#[derive(Clone)]
struct Binding {
    ty: Known,
    mutable: bool,
    span: Span,
    param: bool,
    taken: bool,
    /// Whether its type is for an array of any length, or for a structure with one.
    owning: bool,
    /// Whether a match took it from a case.
    field: bool,
    /// What still owns that, if a match only looks at it.
    lender: Option<String>,
}

/// What owns an array that a match looks at, if that is not a variable.
const NAMELESS: &str = "a value without a name";

impl Binding {
    /// Whether it owns that, which can then be given away and is freed at the end.
    fn owner(&self) -> bool {
        self.owning && self.lender.is_none() && (self.taken || !self.param)
    }

    /// Whose array it is, if not its own.
    fn lender(&self) -> &str {
        self.lender.as_deref().unwrap_or("the caller")
    }
}

struct Checker<'a, 'f> {
    functions: &'f [Signature<'a>],
    structs: &'f [Structure<'a>],
    enums: &'f [Enumeration<'a>],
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
    gone: Gone<'a>,
    /// The variables that own what a block of a match looks at: where the block starts and how it could take that.
    looked: HashMap<Span, (Span, String)>,
}

impl<'a, 'f> Checker<'a, 'f> {
    fn function(&mut self, function: &'a Function, signature: &'f Signature<'a>) {
        self.signature = Some(signature);
        self.scopes = vec![HashMap::new()];
        self.no_binding.clear();
        self.value_returned = false;
        self.gone.clear();
        for (param, (ty, mode)) in function.params.iter().zip(&signature.params) {
            let (mutable, taken) = (*mode == Mode::Change, *mode == Mode::Take);
            let binding = Binding { ty: ty.clone(), mutable, span: param.name_span(), param: true, taken, owning: false, field: false, lender: None };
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
                taken: earlier.taken,
                owning: false,
                field: binding.field,
                lender: binding.lender,
            };
        }
        binding.owning = binding.ty.as_ref().is_some_and(|ty| self.report.owns(ty));
        binding.lender = binding.lender.filter(|_| binding.owning);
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
            if ty != wanted && found != *also {
                self.mismatch(node.span, wanted, ty);
            }
        }
        found
    }

    /// Check an argument that a function looks at or changes. An array of any length can also have a fixed one.
    fn look(&mut self, node: &'a Expr, expected: &Known) {
        let found = self.expression(node);
        if let (Some(ty), Some(wanted)) = (&found, expected) {
            let fits = wanted.any_length().is_some_and(|element| ty.element() == Some(element));
            if ty != wanted && !fits {
                self.mismatch(node.span, wanted, ty);
            }
        }
    }

    fn mismatch(&mut self, span: Span, expected: &Type, found: &Type) {
        let mut message = format!("expected {expected}, found {found}");
        if expected.converts(found) {
            message += &format!(", convert it with {expected}(...)");
        }
        if found.array().is_some_and(|array| expected.any_length() == Some(&array.element)) {
            message += ", write new before it";
        } else if *found == Type::Str && expected.any_length() == Some(&Type::U8) {
            message += ", write .bytes after it";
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

    /// Check an expression whose value becomes an element.
    fn kept(&mut self, node: &'a Expr) -> Known {
        let ty = self.value(node)?;
        (!self.report.owner_inside(&ty, node.span)).then_some(ty)
    }

    /// Check that a value gets a new owner only if nothing else owns it. A return gives a variable away by itself.
    fn owned(&mut self, node: &'a Expr, ty: &Known, returned: bool) {
        let Some(ty) = ty.as_ref().filter(|ty| self.report.owns(ty)) else { return };
        if self.facts.types.get(&node.span) != Some(ty) || self.facts.cases.contains_key(&node.span) {
            return;
        }
        let copy = ty.any_length().is_some();
        let name = match &node.kind {
            ExprKind::Name(name) => name,
            ExprKind::Field { .. } | ExprKind::Index { .. } => {
                let whole = match node.root().map(|root| &root.kind) {
                    Some(ExprKind::Name(name)) => format!("a part of {name}"),
                    _ => "only a part of a value".into(),
                };
                let hint = if copy { "write new before it to copy it" } else { "so it cannot get another owner" };
                return self.report.fail("E0312", node.span, format!("this is {whole}, {hint}"));
            }
            _ => return,
        };
        let binding = self.lookup(name).expect("a known type has a binding").clone();
        if !binding.owner() {
            let hint = if copy { format!("write new {name} to copy it") } else { "so it cannot get another owner".into() };
            let message = format!("{name} belongs to {}, {hint}", binding.lender());
            self.report.fail("E0311", node.span, message);
        } else if returned {
            if self.unlooked(name, binding.span, node.span, "be given away") {
                self.gone.insert(binding.span, (name, node.span));
            }
        } else {
            let hint = if copy { format!(" or new {name} to copy it") } else { String::new() };
            let what = if self.report.only_files(ty) { "file" } else { "array" };
            let message = format!("{name} owns its {what}, write move {name} to give it away{hint}");
            self.report.fail("E0312", node.span, message);
        }
    }

    /// Check that no block around this looks at an array that the variable owns.
    fn unlooked(&mut self, name: &str, declared: Span, span: Span, what: &str) -> bool {
        let looked = self.looked.get(&declared);
        if let Some((block, hint)) = looked {
            let message = format!("{name} cannot {what} while this block looks at a part of it");
            let error = Diagnostic::new("E0308", span, message).note(*block, format!("the block starts here{hint}"));
            self.report.add(error);
        }
        looked.is_none()
    }

    /// Check move and remember that the variable has no array any more.
    fn give(&mut self, node: &'a Expr, place: &'a Expr) -> Known {
        let ty = self.expression(place)?;
        let root = place.root().expect("the parser starts a place with a name");
        let ExprKind::Name(name) = &root.kind else { unreachable!("a root is a name") };
        if let (true, ExprKind::Field { name: case, .. }) = (self.facts.cases.contains_key(&place.span), &place.kind) {
            let message = format!(
                "move is only for an array without a length or a structure that owns one, but {name}.{} is a case",
                case.text
            );
            self.report.fail("E0314", node.span, message);
        }
        let binding = self.lookup(name)?.clone();
        let whole = root.span == place.span;
        if self.in_text(place).is_some() {
            let message = "the bytes of a str cannot be given away, write new instead of move to copy them";
            self.report.fail("E0314", node.span, message);
        } else if !self.report.owns(&ty) {
            let what = if whole { name.clone() } else { format!("a part of {name}") };
            let message = format!(
                "move is only for an array without a length or a structure that owns one, but {what} has the type {ty}"
            );
            self.report.fail("E0314", node.span, message);
        } else if !whole {
            let message = format!("{name} owns this, so it cannot be given away without {name}");
            self.report.fail("E0314", node.span, message);
        } else if !binding.owner() {
            let message = format!("{name} belongs to {}, so it cannot be given away", binding.lender());
            let hint = match binding.lender.as_deref() {
                None => "write move before it to take the array for good",
                Some(NAMELESS) => "put the value in a variable and write match move to take it",
                Some(_) => "write match move to take it",
            };
            self.report.add(Diagnostic::new("E0314", node.span, message).note(binding.span, hint));
        } else if self.unlooked(name, binding.span, node.span, "be given away") {
            self.gone.insert(binding.span, (name, node.span));
        }
        Some(ty)
    }

    /// Check that an expression does not give away the array that a place in use before it is in.
    ///
    /// A function that is lent a structure can give it another array, which frees the old one.
    fn in_use(&mut self, place: &'a Expr, node: &'a Expr) {
        let Some(root) = place.root() else { return };
        let Some(declared) = self.facts.uses.get(&root.span) else { return };
        let owns = |ty: &Type| ty.any_length().is_none() && self.report.owns(ty);
        let lending = self.in_array(place) && self.facts.types.get(&root.span).is_some_and(owns);
        let mut marked = Vec::new();
        collect_marked(node, 0, &mut marked);
        let same = |marked: &&Expr| {
            let root = marked.root().expect("the parser starts a place with a name");
            (lending || matches!(marked.kind, ExprKind::Move(_))) && self.facts.uses.get(&root.span) == Some(declared)
        };
        if let (Some(given), ExprKind::Name(name)) = (marked.into_iter().map(|(_, node)| node).find(same), &root.kind) {
            let what = if matches!(given.kind, ExprKind::Move(_)) { "given away" } else { "lent" };
            let message = format!("{name} is {what} here while a part of it is used");
            self.report.add(Diagnostic::new("E0308", given.span, message).note(root.span, "used here"));
        }
    }

    /// Whether a place is inside an array of any length.
    fn in_array(&self, mut node: &Expr) -> bool {
        while let ExprKind::Index { base, .. } | ExprKind::Field { base, .. } = &node.kind {
            let any = self.facts.types.get(&base.span).is_some_and(|ty| ty.any_length().is_some());
            if any && matches!(node.kind, ExprKind::Index { .. }) {
                return true;
            }
            node = base;
        }
        false
    }

    /// Where the bytes of a str are named, if a place is that or a part of it.
    fn in_text(&self, mut node: &Expr) -> Option<Span> {
        while let ExprKind::Index { base, .. } | ExprKind::Field { base, .. } = &node.kind {
            if let (ExprKind::Field { name, .. }, Some(Type::Str)) = (&node.kind, self.facts.types.get(&base.span)) {
                return Some(name.span);
            }
            node = base;
        }
        None
    }

    /// Report what was given away since then, sorted later by place. It counts as not given away from here on.
    fn not_since(&mut self, before: &Gone<'a>, report: impl Fn(&str, Span, Span) -> Box<Diagnostic>) {
        let (kept, given): (Gone, Gone) = self.gone.drain().partition(|(declared, _)| before.contains_key(declared));
        self.gone = kept;
        for (declared, (name, span)) in given {
            self.report.add(report(name, span, declared));
        }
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
        for binding in self.scopes.pop().expect("pushed above").values() {
            self.gone.remove(&binding.span);
        }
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
                    None => self.value(value),
                };
                self.owned(value, &ty, false);
                let binding = Binding { ty, mutable: *mutable, span: name.span, param: false, taken: false, owning: false, field: false, lender: None };
                self.declare(&name.text, binding);
            }
            StmtKind::Assign { name, value } => {
                let binding = self.resolve(&name.text, name.span);
                let lent = binding.as_ref().is_some_and(|binding| !binding.owner() && binding.lender.is_none());
                let declared = binding.as_ref().map(|binding| binding.span);
                let ty = binding.and_then(|binding| binding.ty);
                if ty.as_ref().and_then(Type::any_length).is_some() && lent {
                    let message = format!("{} belongs to the caller, so only its elements can be assigned", name.text);
                    self.report.fail("E0311", name.span, message);
                    self.expression(value);
                } else {
                    self.assign(&name.text, name.span, "assign to");
                    self.require(value, &ty);
                    if let Some(declared) = declared {
                        self.owned(value, &ty, false);
                        self.gone.remove(&declared);
                    }
                }
            }
            StmtKind::AssignPlace { place, value } => {
                let ty = self.place(place, "assign to");
                self.require(value, &ty);
                self.owned(value, &ty, false);
                self.in_use(place, value);
            }
            StmtKind::Print(value) => {
                if let Some(ty) = self.value(value).filter(|ty| ty.is_composite() || matches!(ty, Type::Enum(_))) {
                    self.report.fail("E0300", value.span, format!("print takes a number, bool or str, found {ty}"));
                }
            }
            StmtKind::Call(call) => {
                self.expression(call);
            }
            StmtKind::If { condition, then, otherwise } => {
                self.require(condition, &Some(Type::Bool));
                let before = self.gone.clone();
                let then = self.block(then);
                let mut gone = std::mem::replace(&mut self.gone, before);
                if then {
                    gone.clear();
                }
                let other = otherwise.as_ref().is_some_and(|otherwise| self.block(otherwise));
                // What one branch gives away is freed at the end of the other, so it is gone after both.
                if !other {
                    gone.extend(self.gone.drain());
                }
                self.gone = gone;
                return then && other;
            }
            StmtKind::Match { value, arms, otherwise } => return self.matched(value, arms, otherwise.as_ref()),
            StmtKind::While { condition, body } => {
                let before = self.gone.clone();
                self.require(condition, &Some(Type::Bool));
                let after = self.gone.clone();
                if !self.block(body) {
                    self.not_since(&before, |name, span, declared| {
                        let message = format!("{name} is given away in a loop, so the next round would not have it");
                        Diagnostic::new("E0314", span, message).note(declared, "declared outside the loop")
                    });
                }
                self.gone = after;
            }
            StmtKind::Return(value) => {
                self.returned(node.span, value.as_ref());
                return true;
            }
        }
        false
    }

    fn matched(&mut self, value: &'a Expr, arms: &'a [Arm], otherwise: Option<&'a Block>) -> bool {
        let ty = self.value(value);
        let found = ty.as_ref().and_then(|ty| self.enumeration(ty));
        if let Some(at) = found {
            self.cases(value.span, at, arms, otherwise);
        } else if let Some(ty) = ty {
            self.report.fail("E0300", value.span, format!("match takes a value of an enumeration, found {ty}"));
        }
        let root = value.root().and_then(|root| match &root.kind {
            ExprKind::Name(name) => Some((name, self.lookup(name).cloned())),
            _ => None,
        });
        let lender = match &root {
            _ if matches!(value.kind, ExprKind::Move(_)) => None,
            Some((name, _)) => Some(name.to_string()),
            None => Some(NAMELESS.into()),
        };
        // As in an if, what one block gives away is gone after all of them.
        let before = std::mem::take(&mut self.gone);
        if arms.is_empty() && otherwise.is_none() {
            self.gone = before;
            return false;
        }
        let (mut gone, mut returned) = (Gone::new(), true);
        let blocks = arms.iter().map(|arm| (Some(arm), &arm.body)).chain(otherwise.map(|block| (None, block)));
        for (arm, block) in blocks {
            self.gone = before.clone();
            self.scopes.push(HashMap::new());
            let looked = self.looked.clone();
            if let Some(arm) = arm {
                self.taken(arm, found, lender.as_ref());
                let owning = arm.parts.iter().any(|part| self.lookup(&part.text).is_some_and(|binding| binding.owning));
                if let (true, true, Some((name, Some(binding)))) = (lender.is_some(), owning, &root) {
                    let whole = matches!(value.kind, ExprKind::Name(_)) && binding.owner();
                    let hint = if whole { format!(", and match move {name} would take it") } else { String::new() };
                    self.looked.entry(binding.span).or_insert((arm.name.span, hint));
                }
            }
            let stays = !self.block(block);
            self.looked = looked;
            for binding in self.scopes.pop().expect("pushed above").values() {
                self.gone.remove(&binding.span);
            }
            if stays {
                returned = false;
                gone.extend(self.gone.drain());
            }
        }
        self.gone = gone;
        returned
    }

    /// The position of the enumeration that a type is, if it is one.
    fn enumeration(&self, ty: &Type) -> Option<usize> {
        let (Type::Enum(name) | Type::Struct(name)) = ty else { return None };
        match self.report.names.get(&**name) {
            Some(Some(Item::Enum(at))) => Some(*at),
            _ => None,
        }
    }

    /// Declare the fields of a case that a block gets, and check that they are all there.
    ///
    /// What owns an array stays where it is if there is a lender, and the block owns it otherwise.
    fn taken(&mut self, arm: &'a Arm, at: Option<usize>, lender: Option<&String>) {
        let number = self.facts.cases.get(&arm.name.span).copied();
        let enums = self.enums;
        let mut case = at.zip(number).map(|(at, number)| &enums[at].parts[number]);
        if let (Some(found), Some(part)) = (case.filter(|case| case.nodes.is_empty()), arm.parts.first()) {
            let message = format!("{} has no fields", found.name);
            self.report.add(Diagnostic::new("E0207", part.span, message).note(found.span, "defined here"));
            case = None;
        }
        let mut wrong = false;
        for part in &arm.parts {
            wrong |= case.is_some_and(|case| !case.index.contains_key(&*part.text));
            let ty = case.and_then(|case| self.field(case, part));
            let binding = Binding {
                ty,
                mutable: false,
                span: part.span,
                param: false,
                taken: false,
                owning: false,
                field: true,
                lender: lender.cloned(),
            };
            self.declare(&part.text, binding);
        }
        let Some(case) = case.filter(|_| !wrong) else { return };
        let names: Vec<_> = case.fields.iter().map(|field| field.0).collect();
        let missing: Vec<_> = names.iter().copied().filter(|name| arm.parts.iter().all(|part| part.text != *name)).collect();
        // A wrong name is probably the missing one.
        if !missing.is_empty() {
            let message = format!("{0} also has {1}, write {0}({2})", case.name, missing.join(", "), names.join(", "));
            self.report.add(Diagnostic::new("E0301", arm.name.span, message).note(case.span, "defined here"));
        }
    }

    /// Find the case of each block, and check that every case has one.
    fn cases(&mut self, value: Span, at: usize, arms: &'a [Arm], otherwise: Option<&'a Block>) {
        let found = &self.enums[at];
        let (mut seen, mut wrong) = (HashMap::new(), false);
        for Arm { name, .. } in arms {
            if self.case(at, name, name.span).is_none() {
                wrong = true;
            } else if let Some(earlier) = seen.get(&*name.text) {
                let message = format!("{} was handled before, so this never runs", name.text);
                self.report.add(Diagnostic::new("E0304", name.span, message).note(*earlier, "handled here"));
            }
            seen.entry(&*name.text).or_insert(name.span);
        }
        let missing: Vec<_> = found.cases.iter().map(|(case, _)| *case).filter(|case| !seen.contains_key(case)).collect();
        match otherwise {
            // A wrong name is probably the missing one.
            None if !missing.is_empty() && !wrong => {
                let message = format!("this match of {} also needs {}, or else", found.name.text, missing.join(", "));
                self.report.add(Diagnostic::new("E0210", value, message).note(found.name.span, "defined here"));
            }
            Some(block) if missing.is_empty() => {
                self.report.fail("E0304", block.span, "every case is handled, so this else never runs");
            }
            _ => {}
        }
    }

    /// Remember the number of the case that something names, or report that there is none.
    fn case(&mut self, at: usize, name: &Name, whole: Span) -> Option<usize> {
        let found = &self.enums[at];
        let Some(number) = found.number(&name.text) else {
            let cases: Vec<_> = found.cases.iter().map(|(case, _)| *case).collect();
            let near = nearest(&name.text, &cases).map_or(String::new(), |near| format!(", did you mean {near}?"));
            let message = format!("{} has no case {}{near}", found.name.text, name.text);
            self.report.add(Diagnostic::new("E0207", name.span, message).note(found.name.span, "defined here"));
            return None;
        };
        self.facts.cases.insert(whole, number);
        Some(number)
    }

    /// Check that a binding can be changed.
    fn assign(&mut self, name: &str, span: Span, what: &str) {
        let Some(binding) = self.lookup(name) else { return };
        // One missing mut is one error.
        if !std::mem::replace(&mut binding.mutable, true) {
            let declared = binding.span;
            let hint = if let (true, true, Some(lender)) = (binding.owning, binding.field, &binding.lender) {
                format!("it belongs to {lender}, which a match without move cannot change")
            } else {
                let hint = if binding.owning && binding.field {
                    "move it to a let mut binding"
                } else if binding.field && !binding.param {
                    "copy it to a let mut binding"
                } else if !binding.param {
                    "declare it with let mut to allow assignment"
                } else if binding.taken {
                    "a parameter cannot change, move it to a let mut binding"
                } else if binding.ty.as_ref().is_some_and(Type::is_composite) {
                    "write mut before it to change the variable of the caller"
                } else {
                    "a parameter cannot change, copy it to a let mut binding"
                };
                hint.into()
            };
            self.report.add(
                Diagnostic::new("E0302", span, format!("cannot {what} immutable binding {name}")).note(declared, hint),
            );
        } else {
            let declared = binding.span;
            self.unlooked(name, declared, span, "change");
        }
    }

    /// The type of the part that is assigned or lent, after checking that it can be.
    fn place(&mut self, node: &'a Expr, what: &str) -> Known {
        let ty = self.expression(node);
        if self.facts.cases.contains_key(&node.span) {
            if let ExprKind::Field { name, owner: Some(owner), .. } = &node.kind {
                let message = format!("{owner}.{} is a case, which cannot change", name.text);
                self.report.fail("E0302", node.span, message);
            }
            return None;
        }
        if let ExprKind::Field { base, name, .. } = &node.kind {
            if ty.is_some() && self.facts.types[&base.span].element().is_some() {
                self.report.fail("E0302", name.span, "the length of an array cannot change");
                return None;
            }
        }
        if let (true, Some(span)) = (ty.is_some(), self.in_text(node)) {
            let message = "the bytes of a str cannot change, write new before it to make a copy that can";
            self.report.fail("E0302", span, message);
            return None;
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
                self.owned(value, result, true);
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
            ExprKind::Name(name) => {
                let binding = self.resolve(name, node.span)?;
                if let Some((_, given)) = self.gone.remove(&binding.span) {
                    let error = Diagnostic::new("E0313", node.span, format!("{name} was given away"));
                    self.report.add(error.note(given, "given away here"));
                }
                binding.ty?
            }
            ExprKind::Move(place) => self.give(node, place)?,
            ExprKind::New { length, value } => {
                let element = if let Some(length) = length {
                    self.require(length, &Some(Type::I64));
                    self.kept(value)
                } else {
                    let ty = self.expression(value)?;
                    if ty.element().is_none() {
                        self.report.fail("E0300", value.span, format!("new makes an array, found {ty}"));
                    }
                    ty.element().cloned()
                };
                self.report.unsized_array(element, node.span)?
            }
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
                if let Some(found) = ty.as_ref().filter(|ty| !matches!(ty, Type::Bool | Type::Enum(_)) && ty.convertible().is_none()) {
                    let message = if self.enumeration(found).is_some() {
                        format!("{found} has cases with fields, so it cannot be compared, use match")
                    } else {
                        format!("{op} compares numbers or bool, found {found}")
                    };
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
                let before = matches!(*op, "&&" | "||").then(|| self.gone.clone());
                self.require_unless(right, &Some(operand), &found);
                if let Some(before) = before {
                    self.not_since(&before, |name, span, _| {
                        let message = format!("{name} cannot be given away after {op}, because that part does not always run");
                        Diagnostic::new("E0314", span, message)
                    });
                }
                ty
            }
            ExprKind::Call { name, args } => self.call(name, args)?,
            ExprKind::Lend(place) => self.place(place, "lend")?,
            ExprKind::Make { name, case, fields } => self.make(name, case.as_deref(), fields)?,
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
                let element = self.indexed(&ty, base.span, index);
                self.in_use(node, index);
                element?
            }
            ExprKind::Field { base, name, owner } => {
                if let (Some(owner), ExprKind::Name(variable)) = (owner, &base.kind) {
                    let item = self.report.names.get(owner.as_str()).copied();
                    if let (Some(item), None) = (item, self.lookup(variable)) {
                        if let Item::Enum(at) = item? {
                            let number = self.case(at, name, node.span)?;
                            let found = &self.enums[at].parts[number];
                            if !found.nodes.is_empty() {
                                let example = found.example(&format!("{owner}.{}", name.text));
                                let message = format!("{} has fields, write {example}", name.text);
                                let error = Diagnostic::new("E0301", node.span, message);
                                self.report.add(error.note(found.span, "defined here"));
                            }
                            return Some(self.report.enum_type(at, owner));
                        }
                    }
                }
                let ty = self.expression(base)?;
                if let Some(at) = self.enumeration(&ty).filter(|at| self.report.composite[*at]) {
                    let error = Diagnostic::new("E0207", name.span, "the fields of a case are only reachable in a match");
                    self.report.add(error.note(self.enums[at].name.span, "defined here"));
                    return None;
                }
                if let Type::Struct(owner) = &ty {
                    let Some(Some(Item::Struct(at))) = self.report.names.get(&**owner) else {
                        unreachable!("a known type is declared once")
                    };
                    return self.field(&self.structs[*at], name);
                }
                if ty == Type::Str {
                    if name.text == "bytes" {
                        return Some(Type::Any(Type::U8.into()));
                    }
                    self.report.fail("E0207", name.span, format!("a str has no field {}, only bytes", name.text));
                    return None;
                }
                if ty == Type::File {
                    self.report.fail("E0207", name.span, "a File has no fields");
                    return None;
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
            let from = match &*name.text {
                SQUARE_ROOT => Some(Type::F64),
                STOP => Some(Type::U8),
                EXPECT => Some(Type::Bool),
                _ => to.convertible(),
            };
            self.require_unless(arg, &from, &(to == Type::I64).then_some(Type::F64));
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
        if let Some(to) = Type::built_in(&name.text) {
            return self.convert(name, args, to);
        }
        let (functions, structs) = (self.functions, self.structs);
        let mut params: &[(Known, Mode)] = &[];
        let of_system = of_system(&name.text);
        let declared = if of_system.is_some() || name.text == FILE { None } else { self.declared(name, "function") };
        let result = match declared {
            None if name.text == FILE => Some(self.made(name)),
            None => of_system.as_ref().map(|(wanted, result)| {
                if wanted.len() == args.len() {
                    params = wanted;
                } else {
                    let message = format!("{} takes {} arguments, found {}", name.text, wanted.len(), args.len());
                    self.report.fail("E0301", name.span, message);
                }
                result.clone()
            }),
            Some(Item::Struct(at)) => {
                let found = &structs[at];
                let message = format!("{} is a structure, write {}", name.text, found.example(&name.text));
                self.report.add(Diagnostic::new("E0301", name.span, message).note(found.span, "defined here"));
                Some(Type::Struct(name.text.as_str().into()))
            }
            Some(Item::Enum(at)) => Some(self.not_made(name, at)),
            Some(Item::Function(at)) => {
                let callee = &functions[at];
                if callee.test && !self.signature.is_some_and(|caller| caller.test) {
                    let message = format!("{} is a test, so only a test can call it", name.text);
                    self.report.add(Diagnostic::new("E0209", name.span, message).note(callee.name.span, "defined here"));
                } else if callee.params.len() == args.len() {
                    params = &callee.params;
                } else {
                    let message = format!("{} takes {} arguments, found {}", name.text, callee.params.len(), args.len());
                    self.report.add(Diagnostic::new("E0301", name.span, message).note(callee.name.span, "defined here"));
                }
                callee.result.clone()
            }
        };
        for (at, arg) in args.iter().enumerate() {
            match params.get(at) {
                Some((ty, Mode::Take)) => {
                    self.require(arg, ty);
                }
                Some((ty, _)) => self.look(arg, ty),
                None => {
                    self.expression(arg);
                }
            }
        }
        for (arg, (_, wanted)) in args.iter().zip(params) {
            self.mode(&name.text, arg, *wanted);
        }
        if !params.is_empty() {
            self.alone(args);
        }
        result
    }

    fn not_made(&mut self, name: &Name, at: usize) -> Type {
        let found = &self.enums[at];
        let example = found.parts[0].example(&format!("{}.{}", name.text, found.cases[0].0));
        let message = format!("{} is an enumeration, write {example}", name.text);
        self.report.add(Diagnostic::new("E0301", name.span, message).note(found.name.span, "defined here"));
        self.report.enum_type(at, &name.text)
    }

    /// Report that a program makes a File itself.
    fn made(&mut self, name: &Name) -> Type {
        self.report.fail("E0301", name.span, "a File comes from open, create, input, output or errors");
        Type::File
    }

    /// Check the mut or move before an argument, given what the function does with it.
    fn mode(&mut self, name: &str, arg: &'a Expr, wanted: Mode) {
        let written = Mode::written(arg);
        if written == wanted {
            return;
        }
        let is_place = arg.root().is_some();
        if written == Mode::Take {
            // Nothing was given away, so later uses are fine.
            let root = arg.root().expect("the parser starts a place with a name");
            if let Some(declared) = self.facts.uses.get(&root.span) {
                self.gone.remove(declared);
            }
        }
        let message = match (wanted, written) {
            (Mode::Take, Mode::Change) => format!("{name} takes this argument for good, write move instead of mut"),
            (Mode::Take, _) => {
                let owner = match &arg.kind {
                    ExprKind::Name(name) => self.lookup(name).is_some_and(|binding| binding.owner()),
                    _ => false,
                };
                if !owner {
                    let ty = self.facts.types.get(&arg.span).cloned();
                    return self.owned(arg, &ty, false);
                }
                format!("{name} takes this argument for good, write move before it")
            }
            (Mode::Change, Mode::Take) => format!("{name} changes this argument, write mut instead of move"),
            (Mode::Change, _) if is_place => format!("{name} changes this argument, write mut before it"),
            (Mode::Change, _) => format!("{name} changes this argument, so it needs a variable"),
            (Mode::Look, Mode::Change) => format!("{name} does not change this argument, remove mut"),
            (Mode::Look, _) => format!("{name} does not take this argument for good, remove move"),
        };
        self.report.fail("E0307", arg.span, message);
    }

    /// Check that nothing else in a call refers to a variable that an argument lends or gives away.
    ///
    /// Then a function never has two names for something it can change, and none for something that is freed.
    fn alone(&mut self, args: &'a [Expr]) {
        let mut lent = Vec::new();
        for (at, arg) in args.iter().enumerate() {
            collect_marked(arg, at, &mut lent);
        }
        if lent.is_empty() {
            return;
        }
        // The uses of each variable, by the span that declares it.
        let mut used: HashMap<Span, Vec<(usize, Span, bool)>> = HashMap::new();
        for (at, arg) in args.iter().enumerate() {
            let Some(name) = arg.root() else { continue };
            let Some(declared) = self.facts.uses.get(&name.span) else { continue };
            let whole = self.facts.types.get(&arg.span).is_some_and(Type::is_composite);
            if whole || matches!(arg.kind, ExprKind::Lend(_)) {
                let gives = matches!(arg.kind, ExprKind::Move(_));
                used.entry(*declared).or_default().push((at, name.span, gives));
            }
        }
        for (at, node) in lent {
            let root = node.root().expect("the parser starts a place with a name");
            let uses = self.facts.uses.get(&root.span).and_then(|declared| used.get(declared));
            let given = matches!(node.kind, ExprKind::Move(_));
            // A use after the array was given away has its own error.
            let conflicts = |(n, _, gives): &&(usize, Span, bool)| *n != at && !(if at < *n { given } else { *gives });
            let Some((_, other, _)) = uses.and_then(|uses| uses.iter().find(conflicts)) else { continue };
            let ExprKind::Name(name) = &root.kind else { unreachable!("a root is a name") };
            // One error for a call, because each use conflicts with the others.
            let what = if given { "given away" } else { "lent" };
            let message = format!("{name} is {what} here and used by another argument");
            self.report.add(Diagnostic::new("E0308", node.span, message).note(*other, "also used here"));
            return;
        }
    }

    /// The type of a field that an expression names.
    fn field(&mut self, found: &Structure, name: &Name) -> Known {
        if let Some(&number) = found.index.get(name.text.as_str()) {
            return found.fields[number].1.clone();
        }
        let message = format!("{} has no field {}", found.name, name.text);
        self.report.add(Diagnostic::new("E0207", name.span, message).note(found.span, "defined here"));
        None
    }

    fn make(&mut self, name: &'a Name, case: Option<&'a Name>, fields: &'a [Init]) -> Known {
        let is_built_in = name.text == SQUARE_ROOT || name.text == STOP || name.text == EXPECT;
        let given = of_system(&name.text).map(|(_, result)| result).or(Type::built_in(&name.text).filter(|_| is_built_in));
        if given.is_some() || name.text == FILE {
            let result = given.unwrap_or_else(|| self.made(name));
            if name.text != FILE {
                self.report.fail("E0301", name.span, format!("{} is a function, its arguments have no names", name.text));
            }
            self.values(fields);
            return Some(result);
        }
        if let Some(case) = case {
            return self.chosen(name, case, fields);
        }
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
                if let Some(Item::Enum(at)) = other {
                    result = Some(self.not_made(name, at));
                }
                self.values(fields);
                return result;
            }
        };
        self.fill(name.span, &self.structs[at], fields);
        Some(Type::Struct(name.text.as_str().into()))
    }

    /// Check values that have no place.
    fn values(&mut self, fields: &'a [Init]) {
        for init in fields {
            self.expression(&init.value);
        }
    }

    /// The type of a value of a case with fields, as in Found.at(place: 1).
    fn chosen(&mut self, name: &'a Name, case: &'a Name, fields: &'a [Init]) -> Known {
        // A variable comes before an enumeration, as in State.start.
        let variable = plain(&name.text);
        if let Some(declared) = self.lookup(variable).map(|binding| binding.span) {
            let message = format!("{variable} is a variable, and only an enumeration has cases");
            self.report.add(Diagnostic::new("E0300", name.span, message).note(declared, "first bound here"));
            self.values(fields);
            return None;
        }
        let (what, defined) = match self.declared(name, "enumeration") {
            Some(Item::Enum(at)) => {
                let Some(number) = self.case(at, case, case.span) else {
                    self.values(fields);
                    return None;
                };
                let found = &self.enums[at].parts[number];
                if found.nodes.is_empty() {
                    let message = format!("{0} has no fields, write {1}.{0}", found.name, name.text);
                    self.report.add(Diagnostic::new("E0301", case.span, message).note(found.span, "defined here"));
                    self.values(fields);
                } else {
                    self.fill(case.span, found, fields);
                }
                return Some(self.report.enum_type(at, &name.text));
            }
            Some(Item::Struct(at)) => {
                let found = &self.structs[at];
                (format!("a structure, write {}", found.example(found.name)), found.span)
            }
            Some(Item::Function(at)) => {
                ("a function, and only an enumeration has cases".into(), self.functions[at].name.span)
            }
            None => {
                self.values(fields);
                return None;
            }
        };
        let message = format!("{} is {what}", name.text);
        self.report.add(Diagnostic::new("E0301", name.span, message).note(defined, "defined here"));
        self.values(fields);
        None
    }

    /// Check the values for the fields of a new structure or of a case.
    fn fill(&mut self, whole: Span, found: &'f Structure<'a>, fields: &'a [Init]) {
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
            let ty = self.field(found, name);
            self.require(value, &ty);
            self.owned(value, &ty, false);
        }
        let missing: Vec<_> = found.fields.iter().map(|field| field.0).filter(|name| !given.contains_key(name)).collect();
        // A wrong name is probably the missing one.
        if !missing.is_empty() && !wrong {
            let message = format!("{} also needs {}", found.name, missing.join(", "));
            self.report.add(Diagnostic::new("E0301", whole, message).note(found.span, "defined here"));
        }
    }
}

/// The parameters and the result of a function in the module system, except stop and expect.
fn of_system(name: &str) -> Option<(Vec<(Known, Mode)>, Type)> {
    let bytes = |mode| (Some(Type::Any(Type::U8.into())), mode);
    let number = || (Some(Type::I64), Mode::Look);
    let file = (Some(Type::File), Mode::Change);
    match name {
        READ => Some((vec![file, bytes(Mode::Change), number()], Type::I64)),
        WRITE => Some((vec![file, bytes(Mode::Look), number(), number()], Type::Unit)),
        IS_OPEN => Some((vec![(Some(Type::File), Mode::Look)], Type::Bool)),
        PROBLEM => Some((vec![(Some(Type::File), Mode::Look)], Type::Str)),
        _ if OPENING.contains(&name) => Some((vec![bytes(Mode::Look)], Type::File)),
        _ => STANDARD.contains(&name).then(|| (Vec::new(), Type::File)),
    }
}

/// All that an expression lends or gives away, from left to right, with the number of the argument it is in.
fn collect_marked<'a>(node: &'a Expr, at: usize, found: &mut Vec<(usize, &'a Expr)>) {
    if matches!(node.kind, ExprKind::Lend(_) | ExprKind::Move(_)) {
        found.push((at, node));
    }
    for part in node.children() {
        collect_marked(part, at, found);
    }
}
