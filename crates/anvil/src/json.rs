//! JSON output for the anvil-ast/0, anvil-types/0, anvil-ir/0, anvil-effects/0, anvil-graph/0,
//! anvil-c/0 and anvil-diagnostic/1 schemas.

use std::collections::HashMap;
use std::fmt::Write;

use crate::ast::{Block, Enum, Expr, ExprKind, Extern, Function, Import, Name, Param, Program, Stmt, StmtKind, Struct, TypeNode};
use crate::checker::Facts;
use crate::effects::{self, Effect};
use crate::ir::{self, Constant, Module, Op, Slot, Terminator};
use crate::layout::{hexadecimal, Type};
use crate::modules::Reader;
use crate::source::{Diagnostic, Source, Span};

pub fn program(program: &Program, source: &Source) -> String {
    let functions = list(&program.functions, function);
    let structs = list(&program.structs, structure);
    let externs = list(&program.externs, foreign);
    let schema = quote("anvil-ast/0");
    let mut fields = vec![("schema", schema)];
    fields.extend(parts(source));
    fields.extend([("imports", list(&program.imports, import)), ("externs", externs), ("structs", structs), ("enums", list(&program.enums, enumeration)), ("functions", functions)]);
    node("Program", program.span, &fields)
}

/// For output with spans that count through all files: where each one starts, in bytes.
fn parts(source: &Source) -> Option<(&'static str, String)> {
    let files: Vec<_> = source.files().collect();
    let parts = || list(&files, |(name, start, _)| object(&[("name", quote(name)), ("start", start.to_string())]));
    (files.len() > 1).then(|| ("files", parts()))
}

pub fn diagnostics(source: &Source, found: &[Diagnostic]) -> String {
    let errors = errors(source, found);
    object(&[("schema", quote("anvil-diagnostic/1")), ("file", quote(source.path())), ("errors", errors)])
}

fn errors(source: &Source, errors: &[Diagnostic]) -> String {
    let message = |at: Span, text: &str| [vec![("message", quote(text))], place(source, at)].concat();
    list(errors, |error| {
        let mut fields = vec![("severity", quote("error")), ("code", quote(error.code))];
        fields.extend(message(error.span, &error.message));
        fields.push(("notes", list(&error.notes, |(at, note)| object(&message(*at, note)))));
        object(&fields)
    })
}

/// The span counts from the start of the file, which is named if it is not the first.
fn place(source: &Source, at: Span) -> Vec<(&'static str, String)> {
    let (line, column) = source.position(at.start);
    let mut fields = vec![("line", line.to_string()), ("column", column.to_string()), ("span", span(within(source, at)))];
    fields.extend(source.other_path(at.start).map(|name| ("file", quote(name))));
    fields
}

fn within(source: &Source, at: Span) -> Span {
    let start = source.within(at.start);
    Span::new(start, start + at.end - at.start)
}

