//! Name resolution, type checking, mutability and return paths, mirroring
//! compiler/checker.py. The order of checks is part of the contract, because
//! only the first error is reported.

use std::collections::HashMap;

use crate::ast::{Block, Expr, ExprKind, Function, Name, Program, Stmt, StmtKind};
use crate::source::{Diagnostic, Span};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Type {
    I64,
    Bool,
    Str,
    /// The result of a function that returns nothing. It has no name in source.
    Unit,
}

impl Type {
    pub fn name(self) -> &'static str {
        match self {
            Type::I64 => "i64",
            Type::Bool => "bool",
            Type::Str => "str",
            Type::Unit => "unit",
        }
    }

    fn parse(name: &str) -> Option<Type> {
        [Type::I64, Type::Bool, Type::Str].into_iter().find(|ty| ty.name() == name)
    }

    /// A type written in a program that was accepted.
    pub(crate) fn named(name: &str) -> Type {
        Type::parse(name).expect("the checker accepts only known types")
    }

    fn resolve(name: &Name) -> Checked<Type> {
        Type::parse(&name.text).ok_or_else(|| {
            let message = format!("unknown type {}, expected i64, bool or str", name.text);
            Diagnostic::new("E0205", name.span, message)
        })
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

type Checked<T> = Result<T, Box<Diagnostic>>;

fn fail<T>(code: &'static str, span: Span, message: impl Into<String>) -> Checked<T> {
    Err(Diagnostic::new(code, span, message))
}

fn mismatch<T>(span: Span, expected: Type, found: Type) -> Checked<T> {
    fail("E0300", span, format!("expected {}, found {}", expected.name(), found.name()))
}

/// Check a parsed program and stop at the first error.
pub fn check(program: &Program) -> Checked<Facts> {
    let mut functions: HashMap<&str, &Function> = HashMap::new();
    for function in &program.functions {
        let name = &function.name;
        if let Some(earlier) = functions.insert(&name.text, function) {
            return Err(Diagnostic::new("E0203", name.span, format!("duplicate function {}", name.text))
                .note(earlier.name.span, "first defined here"));
        }
    }
    let Some(main) = functions.get("main") else {
        let end = program.span.end;
        return fail("E0204", Span::new(end, end), "expected a function named main");
    };
    if !main.params.is_empty() || main.result.is_some() {
        return fail("E0204", main.name.span, "main takes no parameters and returns nothing");
    }
    // Signatures first, so calls may refer to functions defined later.
    let mut signatures = HashMap::new();
    for function in &program.functions {
        let params = function.params.iter().map(|p| Type::resolve(&p.ty)).collect::<Checked<Vec<_>>>()?;
        let result = function.result.as_ref().map_or(Ok(Type::Unit), Type::resolve)?;
        let name = &function.name;
        signatures.insert(name.text.as_str(), Signature { name, params, result });
    }
    let mut facts = Facts::default();
    for function in &program.functions {
        let signature = &signatures[function.name.text.as_str()];
        Checker { signatures: &signatures, signature, scopes: Vec::new(), facts: &mut facts }
            .function(function)?;
    }
    Ok(facts)
}

struct Signature<'a> {
    name: &'a Name,
    params: Vec<Type>,
    result: Type,
}

#[derive(Clone, Copy)]
struct Binding {
    ty: Type,
    mutable: bool,
    span: Span,
}

/// Checks one function body.
struct Checker<'a, 'f> {
    signatures: &'f HashMap<&'a str, Signature<'a>>,
    signature: &'f Signature<'a>,
    scopes: Vec<HashMap<&'a str, Binding>>,
    facts: &'f mut Facts,
}

