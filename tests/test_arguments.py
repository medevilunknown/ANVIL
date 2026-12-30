"""main(arguments: [str]), and stop from the module system, which the compiler has itself."""
import itertools
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from compiler import emit_c
from tests.test_conformance import CORPUS
from tests.test_differential import CRATE, build_rust

CC = os.environ.get('CC', 'cc')
SHOW = '''fn main(arguments: [str]) {
    print(arguments.len)
    let mut i = 0
    while i < arguments.len {
        print(arguments[i])
        print(arguments[i].bytes.len)
        i = i + 1
    }
}
'''
STOP = '''import stop from system
fn deep(n: i64) {
    let a = new [n of 1]
    print(a.len)
    if n == 3 { stop(u8(7)) }
    deep(n + 1)
    print(a[0])
}
fn main() { deep(1) }
'''


class Case(unittest.TestCase):
    given_input = b''

    @classmethod
    def setUpClass(cls):
        cls.python = [sys.executable, str(CRATE.parent.parent / 'compiler/anvil.py')]
        cls.compilers = [cls.python]
        if shutil.which('cargo'):
            build_rust()
            cls.compilers.append([str(CRATE / 'target/release/anvil')])

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)

    def tool(self, command, *words, given=()):
        words = [*command, *words, '--library', str(CORPUS / 'library'), 't.mend', *(['--', *given] if given else [])]
        done = subprocess.run(words, cwd=self.folder, input=self.given_input, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        # The compilers put different spaces into JSON.
        errors = json.loads(done.stderr) if '--json' in words[:words.index('t.mend')] else done.stderr.decode()
        return done.returncode, done.stdout, errors

    def each(self, text, *words, given=()):
        """What both compilers do, which has to be the same."""
        (self.folder / 't.mend').write_text(text)
        results = [self.tool(command, *words, given=given) for command in self.compilers]
        self.assertEqual(results, results[:1] * len(results))
        return results[0]

    def everywhere(self, text, given=()):
        """The result of a program, which is the same with the interpreter."""
        result = self.each(text, 'run', given=given)
        self.assertEqual(self.tool(self.python, 'interpret', given=given), result)
        return result

    def rejected(self, text, *expected):
        status, out, _ = self.each(text, 'check')
        found = self.each(text, 'check', '--json')[2]['errors']
        self.assertEqual((status, out), (1, b''))
        self.assertEqual([(error['code'], error['message']) for error in found], list(expected))


class Arguments(Case):
    def test_they_arrive_as_typed(self):
        given = ['a b', '', 'é€😀', '--json', '--', '-x', '*']
        lines = [str(len(given))] + [line for word in given for line in (word, str(len(word.encode())))]
        self.assertEqual(self.everywhere(SHOW, given), (0, ('\n'.join(lines) + '\n').encode(), ''))

    def test_none_and_many(self):
        self.assertEqual(self.everywhere(SHOW), (0, b'0\n', ''))
        many = [str(n) for n in range(3000)]
        self.assertEqual(self.everywhere(SHOW, many)[1].split()[:3], [b'3000', b'0', b'1'])

    def test_main_can_ignore_them(self):
        self.assertEqual(self.everywhere('fn main() { print(1) }', ['a']), (0, b'1\n', ''))

    def test_bytes_that_are_not_text_stop_the_program_before_main(self):
        self.assertEqual(self.everywhere(SHOW, ['a', b'b\xff']), (1, b'', 'argument 2 is not valid UTF-8\n'))
        self.assertEqual(self.everywhere('fn main() { print(1) }', [b'\xff']), (0, b'1\n', ''))

    def test_the_built_program_without_a_name(self):
        """A system may start a program without even its own name."""
        self.each(SHOW, 'build')
        code = 'import os, sys; os.execv(sys.argv[1], sys.argv[2:])'
        for words, count in ((['name'], b'0\n'), (['name', 'x'], b'1\nx\n1\n')):
            done = subprocess.run([sys.executable, '-c', code, str(self.folder / 'build/t'), *words], stdout=subprocess.PIPE)
            self.assertEqual((done.returncode, done.stdout), (0, count))

    def test_an_index_outside_is_a_trap(self):
        text = 'fn main(names: [str]) { print(names[0]) }'
        self.assertEqual(self.everywhere(text), (101, b'', 'trap: index out of range at 1:31\n'))

    def test_they_can_be_passed_on(self):
        text = 'fn last(all: [str]) -> str { return all[all.len - 1] } @deny(alloc, copy) fn main(all: [str]) { print(last(all)) }'
        self.assertEqual(self.everywhere(text, ['x', 'y']), (0, b'y\n', ''))

    def test_large_arrays_in_main_are_still_checked(self):
        text = 'fn main(all: [str]) { let a = [100000 of 1] print(a[all.len]) }'
        self.assertIn('anvil_call(800000', self.each(text, 'emit-c')[1].decode())
        self.assertEqual(self.everywhere(text, ['x']), (0, b'1\n', ''))

    def test_other_signatures_are_rejected(self):
        wrong = ('E0204', 'main takes nothing or one [str], and returns nothing')
        for head in ('a: i64', 'a: str', 'a: [2 of str]', 'a: [u8]', 'a: [str], b: [str]', 'mut a: [str]', 'move a: [str]'):
            with self.subTest(head):
                self.rejected(f'fn main({head}) {{ }}', wrong)
        self.rejected('fn main(a: [str]) -> i64 { return 1 }', wrong)
        self.rejected('fn main(a: [text]) { }', ('E0205', 'unknown type text, expected i64, f64, u8, bool, str, a structure or an enumeration'))
        self.rejected('fn main(a: [str]) { a[0] = "x" }', ('E0302', 'cannot assign to immutable binding a'))

    def test_only_for_running(self):
        for action in 'check', 'build', 'effects', 'emit-c':
            self.assertEqual(self.each(SHOW, action, given=['a']), (1, b'', 'anvil: arguments after -- are only for run and interpret\n'))


class Valid(unittest.TestCase):
    def test_every_mix_of_bytes_that_matter(self):
        """The check in C agrees with Python on up to four bytes, each at the edges of what UTF-8 allows."""
        edges = (1, 0x41, 0x7f, 0x80, 0x8f, 0x90, 0x9f, 0xa0, 0xbf, 0xc0, 0xc1, 0xc2, 0xdf, 0xe0, 0xe1, 0xec, 0xed, 0xee, 0xef,
                 0xf0, 0xf1, 0xf3, 0xf4, 0xf5, 0xff)
        words = [bytes(word) for size in range(5) for word in itertools.product(edges, repeat=size)]
        harness = emit_c.HEADER + '\n' + emit_c.STRING + '\n' + emit_c.ARGUMENTS + '''
int main(void) {
  char word[5];
  for (int size; (size = getchar()) != EOF;) {
    if (fread(word, 1, (size_t)size, stdin) != (size_t)size) return 1;
    word[size] = 0;
    putchar(anvil_text(word, &(size_t){0}) ? '1' : '0');
  }
  (void)anvil_arguments;
  return 0;
}'''
        with tempfile.TemporaryDirectory() as tmp:
            program = str(Path(tmp) / 'valid')
            subprocess.run([CC, '-std=c11', '-O1', '-x', 'c', '-', '-o', program], input=harness.encode(), check=True)
            found = subprocess.run([program], input=b''.join(bytes([len(word)]) + word for word in words),
                                   stdout=subprocess.PIPE, check=True).stdout.decode()

        def valid(word):
            try:
                return bool(word.decode('utf8')) or True
            except UnicodeDecodeError:
                return False
        self.assertEqual(len(found), len(words))
        self.assertEqual([word for word, answer in zip(words, found) if valid(word) != (answer == '1')], [])


class Stop(Case):
    def test_output_stays_and_the_status_arrives(self):
        self.assertEqual(self.everywhere(STOP), (7, b'1\n2\n3\n', ''))
        for status in 0, 1, 255:
            text = f'import stop from system fn main() {{ print(1) stop(u8({status})) print(2) }}'
            self.assertEqual(self.everywhere(text), (status, b'1\n', ''))

    def test_failing_output_is_not_success(self):
        if not os.path.exists('/dev/full'):
            self.skipTest('needs /dev/full')
        self.each('import stop from system fn main() { print(1) stop(u8(0)) }', 'build')
        with open('/dev/full', 'wb') as full:
            self.assertEqual(subprocess.run([str(self.folder / 'build/t')], stdout=full).returncode, 1)

    def test_another_name_and_another_file(self):
        self.assertEqual(self.everywhere('import stop as leave from system fn main() { leave(u8(3)) }'), (3, b'', ''))
        (self.folder / 'end.mend').write_text('import stop from system pub fn end() { stop(u8(4)) }')
        text = 'import end from "end.mend" fn stop() { print(1) } fn main() { stop() end() }'
        self.assertEqual(self.everywhere(text), (4, b'1\n', ''))

    def test_the_name_is_free_without_an_import(self):
        self.assertEqual(self.everywhere('fn stop(n: i64) -> i64 { return n } fn main() { let system = 2 print(stop(system)) }'), (0, b'2\n', ''))
        self.rejected('fn main() { stop(u8(1)) }', ('E0202', 'unknown function stop'))

    def test_it_reaches_outside_the_program(self):
        text = 'import stop from system pub fn f() { stop(u8(1)) } '
        self.assertEqual(self.each(text, 'effects', '--public')[1], b'f: io\n')
        self.assertIn(b'io          stop at 1:38', self.each(text + 'fn main() { }', 'effects')[1])
        self.assertIn('f stops the program', self.each(text + '@deny(io) fn main() { f() }', 'check')[2])
        self.assertEqual(self.each(text + '@deny(alloc, arithmetic, free, copy, recursion) fn main() { f() }', 'check')[0], 0)

    def test_the_library_never_replaces_it(self):
        shutil.copytree(CORPUS / 'library', self.folder / 'lib')
        (self.folder / 'lib/system.mend').write_text('pub fn stop(n: u8) { print(n) }')
        (self.folder / 't.mend').write_text('import stop from system fn main() { stop(u8(5)) }')
        for command in self.compilers:
            done = subprocess.run([*command, 'run', '--library', 'lib', 't.mend'], cwd=self.folder, stdout=subprocess.PIPE)
            self.assertEqual((done.returncode, done.stdout), (5, b''))

    def test_wrong_use(self):
        start = 'import stop from system fn main() { '
        for body, *expected in (
                ('stop(1)', ('E0300', 'expected u8, found i64, convert it with u8(...)')),
                ('stop()', ('E0301', 'stop takes one value, found 0')),
                ('stop(u8(1), 2)', ('E0301', 'stop takes one value, found 2')),
                ('stop(u8(256))', ('E0310', '256 does not fit in u8, which goes from 0 to 255')),
                ('let mut a = u8(1) stop(mut a)', ('E0307', 'mut lends an array or a structure, found u8. Return the new value instead'))):
            with self.subTest(body):
                found = self.each(start + body + ' }', 'check', '--json')[2]['errors']
                self.assertEqual([error['code'] for error in found], [code for code, _ in expected])
                if 'mut a' not in body:
                    self.assertEqual([error['message'] for error in found], [message for _, message in expected])
        self.assertEqual(self.each(start + 'let a = stop(u8(1)) }', 'check')[0], 1)
        self.assertEqual(self.each(start + 'print(stop(u8(1))) }', 'check')[0], 1)

    def test_wrong_imports(self):
        for line, expected in (
                ('import stp from system', ('E0502', 'system has no function or type stp, did you mean stop?')),
                ('import fetch from system', ('E0502', 'system has no function or type fetch')),
                ('import stop as sqrt from system', ('E0203', 'sqrt is a built-in function')),
                ('import stop, stop from system', ('E0203', 'stop is already used in this file, write as and another name after it'))):
            with self.subTest(line):
                self.rejected(line + ' fn main() { }', expected)
        self.assertIn('E0203', self.each('import stop from system fn stop() { } fn main() { }', 'check')[2])
        self.assertIn('E0500', self.each('import stop from "system.mend" fn main() { }', 'check')[2])


if __name__ == '__main__':
    unittest.main()
