# Issue 0274: `luna` E2E Test Suites Write Uncleaned Per-Binary `.flimg` Caches into `TMPDIR` (13+ GB Disk/tmpfs Leak per Full Run)

- **Priority**: **P0 — Urgent / Prioritize for `astra`** (blocks full E2E runs and exhausts `/tmp` / tmpfs RAM-backed storage, consuming 13+ GB per run and triggering OOM / `ENOSPC` / `cargo-cache` RAM aborts)
- **Severity**: High (Test Infrastructure & Disk/Memory Hygiene)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `52709122`. Originally: Open on `dev@39b391dd`
- **Affected Subsystem**:
  - `compiler/luna/tests/*.rs` (75 integration test binaries using `std::env::temp_dir()`)
  - Specifically:
    - **30 suites using `static CACHE: OnceLock<PathBuf>` in `TMPDIR` (never dropped at exit)**
    - **12 suites using `std::env::temp_dir()` without an RAII `Drop` guard (leaked on panic/failure or missing cleanup)**
    - **15+ `soundness_wave*_e2e.rs` suites rebuilding isolated per-case `root.join("cache")` sysroot `.flimg` images on every single test case**

## Problem Description

Running the full `luna` E2E test suite writes **13+ GB** of redundant `.flimg` / `.flimg_build` / `.flobj` caches into `TMPDIR` (`std::env::temp_dir()`) and **never cleans them up** after tests finish.

Because `.flimg` caches for the 6 real sysroot packages (`builtin`, `meta`, `build`, `attrs`, `std`, `verification`) + compiled test artifacts are ~200–450 MB per cache directory, and dozens of integration test binaries each allocate their own per-PID directory under `TMPDIR` without cleanup, a single full run leaves gigabytes of dead cache directories behind — and repeated runs accumulate unboundedly until `/tmp` (often RAM-backed `tmpfs` on Linux) fills up, crashing builds, triggering `cargo-cache` low-RAM aborts, or causing `ENOSPC`.

## Root Cause Inventory (`compiler/luna/tests/`)

1. **30 test binaries allocate a `static CACHE: OnceLock<PathBuf>` under `std::env::temp_dir()` with per-PID names (`luna_<suite>_cache_<pid>`) and NEVER delete it**:
   - In Rust, `static` items (`OnceLock<PathBuf>`) **do not execute `Drop` when the test binary exits**.
   - Example (`compiler/luna/tests/fcu_contract_parity_e2e.rs:46-53`, repeated verbatim across 30 files):
     ```rust
     fn shared_cache_dir() -> &'static PathBuf {
         static CACHE: OnceLock<PathBuf> = OnceLock::new();
         CACHE.get_or_init(|| {
             let cache = std::env::temp_dir().join(format!(
                 "luna_fcu_contract_parity_cache_{}",
                 std::process::id()
             ));
             let _ = fs::remove_dir_all(&cache);
             ...
     ```
   - Because each binary uses a unique suite+PID directory name, none of the 30 binaries can reuse each other's content-addressed sysroot `.flimg` cache, and every single one leaks its full sysroot cache into `TMPDIR` on exit:
     - `fcu_abi_round3_comptime_packed_cont_e2e.rs`
     - `fcu_abi_round4_volatile_and_cabi_e2e.rs`
     - `fcu_abi_traps_bitvec_index_e2e.rs`
     - `fcu_any_bitvec_and_dyn_soundness_e2e.rs`
     - `fcu_bitvec_opt_codegen_e2e.rs`
     - `fcu_case_enum_cabi_e2e.rs`
     - `fcu_cmtt_purity_cmp_defer_e2e.rs`
     - `fcu_contract_parity_e2e.rs`
     - `fcu_effect_rows_e2e.rs`
     - `fcu_error_abi_and_alloca_e2e.rs`
     - `fcu_gap_wave1_backend_e2e.rs`
     - `fcu_gap_wave1_coherence_e2e.rs`
     - `fcu_gap_wave1_frontend_cli_e2e.rs`
     - `fcu_gap_wave1_lib_soundness_e2e.rs`
     - `fcu_gap_wave1_reflection_e2e.rs`
     - `fcu_gap_wave1_verify_e2e.rs`
     - `fcu_gap_wave2_sysroot_build_meta_e2e.rs`
     - `fcu_gap_wave2_verify_formal_e2e.rs`
     - `fcu_gap_wave3_union_e2e.rs`
     - `fcu_match_dag_codegen_e2e.rs`
     - `fcu_monomorph_regex_e2e.rs`
     - `fcu_nf_identity_and_layout_domain_e2e.rs`
     - `fcu_num_and_key_dispatch_e2e.rs`
     - `fcu_opt_cast_undef_cmtt_soundness_e2e.rs`
     - `fcu_scan_and_window_simd_e2e.rs`
     - `fcu_trait_coherence_and_copy_e2e.rs`
     - `fcu_tuple_pattern_view_e2e.rs`
     - `fcu_variance_coercion_and_as_cast_e2e.rs`
     - `fcu_variant_pattern_view_e2e.rs`
     - `soundness_wave7_e2e.rs`

