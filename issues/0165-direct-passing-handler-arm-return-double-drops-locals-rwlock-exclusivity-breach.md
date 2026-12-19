# Issue 0165: Non-Local `return` Inside Direct-Passing Effect Handler Arms Double-Drops All Arm Locals — 100% Safe `RwLock` Exclusivity Breach & Universal Double-Drop

- **Severity**: **Sev-0 (Universal Double-Drop of Handler-Arm Locals & 100% Safe `RwLock` Mutual-Exclusion Breach)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `sound/fixes@77e1eeba` / `luna-s1-wave12` with `--sysroot library-s1-wave12`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/llvm_emit.rs`:
    - `IirInstView::Return` (`early_return_target` branch, `L5303–5362`, specifically `L5336–5349`)
- **Authoritative Spec Citations**:
  - `docs/resource-management/drop-elaboration.md` & `docs/algebraic-effect-and-delimited-continuation/effect-abi.md`:
    - Every live affine/drop local in a direct-passing handler arm must be dropped **exact once** (LIFO) on a non-local `return`, never zero times and never twice.

---

## Summary

Inside `IirInstView::Return(val)` (`compiler/fcu_iir/src/llvm_emit.rs:5303–5362`), when emitting a non-local `return` inside a direct-passing effect handler arm (`ctx.early_return_target.is_some()`):

1. Line 5305 evaluates `self.emit_inst(ctx, val)?`. Because `fcu_verify/src/affine_cleanup.rs` already wraps the `Return` operand `val` in an `IirInstView::CleanupScope` containing `DropCall`s for every live handler-arm local (`t`, `t1`, `t2`, `r2`), **every live handler-arm local is dropped ONCE during `emit_inst(ctx, val)`**.
2. Lines 5337–5347 then blindly flush `ctx.active_cleanup_scopes` **without any `already_dropped` deduplication**:
   ```rust
   let saved_scopes = std::mem::take(&mut ctx.active_cleanup_scopes);
   ...
   for scope_drops in saved_scopes.iter().rev() {
       for &drop_inst in scope_drops {
           let _ = self.emit_inst(ctx, drop_inst)?;
       }
   }
   ```
   Because `ctx.active_cleanup_scopes` STILL contains the enclosing handler-arm block `CleanupScope`s with `DropCall`s for those exact same locals, **every live handler-arm local is dropped a SECOND TIME**!
3. Compare `IirInstView::EffectResume(val)` (`llvm_emit.rs:8606–8637`), which explicitly extracts `already_dropped: SmallVec<[LocalIdx; 8]>` from `val`'s wrapping `CleanupScope` and passes it to `self.emit_active_cleanup_scopes_lifo(ctx, ..., &mut already_dropped)` specifically to prevent this double-drop!

In 100% safe Flurry code, double-dropping a `std.sync.RwLockReadGuard<T>` decrements `RwLock.state` **twice** (`2 -> 1 -> 0`) while another reader `r1` still holds a live read lock, allowing `rw.try_write()` to acquire an exclusive `RwLockWriteGuard` concurrently with `r1` and mutate `r1`'s data!

*(Exact symmetric dual of `issues/0164`: normal `Return`/`Break`/`Continue` skip synthetic temp `active_cleanup_scopes` (0 drops), while handler `early_return_target` flushes all `active_cleanup_scopes` without deduplication (2 drops)!)*

---

## Minimal Self-Contained Repros (All 3 Verified on `luna-s1-wave12` / `77e1eeba`)

### Repro 1 — 100% Safe `RwLock` Exclusivity Breach via `RwLockReadGuard` Double-Drop (`O0=99 | O2=99`)
File: `tmp/formals/deep-audit/round-84a05d05/w40/w40_65_direct_handler_return_rwlock_corrupt.fl`

```flurry
use std.sync.RwLock;

effect ping() -> i32;

fn double_drop_read_guard(rw: *RwLock<i32>) -> i32 {
    do {
        ping()#
    }# {
        ping() => {
            let r2 = rw.read(); -- state: 1 -> 2
            -- `return` drops `r2` TWICE -> state: 2 -> 1 -> 0 (UNLOCKED!) while `r1` is still live!
            return r2.as_ptr().*;
        },
    }
}

fn main() -> i32 {
    var rw = RwLock<i32>.new(42);
    let r1 = rw.read(); -- state: 0 -> 1
    let _ = double_drop_read_guard(rw.ref);
    -- `r1` is still live, so `try_write()` MUST fail with `WouldBlock`!
    rw.try_write() match {
        w! => {
            w.as_ptr().* = 99;
            r1.as_ptr().*
        },
        error _ => 42,
    }
}
```
- **Expected**: `42` (`try_write()` returns `WouldBlock` because `r1` is held).
- **Actual (`luna-s1-wave12`)**: `--opt-level 0`: **`99`** | `--opt-level 2`: **`99`** (`try_write()` succeeds while `r1` is held, mutating `r1`'s data to `99`!).

### Repro 2 — Handler-Arm Local `Tracked` Dropped Twice (`O0=21 | O2=21`, `DROPS == 2` vs expected `1`)
File: `tmp/formals/deep-audit/round-84a05d05/w40/w40_60_direct_handler_return_double_drop.fl`

```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);
struct Tracked { id: i32 }
impl Drop for Tracked { fn drop(*self) { let _ = DROPS.fetch_add(1u64, AtomicOrdering.seq_cst); } }

effect ping() -> i32;

fn run() -> i32 {
    do {
        ping()#
    }# {
        ping() => {
            let t = Tracked { id: 1 };
            return t.id;
        },
    }
}

fn main() -> i32 {
    let r = run();
    let d = DROPS.load(AtomicOrdering.seq_cst).as(i32);
    if r == 1 and d == 1 { 42 } else { d * 10 + r }
}
```
- **Expected**: `42` (`d == 1, r == 1`).
- **Actual (`luna-s1-wave12`)**: **`O0=21 | O2=21`** (`DROPS == 2`!).

### Repro 3 — Nested Block Locals `t1` and `t2` Both Double-Dropped (`O0=43 | O2=43`, `DROPS == 4` vs expected `2`)
File: `tmp/formals/deep-audit/round-84a05d05/w40/w40_64_direct_handler_nested_block_return_double_drop.fl`
- `let t1 = Tracked { id: 1 }; if flag { let t2 = Tracked { id: 2 }; return t1.id + t2.id; }` -> **`O0=43 | O2=43`** (`DROPS == 4` instead of `2`!).

---

## Recommended Fix

In `compiler/fcu_iir/src/llvm_emit.rs:5303–5350` (`IirInstView::Return` `early_return_target` branch):
1. Mirror `IirInstView::EffectResume` (`L8609–8637`): collect `already_dropped: SmallVec<[LocalIdx; 8]>` from any `CleanupScope` wrapping `val` (recursively if nested `CleanupScope`s wrap `val`), and call `self.emit_active_cleanup_scopes_lifo(ctx, None, &mut already_dropped)?` instead of blindly emitting every entry in `saved_scopes`!
   - This guarantees every user local already dropped by `val`'s `affine_cleanup` `CleanupScope` is skipped (never double-dropped), while any synthetic temporary local (e.g. from an enclosing `match` scrutinee inside the handler arm, cf. `0164`) IS cleanly dropped once!
2. Add `-O0` and `-O2` E2E tests covering Repros 1–3 plus a combined `0164`+`0165` test (non-local `return` inside a `match` arm inside a direct-passing handler arm, dropping both the `match` rvalue scrutinee and handler-arm locals exact once!).
