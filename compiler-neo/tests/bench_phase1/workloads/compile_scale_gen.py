#!/usr/bin/env python3
"""Synthetic N-function atomic CGU Flurry project generator.

Generates a deterministic, multi-module, zero-dead-code Flurry package with N
distinct functions (`100`, `1_000`, `10_000`, ...) chained into a single
deterministic `u64` checksum in `src/main.fl`.

Used by `run_phase1_bench.py` for:
1. `--mode debug-speed`: cold compile+hydrate throughput (`TPDE` vs `LLVM -O0`,
   gate >= 20x) and single-function warm incremental hot-patch latency
   (`--touch-single-fn`, gate < 5 ms via `luna_hydrate` Path 1 `Wild`).
2. `--mode streaming-rss`: Path 2 (parallel in-memory) vs Path 3 (bounded-memory
   streaming `-Z hydrate-mem-budget`) SHA-256 bit-identity & peak RSS ceiling.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import random
import shutil
import sys

FNV_OFFSET = "0xCBF29CE484222325u64"
FNV_PRIME = "0x100000001B3u64"


def _module_name(mod_idx: int) -> str:
    return f"mod_{mod_idx:04d}"


def _fn_name(fn_idx: int) -> str:
    return f"cgu_fn_{fn_idx:05d}"


def _emit_function(
    fn_idx: int,
    prev_in_mod: int | None,
    ops_per_fn: int,
    rng: random.Random,
    rodata_bytes: int,
    tweak_delta: int = 0,
) -> str:
    c0 = rng.randrange(1, (1 << 31) - 1) + tweak_delta
    c1 = rng.randrange(1, (1 << 31) - 1)
    c2 = rng.randrange(3, 61)
    kind = fn_idx % 4

    lines: list[str] = []
    lines.append(f"pub fn {_fn_name(fn_idx)}(x: u64, y: u64) -> u64 {{")
    lines.append(f"    var acc: u64 = x *% {c0}u64 +% y +% {c1}u64;")

    if prev_in_mod is not None and (fn_idx % 3 != 0):
        lines.append(
            f"    acc = builtin.math.bit_xor(acc, {_fn_name(prev_in_mod)}(x +% 1u64, y +% {fn_idx % 17}u64));"
        )

    if rodata_bytes > 0:
        # Deterministic printable ASCII payload anchored into rodata and folded
        # via a single byte probe so the linker cannot dead-strip the literal.
        chunk_len = max(16, rodata_bytes)
        prefix = f"CGU_{fn_idx:05d}_"
        filler_char = chr(ord("A") + (fn_idx % 26))
        payload = (prefix + filler_char * chunk_len)[:chunk_len]
        probe_idx = (fn_idx * 7) % chunk_len
        lines.append(f'    let blob: str = "{payload}";')
        lines.append(f"    if blob.byte({probe_idx}u64) is b? do {{")
        lines.append("        acc = acc +% b.as(u64);")
        lines.append("    }")

    if kind == 0:
        # Straight-line bit-mixing & wrapping arithmetic chain
        for step in range(ops_per_fn):
            sh = 1 + ((c2 + step * 5) % 31)
            k = rng.randrange(1, 65521)
            if step % 2 == 0:
                lines.append(
                    f"    acc = builtin.math.bit_xor(acc, builtin.math.wrapping_shl(acc, {sh}u32)) +% {k}u64;"
                )
            else:
                lines.append(
                    f"    acc = (acc *% {k}u64) +% builtin.math.wrapping_shr(acc, {sh}u32);"
                )
    elif kind == 1:
        # Multi-way `when` branch dispatch
        lines.append("    let sel = (acc % 4u64).as(u32);")
        lines.append("    let branch_v: u64 = when {")
        lines.append(f"        sel == 0u32 => acc +% {c0}u64,")
        lines.append(f"        sel == 1u32 => builtin.math.bit_xor(acc, {c1}u64),")
        lines.append(f"        sel == 2u32 => acc *% 31u64 +% {c2}u64,")
        lines.append(f"        else => builtin.math.wrapping_shr(acc, 3u32) +% {fn_idx + 1}u64,")
        lines.append("    };")
        lines.append("    acc = builtin.math.bit_xor(acc, branch_v);")
        for step in range(max(1, ops_per_fn // 2)):
            k = rng.randrange(5, 4093)
            lines.append(f"    acc = acc *% {k}u64 +% {step + 1}u64;")
    elif kind == 2:
        # Small bounded `while` loop exercising loop headers & backedges
        iters = 3 + (ops_per_fn % 5)
        lines.append("    var k: u32 = 0u32;")
        lines.append(f"    while k < {iters}u32 {{")
        lines.append(
            f"        acc = builtin.math.bit_xor(acc +% k.as(u64), builtin.math.wrapping_shl(acc, {(c2 % 13) + 1}u32));"
        )
        lines.append(f"        acc = acc *% {17 + (fn_idx % 29)}u64 +% {c1 % 997}u64;")
        lines.append("        k += 1u32;")
        lines.append("    }")
    else:
        # BitVec slicing + popcount / trailing_zeros operations
        lines.append("    let lo = acc'bitvec[0..16].as(u16).as(u64);")
        lines.append("    let hi = acc'bitvec[16..32].as(u16).as(u64);")
        lines.append("    let ones = acc.count_ones().as(u64);")
        lines.append("    let tz = (acc +% 1u64).trailing_zeros().as(u64);")
        lines.append(
            f"    acc = builtin.math.bit_xor(acc, lo *% 257u64 +% hi *% 131u64) +% ones +% tz +% {c0 % 4099}u64;"
        )
        for step in range(max(1, ops_per_fn // 2)):
            sh = 1 + ((step * 7 + fn_idx) % 23)
            lines.append(
                f"    acc = builtin.math.bit_xor(acc, builtin.math.wrapping_shr(acc, {sh}u32));"
            )

    lines.append(f"    builtin.math.bit_xor(acc, {FNV_OFFSET}) *% {FNV_PRIME}")
    lines.append("}")
    return "\n".join(lines)


def _emit_nosysroot_function(
    fn_idx: int,
    prev_in_mod: int | None,
    ops_per_fn: int,
    rng: random.Random,
    tweak_delta: int = 0,
) -> str:
    c0 = (rng.randrange(1, 97) + tweak_delta) % 97 + 1
    c1 = rng.randrange(1, 89) + 1
    c2 = rng.randrange(1, 31) + 1
    lines: list[str] = [
        f"pub fn {_fn_name(fn_idx)}(x: i32, y: i32) -> i32 {{",
        f"    var acc: i32 = (x * {c0}i32 + y + {c1}i32) % 1000003i32;",
    ]
    if prev_in_mod is not None and (fn_idx % 3 != 0):
        lines.append(
            f"    acc = (acc + {_fn_name(prev_in_mod)}(x + 1i32, y + {(fn_idx % 17) + 1}i32)) % 1000003i32;"
        )
    for step in range(max(1, ops_per_fn)):
        k = (c2 + step * 7) % 41 + 1
        if step % 2 == 0:
            lines.append(f"    acc = (acc * {k}i32 + {step + 3}i32) % 1000003i32;")
        else:
            lines.append(
                f"    acc = if (acc % 2i32) == 0i32 {{ acc + {k}i32 }} else {{ acc + {c1}i32 }};"
            )
    lines.append("    acc % 1000003i32")
    lines.append("}")
    return "\n".join(lines)


def _write_module(
    mod_path: Path,
    mod_idx: int,
    fn_indices: list[int],
    ops_per_fn: int,
    seed: int,
    rodata_bytes: int,
    tweak_fn_idx: int | None = None,
    tweak_delta: int = 0,
    no_sysroot: bool = False,
) -> None:
    lines: list[str] = [
        f"{{- Synthetic atomic-CGU scale module {_module_name(mod_idx)} ({len(fn_indices)} functions). -}}",
    ]
    if not no_sysroot:
        lines.append("use std.prelude.*;")
    lines.append("")

    prev_idx: int | None = None
    for idx in fn_indices:
        rng = random.Random(seed ^ (idx * 0x9E3779B97F4A7C15))
        delta = tweak_delta if (tweak_fn_idx is not None and idx == tweak_fn_idx) else 0
        if no_sysroot:
            lines.append(
                _emit_nosysroot_function(
                    fn_idx=idx,
                    prev_in_mod=prev_idx,
                    ops_per_fn=ops_per_fn,
                    rng=rng,
                    tweak_delta=delta,
                )
            )
        else:
            lines.append(
                _emit_function(
                    fn_idx=idx,
                    prev_in_mod=prev_idx,
                    ops_per_fn=ops_per_fn,
                    rng=rng,
                    rodata_bytes=rodata_bytes,
                    tweak_delta=delta,
                )
            )
        lines.append("")
        prev_idx = idx

    # Module-level root combiner calling EVERY function in this module so linker GC
    # cannot drop any atomic CGU.
    if no_sysroot:
        lines.append(f"pub fn run_{_module_name(mod_idx)}(seed: i32) -> i32 {{")
        lines.append("    var h: i32 = seed;")
        for pos, idx in enumerate(fn_indices):
            lines.append(f"    h = (h + {_fn_name(idx)}(h % 1000i32, {pos + 1}i32)) % 1000003i32;")
        lines.append("    h")
        lines.append("}")
    else:
        lines.append(f"pub fn run_{_module_name(mod_idx)}(seed: u64) -> u64 {{")
        lines.append("    var h: u64 = seed;")
        for pos, idx in enumerate(fn_indices):
            lines.append(f"    h = builtin.math.bit_xor(h, {_fn_name(idx)}(h, {pos + 1}u64)) *% {FNV_PRIME};")
        lines.append("    h")
        lines.append("}")
    lines.append("")

    mod_path.write_text("\n".join(lines), encoding="utf-8")


def generate_project(
    out_dir: Path,
    functions: int,
    modules: int | None = None,
    ops_per_fn: int = 8,
    seed: int = 20260419,
    rodata_bytes: int = 0,
    clean: bool = False,
    multi_file: bool = False,
    no_sysroot: bool = False,
) -> dict[str, object]:
    if functions < 1:
        raise ValueError("functions must be >= 1")
    if ops_per_fn < 1:
        raise ValueError("ops_per_fn must be >= 1")

    if modules is None or modules <= 0:
        if multi_file:
            modules = functions
        else:
            modules = max(1, min(64, (functions + 49) // 50))
    modules = min(modules, functions)

    if clean and out_dir.exists():
        shutil.rmtree(out_dir)

    src_dir = out_dir / "src"
    src_dir.mkdir(parents=True, exist_ok=True)

    pkg_name = f"compile_scale_{functions}"
    deps_block = "" if no_sysroot else """    dependencies: {
        std: { namespace: "lang.flurry" },
    },
