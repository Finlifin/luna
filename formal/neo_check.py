"""Serial, clean-room Lean check of Flurry.Neo on Linux, including NeoAudit."""
import fcntl
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import time

from neo_sources import FORMAL, audit, generated

MIB = 1 << 20
LEAN_LIMIT = 3072
TIMEOUT = 180


def available():
    fields = {}
    for line in Path("/proc/meminfo").read_text().splitlines():
        name, value = line.split(":", 1)
        if name in ("MemTotal", "MemAvailable"):
            fields[name] = int(value.split()[0]) // 1024
    reserve = max(5120, (fields["MemTotal"] + 9) // 10)
    return fields["MemAvailable"], reserve


def check(src, out):
    # Lean's allocator limit and RSS measure different things. Watch both
    # process residency and system headroom, including unrelated workloads.
    free, reserve = available()
    if free < reserve + LEAN_LIMIT:
        raise SystemExit(f"Insufficient memory to start {src} ({free} MiB available)")
    obj = out / src.with_suffix(".olean")
    obj.parent.mkdir(parents=True, exist_ok=True)
    cmd = ["lean", "-j1", f"-M{LEAN_LIMIT}", "-DwarningAsError=true", "-o", obj, src]
    env = dict(os.environ, LEAN_PATH=str(out), LEAN_NUM_THREADS="1")
    peak = 0
    started = time.monotonic()
    with subprocess.Popen(cmd, cwd=FORMAL, env=env, start_new_session=True,
                          stdin=subprocess.DEVNULL) as proc:
        try:
            stat = Path(f"/proc/{proc.pid}/statm")
            while proc.poll() is None:
                free, reserve = available()
                try:
                    pages = int(stat.read_text().split()[1])
                except (FileNotFoundError, ProcessLookupError):
                    # The child exited between poll and the read.
                    break
                peak = max(peak, pages * os.sysconf("SC_PAGE_SIZE") // MIB)
                if free < reserve or peak > LEAN_LIMIT:
                    raise SystemExit(f"Stopped {src} at {peak} MiB RSS, {free} MiB available")
                if time.monotonic() - started > TIMEOUT:
                    raise SystemExit(f"Timeout checking {src}")
                time.sleep(0.1)
            if proc.wait():
                raise SystemExit(f"Lean failed on {src}")
        finally:
            if proc.poll() is None:
                os.killpg(proc.pid, signal.SIGKILL)
                proc.wait()
    return peak


def main():
    cache = FORMAL / ".lake"
    cache.mkdir(exist_ok=True)
    with (cache / "neo-check.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        modules = audit()
        generated()
        with tempfile.TemporaryDirectory(dir=cache, prefix="neo-check-") as tmp:
            peak = 0
            for src in [*modules, FORMAL / "NeoAudit.lean"]:
                rel = src.relative_to(FORMAL)
                print(f"Checking {rel}", flush=True)
                peak = max(peak, check(rel, Path(tmp)))
            print(f"Passed {len(modules)} modules and axiom audit, peak RSS {peak} MiB")


if __name__ == "__main__":
    main()
