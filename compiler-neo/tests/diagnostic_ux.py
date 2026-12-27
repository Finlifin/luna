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

    # One failure in a prerequisite wave must not be mistaken for a clean body.
    problem = "const A: u32 = B;\nconst B: u32 = A;\nfn run() -> bool { 42u32 }\n"
    for jobs in (1, 4):
        report = check(problem, jobs=jobs)
        assert not report["ok"] and report["incomplete"] == {
            "blocked_at": "constant and generator initialization",
            "body_pass_started": False,
            "entry": str(path),
        }, report
        assert [d["code"] for d in report["diagnostics"]] == ["E9001"]
        stream = check(problem, "jsonl", "--max-diagnostics", "0", jobs=jobs)
        assert len(stream) == 1 and stream[0]["incomplete"] == report["incomplete"]
        assert stream[0]["error_count"] == stream[0]["truncated_count"] == 1
        for fmt in ("text", "concise"):
            output = check(problem, fmt, jobs=jobs)
            assert "Check incomplete" in output and "body pass did not run" in output
            assert "E9001" in output and str(path) in output
        resumed = problem.replace("= B;", "= 1u32;")
        report = check(resumed, jobs=jobs)
        assert "incomplete" not in report and [d["code"] for d in report["diagnostics"]] == ["E2202"]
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


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage1", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="luna-diagnostic-ux-") as tmp:
        exercise(args.stage1.resolve(), Path(tmp))
    print("Stage 1 diagnostic selection, barriers, and positions passed.")
