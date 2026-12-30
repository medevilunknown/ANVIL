"""Tests with parameters: the values that anvil test chooses, the smaller case it finds, and the test it writes."""
import itertools
import math
import os
import random
import re
import subprocess
import unittest

from compiler import checker, choosing, emit_c, ir, layout, lowering, parsing, testing
from compiler.source import Source
from tests.test_arguments import CC, Case
from tests.test_conformance import STRICT
from tests.test_ownership import SANITIZER, sanitizes

PROPOSAL = '''import expect from system

fn largest(values: [i64]) -> i64 {
    let mut best = 0
    let mut i = 0
    while i < values.len {
        if values[i] > best { best = values[i] }
        i = i + 1
    }
    return best
}

fn contains(values: [i64], wanted: i64) -> bool {
    let mut i = 0
    while i < values.len {
        if values[i] == wanted { return true }
        i = i + 1
    }
    return false
}

@test
fn finds_the_largest() {
    expect(largest([1, 5, 3]) == 5)
}

@test
fn largest_is_inside(values: [i64]) {
    if values.len == 0 { return }
    expect(contains(values, largest(values)))
}
'''
STRUCTS = 'struct Point { x: i64, y: f64 } struct Text { bytes: [u8], used: i64, name: str } struct Both { text: Text, on: bool, at: [2 of Point] }\n'
FIELDS = {'Point': [('x', 'i64'), ('y', 'f64')], 'Text': [('bytes', '[u8]'), ('used', 'i64'), ('name', 'str')],
          'Both': [('text', 'Text'), ('on', 'bool'), ('at', '[2 of Point]')]}
TYPES = {name: [ty for _, ty in fields] for name, fields in FIELDS.items()}
KINDS = ['i64', 'u8', 'f64', 'bool', 'str', '[i64]', '[u8]', '[f64]', '[bool]', '[str]', '[Point]', '[3 of i64]', '[2 of [2 of str]]', '[[2 of u8]]',
         'Point', 'Text', 'Both']


def shows(ty, place, depth=0):
    """Mend that prints every part of a value."""
    if ty in layout.SCALARS:
        # A text can have a line break, so its size comes first.
        return (f'print({place}.bytes.len) ' if ty == 'str' else '') + f'print({place}) '
    if layout.element_of(ty):
        i = f'i{depth}'
        return (f'print({place}.len) let mut {i} = 0 while {i} < {place}.len {{ {shows(layout.element_of(ty), f"{place}[{i}]", depth + 1)}{i} = {i} + 1 }} ')
    return 'if true { ' + '} if true { '.join(shows(inner, f'{place}.{field}', depth) for field, inner in FIELDS[ty]) + '} '


