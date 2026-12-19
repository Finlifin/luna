# Issue 0198: Field-Level `^attrs.layout.align(N)` Silently Ignored Across Elaboration, Layout Reflection, and LLVM Codegen (Including Conflict with `^attrs.layout.byte`)

- **Severity**: Sev-1 (Silent ABI/layout corruption, `Type.size_of`/`Type.align_of` & LLVM layout mismatch against documented field alignment contract, and silent acceptance of forbidden packed+align combination)
- **Status**: `Resolved` — frontend (`fcu`/`fcu_elab`, `daff2c95`) records per-field `^attrs.layout.align(N)` in `DenseDeclTable::nominal_field_aligns`, rejects invalid values and `E2107` packed+field-align conflicts, and wires `fcu_elab::FcuLayoutWorld::field_alignment`; backend (`comptime_vm`/`fcu_iir`) wires `HostLayoutWorld::field_alignment` and `FcuLayoutWorld::field_alignment`, inserts zero-sized `PhysicalLlvmType::Alignment(N)` markers immediately before over-aligned struct fields (and folds field alignment into `Union` and `c_abi.rs`), maps logical-to-physical indices across GEP/insert/extract/pattern/const/niche/drop lowering, and verifies O0/O2 layout, offset, pointer alignment, and niche parity in `issue_0198_field_level_align_layout_offset_and_runtime_parity`.
- **Affected Subsystem**:
  - `compiler/fcu/src/decl_table.rs` (no per-field alignment table on nominals)
  - `compiler/fcu_elab/src/nominals.rs` (field attributes never extract `__flurry_align` or check packed conflict)
  - `compiler/semantic_pool/src/worlds.rs:179` (`field_alignment` stub returns `None` unconditionally; `semantic_pool/src/layout.rs:675,770,1180` already calls it!)
  - `compiler/fcu_iir/src/llvm_emit.rs` (struct `PhysicalLlvmType` lowering ignores per-field alignment overrides)

## Authoritative `docs/` Citations

- `docs/comptime/official-attribute-keys.md:30`:
  - `| __flurry_align | attrs.layout.align(bytes: usize) | usize（2 的幂，且 <= 2^29） | 为结构体、枚举、newtype 或结构体字段指定最小对齐字节数（不得与紧凑布局混用，不得使用配置点语法） |`
- `library/attrs/layout/mod.fl:10`:
  - `{- Minimum alignment on a nominal type or struct field (`usize` power of two `<= 2^29`). -}`

## Root Cause Analysis

While `semantic_pool/src/layout.rs` already queries `world.field_alignment(decl, i as u32)` when computing struct/union field offsets and struct alignment (`layout.rs:675-678, 766-770, 1178-1182`), the rest of the pipeline never wired field-level `__flurry_align`:

1. `fcu_elab/src/nominals.rs` evaluates `__flurry_align` only on the nominal item itself, completely ignoring `^attrs.layout.align(N)` attached to struct fields — and therefore also never rejecting invalid values (non-power-of-two, `> 2^29`) or the forbidden combination of `^attrs.layout.byte`/`^attrs.layout.bit` with field-level `^attrs.layout.align(N)`.
2. `semantic_pool/src/worlds.rs:179` defaults `field_alignment` to `None`, and `Fcu`'s `LayoutWorld` never overrides it.
3. `fcu_iir/src/llvm_emit.rs` lowers `{ i8, u64 }` directly without emitting alignment padding or `[0 x <N x i8>]` field-alignment markers, producing `%local_0 = alloca { i8, i64 }, align 8` instead of offset 64 / align 64 / size 128.

## Minimal Self-Contained Repros

### Repro 1: `^attrs.layout.align(64)` on struct field completely ignored by `Type.align_of`, `Type.size_of`, and LLVM layout

File: `tmp/formals/deep-audit/round-84a05d05/w60_packed/w60_3q_field_align.fl`

```flurry
struct FieldAligned {
    tag: u8,
    ^attrs.layout.align(64)
    val: u64,
}

pub fn main() -> i32 {
    var s = FieldAligned { tag: 1u8, val: 77u64 };
    let base = unsafe { builtin.mem.ptr_addr(s.ref) };
    let val_p = unsafe { builtin.mem.ptr_addr(s.val.ref) };
    let actual_off = val_p - base;
    let sz = Type.size_of(FieldAligned);
    let al = Type.align_of(FieldAligned);
    var bits = 0;
    if actual_off != 64usize { bits = bits + 1; }
    if (val_p % 64usize) != 0usize { bits = bits + 2; }
    if al != 64usize { bits = bits + 4; }
    if sz != 128usize { bits = bits + 8; }
    if bits == 0 { 42 } else { bits }
}
```

### Repro 2: Forbidden `^attrs.layout.align(64)` on a field inside `^attrs.layout.byte` packed struct silently accepted

File: `tmp/formals/deep-audit/round-84a05d05/w60_packed/w60_3r_field_align_packed_conflict.fl`

```flurry
^attrs.layout.byte
struct BadPackedFieldAlign {
    tag: u8,
    ^attrs.layout.align(64)
    val: u64,
}

pub fn main() -> i32 {
    let s = BadPackedFieldAlign { tag: 1u8, val: 2u64 };
    s.tag.as(i32)
}
```

## Exact Expected vs Actual Output

- **Repro 1 (`w60_3q_field_align.fl`)**:
  - **Expected**: `actual_off == 64`, `val_p % 64 == 0`, `Type.align_of(FieldAligned) == 64`, `Type.size_of(FieldAligned) == 128`; exits with `42`.
  - **Actual (`luna-s1-wave17`)**:
    - `CHECK=0`
    - LLVM IR: `%local_0 = alloca { i8, i64 }, align 8` (offset `8`, `Type.size_of == 16`, `Type.align_of == 8`)
    - **`O0=15` (`1+2+4+8`: ALL FOUR checks failed!)**, **`O2=15`**.
- **Repro 2 (`w60_3r_field_align_packed_conflict.fl`)**:
  - **Expected**: Compile error rejecting field-level `^attrs.layout.align(N)` combined with packed layout (`docs/comptime/official-attribute-keys.md:30`).
  - **Actual (`luna-s1-wave17`)**: **`CHECK=0`** (silently accepted!).

## Recommended Fix

1. In `fcu/src/decl_table.rs` (and `.flimg` codec), store per-field alignment overrides for nominal structs/unions.
2. In `fcu_elab/src/nominals.rs`, evaluate `__flurry_align` on struct/union field attributes, validate power-of-two `<= 2^29`, and reject combining field-level `__flurry_align` with `PackedMode::Byte` or `PackedMode::Bit`.
3. Implement `LayoutWorld::field_alignment` in `fcu_elab` / `comptime_vm` / `fcu_iir` so `semantic_pool/src/layout.rs`, `Type.size_of`, `Type.align_of`, `Type.offset_of`, and `c_abi.rs` all agree.
4. In `fcu_iir/src/llvm_emit.rs`, honor per-field alignment when lowering struct types (e.g., wrapping over-aligned fields or inserting explicit padding/zero-length alignment markers while keeping `Field`/`PtrField`/`StorePlace` GEP indices aligned with semantic field indices).
