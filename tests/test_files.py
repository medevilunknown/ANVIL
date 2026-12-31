"""Programs made of several files: imports, and that every position names the file it is in."""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from compiler import anvil, checker, effects, emit_c, ir, lowering, parsing, syntax
from compiler.source import Diagnostic, Source, Span
from tests.test_differential import CRATE, build_rust, python_check
from tests.test_conformance import interpret, native

# The first file has letters of several bytes, and no line break at its end. A file can also be empty.
MAIN = '// héé\nimport half from "lib/half.mend" import pick from "pick.mend"\nfn main() {\n    print("é") print(half(9)) print(pick([1, 2], 1))\n}'
HALF = '\n// ü\npub fn half(n: i64) -> i64 {\n    return n / 2\n}\n'
PICK = 'pub fn pick(a: [2 of i64], at: i64) -> i64 { return a[at] }'


def join(*files):
    """Files are pairs of a name and a text. None is read from the disk."""
    (name, text), *others = files
    source = Source(name, text.encode())
    for name, text in others:
        source.add(name, text.encode())
    return source


def program(*files):
    return checker.check(parsing.parse(join(*files)))


def usual(main=MAIN, half=HALF, pick=PICK):
    return ('main.mend', main), ('empty.mend', ''), ('lib/half.mend', half), ('pick.mend', pick)


# A name that two files have, one that is private and one that does not exist.
ENUMS = (('main.mend', 'import paint, Hidden, Colr, Color as Paint from "a.mend"\nenum Color { red }\n'
                       'fn main() { paint(Color.red) paint(Paint.blue) match Paint.red { red { } } let h = Hidden.x let c = Colr.y }'),
         ('a.mend', 'pub enum Color { red, green } enum Hidden { x } pub struct S { a: [2 of Hidden] } pub fn f(h: Hidden) { } '
                    'pub fn paint(color: Color) { let Hidden = 1 let a = Hidden }'))


