# Issue 0103: Generic Type Parameters (`Rigid`/`Bound`) Treated as View-Free (`type_may_carry_view == false`), Allowing 2-Line Safe Higher-Order Closure Stack & Heap UAF (`with_inner`, `pass_through`, `call_thunk`, `Box.with_ref`, `Rc.with_ref`, `Arc.with_view`)

- **Severity**: Sev-0 (100%-safe stack and heap use-after-free + O0-vs-O2 miscompilation divergence in core Flurry with zero `unsafe` and zero `std`, plus 100%-safe heap UAF in `std.mem.{Box, Rc, Arc}`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open on `dev@84a05d05` / `luna-s1-w12` (`sound/fixes@5992ce01`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:5407-5429` (`eval_call` indirect/closure return provenance gate)
  - `compiler/fcu_verify/src/memory_effects.rs:4299-4325` (`ExprView::EffectRequest` return provenance gate)
  - `compiler/fcu_verify/src/memory_effects.rs:6132-6140` (direct call reachability relocation gate)
  - `compiler/fcu_verify/src/memory_effects.rs:8379-8382` (`type_may_carry_view_inner` returns `false` for `TermData::Rigid` / `TermData::Bound`)
  - `compiler/fcu_verify/src/memory_effects.rs:9311` (`type_can_hold_pointer_or_view_inner` returns `false` for `TermData::Rigid` / `TermData::Bound`)
  - `library/std/mem/boxed.fl:146-149` (`Box.with_ref` omits `&self.pointee()` on return type `R`)
  - `library/std/mem/rc.fl:127-130` (`Rc.with_ref` omits `&self.pointee()` on return type `R`)
  - `library/std/mem/arc.fl:223-225` (`Arc.with_view` omits `&self.pointee()` on return type `R`)

## Authoritative Specification

- `docs/resource-management/reachability.md` & `docs/resource-management/memory-effects.md`:
  - Reachability (`&r T`) tracks whether a returned value may carry a memory view or pointer referencing local or parameter storage.
  - Under the strict three-valued / conservative verification discipline (`docs/resource-management/memory-effects.md:237`), unknown or polymorphic types whose instantiation is not known to be view-free must never silently assume view-freedom.
  - A generic type parameter `R` (`TermData::Rigid` / `TermData::Bound`) may be instantiated with `*T`, `str`, `Slice<T>`, `ArcRef<T>`, or any struct/optional/error-result containing a pointer or memory view.

## Minimal Self-Contained Repros

### Repro A — Core Flurry 3-line stack UAF with zero `std` and zero `unsafe` (`hof1_inner_local_escape.fl`)

```flurry
fn with_inner(f: %c fn(*i32) -> R) -> R where R, c: Type.vars.Closure {
    var local: i32 = 42;
    f(local.ref)
}

fn clobber() -> i32 {
    var a: i32 = 99;
    var b: i32 = 99;
    var c: i32 = 99;
    a + b + c
}

pub fn main() -> i32 {
    let p: *i32 = with_inner(|q: *i32| -> *i32 { q });
    let _ = clobber();
    p.*
}
```

### Repro B — Core Flurry 2-line parameter launder (`hof2_param_launder.fl`) & thunk capture launder (`c1_thunk_capture_launder.fl`, `c1c_thunk_vec_slice_uaf.fl`)

```flurry
-- Parameter launder (zero std, zero unsafe):
fn pass_through(x: *i32, f: %c fn(*i32) -> R) -> R where R, c: Type.vars.Closure {
    f(x)
}
fn make_dangling() -> *i32 {
    var local: i32 = 42;
    pass_through(local.ref, |q: *i32| -> *i32 { q })
}
```

```flurry
-- Thunk capture launder (heap Slice UAF):
use std.collections.{Vec, Slice};
pub fn call_thunk(f: %c fn() -> R) -> R where R, c: Type.vars.Closure { f() }
pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(11);
    let sl0 = v.as_slice();
    let sl: Slice<i32> = call_thunk(|| -> Slice<i32> { sl0 });
    var i: i32 = 0;
    while i < 64 { v.push(99); i = i + 1; }
    var churn = Vec<i32>.new();
    churn.push(88);
    let _ = churn.len();
    sl[0usize].*
}
```

### Repro C — Standard library `Box.with_ref`, `Rc.with_ref`, `Arc.with_view` 100%-safe heap UAF (`p3a_box_with_ref_uaf.fl`, `p3b_rc_with_ref_uaf.fl`, `p3c_arc_with_view_uaf.fl`)

```flurry
use std.mem.Box;

fn make_dangling() -> *i32 {
    var b = Box<i32>.new(42);
    b.with_ref(|ptr: *i32| -> *i32 { ptr })
}

pub fn main() -> i32 {
    let p: *i32 = make_dangling();
    var churn = Box<i32>.new(99);
    let _ = churn.get();
    p.*
}
```

(Identical 5-line heap UAF for `Rc<i32>.with_ref(|ptr: *i32| -> *i32 { ptr })` and `Arc<i32>.with_view(|r: ArcRef<i32>| -> ArcRef<i32> { r })`.)

## Expected vs Actual Output

- **Expected**: `luna check` MUST reject all 8 programs with `E7306` / `E7304` / `E7302` (local/parameter/heap view escaping through generic return type `R` or `?R`).
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` = `luna-s1-w12`, `--sysroot tmp/formals/deep-audit/library-s1-w12`):
  - `hof1_inner_local_escape.fl`: `luna check` **exit 0**; O0 exit **`99`** (clobbered dead stack) vs O2 exit **`42`** (O0-vs-O2 divergence!)
  - `hof2_param_launder.fl`: `luna check` **exit 0**; O0 exit **`99`** vs O2 exit **`232`** (O0-vs-O2 divergence!)
  - `c1_thunk_capture_launder.fl`: `luna check` **exit 0**; O0 exit **`99`** vs O2 exit **`232`** (O0-vs-O2 divergence!)
  - `c1c_thunk_vec_slice_uaf.fl`: `luna check` **exit 0**; O0 exit **`88`** | O2 exit **`88`** (freed `Vec` buffer reused by `churn`!)
  - `g5_generic_opt_closure.fl` (`with_local_opt` returning `?R`): `luna check` **exit 0**; O0 exit **`99`** vs O2 exit **`42`**
  - `p3a_box_with_ref_uaf.fl` (`Box.with_ref`): `luna check` **exit 0**; O0 exit **`99`** | O2 exit **`99`** (heap UAF)
  - `p3b_rc_with_ref_uaf.fl` (`Rc.with_ref`): `luna check` **exit 0**; O0 exit **`99`** | O2 exit **`99`** (heap UAF)
  - `p3c_arc_with_view_uaf.fl` (`Arc.with_view`): `luna check` **exit 0**; O0 exit **`99`** | O2 exit **`99`** (heap UAF)
  - Formal Z3 proof in `tmp/formals/deep-audit/round-84a05d05/verify_w15_soundness.py` (T1, T2, T3 PASS).

