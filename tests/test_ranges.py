"""Checks that are left out can never fail."""
import itertools
import os
import random
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from compiler import anvil, checker, emit_c, interpreter, parsing, ranges
from compiler.layout import any_length, owned_by, owned_parts, split_array, target
from compiler.source import Source
from tests import generate

ROOT = Path(__file__).resolve().parent.parent
EDGES = [ranges.LOW, ranges.LOW + 1, -3, -2, -1, 0, 1, 2, 3, 7, ranges.HIGH - 1, ranges.HIGH]


def module(text):
    return anvil.unchecked(checker.check(parsing.parse(Source('test.mend', text.encode()))))[1]


def kept(text):
    """The checks of all functions that are still made, as they appear in the C code."""
    code = emit_c.emit(module(text)).split('\nint main(void)')[0]
    bodies = code[code.index('mend_main(void);'):]
    return re.findall(r'anvil_(add|sub|mul|div|rem|neg|index|narrow|truncate)\(', bodies)


class Stop(Exception):
    """A trap."""


class Endless(Stop):
    """Too many steps."""


class Machine:
    """Run IR with every check, and complain if one fails that was said to be unnecessary.

    A reference is a list with one value in it for each part, and the number of the part.
    """

    def __init__(self, text):
        self.module = module(text)
        self.functions = {f.name: (f, ranges.unneeded(f)) for f in self.module.functions}
        self.fields = {s.name: [f.ty for f in s.fields] for s in self.module.structs}
        self.owning = owned_by(self.fields)
        self.steps = self.left_out = self.arrays = 0

    def new(self, ty):
        if any_length(ty):
            return None
        if split_array(ty):
            length, element = split_array(ty)
            return [self.new(element) for _ in range(length)]
        if any_length(ty):
            return None
        return [self.new(f) for f in self.fields[ty]] if ty in self.fields else {'bool': False, 'str': '', 'f64': 0.0}.get(ty, 0)

    def release(self, place, ty):
        """Free every array in what a reference refers to."""
        for way in owned_parts(ty, self.owning):
            inside, last = place
            for number in way:
                inside, last = inside[last], number
            assert inside[last] is not None, 'freed twice'
            inside[last] = None
            self.arrays -= 1

    def copied(self, value):
        return [self.copied(v) for v in value] if isinstance(value, list) else value

    def call(self, name, args, depth=0):
        if depth > 50:
            raise Stop
        f, unneeded = self.functions[name]
        given = f.params + (1 if len(args) > f.params else 0)
        assert len(args) == given
        slots = [[a] for a in args[:f.params]] + [[self.new(s.ty)] for s in f.slots[f.params:]]
        types, r, block = {}, {}, 0
        while True:
            for item in f.blocks[block].instructions:
                self.steps += 1
                if self.steps > 20_000:
                    raise Endless
                types[item.dst] = item.ty
                a = [r[n] for n in item.args]
                value = self.instruction(item, a, slots, f, types, args, depth, item.dst in unneeded)
                if item.dst is not None:
                    r[item.dst] = value
            end = f.blocks[block].terminator
            if end.kind == 'return':
                return r[end.args[0]] if end.args else None
            block = end.targets[0 if end.kind == 'jump' or r[end.args[0]] else 1]

    def where(self, slots, slot, f):
        """A parameter with parts is a reference already, unless it takes an array of any length."""
        lent = slot < f.params and not (f.takes[slot] and any_length(f.slots[slot].ty))
        return slots[slot][0] if lent else (slots[slot], 0)

    def instruction(self, item, a, slots, f, types, args, depth, left_out):
        op = item.op
        if op == 'const':
            return item.imm
        if op == 'load':
            return slots[item.imm][0]
        if op == 'store':
            slots[item.imm][0] = a[0]
        elif op == 'address':
            return self.where(slots, item.imm, f)
        elif op == 'take':
            slots[item.imm], (value,) = [None], slots[item.imm]
            return value
        elif op == 'free':
            self.release(self.where(slots, item.imm, f), f.slots[item.imm].ty)
        elif op == 'drop':
            self.release(a[0], target(types[item.args[0]]))
        elif op == 'put':
            a[0][0][a[0][1]][item.imm] = a[1]
        elif op == 'get':
            whole = a[0][0][a[0][1]]
            value, whole[item.imm] = whole[item.imm], None
            return value
        elif op == 'empty':
            whole, ty = a[0][0][a[0][1]], self.fields[target(types[item.args[0]])][item.imm]
            for way in owned_parts(ty, self.owning):
                inside, last = whole, item.imm
                for number in way:
                    inside, last = inside[last], number
                assert inside[last] is None, 'lost'
                inside[last] = []
                self.arrays += 1
        elif op == 'move':
            a[0][0][a[0][1]] = a[1][0][a[1][1]]
            a[1][0][a[1][1]] = self.new(target(types[item.args[1]]))
        elif op == 'new':
            value = a[1][0][a[1][1]] if isinstance(a[1], tuple) else a[1]
            if a[0] < 0:
                raise Stop
            self.arrays += 1
            return [self.copied(value) for _ in range(a[0])]
        elif op == 'clone':
            self.arrays += 1
            return self.copied(a[0][0][a[0][1]])
        elif op == 'result':
            return args[-1]
        elif op == 'part':
            return a[0][0][a[0][1]], item.imm
        elif op == 'read':
            return a[0][0][a[0][1]]
        elif op == 'write':
            a[0][0][a[0][1]] = a[1]
        elif op == 'copy':
            a[0][0][a[0][1]] = self.copied(a[1][0][a[1][1]])
        elif op == 'fill':
            whole = a[0][0][a[0][1]]
            value = a[1][0][a[1][1]] if isinstance(a[1], tuple) else a[1]
            whole[:] = [self.copied(value) for _ in whole]
        elif op == 'call':
            return self.call(item.imm, a, depth + 1)
        elif op in ('eq', 'ne', 'lt', 'le', 'gt', 'ge'):
            return {'eq': a[0] == a[1], 'ne': a[0] != a[1], 'lt': a[0] < a[-1], 'le': a[0] <= a[-1],
                    'gt': a[0] > a[-1], 'ge': a[0] >= a[-1]}[op]
        elif op in ('widen', 'view'):
            return a[0]
        elif op == 'bytes':
            return [list(a[0].encode('utf8'))], 0
        elif op == 'length':
            return len(a[0][0][a[0][1]])
        elif op == 'narrow':
            return self.checked(item, left_out, 0 <= a[0] <= 255, a[0])
        elif op == 'truncate':
            fits = -2.0 ** 63 <= a[0] < 2.0 ** 63
            return self.checked(item, left_out, fits, int(a[0]) if fits else None)
        elif op == 'round':
            return float(a[0])
        elif op in ('fadd', 'fsub', 'fmul', 'fdiv', 'fneg', 'fsqrt'):
            return {'fadd': lambda x, y: x + y, 'fsub': lambda x, y: x - y, 'fmul': lambda x, y: x * y,
                    'fdiv': interpreter._divide, 'fneg': lambda x: -x, 'fsqrt': interpreter._square_root}[op](*a)
        elif op == 'not':
            return not a[0]
        elif op == 'index':
            length = len(a[0][0][a[0][1]])
            return self.checked(item, left_out, 0 <= a[1] < length, (a[0][0][a[0][1]], a[1]))
        elif op != 'print':
            value = exact(op, *a)
            return self.checked(item, left_out, value is not None and ranges.LOW <= value <= ranges.HIGH, value)

    def checked(self, item, left_out, holds, value):
        self.left_out += left_out
        if not holds:
            if left_out:
                raise AssertionError(f'{item.op} at {self.module.source.position(item.span.start)} fails')
            raise Stop
        return value


