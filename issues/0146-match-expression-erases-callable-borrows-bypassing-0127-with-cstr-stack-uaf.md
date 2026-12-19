# Issue 0146: `match` Expression Returning Parameter-Borrowing Function Pointer Erases `callable_borrows_of_expr` — Safe `with_cstr` Stack UAF Bypass of `0127` & `0103`

- **Severity**: **Sev-0 (Critical Memory-Safety Soundness Bug — Second-Order Bypass of `0127` & `0103` Option (a))**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` on `sound/fixes@90d3e8f2` (`luna-s1-w7`, `--sysroot library-s1-w7`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:1418–1491` (`callable_borrows_of_expr` omits `ExprView::Match`, `ExprView::EffectHandle`, and loop/break value expressions!)

## Authoritative `docs/` Citations
- `docs/resource-management/reachability.md` & `issues/0103` / `issues/0127`: Option (a) requires that NO callable returning a borrowed parameter view (`fn id_u8(p: *u8) -> *u8 { p }`) can escape into an unannotated callable value type (`fn(*u8) -> *u8`) or be passed to `std.ffi.with_cstr` (which takes a non-borrowing callback and stack-allocates a NUL-terminated buffer that dies when `with_cstr` returns).

## Summary
Wave 7 (`0127`) enforced `check_no_borrowing_callable_escape` across struct/enum/tuple/array literals, return values, `if` expressions (`so0127f` rejected with `E7304`), and `do { ... }` blocks (`so0127h` rejected with `E7304`).

However, `callable_borrows_of_expr` (`compiler/fcu_verify/src/memory_effects.rs:1418–1491`) has `_ => {}` at line 1488 and **completely omits `ExprView::Match`** (as well as `ExprView::EffectHandle` and `Loop`/`While` break values)! Consequently:
1. `let f: fn(*u8) -> *u8 = tag match { 1 => id_u8, _ => dummy };` erases `id_u8`'s parameter-borrow summary (`callable_borrows_of_expr` returns `[]`!).
2. Passing `f` to **`std.ffi.with_cstr("AAAA...", f)`** passes `luna check` with **exit 0** and returns a **dangling `*u8` pointer into `with_cstr`'s destroyed stack frame**!
3. Even storing `Holder { f: tag match { 1 => id_u8, _ => dummy } }` or returning `tag match { 1 => id_u8, _ => dummy }` from a function completely bypasses `0127`'s `check_no_borrowing_callable_escape`!

## Minimal Self-Contained Repro (`so0127g_match_with_cstr_uaf.fl`)
```flurry
use std.prelude.*;
use std.ffi.with_cstr;

fn dummy(p: *u8) -> *u8 {
    let _ = p;
    builtin.control.runtime_abort()
}

fn id_u8(p: *u8) -> *u8 { p }

fn main() -> i32 {
    let tag: i32 = 1;
    let f: fn(*u8) -> *u8 = tag match {
        1 => id_u8,
        _ => dummy,
    };
    -- Escapes `with_cstr`'s local stack buffer as a dangling `*u8` with ZERO `unsafe`!
    let p! = with_cstr("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", f) else { return 1; };
    p.*.as(i32)
}
```
*(Contrast: replacing `tag match { 1 => id_u8, _ => dummy }` with `if true { id_u8 } else { dummy }` (`so0127f`) immediately triggers `[E7304] cannot pass closure or function returning a view borrowed from parameter #0 to with_cstr`!)*

## Exact Expected vs Actual Output
Commands run against `tmp/formals/deep-audit/luna-current` (`luna-s1-w7`, `sound/fixes@90d3e8f2`) with `--sysroot tmp/formals/deep-audit/library-s1-w7`:
- **Expected**: `luna check` rejects `with_cstr(..., f)` (or the `match` arm coercion of `id_u8`) with **`E7304`**.
- **Actual**:
  - `luna check`: **exit 0** (FALSE ACCEPT — dangling stack pointer returned out of `with_cstr`!)
  - `-O0` / `-O2` run: **exit 65** (reads dead stack frame of `with_cstr`!)

## Formal Verification (Z3)
Modeled in `tmp/formals/deep-audit/round-84a05d05/w32/verify_w32_soundness.py`:
- `0146 Match expression drops callable borrows -> with_cstr stack UAF`: **SAT**.

## Root Cause & Recommended Fix
In `compiler/fcu_verify/src/memory_effects.rs:1418–1491` (`callable_borrows_of_expr`):
1. Handle **`ExprView::Match { arms, .. }`**: union `self.callable_borrows_of_expr(state, arm.body)` across all match arms!
2. Handle **`ExprView::EffectHandle { computation, handlers, .. }`**: union `callable_borrows_of_expr` across `computation` and all `Capturing` handler arms (and `EffectComputation` / `EffectRun`)!
3. Also enforce `check_no_borrowing_callable_escape` at **`LetPattern` / `AssignLocal` / `If` / `Match` / `EffectHandle` when a parameter-borrowing callable is coerced to an unannotated `fn(...)` type** (or propagate `expr_callable_borrows` systematically during `eval_expr` for every compound expression, including `break val` in loops!) so NO control-flow wrapper can ever launder a parameter-borrowing callable!
