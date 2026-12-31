#!/usr/bin/env python3
"""Check which operation consumed a value and which exit still owes it."""

import argparse
import json
from pathlib import Path
import shutil
import tempfile

from diagnostics_e2e import NEO, execute, schema


def exercise(binary, root):
    sysroot = root / "sysroot"
    shutil.copytree(NEO / "driver/fixtures/wave5/sysroot", sysroot)
    with (sysroot / "builtin/lib.fl").open("a") as bindings:
        bindings.write("\nconst lang_linear: AttrObject = .lang_linear'builtin;\n^lang_linear\npub trait Linear {}\n")

    def check(source, success=False):
        path = root / "use.fl"
        path.write_text(source)
        proc = execute(binary, "check", path, "--format", "json", "--color", "never",
                       "--sysroot", sysroot, "--cache-dir", root / "cache")
        assert proc.returncode == int(not success), (proc.stderr[:500], proc.stdout[:500])
        report = json.loads(proc.stdout)
        schema(report, source)
        assert report["ok"] == success
        return report

    move = "struct Pt { x:u32 } pub fn run(x:Pt) -> Pt { let y = x; x }"
    report = check(move)
    error, = report["diagnostics"]
    assert error["code"] == "E7402" and not error["suggestions"]
    assert any(label["is_primary"] and "again" in label["message"] for label in error["labels"])
    assert any("moved here" in label["message"] for label in error["labels"])
    assert check(move.replace("; x }", "; y }"), success=True)["ok"]

    linear = "use builtin.Linear; struct Pt {} impl Linear for Pt {}\nfn run(x: Pt) {}"
    error, = check(linear)["diagnostics"]
    assert error["code"] == "E7409" and not error["suggestions"], error
    assert "exactly once" in error["message"] and "x" in error["message"]
    assert any(l["is_primary"] and "exits" in l["message"] for l in error["labels"]), error
    assert any(not l["is_primary"] and "introduced" in l["message"] for l in error["labels"]), error
    assert check(linear.replace("run(x: Pt) {}", "run(x: Pt) -> Pt { x }"), success=True)["ok"]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage1", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="luna-ownership-ux-") as tmp:
        exercise(args.stage1.resolve(), Path(tmp))
    print("Stage 1 ownership labels and repairs passed.")
