# Issue 0207: 32-bit x86 (`--build-target x86 linux 32`) `i64`/`u64`/`f64` Alignment Hardcoded to 8 vs LLVM `i686` 4-Byte ABI Alignment

- **Severity**: Sev-0 (Total struct layout, field offset, array stride, and C ABI mismatch between Flurry layout engine and LLVM codegen on 32-bit x86 targets)
- **Status**: Resolved — `semantic_pool::TargetData` now carries target-aware `i64_align`/`f64_align`/`i128_align` (`for_arch_os`/`for_triple`, giving 4-byte `i64`/`u64`/`f64` alignment on System V i386 `i686-*-linux-*`), wired across `semantic_pool/src/layout.rs`, `comptime_vm/src/world.rs`, `fcu_iir/src/{lower.rs,llvm_emit.rs,c_abi.rs}`, and `luna/src/host/tools.rs`, with unit and `i686-unknown-linux-gnu` LLVM IR parity regression tests.
- **Affected Subsystem**:
  - `compiler/semantic_pool/src/layout.rs:868-874` (`Primitive::I64 | Primitive::U64 | Primitive::F64` hardcoded to `align: 8`, `I128 | U128` hardcoded to `align: 16`)
  - `compiler/fcu_iir/src/llvm_emit.rs` (emits LLVM `{ i8, i64 }` / `{ i8, double }` structs under `i686-unknown-linux-gnu` datalayout `f64:32:64`, default `i64:32:64`)

## Authoritative Contract

- `docs/type/layout.md` / `docs/compilation/abi-and-layout.md`: `Type.size_of(T)`, `Type.align_of(T)`, `Layout.of(T)`, and field offsets MUST exactly match the backend LLVM layout and target C ABI (`--build-target x86 linux 32` -> `i686-unknown-linux-gnu`, System V i386 ABI).
- Any divergence between `Layout.of(T)` and LLVM `getelementptr` / `alloca` size causes immediate out-of-bounds memory access in `Vec<T>`, `Box<T>`, `Slice<T>`, `Array<T, N>`, and C FFI structs.

## Minimal Self-Contained Repro

File: `tmp/formals/deep-audit/round-84a05d05/w64_wave4/w64_4b_target32_align64.fl`

```flurry
struct Pair64 {
    tag: u8,
    val: u64,
}

struct PairF64 {
    tag: u8,
    val: f64,
}

const SZ_U64_STRUCT: usize = Type.size_of(Pair64);
const AL_U64_STRUCT: usize = Type.align_of(Pair64);
const AL_U64: usize = Type.align_of(u64);
const SZ_F64_STRUCT: usize = Type.size_of(PairF64);
const AL_F64_STRUCT: usize = Type.align_of(PairF64);
const AL_F64: usize = Type.align_of(f64);

pub fn get_field_ptr_diff(p: *Pair64) -> usize {
    let base = unsafe { builtin.mem.ptr_addr(p) };
    let fptr = unsafe { builtin.mem.ptr_addr(p.val) };
    fptr - base
}

pub fn get_f64_ptr_diff(p: *PairF64) -> usize {
    let base = unsafe { builtin.mem.ptr_addr(p) };
    let fptr = unsafe { builtin.mem.ptr_addr(p.val) };
    fptr - base
}

pub fn main() -> i32 {
    var x = Pair64 { tag: 1u8, val: 2u64 };
    var y = PairF64 { tag: 1u8, val: 2.0f64 };
    let d1 = get_field_ptr_diff(x.ref);
    let d2 = get_f64_ptr_diff(y.ref);
    (SZ_U64_STRUCT * 10000usize + AL_U64_STRUCT * 1000usize + AL_U64 * 100usize + SZ_F64_STRUCT * 10usize + AL_F64_STRUCT + AL_F64 + d1 + d2).as(i32)
}
```

## Exact Expected vs Actual Output

