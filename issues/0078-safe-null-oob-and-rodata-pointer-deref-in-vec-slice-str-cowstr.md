# Issue 0078: Safe NULL Pointer Dereference, One-Past-the-End OOB Write, `.rodata` Write `SIGSEGV`, and `String` UTF-8 Corruption via `Vec.as_ptr`, `Slice.{ptr, as_ptr, as_ptr_range}`, `str.ptr`, and `CowStr.ptr`

- **Severity**: Critical (Sev-0 Memory Safety & O0/O2 UB Divergence)
- **Status**: Resolved on branch `swarm/fix-stdlib` (commit `977ff545`, merged to `dev@59fa191b`) — gated `Slice.{ptr, as_ptr, as_ptr_range}`, `Vec.as_ptr`, and `str.ptr` behind `pub unsafe fn`.
- **Affected Subsystem**:
  - `library/std/collections/vec.fl` (`Vec.as_ptr`, `L148–150`)
  - `library/builtin/mem/slice.fl` (`Slice.ptr` `L431–433`, `Slice.as_ptr` `L495–497`, `Slice.as_ptr_range` `L499–504`)
  - `library/builtin/text/bytes.fl` (`str.ptr` `L47`, `L153–155`)
  - `library/std/string/cow.fl` (`CowStr.ptr` `L94–96`)
- **Authoritative Spec Citations**:
  - `docs/resource-management/pointers.md` (in Flurry, `*T` is safely dereferenceable AND writable without `unsafe`; every `*T` value handed to safe code MUST point to a live, initialized, validly-aligned `T` permitted to be written!)
  - `docs/program-verification/safety.md` (safe code must prevent NULL dereferences, out-of-bounds memory accesses, and UB)

---

## Summary

In Rust, `*const T` / `*mut T` raw pointers cannot be dereferenced without `unsafe`, so `Vec::as_ptr`, `slice::as_ptr`, `slice::as_ptr_range`, and `str::as_ptr` are safe to return NULL, dangling, one-past-the-end, or `.rodata` pointers.

**In Flurry, `*T` IS directly dereferenceable AND directly writable in 100% safe code (`p.*` and `p.* = v` require ZERO `unsafe`)!** Directly porting Rust's `as_ptr`/`ptr`/`as_ptr_range` signatures as safe `pub fn -> *T` into `builtin` and `std` creates **SEVEN** 2-line 100%-safe memory-safety exploits:

1. **`Vec<i32>.new().as_ptr().*`** (`vec.fl:148`): empty `Vec` has `raw_addr == 0`, so `as_ptr()` returns literal **NULL (`0x0`)** as a safe `*i32` → O0 `SIGSEGV (139)` / O2 `0` (LLVM null-deref UB!).
2. **`CowStr.empty().ptr().*`** (`cow.fl:94`): empty `CowStr` has `raw_addr == 0`, returning literal **NULL (`0x0`)** as safe `*u8` → O0 `SIGSEGV (139)` / O2 `0`.
3. **`Slice<i32>.empty().ptr().*` / `.as_ptr().*`** (`slice.fl:431,495`): empty `Slice` has `raw_addr == 0` (or dangling `align_of(T)`), returning a non-dereferenceable safe `*T` → O0/O2 `SIGSEGV (139)`.
4. **`"".ptr().*`** (`bytes.fl:153`): empty `str` returns NULL / non-dereferenceable safe `*u8` → O0 `SIGSEGV (139)` / O2 `0`.
5. **`"hello".ptr().* = 0xffu8`** (`bytes.fl:153`): `str.ptr()` returns a safe **writable `*u8`** pointing into read-only `.rodata` → O0 `SIGSEGV (139)` / O2 `104` (LLVM folds UB write to `constant` global away!).
6. **`s.as_str().ptr().* = 0xffu8` on `std.string.String`**: safe code mutates `String`'s backing bytes via `str.ptr()` to invalid UTF-8 (`0xff`), silently breaking `String`/`str` UTF-8 validity invariants (`run O0/O2: rc=255`).
7. **`let (_, end_ptr) = arr.as_slice().as_ptr_range(); end_ptr.* = 999i32;`** (`slice.fl:499`): even for a **non-empty** `Slice`, `as_ptr_range().1` is the **one-past-the-end out-of-bounds pointer**, returned as a safe dereferenceable/writable `*T` → corrupts stack at O0 (`rc=0`) and crashes with **`SIGSEGV (139)` at O2**!

---

## Minimal Self-Contained Repros

All 7 repros live in `tmp/formals/deep-audit/round-84a05d05/w6_probes/`:

