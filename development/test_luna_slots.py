from contextlib import ExitStack
import fcntl
from pathlib import Path
import select
import subprocess
import sys
import tempfile
import unittest


class LunaSlotsTests(unittest.TestCase):
    def setUp(self):
        self.stack = ExitStack()
        self.addCleanup(self.stack.close)
        self.directory = Path(self.stack.enter_context(tempfile.TemporaryDirectory()))

    def start(self):
        code = """from luna_slots import luna_slot
from pathlib import Path
import sys
print('ready', flush=True)
with luna_slot(Path(sys.argv[1])):
    print('entered', flush=True)
    sys.stdin.readline()
"""
        worker = self.stack.enter_context(subprocess.Popen(
            [sys.executable, "-B", "-c", code, str(self.directory)],
            cwd=Path(__file__).parent, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            # select() observes the pipe, not TextIOWrapper's read-ahead.
            # A fast worker can publish both notifications before the
            # first readline(). Leave the second one in the kernel.
            bufsize=0,
        ))
        self.stack.callback(worker.kill)
        self.expect(worker, "ready")
        return worker

    def expect(self, worker, line):
        self.assertTrue(select.select([worker.stdout], [], [], 5)[0])
        self.assertEqual(worker.stdout.readline().strip(), line.encode())

    def test_four_slots_and_recovery_after_process_death(self):
        workers = []
        for _ in range(4):
            worker = self.start()
            self.expect(worker, "entered")
            workers.append(worker)
        fifth = self.start()
        self.assertFalse(select.select([fifth.stdout], [], [], 0.3)[0])
        workers[1].kill()
        workers[1].wait(timeout=5)
        self.expect(fifth, "entered")

    def test_legacy_worktree_occupies_exactly_one_slot(self):
        with (self.directory / "luna-safe.lock").open("a") as legacy:
            fcntl.flock(legacy, fcntl.LOCK_EX)
            for _ in range(3):
                self.expect(self.start(), "entered")
            worker = self.start()
            self.assertFalse(select.select([worker.stdout], [], [], 0.3)[0])
            fcntl.flock(legacy, fcntl.LOCK_UN)
            self.expect(worker, "entered")
            with self.assertRaises(BlockingIOError):
                fcntl.flock(legacy, fcntl.LOCK_EX | fcntl.LOCK_NB)
            worker.communicate(b"\n", timeout=5)
            self.assertEqual(worker.returncode, 0)
            fcntl.flock(legacy, fcntl.LOCK_EX | fcntl.LOCK_NB)


if __name__ == "__main__":
    unittest.main()