# Two files with an enumeration of the same name, and fields with types of the file they are in.
FIELDS = (('main.mend', 'import Found, find, Point as Place from "a.mend"\nstruct Point { z: bool } enum Other { at(point: Point) }\n'
                        'fn main() { match find(2) { at(place, kind) { print(place.x) match kind { big { print(1) } small(by) { print(by) } } } nothing { print("no") } } '
                        'match Found.at(place: Place(x: 5), kind: find(3)) { else { } } match Other.at(point: Point(z: true)) { at(point) { print(point.z) } } }'),
          ('a.mend', 'pub struct Point { x: i64 } enum Kind { big, small(by: i64) } enum Other { none } pub enum Found { at(place: Point, kind: Kind), nothing } '
                     'pub fn find(n: i64) -> Found { if n > 2 { return Found.nothing } return Found.at(kind: Kind.small(by: n), place: Point(x: n * 2)) }'))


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
        files = usual(half=HALF.replace('pub ', '') + 'fn other() { print(1 + true) }')
        with self.assertRaises(Diagnostic) as caught:
            program(*files)
        shown = caught.exception.render()
        self.assertIn('lib/half.mend:6:24: error[E0300]', shown)
        self.assertIn('  6 | fn other() { print(1 + true) }', shown)
        found = caught.exception.to_json()
        self.assertEqual(found['file'], 'main.mend')
        private, wrong = found['errors']
        self.assertEqual((private['code'], private['line'], private['column'], wrong['file']), ('E0503', 2, 8, 'lib/half.mend'))
        self.assertNotIn('file', private)
        self.assertEqual([(note['file'], note['line']) for note in private['notes']], [('lib/half.mend', 3)])
        # Spans count the bytes of the file that is named.
        begin, end = private['notes'][0]['span']
        self.assertEqual(files[2][1].encode()[begin:end], b'half')

    def test_errors_in_the_first_file_have_no_file_of_their_own(self):
        with self.assertRaises(Diagnostic) as caught:
            program(*usual(main='import half from "lib/half.mend" fn main() { half(true) }'))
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
                ({'pick': PICK.replace('a[at]', 'a[at + 1]')}, 'index out of range at pick.mend:1:53'),
                ({'half': HALF.replace('/ 2', '/ (n - 9)')}, 'division by zero at lib/half.mend:4:12'),
                ({'main': MAIN.replace(', 1)', ', 2)')}, 'index out of range at pick.mend:1:53'),
                ({'main': MAIN.replace('half(9)', '9 % (half(9) - 4)')}, 'division by zero at 4:22'),
                ({'half': HALF.replace('n / 2', '1 + half(n)')}, 'too many nested calls at lib/half.mend:4:16')):
            with self.subTest(place):
                result = native(program(*usual(**changed)), ['-O2'])
                self.assertEqual(result[1:], (101, f'trap: {place}'))
                if 'nested' not in place:
                    self.assertEqual(interpret(program(*usual(**changed))), result)

    def test_a_name_cannot_end_the_text_of_c(self):
        for name in ('a"b.mend', 'a\\n%s.mend', 'é??/.mend', '12.mend'):
            with self.subTest(name):
                checked = program(('main.mend', 'import f from "b.mend" fn main() { f(0) }'), ('b.mend', 'pub fn f(n: i64) { print(1 / n) }'))
                # An import cannot have such a name, so this is a second line of defence.
                files = checked.source.files
                files[1] = files[1]._replace(name=name)
                self.assertEqual(self.both(checked)[2], f'trap: division by zero at {name}:1:26')

    def test_the_c_of_one_file_has_no_list_of_files(self):
        def code(checked):
            return emit_c.emit(lowering.lower(checked))
        self.assertNotIn('anvil_file', code(program(('main.mend', 'fn main() { print(half(9)) }' + HALF))))
        self.assertIn('anvil_file', code(program(*usual())))
        # Nothing can trap, so nothing needs the names.
        self.assertNotIn('anvil_file', code(program(('a.mend', 'import f from "b.mend" fn main() { f() }'), ('b.mend', 'pub fn f() { print(1) }'))))

    def test_effects_and_ir_name_the_file(self):
        module = anvil.to_module(program(*usual()))
        self.assertIn('/ at lib/half.mend:4:12', effects.to_text(module))
        self.assertIn('; lib/half.mend:4:12 effects: trap', ir.to_text(module))
        parts = ir.to_json(module)['files']
        self.assertEqual([part['name'] for part in parts], ['main.mend', 'empty.mend', 'lib/half.mend', 'pick.mend'])
        whole = '\n'.join(text for _, text in usual()).encode()
        self.assertTrue(whole[parts[3]['start']:].startswith(b'pub fn pick'))

    def test_a_broken_contract_leads_through_files(self):
        files = usual(half='import pick from "pick.mend"' + HALF.replace('pub fn half', '@deny(io)\npub fn half').replace('return', 'print(pick([1, 2], 0)) return'))
        with self.assertRaises(Diagnostic) as caught:
            anvil.to_module(program(*files))
        self.assertIn('lib/half.mend:', caught.exception.render())
        checked = program(*files)
        graph = effects.to_graph(*anvil.unchecked(checked))
        self.assertEqual(graph['file'], 'main.mend')
        self.assertEqual([f['name'] for f in graph['functions']], ['main', 'half@2', 'pick@3'])
        self.assertEqual(graph['functions'][0]['calls'][0]['callee'], 'half@2')
        main, half, pick = graph['functions']
        self.assertNotIn('file', main)
        self.assertEqual((half['file'], half['line'], pick['file']), ('lib/half.mend', 4, 'pick.mend'))
        self.assertEqual(files[2][1].encode()[slice(*half['body'])][:9], b'@deny(io)')


class ForeignFunctions(unittest.TestCase):
    FILES = (('main.mend', 'import twice from "lib/c.mend" fn main() { print(twice(4)) }'),
             ('lib/c.mend', '// one\n@assume(no io)\nextern "two.h" fn two(n: i64) -> i64\npub fn twice(n: i64) -> i64 { return two(n) }'))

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
        self.assertRegex(done.stderr.decode(), r'assumes no io at lib/c\.mend:4:38')


