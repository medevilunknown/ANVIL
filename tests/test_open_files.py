"""Files by name: open, create, is_open and problem from the module system."""
import os
import resource
import subprocess
import unittest

from tests.test_arguments import Case

ALL = 'import File, create, input, is_open, open, output, problem, read, write from system\n'
CAT = ALL + '''fn main(arguments: [str]) {
    let mut to = output()
    let mut bytes = [7 of u8(0)]
    let mut i = 0
    while i < arguments.len {
        let mut file = open(arguments[i].bytes)
        print(problem(file))
        if is_open(file) {
            let mut size = read(mut file, mut bytes, 0)
            while size > 0 {
                write(mut to, bytes, 0, size)
                size = read(mut file, mut bytes, 0)
            }
        }
        i = i + 1
    }
}
'''


def main(body):
    return ALL + 'fn main() {\n' + body + '\n}'


class Files(Case):
    def test_reads_what_is_there(self):
        data = bytes(range(256)) * 5
        for name in 'a', 'with space', 'नमस्ते':
            (self.folder / name).write_bytes(data)
        self.assertEqual(self.everywhere(CAT, ['a', 'with space', './नमस्ते']), (0, (b'\n' + data) * 3, ''))

    def test_says_why_not(self):
        (self.folder / 'folder').mkdir()
        (self.folder / 'file').write_bytes(b'x')
        given = ['gone', 'folder', 'file/x', '', 'n' * 300, 'n/' * 3000, 'folder/gone']
        expected = ['does not exist', 'is a folder', 'does not exist', 'does not exist', 'is not a possible name', 'is not a possible name', 'does not exist']
        self.assertEqual(self.everywhere(CAT, given), (0, ''.join(line + '\n' for line in expected).encode(), ''))
        text = main('''print(problem(create("folder".bytes))) print(problem(create("gone/x".bytes))) print(problem(open([u8(97), u8(0)])))
            print(problem(create([u8(97), u8(0)]))) print(problem(input())) print(is_open(output())) print(is_open(open("gone".bytes)))''')
        self.assertEqual(self.everywhere(text), (0, b'is a folder\ndoes not exist\nis not a possible name\nis not a possible name\n\ntrue\nfalse\n', ''))
        self.assertEqual(sorted(path.name for path in self.folder.iterdir()), ['file', 'folder', 't.mend'])

    def test_says_what_is_not_allowed(self):
        if os.geteuid() == 0:
            self.skipTest('root may do everything')
        (self.folder / 'closed').write_bytes(b'x')
        (self.folder / 'closed').chmod(0)
        (self.folder / 'folder').mkdir(mode=0o500)
        text = main('print(problem(open("closed".bytes))) print(problem(create("closed".bytes))) print(problem(create("folder/x".bytes)))')
        self.assertEqual(self.everywhere(text), (0, b'not allowed\n' * 3, ''))

    def test_writes_what_it_is_given(self):
        text = main('''let mut file = create("made".bytes) print(is_open(file))
            write(mut file, "one two".bytes, 0, 4) print("between") write(mut file, "one two".bytes, 4, 7) write(mut file, "x".bytes, 0, 0)''')
        for before in None, b'something longer than that':
            for command in [str(self.folder / 'build/t')], [*self.python, 'interpret', 't.mend']:
                self.each(text, 'build')
                if before:
                    (self.folder / 'made').write_bytes(before)
                done = subprocess.run(command, cwd=self.folder, capture_output=True)
                self.assertEqual((done.returncode, done.stdout, done.stderr), (0, b'true\nbetween\n', b''))
                self.assertEqual((self.folder / 'made').read_bytes(), b'one two')
                (self.folder / 'made').unlink()

    def test_a_large_file(self):
        text = main('''let a = new [3000000 of u8(65)] let mut file = create("large".bytes) write(mut file, a, 1, a.len) file = open("large".bytes)
            let mut b = new [4000000 of u8(0)] let mut size = 1 let mut sum = 0
            while size > 0 { size = read(mut file, mut b, sum) sum = sum + size } print(sum) print(b[sum - 1]) print(b[sum])''')
        self.assertEqual(self.everywhere(text), (0, b'2999999\n65\n0\n', ''))


