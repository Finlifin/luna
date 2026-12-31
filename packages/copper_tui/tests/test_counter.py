"""Exercise the public example's replay, ANSI diffs, timers and raw terminal loop."""

import os
import pty
import select
import signal
import subprocess
import sys
import termios
import time


class Output:
    def __init__(self, fd):
        self.fd = fd
        self.buffer = bytearray()

    def through(self, marker):
        deadline = time.monotonic() + 4
        while marker not in self.buffer:
            timeout = max(0, deadline - time.monotonic())
            if not select.select([self.fd], [], [], timeout)[0]:
                raise AssertionError((marker, self.buffer))
            chunk = os.read(self.fd, 8192)
            if not chunk:
                raise EOFError(self.buffer)
            self.buffer.extend(chunk)
        end = self.buffer.index(marker) + len(marker)
        received = self.buffer[:end]
        del self.buffer[:end]
        return received


def exercise(binary, oversized):
    master, slave = pty.openpty()
    try:
        out = Output(master)
        saved = termios.tcgetattr(slave)
        termios.tcsetwinsize(slave, (8, 50))
        with subprocess.Popen([binary], stdin=slave, stdout=slave) as child:
            try:
                opening = out.through("Copper  ·  0".encode())
                assert b"\033[?1049h" in opening
                assert not termios.tcgetattr(slave)[3] & termios.ICANON
                out.through(b"q Quit")
                out.through(b"\033[0m")
                if oversized:
                    termios.tcsetwinsize(slave, (65535, 65535))
                    child.send_signal(signal.SIGWINCH)
                    assert child.wait(timeout=4) == 1
                else:
                    os.write(master, b"++++-")
                    highlight = out.through("Copper  ·  3".encode())
                    assert b"q Quit" not in highlight
                    assert "Copper  ·  1".encode() not in highlight
                    normal = out.through("Copper  ·  3".encode())
                    assert b"q Quit" not in normal
                    out.through(b"\033[0m")
                    assert not out.buffer and not select.select([master], [], [], 0.05)[0]
                    os.write(master, b"\033[<0;4;3M\033[<0;4;3m")
                    out.through("Copper  ·  4".encode())
                    termios.tcsetwinsize(slave, (10, 44))
                    child.send_signal(signal.SIGWINCH)
                    out.through(b"\033[2J")
                    out.through("Copper  ·  4".encode())
                    # Cross multiple reads, including a navigation key amid text.
                    burst = memoryview(b"+" * 8191 + b"\033[A" + b"+" * 4096)
                    while burst:
                        burst = burst[os.write(master, burst):]
                    out.through(b"12292")
                    os.write(master, b"\033")
                    assert child.wait(timeout=4) == 0
                out.through(b"\033[?1049l")
                assert termios.tcgetattr(slave) == saved
            finally:
                if child.poll() is None:
                    child.kill()
    finally:
        os.close(master)
        os.close(slave)


if __name__ == "__main__":
    counter = sys.argv[1]
    result = subprocess.run(
        [counter, "--keys", "++++-q++"], check=True, capture_output=True, timeout=4
    )
    assert "Copper  ·  3".encode() in result.stdout and b"\033" not in result.stdout
    exercise(counter, oversized=False)
    exercise(counter, oversized=True)
    print("Copper counter checks passed")
