"""Run every corpus program through the frontend, reference interpreter, IR validator and native path."""
import os
import shutil
import subprocess
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from compiler import anvil, checker, emit_c, interpreter, lowering, parsing
from compiler.source import Diagnostic, Source

CORPUS = Path(__file__).parent / 'conformance'
CC = shutil.which(os.environ.get('CC', 'cc'))
STRICT = ['-std=c11', '-pedantic', '-Wall', '-Wextra', '-Werror',
          # Unused names and endless recursion in Mend source are not C bugs.
          '-Wno-unused', '-Wno-unused-parameter', '-Wno-overlength-strings', '-Wno-infinite-recursion']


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


def native(program, flags=(), stack=None):
    """stack is a limit in KiB. Without one, the size depends on the system."""
    module = anvil.to_module(program)
    with tempfile.TemporaryDirectory() as tmp:
        exe = Path(tmp) / 'program'
        subprocess.run([CC, *STRICT, *flags, '-x', 'c', '-', '-o', str(exe)],
                       input=emit_c.emit(module).encode(), check=True)
        limit = ['sh', '-c', f'ulimit -s {stack} && exec "$0"'] if stack else []
        done = subprocess.run([*limit, str(exe)], stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=20)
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
                    anvil.to_module(frontend(load(path)))
                found = ['%s %d:%d' % (e.code, *e.position) for e in caught.exception.errors]
                self.assertEqual(found, expected, caught.exception.render())

    def test_deep_recursion_traps(self):
        # Work after the call, so the C compiler cannot turn it into a loop.
        one = 'fn f(n: i64) -> i64 {\n  if n == 0 { return 0 }\n  return 1 + f(n - 1)\n}\n'
        two = 'fn g(n: i64) -> i64 { return 1 + f(n) }\n' + one.replace('1 + f(', '1 + g(')
        cases = {
            'endless': (one + 'fn main() { print("before") print(f(-1)) }', b'before\n', '3:14'),
            'mutual': (two + 'fn main() { print(f(-1)) }', b'', None),
            'main': ('fn main() { main() print(1) }', b'', '1:13'),
            'fits': (one + 'fn main() { print(f(20000)) }', b'20000\n', ''),
        }
        # A leaf with a large frame may use the space that calls leave free.
        lets = ' '.join(f'let a{n} = n + {n}' for n in range(2000))
        cases['large_leaf'] = (f'fn leaf(n: i64) -> i64 {{ {lets} return a1999 }}\n' + one.replace('return 0 }', 'return leaf(1) }')
                               .replace('1 + f(', 'leaf(n) + f(') + 'fn main() { print(f(-1)) }', b'', None)
        jobs = [(name, flag) for name in cases for flag in ('-O0', '-O2')]
        with ThreadPoolExecutor(4) as pool:
            results = pool.map(lambda job: native(frontend(Source('t', cases[job[0]][0].encode())), [job[1]]), jobs)
            for (name, flag), (out, status, error) in zip(jobs, results):
                _, expected, position = cases[name]
                with self.subTest(name, flag=flag):
                    self.assertEqual((out, status), (expected, 0 if position == '' else 101), error)
                    if position is None:
                        self.assertRegex(error, r'^trap: too many nested calls at \d+:\d+$')
                    else:
                        self.assertEqual(error, position and f'trap: too many nested calls at {position}')

    def test_arrays_that_do_not_fit_the_stack_trap(self):
        big = 'fn big(n: i64) -> i64 { let a = [%d of n] return a[n] }\n'
        choose = 'fn f(n: i64) -> i64 { if n == 0 { return big(1) } return n }\n'
        nested = 'fn f(n: i64, a: [%d of i64]) -> i64 { if n == 0 { return a[0] } return 1 + f(n - 1, [%d of n]) }\n'
        cases = {
            'main': ('fn main() { print("before") let a = [16777216 of 1] print(a[5]) }', b'', 'arrays', 'fn main'),
            'leaf': (big % 16777216 + 'fn main() { print("before") print(big(1)) }', b'before\n', 'arrays', 'big(1)) }'),
            # Either array fits alone, but not both.
            'together': (big % 450000 + 'fn main() { let a = [400000 of 2] print(a[0]) print(big(1)) }', b'2\n', 'arrays', 'big(1)) }'),
            # A function is not charged for a large one that it calls only sometimes.
            'not_called': (big % 16777216 + choose + 'fn main() { print(f(3)) }', b'3\n', None, ''),
            'called': (big % 16777216 + choose + 'fn main() { print(f(0)) }', b'', 'arrays', 'big(1) }'),
            'result': ('fn big() -> [9000000 of bool] { return [9000000 of true] }\n'
                       'fn main() { print(1) print(big()[7]) }', b'', 'arrays', 'fn main'),
            'fits': (big % 100000 + 'fn main() { let a = [100000 of 2] print(big(1) + a[99999]) }', b'3\n', None, ''),
            'nested_large': (nested % (1000, 1000) + 'fn main() { print(f(100000, [1000 of 0])) }', b'', 'arrays', 'f(n -'),
            'nested_small': (nested % (4, 4) + 'fn main() { print(f(1000000, [4 of 0])) }', b'', 'calls', 'f(n -'),
        }
        reasons = {'arrays': 'arrays do not fit on the stack', 'calls': 'too many nested calls'}
        jobs = [(name, flag) for name in cases for flag in ('-O0', '-O2')]
        with ThreadPoolExecutor(4) as pool:
            results = pool.map(lambda job: native(frontend(Source('t', cases[job[0]][0].encode())), [job[1]], 8176), jobs)
            for (name, flag), found in zip(jobs, results):
                text, out, reason, place = cases[name]
                position = '%d:%d' % Source('t', text.encode()).position(text.index(place))
                with self.subTest(name, flag=flag):
                    trap = f'trap: {reasons[reason]} at {position}' if reason else ''
                    self.assertEqual(found, (out, 101 if reason else 0, trap))

    def test_call_depth_follows_the_stack_size(self):
        text = 'fn f(n: i64) -> i64 { if n == 0 { return 0 } return 1 + f(n - 1) } fn main() { print(f(20000)) }'
        code = emit_c.emit(lowering.lower(frontend(Source('t', text.encode()))))
        with tempfile.TemporaryDirectory() as tmp:
            exe = Path(tmp) / 'program'
            # Optimizers can fit these calls into very little stack.
            subprocess.run([CC, '-O0', '-x', 'c', '-', '-o', str(exe)], input=code.encode(), check=True)
            for size, status in ((256, 101), (8176, 0)):
                with self.subTest(size=size):
                    done = subprocess.run(['sh', '-c', f'ulimit -s {size} && exec "$0"', str(exe)],
                                          stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                    self.assertEqual(done.returncode, status, done.stderr)

    def test_calls_to_leaves_are_not_checked(self):
        def code(text):
            return emit_c.emit(lowering.lower(frontend(Source('t', text.encode()))))
        self.assertNotIn('anvil_call', code('fn leaf() { print(1) } fn main() { leaf() }'))
        nested = code('fn leaf() {} fn f() { leaf() } fn main() { f() leaf() }')
        self.assertEqual(nested.count('  anvil_call('), 1)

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
