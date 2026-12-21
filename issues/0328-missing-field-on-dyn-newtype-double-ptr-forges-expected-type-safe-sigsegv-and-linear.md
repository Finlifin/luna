# Issue 0328: Missing Field Access on `dyn Trait`, `newtype`, `**T`, and `Record` Bypasses `E2266` and Blindly Adopts Expected Type — 100% Safe Null-Pointer `SIGSEGV` and `Linear` Forgery

- **Severity**: Sev-0 (100% safe arbitrary type forgery — null `*T` dereference `SIGSEGV`, O0-vs-O2 UB divergence, and `Linear` resource fabrication without calling any constructor)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `e8c9a978`. Originally: Open on `dev@c0029b89` (`luna-s1-perf2`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:20052-20114` (`elaborate_projection_inner` -> `missing_field_on_concrete` whitelist omits `TermData::TraitObject`, `DeclKind::Newtype`, `TermData::Pointer`, and `TermData::Record`, falling through `_ => false` to line `20111` where `let ty = expected.unwrap_or(ANY_TYPE); emit_named_field(base_e, field_sym, ty)` blindly fabricates any expected type!)

## Authoritative Specification

- `docs/traits/dynamic-interfaces.md`: `dyn Trait` is an opaque dynamically dispatched interface object exposing only its trait methods — it has no named data fields.
- `docs/type/nominal-types.md` / `docs/resource-management/pointers.md`: Accessing a nonexistent field on any concrete type (including `dyn Trait`, `newtype`, nested pointers `**T`, and anonymous records) MUST be a hard static type error (`E2266`), never silently fabricate a zeroed/undef value of the surrounding expected type.
- `docs/resource-management/once-clone-copy.md` & `docs/program-verification/safety.md`: Safe code MUST NOT forge pointers (`*T`) or `Linear` resources out of thin air.

## Minimal Self-Contained Repros

### Repro A — Missing field on `dyn Trait` forges `*i32` -> 100% safe `SIGSEGV` + O0-vs-O2 UB (`w97_3a_missing_field_dyn_trait_ptr_sigsegv.fl`)

```flurry
trait Worker {
    fn run(*self) -> i32;
}
struct S { v: i32 }
impl Worker for S {
    fn run(*self) -> i32 { return self.*.v; }
}

fn main() -> i32 {
    let s: S = S { v: 1 };
    let d: dyn Worker = s.dyn(Worker);
    let p: *i32 = d.nonexistent_field;
    return p.*;
}
```

### Repro B — Missing field on `newtype` forges `Linear` `Ticket` in 100% safe code (`w97_3b_missing_field_newtype_linear_forgery.fl`)

```flurry
newtype Wrap = i32;

struct Ticket {
    code: i32,
}
impl Linear for Ticket {}

fn consume(t: Ticket) -> i32 {
    let Ticket { code } = t;
    return code + 42;
}

fn main() -> i32 {
    let w: Wrap = Wrap(7);
    let forged: Ticket = w.does_not_exist;
    return consume(forged);
}
```

### Repro C — Missing field on `**i32` (`TermData::Pointer` after single auto-deref) forges `*i32` -> `SIGSEGV` (`w97_3c_missing_field_double_ptr_sigsegv.fl`)

```flurry
fn main() -> i32 {
    let x: i32 = 1;
    let p: *i32 = x.ref;
    let pp: **i32 = p.ref;
    let forged: *i32 = pp.nonexistent_field;
    return forged.*;
}
```

## Expected vs Actual Output

- **Expected**: All three programs MUST be rejected at `luna check` with `[E2266] no field ... on type ...`.
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` -> `luna-s1-perf2`, `--sysroot library`):
  - `w97_3a_missing_field_dyn_trait_ptr_sigsegv.fl`:
    - `luna check`: **`exit 0`** (0 diagnostics!)
    - `--opt-level 0`: **`exit 139` (`SIGSEGV`)** — dereferences null/zeroed forged `*i32`!
    - `--opt-level 2`: **`exit 232`** (LLVM `undef` UB divergence!)
  - `w97_3b_missing_field_newtype_linear_forgery.fl`:
    - `luna check`: **`exit 0`**
    - `--opt-level 0`: **`exit 42`**, `--opt-level 2`: **`exit 42`** — forges a zeroed `Linear` `Ticket { code: 0 }` and passes it to `consume` without ever constructing a `Ticket`!
  - `w97_3c_missing_field_double_ptr_sigsegv.fl`:
    - `luna check`: **`exit 0`**
    - `--opt-level 0`: **`exit 139` (`SIGSEGV`)**
    - `--opt-level 2`: **`exit 232`** (O0-vs-O2 UB divergence!)

