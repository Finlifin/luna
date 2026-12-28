#!/usr/bin/env python3
"""Linux incremental-build and repeatability probe, using real sysroot and cache files.

Run at the repository root. The output directory must be new. Each compiler
and executable runs via luna_safe.py. LLVM publishes bucketed .flobj files.
The native pipeline instead reports IIR units lowered and products hydrated
via LUNA_TIMINGS. Never infer a .flobj hit rate from an empty cache.
"""
import argparse
import ctypes
from contextlib import contextmanager
import json
import os
from pathlib import Path
from statistics import median
import re
import resource
import struct
import subprocess
import sys
import time

sys.path.insert(0, "compiler-neo/tests/bench_phase1/workloads")
from compile_scale_gen import generate_project, touch_single_function
from compare_artifacts import digest, manifest


def object_ids(cache):
    ids = {}
    for p in cache.glob('*.flobj'):
        s = p.stat()
        ids[p.name] = (s.st_ino, s.st_ctime_ns, s.st_size)
    return ids


def leaf_owners(cache, objects, count):
    """Count generated leaves, excluding wrappers and unrelated sysroot objects."""
    owners = {}
    names = sorted(objects)
    for start in range(0, len(names), 64):
        batch = names[start:start + 64]
        # Inspect definitions only. An undefined call in main or a module
        # combiner must not be mistaken for the object that owns the leaf.
        args = ['nm', '-A', '-P', '--defined-only', *batch]
        out = subprocess.run(args, cwd=cache, stdout=subprocess.PIPE,
                             timeout=60, check=True).stdout
        for line in out.splitlines():
            match = re.match(rb'^(\S+\.flobj):\s+_FL3FZN\d+_cgu_fn_(\d+)XH[a-z2-7]+\s+[tTWw]\s', line)
            if not match:
                continue
            name, leaf = os.fsdecode(match[1]), int(match[2])
            if name not in batch or leaf in owners:
                raise RuntimeError(f'ambiguous definition for leaf {leaf}')
            owners[leaf] = name
    if set(owners) != set(range(count)) or len(set(owners.values())) != count:
        raise RuntimeError('expected a distinct LLVM object for every generated leaf')
    return owners


def leaf_reuse(before, oracle, hits):
    if before[0] == oracle[0]:
        raise RuntimeError('edited leaf retained its original object key')
    reused = set(hits)
    missed = [i for i in range(1, len(oracle))
              if before[i] != oracle[i] or oracle[i] not in reused]
    unchanged = len(oracle) - 1
    return dict(unchanged=unchanged, reused=unchanged - len(missed), misses=missed,
                unchanged_ratio=(unchanged - len(missed)) / unchanged)


@contextmanager
def watched_reads(cache):
    """Observe reads by the build only, excluding our own checksum scans."""
    libc = ctypes.CDLL(None, use_errno=True)
    fd = libc.inotify_init1(os.O_NONBLOCK | os.O_CLOEXEC)
    if fd < 0:
        raise OSError(ctypes.get_errno(), 'inotify_init1')
    try:
        if libc.inotify_add_watch(fd, os.fsencode(cache), 1) < 0:  # IN_ACCESS
            raise OSError(ctypes.get_errno(), 'inotify_add_watch')
        names = set()
        yield names
        while True:
            try:
                data = os.read(fd, 1 << 16)
            except BlockingIOError:
                return
            i = 0
            while i < len(data):
                _, events, _, size = struct.unpack_from('iIII', data, i)
                if events & 0x4000:  # IN_Q_OVERFLOW
                    raise RuntimeError('inotify overflow, use a smaller workload')
                i += 16
                names.add(os.fsdecode(data[i:i+size].rstrip(b'\0')))
                i += size
    finally:
        os.close(fd)


