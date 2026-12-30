#!/usr/bin/env python3
"""Exercise real CLI and protocol transports on standalone Flurry sources.

Run with --strict to require matching Stage-0 JSON, including early
failures, and a CLI source assertion for every concrete diagnostic code.
"""
import argparse
import json
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

from diagnostic_sources import IIR_REPAIRS, NEGATIVE

NEO = Path(__file__).resolve().parents[1]
ROOT = NEO.parent
ORACLE = ROOT / "target/release/luna"
CASES = {
    "lex": ("E1001", 'fn greeting() -> str { "hello }'),
    "parse2": ("E2006", 'fn f(a:bool, b:bool) -> bool { a && b }'),
    "brace": ("E2003", 'fn f() { let x = 2; if x {'),
    "macro": ("E3004", 'const X: u32 = $missing(1u32);'),
    "resolve": ("E4005", 'fn f(carry:u32) -> u32 { carrx }'),
    "dup": ("E4007", 'fn f() {} fn f() {}'),
    "private": ("E4012", 'mod api { private fn hidden() -> u32 { 1u32 } } use api.hidden; fn use_it() -> u32 { hidden() }'),
    "hir": ("E5011", 'fn add(x: i32, x: i32) -> i32 { x + x }'),
    "ty": ("E2202", 'fn f() -> bool { 1u32 }'),
    "macroctx": ("E2202", 'define wrap(x) { $x } fn f() -> u32 { $wrap(false) }'),
    "branch": ("E2202", """fn accept_u32(x: u32) -> u32 {
    x
}

fn broken_branch_type_assumption(value: T) -> u32 where T {
    inline if T == u32 {
        let _ = accept_u32(value);
    } else {
        return accept_u32(value);
    }

    accept_u32(value)
}"""),
    "multi": ("E2202", """struct Foo { a: u32 }
struct Bar { b: u64 }
fn takes_foo(f: Foo) -> u32 { f.a }
fn takes_str(s: str) -> u32 { 0u32 }
fn multi_err(b: Bar, n: u64) -> u32 {
    let _ = takes_foo(b);
    takes_str(n)
}"""),
    "effect": ("E2243", 'effect ping() -> u32; fn f() -> u32 { ping()# }'),
    "inline": ("E2231", 'comptime fn f(b:bool) -> u32 { inline if b { 1u32 } else { 2u32 } }'),
    "memory": ("E7301", 'pub fn bad(p:*i32) where outcomes read(p) { p.* = 1i32; }'),
    "kill": ("E7302", 'pub fn destroy(p:*u32) where outcomes kill(p) {} fn invalid(n:u32,t:bool) -> u32 { let p = n.ref; if t { destroy(n.ref); } p.* }'),
    "layout": ("E7303", """enum Value { num(i32), flag(bool) }
fn bad_enum() -> i32 {
    var v = Value.num(42i32);
    let p: *i32 = v match {
        .num(n) => n.ref,
        .flag(_) => return 0i32,
    };
    v = Value.flag(true);
    p.*
}"""),
    "reach": ("E7304", 'pub fn bad(a:*i32) -> *i32 { a }'),
    "borrow": ("E7403", "struct Pt { x:u32 } pub fn run(x:Pt) -> Pt { let p = x.ref; x }"),
    "after": ("E7401", "struct Pt { x:u32 } pub fn run(x:Pt) { let v = x; let p = x.ref; }"),
    "double": ("E7402", "struct Pt { x:u32 } pub fn run(x:Pt) -> Pt { let y = x; x }"),
    "partial": ("E7408", "struct Pt { x:u32 } struct Pair { a:Pt, b:Pt } pub fn run(x:Pair) -> Pair { let y = x.a; x }"),
    "dep": ("E7305", "pub fn bad(a:*u32,b:*u32) { let v: &a *u32 = b; }"),
    "move": ("E7402", (NEO / "driver/fixtures/wave4/receiver_move.fl").read_text()),
    "const": ("E9001", 'const A: u32 = B; const B: u32 = A;'),
    "unreachable": ("W2302", 'fn f(x: bool) -> u32 { x match { true => 1u32, false => 2u32, _ => 0u32 } }'),
    "nf2": ("E6001", 'pure comptime fn Identity<T> -> Type { T } fn f(x: Identity<u32>) -> u32 { x }'),
    "decl": ("E8200", """^attrs.abi(.c)
pub fn calculate(value: i32) -> i32;"""),
}

