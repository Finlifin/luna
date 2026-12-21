# Issue 0234 · `affine_cleanup` depth-3+ nested non-Copy field move (`t.mid.leaf.take`) only inspects depth 2 -> silently leaks `Linear` & `Drop` sibling fields and skips custom `Drop`

- **Severity**: Sev-0 (Soundness Breach — 100%-safe `Linear` resource leak bypassing `E7409`, silent `Drop.drop()` omission / memory & lock leak, and skipped custom `impl Drop`)
- **Status**: Resolved on branch `swarm/fix-verify` (multi-level local field projection walks every nesting depth in `steps`, rejecting custom `Drop`, `Linear` siblings, and `Drop` siblings at any depth >= 1).
- **Affected Subsystem**: `compiler/fcu_verify/src/affine_cleanup.rs:1957-1996`
- **Authoritative Spec**:
  - `docs/resource-management/moves-and-initialization.md` §部分移出与恢复: moving a nested field must preserve cleanup/drop/linearity obligations for every unmoved sibling field and every enclosing type with custom `impl Drop`.
  - `docs/resource-management/once-clone-copy.md`: `Linear` values must be consumed exactly once on every path (`E7409`).

---

## Root Cause Analysis

In [`compiler/fcu_verify/src/affine_cleanup.rs:1957-1996`](../compiler/fcu_verify/src/affine_cleanup.rs#L1957-L1996), when moving a non-Copy field at depth >= 2 (`steps.len() >= 2`), `AffineChecker` checks **ONLY depth 1 (`top_fields`, `top_has_drop`) and depth 2 (`inter_fields`, `inter_has_drop`, `second_field = steps.get(1)`)**, then marks the entire top-level field `steps[0]` as moved (`self.use_local_field(state, local, fidx, false, expr)`):
```rust
let (top_fields, top_has_drop) = self.extract_aggregate_field_tys(local_ty);
let inter_ty = top_fields.get(fidx as usize).map_or(TermId::VOID, |&(_, ft)| ft);
let (inter_fields, inter_has_drop) = self.extract_aggregate_field_tys(inter_ty);
let second_field = steps.get(1).copied().flatten();
let sibling_needs_cleanup = inter_fields.iter().enumerate().any(|(i, &(_, ft))| {
    second_field != Some(i as u32)
        && (self.provider.needs_drop_type(self.pt, ft)
            || is_linear_with_proven_rigids(self.pt.fcu, ft, &self.proven_linear_rigids, 0))
});
if top_has_drop || inter_has_drop || sibling_needs_cleanup {
    self.emit_error(...);
}
self.use_local_field(state, local, fidx, false, expr);
```
At **depth >= 3** (`t.mid.leaf.take` where `Top { mid: Mid }`, `Mid { leaf: Leaf }`, `Leaf { keep, take }`):
1. `top_has_drop == false`, `inter_has_drop == false`.
2. `Mid` has only one field (`leaf`, index `0 == second_field`), so `sibling_needs_cleanup` over `inter_fields` is **`false`**!
3. The loop NEVER descends into `steps[2..]` (`Leaf`), so it fails to detect:
   - `Leaf.keep` being a **`Linear`** resource (silently leaked with zero `E7409`!),
   - `Leaf.keep` needing **`Drop`** (never dropped — `t.mid` is marked wholly `Moved`, suppressing all scope-exit cleanup for `t.mid`!),
   - `Leaf` having a **custom `impl Drop for Leaf`** (completely skipped!).

---

## Z3 Formal Proof

Script: `tmp/formals/deep-audit/round-84a05d05/w74_wave14/verify_w74_soundness.py` (`proof_0234_depth3_nested_field_move`) — **SAT** counterexample at `sibling_depth = 3, leaf_drop_depth = 3` (`leaks_resource = True`, `verifier_rejects = False`).

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: 100%-Safe `Linear` Leak via `t.mid.leaf.take` (`w74_1b_depth3_linear_leak.fl`)
```flurry
pub struct LinTok { v: i64 }
impl Linear for LinTok {}

struct Leaf { keep: LinTok, take: LinTok }
struct Mid { leaf: Leaf }
struct Top { mid: Mid }

pub fn leak_linear(a: LinTok, b: LinTok) -> LinTok {
    let t = Top { mid: Mid { leaf: Leaf { keep: a, take: b } } };
    t.mid.leaf.take
}

pub fn main() -> i32 { 0i32 }
```
- **Expected**: `luna check` rejects with `E7408`/`E7409` (`t.mid.leaf.keep` is `Linear` and unconsumed).
- **Actual (`luna-s1-wave18`)**: **`CHECK_RC=0`**, **`O0_RC=0 | O2_RC=0`** (`a: LinTok` silently leaked!).

### Repro 2: 100%-Safe Sibling `Drop` Leak (`w74_1a_depth3_drop_leak.fl`)
```flurry
struct DropTok { log: *i64, id: i64 }
impl Drop for DropTok {
    fn drop(*self) -> void { self.*.log.* = self.*.log.* + self.*.id; }
}
struct Leaf { keep: DropTok, take: DropTok }
struct Mid { leaf: Leaf }
struct Top { mid: Mid }

pub fn main() -> i32 {
    var dropped_sum: i64 = 0i64;
    do {
        let t = Top {
            mid: Mid {
                leaf: Leaf {
                    keep: DropTok { log: dropped_sum.ref, id: 100i64 },
                    take: DropTok { log: dropped_sum.ref, id: 7i64 },
                },
            },
        };
        let moved = t.mid.leaf.take;
        let _ = moved;
    };
    if dropped_sum == 107i64 { 0i32 } else { dropped_sum.as(i32) }
}
```
- **Expected**: Either rejected with `E7408` or `dropped_sum == 107` (`O0=0 | O2=0`).
- **Actual (`luna-s1-wave18`)**: **`CHECK_RC=0`**, **`O0_RC=7 | O2_RC=7`** (`keep` with `id = 100` was NEVER dropped!).

### Repro 3: Skipped Custom `impl Drop for Leaf` (`w74_1c_depth3_custom_drop_skip.fl`)
- `Leaf` has custom `impl Drop for Leaf` (`log.* += 100`) and `take: Box<i64>`. Moving `t.mid.leaf.take` passes **`CHECK_RC=0`** and executes **`O0_RC=7 | O2_RC=7`** (`Leaf.drop` NEVER ran!).

---

## Recommended Fix

In `compiler/fcu_verify/src/affine_cleanup.rs:1957-1996`, iterate over **every** prefix level `depth` from `0` to `steps.len() - 1` (walking `cur_ty` down through `steps[depth]`):
- Reject (`PARTIAL_MOVE_USE` / `LINEAR_NOT_CONSUMED`) if **any** enclosing aggregate along the path implements custom `Drop` OR **any** sibling field at **any** depth `>= 1` requires `Drop` or is `Linear` (or generalize `PartialMoved` to track full field paths rather than a single top-level field index).
