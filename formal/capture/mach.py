"""Decode one committed MachFunc into a closed Lean expression.

Preserve every modeled flat column, including instructions removed from
block schedules. Only fixed identifiers and checked numbers become Lean
tokens. The subsequent Mach.Raw.MachFunc.decode checks opcode and CFG data.
"""

_ARCH = ("x86_64", "aarch64")
_CC = ("flurry_fast", "cold_cc", "sysv64", "win64", "c_abi")
_CLASS = ("gpr64", "gpr32", "vec128", "vec256", "vec512", "kmask", "flags")
_ROLE = ("use_vreg", "def_vreg", "early_def_vreg", "tied_use_vreg", "fixed_use",
         "fixed_def", "clobber_preg", "imm32", "imm64_idx", "mem_slot", "block_target", "sym_ref")
_SLOT = ("local_var", "spill", "osdc_drop_node", "osdc_drop_frame", "callee_save",
         "outgoing_arg", "parmov_scratch")
_SPL = ("leaf_block", "break_edge", "continue_edge", "seq_pair", "gamma_branch",
        "theta_loop", "early_exit")
_FLAGS = ("isCall", "isTerminator", "isCopy", "isRemat", "isCold", "hasMemRead",
          "hasMemWrite", "hasSideEffect", "isTwoAddr", "isCommutable", "isMacroFusible",
          "defsFlags", "usesFlags")


def _enum(table, n):
    if n >= len(table):
        raise ValueError(f"unsupported Mach tag {n} for {table!r}")
    return "." + table[n]


def _record(**fields):
    return "{" + ", ".join(f"{k} := {v}" for k, v in fields.items()) + "}"


def _list(values):
    return "[" + ", ".join(map(str, values)) + "]"


def _bool(value):
    if value not in (0, 1):
        raise ValueError(f"invalid Mach bit {value}")
    return "true" if value else "false"


def _id(n):
    if n >= 2**32 - 1:
        raise ValueError("invalid dense Mach ID")
    return n


def _option(n, render=str):
    if n > 2**32:
        raise ValueError("optional Mach payload exceeds u32")
    return "none" if n == 0 else f"some ({render(n - 1)})"


def _location(raw):
    # PhysLoc in mach_ir/src/ids.fl uses a prefix tag. PReg occupies
    # bits 22..29 and the low 22 bits are padding.
    if raw < 2**30:
        reg, pad = divmod(raw, 2**22)
        if pad or (reg >= 72 and reg != 96):
            raise ValueError(f"noncanonical Mach register location {raw}")
        return f".reg {reg}"
    if raw < 2**31:
        return f".stack {raw - 2**30}"
    if raw < 3 * 2**30:
        return f".remat {raw - 2**31}"
    if raw < 7 * 2**29:
        return f".recipe {raw - 3 * 2**30}"
    raise ValueError(f"invalid Mach location {raw}")


def _slice(start, length, count):
    if start + length > count:
        raise ValueError(f"Mach slice {start}+{length} exceeds column length {count}")
    return f"⟨{start}, {length}⟩"


def _spl(kind, *args):
    op = _enum(_SPL, kind)
    if len(args) != (1, 1, 1, 2, 4, 4, 2)[kind]:
        raise ValueError(f"bad {op} arity")
    ids = (1, 1, 1, 2, 3, 3, 1)[kind]
    values = [str(_id(n)) for n in args[:ids]]
    if kind == 4:
        values.append(f"({_option(args[3], _id)})")
    elif kind == 5:
        values.append(str(args[3]))
    elif kind == 6:
        values.append(_bool(args[1]))
    return op + " " + " ".join(values)


