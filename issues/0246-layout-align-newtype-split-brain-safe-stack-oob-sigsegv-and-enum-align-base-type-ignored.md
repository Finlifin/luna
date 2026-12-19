# Issue 0246 · Split-brain layout on `^attrs.layout.align(N) newtype` causes 100%-safe stack buffer overflow, pointer forgery `SIGSEGV` (`O0=139 | O2=80`), and adjacent local corruption (`O0=2`); `^attrs.layout.align(N)` and `base_type(T)` silently ignored on `enum`

- **Severity**: **Sev-0** (100%-safe arbitrary stack/heap out-of-bounds read & write, pointer forgery `SIGSEGV`, and adjacent stack-frame corruption with zero `unsafe`; plus silent ABI/layout corruption on `enum` with `^attrs.layout.align(N)` or `^attrs.layout.base_type(T)`)
- **Status**: Partial (`align(N)` resolved; `base_type(T)` on non-pattern tagged enums handed off to `fcu_elab`) — Defect A (`^attrs.layout.align(N) newtype` split-brain OOB/SIGSEGV) and Defect B `^attrs.layout.align(N)` on all `enum` layouts (`TaggedUnion`, `UnitTag`, `PatternEnum`, `SingleVariantPayload`, `ZeroSized`) are fixed across `semantic_pool/src/layout.rs`, `fcu_iir/src/{llvm_emit.rs,match_dag_emit.rs,c_abi.rs}` with O0/O2 E2E tests; `^attrs.layout.base_type(T)` on non-pattern data-carrying enums (scoped to pattern/discrete-tag enums per `docs/comptime/official-attribute-keys.md:24`) remains to be diagnosed or propagated in `compiler/fcu_elab/src/nominals.rs`.
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/llvm_emit.rs:1351-1365` (`DeclKind::Newtype` ignores `hdr.align_override`)
  - `compiler/semantic_pool/src/layout.rs:1196-1205` (`NominalLayoutIds::Newtype` honors `decl_align` -> split-brain vs `llvm_emit.rs`!)
  - `compiler/semantic_pool/src/layout.rs:1206-1280` & `compiler/fcu_iir/src/llvm_emit.rs:1366-1413` (`DeclKind::Enum` ignores `hdr.align_override` and ignores `^attrs.layout.base_type(T)` on data-carrying enums)

## Authoritative `docs/` Citations

- `docs/comptime/official-attribute-keys.md` & `docs/memory-layout/` & `library/attrs/layout/`:
  - `^attrs.layout.align(N)` raises the minimum alignment (and therefore stride) of any nominal type (`struct`, `union`, `newtype`, `enum`) to `N` bytes, and `Type.size_of(T)`, `Type.align_of(T)`, `builtin.mem.stride_of(T)`, and LLVM's physical representation MUST agree identically — otherwise every `Array`, `Slice`, `Vec`, and FFI boundary breaks memory safety.
  - `^attrs.layout.base_type(T)` on an `enum` specifies the underlying discriminant storage type `T` (e.g., `u64`), including for tagged data-carrying enums.

## Root Cause Analysis

### Defect A — Sev-0 Split-Brain Layout on `^attrs.layout.align(N) newtype` (100%-Safe Stack OOB & `SIGSEGV`)

1. **Reflection & `builtin.mem.stride_of` HONOR `align_override` on `newtype`**:
   In `compiler/semantic_pool/src/layout.rs:1196-1205`:
   ```rust
   NominalLayoutIds::Newtype(repr) => {
       let mut out = layout_with_niche_at(world, repr, depth + 1, visiting, fuel)?;
       if let Some(explicit) = decl_align
           && explicit > out.layout.align
       {
           out.layout.align = explicit;
           out.layout.size = align_up(out.layout.size, explicit)?;
       }
       Ok(out)
   }
   ```
   For `^attrs.layout.align(64) newtype AlignedPtrNt64 = *u64;`, `Type.size_of == 64`, `Type.align_of == 64`, and `builtin.mem.stride_of == 64`. For `^attrs.layout.align(32) newtype AlignedByte32 = u8;`, `Type.size_of == 32`, `Type.align_of == 32`, and `stride_of == 32`.

2. **LLVM emission IGNORES `hdr.align_override` on `DeclKind::Newtype`**:
   In `compiler/fcu_iir/src/llvm_emit.rs:1351-1365`:
   ```rust
   DeclKind::Newtype => {
       let words = fcu.pool.extra_slice(hdr.fields);
       if let Some(w) = words.chunks_exact(2).next() {
           return lower_term_with_subst(fcu, TermId(w[1]), &resolved_args, depth + 1);
       }
       ...
   }
   ```
   Unlike `DeclKind::Struct` (lines 1320–1328) and `DeclKind::Union` (line 1337), `DeclKind::Newtype` never appends `PhysicalLlvmType::Alignment(hdr.align_override)`! Thus LLVM lowers:
   - `[AlignedPtrNt64; 2]` to `[2 x ptr], align 8` (**16 bytes total, stride 8**), while `Slice.index` / `Array.index` uses `stride_of(AlignedPtrNt64) == 64`!
   - `[AlignedByte32; 2]` to `[2 x i8], align 1` (**2 bytes total, stride 1**), while `Slice.index` / `Array.index` uses `stride_of(AlignedByte32) == 32`!

3. **Result**: Every safe `arr[1]` or `arr.as_slice()[1]` passes the runtime bounds check (`1 < 2`) and reads or writes **`(align_override - inner_size)` bytes PAST THE END of the stack array** — forging arbitrary pointers from adjacent stack locals (`SIGSEGV` at `-O0`, garbage at `-O2`) and overwriting adjacent stack variables with zero `unsafe`!

### Defect B — `^attrs.layout.align(N)` and `^attrs.layout.base_type(T)` Silently Ignored on `enum`

- In `compiler/semantic_pool/src/layout.rs:1206+` and `compiler/fcu_iir/src/llvm_emit.rs:1366-1413`: `DeclKind::Enum` never applies `decl_align` / `hdr.align_override`. `^attrs.layout.align(32) enum AlignedEnum { a(u8), b(u16) }` lowers to `[2 x { i8, [1 x i16] }], align 8` (stride `4`, `align_of == 2`), and `^attrs.layout.align(64) enum AlignedPtrEnum64` lowers to `[2 x { i8, [1 x i64] }], align 8` (stride `16`, `align_of == 8`).
- `^attrs.layout.base_type(u64) enum WideTagged { a(u8), b(u16) }` is silently ignored whenever any variant carries payload (`fcu.pattern_enums` is not populated for tagged data enums), lowering to `{ i8, [1 x i16] }` (stride `4`) instead of an 8-byte `u64` discriminant tag (stride `16`).

*(Distinct from `issues/0131` [explicit discriminants on unit/BitVec enums] and `issues/0198` [field-level `align` on struct fields].)*

## Minimal Self-Contained Repros

### Repro 1 — 100%-Safe Stack OOB Read & Pointer Forgery `SIGSEGV` (`O0=139 | O2=80`, expected `42`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w76_wave16/w76_13g_newtype_align_safe_stack_oob_sigsegv.fl`:

