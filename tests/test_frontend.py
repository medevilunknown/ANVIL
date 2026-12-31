"""Spans, limits, diagnostics and IR validation."""
import copy
import unittest

from compiler import checker, interpreter, ir, lexer, lowering, parsing, syntax
from compiler.source import Diagnostic, Source


def src(text):
    return Source('t.mend', text.encode('utf8'))


def module(text):
    return lowering.lower(checker.check(parsing.parse(src(text))))


class Spans(unittest.TestCase):
    def test_columns_count_characters_and_offsets_count_bytes(self):
        source = src('fn main() { print("é") print("x") }')
        token = [t for t in lexer.tokenize(source) if t.kind == 'string'][1]
        self.assertEqual(source.position(token.span.start), (1, 30))
        self.assertEqual(source.byte_span(token.span), [30, 33])

    def test_crlf_counts_one_line_each(self):
        with self.assertRaises(Diagnostic) as caught:
            checker.check(parsing.parse(src('fn main() {\r\n\r\n  nope()\r\n}')))
        self.assertEqual(caught.exception.position, (3, 3))

    def test_binary_span_covers_both_operands(self):
        text = 'fn main() { print(1 + 2 * 3) }'
        tree = syntax.to_json(parsing.parse(src(text)))
        value = tree['functions'][0]['body']['statements'][0]['value']
        self.assertEqual(text[slice(*value['span'])], '1 + 2 * 3')
        self.assertEqual(text[slice(*value['right']['span'])], '2 * 3')


class Limits(unittest.TestCase):
    def rejects(self, text):
        with self.assertRaises(Diagnostic) as caught:
            checker.check(parsing.parse(src(text)))
        self.assertEqual(caught.exception.code, 'E0101')

    def test_deep_input_is_a_diagnostic_not_a_crash(self):
        n = 5000
        self.rejects('fn main() { print(' + '(' * n + '1' + ')' * n + ') }')
        self.rejects('fn main() { print(' + '!' * n + 'true) }')
        self.rejects('fn main() { print(1' + ' + 1' * n + ') }')
        self.rejects('fn main() {' + 'if true {' * n + '}' * n + '}')
        self.rejects('fn main() { if true {} ' + 'else if true {} ' * n + '}')

    def test_limit_is_usable(self):
        out = bytearray()
        text = 'fn main() { print(0' + ' + 1' * 120 + ') ' + 'if true {' * 100 + 'print(' + '(' * 20 + '1' + ')' * 21 + '}' * 101
        interpreter.run(checker.check(parsing.parse(src(text))), out.extend)
        self.assertEqual(out, b'120\n1\n')

    def test_reference_recursion_limit_is_reported(self):
        with self.assertRaises(interpreter.LimitReached):
            interpreter.run(checker.check(parsing.parse(src('fn f() { f() } fn main() { f() }'))), lambda b: None)


