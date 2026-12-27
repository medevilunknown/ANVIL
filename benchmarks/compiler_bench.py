"""Time each compiler stage on generated source.

Usage from the repository root: python3 benchmarks/compiler_bench.py [--out FILE.json]
Runs in under a minute. Refuses to overwrite an existing result file.
"""
import argparse
import gc
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path[0] = str(ROOT)

from compiler import checker, emit_c, ir, lexer, lowering, parsing  # noqa: E402
from compiler.source import Source  # noqa: E402

UNIT = '''
fn is_prime_{n}(n: i64) -> bool {{
    if n < 2 {{
        return false
    }}
    let mut divisor = 2
    while divisor * divisor <= n {{
        if n % divisor == 0 {{
            return false
        }}
        divisor = divisor + 1
    }}
    return true
}}

// Exercise strings, calls and short-circuit operators.
fn describe_{n}(value: i64, loud: bool) -> str {{
    if is_prime_{n}(value) && (loud || value > 100) {{
        return "prime {n}"
    }} else if value == 0 {{
        return "zero"
    }}
    return "composite"
}}
'''
STAGES = ('lex', 'parse', 'check', 'lower', 'validate', 'emit_c')


def generate(copies):
    calls = ''.join(f'    print(describe_{n}({n}, true))\n' for n in range(copies))
    return ''.join(UNIT.format(n=n) for n in range(copies)) + 'fn main() {\n' + calls + '}\n'


def stages(data):
    """One pass through the compiler. parse includes its own lexing."""
    times = {}

    def timed(name, call):
        start = time.perf_counter()
        result = call()
        times[name] = (time.perf_counter() - start) * 1000
        return result

    source = Source('bench.mend', data)
    timed('lex', lambda: lexer.tokenize(source))
    tree = timed('parse', lambda: parsing.parse(source))
    timed('check', lambda: checker.check(tree))
    module = timed('lower', lambda: lowering.lower(tree))
    timed('validate', lambda: ir.validate(module))
    return times, timed('emit_c', lambda: emit_c.emit(module))


def summary(values):
    return {'median': round(statistics.median(values), 3), 'min': round(min(values), 3),
            'max': round(max(values), 3), 'runs': [round(v, 3) for v in values]}


def process(command, runs, **kwargs):
    """Wall time in ms after one unrecorded warm-up run."""
    values = []
    for _ in range(runs + 1):
        start = time.perf_counter()
        subprocess.run(command, check=True, stdout=subprocess.DEVNULL, **kwargs)
        values.append((time.perf_counter() - start) * 1000)
    return summary(values[1:])


def output(command):
    try:
        return subprocess.check_output(command, text=True, stderr=subprocess.STDOUT, cwd=ROOT).splitlines()[0]
    except (OSError, subprocess.CalledProcessError, IndexError):
        return None


def main():
    cli = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    cli.add_argument('--out', type=Path)
    cli.add_argument('--runs', type=int, default=7)
    args = cli.parse_args()
    if args.out and args.out.exists():
        cli.error(f'{args.out} exists, choose a new name')
    rust = ROOT / 'crates/anvil-syntax/target/release/anvil-syntax'
    if shutil.which('cargo'):
        subprocess.run(['cargo', 'build', '--release', '--quiet', '--offline'],
                       cwd=rust.parents[2], check=True)
    report = {
        'schema': 'anvil-compiler-bench/0', 'unit': 'ms', 'date': time.strftime('%Y-%m-%d'),
        'revision': output(['git', 'rev-parse', 'HEAD']),
        'modified': bool(output(['git', 'status', '--porcelain', '--', 'compiler', 'crates'])),
        'host': {'system': platform.system(), 'release': platform.release(), 'machine': platform.machine(),
                 'cpu': output(['sysctl', '-n', 'machdep.cpu.brand_string']), 'cpus': os.cpu_count()},
        'tools': {'python': platform.python_version(), 'cc': output(['cc', '--version']),
                  'rustc': output(['rustc', '--version'])},
        'cases': [],
    }
    for copies in (10, 100, 400):
        text = generate(copies)
        data = text.encode()
        code = stages(data)[1]  # warm-up
        samples = []
        for _ in range(args.runs):
            gc.collect()
            samples.append(stages(data)[0])
        with tempfile.TemporaryDirectory() as tmp:
            path, obj = Path(tmp) / 'bench.mend', Path(tmp) / 'bench.o'
            path.write_bytes(data)
            case = {
                'lines': text.count('\n'), 'bytes': len(data), 'c_bytes': len(code.encode()),
                'stages': {name: summary([s[name] for s in samples]) for name in STAGES},
                'cc_to_object': {opt: process(['cc', '-std=c11', opt, '-c', '-x', 'c', '-', '-o', str(obj)],
                                              3, input=code.encode()) for opt in ('-O0', '-O2')},
                'syntax_tree_process': {
                    'python': process([sys.executable, 'compiler/anvil.py', 'emit-ast', str(path)], 5, cwd=ROOT),
                    'rust': process([str(rust), str(path)], 5) if rust.exists() else None},
                'check_process': {
                    'python': process([sys.executable, 'compiler/anvil.py', 'check', str(path)], 5, cwd=ROOT),
                    'rust': process([str(rust), '--check', str(path)], 5) if rust.exists() else None},
                'c_process': {
                    'python': process([sys.executable, 'compiler/anvil.py', 'emit-c', str(path)], 5, cwd=ROOT),
                    'rust': process([str(rust), '--c', str(path)], 5) if rust.exists() else None},
            }
        report['cases'].append(case)
        total = sum(case['stages'][s]['median'] for s in STAGES[1:])
        print(f"{case['lines']} lines: frontend {total:.1f} ms", end=' (')
        print(', '.join(f"{s} {case['stages'][s]['median']:.1f}" for s in STAGES), end='); ')
        print(', '.join(f"cc {o} {v['median']:.0f}" for o, v in case['cc_to_object'].items()), end='; ')
        print('; '.join(f'{label} ' + ', '.join(f"{k} {v['median']:.1f}" for k, v in case[key].items() if v)
                        for label, key in (('tree as JSON:', 'syntax_tree_process'), ('check:', 'check_process'),
                                           ('emit C:', 'c_process'))))
    if args.out:
        args.out.write_text(json.dumps(report, indent=1) + '\n')


if __name__ == '__main__':
    main()