def exact(op, a, b=0):
    """The result without a limit on its size. None if there is none, or if C has none."""
    if op in ('div', 'rem') and (b == 0 or (a, b) == (ranges.LOW, -1)):
        return None
    quotient = 0 if op not in ('div', 'rem') else abs(a) // abs(b) * (1 if (a < 0) == (b < 0) else -1)
    return {'add': a + b, 'sub': a - b, 'mul': a * b, 'neg': -a, 'div': quotient, 'rem': a - quotient * b}[op]


def loops(seed):
    """A program with loops, comparisons and an array, all about a few numbers."""
    pick = random.Random(seed)
    names = ['a', 'b', 'c']

    def number():
        near = pick.choice([0, 0, 0, 5, 10, 2 ** 63 - 1, -2 ** 63])
        return str(min(max(near + pick.randint(-3, 3), -2 ** 63), 2 ** 63 - 1))

    def value():
        kind = pick.random()
        if kind < .3:
            return number()
        if kind < .6:
            return pick.choice(names)
        if kind < .68:
            return f'list[{value()} + 0]'
        if kind < .72:
            return f'-({value()})'
        if kind < .75:
            return 'list.len'
        if kind < .8:
            return f'i64(u8(0 + {value()}))'
        if kind < .84:
            return f'i64(u8({value()} % 256))'
        return f'({value()} {pick.choice("+++---*/%")} {value()})'

    def condition(depth=2):
        kind = pick.random()
        if depth and kind < .25:
            return f'({condition(depth - 1)} {pick.choice(["&&", "||"])} {condition(depth - 1)})'
        if kind < .35:
            return f'!({condition(0)})'
        left = pick.choice(names) if pick.random() < .8 else value()
        return f'{left} {pick.choice(["<", "<", "<=", ">", ">=", "==", "!="])} {pick.choice([number(), number(), value()])}'

    def statements(depth):
        lines = []
        for _ in range(pick.randint(1, 4)):
            name, kind = pick.choice(names), pick.random()
            if depth and kind < .3:
                step = pick.choice([f'{name} = {name} {pick.choice("+-")} {pick.randint(1, 3)}', f'{name} = {value()}'])
                lines += [f'while {name} {pick.choice(["<", "<=", ">", ">=", "!="])} {number()} {{',
                          *statements(depth - 1), step, '}']
            elif depth and kind < .6:
                lines += [f'if {condition()} {{', *statements(depth - 1), '}']
                if pick.random() < .5:
                    lines += ['else {', *statements(depth - 1), '}']
            elif kind < .7:
                lines.append(f'list[{value()} + 0] = {value()}')
            else:
                lines.append(f'{name} = {value()}')
        return lines

    return '\n'.join(['fn step(mut list: %s, n: i64) -> i64 {' % pick.choice(['[10 of i64]', '[i64]']),
                      *(f'let mut {name} = {pick.choice([number(), "n"])}' for name in names),
                      *statements(3), f'return {value()}', '}',
                      'fn main() {', 'let mut list = [10 of 1]',
                      *(f'print(step(mut list, {n}))' for n in (number(), number())), '}'])



