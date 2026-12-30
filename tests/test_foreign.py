"""Programs that call C, through both drivers. The interpreter cannot run them."""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from compiler import anvil as bootstrap, checker, effects, emit_c, interpreter, ir, lowering, parsing, syntax
from compiler.source import Source
from tests.test_differential import CRATE, build_rust

ROOT = Path(__file__).resolve().parent.parent
RUST = str(CRATE / 'target/release/anvil')

PROGRAM = '''extern "stats.h" fn add(a: i64, b: i64) -> i64
extern "stats.h" fn is_even(n: i64) -> bool
extern "stats.h" fn flip(b: bool) -> bool
extern "stats.h" fn small() -> i64
extern "stats.h" fn note()
extern "stats.h" fn hidden(n: i64)
extern "stdlib.h" fn labs(n: i64) -> i64

fn main() {
    print("first")
    note()
    print(add(labs(-40), add(1, 1)))
    print(is_even(4) && !flip(true))
    print(small())
    hidden(-9223372036854775808)
    let mut i = 0
    while i < 3 { i = add(i, 1) }
    print(i)
    add(1, 2)
}
'''
HEADER = '''#include <stdbool.h>
#include <stdint.h>
int64_t add(int64_t a, int64_t b);
bool is_even(int64_t n);
bool flip(bool b);
int8_t small(void);
int64_t is_true(bool b);
void note(void);
int hidden(int64_t n);
int narrow(int n);
double real(double x);
unsigned long size(void);
int64_t *address(void);
int64_t at(const int64_t *place);
void nothing(void);
int unknown();
int64_t mixed(int64_t a, bool b, int64_t c, bool d);
long as_long(long n);
long long as_long_long(long long n);
int64_t widened(int64_t n, bool b);
#define widened(n) (n)
'''
CODE = '''#include "stats.h"
#include <stdio.h>
int64_t add(int64_t a, int64_t b) { return a + b; }
bool is_even(int64_t n) { return n % 2 == 0; }
bool flip(bool b) { return !b; }
int8_t small(void) { return -7; }
void note(void) { puts("from C"); }
int hidden(int64_t n) { printf("%d\\n", n == INT64_MIN); return 1; }
'''
OUTPUT = b'first\nfrom C\n42\ntrue\n-7\n1\n3\n'


def module(text):
    return lowering.lower(checker.check(parsing.parse(Source('t.mend', text.encode()))))