2. **12 test binaries create `std::env::temp_dir()` directories without an RAII `Drop` guard**:
   - Manual `remove_dir_all` at the end of a test function is skipped on any assertion panic or early abort, and several tests omit cleanup altogether:
     - `cli_agent_and_mcp.rs`
     - `cli_lsp.rs`
     - `cli_symbols.rs`
     - `fcu_async_effects_e2e.rs`
     - `fcu_build_test_e2e.rs`
     - `fcu_meta_runtime_invoke_e2e.rs`
     - `fcu_projection_contracts.rs`
     - `fcu_sync_drop_e2e.rs`
     - `fcu_synth_isolation_e2e.rs`
     - `fcu_sysroot_e2e.rs`
     - `package_management.rs`
     - `subcommands.rs`

3. **15+ `soundness_wave*_e2e.rs` suites create a fresh `root.join("cache")` per individual test case**:
   - Although `TempCase::Drop` cleans up after each case exits normally, cold-building all 6 sysroot `.flimg` packages per test case wastes both peak concurrent `TMPDIR` space under parallel test execution and substantial wall-clock time, and leaves caches behind if the process is killed/aborted (e.g., timeout or RAM guard).

## Recommended Fix (Prioritize)

1. **Introduce a single shared test-support helper module (e.g. `compiler/luna/tests/common/mod.rs`)**:
   - **Shared content-addressed `.flimg` cache across ALL standard-sysroot E2E binaries**:
     - `.flimg` artifacts in `fcu_driver.rs` are already content-addressed by Merkle SHA-256 + build context and written atomically (`FlimgBuilder::write_content_addressed`).
     - Default all read-only / standard-sysroot E2E suites to ONE shared cache directory (e.g. `LUNA_TEST_CACHE_DIR` if set, otherwise a single deterministic directory under `target/luna-test-flimg-cache`, **not** a per-PID directory under `TMPDIR`).
     - Use a simple lockfile or atomic write-and-rename (already atomic in `.flimg`) so concurrent test binaries safely share the single pre-warmed sysroot cache without redundant 200+ MB copies.
     - This collapses **30+ × ~250–450 MB = 13+ GB** down to **~1 shared sysroot cache** (~200–300 MB total) AND dramatically accelerates full E2E runs!
   - **Per-case / per-test RAII `TempDir` guard (`impl Drop` -> `remove_dir_all`) for scratch source files, compiled binaries, and mutating cache tests**:
     - Every test binary that genuinely needs an isolated/mutable `.flimg` cache (such as cache-corruption / eviction / `luna clean` tests in `fcu_sysroot_e2e.rs`, `package_management.rs`, `subcommands.rs`) MUST wrap that directory in an RAII `TempDir` guard so cleanup runs even on panic/failure.
     - Eliminate all 30 `static CACHE: OnceLock<PathBuf>` per-PID `TMPDIR` helpers and convert the 12 non-RAII `temp_dir()` suites to RAII guards.
2. **Verify zero `TMPDIR` leak**:
   - Run `luna` E2E suites with a dedicated `TMPDIR=/path/to/empty_dir` and assert that after completion `TMPDIR` has zero leftover `luna_*` cache directories and total disk footprint stays bounded (hundreds of MB in the shared `target/` cache rather than 13+ GB in `TMPDIR`).
