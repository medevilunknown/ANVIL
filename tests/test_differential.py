"""Generated programs: interpreter against native code, and Python against Rust.

ANVIL_FUZZ sets the number of native programs, default 16.
"""
import json
import os
import random
import shutil
import subprocess
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from compiler import anvil, checker, emit_c, ir, layout, parsing, syntax
from compiler.source import Diagnostic, Source
from tests import generate, test_ranges
from tests.test_conformance import CORPUS, frontend, interpret, load, native

CRATE = Path(__file__).resolve().parent.parent / 'crates/anvil'


class Differential(unittest.TestCase):
    def test_interpreter_matches_native(self):
        texts = [generate.program(seed) for seed in range(int(os.environ.get('ANVIL_FUZZ', 16)))]

        def compiled(text):
            return native(frontend(Source('fuzz.mend', text.encode())), ['-O2'])

        with ThreadPoolExecutor(4) as pool:
            results = list(pool.map(compiled, texts))
        for seed, (text, result) in enumerate(zip(texts, results)):
            with self.subTest(seed=seed):
                self.assertEqual(interpret(frontend(Source('fuzz.mend', text.encode()))), result, text)

    def test_generator_covers_traps_and_normal_exits(self):
        statuses = [interpret(frontend(Source('f', generate.program(seed).encode())))[1] for seed in range(60)]
        self.assertGreater(statuses.count(0), 10)
        self.assertGreater(statuses.count(101), 10)


def python_syntax(path):
    try:
        return syntax.to_json(parsing.parse(load(path)))
    except Diagnostic as error:
        return error.to_json()


def python_check(path):
    """The errors, or the type of every expression and the binding behind every use."""
    source = types = uses = None

    def visit(node):
        if isinstance(node, (list, tuple)):
            for item in node:
                visit(item)
        elif isinstance(node, syntax.Node):
            if getattr(node, 'ty', None):
                types.append([*source.byte_span(node.span), node.ty.replace(layout.ENUM, '')])
            # State in State.start is no variable.
            if isinstance(node, (syntax.Name, syntax.Assign)) and node.binding:
                span = node.name_span if isinstance(node, syntax.Assign) else node.span
                uses.append([*source.byte_span(span), *source.byte_span(node.binding.span)])
            for key, value in vars(node).items():
                if not isinstance(value, (syntax.Type, syntax.ArrayType)) and key not in ('span', 'name_span', 'binding'):
                    visit(value)

    try:
        source, types, uses = load(path), [], []
        visit(checker.check(parsing.parse(source)).functions)
        return {'schema': 'anvil-types/0', 'types': sorted(types), 'uses': sorted(uses)}
    except Diagnostic as error:
        return error.to_json()


def python_ir(path, emit=ir.to_json):
    try:
        return emit(anvil.to_module(checker.check(parsing.parse(load(path)))))
    except Diagnostic as error:
        return error.to_json()


def python_c(path):
    return python_ir(path, lambda module: {'schema': 'anvil-c/0', 'code': emit_c.emit(module)})


# Where an array made with new is freed. Every path has another set of them.
OWNED = (
    'let c = new [n of a[0]] let d = new [c[0], a[1]] print(d[1]) print((new [n of "x"])[0]) print(made(n)[0] + sum(new a))',
    'while sum(made(n)) > n && sum(new a) > 1 || t(made(n)) { let c = made(1) if t(made(2)) { return } } print(made(3).len)',
    'let c = made(n) if n > 1 { keep(move c) } print(n)',
    'let c = made(n) let d = made(n) if n > 1 { keep(move c) } else if n > 2 { keep(move d) return } else { keep(move d) } print(n)',
    'let c = made(n) if n > 1 { keep(move c) return } keep(move c)',
    'let c = made(n) if n > 1 { return } else { keep(move c) return }',
    'let mut c = made(n) let mut d = move c c = move d d = new c c = new d if n > 1 { c = move d } change(mut c)',
    'let mut c = made(n) while n > 1 { let d = move c c = made(sum(d)) if n > 2 { c = new [1 of 2] } let e = 1 }',
    'let c = made(n) while sum(c) > 1 { if n > 1 { keep(move c) return } }',
    'let p = new [2 of P(a: 1, b: true)] let q = new [p[0], P(b: false, a: 2)] let r = new [2 of [2 of q[1]]] print(r[1][0].a)',
    'let mut c = new [n of 1] c[keep(made(1))] = keep(made(2)) + sum([1, 2]) let i = c[sum(made(0))] print(c.len + (new [1, 2]).len)',
    'keep(back(made(1))) let c = back(new a) made(2) keep(back(back(move c))) if t(new c2()) { print(1) } else { print(2) }',
    # The same inside structures.
    'let t = text(n) let u = move t if n > 1 { eat(move u) } else if n > 2 { return } print(n)',
    'let mut t = text(n) t.a = made(2) t.a = new t.a t.a[t.n] = t.a[0] + sum(t.a) t = text(3) t = same(move t) grow(mut t) change(mut t.a) print(t.a.len)',
    'let c = made(n) let mut d = D(b: new [n of true], t: T(n: 1, a: move c), p: P(a: 1, b: true)) d.t = text(1) d.t.a = made(3) grow(mut d.t) d.p = P(a: 2, b: d.b[0]) let e = move d',
    'let t = text(1) let d = D(t: move t, p: P(a: 1, b: true), b: new [1 of true]) print(d.t.a[0]) let mut e = D(t: text(2), p: d.p, b: new d.b) e = D(t: text(e.t.n), p: e.p, b: new e.b) e = move d',
    'print(text(1).a[0] + eat(text(2)) + eat(same(same(text(3)))) + sum(text(4).a)) while text(1).n > n || text(2).n > n { text(5) if n > 3 { return } } same(text(1))',
    'let mut t = text(n) while n > 1 { let u = move t t = text(2) if u.n > 1 { t = move u } else { t.a = new u.a } } print(eat(move t))',
)


