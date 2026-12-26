"""Linux stdio tests on a live Luna checkout. Only in-memory overlays change.

  python3 -B issues/kit-neo-lsp/workspace_probe.py path/to/luna ~/luna
  python3 -B issues/kit-neo-lsp/workspace_probe.py path/to/luna ~/luna \
      --phase prepare:20 --phase initializers:120 --phase spec_views:400 --phase contracts:250

The first mode opens every compiler-neo/luna source together and renames and
restores a symbol across the buffers. Each --phase STAGE:MS instead cancels
an active request MS milliseconds after the compiler enters that stage.
Use --stream 32 to interrupt an idle check with 32 rounds of overlapping
provider and caller edits, then verify navigation and the final publications.
Add --after retry to format during the active diagnostic retry,
then check that mixed text-only requests neither restart nor starve diagnostics.
"""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import tempfile
import threading
import time

from burst import barrier_params, changed, document, frame, opened, read_packet
from repro import memory, sample


def emit(**fields):
    print(json.dumps(fields), flush=True)


def elapsed(start):
    return round(1000 * (time.monotonic() - start), 3)


def deadline(_sig, _frame):
    raise TimeoutError("workspace probe timed out")


def position(source, text):
    prefix = text[:text.index("arguments.parse(") + len("arguments.p")]
    column = len(prefix.split("\n")[-1].encode("utf-16-le")) // 2
    return dict(textDocument=document(source), position=dict(line=prefix.count("\n"), character=column))


@contextmanager
def server(binary, root, stage=None):
    reserve = max(4500, memory("MemTotal:") * .1)
    if memory() < reserve + 2400:
        raise RuntimeError("insufficient memory for a fresh Neo server")
    proc = subprocess.Popen([binary, "lsp", "--stdio", "--sysroot", root / "library"], cwd=root,
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            env={**os.environ, "LUNA_TIMINGS": "1"}, start_new_session=True)
    done = threading.Event()
    reached = threading.Event()
    progress = []

    def kill():
        if proc.poll() is None:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass

    def monitor():
        while not done.wait(.1):
            try:
                rss, peak, _ = sample(proc.pid)
            except (ProcessLookupError, FileNotFoundError, IndexError):
                return
            if rss > 2400 or memory() < reserve:
                emit(memory_stop=True, rss_mib=rss, hwm_mib=peak, available_mib=memory())
                kill()
                return

    def drain():
        for line in proc.stderr:
            event = re.match(rb"\[analysis\] stage=(\w+)", line)
            if event:
                progress.append(event[1].decode())
                if progress[-1] == stage:
                    reached.set()

    def send(data):
        proc.stdin.write(data)
        proc.stdin.flush()

    def receive():
        return read_packet(proc.stdout)

    threads = [threading.Thread(target=func, daemon=True) for func in (drain, monitor)]
    for thread in threads:
        thread.start()
    try:
        signal.alarm(150)
        workspace = dict(uri=root.as_uri(), name=root.name)
        send(frame("initialize", dict(rootUri=root.as_uri(), workspaceFolders=[workspace],
                                      capabilities={"general": {"positionEncodings": ["utf-16"]}}), id=0))
        hello = receive()
        assert hello.get("id") == 0 and "result" in hello, hello
        send(frame("initialized", {}))
        yield proc, send, receive, reached, progress
        send(frame("shutdown", id="shutdown"))
        reply = receive()
        assert reply.get("id") == "shutdown" and "result" in reply, str(reply)[:200]
        send(frame("exit"))
        proc.stdin.close()
        assert proc.wait(timeout=10) == 0
    finally:
        signal.alarm(0)
        done.set()
        kill()
        proc.wait(timeout=5)
        for thread in threads:
            thread.join(timeout=5)
            assert not thread.is_alive()
        for stream in (proc.stdin, proc.stdout, proc.stderr):
            stream.close()


