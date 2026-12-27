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

from compiler import parsing, syntax
from compiler.source import Diagnostic, Source
from tests import generate
from tests.test_conformance import CORPUS, frontend, interpret, native

CRATE = Path(__file__).resolve().parent.parent / 'crates/anvil-syntax'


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


@unittest.skipUnless(shutil.which('cargo'), 'cargo is not installed')
class RustParity(unittest.TestCase):
    def test_same_trees_and_diagnostics(self):
        subprocess.run(['cargo', 'build', '--release', '--quiet', '--offline'], cwd=CRATE, check=True)
        with tempfile.TemporaryDirectory() as tmp:
            paths = sorted(CORPUS.rglob('*.mend')) + sorted(Path('examples').glob('*.mend'))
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
            for name, data in extra.items():
                paths.append(Path(tmp) / f'{name}.mend')
                paths[-1].write_bytes(data)
            done = subprocess.run([str(CRATE / 'target/release/anvil-syntax'), *map(str, paths)],
                                  stdout=subprocess.PIPE, check=False)
            self.assertIn(done.returncode, (0, 1))
            lines = done.stdout.decode().splitlines()
            self.assertEqual(len(lines), len(paths))
            schemas = set()
            for path, line in zip(paths, lines):
                expected = python_syntax(path)
                schemas.add(expected['schema'])
                with self.subTest(path.name):
                    self.assertEqual(json.loads(line), expected)
            self.assertEqual(schemas, {'anvil-ast/0', 'anvil-diagnostic/0'})


if __name__ == '__main__':
    unittest.main()
