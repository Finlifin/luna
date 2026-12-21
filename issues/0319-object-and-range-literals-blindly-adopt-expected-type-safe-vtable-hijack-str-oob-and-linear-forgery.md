# Issue 0319: `Object` (`{ a: ..., b: ... }`) and `Range` (`a..b`) Literals Blindly Adopt Any `expected` Type — 100%-Safe `dyn Trait` Vtable Hijack (`RIP = 0x4141414141414141`), 1 GB OOB `str`, and `Linear` Struct Forgery

- **Severity**: **Sev-0** (Complete collapse of Flurry type safety, memory safety, module privacy, and `Linear` resource invariants in 100% safe code with zero `unsafe` and zero casts: arbitrary vtable/instruction-pointer hijack `SIGSEGV (139)` at both `-O0` and `-O2`, 1 GB OOB `str` forgery, `Optional` tag forgery, and arbitrary `Linear` struct forgery)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `a68d3be2`. Originally: `Open` (live-verified on `luna-s1-upstream1` built from `dev@6db02240`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:2976-3004` (`OwnedExprKind::Object` sets `let obj_ty = expected.unwrap_or_else(...)` and emits `emit_anon_record(&vals, obj_ty)` with ZERO validation of `expected`)
  - `compiler/fcu_elab/src/exprs.rs:4047-4054` (`OwnedExprKind::Range` sets `let tup_ty = expected.unwrap_or_else(...)` and emits `emit_tuple(&items, tup_ty)` with ZERO validation of `expected`)

## Authoritative `docs/` Citations

- `docs/type/index.md` & `docs/type/composite-types.md`:
  - Anonymous record/object literals `{ field: expr, ... }` and range expressions `a..b` must be checked against their expected type for structural/nominal compatibility, exact field names, field types, field visibility, and resource invariants.
  - Safe code must NEVER construct a `dyn Trait` fat pointer from arbitrary pointers, forge a `str` with arbitrary length, forge an `Optional` discriminant, or synthesize a nominal/`Linear` struct bypassing its constructor and private fields.

## Minimal Self-Contained Repros

### Repro A — 100%-Safe `dyn Trait` Vtable Hijack (`RIP = 0x4141414141414141`) via Object Literal (`w94_6h_object_and_range_forge_dyn_rce.fl`)

```flurry
trait Runner {
    fn run(*self) -> i32;
}

struct FakeVtable {
    drop_fn: u64,
    run_fn: u64,
}

fn hijack_via_object() -> i32 {
    let data: i64 = 0;
    let vt: FakeVtable = FakeVtable {
        drop_fn: 0x4141_4141_4141_4141u64,
        run_fn: 0x4141_4141_4141_4141u64,
    };
    -- LLVM layout of `dyn Runner` is `{ ptr, ptr }`.
    -- `{ a: data.ref, b: vt.ref }` is accepted as `dyn Runner` with ZERO type check!
    let fake_dyn: dyn Runner = { a: data.ref, b: vt.ref };
    return fake_dyn.run();
}

fn main() -> i32 {
    return hijack_via_object();
}
```

### Repro B — Same 100%-Safe `dyn Trait` Vtable Hijack via Range Literal `data.ref..vt.ref` (`w94_6i_range_forges_dyn_rce.fl`)

Replace `let fake_dyn: dyn Runner = { a: data.ref, b: vt.ref };` with:
```flurry
    let fake_dyn: dyn Runner = data.ref..vt.ref;
```

### Repro C — 100%-Safe 1 GB Out-of-Bounds `str` Forgery Over a 4-Byte Stack Local (`w94_6j_object_forges_private_std_nonnull_str.fl`)

```flurry
fn forge_huge_str(p: *i32) -> str {
    return { a: p, b: 1_000_000_000usize };
}

fn main() -> i32 {
    let x: i32 = 42;
    let s: str = forge_huge_str(x.ref);
    if s.len() == 1_000_000_000usize {
        return 42;
    }
    return 1;
}
```

### Repro D — 100%-Safe `Linear` Struct Forgery (Wrong Field Names / Range) & `Optional` Tag Forgery (`w94_6g_object_forges_linear_only.fl`, `w94_6a_range_expr_forges_any_type.fl`, `w94_6d_range_forges_dyn_or_opt.fl`)

```flurry
struct SecretVault { id: i64, code: i64 }
impl Linear for SecretVault {}

fn forge_via_object() -> SecretVault {
    return { totally_wrong_name: 10i64, other_wrong_name: 32i64 };
}

fn forge_via_range() -> SecretVault {
    return 10i64..32i64;
}

fn forge_optional() -> ?i32 {
    return 1u8..42i32;
}
```

## Exact Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-s1-upstream1 --sysroot tmp/formals/deep-audit/library-s1-upstream1`:

| Repro | `luna check` | Expected | Actual `-O0` | Actual `-O2` |
|---|---|---|---|---|
| Repro A (`w94_6h_object_and_range_forge_dyn_rce.fl`) | **`EXIT 0`** (must reject!) | Type error (`E2202`) | **`SIGSEGV` (`139`)** (`call 0x4141414141414141`) | **`SIGSEGV` (`139`)** |
| Repro B (`w94_6i_range_forges_dyn_rce.fl`) | **`EXIT 0`** (must reject!) | Type error (`E2202`) | **`SIGSEGV` (`139`)** (`call 0x4141414141414141`) | **`SIGSEGV` (`139`)** |
| Repro C (`w94_6j_object_forges_private_std_nonnull_str.fl`) | **`EXIT 0`** (must reject!) | Type error (`E2202`) | **`42`** (1 GB OOB `str`!) | **`42`** |
| Repro D (`w94_6g`, `w94_6a`, `w94_6d`) | **`EXIT 0`** (must reject!) | Type error (`E2202`) | **`42`** (forged `Linear` & `?i32`!) | **`42`** |

Observed LLVM IR (`luna dump --emit llvm` on Repro A `hijack_via_object`):
```llvm
  store { i64, i64 } { i64 4702111234474983745, i64 4702111234474983745 }, ptr %local_1, align 8
  %agg_ins = insertvalue { ptr, ptr } undef, ptr %local_0, 0
  %agg_ins1 = insertvalue { ptr, ptr } %agg_ins, ptr %local_1, 1
  store { ptr, ptr } %agg_ins1, ptr %local_2, align 8
  %load_2 = load { ptr, ptr }, ptr %local_2, align 8
  %dyn_data = extractvalue { ptr, ptr } %load_2, 0
  %dyn_vt = extractvalue { ptr, ptr } %load_2, 1
  %vt_slot = getelementptr ptr, ptr %dyn_vt, i64 1
  %vt_fn = load ptr, ptr %vt_slot, align 8
  %dyn_call = call fastcc i32 %vt_fn(ptr %dyn_data, ptr null)
```
Both `fake_dyn.run()` and `fake_dyn`'s scope-exit drop glue load and jump directly to `0x4141414141414141`!

## Root Cause Analysis

1. **`OwnedExprKind::Object` (`compiler/fcu_elab/src/exprs.rs:2976-3004`)**:
   ```rust
   let obj_ty = expected.unwrap_or_else(|| { ... });
   ...
   let rec = elab.body.emit_anon_record(&vals, obj_ty, range);
   ```
   When `expected` is `Some(T)`, elaboration neither checks that `T` is a compatible `Record`/`Object` (nor checks field names, field count, field types, or visibility/nominal identity), nor constructs the inferred `Record(&fields)` and unifies it against `expected`. Instead it stamps `obj_ty = expected` directly onto `AnonRecord(&vals)`, which LLVM lowers by blindly emitting `insertvalue` into field `0, 1, ...` of whatever aggregate LLVM type `T` lowers to (`{ ptr, ptr }` for `dyn Trait`, `{ ptr, i64 }` for `str`, `{ i64, i64 }` for any 2-field `Linear` struct, `{ ptr, i64, i64 }` for `Vec`, etc.).
2. **`OwnedExprKind::Range` (`compiler/fcu_elab/src/exprs.rs:4047-4054`)**:
   ```rust
   let tup_ty = expected.unwrap_or_else(|| {
       TypeRef::from_closed(elab.pool().intern_term(elab.tid(), &TermKey::Tuple(&item_tys)))
   });
   let expr_out = elab.body.emit_tuple(&items, tup_ty, range);
   ```
   Identical bug: stamps `expected` directly onto `Tuple(&items)` without validating that `expected` is a compatible `Range` or matching `Tuple` type.
3. **Fix**: Always compute the true inferred type of `Object` (`Record(&fields)` / `Object`) and `Range` (`Range` / `Tuple(&item_tys)`) and unify/check against `expected` with standard type-mismatch diagnostics (`E2202`), rejecting nominal structs, `dyn Trait`, `str`, `Optional`, `ErrorResult`, and mismatched field names/types. Audit all remaining `expected.unwrap_or*` sites in `compiler/fcu_elab/src/exprs.rs` (including `_ => emit_unit(expected)` at line `4071`) for the same anti-pattern.

## Formal Z3 Proof

Verified via `tmp/formals/deep-audit/round-84a05d05/w94_wave34/verify_w94_soundness.py` (`prove_0319`):
- **SAT (Attack)**: Both `expected_kind = TraitObject (dyn Trait)` and `expected_kind = LinearStruct` are accepted by `expected.unwrap_or_else` while violating the specification.
- **UNSAT (Fix)**: Restricting acceptance to structurally/nominally compatible types eliminates arbitrary aggregate forgery.
