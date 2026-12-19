# Issue 0131: Explicit Enum Discriminants Silently Dropped for `^attrs.layout.base_type(BitVec<N>)` (Bypassing `E2105` Overlap Check & Encoding `0, 1`) and for Plain Enums (`enum Status { ok = 10, err = 20 }` Encodes `0, 1`)

- **Severity**: High (Silent Runtime Miscompilation & Missing `E2105` Duplicate-Encoding Rejection)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `sound/fixes@99431fc7` / `luna-s1-w5` + `library-s1-w5`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/nominals.rs:451-527` (`OwnedVariantKind::Value` only populates `pattern_checks` and `pattern_variant_specs` when `base_int_info` is `Some(...)`; silently drops explicit discriminants when `base_type` is `BitVec<N>` or absent!)

## Authoritative `docs/` Citation

- [`docs/type/user-defined-types/enums.md`](../docs/type/user-defined-types/enums.md#L35):
  > `discrete_tag` 使判别布局由所写模式承担，变体区分依赖模式约束的互斥性。不能再附加一个并未声明的 tag 来掩盖编码冲突。
- [`docs/type/user-defined-types/enums.md`](../docs/type/user-defined-types/enums.md#L121-L141):
  > 固定宽度的表示也可以直接写一个编译时值。… 表达式编码按 base type 检查，`empty = 256` 不属于 `u8` 的域；`empty = 0xa5` 则与 data 的模式重叠，两者均拒绝。

## Minimal Self-Contained Repros

### Repro 1 — `^attrs.layout.base_type(BitVec<8>)` Silently Discards Explicit Bit Patterns (`enum_bv_distinct.fl`)

```flurry
^attrs.layout.discrete_tag
^attrs.layout.base_type(BitVec<8>)
enum Proto {
    ping = 0b1010_0101'bitvec,
    pong = 0b0101_1010'bitvec,
}
pub fn main() -> i32 {
    let va = Proto.ping.as(BitVec<8>).as(u8).as(i32);
    let vb = Proto.pong.as(BitVec<8>).as(u8).as(i32);
    -- Expected: 0xA5 (165) + 0x5A (90) = 255. Actual: 0 + 1 = 1!
    va + vb
}
```

### Repro 2 — `BitVec<8>` Duplicate Discriminants Bypass `E2105` (`enum_bv_encoding.fl`)

```flurry
^attrs.layout.discrete_tag
^attrs.layout.base_type(BitVec<8>)
enum Proto {
    ping = 0b1010_0101'bitvec,
    pong = 0b1010_0101'bitvec,
}
pub fn main() -> i32 {
    let va = Proto.ping.as(BitVec<8>).as(u8).as(i32);
    let vb = Proto.pong.as(BitVec<8>).as(u8).as(i32);
    va * 10 + vb
}
```

### Repro 3 — Plain Enum Explicit Discriminants Silently Ignored (`enum_plain_explicit.fl`, `enum_plain_dup_cast.fl`)

```flurry
enum Status {
    ok = 10,
    err = 20,
}
pub fn main() -> i32 {
    -- User wrote ok = 10, err = 20 -> expects 30 (or error requiring discrete_tag/base_type).
    -- Actual: compiles cleanly and returns 0 + 1 = 1!
    Status.ok.as(i32) + Status.err.as(i32)
}
```

## Expected vs Actual Output

Commands executed with `tmp/formals/deep-audit/luna-current` (`sound/fixes@99431fc7` / `luna-s1-w5`, `--sysroot tmp/formals/deep-audit/library-s1-w5`):

| Repro | Expected | Actual |
|---|---|---|
| Control (`enum_discrete_u8_val.fl`: `base_type(u8)`, `ok = 10, err = 20`) | `30` | `EDU_O0=30` (works) |
| Control (`enum_discrete_dup.fl`: `base_type(u8)`, `a = 10u8, b = 10u8`) | `E2105` overlap error | `E2105` (works) |
| `enum_bv_distinct.fl` (`base_type(BitVec<8>)`, `0xA5`, `0x5A`) | `O0=255`, `O2=255` | **`BVD_O0=1`**, **`BVD_O2=1`** (`0 + 1` — encodings silently thrown away!) |
| `enum_bv_encoding.fl` (`base_type(BitVec<8>)`, duplicate `0xA5`) | `E2105` overlap error | **`BVE_CHECK=0`**, **`BVE_O0=1`** (`0 * 10 + 1`!) |
| `enum_plain_explicit.fl` (`enum Status { ok = 10, err = 20 }`) | `30` (or compile error requiring `^attrs.layout.base_type` / `discrete_tag`) | **`EPE_CHECK=0`**, **`EPE_O0=1`** (`0 + 1`!) |
| `enum_plain_dup_cast.fl` (`enum Bad { a = 10, b = 10 }`) | Compile error (duplicate discriminant or missing `discrete_tag`) | **`EPD_O0=3`** (`0 + 1 + 2`!) |

## Formal Z3 Proof

Verified via `python3 tmp/formals/deep-audit/round-84a05d05/verify_w27_soundness.py`:
- `[PASS 1]` `BitVec<8>` `discrete_tag` miscompilation: `spec = (0xA5, 0x5A) != actual = (0x00, 0x01)`.
- `[PASS 2]` Duplicate `BitVec<8>` encoding `0xA5 == 0xA5` silently accepted.
- `[PASS 3]` Plain enum explicit discriminant `10 + 20 = 30 != 0 + 1 = 1`.

## Root Cause Analysis

In `compiler/fcu_elab/src/nominals.rs:451-527`:
1. `base_int_info` is only populated when `base_type` is an integer primitive (`u8..u128`, `i8..i128`), returning `None` for **`Primitive::BitVec(w)`** AND when no `^attrs.layout.base_type(...)` is specified!
2. Furthermore, `parsed_val` (`nominals.rs:451-489`) does not extract `BitVec` literals (`0b1010_0101'bitvec`) when `term_to_enum_encoding_i128` fails or when `eff` is a `BitVec` literal conversion.
3. Because `if let Some(val) = parsed_val { if let Some((bw, lo, hi)) = base_int_info { ... } }` has **no `else` branch**, any `OwnedVariantKind::Value` on a `BitVec<N>` enum or a plain enum silently skips BOTH `pattern_checks` (`E2105` overlap/range checking) AND `pattern_variant_specs`, causing the enum to silently fall back to sequential `0, 1, 2, ...` tags!

## Recommended Fix

1. Support `Primitive::BitVec(w)` in `base_int_info` (width `w`, unsigned range `0..=(1<<w)-1`) and extract `BitVec` constant literals (`ValBitVec` / `0b...'bitvec`) in `nominals.rs:451-527`, validating bit-width & `E2105` overlap just like integer `base_type`.
2. For `OwnedVariantKind::Value` on an enum WITHOUT `^attrs.layout.base_type(...)` / `^attrs.layout.discrete_tag`: either emit an explicit compile error requiring `^attrs.layout.base_type` / `discrete_tag`, OR properly record, overlap-check, and encode the explicit discriminant values (never silently ignore user-written `= 10` and emit `0`!).
