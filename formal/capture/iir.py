"""Import the ordered column records emitted by iir.fl.inc.

All field names and enum constructors come from the schema. Only checked
unsigned integers enter generated Lean expressions. IIR.RawBody.decode and
IIR.checkUnit are responsible for instruction and program semantics.
"""
from collections import deque

U32 = (1 << 32) - 1
ID = U32 - 1
ENV = (1 << 31) - 1
U64 = (1 << 64) - 1
CONV = ("flurry_fast", "c_abi", "system_abi", "stdcall", "win64", "sysv64", "cold_cc")
ABI = ("empty", "pointers", "values")
LINK = ("cold", "noMangle", "exportC", "test", "variadic", "weak")
BEHAVIOR = ("terminates", "noTrapOrUnwind", "noFree", "noSync", "readonlyMem",
            "readnoneMem", "hasCapturingEffect")


def _nat(word, maximum):
    if not (word.isascii() and word.isdecimal() and len(word) <= 20 and int(word) <= maximum):
        raise ValueError(f"invalid IIR integer {word!r}, maximum {maximum}")
    return int(word)


def _ty(core, env):
    return f"⟨{core}, {env}⟩"


def _opt(index):
    return "none" if index == U32 else f"some {index}"


def _bool(value):
    return "true" if value else "false"


def _flags(names, bits):
    return ", ".join(f"{name} := {_bool(bit)}" for name, bit in zip(names, bits, strict=True))


def _list(values):
    return "[" + ", ".join(map(str, values)) + "]"


def _span(start, length):
    if start != U32:
        return f".source {start} {length}"
    if length == U32 - 1:
        return ".synthetic"
    if length <= ENV:
        return f".expansion {length}"
    raise ValueError("invalid ItemRelSpan niche")


def _slice(table, start, length):
    if start + length > len(table):
        raise ValueError("IIR side-table slice out of bounds")
    return table[start:start + length]


def _call_flags(bits):
    # VerifyFlags.from_bits and ho_dosl.callsite_is_readonly. The summary
    # has no readnone fact. Never infer one from purity alone.
    if bits >> 15:
        raise ValueError("reserved VerifyFlags bits")
    pure, term, trap, free, sync, effect, fallback = (
        (bits >> i) & 1 for i in (0, 4, 5, 6, 7, 9, 11))
    readonly = pure and sync and free and not effect and not fallback
    flags = (term, trap, free, sync, readonly, False, effect)
    if fallback:
        flags = (False, False, False, False, False, False, True)
    return "{ " + _flags(BEHAVIOR, flags) + " }"