Commands:
```bash
LUNA=tmp/formals/deep-audit/luna-s1-wave18
SYS=tmp/formals/deep-audit/library-s1-wave18
$LUNA dump tmp/formals/deep-audit/round-84a05d05/w64_wave4/w64_4b_target32_align64.fl --sysroot $SYS --build-target x86 linux 32 --emit llvm
$LUNA dump tmp/formals/deep-audit/round-84a05d05/w64_wave4/w64_4b_target32_align64.fl --sysroot $SYS --build-target x86 linux 32 --emit asm
```

- **Actual LLVM IR emitted by `luna`**:
  ```llvm
  target datalayout = "e-m:e-p:32:32-p270:32:32-p271:32:32-p272:64:64-i128:128-f64:32:64-f80:32-n8:16:32-S128"
  target triple = "i686-unknown-linux-gnu"
  ...
  %ptr_fld = getelementptr inbounds nuw { i8, double }, ptr %load_01, i32 0, i32 1
  %ptr_fld = getelementptr inbounds nuw { i8, i64 }, ptr %load_01, i32 0, i32 1
  ...
  %local_1 = alloca { i8, double }, align 8
  %local_0 = alloca { i8, i64 }, align 8
  %ibin = add i32 168976, %load_2
  ```
  Decoding the constant `168976` baked by Flurry's layout engine:
  - `SZ_U64_STRUCT = 16`, `AL_U64_STRUCT = 8`, `AL_U64 = 8`
  - `SZ_F64_STRUCT = 16`, `AL_F64_STRUCT = 8`, `AL_F64 = 8`
- **Actual i686 assembly emitted by LLVM**:
  ```asm
  _FL3FP23_w64_4b_target32_align64N18_get_field_ptr_diffG0_...:
      movl    12(%esp), %ecx
      addl    $4, %ecx          # Actual LLVM offset of Pair64.val (u64) = 4 (sizeof = 12)!
  _FL3FP23_w64_4b_target32_align64N16_get_f64_ptr_diffG0_...:
      movl    12(%esp), %ecx
      addl    $4, %ecx          # Actual LLVM offset of PairF64.val (f64) = 4 (sizeof = 12)!
  ```

- **Impact**:
  - `Type.size_of(Pair64)` / `Layout.of(Pair64)` reports **16 bytes** (align 8), while LLVM lays out `{ i8, i64 }` as **12 bytes** (align 4, field offset 4). Same for `PairF64` (`{ i8, double }`).
  - `Vec<Pair64>` / `Slice<Pair64>` / `builtin.mem.copy_bytes` steps by `16` bytes while LLVM `getelementptr` steps by `12` bytes, causing heap/stack buffer over-reads/overwrites and corrupting every C FFI struct containing `i64`/`u64`/`f64` on 32-bit x86 Linux.

## Root Cause Analysis

`compiler/semantic_pool/src/layout.rs:868-870` hardcodes target-independent alignment for 64-bit scalars:
```rust
TermData::Primitive(Primitive::I64 | Primitive::U64 | Primitive::F64) => {
    Ok(no_niche(TypeLayout { size: 8, align: 8 }))
}
```
It only consults `pointer_layout(world, ty)` for `isize`/`usize`/pointers, ignoring target ABI alignment for `i64`/`u64`/`f64` (which is 4 bytes on `i686-unknown-linux-gnu` / System V i386 ABI, and similarly target-dependent for `i128`/`u128` on 32-bit targets).

## Z3 Formal Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w64_wave4/verify_w64_soundness.py`: `flurry=(off=8, sz=16)` vs `llvm=(off=4, sz=12)` diverges for all `n >= 1`.

## Recommended Fix

Make primitive scalar alignment in `LayoutWorld` / `compiler/semantic_pool/src/layout.rs` target-data-layout aware (expose `align_i64`, `align_f64`, `align_i128` on `LayoutWorld` derived directly from the active target triple / LLVM DataLayout, e.g., `4` for `i64`/`u64`/`f64` on `i686-*-linux-*` and `i686-*-freebsd*`), and assert parity against LLVM `DataLayout` in cross-target layout tests.
