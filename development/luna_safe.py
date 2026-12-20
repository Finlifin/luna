#!/usr/bin/env python3
"""Memory-capped, concurrency-bounded wrapper for running ./target/release/luna.

Usage:
    python3 -B development/luna_safe.py [--max-rss-mib 6144] [--min-avail-mib 6144] \
        [--kill-avail-mib 4096] [--timeout 600] [--max-jobs 2] [--luna-bin PATH] \
        [--] <luna-subcommand> [luna-args...]

Guarantees:
1. Serializes heavy `luna` invocations via a shared flock so concurrent callers
   cannot amplify host RAM pressure.
2. Requires host `MemAvailable >= --min-avail-mib` (default 6144 MiB) before launch.
3. Caps `-j` / `--jobs` to `--max-jobs` (default 2) and injects `-j 1` for
   `check`/`build`/`test`/`run` when no `-j` flag is provided.
4. Runs a 0.25s live watchdog that terminates the entire process group with SIGKILL
   if process-tree VmRSS exceeds `--max-rss-mib` (default 6144 MiB), if host
   `MemAvailable` drops below `--kill-avail-mib` (default 4096 MiB), or if `--timeout`
   (default 600s) elapses.
"""
from __future__ import annotations

import argparse
import fcntl
import os
from pathlib import Path
import resource
import signal
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_LUNA_BIN = ROOT / "target" / "release" / "luna"
LOCK_DIR = Path("/tmp/luna-dev-002")
LOCK_PATH = LOCK_DIR / "luna-safe.lock"
MEMINFO_PATH = Path("/proc/meminfo")
POLL_INTERVAL_S = 0.25
JOB_SUBCOMMANDS = frozenset({"check", "build", "test", "run"})


def mem_available_mib() -> int:
    try:
        with MEMINFO_PATH.open("r", encoding="utf-8") as handle:
            for line in handle:
                if line.startswith("MemAvailable:"):
                    return int(line.split()[1]) // 1024
    except OSError:
        return 0
    return 0


def tree_rss_mib(root_pid: int) -> int:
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
    return total_kb // 1024


def clamp_jobs_args(luna_args: list[str], max_jobs: int) -> list[str]:
    out: list[str] = []
    saw_jobs = False
    subcmd = luna_args[0] if luna_args else ""
    passthrough = False
    i = 0
    while i < len(luna_args):
        arg = luna_args[i]
        if passthrough:
            out.append(arg)
            i += 1
            continue
        if arg == "--":
            passthrough = True
            out.append(arg)
            i += 1
            continue
        if arg in ("-j", "--jobs") and i + 1 < len(luna_args):
            saw_jobs = True
            try:
                val = int(luna_args[i + 1])
                clamped = max(1, min(val, max_jobs))
                if clamped != val:
                    print(
                        f"[luna-safe] clamping {arg} {val} -> {clamped} (max_jobs={max_jobs})",
                        file=sys.stderr,
                    )
                out.extend([arg, str(clamped)])
            except ValueError:
                out.extend([arg, luna_args[i + 1]])
            i += 2
            continue
        if arg.startswith("--jobs="):
            saw_jobs = True
            raw = arg.split("=", 1)[1]
            try:
                val = int(raw)
                clamped = max(1, min(val, max_jobs))
                if clamped != val:
                    print(
                        f"[luna-safe] clamping {arg} -> --jobs={clamped} (max_jobs={max_jobs})",
                        file=sys.stderr,
                    )
                out.append(f"--jobs={clamped}")
            except ValueError:
                out.append(arg)
            i += 1
            continue
        if arg.startswith("-j") and len(arg) > 2 and arg[2:].isdigit():
            saw_jobs = True
            val = int(arg[2:])
            clamped = max(1, min(val, max_jobs))
            if clamped != val:
                print(
                    f"[luna-safe] clamping {arg} -> -j{clamped} (max_jobs={max_jobs})",
                    file=sys.stderr,
                )
            out.append(f"-j{clamped}")
            i += 1
            continue
        out.append(arg)
        i += 1
    if not saw_jobs and subcmd in JOB_SUBCOMMANDS:
        insert_at = out.index("--") if "--" in out else len(out)
        out[insert_at:insert_at] = ["-j", "1"]
    return out


