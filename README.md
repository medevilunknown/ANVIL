<img src="brand/anvil-icon.svg" alt="Anvil silhouette" width="104">

# Anvil

The experimental compiler for [Mend](https://github.com/medevilunknown/Mend). Anvil parses and type-checks Mend, lowers it to a typed intermediate representation and emits C11. The system C compiler generates the executable. See [what works today](docs/STATUS.md).

## Run your first program

Use Python 3.9+ and a C11 compiler on Linux or macOS. On macOS, verify that `python3 --version` and `cc --version` work in Terminal.

```sh
git clone https://github.com/medevilunknown/ANVIL.git
cd ANVIL
python3 compiler/anvil.py run examples/greeting.mend
```

[examples/greeting.mend](examples/greeting.mend)

```rust
fn main() {
    let greeting = "Hello from Anvil!"
    print(greeting)
    print("Mend → C11 → native")
}
```

Expected output

```text
Hello from Anvil!
Mend → C11 → native
```

## Inspect each step

| Command from the repository root | Result |
| --- | --- |
| `python3 compiler/anvil.py check examples/primes.mend` | Validate without executing or requiring a C compiler |
| `python3 compiler/anvil.py interpret examples/primes.mend` | Run with the reference interpreter, no C compiler needed |
| `python3 compiler/anvil.py emit-ast examples/primes.mend` | Print the syntax tree as JSON |
| `python3 compiler/anvil.py emit-ir examples/primes.mend` | Print the typed IR with source positions and effects. Add `--json` for tools |
| `python3 compiler/anvil.py emit-c examples/primes.mend` | Print the C11 program |
| `python3 compiler/anvil.py build examples/primes.mend` | Write `build/primes` |
| `./build/primes` | Run the native binary |
| `python3 -m unittest discover -s tests -v` | Run the test suite |

A rejected program exits with status 1 and explains where:

```text
total.mend:3:3: error[E0302]: cannot assign to immutable binding total
  3 |   total = 2
    |   ^^^^^
total.mend:2:7: note: declare it with let mut to allow assignment
  2 |   let total = 1
    |       ^^^^^
```

A runtime trap, such as overflow or division by zero, exits with status 101. `--json` prints diagnostics as JSON.

Choose a C compiler executable with `--cc clang` or `--cc gcc`. The default is the CC environment variable or `cc`. The option accepts one executable path without flags. Direct LLVM generation and additional language frontends are future work.

## Develop in VS Code

Open the cloned folder. Run Build Task runs main.mend. Run Task also offers **Anvil: check current file** and **Anvil: test**. Coding agents should read [AGENTS.md](AGENTS.md).

## Language boundary

Functions, recursion, `let` and `let mut`, assignment, `if`, `while`, `return`, and the types `i64`, `bool` and `str`. No semicolons. Integer overflow and division by zero stop the program. The [Mend specification](https://github.com/medevilunknown/Mend/blob/main/docs/SPEC.md) defines the rules. There are no arrays, structures, modules, heap allocation or resource checks yet.

A [Rust lexer and parser](crates/anvil-syntax) is tested for equality with the Python one. It is the start of the production frontend and is not needed to use Anvil.

[Decisions](docs/DECISIONS.md) · [Roadmap](docs/ROADMAP.md) · [Compiler benchmarks](docs/BENCHMARKS.md) · [Compiler architecture](docs/architecture.md) · [Mend experiments](https://github.com/medevilunknown/Mend/tree/main/experiments) · [Build notes](https://mend-build-notes.rohitkumargond129.chatgpt.site)

The bootstrap originated in [Mend at aeeb45f](https://github.com/medevilunknown/Mend/commit/aeeb45f306d1fa6c0cb8e764667b70b8c40b6977ea1104872d1adb4c42241224). Compiler development continues here.
