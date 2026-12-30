"""The Rust command line, against the corpus and the Python driver."""
import json
import os
import random
import re
import shutil
import signal
import subprocess
import tempfile
import time
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from compiler import anvil as bootstrap, checker, emit_c, ir, lowering, parsing, syntax
from compiler.source import Diagnostic, Source
from tests.test_anvil import NO_COMPILER
from tests.test_conformance import CORPUS, load
from tests.test_differential import CRATE, build_rust

ANVIL = str(CRATE / 'target/release/anvil')
VALID = sorted((CORPUS / 'run').glob('*.mend')) + sorted(Path('examples').glob('*.mend'))


def anvil(*args, **kwargs):
    return subprocess.run([ANVIL, '--library', str(CORPUS / 'library'), *map(str, args)], stdout=subprocess.PIPE, stderr=subprocess.PIPE, **kwargs)


# Names, numbers, strings and operators.
WORDS = re.compile(r'([A-Za-z_]\w*)|([0-9][\w.]*)|("[^"\n]*")|(==|!=|<=|>=|&&|\|\||[-+*/%<>])')
FIXED = {'fn', 'let', 'mut', 'print', 'if', 'else', 'while', 'return', 'struct', 'new', 'move', 'import', 'pub', 'from', 'as', 'deny',
         'assume', 'test', 'extern', 'enum', 'match'}


def swapped(text, rng):
    """The program with one to three words replaced by others of the same kind, so that most of them still parse."""
    found = [word for word in WORDS.finditer(text) if word.group() not in FIXED]
    for word in sorted(rng.sample(found, min(len(found), rng.randint(1, 3))), key=lambda word: -word.start()):
        same = [other.group() for other in found if other.lastindex == word.lastindex]
        if word.lastindex == 1:
            same += ['i64', 'f64', 'u8', 'bool', 'str', 'true', 'false']
        text = text[:word.start()] + rng.choice(same) + text[word.end():]
    return text


def tree(path):
    return parsing.parse(load(path))


