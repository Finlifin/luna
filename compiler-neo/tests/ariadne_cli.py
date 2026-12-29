#!/usr/bin/env python3
"""Render real Stage 1 diagnostic records using Stage 0's Ariadne 0.5.1."""
import argparse
import difflib
import json
import os
from pathlib import Path
import subprocess
import tempfile

from ariadne_parity import metadata_flags, parity

ROOT = Path(__file__).resolve().parents[2]
# A zero-width edit, related sites, independent failures, Unicode, warning,
# ownership transfer and a cross-file call with an earlier declaration.
CASES = [
    ("E2004", "fn run() { let x = 1u32\n let y = 2u32; }"),
    ("E2003", 'fn run() -> str { "水😀"\r\n'),
    ("E1003", "fn run() { {- 开始 {- nested -}😀\n"),
    ("E9001", "const A: u32 = B;\nconst B: u32 = A;"),
    ("E2202", "fn f() -> bool { 1u32 }\nfn g() -> bool { 2u32 }"),
    ("W2302", "fn f(x:bool) -> u32 { x match { true => 1u32, false => 2u32, _ => 0u32 } }"),
    ("E7402", "struct Pt { x:u32 } fn run(x:Pt) -> Pt { let y = x; x }"),
    ("E2202", 'mod api;\nfn run() -> bool { api.check(.seed = "36") }'),
]


def quote(text):
    return json.dumps(text, ensure_ascii=False)


def rust_span(span):
    return f'({quote(span["file"])}, {span["byte_start"]}..{span["byte_end"]})'


def oracle(diag, files):
    primary = diag["primary_span"]
    kind, ink = {"error": ("Error", "Red"), "warning": ("Warning", "Yellow")}[diag["severity"]]
    sources = ", ".join(f"({quote(path)}, {quote(text)})" for path, text in files.items())
    lines = [
        f'Report::build(ReportKind::{kind}, {rust_span(primary)})',
        '.with_config(Config::default().with_index_type(IndexType::Byte).with_color(color))',
        f'.with_code({quote(diag["code"])}).with_message({quote(diag["message"])})',
    ]
    # Ariadne displays files in first-label order. The primary file always
    # participates, even when its only label is an implicit underline.
    main, related = [], []
    for label in diag["labels"]:
        dest = main if label["is_primary"] and label["span"] == primary else related
        dest.append(label)
    if not main:
        main.append({"span": primary, "message": None, "is_primary": True})
    for item in main + related:
        color = ink if item["is_primary"] else "Cyan"
        label = f'Label::new({rust_span(item["span"])}).with_color(Color::{color})'
        if item["is_primary"]:
            label += ".with_priority(1)"
        if item["message"] is not None:
            label += f'.with_message({quote(item["message"])})'
        lines.append(f".with_label({label})")
    for field, method in (("helps", "help"), ("notes", "note")):
        lines.extend(f".with_{method}({quote(text)})" for text in diag[field])
    lines.append(f".finish().write_for_stdout(sources([{sources}]), std::io::stdout()).unwrap();")
    return "\n".join(lines)


def compare(stage1, cache, work):
    binary, source, module = work / "oracle", work / "lib.fl", work / "api.fl"
    env = dict(os.environ, CLICOLOR_FORCE="1")
    for key in ("NO_COLOR", "CLICOLOR"):
        env.pop(key, None)
    module.write_text("pub fn check(seed:u64) -> bool { seed == 0u64 }")
    reports, plain = [], bytearray()
    terminal = {False: bytearray(), True: bytearray()}
    for code, text in CASES:
        source.write_bytes(text.encode())

        def check(*args):
            result = subprocess.run([stage1, "check", source, "--no-cache", "-j", "1", *args],
                                    env=env, cwd=ROOT, capture_output=True, timeout=30)
            assert result.returncode == int(code.startswith("E")), (code, result.stderr[:500])
            return result

        records = json.loads(check("--format", "json").stdout)["diagnostics"]
        assert records and records[0]["code"] == code, (code, records)
        for diag in records:
            reports.append(oracle(diag, {str(source): text, str(module): module.read_text()}))
            plain.extend(diag["rendered"].encode())
        for color in terminal:
            result = check(*([] if color else ["--color", "never"]))
            # Timing, counts and analysis progress are CLI summaries outside
            # the Ariadne report. Keep every byte of the actual report.
            for line in result.stderr.splitlines(keepends=True):
                if line.startswith((b"check:", b"Check incomplete")):
                    break
                terminal[color].extend(line)
    program = work / "oracle.rs"
    program.write_text("use ariadne::*;\nfn main() {\nlet color = std::env::args().len() > 1;\n"
                       + "\n".join(reports) + "\n}\n")
    flags = metadata_flags(parity.rust_flags)(cache)
    subprocess.run(["rustc", "--edition=2021", *flags, program, "-o", binary], check=True, timeout=90)
    assert b"\x1b[" in terminal[True] and b"\x1b[" not in plain
    assert terminal[False] == plain, "JSON rendered and plain CLI output diverged"
    for color, actual in terminal.items():
        expected = subprocess.check_output([binary] + (["color"] if color else []), env=env, timeout=30)
        if actual != expected:
            diff = difflib.unified_diff(expected.decode().splitlines(True), actual.decode().splitlines(True),
                                        "Ariadne", "Stage 1")
            raise AssertionError("".join(diff)[:3000])
        print(f"{len(reports)} Stage 1 reports matched Ariadne byte for byte, color={color}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage1", required=True, type=Path)
    parser.add_argument("--cache", default=ROOT / "target/cargo/release", type=Path)
    opts = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="luna-render-") as tmp:
        compare(opts.stage1.resolve(), opts.cache.resolve(), Path(tmp))
