#!/usr/bin/env python3
"""Runner and differential oracle for the migrated Stage-0 E2E test suite on compiler-neo.

Runs declarative JSON test suites under `compiler-neo/tests/stage0_suite/cases/`
against `--luna` (default `/tmp/luna-stage1`) and optionally compares results
differentially against `--stage0` (default `./target/release/luna`).

Anti-OOM guarantees:
- Strict serial execution (`-j 1` injected on compiler subcommands).
- Pre-launch `/proc/meminfo` `MemAvailable` guard (`--min-avail-mb`).
- Live 0.25s process-tree `VmRSS` + host `MemAvailable` watchdog (`--max-rss-mb`,
  `--kill-avail-mb`, `--timeout`) that SIGKILLs the entire process group on breach.
"""
from __future__ import annotations

import argparse
from dataclasses import asdict, dataclass, field
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from typing import Any

ROOT = Path(__file__).resolve().parents[3]
SUITE_ROOT = Path(__file__).resolve().parent
CASES_DIR = SUITE_ROOT / "cases"
MEMINFO_PATH = Path("/proc/meminfo")
POLL_INTERVAL_S = 0.25

VALID_MODES = frozenset(
    {
        "check_ok",
        "check_reject",
        "build_run",
        "build_trap",
        "build_fail",
        "test_ok",
        "test_fail",
        "fmt_check",
        "cli",
        "emit_ir",
        "c_abi_link",
    }
)
VALID_BACKENDS = ("native-both", "tpde", "max-opt", "llvm", "check")
TRAP_SIGNALS = frozenset({4, 5, 6, 7, 8, 11})  # SIGILL, SIGTRAP, SIGABRT, SIGBUS, SIGFPE, SIGSEGV


@dataclass
class RunResult:
    ok: bool
    reason: str
    exit_code: int | None = None
    signal_num: int | None = None
    elapsed_s: float = 0.0
    peak_rss_mb: int = 0
    stdout_tail: str = ""
    stderr_tail: str = ""


@dataclass
class CaseOutcome:
    group: str
    suite: str
    case_id: str
    mode: str
    opt_level: int | None
    backend: str
    luna: RunResult
    stage0: RunResult | None = None
    parity: str = "n/a"  # "match" | "both_fail" | "regression" | "stage1_only_pass" | "n/a"


@dataclass
class ProcOutput:
    returncode: int
    stdout: str
    stderr: str
    elapsed_s: float
    peak_rss_mb: int
    killed_reason: str | None = None


def mem_available_mb() -> int:
    try:
        with MEMINFO_PATH.open("r", encoding="utf-8") as fh:
            for line in fh:
                if line.startswith("MemAvailable:"):
                    return int(line.split()[1]) // 1024
    except OSError:
        return 0
    return 0


def tree_rss_mb(root_pid: int) -> int:
    children: dict[int, list[int]] = {}
    rss_kb: dict[int, int] = {}
    try:
        entries = os.listdir("/proc")
    except OSError:
        return 0
    for name in entries:
        if not name.isdigit():
            continue
        pid = int(name)
        try:
            with open(f"/proc/{pid}/status", "r", encoding="utf-8") as fh:
                ppid = 0
                rss = 0
                for line in fh:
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
    return total_kb // 1024


def run_watched(
    cmd: list[str],
    *,
    cwd: Path,
    timeout_s: float,
    max_rss_mb: int,
    min_avail_mb: int,
    kill_avail_mb: int,
    env: dict[str, str] | None = None,
) -> ProcOutput:
    avail = mem_available_mb()
    if avail and avail < min_avail_mb:
        return ProcOutput(
            returncode=-1,
            stdout="",
            stderr=f"Host MemAvailable {avail} MiB < min-avail-mb {min_avail_mb} MiB",
            elapsed_s=0.0,
            peak_rss_mb=0,
            killed_reason=f"low_mem_before_launch({avail}MiB)",
        )

    start = time.monotonic()
    peak_rss = 0
    killed_reason: str | None = None
    with tempfile.TemporaryFile() as out_f, tempfile.TemporaryFile() as err_f:
        proc = subprocess.Popen(
            cmd,
            cwd=str(cwd),
            stdin=subprocess.DEVNULL,
            stdout=out_f,
            stderr=err_f,
            start_new_session=True,
            env=env,
        )
        pgid = proc.pid
        while True:
            rc = proc.poll()
            rss = tree_rss_mb(proc.pid)
            if rss > peak_rss:
                peak_rss = rss
            elapsed = time.monotonic() - start
            if rc is not None:
                break
            cur_avail = mem_available_mb()
            if rss > max_rss_mb:
                killed_reason = f"rss_exceeded({rss}MiB>{max_rss_mb}MiB)"
            elif cur_avail and cur_avail < kill_avail_mb:
                killed_reason = f"host_mem_low({cur_avail}MiB<{kill_avail_mb}MiB)"
            elif elapsed > timeout_s:
                killed_reason = f"timeout({elapsed:.1f}s>{timeout_s:.1f}s)"
            if killed_reason is not None:
                try:
                    os.killpg(pgid, signal.SIGKILL)
                except OSError:
                    pass
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    pass
                break
            time.sleep(POLL_INTERVAL_S)

        out_f.seek(0)
        err_f.seek(0)
        stdout = out_f.read().decode("utf-8", errors="replace")
        stderr = err_f.read().decode("utf-8", errors="replace")
        rc = proc.returncode if proc.returncode is not None else -9
        return ProcOutput(
            returncode=rc,
            stdout=stdout,
            stderr=stderr,
            elapsed_s=time.monotonic() - start,
            peak_rss_mb=peak_rss,
            killed_reason=killed_reason,
        )


