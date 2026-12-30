"""Standard input and output: File, input, output, errors, read and write from the module system."""
import json
import os
import random
import subprocess
import unittest

from compiler import interpreter
from tests.test_arguments import Case
from tests.test_ownership import program

ALL = 'import File, input, output, errors, read, write from system\n'
COPY = ALL + '''@deny(alloc, copy, free, recursion)
fn main() {
    let mut from = input()
    let mut to = output()
    let mut bytes = [4096 of u8(0)]
    let mut size = read(mut from, mut bytes, 0)
    while size > 0 {
        write(mut to, bytes, 0, size)
        size = read(mut from, mut bytes, 0)
    }
}
'''


def main(body):
    return ALL + 'fn main() {\n' + body + '\n}'


class Moving(Case):
    def test_every_byte_arrives(self):
        everything = bytes(range(256)) * 3
        for data in b'', b'a', b'\0\n\xff', everything, random.Random(1).randbytes(300_001):
            self.given_input = data
            self.assertEqual(self.everywhere(COPY), (0, data, ''))

    def test_a_large_piece_at_once(self):
        """More than a pipe takes at once, so the system writes it in several parts."""
        text = main('let mut to = output() let a = new [3000000 of u8(65)] write(mut to, a, 1, a.len) print(a.len)')
        self.assertEqual(self.everywhere(text), (0, b'A' * 2999999 + b'3000000\n', ''))

    def test_output_keeps_the_order_of_the_program(self):
        text = main('''let mut to = output() let mut log = errors()
            print(1) write(mut to, "2\\n".bytes, 0, 2) print(3) write(mut log, "e\\n".bytes, 0, 2) write(mut to, "4\\n".bytes, 0, 2) print(5)''')
        self.assertEqual(self.everywhere(text), (0, b'1\n2\n3\n4\n5\n', 'e\n'))

    def test_reading_starts_where_asked_and_keeps_the_rest(self):
        self.given_input = b'abc'
        text = main('''let mut file = input() let mut a = [8 of u8(46)] let mut b = output()
            print(read(mut file, mut a, 2)) write(mut b, a, 0, 8) print("")
            print(read(mut file, mut a, 0)) print(read(mut file, mut a, 7)) write(mut b, a, 0, 8)''')
        self.assertEqual(self.everywhere(text), (0, b'3\n..abc...\n0\n0\n..abc...', ''))
        self.given_input = b'abcdefghij'
        text = main('''let mut file = input() let mut a = new [4 of u8(46)] let mut b = output()
            print(read(mut file, mut a, 3)) print(read(mut file, mut a, 0)) write(mut b, a, 0, a.len)''')
        self.assertEqual(self.everywhere(text), (0, b'1\n4\nbcde', ''))

    def test_a_part_and_nothing(self):
        text = main('''let mut to = output() let word = "word" let empty = new [0 of u8(0)]
            write(mut to, word.bytes, 1, 3) write(mut to, word.bytes, 4, 4) write(mut to, word.bytes, 0, 0) write(mut to, empty, 0, 0)''')
        self.assertEqual(self.everywhere(text), (0, b'or', ''))


