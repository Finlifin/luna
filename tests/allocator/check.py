"""Run the allocator integration cases with stage 0 and the checkout sysroot."""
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


def main():
    os.chdir(ROOT)
    with tempfile.TemporaryDirectory(prefix="luna-slab-") as work:
        cases = ["medium"]
        if sys.platform == "linux" and os.uname().machine == "x86_64":
            cases.append("reuse")
        for case in cases:
            binary = Path(work) / case
            subprocess.run([
                sys.executable, "-B", "development/reproduce.py", "--timeout", "150",
                "--binary", "target/release/luna", "--", "build", f"tests/allocator/{case}.fl",
                "--sysroot", "library", "--opt-level", "3", "--target-cpu", "native",
                "--cache-dir", str(Path(work) / "cache"), "-o", binary,
            ], check=True)
            if case == "reuse":
                check_residency(binary)
            else:
                subprocess.run([binary], check=True, timeout=30)


if __name__ == "__main__":
    main()
