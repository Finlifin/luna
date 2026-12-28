# Phase 1 Native Compilation Stack Benchmark, Differential-Testing & Acceptance Harness

Reproducible benchmark, differential-testing, streaming-hydration RSS, zero-dependency ELF audit, and zero-LLVM bootstrap fixed-point suite for **Proposal 0013** (§十) and **Spec 04** (`compiler-neo/docs/design/04-hydrate-linker-and-flurry-rt.md` §六).

## Directory Layout

| Path | Role |
|---|---|
| `run_phase1_bench.py` | Stdlib-only Python 3 benchmark & acceptance runner (`debug-speed`, `max-opt-perf`, `streaming-rss`, `zero-deps`, `diff-oracle`, `bootstrap-fixed-point`, `all` / `all-gates`, `self-test` / `--self-test`). |
| `workloads/utf8_validate.fl` | High-throughput UTF-8 validation (`std.simd.bytes.{all_ascii,validate_utf8}` + `std.text.utf8.Utf8Byte` declarative `pattern enum` + negative invalid-sequence probes). |
| `workloads/json_scan.fl` | Stage-1 SIMD structural JSON scanner (`Simd<u8, N>`, `Mask<N>`, carry-less `prefix_xor`, cross-chunk escape parity, `pattern enum` structural classifier & balanced nesting check). |
| `workloads/bitvec_automata.fl` | Exhaustive 32-bit `discrete_tag` `PacketWord` bitfield decoder + 8-lane 64-state bit-parallel Shift-Or automaton (`BitVec` slicing, `count_ones`, `trailing_zeros`). |
| `workloads/simd_memops.fl` | Bulk `memcpy`/`memmove`/`memset`/`memcmp`, 1..=64B branch-light `copy_bytes_short_64`, vectorized search/count, and native-width SIMD fold digest (exercises `flurry_rt` & IPRA). |
| `workloads/osdc_coro.fl` | Zero-TLS OSDC delimited continuations (`BoundedStackPool<1024usize>`, compile-time `require_bounded_stack_bytes`, 16,384 coroutines × 4-round yield/resume + OSDCU `abort_raw` cancellation, 0 stack leaks). |
| `workloads/graph_csr.fl` | DOD CSR graph with zero-niche 4B `?NodeId` handles, two-pass counting-sort construction, Kahn topological sort + longest-path DP, and Bellman-style relaxation sweeps (high RA pressure + `Ext-TSP`). |
| `workloads/compile_scale_gen.py` | Deterministic synthetic `N`-function (`100` / `1,000` / `10,000` atomic CGUs) Flurry package generator + `--touch-single-fn` single-function hot-patch mutator. |

Every runtime workload is 100% self-contained (zero external fixtures), deterministic, self-checking, and emits a canonical single-line checksum:

```text
bench=<name> iters=<N> checksum=<u64>
```

so `TPDE == max-opt == backend_llvm` equivalence is verified automatically on every run.

## Acceptance Gates (Proposal 0013 §十 & Spec 04 §六)

| Mode | Metric / Invariant | Hard Gate |
|---|---|---|
| `--mode debug-speed` | Cold compile+hydrate wall clock (`TPDE -O0` vs `LLVM -O0`) + 1-fn hot-patch | Cold speedup **>= 20.0×**, cold and edited checksum parity, `LFLP` index magic, hot patch **< 5 ms** |
| `--mode max-opt-perf` | Interleaved A/B median runtime (`max-opt -O3 --native-target` vs `LLVM -O3 --native-target`) | **Peak >= +20.0%**, **Geometric Mean >= +5.0%**, 100% checksum identity |
| `--mode streaming-rss` | Path 2 (`--hydrate-mode=parallel`) vs Path 3 (`--hydrate-mode=streaming --hydrate-mem-budget`) & `-j 1` vs `-j N` | **`sha256(Path2) == sha256(Path3)`**, **`sha256(j=1) == sha256(j=N)`**, peak RSS `<= budget * 1.15` |
| `--mode zero-deps` | `readelf -d / -l / -s / -r` static ELF audit | **0 `libLLVM`**, **0 `libc`/`PT_INTERP`/`crt*.o`** (pure Flurry), **0 `STT_TLS` / `TPOFF`** |
| `--mode diff-oracle` | 3-way behavioral equivalence on all 6 workloads | **0 exit-code or checksum drift** across `TPDE`, `max-opt`, and `backend_llvm` |
| `--mode bootstrap-fixed-point` | Stage-0 → Stage-1 → Stage-2 → Stage-3 native self-compile | Stage-1 0 `libLLVM`, Stage-2 pure native, byte-identical binaries and matching relative paths and SHA-256 digests for every `.flimg`, `.flobj`, `.flbc` and `.o` |

