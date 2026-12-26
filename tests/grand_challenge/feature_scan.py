"""Structural feature evidence from Stage-0 `luna dump --emit ast`.

Pass only one challenge's implementation and tests to scan(). These checks
can observe syntax such as an ownership predicate or a consuming receiver.
Binding resolution, reachability, complexity and execution still need the
compiler, differential tests and review. Imports and literal text earn no credit.
"""
from __future__ import annotations

from collections import defaultdict
from dataclasses import dataclass, field
import re


# AstDisplay quotes snippets (including escaped quotes and Rust \u{...}).
# Keep quoted payloads opaque. Absent optional child slots print as invalid nodes.
_TOKEN = re.compile(r'\s+|\(<invalid node>\)|"(?:[^"\\]|\\.)*"|[()\[\]]|[^\s()\[\]"]+')
_NF = "NormalFormHeadApplication"


@dataclass(slots=True)
class _Node:
    kind: str
    children: list[_Node] = field(default_factory=list)
    atom: str = ""

    def walk(self):
        pending = [self]
        while pending:
            node = pending.pop()
            yield node
            if node.kind not in {"UseStatement", "TokenBuffer", "Str", "Char"}:
                pending.extend(node.children)

    def path(self) -> str:
        parts = []
        node = self
        while node.kind in {_NF, "Projection"}:
            if node.kind == "Projection":
                parts.append(node.children[1].atom)
            node = node.children[0]
        if node.kind in {"Id", "SelfLower", "SelfCap"}:
            parts.append(node.atom)
        return ".".join(reversed(parts))

    def name(self) -> str:
        return self.path().rsplit(".", 1)[-1]


def _parse(dump: str) -> _Node:
    # Explicit stack handles deeply nested dumps without Python recursion.
    stack = [_Node("root")]
    pos = 0
    for match in _TOKEN.finditer(dump):
        if match.start() != pos:
            raise ValueError(f"invalid AST quoting at offset {pos}")
        pos = match.end()
        token = match[0]
        if token.isspace():
            continue
        top = stack[-1]
        if token in ("(", "["):
            stack.append(_Node("" if token == "(" else "[]"))
        elif token in (")", "]"):
            if len(stack) == 1 or top.kind in {"", "<>"} or (token == "]") != (top.kind == "[]"):
                raise ValueError(f"unbalanced AST at offset {pos}")
            stack.pop()
            stack[-1].children.append(top)
        elif token == "(<invalid node>)":
            top.children.append(_Node("absent"))
        elif not top.kind:
            if not token.isidentifier() or token == "Invalid":
                raise ValueError(f"invalid AST node {token!r}")
            top.kind = token
        elif token in {"<", ">", "<>"} and top.kind in {
            "NormalFormHeadDef", "TypealiasDef", "NewtypeDef", "AssocDecl", "CaseDef"
        }:
            # These delimit head parameters, distinct from call arguments.
            if token == "<":
                stack.append(_Node("<>"))
            elif token == "<>":
                top.children.append(_Node("<>"))
            else:
                raise ValueError("unbalanced AST parameter list")
        elif token == ">" and top.kind == "<>":
            stack.pop()
            stack[-1].children.append(top)
        elif top.kind in {"root", "FileScope"} or token == "<invalid" or (top.atom and top.kind != "[]"):
            raise ValueError(f"unexpected AST payload {token!r}")
        else:
            top.atom = token
    if pos != len(dump) or len(stack) != 1 or len(stack[0].children) != 1:
        raise ValueError("expected one complete Stage-0 AST")
    root = stack[0].children[0]
    if root.kind != "FileScope":
        raise ValueError("expected a FileScope AST")
    return root


def _allocator_clause(group: _Node) -> bool:
    defaults = {c.children[0].name() for c in group.children
                if c.kind == "OptionalDeclClause" and c.children[1].name() == "Type"
                and c.children[2].name() == "DefaultAllocator"}
    bounds = {b.children[0].name() for c in group.children if c.kind == "Requires"
              for b in c.walk() if b.kind == "TraitBound" and b.children[1].name() == "Allocator"}
    for c in group.children:
        if c.kind != "QuoteDeclClause" or c.children[0].kind != "OptionalDeclClause":
            continue
        _, ty, default = c.children[0].children
        if (ty.kind == "LiftType" and ty.children[0].kind == "PointerType"
                and ty.children[0].children[0].name() in defaults & bounds
                and default.path().split(".")[-2:] == ["DefaultAllocator", "default"]):
            return True
    return False


def _allocators(fn: _Node) -> set[str]:
    """Allocator expressions in this function's error row."""
    names = set()
    for row in fn.children[2].walk():
        if row.kind != "ErrorQualifiedType":
            continue
        err = row.children[0]
        if (err.kind == "Application" and len(err.children) == 2
                and err.children[0].name() == "DecideAllocErr"):
            names.add(err.children[1].path())
    return names - {""}


