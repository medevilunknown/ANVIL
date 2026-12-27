//! Emit portable C11 from validated IR, mirroring compiler/emit_c.py byte for byte.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use crate::checker::{Array, Element, Type};
use crate::ir::{BinaryOp, Constant, End, Function, Instruction, Module, Op, Register};
use crate::source::Lines;

const HEADER: &str = "\
#include <inttypes.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>";

/// For the size of the stack.
const LIMITS: &str = "\
#if defined(__unix__) || defined(__APPLE__)
#include <sys/resource.h>
#endif";

const STRING: &str = "typedef struct { const char *data; size_t size; } anvil_str;";

/// Functions with at least this many bytes of arrays are checked at every call. The rest fits the space kept free.
const LARGE: u64 = 1024;

const TRAP: &str = r#"static _Noreturn void anvil_trap(const char *reason, int line, int column) {
  fflush(stdout);
  fprintf(stderr, "trap: %s at %d:%d\n", reason, line, column);
  exit(101);
}"#;

const CALL: &str = r#"/* The stack grows down. A quarter of it stays free for calls that are not checked. */
static uintptr_t anvil_stack_end;

static inline uintptr_t anvil_stack(void) {
#if defined(__GNUC__)
  return (uintptr_t)__builtin_frame_address(0);
#else
  char here;
  return (uintptr_t)&here;
#endif
}

static void anvil_start(void) {
#if defined(__unix__) || defined(__APPLE__)
  uintptr_t size = 8 * 1024 * 1024, most = 1024 * 1024 * 1024;
  struct rlimit limit;
  if (getrlimit(RLIMIT_STACK, &limit) == 0 && limit.rlim_cur != RLIM_INFINITY)
    size = limit.rlim_cur < most ? (uintptr_t)limit.rlim_cur : most;
#else
  uintptr_t size = 1024 * 1024;
#endif
  anvil_stack_end = anvil_stack() - size / 4 * 3;
}

/* Before a call. The arrays of the caller and the callee need this many bytes. */
static inline void anvil_call(uint64_t arrays, int line, int column) {
  uintptr_t here = anvil_stack();
  if (here < anvil_stack_end || here - anvil_stack_end < arrays)
    anvil_trap(arrays < 1024 ? "too many nested calls" : "arrays do not fit on the stack", line, column);
}"#;

/// Inlining would move a large array to the caller, which was not checked for it.
const APART: &str = "\
#if defined(__GNUC__)
#define ANVIL_APART __attribute__((noinline))
#else
#define ANVIL_APART
#endif";

const OVERFLOW: &str = r#"static inline int64_t anvil_NAME(int64_t a, int64_t b, int line, int column) {
#if defined(__GNUC__) && !defined(ANVIL_PORTABLE_ARITH)
  int64_t r;
  if (__builtin_NAME_overflow(a, b, &r)) anvil_trap("integer overflow", line, column);
  return r;
#else
  if (CONDITION) anvil_trap("integer overflow", line, column);
  return a SYMBOL b;
#endif
}"#;

// Conditions that hold when the mathematical result does not fit.
const ADD_OVERFLOWS: &str = "(b > 0 && a > INT64_MAX - b) || (b < 0 && a < INT64_MIN - b)";
const SUB_OVERFLOWS: &str = "(b < 0 && a > INT64_MAX + b) || (b > 0 && a < INT64_MIN + b)";
const MUL_OVERFLOWS: &str = "a > 0 ? (b > 0 ? a > INT64_MAX / b : b < INT64_MIN / a)
            : (b > 0 ? a < INT64_MIN / b : a != 0 && b < INT64_MAX / a)";

const DIVIDE: &str = r#"static inline int64_t anvil_NAME(int64_t a, int64_t b, int line, int column) {
  if (b == 0) anvil_trap("division by zero", line, column);
  if (a == INT64_MIN && b == -1) anvil_trap("integer overflow", line, column);
  return a SYMBOL b;
}"#;

const NEG: &str = r#"static inline int64_t anvil_neg(int64_t a, int line, int column) {
  if (a == INT64_MIN) anvil_trap("integer overflow", line, column);
  return -a;
}"#;

const INDEX: &str = r#"static inline size_t anvil_index(int64_t index, int64_t size, int line, int column) {
  if (index < 0 || index >= size) anvil_trap("index out of range", line, column);
  return (size_t)index;
}"#;

