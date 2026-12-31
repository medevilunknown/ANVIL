//! Lower a checked tree to IR, mirroring compiler/lowering.py. Operands are
//! evaluated left to right. Blocks, slots and registers are numbered in the
//! same order as in the bootstrap.

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::ast::{self, Expr, ExprKind, Program, Stmt, StmtKind};
use crate::checker::Facts;
use crate::effects::Effect;
use crate::layout::{owned_parts, shared, Owned, Type, SQUARE_ROOT};
use crate::modules::{EXPECT, IS_OPEN, OPENING, PROBLEM, READ, STANDARD, STOP, WRITE};
use crate::ir::{
    owned, BinaryOp, Block, BlockId, Constant, End, Extern, Function, Instruction, Module, Op, Register, Slot, SlotId, Struct, Terminator, UNNAMED,
};
use crate::source::Span;

/// The program must be the one the facts came from.
pub fn lower(program: &Program, facts: &Facts) -> Module {
    let enums: HashSet<_> = program.enums.iter().filter(|e| !e.is_composite()).map(|e| e.name.text.as_str()).collect();
    let slots = |s: &ast::Struct| {
        s.fields.iter().map(|f| Slot { name: f.name.clone(), ty: Type::parse(&f.ty).in_ir(&enums) }).collect()
    };
    let mut structs: Vec<_> =
        program.structs.iter().map(|s| Struct { name: s.name.text.clone(), fields: slots(s) }).collect();
    let numbered = |s: &'_ Struct| s.fields.iter().enumerate().map(|(n, f)| (f.name.clone(), (n, f.ty.clone()))).collect();
    let mut fields: Fields = structs.iter().map(|s| (s.name.clone(), numbered(s))).collect();
    for item in program.enums.iter().filter(|e| e.is_composite()) {
        let types = |case: &ast::Case| case.fields.iter().map(|f| Type::parse(&f.ty).in_ir(&enums)).collect();
        let (types, places) = shared(&item.cases.iter().map(types).collect::<Vec<_>>());
        for (case, taken) in item.cases.iter().zip(places) {
            let numbered = case.fields.iter().zip(taken).map(|(f, n)| (f.name.clone(), (n, types[n].clone())));
            fields.insert(of_case(&item.name.text, &case.name.text), numbered.collect());
        }
        let name = |n| if n == 0 { "case".into() } else { format!("field{n}") };
        let slots = types.into_iter().enumerate().map(|(n, ty)| Slot { name: name(n), ty }).collect();
        structs.push(Struct { name: item.name.text.clone(), fields: slots });
    }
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
    let read = [Type::File, Type::Any(Type::U8.into()), Type::I64].map(|ty| (ty, false));
    params.insert(WRITE, [&read[..], &[(Type::I64, false)]].concat());
    params.insert(READ, read.into());
    params.extend(OPENING.map(|name| (name, vec![(Type::Any(Type::U8.into()), false)])));
    params.extend([IS_OPEN, PROBLEM].map(|name| (name, vec![(Type::File, false)])));
    let owning = owned(&structs);
    let places = |s: &Struct| (0..s.fields.len()).filter(|n| !owned_parts(&s.fields[*n].ty, &owning).is_empty()).collect();
    let owners = structs[program.structs.len()..].iter().map(|s| (s.name.clone(), places(s))).collect();
    let known =
        Known { facts, enums: &enums, fields: &fields, foreign: &foreign, params: &params, owning: &owning, owners: &owners };
    let functions = program.functions.iter().map(|f| function(f, known)).collect();
    Module { externs: externs.collect(), structs, functions }
}

/// The types of the parameters of each function, and whether it takes the array for good.
type Params<'a> = HashMap<&'a str, Vec<(Type, bool)>>;

fn types(params: &[ast::Param]) -> Vec<(Type, bool)> {
    params.iter().map(|p| (Type::parse(&p.ty), p.taken)).collect()
}

/// The number and type of each field, by the names of the structure, or of the enumeration and the case, and the field.
type Fields = HashMap<String, HashMap<String, (usize, Type)>>;

fn of_case(owner: &str, case: &str) -> String {
    format!("{owner}.{case}")
}

