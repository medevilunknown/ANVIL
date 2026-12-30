# Architecture

```text
source.py     the files of a program → one text, line index, spans, diagnostics
lexer.py      text → tokens with spans
parsing.py    tokens → syntax tree (syntax.py), and the files it imports
modules.py    imports and names → one unique name for every function and structure, part of checker.check
checker.py    names, types, mutability, return paths; annotates the tree
   ├─ interpreter.py   reference execution of the checked tree
lowering.py   checked tree → typed IR (ir.py)
ir.validate   structural and type checks on every module before use
ownership.py  IR → proof that every array made with new is freed once, part of ir.validate
ranges.py     IR → the checks that can never fail
emit_c.py     IR → C11
layout.py     how types are written and how large their values are, for the stages above
effects.py    what each function can do, through its calls
anvil.py      command line driver; the host C compiler builds the executable
```

All files are in [compiler](../compiler). The language they implement is specified in the
[Mend specification](https://github.com/medevilunknown/Mend/blob/main/docs/SPEC.md).

## Boundaries

1. **Spans.** Every token, tree node and IR instruction has a half-open source range. Positions shown to people are one-based lines and columns counted in Unicode scalar values. JSON uses UTF-8 byte offsets. A `Source` can hold several files: their texts follow each other with a line break between them, and offsets count through all of them. So a span alone says which file it is in. Only files after the first are named, as in `rows.mend:3:5`, and the output for a program of one file has no trace of them. 
2. **Modules.** The command line gets one file. The parser adds the files that it imports to the `Source`, then the files that those import, each one once, as in [Mend RFC 0008](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0008-modules.md). A path starts at the folder of the first file and cannot leave it. Its letter case must match the disk, so a program that works on macOS also works on Linux. A name without quotes, as in `from text`, is `text.mend` in the library folder: `lib` next to the folder of the compiler, or the one that `--library` names. That file is called `text` in messages and traps, and paths of a program always end in `.mend`, so the two cannot be confused. A file of the library imports only from the library. The name `system` is no file: what it has is part of the compiler, `stop`, `File`, `input`, `output`, `errors`, `read` and `write` from [Mend RFC 0009](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0009-files-and-arguments.md), with unique names such as `stop@system`. Anvil has no library itself. Mend has one, and the tests use `tests/conformance/library`. `modules.py` then finds what each name in each file means, reports circles, private names and names that are not there, and gives every function and structure a unique name: `half` in the first file stays `half`, and in file number 2 it becomes `half@2`. Later stages see one long program without imports. Messages turn the unique names back, and add the file only when several files declare that name. In C, `half@2` is `mend_2_half`.
3. **Tree.** The parser limits nesting and expression depth to 128, so later recursive passes are bounded. The checker limits types in the same way, because `let b = [a]` can make them deeper with every line. A value can have at most 2^28 bytes. A syntax error ends compilation.
4. **IR.** A function is a control flow graph. A *slot* holds a named binding and may be stored repeatedly. A *register* is assigned once. An array or structure lives only in a slot. A register refers to it or to a part of it: `index` and `part` go from a value to one inside it, `read` and `write` work on a number, `bool` or `str`. `narrow` makes a `u8` from an `i64` and can stop the program, `widen` goes back. `round` makes an `f64` from an `i64`, and `truncate` goes back and can stop the program. `fadd`, `fsub`, `fmul`, `fdiv`, `fneg` and `fsqrt` work on `f64` and never stop it. A constant `f64` is written in hexadecimal, as in `0x1.8000000000000p+0`, so no digit is lost between the stages. A parameter for arrays of any length is a register of type `&[i64]`, an address and a length: `view` makes one from a reference to a fixed array, `length` reads its length, and `index` checks against it. `bytes` makes one of type `&[u8]` from a `str`. It refers to constant memory, so nothing owns or frees it. An array made with `new` is the only thing outside of slots. The slot or register that holds one has the type `[i64]` and owns it. `new` and `clone` make one, `take` moves it from a slot to a register, `store` moves it to an empty slot, and `free $slot` ends it. A reference `&[i64]` only looks. A structure with a field of type `[i64]` owns that array. It lives in a slot like any other, but is never copied: `move` takes it from one place to another, `put` gives an array to an empty field, `drop` frees all arrays in the place that a register refers to, and `free $slot` does the same for a slot. A function that takes one for good gets a reference to it and frees it. `lends` in the IR says for each parameter whether the function can change it, because it can then replace arrays inside. A `File` is owned by the same rules and uses the same instructions: it lives in a slot, `standard` puts standard input, output or errors into an empty place and `open_file` a file by name, `move` gives it away, and `drop` and `free` close it. `read_file` and `write_file` work on a reference to one. Lowering writes each `free` where the program decides it: at the end of a block, before `return`, before the variable gets another array, after the statement for an array without a name, and in one branch of an `if` when the other gave the array away. Operands are evaluated left to right. `&&` and `||` become branches. An assignment makes the new value directly in its place, unless the value uses the variable that is assigned. Then it is finished in an unnamed slot and copied.
5. **Validation.** `ir.validate` checks operand types, call signatures, branch targets, and that a register is defined on every path that uses it. `ownership.py` then follows every path through the graph and rejects a function in which an array is freed or a file is closed twice, never, or used after it is gone. It follows each array inside a structure on its own, a structure has to be whole when it is read or returned, and a reference into one is stale after a call that could have replaced its arrays. It knows nothing about the scopes and branches from which lowering placed the frees, so it does not repeat a mistake made there. A failure is a compiler bug, not a source error.
6. **Effects.** Each IR instruction lists its own effects: `io` for `print`, `stop`, `standard`, `open_file`, `read_file` and `write_file`, `trap` for checked arithmetic, for `index`, for `narrow` and `truncate`, for `new` and `clone`, and for calls, which stop when the stack is used up. `effects.py` adds up what a function can do through all its calls: `io`, `arithmetic` (a checked operator), `recursion` (it can reach a function that leads back to itself), `copy` (a `copy` instruction, a `fill` with an array or structure that exists already, or `new` with one, with the size from `layout.py` if it is known before the program runs), `alloc` (`new` or `clone`) and `free` (`free` or `drop`, with the variable or field whose array it is, such as `text.bytes`). Closing a file is `io` and not `free`, so the types decide which of the two a `drop` has, or both. Lowering writes every place where an array is freed into the IR, so nothing has to be guessed. The last one, `unknown`, means that the function can reach a C function (`foreign` in the IR) and `@assume` does not rule out all six. A contract looks only at the claims for its own effect. Conditions are not evaluated, so a claim covers more than any run does, and a missing effect is a promise. A wrong index is not an effect, and neither is a number that does not fit in a byte or, from a fraction, in an `i64`: a function that denies `arithmetic` can still stop because of one. Each effect comes with a shortest path to its cause. `@deny(...)` before a function is a contract. `effects.enforce` runs after validation for every action except `emit-ast` and `graph`, and only once the program has no other errors. `graph` reports broken contracts instead of failing. `effects --public` prints one line for each public function of a file, without positions, and accepts a file without `main`. A library keeps that output next to its code, and a test compares the two.
7. **C backend.** `run`, `build` and `emit-c` first leave out the functions that `main` cannot reach, with `ir.used`. All of them went through every check before that, and the other outputs still have them. Conditions are not evaluated, so a call in `if false` counts. C functions stay, because their declarations are compared with the headers. Strings are emitted as fixed-width octal escapes, so source text cannot become C syntax. Signed overflow, division, array indexes and conversions to a byte are checked before the operation, so the generated arithmetic avoids C undefined behaviour. `ranges.py` finds the checks that can never fail, and those are left out. It follows the smallest and largest value of each `i64` slot through the control flow graph, and how far one number can be above another. The length of an array is such a number too, so `i < a.len` rules out the check of `a[i]`. Both are narrowed where a branch compares numbers, also in `&&` and `||`, and it gives up on very large functions. Only a `store` changes an `i64` slot. A length is forgotten when its array is replaced or when its structure is lent to a call. With `--keep-checks` every check stays, and the program must behave the same. Programs with fractions get a block that refuses extra precision and `-ffast-math`, and keeps clang from joining a multiplication and an addition. gcc does not join them because `anvil` passes `-std=c11`. A program that prints gives the C library a fixed buffer first, and finds the digits of a fraction itself, so that `print` never allocates. `new` calls `malloc`, and the program stops if the length is negative or there is not enough memory. The C compiler may drop an array that is never read, and then a program that asked for too much does not stop. If `main` takes the arguments, the generated code first checks that each one is UTF-8, because a `str` always is, and passes them as an array that is never freed. `read_file` and `write_file` call `read` and `write` of the system, at most 1 GB at a time and again after a signal. Both check the range and the direction of the file first. If a program opens files, each `free` and `drop` of one calls `anvil_close_file`, which leaves the standard files alone. Writing to standard output first sends what `print` has collected. If the system refuses, the program prints its reason and exits with status 1. Standard input, output and errors stay open when their owner ends, so closing generates no code yet. `stop` calls `exit` and is an ordinary instruction, so the paths behind it are checked like all others. With several files, the generated code has a list of their names, and a line number counts through all files until it is printed. Loops are emitted with `goto`, because C11 lets a compiler assume some `while` loops terminate. Each C function that the program declares gets a wrapper `anvil_c_NAME`, or `anvil_c_2_NAME` in file number 2, in which the C compiler compares the declaration with the header. With `--test-claims` the wrapper also redirects the output during the call, if the program assumes that there is none.
8. **Driver.** `check`, `interpret` and the `emit` actions never start a C compiler. `run` uses a temporary executable. Generated programs are compiled at `-O2`. C files from `--with` are compiled along with them, and headers are also searched next to the first file of the program and next to those C files.

## Interfaces for tools

| Command | Schema |
| --- | --- |
| `emit-ast FILE` | `anvil-ast/0` |
| `emit-ir FILE --json` | `anvil-ir/0` |
| `effects FILE --json` | `anvil-effects/0` |
| `graph FILE` | `anvil-graph/0` |
| any action with `--json`, on stderr | `anvil-diagnostic/1` |
| `anvil-dump --check FILE...`, one line per file | `anvil-types/0` or `anvil-diagnostic/1` |
| `anvil-dump --ir FILE...`, one line per file | `anvil-ir/0` or `anvil-diagnostic/1` |
| `anvil-dump --effects FILE...`, one line per file | `anvil-effects/0` or `anvil-diagnostic/1` |
| `anvil-dump --graph FILE...`, one line per file | `anvil-graph/0` or `anvil-diagnostic/1` |
| `anvil-dump --c FILE...`, one line per file | `anvil-c/0` or `anvil-diagnostic/1` |

Version 0 schemas can change without notice.

For a program of several files, the `file` of a diagnostic or a graph is the first one. An error, a note or another place in a different file has a `file` of its own, and its `span` counts from the start of that file. The other schemas have spans that count through all files, and `files` says where each one starts. Functions and structures of the first file keep their names, and the others have the number of their file in the list, as in `half@2`. The tree of `emit-ast` is written before that, so it has the names from the source, the `imports` and what is `public`.

`graph` is for tools that draw a program, such as [Revim](https://github.com/medevilunknown/revim). It answers even when a contract is broken, because that is when a picture helps most:

- `functions` holds one entry for each function: `name`, `line`, `column` and `span` of the name, `body` with the span of the whole function, `params` and `result`.
- `calls` names each function called once, with every place that calls it in `sites`. `callee` is the `name` of another entry.
- `denies` lists the contract. `result` is `verified` if no C function is reachable and neither is the effect, `trusted` if this rests on `@assume`, `unknown` if a claim is missing, and `violated` if Mend code has the effect. `kept` is true for the first two.
- `foreign` lists every C function that can be reached, with what the program `assumes` about it.
- `effects` lists what the function can do. `path` leads from it to a cause, with a sentence for each step in `reason`.
- `errors` holds the broken contracts, written as in `anvil-diagnostic/1`. It can be shorter than the list of contracts with `kept: false`, because only the function closest to the cause gets an error.

A program with any other error has no graph. The command then fails with the usual diagnostic.

## Rust version

[crates/anvil](../crates/anvil) reimplements every stage from source text to C and has its own command line, `anvil`. `anvil-dump` describes many files at once for the tests. The interpreter is not ported: it stays in Python as an independent reference. `tests/test_differential.py` requires byte-identical spans, equal trees, equal types and name resolution, equal IR down to block and register numbers, byte-identical C, and equal diagnostics with their notes. It uses the corpus, damaged and mistyped generated programs, depth limits, and programs with several errors, where both must report the same ones in the same order. Any change to the grammar, a type rule, lowering or the generated C lands in both, in one commit.

`tests/test_rust_driver.py` compares the command line itself: rendered errors, exit codes, dumps, and the corpus compiled and run by the Rust version.

Because the C is identical, the native test runs of the corpus and of generated programs cover both versions.

The Rust checker does not annotate the tree. It returns `Facts`: the type of each expression and the declaration behind each use, keyed by span. Lowering reads them. The Rust IR uses enums, so an instruction with the wrong number of operands or a block without a terminator cannot be written. Its validator checks the rest and has its own tests, because the comparison only ever sees valid IR. The Python version stays authoritative until the Rust pipeline can replace it.

## How correctness is tested

- `tests/conformance/run`: programs with expected output and traps, executed by the interpreter and by native code at `-O0` with `--keep-checks`, `-O2` and `-O2` with the portable arithmetic fallback.
- `tests/conformance/reject`: programs with the code and position of every expected error. An extra follow-on error fails the test.
- `test_c_agrees_about_sizes`: the C compiler confirms the size and alignment that `layout.py` gives for random structures, because the stack check depends on them.
- `tests/generate.py`: seeded random programs comparing the interpreter with native code. Set `ANVIL_FUZZ=150` for a longer run.
- `tests/test_ranges.py`: runs the IR of 4,800 generated programs with every check, and fails if one that was called unnecessary would have stopped the program.
- `tests/test_ownership.py`: native programs count what they make and free while AddressSanitizer watches, and the numbers must match the interpreter, which frees arrays by a rule of its own while it runs. In generated programs, removing or repeating any single `free` must be found by `ownership.py`.
- `tests/test_effects.py`: the interpreter records what every function really does while the corpus and generated programs run. Anything the compiler did not claim fails the test. On random call graphs the claims must also be exact.

`python3 -m tests.parallel` runs every test in a process of its own, as many at once as there are cores. `notebooks/tests.ipynb` does the same on Linux in Google Colab.

The interpreter shares the lexer, parser and checker with the native path, so differential tests cannot find mistakes in those. The corpus covers them.

## Known gaps

How deep calls can nest depends on the stack size, the C compiler and its settings. The generated C compares the stack position with the size the system reports and traps when less than a quarter is left, or when the arrays and structures of the next function would not fit above that. The estimate can be wrong in unusual cases: a single function whose variables, apart from arrays and structures, need more than that quarter, an environment of several megabytes, or a system other than macOS and Linux, where 1 MiB is assumed. Then the process can still crash.

The interpreter has limits of its own, 1000 calls and 2^27 elements for one `new`, and reports them as limits of the interpreter.

On Linux, the system can promise more memory than it has. A program is then ended by the system when it uses the memory, and not by the check in `new`.
