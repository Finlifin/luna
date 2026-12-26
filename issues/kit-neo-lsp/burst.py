"""Replay editor bursts and external writes against a real Neo LSP subprocess."""
import argparse
from collections import Counter
import json
import math
import os
import statistics
import threading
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


def barrier_params(file):
    # Inlay hints require a semantic snapshot. The empty half-open range
    # returns [] immediately after pending pushes, without a second check.
    point = dict(line=0, character=0)
    return dict(textDocument=document(file), range=dict(start=point, end=point))


def opened(file, text=None):
    doc = document(file, version=1, languageId="flurry", text=file.read_text() if text is None else text)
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
    def __init__(self, binary, root, *, explicit_cache=True, verify=True):
        self.verify = verify
        self.seq = 0
        command = [binary, "lsp", "--stdio"]
        if explicit_cache:
            command.extend(["--cache-dir", root / "cache"])
        self.proc = subprocess.Popen(
            command,
            cwd=root, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.latest = {}
        self.watches = {}
        self.dynamic = False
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
            if response.get("method") in ("client/registerCapability", "client/unregisterCapability"):
                assert self.dynamic, response
                pending.result()
                packet = response["params"]
                for entry in packet.get("registrations", []):
                    assert entry["id"] not in self.watches
                    assert entry["method"] == "workspace/didChangeWatchedFiles"
                    self.watches[entry["id"]] = entry["registerOptions"]["watchers"]
                for entry in packet.get("unregisterations", []):
                    assert entry["method"] == "workspace/didChangeWatchedFiles"
                    self.watches.pop(entry["id"])
                data = json.dumps(dict(jsonrpc="2.0", id=response["id"], result=None)).encode()
                self.proc.stdin.write(b"Content-Length: %d\r\n\r\n" % len(data) + data)
                self.proc.stdin.flush()
                continue
            if response.get("method") == "window/showMessage":
                assert response["params"]["type"] == 2 and hasattr(self, "warnings"), response
                self.warnings.append(response["params"]["message"])
                continue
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
                                  pull=[d.get("code") for d in result["items"]]
                                  if method == "textDocument/diagnostic" else None)), flush=True)
        return seen, result

    def barrier(self, name, events, file):
        seen, hints = self.exchange(name, events, "textDocument/inlayHint", barrier_params(file))
        assert hints == [], hints
        return seen

    def expect(self, seen, file, version, codes):
        if self.verify:
            actual = [item for item in seen if item[0] == file.name]
            assert actual == [(file.name, version, codes)], actual

    def pull(self, name, file):
        return self.exchange(name, [], "textDocument/diagnostic",
                             dict(textDocument=document(file)))[1]["items"]

    def start(self, root, dynamic=False):
        self.dynamic = dynamic
        capabilities = {}
        if dynamic:
            capabilities["workspace"] = dict(didChangeWatchedFiles=dict(
                dynamicRegistration=True, relativePatternSupport=True))
        self.exchange(None, [], "initialize", dict(rootUri=root.as_uri(), capabilities=capabilities))
        self.proc.stdin.write(frame("initialized", {}))

    def finish(self):
        self.exchange(None, [], "shutdown", None)
        self.proc.stdin.write(frame("exit"))
        self.proc.stdin.close()
        code = self.proc.wait(timeout=5)
        assert code == 0, code


def make_package(root, count):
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
    return caller, files, imports, body, a, b


def same_package(client, root, count):
    caller, files, imports, body, a, b = make_package(root, count)
    src = caller.parent
    first = client.barrier("open-caller", [opened(caller)], caller)
    assert first and not first[0][2], first
    for together in [True, False, False, True, True, False]:
        for text, label in [(b, "break"), (a, "restore")]:
            for f in files:
                f.write_text(text)
            events = [watched(files)] if together else [watched([f]) for f in files]
            name = ("batch-" if together else "separate-") + label
            seen = client.barrier(name, events, caller)
            client.expect(seen, caller, 1, ["E2202"] * count if label == "break" else [])

    opened_files = client.barrier("open-all", [opened(f) for f in files], caller)
    if client.verify:
        assert sorted(opened_files) == sorted((f.name, 1, []) for f in files), opened_files
    # All new sources together are valid. The caller's version advances last.
    events = [changed(f, 2, b) for f in files]
    events.append(changed(caller, 2, imports + body.replace("u32", "bool")))
    seen = client.barrier("change-all", events, caller)
    if client.verify:
        assert sorted(seen) == sorted((f.name, 2, []) for f in files + [caller]), seen
    final = client.pull("final-caller", caller)
    assert not final, final
    stale = client.barrier("stale", [changed(files[0], 1, a)], caller)
    watched_overlay = client.barrier("disk-vs-overlay", [watched(files)], caller)
    if client.verify:
        assert not stale and not watched_overlay, (stale, watched_overlay)
    overlay = client.pull("overlay-caller", caller)
    assert not overlay, overlay
    closed = client.barrier("close-all", [frame("textDocument/didClose", dict(textDocument=document(f)))
                                 for f in files], caller)
    client.expect(closed, caller, 2, ["E2202"] * count)
    for f in files:
        client.expect(closed, f, None, [])
    disk = client.pull("disk-caller", caller)
    assert disk and all(d["code"] == "E2202" for d in disk), disk


    # A new module may exist only as an editor buffer until a later save.
    extra = src / "extra.fl"
    generated = "pub mod extra;\npub fn call_extra() -> u32 { extra.value() }\n" + imports + body
    new_doc = document(extra, version=1, languageId="flurry", text=a)
    added = client.barrier("new-unsaved", [frame("textDocument/didOpen", dict(textDocument=new_doc)),
                                  changed(caller, 3, generated)], caller)
    client.expect(added, caller, 3, [])
    unsaved = client.pull("new-unsaved-pull", caller)
    if client.verify:
        assert not unsaved, unsaved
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
    # A fast request may legitimately complete before the reader observes
    # cancellation. Any interrupted request must carry the LSP error.
    if "error" in reply:
        assert reply["error"]["code"] == -32800, reply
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


