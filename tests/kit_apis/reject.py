"""Check public API diagnostics by overlaying one invalid use at a time."""
from pathlib import Path
import subprocess
import sys
import tempfile

root = Path(__file__).resolve().parents[2]
package = root / "tests/kit_apis"
source = package / "src/lib.fl"
luna = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else root / "target/cargo/release/luna"
cases = [
    ("struct Leaf {", "struct Bad { ^cli_kit.attrs.forward pub bad: String }\ntest { let _ = Command<Bad>.schema(); }\nstruct Leaf {", "forward requires a Vec<String>"),
    ("struct Leaf {", "struct Bad { ^cli_kit.attrs.subcommand pub bad: String }\ntest { let _ = Command<Bad>.schema(); }\nstruct Leaf {", "subcommands require optional records"),
    ("pub workers: u16 = 2u16", "pub workers: u16", "shared fields must be"),
    ("pub jobs: u16 = 4u16,\n    ^cli", "^cli.attrs.short('v')\n    pub jobs: u16 = 4u16,\n    ^cli", "duplicate CLI short name"),
    ("cli.attrs.positional(0usize)", "cli.attrs.positional(1usize)", "positionals must be contiguous"),
    (".writes = [.position]", ".writes = [.missing]", "unknown schedule resource: missing"),
    (".reads = [.speed]", ".reads = [.speed, .speed]", "duplicate schedule resource"),
    ("pub speed: usize", ", ".join(f"pub field{i}: usize" for i in range(64)), "at most 64 resources"),
    ('"/users/:id"', '"/users/:id/:id"', "expected an absolute route"),
    ('"/users/:id"', '"/users/*rest/more"', "expected an absolute route"),
]
target = root / "target"
target.mkdir(exist_ok=True)
original = source.read_text()
with tempfile.TemporaryDirectory(dir=target) as folder:
    overlay = Path(folder) / "consumer.fl"
    for before, after, diagnostic in cases:
        if original.count(before) != 1:
            raise SystemExit(f"missing or ambiguous fixture {before!r}")
        overlay.write_text(original.replace(before, after))
        run = subprocess.run(
            [sys.executable, "-B", str(root / "development/luna_safe.py"),
             "--quiet-summary", "--max-jobs", "1", "--timeout", "60",
             "--luna-bin", str(luna), "--", "test", str(package),
             "--sysroot", str(root / "library"), "--overlay", f"{source}={overlay}"],
            cwd=root, timeout=90, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
        )
        if run.returncode != 1 or diagnostic not in run.stdout:
            raise SystemExit(f"expected {diagnostic!r}\n{run.stdout}")
        print("rejected", diagnostic)
