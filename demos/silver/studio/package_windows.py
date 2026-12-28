# Copyright (c) 2026 Finlifin
# SPDX-License-Identifier: MPL-2.0
"""Build a Windows Studio distribution with its notices and matching sources."""

import io
import json
import os
from pathlib import Path
import subprocess
from zipfile import ZIP_DEFLATED, ZipFile

ROOT = Path(__file__).resolve().parents[3]
DEMO = Path("demos/silver/studio")
OUT = DEMO / "target"
BIN = OUT / "luna/windows"
RUNTIME = ("studio.exe", "silver_grid.dll", "silver_session.dll")
NOTICES = {
    "LICENSE": Path("LICENSE"),
    "NOTICE.txt": DEMO / "NOTICE.txt",
    "licenses/LICENSE-width": Path("packages/source_map/LICENSE-width"),
    **{f"licenses/{name}": DEMO / "licenses" / name
       for name in ("COPYING-mingw-w64", "LICENSE-Zig", "LICENSE-Khronos")},
}


def collect_sources(compiler):
    # Use Luna's resolved local dependencies, not a copy of the whole checkout.
    metadata = json.loads(subprocess.check_output(
        [compiler, "metadata", DEMO, "--format", "json"]
    ))
    roots = [Path(p["root_dir"]).relative_to(ROOT) for p in metadata["packages"]]
    files = subprocess.check_output([
        "git", "ls-files", "-z", "--", "library", "demos/silver/compiler.sh",
        "THIRD_PARTY_NOTICES.md", *roots,
    ]).decode().split("\0")
    sources = {Path(f) for f in files if f} | set(NOTICES.values()) | {DEMO / "package_windows.py"}
    for package in metadata["packages"]:
        entry = Path(package["root_dir"]).relative_to(ROOT) / package["entry"]
        if entry not in sources or Path(package["manifest_path"]).relative_to(ROOT) not in sources:
            raise RuntimeError(f"Missing package sources for {entry}")
    buf = io.BytesIO()
    with ZipFile(buf, "w", ZIP_DEFLATED) as archive:
        for path in sorted(sources):
            if path.is_symlink() or "target" in path.parts:
                raise RuntimeError(f"Unexpected source path {path}")
            archive.write(path)
    return buf.getvalue()


def main():
    os.chdir(ROOT)
    compiler = subprocess.check_output(["sh", "demos/silver/compiler.sh"], text=True).strip()
    subprocess.run([DEMO / "run.sh", "--wine", "--build-only"], check=True)
    source = collect_sources(compiler)
    output = OUT / "silver-studio-win64.zip"
    staging = output.with_suffix(".zip.tmp")
    with ZipFile(staging, "w", ZIP_DEFLATED) as archive:
        for name in RUNTIME:
            archive.write(BIN / name, name)
        for name, path in NOTICES.items():
            archive.write(path, name)
        archive.writestr("source.zip", source)
    with ZipFile(staging) as archive:
        if archive.testzip() or set(archive.namelist()) != {*RUNTIME, *NOTICES, "source.zip"}:
            raise RuntimeError("Incomplete Windows distribution")
    staging.replace(output)
    print(ROOT / output)


if __name__ == "__main__":
    main()