def validate_suite_doc(path: Path, data: Any) -> list[str]:
    errs: list[str] = []
    if not isinstance(data, dict):
        return [f"{path}: root must be an object"]
    for key in ("source_rs", "group", "cases"):
        if key not in data:
            errs.append(f"{path}: missing required key '{key}'")
    cases = data.get("cases")
    if not isinstance(cases, list):
        errs.append(f"{path}: 'cases' must be a list")
        return errs
    seen_ids: set[str] = set()
    for idx, case in enumerate(cases):
        pfx = f"{path}:cases[{idx}]"
        if not isinstance(case, dict):
            errs.append(f"{pfx}: case must be an object")
            continue
        cid = case.get("id")
        if not isinstance(cid, str) or not cid:
            errs.append(f"{pfx}: missing/invalid 'id'")
        elif cid in seen_ids:
            errs.append(f"{pfx}: duplicate case id '{cid}'")
        else:
            seen_ids.add(cid)
        mode = case.get("mode")
        if mode not in VALID_MODES:
            errs.append(f"{pfx} ({cid}): invalid mode '{mode}'")
        files = case.get("files")
        if not isinstance(files, dict):
            errs.append(f"{pfx} ({cid}): 'files' must be an object")
        c_sources = case.get("c_sources", {})
        if not isinstance(c_sources, dict):
            errs.append(f"{pfx} ({cid}): 'c_sources' must be an object")
        expect = case.get("expect")
        if not isinstance(expect, dict):
            errs.append(f"{pfx} ({cid}): 'expect' must be an object")
        opt_levels = case.get("opt_levels", [0, 2])
        if not isinstance(opt_levels, list) or not all(isinstance(x, int) for x in opt_levels):
            errs.append(f"{pfx} ({cid}): 'opt_levels' must be a list of ints")
    return errs


def discover_suites(
    cases_dir: Path,
    groups: list[str] | None,
    suites: list[str] | None,
) -> list[tuple[str, str, Path, dict[str, Any]]]:
    found: list[tuple[str, str, Path, dict[str, Any]]] = []
    if not cases_dir.exists():
        return found
    group_set = set(groups) if groups else None
    suite_set = set(suites) if suites else None
    for path in sorted(cases_dir.rglob("*.json")):
        group = path.parent.name
        stem = path.stem
        if group_set and group not in group_set:
            continue
        if suite_set and stem not in suite_set:
            continue
        with path.open("r", encoding="utf-8") as fh:
            data = json.load(fh)
        found.append((group, stem, path, data))
    return found


def materialize_workspace(case: dict[str, Any], tmpdir: Path) -> tuple[Path, list[Path]]:
    files: dict[str, str] = case.get("files", {})
    for rel, content in files.items():
        if rel == "package.fl" or rel.endswith("/package.fl"):
            content = content.replace("{repo_root}", str(ROOT))
        dest = tmpdir / rel
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_text(content, encoding="utf-8")
    c_paths: list[Path] = []
    for rel, content in case.get("c_sources", {}).items():
        dest = tmpdir / rel
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_text(content, encoding="utf-8")
        c_paths.append(dest)
    entry = case.get("entry", "main.fl")
    target = tmpdir if entry in ("", ".") else (tmpdir / entry)
    return target, c_paths