def linked_package(client, root):
    real = root / "real"
    real.mkdir()
    entry, files, imports, body, a, b = make_package(real, 1)
    link = root / "via link"
    link.symlink_to(real, target_is_directory=True)
    caller, api = link / "src/lib.fl", link / "src/part0.fl"

    def close(f):
        return frame("textDocument/didClose", dict(textDocument=document(f)))

    def query(op, **extra):
        at = dict(line=1, character=body.index("value"))
        params = dict(textDocument=document(caller), position=at, **extra)
        return client.exchange(None, [], "textDocument/" + op, params)[1]

    def locations(op, expected, **extra):
        result = query(op, **extra)
        assert {item["uri"] for item in result} == {f.as_uri() for f in expected}, result

    seen = client.barrier("link-open", [opened(caller)], caller)
    client.expect(seen, caller, 1, [])
    locations("definition", [api])  # unopened sibling
    seen = client.barrier("link-break", [opened(api), changed(api, 2, b)], caller)
    client.expect(seen, caller, 1, ["E2202"])
    client.expect(seen, api, 2, [])
    assert client.latest[caller.as_uri()] == ["E2202"]
    assert [d["code"] for d in client.pull("link-pull", caller)] == ["E2202"]

    # Neither an alias with independent versions nor an external write
    # through a second spelling may steal an open overlay.
    other = files[0]
    client.warnings = []
    events = [opened(other), changed(other, 8, a), close(other), watched([api, other])]
    assert not client.barrier("link-duplicate", events, caller)
    assert len(client.warnings) == 1 and api.as_uri() in client.warnings[0], client.warnings
    del client.warnings
    assert [d["code"] for d in client.pull(None, entry)] == ["E2202"]
    assert [d["code"] for d in client.pull(None, caller)] == ["E2202"]
    seen = client.barrier("link-close", [close(api)], caller)
    client.expect(seen, api, None, [])
    client.expect(seen, caller, 1, [])
    assert not client.pull(None, caller)
    other.write_text(b)
    seen = client.barrier("link-disk-break", [watched([api])], caller)
    client.expect(seen, caller, 1, ["E2202"])
    other.write_text(a)
    seen = client.barrier("link-disk-repair", [watched([other])], caller)
    client.expect(seen, caller, 1, [])

    # Both changes are unsaved. Navigation and rename must target the
    # client buffers, including newly created and reopened documents.
    fresh = a.replace("value", "fresh")
    source = (imports + body).replace("value", "fresh")
    seen = client.barrier("link-rename", [opened(api, fresh), changed(caller, 2, source)], caller)
    client.expect(seen, api, 1, [])
    client.expect(seen, caller, 2, [])
    locations("definition", [api])
    pos = dict(line=1, character=body.index("value"))
    hits = client.exchange(None, [], "textDocument/definition",
                           dict(textDocument=document(entry), position=pos))[1]
    assert [hit["uri"] for hit in hits] == [api.as_uri()], hits
    outline = client.exchange(None, [], "textDocument/documentSymbol", dict(textDocument=document(other)))[1]
    assert [item["name"] for item in outline] == ["fresh"], outline
    locations("references", [caller, api], context=dict(includeDeclaration=True))
    edit = query("rename", newName="again")
    assert set(edit["changes"]) == {api.as_uri(), caller.as_uri()}, edit
    for name, targets in (("value", []), ("fresh", [api.as_uri()])):
        result = client.exchange(None, [], "workspace/symbol", dict(query=name))[1]
        assert [item["location"]["uri"] for item in result] == targets, result

    point = "pub struct Point { pub x: u32, }\n"
    read = "pub mod part0; use part0.Point as Remote;\nfn read(p: Remote) -> u32 { p.x }\n"
    seen = client.barrier("link-typed", [changed(api, 2, point), changed(caller, 3, read)], caller)
    client.expect(seen, caller, 3, [])
    at = dict(line=1, character=read.splitlines()[1].index("p.x"))
    result = client.exchange(None, [], "textDocument/typeDefinition",
                             dict(textDocument=document(caller), position=at))[1]
    assert [item["uri"] for item in result] == [api.as_uri()], result

    virtual = link / "src/sub/mod.fl"
    src = "pub mod sub;\n" + body.replace("part0.", "sub.")
    seen = client.barrier("link-virtual", [close(api), opened(virtual, a), changed(caller, 4, src)], caller)
    client.expect(seen, caller, 4, [])
    client.expect(seen, virtual, 1, [])
    assert not virtual.exists()
    pos = dict(line=1, character=src.splitlines()[1].index("value"))
    result = client.exchange(None, [], "textDocument/definition",
                             dict(textDocument=document(caller), position=pos))[1]
    assert [item["uri"] for item in result] == [virtual.as_uri()], result

    # Retargeting a directory while buffers are open must not leave
    # orphaned overlays, and the next didOpen must use the new target.
    second = root / "second"
    second.mkdir()
    _, next_files, *_ = make_package(second, 1)
    next_files[0].write_text(b)
    link.unlink()
    link.symlink_to(second, target_is_directory=True)
    seen = client.barrier("link-retarget", [changed(virtual, 2, b)], caller)
    client.expect(seen, caller, 4, ["E2202"])
    seen = client.barrier("link-reopen", [close(virtual), close(caller), opened(caller)], caller)
    assert (caller.name, 1, ["E2202"]) in seen, seen
    assert not client.pull("link-old-target", entry)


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
        pushed = client.barrier("dependency-watch-" + name, [watched([api])], caller)
        client.expect(pushed, caller, 1, ["E2202"] if name == "break" else [])
        actual = client.pull("dependency-pull-" + name, caller)
        assert [d["code"] for d in actual] == (["E2202"] if name == "break" else []), actual
        if name == "break":
            client.barrier("save-broken-app", [frame("textDocument/didSave",
                           dict(textDocument=document(caller), text=caller.read_text()))], caller)
    client.barrier("open-dependency", [opened(api)], caller)
    pushed = client.barrier("dependency-overlay", [changed(api, 2, changed_api)], caller)
    client.expect(pushed, caller, 1, ["E2202"])
    mismatch = client.pull("dependency-overlay-pull", caller)
    assert [d["code"] for d in mismatch] == ["E2202"], mismatch
    closed = client.barrier("close-dependency", [frame("textDocument/didClose",
                   dict(textDocument=document(api)))], caller)
    client.expect(closed, caller, 1, [])
    restored = client.pull("dependency-close-pull", caller)
    assert not restored, restored


