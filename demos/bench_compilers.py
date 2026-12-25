#!/usr/bin/env python3
"""Reproducible realistic-application compiler benchmark & equivalence harness for `demos/`.

Compares a baseline compiler (default: Stage-0 LLVM `./target/release/luna`) against a
candidate compiler (default: native Stage-1 `/tmp/luna-stage1`) across the 5 standalone
Flurry applications in `demos/` (`freight`, `rollup`, `relief`, `folio`, `catalog`):

  1. `--mode compile-debug`:
     Apples-to-apples clean-cache (`--cache-dir` per run) compilation benchmark via
     `development/luna_safe.py`, comparing baseline debug (`--opt-level 0`) vs candidate
     TPDE (`--backend=tpde --opt-level 0`), plus optional optimized compile comparison
     (`--include-opt-compile` or `--mode compile-opt`).
  2. `--mode runtime-opt`:
     - Prepares reusable input snapshot once via `demos/corpus.py prepare` (outside timing).
     - Builds baseline (`--opt-level 3 --target-cpu native`) and candidate
       (`--backend=max-opt --opt-level 3 --target-cpu native`) executables via
       `development/luna_safe.py` into `<work-dir>/bin_llvm` and `<work-dir>/bin_stage1`.
     - Audits binaries via `readelf` for zero `libLLVM`, zero `libc` / `PT_INTERP`,
       zero external CRT symbols, and zero ELF `STT_TLS` / `TPOFF`.
     - Runs `demos/test_apps.py` black-box smoke tests on both binary directories.
     - Directly times each demo binary with exact `demos/corpus.py` argv (warmup +
       interleaved A/B runs, median & IQR), keeping prepare/verify/diff outside timing,
       plus optional `--perf-stat` (`cycles`, `instructions`, `IPC`, `branch-misses`).
     - Runs `demos/corpus.py verify` on both output directories AND `diff -qr` bit-for-bit
       equivalence check (reporting any mismatch explicitly, never silently ignoring diffs).
     - Emits per-app runtime ms, `% speedup` vs LLVM `-O3`, geometric-mean speedup, and
       peak speedup in a clean Markdown table + optional JSON report (`--json-out`).
  3. `--mode all`:
     Runs both `compile-debug` and `runtime-opt` in sequence and writes a unified report.
"""

from __future__ import annotations

import argparse
from dataclasses import asdict, dataclass, field
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import re
import shlex
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from typing import Any

DEMOS_DIR = Path(__file__).resolve().parent
REPO_ROOT = DEMOS_DIR.parent
LUNA_SAFE_SCRIPT = REPO_ROOT / "development" / "luna_safe.py"
CORPUS_SCRIPT = DEMOS_DIR / "corpus.py"
TEST_APPS_SCRIPT = DEMOS_DIR / "test_apps.py"

sys.path.insert(0, str(DEMOS_DIR))
import corpus as demos_corpus  # noqa: E402

ALL_APPS: tuple[str, ...] = ("freight", "rollup", "relief", "folio", "catalog")
APP_SMOKE_TESTS: dict[str, tuple[str, ...]] = {
    "rollup": (
        "Applications.test_join_multiplicity_filters_ties_and_quotes",
        "Applications.test_checked_sum_and_lexicographic_tie_break",
    ),
    "freight": ("Applications.test_loading_travel_and_unreachable_demand",),
    "relief": ("Applications.test_depth_is_independent_of_face_order",),
    "folio": ("Applications.test_document_themes_and_viewport_bounds",),
    "catalog": ("Applications.test_source_identity_spans_and_missing_input",),
}
APP_OUTPUT_PREFIXES: dict[str, tuple[str, ...]] = {
    "rollup": ("totals.csv",),
    "freight": ("ledger.csv",),
    "relief": ("land.ppm",),
    "folio": ("page.csv", "page-*.ppm"),
    "catalog": ("index-files.csv", "index-symbols.csv"),
}


@dataclass(frozen=True)
class DeclaredAppDynDeps:
    """Declared app-level OS/graphics/font dynamic-link contract for a demo app.

    Pure Flurry binaries must never link `libLLVM`, C runtime startup (`crt*.o`
    / `__libc_start_main`), ELF TLS (`STT_TLS` / `TPOFF`), or general `libc`
    APIs. Apps that intentionally use `std.ffi.c.DynamicLink` (for example,
    `folio` loading OS font discovery via `silver_text` -> `libfontconfig.so.1`)
    require `PT_INTERP` and the dynamic-loader symbols (`dlopen`/`dlsym`/
    `dlclose`, hosted in `libc.so.6` on glibc >= 2.34 or `libdl.so.2`) and
    nothing else.
    """

    allowed_needed_libs: tuple[str, ...] = ()
    allowed_undef_symbols: tuple[str, ...] = ()
    allow_interp: bool = False
    runtime_dlopen_libs: tuple[str, ...] = ()
    reason: str = ""


APP_DECLARED_DYN_DEPS: dict[str, DeclaredAppDynDeps] = {
    "folio": DeclaredAppDynDeps(
        allowed_needed_libs=("libc.so.6", "libdl.so.2", "libfontconfig.so.1"),
        allowed_undef_symbols=("dlopen", "dlsym", "dlclose"),
        allow_interp=True,
        runtime_dlopen_libs=("libfontconfig.so.1", "libutf8proc.so.3"),
        reason="silver_text DynamicLink OS font discovery (libfontconfig.so.1) and grapheme data (libutf8proc)",
    ),
}

LUNA_SAFE_SUMMARY_RE = re.compile(
    r"\[luna-safe\]\s+exit=(?P<exit>-?\d+)\s+elapsed=(?P<elapsed>[0-9.]+)s\s+peak_rss=(?P<rss>\d+)\s+MiB"
)


@dataclass
class BuildInvocation:
    compiler: str
    app: str
    cmd: list[str]
    returncode: int
    outer_wall_ms: float
    luna_elapsed_ms: float
    peak_rss_mib: float
    stderr_tail: str = ""


@dataclass
class ElfAudit:
    binary: str
    sha256: str
    size_bytes: int
    needed_libs: list[str] = field(default_factory=list)
    undef_symbols: list[str] = field(default_factory=list)
    has_interp: bool = False
    has_libllvm: bool = False
    has_libc: bool = False
    crt_symbols: list[str] = field(default_factory=list)
    tls_symbols: list[str] = field(default_factory=list)
    tpoff_relocs: list[str] = field(default_factory=list)
    classification: str = "fail"
    declared_app_deps: list[str] = field(default_factory=list)
    declared_app_deps_reason: str = ""
    passed: bool = False
    violations: list[str] = field(default_factory=list)


@dataclass
class SampleStats:
    samples_ms: list[float]
    median_ms: float
    min_ms: float
    max_ms: float
    iqr_ms: float


# ---------------------------------------------------------------------------
# Host & Statistics Helpers
# ---------------------------------------------------------------------------


