"""Interrupt an active Neo LSP operation after a compiler phase marker.

Run python3 -B issues/kit-neo-lsp/active_cancel.py target/luna-kit-p5.
Requires a server with LUNA_TIMINGS and per-phase markers. Every case uses
a new server, a cold standalone document and a 30-second deadline.
"""
import argparse
from collections import deque
from contextlib import contextmanager
import json
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import threading
import time

from burst import changed, document, frame, opened, read_packet


def timeout(_sig, _frame):
    raise TimeoutError("active cancellation probe exceeded 30 seconds")


def elapsed(start):
    return round(1000 * (time.monotonic() - start), 2)


@contextmanager
def server(binary, root, phase):
    proc = subprocess.Popen([binary, "lsp", "--stdio"], cwd=root,
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            env={**os.environ, "LUNA_TIMINGS": "1"}, start_new_session=True)
    reached = threading.Event()
    tail = deque(maxlen=12)
    marker = f"[analysis] stage={phase} ".encode()

    def drain():
        for line in proc.stderr:
            tail.append(line[:256])
            if line.startswith(marker):
                reached.set()

    def send(data):
        proc.stdin.write(data)
        proc.stdin.flush()

    def receive():
        return read_packet(proc.stdout)

    reader = threading.Thread(target=drain, daemon=True)
    reader.start()
    try:
        signal.alarm(30)
        send(frame("initialize", dict(rootUri=root.as_uri(), capabilities={}), id=0))
        initial = receive()
        assert initial.get("id") == 0 and "result" in initial, initial
        send(frame("initialized", {}))
        yield send, receive, reached
        send(frame("shutdown", id="shutdown"))
        last = receive()
        assert last.get("id") == "shutdown" and "result" in last, last
        send(frame("exit"))
        proc.stdin.close()
        assert proc.wait(timeout=5) == 0
    except BaseException:
        print("last server events", list(tail), flush=True)
        raise
    finally:
        signal.alarm(0)
        if proc.poll() is None:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        proc.wait(timeout=5)
        reader.join(timeout=5)
        assert not reader.is_alive(), "server log reader did not exit"
        for stream in (proc.stdin, proc.stdout, proc.stderr):
            stream.close()


def probe(binary, root, case):
    source = root / "large.fl"
    source.write_text("".join(f"pub fn f{i}(x: u32) -> u32 {{ x + {i}u32 }}\n" for i in range(12000)))
    at = dict(textDocument=document(source))
    hover = dict(at, position=dict(line=0, character=8))
    phase = "impls" if case == "hover" else "prepare"
    stats = dict(case=case, phase=phase)
    with server(binary, root, phase) as (send, receive, reached):
        batch = b"" if case == "hover" else opened(source)
        if case != "supersede":
            batch += frame("textDocument/hover", hover, id="active")
        started = time.monotonic()
        send(batch)
        if not reached.wait(timeout=15):
            raise TimeoutError(f"no {phase} marker")
        stats["to_phase_ms"] = elapsed(started)
        interrupted = time.monotonic()
        if case != "supersede":
            send(frame("$/cancelRequest", dict(id="active")))
            reply = receive()
            stats["cancel_wait_ms"] = elapsed(interrupted)
            assert reply.get("id") == "active" and reply.get("error", {}).get("code") == -32800, reply

        # A new request with the same ID must not inherit cancellation.
        resumed = time.monotonic()
        if case == "hover":
            send(frame("textDocument/hover", hover, id="active"))
            reply = receive()
            assert reply.get("id") == "active" and "pub fn f0" in str(reply.get("result")), reply
        else:
            # v1 must never reach the client. Formatting sees v2 before
            # the next semantic observer drains its pending diagnostics.
            formatting = dict(at, options=dict(tabSize=4, insertSpaces=True))
            send(changed(source, 2, "pub fn   ready() -> bool { 3u32 }") +
                 frame("textDocument/formatting", formatting, id="active") +
                 frame("textDocument/diagnostic", at, id="verify"))
            formatted = receive()
            stats["format_ms"] = elapsed(resumed)
            assert formatted.get("id") == "active", formatted
            assert "pub fn ready()" in formatted["result"][0]["newText"], formatted
            pushed = receive()
            assert pushed.get("method") == "textDocument/publishDiagnostics", pushed
            assert pushed["params"]["uri"] == source.as_uri() and pushed["params"]["version"] == 2, pushed
            assert [d["code"] for d in pushed["params"]["diagnostics"]] == ["E2202"], pushed
            pulled = receive()
            assert pulled.get("id") == "verify", pulled
            assert [d["code"] for d in pulled["result"]["items"]] == ["E2202"], pulled
        stats["recovery_ms"] = elapsed(resumed)
    print(json.dumps(stats), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    signal.signal(signal.SIGALRM, timeout)
    for name in ("hover", "barrier", "supersede"):
        with tempfile.TemporaryDirectory() as tmp:
            probe(args.binary.resolve(), Path(tmp), name)
