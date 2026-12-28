# Next steps

Start here in a new session, after `python3 -m tests.parallel`.

1. Changing a value in place, question 1 of [Mend RFC 0002](https://github.com/medevilunknown/Mend/blob/main/docs/rfcs/0002-arrays-and-structures.md). It needs an accepted design in Mend first. The `copy` effect now shows where it would help: `board = step(board)` copies the whole board, because `step` reads the old one while it makes the new one.
2. ([issue 9](https://github.com/medevilunknown/ANVIL/issues/9)) Decide how people get the Rust version: prebuilt executables from CI, and whether Mend pins a binary, a crate or keeps the Python copy. The Python version works offline without a build, so it stays pinned until this is settled.
3. ([Mend issue 4](https://github.com/medevilunknown/Mend/issues/4)) Decide in a Mend RFC whether a discarded function result should be an error. It is accepted now.
4. `ir.validate` in Python copies the set of defined registers along every path, so it is slow for one long function with many branches. The Rust version follows only registers used outside their own block. Port that back if it starts to matter.

Practical notes

- On macOS the first launch of a new executable took about 500 ms here, against 6 ms afterwards. Warm up before timing. Test time is mostly this, so `tests.parallel` helps a lot, and Linux is faster: `notebooks/tests.ipynb` runs everything in Google Colab.
- Changing the grammar or a type rule means changing the Python module, the Rust crate, the Mend specification and Mend's editor grammar.
- Mend copies `compiler/*.py`, `tests/test_anvil.py` and `examples/*.mend`. Use `workspace.py sync` from the parent folder after a change reaches `main`.
