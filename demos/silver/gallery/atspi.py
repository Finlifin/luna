"""Exercise the release build on Wayland in an isolated AT-SPI session."""

import os
from pathlib import Path
import shutil
import subprocess
import sys
import time

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib


def scan(node):
    for i in range(node.get_child_count()):
        child = node.get_child_at_index(i)
        if child:
            yield child
            yield from scan(child)


def wait_for(process, predicate):
    deadline = time.monotonic() + 7
    context = GLib.MainContext.default()
    while time.monotonic() < deadline:
        assert process.poll() is None, process.returncode
        while context.pending():
            context.iteration(False)
        for node in scan(Atspi.get_desktop(0)):
            if predicate(node):
                return node
        time.sleep(0.05)
    raise AssertionError("Gallery did not publish the expected accessible control")


def run():
    registry = shutil.which("at-spi2-registryd") or "/usr/lib/at-spi2-registryd"
    binary = Path(__file__).resolve().parent / "target/luna/gallery"
    os.environ["AT_SPI_BUS_ADDRESS"] = os.environ["DBUS_SESSION_BUS_ADDRESS"]
    os.environ["GIO_USE_VFS"] = "local"
    os.environ.pop("NO_AT_BRIDGE", None)
    with subprocess.Popen([registry]) as server:
        try:
            time.sleep(0.25)
            assert server.poll() is None
            Atspi.init()
            env = {**os.environ, "SILVER_ACCESSIBILITY": "1"}
            with subprocess.Popen([binary, "--cpu"], env=env) as app:
                try:
                    button = wait_for(app, lambda n: n.get_name() == "Buttons" and n.get_action_iface() and n.get_n_actions())
                    assert button.do_action(0)
                    wait_for(app, lambda n: n.get_name() == "Duplicate")
                    print("AT-SPI activated Buttons and found Duplicate")
                finally:
                    app.terminate()
        finally:
            server.terminate()
            Atspi.exit()


if __name__ == "__main__":
    if sys.argv[1:] != ["--isolated"]:
        sys.exit(subprocess.call(["dbus-run-session", "--", sys.executable, __file__, "--isolated"], timeout=20))
    run()