def owned(body):
    return ('struct T { a: [i64], n: i64 } struct D { b: [bool], t: T, p: P } fn text(n: i64) -> T { return T(n: n, a: new [n of n]) } '
            'fn eat(move t: T) -> i64 { return t.n } fn same(move t: T) -> T { return t } '
            'fn grow(mut t: T) { t.a = new [t.n of 1] if t.n > 3 { t = text(3) } } '
            'struct P { a: i64, b: bool } fn made(n: i64) -> [i64] { return new [n of 1] } fn sum(a: [i64]) -> i64 { return a[0] } '
            'fn t(a: [i64]) -> bool { return a[0] > 1 } fn keep(move a: [i64]) -> i64 { return a[0] } fn back(move a: [i64]) -> [i64] { return a } '
            'fn change(mut a: [i64]) { a[0] = 2 } fn c2() -> [2 of i64] { return [1, 2] } '
            f'fn f(a: [i64], n: i64) {{ {body} }} fn main() {{ f([1, 2], 1) }}').encode()


def corpus():
    return sorted(CORPUS.rglob('*.mend')) + sorted(Path('examples').glob('*.mend'))


def build_rust():
    """On macOS cargo replaces the finished program on every build, even if nothing changed.

    tests.parallel builds it once, because a test must not lose it to the build of another test.
    """
    if 'ANVIL_RUST_IS_BUILT' not in os.environ:
        subprocess.run(['cargo', 'build', '--release', '--quiet', '--offline'], cwd=CRATE, check=True)


