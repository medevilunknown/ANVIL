"""Functions that nobody calls are checked like all others, but are not in the C."""
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from compiler import anvil, emit_c, ir
from compiler.source import Source
from tests.test_conformance import CC, frontend
from tests.test_differential import CRATE, build_rust

PROGRAM = '''
struct Pair { a: i64, b: f64 }
fn even(n: i64) -> bool { if n == 0 { return true } return odd(n - 1) }
fn odd(n: i64) -> bool { if n == 0 { return false } return even(n - 1) }
fn main() { if false { print(rare()) } print(even(4)) }
fn rare() -> i64 { return 3 }
fn alone(p: Pair) -> f64 { return sqrt(p.b) }
fn ping(n: i64) { pong(n) }
fn pong(n: i64) { ping(n) let a = new [n of 0] }
'''


class Unused(unittest.TestCase):
    def test_only_what_main_can_reach_stays(self):
        module = anvil.to_module(frontend(Source('t.mend', PROGRAM.encode())))
        everything, used = emit_c.emit(module), ir.used(module)
        self.assertEqual([f.name for f in used.functions], ['even', 'odd', 'main', 'rare'])
        self.assertEqual(len(module.functions), 7)
        ir.validate(used)
        code = emit_c.emit(used)
        for text in 'mend_alone', 'mend_pong', 'Pair', 'math.h', 'malloc':
            self.assertIn(text, everything)
            self.assertNotIn(text, code)
        self.assertTrue(emit_c.needs_math(module))
        self.assertFalse(emit_c.needs_math(used))


class Commands(unittest.TestCase):
    """Both command lines."""

    @classmethod
    def setUpClass(cls):
        cls.compilers = [[sys.executable, str(CRATE.parent.parent / 'compiler/anvil.py')]]
        if shutil.which('cargo'):
            build_rust()
            cls.compilers.append([str(CRATE / 'target/release/anvil')])

    def each(self, text, *words):
        with tempfile.TemporaryDirectory() as tmp:
            (Path(tmp) / 't.mend').write_text(text)
            results = []
            for command in self.compilers:
                done = subprocess.run([*command, *words, 't.mend', '--cc', CC], cwd=tmp, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                results.append((done.returncode, done.stdout.decode(), done.stderr.decode()))
        return results

    def test_the_c_has_only_what_runs(self):
        for status, code, _ in self.each(PROGRAM, 'emit-c'):
            self.assertEqual(status, 0)
            self.assertIn('mend_even', code)
            self.assertNotIn('mend_ping', code)
        self.assertEqual(self.each(PROGRAM, 'run'), [(0, 'true\n', '')] * len(self.compilers))

    def test_the_other_outputs_have_everything(self):
        for action in 'emit-ir', 'effects', 'graph':
            for status, text, _ in self.each(PROGRAM, action):
                self.assertIn('ping', text)

    def test_mistakes_are_still_found(self):
        for extra, code in (('fn f() { print(1 + true) }', 'E0300'), ('@deny(io) fn f() { print(1) }', 'E0400')):
            for status, _, error in self.each('fn main() { }' + extra, 'run'):
                self.assertEqual(status, 1)
                self.assertIn(code, error)

    def test_declarations_of_c_are_compared_even_if_nobody_calls_them(self):
        for text in ('extern "stdlib.h" fn labs(a: i64, b: i64) -> i64 fn main() { }',
                     'extern "stdlib.h" fn labs(a: i64, b: i64) -> i64 fn f() { print(labs(1, 2)) } fn main() { }'):
            for status, _, error in self.each(text, 'run'):
                self.assertEqual(status, 1)
                self.assertIn('did not accept the program', error)


if __name__ == '__main__':
    unittest.main()