## Root Cause Analysis

1. **False view-freedom assumption on generic type parameters (`memory_effects.rs:8379-8382, 9311`)**:
   ```rust
   // Owned generic type parameters (`T`) and comptime value arguments (`4` in `Array<u8, 4>`)
   // never carry a runtime borrowed memory view.
   TermData::Rigid { .. }
   | TermData::Bound { .. } => false,
   ```
   Unconstrained generic type parameters `R` / `T` in Flurry have NO static/non-view bound and are freely instantiated with `*i32`, `str`, `Slice<i32>`, `ArcRef<i32>`, etc.
2. **Silent provenance drop in `eval_call` (`memory_effects.rs:5407-5429`)**:
   When a generic higher-order function invokes `f(...)` with return type `R` (or `?R`, `!E R`), `type_may_carry_view(fcu, call_ret_ty)` returns `false`, so `eval_call` returns `DepSet::new()`, dropping ALL `callee_deps` (closure captures) and `arg_deps` (local/param pointers passed to `f`). Thus:
   - `with_inner` never sees that `f(local.ref)` can return `local.ref` (missing `E7306`).
   - `pass_through` and `call_thunk` emit empty reachability summaries, letting callers launder arbitrary local/heap pointers past their lifetime.
   - `ExprView::EffectRequest` (`memory_effects.rs:4300`) and direct-call relocation (`memory_effects.rs:6132, 6138`) suffer the same flaw for generic return types.
3. **Public stdlib contract gap (`boxed.fl:146`, `rc.fl:127`, `arc.fl:223`)**:
   `Box.with_ref`, `Rc.with_ref`, and `Arc.with_view` synthesize pointers via `unsafe { raw_ptr(T, self.raw_addr.*) }` (untracked `usize -> *T`) and declare return type `-> R` without `&self.pointee()`. Because callers only see the public signature contract (`driver.rs:612`), even fixing `type_may_carry_view(Rigid/Bound)` will not protect callers of `Box.with_ref`/`Rc.with_ref`/`Arc.with_view` unless their signatures either declare `-> &self.pointee() R` (and connect `ptr` to `self.pointee()`) or constrain `R` so borrowed views cannot escape.

## Recommended Fix

1. **Compiler (`fcu_verify/src/memory_effects.rs`)**:
   - In `type_may_carry_view_inner` (`8381-8382`) and `type_can_hold_pointer_or_view_inner` (`9311`), treat `TermData::Rigid { .. }` and `TermData::Bound { .. }` conservatively as **`true`** (a generic type parameter may be instantiated with a view/pointer type unless proven view-free). Only comptime value terms (`ValInt`, `ValBool`, etc.) are `false`.
   - Ensure `eval_call` propagates `callee_deps` and `arg_deps` for indirect/closure calls returning `R` (or wrappers containing `R`), so `with_inner` triggers `E7306` and `pass_through`/`call_thunk` require `&x`/`&f` reachability (or emit parametric/callee reachability edges).
   - Check `ExprView::EffectRequest` (`4300`) under the same rule so generic effects do not drop reachability.
2. **Stdlib (`library/std/mem/{boxed.fl, rc.fl, arc.fl}`)**:
   - Annotate `Box.with_ref`, `Rc.with_ref`, and `Arc.with_view` with `-> &self.pointee() R` (or `-> &(self.pointee(), f) R` so closure captures are also preserved across the public boundary).
