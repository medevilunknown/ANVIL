"""Run every corpus program through the frontend, reference interpreter, IR validator and native path."""
import os
import shutil
import subprocess
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from compiler import checker, emit_c, interpreter, ir, lowering, parsing
from compiler.source import Diagnostic, Source

CORPUS = Path(__file__).parent / 'conformance'
CC = shutil.which(os.environ.get('CC', 'cc'))
STRICT = ['-std=c11', '-pedantic', '-Wall', '-Wextra', '-Werror',
          # Unused names in Mend source are not C bugs.
          '-Wno-unused', '-Wno-unused-parameter', '-Wno-overlength-strings']


def load(path):
    return Source(str(path), path.read_bytes())


def frontend(source):
    return checker.check(parsing.parse(source))


def interpret(program):
    out = bytearray()
    try:
        interpreter.run(program, out.extend)
    except interpreter.Trap as trap:
        return bytes(out), 101, str(trap)
    return bytes(out), 0, ''


def native(program, flags=()):
    module = lowering.lower(program)
    ir.validate(module)
    with tempfile.TemporaryDirectory() as tmp:
        exe = Path(tmp) / 'program'
        subprocess.run([CC, *STRICT, *flags, '-x', 'c', '-', '-o', str(exe)],
                       input=emit_c.emit(module).encode(), check=True)
        done = subprocess.run([str(exe)], stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=20)
    return done.stdout, done.returncode, done.stderr.decode().strip()


class Conformance(unittest.TestCase):
    def test_accepted_programs(self):
        cases = sorted((CORPUS / 'run').glob('*.mend'))
        self.assertGreater(len(cases), 10)
        engines = {'interpreter': interpret, '-O0': lambda p: native(p, ['-O0']),
                   '-O2': lambda p: native(p, ['-O2']),
                   '-O2 portable': lambda p: native(p, ['-O2', '-DANVIL_PORTABLE_ARITH'])}

        def execute(job):
            path, name = job
            return engines[name](frontend(load(path)))

        # Almost all the time is spent waiting for cc, so threads are enough.
        natives = [(path, name) for path in cases for name in engines if name != 'interpreter']
        with ThreadPoolExecutor(4) as pool:
            results = dict(zip(natives, pool.map(execute, natives)))
        # The interpreter changes process-wide recursion settings, so it runs alone.
        results.update({(path, 'interpreter'): execute((path, 'interpreter')) for path in cases})
        for (path, name), found in results.items():
            trap = path.with_suffix('.trap')
            expected = (path.with_suffix('.out').read_bytes(), 101 if trap.exists() else 0,
                        trap.read_text().strip() if trap.exists() else '')
            with self.subTest(path.name, engine=name):
                self.assertEqual(found, expected)

    def test_rejected_programs(self):
        cases = sorted((CORPUS / 'reject').glob('*.mend'))
        self.assertGreater(len(cases), 40)
        for path in cases:
            expected = path.with_suffix('.expect').read_text().splitlines()
            with self.subTest(path.name):
                with self.assertRaises(Diagnostic) as caught:
                    frontend(load(path))
                found = ['%s %d:%d' % (e.code, *e.position) for e in caught.exception.errors]
                self.assertEqual(found, expected, caught.exception.render())

    def test_empty_infinite_loop_is_not_removed(self):
        program = frontend(Source('loop.mend', b'fn main() { let mut x = 1 while x > 0 {} print(x) }'))
        code = emit_c.emit(lowering.lower(program))
        with tempfile.TemporaryDirectory() as tmp:
            exe = Path(tmp) / 'loop'
            subprocess.run([CC, '-O2', '-x', 'c', '-', '-o', str(exe)], input=code.encode(), check=True)
            with self.assertRaises(subprocess.TimeoutExpired):
                subprocess.run([str(exe)], timeout=1, stdout=subprocess.DEVNULL)


if __name__ == '__main__':
    unittest.main()