const PRINT_I64: &str = r#"static void anvil_print_i64(int64_t value) {
  if (printf("%" PRId64 "\n", value) < 0) exit(1);
}"#;

const PRINT_BOOL: &str = r#"static void anvil_print_bool(bool value) {
  if (puts(value ? "true" : "false") < 0) exit(1);
}"#;

const PRINT_STR: &str = r"static void anvil_print_str(anvil_str value) {
  if (fwrite(value.data, 1, value.size, stdout) != value.size || putchar('\n') < 0) exit(1);
}";

/// A function in the C runtime. Only those a program needs are emitted, in
/// the order of `HELPERS`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Helper {
    Binary(BinaryOp),
    Neg,
    Index,
    Print(Type),
}

const HELPERS: [Helper; 10] = [
    Helper::Binary(BinaryOp::Add),
    Helper::Binary(BinaryOp::Sub),
    Helper::Binary(BinaryOp::Mul),
    Helper::Binary(BinaryOp::Div),
    Helper::Binary(BinaryOp::Rem),
    Helper::Neg,
    Helper::Index,
    Helper::Print(Type::I64),
    Helper::Print(Type::Bool),
    Helper::Print(Type::Str),
];

impl Helper {
    fn needed_by(op: &Op, types: &Types) -> Option<Helper> {
        match op {
            Op::Binary(op, ..) if op.is_arithmetic() => Some(Helper::Binary(*op)),
            Op::Neg(_) => Some(Helper::Neg),
            Op::Item(..) | Op::Set(..) => Some(Helper::Index),
            Op::Print(value) => Some(Helper::Print(types.of[value])),
            _ => None,
        }
    }

    fn can_trap(self) -> bool {
        !matches!(self, Helper::Print(_))
    }

    fn code(self) -> String {
        match self {
            Helper::Binary(op) => {
                let template = match op {
                    BinaryOp::Add => OVERFLOW.replace("CONDITION", ADD_OVERFLOWS),
                    BinaryOp::Sub => OVERFLOW.replace("CONDITION", SUB_OVERFLOWS),
                    BinaryOp::Mul => OVERFLOW.replace("CONDITION", MUL_OVERFLOWS),
                    _ => DIVIDE.into(),
                };
                template.replace("NAME", op.name()).replace("SYMBOL", op.symbol())
            }
            Helper::Neg => NEG.into(),
            Helper::Index => INDEX.into(),
            Helper::Print(Type::I64) => PRINT_I64.into(),
            Helper::Print(Type::Bool) => PRINT_BOOL.into(),
            Helper::Print(_) => PRINT_STR.into(),
        }
    }
}

/// The registers of one function.
struct Types {
    /// In the order they are assigned in the text, for declarations.
    ordered: Vec<(Register, Type)>,
    of: HashMap<Register, Type>,
}

impl Types {
    fn new(function: &Function) -> Self {
        let items = function.blocks.iter().flat_map(|block| &block.instructions);
        let ordered: Vec<_> = items.filter_map(|item| item.result).collect();
        Types { of: ordered.iter().copied().collect(), ordered }
    }
}

