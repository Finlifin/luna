#!/usr/bin/env python3
"""Phase 1 Native Compilation Stack Benchmark, Differential-Testing & Acceptance Harness.

Implements the reproducible verification and benchmarking protocol specified in:
- `docs/proposal/0013-pipeline-projection-and-native-compilation-stack.md` (§十)
- `compiler-neo/docs/design/04-hydrate-linker-and-flurry-rt.md` (§六)

Modes:
  --mode debug-speed           Compare Stage-1 TPDE (-O0) vs LLVM -O0 compile+hydrate
                               wall clock (gate >= 20.0x) + single-fn hot-patch (< 5 ms).
  --mode max-opt-perf          Compare Stage-1 max-opt (-O3 --native-target) vs LLVM -O3
                               across all 6 workloads using interleaved A/B runs, exact
                               checksum verification, median/IQR/95% CI, peak >= +20% and
                               geomean >= +5% gates.
  --mode streaming-rss         Verify Path 2 == Path 3 bit-for-bit SHA-256 ELF identity,
                               threads=1 == threads=N determinism, and bounded peak RSS
                               via `os.wait4` (`ru_maxrss <= budget * 1.15`).
  --mode zero-deps             Audit ELF headers/symbols/relocations via `readelf`/`ldd`
                               for 0 `libLLVM`, 0 `libc`/`PT_INTERP` (pure-Flurry),
                               0 `crt*.o`, and 0 Flurry/rt ELF TLS (`STT_TLS`/`TPOFF`).
  --mode diff-oracle           Verify 100% exit-code & checksum parity across `TPDE`,
                               `max-opt`, and `backend_llvm` on all 6 workloads.
  --mode bootstrap-fixed-point Verify Stage-0 -> Stage-1 (0 libLLVM) -> Stage-2 -> Stage-3
                               with `sha256(Stage-2) == sha256(Stage-3)`.
  --mode all / all-gates       Run `diff-oracle`, `zero-deps`, `debug-speed`,
                               `max-opt-perf`, and `streaming-rss` in sequence and emit
                               a unified Phase-1 acceptance gates summary table.
  --mode self-test / --self-test
                               Run offline unit tests of stats, RSS capture, watchdog,
                               ELF parser, checksum parser, Stage-1 CLI alignment, and
                               `compile_scale_gen.py` (ZERO builds).
"""

from __future__ import annotations

import argparse
from contextlib import contextmanager
from dataclasses import asdict, dataclass, field
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import random
import re
import resource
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

HERE = Path(__file__).resolve().parent
WORKLOADS_DIR = HERE / "workloads"
REPO_ROOT = HERE.parents[2]
sys.path.insert(0, str(REPO_ROOT / "development"))
from luna_slots import luna_slot  # noqa: E402

sys.path.insert(0, str(HERE))
import compare_artifacts  # noqa: E402

sys.path.insert(0, str(WORKLOADS_DIR))
import compile_scale_gen  # noqa: E402

ALL_WORKLOADS: tuple[str, ...] = (
    "utf8_validate",
    "json_scan",
    "bitvec_automata",
    "simd_memops",
    "osdc_coro",
    "graph_csr",
)

CHECKSUM_RE = re.compile(
    r"^bench=(?P<name>[a-z0-9_]+)\s+(?:iters|funcs)=(?P<iters>\d+)\s+checksum=(?P<checksum>\d+)\s*$",
    re.MULTILINE,
)

# Acceptance gates (Proposal 0013 §一, §十; Spec 04 §六)
GATE_DEBUG_SPEEDUP = 20.0
GATE_HOTPATCH_MS = 5.0
GATE_MAXOPT_PEAK_PCT = 20.0
GATE_MAXOPT_GEOMEAN_PCT = 5.0
GATE_RSS_TOLERANCE = 1.15

# Anti-OOM defaults aligned with AGENTS.md §6 and development/luna_safe.py
DEFAULT_JOBS = 1
DEFAULT_MAX_JOBS = 2
DEFAULT_MIN_RAM_MIB = 6144
DEFAULT_MAX_RSS_MIB = 6144
DEFAULT_KILL_AVAIL_MIB = 4096
WATCHDOG_POLL_S = 0.05
FLPATCH_MAGIC = b"LFLP"


@dataclass
class RunResult:
    cmd: list[str]
    returncode: int
    stdout: str
    stderr: str
    wall_ms: float
    max_rss_mib: float


@dataclass
class StatsSummary:
    samples_ms: list[float]
    median_ms: float
    min_ms: float
    max_ms: float
    iqr_ms: float
    ci95_low_ms: float
    ci95_high_ms: float


@dataclass
class ElfAuditReport:
    binary: str
    sha256: str
    size_bytes: int
    pure_flurry: bool
    needed_libs: list[str] = field(default_factory=list)
    has_interp: bool = False
    has_libllvm: bool = False
    has_libc: bool = False
    crt_symbols: list[str] = field(default_factory=list)
    tls_symbols: list[str] = field(default_factory=list)
    tpoff_relocs: list[str] = field(default_factory=list)
    passed: bool = False
    violations: list[str] = field(default_factory=list)


# ---------------------------------------------------------------------------
# System / Anti-OOM / Utility Helpers
# ---------------------------------------------------------------------------


def read_mem_available_mib() -> float | None:
    meminfo = Path("/proc/meminfo")
    if not meminfo.exists():
        return None
    for line in meminfo.read_text(encoding="utf-8", errors="ignore").splitlines():
        if line.startswith("MemAvailable:"):
            parts = line.split()
            if len(parts) >= 2:
                return int(parts[1]) / 1024.0
    return None


def check_ram_preflight(min_ram_mib: int, dry_run: bool) -> dict[str, Any]:
    avail = read_mem_available_mib()
    info: dict[str, Any] = {
        "mem_available_mib": round(avail, 1) if avail is not None else None,
        "min_ram_mib": min_ram_mib,
    }
    if not dry_run and avail is not None and avail < float(min_ram_mib):
        raise RuntimeError(
            f"Anti-OOM preflight failed: MemAvailable={avail:.1f} MiB < required {min_ram_mib} MiB"
        )
    return info


def collect_host_info() -> dict[str, Any]:
    cpu_model = platform.processor() or "unknown"
    flags: list[str] = []
    cpuinfo = Path("/proc/cpuinfo")
    if cpuinfo.exists():
        for line in cpuinfo.read_text(encoding="utf-8", errors="ignore").splitlines():
            if line.startswith("model name") and ":" in line:
                cpu_model = line.split(":", 1)[1].strip()
            elif line.startswith("flags") and ":" in line:
                raw_flags = set(line.split(":", 1)[1].strip().split())
                interesting = [
                    "sse2",
                    "ssse3",
                    "sse4_2",
                    "avx2",
                    "avx512f",
                    "avx512bw",
                    "bmi1",
                    "bmi2",
                    "pclmulqdq",
                    "popcnt",
                ]
                flags = [f for f in interesting if f in raw_flags]
                break
    return {
        "os": platform.platform(),
        "arch": platform.machine(),
        "cpu_model": cpu_model,
        "cpu_count": os.cpu_count(),
        "isa_flags": flags,
    }


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while True:
            chunk = f.read(1 << 20)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def parse_checksum(stdout: str, expected_name: str | None = None) -> tuple[str, int, str]:
    matches = list(CHECKSUM_RE.finditer(stdout))
    if len(matches) != 1:
        raise ValueError(f"expected one canonical checksum line in stdout: {stdout!r}")
    match = matches[0]
    name = match.group("name")
    iters = int(match.group("iters"))
    checksum = match.group("checksum")
    if expected_name is not None and name != expected_name:
        raise ValueError(f"checksum workload mismatch: expected {expected_name!r}, got {name!r}")
    if iters == 0:
        raise ValueError(f"zero work reported by {name}")
    return name, iters, checksum


def consistent_output(
    name: str, stdout: str, previous: tuple[str, int, str] | None,
) -> tuple[str, int, str]:
    current = parse_checksum(stdout, name)
    if previous is not None and previous != current:
        raise RuntimeError(f"workload output changed: {previous!r} != {current!r}")
    return current


