"""Project verified LLVM catalogs into ordinary Flurry processor modules."""

from pathlib import Path
import re
from struct import iter_unpack
import subprocess
import sys
import tempfile

from import_all import PACKAGE
from snapshot import ENTRY, HEADER, PREFIX

NOTICE = "-- LLVM 21.1.8 processor data. See LICENSE-LLVM and tools/processors.py.\n"


class Rows:
    """Read just the rows needed for code generation after inventory.verify."""

    def __init__(self, data):
        self.data = data
        self.index, self.size = HEADER.unpack_from(data)[2:4]

    def value(self, pos):
        tag = self.data[pos]
        if tag < 3:
            return (None, False, True)[tag]
        n = PREFIX.unpack_from(self.data, pos)[1]
        start = pos + PREFIX.size
        if tag in (3, 4):
            raw = self.data[start:start+n]
            return int(raw) if tag == 3 else raw.decode()
        view = memoryview(self.data)
        if tag == 5:
            return [self.value(p) for p, in iter_unpack("<I", view[start:start+n*4])]
        return {self.value(k): self.value(v)
                for k, v in iter_unpack("<II", view[start:start+n*8])}

    def row(self, i):
        kind, key, value = ENTRY.unpack_from(self.data, self.index + ENTRY.size * i)
        return (self.value(kind), self.value(key)), value

    def find(self, kind, key):
        left, right = 0, self.size
        while left < right:
            mid = (left + right) // 2
            if self.row(mid)[0] < (kind, key):
                left = mid + 1
            else:
                right = mid
        return left

    def get(self, kind, key):
        i = self.find(kind, key)
        if i < self.size:
            pair, pos = self.row(i)
            if pair == (kind, key):
                return self.value(pos)
        return None

    def group(self, kind):
        for i in range(self.find(kind, ""), self.size):
            (group, name), pos = self.row(i)
            if group != kind:
                break
            yield name, self.value(pos)


def aliases(data):
    rows = Rows(data)
    mapping = {}
    for key in rows.get("class", "ProcessorAlias") or []:
        row = rows.get("def", key)
        mapping.setdefault(row["Alias"], []).append(row["Name"])
    return mapping


def quote(name):
    if not re.fullmatch(r"[a-zA-Z0-9_+.-]+", name):
        raise ValueError(f"unexpected LLVM spelling {name!r}")
    return f'"{name}"'


def words(bits):
    masks = [0] * 6  # LLVM 21 FeatureBitset
    for bit in bits:
        masks[bit // 64] |= 1 << (bit % 64)
    return "[" + ", ".join(f"{mask}u64" for mask in masks) + "]"


def render_machine(backend, cpus, flags, names):
    lines = [NOTICE, "use model.processor.{LlvmProcessor, defaults}", "use std.prelude.*;",
             "", "pub fn lookup(name: str) -> ?LlvmProcessor {", "    name match {"]
    if not set(names).issubset(cpus):
        raise ValueError(f"missing canonical CPU in {backend}")
    for name, cpu in cpus.items():
        case = " or ".join(map(quote, [name, *sorted(names.get(name, []))]))
        args = [quote(backend), quote(name), quote(cpu["model"]),
                words(cpu["feature_closure"]), words(cpu["tune_closure"])]
        lines.append(f'        {case} => defaults({", ".join(args)}),')
    lines.extend(["        _ => null,", "    }", "}", "",
                  "pub fn flag(name: str) -> ?usize {", "    name match {"])
    for name, flag in flags.items():
        lines.append(f'        {quote(name)} => {flag["bit"]}usize,')
    lines.extend(["        _ => null,", "    }", "}"])
    return "\n".join(lines) + "\n"


def render_dispatch(backends):
    lines = [NOTICE, "use model.processor.LlvmProcessor;", "use std.prelude.*;"]
    for backend in backends:
        module = backend.lower()
        lines.append(f"use arch.{module}.processors as {module};")
    for method, result in (("lookup", "LlvmProcessor"), ("flag", "usize")):
        lines.extend(["", f"pub fn {method}(backend: str, name: str) -> ?{result} {{",
                      "    backend match {"])
        for backend in backends:
            lines.append(f"        {quote(backend)} => {backend.lower()}.{method}(name),")
        lines.extend(["        _ => null,", "    }", "}"])
    return "\n".join(lines) + "\n"


def modules(tables):
    # Use the repository formatter so data refreshes do not churn unrelated rows.
    repo = PACKAGE.parents[1]
    outputs = {Path("arch") / key.lower() / "processors.fl": value for key, value in tables.items()}
    outputs[Path("providers/llvm/processors.fl")] = render_dispatch(sorted(tables))
    with tempfile.TemporaryDirectory() as tmp:
        for path, text in outputs.items():
            dest = Path(tmp) / path
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_text(text)
        subprocess.run([sys.executable, "-B", repo / "development/luna_safe.py",
                        "--timeout", "60", "--", "fmt", "--config-path",
                        repo / "flurryfmt.fl", tmp], check=True, cwd=repo)
        return {PACKAGE / "src" / path: (Path(tmp) / path).read_bytes() for path in outputs}


def project(data, target, names):
    rows = Rows(data)
    outputs = {}
    for prefix in ("", "R600."):
        cpus = dict(rows.group(prefix + "mc.cpu"))
        flags = dict(rows.group(prefix + "mc.flag"))
        if not cpus and not flags and prefix:
            continue
        backend = prefix.rstrip(".") or target
        outputs[backend] = render_machine(backend, cpus, flags, {} if prefix else names)
    return outputs
