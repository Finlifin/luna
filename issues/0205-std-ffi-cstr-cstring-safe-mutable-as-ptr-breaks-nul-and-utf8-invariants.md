# Issue 0205: `std.ffi.CStr` / `CString` Safe Mutable `as_ptr` & `to_bytes_with_nul` Break NUL-Termination and Immutable `str` UTF-8 Invariants

- **Severity**: Sev-1 (100%-safe FFI NUL-termination invariant violation & immutable `str` UTF-8 corruption)
- **Status**: Partial — `CStr.as_ptr`/`CString.as_ptr` gated behind `unsafe fn` and safe read-only `byte_at` added (`8c985efe`); remaining: `CStr.to_bytes`/`to_bytes_with_nul` and `CString.as_bytes` still return writable `Slice<u8>` until DR-0009 read-only slice views land. Originally: Open on `dev@ba924ba9` (`luna-s1-wave18`)
- **Affected Subsystem**:
  - `library/std/ffi/c_str.fl:100-102` (`CStr.as_ptr(self) -> &self *u8`)
  - `library/std/ffi/c_str.fl:108-123` (`CStr.to_bytes`, `CStr.to_bytes_with_nul`, `CStr.to_str`)
  - `library/std/ffi/c_str.fl:189-206` (`CString.as_ptr`, `CString.as_bytes`)
- **Related**: `DR-0009` (read-only shared pointer/view semantics), `issues/0199` (`Vec`/`Slice` `as_ptr`).

## Authoritative Contract

`library/std/ffi/c_str.fl:1-8`:
- `CStr` is a "zero-copy borrowed NUL-terminated byte slice" whose `raw_len` excludes the guaranteed trailing NUL byte and contains no interior NUL bytes.
- `CString` is an "owned NUL-terminated byte string" guaranteeing a single trailing NUL at `len()` and no interior NULs so it can safely cross C FFI boundaries.
- `str` (`CStr.to_str`) guarantees valid immutable UTF-8 bytes for its entire borrowed lifetime (`docs/resource-management/memory-views.md`).

## Minimal Self-Contained Repros

### Repro 1: 100%-safe corruption of live `str` UTF-8 invariant (`w63_1f_cstr_utf8_corrupt.fl`)
```flurry
use std.ffi.{CStr, CString};

pub fn main() -> i32 {
    let c = CString.new("hello")! {
        _ => return 1,
    };
    let cs = c.as_c_str();
    let s = cs.to_str()! {
        _ => return 2,
    };
    -- Mutate immutable UTF-8 `str` through safe `CString.as_ptr()` while `s` is live!
    c.as_ptr().* = 0xFFu8;
    builtin.compiler.str_byte(s, 0) match {
        null => 3,
        b? => if b == 0xFFu8 { 42 } else { b.as(i32) },
    }
}
```

### Repro 2: 100%-safe interior NUL injection & trailing NUL destruction (`w63_1a_cstr_as_ptr_break.fl`)
```flurry
use std.ffi.{CStr, CString};

pub fn main() -> i32 {
    let c = CString.new("hello")! {
        _ => return 1,
    };
    let cs = c.as_c_str();
    -- Overwrite byte 0 with NUL via safe `CStr.as_ptr()`, breaking no-interior-NUL invariant
    -- while `cs.len()` remains 5; similarly `cs.to_bytes_with_nul()[5usize].* = 65u8` destroys
    -- the trailing NUL terminator, causing C FFI buffer over-read!
    cs.as_ptr().* = 0u8;
    let bytes = cs.to_bytes_with_nul();
    bytes[5usize].* = 65u8;
    if cs.len() == 5usize and bytes[0usize].* == 0u8 and bytes[5usize].* == 65u8 {
        77
    } else {
        0
    }
}
```

## Exact Expected vs Actual Output

- **`w63_1f_cstr_utf8_corrupt.fl`**:
  - Expected: Compile-time rejection (cannot obtain mutable `*u8` aliasing a live immutable `str` or mutating `CString`/`CStr` bytes in safe code).
  - Actual: **`CHECK=0 | O0=42 | O2=42`** — `s: str` now contains invalid UTF-8 byte `0xFF` in 100%-safe code!
- **`w63_1a_cstr_as_ptr_break.fl`**:
  - Expected: Compile-time rejection (cannot mutate bytes of `CStr` / `CString` in safe code).
  - Actual: **`CHECK=0 | O0=77`** — `cs` has an interior NUL at index 0, NO trailing NUL at index 5 (`'A'`), yet `cs.len() == 5`!

## Root Cause Analysis

1. `CStr.as_ptr(self) -> &self *u8` (`c_str.fl:100`), `CString.as_ptr(*self) -> &self.bytes.buffer() *u8` (`c_str.fl:189`), `CStr.to_bytes` / `CStr.to_bytes_with_nul` (`c_str.fl:108-114`), and `CString.as_bytes` (`c_str.fl:204`) expose **mutable** `*u8` / `Slice<u8>` views into the invariant-bearing NUL-terminated buffer.
2. Because `CStr.to_str(*self)` (`c_str.fl:116-123`) returns a `str` backed by the same buffer without freezing/preventing mutation through `CString.as_ptr()` / `CStr.as_ptr()`, safe code can simultaneously hold a validated `str` and overwrite its bytes with non-UTF-8 (`0xFF`) or destroy the trailing NUL required by C FFI.
3. This interacts directly with `DR-0009` (Flurry lacks read-only `*const T` / read-only `Slice<u8>` views). Even before `DR-0009` is resolved, exposing safe mutable `*u8` / mutable `Slice<u8>` from `CStr` / `CString` violates both FFI NUL-termination safety and `str` UTF-8 soundness.

## Recommended Fix

1. Until Flurry introduces read-only pointer/slice views (`DR-0009`), `CStr.as_ptr`, `CString.as_ptr`, `CStr.to_bytes`, `CStr.to_bytes_with_nul`, and `CString.as_bytes` must NOT grant safe mutable write access to `CStr`/`CString` backing memory (either mark raw mutable pointer accessors `unsafe` or expose read-only byte query APIs like `byte_at(i) -> ?u8` / copy-out helpers alongside read-only views once `DR-0009` lands).
2. `CStr.from_bytes_with_nul` must also consider whether the caller can still mutate the input `Slice<u8>` while the `CStr` is live (which `DR-0009`'s read-only view / freeze semantics addresses).
