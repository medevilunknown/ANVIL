//! What each function can do, itself or through the functions it calls,
//! mirroring compiler/effects.py.
//!
//! A claim covers all code the function can reach, whatever its conditions
//! evaluate to. A missing effect is a promise: no run of the function has it.

use std::collections::{HashMap, HashSet};

use crate::ast::Program;
use crate::ir::{self, Extern, Instruction, Module, Op};
use crate::layout::{files, measure, measure_all, Sizes, Type};
use crate::modules::{plain, Reader, OPENING, STANDARD};
use crate::source::{Diagnostic, Source};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Prints, reads, writes, gets or closes a file, or stops the program with a status.
    Io,
    /// Uses an operator that is checked and may trap.
    Arithmetic,
    /// Can reach a function that leads back to itself, so the depth of its
    /// calls has no limit known here.
    Recursion,
    /// Copies an array or a structure that exists already, also with new. Making a value, passing
    /// it to a function, giving it away and reading a part of it are not copies.
    Copy,
    /// Makes an array with new, also if it has no elements.
    Alloc,
    /// Frees an array, because the variable or field that owns it ends or gets another one.
    Free,
    /// Calls C, which can do anything, and the program does not claim that it has none of the others.
    Unknown,
}

impl Effect {
    pub const ALL: [Effect; 7] = [
        Effect::Io,
        Effect::Arithmetic,
        Effect::Recursion,
        Effect::Copy,
        Effect::Alloc,
        Effect::Free,
        Effect::Unknown,
    ];

    /// Those that a contract can rule out.
    const PROMISES: [Effect; 6] =
        [Effect::Io, Effect::Arithmetic, Effect::Recursion, Effect::Copy, Effect::Alloc, Effect::Free];

    pub fn name(self) -> &'static str {
        match self {
            Effect::Io => "io",
            Effect::Arithmetic => "arithmetic",
            Effect::Recursion => "recursion",
            Effect::Copy => "copy",
            Effect::Alloc => "alloc",
            Effect::Free => "free",
            Effect::Unknown => "unknown",
        }
    }

    /// An effect that a contract can rule out.
    pub fn parse(name: &str) -> Option<Effect> {
        Effect::PROMISES.into_iter().find(|effect| effect.name() == name)
    }
}

/// One instruction on the way to an effect. The last one causes it.
#[derive(Clone, Debug)]
pub struct Step<'a> {
    pub function: &'a str,
    pub item: &'a Instruction,
    pub copied: Option<Copied>,
    /// What owned the arrays that are freed or the files that are closed, such as text or text.bytes, or `ir::UNNAMED`.
    pub ends: Option<String>,
    /// What ends is a file, or has one.
    pub closes: bool,
}

/// What a copying instruction copies.
#[derive(Clone, Copy, Debug)]
pub struct Copied {
    /// None if it is known only while the program runs.
    pub bytes: Option<u64>,
    /// A copy only because the new value uses the one it replaces.
    pub rebuilt: bool,
}

/// What an instruction frees or closes.
#[derive(Clone, Debug)]
struct Ended {
    /// What owned it.
    name: String,
    arrays: bool,
    files: bool,
}

/// For one function, the instruction that has the effect or calls towards it,
/// and the function called.
type Link<'a> = Option<(&'a Instruction, Option<usize>)>;

pub struct Summary<'a> {
    module: &'a Module,
    /// The instructions that copy, by function.
    copies: Vec<HashMap<*const Instruction, Copied>>,
    /// The instructions that free or close, by function.
    ends: Vec<HashMap<*const Instruction, Ended>>,
    /// By effect, in the order of `Effect::ALL`, then by function.
    found: Vec<Vec<Link<'a>>>,
    /// The way to a C function without a claim, by effect as in `Effect::PROMISES`, then by function.
    unclaimed: Vec<Vec<Link<'a>>>,
    /// The way to each C function of the module, then by function.
    foreign: Vec<Vec<Link<'a>>>,
}

impl<'a> Summary<'a> {
    /// The effects of a function, each with a shortest path to its cause.
    pub fn of(&self, function: usize) -> Vec<(Effect, Vec<Step<'a>>)> {
        let effects = Effect::ALL.into_iter().zip(&self.found);
        effects.map(|(e, links)| (e, self.path(function, links, Some(e)))).filter(|(_, p)| !p.is_empty()).collect()
    }

