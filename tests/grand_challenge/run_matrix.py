#!/usr/bin/env python3
"""Check the Grand Challenge catalog, run native tests and compare executable results."""
from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib

if __package__:
    from .artifact import inspect_elf, inspect_macho
    from .feature_scan import scan, suite_calls, uses_simd
else:
    from artifact import inspect_elf, inspect_macho
    from feature_scan import scan, suite_calls, uses_simd

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
SAFE = ROOT / "development/luna_safe.py"
sys.path.insert(0, str(ROOT / "development"))
from luna_slots import SLOTS  # noqa: E402
ARCHES = ("x86_64", "aarch64")
BACKENDS = {"tpde": 0, "max-opt": 3, "llvm": 2}
DIGEST = re.compile("[0-9a-f]{64}")
ALL_IDS = {f"DS-{i:02}" for i in range(1, 51)} | {f"ALG-{i:03}" for i in range(1, 101)}


@dataclass(frozen=True)
class Case:
    key: str
    package: str
    wave: int
    features: frozenset[str]
    reject_escape: bool = False

    @property
    def source(self):
        return HERE / self.package / "src" / self.key.lower().replace("-", "_")


def catalog():
    cases = {}
    groups = tomllib.loads((HERE / "challenges.toml").read_text())
    for group, entries in groups.items():
        for key, row in entries.items():
            features = frozenset(row["features"]) | {"F01", "F12"}
            if key in cases or row["wave"] not in range(1, 6) or not features <= {
                f"F{i:02}" for i in range(1, 15)
            }:
                raise ValueError(f"invalid or duplicate catalog entry {key}")
            escape = row.get("reject_escape", False)
            if not isinstance(escape, bool) or (escape and "F06" not in features):
                raise ValueError(f"invalid callback escape requirement for {key}")
            cases[key] = Case(key, group, row["wave"], features, escape)
    if len(groups) != 17 or cases.keys() != ALL_IDS:
        raise ValueError("catalog must cover all 150 IDs across 17 packages")
    return cases


def check_output(stdout: bytes, expected: dict[str, str]):
    """Require the exact ID set and byte order. Never update goldens during a run."""
    if not expected or any(not isinstance(v, str) or not DIGEST.fullmatch(v) for v in expected.values()):
        raise ValueError("invalid or missing golden digest")
    canonical = "".join(f"{key} {expected[key]}\n" for key in sorted(expected)).encode("ascii")
    if stdout != canonical:
        raise ValueError(f"unexpected stdout, expected {canonical!r}, received {stdout[:1024]!r}")


def invoke(binary, *args, timeout=240, env=None, expected_exit=0):
    # Timeouts and memory supervision start after host-wide slot admission.
    cmd = [sys.executable, "-B", SAFE, "--max-jobs", "1", "--timeout", str(timeout),
           "--luna-bin", binary, "--", *args]
    # Requeue only refusals before launch. A failed test or watchdog kill
    # is a result, never an invitation to rerun a potentially faulty binary.
    deadline = time.monotonic() + timeout
    delay = 1
    while True:
        result = subprocess.run(cmd, cwd=ROOT, stdin=subprocess.DEVNULL, capture_output=True, env=env)
        if (result.returncode != 99 or b"[luna-safe] ABORT: MemAvailable=" not in result.stderr
                or b"[luna-safe] exit=" in result.stderr or time.monotonic() + delay > deadline):
            break
        time.sleep(delay)
        delay = min(10, delay * 2)
    if result.returncode != expected_exit:
        diagnostic = (result.stderr + result.stdout).decode(errors="replace")
        # The first mismatch may follow a long list of passing tests.
        excerpt = diagnostic[:4000]
        if len(diagnostic) > len(excerpt):
            for line in diagnostic.splitlines():
                if "gc-witness " in line and line not in excerpt:
                    excerpt += "\n" + line
        raise ValueError(f"{binary} {args[0]} exit {result.returncode}\n{excerpt}")
    return result.stdout, result.stderr.decode(errors="replace")


def check_tests(stage0, package, cache):
    output, _ = invoke(stage0, "test", HERE / package, "--sysroot", "library", "--cache-dir", cache)
    if not re.search(rb"test result: ok\. [1-9][0-9]* passed; 0 failed; 0 filtered out", output):
        raise ValueError(f"{package} did not execute a complete native test suite: {output[-400:]!r}")
    summary = output.decode().splitlines()[-1]
    print(package, summary, flush=True)
    return summary


