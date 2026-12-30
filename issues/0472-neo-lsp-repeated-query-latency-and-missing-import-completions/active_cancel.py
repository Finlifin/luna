"""Exercise cancellation and text-only requests during a real Neo LSP check.

Run python3 -B issues/0472-neo-lsp-repeated-query-latency-and-missing-import-completions/active_cancel.py path/to/luna.
Requires a server with LUNA_TIMINGS and per-phase markers. Every case uses
a new server, a cold standalone document and a 30-second deadline.
"""
import argparse
from collections import deque
from contextlib import contextmanager
import io
import json
import os
from pathlib import Path
import re
import signal
from statistics import median
import subprocess
import tempfile
import threading
import time

from burst import barrier_params, changed, document, frame, opened, read_packet


def timeout(_sig, _frame):
    raise TimeoutError("active cancellation probe exceeded 30 seconds")


def elapsed(start):
    return round(1000 * (time.monotonic() - start), 2)


@contextmanager
def server(binary, root, phase, stamps=None):
    proc = subprocess.Popen([binary, "lsp", "--stdio"], cwd=root,
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            env={**os.environ, "LUNA_TIMINGS": "1"}, start_new_session=True)
    reached = threading.Event()
    tail = deque(maxlen=12)
    marker = f"[analysis] stage={phase} ".encode()

    def drain():
        for line in proc.stderr:
            tail.append(line[:256])
            if stamps is not None:
                mark = re.match(rb"\[analysis\] stage=(prepare|impls) .*?monotonic_us=(\d+)", line)
                if mark:
                    stamps.setdefault(mark[1], int(mark[2]))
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


def declarations(root, count):
    source = root / "large.fl"
    source.write_text("".join(f"pub fn f{i}(x: u32) -> u32 {{ x + {i}u32 }}\n" for i in range(count)))
    return source


def measure(binary, root, count):
    source = declarations(root, count)
    batch = opened(source) + frame("textDocument/inlayHint", barrier_params(source), id=1)
    stamps = {}
    with server(binary, root, "prepare", stamps) as (send, receive, _):
        start = time.monotonic()
        send(batch)
        pub = receive()
        response = receive()
        wall = elapsed(start)
        assert pub.get("method") == "textDocument/publishDiagnostics", pub
        assert pub["params"] == dict(uri=source.as_uri(), version=1, diagnostics=[]), pub
        assert response.get("id") == 1 and response.get("result") == [], response
    assert b"prepare" in stamps and b"impls" in stamps, stamps
    return (stamps[b"impls"] - stamps[b"prepare"]) / 1000, wall


def scaling(binary):
    for count in (1500, 3000, 6000, 12000):
        samples = []
        for _ in range(3):
            with tempfile.TemporaryDirectory() as tmp:
                samples.append(measure(binary, Path(tmp), count))
        prepare, wall = zip(*samples)
        print(json.dumps(dict(functions=count, samples=len(samples), prepare_ms=median(prepare),
                              wall_ms=median(wall))), flush=True)


def probe(binary, root, case):
    source = declarations(root, 12000)
    at = dict(textDocument=document(source))
    hover = dict(at, position=dict(line=0, character=8))
    phase = "impls" if case == "hover" else "prepare"
    burst = 64 if case == "burst" else 0
    version = 2 + burst
    edits = b"".join(changed(source, i, "pub fn transient() {}") for i in range(2, version))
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
            # The reader must reach cancellation behind a burst, without
            # dispatching the edits ahead of the interrupted observer.
            send(edits + frame("$/cancelRequest", dict(id="active")))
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
            # Only the final edit is visible. Formatting sees it before
            # the next semantic observer drains its pending diagnostics.
            formatting = dict(at, options=dict(tabSize=4, insertSpaces=True))
            send(changed(source, version, "pub fn   ready() -> bool { 3u32 }") +
                 frame("textDocument/formatting", formatting, id="active") +
                 frame("textDocument/diagnostic", at, id="verify"))
            formatted = receive()
            stats["format_ms"] = elapsed(resumed)
            assert formatted.get("id") == "active", formatted
            assert "pub fn ready()" in formatted["result"][0]["newText"], formatted
            pushed = receive()
            assert pushed.get("method") == "textDocument/publishDiagnostics", pushed
            assert pushed["params"]["uri"] == source.as_uri() and pushed["params"]["version"] == version, pushed
            assert [d["code"] for d in pushed["params"]["diagnostics"]] == ["E2202"], pushed
            pulled = receive()
            assert pulled.get("id") == "verify", pulled
            assert [d["code"] for d in pulled["result"]["items"]] == ["E2202"], pulled
        stats["recovery_ms"] = elapsed(resumed)
    print(json.dumps(stats), flush=True)