impl<'a> Checker<'a, '_> {
    fn function(&mut self, function: &'a Function) -> Checked<()> {
        self.scopes.push(HashMap::new());
        for (param, &ty) in function.params.iter().zip(&self.signature.params) {
            self.declare(&param.name, Binding { ty, mutable: false, span: param.name_span() })?;
        }
        let result = self.signature.result;
        if !self.block(&function.body)? && result != Type::Unit {
            let Name { text, span } = &function.name;
            return fail("E0303", *span, format!("{text} can finish without returning {}", result.name()));
        }
        Ok(())
    }

    fn lookup(&self, name: &str) -> Option<Binding> {
        self.scopes.iter().rev().find_map(|scope| scope.get(name).copied())
    }

    fn declare(&mut self, name: &'a str, binding: Binding) -> Checked<()> {
        if let Some(earlier) = self.lookup(name) {
            return Err(Diagnostic::new("E0201", binding.span, format!("duplicate binding {name}"))
                .note(earlier.span, "first bound here"));
        }
        self.scopes.last_mut().expect("a function has a scope").insert(name, binding);
        Ok(())
    }

    fn resolve(&mut self, name: &str, span: Span) -> Checked<Binding> {
        let Some(binding) = self.lookup(name) else {
            return fail("E0200", span, format!("unknown binding {name}"));
        };
        self.facts.uses.insert(span, binding.span);
        Ok(binding)
    }

    /// Check an expression against a known type.
    fn require(&mut self, node: &Expr, expected: Type) -> Checked<()> {
        let found = self.expression(node)?;
        if found == expected { Ok(()) } else { mismatch(node.span, expected, found) }
    }

    /// Check an expression that has to produce something.
    fn value(&mut self, node: &Expr) -> Checked<Type> {
        match self.expression(node)? {
            Type::Unit => fail("E0300", node.span, "expected a value, found unit"),
            ty => Ok(ty),
        }
    }

    /// Return whether every path through the block returns.
    fn block(&mut self, block: &'a Block) -> Checked<bool> {
        self.scopes.push(HashMap::new());
        let mut returned = false;
        for statement in &block.statements {
            if returned {
                return fail("E0304", statement.span, "unreachable statement");
            }
            returned = self.statement(statement)?;
        }
        self.scopes.pop();
        Ok(returned)
    }

    fn statement(&mut self, node: &'a Stmt) -> Checked<bool> {
        match &node.kind {
            StmtKind::Let { name, mutable, ty, value } => {
                let ty = match ty {
                    Some(annotation) => {
                        let ty = Type::resolve(annotation)?;
                        self.require(value, ty)?;
                        ty
                    }
                    None => self.value(value)?,
                };
                self.declare(&name.text, Binding { ty, mutable: *mutable, span: name.span })?;
            }
            StmtKind::Assign { name: Name { text, span }, value } => {
                let binding = self.resolve(text, *span)?;
                if !binding.mutable {
                    let message = format!("cannot assign to immutable binding {text}");
                    return Err(Diagnostic::new("E0302", *span, message)
                        .note(binding.span, "declare it with let mut to allow assignment"));
                }
                self.require(value, binding.ty)?;
            }
            StmtKind::Print(value) => {
                self.value(value)?;
            }
            StmtKind::Call(call) => {
                self.expression(call)?;
            }
            StmtKind::If { condition, then, otherwise } => {
                self.require(condition, Type::Bool)?;
                let then = self.block(then)?;
                return Ok(match otherwise {
                    Some(otherwise) => self.block(otherwise)? && then,
                    None => false,
                });
            }
            StmtKind::While { condition, body } => {
                self.require(condition, Type::Bool)?;
                self.block(body)?;
            }
            StmtKind::Return(value) => {
                match (value, self.signature.result) {
                    (None, Type::Unit) => {}
                    (None, result) => {
                        return fail("E0300", node.span, format!("expected a {} return value", result.name()));
                    }
                    (Some(value), Type::Unit) => {
                        let message = format!("{} does not return a value", self.signature.name.text);
                        return fail("E0300", value.span, message);
                    }
                    (Some(value), result) => self.require(value, result)?,
                }
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn expression(&mut self, node: &Expr) -> Checked<Type> {
        let ty = self.infer(node)?;
        self.facts.types.insert(node.span, ty);
        Ok(ty)
    }

    fn infer(&mut self, node: &Expr) -> Checked<Type> {
        Ok(match &node.kind {
            ExprKind::Int(_) => Type::I64,
            ExprKind::Bool(_) => Type::Bool,
            ExprKind::Str(_) => Type::Str,
            ExprKind::Name(name) => self.resolve(name, node.span)?.ty,
            ExprKind::Unary { op, operand } => {
                let ty = if *op == "-" { Type::I64 } else { Type::Bool };
                self.require(operand, ty)?;
                ty
            }
            ExprKind::Binary { op: op @ ("==" | "!="), left, right } => {
                let ty = self.expression(left)?;
                if !matches!(ty, Type::I64 | Type::Bool) {
                    return fail("E0300", left.span, format!("{op} compares i64 or bool, found {}", ty.name()));
                }
                self.require(right, ty)?;
                Type::Bool
            }
            ExprKind::Binary { op, left, right } => {
                let operand = if matches!(*op, "&&" | "||") { Type::Bool } else { Type::I64 };
                self.require(left, operand)?;
                self.require(right, operand)?;
                if matches!(*op, "+" | "-" | "*" | "/" | "%") { Type::I64 } else { Type::Bool }
            }
            ExprKind::Call { name, args } => self.call(name, args)?,
        })
    }

    fn call(&mut self, name: &Name, args: &[Expr]) -> Checked<Type> {
        let signatures = self.signatures;
        let Some(callee) = signatures.get(name.text.as_str()) else {
            return fail("E0202", name.span, format!("unknown function {}", name.text));
        };
        let (wanted, found) = (callee.params.len(), args.len());
        if wanted != found {
            let message = format!("{} takes {wanted} arguments, found {found}", name.text);
            return Err(Diagnostic::new("E0301", name.span, message).note(callee.name.span, "defined here"));
        }
        for (arg, &ty) in args.iter().zip(&callee.params) {
            self.require(arg, ty)?;
        }
        Ok(callee.result)
    }
}
