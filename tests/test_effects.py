"""Effects through calls: the claims, the paths behind them, and that no run contradicts a claim."""
import json
import random
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

from compiler import anvil, effects, interpreter, lowering
from compiler.source import Diagnostic, Source
from tests import generate, test_differential
from tests.test_conformance import frontend, load
from tests.test_differential import corpus, python_ir
from tests.test_rust_driver import ANVIL

ALL = {'io', 'arithmetic', 'recursion'}


def summary(text):
    return effects.summarize(lowering.lower(frontend(Source('test.mend', text.encode()))))


def claims(found):
    return {name: set(paths) for name, paths in found.items()}


def deny(text, seed):
    """Put random contracts on the functions. Returns the text and what each function denies."""
    rng, denied = random.Random(seed), {}

    def contract(match):
        denied[match[1]] = rng.sample(sorted(ALL), rng.randint(1, 3)) if rng.random() < 0.2 else []
        return f'@deny({", ".join(denied[match[1]])}) {match[0]}' if denied[match[1]] else match[0]

    return re.sub(r'fn (\w+)', contract, text), denied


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
        if reason != 'index out of range':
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

    def test_an_index_is_not_arithmetic(self):
        self.assertEqual(claims(summary('fn main() { let mut a = [1, 2] let i = 9 a[i] = a[i] }')), {'main': set()})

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

    def test_contracts_reject_exactly_the_programs_that_break_them(self):
        rejected = 0
        for seed in range(400):
            text, denied = deny(call_graph(seed)[0], seed)
            program = frontend(Source('test.mend', text.encode()))
            claimed = claims(effects.summarize(lowering.lower(program)))
            broken = {(name, effect) for name in denied for effect in denied[name] if effect in claimed[name]}
            reported = set()
            with self.subTest(seed=seed):
                try:
                    anvil.to_module(program)
                except Diagnostic as error:
                    reported = {tuple(e.message.split(' but ')[0].split(' denies ')) for e in error.errors}
                self.assertEqual(bool(reported), bool(broken), text)
                self.assertLessEqual(reported, broken, text)
                # What is left out is a consequence: the path to it goes through a reported function.
                for name, effect in broken - reported:
                    path = effects.summarize(lowering.lower(program))[name][effect]
                    self.assertTrue(any(effect in denied[s.function] for s in effects.path(path.next)), text)
            rejected += bool(broken)
        self.assertTrue(100 < rejected < 300, 'most programs give the same answer')

    def test_a_broken_contract_shows_the_way_to_the_cause(self):
        text = """@deny(io, recursion, arithmetic)
fn update(n: i64) { step(n) }
fn step(n: i64) { print(n + 1) update(n) }
fn main() {}
"""
        with self.assertRaises(Diagnostic) as caught:
            anvil.to_module(frontend(Source('test.mend', text.encode())))
        self.assertEqual([(e.message, [note for _, note in e.notes]) for e in caught.exception.errors], [
            ('update denies io but can reach it', ['update calls step', 'step prints']),
            ('update denies recursion but can reach it', ['update calls step, which leads back to update']),
            ('update denies arithmetic but can reach it', ['update calls step', 'step uses +, which may trap'])])
        self.assertEqual(caught.exception.notes[1][0], (text.index('print'), text.index(' update(n) }')))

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
        extra = {f'graph{seed}': deny(call_graph(seed)[0], seed)[0].encode() for seed in range(400)}
        extra.update({f'free{seed}': call_graph(seed)[0].encode() for seed in range(200)})
        extra.update({f'valid{seed}': generate.program(seed).encode() for seed in range(200)})
        results = self.compare(extra, lambda path: python_ir(path, effects.to_json), '--effects')
        self.assertEqual({r['schema'] for r in results[-400:]}, {'anvil-effects/0'})
        self.assertEqual({r['schema'] for r in results[-800:-400]}, {'anvil-effects/0', 'anvil-diagnostic/1'})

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
                    # Checking and interpreting enforce contracts too.
                    bad = Path(tmp) / 'bad.mend'
                    bad.write_text('@deny(io) fn main() { print(1) }')
                    for action in ('check', 'run', 'effects') + (() if command == [ANVIL] else ('interpret',)):
                        done = subprocess.run([*command, action, str(bad)], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                        self.assertEqual((done.returncode, done.stdout), (1, b''), action)
                        self.assertIn(b'main denies io but can reach it', done.stderr)
            path.write_text('fn main() {}')
            done = subprocess.run([ANVIL, 'effects', str(path)], stdout=subprocess.PIPE, check=True)
            self.assertEqual(done.stdout, b'main\n  none\n')


if __name__ == '__main__':
    unittest.main()
