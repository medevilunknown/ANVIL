# Roadmap

Ordered by dependency. An item is done when it has a specification entry, corpus programs and a passing differential run.

1. **Rust pipeline.** The Rust version compiles, builds and runs programs, compared with the bootstrap at every stage. What remains is using it by default: prebuilt executables, so that people do not need Rust, and a decision on how Mend pins it.
2. **Changing in place.** Arrays, structures and the `copy` effect work. A function that changes a large value still has to return a new one. Lending a variable to a call would avoid that. It is the first open question of [Mend RFC 0002](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0002-arrays-and-structures.md).
3. **Foreign functions.** `extern` declarations over the C ABI. Every foreign call has unknown effects unless declared otherwise.
4. **Contracts.** `@deny` works for printing, checked arithmetic, recursion and copies. Unknown effects and trusted declarations come with foreign functions, allocation with the heap. This follows [Mend RFC 0001](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0001-resource-contracts.md).
5. **Heap allocation and ownership.** Needs its own RFC.
6. **Backend interface.** Compare LLVM with the C path on correctness, compile time, binary size and memory before adopting it.
