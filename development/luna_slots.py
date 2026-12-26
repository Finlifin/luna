"""Host-wide admission for Luna processes across independent checkouts."""

from contextlib import contextmanager
import fcntl
from pathlib import Path
import sys
import time

LOCK_DIR = Path("/tmp/luna-dev-002")
SLOTS = 3


@contextmanager
def luna_slot(directory: Path = LOCK_DIR):
    """Keep the legacy exclusive lock interoperable with the three slot pool."""
    directory.mkdir(parents=True, exist_ok=True)
    # Only the front waiter polls. Never wait for a slot while holding the
    # shared legacy lock, so an old checkout can still obtain exclusive access.
    with (directory / "luna-safe.queue").open("a") as queue:
        fcntl.flock(queue, fcntl.LOCK_EX)
        announced = False
        while True:
            for number in range(SLOTS):
                slot = (directory / f"luna-safe.{number}.lock").open("a")
                try:
                    fcntl.flock(slot, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    slot.close()
                    continue
                break
            else:
                if not announced:
                    print(f"[luna-safe] waiting for one of {SLOTS} slots...", file=sys.stderr)
                    announced = True
                time.sleep(0.1)
                continue
            break
    with slot, (directory / "luna-safe.lock").open("a") as legacy:
        try:
            fcntl.flock(legacy, fcntl.LOCK_SH | fcntl.LOCK_NB)
        except BlockingIOError:
            print("[luna-safe] waiting for exclusive luna-safe.lock holder...", file=sys.stderr)
            fcntl.flock(legacy, fcntl.LOCK_SH)
        yield
