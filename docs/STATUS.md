# Status

Updated 2026-12-28. The compiler is an experimental bootstrap. No version has been released.

| Area | State |
| --- | --- |
| Lexer, parser, syntax tree, spans | Implemented in Python. Rust version tested for equivalence |
| Names, types, mutability, return paths | Implemented in Python. Rust version tested for equivalence |
| `i64`, `bool`, `str` values | Implemented. Strings are constants, with no operations besides passing and printing |
| `let`, `let mut`, assignment, block scope | Implemented |
| Arrays of `i64`, `bool` or `str` with a fixed length | Implemented: index checks, passing without a copy. No arrays of arrays. The first step of [Mend RFC 0002](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0002-arrays-and-structures.md) |
| Functions, recursion, `if`, `while`, `return` | Implemented |
| Overflow, division, index, call depth and array space checks | Implemented as runtime traps with source positions |
| Typed IR, validator, text and JSON dumps | Implemented in Python. Rust version tested for equivalence |
| Command line | Python, and Rust without `interpret` |
| Reference interpreter | Implemented in Python only |
| C11 backend | Implemented in Python, macOS and Linux. Rust version tested for byte-identical output |
| Diagnostics with codes, source excerpts and JSON | Implemented. Reports every name and type error, but only the first syntax error |
| Effects | `anvil effects` reports printing, checked arithmetic and recursion through calls, with the path to the cause. Implemented in Python. Rust version tested for equivalence |
| Contracts | `@deny(io, arithmetic, recursion)` on a function, checked at compile time. Nothing is unknown or trusted yet, because there are no foreign functions |
| Optimization passes | None. The C compiler optimizes |
| Floats, structures, modules, heap allocation, ownership, foreign calls | Not started |
| Windows | Not tested |

Changes that can break programs written for the first bootstrap: `mut`, `if`, `else`, `while`, `return`, `true` and `false` are now reserved, and only space, tab, CR and LF count as whitespace.
