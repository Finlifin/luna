"""Exercise syntax recovery, edits and module boundaries through the Stage-1 CLI."""

import argparse
import json
import shutil
import tempfile
from pathlib import Path

from diagnostics_e2e import NEO, execute, schema


def run(binary, root):
    package = root / "syntax"
    entry = package / "src/lib.fl"
    first = entry.with_name("first.fl")
    second = entry.with_name("second.fl")
    entry.parent.mkdir(parents=True)
    shutil.copyfile(NEO / "driver/fixtures/wave6_query/package.fl", package / "package.fl")
    entry.write_text("pub mod first;\npub mod second;\n")
    second.write_text("pub fn other() {}\n")

    def check(*flags, valid=False):
        result = execute(binary, "check", package, "--format", "json", "--color", "never", "-j", "2", *flags)
        report = json.loads(result.stdout)
        schema(report)
        assert result.returncode == int(not valid), report
        assert report["ok"] == valid
        assert all(d["code"] != "E4004" for d in report["diagnostics"]), report
        return report

    def expect(source, code):
        first.write_text(source)
        report = check()
        schema(report, source)
        assert report["error_count"] == 1, report
        diag, = report["diagnostics"]
        assert diag["code"] == code and diag["file"] == str(first), diag
        if code.startswith("E1"):
            # The single-file frontend also sees the scanner's diagnostics.
            # A recovered token must not cause a second parser error there.
            dump = execute(binary, "dev", "dump", "ast", first, "--format", "json", "--color", "never")
            parsed = json.loads(dump.stdout)
            schema(parsed, source, "dev dump")
            assert dump.returncode == 1 and parsed["error_count"] == 1, parsed
            single, = parsed["diagnostics"]
            for key in ("code", "message", "primary_span", "suggestions"):
                assert single[key] == diag[key], (key, single, diag)
        return diag

    def repair(source, code, original, expected, applicability="maybe-incorrect"):
        diag = expect(source, code)
        edit, = diag["suggestions"]
        assert edit["applicability"] == applicability, edit
        assert edit["replacement"] == expected, edit
        span = edit["span"]
        start, end = span["byte_start"], span["byte_end"]
        raw = source.encode()
        assert raw[start:end].decode() == original, edit
        fixed = raw[:start] + expected.encode() + raw[end:]
        first.write_bytes(fixed)
        assert not check(valid=True)["diagnostics"], fixed

    repair("pub fn take(x:u32) => u32 { x }", "E2006", "=>", "->")
    repair("pub fn run() -> bool => true;", "E2006", "=>", "=")
    repair("pub fn p(x:u32, y:u32) -> bool { x == 0u32 || y > 0u32 }",
           "E2006", "||", "or", "machine-applicable")
    repair("pub fn q(x:bool, y:bool) -> bool { x&&y }", "E2006", "&&", " and ", "machine-applicable")
    repair("pub fn f(x:u32; y:u32) -> u32 { x }", "E2004", ";", ",")
    repair("pub fn f(x:u32， y:u32) -> u32 { x }", "E1007", "，", ",")
    repair("pub fn f() -> u32 { let x：u32 = 1u32; x }", "E1007", "：", ":")
    repair("pub fn f() -> u32 { let x = 1u32； x }", "E1007", "；", ";")
    repair('fn log(text:str, n:u32) {}\npub fn f() {\n    log("你好, 2u32);\n}\n',
           "E1001", "", '"')
    repair("pub fn f(x:bool) -> bool { !x and true }", "E2002", "!", "not ")
    repair("pub fn f(x:u32, y:u32) -> bool { if x<y { true } else { false } }",
           "E2005", "<", " < ")
    repair("pub fn f() -> u32 { let x = 1u32, x }", "E2004", ",", ";")
    repair("pub fn f() -> u32 { let x == 1u32; x }", "E2001", "==", "=")
    repair("pub fn f(x:bool) -> u32 { return 1u32 if x; 0u32 }", "E2001", "if", "while")
    repair("pub fn f(x:bool) -> bool { x match { true -> false, false => true } }",
           "E2001", "->", "=>")
    repair("pub fn f(x:bool) -> bool { x match { true => false; false => true } }",
           "E2004", ";", ",")
    repair("pub fn f(x:u32) -> u32 { x } pub fn g() -> u32 { f(1u32+2u32) }",
           "E2005", "+", " + ")
    repair("pub fn f(x:u32) -> u32 { x } pub fn g() -> u32 { f(1u32] }",
           "E2003", "]", ")")
    # The outer call owns the ')' after the inner '['. Insert before it.
    nested = expect("pub fn f() { g([1u32); }", "E2003")
    edit, = nested["suggestions"]
    assert edit["replacement"] == "]" and edit["span"]["byte_start"] == edit["span"]["byte_end"]
    assert any(not label["is_primary"] for label in nested["labels"])
    bad = "pub fn f() -> u32 {\n    let x = 1u32\n    x\n}\n"
    repair(bad, "E2004", "", ";")

    # Independent declarations after a broken signature must survive recovery.
    first.write_text("pub fn f(x:u32) => u32 { x }\n" + bad.replace("f()", "g()"))
    ds = check()["diagnostics"]
    assert [(d["code"], d["span"]["line"]) for d in ds] == [("E2006", 1), ("E2004", 3)], ds

    for inner, depth in (("{- nested -}", 1), ("{- nested", 2)):
        source = "-- α\r\n{- outer\n" + inner + "\npub fn hidden() {}\n"
        diag = expect(source, "E1003")
        assert not diag["suggestions"], diag
        assert any(str(depth) in note for note in diag["notes"]), diag
        span = diag["span"]
        assert source.encode()[span["byte_start"]:span["byte_end"]] == b"{-"
        assert (span["line"], span["col"]) == (2, 1)

    # Check the role of a misspelled import. A value cannot be used
    # where a module or a nominal container is required.
    missing = expect("fn search() {} use serch.query;", "E4008")
    assert not missing["suggestions"]
    repair("mod search { pub fn query() {} } use serch.query;", "E4008", "serch", "search")

    # Two damaged sibling modules, then incremental repairs to each in turn.
    first.write_text(bad)
    second.write_text(bad.replace("f()", "g()"))
    both = check()["diagnostics"]
    assert [(d["code"], d["file"]) for d in both] == [("E2004", str(first)), ("E2004", str(second))], both
    one = check("--max-diagnostics", "1")
    assert one["error_count"] == 2 and one["truncated_count"] == 1, one
    assert one["diagnostics"] == both[:1]
    first.write_text("pub fn f() {}")
    remaining, = check()["diagnostics"]
    assert remaining["file"] == str(second) and remaining["code"] == "E2004"
    second.write_text("pub fn g() {}")
    check(valid=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage1", required=True, type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="luna-syntax-ux-") as temp:
        run(args.stage1.resolve(), Path(temp))
    print("Stage-1 syntax repairs, lexical ranges and sibling diagnostics passed.")
