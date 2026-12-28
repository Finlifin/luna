#!/usr/bin/env python3
"""Exercise diagnostic selection, blocked analysis and repair on a Stage 1 CLI."""

import argparse
import json
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[2]


def exercise(binary, directory):
    path = directory / "input.fl"
    cache = directory / "cache"

    def check(source, fmt="json", *options, success=False, jobs=2):
        path.write_bytes(source.encode())
        command = [binary, "check", path, "--format", fmt, "--no-ansi", "--cache-dir", cache,
                   "-j", str(jobs), *options]
        proc = subprocess.run(command, cwd=ROOT, stdin=subprocess.DEVNULL,
                              capture_output=True, timeout=120)
        assert proc.returncode == (0 if success else 1), (command, proc.stderr[:1000], proc.stdout[:1000])
        if fmt in {"text", "concise"}:
            assert b"\x1b" not in proc.stderr
            return proc.stderr.decode()
        assert not proc.stderr, proc.stderr[:1000]
        if fmt == "jsonl":
            return [json.loads(line) for line in proc.stdout.splitlines()]
        return json.loads(proc.stdout)

    # Recovery can diagnose an independent body, but cannot certify the module.
    problem = "const A: u32 = B;\nconst B: u32 = A;\nfn run() -> bool { 42u32 }\n"
    for jobs in (1, 4):
        report = check(problem, jobs=jobs)
        assert not report["ok"] and report["incomplete"] == {
            "blocked_at": "constant and generator initialization",
            "body_pass_started": False,
            "recovery_attempted": 1,
            "recovery_blocked": 0,
            "entry": str(path),
        }, report
        assert [d["code"] for d in report["diagnostics"]] == ["E9001", "E2202"]
        assert report["diagnostics"][1]["primary_span"]["line"] == 3
        stream = check(problem, "jsonl", "--max-diagnostics", "0", jobs=jobs)
        assert len(stream) == 1 and stream[0]["incomplete"] == report["incomplete"]
        assert stream[0]["error_count"] == stream[0]["truncated_count"] == 2
        for fmt in ("text", "concise"):
            output = check(problem, fmt, jobs=jobs)
            assert "Check incomplete" in output and "body pass did not run" in output
            assert "E9001" in output and "E2202" in output and str(path) in output
            assert "Partial diagnostics" in output
        # A transitive reader of a failed constant must not be probed.
        dependent = problem + "const C: u32 = A;\nfn reader() -> bool { C }\n"
        partial = check(dependent, jobs=jobs)
        assert partial["incomplete"]["recovery_attempted"] == 1
        assert partial["incomplete"]["recovery_blocked"] == 1
        # An additional reader can change the DFS entry edge of the same cycle.
        cycle, independent = partial["diagnostics"]
        assert cycle["code"] == "E9001" and cycle["primary_span"]["line"] in (1, 2)
        assert sorted(label["span"]["line"] for label in cycle["labels"]) == [1, 2]
        assert independent == report["diagnostics"][1]
        resumed = problem.replace("= B;", "= 1u32;")
        report = check(resumed, jobs=jobs)
        assert "incomplete" not in report and [d["code"] for d in report["diagnostics"]] == ["E2202"]
        assert [d["code"] for d in check(dependent.replace("= B;", "= 1u32;"),
                                        jobs=jobs)["diagnostics"]] == ["E2202", "E2202"]
        report = check(resumed.replace("42u32", "true"), success=True, jobs=jobs)
        assert report["ok"] and "incomplete" not in report and not report["diagnostics"]

    mixed = ("fn unused(x: bool) -> u32 { x match { true => 1u32, false => 2u32, _ => 0u32 } }\n"
             "fn bad() -> bool { 42u32 }\n"
             "fn independent() -> bool { 43u32 }\n")
    original = check(mixed)
    assert [d["code"] for d in original["diagnostics"]] == ["W2302", "E2202", "E2202"]
    options = ("--errors-first", "--max-diagnostics", "1")
    selected = check(mixed, "json", *options)
    assert selected["diagnostics"] == original["diagnostics"][1:2]
    assert (selected["error_count"], selected["warning_count"], selected["truncated_count"]) == (2, 1, 2)
    record, summary = check(mixed, "jsonl", *options)
    assert record["code"] == "E2202" and record["primary_span"]["line"] == 2
    assert summary["error_count"] == 2 and summary["truncated_count"] == 2
    for fmt in ("text", "concise"):
        visible = check(mixed, fmt, *options)
        assert "W2302" not in visible and visible.count("E2202") == 1 and "2 more" in visible
    assert check(mixed)["diagnostics"] == original["diagnostics"]
    focused = ("--diagnostic-focus", str(path), "--diagnostic-line", "3")
    assert check(mixed, "json", *focused, "--max-diagnostics", "1")["diagnostics"] == original["diagnostics"][2:]
    assert check(mixed, "json", *focused)["diagnostics"] == original["diagnostics"][::-1]
    assert check(mixed, "json", "--diagnostic-focus", str(path), "--diagnostic-line", "1",
                 "--max-diagnostics", "1")["diagnostics"] == original["diagnostics"][1:2]
    # Deleting a branch leaves the primary span on the match above the edit.
    deletion = ("fn bad() -> bool { 42u32 }\n\n\n"
                "fn pick(flag: bool) -> u32 {\n"
                "    flag match {\n        true => 1u32,\n\n    }\n}\n")
    nearby = check(deletion, "json", "--diagnostic-focus", str(path), "--diagnostic-line", "7",
                   "--max-diagnostics", "1")
    assert nearby["error_count"] == 2 and nearby["truncated_count"] == 1
    assert nearby["diagnostics"][0]["code"] == "E2301"
    assert nearby["diagnostics"][0]["primary_span"]["line"] == 5
    tie = check(mixed.replace("fn independent", "\nfn independent"), "json", *focused)
    assert [d["primary_span"]["line"] for d in tie["diagnostics"]] == [2, 4, 1]
    remaining = check(mixed.replace("42u32", "true"), "json", "--errors-first")
    assert [d["code"] for d in remaining["diagnostics"]] == ["E2202", "W2302"]
    assert remaining["diagnostics"][0]["primary_span"]["line"] == 3

    for ending in ("\n", "\r\n", "\r"):
        text = "fn unclosed() { {- 未关闭😀" + ending
        report = check(text)
        comment = next(d for d in report["diagnostics"] if d["code"] == "E1003")
        span = comment["primary_span"]
        assert text.encode()[span["byte_start"]:span["byte_end"]] == b"{-"
        for tip in comment["suggestions"]:
            assert tip["applicability"] != "machine-applicable"
        unclosed = 'fn unclosed() -> str { "水😀"' + ending
        report = check(unclosed)
        delimiter = next(d for d in report["diagnostics"] if d["code"] == "E2003")
        span = delimiter["primary_span"]
        assert (span["line"], span["col"], span["byte_start"]) == (2, 1, len(unclosed.encode()))
        assert check(unclosed + "}\n", success=True)["ok"]


