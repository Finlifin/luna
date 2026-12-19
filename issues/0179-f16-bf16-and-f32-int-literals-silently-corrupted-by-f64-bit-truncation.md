# Issue 0179: `f16` / `bf16` Literals, Constants, Statics & Match Patterns (and `static f32 = <int>`) Silently Corrupted by `f64` Bit-Truncation

- **Severity**: **Sev-0 (Silent Data Corruption across Elaboration, Comptime VM, Pattern Matching, Globals & LLVM Codegen)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `sound/fixes@3cfbb86c`, `luna-s1-wave15`)
- **Affected Subsystems**:
  - `compiler/fcu_elab/src/exprs.rs:944-968` (`OwnedExprKind::SuffixedLit` — integer literal with float suffix falls through to `emit_lit_f64` for `f16`/`bf16`)
  - `compiler/fcu_elab/src/exprs.rs:3975-3994` (`OwnedLit::Float` — float literal with `f16`/`bf16` type falls through to `emit_lit_f64`, NEVER emits `emit_lit_f16` / `emit_lit_bf16`)
  - `compiler/fcu_elab/src/patterns.rs:724-734`, `790-800`, `2000-2010` (float pattern literals intern `ValFloat64` instead of `ValFloat16`/`ValBFloat16` for `f16`/`bf16`)
  - `compiler/fcu_elab/src/sigs.rs:5909-5915` (const/default float values intern `ValFloat64`)
  - `compiler/fcu_elab/src/executor.rs:680-684` (missing `TermData::ValFloat16 => TermId::F16` and `TermData::ValBFloat16 => TermId::BF16`)
  - `compiler/fcu_elab/src/flimg_codec.rs:610-617`, `1338-1345` (missing `TermData::ValFloat16` and `TermData::ValBFloat16` `.flimg` codec arms)
  - `compiler/fcu_iir/src/llvm_emit.rs:4101-4119` (`emit_const_term_for_global`: `ValBigInt` into `Float16`/`BFloat16`/`Float32` passes `f64::to_bits()` to `const_float`; missing `ValBFloat16`; `ValFloat64` passed raw to narrow float types)
  - `compiler/fcu_iir/src/llvm_emit.rs:4879-4883` (`IirInstView::LitF64` passes raw `f64` bits to `const_float(inst_ty, bits)` even when `inst_ty` is `half`/`bfloat`/`float`)
  - `compiler/fcu_iir/src/llvm_emit.rs:9663-9664` (`emit_const_term_val`: missing `TermData::ValFloat16` and `TermData::ValBFloat16`; `ValFloat64` passed raw to narrow float types)
  - `compiler/fcu_iir/src/llvm_emit.rs:10431-10437` (`PatView::LitTerm` converts `(F32, ValFloat64)` only, leaving `(F16, ValFloat64)` and `(Bf16, ValFloat64)` truncated)
  - `compiler/luna/src/host/llvm_capi_builder.rs:3394-3420` (`const_float(ty, bits)` masks `bits & 0xFFFF` for `half`/`bfloat` and `bits & 0xFFFF_FFFF` for `float`, silently bit-truncating any 64-bit `f64` bit pattern passed in)

## Authoritative `docs/` Citations

- `docs/type/user-defined-types/structs.md:67`:
  > IEEE-754 浮点（`f16`/`bf16` = 16 位、`f32` = 32 位、`f64` = 64 位）
- `docs/compilation/fcu-architecture/03-body-ir-and-comptime.md:317, 526, 697, 702, 1324`:
  - `BodyIr` explicitly defines `LitF16` (`0x03`), `LitBf16` (`0x04`), and `PatInlineLit::{Float16, BFloat16}` (`0x07`) storing exact 16-bit IEEE bits (`bits as u64`).
  - `ComptimeVal` defines `NarrowKind::F16 = 7` / `NarrowKind::Bf16 = 8` (`IMM_NARROW`) storing exact 16-bit IEEE bits, backed by `comptime_runtime::float16::Float16Format` (`Binary16` / `BFloat16`) and `Decimal::to_f16_bits` / `to_bf16_bits`.

