//! Check on the IR that every array made with new is freed exactly once and never used afterwards, mirroring
//! compiler/ownership.py.
//!
//! Lowering decides where each array is freed. This does not trust it: it follows every path through the control
//! flow graph and knows nothing about scopes, branches or loops.
//!
//! A place is a slot, or the result of the function, together with the way to a field, because a structure can own
//! several arrays. A file counts as an array here: it is closed exactly once.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;

use crate::ir::{Block, End, Function, Instruction, Op, Register, SlotId};
use crate::layout::{owned_parts, Owned, Type, Way};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Root {
    Slot(SlotId),
    Result,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Place(Root, Way);

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Root::Slot(slot) => write!(f, "${slot}")?,
            Root::Result => f.write_str("result")?,
        }
        self.1.iter().try_for_each(|number| write!(f, ".{number}"))
    }
}

type Places = BTreeSet<Place>;

#[derive(Clone, Default)]
struct State {
    /// The places and registers that hold an array. Where paths meet, they must agree about these.
    full: Places,
    held: BTreeSet<Register>,
    /// The registers that refer into an array that is gone, on some path.
    gone: HashSet<Register>,
}

/// Where a reference was made.
#[derive(Clone)]
struct Origin {
    root: Root,
    way: Way,
    /// The array that it needs. A reference to a structure needs none.
    array: Option<Place>,
}

struct Arrays<'a> {
    functions: &'a HashMap<&'a str, &'a Function>,
    structs: &'a Owned,
    /// The arrays of each slot, and of the result.
    places: HashMap<Root, Places>,
    owned: HashSet<Register>,
    origins: HashMap<Register, Origin>,
    /// What has to be full at the end: all that the caller lends, and the result.
    filled: Places,
}

/// An error describes a compiler bug, never a mistake in the source program. The types have been checked.
/// The structures come with the ways to the arrays that each of them owns.
pub fn check(function: &Function, functions: &HashMap<&str, &Function>, structs: &Owned) -> Result<(), String> {
    let mut roots: Vec<_> = function.slots.iter().enumerate().map(|(slot, s)| (Root::Slot(slot), &s.ty)).collect();
    if function.result.in_place() {
        roots.push((Root::Result, &function.result));
    }
    let inside = |(root, ty): (Root, &Type)| {
        (root, owned_parts(ty, structs).iter().map(|way| Place(root, way.clone())).collect::<Places>())
    };
    let places: HashMap<_, _> = roots.into_iter().map(inside).collect();
    let items = || function.blocks.iter().flat_map(|block| &block.instructions);
    let results = items().filter_map(|item| item.result.as_ref());
    let owned: HashSet<_> = results.filter(|(_, ty)| ty.any_length().is_some()).map(|(register, _)| *register).collect();
    if places.values().all(BTreeSet::is_empty) && owned.is_empty() {
        return Ok(());
    }
    // What the caller lends is full at the start and has to be at the end. The rest starts empty and ends empty.
    let given = |taken: bool| {
        let params = (0..function.params).filter(move |slot| function.takes[*slot] == taken);
        params.flat_map(|slot| &places[&Root::Slot(slot)]).cloned().collect::<Places>()
    };
    let (mut filled, mut full) = (given(false), given(true));
    full.extend(filled.iter().cloned());
    filled.extend(places.get(&Root::Result).into_iter().flatten().cloned());
    let arrays = Arrays { functions, structs, owned, origins: origins(items), filled, places };
    let mut states: Vec<Option<State>> = vec![None; function.blocks.len()];
    states[0] = Some(State { full, ..State::default() });
    let mut work = vec![0];
    while let Some(n) = work.pop() {
        let mut state = states[n].clone().expect("a block is reached with a state");
        arrays.follow(&function.blocks[n], &mut state).map_err(|error| format!("b{n}: {error}"))?;
        for target in function.blocks[n].terminator.targets() {
            match &mut states[target] {
                None => states[target] = Some(state.clone()),
                Some(known) => {
                    if (&known.full, &known.held) != (&state.full, &state.held) {
                        return Err(format!("b{target}: the paths into it disagree about who owns an array"));
                    }
                    let before = known.gone.len();
                    known.gone.extend(&state.gone);
                    if known.gone.len() == before {
                        continue;
                    }
                }
            }
            work.push(target);
        }
    }
    Ok(())
}

