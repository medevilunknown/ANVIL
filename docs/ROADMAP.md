# Roadmap

Ordered by dependency. An item is done when it has a specification entry, corpus programs and a passing differential run.

1. **Rust pipeline.** The Rust version compiles, builds and runs programs, compared with the bootstrap at every stage. What remains is using it by default: prebuilt executables, so that people do not need Rust, and a decision on how Mend pins it.
2. **Changing in place.** Works: a function can change an array or structure that its caller lends. [Mend RFC 0003](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0003-changing-in-place.md) is still a draft.
3. **Foreign functions.** Programs can call C functions with numbers, and the C compiler checks the declarations. Still to do from [Mend RFC 0004](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0004-calling-c.md): claims about what a C function does, test builds that watch those claims, arrays, and a real library as an example.
4. **Contracts.** `@deny` works for printing, checked arithmetic, recursion and copies. C functions have unknown effects, which break every contract. Trusted declarations come next, allocation with the heap. This follows [Mend RFC 0001](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0001-resource-contracts.md).
5. **Heap allocation and ownership.** Needs its own RFC.
6. **Backend interface.** Compare LLVM with the C path on correctness, compile time, binary size and memory before adopting it.