/// The functions of a program for tools that draw it: calls, effects and contracts, broken ones included.
pub fn graph(source: &Source, program: &Program, module: &Module) -> String {
    let (summary, reader) = (effects::summarize(module), Reader::of_program(source, program));
    let numbered: Vec<_> = program.functions.iter().zip(&module.functions).enumerate().collect();
    let functions = list(&numbered, |(n, (tree, function))| {
        let found = summary.of(*n);
        let denies = list(&tree.deny, |effect| {
            let result = match Effect::parse(&effect.text).expect("the checker knows the effects of contracts") {
                effect if found.iter().any(|(reached, _)| *reached == effect) => "violated",
                effect if !summary.unclaimed(*n, effect).is_empty() => "unknown",
                _ if summary.foreign(*n).is_empty() => "verified",
                _ => "trusted",
            };
            let kept = matches!(result, "verified" | "trusted");
            let fields = vec![("effect", quote(&effect.text)), ("kept", kept.to_string()), ("result", quote(result))];
            object(&[fields, place(source, effect.span)].concat())
        });
        let effects = list(&found, |(effect, path)| {
            let steps: Vec<_> = path.iter().enumerate().collect();
            let path = list(&steps, |(at, step)| {
                let fields = vec![
                    ("function", quote(step.function)),
                    ("reason", quote(&reader.text(&effects::reason(step, at + 1 == path.len())))),
                    ("bytes", optional(step.copied.and_then(|copied| copied.bytes).as_ref(), u64::to_string)),
                ];
                object(&[fields, place(source, step.item.span)].concat())
            });
            object(&[("effect", quote(effect.name())), ("path", path)])
        });
        let mut calls: Vec<(&str, Vec<Span>)> = Vec::new();
        let mut known = HashMap::new();
        for item in function.blocks.iter().flat_map(|block| &block.instructions) {
            if let Op::Call(callee, _) = &item.op {
                let at = *known.entry(callee.as_str()).or_insert(calls.len());
                if at == calls.len() {
                    calls.push((callee, Vec::new()));
                }
                calls[at].1.push(item.span);
            }
        }
        let calls = list(&calls, |(callee, sites)| {
            object(&[("callee", quote(callee)), ("sites", list(sites, |at| object(&place(source, *at))))])
        });
        let params = list(&tree.params, |param| {
            object(&[("name", quote(&param.name)), ("type", quote(&Type::parse(&param.ty).to_string()))])
        });
        let mut fields = vec![("name", quote(&function.name))];
        fields.extend(place(source, tree.name.span));
        fields.extend([("body", span(within(source, tree.span))), ("params", params), ("result", optional(tree.result.as_ref(), |ty| quote(&Type::parse(ty).to_string())))]);
        fields.extend([("denies", denies), ("effects", effects), ("calls", calls)]);
        fields.push(("foreign", claims(&summary.foreign(*n))));
        object(&fields)
    });
    object(&[
        ("schema", quote("anvil-graph/0")),
        ("file", quote(source.path())),
        ("functions", functions),
        ("errors", errors(source, &reader.errors(effects::broken(program, &summary)))),
    ])
}

/// Entries are sorted by position, so the order of checking is not part of the schema.
pub fn facts(facts: &Facts) -> String {
    let mut types: Vec<_> = facts.types.iter().map(|(s, ty)| (s.start, s.end, ty.to_string())).collect();
    types.sort_unstable();
    let mut uses: Vec<_> = facts.uses.iter().map(|(s, d)| [s.start, s.end, d.start, d.end]).collect();
    uses.sort_unstable();
    object(&[
        ("schema", quote("anvil-types/0")),
        ("types", list(&types, |(start, end, ty)| format!("[{start},{end},{}]", quote(ty)))),
        ("uses", list(&uses, |[a, b, c, d]| format!("[{a},{b},{c},{d}]"))),
    ])
}

pub fn module(module: &Module, source: &Source) -> String {
    let named = |slots: &[Slot]| {
        list(slots, |s| object(&[("name", quote(&s.name)), ("type", quote(&s.ty.to_string()))]))
    };
    let structs = list(&module.structs, |s| object(&[("name", quote(&s.name)), ("fields", named(&s.fields))]));
    let functions = list(&module.functions, |f| {
        object(&[
            ("name", quote(&f.name)),
            ("test", f.test.to_string()), ("params", f.params.to_string()),
            ("takes", list(&f.takes, bool::to_string)),
            ("lends", list(&f.lends, bool::to_string)),
            ("result", result_type(&f.result)),
            ("span", span(f.span)),
            ("slots", named(&f.slots)),
            ("blocks", list(&f.blocks, ir_block)),
        ])
    });
    let externs = list(&module.externs, |e| {
        object(&[
            ("name", quote(&e.name)),
            ("header", quote(&e.header)),
            ("params", list(&e.params, |ty| quote(&ty.to_string()))),
            ("result", result_type(&e.result)),
            ("lends", list(&e.lends, bool::to_string)),
            ("assumes", list(&e.assumes, |effect| quote(effect.name()))),
            ("span", span(e.span)),
        ])
    });
    let mut fields = vec![("schema", quote("anvil-ir/0"))];
    fields.extend(parts(source));
    fields.extend([("externs", externs), ("structs", structs), ("functions", functions)]);
    object(&fields)
}

