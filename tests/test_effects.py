"""Effects through calls: the claims, the paths behind them, and that no run contradicts a claim."""
import json
import random
import re
import shutil
import subprocess
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from compiler.checker import SYSTEM
from compiler.modules import IS_OPEN, PROBLEM
from compiler import anvil, effects, emit_c, interpreter, lowering, syntax as ast
from compiler.source import Diagnostic, Source
from tests import generate, test_differential
from tests.test_conformance import CC, CORPUS, frontend, load
from tests.test_differential import corpus, python_ir
from tests.test_rust_driver import ANVIL

ALL = {'io', 'arithmetic', 'recursion', 'copy', 'alloc', 'free'}


def summary(text):
    return effects.summarize(lowering.lower(frontend(Source('test.mend', text.encode()))))


def claims(found):
    return {name: set(paths) for name, paths in found.items()}


def check(text):
    return anvil.to_module(frontend(Source('test.mend', text.encode())))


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
    own = {n: {e for e in ('io', 'arithmetic', 'copy', 'alloc') if rng.random() < 0.2} for n in range(count)}
    for effects_here in own.values():
        # The array has an owner in the same function, which ends there.
        if 'alloc' in effects_here:
            effects_here.add('free')
    text = ''
    for n in range(count):
        body = ''.join(f'if a {{ f{g}(b, c, d, false) }} ' for g in calls[n])
        body += 'print("x") ' if 'io' in own[n] else ''
        body += 'let x = 1 + 2 ' if 'arithmetic' in own[n] else ''
        body += 'let p = [1] let q = p ' if 'copy' in own[n] else ''
        body += 'let v = new [2 of 0] ' if 'alloc' in own[n] else ''
        text += f'fn f{n}(a: bool, b: bool, c: bool, d: bool) {{ {body}}}\n'
    return text + 'fn main() { f0(true, true, true, true) }', calls, own


class Observer(interpreter.Interpreter):
    """Records what each function really did, itself or through its calls."""

    def __init__(self, program, write, seen):
        super().__init__(program, self.output)
        self.sink, self.seen, self.stack = write, seen, []
        # Values that have a name, or are part of one. They stay referenced, so no id is used twice.
        self.named = {}

    def note(self, effect):
        for name in self.stack:
            self.seen.setdefault(name, set()).add(effect)

    def name(self, value):
        if isinstance(value, (dict, list)):
            self.named[id(value)] = value
            for part in value.values() if isinstance(value, dict) else value:
                self.name(part)

    def own(self, value):
        """Giving a second name to something that has one takes a copy."""
        if id(value) in self.named:
            self.note('copy')
        value = super().own(value)
        self.name(value)
        return value

    def owned(self, node, env):
        array = super().owned(node, env)
        if isinstance(node, ast.New):
            self.note('alloc')
        return array

    def free(self, array):
        if isinstance(array, interpreter.Array):
            self.note('free')
        super().free(array)

    def close(self, file):
        self.note('io')
        super().close(file)

    def called(self, node, env):
        if node.name in SYSTEM and node.name not in (IS_OPEN, PROBLEM):
            self.note('io')
        return super().called(node, env)

    def hold(self, array):
        self.name(array)
        return super().hold(array)

    def give(self, value):
        if id(value) in self.named:
            self.note('copy')
        return super().give(value)

    def output(self, data):
        self.note('io')
        self.sink(data)

    def call(self, name, args):
        again = name in self.stack
        self.stack.append(name)
        if again:
            self.note('recursion')
        for arg in args:
            self.name(arg)
        try:
            return super().call(name, args)
        finally:
            self.stack.pop()

    def fit(self, value, node):
        if isinstance(value, int):
            self.note('arithmetic')
        return super().fit(value, node)

    def trap(self, reason, node):
        if not reason.startswith(('expected ', 'expectation failed')) and reason not in ('index out of range', 'file is not open', 'file is not open for reading', 'file is not open for writing', 'negative array length', 'number does not fit in u8', 'number does not fit in i64'):
            self.note('arithmetic')
        super().trap(reason, node)


