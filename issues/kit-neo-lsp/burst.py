"""Replay editor bursts and external writes against a real Neo LSP subprocess."""
import argparse
from collections import Counter
import json
from pathlib import Path
import shutil
import signal
import subprocess
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor

FIXTURES = Path(__file__).resolve().parents[2] / "compiler-neo/driver/fixtures"


def frame(method, params=None, **extra):
    data = json.dumps(dict(jsonrpc="2.0", method=method, params=params, **extra)).encode()
    return b"Content-Length: %d\r\n\r\n" % len(data) + data


def document(file, **values):
    return dict(uri=file.as_uri(), **values)


def opened(file):
    doc = document(file, version=1, languageId="flurry", text=file.read_text())
    return frame("textDocument/didOpen", dict(textDocument=doc))


def changed(file, version, text):
    return frame("textDocument/didChange", dict(textDocument=document(file, version=version),
                                                contentChanges=[dict(text=text)]))


def watched(paths):
    return frame("workspace/didChangeWatchedFiles",
                 dict(changes=[document(p, type=2) for p in paths]))


def read_packet(pipe):
    headers = {}
    while (line := pipe.readline()) != b"\r\n":
        if not line:
            raise EOFError("LSP exited early")
        k, v = line.split(b":", 1)
        headers[k.lower()] = v.strip()
    return json.loads(pipe.read(int(headers[b"content-length"])))