fn origins<'a, I: Iterator<Item = &'a Instruction>>(items: impl Fn() -> I) -> HashMap<Register, Origin> {
    let mut found: HashMap<Register, Origin> = HashMap::new();
    // A reference is made from another one, which is defined before it on every path.
    loop {
        let before = found.len();
        for item in items() {
            let Some((register, Type::Ref(ty))) = &item.result else { continue };
            let is_array = ty.any_length().is_some();
            let made = |root| Origin { root, way: Way::new(), array: is_array.then(|| Place(root, Way::new())) };
            let origin = match &item.op {
                Op::Address(slot) => Some(made(Root::Slot(*slot))),
                Op::Result => Some(made(Root::Result)),
                op => op.args().first().and_then(|from| found.get(from)).cloned().map(|mut origin| {
                    if let Op::Part(_, number) = op {
                        origin.way.push(*number);
                        if is_array {
                            origin.array = Some(Place(origin.root, origin.way.clone()));
                        }
                    }
                    origin
                }),
            };
            if let Some(origin) = origin {
                found.entry(*register).or_insert(origin);
            }
        }
        if found.len() == before {
            return found;
        }
    }
}

impl Arrays<'_> {
    /// The places in what a reference refers to.
    fn inside(&self, register: Register) -> Places {
        let Origin { root, way, array } = &self.origins[&register];
        match array {
            Some(array) => Places::from([array.clone()]),
            None => self.places[root].iter().filter(|place| place.1.starts_with(way)).cloned().collect(),
        }
    }

    /// Turn the state before a block into the one after it.
    fn follow(&self, block: &Block, state: &mut State) -> Result<(), String> {
        for item in &block.instructions {
            self.uses(&item.op.args(), state)?;
            self.step(item, state)?;
            if let Some((register, _)) = &item.result {
                if self.owned.contains(register) && !state.held.insert(*register) {
                    return Err(format!("%{register} is lost"));
                }
                state.gone.remove(register);
            }
        }
        self.uses(&block.terminator.args(), state)?;
        if matches!(block.terminator.end, End::Return(_)) {
            let places = state.full.difference(&self.filled).map(Place::to_string);
            let left: Vec<_> = places.chain(state.held.iter().map(|register| format!("%{register}"))).collect();
            if !left.is_empty() {
                return Err(format!("{} is never freed", left.join(", ")));
            }
            need(&self.filled, "return", state)?;
        }
        Ok(())
    }

    fn uses(&self, args: &[Register], state: &mut State) -> Result<(), String> {
        for arg in args {
            if state.gone.contains(arg) {
                return Err(format!("%{arg} refers to an array that is gone"));
            }
            if self.owned.contains(arg) && !state.held.remove(arg) {
                return Err(format!("%{arg} was given away"));
            }
        }
        Ok(())
    }

    /// What was in these places belongs to someone else now, or is freed.
    fn empty(&self, places: &Places, what: &str, state: &mut State) -> Result<(), String> {
        need(places, what, state)?;
        state.full.retain(|place| !places.contains(place));
        self.stale(places, state);
        Ok(())
    }

    fn stale(&self, places: &Places, state: &mut State) {
        let lost = self.origins.iter().filter(|(_, origin)| origin.array.as_ref().is_some_and(|array| places.contains(array)));
        state.gone.extend(lost.map(|(register, _)| *register));
    }

    /// A structure is read only while it is whole.
    fn read(&self, register: Register, what: &str, state: &State) -> Result<(), String> {
        match self.origins.get(&register) {
            Some(Origin { root, array: None, .. }) => need(&self.places[root], what, state),
            _ => Ok(()),
        }
    }

    fn step(&self, item: &Instruction, state: &mut State) -> Result<(), String> {
        let name = item.op.name();
        let is_array = item.result.as_ref().and_then(|(_, ty)| ty.target()).is_some_and(|ty| ty.any_length().is_some());
        let slot = |slot: &SlotId| &self.places[&Root::Slot(*slot)];
        match &item.op {
            Op::Address(at) if is_array => need(slot(at), name, state),
            Op::Part(..) if is_array => {
                let (register, _) = item.result.as_ref().expect("a part is a reference");
                need(&self.inside(*register), name, state)
            }
            Op::Take(at) | Op::Free(at) => self.empty(slot(at), name, state),
            Op::Store(at, _) => put(slot(at), name, state),
            Op::Put(place, number, _) => {
                let Origin { root, ref way, .. } = self.origins[place];
                put(&Places::from([Place(root, [&way[..], &[*number]].concat())]), name, state)
            }
            Op::Get(place, number) => {
                let Origin { root, ref way, .. } = self.origins[place];
                self.empty(&Places::from([Place(root, [&way[..], &[*number]].concat())]), name, state)
            }
            Op::Empty(place, number) => {
                let Origin { root, ref way, .. } = self.origins[place];
                let way = [&way[..], &[*number]].concat();
                put(&self.places[&root].iter().filter(|place| place.1.starts_with(&way)).cloned().collect(), name, state)
            }
            Op::Standard(place, _) => put(&self.inside(*place), name, state),
            Op::OpenFile(place, path, _) => {
                self.read(*path, name, state)?;
                put(&self.inside(*place), name, state)
            }
            Op::Drop(place) => self.empty(&self.inside(*place), name, state),
            Op::Move(to, from) => {
                self.empty(&self.inside(*from), name, state)?;
                put(&self.inside(*to), name, state)
            }
            Op::Call(callee, args) => self.call(self.functions[callee.as_str()], args, state),
            Op::Copy(_, from) | Op::Fill(_, from) => self.read(*from, name, state),
            Op::IsOpen(file) | Op::Problem(file) => self.read(*file, name, state),
            Op::Read(_) | Op::Index(..) | Op::New(..) | Op::Clone(_) | Op::Foreign(..) | Op::ReadFile(..) | Op::WriteFile(..) => {
                item.op.args().into_iter().try_for_each(|arg| self.read(arg, name, state))
            }
            _ => Ok(()),
        }
    }

    fn call(&self, callee: &Function, args: &[Register], state: &mut State) -> Result<(), String> {
        args[..callee.params].iter().try_for_each(|arg| self.read(*arg, "call", state))?;
        for (n, (arg, slot)) in args.iter().zip(&callee.slots[..callee.params]).enumerate() {
            if owned_parts(&slot.ty, self.structs).is_empty() || !self.origins.contains_key(arg) {
                continue;
            }
            if callee.takes[n] {
                self.empty(&self.inside(*arg), "call", state)?;
            } else if callee.lends[n] && slot.ty.any_length().is_none() {
                // The function can give each field another array.
                self.stale(&self.inside(*arg), state);
            }
        }
        match args.last() {
            Some(place) if !owned_parts(&callee.result, self.structs).is_empty() && callee.result.in_place() => {
                put(&self.inside(*place), "call", state)
            }
            _ => Ok(()),
        }
    }
}

