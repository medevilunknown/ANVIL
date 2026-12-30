"""anvil effects --public: one line for each public function, for a list that is kept next to a library."""
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from tests.test_conformance import CORPUS
from tests.test_differential import CRATE, build_rust

LIBRARY = '''import counted from lists
import other from "other.mend"
extern "stdlib.h" fn labs(n: i64) -> i64
@assume(no io, no alloc, no recursion)
extern "stdlib.h" fn llabs(n: i64) -> i64

pub struct Pair { a: i64, b: i64 }
pub fn first(p: Pair) -> i64 { return p.a }
pub fn add(a: i64, b: i64) -> i64 { return a + b }
fn hidden() { print(1) }
pub fn shows() { hidden() }
pub fn makes(n: i64) -> [i64] { return new [n of 0] }
pub fn copies(p: Pair) -> Pair { let q = p return q }
pub fn again(n: i64) { if n > 0 { again(n - 1) } }
pub fn from_library() { print(counted([1]).total) }
pub fn from_program() { other() }
pub fn guesses() -> i64 { return labs(-1) }
pub fn trusts() -> i64 { return llabs(-1) }
'''
OTHER = 'pub fn other() { let a = new [1] }'
EXPECTED = '''first: none
add: arithmetic
shows: io
makes: alloc
copies: copy
again: arithmetic, recursion
from_library: io, arithmetic, copy
from_program: alloc, free
guesses: unknown
trusts: unknown, trusts llabs: no io, no alloc, no recursion
'''


class PublicEffects(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.compilers = [[sys.executable, str(CRATE.parent.parent / 'compiler/anvil.py')]]
        if shutil.which('cargo'):
            build_rust()
            cls.compilers.append([str(CRATE / 'target/release/anvil')])

    def each(self, text, *words):
        """What both compilers say about a file, which has to be the same."""
        with tempfile.TemporaryDirectory() as tmp:
            (Path(tmp) / 't.mend').write_text(text)
            (Path(tmp) / 'other.mend').write_text(OTHER)
            results = []
            for command in self.compilers:
                done = subprocess.run([*command, *words, '--library', str(CORPUS / 'library'), 't.mend'], cwd=tmp,
                                      stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                results.append((done.returncode, done.stdout.decode(), done.stderr.decode()))
        self.assertEqual(len(set(results)), 1, results)
        return results[0]

    def test_one_line_for_each_public_function(self):
        self.assertEqual(self.each(LIBRARY, 'effects', '--public'), (0, EXPECTED, ''))

    def test_moving_code_changes_nothing(self):
        self.assertEqual(self.each('// A comment.\n\n' + LIBRARY.replace('return a + b', '\n    return b + a'), 'effects', '--public'), (0, EXPECTED, ''))

    def test_a_program_can_have_public_functions_too(self):
        self.assertEqual(self.each('fn main() { print(1) } pub fn f() { }', 'effects', '--public')[1], 'f: none\n')

    def test_mistakes_are_found(self):
        for text, error in (('pub fn f() { print(1 + true) }', 'E0300'), ('@deny(io) pub fn f() { print(1) }', 'E0400'),
                            ('pub fn main(a: i64) { }', 'E0204')):
            status, out, message = self.each(text, 'effects', '--public')
            self.assertEqual((status, out), (1, ''))
            self.assertIn(error, message)

    def test_only_this_command_accepts_a_file_without_main(self):
        for action in 'check', 'effects', 'run', 'emit-c':
            self.assertIn('E0204', self.each('pub fn f() { }', action)[2])

    def test_wrong_use(self):
        self.assertEqual(self.each('fn f() { }', 'effects', '--public'), (1, '', 'anvil: t.mend has no public functions\n'))
        for words in ('check', '--public'), ('effects', '--public', '--json'):
            self.assertEqual(self.each('pub fn f() { }', *words), (1, '', 'anvil: --public is only for effects, without --json\n'))


if __name__ == '__main__':
    unittest.main()
