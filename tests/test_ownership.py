"""Arrays made with new are freed exactly once and never used afterwards."""
import copy
import os
import re
import subprocess
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from compiler import anvil, emit_c, interpreter, ir, ownership
from compiler.layout import owned_by
from compiler.source import Source
from tests import generate
from tests.test_conformance import CC, CORPUS, STRICT, frontend, interpret, native

# The sanitizer finds a wrong use, and the counters what is never freed.
COUNTED = '''
static long made, freed;
static void *counted_malloc(size_t size) { made++; return malloc(size); }
static void counted_free(void *item) { freed += item != NULL; free(item); }
'''
SANITIZER = ['-O1', '-g', '-fsanitize=address,undefined', '-fno-sanitize-recover=all']


def program(text):
    return frontend(Source('t', text.encode()))


def counted(tree, folder, name, flags):
    """Run a program that writes how many arrays it made and freed as the last line of its errors."""
    code = emit_c.emit(anvil.to_module(tree))
    code = code.replace(' malloc(', ' counted_malloc(').replace('  free(', '  counted_free(')
    code = code.replace('#include <stdlib.h>', '#include <stdlib.h>' + COUNTED, 1)
    # The arguments of the program are never freed.
    kept = code.count(' = counted_malloc((size_t)(count')
    code, count = re.subn(r'^  mend_main\(.*\);\n', lambda call: f'{call[0]}  fprintf(stderr, "%ld %ld", made - {kept}, freed);\n', code, flags=re.M)
    assert count == 1
    exe = Path(folder) / name
    subprocess.run([CC, *STRICT, *flags, '-x', 'c', '-', '-o', str(exe), '-lm'], input=code.encode(), check=True)
    # A program that stops, with a trap or by itself, frees nothing, which is fine. The counters find what is lost otherwise.
    env = {**os.environ, 'ASAN_OPTIONS': 'detect_leaks=0'}
    done = subprocess.run([str(exe)], stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=60, env=env)
    return done.stdout, done.returncode, done.stderr.decode()


def sanitizes():
    with tempfile.TemporaryDirectory() as tmp:
        build = [CC, *SANITIZER, '-x', 'c', '-', '-o', str(Path(tmp) / 'a')]
        return subprocess.run(build, input=b'int main(void) { return 0; }', stderr=subprocess.DEVNULL).returncode == 0


class Counter(interpreter.Interpreter):
    made, stopped = 0, False

    def value(self, node, env):
        try:
            return super().value(node, env)
        except interpreter.Stopped:
            self.stopped = True
            raise

    def owned(self, node, env):
        before = self.arrays
        array = super().owned(node, env)
        self.made += type(node).__name__ == 'New'
        assert self.arrays >= before or type(node).__name__ != 'New'
        return array