/// What is known about the whole program.
#[derive(Clone, Copy)]
struct Known<'a> {
    facts: &'a Facts,
    enums: &'a HashSet<&'a str>,
    fields: &'a Fields,
    /// The names of the C functions.
    foreign: &'a HashSet<&'a str>,
    params: &'a Params<'a>,
    /// The structures that own an array.
    owning: &'a Owned,
    owners: &'a Owners,
}

/// The places in each enumeration that own something.
type Owners = HashMap<String, Vec<usize>>;

fn function(source: &ast::Function, Known { facts, enums, fields, foreign, params, owning, owners }: Known) -> Function {
    let mut lowerer = Lowerer {
        facts,
        enums,
        fields,
        foreign,
        params,
        owning,
        owners,
        seen: HashMap::new(),
        slots: Vec::new(),
        bindings: HashMap::new(),
        blocks: Vec::new(),
        current: None,
        registers: 0,
        lent: source.params.len(),
        full: BTreeSet::new(),
    };
    for param in &source.params {
        let slot = lowerer.bind(&param.name, param.name_span(), Type::parse(&param.ty));
        if param.taken {
            lowerer.full.insert(slot);
        }
    }
    let entry = lowerer.new_block();
    lowerer.current = Some(entry);
    lowerer.statements(&source.body);
    if lowerer.current.is_some() {
        lowerer.free(lowerer.full.clone(), closing(source.body.span));
        lowerer.end(End::Return(None), source.body.span);
    }
    let blocks = lowerer.blocks.into_iter().map(|block| Block {
        instructions: block.instructions,
        terminator: block.terminator.expect("every block is ended"),
    });
    Function {
        name: source.name.text.clone(),
        params: source.params.len(),
        takes: source.params.iter().map(|p| p.taken).collect(),
        lends: source.params.iter().map(|p| p.mutable).collect(),
        result: source.result.as_ref().map_or(Type::Unit, |ty| Type::parse(ty).in_ir(enums)),
        slots: lowerer.slots,
        blocks: blocks.collect(),
        span: source.span,
        test: source.test,
    }
}

#[derive(Default)]
struct OpenBlock {
    instructions: Vec<Instruction>,
    terminator: Option<Terminator>,
}

struct Lowerer<'a> {
    facts: &'a Facts,
    /// The names of the enumerations, which are bytes from here on.
    enums: &'a HashSet<&'a str>,
    fields: &'a Fields,
    /// The names of the C functions.
    foreign: &'a HashSet<&'a str>,
    params: &'a Params<'a>,
    owning: &'a Owned,
    owners: &'a Owners,
    /// Where the arrays are that a block of a match only looks at, by the span that declares the variable.
    seen: HashMap<Span, Register>,
    slots: Vec<Slot>,
    /// Slots by the span that declares the binding.
    bindings: HashMap<Span, SlotId>,
    blocks: Vec<OpenBlock>,
    /// The block being filled. None after a return.
    current: Option<BlockId>,
    registers: usize,
    /// How many slots are parameters.
    lent: usize,
    /// The slots that hold an array, or a structure with one, which has to be freed.
    full: Slots,
}

type Slots = BTreeSet<SlotId>;

/// The closing brace of a block or a statement.
fn closing(span: Span) -> Span {
    Span::new(span.end - 1, span.end)
}