def read_tree_rss_mib(root_pid: int) -> float:
    """Return total VmRSS (MiB) across `root_pid` and all live descendant processes via /proc."""
    children: dict[int, list[int]] = {}
    rss_kb: dict[int, int] = {}
    try:
        entries = os.listdir("/proc")
    except OSError:
        return 0.0
    for name in entries:
        if not name.isdigit():
            continue
        pid = int(name)
        try:
            with open(f"/proc/{pid}/status", "r", encoding="utf-8") as handle:
                ppid = 0
                rss = 0
                for line in handle:
                    if line.startswith("PPid:"):
                        ppid = int(line.split(":", 1)[1].strip())
                    elif line.startswith("VmRSS:"):
                        rss = int(line.split()[1])
                children.setdefault(ppid, []).append(pid)
                rss_kb[pid] = rss
        except OSError:
            continue
    total_kb = 0
    stack = [root_pid]
    visited: set[int] = set()
    while stack:
        pid = stack.pop()
        if pid in visited:
            continue
        visited.add(pid)
        if pid in rss_kb:
            total_kb += rss_kb[pid]
            stack.extend(children.get(pid, ()))
    return total_kb / 1024.0


def run_with_rusage(
    cmd: list[str],
    *,
    cwd: Path | None = None,
    timeout_s: float = 600.0,
    taskset: str | None = None,
    env: dict[str, str] | None = None,
    max_rss_mib: int | None = None,
    kill_avail_mib: int | None = None,
) -> RunResult:
    """Execute a subprocess in its own process group and capture exact per-child wall time & Peak RSS.

    Uses blocking `os.wait4(proc.pid, 0)` for zero polling quantization error on wall-clock timing,
    paired with an optional background watchdog thread that samples process-tree `/proc/<pid>/status`
    `VmRSS` and `/proc/meminfo` `MemAvailable` every 0.05s and sends `SIGKILL` to the entire process
    group if memory or timeout limits are breached.
    """
    full_cmd = list(cmd)
    if taskset:
        if shutil.which("taskset") is None:
            raise RuntimeError(f"--taskset {taskset!r} requested, but `taskset` is not in PATH")
        full_cmd = ["taskset", "-c", taskset, *full_cmd]

    # Capture stdout/stderr via temporary files so blocking `os.wait4` never deadlocks on full pipes
    # and incurs zero polling sleep quantization error (critical for < 5 ms hot-patch measurements).
    with tempfile.TemporaryFile() as out_f, tempfile.TemporaryFile() as err_f:
        timed_out = threading.Event()
        stop_watch = threading.Event()
        kill_reason: list[str] = []
        peak_tree_rss: list[float] = [0.0]

        t0 = time.perf_counter_ns()
        proc = subprocess.Popen(
            full_cmd,
            cwd=str(cwd) if cwd else None,
            stdout=out_f,
            stderr=err_f,
            env=env,
            start_new_session=True,
        )

        def _kill_group(reason: str | None = None) -> None:
            if reason is not None and not kill_reason:
                kill_reason.append(reason)
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except OSError:
                try:
                    proc.kill()
                except ProcessLookupError:
                    pass

        def _timeout_watchdog() -> None:
            timed_out.set()
            _kill_group(f"timeout {timeout_s:.1f}s exceeded")

        def _mem_watchdog() -> None:
            while not stop_watch.wait(WATCHDOG_POLL_S):
                rss = read_tree_rss_mib(proc.pid)
                if rss > peak_tree_rss[0]:
                    peak_tree_rss[0] = rss
                if max_rss_mib is not None and rss > float(max_rss_mib):
                    _kill_group(f"process-tree RSS {rss:.1f} MiB exceeded cap {max_rss_mib} MiB")
                    return
                if kill_avail_mib is not None:
                    avail = read_mem_available_mib()
                    if avail is not None and avail < float(kill_avail_mib):
                        _kill_group(f"host MemAvailable {avail:.1f} MiB dropped below {kill_avail_mib} MiB")
                        return

        timer = threading.Timer(float(timeout_s), _timeout_watchdog)
        timer.daemon = True
        timer.start()

        mem_thread: threading.Thread | None = None
        if max_rss_mib is not None or kill_avail_mib is not None:
            mem_thread = threading.Thread(target=_mem_watchdog, daemon=True)
            mem_thread.start()

        try:
            _, status, ru = os.wait4(proc.pid, 0)
            t1 = time.perf_counter_ns()
        finally:
            stop_watch.set()
            timer.cancel()
            if mem_thread is not None:
                mem_thread.join(timeout=1.0)

        # Reap return code cleanly into Popen state
        if os.WIFEXITED(status):
            rc = os.WEXITSTATUS(status)
        elif os.WIFSIGNALED(status):
            rc = -os.WTERMSIG(status)
        else:
            rc = 1
        proc.returncode = rc

        out_f.seek(0)
        err_f.seek(0)
        stdout_s = out_f.read().decode("utf-8", errors="replace")
        stderr_s = err_f.read().decode("utf-8", errors="replace")

        if timed_out.is_set():
            raise subprocess.TimeoutExpired(
                full_cmd,
                timeout_s,
                output=stdout_s,
                stderr=stderr_s,
            )
        if kill_reason:
            raise MemoryError(
                f"Anti-OOM watchdog killed process group ({kill_reason[0]}): {shlex.join(full_cmd)}"
            )

    # On Linux `ru_maxrss` is in KiB; on macOS it is in bytes.
    raw_rss = ru.ru_maxrss if ru is not None else 0
    ru_rss_mib = (raw_rss / 1024.0) if sys.platform.startswith("linux") else (raw_rss / (1024.0 * 1024.0))
    rss_mib = max(ru_rss_mib, peak_tree_rss[0])
    # A process may allocate and exit between polls. Reject that sample
    # before running another build, even on a successful child exit.
    if max_rss_mib is not None and rss_mib > max_rss_mib:
        raise MemoryError(
            f"peak RSS {rss_mib:.1f} MiB exceeded cap {max_rss_mib} MiB: {shlex.join(full_cmd)}"
        )
    return RunResult(
        cmd=full_cmd,
        returncode=rc,
        stdout=stdout_s,
        stderr=stderr_s,
        wall_ms=(t1 - t0) / 1_000_000.0,
        max_rss_mib=round(rss_mib, 2),
    )


def collect_perf_stat(cfg: HarnessConfig, cmd: list[str]) -> dict[str, Any]:
    if shutil.which("perf") is None:
        return {"available": False}
    events = "instructions,cycles,L1-icache-load-misses,branch-misses"
    perf_cmd = ["perf", "stat", "-x", ",", "-e", events, "--", *cmd]
    with guarded_runs(cfg) as run:
        res = run(perf_cmd, taskset=cfg.taskset)
    counters: dict[str, Any] = {"available": True, "returncode": res.returncode}
    for line in res.stderr.splitlines():
        cols = [c.strip() for c in line.split(",")]
        if len(cols) >= 3 and cols[2]:
            val_str = cols[0]
            try:
                counters[cols[2]] = int(val_str)
            except ValueError:
                counters[cols[2]] = val_str
    return counters


# ---------------------------------------------------------------------------
# Statistics Engine (Median, IQR, Deterministic 95% Bootstrap CI, Geomean)
# ---------------------------------------------------------------------------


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


def summarize_samples(samples_ms: list[float], bootstrap_iters: int = 1000, seed: int = 42) -> StatsSummary:
    if not samples_ms:
        raise ValueError("samples_ms must be non-empty")
    s = sorted(samples_ms)
    med = statistics.median(s)
    q1 = _percentile(s, 0.25)
    q3 = _percentile(s, 0.75)

    rng = random.Random(seed)
    n = len(s)
    boot_meds: list[float] = []
    for _ in range(bootstrap_iters):
        resample = [s[rng.randrange(n)] for _ in range(n)]
        boot_meds.append(statistics.median(resample))
    boot_meds.sort()
    ci_lo = _percentile(boot_meds, 0.025)
    ci_hi = _percentile(boot_meds, 0.975)

    return StatsSummary(
        samples_ms=[round(x, 4) for x in samples_ms],
        median_ms=round(med, 4),
        min_ms=round(s[0], 4),
        max_ms=round(s[-1], 4),
        iqr_ms=round(q3 - q1, 4),
        ci95_low_ms=round(ci_lo, 4),
        ci95_high_ms=round(ci_hi, 4),
    )


def geomean(ratios: list[float]) -> float:
    if not ratios:
        raise ValueError("ratios must be non-empty")
    if any(r <= 0.0 for r in ratios):
        raise ValueError("all ratios must be positive")
    return math.exp(sum(math.log(r) for r in ratios) / len(ratios))


# ---------------------------------------------------------------------------
# ELF Zero-Deps & Zero-TLS Static Auditor
# ---------------------------------------------------------------------------