class Mistakes(Case):
    given_input = b'abc'

    def test_reading_to_a_wrong_place_is_a_trap(self):
        self.wrong('read(mut file, mut a, -1)', 'read(mut file, mut a, 4)', 'read(mut file, mut none, 0)')

    def test_writing_a_wrong_range_is_a_trap(self):
        self.wrong('write(mut to, a, -1, 2)', 'write(mut to, a, 0, 5)', 'write(mut to, a, 3, 2)', 'write(mut to, a, 5, 5)',
                   f'write(mut to, a, {-2 ** 63}, {2 ** 63 - 1})', 'write(mut to, none, 0, 1)')

    def wrong(self, *calls):
        for call in calls:
            with self.subTest(call):
                text = main(f'let mut file = input() let mut to = output() let mut a = [4 of u8(65)] let mut none = new [0 of u8(0)] print(1)\n {call}')
                self.assertEqual(self.everywhere(text), (101, b'1\n', 'trap: index out of range at 4:2\n'))

    def test_the_wrong_direction_is_a_trap(self):
        text = main('let mut a = [4 of u8(65)] let mut file = %s\n %s')
        for file, call, expected in (('output()', 'read(mut file, mut a, 0)', 'reading'), ('errors()', 'read(mut file, mut a, 0)', 'reading'),
                                     ('input()', 'write(mut file, a, 0, 1)', 'writing'), ('input()', 'write(mut file, a, 0, 0)', 'writing')):
            with self.subTest(file, call=call):
                self.assertEqual(self.everywhere(text % (file, call)), (101, b'', f'trap: file is not open for {expected} at 4:2\n'))

    def test_a_failure_ends_the_program(self):
        """The system refuses to read what is open for writing, and the other way round."""
        reading = main('let mut a = [4 of u8(65)] let mut file = input() print(1)\n print(read(mut file, mut a, 0))')
        writing = main('let mut to = output()\n write(mut to, "a".bytes, 0, 1)\n print(1)')
        for text, expected in (reading, b'cannot read: Bad file descriptor at 4:8\n'), (writing, b'cannot write: Bad file descriptor at 4:2\n'):
            self.each(text, 'build')
            for command in [str(self.folder / 'build/t')], [*self.python, 'interpret', 't.mend']:
                with open(self.folder / 'file', 'wb') as full, open(os.devnull, 'rb') as empty:
                    streams = {'stdin': full, 'stdout': subprocess.PIPE} if text is reading else {'stdin': empty, 'stdout': empty}
                    done = subprocess.run(command, cwd=self.folder, stderr=subprocess.PIPE, **streams)
                self.assertEqual((done.returncode, done.stdout, done.stderr), (1, b'1\n' if text is reading else None, expected))

    def test_a_full_disk(self):
        if not os.path.exists('/dev/full'):
            self.skipTest('needs /dev/full')
        for before in '', 'print(1) ':
            self.each(main(f'let mut to = output() {before}\n write(mut to, "a".bytes, 0, 1)'), 'build')
            with open('/dev/full', 'wb') as full:
                done = subprocess.run([str(self.folder / 'build/t')], stdout=full, stderr=subprocess.PIPE)
            self.assertEqual((done.returncode, done.stderr), (1, b'cannot write: No space left on device at 4:2\n'))