def run(opts, binary, args, label, jobs, *, valid_exits=(0,)):
    cmd = [sys.executable, '-B', 'development/luna_safe.py',
           '--luna-bin', str(binary), '--max-jobs', str(jobs),
           '--timeout', str(opts.timeout), '--max-rss-mib', '1200',
           '--kill-avail-mib', '5900', '--min-avail-mib', '7100', '--', *args]
    path = opts.out / f'{label}.log'
    env = dict(os.environ, LUNA_TIMINGS='1', XDG_CACHE_HOME=str(opts.out.resolve() / label))
    for _ in range(360):
        ru = resource.getrusage(resource.RUSAGE_CHILDREN)
        with path.open('wb') as f:
            rc = subprocess.run(cmd, env=env, stdout=f, stderr=subprocess.STDOUT).returncode
        end = resource.getrusage(resource.RUSAGE_CHILDREN)
        log = path.read_text(errors='replace')
        if rc != 99 or '[luna-safe] ABORT:' not in log:
            break
        time.sleep(3)
    if rc not in valid_exits:
        raise RuntimeError(f'{path}: exited {rc}\n{log[-500:]}')
    return log, round(end.ru_utime - ru.ru_utime + end.ru_stime - ru.ru_stime, 3)


def build(opts, label, backend, jobs, cache):
    exe = opts.out / f'{label}.elf'
    args = ['build', str(opts.out / 'project'), '--sysroot', str(opts.sysroot),
            '--cache-dir', str(cache), '-j', str(jobs), '--backend=' + backend,
            '--opt-level', str(opts.opt_level), '-o', str(exe)]
    log, cpu = run(opts, opts.luna, args, label, jobs)
    elapsed, rss = re.search(r'elapsed=([\d.]+)s peak_rss=(\d+) MiB', log).groups()
    timings = re.search(r'total: ([\d.]+) ms, units: (\d+), products: (\d+)', log)
    runtime, _ = run(opts, exe, ['bench'], label + '-run', 1)
    result = re.search(r'^bench=compile_scale funcs=(\d+) checksum=(\d+)$', runtime, re.M)
    if not result or int(result[1]) != opts.functions:
        raise RuntimeError(f'unexpected runtime output: {runtime}')
    row = dict(label=label, cmd=args, jobs=jobs, backend=backend, wall_s=float(elapsed),
               peak_mib=int(rss), cpu_with_wrapper_s=cpu, sha256=digest(exe), checksum=result[2])
    if timings:
        row.update(total_ms=float(timings[1]), units=int(timings[2]), products=int(timings[3]))
    with (opts.out / 'builds.jsonl').open('a') as f:
        print(json.dumps(row), file=f)
    print(label, elapsed, rss, row.get('units'), row['sha256'][:12], result[2], flush=True)
    return row


def compare(opts, label, older, newer):
    same = older['sha256'] == newer['sha256'] and older['checksum'] == newer['checksum']
    if not same:
        opts.failures.append(label)


