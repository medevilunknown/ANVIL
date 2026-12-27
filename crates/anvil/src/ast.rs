//! Abstract syntax tree. Shapes and names match the anvil-ast/0 schema.

use crate::source::Span;

#[derive(Debug, PartialEq, Eq)]
pub struct Name {
    pub text: String,
    pub span: Span,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Expr {
    pub span: Span,
    pub kind: ExprKind,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ExprKind {
    Int(i64),
    Bool(bool),
    Str(String),
    Name(String),
    Unary { op: &'static str, operand: Box<Expr> },
    Binary { op: &'static str, left: Box<Expr>, right: Box<Expr> },
    Call { name: Name, args: Vec<Expr> },
}

#[derive(Debug, PartialEq, Eq)]
pub struct Block {
    pub span: Span,
    pub statements: Vec<Stmt>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Stmt {
    pub span: Span,
    pub kind: StmtKind,
}

#[derive(Debug, PartialEq, Eq)]
pub enum StmtKind {
    Let { name: Name, mutable: bool, ty: Option<Name>, value: Expr },
    Assign { name: Name, value: Expr },
    Print(Expr),
    Call(Expr),
    /// An else-if is a block holding one If.
    If { condition: Expr, then: Block, otherwise: Option<Block> },
    While { condition: Expr, body: Block },
    Return(Option<Expr>),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Param {
    pub span: Span,
    pub name: String,
    pub ty: Name,
}

impl Param {
    /// The declaring span. The node itself also covers the type.
    pub fn name_span(&self) -> Span {
        Span::new(self.span.start, self.span.start + self.name.len())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Function {
    pub span: Span,
    /// The effects its contract rules out.
    pub deny: Vec<Name>,
    pub name: Name,
    pub params: Vec<Param>,
    pub result: Option<Name>,
    pub body: Block,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Program {
    pub span: Span,
    pub functions: Vec<Function>,
}
