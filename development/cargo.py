#!/usr/bin/env python3
"""Bounded local Cargo cache; run from any directory, without shell expansion.

Usage: python3 development/cargo.py [--no-fmt] test -p luna --test execution
       python3 development/cargo.py run -p luna -- input.fl --emit nir
       python3 development/cargo.py fmt [--check] [--all | paths...]
       python3 development/cargo.py clean

Before `build`, `check`, `test`, or `run`, modified `.rs` files in git status
are automatically formatted via `development/rust_fmt.py` (`rustfmt.toml` plus
item-level blank-line separation, ignoring configured fragment files). Pass
`--no-fmt` or set `LUNA_SKIP_AUTO_FMT=1` to bypass automatic formatting.

Only target/cargo is cleaned. Source files, Cargo.lock, and the
registry/download cache are never cleanup targets. Builds and cleanup share
one lock; use this entrypoint instead of concurrent direct Cargo commands.
Builds allow up to 100% CPU (`CARGO_BUILD_JOBS`, `CODEGEN_UNITS`, and
memory-bounded `RUST_TEST_THREADS`), while enforcing a 90% host RAM ceiling
both pre-launch and via a live runtime watchdog that terminates the Cargo
process group if `MemAvailable` drops below the reserve threshold.

After an observed storage failure, retain a soft cache cap at 75% of the
pre-cleanup target footprint (64 MiB minimum, never above the current cap).
The default is 128 GiB. The cap lives in target/cargo-cache-limit,
outside Cargo's cleanup scope. Remove that local file after increasing the
environment's quota to return to the default. It is a headroom heuristic, not
a measurement or guarantee of available quota; unrelated disk usage can still
cause failures. Evidence forwarding errors still never replay completed work.
"""
from __future__ import annotations

import errno
import fcntl
import importlib.util
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import threading
import tempfile
import tomllib

def shared_cache_root(root: Path) -> Path:
    git_entry = root / ".git"
    if git_entry.is_file():
        try:
            proc = subprocess.run(
                ["git", "rev-parse", "--path-format=absolute", "--git-common-dir"],
                cwd=root,
                check=True,
                text=True,
                capture_output=True,
            )
            common_dir = Path(proc.stdout.strip())
            if common_dir.name == ".git" and common_dir.parent.is_dir():
                return common_dir.parent.resolve()
        except (OSError, subprocess.CalledProcessError):
            pass
    return root


ROOT = Path(__file__).resolve().parent.parent
TARGET = shared_cache_root(ROOT) / "target" / "cargo"
MAX_CACHE = 128 * 1024**3
MIN_CACHE = 64 * 1024**2
MIN_FREE = 2 * 1024**3
DEFAULT_MAX_MEM_PERCENT = 90
MIN_AVAILABLE_MEM_FLOOR = 1024**3
TEST_THREAD_MEM_BYTES = 2 * 1024**3
MEMORY_POLL_INTERVAL = 0.25
MEMINFO_PATH = Path("/proc/meminfo")
REBUILDABLE_PACKAGES = ("fcu_elab", "luna")
SPACE_ERRORS = ("quota exceeded", "no space left on device", "os error 122", "os error 28")
SPACE_ERRNOS = (errno.EDQUOT, errno.ENOSPC)
TRUTHY_FLAGS = frozenset({"1", "true", "yes", "on"})
FALSY_FLAGS = frozenset({"0", "false", "no", "off"})


def diagnostic(message: str) -> None:
    # Cache recovery must still run when the evidence destination is full.
    try:
        print(message, file=sys.stderr, flush=True)
    except OSError:
        pass


