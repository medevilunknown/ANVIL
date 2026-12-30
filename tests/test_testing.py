"""anvil test, which runs every function marked with @test, and the C for it from both compilers."""
import contextlib
import io
import os
import shutil
import subprocess
import time
import unittest
from decimal import Decimal

from compiler import checker, emit_c, ir, lowering, parsing, testing
from compiler.source import Source
from tests.test_arguments import CC, SHOW, Case
from tests.test_conformance import STRICT

ROWS = '''import expect, stop from system
import half from "lib/half.mend"
import two from numbers

fn largest(values: [i64]) -> i64 {
    let mut best = 0
    let mut i = 0
    while i < values.len {
        if values[i] > best { best = values[i] }
        i = i + 1
    }
    return best
}

@test
fn finds_the_largest() {
    expect(largest([1, 5, 3]) == 5)
}

@test fn negative() {
    print("before")
    expect(largest([-1]) == -1)
}

@test fn both() { finds_the_largest() expect(half(two()) == 1) }

fn main() { print("main never runs") }
'''
HALF = '''import expect from system
pub fn half(n: i64) -> i64 { return n / 2 }

@test fn halves() { expect(half(9) == 4) }
@test fn wrong() { expect(half(1) > 0) }
'''


class Testing(Case):
    def setUp(self):
        super().setUp()
        self.write('t.mend', ROWS)
        self.write('lib/half.mend', HALF)
        self.write('own/numbers.mend', 'import expect from system\npub fn two() -> i64 { return 2 }\n@test fn library() { expect(false) }\n')

    def write(self, name, text):
        path = self.folder / name
        path.parent.mkdir(exist_ok=True)
        path.write_text(text)

    def anvil(self, *words, compiler=None, **options):
        done = subprocess.run([*(compiler or self.python), *words, '--library', 'own'], cwd=self.folder,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, **options)
        return done.returncode, done.stdout.decode(), done.stderr.decode()

    def outcome(self, text, *words):
        self.write('one.mend', text)
        return self.anvil('test', 'one.mend', *words)

    def test_the_report(self):
        self.assertEqual(self.anvil('test', 't.mend'), (1, '''\
t.mend         finds_the_largest  passed
t.mend         negative           failed
    before
    trap: expected 0 == -1 at 22:5
t.mend         both               passed
lib/half.mend  halves             passed
lib/half.mend  wrong              failed
    trap: expected 0 > 0 at lib/half.mend:5:20

3 passed, 2 failed
''', ''))

    def test_all_passed(self):
        self.assertEqual(self.outcome('@test fn fine() { print("not shown") }'), (0, 'one.mend  fine  passed\n\n1 passed\n', ''))

    def test_a_file_of_the_library_can_be_named(self):
        status, output, _ = self.anvil('test', 'own/numbers.mend')
        self.assertEqual((status, output.splitlines()[0]), (1, 'numbers.mend  library  failed'))

    def test_no_tests_is_an_error(self):
        self.assertEqual(self.outcome('fn main() { }'), (1, '', 'anvil: one.mend has no tests\n'))

    def test_errors_in_the_program(self):
        status, output, errors = self.outcome('@test @deny(io) fn a() { print(1) }')
        self.assertEqual((status, output), (1, ''))
        self.assertIn('one.mend:1:', errors)
        self.assertIn('E0400', errors)

    def test_every_way_to_fail(self):
        cases = {'stop(u8(0))': 'stop ended the test with status 0', 'stop(u8(100))': 'stop ended the test with status 100',
                 'print(1 / zero())': 'trap: division by zero at 3:22',
                 'let mut f = open("gone".bytes) let mut a = [1 of u8(0)] read(mut f, mut a, 0)': 'trap: file is not open at 3:72',
                 'deep(1)': 'trap: arrays do not fit on the stack at 2:82'}
        for body, message in cases.items():
            with self.subTest(body):
                status, output, _ = self.outcome('import stop, open, read from system\nfn zero() -> i64 { return 0 } fn deep(n: i64) -> i64 { '
                                                'let a = [100 of n] return deep(a[1]) + 1 }\n@test fn t() { ' + body + ' }')
                self.assertEqual((status, output), (1, f'one.mend  t  failed\n    {message}\n\n0 passed, 1 failed\n'))

    def test_a_test_starts_without_input_and_with_its_own_memory(self):
        text = '''import expect, input, read from system
@test fn empty() { let mut f = input() let mut a = [4 of u8(0)] expect(read(mut f, mut a, 0) == 0) }
@test @deny(io, copy) fn large() { let a = [500000 of 1] expect(a[7] == 1) }
@test fn enormous() { let a = [16777216 of 1] expect(a[7] == 1) }'''
        self.write('one.mend', text)
        status, output, _ = self.anvil('test', 'one.mend', input=b'given')
        self.assertEqual((status, output), (1, 'one.mend  empty     passed\none.mend  large     passed\none.mend  enormous  failed\n'
                                               '    trap: arrays do not fit on the stack at 4:1\n\n2 passed, 1 failed\n'))

    def test_a_test_that_does_not_end(self):
        start = time.monotonic()
        status, output, _ = self.outcome('@test fn a() { print(7) let mut i = 0 while true { print(i) } }\n@test fn b() { while true { } }', '--seconds', '1')
        self.assertLess(time.monotonic() - start, 15)
        self.assertEqual(status, 1)
        self.assertIn('    not finished after 1 second\n', output)
        # Only the end of a long output is shown.
        self.assertLess(len(output), 4000)
        self.assertTrue(output.endswith('0 passed, 2 failed\n'))

    def test_c_code(self):
        self.write('end.h', '#include <stdint.h>\nint64_t end(int64_t how);\n')
        self.write('end.c', '#include "end.h"\n#include <stdlib.h>\nint64_t end(int64_t how) { if (how == 0) exit(0); if (how == 1) abort(); return how; }\n')
        status, output, _ = self.outcome('extern "end.h" fn end(how: i64) -> i64\n@test fn a() { end(0) }\n@test fn b() { end(1) }\n@test fn c() { end(2) }',
                                        '--with', 'end.c')
        self.assertEqual((status, output), (1, 'one.mend  a  failed\n    ended with status 0\none.mend  b  failed\n    ended by signal 6\n'
                                               'one.mend  c  passed\n\n1 passed, 2 failed\n'))

    def test_options(self):
        for words, message in ((['test', 't.mend', '--test-claims'], '--test-claims is only for run, build and emit-c'),
                               (['check', 't.mend', '--seconds', '2'], '--seconds is only for test'),
                               (['test', 't.mend', '--', 'a'], 'arguments after -- are only for run and interpret')):
            self.assertEqual(self.anvil(*words), (1, '', f'anvil: {message}\n'))
        status, _, errors = self.anvil('test', 't.mend', '--seconds', '0')
        self.assertEqual(status, 2)
        self.assertIn('--seconds', errors)

    def test_only_for_emit_c(self):
        for compiler in self.compilers:
            self.assertEqual(self.anvil('run', '--tests', 't.mend', compiler=compiler), (1, '', 'anvil: --tests is only for emit-c\n'))
            self.assertEqual(self.anvil('emit-c', '--tests', '--test-claims', 't.mend', compiler=compiler),
                             (1, '', 'anvil: --tests and --test-claims do not work together\n'))
            self.write('none.mend', 'fn main() { }')
            self.assertEqual(self.anvil('emit-c', '--tests', 'none.mend', compiler=compiler), (1, '', 'anvil: none.mend has no tests\n'))

    @unittest.skipUnless(shutil.which('cargo'), 'cargo is not installed')
    def test_rust_says_where_the_action_is(self):
        status, output, errors = self.anvil('test', 't.mend', compiler=self.compilers[-1])
        self.assertEqual((status, output), (2, ''))
        self.assertIn('use python3 compiler/anvil.py test', errors)

    def test_the_same_c_from_both_compilers(self):
        large = '@test fn a() { let a = [100000 of 1] print(a[0]) }\n@test fn b() { a() }'
        for text in (ROWS, large, '@test fn a() { }', 'import stop from system @test fn a() { stop(u8(1)) }',
                     'import expect from system @test fn a() { expect(0.5 < 0.25) expect(true != false) expect(u8(1) == u8(2)) expect(false) }'):
            with self.subTest(text[:40]):
                self.write('t.mend', text)
                results = [self.anvil('emit-c', '--tests', 't.mend', compiler=compiler) for compiler in self.compilers]
                self.assertEqual(results, results[:1] * len(results))
                self.assertEqual(results[0][0], 0, results[0][2])
                subprocess.run([CC, *STRICT, '-x', 'c', '-', '-c', '-o', os.devnull], input=results[0][1].encode(), check=True)

    def test_tests_are_not_in_a_program(self):
        """Not even their names, and the C is the same as without them."""
        plain = SHOW + 'fn unused() { }\n'
        with_tests = plain + 'fn helper() { print("only for a test") }\n@test fn hidden() { helper() }\n'
        codes = []
        for text in (plain, with_tests):
            self.write('t.mend', text)
            for compiler in self.compilers:
                codes.append(self.anvil('emit-c', 't.mend', compiler=compiler))
        self.assertEqual(codes, codes[:1] * len(codes))

    def test_the_first_start_of_the_program_is_not_timed(self):
        """macOS scans a new program when it first starts, which took more than ten seconds on a busy computer."""
        program = self.folder / 'program'
        program.write_text('#!/bin/sh\ncd "$(dirname "$0")"\n[ -e seen ] || { sleep 2; touch seen; }\n'
                           f'[ "$1" = 0 ] && exit {emit_c.PASSED}\nexit 2\n')
        program.chmod(0o755)
        module = lowering.lower(checker.check(parsing.parse(Source('t.mend', b'@test fn a() { }')), library=True))
        with contextlib.redirect_stdout(io.StringIO()) as shown:
            passed = testing.run(module, ir.tests(module), str(program), 1)
        self.assertEqual((passed, shown.getvalue()), (True, 't.mend  a  passed\n\n1 passed\n'))


class Fractions(Case):
    def test_shown_as_print_shows_them(self):
        """The message of expect has the digits of print, which the program itself prints first."""
        values = ('1.0', '0.1', '-0.0', '1e22', '5e-324', '1e-5', '1e-6', '1.5e300', '123456789012345680.0', '1e15', '1e16',
                  '1.7976931348623157e308', '2.2250738585072014e-308', '0.30000000000000004', '100.0', '1.0 / 0.0', '-1.0 / 0.0', '0.0 / 0.0')
        for value in values:
            if 'e' in value:  # Mend has no exponents
                value = f'{Decimal(value):f}'
                value += '' if '.' in value else '.0'
            with self.subTest(value):
                text = f'import expect from system\nfn main() {{ let x = {value} print(x) expect(x > 0.0 / 0.0) }}'
                status, output, errors = self.everywhere(text)
                self.assertEqual((status, errors.split(' > ')[0]), (101, 'trap: expected ' + output.decode().strip()))


if __name__ == '__main__':
    unittest.main()