def check_text_expectations(
    expect: dict[str, Any],
    *,
    stdout: str,
    stderr: str,
    ir_text: str | None = None,
) -> list[str]:
    failures: list[str] = []
    combined = stdout + "\n" + stderr
    for code in expect.get("diag_codes", []):
        alts = [alt.strip() for alt in code.split("|") if alt.strip()]
        if not any(alt in combined for alt in alts):
            failures.append(f"missing diag_code '{code}'")
    for sub in expect.get("diag_substrings", []):
        if sub not in combined:
            failures.append(f"missing diag_substring '{sub}'")
    for code in expect.get("forbid_diag_codes", []):
        if code in combined:
            failures.append(f"forbidden diag_code '{code}' appeared")
    for sub in expect.get("stdout_contains", []):
        if sub not in stdout:
            failures.append(f"stdout missing '{sub}'")
    for sub in expect.get("stderr_contains", []):
        if sub not in stderr:
            failures.append(f"stderr missing '{sub}'")
    exact = expect.get("stdout_exact")
    if exact is not None and stdout != exact:
        failures.append(f"stdout mismatch: expected {exact!r}, got {stdout!r}")
    if ir_text is not None:
        ir_lines = ir_text.splitlines()
        for sub in expect.get("ir_contains", []):
            if sub not in ir_text:
                failures.append(f"IR missing '{sub}'")
        for spec in expect.get("ir_contains_any", []):
            alts = [alt for alt in spec.split("|") if alt]
            if alts and not any(alt in ir_text for alt in alts):
                failures.append(f"IR missing any of '{spec}'")
        for sub in expect.get("ir_absent", []):
            if sub in ir_text:
                failures.append(f"IR unexpectedly contains '{sub}'")
        attr_groups: dict[str, str] | None = None
        for rule in expect.get("ir_fn_checks", []):
            fname = rule["fn"]
            header = next(
                (ln for ln in ir_lines if ln.startswith("define ") and fname in ln),
                None,
            )
            if header is None:
                failures.append(f"IR missing define for '{fname}'")
                continue
            for sub in rule.get("header_contains", []):
                if sub not in header:
                    failures.append(f"IR define '{fname}' missing '{sub}'")
            for sub in rule.get("header_absent", []):
                if sub in header:
                    failures.append(f"IR define '{fname}' unexpectedly contains '{sub}'")
            if "header_min_count" in rule:
                for sub, min_n in rule["header_min_count"].items():
                    if header.count(sub) < min_n:
                        failures.append(f"IR define '{fname}' count('{sub}')={header.count(sub)} < {min_n}")
            if "param0_has" in rule or "param0_absent" in rule:
                params = header.split("(", 1)[1] if "(" in header else ""
                p0 = params.split(",", 1)[0]
                for sub in rule.get("param0_has", []):
                    if sub not in p0:
                        failures.append(f"IR define '{fname}' param0 missing '{sub}'")
                for sub in rule.get("param0_absent", []):
                    if sub in p0:
                        failures.append(f"IR define '{fname}' param0 unexpectedly contains '{sub}'")
            if "attr_contains" in rule or "attr_absent" in rule:
                if attr_groups is None:
                    attr_groups = {}
                    for ln in ir_lines:
                        m_attr = re.match(r"^attributes\s+(#\d+)\s*=", ln)
                        if m_attr:
                            attr_groups[m_attr.group(1)] = ln
                ref_ids = re.findall(r"#\d+\b", header)
                resolved_attrs = [attr_groups[aid] for aid in ref_ids if aid in attr_groups]
                attr_blob = header + ("\n" + "\n".join(resolved_attrs) if resolved_attrs else "")
                for sub in rule.get("attr_contains", []):
                    if sub not in attr_blob:
                        failures.append(f"IR attrs '{fname}' missing '{sub}'")
                for sub in rule.get("attr_absent", []):
                    if sub in attr_blob:
                        failures.append(f"IR attrs '{fname}' unexpectedly contains '{sub}'")
            if "body_contains" in rule or "body_absent" in rule or "body_contains_any" in rule:
                idx = ir_text.find(header)
                rest = ir_text[idx:] if idx >= 0 else ""
                end = rest.find("\n}\n")
                if end < 0:
                    end = rest.find("\n}")
                body = rest[:end] if end >= 0 else rest
                for sub in rule.get("body_contains", []):
                    if sub not in body:
                        failures.append(f"IR body '{fname}' missing '{sub}'")
                for spec in rule.get("body_contains_any", []):
                    alts = [alt for alt in spec.split("|") if alt]
                    if alts and not any(alt in body for alt in alts):
                        failures.append(f"IR body '{fname}' missing any of '{spec}'")
                for sub in rule.get("body_absent", []):
                    if sub in body:
                        failures.append(f"IR body '{fname}' unexpectedly contains '{sub}'")
    return failures


def resolve_backend_for_opt(backend: str, opt_level: int | None, is_stage0: bool) -> str | None:
    if is_stage0:
        return None
    if backend == "native-both":
        return "tpde" if (opt_level or 0) == 0 else "max-opt"
    if backend in ("tpde", "max-opt", "llvm"):
        return backend
    return None


def opt_level_flags(opt_level: int | None, is_stage0: bool) -> list[str]:
    if opt_level is None:
        return []
    if is_stage0:
        return ["--opt-level", str(opt_level)]
    return [f"-O{opt_level}"]


def backend_flags(bk: str | None, is_stage0: bool) -> list[str]:
    if not bk or is_stage0:
        return []
    return ["-Z", f"backend={bk}"]


def translate_stage1_extra_args(extra_args: list[str], is_stage0: bool) -> list[str]:
    if is_stage0:
        return list(extra_args)
    out: list[str] = []
    i = 0
    while i < len(extra_args):
        arg = extra_args[i]
        nxt = extra_args[i + 1] if i + 1 < len(extra_args) else None
        if arg == "--target-cpu" and nxt is not None:
            out.extend(["--cpu", nxt])
            i += 2
        elif arg.startswith("--target-cpu="):
            out.extend(["--cpu", arg.split("=", 1)[1]])
            i += 1
        elif arg == "--build-target" and nxt is not None:
            out.extend(["--target", nxt])
            i += 2
        elif arg.startswith("--build-target="):
            out.extend(["--target", arg.split("=", 1)[1]])
            i += 1
        elif arg == "--opt-level" and nxt is not None:
            out.append(f"-O{nxt}")
            i += 2
        elif arg.startswith("--opt-level="):
            out.append(f"-O{arg.split('=', 1)[1]}")
            i += 1
        elif arg == "--backend" and nxt is not None:
            out.extend(["-Z", f"backend={nxt}"])
            i += 2
        elif arg.startswith("--backend="):
            out.extend(["-Z", f"backend={arg.split('=', 1)[1]}"])
            i += 1
        elif arg == "--no-ansi":
            out.extend(["--color", "never"])
            i += 1
        elif arg == "--no-sysroot":
            out.extend(["-Z", "no-sysroot"])
            i += 1
        elif arg == "--debug-info":
            out.extend(["--debug", "full"])
            i += 1
        else:
            out.append(arg)
            i += 1
    return out


