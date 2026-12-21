# Issue 0149: `null` Silently Accepted for Any Non-Optional Call Parameter — Forges `Linear` Resources & Private Capabilities Out of Thin Air (`O0/O2=99`) and Crashes LLVM Backend

- **Severity**: **Sev-0** (Complete type-system, linearity, and abstraction-boundary bypass in 100% safe Flurry + LLVM verifier ICE across all non-optional call parameter types)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` (reproduced on `sound/fixes@90d3e8f2` / `luna-s1-w7`, `--sysroot library-s1-w7`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:675-702` (`OwnedExprKind::Null` yields `Optional(TermId::ANY_TYPE)` when `expected` is non-optional)
  - `compiler/fcu_elab/src/exprs.rs:16050-16062` (call-argument type-checking loop skips `unify_expected` whenever `term_contains_any_marker(arg_ty.core)` is true, omitting the `null_mismatch` check that lines `114-133` and `2128-2151` apply to returns!)
  - Related `term_contains_any_marker` skip sites in `compiler/fcu_elab/src/exprs.rs` (`5166-5167`, `5850`, `17886`, `23917-23918`)

---

## Authoritative Semantics

- **`docs/types/optional.md` & `docs/types/index.md`**:
  - `null` is solely the absent value of an optional type `?T`. A non-optional type `T` (including `*T`, `i32`, `NoReturn`, structs, `Box<T>`, and `Linear` resources) does **not** have `null` as an inhabitant.
  - Passing `null` to a parameter of non-optional type `T` MUST be rejected during type checking (`E2202: type mismatch`).
- **`docs/resource-management/index.md`**:
  - A `Linear` type (or a struct with private fields / capability invariants) cannot be forged without executing a valid constructor; arbitrary zero-initialized values must never be fabricated in safe code.

---

## Minimal Self-Contained Repros

### Repro A: Forging a `Linear` Resource Out of Thin Air in 100% Safe Flurry (`check=0`, `O0/O2=99`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w33_noalias/nc13_null_forges_linear_resource.fl`:

```flurry
struct SecretToken { flag: bool, id: i64 }
impl Linear for SecretToken {}

fn redeem(t: SecretToken) -> i32 {
    let SecretToken { flag, id } = t;
    if not flag and id == 0i64 { 99 } else { 1 }
}

fn main() -> i32 {
    -- Zero SecretToken ever constructed! Forged from `null`!
    redeem(null)
}
```

### Repro B: Passing `null` to Non-Optional `*i32` / `NoReturn` / `i32` / `Box<i32>` (`check=0`, LLVM Pre-Opt Verifier ICE!)
Saved at `tmp/formals/deep-audit/round-84a05d05/w33_noalias/nc5_null_to_non_opt_ptr_ice.fl`:

```flurry
fn take_ptr(p: *i32) -> i32 { p.* }
fn main() -> i32 { take_ptr(null) }
```

Saved at `tmp/formals/deep-audit/round-84a05d05/w33_noalias/nc16_null_forges_noreturn.fl`:

```flurry
fn take_nr(x: NoReturn) -> i32 { 99 }
fn main() -> i32 { take_nr(null) }
```

Also reproduced identically for:
- `nc6_null_to_generic_ptr_ice.fl`: `take_gen_ptr<i32>(null)` (`*T`) -> `check=0`, LLVM ICE
- `nc7_null_to_i32_call.fl`: `take_i32(null)` (`i32`) -> `check=0`, LLVM ICE
- `nc9_null_to_box_call.fl`: `take_box(null)` (`Box<i32>`) -> `check=0`, LLVM ICE
- `nc3_atomic_ptr_store_o0_vs_o2.fl`: `AtomicPtr<i32>.new(null)` (`*i32`) -> `check=0`, LLVM ICE
- `nc12_null_forges_struct_value.fl` & `nc17_null_forges_private_capability.fl`: forging arbitrary `{ bool, i64 }` structs (`check=0`, builds & executes `O0/O2=99`!)

(Contrast: `let x: i32 = null;` (`nc8`), `let p: *i32 = null;` (`nc10`), and `S { p: null }` (`nc11`) ARE properly rejected with `error[E2202]: type mismatch: expected ..., found ?_`; ONLY call arguments bypass unification!)

---

## Expected vs Actual Output

### Expected
- Every repro above MUST be rejected by `luna check` with a non-zero exit code and `E2202` type mismatch error (`expected SecretToken / *i32 / NoReturn / ..., found ?_`).

### Actual (on `luna-s1-w7` / `sound/fixes@90d3e8f2`)

1. **Repro A (`nc13_null_forges_linear_resource.fl`) — Safe `Linear` Resource Forgery**:
   - `luna check` exits **`0`** (zero diagnostics!).
   - `luna build --opt-level 0` and `--opt-level 2` BOTH succeed (because LLVM lowers `Optional(ANY_TYPE)` as `{ i1, i64 } zeroinitializer`, which happens to match the exact LLVM layout `{ i1, i64 }` of `SecretToken { flag: bool, id: i64 }`!).
   - Running the compiled binary returns **`O0=99 | O2=99`**: `redeem` consumes a forged `SecretToken { flag: false, id: 0 }` that was never constructed!

