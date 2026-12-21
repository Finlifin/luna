# Issue 0215: `BitVec` Backend Miscompiles Wide (>64-bit) & Zero-Width Writes, `BitVec<0>` Concat, and Crashes on Struct-Field `BitAssign`

- **Severity**: Sev-0 (3 distinct 100%-safe silent miscompilations at **both `-O0` and `-O2`** + LLVM verifier crash on valid struct-field `BitAssign`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `153c9f95`, `234baff0`. Originally: Open on `dev@ba924ba9` (`luna-s1-wave18`)
- **Affected Subsystem**:
  - `compiler/luna/src/host/llvm_capi_builder.rs`:
    - lines 4946–4947 (`build_bit_update`: `mask_raw: u64` truncates masks for `width > 64` to `u64::MAX`)
    - line 4935 (`build_bit_update`: `width.max(1)` turns zero-width `BitVec<0>` updates into 1-bit writes!)
    - lines 4903–4915 (`build_bit_concat`: reads LLVM type width of `BitVec<0>` which is `i1` (width 1) instead of logical width `0`, shifting `lhs` left by 1 bit)
  - `compiler/fcu_iir/src/llvm_emit.rs`:
    - lines 8229–8249 (`IirInstView::BitAssign` completely ignores `fields: SmallVec<[PlaceField; 2]>` and `storage_type: TypeRef`)
    - lines 8250–8312 (`IirInstView::BitUpdate` and `IirInstView::BitWritePtr` likewise ignore `fields`/`storage_type`, discard dynamic `Index`/`Window` offsets hardcoding `start = 0`, and `BitWritePtr` loads `val_ty` instead of the pointee type)

## Authoritative Semantics (`docs/`)
- `docs/types/bitvec.md`:
  - `BitVec<N>` supports arbitrary bit widths `N >= 0`, including `N = 0` and `N > 64` (e.g., `BitVec<128>`).
  - Slice assignment `bv[lo..hi] = rhs` updates exactly bits `lo..hi` (`hi - lo` bits) and leaves all other bits unchanged; when `lo == hi` (`width == 0`), it is a no-op.
  - Concatenation `a ++ b` of `BitVec<M>` and `BitVec<N>` produces `BitVec<M + N>`; when `N == 0`, `a ++ b == a` identically.
  - Place-projected bit assignment (`s.bits[lo..hi] = rhs`) updates only the projected `BitVec` field inside struct/tuple `s`.

## Root Cause Analysis

1. **Wide slice update (`width > 64`) silently drops upper bits (`llvm_capi_builder.rs:4946-4947`)**:
   ```rust
   let mask_raw: u64 = if w >= 64 { u64::MAX } else { (1u64 << w) - 1 };
   let mask_lo = (sym.const_int)(base_ty, mask_raw as c_ulonglong, 0);
   ```
   When updating `> 64` bits of a wide `BitVec` (e.g., `bv[0..80] = hi80` on `BitVec<128>`), `mask_lo` is constructed as `0x0000_0000_0000_0000_FFFF_FFFF_FFFF_FFFF` (`u64::MAX` zero-extended to `i128`) instead of `(1 << 80) - 1`. Bits `64..80` of `new_bits` are masked off (silently lost), and old bits `64..80` of `base` are never cleared!

2. **Zero-width slice update (`width == 0`) silently corrupts bit `start` (`llvm_capi_builder.rs:4935`)**:
   ```rust
   let w = width.max(1).min(base_w);
   ```
   For `bv[4..4] = empty` (`BitVec<0>`), `width == 0` is clamped to `w = 1`, constructing a 1-bit mask at bit `4` and overwriting bit `4` with the dummy `i1` bit (turning `0xFF` into `0xEF`)!

3. **`BitVec<N> ++ BitVec<0>` silently shifts `lhs` left by 1 bit (`llvm_capi_builder.rs:4903-4915`)**:
   `BitVec<0>` lowers to LLVM `i1` (1 bit) because LLVM has no `i0` integer type. `build_bit_concat` inspects `LLVMGetIntTypeWidth(type_of(r))` directly (getting `wr = 1` instead of logical width `0`), shifts `lhs` left by `1`, and ORs in the dummy `i1`, so `0x5A ++ empty` silently evaluates to `0xB4`!

4. **`BitAssign` / `BitUpdate` ignore `fields` projection (`llvm_emit.rs:8229-8281`)**:
   ```rust
   IirInstView::BitAssign { root, start, end, value, .. } => {
       let slot = ctx.local_slots[root.index()];
       let root_ty = self.lower_type(ctx.unit.locals[root.index()].ty.core);
       let base = self.sink.build_load(root_ty, slot, "bit_base");
       let updated = self.sink.build_bit_update(base, start, end.saturating_sub(start), new_bits, "bit_upd");
   ```
   `IirInstView::BitAssign` and `IirInstView::BitUpdate` carry `fields: SmallVec<[PlaceField; 2]>` and `storage_type: TypeRef`, yet `llvm_emit.rs` discards them with `..` and applies `build_bit_update` directly to the enclosing struct `root_ty` (`{ i64, i32, i64 }`), crashing the LLVM module verifier on valid 100%-safe code (`r.bits[4..8] = nib`). (Similarly, `BitUpdate` and `BitWritePtr` at lines 8265–8310 discard dynamic `Index`/`Window` operands and hardcode `start = 0`, and `BitWritePtr` loads `val_ty` instead of the pointee's bitvec type.)

## Formal Verification (Z3 SMT Proof)
Script: `tmp/formals/deep-audit/round-84a05d05/w67_wave7/verify_w67_soundness.py`
```text
[PASS] BitVec<128> w=80 mask truncation: SAT witness new_bits=0xffff0000000000000000, base=0x0
[PASS] BitVec width=0 write corruption: SAT witness base=0x10 (bit 4 cleared!)
[PASS] BitVec<8> ++ BitVec<0> shift bug: SAT witness lhs=0x4a -> buggy=0x94
```

## Minimal Self-Contained Repros (100% Safe Flurry)

### Repro 1: Wide (>64-bit) & Zero-Width `BitVec` Writes (`w67_2e_bv128_wide_and_zero_miscompile.fl`)
```flurry
^attrs.compilation.inline_never
fn update_80_bits(x: u128) -> u128 {
    var bv: BitVec<128> = x'bitvec;
    let hi80: BitVec<80> = 0x1234_5678_9ABC_DEF0_1122u128'bitvec[0..80];
    bv[0..80] = hi80;
    bv.as(u128)
}

^attrs.compilation.inline_never
fn update_zero_bits(x: u32) -> u32 {
    var bv: BitVec<32> = x'bitvec;
    let empty: BitVec<0> = 0u32'bitvec[0..0];
    bv[4..4] = empty;
    bv.as(u32)
}

pub fn main() -> i32 {
    let r1 = update_80_bits(0u128);
    let r2 = update_zero_bits(0xFFu32);
    var errs: i32 = 0;
    if r1 != 0x1234_5678_9ABC_DEF0_1122u128 { errs = errs + 1; }
    if r2 != 0xFFu32 { errs = errs + 2; }
    errs
}
```

### Repro 2: `BitVec<8> ++ BitVec<0>` Shift Miscompilation (`w67_2f_bv0_concat.fl`)
```flurry
^attrs.compilation.inline_never
fn concat_zero_right(x: u8) -> u8 {
    let empty: BitVec<0> = 0u8'bitvec[0..0];
    let byte: BitVec<8> = x'bitvec;
    let res: BitVec<8> = byte ++ empty;
    res.as(u8)
}

pub fn main() -> i32 {
    if concat_zero_right(0x5Au8) == 0x5Au8 { 0 } else { 2 }
}
```

### Repro 3: Struct-Field `BitAssign` LLVM Verifier Crash (`w67_2c_bitassign_struct_field.fl`)
```flurry
struct Reg {
    tag: u64,
    bits: BitVec<32>,
    tail: u64,
}

pub fn main() -> i32 {
    var r = Reg { tag: 1u64, bits: 0x12345600u32'bitvec, tail: 2u64 };
    let nib: BitVec<4> = 0xAu8'bitvec[0..4];
    r.bits[4..8] = nib;
    if r.bits.as(u32) == 0x123456A0u32 { 0 } else { 1 }
}
```

## Exact Observed vs Expected Output
Commands run against `tmp/formals/deep-audit/luna-s1-wave18 --sysroot tmp/formals/deep-audit/library-s1-wave18`:
- **Repro 1 (`w67_2e`)**: Expected `0`; Actual: **`CHECK=0 | O0=3 | O2=3`** (both `update_80_bits` and `update_zero_bits` miscompile at both `-O0` and `-O2`).
- **Repro 2 (`w67_2f`)**: Expected `0`; Actual: **`CHECK=0 | O0=2 | O2=2`** (`0x5A ++ BitVec<0>` returns `0xB4`).
- **Repro 3 (`w67_2c`)**: Expected `0`; Actual: **`CHECK=0`**, then **`luna build` crashes** at both `-O0` and `-O2`:
  ```text
  LLVM module verification failed (pre-opt): ZExt only produces an integer
    %bu_zext = zext i4 %load_1 to { i64, i32, i64 }
  Both operands to a binary operator are not of the same type!
    %bu_clr = and { i64, i32, i64 } %bit_base, i5 15
  ```

## Recommended Fix
1. In `llvm_capi_builder.rs::build_bit_update`:
   - If `width == 0`, return `base` immediately (no-op).
   - For arbitrary `w` (`1 <= w <= base_w`, including `w > 64`): construct `mask_lo` in `base_ty` using `all_ones` shifted right (`lshr(-1, base_w - w)`) or multi-word `LLVMConstIntOfArbitraryPrecision` instead of a `u64` literal.
2. In `llvm_emit.rs` / `llvm_capi_builder.rs` (`BitConcat`): pass the logical bit-widths `(wl, wr)` from the IIR `BitVec(M)` / `BitVec(N)` types! If `wr == 0`, return `lhs`; if `wl == 0`, return `rhs`.
3. In `llvm_emit.rs` (`BitAssign` & `BitUpdate`): compute the projected field pointer via `fields` GEP (just like `AssignPlace`), load/store `self.lower_type(storage_type.core)` at that field pointer, and emit dynamic shift/mask + bounds checks for `IirBitSelection::Index` / `Window` (and use the pointee type in `BitWritePtr`).