def parse_readelf_audit(
    *,
    binary_path: str,
    sha256: str,
    size_bytes: int,
    pure_flurry: bool,
    dynamic_out: str,
    phdr_out: str,
    symtab_out: str,
    reloc_out: str,
) -> ElfAuditReport:
    report = ElfAuditReport(
        binary=binary_path,
        sha256=sha256,
        size_bytes=size_bytes,
        pure_flurry=pure_flurry,
    )

    for line in dynamic_out.splitlines():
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
    for line in symtab_out.splitlines():
        parts = line.split()
        if len(parts) < 8:
            continue
        sym_type = parts[3]
        # `readelf -sW` places version annotations after the symbol name, e.g.
        # `__libc_start_main@GLIBC_2.34 (2)`, so inspect `parts[7:]` rather than `parts[-1]`.
        sym_tail = " ".join(parts[7:])
        sym_name = parts[7]
        if sym_type == "TLS":
            report.tls_symbols.append(sym_name)
        for marker in crt_markers:
            if marker in sym_tail and sym_name not in report.crt_symbols:
                report.crt_symbols.append(sym_name)

    for line in reloc_out.splitlines():
        if "TPOFF" in line or "DTPMOD" in line or "DTPOFF" in line:
            report.tpoff_relocs.append(line.strip())

    violations: list[str] = []
    if report.has_libllvm:
        violations.append(f"forbidden libLLVM dependency in NEEDED: {report.needed_libs}")
    if pure_flurry:
        if report.has_libc or report.needed_libs:
            violations.append(f"pure-Flurry binary has external NEEDED libs: {report.needed_libs}")
        if report.has_interp:
            violations.append("pure-Flurry binary has PT_INTERP dynamic loader segment")
        if report.crt_symbols:
            violations.append(f"pure-Flurry binary contains external CRT symbols: {report.crt_symbols}")
    if report.tls_symbols:
        violations.append(f"forbidden ELF STT_TLS symbols found: {report.tls_symbols}")
    if report.tpoff_relocs:
        violations.append(f"forbidden ELF TLS relocations (TPOFF/DTPOFF) found: {len(report.tpoff_relocs)}")

    report.violations = violations
    report.passed = len(violations) == 0
    return report


def audit_elf_binary(binary: Path, pure_flurry: bool = True, timeout_s: int = 60) -> ElfAuditReport:
    if not binary.exists():
        raise FileNotFoundError(f"ELF binary not found: {binary}")
    if shutil.which("readelf") is None:
        raise RuntimeError("`readelf` not found in PATH; required for --mode zero-deps")

    dyn = run_with_rusage(["readelf", "-dW", str(binary)], timeout_s=timeout_s).stdout
    phdr = run_with_rusage(["readelf", "-lW", str(binary)], timeout_s=timeout_s).stdout
    syms = run_with_rusage(["readelf", "-sW", str(binary)], timeout_s=timeout_s).stdout
    relocs = run_with_rusage(["readelf", "-rW", str(binary)], timeout_s=timeout_s).stdout
    return parse_readelf_audit(
        binary_path=str(binary),
        sha256=sha256_file(binary),
        size_bytes=binary.stat().st_size,
        pure_flurry=pure_flurry,
        dynamic_out=dyn,
        phdr_out=phdr,
        symtab_out=syms,
        reloc_out=relocs,
    )


# ---------------------------------------------------------------------------
# Compiler Invocation Builder
# ---------------------------------------------------------------------------


@dataclass
class HarnessConfig:
    native_luna: Path
    llvm_luna: Path
    sysroot: Path
    work_dir: Path
    jobs: int
    timeout_s: int
    min_ram_mib: int
    max_rss_mib: int
    kill_avail_mib: int
    runs: int
    warmups: int
    taskset: str | None
    perf_stat: bool
    workloads: list[str]
    scale_funcs: int
    budget_mib: int
    rodata_bytes: int
    native_tpde_flags: list[str]
    native_maxopt_flags: list[str]
    llvm_debug_flags: list[str]
    llvm_opt_flags: list[str]
    dry_run: bool


def strip_hydrate_flags(flags: list[str]) -> list[str]:
    """Remove any existing `--hydrate-*` flags before appending mode-specific Stage-1 hydrator flags.

    Stage-1 `semantic_args.fl` rejects combining `--hydrate-streaming` with `--hydrate-mode=parallel`
    or `--hydrate-mode=hotpatch`, so normalizing before mode override avoids CLI conflicts.
    """
    out: list[str] = []
    i = 0
    while i < len(flags):
        tok = flags[i]
        if tok in ("--hydrate-mode", "--hydrate-mem-budget"):
            i += 2
            continue
        if (
            tok.startswith("--hydrate-mode=")
            or tok.startswith("--hydrate-mem-budget=")
            or tok == "--hydrate-streaming"
        ):
            i += 1
            continue
        out.append(tok)
        i += 1
    return out


def build_cmd(
    luna_bin: Path,
    target_path: Path,
    out_bin: Path,
    cache_dir: Path,
    sysroot: Path,
    jobs: int,
    extra_flags: list[str],
) -> list[str]:
    return [
        str(luna_bin),
        "build",
        str(target_path),
        "--sysroot",
        str(sysroot),
        *([] if "--no-cache" in extra_flags else ["--cache-dir", str(cache_dir)]),
        "-j",
        str(jobs),
        "-o",
        str(out_bin),
        *extra_flags,
    ]


def ensure_binary_exists(path: Path, label: str, dry_run: bool) -> None:
    if not dry_run and not path.exists():
        raise FileNotFoundError(
            f"{label} compiler binary not found at {path} (pass --{label}-luna or set env)"
        )


@contextmanager
def guarded_runs(cfg: HarnessConfig):
    """Reserve one shared slot for a build or a series of paired measurements."""
    def run(cmd: list[str], **kwargs: Any) -> RunResult:
        check_ram_preflight(cfg.min_ram_mib, dry_run=False)
        return run_with_rusage(
            cmd,
            timeout_s=cfg.timeout_s,
            max_rss_mib=cfg.max_rss_mib,
            kill_avail_mib=cfg.kill_avail_mib,
            **kwargs,
        )

    with luna_slot():
        yield run


def compile_or_dry(
    cmd: list[str],
    *,
    cfg: HarnessConfig,
    label: str,
    timings: bool = False,
) -> RunResult:
    if cfg.dry_run:
        print(f"[dry-run:{label}] {shlex.join(cmd)}")
        return RunResult(cmd=cmd, returncode=0, stdout="", stderr="", wall_ms=0.0, max_rss_mib=0.0)
    with guarded_runs(cfg) as run:
        res = run(cmd, env={**os.environ, "LUNA_TIMINGS": "1"} if timings else None)
    if res.returncode != 0:
        raise RuntimeError(
            f"{label} failed (rc={res.returncode}): {shlex.join(cmd)}\n"
            f"stdout:\n{res.stdout}\nstderr:\n{res.stderr}"
        )
    return res


# ---------------------------------------------------------------------------
# Benchmark & Verification Modes
# ---------------------------------------------------------------------------


def mode_diff_oracle(cfg: HarnessConfig) -> dict[str, Any]:
    """Verify exact exit-code & checksum parity across TPDE, max-opt, and LLVM oracle."""
    ensure_binary_exists(cfg.native_luna, "native", cfg.dry_run)
    ensure_binary_exists(cfg.llvm_luna, "llvm", cfg.dry_run)

    out_root = cfg.work_dir / "diff_oracle"
    out_root.mkdir(parents=True, exist_ok=True)
    results: dict[str, Any] = {}
    all_ok = True

    backends = [
        ("tpde", cfg.native_luna, cfg.native_tpde_flags),
        ("max_opt", cfg.native_luna, cfg.native_maxopt_flags),
        ("llvm_oracle", cfg.llvm_luna, cfg.llvm_opt_flags),
    ]

    for w in cfg.workloads:
        src = WORKLOADS_DIR / f"{w}.fl"
        if not src.exists():
            raise FileNotFoundError(f"missing workload source: {src}")
        checksums: dict[str, str] = {}
        iterations: dict[str, int] = {}
        compile_ms: dict[str, float] = {}
        for bname, compiler, flags in backends:
            bin_path = out_root / f"{w}.{bname}"
            cache_dir = out_root / f"cache_{bname}"
            cmd = build_cmd(compiler, src, bin_path, cache_dir, cfg.sysroot, cfg.jobs, flags)
            cres = compile_or_dry(cmd, cfg=cfg, label=f"build:{w}:{bname}")
            compile_ms[bname] = round(cres.wall_ms, 2)
            if cfg.dry_run:
                checksums[bname] = "<dry-run>"
                continue
            with guarded_runs(cfg) as run:
                rres = run([str(bin_path)], taskset=cfg.taskset)
            if rres.returncode != 0:
                all_ok = False
                checksums[bname] = f"EXIT_{rres.returncode}"
            else:
                _, iterations[bname], checksums[bname] = parse_checksum(rres.stdout, expected_name=w)

        matched = cfg.dry_run or (
            len(iterations) == len(backends)
            and len(set(iterations.values())) == 1 and len(set(checksums.values())) == 1
        )
        if not matched:
            all_ok = False
        results[w] = {
            "passed": matched,
            "checksums": checksums,
            "iterations": iterations,
            "compile_ms": compile_ms,
        }

    return {"mode": "diff-oracle", "passed": all_ok, "workloads": results}


