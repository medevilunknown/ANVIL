//! Lower a checked tree to IR, mirroring compiler/lowering.py. Operands are
//! evaluated left to right. Blocks, slots and registers are numbered in the
//! same order as in the bootstrap.

use std::collections::HashMap;

use crate::ast::{self, Expr, ExprKind, Program, Stmt, StmtKind, TypeNode};
use crate::checker::{Array, Facts, Type};
use crate::ir::{
    BinaryOp, Block, BlockId, Constant, End, Function, Instruction, Module, Op, Register, Slot, SlotId, Terminator,
};
use crate::source::Span;

/// The program must be the one the facts came from.
pub fn lower(program: &Program, facts: &Facts) -> Module {
    Module { functions: program.functions.iter().map(|f| function(f, facts)).collect() }
}

fn function(source: &ast::Function, facts: &Facts) -> Function {
    let mut lowerer = Lowerer {
        facts,
        slots: Vec::new(),
        bindings: HashMap::new(),
        blocks: Vec::new(),
        current: None,
        registers: 0,
    };
    for param in &source.params {
        lowerer.bind(&param.name, param.name_span(), written(&param.ty));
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
        result: source.result.as_ref().map_or(Type::Unit, written),
        slots: lowerer.slots,
        blocks: blocks.collect(),
        span: source.span,
    }
}

/// A type written in a program that was accepted.
fn written(node: &TypeNode) -> Type {
    Type::parse(node).expect("the checker accepts only known types")
}

#[derive(Default)]
struct OpenBlock {
    instructions: Vec<Instruction>,
    terminator: Option<Terminator>,
}

struct Lowerer<'a> {
    facts: &'a Facts,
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
            StmtKind::Let { name, value, .. } if self.array(value).is_some() => {
                let slot = self.bind(&name.text, name.span, self.facts.types[&value.span]);
                let place = self.address(slot, name.span);
                self.construct(value, place);
            }
            StmtKind::Let { name, value, .. } => {
                let register = self.value(value);
                let slot = self.bind(&name.text, name.span, self.facts.types[&value.span]);
                self.push(Op::Store(slot, register), None, node.span);
            }
            StmtKind::Assign { name, value } if self.array(value).is_some() => {
                let slot = self.slot(name.span);
                if matches!(value.kind, ExprKind::Name(_) | ExprKind::Fill { .. }) {
                    let place = self.address(slot, name.span);
                    self.construct(value, place);
                } else {
                    // A new array may be made from the elements of the old one, so it is finished first.
                    let source = self.reference(value);
                    let place = self.address(slot, name.span);
                    self.push(Op::Copy(place, source), None, node.span);
                }
            }
            StmtKind::AssignItem { name, index, value } => {
                let place = self.address(self.slot(name.span), name.span);
                let index = self.value(index);
                let value = self.value(value);
                self.push(Op::Set(place, index, value), None, node.span);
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
            StmtKind::Return(Some(value)) if self.array(value).is_some() => {
                // The caller gives the place for the result.
                let array = self.array(value).expect("checked above");
                let place = self.compute(Op::Result, Type::Ref(array), node.span);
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

    fn array(&self, node: &Expr) -> Option<Array> {
        self.facts.types[&node.span].array()
    }

    fn address(&mut self, slot: SlotId, span: Span) -> Register {
        let array = self.slots[slot].ty.array().expect("only arrays have their address taken");
        self.compute(Op::Address(slot), Type::Ref(array), span)
    }

    /// The value of an expression, or a reference to it if it is an array.
    fn operand(&mut self, node: &Expr) -> Register {
        if self.array(node).is_some() { self.reference(node) } else { self.value(node) }
    }

    /// Where an array is. One without a name gets a slot.
    fn reference(&mut self, node: &Expr) -> Register {
        if matches!(node.kind, ExprKind::Name(_)) {
            return self.address(self.slot(node.span), node.span);
        }
        let slot = self.new_slot("[]", self.facts.types[&node.span]);
        let place = self.address(slot, node.span);
        self.construct(node, place);
        place
    }

    /// Make the array that an expression describes in a place that it does not read.
    fn construct(&mut self, node: &Expr, place: Register) {
        match &node.kind {
            ExprKind::Array(items) => {
                for (n, item) in items.iter().enumerate() {
                    let value = self.value(item);
                    self.push(Op::Put(place, value, n), None, item.span);
                }
            }
            ExprKind::Fill { value, .. } => {
                let value = self.value(value);
                self.push(Op::Fill(place, value), None, node.span);
            }
            ExprKind::Call { name, args } => {
                let mut args: Vec<_> = args.iter().map(|arg| self.operand(arg)).collect();
                args.push(place);
                self.push(Op::Call(name.text.clone(), args), None, node.span);
            }
            _ => {
                let source = self.reference(node);
                self.push(Op::Copy(place, source), None, node.span);
            }
        }
    }

    /// Lower an expression that produces something other than an array, which the checker ensures
    /// everywhere except in a call statement.
    fn value(&mut self, node: &Expr) -> Register {
        let op = match &node.kind {
            ExprKind::Int(value) => Op::Const(Constant::I64(*value)),
            ExprKind::Bool(value) => Op::Const(Constant::Bool(*value)),
            ExprKind::Str(value) => Op::Const(Constant::Str(value.clone())),
            ExprKind::Name(_) => Op::Load(self.slot(node.span)),
            ExprKind::Call { name, args } => {
                Op::Call(name.text.clone(), args.iter().map(|arg| self.operand(arg)).collect())
            }
            ExprKind::Index { base, index } => {
                let base = self.reference(base);
                Op::Item(base, self.value(index))
            }
            ExprKind::Field { base, .. } => {
                let array = self.array(base).expect("only arrays have a field");
                if !matches!(base.kind, ExprKind::Name(_)) {
                    self.reference(base);
                }
                Op::Const(Constant::I64(array.length.into()))
            }
            ExprKind::Array(_) | ExprKind::Fill { .. } => unreachable!("an array is made in a place"),
            ExprKind::Unary { op, operand } => {
                let operand = self.value(operand);
                if *op == "-" { Op::Neg(operand) } else { Op::Not(operand) }
            }
            ExprKind::Binary { op: op @ ("&&" | "||"), left, right } => {
                return self.short_circuit(node.span, op, left, right);
            }
            ExprKind::Binary { op, left, right } => {
                let left = self.value(left);
                let right = self.value(right);
                Op::Binary(binary(op), left, right)
            }
        };
        self.compute(op, self.facts.types[&node.span], node.span)
    }

    /// A call whose result, if any, is not used.
    fn call(&mut self, node: &Expr) {
        let ExprKind::Call { name, args } = &node.kind else { unreachable!("the parser builds a call") };
        if self.facts.types[&node.span] != Type::Unit {
            self.operand(node);
            return;
        }
        let args = args.iter().map(|arg| self.operand(arg)).collect();
        self.push(Op::Call(name.text.clone(), args), None, node.span);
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
