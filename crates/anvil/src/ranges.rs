//! Find the checks that can never fail, mirroring compiler/ranges.py.
//!
//! This follows the control flow graph of one function at a time. A state gives the smallest and largest value of
//! each number at one point, and how far one number can be above another. The numbers are the i64 slots and the
//! lengths of arrays. One that is missing can have any value. Only a store changes an i64 slot, because nothing can
//! refer to one. A length changes when the array is replaced, and maybe when its structure is lent to a call.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use crate::ir::{BinaryOp, BlockId, Constant, End, Function, Instruction, Op, Register, SlotId};
use crate::layout::{Type, MOST_READ};

/// Wide enough for the exact result of any operation on two i64.
type Range = (i128, i128);

const LOW: i128 = i64::MIN as i128;
const HIGH: i128 = i64::MAX as i128;
const ANY: Range = (LOW, HIGH);
/// After this many changes at the start of a loop, a range that still grows can have any value on that side.
const PATIENCE: usize = 16;
/// A state has at most this many bounds.
const MOST_BOUNDS: usize = 200;
/// Following bounds takes at most this many steps from one number to another.
const FAR: usize = 8;
/// So many blocks in a row that only pass bools on are followed.
const THROUGH: usize = 8;
/// A function with more blocks times i64 slots, or one that takes more steps per block, keeps its checks.
const LARGEST: usize = 100_000;
const STEPS: usize = 100;

/// Something whose value is followed.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Number {
    Slot(SlotId),
    /// The length of the array or str in a slot, or in a field of the structure there.
    Length(Vec<usize>),
}

impl Number {
    fn any(&self) -> Range {
        if let Number::Slot(_) = self { ANY } else { (0, HIGH) }
    }
}

/// The registers of the instructions whose check never fails.
pub fn unneeded(function: &Function) -> HashSet<Register> {
    let numbers = function.slots.iter().filter(|slot| slot.ty == Type::I64).count();
    if numbers * function.blocks.len() > LARGEST {
        return HashSet::new();
    }
    follow(function, true).or_else(|| follow(function, false)).unwrap_or_default()
}

/// The same, or None if this takes too long. Bounds are used only if `related` is true.
fn follow(function: &Function, related: bool) -> Option<HashSet<Register>> {
    let blocks = &function.blocks;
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
    let passes = |item: &Instruction| match item.op {
        Op::Load(_) | Op::Not(_) | Op::Const(_) => item.result.as_ref().is_some_and(|(_, ty)| *ty == Type::Bool),
        Op::Store(_, value) => *types[&value] == Type::Bool,
        _ => false,
    };
    let passes: Vec<_> = blocks.iter().map(|block| block.instructions.iter().all(passes)).collect();
    let mut states: Vec<Option<State>> = vec![None; blocks.len()];
    let mut changes = vec![0; blocks.len()];
    let mut waiting = BTreeSet::from([0]);
    states[0] = Some(State::default());
    for _ in 0..STEPS * blocks.len() {
        let Some(n) = waiting.pop_first() else { break };
        let state = states[n].clone().expect("a waiting block was reached");
        for (to, again, state) in Walk::new(function, &types, &passes, state, related).run(n, 0) {
            let Some(old) = &states[to] else {
                states[to] = Some(state);
                waiting.insert(to);
                continue;
            };
            let joined = join(old, &state, &mentioned, again, changes[to]);
            if joined != *old {
                states[to] = Some(joined);
                changes[to] += usize::from(again);
                waiting.insert(to);
            }
        }
    }
    if !waiting.is_empty() {
        return None;
    }
    let mut found = HashSet::new();
    for (n, state) in states.into_iter().enumerate() {
        if let Some(state) = state {
            let mut walk = Walk::new(function, &types, &passes, state, related);
            walk.run(n, 0);
            found.extend(walk.unneeded);
        }
    }
    Some(found)
}

type Paths = Rc<HashMap<Number, i128>>;
type Edges = Rc<HashMap<Number, Vec<(Number, i128)>>>;

/// What is known at one point.
#[derive(Clone, Default)]
struct State {
    ranges: HashMap<Number, Range>,
    /// How far the first number can be above the second.
    bounds: HashMap<(Number, Number), i128>,
    /// What `above` found, until a bound changes.
    paths: RefCell<HashMap<(Number, bool), Paths>>,
    edges: RefCell<HashMap<bool, Edges>>,
}

