# Compiler benchmarks

These measure the compiler. For programs written in Mend, see [Mend's benchmarks](https://github.com/medevilunknown/Mend/tree/main/bench).

```sh
python3 benchmarks/compiler_bench.py --out benchmarks/results/NAME.json
```

The script generates source with 10, 100 and 400 copies of two functions, runs each stage in one process after a warm-up, and records every run, the revision, host and tool versions. It never overwrites a result.

## 2026-12-27, Apple M2, Python 3.12.8, Apple clang 21

Medians in milliseconds. Seven runs per stage, three for `cc`, five for processes. [Raw data](../benchmarks/results/2026-12-27-m2.json).

| Lines | Parse, with lexing | Check | Lower | Validate | Emit C | `cc -O0 -c` | `cc -O2 -c` |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 252 | 1.7 | 0.2 | 0.4 | 0.4 | 0.4 | 34 | 40 |
| 2,502 | 19.8 | 2.3 | 4.4 | 4.4 | 4.3 | 105 | 143 |
| 10,002 | 82.9 | 9.2 | 16.5 | 16.5 | 17.1 | 321 | 556 |

A whole process that parses the file and prints its tree as JSON:

| Lines | Python | Rust |
| ---: | ---: | ---: |
| 252 | 47.2 | 4.1 |
| 2,502 | 81.9 | 11.1 |
| 10,002 | 176.4 | 39.7 |

### Checking a file

Recorded later the same day, after the checker was ported to Rust. Whole processes, median of five runs in milliseconds. [Raw data](../benchmarks/results/2026-12-27-m2-checker.json).

| Lines | Python `check` | Rust `--check` |
| ---: | ---: | ---: |
| 252 | 48.8 | 2.7 |
| 2,502 | 67.7 | 4.4 |
| 10,002 | 136.5 | 9.9 |

Both parse and check the file. The Rust process also prints every type and use as JSON, which the Python one does not.

### Writing C

Recorded after the C backend was ported to Rust. Whole processes from source to C, median of five runs in milliseconds. [Raw data](../benchmarks/results/2026-12-27-m2-c.json). The last column compiles that C with `cc -O2 -c`, median of three.

| Lines | Python `emit-c` | Rust `--c` | `cc -O2 -c` |
| ---: | ---: | ---: | ---: |
| 252 | 49.3 | 3.2 | 44 |
| 2,502 | 82.2 | 7.9 | 135 |
| 10,002 | 196.1 | 25.8 | 503 |

The C is identical, so the C compiler takes the same time for both. On the largest file a full build would go from about 700 ms to about 530 ms. Rust prints the C inside a line of JSON and Python prints it directly.

### Reading the numbers

What this supports: on this input, the C compiler takes longer than all of Anvil's stages together, and lexing is over half of the bootstrap's parse time. The Rust process is faster in part because it avoids starting Python.

Limits: one laptop that was not isolated, repetitive generated source, no linking time, and no memory measurement. The previous bootstrap accepted too little of the language for a comparison.
