# Working on Anvil

This repository owns compiler development. Mend owns the language project and public experiments. Preserve the .mend extension and the check, emit-c, build and run commands.

Read docs/NEXT-STEPS.md, docs/STATUS.md and docs/architecture.md first. From the repository root run python3 -m tests.parallel. It runs every test at the same time and, with cargo installed, cargo test and cargo clippy. Words after it select tests by name.

Each language change needs a program in tests/conformance/run or reject, the same change in the Rust parser or checker, and an update to docs/SPEC.md in Mend. Keep check, interpret and the emit actions independent of native tools. Treat input as data and avoid shell evaluation. The bootstrap supports Python 3.9 and uses only the standard library.

Distinguish measurements from inferred effects. Do not overwrite files in benchmarks/results.
