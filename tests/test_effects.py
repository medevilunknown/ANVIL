"""Effects through calls: the claims, the paths behind them, and that no run contradicts a claim."""
import json
import random
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

from compiler import effects, interpreter, lowering
from compiler.source import Source
from tests import generate, test_differential
from tests.test_conformance import frontend, load
from tests.test_differential import corpus, python_ir
from tests.test_rust_driver import ANVIL

ALL = {'io', 'arithmetic', 'recursion'}


def summary(text):
    return effects.summarize(lowering.lower(frontend(Source('test.mend', text.encode()))))


def claims(found):
    return {name: set(paths) for name, paths in found.items()}


def shape(path):
    return [(step.function, step.item.op, step.item.imm if step.item.op == 'call' else None)
            for step in effects.path(path)]


def call_graph(seed):
    """Functions that call each other at random, cycles included. Every call uses up one flag, so runs end."""
    rng = random.Random(seed)
    count = rng.randint(2, 9)
    calls = {n: [rng.randrange(count) for _ in range(rng.choice((0, 1, 1, 2)))] for n in range(count)}
    own = {n: {e for e in ('io', 'arithmetic') if rng.random() < 0.2} for n in range(count)}
    text = ''
    for n in range(count):
        body = ''.join(f'if a {{ f{g}(b, c, d, false) }} ' for g in calls[n])
        body += 'print("x") ' if 'io' in own[n] else ''
        body += 'let x = 1 + 2 ' if 'arithmetic' in own[n] else ''
        text += f'fn f{n}(a: bool, b: bool, c: bool, d: bool) {{ {body}}}\n'
    return text + 'fn main() { f0(true, true, true, true) }', calls, own


class Observer(interpreter.Interpreter):
    """Records what each function really did, itself or through its calls."""

    def __init__(self, program, write, seen):
        super().__init__(program, self.output)
        self.sink, self.seen, self.stack = write, seen, []

    def note(self, effect):
        for name in self.stack:
            self.seen.setdefault(name, set()).add(effect)

    def output(self, data):
        self.note('io')
        self.sink(data)

    def call(self, name, args):
        again = name in self.stack
        self.stack.append(name)
        if again:
            self.note('recursion')
        try:
            return super().call(name, args)
        finally:
            self.stack.pop()

    def fit(self, value, node):
        self.note('arithmetic')
        return super().fit(value, node)

    def trap(self, reason, node):
        self.note('arithmetic')
        super().trap(reason, node)


def observe(program):
    seen = {}
    try:
        interpreter.run(program, lambda data: None, lambda p, write: Observer(p, write, seen))
    except (interpreter.Trap, interpreter.LimitReached):
        pass
    return seen


