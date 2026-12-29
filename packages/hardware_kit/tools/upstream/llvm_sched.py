"""Read LLVM 21 MC scheduling tables emitted by TableGen, without compiling C++.

Indices are local to one TableGen entry point. Class slices are [offset, count]
in the corresponding mc.* table. A variant requires the target's resolver.
Neither invalid nor variant classes have a statically usable micro-op count.
"""

import ast
from collections import defaultdict
from collections.abc import Iterator
from pathlib import Path
import re
import subprocess
import tempfile

Record = tuple[str, str, object]
_ARRAY = re.compile(
    r"^(?:static|extern) (?:const|constexpr) (?:llvm::)?"
    r"(MC\w+|SubtargetFeatureKV|SubtargetSubTypeKV|InstrItinerary|InstrStage|unsigned) "
    r"(\w+)(?:\[\])? = \{\n(.*?)^\};", re.M | re.S
)
_CLASS = re.compile(r"\{DBGFIELD\((?:/\*(.*?)\*/ )?\d+\)\s+([^}]+)\},")
_CPU = re.compile(r'\{ "([^"]+)", \{ \{ \{ (.*?) \} \} \}, \{ \{ \{ (.*?) \} \} \}, &(\w+) \},')
_FEATURE = re.compile(
    r'\{ "([^"]+)", ("(?:[^"\\]|\\.)*"), \w+::(\w+), \{ \{ \{ (.*?) \} \} \} \},'
)
_OP = re.compile(r"\s*\{ (.+) \},\s*// Inst #(\d+) = (\S+)")
_DEFAULTS = ("IssueWidth", "MicroOpBufferSize", "LoopMicroOpBufferSize",
             "LoadLatency", "HighLatency", "MispredictPenalty")


def _fields(text: str) -> list[str]:
    return [part.strip() for part in re.sub(r"//[^\n]*", "", text).strip().rstrip(",").split(",")]


def _items(body: str):
    for line in body.splitlines():
        init = line.split("//", 1)[0].strip().rstrip(",")
        if not init:
            continue
        if not (init.startswith("{") and init.endswith("}")):
            raise ValueError(f"unexpected initializer {init[:100]}")
        yield _fields(init[1:-1])


def _flag(name: str) -> bool:
    return {"false": False, "true": True}[name]


def _feature_ids(words: str) -> list[int]:
    """Preserve feature indices without requiring unsigned 64-bit JSON values."""
    bits = []
    for i, word in enumerate(_fields(words)):
        mask = int(word.removesuffix("ULL"), 16)
        bits.extend(64 * i + b for b in range(64) if mask & (1 << b))
    return bits


def _classes(model, body, count, tables, resource_count):
    index = 0
    for line in body.splitlines():
        init = line.split("//", 1)[0].strip()
        if not init:
            continue
        match = _CLASS.fullmatch(init)
        if not match:
            raise ValueError(f"unexpected class {model}/{index}: {init[:140]}")
        name, fields = match.groups()
        uops, begin, end, retire, *ranges = _fields(fields)
        uops = int(uops)
        status = {8191: "invalid", 8190: "variant"}.get(uops, "static")
        if not 0 <= uops <= 8191 or len(ranges) != 6:
            raise ValueError(f"invalid class {model}/{index}")
        value = dict(name=name or "InvalidSchedClass", status=status,
                     micro_ops=uops if status == "static" else None,
                     begin_group=_flag(begin), end_group=_flag(end), retire_ooo=_flag(retire))
        for j, (kind, data) in enumerate(tables.items()):
            start, size = map(int, ranges[2 * j:2 * j + 2])
            if start < 0 or size < 0 or start + size > len(data):
                raise ValueError(f"bad {kind} range for {model}/{index}")
            if kind == "write_resource":
                for item in data[start:start + size]:
                    if not 0 <= item["resource"] < resource_count:
                        raise ValueError(f"invalid resource for {model}/{index}")
            value[kind] = [start, size]
        yield "mc.class", f"{model}/{index}", value
        index += 1
    if index != count:
        raise ValueError(f"{model}: expected {count} classes, got {index}")


