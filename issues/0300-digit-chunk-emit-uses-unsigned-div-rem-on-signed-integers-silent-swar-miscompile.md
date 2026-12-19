# Issue 0300: `digit_chunk_emit.rs` Evaluates Signed `DivideTrunc` / `RemainderTrunc` as Unsigned (`ua / ub`, `ua % ub`), Silently Miscompiling Decimal Loops at `-O0` and `-O2`

- **Severity**: **Sev-0** (100%-safe silent wrong-code miscompilation at **both `-O0` and `-O2`**; inputs of length `< 8` execute the scalar loop and return `0`, while inputs of length `>= 8` take the lifted SWAR pre-loop and silently skip unconditional `break` guards or `INT_MIN / -1` traps)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f9e2bf73`. Originally: `Open` (reproduced on `luna-s1-astra3` / `dev@d4ad5121` with `--sysroot library-s1-astra3`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/digit_chunk_emit.rs:1008-1027` (`DigitLoopEval::eval_int_binop`: `IntegerOp::DivideTrunc | IntegerOp::WrappingDivideTrunc` and `IntegerOp::RemainderTrunc` ignore the operand signedness flag `sa`)

## Authoritative `docs/` Citations

- `docs/data-types/primitive-types.md`: Fixed-width signed integers (`i8`, `i16`, `i32`, `i64`, `i128`, `isize`) use signed two's-complement truncating division (`/`) and remainder (`%`), and signed `T::MIN / -1` / `T::MIN % -1` overflows/traps.
- `docs/control-flow/loops.md`: The mechanical 8-digit SWAR pre-loop lifter (`digit_chunk_emit.rs`) is strictly an as-if optimization and MUST preserve exact per-iteration loop semantics, exit conditions, and traps on every input length.

## Root Cause Analysis

In `compiler/fcu_iir/src/digit_chunk_emit.rs:977-1027`, `DigitLoopEval::eval_int_binop` properly checks `if sa` for signed comparisons (`Less`, `LessEqual`, `Greater`, `GreaterEqual` at lines 1039–1085), **but completely ignores `sa` for `DivideTrunc`, `WrappingDivideTrunc`, and `RemainderTrunc`**:

```rust
IntegerOp::DivideTrunc | IntegerOp::WrappingDivideTrunc => {
    if ub == 0 {
        return DFlow::Bail;
    }
    DVal::Int {
        bits: mask_bits_u128(ua / ub, w),   // BUG: always UNSIGNED division even when `sa == true`!
        width: w,                           // Also never bails on signed `INT_MIN / -1` trap!
        signed: s,
    }
}
IntegerOp::RemainderTrunc => {
    if ub == 0 {
        return DFlow::Bail;
    }
    DVal::Int {
        bits: mask_bits_u128(ua % ub, w),   // BUG: always UNSIGNED remainder even when `sa == true`!
        width: w,                           // Also never bails on signed `INT_MIN % -1` trap!
        signed: s,
    }
}
```

For any negative signed dividend (e.g. `-10i32 / 2i32` or `-7i32 % 4i32`), `ua` is the zero-extended two's-complement bit pattern (`4294967286` / `4294967289`), so:
- `(-10i32 / 2i32)` evaluates as `4294967286 / 2 = 2147483643 >= 0` instead of `-5 < 0`;
- `(-7i32 % 4i32)` evaluates as `4294967289 % 4 = 1 >= 0` instead of `-3 < 0`.

Consequently, `analyze_digit_chunk_loop` mis-proves that a signed-division/remainder exit guard (`if (-10i32 / 2i32) < 0i32 { break; }`) is always `false`, certifies the loop for the 8-digit SWAR pre-loop (`digit_chunk_hdr`), and silently skips the break and accumulates 8 digits whenever `len >= 8` (while inputs with `len < 8` run the unmodified scalar loop and break at index `0`).

## Minimal Self-Contained Repro

File: `tmp/formals/deep-audit/round-84a05d05/w90_wave30/w90_8e_digit_chunk_signed_div_rem.fl`