@unittest.skipUnless(shutil.which('cargo'), 'cargo is not installed')
class RustDriver(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        build_rust()

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name).resolve()

    def write(self, text, name='test.mend'):
        path = self.tmp / name
        path.write_bytes(text if isinstance(text, bytes) else text.encode('utf8'))
        return path

    def test_errors_are_shown_like_the_bootstrap(self):
        extra = {'tabs': '\tfn main() {\n\t\tprint("é", x)\t}', 'crlf': 'fn main() {\r\n  print(x)\r\n}\r\n',
                 'wide': 'fn main() { print("日本") print(xyz) }', 'end': 'fn main() {', 'empty': '',
                 'late': '\n' * 1200 + 'fn main() { x = 1 }', 'over_lines': 'fn main() { print(!(1 +\n  2)) }',
                 'utf8': b'fn main() {\n  \xff }', 'unclosed': 'fn main() { print("abc\r\n) }',
                 **{f'many{n}': 'fn main() {' + ' print(-true)' * n + ' }' for n in (19, 20, 21, 22)}}
        paths = sorted((CORPUS / 'reject').glob('*.mend')) + [self.write(t, n + '.mend') for n, t in extra.items()]
        for path in paths:
            with self.subTest(path.name):
                with self.assertRaises(Diagnostic) as caught:
                    bootstrap.to_module(checker.check(tree(path)))
                done = anvil('check', path)
                self.assertEqual((done.returncode, done.stdout, done.stderr.decode()),
                                 (1, b'', caught.exception.render() + '\n'))
                done = anvil('run', path, '--json')
                self.assertEqual((done.returncode, done.stdout), (1, b''))
                self.assertEqual(json.loads(done.stderr), caught.exception.to_json())

    def test_programs_with_swapped_words(self):
        """Mistakes that nobody thought of get the same errors from both, and what is accepted the same C."""
        rng, texts = random.Random(1), [path.read_bytes().decode('utf8') for path in [*VALID, *sorted((CORPUS / 'reject').glob('*.mend'))]]
        paths = [self.write(swapped(rng.choice(texts), rng), f'{n}.mend') for n in range(3000)]
        accepted = 0
        with ThreadPoolExecutor(4) as pool:
            for path, done in zip(paths, pool.map(lambda path: anvil('emit-c', path, '--json'), paths)):
                with self.subTest(path.read_text(encoding='utf8')):
                    try:
                        expected = emit_c.emit(ir.used(bootstrap.to_module(checker.check(tree(path)))))
                    except Diagnostic as error:
                        self.assertEqual((done.returncode, done.stdout), (1, b''))
                        self.assertEqual(json.loads(done.stderr), error.to_json())
                    else:
                        self.assertEqual((done.returncode, done.stdout.decode()), (0, expected))
                        accepted += 1
        self.assertGreater(accepted, 100)

    def test_emitted_stages_match_the_bootstrap(self):
        odd = self.write('fn main() { print("\\"\\\\ é 😀 \\u0001\\u007f \\n\\t") if 1 < 2 && true { print(-1) } }')
        for path in [*VALID, odd]:
            program = tree(path)
            with self.subTest(path.name):
                self.assertEqual(json.loads(anvil('emit-ast', path).stdout), syntax.to_json(program))
                module = lowering.lower(checker.check(program))
                self.assertEqual(json.loads(anvil('emit-ir', path, '--json').stdout), ir.to_json(module))
                self.assertEqual(anvil('emit-ir', path).stdout.decode(), ir.to_text(module) + '\n')
                self.assertEqual(anvil('emit-c', path).stdout.decode(), emit_c.emit(ir.used(module)))
                self.assertEqual(anvil('emit-c', path, '--keep-checks').stdout.decode(), emit_c.emit(ir.used(module), keep_checks=True))
                self.assertEqual(anvil('check', path, '--cc', 'missing-compiler').stdout, b'')

    def test_programs_run(self):
        cases = sorted((CORPUS / 'run').glob('*.mend'))
        with ThreadPoolExecutor(4) as pool:
            results = list(pool.map(lambda path: anvil('run', path, env={**os.environ, 'TMPDIR': str(self.tmp)}), cases))
        for path, done in zip(cases, results):
            trap = path.with_suffix('.trap')
            with self.subTest(path.name):
                self.assertEqual((done.stdout, done.returncode, done.stderr.decode()),
                                 (path.with_suffix('.out').read_bytes(), 101 if trap.exists() else 0,
                                  trap.read_text().strip() + '\n' if trap.exists() else ''))
        self.assertEqual(list(self.tmp.iterdir()), [], 'temporary files were left behind')

    def test_build_replaces_a_running_program(self):
        path = self.write('fn main() { while true {} }')
        done = anvil('build', path, cwd=self.tmp)
        self.assertEqual((done.returncode, done.stdout, done.stderr), (0, b'build/test\n', b''))
        old = subprocess.Popen([str(self.tmp / 'build/test')])
        self.addCleanup(old.wait)
        self.addCleanup(old.kill)
        self.write('fn main() { print("new") }')
        self.assertEqual(anvil('build', path, cwd=self.tmp).returncode, 0)
        self.assertEqual(subprocess.check_output([str(self.tmp / 'build/test')]), b'new\n')
        self.assertIsNone(old.poll())
        self.assertEqual([p.name for p in (self.tmp / 'build').iterdir()], ['test'])

    def test_a_crash_gives_the_shell_status_for_its_signal(self):
        # Mend programs should not crash, so a stand-in compiler makes one that does.
        cc = self.tmp / 'cc'
        cc.write_text('#!/bin/sh\nfor output; do :; done\nprintf "#!/bin/sh\\nkill -SEGV \\$\\$\\n" > "$output"\nchmod +x "$output"\ncat > /dev/null\n')
        cc.chmod(0o755)
        path = self.write('fn main() {}')
        self.assertEqual(anvil('run', path, '--cc', str(cc)).returncode, 128 + signal.SIGSEGV)

    def test_deep_recursion_traps(self):
        path = self.write('fn f(n: i64) -> i64 { return f(n + 1) * 3 + n } fn main() { print(f(0)) }')
        done = anvil('run', path)
        self.assertEqual((done.returncode, done.stderr), (101, b'trap: too many nested calls at 1:30\n'))

    def wait_for(self, condition, what):
        end = time.monotonic() + 20
        while not condition():
            self.assertLess(time.monotonic(), end, what)
            time.sleep(.02)

    def test_interrupting_a_program_leaves_nothing_behind(self):
        path = self.write('fn main() { while true {} }')
        for sent in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP, signal.SIGKILL):
            with self.subTest(sent.name):
                tmp = self.tmp / f"it's {sent.name}"
                tmp.mkdir()
                # A new session stands for a terminal: the signal goes to all of its foreground processes.
                running = subprocess.Popen([ANVIL, 'run', str(path)], env={**os.environ, 'TMPDIR': str(tmp)},
                                           stdout=subprocess.PIPE, start_new_session=True,
                                           preexec_fn=lambda: signal.signal(signal.SIGINT, signal.SIG_DFL))
                self.addCleanup(running.stdout.close)
                self.addCleanup(subprocess.run, ['pkill', '-KILL', '-f', f'^{tmp}/anvil-'])
                self.wait_for(lambda: subprocess.run(['pgrep', '-f', f'^{tmp}/anvil-'], stdout=subprocess.DEVNULL)
                              .returncode == 0, 'the program did not start')
                os.killpg(running.pid, sent)
                self.assertEqual(running.wait(timeout=20), -sent)
                # Whoever reads the output must not have to wait for the cleanup.
                self.assertEqual(running.stdout.read(), b'')
                self.wait_for(lambda: not list(tmp.glob('anvil-*')), 'the folder is still there')

    def test_finished_programs_leave_nothing_behind(self):
        tmp = self.tmp / 'tmp'
        tmp.mkdir()
        env = {**os.environ, 'TMPDIR': str(tmp)}
        good, trap = self.write('fn main() { print(1) }'), self.write('fn main() { let a = 0 print(1 / a) }', 'trap.mend')
        for args, status in ((['run', good], 0), (['run', trap], 101), (['run', good, '--cc', 'false'], 1), (['build', good], 0)):
            with self.subTest(args[0], status=status):
                self.assertEqual(anvil(*args, env=env, cwd=self.tmp).returncode, status)
                # Already gone when the command returns.
                self.assertEqual(list(tmp.glob('anvil-*')), [])

    def test_input_problems(self):
        main = self.write('fn main() {}')
        cases = [(['check', self.tmp / 'missing.mend'], 1, 'missing.mend'),
                 (['check', self.write('fn main() {}', 'wrong.txt')], 1, 'expected a .mend file'),
                 (['check', self.tmp], 1, 'expected a .mend file'),
                 (['run', main, '--cc', 'missing-compiler'], 1, NO_COMPILER),
                 (['run', main, '--cc', 'false'], 1, 'false'),
                 ([], 2, 'usage'), (['check'], 2, 'usage'), (['fly', main], 2, 'fly'),
                 (['check', main, main], 2, 'usage'), (['check', main, '--fast'], 2, '--fast'),
                 (['check', main, '--cc'], 2, '--cc'), (['interpret', main], 2, 'compiler/anvil.py interpret')]
        for args, status, message in cases:
            with self.subTest(args=args):
                done = anvil(*args, env={**os.environ, 'TMPDIR': str(self.tmp)})
                self.assertEqual((done.returncode, done.stdout), (status, b''), done.stderr)
                self.assertIn(message, done.stderr.decode())
                self.assertNotIn('panicked', done.stderr.decode())
        self.assertEqual({p.name for p in self.tmp.iterdir()}, {'test.mend', 'wrong.txt'})
        self.assertEqual(anvil('--help').returncode, 0)
        self.assertIn('emit-ir', anvil('--help').stdout.decode())

    def test_compiler_choice(self):
        path = self.write('fn main() { print(1) }')
        self.assertEqual(anvil('run', path, env={**os.environ, 'CC': 'missing-compiler'}).returncode, 1)
        cc = os.environ.get('CC', 'cc')
        for flags in (['--cc', cc], [f'--cc={cc}']):
            done = anvil('run', *flags, path, env={**os.environ, 'CC': 'missing-compiler'})
            self.assertEqual((done.returncode, done.stdout), (0, b'1\n'), done.stderr)

    def test_a_closed_pipe_is_not_a_crash(self):
        path = self.write('fn main() {' + ' print(1)' * 20000 + ' }')
        with subprocess.Popen([ANVIL, 'emit-c', str(path)], stdout=subprocess.PIPE, stderr=subprocess.PIPE) as process:
            process.stdout.read(10)
            process.stdout.close()
            self.assertNotIn(b'panicked', process.stderr.read())


if __name__ == '__main__':
    unittest.main()