class Imports(unittest.TestCase):
    def errors(self, *files):
        with self.assertRaises(Diagnostic) as caught:
            program(*files)
        return [f'{e.code} {e.source.at(e.span.start)} {e.message}' for e in caught.exception.errors]

    def test_enumerations_of_other_files(self):
        self.assertEqual(self.errors(*ENUMS), [
            'E0503 1:15 Hidden is private to a.mend',
            'E0502 1:23 a.mend has no function or type Colr, did you mean Color?',
            'E0300 3:19 expected Color of a.mend, found Color',
            'E0207 3:42 Color of a.mend has no case blue',
            'E0210 3:54 this match of Color of a.mend also needs green, or else',
            'E0504 a.mend:1:73 the public structure S mentions Hidden, which is private',
            'E0504 a.mend:1:95 the public function f mentions Hidden, which is private'])

    def test_fields_of_cases_have_the_types_of_their_file(self):
        self.assertEqual(self.errors(*FIELDS), [
            'E0300 3:187 expected Kind, found Found',
            'E0504 a.mend:1:123 the public enumeration Found mentions Kind, which is private'])
        main, other = FIELDS[0][1].replace('kind: find(3)', 'kind: Kind.big').replace('import ', 'import Kind, '), FIELDS[1][1].replace(' enum Kind', ' pub enum Kind')
        self.assertEqual(native(program(('main.mend', main), ('a.mend', other)), ['-O2']), (b'4\n2\ntrue\n', 0, ''))

    def test_a_function_and_a_c_function_can_share_a_name(self):
        checked = program(('main.mend', 'import labs from "a.mend" import twice from "b.mend" fn main() { print(labs(-3)) print(twice(-3)) }'),
                          ('a.mend', 'pub fn labs(n: i64) -> i64 { return n }'),
                          ('b.mend', 'extern "stdlib.h" fn labs(n: i64) -> i64 pub fn twice(n: i64) -> i64 { return 2 * labs(n) }'))
        self.assertEqual(native(checked, ['-O2']), (b'-3\n6\n', 0, ''))

    def test_two_files_can_declare_the_same_c_function(self):
        text = 'extern "stdlib.h" fn labs(n: i64) -> i64 pub fn f(n: i64) -> i64 { return labs(n) }'
        checked = program(('main.mend', 'import f as a from "a.mend" import f as b from "b.mend" fn main() { print(a(-1) + b(-1)) }'),
                          ('a.mend', text), ('b.mend', '@assume(no io) ' + text))
        self.assertEqual(native(checked, ['-O2']), (b'2\n', 0, ''))
        self.assertIn('anvil_c_1_labs', emit_c.emit(anvil.to_module(checked), test_claims=True))

    def test_names_of_built_in_types_and_functions(self):
        # A function can be called bool, as in one file.
        checked = program(('main.mend', 'import bool as str, unit from "a.mend" fn main() { str() unit() }'),
                          ('a.mend', 'pub fn bool() { print(1) } pub fn unit() { print(2) }'))
        self.assertEqual(interpret(checked)[0], b'1\n2\n')
        found = self.errors(('main.mend', 'import S as bool, S as unit, S as u8, f as sqrt from "a.mend" fn main() {}'),
                            ('a.mend', 'pub struct S { a: i64 } pub fn f() {} struct unit { a: i64 } fn i64() {}'))
        self.assertEqual([error.split()[0] for error in found], ['E0203'] * 6)

    def test_a_file_that_is_not_there(self):
        found = self.errors(('main.mend', 'import a, T from "b.mend" fn f(t: T) -> T { return a(t, 1) } fn main() {}'))
        self.assertEqual(found, ['E0500 1:18 cannot read b.mend in the folder of main.mend'])

    def test_a_program_without_a_library(self):
        self.assertEqual(self.errors(('main.mend', 'import a from b fn main() { a() }')),
                         ['E0500 1:15 cannot find b: there is no library, and the folder of main.mend has no packages/b/b.mend'])

    def test_a_library_and_a_program_with_equal_names(self):
        # The path b.mend and the name b are different files.
        files = {('.', 'b.mend'): b'pub fn f() { print(1) }', ('l', 'b.mend'): b'import g from c pub fn f() { g() }',
                 ('l', 'c.mend'): b'pub fn g() { print(2) }'}
        source = Source('main.mend', b'import f from "b.mend" import f as g from b fn main() { f() g() }',
                        lambda folder, name: files.get((str(folder), name)), 'l')
        checked = checker.check(parsing.parse(source))
        self.assertEqual([(file.name, file.path) for file in source.files],
                         [('main.mend', 'main.mend'), ('b.mend', 'b.mend'), ('b', 'l/b.mend'), ('c', 'l/c.mend')])
        self.assertEqual(interpret(checked)[0], b'1\n2\n')

    def test_circles(self):
        def text(*names):
            return ' '.join(f'import f as {name} from "{name}.mend"' for name in names) + ' pub fn f() {}'
        found = self.errors(('m.mend', text('a', 'b') + ' fn main() {}'), ('a.mend', text('c')), ('b.mend', text('c')), ('c.mend', text('a', 'd')), ('d.mend', text('m')))
        self.assertEqual(found, [
            'E0501 c.mend:1:20 files import each other in a circle: a.mend, c.mend, a.mend',
            'E0501 d.mend:1:20 files import each other in a circle: m.mend, a.mend, c.mend, d.mend, m.mend'])

    def test_a_long_chain_of_files(self):
        count = 1500
        files = [(f'f{n}.mend', f'import f as g from "f{n + 1}.mend" pub fn f() -> i64 {{ return g() }}') for n in range(1, count)]
        checked = program(('main.mend', 'import f from "f1.mend" fn main() { print(f()) }'), *files, (f'f{count}.mend', 'pub fn f() -> i64 { return 7 }'))
        self.assertEqual(native(checked, ['-O0']), (b'7\n', 0, ''))

    def test_similar_names(self):
        for wanted, found in (('lenght', 'length'), ('add', None), ('largest', None), ('Colour', 'Color'), ('x', 'y'), ('siz', 'size')):
            with self.subTest(wanted):
                error, = self.errors(('main.mend', f'import {wanted} from "a.mend" fn main() {{}}'),
                                     ('a.mend', 'pub fn length() {} pub fn size() {} pub struct Color { a: i64 } pub fn y() {} fn ad() {} fn largest2() {}'))
                self.assertEqual(error.split('a.mend has ')[1], f'no function or type {wanted}' + (f', did you mean {found}?' if found else ''))


