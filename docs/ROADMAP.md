# Roadmap

Ordered by dependency. An item is done when it has a specification entry, corpus programs and a passing differential run.

1. **Rust pipeline.** The Rust version compiles, builds and runs programs, compared with the bootstrap at every stage. What remains is using it by default: prebuilt executables, so that people do not need Rust, and a decision on how Mend pins it.
2. **Changing in place.** Works: a function can change an array or structure that its caller lends. [Mend RFC 0003](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0003-changing-in-place.md) is still a draft.
3. **Foreign functions.** Works, as in [Mend RFC 0004](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0004-calling-c.md): numbers, fractions, bytes and arrays of them, declarations that are compared with the header, claims about output, and `--test-claims` to find false ones. Text, other C types and structures are open.
4. **Contracts.** `@deny` works for printing, checked arithmetic, recursion, copies, and making and freeing arrays. C functions have unknown effects, unless `@assume` makes a claim. A limit on the size of the stack is open. This follows [Mend RFC 0001](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0001-resource-contracts.md).
5. **Fewer checks.** Checks that the range of each number rules out are gone. What still costs time is counters, such as `lines = lines + 1` in a loop, because nothing in the program limits them. *Finished when* clang builds gain too.
6. **Heap allocation and ownership.** [Mend RFC 0006](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0006-memory.md) is a draft. Its five steps work: parameters for arrays of any length, output without allocation, arrays made with `new` that have one owner and are freed without a garbage collector, the effects `alloc` and `free`, and structures that own such arrays. Still open: arrays with elements that own something, and what happens when the memory runs out, which stops the program for now.
7. **Fractions.** `f64` works, as in [Mend RFC 0007](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0007-fractions.md). `f32`, which halves the memory of large tables, comes when a program needs it.
8. **Backend interface.** Compare LLVM with the C path on correctness, compile time, binary size and memory before adopting it.
