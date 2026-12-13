"""Rebuild the byte fixtures using the local Clang cross-target assembler."""
import pathlib
import subprocess

ROOT = pathlib.Path(__file__).resolve().parent.parent
TARGETS = {"elf": "x86_64-pc-linux-gnu", "coff": "x86_64-pc-windows-msvc", "mach": "x86_64-apple-darwin"}

with (ROOT / "src/fixtures.fl").open("w") as out:
    print("-- Generated from tests/ordinary.c by tests/fixtures.py with Clang.", file=out)
    for name, target in TARGETS.items():
        data = subprocess.check_output(
            ["clang", "-target", target, "-fno-addrsig", "-fno-stack-protector",
             "-fno-asynchronous-unwind-tables", "-O1", "-c", "tests/ordinary.c", "-o", "-"],
            cwd=ROOT, timeout=15)
        # COFF stores an otherwise irrelevant build timestamp.
        if name == "coff":
            data = data[:4] + bytes(4) + data[8:]
        print(f'const {name.upper()}: str = "{data.hex()}";', file=out)
