"""Run every test at the same time, each in a process of its own: python3 -m tests.parallel [WORD...]

With words, only tests whose name contains one of them. The same tests run one after the other with
python3 -m unittest discover -s tests. With cargo installed, this also runs
cargo test and cargo clippy.
"""
import argparse
import os
import shutil
import subprocess
import sys
import time
import unittest
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATE = ROOT / 'crates/anvil'


def names(suite):
    for item in suite:
        if isinstance(item, unittest.TestSuite):
            yield from names(item)
        else:
            yield item.id()


def run(command, folder):
    start = time.perf_counter()
    done = subprocess.run(command, cwd=folder, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    return done.returncode, time.perf_counter() - start, done.stdout.decode(errors='replace')


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('words', nargs='*', metavar='WORD')
    parser.add_argument('--jobs', type=int, default=os.cpu_count(), help='tests at the same time, default one per core')
    args = parser.parse_args()
    start = time.perf_counter()
    found = unittest.defaultTestLoader.discover(str(ROOT / 'tests'), top_level_dir=str(ROOT))
    jobs = {name: ([sys.executable, '-m', 'unittest', name], ROOT) for name in names(found)}
    if shutil.which('cargo'):
        # Several tests need it. They must not build it themselves, see build_rust in test_differential.py.
        subprocess.run(['cargo', 'build', '--release', '--quiet', '--offline'], cwd=CRATE, check=True)
        os.environ['ANVIL_RUST_IS_BUILT'] = '1'
        jobs['cargo test'] = ['cargo', 'test', '--quiet', '--offline'], CRATE
        jobs['cargo clippy'] = ['cargo', 'clippy', '--quiet', '--offline', '--', '-D', 'warnings'], CRATE
    if args.words:
        jobs = {name: job for name, job in jobs.items() if any(word in name for word in args.words)}
    if not jobs:
        print('no test has such a name')
        return 1
    failed, skipped, total = [], 0, 0.0
    with ThreadPoolExecutor(args.jobs) as pool:
        running = {pool.submit(run, *job): name for name, job in jobs.items()}
        for future in as_completed(running):
            name, (status, seconds, output) = running[future], future.result()
            total += seconds
            state = 'FAIL' if status else 'skip' if 'OK (skipped=' in output else 'ok'
            skipped += state == 'skip'
            print(f'{state:<4} {seconds:6.1f} s  {name}', flush=True)
            if status:
                failed.append((name, output))
    for name, output in failed:
        print(f'\n===== {name}\n{output[-6000:]}')
    print(f'\n{len(jobs)} jobs: {len(jobs) - len(failed) - skipped} passed, {len(failed)} failed, {skipped} skipped. '
          f'{time.perf_counter() - start:.1f} s, one after the other {total:.1f} s')
    return 1 if failed else 0


if __name__ == '__main__':
    sys.exit(main())