# It inlines, but does not move or remove calls of the allocator. Clang moved the free of a caller into an inlined function.
OPTIMIZED = ['-O2', '-fno-builtin-malloc', '-fno-builtin-free']
# The C compiler calls the first two at the start and end of every function. An allocation counts for all that are running.
WITNESS = '''
#define APART __attribute__((no_instrument_function))
static const struct { void *start; const char *name; } table[] = {%s};
static unsigned char did[sizeof table / sizeof *table];
static void *running[1 << 20];
static long depth;
APART void __cyg_profile_func_enter(void *f, void *from) { (void)from; running[depth++] = f; }
APART void __cyg_profile_func_exit(void *f, void *from) { (void)from, (void)f; depth--; }
APART static void mark(unsigned char what) {
  for (long i = 0; i < depth; i++)
    for (size_t n = 0; n < sizeof did; n++) if (table[n].start == running[i]) did[n] |= what;
}
#ifdef __APPLE__
extern void (*malloc_logger)(uint32_t, uintptr_t, uintptr_t, uintptr_t, uintptr_t, uint32_t);
APART static void seen(uint32_t type, uintptr_t a, uintptr_t b, uintptr_t c, uintptr_t result, uint32_t skip) {
  (void)a, (void)b, (void)c, (void)result, (void)skip;
  mark((type & 2 ? 1 : 0) | (type & 4 ? 2 : 0));
}
#else
void *__libc_malloc(size_t);
void *__libc_calloc(size_t, size_t);
void *__libc_realloc(void *, size_t);
void __libc_free(void *);
APART void *malloc(size_t size) { mark(1); return __libc_malloc(size); }
APART void *calloc(size_t n, size_t size) { mark(1); return __libc_calloc(n, size); }
APART void *realloc(void *old, size_t size) { mark(3); return __libc_realloc(old, size); }
APART void free(void *item) { if (item) mark(2); __libc_free(item); }
#endif
APART static void tell(void) {
  depth = 0;
  for (size_t n = 0; n < sizeof did; n++) fprintf(stderr, "\\n%%s %%d", table[n].name, did[n]);
}
APART int main(int count, char **words) {
#ifdef __APPLE__
  malloc_logger = seen;
#endif
  atexit(tell);
  return program(count, words);
}
'''