def pipeline_blocker(stage0, cache):
    probe = ROOT / "issues/0466-local-pipeline-profile-rejected-as-unknown-attribute/repro.fl"
    stdout, stderr = invoke(stage0, "check", probe, "--sysroot", "library", "--cache-dir", cache,
                            expected_exit=1)
    log = stderr + stdout.decode(errors="replace")
    if (re.findall(r"^\[(E[0-9]+)\]", log, re.MULTILINE) != ["E2001"]
            or "unknown reserved attribute key `__flurry_pipeline_profile`" not in log
            or f"{probe}:1:2" not in log):
        raise ValueError(f"cannot reproduce F13 pipeline blocker: {log[:1000]}")
    return "E2001 __flurry_pipeline_profile"


def check_features(stage0, case, deferred=None):
    files = sorted(case.source.rglob("*.fl"))
    dumps = [invoke(stage0, "dump", f, "--emit", "ast", "--sysroot", "library")[0].decode()
             for f in files]
    missing = case.features - scan(dumps)
    calls = {"check_allocators", "check_oracle"} - suite_calls(dumps)
    if deferred is not None and missing == {"F13"} and not calls and uses_simd(dumps):
        deferred[case.key] = ["F13"]
        return sorted(case.features - missing)
    if missing or calls:
        raise ValueError(f"missing AST evidence {sorted(missing | calls)}")
    return sorted(case.features)


def check_owner_rejection(stage0, case, cache):
    fixture = HERE / case.package / "reject" / case.source.name
    return check_rejection(stage0, fixture, cache, "E2237", "Id<_> == Id<_>")


def check_linear_rejection(stage0, case, cache):
    fixture = HERE / case.package / "reject" / (case.source.name + "_linear")
    return check_rejection(stage0, fixture, cache, "E7409", "must be consumed exactly once")


def rejection_log(stage0, fixture, cache):
    if not (fixture / "package.fl").is_file():
        raise ValueError(f"missing rejection fixture {fixture}")
    stdout, stderr = invoke(stage0, "check", fixture, "--sysroot", "library", "--cache-dir", cache,
                            expected_exit=1)
    return stderr + stdout.decode(errors="replace")


def check_escape_rejection(stage0, case, cache):
    fixture = HERE / case.package / "reject" / (case.source.name + "_escape")
    log = rejection_log(stage0, fixture, cache)
    errors = re.split(r"(?=^\[E[0-9]+\])", log, flags=re.MULTILINE)[1:]
    expected = {"E7306": ["cannot prove `nonescaping_args` for argument",
                          "cannot prove callback satisfies `nonescaping_args(itself)`"],
                "E7304": ["returning a view borrowed from parameter"]}
    source = str(fixture / "src/main.fl")
    codes = []
    for error in errors:
        title, _, body = error.partition("\n")
        code = title[1:title.index("]")]
        message = next((s for s in expected.get(code, ()) if s in title), None)
        if not message or not re.search(re.escape(source) + r":\d+:\d+", body):
            raise ValueError(f"unexpected escape diagnostic at {fixture}: {error[:1000]}")
        expected[code].remove(message)
        codes.append(code)
    if any(expected.values()):
        raise ValueError(f"missing callback escape diagnostics at {fixture}: {expected}")
    return sorted(codes)


def check_rejection(stage0, fixture, cache, expected, message):
    log = rejection_log(stage0, fixture, cache)
    codes = re.findall(r"^\[(E[0-9]+)\]", log, re.MULTILINE)
    if (codes != [expected] or message not in log
            or str(fixture / "src/main.fl") not in log):
        raise ValueError(f"expected only {expected} ({message}) at {fixture}, received {log[:2000]}")
    return codes[0]


