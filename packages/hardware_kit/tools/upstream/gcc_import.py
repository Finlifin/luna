"""Offline index of GCC target descriptions before preprocessing or expansion.

Read only local source. Never run a target generator or evaluate a C expression.
The MD reader follows gcc/read-md.cc. All top-level directives survive, even
unnamed patterns, include edges, duplicate names and unknown directive kinds.
Native tables are supplementary lexical observations, not evaluated defaults.
"""
from __future__ import annotations

from collections.abc import Iterator
from pathlib import Path
import re

from .native import Record, Source, index, native

_SHARED = "common"


def _sources(root: Path) -> list[Path]:
    config = root / "gcc/config"
    if not config.is_dir():
        raise ValueError(f"missing GCC target descriptions in {config}")
    return [p for p in (config, root / "gcc/common/config") if p.is_dir()]


def targets(root: Path) -> list[str]:
    dirs = {p.name for base in _sources(root) for p in base.iterdir() if p.is_dir()}
    if _SHARED in dirs:
        raise ValueError(f"GCC target conflicts with {_SHARED} bucket")
    return sorted(dirs | {_SHARED})


# Atoms retain mode suffixes and iterator references. Quoted and braced
# strings preserve raw interior spelling including MD escapes and continuations.
_MD_SKIP = re.compile(r"(?:\s+|;[^\n]*|/\*.*?\*/)+", re.S)
_MD_ATOM = re.compile(r'[^\s();/\[\]"{}]+')
_MD_SPECIAL = re.compile(r'[{}\\]')
_QUOTED = re.compile(r'"(?:[^"\\]|\\.)*"', re.S)


def _md_string(source: Source, start: int) -> int:
    text = source.text
    if text[start] == '"':
        match = _QUOTED.match(text, start)
        if not match:
            source.fail(start, "unterminated quoted string")
        return match.end()
    # GCC's read_braced_string counts unescaped braces even inside C text.
    depth = 1
    pos = start + 1
    while match := _MD_SPECIAL.search(text, pos):
        pos = match.end()
        if match[0] == "\\":
            pos += 1
        elif match[0] == "{":
            depth += 1
        else:
            depth -= 1
            if not depth:
                return pos
    source.fail(start, "unterminated braced string")


def _name(node) -> str:
    if isinstance(node, str):
        return node
    if node[0] == "string":
        return node[1]
    if node[0] == "list" and len(node) == 2:
        return _name(node[1])
    return ""


def _md(source: Source) -> Iterator[Record]:
    text = source.text
    pos = 0
    stack = []
    while pos < len(text):
        if skip := _MD_SKIP.match(text, pos):
            pos = skip.end()
            continue
        ch = text[pos]
        if ch in "([":
            if ch == "[" and not stack:
                source.fail(pos, "expected a top-level directive")
            stack.append((pos, ["list" if ch == "(" else "vector"]))
            pos += 1
        elif ch in ")]":
            if not stack:
                source.fail(pos, "unexpected closing delimiter")
            start, node = stack.pop()
            if (node[0] == "list") != (ch == ")"):
                source.fail(pos, "mismatched delimiter")
            if stack:
                stack[-1][1].append(node)
            else:
                if len(node) < 2 or not isinstance(node[1], str):
                    source.fail(start, "missing machine-description directive")
                kind, args = node[1], node[2:]
                name = _name(args[0]) if args else ""
                if kind == "define_bypass" and len(args) >= 3:
                    name = f"{_name(args[1])}->{_name(args[2])}"
                yield source.record(kind, name, start, args=args)
            pos += 1
        elif not stack:
            source.fail(pos, "unexpected text outside a directive")
        elif ch in '"{':
            end = _md_string(source, pos)
            stack[-1][1].append(["string" if ch == '"' else "brace", text[pos + 1:end - 1]])
            pos = end
        elif token := _MD_ATOM.match(text, pos):
            stack[-1][1].append(token[0])
            pos = token.end()
        else:
            source.fail(pos, "invalid token or unterminated comment")
    if stack:
        source.fail(stack[-1][0], "missing closing delimiter")


