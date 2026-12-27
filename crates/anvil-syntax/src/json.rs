//! JSON output for the anvil-ast/0 and anvil-diagnostic/0 schemas.

use std::fmt::Write;

use crate::ast::{Block, Expr, ExprKind, Function, Name, Program, Stmt, StmtKind};
use crate::source::{position, Diagnostic, Span};

pub fn program(program: &Program) -> String {
    let functions = list(&program.functions, function);
    node("Program", program.span, &[("schema", quote("anvil-ast/0")), ("functions", functions)])
}

pub fn diagnostic(file: &str, text: &str, error: &Diagnostic) -> String {
    let (line, column) = position(text, error.span.start);
    object(&[
        ("schema", quote("anvil-diagnostic/0")),
        ("severity", quote("error")),
        ("code", quote(error.code)),
        ("file", quote(file)),
        ("message", quote(&error.message)),
        ("line", line.to_string()),
        ("column", column.to_string()),
        ("span", span(error.span)),
        ("notes", "[]".into()),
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

fn ty(name: &Name) -> String {
    node("Type", name.span, &[("name", quote(&name.text))])
}

fn named(name: &Name) -> [(&'static str, String); 2] {
    [("name", quote(&name.text)), ("name_span", span(name.span))]
}

fn function(f: &Function) -> String {
    let [name, name_span] = named(&f.name);
    let params = list(&f.params, |p| {
        node("Param", p.span, &[("name", quote(&p.name)), ("type", ty(&p.ty))])
    });
    let result = optional(f.result.as_ref(), ty);
    let body = block(&f.body);
    node("Function", f.span, &[name, name_span, ("params", params), ("result", result), ("body", body)])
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
        StmtKind::Return(value) => ("Return", vec![("value", optional(value.as_ref(), expr))]),
    };
    node(kind, s.span, &fields)
}

fn expr(e: &Expr) -> String {
    let (kind, fields) = match &e.kind {
        ExprKind::Int(value) => ("Int", vec![("value", value.to_string())]),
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
    };
    node(kind, e.span, &fields)
}
