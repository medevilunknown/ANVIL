# Next steps

Start here in a new session, after `python3 -m unittest discover -s tests -v`.

1. Port `compiler/ir.py` and `lowering.py` to `crates/anvil-syntax`, compared through `emit-ir --json`. `checker::Facts` lists types and uses by source span. Lowering may need them attached to tree nodes instead, so settle that first. Rename the crate when it covers more than the frontend.
2. Report more than one semantic error per run.
3. Decide in a Mend RFC whether a discarded function result should be an error. It is accepted now.
4. Bound native call depth or document the platform behaviour more precisely.

Practical notes

- On macOS the first launch of a new executable took about 500 ms here, against 6 ms afterwards. Warm up before timing. Test time is mostly this.
- Changing the grammar or a type rule means changing the Python module, the Rust crate, the Mend specification and Mend's editor grammar.
- Mend copies `compiler/*.py`, `tests/test_anvil.py` and `examples/*.mend`. Use `workspace.py sync` from the parent folder after a change reaches `main`.