## Minimal Self-Contained Repros

### Repro 1 — Every `f16` / `bf16` literal, `comptime const`, and `static` silently becomes `0.0` or garbage (`w49_10b_float_consts_corrupted.fl`)

```flurry
comptime const C_F16: f16 = 1.5;
comptime const C_BF16: bf16 = 1.5;
comptime const C_F32: f32 = 1.5;

static S_F16: f16 = 1.5;
static S_BF16: bf16 = 1.5;
static S_F32: f32 = 1.5;

^attrs.compilation.inline_never
fn id_f16(x: f16) -> f16 { return x; }
^attrs.compilation.inline_never
fn id_bf16(x: bf16) -> bf16 { return x; }
^attrs.compilation.inline_never
fn id_f32(x: f32) -> f32 { return x; }

fn main() -> i32 {
    let a: f16 = 1.5;
    let b: bf16 = 1.5;
    let c: f32 = 1.5;
    let d: f16 = C_F16;
    let e: bf16 = C_BF16;
    let f: f32 = C_F32;
    let g: f16 = S_F16;
    let h: bf16 = S_BF16;
    let i: f32 = S_F32;

    var fails: i32 = 0;
    let zero16: f16 = 0.0;
    let zerobf: bf16 = 0.0;
    let zero32: f32 = 0.0;
    if id_f16(a) == zero16 { fails = fails + 1; }
    if id_bf16(b) == zerobf { fails = fails + 2; }
    if id_f32(c) == zero32 { fails = fails + 4; }
    if id_f16(d) == zero16 { fails = fails + 8; }
    if id_bf16(e) == zerobf { fails = fails + 16; }
    if id_f32(f) == zero32 { fails = fails + 32; }
    if id_f16(g) == zero16 { fails = fails + 64; }
    if id_bf16(h) == zerobf { fails = fails + 128; }
    if id_f32(i) == zero32 { fails = fails + 256; }
    if fails == 0 { return 42; }
    return fails;
}
```

### Repro 2 — `static S: f32 = 3;` becomes `0.0f32`, `match` on `f16`/`bf16` compiles `1.5 =>` to `0.0` (`w49_10c_f16_match_and_static_int.fl`)

```flurry
static S_F32_FROM_INT: f32 = 3;
static S_F16_FROM_INT: f16 = 3;
static S_BF16_FROM_INT: bf16 = 3;

^attrs.compilation.inline_never
fn match_f16(x: f16) -> i32 {
    return x match {
        1.5 => 10,
        0.0 => 20,
        _ => 30,
    };
}

^attrs.compilation.inline_never
fn match_bf16(x: bf16) -> i32 {
    return x match {
        1.5 => 10,
        0.0 => 20,
        _ => 30,
    };
}

fn main() -> i32 {
    var fails: i32 = 0;
    let a: f16 = 1.5;
    let b: bf16 = 1.5;
    if match_f16(a) != 10 { fails = fails + 1; }
    if match_bf16(b) != 10 { fails = fails + 2; }
    if S_F32_FROM_INT != 3.0 { fails = fails + 4; }
    if fails == 0 { return 42; }
    return fails;
}
```

### Repro 3 — Comptime `bf16` arithmetic evaluates as `f64` and truncates to `0xR5555` (`1.46e+13`) (`w49_10a_f16_bf16_parity.fl`)

```flurry
^attrs.compilation.inline_never
fn div_bf16(a: bf16, b: bf16) -> bf16 { return a / b; }

comptime const BF16_A: bf16 = 1.5;
comptime const BF16_B: bf16 = 2.25;
comptime const CT_BF16_DIV: bf16 = BF16_A / BF16_B;

fn main() -> i32 {
    let r = div_bf16(BF16_A, BF16_B);
    if r == CT_BF16_DIV { return 42; }
    return 8;
}
```

