#!/usr/bin/env python3
"""Check the failing span, evidence and repaired neighbor using a Stage 1 CLI."""

import argparse
import json
from pathlib import Path
import tempfile

from diagnostics_e2e import execute, schema


def check(binary, path, source, *, reject=False):
    path.write_text(source)
    proc = execute(binary, "check", path, "--format", "json", "--color", "never", "-j", "2")
    report = json.loads(proc.stdout)
    schema(report, source)
    assert proc.returncode == int(reject), (path, report)
    assert report["error_count"] == int(reject), (path, report)
    if reject:
        return next(d for d in report["diagnostics"] if d["severity"] == "error")


def exercise(binary, root):
    def pair(name, program, broken, repair, code, words, anchor):
        path = root / f"{name}.fl"
        source = program.replace("@", broken)
        error = check(binary, path, source, reject=True)
        assert error["code"] == code, (name, error)
        assert all(w in error["message"] for w in words), (name, error)
        span = error["span"]
        assert source.encode()[span["byte_start"]:span["byte_end"]].decode() == anchor, (name, error)
        assert not error["suggestions"], (name, error)
        check(binary, path, program.replace("@", repair))
        return error

    call = ("fn record(x:u32, observed:u64, optional:bool = false) -> u64 { observed }\n"
            "fn run() -> u64 { record(@) }")
    missing = pair("missing", call, "1u32", "1u32, 2u64", "E2267", ("observed", "u64", "record"), "record")
    assert any(l["span"]["line"] == 1 and "required" in l["message"] for l in missing["labels"])
    duplicate = pair("duplicate", call, "1u32, 2u64, .observed = 3u64", "1u32, 2u64",
                     "E2267", ("observed", "twice"), ".observed = 3u64")
    assert any("already supplied" in l["message"] for l in duplicate["labels"])
    unknown = pair("named", call, "1u32, .observd = 2u64", "1u32, .observed = 2u64",
                   "E2267", ("observd", "record"), ".observd = 2u64")
    assert "observed" in " ".join(unknown["helps"]), unknown
    pair("extra", call, "1u32, 2u64, false, true", "1u32, 2u64, false",
         "E2267", ("unexpected positional", "record"), "true")
    nested = ("fn outer(cond:bool) -> bool { cond }\nfn inner(seed:u64) -> bool { seed == 1u64 }\n"
              "fn run() -> bool { outer(inner(.seed = @)) }")
    bad = pair("nested", nested, '"1"', "1u64", "E2202", ("u64", "str"), '"1"')
    assert any("seed" in l["message"] and l["span"]["line"] == 2 for l in bad["labels"]), bad
    assert all(l["span"]["line"] != 1 for l in bad["labels"]), bad

    bounds = ("trait Marker {} struct Ready {} struct Waiting {} impl Marker for Ready {}\n"
              "fn require_marker(comptime T:Type) -> bool where requires T :- Marker { true }\n"
              "fn run() -> bool { require_marker(@) }")
    bound = pair("trait", bounds, "Waiting", "Ready", "E2202", ("Waiting", "Marker"), "require_marker")
    assert any(l["span"]["line"] == 2 and "required" in l["message"] for l in bound["labels"]), bound
    condition = ("fn choose(x:T) -> T where T, requires T == u32 or T == bool { x }\n"
                 "fn run() { let _ = choose(@); }")
    compound = pair("condition", condition, '"bad"', "1u32", "E2202", ("choose", "condition"), "choose")
    assert any(l["span"]["line"] == 1 for l in compound["labels"]), compound
    pair("propagate", "enum FetchErr { Failed } fn get() -> !FetchErr bool { true } fn run() -> @ { get()! }",
         "bool", "!FetchErr bool", "E2241", ("FetchErr", "propagate"), "get()")
    pair("operand", "fn run(n:u32) -> u32 { @ }", "n!", "n", "E2241", ("requires", "u32"), "n")
    pair("absence", "fn run() -> u64 { @ }", "null", "0u64", "E2202", ("null", "u64"), "null")
    pair("binding", "fn run(x:?u32) -> u32 { let v? = x else @ v }", "{ 1u32 }", "{ return 1u32; }",
         "E2202", ("else", "fall through"), "{ 1u32 }")
    pair("error_row", "enum FirstErr { Bad } enum SecondErr { Bad }\nfn run() -> !FirstErr u32 { error @ }",
         "SecondErr.Bad", "FirstErr.Bad", "E2202", ("FirstErr", "SecondErr"), "SecondErr.Bad")
    variant = ("enum Op { local, data(u32, bool), }\n"
               "fn run(x:Op) -> bool { x match { @ => true, _ => false, } }")
    pair("unit", variant, ".local(n)", ".local", "E2202", ("local", "no payload"), ".local(n)")
    pair("arity", variant, ".data(n)", ".data(n, _)", "E2202", ("data", "expected 2", "found 1"), ".data(n)")
    pair("scope", "struct Bound {} fn run(total:u64) -> u64 { @ }", "count", "total",
         "E4005", ("count",), "count")

    # Restrict candidates by namespace while keeping relevant value suggestions.
    path = root / "spelling.fl"
    source = "fn compute(x:u64) -> u64 { x } fn run() -> u64 { computf(1u64) }"
    typo = check(binary, path, source, reject=True)
    fix, = typo["suggestions"]
    assert fix["replacement"] == "compute" and fix["applicability"] == "maybe-incorrect"
    span = fix["span"]
    repaired = source[:span["byte_start"]] + fix["replacement"] + source[span["byte_end"]:]
    check(binary, path, repaired)

    # Recovery must leave unrelated errors visible after the first repair.
    path = root / "independent.fl"
    source = "fn f(x:u32) {} fn run() { f(); f(true); }"
    path.write_text(source)
    run = execute(binary, "check", path, "--format", "json")
    report = json.loads(run.stdout)
    schema(report, source)
    assert run.returncode == 1 and [d["code"] for d in report["diagnostics"]] == ["E2267", "E2202"]
    fixed = source.replace("f();", "f(1u32);")
    assert check(binary, path, fixed, reject=True)["code"] == "E2202"
    check(binary, path, fixed.replace("true", "2u32"))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage1", type=Path, required=True)
    options = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        exercise(options.stage1.resolve(), Path(directory))
    print("Stage 1 semantic diagnostic and repair checks passed")