"""
    package_fl = f"""{{-
    Auto-generated Phase 1 compile & hydrate scale benchmark ({functions} atomic CGUs).
-}}
pub const PACKAGE = {{
    namespace: "lang.flurry.bench",
    name: "{pkg_name}",
    version: "0.1.0",
    entry: "src/main.fl",
    description: "Synthetic {functions}-function atomic CGU compile and hydration scale benchmark",
{deps_block}}}
"""
    (out_dir / "package.fl").write_text(package_fl, encoding="utf-8")

    # Partition function IDs deterministically across modules
    buckets: list[list[int]] = [[] for _ in range(modules)]
    for fn_idx in range(functions):
        buckets[fn_idx % modules].append(fn_idx)

    for mod_idx, fn_indices in enumerate(buckets):
        _write_module(
            mod_path=src_dir / f"{_module_name(mod_idx)}.fl",
            mod_idx=mod_idx,
            fn_indices=fn_indices,
            ops_per_fn=ops_per_fn,
            seed=seed,
            rodata_bytes=rodata_bytes,
            no_sysroot=no_sysroot,
        )

    main_lines: list[str] = [
        f"{{- Entry point aggregating all {modules} modules / {functions} atomic CGUs. -}}",
    ]
    if not no_sysroot:
        main_lines.append("use std.prelude.*;")
    main_lines.append("")
    for mod_idx in range(modules):
        main_lines.append(f"mod {_module_name(mod_idx)};")
    main_lines.append("")
    main_lines.append("pub fn main() -> i32 {")
    if no_sysroot:
        main_lines.append("    var checksum: i32 = 17i32;")
        for mod_idx in range(modules):
            m = _module_name(mod_idx)
            main_lines.append(f"    checksum = {m}.run_{m}(checksum);")
        main_lines.append("    let r = checksum % 100i32;")
        main_lines.append("    if r < 0i32 { r + 100i32 } else { r }")
    else:
        main_lines.append(f"    var checksum: u64 = {FNV_OFFSET};")
        for mod_idx in range(modules):
            m = _module_name(mod_idx)
            main_lines.append(f"    checksum = {m}.run_{m}(checksum);")
        main_lines.append(
            f'    println("bench=compile_scale funcs={functions} checksum={{}}", checksum)! {{'
        )
        main_lines.append("        _ => return 1i32,")
        main_lines.append("    }")
        main_lines.append("    0i32")
    main_lines.append("}")
    main_lines.append("")
    (src_dir / "main.fl").write_text("\n".join(main_lines), encoding="utf-8")

    manifest: dict[str, object] = {
        "package_name": pkg_name,
        "functions": functions,
        "modules": modules,
        "ops_per_fn": ops_per_fn,
        "seed": seed,
        "rodata_bytes": rodata_bytes,
        "multi_file": multi_file,
        "no_sysroot": no_sysroot,
        "touch_count": 0,
    }
    (out_dir / ".scale_manifest.json").write_text(
        json.dumps(manifest, indent=2) + "\n", encoding="utf-8"
    )
    return manifest


def touch_single_function(out_dir: Path, fn_idx: int) -> Path:
    """Mutate exactly ONE function in-place for incremental Wild hot-patch testing."""
    manifest_path = out_dir / ".scale_manifest.json"
    if not manifest_path.exists():
        raise FileNotFoundError(f"missing scale manifest: {manifest_path}")
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))

    functions = int(manifest["functions"])
    modules = int(manifest["modules"])
    ops_per_fn = int(manifest["ops_per_fn"])
    seed = int(manifest["seed"])
    rodata_bytes = int(manifest["rodata_bytes"])
    no_sysroot = bool(manifest.get("no_sysroot", False))
    touch_count = int(manifest.get("touch_count", 0)) + 1

    if fn_idx < 0 or fn_idx >= functions:
        raise ValueError(f"fn_idx {fn_idx} out of range [0, {functions})")

    mod_idx = fn_idx % modules
    fn_indices = [i for i in range(functions) if (i % modules) == mod_idx]
    mod_path = out_dir / "src" / f"{_module_name(mod_idx)}.fl"

    _write_module(
        mod_path=mod_path,
        mod_idx=mod_idx,
        fn_indices=fn_indices,
        ops_per_fn=ops_per_fn,
        seed=seed,
        rodata_bytes=rodata_bytes,
        tweak_fn_idx=fn_idx,
        tweak_delta=touch_count,
        no_sysroot=no_sysroot,
    )
    manifest["touch_count"] = touch_count
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    return mod_path


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Generate a synthetic N-function atomic CGU Flurry scale benchmark."
    )
    parser.add_argument("--out-dir", type=Path, required=True, help="Output package directory")
    parser.add_argument(
        "--functions",
        type=int,
        default=1000,
        help="Total atomic functions to generate (e.g. 100, 1000, 10000)",
    )
    parser.add_argument(
        "--modules",
        type=int,
        default=0,
        help="Module count (0 = automatic based on function count)",
    )
    parser.add_argument(
        "--ops-per-fn",
        type=int,
        default=8,
        help="Approximate statements per generated function",
    )
    parser.add_argument("--seed", type=int, default=20260419, help="Deterministic RNG seed")
    parser.add_argument(
        "--rodata-bytes-per-fn",
        type=int,
        default=0,
        help="Optional rodata string bytes per function (stresses streaming RSS)",
    )
    parser.add_argument(
        "--clean",
        action="store_true",
        help="Remove existing output directory before generating",
    )
    parser.add_argument(
        "--multi-file",
        action="store_true",
        help="Emit one atomic module file per function for single-CGU warm hot-patch tests",
    )
    parser.add_argument(
        "--no-sysroot",
        action="store_true",
        help="Emit a pure zero-sysroot i32 package (no std dependency)",
    )
    parser.add_argument(
        "--touch-single-fn",
        type=int,
        default=None,
        help="Mutate only function INDEX in an already-generated project (for hot-patch timing)",
    )
    args = parser.parse_args(argv)

    if args.touch_single_fn is not None:
        touched = touch_single_function(args.out_dir, args.touch_single_fn)
        print(
            json.dumps(
                {
                    "action": "touch-single-fn",
                    "fn_idx": args.touch_single_fn,
                    "touched_file": str(touched),
                }
            )
        )
        return 0

    manifest = generate_project(
        out_dir=args.out_dir,
        functions=args.functions,
        modules=args.modules if args.modules > 0 else None,
        ops_per_fn=args.ops_per_fn,
        seed=args.seed,
        rodata_bytes=args.rodata_bytes_per_fn,
        clean=args.clean,
        multi_file=args.multi_file,
        no_sysroot=args.no_sysroot,
    )
    print(json.dumps(manifest))
    return 0


if __name__ == "__main__":
    sys.exit(main())