def backend_phase_ms(stderr: str, *, llvm: bool) -> float | None:
    """Sum disjoint phase rows only. Missing or duplicate telemetry is unknown."""
    names = ("fcu.codegen_and_link_total",) if llvm else (
        "flow-lower", "flow-inline+opt", "codegen", "codegen-rt+cert", "hydrate",
    )
    total = 0.0
    for name in names:
        rows = re.findall(rf"(?m)^[ \t]*{re.escape(name)}[ \t]+([0-9]+(?:\.[0-9]+)?) ms\b", stderr)
        if len(rows) != 1:
            return None
        total += float(rows[0])
    return round(total, 2)


def debug_gate_passes(
    speedup: float, hot_ms: float, cold_match: bool, hot_match: bool, index_ok: bool,
) -> bool:
    return (
        cold_match and hot_match and index_ok
        and speedup >= GATE_DEBUG_SPEEDUP and hot_ms < GATE_HOTPATCH_MS
    )


def mode_debug_speed(cfg: HarnessConfig) -> dict[str, Any]:
    """Measure cold compile+hydrate throughput (TPDE vs LLVM -O0) + single-fn hot-patch."""
    ensure_binary_exists(cfg.native_luna, "native", cfg.dry_run)
    ensure_binary_exists(cfg.llvm_luna, "llvm", cfg.dry_run)

    out_root = cfg.work_dir / "debug_speed"
    proj_dir = out_root / f"scale_{cfg.scale_funcs}"
    compile_scale_gen.generate_project(
        out_dir=proj_dir,
        functions=cfg.scale_funcs,
        clean=True,
    )

    tpde_cache = out_root / "cache_tpde"
    llvm_cache = out_root / "cache_llvm"
    for d in (tpde_cache, llvm_cache):
        if d.exists():
            shutil.rmtree(d)

    tpde_bin = out_root / "scale.tpde"
    tpde_hp_bin = out_root / "scale.tpde.hotpatch"
    llvm_bin = out_root / "scale.llvm"

    tpde_cold_flags = [*strip_hydrate_flags(cfg.native_tpde_flags), "--hydrate-mode=parallel"]
    tpde_hp_flags = [*strip_hydrate_flags(cfg.native_tpde_flags), "--hydrate-mode=hotpatch"]

    tpde_cmd = build_cmd(
        cfg.native_luna, proj_dir, tpde_bin, tpde_cache, cfg.sysroot, cfg.jobs, tpde_cold_flags
    )
    tpde_hp_cmd = build_cmd(
        cfg.native_luna, proj_dir, tpde_hp_bin, tpde_cache, cfg.sysroot, cfg.jobs, tpde_hp_flags
    )
    llvm_cmd = build_cmd(
        cfg.llvm_luna, proj_dir, llvm_bin, llvm_cache, cfg.sysroot, cfg.jobs, cfg.llvm_debug_flags
    )

    tpde_cold = compile_or_dry(tpde_cmd, cfg=cfg, label="tpde-cold", timings=True)
    llvm_cold = compile_or_dry(llvm_cmd, cfg=cfg, label="llvm-cold", timings=True)

    # Verify both produced identical checksums
    checksum_match = True
    if not cfg.dry_run:
        with guarded_runs(cfg) as run:
            r_tpde = run([str(tpde_bin)])
            r_llvm = run([str(llvm_bin)])
        c1 = parse_checksum(r_tpde.stdout, expected_name="compile_scale")
        c2 = parse_checksum(r_llvm.stdout, expected_name="compile_scale")
        checksum_match = (
            r_tpde.returncode == 0 and r_llvm.returncode == 0
            and c1 == c2 and c1[1] == cfg.scale_funcs
        )

    # Incremental single-function hot-patch (Wild Path 1 + canonical `.flpatch` "LFLP" index)
    compile_or_dry(tpde_hp_cmd, cfg=cfg, label="tpde-hotpatch-init")
    compile_scale_gen.touch_single_function(proj_dir, 0)
    tpde_hot = compile_or_dry(tpde_hp_cmd, cfg=cfg, label="tpde-hotpatch")

    flpatch_path = Path(f"{tpde_hp_bin}.flpatch")
    flpatch_ok = cfg.dry_run or (
        flpatch_path.exists() and flpatch_path.read_bytes().startswith(FLPATCH_MAGIC)
    )

    speedup = (llvm_cold.wall_ms / tpde_cold.wall_ms) if tpde_cold.wall_ms > 0.0 else 0.0
    # Rebuild the edited source with the oracle outside the timed patch.
    # A valid index by itself cannot detect a stale executable.
    hot_match = True
    if not cfg.dry_run:
        compile_or_dry(llvm_cmd, cfg=cfg, label="llvm-edited-oracle")
        with guarded_runs(cfg) as run:
            patched = run([str(tpde_hp_bin)])
            oracle = run([str(llvm_bin)])
        edited = parse_checksum(oracle.stdout, "compile_scale")
        hot_match = (
            patched.returncode == 0 and oracle.returncode == 0
            and parse_checksum(patched.stdout, "compile_scale") == edited
            and edited[1] == cfg.scale_funcs and edited[2] != c2[2]
        )

    # Keep process-wall and instrumented backend numbers separate. The
    # phase sum excludes any uninstrumented intervals between passes.
    tpde_ms = backend_phase_ms(tpde_cold.stderr, llvm=False)
    llvm_ms = backend_phase_ms(llvm_cold.stderr, llvm=True)
    phase_ratio = round(llvm_ms / tpde_ms, 3) if tpde_ms and llvm_ms else None
    passed = cfg.dry_run or debug_gate_passes(
        speedup, tpde_hot.wall_ms, checksum_match, hot_match, flpatch_ok,
    )

    return {
        "mode": "debug-speed",
        "scale_funcs": cfg.scale_funcs,
        "tpde_cold_ms": round(tpde_cold.wall_ms, 2),
        "tpde_cold_max_rss_mib": tpde_cold.max_rss_mib,
        "llvm_cold_ms": round(llvm_cold.wall_ms, 2),
        "llvm_cold_max_rss_mib": llvm_cold.max_rss_mib,
        "cold_speedup_x": round(speedup, 2),
        "gate_speedup_x": GATE_DEBUG_SPEEDUP,
        "tpde_cold_backend_phases_ms": tpde_ms,
        "llvm_cold_codegen_link_ms": llvm_ms,
        "backend_phase_speedup_x": phase_ratio,
        "hotpatch_checksum_match": hot_match,
        "tpde_hotpatch_ms": round(tpde_hot.wall_ms, 2),
        "gate_hotpatch_ms": GATE_HOTPATCH_MS,
        "flpatch_index_valid": flpatch_ok,
        "checksum_match": checksum_match,
        "passed": passed,
    }