def _delivers(fn: _Node) -> bool:
    allocators = _allocators(fn)
    if not allocators:
        return False
    for call in fn.children[-1].walk():
        if call.kind != "Application":
            continue
        head = call.children[0]
        if (head.kind == _NF and head.name() == "deliver_alloc" and len(head.children) == 2
                and head.children[1].path() in allocators):
            return True
    return False


def _owner_predicate(group: _Node) -> bool:
    owners = {c.children[0].children[0].name() for c in group.children
              if c.kind == "QuoteDeclClause" and c.children[0].kind == "TypeBoundDeclClause"
              and c.children[0].children[1].kind == "PointerType"}
    for clause in group.children:
        if clause.kind != "Requires":
            continue
        for expr in clause.walk():
            if expr.kind != "BoolEq":
                continue
            sides = {x.children[1].path() for x in expr.children
                     if x.kind == _NF and x.name() == "Id" and len(x.children) == 2}
            if "self" in sides and sides & owners:
                return True
    return False


def _niche_check(eq: _Node, handles: set[str]) -> bool:
    if not all(c.kind == "Application" and len(c.children) == 2
               and c.children[0].path() == "Type.size_of" for c in eq.children):
        return False
    a, b = [c.children[1] for c in eq.children]
    if b.kind == "OptionalType":
        a, b = b, a
    return a.kind == "OptionalType" and a.children[0] == b and b.name() in handles


def _declaration(attr: _Node) -> _Node:
    while attr.kind in {"Attribute", "AttributeSetTrue", "Pub", "Private"}:
        attr = attr.children[-1]
    return attr


def _borrow_contract(fn: _Node) -> bool:
    # Borrowed parameters and receiver fields can be named directly.
    _, params, result, clauses, _ = fn.children
    inputs = {p.children[0].name() for p in params.children if p.kind == "TypeBoundParam"}
    if any(p.kind in {"SelfParam", "SelfRefParam"} for p in params.children):
        inputs.add("self")
    borrowed = []
    for node in result.walk():
        if node.kind != "ReachabilityQualifiedType":
            continue
        region = node.children[0]
        base = region
        while base.kind in {"Projection", "Deref", "IndexApplication"}:
            base = base.children[0]
        if base.name() in inputs:
            borrowed.append(region)
    if not borrowed:
        return False
    for clause in clauses.children:
        for op in clause.walk():
            if op.kind != "Application":
                continue
            if (clause.kind, op.children[0].name()) in {("Outcomes", "read"), ("Requires", "separated")}:
                if any(arg in borrowed for arg in op.children[1:]):
                    return True
    return False


def _invariant(fn: _Node) -> bool:
    if fn.children[0].name() != "verify_invariants":
        return False
    body = fn.children[-1]
    if body.kind == "Block" and len(body.children) == 1:
        body = body.children[0]
    if body.kind == "ReturnStatement" and body.children[1].kind == "absent":
        body = body.children[0]
    return body.kind not in {"absent", "Bool", "Undefined"}


def _explicit_order(arg: _Node) -> bool:
    orders = {"relaxed", "acquire", "release", "acq_rel"}
    if arg.kind == "Symbol":
        return arg.atom.startswith(".") and arg.atom[1:] in orders
    return (arg.kind == "Projection" and arg.children[0].name() == "AtomicOrdering"
            and arg.name() in orders)


