//! Check on the IR that every array made with new is freed exactly once and never used afterwards, mirroring
//! compiler/ownership.py.
//!
//! Lowering decides where each array is freed. This does not trust it: it follows every path through the control
//! flow graph and knows nothing about scopes, branches or loops.

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::ir::{Block, End, Function, Op, Register, SlotId};
use crate::layout::Type;

#[derive(Clone, Default)]
struct State {
    /// The slots and registers that hold an array. Where paths meet, they must agree about these.
    full: BTreeSet<SlotId>,
    held: BTreeSet<Register>,
    /// The registers that refer into an array that is gone, on some path.
    gone: HashSet<Register>,
}

struct Arrays {
    owners: HashSet<SlotId>,
    owned: HashSet<Register>,
    /// The slot that each register refers into.
    inside: HashMap<Register, SlotId>,
}

/// An error describes a compiler bug, never a mistake in the source program. The types have been checked.
pub fn check(function: &Function) -> Result<(), String> {
    let items = || function.blocks.iter().flat_map(|block| &block.instructions);
    let owners: HashSet<_> = (0..function.slots.len()).filter(|slot| function.owns(*slot)).collect();
    let results = items().filter_map(|item| item.result.as_ref());
    let owned: HashSet<_> = results.filter(|(_, ty)| ty.any_length().is_some()).map(|(register, _)| *register).collect();
    if owners.is_empty() && owned.is_empty() {
        return Ok(());
    }
    // A reference is made from another one, which is defined before it on every path.
    let mut inside = HashMap::new();
    loop {
        let before = inside.len();
        for item in items() {
            let Some((register, Type::Ref(_))) = &item.result else { continue };
            let slot = match &item.op {
                Op::Address(slot) => owners.get(slot).copied(),
                op => op.args().first().and_then(|from| inside.get(from).copied()),
            };
            if let Some(slot) = slot {
                inside.insert(*register, slot);
            }
        }
        if inside.len() == before {
            break;
        }
    }
    let full = owners.iter().copied().filter(|slot| *slot < function.params).collect();
    let arrays = Arrays { owners, owned, inside };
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

impl Arrays {
    /// Turn the state before a block into the one after it.
    fn follow(&self, block: &Block, state: &mut State) -> Result<(), String> {
        for item in &block.instructions {
            self.uses(&item.op.args(), state)?;
            match &item.op {
                Op::Address(slot) | Op::Take(slot) | Op::Free(slot) if self.owners.contains(slot) => {
                    if !state.full.contains(slot) {
                        return Err(format!("{} of ${slot}, which is empty", item.op.name()));
                    }
                    if !matches!(item.op, Op::Address(_)) {
                        state.full.remove(slot);
                        let lost = self.inside.iter().filter(|(_, from)| *from == slot);
                        state.gone.extend(lost.map(|(register, _)| *register));
                    }
                }
                Op::Store(slot, _) if self.owners.contains(slot) && !state.full.insert(*slot) => {
                    return Err(format!("store to ${slot}, which has an array"));
                }
                _ => {}
            }
            if let Some((register, _)) = &item.result {
                if self.owned.contains(register) && !state.held.insert(*register) {
                    return Err(format!("%{register} is lost"));
                }
                state.gone.remove(register);
            }
        }
        self.uses(&block.terminator.args(), state)?;
        if matches!(block.terminator.end, End::Return(_)) && !(state.full.is_empty() && state.held.is_empty()) {
            let slots = state.full.iter().map(|slot| format!("${slot}"));
            let left: Vec<_> = slots.chain(state.held.iter().map(|register| format!("%{register}"))).collect();
            return Err(format!("{} is never freed", left.join(", ")));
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{checker, lowering, parser};

    const TEXT: &str = "fn keep(move a: [i64]) -> i64 { return a[0] } \
        fn f(n: i64) -> [i64] { let mut a = new [n of 1] let b = a[0] \
        if n > 1 { keep(move a) } else { print(b) } a = new [1 of b] return a } fn main() { print(f(2)[0]) }";

    fn function() -> Function {
        let program = parser::parse(TEXT).unwrap();
        lowering::lower(&program, &checker::check(&program).unwrap()).functions.swap_remove(1)
    }

    fn broken(change: impl Fn(&mut Block), message: &str) {
        let mut function = function();
        check(&function).unwrap();
        change(&mut function.blocks[0]);
        let error = check(&function).expect_err(message);
        assert!(error.contains(message), "{error:?} does not mention {message:?}");
    }

    fn find(block: &Block, name: &str) -> usize {
        block.instructions.iter().position(|item| item.op.name() == name).unwrap()
    }

    #[test]
    fn a_missing_or_second_free_is_found() {
        let whole = function();
        let mut frees = 0;
        for (n, block) in whole.blocks.iter().enumerate() {
            for (at, item) in block.instructions.iter().enumerate() {
                if matches!(item.op, Op::Free(_)) {
                    frees += 1;
                    let mut damaged = whole.clone();
                    damaged.blocks[n].instructions.remove(at);
                    assert!(check(&damaged).is_err());
                    let mut damaged = whole.clone();
                    damaged.blocks[n].instructions.insert(at, item.clone());
                    assert!(check(&damaged).unwrap_err().contains("which is empty"));
                }
            }
        }
        assert!(frees > 0);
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