impl PartialEq for State {
    fn eq(&self, other: &Self) -> bool {
        self.ranges == other.ranges && self.bounds == other.bounds
    }
}

impl State {
    fn own(&self, number: &Number) -> Range {
        self.ranges.get(number).copied().unwrap_or(number.any())
    }

    fn set(&mut self, number: Number, range: Range) {
        if range == number.any() {
            self.ranges.remove(&number);
        } else {
            self.ranges.insert(number, range);
        }
    }

    fn bounds_changed(&mut self) {
        self.paths.get_mut().clear();
        self.edges.get_mut().clear();
    }

    /// How far `start` can be above other numbers, or with `back`, how far those can be above `start`.
    fn above(&self, start: &Number, back: bool) -> Paths {
        let key = (start.clone(), back);
        if let Some(found) = self.paths.borrow().get(&key) {
            return found.clone();
        }
        let mut edges = self.edges.borrow_mut();
        let edges = edges.entry(back).or_insert_with(|| {
            let mut edges: HashMap<_, Vec<_>> = HashMap::new();
            for ((x, y), most) in &self.bounds {
                let (from, to) = if back { (y, x) } else { (x, y) };
                edges.entry(from.clone()).or_default().push((to.clone(), *most));
            }
            Rc::new(edges)
        });
        let mut found = HashMap::from([(start.clone(), 0)]);
        for _ in 0..FAR {
            let mut new = found.clone();
            for (number, so_far) in &found {
                for (to, most) in edges.get(number).into_iter().flatten() {
                    let far = so_far + most;
                    if !new.get(to).is_some_and(|old| far >= *old) {
                        new.insert(to.clone(), far);
                    }
                }
            }
            if new == found {
                break;
            }
            found = new;
        }
        let found = Rc::new(found);
        self.paths.borrow_mut().insert(key, found.clone());
        found
    }

    fn range(&self, number: &Number) -> Range {
        let low = self.above(number, true).iter().map(|(n, far)| self.own(n).0 - far).max();
        let high = self.above(number, false).iter().map(|(n, far)| self.own(n).1 + far).min();
        (low.expect("the number itself"), high.expect("the number itself"))
    }

    /// The smallest known c for which x - y is at most c.
    fn bound(&self, x: &Number, y: &Number) -> i128 {
        let from_ranges = self.range(x).1 - self.range(y).0;
        self.above(x, false).get(y).map_or(from_ranges, |far| from_ranges.min(*far))
    }

    /// Use that x - y is at most this number.
    fn add(&mut self, x: Number, y: Number, most: i128) {
        let room = self.bounds.len() < MOST_BOUNDS;
        let pair = (x, y);
        if pair.0 != pair.1 && self.bounds.get(&pair).map_or(room, |old| most < *old) {
            self.bounds.insert(pair, most);
            self.bounds_changed();
        }
    }

    /// The number changes. What it said about two others stays.
    fn forget(&mut self, number: &Number) {
        self.ranges.remove(number);
        let (touching, kept): (HashMap<_, _>, HashMap<_, _>) =
            std::mem::take(&mut self.bounds).into_iter().partition(|((x, y), _)| x == number || y == number);
        let mut more = kept.clone();
        for ((x, to), c) in &touching {
            for ((from, y), d) in &touching {
                if to == number && from == number && x != y {
                    let most = more.entry((x.clone(), y.clone())).or_insert(c + d);
                    *most = (*most).min(c + d);
                }
            }
        }
        self.bounds = if more.len() <= MOST_BOUNDS { more } else { kept };
        self.bounds_changed();
    }

    /// The number grows by this much.
    fn shift(&mut self, number: &Number, by: i128) {
        for ((x, y), most) in &mut self.bounds {
            *most += by * (i128::from(x == number) - i128::from(y == number));
        }
        self.bounds_changed();
    }
}