/// The module must have passed validation. The text is the source it came
/// from, which gives traps their line and column.
pub fn emit(module: &Module, text: &str) -> String {
    let lines = Lines::new(text);
    let functions: Vec<_> = module.functions.iter().map(|f| (f, Types::new(f))).collect();
    let needed: HashSet<_> = functions
        .iter()
        .flat_map(|(f, types)| {
            let items = f.blocks.iter().flat_map(|block| &block.instructions);
            items.filter_map(|item| Helper::needed_by(&item.op, types))
        })
        .collect();
    // Functions that call others. A leaf uses the space that stays free, so calls to it are not checked.
    // A leaf with large arrays is checked.
    let arrays: HashMap<_, _> = module.functions.iter().map(|f| (&*f.name, array_bytes(f))).collect();
    let is_deep = |f: &&Function| calls(f).next().is_some() || arrays[&*f.name] >= LARGE;
    let deep: HashSet<_> = module.functions.iter().filter(is_deep).map(|f| &*f.name).collect();
    let frames = Frames { arrays, deep };
    let large_main = frames.arrays["main"] >= LARGE;
    let checked = large_main || module.functions.iter().flat_map(calls).any(|name| frames.deep.contains(name));
    let mut parts = vec![HEADER.to_string()];
    if checked {
        parts.push(LIMITS.into());
    }
    parts.push(STRING.into());
    let mut held = Vec::new();
    for f in &module.functions {
        for ty in f.slots.iter().map(|slot| slot.ty).chain([f.result]) {
            if let Some(array) = ty.array().filter(|array| !held.contains(array)) {
                held.push(array);
            }
        }
    }
    if !held.is_empty() {
        let types = held.iter().map(|array| {
            let Array { length, element } = array;
            format!("typedef struct {{ {} item[{length}]; }} {};", c_type(element.ty()), c_type(Type::Array(*array)))
        });
        parts.push(types.collect::<Vec<_>>().join("\n"));
    }
    if checked || needed.iter().any(|helper| helper.can_trap()) {
        parts.push(TRAP.into());
    }
    if checked {
        parts.push(CALL.into());
    }
    if frames.arrays.values().any(|size| *size >= LARGE) {
        parts.push(APART.into());
    }
    parts.extend(HELPERS.iter().filter(|helper| needed.contains(helper)).map(|helper| helper.code()));
    let declarations: Vec<_> = module.functions.iter().map(|f| signature(f, &frames) + ";").collect();
    parts.push(declarations.join("\n"));
    parts.extend(functions.iter().map(|(f, types)| function(f, types, &lines, &frames)));
    let mut start = String::from(if checked { "  anvil_start();\n" } else { "" });
    if let Some(main) = module.functions.iter().find(|f| large_main && f.name == "main") {
        let (line, column) = lines.position(main.span.start);
        writeln!(start, "  anvil_call({}, {line}, {column});", frames.arrays["main"]).expect("writing to a string");
    }
    parts.push(format!("int main(void) {{\n{start}  mend_main();\n  return fflush(stdout) != 0;\n}}"));
    parts.join("\n\n") + "\n"
}

/// The names a function calls.
fn calls(f: &Function) -> impl Iterator<Item = &str> {
    f.blocks.iter().flat_map(|block| &block.instructions).filter_map(|item| match &item.op {
        Op::Call(name, _) => Some(&**name),
        _ => None,
    })
}

/// What is known about the stack each function needs.
struct Frames<'a> {
    /// The bytes of its arrays. Those it is given are in its caller.
    arrays: HashMap<&'a str, u64>,
    /// The functions that are checked before a call.
    deep: HashSet<&'a str>,
}

fn array_bytes(f: &Function) -> u64 {
    let arrays = f.slots[f.params..].iter().filter_map(|slot| slot.ty.array());
    let bytes = arrays.map(|Array { length, element }| {
        let size = match element {
            Element::I64 => 8,
            Element::Bool => 1,
            Element::Str => 16,
        };
        (u64::from(length) * size).div_ceil(16) * 16
    });
    bytes.sum()
}

/// The C type of a value, or of a reference to an array.
fn c_type(ty: Type) -> String {
    match ty {
        Type::I64 => "int64_t".into(),
        Type::Bool => "bool".into(),
        Type::Str => "anvil_str".into(),
        Type::Unit => "void".into(),
        Type::Array(Array { length, element }) => format!("anvil_{}_{length}", element.ty()),
        Type::Ref(array) => c_type(Type::Array(array)) + " *",
    }
}

/// A declaration without its semicolon.
fn declare(ty: Type, name: &str) -> String {
    let kind = c_type(ty);
    if kind.ends_with('*') { kind + name } else { format!("{kind} {name}") }
}

fn signature(f: &Function, frames: &Frames) -> String {
    let mut params: Vec<_> = f.slots[..f.params]
        .iter()
        .enumerate()
        .map(|(n, slot)| declare(slot.ty.array().map_or(slot.ty, Type::Ref), &format!("s{n}")))
        .collect();
    let mut result = f.result;
    if let Type::Array(array) = result {
        params.push(declare(Type::Ref(array), "result"));
        result = Type::Unit;
    }
    let params = if params.is_empty() { "void".into() } else { params.join(", ") };
    let apart = if frames.arrays[&*f.name] >= LARGE { "ANVIL_APART " } else { "" };
    format!("static {apart}{} mend_{}({params})", c_type(result), f.name)
}