def scheduling(client, root):
    # Leave a partial second frame in stdin. The bounded idle timer must
    # deliver the first publication without waiting for that body.
    source = root / "idle.fl"
    text = "pub fn value() -> u32 { 7u32 }\n"
    source.write_text(text)
    client.seq += 1
    at = dict(textDocument=document(source))
    request = frame("textDocument/foldingRange", at, id=client.seq)
    half = request.index(b"\r\n\r\n") + 5
    client.proc.stdin.write(opened(source) + request[:half])
    client.proc.stdin.flush()
    pushed = read_packet(client.proc.stdout)
    assert pushed["method"] == "textDocument/publishDiagnostics", pushed
    assert pushed["params"] == dict(uri=source.as_uri(), version=1, diagnostics=[]), pushed
    client.proc.stdin.write(request[half:])
    client.proc.stdin.flush()
    assert read_packet(client.proc.stdout)["id"] == client.seq

    # The middle notification is stale and the last combines an invalid
    # second range with a valid first range. Neither may replace version 3.
    invalid = frame("textDocument/didChange", dict(
        textDocument=document(source, version=4),
        contentChanges=[dict(text="invalid"),
                        dict(range=dict(start=dict(line=1, character=0),
                                        end=dict(line=1, character=0)), text="")]))
    seen = client.barrier("same-buffer", [changed(source, 2, "invalid"),
                          changed(source, 3, text), changed(source, 2, "invalid"),
                          invalid], source)
    assert seen == [(source.name, 3, [])], seen

    # No read barrier between reopen and edit, including a burst longer
    # than the server queue. No expired version may reach the client.
    edited = [frame("textDocument/didClose", dict(textDocument=document(source))),
              opened(source)]
    edited.extend(changed(source, n, "invalid") for n in range(2, 64))
    edited.append(changed(source, 64, text))
    seen = client.barrier("reopen-burst", edited, source)
    assert seen == [(source.name, None, []), (source.name, 64, [])], seen

    # Formatting observes the text immediately before its own frame.
    # Subsequent changes must neither overtake it nor lose diagnostics.
    params = dict(textDocument=document(source), options=dict(tabSize=4, insertSpaces=True))
    previous = "pub fn   before() -> u32 { 3u32 }"
    final = "pub fn   after() -> bool { 4u32 }"
    batch = [changed(source, 65, previous),
             frame("textDocument/formatting", params, id="format-barrier"),
             changed(source, 66, final), frame("textDocument/diagnostic", at, id="read-barrier")]
    client.proc.stdin.write(b"".join(batch))
    client.proc.stdin.flush()
    formatted = read_packet(client.proc.stdout)
    assert formatted.get("id") == "format-barrier", formatted
    assert "pub fn before()" in formatted["result"][0]["newText"], formatted
    publication = read_packet(client.proc.stdout)
    assert publication.get("method") == "textDocument/publishDiagnostics", publication
    assert publication["params"]["version"] == 66, publication
    assert [d["code"] for d in publication["params"]["diagnostics"]] == ["E2202"], publication
    readback = read_packet(client.proc.stdout)
    assert readback.get("id") == "read-barrier", readback
    assert [d["code"] for d in readback["result"]["items"]] == ["E2202"], readback

    # A cancellation after a committed response must never poison a new
    # request with the same ID, or its counterpart in another JSON type.
    for request_id in ("42", 42, 'id"quoted'):
        batch = (frame("$/cancelRequest", dict(id=request_id)) +
                 frame("textDocument/foldingRange", at, id=request_id))
        client.proc.stdin.write(batch)
        client.proc.stdin.flush()
        reply = read_packet(client.proc.stdout)
        assert reply.get("id") == request_id and "result" in reply, reply


