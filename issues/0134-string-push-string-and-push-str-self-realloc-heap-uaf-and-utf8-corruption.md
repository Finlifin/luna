# Issue 0134: `String.push_string(s.ref)` and `String.push_str(s.as_str())` Self-Reallocation Heap UAF & UTF-8 Invariant Corruption

- **Severity**: **Sev-0 (Critical Memory-Safety & UTF-8 Invariant Soundness Bug)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` on `sound/fixes@99431fc7` (`luna-s1-w5`, `--sysroot library-s1-w5`)
- **Affected Subsystem**:
  - `library/std/string/string.fl` (`String.try_push_str` L281–293, `String.push_str` L295–307, `String.try_push_string` L309–328, `String.push_string` L330–345)
  - `library/std/collections/vec.fl` (`Vec<u8>.extend_from_raw` L580–599, `Vec<u8>.try_extend_from_str` L605–620)
  - `compiler/fcu_verify/src/memory_effects.rs` (missing intra-call `read(arg)` vs `kill(receiver.buffer())` overlap rejection when an argument view depends on the receiver buffer being killed by the same call)

## Authoritative `docs/` Citations
- `docs/resource-management/memory-views.md` & `docs/resource-management/memory-effects.md`: A safe call MUST NOT read memory through an argument whose backing allocation is freed by the callee's own `kill(...)` effect during the call.
- `library/std/string/string.fl` & `library/std/string/README.md`: `String` maintains the invariant that its buffer always contains valid UTF-8 bytes and all safe `String` methods are memory-safe.

## Summary
Calling **`s.push_string(s.ref)`** OR **`s.push_str(s.as_str())`** in 100% safe Flurry (zero `unsafe`) compiles with zero errors and triggers a **live heap use-after-free** whenever the append causes `self.bytes` to reallocate, copying freed heap garbage (including invalid UTF-8 bytes) into `s`:

1. **`String.try_push_string` (`string.fl:323–327`)**:
   ```flurry
   let other_len = other.len();
   return while other_len == 0usize;
   unsafe { self.bytes.extend_from_raw(other.as_bytes_addr(), other_len) }
   ```
   When `other` aliases `self` (`s.push_string(s.ref)`), `other.as_bytes_addr()` captures `old_addr` **before** `self.bytes.extend_from_raw` calls `self.reserve_slow(len, cap, count)` (`vec.fl:594`), which allocates a new buffer and **frees `old_addr`**. Line 597 then executes:
   ```flurry
   builtin.mem.copy_bytes_nonoverlapping(dst, src_addr, count);
   ```
   reading `count` bytes from the **freed** `old_addr` (and violating `copy_bytes_nonoverlapping` even when no realloc occurs if `src_addr` were ever overlapping)!

2. **`String.try_push_str` -> `Vec<u8>.try_extend_from_str` (`string.fl:292`, `vec.fl:605–620`)**:
   ```flurry
   let src_addr = unsafe { builtin.mem.ptr_addr(text.ptr()) }
   unsafe { self.extend_from_raw(src_addr, count) }
   ```
   When called as `s.push_str(s.as_str())`:
   - `s.as_str()` returns a temporary `&s.buffer() str`.
   - `fcu_verify` checks `E7302` for uses *after* the `kill(self.buffer())` call, so because the temporary `str` is not referenced after `s.push_str(...)` returns, `luna check` accepts the call with **0 errors** — even though `push_str` declares both `read(text)` and `kill(self.buffer())`!
   - Inside `try_extend_from_str`, `src_addr` is extracted from `text.ptr()` (= `old_addr`), `extend_from_raw` reallocates and **frees `old_addr`**, and `copy_bytes_nonoverlapping` copies **freed heap garbage** into `s`!

## Minimal Self-Contained Repros

### Repro 1: `s.push_string(s.ref)` (`t7_string_self_push_string.fl`)
```flurry
use std.prelude.*;