The debug report also shows the sum of instrumented post-IIR phases
(`flow-lower`, `flow-inline+opt`, `codegen`, `codegen-rt+cert`, `hydrate`)
alongside LLVM's `fcu.codegen_and_link_total`. This excludes gaps between
measured phases. Missing or ambiguous telemetry yields `null`. The wall
clock includes the frontend and remains a separate end-to-end check.
The edited LLVM rebuild runs outside the measured patch interval.

## Usage Examples

Builds use separate cache directories by default. For an uncached comparison,
include `--no-cache` in each relevant flag set, for example
`--native-maxopt-flags="--no-cache --backend=max-opt --opt-level 3 --target-cpu native"`
and `--llvm-opt-flags="--no-cache --opt-level 3 --target-cpu native"`.
The runner omits its generated `--cache-dir` for that build. Keep the cache
enabled for hot incremental measurements.

```bash
# 0. Offline harness self-test (no luna/cargo builds)
python3 -B compiler-neo/tests/bench_phase1/run_phase1_bench.py --self-test

# 1. Dry-run command inspection (all Phase-1 gates)
python3 -B compiler-neo/tests/bench_phase1/run_phase1_bench.py --mode all-gates --dry-run

# 2. Three-way differential equivalence (TPDE == max-opt == LLVM)
python3 -B compiler-neo/tests/bench_phase1/run_phase1_bench.py \
  --mode diff-oracle \
  --native-luna compiler-neo/target/stage1/luna \
  --llvm-luna target/release/luna \
  -j 1

# 3. Debug (-O0) compile+hydrate speed benchmark (1,000 atomic CGUs + Path 1 .flpatch)
python3 -B compiler-neo/tests/bench_phase1/run_phase1_bench.py \
  --mode debug-speed \
  --scale-funcs 1000 \
  --native-luna compiler-neo/target/stage1/luna \
  --llvm-luna target/release/luna \
  -j 1

# 4. Max-opt runtime performance (pinned core, median-of-5, optional perf stat)
python3 -B compiler-neo/tests/bench_phase1/run_phase1_bench.py \
  --mode max-opt-perf \
  --runs 5 --warmups 2 --taskset 0 --perf-stat \
  --native-luna compiler-neo/target/stage1/luna \
  --llvm-luna target/release/luna \
  --json-out /tmp/flurry-bench-phase1/max_opt_report.json

# 5. Bounded-memory streaming hydration RSS & determinism verification
python3 -B compiler-neo/tests/bench_phase1/run_phase1_bench.py \
  --mode streaming-rss \
  --scale-funcs 10000 --budget-mib 512 --rodata-bytes 4096 \
  --native-luna compiler-neo/target/stage1/luna \
  -j 2

# 6. Zero external dependencies & zero ELF TLS static audit
python3 -B compiler-neo/tests/bench_phase1/run_phase1_bench.py \
  --mode zero-deps \
  --native-luna compiler-neo/target/stage1/luna
```

## Anti-OOM & Measurement Discipline

- Each build and each paired runtime series reserves one of four host-wide slots shared with `development/luna_safe.py`. Builds default to one worker and cap at two unless `--allow-high-jobs` is specified.
- Before each child, check `MemAvailable >= 6144 MiB` (`--min-ram-mib`). Every 50 ms the watchdog samples process-tree `VmRSS` and host `MemAvailable` and stops the child group on a limit breach (`--max-rss-mib 6144`, `--kill-avail-mib 4096`). Polling cannot prevent brief spikes. A `wait4` peak above the cap also rejects the sample on exit and stops the series.
- Peak RSS combines per-child `os.wait4` (`ru_maxrss`) and sampled process-tree `VmRSS`, while blocking `os.wait4` keeps wall-clock measurements free of polling sleep quantization error (critical for `< 5 ms` hot-patch timing).
- `max-opt-perf` interleaves `native` and `llvm` execution order across rounds (`A,B`, `B,A`, …) to neutralize CPU thermal throttling and turbo-boost drift, reporting median, `[min, max]`, IQR, and deterministic 95% bootstrap confidence intervals.