def check_progress(send, receive, request, files, progress):
    # Rotate over all text-only handlers while a real check is in flight.
    # Reuse ID 1 only after each reply. The outer watchdog bounds the loop.
    doc = dict(textDocument=document(files[0]))
    requests = [
        ("formatting", request),
        ("semanticTokens", frame("textDocument/semanticTokens/full", doc, id=1)),
        ("foldingRange", frame("textDocument/foldingRange", doc, id=1)),
        ("selectionRange", frame("textDocument/selectionRange",
                                 dict(doc, positions=[dict(line=0, character=0)]), id=1)),
    ]
    waits = {method: [] for method, _ in requests}
    start = time.monotonic()
    published = set()
    total = 0
    while not published:
        method, payload = requests[total % len(requests)]
        time.sleep(.02)
        sent = time.monotonic()
        send(payload)
        reply = receive()
        while reply.get("method") == "textDocument/publishDiagnostics":
            info = reply["params"]
            assert info["uri"] not in published, ("duplicate publication", info["uri"])
            assert info["version"] == 1 and not info["diagnostics"], str(info)[:200]
            published.add(info["uri"])
            reply = receive()
        assert reply.get("id") == 1 and "result" in reply, str(reply)[:200]
        waits[method].append(elapsed(sent))
        total += 1
        assert progress.count("project") == 2, ("text request restarted analysis", progress[-10:])
    assert published == {f.as_uri() for f in files}, ("diagnostics starved", published)
    assert all(waits.values()), ("did not exercise every text method", total)
    emit(text_requests=total, publications=len(published), elapsed_ms=elapsed(start),
         methods={name: dict(count=len(ms), median_ms=sorted(ms)[len(ms)//2], max_ms=max(ms))
                  for name, ms in waits.items()})


def interrupt(binary, root, stage, delay, after):
    folder = root / "compiler-neo/luna/src"
    main = folder / "main.fl"
    files = [main, folder / "arguments.fl", folder / "tests.fl"]
    texts = {f: f.read_text() for f in files}
    batch = b"".join(opened(f, texts[f]) for f in files)
    batch += frame("textDocument/hover", position(main, texts[main]), id=1)
    with server(binary, root, stage) as (proc, send, receive, reached, progress):
        start = time.monotonic()
        send(batch)
        if not reached.wait(100):
            raise TimeoutError((stage, progress[-4:]))
        to_stage = elapsed(start)
        time.sleep(delay / 1000)
        assert progress[-1] == stage, ("missed requested stage", stage, progress[-1])
        cancel = time.monotonic()
        send(frame("$/cancelRequest", dict(id=1)))
        response = receive()
        wait = elapsed(cancel)
        assert response.get("id") == 1 and response.get("error", {}).get("code") == -32800, str(response)[:200]

        # Reuse the ID. With no new edit, the old request's expired timer
        # must not immediately launch another full check ahead of formatting.
        edit = changed(main, 2, texts[main] + "\n") if after == "edit" else b""
        if after == "retry":
            # Send while a second run is actually active. Waiting a fixed
            # delay could silently exercise the initial quiet window.
            end = time.monotonic() + 5
            while progress.count("project") < 2:
                if time.monotonic() > end:
                    raise TimeoutError(("missing idle retry", progress[-4:]))
                time.sleep(.002)
        request = frame("textDocument/formatting",
                        dict(textDocument=document(main), options=dict(tabSize=4, insertSpaces=True)), id=1)
        resumed = time.monotonic()
        send(edit + request)
        publications = []
        reply = receive()
        while reply.get("method") == "textDocument/publishDiagnostics":
            params = reply["params"]
            publications.append((Path(params["uri"]).name, params.get("version")))
            reply = receive()
        format_ms = elapsed(resumed)
        rss, hwm, _ = sample(proc.pid)
        emit(stage=stage, hold_ms=delay, after=after, to_stage_ms=to_stage, cancel_ms=wait,
             format_ms=format_ms, publications=publications, rss_mib=round(rss, 1), peak_mib=round(hwm, 1))
        assert reply.get("id") == 1 and "result" in reply, str(reply)[:200]
        assert not publications, ("diagnostic retry ran before formatter", publications)
        if after == "retry":
            check_progress(send, receive, request, files, progress)
    assert all(f.read_text() == texts[f] for f in files)


def verify_queries(caller, target, content, name, answers, alias):
    definition = answers[caller.name + ":definition"]
    assert len(definition) == 1 and definition[0]["uri"] == target.as_uri(), definition
    span = definition[0]["range"]
    a, b = span["start"], span["end"]
    assert a["line"] == b["line"]
    row = content.splitlines()[a["line"]].encode("utf-16-le")
    assert row[2*a["character"]:2*b["character"]].decode("utf-16-le") == name, span
    labels = {i["label"] for i in answers[caller.name + ":completion"]["items"]}
    assert name in labels, (name, caller.name)
    if name != alias:
        assert alias not in labels, ("stale completion", alias, caller.name)
    hover = answers[caller.name + ":hover"]
    assert re.search(r"\b" + re.escape(name) + r"\b", str(hover)), hover


def stream_edits(send, reached, progress, files, original, renamed, callers, count):
    # Trigger a real background check. No semantic request forces it to
    # finish before the next change. Each intermediate version deliberately
    # references an unfinished call or a name missing from the provider.
    send(b"".join(opened(f, original[f]) for f in files))
    if not reached.wait(100):
        raise TimeoutError(("spec_views", progress[-4:]))
    started = time.monotonic()
    for version in range(2, count + 1):
        invalid = "arguments." if version % 2 else "arguments.parse_pending("
        for f in files:
            text = renamed[f] if version % 2 else original[f]
            if f in callers:
                text = original[f].replace("arguments.parse(", invalid)
            send(changed(f, version, text + f"\n-- edit {version}\n"))
        time.sleep(.012)
    emit(unfinished_versions=count - 1, edits=(count - 1) * len(files),
         stream_ms=elapsed(started), started_checks=progress.count("project"))


def buffers(binary, root, stream=0):
    folder = root / "compiler-neo/luna/src"
    callers = (folder / "main.fl", folder / "tests.fl")
    target = folder / "arguments.fl"
    files = sorted(folder.glob("*.fl"))
    original = {f: f.read_text() for f in files}
    alias = "parse_edited"
    assert all(alias not in text for text in original.values())
    renamed = {f: text.replace("arguments.parse(", f"arguments.{alias}(") for f, text in original.items()}
    renamed[target] = original[target].replace("fn parse(", f"fn {alias}(")
    assert {f for f in files if original[f] != renamed[f]} == {*callers, target}
    # Change the text in every open buffer, including unrelated peers.
    renamed = {f: text + "\n" for f, text in renamed.items()}
    stage = "spec_views" if stream else None
    with server(binary, root, stage) as (proc, send, receive, reached, progress):
        if stream:
            signal.alarm(150)
            stream_edits(send, reached, progress, files, original, renamed, callers, stream)
        rounds = (renamed, original) if stream else (original, renamed, original)
        for version, content in enumerate(rounds, start=stream + 1):
            signal.alarm(150)
            batch = b"".join(opened(f, content[f]) if version == 1 else changed(f, version, content[f])
                             for f in files)
            for caller in callers:
                at = position(caller, original[caller])
                for method in ("definition", "completion", "hover"):
                    batch += frame("textDocument/" + method, at, id=caller.name + ":" + method)
            publications = {}
            answers = {}
            times = {}
            start = time.monotonic()
            send(batch)
            while len(answers) < 6:
                reply = receive()
                if reply.get("method") == "textDocument/publishDiagnostics":
                    params = reply["params"]
                    uri = params["uri"]
                    assert uri not in publications, ("duplicate publication", uri)
                    publications[uri] = (params.get("version"), [d["code"] for d in params["diagnostics"]])
                else:
                    key = reply["id"]
                    assert key not in answers and "result" in reply, str(reply)[:200]
                    answers[key] = reply["result"]
                    times[key] = elapsed(start)
            assert publications == {f.as_uri(): (version, []) for f in files}, publications
            name = alias if content is renamed else "parse"
            for caller in callers:
                verify_queries(caller, target, content[target], name, answers, alias)
            rss, hwm, _ = sample(proc.pid)
            emit(version=version, open_files=len(files), publications=len(publications), name=name,
                 elapsed_ms=times, rss_mib=round(rss, 1), peak_mib=round(hwm, 1))
            assert all(f.read_text() == original[f] for f in files)


def multi_root(binary, root):
    # Two small roots finish first. During analysis of the last (large)
    # root, replace only the first input. The untouched second root must
    # still publish exactly once after the interrupted batch is retried.
    main = root / "compiler-neo/luna/src/main.fl"
    original = main.read_text()
    with tempfile.TemporaryDirectory() as temp, server(binary, root) as (_, send, receive, _, progress):
        scratch = Path(temp) / "changed" / "small.fl"
        stable = Path(temp) / "stable" / "peer.fl"
        scratch.parent.mkdir()
        stable.parent.mkdir()
        broken = "pub fn count() -> bool { 1u32 }\n"
        valid = "pub fn count() -> u32 { 1u32 }\n"
        send(opened(scratch, broken) + opened(stable, valid) + opened(main, original))
        end = time.monotonic() + 100
        while progress.count("project") < 3 or progress[-1] != "spec_views":
            if time.monotonic() > end:
                raise TimeoutError(("last root did not reach spec_views", progress[-30:]))
            time.sleep(.005)
        start = time.monotonic()
        request = frame("textDocument/formatting",
                        dict(textDocument=document(scratch), options=dict(tabSize=4, insertSpaces=True)), id=1)
        send(changed(scratch, 2, valid) + request)

        def publication(packet):
            assert packet.get("method") == "textDocument/publishDiagnostics", str(packet)[:200]
            params = packet["params"]
            return params["uri"], params.get("version"), [d.get("code") for d in params["diagnostics"]]

        prior = []
        reply = receive()
        while reply.get("method") == "textDocument/publishDiagnostics":
            prior.append(publication(reply))
            reply = receive()
        emit(before_format=prior, format_ms=elapsed(start))
        assert reply.get("id") == 1 and "result" in reply, str(reply)[:200]
        assert not prior, ("discarded batch reached the client", prior)

        # A semantic observer bounds the wait. Its reply must not overtake
        # any root whose publication was discarded with the first batch.
        send(frame("textDocument/inlayHint", barrier_params(main), id=2))
        current = {}
        message = receive()
        while message.get("id") != 2:
            uri, version, codes = publication(message)
            assert uri not in current, ("duplicate publication", uri)
            current[uri] = (version, codes)
            message = receive()
        assert message.get("result") == [], str(message)[:200]
        assert current == {scratch.as_uri(): (2, []), stable.as_uri(): (1, []), main.as_uri(): (1, [])}, current
        emit(after_format=len(current), elapsed_ms=elapsed(start))
        assert not scratch.exists() and not stable.exists() and main.read_text() == original


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("root", type=Path, nargs="?", default=Path.home() / "luna")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--phase", action="append", metavar="STAGE:MS")
    mode.add_argument("--stream", type=int, metavar="ROUNDS",
                      help="edit all open buffers while an idle check is active")
    mode.add_argument("--multi-root", action="store_true",
                      help="supersede unfinished diagnostics for three independent packages")
    parser.add_argument("--after", choices=("format", "retry", "edit"), default="format",
                        help="format immediately, during the retry, or after an edit")
    args = parser.parse_args()
    if args.stream is not None and not 2 <= args.stream <= 500:
        parser.error("--stream expects 2 to 500 rounds")
    signal.signal(signal.SIGALRM, deadline)
    if args.multi_root:
        multi_root(args.binary.resolve(), args.root.resolve())
    elif args.phase:
        for phase in args.phase:
            name, _, delay = phase.partition(":")
            interrupt(args.binary.resolve(), args.root.resolve(), name, int(delay or 0), args.after)
    else:
        buffers(args.binary.resolve(), args.root.resolve(), args.stream or 0)
