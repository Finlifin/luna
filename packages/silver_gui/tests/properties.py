"""Build public DSL calls through specialization, including rejected properties."""

from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[3]
LUNA = ROOT / "target/cargo/debug/luna"
CASES = [
    ("width: 22px, padding: 4.0f32", None),
    ("widht: 22px", "unknown Silver property"),
    ("width: true", "incompatible Silver property type"),
    ("grid_cols: 2u16", "grid_cols requires a grid"),
    ("width: 12px, width: 14px", "duplicate input"),
]

for props, error in CASES:
    with tempfile.TemporaryDirectory(dir=ROOT / "tmp") as path:
        case = Path(path)
        (case / "package.fl").write_text(
            '''pub const PACKAGE = {
    namespace: "lang.flurry.tests",
    name: "silver_props",
    version: "0.1.0",
    entry: "src/main.fl",
    implicit_prelude: false,
    dependencies: {
        std: { namespace: "lang.flurry" },
        silver_gui: { namespace: "lang.flurry.packages", version: "^0.1.0", path: "../../packages/silver_gui" },
    },
}
'''
        )
        (case / "src").mkdir()
        (case / "src/main.fl").write_text(
            f"use silver_gui.hbox;\npub fn main() -> i32 {{ let _ = hbox {{ {props} }}; 0i32 }}\n"
        )
        result = subprocess.run(
            [LUNA, "build", case], capture_output=True, text=True, cwd=ROOT, timeout=90
        )
        diagnostics = result.stdout + result.stderr
        if error is None:
            result.check_returncode()
        elif result.returncode <= 0 or error not in diagnostics:
            raise RuntimeError(f"unexpected result for {props!r}: {diagnostics}")
        print("ok", props)
