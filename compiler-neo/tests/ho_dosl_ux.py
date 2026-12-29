#!/usr/bin/env python3
"""Check HO-DOSL reports and apply their edits to real Stage 1 sources."""

import argparse
import json
from pathlib import Path
import re
import tempfile
from textwrap import dedent

from diagnostics_e2e import execute, schema
from editor_ux import actions, opened, pull, quickfix, selection, session


def exercise(binary, root):
    path = root / "case.fl"
    cache = root / "cache"

    def check(text, code=None):
        text = dedent(text).strip() + "\n"
        path.write_text(text)
        args = ["--sysroot", "library"] if "use std." in text else []
        result = execute(binary, "check", path, *args, "--cache-dir", cache,
                         "--format", "json", "--color", "never", "-j", "4",
                         timeout=240 if args else 90)
        report = json.loads(result.stdout)
        schema(report, text)
        assert result.returncode == int(code is not None), report
        if code is None:
            assert report["ok"] and not report["diagnostics"], report
            return
        issue, = report["diagnostics"]
        assert issue["code"] == code, issue
        # Include related labels, terminal output and editor replacements.
        assert not re.search(r"\b\w+\.\d+\.\*|\bparam #\d+|\blocal %", json.dumps(issue)), issue
        primary = [label for label in issue["labels"] if label["is_primary"]]
        assert primary, issue
        return issue

    def apply(issue, expected):
        assert len(issue["suggestions"]) == 1, issue
        edit, = issue["suggestions"]
        assert edit["applicability"] == "maybe-incorrect" and edit["replacement"] == expected, edit
        raw = path.read_bytes()
        span = edit["span"]
        changed = raw[:span["byte_start"]] + expected.encode() + raw[span["byte_end"]:]
        check(changed.decode())

    def snippet(span):
        return path.read_bytes()[span["byte_start"]:span["byte_end"]].decode()

    swapped = """
        pub fn apply(p: *u32, q: *u32, f: fn(*u32, *u32))
        where outcomes f(p, q)'call_outcomes
        {
            f(q, p);
        }
    """
    issue = check(swapped, "E7301")
    assert snippet(issue["primary_span"]) == "q", issue
    assert "call_outcomes" in issue["message"] and "system()" not in issue["rendered"]
    assert any("`p`" in l["message"] for l in issue["labels"] if l["is_primary"])
    check(swapped.replace("f(q, p);", "f(p, q);"))
    # A different authorized invocation must win over an earlier mismatch.
    alternatives = swapped.replace("'call_outcomes", "'call_outcomes and f(q, p)'call_outcomes")
    check(alternatives)
    issue = check(alternatives.replace("f(q, p);", "f(p, p);"), "E7301")
    assert "any declared" in issue["message"] and "system()" not in issue["rendered"]

    for outcomes in ("read(p)", "g(p)'call_outcomes"):
        source = f"""
            pub fn apply(p: *u32, f: fn(*u32), g: fn(*u32))
            where outcomes {outcomes}
            {{
                f(p);
            }}
        """
        issue = check(source, "E7301")
        assert "f(p)'call_outcomes" in issue["helps"][0] and "system()" not in issue["rendered"], issue
        check(source.replace(outcomes, "f(p)'call_outcomes"))
    direct = """
        pub fn io() where outcomes system() {}
        pub fn run() where outcomes empty_effect() { io(); }
    """
    issue = check(direct, "E7301")
    assert "system()" in issue["message"] and "call_outcomes" not in issue["rendered"], issue

    projected = """
        fn wrap(p: *u32, first: fn(*u32), second: fn(*u32))
        where outcomes first(p)'call_outcomes and second(p)'call_outcomes
        {
            first(p);
            second(p);
        }
        pub fn observe(p: *u32)
        where outcomes read(p)
        {
            let n = p.*;
        }
        pub fn touch(p: *u32)
        where outcomes write(p)
        {
            p.* = 1u32;
        }
        pub fn run(p: *u32)
        where outcomes read(p)
        {
            wrap(p, observe, touch);
        }
    """
    for arguments in ("observe, touch", "touch, observe"):
        source = projected.replace("observe, touch", arguments)
        issue = check(source, "E7301")
        assert "write(p)" in issue["message"]
        via, = [l for l in issue["labels"] if "inherits" in l["message"]]
        assert snippet(via["span"]) == "touch" and "`wrap`" in via["message"], issue
        prefix, run = source.split("pub fn run")
        check(prefix + "pub fn run" + run.replace("read(p)", "read(p) and write(p)"))

    drop = "pub fn discard(x: T) where T, outcomes empty_effect() {}"
    issue = check(drop, "E7301")
    assert "x'drop_outcomes" in issue["rendered"] and "system()" not in issue["rendered"]
    check(drop.replace("empty_effect()", "x'drop_outcomes"))

    bound = """
        pub fn apply(p: *u32, f: fn(*u32) -> *u32) -> &f(p)'call_view *u32
        where outcomes f(p)'call_outcomes
        {
            p
        }
    """
    issue = check(bound, "E7304")
    assert not issue["suggestions"] and any("f(p)'call_view" in l["message"] for l in issue["labels"])
    check(bound.replace("    p\n", "    f(p)\n"))

    issue = check("pub fn borrow(p: *u32) -> *u32 { p }", "E7304")
    apply(issue, "&p ")
    issue = check("""
        struct Pair { a: *u32, b: *u32 }
        pub fn take(p: Pair) -> &p.a *u32 { p.b }
    """, "E7304")
    apply(issue, "&p.b ")
    view = """
        use std.prelude.*;
        pub fn expose(data: *Vec<u32>) -> Slice<u32> {
            data.as_slice()
        }
    """
    issue = check(view, "E7304")
    assert snippet(issue["primary_span"]) == "data.as_slice()"
    apply(issue, "&data.buffer() ")

    custom = """
        struct Data { ptr: *u32 }
        impl Data {
            pub spec fn storage(*self) -> MemoryView { self.ptr.*'refcell }
            pub fn select(*self) -> &self.storage() ?*u32 { null }
        }
        pub fn forward(x: *Data, y: *Data) -> &y.storage() ?*u32 {
            x.select()
        }
    """
    issue = check(custom, "E7304")
    assert "x.storage()" in issue["message"] and "y.storage()" in issue["rendered"]
    assert "x.ptr" not in issue["message"]
    doc = {"uri": path.as_uri()}
    insert = selection(path.read_text().splitlines()[5].index("&y.storage()"), line=5)
    use = selection(4, 14, line=6)
    replies, _ = session(binary, [
        opened(doc, path.read_text()), pull(doc, "problem"),
        actions(doc, "use", use), actions(doc, "signature", insert),
        actions(doc, "unrelated", selection(4, line=2)),
    ])
    item, = replies["problem"]["result"]["items"]
    assert item["range"] == use and item["code"] == "E7304", item
    for key in ("use", "signature"):
        action = quickfix(replies[key], doc, 1, insert, "&x.storage() ")
        assert action["title"].startswith("Review") and not action.get("isPreferred")
    assert not replies["unrelated"]["result"]
    apply(issue, "&x.storage() ")

    borrow = """
        use std.prelude.*;
        struct Store { entries: Vec<u32> }
        fn first(s: *Store) -> u32 {
            let slice = s.entries.as_slice();
            s.entries.push(7u32);
            slice[0].*
        }
    """
    issue = check(borrow, "E7302")
    assert "s.entries.buffer()" in issue["message"] and "killed" not in issue["rendered"]
    assert issue["primary_span"]["line"] == 6
    assert any(l["span"]["line"] == 4 and "created" in l["message"] for l in issue["labels"])
    assert any(l["span"]["line"] == 5 and "push" in l["message"] for l in issue["labels"])
    check(borrow.replace("let slice = s.entries.as_slice();", "").replace(
        "slice[0]", "s.entries.as_slice()[0]"))
    effect = check(borrow.replace("fn first", "pub fn first"), "E7301")
    assert "invalidate" in effect["message"] and not effect["suggestions"]

    alias = """
        use std.prelude.*;
        fn append(dst: *Vec<u32>, input: Slice<u32>)
        where requires separated(dst.buffer(), input)
        {
            dst.reserve(input.len());
            for i in 0usize..input.len() { dst.push(input[i].*); }
        }
        pub fn run() {
            var out = Vec<u32>.new();
            out.push(1u32);
            append(out.ref, out.as_slice());
        }
    """
    issue = check(alias, "E7307")
    assert {"out.ref", "out.as_slice()"} <= {snippet(l["span"]) for l in issue["labels"]}, issue
    assert "share storage" in issue["message"]
    check(alias.replace("out.as_slice()", "[42u32].as_slice()"))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage1", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="luna-ho-dosl-") as tmp:
        exercise(args.stage1.resolve(), Path(tmp))
    print("Stage 1 HO-DOSL source views, callback inputs, separation and repairs passed.")
