<img src="brand/readme.svg" alt="Anvil. The compiler for Mend." width="100%">

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="docs/STATUS.md">Status</a> ·
  <a href="docs/architecture.md">Architecture</a> ·
  <a href="docs/ROADMAP.md">Roadmap</a> ·
  <a href="https://github.com/medevilunknown/Mend">The Mend language</a>
</p>

<p align="center">
  <a href="https://github.com/medevilunknown/ANVIL/actions/workflows/test.yml"><img src="https://github.com/medevilunknown/ANVIL/actions/workflows/test.yml/badge.svg?branch=main" alt="Test status on main"></a>
</p>

Anvil compiles [Mend](https://github.com/medevilunknown/Mend), a small systems language. It checks a program, lowers it to a typed intermediate representation and writes C11, which your system's C compiler turns into a native executable. It is an experiment and has no release yet.

## Quick start

You need Python 3.9 or newer and a C11 compiler, on macOS or Linux. There is nothing to install.

```sh
git clone https://github.com/medevilunknown/ANVIL.git
cd ANVIL
python3 compiler/anvil.py run examples/greeting.mend
```

```text
Hello from Anvil!
Mend → C11 → native
```

## A program

```rust
fn is_prime(n: i64) -> bool {
    if n < 2 {
        return false
    }
    let mut divisor = 2
    while divisor * divisor <= n {
        if n % divisor == 0 {
            return false
        }
        divisor = divisor + 1
    }
    return true
}
```

Mend has functions, recursion, `let` and `let mut`, `if`, `while`, `return`, the types `i64`, `f64`, `u8`, `bool` and `str`, arrays, structures and enumerations. Integer overflow, division by zero, a number that does not fit in its new type, an index outside an array and recursion that is too deep stop the program with a message. The [specification](https://github.com/medevilunknown/Mend/blob/main/docs/SPEC.md) has the rules. A program can have [several files](https://github.com/medevilunknown/Mend/blob/main/docs/SPEC.md#modules).

## Arrays

```rust
fn largest(values: [4 of i64]) -> i64 {
    let mut best = values[0]
    let mut i = 1
    while i < values.len {
        if values[i] > best {
            best = values[i]
        }
        i = i + 1
    }
    return best
}

fn main() {
    let mut speeds = [12, 48, 31, 7]
    speeds[3] = 95
    print(largest(speeds))
}
```

This prints `95`. The length is part of the type, and `[50 of false]` makes 50 copies of one value. Every index is checked. One that is known to be wrong is an error before the program runs, and any other stops the program with its position:

```text
trap: index out of range at 5:12
```

`let b = a` gives `b` its own elements. Passing an array to a function copies nothing, and no program can tell, because a function cannot change what it is given. A parameter can also leave the length open: `fn largest(a: [i64])` accepts an array of `i64` of any length.

## Memory

```rust
fn squares(n: i64) -> [i64] {
    let mut a = new [n of 0]
    let mut i = 0
    while i < n {
        a[i] = i * i
        i = i + 1
    }
    return a
}

fn main() {
    let a = squares(1000)
    let b = move a
    print(b[999])
}
```

This prints `998001`. `new` makes an array whose length is only known while the program runs. It has one owner, and it is freed when the owner's block ends. There is no garbage collector and nothing to free by hand. `move a` gives the array to someone else. Using `a` after that is an error before the program runs:

```text
squares.mend:14:11: error[E0313]: a was given away
 14 |     print(a[999])
    |           ^
squares.mend:13:13: note: given away here
 13 |     let b = move a
    |             ^^^^^^
```

`new a` makes a copy instead. A structure can own such arrays too, and is then given away and freed as a whole:

```rust
struct Text { bytes: [u8], used: i64 }

fn add(mut text: Text, byte: u8) {
    if text.used == text.bytes.len {
        let mut more = new [2 * text.used + 4 of u8(0)]
        let mut i = 0
        while i < text.used {
            more[i] = text.bytes[i]
            i = i + 1
        }
        text.bytes = move more
    }
    text.bytes[text.used] = byte
    text.used = text.used + 1
}
```

This text grows. `text.bytes = move more` frees the old array. All of this is new and still a draft: an array cannot have elements that own something yet.

## Structures

```rust
struct Point { x: i64, y: i64 }
struct Player { name: str, at: Point }

fn main() {
    let start = Point(y: 2, x: 1)
    let mut players = [3 of Player(name: "nobody", at: start)]
    players[0].name = "Ada"
    players[0].at.x = 10
    print(players[0].at.x + players[1].at.x)
}
```

This prints `11`. A new structure gives every field once, by name, in any order. Leaving one out is an error, and so is a name that does not exist. Arrays and structures can be inside each other, and like arrays they are values: changing `players[0]` changes nothing else. The [robot example](examples/robot.mend) is a longer program.

## Enumerations

```rust
enum Light { red, green, yellow }

fn next(light: Light) -> Light {
    match light {
        red { return Light.green }
        green { return Light.yellow }
        yellow { return Light.red }
    }
}

fn main() {
    print(next(Light.red) == Light.green)
}
```

This prints `true`. A `match` has to handle every case, or say `else`. If a case is added to `Light` later, the compiler names each `match` that does not handle it yet. A `Light` is one byte, and no number can be used as one.

A case can have fields. Here a search gives back a place or nothing:

```rust
enum Found { at(place: i64), nothing }

fn find(numbers: [i64], wanted: i64) -> Found {
    let mut i = 0
    while i < numbers.len {
        if numbers[i] == wanted { return Found.at(place: i) }
        i = i + 1
    }
    return Found.nothing
}

fn main() {
    match find([10, 20, 30], 25) {
        at(place) { print(place) }
        nothing { print("not there") }
    }
}
```

This prints `not there`. The place is only reachable in the block for `at`, so nobody can use it by mistake when there is none. A field of a case cannot be an array without a fixed length yet.

A case can also own an array. `match` looks at it, and `match move` takes it:

```rust
enum Line { text(bytes: [u8]), end }

fn length(line: Line) -> i64 {
    match line {
        text(bytes) { return bytes.len }
        end { return 0 }
    }
}

fn bytes_of(move line: Line) -> [u8] {
    match move line {
        text(bytes) { return bytes }
        end { return new [0 of u8(0)] }
    }
}

fn main() {
    let line = Line.text(bytes: new "hello".bytes)
    print(length(line))
    print(bytes_of(move line).len)
}
```

This prints `5` twice, and the array is never copied. While a block looks at `bytes`, `line` cannot change or be given away. What a block of `match move` does not pass on is freed at its end.

## Promises the compiler checks

```rust
@deny(io)
fn update(n: i64) {
    step(n)
}
```

`@deny` says what a function must never do, itself or through anything it calls: `io` (print, read, write or stop the program), `arithmetic` (operators that can stop the program), `recursion`, `copy` (of an array or structure that exists already), `alloc` (make an array with `new`) or `free` (free one). The program is rejected if it could happen, and the error shows the way there:

```text
update.mend:1:7: error[E0400]: update denies io but can reach it
  1 | @deny(io)
    |       ^^
update.mend:3:5: note: update calls step
  3 |     step(n)
    |     ^^^^^^^
update.mend:8:9: note: step prints
  8 |         print(n)
    |         ^^^^^^^^
```

For a copy, the error says how large it is. Here a function that looks harmless copies the whole board:

```rust
@deny(copy)
fn first_row(board: [64 of [64 of i64]]) -> i64 {
    let rows = board
    return rows[0][0]
}
```

```text
board.mend:1:7: error[E0400]: first_row denies copy but can reach it
  1 | @deny(copy)
    |       ^^^^
board.mend:3:16: note: first_row copies 32768 bytes
  3 |     let rows = board
    |                ^^^^^
```

Making a value, passing it to a function and reading a part of it are not copies.

`@deny(alloc)` keeps memory out of code that has to be fast every time, such as the update of a frame. Here a helper makes an array that nobody sees from outside:

```rust
fn smooth(mut x: [i64]) {
    let old = new x
    let mut i = 1
    while i < x.len {
        x[i] = (old[i - 1] + old[i]) / 2
        i = i + 1
    }
}

@deny(alloc)
fn update(mut x: [i64]) {
    smooth(mut x)
}
```

```text
frame.mend:10:7: error[E0400]: update denies alloc but can reach it
 10 | @deny(alloc)
    |       ^^^^^
frame.mend:12:5: note: update calls smooth
 12 |     smooth(mut x)
    |     ^^^^^^^^^^^^^
frame.mend:2:15: note: smooth makes a new array
  2 |     let old = new x
    |               ^^^^^
```

The answer is to let the caller bring the memory: `fn smooth(mut x: [i64], mut old: [i64])`. `print` allocates nothing, so such a function can still print. `anvil effects` shows the same information for every function, without a contract.

## Calling C

```rust
extern "stdlib.h" fn labs(n: i64) -> i64

fn distance(a: i64, b: i64) -> i64 {
    return labs(a - b)
}

fn main() {
    print(distance(3, 10))
}
```

This prints `7`. The C compiler compares the declaration with the header, so most wrong ones do not build. Add your own code with `--with FILE.c` and a library with `--lib NAME`. Numbers, `bool` and arrays of numbers can be passed. C can change an array only if it is lent with `mut`. This is [experimental](docs/STATUS.md), and it needs gcc or clang.

Anvil cannot see what C does, so it promises nothing about it. With `@deny(io)` in front, `distance` is rejected:

```text
distance.mend:3:7: error[E0401]: distance denies io, but labs has no @assume(no io)
  3 | @deny(io)
    |       ^^
distance.mend:5:12: note: distance calls labs, a C function
  5 |     return labs(a - b)
    |            ^^^^^^^^^^^
```

If you know the answer, say so with `@assume(no io)` in front of the `extern`. The program is then accepted, and `anvil effects` shows what it relies on. Run it with `--test-claims` to check: the program stops if such a function writes to standard output or standard error, and a report says how many calls were tested. `@assume(no alloc)` is tested in the same way.

## Look inside

<img src="brand/pipeline.svg" alt="Source becomes a syntax tree, checked types, IR and C11. The interpreter runs the checked tree, the C becomes a native program, and both must print the same bytes. Every stage exists in Python and Rust." width="100%">

Run any of these as `python3 compiler/anvil.py COMMAND examples/primes.mend`.

| Command | Result |
| --- | --- |
| `check` | Report errors. Does not run anything or need a C compiler |
| `interpret` | Run with the reference interpreter |
| `effects` | Show whether each function can print, use checked arithmetic, recurse, copy, make or free arrays, or reach C, and through which calls |
| `emit-ast` | Print the syntax tree as JSON |
| `graph` | Print functions, calls, effects and contracts as JSON for tools that draw a program. Works even if a contract is broken |
| `emit-ir` | Print the typed IR with source positions and effects. Add `--json` for tools |
| `emit-c` | Print the C11 program. If you compile it yourself on Linux and it uses `sqrt`, add `-lm` |
| `run` | Compile and run. What comes after `--` goes to the program, as in `run hello.mend -- a b`. `interpret` does the same |
| `test` | Run every function marked with `@test`, each in a process of its own, and say which failed. One with parameters runs 1,000 times with chosen values, and the smallest case that fails is shown. A program with tests is not larger or slower |
| `build` | Write a native executable, here `build/primes` |

Choose a C compiler with `--cc clang` or the `CC` environment variable.

## Errors that point at the cause

```text
total.mend:3:3: error[E0302]: cannot assign to immutable binding total
  3 |   total = 2
    |   ^^^^^
total.mend:2:7: note: declare it with let mut to allow assignment
  2 |   let total = 1
    |       ^^^^^
```

A rejected program exits with status 1. A program stopped while it runs, for example by overflow or a wrong index, exits with status 101. With `import stop from system`, a program can choose its own status. If the system refuses to read or write, the program says why and exits with status 1. `--json` prints errors for editors and other tools.

## The Rust version

[crates/anvil](crates/anvil) is a second implementation of the compiler, with no dependencies. It checks, builds and runs programs:

```sh
cargo build --release --manifest-path crates/anvil/Cargo.toml
./crates/anvil/target/release/anvil run examples/primes.mend
```

It takes the same commands as the Python version, except `interpret` and `test`. Tests require it to give the same trees, types, IR and errors as the Python version, and the same C byte for byte. You do not need Rust to use Anvil: the Python version stays the reference, and Mend includes a copy of it.

Time from source to C, including process start, on an Apple M2:

| Lines | Python | Rust |
| ---: | ---: | ---: |
| 252 | 49.3 ms | 3.2 ms |
| 10,002 | 196.1 ms | 25.8 ms |

The system's C compiler then takes longer than either, about 500 ms for the larger file. [Method, raw runs and limits](docs/BENCHMARKS.md)

## Develop

```sh
python3 -m tests.parallel
cd crates/anvil && cargo test && cargo clippy -- -D warnings
```

The tests that compare the two versions are skipped if `cargo` is not installed. In VS Code, **Run Build Task** runs `main.mend`, and **Run Task** offers **Anvil: check current file** and **Anvil: test**.

Start with the [architecture](docs/architecture.md), then [next steps](docs/NEXT-STEPS.md). [Decisions](docs/DECISIONS.md) explains why things are the way they are. Coding agents should read [AGENTS.md](AGENTS.md).

## Contribute

Known problems and open work are in the [issues](https://github.com/medevilunknown/ANVIL/issues). To start small, look for [good first issue](https://github.com/medevilunknown/ANVIL/labels/good%20first%20issue) or [help wanted](https://github.com/medevilunknown/ANVIL/labels/help%20wanted). If Anvil gives you a wrong result or a confusing error, [report it](https://github.com/medevilunknown/ANVIL/issues/new?template=bug.md) with the smallest program that shows it. Questions about the language itself belong in [Mend](https://github.com/medevilunknown/Mend/issues).

## License

Copyright (c) 2026 Rohit Kumar Gond. Use the code under the [MIT License](LICENSE-MIT) or the [Apache License 2.0](LICENSE) with the [LLVM exception](EXCEPTION.txt), whichever you prefer. Both allow commercial use and changes.

**Programs you compile are yours.** Anvil puts a little of its own code into them. Under the Apache option, the exception lets you ship them without any notice. The logos are not covered by either license. Unless you say otherwise, contributions you send in are under both.

<sub>The compiler began in Mend at [aeeb45f](https://github.com/medevilunknown/Mend/commit/aeeb45f306d1fa6c0cb8e764667b70b8c40b6977ea1104872d1adb4c42241224) and is developed here. [Build notes](https://mend-build-notes.rohitkumargond129.chatgpt.site)</sub>