class Values(Case):
    def build(self, text, flags=()):
        module = lowering.lower(checker.check(parsing.parse(Source('t.mend', text.encode())), library=True))
        tests = ir.tests(module)
        module = ir.used(module, tests)
        code = emit_c.emit(module, tests=tests)
        program = str(self.folder / 'program')
        subprocess.run([CC, *STRICT, *flags, '-x', 'c', '-', '-o', program, '-lm'], input=code.encode(), check=True)
        return module, tests, program

    def test_the_program_gets_what_was_chosen_and_the_text_means_the_same(self):
        """Each value goes to the program as bytes, and as Mend in a second test. Both have to print the same."""
        text, again, cases = STRUCTS, '', []
        for number, ty in enumerate(KINDS):
            text += f'@test fn show{number}(before: u8, a: {ty}, after: i64) {{ print(before) {shows(ty, "a")} print(after) }}\n'
            for run in range(6):
                case = [choosing.value(part, TYPES, choosing.Dice(7, ty, run)) for part in ('u8', ty, 'i64')]
                call = ', '.join(choosing.written(part, value, FIELDS, str) for part, value in zip(('u8', ty, 'i64'), case))
                again += f'@test fn again{len(cases)}() {{ show{number}({call}) }}\n'
                cases.append((number, case))
        module, tests, program = self.build(text + again, SANITIZER if sanitizes() else ['-O1'])
        functions = {f.name: f for f in module.functions}
        for at, (number, case) in enumerate(cases):
            with self.subTest(KINDS[number], case=case):
                search = testing.Search(module, functions[f'show{number}'], [program, str(tests.index(f'show{number}'))], 20, 1, None)
                chosen = search.several([case], 20)
                self.assertEqual(chosen[::2], (None, 1), chosen[1])
                self.assertEqual(testing.one([program, str(tests.index(f'again{at}'))], 20), chosen[:2])
        # Many cases in a row do not disturb each other, and each one frees what it was given.
        for number, ty in enumerate(KINDS):
            search = testing.Search(module, functions[f'show{number}'], [program, str(tests.index(f'show{number}'))], 20, 1, None)
            own = [case for n, case in cases if n == number]
            alone = b''.join(search.several([case], 20)[1] for case in own)
            self.assertEqual(search.several(own, 20), (None, alone[-testing.MOST_BYTES:], len(own)), ty)

    def test_values_are_the_same_everywhere(self):
        dice = choosing.Dice(1, 'name', 0)
        self.assertEqual([dice.bits() for _ in range(3)], [13260978561247791936, 9027874434220103527, 13904802568051282719])
        chosen = [choosing.value(ty, TYPES, choosing.Dice(1, 'name', n)) for n, ty in enumerate(['i64', 'f64', 'str', '[i64]', 'Point'])]
        self.assertEqual(repr(chosen), "[6, 9.415, 'A9b \\\\_\\xa0a,B.aZßßß1-9\\t_\\tc90a\\tB _zx\\xa0\\ncéZ', [-10, 1, 5, 9223372036854775806, -19594260848, 9223372036854775807, -236788223, 8], [-3, -7.0]]")

    def test_edges_come_often(self):
        def among(ty, count=1000):
            return [choosing.value(ty, TYPES, choosing.Dice(1, 'edges', n)) for n in range(count)]
        whole, fractions, texts, lists = among('i64'), among('f64'), among('str'), among('[i64]')
        for edge in choosing.WHOLE:
            self.assertIn(edge, whole)
        self.assertLessEqual({-math.inf, math.inf, 0.0, 5e-324}, set(fractions))
        self.assertTrue(any(map(math.isnan, fractions)))
        self.assertGreater(texts.count(''), 50)
        self.assertGreater(lists.count([]), 50)
        self.assertGreater(sum(len(a) == 1 for a in lists), 50)
        self.assertGreater(max(map(len, lists)), 30)
        self.assertTrue(any(len(a) > 3 and len(set(a)) <= 2 for a in lists))
        self.assertTrue(all(choosing.SMALLEST <= n <= choosing.LARGEST for n in whole))
        self.assertEqual({type(n) for n in fractions}, {float})

    def test_making_a_value_smaller_ends(self):
        """Whatever way it goes, it ends, and at the simplest value if every value is accepted."""
        rng = random.Random(3)
        for ty in KINDS:
            for run in range(8):
                value = choosing.value(ty, TYPES, choosing.Dice(run, ty))
                for steps in itertools.count():
                    choices = list(itertools.islice(choosing.smaller(ty, value, TYPES), 40))
                    if not choices:
                        break
                    self.assertFalse(any(choosing.same(choice, value) for choice in choices), (ty, value))
                    value = rng.choice(choices)
                    self.assertLess(steps, 5000, ty)
                self.assertTrue(choosing.same(value, choosing.simplest(ty, TYPES)), (ty, value))


