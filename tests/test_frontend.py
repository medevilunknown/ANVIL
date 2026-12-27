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