def _resources(model, body, count, subunits):
    index = 0
    for name, units, parent, buffer, ptr in _items(body):
        children = []
        if ptr not in ("0", "nullptr"):
            base, offset = ptr.split(" + ")
            if base != model + "ProcResourceSubUnits":
                raise ValueError(f"unknown subunit table {base}")
            children = subunits[int(offset):int(offset) + int(units)]
            if len(children) != int(units) or not all(0 < x < count for x in children):
                raise ValueError(f"invalid subunit range {model}/{index}")
        if not 0 <= int(parent) < count:
            raise ValueError(f"invalid parent {model}/{index}")
        yield "mc.resource", f"{model}/{index}", dict(
            name=name.strip('"'), units=int(units), super=int(parent),
            buffer=int(buffer), sub_units=children)
        index += 1
    if index != count:
        raise ValueError(f"{model}: expected {count} resources, got {index}")


def _extra(tables, name):
    rob, retire, files, nfiles, costs, ncosts, load, store = _fields(tables["MCExtraProcessorInfo"][name])
    reg_costs = [dict(register_class=reg, cost=int(cost), eliminate=bool(int(elim)))
                 for reg, cost, elim in _items(tables["MCRegisterCostEntry"][costs])]
    reg_files = []
    for label, size, count, start, moves, zero in _items(tables["MCRegisterFileDesc"][files]):
        if int(start) + int(count) > len(reg_costs):
            raise ValueError(f"invalid cost range {files}/{label}")
        reg_files.append(dict(name=label.strip('"'), registers=int(size),
                              costs=[int(start), int(count)], max_moves=int(moves),
                              zero_moves_only=bool(int(zero))))
    if int(nfiles) != len(reg_files) or int(ncosts) != len(reg_costs):
        raise ValueError(f"invalid register file sizes for {name}")
    return dict(reorder_buffer=int(rob), max_retire=int(retire), load_queue=int(load),
                store_queue=int(store), register_files=reg_files, register_costs=reg_costs)


def _itineraries(tables):
    if not tables["InstrItinerary"]:
        return
    stages, = tables["InstrStage"].values()
    stages = re.findall(r"\{([^{}]*)\}", re.sub(r"//[^\n]*", "", stages))
    for i, stage in enumerate(stages):
        cycles, units, step, reservation = _fields(stage)
        kind = reservation.removeprefix("(llvm::InstrStage::ReservationKinds)")
        yield "mc.stage", str(i), dict(
            cycles=int(cycles), units=[] if units == "0" else units.split(" | "),
            next_cycle=int(step), reserved={"llvm::InstrStage::Required": False, "0": False, "1": True}[kind])
    cycles, = [_fields(s) for k, s in tables["unsigned"].items() if k.endswith("OperandCycles")]
    paths, = [_fields(s) for k, s in tables["unsigned"].items() if k.endswith("ForwardingPaths")]
    for i, (cycle, path) in enumerate(zip(cycles, paths, strict=True)):
        yield "mc.operand", str(i), dict(cycles=int(cycle), bypass=None if path == "0" else path)
    for name, body in tables["InstrItinerary"].items():
        if "uint16_t(~0U)" not in body:
            raise ValueError(f"missing end marker for {name}")
        for index, row in enumerate(_items(body)):
            if row[1] == "uint16_t(~0U)":
                continue
            uops, a, b, c, d = map(int, row)
            if not (0 <= a <= b <= len(stages) and 0 <= c <= d <= len(cycles)):
                raise ValueError(f"invalid itinerary {name}/{index}")
            yield "mc.itinerary", f"{name}/{index}", dict(
                micro_ops=uops, stage=[a, b - a], operand=[c, d - c])


def _closure(seeds, implications):
    # Match MCSubtargetInfo::SetImpliedBits. Keep explicit ISA and tuning
    # roots separate, including unnamed bits with no command line switch.
    todo = list(seeds)
    reached = set(seeds)
    while todo:
        for bit in implications.get(todo.pop(), ()):
            if bit not in reached:
                reached.add(bit)
                todo.append(bit)
    return sorted(reached)