def file_lifecycle(client, root):
    src = root / "src"
    src.mkdir()
    shutil.copyfile(FIXTURES / "wave6_query/package.fl", root / "package.fl")
    caller = src / "lib.fl"
    dep = src / "api.fl"
    original = "pub fn value() -> u32 { 1u32 }\n"
    caller.write_text("pub mod api;\npub fn call() -> u32 { api.value() }\n")
    dep.write_text(original)
    first = client.barrier("lifecycle-open", [opened(caller)], caller)
    client.expect(first, caller, 1, [])
    moved = src / "moved.fl"
    for old, new in [(dep, moved), (moved, dep)]:
        old.rename(new)
        events = [frame("workspace/didChangeWatchedFiles",
                        dict(changes=[document(old, type=3), document(new, type=1)]))]
        pushed = client.barrier("move-" + new.name, events, caller)
        pulled = client.pull("move-pull-" + new.name, caller)
        assert bool(pulled) == (new == moved), pulled
        client.expect(pushed, caller, 1, [d.get("code") for d in pulled])

    # didClose and a new didOpen may reuse a version number. The old
    # lifecycle clears once, then only the reopened overlay is checked.
    client.barrier("lifecycle-overlay", [opened(dep)], caller)
    events = [changed(dep, 2, "pub fn value() -> bool { true }\n"),
              frame("textDocument/didClose", dict(textDocument=document(dep))),
              opened(dep)]
    seen = client.barrier("reopen", events, caller)
    assert seen == [(dep.name, None, []), (dep.name, 1, [])], seen


def standalone_boundaries(client, root):
    entry = root / "main.fl"
    api = root / "part/mod.fl"
    boundary = api.with_name("package.fl")
    api.parent.mkdir()
    entry.write_text("pub mod part;\npub fn call() -> u32 { part.value() }\n")
    api.write_text("pub fn value() -> u32 { 42u32 }\n")
    first = client.barrier("standalone-open", [opened(entry)], entry)
    client.expect(first, entry, 1, [])
    boundary.write_text('pub const PACKAGE = { name: "part", entry: "mod.fl" }\n')
    assert [d["code"] for d in client.pull("standalone-exclude", entry)] == ["E4002"]
    boundary.unlink()
    assert not client.pull("standalone-reinclude", entry)
    shadow = opened(boundary, 'pub const PACKAGE = { name: "part", entry: "mod.fl" }\n')
    pushed = client.barrier("standalone-shadow", [shadow], entry)
    client.expect(pushed, entry, 1, ["E4002"])
    assert [d["code"] for d in client.pull("standalone-shadowed", entry)] == ["E4002"]
    close = frame("textDocument/didClose", dict(textDocument=document(boundary)))
    pushed = client.barrier("standalone-revert", [close], entry)
    client.expect(pushed, entry, 1, [])
    assert not client.pull("standalone-reverted", entry)


def manifest_lifecycle(client, root):
    # All directories, both packages and the encompassing workspace exist
    # only in buffers. Opening source first must not pin a standalone root.
    base = root / "virtual"
    template = FIXTURES / "wave5"
    caller = base / "units/app/main.fl"
    api = base / "units/numbers/lib.fl"
    manifest = caller.with_name("package.fl")
    umbrella = base / "umbrella.fl"
    originals = {
        caller: (template / "app/main.fl").read_text(),
        api: (template / "numbers/lib.fl").read_text(),
        manifest: (template / "app/package.fl").read_text(),
        api.with_name("package.fl"): (template / "numbers/package.fl").read_text(),
        umbrella: 'pub const UMBRELLA = { name: "suite", members: ["units/*"] }\n',
    }
    events = [opened(file, text) for file, text in originals.items()]
    seen = client.barrier("virtual-open", events, caller)
    assert len(seen) == len(events) and all(v == 1 and not c for _, v, c in seen), seen
    assert not base.exists()
    assert not client.pull("virtual-ready", manifest)
    broken = "pub fn answer(x: u32) -> bool { true }\n"
    pushed = client.barrier("virtual-break", [changed(api, 2, broken)], caller)
    client.expect(pushed, caller, 1, ["E2202"])
    assert [d["code"] for d in client.pull("virtual-pull", caller)] == ["E2202"]
    pushed = client.barrier("virtual-restore", [changed(api, 3, originals[api])], caller)
    client.expect(pushed, caller, 1, [])
    assert not client.pull("virtual-recovered", caller)
    assert not base.exists()


