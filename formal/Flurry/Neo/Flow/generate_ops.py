"""Regenerate Ops.lean from a checked-out compiler-neo/flow_ir/src/ops.fl.

Only nullary enums with literal discriminants belong here. State chains carry
arguments. The ordering of FlowCallAbi does not match the packed bits. Those
two are modeled separately in Graph.lean.
"""
from pathlib import Path
import re
import sys

here = Path(__file__).resolve().parent
source = Path(sys.argv[1]) if len(sys.argv) > 1 else here.parents[3] / "compiler-neo/flow_ir/src/ops.fl"
text = re.sub(r"--[^\n]*", "", source.read_text())
out = ["/- Generated from compiler-neo/flow_ir/src/ops.fl by generate_ops.py. -/",
       "import Std", "", "namespace Flurry.Neo.Flow", ""]
for name, body in re.findall(r"pub enum (\w+)\s*\{([^}]*)\}", text):
    if name in {"StateChainKind", "FlowCallAbi"}:
        continue
    kind = "Op" if name == "FlowOpKind" else name.removeprefix("Flow")
    cases = {}
    code = 0
    for row in body.split(","):
        if not row.strip():
            continue
        match = re.fullmatch(r"(\w+)(?:\s*=\s*(\d+))?", row.strip())
        if not match:
            raise ValueError(row)
        label, override = match.groups()
        if override:
            code = int(override)
        if code in cases or label in cases.values():
            raise ValueError((name, row))
        cases[code] = label
        code += 1
    out.append(f"inductive {kind} where")
    out.extend(f"  | {label}" for label in cases.values())
    out.extend(["  deriving DecidableEq, Repr, Inhabited", "",
                f"def {kind}.code : {kind} → Nat"])
    out.extend(f"  | .{label} => {i}" for i, label in cases.items())
    out.extend(["", f"def {kind}.decode : Nat → Option {kind}"])
    out.extend(f"  | {i} => some .{label}" for i, label in cases.items())
    out.extend(["  | _ => none", "",
                f"@[simp] theorem {kind}.decode_code (a : {kind}) : {kind}.decode a.code = some a := by",
                "  cases a <;> rfl", ""])
out.append("end Flurry.Neo.Flow\n")
(here / "Ops.lean").write_text("\n".join(out))