def packages(binary, root):
    app, dep = root / "app", root / "dep"
    for folder in (app, dep):
        (folder / "src").mkdir(parents=True)
        dependency = ', dependencies: { dep: { path: "../dep" } }' if folder == app else ""
        (folder / "package.fl").write_text(
            'pub const PACKAGE = { name: "' + folder.name +
            '", version: "0.1.0", namespace: "diagnostics", entry: "src/lib.fl"' + dependency + ' }\n')
    upstream, local, sibling = dep / "src/lib.fl", app / "src/lib.fl", app / "src/sibling.fl"
    upstream.write_text("pub fn broken() -> bool { 1u32 }\n")
    local.write_text("pub mod sibling;\npub fn local() -> bool { 2u32 }\n")
    sibling.write_text("pub fn another() -> bool { 3u32 }\n")

    def run(fmt, *args, rc=1):
        proc = subprocess.run([binary, "check", app, "--format", fmt, "--no-ansi",
                               "--cache-dir", root / "cache", *args], cwd=ROOT, capture_output=True,
                              stdin=subprocess.DEVNULL, timeout=120)
        assert proc.returncode == rc, (proc.returncode, proc.stderr[:500])
        if fmt == "json" and rc != 2:
            return json.loads(proc.stdout)
        if fmt == "jsonl":
            return [json.loads(line) for line in proc.stdout.splitlines()]
        return proc.stderr.decode()

    canonical = run("json")
    records = canonical["diagnostics"]
    assert [Path(d["primary_span"]["file"]) for d in records] == [upstream, local, sibling]
    assert run("json", "--diagnostic-order", "target")["diagnostics"] == records[1:] + records[:1]
    one = ("--max-diagnostics", "1")
    focus = ("--diagnostic-focus", str(sibling))
    for fmt in ("text", "concise"):
        assert str(local) in run(fmt, *one)
        assert str(upstream) in run(fmt, "--diagnostic-order", "source", *one)
        output = run(fmt, *focus, *one)
        assert str(sibling) in output and str(upstream) not in output and "2 more" in output
    for jobs in ("1", "4"):
        limited = run("json", *focus, *one, "-j", jobs)
        assert limited["diagnostics"] == records[2:]
        assert (limited["error_count"], limited["truncated_count"]) == (3, 2)
        first, summary = run("jsonl", *focus, *one, "-j", jobs)
        assert first["primary_span"] == records[2]["primary_span"] and summary["truncated_count"] == 2
    assert run("json", *focus)["diagnostics"] == [records[2], records[1], records[0]]
    assert run("json")["diagnostics"] == records
    run("json", "--diagnostic-order", "unknown", rc=2)
    run("json", "--diagnostic-order", "source", *focus, rc=2)
    run("json", "--diagnostic-line", "1", rc=2)
    for bad in ("0", "-1", "a", "18446744073709551616"):
        run("json", *focus, "--diagnostic-line", bad, rc=2)

    # With the prerequisite broken, both target files still have actionable errors.
    upstream.write_text("const A: u32 = B;\nconst B: u32 = A;\n")
    failed = run("json", *focus)
    assert [d["code"] for d in failed["diagnostics"]] == ["E2202", "E2202", "E9001"], failed
    assert failed["incomplete"]["recovery_attempted"] == 2
    assert not failed["incomplete"]["body_pass_started"]
    upstream.write_text("pub fn broken() -> bool { true }\n")
    resumed = run("json")
    assert "incomplete" not in resumed and resumed["diagnostics"] == records[1:]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage1", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="luna-diagnostic-ux-") as tmp:
        exercise(args.stage1.resolve(), Path(tmp))
        packages(args.stage1.resolve(), Path(tmp))
    print("Stage 1 diagnostic selection, barriers, and positions passed.")