def common_flags(
    case: dict[str, Any],
    sysroot: Path,
    cache_dir: Path,
    *,
    include_jobs: bool = True,
) -> list[str]:
    flags: list[str] = []
    if case.get("sysroot", True):
        flags.extend(["--sysroot", str(sysroot)])
    if cache_dir:
        flags.extend(["--cache-dir", str(cache_dir)])
    if include_jobs:
        flags.extend(["-j", "1"])
    return flags


def is_trap_exit(returncode: int, *, require_signal: bool = True) -> tuple[bool, int | None]:
    if returncode < 0:
        sig = -returncode
        return (sig in TRAP_SIGNALS or sig > 0), sig
    # Shell/runtime signal exit codes (128+sig)
    if returncode >= 128 and (returncode - 128) in TRAP_SIGNALS:
        return True, returncode - 128
    if require_signal:
        return False, None
    return (returncode != 0), None


def execute_single(
    luna_bin: Path,
    case: dict[str, Any],
    *,
    sysroot: Path,
    cache_dir: Path,
    backend: str,
    opt_level: int | None,
    is_stage0: bool,
    timeout_s: float,
    max_rss_mb: int,
    min_avail_mb: int,
    kill_avail_mb: int,
) -> RunResult:
    mode = case["mode"]
    expect = case.get("expect", {})
    extra_args = translate_stage1_extra_args(list(case.get("extra_args", [])), is_stage0)

    with tempfile.TemporaryDirectory(prefix="luna_s0suite_") as td:
        tmpdir = Path(td)
        target, c_paths = materialize_workspace(case, tmpdir)

        effective_mode = mode
        downgraded_to_check = False
        if backend == "check" and mode in ("build_run", "build_trap", "c_abi_link"):
            effective_mode = "check_ok"
            downgraded_to_check = True

        def run_cmd(cmd: list[str], cwd: Path = tmpdir) -> ProcOutput:
            return run_watched(
                cmd,
                cwd=cwd,
                timeout_s=timeout_s,
                max_rss_mb=max_rss_mb,
                min_avail_mb=min_avail_mb,
                kill_avail_mb=kill_avail_mb,
            )

        if effective_mode in ("check_ok", "check_reject"):
            cmd = [str(luna_bin), "check", str(target)]
            cmd.extend(common_flags(case, sysroot, cache_dir))
            cmd.extend(extra_args)
            res = run_cmd(cmd)
            if res.killed_reason:
                return RunResult(False, res.killed_reason, res.returncode, None, res.elapsed_s, res.peak_rss_mb, res.stdout[-400:], res.stderr[-400:])
            fails: list[str] = []
            if effective_mode == "check_ok" and res.returncode != 0:
                fails.append(f"check failed (rc={res.returncode})")
            if effective_mode == "check_reject" and res.returncode == 0:
                fails.append("expected check rejection, but check succeeded (rc=0)")
            check_expect = (
                {
                    "diag_codes": expect.get("diag_codes", []),
                    "diag_substrings": expect.get("diag_substrings", []),
                    "forbid_diag_codes": expect.get("forbid_diag_codes", []),
                }
                if downgraded_to_check
                else expect
            )
            fails.extend(check_text_expectations(check_expect, stdout=res.stdout, stderr=res.stderr))
            return RunResult(
                ok=(len(fails) == 0),
                reason="ok" if not fails else "; ".join(fails),
                exit_code=res.returncode,
                elapsed_s=res.elapsed_s,
                peak_rss_mb=res.peak_rss_mb,
                stdout_tail=res.stdout[-400:],
                stderr_tail=res.stderr[-400:],
            )

        if effective_mode in ("test_ok", "test_fail"):
            cmd = [str(luna_bin), "test", str(target)]
            cmd.extend(common_flags(case, sysroot, cache_dir))
            cmd.extend(opt_level_flags(opt_level, is_stage0))
            bk = resolve_backend_for_opt(backend, opt_level, is_stage0)
            cmd.extend(backend_flags(bk, is_stage0))
            cmd.extend(extra_args)
            res = run_cmd(cmd)
            if res.killed_reason:
                return RunResult(False, res.killed_reason, res.returncode, None, res.elapsed_s, res.peak_rss_mb, res.stdout[-400:], res.stderr[-400:])
            fails = []
            if effective_mode == "test_ok" and res.returncode != 0:
                fails.append(f"luna test failed (rc={res.returncode})")
            if effective_mode == "test_fail" and res.returncode == 0:
                fails.append("expected luna test failure, but passed (rc=0)")
            fails.extend(check_text_expectations(expect, stdout=res.stdout, stderr=res.stderr))
            return RunResult(
                ok=(len(fails) == 0),
                reason="ok" if not fails else "; ".join(fails),
                exit_code=res.returncode,
                elapsed_s=res.elapsed_s,
                peak_rss_mb=res.peak_rss_mb,
                stdout_tail=res.stdout[-400:],
                stderr_tail=res.stderr[-400:],
            )

        if effective_mode == "fmt_check":
            cmd = [str(luna_bin), "fmt", "--check", str(target)] + extra_args
            res = run_cmd(cmd)
            if res.killed_reason:
                return RunResult(False, res.killed_reason, res.returncode, None, res.elapsed_s, res.peak_rss_mb, res.stdout[-400:], res.stderr[-400:])
            want_rc = expect.get("exit_code", 0)
            fails = []
            if want_rc is not None and res.returncode != want_rc:
                fails.append(f"fmt rc={res.returncode}, expected {want_rc}")
            fails.extend(check_text_expectations(expect, stdout=res.stdout, stderr=res.stderr))
            return RunResult(
                ok=(len(fails) == 0),
                reason="ok" if not fails else "; ".join(fails),
                exit_code=res.returncode,
                elapsed_s=res.elapsed_s,
                peak_rss_mb=res.peak_rss_mb,
                stdout_tail=res.stdout[-400:],
                stderr_tail=res.stderr[-400:],
            )

        if effective_mode == "cli":
            subs = {
                "dir": str(tmpdir),
                "entry": str(target),
                "sysroot": str(sysroot),
                "cache_dir": str(cache_dir),
            }
            cli_args = [a.format(**subs) for a in case.get("cli_args", [])]
            cmd = [str(luna_bin)] + cli_args + extra_args
            res = run_cmd(cmd)
            if res.killed_reason:
                return RunResult(False, res.killed_reason, res.returncode, None, res.elapsed_s, res.peak_rss_mb, res.stdout[-400:], res.stderr[-400:])
            want_rc = expect.get("exit_code")
            fails = []
            if want_rc is not None and res.returncode != want_rc:
                fails.append(f"cli rc={res.returncode}, expected {want_rc}")
            fails.extend(check_text_expectations(expect, stdout=res.stdout, stderr=res.stderr))
            return RunResult(
                ok=(len(fails) == 0),
                reason="ok" if not fails else "; ".join(fails),
                exit_code=res.returncode,
                elapsed_s=res.elapsed_s,
                peak_rss_mb=res.peak_rss_mb,
                stdout_tail=res.stdout[-400:],
                stderr_tail=res.stderr[-400:],
            )

        if effective_mode == "emit_ir":
            ir_out = tmpdir / "out.ir"
            emit_kind = "llvm"
            if "--emit" in extra_args:
                ei = extra_args.index("--emit")
                if ei + 1 < len(extra_args):
                    emit_kind = extra_args[ei + 1]
            if is_stage0:
                cmd = [str(luna_bin), "dump", str(target), "-o", str(ir_out)]
                if "--emit" not in extra_args:
                    cmd.extend(["--emit", emit_kind])
            else:
                cmd = [str(luna_bin), "build", str(target), "-o", str(ir_out)]
                if "--emit" not in extra_args:
                    cmd.extend(["--emit", emit_kind])
            cmd.extend(common_flags(case, sysroot, cache_dir))
            cmd.extend(opt_level_flags(opt_level, is_stage0))
            has_backend_override = any(
                a == "--backend" or a.startswith("--backend=") or a.startswith("backend=")
                for a in extra_args
            )
            if not is_stage0 and not has_backend_override:
                if emit_kind == "llvm":
                    cmd.extend(backend_flags("llvm", is_stage0))
                else:
                    bk = resolve_backend_for_opt(backend, opt_level, is_stage0)
                    cmd.extend(backend_flags(bk, is_stage0))
            cmd.extend(extra_args)
            res = run_cmd(cmd)
            if res.killed_reason:
                return RunResult(False, res.killed_reason, res.returncode, None, res.elapsed_s, res.peak_rss_mb, res.stdout[-400:], res.stderr[-400:])
            ir_text = ir_out.read_text(encoding="utf-8", errors="replace") if ir_out.exists() else res.stdout
            fails = []
            if res.returncode != 0:
                fails.append(f"emit_ir build failed (rc={res.returncode})")
            fails.extend(check_text_expectations(expect, stdout=res.stdout, stderr=res.stderr, ir_text=ir_text))
            return RunResult(
                ok=(len(fails) == 0),
                reason="ok" if not fails else "; ".join(fails),
                exit_code=res.returncode,
                elapsed_s=res.elapsed_s,
                peak_rss_mb=res.peak_rss_mb,
                stdout_tail=res.stdout[-400:],
                stderr_tail=res.stderr[-400:],
            )

        # build_run | build_trap | build_fail | c_abi_link
        link_objs: list[Path] = []
        total_elapsed = 0.0
        peak_rss = 0
        c_owns_main = bool(c_paths) and any(
            re.search(r"\bint\s+main\s*\(", p.read_text(encoding="utf-8", errors="replace"))
            for p in c_paths
        )
        out_bin = tmpdir / "a.out"

        if c_owns_main or (bool(c_paths) and is_stage0):
            cc = shutil.which("clang") or shutil.which("cc") or shutil.which("gcc")
            if not cc:
                return RunResult(False, "no C compiler (clang/cc/gcc) found for c_abi_link")
            fl_obj = tmpdir / "fl_lib.o"
            cmd = [str(luna_bin), "build", str(target), "--emit", "object", "-o", str(fl_obj)]
            cmd.extend(common_flags(case, sysroot, cache_dir))
            cmd.extend(opt_level_flags(opt_level, is_stage0))
            bk = resolve_backend_for_opt(backend, opt_level, is_stage0)
            cmd.extend(backend_flags(bk, is_stage0))
            cmd.extend(extra_args)
            build_res = run_cmd(cmd)
            total_elapsed += build_res.elapsed_s
            peak_rss = max(peak_rss, build_res.peak_rss_mb)
            if build_res.killed_reason:
                return RunResult(False, f"build:{build_res.killed_reason}", build_res.returncode, None, total_elapsed, peak_rss, build_res.stdout[-400:], build_res.stderr[-400:])
            if build_res.returncode != 0:
                return RunResult(False, f"emit object failed (rc={build_res.returncode})", build_res.returncode, None, total_elapsed, peak_rss, build_res.stdout[-400:], build_res.stderr[-400:])
            cc_cmd = [cc, f"-O{opt_level if opt_level is not None else 2}"] + [str(p) for p in c_paths] + [str(fl_obj), "-o", str(out_bin)]
            cc_res = run_cmd(cc_cmd)
            total_elapsed += cc_res.elapsed_s
            peak_rss = max(peak_rss, cc_res.peak_rss_mb)
            if cc_res.returncode != 0:
                return RunResult(False, f"cc link failed (rc={cc_res.returncode})", cc_res.returncode, None, total_elapsed, peak_rss, cc_res.stdout[-400:], cc_res.stderr[-400:])
            build_res = cc_res
        else:
            if c_paths:
                cc = shutil.which("cc") or shutil.which("clang") or shutil.which("gcc")
                if not cc:
                    return RunResult(False, "no C compiler (cc/clang/gcc) found for c_abi_link")
                for c_file in c_paths:
                    obj = c_file.with_suffix(".o")
                    cc_res = run_cmd([cc, "-c", "-O2", str(c_file), "-o", str(obj)])
                    total_elapsed += cc_res.elapsed_s
                    peak_rss = max(peak_rss, cc_res.peak_rss_mb)
                    if cc_res.returncode != 0:
                        return RunResult(
                            False,
                            f"cc failed on {c_file.name} (rc={cc_res.returncode})",
                            cc_res.returncode,
                            None,
                            total_elapsed,
                            peak_rss,
                            cc_res.stdout[-400:],
                            cc_res.stderr[-400:],
                        )
                    link_objs.append(obj)

            cmd = [str(luna_bin), "build", str(target), "-o", str(out_bin)]
            cmd.extend(common_flags(case, sysroot, cache_dir))
            cmd.extend(opt_level_flags(opt_level, is_stage0))
            bk = resolve_backend_for_opt(backend, opt_level, is_stage0)
            cmd.extend(backend_flags(bk, is_stage0))
            for obj in link_objs:
                cmd.extend(["--link-arg", str(obj)])
            cmd.extend(extra_args)

            build_res = run_cmd(cmd)
            total_elapsed += build_res.elapsed_s
            peak_rss = max(peak_rss, build_res.peak_rss_mb)
            if build_res.killed_reason:
                return RunResult(False, f"build:{build_res.killed_reason}", build_res.returncode, None, total_elapsed, peak_rss, build_res.stdout[-400:], build_res.stderr[-400:])

        if effective_mode == "build_fail":
            fails = []
            if build_res.returncode == 0:
                fails.append("expected build failure, but build succeeded (rc=0)")
            fails.extend(check_text_expectations(expect, stdout=build_res.stdout, stderr=build_res.stderr))
            return RunResult(
                ok=(len(fails) == 0),
                reason="ok" if not fails else "; ".join(fails),
                exit_code=build_res.returncode,
                elapsed_s=total_elapsed,
                peak_rss_mb=peak_rss,
                stdout_tail=build_res.stdout[-400:],
                stderr_tail=build_res.stderr[-400:],
            )

        if build_res.returncode != 0:
            return RunResult(
                False,
                f"build failed (rc={build_res.returncode})",
                build_res.returncode,
                None,
                total_elapsed,
                peak_rss,
                build_res.stdout[-400:],
                build_res.stderr[-400:],
            )
        if not out_bin.exists():
            return RunResult(False, "build succeeded but output binary missing", 0, None, total_elapsed, peak_rss)

        run_res = run_cmd([str(out_bin)])
        total_elapsed += run_res.elapsed_s
        peak_rss = max(peak_rss, run_res.peak_rss_mb)
        if run_res.killed_reason:
            return RunResult(False, f"run:{run_res.killed_reason}", run_res.returncode, None, total_elapsed, peak_rss, run_res.stdout[-400:], run_res.stderr[-400:])

        require_signal = bool(expect.get("signal_trap", False))
        trapped, sig = is_trap_exit(run_res.returncode, require_signal=require_signal)
        fails = []
        if effective_mode == "build_trap" or require_signal:
            if not trapped:
                kind = "signal trap" if require_signal else "trap/abort"
                fails.append(f"expected {kind}, but exited cleanly with rc={run_res.returncode}")
        else:
            want_rc = expect.get("exit_code", 0)
            if want_rc is not None and run_res.returncode != want_rc:
                fails.append(f"exit_code={run_res.returncode}, expected {want_rc}")
        fails.extend(check_text_expectations(expect, stdout=run_res.stdout, stderr=run_res.stderr))
        return RunResult(
            ok=(len(fails) == 0),
            reason="ok" if not fails else "; ".join(fails),
            exit_code=run_res.returncode,
            signal_num=sig,
            elapsed_s=total_elapsed,
            peak_rss_mb=peak_rss,
            stdout_tail=run_res.stdout[-400:],
            stderr_tail=run_res.stderr[-400:],
        )