def mode_max_opt_perf(cfg: HarnessConfig) -> dict[str, Any]:
    """Interleaved A/B runtime benchmark of max-opt vs LLVM -O3 --native-target."""
    ensure_binary_exists(cfg.native_luna, "native", cfg.dry_run)
    ensure_binary_exists(cfg.llvm_luna, "llvm", cfg.dry_run)

    out_root = cfg.work_dir / "max_opt_perf"
    out_root.mkdir(parents=True, exist_ok=True)

    workload_reports: dict[str, Any] = {}
    ratios: list[float] = []

    for w in cfg.workloads:
        src = WORKLOADS_DIR / f"{w}.fl"
        if not src.exists():
            raise FileNotFoundError(f"missing workload source: {src}")

        native_bin = out_root / f"{w}.maxopt"
        llvm_bin = out_root / f"{w}.llvm_o3"
        compile_or_dry(
            build_cmd(
                cfg.native_luna,
                src,
                native_bin,
                out_root / "cache_maxopt",
                cfg.sysroot,
                cfg.jobs,
                cfg.native_maxopt_flags,
            ),
            cfg=cfg,
            label=f"maxopt:{w}",
        )
        compile_or_dry(
            build_cmd(
                cfg.llvm_luna,
                src,
                llvm_bin,
                out_root / "cache_llvm_o3",
                cfg.sysroot,
                cfg.jobs,
                cfg.llvm_opt_flags,
            ),
            cfg=cfg,
            label=f"llvm-o3:{w}",
        )

        if cfg.dry_run:
            workload_reports[w] = {"dry_run": True}
            continue

        with guarded_runs(cfg) as run:
            # Warmups + checksum lock
            expected: tuple[str, int, str] | None = None
            for _ in range(cfg.warmups):
                rn = run([str(native_bin)], taskset=cfg.taskset)
                rl = run([str(llvm_bin)], taskset=cfg.taskset)
                if rn.returncode != 0 or rl.returncode != 0:
                    raise RuntimeError(f"warmup non-zero exit for {w}: native={rn.returncode}, llvm={rl.returncode}")
                expected = consistent_output(w, rn.stdout, expected)
                expected = consistent_output(w, rl.stdout, expected)

            # Interleaved A/B timed rounds to cancel CPU thermal / turbo drift
            native_samples: list[float] = []
            llvm_samples: list[float] = []
            for r in range(cfg.runs):
                order = ("native", "llvm") if (r % 2 == 0) else ("llvm", "native")
                for side in order:
                    target_bin = native_bin if side == "native" else llvm_bin
                    res = run([str(target_bin)], taskset=cfg.taskset)
                    if res.returncode != 0:
                        raise RuntimeError(f"timed run failed ({w}/{side}): rc={res.returncode}")
                    # The first timed run establishes the reference with --warmups 0.
                    expected = consistent_output(w, res.stdout, expected)
                    if side == "native":
                        native_samples.append(res.wall_ms)
                    else:
                        llvm_samples.append(res.wall_ms)

        if expected is None or not native_samples or not llvm_samples:
            raise ValueError("expected at least one timed pair")
        n_stats = summarize_samples(native_samples)
        l_stats = summarize_samples(llvm_samples)
        ratio = l_stats.median_ms / n_stats.median_ms if n_stats.median_ms > 0.0 else 0.0
        speedup_pct = (ratio - 1.0) * 100.0
        ratios.append(ratio)

        entry: dict[str, Any] = {
            "iterations": expected[1],
            "checksum": expected[2],
            "native_max_opt": asdict(n_stats),
            "llvm_o3": asdict(l_stats),
            "speedup_ratio": round(ratio, 4),
            "speedup_pct": round(speedup_pct, 2),
        }
        if cfg.perf_stat:
            entry["perf_native"] = collect_perf_stat(cfg, [str(native_bin)])
            entry["perf_llvm"] = collect_perf_stat(cfg, [str(llvm_bin)])
        workload_reports[w] = entry

    if cfg.dry_run:
        return {"mode": "max-opt-perf", "passed": True, "dry_run": True, "workloads": workload_reports}

    gm_ratio = geomean(ratios)
    gm_pct = (gm_ratio - 1.0) * 100.0
    peak_pct = max((r - 1.0) * 100.0 for r in ratios)
    all_checksums_ok = bool(workload_reports) and len(workload_reports) == len(cfg.workloads)
    passed = all_checksums_ok and peak_pct >= GATE_MAXOPT_PEAK_PCT and gm_pct >= GATE_MAXOPT_GEOMEAN_PCT

    return {
        "mode": "max-opt-perf",
        "passed": passed,
        "all_checksums_match": all_checksums_ok,
        "geomean_speedup_pct": round(gm_pct, 2),
        "peak_speedup_pct": round(peak_pct, 2),
        "gate_geomean_pct": GATE_MAXOPT_GEOMEAN_PCT,
        "gate_peak_pct": GATE_MAXOPT_PEAK_PCT,
        "workloads": workload_reports,
    }


def mode_streaming_rss(cfg: HarnessConfig) -> dict[str, Any]:
    """Verify Path 2 == Path 3 SHA-256 identity, threads=1 == threads=N, and RSS <= budget*1.15."""
    ensure_binary_exists(cfg.native_luna, "native", cfg.dry_run)

    out_root = cfg.work_dir / "streaming_rss"
    proj_dir = out_root / f"scale_{cfg.scale_funcs}_ro{cfg.rodata_bytes}"
    compile_scale_gen.generate_project(
        out_dir=proj_dir,
        functions=cfg.scale_funcs,
        rodata_bytes=cfg.rodata_bytes,
        clean=True,
    )

    bin_p2_j1 = out_root / "out.path2.j1"
    bin_p2_jn = out_root / "out.path2.jn"
    bin_p3_jn = out_root / "out.path3.stream"

    base_maxopt = strip_hydrate_flags(cfg.native_maxopt_flags)
    p2_flags = [*base_maxopt, "--hydrate-mode=parallel"]
    p3_flags = [
        *base_maxopt,
        "--hydrate-mode=streaming",
        f"--hydrate-mem-budget={cfg.budget_mib}MiB",
    ]
    jn_jobs = max(2, cfg.jobs)

    r_p2_j1 = compile_or_dry(
        build_cmd(cfg.native_luna, proj_dir, bin_p2_j1, out_root / "cache_p2_j1", cfg.sysroot, 1, p2_flags),
        cfg=cfg,
        label="path2-j1",
    )
    r_p2_jn = compile_or_dry(
        build_cmd(cfg.native_luna, proj_dir, bin_p2_jn, out_root / "cache_p2_jn", cfg.sysroot, jn_jobs, p2_flags),
        cfg=cfg,
        label="path2-jn",
    )
    r_p3_jn = compile_or_dry(
        build_cmd(cfg.native_luna, proj_dir, bin_p3_jn, out_root / "cache_p3_jn", cfg.sysroot, jn_jobs, p3_flags),
        cfg=cfg,
        label="path3-stream",
    )

    if cfg.dry_run:
        return {"mode": "streaming-rss", "passed": True, "dry_run": True}

    h_p2_j1 = sha256_file(bin_p2_j1)
    h_p2_jn = sha256_file(bin_p2_jn)
    h_p3_jn = sha256_file(bin_p3_jn)

    rss_limit_mib = cfg.budget_mib * GATE_RSS_TOLERANCE
    det_threads = h_p2_j1 == h_p2_jn
    det_paths = h_p2_jn == h_p3_jn
    rss_ok = r_p3_jn.max_rss_mib <= rss_limit_mib

    return {
        "mode": "streaming-rss",
        "scale_funcs": cfg.scale_funcs,
        "rodata_bytes_per_fn": cfg.rodata_bytes,
        "budget_mib": cfg.budget_mib,
        "rss_limit_mib": round(rss_limit_mib, 2),
        "path2_j1_sha256": h_p2_j1,
        "path2_jn_sha256": h_p2_jn,
        "path3_stream_sha256": h_p3_jn,
        "path2_jn_max_rss_mib": r_p2_jn.max_rss_mib,
        "path3_stream_max_rss_mib": r_p3_jn.max_rss_mib,
        "threads_deterministic": det_threads,
        "path2_equals_path3": det_paths,
        "rss_within_budget": rss_ok,
        "passed": det_threads and det_paths and rss_ok,
    }


def mode_zero_deps(cfg: HarnessConfig, explicit_binaries: list[Path], allow_libc: bool) -> dict[str, Any]:
    """Verify 0 libLLVM, 0 libc/crt (for pure-Flurry), and 0 ELF TLS symbols/relocs."""
    targets: list[tuple[Path, bool]] = []
    if explicit_binaries:
        for b in explicit_binaries:
            targets.append((b, not allow_libc))
    else:
        ensure_binary_exists(cfg.native_luna, "native", cfg.dry_run)
        out_root = cfg.work_dir / "zero_deps"
        out_root.mkdir(parents=True, exist_ok=True)
        for w in cfg.workloads:
            bin_path = out_root / f"{w}.native"
            compile_or_dry(
                build_cmd(
                    cfg.native_luna,
                    WORKLOADS_DIR / f"{w}.fl",
                    bin_path,
                    out_root / "cache",
                    cfg.sysroot,
                    cfg.jobs,
                    cfg.native_maxopt_flags,
                ),
                cfg=cfg,
                label=f"zero-deps-build:{w}",
            )
            targets.append((bin_path, not allow_libc))

    if cfg.dry_run:
        return {"mode": "zero-deps", "passed": True, "dry_run": True, "targets": [str(p) for p, _ in targets]}

    reports: list[dict[str, Any]] = []
    all_ok = True
    for bin_path, pure in targets:
        rep = audit_elf_binary(bin_path, pure_flurry=pure, timeout_s=cfg.timeout_s)
        if not rep.passed:
            all_ok = False
        reports.append(asdict(rep))

    return {"mode": "zero-deps", "passed": all_ok, "reports": reports}


