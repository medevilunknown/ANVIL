"""Programs made of several files: every position names the file it is in.

There is no import yet, so these tests put the files together themselves.
"""
import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

from compiler import anvil, checker, effects, emit_c, ir, lowering, parsing, syntax
from compiler.source import Diagnostic, Source, Span
from tests.test_differential import CRATE, build_rust, python_check
from tests.test_conformance import interpret, native

# The first file has letters of several bytes, and no line break at its end. A file can also be empty.
MAIN = '// héé\nfn main() {\n    print("é") print(half(9)) print(pick([1, 2], 1))\n}'
HALF = '\n// ü\nfn half(n: i64) -> i64 {\n    return n / 2\n}\n'
PICK = 'fn pick(a: [2 of i64], at: i64) -> i64 { return a[at] }'


def join(*files):
    """Files are pairs of a name and a text."""
    (name, text), *others = files
    source = Source(name, text.encode())
    for name, text in others:
        source.add(name, text.encode())
    return source


def program(*files):
    return checker.check(parsing.parse(join(*files)))


def usual(main=MAIN, half=HALF, pick=PICK):
    return ('main.mend', main), ('empty.mend', ''), ('lib/half.mend', half), ('pick.mend', pick)


class Positions(unittest.TestCase):
    def test_every_character_of_every_file(self):
        files = usual()
        source, start = join(*files), 0
        for n, (name, text) in enumerate(files):
            alone = Source(name, text.encode())
            for at in range(len(text) + 1):
                line, column = alone.position(at)
                self.assertEqual(source.position(start + at), (line, column))
                self.assertEqual(source.at(start + at), f'{name}:{line}:{column}' if n else f'{line}:{column}')
            start += len(text) + 1

    def test_one_file_is_described_as_before(self):
        source = Source('a.mend', b'fn main() {\n  x\n}')
        self.assertEqual(source.place(source_span(source, 'x')), {'line': 2, 'column': 3, 'span': [14, 15]})
        self.assertEqual(source.parts(), {})

    def test_errors_and_notes_name_their_file(self):
        files = usual(half=HALF + 'fn pick() {}\nfn other() { print(1 + true) }')
        with self.assertRaises(Diagnostic) as caught:
            program(*files)
        shown = caught.exception.render()
        self.assertIn('lib/half.mend:7:24: error[E0300]', shown)
        self.assertIn('  7 | fn other() { print(1 + true) }', shown)
        found = caught.exception.to_json()
        self.assertEqual(found['file'], 'main.mend')
        twice = next(error for error in found['errors'] if error['code'] == 'E0203')
        self.assertEqual((twice['file'], twice['line'], twice['column']), ('pick.mend', 1, 4))
        self.assertEqual([(note['file'], note['line']) for note in twice['notes']], [('lib/half.mend', 6)])
        # Spans count the bytes of the file that is named.
        begin, end = twice['notes'][0]['span']
        self.assertEqual(files[2][1].encode()[begin:end], b'pick')

    def test_errors_in_the_first_file_have_no_file_of_their_own(self):
        with self.assertRaises(Diagnostic) as caught:
            program(*usual(main='fn main() { half(true) }'))
        error, = caught.exception.to_json()['errors']
        self.assertNotIn('file', error)

    def test_every_kind_of_error_before_the_checker(self):
        for half, place in (('fn half( {', '1:10'), ('\n"abc', '2:1'), ('fn a() { print(1.) }', '1:18'), ('é', '1:1'),
                            ('fn a() { print("\\u12', '1:17'), ('fn a() { print("\\', '1:17'), ('fn a() {', '1:9')):
            with self.subTest(half), self.assertRaises(Diagnostic) as caught:
                program(*usual(half=half))
            self.assertEqual(str(caught.exception).split(': ')[0], f'lib/half.mend:{place}')

    def test_a_file_that_is_not_utf8(self):
        source = Source('main.mend', MAIN.encode())
        with self.assertRaises(Diagnostic) as caught:
            source.add('bad.mend', b'fn\n a\xff')
        self.assertTrue(caught.exception.render().startswith('bad.mend:2:3: error[E0004]'))


