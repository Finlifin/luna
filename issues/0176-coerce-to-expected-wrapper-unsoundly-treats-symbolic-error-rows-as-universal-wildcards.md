# Issue 0176: `coerce_to_expected_wrapper` unsoundly treats symbolic error-row parameters (`Rigid`/`Bound`/assoc) as universal wildcards, allowing arbitrary error-type forgery in `luna check` and comptime evaluation

- **Severity**: **Sev-1** (definition-site type-system unsoundness: `luna check` accepts completely ill-typed generic functions coercing `![AErr] T` -> `![E] T`, `![A] T` -> `![B] T`, and `![E] T` -> `![BErr] T` with 0 errors; comptime evaluator executes the forged coercion and triggers runtime field-owner type confusion)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `luna-s1-wave15`, `sound/fixes@3cfbb86c`)
- **Affected Subsystem**: `compiler/fcu_elab/src/exprs.rs:616-660` (`coerce_to_expected_wrapper`)

## Authoritative `docs/` Citations

- `docs/algebraic-effect-and-delimited-continuation/error-handling.md`: Error-row subtyping/embedding `![E1, ..., Ek] T <: ![D1, ..., Dm] T` is valid **if and only if** every error type in the source row `{E1, ..., Ek}` is provably contained in the target row `{D1, ..., Dm}` (or proven equal via PTC/type-equality constraints).
- `docs/type/generics.md` / Flurry parametricity: Generic function bodies must type-check parametrically for **all** instantiations of unconstrained type parameters (`forall E. ...`). An unconstrained rigid parameter `E` is NOT a universal supertype or subtype of arbitrary concrete error types `AErr` / `BErr`.

## Root Cause Analysis

In `compiler/fcu_elab/src/exprs.rs:622-659` (`coerce_to_expected_wrapper`):

```rust
let is_symbolic_err = |pool: &semantic_pool::SemanticPool, e: TermId| -> bool {
    e == TermId::ANY_TYPE
        || matches!(
            pool.view(e),
            TermData::Rigid { .. }
                | TermData::Bound { .. }
                | TermData::AssociatedType { .. }
                | TermData::FieldType { .. }
                | TermData::ComptimeCall { .. }
        )
};
let dst_has_symbolic = errors.iter().any(|e| is_symbolic_err(elab.pool(), *e));
let all_covered = dst_has_symbolic
    || src_errs
        .iter()
        .all(|se| errors.contains(se) || is_symbolic_err(elab.pool(), *se));
```

This predicate treats **every** `Rigid`, `Bound`, `AssociatedType`, `FieldType`, or `ComptimeCall` error element as a **universal wildcard** in BOTH directions:
1. **`dst_has_symbolic` (`![AErr] T -> ![E] T`)**: If the destination row contains ANY symbolic parameter `E`, `all_covered` unconditionally becomes `true`, emitting `ErrorConversion::Embed` from ANY concrete source error `![AErr] T` into arbitrary unconstrained `![E] T`!
2. **`is_symbolic_err(se)` (`![A] T -> ![B] T` and `![E] T -> ![BErr] T`)**: If the source row contains ANY symbolic parameter `E` (or `A`), `is_symbolic_err(*se)` is `true`, so `all_covered` unconditionally becomes `true`, emitting `ErrorConversion::Embed` from `![E] T` into an completely unrelated concrete `![BErr] T` or unrelated generic `![B] T`!

Consequences:
1. **`luna check` completely accepts ill-typed generic library functions** across all 4 vectors (`![AErr] -> ![E]`, `![A] -> ![B]`, `![E] -> ![BErr]`, and `if c { make_a(v) } else { 0 }` -> `![E]`) with exit code `0` and **zero diagnostics**, violating parametric definition-site type checking.
2. **Comptime execution actually performs the unsound coercion** before catching it only as an internal VM field-owner mismatch (`field owner mismatch: expected BErr, found AErr`) when a field is projected!
3. If any generic body is lowered polymorphically / via de-specialized IIR without re-elaborating `OpenInstance` on concrete types, `ErrorConversion::Embed` directly causes runtime type confusion between unrelated error types `A` and `B`.

## Formal Z3 Counterexample (`tmp/formals/deep-audit/round-84a05d05/w47/verify_w47_soundness.py`)

For sound parametric subtyping `![S] T <: ![D] T`, we require `forall sigma. forall se in S. sigma(se) in sigma(D)`. Z3 produces immediate SAT counterexamples for all three cases accepted by `exprs.rs:633-637`:
- Vector 1 (`![AErr] -> ![E]`): `sigma(E) = BErr != AErr`
- Vector 2 (`![A] -> ![B]`): `sigma(A) = AErr, sigma(B) = BErr, AErr != BErr`
- Vector 3 (`![E] -> ![BErr]`): `sigma(E) = AErr != BErr`

## Minimal Self-Contained Repros