@unittest.skipUnless(shutil.which('cargo'), 'cargo is not installed')
class RustParity(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        build_rust()

    def compare(self, extra, python, *flags):
        """Give both implementations the corpus and extra sources. Returns the agreed results."""
        with tempfile.TemporaryDirectory() as tmp:
            paths = corpus()
            for name, data in extra.items():
                paths.append(Path(tmp) / f'{name}.mend')
                paths[-1].write_bytes(data)
            done = subprocess.run([str(CRATE / 'target/release/anvil-dump'), '--library', str(CORPUS / 'library'), *flags, *map(str, paths)],
                                  stdout=subprocess.PIPE, check=False)
            self.assertIn(done.returncode, (0, 1))
            lines = done.stdout.decode().splitlines()
            self.assertEqual(len(lines), len(paths))
            results = []
            for path, line in zip(paths, lines):
                results.append(python(path))
                with self.subTest(path.name):
                    self.assertEqual(json.loads(line), results[-1], path.read_bytes()[:2000])
            return results

    def test_same_trees_and_diagnostics(self):
        extra = {'invalid_utf8': b'fn main() {\n\xff', 'bom': b'\xef\xbb\xbffn main() {}',
                 'crlf': b'fn main() {\r\n  print("a")\r\n}', 'nothing': b''}
        deep = [('parens', '(', '1', ')'), ('nots', '!', 'true', ''), ('sum', '', '1', ' + 1'),
                ('calls', 'f(', '1', ')'), ('lists', '[', '1', ']'), ('fills', '[2 of ', '1', ']'),
                ('indexes', 'a[', '1', ']'), ('chain', '', 'a', '[0]'), ('fields', '', 'a', '.len'),
                ('makes', 'S(x: ', '1', ')'), ('news', 'new ', 'a', ''), ('new_fills', 'new [1 of ', '1', ']'), ('moves', 'f(move ', 'a', ')')]
        for name, before, middle, after in deep:
            for n in (126, 127, 128, 129, 5000):
                extra[f'{name}{n}'] = f'fn main() {{ print({before * n}{middle}{after * n}) }}'.encode()
        for n in range(124, 130):
            # A long chain is deep without nesting, so these reach the tree depth checks.
            chain = '1' + ' + 1' * n
            extra[f'notchain{n}'] = f'fn main() {{ print(!({chain} > 1)) }}'.encode()
            extra[f'callchain{n}'] = f'fn main() {{ print(f({chain})) }}'.encode()
            extra[f'listchain{n}'] = f'fn main() {{ print([1, {chain}]) }}'.encode()
            extra[f'makechain{n}'] = f'fn main() {{ print(S(x: 1, y: {chain})) }}'.encode()
            extra[f'newchain{n}'] = f'fn main() {{ print(new [{chain} of {chain}]) }}'.encode()
            extra[f'fillchain{n}'] = f'fn main() {{ print([2 of {chain}]) }}'.encode()
            extra[f'indexchain{n}'] = f'fn main() {{ print(a[{chain}]) a[{chain}] = {chain} }}'.encode()
        for n in (126, 127, 128, 5000):
            extra[f'types{n}'] = ('fn main() { let a: ' + '[1 of ' * n + 'i64' + ']' * n + ' = 1 }').encode()
            extra[f'blocks{n}'] = ('fn main() {' + 'if true {' * n + '}' * n + '}').encode()
            extra[f'elseif{n}'] = ('fn main() { if true {} ' + 'else if true {} ' * n + '}').encode()
        for n, text in enumerate(('move', 'move 1', 'move move a', 'move a.b[1]', 'move a[move a]', 'move (a)', 'move f()', 'move a + 1', 'mut move a',
                                  'move mut a', 'new', 'new 1 + 2', 'new new a', 'new move a', 'new [a of 1] + 1', 'new [1, 2][0]', 'new (a)', 'new [of 1]',
                                  'new [n + 1 of 2 of 3]', 'new [mut a of 1]', 'new -a', 'new [move a of 1]', 'new [1 of move a]', 'new a.b[1]')):
            # Each where only some places allow it.
            extra[f'owned{n}'] = (f'fn f(move a: [i64], move b: i64) -> [i64] {{ let c = {text} c = {text} a[{text}] = {text} f({text}) '
                                  f'print({text}) if {text} {{ return {text} }} }}').encode()
            extra[f'owned_let{n}'] = f'fn main() {{ let c = {text} }}'.encode()
            extra[f'owned_argument{n}'] = f'fn main() {{ f({text}, 1) }}'.encode()
            extra[f'owned_field{n}'] = f'fn main() {{ S(x: 1, y: {text}) print(S(x: {text})) }}'.encode()
            extra[f'owned_return{n}'] = f'fn main() {{ return {text} }}'.encode()
        for n, text in enumerate(('import', 'import a', 'import a from', 'import from "x.mend"', 'import from from "x.mend"', 'import a, from "x.mend"', 'import a, b "x.mend"',
                                  'import a as from "x.mend"', 'import a as b from x', 'import a from from', 'import a, b as c from x import d from x', 'import a from x.mend', 'import a from mut', 'import a from 1', 'import a from i64', 'import as as as from "x.mend"', 'import a as fn from "x.mend"', 'import * from "x.mend"',
                                  'import a from "x"', 'import a from "../x.mend"', 'import a from "/x.mend"', 'import a from "x\\n.mend"', 'import a from "a//x.mend"',
                                  'import a from ".mend"', 'import a from ""', 'import a from "x.mend" import b from "x.mend"', 'fn f() {} import a from "x.mend"',
                                  'pub', 'pub pub fn f() {}', 'pub fn f() {}', 'pub struct S { a: i64 }', 'pub struct', 'pub extern "a.h" fn f()', 'pub @deny(io) fn f() {}',
                                  '@deny(io) pub fn f() {}', '@deny(io) pub struct S { a: i64 }', '@assume(no io) pub extern "a.h" fn f()', '@deny(io) pub extern "a.h" fn f()',
                                  'pub let a = 1', 'fn pub() {}', 'fn f(import: i64) {}', 'fn from(as: i64) { let from = as }')):
            extra[f'imports{n}'] = f'{text} fn main() {{}}'.encode()
        for n, text in enumerate(('move', 'move move a: i64', 'mut move a: i64', 'move mut a: i64', 'move: i64', 'new: i64', 'move a')):
            extra[f'owned_param{n}'] = f'fn f({text}) {{}} fn move() {{}}'.encode()
        for n, text in enumerate(('a()', 'a(', 'a(b', 'a(b)', 'a(b:', 'a(b: i64', 'a(b: i64,)', 'a(mut b: i64)', 'a(move b: i64)', 'a(b: i64), a', 'a(b: i64)(c: i64)', 'a(b: i64) c')):
            extra[f'case_fields{n}'] = f'enum E {{ {text} }} fn main() {{ }}'.encode()
        for n, text in enumerate(('E.a(b: 1)', 'E.a(1)', 'E.a()', 'E.a(b: 1, 2)', 'E.a(b: 1).c', 'E.a(b: 1)[2]', 'E.a(b: 1)(c: 2)', 'E.a.b(c: 1)', '(E).a(b: 1)', 'E[1].a(b: 1)', 'E().a(b: 1)', 'E.a (b: 1)',
                                  'E.a(b: move c)', 'E.a(b: mut c)', 'E.a(b: E.a(b: 1))', 'new E.a(b: 1)', 'mut E.a(b: 1)', 'move E.a(b: 1)', '-E.a(b: 1)', 'E.a(b: 1', 'E.a(b:', 'E.1(b: 1)', 'E.a(b: 1) + 1')):
            extra[f'case_values{n}'] = f'fn main() {{ let a = {text} }}'.encode()
            extra[f'case_values_print{n}'] = f'fn main() {{ print({text}) f({text}) a = {text} }}'.encode()
            extra[f'case_values_alone{n}'] = f'fn main() {{ {text} }}'.encode()
        for n, text in enumerate(('a()', 'a(', 'a(b', 'a(b,)', 'a(b, c)', 'a(b,, c)', 'a(1)', 'a(b: c)', 'a(mut b)', 'a(b)(c)', 'a(b) c', 'else(b)', 'a.b(c)')):
            extra[f'case_parts{n}'] = f'fn main() {{ match a {{ {text} {{ }} }} }}'.encode()
        for n in (124, 125, 126, 127, 128, 5000):
            extra[f'casenest{n}'] = ('fn main() { let a = ' + 'E.a(b: ' * n + '1' + ')' * n + ' }').encode()
            extra[f'casechain{n}'] = f'fn main() {{ print(E.a(x: 1, y: {" + ".join(["1"] * n)})) }}'.encode()
        pick = random.Random(1)
        # Halfway between two fractions, the smallest and largest ones, and wrong spellings.
        fractions = ['1.00000000000000011102230246251565', '1.00000000000000011102230246251566', '2.4703282292062327e-324',
                     '2.4703282292062328e-324', '2.2250738585072011e-308', '1.7976931348623158e308', '1.7976931348623159e308',
                     '0.' + '0' * 400 + '1', '9' * 400 + '.0', '1.0e99999999999999999999', '0.0e99999999999999999999', '1.0e-99999999999999999999',
                     '1.', '.5', '1.5.2', '1.5e', '1.5e+', '1.5e-', '1.5e+x', '1.5e5x', '1.5E+05', '01.5', '00.0', '1e5', '1.5f',
                     '1_0.5', '1.5_0', '1.5e1.5', '-1.5', '- 1.5', '--1.5', '1.e5', 'a.5', '1.len', '1.5.len', '1.5\u00e9', '1.\u0663']
        fractions += [f'{pick.randrange(10 ** pick.randrange(1, 20))}.{pick.randrange(10 ** pick.randrange(1, 25))}e{pick.randint(-330, 310)}'
                      for _ in range(300)]
        for n, text in enumerate(fractions):
            extra[f'fraction{n}'] = f'fn main() {{ print({text}) }}'.encode()
        for seed in range(400):
            text = generate.program(seed)
            extra[f'valid{seed}'] = text.encode()
            extra[f'damaged{seed}'] = generate.mutate(text, seed).encode()
        results = self.compare(extra, python_syntax)
        self.assertEqual({r['schema'] for r in results}, {'anvil-ast/0', 'anvil-diagnostic/1'})

    def test_same_types_names_and_semantic_errors(self):
        extra = {
            # Which errors are reported, which are consequences, and their order.
            'order1': b'fn f(a: x) {} fn f() {}',
            'order2': b'fn f(a: x, a: y) -> z {} fn main(q: w) {}',
            'order3': b'fn main() { let a: x = b }',
            'order4': b'fn main() { let a = 1 a = b }',
            'order5': b'fn f(a: i64) {} fn main() { f(b, c) }',
            'order6': b'fn f(a: i64, b: bool) {} fn main() { f(true, 1) }',
            'order7': b'fn main() { return 1 print(a) }',
            'order8': b'fn f(a: bool, a: x) -> i64 {} fn main() {}',
            'order9': b'fn main() { print(f() == g()) } fn f() {}',
            'columns': 'fn main() { print("é") let a = "é" let a = 1 }'.encode(),
            'unit': b'fn main() { print(-main()) }',
            'arrays1': b'fn main() { let a = [b, 1, true, f()] let c = [2 of [1]] a[c] = d a[0] = 1 a[0] = 1 }',
            'arrays2': b'fn f(a: [2 of x], b: [2 of [2 of y]]) -> [1 of z] { return a } fn main() { f(1, 2)[true] = 1 }',
            'arrays3': b'fn f(a: [2 of x], b: [2 of [2 of y]]) -> [1 of z] { return a } fn main() { print(f(1, 2)[true]) }',
            'arrays4': b'fn f() {} fn main() { print(f()[0]) print(f().len) print([f()]) print([1].x + [1].len) print([1][1]) }',
            'arrays5': b'fn f(a: [2 of i64]) { a[2] = true a = [1] print(a) print(a == a) print(-a) if a { return a } }',
            'arrays6': b'fn main() { let a = [16777216 of [2 of "a"]] let b = [[a], [1]] b[0][0] = 1 b.len = 2 b.x = 2 }',
            'structs1': b'struct A { x: i64, x: B, x: i64, y: C } struct B { a: [2 of A], b: B } struct A { z: i64 } fn B() {} '
                        b'fn main() { print(A(x: 1).y) let b: B = B() C(1) B(a: 1) print(B(a: 1)) }',
            'structs2': b'struct A { x: i64, x: bool, y: D } struct D { a: [2 of A], b: D, c: E } struct E { d: [1 of [1 of D]] } '
                        b'fn main() { let a = A(y: 1, x: 2) a.x = true a.y = 1 a.y.a[3].x = "" a.y.c = 1 a.y.b = 2 b.z.c = D(q: r) }',
            'structs3': b'struct A { x: i64, y: bool } fn f(a: A) -> A { a.x = 1 a.z = 2 a.x.y = 3 return A(1, true) } '
                        b'fn main() { f(x: a, y: 1).z A(y: 1, z: 2, z: 3, x: 1) }',
            'structs4': b'struct A { x: i64, y: bool, z: str } fn f(a: A) -> A { a.x = 1 a.z = 2 a.x.y = 3 return A(1, true) } '
                        b'fn main() { print(f(x: a, y: 1).z) print(A(y: 1, z: 2, z: 3).w) print(A(y: 1).x) print(A()) print(-A(q: 1)) '
                        b'let c = g(x: b, y: b) let d = A(z: "", x: 1, y: true) d = d print(d == d) print(d != 1) print(f(d, d)) }',
            'structs5': b'struct unit { x: i64 } struct i64 { x: unit } struct main { x: i64 } struct a { x: main, y: main } '
                        b'fn a() {} fn main(b: a) -> unit {}',
            'lend1': b'fn f(mut a: [1 of x], b: [1 of i64], mut n: i64, mut n: bool) { n = 1 b = a b[0] = 1 a[0] = n f(mut b, mut b, b, mut c) } '
                     b'fn main() { f(mut a) f(a, mut a, mut a.b[mut], 1) }',
            'lend2': b'fn f(mut a: [1 of x], b: [1 of i64], mut n: i64, mut n: bool) { n = 1 b = a b[0] = 1 a[0] = n f(mut b, mut b, b, mut c) } '
                     b'fn main() { let mut a = [1] f(mut a) f(a, mut a, mut a.b, 1) f(mut a.len, a, mut a[0], mut a) g(mut a, a) f(mut a, a, a, b) }',
            'lend3': b'struct S { a: [2 of i64], b: [2 of i64] } fn f(mut a: [2 of i64], b: [2 of i64]) -> i64 { return f(b, mut a) } '
                     b'fn main() { let mut s = S(a: [1, 2], b: [3, f(mut s.a, s.b)]) print(f(mut s.a, s.b)) S(mut s) let q = f(mut s, mut s) '
                     b'f(mut s.a, [f(mut s.b, [1, 2]), 1]) f(mut s.a, s) f(mut s.a, [s.a[0], s.a.len]) f(mut q, [1, 2]) }',
            'enums1': b'enum A { a, b, a, c, b } enum A { x } enum unit { a } enum i64 { a } enum B { a } struct B { a: C } fn C() {} enum C { a } enum D { e, f } '
                      b'struct S { a: D, b: [2 of [3 of D]], c: [D], d: A } fn f(mut a: D, move b: D, c: [D], d: S) -> D { a = D.e a = 1 c[0] = D.f d.a = D.g return D } '
                      b'fn main() { let a = A.a let b = B.a let c = C.a let d = D.e let D = 1 print(D.e) print(E.e) let g = main.e let h = S.a }',
            'enums2': b'enum D { e, f, long } struct S { a: D } fn d() -> D { return D.f } fn main() { D.e = 1 D.e = D.f D.q = D.e D.e.a = 1 D.e[0] = 1 '
                      b'let mut s = S(a: D.lonk) s.a = d() s.a.x = 1 f(mut D.e) d(mut D.e) d(move D.e) d(move D.q) let a = move D.e let b = new D.e let c = new [D.e of D.e] '
                      b'let g = [D.e, 1, D.f] print(g[D.e]) print(-D.e) print(!D.e) print(D.e + D.f) print(D.e && true) print(D.e <= D.f) print(1 == D.e) print([D.e] == D.e) '
                      b'D() D(1) print(D(e: q)) let h: D = D(e: 1) print(D.e.len) print(d() == D.e) print(d()) print(u8(D.e)) print(D) while D.e { } if D.e == s.a { } }',
            'enums3': b'enum D { e, f, g } fn keep(move a: [i64]) { } fn f(d: D, n: i64) -> i64 { let a = new [1] let b = new [1] match d { e { keep(move a) } f { return 1 } g { keep(move b) } } '
                      b'keep(move a) keep(move b) match n { e { } e { let x = q } } match d { } match d { else { } } match d { e { } f { } else { } g { } } } fn main() { }',
            'enums4': b'enum D { e, f, g } fn keep(move a: [i64]) { } fn f(d: D, n: i64) -> i64 { let a = new [1] let b = new [1] match d { e { return 1 } else { return 2 } h { } } }',
            'enums5': b'enum D { e, f, g } fn keep(move a: [i64]) { } fn f(d: D, n: i64) -> i64 { let a = new [1] let b = new [1] match d { e { keep(move a) } e { keep(move a) } h { keep(move b) } } '
                      b'match d { e { } } match d { f { } h { } } match d { e { } f { } g { } else { keep(move b) } } match q { e { } e { } h { } } match f(d, 1) { } match keep(move b) { e { } } '
                      b'while n > 1 { match d { e { keep(move a) } else { return 1 } } } match d { g { return 1 } f { return 2 } e { return 3 } } return 4 } fn main() { }',
            'enums6': b'enum D { e } @test fn a(d: D) { } @test fn b(d: [2 of [3 of D]]) { } @test fn c(d: S) { } struct S { a: T } struct T { a: [D] } '
                      b'extern "a.h" fn g(d: D, mut e: [D]) -> D fn main() { g(D.e, mut D.e) }',
            'enums7': b'enum F { at(p: i64, q: G), no, at(r: [2 of F]), own(a: [i64], b: File, c: S, p: Q) } enum G { x(y: f64, y: f64, z: bool, z: i64), w } struct S { a: [i64], f: H } '
                      b'enum H { a(b: S) } struct T { a: File } enum I { a(b: T), b(c: [T]), c(d: [[i64]]) } enum G { q } struct V { w: W } enum W { a(v: [3 of V]) } pub enum X { a(b: G, c: V) } '
                      b'extern "a.h" fn g(f: F) -> F @test fn t(f: F) { } @test fn u(f: [2 of V]) { } fn main() { let f = F.no f = F.at }',
            'enums8': b'enum F { at(p: i64, q: G), no } enum G { x(y: f64, z: bool), w } struct S { f: F, g: [2 of G] } fn f(mut a: F, move b: F, c: [F]) -> F { let e = F.at a = F.no a = b a = c[0] '
                      b'a.p = 1 a.at = 1 F.no = a F.at = a F.no.x = 1 c[0] = a return F.at(p: 1, q: G.x(z: true, y: 1.0)) } fn main() { let s = S(f: F.at(p: true, q: G.w), g: [G.x(y: 1, z: 1), G.y(a: 1)]) '
                      b'print(s.f == F.no) print(F.no == s.f) print(s.f) print(s.f.p) print(s.g[0].y) print(F.at) print(F.at(p: 1, p: 2)) print(F.no(p: q)) print(s.at(p: q)) print(S.at(p: q)) print(f.at(p: q)) '
                      b'print(H.at(p: q)) print(H.at(p: q)) print(sqrt.at(p: q)) print(u8.at(p: q)) print(File.at(p: q)) let F = 1 print(F.at(p: 1)) print(F.no) f(mut F.no) f(mut s.f, s.f, [s.f]) let h = new F.at(p: 1, q: G.w) }',
            'enums9': b'enum F { at(p: i64, q: G), no } enum G { x(y: f64, z: [2 of i64]), w } fn f(f: F, y: i64) -> i64 { match f { at(q, p) { p = 1 q = G.w match q { x(z, y) { z[0] = 1 } w { return p } } } no { print(p) } } '
                      b'match f { at(p) { } no(p) { } } match f { at { } no() { } } } fn main() { }',
            'enums10': b'enum F { at(p: i64, q: G), no } enum G { x(y: f64, z: [2 of i64]), w } fn g(mut a: [2 of i64]) { } fn f(f: F, y: i64) -> i64 { match f { at(q, p) { p = 1 q = G.w p = 2 match q { x(z, y) { z[0] = 1 g(mut z) y = 1 } '
                       b'w { return p } } } no { print(p) } } match f { at(p) { } no(p, q) { p = 1 } } match f { at { } no { } } match f { at(p, p, r, y) { print(r) print(y) } no { } } match f { ad(p, q) { print(p) } no { } } '
                       b'match y { at(p, q) { print(q) p = 1 } no(p) { } } match f { at(p, q) { let p = 1 let mut q = 1 q = 2 } at(p, q) { return 1 } else { let p = 1 } } } fn main() { }',
            'enums_most': ('enum D { ' + ', '.join(f'c{n}' for n in range(257)) + ' } fn main() { match D.c256 { c1 { } } }').encode(),
            'struct_chain': ('struct S0 { x: i64 } ' + ' '.join(f'struct S{n} {{ x: S{n - 1} }}' for n in range(1, 3000))
                             + ' fn main() {}').encode(),
            'struct_chain_back': (' '.join(f'struct S{n} {{ x: [1 of S{n + 1}] }}' for n in range(3000))
                                  + ' struct S3000 { x: S2999 } fn main() {}').encode(),
            'struct_growth': (' '.join(f'struct S{n} {{ x: S{n + 1}, y: [2 of S{n + 1}] }}' for n in range(60))
                              + ' struct S60 { x: bool } fn main() {}').encode(),
            'array_chain': ('fn main() { let a0 = 1 ' + ' '.join(f'let a{n} = [a{n - 1}]' for n in range(1, 300)) + ' }').encode(),
            'huge': ('fn main() { let a: ' + '[16777216 of ' * 100 + 'str' + ']' * 100 + ' = 1 }').encode(),
            'branches': b'fn f() -> i64 { if true { return 1 } else if false { return 2 } } fn main() {}',
        }
        owned = ('fn sum(a: [i64]) -> i64 { return a[0] } fn keep(move a: [i64]) -> i64 { return a[0] } '
                 'fn two(a: [i64], move b: [i64]) -> [i64] { return b } fn change(mut a: [i64]) { } '
                 'fn f(move p: [i64], q: [i64], mut r: [i64], n: i64) -> [i64] { let mut a = new [n of 1] let mut b = new a %s }')
        bodies = (
            # What a branch, a loop and a part that may not run give away.
            'if n > 1 { keep(move a) } else { keep(move b) } keep(a) sum(b) sum(b) return a',
            'if n > 1 { keep(move a) return b } sum(a) if n > 2 { return a } else { keep(move a) } return a',
            'while n > 1 { let c = new a keep(move c) keep(move c) if n > 2 { keep(move a) return b } keep(move b) } return b',
            'while keep(move a) > 1 { while sum(b) > 1 { keep(move b) } keep(move a) } return a',
            'if keep(move a) > 1 && keep(move b) > 1 || keep(move p) > 1 { sum(a) sum(b) sum(p) } return p',
            'while n > 1 { a = move b b = new a } return two(b, move b)',
            'if n > 1 { a = move b } b = new [1 of 2] a = a a = move a return a',
            'let a = move a return a', 'let a = a sum(a) return b', 'let c = move c return c',
            # Who owns what is given away or kept.
            'keep(move p) keep(move q) keep(move r) keep(move n) return q', 'p = q q = p r = p r = new r p[0] = 1 r[0] = 1 return r',
            'let c: [i64] = p let d: [i64] = q let e: [i64] = [1] let g: [bool] = a let h: [2 of i64] = a return p',
            'a = [1, 2] a = [true] a = new [true] a = 1 a = new 1 a = new [n of a] a = new [a] a = new [a of 1] return [1]',
            # Two uses in one call, statement or index.
            'two(a, move a) two(move a, move a) two(new a, move b) two(b, two(a, move a)) two(two(p, move p), move p) return a',
            'two(a, new [keep(move a) of 1]) two(new [sum(b) of 1], move b) a[keep(move a)] = keep(move a) return a',
            'a[0] = keep(move a) b[keep(move b)] = b[0] return new [keep(move p) of p[0]]',
            # A mode that the function does not have, and names that do not exist.
            'keep(a) keep(mut a) keep(q) keep([1]) keep(new q) change(a) change(move a) change(move q) change(new a) sum(move a) sum(mut a) return a',
            'g(move a) keep(move z) keep(move a, move b) keep() sum(a) sum(b) S(move a) print(move a) keep(move keep) return',
            'let c = [a] let d = [2 of b] let e = new [2 of q] let g = [[a]] let h = new [a, b] print(a) print(a == b) print(new a) return a',
            'let s = [1, 2] let c = move s let d = move s[0] let e = new s let g = move e[0] let h = move e.len return e',
            'let a = 1 let a = new [1 of 2] keep(move a) keep(move a) let b = move b return b')
        for n, body in enumerate(bodies):
            extra[f'owned{n}'] = (owned % body).encode()
        extra['owned_types'] = (b'fn move_it(move a: [2 of i64], move b: [x], move b: [i64], mut c: [[i64]]) -> [[i64]] {} struct S { move_it: [S], a: [2 of [i64]] } '
                                b'extern "x.h" fn g(move a: [i64], mut b: [i64], move c: i64) -> [i64] fn main() { g(move a, mut b, 1) let c: [16777217 of i64] = g() '
                                b'let d: [[16777216 of [2 of i64]]] = d let e = new [1 of [16777216 of [2 of 1]]] let f = new [1 of [16777216 of "a"]] g(new f, new f, move f) }')
        texts = ('struct T { a: [i64], n: i64 } struct D { t: T, b: [bool], p: P } struct P { a: i64 } struct S { x: [T], y: [2 of D], z: [[2 of S]], n: [Z] } '
                 'fn eat(move t: T) -> i64 { return t.n } fn look(t: T, a: [i64]) -> i64 { return t.n } fn grow(mut t: T) -> i64 { return 1 } '
                 'fn two(mut d: D, move t: T, move n: P) -> D { return d } fn f(move t: T, q: T, mut r: T, n: i64) -> T '
                 '{ let mut d = D(t: T(a: new [1], n: 1), b: new [true], p: P(a: 1)) let mut a = new [1] %s } fn main() { }')
        bodies = (
            'eat(t) eat(q) eat(r) eat(d.t) eat(move d.t) eat(move q) eat(move r) eat(mut t) eat(T(a: a, n: 1)) eat(T(a: move a, n: a[0])) return q',
            't = q q = t r = t r = move t let u = t let v = d.t let w = d.t.a let x: [i64] = t.a let y: T = r let z = move d.t.a return d.t',
            'd.t = t d.t = move t d.t = d.t d.t.a = a d.t.a = move a d.t.a = [1] d.t.a = d.t.a d.t.a = new d.t.a d.b = a d.p = d.p return T(a: d.t.a, n: 1)',
            'd.t.a[grow(mut d.t)] = 1 d.t.a[0] = grow(mut d.t) d.t.n = grow(mut d.t) d.t.a = new [grow(mut d.t) of 1] print(d.t.a[grow(mut d.t)]) print(d.b[grow(mut d.t)]) return t',
            'look(d.t, d.t.a) look(move d.t, a) grow(d.t) grow(mut d.t.a) two(mut d, d.t, P(a: 1)) two(mut d, move t, move a) d = two(mut d, move t, d.p) return move d.t',
            'let l = [t] let m = [2 of d] let o = new [2 of t] let p = new t let s = new d.t let u = [d.t.a] let v = new [n of d.b] let w = [2 of new [1]] return t',
            'while n > 1 { eat(move t) } if n > 1 { eat(move d.t) } else { let e = move d } print(d.p.a) print(t) print(d) print(t == t) return t',
            'let u = T(a: a, a: move a, n: 1) let v = T(a: 1, n: move a) let w = T(b: move a) let x = D(t: move t, b: new t.a, p: P(a: t.n)) let d = 1 let d = t return T(n: eat(move t), a: new t.a)',
            'let e = f(move t, t, mut r, 1) let g = f(move t, r, mut r, eat(move t)) let h = f(f(move t, q, mut r, 1), d.t, mut d.t, 1) let i = f(move d, q, mut q, 1) return f(q, q, mut r, 1).a')
        for n, body in enumerate(bodies):
            extra[f'owned_struct{n}'] = (texts % body).encode()
        # As many arrays as a structure can own, and one more.
        for n in (8, 9):
            chain = ' '.join(f'struct S{k} {{ a: S{k - 1}, b: S{k - 1} }}' for k in range(1, n + 1))
            extra[f'most_owned{n}'] = f'struct S0 {{ a: [u8] }} {chain} fn f(move s: S{n}, move t: S8) {{ let a = s }} fn main() {{ }}'.encode()
        extra['most_owned'] = ('struct S { ' + ', '.join(f'f{n}: [u8]' for n in range(257)) + ' } fn f(s: S) { let a = s let b = s.f1 } fn main() { }').encode()
        for seed in range(1500):
            text = generate.program(seed)
            extra[f'mistyped{seed}'] = generate.mistype(text, seed, 2 + seed % 12).encode()
        for seed in range(200):
            extra[f'valid{seed}'] = generate.program(seed).encode()
        results = self.compare(extra, python_check, '--check')

        def codes(rejected):
            return {error['code'] for r in rejected for error in r.get('errors', ())}

        semantic = {'E0200', 'E0201', 'E0202', 'E0203', 'E0204', 'E0205',
                    'E0207', 'E0208', 'E0210', 'E0300', 'E0301', 'E0302', 'E0303', 'E0304', 'E0305', 'E0306', 'E0307', 'E0308',
                    'E0311', 'E0312', 'E0313', 'E0314'}
        self.assertLessEqual(semantic, codes(results))
        generated = results[-1700:-200]
        self.assertGreater(len(semantic & codes(generated)), 7, 'mistype reaches too few errors')
        self.assertGreater(sum(len(r.get('errors', ())) > 3 for r in generated), 200, 'too few errors at once')

    def test_same_ir(self):
        def main(body):
            return ('fn t() -> bool { return true } fn n(a: bool, b: i64) -> i64 { return b } '
                    f'fn main() {{ {body} }}').encode()

        extra = {
            # Values computed before a branch and used after it.
            'nested_logic': main('print(n(t() && (t() || !t()), 1) + n(t() || t() && t(), -2))'),
            'logic_condition': main('while t() && t() { if t() || t() { print(1) } }'),
            # Which join blocks exist, and in what order.
            'one_side_returns': main('if t() { return } else { print(1) } if t() { print(2) } else { return } print(3)'),
            'both_return': main('if t() { return } else if t() { return } else { return }'),
            'empty_branches': main('if t() {} if t() {} else {} while t() {}'),
            'return_in_loop': main('while t() { return } while t() { if t() { return } else { return } }'),
            # Sibling scopes reuse a name for different slots.
            'reused_name': main('if t() { let mut a = 1 a = a } else { let a = "é" print(a) } let a = t() print(a)'),
            # Where arrays are made, and which are copied.
            'array_places': b'fn f(a: [2 of i64], b: i64) -> [2 of i64] { if b > 0 { return a } return f([b, a[1]], 1) } '
                            b'fn main() { let mut a = [2 of 1] let b = a a = b a = a a = f(a, 0) a = [3, a[0]] '
                            b'a = [2 of a[1]] a[a.len - 1] = f(f(a, 1), 2)[0] f(a, f([1, 2], 3).len) let c = f(a, 1) }',
            'struct_places': b'struct P { a: i64, q: [2 of Q] } struct Q { b: bool, c: str } '
                             b'fn f(p: P) -> P { return P(q: p.q, a: p.a) } fn g(p: P) -> Q { return p.q[1] } '
                             b'fn main() { let q = Q(c: "x", b: true) let mut p = P(a: 1, q: [q, Q(b: false, c: q.c)]) '
                             b'let r = p.q p.q[0] = p.q[1] p.q[p.a - 1].c = g(p).c p.q = [2 of p.q[1]] p = f(p) p = f(f(p)) '
                             b'p.q = [g(p), q] p.q[0] = g(f(p)) p = p print(f(p).q[0].c) let s = [2 of [3 of p]] print(s[1].len) '
                             b'print(s[p.a][0].q.len) print([2 of [3 of 4]][1][2]) f(s[0][1]) }',
            'array_logic': main('let mut a = [t() && t(), !t()] a[n(t() || t(), 1)] = t() && a[0] print(a[0] || a[1])'),
            'constants': main('print(-9223372036854775808) print("\\"\\\\\\n\\u0001é") print(false)'),
        }
        for n, body in enumerate(OWNED):
            extra[f'owned{n}'] = owned(body)
        for seed in range(400):
            extra[f'valid{seed}'] = generate.program(seed).encode()
        results = self.compare(extra, python_ir, '--ir')
        self.assertEqual({r['schema'] for r in results[-411 - len(OWNED):]}, {'anvil-ir/0'})

    def test_same_c(self):
        extra = {
            # Each runtime helper alone, so a missing or extra one shows.
            'helper_none': b'fn main() {}',
            'helper_neg': b'fn f(a: i64) { let b = -a } fn main() { f(1) }',
            **{f'helper_{n}': f'fn f(a: i64, b: i64) {{ let c = a {op} b }} fn main() {{ f(1, 2) }}'.encode()
               for n, op in enumerate(('+', '-', '*', '/', '%', '==', '<'))},
            **{f'print_{n}': f'fn main() {{ print({value}) }}'.encode()
               for n, value in enumerate(('1', 'true', '"a"'))},
            'array_types': b'fn f(a: [3 of str], b: [2 of i64], c: i64) -> [4 of bool] { return [4 of true] } '
                           b'fn main() { let a = [5 of "a"] let b = [1, 2] f([3 of a[1]], b, b.len) }',
            'array_read': b'fn main() { print([1, 2][1]) }',
            'array_write': b'fn main() { let mut a = [1, 2] a[1] = 3 }',
            **{f'array_large{n}': f'fn f(a: [{n} of bool]) -> [{n} of bool] {{ return a }} fn g() {{ let a = [{n} of true] }} '
                                  f'fn main() {{ g() let a = f([2 of [{n} of false][0]]) }}'.replace('[2 of [', f'[{n} of [').encode()
               for n in (16, 340, 341, 1008, 1009, 1024, 16777216)},
            'struct_types': b'struct A { long: i64, int: [2 of B] } struct B { stdout: bool, item: str } struct Unused { a: A } '
                            b'struct i64_2 { x: i64 } fn f(a: A) -> [2 of [3 of B]] { return [[3 of a.int[0]], [3 of a.int[1]]] } '
                            b'fn main() { let b = B(item: "", stdout: true) let a = f(A(long: 1, int: [b, b])) '
                            b'let c = [3 of i64_2(x: 1)] let d = [2 of [3 of 1]] print(a[0][1].item) }',
            'struct_padding': b'struct A { a: bool, b: i64, c: bool } struct B { a: [3 of A], b: bool, c: str, d: bool } '
                              b'fn f() { let a = [15 of true] let b = B(d: true, a: [3 of A(a: true, b: 1, c: true)], b: true, c: "") } '
                              b'fn h() {} fn g() { let p = A(a: true, b: 1, c: true) f() h() } fn main() { let x = [900 of true] g() }',
            'large_main': b'fn main() { let a = [128 of 1] }',
            'constants': 'fn main() { print(-9223372036854775808) print(-1) print("") print("\\"?é\\\\\\n") }'.encode(),
            'positions': 'fn main() {\r\n\tprint("é") print(1 +\n 2) print("日本" ) print(3 * 4)\n\n}'.encode(),
            'signatures': b'fn f() {} fn g(a: i64, b: bool, c: str) -> str { f() return c } '
                          b'fn main() { g(1, true, "x") print(g(1, true, "x")) }',
            # Registers are declared in block order, which is not their numeric order here.
            'block_order': b'fn main() { let mut a = 0 while a < 3 { if a == 1 { print(a) } a = a + 1 } print(a) }',
        }
        for n, body in enumerate(OWNED):
            extra[f'owned{n}'] = owned(body)
        for seed in range(400):
            extra[f'valid{seed}'] = generate.program(seed).encode()
            extra[f'loops{seed}'] = test_ranges.loops(seed).encode()
            extra[f'lengths{seed}'] = test_ranges.lengths(seed).encode()
        results = self.compare(extra, python_c, '--c')
        self.assertEqual({r['schema'] for r in results[-1229 - len(OWNED):]}, {'anvil-c/0'})


if __name__ == '__main__':
    unittest.main()
