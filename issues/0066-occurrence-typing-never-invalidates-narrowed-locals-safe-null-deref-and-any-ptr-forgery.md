# Issue 0066: `fcu_elab` Occurrence Typing Never Invalidates Narrowed Locals (`bump_write_version` Dead Code) — Safe Null Dereference & `Any` Arbitrary Pointer Forgery

- **Severity**: Critical (Type Soundness & Memory Safety — Guaranteed `SIGSEGV` Null Dereference and Arbitrary Pointer Forgery in 100% Safe Flurry at Both `-O0` and `-O2`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (`dev@84a05d05`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/unit_elab.rs` (`bump_write_version` L511-534, `occurrence_facts` L536-565)
  - `compiler/fcu_elab/src/locals.rs` (`bump_write_version` L204-215)
  - `compiler/fcu_elab/src/exprs.rs` (assignment, pointer deref write, function call, effect request, and loop elaboration)
- **Authoritative `docs/` Citations**:
  - [`docs/type/refined-type.md`](../docs/type/refined-type.md) / [`docs/type/comptime-gradual-dependent-type.md`](../docs/type/comptime-gradual-dependent-type.md) (Occurrence-typing narrowing is valid ONLY while the narrowed binding has not been mutated directly, via an aliasing pointer, via a function call, or via an effect handler)

---

## Summary

`UnitElab` defines a `write_version` invalidation mechanism specifically to invalidate stale occurrence-typing refinements (`compiler/fcu_elab/src/unit_elab.rs:511-565`):

```rust
/// Bump a local's `write_version` (recording undo trail) to invalidate stale occurrence facts.
pub fn bump_write_version(&mut self, idx: LocalIdx) { ... }
```

**However, `bump_write_version` has ZERO call sites anywhere in `compiler/fcu_elab/src/`!**

As a consequence, once a mutable local (`var x: ?*i32` or `var x: Any`) is narrowed by `if x != null` or `if x is T`, its narrowed type remains active for the **entire lexical branch** regardless of:
1. **Direct reassignment** (`x = null;`),
2. **Indirect pointer write** (`let p = x.ref; p.* = null;` or `let p: *Any = x.ref; p.* = 0x1234usize;`),
3. **Mutating function calls** (`clear(x.ref);`),
4. **Effect handler arm mutations** (`nuke()#;` where handler sets `x = null;`),
5. **Loop back-edge mutations**.

Every one of these vectors passes `luna check` with 0 diagnostics and immediately causes a **null pointer dereference or arbitrary address dereference (`SIGSEGV`) in 100% safe Flurry**!

---

## Formal Counterexample (Z3 4.16.0)

Script: [`tmp/formals/deep-audit/round-84a05d05/verify_w3_soundness.py`](../tmp/formals/deep-audit/round-84a05d05/verify_w3_soundness.py)

```text
[Issue 0066: Stale occurrence narrowing null-deref counterexample] sat [narrowed_type_nonnull = True,
 mutated_to_null = True,
 v_is_null_at_use = True,
 v_init_nonnull = True,
 write_version_bumped = False]
```

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: Direct Reassignment `x = null` After `if x != null` (`SIGSEGV` at `-O0` and `-O2`)

File: [`tmp/formals/deep-audit/round-84a05d05/w3_probes/occurrence_typing_direct_mut_null_deref.fl`](../tmp/formals/deep-audit/round-84a05d05/w3_probes/occurrence_typing_direct_mut_null_deref.fl)

```flurry
pub fn main() -> i32 {
    var target: i32 = 42i32;
    var x: ?*i32 = target.ref;
    if x != null {
        x = null;
        let q: *i32 = x;
        return q.*;
    }
    0i32
}
```

- **Expected**: `let q: *i32 = x;` MUST be rejected with a type mismatch (`expected *i32, found ?*i32`) because `x = null` invalidated the `x != null` narrowing.
- **Actual (`dev@84a05d05`)**: `luna check` **exit `0`**; `-O0` and `-O2` both **crash with `SIGSEGV` (`rc = -11`)**!

### Repro 2: Indirect Pointer Write (`p.* = null`), Call (`clear(x.ref)`), and Effect Handler Mutation (`nuke()#`)

Files:
- [`tmp/formals/deep-audit/round-84a05d05/w3_probes/occurrence_typing_ptr_mut_null_deref.fl`](../tmp/formals/deep-audit/round-84a05d05/w3_probes/occurrence_typing_ptr_mut_null_deref.fl)
- [`tmp/formals/deep-audit/round-84a05d05/w3_extra/occurrence_typing_call_mut.fl`](../tmp/formals/deep-audit/round-84a05d05/w3_extra/occurrence_typing_call_mut.fl)
- [`tmp/formals/deep-audit/round-84a05d05/w3_extra/occurrence_typing_effect_mut.fl`](../tmp/formals/deep-audit/round-84a05d05/w3_extra/occurrence_typing_effect_mut.fl)

- **Actual (`dev@84a05d05`)**:
  - `occurrence_typing_ptr_mut_null_deref`: `check rc=0`; **`-O0` SIGSEGV (`-11`)**, **`-O2` SIGSEGV (`-11`)**!
  - `occurrence_typing_call_mut`: `check rc=0`; **`-O0` SIGSEGV (`-11`)**, **`-O2` SIGSEGV (`-11`)**!
  - `occurrence_typing_effect_mut`: `check rc=0`; **`-O0` SIGSEGV (`-11`)**, **`-O2` masked `0`**!

### Repro 3: Safe Arbitrary Pointer Forgery via `var x: Any` + `let p: *Any = x.ref; p.* = 0x1234usize;`

File: [`tmp/formals/deep-audit/round-84a05d05/w3_extra2/occurrence_any_ptr_forge.fl`](../tmp/formals/deep-audit/round-84a05d05/w3_extra2/occurrence_any_ptr_forge.fl)

```flurry
typealias PtrI32 = *i32;

pub fn main() -> i32 {
    var target: i32 = 42i32;
    var x: Any = target.ref;
    let p: *Any = x.ref;
    if x is PtrI32 do {
        p.* = 0x1234usize;
        let q: *i32 = x;
        return q.*;
    }
    0i32
}
```

- **Expected**: Rejected at compile time (`p.* = ...` invalidates occurrence narrowing on address-taken `x`, so `x` reverts to `Any` and cannot be silently coerced to `*i32`).
- **Actual (`dev@84a05d05`)**: `luna check` **exit `0`**; `luna build` **exit `0`**; native execution **`Segmentation fault (core dumped)` (`rc = 139`)** dereferencing forged address `0x1234`!

---

## Root Cause Analysis & Recommended Fix

1. Wire `elab.bump_write_version(...)` in `compiler/fcu_elab/src/exprs.rs` at **every** mutation/aliasing boundary:
   - **Direct assignment / place assignment**: when assigning to `x` (`AssignLocal`, `AssignPlace`, `BitAssign`, `BitUpdate`), look up `x`'s base `LocalSlot.ty` (NOT the narrowed type!) for RHS typechecking of `x = new_val` AND call `elab.bump_write_version(root_local)`.
   - **Address-taken tracking (`LocalFlags::ADDRESS_TAKEN` or `addr_taken` set on `UnitElab`)**: mark a local as address-taken whenever `.ref` / `AddressOf` is taken (and even better, conservatively refuse occurrence narrowing on address-taken mutable locals, OR invalidate all address-taken locals on every `WritePtr`, `Call`/`CallSimple`/`DynCall`, and `EffectRequest`!).
   - **Effect handlers & closures**: when elaborating an `EffectHandle`, pre-scan handler arms for locals assigned inside any arm and bump their `write_version` at every `EffectRequest` (and on exit from `EffectHandle`). Similarly, bump `write_version` of any local mutated inside a loop body on loop entry!
2. Note on `Any` direct assignment inside `if x is PtrI32`: check RHS of `x = expr` against the **declared** (un-narrowed) type of `x` (`slots[x].ty`), NOT the narrowed type, and bump `x`'s `write_version` immediately after so subsequent reads see the un-narrowed type (or re-narrow from `expr`'s type if valid).