def classify_parity(luna: RunResult, stage0: RunResult | None) -> str:
    if stage0 is None:
        return "n/a"
    if luna.ok and stage0.ok:
        return "match"
    if not luna.ok and not stage0.ok:
        return "both_fail"
    if stage0.ok and not luna.ok:
        return "regression"
    return "stage1_only_pass"


def parse_args(argv: list[str]) -> argparse.Namespace:
    p = argparse.ArgumentParser(description="Run migrated Stage-0 E2E suites on compiler-neo")
    p.add_argument("--luna", type=Path, default=Path("/tmp/luna-stage1"), help="Path to compiler-neo luna binary")
    p.add_argument("--stage0", type=Path, default=ROOT / "target" / "release" / "luna", help="Path to Stage-0 luna binary")
    p.add_argument("--sysroot", type=Path, default=ROOT / "library", help="Path to Flurry sysroot directory")
    p.add_argument("--cache-dir", type=Path, default=None, help="Shared compiler cache directory (default: isolated temp dir)")
    p.add_argument("--backend", choices=VALID_BACKENDS, default="native-both", help="Backend policy for build_* cases")
    p.add_argument("--group", action="append", default=None, help="Filter by case group directory (repeatable)")
    p.add_argument("--suite", action="append", default=None, help="Filter by suite JSON stem (repeatable)")
    p.add_argument("--filter", type=str, default=None, help="Regex filter over case id")
    p.add_argument("--compare-stage0", action="store_true", help="Differential mode: also run --stage0 and compare")
    p.add_argument("--as-stage0", action="store_true", help="Treat --luna as Stage-0 CLI (no --backend, dump --emit llvm, emit object + cc)")
    p.add_argument("--json-out", type=Path, default=None, help="Write full machine-readable results JSON")
    p.add_argument("--timeout", type=float, default=120.0, help="Per-invocation timeout in seconds")
    p.add_argument("--max-rss-mb", type=int, default=6144, help="Per-invocation process-tree RSS cap in MiB")
    p.add_argument("--min-avail-mb", type=int, default=4096, help="Min host MemAvailable MiB before launch")
    p.add_argument("--kill-avail-mb", type=int, default=2048, help="Kill child if host MemAvailable drops below this MiB")
    p.add_argument("--validate-only", action="store_true", help="Validate JSON schema and case counts without invoking luna")
    p.add_argument("--verbose", action="store_true", help="Print every passing case too")
    return p.parse_args(argv)