def collect_host_info() -> dict[str, Any]:
    cpu_model = platform.processor() or "unknown"
    flags: list[str] = []
    cpuinfo = Path("/proc/cpuinfo")
    if cpuinfo.exists():
        for line in cpuinfo.read_text(encoding="utf-8", errors="ignore").splitlines():
            if line.startswith("model name") and ":" in line:
                cpu_model = line.split(":", 1)[1].strip()
            elif line.startswith("flags") and ":" in line:
                raw = set(line.split(":", 1)[1].strip().split())
                wanted = [
                    "sse2",
                    "ssse3",
                    "sse4_2",
                    "avx2",
                    "avx512f",
                    "avx512bw",
                    "bmi1",
                    "bmi2",
                    "popcnt",
                    "pclmulqdq",
                ]
                flags = [f for f in wanted if f in raw]
                break
    return {
        "os": platform.platform(),
        "arch": platform.machine(),
        "cpu_model": cpu_model,
        "cpu_count": os.cpu_count(),
        "isa_flags": flags,
    }


def _percentile(sorted_vals: list[float], p: float) -> float:
    if not sorted_vals:
        return 0.0
    if len(sorted_vals) == 1:
        return sorted_vals[0]
    k = (len(sorted_vals) - 1) * p
    lo = math.floor(k)
    hi = math.ceil(k)
    if lo == hi:
        return sorted_vals[lo]
    return sorted_vals[lo] + (sorted_vals[hi] - sorted_vals[lo]) * (k - lo)


def summarize_samples(samples_ms: list[float]) -> SampleStats:
    if not samples_ms:
        return SampleStats(samples_ms=[], median_ms=0.0, min_ms=0.0, max_ms=0.0, iqr_ms=0.0)
    s = sorted(samples_ms)
    med = statistics.median(s)
    q1 = _percentile(s, 0.25)
    q3 = _percentile(s, 0.75)
    return SampleStats(
        samples_ms=[round(x, 3) for x in samples_ms],
        median_ms=round(med, 3),
        min_ms=round(s[0], 3),
        max_ms=round(s[-1], 3),
        iqr_ms=round(q3 - q1, 3),
    )


def geomean(ratios: list[float]) -> float | None:
    valid = [r for r in ratios if r > 0.0]
    if not valid:
        return None
    return math.exp(sum(math.log(r) for r in valid) / len(valid))


def speedup_pct(baseline_ms: float, candidate_ms: float) -> float | None:
    if baseline_ms <= 0.0 or candidate_ms <= 0.0:
        return None
    return ((baseline_ms / candidate_ms) - 1.0) * 100.0


def speedup_ratio(baseline_ms: float, candidate_ms: float) -> float | None:
    if baseline_ms <= 0.0 or candidate_ms <= 0.0:
        return None
    return baseline_ms / candidate_ms


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while True:
            chunk = f.read(1 << 20)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


# ---------------------------------------------------------------------------
# Subprocess Execution (`luna_safe.py`, direct binary timing, `perf stat`)
# ---------------------------------------------------------------------------


def parse_luna_safe_summary(stderr: str) -> tuple[float | None, float | None]:
    matches = list(LUNA_SAFE_SUMMARY_RE.finditer(stderr))
    if not matches:
        return None, None
    last = matches[-1]
    elapsed_ms = float(last.group("elapsed")) * 1000.0
    rss_mib = float(last.group("rss"))
    return elapsed_ms, rss_mib


def run_luna_safe_build(
    *,
    luna_bin: Path,
    app: str,
    out_bin: Path,
    cache_dir: Path,
    sysroot: Path,
    extra_flags: list[str],
    jobs: int,
    timeout_s: int,
    max_rss_mib: int,
    min_avail_mib: int,
    kill_avail_mib: int,
    dry_run: bool,
) -> BuildInvocation:
    if dry_run:
        cmd = [
            sys.executable,
            "-B",
            str(LUNA_SAFE_SCRIPT),
            "--luna-bin",
            str(luna_bin),
            "--max-rss-mib",
            str(max_rss_mib),
            "--min-avail-mib",
            str(min_avail_mib),
            "--kill-avail-mib",
            str(kill_avail_mib),
            "--timeout",
            str(timeout_s),
            "--max-jobs",
            str(max(1, jobs)),
            "--",
            "build",
            "demos",
            "-p",
            app,
            "--locked",
            "--sysroot",
            str(sysroot),
            "--cache-dir",
            str(cache_dir),
            "-j",
            str(max(1, jobs)),
            "-o",
            str(out_bin),
            *extra_flags,
        ]
        print(f"[dry-run:build:{app}] {shlex.join(cmd)}")
        return BuildInvocation(
            compiler=str(luna_bin),
            app=app,
            cmd=cmd,
            returncode=0,
            outer_wall_ms=0.0,
            luna_elapsed_ms=0.0,
            peak_rss_mib=0.0,
        )

    out_bin.parent.mkdir(parents=True, exist_ok=True)
    cmd = [
        sys.executable,
        "-B",
        str(LUNA_SAFE_SCRIPT),
        "--luna-bin",
        str(luna_bin),
        "--max-rss-mib",
        str(max_rss_mib),
        "--min-avail-mib",
        str(min_avail_mib),
        "--kill-avail-mib",
        str(kill_avail_mib),
        "--timeout",
        str(timeout_s),
        "--max-jobs",
        str(max(1, jobs)),
        "--",
        "build",
        "demos",
        "-p",
        app,
        "--locked",
        "--sysroot",
        str(sysroot),
        "--cache-dir",
        str(cache_dir),
        "-j",
        str(max(1, jobs)),
        "-o",
        str(out_bin),
        *extra_flags,
    ]

    t0 = time.perf_counter_ns()
    proc = subprocess.run(
        cmd,
        cwd=REPO_ROOT,
        capture_output=True,
        text=True,
        timeout=timeout_s + 30,
    )
    t1 = time.perf_counter_ns()
    outer_ms = (t1 - t0) / 1_000_000.0
    parsed_ms, parsed_rss = parse_luna_safe_summary(proc.stderr)
    stderr_lines = proc.stderr.strip().splitlines()
    tail = "\n".join(stderr_lines[-20:]) if stderr_lines else ""
    return BuildInvocation(
        compiler=str(luna_bin),
        app=app,
        cmd=cmd,
        returncode=proc.returncode,
        outer_wall_ms=round(outer_ms, 3),
        luna_elapsed_ms=round(parsed_ms if parsed_ms is not None else outer_ms, 3),
        peak_rss_mib=round(parsed_rss if parsed_rss is not None else 0.0, 2),
        stderr_tail=tail,
    )


