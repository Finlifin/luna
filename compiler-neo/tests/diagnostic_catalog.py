#!/usr/bin/env python3
"""Check the actual Rust catalog against the Flurry registry and public CLI."""
import argparse
from collections import Counter
import json
from pathlib import Path
import re
import subprocess
import tempfile

NEO = Path(__file__).resolve().parents[1]
ROOT = NEO.parent
ORACLE = ROOT / "target/release/luna"


def production(file):
    # Discard test-only files, then skip *only* top-level test declarations.
    # Mixed sources may contain implementation after an inline test.
    if file.stem == "tests" or file.stem.endswith("_tests"):
        return ""
    text = file.read_text()
    # Strip character literals before interpreting a double quote as the
    # beginning of a string. A bare apostrophe can also start a take view.
    text = re.sub(r"""'(?:[^'\\\n]|\\.)'|"(?:[^"\\\n]|\\.)*"|--[^\n]*|\{-[\s\S]*?-\}""", " ", text)
    return re.sub(r"(?ms)^test\s[^\n]*\{.*?^\}", "", text)


def verify_static():
    rust = (ROOT / "compiler/luna/src/agent/explain.rs").read_text()
    catalog = re.findall(r'^\s*code: "([EW]\d{4})",', rust, re.M)
    assert len(set(catalog)) == len(catalog) == 188
    registry = (NEO / "base/src/diag_codes.fl").read_text()
    defs = re.findall(
        r"pub const ([EW]\d{4}): DiagCode = DiagCode\s*\{\s*"
        r"prefix: \.(error|warning)_code,\s*number: (\d+)u16", registry)
    assert Counter(code for code, _, _ in defs) == Counter(catalog)
    for code, prefix, number in defs:
        assert prefix[0].upper() + number == code, code
    index = NEO / "driver/src/explain.fl"
    entries = re.findall(r"code: diag_codes\.([EW]\d{4}),", index.read_text())
    assert entries == catalog, "missing, extra or reordered explain entries"
    references = set()
    enrichers = {pkg: set() for pkg in ("lex", "syntax", "resolve", "hir", "elab", "verify", "fcu")}
    for file in sorted(NEO.glob("*/src/**/*.fl")):
        if file == index or file.name == "diag_codes.fl":
            continue
        body = production(file)
        assert not re.search(r"\bruntime_abort\s*\(|\bpub\s+use\b[^;\n]*\.\*", body), file
        assert "TODO(luna-impl)" not in file.read_text(), file
        assert not re.search(r"\bDiagCode\s*\.\s*new\b|\bDiagCode\s*\{\s*(?:prefix|number):", body), file
        assert not re.search(r"\b(?:4101|4201|5[12]\d\d|7601)u16\b", body), file
        used = set(re.findall(r"\bdiag_codes\.([EW]\d+)\b", body))
        assert used <= set(catalog), (file, used - set(catalog))
        references.update(used)
        pkg = file.relative_to(NEO).parts[0]
        if pkg in enrichers:
            enrichers[pkg].update(re.findall(r"\btry_add_(label|help|note|suggestion)\(", body))
    for pkg, methods in enrichers.items():
        assert methods == {"label", "help", "note", "suggestion"}, (pkg, methods)
    buckets = Counter(code[:2] for code in references)
    assert buckets.keys() == {code[:2] for code in catalog}, buckets
    concrete = {code for code in catalog if not code.endswith("000")}
    missing = sorted(concrete - references)
    print(f"Catalog {len(entries)}. Production references {len(concrete & references)}/{len(concrete)} concrete rules.")
    print("Referenced buckets", dict(sorted(buckets.items())))
    if missing:
        print("No production reference:", ", ".join(missing))
    return missing


def explain(binary, *args):
    parsed = json.loads(subprocess.check_output(
        [binary, "explain", *args, "--format", "json"], cwd=ROOT, timeout=30))
    if isinstance(parsed, dict) and parsed.get("command") == "explain" and "data" in parsed:
        return parsed["data"]
    return parsed


def check_examples(stage1, directory, entry):
    code = entry["code"]
    bad, good = entry["bad_example"], entry["good_example"]
    # Good-only illustrations such as an allocator-dependent method
    # signature require their surrounding declarations.
    if bad is None:
        return False
    assert bad and good, (code, "missing repair")
    source = directory / f"{code}.fl"
    for text, broken in ((bad, True), (good, False)):
        source.write_text(text)
        proc = subprocess.run(
            [stage1, "check", source, "--format", "json", "--no-cache", "-j", "1"],
            stdin=subprocess.DEVNULL, cwd=ROOT, timeout=30, capture_output=True)
        assert proc.returncode == int(broken and code.startswith("E")), (code, text, proc.stderr[:500])
        report = json.loads(proc.stdout)
        observed = {diag["code"] for diag in report["diagnostics"]}
        assert observed == ({code} if broken else set()), (code, text, observed)
        assert not report["truncated_count"]
    return True


def compare_cli(stage1):
    expected = explain(ORACLE, "--list")
    assert explain(stage1, "--list") == expected
    for stage in sorted({item["stage"] for item in expected["codes"]}):
        args = ["--list", "--stage", stage]
        assert explain(stage1, *args) == explain(ORACLE, *args), stage
    pairs = 0
    with tempfile.TemporaryDirectory(prefix="luna-explain-") as directory:
        for item in expected["codes"]:
            code = item["code"]
            entry = explain(stage1, code)
            assert entry == explain(ORACLE, code), code
            pairs += check_examples(stage1, Path(directory), entry)
    print("All 188 entries, examples, related codes and stage filters agree.")
    print(f"Stage 1 reproduced and repaired {pairs} standalone example pairs.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage0", type=Path, default=ORACLE, help="Rust Luna used for reference diagnostics")
    parser.add_argument("--stage1", type=Path)
    parser.add_argument("--require-complete", action="store_true")
    args = parser.parse_args()
    ORACLE = args.stage0.resolve()
    missing = verify_static()
    if args.stage1:
        compare_cli(args.stage1.resolve())
    if args.require_complete and missing:
        raise SystemExit("missing production diagnostic references")
