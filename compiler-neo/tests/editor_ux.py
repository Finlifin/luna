#!/usr/bin/env python3
"""Exercise Stage 1 quick fixes and diagnostic lifetimes through framed LSP."""

import argparse
import json
from pathlib import Path
import subprocess
import tempfile


def frame(packet):
    body = json.dumps({"jsonrpc": "2.0", **packet}, ensure_ascii=False).encode()
    return f"Content-Length: {len(body)}\r\n\r\n".encode() + body


def session(binary, packets, *, versioned=True, cache_dir=None):
    capabilities = {"workspace": {"workspaceEdit": {"documentChanges": versioned}},
                    "textDocument": {"codeAction": {"codeActionLiteralSupport": {
                        "codeActionKind": {"valueSet": ["quickfix"]}}}}}
    messages = [
        dict(method="initialize", id="init", params=dict(capabilities=capabilities)),
        dict(method="initialized", params={}), *packets,
        dict(method="shutdown", id="stop"), dict(method="exit"),
    ]
    flags = ["--no-cache"] if cache_dir is None else ["--cache-dir", cache_dir]
    process = subprocess.run([binary, "serve", "lsp", *flags], input=b"".join(map(frame, messages)),
                             capture_output=True, timeout=120)
    assert process.returncode == 0 and not process.stderr, process.stderr.decode()
    pending = process.stdout
    replies, publications = {}, []
    while pending:
        header, pending = pending.split(b"\r\n\r\n", 1)
        size = int(header.removeprefix(b"Content-Length: "))
        msg = json.loads(pending[:size])
        pending = pending[size:]
        if msg.get("method") == "textDocument/publishDiagnostics":
            publications.append(msg["params"])
        elif "id" in msg:
            assert msg["id"] not in replies, msg
            replies[msg["id"]] = msg
    assert set(replies) == {m["id"] for m in messages if "id" in m}, replies
    return replies, publications


def selection(left, right=None, line=0):
    return dict(start=dict(line=line, character=left),
                end=dict(line=line, character=left if right is None else right))


def units(text):
    return len(text.encode("utf-16-le")) // 2


def opened(doc, text, version=1):
    return dict(method="textDocument/didOpen", params=dict(
        textDocument=dict(**doc, version=version, languageId="flurry", text=text)))


def changed(doc, version, text):
    return dict(method="textDocument/didChange", params=dict(
        textDocument=dict(**doc, version=version), contentChanges=[dict(text=text)]))


def pull(doc, key):
    return dict(method="textDocument/diagnostic", id=key, params=dict(textDocument=doc))


def actions(doc, key, region, **context):
    return dict(method="textDocument/codeAction", id=key, params=dict(
        textDocument=doc, range=region, context=dict(diagnostics=[], **context)))


def quickfix(reply, doc, version, region, replacement):
    action, = reply["result"]
    assert action["kind"] == "quickfix" and action["title"], action
    assert action["edit"] == {"documentChanges": [dict(
        textDocument=dict(**doc, version=version),
        edits=[dict(range=region, newText=replacement)])]}, action
    return action