EXTRA = {
    "header": ("E2267", "struct Pair where T, U {}\nfn bad(x:Pair<u32>) {}"),
    "raw_typo": ("E3008", "const welcome = @builtin.str.raa { text };"),
    "raw_open": ("E3018", 'const welcome = @builtin.str.raw { { " }'),
    "cascade": ("E2202", "fn f() -> u32 { let broken:u32 = false; let next = broken; next }"),
    "mutual": ("E2291", """pure comptime fn left(n:u32) -> u32 { right(n) }
pure comptime fn right(n:u32) -> u32 { left(n) }
const result:u32 = left(1u32);"""),
    "recursive_fold": ("E2291", "pure comptime fn step(n:u32) -> u32 { step(n) } fn f() -> u32 { step(1u32) }"),
    "condition": ("W2901", "fn f(a:bool)->bool { if (a) { true } else { false } }"),
    "unicode": ("E4005", 'fn f(carry: u32) -> u32 { let _ = "🍐"; carrx }'),
    "port": ("E2401", "comptime fn bad() -> <t: Type |- u32> { '(1u32) }"),
    "missing": ("E2402", "comptime fn read() -> <x:u32 |- u32> { '(x) } fn use_it() -> u32 { ~<read()> }"),
    "extra": ("E2403", "comptime fn read() -> <x:u32 |- u32> { '(x) } fn use_it(n:u32) -> u32 { ~[y = n]<read()> }"),
    "binder": ("E2404", "comptime fn wrong() -> <u32 -| y:u32> { '<x> }"),
    "splice": ("E2405", "comptime fn grab() -> <u32 -| y:u32> { '<y> } comptime fn bad(x:u32) -> u32 { x match { ~[y = n]<grab()> => n, } }"),
}
REPORT = set("schema_version kind command ok error_count warning_count truncated_count elapsed_ms".split())
RECORD = set("code code_num stage severity message file span primary_span labels notes helps suggestions rendered".split())
SPAN = set("file line col end_line end_col byte_start byte_end".split())
PRIVATE = re.compile(r"TermId\(|DeclId\(|\(term |RawTermTag|Rigid \{|\[FnBody#|luna: error: Error:|\blocal #?\d+\b|\bnf_call\b")


def execute(*args, stdin=b"", timeout=90):
    result = subprocess.run(args, cwd=ROOT, input=stdin, capture_output=True, timeout=timeout)
    assert result.returncode in (0, 1), (args, result.returncode, result.stderr[:500])
    leak = PRIVATE.search((result.stdout + result.stderr).decode())
    assert not leak, (args, leak.group())
    return result


def check_span(span, source):
    assert SPAN <= span.keys(), span
    for end, key in (("", "start"), ("end_", "end")):
        line, col = span[end + "line"], span[end + "col"]
        assert min(line, col) >= 1
        if source is not None:
            prefix = source.encode()[:span["byte_" + key]].decode()
            assert (line, col) == (prefix.count("\n") + 1, len(prefix.rsplit("\n", 1)[-1]) + 1), span
    assert 0 <= span["byte_start"] <= span["byte_end"]
    if source is not None:
        assert span["byte_end"] <= len(source.encode())


def schema(report, source=None, command="check"):
    assert REPORT <= report.keys() and report["kind"] == "diagnostics"
    assert report["schema_version"] == 1 and report["command"] == command
    assert report["ok"] == (report["error_count"] == 0)
    assert report["elapsed_ms"] >= 0
    for d in report["diagnostics"]:
        assert RECORD <= d.keys(), d.keys()
        assert d["code"] == ("W" if d["severity"] == "warning" else "E") + str(d["code_num"])
        assert d["stage"] and d["message"] and d["rendered"]
        assert "\x1b" not in d["rendered"]
        for key in ("span", "primary_span"):
            if source is None and d[key] is None:
                continue  # Stage-0 may lack a source location, e.g. a query cycle.
            check_span(d[key], source)
        for label in d["labels"]:
            assert label["message"]
            check_span(label["span"], source)
        for fix in d["suggestions"]:
            assert {"replacement", "message", "applicability"} <= fix.keys()
            check_span(fix["span"], source)


