# High-Performance Systems Patterns

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/style/performance-patterns.md)

This guide distills production systems-optimization patterns developed across `packages/json_kit`, `packages/simd`, and `library/std`. The unifying engineering principle is straightforward: **eliminate abstraction overhead at compile time, keep hot state inside register-promoted raw cursors, drive the data plane with SWAR and SIMD throughput, and protect both safety and instruction-cache density through tight `unsafe` boundaries and cold slow-path isolation.**

---

## 1. Register-Promoted Raw Cursors

General-purpose abstractions—such as byte-by-byte `ByteWriter` traits, step-by-step `?Token` iterators, or repeated high-level container `push` calls—introduce redundant bounds checks, repeated length write-backs, and indirect calls inside tight inner loops. When throughput matters, build a compact, concrete, non-generic raw cursor structure that keeps its hot state (`cur`, `end`, `base`) live in registers.

### 1.1 Output Side: `JsonRawSink` and Comptime Specialization (`packages/json_kit/src/writer.fl`)

Keep public encoder signatures generic over `W :- ByteWriter` for ecosystem compatibility, then dispatch statically to a specialized raw cursor via `inline if Type.predicates.eq(W, JsonRawSink)`:

```flurry
pub struct JsonRawSink {
    cur: usize,        -- Hot field: current write pointer (register-resident)
    end: usize,        -- Hot field: end-of-capacity address
    base: usize,       -- Buffer base address (read only on length sync or grow)
    owner_ptr: usize,  -- Backing Vec header pointer (slow-path grow only)
    alloc_ptr: usize,
    alloc_kind: u8,
    last_err: u8,
}

pub fn write_bool_fast(val: bool, out: *W) -> !W.as(ByteWriter).Err void
where
    W :- ByteWriter,
{
    inline if Type.predicates.eq(W, JsonRawSink) {
        -- Instantiated exclusively for JsonRawSink; dead-eliminated for other writers
        out.write_bool_unaligned(val)!;
    } else {
        let text = if val { "true" } else { "false" };
        out.write_str(text)!;
    }
}
```

Key design mechanics:

- **Deferred length write-back**: The hot path advances only `cur`. When encoding finishes, a single `sink.sync_len(vec)` commits the final length back to the owning `Vec<u8>`, eliminating per-byte writes to `Vec.len` and their associated memory-aliasing barriers.
- **Zero-cost generic specialization**: Because `inline if Type.predicates.eq(W, JsonRawSink)` resolves at instantiation time, the non-matching branch is completely pruned—ordinary `ByteWriter` implementations work unchanged with zero runtime branch overhead, while `Vec<u8>` serialization enters the register-cursor fast path directly.

### 1.2 Input Side: `JsonRawReader` Single-Pass Streaming Cursor (`packages/json_kit/src/reader.fl`)

Represent input buffers as a compact three-word value type:

```flurry
pub struct JsonRawReader {
    base: usize,
    pos: usize,
    end: usize,
}
```

Design properties:

- **Single upfront UTF-8 validation**: Validate UTF-8 once at the entry boundary rather than re-validating substrings inside nested recursive calls, eliminating $O(\text{depth})$ redundant scans.
- **Direct value decoding**: Bypass intermediate DOM trees and per-token `Slice` or `?u8` wrappers, decoding bytes directly into target Flurry values in a single pass.
- **Zero-copy cursor pass-through across fixed Tier 2 signatures**: When crossing a fixed protocol interface such as Tier 2 `Deserialize.deserialize(Slice<u8>)`, use a dedicated zero-copy cursor carrier (such as `JsonCursorAlloc`) detected via `inline if Type.predicates.eq(A, CursorAlloc)` to thread cursor position without copying, while falling back transparently for ordinary hand-written implementations.

---

## 2. Comptime SWAR `u64` Framing and Lookup Tables (LUTs)

Flurry's `pure comptime fn` computes protocol constants, quoted field keys, delimiters, and bitmasks entirely at compile time, reducing runtime framing to a handful of unaligned 64-bit loads and stores.