def _schedule(text: str, header: str) -> Iterator[Record]:
    tables = defaultdict(dict)
    for kind, name, body in _ARRAY.findall(text):
        tables[kind][name] = body
    defaults = dict(re.findall(r"static const unsigned Default(\w+) = (\d+);", header))
    enum = text.split("#endif // GET_SUBTARGETINFO_ENUM", 1)[0]
    feature_ids = {}
    for symbol, bit in re.findall(r"^  (\w+) = (\d+),", enum, re.M):
        feature_ids[symbol] = int(bit)
        yield "mc.feature", bit, dict(name=symbol)
    bits = set(feature_ids.values())
    implications = {}
    if bits and not tables["SubtargetFeatureKV"]:
        raise ValueError("missing feature table")
    for body in tables["SubtargetFeatureKV"].values():
        for line in body.splitlines():
            match = _FEATURE.fullmatch(line.strip())
            if not match:
                raise ValueError(f"invalid feature row {line}")
            name, description, symbol, words = match.groups()
            implied = _feature_ids(words)
            bit = feature_ids[symbol]
            if not bits.issuperset(implied) or implications.setdefault(bit, implied) != implied:
                raise ValueError(f"unknown or inconsistent feature for {name}")
            yield "mc.flag", name, dict(bit=bit, symbol=symbol, implies=implied,
                                         description=ast.literal_eval(description))
    spans = {}
    for table, kind, keys in (
        ("MCWriteProcResEntry", "write_resource", ("resource", "release", "acquire")),
        ("MCWriteLatencyEntry", "write_latency", ("cycles", "write_id")),
        ("MCReadAdvanceEntry", "read_advance", ("use_index", "write_id", "cycles")),
    ):
        body, = tables[table].values()
        data = spans[kind] = []
        for index, row in enumerate(_items(body)):
            value = dict(zip(keys, map(int, row), strict=True))
            data.append(value)
            yield "mc." + kind, str(index), value
    yield from _itineraries(tables)
    for model, body in tables["MCSchedModel"].items():
        fields = _fields(body)
        named = dict(zip(_DEFAULTS, fields[:6], strict=True))
        defaulted = [k for k, v in named.items() if v == "MCSchedModel::Default" + k]
        numbers = [int(defaults[k] if k in defaulted else v) for k, v in named.items()]
        post, complete, intervals, pid, res, cls, nr, nc, _, itin, extra = fields[6:]
        value = dict(zip(("issue_width", "micro_op_buffer", "loop_micro_op_buffer",
                          "load_latency", "high_latency", "mispredict_penalty"), numbers, strict=True))
        value.update(defaulted=defaulted, post_ra=_flag(post), complete=_flag(complete),
                     intervals=_flag(intervals), id=int(pid), resources=int(nr), classes=int(nc),
                     itinerary=None if itin == "nullptr" else itin)
        if itin != "nullptr" and itin not in tables["InstrItinerary"]:
            raise ValueError(f"missing itinerary {itin}")
        if extra != "nullptr":
            value["extra"] = _extra(tables, extra.removeprefix("&"))
        yield "mc.model", model, value
        if int(nr):
            subs = _fields(tables["unsigned"][model + "ProcResourceSubUnits"])
            yield from _resources(model, tables["MCProcResourceDesc"][res], int(nr), list(map(int, subs)))
        if int(nc):
            yield from _classes(model, tables["MCSchedClassDesc"][cls], int(nc), spans, int(nr))
    cpus, = tables["SubtargetSubTypeKV"].values()
    for line in cpus.splitlines():
        match = _CPU.fullmatch(line.strip())
        if not match or match[4] not in tables["MCSchedModel"]:
            raise ValueError(f"invalid CPU or missing scheduler {line}")
        features, tune = _feature_ids(match[2]), _feature_ids(match[3])
        if not bits.issuperset(features + tune):
            raise ValueError(f"unknown feature ID for {match[1]}")
        yield "mc.cpu", match[1], dict(model=match[4], feature_bits=features, tune_bits=tune,
                                      feature_closure=_closure(features, implications),
                                      tune_closure=_closure(tune, implications))


