# Issue 0250 · `std.string.String` implements `AsRef<Vec<u8>>` returning a direct writable `*Vec<u8>` to `self.bytes`, destroying `String`/`str` UTF-8 safety invariants in 100%-safe code

- **Severity**: **Sev-1** (100%-safe violation of `std.string.String` and `builtin.str`'s foundational UTF-8 validity invariant via public stdlib trait impl, breaking every downstream UTF-8 assumption in `String.as_str()`, `Utf8CodePoints`, and `ConcatPatternView`)
- **Status**: Resolved on branch `swarm/fix-stdlib` (commit `e4a1cde1`, merged to `dev@59fa191b`) — removed `impl AsRef<Vec<u8>> for String` and exposed `pub unsafe fn String.as_mut_vec`.
- **Affected Subsystem**:
  - `library/std/string/string.fl:630-637` (`impl AsRef<Vec<u8, .A = A, .allocator = a>> for String<.A = A, .allocator = a>`)
  - `library/std/string/string.fl:195-203` (`String.as_bytes` / `String.as_str` relying on `-- Invariant: self.bytes always contains valid UTF-8 bytes`)

## Authoritative `docs/` Citations

- `docs/type/` & `library/std/string/string.fl:201, 326`: `String` and `str` uphold the strict safety invariant that their backing byte buffer ALWAYS contains valid RFC 3629 UTF-8 (`-- Invariant: self.bytes always contains valid UTF-8 bytes`). Safe methods on `String` MUST NOT expose unrestricted mutable access to the underlying `Vec<u8>` without UTF-8 validation (unlike Rust's `unsafe fn as_mut_vec(&mut self) -> &mut Vec<u8>`).

## Root Cause Analysis

In `library/std/string/string.fl:630-637`:

```flurry
impl AsRef<Vec<u8, .A = A, .allocator = a>> for String<.A = A, .allocator = a>
where
    A: Type,
    requires A :- Allocator,
    quote a: lift *A,
{
    fn as_ref(*self) -> *Vec<u8, .A = A, .allocator = a> = self.bytes;
}
```

Because pointers `*T` in Flurry are writable (`DR-0009`), exposing `impl AsRef<Vec<u8>> for String` gives ANY 100%-safe caller a direct writable `*Vec<u8>` pointer to `String`'s private `self.bytes` field! Calling `raw_vec.push(0xFFu8)`, `raw_vec.truncate(1)` (splitting a multi-byte UTF-8 codepoint), or `raw_vec.swap(...)` silently injects arbitrary invalid UTF-8 bytes into `s`, after which `s.as_str()` (line 202) blindly calls `unsafe { builtin.mem.borrow_str(...) }` and returns a `str` containing invalid UTF-8 (`[0xC0, 'e', 'l', 'l', 'o', 0xFF]`)!

*(Note: `String.as_bytes()` also currently returns writable `Slice<u8>` pending `DR-0009`'s read-only view resolution; however, `impl AsRef<Vec<u8>> for String` is an unconditional stdlib design bug that must be removed even after read-only views exist, since `String` should NEVER expose `*Vec<u8>` via safe `AsRef` — mutable byte-vector access must be `pub unsafe fn as_mut_vec(*self) -> *Vec<u8, ...>`.)*

## Minimal Self-Contained Repro

Saved at `tmp/formals/deep-audit/round-84a05d05/w77_wave17/w77_9b_string_as_ref_utf8_corruption.fl`:

```flurry
use std.collections.Vec;
use std.string.String;

fn main() -> i32 {
    var s = String.from_str("hello");
    -- 1. Safe `AsRef<Vec<u8>>` exposes writable `*Vec<u8>` -> append invalid UTF-8 0xFF!
    let raw_vec = s.as(AsRef<Vec<u8>>).as_ref();
    raw_vec.push(0xFFu8);
    -- 2. Safe `as_bytes()` also allows overwriting bytes in place!
    var bytes = s.as_bytes();
    bytes[0].* = 0xC0u8;
    -- Now `s.as_str()` returns a `str` with invalid UTF-8 bytes [0xC0, 'e', 'l', 'l', 'o', 0xFF]!
    let invalid_utf8: str = s.as_str();
    let v_res = builtin.text.validate_utf8(s.as_bytes());
    let is_corrupted = v_res match {
        _! => false,
        error _ => true,
    };
    if is_corrupted and invalid_utf8.len() == 6usize {
        return 42;
    }
    return 1;
}
```

## Exact Expected vs Actual Output

- **Expected**: Safe code MUST NOT be able to obtain a writable `*Vec<u8>` to `String.bytes` via `AsRef<Vec<u8>>`; `String` and `str` MUST maintain valid UTF-8 in safe code.
- **Actual (`luna-s1-wave18`)**: `luna check` exits `0`; builds cleanly at `-O0` and `-O2`; **`O0=42 | O2=42`** (`validate_utf8` returns `Utf8Err` on a `str` produced in 100%-safe code!).

## Formal Z3 Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w77_wave17/verify_w77_soundness.py`:
- Pushing `0xFF` via safe `AsRef<Vec<u8>>.as_ref().push(0xFF)` transitions `valid_utf8` from `True` to `False`, contradicting `String.as_str()`'s UTF-8 precondition (**SAT**).

## Recommended Fix

1. Remove `impl AsRef<Vec<u8, .A = A, .allocator = a>> for String<.A = A, .allocator = a>` from `library/std/string/string.fl:630-637` (it is unsound for a UTF-8 invariant-bearing `String` to yield a safe writable `*Vec<u8>`).
2. If mutable access to the backing `Vec<u8>` is desired for advanced callers, expose it solely as `pub unsafe fn as_mut_vec(*self) -> &self *Vec<u8, .A = A, .allocator = a>` documenting the UTF-8 safety invariant.
3. Coordinate `String.as_bytes()` / `Slice<u8>` read-only view enforcement with `DR-0009`.