def manifest_cache(client, root):
    # Same-root edits, including a malformed *unsaved* manifest over a good
    # disk copy. Both the pushed diagnostics and pull must refer to the
    # active buffer. Closing it exposes the on-disk package again.
    src = root / "src"
    src.mkdir()
    caller = src / "lib.fl"
    caller.write_text("pub fn call() -> u32 { 3u32 }\n")
    manifest = root / "package.fl"
    good = (FIXTURES / "wave6_query/package.fl").read_text()
    manifest.write_text(good)
    invalid = 'pub const PACKAGE = { name: "bad", tier: 3 }\n'
    first = client.barrier("manifest-open", [opened(caller), opened(manifest)], caller)
    client.expect(first, manifest, 1, [])
    for version, value in [(2, invalid), (3, good), (4, invalid)]:
        pushed = client.barrier("manifest-edit", [changed(manifest, version, value)], caller)
        expected = ["E4010"] if value == invalid else []
        client.expect(pushed, manifest, version, expected)
        actual = client.pull("manifest-pull", manifest)
        assert [d.get("code") for d in actual] == expected, actual
    close = frame("textDocument/didClose", dict(textDocument=document(manifest)))
    pushed = client.barrier("manifest-close", [close], caller)
    client.expect(pushed, manifest, None, [])
    assert not client.pull("manifest-disk", manifest)
    assert not client.pull("manifest-source", caller)
    assert manifest.read_text() == good

    # No watcher event. Replaying a check has to verify the observed
    # contents, even when the file length and mtime are restored.
    stat = manifest.stat()
    manifest.write_text(good.replace("name:", "tier:", 1))
    assert manifest.read_text() != good and manifest.stat().st_size == stat.st_size
    os.utime(manifest, ns=(stat.st_atime_ns, stat.st_mtime_ns))
    assert [d["code"] for d in client.pull("manifest-silent", manifest)] == ["E4010"]
    manifest.write_text(good)
    assert not client.pull("manifest-silent-restore", manifest)

    # An absent ancestor can become a workspace without touching sources.
    workspace = root / "umbrella.fl"
    workspace.write_text('pub const UMBRELLA = { name: "suite", members: ["missing"] }\n')
    assert [d["code"] for d in client.pull("manifest-workspace", workspace)] == ["E4010"]
    workspace.unlink()
    assert not client.pull("manifest-workspace-restore", manifest)


def glob_lifecycle(client, root):
    folder = root / "units/app"
    src = folder / "src"
    src.mkdir(parents=True)
    caller = src / "lib.fl"
    caller.write_text("pub fn call() -> u32 { 3u32 }\n")
    manifest = folder / "package.fl"
    manifest.write_text((FIXTURES / "wave6_query/package.fl").read_text())
    workspace = root / "umbrella.fl"
    workspace.write_text('pub const UMBRELLA = { name: "suite", members: ["units/*"] }\n')
    first = client.barrier("glob-open", [opened(caller)], caller)
    client.expect(first, caller, 1, [])
    assert not client.pull("glob-ready", manifest)
    extra = root / "units/new/package.fl"
    extra.parent.mkdir()
    extra.write_text('pub const PACKAGE = { name: "broken", tier: 4 }\n')
    assert [d["code"] for d in client.pull("glob-new", manifest)] == ["E4010"]
    extra.unlink()
    assert not client.pull("glob-restore", manifest)
    # Once the directory exists, only a previously missing package.fl
    # changes. This requires the negative file probe inside the glob.
    extra.write_text('pub const PACKAGE = { name: "broken", tier: 4 }\n')
    assert [d["code"] for d in client.pull("glob-member", manifest)] == ["E4010"]
    extra.unlink()
    assert not client.pull("glob-member-restore", manifest)

    # No physical listing or watched source changes here. Only the editor
    # generation can reveal the unsaved directory to an existing glob.
    virtual = root / "units/virtual/package.fl"
    shadow = opened(virtual, 'pub const PACKAGE = { name: "bad", tier: 4 }\n')
    client.barrier("glob-virtual-open", [shadow], caller)
    assert [d["code"] for d in client.pull("glob-virtual", manifest)] == ["E4010"]
    close = frame("textDocument/didClose", dict(textDocument=document(virtual)))
    client.barrier("glob-virtual-close", [close], caller)
    assert not client.pull("glob-virtual-restore", manifest)
    assert not virtual.parent.exists()


