# Issue 0338: BitVec Typed Pattern Segment `0b(x: T)` (`OwnedBitSegment::Typed`) Emits Unchecked `BitConvert` to Arbitrary Types — 100% Safe `*i32` / `str` `SIGSEGV`, `Linear` Forgery, and Invalid `char`

- **Severity**: Sev-0 (3-line 100%-safe raw-bit transmutation into ANY arbitrary type `*i32`, `str`, `Linear Ticket`, or invalid Unicode surrogate `char` via `let 0b(p: *i32) = bv else { ... };`!)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f9e2bf73`. Originally: Open on `dev@c0029b89` (`luna-s1-perf2`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/patterns.rs:2851-2901` (`OwnedBitSegment::Typed` falls into `_ => { pa_exact = false; bit_pos }` for ANY non-primitive type (`*i32`, `Linear`, `str`, structs, `dyn Trait`, etc.), consumes all remaining bits, and blindly emits `UnaryConvOp::BitConvert` to `seg_ty` in safe code — and also bit-converts arbitrary invalid 32-bit values directly into `char`!)

## Authoritative Specification

- `docs/control-flow/pattern-matching/bitvec.md:34` & `docs/program-synthesis/bitvec-algebra.md`:
  - Typed segments `(pattern : expr)` in a BitVec pattern MUST only accept bit-valid types with a statically known bit width (such as `BitVec<N>`, fixed-width integers `u8`/`i32`/`u1`/..., or IEEE floats) — NEVER pointers (`*T`), `str`, `Linear`/`Drop` types, or unchecked invalid Unicode surrogates (`char`).
- `docs/program-verification/safety.md`:
  - Safe bit-vector pattern matching MUST NOT act as an unchecked `transmute` from raw integers to pointers, strings, or `Linear` values.

## Minimal Self-Contained Repros

### Repro A — 3-Line 100%-Safe `BitVec<64> -> *i32` `SIGSEGV` (`w99_8g_bitvec_let_else_forges_ptr_sigsegv.fl`)

```flurry
pub fn main() -> i32 {
    let bv: BitVec<64> = 0xDEAD_BEEFu64'bitvec;
    let 0b(p: *i32) = bv else { return 0; };
    p.*
}
```

### Repro B — 100%-Safe `BitVec<32> -> Linear Ticket` Forgery (`w99_8h_bitvec_let_else_forges_linear.fl`)

```flurry
struct Ticket {
    code: i32,
}
impl Linear for Ticket {}

fn consume(t: Ticket) -> i32 {
    let Ticket { code } = t;
    code
}

pub fn main() -> i32 {
    let bv: BitVec<32> = 42u32'bitvec;
    let 0b(t: Ticket) = bv else { return 0; };
    consume(t)
}
```

### Repro C — 100%-Safe `BitVec<128> -> str` Forgery `SIGSEGV` (`w99_8j_bitvec_let_else_forges_str_sigsegv.fl`)

```flurry
pub fn main() -> i32 {
    let lo: BitVec<64> = 0xDEAD_BEEFu64'bitvec;
    let hi: BitVec<64> = 100u64'bitvec;
    let bv: BitVec<128> = hi ++ lo;
    let 0b(s: str) = bv else { return 0; };
    s.byte(0u64) match { b? => b.as(i32), null => 0 }
}
```

### Repro D — 100%-Safe Invalid Unicode Surrogate `char` (`0xD800`) Forgery (`w99_8k_bitvec_let_else_forges_invalid_char.fl`)

```flurry
pub fn main() -> i32 {
    let bv: BitVec<32> = 0xD800u32'bitvec;
    let 0b(c: char) = bv else { return 0; };
    if c.as(u32) == 0xD800u32 { 42 } else { 0 }
}
```

## Expected vs Actual Output