class Client:
    def __init__(self, binary, root, *, explicit_cache=True):
        self.seq = 0
        command = [binary, "lsp", "--stdio"]
        if explicit_cache:
            command.extend(["--cache-dir", root / "cache"])
        self.proc = subprocess.Popen(
            command,
            cwd=root, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.latest = {}
        self.writer = ThreadPoolExecutor(max_workers=1)

    def exchange(self, name, events, method, params):
        self.seq += 1
        batch = b"".join(events) + frame(method, params, id=self.seq)
        begin = time.monotonic()

        def submit():
            self.proc.stdin.write(batch)
            self.proc.stdin.flush()

        pending = self.writer.submit(submit)
        seen = []
        while True:
            response = read_packet(self.proc.stdout)
            if response.get("id") == self.seq:
                assert "error" not in response, response
                result = response["result"]
                break
            assert response.get("method") == "textDocument/publishDiagnostics", response
            p = response["params"]
            codes = [d.get("code") for d in p["diagnostics"]]
            self.latest[p["uri"]] = codes
            seen.append((Path(p["uri"]).name, p.get("version"), codes))
        pending.result()
        if name:
            duration = round((time.monotonic() - begin) * 1000, 2)
            print(json.dumps(dict(name=name, ms=duration, publications=len(seen),
                                  errors=dict(Counter(c for _, _, codes in seen for c in codes)),
                                  latest_errors=sum(map(len, self.latest.values())),
                                  first=seen[:2], last=seen[-1:],
                                  pull=[d["code"] for d in result["items"]]
                                  if method == "textDocument/diagnostic" else None)), flush=True)
        return seen, result

    def barrier(self, name, events, file):
        return self.exchange(name, events, "textDocument/foldingRange",
                             dict(textDocument=document(file)))[0]

    def pull(self, name, file):
        return self.exchange(name, [], "textDocument/diagnostic",
                             dict(textDocument=document(file)))[1]["items"]

    def start(self, root):
        self.exchange(None, [], "initialize", dict(rootUri=root.as_uri(), capabilities={}))
        self.proc.stdin.write(frame("initialized", {}))

    def finish(self):
        self.exchange(None, [], "shutdown", None)
        self.proc.stdin.write(frame("exit"))
        self.proc.stdin.close()
        code = self.proc.wait(timeout=5)
        assert code == 0, code


def same_package(client, root, count):
    src = root / "src"
    src.mkdir()
    shutil.copyfile(FIXTURES / "wave6_query/package.fl", root / "package.fl")
    caller = src / "lib.fl"
    files = [src / f"part{i}.fl" for i in range(count)]
    imports = "".join(f"pub mod {p.stem};\n" for p in files)
    body = "".join(f"pub fn use_{p.stem}() -> u32 {{ {p.stem}.value() }}\n" for p in files)
    caller.write_text(imports + body)
    a = "pub fn value() -> u32 { 1u32 }\n"
    b = "pub fn value() -> bool { true }\n"
    for f in files:
        f.write_text(a)
    first = client.barrier("open-caller", [opened(caller)], caller)
    assert first and not first[0][2], first
    for together in [True, False, False, True, True, False]:
        for text, label in [(b, "break"), (a, "restore")]:
            for f in files:
                f.write_text(text)
            events = [watched(files)] if together else [watched([f]) for f in files]
            name = ("batch-" if together else "separate-") + label
            client.barrier(name, events, caller)

    client.barrier("open-all", [opened(f) for f in files], caller)
    # All new sources together are valid. The caller's version advances last.
    events = [changed(f, 2, b) for f in files]
    events.append(changed(caller, 2, imports + body.replace("u32", "bool")))
    client.barrier("change-all", events, caller)
    final = client.pull("final-caller", caller)
    assert not final, final
    client.barrier("stale", [changed(files[0], 1, a)], caller)
    client.barrier("disk-vs-overlay", [watched(files)], caller)
    overlay = client.pull("overlay-caller", caller)
    assert not overlay, overlay
    client.barrier("close-all", [frame("textDocument/didClose", dict(textDocument=document(f)))
                                 for f in files], caller)
    disk = client.pull("disk-caller", caller)
    assert disk and all(d["code"] == "E2202" for d in disk), disk


    # A new module may exist only as an editor buffer until a later save.
    extra = src / "extra.fl"
    generated = "pub mod extra;\npub fn call_extra() -> u32 { extra.value() }\n" + imports + body
    new_doc = document(extra, version=1, languageId="flurry", text=a)
    client.barrier("new-unsaved", [frame("textDocument/didOpen", dict(textDocument=new_doc)),
                                  changed(caller, 3, generated)], caller)
    client.pull("new-unsaved-pull", caller)
    extra.write_text(a)
    client.barrier("new-created", [frame("workspace/didChangeWatchedFiles",
                   dict(changes=[document(extra, type=1)]))], caller)
    created = client.pull("new-created-pull", caller)
    assert not created, created
    # A single write contains both request and subsequent cancellation.
    client.seq += 1
    at = dict(textDocument=document(caller), position=dict(line=1, character=10))
    client.proc.stdin.write(frame("textDocument/hover", at, id=client.seq) +
                            frame("$/cancelRequest", dict(id=client.seq)))
    client.proc.stdin.flush()
    reply = read_packet(client.proc.stdout)
    assert reply["id"] == client.seq, reply
    print(json.dumps(dict(name="cancel-after-request", error=reply.get("error"),
                          result=reply.get("result"))))


def ranges(client, root):
    source = root / "ranges.fl"
    text = "-- " + ("a" * 65536) + "\npub fn f() -> u32 { 1u32 }\n"
    source.write_text(text)
    client.barrier("range-open", [opened(source)], source)
    for v, count in enumerate((1, 10, 100, 0), 2):
        changes = []
        for i in range(count):
            start = dict(line=0, character=i + 4)
            end = dict(line=0, character=i + 5)
            changes.append(dict(range=dict(start=start, end=end), text=str(v)))
        if not count:
            changes = [dict(text=text)]
        event = frame("textDocument/didChange",
                      dict(textDocument=document(source, version=v), contentChanges=changes))
        seen = client.barrier("range-" + str(count) if count else "full", [event], source)
        assert seen and seen[-1][1:] == (v, []), seen


def cross_package(client, root):
    for package, entry in (("app", "main.fl"), ("numbers", "lib.fl")):
        folder = root / package
        folder.mkdir()
        for f in ("package.fl", entry):
            shutil.copyfile(FIXTURES / "wave5" / package / f, folder / f)
    caller = root / "app/main.fl"
    api = root / "numbers/lib.fl"
    original = api.read_text()
    changed_api = "pub fn answer(x: u32) -> bool { true }\n"
    first = client.barrier("open-app", [opened(caller)], caller)
    assert first and not first[0][2], first
    for source, name in [(changed_api, "break"), (original, "restore")]:
        api.write_text(source)
        client.barrier("dependency-watch-" + name, [watched([api])], caller)
        actual = client.pull("dependency-pull-" + name, caller)
        assert [d["code"] for d in actual] == (["E2202"] if name == "break" else []), actual
        if name == "break":
            client.barrier("save-broken-app", [frame("textDocument/didSave",
                           dict(textDocument=document(caller), text=caller.read_text()))], caller)
    client.barrier("open-dependency", [opened(api)], caller)
    client.barrier("dependency-overlay", [changed(api, 2, changed_api)], caller)
    mismatch = client.pull("dependency-overlay-pull", caller)
    assert [d["code"] for d in mismatch] == ["E2202"], mismatch
    client.barrier("close-dependency", [frame("textDocument/didClose",
                   dict(textDocument=document(api)))], caller)
    restored = client.pull("dependency-close-pull", caller)
    assert not restored, restored


def timeout(signum, frame):
    raise TimeoutError("burst probe exceeded 60 seconds")


def cache_case(client, root, warning, expand):
    src = root / "src"
    src.mkdir()
    template = FIXTURES / "wave6_query"
    shutil.copyfile(template / "package.fl", root / "package.fl")
    shutil.copyfile(template / "src/api.fl", src / "api.fl")
    caller = src / "lib.fl"
    text = (template / "src/lib.fl").read_text()
    before = text[:text.index("load(")]
    pos = dict(line=before.count("\n"), character=len(before.split("\n")[-1]) + 1)
    if warning:
        text += "\nfn warn(x: u32) -> u32 { return(x); }\n"
    if expand:
        text += "\ndefine wrap(x) { $x }\nfn wrapped() -> u32 { $wrap(1u32) }\n"
    caller.write_text(text)
    events = client.barrier("open", [opened(caller)], caller)
    assert events[0][2] == (["W2901"] if warning else []), events
    for i in range(2):
        _, result = client.exchange(f"definition-{i}", [], "textDocument/definition",
                                    dict(textDocument=document(caller), position=pos))
        assert result[0]["uri"] == (src / "api.fl").as_uri(), result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--omit-cache-dir", action="store_true",
                        help="omit --cache-dir while keeping in-process reuse enabled")
    parser.add_argument("--count", type=int, default=8, choices=range(1, 33))
    parser.add_argument("--cache-cases", action="store_true", help="isolate warnings and macro expansion")
    args = parser.parse_args()
    signal.signal(signal.SIGALRM, timeout)
    cases = [(same_package, (args.count,)), (cross_package, ()), (ranges, ())]
    if args.cache_cases:
        cases = [(cache_case, (warn, expand)) for warn in (False, True) for expand in (False, True)]
    for case, params in cases:
        if args.cache_cases:
            print(f"case warning={params[0]} expansion={params[1]}", flush=True)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            client = Client(args.binary.resolve(), root, explicit_cache=not args.omit_cache_dir)
            signal.alarm(60)
            try:
                client.start(root)
                case(client, root, *params)
                client.finish()
            finally:
                signal.alarm(0)
                if client.proc.poll() is None:
                    client.proc.kill()
                client.proc.wait()
                client.writer.shutdown()