def run_timed_binary(
    cmd: list[str],
    *,
    cwd: Path,
    timeout_s: int,
    taskset: str | None = None,
) -> tuple[int, float, float, str]:
    full_cmd = ["taskset", "-c", taskset, *cmd] if taskset else list(cmd)
    timed_out = threading.Event()
    with tempfile.TemporaryFile() as err_f:
        t0 = time.perf_counter_ns()
        proc = subprocess.Popen(
            full_cmd,
            cwd=cwd,
            stdout=subprocess.DEVNULL,
            stderr=err_f,
            start_new_session=True,
        )

        def _kill_on_timeout() -> None:
            timed_out.set()
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except OSError:
                pass

        timer = threading.Timer(float(timeout_s), _kill_on_timeout)
        timer.daemon = True
        timer.start()
        try:
            _, status, ru = os.wait4(proc.pid, 0)
            t1 = time.perf_counter_ns()
        finally:
            timer.cancel()

        err_f.seek(0)
        stderr_str = err_f.read().decode("utf-8", errors="replace")

    if timed_out.is_set():
        rc = 124
        stderr_str = f"TIMEOUT after {timeout_s}s\n{stderr_str}".strip()
    elif os.WIFEXITED(status):
        rc = os.WEXITSTATUS(status)
    elif os.WIFSIGNALED(status):
        rc = -os.WTERMSIG(status)
    else:
        rc = 1
    proc.returncode = rc

    wall_ms = (t1 - t0) / 1_000_000.0
    rss_mib = (ru.ru_maxrss / 1024.0) if sys.platform.startswith("linux") else (ru.ru_maxrss / (1024.0 * 1024.0))
    return rc, wall_ms, round(rss_mib, 2), stderr_str


def collect_perf_stat(
    cmd: list[str],
    *,
    cwd: Path,
    timeout_s: int,
    taskset: str | None = None,
) -> dict[str, Any]:
    if shutil.which("perf") is None:
        return {"available": False, "reason": "perf not found in PATH"}
    base_cmd = ["taskset", "-c", taskset, *cmd] if taskset else list(cmd)
    perf_cmd = ["perf", "stat", "-x", ",", "-e", "cycles,instructions,branch-misses", "--", *base_cmd]
    try:
        proc = subprocess.run(
            perf_cmd,
            cwd=cwd,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            text=True,
            timeout=timeout_s,
        )
    except subprocess.TimeoutExpired:
        return {"available": True, "returncode": 124, "error": f"TIMEOUT after {timeout_s}s"}
    counters: dict[str, Any] = {"available": True, "returncode": proc.returncode}
    for line in proc.stderr.splitlines():
        cols = [c.strip() for c in line.split(",")]
        if len(cols) >= 3 and cols[2]:
            event = cols[2].split(":")[0]
            try:
                counters[event] = int(cols[0])
            except ValueError:
                counters[event] = cols[0]
    cycles = counters.get("cycles")
    insns = counters.get("instructions")
    if isinstance(cycles, int) and isinstance(insns, int) and cycles > 0:
        counters["ipc"] = round(insns / cycles, 4)
    return counters


# ---------------------------------------------------------------------------
# ELF Zero-Deps / Zero-LLVM / Zero-TLS Audit
# ---------------------------------------------------------------------------


def audit_elf_binary(
    binary: Path,
    *,
    pure_flurry: bool = True,
    declared_deps: DeclaredAppDynDeps | None = None,
) -> ElfAudit:
    if not binary.exists():
        return ElfAudit(
            binary=str(binary),
            sha256="",
            size_bytes=0,
            passed=False,
            violations=[f"binary not found: {binary}"],
        )
    if shutil.which("readelf") is None:
        return ElfAudit(
            binary=str(binary),
            sha256=sha256_file(binary),
            size_bytes=binary.stat().st_size,
            passed=False,
            violations=["`readelf` not found in PATH"],
        )

    def _readelf(flag: str) -> str:
        res = subprocess.run(
            ["readelf", flag, str(binary)],
            capture_output=True,
            text=True,
            timeout=60,
        )
        return res.stdout

    dyn_out = _readelf("-dW")
    phdr_out = _readelf("-lW")
    sym_out = _readelf("-sW")
    reloc_out = _readelf("-rW")

    report = ElfAudit(
        binary=str(binary),
        sha256=sha256_file(binary),
        size_bytes=binary.stat().st_size,
    )

    for line in dyn_out.splitlines():
        m = re.search(r"\(NEEDED\)\s+Shared library:\s+\[([^\]]+)\]", line)
        if m:
            lib = m.group(1)
            report.needed_libs.append(lib)
            lower = lib.lower()
            if "llvm" in lower:
                report.has_libllvm = True
            if "libc.so" in lower or lower.startswith("libc."):
                report.has_libc = True

    if re.search(r"^\s*INTERP\b", phdr_out, re.MULTILINE):
        report.has_interp = True

    crt_markers = ("__libc_start_main", "crt1.o", "crti.o", "crtn.o", "__libc_csu_init")
    for line in sym_out.splitlines():
        parts = line.split()
        if len(parts) < 8:
            continue
        sym_type = parts[3]
        sym_bind = parts[4]
        sym_ndx = parts[6]
        sym_name = parts[7]
        sym_tail = " ".join(parts[7:])
        if sym_type == "TLS":
            report.tls_symbols.append(sym_name)
        if sym_ndx == "UND" and sym_bind in ("GLOBAL", "WEAK"):
            base_sym = sym_name.split("@", 1)[0]
            if base_sym and base_sym not in report.undef_symbols:
                report.undef_symbols.append(base_sym)
        for marker in crt_markers:
            if marker in sym_tail and sym_name not in report.crt_symbols:
                report.crt_symbols.append(sym_name)

    for line in reloc_out.splitlines():
        if "TPOFF" in line or "DTPMOD" in line or "DTPOFF" in line:
            report.tpoff_relocs.append(line.strip())

    violations: list[str] = []
    if report.has_libllvm:
        violations.append(f"forbidden libLLVM NEEDED dependency: {report.needed_libs}")
    if pure_flurry:
        if report.crt_symbols:
            violations.append(f"external CRT symbols present: {report.crt_symbols}")
        if declared_deps is not None:
            unexpected_libs = [
                lib for lib in report.needed_libs if lib not in declared_deps.allowed_needed_libs
            ]
            unexpected_syms = [
                sym for sym in report.undef_symbols if sym not in declared_deps.allowed_undef_symbols
            ]
            if unexpected_libs:
                violations.append(f"undeclared external NEEDED libraries present: {unexpected_libs}")
            if unexpected_syms:
                violations.append(
                    f"undeclared external undefined symbols present: {unexpected_syms}"
                )
            if report.has_interp and not declared_deps.allow_interp:
                violations.append("PT_INTERP dynamic loader segment present")
            if report.needed_libs or report.has_interp or report.undef_symbols:
                report.declared_app_deps = list(
                    declared_deps.runtime_dlopen_libs or report.needed_libs
                )
                report.declared_app_deps_reason = declared_deps.reason
        else:
            if report.has_libc or report.needed_libs:
                violations.append(f"external NEEDED libraries present: {report.needed_libs}")
            if report.has_interp:
                violations.append("PT_INTERP dynamic loader segment present")
            if report.undef_symbols:
                violations.append(f"external undefined symbols present: {report.undef_symbols}")
    if report.tls_symbols:
        violations.append(f"ELF STT_TLS symbols present: {report.tls_symbols}")
    if report.tpoff_relocs:
        violations.append(f"ELF TLS relocations (TPOFF/DTPOFF) present: {len(report.tpoff_relocs)}")

    report.violations = violations
    report.passed = len(violations) == 0
    if not report.passed:
        report.classification = "fail"
    elif not pure_flurry:
        report.classification = "baseline-dynamic"
    elif report.needed_libs or report.has_interp or report.undef_symbols:
        report.classification = "app-dynlink"
    else:
        report.classification = "pure-static"
    return report


