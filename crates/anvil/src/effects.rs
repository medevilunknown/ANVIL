//! What each function can do, itself or through the functions it calls,
//! mirroring compiler/effects.py.
//!
//! A claim covers all code the function can reach, whatever its conditions
//! evaluate to. A missing effect is a promise: no run of the function has it.

use std::collections::{HashMap, HashSet};

use crate::ast::Program;
use crate::ir::{self, Instruction, Module, Op};
use crate::layout::{measure, measure_all, Sizes, Type};
use crate::source::{Diagnostic, Lines};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Prints.
    Io,
    /// Uses an operator that is checked and may trap.
    Arithmetic,
    /// Can reach a function that leads back to itself, so the depth of its
    /// calls has no limit known here.
    Recursion,
    /// Copies an array or a structure that exists already. Making a value, passing
    /// it to a function and reading a part of it are not copies.
    Copy,
    /// Calls C, which can do anything. No promise is kept by a function that has it.
    Unknown,
}

impl Effect {
    pub const ALL: [Effect; 5] =
        [Effect::Io, Effect::Arithmetic, Effect::Recursion, Effect::Copy, Effect::Unknown];

    pub fn name(self) -> &'static str {
        match self {
            Effect::Io => "io",
            Effect::Arithmetic => "arithmetic",
            Effect::Recursion => "recursion",
            Effect::Copy => "copy",
            Effect::Unknown => "unknown",
        }
    }

    /// An effect that a contract can rule out.
    pub fn parse(name: &str) -> Option<Effect> {
        Effect::ALL.into_iter().find(|effect| effect.name() == name && *effect != Effect::Unknown)
    }
}

/// One instruction on the way to an effect. The last one causes it.
#[derive(Clone, Copy, Debug)]
pub struct Step<'a> {
    pub function: &'a str,
    pub item: &'a Instruction,
    pub copied: Option<Copied>,
}

/// What a copying instruction copies.
#[derive(Clone, Copy, Debug)]
pub struct Copied {
    pub bytes: u64,
    /// A copy only because the new value uses the one it replaces.
    pub rebuilt: bool,
}

/// For one function, the instruction that has the effect or calls towards it,
/// and the function called.
type Link<'a> = Option<(&'a Instruction, Option<usize>)>;

pub struct Summary<'a> {
    module: &'a Module,
    /// The instructions that copy, by function.
    copies: Vec<HashMap<*const Instruction, Copied>>,
    /// By effect, in the order of `Effect::ALL`, then by function.
    found: Vec<Vec<Link<'a>>>,
}

impl<'a> Summary<'a> {
    /// The effects of a function, each with a shortest path to its cause.
    pub fn of(&self, function: usize) -> Vec<(Effect, Vec<Step<'a>>)> {
        let path = |effect: Effect, links: &[Link<'a>]| {
            let (mut path, mut next) = (Vec::new(), Some(function));
            while let Some((at, (item, callee))) = next.and_then(|at| links[at].map(|link| (at, link))) {
                let copied = self.copies[at].get(&(item as *const _)).filter(|_| effect == Effect::Copy).copied();
                path.push(Step { function: &self.module.functions[at].name, item, copied });
                next = callee;
            }
            path
        };
        let effects = Effect::ALL.into_iter().zip(&self.found).map(|(effect, links)| (effect, path(effect, links)));
        effects.filter(|(_, path)| !path.is_empty()).collect()
    }
}

