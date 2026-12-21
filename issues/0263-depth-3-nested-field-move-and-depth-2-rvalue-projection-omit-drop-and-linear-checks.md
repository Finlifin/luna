# Issue 0263: Depth >= 3 Local Nested Field Move (`o.a.b.c`) and Depth >= 2 Rvalue Projection (`make().a.b`) Omit Custom-`Drop`, Sibling-`Drop`, and `Linear` Cleanup Checks

- **Severity**: Sev-0 (Missing `E7408` / `E7409` diagnostics causing skipped custom `Drop.drop`, leaked sibling `Drop` fields, and silently discarded `Linear` fields)
- **Status**: Resolved on branch `swarm/fix-verify` (both local and temporary rvalue projection chains walk all depths of `steps`, enforcing custom `Drop` (`E7408`), intermediate `Drop` siblings (`E7408`), and unconsumed `Linear` siblings (`E7409`)).
- **Related**: Repro A overlaps `issues/0234-affine-cleanup-depth3-nested-field-move-leaks-linear-drop-and-skips-custom-drop.md`; Repro B (`affine_cleanup.rs:2046-2072`, depth >= 2 rvalue temporary projection `make_outer().mid.keep`) is net-new.
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/affine_cleanup.rs:1957-1996` (local multi-level field projection only inspects `steps[0]` and `steps[1]`, ignoring depth >= 2 aggregates in `steps[2..]`)
  - `compiler/fcu_verify/src/affine_cleanup.rs:2046-2072` (rvalue temporary projection only inspects `steps[0]`, ignoring depth >= 1 aggregates in `steps[1..]`)

## Authoritative Specification
- `docs/resource-management/once-clone-copy.md` & `docs/resource-management/drop-elaboration.md`:
  - Moving a non-`Copy` field out of any aggregate that implements custom `Drop` is forbidden (`E7408`) at *any* nesting depth.
  - Every sibling `Drop` field must be dropped when an outer aggregate is partially consumed, and every sibling `Linear` field must be explicitly consumed (`E7409`).

## Minimal Self-Contained Repros

### Repro A — Depth-3 Local Field Move Skips `Level3Drop.drop`, Leaks Sibling `Track`, and Discards `Linear` `Token` (`w81_1a_depth3_nested_field_move.fl`)
```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

struct Track { id: u64 }
impl Drop for Track {
    fn drop(*self) -> void {
        let _ = DROPS.fetch_add(self.id.*, AtomicOrdering.seq_cst);
    }
}

struct Token { id: i32 }
impl Linear for Token {}

struct Level3Drop { keep: Track, sibling: Track }
impl Drop for Level3Drop {
    fn drop(*self) -> void {
        let _ = DROPS.fetch_add(100u64, AtomicOrdering.seq_cst);
    }
}
struct Level2Drop { inner: Level3Drop }
struct Level1Drop { mid: Level2Drop }

struct Level3Lin { keep: Track, tok: Token }
struct Level2Lin { inner: Level3Lin }
struct Level1Lin { mid: Level2Lin }

fn move_depth3_custom_drop_and_sibling() -> u64 {
    let o = Level1Drop {
        mid: Level2Drop {
            inner: Level3Drop { keep: Track { id: 10u64 }, sibling: Track { id: 20u64 } },
        },
    };
    let k = o.mid.inner.keep;
    let _ = k;
    return DROPS.load(AtomicOrdering.seq_cst);
}

fn move_depth3_linear_sibling() -> u64 {
    let o = Level1Lin {
        mid: Level2Lin {
            inner: Level3Lin { keep: Track { id: 5u64 }, tok: Token { id: 7 } },
        },
    };
    let k = o.mid.inner.keep;
    let _ = k;
    return DROPS.load(AtomicOrdering.seq_cst);
}

fn main() -> i32 {
    let d1 = move_depth3_custom_drop_and_sibling();
    let d2 = move_depth3_linear_sibling();
    if d1 == 10u64 and d2 == 15u64 { return 42; }
    return d2.as(i32);
}
```

### Repro B — Depth-2 Rvalue Temporary Projection Skips `Inner.drop` and Leaks Sibling `Track` (`w81_1b_rvalue_depth2_field_move.fl`)
```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

struct Track { id: u64 }
impl Drop for Track {
    fn drop(*self) -> void {
        let _ = DROPS.fetch_add(self.id.*, AtomicOrdering.seq_cst);
    }
}

struct Inner { keep: Track, sibling: Track }
impl Drop for Inner {
    fn drop(*self) -> void {
        let _ = DROPS.fetch_add(100u64, AtomicOrdering.seq_cst);
    }
}
struct Outer { mid: Inner }

fn make_outer() -> Outer {
    return Outer { mid: Inner { keep: Track { id: 10u64 }, sibling: Track { id: 20u64 } } };
}

fn main() -> i32 {
    let k = make_outer().mid.keep;
    let _ = k;
    return DROPS.load(AtomicOrdering.seq_cst).as(i32);
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Expected**: `luna check` rejects Repro A with `E7408` (custom `Drop` / sibling cleanup on `Level3Drop` and `Level3Lin`) and `E7409` (unconsumed `Linear` `tok`), and rejects Repro B with `E7408` (moving out of temporary `Inner` with custom `Drop`).
- **Actual**:
  - Repro A (`w81_1a`): `check_rc=0`, **`O0=42 | O2=42`** (`d1 == 10`: `sibling` (20) leaked and `Level3Drop.drop` (100) skipped; `d2 == 15`: `Linear` `Token` silently discarded!).
  - Repro B (`w81_1b`): `check_rc=0`, **`O0=10 | O2=10`** (`sibling` (20) leaked and `Inner.drop` (100) skipped!).

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w81_wave21/verify_w81_soundness.py::verify_0263_depth3_local_and_depth2_rvalue_field_move`:
- Counterexample: `[chain_depth = 3, checked_max_depth = 2, deep_level_has_drop_or_linear_sibling = True]`.

## Root Cause Analysis
1. **Local multi-level chain (`compiler/fcu_verify/src/affine_cleanup.rs:1957-1996`)**: hardcodes only two levels (`top_fields`/`top_has_drop` for `steps[0]`, and `inter_fields`/`inter_has_drop`/`second_field` for `steps[1]`). Any aggregate at `steps[2..]` (`Level3Drop`, `Level3Lin`, ...) is completely unexamined!
2. **Rvalue temporary chain (`compiler/fcu_verify/src/affine_cleanup.rs:2046-2072`)**: hardcodes only one level (`root_ty` and `first_field` for `steps[0]`). Any intermediate aggregate at `steps[1..]` (`Inner`, ...) is neither checked for custom `Drop` (`E7408`) nor walked for sibling `Drop` fields!

## Recommended Fix
Walk the entire `steps` projection chain iteratively (from `cur_ty = local_ty` / `root_ty` through every `step` in `steps`):
- At every level along the chain, reject with `E7408` if `cur_ty` implements custom `Drop` (or for local multi-level moves where a single top-level `PartialMoved` index cannot track deeper siblings, if any level in `steps` has a custom `Drop` or any unmoved sibling field needing `Drop` or `Linear` consumption).
- For rvalue temporary chains, either reject multi-level partial moves with unmoved droppable/custom-`Drop` intermediate siblings or emit drop roots/cleanup for every unmoved sibling at every level of `steps`.
