# Next steps

Start here in a new session, after `python3 -m tests.parallel`.

1. The `copy` effect, step 3 of [Mend RFC 0002](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0002-arrays-and-structures.md). In the IR, `copy` also appears where a new value is finished before it replaces the old one, as in `a = f(a)`, and `fill` copies when its value is an array or structure. The effect should describe the source, so the lowering has to mark which copies the source asked for. `anvil effects` should show the size, which `layout.measure` gives.
2. ([issue 9](https://github.com/medevilunknown/ANVIL/issues/9)) Decide how people get the Rust version: prebuilt executables from CI, and whether Mend pins a binary, a crate or keeps the Python copy. The Python version works offline without a build, so it stays pinned until this is settled.
3. ([Mend issue 4](https://github.com/medevilunknown/Mend/issues/4)) Decide in a Mend RFC whether a discarded function result should be an error. It is accepted now.
4. `ir.validate` in Python copies the set of defined registers along every path, so it is slow for one long function with many branches. The Rust version follows only registers used outside their own block. Port that back if it starts to matter.

Practical notes

- On macOS the first launch of a new executable took about 500 ms here, against 6 ms afterwards. Warm up before timing. Test time is mostly this, so `tests.parallel` helps a lot, and Linux is faster: `notebooks/tests.ipynb` runs everything in Google Colab.
- Changing the grammar or a type rule means changing the Python module, the Rust crate, the Mend specification and Mend's editor grammar.
- Mend copies `compiler/*.py`, `tests/test_anvil.py` and `examples/*.mend`. Use `workspace.py sync` from the parent folder after a change reaches `main`.
