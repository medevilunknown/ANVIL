"""Generated programs: interpreter against native code, and Python against Rust.

ANVIL_FUZZ sets the number of native programs, default 16.
"""
import json
import os
import shutil
import subprocess
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from compiler import checker, emit_c, ir, lowering, parsing, syntax
from compiler.source import Diagnostic, Source
from tests import generate
from tests.test_conformance import CORPUS, frontend, interpret, native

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
        return syntax.to_json(parsing.parse(Source(str(path), path.read_bytes())))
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
                types.append([*source.byte_span(node.span), node.ty])
            if isinstance(node, (syntax.Name, syntax.Assign)):
                span = node.name_span if isinstance(node, syntax.Assign) else node.span
                uses.append([*source.byte_span(span), *source.byte_span(node.binding.span)])
            for key, value in vars(node).items():
                if key not in ('span', 'name_span', 'binding'):
                    visit(value)

    try:
        source, types, uses = Source(str(path), path.read_bytes()), [], []
        visit(checker.check(parsing.parse(source)).functions)
        return {'schema': 'anvil-types/0', 'types': sorted(types), 'uses': sorted(uses)}
    except Diagnostic as error:
        return error.to_json()


def python_ir(path, emit=ir.to_json):
    try:
        module = lowering.lower(checker.check(parsing.parse(Source(str(path), path.read_bytes()))))
    except Diagnostic as error:
        return error.to_json()
    ir.validate(module)
    return emit(module)


def python_c(path):
    return python_ir(path, lambda module: {'schema': 'anvil-c/0', 'code': emit_c.emit(module)})


def corpus():
    return sorted(CORPUS.rglob('*.mend')) + sorted(Path('examples').glob('*.mend'))


@unittest.skipUnless(shutil.which('cargo'), 'cargo is not installed')
class RustParity(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        subprocess.run(['cargo', 'build', '--release', '--quiet', '--offline'], cwd=CRATE, check=True)

    def compare(self, extra, python, *flags):
        """Give both implementations the corpus and extra sources. Returns the agreed results."""
        with tempfile.TemporaryDirectory() as tmp:
            paths = corpus()
            for name, data in extra.items():
                paths.append(Path(tmp) / f'{name}.mend')
                paths[-1].write_bytes(data)
            done = subprocess.run([str(CRATE / 'target/release/anvil-dump'), *flags, *map(str, paths)],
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
                ('calls', 'f(', '1', ')')]
        for name, before, middle, after in deep:
            for n in (126, 127, 128, 129, 5000):
                extra[f'{name}{n}'] = f'fn main() {{ print({before * n}{middle}{after * n}) }}'.encode()
        for n in range(124, 130):
            # A long chain is deep without nesting, so these reach the tree depth checks.
            chain = '1' + ' + 1' * n
            extra[f'notchain{n}'] = f'fn main() {{ print(!({chain} > 1)) }}'.encode()
            extra[f'callchain{n}'] = f'fn main() {{ print(f({chain})) }}'.encode()
        for n in (126, 127, 128, 5000):
            extra[f'blocks{n}'] = ('fn main() {' + 'if true {' * n + '}' * n + '}').encode()
            extra[f'elseif{n}'] = ('fn main() { if true {} ' + 'else if true {} ' * n + '}').encode()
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
            'branches': b'fn f() -> i64 { if true { return 1 } else if false { return 2 } } fn main() {}',
        }
        for seed in range(1500):
            text = generate.program(seed)
            extra[f'mistyped{seed}'] = generate.mistype(text, seed, 2 + seed % 12).encode()
        for seed in range(200):
            extra[f'valid{seed}'] = generate.program(seed).encode()
        results = self.compare(extra, python_check, '--check')

        def codes(rejected):
            return {error['code'] for r in rejected for error in r.get('errors', ())}

        semantic = {'E0200', 'E0201', 'E0202', 'E0203', 'E0204', 'E0205',
                    'E0300', 'E0301', 'E0302', 'E0303', 'E0304'}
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
            'constants': main('print(-9223372036854775808) print("\\"\\\\\\n\\u0001é") print(false)'),
        }
        for seed in range(400):
            extra[f'valid{seed}'] = generate.program(seed).encode()
        results = self.compare(extra, python_ir, '--ir')
        self.assertEqual({r['schema'] for r in results[-408:]}, {'anvil-ir/0'})

    def test_same_c(self):
        extra = {
            # Each runtime helper alone, so a missing or extra one shows.
            'helper_none': b'fn main() {}',
            'helper_neg': b'fn main() { let a = 1 let b = -a }',
            **{f'helper_{n}': f'fn main() {{ let a = 1 {op} 2 }}'.encode()
               for n, op in enumerate(('+', '-', '*', '/', '%', '==', '<'))},
            **{f'print_{n}': f'fn main() {{ print({value}) }}'.encode()
               for n, value in enumerate(('1', 'true', '"a"'))},
            'constants': 'fn main() { print(-9223372036854775808) print(-1) print("") print("\\"?é\\\\\\n") }'.encode(),
            'positions': 'fn main() {\r\n\tprint("é") print(1 +\n 2) print("日本" ) print(3 * 4)\n\n}'.encode(),
            'signatures': b'fn f() {} fn g(a: i64, b: bool, c: str) -> str { f() return c } '
                          b'fn main() { g(1, true, "x") print(g(1, true, "x")) }',
            # Registers are declared in block order, which is not their numeric order here.
            'block_order': b'fn main() { let mut a = 0 while a < 3 { if a == 1 { print(a) } a = a + 1 } print(a) }',
        }
        for seed in range(400):
            extra[f'valid{seed}'] = generate.program(seed).encode()
        results = self.compare(extra, python_c, '--c')
        self.assertEqual({r['schema'] for r in results[-416:]}, {'anvil-c/0'})


if __name__ == '__main__':
    unittest.main()
