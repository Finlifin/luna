# Issue 0237 · `is_type_provably_non_copy` (`_ => false` fallthrough) bypasses `E2225`/`E2227` on `!E T`, `Array<T,N>`, `Closure`, `Record`, `TraitObject`, & generic `Nominal<T>` -> universal 100%-safe `Vec` heap UAF & `Linear` forgery

- **Severity**: Sev-0 (Universal Soundness Breach — 3-line 100%-safe bitwise cloner for ANY non-Copy / `Drop` / `Vec<u64>` / `Linear` type -> live heap UAF corruption, double-drop, and `Linear` token forgery)
- **Status**: Resolved (`swarm/fix-elab`: positive conservative `is_type_provably_copy` backed by `fcu_tyres::discharge_trait_goal` structural `Copy` propagation + PTC finite type-equality disjunction elimination; verified by `issue_0237_positive_copy_check_rejects_non_copy_compound_and_generic_deref`)
- **Affected Subsystem**: `compiler/fcu_elab/src/exprs.rs:1685, 2459, 25178-25245` (`is_type_provably_non_copy`), `compiler/fcu_elab/src/patterns.rs:2935`
- **Authoritative Spec**:
  - `docs/resource-management/pointers.md` & `docs/resource-management/once-clone-copy.md`: dereferencing a pointer by value (`p.*`) or binding via `ref` pattern in safe code MUST require the pointee type to implement `Copy`; moving out of a pointer to a non-`Copy` or `Linear` type is strictly forbidden (`E2225`/`E2227`).

---

## Root Cause Analysis