def mode_bootstrap_fixed_point(cfg: HarnessConfig) -> dict[str, Any]:
    """Verify Stage-0 -> Stage-1 (0 libLLVM) -> Stage-2 -> Stage-3 bit-exact fixed point."""
    ensure_binary_exists(cfg.llvm_luna, "llvm", cfg.dry_run)
    neo_luna = REPO_ROOT / "compiler-neo" / "luna"
    if any(flag in ("--no-cache", "--cache-dir") or flag.startswith("--cache-dir=")
           for flag in cfg.native_maxopt_flags):
        raise ValueError("fixed-point builds require separate, runner-managed caches")
    # A second invocation must never inherit an object from the previous run.
    base = cfg.work_dir / "bootstrap_fixed_point"
    base.mkdir(parents=True, exist_ok=True)
    out_root = Path(tempfile.mkdtemp(prefix="run-", dir=base))

    s1 = out_root / "stage1_luna"
    s2 = out_root / "stage2_luna"
    s3 = out_root / "stage3_luna"

    r1 = compile_or_dry(
        build_cmd(cfg.llvm_luna, neo_luna, s1, out_root / "cache_s1", cfg.sysroot, cfg.jobs, cfg.llvm_opt_flags),
        cfg=cfg,
        label="stage0->stage1",
    )
    r2 = compile_or_dry(
        build_cmd(s1, neo_luna, s2, out_root / "cache_s2", cfg.sysroot, cfg.jobs, cfg.native_maxopt_flags),
        cfg=cfg,
        label="stage1->stage2",
    )
    r3 = compile_or_dry(
        build_cmd(s2, neo_luna, s3, out_root / "cache_s3", cfg.sysroot, cfg.jobs, cfg.native_maxopt_flags),
        cfg=cfg,
        label="stage2->stage3",
    )

    if cfg.dry_run:
        return {"mode": "bootstrap-fixed-point", "passed": True, "dry_run": True}

    s1_audit = audit_elf_binary(s1, pure_flurry=False, timeout_s=cfg.timeout_s)
    s2_audit = audit_elf_binary(s2, pure_flurry=True, timeout_s=cfg.timeout_s)
    h2 = sha256_file(s2)
    h3 = sha256_file(s3)
    binary, caches, counts = compare_artifacts.compare(
        s2, s3, out_root / "cache_s2", out_root / "cache_s3", out_root / "comparison"
    )
    fixed_point = binary and caches and h2 == h3
    passed = fixed_point and (not s1_audit.has_libllvm) and s2_audit.passed

    return {
        "mode": "bootstrap-fixed-point",
        "stage1_build_ms": round(r1.wall_ms, 2),
        "stage2_build_ms": round(r2.wall_ms, 2),
        "stage3_build_ms": round(r3.wall_ms, 2),
        "stage2_sha256": h2,
        "stage3_sha256": h3,
        "artifact_root": str(out_root),
        "binary_equal": binary,
        "manifests_equal": caches,
        "artifact_counts": counts,
        "fixed_point_equal": fixed_point,
        "stage1_no_libllvm": not s1_audit.has_libllvm,
        "stage2_zero_deps": asdict(s2_audit),
        "passed": passed,
    }


def summarize_all_gates(
    *,
    diff_res: dict[str, Any],
    zero_res: dict[str, Any],
    debug_res: dict[str, Any],
    maxopt_res: dict[str, Any],
    stream_res: dict[str, Any],
) -> dict[str, Any]:
    """Assemble the canonical Proposal 0013 Phase-1 hard-gate scoreboard."""
    dry = bool(
        diff_res.get("dry_run")
        or zero_res.get("dry_run")
        or maxopt_res.get("dry_run")
        or stream_res.get("dry_run")
    )
    gates: dict[str, dict[str, Any]] = {
        "diff_oracle_parity": {
            "passed": bool(diff_res.get("passed", False)),
            "target": "100% exit-code & checksum parity (TPDE == max-opt == LLVM)",
        },
        "zero_deps_and_zero_tls": {
            "passed": bool(zero_res.get("passed", False)),
            "target": "0 libLLVM, 0 libc/PT_INTERP/crt*.o (pure-Flurry), 0 STT_TLS/TPOFF",
        },
        "debug_speedup_20x": {
            "passed": bool(debug_res.get("passed", False)),
            "measured_x": debug_res.get("cold_speedup_x", 0.0),
            "target_x": GATE_DEBUG_SPEEDUP,
            "backend_phase_speedup_x": debug_res.get("backend_phase_speedup_x"),
            "hotpatch_ms": debug_res.get("tpde_hotpatch_ms", 0.0),
            "hotpatch_checksum_match": debug_res.get("hotpatch_checksum_match", False),
            "flpatch_index_valid": debug_res.get("flpatch_index_valid", False),
        },
        "max_opt_geomean_5pct": {
            "passed": dry or (float(maxopt_res.get("geomean_speedup_pct", -100.0)) >= GATE_MAXOPT_GEOMEAN_PCT),
            "measured_pct": maxopt_res.get("geomean_speedup_pct"),
            "target_pct": GATE_MAXOPT_GEOMEAN_PCT,
        },
        "max_opt_peak_20pct": {
            "passed": dry or (float(maxopt_res.get("peak_speedup_pct", -100.0)) >= GATE_MAXOPT_PEAK_PCT),
            "measured_pct": maxopt_res.get("peak_speedup_pct"),
            "target_pct": GATE_MAXOPT_PEAK_PCT,
        },
        "streaming_path2_eq_path3": {
            "passed": dry or (
                bool(stream_res.get("path2_equals_path3", False))
                and bool(stream_res.get("threads_deterministic", False))
            ),
            "target": "sha256(Path2 j=1) == sha256(Path2 j=N) == sha256(Path3 streaming)",
        },
        "streaming_rss_budget": {
            "passed": dry or bool(stream_res.get("rss_within_budget", False)),
            "measured_mib": stream_res.get("path3_stream_max_rss_mib"),
            "limit_mib": stream_res.get("rss_limit_mib"),
        },
    }
    return {
        "dry_run": dry,
        "all_gates_passed": all(g["passed"] for g in gates.values()),
        "gates": gates,
    }


# ---------------------------------------------------------------------------
# Offline Self-Test (Zero `luna` / `cargo` Invocation)
# ---------------------------------------------------------------------------


