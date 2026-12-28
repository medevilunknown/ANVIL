# Decisions

**001 · Split the bootstrap into modules, keep it in Python.** The single-file version had no place for a tree or IR. It still uses only the standard library, so Mend's pinned copy works offline.

**002 · Integer overflow traps.** Wrapping hides bugs and C leaves signed overflow undefined. Every build traps, so behaviour does not depend on build mode. Rust, for comparison, [panics in debug builds](https://doc.rust-lang.org/reference/expressions/operator-expr.html) and lets flags control the check. The cost is measured in [Mend's benchmark](https://github.com/medevilunknown/Mend/tree/main/bench).

**003 · Slots plus single-assignment registers.** Full SSA needs phi nodes or block arguments, and no pass here would use them yet. The C compiler already promotes slots to registers. Revisit when Anvil gains its own optimizations.

**004 · Interpret the tree, not the IR.** An IR interpreter would repeat any lowering mistake. Interpreting the checked tree lets differential tests cover lowering and C emission.

**005 · No semicolons, and a statement starts with a keyword or a name.** An expression can therefore continue across a line break without ambiguity. A bare `1 + 2` is rejected.

**006 · No shadowing.** The first bootstrap rejected duplicate names in `main`. Nested scopes follow the same rule. Sibling blocks can reuse a name.

**007 · Port one stage at a time.** The Rust version covers only what is tested for equality with Python. See [architecture](architecture.md#rust-version).

**008 · Box diagnostics in Rust.** Recursive passes keep a `Result` in every stack frame. Storing notes inline made frames larger, and the depth test overflowed a 2 MiB test thread in a debug build. With boxed errors it passes with 1.75 MiB, less than before notes were added.

**009 · Key checker results by span.** Every expression has its own span, because parentheses make no node and an operator always covers more than its operands. That keeps the Rust tree immutable without giving nodes numbers. If a later change creates nodes with equal spans, the comparison of types with the bootstrap fails.

**010 · Build into place with a rename.** `build` writes a new file and renames it over the old one. Overwriting an executable while it runs made macOS kill the new program at launch.

**011 · Apache License 2.0 with the LLVM exception.** It is permissive and includes a patent grant. Anvil puts its own runtime code into the C it generates, so the exception matters: people can ship compiled programs without carrying our notices. Mend and Anvil use the same terms, because Mend includes a copy of the compiler.

**012 · Report every name and type error, without follow-on errors.** After an error the checker goes on with an unknown type, and nothing is said about an unknown value. A missing name is reported once per function, a missing function once per program and a missing `mut` once per binding. After a duplicate name, uses may mean either one, so neither is held against them. A wrong declaration can still give many errors, because each use really disagrees with it. Syntax errors stop at the first: guessing how to go on produces errors that are not real. `--json` prints one `anvil-diagnostic/1` document with a list of errors, which replaces `anvil-diagnostic/0`.

**013 · Measure the stack instead of counting calls.** A call that would go too deep traps with its position, and output printed before it is kept. A fixed number of calls would be too high for functions with many variables or too low for small ones. Calls to functions that call nothing are not checked, because the space kept free is enough for them. In Mend Bench and one program that does little but call, the check cost less than the difference between runs. A guard page with a signal handler would also cost nothing, but it is different on each system and cannot say which call it was.

**014 · A helper process removes the temporary folder.** `anvil run` in Rust starts a small shell that waits on a pipe and removes the folder when the pipe closes. The system closes it when `anvil` ends, also after Ctrl-C or SIGKILL. Catching signals would need unsafe code or a dependency and could not cover SIGKILL. Removing old folders on the next run would have to guess which ones are still in use. Without `/bin/sh` the folder stays behind after an interruption, as before.

**015 · Infer effects over the whole program, and test the claims against real runs.** `anvil effects` works on the IR before any optimization, so the answer does not depend on the C compiler. `recursion` is separate from the `trap` effect of a call, because almost every call can trap when the stack is used up, and that would say nothing. A static claim is only worth something if it is never wrong, so the interpreter records what each function does and the tests fail if a run does more than was claimed. Recomputing the whole program each time is simple and fast enough now. Separate modules will need summaries at their boundaries.

**016 · `@deny` is checked by every action and reported once per cause.** A contract that only `check` enforced could be broken by a program that runs. It needs the IR, so `check` now lowers the program: for 8,764 generated lines the median of 9 runs went from 229 to 294 ms in Python on an M2, and is 21 ms in Rust. If a function on the way to the cause denies the same effect, only that function gets an error, because the callers are fine once it is. `deny` is not a reserved word: it is special only after `@`.

**017 · Arrays live in slots, and registers refer to them.** The IR has one instruction for each thing that happens to an array: `item`, `set`, `put`, `fill` and `copy`. A `copy` appears only where the source copies an existing array, or where an assignment has to finish the new value before it replaces the old one. A function that gives an array writes it to a place its caller provides, so `let b = f(a)` copies nothing. Passing structures by value in C would have been less work, but then the C compiler decides what is copied.

**018 · Count arrays in the stack check.** The check before a call adds the arrays of the caller and the callee. Small arrays fit in the space that is kept free, so leaf functions with less than 1024 bytes of them are still not checked. Larger functions are checked at every call, `main` included, and are not inlined: otherwise their arrays would be part of a caller that was never checked for them. The trap says that arrays do not fit, because "too many nested calls" would be wrong for a program without any. On a program that does little but call, the CPU time did not change (median of 15 runs on an M2: 0.370 s before, 0.369 s after).

**019 · One way to reach a part of a value.** The array instructions `item`, `set` and `put` of decision 017 are gone. `index` and `part` give a reference to an element or field, and `read` and `write` use it. Nesting needs no further instructions, because a reference to a part works like a reference to the whole. A structure keeps its name as its type and its fields are listed once in the module, in the order of the source, which is also their order in C. On a sieve the CPU time did not change (median of 15 runs on an M2: 0.404 s before, 0.399 s after).

**020 · The place first, then the value.** `a[i].x = f()` finds the place, with all index checks, before it calls `f`. The first version of arrays checked after the value. With nesting that would mean checking the last index after the value and all others before it, which nobody could remember. Now everything happens from left to right.

**021 · Limit the size and depth of types.** `[2 of a]` doubles a value with each line, so types can grow beyond any number. A value has at most 2^28 bytes, as much as the largest array of `str` that was already allowed. Types nest at most 128 levels, like expressions.

**022 · Every copy that the generated C makes is an effect.** Mend RFC 0002 lists copies that the source asks for, like `let b = a`. There was one more: `a = f(a)` finishes the new value elsewhere and then copies it. Leaving it out would have made `@deny(copy)` a promise with an exception that nobody can see, so it counts, and the error says why it is there. In return, `a = f(b)` now makes the value directly in `a`, which was a copy before. Whether the value uses `a` is decided by name for the whole variable, so `a[0] = f(a[1])` counts as a copy although the parts differ. Filling an array from a value that exists counts as well. Filling it with a new value does not: each element is written once, which is what making an array means. An `i64`, a `bool` and the address of a `str` are never counted.

**023 · The graph answers when a contract is broken.** Every other command stops at a broken contract. A tool that draws a program needs the opposite: the picture matters most at that moment. So `graph` treats a broken contract as part of the answer and exits with 0. It is an export of its own instead of an option of `effects`, because it also needs the calls, the signatures and the contracts, and because `effects` promises that what it prints belongs to an accepted program. Positions are given as lines and columns as well as bytes, so that a tool does not have to count them again.

**024 · Two licenses, one choice.** This replaces decision 011. The license is now MIT or Apache 2.0 with the LLVM exception, and each user chooses. MIT is short and widely known. The Apache option keeps the patent grant, and lets people ship compiled programs without our notices. Copies that were published under Apache 2.0 stay available under it.. The logos are not included.