```flurry
^attrs.layout.align(64)
newtype AlignedPtrNt64 = *u64;

impl Clone for AlignedPtrNt64 {
    fn clone(*self) -> Self {
        let p: *u64 = self.*.as(*u64);
        return p.as(AlignedPtrNt64);
    }
}
impl Copy for AlignedPtrNt64 {}

^attrs.compilation.inline_never
fn trigger_oob(p: *u64) -> u64 {
    let poison1 = [
        0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64,
    ];
    let nt_arr = [p.as(AlignedPtrNt64), p.as(AlignedPtrNt64)];
    let poison2 = [
        0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64,
    ];
    let s = nt_arr.as_slice();
    -- Safe index `s[1]` advances by stride_of == 64 on a 16-byte `[2 x ptr]` stack array!
    let oob_ptr: *u64 = s[1].*.as(*u64);
    return oob_ptr.* + poison1[0].* - poison2[0].*;
}

fn main() -> i32 {
    var x: u64 = 42u64;
    return trigger_oob(x.ref).as(i32);
}
```

### Repro 2 — 100%-Safe Stack Buffer Overwrite Corrupting Adjacent Local (`O0=2 | O2=0`, expected `0`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w76_wave16/w76_13h_newtype_align_safe_stack_overwrite.fl`:

