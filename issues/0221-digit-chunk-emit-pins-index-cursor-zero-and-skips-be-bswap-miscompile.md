# Issue 0221: `digit_chunk_emit.rs` Pins Index Cursor to Concrete `0` (Silently Skipping `i == 4` / `i > 0` Breaks) and Omits Big-Endian `bswap`

- **Severity**: Sev-0 (Silent miscompilation of decimal-parsing loops at **both `-O0` and `-O2`**; reversed digit accumulation on big-endian targets)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f3f11dc9`, `7bbd8996`. Originally: Open on `dev@ba924ba9` (`luna-s1-wave18`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/digit_chunk_emit.rs`:
    - lines 1559–1570 (`analyze_digit_chunk_loop`: initializes `DigitCursorKind::Index` cursor `c` to concrete `DVal::Int { bits: 0 }` instead of a symbolic index value)
    - line 1891 (`emit_digit_chunk_swar_loop`: emits `load i64, ptr %dc_cp, align 1` without byte-swapping on big-endian targets despite the doc comment on line 14)

## Authoritative Semantics (`docs/`)
- `docs/control-flow/loops.md`: Decimal-parsing `while` loops must preserve exact per-iteration loop-index (`i`) checks and exit offsets. The 8-digit SWAR pre-loop (`digit_chunk_hdr`) is an as-if optimization and must never alter parsed values or consumed byte counts.

## Root Cause Analysis

1. **Index cursor pinned to concrete `0` (`digit_chunk_emit.rs:1559-1570`)** — exact counterpart to Issue `0213` in `scan_loop_emit.rs`:
   ```rust
   DigitCursorKind::Index { cursor: c, len: l, idx_bits, .. } => {
       init_locals[c.index()] = DVal::Int {
           bits: 0,
           width: idx_bits,
           signed: false,
       };
       init_locals[l.index()] = DVal::RemMinus(0);
   ```
   Because `i` is probed at concrete `0`, any fixed-width or position-dependent break inside a digit-accumulation loop — such as `if i == 4usize { break; }` (parsing a 4-digit year from `"20261215"`) or `if i > 0usize and b == 57u8 { break; }` — evaluates assuming `i == 0` (`false`). `analyze_digit_chunk_loop` therefore certifies the loop for the 8-digit SWAR pre-loop (`digit_chunk_hdr`), which consumes all 8 digits in one `acc * 100_000_000 + chunk8` step, silently returning `(20261215, 8)` instead of `(2026, 4)`!

2. **Missing big-endian `bswap` (`digit_chunk_emit.rs:14, 1891`)**:
   Line 14 documents `Unaligned load i64, ptr p, align 1 (byte-swapped on big-endian targets)`, and lines 1930–1960 assume little-endian byte ordering (lowest byte in bits `0..8` multiplied by `10`, `100`, `10000`). However, line 1891 emits `let w = self.sink.build_load_aligned(i64_ty, chunk_ptr, 1, "dc_w");` unconditionally without checking `self.target_is_little_endian()` or emitting `@llvm.bswap.i64`, causing big-endian targets (`powerpc64`, `s390x`, `mips64`, `sparc64`) to accumulate every 8-digit chunk in reverse byte order (`"10679268"` -> `86297601`)!

## Formal Verification (Z3 SMT Proof)
Script: `tmp/formals/deep-audit/round-84a05d05/w69_wave9/verify_w69_soundness.py`
```text
[PASS] 0221 Part A (concrete i=0): SAT witness i=4, b='0' (exact=break, probe=accumulate)
[PASS] 0221 Part B (BE missing bswap): SAT witness digits='10679268' -> exact=10679268, be_buggy=86297601
```

## Minimal Self-Contained Repro
File: `tmp/formals/deep-audit/round-84a05d05/w69_wave9/w69_1d_digit_chunk_index_zero_live.fl`
```flurry
^attrs.compilation.inline_never
pub fn parse_4_digits(s: str) -> Tuple<u64, usize> {
    let base = s.ptr();
    let len = s.len();
    var i: usize = 0usize;
    var acc: u64 = 0u64;
    while i < len {
        let b = unsafe { base.padding_add(i).* };
        if b < 48u8 or b > 57u8 { break; }
        if i == 4usize { break; }
        acc = acc *% 10u64 +% (b - 48u8).as(u64);
        i = i + 1usize;
    }
    (acc, i)
}

^attrs.compilation.inline_never
pub fn parse_stop_on_9_after_0(s: str) -> Tuple<u64, usize> {
    let base = s.ptr();
    let len = s.len();
    var i: usize = 0usize;
    var acc: u64 = 0u64;
    while i < len {
        let b = unsafe { base.padding_add(i).* };
        if b < 48u8 or b > 57u8 { break; }
        if i > 0usize and b == 57u8 { break; }
        acc = acc *% 10u64 +% (b - 48u8).as(u64);
        i = i + 1usize;
    }
    (acc, i)
}

pub fn main() -> i32 {
    let (v1, n1) = parse_4_digits("20261215");
    let (v2, n2) = parse_stop_on_9_after_0("12394567");
    if v1 == 2026u64 and n1 == 4usize and v2 == 123u64 and n2 == 3usize {
        0
    } else {
        (n1 * 10usize + n2).as(i32)
    }
}
```

## Exact Observed vs Expected Output
Command run against `tmp/formals/deep-audit/luna-s1-wave18 --sysroot tmp/formals/deep-audit/library-s1-wave18`:
- **Expected**: Exit code `0` (`v1 == 2026, n1 == 4, v2 == 123, n2 == 3`).
- **Actual**: **`CHECK=0 | O0=88 | O2=88`** (`n1 == 8, n2 == 8` — both functions silently consumed all 8 digits!).
- `luna dump --emit llvm` confirms `digit_chunk_hdr_0`, `load i64, ptr %dc_cp, align 1`, and `%dc_mul = mul i64 %dc_acc, 100000000` are emitted for both functions.

## Recommended Fix
1. Introduce a symbolic `DVal::Index { offset: i64, width: u32 }` for `DigitCursorKind::Index` instead of concrete `DVal::Int { bits: 0 }`. Permit ONLY `base + Index(k)` (yielding `Ptr`/`Addr`), `Index(k) + const`, and `len - Index(k)` (yielding `RemMinus(k)`). Any comparison, branch, or arithmetic inspecting `Index(k)` (such as `i == 4`, `i > 0`, `i % 2`) MUST return `DFlow::Bail`.
2. In `emit_digit_chunk_swar_loop` (line 1891): when `!self.target_is_little_endian()`, byte-swap `w` via `@llvm.bswap.i64` (or disable `digit_chunk_emit` on big-endian targets until `bswap` is wired).
