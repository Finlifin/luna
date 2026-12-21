# Issue 0065: `fcu_iir` `c_abi::classify_physical_aggregate` Misclassifies `> 32`-Element Arrays and `> 16`-Byte Vector Aggregates as `CAbiClass::Direct` Instead of `Indirect`

- **Severity**: High (C ABI Miscompilation Across SysV AMD64, AAPCS64, Win64, and 32-bit Targets)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (`dev@84a05d05`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/c_abi.rs` (`flatten_physical_type` L294-330, `classify_physical_aggregate` L388-401)
- **Authoritative `docs/` Citations**:
  - System V AMD64 ABI §3.2.3 (aggregates `> 16` bytes are classified `MEMORY` and passed via `byval` / returned via `sret`)
  - ARM64 AAPCS64 §5.4.2 B.3 (non-HFA composites `> 16` bytes are passed via caller-allocated hidden GP pointer and returned via `x8` `sret`)
  - Microsoft x64 ABI (aggregates `> 8` bytes are passed via hidden GP pointer and returned via hidden `rcx` `sret`)
  - Commit `6b14e358` (`SND-06-02`: target-aware C ABI aggregate classification)

---

## Summary

In `compiler/fcu_iir/src/c_abi.rs`, `flatten_physical_type` intentionally caps leaf flattening for large arrays (`*len <= 32`, L298) and large SIMD vectors (`total <= 16`, L319):

```rust
// c_abi.rs:294-306
PhysicalLlvmType::Array { elem, len } => {
    let (elem_sz, elem_al) = physical_type_size_align(elem, ptr_bits);
    let elem_stride = align_up(elem_sz, elem_al);
    let mut unaligned = false;
    if *len <= 32 {
        for i in 0..*len {
            let (_, _, u) =
                flatten_physical_type(elem, base_offset + i * elem_stride, ptr_bits, out);
            unaligned |= u;
        }
    }
    (elem_stride * len, elem_al.max(1), unaligned)
}

// c_abi.rs:319-329
if total <= 16 {
    let n8 = total.div_ceil(8);
    for i in 0..n8 {
        out.push(LeafAtom { ... });
    }
}
(size, align, base_offset % align != 0)
```

Immediately afterwards, `classify_physical_aggregate` (`c_abi.rs:398-400`) checks:

```rust
if total_size == 0 || leaves.is_empty() {
    return CAbiClass::Direct;
}
```

Because `leaves` is **empty** whenever an aggregate consists solely of:
- an `Array` with `len > 32` (e.g., `struct Buf64 { uint8_t data[64]; }`, `total_size = 64`), OR
- a `Vector` with `total > 16` bytes (e.g., 32-byte AVX `<4 x double>` or 64-byte AVX-512 `<64 x i8>`, `total_size = 32` / `64`),

`classify_physical_aggregate` **short-circuits to `CAbiClass::Direct` instead of `CAbiClass::Indirect`!**

Even worse, if a struct contains an `Array<u8, 64>` followed by a trailing `u8` (total size `65`), `leaves` contains ONLY the trailing `u8` (`leaves.len() == 1`, `total_size = 65`), and on a struct `{ a: Array<u8, 33> }` with size 33 bytes (`> 16` on SysV/AAPCS64, `> 8` on Win64), `leaves.is_empty()` returns **`CAbiClass::Direct`** across **all 4 C ABI targets** (`SysVAmd64`, `Aapcs64`, `Win64`, `Generic32`)!

Meanwhile, GCC/Clang on System V AMD64 (`cc -S -O2` on `struct Buf64 { uint8_t data[64]; }; struct Buf64 pass_and_ret_buf64(struct Buf64 b);`) strictly passes `b` on the stack (`byval`, `8(%rsp)`) and returns via hidden `sret` pointer in `%rdi` (`movq %rdi, %rax; movups %xmm0, (%rdi)`). Passing/returning `{ [64 x i8] }` directly in LLVM IR violates C ABI register/stack layout and corrupts memory at FFI boundaries.

*(Note: Currently `fcu_iir/src/verify.rs` rejects `Array<u8, 64>` and `SimdStorage<f64, 4>` in C ABI signatures as non-C-ABI normal-form aggregates, so this latent miscompilation in `c_abi::classify_physical_aggregate` triggers directly via unit/API calls and will immediately miscompile any C struct containing fixed arrays `len > 32` or vectors `> 16B` as soon as C fixed-array / SIMD FFI types are lowered through `PhysicalLlvmType::{Array, Vector}`.)*

---

## Formal Counterexample (Z3 4.16.0)

Script: [`tmp/formals/deep-audit/round-84a05d05/verify_dr0008_and_w2.py`](../tmp/formals/deep-audit/round-84a05d05/verify_dr0008_and_w2.py)

```text
[Issue 0065: C ABI >32-elem array misclassified Direct] sat [leaves_len = 0, total_size = 64, arr_len = 64]
```

And direct unit repro against `classify_physical_aggregate`:

```rust
let buf64 = PhysicalLlvmType::Struct {
    fields: vec![PhysicalLlvmType::Array {
        elem: Box::new(PhysicalLlvmType::Int(8)),
        len: 64,
    }],
    packed: false,
};
// Expected: CAbiClass::Indirect { size: 64, align: 1, byval: true } on SysVAmd64
// Actual:   CAbiClass::Direct  <-- BUG! (`total_size == 64`, `leaves.is_empty() == true`)
```

---

## Root Cause Analysis & Recommended Fix

1. In `compiler/fcu_iir/src/c_abi.rs:398-400`:
   - Only return `CAbiClass::Direct` when `total_size == 0`!
   - When `total_size > 0 && leaves.is_empty()` (e.g. a non-empty aggregate whose leaves were truncated by the `len > 32` array cap or `total > 16` vector cap, or a padding-only struct), fall through to the target's `total_size > 16` / `> 8` / `Indirect` classification (or explicitly return `CAbiClass::Indirect { size: total_size, align: total_align.max(1), byval: matches!(target, CAbiTarget::SysVAmd64 | CAbiTarget::Generic32) }` whenever flattening was truncated).
2. In `flatten_physical_type`:
   - Track a `truncated: bool` flag (set when `*len > 32` or `Vector` `total > 16`) so that a struct containing BOTH a `> 32`-element array AND a small scalar field never misclassifies `leaves.len() == 1` or skips the `unaligned` check for the array elements (check `base_offset % elem_al != 0` even when `*len > 32`!).
3. Add unit tests in `compiler/fcu_iir/src/c_abi.rs` covering `Struct { [64 x i8] }` and `Struct { <4 x f64> }` across `SysVAmd64`, `Aapcs64`, `Win64`, and `Generic32`.
