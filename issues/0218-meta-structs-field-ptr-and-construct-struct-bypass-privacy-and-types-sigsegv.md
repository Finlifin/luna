# Issue 0218: `meta.structs.{field_ptr, construct_struct}` & `meta.enums.{enum_variant_field_ptr, construct_enum}` Destroy Module Privacy, Type Safety, and Arity Safety in 100%-Safe Code

- **Severity**: Sev-0 (Catastrophic memory safety & type-system collapse in 4 lines of 100%-safe Flurry: arbitrary private-field mutation, private-struct forgery, arbitrary `*T -> *U` pointer transmute, `undef` struct forgery, and live `SIGSEGV`)
- **Status**: Resolved on `swarm/fix-elab` (`fcu_elab` enforces caller field/nominal visibility, exact field arity & types, packed alignment, union safety, and volatile pointer escape on `meta.structs.*` / `meta.enums.*` and structural builtins)
- **Affected Subsystem**:
  - `library/meta/structs.fl`: lines 5–14 (publicly re-exports `field_ptr`, `construct_struct`, `field_value`)
  - `library/meta/bindings.fl`: lines 440–484 (`pub pure fn field_ptr`, `pub fn construct_struct`), lines 619–633 (`pub pure fn enum_variant_field_ptr`, `pub fn construct_enum`)
  - `compiler/fcu_iir/src/lower.rs`: lines 5783–5955 (lowers `.field_ptr'builtin`, `.construct_struct'builtin`, `.construct_enum'builtin`, `.enum_variant_field_ptr'builtin` directly to `IirOp::PtrField` / `IirOp::Record` / `IirOp::Variant` with ZERO visibility, arity, or field-type validation!)
  - `compiler/fcu_elab/`: no elaboration-time visibility, arity, or field-type checks on `meta.structs.{field_ptr, construct_struct}` / `meta.enums.{enum_variant_field_ptr, construct_enum}`

## Authoritative Semantics (`docs/`)
- `docs/modules/visibility.md` & `docs/types/structs.md`: Private struct fields encapsulate safety invariants for standard-library and user abstractions (`Vec`, `Slice`, `Box`, `String`, `Arc`, `File`, `Mutex`, `Layout`, `RawBlock`). External code must never read, mutate, or construct private fields in safe code.
- `docs/types/index.md`: Struct and enum construction must verify exact field count and field types at compile time; safe code must never transmute `*T` into `*U` or construct uninitialized (`undef`) values.

## Root Cause Analysis

`library/meta/bindings.fl` exposes four low-level derivation intrinsics (`field_ptr`, `construct_struct`, `enum_variant_field_ptr`, `construct_enum`) as **100%-safe `pub` functions** (re-exported via `meta.structs` and `meta.enums`) with zero access control and unchecked generic `fields: F`:
```flurry
pub pure fn field_ptr(ptr: *S, comptime name: Symbol) -> &ptr *FieldType(S, name)
where S: Type, requires Type.predicates.has_field(S, name) {
    .field_ptr'builtin(ptr, name)
}

pub fn construct_struct(comptime S: Type, fields: F) -> S where F: Type {
    .construct_struct'builtin(S, fields)
}
```
During elaboration and IIR lowering (`compiler/fcu_iir/src/lower.rs:5783-5955`):
1. **Total module-privacy bypass (`field_ptr`, `enum_variant_field_ptr`, `construct_struct`, `construct_enum`)**: Any 100%-safe user function can obtain a mutable `*Field` to ANY private field of ANY stdlib type (`Vec.raw_addr`, `Slice.raw_addr`, `Box.raw_addr`, `String.bytes`, `File.fd`, `Mutex.state`) and overwrite it (`addr_ptr.* = 0xdeadbeefusize`), or construct `Slice<u8>` / `Box<T>` / `String` directly from arbitrary integers (`construct_struct(Slice<u8>, (0xdeadbeefusize, 100usize))`) -> **live 100%-safe `SIGSEGV` (`139`)**!
2. **Zero field-type or arity checking in `construct_struct` / `construct_enum`**: `lower.rs:5887-5906` blindly unpacks the tuple `fields: F` (any arity, any element types!) and emits `IirOp::Record(decl, items)`:
   - Passing `(tiny_u8.ref,)` into `construct_struct(PtrU64, ...)` where `PtrU64 { p: *u64 }` emits `insertvalue { ptr } undef, ptr %fld, 0` (opaque LLVM pointers match!) -> **100%-safe arbitrary `*T -> *U` pointer type-confusion transmute (`O0=42 | O2=42`)**!
   - Passing `()` (0 fields) into `construct_struct(PtrU64, ())` emits uninitialized `{ ptr } undef` -> **100%-safe `undef` pointer/resource forgery**!
   - Passing `(0xdeadbeefusize,)` into `construct_struct(PtrWrap, ...)` passes `luna check` (`CHECK=0`) and crashes LLVM verifier (`insertvalue { ptr } undef, i64 %fld, 0`).