def exercise(opts, backend):
    project = opts.out / 'project'
    cache = opts.out / backend
    cache.mkdir()
    jobs = opts.jobs[0]
    cold = build(opts, backend + '-cold', backend, jobs, cache)
    warm = build(opts, backend + '-warm', backend, jobs, cache)
    compare(opts, backend + ' unchanged', cold, warm)
    before = object_ids(cache)
    if backend == 'llvm':
        leaves = leaf_owners(cache, before, opts.functions)
    original = (project / 'src/mod_0000.fl').read_bytes()
    manifest = project / '.scale_manifest.json'
    baseline = manifest.read_bytes()
    touched = touch_single_function(project, 0)
    try:
        updated = touched.read_bytes()
        expected_edit = opts.report.setdefault('edited_leaf', digest(touched))
        if expected_edit != digest(touched):
            raise RuntimeError('inconsistent leaf edits across backends')
        if len(original) != len(updated) or sum(x != y for x, y in zip(original, updated)) != 1:
            raise RuntimeError('expected one byte changed in a leaf body')
        with watched_reads(cache) as reads:
            edit = build(opts, backend + '-edit', backend, jobs, cache)
        after = object_ids(cache)
        oracle = opts.out / (backend + '-oracle')
        fresh = build(opts, backend + '-fresh', backend, jobs, oracle)
        compare(opts, backend + ' edited vs cold', edit, fresh)
        if cold['checksum'] == fresh['checksum']:
            opts.failures.append(backend + ' edit not observable')
        if backend == 'llvm':
            fresh_objects = object_ids(oracle)
            if len(before) < 2 or len(before) != len(fresh_objects):
                raise RuntimeError('missing or inconsistent object count')
            hits = [name for name in fresh_objects if name in before and name in reads
                    and name + '.sum' in reads and before[name] == after.get(name)
                    and digest(cache / name) == digest(oracle / name)]
            fresh_leaves = leaf_owners(oracle, fresh_objects, opts.functions)
            reuse = leaf_reuse(leaves, fresh_leaves, hits)
            opts.report['llvm_leaves'] = reuse
            if reuse['unchanged_ratio'] <= 0.99:
                opts.failures.append('LLVM untouched leaf reuse')
            rate = len(hits) / (len(before) - 1)
            opts.report['llvm_objects'] = dict(before=len(before), created=len(after.keys()-before.keys()),
                                               reused=len(hits), unchanged_ratio=rate)
            if not 0.99 < rate <= 1:
                opts.failures.append('LLVM untouched .flobj reuse')
        else:
            if not cold.get('units') or not edit.get('units'):
                raise RuntimeError('missing native unit counts')
            opts.report[backend] = dict(cold_units=cold['units'], edit_units=edit['units'],
                                        warm_units=warm.get('units'), products=edit['products'])
            if warm.get('units') != 0:
                opts.failures.append(backend + ' unchanged units lowered')
            if edit['units'] != 1 or edit['products'] != fresh['products']:
                opts.failures.append(backend + ' dirty unit set')
    finally:
        touched.write_bytes(original)
        manifest.write_bytes(baseline)
    compare(opts, backend + ' restored', cold, build(opts, backend + '-restore', backend, jobs, cache))
    return cold, fresh['checksum']


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--luna', type=Path, required=True)
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--sysroot', type=Path, default=Path('library'))
    parser.add_argument('--functions', type=int, default=128)
    parser.add_argument('--jobs', type=int, nargs='+', default=[4, 1, 16])
    parser.add_argument('--rounds', type=int, default=2)
    parser.add_argument('--timeout', type=int, default=180)
    parser.add_argument('--opt-level', type=int, choices=range(4), default=0)
    opts = parser.parse_args()
    if opts.functions < 2:
        parser.error('need an edited leaf and at least one unchanged leaf')
    if min(opts.jobs) < 1 or max(opts.jobs) > 128 or opts.rounds < 1 or len(set(opts.jobs)) != len(opts.jobs):
        parser.error('jobs must be distinct in 1..128 and rounds must be positive')
    opts.out.mkdir(parents=True)
    opts.failures = []
    opts.report = dict(compiler=digest(opts.luna), failures=opts.failures, complete=False)
    generate_project(opts.out / 'project', functions=opts.functions, multi_file=True, ops_per_fn=4)
    native = 'tpde' if opts.opt_level == 0 else 'max-opt'
    try:
        first, native_edit = exercise(opts, native)
        second, llvm_edit = exercise(opts, 'llvm')
        if native_edit != llvm_edit:
            opts.failures.append('edited cross-backend runtime')
        if first['checksum'] != second['checksum']:
            opts.failures.append('cold cross-backend runtime')
        mixed = build(opts, 'switched-llvm', 'llvm', opts.jobs[0], opts.out / native)
        compare(opts, 'native to LLVM switch', second, mixed)
        samples = {j: [] for j in opts.jobs}
        reference = None
        for rep in range(opts.rounds):
            for jobs in (opts.jobs if rep % 2 == 0 else reversed(opts.jobs)):
                label = f'r{rep}-j{jobs}'
                cache = opts.out / ('cache-' + label)
                row = build(opts, label, 'llvm', jobs, cache)
                samples[jobs].append(row)
                compare(opts, label + ' output', second, row)
                table = manifest(cache, opts.out / (label + '.sha256'))
                if reference is None:
                    reference = table
                if table != reference:
                    diff = [name for name in sorted(reference.keys() | table.keys())
                            if reference.get(name) != table.get(name)]
                    opts.report[label] = diff
                    opts.failures.append(label + ' artifact mismatch')
        opts.report['scaling'] = {
            jobs: dict(wall_median_s=median(r['wall_s'] for r in rows),
                       cpu_with_wrapper_median_s=median(r['cpu_with_wrapper_s'] for r in rows),
                       peak_mib=max(r['peak_mib'] for r in rows))
            for jobs, rows in samples.items()
        }
        opts.report['complete'] = True
    finally:
        (opts.out / 'report.json').write_text(json.dumps(opts.report, indent=2) + '\n')
    print(json.dumps(opts.report, indent=2))
    return int(bool(opts.failures))


if __name__ == '__main__':
    raise SystemExit(main())