TEXT_IDS = (1, "tokens", "folds", "range")


def text_requests(source, ids=TEXT_IDS):
    doc = dict(textDocument=document(source))
    return [
        frame("textDocument/formatting", dict(doc, options=dict(tabSize=4, insertSpaces=True)), id=ids[0]),
        frame("textDocument/semanticTokens/full", doc, id=ids[1]),
        frame("textDocument/foldingRange", doc, id=ids[2]),
        frame("textDocument/selectionRange", dict(doc, positions=[dict(line=0, character=10)]), id=ids[3]),
    ]


def check_text(receive, name, multiline, ids=TEXT_IDS):
    def result(ident):
        reply = receive()
        assert reply.get("id") == ident and "result" in reply, str(reply)[:200]
        return reply["result"]

    assert f"pub fn {name}()" in result(ids[0])[0]["newText"]
    data = result(ids[1])["data"]
    assert any(data[i + 2:i + 5] == [len(name), 2, 1] for i in range(0, len(data), 5)), data
    folds = result(ids[2])
    assert folds == ([dict(startLine=0, endLine=2, kind="region")] if multiline else []), folds
    selected = result(ids[3])[0]["range"]
    assert selected == dict(start=dict(line=0, character=9), end=dict(line=0, character=9 + len(name))), selected


def text_during_check(binary, root):
    # The peer exists only in the overlay. Each group must observe the
    # version at its own frame, even across an edit in the same write.
    large = declarations(root, 12000)
    source = root / "peer.fl"
    first = "pub fn   first() -> u32 {\n 2u32\n}"
    second = "pub fn   second() -> bool { 3u32 }"
    doc = dict(textDocument=document(source))
    group = b"".join(text_requests(source))
    with server(binary, root, "resolve") as (send, receive, reached):
        send(opened(large) + opened(source, first))
        if not reached.wait(timeout=15):
            raise TimeoutError("background check did not start")
        start = time.monotonic()
        send(group)
        check_text(receive, "first", True)
        wait = elapsed(start)
        after_ids = ("new-format", "new-tokens", "new-folds", "new-range")
        send(group + changed(source, 2, second) + b"".join(text_requests(source, after_ids)) +
             frame("textDocument/diagnostic", doc, id=3) +
             frame("textDocument/foldingRange", doc, id=4))
        check_text(receive, "first", True)
        check_text(receive, "second", False, after_ids)
        seen = {}
        for _ in range(2):
            reply = receive()
            assert reply.get("method") == "textDocument/publishDiagnostics", str(reply)[:200]
            params = reply["params"]
            seen[params["uri"]] = (params["version"], [d["code"] for d in params["diagnostics"]])
        assert seen == {source.as_uri(): (2, ["E2202"]), large.as_uri(): (1, [])}, seen
        reply = receive()
        assert reply.get("id") == 3 and [d["code"] for d in reply["result"]["items"]] == ["E2202"]
        reply = receive()
        assert reply.get("id") == 4 and reply.get("result") == [], reply
    assert not source.exists()
    print(json.dumps(dict(case="idle-text", four_requests_ms=wait)), flush=True)


def cancel_behind_observer(binary, root):
    # The semantic observer must reach its snapshot before any following
    # text reply. The reader can still cancel all four queued requests.
    large = declarations(root, 12000)
    source = root / "peer.fl"
    ids = TEXT_IDS
    group = b"".join(text_requests(source))
    with server(binary, root, "resolve") as (send, receive, reached):
        send(opened(large) + opened(source, "pub fn   first() -> u32 {\n 2u32\n}"))
        if not reached.wait(timeout=15):
            raise TimeoutError("background check did not start")
        send(frame("textDocument/inlayHint", barrier_params(source), id="observer") + group +
             b"".join(frame("$/cancelRequest", dict(id=ident)) for ident in ids))
        seen = set()
        for _ in range(2):
            reply = receive()
            assert reply.get("method") == "textDocument/publishDiagnostics", str(reply)[:200]
            assert reply["params"]["version"] == 1 and not reply["params"]["diagnostics"], str(reply)[:200]
            seen.add(reply["params"]["uri"])
        assert seen == {large.as_uri(), source.as_uri()}
        reply = receive()
        assert reply.get("id") == "observer" and reply.get("result") == [], reply
        for ident in ids:
            reply = receive()
            assert reply.get("id") == ident and reply.get("error", {}).get("code") == -32800, reply
        send(group)
        check_text(receive, "first", True)
    print(json.dumps(dict(case="cancel-text", cancelled=len(ids))), flush=True)