# ---------------------------------------------------------------------------
# Corpus Data Preparation, Smoke Checks, Verification, Bit-Exact Diff
# ---------------------------------------------------------------------------


def ensure_corpus_data(data_dir: Path, size: str, seed: int, *, dry_run: bool) -> dict[str, Any]:
    cfg_path = data_dir / "config.json"
    if cfg_path.exists():
        try:
            existing = json.loads(cfg_path.read_text(encoding="utf-8"))
            if existing.get("size") == size and existing.get("seed") == seed:
                return existing
        except (OSError, json.JSONDecodeError):
            pass
    cmd = [
        sys.executable,
        "-B",
        str(CORPUS_SCRIPT),
        "prepare",
        str(data_dir),
        "--size",
        size,
        "--seed",
        str(seed),
    ]
    if dry_run:
        print(f"[dry-run:prepare] {shlex.join(cmd)}")
        count, _n, _side, ticks, pixels = demos_corpus.SIZES[size]
        return {"seed": seed, "size": size, "pixels": pixels, "ticks": ticks, "rate": 256}
    if data_dir.exists():
        shutil.rmtree(data_dir)
    subprocess.run(cmd, cwd=REPO_ROOT, check=True, timeout=600)
    return json.loads(cfg_path.read_text(encoding="utf-8"))


def clean_app_outputs(out_dir: Path, app: str) -> None:
    if not out_dir.exists():
        return
    for pattern in APP_OUTPUT_PREFIXES.get(app, ()):
        for path in out_dir.glob(pattern):
            if path.is_file():
                path.unlink()


def run_smoke_tests(bin_dir: Path, apps: list[str], *, dry_run: bool) -> dict[str, Any]:
    test_names: list[str] = []
    for app in apps:
        test_names.extend(APP_SMOKE_TESTS.get(app, ()))
    cmd = [sys.executable, "-B", str(TEST_APPS_SCRIPT), str(bin_dir), *test_names]
    if dry_run:
        print(f"[dry-run:smoke] {shlex.join(cmd)}")
        return {"passed": True, "returncode": 0, "cmd": cmd, "tests": test_names}
    proc = subprocess.run(cmd, cwd=REPO_ROOT, capture_output=True, text=True, timeout=300)
    return {
        "passed": proc.returncode == 0,
        "returncode": proc.returncode,
        "cmd": cmd,
        "tests": test_names,
        "stdout": proc.stdout.strip(),
        "stderr": proc.stderr.strip(),
    }


def run_corpus_verify(data_dir: Path, out_dir: Path, apps: list[str], *, dry_run: bool) -> dict[str, Any]:
    results: dict[str, Any] = {}
    all_passed = True
    for app in apps:
        cmd = [
            sys.executable,
            "-B",
            str(CORPUS_SCRIPT),
            "verify",
            str(data_dir),
            str(out_dir),
            "--only",
            app,
        ]
        if dry_run:
            print(f"[dry-run:verify:{app}] {shlex.join(cmd)}")
            results[app] = {"passed": True, "output": "dry-run"}
            continue
        proc = subprocess.run(cmd, cwd=REPO_ROOT, capture_output=True, text=True, timeout=600)
        ok = proc.returncode == 0
        if not ok:
            all_passed = False
        results[app] = {
            "passed": ok,
            "returncode": proc.returncode,
            "output": proc.stdout.strip(),
            "stderr": proc.stderr.strip(),
        }
    return {"passed": all_passed, "apps": results}


def run_diff_qr(out_llvm: Path, out_stage1: Path, *, dry_run: bool) -> dict[str, Any]:
    cmd = ["diff", "-qr", str(out_llvm), str(out_stage1)]
    if dry_run:
        print(f"[dry-run:diff] {shlex.join(cmd)}")
        return {"bit_exact": True, "returncode": 0, "differences": [], "file_details": []}

    proc = subprocess.run(cmd, cwd=REPO_ROOT, capture_output=True, text=True, timeout=300)
    diff_lines = [ln for ln in proc.stdout.splitlines() if ln.strip()]
    file_details: list[dict[str, Any]] = []

    if proc.returncode != 0:
        llvm_files = sorted(p.relative_to(out_llvm) for p in out_llvm.rglob("*") if p.is_file())
        stage1_files = sorted(p.relative_to(out_stage1) for p in out_stage1.rglob("*") if p.is_file())
        all_rel = sorted(set(llvm_files) | set(stage1_files))
        for rel in all_rel:
            p_a = out_llvm / rel
            p_b = out_stage1 / rel
            if not p_a.exists():
                file_details.append({"file": str(rel), "status": "missing_in_baseline"})
            elif not p_b.exists():
                file_details.append({"file": str(rel), "status": "missing_in_candidate"})
            else:
                b_a = p_a.read_bytes()
                b_b = p_b.read_bytes()
                if b_a != b_b:
                    first_diff = next(
                        (idx for idx, (x, y) in enumerate(zip(b_a, b_b)) if x != y),
                        min(len(b_a), len(b_b)),
                    )
                    file_details.append(
                        {
                            "file": str(rel),
                            "status": "bytes_differ",
                            "baseline_bytes": len(b_a),
                            "candidate_bytes": len(b_b),
                            "first_diff_offset": first_diff,
                            "baseline_sha256": hashlib.sha256(b_a).hexdigest(),
                            "candidate_sha256": hashlib.sha256(b_b).hexdigest(),
                        }
                    )

    return {
        "bit_exact": proc.returncode == 0,
        "returncode": proc.returncode,
        "differences": diff_lines,
        "stderr": proc.stderr.strip(),
        "file_details": file_details,
    }


# ---------------------------------------------------------------------------
# Mode 1: Clean-Cache Compile-Time Benchmark (`compile-debug` / `compile-opt`)
# ---------------------------------------------------------------------------


