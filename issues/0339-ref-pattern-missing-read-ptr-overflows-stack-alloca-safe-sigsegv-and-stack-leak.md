# Issue 0339: `ref` Pattern (`OwnedPatternKind::Ref`) Peels `*T -> T` Without Emitting `ReadPtr` Dereference — 5-Line Valid Safe Code Overflows 4-Byte Stack Alloca with 8-Byte Pointer Store (`SIGSEGV` / Stack-Address Leak)

- **Severity**: Sev-0 (Catastrophic stack-buffer overflow and memory corruption on **100% valid, idiomatic safe Flurry code** — `store ptr %load_1, ptr %local_2 (alloca i32), align 8` writes 8 bytes into a 4-byte stack slot, smashing adjacent stack memory -> `SIGSEGV` at `-O0` and UB / ASLR stack-address leak at `-O2`!)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f9e2bf73`. Originally: Open on `dev@c0029b89` (`luna-s1-perf2`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/patterns.rs:2990-3013` (`OwnedPatternKind::Ref(inner_id)` unwraps `TermData::Pointer(inner) -> pointee`, checks `Copy`, and returns `elaborate_pattern(..., inner_id, pointee)` directly WITHOUT emitting a pointer dereference node in `BodyIr`!)

## Authoritative Specification

- `docs/control-flow/pattern-matching/index.md` & `docs/resource-management/pointers.md`:
  - A `ref` pattern matching a `*T` scrutinee (where `T: Copy`) MUST dereference the pointer at runtime to load a value of type `T` before binding or matching the inner pattern.

## Minimal Self-Contained Repro

### Repro — 5-Line 100%-Valid Safe Program Smashes Stack and Crashes (`w99_10d_ref_pattern_on_struct_or_ptr.fl`)

```flurry
pub fn main() -> i32 {
    var x: i32 = 42;
    let p: *i32 = x.ref;
    p match {
        ref v => v,
    }
}
```

## Expected vs Actual Output

- **Expected**: `luna check` passes and BOTH `--opt-level 0` and `--opt-level 2` exit cleanly with **`42`**.
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` -> `luna-s1-perf2`, `--sysroot library`):
  - `luna check`: **`exit 0`**
  - `luna build --opt-level 0`: **`exit 0`**, run: **`exit 139` (`SIGSEGV` — stack buffer overflow!)**
  - `luna build --opt-level 2`: **`exit 0`**, run: **`exit 232`** (UB / leaks low bits of stack address!)
  - **Emitted LLVM IR** (`luna dump --emit llvm`):
    ```llvm
    entry:
      %local_2 = alloca i32, align 4        ; 4-BYTE stack slot for `v: i32`!
      %local_1 = alloca ptr, align 8        ; `p: *i32`
      %local_0 = alloca i32, align 4        ; `x: i32`
      store i32 42, ptr %local_0, align 4
      store ptr %local_0, ptr %local_1, align 8
      %load_1 = load ptr, ptr %local_1, align 8
      br label %arm_test_1
    arm_test_1:
      store ptr %load_1, ptr %local_2, align 8   ; <-- BUG: 8-BYTE PTR STORE INTO 4-BYTE ALLOCA!
      %load_2 = load i32, ptr %local_2, align 4  ; <-- loads low 32 bits of `&x` as `i32`!
      br label %match_merge_0
    ```

## Root Cause Analysis

In `compiler/fcu_elab/src/patterns.rs:2990-3013`:

```rust
OwnedPatternKind::Ref(inner_id) => {
    let pointee = match elab.pool().view(scrutinee_ty.core) {
        TermData::Pointer(inner) => TypeRef::new(inner, scrutinee_ty.env),
        ...
    };
    if crate::exprs::is_type_provably_non_copy(exec, elab, pointee.core) { ... }
    let mut el = elaborate_pattern(exec, elab, file, *inner_id, pointee, mutable)?;
    el.structural_exact = false;
    Ok(el)
}
```

1. `OwnedPatternKind::Ref` strips `*T` to `T` in the type passed to `elaborate_pattern` (`v` is allocated as `local_2: i32`), **but discards the `Ref` wrapper completely instead of emitting a `PatView::Then(Bind(ptr_tmp), ReadPtr(ptr_tmp), inner.pat_id)` (or dedicated `PatView::Deref`) in `BodyIr`!**
2. Therefore, `fcu_iir` / `llvm_emit` receives a bare `PatView::Binding { local: local_2 }` directly against the `ptr`-typed scrutinee `%load_1` and emits `store ptr %load_1, ptr %local_2, align 8` — overflowing the 4-byte `alloca i32` (or 1-byte `alloca u8`) by 4–7 bytes on the stack and corrupting adjacent locals / saved frame state!

## Formal Z3 Verification

Proven in `tmp/formals/deep-audit/round-84a05d05/w99_wave39/verify_w99_soundness.py` (`T4a`/`T4b`):
- `T4a` (`SAT`): `emits_deref = False` yields `store_bytes = 8 > slot_bytes = 4` (stack buffer overflow).
- `T4b` (`UNSAT`): emitting `ReadPtr` before binding ensures `store_bytes == slot_bytes == pointee_bytes`.

## Recommended Fix

In `compiler/fcu_elab/src/patterns.rs:2990-3013`:
- Emit an actual runtime pointer dereference in `BodyIr` for `OwnedPatternKind::Ref`: allocate a synthetic pointer local `ptr_tmp: *T`, bind it with `pat_binding(ptr_tmp, pat_wild)`, emit `read_e = emit_read_ptr(emit_local(ptr_tmp), pointee)`, and wrap `inner.pat_id` via `pat_then(bind_ptr, read_e, inner.pat_id, span)` (or add a first-class `PatView::Deref(inner)` lowered to `load T, ptr %scrut` in both `llvm_emit` and `match_dag_emit`).
