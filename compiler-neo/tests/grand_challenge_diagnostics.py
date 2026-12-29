#!/usr/bin/env python3
"""Reproduce Grand Challenge edits on temporary sources using the Stage 1 parser.

These are parse-only checks. Full package checking also depends on the state of
the sysroot, generated declarations and all transitive imports.
"""
import argparse
import json
from pathlib import Path
import tempfile

from diagnostics_e2e import ROOT, check_span, execute

CORPUS = ROOT / "tests/grand_challenge"
DUVAL = "gc_alg_strings/src/alg_014/duval.fl"
GEOMETRY = "gc_alg_geometry/src/alg_025/monotone.fl"
EDITS = [
    ("Arule12", DUVAL, "minimum_rotation(input: str) -> u64 {",
     "minimum_rotation(input: str) => u64 {", "E2006", "->", False),
    ("Asep16", GEOMETRY, "let mid = (lo + width).min(n);",
     "let mid = (lo + width).min(n)", "E2004", ";", False),
    ("Aop09", DUVAL, "if self.width.* == 0u64 or start",
     "if self.width.* == 0u64 || start", "E2006", "or", True),
    ("Aop10", "gc_ds_succinct_text/src/ds_23/partition.fl",
     "== zeros and right ==", "== zeros && right ==", "E2006", "and", True),
    ("Aop14", "gc_ds_persistent/src/ds_17/shape.fl",
     "use std.prelude.*;", "use std::prelude.*;", "E2006", ".", True),
    ("Aop15", GEOMETRY, "Self.monotone(p, face.as_slice()",
     "Self::monotone(p, face.as_slice()", "E2006", ".", True),
]


def exercise(binary, root):
    def parse(path, raw, *, valid):
        path.write_bytes(raw)
        result = execute(binary, "dev", "dump", "ast", path, "--format", "json", "--color", "never")
        assert result.returncode == int(not valid), (path, result.stderr[:500])
        report = json.loads(result.stdout)
        if valid:
            assert report["diagnostics"] == []
        else:
            assert not report["ok"] and not report["truncated_count"]
        return report["diagnostics"]

    for name, relative, original, broken, code, replacement, automatic in EDITS:
        clean = (CORPUS / relative).read_bytes()
        path = root / f"{name}.fl"
        assert clean.count(original.encode()) == 1, (name, "edit anchor changed")
        parse(path, clean, valid=True)
        raw = clean.replace(original.encode(), broken.encode())
        diag, = parse(path, raw, valid=False)
        assert diag["code"] == code and diag["file"] == str(path), (name, diag)
        check_span(diag["primary_span"], raw.decode())
        edit, = diag["suggestions"]
        assert edit["replacement"] == replacement and edit["file"] == str(path), edit
        assert edit["applicability"] == ("machine-applicable" if automatic else "maybe-incorrect")
        span = edit["span"]
        check_span(span, raw.decode())
        repaired = raw[:span["byte_start"]] + edit["replacement"].encode() + raw[span["byte_end"]:]
        assert repaired == clean, name
        parse(path, repaired, valid=True)

    path = root / "Adel05.fl"
    clean = (CORPUS / "gc_ds_succinct_text/src/main.fl").read_bytes()
    assert clean.endswith(b"0i32\n}\n")
    parse(path, clean, valid=True)
    raw = clean[:-2] + b"\n"
    diag, = parse(path, raw, valid=False)
    assert diag["code"] == "E2003"
    fix, = diag["suggestions"]
    assert fix["replacement"] == "}"
    for span in (diag["primary_span"], fix["span"]):
        check_span(span, raw.decode())
        assert span["byte_start"] == span["byte_end"] == len(raw)
    parse(path, raw + fix["replacement"].encode(), valid=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage1", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="luna-gc-diagnostics-") as tmp:
        exercise(args.stage1.resolve(), Path(tmp))
    print("Grand Challenge parser regressions passed with all repairs rechecked.")