def range_cases(binary, doc):
    # U+2028 inside a comment is a terminal line break, but not an LSP line break.
    line = ('{- 🍐 \u2028 -} fn f(a:bool, b:bool) -> bool { a && b } '
            'fn g(a:bool, b:bool) -> bool { b && a }')
    source = "-- x\r\n" + line + "\r\n"
    fixed = source.replace("&&", "and")
    a, b = [units(line[:index]) for index in (line.index("&&"), line.rindex("&&"))]
    first = selection(a, a + 2, 1)
    second = selection(b, b + 2, 1)
    packets = [
        opened(doc, source), pull(doc, "original"),
        actions(doc, "first", first),
        actions(doc, "cursor", selection(b + 1, line=1), only=["quickfix"]),
        actions(doc, "neighbor", selection(a + 2, b, 1)),
        actions(doc, "other-kind", first, only=["source.fixAll"]),
        actions(doc, "reverse", selection(b, a, 1)),
        actions(doc, "surrogate", selection(4, line=1)),
        actions(dict(**doc, version=0), "obsolete", first),
        changed(doc, 2, fixed), pull(doc, "fixed"),
        actions(doc, "gone", first),
        # An unversioned save or delayed edit must not replace version 2.
        dict(method="textDocument/didSave", params=dict(textDocument=doc, text=source)),
        changed(doc, 1, source), pull(doc, "saved"),
        changed(doc, 3, source), pull(doc, "undo"),
        actions(doc, "fresh", first),
        dict(method="textDocument/didClose", params=dict(textDocument=dict(
            uri=doc["uri"].replace("file:///", "file://localhost/")))),
        opened(doc, fixed), pull(doc, "reopened"),
    ]
    replies, pushes = session(binary, packets)
    items = replies["original"]["result"]["items"]
    assert [item["range"] for item in items if item["code"] == "E2006"] == [first, second], items
    quickfix(replies["first"], doc, 1, first, "and")
    quickfix(replies["cursor"], doc, 1, second, "and")
    quickfix(replies["fresh"], doc, 3, first, "and")
    for key in ("neighbor", "other-kind", "gone"):
        assert replies[key]["result"] == [], replies[key]
    for key in ("reverse", "surrogate"):
        assert replies[key]["error"]["code"] == -32602, replies[key]
    assert replies["obsolete"]["error"]["code"] == -32801, replies["obsolete"]
    for key in ("fixed", "saved", "reopened"):
        assert replies[key]["result"] == dict(kind="full", items=[]), replies[key]
    assert replies["undo"]["result"]["items"] == items
    assert all(p["uri"] == doc["uri"] for p in pushes), pushes
    # Saving may re-publish a clean version. Intermediate failed or stale
    # snapshots must never appear under either clean document version.
    observed = [(p.get("version"), p["diagnostics"]) for p in pushes]
    assert observed[0] == (1, items) and observed[1] == (2, []), observed
    assert all(event == (2, []) for event in observed[2:-3]), observed
    assert observed[-3:] == [(3, items), (None, []), (1, [])], observed
    legacy, _ = session(binary, packets[:3], versioned=False)
    assert legacy["first"]["result"] == []
    diag = legacy["original"]["result"]["items"][0]
    assert "and" in diag["message"], diag


def review_cases(binary, doc):
    typo = 'fn f(carry: u32) -> u32 { let _ = "🍐"; carrx }'
    start = units(typo.split("carrx")[0])
    region = selection(start, start + 5)
    missing = "pub fn f(a: u32) -> u32 { let n = a n }"
    insert = selection(missing.index(" n }"))

    def configure(ignore):
        return dict(method="workspace/didChangeConfiguration",
                    params=dict(settings={"flurry": {"diagnostics": {
                        "ignoreNameResolutionErrors": ignore}}}))

    replies, pushes = session(binary, [
        opened(doc, typo), pull(doc, "visible"), actions(doc, "typo", region),
        configure(True), pull(doc, "hidden"), actions(doc, "filtered", region),
        configure(False), pull(doc, "again"),
        changed(doc, 2, missing), actions(doc, "insert", insert),
        actions(doc, "past", selection(insert["start"]["character"] + 1)),
    ])
    action = quickfix(replies["typo"], doc, 1, region, "carry")
    assert not action.get("isPreferred") and action["title"].startswith("Review"), action
    assert replies["hidden"]["result"]["items"] == replies["filtered"]["result"] == []
    visible = replies["visible"]["result"]["items"]
    assert visible[0]["code"] == "E4005" and visible[0]["range"] == region
    assert replies["again"]["result"]["items"] == visible
    assert [p["diagnostics"] for p in pushes if p["version"] == 1] == [visible, [], visible]
    quickfix(replies["insert"], doc, 2, insert, ";")
    assert replies["past"]["result"] == []


def end_cases(binary, doc):
    source = "pub fn f() {"
    for ending in ("", "\n", "\r", "\r\n"):
        here = selection(0, line=1) if ending else selection(len(source))
        alias = dict(uri=doc["uri"].replace("file:///", "file://localhost/"))
        replies, pushes = session(binary, [
            opened(doc, source + ending), pull(doc, "broken"),
            actions(doc, "fix", here), actions(alias, "alias", here),
            # Exercise an incremental insertion at the actual reported EOF.
            dict(method="textDocument/didChange", params=dict(
                textDocument=dict(**doc, version=2),
                contentChanges=[dict(range=here, text="}")])),
            pull(doc, "fixed"),
        ])
        issues = replies["broken"]["result"]["items"]
        assert [d["range"] for d in issues if d["code"] == "E2003"] == [here], issues
        assert pushes[0]["diagnostics"] == issues
        quickfix(replies["fix"], doc, 1, here, "}")
        assert replies["alias"]["result"] == []
        assert replies["fixed"]["result"]["items"] == pushes[-1]["diagnostics"] == []


