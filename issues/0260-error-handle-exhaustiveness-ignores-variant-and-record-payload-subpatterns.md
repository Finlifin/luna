# Issue 0260: Error Handler (`! { ... }`) Exhaustiveness Checker Ignores Variant and Record Payload Subpatterns (Missing `E2244`)

- **Severity**: Sev-0 (Missing `E2244` non-exhaustive error handler diagnostic resulting in unhandled runtime error trap)
- **Status**: Resolved (fixed in `dev@e3b8851c` via `is_irrefutable_body_pat` payload checks on `PatView::Variant` and `PatView::Record` in `record_pat_coverage`; verified with E2E regression test `issue_0260_error_handle_exhaustiveness_checks_variant_and_record_payloads`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:9193-9281` (`record_pat_coverage` in `check_error_handle_exhaustiveness` ignores payload subpatterns of `PatView::Variant` and field subpatterns of `PatView::Record`)

## Authoritative Specification
- `docs/algebraic-effect-and-delimited-continuation/error-handling.md`:
  - An error handler block (`expr ! { ... }`) in a function whose return error row does not include error type `E` must exhaustively cover all values of `E`; otherwise compilation must fail with `E2244` ("non-exhaustive error handler").

## Minimal Self-Contained Repro (`w80_3b_error_handle_enum_payload_trap.fl`)
```flurry
enum SampleErr {
    Code(u64),
}

fn fail_enum(v: u64) -> !SampleErr i32 {
    return error SampleErr.Code(v);
}

fn handle_enum_partial(v: u64) -> i32 {
    -- Only handles `SampleErr.Code(1u64)`; misses all `v != 1u64`.
    -- Must be rejected with E2244 because `handle_enum_partial` returns `i32`.
    return fail_enum(v) ! {
        SampleErr.Code(1u64) => 10,
    };
}

fn main() -> i32 {
    return handle_enum_partial(2u64);
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra1 --sysroot tmp/formals/deep-audit/library-s1-astra1`:
- **Expected**: `luna check` must reject `handle_enum_partial` with `E2244` (non-exhaustive error handler for `SampleErr.Code(_)`).
- **Actual**: `luna check` exits `0` with no diagnostics; compiled binary reaches the compiler-emitted unreachable trap on `v = 2u64` with exit status **`O0=132 | O2=132`**.

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w80_wave20/verify_w80_soundness.py::verify_0260_error_handle_payload_exhaustiveness`:
- Counterexample: `[payload = 2, compiler_marks_variant_covered = True]` — `SampleErr.Code(2)` is unmatched at runtime despite the coverage checker accepting the handler as exhaustive.

## Root Cause Analysis
In `compiler/fcu_elab/src/exprs.rs:9256-9278`:
```rust
body_ir::PatView::VariantUnit { declaration, index }
| body_ir::PatView::Variant {
    declaration, index, ..
} => {
    if target_decl == Some(declaration) && !matched_variants.contains(&index) {
        matched_variants.push(index);
    }
}
...
body_ir::PatView::Record { declaration, .. } => {
    if target_decl == Some(declaration) {
        *covers_all = true;
    }
}
```
`record_pat_coverage` records an enum variant `index` (or a struct `Record`) as completely covered purely from its outer constructor tag, without inspecting `fields` for refutable payload subpatterns (such as `1u64`, nested enum variants, `PatView::Guard`, or `PatView::Then`). As a result, a single arm `SampleErr.Code(1u64) => 10` marks variant `0` fully covered, suppressing `E2244` and omitting error propagation/fallback arms, so any other payload value hits `match_trap` at runtime.

## Recommended Fix
1. For `PatView::Variant { declaration, index, fields }` and `PatView::Record { declaration, fields }`, only mark the variant/record as trivially covered when all `fields` are provably irrefutable (or delegate error-row exhaustiveness checking to the full `pattern_automata` exhaustiveness checker used for `match` expressions so multi-arm coverage over finite payload types like `bool` or nested enums is also handled accurately).
2. Ensure nested `PatView::Guard` and refutable `PatView::Then` patterns inside error handler arms are never counted as full coverage.