def lengths(seed):
    """A program about arrays with any length, which it compares with numbers, follows with counters and replaces."""
    pick = random.Random(seed)
    names, arrays = ['i', 'j', 'n'], ['a', 'b', 'own', 'two', 't.list', 't.more', 's.bytes']
    texts = ['""', '"a"', '"abcd"', '"h\u00e9"']

    def size():
        return pick.choice([pick.choice(arrays) + '.len', pick.choice(arrays) + '.len', *names, str(pick.randint(0, 5))])

    def near(value):
        return value if pick.random() < .6 else f'{value} {pick.choice("+-")} {pick.randint(1, 2)}'

    def use(array, at, value='i'):
        return f'print({array}[{at}])' if array == 's.bytes' else f'{array}[{at}] = {value}'

    def element(array, at):
        return f'i64({array}[{at}])' if array == 's.bytes' else f'{array}[{at}]'

    def fresh():
        # Without a limit, a program could need too much memory.
        return f'new [some({near(size())}) of 1]' if pick.random() < .5 else f'new [{pick.choice(["a.len", "own.len", "3", "4"])} of 1]'

    def changes():
        return [f'own = {fresh()}', f'two = {fresh()}', f't.list = {fresh()}', f't.more = {fresh()}', 'change(mut t, n)', 'change(mut t, 0)',
                't = Text(list: new a, more: new own)', f's = {pick.choice(texts)}', 'let old = move own own = move two two = move old']

    def tested(name, array):
        """Test an index, maybe change something that matters, and use the index."""
        short = f'new [{pick.randint(0, 2)} of 1]'
        replaced = {'own': [f'own = {short}', 'let old = move own own = move two two = move old'], 'two': [f'two = {short}'],
                    't.list': [f't.list = {short}', 'change(mut t, 0)', f't = Text(list: {short}, more: new own)'],
                    't.more': [f't.more = {short}', f't = Text(list: new a, more: {short})'],
                    's.bytes': [f's = {pick.choice(texts)}']}.get(array, [''])
        between = pick.choice(['', pick.choice(replaced), pick.choice(replaced), f'{name} = {name} + {pick.randint(1, 3)}', f'{name} = {near(size())}'])
        below, start = f'{near(name)} {pick.choice(["<", "<", "<="])} {array}.len', pick.choice(['', '', f'{name} = {pick.randint(0, 4)}'])
        fits = f'{name} >= 0 && {below}'
        used = use(pick.choice([array] * 5 + arrays), near(name))
        return [start, *pick.choice([
            [f'if {fits} {{', between, used, '}'], [f'if {fits} {{', between, used, '}'],
            [f'if {name} >= 0 {{', f'fits = {below}', between, 'if fits {', used, '}', '}'],
            [f'fits = {condition(0)}', f'fits = {fits}', between, 'if fits {', used, '}'],
            [f'if {name} >= 0 {{', f'fits = {below}', f'fits = {condition(0)}', 'if fits {', used, '}', '}']])]

    def condition(depth=2):
        if depth and pick.random() < .4:
            return f'({condition(depth - 1)} {pick.choice(["&&", "||"])} {condition(depth - 1)})'
        text = f'{near(pick.choice(names))} {pick.choice(["<", "<", "<=", ">", ">=", "==", "!="])} {near(size())}'
        return f'!({text})' if pick.random() < .2 else text

    def statements(depth):
        lines = []
        for _ in range(pick.randint(1, 4)):
            name, other, array, kind = pick.choice(names), pick.choice(names), pick.choice(arrays), pick.random()
            if depth and kind < .25:
                step = pick.choice([f'{name} = {name} + 1'] * 3 + [f'{name} = {name} + 1 {other} = {other} + 1', f'{name} = {near(size())}'])
                lines += [pick.choice([f'{name} = 0', f'{name} = {other}', '']),
                          f'while {name} {pick.choice(["<", "<", "<=", "!="])} {near(size())} {pick.choice(["", "&& " + condition(0)])} {{',
                          *statements(depth - 1), step, '}']
            elif depth and kind < .45:
                lines += [f'if {condition()} {{', *statements(depth - 1), pick.choice(['', '', 'return i']), '}']
            elif kind < .75:
                lines += tested(name, array)
            elif kind < .78:
                lines.append(use(array, near(name), element(pick.choice(arrays), near(other))))
            elif kind < .87:
                lines.append(f'{name} = {near(size())}')
            else:
                lines.append(pick.choice(changes()))
        # The same name can be used only once in a function.
        return [line.replace('old', f'old{pick.getrandbits(40)}') for line in lines]

    return '\n'.join(['struct Text { list: [i64], more: [i64] }',
                      'fn some(n: i64) -> i64 { if n < 0 { return 0 } if n > 9 { return 9 } return n }',
                      f'fn change(mut t: Text, n: i64) {{ {pick.choice(["t.list = new [some(n) of 2]"] * 2 + ["t.more = new [1 of 2]"])} }}',
                      'fn step(mut a: [i64], mut b: [i64], n0: i64) -> i64 {',
                      f'let mut i = {pick.choice(["0", "0", "n0"])} let mut j = {pick.choice(["0", "0", "a.len"])} let mut n = n0 let mut fits = false',
                      'let mut own = new [a.len of 0] let mut two = new [2 of 0] let mut t = Text(list: new [5 of 0], more: new b)',
                      f'let mut s = {pick.choice(texts)}',
                      *statements(3), 'return i + j', '}',
                      'fn main() {', *(f'if true {{ let mut a = [{pick.randint(1, 6)} of 1] let mut b = [{pick.randint(1, 6)} of 2] print(step(mut a, mut b, {n})) }}'
                                       for n in (0, pick.randint(-2, 6))), '}'])


