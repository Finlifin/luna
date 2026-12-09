#!/usr/bin/env python3
"""Run Cargo through the shared cache manager, with bounded time, saved logs, and a filtered digest."""
from __future__ import annotations

import argparse
import json
import math
from pathlib import Path
import re
import sys

from process_tools import ROOT, run

DEFAULT_MAX_DIGEST_LINES = 160
WARNING_SUMMARY_RE = re.compile(r"^warning:\s+`([^`]+)`\s+\(([^)]+)\)\s+generated\s+(\d+)\s+warning")
CRATE_DIAG_START_RE = re.compile(r"^(error(?:\[[^\]]+\])?:|warning(?:\[[^\]]+\])?:)")
RUNNING_BINARY_RE = re.compile(r"^\s*Running\s+(.+)$")
FINISHED_RE = re.compile(r"^\s*Finished\s+(.+)$")
TEST_RESULT_RE = re.compile(r"^test result:\s+(.+)$")
TEST_FAILED_LINE_RE = re.compile(r"^test\s+.+\.\.\.\s+FAILED$")
PANIC_START_RE = re.compile(r"^thread\s+'[^']+'\s+(?:\(\d+\)\s+)?panicked\s+at\b")
CARGO_CACHE_ALERT_RE = re.compile(r"^cargo-cache:\s+(?:refusing|aborting|retrying|could not)")


def _selected_packages(cargo_tail: list[str]) -> set[str]:
    pkgs: set[str] = set()
    split = cargo_tail.index("--") if "--" in cargo_tail else len(cargo_tail)
    opts = cargo_tail[:split]
    i = 0
    while i < len(opts):
        arg = opts[i]
        if arg in {"-p", "--package"} and i + 1 < len(opts):
            pkgs.add(opts[i + 1])
            i += 2
            continue
        if arg.startswith("--package="):
            pkgs.add(arg.split("=", 1)[1])
        elif arg.startswith("-p") and len(arg) > 2:
            pkgs.add(arg[2:])
        i += 1
    return pkgs


def _read_text(path: Path) -> str:
    try:
        return path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return ""


def _split_rustc_blocks(stderr_lines: list[str]) -> tuple[list[list[str]], list[list[str]], list[str]]:
    """Split rustc/cargo stderr into (error_blocks, warning_blocks, other_lines)."""
    error_blocks: list[list[str]] = []
    warning_blocks: list[list[str]] = []
    other_lines: list[str] = []

    current: list[str] | None = None
    current_kind: str | None = None

    def flush() -> None:
        nonlocal current, current_kind
        if current is None:
            return
        if current_kind == "error":
            error_blocks.append(current)
        elif current_kind == "warning":
            warning_blocks.append(current)
        current = None
        current_kind = None

    for line in stderr_lines:
        if WARNING_SUMMARY_RE.match(line):
            flush()
            other_lines.append(line)
            continue
        if line.startswith("error: could not compile ") or line.startswith("error: aborting due to "):
            flush()
            other_lines.append(line)
            continue
        if line.startswith("error: test failed, to rerun pass ") or line.startswith("error: process didn't exit successfully"):
            flush()
            other_lines.append(line)
            continue
        match = CRATE_DIAG_START_RE.match(line)
        if match:
            flush()
            current_kind = "error" if match.group(1).startswith("error") else "warning"
            current = [line]
            continue
        if current is not None:
            # Diagnostic blocks continue on indented lines, `-->`, `|`, `= note:`, `= help:`, or blank separator lines
            # followed by `|`/`=`/`-->`. Flush on top-level cargo/test/panic banners.
            if (
                line.startswith("   Compiling ")
                or line.startswith("    Checking ")
                or line.startswith("    Finished ")
                or line.startswith("     Running ")
                or line.startswith("cargo-cache:")
                or PANIC_START_RE.match(line)
            ):
                flush()
                other_lines.append(line)
            elif line == "":
                current.append(line)
                flush()
            else:
                current.append(line)
            continue
        other_lines.append(line)

    flush()
    return error_blocks, warning_blocks, other_lines


def _extract_panic_blocks(stderr_lines: list[str]) -> list[list[str]]:
    """Extract thread panic blocks (e.g. from `--nocapture` test failures) from stderr."""
    blocks: list[list[str]] = []
    current: list[str] | None = None
    for line in stderr_lines:
        if PANIC_START_RE.match(line):
            if current is not None:
                blocks.append(current)
            current = [line]
            continue
        if current is not None:
            if (
                line.startswith("     Running ")
                or line.startswith("   Compiling ")
                or line.startswith("    Finished ")
                or line.startswith("error: test failed")
                or line.startswith("cargo-cache:")
            ):
                blocks.append(current)
                current = None
                continue
            current.append(line)
            if line == "" and len(current) >= 2:
                blocks.append(current)
                current = None
    if current is not None:
        blocks.append(current)
    return blocks


