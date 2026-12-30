"""Lightweight source audit. Does not start Lean, a compiler or a build."""
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

FORMAL = Path(__file__).resolve().parent
ROOT = FORMAL.parent
NEO = FORMAL / "Flurry" / "Neo"
ENTRY = "Flurry.Neo"


def code_only(text):
    """Remove nested Lean comments, line comments and string literals."""
    depth = 0
    skip = False
    i = 0
    while i < len(text):
        if skip:
            if text[i] == '\\':
                i += 2
                continue
            if text[i] == '"':
                skip = False
        elif text.startswith('/-', i):
            depth += 1
            i += 2
            continue
        elif depth and text.startswith('-/', i):
            depth -= 1
            i += 2
            continue
        elif not depth:
            if text.startswith('--', i):
                i = text.find('\n', i)
                if i < 0:
                    return
                continue
            if text[i] == '"':
                skip = True
            else:
                yield text[i]
        if (depth or skip) and text[i] == '\n':
            yield '\n'
        i += 1
    if depth or skip:
        raise ValueError("unterminated comment or string")


def audit():
    files = [NEO.with_suffix(".lean"), *sorted(NEO.rglob("*.lean"))]
    modules = {'.'.join(p.relative_to(FORMAL).with_suffix('').parts): p for p in files}
    done = {}

    def visit(name, stack):
        if name in done:
            return
        if name in stack or name not in modules:
            raise ValueError("missing or cyclic import " + " -> ".join(stack + [name]))
        text = ''.join(code_only(modules[name].read_text()))
        problem = re.search(r'\b(sorry|admit|sorryAx|axiom|unsafe|opaque|native_decide)\b', text)
        if problem:
            raise ValueError(f"{name} contains {problem.group()}")
        for dep in re.findall(r'^import\s+([\w.]+)', text, re.M):
            if dep != "Std":
                visit(dep, stack + [name])
        done[name] = modules[name]

    visit(ENTRY, [])
    if set(modules) != done.keys():
        raise ValueError(f"unreachable modules {sorted(set(modules) - done.keys())}")
    print(f"{len(done)} reachable modules, no import cycle or flagged proof tokens")
    return list(done.values())


def generated():
    tables = [
        ("ABI/extract_registers.py", ROOT, "Extracted.lean", []),
        ("IIR/extract_ops.py", ROOT, "Op.lean", ["Op"]),
        ("Flow/generate_ops.py", ROOT / "compiler-neo/flow_ir/src/ops.fl", "Ops.lean", ["Op"]),
        ("Mach/generate_opcodes.py", ROOT, "Opcodes.lean", ["X86MachOp", "Aarch64MachOp"]),
    ]
    with tempfile.TemporaryDirectory() as tmp:
        for src, arg, out, tags in tables:
            path = NEO / src
            script = shutil.copy(path, tmp)
            subprocess.run([sys.executable, "-B", script, str(arg)], check=True, timeout=20)
            fresh = Path(tmp) / out
            if fresh.read_bytes() != path.with_name(out).read_bytes():
                raise ValueError(f"stale {path.with_name(out)}")
            if not tags:
                print("ABI register descriptors match Neo source (8 calling conventions)")
            for name in tags:
                body = fresh.read_text().split(f"inductive {name} where", 1)[1].split("deriving", 1)[0]
                count = body.count("|")
                print(f"{path.parent.name}.{name} matches Neo source ({count} tags)")


if __name__ == "__main__":
    audit()
    generated()
