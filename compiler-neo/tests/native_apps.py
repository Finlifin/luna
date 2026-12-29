"""Build public package clients and compare their outputs across the native backends."""

import argparse
import filecmp
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "demos"))
import corpus

CLIENTS = {name: ROOT / "demos" / name for name in corpus.CHECKS}
CLIENTS["json_roundtrip"] = Path(__file__).resolve().parent / "json_roundtrip"


def build(compiler, backend, app, work, jobs):
    exe = work / backend / app
    exe.parent.mkdir(exist_ok=True)
    if backend == "llvm":
        flags = ["--opt-level", "3", "--target-cpu", "native"]
    else:
        opt = "0" if backend == "tpde" else "3"
        flags = ["-Z", f"backend={backend}", f"-O{opt}", "--cpu", "native"]
    subprocess.run(
        [sys.executable, "-B", ROOT / "development/luna_safe.py",
         "--max-jobs", jobs, "--max-rss-mib", "12900", "--timeout", "600",
         "--luna-bin", compiler, "--", "build", CLIENTS[app], "--sysroot", "library",
         "-j", jobs, "--cache-dir", exe.parent / "cache", *flags, "-o", exe],
        cwd=ROOT, check=True, env={**os.environ, "LUNA_SKIP_AUTO_FMT": "1"},
    )
    return exe


def exercise(exe, data, config):
    out = exe.with_suffix(".out")
    out.mkdir()
    args = corpus.commands(config, out).get(exe.name, [])
    result = subprocess.run(
        [exe, *args], cwd=data, stdout=subprocess.PIPE, check=True, timeout=120,
    )
    if exe.name in corpus.CHECKS:
        corpus.CHECKS[exe.name](data, out, config)
    else:
        # The fixture checks typed decoding, both DOMs and allocator ownership.
        if json.loads(result.stdout) != {
            "id": 7, "label": 'a"b', "text": "a long field that needs storage\nnext",
        }:
            raise ValueError("incorrect JSON record")
        (out / "record.json").write_bytes(result.stdout)
    return out


def compare(ref, out):
    def files(root):
        return {p.relative_to(root) for p in root.rglob("*") if p.is_file()}

    expected = files(ref)
    if not expected or files(out) != expected:
        raise ValueError(f"output file set differs for {out.name}")
    for name in sorted(expected):
        if not filecmp.cmp(ref / name, out / name, shallow=False):
            raise ValueError(f"contents differ for {name}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage0", type=Path, required=True)
    parser.add_argument("--stage1", type=Path, required=True)
    parser.add_argument("--jobs", type=int, default=32)
    parser.add_argument("--size", choices=corpus.SIZES, default="small")
    parser.add_argument("--only", action="append", choices=CLIENTS)
    args = parser.parse_args()
    if args.jobs < 1:
        parser.error("jobs must be positive")
    failures = []
    with TemporaryDirectory(prefix="luna-native-apps-") as folder:
        work = Path(folder)
        data = work / "input"
        corpus.prepare(data, args.size, 42)
        config = json.loads((data / "config.json").read_text())
        for app in dict.fromkeys(args.only or CLIENTS):
            reference = None
            for backend in ("llvm", "tpde", "max-opt"):
                compiler = args.stage0 if backend == "llvm" else args.stage1
                try:
                    exe = build(compiler.resolve(), backend, app, work, str(args.jobs))
                    output = exercise(exe, data, config)
                    if backend == "llvm":
                        reference = output
                    elif reference is not None:
                        compare(reference, output)
                except (subprocess.SubprocessError, OSError, ValueError, AssertionError) as error:
                    failures.append(f"{app} ({backend}) {error}")
    if failures:
        raise SystemExit("\n".join(failures))


if __name__ == "__main__":
    main()