def _extract_stdout_failures(stdout_lines: list[str]) -> list[str]:
    """Extract `failures:` detail section from libtest stdout."""
    out: list[str] = []
    in_failures = False
    for line in stdout_lines:
        if line == "failures:":
            in_failures = True
            out.append(line)
            continue
        if in_failures:
            if TEST_RESULT_RE.match(line):
                in_failures = False
                continue
            out.append(line)
    return out


def _cap_lines(lines: list[str], limit: int, overflow_hint: str) -> list[str]:
    if limit <= 0 or len(lines) <= limit:
        return lines
    kept = lines[: max(1, limit - 1)]
    kept.append(f"... ({len(lines) - len(kept)} more lines truncated; {overflow_hint})")
    return kept


def format_digest(
    *,
    cargo_tail: list[str],
    code: int,
    directory: Path,
    show_warnings: bool = False,
    max_lines: int = DEFAULT_MAX_DIGEST_LINES,
) -> str:
    report_path = directory / "result.json"
    stdout_path = directory / "stdout.log"
    stderr_path = directory / "stderr.log"

    report: dict = {}
    if report_path.is_file():
        try:
            report = json.loads(report_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            report = {}

    status = report.get("status", "completed" if code == 0 else "failed")
    elapsed = report.get("elapsed_seconds")
    elapsed_str = f", {elapsed:.2f}s" if isinstance(elapsed, (int, float)) else ""
    verdict = "PASS" if code == 0 and status == "completed" else f"FAIL ({status})"

    subcommand = next((a for a in cargo_tail if not a.startswith("-")), "")
    selected_pkgs = _selected_packages(cargo_tail)

    stdout_text = _read_text(stdout_path)
    stderr_text = _read_text(stderr_path)
    stdout_lines = stdout_text.splitlines()
    stderr_lines = stderr_text.splitlines()

    error_blocks, warning_blocks, other_stderr = _split_rustc_blocks(stderr_lines)

    out: list[str] = [
        f"=== check.py: {verdict} (exit={code}{elapsed_str}) ===",
        f"logs: stdout={stdout_path} | stderr={stderr_path}",
    ]

    # Surface cargo-cache memory/quota alerts immediately.
    alerts = [ln for ln in other_stderr if CARGO_CACHE_ALERT_RE.match(ln)]
    for alert in alerts:
        out.append(alert)

    # Surface build completion line(s).
    finished = [ln.strip() for ln in other_stderr if FINISHED_RE.match(ln)]
    if finished:
        out.append(finished[-1])

    # Compact per-crate warning counts.
    crate_warnings: list[tuple[str, str, int]] = []
    for ln in other_stderr:
        m = WARNING_SUMMARY_RE.match(ln)
        if m:
            crate_warnings.append((m.group(1), m.group(2), int(m.group(3))))
    if crate_warnings:
        summary_parts = [f"{crate}({target}):{count}" for crate, target, count in crate_warnings]
        out.append("warnings: " + ", ".join(summary_parts))
    elif selected_pkgs and code == 0 and subcommand in {"check", "build", "test"}:
        out.append("warnings: 0")

    # Show full warnings if requested, or compact headers for explicitly targeted `-p` crates.
    if warning_blocks and show_warnings:
        warn_lines = [ln for block in warning_blocks for ln in block]
        out.append("--- warnings ---")
        out.extend(_cap_lines(warn_lines, max(20, max_lines // 2), f"full stderr: {stderr_path}"))
    elif warning_blocks and selected_pkgs:
        # Match warning blocks whose `-->` path touches a selected package directory (`compiler/<pkg>/`).
        pkg_prefixes = tuple(f"compiler/{p}/" for p in selected_pkgs)
        matched_headers: list[str] = []
        for block in warning_blocks:
            loc = next((ln.strip() for ln in block if "-->" in ln), "")
            if any(pref in loc for pref in pkg_prefixes):
                matched_headers.append(f"  {block[0]}  [{loc}]")
        if matched_headers:
            out.append(f"--- warnings in targeted packages ({', '.join(sorted(selected_pkgs))}) ---")
            out.extend(_cap_lines(matched_headers, 30, f"full stderr: {stderr_path}"))

    # Surface compile errors first (always highest priority!).
    if error_blocks:
        err_lines = [ln for block in error_blocks for ln in block]
        compile_tail = [ln for ln in other_stderr if ln.startswith("error: could not compile ")]
        err_lines.extend(compile_tail)
        out.append(f"--- compile errors ({len(error_blocks)} block(s)) ---")
        out.extend(_cap_lines(err_lines, max_lines, f"full stderr: {stderr_path}"))

    # Test summary & diagnostics.
    if subcommand == "test":
        running_bins = [ln.strip() for ln in other_stderr if RUNNING_BINARY_RE.match(ln)]
        test_results = [ln for ln in stdout_lines if TEST_RESULT_RE.match(ln)]
        failed_tests = [ln for ln in stdout_lines if TEST_FAILED_LINE_RE.match(ln)]

        if running_bins or test_results:
            out.append("--- test summary ---")
            if len(running_bins) == len(test_results) and running_bins:
                for rb, tr in zip(running_bins, test_results):
                    out.append(f"{rb} -> {tr}")
            else:
                for rb in running_bins:
                    out.append(rb)
                for tr in test_results:
                    out.append(tr)
            if failed_tests:
                out.append("failed cases:")
                for ft in failed_tests[:40]:
                    out.append(f"  {ft}")
                if len(failed_tests) > 40:
                    out.append(f"  ... ({len(failed_tests) - 40} more failed tests)")

        if code != 0 and not error_blocks:
            # Show failure output from both stdout (captured) and stderr (`--nocapture` panics).
            failure_lines: list[str] = []
            stdout_fail = _extract_stdout_failures(stdout_lines)
            if stdout_fail:
                failure_lines.extend(stdout_fail)
            panic_blocks = _extract_panic_blocks(stderr_lines)
            for block in panic_blocks:
                failure_lines.extend(block)
            if not failure_lines:
                # Fallback: tail of stdout + non-warning stderr.
                if stdout_lines:
                    failure_lines.append("[stdout tail]")
                    failure_lines.extend(stdout_lines[-40:])
                if other_stderr:
                    failure_lines.append("[stderr tail]")
                    failure_lines.extend(other_stderr[-40:])
            if failure_lines:
                out.append("--- failure details ---")
                out.extend(_cap_lines(failure_lines, max_lines, f"full logs: {stdout_path} / {stderr_path}"))
        elif code == 0 and stdout_lines:
            # Surface interesting `--nocapture` output lines (skipping plain `test foo ... ok` boilerplate if noisy).
            extra_stdout = [
                ln
                for ln in stdout_lines
                if ln.strip()
                and not ln.startswith("running ")
                and not TEST_RESULT_RE.match(ln)
                and not (ln.startswith("test ") and (ln.endswith("... ok") or ln.endswith("... ignored")))
            ]
            if extra_stdout:
                out.append("--- test output ---")
                out.extend(_cap_lines(extra_stdout, min(max_lines, 80), f"full stdout: {stdout_path}"))
    elif subcommand in {"run", "fmt"} or status in {"timeout", "interrupted", "evidence-error", "unavailable"}:
        if stdout_lines:
            out.append("--- stdout ---")
            out.extend(_cap_lines(stdout_lines[-max_lines:], max_lines, f"full stdout: {stdout_path}"))
        if code != 0 and not error_blocks and other_stderr:
            out.append("--- stderr ---")
            out.extend(_cap_lines(other_stderr[-min(max_lines, 60) :], min(max_lines, 60), f"full stderr: {stderr_path}"))
    elif code != 0 and not error_blocks:
        tail = other_stderr[-40:] or stderr_lines[-40:]
        if tail:
            out.append("--- stderr tail ---")
            out.extend(tail)

    return "\n".join(out) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--timeout", type=float, default=900)
    parser.add_argument(
        "--no-fmt",
        action="store_true",
        help="Skip automatic formatting of modified Rust files before Cargo runs",
    )
    parser.add_argument(
        "--quiet-digest",
        action="store_true",
        help="Print only the process_tools JSON status lines without the filtered summary digest",
    )
    parser.add_argument(
        "--show-warnings",
        action="store_true",
        help="Include full compiler warning blocks in the summary digest",
    )
    parser.add_argument(
        "--max-lines",
        type=int,
        default=DEFAULT_MAX_DIGEST_LINES,
        help="Maximum lines per digest section (default: 160)",
    )
    parser.add_argument("cargo_args", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    tail = args.cargo_args
    if tail[:1] == ["--"]:
        tail = tail[1:]
    skip_fmt = args.no_fmt
    while tail[:1] == ["--no-fmt"]:
        skip_fmt = True
        tail = tail[1:]
    if not tail or tail[0] not in {"test", "check", "build", "run", "clean", "fmt"}:
        parser.error("supply -- test|check|build|run|clean|fmt and Cargo arguments")
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("--timeout must be positive")
    cargo_tail = ["--no-fmt", *tail] if skip_fmt else tail
    code, directory = run(
        [sys.executable, "-B", str(ROOT / "development/cargo.py"), *cargo_tail],
        timeout=args.timeout,
        label="cargo",
    )
    if not args.quiet_digest:
        sys.stdout.write(
            format_digest(
                cargo_tail=tail,
                code=code,
                directory=directory,
                show_warnings=args.show_warnings,
                max_lines=max(10, args.max_lines),
            )
        )
        sys.stdout.flush()
    return code


if __name__ == "__main__":
    sys.exit(main())
