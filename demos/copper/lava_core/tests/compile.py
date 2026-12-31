"""Build separate consumers of Lava's compiled plugin API with Stage-1."""

from pathlib import Path
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[4]
SOURCE = """
use lava_core.{Kernel, Plugin, Registrar, RegistryErr}
use meta;

struct Local {}

impl Plugin for Local {
    pure comptime fn name() -> str = "local";
    pure comptime fn dependencies() -> meta.List<Type> = [DEPENDENCY];
    fn install(r: *Registrar) -> !RegistryErr void {
        r.host("Project", "Inspect this project")!
    }
}

pub fn main() -> i32 {
    var k = Kernel.with_plugins<.Ps = [Local]>()! { _ => return 1i32, }
    if k.active("local") { 0i32 } else { 2i32 }
}
"""


def check(compiler, project):
    (project / "package.fl").write_text("""pub const PACKAGE = {
    namespace: "lang.flurry.tests",
    name: "static_plugins",
    version: "0.1.0",
    entry: "main.fl",
    implicit_prelude: false,
    dependencies: {
        std: { namespace: "lang.flurry" },
        lava_core: { namespace: "lang.flurry.demos", version: "^0.1.0", path: "../../demos/copper/lava_core" },
    },
}
""")
    probe = project / 'probe'
    for name, error in [('lava_core.catalog.Window', None),
                        ('Local', 'Cyclic Lava plugin dependencies'),
                        ('u32', 'Expected a Lava Plugin')]:
        (project / 'main.fl').write_text(SOURCE.replace('DEPENDENCY', name))
        result = subprocess.run(
            [sys.executable, '-B', 'development/luna_safe.py', '--luna-bin', compiler,
             '--max-jobs', '4', '--timeout', '90', '--', 'build', project, '-j', '4',
             '--sysroot', 'library', '--cache-dir', project / 'cache',
             '-Z', 'backend=tpde', '-O', '0', '-o', probe],
            cwd=ROOT, capture_output=True, text=True, timeout=120)
        if error is None and result.returncode == 0:
            subprocess.run([probe], cwd=project, timeout=5, check=True)
        elif error is None or result.returncode <= 0 or error not in result.stderr + result.stdout:
            raise RuntimeError(result.stdout + result.stderr)
        print('checked plugin dependency', name)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory(dir=ROOT / 'target') as tmp:
        check(Path(sys.argv[1]).resolve(strict=True), Path(tmp))
