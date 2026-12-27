# Next steps

Start here in a new session, after `python3 -m unittest discover -s tests -v`.

1. Give the Rust version a driver with the commands of `compiler/anvil.py`: `check`, `run`, `build`, `emit-ast`, `emit-ir` and `emit-c`. This needs rendered diagnostics with source excerpts and the text IR dump. Run the conformance corpus through it. Rename the crate in that change. Decide whether `interpret` is ported or stays in Python as the independent reference.
2. Report more than one semantic error per run.
3. Decide in a Mend RFC whether a discarded function result should be an error. It is accepted now.
4. Bound native call depth or document the platform behaviour more precisely.
5. `ir.validate` in Python copies the set of defined registers along every path, so it is slow for one long function with many branches. The Rust version follows only registers used outside their own block. Port that back if it starts to matter.

Practical notes

- On macOS the first launch of a new executable took about 500 ms here, against 6 ms afterwards. Warm up before timing. Test time is mostly this.
- Changing the grammar or a type rule means changing the Python module, the Rust crate, the Mend specification and Mend's editor grammar.
- Mend copies `compiler/*.py`, `tests/test_anvil.py` and `examples/*.mend`. Use `workspace.py sync` from the parent folder after a change reaches `main`.
