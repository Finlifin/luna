# Issue 0081: `IoSlice` / `IoSliceMut` (`from_raw_parts` & Unannotated `from_slice`) + `File.{read_vectored, write_vectored}` Permit 100% Safe Arbitrary Memory Overwrite & Freed-Heap Corruption via Kernel `readv`/`writev`

- **Severity**: Critical (Sev-0 Arbitrary Memory Corruption & Heap UAF)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `dev@84a05d05`)
- **Affected Subsystem**:
  - `library/std/io/vectored.fl` (`IoSlice.from_raw_parts` `L19`, `IoSlice.from_slice` `L23`, `IoSlice.from_str` `L27`, `IoSliceMut.from_raw_parts` `L64`, `IoSliceMut.from_slice` `L68`)
  - `library/std/fs/file.fl` (`File.write_vectored` `L152`, `File.write_all_vectored` `L156`, `File.read_vectored` `L160`)
- **Authoritative Spec Citations**:
  - `docs/resource-management/reachability.md` & `docs/resource-management/memory-views.md` (borrowed I/O descriptors must track reachability to their backing buffer and never outlive it)
  - `docs/program-verification/safety.md` (safe code must never write to arbitrary or freed memory addresses)

---

## Summary

`library/std/io/vectored.fl` defines `IoSlice` and `IoSliceMut` as `Copy` structs storing raw `(iov_base: usize, iov_len: usize)` and passes them directly to Linux `writev`/`readv` from safe `File.write_vectored` / `File.read_vectored` (`library/std/fs/file.fl:152–160`). Two severe safe-API flaws allow **100% safe Flurry code** to overwrite freed heap memory or arbitrary process memory through the OS kernel:

1. **Defect A — Safe `IoSlice.from_raw_parts(addr, len)` & `IoSliceMut.from_raw_parts(addr, len)` (`vectored.fl:19, 64`)**:
   - Both constructors are **safe `pub pure fn`s** accepting an arbitrary `addr: usize` and `len: usize`!
   - Passing `[IoSliceMut.from_raw_parts(any_addr, len)]` to safe `File.read_vectored` invokes kernel `readv(fd, ...)` writing directly to `any_addr` (returning `EFAULT` on unmapped `0x1234` or silently corrupting any mapped stack/heap/`.data` address in 100% safe code!).
   - Passing `[IoSlice.from_raw_parts(any_addr, len)]` to safe `File.write_vectored` exfiltrates arbitrary process memory to any file descriptor.
2. **Defect B — Safe `IoSliceMut.from_slice(slice)` / `IoSlice.from_slice(slice)` / `IoSlice.from_str(text)` Omit Reachability & `AsCell` (`vectored.fl:23, 27, 68`)**:
   - None of these constructors has a `&slice` / `&text` reachability annotation, and neither `IoSlice` nor `IoSliceMut` implements `AsCell` (compounded by Issue 0073!).
   - A function can construct `IoSliceMut.from_slice(v.as_slice())` from a local `Vec<u8>`, drop and free `v`, allocate a new `v2: Vec<u8>` reusing the freed slot (`[77, 78]`), and call safe `File.open_str("/dev/zero")!.read_vectored(...)` — **silently overwriting `v2`'s live heap buffer from `77` to `0` at both `--opt-level 0` and `--opt-level 2`!**

---

## Minimal Self-Contained Repros

### Repro 1: Safe `IoSliceMut.from_slice` Overwriting Freed & Reallocated `Vec<u8>` via `/dev/zero`
File: `tmp/formals/deep-audit/round-84a05d05/w7_probes/ioslice_mut_dropped_vec_uaf.fl`
```flurry
use std.fs.File;
use std.io.IoSliceMut;
use std.collections.Vec;

fn make_dangling_iov() -> IoSliceMut {
    var v = Vec<u8>.new();
    v.push(65u8);
    v.push(66u8);
    IoSliceMut.from_slice(v.as_slice())
}

pub fn main() -> i32 {
    let iov = make_dangling_iov();
    -- `v` is DROPPED & FREED! Allocate `v2` reusing its heap slot:
    var v2 = Vec<u8>.new();
    v2.push(77u8);
    v2.push(78u8);
    let f = File.open_str("/dev/zero")! { _ => return 1i32 };
    var arr: Array<IoSliceMut, 1> = [iov];
    -- Kernel `readv` overwrites `v2`'s live buffer with zeroes via dangling `iov`!
    let _ = f.read_vectored(arr.as_slice());
    v2.get(0usize) match { b? => b.as(i32), null => 99i32 }
}
```

### Repro 2: Safe Forged `IoSliceMut.from_raw_parts(0x1234usize, 8usize)` Passed to Kernel `readv`
File: `tmp/formals/deep-audit/round-84a05d05/w7_probes/ioslice_mut_forged_raw_parts_safe_overwrite.fl`
```flurry
use std.fs.File;
use std.io.IoSliceMut;

pub fn main() -> i32 {
    let f = File.open_str("/dev/zero")! { _ => return 1i32 };
    let bufs_arr: Array<IoSliceMut, 1> = [IoSliceMut.from_raw_parts(0x1234usize, 8usize)];
    let res = f.read_vectored(bufs_arr.as_slice());
    res match {
        _! => 0i32,
        error _ => 42i32, -- Kernel EFAULT on forged address 0x1234!
    }
}
```

### Formal Z3 Counterexample
Script: `tmp/formals/deep-audit/round-84a05d05/verify_w7_soundness.py`
```text
[Issue 0081: IoSliceMut dropped-Vec safe kernel readv UAF] sat [ioslice_has_reach_dep = False,
 readv_is_safe = True,
 vec_dropped = True]
```

---

## Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current` (`dev@84a05d05`) and clean sysroot `tmp/formals/deep-audit/round-84a05d05/library`:

- **Expected**:
  - Repro 1: rejected by `luna check` with `E7306` / `E7302` (`IoSliceMut` cannot escape dropped `Vec`).
  - Repro 2: rejected because `IoSliceMut.from_raw_parts` requires `unsafe`.
- **Actual**:
  - Repro 1 (`ioslice_mut_dropped_vec_uaf.fl`): `luna check` exits **`0`**; `run O0` exits **`0`**, `run O2` exits **`0`** (`v2[0]` was `77`, silently zeroed by kernel `readv` via dangling `IoSliceMut`!).
  - Repro 2 (`ioslice_mut_forged_raw_parts_safe_overwrite.fl`): `luna check` exits **`0`**; `run O0/O2` exits **`42`** (kernel `EFAULT` on safe forged `0x1234`!).

---

## Root Cause & Recommended Fix

1. Mark `IoSlice.from_raw_parts` (`L19`) and `IoSliceMut.from_raw_parts` (`L64`) as **`pub unsafe pure fn`**.
2. Implement `AsCell` for `IoSlice` and `IoSliceMut` (paired with Issue 0073's compiler fix for `AsCell` view tracking in `memory_effects.rs`).
3. Annotate `IoSlice.from_slice(slice: Slice<u8>) -> &slice Self`, `IoSlice.from_str(text: str) -> &text Self`, and `IoSliceMut.from_slice(slice: Slice<u8>) -> &slice Self` so `fcu_verify` tracks their backing buffer reachability and rejects escaping dropped `Vec`/`String`/`Array` buffers (and rejects `File.read_vectored` / `write_vectored` on invalidated slices).