def mode_self_test() -> dict[str, Any]:
    checks: dict[str, bool] = {}

    # 1. Statistics engine (median, IQR, bootstrap CI, geomean)
    s = summarize_samples([10.0, 12.0, 11.0, 14.0, 13.0])
    assert s.median_ms == 12.0 and s.min_ms == 10.0 and s.max_ms == 14.0
    assert s.iqr_ms == 2.0 and s.ci95_low_ms <= s.median_ms <= s.ci95_high_ms
    gm = geomean([1.2, 1.25, 1.0, 1.1])
    assert abs(gm - ((1.2 * 1.25 * 1.0 * 1.1) ** 0.25)) < 1e-9
    checks["stats_engine"] = True

    native_rows = (
        "  flow-lower 3.25 ms\n  flow-inline+opt 1.00 ms\n  codegen 2.00 ms\n"
        "  codegen-rt+cert 2.50 ms\n  hydrate 1.25 ms\n  iir-lower 98.0 ms\n"
    )
    assert backend_phase_ms(native_rows, llvm=False) == 10.0
    assert backend_phase_ms(native_rows * 2, llvm=False) is None
    assert backend_phase_ms(native_rows, llvm=True) is None
    assert backend_phase_ms("  fcu.codegen_and_link_total 301.5 ms (50%) x1", llvm=True) == 301.5
    assert debug_gate_passes(20.0, 4.9, True, True, True)
    assert not debug_gate_passes(21.0, 5.0, True, True, True)
    assert not debug_gate_passes(21.0, 4.0, True, False, True)
    assert not debug_gate_passes(21.0, 4.0, True, True, False)
    checks["debug_speed_phases_and_hotpatch"] = True

    # 2. Checksum parser
    name, iters, chk = parse_checksum("noise\nbench=utf8_validate iters=64 checksum=1234567890123456789\n", "utf8_validate")
    assert name == "utf8_validate" and iters == 64 and chk == "1234567890123456789"
    sample = "bench=utf8_validate iters=64 checksum=42\n"
    first = consistent_output("utf8_validate", sample, None)
    assert consistent_output("utf8_validate", sample, first) == first
    for invalid in (sample * 2, sample.replace("64", "0"), sample.replace("64", "65"),
                    sample.replace("42", "43")):
        try:
            consistent_output("utf8_validate", invalid, first)
        except (ValueError, RuntimeError):
            continue
        raise AssertionError("accepted ambiguous or inconsistent benchmark output")
    checks["checksum_parser"] = True

    # 3. Per-child blocking `os.wait4` RSS, wall time, live watchdog, and process-group timeout kill
    res = run_with_rusage(
        [sys.executable, "-c", "print('bench=self_check iters=1 checksum=42')"],
        timeout_s=30,
        max_rss_mib=DEFAULT_MAX_RSS_MIB,
        kill_avail_mib=0,
    )
    assert res.returncode == 0 and res.wall_ms >= 0.0 and res.max_rss_mib > 0.0
    assert parse_checksum(res.stdout, "self_check") == ("self_check", 1, "42")
    timed_out_ok = False
    try:
        run_with_rusage([sys.executable, "-c", "import time; time.sleep(5)"], timeout_s=0.1)
    except subprocess.TimeoutExpired:
        timed_out_ok = True
    assert timed_out_ok
    # Force the child to exit between polls. Its wait4 peak must still
    # reject the sample even though no live watchdog reading is available.
    from unittest.mock import patch
    with patch.object(sys.modules[__name__], "WATCHDOG_POLL_S", 60.0):
        try:
            run_with_rusage([sys.executable, "-c", "pass"], timeout_s=10, max_rss_mib=1)
        except MemoryError as err:
            assert "peak RSS" in str(err)
        else:
            raise AssertionError("accepted an over-budget child between polls")
    checks["wait4_rusage"] = True

    # 4. ELF zero-deps / zero-TLS parser (positive clean ELF + negative libLLVM/libc/TLS ELF)
    clean_rep = parse_readelf_audit(
        binary_path="clean_pure_flurry",
        sha256="0" * 64,
        size_bytes=4096,
        pure_flurry=True,
        dynamic_out="There is no dynamic section in this file.\n",
        phdr_out="  LOAD           0x000000 0x0000000000400000 ...\n",
        symtab_out="     1: 0000000000401000    64 FUNC    GLOBAL DEFAULT    1 _start\n",
        reloc_out="There are no relocations in this file.\n",
    )
    assert clean_rep.passed and not clean_rep.violations

    dirty_rep = parse_readelf_audit(
        binary_path="dirty_bin",
        sha256="f" * 64,
        size_bytes=8192,
        pure_flurry=True,
        dynamic_out=" 0x0000000000000001 (NEEDED) Shared library: [libLLVM-19.so]\n 0x0000000000000001 (NEEDED) Shared library: [libc.so.6]\n",
        phdr_out="  INTERP         0x000318 0x0000000000000318\n",
        symtab_out="     2: 0000000000000000     8 TLS     LOCAL  DEFAULT    5 flurry_tls_var\n     3: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND __libc_start_main@GLIBC_2.34 (2)\n",
        reloc_out="0000000000001020  0000000200000017 R_X86_64_TPOFF32 0000000000000000 flurry_tls_var + 0\n",
    )
    assert (not dirty_rep.passed) and dirty_rep.has_libllvm and dirty_rep.has_libc and dirty_rep.has_interp
    assert len(dirty_rep.tls_symbols) == 1 and len(dirty_rep.tpoff_relocs) == 1 and dirty_rep.crt_symbols == ["__libc_start_main@GLIBC_2.34"]
    checks["elf_audit_parser"] = True

    with tempfile.TemporaryDirectory(prefix="flurry_fixed_point_") as td:
        root = Path(td)
        binaries = [root / "stage2", root / "stage3"]
        caches = [root / "c1", root / "c2"]
        for exe, cache in zip(binaries, caches):
            exe.write_bytes(b"program")
            cache.mkdir()
            for suffix in compare_artifacts.SUFFIXES:
                (cache / ("unit" + suffix)).write_bytes(b"compiled")
        compare = compare_artifacts.compare
        assert compare(*binaries, *caches, root / "same")[:2] == (True, True)
        original = caches[1] / "unit.flbc"
        renamed = caches[1] / "different.flbc"
        original.rename(renamed)
        assert compare(*binaries, *caches, root / "keys")[:2] == (True, False)
        renamed.rename(original)
        original.write_bytes(b"changed")
        assert compare(*binaries, *caches, root / "contents")[:2] == (True, False)
        original.write_bytes(b"compiled")
        binaries[1].write_bytes(b"different")
        assert compare(*binaries, *caches, root / "binary")[:2] == (False, True)
    checks["fixed_point_manifests"] = True

    # 5. Synthetic scale project generator + single-function touch mtime invariance
    with tempfile.TemporaryDirectory(prefix="flurry_scale_selftest_") as td:
        proj = Path(td) / "scale100"
        manifest = compile_scale_gen.generate_project(out_dir=proj, functions=100, rodata_bytes=64, clean=True)
        assert manifest["functions"] == 100 and (proj / "package.fl").exists() and (proj / "src" / "main.fl").exists()
        mod0 = proj / "src" / "mod_0000.fl"
        mod1 = proj / "src" / "mod_0001.fl"
        before_mod0 = mod0.read_text(encoding="utf-8")
        before_mod1_stat = mod1.stat().st_mtime_ns
        touched = compile_scale_gen.touch_single_function(proj, 0)
        assert touched == mod0
        assert mod0.read_text(encoding="utf-8") != before_mod0
        assert mod1.stat().st_mtime_ns == before_mod1_stat

        # Also verify --multi-file (1 atomic module per fn) + --no-sysroot mode
        mf_proj = Path(td) / "scale12_mf"
        mf_manifest = compile_scale_gen.generate_project(
            out_dir=mf_proj,
            functions=12,
            clean=True,
            multi_file=True,
            no_sysroot=True,
        )
        assert mf_manifest["modules"] == 12 and mf_manifest["no_sysroot"] is True
        assert "std" not in (mf_proj / "package.fl").read_text(encoding="utf-8")
        mf_mod0 = mf_proj / "src" / "mod_0000.fl"
        mf_mod1 = mf_proj / "src" / "mod_0001.fl"
        mf_b0 = mf_mod0.read_text(encoding="utf-8")
        mf_m1_stat = mf_mod1.stat().st_mtime_ns
        assert compile_scale_gen.touch_single_function(mf_proj, 0) == mf_mod0
        assert mf_mod0.read_text(encoding="utf-8") != mf_b0
        assert mf_mod1.stat().st_mtime_ns == mf_m1_stat
    checks["compile_scale_gen"] = True

    # 6. Verify all 6 workload files exist on disk
    for w in ALL_WORKLOADS:
        p = WORKLOADS_DIR / f"{w}.fl"
        assert p.exists(), f"missing workload: {p}"
    checks["all_6_workloads_present"] = True

    # 7. Verify Stage-1 CLI alignment & hydrate-flag normalization + all-gates scoreboard
    cleaned = strip_hydrate_flags(
        [
            "--backend=max-opt",
            "--opt-level",
            "3",
            "--target-cpu",
            "native",
            "--hydrate-mode=parallel",
            "--hydrate-streaming",
            "--hydrate-mem-budget",
            "256MiB",
        ]
    )
    assert cleaned == ["--backend=max-opt", "--opt-level", "3", "--target-cpu", "native"]
    sample_cmd = build_cmd(
        Path("stage1/luna"),
        WORKLOADS_DIR / "utf8_validate.fl",
        Path("/tmp/out"),
        Path("/tmp/cache"),
        REPO_ROOT / "library",
        DEFAULT_JOBS,
        [*cleaned, "--hydrate-mode=streaming", "--hydrate-mem-budget=512MiB"],
    )
    assert sample_cmd[sample_cmd.index("--cache-dir") + 1] == "/tmp/cache"
    uncached = build_cmd(
        Path("stage1/luna"),
        WORKLOADS_DIR / "utf8_validate.fl",
        Path("/tmp/out"),
        Path("/tmp/cache"),
        REPO_ROOT / "library",
        DEFAULT_JOBS,
        [*cleaned, "--no-cache"],
    )
    assert "--no-cache" in uncached and "--cache-dir" not in uncached
    assert sample_cmd[:2] == ["stage1/luna", "build"]
    assert "-j" in sample_cmd and sample_cmd[sample_cmd.index("-j") + 1] == "1"
    assert "--hydrate-mode=streaming" in sample_cmd and "--hydrate-mem-budget=512MiB" in sample_cmd
    assert FLPATCH_MAGIC == b"LFLP"
    sb = summarize_all_gates(
        diff_res={"passed": True},
        zero_res={"passed": True},
        debug_res={"passed": True, "cold_speedup_x": 24.5, "tpde_hotpatch_ms": 2.1, "flpatch_index_valid": True},
        maxopt_res={"passed": True, "geomean_speedup_pct": 8.4, "peak_speedup_pct": 27.2},
        stream_res={"passed": True, "path2_equals_path3": True, "threads_deterministic": True, "rss_within_budget": True, "path3_stream_max_rss_mib": 410.0, "rss_limit_mib": 588.8},
    )
    assert sb["all_gates_passed"] and len(sb["gates"]) == 7
    checks["stage1_cli_and_gates"] = True

    return {"mode": "self-test", "passed": all(checks.values()), "checks": checks}