### 2.1 Comptime-Baked 64-Bit Structural Frames (Glaze / Sonic-rs Style)

For statically known textual frames—such as JSON keys (`,"fieldName":`), common HTTP header names, or fixed CSV/TOML delimiters:

1. **Compile-time word and mask packing**: Inside a `pure comptime fn`, pack `prefix + "\"" + wire_key + "\":"` into 1–3 little-endian `u64` constant words (`pack_baked_key_word`) paired with their corresponding valid-byte masks (`pack_baked_key_mask`).
2. **Serialization hot path**: Once spare capacity `>= 8` (or `>= 16`) is verified, emit the entire key frame in a single unaligned 64-bit store (`builtin.mem.raw_write_unaligned<u64>(dst, WORD)`) and advance `cur += exact_len`.
3. **Optimistic speculative deserialization**: Predict that incoming fields appear in declaration order. Load 8 bytes with `raw_read_unaligned<u64>(p)` and test `bit_and(actual, MASK) == WORD`. On a match, skip lexing and string comparison completely and decode the field value directly; on a mismatch, fall back seamlessly to the general out-of-order key parser, preserving 100% protocol completeness.

```flurry
-- Compile-time little-endian word packing for up to 8 bytes of a static wire key
pure comptime fn pack_baked_key_word(comptime bytes: str, comptime offset: usize) -> u64 {
    var word: u64 = 0u64;
    var i: usize = 0usize;
    while i < 8usize and offset + i < bytes.len() {
        word = bit_or(word, bytes.byte_at(offset + i).as(u64) << (i * 8usize).as(u32));
        i = i + 1usize;
    }
    word
}

-- Conceptual pattern for optimistic comptime-baked key prediction
inline fn try_consume_baked_key_8(
    reader: *JsonRawReader,
    comptime WORD: u64,
    comptime MASK: u64,
    comptime EXACT_LEN: usize,
) -> bool {
    return false while reader.remaining() < 8usize;
    let actual = unsafe { builtin.mem.raw_read_unaligned<u64>(reader.pos.*) };
    return false while bit_and(actual, MASK) != WORD;
    reader.pos.* = reader.pos.* + EXACT_LEN;
    true
}
```

### 2.2 Static Lookup Tables Eliminating Character-Classification Branches

Replace chained character comparisons (`if b == ... or b == ...`) with compact 256-byte or 128-byte `static Array<u8, N>` tables:

| Table | Size | Purpose & Payoff |
| --- | --- | --- |
| `SCAN_CLASS_LUT` | `Array<u8, 256>` | Single indexed load classifies structural delimiters, digit starts, keyword prefixes, whitespace, and illegal bytes |
| `ESC_CHAR_LUT` | `Array<u8, 128>` | Single table lookup fetches the two-byte escape code, written with one `raw_write_unaligned<u16>` (`\n`, `\"`, etc.) |
| `DIGITS_200` (Jeaiii style) | `Array<u8, 200>` | Emits two ASCII digits per lookup during integer formatting, halving division operations |

```flurry
-- Single indexed lookup replaces a multi-branch character classifier
inline fn classify_byte(b: u8) -> u8 {
    SCAN_CLASS_LUT[b.as(usize)]
}
```

---

## 3. Single Upfront Reserve and Buffer Reuse

Whenever output size is fixed or bounded from above, collapse per-field capacity checks into a single upfront reservation:

1. **Comptime worst-case byte budgets**: For structs composed of fixed-width scalar fields (`bool`, integers, floating-point values) and unescaped static keys, compute the exact worst-case byte length at compile time via a helper such as `pure comptime fn struct_fixed_total_budget(...)`.
2. **One `ensure_spare`, register-only pointer advance**: Reserve once at entry (`sink_ensure_spare(out, TOTAL_BUDGET)`) to obtain a local register pointer `var p: usize = dst;`. Write every key and field directly through `p`, increment `p`, and commit `sink.cur` once at the end.
3. **Provide `*_into` reuse APIs**: Alongside allocating convenience entry points (`to_json_vec`, `to_json_string`), always expose buffer-reusing variants such as `to_json_into(value, out: *Vec<u8, ...>)` so server and pipeline hot loops run with zero steady-state heap allocations:

   ```flurry
   -- Steady-state zero-allocation loop reusing a single caller buffer
   var scratch = Vec<u8>.with_capacity(4096usize);
   for record in batch {
       scratch.clear();
       to_json_into(record.ref, scratch.ref)!;
       transport.send_frame(scratch.as_slice())!;
   }
   ```

