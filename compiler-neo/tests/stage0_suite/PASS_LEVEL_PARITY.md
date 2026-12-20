# Stage-0 Crate-Level Pass Parity & Phase-2 Porting Inventory

This document inventories all **128 crate-level integration test files (857 `#[test]` functions)** across
the 21 non-`luna` Stage-0 Rust crates (`compiler/*/tests/*.rs`) and maps them against the **1,661 native Flurry
unit tests** currently implemented across the 25 `compiler-neo` packages (`compiler-neo/*/src/**/*.fl`).

> Note: All **88 E2E test files (775 `#[test]`)** in `compiler/luna/tests/*.rs` are migrated into the declarative
> JSON suites under `compiler-neo/tests/stage0_suite/cases/` (`soundness_waves/`, `soundness_fcu/`,
> `e2e_semantics/`, `e2e_cli_and_misc/`). This inventory tracks the remaining **crate-internal pass-level tests**
> for Phase-2 Flurry unit-test porting into `compiler-neo/<pkg>/src/`.

## 1. Crate-to-Package Parity Summary

| Stage-0 Crate | Stage-0 Files | Stage-0 `#[test]` | Target `compiler-neo` Pkg(s) | Existing `compiler-neo` Tests | Porting Priority | Focus Area |
|---|---:|---:|---|---:|---|---|
| `compiler/fcu_verify` | 17 | 101 | `verify` | verify:112 | P0 (Soundness) | Memory-effect, reachability, affine/linear drop, separatedness, continuation & effect reentrancy proofs |
| `compiler/fcu_elab` | 16 | 86 | `elab` | elab:529 | P0 (Soundness) | Type checking, variance, coercions, PTC refinement, trait coherence, impl lookup, pattern views |
| `compiler/comptime_vm` | 9 | 54 | `comptime` | comptime:58 | P0 (Soundness) | Comptime bytecode VM, value-ref mutation, fuel/recursion guards, reflection & meta builders |
| `compiler/fcu_iir` | 2 | 32 | `iir` | iir:51 | P0 (Soundness) | Mono lowering, ABI layout, bitvec/pattern/string lowering, CGU planning & FL3 mangling |
| `compiler/comptime_runtime` | 11 | 69 | `comptime` | comptime:58 | P1 (High) | Comptime runtime host intrinsics, meta value codecs, comptime std/list/str operations |
| `compiler/fcu_ptc` | 1 | 10 | `elab` | elab:529 | P1 (High) | Proposition/Type Constraint solver (`inline if`/`inline when` type narrowing & occurrence typing) |
| `compiler/fcu_tyres` | 1 | 14 | `resolution` | resolution:57 | P1 (High) | Type resolution, trait obligation selection & coherence tables |
| `compiler/fcu` | 2 | 14 | `fcu` | fcu:33 | P1 (High) | Dense decl tables, `.flimg` binary cache, summary interning & stable hashes |
| `compiler/bitvec_opt` | 2 | 25 | `iir / flow_ir` | iir:51 + flow_ir:22 | P1 (High) | BitVec/SWAR/SIMD loop recognition & algebraic optimization passes |
| `compiler/pattern_automata` | 2 | 26 | `iir / elab` | iir:51 + elab:529 | P1 (High) | Pattern exhaustiveness matrix & Decision DAG compilation |
| `compiler/parse` | 25 | 146 | `syntax` | syntax:36 | P1 (High) | Recursive-descent/Pratt grammar, operator postfixes, error recovery & spans |
| `compiler/hir` | 12 | 79 | `hir` | hir:33 | P1 (High) | AST->HIR lowering, macro/attribute normalization & desugaring |
| `compiler/resolve` | 7 | 46 | `resolve` | resolve:47 | P1 (High) | Name/module/visibility/import/prelude resolution & cycle diagnostics |
| `compiler/macro_expander` | 6 | 36 | `hir / syntax` | hir:33 + syntax:36 | P1 (High) | Template/macro hygiene, splice expansion & error recovery |
| `compiler/body_ir` | 2 | 8 | `body_ir` | body_ir:40 | P2 (Medium) | BodyIR builder, SSA/CFG invariants & span/local metadata |
| `compiler/semantic_pool` | 4 | 16 | `pool` | pool:56 | P2 (Medium) | Lock-free interning pool, canonical types, symbols & NF term equality |
| `compiler/lex` | 2 | 28 | `lex` | lex:18 | P2 (Medium) | Tokenization, string/numeric/symbol literals & trivia preservation |
| `compiler/ast` | 1 | 9 | `syntax` | syntax:36 | P2 (Medium) | AST node invariants & S-expression display |
| `compiler/ast_lowering` | 2 | 5 | `hir` | hir:33 | P2 (Medium) | Legacy AST->HIR lowering edge cases |
| `compiler/fmt` | 3 | 42 | `fmt` | fmt:37 | P2 (Medium) | Formatter layout engine, comments, `--%` directives & `flurryfmt.fl` config |
| `compiler/anar` | 1 | 11 | `driver` | driver:352 | P2 (Medium) | JSON-RPC framing, LSP analysis protocol & package manifest tooling |
| **Total (21 Stage-0 Crates)** | **128** | **857** | **25 `compiler-neo` pkgs** | **1,661 total** | — | — |