def run_compile_track(
    *,
    track_name: str,
    apps: list[str],
    baseline: Path,
    candidate: Path,
    baseline_flags: list[str],
    candidate_flags: list[str],
    args: argparse.Namespace,
) -> dict[str, Any]:
    track_dir = args.work_dir / f"compile_{track_name}"
    per_app: dict[str, Any] = {}
    ratios: list[float] = []
    all_ok = True

    for app in apps:
        base_samples: list[float] = []
        base_outer: list[float] = []
        base_rss: list[float] = []
        cand_samples: list[float] = []
        cand_outer: list[float] = []
        cand_rss: list[float] = []
        app_errors: list[str] = []

        total_rounds = args.warmup + args.runs
        for rnd in range(total_rounds):
            is_warmup = rnd < args.warmup
            order = ("baseline", "candidate") if (rnd % 2 == 0) else ("candidate", "baseline")
            for side in order:
                cache_dir = track_dir / "cache" / app / f"{side}_r{rnd}"
                out_bin = track_dir / "bin" / side / f"{app}_r{rnd}"
                if cache_dir.exists() and not args.dry_run:
                    shutil.rmtree(cache_dir)
                if out_bin.exists() and not args.dry_run:
                    out_bin.unlink()

                luna_bin = baseline if side == "baseline" else candidate
                flags = baseline_flags if side == "baseline" else candidate_flags
                inv = run_luna_safe_build(
                    luna_bin=luna_bin,
                    app=app,
                    out_bin=out_bin,
                    cache_dir=cache_dir,
                    sysroot=args.sysroot,
                    extra_flags=flags,
                    jobs=args.jobs,
                    timeout_s=args.timeout,
                    max_rss_mib=args.max_rss_mib,
                    min_avail_mib=args.min_avail_mib,
                    kill_avail_mib=args.kill_avail_mib,
                    dry_run=args.dry_run,
                )
                if cache_dir.exists() and not args.dry_run:
                    shutil.rmtree(cache_dir, ignore_errors=True)
                if out_bin.exists() and not args.dry_run:
                    out_bin.unlink(missing_ok=True)
                if inv.returncode != 0:
                    all_ok = False
                    app_errors.append(f"{side} r{rnd} exit={inv.returncode}: {inv.stderr_tail}")
                    continue
                if not is_warmup:
                    if side == "baseline":
                        base_samples.append(inv.luna_elapsed_ms)
                        base_outer.append(inv.outer_wall_ms)
                        base_rss.append(inv.peak_rss_mib)
                    else:
                        cand_samples.append(inv.luna_elapsed_ms)
                        cand_outer.append(inv.outer_wall_ms)
                        cand_rss.append(inv.peak_rss_mib)

        b_stats = summarize_samples(base_samples)
        c_stats = summarize_samples(cand_samples)
        ratio = speedup_ratio(b_stats.median_ms, c_stats.median_ms)
        if ratio is not None:
            ratios.append(ratio)

        per_app[app] = {
            "baseline_median_ms": b_stats.median_ms,
            "baseline_outer_median_ms": summarize_samples(base_outer).median_ms,
            "baseline_samples_ms": b_stats.samples_ms,
            "baseline_peak_rss_mib": max(base_rss) if base_rss else 0.0,
            "candidate_median_ms": c_stats.median_ms,
            "candidate_outer_median_ms": summarize_samples(cand_outer).median_ms,
            "candidate_samples_ms": c_stats.samples_ms,
            "candidate_peak_rss_mib": max(cand_rss) if cand_rss else 0.0,
            "speedup_x": round(ratio, 3) if ratio is not None else None,
            "errors": app_errors,
            "passed": len(app_errors) == 0,
        }

    gm = geomean(ratios)
    return {
        "track": track_name,
        "baseline": str(baseline),
        "baseline_flags": baseline_flags,
        "candidate": str(candidate),
        "candidate_flags": candidate_flags,
        "runs": args.runs,
        "warmup": args.warmup,
        "passed": all_ok,
        "geomean_speedup_x": round(gm, 3) if gm is not None else None,
        "apps": per_app,
    }


def mode_compile_debug(apps: list[str], args: argparse.Namespace) -> dict[str, Any]:
    debug_res = run_compile_track(
        track_name="debug",
        apps=apps,
        baseline=args.baseline,
        candidate=args.candidate,
        baseline_flags=shlex.split(args.baseline_debug_flags),
        candidate_flags=shlex.split(args.candidate_debug_flags),
        args=args,
    )
    out: dict[str, Any] = {"debug": debug_res, "passed": debug_res["passed"]}
    if args.include_opt_compile:
        opt_res = run_compile_track(
            track_name="opt",
            apps=apps,
            baseline=args.baseline,
            candidate=args.candidate,
            baseline_flags=shlex.split(args.baseline_opt_flags),
            candidate_flags=shlex.split(args.candidate_opt_flags),
            args=args,
        )
        out["opt"] = opt_res
        out["passed"] = bool(debug_res["passed"] and opt_res["passed"])
    return out


# ---------------------------------------------------------------------------
# Mode 2: Runtime + Equivalence + Zero-Deps Benchmark (`runtime-opt`)
# ---------------------------------------------------------------------------