class _Reader:
    def __init__(self, rows):
        self.rows = deque(rows)

    def take(self, tag, *limits):
        row = self.rows.popleft() if self.rows else []
        if not row or row[0] != "i." + tag or len(row) != len(limits) + 1:
            raise ValueError(f"expected i.{tag} with {len(limits)} fields, got {row!r}")
        return tuple(_nat(value, limit) for value, limit in zip(row[1:], limits, strict=True))

    def indexed(self, tag, index, *limits):
        actual, *fields = self.take(tag, U32, *limits)
        if actual != index:
            raise ValueError(f"i.{tag} row {actual} out of sequence, expected {index}")
        return fields

    def physical(self, site, expected=None):
        decl, env = self.indexed("physical", site, ID, len(ABI) - 1)
        if expected is not None and decl != expected:
            raise ValueError("IIR physical key belongs to a different declaration")
        abi, dispatch = bytearray(), bytearray()
        for index in range(16):
            i, a, d = self.indexed("digest", site, 15, 255, 255)
            if i != index:
                raise ValueError(f"i.digest byte {i} out of sequence, expected {index}")
            abi.append(a)
            dispatch.append(d)
        key = (f"{{ decl := {decl}, erased := {int.from_bytes(abi, 'little')}, "
               f"envABI := .{ABI[env]}, dispatchHash := {int.from_bytes(dispatch, 'little')} }}")
        return decl, key

    def column(self, tag, count, limit):
        return [self.indexed(tag, i, limit)[0] for i in range(count)]

    def side_tables(self, counts, decl, n, locals_, callees):
        ne, nd, np, drops, types, leaves, words, views, carried, behavior = counts
        if np:
            raise ValueError("IIR pattern spans require access to the private pattern store")
        env = []
        for i in range(ne):
            local, hole, ptr, core = self.indexed("env", i, len(locals_) - 1, 65535, 1, ID)
            if ptr or hole != i or core != locals_[local][0]:
                raise ValueError("unsupported indirect or inconsistent IIR environment slot")
            env.append(local)
        deliveries = []
        for i in range(nd):
            hole, kind, a, b = self.indexed("delivery", i, 65535, 6, ID, U32)
            # In the current model a delivery is just its source atom.
            # A nonzero target hole, omitted default or local address
            # needs information beyond this representation.
            if hole or kind in (0, 2) or (kind != 4 and b):
                raise ValueError("unsupported IIR delivery mode or target hole")
            if kind == 1 and a >= ne or kind in (3, 4) and a >= len(locals_):
                raise ValueError("IIR delivery source out of range")
            deliveries.append({1: f".rigid {decl} {a}", 3: f".slot {a}", 4: f".field {a} {b}",
                               5: f".globalAddress {a}", 6: f".globalValue {a}"}[kind])

        table = self.column("word", words, U32)
        cleanup = []
        for i in range(leaves):
            body, scrutinee, whole, fs, fc, ls, lc = self.indexed(
                "leaf", i, n - 1, n - 1, 1, U32, U32, U32, U32)
            fields = _slice(table, fs, fc)
            bindings = _slice(table, ls, lc)
            if (whole and fields) or U32 in fields or any(x >= len(locals_) for x in bindings):
                raise ValueError("invalid IIR match leaf drop")
            cleanup.append(f"⟨{body}, {scrutinee}, {_bool(whole)}, {_list(fields)}, {_list(bindings)}⟩")

        args = [_ty(*self.indexed("type", i, ID, ENV)) for i in range(types)]
        instances = []
        for i in range(drops):
            site, method, core, subst, start, size, projected = self.indexed(
                "drop", i, U32, ID, ID, ENV, U32, U32, 1)
            if projected or site not in callees or callees[site][0] != method:
                raise ValueError("IIR drop requires a resolved, non-projected physical witness")
            instances.append(f"⟨{_ty(core, subst)}, some {site}, {callees[site][1]}, "
                             f"{_list(_slice(args, start, size))}⟩")

        ids = self.column("carried", carried, n - 1)
        edges = []
        sites = set()
        for i in range(views):
            site, decision, method, iface, default, core, subst, term = self.indexed(
                "view", i, n - 1, U32, ID, ID, 1, ID, ENV, ID)
            start, size, base, count, has_callee = self.indexed("viewArgs", i, U32, U32, U32, U32, 1)
            actual = _slice(args, start, size)
            inputs = _slice(ids, base, count)
            if ((site, decision) in sites or (default and actual) or any(j >= site for j in inputs)):
                raise ValueError("invalid IIR tag view")
            sites.add((site, decision))
            callee = "some " + self.physical(site, method)[1] if has_callee else "none"
            edges.append(f"⟨some {site}, {decision}, {method}, {iface}, {_bool(default)}, "
                         f"{_ty(core, subst)}, {_list(actual)}, {_list(inputs)}, {term}, {callee}⟩")

        if behavior > n:
            raise ValueError("IIR callsite behavior column longer than body")
        calls = [f"({i}, {_call_flags(bits)})"
                 for i, bits in enumerate(self.column("call", behavior, U32)) if bits]
        tables = dict(envParams=env, deliveries=deliveries, leafDrops=cleanup, drops=instances,
                      tagViews=edges, callsiteBehaviors=calls)
        return "".join(f", {name} := {_list(xs)}" for name, xs in tables.items() if xs)

    def read(self):
        pkg, mod, sym, root, simd, spawn, unsafe, verified = self.take(
            "header", 65534, ID, ENV, ID, U32, U32, 1, 1)
        decl, shape, args, has_receiver = self.take("mono", ID, ENV, U32, 1)
        if args:
            raise ValueError("IIR MonoKey type arguments require a specialization pool")
        receiver = "none"
        if has_receiver:
            iface, core, env = self.take("receiver", ID, ID, ENV)
            receiver = f"some ({iface}, {_ty(core, env)})"
        _, physical = self.physical(U32, decl)
        ret, re, err, ee, eff, fe = self.take("signature", ID, ENV, ID, ENV, ID, ENV)
        conv, *flags = self.take("link", len(CONV) - 1, *([1] * len(LINK)))
        behavior = self.take("behavior", *([1] * len(BEHAVIOR)))
        pending = self.take("pending", *([U32] * 10))
        n, words, nl, np, nc, nn, ns, nb, nk, calls = self.take("count", *([U32] * 10))
        if root >= n:
            raise ValueError("IIR root outside hot column")
        hot, envs, spans, callees = [], [], [], {}
        for i in range(n):
            op, data, core, env, start, length = self.indexed("hot", i, 255, U64, ID, ENV, U32, U32)
            hot.append(f"⟨{op}, {data}, {core}⟩")
            envs.append(env)
            spans.append(_span(start, length))
            if self.rows and self.rows[0] and self.rows[0][0] == "i.physical":
                callees[i] = self.physical(i)
        if len(callees) != calls:
            raise ValueError("IIR callee count mismatch")

        extra = self.column("extra", words, U32)
        locals_ = [self.indexed("local", i, ID, ENV) for i in range(nl)]
        params = []
        for i in range(np):
            slot, core, env, move, attrs = self.indexed("param", i, U32, ID, ENV, 1, 255)
            if slot != U32 and slot >= nl:
                raise ValueError("IIR parameter slot outside locals")
            params.append(f"{{ slot := {_opt(slot)}, ty := {_ty(core, env)}, "
                          f"byMove := {_bool(move)}, ptrAttrs := {attrs} }}")
        copies = list(map(_bool, self.column("copy", nc, 1)))
        nominals = self.column("nominal", nn, ID)
        statics = self.column("static", ns, ID)
        barriers = self.column("barrier", nb, n - 1)
        cold = self.column("cold", nk, n - 1)
        tables = self.side_tables(pending, decl, n, locals_, callees)
        keys = [f"({i}, {key})" for i, (_, key) in callees.items()]
        if self.rows:
            raise ValueError(f"unexpected trailing IIR record {self.rows[0]!r}")
        raw = f"{{ hot := {_list(hot)}, extra := {_list(extra)}, envs := {_list(envs)} }}"
        unit = (
            f"{{ body := raw.decode.get (by decide), root := {root}, "
            f"locals := {_list(_ty(*t) for t in locals_)}, params := {_list(params)}, "
            f"retTy := {_ty(ret, re)}, errorRow := {_ty(err, ee)}, effectRow := {_ty(eff, fe)}, "
            f"key := {{ decl := {decl}, receiver := {receiver}, shape := {shape} }}, "
            f"physicalKey := {physical}, "
            f"link := {{ callConv := .{CONV[conv]}, {_flags(LINK, flags)} }}, "
            f"behavior := {{ {_flags(BEHAVIOR, behavior)} }}, isUnsafe := {_bool(unsafe)}, "
            f"nonDirectVerified := {_bool(verified)}, ownerPkg := {pkg}, ownerModule := {mod}, "
            f"symbol := {sym}, simdStorage := {_opt(simd)}, asyncSpawnTask := {_opt(spawn)}, "
            f"spans := {_list(spans)}, callees := {_list(keys)}, nominals := {_list(nominals)}, "
            f"statics := {_list(statics)}, cBarriers := {_list(barriers)}, coldCalls := {_list(cold)}, "
            f"copyLocals := {_list(copies)}{tables} }}")
        return raw, unit


def decode(rows):
    """Return the expression for a declaration named raw of type IIR.RawBody."""
    return _Reader(rows).read()[0]


def unit(rows):
    """Return an IIR.IirUnit that requires Lean to witness successful raw decoding."""
    return _Reader(rows).read()[1]