### Additional Native-Stack `compiler-neo` Packages (No Stage-0 Equivalent)

These `compiler-neo` packages implement the Proposal 0013 self-hosted native stack and have their own native test suites:

- `compiler-neo/base`: 12 `.fl` files, **12 tests**
- `compiler-neo/pipeline`: 12 `.fl` files, **10 tests**
- `compiler-neo/egraph`: 17 `.fl` files, **17 tests**
- `compiler-neo/flow_ir`: 26 `.fl` files, **22 tests**
- `compiler-neo/mach_ir`: 20 `.fl` files, **37 tests**
- `compiler-neo/target_x86_64`: 30 `.fl` files, **17 tests**
- `compiler-neo/target_wasm`: 14 `.fl` files, **11 tests**
- `compiler-neo/hydrate`: 22 `.fl` files, **11 tests**
- `compiler-neo/flurry_rt`: 12 `.fl` files, **10 tests**
- `compiler-neo/backend_llvm`: 51 `.fl` files, **41 tests**
- `compiler-neo/luna`: 10 `.fl` files, **14 tests**

## 2. Phase-2 P0 Priority Backlog — Soundness Wave & Regression Unit Tests (30 Files / 133 `#[test]`)

These files directly lock down historical soundness findings (Waves 1–18, Rounds 2–4) at the pass level
(`verify`, `elab`, `comptime`, `iir`) without waiting for full end-to-end codegen. They MUST be ported first
into native Flurry `test` modules under `compiler-neo/<pkg>/src/` during Phase 2, preserving every negative
rejection, diagnostic code, and boundary edge case (`AGENTS.md` §1):