    /// The shortest path to a C function without a claim about this effect. Empty if there is none.
    pub fn unclaimed(&self, function: usize, effect: Effect) -> Vec<Step<'a>> {
        let at = Effect::PROMISES.iter().position(|promise| *promise == effect);
        at.map_or(Vec::new(), |at| self.path(function, &self.unclaimed[at], None))
    }

    /// The C functions that a function can reach, in the order of the source.
    pub fn foreign(&self, function: usize) -> Vec<&'a Extern> {
        self.module.externs.iter().zip(&self.foreign).filter(|(_, links)| links[function].is_some()).map(|(e, _)| e).collect()
    }

    fn path(&self, function: usize, links: &[Link<'a>], effect: Option<Effect>) -> Vec<Step<'a>> {
        let (mut path, mut next) = (Vec::new(), Some(function));
        while let Some((at, (item, callee))) = next.and_then(|at| links[at].map(|link| (at, link))) {
            let copied = self.copies[at].get(&(item as *const _)).filter(|_| effect == Some(Effect::Copy)).copied();
            let function = &self.module.functions[at];
            let ends = self.ends[at].get(&(item as *const _)).map(|ended| ended.name.clone());
            let closes = ends.is_some() && effect == Some(Effect::Io);
            path.push(Step { function: &function.name, item, copied, ends, closes });
            next = callee;
        }
        path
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
    let ends: Vec<_> = module.functions.iter().map(|function| ends(function, module)).collect();
    let externs: HashMap<_, _> = module.externs.iter().map(|e| (e.name.as_str(), e)).collect();
    // Whether an instruction calls a C function of this kind.
    let calls_one = |item: &Instruction, kind: &dyn Fn(&Extern) -> bool| {
        matches!(&item.op, Op::Foreign(name, _) if kind(externs[name.as_str()]))
    };
    let causes = |effect: Effect, n: usize, item: &Instruction| match effect {
        Effect::Io => {
            matches!(item.op, Op::Print(_) | Op::Stop(_) | Op::Standard(..) | Op::OpenFile(..) | Op::ReadFile(..) | Op::WriteFile(..))
                || ends[n].get(&(item as *const _)).is_some_and(|ended| ended.files)
        }
        Effect::Arithmetic => match item.op {
            Op::Neg(_) => true,
            Op::Binary(op, ..) => op.is_arithmetic(),
            _ => false,
        },
        Effect::Recursion => callee(item).is_some_and(|to| circle[to] == circle[n]),
        Effect::Copy => copies[n].contains_key(&(item as *const _)),
        Effect::Alloc => matches!(item.op, Op::New(..) | Op::Clone(_)),
        Effect::Free => ends[n].get(&(item as *const _)).is_some_and(|ended| ended.arrays),
        Effect::Unknown => {
            calls_one(item, &|e| Effect::PROMISES.iter().any(|effect| !e.assumes.contains(effect)))
        }
    };
    let nearest = |cause: &dyn Fn(usize, &Instruction) -> bool| {
        let mut found: Vec<Link<'_>> =
            (0..count).map(|n| instructions(n).find(|item| cause(n, item)).map(|item| (item, None))).collect();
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
    };
    let found = Effect::ALL.into_iter().map(|effect| nearest(&|n, item| causes(effect, n, item))).collect();
    let unclaimed = Effect::PROMISES.into_iter();
    let unclaimed = unclaimed.map(|effect| nearest(&|_, item| calls_one(item, &|e| !e.assumes.contains(&effect)))).collect();
    let each = module.externs.iter();
    let foreign = each.map(|this| nearest(&|_, item| calls_one(item, &|e| e.name == this.name))).collect();
    Summary { module, copies, ends, found, unclaimed, foreign }
}

/// The instructions that copy a value.
fn copies(function: &ir::Function, sizes: &Sizes) -> HashMap<*const Instruction, Copied> {
    let (mut types, mut unnamed, mut found) = (HashMap::new(), HashSet::new(), HashMap::new());
    let mut viewed = HashMap::new();
    for item in function.blocks.iter().flat_map(|block| &block.instructions) {
        if let Some((register, Type::Ref(ty))) = &item.result {
            types.insert(*register, &**ty);
            if matches!(item.op, Op::Address(slot) if function.slots[slot].name == ir::UNNAMED) {
                unnamed.insert(*register);
            }
            if let Op::View(from) = item.op {
                viewed.insert(*register, from);
            }
        }
        let bytes = |register| measure(types[&register], sizes).size;
        let (to, from) = match item.op {
            Op::Copy(to, from) => (to, from),
            Op::New(_, from) if types.contains_key(&from) && !unnamed.contains(&from) => {
                found.insert(item as *const _, Copied { bytes: None, rebuilt: false });
                continue;
            }
            Op::Clone(from) => {
                let fixed = viewed.get(&from).copied();
                if !fixed.is_some_and(|fixed| unnamed.contains(&fixed)) {
                    found.insert(item as *const _, Copied { bytes: fixed.map(bytes), rebuilt: false });
                }
                continue;
            }
            // Filling an array with a new value makes the elements. With an old one it copies.
            Op::Fill(to, from) if types.contains_key(&from) && !unnamed.contains(&from) => (to, from),
            _ => continue,
        };
        let copied = Copied { bytes: Some(bytes(to)), rebuilt: unnamed.contains(&from) };
        found.insert(item as *const _, copied);
    }
    found
}

/// The instructions that free or close something.
fn ends(function: &ir::Function, module: &Module) -> HashMap<*const Instruction, Ended> {
    let types = module.structs.iter().map(|s| (s.name.as_str().into(), s.fields.iter().map(|f| &f.ty).collect())).collect();
    let owned = ir::owned(&module.structs);
    let ended = |name: String, ty: &Type| {
        let files = files(ty, &types, &owned);
        Ended { name, arrays: files.contains(&false), files: files.contains(&true) }
    };
    let fields: HashMap<_, _> = module.structs.iter().map(|s| (s.name.as_str(), &s.fields)).collect();
    // The name and the type of what each register refers to.
    let (mut names, mut found) = (HashMap::<_, (String, &Type)>::new(), HashMap::new());
    for item in function.blocks.iter().flat_map(|block| &block.instructions) {
        match (&item.op, &item.result) {
            (Op::Address(slot), Some((register, Type::Ref(ty)))) => {
                names.insert(*register, (function.slots[*slot].name.clone(), ty));
            }
            (Op::Part(from, number), Some((register, Type::Ref(ty)))) => {
                if let Some((name, Type::Struct(owner))) = names.get(from) {
                    let name = format!("{name}.{}", fields[&**owner][*number].name);
                    names.insert(*register, (name, ty));
                }
            }
            (Op::Free(slot), _) => {
                found.insert(item as *const _, ended(function.slots[*slot].name.clone(), &function.slots[*slot].ty));
            }
            (Op::Drop(from), _) => {
                let (name, ty) = &names[from];
                found.insert(item as *const _, ended(name.clone(), ty));
            }
            _ => {}
        }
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
            let Some(effect) = Effect::parse(&denied.text) else { continue };
            let reached = found.iter().find(|(other, _)| *other == effect).map(|(_, path)| path.clone());
            let known = reached.is_some();
            let path = reached.unwrap_or_else(|| summary.unclaimed(n, effect));
            if path.is_empty() {
                continue;
            }
            // A function on the way that denies it too has its own error, and this one follows from it.
            if path[1..].iter().any(|step| denied_by.contains(&(step.function, denied.text.as_str()))) {
                continue;
            }
            let denies = format!("{} denies {}", function.name.text, denied.text);
            let (code, message) = match path.last().map(|step| &step.item.op) {
                Some(Op::Foreign(name, _)) if !known => {
                    ("E0401", format!("{denies}, but {name} has no @assume(no {})", denied.text))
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
        let Some(bytes) = bytes else { return format!("{name} copies into an array of any length") };
        let why = if rebuilt { ", because the new value uses the old one" } else { "" };
        return format!("{name} copies {bytes} bytes{why}");
    }
    if let (Some(ends), true) = (step.ends.as_deref(), step.closes) {
        return format!("{name} closes {}", if ends == ir::UNNAMED { "a file without a name" } else { ends });
    }
    if let Some(ends) = step.ends.as_deref() {
        return format!("{name} frees {}", if ends == ir::UNNAMED { "an array without a name" } else { ends });
    }
    match &step.item.op {
        Op::Call(callee, _) if last => format!("{name} calls {callee}, which leads back to {name}"),
        Op::Call(callee, _) => format!("{name} calls {callee}"),
        Op::Foreign(callee, _) => format!("{name} calls {callee}, a C function"),
        Op::Binary(op, ..) => format!("{name} uses {}, which may trap", op.symbol()),
        Op::Neg(_) => format!("{name} uses -, which may trap"),
        Op::New(..) | Op::Clone(_) => format!("{name} makes a new array"),
        Op::Stop(_) => format!("{name} stops the program"),
        Op::Standard(_, number) => format!("{name} gets standard {}", ["input", "output", "error"][*number]),
        Op::OpenFile(_, _, number) => format!("{name} {} a file", ["opens", "creates"][*number]),
        Op::ReadFile(..) => format!("{name} reads a file"),
        Op::WriteFile(..) => format!("{name} writes to a file"),
        _ => format!("{name} prints"),
    }
}

/// One line for each public function of the first file. Without positions, it changes only when an effect does.
pub fn public_text(program: &Program, module: &Module) -> String {
    let summary = summarize(module);
    let public: HashSet<_> = program.functions.iter().filter(|f| f.public).map(|f| &*f.name.text).collect();
    let mut lines = Vec::new();
    for (n, function) in module.functions.iter().enumerate() {
        if !public.contains(&*function.name) || plain(&function.name) != function.name {
            continue;
        }
        let mut parts: Vec<_> = summary.of(n).iter().map(|(effect, _)| effect.name().to_string()).collect();
        let trusted = summary.foreign(n).into_iter().filter(|e| !e.assumes.is_empty());
        parts.extend(trusted.map(|e| format!("trusts {}: {}", plain(&e.name), e.claims())));
        lines.push(format!("{}: {}", function.name, if parts.is_empty() { "none".into() } else { parts.join(", ") }));
    }
    lines.join("\n")
}

/// The summary as text, for people. The source text gives each step its position.
pub fn to_text(module: &Module, source: &Source) -> String {
    let (summary, reader) = (summarize(module), Reader::of_module(source, module));
    let mut out = Vec::new();
    for (n, function) in module.functions.iter().enumerate() {
        out.push(function.name.clone());
        let effects = summary.of(n);
        for (effect, path) in &effects {
            let steps: Vec<_> = path
                .iter()
                .map(|step| {
                    let what = match (&step.item.op, step.copied) {
                        (_, Some(Copied { bytes: Some(bytes), .. })) => format!("copy of {bytes} bytes"),
                        (_, Some(_)) => "copy of any length".into(),
                        (Op::Call(name, _) | Op::Foreign(name, _), _) => name.clone(),
                        (Op::Binary(op, ..), _) => op.symbol().into(),
                        (Op::Neg(_), _) => "-".into(),
                        (Op::New(..) | Op::Clone(_), _) => "new".into(),
                        (Op::Free(_) | Op::Drop(_), _) => {
                            let what = if step.closes { "close" } else { "free" };
                            match step.ends.as_deref() {
                                Some(name) if name != ir::UNNAMED => format!("{what} of {name}"),
                                _ => what.into(),
                            }
                        }
                        (Op::Standard(_, number), _) => plain(STANDARD[*number]).into(),
                        (Op::OpenFile(_, _, number), _) => plain(OPENING[*number]).into(),
                        (Op::ReadFile(..), _) => "read".into(),
                        (Op::WriteFile(..), _) => "write".into(),
                        (op, _) => op.name().into(),
                    };
                    format!("{what} at {}", source.at(step.item.span.start))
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
        let trusted: Vec<_> = summary.foreign(n).into_iter().filter(|e| !e.assumes.is_empty()).collect();
        out.extend(trusted.iter().map(|e| format!("  {:<11} {}: {}", "trusted", e.name, e.claims())));
        if effects.is_empty() && trusted.is_empty() {
            out.push("  none".into());
        }
    }
    reader.text(&out.join("\n"))
}
