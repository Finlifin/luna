# Issue 0323: `OptionPropagate` (`?`) Unconditionally Accepts Any `TermData::NormalForm` Return Type (`Tuple<*i32, i64>`, `Tuple<Ticket, i64>`) — 100%-Safe Null-Pointer `SIGSEGV` and `Linear` Fabrication

- **Severity**: **Sev-0** (100%-safe null-pointer dereference `SIGSEGV (139)` at `-O0` / UB at `-O2`, and 100%-safe `Linear` resource fabrication from thin air in non-generic functions returning `Tuple<...>` or `Array<...>`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f9e2bf73`. Originally: `Open` (live-verified on `luna-current` / `luna-s1-perf2` built from `dev@c0029b89`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:3241-3307` (`OwnedExprKind::OptionPropagate`: line `3253` unconditionally allows `TermData::NormalForm { .. }` in `enc_allows_opt`, emitting `return OptionalAbsent : ret_ty` (`const_null`) for non-optional `Tuple`/`Array` return types; line `3306` also silently treats `?` on non-optional values as a no-op)

## Authoritative `docs/` Citations

- `docs/type/index.md` & `docs/algebraic-effect-and-delimited-continuation/error-handling.md`:
  - The optional propagation operator `?` is valid ONLY when the enclosing function's return type is an optional type `?R` (and the operand has type `?T`).
  - Safe code must NEVER fabricate a non-optional `Tuple<*i32, i64>` or `Tuple<Ticket, i64>` by returning `OptionalAbsent` (`const_null`).

## Minimal Self-Contained Repros

### Repro A — 100%-Safe Null-Pointer Dereference `SIGSEGV (139)` via `?` in `fn() -> Tuple<*i32, i64>` (`w95_8c_opt_prop_nf_forges_ptr_sigsegv.fl`)

```flurry
fn forge_tuple_ptr() -> Tuple<*i32, i64> {
    let none: ?i32 = null;
    let _ = none?;
    return forge_tuple_ptr();
}

fn main() -> i32 {
    let (p, _) = forge_tuple_ptr();
    return p.*;
}
```

### Repro B — 100%-Safe `Linear` Resource Fabrication via `?` in `fn() -> Tuple<Ticket, i64>` (`w95_8e_opt_prop_nf_forges_linear_tuple.fl`)

```flurry
struct Ticket {
    id: i64,
}
impl Linear for Ticket {}

fn forge_linear_tuple() -> Tuple<Ticket, i64> {
    let none: ?i32 = null;
    let _ = none?;
    return forge_linear_tuple();
}

fn main() -> i32 {
    let (t, _) = forge_linear_tuple();
    let Ticket { id } = t;
    return 42 + id.as(i32);
}
```

## Exact Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current --sysroot library` (`luna-s1-perf2`, `dev@c0029b89`):

| Repro | `luna check` | Expected | Actual `-O0` | Actual `-O2` |
|---|---|---|---|---|
| Repro A (`w95_8c_opt_prop_nf_forges_ptr_sigsegv.fl`) | **`EXIT 0`** (must reject!) | `[E2241]` non-optional return type `Tuple<*i32, i64>` | **`SIGSEGV` (`139`)** | **`0`** (LLVM null-deref UB!) |
| Repro B (`w95_8e_opt_prop_nf_forges_linear_tuple.fl`) | **`EXIT 0`** (must reject!) | `[E2241]` non-optional return type `Tuple<Ticket, i64>` | **`42`** (forged `Linear`!) | **`42`** |

## Root Cause Analysis

In `compiler/fcu_elab/src/exprs.rs:3247-3284`:
```rust
let enc_allows_opt = ret_ty.core == TermId::ANY_TYPE
    || matches!(
        elab.pool().view(ret_ty.core),
        TermData::Optional(_)
            | TermData::Bound { .. }
            | TermData::Rigid { .. }
            | TermData::NormalForm { .. }
            | TermData::AssociatedType { .. }
            | TermData::FieldType { .. }
            | TermData::ComptimeCall { .. }
    );
```
1. `Tuple<...>` and `Array<T, N>` are concrete `TermData::NormalForm` types — NOT optional types! Because line `3253` unconditionally permits ANY `TermData::NormalForm`, `none?` passes `luna check` in any non-generic function returning `Tuple<...>` or `Array<...>`, and emits `emit_return(emit_optional_absent(ret_ty))`.
2. In LLVM lowering, `IirInstView::OptionalAbsent` emits `const_null(inst_ty)` for the aggregate `{ ptr, i64 }` or `{ { i64 }, i64 }`, fabricating a null `*i32` (instant `SIGSEGV`) or zeroed `Linear` `Ticket` in 100% safe code.
3. Furthermore, allowing unconstrained `TermData::Rigid` / `TermData::Bound` (`fn forge() -> T where T`) causes `luna check` to falsely pass (`EXIT 0`) and only fail later during monomorphization (`luna build`).
4. **Fix**: Only allow `TermData::Optional(_)` (or a `Type` normal form/alias that actually normalizes to `TermData::Optional(_)`, NEVER concrete non-optional `Tuple`/`Array` normal forms); reject non-optional `NormalForm` and unconstrained generic return types with `[E2241]` during elaboration, and reject `?` applied to non-optional operands at line `3306`.

## Formal Z3 Proof

Verified via `tmp/formals/deep-audit/round-84a05d05/w95_wave35/verify_w95_soundness.py` (`prove_0323`):
- **SAT (Attack)**: `ret_kind = NormalForm(Tuple<*i32, i64>)` is accepted by `enc_allows_opt` and emits `const_null`.
- **UNSAT (Fix)**: Restricting `enc_allows_opt` to genuine `Optional` return types eliminates fabrication.
