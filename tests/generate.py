"""Deterministic generator of well-typed, terminating Mend programs."""
import random
import re

EDGE = [0, 1, 2, 3, 7, -1, -2, 2 ** 31, 2 ** 62, 2 ** 63 - 1, -2 ** 63]
# The fields of each case. No variable has the name of one.
CHOICES = {
    'Shape': {'none': {}, 'round': {'r': 'f64', 'color': 'Color'}, 'box': {'at': 'Pair', 'size': '[3 of i64]'}, 'line': {'from': 'i64', 'to': 'i64', 'name': 'str'}},
    'Step': {'go': {'shape': 'Shape', 'n': 'i64'}, 'swap': {'first': 'Shape', 'second': 'Shape'}, 'stop': {}},
}
# The same for those that own arrays.
KEEPERS = {'Line': {'words': {'body': '[u8]', 'many': 'i64'}, 'both': {'head': '[u8]', 'tail': 'Text', 'dots': '[Dot]'}, 'end': {}}}
CHOICES.update(KEEPERS)
SCALARS = ['i64', 'i64', 'f64', 'u8', 'bool', 'str', 'Color']
ENUMS = {'Color': ['red', 'green', 'blue'], 'Only': ['one']}
FRACTIONS = ['0.0', '-0.0', '0.5', '1.5', '-0.1', '3.0', '1.0e300', '4.9e-324', '1.0e16', '123456.75', '9223372036854775808.0']
STRUCTS = {
    'Pair': {'a': 'i64', 'b': 'bool'},
    'Dot': {'x': 'u8', 'y': 'i64', 'z': 'u8'},
    'Point': {'x': 'f64', 'on': 'bool', 'y': 'f64'},
    'Flag': {'color': 'Color', 'on': 'bool', 'seen': '[3 of Color]', 'only': 'Only'},
    'Item': {'name': 'str', 'pair': 'Pair', 'len': 'i64'},
    'Drawing': {'on': 'bool', 'shape': 'Shape', 'all': '[2 of Shape]', 'step': 'Step'},
    'Board': {'on': 'bool', 'rows': '[2 of [3 of i64]]', 'items': '[2 of Item]'},
}
# Those that own arrays of any length. They are given away like such an array, and never copied.
OWNING = {
    'Text': {'used': 'i64', 'bytes': '[u8]'},
    'Folder': {'line': 'Line', 'n': 'i64'},
    'Page': {'points': '[Point]', 'title': 'Text', 'size': '[2 of i64]', 'words': '[str]'},
}
STRUCTS.update(OWNING)
# How often each type is chosen that owns arrays and is not one.
OWNERS = [*OWNING, *OWNING, *KEEPERS, *KEEPERS]
COMPOSITES = ['[1 of i64]', '[2 of i64]', '[3 of i64]', '[2 of bool]', '[200 of bool]', '[2 of str]', '[3 of u8]', '[2 of Dot]', 'Dot',
              '[3 of f64]', '[2 of Point]', 'Point', 'Flag', '[2 of Color]', 'Shape', '[2 of Shape]', 'Step', 'Drawing',
              '[2 of [3 of i64]]', '[3 of Pair]', '[2 of Item]', 'Pair', 'Item', 'Board']
# Those that parameters and results have.
PASSED = ['Flag', 'Shape', 'Step', 'Drawing', '[3 of u8]', '[3 of f64]', 'Point', 'Dot', '[2 of i64]', '[3 of i64]', '[200 of bool]', '[2 of [3 of i64]]', '[2 of Item]', 'Pair', 'Item', 'Board']
# For arrays made with new, and for parameters that take every length.
VIEWS = ['[i64]', '[i64]', '[f64]', '[Point]', '[u8]', '[bool]', '[str]', '[Dot]', '[[3 of i64]]', '[Item]', '[Color]', '[Shape]']


def view(ty):
    return ty[0] == '[' and not ty[1].isdigit()


def owning(ty):
    return view(ty) or ty in OWNERS


def split(ty):
    if view(ty):
        return None, ty[1:-1]
    length, element = ty[1:-1].split(' of ', 1)
    return int(length), element


def parts(ty):
    """How to reach each kind of part of a type, and its type. An index is None."""
    if ty in STRUCTS:
        return list(STRUCTS[ty].items())
    return [(None, split(ty)[1])] if ty[0] == '[' else []


def composite(ty):
    return bool(parts(ty)) or ty in CHOICES


