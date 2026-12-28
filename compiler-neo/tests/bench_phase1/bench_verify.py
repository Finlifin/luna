#!/usr/bin/env python3
"""Measure the P1 verify workload on Linux with 1, 4 and 16 workers."""

import argparse
from collections import Counter
from hashlib import sha256
import json
import os
from pathlib import Path
import re
from statistics import median

from bench_incremental import run
from compare_artifacts import digest


JOBS = (1, 4, 16)
BOUNDARY = re.compile(r'\[analysis\] stage=(\w+)(?: count=(\d+) previous_us=\d+)? monotonic_us=\d+')
WAVE = re.compile(r'verify-wave (prepare|infer|seal) tasks=(\d+) wall_us=\d+ '
                  r'task_us=\d+ longest_us=\d+ decl=\d+ exprs=\d+ name=.*')
END = re.compile(r'\[luna-safe\] exit=0 elapsed=([\d.]+)s peak_rss=(\d+) MiB')
SUMMARY = re.compile(r'check: ok \(0 errors?, (\d+) warnings?, [\d.]+s\)')
TIMING = re.compile(r'=== LUNA_TIMINGS \(total: ([\d.]+) ms, units: 0, products: 0\) ===')
PHASE = re.compile(r'  (\S+) +([\d.]+) ms +\( *[\d.]+%\)')


def input_id(opts):
    sources = [opts.package / 'package.fl', *sorted((opts.package / 'src').rglob('*.fl'))]
    if len(sources) < 2:
        raise ValueError('missing verify sources')
    files = {str(path): digest(path) for path in sources}
    return dict(compiler=digest(opts.luna),
                package=sha256(json.dumps(files, sort_keys=True).encode()).hexdigest())


def observations(log):
    tasks = Counter()
    waves = 0
    diagnostics = []
    stages = []
    totals = []
    summaries = []
    results = []
    in_timings = False
    for line in log.splitlines():
        if in_timings and PHASE.fullmatch(line):
            continue
        in_timings = False
        if not line or line.startswith('[luna-safe] waiting for '):
            continue
        if boundary := BOUNDARY.fullmatch(line):
            stages.append(boundary.groups())
        elif wave := WAVE.fullmatch(line):
            waves += 1
            tasks[wave[1]] += int(wave[2])
        elif table := TIMING.fullmatch(line):
            totals.append(float(table[1]))
            in_timings = True
        elif summary := SUMMARY.fullmatch(line):
            summaries.append(int(summary[1]))
        elif result := END.fullmatch(line):
            results.append((float(result[1]), int(result[2])))
        else:
            diagnostics.append(line)
    if len(results) != 1 or len(summaries) != 1 or len(totals) != 1:
        raise ValueError('expected one successful check with a timing report')
    if any(tasks[phase] <= 0 for phase in ('prepare', 'infer', 'seal')):
        raise ValueError('missing verification task counts')
    wall_s, rss = results[0]
    return dict(wall_s=wall_s, peak_mib=rss, total_ms=totals[0], warnings=summaries[0],
                tasks=dict(tasks), waves=waves, stages=stages,
                diagnostics=sha256('\n'.join(diagnostics).encode()).hexdigest())


def summarize(report):
    measures = {}
    for jobs in JOBS:
        rows = [row for row in report['rows'] if row['jobs'] == jobs]
        measures[jobs] = dict(wall_s=median(r['wall_s'] for r in rows),
                              cpu_with_wrapper_s=median(r['cpu_with_wrapper_s'] for r in rows),
                              peak_mib=max(r['peak_mib'] for r in rows))
    report['scaling'] = measures
    if measures[16]['wall_s'] > measures[4]['wall_s']:
        report['failures'].append('16 workers slower than 4')
    if measures[16]['cpu_with_wrapper_s'] >= measures[4]['cpu_with_wrapper_s']:
        report['failures'].append('16 workers did not reduce CPU time')
    for field in ('diagnostics', 'warnings', 'tasks', 'stages'):
        if any(r[field] != report['rows'][0][field] for r in report['rows']):
            report['failures'].append(f'inconsistent {field}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--luna', type=Path, required=True)
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--sysroot', type=Path, default=Path('library'))
    parser.add_argument('--package', type=Path, default=Path('compiler-neo/verify'))
    parser.add_argument('--rounds', type=int, default=3)
    parser.add_argument('--timeout', type=int, default=360)
    opts = parser.parse_args()
    if opts.rounds < 3 or opts.timeout <= 0:
        parser.error('use at least three rounds and a positive timeout')
    opts.out.mkdir(parents=True)
    report = dict(inputs=input_id(opts), rows=[], complete=False, failures=[])
    os.environ['LUNA_ANALYSIS_TIMINGS'] = '0'
    os.environ['LUNA_VERIFY_TIMINGS'] = '1'
    path = opts.out / 'report.json'
    try:
        for rep in range(opts.rounds):
            shift = rep % len(JOBS)
            for jobs in JOBS[shift:] + JOBS[:shift]:
                label = f'r{rep}-j{jobs}'
                args = ['check', str(opts.package), '--sysroot', str(opts.sysroot),
                        '--no-cache', '-j', str(jobs)]
                log, cpu = run(opts, opts.luna, args, label, jobs)
                if input_id(opts) != report['inputs']:
                    raise ValueError('compiler or package changed during measurement')
                row = dict(label=label, jobs=jobs, cmd=args, cpu_with_wrapper_s=cpu,
                           **observations(log))
                report['rows'].append(row)
                print(label, row, flush=True)
        summarize(report)
        report['complete'] = True
    finally:
        path.write_text(json.dumps(report, indent=2) + '\n')
    print(report['scaling'], report['failures'])
    return int(bool(report['failures']))


if __name__ == '__main__':
    raise SystemExit(main())