| # | Stage-0 Test File | `#[test]` | Lines | Target `compiler-neo` Module | Recommended Wave |
|---:|---|---:|---:|---|---|
| 1 | `compiler/fcu_verify/tests/soundness_wave10_verify.rs` | 3 | 1290 | `compiler-neo/verify/src/tests_soundness_wave10_verify.fl` | Phase 2A (Verifier first) |
| 2 | `compiler/fcu_verify/tests/soundness_wave12_verify.rs` | 2 | 530 | `compiler-neo/verify/src/tests_soundness_wave12_verify.fl` | Phase 2A (Verifier first) |
| 3 | `compiler/fcu_verify/tests/soundness_wave13_verify.rs` | 2 | 972 | `compiler-neo/verify/src/tests_soundness_wave13_verify.fl` | Phase 2A (Verifier first) |
| 4 | `compiler/fcu_verify/tests/soundness_wave15_verify.rs` | 1 | 312 | `compiler-neo/verify/src/tests_soundness_wave15_verify.fl` | Phase 2A (Verifier first) |
| 5 | `compiler/fcu_verify/tests/soundness_wave16_verify.rs` | 1 | 482 | `compiler-neo/verify/src/tests_soundness_wave16_verify.fl` | Phase 2A (Verifier first) |
| 6 | `compiler/fcu_verify/tests/soundness_wave17_verify.rs` | 1 | 942 | `compiler-neo/verify/src/tests_soundness_wave17_verify.fl` | Phase 2A (Verifier first) |
| 7 | `compiler/fcu_verify/tests/soundness_wave18_verify.rs` | 1 | 425 | `compiler-neo/verify/src/tests_soundness_wave18_verify.fl` | Phase 2A (Verifier first) |
| 8 | `compiler/fcu_verify/tests/soundness_wave1_verify.rs` | 12 | 2285 | `compiler-neo/verify/src/tests_soundness_wave1_verify.fl` | Phase 2A (Verifier first) |
| 9 | `compiler/fcu_verify/tests/soundness_wave4_verify.rs` | 8 | 1352 | `compiler-neo/verify/src/tests_soundness_wave4_verify.fl` | Phase 2A (Verifier first) |
| 10 | `compiler/fcu_verify/tests/soundness_wave5_verify.rs` | 7 | 1751 | `compiler-neo/verify/src/tests_soundness_wave5_verify.fl` | Phase 2A (Verifier first) |
| 11 | `compiler/fcu_verify/tests/soundness_wave6_verify.rs` | 7 | 1758 | `compiler-neo/verify/src/tests_soundness_wave6_verify.fl` | Phase 2A (Verifier first) |
| 12 | `compiler/fcu_verify/tests/soundness_wave7_verify.rs` | 4 | 872 | `compiler-neo/verify/src/tests_soundness_wave7_verify.fl` | Phase 2A (Verifier first) |
| 13 | `compiler/fcu_verify/tests/soundness_wave8_verify.rs` | 4 | 1018 | `compiler-neo/verify/src/tests_soundness_wave8_verify.fl` | Phase 2A (Verifier first) |
| 14 | `compiler/fcu_verify/tests/soundness_wave9_verify.rs` | 5 | 1379 | `compiler-neo/verify/src/tests_soundness_wave9_verify.fl` | Phase 2A (Verifier first) |
| 15 | `compiler/fcu_elab/tests/coherence_multiparam_soundness.rs` | 2 | 141 | `compiler-neo/elab/src/tests_coherence_multiparam_soundness.fl` | Phase 2B (Elab & PTC) |
| 16 | `compiler/fcu_elab/tests/ptc_bridge_soundness.rs` | 5 | 518 | `compiler-neo/elab/src/tests_ptc_bridge_soundness.fl` | Phase 2B (Elab & PTC) |
| 17 | `compiler/fcu_elab/tests/soundness_wave10_elab.rs` | 3 | 282 | `compiler-neo/elab/src/tests_soundness_wave10_elab.fl` | Phase 2B (Elab & PTC) |
| 18 | `compiler/fcu_elab/tests/soundness_wave12_elab.rs` | 2 | 231 | `compiler-neo/elab/src/tests_soundness_wave12_elab.fl` | Phase 2B (Elab & PTC) |
| 19 | `compiler/fcu_elab/tests/soundness_wave15_elab.rs` | 2 | 201 | `compiler-neo/elab/src/tests_soundness_wave15_elab.fl` | Phase 2B (Elab & PTC) |
| 20 | `compiler/fcu_elab/tests/soundness_wave16_elab.rs` | 3 | 370 | `compiler-neo/elab/src/tests_soundness_wave16_elab.fl` | Phase 2B (Elab & PTC) |
| 21 | `compiler/fcu_elab/tests/soundness_wave17_elab.rs` | 2 | 336 | `compiler-neo/elab/src/tests_soundness_wave17_elab.fl` | Phase 2B (Elab & PTC) |
| 22 | `compiler/fcu_elab/tests/soundness_wave3_elab.rs` | 14 | 791 | `compiler-neo/elab/src/tests_soundness_wave3_elab.fl` | Phase 2B (Elab & PTC) |
| 23 | `compiler/fcu_elab/tests/soundness_wave5_elab.rs` | 6 | 909 | `compiler-neo/elab/src/tests_soundness_wave5_elab.fl` | Phase 2B (Elab & PTC) |
| 24 | `compiler/fcu_elab/tests/soundness_wave6_elab.rs` | 7 | 674 | `compiler-neo/elab/src/tests_soundness_wave6_elab.fl` | Phase 2B (Elab & PTC) |
| 25 | `compiler/fcu_elab/tests/soundness_wave7_elab.rs` | 9 | 765 | `compiler-neo/elab/src/tests_soundness_wave7_elab.fl` | Phase 2B (Elab & PTC) |
| 26 | `compiler/fcu_elab/tests/soundness_wave8_elab.rs` | 5 | 488 | `compiler-neo/elab/src/tests_soundness_wave8_elab.fl` | Phase 2B (Elab & PTC) |
| 27 | `compiler/fcu_elab/tests/soundness_wave9_elab.rs` | 6 | 540 | `compiler-neo/elab/src/tests_soundness_wave9_elab.fl` | Phase 2B (Elab & PTC) |
| 28 | `compiler/fcu_elab/tests/visibility_soundness.rs` | 5 | 508 | `compiler-neo/elab/src/tests_visibility_soundness.fl` | Phase 2B (Elab & PTC) |
| 29 | `compiler/comptime_vm/tests/soundness_wave15_vm.rs` | 2 | 302 | `compiler-neo/comptime/src/tests_soundness_wave15_vm.fl` | Phase 2C (Comptime VM) |
| 30 | `compiler/comptime_vm/tests/soundness_wave18_vm.rs` | 2 | 402 | `compiler-neo/comptime/src/tests_soundness_wave18_vm.fl` | Phase 2C (Comptime VM) |

