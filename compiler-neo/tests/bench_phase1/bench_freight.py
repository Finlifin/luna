#!/usr/bin/env python3
"""Replay a private dispatch edit in freight against the standard 1,500-tick ledger."""

import argparse
import json
from pathlib import Path
import random
import re
import shutil
import sys

sys.path.insert(0, 'demos')
import corpus
from bench_incremental import run
from compare_artifacts import digest


def build(opts, app, config, label, cache, executable):
    exe = opts.out / executable
    args = ['build', str(app), '--sysroot', str(opts.sysroot), '--cache-dir',
            str(opts.out / cache), '-j', str(opts.jobs), '--backend=tpde',
            '--opt-level', '0', '-o', str(exe)]
    log, cpu = run(opts, opts.luna, args, label, opts.jobs)
    seconds, rss = re.search(r'elapsed=([\d.]+)s peak_rss=(\d+) MiB', log).groups()
    timing = re.search(r'units: (\d+), products: (\d+)', log)
    output = opts.out / label
    output.mkdir(exist_ok=True)
    run(opts, exe, [str(opts.out / 'city.map'), str(config['ticks']), str(config['rate']),
                    str(output / 'ledger.csv')], label + '-run', 1)
    row = dict(sha256=digest(exe), ledger=digest(output / 'ledger.csv'), wall_s=float(seconds),
               peak_mib=int(rss), cpu_with_wrapper_s=cpu, units=int(timing[1]) if timing else None,
               result=corpus.freight(opts.out, output, config))
    opts.report[label] = row
    print(label, row, flush=True)
    return row['sha256'], row['ledger']


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--luna', type=Path, required=True)
    parser.add_argument('--sysroot', type=Path, default=Path('library'))
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--jobs', type=int, default=4)
    parser.add_argument('--timeout', type=int, default=150)
    opts = parser.parse_args()
    if not 1 <= opts.jobs <= 128:
        parser.error('jobs must be in 1..128')
    opts.out.mkdir(parents=True)
    app = opts.out / 'demos/freight'
    shutil.copytree('demos/freight', app)
    (opts.out / 'packages').symlink_to(Path('packages').resolve(), target_is_directory=True)

    # Reproduce corpus.prepare's RNG sequence through district generation.
    count, _, side, ticks, _ = corpus.SIZES['standard']
    rng = random.Random(42)
    corpus.relations(opts.out, count, rng)
    corpus.district(opts.out / 'city.map', side, rng)
    config = dict(ticks=ticks, rate=256)

    src = app / 'src/main.fl'
    original = src.read_text()
    before = 'let eta = travel + (if ready > travel { ready } else { travel }) + 1usize;'
    if original.count(before) != 1:
        raise RuntimeError('expected one dispatch estimate')
    after = before.replace('1usize', '2usize')
    failures = []
    opts.report = dict(compiler=digest(opts.luna), complete=False, failures=failures)

    def measure(label, cache='cache', executable='freight'):
        return build(opts, app, config, label, cache, executable)

    try:
        first = measure('cold')
        if measure('warm') != first:
            failures.append('warm build diverged')
        if measure('relink', executable='freight2') != first:
            failures.append('fresh output path diverged')
        src.write_text(original.replace(before, after))
        edit = measure('edit')
        fresh = measure('fresh', 'oracle', 'freight3')
        if edit != fresh:
            failures.append('incremental executable or ledger differs from fresh build')
        if edit[1] == first[1]:
            failures.append('edit did not affect ledger')
        src.write_text(original)
        if measure('restore') != first:
            failures.append('restored build diverged')
        if opts.report['warm']['wall_s'] > 0.5 or opts.report['edit']['wall_s'] > 1:
            failures.append('P4 budget exceeded')
        opts.report['complete'] = True
    finally:
        src.write_text(original)
        (opts.out / 'report.json').write_text(json.dumps(opts.report, indent=2) + '\n')
    print(failures)
    return int(bool(failures))


if __name__ == '__main__':
    raise SystemExit(main())