def _lines(source: Source, comment: str) -> Iterator[tuple[int, str]]:
    for start, line in zip(source.starts, source.text.split("\n")):
        if not line.lstrip().startswith(comment):
            yield start, line.strip()


def _options(source: Source) -> Iterator[Record]:
    block = []
    for start, line in _lines(source, ";"):
        if line:
            if not block:
                offset = start
            block.append(line)
        elif block:
            yield source.record("option", block[0], offset, fields=block[1:])
            block = []
    if block:
        yield source.record("option", block[0], offset, fields=block[1:])


def _arm(source: Source) -> Iterator[Record]:
    active = None
    for start, line in _lines(source, "#"):
        if not line:
            continue
        words = line.split()
        if words[0] == "begin" and active is None:
            active = words[1:]
            offset = start
            fields = []
        elif words[0] == "end":
            if active != words[1:]:
                source.fail(start, "unmatched ARM block")
            yield source.record("arm_" + active[0], active[1], offset, fields=fields)
            active = None
        elif active:
            fields.append(line)
        elif words[0] == "define":
            yield source.record("arm_" + words[1], words[2], start, fields=words[3:])
        else:
            source.fail(start, "unexpected ARM declaration")
    if active:
        source.fail(offset, "unterminated ARM block")


# Keep original token spelling of expressions inside native tables, excluding
# comments. Mask string literals for delimiter matching without moving offsets.
def _powerpc(source: Source) -> Iterator[Record]:
    # rs6000 uses paired signatures and attributes instead of C macro calls.
    group = ""
    pending = ""
    signature = ""
    for start, line in _lines(source, ";"):
        if not line:
            continue
        if not pending:
            offset = start
        pending += line
        if pending.endswith("\\"):
            pending = pending[:-1] + " "
            continue
        if pending.startswith("["):
            group = pending
            yield source.record("rs6000_group", group, offset)
        elif not signature:
            signature = pending
            sig_offset = offset
        else:
            name = signature.split("(", 1)[0].split()[-1]
            yield source.record("rs6000_builtin", name, sig_offset, group=group,
                                signature=signature, attributes=pending)
            signature = ""
        pending = ""
    if pending or signature:
        source.fail(offset, "incomplete rs6000 declaration")


def _parse(source: Source) -> tuple[str, Iterator[Record]]:
    path = source.path
    if path.endswith((".md", ".md.in")):
        return "md_template" if path.endswith(".in") else "md", _md(source)
    if path.endswith((".opt", ".opt.in", ".opt.urls")):
        return "option", _options(source)
    if path.endswith("/arm-cpus.in"):
        return "arm", _arm(source)
    if path.endswith("/isa-evolution.in"):
        return "feature", (source.record("feature", line.split()[2], pos, fields=line.split())
                           for pos, line in _lines(source, "#") if line)
    if path.endswith(("/rs6000-builtins.def", "/rs6000-overload.def")):
        return "powerpc", _powerpc(source)
    if path.endswith((".def", ".cc", ".h", ".c", ".inc")):
        return "native_lexical", native(source)
    return "lines", iter(())


def records(root: Path, target: str) -> Iterator[Record]:
    if target not in targets(root):
        raise ValueError(f"unknown GCC target {target!r}")
    for base in _sources(root):
        files = base.iterdir() if target == _SHARED else (base / target).rglob("*")
        for path in sorted(p for p in files if p.is_file()):
            yield from index(root, path, _parse)
    if target == _SHARED:
        # read-md and the target generators also consume shared inputs
        # outside the per-architecture config trees.
        for name in ("common.md", "common.opt", "common.opt.urls", "config.gcc",
                     "params.opt", "params.opt.urls", "target.def", "target-insns.def",
                     "machmode.def", "insn-notes.def"):
            path = root / "gcc" / name
            if path.is_file():
                yield from index(root, path, _parse)
