# Issue 0213: `scan_loop_emit.rs` Auto-Vectorization Silently Miscompiles 100%-Safe Byte-Scan Loops (Concrete `i=0`, Ignored `depended_on_rem`, Missing Sign-Extension)

- **Severity**: Sev-0 (Silent miscompilation of 100%-safe code at **both `-O0` and `-O2`**)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `9eeecb0f`. Originally: Open on `dev@ba924ba9` (`luna-s1-wave18`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/scan_loop_emit.rs`:
    - **Bug A**: lines 2686–2696 (`build_probe_env` concretizes index cursor `i` to `EvalVal::Int { bits: 0 }`)
    - **Bug B**: lines 1354–1383 (`eval_scalar_cmp` evaluates `RemMinus(d)` at concrete `probe_rem = 16`/`4`), lines 2274–2297 (Mode 1 `continue_set` never checks `!eval.depended_on_rem`), lines 2469–2484 (Mode 2 `PrefixRule` never checks `!eval.depended_on_rem`)
    - **Bug C**: lines 1270–1344 (`eval_unary_conv` widens signed integers via `mask_width(bits, dst_w)` without sign-extension in `PrimitiveConvert`/`TryIntegerConvert`/`IntegerRepresentation`/`SymByte -> SymBits`)
    - **Secondary audit note**: lines 2536–2658 (`verify_inner_self_loop_skip` accepts any `IirInstView::CallDirect` without purity verification and relies only on presence of `0x8080_8080_8080_8080` anywhere in the inner loop AST)

## Authoritative Semantics (`docs/`)
- `docs/control-flow/loops.md` and `docs/types/primitives.md`: Safe `while` loops over `Slice<u8>` must preserve exact iteration-by-iteration semantics for loop index `i`, remaining length `len - i`, and signed/unsigned integer conversions (`i8.as(i32)` sign-extends bit 7). Backend auto-vectorization (`scan_loop_emit.rs`) is strictly an as-if optimization and must never alter observable return values or break positions.

## Root Cause Analysis

`try_plan_simd_byte_loop` probes the IIR loop body with `ScanIirEval` across all 256 byte values (`0..=255`) to synthesize a `<16 x i8>` SIMD fast-scan loop (`simd_scan_hdr_*`). Three independent soundness holes in `ScanIirEval` allow loops whose control flow is NOT purely a function of the unsigned byte `b` to be misclassified as pure byte-scans:

1. **Bug A — Index cursor pinned to concrete `0` (`scan_loop_emit.rs:2691-2695`)**:
   ```rust
   CursorKind::Index { cursor: c_loc, len: l_loc, base } => {
       init_locals[c_loc.index()] = EvalVal::Int {
           bits: 0,
           width: self.fcu.target_pointer_bits,
           signed: false,
       };
   ```
   Because `i` is initialized to concrete `0` rather than an opaque/symbolic index value (tracking only `i + offset` relative to the unknown iteration index), **any** branch inspecting `i` (`if i > 0usize and b == 65u8 { break; }`, `if i == 5usize { break; }`, `if (i % 2usize) == 1usize { break; }`) evaluates as if `i == 0` on every iteration. The synthesizer then emits a `<16 x i8>` fast-scan (`icmp eq <16 x i8> %sc_vec, zeroinitializer`) that skips straight past index 3 / index 5 to the NUL byte at index 31!

2. **Bug B — `depended_on_rem` recorded but never checked on `continue_set` / `PrefixRule` (`scan_loop_emit.rs:1354-1383, 2274-2297, 2469-2484`)**:
   `eval_scalar_cmp` evaluates `len - i` (`EvalVal::RemMinus(d)`) against a concrete `probe_rem = 16` (Mode 1, line 2244) or `probe_rem = 4` (Mode 2, line 2442) and sets `self.depended_on_rem = true`. However, Mode 1 only checks `eval.depended_on_rem` in the `BreakLoop` / `pure_break` branch (lines 2302 & 2386) — **never** before inserting `b0` into `continue_set` at lines 2275–2290, nor before emitting `PrefixRule` in Mode 2 at line 2470! Consequently, a loop containing `if (len - i) > 16usize and b == 65u8 { break; }` evaluates `16 > 16 == false` during probing, puts `65u8` into `continue_set`, and emits a SIMD loop that skips `65u8` even when `len - i == 29 > 16`!

3. **Bug C — Signed integer widening zero-extends instead of sign-extending (`scan_loop_emit.rs:1281-1286, 1334-1339`)**:
   ```rust
   EvalVal::Int { bits, .. } => EvalFlow::Normal(EvalVal::Int {
       bits: mask_width(bits, dst_w),
       width: dst_w,
       signed: dst_s,
   }),
   ```
   When widening a signed integer (e.g., `sb: i8` -> `si: i32`, where `bits = 0xFF`, `width = 8`, `signed = true`, `dst_w = 32`, `dst_s = true`), `eval_unary_conv` ignores the source width and signedness and merely masks to `dst_w` (zero-extension: `0xFF` becomes `+255i32` instead of `-1i32`). As a result, `if si < 0 { break; }` evaluates to `false` for **all 128 bytes `0x80..=0xFF`**, and the synthesized SIMD loop skips every negative `i8` byte! The same missing sign-extension affects `TryIntegerConvert` (line 1334), `IntegerRepresentation` (line 1317), and `SymByte -> SymBits` widening (line 1292).

## Formal Verification (Z3 SMT Proof)
Script: `tmp/formals/deep-audit/round-84a05d05/w66_wave6/verify_w66_soundness.py`
```text
[PASS] Bug A (concrete i=0): SAT counterexample i=16, b=65 (probe=continue, exact=break)
[PASS] Bug B (probe_rem=16 ignoring depended_on_rem): SAT counterexample rem=24, b=65
[PASS] Bug C (signed i8->i32 zero-ext): SAT counterexample b=0x80 (exact_si=-128, buggy_si=128)
[PASS] Bug C universal check: ALL 128 bytes in 0x80..=0xFF misclassified as continue!
ALL WAVE 66 Z3 PROOFS PASSED
```

## Minimal Self-Contained Repros (100% Safe Flurry)

### Repro A (`tmp/formals/deep-audit/round-84a05d05/w66_wave6/w66_2a_scan_simd_miscompile.fl`)
```flurry
use std.collections.Vec;

^attrs.compilation.inline_never
fn find_a_slice_safe(bytes: builtin.mem.Slice<u8>) -> usize {
    let len = bytes.len();
    var i: usize = 0usize;
    while i < len {
        let b = bytes.get(i) match {
            v? => v,
            null => break,
        };
        if b == 0u8 { break; }
        if i > 0usize and b == 65u8 { break; }
        i = i + 1usize;
    }
    i
}

^attrs.compilation.inline_never
fn stop_at_five_safe(bytes: builtin.mem.Slice<u8>) -> usize {
    let len = bytes.len();
    var i: usize = 0usize;
    while i < len {
        let b = bytes.get(i) match {
            v? => v,
            null => break,
        };
        if b == 0u8 { break; }
        if i == 5usize { break; }
        i = i + 1usize;
    }
    i
}

pub fn main() -> i32 {
    var v = Vec<u8>.new();
    var k: usize = 0usize;
    while k < 31usize {
        if k == 3usize { v.push(65u8); } else { v.push(120u8); }
        k = k + 1usize;
    }
    v.push(0u8);
    let sl = v.as_slice();
    let r2 = find_a_slice_safe(sl);
    let r3 = stop_at_five_safe(sl);
    if r2 == 3usize and r3 == 5usize { 0 } else { (r2 * 100usize + r3).as(i32) }
}
```

### Repro B (`tmp/formals/deep-audit/round-84a05d05/w66_wave6/w66_2b_scan_rem_and_mod_miscompile.fl`)
```flurry
use std.collections.Vec;

^attrs.compilation.inline_never
fn find_a_when_rem_gt_16(bytes: builtin.mem.Slice<u8>) -> usize {
    let len = bytes.len();
    var i: usize = 0usize;
    while i < len {
        let b = bytes.get(i) match {
            v? => v,
            null => break,
        };
        if b == 0u8 { break; }
        if (len - i) > 16usize and b == 65u8 { break; }
        i = i + 1usize;
    }
    i
}
-- With 32-byte slice (b[3] == 65u8, b[31] == 0u8):
-- At i=3, len-i == 29 > 16 and b == 65 -> MUST return 3; actual returns 31!
```

### Repro C (`tmp/formals/deep-audit/round-84a05d05/w66_wave6/w66_2c_scan_signext_miscompile.fl`)
```flurry
use std.collections.Vec;

^attrs.compilation.inline_never
fn find_negative_i8(bytes: builtin.mem.Slice<u8>) -> usize {
    let len = bytes.len();
    var i: usize = 0usize;
    while i < len {
        let b = bytes.get(i) match {
            v? => v,
            null => break,
        };
        if b == 0u8 { break; }
        let sb: i8 = b'bitvec.as(i8);
        let si: i32 = sb.as(i32);
        if si < 0 { break; }
        i = i + 1usize;
    }
    i
}
-- With 32-byte slice (b[3] == 0xFFu8, b[31] == 0u8):
-- At i=3, sb == -1i8, si == -1i32 < 0 -> MUST return 3; actual returns 31!
```

## Exact Observed vs Expected Output
Commands run against `tmp/formals/deep-audit/luna-s1-wave18 --sysroot tmp/formals/deep-audit/library-s1-wave18`:
- **Repro A (`w66_2a`)**:
  - Expected exit code: `0` (`r1 == 3`, `r2 == 3`, `r3 == 5`)
  - Actual: `CHECK=0 | O0=59 | O2=59` (`r2 == 31`, `r3 == 31`, `(31*100 + 31) & 0xFF == 59`).
  - `luna dump --emit llvm` confirms `simd_scan_hdr_0` emits `%sc_eq = icmp eq <16 x i8> %sc_vec, zeroinitializer`, completely dropping both `i > 0 and b == 65` and `i == 5`!
- **Repro B (`w66_2b`)**:
  - Expected exit code: `0` (`r1 == 3`, `r2 == 3`)
  - Actual: `CHECK=0 | O0=34 | O2=34` (`r1 == 31`, `r2 == 3`, `31 + 3 == 34`).
- **Repro C (`w66_2c`)**:
  - Expected exit code: `3`
  - Actual: `CHECK=0 | O0=31 | O2=31`.

## Recommended Fix
1. **Symbolic index cursor**: Introduce a dedicated `EvalVal::Index { offset: i64 }` (parallel to `EvalVal::Ptr { base_id, offset }`) for `CursorKind::Index` instead of concrete `EvalVal::Int { bits: 0 }`. Permit only `base + Index(k)` (yielding `Ptr { base_id, offset: k }`), `Index(k) + const` / `Index(k) - const`, and `len - Index(k)` (yielding `RemMinus(k)`). Any other operation or comparison involving `Index(k)` (such as `i == 5`, `i > 0`, `i % 2`) MUST return `EvalFlow::Event` (or `Bail`), disqualifying SIMD fast-scan.
2. **Respect `depended_on_rem` in all modes**: If `eval.depended_on_rem` is `true` for a probed path, it CANNOT be classified into `continue_set` (Mode 1, line 2275) nor accepted as an unconstrained `PrefixRule` (Mode 2, line 2470), because the behavior at `rem != probe_rem` is unproven.
3. **Proper sign-extension in `eval_unary_conv`**: For `PrimitiveConvert` and `TryIntegerConvert` (and `IntegerRepresentation`) when source `signed == true` and `dst_w > src_w`, sign-extend from `src_w` to `dst_w` (e.g. `mask_width(sign_extend(bits, src_w) as u128, dst_w)`). For `TryIntegerConvert`, also check range bounds rather than unconditionally returning `OptionalPresent`. For `SymByte`/`SymBits`, bail (`EvalFlow::Event`) when signed widening is requested unless symbolic sign bits are tracked.
4. **Harden `verify_inner_self_loop_skip`**: Reject unknown `CallDirect` targets (only allow proven-pure intrinsics) and verify the actual skip condition/step rather than mere presence of `0x8080_8080_8080_8080`.
