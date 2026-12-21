"""Run each headless Studio stress case in its own process on Linux."""
import os
from pathlib import Path
import sys
import time

studio = Path(__file__).resolve().parent / "target/luna/linux/studio"
failed = False
for name in sys.argv[1:] or ("lines", "ascii", "unicode", "vterm"):
    print(name, flush=True)
    start = time.monotonic()
    pid = os.posix_spawn(studio, [str(studio), "--stress-" + name], os.environ)
    _, status, usage = os.wait4(pid, 0)
    elapsed = time.monotonic() - start
    rc = os.waitstatus_to_exitcode(status)
    print(f"{elapsed:.3f}s  peak RSS {usage.ru_maxrss / 1024:.2f} MiB  exit {rc}", flush=True)
    failed |= rc != 0
sys.exit(int(failed))