def oversized_formatting(binary, root):
    # Both an eligible small peer and an oversized document are open.
    # The latter still gets the single grace window after cancellation.
    large = declarations(root, 12000)
    assert large.stat().st_size > 256 * 1024
    peer = root / "small.fl"
    doc = dict(textDocument=document(large))
    hover = frame("textDocument/hover", dict(doc, position=dict(line=0, character=8)), id=1)
    fmt = frame("textDocument/formatting", dict(doc, options=dict(tabSize=4, insertSpaces=True)), id=1)
    with server(binary, root, "resolve") as (send, receive, reached):
        send(opened(large) + opened(peer, "pub fn small() {}") + hover)
        if not reached.wait(timeout=10):
            raise TimeoutError("initial check did not start")
        reached.clear()
        send(frame("$/cancelRequest", dict(id=1)))
        reply = receive()
        assert reply.get("id") == 1 and reply.get("error", {}).get("code") == -32800, str(reply)[:200]
        if not reached.wait(timeout=10):
            raise TimeoutError("first retry did not start")
        reached.clear()
        send(fmt)
        reply = receive()
        assert reply.get("id") == 1 and "result" in reply, str(reply)[:200]
        if not reached.wait(timeout=10):
            raise TimeoutError("second retry did not start")
        send(fmt)
        published = set()
        for _ in range(2):
            reply = receive()
            assert reply.get("method") == "textDocument/publishDiagnostics", str(reply)[:200]
            params = reply["params"]
            assert params["version"] == 1 and params["diagnostics"] == [], str(params)[:200]
            published.add(params["uri"])
        assert published == {large.as_uri(), peer.as_uri()}, published
        reply = receive()
        assert reply.get("id") == 1 and "result" in reply, str(reply)[:200]
    print(json.dumps(dict(case="oversized-formatter", retries=2)), flush=True)


def backpressure(binary, root):
    # Fill both the message and byte windows, then close with pending
    # frames. Ignored notifications cannot create unrelated diagnostics.
    small = frame("$/probe", {})
    medium = frame("$/probe", {"body": "a" * (512 * 1024)})
    large = frame("$/probe", {"body": "b" * (9 * 1024 * 1024)})
    with server(binary, root, "prepare") as (send, _, _):
        send(small * 1024)
        for _ in range(32):
            send(medium)
        send(large)
        send(small * 1024)
    # Drop the input stream with a saturated queue as well. Truncated
    # input must still produce exactly one parse error before exit.
    batch = (frame("initialize", dict(rootUri=root.as_uri(), capabilities={}), id=0) +
             frame("initialized", {}) + small * 1024)
    truncated = b"Content-Length: 99\r\n\r\n{}"
    for suffix, status in ((b"", 0), (frame("exit"), 1), (truncated, 1)):
        result = subprocess.run([binary, "lsp", "--stdio"], cwd=root, input=batch + suffix,
                                capture_output=True, timeout=10)
        assert result.returncode == status, result.stderr[-256:]
        replies = io.BytesIO(result.stdout)
        assert read_packet(replies).get("id") == 0
        if suffix == truncated:
            assert read_packet(replies).get("error", {}).get("code") == -32700
        assert not replies.read()
    print(json.dumps(dict(case="backpressure", shutdown=True)), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--scaling", action="store_true",
                        help="measure preparation and cold document response as the file grows")
    args = parser.parse_args()
    signal.signal(signal.SIGALRM, timeout)
    if args.scaling:
        scaling(args.binary.resolve())
        raise SystemExit(0)
    for name in ("hover", "barrier", "supersede", "burst"):
        with tempfile.TemporaryDirectory() as tmp:
            probe(args.binary.resolve(), Path(tmp), name)
    with tempfile.TemporaryDirectory() as tmp:
        text_during_check(args.binary.resolve(), Path(tmp))
    with tempfile.TemporaryDirectory() as tmp:
        cancel_behind_observer(args.binary.resolve(), Path(tmp))
    with tempfile.TemporaryDirectory() as tmp:
        oversized_formatting(args.binary.resolve(), Path(tmp))
    with tempfile.TemporaryDirectory() as tmp:
        backpressure(args.binary.resolve(), Path(tmp))