4. **Audited `String.from_utf8_unchecked`**: When an encoder path statically guarantees that every emitted byte is valid ASCII/UTF-8 (for example, formatted digits, pre-validated `str` slices, and ASCII structural tokens), construct the final `String` inside a narrow `unsafe` block using `String.from_utf8_unchecked` to skip a redundant whole-string UTF-8 scan, and document the exact invariant in an inline comment:

   ```flurry
   -- SAFETY: `encode_json_into` emits only ASCII structural tokens, ASCII numbers,
   -- and bytes copied verbatim from validated UTF-8 `str` inputs.
   unsafe { String.from_utf8_unchecked(buf) }
   ```

---

## 4. Speculative SIMD/SWAR Fast Paths and Cold Slow-Path Isolation

Optimal algorithms depend strongly on input length. Launching a 64-byte AVX-512 loop for a 10-byte string wastes setup latency, while inlining rare error or escape logic into hot loops bloats instruction caches and increases register spills.

### 4.1 Hybrid Threshold Dispatch: Inline SWAR for Short Inputs, SIMD for Long Inputs

As applied in string escape scanning and `memchr` (`packages/json_kit/src/writer.fl` and `packages/simd/src/bytes_impl.fl`):

| Input Length Regime | Selected Kernel | Key Technique |
| --- | --- | --- |
| Short (`< 64B` or first `256B`) | Inline 8-byte SWAR | Mycroft / Lemire bitmasks; locate first special byte via `m.trailing_zeros().as(usize).wrapping_shr(3u32)` |
| Clean short strings with guaranteed spare (`len * 6 + 16`) | Speculative store-then-check | Unaligned 8-byte load + store first, then test `swar_escape_mask(w) == 0u64`; rewind only on rare escape hits |
| Long (`>= 64B` / `>= 256B`) | Comptime-dispatched SIMD | `inline if x86.has_avx512bw()` / `x86.has_avx2()` / `x86.has_sse2()` + portable scalar tail loop |