```flurry
^attrs.layout.align(32)
newtype AlignedByte32 = u8;

impl Clone for AlignedByte32 {
    fn clone(*self) -> Self {
        return self.*.as(u8).as(AlignedByte32);
    }
}
impl Copy for AlignedByte32 {}

^attrs.compilation.inline_never
fn trigger_stack_corruption() -> i32 {
    var guard1: u64 = 0x1111111111111111u64;
    var guard2: u64 = 0x2222222222222222u64;
    var nt_arr = [1u8.as(AlignedByte32), 2u8.as(AlignedByte32)];
    var guard3: u64 = 0x3333333333333333u64;
    var guard4: u64 = 0x4444444444444444u64;
    var guard5: u64 = 0x5555555555555555u64;
    var guard6: u64 = 0x6666666666666666u64;
    var s = nt_arr.as_slice();
    s[1].* = 0xFFu8.as(AlignedByte32); -- writes 30 bytes PAST end of `[2 x i8]`!
    let raw_1: u8 = nt_arr[1].*.as(u8);
    let intact = guard1 == 0x1111111111111111u64
        and guard2 == 0x2222222222222222u64
        and guard3 == 0x3333333333333333u64
        and guard4 == 0x4444444444444444u64
        and guard5 == 0x5555555555555555u64
        and guard6 == 0x6666666666666666u64;
    var code: i32 = 0;
    if raw_1 == 2u8 { code = code + 1; }
    if not intact { code = code + 2; }
    return code;
}

fn main() -> i32 {
    return trigger_stack_corruption();
}
```

### Repro 3 — Exact Reflection vs LLVM Layout Audit (`w76_13f_exact_strides.fl`)
Observed directly via `luna dump --emit llvm`:
- `^attrs.layout.align(32) newtype AlignedNt = u8`: `stride_of = 32`, `align_of = 32`, LLVM = `[2 x i8], align 1` (stride `1` — **32x mismatch!**)
- `^attrs.layout.align(32) enum AlignedEnum`: `stride_of = 4`, `align_of = 2`, LLVM = `[2 x { i8, [1 x i16] }], align 8` (align `32` ignored!)
- `^attrs.layout.align(64) enum AlignedPtrEnum64`: `stride_of = 16`, `align_of = 8`, LLVM = `[2 x { i8, [1 x i64] }], align 8` (align `64` ignored!)
- `^attrs.layout.base_type(u64) enum WideTagged`: `stride_of = 4`, LLVM = `[2 x { i8, [1 x i16] }], align 8` (`base_type(u64)` ignored!)

## Exact Expected vs Actual Output

| Repro | `check` | Expected | Actual `-O0` | Actual `-O2` |
|---|---:|---:|---:|---:|
| `w76_13g_newtype_align_safe_stack_oob_sigsegv.fl` | `0` | `42` | **`139` (`SIGSEGV`)** | **`80` (OOB stack garbage)** |
| `w76_13h_newtype_align_safe_stack_overwrite.fl` | `0` | `0` (all guards intact) | **`2` (adjacent stack guard smashed!)** | `0` |

## Formal Z3 Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w76_wave16/verify_w76_soundness.py`:
- With `inner_size = 8`, `align_override = 64`, `arr_len = 2`, safe index `idx = 1 < 2` accesses offset `64` on a `16`-byte LLVM allocation (`48` bytes out of bounds — **SAT**).
- Enforcing `llvm_stride == meta_stride` makes `0 <= idx < len && idx * stride + stride > len * stride` **UNSAT**.

## Recommended Fix

1. In `compiler/fcu_iir/src/llvm_emit.rs:1351-1365` (`DeclKind::Newtype`): when `hdr.align_override > 1` exceeds the inner field's physical alignment, wrap the inner LLVM type in `{ inner, [0 x <align_override x i8>] }` (`PhysicalLlvmType::Struct` with `PhysicalLlvmType::Alignment(hdr.align_override)`), matching `DeclKind::Struct` (lines 1320–1328), and update newtype value-extraction/construction paths in `llvm_emit.rs` accordingly (handling single-field aligned struct wrapper transparently).
2. In `compiler/semantic_pool/src/layout.rs:1206+` and `compiler/fcu_iir/src/llvm_emit.rs:1366-1413` (`DeclKind::Enum`):
   - Apply `decl_align` / `hdr.align_override` consistently in BOTH `semantic_pool::layout` and `llvm_emit.rs` (appending `PhysicalLlvmType::Alignment(hdr.align_override)` when `align_override` exceeds natural enum alignment).
   - Honor `^attrs.layout.base_type(T)` on tagged data-carrying enums (using `T`'s bit width & alignment for `tag_bits` in both `layout.rs` and `llvm_emit.rs`, or explicitly rejecting unsupported combinations with a clear diagnostic rather than silently ignoring them).
3. Add a layout-parity test suite asserting `Type.stride_of(T) == actual_llvm_array_stride(T)` and `ptr_addr(arr[0]) % Type.align_of(T) == 0` across `struct`, `union`, `newtype`, and `enum` with `^attrs.layout.align(N)` and `^attrs.layout.base_type(T)`.
