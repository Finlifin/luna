# Issue 0181: OSDCU Capturing Continuation Abort Silently Leaks Live Temporary `Drop` Values (Match Scrutinee in Guard, Call Args, Tuple/Struct/Array Temporaries) and Permanently Deadlocks `std.sync.Mutex`

- **Severity**: **Sev-0 (Silent Resource Leak & Permanent `std.sync.Mutex` Deadlock in 100%-Safe Code on Capturing Effect Abort)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `sound/fixes@5836c08d`, `luna-s1-wave16`)
- **Affected Subsystems**:
  - `compiler/fcu_iir/src/lower.rs` (call arguments, tuple elements, record/struct fields, array elements, variant fields, and match temp scrutinees with `needs_drop`)
  - `compiler/fcu_iir/src/llvm_emit.rs:13140-13245` (`osdc_frame` item collection & `by_local` registration)
  - `compiler/fcu_iir/src/match_dag_emit.rs:218-315` (guard execution with temp scrutinee live)

## Authoritative `docs/` Citations

- `docs/algebraic-effect-and-delimited-continuation/delimited-continuation.md` & Proposal 0004 §3.3 (OSDCU — Out-of-Stack Drop-Chain Unwinding):
  - When a captured continuation `k` is dropped without being resumed (abort), OSDCU MUST destroy **every** currently live, unconsumed `Drop`/affine value on the suspended stack frames in exact LIFO reverse-initialization order — including both named locals and live subexpression temporaries (such as `MutexGuard<T>` guards or temporary match scrutinees).
- `docs/resource-management/ownership-and-drop.md`:
  - Destructors (`Drop`) run deterministically on every exit path, including early exits and continuation aborts; `std.sync.MutexGuard` relies on deterministic `Drop` to unlock the mutex.

## Minimal Self-Contained Repros

### Repro 1 — 5 Temporary `Drop` Leak Vectors (`w50_2e_temp_abort_matrix.fl`, `O0=61 | O2=61`, 0 drops on all 5!)

```flurry
static DROPS: i32 = 0;

struct Track {
    id: i32,
}

impl Drop for Track {
    fn drop(*self) {
        DROPS.ref.* = DROPS + 1;
    }
}

struct Pair {
    a: Track,
    b: i32,
}

enum E {
    a(Track, i32),
    b(Track, Track),
}

effect bail(catch k: builtin.Continuation) -> i32;

^attrs.compilation.inline_never
fn make_b() -> E { return E.b(Track { id: 7 }, Track { id: 8 }); }

^attrs.compilation.inline_never
fn do_bail() -> #bail i32 { return bail()#; }

^attrs.compilation.inline_never
fn consume_two(t: Track, x: i32) -> i32 { return t.id + x; }

-- Vector 1 (+1): temporary match scrutinee aborted inside match guard (expect DROPS == 2, actual 0!)
^attrs.compilation.inline_never
fn v1_temp_match_guard_whole() -> i32 {
    DROPS.ref.* = 0;
    let _ = do {
        make_b() match {
            E.b(t1, t2) if do { let _ = bail()#; true } => t1.id + t2.id,
            _ => 0,
        }
    }# { bail(k) => { let _ = k; 0 } };
    return DROPS;
}

-- Vector 3 (+4): temporary call arg evaluated before sibling arg aborts (expect DROPS == 1, actual 0!)
^attrs.compilation.inline_never
fn v3_call_arg_temp_abort() -> i32 {
    DROPS.ref.* = 0;
    let _ = do {
        if false { let _ = bail()#; }
        consume_two(Track { id: 7 }, do_bail()#)
    }# { bail(k) => { let _ = k; 0 } };
    return DROPS;
}

-- Vector 4 (+8): temporary tuple element evaluated before sibling elem aborts (expect DROPS == 1, actual 0!)
^attrs.compilation.inline_never
fn v4_tuple_elem_temp_abort() -> i32 {
    DROPS.ref.* = 0;
    let _ = do {
        if false { let _ = bail()#; }
        let p = (Track { id: 7 }, do_bail()#);
        let (_, v) = p;
        v
    }# { bail(k) => { let _ = k; 0 } };
    return DROPS;
}

-- Vector 5 (+16): temporary struct field evaluated before sibling field aborts (expect DROPS == 1, actual 0!)
^attrs.compilation.inline_never
fn v5_struct_field_temp_abort() -> i32 {
    DROPS.ref.* = 0;
    let _ = do {
        if false { let _ = bail()#; }
        let p = Pair { a: Track { id: 7 }, b: do_bail()# };
        p.b
    }# { bail(k) => { let _ = k; 0 } };
    return DROPS;
}

-- Vector 6 (+32): temporary array element evaluated before sibling elem aborts (expect DROPS == 1, actual 0!)
^attrs.compilation.inline_never
fn v6_array_elem_temp_abort() -> i32 {
    DROPS.ref.* = 0;
    let _ = do {
        if false { let _ = bail()#; }
        let arr = [Track { id: 7 }, do { let _ = do_bail()#; Track { id: 8 } }];
        arr[0].id.*
    }# { bail(k) => { let _ = k; 0 } };
    return DROPS;
}

fn main() -> i32 {
    let d1 = v1_temp_match_guard_whole();
    let d3 = v3_call_arg_temp_abort();
    let d4 = v4_tuple_elem_temp_abort();
    let d5 = v5_struct_field_temp_abort();
    let d6 = v6_array_elem_temp_abort();
    var fails: i32 = 0;
    if d1 != 2 { fails = fails + 1; }
    if d3 != 1 { fails = fails + 4; }
    if d4 != 1 { fails = fails + 8; }
    if d5 != 1 { fails = fails + 16; }
    if d6 != 1 { fails = fails + 32; }
    if fails == 0 { return 42; }
    return fails;
}
```

