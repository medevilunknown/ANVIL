//! Typed intermediate representation, mirroring compiler/ir.py.
//!
//! A function is a control flow graph. A slot holds a named binding and may be
//! stored many times. A register is assigned once. Every instruction keeps the
//! span of the source it came from. Arrays and structures live only in
//! slots. A register refers to one, or to a part of one.

use std::collections::{HashMap, HashSet};
use std::fmt;

use crate::effects::Effect;
use crate::layout::{hexadecimal, owned_by, owned_parts, Owned, Type};
use crate::ownership;
use crate::source::{Source, Span};

/// Indexes into a function's registers, slots and blocks.
/// The name of a slot for a value that has none in the source.
pub const UNNAMED: &str = "[]";

pub type Register = usize;
pub type SlotId = usize;
pub type BlockId = usize;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Constant {
    I64(i64),
    /// The bits of an f64.
    F64(u64),
    Bool(bool),
    Str(String),
}

impl Constant {
    pub fn ty(&self) -> Type {
        match self {
            Constant::I64(_) => Type::I64,
            Constant::F64(_) => Type::F64,
            Constant::Bool(_) => Type::Bool,
            Constant::Str(_) => Type::Str,
        }
    }
}

/// As in the text dump. Strings are JSON in plain ASCII.
impl fmt::Display for Constant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Constant::I64(value) => return write!(f, "{value}"),
            Constant::F64(bits) => return f.write_str(&hexadecimal(*bits)),
            Constant::Bool(value) => return write!(f, "{value}"),
            Constant::Str(value) => value,
        };
        f.write_str("\"")?;
        for c in text.chars() {
            match c {
                '"' | '\\' => write!(f, "\\{c}")?,
                '\n' => f.write_str("\\n")?,
                '\r' => f.write_str("\\r")?,
                '\t' => f.write_str("\\t")?,
                '\u{8}' => f.write_str("\\b")?,
                '\u{c}' => f.write_str("\\f")?,
                ' '..='~' => write!(f, "{c}")?,
                _ => c.encode_utf16(&mut [0; 2]).iter().try_for_each(|unit| write!(f, "\\u{unit:04x}"))?,
            }
        }
        f.write_str("\"")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