### Repro A: 4 completely unsound generic functions accepted by `luna check` with 0 errors (`tmp/formals/deep-audit/round-84a05d05/w47/w47_4m_rt_4vectors.fl`)

```flurry
struct AErr { raw: u64 }
struct BErr { ptr: *i32 }

fn make_a(v: u64) -> ![AErr] i32 { error AErr { raw: v } }
fn id_rt(x: ![E] i32) -> &x ![E] i32 where E, { x }

-- Vector 1: concrete ![AErr] coerced into arbitrary unconstrained ![E]
pub fn v1_concrete_to_generic(v: u64) -> ![E] i32 where E, {
    make_a(v)
}

-- Vector 2: generic ![A] coerced into completely unrelated generic ![B]
pub fn v2_generic_to_generic(x: ![A] i32) -> &x ![B] i32 where A, B, {
    id_rt(x)
}

-- Vector 3: generic ![E] coerced into unrelated concrete ![BErr]
pub fn v3_generic_to_concrete(x: ![E] i32) -> &x ![BErr] i32 where E, {
    id_rt(x)
}

-- Vector 4: concrete ![AErr] coerced into ![E] via `if` branch join
pub fn v4_if_join(c: bool, v: u64) -> ![E] i32 where E, {
    if c { make_a(v) } else { 0 }
}

pub fn main() -> i32 { 0 }
```

### Repro B: Comptime VM executes forged `AErr` -> `BErr` coercion (`tmp/formals/deep-audit/round-84a05d05/w47/w47_4l_comptime_err_row_transmute.fl`)

```flurry
struct AErr { raw: u64 }
struct BErr { msg: str }

comptime fn id_err(x: ![E] i32) -> ![E] i32 where E, { x }
comptime fn ct_transmute_err(x: ![A] i32) -> ![B] i32 where A, B, { id_err(x) }

comptime fn run_transmute() -> str {
    let ea: ![AErr] i32 = error AErr { raw: 0x12345678u64 };
    let eb: ![BErr] i32 = ct_transmute_err<.A = AErr, .B = BErr>(ea);
    eb match {
        _! => "ok",
        error b => b.msg,
    }
}

const BAD: str = run_transmute();
pub fn main() -> i32 { 0 }
```

## Exact Expected vs Actual Output

Tested on `luna-s1-wave15` (`sound/fixes@3cfbb86c`, `--sysroot library-s1-wave15`):
- **Repro A (`w47_4m_rt_4vectors.fl`)**:
  - Command: `luna-s1-wave15 check w47_4m_rt_4vectors.fl --sysroot library-s1-wave15`
  - **Expected**: 4 `[E2202]` type-mismatch errors (none of `v1..v4` satisfies error-row inclusion parametrically).
  - **Actual**: **`CHECK EXIT=0`** (0 errors, 0 warnings — all 4 unsound generic functions silently accepted!).
- **Repro B (`w47_4l_comptime_err_row_transmute.fl`)**:
  - **Expected**: Rejected solely at definition site of `ct_transmute_err` without ever evaluating an ill-typed `AErr`-as-`BErr` payload in the VM.
  - **Actual**: Comptime VM runs `run_transmute()`, coerces `AErr` into `![BErr] i32`, and fails inside field projection with `[E2503] const evaluation failed for BAD: field owner mismatch: expected BErr, found AErr`.

## Recommended Fix

In `compiler/fcu_elab/src/exprs.rs:622-659` (`coerce_to_expected_wrapper`):
1. Remove the blanket `dst_has_symbolic` and `is_symbolic_err(*se)` wildcards for `Rigid` / `Bound` / `AssociatedType` / `FieldType`!
2. Require every source error element `se` in `src_errs` to match some destination error element `de` in `errors` via exact structural equality (`de == se`), PTC type-equality (`elab.ptc.are_types_equal(se, de)`), or gradual `TermId::ANY_TYPE` (ONLY when an error element is genuinely gradual `Any` or an unresolved `ComptimeCall` error-row term like `DecideAllocErr(alloc)` whose expansion is proven/deferred — NOT arbitrary rigid type parameters `E`!).
   - Specifically, check whether `DecideAllocErr(allocator)` (a `ComptimeCall` returning a row, wrapped in `DeferredErrorResult`) still works cleanly without treating `Rigid`/`Bound`/`AssociatedType`/`FieldType` as wildcards! Note that `DeferredErrorResult` already has its own dedicated arm right below at line 661, and `DecideAllocErr(alloc)` in `std` uses `deliver_alloc<alloc>` with explicit `DecideAllocErr` normalization rather than arbitrary `Rigid` wildcards.
3. Also audit `check_type_compat` / error-row unification elsewhere in `fcu_elab` and `fcu_tyres` to ensure no other site treats `Rigid`/`Bound`/`AssociatedType` as a wildcard error-row element.
