# Issue 0173: Moving `match` Arm Leaves Scrutinee Temporary Live in OSDCU `DropFrame` — 100%-Safe Heap Double-Free & `RwLock` Exclusivity Breach on Continuation Abort

- **Severity**: **Sev-0** (100%-Safe Heap Double-Free & `RwLock` Exclusivity Breach on Capturing Effect Abort at Both `-O0` and `-O2`; Exposed as Regression on `w42_35e` after Wave 14 `13f002f9`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` on `sound/fixes@13f002f9` (`luna-s1-wave14`, `--sysroot library-s1-wave14`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/lower.rs:5115-5205` (`ExprView::Match` `per_arm_temp_drop` creates synthetic temporary `tmp` with `DropCall(tmp)` only on non-moving arms)
  - `compiler/fcu_iir/src/match_dag_emit.rs:296-326` (`try_emit_match_dag`) & `compiler/fcu_iir/src/llvm_emit.rs` (`emit_pattern_match` / `IirInstView::Match` / `IirInstView::ErrorElim`) — when an arm pattern **moves** a non-`Copy` payload out of a local/temporary scrutinee `Local(src_loc)` (e.g., `v! => v`, `v? => v`, `.Some(v) => v`), codegen marks the arm's new bindings live in OSDCU (`emit_osdc_set_local_live`) **WITHOUT clearing `src_loc`'s OSDCU live bit (`emit_osdc_set_local_dead(ctx, src_loc)`)**!

---

## 1. Authoritative Specification Citations

1. `docs/algebraic-effect-and-delimited-continuation/delimited-continuation.md` & `docs/resources/ownership.md`:
   - Every owned `Drop` value (`Box<T>`, `MutexGuard<T>`, `RwLockReadGuard<T>`, etc.) must be dropped **at most once** (exact-once on normal exit or continuation abort).
   - Once a `match` arm pattern moves an owned payload out of a scrutinee (including a compiler-synthesized temporary scrutinee `tmp`), ownership transfers to the arm binding; the moved-out scrutinee slot MUST NOT be dropped again on subsequent continuation abort.

---

## 2. Minimal Self-Contained Repros (ALL 100% Safe — Zero `unsafe`)

### Repro A: Single Capturing Effect Abort Double-Frees `Box<i32>` (`DEALLOCS == 2`, `O0=20 | O2=20`, expected `42`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w46_v14/v14_so10_match_move_abort_double_free.fl`:
```flurry
use std.mem.{Allocator, AllocErr, Box, Layout, RawBlock, SystemAllocator};
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DEALLOCS: AtomicU64 = static_atomic_u64(0u64);
struct TrackAlloc { inner: SystemAllocator }
impl Allocator for TrackAlloc {
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock { self.inner.allocate(layout) }
    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock { self.inner.allocate_zeroed(layout) }
    unsafe fn deallocate(*self, block: RawBlock) {
        let _ = DEALLOCS.fetch_add(1u64, AtomicOrdering.seq_cst);
        unsafe { self.inner.deallocate(block); }
    }
    unsafe fn reallocate(*self, block: RawBlock, new_layout: Layout) -> !AllocErr RawBlock {
        unsafe { self.inner.reallocate(block, new_layout) }
    }
}

effect bail(catch k: builtin.Continuation) -> i32;

fn single_capturing_abort() -> i32
where
    quote a: lift *TrackAlloc,
{
    do {
        let bx = Box<i32, .A = TrackAlloc, .allocator = a>.new(42) match {
            v! => v,
            error _ => std.process.abort(),
        };
        let v = bail()#;
        v + bx.get()
    }# {
        bail(k) => {
            let _ = k;
            40
        },
    }
}

fn main() -> i32 {
    var a = TrackAlloc { inner: SystemAllocator {} };
    let r = single_capturing_abort<a.ref>();
    let d = DEALLOCS.load(AtomicOrdering.seq_cst).as(i32);
    -- Expected: d == 1 (exit 42)!
    -- Actual (BUG): d == 2 (exit 20) -> 100%-SAFE HEAP DOUBLE-FREE!
    if r == 40 and d == 1 { 42 } else { d * 10 + (r % 10) }
}
```

### Repro B: 100%-Safe `RwLock` Exclusivity Breach (`O0=99 | O2=99`, expected `42`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w46_v14/v14_so12_opt_and_rwlock_osdc_double_free.fl`:
```flurry
use std.sync.RwLock;

effect bail(catch k: builtin.Continuation) -> i32;

fn trigger_rwlock(rw: *RwLock<i32>) -> i32 {
    do {
        let r = rw.try_read() match {
            g! => g,
            error _ => std.process.abort(),
        };
        let v = bail()#;
        v + r.as_ptr().*
    }# {
        bail(k) => { let _ = k; 40 },
    }
}

fn main() -> i32 {
    var rw: RwLock<i32> = RwLock<i32>.new(10);
    let r_main = rw.read(); -- readers: 0 -> 1
    let _res = trigger_rwlock(rw.ref); -- readers: 1 -> 2, abort drops BOTH `r` and `tmp`: 2 -> 1 -> 0!
    -- r_main is STILL LIVE! try_write() MUST FAIL (error)!
    rw.try_write() match {
        w! => {
            w.as_ptr().* = 999;
            return 99; -- 100%-SAFE RWLOCK EXCLUSIVITY BREACH!
        },
        error _ => 42,
    }
}
```

### Repro C: Original `0167` Repro `w42_35e_two_effect_box_alloc_leak.fl` Regressed from Leak (`d==0`) to Double-Free (`d==2`, `O0=20 | O2=20`)!
Saved at `tmp/formals/deep-audit/round-84a05d05/w42/w42_35e_two_effect_box_alloc_leak.fl`.

---

## 3. Observed vs Expected Output & Generated LLVM IR

Commands run against `tmp/formals/deep-audit/luna-s1-wave14` (`sound/fixes@13f002f9`) with `--sysroot tmp/formals/deep-audit/library-s1-wave14`:

| Repro | Expected | Actual `-O0` | Actual `-O2` |
|---|---|---|---|
| `v14_so10_match_move_abort_double_free.fl` | `42` (`d==1`) | **`20`** (`d==2` heap double-free!) | **`20`** (`d==2` heap double-free!) |
| `v14_so12_opt_and_rwlock_osdc_double_free.fl` | `42` (`try_write` fails) | **`99`** (`RwLock` exclusivity breach!) | **`99`** (`RwLock` exclusivity breach!) |
| `w42_35e_two_effect_box_alloc_leak.fl` | `42` (`d==1`) | **`20`** (`d==2` heap double-free!) | **`20`** (`d==2` heap double-free!) |

Actual emitted LLVM IR of `computation0` in `v14_so10_match_move_abort_double_free.fl` (`--opt-level 0`):
```llvm
osdc_entry_cont_6:
  %call = call fastcc { i8, [3 x i64] } @Box.new(42, %load_0)
  store { i8, [3 x i64] } %call, ptr %cap_body_loc_5, align 8
  %osdc_ls_set = or i32 %osdc_ls, 2              ; <-- sets bit 1 (`local_5` = synthetic match tmp) LIVE!
  store i32 %osdc_ls_set, ptr %osdc_ls_p7, align 4
  %load_5 = load { i8, [3 x i64] }, ptr %cap_body_loc_5, align 8
  br label %dag_n0_8

dag_n1_9:                                        ; <-- arm 0 (`v!`) moves Box out of `local_5` into `local_1`
  store { i8, [3 x i64] } %load_5, ptr %dag_eok, align 8
  %dag_eok_v = load { i64, { i64, i64 } }, ptr %dag_eok_p, align 8
  store { i64, { i64, i64 } } %dag_eok_v, ptr %cap_body_loc_1, align 8
  br label %dag_arm0_11

dag_arm0_11:                                     ; <-- NEVER clears bit 1 (`local_5`)!
  %load_1 = load { i64, { i64, i64 } }, ptr %cap_body_loc_1, align 8
  br label %dag_merge_7

dag_merge_7:
  %match_res = phi { i64, { i64, i64 } } [ %load_1, %dag_arm0_11 ]
  store { i64, { i64, i64 } } %match_res, ptr %cap_body_loc_2, align 8
  %osdc_ls_set10 = or i32 %osdc_ls9, 1           ; <-- sets bit 0 (`local_2` = `bx`) LIVE!
                                                 ;     NOW BOTH bit 0 AND bit 1 are LIVE (0b11)!
  ...
  %cap_resumed_flag = call i8 @flurry_cont_suspend(...) ; <-- abort drops BOTH `local_5` AND `local_2`!
```

---

## 4. Root Cause Analysis

1. In Wave 14 (`0164`), `lower.rs:5115-5156` changed `drop_temp_scrutinee` to `!all_arms_bind_whole`, so `Box.new(42) match { v! => v, error _ => abort() }` now allocates synthetic temporary `tmp` (`local_5`) and emits `DropCall(tmp)` inside the non-moving arm (`error _ => ...`).
2. Because `DropCall(tmp)` appears in the `IirUnit`, `llvm_emit.rs` registers `tmp` in the capturing continuation's OSDCU `DropFrame` (`bit 1`), and `Let { binding: tmp, value: v }` sets `tmp`'s OSDCU live bit to `1`.
3. When the moving arm (`v! => v`) matches and moves the owned `Box` / `RwLockReadGuard` out of `tmp`, **neither `match_dag_emit.rs` (`try_emit_match_dag`) nor `llvm_emit.rs` (`emit_pattern_match`) clears `tmp`'s OSDCU live bit** (nor does it clear any user `Local(src)` whose owned payload was moved out by a moving `match` arm!).
4. Consequently, `tmp` remains marked LIVE in `osdc_drop_node.live_state` for the entire remainder of the capturing body. When `bail()#` suspends and aborts, OSDCU runs `Drop` on BOTH the destination local (`bx` / `r`) AND the already-moved-out `tmp` -> **100%-safe heap double-free & `RwLock` exclusivity breach!**
5. Note: The exact same OSDCU bug applies whenever a **user local** `let res = rw.try_read(); let r = res match { g! => g, error _ => abort() };` is moved out of by a moving `match` arm before a capturing effect abort!

---

## 5. Recommended Fix

1. In **BOTH** `try_emit_match_dag` (`compiler/fcu_iir/src/match_dag_emit.rs:296-326`) **AND** sequential `emit_pattern_match` (`compiler/fcu_iir/src/llvm_emit.rs`):
   - Pass `scrut_local: Option<LocalIdx>` (whenever the `Match` / `ErrorElim` scrutinee `value` is `IirInstView::Local(src_loc)` — covering BOTH synthetic `temp_scrut` locals AND user locals!).
   - Whenever an arm `ai` **moves** a non-`Copy` binding out of the scrutinee (`self.pat_moves_non_copy_emit(ctx.unit, arms[ai].pattern)`):
     - Immediately upon entering the winning arm body (AFTER any guard passes — never before guard evaluation, so a failing guard leaves `src_loc` live for subsequent arms!), call `self.emit_osdc_set_local_dead(ctx, src_loc)` BEFORE (or atomically alongside) marking the arm's moved-to bindings live (`emit_osdc_set_local_live`) and BEFORE emitting `arms[ai].body`!
   - Also check `IirInstView::LetPattern` (`let v! = ... else { ... }` / `let (a, b) = pair`) to ensure moving out of a local/temporary scrutinee clears `src_loc`'s OSDCU live bit on the moving path as well!
2. Also double-check partial moves (`let (_, b) = pair` where `pair` has wild drops) so `src_loc` is cleared once the moving arm takes ownership of `b` and emits wild drops for `_`.
3. Add `v14_so10_match_move_abort_double_free.fl`, `v14_so12_opt_and_rwlock_osdc_double_free.fl`, `w42_35e_two_effect_box_alloc_leak.fl`, and a user-local variant (`let res = rw.try_read(); res match { g! => g, ... }`) to `soundness_wave15_e2e.rs`!