@unittest.skipUnless(shutil.which('cc'), 'no C compiler')
class Foreign(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.drivers = {'python': [sys.executable, str(ROOT / 'compiler/anvil.py')]}
        if shutil.which('cargo'):
            build_rust()
            cls.drivers['rust'] = [RUST]

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name).resolve()
        # The header is next to the C file. Neither is next to the program.
        (self.tmp / 'lib').mkdir()
        (self.tmp / 'lib/stats.h').write_text(HEADER)
        (self.tmp / 'lib/stats.c').write_text(CODE)

    def anvil(self, driver, *args, **env):
        return subprocess.run([*self.drivers[driver], *map(str, args)], stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              cwd=str(self.tmp), env={**os.environ, **env})

    def write(self, text, name='test.mend'):
        (self.tmp / name).write_text(text)
        return name

    def test_calls_give_the_right_values(self):
        name = self.write(PROGRAM)
        for driver in self.drivers:
            with self.subTest(driver):
                done = self.anvil(driver, 'run', name, '--with', 'lib/stats.c')
                self.assertEqual((done.returncode, done.stdout, done.stderr), (0, OUTPUT, b''))
                done = self.anvil(driver, 'build', name, '--with=lib/stats.c')
                self.assertEqual(done.returncode, 0, done.stderr)
                self.assertEqual(subprocess.check_output([str(self.tmp / 'build/test')]), OUTPUT)

    def test_a_header_next_to_the_program_and_a_library(self):
        # On Linux, cos is in a library of its own.
        (self.tmp / 'near').mkdir()
        self.write('#include <math.h>\n#include <stdint.h>\n'
                   'static inline int64_t cosine(int64_t n) { volatile double x = (double)n; return (int64_t)cos(x); }\n', 'near/round.h')
        name = self.write('extern "round.h" fn cosine(n: i64) -> i64\nfn main() { print(cosine(0)) }\n', 'near/a.mend')
        for driver in self.drivers:
            with self.subTest(driver):
                done = self.anvil(driver, 'run', name, '--lib', 'm')
                self.assertEqual((done.returncode, done.stdout, done.stderr), (0, b'1\n', b''))

    def test_wrong_declarations_are_refused(self):
        wrong = {'a narrower number': 'narrow(n: i64) -> i64', 'too few arguments': 'add(a: i64) -> i64',
                 'too many arguments': 'small(a: i64) -> i64', 'a number for an address': 'at(a: i64) -> i64',
                 'an address for a number': 'address() -> i64', 'no sign': 'size() -> i64',
                 'a floating-point number': 'real(a: i64)', 'a fraction as result': 'real() -> i64',
                 'no result': 'nothing() -> i64', 'not in the header': 'absent()',
                 # 42 would arrive as true.
                 'a number for a bool': 'is_true(a: i64) -> i64',
                 'the last of several': 'mixed(a: i64, b: bool, c: i64, d: i64) -> i64',
                 # 256 would come back as true.
                 'a number as bool': 'hidden(n: i64) -> bool',
                 # A header can leave the parameters open, and then the C compiler accepts any.
                 'parameters left open': 'unknown(a: i64) -> i64', 'no parameters, left open': 'unknown() -> i64'}
        jobs = [(d, what, text) for what, text in wrong.items() for d in self.drivers]
        for driver, what, text in jobs:
            with self.subTest(what, driver=driver):
                # It is refused even if it is never called.
                name = self.write(f'extern "stats.h" fn {text}\nfn main() {{ }}\n')
                done = self.anvil(driver, 'run', name, '--with', 'lib/stats.c')
                self.assertEqual((done.returncode, done.stdout), (1, b''))
                self.assertIn(b' did not accept the program. Compare its extern declarations', done.stderr)
                self.assertNotIn(b'Traceback', done.stderr)

    def test_the_message_names_the_line_in_mend(self):
        for text, message in (('is_true(a: i64) -> i64', b'i64_given_to_a_C_bool'),
                              ('is_true(a: u8) -> i64', b'u8_given_to_a_C_bool'),
                              ('unknown() -> i64', b'unknown is declared without its parameters'),
                              ('hidden(n: i64) -> bool', b'hidden does not give a C bool')):
            name = self.write(f'// One line above.\nextern "stats.h" fn {text}\nfn main() {{ }}\n')
            for driver in self.drivers:
                with self.subTest(text, driver=driver):
                    done = self.anvil(driver, 'run', name, '--with', 'lib/stats.c')
                    line = next(line for line in done.stderr.splitlines() if message in line)
                    self.assertTrue(line.startswith(b'Mend source:2:'), done.stderr)

    def test_safe_conversions_are_accepted(self):
        # A bool fits in any number, and i64 is as large as long and long long. A macro does not hide a function.
        (self.tmp / 'lib/more.c').write_text(
            '#include "stats.h"\n#undef widened\nint64_t is_true(bool b) { return b; }\nlong as_long(long n) { return n; }\n'
            'long long as_long_long(long long n) { return n; }\nint64_t widened(int64_t n, bool b) { return n + b; }\n')
        name = self.write('extern "stats.h" fn is_true(b: bool) -> i64\nextern "stats.h" fn is_even(n: i64) -> i64\n'
                          'extern "stats.h" fn as_long(n: i64) -> i64\nextern "stats.h" fn as_long_long(n: i64) -> i64\n'
                          'extern "stats.h" fn widened(n: bool, b: bool) -> i64\n'
                          'fn main() { print(is_true(true) + is_even(4)) print(as_long(-9223372036854775808))\n'
                          'print(as_long_long(9223372036854775807)) print(widened(true, true)) }\n')
        for driver in self.drivers:
            with self.subTest(driver):
                done = self.anvil(driver, 'run', name, '--with', 'lib/stats.c', '--with', 'lib/more.c')
                self.assertEqual((done.returncode, done.stdout, done.stderr),
                                 (0, b'2\n-9223372036854775808\n9223372036854775807\n2\n', b''))

    def test_options_are_checked(self):
        name = self.write('fn main() { }')
        for args, message in ((('run', name, '--with', 'lib/stats.h'), '--with takes a .c file, found lib/stats.h'),
                              (('run', name, '--lib', '-evil'), '--lib takes a name such as m, found -evil'),
                              (('run', name, '--lib', '../m'), '--lib takes a name such as m, found ../m'),
                              (('check', name, '--lib', 'm'), '--with and --lib are only for run, build and test')):
            args = [*args[:2], '='.join(args[2:])]
            for driver in self.drivers:
                with self.subTest(args, driver=driver):
                    done = self.anvil(driver, *args)
                    self.assertEqual((done.returncode, done.stdout, done.stderr.decode()), (1, b'', f'anvil: {message}\n'))

    def test_every_stage_is_the_same_in_both_versions(self):
        name = self.write(PROGRAM)
        source = Source(name, PROGRAM.encode())
        tree = parsing.parse(source)
        checked = lowering.lower(checker.check(tree))
        ir.validate(checked)
        wanted = {('emit-ast',): syntax.to_json(tree), ('emit-ir', '--json'): ir.to_json(checked),
                  ('effects', '--json'): effects.to_json(checked), ('graph',): effects.to_graph(tree, checked)}
        text = {('emit-ir',): ir.to_text(checked) + '\n', ('emit-c',): emit_c.emit(ir.used(checked)),
                ('effects',): effects.to_text(checked) + '\n'}
        for driver in self.drivers:
            for (action, *flags), expected in wanted.items():
                with self.subTest(action, driver=driver):
                    self.assertEqual(json.loads(self.anvil(driver, action, name, *flags).stdout), expected)
            for (action,), expected in text.items():
                with self.subTest(action, driver=driver):
                    self.assertEqual(self.anvil(driver, action, name).stdout.decode(), expected)

    def test_effects_say_that_c_is_unknown(self):
        found = effects.summarize(module('extern "a.h" fn f()\nfn a() { b() }\nfn b() { f() }\nfn c() { }\nfn main() { a() }'))
        self.assertEqual({name: list(value) for name, value in found.items()},
                         {'a': ['unknown'], 'b': ['unknown'], 'c': [], 'main': ['unknown']})
        self.assertEqual([step.function for step in effects.path(found['main']['unknown'])], ['main', 'a', 'b'])

    def test_a_contract_is_not_kept_if_c_is_reachable(self):
        text = 'extern "a.h" fn f()\n@deny(io)\nfn main() { f() }'
        program = checker.check(parsing.parse(Source('t', text.encode())))
        graph = effects.to_graph(*bootstrap.unchecked(program))
        self.assertFalse(graph['functions'][0]['denies'][0]['kept'])
        self.assertEqual([error['code'] for error in graph['errors']], ['E0401'])

    ARRAYS = '''#include <stdbool.h>
#include <stdint.h>
static inline int64_t sum(const int64_t *list, int64_t n) { int64_t s = 0; for (int64_t i = 0; i < n; i++) s += list[i]; return s; }
static inline void twice(const int64_t *from, int64_t *to, int64_t n) { for (int64_t i = 0; i < n; i++) to[i] = 2 * from[i]; }
static inline int64_t changes(int64_t *list) { return list[0]; }
static inline int64_t any(const void *memory) { return memory != 0; }
static inline int64_t narrow(const int32_t *list) { return list[0]; }
static inline int64_t natural(const uint64_t *list) { return list[0] != 0; }
static inline int64_t flag(bool b) { return b; }
static inline int64_t number(int64_t n) { return n; }
static inline void letters(unsigned char *list, int64_t n) { for (int64_t i = 0; i < n; i++) list[i] = (unsigned char)(250 + i); }
static inline int64_t added(const uint8_t *list, int64_t n) { int64_t s = 0; for (int64_t i = 0; i < n; i++) s += list[i]; return s; }
static inline int64_t nested(const int64_t (*rows)[2]) { return rows[1][1]; }
'''

    def test_arrays(self):
        (self.tmp / 'arrays.h').write_text(self.ARRAYS)
        name = self.write('''extern "arrays.h" fn sum(list: [4 of i64], n: i64) -> i64
extern "arrays.h" fn twice(from: [4 of i64], mut to: [4 of i64], n: i64)
extern "arrays.h" fn any(memory: [9 of i64]) -> i64
struct Game { score: i64, rows: [2 of [4 of i64]] }
fn through(mut list: [4 of i64]) { twice([1, 1, 1, 1], mut list, 2) }
@deny(copy, arithmetic)
fn pure(list: [4 of i64]) -> i64 { return list[0] }
fn main() {
    let list = [1, 2, 3, 4]
    print(sum(list, list.len))
    let mut game = Game(score: 7, rows: [list, [4 of 0]])
    twice(game.rows[0], mut game.rows[1], 4) through(mut game.rows[0])
    print(sum(game.rows[1], 4)) print(sum(game.rows[0], 4)) print(sum(list, 4)) print(game.score)
}
'''.replace('twice(game.rows[0], mut game.rows[1], 4) through', 'twice(list, mut game.rows[1], 4) through'))
        for driver in self.drivers:
            for flags in ((), ('--test-claims',)):
                with self.subTest(driver, flags=flags):
                    done = self.anvil(driver, 'run', name, *flags)
                    self.assertEqual((done.returncode, done.stdout, done.stderr), (0, b'10\n20\n11\n10\n7\n', b''))
        self.assertEqual(*(self.anvil(driver, 'emit-c', name).stdout for driver in ('python', list(self.drivers)[-1])))
        for action in (('emit-ir', name, '--json'), ('emit-ast', name), ('effects', name, '--json')):
            self.assertEqual(*(json.loads(self.anvil(d, *action).stdout) for d in ('python', list(self.drivers)[-1])))

    def test_arrays_of_any_length(self):
        (self.tmp / 'arrays.h').write_text(self.ARRAYS)
        name = self.write('''extern "arrays.h" fn sum(list: [i64], n: i64) -> i64
extern "arrays.h" fn twice(from: [i64], mut to: [i64], n: i64)
extern "arrays.h" fn any(memory: [i64]) -> i64
extern "arrays.h" fn letters(mut list: [u8], n: i64)
extern "arrays.h" fn added(list: [u8], n: i64) -> i64
struct Game { score: i64, rows: [2 of [3 of i64]] }
fn total(list: [i64]) -> i64 { return sum(list, list.len) }
fn double(from: [i64], mut to: [i64]) { if from.len <= to.len { twice(from, mut to, from.len) } }
fn main() {
    print(total([1, 2, 3])) print(total([100 of 2])) print(sum([4, 5], 2)) print(any([0]))
    let mut game = Game(score: 7, rows: [2 of [1, 1, 1]])
    double([5, 6], mut game.rows[1]) print(total(game.rows[1])) print(total(game.rows[0])) print(game.score)
    let mut bytes = [3 of u8(0)]
    letters(mut bytes, bytes.len) print(bytes[2])
    let text = "h\u00e9"
    print(added(text.bytes, text.bytes.len)) print(added("".bytes, 0))
}
''')
        for driver in self.drivers:
            for flags in ((), ('--test-claims',)):
                with self.subTest(driver, flags=flags):
                    done = self.anvil(driver, 'run', name, *flags)
                    self.assertEqual((done.returncode, done.stdout, done.stderr), (0, b'6\n200\n9\n1\n23\n3\n7\n252\n468\n0\n', b''))
        self.assertEqual(*(self.anvil(driver, 'emit-c', name).stdout for driver in ('python', list(self.drivers)[-1])))
        for action in (('emit-ir', name, '--json'), ('emit-ast', name), ('effects', name, '--json')):
            self.assertEqual(*(json.loads(self.anvil(d, *action).stdout) for d in ('python', list(self.drivers)[-1])))

    BYTES = '''#include <stdbool.h>
#include <stdint.h>
static inline uint8_t next(uint8_t b) { return (uint8_t)(b + 1); }
static inline int64_t wide(int64_t n) { return n; }
static inline int as_int(int n) { return n; }
static inline unsigned as_unsigned(unsigned n) { return n; }
static inline bool flag(bool b) { return b; }
static inline signed char with_sign(signed char c) { return c; }
static inline int64_t sum(const uint8_t *list, int64_t n) { int64_t s = 0; for (int64_t i = 0; i < n; i++) s += list[i]; return s; }
static inline void fill(unsigned char *list, int64_t n) { for (int64_t i = 0; i < n; i++) list[i] = (unsigned char)(250 + i); }
static inline int64_t any(const void *memory) { return memory != 0; }
static inline int64_t signs(const signed char *list) { return list[0]; }
static inline int64_t numbers(const int64_t *list) { return list[0]; }
'''

    def test_bytes(self):
        (self.tmp / 'bytes.h').write_text(self.BYTES)
        name = self.write('''extern "bytes.h" fn next(b: u8) -> u8
extern "bytes.h" fn wide(b: u8) -> i64
extern "bytes.h" fn as_int(b: u8) -> i64
extern "bytes.h" fn as_unsigned(b: u8) -> i64
extern "bytes.h" fn flag(b: bool) -> u8
extern "bytes.h" fn sum(list: [6 of u8], n: i64) -> i64
extern "bytes.h" fn fill(mut list: [6 of u8], n: i64)
extern "bytes.h" fn any(list: [6 of u8]) -> i64
fn main() {
    print(next(u8(254))) print(next(u8(255)))
    print(wide(u8(200)) + as_int(u8(200)) + as_unsigned(u8(200))) print(flag(true))
    let mut list = [6 of u8(255)]
    print(sum(list, list.len)) fill(mut list, 6) print(sum(list, 6)) print(list[5]) print(any(list))
}
''')
        for driver in self.drivers:
            for flags in ((), ('--test-claims',)):
                with self.subTest(driver, flags=flags):
                    done = self.anvil(driver, 'run', name, *flags)
                    self.assertEqual((done.returncode, done.stdout, done.stderr), (0, b'255\n0\n600\n1\n1530\n1515\n255\n1\n', b''))
        self.assertEqual(*(self.anvil(driver, 'emit-c', name).stdout for driver in ('python', list(self.drivers)[-1])))
        for action in (('emit-ir', name, '--json'), ('emit-ast', name), ('effects', name, '--json')):
            self.assertEqual(*(json.loads(self.anvil(d, *action).stdout) for d in ('python', list(self.drivers)[-1])))

    FRACTIONS = '''#include <math.h>
#include <stdbool.h>
#include <stdint.h>
static inline double half(double x) { return x / 2; }
static inline double mix(int64_t n, double x, bool b, uint8_t c) { return b ? (double)n + x : (double)c; }
static inline double sum(const double *list, int64_t n) { double s = 0; for (int64_t i = 0; i < n; i++) s += list[i]; return s; }
static inline void twice(double *list, int64_t n) { for (int64_t i = 0; i < n; i++) list[i] *= 2; }
static inline float single(float x) { return x; }
static inline int64_t whole(int64_t n) { return n; }
static inline bool flag(bool b) { return b; }
static inline bool second(double x, bool b) { return x > 0 && b; }
static inline int64_t singles(const float *list) { return list[0] > 0; }
static inline int64_t numbers(const int64_t *list) { return list[0]; }
'''

    def test_fractions(self):
        (self.tmp / 'fractions.h').write_text(self.FRACTIONS)
        name = self.write('''extern "math.h" fn log2(x: f64) -> f64
extern "fractions.h" fn half(x: f64) -> f64
extern "fractions.h" fn mix(n: i64, x: f64, b: bool, c: u8) -> f64
extern "fractions.h" fn sum(list: [f64], n: i64) -> f64
extern "fractions.h" fn twice(mut list: [3 of f64], n: i64)
extern "fractions.h" fn second(x: f64, b: bool) -> bool
fn main() {
    print(log2(8.0)) print(half(-0.0)) print(log2(-1.0) == log2(-1.0))
    print(mix(3, 0.25, true, u8(7))) print(mix(3, 0.25, false, u8(7)))
    let mut list = [0.1, 0.2, 0.3]
    print(sum(list, list.len)) twice(mut list, 3) print(list[2]) print(second(1.5, true))
}
''')
        for driver in self.drivers:
            for flags in ((), ('--test-claims',)):
                with self.subTest(driver, flags=flags):
                    done = self.anvil(driver, 'run', name, '--lib', 'm', *flags)
                    self.assertEqual((done.returncode, done.stdout, done.stderr), (
                        0, b'3.0\n-0.0\nfalse\n3.25\n7.0\n0.6000000000000001\n0.6\ntrue\n', b''))
        self.assertEqual(*(self.anvil(driver, 'emit-c', name).stdout for driver in ('python', list(self.drivers)[-1])))
        for action in (('emit-ir', name, '--json'), ('emit-ast', name), ('effects', name, '--json')):
            self.assertEqual(*(json.loads(self.anvil(d, *action).stdout) for d in ('python', list(self.drivers)[-1])))

    def test_the_square_root_needs_no_option(self):
        name = self.write('fn main() { let mut x = 16.0 while x > 1.5 { x = sqrt(x) print(x) } }')
        for driver in self.drivers:
            for options in ((), ('--lib', 'm')):
                with self.subTest(driver, options=options):
                    done = self.anvil(driver, 'run', name, *options)
                    self.assertEqual((done.returncode, done.stdout, done.stderr), (0, b'4.0\n2.0\n1.4142135623730951\n', b''))

    def test_wrong_fractions_are_refused(self):
        (self.tmp / 'fractions.h').write_text(self.FRACTIONS)
        for what, text in {'half the digits': 'single(x: f64) -> f64', 'a fraction for a number': 'whole(x: f64) -> i64',
                           'a fraction as a number': 'half(x: f64) -> i64', 'a number for a fraction': 'half(n: i64) -> f64',
                           'a number as a fraction': 'whole(n: i64) -> f64',
                           'a fraction for a bool': 'flag(x: f64) -> bool', 'a second fraction for a bool': 'second(x: f64, b: f64) -> bool',
                           'a fraction as a bool': 'half(x: f64) -> bool',
                           'an array of half the digits': 'singles(a: [2 of f64]) -> i64', 'fractions for numbers': 'numbers(a: [2 of f64]) -> i64',
                           'numbers for fractions': 'sum(a: [i64], n: i64) -> f64', 'fractions for a bool': 'flag(a: [2 of f64]) -> bool',
                           'C may change what is not lent': 'twice(a: [2 of f64], n: i64)'}.items():
            name = self.write(f'extern "fractions.h" fn {text}\nfn main() {{ }}')
            for driver in self.drivers:
                with self.subTest(what, driver=driver):
                    done = self.anvil(driver, 'run', name)
                    self.assertEqual((done.returncode, done.stdout), (1, b''))
                    self.assertIn(b' did not accept the program. Compare its extern declarations', done.stderr)

    def test_wrong_bytes_are_refused(self):
        (self.tmp / 'bytes.h').write_text(self.BYTES)
        for what, text in {'a larger number for a byte': 'next(n: i64) -> u8', 'a larger number as a byte': 'wide(n: i64) -> u8',
                           'an int as a byte': 'as_int(b: u8) -> u8', 'a byte for a bool': 'flag(b: u8) -> bool',
                           'a byte for a signed char': 'with_sign(b: u8) -> i64', 'signed elements': 'signs(a: [2 of u8]) -> i64',
                           'a signed char as a byte': 'with_sign(b: bool) -> u8',
                           'bytes for numbers': 'numbers(a: [16 of u8]) -> i64', 'numbers for bytes': 'sum(a: [2 of i64], n: i64) -> i64',
                           'an array for a bool': 'flag(a: [2 of u8]) -> bool',
                           'C may change what is not lent': 'fill(a: [2 of u8], n: i64)', 'an array for a byte': 'next(a: [2 of u8]) -> u8'}.items():
            name = self.write(f'extern "bytes.h" fn {text}\nfn main() {{ }}')
            for driver in self.drivers:
                with self.subTest(what, driver=driver):
                    done = self.anvil(driver, 'run', name)
                    self.assertEqual((done.returncode, done.stdout), (1, b''))
                    self.assertIn(b' did not accept the program. Compare its extern declarations', done.stderr)

    def test_wrong_arrays_are_refused(self):
        (self.tmp / 'arrays.h').write_text(self.ARRAYS)
        for what, text in {'C may change what is not lent': 'changes(a: [2 of i64]) -> i64', 'smaller elements': 'narrow(a: [2 of i64]) -> i64',
                           'elements without a sign': 'natural(a: [2 of i64]) -> i64', 'an array for a bool': 'flag(a: [2 of i64]) -> i64',
                           'a lent array for a bool': 'flag(mut a: [2 of i64]) -> i64', 'an array for a number': 'number(a: [2 of i64]) -> i64',
                           'C may change what is not lent, any length': 'changes(a: [i64]) -> i64',
                           'smaller elements, any length': 'narrow(a: [i64]) -> i64',
                           'elements without a sign, any length': 'natural(a: [i64]) -> i64',
                           'any length for a bool': 'flag(mut a: [i64]) -> i64', 'any length for a number': 'number(a: [i64]) -> i64',
                           'bytes of any length for numbers': 'sum(a: [u8], n: i64) -> i64',
                           'a number for an array': 'sum(a: i64, n: i64) -> i64', 'rows': 'nested(a: [4 of i64]) -> i64'}.items():
            name = self.write(f'extern "arrays.h" fn {text}\nfn main() {{ }}')
            for driver in self.drivers:
                with self.subTest(what, driver=driver):
                    done = self.anvil(driver, 'run', name)
                    self.assertEqual(done.returncode, 1)
                    self.assertIn(b'Mend source:1:', done.stderr)
                    self.assertIn(b' did not accept the program. Compare its extern declarations', done.stderr)

    def test_a_lent_array_has_one_name(self):
        name = self.write('extern "a.h" fn twice(from: [4 of i64], mut to: [4 of i64], n: i64)\n'
                          'fn main() { let mut a = [4 of 1] twice(a, mut a, 4) }')
        for driver in self.drivers:
            self.assertIn(b'error[E0308]', self.anvil(driver, 'check', name).stderr)

    CLAIMS = '''@assume(no io, no copy)
extern "a.h" fn calm(n: i64) -> i64
extern "a.h" fn wild()
@assume(no recursion, no copy, no io, no arithmetic, no free, no alloc)
extern "a.h" fn known()

@deny(io)
fn trusted() { calm(1) }
@deny(io, copy)
fn mixed() { trusted() known() wild() }
@deny(copy, recursion)
fn violated(n: i64) { let a = [n] let b = a violated(calm(n)) }
@deny(io)
fn verified() { }
@deny(arithmetic)
fn open() { calm(2) }
fn sure() { known() }
fn main() { mixed() }
'''

    def test_each_contract_says_what_it_rests_on(self):
        graph = effects.to_graph(*bootstrap.unchecked(checker.check(parsing.parse(Source('t', self.CLAIMS.encode())))))
        results = {f['name']: [(d['effect'], d['result']) for d in f['denies']] for f in graph['functions'] if f['denies']}
        self.assertEqual(results, {
            'trusted': [('io', 'trusted')], 'mixed': [('io', 'unknown'), ('copy', 'unknown')],
            'violated': [('copy', 'violated'), ('recursion', 'violated')],
            'verified': [('io', 'verified')], 'open': [('arithmetic', 'unknown')]})
        for function in graph['functions']:
            for contract in function['denies']:
                self.assertEqual(contract['kept'], contract['result'] in ('verified', 'trusted'))
        self.assertEqual([(e['code'], e['message']) for e in graph['errors'] if e['code'] == 'E0401'], [
            ('E0401', 'mixed denies io, but wild has no @assume(no io)'),
            ('E0401', 'mixed denies copy, but wild has no @assume(no copy)'),
            ('E0401', 'open denies arithmetic, but calm has no @assume(no arithmetic)')])
        # Every C function that can be reached is listed, in the order of the source.
        self.assertEqual({f['name']: [c['name'] for c in f['foreign']] for f in graph['functions']}, {
            'trusted': ['calm'], 'mixed': ['calm', 'wild', 'known'], 'violated': ['calm'], 'verified': [],
            'open': ['calm'], 'sure': ['known'], 'main': ['calm', 'wild', 'known']})
        self.assertEqual(graph['functions'][0]['foreign'], [{'name': 'calm', 'assumes': ['io', 'copy']}])

    def test_claims_are_shown(self):
        text = effects.to_text(module(self.CLAIMS)).split('\n')
        at = text.index('mixed')
        self.assertEqual(text[at:text.index('violated')], [
            'mixed', '  unknown     wild at 10:32', '  trusted     calm: no io, no copy',
            '  trusted     known: no recursion, no copy, no io, no arithmetic, no free, no alloc'])
        self.assertEqual(text[text.index('sure') + 1], '  trusted     known: no recursion, no copy, no io, no arithmetic, no free, no alloc')
        self.assertEqual(text[text.index('verified') + 1], '  none')

    def test_claims_are_the_same_in_both_versions(self):
        name = self.write(self.CLAIMS)
        # Without the contracts, so that every command accepts it.
        free = self.write('\n'.join(line for line in self.CLAIMS.split('\n') if '@deny' not in line), 'free.mend')
        for action in (('graph', name), ('check', name, '--json'), ('check', name), ('emit-ast', name), ('emit-ir', free),
                       ('emit-ir', free, '--json'), ('emit-c', free), ('effects', free), ('effects', free, '--json')):
            with self.subTest(action):
                results = [self.anvil(driver, *action) for driver in self.drivers]
                is_json = action[0] in ('graph', 'emit-ast') or '--json' in action
                read = [(r.returncode, *(json.loads(out) if is_json and out else out for out in (r.stdout, r.stderr)))
                        for r in results]
                self.assertEqual(read, read[:1] * len(read))
                self.assertNotIn(b'Traceback', results[0].stderr)

    def test_a_trusted_program_runs(self):
        name = self.write('@assume(no io)\nextern "stdlib.h" fn labs(n: i64) -> i64\n@deny(io)\n'
                          'fn size(n: i64) -> i64 { return labs(n) }\nfn main() { print(size(-3)) }')
        for driver in self.drivers:
            with self.subTest(driver):
                done = self.anvil(driver, 'run', name)
                self.assertEqual((done.returncode, done.stdout, done.stderr), (0, b'3\n', b''))

    WATCHED = '''#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
static inline int64_t quiet(int64_t n) { return n + 1; }
static inline int64_t buffered(int64_t n) { printf("%d", (int)n); return n; }
static inline int64_t direct(int64_t n) { return n + (write(1, "x", 1) != 1); }
static inline int64_t errors(int64_t n) { fputs("x", stderr); return n; }
static inline int64_t leaves(int64_t n) { puts("x"); exit((int)n); }
static inline int64_t third(int64_t n) { if (n == 3) puts("x"); return n; }
static inline int64_t ends(int64_t n) { exit((int)n); }
static inline void nothing(void) { }
void *volatile kept;
static inline int64_t makes(int64_t n) { kept = malloc(100); free(kept); return n; }
static inline int64_t clears(int64_t n) { kept = calloc(n, 8); free(kept); return n; }
static inline int64_t grows(int64_t n) { kept = realloc(0, 100); free(kept); return n; }
static inline int64_t aligned(int64_t n) { void *p = 0; if (posix_memalign(&p, 64, 640)) abort(); kept = p; free(kept); return n; }
static inline int64_t dupes(int64_t n) { kept = strdup("text"); free(kept); return n; }
static inline int64_t rarely(int64_t n) { return n == 3 ? makes(n) : n; }
static inline int64_t both(int64_t n) { puts("x"); return makes(n); }
static inline int64_t makes_and_exits(int64_t n) { makes(n); exit(0); }
'''

    def claims(self, text, *flags):
        (self.tmp / 'w.h').write_text(self.WATCHED)
        name = self.write(text)
        for driver in self.drivers:
            done = self.anvil(driver, 'run', name, '--test-claims', *flags)
            yield driver, (done.returncode, done.stdout, done.stderr.decode())

    def test_a_false_claim_stops_the_program(self):
        for function, count in (('buffered', 1), ('direct', 1), ('errors', 1), ('leaves', 1), ('third', 3)):
            text = (f'@assume(no io)\nextern "w.h" fn {function}(n: i64) -> i64\nfn main() {{\n    let mut i = 1\n'
                    f'    while i < 5 {{\n        print(i)\n        i = {function}(i) + 1\n    }}\n}}')
            for driver, done in self.claims(text):
                with self.subTest(function, driver=driver):
                    # What the program itself printed before the call is still there. What the C function wrote is not.
                    self.assertEqual(done, (101, b''.join(b'%d\n' % n for n in range(1, count + 1)),
                                            f'trap: {function} wrote output, but the program assumes no io at 7:13\n'))
            # Without the option, the claim is believed.
            self.assertNotEqual(self.anvil('python', 'run', 'test.mend').returncode, 101)

    def test_a_function_that_allocates_stops_the_program(self):
        for function, count in (('makes', 1), ('clears', 1), ('grows', 1), ('aligned', 1), ('dupes', 1), ('rarely', 3),
                                ('makes_and_exits', 1)):
            text = (f'@assume(no alloc)\nextern "w.h" fn {function}(n: i64) -> i64\nfn main() {{\n    let mut i = 1\n'
                    f'    while i < 5 {{\n        let own = new [i of 1]\n        print(own.len)\n        i = {function}(i) + 1\n    }}\n}}')
            for driver, done in self.claims(text):
                with self.subTest(function, driver=driver):
                    self.assertEqual(done, (101, b''.join(b'%d\n' % n for n in range(1, count + 1)),
                                            f'trap: {function} allocated memory, but the program assumes no alloc at 8:13\n'))
        # Only what is claimed is tested, and output is not held back without a claim about it.
        start = 'extern "w.h" fn both(n: i64) -> i64\nfn main() { both(1) }'
        for claim, message in (('no io', 'wrote output, but the program assumes no io'),
                               ('no alloc', 'allocated memory, but the program assumes no alloc'),
                               ('no alloc, no io', 'wrote output, but the program assumes no io')):
            for driver, done in self.claims(f'@assume({claim})\n{start}'):
                with self.subTest(claim, driver=driver):
                    self.assertEqual(done, (101, b'' if 'io' in claim else b'x\n', f'trap: both {message} at 3:13\n'))

    def test_the_report_counts_calls_that_did_not_allocate(self):
        text = '''@assume(no alloc)
extern "w.h" fn quiet(n: i64) -> i64
@assume(no free, no alloc, no io)
extern "w.h" fn third(n: i64) -> i64
@assume(no alloc)
extern "w.h" fn direct(n: i64) -> i64
extern "w.h" fn makes(n: i64) -> i64
fn main() {
    let mut i = 0
    while i < 1000 {
        let own = new [i of 0]
        i = quiet(makes(i))
    }
    direct(1)
}
'''
        for driver, done in self.claims(text):
            with self.subTest(driver):
                self.assertEqual(done, (0, b'x', '''claims: quiet: no alloc held in 1000 calls
claims: third: no free cannot be tested
claims: third: no alloc was not tested, because no call was made
claims: third: no io was not tested, because no call was made
claims: direct: no alloc held in 1 call
'''))

    def test_the_report_says_what_was_tested(self):
        text = '''@assume(no io, no copy)
extern "w.h" fn quiet(n: i64) -> i64
@assume(no io)
extern "w.h" fn nothing()
@assume(no io)
extern "w.h" fn third(n: i64) -> i64
extern "w.h" fn buffered(n: i64) -> i64
fn main() {
    let mut i = 0
    while i < 1000 { i = quiet(i) }
    nothing()
    print(buffered(i))
}
'''
        for driver, done in self.claims(text):
            with self.subTest(driver):
                self.assertEqual(done, (0, b'10001000\n', '''claims: quiet: no io held in 1000 calls
claims: quiet: no copy cannot be tested
claims: nothing: no io held in 1 call
claims: third: no io was not tested, because no call was made
'''))

    def test_the_report_comes_after_any_end(self):
        report = 'claims: ends: no io held in 1 call\n'
        start = '@assume(no io)\nextern "w.h" fn ends(n: i64) -> i64\nextern "w.h" fn quiet(n: i64) -> i64\n'
        for driver, done in self.claims(start + 'fn main() { print(1) ends(7) }'):
            with self.subTest('exit in C', driver=driver):
                self.assertEqual(done, (7, b'1\n', report))
        for driver, done in self.claims(start + 'fn main() { print(1 / quiet(-1)) }'):
            with self.subTest('trap', driver=driver):
                self.assertEqual(done, (101, b'', 'trap: division by zero at 4:19\n'
                                                  'claims: ends: no io was not tested, because no call was made\n'))

    def test_watched_programs_are_built_the_same_way(self):
        (self.tmp / 'w.h').write_text(self.WATCHED)
        claim = self.write('@assume(no io)\nextern "w.h" fn direct(n: i64) -> i64\nfn main() { direct(1) }')
        plain = self.write('extern "w.h" fn direct(n: i64) -> i64\nfn main() { direct(1) }', 'plain.mend')
        # Without a claim there is nothing to watch.
        self.assertEqual(self.anvil('python', 'emit-c', plain, '--test-claims').stdout,
                         self.anvil('python', 'emit-c', plain).stdout)
        codes = [self.anvil(driver, 'emit-c', claim, '--test-claims').stdout for driver in self.drivers]
        self.assertEqual(len(set(codes)), 1)
        self.assertIn(b'anvil_watch', codes[0])
        self.assertNotIn(b'anvil_watch', self.anvil('python', 'emit-c', claim).stdout)
        # Nothing replaces the allocator of the system unless a claim needs it.
        self.assertNotIn(b'malloc', codes[0])
        for claims in ('no alloc', 'no alloc, no io', 'no io, no alloc, no free'):
            both = self.write(f'@assume({claims})\nextern "w.h" fn direct(n: i64) -> i64\nextern "w.h" fn ends(n: i64) -> i64\n'
                              'fn main() { direct(1) ends(0) }', 'both.mend')
            codes = [self.anvil(driver, 'emit-c', both, '--test-claims').stdout for driver in self.drivers]
            self.assertEqual(len(set(codes)), 1)
            self.assertIn(b'malloc', codes[0])
        for driver in self.drivers:
            with self.subTest(driver):
                self.assertEqual(self.anvil(driver, 'build', claim, '--test-claims').returncode, 0)
                self.assertEqual(subprocess.run([str(self.tmp / 'build/test')], stderr=subprocess.PIPE).returncode, 101)
                done = self.anvil(driver, 'check', claim, '--test-claims')
                self.assertEqual((done.returncode, done.stderr), (1, b'anvil: --test-claims is only for run, build and emit-c\n'))

    def test_assume_and_no_are_not_reserved(self):
        name = self.write('fn no(assume: i64) -> i64 { return assume }\nfn main() { print(no(3)) }')
        for driver in self.drivers:
            self.assertEqual(self.anvil(driver, 'run', name).stdout, b'3\n')

    def test_interpreter_names_the_function(self):
        name = self.write('extern "stdlib.h" fn labs(n: i64) -> i64\nfn main() { print("a") print(labs(-1)) }')
        done = self.anvil('python', 'interpret', name)
        self.assertEqual((done.returncode, done.stdout, done.stderr.decode()),
                         (1, b'a\n', 'anvil: labs is a C function, which the interpreter cannot call\n'))
        # What it never reaches does not matter.
        name = self.write('extern "stdlib.h" fn labs(n: i64) -> i64\nfn main() { if false { labs(1) } print(1) }')
        self.assertEqual(self.anvil('python', 'interpret', name).stdout, b'1\n')

    def test_extern_is_not_reserved(self):
        name = self.write('fn extern(n: i64) -> i64 { let extern = n return extern }\nfn main() { print(extern(3)) }')
        for driver in self.drivers:
            self.assertEqual(self.anvil(driver, 'run', name).stdout, b'3\n')


class Runs(unittest.TestCase):
    def test_limit_is_reported_as_one(self):
        self.assertTrue(issubclass(interpreter.Foreign, interpreter.LimitReached))


if __name__ == '__main__':
    unittest.main()
