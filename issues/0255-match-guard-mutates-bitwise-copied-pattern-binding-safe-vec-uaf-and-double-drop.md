# Issue 0255: Match Guard Mutating Bitwise-Copied Non-`Copy` Pattern Binding via `.ref` Causes 100%-Safe Heap UAF, Double-Free, and Double-Drop (2nd-Order Bypass of Issue 0076)

- **Severity**: Sev-0 (100%-safe heap use-after-free, double-free, double-drop, and memory leak)
- **Status**: Resolved on branch `swarm/fix-verify` (`memory_effects` protects non-`Copy` pattern bindings from `Write`/`Kill`/`Move` during `match`/`let`/pattern guards (`E7303`) while allowing read-only observations).
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/affine_cleanup.rs:1506-1568` (`ExprView::Match` guard check for `pat_local`)
  - `compiler/fcu_iir/src/llvm_emit.rs:6227-6259` (`IirInstView::Match` binds `arm.pattern` by bitwise copy into fresh local allocas before running `emit_match_guard`)

## Authoritative Specification
- `docs/control-flow/pattern-matching/index.md:215, 281`:
  > 成功候选记录 `item` 实际来自哪个字段，守卫成功后才提交移动。剩余主语按实际初始化状态清理；不会把未选中的 Ticket 一起移走，也不会重复清理交付给 `take` 的 Ticket。……失败候选撤销绑定及其字段来源，外层守卫失败时仍可用完整主语尝试下一 arm。
  > 字段守卫、`as whole` 内部的 Copy 观察和 `let-else` 复用此规则；守卫中的仿射消费仍不能绕过失败路径检查。

## Minimal Self-Contained Repros

### Repro A — 100%-Safe `Vec<u64>` Heap UAF + Buffer Leak (`w79_12_match_guard_mutate_realloc_vec_uaf.fl`)
```flurry
use std.collections.Vec;

enum VecEnum {
    holding(Vec<u64>),
    empty,
}

fn realloc_and_false(v: *Vec<u64>) -> bool {
    var i: u64 = 0u64;
    while i < 64u64 {
        v.push(777u64);
        i = i + 1u64;
    }
    return false;
}

fn main() -> i32 {
    var v = Vec<u64>.new();
    v.push(11u64);
    v.push(22u64);
    let e = VecEnum.holding(v);
    e match {
        VecEnum.holding(inner) if realloc_and_false(inner.ref) => {
            let _ = inner;
            return 0;
        },
        VecEnum.holding(inner2) => {
            var spray1 = Vec<u64>.new();
            spray1.push(99u64);
            spray1.push(99u64);
            var spray2 = Vec<u64>.new();
            spray2.push(99u64);
            spray2.push(99u64);
            let got = inner2[0].*;
            builtin.mem.forget(inner2);
            if got != 11u64 { return 7; }
            return got.as(i32);
        },
        VecEnum.empty => return 0,
    }
}
```

### Repro B — 100%-Safe Double-Drop + Replacement Leak (`w79_12b_match_guard_overwrite_binding_double_drop.fl`)
```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

struct Track { id: u64 }
impl Drop for Track {
    fn drop(*self) {
        let cur = DROPS.load(AtomicOrdering.relaxed);
        DROPS.store(cur + self.id.*, AtomicOrdering.relaxed);
    }
}

enum Two {
    a(Track),
    b(u64),
}

fn overwrite_and_false(p: *Track) -> bool {
    p.* = Track { id: 0u64 };
    return false;
}

fn main() -> i32 {
    DROPS.store(0u64, AtomicOrdering.relaxed);
    let e = Two.a(Track { id: 10u64 });
    e match {
        Two.a(t) if overwrite_and_false(t.ref) => {
            let _ = t;
        },
        other => {
            let _ = other;
        },
    };
    return DROPS.load(AtomicOrdering.relaxed).as(i32);
}
```

## Exact Expected vs Actual
Commands (with `LUNA=tmp/formals/deep-audit/luna-s1-astra1`, `SYS=tmp/formals/deep-audit/library-s1-astra1`):
- **Expected**: Either reject mutating/taking a writable `.ref` to a non-`Copy` pattern binding inside a match guard (or bind non-`Copy` bindings in place / alias scrutinee storage with write-back rather than bitwise copying into a separate stack alloca before the guard runs).
- **Actual**:
  - Repro A: `check_rc=0`, **`O0=7 | O2=7`** — `inner.push(...)` in the failing guard reallocates and **frees** `e`'s original `Vec<u64>` buffer; arm 2 receives `e` still pointing at the freed heap buffer, reading reclaimed heap memory (`got != 11`, returning `7`; removing `forget(inner2)` triggers immediate heap double-free!). The reallocated 64-element buffer is also leaked.
  - Repro B: `check_rc=0`, **`O0=20 | O2=20`** — `overwrite_and_false(t.ref)` drops `Track(10)` via `p.* = Track { id: 0 }` (and leaks the newly stored `Track { id: 0 }`); on guard-false fallthrough, arm 2 drops `Track(10)` a **second time** (`DROPS == 20`, expected `10`).

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w79_wave19/verify_w79_soundness.py::verify_0255_match_guard_bitwise_copy_mutation`:
- Counterexample: `[pat_is_copy = False, guard_moves_pat = False, guard_mutates_pat_via_ref = True, guard_result = False]`.

## Root Cause Analysis
1. In `compiler/fcu_iir/src/llvm_emit.rs:6227-6259`, `emit_pattern_match` extracts a non-`Copy` payload from `cur_scrut_val` by **bitwise copy** into a brand-new stack alloca (`local_slots[pat_local]`) *before* `emit_match_guard` runs.
2. On guard-false fallthrough (`llvm_emit.rs:6254`), `cur_scrut_val` is reloaded from `scrut_reload_local` (`llvm_emit.rs:6166-6172`), which still contains the **pre-mutation bitwise snapshot** (`{ old_ptr, len: 2, cap: 4 }` or `Track(10)`), while `local_slots[pat_local]` is abandoned without writing back or dropping any replacement.
3. The Issue `0076` fix in `compiler/fcu_verify/src/affine_cleanup.rs:1517-1537` only checks `!matches!(arm_state.locals[idx].state, InitState::Live)` (forbidding *moving* `pat_local` inside `arm.guard`), completely ignoring **mutations through `pat_local.ref`** (such as `Vec.push` reallocation, `p.* = fresh` overwrite-drop, `core.mem.swap`, or `Drop`-triggering methods).

## Recommended Fix
- Either (1) **forbid writable borrows / mutations of non-`Copy` pattern bindings inside match guards** (including `PatView::Guard` and `LetPattern` guards), OR (2) **do not bitwise-copy non-`Copy` payloads into a separate alloca before the guard succeeds**: let guard references address the scrutinee's payload slot in place (just like Rust's immutable/in-place guard binding) and only commit the move out of `scrut_reload_local` in `arm_body` after the guard returns `true`.