/// What holds in both states. `again` is true at the start of a loop that was changed so many times.
fn join(old: &State, new: &State, mentioned: &BTreeSet<i128>, again: bool, changes: usize) -> State {
    let mut joined = State::default();
    for (number, &(mut low, mut high)) in &old.ranges {
        let other = new.own(number);
        if again {
            if other.0 < low {
                low = if changes >= PATIENCE { LOW } else { *mentioned.range(..=other.0).next_back().expect("LOW") };
            }
            if other.1 > high {
                high = if changes >= PATIENCE { HIGH } else { *mentioned.range(other.1..).next().expect("HIGH") };
            }
        } else {
            (low, high) = (low.min(other.0), high.max(other.1));
        }
        joined.set(number.clone(), (low.max(number.any().0), high));
    }
    let mut pairs: HashSet<_> = old.bounds.keys().cloned().collect();
    if changes < PATIENCE {
        pairs.extend(new.bounds.keys().cloned());
    }
    if again && changes == 0 {
        // Numbers that start with a known value may grow together.
        let known: Vec<_> = old.ranges.iter().filter(|(_, (low, high))| low == high).map(|(number, _)| number).collect();
        if known.len() * known.len() <= MOST_BOUNDS {
            pairs.extend(known.iter().flat_map(|x| known.iter().map(|y| ((*x).clone(), (*y).clone()))).filter(|(x, y)| x != y));
        }
    }
    for (x, y) in pairs {
        let (before, after) = (old.bound(&x, &y), new.bound(&x, &y));
        if after <= before || !again {
            joined.bounds.insert((x, y), before.max(after));
        }
    }
    if joined.bounds.len() > MOST_BOUNDS {
        joined.bounds.retain(|pair, _| old.bounds.contains_key(pair));
    }
    joined
}

type Types<'a> = HashMap<Register, &'a Type>;

/// What an i64 equals: a number, how often that was changed, and how far the i64 is above it.
type Equal = (Number, usize, i128);

/// Follows the instructions of one block.
struct Walk<'a> {
    function: &'a Function,
    types: &'a Types<'a>,
    passes: &'a [bool],
    state: State,
    related: bool,
    /// Of i64 registers, of u8 registers made from one, and of the lengths in `sizes`.
    ranges: HashMap<Register, Range>,
    /// How often each number was changed.
    changes: HashMap<Number, usize>,
    /// Of i64 registers.
    equals: HashMap<Register, Option<Equal>>,
    /// The same for the length of the new array, the str or its bytes in a register.
    sizes: HashMap<Register, Option<Equal>>,
    /// The slot and fields that a reference leads to.
    places: HashMap<Register, Vec<usize>>,
    /// The comparison that a bool register is the result of.
    conditions: HashMap<Register, (BinaryOp, Register, Register)>,
    /// The register that a bool register was made from, and whether it is equal.
    origins: HashMap<Register, (Register, bool)>,
    /// The same for the bool slots.
    bools: HashMap<SlotId, (Register, bool)>,
    /// The value of a bool register that the program branched on.
    known: HashMap<Register, bool>,
    unneeded: HashSet<Register>,
}

impl<'a> Walk<'a> {
    fn new(function: &'a Function, types: &'a Types<'a>, passes: &'a [bool], state: State, related: bool) -> Self {
        Walk {
            function,
            types,
            passes,
            state,
            related,
            ranges: HashMap::new(),
            changes: HashMap::new(),
            equals: HashMap::new(),
            sizes: HashMap::new(),
            places: HashMap::new(),
            conditions: HashMap::new(),
            origins: HashMap::new(),
            bools: HashMap::new(),
            known: HashMap::new(),
            unneeded: HashSet::new(),
        }
    }

    fn range(&self, register: Register) -> Range {
        self.ranges.get(&register).copied().unwrap_or(ANY)
    }

    fn origin(&self, register: Register) -> (Register, bool) {
        self.origins.get(&register).copied().unwrap_or((register, true))
    }

    fn equal(&self, register: Register) -> Option<Equal> {
        self.equals.get(&register).cloned().flatten()
    }

    fn changed(&self, number: &Number) -> usize {
        self.changes.get(number).copied().unwrap_or(0)
    }

    /// The number and the distance, if the number did not change since.
    fn current(&self, equal: Option<&Equal>) -> Option<(Number, i128)> {
        let (number, changes, more) = equal?;
        (*changes == self.changed(number)).then(|| (number.clone(), *more))
    }

    fn same(&self, number: Number) -> Equal {
        let changes = self.changed(&number);
        (number, changes, 0)
    }

