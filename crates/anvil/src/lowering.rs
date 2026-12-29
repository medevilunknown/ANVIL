//! Lower a checked tree to IR, mirroring compiler/lowering.py. Operands are
//! evaluated left to right. Blocks, slots and registers are numbered in the
//! same order as in the bootstrap.

use std::collections::{HashMap, HashSet};

use crate::ast::{self, Expr, ExprKind, Program, Stmt, StmtKind};
use crate::checker::Facts;
use crate::effects::Effect;
use crate::layout::Type;
use crate::ir::{
    BinaryOp, Block, BlockId, Constant, End, Extern, Function, Instruction, Module, Op, Register, Slot, SlotId, Struct, Terminator, UNNAMED,
};
use crate::source::Span;

/// The program must be the one the facts came from.
pub fn lower(program: &Program, facts: &Facts) -> Module {
    let slots = |s: &ast::Struct| s.fields.iter().map(|f| Slot { name: f.name.clone(), ty: Type::parse(&f.ty) }).collect();
    let structs: Vec<_> =
        program.structs.iter().map(|s| Struct { name: s.name.text.clone(), fields: slots(s) }).collect();
    let numbered = |s: &'_ Struct| s.fields.iter().enumerate().map(|(n, f)| (f.name.clone(), (n, f.ty.clone()))).collect();
    let fields = structs.iter().map(|s| (s.name.clone(), numbered(s))).collect();
    let externs = program.externs.iter().map(|e| Extern {
        name: e.name.text.clone(),
        header: e.header.clone(),
        params: e.params.iter().map(|p| Type::parse(&p.ty).passed()).collect(),
        result: e.result.as_ref().map_or(Type::Unit, Type::parse),
        lends: e.params.iter().map(|p| p.mutable).collect(),
        assumes: e.assume.iter().filter_map(|effect| Effect::parse(&effect.text)).collect(),
        span: e.name.span,
    });
    let foreign = program.externs.iter().map(|e| e.name.text.as_str()).collect();
    let mut params: Params = program.functions.iter().map(|f| (f.name.text.as_str(), types(&f.params))).collect();
    params.extend(program.externs.iter().map(|e| (e.name.text.as_str(), types(&e.params))));
    let functions = program.functions.iter().map(|f| function(f, facts, &fields, &foreign, &params)).collect();
    Module { externs: externs.collect(), structs, functions }
}

/// The types of the parameters of each function.
type Params<'a> = HashMap<&'a str, Vec<Type>>;

fn types(params: &[ast::Param]) -> Vec<Type> {
    params.iter().map(|p| Type::parse(&p.ty)).collect()
}

/// The number and type of each field, by the names of the structure and the field.
type Fields = HashMap<String, HashMap<String, (usize, Type)>>;

fn function(
    source: &ast::Function, facts: &Facts, fields: &Fields, foreign: &HashSet<&str>, params: &Params,
) -> Function {
    let mut lowerer = Lowerer {
        facts,
        fields,
        foreign,
        params,
        slots: Vec::new(),
        bindings: HashMap::new(),
        blocks: Vec::new(),
        current: None,
        registers: 0,
    };
    for param in &source.params {
        lowerer.bind(&param.name, param.name_span(), Type::parse(&param.ty));
    }
    let entry = lowerer.new_block();
    lowerer.current = Some(entry);
    lowerer.statements(&source.body);
    if lowerer.current.is_some() {
        lowerer.end(End::Return(None), source.body.span);
    }
    let blocks = lowerer.blocks.into_iter().map(|block| Block {
        instructions: block.instructions,
        terminator: block.terminator.expect("every block is ended"),
    });
    Function {
        name: source.name.text.clone(),
        params: source.params.len(),
        result: source.result.as_ref().map_or(Type::Unit, Type::parse),
        slots: lowerer.slots,
        blocks: blocks.collect(),
        span: source.span,
    }
}

#[derive(Default)]
struct OpenBlock {
    instructions: Vec<Instruction>,
    terminator: Option<Terminator>,
}

struct Lowerer<'a> {
    facts: &'a Facts,
    fields: &'a Fields,
    /// The names of the C functions.
    foreign: &'a HashSet<&'a str>,
    params: &'a Params<'a>,
    slots: Vec<Slot>,
    /// Slots by the span that declares the binding.
    bindings: HashMap<Span, SlotId>,
    blocks: Vec<OpenBlock>,
    /// The block being filled. None after a return.
    current: Option<BlockId>,
    registers: usize,
}