impl BinaryOp {
    pub fn name(self) -> &'static str {
        match self {
            BinaryOp::Add => "add",
            BinaryOp::Sub => "sub",
            BinaryOp::Mul => "mul",
            BinaryOp::Div => "div",
            BinaryOp::Rem => "rem",
            BinaryOp::Lt => "lt",
            BinaryOp::Le => "le",
            BinaryOp::Gt => "gt",
            BinaryOp::Ge => "ge",
            BinaryOp::Eq => "eq",
            BinaryOp::Ne => "ne",
        }
    }

    /// As written in the source, and in C.
    pub fn symbol(self) -> &'static str {
        match self {
            BinaryOp::Add => "+",
            BinaryOp::Sub => "-",
            BinaryOp::Mul => "*",
            BinaryOp::Div => "/",
            BinaryOp::Rem => "%",
            BinaryOp::Lt => "<",
            BinaryOp::Le => "<=",
            BinaryOp::Gt => ">",
            BinaryOp::Ge => ">=",
            BinaryOp::Eq => "==",
            BinaryOp::Ne => "!=",
        }
    }

    /// Arithmetic gives an i64 and may trap. The others compare.
    pub fn is_arithmetic(self) -> bool {
        matches!(self, BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Const(Constant),
    Load(SlotId),
    Store(SlotId, Register),
    Binary(BinaryOp, Register, Register),
    Neg(Register),
    /// Add, subtract, multiply or divide two f64. It never stops the program.
    Fraction(BinaryOp, Register, Register),
    NegFraction(Register),
    /// The f64 nearest to the exact square root, and nan for a negative number.
    SquareRoot(Register),
    /// Make the nearest f64 from an i64.
    Round(Register),
    /// Make an i64 from an f64, after checking that it fits.
    Truncate(Register),
    Not(Register),
    /// Make a u8 from an i64, after checking that it fits.
    Narrow(Register),
    /// Make an i64 from a u8.
    Widen(Register),
    Print(Register),
    /// Ends the program with this status, after what was printed. Nothing after it runs.
    Stop(Register),
    /// Trap if a bool is false. If it compares two values, they come after it, for the message.
    Expect(Register, Option<(BinaryOp, Register, Register)>),
    /// Write a file that is open from the start to an empty place: standard input, output or errors by its number.
    Standard(Register, usize),
    /// Open the file with the name in an array of bytes, for reading (0) or writing (1), and write it to an empty place.
    /// If that fails, the file knows why.
    OpenFile(Register, Register, usize),
    IsOpen(Register),
    /// Why a file is not open.
    Problem(Register),
    /// Read from a file into an array of bytes from an index on. Gives how many there were, and 0 at the end.
    ReadFile(Register, Register, Register),
    /// Write the bytes of an array from an index up to another one, after what was printed.
    WriteFile(Register, Register, Register, Register),
    /// A call that gives an array or structure takes the place for it as an extra last argument.
    Call(String, Vec<Register>),
    /// Call a C function. Nothing is known about what it does.
    Foreign(String, Vec<Register>),
    /// Of the value in a slot. A parameter holds only the reference it was given.
    Address(SlotId),
    /// The place where the caller wants the result.
    Result,
    /// Of an element, after checking the index.
    Index(Register, Register),
    /// Of the element or field with a constant number.
    Part(Register, usize),
    /// The number, bool or str that a register refers to.
    Read(Register),
    Write(Register, Register),
    /// Write one value to every element. An array or structure is given by reference.
    Fill(Register, Register),
    /// Write the array or structure of the second reference to the first.
    Copy(Register, Register),
    /// Add the length to a reference to an array, for a parameter that takes any length.
    View(Register),
    /// What a view added.
    Length(Register),
    /// Refer to the bytes of a str, which never change and are never freed.
    Bytes(Register),
    /// Make an array of so many elements with one value. An array or structure is given by reference.
    New(Register, Register),
    /// Copy the array of any length that a register refers to.
    Clone(Register),
    /// Move the array of a slot to a register. Store does the opposite.
    Take(SlotId),
    /// Free the array of a slot, or every array of the structure in it. Files are closed.
    Free(SlotId),
    /// Give an array to an empty field, given by its number.
    Put(Register, usize, Register),
    /// Move the array in a field, given by its number, to a register. Then the field is empty.
    Get(Register, usize),
    /// Put an array without elements in every empty place of a field, given by its number. To free it does nothing.
    /// Fields that the case of an enumeration does not have get these.
    Empty(Register, usize),
    /// Free every array in what a register refers to, which then is empty. Files are closed.
    Drop(Register),
    /// Move a structure that owns arrays from the second reference to the first, which is empty. Then the second one is.
    Move(Register, Register),
}

impl Op {
    pub fn name(&self) -> &'static str {
        match self {
            Op::Const(_) => "const",
            Op::Load(_) => "load",
            Op::Store(..) => "store",
            Op::Binary(op, ..) => op.name(),
            Op::Neg(_) => "neg",
            Op::Fraction(BinaryOp::Add, ..) => "fadd",
            Op::Fraction(BinaryOp::Sub, ..) => "fsub",
            Op::Fraction(BinaryOp::Mul, ..) => "fmul",
            Op::Fraction(..) => "fdiv",
            Op::NegFraction(_) => "fneg",
            Op::SquareRoot(_) => "fsqrt",
            Op::Round(_) => "round",
            Op::Truncate(_) => "truncate",
            Op::Not(_) => "not",
            Op::Narrow(_) => "narrow",
            Op::Widen(_) => "widen",
            Op::Print(_) => "print",
            Op::Stop(_) => "stop",
            Op::Expect(..) => "expect",
            Op::Standard(..) => "standard",
            Op::OpenFile(..) => "open_file",
            Op::IsOpen(_) => "is_open",
            Op::Problem(_) => "problem",
            Op::ReadFile(..) => "read_file",
            Op::WriteFile(..) => "write_file",
            Op::Call(..) => "call",
            Op::Foreign(..) => "foreign",
            Op::Address(_) => "address",
            Op::Result => "result",
            Op::Index(..) => "index",
            Op::Part(..) => "part",
            Op::Read(_) => "read",
            Op::Write(..) => "write",
            Op::Fill(..) => "fill",
            Op::Copy(..) => "copy",
            Op::View(_) => "view",
            Op::Length(_) => "length",
            Op::Bytes(_) => "bytes",
            Op::New(..) => "new",
            Op::Clone(_) => "clone",
            Op::Take(_) => "take",
            Op::Free(_) => "free",
            Op::Put(..) => "put",
            Op::Get(..) => "get",
            Op::Empty(..) => "empty",
            Op::Drop(_) => "drop",
            Op::Move(..) => "move",
        }
    }

    /// Registers read, in evaluation order.
    pub fn args(&self) -> Vec<Register> {
        match self {
            Op::Const(_) | Op::Load(_) | Op::Address(_) | Op::Result | Op::Take(_) | Op::Free(_) => Vec::new(),
            Op::Store(_, arg) | Op::Neg(arg) | Op::Not(arg) | Op::Print(arg) | Op::Stop(arg) | Op::Bytes(arg) => vec![*arg],
            Op::View(arg) | Op::Length(arg) | Op::NegFraction(arg) | Op::SquareRoot(arg) | Op::Round(arg) | Op::Truncate(arg) => vec![*arg],
            Op::Drop(arg) | Op::Part(arg, _) | Op::Clone(arg) | Op::Read(arg) | Op::Narrow(arg) | Op::Widen(arg) => vec![*arg],
            Op::Binary(_, left, right) | Op::Fraction(_, left, right) => vec![*left, *right],
            Op::Index(first, second) | Op::Write(first, second) | Op::Fill(first, second) => vec![*first, *second],
            Op::Copy(first, second) | Op::Move(first, second) | Op::Put(first, _, second) => vec![*first, *second],
            Op::New(length, value) => vec![*length, *value],
            Op::Get(arg, _) | Op::Empty(arg, _) | Op::Standard(arg, _) | Op::IsOpen(arg) | Op::Problem(arg) => vec![*arg],
            Op::OpenFile(place, path, _) => vec![*place, *path],
            Op::ReadFile(file, bytes, from) => vec![*file, *bytes, *from],
            Op::WriteFile(file, bytes, from, to) => vec![*file, *bytes, *from, *to],
            Op::Expect(condition, None) => vec![*condition],
            Op::Expect(condition, Some((_, left, right))) => vec![*condition, *left, *right],
            Op::Call(_, args) | Op::Foreign(_, args) => args.clone(),
        }
    }

    /// Effects of the instruction itself. A call traps if the stack is used up.
    /// What its callee does is not included, and neither is closing a file, because it depends on the type.
    pub fn effects(&self) -> &'static [&'static str] {
        match self {
            Op::Print(_) | Op::Stop(_) | Op::Standard(..) | Op::OpenFile(..) => &["io"],
            Op::ReadFile(..) | Op::WriteFile(..) => &["io", "trap"],
            Op::Foreign(..) => &["unknown"],
            Op::Neg(_) | Op::Call(..) | Op::Index(..) | Op::Narrow(_) | Op::Truncate(_) | Op::New(..) | Op::Clone(_)
            | Op::Expect(..) => {
                &["trap"]
            }
            Op::Binary(op, ..) if op.is_arithmetic() => &["trap"],
            _ => &[],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instruction {
    pub op: Op,
    /// The register assigned and its type, if there is a result.
    pub result: Option<(Register, Type)>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    Jump(BlockId),
    Branch { condition: Register, then: BlockId, otherwise: BlockId },
    Return(Option<Register>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Terminator {
    pub end: End,
    pub span: Span,
}

impl Terminator {
    pub fn name(&self) -> &'static str {
        match self.end {
            End::Jump(_) => "jump",
            End::Branch { .. } => "branch",
            End::Return(_) => "return",
        }
    }

    pub fn args(&self) -> Vec<Register> {
        match self.end {
            End::Jump(_) => Vec::new(),
            End::Branch { condition, .. } => vec![condition],
            End::Return(value) => value.into_iter().collect(),
        }
    }

    pub fn targets(&self) -> Vec<BlockId> {
        match self.end {
            End::Jump(target) => vec![target],
            End::Branch { then, otherwise, .. } => vec![then, otherwise],
            End::Return(_) => Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub instructions: Vec<Instruction>,
    pub terminator: Terminator,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot {
    pub name: String,
    pub ty: Type,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Function {
    pub name: String,
    /// The first slots hold the arguments.
    pub params: usize,
    /// For each parameter, whether the function owns what it is given.
    pub takes: Vec<bool>,
    /// For each parameter, whether the function can change what it is given.
    pub lends: Vec<bool>,
    /// Unit if the function returns nothing.
    pub result: Type,
    pub slots: Vec<Slot>,
    pub blocks: Vec<Block>,
    pub span: Span,
    pub test: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Struct {
    pub name: String,
    pub fields: Vec<Slot>,
}

impl Function {
    /// Whether a slot is for something that it owns: an array of any length, or a structure with one.
    pub fn owns(&self, slot: SlotId, structs: &Owned) -> bool {
        !owned_parts(&self.slots[slot].ty, structs).is_empty() && (slot >= self.params || self.takes[slot])
    }
}

/// A C function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Extern {
    pub name: String,
    pub header: String,
    pub params: Vec<Type>,
    /// Unit if the function returns nothing.
    pub result: Type,
    /// For each parameter, whether C can change it.
    pub lends: Vec<bool>,
    /// The effects that the program claims it does not have.
    pub assumes: Vec<Effect>,
    /// Of the name.
    pub span: Span,
}

impl Extern {
    /// The claims as in the source, such as `no io, no copy`.
    pub fn claims(&self) -> String {
        self.assumes.iter().map(|effect| format!("no {}", effect.name())).collect::<Vec<_>>().join(", ")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Module {
    pub externs: Vec<Extern>,
    pub structs: Vec<Struct>,
    pub functions: Vec<Function>,
}

/// The names of the tests in the files of the program. Those of the library or a package run only if the first file is one of it.
pub fn tests(module: &Module, source: &Source) -> Vec<String> {
    let own = |f: &&Function| {
        let number = source.number(f.span.start);
        f.test && !source.of_library(number) && source.package(number).is_none()
    };
    module.functions.iter().filter(own).map(|f| f.name.clone()).collect()
}

/// Keep only the functions that main can reach, for the C. Others are checked before that.
/// A program for tests starts at each of them instead.
pub fn keep_used(module: &mut Module, tests: &[String]) {
    let functions: HashMap<_, _> = module.functions.iter().map(|f| (&*f.name, f)).collect();
    let mut waiting: Vec<_> = if tests.is_empty() { vec!["main"] } else { tests.iter().map(|name| &**name).collect() };
    let mut reached: HashSet<_> = waiting.iter().map(|name| (*name).to_string()).collect();
    while let Some(name) = waiting.pop() {
        for item in functions[name].blocks.iter().flat_map(|block| &block.instructions) {
            if let Op::Call(callee, _) = &item.op {
                if reached.insert(callee.clone()) {
                    waiting.push(callee);
                }
            }
        }
    }
    module.functions.retain(|f| reached.contains(&f.name));
}

/// The ways to the arrays that each structure owns.
pub fn owned(structs: &[Struct]) -> Owned {
    let types = structs.iter().map(|s| (s.name.as_str().into(), s.fields.iter().map(|field| &field.ty).collect()));
    owned_by(&types.collect())
}

/// The IR as text, for people. The source gives each line its position.
pub fn to_text(module: &Module, source: &Source) -> String {
    let mut out = Vec::new();
    for item in &module.externs {
        let Extern { name, header, params, result, .. } = item;
        let claims = if item.assumes.is_empty() { String::new() } else { format!(" assumes {}", item.claims()) };
        let params = params.iter().zip(&item.lends).map(|(ty, lent)| format!("{}{ty}", if *lent { "mut " } else { "" }));
        let params: Vec<_> = params.collect();
        out.push(format!("extern \"{header}\" fn {name}({}) -> {result}{claims}", params.join(", ")));
    }
    for Struct { name, fields } in &module.structs {
        let fields: Vec<_> = fields.iter().map(|field| format!("{}: {}", field.name, field.ty)).collect();
        out.push(format!("struct {name} {{ {} }}", fields.join(", ")));
    }
    for f in &module.functions {
        let slots: Vec<_> =
            f.slots.iter().enumerate().map(|(n, slot)| format!("${n} {}: {}", slot.name, slot.ty)).collect();
        let (params, locals) = slots.split_at(f.params);
        let marked = |(n, slot): (usize, &String)| {
            let mark = if f.takes[n] { "move " } else if f.lends[n] { "mut " } else { "" };
            format!("{mark}{slot}")
        };
        let params: Vec<_> = params.iter().enumerate().map(marked).collect();
        out.push(format!("{}fn {}({}) -> {} {{", if f.test { "test " } else { "" }, f.name, params.join(", "), f.result));
        out.extend(locals.iter().map(|slot| format!("  slot {slot}")));
        for (n, block) in f.blocks.iter().enumerate() {
            out.push(format!("  b{n}:"));
            out.extend(block.instructions.iter().map(|item| {
                let imm = match &item.op {
                    Op::Const(value) => value.to_string(),
                    Op::Load(slot) | Op::Store(slot, _) | Op::Address(slot) | Op::Take(slot) | Op::Free(slot) => format!("${slot}"),
                    Op::Call(name, _) | Op::Foreign(name, _) => name.clone(),
                    Op::Expect(_, Some((op, ..))) => op.name().into(),
                    Op::Part(_, number) | Op::Put(_, number, _) | Op::Get(_, number) | Op::Empty(_, number)
                    | Op::Standard(_, number) | Op::OpenFile(_, _, number) => {
                        number.to_string()
                    }
                    _ => String::new(),
                };
                let result = item.result.as_ref().map_or(String::new(), |(r, ty)| format!("%{r}: {ty} = "));
                let body = result + &words(&[item.op.name(), &imm, &registers(&item.op.args()).join(", ")]);
                text_line(&body, item.span, item.op.effects(), source)
            }));
            let end = &block.terminator;
            let mut operands = registers(&end.args());
            operands.extend(end.targets().iter().map(|target| format!("b{target}")));
            out.push(text_line(&words(&[end.name(), &operands.join(", ")]), end.span, &[], source));
        }
        out.push("}".into());
    }
    out.join("\n")
}

fn registers(args: &[Register]) -> Vec<String> {
    args.iter().map(|arg| format!("%{arg}")).collect()
}

fn words(parts: &[&str]) -> String {
    parts.iter().filter(|part| !part.is_empty()).copied().collect::<Vec<_>>().join(" ")
}

fn text_line(body: &str, span: Span, effects: &[&str], source: &Source) -> String {
    let at = source.at(span.start);
    let effects = if effects.is_empty() { String::new() } else { format!(" effects: {}", effects.join(", ")) };
    format!("    {body:<36} ; {at}{effects}")
}

/// Check a module before use. An error describes a compiler bug, never a
/// mistake in the source program.
pub fn validate(module: &Module) -> Result<(), String> {
    let mut functions = HashMap::new();
    let owned = owned(&module.structs);
    for function in &module.functions {
        if functions.insert(function.name.as_str(), function).is_some() {
            return Err(format!("{} is defined twice", function.name));
        }
        if function.params > function.slots.len() {
            return Err(format!("{} has {} parameters but fewer slots", function.name, function.params));
        }
        let wrong = |(slot, taken): (&Slot, &bool)| *taken && owned_parts(&slot.ty, &owned).is_empty();
        if function.takes.len() != function.params || function.slots.iter().zip(&function.takes).any(wrong) {
            return Err(format!("{} takes something that owns no array", function.name));
        }
        let wrong = |(slot, lent): (&Slot, &bool)| *lent && !slot.ty.is_composite();
        if function.lends.len() != function.params || function.slots.iter().zip(&function.lends).any(wrong) {
            return Err(format!("{} lends something without parts", function.name));
        }
    }
    let mut externs = HashMap::new();
    for item in &module.externs {
        if functions.contains_key(item.name.as_str()) || externs.insert(item.name.as_str(), item).is_some() {
            return Err(format!("{} is defined twice", item.name));
        }
    }
    let structs = module.structs.iter().map(|s| (s.name.as_str(), &*s.fields)).collect();
    module.functions.iter().try_for_each(|function| {
        let defined = HashMap::new();
        Validator { function, externs: &externs, functions: &functions, structs: &structs, owned: &owned, defined }
            .run()
            .and_then(|()| ownership::check(function, &functions, &owned))
            .map_err(|error| format!("{}: {error}", function.name))
    })
}

struct Validator<'a> {
    function: &'a Function,
    externs: &'a HashMap<&'a str, &'a Extern>,
    functions: &'a HashMap<&'a str, &'a Function>,
    structs: &'a HashMap<&'a str, &'a [Slot]>,
    owned: &'a Owned,
    /// The block that defines each register, and the register's type.
    defined: HashMap<Register, (BlockId, Type)>,
}

impl Validator<'_> {
    fn run(mut self) -> Result<(), String> {
        let blocks = &self.function.blocks;
        if blocks.is_empty() {
            return Err("no blocks".into());
        }
        for (n, block) in blocks.iter().enumerate() {
            for (register, ty) in block.instructions.iter().filter_map(|item| item.result.clone()) {
                if self.defined.insert(register, (n, ty)).is_some() {
                    return Err(format!("b{n}: %{register} is defined twice"));
                }
            }
            if let Some(target) = block.terminator.targets().iter().find(|&&target| target >= blocks.len()) {
                return Err(format!("b{n}: unknown block b{target}"));
            }
        }
        self.uses()?;
        for (n, block) in blocks.iter().enumerate() {
            let checked = block.instructions.iter().try_for_each(|item| self.instruction(item));
            checked.and_then(|()| self.terminator(&block.terminator)).map_err(|error| format!("b{n}: {error}"))?;
        }
        Ok(())
    }

    /// Every register is defined before it is used, on every path.
    fn uses(&self) -> Result<(), String> {
        let blocks = &self.function.blocks;
        // Most registers are used only in the block that defines them. The
        // others are followed through the graph.
        let mut elsewhere = vec![HashSet::new(); blocks.len()];
        for (n, block) in blocks.iter().enumerate() {
            let mut earlier = HashSet::new();
            let mut check = |arg: Register, earlier: &HashSet<Register>| match self.defined.get(&arg) {
                Some((home, _)) if *home != n => {
                    elsewhere[n].insert(arg);
                    Ok(())
                }
                Some(_) if earlier.contains(&arg) => Ok(()),
                _ => Err(undefined(n, arg)),
            };
            for item in &block.instructions {
                item.op.args().into_iter().try_for_each(|arg| check(arg, &earlier))?;
                earlier.extend(item.result.as_ref().map(|(register, _)| *register));
            }
            block.terminator.args().into_iter().try_for_each(|arg| check(arg, &earlier))?;
        }
        let mut leaving = vec![HashSet::new(); blocks.len()];
        for &arg in elsewhere.iter().flatten() {
            leaving[self.defined[&arg].0].insert(arg);
        }
        // Followed registers that are defined on every path into each block.
        let mut entry: Vec<Option<HashSet<Register>>> = vec![None; blocks.len()];
        entry[0] = Some(HashSet::new());
        let mut work = vec![0];
        while let Some(n) = work.pop() {
            let out: HashSet<_> = entry[n].iter().flatten().chain(&leaving[n]).copied().collect();
            for target in blocks[n].terminator.targets() {
                let merged = match &entry[target] {
                    Some(known) => known & &out,
                    None => out.clone(),
                };
                if entry[target].as_ref() != Some(&merged) {
                    entry[target] = Some(merged);
                    work.push(target);
                }
            }
        }
        for (n, (known, used)) in entry.iter().zip(&elsewhere).enumerate() {
            let Some(known) = known else { return Err(format!("b{n}: unreachable block")) };
            if let Some(&arg) = used.difference(known).min() {
                return Err(undefined(n, arg));
            }
        }
        Ok(())
    }

    fn types(&self, args: &[Register]) -> Vec<Type> {
        args.iter().map(|arg| self.defined[arg].1.clone()).collect()
    }

    fn slot(&self, index: SlotId) -> Result<Type, String> {
        self.function.slots.get(index).map(|slot| slot.ty.clone()).ok_or_else(|| format!("unknown slot ${index}"))
    }

    fn scalar_slot(&self, op: &Op, index: SlotId) -> Result<Type, String> {
        match self.slot(index)? {
            ty if ty.is_composite() => Err(format!("{} of a slot that holds {ty}", op.name())),
            ty => Ok(ty),
        }
    }

    fn owner(&self, op: &Op, index: SlotId) -> Result<Type, String> {
        let ty = self.slot(index)?;
        let fits = matches!(op, Op::Free(_)) || ty.any_length().is_some();
        if fits && self.function.owns(index, self.owned) { Ok(ty) } else { Err(format!("{} of ${index}, which owns nothing", op.name())) }
    }

    fn instruction(&self, item: &Instruction) -> Result<(), String> {
        let name = item.op.name();
        let args = self.types(&item.op.args());
        let (wanted, result) = match &item.op {
            Op::Const(value) => (vec![], value.ty()),
            Op::Load(slot) => (vec![], self.scalar_slot(&item.op, *slot)?),
            Op::Store(slot, _) if self.slot(*slot)?.any_length().is_some() => {
                (vec![self.owner(&item.op, *slot)?], Type::Unit)
            }
            Op::Take(slot) => (vec![], self.owner(&item.op, *slot)?),
            Op::Free(slot) => self.owner(&item.op, *slot).map(|_| (vec![], Type::Unit))?,
            Op::New(..) => {
                let made = item.result.as_ref().map(|(_, ty)| ty.clone()).unwrap_or(Type::Unit);
                let Some(element) = made.any_length() else { return Err(format!("new of {made}")) };
                (vec![Type::I64, element.passed()], made)
            }
            Op::Clone(_) => match args[0].target() {
                Some(ty) if ty.any_length().is_some() => (args.clone(), ty.clone()),
                _ => return Err(format!("clone of {}", args[0])),
            },
            Op::Store(slot, _) => (vec![self.scalar_slot(&item.op, *slot)?], Type::Unit),
            Op::Binary(op, ..) if op.is_arithmetic() => (vec![Type::I64; 2], Type::I64),
            Op::Fraction(..) => (vec![Type::F64; 2], Type::F64),
            Op::NegFraction(_) | Op::SquareRoot(_) => (vec![Type::F64], Type::F64),
            Op::Round(_) => (vec![Type::I64], Type::F64),
            Op::Truncate(_) => (vec![Type::F64], Type::I64),
            Op::Binary(..) if args[0] == Type::F64 => (vec![Type::F64; 2], Type::Bool),
            // Two bytes can be compared as well. Equality also compares two bools.
            Op::Binary(..) if args[0] == Type::U8 => (vec![Type::U8; 2], Type::Bool),
            Op::Binary(BinaryOp::Eq | BinaryOp::Ne, ..) if args[0] == Type::Bool => (vec![Type::Bool; 2], Type::Bool),
            Op::Binary(..) => (vec![Type::I64; 2], Type::Bool),
            Op::Neg(_) => (vec![Type::I64], Type::I64),
            Op::Not(_) => (vec![Type::Bool], Type::Bool),
            Op::Narrow(_) => (vec![Type::I64], Type::U8),
            Op::Widen(_) => (vec![Type::U8], Type::I64),
            Op::Bytes(_) => (vec![Type::Str], Type::Any(Type::U8.into()).reference()),
            Op::Print(_) if matches!(args[0], Type::Ref(_) | Type::Any(_)) => return Err(format!("print of {}", args[0])),
            Op::Print(_) => (args.clone(), Type::Unit),
            Op::Stop(_) => (vec![Type::U8], Type::Unit),
            Op::Expect(_, None) => (vec![Type::Bool], Type::Unit),
            Op::Expect(_, Some((op, ..)))
                if op.is_arithmetic() || !matches!(args[1], Type::I64 | Type::U8 | Type::F64 | Type::Bool) =>
            {
                return Err(format!("expect {} of {}", op.name(), args[1]));
            }
            Op::Expect(..) => (vec![Type::Bool, args[1].clone(), args[1].clone()], Type::Unit),
            Op::Standard(_, number) if *number > 2 => return Err(format!("standard file {number}")),
            Op::Standard(..) => (vec![Type::File.reference()], Type::Unit),
            Op::OpenFile(_, _, number) if *number > 1 => return Err(format!("open_file {number}")),
            Op::OpenFile(..) => (vec![Type::File.reference(), Type::Any(Type::U8.into()).reference()], Type::Unit),
            Op::IsOpen(_) => (vec![Type::File.reference()], Type::Bool),
            Op::Problem(_) => (vec![Type::File.reference()], Type::Str),
            Op::ReadFile(..) | Op::WriteFile(..) => {
                let mut wanted = vec![Type::File.reference(), Type::Any(Type::U8.into()).reference(), Type::I64];
                if matches!(item.op, Op::ReadFile(..)) {
                    (wanted, Type::I64)
                } else {
                    wanted.push(Type::I64);
                    (wanted, Type::Unit)
                }
            }
            Op::Address(slot) => match self.slot(*slot)? {
                ty if ty.is_composite() => (vec![], ty.reference()),
                ty => return Err(format!("address of a slot that holds {ty}")),
            },
            Op::Result => match &self.function.result {
                ty if ty.in_place() => (vec![], ty.clone().reference()),
                ty => return Err(format!("result place in a function that returns {ty}")),
            },
            Op::Index(..) | Op::Part(..) | Op::Read(_) | Op::Write(..) | Op::Fill(..) | Op::Copy(..) | Op::View(_)
            | Op::Length(_) | Op::Put(..) | Op::Get(..) | Op::Empty(..) | Op::Drop(_) | Op::Move(..) => {
                let owns = |ty: &Type| !owned_parts(ty, self.owned).is_empty();
                let place = args[0].clone();
                let Type::Ref(ty) = &place else { return Err(format!("{name} needs a reference, found {place}")) };
                match (&item.op, &**ty) {
                    (Op::Index(..), Type::Array(_) | Type::Any(_)) => {
                        let element = ty.element().expect("both are arrays").clone();
                        (vec![place.clone(), Type::I64], element.reference())
                    }
                    (Op::View(_), Type::Array(array)) => {
                        (vec![place.clone()], Type::Any(array.element.clone().into()).reference())
                    }
                    (Op::Length(_), Type::Any(_)) => (vec![place.clone()], Type::I64),
                    (Op::Fill(..), Type::Array(array)) => (vec![place.clone(), array.element.passed()], Type::Unit),
                    (Op::Part(_, number), _) => (vec![place.clone()], self.part(ty, *number)?.reference()),
                    (Op::Read(_), Type::I64 | Type::F64 | Type::U8 | Type::Bool | Type::Str) => (vec![place.clone()], (**ty).clone()),
                    (Op::Write(..), Type::I64 | Type::F64 | Type::U8 | Type::Bool | Type::Str) => {
                        (vec![place.clone(), (**ty).clone()], Type::Unit)
                    }
                    (Op::Put(_, number, _), _) => match self.part(ty, *number)? {
                        ty if ty.any_length().is_some() => (vec![place.clone(), ty], Type::Unit),
                        ty => return Err(format!("put of {ty}")),
                    },
                    (Op::Get(_, number), _) => match self.part(ty, *number)? {
                        ty if ty.any_length().is_some() => (vec![place.clone()], ty),
                        ty => return Err(format!("get of {ty}")),
                    },
                    (Op::Empty(_, number), _) => match self.part(ty, *number)? {
                        ty if owns(&ty) => (vec![place.clone()], Type::Unit),
                        ty => return Err(format!("empty of {ty}")),
                    },
                    (Op::Drop(_), ty) if owns(ty) => (vec![place.clone()], Type::Unit),
                    (Op::Move(..), Type::Struct(_) | Type::File) if owns(ty) => (vec![place.clone(); 2], Type::Unit),
                    (Op::Copy(..), Type::Array(_) | Type::Struct(_)) if !owns(ty) => (vec![place.clone(); 2], Type::Unit),
                    _ => return Err(format!("{name} of {ty}")),
                }
            }
            Op::Foreign(callee, _) => {
                let callee = self.externs.get(callee.as_str()).ok_or_else(|| format!("unknown C function {callee}"))?;
                (callee.params.clone(), callee.result.clone())
            }
            Op::Call(callee, _) => {
                let callee = self.functions.get(callee.as_str()).ok_or_else(|| format!("unknown function {callee}"))?;
                let passed = |(slot, taken): (&Slot, &bool)| {
                    if *taken && slot.ty.any_length().is_some() { slot.ty.clone() } else { slot.ty.passed() }
                };
                let mut wanted: Vec<_> = callee.slots.iter().zip(&callee.takes).map(passed).collect();
                if callee.result.in_place() {
                    wanted.push(callee.result.passed());
                    (wanted, Type::Unit)
                } else {
                    (wanted, callee.result.clone())
                }
            }
        };
        expect(name, "operand", &args, &wanted)?;
        // An instruction without a result register has the type unit.
        expect(name, "result", &item.result.as_ref().map_or(Type::Unit, |(_, ty)| ty.clone()), &result)?;
        if item.result.is_some() && result == Type::Unit {
            return Err(format!("{name} result has no value to assign"));
        }
        Ok(())
    }

    /// The type of the element or field with a constant number.
    fn part(&self, ty: &Type, number: usize) -> Result<Type, String> {
        let found = match ty {
            Type::Array(array) => (number < array.length as usize).then(|| array.element.clone()),
            Type::Struct(name) => self.structs.get(&**name).and_then(|fields| fields.get(number)).map(|f| f.ty.clone()),
            _ => None,
        };
        found.ok_or_else(|| format!("part {number} is outside {ty}"))
    }

    fn terminator(&self, item: &Terminator) -> Result<(), String> {
        let result = &self.function.result;
        let wanted = match item.end {
            End::Return(_) if *result != Type::Unit && !result.in_place() => vec![result.clone()],
            End::Branch { .. } => vec![Type::Bool],
            End::Jump(_) | End::Return(_) => vec![],
        };
        expect(item.name(), "operand", &self.types(&item.args()), &wanted)
    }
}

fn undefined(block: BlockId, register: Register) -> String {
    format!("b{block}: undefined register %{register}")
}

fn expect<T: PartialEq + std::fmt::Debug>(name: &str, what: &str, found: &T, wanted: &T) -> Result<(), String> {
    if found == wanted { Ok(()) } else { Err(format!("{name} {what} type is {found:?}, expected {wanted:?}")) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{checker, lowering, parser};

    const TEXT: &str = "fn f(a: i64) -> i64 { if a > 1 && a < 9 { return a + 1 } return 0 } \
                        fn main() { print(f(3)) }";

    fn module(text: &str) -> Module {
        let program = parser::parse_text(text).unwrap();
        lowering::lower(&program, &checker::check(&program).unwrap())
    }

    /// Damage the first function and expect the validator to say why it is wrong.
    fn broken(change: impl Fn(&mut Function), message: &str) {
        let mut module = module(TEXT);
        validate(&module).unwrap();
        change(&mut module.functions[0]);
        let error = validate(&module).expect_err(message);
        assert!(error.contains(message), "{error:?} does not mention {message:?}");
    }

    fn find<'a>(function: &'a mut Function, name: &str) -> &'a mut Instruction {
        let mut all = function.blocks.iter_mut().flat_map(|block| &mut block.instructions);
        all.find(|item| item.op.name() == name).unwrap()
    }

    #[test]
    fn rejects_malformed_modules() {
        broken(|f| f.blocks.clear(), "no blocks");
        broken(|f| f.blocks[1].terminator.end = End::Jump(99), "unknown block b99");
        broken(|f| find(f, "add").op = Op::Binary(BinaryOp::Add, 99, 99), "undefined register %99");
        broken(|f| find(f, "load").op = Op::Load(99), "unknown slot $99");
        broken(|f| find(f, "store").op = Op::Store(99, 0), "unknown slot $99");
        broken(|f| find(f, "add").op = Op::Call("g".into(), vec![]), "unknown function g");
        broken(|f| f.params = 99, "99 parameters");
        broken(|f| f.name = "main".into(), "main is defined twice");
    }

    #[test]
    fn rejects_wrong_types() {
        broken(|f| find(f, "const").result = Some((1, Type::Bool)), "const result");
        broken(
            |f| {
                let add = find(f, "add");
                add.result.as_mut().unwrap().1 = Type::Bool;
            },
            "add result",
        );
        broken(|f| find(f, "store").result = Some((99, Type::Unit)), "store result");
        broken(|f| f.result = Type::Bool, "return operand");
        broken(|f| f.slots[0].ty = Type::Str, "load result");
        broken(|f| f.slots[1].ty = Type::Str, "store operand");
        broken(
            |f| {
                let add = find(f, "add");
                let Op::Binary(_, left, _) = add.op else { panic!() };
                add.op = Op::Call("f".into(), vec![left, left]);
            },
            "call operand",
        );
        broken(
            |f| {
                let add = find(f, "add");
                let Op::Binary(_, left, _) = add.op else { panic!() };
                add.op = Op::Not(left);
            },
            "not operand",
        );
    }

    #[test]
    fn rejects_malformed_array_operations() {
        const ARRAYS: &str = "fn f(a: [2 of i64], i: i64) -> [2 of i64] { let mut b = [a[i], 2] b[i] = 3 b = [2 of 4] \
                              return b } fn main() { print(f([1, 2], 0)[1]) }";
        let broken = |change: &dyn Fn(&mut Function), message: &str| {
            let mut module = module(ARRAYS);
            validate(&module).unwrap();
            change(&mut module.functions[0]);
            let error = validate(&module).expect_err(message);
            assert!(error.contains(message), "{error:?} does not mention {message:?}");
        };
        let change = |name: &'static str, change: fn(&mut Op, Register)| {
            move |f: &mut Function| {
                // A register of each kind that every later instruction can use.
                let integer = find(f, "load").result.as_ref().unwrap().0;
                change(&mut find(f, name).op, integer);
            }
        };
        broken(&change("address", |op, _| *op = Op::Address(1)), "address of a slot that holds i64");
        broken(&change("address", |op, _| *op = Op::Address(99)), "unknown slot $99");
        broken(&change("load", |op, _| *op = Op::Load(0)), "load of a slot that holds [2 of i64]");
        broken(&|f| find(f, "address").result = Some((0, Type::I64)), "address result");
        broken(&change("index", |op, r| if let Op::Index(place, _) = op { *place = r }), "index needs a reference, found i64");
        broken(&change("index", |op, _| if let Op::Index(place, index) = op { *index = *place }), "index operand");
        broken(&change("index", |op, _| if let Op::Index(place, _) = op { *op = Op::Read(*place) }), "read of [2 of i64]");
        broken(&change("index", |op, r| if let Op::Index(place, _) = op { *op = Op::Write(*place, r) }), "write of [2 of i64]");
        broken(&change("write", |op, _| if let Op::Write(place, value) = op { *value = *place }), "write operand");
        broken(&change("write", |op, _| if let Op::Write(place, _) = op { *op = Op::Print(*place) }), "print of &i64");
        broken(&change("write", |op, _| if let Op::Write(place, value) = op { *op = Op::Fill(*place, *value) }), "fill of i64");
        broken(&change("write", |op, _| if let Op::Write(place, _) = op { *op = Op::Copy(*place, *place) }), "copy of i64");
        broken(&change("part", |op, _| if let Op::Part(_, number) = op { *number = 2 }), "part 2 is outside [2 of i64]");
        broken(&change("fill", |op, _| if let Op::Fill(place, value) = op { *value = *place }), "fill operand");
        broken(&change("copy", |op, r| if let Op::Copy(_, source) = op { *source = r }), "copy operand");
        broken(&|f| find(f, "read").result.as_mut().unwrap().1 = Type::Bool, "read result");
        broken(&|f| f.result = Type::I64, "result place in a function that returns i64");
        let mut module = module(ARRAYS);
        let Op::Call(_, args) = &mut find(&mut module.functions[1], "call").op else { panic!() };
        args.pop();
        assert!(validate(&module).unwrap_err().contains("call operand"));
    }

    #[test]
    fn rejects_a_field_that_does_not_exist() {
        let mut module = module("struct P { a: i64, b: bool } fn main() { let p = P(a: 1, b: true) print(p.b) }");
        validate(&module).unwrap();
        let part = find(&mut module.functions[0], "part");
        let Op::Part(_, number) = &mut part.op else { panic!() };
        *number = 1;
        assert!(validate(&module).unwrap_err().contains("part result"));
        let Op::Part(_, number) = &mut find(&mut module.functions[0], "part").op else { panic!() };
        *number = 2;
        assert!(validate(&module).unwrap_err().contains("part 2 is outside P"));
    }

    #[test]
    fn rejects_a_register_assigned_twice() {
        broken(|f| find(f, "add").result = Some((0, Type::I64)), "%0 is defined twice");
    }

    #[test]
    fn rejects_a_use_not_defined_on_every_path() {
        // The right operand of && is skipped on the path that ends in return 0.
        broken(
            |f| {
                let End::Branch { then, .. } = f.blocks[0].terminator.end else { panic!() };
                let skipped = f.blocks[then].instructions[0].result.as_ref().unwrap().0;
                f.blocks.last_mut().unwrap().terminator.end = End::Return(Some(skipped));
            },
            "undefined register",
        );
    }

    #[test]
    fn rejects_a_use_before_its_definition_in_a_block() {
        broken(|f| f.blocks[0].instructions.swap(1, 2), "undefined register");
    }

    #[test]
    fn rejects_an_unreachable_block() {
        broken(|f| f.blocks.push(f.blocks.last().unwrap().clone()), "defined twice");
        broken(
            |f| {
                let terminator = Terminator { end: End::Jump(0), span: f.span };
                f.blocks.push(Block { instructions: Vec::new(), terminator });
            },
            "unreachable block",
        );
    }

    #[test]
    fn accepts_a_value_kept_across_branches() {
        validate(&module("fn t() -> bool { return true } fn f(a: i64, b: bool) {} \
                          fn main() { f(1 + 2, t() && (t() || t())) while t() { print(3) } }")).unwrap();
    }
}