def blocked_cases(binary, doc, *, cache_dir=None):
    cycles = ("const A: u32 = B;\nconst B: u32 = A;\n"
              "const C: u32 = D;\nconst D: u32 = C;\n")
    blocked = cycles + "fn run() -> bool { 42u32 }\n"
    body = blocked.replace("= A;", "= 1u32;").replace("= C;", "= 3u32;")
    replies, pushes = session(binary, [
        opened(doc, blocked), pull(doc, "blocked"), pull(doc, "revisit"),
        changed(doc, 2, body), pull(doc, "body"),
        changed(doc, 3, body.replace("42u32", "true")), pull(doc, "fixed"),
    ], cache_dir=cache_dir)
    assert replies["blocked"]["result"] == replies["revisit"]["result"]
    original, remaining, done = [replies[key]["result"]["items"]
                                 for key in ("blocked", "body", "fixed")]
    assert [item["code"] for item in original] == ["E9001", "E9001", "E2202"], original
    assert "constant and generator initialization" in original[0]["message"]
    assert "body pass did not run" in original[0]["message"]
    assert "Partial diagnostics" in original[0]["message"]
    assert "Check incomplete" not in original[1]["message"]
    assert [item["code"] for item in remaining] == ["E2202"], remaining
    # The edit lengthens earlier lines. LSP ranges stay put, but the raw
    # primary and secondary offsets must point into the new document.
    for item, source in ((original[2], blocked), (remaining[0], body)):
        assert item["data"]["start"] == source.encode().index(b"42u32")
        label, = item["data"]["labels"]
        assert label["start"] == source.encode().index(b"bool")
    assert {k: v for k, v in original[2].items() if k != "data"} == {
        k: v for k, v in remaining[0].items() if k != "data"}
    assert "Check incomplete" not in remaining[0]["message"] and not done
    assert [(item["version"], item["diagnostics"]) for item in pushes] == [
        (1, original), (2, remaining), (3, done)]


def related_cases(binary, root):
    fixture = Path(__file__).resolve().parents[1] / "driver/fixtures/wave6_query/package.fl"
    (root / "package.fl").write_bytes(fixture.read_bytes())
    src = root / "src"
    src.mkdir()
    lib, api = src / "lib.fl", src / "api.fl"
    lib.write_text("pub mod api;\nuse api.load;\npub fn main() -> u32 { load(7u32) }\n")
    api.write_text("pub fn load(x:u32) -> u32 { x }\n")
    caller, other = [dict(uri=f.as_uri()) for f in (lib, api)]
    broken = "{- 🍐 \u2028 -} pub fn load(x:bool) -> u32 { 0u32 }\n"
    replies, pushes = session(binary, [
        opened(caller, lib.read_text()), pull(caller, "first"),
        opened(other, broken), pull(caller, "broken"),
        dict(method="textDocument/didClose", params=dict(textDocument=other)),
        pull(caller, "fixed"),
    ])
    assert replies["first"]["result"]["items"] == replies["fixed"]["result"]["items"] == []
    issue, = replies["broken"]["result"]["items"]
    assert issue["code"] == "E2202", issue
    before = units(broken.split("x:bool")[0])
    assert any(label["location"] == dict(**other, range=selection(before, before + 6))
               for label in issue["relatedInformation"]), issue
    assert [(p["version"], p["diagnostics"]) for p in pushes if p["uri"] == caller["uri"]] == [
        (1, []), (1, [issue]), (1, [])]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage1", type=Path, required=True)
    binary = parser.parse_args().stage1.resolve()
    with tempfile.TemporaryDirectory(prefix="luna-editor-") as temp:
        doc = dict(uri=(Path(temp) / "中文 空格.fl").as_uri())
        range_cases(binary, doc)
        review_cases(binary, doc)
        end_cases(binary, doc)
        blocked_cases(binary, doc)
        blocked_cases(binary, doc, cache_dir=Path(temp) / "cache")
        related_cases(binary, Path(temp))
    print("Stage 1 LSP ranges, edit versions, filtering and lifecycle passed")


if __name__ == "__main__":
    main()