def source_span(source, word):
    at = source.text.index(word)
    return Span(at, at + len(word))


class Programs(unittest.TestCase):
    def both(self, checked, *options):
        result = native(checked, ['-O2', *options])
        self.assertEqual(interpret(checked), result)
        return result

    def test_runs(self):
        self.assertEqual(self.both(program(*usual())), ('é\n4\n2\n'.encode(), 0, ''))

    def test_traps_name_the_file(self):
        for changed, place in (
                ({'pick': PICK.replace('a[at]', 'a[at + 1]')}, 'index out of range at pick.mend:1:49'),
                ({'half': HALF.replace('/ 2', '/ (n - 9)')}, 'division by zero at lib/half.mend:4:12'),
                ({'main': MAIN.replace(', 1)', ', 2)')}, 'index out of range at pick.mend:1:49'),
                ({'main': MAIN.replace('half(9)', '9 % (half(9) - 4)')}, 'division by zero at 3:22'),
                ({'half': HALF.replace('n / 2', '1 + half(n)')}, 'too many nested calls at lib/half.mend:4:16')):
            with self.subTest(place):
                result = native(program(*usual(**changed)), ['-O2'])
                self.assertEqual(result[1:], (101, f'trap: {place}'))
                if 'nested' not in place:
                    self.assertEqual(interpret(program(*usual(**changed))), result)

    def test_a_name_cannot_end_the_text_of_c(self):
        for name in ('a"b.mend', 'a\\n%s.mend', 'é??/.mend', '12.mend'):
            with self.subTest(name):
                checked = program(('main.mend', 'fn main() { f(0) }'), (name, 'fn f(n: i64) { print(1 / n) }'))
                self.assertEqual(self.both(checked)[2], f'trap: division by zero at {name}:1:22')

    def test_the_c_of_one_file_has_no_list_of_files(self):
        def code(checked):
            return emit_c.emit(lowering.lower(checked))
        self.assertNotIn('anvil_file', code(program(('main.mend', '\n'.join((MAIN, HALF, PICK))))))
        self.assertIn('anvil_file', code(program(*usual())))
        # Nothing can trap, so nothing needs the names.
        self.assertNotIn('anvil_file', code(program(('a.mend', 'fn main() { f() }'), ('b.mend', 'fn f() { print(1) }'))))

    def test_effects_and_ir_name_the_file(self):
        module = anvil.to_module(program(*usual()))
        self.assertIn('/ at lib/half.mend:4:12', effects.to_text(module))
        self.assertIn('; lib/half.mend:4:12 effects: trap', ir.to_text(module))
        parts = ir.to_json(module)['files']
        self.assertEqual([part['name'] for part in parts], ['main.mend', 'empty.mend', 'lib/half.mend', 'pick.mend'])
        whole = '\n'.join(text for _, text in usual()).encode()
        self.assertTrue(whole[parts[3]['start']:].startswith(b'fn pick'))

    def test_a_broken_contract_leads_through_files(self):
        files = usual(half=HALF.replace('fn half', '@deny(io)\nfn half').replace('return', 'print(pick([1, 2], 0)) return'))
        with self.assertRaises(Diagnostic) as caught:
            anvil.to_module(program(*files))
        self.assertIn('lib/half.mend:', caught.exception.render())
        checked = program(*files)
        graph = effects.to_graph(*anvil.unchecked(checked))
        self.assertEqual(graph['file'], 'main.mend')
        main, half, pick = graph['functions']
        self.assertNotIn('file', main)
        self.assertEqual((half['file'], half['line'], pick['file']), ('lib/half.mend', 4, 'pick.mend'))
        self.assertEqual(files[2][1].encode()[slice(*half['body'])][:9], b'@deny(io)')


