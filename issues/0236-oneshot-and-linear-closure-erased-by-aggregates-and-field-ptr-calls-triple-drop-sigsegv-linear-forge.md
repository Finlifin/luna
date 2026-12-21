# Issue 0236 · One-shot & `Linear`-capturing closures erased by struct/Optional wrapping and field/pointer calls -> 100%-safe triple-drop, `Vec` triple-free, `Linear` forgery/leak & live `SIGSEGV`

- **Severity**: Sev-0 (Soundness Breach — 100%-safe live `SIGSEGV`, triple-drop/triple-free of `Drop`/`Vec<u64>`, silent `Linear` leak, and `Linear` token duplication/forgery)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `6a91a7ac`, `170d78bb`. Originally: Open (reproduced on `luna-s1-wave18` / `dev@ba924ba9`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/affine_cleanup.rs:142-145, 2086-2106, 6453-6560`
  - `compiler/fcu_verify/src/provider.rs` (`default_is_linear_type` / `default_is_copy_type`)
- **Authoritative Spec**:
  - `docs/resource-management/once-clone-copy.md`: closures capturing non-`Copy` / `Linear` values inherit their affine / `Linear` obligation; one-shot consuming closures may be invoked at most once (exactly once if capturing `Linear`).

---

## Root Cause Analysis

`fcu_verify` tracks one-shot (`FnOnce`) and `Linear`-capturing closures using flat boolean flags on a top-level `LocalTrack` (`is_oneshot_closure`, `is_linear_closure` at [`affine_cleanup.rs:142-145`](../compiler/fcu_verify/src/affine_cleanup.rs#L142-L145)), rather than structurally on `TermData::Closure` / `TermData::ContextualClosure`:

1. **Missing `TermData::Closure` recursion in `is_linear_with_proven_rigids_env` ([`affine_cleanup.rs:6470-6560`](../compiler/fcu_verify/src/affine_cleanup.rs#L6470-L6560))**:
   - `is_linear_with_proven_rigids_env` inspects `Optional`, `Tuple`, `Record`, `ErrorResult`, and `Nominal`, **but has NO arm for `TermData::Closure { environment, .. }` or `TermData::ContextualClosure { context, .. }`**!
   - Placing a `Linear`-capturing closure `let f = || -> LinTok { tok };` into ANY wrapper (`Wrap { f }`, `f?`, `(f, 0)`) immediately sets `local_is_linear[wrapper] = false` and `wrapper.is_linear_closure = false`, allowing `let _ = wrapper;` to **silently leak `LinTok` with zero `E7409` diagnostics**!
2. **`ExprView::Call` ([`affine_cleanup.rs:2086-2106`](../compiler/fcu_verify/src/affine_cleanup.rs#L2086-L2106)) skips one-shot consumption on field calls and pointer deref calls**:
   ```rust
   if let Some((local, field)) = self.resolve_root_local(callee) {
       self.check_local_readable(state, local, field, callee);
       if field.is_none() {
           if let Some(track) = state.locals.get_mut(local.index()) {
               if track.is_oneshot_closure && matches!(track.state, InitState::Live) {
                   track.state = InitState::Moved { move_expr: expr };
               }
           }
       }
   }
   ```
   - When calling a one-shot closure via a struct/tuple field `(w.f)()` (`field.is_some()`), the closure is NEVER marked consumed! Calling `(w.f)(); (w.f)();` runs the consuming body **twice**, and then scope-exit of `w` drops the closure environment a **third time** (triple-drop / triple-free, AND mints **two `LinTok`s from one**)!
   - When calling a one-shot closure via a pointer dereference `let p = f.ref; (p.*)(); (p.*)();` (`resolve_root_local(ReadPtr(p)) == None`, paired with `0237`'s missing `E2225` on `Closure`), `f` is never marked consumed, producing a **100%-safe live `SIGSEGV` (`O0_RC=139 | O2_RC=0`)**!

---

## Z3 Formal Proof

Script: `tmp/formals/deep-audit/round-84a05d05/w74_wave14/verify_w74_soundness.py` (`proof_0236_oneshot_linear_closure_erasure`) — **SAT** for BOTH `Linear` leak (`calls == 0`) and `Linear` forgery / triple-drop (`calls == 2` + scope-exit env drop).

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: 100%-Safe Triple-Drop via `(w.f)(); (w.f)();` (`w74_6a_oneshot_tuple_double_call.fl`)
```flurry
struct DropTok { log: *i64, id: i64 }
impl Drop for DropTok {
    fn drop(*self) -> void { self.*.log.* = self.*.log.* + self.*.id; }
}
struct Wrap where F { f: F }
fn consume_tok(t: DropTok) -> void { let _ = t; }

pub fn main() -> i32 {
    var log: i64 = 0i64;
    do {
        let tok = DropTok { log: log.ref, id: 10i64 };
        let f = || -> void { consume_tok(tok); };
        let w = Wrap { f: f };
        (w.f)();
        (w.f)();
    };
    if log == 10i64 { 0i32 } else { log.as(i32) }
}
```
- **Expected**: Compile error (`E7402` — cannot invoke one-shot closure field twice).
- **Actual (`luna-s1-wave18`)**: **`CHECK_RC=0`**, **`O0_RC=30 | O2_RC=30`** (1 `DropTok` dropped **3 times**!).
- Same pattern with `Vec<u64>` (`w74_6b_oneshot_tuple_vec_double_free.fl`): **`CHECK_RC=0`**, **`O0_RC=7 | O2_RC=7`** (triple-free of `Vec<u64>` buffer!).

### Repro 2: 100%-Safe `Linear` Leak AND `Linear` Token Forgery (`w74_6c_linear_closure_tuple_forge.fl` & `w74_6g_linear_closure_opt_leak.fl`)
```flurry
pub struct LinTok { v: i64 }
impl Linear for LinTok {}
struct Wrap where F { f: F }

pub fn leak_linear_closure(tok: LinTok) -> void {
    let f = || -> LinTok { tok };
    let w = Wrap { f: f };
    let _ = w; -- Linear token NEVER consumed!
}

pub fn double_consume_linear_closure(tok: LinTok) -> Tuple<LinTok, LinTok> {
    let f = || -> LinTok { tok };
    let w = Wrap { f: f };
    let a = (w.f)();
    let b = (w.f)(); -- Forges TWO LinToks from ONE!
    (a, b)
}
```
- **Expected**: `E7409` on `leak_linear_closure` and `E7402` on `double_consume_linear_closure`.
- **Actual (`luna-s1-wave18`)**: **`CHECK_RC=0`**, **`O0_RC=0 | O2_RC=0`**! (`let opt = f?; let _ = opt;` in `w74_6g_linear_closure_opt_leak.fl` also passes with **`CHECK_RC=0`**!).

### Repro 3: 100%-Safe Live `SIGSEGV` via `(f.ref.*)(); (f.ref.*)();` (`w74_6f_oneshot_ptr_deref_call.fl`)
```flurry
struct DropTok { log: *i64, id: i64 }
impl Drop for DropTok {
    fn drop(*self) -> void { self.*.log.* = self.*.log.* + self.*.id; }
}
fn consume_tok(t: DropTok) -> void { let _ = t; }

pub fn main() -> i32 {
    var log: i64 = 0i64;
    do {
        let tok = DropTok { log: log.ref, id: 10i64 };
        let f = || -> void { consume_tok(tok); };
        let p = f.ref;
        (p.*)();
        (p.*)();
    };
    if log == 10i64 { 0i32 } else { log.as(i32) }
}
```
- **Actual (`luna-s1-wave18`)**: **`CHECK_RC=0`**, **`O0_RC=139 (SIGSEGV core dump) | O2_RC=0`**!

---

## Recommended Fix

1. In `compiler/fcu_verify/src/affine_cleanup.rs:6470-6560` (`is_linear_with_proven_rigids_env`) and `provider.rs` (`default_is_linear_type`): recurse into `TermData::Closure { environment, .. }` and `TermData::ContextualClosure { context, .. }` so any closure (or aggregate containing one) that captures a `Linear` value is structurally `Linear`.
2. Encode one-shot status structurally on closure types (or query closure type / body oneshot metadata in `ExprView::Call`): when calling a one-shot closure through a field (`w.f()`), move that field (`use_local_field(state, local, fidx, false, expr)`); reject calling a one-shot closure through a pointer dereference (`p.*()`).
3. Also preserve `last_expr_is_oneshot_closure` / `last_expr_is_linear_closure` across `If` / `Match` joins (joining with `||`).