def native_run(compiler, package, backend, arch, expected, work, sysroot, macos_host=None):
    label = f"{package}-{arch}-{backend}"
    folder = work / label
    folder.mkdir()
    exe = folder / "suite"
    cross = arch != platform.machine()
    options = [] if backend == "stage0" else ["--backend", backend, "--opt-level", str(BACKENDS[backend])]
    darwin = arch == "aarch64" and macos_host is not None
    env = None
    if darwin:
        options.extend(["--target", "aarch64-apple-darwin", "--target-cpu", "apple-m1"])
        env = dict(os.environ, ZIG_GLOBAL_CACHE_DIR=str(work / "zig-global"),
                   ZIG_LOCAL_CACHE_DIR=str(folder / "zig-local"))
    elif cross:
        options.extend(["--target", f"{arch}-unknown-linux-gnu"])
    _, build_log = invoke(compiler, "build", HERE / package, "--sysroot", "library",
                          "--cache-dir", folder / "cache", *options, "-o", exe, env=env)
    if darwin:
        audit = inspect_macho(exe)
        stdout, run_log = invoke(sys.executable, "-B", HERE / "macos_runner.py",
                                 macos_host, exe, timeout=90)
        check_output(stdout, expected)
        return {"package": package, "backend": backend, "isa": arch, "macho": audit,
                "execution": "macos-native", "build": build_log.strip(),
                "run": run_log.strip(), "stdout": stdout.decode()}
    audit = inspect_elf(exe, arch)
    command = [exe]
    if cross:
        qemu = shutil.which(f"qemu-{arch}")
        if not qemu:
            raise ValueError(f"qemu-{arch} unavailable")
        command = [qemu, "-L", sysroot or f"/usr/{arch}-linux-gnu", exe]
    # env executes the child unchanged and lets luna_safe supervise no-argument binaries.
    stdout, run_log = invoke("/usr/bin/env", *command, timeout=90)
    check_output(stdout, expected)
    return {"package": package, "backend": backend, "isa": arch, "elf": audit,
            "execution": "linux-qemu" if cross else "linux-native",
            "build": build_log.strip(), "run": run_log.strip(), "stdout": stdout.decode()}


def pin_compiler(source: Path, dest: Path):
    """Isolate every lane from concurrent rebuilds of a shared compiler."""
    source = source.resolve(strict=True)
    if not source.is_file() or not os.access(source, os.X_OK):
        raise ValueError(f"not an executable compiler: {source}")
    with source.open("rb") as src, dest.open("xb") as out:
        before = os.fstat(src.fileno())
        shutil.copyfileobj(src, out)
        after = os.fstat(src.fileno())
        if (before.st_size, before.st_mtime_ns) != (after.st_size, after.st_mtime_ns):
            raise ValueError(f"compiler changed during copy: {source}")
    dest.chmod(0o500)
    with dest.open("rb") as pinned:
        digest = hashlib.file_digest(pinned, "sha256").hexdigest()
    return {"source": str(source), "snapshot": dest.name, "sha256": digest}


def lanes(scope, host, stage0, stage1):
    arches = ARCHES if scope in ("full", "stage0-cross") else [host]
    for arch in arches:
        yield stage0, "stage0", arch
        if scope in ("host", "full"):
            for backend in BACKENDS:
                yield stage1, backend, arch


