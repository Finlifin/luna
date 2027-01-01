#!/usr/bin/env python3
"""Package a standalone, relocatable Flurry distribution bundle.

Creates a self-contained bundle containing:
  - bin/luna             (Flurry compiler & package manager)
  - bin/ld.lld           (Direct ELF linker, with RPATH patched to $ORIGIN/../lib)
  - lib/libLLVM.so.23    (Shared LLVM library + SONAME/alias symlinks, plus liblld*.so* if needed)
  - library/             (Standard sysroot, auto-discovered via <exe_dir>/../library)
  - packages/            (First-party Flurry packages)
  - ecosystem/           (Ecosystem libraries & protocols)
  - demos/               (Demo applications)
  - docs/                (Language & compiler documentation)
  - tutorial/            (English tutorial)
  - i18n/zh-CN/tutorial/ (Simplified Chinese tutorial)
  - skills/              (Agent skills from .agents/skills/)
  - support/vscode-flurry/   (VS Code extension sources)
  - README.md, LICENSE*, THIRD_PARTY_NOTICES.md (if present)
  - MANIFEST.json        (Build metadata, component stats, binary SHA-256 hashes)
"""

from __future__ import annotations

import argparse
import datetime as dt
import fnmatch
import glob
import hashlib
import json
import os
import platform
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import xml.sax.saxutils as xmlutils
import zipfile
from dataclasses import dataclass, field
from pathlib import Path
from typing import Iterable, Sequence

EXCLUDED_DIRS = frozenset(
    {
        ".git",
        "tmp",
        "target",
        ".luna-cache",
        "node_modules",
        ".vscode-test",
        "__pycache__",
        ".pytest_cache",
        ".mypy_cache",
        ".ruff_cache",
    }
)

EXCLUDED_FILE_PATTERNS = (
    "*.o",
    "*.bc",
    "*.flbc",
    "*.a",
    "*.tmp",
    "*.log",
    "core",
    "core.*",
    "*.pyc",
    "*.pyo",
    ".DS_Store",
    "*.swp",
    "*.swo",
    "*~",
)

# (source_rel_to_repo, dest_rel_in_bundle, required)
TREE_COMPONENTS: tuple[tuple[str, str, bool], ...] = (
    ("library", "library", True),
    ("packages", "packages", True),
    ("ecosystem", "ecosystem", True),
    ("demos", "demos", True),
    ("docs", "docs", True),
    ("tutorial", "tutorial", True),
    ("i18n/zh-CN/tutorial", "i18n/zh-CN/tutorial", True),
    (".agents/skills", "skills", True),
    ("support/vscode-flurry", "support/vscode-flurry", True),
)

TOP_LEVEL_FILES = (
    "README.md",
    "README.zh-CN.md",
    "THIRD_PARTY_NOTICES.md",
)

VERIFY_HELLO_FL = """use std.prelude.*;

pub fn main() -> void {
    println("Hello from standalone Flurry!");
}
"""


@dataclass
class ComponentPlan:
    name: str
    files: int = 0
    bytes: int = 0
    entries: list[tuple[Path, str]] = field(default_factory=list)


def format_bytes(num_bytes: int) -> str:
    value = float(num_bytes)
    for unit in ("B", "KiB", "MiB", "GiB"):
        if value < 1024.0 or unit == "GiB":
            if unit == "B":
                return f"{int(value)} {unit}"
            return f"{value:.2f} {unit}"
        value /= 1024.0
    return f"{num_bytes} B"


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def detect_target_triple() -> str:
    machine = platform.machine().lower()
    arch_map = {
        "x86_64": "x86_64",
        "amd64": "x86_64",
        "aarch64": "aarch64",
        "arm64": "aarch64",
    }
    arch = arch_map.get(machine, machine)
    system = platform.system().lower()
    if system == "linux":
        libc_name, _ = platform.libc_ver()
        env = "gnu" if libc_name.lower() in ("glibc", "") else "musl"
        return f"{arch}-linux-{env}"
    if system == "darwin":
        return f"{arch}-apple-darwin"
    if system == "windows":
        return f"{arch}-pc-windows-msvc"
    return f"{arch}-{system}"


def default_archive_format() -> str:
    return "tar.zst" if shutil.which("zstd") else "tar.gz"


def is_excluded_file(filename: str) -> bool:
    return any(fnmatch.fnmatch(filename, pat) for pat in EXCLUDED_FILE_PATTERNS)