def compare(binary, directory):
    mismatches, early, matched = [], [], 0
    seen = {}
    for name, (code, source) in (CASES | EXTRA).items():
        path = directory / f"{name}.fl"
        path.write_text(source)
        flags = [path, "--format", "json", "--color", "never", "-j", "2"]
        oracle_flags = [path, "--format", "json", "--no-ansi", "-j", "2"]
        command = ["dev", "dump", "iir", *flags, "--entry", "calculate"] if name == "decl" else ["check", *flags]
        if name == "decl":
            # A declaration alone is valid. It fails only as a lowering root.
            checked = execute(binary, "check", *flags)
            assert checked.returncode == 0
            schema(json.loads(checked.stdout), source)
        response = execute(binary, *command)
        report = json.loads(response.stdout)
        assert response.returncode == int(code.startswith("E")), (name, report)
        schema(report, source, "dev dump" if command[0] == "dev" else command[0])
        ds = report["diagnostics"]
        seen[name] = ds
        codes = [d["code"] for d in ds]
        assert code in codes, (name, codes, code)
        if name not in CASES:
            continue
        oracle = execute(ORACLE, "check", *oracle_flags, "--sysroot", "library", "--cache-dir", directory / "cache")
        if oracle.stdout.strip():
            reference = json.loads(oracle.stdout)
            schema(reference)
            original = [d["code"] for d in reference["diagnostics"]]
        else:
            original = re.findall(r"^\[([EW]\d{4})\]", oracle.stderr.decode(), re.M)
            assert original, (name, oracle.stderr[:500])
            early.append(name)
        if name == "decl":
            # Compare lowering with lowering. Keep the separate check
            # calls above so an early rejection cannot masquerade as E8200.
            assert oracle.returncode == 0 and not original
            lowered = execute(ORACLE, "dump", *oracle_flags, "--emit", "iir", "--entry", "calculate",
                              "--sysroot", "library", "--cache-dir", directory / "cache")
            if lowered.stdout.strip().startswith(b"{"):
                report = json.loads(lowered.stdout)
                schema(report, command="dump")
                original = [d["code"] for d in report["diagnostics"]]
            else:
                original = re.findall(r"^\[([EW]\d{4})\]", lowered.stderr.decode(), re.M)
                print(f"Stage-0 dump iir returned exit {lowered.returncode} without a JSON report.")
                early.append("dump iir")
        if code not in original:
            mismatches.append((name, original, codes))
        else:
            assert code[:2] in {x[:2] for x in original}
            matched += 1
    assert {d["code"][:2] for ds in seen.values() for d in ds} == {f"E{i}" for i in range(1, 10)} | {"W2"}
    print(f"{matched}/{len(CASES)} core codes shared with Stage-0. Missing Stage-0 JSON {early}. Differences {mismatches}.")
    assert all(name in {"nf2", "decl"} for name, _, _ in mismatches), mismatches
    return seen, mismatches or early


def quality(reports):
    first = {name: ds[0] for name, ds in reports.items()}
    for name in ("lex", "brace", "dup", "private", "hir", "effect", "unreachable", "macroctx",
                 "kill", "move", "reach", "memory", "const"):
        assert any(not label["is_primary"] for d in reports[name] for label in d["labels"]), name
    for name in ("memory", "kill", "move", "reach", "decl", "borrow", "after", "double", "partial", "dep"):
        assert first[name]["notes"] and first[name]["helps"], name
    assert "E4005" not in {d["code"] for d in reports["private"]}
    assert [d["code"] for d in reports["cascade"]] == ["E2202"]
    header, = reports["header"]
    assert "`Pair`" in header["message"] and header["span"]["line"] == 2 and header["helps"]
    assert any(l["span"]["line"] == 1 and "parameters" in l["message"] for l in header["labels"])
    assert "private" in first["private"]["rendered"]
    assert first["resolve"]["suggestions"][0]["replacement"] == "carry"
    assert "did you mean" in first["resolve"]["helps"][0]
    assert first["parse2"]["suggestions"][0]["replacement"].strip() == "and"
    assert first["reach"]["suggestions"][0]["replacement"].strip() == "&a"
    assert "write(p)" in first["memory"]["helps"][0]
    invalidated = first["kill"]
    assert "view created" in invalidated["rendered"] and "killed" not in invalidated["rendered"]
    assert any("destroy" in l["message"] and "invalidate" in l["message"] for l in invalidated["labels"])
    assert any(l["is_primary"] and l["span"] == invalidated["primary_span"] for l in invalidated["labels"])
    stale, = reports["layout"]
    assert "local `v`" in stale["message"] and stale["span"]["line"] == 9
    assert any("view created" in l["message"] and l["span"]["line"] == 5 for l in stale["labels"])
    assert any("overwritten" in l["message"] and l["span"]["line"] == 8 for l in stale["labels"])
    assert stale["helps"] and stale["notes"]
    assert "Identity<u32>" in first["nf2"]["message"]
    assert "macro expansion" in " ".join(first["macroctx"]["notes"])
    assert "macro defined" in first["macroctx"]["rendered"]
    fix, = first["raw_typo"]["suggestions"]
    assert fix["replacement"] == "raw"
    assert EXTRA["raw_typo"][1][fix["span"]["byte_start"]:fix["span"]["byte_end"]] == "raa"
    assert all(d["code"] != "E1001" for d in reports["raw_open"])
    assert any(d["code"] == "E3018" and d["labels"] and d["helps"] for d in reports["raw_open"])
    assert len(first["const"]["labels"]) >= 2
    a, b = reports["branch"]
    assert [(d["span"]["line"], d["span"]["col"]) for d in (a, b)] == [(9, 27), (12, 16)]
    assert "T != u32" in a["rendered"] and "no longer in scope" in b["rendered"]
    assert "type parameter `T`" in a["rendered"] and "parameter `x` of `accept_u32`" in b["rendered"]
    assert [d["message"] for d in reports["multi"]] == [
        "type mismatch: expected `Foo`, found `Bar`", "type mismatch: expected `str`, found `u64`"]