def mode_runtime_opt(apps: list[str], args: argparse.Namespace) -> dict[str, Any]:
    work = args.work_dir
    data_dir = work / "data"
    bin_llvm = work / "bin_llvm"
    bin_stage1 = work / "bin_stage1"
    out_llvm = work / "out_llvm"
    out_stage1 = work / "out_stage1"
    cache_llvm = work / "cache_opt_llvm"
    cache_stage1 = work / "cache_opt_stage1"

    # 1. Prepare corpus snapshot ONCE outside timing
    config = ensure_corpus_data(data_dir, args.size, args.seed, dry_run=args.dry_run)

    # 2. Build baseline & candidate optimized binaries (outside runtime timing)
    if not args.dry_run:
        for d in (out_llvm, out_stage1, cache_llvm, cache_stage1):
            if d.exists():
                shutil.rmtree(d)
        for d in (bin_llvm, bin_stage1, out_llvm, out_stage1):
            d.mkdir(parents=True, exist_ok=True)
        for app in apps:
            (bin_llvm / app).unlink(missing_ok=True)
            (bin_stage1 / app).unlink(missing_ok=True)

    base_opt_flags = shlex.split(args.baseline_opt_flags)
    cand_opt_flags = shlex.split(args.candidate_opt_flags)
    builds: dict[str, dict[str, Any]] = {"baseline": {}, "candidate": {}}
    audits: dict[str, dict[str, Any]] = {"baseline": {}, "candidate": {}}
    build_ok = True

    for app in apps:
        b_inv = run_luna_safe_build(
            luna_bin=args.baseline,
            app=app,
            out_bin=bin_llvm / app,
            cache_dir=cache_llvm,
            sysroot=args.sysroot,
            extra_flags=base_opt_flags,
            jobs=args.jobs,
            timeout_s=args.timeout,
            max_rss_mib=args.max_rss_mib,
            min_avail_mib=args.min_avail_mib,
            kill_avail_mib=args.kill_avail_mib,
            dry_run=args.dry_run,
        )
        c_inv = run_luna_safe_build(
            luna_bin=args.candidate,
            app=app,
            out_bin=bin_stage1 / app,
            cache_dir=cache_stage1,
            sysroot=args.sysroot,
            extra_flags=cand_opt_flags,
            jobs=args.jobs,
            timeout_s=args.timeout,
            max_rss_mib=args.max_rss_mib,
            min_avail_mib=args.min_avail_mib,
            kill_avail_mib=args.kill_avail_mib,
            dry_run=args.dry_run,
        )
        builds["baseline"][app] = asdict(b_inv)
        builds["candidate"][app] = asdict(c_inv)
        if b_inv.returncode != 0 or c_inv.returncode != 0:
            build_ok = False
        if not args.dry_run:
            if b_inv.returncode == 0:
                audits["baseline"][app] = asdict(audit_elf_binary(bin_llvm / app, pure_flurry=False))
            if c_inv.returncode == 0:
                audits["candidate"][app] = asdict(
                    audit_elf_binary(
                        bin_stage1 / app,
                        pure_flurry=not args.allow_libc,
                        declared_deps=APP_DECLARED_DYN_DEPS.get(app),
                    )
                )

    if not build_ok:
        return {
            "passed": False,
            "stage_failed": "build",
            "config": config,
            "builds": builds,
            "elf_audits": audits,
        }

    # 3. Smoke tests on both binary sets (`demos/test_apps.py`)
    smoke: dict[str, Any] = {}
    if not args.skip_smoke:
        smoke["baseline"] = run_smoke_tests(bin_llvm, apps, dry_run=args.dry_run)
        smoke["candidate"] = run_smoke_tests(bin_stage1, apps, dry_run=args.dry_run)
    else:
        smoke["skipped"] = True

    # 4. Direct per-app runtime timing (exact `demos/corpus.py` argv, warmup + interleaved A/B)
    llvm_cmds = demos_corpus.commands(config, out_llvm.resolve())
    stage1_cmds = demos_corpus.commands(config, out_stage1.resolve())

    runtime_per_app: dict[str, Any] = {}
    ratios: list[float] = []
    peak_pct: float | None = None
    peak_app: str | None = None
    runtime_ok = True

    for app in apps:
        cmd_llvm = [str((bin_llvm / app).resolve()), *[str(a) for a in llvm_cmds[app]]]
        cmd_stage1 = [str((bin_stage1 / app).resolve()), *[str(a) for a in stage1_cmds[app]]]

        if args.dry_run:
            print(f"[dry-run:run:baseline:{app}] (cwd={data_dir}) {shlex.join(cmd_llvm)}")
            print(f"[dry-run:run:candidate:{app}] (cwd={data_dir}) {shlex.join(cmd_stage1)}")
            runtime_per_app[app] = {
                "baseline_median_ms": 0.0,
                "candidate_median_ms": 0.0,
                "speedup_x": None,
                "speedup_pct": None,
                "passed": True,
            }
            continue

        base_samples: list[float] = []
        base_rss: list[float] = []
        cand_samples: list[float] = []
        cand_rss: list[float] = []
        run_errors: list[str] = []

        total_rounds = args.warmup + args.runs
        for rnd in range(total_rounds):
            is_warmup = rnd < args.warmup
            order = ("baseline", "candidate") if (rnd % 2 == 0) else ("candidate", "baseline")
            for side in order:
                if side == "baseline":
                    clean_app_outputs(out_llvm, app)
                    rc, wall_ms, rss_mib, err = run_timed_binary(
                        cmd_llvm, cwd=data_dir, timeout_s=args.timeout, taskset=args.taskset
                    )
                    if rc != 0:
                        runtime_ok = False
                        run_errors.append(f"baseline r{rnd} exit={rc}: {err.strip()}")
                    elif not is_warmup:
                        base_samples.append(wall_ms)
                        base_rss.append(rss_mib)
                else:
                    clean_app_outputs(out_stage1, app)
                    rc, wall_ms, rss_mib, err = run_timed_binary(
                        cmd_stage1, cwd=data_dir, timeout_s=args.timeout, taskset=args.taskset
                    )
                    if rc != 0:
                        runtime_ok = False
                        run_errors.append(f"candidate r{rnd} exit={rc}: {err.strip()}")
                    elif not is_warmup:
                        cand_samples.append(wall_ms)
                        cand_rss.append(rss_mib)

        b_stats = summarize_samples(base_samples)
        c_stats = summarize_samples(cand_samples)
        ratio = speedup_ratio(b_stats.median_ms, c_stats.median_ms)
        pct = speedup_pct(b_stats.median_ms, c_stats.median_ms)
        if ratio is not None:
            ratios.append(ratio)
        if pct is not None and (peak_pct is None or pct > peak_pct):
            peak_pct = pct
            peak_app = app

        perf_info: dict[str, Any] = {}
        if args.perf_stat and not run_errors:
            with tempfile.TemporaryDirectory(prefix=f"flurry-perf-{app}-") as perf_tmp:
                perf_out_b = Path(perf_tmp) / "baseline"
                perf_out_c = Path(perf_tmp) / "candidate"
                perf_out_b.mkdir(parents=True, exist_ok=True)
                perf_out_c.mkdir(parents=True, exist_ok=True)
                perf_cmd_llvm = [
                    str((bin_llvm / app).resolve()),
                    *[str(a) for a in demos_corpus.commands(config, perf_out_b)[app]],
                ]
                perf_cmd_stage1 = [
                    str((bin_stage1 / app).resolve()),
                    *[str(a) for a in demos_corpus.commands(config, perf_out_c)[app]],
                ]
                perf_info["baseline"] = collect_perf_stat(
                    perf_cmd_llvm, cwd=data_dir, timeout_s=args.timeout, taskset=args.taskset
                )
                perf_info["candidate"] = collect_perf_stat(
                    perf_cmd_stage1, cwd=data_dir, timeout_s=args.timeout, taskset=args.taskset
                )

        runtime_per_app[app] = {
            "baseline_median_ms": b_stats.median_ms,
            "baseline_iqr_ms": b_stats.iqr_ms,
            "baseline_samples_ms": b_stats.samples_ms,
            "baseline_peak_rss_mib": max(base_rss) if base_rss else 0.0,
            "candidate_median_ms": c_stats.median_ms,
            "candidate_iqr_ms": c_stats.iqr_ms,
            "candidate_samples_ms": c_stats.samples_ms,
            "candidate_peak_rss_mib": max(cand_rss) if cand_rss else 0.0,
            "speedup_x": round(ratio, 4) if ratio is not None else None,
            "speedup_pct": round(pct, 2) if pct is not None else None,
            "perf_stat": perf_info if args.perf_stat else None,
            "errors": run_errors,
            "passed": len(run_errors) == 0,
        }

    # 5. Independent verification (`demos/corpus.py verify`) & bit-exact `diff -qr`
    verify_baseline = run_corpus_verify(data_dir, out_llvm, apps, dry_run=args.dry_run)
    verify_candidate = run_corpus_verify(data_dir, out_stage1, apps, dry_run=args.dry_run)
    diff_report = run_diff_qr(out_llvm, out_stage1, dry_run=args.dry_run)

    gm_ratio = geomean(ratios)
    gm_pct = ((gm_ratio - 1.0) * 100.0) if gm_ratio is not None else None

    cand_audits_ok = all(a.get("passed", False) for a in audits["candidate"].values()) if not args.dry_run else True
    smoke_ok = (
        True
        if args.skip_smoke
        else (smoke["baseline"]["passed"] and smoke["candidate"]["passed"])
    )
    overall_passed = bool(
        build_ok
        and smoke_ok
        and runtime_ok
        and verify_baseline["passed"]
        and verify_candidate["passed"]
        and diff_report["bit_exact"]
        and cand_audits_ok
    )

    return {
        "passed": overall_passed,
        "config": config,
        "runs": args.runs,
        "warmup": args.warmup,
        "builds": builds,
        "elf_audits": audits,
        "candidate_zero_deps_passed": cand_audits_ok,
        "smoke_tests": smoke,
        "runtime": runtime_per_app,
        "geomean_speedup_x": round(gm_ratio, 4) if gm_ratio is not None else None,
        "geomean_speedup_pct": round(gm_pct, 2) if gm_pct is not None else None,
        "peak_speedup_pct": round(peak_pct, 2) if peak_pct is not None else None,
        "peak_app": peak_app,
        "verify": {"baseline": verify_baseline, "candidate": verify_candidate},
        "diff_qr": diff_report,
    }


