# Migrated Stage-0 E2E Test Suite (`compiler-neo/tests/stage0_suite/`)

Declarative, backend-parametric, anti-OOM migration of the Stage-0 Rust E2E suite
(`compiler/luna/tests/*.rs`) onto `compiler-neo` (`luna-stage1`), supporting direct
execution across `tpde`, `max-opt`, `llvm`, and `check` modes as well as live
differential comparison against Stage-0 (`./target/release/luna`).

## Directory Layout

- `run_stage0_suite.py`: Self-contained Python 3 runner & differential oracle.
- `cases/soundness_waves/`: 17 suites (`soundness_wave{1,3,5..18}_e2e.json` + `stage0_parity_and_soundness_e2e.json`).
- `cases/soundness_fcu/`: 14 FCU verification/soundness suites.
- `cases/e2e_semantics/`: 32 language/ABI/effect/codegen/gap-wave suites.
- `cases/e2e_cli_and_misc/`: 25 CLI/fmt/LSP/tooling/misc suites.
- `PASS_LEVEL_PARITY.md`: Crate-level test parity inventory across `compiler/*/tests/`.

## Case Schema

Each JSON file under `cases/<group>/<stem>.json` contains:

- `source_rs`: Original Stage-0 Rust test file path.
- `group`: Group directory name.
- `cases`: Array of test case objects:
  - `id`: `<stem>::<rust_test_fn_name>[::<subcase>]`
  - `mode`: One of `check_ok`, `check_reject`, `build_run`, `build_trap`, `build_fail`,
    `test_ok`, `test_fail`, `fmt_check`, `cli`, `emit_ir`, `c_abi_link`.
  - `files`: Map of relative path -> Flurry source text (supports multi-file projects and `package.fl`).
  - `c_sources`: Optional map of relative C file path -> C source text (compiled via `cc -c` and linked via `--link-arg`).
  - `entry`: Entry file or `"."` for package root (default `"main.fl"`).
  - `sysroot`: Whether to pass `--sysroot <dir>` (default `true`).
  - `extra_args`: Extra compiler flags appended to the invocation.
  - `cli_args`: Subcommand + arguments for `mode == "cli"` (supports `{dir}`, `{entry}`, `{sysroot}`, `{cache_dir}`).
  - `opt_levels`: List of optimization levels to run (e.g. `[0, 2]`).
  - `expect`: `diag_codes` (supports pipe-OR alternatives like `"E2202|E7504"`), `diag_substrings`,
    `forbid_diag_codes`, `exit_code`, `stdout_contains`, `stderr_contains`, `stdout_exact`,
    `signal_trap`, `ir_contains`, `ir_contains_any` (pipe-OR), `ir_absent`, `ir_fn_checks`
    (`header_contains`/`header_absent`/`header_min_count`/`param0_has`/`param0_absent`/
    `attr_contains`/`attr_absent`/`body_contains`/`body_contains_any`/`body_absent`).
  - `notes`: Issue provenance and original invariant summary.

## Usage

Validate all JSON schemas without invoking `luna`:

```bash
python3 -B compiler-neo/tests/stage0_suite/run_stage0_suite.py --validate-only
```

Run the soundness wave group on `/tmp/luna-stage1` (`-O0` -> `tpde`, `-O2` -> `max-opt`):

```bash
python3 -B compiler-neo/tests/stage0_suite/run_stage0_suite.py \
  --luna /tmp/luna-stage1 \
  --group soundness_waves \
  --backend native-both \
  --max-rss-mb 6144
```

Run differential comparison against Stage-0 and export a JSON report:

```bash
python3 -B compiler-neo/tests/stage0_suite/run_stage0_suite.py \
  --luna /tmp/luna-stage1 \
  --stage0 ./target/release/luna \
  --group soundness_waves \
  --compare-stage0 \
  --json-out /tmp/stage0_suite_report.json
```

## Anti-OOM Policy

- Serial execution (`-j 1`) by default.
- Refuses to launch a child process if host `MemAvailable < --min-avail-mb` (default `4096 MiB`).
- Polls process-tree `VmRSS` every `0.25s` and SIGKILLs the process group if RSS exceeds
  `--max-rss-mb` (default `6144 MiB`), host `MemAvailable` drops below `--kill-avail-mb`
  (default `2048 MiB`), or `--timeout` (default `120s`) elapses.
