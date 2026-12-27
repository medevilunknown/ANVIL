"""Deterministic generator of well-typed, terminating Mend programs."""
import random
import re

EDGE = [0, 1, 2, 3, 7, -1, -2, 2 ** 31, 2 ** 62, 2 ** 63 - 1, -2 ** 63]


class Generator:
    def __init__(self, seed):
        self.random = random.Random(seed)
        self.names = 0
        self.functions = []

    def fresh(self):
        self.names += 1
        return f'v{self.names}'

    def expression(self, ty, scope, depth):
        pick = self.random
        known = [n for n, (t, _) in scope.items() if t == ty]
        if depth == 0 or pick.random() < .15:
            if known and pick.random() < .7:
                return pick.choice(known)
            if ty == 'i64':
                return str(pick.choice(EDGE) if pick.random() < .04 else pick.randint(-20, 20))
            return pick.choice(['true', 'false']) if ty == 'bool' else pick.choice(['"a"', '"é\\n"', '""'])
        def sub(t):
            return self.expression(t, scope, depth - 1)
        calls = [f for f in self.functions if f[2] == ty]
        if calls and pick.random() < .2:
            name, params, _ = pick.choice(calls)
            return f'{name}({", ".join(sub(t) for t in params)})'
        if ty == 'i64':
            if pick.random() < .1:
                return f'-({sub(ty)})'
            if pick.random() < .2:
                # Mostly safe divisors, so many programs run to completion.
                divisor = sub(ty) if pick.random() < .1 else pick.choice(['3', '-4', '7'])
                return f'({sub(ty)} {pick.choice("/%")} {divisor})'
            return f'({sub(ty)} {pick.choice("+-*")} {sub(ty)})'
        if ty == 'bool':
            kind = pick.randrange(4)
            if kind == 0:
                return '!' + sub(ty)
            if kind == 1:
                return f'({sub(ty)} {pick.choice(["&&", "||", "==", "!="])} {sub(ty)})'
            return f'({sub("i64")} {pick.choice(["<", "<=", ">", ">=", "==", "!="])} {sub("i64")})'
        return sub(ty)

    def statements(self, scope, depth, count):
        pick, lines, scope = self.random, [], dict(scope)
        for _ in range(count):
            kind, ty = pick.randrange(7), pick.choice(['i64', 'i64', 'bool', 'str'])
            mutable = [n for n, (_, m) in scope.items() if m]
            if kind <= 1:
                name, mut = self.fresh(), pick.random() < .6
                lines.append(f'let {"mut " if mut else ""}{name}: {ty} = {self.expression(ty, scope, 3)}')
                scope[name] = (ty, mut)
            elif kind == 2 and mutable:
                name = pick.choice(mutable)
                lines.append(f'{name} = {self.expression(scope[name][0], scope, 3)}')
            elif kind == 3 and depth:
                lines.append(f'if {self.expression("bool", scope, 2)} {{')
                lines += self.statements(scope, depth - 1, 2)
                lines.append('} else {')
                lines += self.statements(scope, depth - 1, 2)
                lines.append('}')
            elif kind == 4 and depth:
                counter = self.fresh()
                lines += [f'let mut {counter} = 0', f'while {counter} < {pick.randint(0, 4)} {{']
                # The counter is readable but never offered for assignment.
                lines += self.statements({**scope, counter: ('i64', False)}, depth - 1, 2)
                lines += [f'{counter} = {counter} + 1', '}']
            else:
                lines.append(f'print({self.expression(ty, scope, 3)})')
        return lines

    def program(self):
        text = []
        for n in range(3):
            params = [self.random.choice(['i64', 'bool']) for _ in range(self.random.randrange(3))]
            result = self.random.choice(['i64', 'bool', 'str'])
            scope = {self.fresh(): (t, False) for t in params}
            signature = ', '.join(f'{name}: {t}' for name, (t, _) in scope.items())
            text.append(f'fn f{n}({signature}) -> {result} {{')
            text += self.statements(scope, 1, 2)
            text += [f'return {self.expression(result, scope, 2)}', '}']
            self.functions.append((f'f{n}', params, result))
        text += ['fn main() {', *self.statements({}, 2, 8), '}']
        return '\n'.join(text) + '\n'


def program(seed):
    return Generator(seed).program()


def mutate(text, seed):
    """Damage a program so the frontends must agree about malformed input."""
    pick = random.Random(seed)
    junk = ['(', ')', '{', '}', '"', '\\', '-', '<', '&', '9' * 19, '08', 'let', 'if', 'else', 'return',
            'é', '\t', '\n', '//', ',', '\\ud800', '->', 'fn', '=', '!', '\0', '\u00a0', '@', '@deny(io)', '@deny(']
    for _ in range(pick.randint(1, 3)):
        at, size = pick.randrange(len(text) + 1), pick.choice([0, 0, 1, 5])
        text = text[:at] + pick.choice(junk) + text[at + size:]
    return text


SWAPS = [('i64', 'bool', 'str', 'unit'), ('true', '1', '"a"'), ('mut ', ''), ('return ', 'print'),
         ('+', '-', '*', '<', '>=', '==', '!=', '&&', '||'), ('main', 'f0', 'f1', 'f2', 'f9')]


def mistype(text, seed, most=2):
    """Replace a few tokens with others that usually still parse, so the checkers must agree."""
    pick = random.Random(seed)
    for _ in range(pick.randint(1, most)):
        names = sorted(set(re.findall(r'\bv\d+\b', text))) + ['v0', '7', 'true']
        group = pick.choice([*SWAPS, names, names])
        found = [m for word in group if word for m in re.finditer(re.escape(word), text)]
        if found:
            at = pick.choice(found)
            text = text[:at.start()] + pick.choice(group) + text[at.end():]
    return text