### Repro 2 — Live Permanent `std.sync.Mutex` Deadlock in 100%-Safe Code (`w50_2f_temp_leak_err_ret_mutex.fl`, `O0=128 | O2=128`)

```flurry
use std.sync.Mutex;

effect bail(catch k: builtin.Continuation) -> i32;

^attrs.compilation.inline_never
fn do_bail() -> #bail i32 { return bail()#; }

^attrs.compilation.inline_never
fn consume_guard(g: std.sync.MutexGuard<i32>, x: i32) -> i32 {
    builtin.mem.drop(g);
    return x;
}

fn main() -> i32 {
    let m = Mutex<i32>.new(10);
    let _ = do {
        if false { let _ = bail()#; }
        consume_guard(m.lock(), do_bail()#)
    }# { bail(k) => { let _ = k; 0 } };
    -- Mutex MUST be unlocked after abort; `try_lock()` MUST succeed!
    return m.try_lock() match {
        g! => 42,
        error _ => 128, -- ACTUAL: Mutex permanently deadlocked!
    };
}
```

## Exact Expected vs Actual Output

- **Repro 1 (`w50_2e_temp_abort_matrix.fl`) on `luna-s1-wave16`**:
  - **Expected**: `O0=42 | O2=42` (`d1 == 2`, `d3 == 1`, `d4 == 1`, `d5 == 1`, `d6 == 1`).
  - **Actual**: `luna check` EXIT 0; **`O0=61 | O2=61`** (`1 + 4 + 8 + 16 + 32`: ALL 5 temporary `Drop` vectors leak with **`DROPS == 0`**!).
  - Note: Also leaks on partial-wildcard match guard `make_b() match { E.b(t1, _) if do { let _ = bail()#; true } => ... }` (`DROPS == 0` instead of `2` in `w50_2d`).
- **Repro 2 (`w50_2f_temp_leak_err_ret_mutex.fl`) on `luna-s1-wave16`**:
  - **Expected**: `O0=42 | O2=42` (notice that `!` error propagation and `return` inside the exact same sibling call-arg/tuple/struct/match-guard positions ALL pass with `0` leaks!).
  - **Actual**: **`O0=128 | O2=128`** — `m.try_lock()` returns `error WouldBlock` because the temporary `MutexGuard<i32>` returned by `m.lock()` was never dropped on OSDCU abort, permanently deadlocking `m`!

