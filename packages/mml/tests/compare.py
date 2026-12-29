"""Exercise the public Flurry `packages/mml` library and independent checker on the same bytes."""
import argparse
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile

from reference import Rejected, replay

PACKAGE = Path(__file__).resolve().parents[1]
ROOT = PACKAGE.parents[1]


def words(*args):
    return struct.pack(f"<{len(args)}I", *args)


def task(nodes, facts, body, upper):
    header = b"MMT1" + words(len(nodes), len(facts), body, upper)
    return header + b"".join(words(*row) for row in nodes + facts)


def proof(request, steps):
    return b"MMP1" + request + words(len(steps)) + b"".join(words(*row) for row in steps)


def vectors():
    # Independent, hand-specified verdicts. None denotes rejection.
    nodes = [(0, 9, 0), (0, 8, 0), (1, 0, 0), (2, 2, 0), (3, 0, 3), (2, 1, 0)]
    facts = [(0, 0), (5, 1), (0, 1)]
    steps = [(0, 0, 0), (0, 2, 0), (0, 1, 0), (2, 1, 2), (3, 3, 0)]
    r = task(nodes, facts, 4, 1)
    p = proof(r, steps)
    yield "conditional", r, p, (1, 2)
    c = task([(0, 0xffffffff, 0), (1, 0, 0), (3, 0, 1)], [], 2, 0)
    yield "closed", c, proof(c, [(1, 0, 0), (2, 0, 0), (3, 1, 0)]), ()
    yield "dead_rows", r, proof(r, steps[:-1] + [(1, 1, 0), steps[-1]]), (1, 2)
    # The upper bound can be a non-leaf defined later than the body.
    b = task([(1, 0, 0), (0, 5, 0), (2, 1, 0)], [], 0, 2)
    yield "compound_upper", b, proof(b, [(1, 2, 0), (3, 0, 0)]), ()
    # A constant body needs no substitution. A repeated reference to the
    # same fact remains a single dependency of the closed derivation.
    const = task([(0, 5, 0), (3, 0, 0)], [(0, 0)], 1, 0)
    yield "constant_body", const, proof(const, [(0, 0, 0), (2, 0, 0), (3, 1, 0)]), (0,)
    yield "cross_task", c, p, None
    yield "bad_version", r, b"MMP2" + p[4:], None
    yield "truncated", r, p[:-1], None
    yield "after_end", r, p + b"!", None
    for name, request in [
        ("version", b"MMT2" + r[4:]),
        ("short_task", r[:-1]),
        ("task_tail", r + b"!"),
        ("count_overflow", r[:4] + words(0xffffffff) + r[8:]),
        ("open_upper", task(nodes, facts, 4, 2)),
        ("free_fact", task(nodes, [(2, 0)] + facts[1:], 4, 1)),
        ("different_fact", task(nodes, facts[:2] + [(1, 1)], 4, 1)),
        ("different_upper", task(nodes, facts, 4, 0)),
        ("invalid_bound", task(nodes, facts, 4, 99)),
        ("different_body", task(nodes, facts, 3, 1)),
        ("bad_node", task(nodes + [(7, 0, 0)], facts, 4, 1)),
        ("duplicate_node", task(nodes + [nodes[0]], facts, 4, 1)),
        ("forward_edge", task(nodes + [(2, 6, 0)], facts, 4, 1)),
        ("padding", task(nodes + [(0, 3, 1)], facts, 4, 1)),
    ]:
        yield name, request, proof(request, steps), None
    for name, lines in [
        ("unknown_step", [(9, 0, 0)] + steps[1:]),
        ("step_padding", [(0, 0, 1)] + steps[1:]),
        ("missing_fact", [(0, 3, 0)] + steps[1:]),
        ("open_refl", [(1, 2, 0)] + steps[1:]),
        ("bad_merge", steps[:3] + [(2, 0, 2), steps[-1]]),
        ("wrong_order", steps[:3] + [(2, 2, 1), steps[-1]]),
        ("self_row", steps[:3] + [(2, 3, 1), steps[-1]]),
        ("missing_park", steps[:-1]),
        ("twice", steps + [steps[-1]]),
        ("empty_proof", []),
    ]:
        yield name, r, proof(r, lines), None


def literal(data):
    return "[" + ", ".join(f"{v}u8" for v in data) + "]"


def example(name, data, code, expected):
    try:
        checked = replay(data, code)
    except Rejected:
        if expected is not None:
            raise
        checks = ["assert(replay(data.as_slice(), code.as_slice()) matches error _);"]
    else:
        if checked.used_assumptions != expected or checked.used_theorems:
            raise AssertionError((name, checked))
        checks = [
            "let j = replay(data.as_slice(), code.as_slice()).unwrap();",
            f"assert_eq(j.body, {checked.body}u32);",
            f"assert_eq(j.upper, {checked.upper}u32);",
            "assert(j.theorems().is_empty());",
            f"assert_eq(j.assumptions().len(), {len(expected)}usize);",
        ]
        for i, value in enumerate(expected):
            checks.append(f"assert_eq(j.assumptions()[{i}usize].*, {value}u32);")
    return "\n".join([f"test replay_{name} {{", f"let data = {literal(data)};",
                      f"let code = {literal(code)};", *checks, "}"])


