# Issue 0183: `comptime_vm` `'bitvec` Conversion (`UnaryConvOp::TakeBits` / `BitConvert`) Rejects Negative Signed Integers (`i8`–`i128`) and Floats (`f16`/`bf16`/`f32`/`f64`)

- **Severity**: **Sev-2 (Comptime vs Runtime Semantic Divergence on Builtin `'bitvec` Conversions)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `sound/fixes@5836c08d`, `luna-s1-wave16`)
- **Affected Subsystems**:
  - `compiler/comptime_vm/src/ops_kernel.rs:656-680` (`eval_unary_conv` for `UnaryConvOp::BitConvert | UnaryConvOp::TakeBits` into `Primitive::BitVec(width)`)
  - `compiler/comptime_vm/src/vm.rs:2633-2641` & `8344` (`try_pack_val_to_bitvec`)

## Authoritative `docs/` Citations

- `docs/type/primitive-types.md` / `docs/basics/operators.md`:
  - Fixed-width signed integers (`i8`, `i16`, `i32`, `i64`, `i128`, `isize`) and IEEE-754 floats (`f16`, `bf16`, `f32`, `f64`) expose their exact `W`-bit representation via `'bitvec` (`BitVec<W>`) identically at runtime and comptime.
- `docs/compilation/fcu-architecture/03-body-ir-and-comptime.md:697`:
  - `I8/I16/I32` are stored sign-extended in `IMM_NARROW` `raw32`; converting to `BitVec<W>` must extract the low `W` two's-complement bits.

## Minimal Self-Contained Repro (`w51_1c_comptime_bitvec_conv.fl`)

```flurry
comptime const CT_I8: u8 = do { let x: i8 = -1; x'bitvec.as(u8) };
comptime const CT_I16: u16 = do { let x: i16 = -1; x'bitvec.as(u16) };
comptime const CT_I32: u32 = do { let x: i32 = -1; x'bitvec.as(u32) };
comptime const CT_I64: u64 = do { let x: i64 = -1; x'bitvec.as(u64) };
comptime const CT_I128: u128 = do { let x: i128 = -1; x'bitvec.as(u128) };
comptime const CT_F32: u32 = do { let x: f32 = 1.5; x'bitvec.as(u32) };
comptime const CT_F64: u64 = do { let x: f64 = 1.5; x'bitvec.as(u64) };

fn main() -> i32 {
    if CT_I8 == 0xFF and CT_I16 == 0xFFFF and CT_I32 == 0xFFFF_FFFF
        and CT_I64 == 0xFFFF_FFFF_FFFF_FFFF
        and CT_F32 == 0x3FC0_0000 and CT_F64 == 0x3FF8_0000_0000_0000
    {
        return 42;
    }
    return 1;
}
```

## Exact Expected vs Actual Output

- **Expected**: `luna check` EXIT 0; `O0=42 | O2=42` (matching runtime `(-1: i8)'bitvec.as(u8) == 0xFF`, etc., which already pass at runtime!).
- **Actual**: `luna check` fails with 7 `E2503` comptime evaluation errors:
  ```text
  [E2503] Error: const evaluation failed for `CT_I8`: bitvec error: bit-vector representation contains missing or excess bits
  [E2503] Error: const evaluation failed for `CT_I16`: bitvec error: bit-vector representation contains missing or excess bits
  [E2503] Error: const evaluation failed for `CT_I32`: bitvec error: bit-vector representation contains missing or excess bits
  [E2503] Error: const evaluation failed for `CT_I64`: bitvec error: bit-vector representation contains missing or excess bits
  [E2503] Error: const evaluation failed for `CT_I128`: bitvec error: bit-vector representation contains missing or excess bits
  [E2503] Error: const evaluation failed for `CT_F32`: type mismatch (expected BitVec/integer/bool): BitConvert to BitVec<32> from ValFloat32(1069547520)
  [E2503] Error: const evaluation failed for `CT_F64`: type mismatch (expected BitVec/integer/bool): BitConvert to BitVec<64> from ValFloat64(4609434218613702656)
  ```

## Root Cause Analysis

In `compiler/comptime_vm/src/ops_kernel.rs:656-680`:
1. `TermData::ValInt(_)` converts via `int.to_bitvec(width as usize, b)` — `comptime_runtime::Integer::to_bitvec` requires a non-negative `Integer` fitting in `width` bits (rejecting negative two's-complement values like `-1` with `missing or excess bits`), instead of masking the two's-complement bit pattern modulo `2^width` (via `MachineInteger` / two's-complement low `width` bits)!
2. `TermData::ValFloat16(bits)`, `TermData::ValBFloat16(bits)`, `TermData::ValFloat32(bits)`, and `TermData::ValFloat64(bits)` are completely missing from the `match pool.view(operand)` arms at `ops_kernel.rs:657-680`, falling into the `other => Err(VmError::TypeMismatch ...)` catch-all!

## Recommended Fix

In `compiler/comptime_vm/src/ops_kernel.rs:656-680` (and check `vm.rs::try_pack_val_to_bitvec` for consistency):
1. For `TermData::ValInt(_)` into `BitVec(width)`: extract the `width`-bit two's-complement bit pattern (for negative integers: `2^width + int`, masked to `width` bits) so `(-1: i8)'bitvec == 0xFF`, `(-128: i8)'bitvec == 0x80`, ..., `(-1: i128)'bitvec == 0xFFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF_FFFF`.
2. Add arms for `ValFloat16(b)` (`width == 16`), `ValBFloat16(b)` (`width == 16`), `ValFloat32(b)` (`width == 32`), and `ValFloat64(b)` (`width == 64`), constructing the exact IEEE-754 bit vector via `BitVec::from_words(width, ...)`.