fn function(f: &Function, types: &Types, lines: &Lines, frames: &Frames) -> String {
    let mut out = signature(f, frames) + " {";
    let mut line = |text: String| {
        out.push('\n');
        out.push_str(&text);
    };
    for (n, slot) in f.slots.iter().enumerate().skip(f.params) {
        let zero = match slot.ty {
            Type::Bool => " = false",
            Type::Str => " = {0, 0}",
            Type::Array(_) => "",
            _ => " = 0",
        };
        line(format!("  {}{zero};", declare(slot.ty, &format!("s{n}"))));
    }
    for (register, ty) in &types.ordered {
        line(format!("  {};", declare(*ty, &format!("r{register}"))));
    }
    for (n, block) in f.blocks.iter().enumerate() {
        if n > 0 {
            line(format!("b{n}:;"));
        }
        for item in &block.instructions {
            match &item.op {
                Op::Call(name, _) if frames.deep.contains(&**name) => {
                    let (row, column) = lines.position(item.span.start);
                    let size = frames.arrays[&*f.name] + frames.arrays[&**name];
                    line(format!("  anvil_call({size}, {row}, {column});"));
                }
                _ => {}
            }
            line(format!("  {};", instruction(item, f, types, lines)));
        }
        line(match block.terminator.end {
            End::Jump(target) => format!("  goto b{target};"),
            End::Branch { condition, then, otherwise } => {
                format!("  if (r{condition}) goto b{then}; else goto b{otherwise};")
            }
            End::Return(Some(value)) => format!("  return r{value};"),
            End::Return(None) => "  return;".into(),
        });
    }
    out + "\n}"
}

fn instruction(item: &Instruction, f: &Function, types: &Types, lines: &Lines) -> String {
    let length = |place: &Register| match types.of[place] {
        Type::Ref(array) => array.length,
        ty => unreachable!("the validator rejects a place of type {ty}"),
    };
    let item_at = |place: &Register, index: &Register| {
        let (line, column) = lines.position(item.span.start);
        format!("r{place}->item[anvil_index(r{index}, {}, {line}, {column})]", length(place))
    };
    let value = match &item.op {
        Op::Store(slot, value) => return format!("s{slot} = r{value}"),
        Op::Set(place, index, value) => return format!("{} = r{value}", item_at(place, index)),
        Op::Put(place, value, index) => return format!("r{place}->item[{index}] = r{value}"),
        Op::Fill(place, value) => {
            return format!("for (size_t i = 0; i < {}; i++) r{place}->item[i] = r{value}", length(place));
        }
        Op::Copy(place, source) => return format!("*r{place} = *r{source}"),
        Op::Item(place, index) => item_at(place, index),
        Op::Address(slot) if *slot < f.params => format!("s{slot}"),
        Op::Address(slot) => format!("&s{slot}"),
        Op::Result => "result".into(),
        Op::Const(value) => literal(value),
        Op::Load(slot) => format!("s{slot}"),
        Op::Call(name, args) => {
            let args: Vec<_> = args.iter().map(|arg| format!("r{arg}")).collect();
            format!("mend_{name}({})", args.join(", "))
        }
        Op::Not(value) => format!("!r{value}"),
        Op::Print(value) => format!("anvil_print_{}(r{value})", types.of[value]),
        Op::Neg(value) => {
            let (line, column) = lines.position(item.span.start);
            format!("anvil_neg(r{value}, {line}, {column})")
        }
        Op::Binary(op, left, right) if op.is_arithmetic() => {
            let (line, column) = lines.position(item.span.start);
            format!("anvil_{}(r{left}, r{right}, {line}, {column})", op.name())
        }
        Op::Binary(op, left, right) => format!("r{left} {} r{right}", op.symbol()),
    };
    match item.result {
        Some((register, _)) => format!("r{register} = {value}"),
        None => value,
    }
}

fn literal(value: &Constant) -> String {
    match value {
        Constant::Bool(value) => value.to_string(),
        // The digits of the smallest value do not fit before the sign applies.
        Constant::I64(i64::MIN) => "INT64_MIN".into(),
        Constant::I64(value) => format!("INT64_C({value})"),
        Constant::Str(value) => {
            // Fixed-width octal escapes keep input bytes out of C syntax.
            let mut out = String::from("(anvil_str){\"");
            for byte in value.bytes() {
                write!(out, "\\{byte:03o}").expect("writing to a string");
            }
            write!(out, "\", {}}}", value.len()).expect("writing to a string");
            out
        }
    }
}
