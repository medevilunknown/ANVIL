# Next steps

Start here in a new session, after `python3 -m tests.parallel`.

1. Bytes reach C as arrays of `u8`. Decide how text does: C wants `char *` with a zero at the end, and a `str` is a constant without operations. A C function that changes a number of its caller, as in `unsigned long *size`, also still needs an adapter. The gaps in calling C are in [STATUS](STATUS.md).
2. `ranges.py` leaves out checks. It does not see that a counter cannot pass the number of rounds of its loop, it does not know that an index is less than the length of an array of any length, it forgets what the left side of `&&` says after the condition, and it looks at one function at a time. Counters matter most: in `wc` they are most of what checks cost.
3. ([issue 9](https://github.com/medevilunknown/ANVIL/issues/9)) Decide how people get the Rust version: prebuilt executables from CI, and whether Mend pins a binary, a crate or keeps the Python copy. The Python version works offline without a build, so it stays pinned until this is settled.
4. The five steps of [Mend RFC 0006](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0006-memory.md) are built. An array cannot have elements that own something, such as a list of texts. That needs a loop to free it, a value for a place that was given away, and an answer to what `a[i] = move b` does with the old element. Wait for a program that needs it. `@assume(no free)` could be tested like `no alloc`.
5. ([Mend issue 4](https://github.com/medevilunknown/Mend/issues/4)) Decide in a Mend RFC whether a discarded function result should be an error. It is accepted now.
6. `ir.validate` in Python copies the set of defined registers along every path, so it is slow for one long function with many branches. The Rust version follows only registers used outside their own block. Port that back if it starts to matter.

Practical notes

- On macOS the first launch of a new executable took about 500 ms here, against 6 ms afterwards. Warm up before timing. Test time is mostly this, so `tests.parallel` helps a lot, and Linux is faster: `notebooks/tests.ipynb` runs everything in Google Colab.
- Changing the grammar or a type rule means changing the Python module, the Rust crate, the Mend specification and Mend's editor grammar.
- Mend copies `compiler/*.py`, `tests/test_anvil.py` and `examples/*.mend`. Use `workspace.py sync` from the parent folder after a change reaches `main`.