    fn forget(&mut self, number: &Number) {
        *self.changes.entry(number.clone()).or_default() += 1;
        self.state.forget(number);
    }

    /// Use that a register is between two numbers. False if it cannot be.
    fn narrow(&mut self, register: Register, low: i128, high: i128) -> bool {
        let old = self.range(register);
        let new = (low.max(old.0), high.min(old.1));
        self.ranges.insert(register, new);
        if new != ANY {
            if let Some((number, more)) = self.current(self.equal(register).as_ref()) {
                let old = self.state.own(&number);
                self.state.set(number, (old.0.max(new.0 - more), old.1.min(new.1 - more)));
            }
        }
        new.0 <= new.1
    }

    /// Use that left - right is at most this.
    fn relate(&mut self, left: Option<&Equal>, right: Option<&Equal>, most: i128) {
        if !self.related {
            return;
        }
        if let (Some((x, a)), Some((y, b))) = (self.current(left), self.current(right)) {
            self.state.add(x, y, most - a + b);
        }
    }

    /// How far left can be above right, or None if nothing relates them.
    fn most_above(&self, left: Option<&Equal>, right: Option<&Equal>) -> Option<i128> {
        let ((x, a), (y, b)) = (self.current(left)?, self.current(right)?);
        if !self.related {
            return None;
        }
        self.state.above(&x, false).get(&y).map(|far| far + a - b)
    }

    /// An array in this slot may be another one now, or any array if the slot is None.
    fn lengths_change(&mut self, slot: Option<SlotId>) {
        let known: BTreeSet<Number> = {
            let equals = self.equals.values().chain(self.sizes.values()).flatten().map(|equal| &equal.0);
            let numbers = self.state.ranges.keys().chain(self.state.bounds.keys().flat_map(|(x, y)| [x, y])).chain(equals);
            let wanted = |number: &&Number| match number {
                Number::Slot(_) => false,
                Number::Length(place) => !slot.is_some_and(|slot| place[0] != slot),
            };
            numbers.filter(wanted).cloned().collect()
        };
        for number in known {
            self.forget(&number);
        }
    }

    /// The array at a place is new. Its length equals `size`, and is in the range.
    fn set_length(&mut self, place: Vec<usize>, size: Option<Equal>, length: Range) {
        let number = Number::Length(place);
        self.state.set(number.clone(), (length.0.max(0), length.1));
        let own = self.same(number);
        self.relate(Some(&own), size.as_ref(), 0);
        self.relate(size.as_ref(), Some(&own), 0);
    }

    /// What the length of an array equals, and its range.
    fn size(&self, array: Register) -> (Option<Equal>, Range) {
        if let Some(size) = self.sizes.get(&array) {
            return (size.clone(), self.range(array));
        }
        let ty = self.types[&array];
        match self.places.get(&array) {
            Some(place) if ty.target().unwrap_or(ty).any_length().is_some() => {
                let number = Number::Length(place.clone());
                let range = self.state.range(&number);
                (Some(self.same(number)), range)
            }
            _ => (None, (0, HIGH)),
        }
    }

    fn store(&mut self, value: Register, slot: SlotId) {
        let number = Number::Slot(slot);
        let equal = self.equal(value);
        let current = self.current(equal.as_ref());
        let itself = current.as_ref().is_some_and(|(other, _)| *other == number);
        match &current {
            Some((_, more)) if itself => {
                self.state.shift(&number, *more);
                *self.changes.entry(number.clone()).or_default() += 1;
            }
            _ => {
                self.forget(&number);
                if current.is_some() {
                    let own = self.same(number.clone());
                    self.relate(Some(&own), equal.as_ref(), 0);
                    self.relate(equal.as_ref(), Some(&own), 0);
                }
            }
        }
        self.state.set(number.clone(), self.range(value));
        if current.is_none() || itself {
            self.equals.insert(value, Some(self.same(number)));
        }
    }

