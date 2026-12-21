# Issue 0197: `StorePlace` Emits Naturally Aligned LLVM Stores into `^attrs.layout.byte` Packed Structs, Causing Live Hardware `SIGSEGV` (`O0=139`) in 100%-Safe Code

- **Severity**: Sev-0 (Live hardware `SIGSEGV` crash & LLVM alignment UB in 100%-safe Flurry code)
- **Status**: `Resolved` (fixed on `swarm/fix-backend`: `StorePlace` tracks `byte_packed: bool` across `project_store_place` and `BitWritePtr`, emitting `align 1` loads/stores in `store_place_value` and `store_bit_range`; regression-tested in `fcu_backend_codegen_soundness_e2e`)
- **Affected Subsystem**: `compiler/fcu_iir/src/llvm_emit.rs` (`IirInstView::StorePlace` at lines 4730–4805)

## Authoritative `docs/` Citations

- `docs/comptime/official-attribute-keys.md:29`:
  - `__flurry_packed_mode` (`^attrs.layout.byte` / `^attrs.packed.byte`): "`byte` 为 `align = 1` 任意 runtime 字段（禁对齐字段指针）" — all fields of a byte-packed struct have guaranteed alignment 1, so any generated load/store accessing a direct or nested field of a byte-packed struct must use `align 1`.

## Root Cause Analysis

`IirInstView::ReadPtr` (`llvm_emit.rs:7070-7071`) and `IirInstView::WritePtr` (`llvm_emit.rs:7105-7106`) correctly detect `self.is_packed_byte_ptr(...)` and call `build_load_aligned(..., 1)` / `build_store_aligned(..., 1)`.

However, **`IirInstView::StorePlace` (`llvm_emit.rs:4730-4805`) NEVER tracks whether the place projection traverses a `PackedMode::Byte` nominal**:

```rust
for fld in fields {
    ...
    if !is_union_or_newtype {
        let cur_ty = self.lower_type(cur_term);
        ptr = self
            .sink
            .build_struct_gep(cur_ty, ptr, fld.index, "place_gep");
    }
    if let Some(next_t) = self.project_field_term(cur_term, fld.index) {
        cur_term = next_t;
        if self.term_contains_volatile(cur_term, 0) {
            is_volatile_store = true;
        }
    }
}
if is_volatile_store {
    self.sink.build_store_volatile(v, ptr);
} else {
    self.sink.build_store(v, ptr);
}
```

When storing into a direct field (`s.v = x`), a nested field (`s.inner.x = v`), or a bitpacked field (`s.bp.a = v`, lines 4753/4774) of a `^attrs.layout.byte` local, `StorePlace` computes `%place_gep` at an unaligned offset (e.g., byte offset `1`) and emits a **naturally aligned** `store` (`align 32` for `Simd<i32, 8>`, `align 16` for `u128`, `align 8` for `u64`). On x86-64 AVX/SSE, `align 32` lowers to an aligned vector store (`vmovdqa`), which immediately faults with hardware **`SIGSEGV` (exit code 139)** at runtime!

## Minimal Self-Contained Repros

### Repro 1: Direct field write on `^attrs.layout.byte` struct with `Simd<i32, 8>` and `u128` -> live `SIGSEGV` (`O0=139`)

File: `tmp/formals/deep-audit/round-84a05d05/w60_packed/w60_3g_packed_u128_and_simd.fl`

```flurry
use std.simd.Simd;

^attrs.layout.byte
struct PackedU128 {
    tag: u8,
    v: u128,
}

^attrs.layout.byte
struct PackedSimd {
    tag: u8,
    v: Simd<i32, 8>,
}

pub fn write_packed_simd(x: Simd<i32, 8>) -> i32 {
    var s = PackedSimd { tag: 1u8, v: Simd<i32, 8>.splat(0) };
    s.v = x;
    let out = s.v;
    out.to_array()[0usize].*
}

pub fn write_packed_u128(x: u128) -> u128 {
    var s = PackedU128 { tag: 1u8, v: 0u128 };
    s.v = x;
    s.v
}

pub fn main() -> i32 {
    let v = Simd<i32, 8>.splat(42);
    let r = write_packed_simd(v);
    let u = write_packed_u128(123u128);
    if r == 42 and u == 123u128 { 42 } else { 1 }
}
```

### Repro 2: Nested field write (`s.inner.x = v`) inside `^attrs.layout.byte` struct -> offset-1 `store i64 ..., align 8` UB

File: `tmp/formals/deep-audit/round-84a05d05/w60_packed/w60_3e_local_nested_packed.fl`

```flurry
struct Inner {
    x: u64,
    y: u64,
}

^attrs.layout.byte
struct PackedOuter {
    tag: u8,
    inner: Inner,
}

pub fn read_write_local_nested(v: u64) -> u64 {
    var s = PackedOuter { tag: 1u8, inner: Inner { x: 0u64, y: 0u64 } };
    s.inner.x = v;
    s.inner.x
}
```

## Exact Expected vs Actual Output

- **Expected**: `StorePlace` emits `align 1` stores for any projection passing through a `PackedMode::Byte` struct; both `-O0` and `-O2` exit with `42`.
- **Actual (`luna-s1-wave17`)**:
  - `luna-current check ...` -> `CHECK=0`
  - Emitted LLVM IR (`w60_3g_packed_u128_and_simd.fl`):
    ```llvm
    %local_1 = alloca <{ i8, { <8 x i32> } }>, align 8
    ...
    %place_gep = getelementptr inbounds nuw <{ i8, { <8 x i32> } }>, ptr %local_1, i32 0, i32 1
    store { <8 x i32> } %load_0, ptr %place_gep, align 32
    ```
    and for `PackedU128`:
    ```llvm
    %place_gep = getelementptr inbounds nuw <{ i8, i128 }>, ptr %local_1, i32 0, i32 1
    store i128 %load_0, ptr %place_gep, align 16
    ```
    and for `PackedOuter` (`w60_3e_local_nested_packed.fl`):
    ```llvm
    %place_gep = getelementptr inbounds nuw <{ i8, { i64, i64 } }>, ptr %local_1, i32 0, i32 1
    %place_gep1 = getelementptr inbounds nuw { i64, i64 }, ptr %place_gep, i32 0, i32 0
    store i64 %load_0, ptr %place_gep1, align 8
    ```
  - Native execution (`w60_3g_packed_u128_and_simd.fl`):
    - **`O0=139` (`Segmentation fault`)**!
    - `O2=42` (LLVM SROA/forwarding happened to eliminate the misaligned local store in this small caller, masking the underlying LLVM UB).

## Recommended Fix

In `IirInstView::StorePlace` (`compiler/fcu_iir/src/llvm_emit.rs:4730-4805`):
1. Track `let mut is_packed_store = false;` initialized from whether the root local type is a `PackedMode::Byte` nominal, and set `is_packed_store = true` whenever any traversed `cur_term` in `for fld in fields` is a `PackedMode::Byte` nominal.
2. When `is_packed_store` is `true`, emit `build_load_aligned(..., 1, ...)` / `build_store_aligned(..., 1)` for BOTH the final store (line 4802) AND the bitpacked read-modify-write path (lines 4753 and 4774, when a `^attrs.layout.bit` struct is nested inside a `^attrs.layout.byte` struct).
3. Also verify that `LoadPlace` / any volatile-field projection inside a packed struct (if reachable) never emits natural alignment > 1.
