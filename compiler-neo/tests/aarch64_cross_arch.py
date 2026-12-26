#!/usr/bin/env python3
"""Cross-arch AArch64 backend, AAPCS64/Darwin ABI, and object_kit verification runner."""

import argparse
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_LUNA = ROOT / "tmp" / "luna-arm64-s0"
if not DEFAULT_LUNA.exists() and ROOT.parent.name == "tmp":
    DEFAULT_LUNA = ROOT.parents[1] / "tmp" / "luna-arm64-s0"


def run_package_tests(luna_bin: Path, pkg: Path, cache_dir: Path, jobs: int, filter_pat: str | None = None) -> None:
    cmd = [
        sys.executable,
        "-B",
        str(ROOT / "development" / "luna_safe.py"),
        "--max-jobs",
        str(jobs),
        "--max-rss-mib",
        "16384",
        "--min-avail-mib",
        "5120",
        "--kill-avail-mib",
        "3584",
        "--luna-bin",
        str(luna_bin),
        "--",
        "test",
        str(pkg),
        "--cache-dir",
        str(cache_dir),
        "-j",
        str(jobs),
    ]
    if filter_pat:
        cmd.extend(["--filter", filter_pat])
    subprocess.run(cmd, cwd=ROOT, check=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--luna-bin", type=Path, default=DEFAULT_LUNA)
    parser.add_argument("--worktree", type=Path, default=ROOT)
    parser.add_argument("--cache-root", type=Path, default=ROOT / "tmp" / "aarch64-cross-arch-cache")
    parser.add_argument("--jobs", type=int, default=32)
    parser.add_argument("--with-driver-qemu", action="store_true",
                        help="Also run compiler-neo/driver 3-way QEMU AArch64 differential e2e tests.")
    args = parser.parse_args()

    wt = args.worktree.resolve()
    luna_bin = args.luna_bin.resolve()
    cache = args.cache_root.resolve()

    run_package_tests(luna_bin, wt / "compiler-neo" / "target_aarch64" / "package.fl", cache / "target_aarch64", args.jobs)
    run_package_tests(luna_bin, wt / "packages" / "object_kit" / "package.fl", cache / "object_kit", args.jobs)
    if args.with_driver_qemu:
        run_package_tests(
            luna_bin,
            wt / "compiler-neo" / "driver" / "package.fl",
            cache / "driver",
            args.jobs,
            filter_pat="aarch64_e2e",
        )


if __name__ == "__main__":
    main()
