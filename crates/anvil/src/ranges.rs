//! Find the checks that can never fail, mirroring compiler/ranges.py.
//!
//! This follows the control flow graph of one function at a time. A state gives the smallest and largest value of
//! each i64 slot at one point. A slot that is missing can have any value. Only a store changes an i64 slot, because
//! nothing can refer to one.

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::ir::{BinaryOp, Block, BlockId, Constant, End, Function, Instruction, Op, Register, SlotId};
use crate::layout::Type;

/// Wide enough for the exact result of any operation on two i64.
type Range = (i128, i128);
type State = HashMap<SlotId, Range>;

const LOW: i128 = i64::MIN as i128;
const HIGH: i128 = i64::MAX as i128;
const ANY: Range = (LOW, HIGH);
/// After this many changes at the start of a loop, a range that still grows can have any value on that side.
const PATIENCE: usize = 16;
/// A function with more blocks times i64 slots, or one that takes more steps per block, keeps its checks.
const LARGEST: usize = 100_000;
const STEPS: usize = 100;

/// The registers of the instructions whose check never fails.
pub fn unneeded(function: &Function) -> HashSet<Register> {
    let blocks = &function.blocks;
    let numbers = function.slots.iter().filter(|slot| slot.ty == Type::I64).count();
    if numbers * blocks.len() > LARGEST {
        return HashSet::new();
    }
    let items = || blocks.iter().flat_map(|block| &block.instructions);
    let types: Types = items().filter_map(|item| item.result.as_ref().map(|(register, ty)| (*register, ty))).collect();
    // A range that grows moves to the next of these, so that the analysis ends.
    let mut mentioned = BTreeSet::from([LOW, 0, HIGH]);
    for item in items() {
        if let Op::Const(Constant::I64(value)) = item.op {
            let value = i128::from(value);
            mentioned.extend([value - 1, value, value + 1].into_iter().filter(|n| LOW < *n && *n < HIGH));
        }
    }
    let mut states: Vec<Option<State>> = vec![None; blocks.len()];
    let mut changes = vec![0; blocks.len()];
    let mut waiting = BTreeSet::from([0]);
    states[0] = Some(State::new());
    for _ in 0..STEPS * blocks.len() {
        let Some(n) = waiting.pop_first() else { break };
        let state = states[n].clone().expect("a waiting block was reached");
        for (to, state) in Walk::new(&types, state).run(&blocks[n]) {
            let Some(old) = &states[to] else {
                states[to] = Some(state);
                waiting.insert(to);
                continue;
            };
            let mut joined = State::new();
            for (slot, (mut low, mut high)) in old {
                let Some(other) = state.get(slot) else { continue };
                // Every loop has an edge to the same or an earlier block.
                if to <= n {
                    if other.0 < low {
                        low = if changes[to] >= PATIENCE { LOW } else { *mentioned.range(..=other.0).next_back().expect("LOW") };
                    }
                    if other.1 > high {
                        high = if changes[to] >= PATIENCE { HIGH } else { *mentioned.range(other.1..).next().expect("HIGH") };
                    }
                } else {
                    (low, high) = (low.min(other.0), high.max(other.1));
                }
                if (low, high) != ANY {
                    joined.insert(*slot, (low, high));
                }
            }
            if joined != *old {
                states[to] = Some(joined);
                changes[to] += usize::from(to <= n);
                waiting.insert(to);
            }
        }
    }
    if !waiting.is_empty() {
        return HashSet::new();
    }
    let mut found = HashSet::new();
    for (block, state) in blocks.iter().zip(states) {
        if let Some(state) = state {
            let mut walk = Walk::new(&types, state);
            walk.run(block);
            found.extend(walk.unneeded);
        }
    }
    found
}

type Types<'a> = HashMap<Register, &'a Type>;

/// Follows the instructions of one block.
struct Walk<'a> {
    types: &'a Types<'a>,
    state: State,
    /// Of i64 registers, and of u8 registers made from one.
    ranges: HashMap<Register, Range>,
    /// How often each slot was changed.
    stores: HashMap<SlotId, usize>,
    /// The slot that had the value of a register, after that many changes.
    holds: HashMap<Register, (SlotId, usize)>,
    /// The comparison that a bool register is the result of.
    conditions: HashMap<Register, (BinaryOp, Register, Register)>,
    unneeded: HashSet<Register>,
}