def source_cases(binary, directory):
    raw_text = r'''@use builtin.str.raw as literal;
@use builtin.str.*;
const plain = @builtin.str.raw { 中文 { " $ \ } };
const imported = @literal { 中文 { " $ \ } };
const aligned = @raw_aligned {
    text " # $
        indented
};'''
    path = directory / "raw_text.fl"
    path.write_text(raw_text)
    report = json.loads(execute(binary, "check", path, "--format", "json").stdout)
    schema(report, raw_text)
    assert report["ok"] and not report["diagnostics"]
    source = CASES["layout"][1]
    for valid in (NEGATIVE["E7504"].removeprefix("verified "),
                  source.replace("v = Value.flag(true);", "p.* = 8i32;"),
                  source.replace("*i32", "i32").replace("n.ref", "n").replace("p.*", "p")):
        path = directory / "live_payload.fl"
        path.write_text(valid)
        report = json.loads(execute(binary, "check", path, "--format", "json").stdout)
        schema(report, valid)
        assert report["ok"] and not report["diagnostics"]
    # Register the diagnostic operation and protocol identities in a
    # private copy of the small sysroot shared with the codegen tests.
    sysroot = directory / "sysroot"
    shutil.copytree(NEO / "driver/fixtures/wave5/sysroot", sysroot)
    with (sysroot / "builtin/lib.fl").open("a") as bindings:
        bindings.write("""
pub trait Linear {}
pub struct AsyncHandle where T { value: T, }
pub const compile_error: comptime fn(str) -> NoReturn = .compile_error'builtin;
""")
    for program, expected in (
            (NEGATIVE["E2501"].replace("checked(false)", "checked(true)"), []),
            ('fn compile_error(msg:str) -> u32 { 9u32 } fn run() -> u32 { compile_error("ok") }', []),
            ('use builtin.compile_error; fn run() -> u32 { compile_error("bad operand") }',
             [("E2501", "bad operand")])):
        path = directory / "staged.fl"
        path.write_text(program)
        result = execute(binary, "check", path, "--format", "json", "--sysroot", sysroot)
        report = json.loads(result.stdout)
        schema(report, program)
        assert result.returncode == int(bool(expected))
        assert [(d["code"], d["message"]) for d in report["diagnostics"]] == expected
    # DR-0015. Only the final access may consume a volatile field path
    # in safe code. A volatile pointee carries the contract across a call.
    registers = """
^attrs.mem.volatile
newtype Reg32 = u32;
^attrs.mem.volatile
struct Uart { ctrl: u32, status: Reg32 }
fn poll(status: *Reg32) -> u32 { status.*.as(u32) }
"""
    fields = "struct Regs { ^attrs.mem.volatile data: u32, ordinary: u32 }\n"
    for name, program, expected in (
            ("direct", registers + "fn use_uart(r: *Uart) -> u32 { r.ctrl.* = 1u32; poll(r.status) }", []),
            ("escape", registers + "fn escape(r: *Uart) -> *u32 { r.ctrl }", ["E2263"]),
            ("field", fields + "fn observe(r: *Regs) { let p = r.data; }", ["E2263"]),
            ("ordinary", fields + "fn observe(r: *Regs) { let p = r.ordinary; }", []),
            ("unsafe", fields + "fn observe(r: *Regs) { let p = unsafe { r.data }; }", [])):
        path = directory / f"volatile_{name}.fl"
        path.write_text(program)
        result = execute(binary, "check", path, "--format", "json", "--sysroot", "library",
                         "--cache-dir", directory / "stage1-cache", timeout=240)
        report = json.loads(result.stdout)
        schema(report, program)
        errors = [d["code"] for d in report["diagnostics"] if d["severity"] == "error"]
        assert result.returncode == int(bool(expected)) and errors == expected, (name, report)
    # Some syntactically valid but suspicious expressions are also rejected
    # by elaboration. Check the warning separately from the eventual error.
    for code, source in NEGATIVE.items():
        path = directory / f"sample{code}.fl"
        if code == "E4010":
            package = directory / "invalid_workspace"
            package.mkdir()
            path = package / "umbrella.fl"
        path.write_text(source)
        args = ["check", path]
        needs_library = code in {"E2510", "E3013", "E7405"}
        if needs_library:
            args += ["--sysroot", "library", "--cache-dir", directory / "stage1-cache"]
        if code in {"E5008", "E5009"}:
            args = ["dev", "dump", "hir", path]
        if code in IIR_REPAIRS:
            checked = execute(binary, *args, "--format", "json")
            declaration = json.loads(checked.stdout)
            schema(declaration, source)
            assert checked.returncode == 0 and not declaration["diagnostics"], code
            args = ["dev", "dump", "iir", path, "--entry", "main"]
        if code in {"E2101", "E2211", "E2236", "E2501", "E2505", "E2511", "E7409"}:
            args += ["--sysroot", sysroot]
        if code == "E2290":
            serial = execute(binary, *args, "--format", "json", "--color", "never", "-j", "1")
            serial_report = json.loads(serial.stdout)
            schema(serial_report, source, "dev dump" if args[0] == "dev" else args[0])
            assert serial.returncode == 1
            args += ["-j", "4"]
        # A fresh cache checks the full sysroot before the first user file.
        response = execute(binary, *args, "--format", "json", "--color", "never",
                           timeout=240 if needs_library else 90)
        report = json.loads(response.stdout)
        schema(report, source, "dev dump" if args[0] == "dev" else args[0])
        if code == "E2290":
            assert report["diagnostics"] == serial_report["diagnostics"]
        ds = report["diagnostics"]
        assert response.returncode == int(report["error_count"] > 0), code
        assert report["warning_count"] == sum(d["severity"] == "warning" for d in ds)
        found = [d for d in ds if d["code"] == code]
        assert found, (code, source, [(d["code"], d["message"]) for d in ds])
        d = found[0]
        if code in IIR_REPAIRS:
            assert ds == [d] and d["stage"] == "backend" and d["severity"] == "error", code
            assert d["span"]["byte_start"] == source.index("pub fn main")
            assert d["helps"] and d["notes"], code
            # Reuse the path to ensure the earlier error is not cached.
            path.write_text(IIR_REPAIRS[code])
            repaired = execute(binary, *args, "--format", "json")
            lowered = json.loads(repaired.stdout)
            assert repaired.returncode == 0 and not lowered["diagnostics"], code
            assert lowered["output"].startswith("(iir-program "), code
            if code == "E8105":
                assert "(env-slots 1)" in lowered["output"], code
        if code.startswith("W"):
            assert d["severity"] == "warning" and d["suggestions"], code
        if code in {"E1002", "E2102", "E2201", "E2261", "E3008", "E4008"}:
            assert d["suggestions"] and d["helps"], code
        if code == "E2001":
            assert len(ds) == 1 and "'='" in d["message"]
            assert d["span"]["byte_start"] == source.index("1u32")
        if code == "E2003":
            assert len(ds) == 1
            fix, = d["suggestions"]
            assert fix["replacement"] == ")" and fix["applicability"] == "maybe-incorrect"
            assert source[fix["span"]["byte_start"]:fix["span"]["byte_end"]] == "]"
        if code == "E3013":
            assert ds == [d] and d["stage"] == "macro" and d["helps"]
            assert source[d["span"]["byte_start"]:d["span"]["byte_end"]] == "syntax(rules)"
            assert any("Entry" in hint for hint in d["helps"])

            def check_grammar(program, expected):
                path.write_text(program)
                result = execute(binary, *args, "--format", "json", "--color", "never")
                report = json.loads(result.stdout)
                schema(report, program)
                assert result.returncode == int(bool(expected))
                assert [diag["code"] for diag in report["diagnostics"]] == expected

            # Change only the constant. The consuming prefix stays identical.
            valid = "Entry -> FlurryExtendedStatement*;"
            check_grammar(source.replace("Entry -> Entry;", valid), [])
            # The outer prefix overrides the inner grammar, in either order.
            outer = f'^attrs.macros.peg("{valid}")'
            check_grammar(source.replace("^syntax(rules)", outer + "\n^syntax(rules)"), [])
            check_grammar(source.replace("^syntax(rules)", "^syntax(rules)\n" + outer), ["E3013"])
            # Ordinary metadata with a homonymous constructor does not define a macro.
            check_grammar(source.replace("use attrs.macros.peg as syntax;",
                                         "pure comptime fn peg(grammar: str) -> Object { { grammar: grammar } }")
                          .replace("^syntax(rules)", "^peg(rules)"), [])
        if code == "E3016":
            assert d["notes"] and d["helps"] and len(d["labels"]) >= 2
        if code in {"E2102", "E2103", "E2104", "E2105", "E2261", "E2271", "E2601", "E4006",
                    "E4011", "E6005", "E7409", "E7504"}:
            assert any(not label["is_primary"] for label in d["labels"]), code
        if code in {"E6005", "E6007", "E7409", "E7504"}:
            assert d["helps"], code
        if code == "E2301":
            assert "`.write`, `.close`" in d["message"] and d["helps"]
        if code == "E2501":
            assert len(ds) == 1 and d["message"] == "bad operand"
            assert d["span"]["line"] == 3
            assert any(l["span"]["line"] == 5 and "evaluated" in l["message"] for l in d["labels"])
        if code == "E6004":
            assert "Scalar<.allocator = b>" in d["message"] and "Scalar<.allocator = a>" in d["message"]
        if code == "E6008":
            assert source[d["span"]["byte_start"]:d["span"]["byte_end"]] == "Wrap(u32)"
            assert any("declared here" in label["message"] for label in d["labels"])
            assert any("body" in hint for hint in d["helps"])
    return {c for c, _ in (CASES | EXTRA).values()} | set(NEGATIVE)