### Phase-2 Execution Order
1. **Phase 2A (`compiler-neo/verify`)**: Port all 14 `compiler/fcu_verify/tests/soundness_wave*_verify.rs` files (memory effects `E7301`, view invalidation `E7302`, enum layout overwrite `E7303`, reachability `E7304`/`E7305`, local escape `E7306`, `separated` proofs `E7307`, linear/affine move & loop drop `E7401`–`E7406`), plus `arith_termination_osl_tests.rs`, `fcu_verify_tests.rs`, and `projection_paths.rs`.
2. **Phase 2B (`compiler-neo/elab`)**: Port all 14 `compiler/fcu_elab/tests/*soundness*.rs` files (`coherence_multiparam_soundness.rs`, `ptc_bridge_soundness.rs`, `visibility_soundness.rs`, and `soundness_wave{3,5..10,12,15..17}_elab.rs`).
3. **Phase 2C (`compiler-neo/comptime`)**: Port both `compiler/comptime_vm/tests/soundness_wave{15,18}_vm.rs` files plus `slots_and_no_pointers.rs`, `primitive_integer_casts.rs`, and `suspend_resume_cont.rs`.
4. **Phase 2D (`compiler-neo/iir`)**: Port `compiler/fcu_iir/tests/{iir_lowering_and_verify,cgu_and_llvm_emit}.rs`, `compiler/bitvec_opt/tests/*.rs`, and `compiler/pattern_automata/tests/*.rs`.
5. **Phase 2E (`compiler-neo/{syntax,hir,resolve,fmt,driver}`)**: Close remaining frontend/parser/macro/formatter coverage gaps from Section 3 where not already superseded by `compiler-neo`'s existing unit tests.

## 3. Complete File-by-File Inventory (All 128 Stage-0 Crate Test Files / 857 `#[test]`)

