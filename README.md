<img src="brand/anvil-icon.svg" alt="Anvil silhouette" width="104">

# Anvil

The experimental compiler for [Mend](https://github.com/medevilunknown/Mend). Anvil parses a small subset of Mend, resolves string bindings and emits C11. The system C compiler generates the executable.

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
| `python3 compiler/anvil.py check examples/main.mend` | Validate without executing or requiring a C compiler |
| `python3 compiler/anvil.py emit-c examples/main.mend` | Inspect the C11 program |
| `python3 compiler/anvil.py build examples/main.mend` | Write `build/main` |
| `./build/main` | Run the native binary |
| `python3 -m unittest discover -s tests -v` | Run the test suite |

Choose a C compiler executable with `--cc clang` or `--cc gcc`. The default is the CC environment variable or `cc`. The option accepts one executable path without flags. Direct LLVM generation and additional language frontends are future work.

## Develop in VS Code

Open the cloned folder. Run Build Task runs main.mend. Run Task also offers **Anvil: check current file** and **Anvil: test**. Coding agents should read [AGENTS.md](AGENTS.md).

## Language boundary

One `fn main() { ... }` accepts zero or more `let name = "text"` and `print(name)` or `print("text")` statements. No semicolons. Strings use JSON escapes. Each print adds a newline. Line comments begin with // outside strings. Names are ASCII identifiers, unique within main and declared before use. The words fn, print and let are reserved.

[Compiler architecture](docs/architecture.md) · [Mend experiments](https://github.com/medevilunknown/Mend/tree/main/experiments) · [Build notes](https://mend-build-notes.rohitkumargond129.chatgpt.site)

The bootstrap originated in [Mend at aeeb45f](https://github.com/medevilunknown/Mend/commit/aeeb45f306d1fa6c0cb8e764667b70b8c40b6977ea1104872d1adb4c42241224). Compiler development continues here.
