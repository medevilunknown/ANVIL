# Roadmap

Ordered by dependency. An item is done when it has a specification entry, corpus programs and a passing differential run.

1. **Rust pipeline.** The lexer, parser and checker are ported and compared with the bootstrap. IR and its validator come next, then C emission and a driver, after which the Python compiler becomes the reference implementation only.
2. **Arrays and structures.** Fixed-size values first. They make bounds checks and data layout measurable without a heap.
3. **Foreign functions.** `extern` declarations over the C ABI. Every foreign call has unknown effects unless declared otherwise.
4. **Effect summaries.** Propagate allocation, I/O and unknown effects through calls, following [Mend RFC 0001](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0001-resource-contracts.md).
5. **Heap allocation and ownership.** Needs its own RFC.
6. **Backend interface.** Compare LLVM with the C path on correctness, compile time, binary size and memory before adopting it.
