"""Linux stdio probe for Neo. Run from the repository root, one server per case."""
import argparse
import json
import math
from pathlib import Path
import signal
import subprocess
import tempfile
import threading
import time

from repro import memory, sample


def timeout(*_):
    raise TimeoutError("server deadline")


def frame(method, params, seq=None):
    packet = dict(jsonrpc="2.0", method=method, params=params)
    if seq is not None:
        packet["id"] = seq
    raw = json.dumps(packet, ensure_ascii=False).encode()
    return b"Content-Length: %d\r\n\r\n" % len(raw) + raw


def probe(opts, root, path, text, name, cache):
    reserve = max(4096, memory("MemTotal:") / 10)
    if memory() < reserve:
        raise RuntimeError("insufficient memory")
    doc = dict(uri=path.as_uri())
    before = text[:text.index(name)]
    pos = dict(line=before.count("\n"), character=len(before.split("\n")[-1].encode("utf-16-le")) // 2 + 1)
    at = dict(textDocument=doc, position=pos)
    opened = frame("textDocument/didOpen", dict(textDocument=dict(
        doc, languageId="flurry", version=1, text=text)))
    print(path, len(text.encode()), "source B", len(opened), "wire B",
          len(opened.split(b"\r\n\r\n", 1)[1]), "body B", name, pos, flush=True)
    print("sample tuples are RSS MiB, HWM MiB and cumulative CPU seconds", flush=True)
    start = time.monotonic()
    proc = subprocess.Popen([opts.binary, "serve", "lsp", "--stdio", "--sysroot", root / "library",
                             "--cache-dir", cache], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    stop = threading.Event()

    def watch():
        while not stop.wait(.1):
            try:
                rss, peak, cpu = sample(proc.pid)
            except (FileNotFoundError, ProcessLookupError):
                return
            if rss > 10240 or memory() < reserve:
                print("memory stop", rss, peak, cpu, flush=True)
                proc.kill()
                return

    watcher = threading.Thread(target=watch, daemon=True)
    watcher.start()
    seq = 0
    version = 1
    diag = False

    def send(raw):
        proc.stdin.write(raw)
        proc.stdin.flush()

    def receive(target, *, pending=None):
        nonlocal diag
        while True:
            headers = {}
            while (line := proc.stdout.readline()) != b"\r\n":
                if not line:
                    raise EOFError(proc.poll())
                key, val = line.split(b":", 1)
                headers[key.lower()] = int(val) if key.lower() == b"content-length" else val
            raw = proc.stdout.read(headers[b"content-length"])
            stamp = time.monotonic()
            reply = json.loads(raw)
            if reply.get("method") == "textDocument/publishDiagnostics" and reply["params"]["uri"] == doc["uri"]:
                seen = reply["params"].get("version")
                if opts.burst and isinstance(seen, int) and 1 < seen < version:
                    print("intermediate diagnostics version", seen, flush=True)
                    continue
                if seen != version:
                    raise AssertionError("unexpected diagnostic version")
                diag = True
                diags = reply["params"]["diagnostics"]
                print("diagnostics", round(1000 * (stamp - start), 2), "ms", len(diags),
                      str(diags[:1])[:200], sample(proc.pid), flush=True)
                if target is None:
                    return
            if "error" in reply:
                raise RuntimeError(reply["error"])
            if pending is not None and reply.get("id") in pending:
                return stamp, pending.pop(reply["id"]), len(raw)
            if target is not None and reply.get("id") == target:
                return stamp, reply["result"], len(raw)

    def call(method, params, verbose=True):
        nonlocal seq
        seq += 1
        data = frame(method, params, seq)
        signal.alarm(opts.timeout)
        begin = time.monotonic()
        send(data)
        stamp, result, size = receive(seq)
        signal.alarm(0)
        ms = 1000 * (stamp - begin)
        if verbose:
            print(method, round(ms, 2), "ms", size, "bytes", sample(proc.pid),
                  str(result)[:240] if method.endswith(("hover", "definition")) else "", flush=True)
        return ms, result

    try:
        call("initialize", dict(processId=None, rootUri=root.as_uri(), capabilities={},
                                workspaceFolders=[dict(uri=root.as_uri(), name=root.name)]))
        send(frame("initialized", {}))
        start = time.monotonic()
        signal.alarm(opts.timeout)
        send(opened)
        if opts.pipeline:
            time.sleep(.25)
            pending = {}
            batch = []
            for name in ["semanticTokens/full", "documentSymbol", "foldingRange", "hover", "definition"]:
                seq += 1
                pending[seq] = name
                batch.append(frame("textDocument/" + name, at, seq))
            begin = time.monotonic()
            send(b"".join(batch))
            while pending:
                stamp, name, size = receive(-1, pending=pending)
                print("batch", name, round(1000 * (stamp - begin), 2), "ms", size, "bytes", flush=True)
        elif opts.during:
            time.sleep(.25)
            _, folds = call("textDocument/foldingRange", dict(textDocument=doc))
            _, tokens = call("textDocument/semanticTokens/full", dict(textDocument=doc))
            if not isinstance(folds, list) or not tokens["data"] or len(tokens["data"]) % 5:
                raise AssertionError("invalid text response")
            print("both text responses before diagnostics", not diag, flush=True)
            if opts.cold_hover:
                call("textDocument/hover", at)
        if not diag:
            signal.alarm(opts.timeout)
            receive(None)
        signal.alarm(0)
        for method in opts.methods:
            key = "textDocument/" + method
            params = dict(at, context=dict(includeDeclaration=True)) if method == "references" else at
            _, expected = call(key, params)
            if method in ("completion", "references", "documentHighlight", "implementation"):
                print(method, "entries", len(expected.get("items", [])) if isinstance(expected, dict)
                      else len(expected or []), flush=True)
            if method == "documentSymbol":
                print("outline entries", len(expected), flush=True)
                if opts.declarations and len(expected) != opts.declarations:
                    raise AssertionError("incomplete outline")
            if method in ("hover", "definition"):
                if not expected:
                    raise AssertionError("empty " + method)
                times = []
                for _ in range(opts.hot):
                    ms, actual = call(key, at, False)
                    if actual != expected:
                        raise AssertionError("unstable " + method)
                    times.append(ms)
                if times:
                    print(method, len(times), "p50/p95/max ms",
                          [round(sorted(times)[math.ceil(len(times) * q) - 1], 2)
                           for q in (.5, .95, 1)], flush=True)
        if opts.edit or opts.burst:
            origin = dict(line=0, character=0)
            change = dict(range=dict(start=origin, end=origin), text="-- edited\n")
            diag = False
            signal.alarm(opts.timeout)
            for i in range(opts.burst or 1):
                if i:
                    time.sleep(.1)
                version += 1
                start = time.monotonic()
                send(frame("textDocument/didChange", dict(textDocument=dict(doc, version=version),
                                                          contentChanges=[change])))
                pos["line"] += 1
            receive(None)
            call("textDocument/hover", at)
        call("shutdown", None)
        send(frame("exit", None))
        proc.stdin.close()
        if proc.wait(timeout=10):
            raise RuntimeError(proc.returncode)
    finally:
        stop.set()
        signal.alarm(0)
        if proc.poll() is None:
            print("stopping", sample(proc.pid), flush=True)
            proc.kill()
        proc.wait()
        watcher.join()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--source", type=Path, default=Path("packages/hardware_kit/generated/x86.fl"))
    parser.add_argument("--name", default="Instruction")
    stress = parser.add_mutually_exclusive_group()
    stress.add_argument("--declarations", type=int, help="generate independent function declarations")
    stress.add_argument("--rows", type=int, help="use an isolated synthetic enum with this many variants")
    parser.add_argument("--timeout", type=int, default=90)
    parser.add_argument("--hot", type=int, default=20)
    parser.add_argument("--during", action="store_true")
    parser.add_argument("--pad-to", type=int, help="pad the synthetic enum with spaces to this byte count")
    parser.add_argument("--cold-hover", action="store_true", help="send hover immediately after text requests")
    parser.add_argument("--pipeline", action="store_true", help="send five requests in one write")
    parser.add_argument("--edit", action="store_true")
    parser.add_argument("--burst", type=int, default=0, help="insert N comment lines at 100 ms intervals")
    parser.add_argument("--methods", nargs="*", default=["hover", "definition", "documentSymbol"])
    args = parser.parse_args()
    if args.pipeline and (args.during or args.cold_hover):
        parser.error("--pipeline and sequential requests are mutually exclusive")
    if not 0 <= args.burst <= 100:
        parser.error("expected 0 to 100 edits")
    if args.timeout <= 0 or args.hot < 0:
        parser.error("expected a positive timeout and nonnegative sample count")
    if args.pad_to is not None and args.rows is None:
        parser.error("--pad-to needs --rows")
    if any(n is not None and n <= 0 for n in [args.rows, args.declarations]):
        parser.error("expected a positive input size")
    args.during = args.during or args.cold_hover
    signal.signal(signal.SIGALRM, timeout)
    with tempfile.TemporaryDirectory() as scratch:
        path = args.source.resolve()
        if args.rows is not None:
            path = Path(scratch) / "table.fl"
            path.write_text("--- Synthetic table\npub enum Instruction {\n" +
                            "".join(f"    op_{i},\n" for i in range(args.rows)) + "}\n")
            if args.pad_to is not None:
                padding = args.pad_to - path.stat().st_size
                if padding < 0:
                    parser.error("--pad-to smaller than the enum")
                with path.open("a") as stream:
                    stream.write(" " * padding)
        if args.declarations is not None:
            path = Path(scratch) / "outline.fl"
            path.write_text("".join(f"pub fn entry_{i}() -> u32 {{ {i}u32 }}\n" for i in range(args.declarations)))
            args.name = f"entry_{args.declarations - 1}"
        probe(args, Path.cwd(), path, path.read_text(), args.name, Path(scratch) / "cache")