def decode(rows: list[list[str]]) -> str:
    """Read the m.* records, stripped of NEO and enclosing stage markers."""
    stream = iter(rows)

    def take(tag, *widths, index=None):
        row = next(stream, None)
        if not row or row[0] != "m." + tag:
            raise ValueError(f"expected m.{tag}, got {row!r}")
        words = row[1:]
        if index is not None:
            if not words or words[0] != str(index):
                raise ValueError(f"expected m.{tag} row {index}, got {row!r}")
            words = words[1:]
        if tag == "spl":
            if not 2 <= len(words) <= 5:
                raise ValueError("invalid SPL arity")
            widths = (8,) + (32,) * (len(words) - 1)
        if len(words) != len(widths):
            raise ValueError(f"wrong m.{tag} field count")
        result = []
        for s, bits in zip(words, widths):
            if not (s.isascii() and s.isdecimal() and len(s) <= 20 and int(s) < 2**bits):
                raise ValueError(f"expected m.{tag} u{bits}, got {s!r}")
            result.append(int(s))
        return result

    arch, name, cc, budget, ssa, epoch, root, depth, undo = take(
        "header", 8, 31, 8, 33, 1, 64, 32, 64, 64)
    if depth or undo:
        raise ValueError("uncommitted Mach transaction")
    hot_n, operand_n, vregs, defs, remats, aliases, assigned = take("columns", *([32] * 7))
    blocks_n, insts, params, succs, preds, args, spl_n = take("cfg", *([32] * 7))
    literals, slots_n, edits, copies = take("storage", 32, 32, 32, 32)
    if defs != vregs or remats != vregs or aliases != vregs or assigned > vregs:
        raise ValueError("inconsistent Mach register columns")
    if root > spl_n:
        raise ValueError("invalid Mach SPL root")

    hot = []
    for i in range(hot_n):
        opcode, mask, sched, chain, start, length = take("hot", 16, 16, 16, 16, 32, 32, index=i)
        bits = {field: "true" for j, field in enumerate(_FLAGS) if mask & (1 << j)}
        flags = _record(**bits, reserved=mask >> len(_FLAGS))
        hot.append(_record(opcode=opcode, flags=flags, schedClass=sched, memChain=chain,
                           operands=_slice(start, length, operand_n)))
    operands = []
    for i in range(operand_n):
        role, cls, payload, aux, flags = take("operand", 8, 8, 32, 8, 8, index=i)
        operands.append(_record(role=_enum(_ROLE, role), cls=_enum(_CLASS, cls), payload=payload,
                                aux=aux, flags=flags))

    def column(tag, count, width, render=_id):
        return _list(render(take(tag, width, index=i)[0]) for i in range(count))

    classes = column("class", vregs, 8, lambda n: _enum(_CLASS, n))
    definitions = column("def", defs, 32, lambda n: _option(n, _id))
    constants = column("remat", remats, 33, _option)
    origins = column("alias", aliases, 32, lambda n: _option(n, _id))
    homes = column("assigned", assigned, 33, lambda n: _option(n, _location))
    blocks = []
    for i in range(blocks_n):
        row = take("block", *([32] * 11), 16, 1, 1, 8, index=i)
        blocks.append(_record(
            insts=_slice(*row[:2], insts), params=_slice(*row[2:4], params),
            succs=_slice(*row[4:6], succs), preds=_slice(*row[6:8], preds),
            edgeArgs=_slice(*row[8:10], args), execWeight=row[10], loopDepth=row[11],
            isCold=_bool(row[12]), isLoopHeader=_bool(row[13]), alignBytes=row[14],
        ))
    schedule = column("inst", insts, 32)
    block_params = column("param", params, 32)
    block_succs = column("succ", succs, 32)
    block_preds = column("pred", preds, 32)
    edge_args = column("arg", args, 32)
    nodes = _list(_spl(*take("spl", index=i)) for i in range(spl_n))
    pool = column("imm", literals, 64, str)
    slots = []
    for i in range(slots_n):
        size, alignment, kind, discard, group, offset, start, end = take(
            "slot", 32, 32, 8, 1, 16, 32, 32, 32, index=i)
        slots.append(_record(sizeBytes=size, alignBytes=alignment, kind=_enum(_SLOT, kind),
                             discardIfUnused=_bool(discard), hotGroup=group,
                             offset=offset if offset < 2**31 else offset - 2**32,
                             liveStart=start, liveEnd=end))
    moves = []
    for i in range(edits):
        block, pos, before, src, dst, cls = take("edit", 32, 32, 1, 32, 32, 8, index=i)
        moves.append(_record(block=_id(block), pos=pos, beforeInst=_bool(before),
                             src=_location(src), dst=_location(dst), cls=_enum(_CLASS, cls)))
    edges = []
    for i in range(copies):
        source, target, pos, src, dst, cls = take("copy", 32, 32, 32, 32, 32, 8, index=i)
        edges.append(_record(fromBlock=_id(source), toBlock=_id(target), succPos=pos,
                             src=_location(src), dst=_location(dst), cls=_enum(_CLASS, cls)))
    if next(stream, None) is not None:
        raise ValueError("trailing records after Mach image")

    raw = _record(
        arch=_enum(_ARCH, arch), name=name, callConv=_enum(_CC, cc), budget=_option(budget),
        ssaValid=_bool(ssa), epoch=epoch, splRoot=_option(root, _id), hot=_list(hot),
        operands=_list(operands), vregClasses=classes, vregDefInst=definitions,
        vregRematConst=constants, vregOrigAlias=origins, vregAssigned=homes, blocks=_list(blocks),
        blockInsts=schedule, blockParams=block_params, blockSuccs=block_succs, blockPreds=block_preds,
        edgeArgs=edge_args, splNodes=nodes, imm64Pool=pool, spillSlots=_list(slots),
        edits=_list(moves), edgeCopies=_list(edges),
    )
    return f"(Flurry.Neo.Mach.Raw.MachFunc.completeAssignments {raw} {assigned} (by decide))"