/// Find the effects of every function. The module must be valid.
pub fn summarize(module: &Module) -> Summary<'_> {
    let names: HashMap<_, _> = module.functions.iter().enumerate().map(|(n, f)| (f.name.as_str(), n)).collect();
    let callee = |item: &Instruction| if let Op::Call(name, _) = &item.op { Some(names[name.as_str()]) } else { None };
    let instructions = |n: usize| module.functions[n].blocks.iter().flat_map(|block| &block.instructions);
    let count = module.functions.len();
    let calls: Vec<Vec<_>> =
        (0..count).map(|n| instructions(n).filter_map(|item| callee(item).map(|to| (item, to))).collect()).collect();
    let mut callers = vec![Vec::new(); count];
    for (n, calls) in calls.iter().enumerate() {
        for (_, to) in calls {
            callers[*to].push(n);
        }
    }
    let circle = circles(&calls, &callers);
    let fields = module.structs.iter().map(|s| (s.name.as_str().into(), s.fields.iter().map(|f| &f.ty).collect()));
    let sizes = measure_all(&fields.collect());
    let copies: Vec<_> = module.functions.iter().map(|function| copies(function, &sizes)).collect();
    let causes = |effect: Effect, n: usize, item: &Instruction| match effect {
        Effect::Io => matches!(item.op, Op::Print(_)),
        Effect::Arithmetic => match item.op {
            Op::Neg(_) => true,
            Op::Binary(op, ..) => op.is_arithmetic(),
            _ => false,
        },
        Effect::Recursion => callee(item).is_some_and(|to| circle[to] == circle[n]),
        Effect::Copy => copies[n].contains_key(&(item as *const _)),
        Effect::Unknown => matches!(item.op, Op::Foreign(..)),
    };
    let found: Vec<_> = Effect::ALL.into_iter().map(|effect| {
        let mut found: Vec<Link<'_>> =
            (0..count).map(|n| instructions(n).find(|item| causes(effect, n, item)).map(|item| (item, None))).collect();
        // Extend to the callers, one call further each time, so the first path found is a shortest one.
        let mut nearer: Vec<bool> = found.iter().map(Option::is_some).collect();
        let mut work: Vec<usize> = (0..count).filter(|n| nearer[*n]).collect();
        while !work.is_empty() {
            let mut further = Vec::new();
            for n in work.iter().flat_map(|n| &callers[*n]).copied() {
                if found[n].is_none() {
                    found[n] = calls[n].iter().find(|(_, to)| nearer[*to]).map(|(item, to)| (*item, Some(*to)));
                    further.push(n);
                }
            }
            further.iter().for_each(|n| nearer[*n] = true);
            work = further;
        }
        found
    }).collect();
    Summary { module, copies, found }
}

/// The instructions that copy a value.
fn copies(function: &ir::Function, sizes: &Sizes) -> HashMap<*const Instruction, Copied> {
    let (mut types, mut unnamed, mut found) = (HashMap::new(), HashSet::new(), HashMap::new());
    for item in function.blocks.iter().flat_map(|block| &block.instructions) {
        if let Some((register, Type::Ref(ty))) = &item.result {
            types.insert(*register, &**ty);
            if matches!(item.op, Op::Address(slot) if function.slots[slot].name == ir::UNNAMED) {
                unnamed.insert(*register);
            }
        }
        let (to, from) = match item.op {
            Op::Copy(to, from) => (to, from),
            // Filling an array with a new value makes the elements. With an old one it copies.
            Op::Fill(to, from) if types.contains_key(&from) && !unnamed.contains(&from) => (to, from),
            _ => continue,
        };
        let copied = Copied { bytes: measure(types[&to], sizes).size, rebuilt: unnamed.contains(&from) };
        found.insert(item as *const _, copied);
    }
    found
}

/// Label the functions so that two have the same label if each can reach the other (Kosaraju).
fn circles(calls: &[Vec<(&Instruction, usize)>], callers: &[Vec<usize>]) -> Vec<usize> {
    let (mut order, mut seen) = (Vec::new(), vec![false; calls.len()]);
    for root in 0..calls.len() {
        if std::mem::replace(&mut seen[root], true) {
            continue;
        }
        let mut stack = vec![(root, calls[root].iter())];
        while let Some((n, rest)) = stack.last_mut() {
            match rest.next() {
                None => {
                    order.push(*n);
                    stack.pop();
                }
                Some((_, to)) if !std::mem::replace(&mut seen[*to], true) => stack.push((*to, calls[*to].iter())),
                Some(_) => {}
            }
        }
    }
    let mut circle = vec![None; calls.len()];
    for root in order.into_iter().rev() {
        let mut work = vec![root];
        while let Some(n) = work.pop() {
            if circle[n].is_none() {
                circle[n] = Some(root);
                work.extend(&callers[n]);
            }
        }
    }
    circle.into_iter().map(|label| label.expect("every function is in the order")).collect()
}