def formats(binary, directory):
    def run(name, fmt, limit):
        result = execute(binary, "check", directory / f"{name}.fl", "--color", "never", "--format", fmt,
                         "--max-diagnostics", str(limit))
        text = (result.stdout + result.stderr).decode()
        assert "\x1b" not in text
        return text

    for limit in (0, 1):
        report = json.loads(run("multi", "json", limit))
        schema(report, CASES["multi"][1])
        *ds, summary = map(json.loads, run("multi", "jsonl", limit).splitlines())
        assert summary["kind"] == "summary" and summary["schema_version"] == 1
        assert summary["error_count"] == report["error_count"] == 2
        assert summary["truncated_count"] == report["truncated_count"] == 2 - limit
        assert len(ds) == limit
        for i, d in enumerate(ds):
            assert d == dict(report["diagnostics"][i], kind="diagnostic")
    text = run("multi", "text", 1)
    assert "... 1 more diagnostic(s) omitted (increase --max-diagnostics to see all)" in text
    assert "2 errors, 0 warnings" in text
    dump = execute(binary, "dev", "dump", "ast", directory / "condition.fl", "--format", "json")
    tree = json.loads(dump.stdout)
    assert tree["warning_count"] == 1 and tree["output"].startswith("(file_scope ")
    missing = execute(binary, "dev", "dump", "iir", directory / "decl.fl", "--entry", "calculte", "--format", "json")
    entry = json.loads(missing.stdout)["diagnostics"][0]
    assert entry["code"] == "E4005" and "--entry calculate" in entry["helps"][0] and entry["labels"]
    assert "  help: did you mean" in run("resolve", "concise", 10)
    assert "warning[W2302]" in run("unreachable", "concise", 2)
    assert "1 more diagnostic(s) truncated" in run("multi", "concise", 1)