- **Expected**: Repros A, B, and C MUST be rejected at `luna check` because `*i32`, `Ticket` (`Linear`), and `str` are not valid BitVec segment types; Repro D MUST either reject `char` as an unchecked raw-bit segment type or dynamically validate `cp <= 0x10FFFF && !(0xD800..=0xDFFF)` so `0xD800` fails the match (`else` branch -> `0`).
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` -> `luna-s1-perf2`, `--sysroot library`):
  - `w99_8g_bitvec_let_else_forges_ptr_sigsegv.fl`: **`CHECK=0 | B0=0 O0=139 (SIGSEGV) | B2=0 O2=139 (SIGSEGV)`**
  - `w99_8h_bitvec_let_else_forges_linear.fl`: **`CHECK=0 | B0=0 O0=42 | B2=0 O2=42`** (forges `Linear` `Ticket { code: 42 }`!)
  - `w99_8j_bitvec_let_else_forges_str_sigsegv.fl`: **`CHECK=0 | B0=0 O0=139 (SIGSEGV) | B2=0 O2=139 (SIGSEGV)`**
  - `w99_8k_bitvec_let_else_forges_invalid_char.fl`: **`CHECK=0 | B0=0 O0=42 | B2=0 O2=42`** (forges surrogate `char` `U+D800`!)

## Root Cause Analysis

In `compiler/fcu_elab/src/patterns.rs:2851-2901`:

```rust
let seg_w: u32 = match elab.pool().view(seg_ty_core) {
    TermData::Primitive(Primitive::BitVec(w)) => w,
    TermData::Primitive(Primitive::Bool) => 1,
    TermData::Primitive(Primitive::U8 | Primitive::I8) => 8,
    ...
    TermData::Primitive(Primitive::U32 | Primitive::I32 | Primitive::F32 | Primitive::Char) => 32,
    ...
    _ => {
        pa_exact = false;
        bit_pos
    }
};
...
let val_e = if seg_ty_core != slice_ty_core && seg_ty_core != TermId::ANY_TYPE {
    elab.body.emit_unary_conv(body_ir::UnaryConvOp::BitConvert, slice_e, seg_ty, span)
} else { slice_e };
```

1. The `_ => { pa_exact = false; bit_pos }` fallback silently accepts EVERY non-bit-valid type (`*i32`, `str`, `Linear` structs, `dyn Trait`, enums, etc.), grabs all remaining `bit_pos` bits, and emits an unchecked `UnaryConvOp::BitConvert` straight into `seg_ty`!
2. `Primitive::Char` is accepted at line `2866` with raw `BitConvert`, bypassing Unicode scalar value validation (`0xD800..=0xDFFF` and `> 0x10FFFF`).
3. Furthermore, total segment widths are not checked to equal `total_w` when `pa_exact == false`, allowing arbitrary bit slices to be bit-cast into arbitrary target types via `let` / `let-else` / tuple `match`.

## Formal Z3 Verification

Proven in `tmp/formals/deep-audit/round-84a05d05/w99_wave39/verify_w99_soundness.py` (`T3a`/`T3b`):
- `T3a` (`SAT`): `ty = Str` (and `PtrI32`, `LinearTicket`, `Char`) accepted outside `safe_bit_value`.
- `T3b` (`UNSAT`): restricting `OwnedBitSegment::Typed` to bit-valid scalar/BitVec types eliminates arbitrary bit-cast forgery.

## Recommended Fix

In `compiler/fcu_elab/src/patterns.rs:2851-2901`:
- Reject any `seg_ty_core` in `OwnedBitSegment::Typed` that is not a bit-valid primitive (`BitVec<W>`, `Bool` (1-bit), fixed-width integer `I8..I128`/`U8..U128`/`SizedInt`, `F16`/`Bf16`/`F32`/`F64`, or validated `pattern_enum`) with a hard elaboration error — NEVER fall through to `_ => bit_pos` + `BitConvert`.
- For `Primitive::Char`, either reject direct unchecked `BitConvert` in BitVec patterns (requiring `char.from_u32`) or emit a Unicode scalar range guard `(val <= 0x10FFFF && !(0xD800..=0xDFFF))` so invalid bit patterns fail to match!