## Exact Expected vs Actual Output

- **Repro 1 (`w49_10b_float_consts_corrupted.fl`)**:
  - **Expected**: `O0=42 | O2=42`; LLVM IR emits `half 0xH3E00`, `bfloat 0xR3FC0`, `float 1.500000e+00`.
  - **Actual**:
    - `luna check`: EXIT 0
    - IIR dump: `(let %0 (lit-f64 0x3ff8000000000000))` for `a: f16 = 1.5` and `(let %1 (lit-f64 0x3ff8000000000000))` for `b: bf16 = 1.5`!
    - LLVM IR:
      ```llvm
      @S_F16 = weak_odr global half 0xH0000
      @S_BF16 = weak_odr global bfloat 0xR0000
      @S_F32 = weak_odr global float 1.500000e+00
      ```
    - Native execution: **`O0=219 | O2=219`** (`1 + 2 + 8 + 16 + 64 + 128` — ALL 6 `f16`/`bf16` literals, `comptime const`s, and `static`s silently evaluate to `0.0`!).
- **Repro 2 (`w49_10c_f16_match_and_static_int.fl`)**:
  - **Expected**: `O0=42 | O2=42`; `S_F32_FROM_INT` is `float 3.000000e+00`, `match_f16` compares against `0xH3E00` and `0xH0000`, `match_bf16` compares against `0xR3FC0` and `0xR0000`.
  - **Actual**:
    - LLVM IR:
      ```llvm
      @S_F32_FROM_INT = weak_odr global float 0.000000e+00
      %pat_feq  = fcmp oeq bfloat %load_0, 0xR0000   ; arm `1.5 => 10`!
      %pat_feq1 = fcmp oeq bfloat %load_0, 0xR0000   ; arm `0.0 => 20`!
      %pat_feq  = fcmp oeq half   %load_0, 0xH0000   ; arm `1.5 => 10`!
      %pat_feq1 = fcmp oeq half   %load_0, 0xH0000   ; arm `0.0 => 20`!
      ```
    - Native execution: **`O0=4 | O2=4`** (`S_F32_FROM_INT` silently became `0.0f32`, and `match_f16(0.0)` / `match_bf16(0.0)` wrongly hit the `1.5 => 10` arm!).
- **Repro 3 (`w49_10a_f16_bf16_parity.fl`)**:
  - **Expected**: `O0=42 | O2=42`; `CT_BF16_DIV == 0xR3F2B` (`bf16(1.5 / 2.25)`).
  - **Actual**:
    - LLVM IR:
      ```llvm
      %call3 = call fastcc bfloat @div_bf16(bfloat 0xR0000, bfloat 0xR0000) ; 0.0 / 0.0 = NaN!
      %fcmp10 = fcmp une bfloat %load_3, 0xR5555 ; low 16 bits of f64(2/3) = 0x3FE5_5555_5555_5555!
      ```
    - Native execution: **`O0=8 | O2=8`**.

## Z3 Formal Proof

Verified via `tmp/formals/deep-audit/round-84a05d05/w49/verify_w49_soundness.py`:
- `0179 Z3 PROOF: SAT (trunc16(f64(1.5))=0x0000 != f16 0x3E00 / bf16 0x3FC0; trunc32(f64(3.0))=0x00000000 != f32 0x40400000; trunc16(f64(2/3))=0x5555 != bf16 0x3F2B)`.

## Root Cause Analysis