- **Short inputs (`< 64B` or the first `256B`)**: Process inline with 8-byte SWAR bit masks (Mycroft / Lemire techniques) with zero call overhead. When a special byte is detected, locate its exact byte offset in one step using `m.trailing_zeros().as(usize).wrapping_shr(3u32)`.
- **Speculative store-then-check**: When output headroom is guaranteed (such as `len * 6 + 16` bytes), perform `raw_read_unaligned<u64>` followed immediately by `raw_write_unaligned<u64>` to copy 8 bytes, then check `swar_escape_mask(w) == 0u64`. Clean strings—the overwhelming common case—advance 8 bytes immediately; rare escape bytes rewind to the exact offending offset and overwrite with the escaped sequence.
- **Long inputs (`>= 64B` / `>= 256B`)**: Dispatch statically at compile time via `inline if x86.has_avx512bw()`, `inline if x86.has_avx2()`, and `inline if x86.has_sse2()` to matching vector kernels, always retaining a portable scalar tail loop.
- **Direct vector intrinsics for register residency**: Inside SIMD hot loops, invoke the `std.asm.X86` vector intrinsics directly (whose raw `'intrinsic` definitions live inside `std`'s centralized binding layer) to produce `Array<u8, 16>`, `Array<u8, 32>`, or `Array<u8, 64>` values in vector registers rather than routing them through intermediate by-value `Array<u8, 64>` wrapper functions that trigger stack spills.

```flurry
-- Inline 8-byte SWAR speculative store-then-check pattern for JSON string escaping
inline fn copy_string_swar_chunk(src: usize, dst: usize) -> usize {
    let word = unsafe { builtin.mem.raw_read_unaligned<u64>(src) };
    unsafe { builtin.mem.raw_write_unaligned<u64>(dst, word) };
    let mask = swar_escape_mask(word);
    if mask == 0u64 {
        return 8usize;
    }
    -- Exact byte offset of the first control, quote, or backslash byte
    mask.trailing_zeros().as(usize).wrapping_shr(3u32)
}
```

### 4.2 Cold Slow-Path Isolation

Move low-probability operations—buffer growth (`grow_slow`), escaped string decoding with `\uXXXX` and surrogate pairs (`read_string_escaped_slow`), OOM error reporting (`sink_report_oom`), and out-of-order key fallback—into separate out-of-line functions so the hot path remains small, branch-predictable, and low in register pressure:

```flurry
-- Hot path: a single unsigned subtraction and comparison decides the inline fast path
pub fn try_ensure(*self, additional: usize) -> usize {
    let cur = self.cur.*;
    if self.end.*.wrapping_sub(cur) >= additional {
        return cur;
    }
    self.grow_and_get(additional)
}
```

---

## 5. Branchless Dispatch and Zero-`libc` Algorithm / Syscall Discipline

- **Unsigned range folding**: Test ASCII digits with a single unsigned wrapping subtraction and comparison instead of two chained branches:

  ```flurry
  -- Recommended: single unsigned subtraction + single comparison
  inline fn is_ascii_digit(b: u8) -> bool {
      b.wrapping_sub(48u8) <= 9u8
  }

  -- Avoid: two separate range comparisons
  inline fn is_ascii_digit_branched(b: u8) -> bool {
      b >= 48u8 and b <= 57u8
  }
  ```

- **Pure Flurry high-throughput numeric kernels**: Avoid C `snprintf` and `strtod`, which carry locale state and cross-ABI call overhead. Use pure Flurry implementations of modern numeric algorithms: Jeaiii integer formatting, Schubfach / Dragonbox shortest round-trip `f64` formatting, and Eisel-Lemire 128-bit `f64` parsing.
- **Zero-`libc` syscall and allocator discipline**: On Linux x86-64, issue kernel operations (`mmap`, `mremap`, `clock_gettime`, `futex`, `read`, `write`) directly via `std.asm.X86.syscall0` through `syscall6`, guarded by `inline if` portable fallbacks for non-x86-64 targets. Default heap allocation is served directly by Flurry's pure segregated slab allocator (`MimAllocator` backed by `PageAllocator`) without linking `libc`.

---

## 6. Runtime-Dependent Allocators and Default-Allocator Zero-`AllocErr`

Every heap-allocating container, codec, and protocol entry point must accept Flurry's runtime-dependent allocator clause and use `std.mem.{DecideAllocErr, is_default_allocator, deliver_alloc}` rather than hardcoding a global allocator:

```flurry
use std.mem.{AllocErr, Allocator, DecideAllocErr, DefaultAllocator, Id, deliver_alloc};

pub fn encode_bytes(
    input: Slice<u8>,
) -> !DecideAllocErr(allocator) !CodecErr Vec<u8, .A = A, .allocator = allocator>
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    inline if Id<allocator> == Id<DefaultAllocator.default> {
        var out = deliver_alloc<allocator>(
            Vec<u8, .A = A, .allocator = allocator>.with_capacity(input.len()),
        );
        ...
        out
    } else {
        var out = Vec<u8, .A = A, .allocator = allocator>.with_capacity(input.len())!;
        ...
        out
    }
}
```

### Zero-Overhead Guarantees and Safety Boundaries

This allocator pattern delivers five concrete engineering properties:

1. **Zero container storage overhead on the default allocator**: When instantiated with `DefaultAllocator.default`, the container body stores no allocator pointer field—matching the compact memory layout of a bare growable vector `(ptr, len, cap)`.
2. **Zero `AllocErr` boilerplate on the default allocator**: When `Id<allocator> == Id<DefaultAllocator.default>`, `DecideAllocErr(allocator)` normalizes to the empty error row `[]`, so pure allocation APIs return `T` directly and fallible domain APIs return `!DomainErr T` (with out-of-memory handled via `deliver_alloc` invoking `builtin.control.runtime_abort()`). Custom and arena allocators automatically retain `![AllocErr]` or `![AllocErr, DomainErr]` so callers can recover cleanly from allocation failure.
3. **Instance-identity type safety**: Distinct runtime allocator instances—such as two separate `ArenaAllocator` locals—carry distinct `quote .allocator` identities in the type system, statically preventing cross-allocator transfers and mismatched deallocations.
4. **Structural precision specialization (Precision 0 + Precision 1+)**: In serialization and codec libraries, provide a Precision 0 generic blanket `impl` that bridges arbitrary user types, alongside Precision 1+ specializations that route primitives, `str`, `String`, `Vec`, `Slice`, and `?T` straight onto specialized zero-overhead fast paths:

   | Specialization Layer | Matching Targets | Purpose |
   | --- | --- | --- |
   | **Precision 0 (Blanket)** | Arbitrary user-defined `struct` / `enum` | Comptime field reflection and generic ecosystem coverage |
   | **Precision 1+ (Concrete / Parametric)** | Primitives, `str`, `String`, `Vec`, `Slice`, `?T` | Direct SWAR/SIMD writers, fixed-budget scalar formatting, zero-copy slice fast paths |

   This two-tier specialization layout lets every user type participate automatically without sacrificing throughput on leaf scalars, strings, or contiguous buffers.
5. **Allocator safety boundaries and reset / leak contracts (DR-0012)**:
   - `std.mem.Allocator` is a `pub unsafe trait`, and `RawBlock.from_raw_parts` is an `unsafe fn`. Authors of custom high-performance allocators assume memory exclusivity and alignment obligations explicitly via `unsafe impl Allocator`.
   - `Box.leak(self)` and `Box.into_raw(self)` return `&alloc *T`. Under `DefaultAllocator.default`, the returned pointer has immortal reachability and may freely escape across function boundaries and be mutated. Under scoped allocators such as a local `ArenaAllocator`, the pointer remains bounded by `alloc`'s lifetime—attempting to let it escape triggers compile error `E7306`:

     ```flurry
     -- Valid: leaking under DefaultAllocator.default produces an immortal pointer
     fn leak_global_config(cfg: Config) -> *Config {
         Box<Config>.new(cfg).leak()
     }

     -- Rejected (`E7306`): pointer leaked from a local ArenaAllocator cannot escape its scope
     fn bad_arena_escape(cfg: Config) -> !AllocErr *Config {
         var arena = ArenaAllocator.with_chunk_size(4096usize);
         let boxed = Box<Config, .A = ArenaAllocator, .allocator = arena.ref>.new(cfg)!;
         -- Compile error [E7306]: `&arena *Config` outlives `arena`
         boxed.leak()
     }
     ```

   - Bulk reclamation (`reset`, `reset_retain`, `rewind`) on `ArenaAllocator`, `PoolAllocator`, `ScratchAllocator`, `FixedBufferAllocator`, and `CursorAllocator` is designed for zero-overhead safe reset through HO-DOSL `outcomes kill(self.alloc_state_view())` paired with implicit container view dependency on `quote .allocator`. Until HO-DOSL allocator view wiring is complete, callers must invoke bulk reset inside an `unsafe` block only after verifying that every live container backed by that allocator has already been dropped:

     ```flurry
     -- Temporary unsafe gate until HO-DOSL allocator view wiring completes
     fn process_request(arena: *ArenaAllocator, payload: Slice<u8>) -> !AllocErr u64 {
         let summary = do {
             var buf = Vec<u8, .A = ArenaAllocator, .allocator = arena>.with_capacity(256usize)!;
             buf.extend_from_slice(payload)!;
             checksum(buf.as_slice())
             -- `buf` drops here at the end of the `do` block
         };
         -- SAFETY: all containers allocated from `arena` have been dropped above
         unsafe {
             arena.reset();
         }
         summary
     }
     ```