| # | Stage-0 Crate | File | `#[test]` | Lines | Target `compiler-neo` Pkg | Priority Tier |
|---:|---|---|---:|---:|---|---|
| 1 | `fcu_verify` | `compiler/fcu_verify/tests/arith_termination_osl_tests.rs` | 10 | 1098 | `verify` | P1-CoreSemantics |
| 2 | `fcu_verify` | `compiler/fcu_verify/tests/fcu_verify_tests.rs` | 30 | 3773 | `verify` | P1-CoreSemantics |
| 3 | `fcu_verify` | `compiler/fcu_verify/tests/projection_paths.rs` | 3 | 90 | `verify` | P1-CoreSemantics |
| 4 | `fcu_verify` | `compiler/fcu_verify/tests/soundness_wave10_verify.rs` | 3 | 1290 | `verify` | P0-Soundness |
| 5 | `fcu_verify` | `compiler/fcu_verify/tests/soundness_wave12_verify.rs` | 2 | 530 | `verify` | P0-Soundness |
| 6 | `fcu_verify` | `compiler/fcu_verify/tests/soundness_wave13_verify.rs` | 2 | 972 | `verify` | P0-Soundness |
| 7 | `fcu_verify` | `compiler/fcu_verify/tests/soundness_wave15_verify.rs` | 1 | 312 | `verify` | P0-Soundness |
| 8 | `fcu_verify` | `compiler/fcu_verify/tests/soundness_wave16_verify.rs` | 1 | 482 | `verify` | P0-Soundness |
| 9 | `fcu_verify` | `compiler/fcu_verify/tests/soundness_wave17_verify.rs` | 1 | 942 | `verify` | P0-Soundness |
| 10 | `fcu_verify` | `compiler/fcu_verify/tests/soundness_wave18_verify.rs` | 1 | 425 | `verify` | P0-Soundness |
| 11 | `fcu_verify` | `compiler/fcu_verify/tests/soundness_wave1_verify.rs` | 12 | 2285 | `verify` | P0-Soundness |
| 12 | `fcu_verify` | `compiler/fcu_verify/tests/soundness_wave4_verify.rs` | 8 | 1352 | `verify` | P0-Soundness |
| 13 | `fcu_verify` | `compiler/fcu_verify/tests/soundness_wave5_verify.rs` | 7 | 1751 | `verify` | P0-Soundness |
| 14 | `fcu_verify` | `compiler/fcu_verify/tests/soundness_wave6_verify.rs` | 7 | 1758 | `verify` | P0-Soundness |
| 15 | `fcu_verify` | `compiler/fcu_verify/tests/soundness_wave7_verify.rs` | 4 | 872 | `verify` | P0-Soundness |
| 16 | `fcu_verify` | `compiler/fcu_verify/tests/soundness_wave8_verify.rs` | 4 | 1018 | `verify` | P0-Soundness |
| 17 | `fcu_verify` | `compiler/fcu_verify/tests/soundness_wave9_verify.rs` | 5 | 1379 | `verify` | P0-Soundness |
| 18 | `fcu_elab` | `compiler/fcu_elab/tests/coherence_multiparam_soundness.rs` | 2 | 141 | `elab` | P0-Soundness |
| 19 | `fcu_elab` | `compiler/fcu_elab/tests/fcu_elab_e2e.rs` | 10 | 2034 | `elab` | P1-CoreSemantics |
| 20 | `fcu_elab` | `compiler/fcu_elab/tests/norm_cont_e2e.rs` | 5 | 1324 | `elab` | P1-CoreSemantics |
| 21 | `fcu_elab` | `compiler/fcu_elab/tests/ptc_bridge_soundness.rs` | 5 | 518 | `elab` | P0-Soundness |
| 22 | `fcu_elab` | `compiler/fcu_elab/tests/soundness_wave10_elab.rs` | 3 | 282 | `elab` | P0-Soundness |
| 23 | `fcu_elab` | `compiler/fcu_elab/tests/soundness_wave12_elab.rs` | 2 | 231 | `elab` | P0-Soundness |
| 24 | `fcu_elab` | `compiler/fcu_elab/tests/soundness_wave15_elab.rs` | 2 | 201 | `elab` | P0-Soundness |
| 25 | `fcu_elab` | `compiler/fcu_elab/tests/soundness_wave16_elab.rs` | 3 | 370 | `elab` | P0-Soundness |
| 26 | `fcu_elab` | `compiler/fcu_elab/tests/soundness_wave17_elab.rs` | 2 | 336 | `elab` | P0-Soundness |
| 27 | `fcu_elab` | `compiler/fcu_elab/tests/soundness_wave3_elab.rs` | 14 | 791 | `elab` | P0-Soundness |
| 28 | `fcu_elab` | `compiler/fcu_elab/tests/soundness_wave5_elab.rs` | 6 | 909 | `elab` | P0-Soundness |
| 29 | `fcu_elab` | `compiler/fcu_elab/tests/soundness_wave6_elab.rs` | 7 | 674 | `elab` | P0-Soundness |
| 30 | `fcu_elab` | `compiler/fcu_elab/tests/soundness_wave7_elab.rs` | 9 | 765 | `elab` | P0-Soundness |
| 31 | `fcu_elab` | `compiler/fcu_elab/tests/soundness_wave8_elab.rs` | 5 | 488 | `elab` | P0-Soundness |
| 32 | `fcu_elab` | `compiler/fcu_elab/tests/soundness_wave9_elab.rs` | 6 | 540 | `elab` | P0-Soundness |
| 33 | `fcu_elab` | `compiler/fcu_elab/tests/visibility_soundness.rs` | 5 | 508 | `elab` | P0-Soundness |
| 34 | `comptime_vm` | `compiler/comptime_vm/tests/arena_and_bc_v2.rs` | 6 | 1059 | `comptime` | P1-CoreSemantics |
| 35 | `comptime_vm` | `compiler/comptime_vm/tests/fcu_memo_synth_reflection.rs` | 12 | 2151 | `comptime` | P1-CoreSemantics |
| 36 | `comptime_vm` | `compiler/comptime_vm/tests/jit_parity_and_perf.rs` | 5 | 853 | `comptime` | P1-CoreSemantics |
| 37 | `comptime_vm` | `compiler/comptime_vm/tests/primitive_integer_casts.rs` | 2 | 149 | `comptime` | P1-CoreSemantics |
| 38 | `comptime_vm` | `compiler/comptime_vm/tests/slots_and_no_pointers.rs` | 6 | 1261 | `comptime` | P1-CoreSemantics |
| 39 | `comptime_vm` | `compiler/comptime_vm/tests/soundness_wave15_vm.rs` | 2 | 302 | `comptime` | P0-Soundness |
| 40 | `comptime_vm` | `compiler/comptime_vm/tests/soundness_wave18_vm.rs` | 2 | 402 | `comptime` | P0-Soundness |
| 41 | `comptime_vm` | `compiler/comptime_vm/tests/suspend_resume_cont.rs` | 5 | 790 | `comptime` | P1-CoreSemantics |
| 42 | `comptime_vm` | `compiler/comptime_vm/tests/tier_parity.rs` | 14 | 1818 | `comptime` | P1-CoreSemantics |
| 43 | `fcu_iir` | `compiler/fcu_iir/tests/cgu_and_llvm_emit.rs` | 21 | 3970 | `iir` | P1-CoreSemantics |
| 44 | `fcu_iir` | `compiler/fcu_iir/tests/iir_lowering_and_verify.rs` | 11 | 1400 | `iir` | P1-CoreSemantics |
| 45 | `comptime_runtime` | `compiler/comptime_runtime/tests/bitvec.rs` | 6 | 221 | `comptime` | P2-FrontendOpt |
| 46 | `comptime_runtime` | `compiler/comptime_runtime/tests/bitvec_integer.rs` | 2 | 67 | `comptime` | P2-FrontendOpt |
| 47 | `comptime_runtime` | `compiler/comptime_runtime/tests/decimal.rs` | 18 | 772 | `comptime` | P2-FrontendOpt |
| 48 | `comptime_runtime` | `compiler/comptime_runtime/tests/float16.rs` | 6 | 244 | `comptime` | P2-FrontendOpt |
| 49 | `comptime_runtime` | `compiler/comptime_runtime/tests/float16_arithmetic.rs` | 6 | 239 | `comptime` | P2-FrontendOpt |
| 50 | `comptime_runtime` | `compiler/comptime_runtime/tests/float16_fma.rs` | 2 | 51 | `comptime` | P2-FrontendOpt |
| 51 | `comptime_runtime` | `compiler/comptime_runtime/tests/float16_integral.rs` | 1 | 62 | `comptime` | P2-FrontendOpt |
| 52 | `comptime_runtime` | `compiler/comptime_runtime/tests/ieee.rs` | 4 | 122 | `comptime` | P2-FrontendOpt |
| 53 | `comptime_runtime` | `compiler/comptime_runtime/tests/integer.rs` | 11 | 423 | `comptime` | P2-FrontendOpt |
| 54 | `comptime_runtime` | `compiler/comptime_runtime/tests/machine.rs` | 4 | 179 | `comptime` | P2-FrontendOpt |
| 55 | `comptime_runtime` | `compiler/comptime_runtime/tests/object.rs` | 9 | 235 | `comptime` | P2-FrontendOpt |
| 56 | `fcu_ptc` | `compiler/fcu_ptc/tests/fcu_ptc_tests.rs` | 10 | 2095 | `elab` | P1-CoreSemantics |
| 57 | `fcu_tyres` | `compiler/fcu_tyres/tests/fcu_tyres_tests.rs` | 14 | 3509 | `resolution` | P1-CoreSemantics |
| 58 | `fcu` | `compiler/fcu/tests/concurrency_stress.rs` | 8 | 545 | `fcu` | P2-FrontendOpt |
| 59 | `fcu` | `compiler/fcu/tests/dep_graph_and_flimg.rs` | 6 | 480 | `fcu` | P2-FrontendOpt |
| 60 | `bitvec_opt` | `compiler/bitvec_opt/tests/bitvec_opt_tests.rs` | 19 | 2007 | `iir / flow_ir` | P2-FrontendOpt |
| 61 | `bitvec_opt` | `compiler/bitvec_opt/tests/tensor_and_combinator_fusion_tests.rs` | 6 | 328 | `iir / flow_ir` | P2-FrontendOpt |
| 62 | `pattern_automata` | `compiler/pattern_automata/tests/float_str_symbol_tests.rs` | 5 | 258 | `iir / elab` | P2-FrontendOpt |
| 63 | `pattern_automata` | `compiler/pattern_automata/tests/pattern_automata_tests.rs` | 21 | 2252 | `iir / elab` | P2-FrontendOpt |
| 64 | `parse` | `compiler/parse/tests/assignments.rs` | 4 | 117 | `syntax` | P2-FrontendOpt |
| 65 | `parse` | `compiler/parse/tests/atomic_layout.rs` | 1 | 49 | `syntax` | P2-FrontendOpt |
| 66 | `parse` | `compiler/parse/tests/attribute_boundaries.rs` | 2 | 70 | `syntax` | P2-FrontendOpt |
| 67 | `parse` | `compiler/parse/tests/closure_types.rs` | 10 | 278 | `syntax` | P2-FrontendOpt |
| 68 | `parse` | `compiler/parse/tests/cmtt.rs` | 5 | 144 | `syntax` | P2-FrontendOpt |
| 69 | `parse` | `compiler/parse/tests/defer.rs` | 2 | 55 | `syntax` | P2-FrontendOpt |
| 70 | `parse` | `compiler/parse/tests/derivation.rs` | 10 | 251 | `syntax` | P2-FrontendOpt |
| 71 | `parse` | `compiler/parse/tests/diagnostics.rs` | 11 | 699 | `syntax` | P2-FrontendOpt |
| 72 | `parse` | `compiler/parse/tests/effects.rs` | 8 | 161 | `syntax` | P2-FrontendOpt |
| 73 | `parse` | `compiler/parse/tests/enum_configurations.rs` | 2 | 75 | `syntax` | P2-FrontendOpt |
| 74 | `parse` | `compiler/parse/tests/extended_calls.rs` | 5 | 116 | `syntax` | P2-FrontendOpt |
| 75 | `parse` | `compiler/parse/tests/fragments.rs` | 4 | 160 | `syntax` | P2-FrontendOpt |
| 76 | `parse` | `compiler/parse/tests/incremental_stage3_stage4.rs` | 4 | 331 | `syntax` | P2-FrontendOpt |
| 77 | `parse` | `compiler/parse/tests/indexing.rs` | 3 | 69 | `syntax` | P2-FrontendOpt |
| 78 | `parse` | `compiler/parse/tests/literals.rs` | 20 | 426 | `syntax` | P2-FrontendOpt |
| 79 | `parse` | `compiler/parse/tests/named_impl_derive.rs` | 7 | 274 | `syntax` | P2-FrontendOpt |
| 80 | `parse` | `compiler/parse/tests/object_literals.rs` | 3 | 65 | `syntax` | P2-FrontendOpt |
| 81 | `parse` | `compiler/parse/tests/operator_postfix.rs` | 5 | 174 | `syntax` | P2-FrontendOpt |
| 82 | `parse` | `compiler/parse/tests/precedence.rs` | 14 | 479 | `syntax` | P2-FrontendOpt |
| 83 | `parse` | `compiler/parse/tests/predicate_statements.rs` | 2 | 62 | `syntax` | P2-FrontendOpt |
| 84 | `parse` | `compiler/parse/tests/refinements.rs` | 2 | 39 | `syntax` | P2-FrontendOpt |
| 85 | `parse` | `compiler/parse/tests/test_templates.rs` | 7 | 196 | `syntax` | P2-FrontendOpt |
| 86 | `parse` | `compiler/parse/tests/token_buffer.rs` | 6 | 209 | `syntax` | P2-FrontendOpt |
| 87 | `parse` | `compiler/parse/tests/trait_clauses.rs` | 7 | 168 | `syntax` | P2-FrontendOpt |
| 88 | `parse` | `compiler/parse/tests/while_patterns.rs` | 2 | 60 | `syntax` | P2-FrontendOpt |
| 89 | `hir` | `compiler/hir/tests/definition_interfaces.rs` | 5 | 364 | `hir` | P2-FrontendOpt |
| 90 | `hir` | `compiler/hir/tests/definition_members.rs` | 1 | 74 | `hir` | P2-FrontendOpt |
| 91 | `hir` | `compiler/hir/tests/definition_nodes.rs` | 2 | 102 | `hir` | P2-FrontendOpt |
| 92 | `hir` | `compiler/hir/tests/definitions.rs` | 24 | 1237 | `hir` | P2-FrontendOpt |
| 93 | `hir` | `compiler/hir/tests/display.rs` | 21 | 1915 | `hir` | P2-FrontendOpt |
| 94 | `hir` | `compiler/hir/tests/enum_assembly.rs` | 4 | 261 | `hir` | P2-FrontendOpt |
| 95 | `hir` | `compiler/hir/tests/function_assembly.rs` | 4 | 291 | `hir` | P2-FrontendOpt |
| 96 | `hir` | `compiler/hir/tests/impl_assembly.rs` | 2 | 87 | `hir` | P2-FrontendOpt |
| 97 | `hir` | `compiler/hir/tests/incremental_hash_and_provenance.rs` | 4 | 697 | `hir` | P2-FrontendOpt |
| 98 | `hir` | `compiler/hir/tests/publication_budget.rs` | 5 | 194 | `hir` | P2-FrontendOpt |
| 99 | `hir` | `compiler/hir/tests/struct_assembly.rs` | 6 | 237 | `hir` | P2-FrontendOpt |
| 100 | `hir` | `compiler/hir/tests/type_assembly.rs` | 1 | 65 | `hir` | P2-FrontendOpt |
| 101 | `resolve` | `compiler/resolve/tests/access.rs` | 4 | 108 | `resolve` | P2-FrontendOpt |
| 102 | `resolve` | `compiler/resolve/tests/deferred_outputs.rs` | 6 | 281 | `resolve` | P2-FrontendOpt |
| 103 | `resolve` | `compiler/resolve/tests/incremental_locality.rs` | 4 | 360 | `resolve` | P2-FrontendOpt |
| 104 | `resolve` | `compiler/resolve/tests/packages.rs` | 14 | 619 | `resolve` | P2-FrontendOpt |
| 105 | `resolve` | `compiler/resolve/tests/prelude_providers.rs` | 1 | 96 | `resolve` | P2-FrontendOpt |
| 106 | `resolve` | `compiler/resolve/tests/single_imports.rs` | 9 | 176 | `resolve` | P2-FrontendOpt |
| 107 | `resolve` | `compiler/resolve/tests/trait_sources.rs` | 8 | 279 | `resolve` | P2-FrontendOpt |
| 108 | `macro_expander` | `compiler/macro_expander/tests/ast_macros.rs` | 3 | 442 | `hir / syntax` | P2-FrontendOpt |
| 109 | `macro_expander` | `compiler/macro_expander/tests/locality_and_fingerprints.rs` | 4 | 377 | `hir / syntax` | P2-FrontendOpt |
| 110 | `macro_expander` | `compiler/macro_expander/tests/peg_macros.rs` | 4 | 570 | `hir / syntax` | P2-FrontendOpt |
| 111 | `macro_expander` | `compiler/macro_expander/tests/raw_and_imports.rs` | 8 | 798 | `hir / syntax` | P2-FrontendOpt |
| 112 | `macro_expander` | `compiler/macro_expander/tests/template_macros.rs` | 9 | 272 | `hir / syntax` | P2-FrontendOpt |
| 113 | `macro_expander` | `compiler/macro_expander/tests/wl05_macros.rs` | 8 | 412 | `hir / syntax` | P2-FrontendOpt |
| 114 | `body_ir` | `compiler/body_ir/tests/ops_and_patterns.rs` | 4 | 1511 | `body_ir` | P3-InfraTooling |
| 115 | `body_ir` | `compiler/body_ir/tests/plans_contracts_pod_display.rs` | 4 | 650 | `body_ir` | P3-InfraTooling |
| 116 | `semantic_pool` | `compiler/semantic_pool/tests/concurrency_stress.rs` | 1 | 164 | `pool` | P3-InfraTooling |
| 117 | `semantic_pool` | `compiler/semantic_pool/tests/mounted_and_worlds.rs` | 5 | 939 | `pool` | P3-InfraTooling |
| 118 | `semantic_pool` | `compiler/semantic_pool/tests/runtime_env_and_open_key.rs` | 3 | 431 | `pool` | P3-InfraTooling |
| 119 | `semantic_pool` | `compiler/semantic_pool/tests/term_roundtrip.rs` | 7 | 1197 | `pool` | P3-InfraTooling |
| 120 | `lex` | `compiler/lex/tests/literals.rs` | 23 | 560 | `lex` | P3-InfraTooling |
| 121 | `lex` | `compiler/lex/tests/separated_ops.rs` | 5 | 130 | `lex` | P3-InfraTooling |
| 122 | `ast` | `compiler/ast/tests/arena_queries.rs` | 9 | 189 | `syntax` | P3-InfraTooling |
| 123 | `ast_lowering` | `compiler/ast_lowering/tests/incremental_lowering.rs` | 4 | 431 | `hir` | P3-InfraTooling |
| 124 | `ast_lowering` | `compiler/ast_lowering/tests/memory_effects_lowering.rs` | 1 | 216 | `hir` | P3-InfraTooling |
| 125 | `fmt` | `compiler/fmt/tests/named_impl_derive.rs` | 3 | 143 | `fmt` | P3-InfraTooling |
| 126 | `fmt` | `compiler/fmt/tests/stage1_foundation.rs` | 15 | 571 | `fmt` | P3-InfraTooling |
| 127 | `fmt` | `compiler/fmt/tests/stage2_formatting.rs` | 24 | 965 | `fmt` | P3-InfraTooling |
| 128 | `anar` | `compiler/anar/tests/lsp_integration.rs` | 11 | 1800 | `driver` | P3-InfraTooling |

---
*Generated deterministically from live repository crate test files and `compiler-neo/*/src/*.fl` inventories.*