def witness(program, folder, name, flags):
    """What each function of a native program did with the memory of the system, as the allocator saw it."""
    code, count = re.subn(r'^int main\(.*\) \{$', 'static int program(int count, char **words) {', emit_c.emit(anvil.to_module(program)), flags=re.M)
    assert count == 1
    code += WITNESS % ', '.join(f'{{(void *)mend_{f.name}, "{f.name}"}}' for f in program.functions)
    exe = Path(folder) / name
    subprocess.run([CC, *flags, '-finstrument-functions', '-x', 'c', '-', '-o', str(exe), '-lm'], input=code.encode(), check=True)
    done = subprocess.run([str(exe)], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=60)
    lines = [line.split() for line in done.stderr.decode().splitlines()[-len(program.functions):]]
    return {name: {effect for bit, effect in ((1, 'alloc'), (2, 'free')) if int(did) & bit} for name, did in lines}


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

    def test_expect_has_no_effect_of_its_own(self):
        found = summary('import expect from system fn a(n: i64) { expect(n > 0) expect(n + 1 > 0) } fn b(n: i64) { expect(n > 0) } fn main() { b(0) }')
        self.assertEqual(claims(found), {'a': {'arithmetic'}, 'b': set(), 'main': set()})

    def test_what_is_a_copy(self):
        start = 'enum C { with(p: P, n: i64), one(n: i64), none } struct P { x: i64, y: i64 } struct Q { on: bool, p: P } fn made(p: P) -> P { return P(x: p.y, y: p.x) } '
        for body, size in (
                ('let b = a', 16), ('let b = a.x', None), ('let b = q.p', 16), ('let b = list[1]', 16),
                ('let b = q', 24), ('let b = list', 32), ('let b = [a, a]', 16), ('let b = [3 of a]', 48),
                ('let b = Q(p: a, on: true)', 16), ('let b = [2 of [3 of 0]]', None), ('let b = [3 of P(x: 1, y: 2)]', None),
                ('let b = made(a)', None), ('made(a)', None), ('let b = made([a][0]).x', 16), ('let b = made(made(a))', None),
                ('a = P(x: 1, y: 2)', None), ('a = q.p', 16), ('a = made(q.p)', None), ('q.p = made(a)', None),
                # The new value needs the old one, so it cannot be made in its place.
                ('a = made(a)', 16), ('a = P(x: a.y, y: a.x)', 16), ('list[0] = made(list[1])', 16),
                ('list = [2 of made(list[0])]', None), ('list = [2 of list[1]]', 32), ('a.x = a.y', None),
                # A block gets copies of the fields of its case.
                ('match C.with(p: P(x: 1, y: 2), n: 1) { with(p, n) { } else { } }', 16), ('match C.with(p: a, n: 1) { none { } else { } }', 16),
                ('match C.none { none { } else { } }', None), ('match C.one(n: 1) { one(n) { } else { } }', None), ('let b = [2 of C.none] let c = b[0]', 32)):
            found = summary(start + 'fn main() { let mut a = P(x: 1, y: 2) let mut q = Q(on: true, p: P(x: 1, y: 2)) '
                                    'let mut list = [2 of P(x: 1, y: 2)] ' + body + ' }')['main']
            with self.subTest(body):
                self.assertEqual(found['copy'].bytes if 'copy' in found else None, size)

    def test_a_result_with_a_name_is_copied(self):
        self.assertEqual(claims(summary('fn f(a: [2 of i64]) -> [2 of i64] { return a } fn main() { let b = f([1, 2]) }')),
                         {'f': {'copy'}, 'main': {'copy'}})

    def test_what_allocates_and_what_frees(self):
        start = 'fn keep(move a: [i64]) { } fn give(move a: [i64]) -> [i64] { return move a } fn look(a: [i64]) { } '
        for body, wanted in (
                ('', {'free'}), ('look(a)', {'free'}), ('look([1, 2])', {'free'}), ('keep(move a)', {'free'}),
                ('let b = [9 of 1] look(b)', {'free'}), ('keep(new a)', {'alloc', 'free', 'copy'}),
                ('let b = give(move a)', {'free'}), ('look(new [0 of 1])', {'alloc', 'free'}),
                ('if false { let b = new [1] }', {'alloc', 'free'})):
            found = claims(summary(start + 'fn f(move a: [i64]) { ' + body + ' } fn main() { }'))
            with self.subTest(body):
                self.assertEqual(found['f'], wanted)
        self.assertEqual((found['keep'], found['give'], found['look']), ({'free'}, set(), set()))
        # What it makes goes to the caller. In a loop without end, no owner ends.
        found = claims(summary('fn made() -> [i64] { return new [1] } fn f() -> [i64] { let a = made() return move a } '
                               'fn main() { let a = f() }'))
        self.assertEqual(found, {'made': {'alloc'}, 'f': {'alloc'}, 'main': {'alloc', 'free'}})

    def test_a_structure_that_owns_an_array(self):
        start = ('struct T { a: [i64], n: i64 } struct D { t: T, p: [2 of i64] } fn keep(move t: T) { } fn give(move t: T) -> T { return t } '
                 'fn look(t: T) { } fn made() -> T { return T(a: new [1 of 2], n: 1) } ')
        for body, wanted in (
                ('', {'free'}), ('look(t)', {'free'}), ('keep(move t)', {'free'}), ('let v = give(move t)', {'free'}),
                ('u.n = t.n', {'free'}), ('u.a[0] = 1', {'free'}), ('u = give(move t)', {'free'}),
                ('u.a = new t.a', {'free', 'alloc', 'copy'}), ('u = made()', {'free', 'alloc'}),
                ('let p = [1, 2] let d = D(t: move t, p: p)', {'free', 'copy'})):
            found = claims(summary(start + 'fn f(move t: T, mut u: T) { ' + body + ' } fn main() { }'))
            with self.subTest(body):
                self.assertEqual(found['f'], wanted)
        self.assertEqual((found['keep'], found['give'], found['look'], found['made']), ({'free'}, set(), set(), {'alloc'}))

    def test_the_notes_name_the_array_that_ends(self):
        text = '''fn smooth(mut x: [i64]) {
    let old = new x
    if x.len > 1 { return }
    x[0] = old[0]
}
@deny(alloc, free) fn update(mut x: [i64]) { smooth(mut x) }
@deny(free) fn again(move a: [i64], move b: [i64]) -> [i64] {
    let mut c = move a
    c = move b
    return move c
}
@deny(free) fn short() -> i64 {
    return new [1, 2].len
}
fn main() {}
'''
        text = text.replace('return new [1, 2].len', 'return size(new [1, 2])') + 'fn size(a: [i64]) -> i64 { return a.len }'
        with self.assertRaises(Diagnostic) as caught:
            check(text)
        errors = [(e.message, [(note, Source('t', text.encode()).position(span[0] if isinstance(span, tuple) else span.start)[0])
                               for span, note in e.notes]) for e in caught.exception.errors]
        self.assertEqual(errors, [
            ('update denies alloc but can reach it', [('update calls smooth', 6), ('smooth makes a new array', 2)]),
            ('update denies free but can reach it', [('update calls smooth', 6), ('smooth frees old', 3)]),
            ('again denies free but can reach it', [('again frees c', 9)]),
            ('short denies free but can reach it', [('short frees an array without a name', 13)])])

    def test_the_notes_name_the_field_that_ends(self):
        for body, reason in (('d.t.a = new [1]', 'f frees d.t.a'), ('d.t = made()', 'f frees d.t'), ('d = D(t: made())', 'f frees d'),
                             ('let u = made()', 'f frees u'), ('look(made())', 'f frees an array without a name')):
            with self.subTest(body), self.assertRaises(Diagnostic) as caught:
                check('struct T { a: [i64] } struct D { t: T } fn made() -> T { return T(a: new [1]) } fn look(t: T) { } '
                      f'@deny(free) fn f(mut d: D) {{ {body} }} fn main() {{ }}')
            self.assertEqual([note for _, note in caught.exception.errors[0].notes], [reason])

    def test_a_denied_copy_says_how_large_it_is(self):
        text = '''fn turned(b: [4 of [4 of i64]]) -> [4 of [4 of i64]] { return [b[3], b[2], b[1], b[0]] }
@deny(copy) fn step(b: [4 of [4 of i64]]) { let mut c = [4 of [4 of 0]] c = turned(b) }
@deny(copy) fn again(b: i64) { let mut p = [b, 2] p = [p[1], p[0]] }
fn main() {}'''
        with self.assertRaises(Diagnostic) as caught:
            anvil.to_module(frontend(Source('test.mend', text.encode())))
        self.assertEqual([(e.message, [note for _, note in e.notes]) for e in caught.exception.errors], [
            ('step denies copy but can reach it', ['step calls turned', 'turned copies 32 bytes']),
            ('again denies copy but can reach it', ['again copies 16 bytes, because the new value uses the old one'])])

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

    def test_a_conversion_is_not_arithmetic(self):
        found = summary('fn f(n: i64) -> u8 { return u8(n) } fn main() { let b = f(300) let n = i64(b) }')
        self.assertEqual((found['f'], found['main']), ({}, {}))
        found = summary('fn f(n: i64) -> u8 { return u8(n + 1) } fn main() { }')
        self.assertEqual(set(found['f']), {'arithmetic'})

    def test_fractions_are_not_checked_arithmetic(self):
        found = summary('fn f(x: f64) -> i64 { return i64(-x * 2.0 / f64(3) + 1.0) } fn main() { }')
        self.assertEqual(found['f'], {})

    def test_long_call_chains(self):
        n = 5000
        chain = ''.join(f'fn step{i}() {{ step{i + 1}() }} ' for i in range(n))
        found = summary(chain + f'fn step{n}() {{ print(1) }} fn main() {{ step0() }}')
        self.assertEqual(len(shape(found['main']['io'])), n + 2)

    def test_no_run_does_more_than_claimed(self):
        programs = [frontend(load(path)) for path in corpus() if not {'reject', 'modules', 'library', 'packages'} & set(path.parts)]
        texts = [generate.program(seed) for seed in range(200)] + [call_graph(seed)[0] for seed in range(200)]
        programs += [frontend(Source('test.mend', text.encode())) for text in texts]
        total = set()
        for program in programs:
            claimed = claims(effects.summarize(lowering.lower(program)))
            for name, seen in observe(program).items():
                total |= seen
                self.assertLessEqual(seen, claimed[name], f'{name} in {program.source.text}')
        self.assertEqual(total, ALL, 'the programs do not show every effect')


    def test_no_native_run_allocates_more_than_claimed(self):
        paths = [path for path in sorted((CORPUS / 'run').glob('*.mend')) if 'new' in path.read_text()]
        texts = [text for text in map(generate.program, range(60)) if 'new ' in text][:20]
        texts += [call_graph(seed)[0] for seed in range(20)]
        programs, found = [*map(frontend, map(load, paths)), *(frontend(Source('test.mend', text.encode())) for text in texts)], []
        with tempfile.TemporaryDirectory() as tmp, ThreadPoolExecutor(4) as pool:
            jobs = [pool.submit(witness, program, tmp, f'p{n}', (OPTIMIZED if n % 2 else ['-O0'])) for n, program in enumerate(programs)]
            for program, job in zip(programs, jobs):
                claimed = claims(effects.summarize(lowering.lower(program)))
                self.assertEqual(set(job.result()), set(claimed))
                for name, did in job.result().items():
                    found += did
                    self.assertLessEqual(did, claimed[name], f'{name} in {program.source.text}')
        self.assertGreater(min(found.count('alloc'), found.count('free')), 50, 'too little was seen')

    def test_the_memory_of_the_caller_is_enough(self):
        """The example of Mend RFC 0006: the first version allocates in every frame, the second one never."""
        hidden = (CORPUS / 'reject/contract_alloc.mend').read_text().replace('@deny(alloc)\n', '')
        hidden = hidden.replace('@deny(io, alloc)\n', '').replace('fn main() {}', 'fn main() { let mut x = [8 of 3] update(mut x) }')
        fixed = (CORPUS / 'run/contract_alloc.mend').read_text()
        with tempfile.TemporaryDirectory() as tmp:
            did = [witness(frontend(Source('t', text.encode())), tmp, 'update', ['-O0'])['update'] for text in (hidden, fixed)]
        self.assertEqual(did, [{'alloc', 'free'}, set()])