class ForeignFunctions(unittest.TestCase):
    FILES = (('main.mend', 'fn main() { print(twice(4)) }'),
             ('lib/c.mend', '// one\n@assume(no io)\nextern "two.h" fn two(n: i64) -> i64\nfn twice(n: i64) -> i64 { return two(n) }'))

    def test_c_errors_and_claims_name_the_file(self):
        module = lowering.lower(program(*self.FILES))
        self.assertIn('#line 3 "lib/c.mend"', emit_c.emit(module))
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            (folder / 'two.h').write_text('#include <stdint.h>\n#include <stdio.h>\nstatic int64_t two(int64_t n) { puts("x"); return 2 * n; }\n')
            (folder / 'p.c').write_text(emit_c.emit(module, test_claims=True))
            subprocess.run([os.environ.get('CC', 'cc'), '-std=c11', '-Wall', '-Werror', '-o', str(folder / 'p'), str(folder / 'p.c')], check=True)
            done = subprocess.run([str(folder / 'p')], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        self.assertEqual(done.returncode, 101)
        self.assertRegex(done.stderr.decode(), r'assumes no io at lib/c\.mend:4:34')


def described(stage, files):
    """What the Python compiler says about a program of these files."""
    try:
        source = join(*files)
        tree = parsing.parse(source)
        if stage == '--check':
            return python_check(source)
        if not stage:
            return syntax.to_json(tree)
        checked = checker.check(tree)
        if stage == '--graph':
            return effects.to_graph(*anvil.unchecked(checked))
        module = anvil.to_module(checked)
        return {'--ir': ir.to_json, '--effects': effects.to_json,
                '--c': lambda module: {'schema': 'anvil-c/0', 'code': emit_c.emit(module)}}[stage](module)
    except Diagnostic as error:
        return error.to_json()


@unittest.skipUnless(shutil.which('cargo'), 'cargo is not installed')
class Rust(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        build_rust()

    def test_both_compilers_agree(self):
        programs = [
            usual(), ForeignFunctions.FILES, usual(pick=PICK.replace('a[at]', 'a[at + 1]')),
            usual(half=HALF + 'fn pick() {}\nfn other() { print(1 + true) let é = 1 }'),
            usual(half=HALF + 'fn pick() {}\nfn other() { print(1 + true) let x = y }'),
            usual(half='@deny(io) fn half(n: i64) -> i64 { print("ü") print(n) return pick([1, 2], n) }'),
            usual(main='fn start() {}'), usual(half='fn half( {'), usual(half='fn a() { print("\\u12'),
            usual(half='fn a() { print("\\'), usual(half='// comment'), usual(main=''), usual(pick='fn pick() {'),
            (('a"b.mend', MAIN), ('é\\??/ü.mend', HALF), ('12 %d.mend', PICK)),
            usual(main='fn main() { let a = [70000 of 1] print(half(a[0])) print(pick([1, 2], 1)) }',
                  half='fn half(n: i64) -> i64 { let a = [70000 of n] return a[n] }')]
        with tempfile.TemporaryDirectory() as tmp:
            for n, files in enumerate(programs):
                folder = Path(tmp) / str(n)
                for name, text in files:
                    (folder / name).parent.mkdir(parents=True, exist_ok=True)
                    (folder / name).write_text(text)
                for stage in ('', '--check', '--ir', '--effects', '--graph', '--c'):
                    with self.subTest(program=n, stage=stage):
                        names = [name for name, _ in files]
                        command = [str(CRATE / 'target/release/anvil-dump'), *[stage][:bool(stage)], '--together', *names]
                        done = subprocess.run(command, cwd=folder, stdout=subprocess.PIPE)
                        self.assertEqual(json.loads(done.stdout), described(stage, files))


if __name__ == '__main__':
    unittest.main()
