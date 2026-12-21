# Issue 0169: SIMD Byte-Scan (`scan_loop_emit`) & SWAR Digit-Chunk (`digit_chunk_emit`) Lifters Ignore `Slice<u8>`/`str` Length — 100%-Safe Out-of-Bounds Memory Read, Secret Leak & `SIGSEGV`

- **Severity**: **Sev-0** (100%-Safe Memory Safety Violation: Arbitrary Out-of-Bounds Stack/Heap Read, Bounds-Check Elimination, Secret Leakage & `SIGSEGV` at `-O0` and `-O2`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` on `sound/fixes@24b55826` (`luna-s1-wave13`, `--sysroot library-s1-wave13`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/scan_loop_emit.rs`:
    - `build_probe_env` (`lines 2684-2720`) — blindly seeds **every** `Slice<u8>` local's length field as `EvalVal::RemMinus(0)` (aliasing it with the loop bound `l_loc`), without proving `l_loc <= s.raw_len`!
    - `emit_cursor_block_guard` (`lines 3324-3361`) — guards `<16 x i8>` SIMD loads strictly on `i <= l_loc && l_loc - i >= 16`, **never loading or checking `s.raw_len`** (field 1 of `Slice<u8>`), affecting Mode 1 (`emit_first_event_simd_loop`) AND Mode 2 (`emit_three_table_simd_loop`, `emit_bounded_history_simd_loop`)!
    - `emit_cursor_has_byte` (`lines 3448-3476`) — likewise checks only `i < l_loc` without `s.raw_len`!
  - `compiler/fcu_iir/src/digit_chunk_emit.rs`:
    - `analyze_digit_chunk_loop` (`lines 1558-1594`) — blindly seeds **every** `Slice<u8>` local's length field as `DVal::RemMinus(0)` and every `str` local as unbounded `DVal::Ptr`!
    - `DigitLoopEval::eval_inst` (`lines 845-860`) — hardcodes `"str_len" => DVal::RemMinus(0)` and `"str_byte" | "str_get_byte" => OptionalPresent(byte0)`, unconditionally assuming `0 < s.byte_length()` regardless of `s`'s actual length!
    - `emit_digit_cursor_guard_8` (`lines 2128-2189`) — guards unaligned 8-byte `load i64` strictly on `i <= l_loc && l_loc - i >= 8`, **never loading or checking `s.raw_len` (for `Slice<u8>`) or `s.len` (field 1 of `str` `{ ptr, i64 }`)**!
    - Secondary bug in `DigitLoopEval::eval_const_term` (`lines 1319-1324`) — `BigIntData.limbs` are `SmallVec<[u32; 4]>` (32-bit limbs), but line 1322 takes only 2 limbs and shifts by `i * 64` instead of `i * 32`, corrupting any `ValInt` constant `>= 2^32`!

---

## 1. Authoritative Specification Citations

1. `docs/program-verification/safety.md` & Flurry Safe Memory Contract:
   - Safe Flurry code (containing zero `unsafe` blocks) must never perform out-of-bounds memory reads or dereference dangling/null pointers.
2. `library/builtin/mem/slice.fl:1204-1211` (`Slice<T>.get`):
   - `Slice.get(index)` explicitly bounds-checks `if index >= self.raw_len.* { return null; }` before reading memory.
3. `library/builtin/text/bytes.fl:48` (`TextBytes.byte` on `str`):
   - `str.byte(index)` returns `?u8` (`null` whenever `index >= self.byte_length()`).
4. Optimization soundness contract (`AGENTS.md` §1):
   - Backend loop lifters (`scan_loop_emit`, `digit_chunk_emit`) must strictly preserve observable scalar semantics, including all bounds checks and early `null` exits when an index cursor's upper bound `limit_n` exceeds the indexed `Slice<u8>` or `str`'s actual length.

---

## 2. Minimal Self-Contained Repros (ALL 100% Safe — Zero `unsafe`)

### Repro A (`scan_loop_emit.rs`): 4-byte `Slice<u8>` subslice read 12 bytes out of bounds (`O0=16 | O2=16`, expected `4`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w44/w44_2d_scan_live.fl`:
```flurry
use std.prelude.*;

fn find_x_get(s: Slice<u8>, limit_n: usize) -> usize {
    var i: usize = 0;
    while i < limit_n {
        let b: u8 = s.get(i) match {
            p? => p,
            null => break,
        };
        if b == 120 {
            break;
        }
        i = i + 1;
    }
    i
}

fn main() -> i32 {
    let arr: Array<u8, 20> = [
        97, 97, 97, 97, 97, 97, 97, 97,
        97, 97, 97, 97, 97, 97, 97, 97,
        120, 97, 97, 97,
    ];
    let full: Slice<u8> = arr.as_slice();
    let sub: Slice<u8> = full.slice(0, 4) match {
        x? => x,
        null => return 1,
    };
    -- Expected: sub.len() == 4 => s.get(4) == null => MUST return 4!
    -- Actual (BUG): SIMD scan reads 16 bytes OOB past sub and returns 16!
    find_x_get(sub, 16).as(i32)
}
```

### Repro B (`scan_loop_emit.rs`): Idiomatic two-slice loop `while i < s1.len() { s2.get(i)... }` reads 14 bytes past `s2` (`O0=16 | O2=16`, expected `2`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w44/w44_2f_scan_two_slices.fl`:
```flurry
use std.prelude.*;

fn find_in_s2_bounded_by_s1(s1: Slice<u8>, s2: Slice<u8>) -> usize {
    let n: usize = s1.len();
    var i: usize = 0;
    while i < n {
        let b: u8 = s2.get(i) match {
            p? => p,
            null => break,
        };
        if b == 120 {
            break;
        }
        i = i + 1;
    }
    i
}
```
With `s1.len() == 20` and `s2.len() == 2`, returns **`16`** instead of **`2`** at both `-O0` and `-O2`!

### Repro C (`scan_loop_emit.rs`): 100%-safe `SIGSEGV` (`139`) on empty `Vec<u8>.with_capacity(0).as_slice()`
Saved at `tmp/formals/deep-audit/round-84a05d05/w44/w44_2e_scan_empty_segv.fl`:
```flurry
use std.prelude.*;

fn find_x_get(s: Slice<u8>, limit_n: usize) -> usize {
    var i: usize = 0;
    while i < limit_n {
        let b: u8 = s.get(i) match {
            p? => p,
            null => break,
        };
        if b == 120 {
            break;
        }
        i = i + 1;
    }
    i
}

fn main() -> i32 {
    var v: Vec<u8> = Vec<u8>.with_capacity(0usize);
    let sl: Slice<u8> = v.as_slice();
    -- Expected: sl.len() == 0 => s.get(0) == null => MUST return 0!
    -- Actual (BUG): loads 16 bytes from dangling align ptr 0x1 -> SIGSEGV (139)!
    find_x_get(sl, 16).as(i32)
}
```

### Repro D (`digit_chunk_emit.rs`): 4-byte `str` slice `"1234"` leaks OOB bytes `"9999"` and returns `12349999` (`O0=99 | O2=99`, expected `42`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w44/w44_1k_digit_str_oob.fl`:
```flurry
use std.prelude.*;

fn parse_str_digits(s: str, limit_n: u64) -> u64 {
    var i: u64 = 0;
    var acc: u64 = 0;
    while i < limit_n {
        let b: u8 = s.byte(i) match {
            v? => v,
            null => break,
        };
        if b < 48 or b > 57 {
            break;
        }
        acc = acc.wrapping_mul(10).wrapping_add((b - 48).as(u64));
        i = i + 1;
    }
    acc
}

fn main() -> i32 {
    let full: str = "12349999xxxx";
    let sub: str = full.slice(0, 4) match {
        x? => x,
        null => return 1,
    };
    -- Expected: sub == "1234" (len 4) => s.byte(4) == null => v == 1234 (exit 42)!
    -- Actual (BUG): SWAR digit_chunk_emit reads 8 bytes OOB => v == 12349999 (exit 99)!
    let v: u64 = parse_str_digits(sub, 8);
    if v == 1234 { return 42; }
    if v == 12349999 { return 99; }
    2
}
```

### Repro E (`digit_chunk_emit.rs`): Two-`str` loop `while i < s1.byte_length() { s2.byte(i)... }` leaks OOB bytes past `s2` (`O0=99 | O2=99`, expected `42`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w44/w44_1l_digit_two_strs.fl`.

---

## 3. Observed vs Expected Output & Generated LLVM IR

Commands run against `tmp/formals/deep-audit/luna-current` (`sound/fixes@24b55826`) with `--sysroot tmp/formals/deep-audit/library-s1-wave13`:

| Repro | Expected | Actual `-O0` | Actual `-O2` |
|---|---|---|---|
| `w44_2d_scan_live.fl` | `4` | **`16`** (12-byte OOB read!) | **`16`** (12-byte OOB read!) |
| `w44_2f_scan_two_slices.fl` | `2` | **`16`** (14-byte OOB read!) | **`16`** (14-byte OOB read!) |
| `w44_2e_scan_empty_segv.fl` | `0` | **`139` (`SIGSEGV`!)** | `0` (UB folded / O0-vs-O2 divergence!) |
| `w44_1k_digit_str_oob.fl` | `42` (`v==1234`) | **`99`** (`v==12349999` OOB leak!) | **`99`** (`v==12349999` OOB leak!) |
| `w44_1l_digit_two_strs.fl` | `42` (`v==1234`) | **`99`** (`v==12349999` OOB leak!) | **`99`** (`v==12349999` OOB leak!) |

Actual emitted LLVM IR for `find_x_get` (`w44_2d_scan_live.fl`, `--opt-level 0`):
```llvm
simd_scan_hdr_0:
  %sc_i = load i64, ptr %local_2, align 8
  %sc_len = load i64, ptr %local_1, align 8      ; <-- `limit_n`, NEVER `s.raw_len`!
  %sc_ord = icmp ule i64 %sc_i, %sc_len
  %sc_rem = sub i64 %sc_len, %sc_i
  %sc_ge16 = icmp uge i64 %sc_rem, 16
  %sc_ok = and i1 %sc_ord, %sc_ge16              ; <-- `s.raw_len` (field 1 of %local_0) is NEVER loaded!
  %sc_sp = getelementptr inbounds nuw { i64, i64 }, ptr %local_0, i32 0, i32 0
  %sc_saddr = load i64, ptr %sc_sp, align 8
  %sc_base = inttoptr i64 %sc_saddr to ptr
  %sc_bptr = getelementptr i8, ptr %sc_base, i64 %sc_i
  br i1 %sc_ok, label %simd_scan_vec_1, label %simd_scan_scalar_4

simd_scan_vec_1:
  %sc_vec = load <16 x i8>, ptr %sc_bptr, align 1  ; <-- 16-byte OOB load!
```
Similarly, `parse_str_digits` (`w44_1k_digit_str_oob.fl`) emits `digit_chunk_hdr_0` checking only `limit_n - i >= 8` and executing `%dc_w = load i64, ptr %dc_cp, align 1` without ever inspecting `s.len` (field 1 of `{ ptr, i64 }`).

---

## 4. Formal Z3 Proof

Script: `tmp/formals/deep-audit/round-84a05d05/w44/verify_w44_soundness.py`:
- **`[PASS 1 - 0169 SIMD/SWAR OOB Read SAT]`**: `i=0, buf_len=0, limit_n=16` satisfies `emitted_guard_ok = (i <= limit_n && limit_n - i >= 16)` while violating `in_bounds_16 = (i <= buf_len && buf_len - i >= 16)`.
- **`[PASS 2 - 0169 Fixed Guard min(limit_n, buf_len) UNSAT]`**: Bounding the guard by `eff_len = umin(limit_n, buf_len)` proves OOB reads are `UNSAT` over all 64-bit `(i, limit_n, buf_len)`.
- **`[PASS 3 - 0169 ValInt u32-limb shift bug SAT]`**: `limb1 != 0` proves `limb0 | (limb1 << 64) != limb0 | (limb1 << 32)`.

---

## 5. Root Cause Analysis

1. **Forged buffer-length aliasing during symbolic probing**:
   - Both `scan_loop_emit.rs:2708-2714` and `digit_chunk_emit.rs:1575-1581` initialize **every** loop-invariant `Slice<u8>` local's `raw_len` field to `RemMinus(0)` — the exact same symbolic value assigned to the `while i < l_loc` upper bound `l_loc` — without checking that `l_loc` is actually equal to or `<=` that specific slice's `raw_len`.
   - `digit_chunk_emit.rs:845-860` goes even further for `str`, unconditionally returning `RemMinus(0)` for `str_len` and `OptionalPresent(byte0)` for `str_byte` / `str_get_byte`, completely erasing `str`'s runtime length check!
2. **Missing buffer-length clamp in emitted SIMD/SWAR pre-loop guards**:
   - `scan_loop_emit.rs:3324-3361` (`emit_cursor_block_guard`) and `3448-3476` (`emit_cursor_has_byte`) and `digit_chunk_emit.rs:2128-2189` (`emit_digit_cursor_guard_8`) compute `rem = l_loc - i` using ONLY `l_loc`, ignoring `Slice<u8>`'s field 1 (`raw_len`) and `str`'s field 1 (`byte_length`).
3. **Secondary `ValInt` limb bug (`digit_chunk_emit.rs:1320-1324`)**:
   - `BigIntData.limbs` stores 32-bit `u32` limbs (`semantic_pool/src/term.rs:326`), yet `eval_const_term` iterates `take(2)` and shifts by `i * 64` instead of iterating `take(4)` and shifting by `i * 32`.

---

## 6. Recommended Fix

1. **Always clamp the effective upper bound against the actual buffer length at runtime** in `emit_cursor_block_guard`, `emit_cursor_has_byte` (`scan_loop_emit.rs`), and `emit_digit_cursor_guard_8` (`digit_chunk_emit.rs`):
   - For `BufferBase::SliceLocal(s_loc)` / `DigitBufferBase::SliceLocal(s_loc)`: load `s_len` from field `1` of `s_loc`, compute `eff_len = select (l_val <= s_len) l_val s_len` (`umin(l_val, s_len)`), and check `i_val <= eff_len && (eff_len - i_val) >= 16` (or `>= 8` / `i_val < eff_len`). When `s_len < l_val`, the fast SIMD/SWAR loop stops safely at `s_len` and falls back to the exact original scalar loop so `s.get(i)` / `s[i]` returns `null` or traps at the exact scalar offset!
   - For `DigitBufferBase::StrLocal(s_loc)`: extract `s_len` from field `1` of `str` `{ ptr, i64 }` (converting to `idx_ty` if 32-bit), compute `eff_len = umin(l_val, s_len)`, and guard on `i_val <= eff_len && (eff_len - i_val) >= 8`.
   - Furthermore, for `PureBreakFastPath` (`scan_loop_emit.rs:2373-2390`) where the original scalar loop is bypassed on `break`, do NOT take `PureBreakFastPath` (or fall back to the scalar loop on exit when `i == eff_len && eff_len < l_val`) unless `s_len >= l_val` or the `null`/OOB exit behavior is proven identical to `break`!
2. **Fix `DigitLoopEval::eval_const_term` (`digit_chunk_emit.rs:1320-1324`)**: decode `BigIntData` using 4×32-bit limbs (`take(4)` with `<< (i * 32)` and proper `checked` overflow check, matching `fcu_ptc/src/integer.rs:50-72`).