def protocol(binary, name, requests):
    def encode(request):
        body = json.dumps(dict(request, jsonrpc="2.0"), ensure_ascii=False).encode()
        if name == "lsp":
            return f"Content-Length: {len(body)}\r\n\r\n".encode() + body
        return body + b"\n"

    if name == "lsp":
        # didOpen queues analysis. Ask for the snapshot before shutdown,
        # which is allowed to cancel outstanding background work.
        requests = list(requests)
        for i in reversed(range(len(requests))):
            if requests[i]["method"] == "textDocument/didOpen":
                uri = requests[i]["params"]["textDocument"]["uri"]
                requests.insert(i + 1, dict(id=f"pull-{i}", method="textDocument/diagnostic",
                                            params=dict(textDocument=dict(uri=uri))))
    response = execute(binary, "serve", name, "--no-cache", stdin=b"".join(map(encode, requests)))
    assert not response.returncode and not response.stderr, response.stderr
    output = response.stdout
    while output:
        if name == "lsp":
            header, output = output.split(b"\r\n\r\n", 1)
            size = int(header.removeprefix(b"Content-Length: "))
            body, output = output[:size], output[size:]
        else:
            body, output = output.split(b"\n", 1)
        message = json.loads(body)
        assert "error" not in message, message
        if name == "lsp" and str(message.get("id", "")).startswith("pull-"):
            assert message["result"]["kind"] == "full"
            assert message["result"]["items"]
        yield message