```flurry
^attrs.compilation.inline_never
fn parse_signed_div(s: str) -> u32 {
    let len = s.len().as(u64);
    var acc: u32 = 0u32;
    var i: u64 = 0u64;
    while i < len {
        let b = s.byte(i) match {
            v? => v,
            null => break,
        };
        -- Signed `-10i32 / 2i32 == -5i32 < 0i32` is ALWAYS TRUE -> MUST break at i=0 and return 0!
        if (-10i32 / 2i32) < 0i32 {
            break;
        }
        if b < 48u8 or b > 57u8 {
            break;
        }
        acc = acc * 10u32 + (b - 48u8).as(u32);
        i = i + 1u64;
    }
    acc
}

^attrs.compilation.inline_never
fn parse_signed_rem(s: str) -> u32 {
    let len = s.len().as(u64);
    var acc: u32 = 0u32;
    var i: u64 = 0u64;
    while i < len {
        let b = s.byte(i) match {
            v? => v,
            null => break,
        };
        -- Signed `-7i32 % 4i32 == -3i32 < 0i32` is ALWAYS TRUE -> MUST break at i=0 and return 0!
        if (-7i32 % 4i32) < 0i32 {
            break;
        }
        if b < 48u8 or b > 57u8 {
            break;
        }
        acc = acc * 10u32 + (b - 48u8).as(u32);
        i = i + 1u64;
    }
    acc
}

fn main() -> i32 {
    -- 7-digit controls (scalar loop): both return 0!
    let c1 = parse_signed_div("0000011");
    let c2 = parse_signed_rem("0000022");
    -- 8-digit inputs (SWAR pre-loop): miscompiled to 11 and 22 instead of 0!
    let b1 = parse_signed_div("00000011");
    let b2 = parse_signed_rem("00000022");
    (c1 + c2 + b1 + b2).as(i32)
}
```

## Exact Expected vs Actual Output

Commands:
```bash
LUNA=tmp/formals/deep-audit/luna-s1-astra3
SYS=tmp/formals/deep-audit/library-s1-astra3
CACHE=tmp/formals/deep-audit/cache-s1-astra3
$LUNA check tmp/formals/deep-audit/round-84a05d05/w90_wave30/w90_8e_digit_chunk_signed_div_rem.fl --sysroot $SYS --cache-dir $CACHE
$LUNA build tmp/formals/deep-audit/round-84a05d05/w90_wave30/w90_8e_digit_chunk_signed_div_rem.fl --sysroot $SYS --cache-dir $CACHE --opt-level 0 -o /tmp/w90_8e_o0 && timeout 2 /tmp/w90_8e_o0
$LUNA build tmp/formals/deep-audit/round-84a05d05/w90_wave30/w90_8e_digit_chunk_signed_div_rem.fl --sysroot $SYS --cache-dir $CACHE --opt-level 2 -o /tmp/w90_8e_o2 && timeout 2 /tmp/w90_8e_o2
```

- **Expected**: `check_rc=0`, `O0_RC=0`, `O2_RC=0` (`c1=0, c2=0, b1=0, b2=0`)
- **Actual**: `W90_8E_CHECK=0`, **`W90_8E_O0=33`**, **`W90_8E_O2=33`** (`c1=0, c2=0`, while `b1=11` and `b2=22`!)

## Formal Z3 Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w90_wave30/verify_w90_soundness.py`:
```text
[PASS] 0300a (signed div misclassified as non-negative): SAT a=1066814241, b=-1066293513
[PASS] 0300b (signed rem misclassified as non-negative): SAT a=-2147483648, b=434066
[PASS] 0300 fix soundness (signed sdiv/srem with INT_MIN/-1 bail): UNSAT
```

## Fix Guidance

In `DigitLoopEval::eval_int_binop` (`compiler/fcu_iir/src/digit_chunk_emit.rs:1008-1027`):
1. When `sa` is `true`, sign-extend `ua` and `ub` with `sext_u128(ua, wa)` and `sext_u128(ub, wa)`.
2. For `DivideTrunc` / `RemainderTrunc`, bail (`DFlow::Bail`) if `sb == 0` OR if `sa && sa_val == min_signed(wa) && sb_val == -1` (preserving runtime trap semantics; for `WrappingDivideTrunc`, wrap `min_signed / -1 -> min_signed`).
3. Compute signed truncating division (`sa_val / sb_val`) and remainder (`sa_val % sb_val`) when `sa == true`, masking back to width `w`.