def missing_include(client, root):
    source = root / "lib.fl"
    extra = root / "assets" / "init.txt"
    extra.parent.mkdir()
    source.write_text('pub const text = @builtin.include_str("assets/init.txt");\n')
    expected = [[dict(globPattern=dict(baseUri=extra.parent.as_uri(), pattern=extra.name))]]
    opened_first = client.barrier("include-missing", [opened(source)], source)
    client.expect(opened_first, source, 1, ["E3015"])
    assert list(client.watches.values()) == expected, client.watches
    extra.write_text("ok")
    created = frame("workspace/didChangeWatchedFiles", dict(changes=[document(extra, type=1)]))
    restored = client.barrier("include-repair", [created], source)
    client.expect(restored, source, 1, [])
    assert not client.pull("include-repaired", source)
    assert list(client.watches.values()) == expected, client.watches
    # A path rejected for leaving the package must never reach the editor.
    closed = frame("textDocument/didClose", dict(textDocument=document(source)))
    client.exchange("include-retire", [closed], "workspace/symbol", dict(query="text"))
    assert not client.watches, client.watches
    source.write_text('pub const text = @builtin.include_str("../forbidden.txt");\n')
    denied = client.barrier("include-denied", [opened(source)], source)
    client.expect(denied, source, 1, ["E3015"])
    assert not client.watches, client.watches


def virtual_include(client, root):
    src = root / "src"
    src.mkdir()
    shutil.copyfile(FIXTURES / "wave6_query/package.fl", root / "package.fl")
    caller = src / "lib.fl"
    module = src / "virtual.fl"
    include = 'pub const embedded = @builtin.include_str("virtual.fl");\n'
    full = "pub mod virtual;\n" + include + "pub fn call() -> u32 { virtual.value() }\n"
    caller.write_text(include)
    body = "pub fn value() -> u32 { 1u32 }\n"

    # One overlay must satisfy both the module and the macro in the same revision.
    first = client.barrier("include-virtual", [opened(caller, full), opened(module, body)], caller)
    client.expect(first, caller, 1, [])
    client.expect(first, module, 1, [])
    assert not client.pull("include-virtual-pull", caller)
    assert not module.exists()
    close = frame("textDocument/didClose", dict(textDocument=document(module)))
    missing = client.barrier("include-virtual-close", [close, changed(caller, 2, include)], caller)
    client.expect(missing, caller, 2, ["E3015"])
    client.expect(missing, module, None, [])
    restored = client.barrier("include-virtual-reopen", [opened(module, body), changed(caller, 3, full)], caller)
    client.expect(restored, caller, 3, [])
    client.expect(restored, module, 1, [])

    # A non-source input is absent from the project key. A disk event cannot
    # replace unsaved bytes, but closing the buffer must reveal them on disk.
    asset = src / "asset.txt"
    asset.write_bytes(b"\xff")
    source = include.replace("virtual.fl", "asset.txt")
    shadow = client.barrier("include-disk-shadow", [close, changed(caller, 4, source),
                                                   opened(asset, "ok")], caller)
    client.expect(shadow, caller, 4, [])
    assert not client.pull("include-shadow-pull", caller)
    asset.write_bytes(b"\xfe")
    seen = client.barrier("include-shadow-disk-change", [watched([asset])], caller)
    assert not seen, seen
    reveal = frame("textDocument/didClose", dict(textDocument=document(asset)))
    disk = client.barrier("include-disk-reveal", [reveal], caller)
    client.expect(disk, caller, 4, ["E3015"])
    assert [d["code"] for d in client.pull("include-disk-pull", caller)] == ["E3015"]


def include_lifecycle(client, root):
    source = root / "lib.fl"
    extra = root / "assets" / "config.txt"
    extra.parent.mkdir()
    extra.write_bytes(b"ok")
    source.write_text('pub const text = @builtin.include_str("assets/config.txt");\n')
    first = client.barrier("include-open", [opened(source)], source)
    client.expect(first, source, 1, [])
    expected = [[dict(globPattern=dict(baseUri=extra.parent.as_uri(), pattern=extra.name))]]
    assert list(client.watches.values()) == expected, client.watches
    for name, data, kind in [("delete", None, 3), ("create", b"ok", 1),
                             ("bad-utf8", b"\xff", 2), ("restore", b"ok", 2)]:
        if data is None:
            extra.unlink()
        else:
            extra.write_bytes(data)
        changes = [frame("workspace/didChangeWatchedFiles",
                         dict(changes=[document(extra, type=kind)]))]
        pushed = client.barrier("include-" + name, changes, source)
        codes = [] if data == b"ok" else ["E3015"]
        client.expect(pushed, source, 1, codes)
        assert [d.get("code") for d in client.pull("include-pull-" + name, source)] == codes
        assert list(client.watches.values()) == expected, client.watches
    client.exchange("include-close", [frame("textDocument/didClose",
                    dict(textDocument=document(source)))], "workspace/symbol", dict(query="text"))
    assert not client.watches, client.watches


def resident_kib(proc):
    values = {}
    for line in Path(f"/proc/{proc.pid}/status").read_text().splitlines():
        key, _, rest = line.partition(":")
        if key in ("VmRSS", "VmHWM"):
            values[key] = int(rest.split()[0])
    return values["VmRSS"], values["VmHWM"]