pub fn effects(module: &Module, source: &Source) -> String {
    let summary = effects::summarize(module);
    let numbered: Vec<_> = module.functions.iter().enumerate().collect();
    let functions = list(&numbered, |(n, function)| {
        let effects = list(&summary.of(*n), |(effect, path)| {
            let path = list(path, |step| {
                let callee = if let Op::Call(name, _) | Op::Foreign(name, _) = &step.item.op { quote(name) } else { "null".into() };
                object(&[
                    ("function", quote(step.function)),
                    ("op", quote(step.item.op.name())),
                    ("callee", callee),
                    ("bytes", optional(step.copied.and_then(|copied| copied.bytes).as_ref(), u64::to_string)),
                    ("span", span(step.item.span)),
                ])
            });
            object(&[("effect", quote(effect.name())), ("path", path)])
        });
        object(&[("name", quote(&function.name)), ("effects", effects), ("foreign", claims(&summary.foreign(*n)))])
    });
    let mut fields = vec![("schema", quote("anvil-effects/0"))];
    fields.extend(parts(source));
    fields.push(("functions", functions));
    object(&fields)
}

pub fn c(code: &str) -> String {
    object(&[("schema", quote("anvil-c/0")), ("code", quote(code))])
}

fn result_type(ty: &Type) -> String {
    if *ty == Type::Unit { "null".into() } else { quote(&ty.to_string()) }
}

fn ir_block(block: &ir::Block) -> String {
    let instructions = list(&block.instructions, |item| {
        let imm = match &item.op {
            Op::Const(Constant::I64(value)) => value.to_string(),
            Op::Const(Constant::F64(bits)) => quote(&hexadecimal(*bits)),
            Op::Const(Constant::Bool(value)) => value.to_string(),
            Op::Const(Constant::Str(value)) => quote(value),
            Op::Load(slot) | Op::Store(slot, _) | Op::Address(slot) | Op::Take(slot) | Op::Free(slot) => slot.to_string(),
            Op::Part(_, number) | Op::Put(_, number, _) | Op::Get(_, number) | Op::Empty(_, number) | Op::Standard(_, number)
            | Op::OpenFile(_, _, number) => number.to_string(),
            Op::Call(name, _) | Op::Foreign(name, _) => quote(name),
            Op::Expect(_, Some((op, ..))) => quote(op.name()),
            _ => "null".into(),
        };
        object(&[
            ("op", quote(item.op.name())),
            ("type", optional(item.result.as_ref(), |(_, ty)| quote(&ty.to_string()))),
            ("dst", optional(item.result.as_ref(), |(register, _)| register.to_string())),
            ("args", list(&item.op.args(), usize::to_string)),
            ("imm", imm),
            ("span", span(item.span)),
            ("effects", list(item.op.effects(), |effect| quote(effect))),
        ])
    });
    object(&[("instructions", instructions), ("terminator", terminator(&block.terminator))])
}

fn terminator(end: &Terminator) -> String {
    object(&[
        ("kind", quote(end.name())),
        ("args", list(&end.args(), usize::to_string)),
        ("targets", list(&end.targets(), usize::to_string)),
        ("span", span(end.span)),
    ])
}