class Packages(unittest.TestCase):
    """More is in tests/conformance, in packages.mend and packages_path.mend."""
    TEXTS = {'l/text.mend': 'import f as g from inner pub fn f() { print(1) }', 'l/inner.mend': 'pub fn f() {}',
             'app/main.mend': 'import f from a import f as g from "deep/x.mend" fn main() { f() g() }', 'app/deep/x.mend': 'import f as g from a pub fn f() { print(4) }',
             'app/packages/a/a.mend': 'import g from "g.mend" import f as t from text import f as h from b pub fn f() { t() g() h() } @test fn a_test() { f() }',
             'app/packages/a/g.mend': 'pub fn g() { print(2) } @test fn g_test() { g() }',
             'app/packages/b/b.mend': 'import g from "g.mend" pub fn f() { g() } @test fn b_test() { f() }', 'app/packages/b/g.mend': 'pub fn g() { print(3) }'}

    def open(self, path, **more):
        texts = {**self.TEXTS, **{name.replace('__', '/') + '.mend': text for name, text in more.items()}}
        self.source = Source(path, texts[path].encode(), lambda folder, name: texts.get(os.path.relpath(Path(folder) / name), '').encode() or None, 'l')
        return checker.check(parsing.parse(self.source), library='packages/' in path)

    def errors(self, path, **more):
        with self.assertRaises(Diagnostic) as caught:
            self.open(path, **more)
        return [f'{e.code} {e.source.at(e.span.start)} {e.message}' for e in caught.exception.errors]

    def test_paths_start_in_the_package(self):
        checked = self.open('app/main.mend')
        self.assertEqual([file.name for file in self.source.files], ['main.mend', 'packages/a/a.mend', 'deep/x.mend', 'packages/a/g.mend',
                                                                     'text', 'packages/b/b.mend', 'inner', 'packages/b/g.mend'])
        self.assertEqual(self.source.files[3].path, 'app/packages/a/g.mend')
        self.assertEqual(interpret(checked)[0], b'1\n2\n3\n4\n')
        self.assertEqual(ir.tests(lowering.lower(checked)), [])

    def test_a_copy_can_be_checked_alone(self):
        """Then the packages that it uses are those around it, and its own tests run."""
        tests = ir.tests(lowering.lower(self.open('app/packages/a/a.mend')))
        self.assertEqual([file.name for file in self.source.files], ['a.mend', 'g.mend', 'text', 'packages/b/b.mend', 'inner', 'packages/b/g.mend'])
        self.assertEqual(tests, ['a_test', 'g_test@1'])
        # Its own name means the file that is open, as in a program.
        self.assertEqual(self.errors('app/packages/a/a.mend', app__packages__b__b='import f as g from a pub fn f() {}'),
                         ['E0501 packages/b/b.mend:1:20 files import each other in a circle: a.mend, packages/b/b.mend, a.mend'])
        self.assertEqual(self.errors('app/packages/a/a.mend', app__packages__a__a='import f as g from a pub fn f() {}'),
                         ['E0501 1:20 a.mend imports itself'])

    def test_packages_next_to_the_program_come_first(self):
        # A program can be in a folder that is called packages.
        self.open('packages/app/main.mend', packages__app__main='import f from a fn main() { f() }', packages__a__a='pub fn f() {}',
                  packages__app__packages__a__a='pub fn f() {}')
        self.assertEqual(self.source.files[1].path, 'packages/app/packages/a/a.mend')

    def test_equal_names(self):
        both = 'is in the library and in packages, give the package another name'
        main = 'import f from inner fn main() { f() }'
        self.assertEqual(self.errors('app/main.mend', app__main=main, app__packages__inner__inner='pub fn f() {}'), [f'E0505 1:15 inner {both}'])
        self.assertEqual(self.errors('app/main.mend', app__main='import stop from system fn main() { stop(u8(1)) }', app__packages__system__system='pub fn stop() {}'),
                         [f'E0505 1:18 system {both}'])
        # The library never means a package, so a name that only it uses is no problem.
        self.open('app/main.mend', app__packages__inner__inner='pub fn f() {}')

    def test_what_is_wrong_in_a_package(self):
        extern = 'extern "math.h" fn floor(x: f64) -> f64 '
        self.assertEqual(self.errors('app/main.mend', app__packages__b__g=extern + 'pub fn g() {}'),
                         ['E0506 packages/b/g.mend:1:20 a package cannot call C, so floor cannot be declared here'])
        self.assertEqual(self.errors('app/main.mend', app__packages__b__b='import g from "h.mend" import h from c pub fn f() {}'),
                         ['E0500 packages/b/b.mend:1:15 cannot read h.mend in the folder of packages/b/b.mend',
                          'E0500 packages/b/b.mend:1:38 cannot find c: the library folder l has no c.mend, and the folder of main.mend has no packages/c/c.mend'])
        self.assertEqual(self.errors('app/main.mend', l__text='import f as g from b pub fn f() {}'),
                         ['E0500 text:1:20 cannot find b: the library folder l has no b.mend'])
        path = 'import a package by its name, without quotes. Its other files are its own'
        for name in 'main', 'packages__a__a':
            found = self.errors('app/main.mend', **{'app__' + name: 'import f as g from "packages/b/b.mend" pub fn f() {}'})
            self.assertEqual(found, [f'E0500 {"" if name == "main" else "packages/a/a.mend:"}1:20 {path}'])