fn main() -> i32 {
    var s = String.from_str("ABCDEFGH");
    var i: i32 = 0;
    while i < 8 {
        s.push_string(s.ref);
        i = i + 1;
    }
    let sl = s.as_bytes();
    var bad: i32 = 0;
    var j: usize = 0usize;
    while j < sl.len() {
        let b = sl[j].*;
        if b < 65u8 or b > 72u8 {
            bad = bad + 1;
        }
        j = j + 1usize;
    }
    if bad > 0 { 99 } else { 0 }
}
```

### Repro 2: `s.push_str(s.as_str())` (`t8_string_self_push_str.fl`)
```flurry
use std.prelude.*;

fn main() -> i32 {
    var s = String.from_str("ABCDEFGH");
    var i: i32 = 0;
    while i < 8 {
        s.push_str(s.as_str());
        i = i + 1;
    }
    let sl = s.as_bytes();
    var bad: i32 = 0;
    var j: usize = 0usize;
    while j < sl.len() {
        let b = sl[j].*;
        if b < 65u8 or b > 72u8 {
            bad = bad + 1;
        }
        j = j + 1usize;
    }
    if bad > 0 { 99 } else { 0 }
}
```

## Exact Expected vs Actual Output
Commands run against `tmp/formals/deep-audit/luna-current` (`luna-s1-w5`) with `--sysroot tmp/formals/deep-audit/library-s1-w5 --cache-dir tmp/formals/deep-audit/cache-s1-w5`:

| Repro | Expected | Actual `check` | Actual `-O0` run | Actual `-O2` run |
|---|---|---|---|---|
| `t7_string_self_push_string.fl` | `0` (all bytes `'A'..'H'`, no UAF) or compile error | **exit 0** | **exit 99** (freed heap garbage copied into `String`!) | **exit 99** |
| `t8_string_self_push_str.fl` | `E7302` (aliasing `read(text)` + `kill(self.buffer())`) OR safe self-rebase returning `0` | **exit 0** | **exit 99** (freed heap garbage copied into `String`!) | **exit 99** |

## Formal Verification (Z3)
Modeled in `tmp/formals/deep-audit/round-84a05d05/w28/verify_w28_soundness.py`:
- `0134 String.push_string(s.ref) / push_str(s.as_str()) reads freed buffer`: **SAT** (`src_addr == old_addr`, `old_freed == True`, `new_addr != old_addr`).
- `0134 Fixed rebasing after reserve_slow never reads freed old buffer`: **UNSAT**.

## Root Cause & Recommended Fix
1. **Library fix (`library/std/collections/vec.fl` & `library/std/string/string.fl`)**:
   - In `Vec<u8>.try_extend_from_str` and `String.try_push_string` (and `Vec<u8>.extend_from_raw`): before calling `reserve_slow`, check whether `src_addr` lies within `[old_addr, old_addr +% len)` (and in `try_push_string`, check `self.as_bytes_addr() == other.as_bytes_addr()` or range containment!). If so, record `offset = src_addr - old_addr`, run `reserve_slow` first, then rebase `effective_src = self.raw_addr.* +% offset` before copying with `copy_bytes` (or `copy_bytes_nonoverlapping`, since `[effective_src, effective_src + count)` is strictly below `dst = new_addr + len`).
   - Audit all other `extend_from_*` / `insert_*` / `append` methods across `Vec`, `String`, `VecDeque`, and `CString` for the same pre-realloc address capture pattern.
2. **Compiler defense-in-depth (`compiler/fcu_verify/src/memory_effects.rs`)**:
   - Consider checking intra-call `read(arg)` vs `kill(target)` conflict: when a call argument's provenance depends on a memory view `target` that the same call's `outcomes` clause declares `kill(target)` on (like `s.push_str(s.as_str())` or `v.extend_from_slice(v.as_slice())`), either reject with `E7302` or require self-alias-safe library implementations so safe callers can never trigger realloc-during-read UAF.
