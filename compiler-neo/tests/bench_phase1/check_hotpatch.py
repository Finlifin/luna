#!/usr/bin/env python3
"""Exercise hotpatch counters on the same executable across edits."""
import argparse
import json
from pathlib import Path
import re
import struct

from bench_incremental import generate_project, run, touch_single_function


def measure(opts, label, *, fresh=False):
    # The path is part of the receipt. Changing it tests ordinary incremental
    # relinking, which cannot exercise the verified patch fast path.
    exe = opts.out / ('oracle' if fresh else 'app')
    cache = opts.out / ('fresh-cache' if fresh else 'cache')
    library = ['--no-sysroot'] if opts.no_sysroot else ['--sysroot', str(opts.sysroot)]
    args = ['build', str(opts.out / 'project'), *library,
            '--cache-dir', str(cache), '-j', '2', '--backend=tpde',
            '--opt-level', '0', '--hydrate-mode=hotpatch', '-o', str(exe)]
    log, _ = run(opts, opts.luna, args, label, 2)
    counts = re.findall(r'total: [\d.]+ ms, units: (\d+), products: (\d+)', log)
    if len(counts) != 1:
        raise RuntimeError(f'{label}: missing or ambiguous phase counters')
    units, products = map(int, counts[0])
    if opts.no_sysroot:
        # The freestanding fixture returns its checksum modulo 100.
        runtime, _ = run(opts, exe, ['bench'], label + '-run', 1, valid_exits=range(100))
        match = re.findall(r'^\[luna-safe\] exit=(\d{1,2}) elapsed=', runtime, re.M)
    else:
        runtime, _ = run(opts, exe, ['bench'], label + '-run', 1)
        match = re.findall(r'^bench=compile_scale funcs=32 checksum=(\d+)$', runtime, re.M)
    with Path(f'{exe}.flpatch').open('rb') as index:
        magic, version, generation, entries = struct.unpack('<4sH58xII', index.read(72))
    if len(match) != 1 or magic != b'LFLP' or version != 1:
        raise RuntimeError(f'{label}: missing checksum or invalid hotpatch index')
    result = dict(units=units, products=products, checksum=match[0],
                  generation=generation, entries=entries)
    print(label, result, flush=True)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--luna', type=Path, required=True)
    parser.add_argument('--out', type=Path, required=True)
    library = parser.add_mutually_exclusive_group()
    library.add_argument('--sysroot', type=Path, default=Path('library'))
    library.add_argument('--no-sysroot', action='store_true')
    parser.add_argument('--timeout', type=int, default=180)
    opts = parser.parse_args()
    opts.out.mkdir(parents=True)
    project = opts.out / 'project'
    generate_project(project, functions=32, multi_file=True, ops_per_fn=4,
                     no_sysroot=opts.no_sysroot)
    cold = measure(opts, 'cold')
    warm = measure(opts, 'warm')
    original = (project / 'src/mod_0000.fl').read_bytes()
    manifest = project / '.scale_manifest.json'
    baseline = manifest.read_bytes()
    touched = touch_single_function(project, 0)
    try:
        edit = measure(opts, 'edit')
        oracle = measure(opts, 'fresh', fresh=True)
    finally:
        touched.write_bytes(original)
        manifest.write_bytes(baseline)
    restore = measure(opts, 'restore')
    results = dict(cold=cold, warm=warm, edit=edit, oracle=oracle, restore=restore)
    (opts.out / 'counts.json').write_text(json.dumps(results, indent=2) + '\n')
    if cold['units'] <= 1 or cold['products'] <= 1 or cold['checksum'] == edit['checksum']:
        raise RuntimeError('expected a multi-unit build and observable leaf edit')
    if [row['generation'] for row in (cold, warm, edit, oracle, restore)] != [0, 0, 1, 0, 2]:
        raise RuntimeError('expected two successive patches and a separate fresh image')
    for changed, rebuilt, units in ((warm, cold, 0), (edit, oracle, 1), (restore, cold, 1)):
        if changed['checksum'] != rebuilt['checksum']:
            raise RuntimeError('hotpatch output diverged from a fresh build')
        products = 0 if units == 0 else rebuilt['products']
        if changed['units'] != units or changed['products'] != products:
            raise RuntimeError(f'expected {units} units and {products} products, got {changed}')


if __name__ == '__main__':
    main()