def cross_file(binary, directory):
    package = directory / "cross"
    lib = package / "src/lib.fl"
    api = lib.with_name("api.fl")
    lib.parent.mkdir(parents=True)
    shutil.copyfile(NEO / "driver/fixtures/wave6_query/package.fl", package / "package.fl")
    lib.write_text("pub mod api;\nuse api.load;\npub fn main() -> u32 { load(false) }\n")
    api.write_text("pub fn load(x:u32) -> u32 { x }\n")

    def check(*flags):
        result = execute(binary, "check", package, "--format", "json", "--color", "never", *flags)
        report = json.loads(result.stdout)
        assert result.returncode == 1
        schema(report)
        return report["diagnostics"]

    mismatch, = check()
    assert mismatch["code"] == "E2202" and mismatch["file"] == str(lib)
    secondary, = [label for label in mismatch["labels"] if not label["is_primary"]]
    assert secondary["span"]["file"] == str(api)
    check_span(secondary["span"], api.read_text())
    check_span(mismatch["span"], lib.read_text())
    doc = dict(uri=lib.as_uri(), version=1, languageId="flurry", text=lib.read_text())
    requests = [dict(id=0, method="initialize"), dict(method="initialized"),
                dict(method="textDocument/didOpen", params=dict(textDocument=doc)),
                dict(method="shutdown", id=1), dict(method="exit")]
    published, = [msg["params"] for msg in protocol(binary, "lsp", requests)
                  if msg.get("method") == "textDocument/publishDiagnostics"]
    assert published["uri"] == lib.as_uri()
    diagnostic, = published["diagnostics"]
    assert diagnostic["code"] == "E2202"
    related, = diagnostic["relatedInformation"]
    assert related["message"] == secondary["message"]
    assert related["location"] == dict(uri=api.as_uri(), range=dict(
        start=dict(line=0, character=12), end=dict(line=0, character=17)))

    # The VM's instruction offset belongs to the callee's declaration.
    # Only the secondary span should use the invoking file's byte origin.
    lib.write_text("pub mod api;\nuse api.demand;\nconst value:u32 = demand(false);\n")
    api.write_text("""use builtin.compile_error as fail;
pub comptime fn demand(ok:bool) -> u32 {
    if ok { 9u32 } else { fail("bad operand") }
}
""")
    emitted, = check("--sysroot", directory / "sysroot")
    assert emitted["code"] == "E2501" and emitted["file"] == str(api)
    invocation, = emitted["labels"]
    for file, span, text in ((api, emitted["span"], 'fail("bad operand")'),
                             (lib, invocation["span"], "demand(false)")):
        assert span["file"] == str(file)
        check_span(span, file.read_text())
        assert file.read_bytes()[span["byte_start"]:span["byte_end"]].decode() == text

    lib.write_text(doc["text"])
    api.write_text("pub fn load(")
    failures = check()
    assert all(d["code"] != "E4004" for d in failures)
    assert failures[0]["code"] == "E2003" and failures[0]["file"] == str(api)
    assert any("module" in note for note in failures[0]["notes"])
    # The scanner has no recoverable stream after hitting the interpolation
    # limit. This is a genuine module loading failure, with no parse to show.
    api.write_text('const deep = ' + '"${' * 33 + '0' + '}"' * 33 + ';')
    unavailable, = check()
    assert unavailable["code"] == "E4004" and unavailable["file"] == str(api)
    assert any("interpolation" in help for help in unavailable["helps"])
    # Two files now claim the same logical module.
    api.write_text("pub fn load(x:u32) -> u32 { x }\n")
    duplicate = api.parent / "api/mod.fl"
    duplicate.parent.mkdir()
    duplicate.write_text("pub fn emit() {}\n")
    conflict, = check()
    assert conflict["code"] == "E4001" and conflict["helps"]
    return {"E4001", "E4004", "E2003", "E2202", "E2501"}