def discover_luna(repo_root: Path, explicit: str | None) -> Path:
    if explicit:
        path = Path(explicit).expanduser().resolve()
        if not path.is_file():
            raise FileNotFoundError(f"--luna binary not found: {path}")
        return path

    candidates = [
        repo_root / "target" / "release" / "luna",
        repo_root / "target" / "debug" / "luna",
    ]
    for candidate in candidates:
        if candidate.is_file():
            return candidate.resolve()

    raise FileNotFoundError(
        "Could not auto-detect `luna` binary (checked target/release/luna and "
        "target/debug/luna). Pass --luna <path> explicitly."
    )


def discover_lld(explicit: str | None) -> Path:
    if explicit:
        raw = Path(explicit).expanduser()
        if not raw.exists():
            raise FileNotFoundError(f"--lld binary not found: {raw}")
        resolved = raw.resolve()
        if not resolved.is_file():
            raise FileNotFoundError(f"--lld target is not a regular file: {resolved}")
        return resolved

    found = shutil.which("ld.lld")
    if not found:
        raise FileNotFoundError(
            "Could not find `ld.lld` in PATH. Install lld or pass --lld <path>."
        )
    resolved = Path(found).resolve()
    if not resolved.is_file():
        raise FileNotFoundError(f"Resolved ld.lld is not a regular file: {resolved}")
    return resolved


def discover_llvm_lib(explicit: str | None) -> Path:
    if explicit:
        raw = Path(explicit).expanduser()
        if not raw.exists():
            raise FileNotFoundError(f"--llvm-lib not found: {raw}")
        resolved = raw.resolve()
        if not resolved.is_file():
            raise FileNotFoundError(f"--llvm-lib target is not a regular file: {resolved}")
        return resolved

    system = platform.system().lower()
    if system == "darwin":
        patterns = [
            "/opt/homebrew/opt/llvm/lib/libLLVM.dylib",
            "/opt/homebrew/opt/llvm@23/lib/libLLVM.dylib",
            "/usr/local/opt/llvm/lib/libLLVM.dylib",
            "/usr/local/opt/llvm@23/lib/libLLVM.dylib",
        ]
    else:
        search_dirs = [
            "/usr/lib",
            "/usr/lib64",
            "/usr/lib/x86_64-linux-gnu",
            "/usr/lib/aarch64-linux-gnu",
            "/usr/lib/llvm-23/lib",
            "/usr/local/lib",
        ]
        patterns = []
        for d in search_dirs:
            patterns.extend(
                [
                    f"{d}/libLLVM.so.23",
                    f"{d}/libLLVM.so.23.*",
                    f"{d}/libLLVM-23.so",
                ]
            )
        for d in search_dirs:
            patterns.append(f"{d}/libLLVM.so")

    for pattern in patterns:
        matches = sorted(glob.glob(pattern), reverse=True)
        for match in matches:
            candidate = Path(match).resolve()
            if candidate.is_file():
                return candidate

    raise FileNotFoundError(
        "Could not auto-detect libLLVM (checked /usr/lib/libLLVM.so.23*, "
        "/usr/lib/libLLVM-23.so, etc.). Pass --llvm-lib <path> explicitly."
    )


