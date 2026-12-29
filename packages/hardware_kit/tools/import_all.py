"""Create immutable per-target catalogs from pinned, local upstream checkouts."""

import argparse
from pathlib import Path
import subprocess
import tempfile

from snapshot import write_shard
from upstream import gcc_import, llvm_import, llvm_sched, llvm_sources

PACKAGE = Path(__file__).resolve().parents[1]
LLVM = "2078da43e25a4623cab2d0d60decddf709aaea28"
GCC = "5b20e84da8481892231706e9a002f3a1fd06e9d4"
SOURCES = {"llvm": ("llvm-project", LLVM, llvm_import),
           "schedule": ("llvm-project", LLVM, llvm_sched),
           "descriptions": ("llvm-project", LLVM, llvm_sources),
           "gcc": ("gcc", GCC, gcc_import)}


def check_source(root, revision):
    def git(*args):
        return subprocess.check_output(["git", "-C", root, *args], text=True).strip()

    if git("rev-parse", "HEAD") != revision or git("status", "--porcelain"):
        raise ValueError(f"expected clean {root} checkout at {revision}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sources", type=Path, default=Path.home() / "gitsrc")
    parser.add_argument("--out", type=Path, default=PACKAGE / "snapshots")
    parser.add_argument("--family", choices=SOURCES, action="append")
    parser.add_argument("--target", action="append", help="select within a single family")
    args = parser.parse_args()
    families = args.family or list(SOURCES)
    if args.target and len(families) != 1:
        parser.error("--target requires one --family")
    args.out = args.out.resolve()
    args.out.mkdir(parents=True, exist_ok=True)
    tempfile.tempdir = str(args.out)
    if any(f != "gcc" for f in families):
        version = subprocess.check_output(["llvm-tblgen-21", "--version"], text=True)
        if "LLVM version 21.1.8" not in version:
            parser.error("expected llvm-tblgen-21 version 21.1.8")

    for family in families:
        checkout, revision, adapter = SOURCES[family]
        root = (args.sources / checkout).resolve()
        check_source(root, revision)
        targets = adapter.targets(root)
        if args.target:
            unknown = set(args.target) - set(targets)
            if unknown:
                parser.error(f"unknown targets: {sorted(unknown)}")
            targets = args.target
        for target in targets:
            path = args.out / family / (target + ".fhdb")
            result = write_shard(path, family, target, revision, adapter.records(root, target))
            print(family, target, *result, flush=True)


if __name__ == "__main__":
    main()
