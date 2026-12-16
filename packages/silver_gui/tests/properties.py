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

def build_case(name, source, error):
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
        (case / "src/main.fl").write_text(source)
        result = subprocess.run(
            [LUNA, "build", case], capture_output=True, text=True, cwd=ROOT, timeout=90
        )
        diagnostics = result.stdout + result.stderr
        if error is None:
            result.check_returncode()
        elif result.returncode <= 0 or error not in diagnostics:
            raise RuntimeError(f"unexpected result for {name!r}: {diagnostics}")
        print("ok", name)

for props, error in CASES:
    build_case(
        props,
        f"use silver_gui.hbox;\npub fn main() -> i32 {{ let _ = hbox {{ {props} }}; 0i32 }}\n",
        error,
    )

FIXED = """use silver_gui.{BindingSet, Handle, SilverApp, Theme, fixed, hbox, vbox, window_config}
pub fn main() -> i32 {
    let config = window_config { title: "tuple", width: 80u32, height: 80u32 }
    var app = SilverApp.new_wgpu_fallback(config, Theme.silver_light())! { _ => return 1i32, }
    var model = 0usize;
    var scope = BindingSet<usize, usize, bool>.new();
    var slots = SLOTS;
    let children = (fixed.subtree<.header>(hbox {}), fixed.subtree<.footer>(hbox {}));
    let _ = scope.present_fixed(model.ref, app.ref, slots.ref, vbox {}, children)! { _ => return 2i32, }
    0i32
}
"""
for slots, error in [
    ("(Handle<.header>.new(), Handle<.footer>.new())", None),
    ("(Handle<.footer>.new(), Handle<.header>.new())", "fixed widget and handle kinds differ"),
    ("(Handle<.header>.new(), Handle<.footer>.new(), Handle<.extra>.new())", "fixed children and slots must have equal arity"),
]:
    build_case(slots, FIXED.replace("SLOTS", slots), error)