impl Lowerer<'_> {
    fn in_ir(&self, ty: Type) -> Type {
        if self.enums.is_empty() { ty } else { ty.in_ir(self.enums) }
    }

    fn new_slot(&mut self, name: &str, ty: Type) -> SlotId {
        self.slots.push(Slot { name: name.into(), ty: self.in_ir(ty) });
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
        self.push(op, Some((register, self.in_ir(ty))), span);
        register
    }

    /// Free the arrays in these slots, the last one first.
    fn free(&mut self, slots: Slots, span: Span) {
        for slot in slots.into_iter().rev() {
            self.push(Op::Free(slot), None, span);
            self.full.remove(&slot);
        }
    }

    /// Free the arrays without a name in the slots from the first one on.
    fn free_unnamed(&mut self, first: SlotId, span: Span) {
        let unnamed = self.full.range(first..).copied().filter(|n| self.slots[*n].name == UNNAMED).collect();
        self.free(unnamed, span);
    }

    fn statements(&mut self, block: &ast::Block) {
        let first = self.slots.len();
        for statement in &block.statements {
            let before = self.slots.len();
            self.statement(statement);
            if self.current.is_some() {
                self.free_unnamed(before, statement.span);
            }
        }
        if self.current.is_some() {
            self.free(self.full.range(first..).copied().collect(), closing(block.span));
        }
    }

    /// A value without parts, after freeing what was made only for it.
    fn condition(&mut self, node: &Expr) -> Register {
        let first = self.slots.len();
        let value = self.value(node);
        self.free_unnamed(first, node.span);
        value
    }

    /// Return, after freeing every array that is left.
    fn finish(&mut self, value: Option<Register>, span: Span) {
        self.free(self.full.clone(), span);
        self.end(End::Return(value), span);
    }

    /// Whether a value owns an array: it is one of any length, or a structure with one inside.
    fn owns(&self, node: &Expr) -> bool {
        match &self.facts.types[&node.span] {
            Type::Any(_) | Type::File => true,
            Type::Struct(name) => self.owning.contains_key(name),
            _ => false,
        }
    }

    fn is_unsized(&self, node: &Expr) -> bool {
        self.facts.types[&node.span].any_length().is_some()
    }

    /// Give an array to a slot, after freeing the one it has.
    fn give(&mut self, slot: SlotId, value: Register, span: Span) {
        if self.full.contains(&slot) {
            self.free(Slots::from([slot]), span);
        }
        self.push(Op::Store(slot, value), None, span);
        self.full.insert(slot);
    }

    fn statement(&mut self, node: &Stmt) {
        match &node.kind {
            StmtKind::Let { name, value, .. } if self.is_unsized(value) => {
                let register = self.owned(value);
                let slot = self.bind(&name.text, name.span, self.facts.types[&value.span].clone());
                self.give(slot, register, node.span);
            }
            StmtKind::Assign { name, value } if self.is_unsized(value) => {
                let register = self.owned(value);
                self.give(self.slot(name.span), register, node.span);
            }
            StmtKind::Assign { name, value } if self.owns(value) => {
                self.exchange_variable(self.slot(name.span), name.span, value, node.span);
            }
            StmtKind::Let { name, value, .. } if self.is_composite(value) => {
                let slot = self.bind(&name.text, name.span, self.facts.types[&value.span].clone());
                let place = self.address(slot, name.span);
                self.construct(value, place);
                if self.owns(value) {
                    self.full.insert(slot);
                }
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
            StmtKind::AssignPlace { place, value } if self.owns(value) => self.exchange(place, value, node.span),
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
            StmtKind::Match { value, arms, otherwise } => self.matched(node.span, value, arms, otherwise.as_ref()),
            StmtKind::While { condition, body } => {
                let head = self.new_block();
                let before = self.full.clone();
                self.end(End::Jump(head), node.span);
                self.current = Some(head);
                let register = self.condition(condition);
                let (inside, after) = (self.new_block(), self.new_block());
                self.end(End::Branch { condition: register, then: inside, otherwise: after }, condition.span);
                self.current = Some(inside);
                let leaving = self.full.clone();
                self.statements(body);
                if self.current.is_some() {
                    // A variable that was empty before the loop is empty before every round.
                    self.free(&self.full - &before, closing(body.span));
                    self.end(End::Jump(head), node.span);
                }
                self.full = leaving;
                self.current = Some(after);
            }
            StmtKind::Return(Some(value)) if self.is_unsized(value) => {
                let register = self.owned(value);
                self.finish(Some(register), node.span);
            }
            StmtKind::Return(Some(value)) if self.is_composite(value) => {
                // The caller gives the place for the result.
                let place = self.compute(Op::Result, self.facts.types[&value.span].clone().reference(), node.span);
                self.construct(value, place);
                self.finish(None, node.span);
            }
            StmtKind::Return(value) => {
                let register = value.as_ref().map(|value| self.value(value));
                self.finish(register, node.span);
            }
        }
    }

    fn conditional(&mut self, span: Span, condition: &Expr, then: &ast::Block, otherwise: Option<&ast::Block>) {
        let register = self.condition(condition);
        let origin = self.here();
        let before = self.full.clone();
        // Blocks that continue after the statement, with the slots that are full there and where they end.
        let mut exits = Vec::new();
        let then_block = self.new_block();
        self.current = Some(then_block);
        self.statements(then);
        exits.extend(self.current.map(|block| (block, self.full.clone(), closing(then.span))));
        // Without an else, what the first branch gives away still needs a block where it is freed.
        let given_away = !exits.is_empty() && !before.is_subset(&self.full);
        let mut both = before.clone();
        self.full = before;
        let other_block = (otherwise.is_some() || given_away).then(|| {
            let block = self.new_block();
            self.current = Some(block);
            if let Some(otherwise) = otherwise {
                self.statements(otherwise);
            }
            exits.extend(self.current.map(|block| (block, self.full.clone(), closing(span))));
            block
        });
        if other_block.is_some() {
            both = exits.first().map_or(Slots::new(), |(_, full, _)| full.clone());
        }
        both = exits.iter().fold(both, |both, (_, full, _)| &both & full);
        for (block, full, span) in &exits {
            self.current = Some(*block);
            self.full = full.clone();
            self.free(full - &both, *span);
        }
        self.full = both;
        // The join block exists only when some path reaches it.
        self.current = (other_block.is_none() || !exits.is_empty()).then(|| self.new_block());
        let end = End::Branch {
            condition: register,
            then: then_block,
            otherwise: other_block.or(self.current).expect("a missing else continues after the statement"),
        };
        self.end_block(origin, end, condition.span);
        if let Some(after) = self.current {
            for (block, ..) in exits {
                self.end_block(block, End::Jump(after), span);
            }
        }
    }

    /// Compare with one case after the other. The last block needs no comparison, because the checker found every case.
    fn matched(&mut self, span: Span, value: &Expr, arms: &[ast::Arm], otherwise: Option<&ast::Block>) {
        let ty = self.facts.types[&value.span].clone();
        let mut given = None;
        let (whole, value) = if ty.is_composite() {
            let whole = if matches!(value.kind, ExprKind::Move(_)) {
                given = Some(self.root(value));
                self.given(value)
            } else {
                self.reference(value)
            };
            let case = self.tag(whole, value.span);
            (Some(whole), self.compute(Op::Read(case), Type::U8, value.span))
        } else {
            (None, self.condition(value))
        };
        let (before, mut exits) = (self.full.clone(), Vec::new());
        let last = arms.len() + usize::from(otherwise.is_some()) - 1;
        let blocks = arms.iter().map(|arm| (Some(arm), &arm.body)).chain(otherwise.map(|block| (None, block)));
        for (at, (arm, body)) in blocks.enumerate() {
            let mut other = None;
            if let Some(name) = arm.map(|arm| arm.name.span).filter(|_| at < last) {
                let case = self.case(self.facts.cases[&name], name);
                let condition = self.compute(Op::Binary(BinaryOp::Eq, value, case), Type::Bool, name);
                let (then, otherwise) = (self.new_block(), self.new_block());
                self.end(End::Branch { condition, then, otherwise }, name);
                self.current = Some(then);
                other = Some(otherwise);
            }
            self.full = before.clone();
            let mut owned = Slots::new();
            if let (Some(arm), Some(whole), Type::Struct(owner)) = (arm, whole, &ty) {
                owned = self.parts(arm, whole, owner, given);
            }
            if let (Some(slot), true) = (given, owned.is_empty()) {
                // The block gets no array, so this is the end of the value.
                let start = Span::new(body.span.start, body.span.start + 1);
                self.free(Slots::from([slot]), arm.map_or(start, |arm| arm.name.span));
            }
            self.statements(body);
            if self.current.is_some() {
                self.free(&owned & &self.full, closing(body.span));
            }
            exits.extend(self.current.map(|block| (block, self.full.clone(), closing(body.span))));
            if other.is_some() {
                self.current = other;
            }
        }
        let both = exits.iter().map(|(_, full, _)| full.clone()).reduce(|both, full| &both & &full).unwrap_or_default();
        for (block, full, end) in &exits {
            self.current = Some(*block);
            self.full = full.clone();
            self.free(full - &both, *end);
        }
        self.full = both;
        self.current = None;
        // The join block exists only when some path reaches it.
        if !exits.is_empty() {
            let after = self.new_block();
            for (block, ..) in exits {
                self.end_block(block, End::Jump(after), span);
            }
            self.current = Some(after);
        }
    }

    /// Give a block the fields of its case, and return the slots that own something. given is the slot of a value that ends here.
    fn parts(&mut self, arm: &ast::Arm, whole: Register, owner: &str, given: Option<SlotId>) -> Slots {
        let case = of_case(owner, &arm.name.text);
        let fields = self.fields;
        let owns = |part: &&ast::Name| !owned_parts(&fields[&case][&part.text].1, self.owning).is_empty();
        let (owned, copied): (Vec<_>, Vec<_>) = arm.parts.iter().partition(owns);
        // Copies first, because a value is read only while it is whole.
        self.taken(&copied, whole, &case);
        let Some(given) = given else {
            for part in owned {
                let place = self.field(whole, &case, &part.text, part.span);
                self.seen.insert(part.span, place);
            }
            return Slots::new();
        };
        let mut slots = Slots::new();
        for part in &owned {
            let (number, ty) = fields[&case][&part.text].clone();
            let slot = self.bind(&part.text, part.span, ty.clone());
            if ty.any_length().is_some() {
                let value = self.compute(Op::Get(whole, number), ty, part.span);
                self.push(Op::Store(slot, value), None, part.span);
            } else {
                let to = self.address(slot, part.span);
                let from = self.field(whole, &case, &part.text, part.span);
                self.push(Op::Move(to, from), None, part.span);
            }
            slots.insert(slot);
        }
        self.full.extend(&slots);
        if !owned.is_empty() && owned.len() < self.owners[owner].len() {
            // The places of other cases are empty arrays. They end like any other, so nothing depends on the case.
            for part in owned {
                self.push(Op::Empty(whole, fields[&case][&part.text].0), None, arm.name.span);
            }
            self.push(Op::Free(given), None, arm.name.span);
        }
        slots
    }

    /// Copy fields of a case to variables. The value they are in can change while the block runs.
    fn taken(&mut self, parts: &[&ast::Name], whole: Register, case: &str) {
        for part in parts {
            let place = self.field(whole, case, &part.text, part.span);
            let ty = self.fields[case][&part.text].1.clone();
            let slot = self.bind(&part.text, part.span, ty.clone());
            if ty.is_composite() {
                let to = self.address(slot, part.span);
                self.push(Op::Copy(to, place), None, part.span);
            } else {
                let value = self.compute(Op::Read(place), ty, part.span);
                self.push(Op::Store(slot, value), None, part.span);
            }
        }
    }

    /// Where a value with fields has the number of its case.
    fn tag(&mut self, place: Register, span: Span) -> Register {
        self.compute(Op::Part(place, 0), Type::U8.reference(), span)
    }

    /// Write which case a value with fields has. Places for arrays that it does not use get empty ones.
    fn set_case(&mut self, place: Register, number: usize, span: Span, owner: &str, used: &[usize]) {
        let tag = self.tag(place, span);
        let case = self.case(number, span);
        self.push(Op::Write(tag, case), None, span);
        for other in self.owners[owner].iter().filter(|other| !used.contains(other)) {
            self.push(Op::Empty(place, *other), None, span);
        }
    }

    fn case(&mut self, number: usize, span: Span) -> Register {
        let number = i64::try_from(number).expect("the checker limits the cases");
        let number = self.compute(Op::Const(Constant::I64(number)), Type::I64, span);
        self.compute(Op::Narrow(number), Type::U8, span)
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
            // What a match looks at has no slot.
            ExprKind::Name(_) => self.bindings.get(&self.facts.uses[&node.span]) == Some(&slot),
            ExprKind::Field { .. } if self.facts.cases.contains_key(&node.span) => false,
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

    /// Give a field another array, or another structure that owns one. The old value is freed after the new is finished.
    fn exchange(&mut self, place: &Expr, value: &Expr, span: Span) {
        if !self.is_unsized(value) {
            let value = self.given(value);
            let place = self.reference(place);
            self.push(Op::Drop(place), None, span);
            return self.push(Op::Move(place, value), None, span);
        }
        let value = self.owned(value);
        let old = self.reference(place);
        self.push(Op::Drop(old), None, span);
        let ExprKind::Field { base, name, .. } = &place.kind else { unreachable!("no element owns an array") };
        let Type::Struct(owner) = &self.facts.types[&base.span] else { unreachable!("only a structure has such a field") };
        let number = self.fields[&**owner][&name.text].0;
        let base = self.reference(base);
        self.push(Op::Put(base, number, value), None, span);
    }

    /// The same for a variable with a structure.
    fn exchange_variable(&mut self, to: SlotId, name: Span, value: &Expr, span: Span) {
        let value = self.given(value);
        let place = self.address(to, name);
        if to < self.lent {
            // It was lent, so it belongs to the caller and is never empty.
            self.push(Op::Drop(place), None, span);
        } else {
            if self.full.contains(&to) {
                self.free(Slots::from([to]), span);
            }
            self.full.insert(to);
        }
        self.push(Op::Move(place, value), None, span);
    }

    /// A structure that owns an array, for a function or a place that takes it for good. A new one gets a slot.
    fn given(&mut self, node: &Expr) -> Register {
        let (slot, place) = if matches!(node.kind, ExprKind::Move(_) | ExprKind::Name(_)) {
            let slot = self.root(node);
            (slot, self.address(slot, node.span))
        } else {
            (self.slots.len(), self.reference(node))
        };
        self.full.remove(&slot);
        place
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
        let pairs = pairs.map(|(arg, (ty, taken))| {
            if *taken {
                return if ty.any_length().is_some() { self.owned(arg) } else { self.given(arg) };
            }
            let register = self.operand(arg);
            if ty.any_length().is_some() && self.facts.types[&arg.span].array().is_some() {
                self.compute(Op::View(register), ty.clone().reference(), arg.span)
            } else {
                register
            }
        });
        pairs.collect()
    }

    /// A register that owns an array of any length: a new one, the result of a call or that of a variable.
    fn owned(&mut self, node: &Expr) -> Register {
        let ty = self.facts.types[&node.span].clone();
        let op = match &node.kind {
            ExprKind::Move(_) | ExprKind::Name(_) => {
                let slot = self.root(node);
                self.full.remove(&slot);
                Op::Take(slot)
            }
            ExprKind::Call { name, args } => Op::Call(name.text.clone(), self.arguments(&name.text, args)),
            ExprKind::New { length: Some(length), value } => {
                let length = self.value(length);
                Op::New(length, self.operand(value))
            }
            ExprKind::New { length: None, value } => {
                let mut old = self.reference(value);
                if self.facts.types[&value.span].array().is_some() {
                    old = self.compute(Op::View(old), ty.clone().reference(), value.span);
                }
                Op::Clone(old)
            }
            _ => unreachable!("the checker finds an owner for every array"),
        };
        self.compute(op, ty, node.span)
    }

    /// Where an array, a structure or a part of one is. A new value gets a slot.
    fn reference(&mut self, node: &Expr) -> Register {
        match &node.kind {
            ExprKind::Lend(place) => return self.reference(place),
            ExprKind::Name(_) => {
                let seen = self.seen.get(&self.facts.uses[&node.span]).copied();
                return seen.unwrap_or_else(|| self.address(self.slot(node.span), node.span));
            }
            ExprKind::Index { base, index } => {
                let base = self.reference(base);
                let index = self.value(index);
                return self.compute(Op::Index(base, index), self.facts.types[&node.span].clone().reference(), node.span);
            }
            ExprKind::Field { .. } if self.facts.cases.contains_key(&node.span) => {}
            ExprKind::Field { base, .. } if self.facts.types[&base.span] == Type::Str => {
                let text = self.value(base);
                return self.compute(Op::Bytes(text), self.facts.types[&node.span].clone().reference(), node.span);
            }
            ExprKind::Field { base, name, .. } => {
                let place = self.reference(base);
                let Type::Struct(owner) = &self.facts.types[&base.span] else {
                    unreachable!("the length of an array has no place")
                };
                return self.field(place, owner, &name.text, node.span);
            }
            _ => {}
        }
        if self.is_unsized(node) {
            let value = self.owned(node);
            let slot = self.new_slot(UNNAMED, self.facts.types[&node.span].clone());
            self.give(slot, value, node.span);
            return self.address(slot, node.span);
        }
        let slot = self.new_slot(UNNAMED, self.facts.types[&node.span].clone());
        let place = self.address(slot, node.span);
        self.construct(node, place);
        if self.owns(node) {
            self.full.insert(slot);
        }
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
            ExprKind::Move(_) | ExprKind::Name(_) if self.owns(node) => {
                let source = self.given(node);
                self.push(Op::Move(place, source), None, node.span);
            }
            ExprKind::Array(items) => {
                for (n, item) in items.iter().enumerate() {
                    let ty = self.facts.types[&item.span].clone().reference();
                    let element = self.compute(Op::Part(place, n), ty, item.span);
                    self.initialize(element, item);
                }
            }
            ExprKind::Field { .. } if self.facts.cases.contains_key(&node.span) => {
                let Type::Struct(owner) = &self.facts.types[&node.span] else { unreachable!("a case with a place has parts") };
                self.set_case(place, self.facts.cases[&node.span], node.span, owner, &[]);
            }
            ExprKind::Make { name, case, fields } => {
                let mut owner = name.text.clone();
                if let Some(case) = case {
                    owner = of_case(&owner, &case.text);
                    let used: Vec<_> = fields.iter().map(|init| self.fields[&owner][&init.name.text].0).collect();
                    self.set_case(place, self.facts.cases[&case.span], case.span, &name.text, &used);
                }
                for init in fields {
                    if self.is_unsized(&init.value) {
                        let value = self.owned(&init.value);
                        let number = self.fields[&owner][&init.name.text].0;
                        self.push(Op::Put(place, number, value), None, init.span);
                        continue;
                    }
                    let part = self.field(place, &owner, &init.name.text, init.span);
                    self.initialize(part, &init.value);
                }
            }
            ExprKind::Fill { value, .. } => {
                let value = self.operand(value);
                self.push(Op::Fill(place, value), None, node.span);
            }
            ExprKind::Call { name, .. } if STANDARD.contains(&name.text.as_str()) => {
                let number = STANDARD.iter().position(|standard| *standard == name.text).expect("found above");
                self.push(Op::Standard(place, number), None, node.span);
            }
            ExprKind::Call { name, args } if OPENING.contains(&name.text.as_str()) => {
                let number = usize::from(name.text == OPENING[1]);
                let path = self.arguments(&name.text, args)[0];
                self.push(Op::OpenFile(place, path, number), None, node.span);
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
            ExprKind::Call { name, args } if name.text == SQUARE_ROOT => Op::SquareRoot(self.value(&args[0])),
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
            ExprKind::Field { .. } if self.facts.cases.contains_key(&node.span) => {
                return self.case(self.facts.cases[&node.span], node.span);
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
            ExprKind::Array(_) | ExprKind::Make { .. } | ExprKind::Fill { .. } | ExprKind::Lend(_)
            | ExprKind::Move(_) | ExprKind::New { .. } => {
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
        if name.text == STOP {
            let status = self.value(&args[0]);
            self.push(Op::Stop(status), None, node.span);
            return;
        }
        if name.text == EXPECT {
            return self.expect(&args[0], node.span);
        }
        let args = self.arguments(&name.text, args);
        self.push(self.called(&name.text, args), None, node.span);
    }

    fn expect(&mut self, condition: &Expr, span: Span) {
        let (value, compared) = match &condition.kind {
            // The numbers of cases would say nothing in a message.
            ExprKind::Binary { op, left, right }
                if matches!(*op, "==" | "!=" | "<" | "<=" | ">" | ">=")
                    && !matches!(self.facts.types[&left.span], Type::Enum(_)) =>
            {
                let left = self.value(left);
                let right = self.value(right);
                let op = binary(op);
                (self.compute(Op::Binary(op, left, right), Type::Bool, condition.span), Some((op, left, right)))
            }
            _ => (self.value(condition), None),
        };
        self.push(Op::Expect(value, compared), None, span);
    }

    fn called(&self, name: &str, args: Vec<Register>) -> Op {
        match (name, &args[..]) {
            (IS_OPEN, &[file]) => Op::IsOpen(file),
            (PROBLEM, &[file]) => Op::Problem(file),
            (READ, &[file, bytes, from]) => Op::ReadFile(file, bytes, from),
            (WRITE, &[file, bytes, from, to]) => Op::WriteFile(file, bytes, from, to),
            _ if self.foreign.contains(name) => Op::Foreign(name.into(), args),
            _ => Op::Call(name.into(), args),
        }
    }

    fn short_circuit(&mut self, span: Span, op: &str, left: &Expr, right: &Expr) -> Register {
        let result = self.new_slot(op, Type::Bool);
        let register = self.value(left);
        self.push(Op::Store(result, register), None, span);
        let origin = self.here();
        let more = self.new_block();
        self.current = Some(more);
        let value = self.condition(right);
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
