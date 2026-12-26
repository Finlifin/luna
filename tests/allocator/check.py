"""Run the allocator integration cases with stage 0 and the checkout sysroot."""
import argparse
import os
from pathlib import Path
import select
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]


def check_residency(binary):
    child = subprocess.Popen([binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    try:
        snapshots = {}
        for phase in ("peak", "sparse", "reused"):
            if not select.select([child.stdout], [], [], 15)[0]:
                raise TimeoutError(phase)
            if child.stdout.readline() != (phase + "\n").encode():
                raise RuntimeError(f"missing allocator checkpoint {phase}")
            proc = Path("/proc") / str(child.pid)
            rss = next(int(line.split()[1]) for line in (proc / "smaps_rollup").read_text().splitlines()
                       if line.startswith("Rss:"))
            faults = int((proc / "stat").read_text().rsplit(")", 1)[1].split()[7])
            snapshots[phase] = (rss, faults)
            child.stdin.write(b"x")
            child.stdin.flush()
        if child.wait(timeout=15):
            raise RuntimeError("live buffer contents changed")
    finally:
        if child.poll() is None:
            child.kill()
            child.wait()
    released = snapshots["peak"][0] - snapshots["sparse"][0]
    faults = snapshots["reused"][1] - snapshots["sparse"][1]
    print(f"RSS reduction {released} KiB, minor faults over 256 reuse cycles {faults}")
    # Of 60 MiB freed, most must stop contributing to RSS even with THP.
    # Allow startup noise and occasional re-faults, not a full discard per lap.
    if released < 40 * 1024 or faults >= 256:
        raise RuntimeError("unbounded retention or systematic page discard")


def check_pressure(binary):
    import resource

    child = subprocess.Popen([binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    try:
        if not select.select([child.stdout], [], [], 15)[0] or child.stdout.readline() != b"ready\n":
            raise RuntimeError("failed growth, idle sweep or explicit trim")
        status = Path(f"/proc/{child.pid}/status").read_text().splitlines()
        kib = int(next(line for line in status if line.startswith("VmSize:")).split()[1])
        # Limit this disposable child only. No host memory exhaustion needed.
        cap = (kib + 1024) * 1024
        resource.prlimit(child.pid, resource.RLIMIT_AS, (cap, cap))
        child.stdin.write(b"x")
        child.stdin.flush()
        if child.wait(timeout=15):
            raise RuntimeError("failed pressure recovery or reallocation rollback")
        print(f"Growth, expiry, trim and retry passed at {kib + 1024} KiB address limit")
    finally:
        if child.poll() is None:
            child.kill()
            child.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--luna-bin", "--binary", dest="luna_bin", type=Path,
        default=ROOT / "target/release/luna",
        help="Path to the Stage-0 luna binary (default: target/release/luna)",
    )
    parser.add_argument(
        "--max-jobs", type=int, default=2,
        help="Maximum parallel jobs passed to luna_safe.py and luna build (default: 2)",
    )
    args = parser.parse_args()
    luna_bin = args.luna_bin.resolve()
    jobs = str(max(1, args.max_jobs))
    os.chdir(ROOT)
    with tempfile.TemporaryDirectory(prefix="luna-slab-") as work:
        cases = ["medium"]
        if sys.platform == "linux" and os.uname().machine == "x86_64":
            cases.extend(["reuse", "pressure", "concurrent"])
        for case in cases:
            binary = Path(work) / case
            subprocess.run([
                sys.executable, "-B", "development/luna_safe.py",
                "--max-jobs", jobs, "--timeout", "150",
                "--luna-bin", str(luna_bin), "--",
                "build", f"tests/allocator/{case}.fl",
                "--sysroot", "library", "--opt-level", "3", "--target-cpu", "native",
                "--cache-dir", str(Path(work) / "cache"), "-j", jobs, "-o", str(binary),
            ], check=True)
            if case == "reuse":
                check_residency(binary)
            elif case == "pressure":
                check_pressure(binary)
            else:
                subprocess.run([binary], check=True, timeout=30)


if __name__ == "__main__":
    main()