def parse_args(argv: list[str]) -> tuple[argparse.Namespace, list[str]]:
    parser = argparse.ArgumentParser(add_help=True)
    parser.add_argument(
        "--max-rss-mib",
        type=int,
        default=int(os.environ.get("LUNA_SAFE_MAX_RSS_MIB", "6144")),
    )
    parser.add_argument(
        "--min-avail-mib",
        type=int,
        default=int(os.environ.get("LUNA_SAFE_MIN_AVAIL_MIB", "6144")),
    )
    parser.add_argument(
        "--kill-avail-mib",
        type=int,
        default=int(os.environ.get("LUNA_SAFE_KILL_AVAIL_MIB", "4096")),
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=float(os.environ.get("LUNA_SAFE_TIMEOUT", "600")),
    )
    parser.add_argument(
        "--max-jobs",
        type=int,
        default=int(os.environ.get("LUNA_SAFE_MAX_JOBS", "2")),
    )
    parser.add_argument("--luna-bin", type=Path, default=DEFAULT_LUNA_BIN)
    parser.add_argument("--no-lock", action="store_true")
    parser.add_argument("--quiet-summary", action="store_true")
    ns, rest = parser.parse_known_args(argv)
    if rest and rest[0] == "--":
        rest = rest[1:]
    return ns, rest


def main(argv: list[str]) -> int:
    ns, luna_args = parse_args(argv)
    if not luna_args:
        print("usage: luna_safe.py [options] [--] <luna-subcommand> [args...]", file=sys.stderr)
        return 2
    if not ns.luna_bin.exists():
        print(f"[luna-safe] error: luna binary not found: {ns.luna_bin}", file=sys.stderr)
        return 127

    lock_file = None
    if not ns.no_lock:
        LOCK_DIR.mkdir(parents=True, exist_ok=True)
        lock_file = LOCK_PATH.open("a+", encoding="utf-8")
        try:
            fcntl.flock(lock_file.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            print("[luna-safe] waiting for shared luna-safe.lock...", file=sys.stderr)
            fcntl.flock(lock_file.fileno(), fcntl.LOCK_EX)

    try:
        avail = mem_available_mib()
        if avail < ns.min_avail_mib:
            print(
                f"[luna-safe] ABORT: MemAvailable={avail} MiB < min {ns.min_avail_mib} MiB",
                file=sys.stderr,
            )
            return 99

        cmd = [str(ns.luna_bin)] + clamp_jobs_args(luna_args, max(1, ns.max_jobs))
        t0 = time.monotonic()
        proc = subprocess.Popen(cmd, start_new_session=True)
        peak_rss = 0
        kill_reason: str | None = None
        try:
            while proc.poll() is None:
                elapsed = time.monotonic() - t0
                rss = tree_rss_mib(proc.pid)
                avail = mem_available_mib()
                if rss > peak_rss:
                    peak_rss = rss
                if rss > ns.max_rss_mib:
                    kill_reason = (
                        f"process-tree RSS {rss} MiB exceeded cap {ns.max_rss_mib} MiB"
                    )
                    break
                if avail < ns.kill_avail_mib:
                    kill_reason = (
                        f"host MemAvailable {avail} MiB dropped below {ns.kill_avail_mib} MiB"
                    )
                    break
                if elapsed > ns.timeout:
                    kill_reason = f"timeout {ns.timeout:.1f}s exceeded"
                    break
                time.sleep(POLL_INTERVAL_S)
        finally:
            if proc.poll() is None:
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except OSError:
                    pass
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    pass

        elapsed = time.monotonic() - t0
        child_ru_mib = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss // 1024
        if child_ru_mib > peak_rss:
            peak_rss = child_ru_mib
        if kill_reason is not None:
            print(
                f"[luna-safe] KILLED after {elapsed:.2f}s (peak_rss={peak_rss} MiB): {kill_reason}",
                file=sys.stderr,
            )
            return 137 if "RSS" in kill_reason or "MemAvailable" in kill_reason else 124
        if not ns.quiet_summary:
            print(
                f"[luna-safe] exit={proc.returncode} elapsed={elapsed:.2f}s peak_rss={peak_rss} MiB",
                file=sys.stderr,
            )
        return proc.returncode
    finally:
        if lock_file is not None:
            try:
                fcntl.flock(lock_file.fileno(), fcntl.LOCK_UN)
                lock_file.close()
            except OSError:
                pass


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