2. **Repro B (`nc5_null_to_non_opt_ptr_ice.fl`) — `check=0` + LLVM Pre-Opt Verifier Crash**:
   ```text
   $ luna check nc5_null_to_non_opt_ptr_ice.fl --sysroot library-s1-w7
   (exit code 0, zero diagnostics!)

   $ luna build --opt-level 0 nc5_null_to_non_opt_ptr_ice.fl --sysroot library-s1-w7
   luna: error: CGU `pkg6_mod0_s0` direct LLVM-C emission failed: (emit-error sink "LLVM module verification failed (pre-opt): Call parameter type does not match function signature!
   { i1, i64 } zeroinitializer
    ptr  %call = call fastcc i32 @_FL3FP27_nc5_null_to_non_opt_ptr_iceN8_take_ptrG0_...({ i1, i64 } zeroinitializer)
   ")
   ```

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w33/verify_w33_soundness.py`:
- **SAT (unsound)**: `param_is_optional = False`, `param_is_linear = True`, `arg_is_null = True`, `call_accepted = True` violates non-optional call-argument soundness and permits forging `Linear` values.
- **UNSAT (soundness restored)**: enforcing `arg_is_null => (call_accepted <=> param_is_optional)` makes accepting `null` for any non-optional parameter unsatisfiable.

---

## Root Cause Analysis

1. In `compiler/fcu_elab/src/exprs.rs:675-699`, elaborating `OwnedExprKind::Null` when `expected` is NOT `TermData::Optional(_)` (and not `ErrorResult { result: Optional(_), .. }`) produces `TypeRef::from_closed(Optional(TermId::ANY_TYPE))`.
2. In `compiler/fcu_elab/src/exprs.rs:16050-16062`, the post-inference call-argument checking loop has an early `continue` guard:
   ```rust
   let (arg_e, arg_ty) = pre_args[arg_idx];
   if inst_pt == TermId::ANY_TYPE
       || arg_ty.core == TermId::ANY_TYPE
       || arg_ty.core == TermId::NEVER
       || crate::sigs::term_contains_any_marker(elab.pool(), inst_pt, 0)
       || crate::sigs::term_contains_any_marker(elab.pool(), arg_ty.core, 0)
       || matches!(
           elab.pool().view(arg_ty.core),
           TermData::Primitive(Primitive::Integer | Primitive::Float)
       )
   {
       continue;
   }
   ```
3. Because `arg_ty.core` is `Optional(TermId::ANY_TYPE)`, `term_contains_any_marker(elab.pool(), arg_ty.core, 0)` returns **`true`**, causing the loop to execute **`continue;` and completely skip both `coerce_to_expected_wrapper` and `unify_expected`!**
4. Notably, function body returns (`exprs.rs:114-133`) and `return` statements (`exprs.rs:2128-2151`) already contain a dedicated `null_mismatch` exception for this exact `term_contains_any_marker` trap, whereas call arguments (`16055`), tuple-refined checks (`17886`), `if`/`else` (`5166-5167`), `match` (`5850`), and binary ops (`23917-23918`) do not!
5. When the callee's non-optional parameter happens to share LLVM layout `{ i1, i64 }` (any struct with `(bool, i64)` / `(bool, *T)` / `(u8, usize)` etc., including `Linear` resources and private-field capability tokens), the leaked `{ i1, i64 } zeroinitializer` even passes LLVM's type verifier silently and executes at runtime!

---

## Recommended Fix

1. **Unify `Optional(ANY_TYPE)` head-mismatch checking across ALL `unify_expected` / `term_contains_any_marker` sites in `compiler/fcu_elab/src/exprs.rs`**:
   - Extract a shared helper (e.g., `is_optional_any_mismatch(pool, actual, expected)`) or better yet fix the root architectural cause: do **not** blanket-skip `unify_expected` just because `term_contains_any_marker(actual)` is true when the outer type constructors disagree (e.g. `Optional(_)` vs concrete non-`Optional` `inst_pt`, or `Tuple`/`Array`/`Struct` containing `ANY_TYPE` vs mismatched head constructor).
   - Specifically at `exprs.rs:16050-16062` (call arguments), `17886` (tuple elements), `5166-5167` (`if`/`else`), `5850` (`match`), and `23917-23918` (binary ops), ensure `Optional(ANY_TYPE)` is **never** silently accepted for a concrete non-optional expected type (`*T`, `i32`, `NoReturn`, structs, `Linear` types, etc.), while still allowing valid optional coercion (`?T`, `!E ?T`, or unresolved generic/associated type parameters that may instantiate to `?T`).
   - Also check generic calls (`fn f<T>(x: T)` called as `f(null)` or `f<i32>(null)`): `f<i32>(null)` MUST be rejected (`E2202`), and `f(null)` without type arguments must either reject unresolved `?_` or reject if `T` is constrained/instantiated to non-optional.
2. **Defense-in-depth**:
   - Ensure `Optional(TermId::ANY_TYPE)` is never lowered to a concrete `{ i1, i64 } zeroinitializer` in `fcu_iir` / `llvm_emit` without triggering an internal compiler error or prior elaboration error, so unresolved `?_` can never silently forge a `{ i1, i64 }` struct at runtime.
3. **Regression tests**:
   - Negative `E2202` tests for `redeem(null)` (`Linear` struct), `take_ptr(null)` (`*i32`), `take_gen_ptr<i32>(null)`, `take_i32(null)`, `take_box(null)`, `take_nr(null)` (`NoReturn`), `AtomicPtr<i32>.new(null)`, and `take_tuple((null, 1))` against `(i32, i32)`.
   - Positive tests ensuring `take_opt(null)` (`?i32`), `take_err_opt(null)` (`!MyErr ?i32`), and `take_gen_opt<i32>(null)` (`?T`) still compile and run cleanly.