def load_rust_fmt():
    module_name = "luna_rust_fmt"
    existing = sys.modules.get(module_name)
    if existing is not None:
        return existing
    rust_fmt_path = Path(__file__).resolve().with_name("rust_fmt.py")
    spec = importlib.util.spec_from_file_location(module_name, rust_fmt_path)
    if spec is None or spec.loader is None:
        raise ImportError(f"cannot load {rust_fmt_path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[module_name] = module
    try:
        spec.loader.exec_module(module)
    except Exception:
        sys.modules.pop(module_name, None)
        raise
    return module


def split_runner_flags(arguments: list[str]) -> tuple[bool, list[str]]:
    skip_fmt = False
    index = 0
    while index < len(arguments) and arguments[index] == "--no-fmt":
        skip_fmt = True
        index += 1
    return skip_fmt, arguments[index:]


def should_skip_auto_fmt(skip_flag: bool, env: dict[str, str]) -> bool:
    if skip_flag:
        return True
    skip_env = env.get("LUNA_SKIP_AUTO_FMT", "").strip().lower()
    if skip_env in TRUTHY_FLAGS:
        return True
    auto_env = env.get("LUNA_AUTO_FMT", "").strip().lower()
    if auto_env in FALSY_FLAGS:
        return True
    return False


def cargo_arguments(arguments: list[str], target: Path) -> list[str]:
    _, remaining = split_runner_flags(arguments)
    if not remaining or remaining[0] not in {"build", "check", "test", "run", "clean"}:
        raise ValueError("expected build, check, test, run, clean, or fmt")
    split = remaining.index("--") if "--" in remaining else len(remaining)
    options, tail = remaining[:split], remaining[split:]
    if any(arg == "--target-dir" or arg.startswith("--target-dir=") for arg in options):
        raise ValueError("target-dir is managed by this entrypoint")
    # Keep caller-selected tests/packages/features; always use the shared cache.
    common = ["--target-dir", str(target)]
    if options[0] != "clean":
        common += ["--locked", "--offline"]
    return ["cargo", *options, *common, *tail]


def _read_meminfo_bytes(field: str, meminfo_path: Path = MEMINFO_PATH) -> int | None:
    try:
        content = meminfo_path.read_text(encoding="utf-8")
    except OSError:
        return None
    prefix = f"{field}:"
    for line in content.splitlines():
        if line.startswith(prefix):
            parts = line[len(prefix) :].strip().split()
            if not parts:
                return None
            try:
                return int(parts[0]) * 1024
            except ValueError:
                return None
    return None


def total_memory_bytes() -> int | None:
    return _read_meminfo_bytes("MemTotal")


def available_memory_bytes() -> int | None:
    return _read_meminfo_bytes("MemAvailable")


def default_build_jobs() -> int:
    return max(1, os.cpu_count() or 1)


def default_test_threads() -> int:
    cpu_cap = default_build_jobs()
    total_bytes = total_memory_bytes()
    if total_bytes is None:
        return cpu_cap
    mem_cap = max(1, total_bytes // TEST_THREAD_MEM_BYTES)
    return min(cpu_cap, mem_cap)


def default_codegen_units() -> int:
    return min(256, max(16, default_build_jobs()))


def manifest_root(default_root: Path, arguments: list[str]) -> Path:
    _, remaining = split_runner_flags(arguments)
    split = remaining.index("--") if "--" in remaining else len(remaining)
    options = remaining[:split]
    manifest_arg: str | None = None
    index = 0
    while index < len(options):
        arg = options[index]
        if arg == "--manifest-path":
            if index + 1 < len(options):
                manifest_arg = options[index + 1]
                index += 2
                continue
            break
        if arg.startswith("--manifest-path="):
            manifest_arg = arg.split("=", 1)[1]
        index += 1
    if manifest_arg is None:
        return default_root.resolve()
    candidate = Path(manifest_arg)
    if not candidate.is_absolute():
        candidate = default_root / candidate
    if candidate.is_dir():
        return candidate.resolve()
    return candidate.parent.resolve()


def _manifest_package_name(manifest: Path) -> str | None:
    try:
        data = tomllib.loads(manifest.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError, UnicodeDecodeError):
        return None
    package = data.get("package")
    if isinstance(package, dict):
        name = package.get("name")
        if isinstance(name, str) and name:
            return name
    return None


def workspace_member_packages(root: Path) -> tuple[str, ...]:
    manifest = root / "Cargo.toml"
    try:
        data = tomllib.loads(manifest.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError, UnicodeDecodeError):
        return ()
    seen: set[str] = set()
    packages: list[str] = []

    def add_name(name: str | None) -> None:
        if name and name not in seen:
            seen.add(name)
            packages.append(name)

    package = data.get("package")
    if isinstance(package, dict):
        name = package.get("name")
        if isinstance(name, str):
            add_name(name)
    workspace = data.get("workspace")
    if isinstance(workspace, dict) and isinstance(workspace.get("members"), list):
        for member in workspace["members"]:
            if not isinstance(member, str) or not member:
                continue
            member_dirs = (
                sorted(root.glob(member))
                if any(ch in member for ch in "*?[")
                else [root / member]
            )
            for member_dir in member_dirs:
                member_manifest = member_dir / "Cargo.toml"
                if member_manifest.is_file():
                    add_name(_manifest_package_name(member_manifest))
    return tuple(packages)


def _has_package_filter(arguments: list[str]) -> bool:
    _, remaining = split_runner_flags(arguments)
    split = remaining.index("--") if "--" in remaining else len(remaining)
    options = remaining[:split]
    return any(
        arg in {"-p", "--package"} or arg.startswith("--package=") or (arg.startswith("-p") and len(arg) > 2)
        for arg in options
    )


class Runner:
    def __init__(self, root: Path, target: Path):
        if target.resolve() != target.absolute():
            raise ValueError("managed target must not redirect through a symlink")
        self.root, self.target = root, target
        self.env = dict(os.environ)
        jobs = str(default_build_jobs())
        test_threads = str(default_test_threads())
        codegen_units = str(default_codegen_units())
        self.env.setdefault("CARGO_BUILD_JOBS", jobs)
        self.env.setdefault("RUST_TEST_THREADS", test_threads)
        self.env.setdefault("CARGO_PROFILE_DEV_CODEGEN_UNITS", codegen_units)
        self.env.setdefault("CARGO_PROFILE_TEST_CODEGEN_UNITS", codegen_units)
        self.env.update(CARGO_INCREMENTAL="0", CARGO_PROFILE_DEV_DEBUG="0", CARGO_PROFILE_TEST_DEBUG="0")
        wrappers = ('RUSTC_WRAPPER', 'RUSTC_WORKSPACE_WRAPPER',
                    'CARGO_BUILD_RUSTC_WRAPPER', 'CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER')
        if not any(key in self.env for key in wrappers):
            self.env['RUSTC_WRAPPER'] = str(ROOT / 'development/rustc_rebuild.py')
            self.env['LUNA_MANAGED_RUSTC_PRUNE'] = '1'

    def min_available_memory(self) -> int:
        raw = self.env.get("LUNA_MIN_AVAILABLE_MEM_MIB", "").strip()
        if raw:
            try:
                value = int(raw)
                if value >= 0:
                    return value * 1024**2
            except ValueError:
                pass
        max_percent = float(DEFAULT_MAX_MEM_PERCENT)
        pct_raw = self.env.get("LUNA_MAX_MEM_PERCENT", "").strip()
        if pct_raw:
            try:
                parsed = float(pct_raw)
                if 1.0 <= parsed <= 100.0:
                    max_percent = parsed
            except ValueError:
                pass
        if max_percent >= 100.0:
            return 0
        total_bytes = total_memory_bytes()
        if total_bytes is not None:
            reserve = int(round(total_bytes * (100.0 - max_percent) / 100.0))
            return max(MIN_AVAILABLE_MEM_FLOOR, reserve)
        return MIN_AVAILABLE_MEM_FLOOR

    def check_memory_headroom(self) -> bool:
        min_mem = self.min_available_memory()
        if min_mem <= 0:
            return True
        avail = available_memory_bytes()
        if avail is None or avail >= min_mem:
            return True
        diagnostic(
            f"cargo-cache: refusing to start cargo with {avail // (1024**2)} MiB available "
            f"(< {min_mem // (1024**2)} MiB minimum)"
        )
        return False

    def cache_size(self) -> int:
        if not self.target.exists():
            return 0
        result = subprocess.run(["du", "-sk", str(self.target)], check=True, text=True, capture_output=True)
        return int(result.stdout.split()[0]) * 1024

    def pressure(self) -> bool:
        # df does not expose all container/user quotas. A cache cap is needed too.
        return self.cache_size() >= self.cache_limit() or shutil.disk_usage(self.target.parent).free < MIN_FREE

    def cache_limit(self) -> int:
        # Kept outside target so a full Cargo cleanup does not forget observed
        # quota pressure. This is a local soft limit, not a quota measurement.
        try:
            limit = int(self.target.with_name(self.target.name + '-cache-limit').read_text())
            if MIN_CACHE <= limit <= MAX_CACHE:
                return limit
        except (OSError, ValueError):
            pass
        return MAX_CACHE

    def remember_pressure(self, observed: int) -> None:
        if observed <= 0:
            return
        limit = min(self.cache_limit(), max(MIN_CACHE, observed * 3 // 4))
        state = self.target.with_name(self.target.name + '-cache-limit')
        temporary = state.with_suffix('.tmp')
        try:
            # Called under the maintenance lock, after reclaiming storage.
            temporary.write_text(f'{limit}\n')
            temporary.replace(state)
        except OSError as error:
            diagnostic(f'cargo-cache: could not retain soft limit: {error}')
            return
        diagnostic(f'cargo-cache: learned soft cache limit {limit} bytes')

    def clean(
        self,
        *,
        full: bool = False,
        packages: tuple[str, ...] = REBUILDABLE_PACKAGES,
        manifest_root: Path | None = None,
    ) -> None:
        command = ["cargo", "clean", "--target-dir", str(self.target)]
        if manifest_root is not None and manifest_root.resolve() != self.root.resolve():
            manifest = manifest_root / "Cargo.toml"
            if manifest.is_file():
                command += ["--manifest-path", str(manifest)]
        if not full:
            for package in packages:
                command += ["-p", package]
        diagnostic("cargo-cache: cleaning " + ("the target directory" if full else "/".join(packages) + " outputs"))
        subprocess.run(command, cwd=self.root, env=self.env, check=True)
        if not full:
            # Package-scoped clean may select only the default profile. The
            # managed cache also serves release builds; remove those package
            # outputs before considering a full dependency-cache purge.
            subprocess.run([*command, "--release"], cwd=self.root, env=self.env, check=True)

    def source_root_state_path(self) -> Path:
        return self.target.with_name(self.target.name + "-source-root")

    def record_source_root(self, source_root: Path) -> None:
        state = self.source_root_state_path()
        temporary = state.with_suffix(".tmp")
        try:
            temporary.write_text(f"{source_root}\n", encoding="utf-8")
            temporary.replace(state)
        except OSError as error:
            diagnostic(f"cargo-cache: could not retain source root: {error}")

    def ensure_source_root(self, source_root: Path) -> None:
        state = self.source_root_state_path()
        try:
            recorded = state.read_text(encoding="utf-8").strip() or None
        except OSError:
            recorded = None
        if recorded == str(source_root):
            return
        has_outputs = any((self.target / profile).exists() for profile in ("debug", "release"))
        if recorded is None and not has_outputs:
            self.record_source_root(source_root)
            return
        previous_label = recorded if recorded is not None else "<unrecorded>"
        diagnostic(
            f"cargo-cache: source root changed ({previous_label} -> {source_root}), cleaning workspace outputs"
        )
        resolved_self = self.root.resolve()
        current_packages = workspace_member_packages(source_root) or REBUILDABLE_PACKAGES
        current_manifest = source_root if source_root != resolved_self else None
        try:
            self.clean(packages=current_packages, manifest_root=current_manifest)
            if recorded is not None:
                prev_root = Path(recorded)
                if prev_root != source_root and (prev_root / "Cargo.toml").is_file():
                    prev_packages = workspace_member_packages(prev_root)
                    extra = tuple(pkg for pkg in prev_packages if pkg not in current_packages)
                    if extra:
                        prev_manifest = prev_root if prev_root != resolved_self else None
                        self.clean(packages=extra, manifest_root=prev_manifest)
        except subprocess.CalledProcessError:
            self.clean(full=True)
        self.record_source_root(source_root)

    def reclaim(self, *, force: bool = False) -> None:
        if force:
            # A reported quota failure is stronger evidence than disk_usage:
            # user/container quotas may be exhausted even below our cache cap.
            try:
                observed = self.cache_size()
            except (OSError, subprocess.SubprocessError, ValueError):
                observed = 0
            self.clean()
            self.clean(full=True)
            self.remember_pressure(observed)
            return
        if not self.pressure():
            return
        # Test harnesses are cheaper to rebuild than the compiler. Keep the
        # fcu_elab archive whenever removing luna outputs supplies headroom.
        self.clean(packages=("luna",))
        if not self.pressure():
            return
        self.clean(packages=("fcu_elab",))
        if self.pressure():
            self.clean(full=True)

    def _terminate_process_group(self, pid: int, finished: threading.Event) -> None:
        try:
            os.killpg(pid, signal.SIGTERM)
        except ProcessLookupError:
            return
        except OSError:
            pass
        if finished.wait(1.5):
            return
        try:
            os.killpg(pid, signal.SIGKILL)
        except (ProcessLookupError, OSError):
            pass

    def execute(self, command: list[str]) -> tuple[int, bool]:
        # Share upstream images across test binaries, but never let stale
        # compiler output cross builds. An explicit cache is caller-owned.
        if command[:2] == ["cargo", "test"] and not self.env.get("LUNA_TEST_CACHE_DIR"):
            with tempfile.TemporaryDirectory(prefix="luna-test-", dir=self.target.parent) as cache:
                return self._execute(command, dict(self.env, LUNA_TEST_CACHE_DIR=cache))
        return self._execute(command, self.env)

    def _execute(self, command: list[str], env: dict[str, str]) -> tuple[int, bool]:
        process = subprocess.Popen(
            command,
            cwd=self.root,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
        )
        assert process.stdout is not None and process.stderr is not None
        quota_failure = threading.Event()
        memory_aborted = threading.Event()
        finished = threading.Event()
        forwarding_errors = []
        min_mem = self.min_available_memory()

        def watch_memory() -> None:
            while not finished.wait(MEMORY_POLL_INTERVAL):
                avail = available_memory_bytes()
                if avail is not None and avail < min_mem:
                    memory_aborted.set()
                    diagnostic(
                        f"cargo-cache: aborting cargo because available RAM dropped to "
                        f"{avail // (1024**2)} MiB (< {min_mem // (1024**2)} MiB minimum)"
                    )
                    self._terminate_process_group(process.pid, finished)
                    return

        # Stream all evidence to the caller's log; retain no unbounded transcript.
        # Preserve stdout/stderr separation, particularly for `run -- --emit nir`.
        def pump(source, destination, label):
            markers = tuple(marker.encode() for marker in SPACE_ERRORS)
            overlap = max(map(len, markers)) - 1
            tail = b''
            failed = False
            # A diagnostic (or a generated artifact) need not contain newlines.
            # read1 bounds memory and forwards currently available pipe bytes.
            while chunk := source.read1(64 * 1024):
                text = tail + chunk.lower()
                if any(marker in text for marker in markers):
                    quota_failure.set()
                tail = text[-overlap:]
                if failed:
                    continue
                try:
                    destination.write(chunk)
                    destination.flush()
                except OSError as error:
                    # Keep draining both pipes: otherwise Cargo can block on a
                    # full pipe while the main thread waits for it to exit.
                    forwarding_errors.append((label, error))
                    failed = True
        readers = [threading.Thread(target=pump, args=(process.stdout, sys.stdout.buffer, 'stdout')),
                   threading.Thread(target=pump, args=(process.stderr, sys.stderr.buffer, 'stderr'))]
        for reader in readers:
            reader.start()
        watchdog = None
        if min_mem > 0:
            watchdog = threading.Thread(target=watch_memory, daemon=True)
            watchdog.start()
        status = process.wait()
        finished.set()
        if watchdog is not None:
            watchdog.join(timeout=2.0)
        for reader in readers:
            reader.join()
        process.stdout.close()
        process.stderr.close()
        if memory_aborted.is_set():
            return (137 if status == 0 else status), False
        if forwarding_errors:
            label, error = next(
                (item for item in forwarding_errors if item[1].errno in SPACE_ERRNOS),
                forwarding_errors[0],
            )
            raise OSError(error.errno, f"cannot forward Cargo {label}: {error}") from error
        return status, quota_failure.is_set()

    def modified_rust_files(self) -> list[Path]:
        if not any((p / ".git").exists() for p in (self.root, *self.root.parents)):
            return []
        top_proc = subprocess.run(
            ["git", "-C", str(self.root), "rev-parse", "--show-toplevel"],
            capture_output=True,
            text=True,
        )
        repo_root = (
            Path(top_proc.stdout.strip()).resolve()
            if top_proc.returncode == 0 and top_proc.stdout.strip()
            else self.root.resolve()
        )
        result = subprocess.run(
            [
                "git",
                "-C",
                str(self.root),
                "status",
                "--porcelain",
                "-z",
                "--untracked-files=all",
                "--",
                "*.rs",
            ],
            capture_output=True,
        )
        if result.returncode != 0:
            return []
        rust_fmt = load_rust_fmt()
        ignored = rust_fmt.load_ignored_paths(self.root)
        if repo_root != self.root.resolve():
            ignored |= rust_fmt.load_ignored_paths(repo_root)
        entries = result.stdout.split(b"\0")
        paths: list[Path] = []
        seen: set[Path] = set()
        index = 0
        while index < len(entries):
            raw = entries[index]
            index += 1
            if not raw:
                continue
            text = raw.decode("utf-8", errors="surrogateescape")
            if len(text) < 4:
                continue
            status_xy = text[:2]
            rel_path = text[3:]
            if "R" in status_xy or "C" in status_xy:
                # `-z` puts the original source path as the next NUL record.
                index += 1
            if "D" in status_xy:
                continue
            candidate = (repo_root / rel_path).resolve()
            if candidate in ignored or candidate in seen or not candidate.is_file():
                continue
            seen.add(candidate)
            paths.append(candidate)
        return paths

    def tracked_rust_files(self) -> list[Path]:
        if not any((p / ".git").exists() for p in (self.root, *self.root.parents)):
            return sorted(self.root.rglob("*.rs"))
        top_proc = subprocess.run(
            ["git", "-C", str(self.root), "rev-parse", "--show-toplevel"],
            capture_output=True,
            text=True,
        )
        repo_root = (
            Path(top_proc.stdout.strip()).resolve()
            if top_proc.returncode == 0 and top_proc.stdout.strip()
            else self.root.resolve()
        )
        result = subprocess.run(
            ["git", "-C", str(self.root), "ls-files", "-z", "--", "*.rs"],
            capture_output=True,
        )
        if result.returncode != 0:
            return []
        rust_fmt = load_rust_fmt()
        ignored = rust_fmt.load_ignored_paths(self.root) | rust_fmt.load_ignored_paths(repo_root)
        paths: list[Path] = []
        for raw in result.stdout.split(b"\0"):
            if not raw:
                continue
            rel = raw.decode("utf-8", errors="surrogateescape")
            candidate = (repo_root / rel).resolve()
            if candidate not in ignored and candidate.is_file():
                paths.append(candidate)
        return paths

    def format_modified_rust(self, *, skip_flag: bool = False) -> None:
        if should_skip_auto_fmt(skip_flag, self.env):
            return
        files = self.modified_rust_files()
        if not files:
            return
        rust_fmt = load_rust_fmt()
        try:
            status, detail = rust_fmt.format_files(self.root, files, check=False)
        except OSError as error:
            diagnostic(f"rustfmt-auto: warning: cannot run formatter: {error}")
            return
        if status != 0:
            summary = detail.splitlines()[0] if detail else f"exit status {status}"
            diagnostic(f"rustfmt-auto: warning: skipped invalid/unformattable changes ({summary})")

    def run_fmt(self, args: list[str]) -> int:
        check = False
        format_all = False
        raw_paths: list[str] = []
        for arg in args:
            if arg == "--check":
                check = True
            elif arg == "--all":
                format_all = True
            elif arg.startswith("-"):
                raise ValueError(f"unsupported fmt option: {arg}")
            else:
                raw_paths.append(arg)
        if format_all and raw_paths:
            raise ValueError("fmt --all does not take explicit file paths")
        rust_fmt = load_rust_fmt()
        if format_all:
            cargo_cmd = ["cargo", "fmt", "--all"]
            if check:
                cargo_cmd += ["--", "--check"]
            proc = subprocess.run(cargo_cmd, cwd=self.root, env=self.env)
            targets = self.tracked_rust_files()
            if not check:
                changed: list[Path] = []
                for path in targets:
                    original = path.read_text(encoding="utf-8")
                    updated = rust_fmt.ensure_blank_lines_between_items(original)
                    if updated != original:
                        path.write_text(updated, encoding="utf-8")
                        changed.append(path)
                if changed:
                    subprocess.run(["cargo", "fmt", "--all"], cwd=self.root, env=self.env)
                return proc.returncode
            unspaced = [
                str(p)
                for p in targets
                if rust_fmt.ensure_blank_lines_between_items(p.read_text(encoding="utf-8"))
                != p.read_text(encoding="utf-8")
            ]
            if unspaced:
                diagnostic("missing blank line between Rust items in: " + ", ".join(unspaced))
                return 1
            return proc.returncode
        if raw_paths:
            ignored = rust_fmt.load_ignored_paths(self.root)
            files = rust_fmt._expand_paths(self.root, raw_paths, ignored)
        else:
            files = self.modified_rust_files()
        status, message = rust_fmt.format_files(self.root, files, check=check)
        if message:
            diagnostic(message)
        return status

    def run(self, arguments: list[str], *, on_success=None) -> int:
        skip_fmt, remaining = split_runner_flags(arguments)
        if remaining and remaining[0] == "fmt":
            self.target.parent.mkdir(parents=True, exist_ok=True)
            with (self.target.parent / "cargo-maintenance.lock").open("a") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX)
                return self.run_fmt(remaining[1:])
        command = cargo_arguments(remaining, self.target)
        source_root = manifest_root(self.root, remaining)
        self.target.parent.mkdir(parents=True, exist_ok=True)
        with (self.target.parent / "cargo-maintenance.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            if remaining[0] != "clean":
                if source_root == self.root.resolve():
                    self.format_modified_rust(skip_flag=skip_fmt)
                self.ensure_source_root(source_root)
            self.reclaim()
            try:
                if remaining[0] != "clean" and not self.check_memory_headroom():
                    return 75
                status, quota_failure = self.execute(command)
                if status and quota_failure and remaining[0] != "clean":
                    # This process is already inside the sandbox: recovery does
                    # not need another sandbox mount when the quota is full.
                    self.reclaim(force=True)
                    diagnostic("cargo-cache: retrying once after a storage failure")
                    status, quota_failure = self.execute(command)
                if status == 0 and remaining[0] == "clean" and not _has_package_filter(remaining):
                    self.source_root_state_path().unlink(missing_ok=True)
                if status and quota_failure:
                    self.reclaim(force=True)
                if status == 0 and on_success is not None:
                    # Publish required artifacts while still holding the cache
                    # lock, before either this or another process reclaims them.
                    on_success()
                return status
            except OSError as error:
                if error.errno in SPACE_ERRNOS:
                    # Evidence delivery failure is not permission to repeat a
                    # program/test that may already have completed successfully.
                    self.reclaim(force=True)
                raise
            finally:
                # Leave enough headroom for the next sandbox/tool invocation.
                self.reclaim()


if __name__ == "__main__":
    try:
        raise SystemExit(Runner(ROOT, TARGET).run(sys.argv[1:]))
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        diagnostic(f"cargo-cache: {error}")
        raise SystemExit(1)
