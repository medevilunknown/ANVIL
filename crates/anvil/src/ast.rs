//! Abstract syntax tree. Shapes and names match the anvil-ast/0 schema.

use crate::source::{Diagnostic, Span};

#[derive(Debug, PartialEq, Eq)]
pub struct Name {
    pub text: String,
    pub span: Span,
}

/// A type as written.
#[derive(Debug, PartialEq, Eq)]
pub enum TypeNode {
    Named(Name),
    /// Without a length, it can have any.
    Array { span: Span, length: Option<u32>, element: Box<TypeNode> },
}

impl TypeNode {
    pub fn span(&self) -> Span {
        match self {
            TypeNode::Named(name) => name.span,
            TypeNode::Array { span, .. } => *span,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Expr {
    pub span: Span,
    pub kind: ExprKind,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ExprKind {
    Int(i64),
    /// The bits of an f64.
    Float(u64),
    Bool(bool),
    Str(String),
    Name(String),
    Unary { op: &'static str, operand: Box<Expr> },
    Binary { op: &'static str, left: Box<Expr>, right: Box<Expr> },
    Call { name: Name, args: Vec<Expr> },
    /// A new structure, or a value of a case with fields, as in Found.at(place: 1).
    /// The case is in a box, because its size counts for every expression, and so for the stack of the parser.
    Make { name: Name, case: Option<Box<Name>>, fields: Vec<Init> },
    Array(Vec<Expr>),
    /// An array with length copies of one value.
    Fill { length: u32, value: Box<Expr> },
    Index { base: Box<Expr>, index: Box<Expr> },
    /// The owner is what the base means if it is a name and no variable has it, as in State.start.
    Field { base: Box<Expr>, name: Name, owner: Option<String> },
    /// An argument that the called function can change. The place is a Name, or an Index or Field that starts at one.
    Lend(Box<Expr>),
    /// An array that its owner gives away for good. The place is as in Lend, and only a Name is allowed.
    Move(Box<Expr>),
    /// An array of any length: length copies of a value, or without a length a copy of the array that is the value.
    New { length: Option<Box<Expr>>, value: Box<Expr> },
}

impl Expr {
    /// The expressions directly inside this one.
    pub fn children(&self) -> Vec<&Expr> {
        match &self.kind {
            ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) | ExprKind::Str(_) | ExprKind::Name(_) => Vec::new(),
            ExprKind::Unary { operand: part, .. }
            | ExprKind::Fill { value: part, .. }
            | ExprKind::Field { base: part, .. }
            | ExprKind::New { length: None, value: part }
            | ExprKind::Lend(part)
            | ExprKind::Move(part) => vec![part],
            ExprKind::New { length: Some(length), value } => vec![length, value],
            ExprKind::Binary { left, right, .. } => vec![left, right],
            ExprKind::Index { base, index } => vec![base, index],
            ExprKind::Call { args: parts, .. } | ExprKind::Array(parts) => parts.iter().collect(),
            ExprKind::Make { fields, .. } => fields.iter().map(|init| &init.value).collect(),
        }
    }

    /// The Name that a place starts at, or None if the expression is not a place.
    pub fn root(&self) -> Option<&Expr> {
        let mut node = if let ExprKind::Lend(place) | ExprKind::Move(place) = &self.kind { place } else { self };
        while let ExprKind::Index { base, .. } | ExprKind::Field { base, .. } = &node.kind {
            node = base;
        }
        matches!(node.kind, ExprKind::Name(_)).then_some(node)
    }
}

/// The value for one field of a new structure.
#[derive(Debug, PartialEq, Eq)]
pub struct Init {
    pub span: Span,
    pub name: Name,
    pub value: Expr,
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
    Let { name: Name, mutable: bool, ty: Option<TypeNode>, value: Expr },
    Assign { name: Name, value: Expr },
    /// To a part of a value. The place is an Index or Field that starts at a Name.
    AssignPlace { place: Expr, value: Expr },
    Print(Expr),
    Call(Expr),
    /// An else-if is a block holding one If.
    If { condition: Expr, then: Block, otherwise: Option<Block> },
    While { condition: Expr, body: Block },
    Match { value: Expr, arms: Vec<Arm>, otherwise: Option<Block> },
    Return(Option<Expr>),
}

/// What a match does in one case.
#[derive(Debug, PartialEq, Eq)]
pub struct Arm {
    pub span: Span,
    pub name: Name,
    /// The fields of the case, which are variables in the body.
    pub parts: Vec<Name>,
    pub body: Block,
}

/// A parameter, or a field of a structure or a case.
#[derive(Debug, PartialEq, Eq)]
pub struct Param {
    pub span: Span,
    pub name: String,
    /// The caller lends a variable. Never for a field.
    pub mutable: bool,
    /// The caller gives an array away. Never for a field.
    pub taken: bool,
    pub ty: TypeNode,
}

impl Param {
    /// The declaring span. The node itself also covers the type.
    pub fn name_span(&self) -> Span {
        Span::new(self.span.start, self.span.start + self.name.len())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Import {
    pub span: Span,
    pub names: Vec<Imported>,
    /// From the folder of the first file.
    pub path: String,
    pub path_span: Span,
}

/// One name of an import. With an alias, this file has another name for it.
#[derive(Debug, PartialEq, Eq)]
pub struct Imported {
    pub span: Span,
    pub name: Name,
    pub alias: Option<Name>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Struct {
    pub span: Span,
    /// Other files can import it.
    pub public: bool,
    pub name: Name,
    pub fields: Vec<Param>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Enum {
    pub span: Span,
    /// Other files can import it.
    pub public: bool,
    pub name: Name,
    pub cases: Vec<Case>,
}

impl Enum {
    /// Whether a case has fields. Its values are like structures then, and numbers otherwise.
    pub fn is_composite(&self) -> bool {
        self.cases.iter().any(|case| !case.fields.is_empty())
    }
}

/// One case of an enumeration.
#[derive(Debug, PartialEq, Eq)]
pub struct Case {
    pub span: Span,
    pub name: Name,
    pub fields: Vec<Param>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Function {
    pub span: Span,
    /// The command `test` runs it, and nothing else can call it.
    pub test: bool,
    /// The effects its contract rules out.
    pub deny: Vec<Name>,
    /// Other files can import it.
    pub public: bool,
    pub name: Name,
    pub params: Vec<Param>,
    pub result: Option<TypeNode>,
    pub body: Block,
}

/// A C function, declared by the header with that name.
#[derive(Debug, PartialEq, Eq)]
pub struct Extern {
    pub span: Span,
    /// The effects that the program claims it does not have.
    pub assume: Vec<Name>,
    pub header: String,
    pub name: Name,
    pub params: Vec<Param>,
    pub result: Option<TypeNode>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Program {
    pub span: Span,
    pub imports: Vec<Import>,
    pub externs: Vec<Extern>,
    pub structs: Vec<Struct>,
    pub enums: Vec<Enum>,
    pub functions: Vec<Function>,
    /// What `modules::resolve` found wrong with the imports.
    pub problems: Vec<Diagnostic>,
    /// The names of which it reported something.
    pub unknown: Vec<String>,
    /// Whether it is fine without a main function.
    pub library: bool,
}