def protocols(binary, directory):
    init = dict(id=0, method="initialize")
    lsp = [init, dict(method="initialized")]
    mcp = [init, dict(method="notifications/initialized")]
    names = ("unicode", "kill", "unreachable")
    for i, name in enumerate(names, 1):
        path = directory / f"{name}.fl"
        doc = dict(uri=path.as_uri(), version=1, languageId="flurry", text=path.read_text())
        lsp.append(dict(method="textDocument/didOpen", params=dict(textDocument=doc)))
        mcp.append(dict(method="tools/call", id=i, params=dict(name="flurry_check", arguments=dict(path=str(path)))))
    lsp.extend([dict(method="shutdown", id=1), dict(method="exit")])
    messages = [m["params"] for m in protocol(binary, "lsp", lsp)
                if m.get("method") == "textDocument/publishDiagnostics"]
    assert len(messages) == len(names)
    typo, killed, warning = [msg["diagnostics"][0] for msg in messages]
    assert typo["code"] == "E4005" and typo["severity"] == 1
    before = EXTRA["unicode"][1].split("carrx")[0]
    assert typo["range"]["start"] == dict(line=0, character=len(before.encode("utf-16-le")) // 2)
    assert typo["data"]["suggestions"][0]["replacement"] == "carry"
    assert killed["data"]["notes"] and killed["data"]["helps"]
    view, kill, *_ = killed["relatedInformation"]
    assert "created" in view["message"]
    assert "destroy" in kill["message"] and "invalidate" in kill["message"]
    assert kill["location"]["uri"] == (directory / "kill.fl").as_uri()
    assert kill["location"]["range"]["start"]["character"] == CASES["kill"][1].index("destroy(n.ref)")
    assert warning["code"] == "W2302" and warning["severity"] == 2
    assert len(warning["relatedInformation"]) == 2
    results = list(protocol(binary, "mcp", mcp))[1:]
    assert len(results) == len(names)
    for name, message in zip(names, results):
        code, source = (CASES | EXTRA)[name]
        result = message["result"]
        report = result["structuredContent"]
        schema(report, source)
        assert result["isError"] == code.startswith("E")
        assert report["diagnostics"][0]["code"] == code


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage0", type=Path, default=ORACLE, help="Rust Luna used for reference diagnostics")
    parser.add_argument("--stage1", required=True, type=Path)
    parser.add_argument("--strict", action="store_true")
    args = parser.parse_args()
    ORACLE = args.stage0.resolve()
    binary = args.stage1.resolve()
    with tempfile.TemporaryDirectory(prefix="luna-diag-") as tmp:
        work = Path(tmp)
        reports, gaps = compare(binary, work)
        quality(reports)
        exercised = source_cases(binary, work) | cross_file(binary, work)
        catalog_resp = json.loads(execute(binary, "explain", "--list", "--format", "json").stdout)
        catalog = catalog_resp.get("data", catalog_resp)["codes"]
        concrete = {item["code"] for item in catalog if not item["code"].endswith("000")}
        missing = sorted(concrete - exercised)
        print(f"Source matrix exercised {len(exercised)}/{len(concrete)} concrete rules through the Stage-1 CLI.")
        if missing:
            print("No standalone CLI assertion for", ", ".join(missing))
        formats(binary, work)
        protocols(binary, work)
        print("Stage-1 diagnostic content, formats, LSP and MCP passed.")
        if args.strict and (gaps or missing):
            raise SystemExit("Strict parity requires matching Stage-0 JSON and complete source coverage")
