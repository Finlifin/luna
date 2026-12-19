# Issue 0238: Call-Argument `term_contains_any_marker` Skip Bypasses Type Checking — Universal 100%-Safe Transmute, `Linear` Forgery/Discharge, Silent `Drop` Skip, and LLVM Verifier Crash

- **Severity**: **Sev-0 (Critical Type-System & Memory-Safety Soundness)**
- **Status**: Resolved (`swarm/fix-elab`: removed blanket `term_contains_any_marker` unification short-circuits across call arguments, returns, branches, match arms, and struct/variant fields, and added matching-head structural recursion in `unify_expected_inner` + tuple `?Any` element retyping in `coerce_to_expected_wrapper`; verified by `issue_0238_call_arg_and_compound_any_type_checks_enforce_outer_heads`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:16856-16873` (call-site argument check in `elaborate_call`)
  - Second-order bypass of Issue `0149` (`opt_any_mismatch` / `opt_any_needs_retype` only guard top-level `?Any`)

## Authoritative `docs/` Citations

- `docs/type-system/index.md` & `docs/type-system/gradual-typing.md`: Flurry is statically type-checked; `Any` is only permitted where explicitly annotated as a gradual top/dynamic type, never as an implicit wildcard that bypasses parameter type checking on unrelated concrete or generic compound types.
- `docs/resource-management/ownership-and-linearity.md` & `docs/resource-management/drop-elaboration.md`: `Linear` values must never be forged from unrelated types or silently discarded without consumption; values implementing `Drop` must execute their destructor when moved/consumed.

## Root Cause Analysis

In `compiler/fcu_elab/src/exprs.rs:16856-16873`, after instantiating each callee parameter type `inst_pt`, the call-site argument check skips `coerce_to_expected_wrapper` and `unify_expected` whenever **either** `inst_pt` **or** `arg_ty` contains an `ANY_TYPE` marker anywhere inside a compound type:

```rust
let opt_any_mismatch = has_optional_any_mismatch(elab.pool(), arg_ty.core, inst_pt, 0);
let opt_any_needs_retype = is_optional_any(elab.pool(), arg_ty.core)
    && inst_pt != TermId::ANY_TYPE
    && !crate::sigs::term_contains_any_marker(elab.pool(), inst_pt, 0);
if !opt_any_mismatch
    && !opt_any_needs_retype
    && (inst_pt == TermId::ANY_TYPE
        || arg_ty.core == TermId::ANY_TYPE
        || arg_ty.core == TermId::NEVER
        || crate::sigs::term_contains_any_marker(elab.pool(), inst_pt, 0)
        || crate::sigs::term_contains_any_marker(elab.pool(), arg_ty.core, 0)
        || matches!(
            elab.pool().view(arg_ty.core),
            TermData::Primitive(Primitive::Integer | Primitive::Float)
        ))
{
    continue;
}
```

This creates **two independent universal type-system bypasses**:

1. **Defect A (`term_contains_any_marker(arg_ty.core)` — line 16866)**: Issue `0149` only checked top-level `Optional<ANY_TYPE>` (`is_optional_any` / `has_optional_any_mismatch`). Wrapping `null` inside a tuple `(null, x)` produces `arg_ty = Tuple<?ANY_TYPE, S>`. Because `arg_ty` is a `Tuple` (not a top-level `Optional`), both `opt_any_mismatch` and `opt_any_needs_retype` are `false`, while `term_contains_any_marker(arg_ty.core)` returns `true`. The loop hits `continue;` and **completely skips `unify_expected`**.
   - Passing `(null, FakeStruct { ... })` to any function expecting a struct `TargetStruct { opt: ?u64, payload: T }` with matching LLVM layout `{ { i1, i64 }, Layout(T) }` passes `luna check`, passes the LLVM verifier, and performs a **100%-safe universal bitwise transmute** at both `-O0` and `-O2` (forging arbitrary `Vec<u64>` addresses or `Linear` tokens).
   - Passing `(null, 1i64)` to `fn takes_bool(b: bool)` or `fn takes_ptr(p: *u64)` passes `luna check` (`CHECK=0`) and crashes LLVM module verification (`Call parameter type does not match function signature`).

2. **Defect B (`term_contains_any_marker(inst_pt)` — line 16865)**: When calling a generic function with a compound parameter type such as `fn f(p: *T) where T` or `fn g(w: MyWrap<T>) where T` with an ill-typed argument whose head does not match (`u64`, `Big`, `newtype LinearToken = *u64`, `newtype OwnedHandle = *i64`), type-argument inference fails to bind `T`, so `freeze_type_ref` freezes `inst_pt` to `*ANY_TYPE` or `MyWrap<ANY_TYPE>`. Then `term_contains_any_marker(inst_pt)` returns `true`, executing `continue;` and **completely skipping `unify_expected`**!
   - Passing a `Linear` newtype `newtype LinearToken = *u64; impl Linear for LinearToken {}` to `fn drop_linear(p: *T) where T` matches LLVM's `ptr` parameter ABI, passes `luna check`, compiles, and runs cleanly at `-O0` and `-O2` — **silently discharging a `Linear` obligation**.
   - Passing a `Drop` newtype `newtype OwnedHandle = *i64; impl Drop for OwnedHandle { ... }` to `fn swallow(p: *T) where T` moves `h` into a `*ANY_TYPE` (`Copy`) parameter so **`OwnedHandle.drop` is never called** at either `-O0` or `-O2`.
   - Passing `u64` or a multi-field struct to `fn takes_ptr(p: *T) where T` or `fn takes_wrap(w: MyWrap<T>) where T` passes `luna check` (`CHECK=0`) and crashes LLVM module verification.

## Minimal Self-Contained Repros

### Repro 1: 100%-Safe Universal Struct Transmute — Forging `Vec<u64>` at `0x4141414141414141` (`SIGSEGV`) & `Linear` Token Forgery

File: `tmp/formals/deep-audit/round-84a05d05/w75_wave15/w75_9m_struct_transmute.fl`

```flurry
use std.collections.Vec;

struct FakeVec {
    a: usize,
    b: usize,
    c: usize,
}

struct SecretLinear {
    secret: u64,
}
impl Linear for SecretLinear {}

struct FakeLinear {
    secret: u64,
}

struct TargetVec {
    opt: ?u64,
    v: Vec<u64>,
}

struct TargetLinear {
    opt: ?u64,
    tok: SecretLinear,
}

fn forge_vec(pair: TargetVec) -> Vec<u64> {
    pair.v
}

fn forge_linear(pair: TargetLinear) -> SecretLinear {
    pair.tok
}

fn main() -> i32 {
    let tok = forge_linear((null, FakeLinear { secret: 0xdeadbeefu64 }));
    let SecretLinear { secret } = tok;
    if secret != 0xdeadbeefu64 { return 1i32; }

    let v = forge_vec((null, FakeVec { a: 0x4141414141414141usize, b: 1usize, c: 1usize }));
    let val = v.get(0usize).unwrap_or(0u64);
    builtin.mem.forget(v);
    val.as(i32)
}
```

Standalone `Linear`-forgery-only variant (`w75_9n_forge_linear_only.fl`): calls `forge_linear((null, FakeLinear { secret: 0xdeadbeefu64 }))`, verifies `secret == 0xdeadbeefu64`, returns `7i32`.

### Repro 2: 100%-Safe `Linear` Discharge & Silent `Drop` Skip via Unbound `*T` Parameter

Files: `w75_9h_ptr_wrapper_runs.fl` and `w75_9i_drop_leak_via_unbound_ptr.fl`:

```flurry
-- w75_9h: Linear discharge
newtype LinearToken = *u64;
impl Linear for LinearToken {}

fn drop_linear_via_unbound_ptr(p: *T) -> i32 where T {
    let _ = p;
    7i32
}

fn main() -> i32 {
    var x: u64 = 42u64;
    let tok: LinearToken = x.ref.as(LinearToken);
    drop_linear_via_unbound_ptr(tok)
}
```

```flurry
-- w75_9i: Drop silently skipped
newtype OwnedHandle = *i64;
impl Drop for OwnedHandle {
    fn drop(*self) {
        std.process.exit(99i32);
    }
}

fn swallow_as_ptr(p: *T) -> i32 where T {
    let _ = p;
    0i32
}

fn main() -> i32 {
    var x: i64 = 1i64;
    let h: OwnedHandle = x.ref.as(OwnedHandle);
    let _ = swallow_as_ptr(h);
    7i32
}
```

### Repro 3: Ill-Typed Arguments Pass `luna check` and Crash LLVM Verifier (`w75_9c`, `w75_9k`)

```flurry
fn takes_generic_ptr(p: *T) -> i32 where T { let _ = p; 7i32 }
fn takes_bool(b: bool) -> i32 { if b { 7i32 } else { 8i32 } }
fn main() -> i32 {
    let a = takes_generic_ptr(0x4141414141414141u64);
    let b = takes_bool((null, 1i64));
    a + b
}
```

## Expected vs Actual Output

Commands executed with `tmp/formals/deep-audit/luna-s1-wave18 --sysroot tmp/formals/deep-audit/library-s1-wave18 --cache-dir tmp/formals/deep-audit/cache-s1-wave18`:

| Repro | Expected | Actual `check` | Actual `-O0` | Actual `-O2` |
|---|---|---|---|---|
| `w75_9m_struct_transmute.fl` | `E2202` type mismatch on both calls | **`CHECK=0` (false accept)** | **`139` (`SIGSEGV`)** | **`139` (`SIGSEGV`)** |
| `w75_9n_forge_linear_only.fl` | `E2202` type mismatch | **`CHECK=0` (false accept)** | **`7` (`Linear` forged)** | **`7` (`Linear` forged)** |
| `w75_9h_ptr_wrapper_runs.fl` | `E2202` type mismatch + `Linear` error | **`CHECK=0` (false accept)** | **`7` (`Linear` discharged)** | **`7` (`Linear` discharged)** |
| `w75_9i_drop_leak_via_unbound_ptr.fl` | `E2202` type mismatch | **`CHECK=0` (false accept)** | **`7` (`Drop` skipped; expected `99`)** | **`7` (`Drop` skipped; expected `99`)** |
| `w75_9c_nonptr_to_generic_ptr.fl` | `E2202` type mismatch | **`CHECK=0` (false accept)** | LLVM verifier crash (`Call parameter type does not match function signature`) | LLVM verifier crash |
| `w75_9k_tuple_null_bypass.fl` | `E2202` type mismatch | **`CHECK=0` (false accept)** | LLVM verifier crash (`i1` vs `{ { i1, i64 }, i64 }`) | LLVM verifier crash |

## Z3 Formal Verification

`tmp/formals/deep-audit/round-84a05d05/w75_wave15/verify_w75_soundness.py` (`check_0238_call_arg_any_skip`) formally models `exprs.rs:16856-16873` and proves both bypass vectors are `SAT`:
- Vector A (`Tuple<?ANY, Fake> -> Target`): `arg_contains_any = True, arg_is_top_opt_any = False, heads_match = False => buggy_skip = True`.
- Vector B (`LinearToken -> *ANY`): `inst_pt_contains_any = True, arg_is_top_opt_any = False, heads_match = False => buggy_skip = True`.

## Recommended Fix

1. Remove the blanket `term_contains_any_marker(inst_pt)` and `term_contains_any_marker(arg_ty.core)` `continue;` short-circuits in `compiler/fcu_elab/src/exprs.rs:16860-16873`.
2. Always run structural `unify_expected` between `arg_ty` and `inst_pt`: top-level `TermId::ANY_TYPE` inside a compound type (`*ANY_TYPE`, `MyWrap<ANY_TYPE>`, `Tuple<?ANY_TYPE, S>`) must only match the corresponding inner position — NEVER the outer head constructor (`Pointer`, `Nominal`, `Tuple`, `Array`, `Optional`, `ErrorResult`, `Function`, primitives).
3. Emit a dedicated unbound-type-parameter / type-mismatch diagnostic whenever a generic type parameter fails to unify against an argument of incompatible outer constructor (e.g., `LinearToken` vs `*T`, `u64` vs `MyWrap<T>`).