def main():
    cases = catalog()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stage0", type=Path, required=True)
    parser.add_argument("--stage1", type=Path)
    parser.add_argument("--scope", choices=("stage0", "stage0-cross", "host", "full"), default="full")
    parser.add_argument("--available", action="store_true",
                        help="Explicit partial run, require every implemented case in selected packages")
    parser.add_argument("--defer-f13", action="store_true",
                        help="Stage-0 partial run: report absent pipeline attributes separately "
                             "only after reproducing E2001 and checking Simd use")
    selection = parser.add_mutually_exclusive_group()
    selection.add_argument("--package", choices=sorted({c.package for c in cases.values()}), action="append")
    selection.add_argument("--case", choices=sorted(cases), action="append", metavar="ID",
                           help="Check features for specific IDs and test their whole packages")
    guest = parser.add_mutually_exclusive_group()
    guest.add_argument("--macos-host", help="Run the ARM64 lane on a trusted Apple Silicon SSH host")
    guest.add_argument("--qemu-root", type=Path, help="QEMU guest sysroot (default /usr/<guest>-linux-gnu)")
    parser.add_argument("--test-cache", type=Path, help="Reuse a Stage-0 native test cache between runs")
    parser.add_argument("--out", type=Path, help="New directory for binaries, metrics and diagnostics")
    args = parser.parse_args()
    if args.defer_f13 and args.scope != "stage0":
        parser.error("--defer-f13 requires --scope stage0")
    if args.case and args.available:
        parser.error("explicit --case IDs must exist, omit --available")
    if args.scope in ("host", "full") and not args.stage1:
        parser.error("--stage1 is required for host and full matrix checks")
    host = platform.machine()
    if args.macos_host is not None and (not args.macos_host or host != "x86_64"
                                       or args.scope not in ("full", "stage0-cross")):
        parser.error("--macos-host requires an x86_64 host and a cross-architecture scope")
    if host not in ARCHES:
        parser.error(f"unsupported host {host}")
    if args.out:
        work = args.out.resolve()
        work.mkdir(parents=True, exist_ok=False)
    else:
        work = Path(tempfile.mkdtemp(prefix="grand-challenge-"))
    print(f"scope={args.scope} artifacts={work}", flush=True)
    stage0 = work / "stage0"
    stage1 = work / "stage1" if args.scope in ("host", "full") else None
    try:
        compilers = {"stage0": pin_compiler(args.stage0, stage0)}
        if stage1:
            compilers["stage1"] = pin_compiler(args.stage1, stage1)
    except (OSError, ValueError) as exc:
        parser.error(str(exc))
    golden = tomllib.loads((HERE / "golden_digests.toml").read_text())
    selected = [c for c in cases.values() if (not args.package or c.package in args.package)
                and (not args.case or c.key in args.case)]
    missing = [c.key for c in selected if not (c.source / "mod.fl").is_file()]
    failures = []
    reports = []
    tests, features, rejections, linear, escapes = {}, {}, {}, {}, {}
    if args.available:
        selected = [c for c in selected if c.key not in missing]
        print(f"Partial run: {len(selected)} selected, {len(missing)} not implemented", flush=True)
        if not selected:
            failures.append("no challenges available")
    elif missing:
        failures.append(f"{len(missing)} unimplemented challenges: {', '.join(missing)}")
    packages = sorted({c.package for c in selected if c.key not in missing})
    cache = args.test_cache.resolve() if args.test_cache else work / "stage0-cache"
    deferred, blocker = {}, None
    if args.defer_f13 and any("F13" in c.features and c.key not in missing for c in selected):
        try:
            blocker = pipeline_blocker(stage0, cache)
        except (OSError, ValueError) as exc:
            failures.append(str(exc))
    try:
        tests["gc_harness"] = check_tests(stage0, "gc_harness", cache)
    except (OSError, ValueError) as exc:
        failures.append(f"gc_harness: {exc}")
    # Test and rejection commands share one Stage-0 cache. Only build
    # lanes with private output directories can run concurrently.
    package_goldens = {}
    for package in packages:
        members = [c for c in selected if c.package == package and c.key not in missing]
        for case in members:
            try:
                features[case.key] = check_features(stage0, case, deferred if blocker else None)
            except (OSError, ValueError) as exc:
                failures.append(f"{case.key}: {exc}")
            try:
                if "F02" in case.features:
                    rejections[case.key] = check_owner_rejection(stage0, case, cache)
                if case.reject_escape:
                    escapes[case.key] = check_escape_rejection(stage0, case, cache)
                if "F07" in case.features:
                    linear[case.key] = check_linear_rejection(stage0, case, cache)
            except (OSError, ValueError) as exc:
                failures.append(f"{case.key}: {exc}")
        try:
            tests[package] = check_tests(stage0, package, cache)
        except (OSError, ValueError) as exc:
            failures.append(f"{package}: {exc}")
        # Focused checks still run the package entry point and must validate
        # every implemented sibling even when its AST is out of scope.
        outputs = [c.key for c in cases.values()
                   if c.package == package and (c.source / "mod.fl").is_file()]
        absent = [key for key in outputs if key not in golden]
        if absent:
            failures.append(f"missing golden digests {absent}")
            continue
        package_goldens[package] = {key: golden[key] for key in outputs}
    with ThreadPoolExecutor(max_workers=len(SLOTS)) as pool:
        tasks = {
            pool.submit(native_run, compiler, package, backend, arch,
                        expected, work, args.qemu_root, args.macos_host): f"{package}/{arch}/{backend}"
            for compiler, backend, arch in lanes(args.scope, host, stage0, stage1)
            for package, expected in package_goldens.items()
        }
        for task in as_completed(tasks):
            try:
                report = task.result()
                reports.append(report)
                artifact = report["macho"] if "macho" in report else report["elf"]
                print(tasks[task], report["execution"], artifact["text_bytes"], "text bytes", flush=True)
            except (OSError, ValueError) as exc:
                failures.append(f"{tasks[task]}: {exc}")
    summary = {"compilers": compilers, "scope": args.scope, "partial": args.available or bool(args.case) or bool(deferred),
               "deferred_features": deferred, "pipeline_blocker": blocker,
               "unimplemented": missing,
               "tests": tests, "features": features, "owner_rejections": rejections,
               "linear_rejections": linear, "escape_rejections": escapes,
               "selected": [c.key for c in selected],
               "reports": sorted(reports, key=lambda r: (r["package"], r["isa"], r["backend"])),
               "failures": sorted(failures)}
    (work / "matrix.json").write_text(json.dumps(summary, indent=2) + "\n")
    if deferred:
        print(f"Partial run: {blocker}, deferred F13 for {sorted(deferred)}", flush=True)
    for failure in failures:
        print(failure, file=sys.stderr)
    return int(bool(failures))


if __name__ == "__main__":
    sys.exit(main())