def stress(client, root, count, rounds, max_p95_ms):
    # Linux exposes the process high-water mark directly. Sample resident
    # memory after responses as well, to separate the peak from steady state.
    stopped = threading.Event()
    failures = []

    def guard():
        while not stopped.wait(0.025):
            try:
                rss, _ = resident_kib(client.proc)
            except (FileNotFoundError, KeyError, ProcessLookupError):
                return
            available = next(int(line.split()[1]) for line in Path("/proc/meminfo").read_text().splitlines()
                             if line.startswith("MemAvailable:"))
            if rss > 1024 * 1024 or available < 4096 * 1024:
                failures.append(f"stress stopped at RSS={rss} KiB, MemAvailable={available} KiB")
                client.proc.kill()
                return

    watcher = threading.Thread(target=guard, daemon=True)
    watcher.start()
    try:
        caller, files, imports, body, a, b = make_package(root, count)
        docs = files + [caller]
        initial = client.barrier("stress-open", [opened(p) for p in docs], caller)
        assert sorted(initial) == sorted((p.name, 1, []) for p in docs), initial
        before, _ = resident_kib(client.proc)
        durations, samples = [], []
        for version in range(2, rounds + 2):
            to_bool = version % 2 == 0
            events = [changed(f, version, b if to_bool else a) for f in files]
            source = imports + (body.replace("u32", "bool") if to_bool else body)
            events.append(changed(caller, version, source))
            start = time.monotonic()
            seen = client.barrier(None, events, caller)
            durations.append((time.monotonic() - start) * 1000)
            assert sorted(seen) == sorted((p.name, version, []) for p in docs), (version, seen)
            rss, peak = resident_kib(client.proc)
            samples.append(rss)
        assert not client.pull("stress-final", caller)
        width = min(10, max(1, rounds // 4))
        p95 = sorted(durations)[math.ceil(0.95 * rounds) - 1]
        report = dict(name="stress", rounds=rounds, files=count + 1, final_version=rounds + 1,
                      publications=rounds * len(docs), intermediate_errors=0,
                      p50_ms=round(statistics.median(durations), 2), p95_ms=round(p95, 2),
                      max_ms=round(max(durations), 2), open_rss_mib=round(before / 1024, 2),
                      window=width, first_rss_mib=round(statistics.median(samples[:width]) / 1024, 2),
                      last_rss_mib=round(statistics.median(samples[-width:]) / 1024, 2),
                      peak_rss_mib=round(peak / 1024, 2))
        print(json.dumps(report), flush=True)
        if max_p95_ms is not None:
            assert p95 <= max_p95_ms, (p95, max_p95_ms)
    finally:
        stopped.set()
        watcher.join()
        if failures:
            raise MemoryError(failures[0])


def timeout(signum, frame):
    raise TimeoutError("burst probe exceeded 60 seconds")


def derivation_case(client, root):
    # Keep the on-disk files fixed so every result must reflect the current
    # combination of overlays, including the unchanged application.
    src = root / "src"
    src.mkdir()
    shutil.copyfile(FIXTURES / "wave65_edit/package.fl", root / "package.fl")
    caller, provider, site = (src / f"{name}.fl" for name in ("lib", "api", "unrelated"))
    main = "pub mod api; pub mod unrelated;\n"
    strategy = ("pub trait Flag { fn enabled(self) -> bool; }\n"
                "pub derive fn yes for Flag { fn enabled(self) -> bool { true } }\n")
    application = ("use api.{Flag, yes}\nstruct Mark {}\nderive Flag.use(yes) for Mark;\n"
                   "fn run(x: Mark) -> bool { x.as(Flag).enabled() }\n")
    files = (caller, provider, site)
    texts = (main, strategy, application)
    for file, text in zip(files, texts):
        file.write_text(text)
    bad = strategy.replace("true", "5u32")
    alternate = strategy.replace("yes", "second")
    updated = application.replace("yes", "second")
    # Changes, expected affected application line (zero-based), and
    # whether a provider-only change must also notify the application.
    steps = [
        ([], None, False),
        ([(caller, main + "\n")], None, False),
        ([(provider, bad)], 2, True),
        ([(caller, main)], 2, False),
        ([(site, "\n" + application)], 3, False),
        ([(site, updated), (provider, alternate)], None, False),
        ([(caller, main + "pub const one = 1u32;\n")], None, False),
        ([(provider, bad), (site, application)], 2, False),
        ([(provider, strategy)], None, True),
    ]
    versions = dict.fromkeys(files, 1)
    for edits, line, notify_site in steps:
        events = []
        notified = set()
        for file, source in edits:
            versions[file] += 1
            events.append(changed(file, versions[file], source))
            notified.add(file)
        if not edits:
            events = list(map(opened, files))
            notified.update(files)
        if notify_site:
            notified.add(site)
        seen = client.barrier(None, events, caller)
        codes = ["E2202"] if line is not None else []
        expected = [(f.name, versions[f], codes if f == site else []) for f in notified]
        assert sorted(seen) == sorted(expected), (seen, expected)
        diagnostics = client.pull(None, site)
        assert [d["code"] for d in diagnostics] == codes, diagnostics
        if line is not None:
            assert diagnostics[0]["range"]["start"]["line"] == line, diagnostics
    assert tuple(file.read_text() for file in files) == texts
    print(json.dumps(dict(case="derivation", batches=len(steps), files=len(files))), flush=True)


def initializer_case(client, root, kind, initially_broken):
    # A fresh process establishes each starting state. Only api.fl advances
    # after the open. Consumers must receive both new and cleared diagnostics
    # at their original version, even through an implicit member projection.
    src = root / "src"
    src.mkdir()
    shutil.copyfile(FIXTURES / "wave65_edit/package.fl", root / "package.fl")
    caller, provider, bridge = (src / f"{name}.fl" for name in ("lib", "api", "unrelated"))
    read = "pub fn check() -> u32 { unrelated.call(42u32) }"
    consumer, alias, affected = {
        "inferred": (read, "pub const call = api.load;", caller),
        "declared": ("", "pub const call: fn(u32) -> u32 = api.load;", bridge),
        "static": ("", "pub static call: fn(u32) -> u32 = api.load;", bridge),
        "associated": ("pub struct Cell {} pub fn check() -> u32 { let f = Cell.call; f(42u32) }",
                       "impl Cell { pub const call = api.load; }", caller),
        "double": (read, "pub const prev = api.load; pub const call = prev;", caller),
    }[kind]
    caller.write_text("pub mod api; pub mod unrelated; " + consumer)
    bridge.write_text(alias)
    good = "pub fn load(value: u32) -> u32 { value }"
    bad = "pub fn load(value: u32) -> bool { true }"
    provider.write_text(bad if initially_broken else good)
    mismatches = []
    for version in range(1, 7):
        broken = initially_broken ^ (version % 2 == 0)
        if version == 1:
            events = [opened(f) for f in (caller, bridge, provider)]
        else:
            events = [changed(provider, version, bad if broken else good)]
        seen = client.barrier(None, events, caller)
        pulled = [d.get("code") for d in client.pull(None, affected)]
        codes = ["E2202"] if broken else []
        expected = [(provider.name, version, []), (affected.name, 1, codes)]
        if version == 1:
            other = bridge if affected == caller else caller
            expected.append((other.name, 1, []))
        if sorted(seen) != sorted(expected) or pulled != codes:
            mismatches.append(dict(version=version, expected=expected, pushed=seen, pulled=pulled))
    report = dict(case=kind, initially_broken=initially_broken, versions=6, mismatches=mismatches)
    print(json.dumps(report), flush=True)
    if client.verify:
        assert not mismatches, report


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
    parser.add_argument("--report-only", action="store_true",
                        help="record an older server's publications without enforcing batch guarantees")
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--initializer-cases", action="store_true",
                       help="exercise inferred, annotated, static, associated and chained initializer edits")
    modes.add_argument("--cache-cases", action="store_true", help="isolate warnings and macro expansion")
    modes.add_argument("--rounds", type=int, help="repeat a synchronized edit burst (Linux RSS monitoring)")
    parser.add_argument("--max-p95-ms", type=float, help="require --rounds response P95 at most this many ms")
    args = parser.parse_args()
    if args.rounds is not None and (args.rounds < 1 or args.report_only):
        parser.error("--rounds requires a positive count and runs strict batch validation separately")
    if args.max_p95_ms is not None and (args.rounds is None or args.max_p95_ms <= 0):
        parser.error("--max-p95-ms must be positive and requires --rounds")
    signal.signal(signal.SIGALRM, timeout)
    cases = [(same_package, (args.count,)), (cross_package, ()), (ranges, ())]
    if not args.report_only:
        cases.extend([(derivation_case, ()), (scheduling, ()), (file_lifecycle, ()), (include_lifecycle, ()), (missing_include, ()),
                      (virtual_include, ()), (manifest_lifecycle, ()), (manifest_cache, ()), (glob_lifecycle, ()),
                      (standalone_boundaries, ()), (linked_package, ())])
    if args.initializer_cases:
        kinds = ("inferred", "declared", "static", "associated", "double")
        cases = [(initializer_case, (kind, broken)) for kind in kinds for broken in (False, True)]
    if args.cache_cases:
        cases = [(cache_case, (warn, expand)) for warn in (False, True) for expand in (False, True)]
    if args.rounds is not None:
        cases = [(stress, (args.count, args.rounds, args.max_p95_ms))]
    for case, params in cases:
        if args.cache_cases:
            print(f"case warning={params[0]} expansion={params[1]}", flush=True)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            client = Client(args.binary.resolve(), root, explicit_cache=not args.omit_cache_dir,
                            verify=not args.report_only)
            signal.alarm(60)
            try:
                client.start(root, dynamic=case in (include_lifecycle, missing_include, virtual_include))
                case(client, root, *params)
                client.finish()
            finally:
                signal.alarm(0)
                if client.proc.poll() is None:
                    client.proc.kill()
                client.proc.wait()
                client.writer.shutdown()