impl<'a> Walk<'a> {
    fn new(types: &'a Types<'a>, state: State) -> Self {
        Walk {
            types,
            state,
            ranges: HashMap::new(),
            stores: HashMap::new(),
            holds: HashMap::new(),
            conditions: HashMap::new(),
            unneeded: HashSet::new(),
        }
    }

    fn range(&self, register: Register) -> Range {
        self.ranges.get(&register).copied().unwrap_or(ANY)
    }

    fn changes(&self, slot: SlotId) -> usize {
        self.stores.get(&slot).copied().unwrap_or(0)
    }

    /// Use that a register is between two numbers. False if it cannot be.
    fn narrow(&mut self, register: Register, low: i128, high: i128) -> bool {
        let old = self.range(register);
        let new = (low.max(old.0), high.min(old.1));
        self.ranges.insert(register, new);
        if let Some((slot, stores)) = self.holds.get(&register).copied() {
            if stores == self.changes(slot) && new != ANY {
                let old = self.state.get(&slot).copied().unwrap_or(ANY);
                self.state.insert(slot, (new.0.max(old.0), new.1.min(old.1)));
            }
        }
        new.0 <= new.1
    }

    /// The state for each block that can come next.
    fn run(&mut self, block: &Block) -> Vec<(BlockId, State)> {
        if !block.instructions.iter().all(|item| self.instruction(item)) {
            return Vec::new();
        }
        let end = &block.terminator.end;
        let (condition, then, otherwise) = match *end {
            End::Jump(to) => return vec![(to, self.state.clone())],
            End::Return(_) => return Vec::new(),
            End::Branch { condition, then, otherwise } => (condition, then, otherwise),
        };
        let Some((op, left, right)) = self.conditions.get(&condition).copied() else {
            return vec![(then, self.state.clone()), (otherwise, self.state.clone())];
        };
        let (before, ranges) = (self.state.clone(), self.ranges.clone());
        let mut after = Vec::new();
        for (to, known) in [(then, op), (otherwise, negated(op))] {
            (self.state, self.ranges) = (before.clone(), ranges.clone());
            if self.compare(known, left, right) {
                after.push((to, self.state.clone()));
            }
        }
        after
    }

    /// Use that a comparison holds. False if it cannot.
    fn compare(&mut self, op: BinaryOp, left: Register, right: Register) -> bool {
        let (a, b) = (self.range(left), self.range(right));
        match op {
            BinaryOp::Gt => self.compare(BinaryOp::Lt, right, left),
            BinaryOp::Ge => self.compare(BinaryOp::Le, right, left),
            BinaryOp::Lt => self.narrow(left, LOW, b.1 - 1) && self.narrow(right, a.0 + 1, HIGH),
            BinaryOp::Le => self.narrow(left, LOW, b.1) && self.narrow(right, a.0, HIGH),
            BinaryOp::Eq => self.narrow(left, b.0, b.1) && self.narrow(right, a.0, a.1),
            _ => self.differ(left, a, b) && self.differ(right, b, a),
        }
    }

    fn differ(&mut self, register: Register, own: Range, other: Range) -> bool {
        if other.0 != other.1 {
            return true;
        }
        self.narrow(register, own.0 + i128::from(own.0 == other.0), own.1 - i128::from(own.1 == other.0))
    }