def described(stage, path):
    """What the Python compiler says about a program on disk."""
    try:
        if stage == '--check':
            return python_check(path)
        tree = parsing.parse(Source.open(path))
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
            usual(half=HALF + 'fn pick() {}\nfn pick() { print(1 + true) let x = y }'),
            usual(half='import pick from "pick.mend" @deny(io) pub fn half(n: i64) -> i64 { print("ü") print(n) return pick([1, 2], n) }'),
            usual(main='import half from "lib/half.mend" fn start() {}'), usual(half='pub fn half( {'), usual(half='fn a() { print("\\u12'),
            usual(half='fn a() { print("\\'), usual(half='// comment'), usual(main=''), usual(pick='fn pick() {'), usual(pick=''),
            usual(main=MAIN.replace('half(9)', 'half([70000 of 1][0])'), half='pub fn half(n: i64) -> i64 { let a = [70000 of n] return a[n] }'),
            usual(half='import main from "main.mend" import half from "lib/half.mend" import a as half, pick as b, b as c, b from "pick.mend" pub fn haft() {}'),
            usual(half='@deny(recursion, alloc) pub fn half(n: i64) -> i64 { return pick(n) } fn pick(n: i64) -> i64 { let a = new [n of 1] return half(n) + a[0] }'),
            usual(half='extern "a.h" fn f() @deny(io) pub fn half(n: i64) -> i64 { f() return n } struct S { a: [2 of S] } pub struct T { s: S }'),
            FIELDS, [(FIELDS[0][0], FIELDS[0][1].replace('kind: find(3)', 'kind: Kind.big').replace('import ', 'import Kind, ')), ('a.mend', FIELDS[1][1].replace(' enum Kind', ' pub enum Kind'))],
            ENUMS, [ENUMS[0], ('a.mend', ENUMS[1][1].replace(' enum H', ' pub enum H'))],
            [(name[4:], text) for name, text in Packages.TEXTS.items() if name.startswith('app/') and name != 'app/main.mend'][::-1],
            *([(name[4:], text.replace('from text', 'from b')) for name, text in Packages.TEXTS.items() if name.startswith('app/')][n:] + more
              for n in (0, 2) for more in ([], [('packages/a/packages/b/b.mend', 'import f as g from a pub fn f() {}')], [('packages/b/g.mend', 'extern "math.h" fn g()')]))]
        jobs = []
        with tempfile.TemporaryDirectory() as tmp, ThreadPoolExecutor(4) as pool:
            for n, files in enumerate(programs):
                folder = Path(tmp) / str(n)
                for name, text in files:
                    (folder / name).parent.mkdir(parents=True, exist_ok=True)
                    (folder / name).write_text(text, encoding='utf8')
            paths = [Path(tmp) / str(n) / files[0][0] for n, files in enumerate(programs)]
            for stage in ('', '--check', '--ir', '--effects', '--graph', '--c'):
                command = [str(CRATE / 'target/release/anvil-dump'), *[stage][:bool(stage)], *map(str, paths)]
                jobs.append((stage, pool.submit(subprocess.run, command, stdout=subprocess.PIPE)))
            for stage, job in jobs:
                for n, line in enumerate(job.result().stdout.decode().splitlines()):
                    with self.subTest(program=n, stage=stage):
                        self.assertEqual(json.loads(line), described(stage, paths[n]))
                self.assertEqual(n + 1, len(programs))

    def test_where_the_library_is(self):
        """In lib next to the compiler, for a script and for an executable, unless --library says something else."""
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp).resolve()
            shutil.copytree(CRATE.parent.parent / 'compiler', tmp / 'compiler')
            (tmp / 'bin').mkdir()
            shutil.copy(CRATE / 'target/release/anvil', tmp / 'bin')
            (tmp / 'program.mend').write_text('import f from b fn main() { f() }')
            for command in ([sys.executable, str(tmp / 'compiler/anvil.py')], [str(tmp / 'bin/anvil')]):
                def run(*words):
                    done = subprocess.run([*command, *words, 'program.mend'], cwd=tmp, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                    return done.returncode, done.stdout.decode(), done.stderr.decode()
                with self.subTest(command[-1]):
                    self.assertIn(f'cannot find b: the library folder {tmp}/lib has no b.mend, and the folder of program.mend has no packages/b/b.mend', run('check')[2])
                    for folder, text in ('lib', '1'), ('other', '2'):
                        (tmp / folder).mkdir()
                        (tmp / folder / 'b.mend').write_text(f'pub fn f() {{ print({text}) }}')
                    self.assertEqual(run('run'), (0, '1\n', ''))
                    self.assertEqual(run('run', '--library', 'other'), (0, '2\n', ''))
                    self.assertEqual(run('run', '--library=other'), (0, '2\n', ''))
                    self.assertEqual(run('check', '--library')[0], 2)
                    for folder in 'lib', 'other':
                        shutil.rmtree(tmp / folder)

    def test_a_package_from_every_folder(self):
        """A copy finds the packages around it, however the command names the file."""
        with tempfile.TemporaryDirectory() as tmp:
            for name, text in Packages.TEXTS.items():
                (Path(tmp) / name).parent.mkdir(parents=True, exist_ok=True)
                (Path(tmp) / name).write_text(text)
            main = Path(tmp) / 'app/packages/a/a.mend'
            main.write_text(main.read_text() + ' fn main() { f() }')
            for command in ([sys.executable, str(CRATE.parent.parent / 'compiler/anvil.py')], [str(CRATE / 'target/release/anvil')]):
                for folder, file in (('.', 'app/packages/a/a.mend'), ('app/packages/a', 'a.mend'), ('app/packages/a', './a.mend'), ('app/packages/b', '../a/a.mend'),
                                     ('app/deep', '../packages/b/../a/a.mend'), ('.', str(main))):
                    with self.subTest(command[-1], folder=folder, file=file):
                        done = subprocess.run([*command, 'run', file, '--library', str(Path(tmp) / 'l')], cwd=Path(tmp) / folder, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                        self.assertEqual((done.returncode, done.stdout, done.stderr), (0, b'1\n2\n3\n', b''))

    def test_command_lines(self):
        """Files are found from the folder of the first one, wherever the command runs."""
        rust = str(CRATE / 'target/release/anvil')
        python = str(CRATE.parent.parent / 'compiler/anvil.py')
        with tempfile.TemporaryDirectory() as tmp:
            for name, text in (*usual(), *ForeignFunctions.FILES[1:], ('lib/two.h', ''), ('two.h', 'static long long two(long long n) { return 2 * n; }'),
                               ('c.mend', ForeignFunctions.FILES[0][1]), ('bad.mend', 'import a from "lib/half.mend" fn main() {}'),
                               ('worse.mend', 'import a from "lib/worse.mend" fn main() {}'), ('lib/worse.mend', 'pub fn a() { b() }')):
                (Path(tmp) / 'p' / name).parent.mkdir(parents=True, exist_ok=True)
                (Path(tmp) / 'p' / name).write_text(text, encoding='utf8')
            for folder, before in ((Path(tmp), 'p/'), (Path(tmp) / 'p', '')):
                for command in ([sys.executable, python], [rust]):
                    def run(*words):
                        done = subprocess.run([*command, *words], cwd=folder, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                        return done.returncode, done.stdout.decode(), done.stderr.decode()
                    with self.subTest(before=before, command=command[-1]):
                        self.assertEqual(run('run', before + 'main.mend'), (0, 'é\n4\n2\n', ''))
                        self.assertEqual(run('run', before + 'c.mend')[:2], (0, '8\n'))
                        self.assertIn('lib/half.mend has no function or type a', run('check', before + 'bad.mend')[2])
                        # The terminal and an editor can open this path.
                        self.assertTrue(run('check', before + 'worse.mend')[2].startswith(before + 'lib/worse.mend:1:14: error[E0202]'))
                        found = json.loads(run('check', before + 'worse.mend', '--json')[2])
                        self.assertEqual((found['file'], found['errors'][0]['file']), (before + 'worse.mend', before + 'lib/worse.mend'))


if __name__ == '__main__':
    unittest.main()
