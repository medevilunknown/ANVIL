# Architecture

```text
source.py     bytes → text, line index, spans, diagnostics
lexer.py      text → tokens with spans
parsing.py    tokens → syntax tree (syntax.py)
checker.py    names, types, mutability, return paths; annotates the tree
   ├─ interpreter.py   reference execution of the checked tree
lowering.py   checked tree → typed IR (ir.py)
ir.validate   structural and type checks on every module before use
emit_c.py     IR → C11
arrays.py     how array types are written, for the stages above
effects.py    what each function can do, through its calls
anvil.py      command line driver; the host C compiler builds the executable
```

All files are in [compiler](../compiler). The language they implement is specified in the
[Mend specification](https://github.com/medevilunknown/Mend/blob/main/docs/SPEC.md).

## Boundaries

1. **Spans.** Every token, tree node and IR instruction has a half-open source range. Positions shown to people are one-based lines and columns counted in Unicode scalar values. JSON uses UTF-8 byte offsets.
2. **Tree.** The parser limits nesting and expression depth to 128, so later recursive passes are bounded. A syntax error ends compilation.
3. **IR.** A function is a control flow graph. A *slot* holds a named binding and may be stored repeatedly. A *register* is assigned once. An array lives only in a slot, and a register holds a reference to it. Operands are evaluated left to right. `&&` and `||` become branches.
4. **Validation.** `ir.validate` checks operand types, call signatures, branch targets, and that a register is defined on every path that uses it. A failure is a compiler bug, not a source error.
5. **Effects.** Each IR instruction lists its own effects: `io` for print, `trap` for checked arithmetic, for reading or writing an array element, and for calls, which stop when the stack is used up. `effects.py` adds up what a function can do through all its calls: `io`, `arithmetic` (a checked operator) and `recursion` (it can reach a function that leads back to itself). Conditions are not evaluated, so a claim covers more than any run does, and a missing effect is a promise. A wrong index is not an effect: a function that denies `arithmetic` can still stop because of one. Each effect comes with a shortest path to its cause. `@deny(...)` before a function is a contract. `effects.enforce` runs after validation for every action except `emit-ast`, and only once the program has no other errors.
6. **C backend.** Strings are emitted as fixed-width octal escapes, so source text cannot become C syntax. Signed overflow, division and array indexes are checked before the operation, so the generated arithmetic avoids C undefined behaviour. Loops are emitted with `goto`, because C11 lets a compiler assume some `while` loops terminate.
7. **Driver.** `check`, `interpret` and the `emit` actions never start a C compiler. `run` uses a temporary executable. Generated programs are compiled at `-O2`.

## Interfaces for tools

| Command | Schema |
| --- | --- |
| `emit-ast FILE` | `anvil-ast/0` |
| `emit-ir FILE --json` | `anvil-ir/0` |
| `effects FILE --json` | `anvil-effects/0` |
| any action with `--json`, on stderr | `anvil-diagnostic/1` |
| `anvil-dump --check FILE...`, one line per file | `anvil-types/0` or `anvil-diagnostic/1` |
| `anvil-dump --ir FILE...`, one line per file | `anvil-ir/0` or `anvil-diagnostic/1` |
| `anvil-dump --effects FILE...`, one line per file | `anvil-effects/0` or `anvil-diagnostic/1` |
| `anvil-dump --c FILE...`, one line per file | `anvil-c/0` or `anvil-diagnostic/1` |

Version 0 schemas can change without notice.

## Rust version

[crates/anvil](../crates/anvil) reimplements every stage from source text to C and has its own command line, `anvil`. `anvil-dump` describes many files at once for the tests. The interpreter is not ported: it stays in Python as an independent reference. `tests/test_differential.py` requires byte-identical spans, equal trees, equal types and name resolution, equal IR down to block and register numbers, byte-identical C, and equal diagnostics with their notes. It uses the corpus, damaged and mistyped generated programs, depth limits, and programs with several errors, where both must report the same ones in the same order. Any change to the grammar, a type rule, lowering or the generated C lands in both, in one commit.

`tests/test_rust_driver.py` compares the command line itself: rendered errors, exit codes, dumps, and the corpus compiled and run by the Rust version.

Because the C is identical, the native test runs of the corpus and of generated programs cover both versions.

The Rust checker does not annotate the tree. It returns `Facts`: the type of each expression and the declaration behind each use, keyed by span. Lowering reads them. The Rust IR uses enums, so an instruction with the wrong number of operands or a block without a terminator cannot be written. Its validator checks the rest and has its own tests, because the comparison only ever sees valid IR. The Python version stays authoritative until the Rust pipeline can replace it.

## How correctness is tested

- `tests/conformance/run`: programs with expected output and traps, executed by the interpreter and by native code at `-O0`, `-O2` and `-O2` with the portable arithmetic fallback.
- `tests/conformance/reject`: programs with the code and position of every expected error. An extra follow-on error fails the test.
- `tests/generate.py`: seeded random programs comparing the interpreter with native code. Set `ANVIL_FUZZ=150` for a longer run.
- `tests/test_effects.py`: the interpreter records what every function really does while the corpus and generated programs run. Anything the compiler did not claim fails the test. On random call graphs the claims must also be exact.

The interpreter shares the lexer, parser and checker with the native path, so differential tests cannot find mistakes in those. The corpus covers them.

## Known gaps

How deep calls can nest depends on the stack size, the C compiler and its settings. The generated C compares the stack position with the size the system reports and traps when less than a quarter is left, or when the arrays of the next function would not fit above that. The estimate can be wrong in unusual cases: a single function whose variables, apart from arrays, need more than that quarter, an environment of several megabytes, or a system other than macOS and Linux, where 1 MiB is assumed. Then the process can still crash.

The interpreter has a limit of its own, 1000 calls, and reports it as a limit of the interpreter.