class Ranges(unittest.TestCase):
    def test_the_result_of_each_operation(self):
        pairs = [(a, b) for a, b in itertools.product(EDGES, EDGES) if a <= b]
        for op in ('neg', 'add', 'sub', 'mul', 'div', 'rem'):
            for a, b in itertools.product(pairs, pairs[:1] if op == 'neg' else pairs):
                low, high, safe = ranges._result(op, a) if op == 'neg' else ranges._result(op, a, b)
                xs, ys = ([n for n in EDGES if r[0] <= n <= r[1]] for r in (a, b))
                found = [exact(op, x) for x in xs] if op == 'neg' else [exact(op, x, y) for x in xs for y in ys]
                for value in found:
                    if value is None:
                        self.assertFalse(safe and ranges.LOW <= low and high <= ranges.HIGH, (op, a, b))
                    else:
                        self.assertTrue(low <= value <= high, (op, a, b, value, low, high))

    def test_checks_that_are_left_out(self):
        for name, body, expected in [
            ('counting up', 'let mut i = 0 while i < n { i = i + 1 }', []),
            ('counting to the last number', 'let mut i = 0 while i <= n { i = i + 1 }', ['add']),
            ('counting down', 'let mut i = n while i > 0 { i = i - 1 }', []),
            ('counting by two', 'let mut i = 0 while i < n { i = i + 2 }', ['add']),
            ('every element', 'let mut i = 0 while i < a.len { a[i] = i i = i + 1 }', []),
            ('up to a number that is not known', 'let mut i = 0 while i < n { a[i] = i i = i + 1 }', ['index']),
            ('backwards', 'let mut i = a.len while i > 0 { i = i - 1 a[i] = i }', []),
            ('neighbours', 'let mut i = 1 while i < a.len { a[i] = a[i - 1] i = i + 1 }', []),
            ('one too far', 'let mut i = 0 while i < a.len { a[i] = a[i + 1] i = i + 1 }', ['index']),
            ('an unknown start', 'let mut i = n while i < a.len { a[i] = 0 i = i + 1 }', ['index']),
            ('two loops', 'let mut i = 0 while i < 10 { let mut j = i while j < 10 { a[j] = i * j j = j + 1 } i = i + 1 }', []),
            ('a condition with two parts', 'if n >= 0 && n < 10 { a[n] = 1 }', []),
            ('one of two', 'if n >= 0 || n < 10 { a[n] = 1 }', ['index']),
            ('neither of two', 'if n < 0 || n > 9 { return } a[n] = 1', []),
            ('not both', 'if !(n >= 0 && n < 10) { return } a[n] = 1', []),
            ('conditions inside each other', 'if (n == 3 || n > 4 && n < 8) && n != 9 { a[n] = 1 }', []),
            ('a condition with a name', 'let fits = n >= 0 && n < 10 if fits { a[n] = 1 }', []),
            ('a condition that is too old', 'let mut m = n let fits = m >= 0 && m < 10 m = g(n) if fits { a[m] = 1 }', ['index']),
            ('two conditions', 'if n >= 0 { if n < 10 { a[n] = 1 } }', []),
            ('the same index again', 'a[n] = 1 a[n] = 2', ['index']),
            ('an index that changed', 'let mut i = n a[i] = 1 i = n a[i] = 2 i = g(n) a[i] = 3', ['index'] * 2),
            ('a remainder', 'if n >= 0 { a[n % 10] = 1 }', []),
            ('a negative remainder', 'a[n % 10] = 1', ['index']),
            ('division', 'print(n / 2) if n != 0 { print(10 / n) }', ['div']),
            ('division by minus one', 'print(n / -1)', ['div']),
            ('numbers', 'print(2 * 3 + 4) print(-(5))', []),
            ('too large', 'print(9223372036854775807 + 1)', ['add']),
            ('unknown', 'print(n + 1) print(n * 2) print(-n) print(n - 1)', ['add', 'mul', 'neg', 'sub']),
            ('a byte', 'let b = u8(n) print(i64(b) + 1) let mut c = [256 of 0] c[i64(b)] = 1 print(u8(n))', ['narrow']),
            ('a byte from an array', 'let c = [2 of u8(1)] let mut d = [256 of 0] d[i64(c[1])] = 1 print(u8(i64(c[0]) / 2))', []),
            ('one too many for a byte', 'let b = u8(n) print(u8(i64(b) + 1)) print(u8(256 * i64(b)))', ['narrow'] * 3),
            ('a remainder as a byte', 'if n >= 0 { print(u8(n % 256)) print(u8(n % 257)) } print(u8(n % 256))', ['narrow'] * 2),
            ('equal', 'if n == 3 { a[n] = 1 }', []),
            ('not', 'if !(n < 0) { if !(n >= 10) { a[n] = 1 } }', []),
        ]:
            with self.subTest(name):
                text = 'fn g(n: i64) -> i64 { return n } fn f(mut a: [10 of i64], n: i64) { %s } fn main() { let mut a = [10 of 0] f(mut a, 3) }'
                self.assertEqual(kept(text % body), expected)

    def test_checks_for_an_array_of_any_length(self):
        for name, body, expected in [
            ('every element', 'let mut i = 0 while i < a.len { a[i] = i i = i + 1 }', []),
            ('one too many', 'let mut i = 0 while i <= a.len { a[i] = i i = i + 1 }', ['index']),
            ('the next one', 'let mut i = 0 while i < a.len { print(a[i + 1]) i = i + 1 }', ['index']),
            ('neighbours', 'let mut i = 0 while i < a.len - 1 { a[i] = a[i + 1] i = i + 1 }', []),
            ('an unknown start', 'let mut i = b[0] while i < a.len { a[i] = i i = i + 1 }', ['index', 'index']),
            ('a name for the length', 'let n = a.len let mut i = 0 while i < n { a[i] = i i = i + 1 }', []),
            ('two arrays', 'let mut i = 0 while i < a.len { a[i] = b[i] i = i + 1 }', ['index']),
            ('two arrays of the same length', 'if a.len != b.len { return } let mut i = 0 while i < a.len { a[i] = b[i] i = i + 1 }', []),
            ('a counter', 'let mut i = 0 let mut n = 0 while i < a.len { if a[i] > 0 { n = n + 1 } i = i + 1 }', []),
            ('a counter that is too fast', 'let mut i = 0 let mut n = 0 while i < a.len { n = n + 2 i = i + 1 }', ['add']),
            ('a counter as an index', 'let mut i = 0 let mut n = 0 while i < a.len { if a[i] > 0 { a[n] = a[i] n = n + 1 } i = i + 1 }', []),
            ('tested before the loop', 'let mut i = b[0] let end = b[1] if i < 0 || end > a.len { return } while i < end { a[i] = 0 i = i + 1 }', ['index'] * 2),
            ('a new array', 'let mut c = new [a.len of 0] let mut i = 0 while i < a.len { c[i] = a[i] i = i + 1 }', []),
            ('another array', 'let mut c = new [9 of 0] c = new [a.len of 0] c[8] = 1', ['index']),
            ('a shorter array', 'let mut c = new [9 of 0] c[8] = 1 c = new [8 of 0] c[8] = 1', ['index']),
            ('a field', 'let mut t = Text(list: new [a.len of 0], n: 0) let mut i = 0 while i < t.list.len { t.list[i] = i i = i + 1 }', []),
            ('a field that was changed', 'let mut t = Text(list: new [9 of 0], n: 0) t.list = new [a.len of 0] t.list[8] = 1', ['index']),
            ('a field that a call can change', 'let mut t = Text(list: new [9 of 0], n: 0) t.list[8] = 1 change(mut t) t.list[8] = 1', ['index']),
            ('backwards', 'let mut i = a.len while i > 0 { i = i - 1 a[i] = i }', []),
            ('a literal', 'print(a[0]) print(a[9])', ['index'] * 2),
            ('the length is not negative', 'print(-a.len) print(a.len - 1)', []),
            ('a string', 'let s = "abc" let mut i = 0 while i < s.bytes.len { print(s.bytes[i]) i = i + 1 } print(s.bytes[2])', []),
            ('past the end of a string', 'let s = "h\u00e9" print(s.bytes[2]) print(s.bytes[3])', ['index']),
            ('another string', 'let mut s = "abc" let mut i = 0 while i < s.bytes.len { s = "ab" print(s.bytes[i]) i = i + 1 }', ['index']),
            ('a string that is not known', 'let s = some() if s.bytes.len > 1 { print(s.bytes[1]) } print(s.bytes[1])', ['index']),
            ('a string and an array', 'let s = "abc" let mut i = 0 while i < a.len { print(s.bytes[i]) i = i + 1 }', ['index']),
            ('the length can be large', 'print(a.len + 1)', ['add']),
        ]:
            with self.subTest(name):
                text = ('struct Text { list: [i64], n: i64 } fn f(mut a: [i64], b: [i64]) { %s } fn change(mut t: Text) { t.list = new [1 of 0] } fn some() -> str { return "abc" } '
                        'fn main() { let mut a = [10 of 0] f(mut a, [2, 3]) }')
                self.assertEqual(kept(text % body), expected)

    def test_no_check_that_is_left_out_ever_fails(self):
        left_out = stopped = 0
        for text in itertools.chain(map(loops, range(3000)), map(generate.program, range(300))):
            machine = Machine(text)
            try:
                machine.call('main', [])
                self.assertEqual(machine.arrays, 0, text)
            except Stop:
                stopped += 1
            except AssertionError as error:
                self.fail(f'{error}\n{text}')
            left_out += machine.left_out
        # The programs have to use what is tested here.
        self.assertGreater(left_out, 100_000)
        self.assertGreater(stopped, 500)

    def lengths(self, seeds):
        """Several tests, so that they can run side by side."""
        left_out = finished = 0
        for text in map(lengths, seeds):
            machine = Machine(text)
            try:
                machine.call('main', [])
                finished += 1
            except Stop:
                pass
            except AssertionError as error:
                self.fail(f'{error}\n{text}')
            left_out += machine.left_out
        self.assertGreater(left_out, 10_000)
        self.assertGreater(finished, 100)

    def test_no_check_that_needs_a_length_ever_fails_1(self):
        self.lengths(range(500))

    def test_no_check_that_needs_a_length_ever_fails_2(self):
        self.lengths(range(500, 1000))

    def test_no_check_that_needs_a_length_ever_fails_3(self):
        self.lengths(range(1000, 1500))

    def test_programs_behave_the_same_with_all_checks(self):
        def ends(text):
            try:
                Machine(text).call('main', [])
            except Endless:
                return False
            except Stop:
                pass
            return True

        texts = itertools.islice(filter(ends, map(loops, itertools.count())), int(os.environ.get('ANVIL_FUZZ', 12)))
        with tempfile.TemporaryDirectory() as tmp:
            for seed, text in enumerate(texts):
                path = Path(tmp) / 'program.mend'
                path.write_text(text)
                results = []
                for options in [], ['--keep-checks']:
                    code = emit_c.emit(module(text), keep_checks=bool(options))
                    exe = Path(tmp) / 'program'
                    subprocess.run([os.environ.get('CC', 'cc'), '-std=c11', '-O2', '-w', '-x', 'c', '-', '-o', str(exe), '-lm'],
                                   input=code.encode(), check=True)
                    done = subprocess.run([str(exe)], capture_output=True, timeout=60)
                    results.append((done.returncode, done.stdout, done.stderr))
                self.assertEqual(results[0], results[1], f'seed {seed}\n{text}')

    def test_a_function_that_is_too_large_keeps_its_checks(self):
        lines = '\n'.join(f'let x{n} = {n} if x{n} < 900 {{ print(x{n} + 1) }}' for n in range(400))
        self.assertEqual(len(kept(f'fn main() {{ {lines} }}')), 400)
        self.assertEqual(kept(f'fn main() {{ {lines[:lines.index("let x50 ")]} }}'), [])

    def test_the_option_keeps_every_check(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'program.mend'
            path.write_text('fn main() { print(1 + 2) }')
            outputs = [subprocess.run([sys.executable, str(ROOT / 'compiler/anvil.py'), 'emit-c', str(path), *options],
                                      capture_output=True, text=True, check=True).stdout for options in ([], ['--keep-checks'])]
        self.assertNotIn('anvil_add', outputs[0])
        self.assertIn('= anvil_add(r0, r1, 1, 19)', outputs[1])


if __name__ == '__main__':
    unittest.main()
