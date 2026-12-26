"""Rebuild the byte fixtures using the local Clang cross-target assembler."""
import pathlib
import subprocess

ROOT = pathlib.Path(__file__).resolve().parent.parent
TARGETS = {
    "elf": ("x86_64-pc-linux-gnu", "tests/ordinary.c", []),
    "coff": ("x86_64-pc-windows-msvc", "tests/ordinary.c", []),
    "mach": ("x86_64-apple-darwin", "tests/ordinary.c", []),
    "elf_arm64": ("aarch64-unknown-linux-gnu", "tests/ordinary.c", []),
    "coff_arm64": ("aarch64-pc-windows-msvc", "tests/ordinary.c", []),
    "mach_arm64": ("aarch64-apple-darwin", "tests/ordinary.c", []),
    "elf_arm64_page": ("aarch64-unknown-linux-gnu", "tests/arm64_relocs.c", ["-fno-pic"]),
    "mach_arm64_page": ("aarch64-apple-darwin", "tests/arm64_relocs.c", []),
}

with (ROOT / "src/fixtures.fl").open("w") as out:
    print("-- Generated from tests/ordinary.c and tests/arm64_relocs.c by tests/fixtures.py with Clang.", file=out)
    for name, (target, src, extra) in TARGETS.items():
        data = subprocess.check_output(
            ["clang", "-target", target, *extra, "-fno-addrsig", "-fno-stack-protector",
             "-fno-asynchronous-unwind-tables", "-O1", "-c", src, "-o", "-"],
            cwd=ROOT, timeout=15)
        # COFF stores an otherwise irrelevant build timestamp.
        if name.startswith("coff"):
            data = data[:4] + bytes(4) + data[8:]
        print(f'const {name.upper()}: str = "{data.hex()}";', file=out)
