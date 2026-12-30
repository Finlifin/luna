#!/usr/bin/env python3
"""Verify the stable attribute key mapping across both compilers and the public API."""
from collections import Counter
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parents[2]


def verify(stage0: Path, neo: Path, attrs: Path, manuals: list[Path]) -> int:
    rust = stage0.read_text().split("const OFFICIAL_ATTRIBUTE_KEYS:", 1)[1].split("];", 1)[0]
    keys = re.findall(r'"(__flurry_\w+)"', rust)
    if not keys or len(set(keys)) != len(keys):
        raise ValueError("empty or repeated official key in the Stage-0 registry")

    # The Rust table is append-only. A new key cannot silently renumber an
    # existing ID, even when the name-to-enum lookup still works.
    flurry = neo.read_text().split("test official_keys_", 1)[0]
    ids = re.findall(r"^\s*(\w+)\s*=\s*(\d+),", flurry, re.M)
    bindings = re.findall(r'"(__flurry_\w+)"\s*=>\s*Self\.(\w+)', flurry)
    expected = [(key, key.removeprefix("__flurry_")) for key in keys]
    if Counter(bindings) != Counter(expected):
        raise ValueError("Neo must map each official key to its own attribute ID")
    if Counter(ids) != Counter((name, str(i)) for i, (_, name) in enumerate(expected, 1)):
        raise ValueError("Neo attribute IDs disagree with the append-only registry")

    constructors = set()
    for file in attrs.rglob("*.fl"):
        body = re.sub(r"--[^\n]*|\{-[\s\S]*?-\}", "", file.read_text())
        if re.search(r"\b__flurry_\w+\s*:", body):
            raise ValueError(f"reserved Object literal in {file}")
        constructors.update(re.findall(r"official_entry\s*\([^,]+,\s*\.(__flurry_\w+)", body))
    for label, found in [(attrs, constructors)] + [
        (path, set(re.findall(r"\b__flurry_\w+", path.read_text()))) for path in manuals
    ]:
        if set(keys) != found:
            raise ValueError(f"{label} differs from the attribute registry: {sorted(set(keys) ^ found)}")
    return len(keys)


if __name__ == "__main__":
    count = verify(
        ROOT / "compiler/comptime_vm/src/reflection.rs",
        ROOT / "compiler-neo/base/src/builtin_attrs.fl",
        ROOT / "library/attrs",
        [d / "docs/comptime/official-attribute-keys.md" for d in (ROOT, ROOT / "i18n/zh-CN")],
    )
    print(f"Verified {count} attribute IDs, constructors and bilingual registry entries")
