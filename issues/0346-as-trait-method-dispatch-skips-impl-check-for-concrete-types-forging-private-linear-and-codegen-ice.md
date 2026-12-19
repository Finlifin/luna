# Issue 0346 · Value-level `recv.as(Trait).method(...)` and type-level `T.as(Trait).method(...)` skip trait-implementation checking for all concrete types, executing default trait methods on non-implementing types (forging private `Linear` tokens) and crashing LLVM on required methods

- **Severity**: Sev-0 (Arbitrary concrete types bypass trait conformance to execute default trait methods — forging cross-module private `Linear` tokens in 100%-safe code — and pass `luna check` before crashing LLVM emission with `missing linked callee`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `e8c9a978`. Originally: Open (reproduced on `luna-s1-astra4` / `dev@f9e2bf73`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:12645-12705` (value-level `recv.as(Trait).method(...)`)
  - `compiler/fcu_elab/src/exprs.rs:11214-11260` (type-level `T.as(Trait).method(...)`)
- **Authoritative Spec**:
  - `docs/traits/implementation-resolution.md` & `docs/traits/declarations.md`: trait-disambiguated calls `recv.as(Trait).method(...)` and `T.as(Trait).method(...)` are valid ONLY if the receiver/subject type `T` satisfies `T :- Trait` (via an in-scope `impl` or lexical `where` capability).

---

## Root Cause Analysis

Both trait-disambiguation call paths in `compiler/fcu_elab/src/exprs.rs` restrict their missing-impl error check to a tiny subset of type kinds, **completely skipping all concrete types (`Nominal`, `Primitive`, `Tuple`, `Array`, etc.)**:

1. **Value-level `recv.as(Trait).method(...)` (`exprs.rs:12656-12667`)**:
   ```rust
   if !elab.undo.in_speculative_probe()
       && !selected_any_impl
       && !is_self_dyn
       && subj_for_check != TermId::ANY_TYPE
       && matches!(
           elab.pool().view(subj_for_check),
           TermData::Rigid { .. }
               | TermData::Bound { .. }
               | TermData::Closure { .. }
               | TermData::ContextualClosure { .. }
       )
   {
       // discharge_trait_goal(...) -> error if Unsatisfied
   }
   ```
   When `subj_for_check` is a concrete `Nominal` struct/enum (`Attacker`, `NoEq`, `Ticket`, `Vec<f64>`) or `Primitive` (`f64`, `f32`), the `matches!(..., Rigid | Bound | Closure | ContextualClosure)` guard is **false**! So even when `selected_any_impl == false`, **no trait-satisfaction check runs at all** — elaboration silently falls through to the trait declaration's method!

2. **Type-level `T.as(Trait).method(...)` (`exprs.rs:11237-11242`)**:
   ```rust
   if matches!(sel, ImplSelection::NotFound)
       && matches!(
           elab.pool().view(subj_ty),
           TermData::Closure { .. } | TermData::ContextualClosure { .. }
       )
   {
       // emit error
   }
   ```
   Only `Closure`/`ContextualClosure` is rejected on `ImplSelection::NotFound`! Every concrete `Nominal` or `Primitive` type silently falls through to the trait member declaration!

**Consequences**:
- If `Trait` defines a **default method body** (e.g., a sealed/capability trait `pub trait Authorized { fn mint_tx(*self) -> TxToken { ... } }`), **any unrelated type `Attacker {}` that never implemented `Authorized` can execute `a.as(secret.Authorized).mint_tx()` or `Attacker.as(secret.Authorized).mint_tx(a.ref)` in 100%-safe code**, passing `luna check`, compiling cleanly at `-O0` and `-O2`, and minting private `Linear` capability tokens!
- If `Trait` has a supertrait bound (`trait Dup :- Copy { fn dup(*self) -> Self { self.* } }`), `t.as(Dup).dup()` on a `Linear` `Ticket` or `Vec<i32>` passes `luna check` (`CHECK=0`) and crashes monomorphization during `luna build`.
- If `Trait` has a **required method** without a default body (`f64.as(Eq).eq`, `f32.as(Eq).eq`, `Vec<f64>.as(Eq).eq`, `VecDeque<f64>.as(Eq).eq`, `NoEq.as(Eq).eq`, `Ticket.as(Clone).clone`), `luna check` exits `0` and `luna build` crashes LLVM emission with `missing linked callee 0`!

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: Non-Implementing Type Executes Sealed Trait Default Method & Forges Private `Linear` Token (`w101_14c_as_unimpl_sealed_linear_mint.fl` & `w101_15e_type_level_as_unimpl_sealed_linear.fl`)
```flurry
mod secret {
    pub struct TxToken {
        id: i32,
    }
    impl Linear for TxToken {}

    pub fn consume(t: TxToken) -> i32 {
        let TxToken { id } = t;
        id
    }

    pub trait Authorized {
        fn mint_tx(*self) -> TxToken {
            TxToken { id: 42 }
        }
    }
}

struct Attacker {}

fn main() -> i32 {
    let a = Attacker {};
    let tok = a.as(secret.Authorized).mint_tx();
    // Type-level form also reproduces:
    // let tok = Attacker.as(secret.Authorized).mint_tx(a.ref);
    secret.consume(tok)
}
```
- **Expected**: Compile-time error (`Attacker` does not implement `secret.Authorized`).
- **Actual (`luna-s1-astra4`)**:
  - Value-level `a.as(secret.Authorized).mint_tx()`: **`CHECK=0 | B0=0 B2=0 | O0_RC=42 | O2_RC=42`**!
  - Type-level `Attacker.as(secret.Authorized).mint_tx(a.ref)`: **`CHECK=0 | B0=0 B2=0 | O0_RC=42 | O2_RC=42`**!

### Repro 2: Required Trait Method on Non-Implementing Types Passes `luna check`, Crashes LLVM Codegen (`w101_12a`, `w101_13f`, `w101_10g`, `w101_11g`, `w101_9a`)
```flurry
struct NoEq { x: i32 }
fn main() -> i32 {
    let a = NoEq { x: 1 };
    let b = NoEq { x: 1 };
    if a.as(Eq).eq(b.ref) { 42 } else { 0 }
}
```
- **Expected**: Compile-time error (`NoEq` / `f64` / `f32` / `Ticket` does not implement `Eq` / `Clone`).
- **Actual (`luna-s1-astra4`)**:
  - `NoEq.as(Eq).eq(...)`, `f64.as(Eq).eq(...)`, `f32.as(Eq).eq(...)`, `Ticket.as(Clone).clone()`, `Vec<f64>.as(Eq).eq(...)`: ALL pass **`CHECK=0`** and crash `luna build` at `-O0` & `-O2` with:
    ```text
    luna: error: CGU `pkg6_mod0_s0` direct LLVM-C emission failed: (emit-error sink "missing linked callee 0 in ...")
    ```

### Repro 3: Unsatisfied Supertrait Default Method (`trait Dup :- Copy`) Passes `luna check`, Crashes Specialization (`w101_14a`, `w101_14b`, `w101_14e`, `w101_14f`)
- `t.as(Dup).dup()` on `Linear Ticket`, `Drop Guard`, and `Vec<i32>` passes **`CHECK=0`** and crashes `luna build` during specialization.

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w101_wave41/verify_w101_soundness.py`:
- `0346`: **SAT** witness (`is_concrete_ty=True, is_rigid_or_closure=False, has_impl=False, has_default_body=True => trait_check_ran=False, unauthorized_default_exec=True`); **UNSAT** when trait satisfaction is enforced for all receiver/subject types.

---

## Recommended Fix

1. In `compiler/fcu_elab/src/exprs.rs:12656-12705` (value-level `recv.as(Trait).method`): remove the restrictive `matches!(..., Rigid | Bound | Closure | ContextualClosure)` filter so `discharge_trait_goal` is enforced for **all** concrete non-`ANY_TYPE` receiver types whenever `!selected_any_impl && !is_self_dyn`.
2. In `compiler/fcu_elab/src/exprs.rs:11237-11260` (type-level `T.as(Trait).method`): remove the restrictive `matches!(..., Closure | ContextualClosure)` filter and check `discharge_trait_goal` (using `elab.capabilities`, not an empty `CapabilityEnv::new()` at line 11133!) for all concrete non-`ANY_TYPE` subject types on `ImplSelection::NotFound`.