## Z3 Formal Proof

Verified via `tmp/formals/deep-audit/round-84a05d05/w50/verify_w50_soundness.py`:
- `0181 Z3 PROOF: SAT (OSDCU invariant violated: live temporary Drop/MutexGuard resources at suspension points are absent from osdc_frame -> 0 drops / permanent Mutex deadlock)`.

## Root Cause Analysis

Inspecting `luna dump --emit iir` on `w50_2e_temp_abort_matrix.fl` reveals two exact gaps in `fcu_iir`:

1. **Synthetic temporary match scrutinee `%tmp` omitted from OSDCU (`v1_temp_match_guard_whole` & `w50_2d::test_2_temp_guard_abort`)**:
   - In IIR: `(let %5 (call-direct #0))` stores the temporary `E` scrutinee in synthetic local `%5`, and only non-moving arms emit `(drop-call scope-exit-drop %5 ...)` inside arm bodies.
   - Because `%5` is NOT registered in `osdc_frame` (or has no live bit set at `(let %5 ...)` before entering match guards), when a guard aborts via a capturing effect BEFORE any winning arm body runs (where `t1`/`t2` have not yet been marked live), neither `%5` nor `t1`/`t2` is live in OSDCU -> **`0` drops**.
2. **Temporaries in sibling call arguments and aggregate constructors are never hoisted into OSDCU-tracked slots (`v3`–`v6` & `test_mutex_deadlock_on_abort`)**:
   - In IIR: `(call-direct #1 (record 17769 (lit-i64 7)) (effect-run (call-direct #0)))` evaluates `Track { id: 7 }` (or `m.lock()` -> `MutexGuard<i32>`) into an unnamed SSA register before evaluating the next sibling operand `do_bail()#` (same for `Tuple`, `Record`, `AnonRecord`, `Array`, `Variant`, `CallIndirect`, `DynCall`).
   - Because the temporary has no `LocalIdx` slot, no `osdc_frame` entry, and no live bit set/cleared around the sibling evaluation, when a subsequent sibling operand suspends and aborts, OSDCU has zero knowledge of the already-evaluated `Drop` temporary -> **silent leak / permanent `Mutex` deadlock**!

## Recommended Fix

1. **Match temp scrutinee (`fcu_iir/src/llvm_emit.rs` + `match_dag_emit.rs`)**:
   - Ensure any synthetic temp scrutinee local `%tmp` with `needs_drop` that holds a live value across a `Match` with guards is registered in `osdc_frame` (`by_local`) with its live bit **set** immediately after `let %tmp = ...`, and **cleared** (a) when a moving arm transfers ownership into arm bindings (`emit_osdc_clear_drop_live(ctx, tmp, None)`), or (b) right before `scope-exit-drop %tmp` on non-moving arms.
2. **Operand hoisting before potentially-suspending siblings (`fcu_iir/src/lower.rs` + `llvm_emit.rs`)**:
   - In `CallDirect`, `CallIndirect`, `DynCall`, `Tuple`, `Record`, `AnonRecord`, `Array`, `Variant`, and `EffectRequest` lowering inside any unit with `uses_capturing_continuations`: whenever an earlier operand `arg[i]` has `needs_drop` AND any later operand `arg[j]` (`j > i`) may suspend/invoke a capturing effect, hoist `arg[i]` into a fresh temp local `%t_i` registered in `osdc_frame`, set `%t_i` live immediately upon evaluation, and clear `%t_i`'s OSDCU live bit immediately once ownership transfers into the call/aggregate (right after the last sibling operand finishes evaluating and before the call/constructor commits).
   - Also check `CallDirect` / `CallIndirect` / `DynCall` callee expression evaluation vs arguments and `LetPattern` temporaries for the same invariant.