class Effects(unittest.TestCase):
    def test_paths_are_shortest_and_name_the_cause(self):
        found = summary('''
            fn show(n: i64) { print(n) }
            fn far(n: i64) { show(n) }
            fn main() { far(1) show(-2) let x = 3 % 2 }
            fn quiet(a: bool) -> bool { return !a && a == true }''')
        self.assertEqual(list(found), ['show', 'far', 'main', 'quiet'])
        self.assertEqual(shape(found['main']['io']), [('main', 'call', 'show'), ('show', 'print', None)])
        self.assertEqual(shape(found['main']['arithmetic']), [('main', 'rem', None)])
        self.assertEqual(shape(found['far']['io']), [('far', 'call', 'show'), ('show', 'print', None)])
        self.assertEqual(claims(found)['quiet'], set())

    def test_recursion_is_reported_where_the_circle_closes(self):
        found = summary('''
            fn even(n: bool) { if n { odd(n) } }
            fn odd(n: bool) { leaf() even(n) }
            fn me() { me() }
            fn leaf() {}
            fn main() { leaf() even(true) }''')
        self.assertEqual(claims(found), {'even': {'recursion'}, 'odd': {'recursion'}, 'me': {'recursion'},
                                         'leaf': set(), 'main': {'recursion'}})
        self.assertEqual(shape(found['main']['recursion']), [('main', 'call', 'even'), ('even', 'call', 'odd')])
        self.assertEqual(shape(found['me']['recursion']), [('me', 'call', 'me')])

    def test_conditions_are_not_evaluated(self):
        self.assertEqual(claims(summary('fn main() { if false { print(1) } }')), {'main': {'io'}})

    def test_claims_are_exact_for_random_call_graphs(self):
        for seed in range(300):
            text, calls, own = call_graph(seed)
            reach = {n: set(gs) for n, gs in calls.items()}
            for via in calls:
                for n in calls:
                    if via in reach[n]:
                        reach[n] |= reach[via]
            expected = {}
            for n in calls:
                inside = reach[n] | {n}
                expected[f'f{n}'] = {e for m in inside for e in own[m]} | (
                    {'recursion'} if any(m in reach[m] for m in inside) else set())
            with self.subTest(seed=seed):
                found = claims(summary(text))
                self.assertEqual(found.pop('main'), expected['f0'])
                self.assertEqual(found, expected, text)

    def test_long_call_chains(self):
        n = 5000
        chain = ''.join(f'fn f{i}() {{ f{i + 1}() }} ' for i in range(n))
        found = summary(chain + f'fn f{n}() {{ print(1) }} fn main() {{ f0() }}')
        self.assertEqual(len(shape(found['main']['io'])), n + 2)

    def test_no_run_does_more_than_claimed(self):
        programs = [frontend(load(path)) for path in corpus() if 'reject' not in path.parts]
        texts = [generate.program(seed) for seed in range(200)] + [call_graph(seed)[0] for seed in range(200)]
        programs += [frontend(Source('test.mend', text.encode())) for text in texts]
        total = set()
        for program in programs:
            claimed = claims(effects.summarize(lowering.lower(program)))
            for name, seen in observe(program).items():
                total |= seen
                self.assertLessEqual(seen, claimed[name], f'{name} in {program.source.text}')
        self.assertEqual(total, ALL, 'the programs do not show every effect')


@unittest.skipUnless(shutil.which('cargo'), 'cargo is not installed')
class RustEffects(test_differential.RustParity):
    # Only the comparison helper is wanted, not the inherited tests.
    test_same_trees_and_diagnostics = test_same_types_names_and_semantic_errors = None
    test_same_ir = test_same_c = None

    def test_same_effects(self):
        extra = {f'graph{seed}': call_graph(seed)[0].encode() for seed in range(400)}
        extra.update({f'valid{seed}': generate.program(seed).encode() for seed in range(200)})
        results = self.compare(extra, lambda path: python_ir(path, effects.to_json), '--effects')
        self.assertEqual({r['schema'] for r in results[-600:]}, {'anvil-effects/0'})

    def test_command(self):
        text = '''fn show(n: i64) {
    print(n)
}
fn loop() { loop() }
fn main() {
    show(1 + 2)
}
'''
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'test.mend'
            path.write_text(text)
            for command in ([ANVIL], ['python3', 'compiler/anvil.py']):
                with self.subTest(command):
                    done = subprocess.run([*command, 'effects', str(path)], stdout=subprocess.PIPE, check=True)
                    self.assertEqual(done.stdout.decode(), '''\
show
  io          print at 2:5
loop
  recursion   loop at 4:13, which leads back to loop
main
  io          show at 6:5, print at 2:5
  arithmetic  + at 6:10
''')
                    done = subprocess.run([*command, 'effects', '--json', str(path)], stdout=subprocess.PIPE, check=True)
                    call, shown = text.index('show(1'), text.index('print')
                    main = json.loads(done.stdout)['functions'][2]
                    self.assertEqual(main['name'], 'main')
                    self.assertEqual(main['effects'][0], {'effect': 'io', 'path': [
                        {'function': 'main', 'op': 'call', 'callee': 'show', 'span': [call, call + 11]},
                        {'function': 'show', 'op': 'print', 'callee': None, 'span': [shown, shown + 8]}]})
            path.write_text('fn main() {}')
            done = subprocess.run([ANVIL, 'effects', str(path)], stdout=subprocess.PIPE, check=True)
            self.assertEqual(done.stdout, b'main\n  none\n')


if __name__ == '__main__':
    unittest.main()
