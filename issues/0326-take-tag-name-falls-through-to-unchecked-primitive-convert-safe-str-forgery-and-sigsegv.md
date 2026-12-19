# Issue 0326: `'tag_name` (`OwnedExprKind::TakeTagName`) Falls Through to Unchecked `PrimitiveConvert` to `str` for Arbitrary Non-Enum Types (100%-Safe Arbitrary-Address `str` Forgery & `SIGSEGV`)

- **Severity**: Sev-0 (Critical Memory-Safety & Type-System Soundness Breach)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `e8c9a978`. Originally: Open on `dev@c0029b89` (`luna-s1-perf2`)
- **Affected Subsystem**: `compiler/fcu_elab/src/exprs.rs:3510-3568` (`OwnedExprKind::TakeTagName`)

## Authoritative `docs/` Citations

- `docs/others/view-taking.md:42-44`:
  > "### `'tag_name`
  > 从枚举值获取当前激活变体的标签名称（`str`），用于调试、格式化及反射相关设施。"
- `docs/type/user-defined-types/enums.md:170`:
  > "`'tag_name` 取得当前叶变体的声明名称，返回 `str`。"
- `docs/basics/literals.md:142`:
  > "`'tag_name` 视图也已接通：取得 Symbol 对应的 `str`，不会把符号本身变成字符串类型。"

## Root Cause Analysis

In `compiler/fcu_elab/src/exprs.rs:3510-3568`, `OwnedExprKind::TakeTagName(inner)` handles:
1. `LitSym` (`:3513-3515`),
2. Direct `Variant` constructors (`:3516-3531`), and
3. Concrete `DeclKind::Enum | DeclKind::SyntheticEnum` nominals (`:3532-3560`).

For **every other type** — including arbitrary user `struct`s, `Tuple`s, integers, pointers, etc. — it does **not** reject the invalid operand! Instead, lines `3561-3567` unconditionally emit a raw `UnaryConvOp::PrimitiveConvert` to `str`:

```rust
let e = elab.body.emit_unary_conv(
    body_ir::UnaryConvOp::PrimitiveConvert,
    v_e,
    str_ty,
    range,
);
Ok((e, str_ty))
```

In LLVM lowering, converting a 16-byte struct `{ p: u64, l: u64 }` or `Tuple<*i32, u64>` via `PrimitiveConvert` to `str` (`{ ptr, i64 }`) reinterprets the raw fields directly as the `str` pointer and byte length — allowing **100% safe Flurry code** to:
1. Forge a `str` pointing at an arbitrary 64-bit address (`0xDEAD_BEEF`, len `100`) and crash with `SIGSEGV (139)` on `s.byte(0u64)` at both `-O0` and `-O2`;
2. Forge a 1 GB out-of-bounds `str` spanning stack memory from a 4-byte local `i32` (`(x.ref, 1_000_000_000u64)'tag_name`), violating UTF-8 validity and memory bounds.

## Minimal Self-Contained Repros

### Repro A: 100%-Safe Arbitrary-Address `str` Forgery + `SIGSEGV (139)` at `-O0` & `-O2`

(`tmp/formals/deep-audit/round-84a05d05/w96_wave36/w96_13c_take_tag_name_pair_sigsegv.fl`)

```flurry
struct Pair {
    p: u64,
    l: u64,
}

fn main() -> i32 {
    let bad: Pair = Pair { p: 0xDEAD_BEEFu64, l: 100u64 };
    let s: str = bad'tag_name;
    let b: ?u8 = s.byte(0u64);
    return b match {
        null => 0,
        v? => v.as(i32),
    };
}
```

### Repro B: 100%-Safe 1 GB Out-of-Bounds `str` Over 4-Byte Stack `i32`

(`tmp/formals/deep-audit/round-84a05d05/w96_wave36/w96_13d_take_tag_name_tuple_oob_str.fl`)

```flurry
fn main() -> i32 {
    let x: i32 = 42;
    let t: Tuple<*i32, u64> = (x.ref, 1000000000u64);
    let s: str = t'tag_name;
    return (s.len().as(u64) / 10000000u64).as(i32);
}
```

## Exact Expected vs Actual Output

Commands run against `tmp/formals/deep-audit/luna-current` (`luna-s1-perf2`, `dev@c0029b89`) with `--sysroot library`:

- **Expected**: Both repros MUST be rejected at `luna check` because neither `Pair` nor `Tuple<*i32, u64>` is an `enum` or `Symbol`.
- **Actual**:
  - **Repro A (`w96_13c`)**: `luna check` -> `EXIT 0`; `luna build --opt-level 0/2` -> `EXIT 0`; execution: **`O0 = 139 (SIGSEGV)`**, **`O2 = 139 (SIGSEGV)`**.
  - **Repro B (`w96_13d`)**: `luna check` -> `EXIT 0`; execution: **`O0 = 100`**, **`O2 = 100`** (forged `str` with `len == 1_000_000_000` pointing at 4-byte stack `x`).

## Formal Z3 Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w96_wave36/verify_w96_soundness.py` (`prove_0326_take_tag_name_primitive_convert_str_forgery`):
- Buggy rule admits **SAT** forgery `(ptr=0xdeadbeef, len=100)` with `!valid_utf8_mapped`.
- Fixed rule (restricting `'tag_name` strictly to `Symbol`, `Enum`/`SyntheticEnum`, and deferred generic/symbolic placeholders verified at instantiation) is **UNSAT** for arbitrary `str` forgery.
