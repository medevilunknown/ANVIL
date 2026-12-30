# Status

Updated 2026-12-30. The compiler is an experimental bootstrap. No version has been released.

| Area | State |
| --- | --- |
| Lexer, parser, syntax tree, spans | Implemented in Python. Rust version tested for equivalence |
| Names, types, mutability, return paths | Implemented in Python. Rust version tested for equivalence |
| `i64`, `bool`, `str` values | Implemented. Strings are constants, with no operations besides passing and printing |
| Bytes | Experimental: `u8` holds 0 to 255. `u8(n)` stops the program if the number does not fit, `i64(b)` always works. Bytes can be compared, printed, stored in arrays and structures, and passed to C. There is no arithmetic on them: convert to `i64` first. It implements [Mend RFC 0005](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0005-bytes.md), which is a draft |
| Fractions | Experimental: `f64`, written as `1.5` or `1.5e-7`, with `+ - * /`, unary `-` and all comparisons. They follow IEEE 754, so `1.0 / 0.0` is `inf` and nothing stops the program. `f64(n)` rounds to the nearest fraction, and `i64(x)` cuts off the digits after the point and stops the program if the number does not fit. `print` shows the fewest digits that read back as the same number. The generated C refuses `-ffast-math` and does not join a multiplication and an addition, so every computer gives the same result. There are no `f32`, `%` or functions such as a square root, but C has them. It implements [Mend RFC 0007](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0007-fractions.md), which is a draft |
| `let`, `let mut`, assignment, block scope | Implemented |
| Arrays with a fixed length | Implemented: any element type, index checks, passing without a copy |
| Arrays of any length | Experimental: `fn sum(a: [i64])` accepts an array of `i64` of every length. `.len`, elements, `mut` and passing it on work, also to C. Its index checks always stay. The first step of [Mend RFC 0006](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0006-memory.md), which is a draft |
| Ownership | Experimental: `new [n of 0]`, `new [1, 2]` and `new a` make an array whose length can be chosen while the program runs. One variable owns it. `move a` gives it to another variable or to a function with a parameter `move a: [i64]`, `return a` gives it to the caller, and any later use of `a` is an error. An array that nobody took is freed at the end of its block, without a garbage collector. If the memory runs out, the program stops. An array of any length cannot be inside another array or a structure yet, and no effect shows which functions allocate. The third step of RFC 0006 |
| Structures | Implemented: fields of any type, values built by field name, assignment to a part such as `a.rows[1].x`. No comparison, printing or methods. The second step of [Mend RFC 0002](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0002-arrays-and-structures.md) |
| Changing in place | Experimental: `fn sort(mut a: [6 of i64])`, called as `sort(mut table)`. Arrays, structures and parts of them can be lent. [Mend RFC 0003](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0003-changing-in-place.md) is a draft |
| Calling C | Experimental: `extern "stdlib.h" fn labs(n: i64) -> i64`, with `i64`, `f64`, `u8`, `bool` and arrays of numbers. C can change only an array that is lent with `mut`. The C compiler compares each declaration with the header. `--with FILE.c` and `--lib NAME` add code. It implements [Mend RFC 0004](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0004-calling-c.md), which is a draft |
| Functions, recursion, `if`, `while`, `return` | Implemented |
| Overflow, division, index, call depth and array space checks | Implemented as runtime traps with source positions |
| Typed IR, validator, text and JSON dumps | Implemented in Python. Rust version tested for equivalence |
| Command line | Python, and Rust without `interpret` |
| Reference interpreter | Implemented in Python only |
| C11 backend | Implemented in Python, macOS and Linux. Rust version tested for byte-identical output |
| Output | `print` allocates no memory, on macOS and Linux. A test counts it. Output goes through a fixed buffer of 64 KB, and on a terminal every line appears at once |
| Diagnostics with codes, source excerpts and JSON | Implemented. Reports every name and type error, but only the first syntax error |
| Effects | `anvil effects` reports printing, checked arithmetic, recursion and copies through calls, with the path to the cause. Implemented in Python. Rust version tested for equivalence |
| Contracts | `@deny(io, arithmetic, recursion, copy)` on a function, checked at compile time. A function that can reach C keeps a contract only if each C function on the way has a claim such as `@assume(no io)`. Otherwise the result is unknown and the program is rejected (`E0401`). `anvil graph` says for each contract whether it is verified, trusted, unknown or violated. `--test-claims` stops a program when a function with `@assume(no io)` writes to standard output or standard error |
| Graph for other tools | `anvil graph` exports functions, calls, effects and contracts as JSON, broken contracts included. Implemented in Python. Rust version tested for equivalence |
| Fewer checks | Overflow, division, index and byte checks that can never fail are left out, as in `while i < a.len { a[i] = 0 i = i + 1 }`. `--keep-checks` keeps them. With gcc two of the five Mend Bench programs ran 14% and 19% faster and three the same. With clang nothing changed, because it already does this. Rust version tested for byte-identical output |
| Other optimization passes | None. The C compiler optimizes |
| Modules | Not started |
| Windows | Not tested |

Changes that can break programs written for the first bootstrap: a function can no longer be called `u8`, `f64` or `i64`, `mut`, `if`, `else`, `while`, `return`, `true`, `false`, `struct`, `new` and `move` are now reserved, and only space, tab, CR and LF count as whitespace. In `a[i] = f()` the index is now checked before `f` is called.

Calls to C are compared with the header when the program is built. Accepted: the same type, and a conversion that keeps every value, such as `bool` to a C `int` or a C `int` to `i64`. An array of `i64`, with a fixed length or any, fits `const int64_t *`, a lent one also `int64_t *`. Arrays of `u8` fit `uint8_t` in the same way, and arrays of `f64` fit `double`. All of them fit a pointer to `void`. Refused: a wrong number of arguments, a pointer to anything else, a pointer that lets C change an array that is not lent, a type that is too small or has no sign, an address as a result, a fraction for a number without one or the other way round, an `f64` for a C `float`, any number for a C `bool`, any other type as a `bool` result, and a header that leaves the parameters open, as in `int f();`.

Known gaps in calling C: C functions for text take `char *`, and an array of `u8` does not fit that, so they need an adapter in C. The header is trusted, so a library that was built from a different one is not noticed. The length of an array is not compared with anything, so C can read and write past its end, and nothing notices if C keeps the address after the call. More arguments than the header names are accepted for a function with `...`, without a check of their types. The stack check does not know how much space a C function needs. The interpreter stops at a call to C.

`--test-claims` sees only calls that happen, and only standard output and standard error. A function that writes to another file, uses the network, or writes later from another thread or process is not noticed, and output of another thread during a call is blamed on that call. If a C function ends the program with a signal during a watched call, what it wrote is lost. Claims about `arithmetic`, `recursion` and `copy` cannot be tested, and the report says so.