class Owners(Case):
    given_input = b'abc'

    def test_a_file_moves_like_an_array(self):
        text = ALL + '''struct Reader { file: File, bytes: [u8], size: i64 }
struct Log { to: File }
fn reader(move file: File) -> Reader { return Reader(file: move file, bytes: new [2 of u8(0)], size: 0) }
fn fill(mut r: Reader) { let mut b = [2 of u8(0)] r.size = read(mut r.file, mut b, 0) r.bytes = new b }
fn pick(loud: bool) -> File { if loud { return output() } let file = errors() return file }
fn say(mut log: Log, text: str) { write(mut log.to, text.bytes, 0, text.bytes.len) }
fn end(move file: File) { }
fn other(mut file: File) { file = pick(true) }
fn main() {
    let mut r = reader(input())
    fill(mut r) print(r.size) print(r.bytes[1])
    fill(mut r) print(r.size)
    let mut log = Log(to: pick(true))
    say(mut log, "one\\n")
    log.to = pick(false)
    say(mut log, "two\\n")
    log = Log(to: output())
    say(mut log, "three\\n")
    let mut file = pick(false)
    file = output()
    let mut again = move file
    write(mut again, "four\\n".bytes, 0, 5)
    end(move again)
    let mut i = 0
    while i < 3 { let mut f = pick(i == 1) write(mut f, "x".bytes, 0, 1) if i == 2 { end(move f) } i = i + 1 }
    let mut last = errors()
    other(mut last)
    write(mut last, "five\\n".bytes, 0, 5)
    input()
}
'''
        self.assertEqual(self.everywhere(text), (0, b'2\n98\n1\none\nthree\nfour\nxfive\n', 'two\nxx'))

    def test_one_owner(self):
        for body, *expected in (
                ('let a = input() let b = a', ('E0312', 'a owns its file, write move a to give it away')),
                ('let a = input() let b = move a let c = move a', ('E0313', 'a was given away')),
                ('let a = Log(to: errors()) let b = a', ('E0312', 'a owns its file, write move a to give it away')),
                ('let a = Log(to: errors()) let b = a.to', ('E0312', 'this is a part of a, so it cannot get another owner')),
                ('let a = Both(to: errors(), bytes: new [1]) let b = a', ('E0312', 'a owns its array, write move a to give it away')),
                ('let a = [input()]', ('E0311', 'a File cannot be inside an array yet')),
                ('let a = new [2 of input()]', ('E0311', 'a File cannot be inside an array yet')),
                ('let a: [File] = 1', ('E0311', 'a File cannot be inside an array yet')),
                ('let a = [Log(to: errors())]', ('E0311', 'Log owns a file, so it cannot be inside an array yet')),
                ('let a = input() while true { end(move a) }', ('E0314', 'a is given away in a loop, so the next round would not have it')),
                ('let a = input() end(a)', ('E0307', 'end takes this argument for good, write move before it')),
                ('let mut a = output() write(a, "".bytes, 0, 0)', ('E0307', 'write changes this argument, write mut before it')),
                ('let a = output() write(mut a, "".bytes, 0, 0)', ('E0302', 'cannot lend immutable binding a')),
                ('write(mut output(), "".bytes, 0, 0)', None),
                ('write(output(), "".bytes, 0, 0)', ('E0307', 'write changes this argument, so it needs a variable')),
                ('let mut a = input() read(mut a, new [1 of u8(0)], 0)', ('E0307', 'read changes this argument, so it needs a variable')),
                ('let mut a = output() write(mut a, mut a, 0, 0)', ('E0308', 'a is lent here and used by another argument'),
                 ('E0300', 'expected [u8], found File'), ('E0307', 'write does not change this argument, remove mut'))):
            with self.subTest(body):
                text = ALL + ('struct Log { to: File } struct Both { to: File, bytes: [i64] } fn end(move f: File) { } '
                              'fn main() { ' + body + ' }')
                if expected == [None]:
                    self.assertEqual(self.each(text, 'check')[0], 1)
                else:
                    self.rejected(text, *expected)

    def test_a_file_has_no_parts(self):
        for body, *expected in (
                ('print(input())', ('E0300', 'print takes a number, bool or str, found File')),
                ('print(input() == input())', ('E0300', '== compares numbers or bool, found File')),
                ('print(input().number)', ('E0207', 'a File has no fields')),
                ('let a = File(number: 1)', ('E0301', 'a File comes from open, create, input, output or errors')),
                ('let a = File(1)', ('E0301', 'a File comes from open, create, input, output or errors')),
                ('let a = File()', ('E0301', 'a File comes from open, create, input, output or errors')),
                ('let a = input(x: 1)', ('E0301', 'input is a function, its arguments have no names')),
                ('let a: input = 1', ('E0205', 'unknown type input, expected i64, f64, u8, bool, str, a structure or an enumeration')),
                ('let a = new input()', ('E0300', 'new makes an array, found File')),
                ('input(1)', ('E0301', 'input takes 0 arguments, found 1')),
                ('let mut a = input() print(read(mut a))', ('E0301', 'read takes 3 arguments, found 1')),
                ('let mut a = output() write(mut a, "x", 0, 1)', ('E0300', 'expected [u8], found str, write .bytes after it')),
                ('let mut a = output() print(write(mut a, "x".bytes, 0, 1))', ('E0300', 'expected a value, found unit')),
                ('let mut a = output() write(mut a, [1, 2], 0, 1)', ('E0300', 'expected [u8], found [2 of i64]'))):
            with self.subTest(body):
                self.rejected(main(body), *expected)
        self.assertIn('E0302', self.each(main('let mut a = input() let mut t = "x" read(mut a, mut t.bytes, 0)'), 'check')[2])

    def test_not_for_c(self):
        for param in 'f: File', 'mut f: File', 'f: Log':
            with self.subTest(param):
                text = ALL + f'struct Log {{ to: File }} extern "x.h" fn c({param}) fn main() {{ }}'
                found = self.each(text, 'check')
                self.assertIn('E0309', found[2])
        self.assertIn('E0309', self.each(ALL + 'extern "x.h" fn c() -> File fn main() { }', 'check')[2])

    def test_a_structure_can_own_only_so_many(self):
        fields = ', '.join(f'f{n}: File' for n in range(257))
        self.assertIn('E0306', self.each(ALL + f'struct S {{ {fields} }} fn main() {{ }}', 'check')[2])

    def test_the_interpreter_notices_a_file_without_an_owner(self):
        tree = program(ALL + 'fn main() { let a = input() let b = move a }')
        machine = []

        class Lazy(interpreter.Interpreter):
            def close(self, file):
                machine.append(file)
        with self.assertRaisesRegex(interpreter.Mistake, 'never'):
            interpreter.run(tree, lambda data: None, Lazy)
        self.assertEqual(len(machine), 1)