class Diagnostics(unittest.TestCase):
    def test_render_shows_source_and_related_location(self):
        with self.assertRaises(Diagnostic) as caught:
            checker.check(parsing.parse(src('fn main() {\n  let total = 1\n  total = 2\n}')))
        self.assertEqual(caught.exception.render(), '''\
t.mend:3:3: error[E0302]: cannot assign to immutable binding total
  3 |   total = 2
    |   ^^^^^
t.mend:2:7: note: declare it with let mut to allow assignment
  2 |   let total = 1
    |       ^^^^^''')

    def rejection(self, text):
        with self.assertRaises(Diagnostic) as caught:
            checker.check(parsing.parse(src(text)))
        return caught.exception

    def test_render_separates_errors(self):
        self.assertEqual(self.rejection('fn main() {\n  let a = b\n  a = 1\n}').render(), '''\
t.mend:2:11: error[E0200]: unknown binding b
  2 |   let a = b
    |           ^

t.mend:3:3: error[E0302]: cannot assign to immutable binding a
  3 |   a = 1
    |   ^
t.mend:2:7: note: declare it with let mut to allow assignment
  2 |   let a = b
    |       ^''')

    def test_long_reports_are_cut(self):
        def lines(count):
            return self.rejection('fn main() {' + ' print(-true)' * count + ' }').render().split('\n')
        self.assertEqual(len(lines(20)), 20 * 4 - 1)
        self.assertEqual(lines(21)[-2:], ['', '1 more error'])
        self.assertEqual(lines(500)[-2:], ['', '480 more errors'])
        self.assertEqual(len(lines(500)), 20 * 4 + 1)

    def test_json_lists_every_error(self):
        found = self.rejection('fn main() { let a = 1 a = true' + ' print(-true)' * 30 + ' }').to_json()
        self.assertEqual((found['schema'], found['file'], len(found['errors'])), ('anvil-diagnostic/1', 't.mend', 32))
        self.assertEqual(found['errors'][0], {
            'severity': 'error', 'code': 'E0302', 'message': 'cannot assign to immutable binding a',
            'line': 1, 'column': 23, 'span': [22, 23],
            'notes': [{'message': 'declare it with let mut to allow assignment', 'line': 1, 'column': 17, 'span': [16, 17]}]})

    def test_semicolon_is_explained(self):
        with self.assertRaises(Diagnostic) as caught:
            parsing.parse(src('fn main() {\n  let a = 1;\n}'))
        self.assertEqual(caught.exception.render(), '''\
t.mend:2:12: error[E0001]: Mend has no semicolons, remove it
  2 |   let a = 1;
    |            ^''')

    def test_enumeration_messages(self):
        for body, message in {
            'match d { a { } }': 'this match of D also needs b, long, or else',
            'match d { a { } else { } a { } }': 'else is the last part of a match',
            'match d { a { } a { } else { } }': 'a was handled before, so this never runs',
            'match d { a { } b { } long { } else { } }': 'every case is handled, so this else never runs',
            'match d { a { } b { } lon { } }': 'D has no case lon, did you mean long?',
            'match d { a(x) { } else { } }': 'a has no fields',
            'match d { a() { } }': 'expected identifier',
            'match d { a(x: 1) { } }': 'in a match, the fields of a case are written without values',
            'let e = D.a(1)': 'expected the name of a field and :, as in D.a(field: 1)',
            'let e = D.a()': 'expected the name of a field and :, as in D.a(field: 1)',
            'let e = D.a(x: 1)': 'a has no fields, write D.a',
            'match d { D.a { } }': 'in a match, a case is written without its type',
            'match d { 1 { } }': 'expected the name of a case, else or }',
            'match 1 { a { } }': 'match takes a value of an enumeration, found i64',
            'print(d)': 'print takes a number, bool or str, found D',
            'print(d < D.b)': 'expected i64, found D',
            'print([d] == [d])': '== compares numbers or bool, found [1 of D]',
            'print(d == E.a)': 'expected D, found E',
            'D.a = d': 'D.a is a case, which cannot change',
            'let e = D(a: 1)': 'D is an enumeration, write D.a',
            'let e = D.other': 'D has no case other',
            'let e: [2 of D] = [d]': 'expected [2 of D], found [1 of D]',
        }.items():
            with self.subTest(body):
                self.assertEqual(self.rejection('enum D { a, b, long } enum E { a } fn main() { let d = D.a ' + body + ' }').message, message)

    def test_messages_about_cases_with_fields(self):
        for body, message in {
            'let e = F.at(p: 1)': 'at also needs q',
            'let e = F.at(p: 1, q: 2, p: 3)': 'p is given twice',
            'let e = F.at(p: 1, r: 2)': 'at has no field r',
            'let e = F.at': 'at has fields, write F.at(p: ..., ...)',
            'let e = F(p: 1)': 'F is an enumeration, write F.at(p: ..., ...)',
            'let e = f.at(p: 1)': 'f is a variable, and only an enumeration has cases',
            'let e = main.at(p: 1)': 'main is a function, and only an enumeration has cases',
            'let e = S.at(p: 1)': 'S is a structure, write S(a: ...)',
            'let e = G.at(p: 1)': 'unknown enumeration G',
            'match f { at(p) { } no { } }': 'at also has q, write at(p, q)',
            'match f { at { } no { } }': 'at also has p, q, write at(p, q)',
            'match f { at(p, r) { } no { } }': 'at has no field r',
            'match f { at(p, q) { p = 1 } no { } }': 'cannot assign to immutable binding p',
            'match f { at(p, q) { } no { print(p) } }': 'unknown binding p',
            'print(f.p)': 'the fields of a case are only reachable in a match',
            'print(f == F.no)': 'F has cases with fields, so it cannot be compared, use match',
            'print(f)': 'print takes a number, bool or str, found F',
            'F.at(p: 1, q: 2)': 'expected =',
        }.items():
            with self.subTest(body):
                text = 'enum F { at(p: i64, q: i64), no } struct S { a: i64 } fn main() { let f = F.no ' + body + ' }'
                self.assertEqual(self.rejection(text).message, message)
        for text, message in {
            'enum A { a() }': 'a case without fields has no parentheses',
            'enum A { a(mut b: i64) }': 'expected identifier',
            'enum A { a(b: i64, b: i64) }': 'duplicate field b',
            'enum A { a(b: [i64]) } struct S { c: [2 of A] }': 'A owns an array, so it cannot be inside another array yet',
            'enum A { a(b: S), c } struct S { c: [i64] } fn f(a: [A]) { }': 'A owns an array, so it cannot be inside another array yet',
            'import File from system enum A { a(b: File) } fn f(a: [A]) { }': 'A owns a file, so it cannot be inside an array yet',
            'enum A { a(b: [A]) }': 'A contains itself',
            'enum A { a(b: A) }': 'A contains itself',
            'enum A { a(b: S) } struct S { a: [2 of A] }': 'S contains itself',
            'enum A { a(b: [16777216 of [3 of i64]]) }': '[16777216 of [3 of i64]] needs more than 268435456 bytes',
        }.items():
            with self.subTest(text):
                self.assertEqual(self.rejection(text + ' fn main() {}').message, message)

    def test_cases_share_places_of_the_same_type(self):
        found = module('enum D { x } enum F { a(p: i64, q: D, r: i64), b(s: f64), c(t: i64, u: u8, v: u8), d } fn main() { let f = F.d }')
        self.assertEqual([(slot.name, slot.ty) for slot in found.structs[0].fields],
                         [('case', 'u8'), ('field1', 'i64'), ('field2', 'u8'), ('field3', 'i64'), ('field4', 'f64'), ('field5', 'u8')])
        ir.validate(found)

    def test_an_enumeration_is_a_byte(self):
        found = module('enum D { a, b } struct S { d: D, all: [3 of D] } fn f(d: [D]) -> D { return d[0] } fn main() { let d = [D.a, D.b] f(d) }')
        self.assertEqual([slot.ty for slot in found.structs[0].fields], ['u8', '[3 of u8]'])
        self.assertEqual([slot.ty for f in found.functions for slot in f.slots], ['[u8]', '[2 of u8]'])
        self.assertEqual(found.functions[0].result, 'u8')
        ir.validate(found)

    def test_expect_does_not_show_the_number_of_a_case(self):
        text = 'import expect from system enum D { a, b } fn main() { expect(D.a == D.b) }'
        with self.assertRaises(interpreter.Trap) as caught:
            interpreter.run(checker.check(parsing.parse(src(text))), lambda b: None)
        self.assertNotRegex(str(caught.exception), '[0-9] ==')

    def test_array_messages(self):
        for body, message in {
            'print([1, 2, 3][3])': 'index 3 is outside an array of 3',
            'print([1].size)': 'an array has no field size, only len',
            'let a: [3 of i64] = [1, 2]': 'expected [3 of i64], found [2 of i64]',
            'print([1])': 'print takes a number, bool or str, found [1 of i64]',
            'print(1[0])': 'expected an array, found i64',
            'let n = 3 let a = [n of 0]': 'the length of an array must be an integer literal, or write new before the array',
            'let a: [n of i64] = 1': 'the length of an array must be an integer literal',
            'let a = [0 of 0]': 'an array has 1 to 16777216 elements',
            'let a = []': 'an array needs at least one element',
            'print([1].5)': 'expected the name of a field',
            'a 1': 'expected =, [, . or ( after identifier',
        }.items():
            with self.subTest(body):
                self.assertEqual(self.rejection('fn main() { ' + body + ' }').message, message)

    def test_structure_messages(self):
        for body, message in {
            'print(P(x: 1).x)': 'P also needs y, z',
            'print(P(1, 2, 3).x)': 'P is a structure, write P(x: ..., ...)',
            'print(P(x: 1, x: 2).x)': 'x is given twice',
            'print(P(q: 1).x)': 'P has no field q',
            'print(P(x: 1, y: 2, z: true))': 'print takes a number, bool or str, found P',
            'print(main(x: 1))': 'main is a function, its arguments have no names',
            'print(Q(x: 1))': 'unknown structure Q',
            'print(1.x)': 'expected an array or a structure, found i64',
            'let mut a = [1] a.len = 2': 'the length of an array cannot change',
            'let a: Q = 1': 'unknown type Q, expected i64, f64, u8, bool, str, a structure or an enumeration',
            'P(x: 1)': 'a value is not a statement',
            'let a = [2 of [16777216 of "a"]]': '[2 of [16777216 of str]] needs more than 268435456 bytes',
        }.items():
            with self.subTest(body):
                text = 'struct P { x: i64, y: i64, z: bool } fn main() { ' + body + ' }'
                self.assertEqual(self.rejection(text).message, message)
        for text, message in {'struct A { b: B } struct B { a: A }': 'A contains itself', 'struct A {}': 'a structure needs at least one field',
                              'struct str { a: i64 }': 'str is a built-in type', 'struct A { a: i64, a: i64 }': 'duplicate field a',
                              'struct A { a: i64 } fn A() {}': 'duplicate function A', 'let': 'expected fn, struct, enum or extern'}.items():
            with self.subTest(text):
                self.assertEqual(self.rejection(text + ' fn main() {}').message, message)

    def test_invalid_utf8(self):
        with self.assertRaises(Diagnostic) as caught:
            Source('t.mend', b'fn main() {\n\xff}')
        self.assertEqual((caught.exception.code, caught.exception.position), ('E0004', (2, 1)))


