# Issue 0098: `String.as_bytes()`, `CString.as_bytes()`, `CStr.to_bytes*()`, & `Reader.read_slice()` Permit 100%-Safe UTF-8 Corruption, `.rodata` `SIGSEGV`, Interior-NUL Corruption, and `CString` Heap UAF

- **Severity**: Sev-0 (100%-Safe `.rodata` `SIGSEGV`, `CString` Heap UAF, UTF-8 Invariant Corruption, and Interior/Trailing-NUL Corruption)
- **Status**: Partial — `CString.as_bytes` now carries `&self.bytes.buffer()` and raw `as_ptr`/`ptr` gates landed (`8c985efe`); remaining: `String.as_bytes`, `CString.as_bytes`, `CStr.to_bytes*` and `Reader.read_slice` still hand out writable `Slice<u8>` until DR-0009 read-only slice views (`ghost { mutability }`) exist. Originally: Open (reproduced on `sound/fixes@5992ce01`, `luna-s1-w12`, `--sysroot tmp/formals/deep-audit/library-s1-w12`)
- **Affected Subsystem**:
  - `library/std/string/string.fl:195` (`String.as_bytes(*self) -> &self.buffer() Slice<u8>`)
  - `library/std/ffi/c_str.fl:89, 93, 181` (`CStr.to_bytes`, `CStr.to_bytes_with_nul`, `CString.as_bytes`)
  - `library/std/io/reader/mod.fl:18-23` (`Reader.read_slice(*self, buf: Slice<u8>)`)
- **Formal Z3 Proof**: `tmp/formals/deep-audit/round-84a05d05/verify_w12_soundness.py` (`0098A-buggy` SAT, `0098B-buggy` SAT)
- **Design Review Cross-Reference**: Connects directly to `DR-0009` (read-only shared views vs writable `Slice<T>`), while `CString.as_bytes` missing `&self.bytes.buffer()` and exposing mutable `Slice<u8>` over UTF-8 / NUL-terminated / `.rodata` invariants are concrete safe-API soundness bugs today.

## Authoritative `docs/` Citations

- `docs/program-verification/safety.md` (L9-L14): Safe standard library APIs MUST preserve type invariants (valid UTF-8 for `String`/`str`, interior-NUL-freedom & trailing NUL terminator for `CString`/`CStr`), MUST NOT allow safe writes into read-only `.rodata`, and MUST preserve buffer reachability (`&self.bytes.buffer()`) so views cannot outlive freed buffers (`E7302`).

## Root Cause Analysis

Because `Slice<u8>` exposes writable `*u8` element indexing (`sl[i].* = byte`) and is accepted as a writable destination buffer by `Reader.read_slice(*self, buf: Slice<u8>)`:

1. **`String.as_bytes(*self) -> &self.buffer() Slice<u8>` (`library/std/string/string.fl:195`)**:
   - Returns a mutable `Slice<u8>` directly over `String`'s UTF-8 backing buffer.
   - Any safe caller can write `s.as_bytes()[0usize].* = 0xFFu8` OR pass `s.as_bytes()` to `cur.as(Reader).read_slice(s.as_bytes())`, immediately corrupting `String` and `s.as_str()` with invalid UTF-8 (`0xFF`) in 100% safe code!
2. **`CString.as_bytes(*self) -> Slice<u8>` (`library/std/ffi/c_str.fl:181`)**:
   - **Defect 2A (Missing reachability → 100%-safe heap UAF)**: Omits `&self.bytes.buffer()` from its return type! Dropping `CString` frees the heap buffer while the returned `Slice<u8>` stays live (`check rc=0`), reading poisoned freed heap memory (`99`).
   - **Defect 2B (Safe interior-NUL corruption)**: Because `Slice<u8>` is writable, `cs.as_bytes()[1usize].* = 0u8` injects interior NUL bytes into `CString` in safe code, violating `CString`'s invariant.
3. **`CStr.to_bytes(self) -> Slice<u8>` and `CStr.to_bytes_with_nul(self) -> Slice<u8>` (`library/std/ffi/c_str.fl:89, 93`)**:
   - Return writable `Slice<u8>` views over `CStr`'s backing memory — which may live in read-only `.rodata` (writing `sl[0usize].* = 0x58u8` triggers **O0/O2 `SIGSEGV (-11)`**!) or allows `to_bytes_with_nul` callers to overwrite the trailing `\0` byte in safe code, causing C FFI (`strlen`, `open`, `execvp`) to read past the end of the buffer!

## Minimal Self-Contained Repros