def print_summary(outcomes: list[CaseOutcome], compare_stage0: bool) -> None:
    by_suite: dict[tuple[str, str], list[CaseOutcome]] = {}
    by_group: dict[str, list[CaseOutcome]] = {}
    for o in outcomes:
        by_suite.setdefault((o.group, o.suite), []).append(o)
        by_group.setdefault(o.group, []).append(o)

    print("\n=== Per-Suite Summary ===")
    hdr = f"{'Group':<20} {'Suite':<44} {'Pass':>5} {'Fail':>5} {'Total':>6}"
    if compare_stage0:
        hdr += f" {'Regr':>5} {'Match':>5}"
    print(hdr)
    print("-" * len(hdr))
    for (grp, ste), items in sorted(by_suite.items()):
        passed = sum(1 for x in items if x.luna.ok)
        failed = len(items) - passed
        row = f"{grp:<20} {ste:<44} {passed:>5} {failed:>5} {len(items):>6}"
        if compare_stage0:
            regr = sum(1 for x in items if x.parity == "regression")
            match = sum(1 for x in items if x.parity == "match")
            row += f" {regr:>5} {match:>5}"
        print(row)

    print("\n=== Per-Group Summary ===")
    for grp, items in sorted(by_group.items()):
        passed = sum(1 for x in items if x.luna.ok)
        failed = len(items) - passed
        peak = max((x.luna.peak_rss_mb for x in items), default=0)
        extra = ""
        if compare_stage0:
            regr = sum(1 for x in items if x.parity == "regression")
            extra = f" regressions={regr}"
        print(f"  {grp:<22} pass={passed} fail={failed} total={len(items)} peak_rss={peak}MiB{extra}")

    total = len(outcomes)
    passed = sum(1 for x in outcomes if x.luna.ok)
    failed = total - passed
    print(f"\nTOTAL: {passed}/{total} passed, {failed} failed")