1. **`fcu_elab` never emits `LitF16` / `LitBf16` / `ValFloat16` / `ValBFloat16`**:
   - `exprs.rs:950-955` and `exprs.rs:3983-3986` special-case `F32` to `emit_lit_f32` and send **every other float type (`F16`, `Bf16`, `F64`)** to `emit_lit_f64(v.to_bits(), ty, range)`.
   - `patterns.rs:728-732`, `794-798`, `2004-2008` similarly special-case `F32` to `ValFloat32` and send `F16`/`Bf16` to `ValFloat64(v.to_bits())`.
   - `executor.rs:681-682` and `flimg_codec.rs:611-612, 1338-1343` omit `ValFloat16` and `ValBFloat16`.
   - Because `comptime_vm` receives `LitF64` nodes for `f16`/`bf16` literals, comptime evaluation executes `f64` arithmetic instead of `Float16Format::Binary16`/`BFloat16` arithmetic and freezes `ValFloat64` terms!
2. **`fcu_iir/src/llvm_emit.rs` passes `f64` bits directly to `const_float(half|bfloat|float, f64_bits)` and omits `ValFloat16`/`ValBFloat16`**:
   - `emit_const_term_for_global` (`llvm_emit.rs:4101-4119`) converts `ValBigInt` to `f64` and passes `f.to_bits()` to `const_float` for ALL float types (`Float16`, `BFloat16`, `Float32`, `Float64`), omits `ValBFloat16`, and passes `ValFloat64(bits)` raw to narrow float types.
   - `emit_const_term_val` (`llvm_emit.rs:9663-9664`) omits BOTH `ValFloat16` and `ValBFloat16`, and passes `ValFloat64(bits)` raw to narrow float types.
   - `emit_inst` (`llvm_emit.rs:4883`) passes `LitF64(bits)` raw to `const_float(inst_ty, bits)` without checking whether `inst_ty` is `half`/`bfloat`/`float`.
   - `PatView::LitTerm` (`llvm_emit.rs:10431-10437`) only converts `(F32, ValFloat64)`, leaving `(F16, ValFloat64)` and `(Bf16, ValFloat64)` raw.
3. **`llvm_capi_builder.rs:3402-3416` (`const_float`)** assumes `bits` already matches `ty`'s width and takes `bits & 0xFFFF` (for `half`/`bfloat`) or `bits & 0xFFFF_FFFF` (for `float`), turning `f64(1.5) = 0x3FF8_0000_0000_0000` into `0x0000`, `f64(3.0) = 0x4008_0000_0000_0000` into `0x0000_0000`, and `f64(2/3) = 0x3FE5_5555_5555_5555` into `0x5555`!

## Recommended Fix

1. **`fcu_elab`**:
   - In `exprs.rs:950-956` and `exprs.rs:3982-3987`, convert exact decimal text (via `comptime_runtime::Decimal::parse` -> `to_f16_bits` / `to_bf16_bits`, avoiding double-rounding via `f64`!) and emit `emit_lit_f16` / `emit_lit_bf16` for `TermId::F16` / `TermId::BF16`.
   - In `patterns.rs:728, 794, 2004` and `sigs.rs:5912`, intern `TermKey::ValFloat16` / `TermKey::ValBFloat16` for `F16` / `Bf16`.
   - Add `TermData::ValFloat16` and `TermData::ValBFloat16` to `executor.rs:681` and `flimg_codec.rs:611, 1338`.
2. **`fcu_iir/src/llvm_emit.rs`**:
   - Add a single helper `const_float_from_f64(&mut self, phys: &PhysicalLlvmType, target_ty: LlvmTypeId, f: f64)` that converts `f` to exact `f16`/`bf16`/`f32`/`f64` bit patterns (`Float16Format::Binary16`/`BFloat16`, `(f as f32).to_bits()`, `f.to_bits()`) before calling `self.sink.const_float`.
   - Handle `TermData::ValFloat16(bits)` and `TermData::ValBFloat16(bits)` in BOTH `emit_const_term_for_global` (`L4117`) and `emit_const_term_val` (`L9663`), and route `ValBigInt` (`L4101`), `ValFloat64` (`L4119`, `L9664`, `L10431`), and `LitF64` (`L4883`) through the width-aware conversion when `phys` is narrower than `f64`.