def _features(nodes: dict[str, list[_Node]]) -> set[str]:
    found = set()
    calls = nodes["Application"]
    invoked = {c.children[0].name() for c in calls}
    heads = {n.name() for n in nodes[_NF]}
    traits = defaultdict(set)
    for impl in nodes["ImplTraitDef"] + nodes["NamedImplTraitDef"]:
        trait, target, _, _ = impl.children[-4:]
        traits[trait.name()].add(target.name())
    attributes = defaultdict(set)
    handles = traits["OptionCase"].copy()
    for attr in nodes["Attribute"] + nodes["AttributeSetTrue"]:
        key = attr.children[0]
        if key.kind == "Application":
            key = key.children[0]
        declaration = _declaration(attr)
        attributes[declaration.kind].add(key.path())
        if declaration.kind == "EnumDef" and key.path() == "attrs.layout.discrete_tag":
            handles.add(declaration.children[0].name())

    groups = nodes["[]"]
    # Public wrappers may delegate to a private helper that performs delivery.
    public = [_declaration(p) for p in nodes["Pub"]]
    if (any(_allocator_clause(g) for g in groups)
            and any(_allocators(f) for f in public if f.kind == "Function")
            and any(_delivers(f) for f in nodes["Function"])):
        found.add("F01")
    if any(_owner_predicate(g) for g in groups):
        found.add("F02")
    if handles and any(_niche_check(eq, handles) for eq in nodes["BoolEq"]):
        found.add("F03")
    if ("BitVec" in heads or any(v.children[1].name() == "bitvec" for v in nodes["TakeView"])
            or attributes["StructDef"] & {"attrs.packed.bit", "attrs.packed.byte"}):
        found.add("F04")
    if "SoaVec" in heads and nodes["PostMatch"] and any(
            traits[v] & traits["Stable" + v]
            for v in ("VariantPatternView", "StructPatternView", "ListPatternView")):
        found.add("F05")
    if nodes["ReachabilityQualifiedType"] and (
            (nodes["Outcomes"] and "spec" in attributes["Function"])
            or any(_borrow_contract(f) for f in nodes["Function"])):
        found.add("F06")
    if traits["Linear"] and (
            any(i.children[-3].name() in traits["Linear"] and any(
                n.kind == "SelfParam" for n in i.children[-1].walk())
                for i in nodes["ImplDef"] + nodes["NamedImplDef"])
            or any(param.children[1].name() in traits["Linear"] for param in nodes["TypeBoundParam"])):
        found.add("F07")
    if (nodes["ErrorQualifiedType"] and nodes["OptionalType"]
            and (nodes["ErrorPropagation"] or nodes["ErrorElimination"] or nodes["ErrorNew"])):
        found.add("F08")
    if (nodes["AlgebraicEffect"] or nodes["EffectQualifiedType"]) and (
            nodes["EffectPropagation"] or nodes["EffectElimination"]):
        found.add("F09")
    if (heads & {"BoundedStackPool", "CertifiedSlabPool"} and nodes["HandlerApplication"]
            and any(c.children[0].kind == "TypeBoundParam"
                    and c.children[0].children[1].name() == "Continuation" for c in nodes["CatchParam"])):
        found.add("F10")
    if (nodes["ComptimeBlock"] or "comptime" in attributes["Function"]
            or ("attrs.comptime_phase" in attributes["Function"]
                and "comptime" in attributes["ImplTraitDef"])
            or (nodes["QuoteExpr"] and nodes["ContextualExprType"])
            or any(c.children[0].path().startswith("meta.reflection.") for c in calls)):
        found.add("F11")
    if (("verify_invariants" in invoked and any(_invariant(f) for f in nodes["Function"]))
            or any({"Ensures", "Requires"} <= {c.kind for c in g.children} for g in groups)):
        found.add("F12")
    pipeline = {"attrs.pipeline." + name for name in
                ("profile", "with_rules", "schedule", "joint_ra_sched", "multiversion")}
    if "Simd" in heads and attributes["Function"] & pipeline:
        found.add("F13")
    atomic = re.compile(r"Atomic(?:[UI](?:8|16|32|64|128|size)|Bool|Ptr)?")
    has_atomic = (heads & {"Atomic", "AtomicPtr"} or any(
        atomic.fullmatch(d.children[1].name()) for d in nodes["StructField"] + nodes["TypeBoundParam"])
        or any(c.children[0].kind == "Projection" and c.children[0].name() == "new"
               and atomic.fullmatch(c.children[0].children[0].name()) for c in calls))
    operations = {"load", "store", "swap", "compare_exchange", "compare_exchange_weak",
                  "fetch_add", "fetch_sub", "fetch_or", "fetch_and", "fetch_xor",
                  "fetch_max", "fetch_min", "fetch_update"}
    if has_atomic and any(
            call.children[0].kind == "Projection" and call.children[0].name() in operations
            and any(_explicit_order(arg) for arg in call.children[1:]) for call in calls):
        found.add("F14")
    return found


def scan(dumps: list[str]) -> set[str]:
    """Return F01..F14 syntax evidence. Reject invalid or missing dumps."""
    if not dumps:
        raise ValueError("no AST dumps")
    nodes = defaultdict(list)
    for dump in dumps:
        for node in _parse(dump).walk():
            nodes[node.kind].append(node)
    try:
        return _features(nodes)
    except (IndexError, ValueError) as exc:
        raise ValueError("unexpected Stage-0 AST node shape") from exc


def suite_calls(dumps: list[str]) -> set[str]:
    """Inspect the actual function bodies, excluding comments and imports."""
    return {call.children[0].name()
            for dump in dumps for node in _parse(dump).walk() if node.kind == "Function"
            for call in node.children[-1].walk() if call.kind == "Application" and call.children}


def uses_simd(dumps: list[str]) -> bool:
    """Require an actual type application even when pipeline attributes are blocked."""
    return any(node.kind == _NF and node.children and node.children[0].name() == "Simd"
               for dump in dumps for node in _parse(dump).walk())
