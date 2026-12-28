#!/usr/bin/env python3
"""Compare separate compiler builds and their complete M4 cache manifests."""
import argparse
from collections import Counter
from hashlib import sha256
from pathlib import Path
import subprocess


SUFFIXES = {'.flimg', '.flobj', '.flbc', '.o'}


def digest(path):
    with path.open('rb') as f:
        h = sha256()
        for chunk in iter(lambda: f.read(1024 * 1024), b''):
            h.update(chunk)
        return h.hexdigest()


def snapshot(cache):
    if not cache.is_dir():
        raise ValueError(f'missing cache {cache}')
    rows = {}
    for path in sorted(cache.rglob('*')):
        if path.suffix in SUFFIXES and path.is_file():
            rows[path.relative_to(cache).as_posix()] = digest(path)
    if not rows:
        raise ValueError(f'no M4 artifacts under {cache}')
    return rows


def manifest(cache, dest):
    table = snapshot(cache)
    dest.write_text(''.join(f'{value}  {name}\n' for name, value in table.items()))
    return table


def compare(stage2, stage3, c1, c2, out):
    if stage2.samefile(stage3) or c1.samefile(c2):
        raise ValueError('pass distinct executable files and distinct cache directories')
    if not stage2.stat().st_size or not stage3.stat().st_size:
        raise ValueError('both executables must be nonempty')
    out.mkdir(parents=True)
    binary = subprocess.run(['cmp', '-s', '--', stage2, stage3])
    counts = {}
    files = []
    for name, cache in [('c1', c1), ('c2', c2)]:
        path = out / (name + '.sha256')
        rows = manifest(cache, path)
        totals = Counter(Path(n).suffix for n in rows)
        counts[name] = {key: totals[key] for key in sorted(SUFFIXES)}
        files.append(path)
    with (out / 'manifests.diff').open('wb') as stream:
        diff = subprocess.run(['diff', '-u', '--', *files], stdout=stream)
    for check in (binary, diff):
        if check.returncode not in (0, 1):
            check.check_returncode()
    return binary.returncode == 0, diff.returncode == 0, counts


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--out', type=Path, required=True)
    for name in ['stage2', 'stage3', 'c1', 'c2']:
        p.add_argument(name, type=Path)
    args = p.parse_args()
    try:
        binary, caches, counts = compare(args.stage2, args.stage3, args.c1, args.c2, args.out)
    except ValueError as exc:
        p.error(str(exc))
    for name, totals in counts.items():
        print(name, totals)
    if not binary:
        print('Stage-2 and Stage-3 executables differ')
    if not caches:
        print((args.out / 'manifests.diff').read_text(), end='')
    return 0 if binary and caches else 1


if __name__ == '__main__':
    raise SystemExit(main())