    /// False if the program always stops here.
    fn instruction(&mut self, item: &Instruction) -> bool {
        let Some((register, _)) = item.result else {
            if let Op::Store(slot, value) = item.op {
                if *self.types[&value] == Type::I64 {
                    let stores = self.changes(slot) + 1;
                    self.stores.insert(slot, stores);
                    self.holds.insert(value, (slot, stores));
                    match self.range(value) {
                        ANY => self.state.remove(&slot),
                        range => self.state.insert(slot, range),
                    };
                }
            }
            return true;
        };
        let (low, high, safe) = match &item.op {
            Op::Const(Constant::I64(value)) => {
                self.ranges.insert(register, (i128::from(*value), i128::from(*value)));
                return true;
            }
            Op::Load(slot) if *self.types[&register] == Type::I64 => {
                self.ranges.insert(register, self.state.get(slot).copied().unwrap_or(ANY));
                self.holds.insert(register, (*slot, self.changes(*slot)));
                return true;
            }
            Op::Not(value) => {
                if let Some((op, left, right)) = self.conditions.get(value).copied() {
                    self.conditions.insert(register, (negated(op), left, right));
                }
                return true;
            }
            Op::Index(place, index) => {
                let Type::Ref(ty) = self.types[place] else { unreachable!("the validator accepts only references") };
                // The length of an array that can have any is at most the largest number.
                let length = ty.array().map(|array| i128::from(array.length));
                let (low, high) = self.range(*index);
                if length.is_some_and(|length| 0 <= low && high < length) {
                    self.unneeded.insert(register);
                }
                return self.narrow(*index, 0, length.unwrap_or(HIGH) - 1);
            }
            Op::Length(_) => {
                self.ranges.insert(register, (0, HIGH));
                return true;
            }
            Op::Narrow(value) => {
                let (low, high) = self.range(*value);
                if 0 <= low && high <= 255 {
                    self.unneeded.insert(register);
                }
                self.ranges.insert(register, (low.max(0), high.min(255)));
                return self.narrow(*value, 0, 255);
            }
            Op::Widen(value) => {
                let (low, high) = self.range(*value);
                self.ranges.insert(register, (low.max(0), high.min(255)));
                return true;
            }
            Op::Neg(value) => {
                let (low, high) = self.range(*value);
                (-high, -low, true)
            }
            Op::Binary(op, left, right) if op.is_arithmetic() => result(*op, self.range(*left), self.range(*right)),
            Op::Binary(op, left, right) => {
                if *self.types[left] == Type::I64 {
                    self.conditions.insert(register, (*op, *left, *right));
                }
                return true;
            }
            _ => return true,
        };
        if safe && LOW <= low && high <= HIGH {
            self.unneeded.insert(register);
        }
        let range = (low.max(LOW), high.min(HIGH));
        self.ranges.insert(register, range);
        range.0 <= range.1
    }
}

fn negated(op: BinaryOp) -> BinaryOp {
    match op {
        BinaryOp::Lt => BinaryOp::Ge,
        BinaryOp::Ge => BinaryOp::Lt,
        BinaryOp::Gt => BinaryOp::Le,
        BinaryOp::Le => BinaryOp::Gt,
        BinaryOp::Eq => BinaryOp::Ne,
        BinaryOp::Ne => BinaryOp::Eq,
        _ => unreachable!("only comparisons are conditions"),
    }
}

/// The range of the exact result, and whether the operation is safe if the result fits in 64 bits.
fn result(op: BinaryOp, a: Range, b: Range) -> (i128, i128, bool) {
    let corners = |f: fn(i128, i128) -> i128| {
        let all = [f(a.0, b.0), f(a.0, b.1), f(a.1, b.0), f(a.1, b.1)];
        (all.into_iter().min().expect("four"), all.into_iter().max().expect("four"), true)
    };
    match op {
        BinaryOp::Add => return (a.0 + b.0, a.1 + b.1, true),
        BinaryOp::Sub => return (a.0 - b.1, a.1 - b.0, true),
        BinaryOp::Mul => return corners(|x, y| x * y),
        _ => {}
    }
    if b == (0, 0) {
        return (1, 0, false); // no result
    }
    let divides = b.0 > 0 || b.1 < 0;
    if op == BinaryOp::Div {
        if divides {
            return corners(|x, y| x / y);
        }
        let most = (-a.0).max(a.1);
        return (-most, most, false);
    }
    let most = (-b.0).max(b.1) - 1;
    // C has no remainder where the quotient does not fit.
    let safe = divides && !(a.0 == LOW && b.0 <= -1 && -1 <= b.1);
    (a.0.min(0).max(-most), a.1.max(0).min(most), safe)
}