```flurry
-- 1. vec_empty_as_ptr_null_deref.fl
use std.collections.Vec;
pub fn main() -> i32 { Vec<i32>.new().as_ptr().* }

-- 2. cowstr_empty_ptr_null_deref.fl
use std.string.CowStr;
pub fn main() -> i32 { CowStr.empty().ptr().*.as(i32) }

-- 3. slice_empty_ptr_null_deref.fl
pub fn main() -> i32 { Slice<i32>.empty().ptr().* }

-- 4. str_empty_ptr_null_deref.fl
pub fn main() -> i32 { "".ptr().*.as(i32) }

-- 5. str_literal_rodata_write_sigsegv.fl
pub fn main() -> i32 {
    let s: str = "hello";
    s.ptr().* = 0xffu8;
    s.ptr().*.as(i32)
}

-- 6. string_corrupt_utf8_via_str_ptr2.fl
use std.string.String;
pub fn main() -> i32 {
    var s = String.new();
    s.push_str("hi");
    s.as_str().ptr().* = 0xffu8;
    s.as_str().ptr().*.as(i32)
}

-- 7. slice_as_ptr_range_oob_write.fl
pub fn main() -> i32 {
    var arr: Array<i32, 2> = [10i32, 20i32];
    let sl = arr.as_slice();
    let (_, end_ptr) = sl.as_ptr_range();
    end_ptr.* = 999i32;
    0i32
}
```

### Formal Z3 Counterexample
Script: `tmp/formals/deep-audit/round-84a05d05/verify_w6_soundness.py`
```text
[Issue 0078: Safe empty Vec/Slice/str/CowStr NULL deref] sat [len = 0, returned_addr = 0, safe_deref_allowed = True]
```

---

## Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current` (`dev@84a05d05`) and clean sysroot `tmp/formals/deep-audit/round-84a05d05/library`:

| Repro | `luna check` | `run --opt-level 0` | `run --opt-level 2` |
|---|---|---|---|
| `vec_empty_as_ptr_null_deref.fl` | `rc=0` | `SIGSEGV (rc=139)` | `rc=0` (LLVM UB) |
| `cowstr_empty_ptr_null_deref.fl` | `rc=0` | `SIGSEGV (rc=139)` | `rc=0` (LLVM UB) |
| `slice_empty_ptr_null_deref.fl` | `rc=0` | `SIGSEGV (rc=139)` | `SIGSEGV (rc=139)` |
| `str_empty_ptr_null_deref.fl` | `rc=0` | `SIGSEGV (rc=139)` | `rc=0` (LLVM UB) |
| `str_literal_rodata_write_sigsegv.fl` | `rc=0` | `SIGSEGV (rc=139)` | `rc=104` (UB folded) |
| `string_corrupt_utf8_via_str_ptr2.fl` | `rc=0` | `rc=255` (invalid UTF-8) | `rc=255` (invalid UTF-8) |
| `slice_as_ptr_range_oob_write.fl` | `rc=0` | `rc=0` (stack corrupt) | `SIGSEGV (rc=139)` |

---

## Root Cause & Recommended Fix

In Flurry, raw integer addresses (`as_addr() -> usize`) are safe to inspect, whereas any method returning a dereferenceable `*T` MUST guarantee non-null, valid, in-bounds, and write-permitted target storage (or be marked `unsafe`):

1. **`Vec.as_ptr` (`vec.fl:148`)**, **`Slice.ptr` / `Slice.as_ptr` (`slice.fl:431,495`)**:
   - Either return optional `?*T` (`null` when `self.is_empty()`), **or** mark raw `as_ptr`/`ptr` as `pub unsafe fn` (keeping `as_addr() -> usize` safe, and keeping bounds-checked `get_ref(0) -> ?*T` / `first_ref() -> ?*T` safe!). Also fix `Vec.as_ptr`'s reachability annotation from `&self *T` to `&self.buffer() *T`.
2. **`Slice.as_ptr_range` (`slice.fl:499`)**:
   - Because `.1` is ALWAYS a one-past-the-end non-dereferenceable pointer, `as_ptr_range` MUST be `pub unsafe fn` (or return an address range `Tuple<usize, usize>`).
3. **`str.ptr` (`bytes.fl:47,153`) and `CowStr.ptr` (`cow.fl:94`)**:
   - `str` and `CowStr` may be empty (NULL), may live in read-only `.rodata`, and maintain a UTF-8 validity invariant — returning a safe writable `*u8` violates all three! Mark `str.ptr` and `CowStr.ptr` as `pub unsafe fn` (keeping safe `as_bytes_addr() -> usize`, `byte_at(i) -> ?u8`, and read-only indexing/iteration safe).