/// Check the contracts of a program that was accepted, given its IR.
pub fn enforce(program: &Program, module: &Module) -> Result<(), Vec<Diagnostic>> {
    if program.functions.iter().all(|function| function.deny.is_empty()) {
        return Ok(());
    }
    let errors = broken(program, &summarize(module));
    if errors.is_empty() { Ok(()) } else { Err(errors) }
}

/// An error for every broken contract.
pub fn broken(program: &Program, summary: &Summary<'_>) -> Vec<Diagnostic> {
    let contracts = program.functions.iter().flat_map(|f| f.deny.iter().map(|d| (f.name.text.as_str(), d.text.as_str())));
    let denied_by: HashSet<_> = contracts.collect();
    let mut errors = Vec::new();
    for (n, function) in program.functions.iter().enumerate().filter(|(_, function)| !function.deny.is_empty()) {
        let found = summary.of(n);
        for denied in &function.deny {
            let reached = found.iter().find(|(effect, _)| effect.name() == denied.text);
            let Some((effect, path)) = reached.or(found.iter().find(|(effect, _)| *effect == Effect::Unknown)) else {
                continue;
            };
            // A function on the way that denies it too has its own error, and this one follows from it.
            if path[1..].iter().any(|step| denied_by.contains(&(step.function, denied.text.as_str()))) {
                continue;
            }
            let denies = format!("{} denies {}", function.name.text, denied.text);
            let (code, message) = match path.last().map(|step| &step.item.op) {
                Some(Op::Foreign(name, _)) if *effect == Effect::Unknown => {
                    ("E0401", format!("{denies}, but nothing is known about {name}"))
                }
                _ => ("E0400", format!("{denies} but can reach it")),
            };
            let error = path.iter().enumerate().fold(Diagnostic::new(code, denied.span, message), |error, (at, step)| {
                error.note(step.item.span, reason(step, at + 1 == path.len()))
            });
            errors.push(*error);
        }
    }
    errors
}

/// What a step does, in words. The last step of a path causes the effect.
pub fn reason(step: &Step<'_>, last: bool) -> String {
    let name = step.function;
    if let Some(Copied { bytes, rebuilt }) = step.copied {
        let why = if rebuilt { ", because the new value uses the old one" } else { "" };
        return format!("{name} copies {bytes} bytes{why}");
    }
    match &step.item.op {
        Op::Call(callee, _) if last => format!("{name} calls {callee}, which leads back to {name}"),
        Op::Call(callee, _) => format!("{name} calls {callee}"),
        Op::Foreign(callee, _) => format!("{name} calls {callee}, a C function"),
        Op::Binary(op, ..) => format!("{name} uses {}, which may trap", op.symbol()),
        Op::Neg(_) => format!("{name} uses -, which may trap"),
        _ => format!("{name} prints"),
    }
}

/// The summary as text, for people. The source text gives each step its position.
pub fn to_text(module: &Module, text: &str) -> String {
    let (lines, summary) = (Lines::new(text), summarize(module));
    let mut out = Vec::new();
    for (n, function) in module.functions.iter().enumerate() {
        out.push(function.name.clone());
        let effects = summary.of(n);
        for (effect, path) in &effects {
            let steps: Vec<_> = path
                .iter()
                .map(|step| {
                    let what = match (&step.item.op, step.copied) {
                        (_, Some(copied)) => format!("copy of {} bytes", copied.bytes),
                        (Op::Call(name, _) | Op::Foreign(name, _), _) => name.clone(),
                        (Op::Binary(op, ..), _) => op.symbol().into(),
                        (Op::Neg(_), _) => "-".into(),
                        (op, _) => op.name().into(),
                    };
                    let (line, column) = lines.position(step.item.span.start);
                    format!("{what} at {line}:{column}")
                })
                .collect();
            let end = match path.last() {
                Some(Step { function, item, .. }) if matches!(item.op, Op::Call(..)) => {
                    format!(", which leads back to {function}")
                }
                _ => String::new(),
            };
            out.push(format!("  {:<11} {}{end}", effect.name(), steps.join(", ")));
        }
        if effects.is_empty() {
            out.push("  none".into());
        }
    }
    out.join("\n")
}
