# Next steps

Start here in a new session, after `python3 -m unittest discover -s tests -v`.

1. ([issue 9](https://github.com/medevilunknown/ANVIL/issues/9)) Decide how people get the Rust version: prebuilt executables from CI, and whether Mend pins a binary, a crate or keeps the Python copy. The Python version works offline without a build, so it stays pinned until this is settled.
2. ([issue 7](https://github.com/medevilunknown/ANVIL/issues/7)) Report more than one semantic error per run.
3. ([Mend issue 4](https://github.com/medevilunknown/Mend/issues/4)) Decide in a Mend RFC whether a discarded function result should be an error. It is accepted now.
4. ([issue 6](https://github.com/medevilunknown/ANVIL/issues/6)) Bound native call depth or document the platform behaviour more precisely.
5. `ir.validate` in Python copies the set of defined registers along every path, so it is slow for one long function with many branches. The Rust version follows only registers used outside their own block. Port that back if it starts to matter.
6. ([issue 10](https://github.com/medevilunknown/ANVIL/issues/10)) Interrupting `anvil run` in the Rust version leaves its temporary folder behind. Cleaning up needs a signal handler, which needs unsafe code or a dependency.

Practical notes

- On macOS the first launch of a new executable took about 500 ms here, against 6 ms afterwards. Warm up before timing. Test time is mostly this.
- Changing the grammar or a type rule means changing the Python module, the Rust crate, the Mend specification and Mend's editor grammar.
- Mend copies `compiler/*.py`, `tests/test_anvil.py` and `examples/*.mend`. Use `workspace.py sync` from the parent folder after a change reaches `main`.