# ---------------------------------------------------------------------------
# Markdown Summary Printer
# ---------------------------------------------------------------------------


def _fmt_ms(val: float | None) -> str:
    return "-" if val is None else f"{val:.2f}"


def _fmt_pct(val: float | None) -> str:
    if val is None:
        return "-"
    sign = "+" if val >= 0.0 else ""
    return f"{sign}{val:.2f}%"


def _fmt_x(val: float | None) -> str:
    return "-" if val is None else f"{val:.2f}x"


def print_compile_markdown(track: dict[str, Any]) -> None:
    print(f"\n### Compile-Time Benchmark (`{track['track']}` — clean cache, median of {track['runs']} runs)\n")
    print(
        "| App | Baseline (ms) | Baseline RSS (MiB) | Candidate (ms) | Candidate RSS (MiB) | Speedup |"
    )
    print("| --- | ---: | ---: | ---: | ---: | ---: |")
    for app, row in track["apps"].items():
        print(
            f"| `{app}` | {_fmt_ms(row['baseline_median_ms'])} | {row['baseline_peak_rss_mib']:.0f} "
            f"| {_fmt_ms(row['candidate_median_ms'])} | {row['candidate_peak_rss_mib']:.0f} "
            f"| **{_fmt_x(row['speedup_x'])}** |"
        )
    print(
        f"| **Geomean** | - | - | - | - | **{_fmt_x(track.get('geomean_speedup_x'))}** |"
    )


def print_runtime_markdown(rt: dict[str, Any], perf_enabled: bool) -> None:
    cfg = rt.get("config", {})
    print(
        f"\n### Runtime Benchmark (`size={cfg.get('size')}`, `seed={cfg.get('seed')}`, "
        f"median of {rt.get('runs')} runs, warmup={rt.get('warmup')})\n"
    )
    if "runtime" not in rt:
        print(f"Runtime benchmark aborted at stage: `{rt.get('stage_failed')}`.")
        return

    header = "| App | LLVM -O3 (ms) | Stage-1 max-opt (ms) | Speedup (%) | Verify | Bit-Exact | Zero-Deps |"
    sep = "| --- | ---: | ---: | ---: | :---: | :---: | :---: |"
    if perf_enabled:
        header += " LLVM IPC | Stage-1 IPC | Branch Misses (LLVM / S1) |"
        sep += " ---: | ---: | ---: |"
    print(header)
    print(sep)

    diff_files = {d["file"] for d in rt.get("diff_qr", {}).get("file_details", [])}
    for app, row in rt["runtime"].items():
        v_b = rt["verify"]["baseline"]["apps"].get(app, {}).get("passed", False)
        v_c = rt["verify"]["candidate"]["apps"].get(app, {}).get("passed", False)
        v_str = "PASS" if (v_b and v_c) else "FAIL"
        app_diff_hit = any(
            any(Path(df).match(pat) for pat in APP_OUTPUT_PREFIXES.get(app, ()))
            for df in diff_files
        )
        eq_str = "PASS" if (rt["diff_qr"]["bit_exact"] or not app_diff_hit) else "DIFF"
        cand_audit = rt["elf_audits"].get("candidate", {}).get(app, {})
        zd_ok = cand_audit.get("passed", True)
        zd_class = cand_audit.get("classification", "pure-static")
        if not zd_ok:
            zd_str = "FAIL"
        elif zd_class == "app-dynlink":
            zd_str = "PASS (app-dynlink)"
        else:
            zd_str = "PASS"

        line = (
            f"| `{app}` | {_fmt_ms(row['baseline_median_ms'])} "
            f"| {_fmt_ms(row['candidate_median_ms'])} "
            f"| **{_fmt_pct(row['speedup_pct'])}** | {v_str} | {eq_str} | {zd_str} |"
        )
        if perf_enabled:
            ps = row.get("perf_stat") or {}
            b_ps = ps.get("baseline") or {}
            c_ps = ps.get("candidate") or {}
            b_ipc = f"{b_ps['ipc']:.2f}" if isinstance(b_ps.get("ipc"), float) else "-"
            c_ipc = f"{c_ps['ipc']:.2f}" if isinstance(c_ps.get("ipc"), float) else "-"
            b_bm = b_ps.get("branch-misses", "-")
            c_bm = c_ps.get("branch-misses", "-")
            line += f" {b_ipc} | {c_ipc} | {b_bm} / {c_bm} |"
        print(line)

    print(
        f"| **Geomean** | - | - | **{_fmt_pct(rt.get('geomean_speedup_pct'))}** "
        f"| {'PASS' if (rt['verify']['baseline']['passed'] and rt['verify']['candidate']['passed']) else 'FAIL'} "
        f"| {'PASS' if rt['diff_qr']['bit_exact'] else 'DIFF'} "
        f"| {'PASS' if rt.get('candidate_zero_deps_passed') else 'FAIL'} |"
        + (" - | - | - |" if perf_enabled else "")
    )
    if rt.get("peak_app") is not None:
        print(
            f"\n- **Peak speedup**: `{rt['peak_app']}` ({_fmt_pct(rt.get('peak_speedup_pct'))})"
        )
    print(
        f"- **Geometric-mean comprehensive speedup**: {_fmt_pct(rt.get('geomean_speedup_pct'))} "
        f"({_fmt_x(rt.get('geomean_speedup_x'))})"
    )
    app_dynlink_notes: list[str] = []
    for app, audit in rt.get("elf_audits", {}).get("candidate", {}).items():
        if audit.get("passed") and audit.get("classification") == "app-dynlink":
            needed = ", ".join(audit.get("needed_libs", [])) or "none"
            undefs = ", ".join(audit.get("undef_symbols", [])) or "none"
            declared = ", ".join(audit.get("declared_app_deps", [])) or "none"
            reason = audit.get("declared_app_deps_reason", "")
            app_dynlink_notes.append(
                f"  - `{app}`: ELF `NEEDED=[{needed}]` (`UND=[{undefs}]`, zero `libLLVM`/CRT/TLS) "
                f"for declared app-level dynamic libs `[{declared}]` ({reason})."
            )
    if app_dynlink_notes:
        print("- **Zero-Deps app-level dynamic-link classification**:")
        for note in app_dynlink_notes:
            print(note)
    if not rt["diff_qr"]["bit_exact"]:
        print("\n#### Bit-for-Bit `diff -qr` Discrepancies (NON-EMPTY!)\n")
        for line in rt["diff_qr"].get("differences", []):
            print(f"- {line}")
        for det in rt["diff_qr"].get("file_details", []):
            print(f"- `{det['file']}`: {det}")


# ---------------------------------------------------------------------------
# CLI Parsing & Entry Point
# ---------------------------------------------------------------------------


