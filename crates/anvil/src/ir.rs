//! Typed intermediate representation, mirroring compiler/ir.py.
//!
//! A function is a control flow graph. A slot holds a named binding and may be
//! stored many times. A register is assigned once. Every instruction keeps the
//! span of the source it came from. Arrays live only in slots, and a register
//! holds a reference to one.

use std::collections::{HashMap, HashSet};
use std::fmt;

use crate::checker::{Array, Type};
use crate::source::{Lines, Span};

/// Indexes into a function's registers, slots and blocks.
pub type Register = usize;
pub type SlotId = usize;
pub type BlockId = usize;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Constant {
    I64(i64),
    Bool(bool),
    Str(String),
}

impl Constant {
    pub fn ty(&self) -> Type {
        match self {
            Constant::I64(_) => Type::I64,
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
    Not(Register),
    Print(Register),
    /// A call that gives an array takes the place for it as an extra last argument.
    Call(String, Vec<Register>),
    /// Of the array in a slot. A parameter holds only the reference it was given.
    Address(SlotId),
    /// The place where the caller wants the result.
    Result,
    /// Read an element after checking the index.
    Item(Register, Register),
    /// Write an element, given its index and value, after checking the index.
    Set(Register, Register, Register),
    /// Write the element at a constant index.
    Put(Register, Register, usize),
    /// Write one value to every element.
    Fill(Register, Register),
    /// Write all elements of the second array to the first.
    Copy(Register, Register),
}

impl Op {
    pub fn name(&self) -> &'static str {
        match self {
            Op::Const(_) => "const",
            Op::Load(_) => "load",
            Op::Store(..) => "store",
            Op::Binary(op, ..) => op.name(),
            Op::Neg(_) => "neg",
            Op::Not(_) => "not",
            Op::Print(_) => "print",
            Op::Call(..) => "call",
            Op::Address(_) => "address",
            Op::Result => "result",
            Op::Item(..) => "item",
            Op::Set(..) => "set",
            Op::Put(..) => "put",
            Op::Fill(..) => "fill",
            Op::Copy(..) => "copy",
        }
    }

    /// Registers read, in evaluation order.
    pub fn args(&self) -> Vec<Register> {
        match self {
            Op::Const(_) | Op::Load(_) | Op::Address(_) | Op::Result => Vec::new(),
            Op::Store(_, arg) | Op::Neg(arg) | Op::Not(arg) | Op::Print(arg) => vec![*arg],
            Op::Binary(_, left, right) => vec![*left, *right],
            Op::Item(first, second) | Op::Put(first, second, _) | Op::Fill(first, second) | Op::Copy(first, second) => {
                vec![*first, *second]
            }
            Op::Set(place, index, value) => vec![*place, *index, *value],
            Op::Call(_, args) => args.clone(),
        }
    }

    /// Effects of the instruction itself. A call traps if the stack is used up.
    /// What its callee does is not included.
    pub fn effects(&self) -> &'static [&'static str] {
        match self {
            Op::Print(_) => &["io"],
            Op::Neg(_) | Op::Call(..) | Op::Item(..) | Op::Set(..) => &["trap"],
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
    /// Unit if the function returns nothing.
    pub result: Type,
    pub slots: Vec<Slot>,
    pub blocks: Vec<Block>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Module {
    pub functions: Vec<Function>,
}

/// The IR as text, for people. The source text gives each line its position.
pub fn to_text(module: &Module, text: &str) -> String {
    let lines = Lines::new(text);
    let mut out = Vec::new();
    for f in &module.functions {
        let slots: Vec<_> =
            f.slots.iter().enumerate().map(|(n, slot)| format!("${n} {}: {}", slot.name, slot.ty)).collect();
        let (params, locals) = slots.split_at(f.params);
        out.push(format!("fn {}({}) -> {} {{", f.name, params.join(", "), f.result));
        out.extend(locals.iter().map(|slot| format!("  slot {slot}")));
        for (n, block) in f.blocks.iter().enumerate() {
            out.push(format!("  b{n}:"));
            out.extend(block.instructions.iter().map(|item| {
                let imm = match &item.op {
                    Op::Const(value) => value.to_string(),
                    Op::Load(slot) | Op::Store(slot, _) | Op::Address(slot) => format!("${slot}"),
                    Op::Call(name, _) => name.clone(),
                    Op::Put(_, _, index) => index.to_string(),
                    _ => String::new(),
                };
                let result = item.result.map_or(String::new(), |(r, ty)| format!("%{r}: {ty} = "));
                let body = result + &words(&[item.op.name(), &imm, &registers(&item.op.args()).join(", ")]);
                text_line(&body, item.span, item.op.effects(), &lines)
            }));
            let end = &block.terminator;
            let mut operands = registers(&end.args());
            operands.extend(end.targets().iter().map(|target| format!("b{target}")));
            out.push(text_line(&words(&[end.name(), &operands.join(", ")]), end.span, &[], &lines));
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

fn text_line(body: &str, span: Span, effects: &[&str], lines: &Lines) -> String {
    let (line, column) = lines.position(span.start);
    let effects = if effects.is_empty() { String::new() } else { format!(" effects: {}", effects.join(", ")) };
    format!("    {body:<36} ; {line}:{column}{effects}")
}

/// Check a module before use. An error describes a compiler bug, never a
/// mistake in the source program.
pub fn validate(module: &Module) -> Result<(), String> {
    let mut functions = HashMap::new();
    for function in &module.functions {
        if functions.insert(function.name.as_str(), function).is_some() {
            return Err(format!("{} is defined twice", function.name));
        }
        if function.params > function.slots.len() {
            return Err(format!("{} has {} parameters but fewer slots", function.name, function.params));
        }
    }
    module.functions.iter().try_for_each(|function| {
        Validator { function, functions: &functions, defined: HashMap::new() }
            .run()
            .map_err(|error| format!("{}: {error}", function.name))
    })
}

struct Validator<'a> {
    function: &'a Function,
    functions: &'a HashMap<&'a str, &'a Function>,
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
            for (register, ty) in block.instructions.iter().filter_map(|item| item.result) {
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
                earlier.extend(item.result.map(|(register, _)| register));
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
        args.iter().map(|arg| self.defined[arg].1).collect()
    }

    fn slot(&self, index: SlotId) -> Result<Type, String> {
        self.function.slots.get(index).map(|slot| slot.ty).ok_or_else(|| format!("unknown slot ${index}"))
    }

    fn scalar_slot(&self, op: &Op, index: SlotId) -> Result<Type, String> {
        match self.slot(index)? {
            ty @ Type::Array(_) => Err(format!("{} of a slot that holds {ty}", op.name())),
            ty => Ok(ty),
        }
    }

    fn instruction(&self, item: &Instruction) -> Result<(), String> {
        let name = item.op.name();
        let args = self.types(&item.op.args());
        let (wanted, result) = match &item.op {
            Op::Const(value) => (vec![], value.ty()),
            Op::Load(slot) => (vec![], self.scalar_slot(&item.op, *slot)?),
            Op::Store(slot, _) => (vec![self.scalar_slot(&item.op, *slot)?], Type::Unit),
            Op::Binary(op, ..) if op.is_arithmetic() => (vec![Type::I64; 2], Type::I64),
            // Equality also compares two bools.
            Op::Binary(BinaryOp::Eq | BinaryOp::Ne, ..) if args[0] == Type::Bool => (vec![Type::Bool; 2], Type::Bool),
            Op::Binary(..) => (vec![Type::I64; 2], Type::Bool),
            Op::Neg(_) => (vec![Type::I64], Type::I64),
            Op::Not(_) => (vec![Type::Bool], Type::Bool),
            Op::Print(_) if matches!(args[0], Type::Ref(_)) => return Err(format!("print of {}", args[0])),
            Op::Print(_) => (args.clone(), Type::Unit),
            Op::Address(slot) => match self.slot(*slot)? {
                Type::Array(array) => (vec![], Type::Ref(array)),
                ty => return Err(format!("address of a slot that holds {ty}")),
            },
            Op::Result => match self.function.result {
                Type::Array(array) => (vec![], Type::Ref(array)),
                ty => return Err(format!("result place in a function that returns {ty}")),
            },
            Op::Item(..) | Op::Set(..) | Op::Put(..) | Op::Fill(..) | Op::Copy(..) => {
                let Type::Ref(Array { length, element }) = args[0] else {
                    return Err(format!("{name} needs a reference to an array, found {}", args[0]));
                };
                match item.op {
                    Op::Item(..) => (vec![args[0], Type::I64], element.ty()),
                    Op::Set(..) => (vec![args[0], Type::I64, element.ty()], Type::Unit),
                    Op::Copy(..) => (vec![args[0]; 2], Type::Unit),
                    Op::Put(_, _, index) if index >= length as usize => {
                        return Err(format!("put at {index} is outside an array of {length}"));
                    }
                    _ => (vec![args[0], element.ty()], Type::Unit),
                }
            }
            Op::Call(callee, _) => {
                let callee = self.functions.get(callee.as_str()).ok_or_else(|| format!("unknown function {callee}"))?;
                let mut wanted: Vec<_> = callee.slots[..callee.params].iter().map(|slot| passed(slot.ty)).collect();
                if callee.result.array().is_some() {
                    wanted.push(passed(callee.result));
                    (wanted, Type::Unit)
                } else {
                    (wanted, callee.result)
                }
            }
        };
        expect(name, "operand", &args, &wanted)?;
        // An instruction without a result register has the type unit.
        expect(name, "result", &item.result.map_or(Type::Unit, |(_, ty)| ty), &result)?;
        if item.result.is_some() && result == Type::Unit {
            return Err(format!("{name} result has no value to assign"));
        }
        Ok(())
    }

    fn terminator(&self, item: &Terminator) -> Result<(), String> {
        let wanted = match item.end {
            End::Return(_) if !matches!(self.function.result, Type::Unit | Type::Array(_)) => vec![self.function.result],
            End::Branch { .. } => vec![Type::Bool],
            End::Jump(_) | End::Return(_) => vec![],
        };
        expect(item.name(), "operand", &self.types(&item.args()), &wanted)
    }
}

/// The type of the register that passes a value to a function.
fn passed(ty: Type) -> Type {
    ty.array().map_or(ty, Type::Ref)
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
        let program = parser::parse(text).unwrap();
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
                add.result = Some((add.result.unwrap().0, Type::Bool));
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
                let integer = find(f, "load").result.unwrap().0;
                change(&mut find(f, name).op, integer);
            }
        };
        broken(&change("address", |op, _| *op = Op::Address(1)), "address of a slot that holds i64");
        broken(&change("address", |op, _| *op = Op::Address(99)), "unknown slot $99");
        broken(&change("load", |op, _| *op = Op::Load(0)), "load of a slot that holds [2 of i64]");
        broken(&|f| find(f, "address").result = Some((0, Type::I64)), "address result");
        broken(&change("set", |op, r| if let Op::Set(place, ..) = op { *place = r }), "set needs a reference to an array, found i64");
        broken(&change("set", |op, _| if let Op::Set(place, index, _) = op { *index = *place }), "set operand");
        broken(&change("set", |op, _| if let Op::Set(place, _, value) = op { *value = *place }), "set operand");
        broken(&change("set", |op, _| if let Op::Set(place, ..) = op { *op = Op::Print(*place) }), "print of &[2 of i64]");
        broken(&change("put", |op, _| if let Op::Put(_, _, index) = op { *index = 2 }), "put at 2 is outside");
        broken(&change("fill", |op, _| if let Op::Fill(place, value) = op { *value = *place }), "fill operand");
        broken(&change("copy", |op, r| if let Op::Copy(_, source) = op { *source = r }), "copy operand");
        broken(&|f| find(f, "item").result.as_mut().unwrap().1 = Type::Bool, "item result");
        broken(&|f| f.result = Type::I64, "result place in a function that returns i64");
        let mut module = module(ARRAYS);
        let Op::Call(_, args) = &mut find(&mut module.functions[1], "call").op else { panic!() };
        args.pop();
        assert!(validate(&module).unwrap_err().contains("call operand"));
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
                let skipped = f.blocks[then].instructions[0].result.unwrap().0;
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
