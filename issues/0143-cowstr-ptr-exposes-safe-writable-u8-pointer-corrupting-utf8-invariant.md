# Issue 0143: `CowStr.ptr(*self)` Exposes Safe Writable `*u8`, Enabling 100%-Safe UTF-8 Corruption of `CowStr.as_str()`

- **Severity**: **High / Sev-0 (Safe UTF-8 Invariant Corruption & Potential `.rodata` Write `SIGSEGV`)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` on `sound/fixes@f43fa7a2` (`luna-s1-w6`, `--sysroot library-s1-w6`)
- **Affected Subsystem**:
  - `library/std/string/cow.fl:94–96` (`CowStr.ptr(*self) -> &self.buffer() *u8`)

## Authoritative `docs/` Citations
- `docs/resource-management/pointers.md` & `library/std/string/README.md`: In Flurry, `*u8` permits mutation (`p.* = ...`). `CowStr` (copy-on-write UTF-8 string) exposes `pub fn as_str(*self) -> &self.buffer() str` promising valid UTF-8 and may back borrowed read-only storage. Safe `CowStr` methods MUST NOT hand out a writable `*u8` pointer into its backing bytes.

## Summary
`library/std/string/cow.fl:94–96` defines:
```flurry
pub fn ptr(*self) -> &self.buffer() *u8 {
    unsafe { builtin.mem.raw_ptr(u8, self.raw_addr.*) }
}
```
Because Flurry `*u8` is writable in safe code, any safe caller can write invalid UTF-8 bytes directly through `c.ptr().* = 0xFFu8;`, corrupting the UTF-8 invariant of `c.as_str()` (and crashing with `SIGSEGV` if `CowStr` wraps borrowed `.rodata` bytes)!

## Minimal Self-Contained Repro (`cowstr_mut_utf8.fl`)
```flurry
use std.prelude.*;
use std.string.CowStr;

fn main() -> i32 {
    let c = CowStr.from_string(String.from_str("ABCD"));
    -- Safe write of invalid UTF-8 byte 0xFF into CowStr backing buffer!
    c.ptr().* = 0xFFu8;
    let s: str = c.as_str();
    let owned = String.from_str(s);
    let b0 = owned.as_bytes()[0usize].*;
    if b0 == 255u8 { 99 } else { 10 }
}
```

## Exact Expected vs Actual Output
Commands run against `tmp/formals/deep-audit/luna-current` (`luna-s1-w6`, `sound/fixes@f43fa7a2`) with `--sysroot tmp/formals/deep-audit/library-s1-w6`:
- **Expected**: `CowStr.ptr` is `pub unsafe fn` (rejected with `E2262` in safe code) or returns an immutable `Slice<u8>` (`as_bytes`).
- **Actual**:
  - `luna check`: **exit 0**
  - `-O0` run: **exit 99** (corrupted UTF-8 `0xFF` observed through `c.as_str()`!)
  - `-O2` run: **exit 99**

## Formal Verification (Z3)
Modeled in `tmp/formals/deep-audit/round-84a05d05/w31/verify_w31_soundness.py`:
- `0143 CowStr.ptr() exposes writable *u8 -> safe UTF-8 corruption`: **SAT**.

## Root Cause & Recommended Fix
In `library/std/string/cow.fl:94–96`:
- Mark `CowStr.ptr(*self)` as **`pub unsafe fn ptr(*self) -> &self.buffer() *u8`** (matching `Arc.as_ptr`), and provide safe read-only `pub fn as_bytes(*self) -> &self.buffer() Slice<u8>` for safe byte inspection!