def parse_apps(raw: str, parser: argparse.ArgumentParser) -> list[str]:
    apps = [a.strip() for a in raw.split(",") if a.strip()]
    if not apps:
        parser.error("--apps must list at least one demo application")
    unknown = [a for a in apps if a not in ALL_APPS]
    if unknown:
        parser.error(f"unknown app(s) in --apps: {unknown}; valid choices: {list(ALL_APPS)}")
    dedup: list[str] = []
    for a in apps:
        if a not in dedup:
            dedup.append(a)
    return dedup


def build_arg_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        description="Reproducible realistic-application compiler benchmark harness for Flurry `demos/`.",
        formatter_class=argparse.ArgumentDefaultsHelpFormatter,
    )
    p.add_argument(
        "--mode",
        choices=("compile-debug", "compile-opt", "runtime-opt", "all"),
        default="all",
        help="Benchmark mode to execute",
    )
    p.add_argument(
        "--size",
        choices=tuple(demos_corpus.SIZES.keys()),
        default="small",
        help="Corpus dataset size (`demos/corpus.py prepare --size`)",
    )
    p.add_argument("--seed", type=int, default=42, help="Deterministic corpus RNG seed")
    p.add_argument(
        "--apps",
        type=str,
        default=",".join(ALL_APPS),
        help="Comma-separated list of demo apps to benchmark",
    )
    p.add_argument(
        "--baseline",
        type=Path,
        default=REPO_ROOT / "target" / "release" / "luna",
        help="Path to baseline compiler binary (Stage-0 LLVM)",
    )
    p.add_argument(
        "--candidate",
        type=Path,
        default=Path("/tmp/luna-stage1"),
        help="Path to candidate compiler binary (Stage-1 native)",
    )
    p.add_argument(
        "--sysroot",
        type=Path,
        default=REPO_ROOT / "library",
        help="Path to Flurry sysroot library directory",
    )
    p.add_argument("--runs", type=int, default=3, help="Number of timed runs per app")
    p.add_argument("--warmup", type=int, default=1, help="Number of unrecorded warmup runs per app")
    p.add_argument(
        "--perf-stat",
        action="store_true",
        help="Collect `perf stat` counters (`cycles`, `instructions`, `IPC`, `branch-misses`)",
    )
    p.add_argument(
        "--json-out",
        type=Path,
        default=None,
        help="Write full structured JSON report to this path",
    )
    p.add_argument(
        "--work-dir",
        type=Path,
        default=Path("/tmp/flurry-demos-bench"),
        help="Working directory for corpus data, built binaries, caches, and outputs",
    )
    p.add_argument(
        "--include-opt-compile",
        action="store_true",
        help="In `--mode compile-debug`, also benchmark optimized compile speed",
    )
    p.add_argument("--jobs", "-j", type=int, default=1, help="Max compiler `-j` passed to `luna_safe.py`")
    p.add_argument("--timeout", type=int, default=600, help="Per-command timeout in seconds")
    p.add_argument("--max-rss-mib", type=int, default=6144, help="Hard RSS cap forwarded to `luna_safe.py`")
    p.add_argument(
        "--min-avail-mib",
        type=int,
        default=6144,
        help="Host MemAvailable preflight floor forwarded to `luna_safe.py`",
    )
    p.add_argument(
        "--kill-avail-mib",
        type=int,
        default=4096,
        help="Host MemAvailable SIGKILL floor forwarded to `luna_safe.py`",
    )
    p.add_argument(
        "--baseline-debug-flags",
        type=str,
        default="--opt-level 0",
        help="Extra flags for baseline debug compile benchmark",
    )
    p.add_argument(
        "--candidate-debug-flags",
        type=str,
        default="--backend=tpde --opt-level 0",
        help="Extra flags for candidate debug (TPDE) compile benchmark",
    )
    p.add_argument(
        "--baseline-opt-flags",
        type=str,
        default="--opt-level 3 --target-cpu native",
        help="Extra flags for baseline optimized build",
    )
    p.add_argument(
        "--candidate-opt-flags",
        type=str,
        default="--backend=max-opt --opt-level 3 --target-cpu native",
        help="Extra flags for candidate optimized build",
    )
    p.add_argument("--taskset", type=str, default=None, help="Optional CPU core affinity list (e.g. '0')")
    p.add_argument(
        "--allow-libc",
        action="store_true",
        help="Allow `libc`/`PT_INTERP` in candidate `readelf` zero-deps audit",
    )
    p.add_argument(
        "--skip-smoke",
        action="store_true",
        help="Skip `demos/test_apps.py` black-box smoke check in `runtime-opt`",
    )
    p.add_argument(
        "--dry-run",
        action="store_true",
        help="Print planned commands without invoking compilers or demo binaries",
    )
    return p


def main(argv: list[str] | None = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)
    if args.runs < 1:
        parser.error("--runs must be >= 1")
    if args.warmup < 0:
        parser.error("--warmup must be >= 0")

    apps = parse_apps(args.apps, parser)
    if args.taskset and shutil.which("taskset") is None:
        parser.error("--taskset was requested, but `taskset` was not found in PATH")
    if not args.dry_run:
        for label, path in (("baseline", args.baseline), ("candidate", args.candidate)):
            if not path.exists():
                print(f"error: {label} compiler not found: {path}", file=sys.stderr)
                return 2
        args.work_dir.mkdir(parents=True, exist_ok=True)

    report: dict[str, Any] = {
        "schema": "flurry.demos.bench_compilers.v1",
        "mode": args.mode,
        "apps": apps,
        "size": args.size,
        "seed": args.seed,
        "baseline": str(args.baseline),
        "candidate": str(args.candidate),
        "sysroot": str(args.sysroot),
        "work_dir": str(args.work_dir),
        "host": collect_host_info(),
        "dry_run": args.dry_run,
    }

    overall_passed = True

    if args.mode in ("compile-debug", "all"):
        cd = mode_compile_debug(apps, args)
        report["compile_debug"] = cd
        overall_passed = overall_passed and bool(cd["passed"])
        print_compile_markdown(cd["debug"])
        if "opt" in cd:
            print_compile_markdown(cd["opt"])

    if args.mode == "compile-opt":
        co = run_compile_track(
            track_name="opt",
            apps=apps,
            baseline=args.baseline,
            candidate=args.candidate,
            baseline_flags=shlex.split(args.baseline_opt_flags),
            candidate_flags=shlex.split(args.candidate_opt_flags),
            args=args,
        )
        report["compile_opt"] = co
        overall_passed = overall_passed and bool(co["passed"])
        print_compile_markdown(co)

    if args.mode in ("runtime-opt", "all"):
        rt = mode_runtime_opt(apps, args)
        report["runtime_opt"] = rt
        overall_passed = overall_passed and bool(rt["passed"])
        print_runtime_markdown(rt, perf_enabled=args.perf_stat)

    report["passed"] = overall_passed

    if args.json_out is not None:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        args.json_out.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"\nWrote JSON report to `{args.json_out}`")

    return 0 if overall_passed else 1


if __name__ == "__main__":
    raise SystemExit(main())