def _opcodes(path: Path) -> Iterator[Record]:
    # MCInstrDesc entries are listed backwards. Validate each against its enum.
    names = {}
    count = None
    with path.open() as stream:
        for line in stream:
            if count is None:
                item = re.fullmatch(r"\s+(\w+)\s*= (\d+),?\s*", line)
                if item:
                    if item[1] == "INSTRUCTION_LIST_END":
                        count = int(item[2])
                        if count != len(names):
                            raise ValueError("incomplete opcode enum")
                    else:
                        names[int(item[2])] = item[1]
            if "// Inst #" not in line:
                continue
            match = _OP.match(line)
            if not match:
                raise ValueError(f"invalid MCInstrDesc: {line[:120]}")
            fields = _fields(match[1])
            number, operands, defs, size, sched, uses, idefs = map(int, fields[:7])
            if number != int(match[2]) or names.pop(number) != match[3]:
                raise ValueError(f"opcode mismatch {match[3]}")
            yield "mc.opcode", match[3], dict(
                id=number, sched_class=sched, size=size, operands=operands, defs=defs,
                implicit_uses=uses, implicit_defs=idefs, flags=re.findall(r"MCID::(\w+)", fields[9]),
                target_flags=fields[10].removesuffix("ULL"))
    if not count or names:
        raise ValueError(f"missing MCInstrDesc entries, e.g. {list(names.values())[:3]}")


def _parse(header: str, subtarget: Path, instr_info: Path, prefix: str) -> Iterator[Record]:
    # Keep only one file in memory at once. Itinerary-only targets can use
    # nonzero class IDs even though they define no MCSchedClassDesc array.
    class_count = 0
    for kind, key, value in _schedule(subtarget.read_text(), header):
        if kind == "mc.model":
            class_count = max(class_count, value["classes"])
        yield prefix + kind, key, value
    for kind, key, value in _opcodes(instr_info):
        if class_count and value["sched_class"] >= class_count:
            raise ValueError(f"unknown class for {key}")
        yield prefix + kind, key, value


def _entries(root: Path, target: str):
    if not re.fullmatch(r"[A-Za-z0-9_]+", target):
        raise ValueError(f"invalid LLVM target {target!r}")
    # Follow the active definition at each tablegen command. This also picks
    # up secondary targets like R600 without importing unrelated GISel tables.
    cmake = (root / "llvm/lib/Target" / target / "CMakeLists.txt").read_text()
    selected = {}
    entry = None
    for line in cmake.splitlines():
        definition = re.match(r'\s*set\(LLVM_TARGET_DEFINITIONS\s+"?(\w+)\.td"?\s*\)', line)
        if definition:
            entry = definition[1]
        generator = re.match(r"\s*tablegen\(LLVM\s+\S+\s+-gen-(subtarget|instr-info)\b", line)
        if generator:
            selected.setdefault(entry, set()).add(generator[1])
    if not selected or None in selected or any(len(kinds) != 2 for kinds in selected.values()):
        raise ValueError(f"incomplete MC TableGen definitions for {target}")
    for i, entry in enumerate(selected):
        yield entry, entry + "." if i else ""


def targets(root: Path):
    from .llvm_import import targets as llvm_targets
    return llvm_targets(root)


def cached_records(root: Path, target: str, directory: Path) -> Iterator[Record]:
    """Replay a pair of generated files per entry from a trusted build of the same revision."""
    header = (root / "llvm/include/llvm/MC/MCSchedule.h").read_text()
    for entry, prefix in _entries(root, target):
        yield from _parse(header, directory / (entry + "-subtarget.inc"),
                          directory / (entry + "-instr-info.inc"), prefix)


def records(root: Path, target: str) -> Iterator[Record]:
    """Generate one target at a time. AMDGPU and R600 have distinct MC tables."""
    llvm = root / "llvm"
    directory = llvm / "lib/Target" / target
    with tempfile.TemporaryDirectory() as tmp:
        for entry, _ in _entries(root, target):
            for kind in ("subtarget", "instr-info"):
                output = Path(tmp) / f"{entry}-{kind}.inc"
                subprocess.run(["llvm-tblgen-21", "-I", llvm / "include", "-I", directory,
                                "--gen-" + kind, directory / (entry + ".td"), "-o", output],
                               check=True, timeout=300)
        yield from cached_records(root, target, Path(tmp))