def rejection_cases():
    yield """use mml.{Formula, Line, require_derived}

const BAD: usize = comptime {
    let terms: meta.List<Formula> = [.atom(0u32), .set_var(0u32), .neg(1usize), .least(2usize)];
    let facts: meta.List<usize> = [];
    let steps: meta.List<Line> = [];
    require_derived(terms, facts, 0usize, steps).root
};
""", "negative recursive set-variable occurrence"
    prelude = """use mml as ml;

const a = ml.atom(9u32);
const b = ml.atom(8u32);
const reach = ml.mu() do |x| a.either(x.prev());
const target = ml.goal(reach.subset(b));
const facts = ml.given { seed: a.subset(b), step: b.prev().subset(b) }
"""
    for parts, message in [
        ("facts", "missing Mml goal"),
        ("target, target", "duplicate Mml goal"),
        ("target, facts, ml.by(ml.fact(.step)), ml.by(ml.fact(.seed))", "duplicate Mml by clause"),
        ("target", "cannot prove Mml goal"),
        ("target, ml.given { seed: a }", "expected an Mml inclusion for premise seed"),
        ("target, facts, ml.given { seed: a.subset(a) }", "duplicate Mml premise: seed"),
        ("target, facts, ml.by(ml.fact(.typo))", "unknown Mml premise: typo"),
        ("target, facts, ml.by(ml.fact(.step).merge(ml.fact(.seed)))", "derived judgment does not match expected goal"),
    ]:
        yield prelude + f"const Bad = ml.Theorem {{ {parts} }}\n", message
    yield prelude + """
const bad = comptime {
    var escaped = a;
    let reuse = |x: ml.Pattern| {
        let prior = escaped;
        escaped = x;
        prior
    }
    let _ = ml.mu(reuse);
    ml.mu(reuse)
}
""", "escaped Mml variable in mu body"
    yield prelude + """
const bad = ml.mu() do |x| {
    let _ = ml.mu() do |y| x.either(y);
    x
}
""", "mixed Mml binder scopes"
    yield prelude + """
const bad = ml.mu() do |x| {
    let _ = x.subset(b);
    x
}
""", "expected a closed Mml pattern"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--luna", type=Path, default=ROOT / "target/release/luna")
    args = parser.parse_args()
    cases = list(vectors())
    tests = [(PACKAGE / "tests/consumer.fl").read_text()]
    tests.extend(example(*v) for v in cases)
    # A second shape exercises both proof and term sharing without expanding.
    chain = [(0, 11, 0), (1, 0, 0)] + [(3, i, i) for i in range(1, 129)]
    data = task(chain, [], 129, 0)
    code = proof(data, [(1, 0, 0)] + [(2, i, i) for i in range(128)] + [(3, 128, 0)])
    if replay(data, code).used_assumptions != ():
        raise AssertionError("closed DAG")

    with tempfile.TemporaryDirectory(prefix="mml-consumer-") as tmp:
        consumer = Path(tmp)
        dep = json.dumps(os.path.relpath(PACKAGE, consumer))
        manifest = f"""pub const PACKAGE = {{
    namespace: "test.mml",
    name: "replay_consumer",
    version: "0.1.0",
    entry: "src/lib.fl",
    implicit_prelude: false,
    dependencies: {{
        std: {{ namespace: "lang.flurry" }},
        mml: {{ namespace: "lang.flurry.packages", version: "^0.1.0", path: {dep} }},
    }},
}}
"""
        (consumer / "package.fl").write_text(manifest)
        (consumer / "src").mkdir()
        (consumer / "src/lib.fl").write_text("\n".join(tests) + "\n")
        result = subprocess.run([
            sys.executable, "-B", "development/reproduce.py", "--timeout", "120",
            "--binary", str(args.luna.resolve()), "--", "test", str(consumer),
            "--sysroot", "library", "--engine", "native", "--no-cache", "-j", "2",
        ], cwd=ROOT, capture_output=True, text=True, timeout=135)
        print(result.stdout, result.stderr, end="")
        report = Path(json.loads(result.stdout.splitlines()[-1])["report"]).parent
        out = (report / "stdout.log").read_text()
        expected = ["public_induction_api", "public_global_tasks", "public_declarative_theorem"]
        expected.extend(f"replay_{name}" for name, *_ in cases)
        if result.returncode or any(f"test {name} ... ok" not in out for name in expected):
            sys.exit(out + (report / "stderr.log").read_text())

        for source, diagnostic in rejection_cases():
            (consumer / "src/lib.fl").write_text(source)
            reject = subprocess.run([
                sys.executable, "-B", "development/reproduce.py", "--timeout", "60",
                "--binary", str(args.luna.resolve()), "--", "check", str(consumer),
                "--sysroot", "library", "--cache-dir", str(consumer / "cache"), "--no-ansi", "-j", "2",
            ], cwd=ROOT, capture_output=True, text=True, timeout=75)
            reject_report = Path(json.loads(reject.stdout.splitlines()[-1])["report"]).parent
            err_log = (reject_report / "stderr.log").read_text()
            if reject.returncode == 0 or diagnostic not in err_log:
                sys.exit(f"expected {diagnostic!r}, got rc={reject.returncode}:\n{err_log}")
            print(f"rejected: {diagnostic}")

        print(f"matched {len(cases)} cases, public task, induction and theorem APIs, depth-128 DAG, and comptime rejection gate")


if __name__ == "__main__":
    main()