def detect_stage0_cli(luna_bin: Path, stage0_bin: Path, force_stage0: bool) -> bool:
    if force_stage0:
        return True
    try:
        if stage0_bin.exists() and luna_bin.resolve() == stage0_bin.resolve():
            return True
    except OSError:
        pass
    try:
        proc = subprocess.run(
            [str(luna_bin), "build", "--help"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=5.0,
            check=False,
        )
        help_text = proc.stdout + "\n" + proc.stderr
        return ("-Z <KEY" not in help_text) and ("--backend" not in help_text)
    except (OSError, subprocess.SubprocessError):
        return False


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    suites = discover_suites(CASES_DIR, args.group, args.suite)
    if not suites:
        print(f"No suites matched under {CASES_DIR}", file=sys.stderr)
        return 2

    all_errors: list[str] = []
    total_cases = 0
    for _grp, _stem, path, data in suites:
        all_errors.extend(validate_suite_doc(path, data))
        if isinstance(data, dict) and isinstance(data.get("cases"), list):
            total_cases += len(data["cases"])
    if all_errors:
        for e in all_errors:
            print(f"[schema-err] {e}", file=sys.stderr)
        return 2
    if args.validate_only:
        print(f"[validate-only] OK: {len(suites)} suites, {total_cases} cases valid")
        return 0

    if not args.luna.exists():
        print(f"Error: --luna binary not found: {args.luna}", file=sys.stderr)
        return 2
    if args.compare_stage0 and not args.stage0.exists():
        print(f"Error: --stage0 binary not found: {args.stage0}", file=sys.stderr)
        return 2

    regex = re.compile(args.filter) if args.filter else None
    temp_cache_ctx = None
    if args.cache_dir is None:
        temp_cache_ctx = tempfile.TemporaryDirectory(prefix="luna_s0suite_cache_")
        cache_dir = Path(temp_cache_ctx.name)
    else:
        cache_dir = args.cache_dir
        cache_dir.mkdir(parents=True, exist_ok=True)

    luna_is_stage0 = detect_stage0_cli(args.luna, args.stage0, args.as_stage0)

    outcomes: list[CaseOutcome] = []
    try:
        for grp, stem, _path, data in suites:
            for case in data["cases"]:
                cid = case["id"]
                if regex and not regex.search(cid):
                    continue
                mode = case["mode"]
                uses_opts = mode in ("build_run", "build_trap", "build_fail", "emit_ir", "c_abi_link")
                opt_list: list[int | None] = (
                    list(case.get("opt_levels", [0, 2])) if (uses_opts and args.backend != "check") else [None]
                )
                for opt in opt_list:
                    luna_res = execute_single(
                        args.luna,
                        case,
                        sysroot=args.sysroot,
                        cache_dir=cache_dir / ("stage0_primary" if luna_is_stage0 else "stage1"),
                        backend=args.backend,
                        opt_level=opt,
                        is_stage0=luna_is_stage0,
                        timeout_s=args.timeout,
                        max_rss_mb=args.max_rss_mb,
                        min_avail_mb=args.min_avail_mb,
                        kill_avail_mb=args.kill_avail_mb,
                    )
                    s0_res: RunResult | None = None
                    if args.compare_stage0:
                        s0_res = execute_single(
                            args.stage0,
                            case,
                            sysroot=args.sysroot,
                            cache_dir=cache_dir / "stage0",
                            backend=args.backend,
                            opt_level=opt,
                            is_stage0=True,
                            timeout_s=args.timeout,
                            max_rss_mb=args.max_rss_mb,
                            min_avail_mb=args.min_avail_mb,
                            kill_avail_mb=args.kill_avail_mb,
                        )
                    parity = classify_parity(luna_res, s0_res)
                    outcome = CaseOutcome(
                        group=grp,
                        suite=stem,
                        case_id=cid,
                        mode=mode,
                        opt_level=opt,
                        backend="stage0" if luna_is_stage0 else (resolve_backend_for_opt(args.backend, opt, False) or args.backend),
                        luna=luna_res,
                        stage0=s0_res,
                        parity=parity,
                    )
                    outcomes.append(outcome)
                    tag = "PASS" if luna_res.ok else "FAIL"
                    opt_s = f"-O{opt}" if opt is not None else "-"
                    if not luna_res.ok or args.verbose or parity == "regression":
                        print(
                            f"[{tag}] {grp}/{cid} ({mode} {opt_s} {outcome.backend}) "
                            f"{luna_res.elapsed_s:.2f}s rss={luna_res.peak_rss_mb}MiB "
                            f"parity={parity}: {luna_res.reason}"
                        )
    finally:
        if temp_cache_ctx is not None:
            temp_cache_ctx.cleanup()

    print_summary(outcomes, args.compare_stage0)

    if args.json_out is not None:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        payload = {
            "luna": str(args.luna),
            "stage0": str(args.stage0) if args.compare_stage0 else None,
            "backend": args.backend,
            "total": len(outcomes),
            "passed": sum(1 for o in outcomes if o.luna.ok),
            "failed": sum(1 for o in outcomes if not o.luna.ok),
            "outcomes": [asdict(o) for o in outcomes],
        }
        args.json_out.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")

    return 0 if all(o.luna.ok for o in outcomes) else 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
