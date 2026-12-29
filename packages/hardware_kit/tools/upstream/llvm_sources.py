"""Complement expanded TableGen instances with source and native declarations."""

from pathlib import Path
import re

from . import llvm_import
from .native import index, native


def targets(root: Path):
    return [*llvm_import.targets(root), "common"]


def _declarations(source):
    for match in re.finditer(r"(?m)^[ \t]*(class|defm?|multiclass|defset|defvar|include)\b[ \t]*([^\s:;<{(]*)", source.text):
        yield source.record("td." + match[1], match[2], match.start())


def _parse(source):
    if source.path.endswith(".td"):
        return "tablegen_lexical", _declarations(source)
    return "native_lexical", native(source)


def records(root: Path, target: str):
    if target not in targets(root):
        raise ValueError(f"unknown LLVM target {target}")
    llvm = root / "llvm"
    if target == "common":
        folders = [llvm / name for name in ("include/llvm/TargetParser", "lib/TargetParser",
                                             "include/llvm/Target", "include/llvm/IR")]
    else:
        folders = [llvm / "lib/Target" / target]
    for folder in folders:
        extensions = {".td"} if folder.name == "IR" else {".td", ".cpp", ".h", ".inc", ".def"}
        for path in sorted(folder.rglob("*")):
            if path.suffix in extensions and path.is_file():
                yield from index(root, path, _parse)