class Searching(Case):
    def outcome(self, text, *words):
        (self.folder / 't.mend').write_text(text)
        done = subprocess.run([*self.python, 'test', *words, 't.mend'], cwd=self.folder, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        return done.returncode, done.stdout.decode(), done.stderr.decode()

    def test_the_example_of_the_proposal(self):
        status, output, errors = self.outcome(PROPOSAL)
        self.assertEqual((status, output, errors), (1, '''\
t.mend  finds_the_largest  passed
t.mend  largest_is_inside  failed
    trap: expectation failed at 30:5

    the smallest case found, from seed 1:

    @test
    fn largest_is_inside_again() {
        largest_is_inside([-1])
    }

1 passed, 1 failed
''', ''))
        # Pasted into the file, the case fails in the same way, whatever the seed.
        pasted = output[output.index('    @test'):output.index('1 passed')]
        status, output, _ = self.outcome(PROPOSAL + pasted, '--runs', '0', '--seed', '9')
        self.assertIn('t.mend  largest_is_inside_again  failed\n    trap: expectation failed at 30:5\n', output)
        # Without the mistake, everything passes.
        status, output, _ = self.outcome(PROPOSAL.replace('= 0\n    let mut i', '= 0 if values.len > 0 { best = values[0] }\n    let mut i') + pasted)
        self.assertEqual((status, output), (0, 't.mend  finds_the_largest        passed\nt.mend  largest_is_inside        passed  1000 runs\n'
                                               't.mend  largest_is_inside_again  passed\n\n3 passed\n'))

    def test_known_mistakes(self):
        """Small functions with a mistake that people make, and the smallest case that shows it."""
        found = {}
        mistakes = {
            'middle': ('a: i64, b: i64', 'if a < 0 || b < a { return } let m = (a + b) / 2 expect(m >= a)', None),
            'absolute': ('n: i64', 'let mut m = n if n < 0 { m = -n } expect(m >= 0)', '-9223372036854775808'),
            'sorted': ('a: [i64]', 'let mut i = 1 while i <= a.len { expect(a[i - 1] <= a[i - 1]) i = i + 2 } if a.len > 2 { expect(a[0] <= a[2]) }', '[0, 0, -1]'),
            'bytes': ('s: str', 'let mut i = 0 while i < s.bytes.len { expect(s.bytes[i] < u8(128)) i = i + 1 }', None),
            'equal': ('x: f64', 'expect(x == x)', '0.0 / 0.0'),
            'sum': ('a: f64, b: f64', 'expect(a + b - b == a)', None),
            'twice': ('a: [i64]', 'if a.len > 1 { expect(a[0] != a[1]) }', '[0, 0]'),
            'same': ('a: i64, b: i64', 'if a > 100 { expect(a != b) }', '101, 101'),
            'last': ('a: [u8]', 'expect(a[a.len - 1] >= u8(0))', 'new [0 of u8(0)]'),
            'both': ('a: bool, b: bool', 'expect(!(a && b))', 'true, true'),
            'field': ('p: Point', 'expect(p.x < 100)', 'Point(x: 100, y: 0.0)'),
            'owner': ('t: Text', 'expect(t.used <= t.bytes.len)', 'Text(bytes: new [0 of u8(0)], used: 1, name: "")'),
        }
        text = 'import expect from system\n' + STRUCTS + ''.join(f'@test fn {name}({params}) {{ {body} }}\n' for name, (params, body, _) in mistakes.items())
        status, output, errors = self.outcome(text)
        self.assertEqual((status, errors), (1, ''))
        self.assertIn(f'\n0 passed, {len(mistakes)} failed\n', output)
        for name, (_, _, expected) in mistakes.items():
            found[name] = re.search(rf'fn {name}_again\(\) {{\n +{name}\((.*)\)\n', output)[1]
            if expected:
                self.assertEqual(found[name], expected, name)
        self.assertRegex(found['bytes'], r'^"([^a]|\\u00a0)"$')
        # Every one of the written tests fails too.
        pasted = ''.join(f'@test fn {name}_again() {{ {name}({call}) }}\n' for name, call in found.items())
        status, output, _ = self.outcome(text + pasted, '--runs', '0')
        self.assertIn(f'\n{len(mistakes)} passed, {len(mistakes)} failed\n', output)

    def test_seed_and_runs(self):
        text = 'import expect from system\n@test fn rare(n: i64) { expect(n != 7) }\n@test fn print_all(n: i64) { print(n) expect(n < 0) }\n'
        first = self.outcome(text)
        self.assertEqual(self.outcome(text), first)
        self.assertEqual(self.outcome(text, '--seed', '1', '--runs', '1000'), first)
        self.assertIn('rare(7)', first[1])
        # Only the output of the last case is shown.
        self.assertIn('print_all  failed\n    0\n    trap: expected 0 < 0 at', first[1])
        self.assertIn('from seed 5:', self.outcome(text, '--seed', '5')[1])
        fine = '@test fn fine(n: i64) { }\n'
        self.assertEqual(self.outcome(fine, '--runs', '1')[1], 't.mend  fine  passed  1 run\n\n1 passed\n')
        # Another test in the file does not change the values.
        self.assertIn('rare(7)', self.outcome(text + fine)[1])

    def test_time(self):
        status, output, _ = self.outcome('@test fn slow(n: i64) { let mut i = 0 while i < 20000000 { i = i + 1 if i == n { print(n) } } }\n'
                                         '@test fn stuck(n: i64) { while n > 5 { } }\n', '--seconds', '1', '--runs', '1000000')
        self.assertEqual(status, 1)
        self.assertRegex(output, r't.mend  slow   passed  \d+ runs, stopped after 1 second\n')
        self.assertRegex(output, r't.mend  stuck  failed\n    not finished after 1 second\n\n    the case, from seed 1:\n\n    @test\n    fn stuck_again\(\) {\n        stuck\(\d+\)\n')

    def test_a_failure_that_depends_on_the_runs_before(self):
        (self.folder / 'count.h').write_text('#include <stdint.h>\nint64_t count(void);\n')
        (self.folder / 'count.c').write_text('#include "count.h"\nint64_t count(void) { static int64_t n; return ++n; }\n')
        status, output, _ = self.outcome('import expect from system\nextern "count.h" fn count() -> i64\n@test fn few(n: i64) { expect(count() < 5) }\n',
                                         '--with', 'count.c')
        self.assertEqual((status, output), (1, 't.mend  few  failed\n    trap: expected 5 < 5 at 3:24\n\n'
                                               '    It failed in run 5 from seed 1, and passed when that run was repeated alone.\n\n0 passed, 1 failed\n'))

    def test_names_of_other_files(self):
        (self.folder / 'p.mend').write_text('pub struct P { x: i64 }\npub struct Q { p: P }\n')
        status, output, _ = self.outcome('import expect from system\nimport P as Place, Q from "p.mend"\n'
                                         'fn a_again() { }\n@test fn a(q: Q) { expect(q.p.x == 0 && false) }\n')
        self.assertIn('fn a_again1() {\n        a(Q(p: Place(x: 0)))\n', output)
        self.assertNotIn('import', output)
        _, output, _ = self.outcome('import expect from system\nimport Q from "p.mend"\n@test fn a(q: Q) { expect(false) }\n')
        self.assertIn('        a(Q(p: P(x: 0)))\n    }\n\n    It needs an import of P from p.mend\n', output)

    def test_a_case_that_is_too_long(self):
        _, output, _ = self.outcome('import expect from system\n@test fn a(q: [3000 of i64]) { expect(q[2999] == 0) }\n',
                                    '--seconds', '1')
        self.assertIn('is too long to write down. The same values come again with --seed 1\n', output)

    def test_large_values_do_not_need_the_stack(self):
        self.assertEqual(self.outcome('@test fn a(q: [4000000 of u8], n: [2 of [100000 of i64]]) { }\n', '--runs', '1')[:2],
                         (0, 't.mend  a  passed  1 run\n\n1 passed\n'))

    def test_both_compilers_write_the_same_c(self):
        text = STRUCTS + ''.join(f'@test fn t{n}(a: {ty}, b: bool, c: {ty}) {{ }}\n' for n, ty in enumerate(KINDS)) + '@test fn plain() { }\n'
        (self.folder / 't.mend').write_text(text)
        results = [subprocess.run([*compiler, 'emit-c', '--tests', 't.mend'], cwd=self.folder, stdout=subprocess.PIPE, check=True).stdout
                   for compiler in self.compilers]
        self.assertEqual(results, results[:1] * len(results))
        subprocess.run([CC, *STRICT, '-x', 'c', '-', '-c', '-o', os.devnull], input=results[0], check=True)

    def test_options_are_only_for_tests(self):
        (self.folder / 't.mend').write_text('fn main() { }\n')
        for option in ('--runs', '--seed'):
            done = subprocess.run([*self.python, 'run', option, '3', 't.mend'], cwd=self.folder, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            self.assertEqual((done.returncode, done.stderr), (1, b'anvil: --runs and --seed are only for test\n'))


if __name__ == '__main__':
    unittest.main()