class Graph(unittest.TestCase):
    TEXT = '''@deny(io, copy)
fn area(w: i64, h: i64) -> i64 {
    log(w)
    log(h)
    return w * h
}
fn log(n: i64) { print(n) }
fn main() { print(area(3, 4)) }
'''

    def graph(self, text):
        return effects.to_graph(*anvil.unchecked(frontend(Source('test.mend', text.encode()))))

    def test_broken_contract(self):
        graph = self.graph(self.TEXT)
        self.assertEqual((graph['schema'], graph['file']), ('anvil-graph/0', 'test.mend'))
        area, log, main = graph['functions']
        self.assertEqual((area['name'], area['line'], area['column'], area['result']), ('area', 2, 4, 'i64'))
        self.assertEqual(area['params'], [{'name': 'w', 'type': 'i64'}, {'name': 'h', 'type': 'i64'}])
        self.assertEqual((log['result'], log['denies'], log['calls']), (None, [], []))
        self.assertEqual([(d['effect'], d['line'], d['column'], d['kept']) for d in area['denies']],
                         [('io', 1, 7, False), ('copy', 1, 11, True)])
        # One entry for each function called, with every place that calls it.
        self.assertEqual([(c['callee'], [(s['line'], s['column']) for s in c['sites']]) for c in area['calls']],
                         [('log', [(3, 5), (4, 5)])])
        self.assertEqual([c['callee'] for c in main['calls']], ['area'])
        io = area['effects'][0]
        self.assertEqual((io['effect'], [(s['function'], s['reason'], s['line']) for s in io['path']]),
                         ('io', [('area', 'area calls log', 3), ('log', 'log prints', 7)]))
        with self.assertRaises(Diagnostic) as caught:
            check(self.TEXT)
        self.assertEqual(graph['errors'], caught.exception.to_json()['errors'])

    def test_contracts_agree_with_the_checker(self):
        broken = 0
        for seed in range(150):
            text = deny(call_graph(seed)[0], seed)[0]
            graph = self.graph(text)
            try:
                check(text)
                errors = []
            except Diagnostic as error:
                errors = error.to_json()['errors']
            self.assertEqual(graph['errors'], errors, text)
            # A function on the way that denies the same effect has the error, so there can be fewer errors.
            failed = [d for f in graph['functions'] for d in f['denies'] if not d['kept']]
            self.assertEqual(bool(failed), bool(errors), text)
            self.assertGreaterEqual(len(failed), len(errors), text)
            for f in graph['functions']:
                self.assertEqual({d['effect'] for d in f['denies'] if not d['kept']},
                                 {d['effect'] for d in f['denies']} & {e['effect'] for e in f['effects']}, text)
            broken += bool(errors)
        self.assertGreater(broken, 20)
        self.assertLess(broken, 150)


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

    def test_same_graphs(self):
        extra = {f'graph{seed}': deny(call_graph(seed)[0], seed)[0].encode() for seed in range(400)}
        extra.update({f'valid{seed}': generate.program(seed).encode() for seed in range(200)})
        extra['wide'] = 'fn b() { print("é日本") } @deny(io) fn a() { print("日本") b() } fn main() { a() a() }'.encode()

        def python(path):
            try:
                return effects.to_graph(*anvil.unchecked(frontend(load(path))))
            except Diagnostic as error:
                return error.to_json()

        results = self.compare(extra, python, '--graph')
        self.assertEqual({r['schema'] for r in results[-601:]}, {'anvil-graph/0'})

    def test_graph_command(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'test.mend'
            for command in ([ANVIL], ['python3', 'compiler/anvil.py']):
                with self.subTest(command):
                    path.write_text(Graph.TEXT)
                    # A broken contract is part of the answer, not a reason to give none.
                    done = subprocess.run([*command, 'graph', str(path)], stdout=subprocess.PIPE, check=True)
                    graph = json.loads(done.stdout)
                    self.assertEqual((graph['file'], len(graph['errors'])), (str(path), 1))
                    path.write_text('fn main() { x }')
                    done = subprocess.run([*command, 'graph', str(path)], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                    self.assertEqual((done.returncode, done.stdout), (1, b''))

    def test_command(self):
        text = '''fn show(n: i64) {
    print(n)
}
fn loop() { loop() }
fn main() {
    show(1 + 2)
    let a = [1, 2]
    let b = a
    let c = new a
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
  copy        copy of 16 bytes at 8:13
  alloc       new at 9:13
  free        free of c at 10:1
''')
                    done = subprocess.run([*command, 'effects', '--json', str(path)], stdout=subprocess.PIPE, check=True)
                    call, shown = text.index('show(1'), text.index('print')
                    main = json.loads(done.stdout)['functions'][2]
                    self.assertEqual(main['name'], 'main')
                    self.assertEqual(main['effects'][0], {'effect': 'io', 'path': [
                        {'function': 'main', 'op': 'call', 'callee': 'show', 'bytes': None, 'span': [call, call + 11]},
                        {'function': 'show', 'op': 'print', 'callee': None, 'bytes': None, 'span': [shown, shown + 8]}]})
                    self.assertEqual(main['effects'][2]['path'][0]['bytes'], 16)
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
