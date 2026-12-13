"""Synthesize a lane-local AVX2 byte predicate. See proposal 0008."""

import argparse
import operator
from pathlib import Path
import subprocess
import tempfile


DOMAIN = range(256)
TRANSFORMS = {
    "max": max,
    "subs": lambda x, c: max(0, x - c),
    "and": operator.and_,
    "or": operator.or_,
    "xor": operator.xor,
    "add": lambda x, c: (x + c) & 255,
}
PREDICATES = {
    "whitespace": set(b" \t\r\n"),
    "digit": set(b"0123456789"),
    "hex": set(b"0123456789ABCDEFabcdef"),
    "structural": set(b"{}[],:"),
    "escape": set(range(32)) | {34, 92},
}


def lookup(table, y):
    # VPSHUFB with the same 16-byte table in both halves.
    return 0 if y >= 128 else table[y & 15]


def solve(accepted, values):
    """Solve y == shuffle(table, y) for every input, or prove a conflict."""
    table = [None] * 16
    for x in accepted:
        y = values[x]
        if y >= 128 or table[y & 15] not in (None, y):
            return None
        table[y & 15] = y
    # An unused slot must never match. Give it a different low nibble.
    table = [v if v is not None else i ^ 1 for i, v in enumerate(table)]
    if all((y == lookup(table, y)) == (x in accepted) for x, y in enumerate(values)):
        return table
    return None


def search(accepted):
    if (table := solve(accepted, DOMAIN)) is not None:
        yield "identity", 0, table
    for name, transform in TRANSFORMS.items():
        for c in DOMAIN:
            values = [transform(x, c) for x in DOMAIN]
            if (table := solve(accepted, values)) is not None:
                yield name, c, table


def make_header(plans):
    def occupied(plan):
        return sum(i == (v & 15) for i, v in enumerate(plan[2]))

    lines = []
    for op in ("max", "subs"):
        # Prefer the fewest occupied slots within each instruction family.
        _, c, table = min((p for p in plans if p[0] == op), key=occupied)
        entries = ", ".join(map(str, table))
        lines.append(f"#define {op.upper()}_ARG {c}")
        lines.append(f"static const unsigned char {op}_table[16] = {{{entries}}};")
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bench", action="store_true", help="require Linux x86-64, AVX2 and clang")
    args = parser.parse_args()
    results = {name: list(search(s)) for name, s in PREDICATES.items()}
    for name, plans in results.items():
        print(name, len(plans), "plans", [p[:2] for p in plans[:6]], flush=True)
    if not args.bench:
        return

    cpuinfo = Path("/proc/cpuinfo")
    if not cpuinfo.exists() or "avx2" not in cpuinfo.read_text().split():
        parser.error("the native experiment requires Linux x86-64 with AVX2")
    with tempfile.TemporaryDirectory() as temp:
        header = make_header(results["escape"])
        (Path(temp) / "tables.h").write_text(header)
        print(header, end="", flush=True)
        src = Path(__file__).with_name("simd_byte_bench.c")
        exe = Path(temp) / "bench"
        command = [
            "clang", "-std=c11", "-Wall", "-Wextra", "-Werror", "-O3", "-mavx2",
            "-I", temp, str(src), "-o", str(exe),
        ]
        subprocess.run(command, check=True, timeout=30)
        subprocess.run([str(exe)], check=True, timeout=60)


if __name__ == "__main__":
    main()