def discover_lld_shared_deps(lld_path: Path) -> list[tuple[str, Path]]:
    """Return any liblld*.so* shared libraries dynamically linked by ld.lld."""
    if platform.system().lower() != "linux" or not shutil.which("ldd"):
        return []

    proc = subprocess.run(
        ["ldd", str(lld_path)],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        return []

    deps: list[tuple[str, Path]] = []
    seen: set[str] = set()
    for line in proc.stdout.splitlines():
        parts = line.strip().split()
        if len(parts) >= 3 and parts[1] == "=>":
            soname = parts[0]
            target_str = parts[2]
            if soname.startswith("liblld") and ".so" in soname and soname not in seen:
                target = Path(target_str).resolve()
                if target.is_file():
                    deps.append((soname, target))
                    seen.add(soname)
    return deps


def read_elf_soname(lib_path: Path) -> str | None:
    if platform.system().lower() != "linux":
        return None
    readelf = shutil.which("readelf")
    if not readelf:
        return None
    proc = subprocess.run(
        [readelf, "-d", str(lib_path)],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        return None
    for line in proc.stdout.splitlines():
        if "(SONAME)" in line and "[" in line and "]" in line:
            start = line.rfind("[") + 1
            end = line.rfind("]")
            if 0 < start < end:
                return line[start:end].strip()
    return None


def git_metadata(repo_root: Path) -> dict[str, object]:
    def run_git(args: Sequence[str]) -> str | None:
        proc = subprocess.run(
            ["git", "-C", str(repo_root), *args],
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode != 0:
            return None
        return proc.stdout.strip()

    commit = run_git(["rev-parse", "HEAD"]) or "unknown"
    short_commit = run_git(["rev-parse", "--short=12", "HEAD"]) or "unknown"
    status = run_git(["status", "--porcelain"])
    dirty = bool(status) if status is not None else False
    return {
        "git_commit": commit,
        "git_short_commit": short_commit,
        "git_dirty": dirty,
    }


def collect_tree_plan(src_root: Path, dest_prefix: str) -> ComponentPlan:
    plan = ComponentPlan(name=dest_prefix)
    if not src_root.is_dir():
        return plan

    for dirpath, dirnames, filenames in os.walk(src_root, followlinks=False):
        dirnames[:] = sorted(d for d in dirnames if d not in EXCLUDED_DIRS)
        cur_dir = Path(dirpath)
        rel_dir = cur_dir.relative_to(src_root)
        for fname in sorted(filenames):
            if is_excluded_file(fname):
                continue
            src_file = cur_dir / fname
            if src_file.is_symlink() and not src_file.exists():
                continue
            if not src_file.is_file():
                continue
            rel_path = (
                f"{dest_prefix}/{fname}"
                if str(rel_dir) == "."
                else f"{dest_prefix}/{rel_dir.as_posix()}/{fname}"
            )
            size = src_file.stat().st_size
            plan.files += 1
            plan.bytes += size
            plan.entries.append((src_file, rel_path))
    return plan


def collect_top_level_files(repo_root: Path) -> ComponentPlan:
    plan = ComponentPlan(name="root-files")
    candidates: list[Path] = []
    for name in TOP_LEVEL_FILES:
        p = repo_root / name
        if p.is_file():
            candidates.append(p)
    for license_path in sorted(repo_root.glob("LICENSE*")):
        if license_path.is_file() and license_path not in candidates:
            candidates.append(license_path)

    for src in candidates:
        size = src.stat().st_size
        plan.files += 1
        plan.bytes += size
        plan.entries.append((src, src.name))
    return plan


def copy_file_preserving_mode(src: Path, dst: Path, executable: bool | None = None) -> None:
    dst.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(src, dst)
    if executable is True:
        mode = dst.stat().st_mode
        dst.chmod(mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def patch_elf_rpath(path: Path, rpath: str) -> bool:
    if platform.system().lower() != "linux":
        return False
    patchelf = shutil.which("patchelf")
    if not patchelf:
        return False
    proc = subprocess.run(
        [patchelf, "--set-rpath", rpath, str(path)],
        capture_output=True,
        text=True,
        check=False,
    )
    return proc.returncode == 0


def stage_llvm_and_lld_libs(
    bundle_dir: Path,
    llvm_lib: Path,
    lld_deps: Sequence[tuple[str, Path]],
) -> list[Path]:
    """Copy libLLVM and any liblld*.so* into lib/, creating lookup symlinks."""
    lib_dir = bundle_dir / "lib"
    lib_dir.mkdir(parents=True, exist_ok=True)
    staged_binaries: list[Path] = []

    real_name = llvm_lib.name
    dst_llvm = lib_dir / real_name
    copy_file_preserving_mode(llvm_lib, dst_llvm, executable=True)
    staged_binaries.append(dst_llvm)

    if platform.system().lower() == "linux":
        soname = read_elf_soname(llvm_lib)
        aliases = ["libLLVM.so.23", "libLLVM-23.so", "libLLVM.so"]
        if soname and soname not in aliases:
            aliases.append(soname)
        for alias in aliases:
            if alias == real_name:
                continue
            link_path = lib_dir / alias
            if link_path.exists() or link_path.is_symlink():
                link_path.unlink()
            link_path.symlink_to(real_name)
    elif platform.system().lower() == "darwin":
        for alias in ("libLLVM.dylib", "libLLVM-23.dylib"):
            if alias == real_name:
                continue
            link_path = lib_dir / alias
            if link_path.exists() or link_path.is_symlink():
                link_path.unlink()
            link_path.symlink_to(real_name)

    for soname, dep_path in lld_deps:
        dst_dep = lib_dir / dep_path.name
        if not dst_dep.exists():
            copy_file_preserving_mode(dep_path, dst_dep, executable=True)
            patch_elf_rpath(dst_dep, "$ORIGIN")
            staged_binaries.append(dst_dep)
        if soname != dep_path.name:
            link_path = lib_dir / soname
            if not link_path.exists() and not link_path.is_symlink():
                link_path.symlink_to(dep_path.name)

    return staged_binaries


def build_vscode_vsix(ext_dir: Path, out_vsix: Path) -> Path:
    """Validate and package support/vscode-flurry into an installable .vsix."""
    pkg_json_path = ext_dir / "package.json"
    if not pkg_json_path.is_file():
        raise RuntimeError(f"Missing VS Code extension manifest: {pkg_json_path}")
    pkg = json.loads(pkg_json_path.read_text(encoding="utf-8"))

    node_bin = shutil.which("node")
    if node_bin:
        for js_file in sorted((ext_dir / "src").glob("*.js")):
            proc = subprocess.run(
                [node_bin, "--check", str(js_file)],
                capture_output=True,
                text=True,
                check=False,
            )
            if proc.returncode != 0:
                raise RuntimeError(
                    f"VS Code extension syntax check failed for {js_file}:\n{proc.stderr}"
                )

    out_vsix.parent.mkdir(parents=True, exist_ok=True)
    if out_vsix.exists():
        out_vsix.unlink()

    vsce_bin = shutil.which("vsce")
    if vsce_bin:
        proc = subprocess.run(
            [vsce_bin, "package", "--no-dependencies", "--out", str(out_vsix)],
            cwd=str(ext_dir),
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode == 0 and out_vsix.is_file():
            return out_vsix

    name = str(pkg.get("name", "vscode-flurry"))
    publisher = str(pkg.get("publisher", "flurry-lang"))
    version = str(pkg.get("version", "0.1.0"))
    display_name = xmlutils.escape(str(pkg.get("displayName", name)))
    description = xmlutils.escape(str(pkg.get("description", "")))
    categories = xmlutils.escape(",".join(pkg.get("categories", [])))
    tags = xmlutils.escape(",".join(pkg.get("keywords", [])))
    engine = xmlutils.escape(str(pkg.get("engines", {}).get("vscode", "^1.85.0")))

    content_types = (
        '<?xml version="1.0" encoding="utf-8"?>\n'
        '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">\n'
        '  <Default Extension=".json" ContentType="application/json"/>\n'
        '  <Default Extension=".js" ContentType="application/javascript"/>\n'
        '  <Default Extension=".md" ContentType="text/markdown"/>\n'
        '  <Default Extension=".vsixmanifest" ContentType="text/xml"/>\n'
        '  <Default Extension=".xml" ContentType="text/xml"/>\n'
        '  <Default Extension=".txt" ContentType="text/plain"/>\n'
        '</Types>\n'
    )
    vsix_manifest = (
        '<?xml version="1.0" encoding="utf-8"?>\n'
        '<PackageManifest Version="2.0.0" xmlns="http://schemas.microsoft.com/developer/vsx-schema/2011" '
        'xmlns:d="http://schemas.microsoft.com/developer/vsx-schema-design/2011">\n'
        '  <Metadata>\n'
        f'    <Identity Language="en-US" Id="{xmlutils.escape(name)}" Version="{xmlutils.escape(version)}" '
        f'Publisher="{xmlutils.escape(publisher)}"/>\n'
        f'    <DisplayName>{display_name}</DisplayName>\n'
        f'    <Description xml:space="preserve">{description}</Description>\n'
        f'    <Tags>{tags}</Tags>\n'
        f'    <Categories>{categories}</Categories>\n'
        '    <Properties>\n'
        f'      <Property Id="Microsoft.VisualStudio.Code.Engine" Value="{engine}"/>\n'
        '    </Properties>\n'
        '  </Metadata>\n'
        '  <Installation>\n'
        '    <InstallationTarget Id="Microsoft.VisualStudio.Code"/>\n'
        '  </Installation>\n'
        '  <Dependencies/>\n'
        '  <Assets>\n'
        '    <Asset Type="Microsoft.VisualStudio.Code.Manifest" Path="extension/package.json" Addressable="true"/>\n'
        '    <Asset Type="Microsoft.VisualStudio.Services.Content.Details" Path="extension/README.md" Addressable="true"/>\n'
        '  </Assets>\n'
        '</PackageManifest>\n'
    )

    vsix_excluded_dirs = EXCLUDED_DIRS | {"test", ".vscode-test"}
    with zipfile.ZipFile(out_vsix, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("[Content_Types].xml", content_types)
        zf.writestr("extension.vsixmanifest", vsix_manifest)
        for dirpath, dirnames, filenames in os.walk(ext_dir, followlinks=False):
            dirnames[:] = sorted(d for d in dirnames if d not in vsix_excluded_dirs)
            cur = Path(dirpath)
            rel_dir = cur.relative_to(ext_dir)
            for fname in sorted(filenames):
                if is_excluded_file(fname) or fname.endswith(".vsix"):
                    continue
                src_file = cur / fname
                if not src_file.is_file():
                    continue
                arc = (
                    f"extension/{fname}"
                    if str(rel_dir) == "."
                    else f"extension/{rel_dir.as_posix()}/{fname}"
                )
                zf.write(src_file, arcname=arc)
    return out_vsix


def create_archive(
    staging_parent: Path,
    bundle_name: str,
    out_dir: Path,
    fmt: str,
) -> Path:
    out_dir.mkdir(parents=True, exist_ok=True)
    if fmt == "dir":
        dest = out_dir / bundle_name
        if dest.exists():
            shutil.rmtree(dest)
        shutil.move(str(staging_parent / bundle_name), str(dest))
        return dest

    if fmt == "tar.zst":
        zstd_bin = shutil.which("zstd")
        tar_bin = shutil.which("tar")
        if not zstd_bin:
            raise RuntimeError("--format tar.zst requested, but `zstd` is not in PATH.")
        if not tar_bin:
            raise RuntimeError("--format tar.zst requested, but `tar` is not in PATH.")
        archive_path = out_dir / f"{bundle_name}.tar.zst"
        if archive_path.exists():
            archive_path.unlink()
        tar_cmd = [tar_bin, "-cf", "-", "-C", str(staging_parent), bundle_name]
        zstd_cmd = [zstd_bin, "-T0", "-9", "-f", "-q", "-o", str(archive_path)]
        tar_proc = subprocess.Popen(tar_cmd, stdout=subprocess.PIPE)
        assert tar_proc.stdout is not None
        zstd_proc = subprocess.Popen(zstd_cmd, stdin=tar_proc.stdout)
        tar_proc.stdout.close()
        zstd_rc = zstd_proc.wait()
        tar_rc = tar_proc.wait()
        if tar_rc != 0 or zstd_rc != 0:
            raise RuntimeError(
                f"Failed to create {archive_path} (tar rc={tar_rc}, zstd rc={zstd_rc})"
            )
    elif fmt == "tar.gz":
        archive_path = out_dir / f"{bundle_name}.tar.gz"
        if archive_path.exists():
            archive_path.unlink()
        with tarfile.open(archive_path, "w:gz") as tf:
            tf.add(staging_parent / bundle_name, arcname=bundle_name)
    else:
        raise ValueError(f"Unsupported format: {fmt}")

    digest = sha256_file(archive_path)
    sha_path = Path(f"{archive_path}.sha256")
    sha_path.write_text(f"{digest}  {archive_path.name}\n", encoding="utf-8")
    return archive_path


def extract_archive_for_verify(archive_path: Path, fmt: str, dest_dir: Path) -> Path:
    if fmt == "dir":
        return archive_path

    if fmt == "tar.zst":
        zstd_bin = shutil.which("zstd")
        tar_bin = shutil.which("tar")
        if not zstd_bin or not tar_bin:
            raise RuntimeError("Need `tar` and `zstd` in PATH to verify tar.zst archive.")
        zstd_proc = subprocess.Popen(
            [zstd_bin, "-d", "-c", str(archive_path)],
            stdout=subprocess.PIPE,
        )
        assert zstd_proc.stdout is not None
        tar_proc = subprocess.Popen(
            [tar_bin, "-xf", "-", "-C", str(dest_dir)],
            stdin=zstd_proc.stdout,
        )
        zstd_proc.stdout.close()
        tar_rc = tar_proc.wait()
        zstd_rc = zstd_proc.wait()
        if zstd_rc != 0 or tar_rc != 0:
            raise RuntimeError(
                f"Failed to extract {archive_path} (zstd rc={zstd_rc}, tar rc={tar_rc})"
            )
    elif fmt == "tar.gz":
        with tarfile.open(archive_path, "r:gz") as tf:
            tf.extractall(dest_dir)
    else:
        raise ValueError(f"Unsupported format: {fmt}")

    entries = [p for p in dest_dir.iterdir() if p.is_dir()]
    if len(entries) != 1:
        raise RuntimeError(f"Expected 1 top-level directory in archive, found: {entries}")
    return entries[0]


def verify_bundle(artifact_path: Path, fmt: str) -> None:
    print("\n[verify] Running standalone smoke test...")
    with tempfile.TemporaryDirectory(prefix="flurry-verify-") as tmp:
        tmp_path = Path(tmp)
        if fmt == "dir":
            bundle_root = artifact_path
        else:
            extract_dir = tmp_path / "extracted"
            extract_dir.mkdir()
            bundle_root = extract_archive_for_verify(artifact_path, fmt, extract_dir)

        work_dir = tmp_path / "workdir"
        work_dir.mkdir()

        clean_env = dict(os.environ)
        for var in (
            "LUNA_SYSROOT",
            "FLURRY_SYSROOT",
            "LUNA_LLVM_LIB",
            "LUNA_SYSROOT_PREBUILT_DIR",
            "LD_LIBRARY_PATH",
        ):
            clean_env.pop(var, None)

        luna_bin = bundle_root / "bin" / "luna"
        lld_bin = bundle_root / "bin" / "ld.lld"

        # 1. Check luna --version
        ver_proc = subprocess.run(
            [str(luna_bin), "--version"],
            cwd=str(work_dir),
            env=clean_env,
            capture_output=True,
            text=True,
            check=False,
        )
        if ver_proc.returncode != 0:
            raise RuntimeError(
                f"[verify] `bin/luna --version` failed (rc={ver_proc.returncode}):\n"
                f"stdout: {ver_proc.stdout}\nstderr: {ver_proc.stderr}"
            )
        print(f"[verify] luna --version: {ver_proc.stdout.strip()}")

        # 2. Check bundled ld.lld --version
        lld_proc = subprocess.run(
            [str(lld_bin), "--version"],
            cwd=str(work_dir),
            env=clean_env,
            capture_output=True,
            text=True,
            check=False,
        )
        if lld_proc.returncode != 0:
            raise RuntimeError(
                f"[verify] `bin/ld.lld --version` failed (rc={lld_proc.returncode}):\n"
                f"stdout: {lld_proc.stdout}\nstderr: {lld_proc.stderr}"
            )
        print(f"[verify] ld.lld --version: {lld_proc.stdout.strip()}")

        # 3. Compile and run hello.fl with no LUNA_SYSROOT / LUNA_LLVM_LIB
        hello_fl = work_dir / "hello.fl"
        hello_bin = work_dir / "hello"
        hello_fl.write_text(VERIFY_HELLO_FL, encoding="utf-8")

        build_proc = subprocess.run(
            [str(luna_bin), "build", str(hello_fl), "--release", "-o", str(hello_bin)],
            cwd=str(work_dir),
            env=clean_env,
            capture_output=True,
            text=True,
            check=False,
        )
        if build_proc.returncode != 0:
            raise RuntimeError(
                f"[verify] `luna build hello.fl` failed (rc={build_proc.returncode}):\n"
                f"stdout: {build_proc.stdout}\nstderr: {build_proc.stderr}"
            )

        run_proc = subprocess.run(
            [str(hello_bin)],
            cwd=str(work_dir),
            env=clean_env,
            capture_output=True,
            text=True,
            check=False,
        )
        if run_proc.returncode != 0 or "Hello from standalone Flurry!" not in run_proc.stdout:
            raise RuntimeError(
                f"[verify] compiled hello binary failed (rc={run_proc.returncode}):\n"
                f"stdout: {run_proc.stdout}\nstderr: {run_proc.stderr}"
            )
        print(f"[verify] hello.fl output: {run_proc.stdout.strip()}")
        print("[verify] PASS — standalone bundle is self-contained and functional.")


def parse_args(argv: Sequence[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Package a standalone, relocatable Flurry distribution bundle."
    )
    parser.add_argument(
        "--luna",
        default=None,
        help="Path to the built `luna` binary (default: auto-detect target/release/luna or target/debug/luna).",
    )
    parser.add_argument(
        "--lld",
        default=None,
        help="Path to `ld.lld` binary (default: auto-detect via PATH).",
    )
    parser.add_argument(
        "--opt",
        default=None,
        help="Path to LLVM opt binary for ThinLTO summary generation (default: auto-detect next to lld or PATH).",
    )
    parser.add_argument(
        "--llvm-lib",
        default=None,
        help="Path to libLLVM shared library (default: auto-detect libLLVM.so.23 / libLLVM-23.so).",
    )
    parser.add_argument(
        "--version",
        default="0.1.0",
        help="Release version string (default: 0.1.0).",
    )
    parser.add_argument(
        "--target",
        default=None,
        help="Target triple (default: auto-detected, e.g. x86_64-linux-gnu).",
    )
    parser.add_argument(
        "--out-dir",
        default="dist",
        help="Output directory for the release artifact (default: dist/).",
    )
    parser.add_argument(
        "--format",
        choices=("tar.zst", "tar.gz", "dir"),
        default=None,
        help="Output format (default: tar.zst if zstd is available, else tar.gz).",
    )
    parser.add_argument(
        "--verify",
        action="store_true",
        help="Run a standalone smoke test after packaging (no LUNA_SYSROOT / LUNA_LLVM_LIB).",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print planned bundle contents and sizes without writing any files.",
    )
    parser.add_argument(
        "--repo-root",
        default=None,
        help="Override repository root directory (default: parent of scripts/).",
    )
    return parser.parse_args(argv)


def main(argv: Sequence[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)

    repo_root = (
        Path(args.repo_root).expanduser().resolve()
        if args.repo_root
        else Path(__file__).resolve().parent.parent
    )
    target = args.target or detect_target_triple()
    fmt = args.format or default_archive_format()
    out_dir = Path(args.out_dir).expanduser()
    if not out_dir.is_absolute():
        out_dir = (Path.cwd() / out_dir).resolve()
    bundle_name = f"flurry-{args.version}-{target}"

    luna_path = discover_luna(repo_root, args.luna)
    lld_path = discover_lld(args.lld)
    opt_path: Path | None = None
    if args.opt:
        cand = Path(args.opt).expanduser().resolve()
        if not cand.is_file():
            raise FileNotFoundError(f"--opt binary not found: {cand}")
        opt_path = cand
    else:
        sibling_opt = lld_path.parent / "opt"
        if sibling_opt.is_file():
            opt_path = sibling_opt.resolve()
        else:
            found_opt = shutil.which("opt")
            if found_opt:
                opt_path = Path(found_opt).resolve()
    llvm_lib_path = discover_llvm_lib(args.llvm_lib)
    lld_deps = discover_lld_shared_deps(lld_path)

    # Plan all components
    plans: list[ComponentPlan] = []

    bin_plan = ComponentPlan(name="bin")
    bin_entries: list[tuple[Path, str]] = [(luna_path, "bin/luna"), (lld_path, "bin/ld.lld")]
    if opt_path is not None:
        bin_entries.append((opt_path, "bin/opt"))
    for src, rel in bin_entries:
        bin_plan.files += 1
        bin_plan.bytes += src.stat().st_size
        bin_plan.entries.append((src, rel))
    plans.append(bin_plan)

    lib_plan = ComponentPlan(name="lib")
    lib_plan.files += 1
    lib_plan.bytes += llvm_lib_path.stat().st_size
    lib_plan.entries.append((llvm_lib_path, f"lib/{llvm_lib_path.name}"))
    seen_dep_names = {llvm_lib_path.name}
    for _, dep_path in lld_deps:
        if dep_path.name not in seen_dep_names:
            lib_plan.files += 1
            lib_plan.bytes += dep_path.stat().st_size
            lib_plan.entries.append((dep_path, f"lib/{dep_path.name}"))
            seen_dep_names.add(dep_path.name)
    plans.append(lib_plan)

    for src_rel, dst_rel, required in TREE_COMPONENTS:
        src_path = repo_root / src_rel
        if not src_path.is_dir():
            if required:
                raise FileNotFoundError(f"Required component directory missing: {src_path}")
            continue
        plans.append(collect_tree_plan(src_path, dst_rel))

    top_plan = collect_top_level_files(repo_root)
    if top_plan.files > 0:
        plans.append(top_plan)

    total_files = sum(p.files for p in plans)
    total_bytes = sum(p.bytes for p in plans)

    print(f"Flurry standalone release packager")
    print(f"  Bundle:     {bundle_name}")
    print(f"  Format:     {fmt}")
    print(f"  Output dir: {out_dir}")
    print(f"  luna:       {luna_path}")
    print(f"  ld.lld:     {lld_path}")
    if opt_path is not None:
        print(f"  opt:        {opt_path}")
    print(f"  libLLVM:    {llvm_lib_path}")
    if lld_deps:
        print(f"  lld libs:   {len(lld_deps)} shared library(s) ({', '.join(s for s, _ in lld_deps)})")
    print()
    print(f"  {'Component':<24} {'Files':>8} {'Uncompressed Size':>18}")
    print(f"  {'-' * 24} {'-' * 8} {'-' * 18}")
    for p in plans:
        print(f"  {p.name:<24} {p.files:>8} {format_bytes(p.bytes):>18}")
    print(f"  {'-' * 24} {'-' * 8} {'-' * 18}")
    print(f"  {'TOTAL':<24} {total_files:>8} {format_bytes(total_bytes):>18}")

    if args.dry_run:
        ext = "" if fmt == "dir" else f".{fmt}"
        print(f"\n[dry-run] Planned artifact: {out_dir / (bundle_name + ext)}")
        if fmt != "dir":
            print(f"[dry-run] Planned checksum: {out_dir / (bundle_name + ext + '.sha256')}")
        if args.verify:
            print("[dry-run] Skipping --verify in dry-run mode.")
        return 0

    with tempfile.TemporaryDirectory(prefix="flurry-stage-") as stage_tmp:
        staging_parent = Path(stage_tmp)
        bundle_dir = staging_parent / bundle_name
        bundle_dir.mkdir(parents=True, exist_ok=True)

        # 1. Stage binaries
        dst_luna = bundle_dir / "bin" / "luna"
        dst_lld = bundle_dir / "bin" / "ld.lld"
        copy_file_preserving_mode(luna_path, dst_luna, executable=True)
        copy_file_preserving_mode(lld_path, dst_lld, executable=True)
        patch_elf_rpath(dst_lld, "$ORIGIN/../lib")
        dst_opt: Path | None = None
        if opt_path is not None:
            dst_opt = bundle_dir / "bin" / "opt"
            copy_file_preserving_mode(opt_path, dst_opt, executable=True)
            patch_elf_rpath(dst_opt, "$ORIGIN/../lib")

        # 2. Stage libLLVM (+ symlinks) and liblld*.so*
        staged_libs = stage_llvm_and_lld_libs(bundle_dir, llvm_lib_path, lld_deps)

        # 3. Stage directory trees & top-level files
        for p in plans:
            if p.name in ("bin", "lib"):
                continue
            for src_file, rel_path in p.entries:
                copy_file_preserving_mode(src_file, bundle_dir / rel_path)

        # 3b. Build installable VS Code extension (.vsix) into bundle/support/ and out_dir/
        vsix_staged: Path | None = None
        vscode_ext_dir = repo_root / "support" / "vscode-flurry"
        if vscode_ext_dir.is_dir():
            ext_pkg = json.loads((vscode_ext_dir / "package.json").read_text(encoding="utf-8"))
            ext_name = str(ext_pkg.get("name", "vscode-flurry"))
            ext_ver = str(ext_pkg.get("version", args.version))
            vsix_name = f"{ext_name}-{ext_ver}.vsix"
            vsix_staged = build_vscode_vsix(vscode_ext_dir, bundle_dir / "support" / vsix_name)
            out_dir.mkdir(parents=True, exist_ok=True)
            copy_file_preserving_mode(vsix_staged, out_dir / vsix_name)

        # 4. Generate MANIFEST.json
        binaries_manifest: dict[str, dict[str, object]] = {}
        extra_hashed = [p for p in (dst_opt, vsix_staged) if p is not None]
        for bin_file in [dst_luna, dst_lld, *staged_libs, *extra_hashed]:
            rel = bin_file.relative_to(bundle_dir).as_posix()
            binaries_manifest[rel] = {
                "sha256": sha256_file(bin_file),
                "size": bin_file.stat().st_size,
            }

        manifest = {
            "name": "flurry",
            "version": args.version,
            "target": target,
            **git_metadata(repo_root),
            "build_date": dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "format": fmt,
            "components": {
                p.name: {"files": p.files, "bytes": p.bytes}
                for p in plans
            },
            "binaries": binaries_manifest,
        }
        (bundle_dir / "MANIFEST.json").write_text(
            json.dumps(manifest, indent=2) + "\n",
            encoding="utf-8",
        )

        # 5. Archive or move directory
        artifact_path = create_archive(staging_parent, bundle_name, out_dir, fmt)

    print(f"\nCreated: {artifact_path}")
    if fmt != "dir":
        print(f"  Size:     {format_bytes(artifact_path.stat().st_size)}")
        print(f"  Checksum: {artifact_path}.sha256")

    if args.verify:
        verify_bundle(artifact_path, fmt)

    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as exc:
        print(f"error: {exc}", file=sys.stderr)
        sys.exit(1)