fn need(places: &Places, what: &str, state: &State) -> Result<(), String> {
    match places.difference(&state.full).next() {
        Some(place) => Err(format!("{what} of {place}, which is empty")),
        None => Ok(()),
    }
}

fn put(places: &Places, what: &str, state: &mut State) -> Result<(), String> {
    if let Some(place) = places.intersection(&state.full).next() {
        return Err(format!("{what} to {place}, which has an array"));
    }
    state.full.extend(places.iter().cloned());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{self, Module};
    use crate::{checker, lowering, parser};

    const TEXT: &str = "fn keep(move a: [i64]) -> i64 { return a[0] } \
        fn f(n: i64) -> [i64] { let mut a = new [n of 1] let b = a[0] \
        if n > 1 { keep(move a) } else { print(b) } a = new [1 of b] return a } fn main() { print(f(2)[0]) }";

    const INSIDE: &str = "struct T { a: [i64], n: i64 } struct D { t: T, b: [i64] } fn look(t: T) -> i64 { return t.n } \
        fn f(move t: T, mut u: T) -> T { let mut d = D(t: move t, b: new [1 of 1]) d.b = new [2 of 2] print(look(d.t)) \
        u = T(a: new d.b, n: 1) let e = move d return T(n: e.t.a[0], a: new [1 of 3]) } fn main() { }";

    const CASES: &str = "enum E { a(x: [i64], n: i64), b(y: [i64], z: [u8]), c } \
        fn f(move e: E) -> E { match move e { a(x, n) { return E.b(y: move x, z: new [n of u8(1)]) } b(y, z) { print(z.len) } else { } } \
        return E.c } fn main() { }";

    fn module(text: &str) -> Module {
        let program = parser::parse_text(text).unwrap();
        lowering::lower(&program, &checker::check(&program).unwrap())
    }

    /// The function that is damaged here.
    fn at(module: &Module) -> usize {
        module.functions.iter().position(|function| function.name == "f").unwrap()
    }

    fn second(module: &Module) -> Result<(), String> {
        let functions = module.functions.iter().map(|function| (function.name.as_str(), function)).collect();
        check(&module.functions[at(module)], &functions, &ir::owned(&module.structs))
    }

    fn broken(change: impl Fn(&mut Block), message: &str) {
        let mut module = module(TEXT);
        second(&module).unwrap();
        change(&mut module.functions[1].blocks[0]);
        let error = second(&module).expect_err(message);
        assert!(error.contains(message), "{error:?} does not mention {message:?}");
    }

    fn find(block: &Block, name: &str) -> usize {
        block.instructions.iter().position(|item| item.op.name() == name).unwrap()
    }

    #[test]
    fn a_missing_or_second_free_is_found() {
        for (text, count) in [(TEXT, 1), (INSIDE, 6), (CASES, 10)] {
            let whole = module(text);
            second(&whole).unwrap();
            let (mut frees, f) = (0, at(&whole));
            for (n, block) in whole.functions[at(&whole)].blocks.iter().enumerate() {
                for (at, item) in block.instructions.iter().enumerate() {
                    if matches!(item.op, Op::Free(_) | Op::Drop(_) | Op::Move(..) | Op::Get(..) | Op::Empty(..)) {
                        frees += 1;
                        let mut damaged = whole.clone();
                        damaged.functions[f].blocks[n].instructions.remove(at);
                        assert!(second(&damaged).is_err());
                        let mut damaged = whole.clone();
                        damaged.functions[f].blocks[n].instructions.insert(at, item.clone());
                        let error = second(&damaged).unwrap_err();
                        assert!(["which is empty", "is gone", "which has an array"].iter().any(|what| error.contains(what)), "{error}");
                    }
                }
            }
            assert_eq!(frees, count);
        }
    }

    #[test]
    fn a_use_after_free_is_found() {
        broken(
            |block| {
                let at = find(block, "read");
                let mut free = block.instructions[at].clone();
                (free.op, free.result) = (Op::Free(1), None);
                block.instructions.insert(at, free);
            },
            "refers to an array that is gone",
        );
    }

    #[test]
    fn an_array_without_an_owner_is_found() {
        broken(
            |block| {
                let at = find(block, "new");
                let mut again = block.instructions[at].clone();
                again.result.as_mut().unwrap().0 = 999;
                block.instructions.insert(at, again);
            },
            "%999 is never freed",
        );
    }
}