# ---------------------------------------------------------------------------
# CLI Entry Point
# ---------------------------------------------------------------------------


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    p = argparse.ArgumentParser(
        description="Proposal 0013 Phase 1 Native Compilation Stack Benchmark & Acceptance Harness"
    )
    p.add_argument(
        "--mode",
        default=None,
        choices=[
            "debug-speed",
            "max-opt-perf",
            "streaming-rss",
            "zero-deps",
            "diff-oracle",
            "bootstrap-fixed-point",
            "all",
            "all-gates",
            "self-test",
        ],
        help="Harness execution mode (omit only when passing --self-test)",
    )
    p.add_argument(
        "--self-test",
        action="store_true",
        help="Shorthand for --mode self-test (offline harness verification, zero builds)",
    )
    p.add_argument(
        "--native-luna",
        type=Path,
        default=Path(os.environ.get("FLURRY_NATIVE_LUNA", str(REPO_ROOT / "compiler-neo/target/stage1/luna"))),
        help="Path to native Stage-1/Stage-2 luna binary",
    )
    p.add_argument(
        "--llvm-luna",
        type=Path,
        default=Path(os.environ.get("FLURRY_LLVM_LUNA", str(REPO_ROOT / "target/release/luna"))),
        help="Path to LLVM-oracle / Stage-0 luna binary",
    )
    p.add_argument("--sysroot", type=Path, default=REPO_ROOT / "library")
    p.add_argument("--work-dir", type=Path, default=Path("/tmp/flurry-bench-phase1"))
    p.add_argument(
        "--jobs",
        "-j",
        type=int,
        default=DEFAULT_JOBS,
        help="Parallel jobs cap (default 1, anti-OOM cap <= 2 per AGENTS.md §6)",
    )
    p.add_argument("--allow-high-jobs", action="store_true", help="Override default -j <= 2 anti-OOM cap")
    p.add_argument("--timeout", type=int, default=600, help="Per-command timeout in seconds")
    p.add_argument(
        "--min-ram-mib",
        type=int,
        default=DEFAULT_MIN_RAM_MIB,
        help="Minimum MemAvailable MiB preflight before each compilation (default 6144)",
    )
    p.add_argument(
        "--max-rss-mib",
        type=int,
        default=DEFAULT_MAX_RSS_MIB,
        help="Sampled process-tree and wait4 peak RSS limit in MiB (default 6144)",
    )
    p.add_argument(
        "--kill-avail-mib",
        type=int,
        default=DEFAULT_KILL_AVAIL_MIB,
        help="Hard host MemAvailable SIGKILL floor in MiB during compilation (default 4096)",
    )
    p.add_argument("--runs", type=int, default=5, help="Timed rounds per workload in max-opt-perf")
    p.add_argument("--warmups", type=int, default=2, help="Warmup rounds per workload")
    p.add_argument("--taskset", type=str, default=None, help="Optional CPU core affinity list (e.g. '0')")
    p.add_argument("--perf-stat", action="store_true", help="Collect `perf stat` microarch counters")
    p.add_argument(
        "--workloads",
        type=str,
        default=",".join(ALL_WORKLOADS),
        help="Comma-separated workload names",
    )
    p.add_argument("--scale-funcs", type=int, default=1000, help="Synthetic CGU count (100, 1000, 10000)")
    p.add_argument("--budget-mib", type=int, default=512, help="Streaming hydration memory budget in MiB")
    p.add_argument("--rodata-bytes", type=int, default=4096, help="Extra rodata bytes/fn for streaming-rss")
    p.add_argument("--native-tpde-flags", type=str, default="--backend=tpde --opt-level 0")
    p.add_argument("--native-maxopt-flags", type=str, default="--backend=max-opt --opt-level 3 --target-cpu native")
    p.add_argument("--llvm-debug-flags", type=str, default="--opt-level 0")
    p.add_argument("--llvm-opt-flags", type=str, default="--opt-level 3 --target-cpu native")
    p.add_argument("--binaries", type=Path, nargs="*", default=[], help="Explicit binaries for --mode zero-deps")
    p.add_argument("--allow-libc", action="store_true", help="Allow libc/PT_INTERP for FFI binaries in zero-deps")
    p.add_argument("--json-out", type=Path, default=None, help="Write full JSON report to path")
    p.add_argument("--dry-run", action="store_true", help="Print planned commands without invoking luna")
    ns = p.parse_args(argv)
    if ns.self_test:
        ns.mode = "self-test"
    if ns.mode is None:
        p.error("one of --mode or --self-test is required")
    return ns


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)

    if args.mode == "self-test":
        report = mode_self_test()
        print(json.dumps(report, indent=2))
        return 0 if report["passed"] else 1

    jobs = max(1, args.jobs)
    if not args.allow_high_jobs and jobs > DEFAULT_MAX_JOBS:
        print(
            f"[anti-oom] capping --jobs from {jobs} to {DEFAULT_MAX_JOBS} (pass --allow-high-jobs to override)",
            file=sys.stderr,
        )
        jobs = DEFAULT_MAX_JOBS

    ram_info = check_ram_preflight(args.min_ram_mib, args.dry_run)
    workloads = [w.strip() for w in args.workloads.split(",") if w.strip()]
    if not workloads or len(workloads) != len(set(workloads)):
        raise ValueError("expected a nonempty list of distinct workloads")
    if args.runs < 1 or args.warmups < 0:
        raise ValueError("expected positive runs and nonnegative warmups")
    for w in workloads:
        if w not in ALL_WORKLOADS:
            raise ValueError(f"unknown workload {w!r}; expected one of {ALL_WORKLOADS}")

    cfg = HarnessConfig(
        native_luna=args.native_luna,
        llvm_luna=args.llvm_luna,
        sysroot=args.sysroot,
        work_dir=args.work_dir,
        jobs=jobs,
        timeout_s=args.timeout,
        min_ram_mib=args.min_ram_mib,
        max_rss_mib=args.max_rss_mib,
        kill_avail_mib=args.kill_avail_mib,
        runs=args.runs,
        warmups=args.warmups,
        taskset=args.taskset,
        perf_stat=args.perf_stat,
        workloads=workloads,
        scale_funcs=args.scale_funcs,
        budget_mib=args.budget_mib,
        rodata_bytes=args.rodata_bytes,
        native_tpde_flags=shlex.split(args.native_tpde_flags),
        native_maxopt_flags=shlex.split(args.native_maxopt_flags),
        llvm_debug_flags=shlex.split(args.llvm_debug_flags),
        llvm_opt_flags=shlex.split(args.llvm_opt_flags),
        dry_run=args.dry_run,
    )

    if args.mode == "diff-oracle":
        result = mode_diff_oracle(cfg)
    elif args.mode == "debug-speed":
        result = mode_debug_speed(cfg)
    elif args.mode == "max-opt-perf":
        result = mode_max_opt_perf(cfg)
    elif args.mode == "streaming-rss":
        result = mode_streaming_rss(cfg)
    elif args.mode == "zero-deps":
        result = mode_zero_deps(cfg, list(args.binaries), args.allow_libc)
    elif args.mode == "bootstrap-fixed-point":
        result = mode_bootstrap_fixed_point(cfg)
    elif args.mode in ("all", "all-gates"):
        diff_res = mode_diff_oracle(cfg)
        zero_res = mode_zero_deps(cfg, list(args.binaries), args.allow_libc)
        debug_res = mode_debug_speed(cfg)
        maxopt_res = mode_max_opt_perf(cfg)
        stream_res = mode_streaming_rss(cfg)
        parts = [diff_res, zero_res, debug_res, maxopt_res, stream_res]
        scoreboard = summarize_all_gates(
            diff_res=diff_res,
            zero_res=zero_res,
            debug_res=debug_res,
            maxopt_res=maxopt_res,
            stream_res=stream_res,
        )
        result = {
            "mode": args.mode,
            "passed": scoreboard["all_gates_passed"] and all(bool(p.get("passed")) for p in parts),
            "gates_summary": scoreboard,
            "results": parts,
        }
    else:
        raise ValueError(f"unsupported mode: {args.mode}")

    envelope = {
        "schema_version": 1,
        "host": collect_host_info(),
        "ram_preflight": ram_info,
        "report": result,
    }
    text = json.dumps(envelope, indent=2)
    print(text)
    if args.json_out is not None:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        args.json_out.write_text(text + "\n", encoding="utf-8")

    return 0 if result.get("passed", False) else 1


if __name__ == "__main__":
    sys.exit(main())