### Package benchmark for the JSON reader

Build `compiler-neo/tests/bench_phase1/json_reader` as a package with both
compilers. This additional benchmark calls the public `json_kit_neo.JsonReader`
API on 32,768 records with integer fields, whitespace, nested arrays and
objects, decimals, UTF-8 and escapes. It checks the outer fields and EOF
on every record.

Report this streaming parse separately from the six-file matrix above.
It does not measure DOM construction or serialization.

### Incremental correctness and reproducibility on Linux

Run the probes sequentially from the repository root. Use a fresh output
directory for each command. Set `LUNA` to the x86-64 native compiler under
test. All compiler and workload commands use the shared four-slot
`development/luna_safe.py` queue with a 1200 MiB process-tree cap.

```bash
probes=compiler-neo/tests/bench_phase1
python3 -B "$probes/bench_incremental.py" --luna "$LUNA" \
  --out target/incremental --jobs 4 1 16 --rounds 2
python3 -B "$probes/bench_freight.py" --luna "$LUNA" --out target/freight
python3 -B "$probes/compare_artifacts.py" --out target/compare \
  "$STAGE2" "$STAGE3" "$CACHE1" "$CACHE2"
```

The bootstrap fixed-point mode also runs this comparison. Each run uses a
fresh directory under `bootstrap_fixed_point/`. The JSON report includes
`artifact_root`, separate executable and manifest results, and counts by
suffix. Inspect `comparison/manifests.diff` inside the run directory for
renamed, missing or changed artifacts. The comparison rejects empty caches.
Leave cache selection to the runner for both native stages.

The first probe requires equal executable bytes and observable runtime
checksums across warm, edited, restored and independent rebuilds. It also
switches a populated native cache to LLVM. LLVM reuse counts only reads
of both an unchanged object and its checksum during the edit, with the
object bytes checked against a clean build. In addition to the whole-cache
ratio, the probe uses GNU `nm` to locate the definitions of the generated
leaves. Each must have a distinct object, which can also contain its module
combiner. The leaf ratio excludes the edited leaf and counts no extra
credit for sysroot functions or wrappers. Both ratios must exceed 99%.
Native reuse requires zero units lowered on the unchanged build and one
on the edited build. The native pipeline does not publish LLVM objects.

The compiler timing table reports cold wall medians, child CPU time
including wrapper overhead, and peak RSS. Parallel jobs use separate cold
caches in alternating order. Treat these measurements as a comparison
on this workload. A full bootstrap benchmark requires separate runs.

The freight probe changes one dispatch estimate in a private demo copy.
It compares full ledgers for the standard 1,500-tick corpus and requires
hot and edited builds within 0.5 s and 1 s respectively. Inspect each
probe's `report.json`, including `complete` and `failures`, and the per-build
logs. The standalone comparator checks two distinct executable files
and sorted relative manifests of nonempty caches containing `.flimg`,
`.flobj`, `.flbc` or `.o` artifacts. It does not run the bootstrap itself.

### Verify worker scaling on Linux

Use a frozen tree for the compiler, sysroot and package dependencies. Run
this long measurement without competing builds. Each check queues through
the same 1200 MiB wrapper as the incremental probe.

```bash
python3 -B compiler-neo/tests/bench_phase1/bench_verify.py \
  --luna "$LUNA" --out target/verify-scaling --rounds 3
```

The P1 comparison checks the verify package with caching disabled. Each
round rotates the starting worker count among 1, 4 and 16. A run requires
identical ordered diagnostics, warning counts and total task counts per
verification phase. The report retains raw samples, median elapsed time,
median child CPU time including the wrapper, and peak sampled process-tree
RSS. At 16 workers the elapsed median must be no worse than at 4 and the CPU
median must decrease. Per-member timing is enabled at all worker counts.
The probe compares these measurements with each other only. It does not
check certificate equality or measure generated code execution.
