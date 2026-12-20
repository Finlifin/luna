"""Compile the real Flurry example and isolated mutations of its inputs."""
import json
from itertools import product
from pathlib import Path
import subprocess

HERE = Path(__file__).resolve().parent
LOGS = HERE / "logs"
LOGS.mkdir(exist_ok=True)
SOURCE = (HERE / "demo.fl").read_text()
CALL = "require_proof(goal, facts, code);"


def run(name, path, reason=None):
    result = subprocess.run(["bash", "check.sh", str(path)], cwd=HERE,
                            stdin=subprocess.DEVNULL, capture_output=True,
                            text=True, timeout=75)
    report = Path(json.loads(result.stdout.splitlines()[-1])["report"])
    diagnostic = (report.parent / "stderr.log").read_text()
    errors = [line for line in diagnostic.splitlines() if "] Error:" in line]
    expected = [] if reason is None else [
        f"[E2501] Error: comptime evaluation failed: {reason}"]
    if result.returncode != int(reason is not None) or errors != expected:
        raise SystemExit(f"{name} failed\n{result.stderr}\n{diagnostic}\n{report}")
    print(f"{name:20} exit={result.returncode}  {reason or 'accepted'}  {report.parent.name}")


run("examples", HERE / "demo.fl")
cases = [
    ("changed-target", "Goal { body: reaches(atom(2u32)), upper: region }, facts, code", "wrong goal"),
    ("changed-bound", "Goal { body: goal.body, upper: atom(2u32) }, facts, code", "wrong goal"),
    ("missing-premise", "goal, [facts[0]], code", "bad reference"),
    ("altered-premise", "goal, [facts[0], Inclusion { lhs: region, rhs: region }], code", "wrong goal"),
    ("wrong-common-bound", "goal, [facts[0], Inclusion { lhs: target, rhs: target }], code", "incompatible bound"),
    ("free-variable", "Goal { body: goal.body, upper: [Op.bound] }, facts, code", "bad pattern"),
    ("open-premise", "goal, [Inclusion { lhs: [Op.bound], rhs: region }], code", "bad pattern"),
    ("stack-underflow", "Goal { body: [Op.join], upper: region }, facts, code", "bad pattern"),
    ("two-roots", "Goal { body: target.concat(region), upper: region }, facts, code", "bad pattern"),
    ("forward-reference", "goal, facts, [Step.merge(0u32, 1u32)]", "bad reference"),
    ("wrong-operand", "goal, facts, [Step.fact(0u32), Step.park(0u32)]", "wrong goal"),
    ("no-park", "goal, facts, [Step.fact(0u32)]", "unfinished"),
    ("trailing-data", "goal, facts, code.concat([Step.fact(0u32)])", "trailing step"),
]
if SOURCE.count(CALL) != 1:
    raise SystemExit("example call site changed")
for name, args, reason in cases:
    path = LOGS / f"{name}.fl"
    path.write_text(SOURCE.replace(CALL, f"require_proof({args});"))
    run(name, path, "proof: " + reason)

# V2 checks a conditional theorem. This claim has a different seed and
# different assumptions, but exactly the same four instructions still work.
other = LOGS / "other-claim.fl"
other.write_text(SOURCE.replace(CALL, """require_proof(
        Goal { body: reaches(atom(2u32)), upper: region },
        [facts[0], Inclusion { lhs: atom(2u32), rhs: region }],
        code,
    );"""))
run("other-claim", other)

# Exhaust the two-state models independently of the proof generator.
states = {0, 1}
sets = [set(), {0}, {1}, states]
edges = list(product(states, repeat=2))
count = applicable = separating = 0
for mask in range(1 << len(edges)):
    relation = {(s, t) for i, (s, t) in enumerate(edges) if mask & (1 << i)}

    def pre(xs):
        return {s for s, t in relation if t in xs}

    for target, upper in product(sets, repeat=2):
        count += 1
        if not (target <= upper and pre(upper) <= upper):
            continue
        applicable += 1
        reachable = set()
        while reachable != target | pre(reachable):
            reachable = target | pre(reachable)
        if not reachable <= upper:
            raise SystemExit(f"invalid induction: {relation}, {target}, {upper}")
        if 0 not in upper:
            separating += 1
            if 0 in reachable:
                raise SystemExit("entry reaches fault")
    if relation == {(0, 1)}:
        if pre({1}) <= {1} or 0 not in pre({1}):
            raise SystemExit("missing counterexample to the closure premise")
        print("edge 0 -> 1: target={1}, upper={1}, closure premise false")
print(f"models={count} applicable={applicable} entry_separated={separating}")