impl Lowerer<'_> {
    fn new_slot(&mut self, name: &str, ty: Type) -> SlotId {
        self.slots.push(Slot { name: name.into(), ty });
        self.slots.len() - 1
    }

    fn bind(&mut self, name: &str, declared: Span, ty: Type) -> SlotId {
        let slot = self.new_slot(name, ty);
        self.bindings.insert(declared, slot);
        slot
    }

    /// The slot behind a read or an assignment.
    fn slot(&self, used: Span) -> SlotId {
        self.bindings[&self.facts.uses[&used]]
    }

    fn new_block(&mut self) -> BlockId {
        self.blocks.push(OpenBlock::default());
        self.blocks.len() - 1
    }

    fn here(&self) -> BlockId {
        self.current.expect("the checker rejects unreachable statements")
    }

    fn end(&mut self, end: End, span: Span) {
        let block = self.here();
        self.end_block(block, end, span);
        self.current = None;
    }

    fn end_block(&mut self, block: BlockId, end: End, span: Span) {
        self.blocks[block].terminator = Some(Terminator { end, span });
    }

    fn push(&mut self, op: Op, result: Option<(Register, Type)>, span: Span) {
        let block = self.here();
        self.blocks[block].instructions.push(Instruction { op, result, span });
    }

    /// Emit an instruction with a result.
    fn compute(&mut self, op: Op, ty: Type, span: Span) -> Register {
        let register = self.registers;
        self.registers += 1;
        self.push(op, Some((register, ty)), span);
        register
    }

    fn statements(&mut self, block: &ast::Block) {
        for statement in &block.statements {
            self.statement(statement);
        }
    }

    fn statement(&mut self, node: &Stmt) {
        match &node.kind {
            StmtKind::Let { name, value, .. } if self.is_composite(value) => {
                let slot = self.bind(&name.text, name.span, self.facts.types[&value.span].clone());
                let place = self.address(slot, name.span);
                self.construct(value, place);
            }
            StmtKind::Let { name, value, .. } => {
                let register = self.value(value);
                let slot = self.bind(&name.text, name.span, self.facts.types[&value.span].clone());
                self.push(Op::Store(slot, register), None, node.span);
            }
            StmtKind::Assign { name, value } if self.is_composite(value) => {
                let slot = self.slot(name.span);
                let place = self.address(slot, name.span);
                self.replace(place, slot, value, node.span);
            }
            StmtKind::AssignPlace { place: node_place, value } => {
                let place = self.reference(node_place);
                if self.is_composite(value) {
                    self.replace(place, self.root(node_place), value, node.span);
                } else {
                    let value = self.value(value);
                    self.push(Op::Write(place, value), None, node.span);
                }
            }
            StmtKind::Assign { name, value } => {
                let register = self.value(value);
                self.push(Op::Store(self.slot(name.span), register), None, node.span);
            }
            StmtKind::Print(value) => {
                let register = self.value(value);
                self.push(Op::Print(register), None, node.span);
            }
            StmtKind::Call(call) => self.call(call),
            StmtKind::If { condition, then, otherwise } => {
                self.conditional(node.span, condition, then, otherwise.as_ref());
            }
            StmtKind::While { condition, body } => {
                let head = self.new_block();
                self.end(End::Jump(head), node.span);
                self.current = Some(head);
                let register = self.value(condition);
                let (inside, after) = (self.new_block(), self.new_block());
                self.end(End::Branch { condition: register, then: inside, otherwise: after }, condition.span);
                self.current = Some(inside);
                self.statements(body);
                if self.current.is_some() {
                    self.end(End::Jump(head), node.span);
                }
                self.current = Some(after);
            }
            StmtKind::Return(Some(value)) if self.is_composite(value) => {
                // The caller gives the place for the result.
                let place = self.compute(Op::Result, self.facts.types[&value.span].clone().reference(), node.span);
                self.construct(value, place);
                self.end(End::Return(None), node.span);
            }
            StmtKind::Return(value) => {
                let register = value.as_ref().map(|value| self.value(value));
                self.end(End::Return(register), node.span);
            }
        }
    }

    fn conditional(&mut self, span: Span, condition: &Expr, then: &ast::Block, otherwise: Option<&ast::Block>) {
        let register = self.value(condition);
        let origin = self.here();
        // Blocks that continue after the statement.
        let mut exits = Vec::new();
        let then_block = self.new_block();
        self.current = Some(then_block);
        self.statements(then);
        exits.extend(self.current);
        let other_block = otherwise.map(|otherwise| {
            let block = self.new_block();
            self.current = Some(block);
            self.statements(otherwise);
            exits.extend(self.current);
            block
        });
        // The join block exists only when some path reaches it.
        self.current = (other_block.is_none() || !exits.is_empty()).then(|| self.new_block());
        let end = End::Branch {
            condition: register,
            then: then_block,
            otherwise: other_block.or(self.current).expect("a missing else continues after the statement"),
        };
        self.end_block(origin, end, condition.span);
        if let Some(after) = self.current {
            for block in exits {
                self.end_block(block, End::Jump(after), span);
            }
        }
    }

    fn is_composite(&self, node: &Expr) -> bool {
        self.facts.types[&node.span].is_composite()
    }

    /// The slot that a place is in.
    fn root(&self, place: &Expr) -> SlotId {
        self.slot(place.root().expect("the parser starts a place with a name").span)
    }

    /// Whether an expression reads a slot.
    fn uses(&self, node: &Expr, slot: SlotId) -> bool {
        match node.kind {
            ExprKind::Name(_) => self.slot(node.span) == slot,
            _ => node.children().into_iter().any(|part| self.uses(part, slot)),
        }
    }

    /// Assign an array or structure to a place that has a value, somewhere in a slot.
    fn replace(&mut self, place: Register, slot: SlotId, value: &Expr, span: Span) {
        let made = matches!(value.kind, ExprKind::Array(_) | ExprKind::Make { .. } | ExprKind::Call { .. });
        if !made || !self.uses(value, slot) {
            self.construct(value, place);
        } else {
            // The new value is made from the old one, so it is finished in another place first.
            let source = self.reference(value);
            self.push(Op::Copy(place, source), None, span);
        }
    }

    fn address(&mut self, slot: SlotId, span: Span) -> Register {
        self.compute(Op::Address(slot), self.slots[slot].ty.clone().reference(), span)
    }

    /// The value of an expression, or a reference to it if it has parts.
    fn operand(&mut self, node: &Expr) -> Register {
        if self.is_composite(node) { self.reference(node) } else { self.value(node) }
    }

    fn arguments(&mut self, name: &str, args: &[Expr]) -> Vec<Register> {
        let params = self.params;
        let pairs = args.iter().zip(&params[name]);
        let pairs = pairs.map(|(arg, ty)| {
            let register = self.operand(arg);
            if ty.any_length().is_some() && self.facts.types[&arg.span].array().is_some() {
                self.compute(Op::View(register), ty.clone().reference(), arg.span)
            } else {
                register
            }
        });
        pairs.collect()
    }

    /// Where an array, a structure or a part of one is. A new value gets a slot.
    fn reference(&mut self, node: &Expr) -> Register {
        match &node.kind {
            ExprKind::Lend(place) => return self.reference(place),
            ExprKind::Name(_) => return self.address(self.slot(node.span), node.span),
            ExprKind::Index { base, index } => {
                let base = self.reference(base);
                let index = self.value(index);
                return self.compute(Op::Index(base, index), self.facts.types[&node.span].clone().reference(), node.span);
            }
            ExprKind::Field { base, name } => {
                let place = self.reference(base);
                let Type::Struct(owner) = &self.facts.types[&base.span] else {
                    unreachable!("the length of an array has no place")
                };
                return self.field(place, owner, &name.text, node.span);
            }
            _ => {}
        }
        let slot = self.new_slot(UNNAMED, self.facts.types[&node.span].clone());
        let place = self.address(slot, node.span);
        self.construct(node, place);
        place
    }

    fn field(&mut self, place: Register, owner: &str, name: &str, span: Span) -> Register {
        let (number, ty) = &self.fields[owner][name];
        self.compute(Op::Part(place, *number), ty.clone().reference(), span)
    }

    /// Give a part of a new value its first value.
    fn initialize(&mut self, place: Register, node: &Expr) {
        if self.is_composite(node) {
            self.construct(node, place);
        } else {
            let value = self.value(node);
            self.push(Op::Write(place, value), None, node.span);
        }
    }

    /// Make the value that an expression describes in a place that it does not read.
    fn construct(&mut self, node: &Expr, place: Register) {
        match &node.kind {
            ExprKind::Array(items) => {
                for (n, item) in items.iter().enumerate() {
                    let ty = self.facts.types[&item.span].clone().reference();
                    let element = self.compute(Op::Part(place, n), ty, item.span);
                    self.initialize(element, item);
                }
            }
            ExprKind::Make { name, fields } => {
                for init in fields {
                    let part = self.field(place, &name.text, &init.name.text, init.span);
                    self.initialize(part, &init.value);
                }
            }
            ExprKind::Fill { value, .. } => {
                let value = self.operand(value);
                self.push(Op::Fill(place, value), None, node.span);
            }
            ExprKind::Call { name, args } => {
                let mut args = self.arguments(&name.text, args);
                args.push(place);
                self.push(Op::Call(name.text.clone(), args), None, node.span);
            }
            _ => {
                let source = self.reference(node);
                self.push(Op::Copy(place, source), None, node.span);
            }
        }
    }

    /// Lower an expression that produces something without parts, which the checker ensures
    /// everywhere except in a call statement.
    fn value(&mut self, node: &Expr) -> Register {
        let op = match &node.kind {
            ExprKind::Int(value) => Op::Const(Constant::I64(*value)),
            ExprKind::Float(bits) => Op::Const(Constant::F64(*bits)),
            ExprKind::Bool(value) => Op::Const(Constant::Bool(*value)),
            ExprKind::Str(value) => Op::Const(Constant::Str(value.clone())),
            ExprKind::Name(_) => Op::Load(self.slot(node.span)),
            ExprKind::Call { name, args } if Type::conversion(&name.text).is_some() => {
                let value = self.value(&args[0]);
                match name.text.as_str() {
                    "u8" => Op::Narrow(value),
                    "f64" => Op::Round(value),
                    _ if self.facts.types[&args[0].span] == Type::F64 => Op::Truncate(value),
                    _ => Op::Widen(value),
                }
            }
            ExprKind::Call { name, args } => {
                let args = self.arguments(&name.text, args);
                self.called(&name.text, args)
            }
            ExprKind::Field { base, .. } if self.facts.types[&base.span].any_length().is_some() => {
                Op::Length(self.reference(base))
            }
            ExprKind::Field { base, .. } if self.facts.types[&base.span].array().is_some() => {
                if !matches!(base.kind, ExprKind::Name(_)) {
                    self.reference(base);
                }
                let array = self.facts.types[&base.span].array().expect("checked above");
                Op::Const(Constant::I64(array.length.into()))
            }
            ExprKind::Index { .. } | ExprKind::Field { .. } => Op::Read(self.reference(node)),
            ExprKind::Array(_) | ExprKind::Make { .. } | ExprKind::Fill { .. } | ExprKind::Lend(_) => {
                unreachable!("a value with parts is made in a place")
            }
            ExprKind::Unary { op, operand } => {
                let operand = self.value(operand);
                match *op {
                    "!" => Op::Not(operand),
                    _ if self.facts.types[&node.span] == Type::F64 => Op::NegFraction(operand),
                    _ => Op::Neg(operand),
                }
            }
            ExprKind::Binary { op: op @ ("&&" | "||"), left, right } => {
                return self.short_circuit(node.span, op, left, right);
            }
            ExprKind::Binary { op, left, right } => {
                let left = self.value(left);
                let right = self.value(right);
                if self.facts.types[&node.span] == Type::F64 {
                    Op::Fraction(binary(op), left, right)
                } else {
                    Op::Binary(binary(op), left, right)
                }
            }
        };
        self.compute(op, self.facts.types[&node.span].clone(), node.span)
    }

    /// A call whose result, if any, is not used.
    fn call(&mut self, node: &Expr) {
        let ExprKind::Call { name, args } = &node.kind else { unreachable!("the parser builds a call") };
        if self.facts.types[&node.span] != Type::Unit {
            self.operand(node);
            return;
        }
        let args = self.arguments(&name.text, args);
        self.push(self.called(&name.text, args), None, node.span);
    }

    fn called(&self, name: &str, args: Vec<Register>) -> Op {
        if self.foreign.contains(name) { Op::Foreign(name.into(), args) } else { Op::Call(name.into(), args) }
    }

    fn short_circuit(&mut self, span: Span, op: &str, left: &Expr, right: &Expr) -> Register {
        let result = self.new_slot(op, Type::Bool);
        let register = self.value(left);
        self.push(Op::Store(result, register), None, span);
        let origin = self.here();
        let more = self.new_block();
        self.current = Some(more);
        let value = self.value(right);
        self.push(Op::Store(result, value), None, span);
        let after = self.new_block();
        self.end(End::Jump(after), span);
        let (then, otherwise) = if op == "&&" { (more, after) } else { (after, more) };
        self.end_block(origin, End::Branch { condition: register, then, otherwise }, left.span);
        self.current = Some(after);
        self.compute(Op::Load(result), Type::Bool, span)
    }
}

fn binary(op: &str) -> BinaryOp {
    match op {
        "+" => BinaryOp::Add,
        "-" => BinaryOp::Sub,
        "*" => BinaryOp::Mul,
        "/" => BinaryOp::Div,
        "%" => BinaryOp::Rem,
        "<" => BinaryOp::Lt,
        "<=" => BinaryOp::Le,
        ">" => BinaryOp::Gt,
        ">=" => BinaryOp::Ge,
        "==" => BinaryOp::Eq,
        "!=" => BinaryOp::Ne,
        other => unreachable!("the parser has no operator {other}"),
    }
}