class Mistakes(Case):
    def test_using_a_file_that_is_not_open_is_a_trap(self):
        for call in 'read(mut file, mut a, 0)', 'write(mut file, a, 0, 1)', 'write(mut file, a, 0, 0)':
            for made in 'open("gone".bytes)', 'create("gone/x".bytes)':
                with self.subTest(call, made=made):
                    text = main(f'let mut a = [4 of u8(65)] let mut file = {made} print(1)\n {call}')
                    self.assertEqual(self.everywhere(text), (101, b'1\n', 'trap: file is not open at 4:2\n'))

    def test_the_wrong_direction_is_a_trap(self):
        (self.folder / 'a').write_bytes(b'x')
        for made, call, expected in (('create("b".bytes)', 'read(mut file, mut a, 0)', 'reading'), ('open("a".bytes)', 'write(mut file, a, 0, 1)', 'writing')):
            text = main(f'let mut a = [4 of u8(65)] let mut file = {made}\n {call}')
            self.assertEqual(self.everywhere(text), (101, b'', f'trap: file is not open for {expected} at 4:2\n'))

    def test_a_full_disk(self):
        if not os.path.exists('/dev/full'):
            self.skipTest('needs /dev/full')
        text = main('let mut to = create("/dev/full".bytes) print(1)\n write(mut to, "a".bytes, 0, 1)')
        self.assertEqual(self.everywhere(text), (1, b'1\n', 'cannot write: No space left on device at 4:2\n'))

    def test_types(self):
        for body, *expected in (
                ('open("a")', ('E0300', 'expected [u8], found str, write .bytes after it')),
                ('open()', ('E0301', 'open takes 1 arguments, found 0')),
                ('is_open(1)', ('E0300', 'expected File, found i64')),
                ('let f = open("a".bytes) let g = f', ('E0312', 'f owns its file, write move f to give it away')),
                ('let f = open("a".bytes) print(is_open(move f))', ('E0307', 'is_open does not take this argument for good, remove move')),
                ('let a = File(1)', ('E0301', 'a File comes from open, create, input, output or errors'))):
            with self.subTest(body):
                self.rejected(main(body), *expected)