fn quote(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            '\0'..='\u{1f}' => write!(out, "\\u{:04x}", c as u32).expect("writing to a string"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn object(fields: &[(&str, String)]) -> String {
    let body: Vec<_> = fields.iter().map(|(key, value)| format!("\"{key}\":{value}")).collect();
    format!("{{{}}}", body.join(","))
}

fn list<T>(items: &[T], convert: impl Fn(&T) -> String) -> String {
    format!("[{}]", items.iter().map(convert).collect::<Vec<_>>().join(","))
}

fn optional<T>(item: Option<&T>, convert: impl Fn(&T) -> String) -> String {
    item.map_or_else(|| "null".into(), convert)
}

fn span(span: Span) -> String {
    format!("[{},{}]", span.start, span.end)
}

fn node(kind: &str, at: Span, fields: &[(&str, String)]) -> String {
    let mut all = vec![("kind", quote(kind)), ("span", span(at))];
    all.extend(fields.iter().cloned());
    object(&all)
}

fn ty(written: &TypeNode) -> String {
    match written {
        TypeNode::Named(name) => node("Type", name.span, &[("name", quote(&name.text))]),
        TypeNode::Array { span, length, element } => {
            node("ArrayType", *span, &[("length", length.map_or("null".into(), |length| length.to_string())), ("element", ty(element))])
        }
    }
}

fn named(name: &Name) -> [(&'static str, String); 2] {
    [("name", quote(&name.text)), ("name_span", span(name.span))]
}

fn param(p: &Param) -> String {
    node("Param", p.span, &[("name", quote(&p.name)), ("mutable", p.mutable.to_string()), ("taken", p.taken.to_string()), ("type", ty(&p.ty))])
}

fn import(i: &Import) -> String {
    let names = list(&i.names, |imported| {
        let [name, name_span] = named(&imported.name);
        let alias = imported.alias.as_ref();
        let (text, at) = (optional(alias, |alias| quote(&alias.text)), optional(alias, |alias| span(alias.span)));
        node("Imported", imported.span, &[name, name_span, ("alias", text), ("alias_span", at)])
    });
    node("Import", i.span, &[("names", names), ("path", quote(&i.path)), ("path_span", span(i.path_span))])
}

fn structure(s: &Struct) -> String {
    let [name, name_span] = named(&s.name);
    node("Struct", s.span, &[("public", s.public.to_string()), name, name_span, ("fields", list(&s.fields, param))])
}

fn enumeration(e: &Enum) -> String {
    let [name, name_span] = named(&e.name);
    let cases = list(&e.cases, |case| node("Case", case.span, &[("name", quote(&case.name.text)), ("fields", list(&case.fields, param))]));
    node("Enum", e.span, &[("public", e.public.to_string()), name, name_span, ("cases", cases)])
}

fn effect(effect: &Name) -> String {
    node("Effect", effect.span, &[("name", quote(&effect.text))])
}

/// C functions with what the program claims about them.
fn claims(externs: &[&ir::Extern]) -> String {
    list(externs, |e| object(&[("name", quote(&e.name)), ("assumes", list(&e.assumes, |effect| quote(effect.name())))]))
}

fn foreign(e: &Extern) -> String {
    let [name, name_span] = named(&e.name);
    let result = optional(e.result.as_ref(), ty);
    let assume = list(&e.assume, effect);
    let header = quote(&e.header);
    let params = list(&e.params, param);
    node("Extern", e.span, &[("assume", assume), ("header", header), name, name_span, ("params", params), ("result", result)])
}

fn function(f: &Function) -> String {
    let [name, name_span] = named(&f.name);
    let params = list(&f.params, param);
    let result = optional(f.result.as_ref(), ty);
    let body = block(&f.body);
    let deny = list(&f.deny, effect);
    node("Function", f.span, &[("test", f.test.to_string()), ("deny", deny), ("public", f.public.to_string()), name, name_span, ("params", params), ("result", result), ("body", body)])
}

fn block(b: &Block) -> String {
    node("Block", b.span, &[("statements", list(&b.statements, statement))])
}

fn statement(s: &Stmt) -> String {
    let (kind, fields) = match &s.kind {
        StmtKind::Let { name, mutable, ty: annotation, value } => {
            let [text, at] = named(name);
            let annotation = optional(annotation.as_ref(), ty);
            let mutable = mutable.to_string();
            ("Let", vec![text, at, ("mutable", mutable), ("type", annotation), ("value", expr(value))])
        }
        StmtKind::Assign { name, value } => {
            let [text, at] = named(name);
            ("Assign", vec![text, at, ("value", expr(value))])
        }
        StmtKind::AssignPlace { place, value } => {
            ("AssignPlace", vec![("place", expr(place)), ("value", expr(value))])
        }
        StmtKind::Print(value) => ("Print", vec![("value", expr(value))]),
        StmtKind::Call(call) => ("CallStatement", vec![("call", expr(call))]),
        StmtKind::If { condition, then, otherwise } => {
            let otherwise = optional(otherwise.as_ref(), block);
            let condition = expr(condition);
            ("If", vec![("condition", condition), ("then", block(then)), ("otherwise", otherwise)])
        }
        StmtKind::While { condition, body } => {
            ("While", vec![("condition", expr(condition)), ("body", block(body))])
        }
        StmtKind::Match { value, arms, otherwise } => {
            let arms = list(arms, |arm| {
                let [name, at] = named(&arm.name);
                let parts = list(&arm.parts, |part| node("Part", part.span, &[("name", quote(&part.text))]));
                node("Arm", arm.span, &[name, at, ("parts", parts), ("body", block(&arm.body))])
            });
            ("Match", vec![("value", expr(value)), ("arms", arms), ("otherwise", optional(otherwise.as_ref(), block))])
        }
        StmtKind::Return(value) => ("Return", vec![("value", optional(value.as_ref(), expr))]),
    };
    node(kind, s.span, &fields)
}

fn expr(e: &Expr) -> String {
    let (kind, fields) = match &e.kind {
        ExprKind::Int(value) => ("Int", vec![("value", value.to_string())]),
        ExprKind::Float(bits) => ("Float", vec![("value", quote(&hexadecimal(*bits)))]),
        ExprKind::Bool(value) => ("Bool", vec![("value", value.to_string())]),
        ExprKind::Str(value) => ("Str", vec![("value", quote(value))]),
        ExprKind::Name(name) => ("Name", vec![("name", quote(name))]),
        ExprKind::Unary { op, operand } => {
            ("Unary", vec![("op", quote(op)), ("operand", expr(operand))])
        }
        ExprKind::Binary { op, left, right } => {
            ("Binary", vec![("op", quote(op)), ("left", expr(left)), ("right", expr(right))])
        }
        ExprKind::Call { name, args } => {
            let [text, at] = named(name);
            ("Call", vec![text, at, ("args", list(args, expr))])
        }
        ExprKind::Make { name, case, fields } => {
            let [text, at] = named(name);
            let case_name = optional(case.as_ref(), |case| quote(&case.text));
            let case_span = optional(case.as_ref(), |case| span(case.span));
            let fields = list(fields, |init| {
                let [text, at] = named(&init.name);
                node("Init", init.span, &[text, at, ("value", expr(&init.value))])
            });
            ("Make", vec![text, at, ("case", case_name), ("case_span", case_span), ("fields", fields)])
        }
        ExprKind::Array(items) => ("Array", vec![("items", list(items, expr))]),
        ExprKind::Lend(place) => ("Lend", vec![("place", expr(place))]),
        ExprKind::Move(place) => ("Move", vec![("place", expr(place))]),
        ExprKind::New { length, value } => {
            ("New", vec![("length", optional(length.as_deref(), expr)), ("value", expr(value))])
        }
        ExprKind::Fill { length, value } => ("Fill", vec![("length", length.to_string()), ("value", expr(value))]),
        ExprKind::Index { base, index } => ("Index", vec![("base", expr(base)), ("index", expr(index))]),
        ExprKind::Field { base, name, .. } => {
            let [text, at] = named(name);
            ("Field", vec![("base", expr(base)), text, at])
        }
    };
    node(kind, e.span, &fields)
}