class Generator:
    def __init__(self, seed):
        self.random = random.Random(seed)
        self.names = 0
        self.functions = []
        # The variables that own an array, those declared outside the innermost loop, and those that were given away.
        self.owners, self.outside, self.gone = set(), set(), set()
        # The fields that the blocks of a match around this have.
        self.fields = set()

    def fresh(self):
        self.names += 1
        return f'v{self.names}'

    def expression(self, ty, scope, depth):
        pick = self.random
        known = [n for n, (t, _) in scope.items() if t == ty]
        if view(ty):
            if known and pick.random() < .5:
                return pick.choice(known)
            if ty == '[u8]' and pick.random() < .3:
                return f'{self.expression("str", scope, max(depth - 1, 0))}.bytes'
            return self.owned(ty, scope, depth) if pick.random() < .3 else self.expression(self.fixed(ty), scope, depth)
        if ty in OWNERS:
            return pick.choice(known) if known and pick.random() < .7 else self.owned(ty, scope, depth)
        if depth == 0 or pick.random() < .15:
            if known and pick.random() < .7:
                return pick.choice(known)
            if ty in CHOICES:
                return self.choose(ty, scope, 0)
            if ty in STRUCTS:
                return self.make(ty, scope, 0)
            if ty[0] == '[':
                length, element = split(ty)
                return f'[{length} of {self.expression(element, scope, 0)}]'
            if ty == 'i64':
                return str(pick.choice(EDGE) if pick.random() < .04 else pick.randint(-20, 20))
            if ty == 'f64':
                return pick.choice(FRACTIONS) if pick.random() < .5 else f'{pick.randint(-20, 20)}.{pick.choice([0, 25, 5, 1])}'
            if ty == 'u8':
                return f'u8({pick.choice([0, 1, 7, 128, 255])})'
            if ty in ENUMS:
                return f'{ty}.{pick.choice(ENUMS[ty])}'
            return pick.choice(['true', 'false']) if ty == 'bool' else pick.choice(['"a"', '"é\\n"', '""'])
        def sub(t):
            return self.expression(t, scope, depth - 1)
        calls = [f for f in self.functions if f[2] == ty]
        if calls and pick.random() < .2:
            name, params, _ = pick.choice(calls)
            args = self.arguments(params, scope, depth - 1)
            if args is not None:
                return f'{name}({", ".join(args)})'
        if pick.random() < .15:
            whole = [(n, steps) for n, (t, _) in scope.items() if t in OWNING for steps in self.ways(t, ty)]
            if whole and pick.random() < .6:
                return self.reach(*pick.choice(whole), scope, depth - 1)
            looks = [n for n, (t, _) in scope.items() if view(t) and split(t)[1] == ty]
            if looks and pick.random() < .5:
                return f'{pick.choice(looks)}[{self.index(None, scope, depth - 1)}]'
            whole, name = pick.choice([(w, name) for w in COMPOSITES for name, t in parts(w) if t == ty] or [(None, None)])
            if whole:
                return sub(whole) + self.step(whole, name, scope, depth - 1)
        if ty in CHOICES:
            return self.choose(ty, scope, depth - 1)
        if ty in STRUCTS:
            return self.make(ty, scope, depth - 1)
        if ty[0] == '[':
            length, element = split(ty)
            if length > 9 or pick.random() < .3:
                return f'[{length} of {sub(element)}]'
            return f'[{", ".join(sub(element) for _ in range(length))}]'
        if ty == 'i64':
            looks = [n for n, (t, _) in scope.items() if view(t)]
            if looks and pick.random() < .1:
                return f'{pick.choice(looks)}.len'
            if pick.random() < .05:
                return f'{sub(pick.choice([c for c in COMPOSITES if c[0] == "["]))}.len'
            if pick.random() < .03:
                return f'{sub("str")}.bytes.len'
            if pick.random() < .1:
                return f'-({sub(ty)})'
            if pick.random() < .1:
                return f'i64({sub("u8")})'
            if pick.random() < .05:
                return f'i64({sub("f64")})'
            if pick.random() < .2:
                # Mostly safe divisors, so many programs run to completion.
                divisor = sub(ty) if pick.random() < .1 else pick.choice(['3', '-4', '7'])
                return f'({sub(ty)} {pick.choice("/%")} {divisor})'
            return f'({sub(ty)} {pick.choice("+-*")} {sub(ty)})'
        if ty == 'f64':
            if pick.random() < .2:
                return f'f64({sub("i64")})'
            if pick.random() < .1:
                return f'sqrt({sub(ty)})'
            return f'-({sub(ty)})' if pick.random() < .1 else f'({sub(ty)} {pick.choice("+-*/")} {sub(ty)})'
        if ty == 'u8':
            if pick.random() < .05:
                return f'{pick.choice([chr(34) + "abc" + chr(34), sub("str")])}.bytes[{self.index(None, scope, 0)}]'
            # Mostly numbers that fit. The checker rejects a literal that does not, so a literal gets an operator.
            return f'u8(0 + {sub("i64")})' if pick.random() < .1 else f'u8(({sub("i64")} % 100) + {pick.randint(99, 156)})'
        if ty == 'bool':
            kind = pick.randrange(4)
            if kind == 0:
                return '!' + sub(ty)
            if kind == 1:
                return f'({sub(ty)} {pick.choice(["&&", "||", "==", "!="])} {sub(ty)})'
            if pick.random() < .15:
                return f'({sub("Color")} {pick.choice(["==", "!="])} {sub("Color")})'
            number = pick.choice(['u8', 'f64', 'i64', 'i64', 'i64'])
            return f'({sub(number)} {pick.choice(["<", "<=", ">", ">=", "==", "!="])} {sub(number)})'
        return sub(ty)

    def fixed(self, ty):
        """An array type with a length and the same elements."""
        return self.random.choice([c for c in COMPOSITES if c[0] == '[' and split(c)[1] == split(ty)[1]])

    def owned(self, ty, scope, depth, give=False):
        """An array that nothing owns yet. Only a statement of its own gives a variable away."""
        pick = self.random
        free = [n for n in self.owners if n in scope and scope[n][0] == ty and n not in self.outside]
        if give and free and pick.random() < .5:
            name = pick.choice(sorted(free))
            self.gone.add(name)
            return f'move {name}'
        calls = [f for f in self.functions if f[2] == ty]
        if calls and pick.random() < (.4 if depth else .1):
            name, params, _ = pick.choice(calls)
            args = self.arguments(params, scope, max(depth - 1, 0), give)
            if args is not None:
                return f'{name}({", ".join(args)})'
        if ty in KEEPERS:
            return self.choose(ty, scope, max(depth - 1, 0))
        if ty in OWNING:
            return self.make(ty, scope, max(depth - 1, 0), give)
        kind, depth = pick.random(), max(depth - 1, 0)
        if kind < .6:
            length = pick.choice(['3', '3', '2 + 2', '1', '0', '[4 of 3][1]']) if pick.random() < .95 else self.expression('i64', scope, 0) + ' % 9'
            return f'new [{length} of {self.expression(split(ty)[1], scope, depth)}]'
        looks = [n for n, (t, _) in scope.items() if t == ty]
        looks += [self.reach(n, steps, scope, 0) for n, (t, _) in scope.items() if t in OWNING for steps in self.ways(t, ty)]
        return 'new ' + (pick.choice(looks) if looks and kind < .8 else f'{self.expression("str", scope, 0)}.bytes' if ty == '[u8]' and kind < .9
                         else self.array(self.fixed(ty), scope, depth))

    def array(self, ty, scope, depth):
        length, element = split(ty)
        return f'[{", ".join(self.expression(element, scope, depth if length < 9 else 0) for _ in range(min(length, 9)))}]'

    def arguments(self, params, scope, depth, give=False):
        """Arguments for a call, or None if it needs a variable that does not exist.

        Each variable belongs to one argument. Only that one can lend it or refer to it, others can read parts.
        """
        pick, args, owner = self.random, [], {}
        variables = [name for name, (t, m) in scope.items() if composite(t) and (m or name in self.owners)]
        for at, (ty, lent) in enumerate(params):
            if lent == 'move':
                # What is given away belongs to this argument alone.
                free = [n for n in variables if give and n in self.owners - self.outside and n not in owner and scope[n][0] == ty]
                if free and pick.random() < .6:
                    owner[pick.choice(free)] = at
            elif lent:
                fit = [name for name in variables if scope[name][1] and name not in owner and self.ways(scope[name][0], ty)]
                if not fit:
                    return None
                owner[pick.choice(fit)] = at
        lender = {at: name for name, at in owner.items()}
        given = {name for name, at in owner.items() if params[at][1] == 'move'}
        for name in variables if params else ():
            owner.setdefault(name, pick.randrange(len(params)))
        for at, (ty, lent) in enumerate(params):
            mine = {name: (t, m and owner.get(name, at) == at) for name, (t, m) in scope.items()
                    if owner.get(name, at) == at or not composite(ty) and not (name in given and at > owner[name])}
            if lent == 'move' and at in lender:
                self.gone.add(lender[at])
                args.append(f'move {lender[at]}')
            elif lent == 'move':
                args.append(self.owned(ty, mine, depth))
            elif lent:
                name = lender[at]
                steps = pick.choice(self.ways(scope[name][0], ty))
                args.append(f'mut {name}' + ''.join(self.step(t, field, mine, 1) for t, field in steps))
            else:
                args.append(self.expression(ty, mine, depth))
        return args

    def ways(self, ty, wanted):
        """The steps from a type to each part that has the wanted type."""
        found = [[]] if ty == wanted or view(wanted) and ty[0] == '[' and split(ty)[1] == split(wanted)[1] else []
        for field, inner in parts(ty):
            found += [[(ty, field), *rest] for rest in self.ways(inner, wanted)]
        return found

    def make(self, ty, scope, depth, give=False):
        """A new structure, with the fields in any order."""
        fields, values = list(STRUCTS[ty].items()), []
        self.random.shuffle(fields)
        for at, (name, t) in enumerate(fields):
            # What the last field gets cannot be used by another one.
            last = give and at == len(fields) - 1
            values.append(f'{name}: {self.owned(t, scope, depth, last) if owning(t) else self.expression(t, scope, depth)}')
        return f'{ty}({", ".join(values)})'

    def choose(self, ty, scope, depth):
        """A value of a case, with the fields in any order."""
        case = self.random.choice(list(CHOICES[ty]))
        fields = list(CHOICES[ty][case].items())
        self.random.shuffle(fields)
        values = ', '.join(f'{name}: {(self.owned if owning(t) else self.expression)(t, scope, depth)}' for name, t in fields)
        return f'{ty}.{case}({values})' if fields else f'{ty}.{case}'

    def reach(self, name, steps, scope, depth):
        """A part of a variable. An index cannot lend the variable, because that could free the array."""
        scope = {**scope, name: (scope[name][0], False)}
        return name + ''.join(self.step(t, field, scope, depth) for t, field in steps)

    def step(self, ty, name, scope, depth):
        """From a value to one of its parts."""
        return f'.{name}' if name else f'[{self.index(split(ty)[0], scope, depth)}]'

    def index(self, length, scope, depth):
        """Mostly inside the array. A literal always is, because the checker knows it."""
        inside = self.random.randrange(length or self.random.choice([1, 1, 1, 1, 2, 3]))
        if self.random.random() < .5:
            return str(inside)
        if self.random.random() < .8:
            return f'{inside} + {self.random.choice(["0", "1 - 1", "[2 of 0][1]"])}'
        return f'0 + {self.expression("i64", scope, depth)}'

    def statements(self, scope, depth, count):
        pick, lines, scope = self.random, [], dict(scope)
        for _ in range(count):
            for name in self.gone & set(scope):
                del scope[name]
            kind, ty = pick.randrange(9), pick.choice(SCALARS)
            if kind <= 1 and pick.random() < .4:
                ty = pick.choice(COMPOSITES)
            mutable = [n for n, (t, m) in scope.items() if m and not (kind == 2 and view(t) and n not in self.owners)]
            if kind == 8:
                name, mut, ty = self.fresh(), pick.random() < .7, pick.choice([*VIEWS, *OWNERS])
                lines.append(f'let {"mut " if mut else ""}{name}{pick.choice(["", f": {ty}"])} = {self.owned(ty, scope, 2, True)}')
                scope[name] = (ty, mut)
                self.owners.add(name)
                again = [n for n in self.owners if n in scope and n not in self.gone and scope[n][1]]
                if again and pick.random() < .4:
                    # Given away and filled again, which a loop allows too.
                    name = pick.choice(sorted(again))
                    ty, new = scope[name][0], self.fresh()
                    rest = {n: known for n, known in scope.items() if n != name and n not in self.gone}
                    lines += [f'let {new} = move {name}', f'{name} = ' + (f'new {new}' if view(ty) else self.owned(ty, rest, 1))]
                    scope[new] = (ty, False)
                    self.owners.add(new)
            elif kind <= 1:
                name, mut = self.fresh(), pick.random() < .6
                lines.append(f'let {"mut " if mut else ""}{name}: {ty} = {self.expression(ty, scope, 3)}')
                scope[name] = (ty, mut)
            elif kind == 2 and mutable:
                name = pick.choice(mutable)
                make = self.owned if owning(scope[name][0]) else self.expression
                lines.append(f'{name} = {make(scope[name][0], scope, 3)}')
            elif kind == 7 and any(parts(scope[n][0]) for n in mutable):
                name = pick.choice([n for n in mutable if parts(scope[n][0])])
                place, ty = name, scope[name][0]
                # A place in a structure that owns arrays is not lent while it is found and assigned.
                fixed = {**scope, name: (ty, False)} if ty in OWNING else scope
                while place == name or parts(ty) and pick.random() < .8:
                    field, inner = pick.choice(parts(ty))
                    place, ty = place + self.step(ty, field, fixed, 2), inner
                lines.append(f'{place} = {(self.owned if owning(ty) else self.expression)(ty, fixed, 3)}')
            elif kind == 3 and depth and pick.random() < .4:
                lines.append(f'match {self.expression("Color", scope, 2)} {{')
                cases = pick.sample(ENUMS['Color'], pick.choice([1, 2, 3, 3]))
                for case in cases + ['else'] * (len(cases) < 3):
                    lines += [f'{case} {{', *self.statements(scope, depth - 1, 1), '}']
                lines.append('}')
            elif kind == 3 and depth and pick.random() < .5:
                ty = pick.choice([*CHOICES, *KEEPERS, *KEEPERS])
                mine = sorted(n for n in self.owners - self.outside if n in scope and scope[n][0] == ty)
                if ty in KEEPERS and not mine and pick.random() < .6:
                    mine = [self.fresh()]
                    lines.append(f'let {mine[0]} = {self.owned(ty, scope, 2)}')
                given = bool(mine) and pick.random() < .8
                value = f'move {pick.choice(mine)}' if given else self.expression(ty, scope, 2)
                self.gone |= {value[5:]} if given else set()
                lines.append(f'match {value} {{')
                # A match inside another one cannot give a field its name again.
                free = [case for case, fields in CHOICES[ty].items() if not set(fields) & self.fields]
                cases = pick.sample(free, pick.randint(min(1, len(free)), len(free)))
                for case in cases + ['else'] * (len(cases) < len(CHOICES[ty])):
                    fields = list(CHOICES[ty].get(case, {}).items())
                    pick.shuffle(fields)
                    names, inner = {name for name, _ in fields}, {n: known for n, known in scope.items() if n not in self.gone}
                    # What a block looks at does not change meanwhile.
                    root, owners = re.match(r'\w*', value)[0], set(self.owners)
                    if ty in KEEPERS and names and not given and root in inner:
                        inner[root] = inner[root][0], False
                        self.owners.discard(root)
                    self.fields |= names
                    self.owners |= {name for name, t in fields if given and owning(t)}
                    lines += [case + (f'({", ".join(name for name, _ in fields)})' if fields else '') + ' {',
                              *self.statements({**inner, **{name: (t, False) for name, t in fields}}, depth - 1, 2), '}']
                    self.fields -= names
                    self.gone -= names
                    self.owners = (self.owners - names) | owners
                lines.append('}')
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
                outside, self.outside = self.outside, set(scope)
                lines += self.statements({**scope, counter: ('i64', False)}, depth - 1, 2)
                lines += [f'{counter} = {counter} + 1', '}']
                self.outside = outside
            elif kind == 6 and any(lent for _, params, _ in self.functions for _, lent in params):
                name, params, _ = pick.choice([f for f in self.functions if any(lent for _, lent in f[1])])
                for ty, lent in [param for param in params if param[1]]:
                    if pick.random() < .7:
                        variable, make = self.fresh(), self.expression
                        if owning(ty) and (lent == 'move' or ty in OWNERS or pick.random() < .5):
                            self.owners.add(variable)
                            make = self.owned
                        elif view(ty):
                            ty = self.fixed(ty)
                        lines.append(f'let mut {variable}: {ty} = {make(ty, scope, 2)}')
                        scope[variable] = (ty, True)
                args = self.arguments(params, scope, 2, True)
                lines += [f'{name}({", ".join(args)})'] if args else []
            elif ty in ENUMS:
                lines.append(f'print({self.expression(ty, scope, 2)} == {self.expression(ty, scope, 2)})')
            else:
                lines.append(f'print({self.expression(ty, scope, 3)})')
        return lines

    def program(self):
        text = [f'struct {name} {{ {", ".join(f"{f}: {t}" for f, t in fields.items())} }}' for name, fields in STRUCTS.items()]
        text += [f'enum {name} {{ {", ".join(cases)} }}' for name, cases in ENUMS.items()]
        text += [f'enum {name} {{ ' + ', '.join(case + (f'({", ".join(f"{f}: {t}" for f, t in fields.items())})' if fields else '')
                                                for case, fields in cases.items()) + ' }' for name, cases in CHOICES.items()]
        # The order of declarations does not matter.
        self.random.shuffle(text)
        for n in range(3):
            params = [self.random.choice(['i64', 'f64', 'u8', 'bool', 'Color', *PASSED, *VIEWS, *OWNERS]) for _ in range(self.random.randrange(4))]
            params = [(t, composite(t) and self.random.choice([True, 'move' if owning(t) else True, False])) for t in params]
            result = self.random.choice(['i64', 'f64', 'u8', 'bool', 'str', 'Color', *PASSED, *VIEWS, *OWNERS])
            scope = {self.fresh(): param for param in params}
            signature = ', '.join(f'{"move " if m == "move" else "mut " if m else ""}{name}: {t}' for name, (t, m) in scope.items())
            self.owners |= {name for name, (_, m) in scope.items() if m == 'move'}
            scope = {name: (t, m is True) for name, (t, m) in scope.items()}
            text.append(f'fn f{n}({signature}) -> {result} {{')
            text += self.statements(scope, 1, 2)
            scope = {name: known for name, known in scope.items() if name not in self.gone}
            own = [name for name in self.owners if name in scope and scope[name][0] == result]
            if own and self.random.random() < .5:
                text += [f'return {self.random.choice(sorted(own))}', '}']
            else:
                text += [f'return {(self.owned if owning(result) else self.expression)(result, scope, 2)}', '}']
            self.functions.append((f'f{n}', params, result))
        text += ['fn main() {', *self.statements({}, 2, 8), '}']
        return '\n'.join(text) + '\n'