class Closing(Case):
    def limited(self, text, most, expected):
        """Run a program that may have only so many files open."""
        self.each(text, 'build')
        for command in [str(self.folder / 'build/t')], [*self.python, 'interpret', 't.mend']:
            done = subprocess.run(command, cwd=self.folder, capture_output=True,
                                  preexec_fn=lambda: resource.setrlimit(resource.RLIMIT_NOFILE, (most, most)))
            self.assertEqual((done.returncode, done.stdout, done.stderr), (0, expected, b''))

    def test_every_owner_closes_its_file(self):
        (self.folder / 'a').write_bytes(b'x')
        text = ALL + '''struct Two { a: File, n: i64, b: File }
fn end(move file: File) { }
fn both() -> Two { return Two(a: open("a".bytes), n: 1, b: create("b".bytes)) }
fn early(n: i64) -> bool { let file = open("a".bytes) if n > 0 { return is_open(file) } return false }
fn main() {
    let mut good = 0
    let mut last = open("a".bytes)
    let mut i = 0
    while i < 100 {
        let file = open("a".bytes)
        if is_open(file) { good = good + 1 }
        last = open("a".bytes)
        if is_open(last) { good = good + 1 }
        let mut two = both()
        if is_open(two.a) && is_open(two.b) { good = good + 1 }
        two.a = open("a".bytes)
        two = both()
        if is_open(two.a) && is_open(two.b) { good = good + 1 }
        if is_open(open("a".bytes)) { good = good + 1 }
        open("a".bytes)
        if early(1) { good = good + 1 }
        end(move file)
        i = i + 1
    }
    print(good)
}
'''
        self.limited(text, 20, b'600\n')

    def test_a_case_closes_its_file(self):
        (self.folder / 'a').write_bytes(b'xy')
        text = ALL + '''enum Source { file(from: File, name: str), bytes(all: [u8]), nothing }
fn find(name: str) -> Source {
    let from = open(name.bytes)
    if is_open(from) { return Source.file(name: name, from: move from) }
    return Source.bytes(all: new [3 of u8(0)])
}
fn size(move source: Source) -> i64 {
    match move source {
        file(from, name) { let mut mine = move from let mut room = [9 of u8(0)] return read(mut mine, mut room, 0) }
        bytes(all) { return all.len }
        nothing { return 0 }
    }
}
fn main() {
    let mut total = 0
    let mut last = Source.nothing
    let mut i = 0
    while i < 100 {
        total = total + size(find("a")) + size(find("gone")) + size(Source.nothing)
        last = find("a")
        match last { file(from, name) { if is_open(from) { total = total + 1 } } else { } }
        match find("a") { file(from, name) { if is_open(from) { total = total + 1 } } else { } }
        let once = find("a")
        match move once { else { } }
        i = i + 1
    }
    print(total)
}
'''
        self.limited(text, 20, b'700\n')

    def test_too_many_files(self):
        (self.folder / 'a').write_bytes(b'x')
        text = ALL + '''fn more(n: i64) {
    let file = open("a".bytes)
    if is_open(file) { more(n + 1) } else { print(problem(file)) print(n > 5) }
}
fn main() { more(0) print(is_open(open("a".bytes))) }
'''
        self.limited(text, 20, b'too many open files\ntrue\ntrue\n')

    def test_a_file_never_takes_the_place_of_standard_input(self):
        (self.folder / 'a').write_bytes(b'secret')
        text = main('let mut b = [9 of u8(0)] let mut file = open("a".bytes) print(read(mut file, mut b, 0)) let mut from = input()\n read(mut from, mut b, 0)')
        self.each(text, 'build')
        done = subprocess.run([str(self.folder / 'build/t')], cwd=self.folder, capture_output=True, preexec_fn=lambda: os.close(0))
        self.assertEqual((done.returncode, done.stdout, done.stderr), (1, b'6\n', b'cannot read: Bad file descriptor at 4:2\n'))

    def test_standard_output_stays_open(self):
        self.assertEqual(self.everywhere(ALL + 'fn end(move f: File) { } fn main() { end(output()) end(open("gone".bytes)) print(1) }'), (0, b'1\n', ''))


class Effects(Case):
    def test_only_opening_reaches_outside(self):
        text = ALL + '''pub fn get(path: [u8]) -> File { return open(path) }
pub fn make(path: [u8]) -> File { return create(path) }
@deny(io, alloc, free, copy, arithmetic, recursion)
pub fn why(f: File) -> str { return problem(f) }
@deny(io, alloc, free, copy, arithmetic, recursion)
pub fn good(f: File) -> bool { return is_open(f) }
'''
        self.assertEqual(self.each(text, 'effects', '--public')[1].decode(), 'get: io\nmake: io\nwhy: none\ngood: none\n')
        found = self.each(text + 'fn main() { }', 'effects')[1].decode()
        self.assertIn('open at 2:41', found)
        self.assertIn('create at 3:42', found)
        for call, note in ('open', 'main opens a file'), ('create', 'main creates a file'):
            self.assertIn(note, self.each(ALL + f'@deny(io) fn main() {{ {call}("a".bytes) }}', 'check')[2])

    def test_every_view_is_the_same(self):
        for words in ('emit-ir',), ('emit-c',), ('effects',), ('emit-c', '--keep-checks'):
            self.assertEqual(self.each(CAT, *words)[0], 0)
        # Files of several names, so that positions name one.
        (self.folder / 'b.mend').write_text(ALL + 'pub fn save(move f: File) { let mut g = move f write(mut g, "x".bytes, 0, 2) }')
        text = 'import save from "b.mend" import create from system fn main() { save(create("a".bytes)) }'
        self.assertEqual(self.everywhere(text), (101, b'', 'trap: index out of range at b.mend:2:48\n'))
        self.assertEqual(self.each(text, 'emit-c')[0], 0)


if __name__ == '__main__':
    unittest.main()
