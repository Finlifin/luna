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


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--out', type=Path, required=True)
    for name in ['stage2', 'stage3', 'c1', 'c2']:
        p.add_argument(name, type=Path)
    args = p.parse_args()
    if args.stage2.samefile(args.stage3) or args.c1.samefile(args.c2):
        p.error('pass distinct executable files and distinct cache directories')
    if not args.stage2.stat().st_size or not args.stage3.stat().st_size:
        p.error('both executables must be nonempty')
    args.out.mkdir(parents=True)
    binary = subprocess.run(['cmp', '--', args.stage2, args.stage3])
    files = []
    for name, cache in [('c1', args.c1), ('c2', args.c2)]:
        path = args.out / (name + '.sha256')
        rows = manifest(cache, path)
        counts = Counter(Path(n).suffix for n in rows)
        print(name, {key: counts[key] for key in sorted(SUFFIXES)})
        files.append(path)
    diff = subprocess.run(['diff', '-u', '--', *files])
    return max(binary.returncode, diff.returncode)


if __name__ == '__main__':
    raise SystemExit(main())