class IRValidation(unittest.TestCase):
    TEXT = 'fn f(a: i64) -> i64 { if a > 1 && a < 9 { return a + 1 } return 0 } fn main() { print(f(3)) }'

    def broken(self, change, message):
        m = copy.deepcopy(module(self.TEXT))
        ir.validate(m)
        change(m.functions[0])
        with self.assertRaisesRegex(ir.InvalidIR, message):
            ir.validate(m)

    def test_rejects_malformed_modules(self):
        def find(f, op):
            return next(i for b in f.blocks for i in b.instructions if i.op == op)
        self.broken(lambda f: setattr(f.blocks[0], 'terminator', None), 'terminator')
        self.broken(lambda f: f.blocks[0].terminator.targets.__setitem__(0, 99), 'unknown block')
        self.broken(lambda f: setattr(find(f, 'add'), 'args', (99, 99)), 'undefined register')
        self.broken(lambda f: setattr(find(f, 'load'), 'imm', 99), 'unknown slot')
        self.broken(lambda f: setattr(find(f, 'const'), 'ty', 'bool'), 'type')
        self.broken(lambda f: setattr(find(f, 'add'), 'dst', find(f, 'load').dst), 'defined twice')
        self.broken(lambda f: setattr(find(f, 'add'), 'op', 'xor'), 'unknown operation')
        self.broken(lambda f: setattr(f, 'result', 'bool'), 'return')

    def test_rejects_use_not_defined_on_every_path(self):
        def change(f):
            # A register from the right operand is not available where it was skipped.
            skipped = f.blocks[f.blocks[0].terminator.targets[0]]
            ret = next(b.terminator for b in reversed(f.blocks) if b.terminator.kind == 'return')
            ret.args = (next(i.dst for i in skipped.instructions if i.ty == 'i64'),)
        self.broken(change, 'undefined register')

    ARRAYS = ('fn f(a: [2 of i64], i: i64) -> [2 of i64] { let mut b = [a[i], 2] b[i] = 3 b = [2 of 4] return b } '
              'fn main() { print(f([1, 2], 0)[1]) }')

    def test_rejects_malformed_array_operations(self):
        def change(wanted, **fields):
            def apply(f):
                item = next(i for b in f.blocks for i in b.instructions if i.op == wanted)
                for name, value in fields.items():
                    setattr(item, name, value(f, item) if callable(value) else value)
            return apply

        def argument(at, ty):
            """Replace an argument by some register of another type."""
            def value(f, item):
                other = next(i.dst for b in f.blocks for i in b.instructions if i.ty == ty)
                return tuple(other if n == at else arg for n, arg in enumerate(item.args))
            return value

        cases = [(change('address', imm=1), 'address of a slot that holds i64'),
                 (change('address', imm=99), 'unknown slot'),
                 (change('load', imm=0), r'load of a slot that holds \[2 of i64\]'),
                 (change('address', ty='&[3 of i64]'), 'address result'),
                 (change('index', args=argument(0, 'i64')), 'index needs a reference, found i64'),
                 (change('index', args=argument(1, '&[2 of i64]')), 'index operand'),
                 (change('index', ty='&bool'), 'index result'),
                 (change('read', ty='bool'), 'read result'),
                 (change('read', args=argument(0, '&[2 of i64]')), r'read of \[2 of i64\]'),
                 (change('write', args=argument(1, '&[2 of i64]')), 'write operand'),
                 (change('write', args=argument(0, '&[2 of i64]')), r'write of \[2 of i64\]'),
                 (change('write', op='fill'), 'fill needs a reference to an array, found &i64'),
                 (change('write', op='copy'), 'copy of i64'),
                 (change('part', imm=2), r'part 2 is outside \[2 of i64\]'),
                 (change('part', imm=-1), r'part -1 is outside \[2 of i64\]'),
                 (change('fill', args=argument(1, '&[2 of i64]')), 'fill operand'),
                 (change('copy', args=argument(1, 'i64')), 'copy operand'),
                 (lambda f: setattr(f, 'result', '[3 of i64]'), 'result result'),
                 (lambda f: setattr(f, 'result', 'i64'), 'result place in a function that returns i64'),
                 (change('write', op='print', args=lambda f, item: item.args[:1]), 'print')]
        for apply, message in cases:
            with self.subTest(message):
                m = copy.deepcopy(module(self.ARRAYS))
                ir.validate(m)
                apply(m.functions[0])
                with self.assertRaisesRegex(ir.InvalidIR, message):
                    ir.validate(m)

    def test_rejects_a_field_that_does_not_exist(self):
        for number, message in (1, 'part result'), (2, 'part 2 is outside P'):
            m = module('struct P { a: i64, b: bool } fn main() { let p = P(a: 1, b: true) print(p.b) }')
            ir.validate(m)
            next(i for b in m.functions[0].blocks for i in b.instructions if i.op == 'part').imm = number
            with self.assertRaisesRegex(ir.InvalidIR, message):
                ir.validate(m)

    def test_array_results_need_a_place(self):
        m = module(self.ARRAYS)
        call = next(i for b in m.functions[1].blocks for i in b.instructions if i.op == 'call')
        call.args = call.args[:-1]
        with self.assertRaisesRegex(ir.InvalidIR, 'call operand'):
            ir.validate(m)

    def test_passing_an_array_does_not_copy(self):
        m = module('fn f(a: [2 of i64]) -> i64 { return a[0] + a.len } '
                   'fn g(a: [2 of i64]) -> [2 of i64] { return [f(a), f([1, 2])] } '
                   'fn h(p: P) -> i64 { return f(p.a) + p.a[1] } struct P { a: [2 of i64] } '
                   'fn main() { let a = g([2 of 0]) print(f(g(a)) + f(a)) print(h([P(a: g(a))][0])) }')
        self.assertNotIn('copy', [i.op for f in m.functions for b in f.blocks for i in b.instructions])

    def test_text_dump_attributes_output_to_source(self):
        text = ir.to_text(module('fn main() {\n  print("hi")\n}'))
        self.assertRegex(text, r'print %0\s+; 2:3 effects: io')

    def test_json_dump_has_schema_and_spans(self):
        data = ir.to_json(module('fn main() { print(1 + 2) }'))
        self.assertEqual(data['schema'], 'anvil-ir/0')
        add = data['functions'][0]['blocks'][0]['instructions'][2]
        self.assertEqual((add['op'], add['span'], add['effects']), ('add', [18, 23], ['trap']))


if __name__ == '__main__':
    unittest.main()
