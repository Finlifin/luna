"""Host-wide admission for Luna processes across independent checkouts."""

from contextlib import contextmanager
import fcntl
from pathlib import Path
import sys
import time

LOCK_DIR = Path("/tmp/luna-dev-002")
# Existing wrappers hold luna-safe.lock exclusively. Count all of them
# together as one slot. Try the new slots first so old clients can progress.
SLOTS = ("luna-safe.1.lock", "luna-safe.2.lock", "luna-safe.3.lock", "luna-safe.lock")


@contextmanager
def luna_slot(directory: Path = LOCK_DIR):
    """Wait for one host-wide slot and release it even on exceptional exit."""
    directory.mkdir(parents=True, exist_ok=True)
    # Block all but one waiter in the kernel. Only the head polls for a slot.
    with (directory / "luna-safe.queue").open("a") as queue:
        fcntl.flock(queue, fcntl.LOCK_EX)
        announced = False
        while True:
            for name in SLOTS:
                slot = (directory / name).open("a")
                try:
                    fcntl.flock(slot, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    slot.close()
                    continue
                break
            else:
                if not announced:
                    print(f"[luna-safe] waiting for one of {len(SLOTS)} slots...", file=sys.stderr)
                    announced = True
                time.sleep(0.1)
                continue
            break
    with slot:
        yield
