"""Decode one committed Neo Flow capture as a Lean Flow.Columns.Image.

The only emitted identifiers are constants below. Every number is parsed and
range-checked before rendering. The structural and semantic checks on decoded
packets, references and live regions belong to Image.checkedGraph in Lean.
"""

_ABSENT = 2**32 - 1


def _option(raw):
    return "none" if raw == _ABSENT else f"some {raw}"


def _list(values):
    return "[" + ", ".join(map(str, values)) + "]"


def _fields(**fields):
    return "{" + ", ".join(f"{name} := {value}" for name, value in fields.items()) + "}"


def _chain(kind, payload):
    if kind == 2:
        return f".mem_disjoint {payload}"
    if kind == 3:
        return f".effect_token {payload}"
    names = {0: ".system_io", 1: ".volatile_mmio", 4: ".unwind_drop_state"}
    if kind not in names or payload:
        raise ValueError(f"bad Flow state chain {kind}, {payload}")
    return names[kind]


def decode(rows: list[list[str]]) -> str:
    """Read rows in producer order, with the NEO prefix removed."""
    stream = iter(rows)

    def take(tag, *widths, index=None):
        row = next(stream, None)
        if not row or row[0] != "f." + tag:
            raise ValueError(f"expected f.{tag}, got {row!r}")
        words = row[1:]
        if index is not None:
            if not words or words[0] != str(index):
                raise ValueError(f"expected f.{tag} index {index}, got {row!r}")
            words = words[1:]
        if len(words) != len(widths):
            raise ValueError(f"wrong f.{tag} field count")
        values = []
        for word, bits in zip(words, widths):
            if not (word.isascii() and word.isdecimal() and len(word) <= 20):
                raise ValueError(f"invalid unsigned f.{tag} field {word!r}")
            value = int(word)
            if value >= 1 << bits:
                raise ValueError(f"f.{tag} field {value} exceeds u{bits}")
            values.append(value)
        return values

    symbol, epoch, root, sret, sret_bytes, depth = take("header", 32, 64, 32, 32, 32, 32)
    nodes, regions, words, envs, args, chains = take("lengths", 32, 32, 32, 32, 32, 32)
    if depth:
        raise ValueError("attempted to capture a tentative Flow transaction")
    if root >= regions:
        raise ValueError("Flow capture has no valid root region")
    if envs not in (0, nodes):
        raise ValueError("Flow environment column is incomplete")
    if sret != _ABSENT and sret >= 2**31:
        raise ValueError("invalid Flow sret value")
    key = bytes(take("key", 8, index=i)[0] for i in range(16))

    hot = []
    cold = []
    for i in range(nodes):
        op, packed, region, ty, data = take("hot", 8, 16, 32, 32, 64, index=i)
        # Keep the u16 intact until Lean decodes and checks the bit fields.
        hot.append(f"Flow.Columns.Hot.fromPacked {op} {packed} {region} {ty} {data}")
        start, length, origin, dialect, proof = take("cold", 32, 32, 32, 32, 32, index=i)
        cold.append(_fields(span=f"({start}, {length})", origin=origin,
                            dialect=dialect, proofTag=proof))

    def bounds(start, size):
        if start + size > words:
            raise ValueError("Flow region slice exceeds the extra buffer")
        return f"⟨{start}, {size}⟩"

    raw_regions = []
    for i in range(regions):
        kind, purity, owner, parent = take("region", 8, 8, 32, 32, index=i)
        if kind > 4 or purity > 5:
            raise ValueError("invalid Flow region kind or purity")
        a, na, b, nb = take("values", 32, 32, 32, 32, index=i)
        c, nc, d, nd, e, ne = take("state", 32, 32, 32, 32, 32, 32, index=i)
        raw_regions.append(_fields(
            kind=kind, purity=purity, owner=owner, parent=parent,
            args=bounds(a, na), results=bounds(b, nb), stateIn=bounds(c, nc),
            stateOut=bounds(d, nd), nodes=bounds(e, ne),
        ))

    extra = _list(take("extra", 32, index=i)[0] for i in range(words))
    env = _list(take("env", 32, index=i)[0] for i in range(envs))
    types = _list(_option(take("arg", 32, index=i)[0]) for i in range(args))
    states = _list(_chain(*take("chain", 8, 32, index=i)) for i in range(chains))
    if next(stream, None) is not None:
        raise ValueError("trailing records after Flow image")
    return _fields(
        hot=_list(hot), cold=_list(cold), regions=_list(raw_regions), extra=extra,
        envs=env, argTypes=types, chains=states, physicalKey=int.from_bytes(key, "little"),
        symbol=symbol, epoch=epoch, root=root, sret=_option(sret), sretBytes=sret_bytes,
    )
