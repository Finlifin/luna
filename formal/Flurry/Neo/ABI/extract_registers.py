"""Extract the constant fragment of Neo's two AbiRegSpec implementations.

Interpret register enum numbers, literal masks, fixed-size register arrays,
local lets and field overrides. Fail closed on unknown constructor syntax.
This is a drift detector. It does not verify the Flurry parser or evaluator.
"""
from pathlib import Path
import re
import sys


HERE = Path(__file__).resolve().parent
TARGETS = {
    "x86_64": {"sysv64": "sysv64", "flurry_fast": "x86Fast", "cold_cc": "x86Cold"},
    "aarch64": {"aapcs64": "aapcs64", "darwin_aapcs64": "darwin",
                "flurry_fast": "armFast", "cold_cc": "armCold", "osdc": "armOsdc"},
}


def required(pattern, s):
    m = re.fullmatch(pattern, s.strip(), re.S)
    if not m:
        raise ValueError(f"unexpected Neo declaration {s[:160]}")
    return m.groups()


def clean(p):
    return re.sub(r"\{-[\s\S]*?-\}|--[^\n]*", "", p.read_text())


def block(text, signature):
    h = re.search(signature + r"\s*\{", text)
    if h is None:
        raise ValueError(signature)
    depth = 1
    for j in range(h.end(), len(text)):
        depth += (text[j] == "{") - (text[j] == "}")
        if depth == 0:
            return " ".join(text[h.end():j].split())
    raise ValueError(f"truncated {signature}")


def items(s):
    depth = start = 0
    for i, ch in enumerate(s + ","):
        depth += (ch in "[(") - (ch in "])")
        if ch == "," and depth == 0:
            if s[start:i].strip():
                yield s[start:i].strip()
            start = i + 1
    if depth:
        raise ValueError(s)


def literal(x):
    return int(re.sub(r"u(8|16|32)$", "", x).replace("_", ""), 0)


