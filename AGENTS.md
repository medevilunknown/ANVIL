# Working on Anvil

This repository owns compiler development. Mend owns the language project and public experiments. Preserve the .mend extension and the check, emit-c, build and run commands.

Read README.md and docs/architecture.md first. From the repository root run python3 -m unittest discover -s tests -v and python3 compiler/anvil.py run examples/greeting.mend. Include a failing input and an executable example with each language change. Keep check and emit-c independent of native tools. Treat input as data and avoid shell evaluation.

Suggested next task: add source ranges to the intermediate representation and test the I/O attribution described in docs/architecture.md. Distinguish measurements from inferred effects. Keep the existing C path available for comparison.
