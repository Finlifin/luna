# Issue 0127: Second-Order Bypass of `0103` Option (a) Non-Borrowing Callable Contract — Storing/Returning Parameter-Borrowing Fn-Ptrs in Struct/Optional/Array/Return Value Escapes `with_cstr` Stack Buffer (`O0=65 | O2=90`)

- **Severity**: Sev-0 (100% Safe Stack Use-After-Free & Live Stack Overwrite on `sound/fixes@99431fc7` / `luna-s1-w5`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `sound/fixes@99431fc7` / `luna-s1-w5` + `library-s1-w5`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs` (Option (a) non-borrowing callable contract from Wave 5 `#140`: enforces `callable_borrows_of_expr` ONLY at direct HOF callsites like `with_cstr("...", id_u8)`, NOT when a parameter-borrowing function/closure is coerced to an unannotated `fn(*u8) -> *u8` function-pointer value in a struct field, return value, `?Fn`, or `Array<Fn, N>`!)

## Authoritative `docs/` Citation

- [`docs/memory/reachability.md`](../docs/memory/reachability.md) & Wave 5 Option (a) contract (`#133`, `#140`): An unannotated callable type `fn(*T) -> R` (without `&param` on its return type) promises that calling it CANNOT return a view borrowed from its parameter. Because scoped callbacks (`with_cstr`, `thread.scope`, `task.scoped`, `Peekable.peek_with`, `with_inner`) rely on this contract for soundness without fabricating local deps on `R`, **every** conversion/coercion of a function or closure into an unannotated callable type MUST reject parameter-borrowing functions/closures — not only direct callsites!

## Minimal Self-Contained Repros

### Repro 1 — Live Stack Overwrite UAF via Struct Field & Returned Fn-Ptr (`so_0103_live_uaf.fl`)

```flurry
use std.ffi.with_cstr;

struct Holder { f: fn(*u8) -> *u8 }
fn id_u8(p: *u8) -> *u8 { p }
fn get_id() -> fn(*u8) -> *u8 { id_u8 }

fn leak_via_struct() -> *u8 {
    let h = Holder { f: id_u8 };
    let p! = with_cstr("AAAAAAAAAAAAAAAA", h.f) else { builtin.control.runtime_abort() };
    p
}
fn leak_via_ret() -> *u8 {
    let p! = with_cstr("AAAAAAAAAAAAAAAA", get_id()) else { builtin.control.runtime_abort() };
    p
}
fn clobber_stack() -> i32 {
    var buf: Array<u8, 4096> = [90u8, 90u8, 90u8, 90u8];
    var i: usize = 0usize;
    while i < 4096usize { buf[i].* = 90u8; i = i + 1usize; }
    buf[0usize].*.as(i32)
}

pub fn main() -> i32 {
    let p1 = leak_via_struct();
    let _ = clobber_stack();
    let a = p1.*.as(i32);
    let p2 = leak_via_ret();
    let _ = clobber_stack();
    let b = p2.*.as(i32);
    if a == 90 or b == 90 { 90 } else { a }
}
```

### Repro 2 — Optional & Array Wrapped Fn-Ptr Bypass (`so_0103_opt_and_arr2.fl`)

```flurry
use std.ffi.with_cstr;
fn id_u8(p: *u8) -> *u8 { p }

fn leak_via_opt() -> *u8 {
    let opt: ?(fn(*u8) -> *u8) = id_u8;
    let f = opt match { g? => g, null => builtin.control.runtime_abort() };
    let p! = with_cstr("AAAAAAAAAAAAAAAA", f) else { builtin.control.runtime_abort() };
    p
}
fn leak_via_arr() -> *u8 {
    var arr: Array<fn(*u8) -> *u8, 1> = [id_u8];
    let p! = with_cstr("AAAAAAAAAAAAAAAA", arr[0usize].*) else { builtin.control.runtime_abort() };
    p
}
pub fn main() -> i32 {
    let p1 = leak_via_opt();
    let p2 = leak_via_arr();
    p1.*.as(i32) + p2.*.as(i32)
}
```

## Expected vs Actual Output

Commands executed with `tmp/formals/deep-audit/luna-current` (`sound/fixes@99431fc7` / `luna-s1-w5`, `--sysroot tmp/formals/deep-audit/library-s1-w5`):

- Direct control (`with_cstr("...", |p| p)` and `with_cstr("...", id_u8)`): Rejected with `[E7304]`.
- **`so_0103_live_uaf.fl`**:
  - Expected: Compile-time `[E7304]` rejecting `Holder { f: id_u8 }` and `fn get_id() -> fn(*u8) -> *u8 { id_u8 }` (coercing a parameter-borrowing function to unannotated `fn(*u8) -> *u8`).
  - Actual: **`luna check` exits 0**, **`SO0103_O0=65` (`'A'`)**, **`SO0103_O2=90` (`'Z'` — live stack clobber of freed `with_cstr` `stack_buf`!)**.
- **`so_0103_opt_and_arr2.fl`**:
  - Expected: Compile-time `[E7304]` rejecting `let opt: ?(fn(*u8) -> *u8) = id_u8;` and `[id_u8]`.
  - Actual: **`OA2_EXIT=0` (`luna check` exits 0!)**.

## Formal Z3 Proof

Verified via `python3 tmp/formals/deep-audit/round-84a05d05/verify_w25_soundness.py` (`[PASS 1]`):
- `id_borrows_p0 ∧ ¬coercion_checks_borrow ∧ callsite_assumes_no_borrow` is SAT — any indirect carrier breaks Option (a)'s soundness assumption.

## Root Cause Analysis

Wave 5 (`99431fc7`) implemented Option (a) by tracking `expr_callable_borrows` / `local_callable_borrows` / `callable_borrows_of_expr` and checking them only when a callable expression is passed directly as an argument to a call (`with_cstr(..., f)`).

However, `fn id_u8(p: *u8) -> *u8 { p }` is a **private** function whose body borrows `Param(0)` without declaring `&p` on its return type. When `id_u8` (or a non-capturing closure `|p: *u8| -> *u8 { p }`) is coerced into a first-class `fn(*u8) -> *u8` value — inside `Holder { f: id_u8 }`, `fn get_id() -> fn(*u8) -> *u8 { id_u8 }`, `?(fn(*u8) -> *u8)`, or `Array<fn(*u8) -> *u8, 1>` — `fcu_verify` does NOT reject the coercion! Once read back out (`h.f`, `get_id()`, `arr[0usize].*`), `callable_borrows_of_expr` sees an opaque `fn(*u8) -> *u8` with empty borrow metadata, so `with_cstr` accepts it and escapes a dangling stack pointer!

## Recommended Fix

Enforce the Option (a) non-borrowing contract **at every function-item / closure coercion to a callable value type** (not just direct call arguments!):
- Whenever a function `fn_decl` (whose `FnVerificationSummary` shows its return value depends on a pointer/view parameter `Param(i)`) or a closure `|p| ...` (whose return value borrows parameter `i`) is used as a **value** (`ExprView::Function`, `ExprView::FunctionInstance`, `ExprView::Closure`, `ExprView::Struct`/`Record`/`Tuple`/`Array`/`OptionalPresent`/`Return`/`Assign` where the target callable type does NOT explicitly declare `&param_i` on its return type), emit `[E7304]` immediately!
- Because a first-class `fn(*T) -> R` type cannot carry undeclared parameter-return reachability, no value of type `fn(*u8) -> *u8` can ever harbor a hidden parameter borrow, closing ALL direct AND indirect (`Holder.f`, `get_id()`, `?(fn)`, `Array<fn>`) escapes completely!