class Source:
    def __init__(self, root, arch):
        self.arm = arch == "aarch64"
        src = root / "compiler-neo" / ("target_" + arch) / "src"
        abi, regs = clean(src / "abi.fl"), clean(src / "regs.fl")
        self.impl = block(abi, r"impl AbiRegSpec")
        self.constants = {k: literal(v) for k, v in re.findall(
            r"pub const (ARM64_\w+): u32 = (\w+);", abi)}
        for bank in (["Gpr64", "Vec128"] if self.arm else ["Gpr64"]):
            for row in items(block(regs, f"pub enum {bank}")):
                name, num = required(r"(\w+) = (\d+)", row)
                self.constants[bank + "." + name] = int(num)
        if not self.arm:
            required(r"at: 0\.\.16,", block(regs, "pub enum XmmReg"))
            for n in (2, 6):
                expr = " or ".join(f"{ch}.bit_mask()" for ch in "abcdef"[:n])
                if expr not in " ".join(abi.split()):
                    raise ValueError(f"gp_mask_{n}")
            self.constants["Self.default_gp_allocatable()"] = self.compute(
                self.function("default_gp_allocatable"))
        formula = block(self.impl, r"fn private_result_words\([^)]*\) -> \?usize")
        self.limits = tuple(map(int, required(
            r"return null while self\.cc(?:\.\*)? != \.flurry_fast or size <= (\d+)u32 "
            r"or size > (\d+)u32; \(\(size \+ (\d+)u32\) / (\d+)u32\)\.as\(usize\)", formula)))

    def function(self, name):
        return block(self.impl, rf"fn {name}\(\) -> [\w<>, ]+")

    def expr(self, raw, env):
        x = raw.strip().removesuffix("'bitvec")
        if x in env:
            return env[x]
        if x in self.constants:
            return self.constants[x]
        if x in ("true", "false"):
            return x
        if x.startswith("CallingConv."):
            return x.split(".")[1]
        if x.startswith("Self."):
            name, = required(r"Self\.(standard_\w+)\(\)", x)
            return self.expr(self.function(name), env)
        if x.startswith("["):
            array, = required(r"\[(.*)\]", x)
            return [self.expr(v, env) for v in items(array)]
        if x.startswith("XmmReg.at"):
            n, = required(r"XmmReg\.at\((\d+)u8\)", x)
            return int(n)
        if x.startswith("gp_mask_"):
            count, arg = required(r"gp_mask_([26])\((.*)\)", x)
            regs = list(items(arg))
            if len(regs) != int(count):
                raise ValueError(x)
            mask = 0
            for r in regs:
                mask |= 1 << self.expr(r, env)
            return mask
        if x.endswith(".bit_mask()"):
            return 1 << self.expr(x.removesuffix(".bit_mask()"), env)
        if x.startswith("not "):
            return 0xffff ^ self.expr(x[4:], env)
        if x.startswith("("):
            a, b = required(r"\((\w+) or (.+)\)", x)
            return self.expr(a, env) | self.expr(b, env)
        return literal(x)

    def compute(self, body):
        env = {}
        while body.startswith("let "):
            head, body = body.split("; ", 1)
            name, val = required(r"let (\w+) = (.+)", head)
            env[name] = self.expr(val, env)
        if body.startswith("var s = "):
            base, *updates, tail = body.split("; ")
            parent, = required(r"var s = Self\.(\w+)\(\)", base)
            out = self.compute(self.function(parent))
            if tail != "s":
                raise ValueError(body)
            for row in updates:
                field, val = required(r"s\.(\w+) = (.+)", row)
                if field not in out:
                    raise ValueError(field)
                out[field] = self.expr(val, env)
            return out
        if body.startswith("Self {"):
            fields, = required(r"Self \{(.*)\}", body)
            return {k: self.expr(v, env) for row in items(fields)
                    for k, v in [required(r"(\w+): (.+)", row)]}
        return self.expr(body, env)

    def spec(self, name):
        fields = self.compute(self.function(name))
        if fields.pop("cc") != name:
            raise ValueError(name)

        def regs(bank, direction):
            n = fields.pop(bank + "_" + direction + "_count")
            rs = fields.pop(bank + "_" + direction + "s")
            if n > len(rs):
                raise ValueError(rs)
            return rs[:n]

        def fp(direction):
            rs = regs("fp" if self.arm else "xmm", direction)
            if rs != list(range(len(rs))):
                raise ValueError(f"nonconsecutive {direction} bank")
            return len(rs)

        out = dict(gpArgs=regs("gp", "arg"), gpRets=regs("gp", "ret"),
                   fpArgs=fp("arg"), fpRets=fp("ret"))
        for key, field in [("gpAlloc", "gp_allocatable"), ("gpPreserved", "gp_callee_saved"),
                           ("gpClobbered", "gp_caller_saved"), ("fpPreserved", "vec_callee_saved"),
                           ("fpClobbered", "vec_caller_saved" if self.arm else "xmm_caller_saved")]:
            out[key] = hex(fields.pop(field) if self.arm or key != "fpPreserved" else 0)
        out.update(fpSaveBytes=fields.pop("vec_callee_save_bytes", 0), ipra=fields.pop("ipra_shrinkable"),
                   redZone=fields.pop("red_zone_bytes"), stackAlignment=fields.pop("stack_align"),
                   packedSubword=fields.pop("stack_subword_packed", "false"),
                   unnamedOnStack=fields.pop("variadic_anon_on_stack", "false"))
        if self.arm:
            if fields.pop("sret_reg") != 8 or fields.pop("vec_allocatable") != 0x3fffffff:
                raise ValueError("AArch64 reserved registers changed")
        if fields:
            raise ValueError(fields)
        return out


def generate(root):
    rows = ["import Flurry.Neo.ABI.Returns", "",
            "-- Generated from the two AbiRegSpec implementations by extract_registers.py.",
            "namespace Flurry.Neo.ABI", "", "def extracted : Conv → RegSpec"]
    limits = set()
    for arch, convs in TARGETS.items():
        src = Source(root, arch)
        limits.add(src.limits)
        for key, tag in convs.items():
            fields = src.spec(key)
            body = ",\n      ".join(f"{k} := {v}" for k, v in fields.items())
            rows.append(f"  | .{tag} => {{\n      {body} }}")
    (lo, hi, bias, scale), = limits
    rows += ["", "theorem agrees_with_register_tables (cc : Conv) :",
             "    cc.regs = extracted cc := by cases cc <;> rfl", "",
             "theorem agrees_with_private_width (cc : Conv) (n : Nat) :",
             "    privateResultWords cc n =",
             f"      (if cc.fast ∧ {lo} < n ∧ n ≤ {hi} then some ((n + {bias}) / {scale}) else none) := rfl",
             "", "end Flurry.Neo.ABI", ""]
    return "\n".join(rows)


if __name__ == "__main__":
    root = Path(sys.argv[1]) if len(sys.argv) > 1 else HERE.parents[3]
    HERE.joinpath("Extracted.lean").write_text(generate(root))
