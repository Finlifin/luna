"""Recompile each recorded leaf and compare the entire generated Lean module."""
import argparse
import difflib
from pathlib import Path
import sys

from record import ROOT, record

HERE = Path(__file__).resolve().parent
ARTIFACTS = ROOT / 'formal' / 'Flurry' / 'Neo' / 'Recorded'


def cases():
    for arch in ('x86_64', 'aarch64'):
        for system in (('linux', 'macos') if arch == 'aarch64' else ('linux',)):
            darwin = system == 'macos'
            yield arch, system, 'Darwin' if darwin else None, 'identity', 'max-opt', 1
            yield arch, system, 'DarwinO0' if darwin else 'Unoptimized', 'identity', 'max-opt', 0
            yield arch, system, 'DarwinDirect' if darwin else 'Direct', 'identity', 'tpde', 0
            yield arch, system, 'SumDarwin' if darwin else 'Sum', 'add_words', 'max-opt', 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('compiler', type=Path)
    parser.add_argument('--sysroot-cache', type=Path,
                        help='read-only directory containing Neo sysroot images')
    args = parser.parse_args()
    failed = []
    for arch, system, group, symbol, backend, level in cases():
        name = 'AMD64' if arch == 'x86_64' else 'ARM64'
        dest = ARTIFACTS / (group or '') / (name + '.lean')
        source = HERE / ('leaf.fl' if symbol == 'identity' else 'sum.fl')
        print('Checking', dest.relative_to(ROOT), flush=True)
        fresh = record(args.compiler.resolve(), source, symbol, arch, backend, level,
                       group, args.sysroot_cache, system)
        original = dest.read_text()
        if fresh != original:
            failed.append(dest.relative_to(ROOT))
            for line in difflib.unified_diff(original.splitlines(), fresh.splitlines(), n=0):
                print(line[:180], file=sys.stderr)
    if failed:
        raise SystemExit('Capture changed in ' + ', '.join(map(str, failed)))


if __name__ == '__main__':
    main()
