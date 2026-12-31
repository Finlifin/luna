"""Exercise both Copper collectors through a separate consuming package."""

from pathlib import Path
import argparse
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[3]
CASES = (
    ('label { "hi", width: 2usize }', None),
    ('label { "hi", widht: 2usize }', "unknown Copper property"),
    ('label { "hi", width: true }', "incompatible Copper property type"),
    ('label { "hi", columns: 3usize }', "columns requires a Copper grid"),
    ('label { "hi", width: 1usize, width: 2usize }', "E2270"),
    ('hbox { 1usize }', "expected UiNode"),
)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("compiler", type=Path)
    args = parser.parse_args()
    compiler = args.compiler.resolve(strict=True)
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as scratch:
        case = Path(scratch)
        (case / "package.fl").write_text(
            '''pub const PACKAGE = {
    namespace: "lang.flurry.tests",
    name: "copper_props",
    version: "0.1.0",
    entry: "src/main.fl",
    implicit_prelude: false,
    dependencies: {
        std: { namespace: "lang.flurry" },
        copper_ui: { namespace: "lang.flurry.packages", version: "^0.1.0", path: "../../packages/copper_ui" },
    },
}
'''
        )
        (case / "src").mkdir()
        for expression, expected in CASES:
            (case / "src/main.fl").write_text(
                "use copper_ui.{label, hbox}\n"
                f"pub fn main() -> i32 {{ let _ = {expression}; 0i32 }}\n"
            )
            result = subprocess.run(
                [sys.executable, "-B", "development/luna_safe.py", "--luna-bin", compiler,
                 "--max-jobs", "4", "--", "build", case, "--sysroot", "library",
                 "--cache-dir", case / "cache", "-j", "4", "-o", case / "probe"],
                capture_output=True, text=True, cwd=ROOT, timeout=120,
            )
            if expected is None:
                result.check_returncode()
            elif result.returncode <= 0 or expected not in result.stdout + result.stderr:
                raise RuntimeError(f"{expression}: {result.stdout}{result.stderr}")
            print("ok", expression)


if __name__ == "__main__":
    main()