In [`compiler/fcu_elab/src/exprs.rs:25178-25245`](../compiler/fcu_elab/src/exprs.rs#L25178-L25245), `is_type_provably_non_copy` uses an **open-world optimistic default (`_ => false`)** instead of checking `Copy` structurally and conservatively rejecting unproven types:
```rust
pub(crate) fn is_type_provably_non_copy(..., ty: TermId) -> bool {
    match elab.pool().view(ty) {
        TermData::Primitive(Primitive::Continuation) => true,
        TermData::Primitive(_) | TermData::Pointer(_) | ... | TermData::Rigid { .. } => false,
        TermData::Optional(inner) => is_type_provably_non_copy(exec, elab, inner),
        TermData::Tuple(items) => ...,
        TermData::NormalForm { head, .. } if head == Tuple => ...,
        TermData::Nominal { .. } if is_closed_concrete_term_rec(...) => { /* select_impl(Copy) == NotFound */ }
        _ => false, // <--- BYPASSES E2225 / E2227 FOR EVERY OTHER TYPE CONSTRUCTOR!
    }
}
```
Because of the `_ => false` catch-all, **every single one of the following non-`Copy` / `Linear` types silently passes `p.*` (and `ref` patterns) in 100%-safe code**:
1. **`TermData::ErrorResult { errors, result }`** (e.g. `!MyErr Vec<u64>`, `!MyErr LinTok`, `!MyErr DropTok`)
2. **`TermData::NormalForm { head: Array, .. }`** (e.g. `Array<DropTok, 1>`, `Array<Vec<u64>, 1>`)
3. **`TermData::Closure { .. }` & `TermData::ContextualClosure { .. }`** (closures capturing `Drop` / `Linear` values!)
4. **`TermData::Record(fields)`** (anonymous records `{ v: Vec<u64> }`)
5. **`TermData::TraitObject { .. }`** (`dyn Trait`)
6. **`TermData::Nominal { args, .. }` containing a generic `Rigid` `T`** (`Wrap<T>` fails `is_closed_concrete_term_rec`, bypassing definition-side `E2225` even under `requires T :- Linear`!)

Wrapping ANY non-`Copy` or `Linear` value `v: T` in `!MyErr T` (zero syntax overhead — implicit coercion `let r1: !MyErr T = v;`) and running `let r2 = do { let p = r1.ref; p.* };` **bitwise-clones ANY `T` in 3 lines of 100%-safe Flurry**!

---

## Z3 Formal Proof

Script: `tmp/formals/deep-audit/round-84a05d05/w74_wave14/verify_w74_soundness.py` (`proof_0237_is_type_provably_non_copy_bypass`) — **SAT** counterexamples for all 5 type constructors (`ErrorResult`, `NormalForm::Array`, `Closure`, `Record`, `GenericNominal`).

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: 100%-Safe Live Heap Use-After-Free on `Vec<u64>` AND `Linear` Token Forgery (`w74_7e_vec_uaf_via_err_deref.fl`)
```flurry
use std.collections.Vec;

pub struct LinTok { v: i64 }
impl Linear for LinTok {}
struct MyErr {}

pub fn forge_linear_via_err(tok: LinTok) -> Tuple<LinTok, LinTok> {
    let r1: !MyErr LinTok = tok;
    let r2 = do { let p = r1.ref; p.* }; -- BYPASSES E2225!
    let a = r1 match { x! => x, error _ => LinTok { v: 0i64 } };
    let b = r2 match { x! => x, error _ => LinTok { v: 0i64 } };
    (a, b)
}

pub fn vec_uaf_via_err_deref() -> u64 {
    var v = Vec<u64>.new();
    var i: u64 = 0u64;
    while i < 16u64 { v.push(0x1111111111111111u64); i = i + 1u64; }
    let r1: !MyErr Vec<u64> = v;
    let r2 = do { let p = r1.ref; p.* }; -- Bitwise-clones Vec<u64> in 100%-safe code!
    do { let _ = r2; };                  -- FREES shared backing heap buffer!
    var poison = Vec<u64>.new();
    var j: u64 = 0u64;
    while j < 16u64 { poison.push(0x9999999999999999u64); j = j + 1u64; }
    let v_live = r1 match { ok! => ok, error _ => Vec<u64>.new() };
    v_live.get_ref(0usize) match { ptr? => ptr.*, null => 0u64 }
}

pub fn main() -> i32 {
    let obs = vec_uaf_via_err_deref();
    if obs == 0x1111111111111111u64 { 0i32 } else { 7i32 }
}
```
- **Expected**: `luna check` rejects BOTH `p.*` sites with `E2225` (`pointee type does not implement Copy`).
- **Actual (`luna-s1-wave18`)**:
  - `luna check`: **`CHECK_RC=0`** (0 diagnostics!)
  - `-O0` & `-O2` execution: **`O0_RC=7 | O2_RC=7`** (`v_live[0]` reads poisoned UAF memory `0x9999999999999999` instead of `0x1111111111111111`!).

### Repro 2: 100%-Safe Double-Drop on `Array<DropTok, 1>` and `!MyErr DropTok` (`w74_7a_deref_bypass_array_err.fl`)
- `let arr: Array<DropTok, 1> = [DropTok { log, id: 10 }]; let dup = arr.ref.*;` -> drops `id=10` **twice** (`log1 == 20`)!
- `let res: !MyErr DropTok = DropTok { log, id: 100 }; let dup = res.ref.*;` -> drops `id=100` **twice** (`log2 == 200`)!
- **Actual (`luna-s1-wave18`)**: **`CHECK_RC=0`**, **`O0_RC=220 | O2_RC=220`**!

### Repro 3: 100%-Safe Non-Copy Closure Cloning via `let g = f.ref.*;` (`w74_6i_closure_copy_check.fl`) & Generic `Wrap<T>` Bypass (`w74_7f_universal_generic_clone.fl`)
- `let g = p.*;` on a closure capturing `DropTok` passes **`CHECK_RC=0`**!
- `pub fn universal_clone_linear(x: Wrap<T>) where T, requires T :- Linear` passes **`CHECK_RC=0`**!

---

## Recommended Fix

Replace the optimistic negative check `is_type_provably_non_copy` (`_ => false`) in `compiler/fcu_elab/src/exprs.rs:25178-25245` with a **positive, conservative `is_type_provably_copy(exec, elab, ty)`** check (rejecting `p.*` / `ref` pattern unless `Copy` is **positively proven**!):
- `ErrorResult { errors, result }` / `DeferredErrorResult`: `Copy` iff `result` AND all `errors` are `Copy`.
- `NormalForm { head: Array, args }`: `Copy` iff element type is `Copy` (or length is `0`).
- `Record(fields)`: `Copy` iff all field types are `Copy`.
- `Closure { environment, .. }` / `ContextualClosure { context, .. }`: `Copy` iff ALL captured environment types are `Copy` (and not one-shot).
- `TraitObject { .. }`: `false` (unless bounded by `Copy` and by-value copyable).
- `Nominal { decl, args }`: require positive `Copy` impl selection (including checking `Rigid` args against `Copy` capabilities in `caps`, NOT returning `Copy` when `is_closed_concrete_term_rec` is `false`!).
- Unknown / unreduced / fallback `_`: return **`false`** (not proven `Copy` -> reject with `E2225`/`E2227`).