class Names(Case):
    given_input = b'abc'

    def test_they_are_free_without_an_import(self):
        text = '''struct File { size: i64 } fn read(f: File) -> i64 { return f.size } fn write() { print(2) }
fn main() { let input = File(size: 1) print(read(input)) write() }'''
        self.assertEqual(self.everywhere(text), (0, b'1\n2\n', ''))

    def test_next_to_names_of_the_program(self):
        (self.folder / 'own.mend').write_text('''import File, output, write from system
pub struct Out { file: File } pub fn out() -> Out { return Out(file: output()) }
pub fn write_all(mut o: Out, bytes: [u8]) { write(mut o.file, bytes, 0, bytes.len) } pub fn standard() -> File { return output() }''')
        text = '''import Out, out, write_all, standard from "own.mend" import write as put from system
struct File { a: i64 } struct system_File { a: i64 } fn write(s: system_File, f: File) { print(s.a + f.a) }
fn main() { let mut o = out() write_all(mut o, "hi\\n".bytes) write(system_File(a: 1), File(a: 2)) let mut s = standard() put(mut s, "x".bytes, 0, 1) }'''
        self.assertEqual(self.everywhere(text), (0, b'hi\n3\nx', ''))
        self.rejected(text.replace('let mut s =', 'let mut s: File ='), ('E0300', 'expected File, found File of system'),
                      ('E0300', 'expected File of system, found File'))

    def test_two_functions_with_one_name(self):
        text = 'import read from system struct A { a: i64 } fn main() { read() }'
        self.rejected(text, ('E0301', 'read takes 3 arguments, found 0'))
        text = 'import stop as leave from system fn stop() { } fn main() { leave() stop(1) }'
        self.rejected(text, ('E0301', 'stop of system takes one value, found 0'), ('E0301', 'stop takes 0 arguments, found 1'))

    def test_wrong_imports(self):
        for line, expected in (
                ('import File as u8 from system', ('E0203', 'u8 is a built-in type')),
                ('import File as str from system', ('E0203', 'str is a built-in type')),
                ('import reed from system', ('E0502', 'system has no function or type reed, did you mean read?')),
                ('import file from system', ('E0502', 'system has no function or type file, did you mean File?'))):
            with self.subTest(line):
                self.rejected(line + ' fn main() { }', expected)


class Effects(Case):
    def test_they_reach_outside_the_program(self):
        text = ALL + '''pub fn get() -> File { return input() }
pub fn more(mut f: File, mut b: [u8]) -> i64 { return read(mut f, mut b, 0) }
pub fn put(mut f: File, b: [u8]) { write(mut f, b, 0, b.len) }
pub fn end(move f: File) { }
pub struct Reader { file: File, bytes: [u8] }
pub fn both(move r: Reader) { }
pub fn pass(move f: File) -> File { return f }
pub fn size(f: File) -> i64 { return 1 }
'''
        self.assertEqual(self.each(text, 'effects', '--public')[1].decode(),
                         'get: io\nmore: io\nput: io\nend: io\nboth: io, free\npass: none\nsize: none\n')
        found = self.each(text + 'fn main() { }', 'effects')[1].decode()
        for line in 'input at 2:31', 'read at 3:55', 'write at 4:36', 'close of f at 5:28', 'close of r at 7:31', 'free of r at 7:31':
            self.assertIn(line, found)

    def test_a_contract_explains(self):
        for body, *notes in (('let f = input()', 'main gets standard input'), ('let f = output()', 'main gets standard output'),
                             ('let f = errors()', 'main gets standard error'), ('one(input())', 'main gets standard input')):
            self.assertIn(notes[0], self.each(ALL + f'fn one(move f: File) {{ }} @deny(io) fn main() {{ {body} }}', 'check')[2])
        start = ALL + 'struct Log { to: File, n: [i64] } '
        for function, note in (('f(move f: File) { }', 'f closes f'), ('f(mut l: Log, move o: File) { l.to = move o }', 'f closes l.to'),
                               ('f(mut o: File, mut b: [u8]) { read(mut o, mut b, 0) }', 'f reads a file'),
                               ('f(mut o: File) { write(mut o, "".bytes, 0, 0) }', 'f writes to a file')):
            with self.subTest(function):
                found = self.each(start + f'@deny(io) fn {function} fn main() {{ }}', 'check')
                self.assertEqual(found[0], 1)
                self.assertIn(note, found[2])
        self.assertEqual(self.each(start + '@deny(free) fn f(move f: File) { } fn main() { }', 'check')[0], 0)
        self.assertEqual(self.each(start + '@deny(free) fn f(move l: Log) { } fn main() { }', 'check')[0], 1)

    def test_every_view_is_the_same(self):
        for action in 'emit-ir', 'emit-c', 'effects':
            self.assertEqual(self.each(COPY, action)[0], 0)
        (self.folder / 't.mend').write_text(COPY)
        for words in ('graph',), ('emit-ir', '--json'), ('effects', '--json'):
            # The compilers put different spaces into JSON.
            found = [subprocess.run([*command, *words, 't.mend'], cwd=self.folder, stdout=subprocess.PIPE, check=True).stdout
                     for command in self.compilers]
            self.assertEqual([json.loads(text) for text in found], [json.loads(found[0])] * len(found))
        self.each(COPY, 'emit-c', '--keep-checks')


if __name__ == '__main__':
    unittest.main()