    /// The state for each block that can come next, and whether a loop starts there again.
    fn run(&mut self, n: BlockId, through: usize) -> Vec<(BlockId, bool, State)> {
        let block = &self.function.blocks[n];
        if !block.instructions.iter().all(|item| self.instruction(item)) {
            return Vec::new();
        }
        let (condition, then, otherwise) = match block.terminator.end {
            End::Jump(to) => return self.go(n, to, through),
            End::Return(_) => return Vec::new(),
            End::Branch { condition, then, otherwise } => (condition, then, otherwise),
        };
        let (origin, equal) = self.origin(condition);
        let before = (self.state.clone(), self.ranges.clone(), self.known.clone(), self.bools.clone());
        let mut after = Vec::new();
        for (to, value) in [(then, equal), (otherwise, !equal)] {
            if before.2.get(&origin).is_some_and(|known| *known != value) {
                continue;
            }
            (self.state, self.ranges, self.known, self.bools) = before.clone();
            self.known.insert(origin, value);
            if let Some((op, left, right)) = self.conditions.get(&origin).copied() {
                if !self.compare(if value { op } else { negated(op) }, left, right) {
                    continue;
                }
            }
            after.extend(self.go(n, to, through));
        }
        after
    }

    /// Every loop has an edge to the same or an earlier block.
    fn go(&mut self, n: BlockId, to: BlockId, through: usize) -> Vec<(BlockId, bool, State)> {
        let again = to <= n;
        if self.passes[to] && !again && through < THROUGH {
            return self.run(to, through + 1);
        }
        vec![(to, again, self.state.clone())]
    }

    /// Use that a comparison holds. False if it cannot.
    fn compare(&mut self, op: BinaryOp, left: Register, right: Register) -> bool {
        let (a, b) = (self.range(left), self.range(right));
        let (x, y) = (self.equal(left), self.equal(right));
        let (x, y) = (x.as_ref(), y.as_ref());
        match op {
            BinaryOp::Gt => self.compare(BinaryOp::Lt, right, left),
            BinaryOp::Ge => self.compare(BinaryOp::Le, right, left),
            BinaryOp::Lt => {
                self.relate(x, y, -1);
                self.narrow(left, LOW, b.1 - 1) && self.narrow(right, a.0 + 1, HIGH)
            }
            BinaryOp::Le => {
                self.relate(x, y, 0);
                self.narrow(left, LOW, b.1) && self.narrow(right, a.0, HIGH)
            }
            BinaryOp::Eq => {
                self.relate(x, y, 0);
                self.relate(y, x, 0);
                self.narrow(left, b.0, b.1) && self.narrow(right, a.0, a.1)
            }
            _ => {
                for (x, y) in [(x, y), (y, x)] {
                    if self.most_above(x, y) == Some(0) {
                        self.relate(x, y, -1);
                    }
                }
                self.differ(left, a, b) && self.differ(right, b, a)
            }
        }
    }

    fn differ(&mut self, register: Register, own: Range, other: Range) -> bool {
        if other.0 != other.1 {
            return true;
        }
        self.narrow(register, own.0 + i128::from(own.0 == other.0), own.1 - i128::from(own.1 == other.0))
    }

    /// Follow an instruction without a result.
    fn effect(&mut self, op: &Op) {
        match op {
            Op::Store(slot, value) => match self.types[value] {
                Type::I64 => self.store(*value, *slot),
                Type::Bool => {
                    self.bools.insert(*slot, self.origin(*value));
                }
                ty if ty.any_length().is_some() || *ty == Type::Str => {
                    // Before the slot changes, the number that the length of the new array equals.
                    let (size, length) = self.size(*value);
                    self.lengths_change(Some(*slot));
                    self.set_length(vec![*slot], size, length);
                }
                _ => {}
            },
            Op::Free(slot) => self.lengths_change(Some(*slot)),
            Op::Put(to, field, array) => {
                let (size, length) = self.size(*array);
                let place = self.places.get(to).cloned();
                self.lengths_change(place.as_ref().map(|place| place[0]));
                if let Some(mut place) = place {
                    place.push(*field);
                    self.set_length(place, size, length);
                }
            }
            Op::Drop(place) | Op::Empty(place, _) => self.lent(&[*place]),
            Op::Move(to, from) => self.lent(&[*to, *from]),
            Op::Call(_, args) | Op::Foreign(_, args) => self.lent(args),
            _ => {}
        }
    }