### Repro A: 100%-Safe `String` UTF-8 Corruption (`p10b_cstr_from_literal_safe_rodata_sigsegv.fl` & `p10d_reader_read_slice_corrupts_string.fl`)

```flurry
use std.prelude.*;

pub fn main() -> i32 {
    var s = String.new();
    s.push_str("abc");
    let sl = s.as_bytes();
    sl[0usize].* = 0xFFu8; -- corrupts String's UTF-8 invariant in 100% safe code!
    s.as_str().byte(0u64) match {
        b? => b.as(i32),
        null => 0,
    }
}
```

### Repro B: 100%-Safe `CString.as_bytes()` Interior NUL + Heap UAF (`p10c_cstring_as_bytes_uaf_and_nul.fl`)

```flurry
use std.prelude.*;
use std.ffi.CString;

pub fn main() -> i32 {
    var cs = CString.new("hello") match {
        c! => c,
        error _ => return 1,
    };
    let sl = cs.as_bytes();
    sl[1usize].* = 0u8; -- interior NUL corruption!
    do {
        let _drop_cs = cs; -- frees backing buffer while `sl` stays live!
    };
    var p1 = Vec<u8>.with_capacity(8usize);
    var i: i32 = 0;
    while i < 8 { p1.push(99u8); i = i + 1; }
    var p2 = Vec<u8>.with_capacity(8usize);
    i = 0;
    while i < 8 { p2.push(99u8); i = i + 1; }
    let got = sl.get(0usize) match { b? => b.as(i32), null => 0 };
    let _ = p1.len() + p2.len();
    got
}
```

### Repro C: `CStr.to_bytes()` Write into `.rodata` → `SIGSEGV` (`p10a_cstr_to_bytes_rodata_sigsegv.fl`)

```flurry
use std.ffi.CStr;

pub fn main() -> i32 {
    let cs = CStr.from_bytes_with_nul(
        unsafe { builtin.Slice<u8>.from_raw_parts(builtin.text.str_data_addr("hello\0"), 6usize) }
    ) match {
        c! => c,
        error _ => return 1,
    };
    let sl = cs.to_bytes();
    sl[0usize].* = 0x58u8;
    sl[0usize].*.as(i32)
}
```

## Exact Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current --sysroot tmp/formals/deep-audit/library-s1-w12 --cache-dir tmp/formals/deep-audit/cache-s1-w12`:

- **Repro A (`p10b`, `p10d`)**:
  - **Expected**: Safe callers MUST NOT be able to mutate `String`'s UTF-8 buffer via `as_bytes()` (nor pass `String.as_bytes()` to `Reader.read_slice`).
  - **Actual**: `check rc=0`; **O0 exits `255` (`0xFF`)**, **O2 exits `255`** (both direct `sl[0].* = 0xFFu8` and `cur.as(Reader).read_slice(s.as_bytes())`).
- **Repro B (`p10c_cstring_as_bytes_uaf_and_nul.fl`)**:
  - **Expected**: `check rc=1` (`E7302` after `cs` drops) AND no safe mutable slice over `CString`.
  - **Actual**: `check rc=0`; **O0 exits `99`**, **O2 exits `99`** (reads poisoned freed heap slab!).
- **Repro C (`p10a_cstr_to_bytes_rodata_sigsegv.fl`)**:
  - **Expected**: `CStr.to_bytes` MUST NOT expose a writable `Slice<u8>` over read-only/NUL-terminated storage.
  - **Actual**: `check rc=0`; **O0 crashes with `SIGSEGV (-11)`**, **O2 crashes with `SIGSEGV (-11)`**!

## Recommended Fix

1. **Immediate reachability fix (`library/std/ffi/c_str.fl:181`)**: Add `&self.bytes.buffer()` reachability to `CString.as_bytes` / `as_bytes_with_nul` (and `&self` to `CStr.to_bytes*` once `CStr` implements `AsCell` from `0073`).
2. **Eliminate mutable `Slice<u8>` exposure on invariant-bearing byte containers** (coordinated with `DR-0009`):
   - Expose read-only byte views (e.g. `builtin.TextBytes` / read-only `ByteSlice` / `str` / copy-out `get(i) -> ?u8`) instead of writable `Slice<u8>` from `String.as_bytes`, `CString.as_bytes`, `CStr.to_bytes`, and `CStr.to_bytes_with_nul`.
   - Gate mutable raw byte access (`as_bytes_mut`) behind `unsafe fn` (just like Rust's `String::as_bytes_mut`).