## Formal Verification (Z3 SMT Proof)
Script: `tmp/formals/deep-audit/round-84a05d05/w68_wave8/verify_w68_soundness.py`
```text
[PASS] 0218 (meta.structs privacy & type/arity bypass): SAT witness confirmed
```

## Minimal Self-Contained Repros (100% Safe Flurry, ZERO `unsafe`)

### Repro 1: Private-Field Mutation -> `SIGSEGV` (`w68_6a_meta_field_ptr_private_pwn.fl`)
```flurry
use std.collections.Vec;

pub fn main() -> i32 {
    var v = Vec<u8>.new();
    v.push(65u8);
    -- Mutates PRIVATE `Vec.raw_addr` from user code without `unsafe`!
    let addr_ptr: *usize = meta.structs.field_ptr(v.ref, .raw_addr);
    addr_ptr.* = 0xdeadbeefusize;
    let b = v.get(0usize) match { x? => x, null => 0u8 };
    b.as(i32)
}
```

### Repro 2: Private-Field Struct Forgery -> `SIGSEGV` (`w68_6b_meta_construct_struct_private_pwn.fl`)
```flurry
use builtin.mem.Slice;

pub fn main() -> i32 {
    -- Forges `Slice<u8>` with PRIVATE fields directly from raw integers!
    let forged = meta.structs.construct_struct(Slice<u8>, (0xdeadbeefusize, 100usize));
    let b = forged.get(0usize) match { x? => x, null => 0u8 };
    b.as(i32)
}
```

### Repro 3: Arbitrary `*u8 -> *u64` Pointer Transmute & `undef` Struct Forgery (`w68_6d_meta_construct_struct_ptr_transmute.fl`)
```flurry
struct PtrU64 { p: *u64, }

pub fn main() -> i32 {
    var tiny: u8 = 0x5Au8;
    -- Transmutes `*u8` to `*u64` in 100%-safe code!
    let confused: PtrU64 = meta.structs.construct_struct(PtrU64, (tiny.ref,));
    let _v = confused.p.*;
    -- Forges uninitialized `undef` `PtrU64` with wrong arity `()`!
    let uninit_wrap: PtrU64 = meta.structs.construct_struct(PtrU64, ());
    let _ = uninit_wrap;
    42
}
```

## Exact Observed vs Expected Output
Commands run against `tmp/formals/deep-audit/luna-s1-wave18 --sysroot tmp/formals/deep-audit/library-s1-wave18`:
- **Repro 1 (`w68_6a`)**: Expected compile-time rejection (private field `.raw_addr` not accessible). Actual: **`CHECK=0 | O0=139 (SIGSEGV) | O2=139 (SIGSEGV)`**.
- **Repro 2 (`w68_6b`)**: Expected compile-time rejection (cannot construct `Slice<u8>` with private fields). Actual: **`CHECK=0 | O0=139 (SIGSEGV) | O2=139 (SIGSEGV)`**.
- **Repro 3 (`w68_6d`)**: Expected compile-time rejection (`*u8` != `*u64`, arity `0` != `1`). Actual: **`CHECK=0 | O0=42 | O2=42`**.
- **Repro 4 (`w68_6c`, `usize` -> `*i32`)**: Expected compile-time rejection. Actual: **`CHECK=0`**, then `luna build` crashes LLVM verifier (`Invalid InsertValueInst operands! insertvalue { ptr } undef, i64 %fld, 0`).

## Recommended Fix
1. **Enforce visibility at elaboration time**: `.field_ptr'builtin`, `.field_value'builtin`, `.construct_struct'builtin`, `.enum_variant_field_ptr'builtin`, and `.construct_enum'builtin` must enforce standard Flurry field/constructor visibility relative to the **calling module** (allowing access to private fields ONLY inside `S`'s own defining module/package or inside a compiler-expanded `derive` block invoked in `S`'s defining module).
2. **Enforce exact field arity & types at elaboration time**: `.construct_struct'builtin(S, fields)` and `.construct_enum'builtin(E, v, fields)` must verify at elaboration time that `S`/`E` is a struct/enum, `v < variant_count`, `fields` is a tuple whose length equals the exact field count of `S`/variant `v`, and each tuple element type matches the instantiated field type of `S`/variant `v` (and check packed-struct alignment for `.field_ptr'builtin`, see Issue `0219`).
3. Do NOT expose unchecked structural-bypass primitives in `meta.structs` / `meta.enums` as safe public APIs without these compiler-enforced invariants.