    /// Something can replace the arrays in what these registers refer to.
    fn lent(&mut self, args: &[Register]) {
        for arg in args {
            if self.types[arg].target().is_some_and(|ty| ty.any_length().is_none()) {
                self.lengths_change(self.places.get(arg).map(|place| place[0]));
            }
        }
    }

    /// False if the program always stops here.
    fn instruction(&mut self, item: &Instruction) -> bool {
        let Some((register, ty)) = &item.result else {
            self.effect(&item.op);
            return true;
        };
        let register = *register;
        let (low, high, safe) = match &item.op {
            Op::Const(Constant::I64(value)) => {
                self.ranges.insert(register, (i128::from(*value), i128::from(*value)));
                return true;
            }
            Op::Const(Constant::Bool(value)) => {
                self.known.insert(register, *value);
                return true;
            }
            Op::Const(Constant::Str(text)) => {
                let size = text.len() as i128;
                self.sizes.insert(register, None);
                self.ranges.insert(register, (size, size));
                return true;
            }
            Op::Load(slot) if *ty == Type::Str => {
                let number = Number::Length(vec![*slot]);
                self.ranges.insert(register, self.state.range(&number));
                self.sizes.insert(register, Some(self.same(number)));
                return true;
            }
            Op::Bytes(text) => {
                let (size, length) = self.size(*text);
                self.sizes.insert(register, size);
                self.ranges.insert(register, length);
                return true;
            }
            Op::Load(slot) if *ty == Type::I64 => {
                let number = Number::Slot(*slot);
                self.ranges.insert(register, self.state.range(&number));
                self.equals.insert(register, Some(self.same(number)));
                return true;
            }
            Op::Load(slot) if *ty == Type::Bool => {
                let origin = *self.bools.entry(*slot).or_insert((register, true));
                self.origins.insert(register, origin);
                return true;
            }
            Op::Not(value) => {
                let (origin, equal) = self.origin(*value);
                self.origins.insert(register, (origin, !equal));
                return true;
            }
            Op::Take(slot) => {
                self.lengths_change(Some(*slot));
                return true;
            }
            Op::Get(place, _) => {
                self.lent(&[*place]);
                return true;
            }
            Op::Address(slot) => {
                self.places.insert(register, vec![*slot]);
                return true;
            }
            Op::Part(base, field) => {
                if let Some(place) = self.places.get(base) {
                    let place = place.iter().copied().chain([*field]).collect();
                    self.places.insert(register, place);
                }
                return true;
            }
            Op::New(length, _) => {
                self.sizes.insert(register, self.equal(*length));
                self.ranges.insert(register, self.range(*length));
                return true;
            }
            Op::Call(_, args) | Op::Foreign(_, args) => {
                self.lent(args);
                return true;
            }
            Op::Index(array, index) => {
                let Type::Ref(ty) = self.types[array] else { unreachable!("the validator accepts only references") };
                let (size, (least, most)) = match ty.array() {
                    Some(array) => (None, (i128::from(array.length), i128::from(array.length))),
                    None => self.size(*array),
                };
                let (low, high) = self.range(*index);
                let equal = self.equal(*index);
                let above = self.most_above(equal.as_ref(), size.as_ref());
                if low >= 0 && (high < least || above.is_some_and(|above| above < 0)) {
                    self.unneeded.insert(register);
                }
                self.relate(equal.as_ref(), size.as_ref(), -1);
                return self.narrow(*index, 0, most - 1);
            }
            Op::ReadFile(_, bytes, _) => {
                let (_, (_, most)) = self.size(*bytes);
                self.ranges.insert(register, (0, most.min(MOST_READ.into())));
                return true;
            }
            Op::Length(array) => {
                let (size, length) = self.size(*array);
                self.equals.insert(register, size);
                self.ranges.insert(register, length);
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
        if let Op::Binary(op @ (BinaryOp::Add | BinaryOp::Sub), left, right) = item.op {
            let constant = |register| {
                let (least, most) = self.range(register);
                (least == most).then_some(most)
            };
            let (value, by) = match constant(right) {
                None if op == BinaryOp::Add => (right, constant(left)),
                by => (left, by),
            };
            if let (Some(by), Some((number, changes, more))) = (by, self.equal(value)) {
                let more = if op == BinaryOp::Add { more + by } else { more - by };
                self.equals.insert(register, Some((number, changes, more)));
            }
        }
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