class Ownership(unittest.TestCase):
    def test_native_programs_free_what_they_make(self):
        """The interpreter frees by a rule of its own, at run time, so equal counts say something about lowering."""
        flags = SANITIZER if sanitizes() else ['-O1']
        texts = [path.read_text() for path in sorted((CORPUS / 'run').glob('*.mend')) if re.search(r'\bnew\b', path.read_text())]
        seed = 0
        while len(texts) < int(os.environ.get('ANVIL_FUZZ', 40)):
            text = generate.program(seed)
            texts += [text] * ('new ' in text)
            seed += 1
        with tempfile.TemporaryDirectory() as tmp, ThreadPoolExecutor(4) as pool:
            jobs = [pool.submit(counted, program(text), tmp, f'p{n}', flags) for n, text in enumerate(texts)]
            finished = 0
            for text, job in zip(texts, jobs):
                machines = []

                def make(*args):
                    machines.append(Counter(*args))
                    return machines[0]

                out, trap = bytearray(), None
                try:
                    status = interpreter.run(program(text), out.extend, make)
                except interpreter.Trap as error:
                    trap = str(error)
                made = machines[0].made
                expected = (bytes(out), 101, trap + '\n') if trap else (bytes(out), 0, f'{made} {made}')
                if machines[0].stopped:
                    expected = (bytes(out), status, '')
                finished += trap is None and not machines[0].stopped and made > 0
                self.assertEqual(job.result(), expected, text)
            self.assertGreater(finished, 10)

    def test_a_missing_or_second_free_is_found(self):
        frees = 0
        files = (CORPUS / 'run/streams.mend').read_text()
        cases = (CORPUS / 'run/enumerations_owners.mend').read_text()
        for text in [files, cases, *map(generate.program, range(250))]:
            module = anvil.to_module(program(text))
            functions = {f.name: f for f in module.functions}
            owning = owned_by({s.name: [field.ty for field in s.fields] for s in module.structs})

            def problem(f):
                return ownership.problem(f, functions, owning)

            for f in module.functions:
                self.assertIsNone(problem(f))
                for n, block in enumerate(f.blocks):
                    for at, item in enumerate(block.instructions):
                        if item.op not in ('free', 'drop', 'get', 'empty'):
                            continue
                        frees += 1
                        kept = block.instructions
                        block.instructions = kept[:at] + kept[at + 1:]
                        self.assertIsNotNone(problem(f), f'{f.name} b{n} without {item}')
                        block.instructions = kept[:at] + [item] + kept[at:]
                        self.assertRegex(problem(f), '(free|drop|get) of .* empty|gone|empty to .*, which has an array')
                        block.instructions = kept
        self.assertGreater(frees, 1000)

    def test_damaged_ownership_is_rejected(self):
        text = '''fn keep(move a: [i64]) -> i64 { return a[0] }
            fn f(n: i64) -> [i64] { let mut a = new [n of 1] let b = a[0] if n > 1 { keep(move a) } else { print(b) } a = new [1 of b] return a }
            fn main() { print(f(2)[0]) }'''
        def broken(change, message, text=text):
            module = copy.deepcopy(anvil.to_module(program(text)))
            f = module.functions[1]
            change(f, [i for b in f.blocks for i in b.instructions])
            with self.assertRaisesRegex(ir.InvalidIR, message):
                ir.validate(module)

        def find(items, op):
            return next(item for item in items if item.op == op)

        def early(f, items):
            """Free the array between the reference to an element and the use of it."""
            block = f.blocks[0].instructions
            block.insert(block.index(find(items, 'read')), ir.Instruction('free', None, None, (), 1, f.span))

        broken(early, 'refers to an array that is gone')
        broken(lambda f, items: f.blocks[0].instructions.remove(find(items, 'store')), 'was given away|disagree|empty|is lost|never freed')
        broken(lambda f, items: find(items, 'take').__setattr__('imm', 0), 'owns nothing')
        broken(lambda f, items: f.takes.__setitem__(0, True), 'takes something that owns no array')
        broken(lambda f, items: find(items, 'new').__setattr__('ty', 'i64'), 'new of i64')
        broken(lambda f, items: find(items, 'free').__setattr__('op', 'load'), 'load of a slot')

        def lost(f, items):
            """Nothing owns the array that a call takes."""
            block = next(b.instructions for b in f.blocks if any(i.op == 'take' for i in b.instructions))
            call = find(block, 'call')
            block.append(ir.Instruction('call', 'i64', 999, call.args, call.imm, call.span))
        broken(lost, 'was given away')

        # The same for arrays inside a structure.
        inside = '''fn look(t: T) -> i64 { return t.n }
            fn f(move t: T, mut u: T) -> T { t2(mut u) let mut d = D(t: move t, b: new [1 of 1]) d.b = new [2 of 2] print(look(d.t)) u = T(a: new d.b, n: 1)
            let e = move d return T(n: e.t.a[0], a: new [1 of 3]) }
            struct T { a: [i64], n: i64 } struct D { t: T, b: [i64] } fn t2(mut t: T) { t.a = new [1 of 2] } fn main() { }'''

        def left_out(op, which=0):
            def change(f, items):
                block = f.blocks[0].instructions
                block.remove([item for item in items if item.op == op][which])
            return change

        def twice(op, which=0):
            def change(f, items):
                item = [item for item in items if item.op == op][which]
                f.blocks[0].instructions.insert(f.blocks[0].instructions.index(item), item)
            return change

        for which, message in ((0, r'\$2\.1, which has an array'), (1, r'\$1\.0, which has an array')):
            broken(left_out('drop', which), message, inside)
            broken(twice('drop', which), 'which is empty|is gone', inside)
        broken(twice('move'), r'move of \$0\.0, which is empty', inside)
        broken(left_out('move'), r'\$2\.0\.0, which is empty', inside)
        broken(left_out('free', -1), 'is never freed', inside)
        broken(twice('free', -1), 'which is empty', inside)
        broken(lambda f, items: f.lends.__setitem__(1, None) or f.lends.append(True), 'lends something without parts', inside)
        broken(lambda f, items: find(items, 'move').__setattr__('op', 'copy'), 'copy of', inside)
        broken(lambda f, items: find(items, 'put').__setattr__('imm', 0), 'put of T', inside)
        broken(lambda f, items: find(items, 'put').__setattr__('imm', 9), 'outside|unknown|part', inside)
        broken(lambda f, items: find(items, 'free').__setattr__('imm', 1), 'owns nothing', inside)

        def stale(f, items):
            """A reference into an array of a structure is used after a function could have replaced the array."""
            block = f.blocks[0].instructions
            call = find(block, 'call')
            part = ir.Instruction('part', '&[i64]', 997, (call.args[0],), 0, f.span)
            block.insert(block.index(call), part)
            block.insert(block.index(call) + 1, ir.Instruction('length', 'i64', 998, (997,), None, f.span))
        broken(stale, 'refers to an array that is gone', inside)

    def test_freed_arrays_stop_the_interpreter(self):
        """If the checker missed something, the interpreter would say so."""
        tree = program('fn keep(move a: [i64]) { } fn main() { let a = new [1 of 1] keep(new a) print(a[0]) }')
        main = tree.functions[1].body.statements
        # What the checker rejects: the variable itself is given away, and then used.
        array = main[1].call.args[0].value
        main[1].call.args[0] = type(main[1].call)(array.span, 'same', array.span, [array], '[i64]')
        same = program('fn same(move a: [i64]) -> [i64] { return a } fn main() { }').functions[0]
        tree.functions.append(same)
        same.params[0].taken = False
        with self.assertRaisesRegex(interpreter.Mistake, 'used after it was freed'):
            interpreter.run(tree, lambda data: None)

    def test_the_memory_can_run_out(self):
        for length in ('9223372036854775807', '1000000000000000000'):
            tree = program(f'fn main() {{ print("before") let a = new [{length} of 1] print(a.len) }}')
            out, status, error = native(tree, ['-O0'])
            self.assertEqual((out, status), (b'before\n', 101))
            self.assertEqual(error.splitlines()[-1], 'trap: not enough memory at 1:37')
            with self.assertRaises(interpreter.LimitReached):
                interpret(tree)

    def test_large_arrays_are_not_on_the_stack(self):
        text = 'fn main() { let n = 20000000 let mut a = new [n of 7] a[n - 1] = 5 print(a.len + a[0] + a[n - 1]) }'
        self.assertEqual(native(program(text), ['-O2'], stack=1024), (b'20000012\n', 0, ''))


if __name__ == '__main__':
    unittest.main()