def program(seed):
    return Generator(seed).program()


def mutate(text, seed):
    """Damage a program so the frontends must agree about malformed input."""
    pick = random.Random(seed)
    junk = ['(', ')', '{', '}', '"', '\\', '-', '<', '&', '9' * 19, '08', 'let', 'if', 'else', 'return',
            'é', '\t', '\n', '//', ',', '\\ud800', '->', 'fn', '=', '!', '\0', '\u00a0', '@', '@deny(io)', '@deny(',
            '[', ']', '.', '.len', ' of ', '[0]', '[2 of ', '[]', '[0 of 1]',
            'enum', 'enum E {', 'match', 'match a {', 'Color.', 'red', 'Shape.', 'round(r', 'Shape.round(r: ', 'else {', '}}', 'struct', 'struct S {', 'mut ', 'move ', 'new ', 'new [', 'a:', ': ', 'Pair(', '.a', '.bytes', '.bytes[0]', ' = ', 'u8(', 'i64(', 'f64(', 'sqrt(', '.5', '1.5', '2.', 'e9', '1.0e-', '1.5e999', '0.1e-9']
    for _ in range(pick.randint(1, 3)):
        at, size = pick.randrange(len(text) + 1), pick.choice([0, 0, 1, 5])
        text = text[:at] + pick.choice(junk) + text[at + size:]
    return text


SWAPS = [('i64', 'f64', 'u8', 'bool', 'str', 'unit'), ('u8(', 'i64(', 'f64(', 'sqrt(', 'f0(', '(', 'u8(300 + ', 'u8(256), u8('), ('true', '1', '1.5', '"a"'), ('mut ', '', 'move ', 'new '), ('move ', '', 'mut '), ('new ', '', 'move '), ('return ', 'print'),
         ('[2 of i64]', '[i64]', '[3 of i64]', '[2 of bool]', '[2 of [1 of i64]]', 'i64'), ('.len', '.size', '[0]', '[7]', '[-1]'),
         ('+', '-', '*', '/', '%', '<', '>=', '==', '!=', '&&', '||'), ('main', 'f0', 'f1', 'f2', 'f9'),
         ('Pair', 'Item', 'Board', 'i64', 'f0', 'Pear'), ('a:', 'b:', 'on:', 'name:'), ('.a', '.b', '.pair', '.rows', '[0]', '.len'),
         ('Color', 'Only', 'Pair', 'i64', 'Colour'), ('.red', '.green', '.one', '.rad', '.len', ''), ('red {', 'green {', 'blue {', 'else {', 'rad {', 'if true {')]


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
