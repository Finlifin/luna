# Issue 0257: Computed `PatView::Then` (`pat and expr is subpat`) Bypasses `Linear` Obligation Checking (`E7409`) and Unconditionally Leaks Owning Values on Matched Wildcard, Mismatch, and Guard Failure

- **Severity**: Sev-0 (`Linear` type soundness bypass + unconditional memory/resource leak across all owning `PatView::Then` intermediate results)
- **Status**: Resolved on branch `swarm/fix-verify` (`affine_cleanup` handles `PatView::Then` in `pattern_drops_linear_payload`/`pat_binds_non_copy` and enforces `docs/control-flow/pattern-matching/index.md:326` by rejecting owning `Linear` (`E7409`) and `Drop` (`E7408`) intermediate values in `and ... is` patterns).
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/affine_cleanup.rs:3498-3545` (`pattern_drops_linear_payload` omits `PatView::Then`), `3625-3830` (`unmatched_pattern_discards_linear` omits `PatView::Then`), `4110` (`pat_binds_non_copy` ignores `next`), `4186-4190` (`bind_pattern` evaluates `value` without checking/tracking drops on `next`)
  - `compiler/fcu_iir/src/llvm_emit.rs:10441-10580` (`collect_wild_drop_targets` omits `PatView::Then`), `11737-11761` (`PatView::Then` emits `next_val` into an untracked SSA value with no wildcard or fail-path cleanup)

## Authoritative Specification
- `docs/control-flow/pattern-matching/index.md:326`:
  > 当前中间结果支持内建标量及具有 Copy 依据的无捕获环境代码值，计算遵循上述观察表达式规则。带拥有型资源、指针或副作用的中间结果仍需独立的失败路径清理与来源运输，当前明确拒绝。
- `docs/resource-management/index.md` / `Linear` contract: values of a `Linear` type must be consumed exactly once on every control-flow path and may never be silently discarded (`E7409`).

## Minimal Self-Contained Repros

### Repro A — 100%-Safe `Linear` Obligation Bypass (`w79_16d_then_linear_drop.fl`)
```flurry
struct Lin { x: i32 }
impl Linear for Lin {}

fn make_lin() -> Lin { return Lin { x: 42 }; }

fn discard_lin_in_then_wild() -> i32 {
    return 1 match {
        _ and make_lin() is _ => 42,
    };
}

enum LinEnum { a(Lin), b(Lin) }

fn make_lin_b() -> LinEnum { return LinEnum.b(Lin { x: 7 }); }

fn discard_lin_in_then_mismatch() -> i32 {
    return 1 match {
        _ and make_lin_b() is LinEnum.a(l) => {
            let Lin { x } = l;
            x
        },
        _ => 42,
    };
}

fn main() -> i32 {
    let a = discard_lin_in_then_wild();
    let b = discard_lin_in_then_mismatch();
    return if a == 42 and b == 42 { 42 } else { 1 };
}
```

### Repro B — Unconditional `Drop` Leak on Mismatch, Guard-Fail, and Matched Wildcard (`w79_16a_computed_pattern_then_leak.fl` + `w79_16k`)
```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

struct Track { id: u64 }
impl Drop for Track {
    fn drop(*self) -> void {
        let _ = DROPS.fetch_add(self.id.*, AtomicOrdering.seq_cst);
    }
}

enum Two { a(Track), b(Track) }

fn make_two_b() -> Two { return Two.b(Track { id: 7u64 }); }
fn make_track() -> Track { return Track { id: 11u64 }; }

fn test_then_unmatched_rvalue() -> u64 {
    let x = 1u64;
    return x match {
        _ and make_two_b() is Two.a(t) => { let _ = t; 1u64 },
        _ => 2u64,
    };
}

fn test_then_guard_fail_leak() -> u64 {
    let x = 1u64;
    return x match {
        _ and make_track() is t if false => { let _ = t; 1u64 },
        _ => 2u64,
    };
}

fn main() -> i32 {
    let _ = test_then_unmatched_rvalue();
    let d1 = DROPS.load(AtomicOrdering.seq_cst);
    let _ = test_then_guard_fail_leak();
    let d2 = DROPS.load(AtomicOrdering.seq_cst);
    if d1 == 7u64 and d2 == 18u64 { return 0; }
    return (100u64 + d1 + d2).as(i32);
}
```

## Exact Expected vs Actual
- **Repro A (`w79_16d`)**:
  - Expected: Compile errors (`E7409` or rejection of owning intermediate results in `PatView::Then` per `docs/control-flow/pattern-matching/index.md:326`).
  - Actual: `check_rc=0`, **`O0=42 | O2=42`** — BOTH `_ and make_lin() is _` and `_ and make_lin_b() is LinEnum.a(l)` silently drop `Linear` values with zero diagnostics!
- **Repro B (`w79_16a` & `w79_16k`)**:
  - Expected: Either compile-time rejection per spec, or `d1 == 7, d2 == 18` (`O0=0 | O2=0`) with full cleanup of intermediate values.
  - Actual: `check_rc=0`, **`O0=100 | O2=100`** (`d1 == 0, d2 == 0` — BOTH mismatched `Two.b(Track(7))` and guard-failed `Track(11)` leak with ZERO drops). In `w79_16k`, even the **matched** wildcard `_ and make_track() is _ => 1` leaks `Track(5)` with ZERO drops (`d1 == 0`)!

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w79_wave19/verify_w79_soundness.py::verify_0257_then_pattern_linear_and_drop_leak`:
- Counterexample: `[val_is_linear = True, val_needs_drop = True, p2_matched = False, compiler_checks_then_linear = False, compiler_emits_then_drop = False]`.

## Root Cause Analysis
1. `compiler/fcu_verify/src/affine_cleanup.rs`:
   - `pattern_drops_linear_payload` (`lines 3498-3545`) and `unmatched_pattern_discards_linear` (`lines 3625-3830`) have no `PatView::Then { first, value, next }` arm and fall into `_ => false`, so `next` is never checked against `self.body.ty(value).core` for discarded `Linear` payloads.
   - `pat_binds_non_copy` (`line 4110`) only inspects `first`, ignoring `next`.
   - `bind_pattern` (`lines 4186-4190`) evaluates `value` and binds `next` without creating a temporary cleanup scope for `value` on mismatch, wildcard, or guard failure.
2. `compiler/fcu_iir/src/llvm_emit.rs`:
   - `collect_wild_drop_targets` (`lines 10441-10580`) omits `PatView::Then`.
   - `emit_pattern_match_inner` (`lines 11737-11761`) emits `let next_val = self.emit_inst(ctx, val_iir)?;` into an untracked SSA value and matches `next` directly against `fail_bb`, leaving `next_val` undropped on wildcard match, pattern mismatch, and guard failure.

## Recommended Fix
1. Enforce `docs/control-flow/pattern-matching/index.md:326` (reject owning/linear intermediate results in `PatView::Then` unless full fail-path cleanup & `Linear` checks are wired), AND/OR
2. Properly handle `PatView::Then { first, value, next }` in `pattern_drops_linear_payload`, `unmatched_pattern_discards_linear`, `pat_binds_non_copy`, `collect_wild_drop_targets`, and `llvm_emit.rs` (materializing owning `next_val` into a tracked temporary with fail-path and wildcard drop glue).