## Root Cause Analysis

In `compiler/fcu_elab/src/exprs.rs:20052-20114`, `elaborate_projection_inner` attempts to reject nonexistent fields using a hand-maintained whitelist `missing_field_on_concrete`:

```rust
let missing_field_on_concrete = match elab.pool().view(inner_core) {
    TermData::Nominal { decl, .. } => ... matches!(hdr.kind, DeclKind::Struct | DeclKind::SyntheticStruct | DeclKind::Enum | DeclKind::SyntheticEnum),
    TermData::NormalForm { head, .. } => ...,
    TermData::Primitive(p) => !matches!(p, Primitive::Type | Primitive::Object | Primitive::Never),
    TermData::Optional(_) | TermData::ErrorResult { .. } | TermData::Tuple(_) | ... => true,
    TermData::Bound { .. } | TermData::Rigid { .. } => ...,
    _ => false,
};
...
let ty = expected.unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE));
let e = elab.body.emit_named_field(base_e, field_sym, ty, range);
Ok((e, ty))
```

1. `TermData::TraitObject` (`dyn Trait`), `DeclKind::Newtype` (and `DeclKind::Union` if unmatched), `TermData::Pointer` (reached when `base` is `**T` and only one pointer layer is peeled to get `inner_core`), `TermData::Record`, `TermData::BitVec`, and `TermData::Computation` all fall into `_ => false`.
2. Control then drops straight to line `20111`, which **blindly assigns `expected`** (e.g. `*i32` or `Linear` `Ticket`) to a bogus `NamedField` expression.
3. Downstream `fcu_iir` / `llvm_emit` lowers unresolved `NamedField` projections to zero/undef of the fabricated type, yielding 100%-safe null pointer dereferences and `Linear` forgery.

## Formal Z3 Verification

Proven in `tmp/formals/deep-audit/round-84a05d05/w97_wave37/verify_w97_soundness.py` (`T1a`/`T1b`):
- `T1a` (`SAT`): concrete types absent from the whitelist (`TraitObject`, `Newtype`, `DoublePointer`, `Record`) satisfy `forges_expected` (`*T` / `Linear`).
- `T1b` (`UNSAT`): flipping the check to reject every concrete non-`Object`/non-`Type`/non-`Never` term (defaulting `_ => true` instead of `_ => false`) eliminates expected-type forgery completely.

## Recommended Fix

Invert the fallback in `elaborate_projection_inner` (`compiler/fcu_elab/src/exprs.rs:20053-20113`):
- Explicitly allow unresolved `NamedField` deferral ONLY for genuinely open/dynamic reflection terms (`Primitive::Object`, `Primitive::Type`, `Primitive::Never`, unresolved inference holes / symbolic comptime fallback / deriver `Self`).
- Reject ALL other concrete `TermData` variants (`TraitObject`, `Nominal` including `Newtype`/`Union`, `Pointer`, `Record`, `BitVec`, `Computation`, etc.) with `E2266` (`no field \`{field_name}\` on type \`{ty_str}\``).
- Never blindly adopt `expected` as the result type of an unresolved `NamedField` expression.
