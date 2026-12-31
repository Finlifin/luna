"""Integration test for the compiled copper_host probe on Linux x86-64."""

import os
import pty
import select
import signal
import subprocess
import sys
import termios
import time


def receive(fd, marker):
    data = bytearray()
    deadline = time.monotonic() + 4
    while marker not in data:
        if not select.select([fd], [], [], max(0, deadline - time.monotonic()))[0]:
            raise AssertionError((marker, data))
        part = os.read(fd, 4096)
        if not part:
            raise EOFError(data)
        data.extend(part)
    return data


def exercise(binary, event, expected):
    master, slave = pty.openpty()
    try:
        saved = termios.tcgetattr(slave)
        termios.tcsetwinsize(slave, (30, 100))
        with subprocess.Popen([binary], stdin=slave, stdout=slave) as child:
            try:
                enter = receive(master, b"ready")
                for mode in (1049, 1002, 1006, 1004, 2004):
                    assert f"\033[?{mode}h".encode() in enter, enter
                assert b"\033[?25l" in enter
                attrs = termios.tcgetattr(slave)
                assert not attrs[3] & (termios.ICANON | termios.ECHO | termios.ISIG)
                termios.tcsetwinsize(slave, (23, 81))
                child.send_signal(signal.SIGWINCH)
                receive(master, b"resize")
                if isinstance(event, bytes):
                    os.write(master, event)
                else:
                    child.send_signal(event)
                leave = receive(master, b"\033[?1049l")
                assert child.wait(timeout=4) == expected, child.returncode
                for mode in (1002, 1006, 1004, 2004):
                    assert f"\033[?{mode}l".encode() in leave, leave
                assert b"\033[?25h" in leave
                assert termios.tcgetattr(slave) == saved
            finally:
                if child.poll() is None:
                    child.kill()
    finally:
        os.close(master)
        os.close(slave)


if __name__ == "__main__":
    probe = sys.argv[1]
    headless = subprocess.run([probe], stdin=subprocess.DEVNULL, capture_output=True, timeout=4)
    assert headless.returncode == 7 and not headless.stdout, headless
    exercise(probe, b"\x03", 0)
    exercise(probe, b"!", 8)
    for terminate in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP, signal.SIGQUIT):
        exercise(probe, terminate, 6)
    print("copper_host PTY checks passed")
