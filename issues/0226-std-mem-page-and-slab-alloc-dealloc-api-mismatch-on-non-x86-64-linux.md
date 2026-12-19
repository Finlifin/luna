# Issue 0226: `std.mem.page` and `std.mem.slab` (`MimAllocator`) Allocate via `posix_memalign`/`HeapAlloc` but Free via `munmap`/`VirtualFree` on Every Non-Linux-x86_64 Target (Plus Windows `VirtualFree` Partial-Unmap Violation)

- **Severity**: **Sev-0 (Cross-Allocator Heap Corruption / SIGSEGV / Memory Leak on AArch64 Linux, i686 Linux, macOS, and Windows)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `9239923e`. Originally: `Open` on `dev@ba924ba9` (`luna-s1-wave18`)
- **Affected Subsystem**:
  - `library/std/mem/page.fl:53-92` (`map_aligned_region`), `library/std/mem/page.fl:161-172` (`page_deallocate`), `library/std/mem/page.fl:231` (`page_reallocate`)
  - `library/std/mem/slab.fl:377` (`acquire_slab_page` — 2 MiB aligned segments), `library/std/mem/slab.fl:452` (`release_slab_page`), `library/std/mem/slab.fl:498-608, 706-711` (`LargeCache` split/coalesce/in-place shrink)
  - `library/std/sys/unix.fl:320-355`, `library/std/sys/windows.fl:382-425`
- **Authoritative Citations**:
  - `library/std/mem/README.md` (`PageAllocator` and `MimAllocator` / `DefaultAllocator` allocator contract)
  - `docs/resource-management/memory-effects.md` (allocator safety invariants)

---

## Summary

`library/std/mem/page.fl` has a fundamental allocation/deallocation domain mismatch on **every target other than Linux x86_64** (`aarch64-linux`, `x86-linux-32`, `macos`, `freebsd`, `windows`):

1. **Mismatched Allocator vs Deallocator API (`posix_memalign`/`HeapAlloc` freed with `munmap`/`VirtualFree`)**:
   - In `map_aligned_region(bytes, align)` (`library/std/mem/page.fl:53-92`):
     - On Linux x86_64, `align > OS_PAGE_SIZE` over-maps with `mmap` and trims ends with `munmap`.
     - On **every other target** (`page.fl:82-91`), `align > OS_PAGE_SIZE` falls back to **`sys.heap_alloc(aligned_bytes, align)`**, which calls **`posix_memalign`** on Unix/macOS/Linux-aarch64/Linux-i686 (`sys/unix.fl:343`) and **`HeapAlloc` with a prepended header offset** on Windows (`sys/windows.fl:400-425`).
   - However, **`page_deallocate` (`page.fl:161-172`)**, **`page_reallocate` (`page.fl:231`)**, and **`MimAllocator.release_slab_page` (`slab.fl:452`)** unconditionally free the region via **`unmap_pages(addr, mapped)`** -> **`sys.free_pages`**, which calls **`munmap(addr, mapped)`** on Unix/Linux-aarch64/macOS and **`VirtualFree(addr, 0, MEM_RELEASE)`** on Windows!
   - **Blast radius**: This does NOT only affect direct `PageAllocator` callers with `align > 4096`. **`MimAllocator` (`DefaultAllocator`, backing `Vec`, `Box`, `String`, `HashMap`, etc.) allocates EVERY 2 MiB slab segment via `page.map_aligned_region(2_097_152, 2_097_152)` (`slab.fl:377`) and releases empty segments via `page.unmap_pages(seg_addr, 2_097_152)` (`slab.fl:452`)!**
     - On aarch64 Linux / i686 Linux / macOS: `munmap` is called directly on a libc `posix_memalign` heap pointer, ripping live pages out from under libc's `malloc` arena (causing immediate `SIGSEGV` or silent `EINVAL` leak).
     - On Windows: `VirtualFree(aligned_ptr, 0, MEM_RELEASE)` is called on an interior `HeapAlloc` pointer (ignoring both the `HeapFree` API and the prepended raw-pointer header stored before `aligned_ptr`).
2. **Windows `VirtualFree` Partial-Unmap / Coalesce Violation in `MimAllocator.LargeCache` (`slab.fl:498-608, 706-711`)**:
   - Even when `align <= OS_PAGE_SIZE` (allocated via `VirtualAlloc` on Windows), `MimAllocator`'s `LargeCache` splits cached blocks (`slab.fl:498-508`), coalesces adjacent blocks (`slab.fl:534-561`), and performs in-place shrink by pushing `[addr + new_mapped, old_mapped - new_mapped)` (`slab.fl:706-711`), then calls `page.unmap_pages(evict_addr, evict_bytes)` -> `VirtualFree(addr, 0, MEM_RELEASE)` (`sys/windows.fl:397`).
   - Win32 `VirtualFree(..., 0, MEM_RELEASE)` **strictly requires** the exact base address returned by a single `VirtualAlloc` call and releases the ENTIRE reservation; calling it on a split suffix, a shrunken tail, or a coalesced multi-reservation span either fails (`ERROR_INVALID_ADDRESS`, leaking memory permanently) or frees still-live pages belonging to another active allocation (live UAF / SIGSEGV)!

---

## Minimal Self-Contained Repro

`w71_7a_page_alloc_mismatch.fl`:
```flurry
use std.mem.{Allocator, Layout, PageAllocator};

pub fn main() -> i32 {
    let layout? = Layout.new(8192u64, 8192u64) else { return 1; };
    PageAllocator.default.as(Allocator).allocate(layout) match {
        blk! => {
            unsafe { PageAllocator.default.as(Allocator).deallocate(blk); }
            0
        },
        error _ => 2,
    }
}
```

---

## Exact Expected vs Actual Output

Commands:
```bash
luna dump --emit llvm --build-target aarch64 linux 64 --sysroot library --no-cache w71_7a_page_alloc_mismatch.fl
luna dump --emit llvm --build-target x86_64 windows 64 --sysroot library --no-cache w71_7a_page_alloc_mismatch.fl
```

- **Expected**: Every allocation made by `PageAllocator.allocate` / `map_aligned_region` is released by the **matching** deallocator API (e.g., `mmap` over-allocate+trim on all POSIX/Unix targets paired with `munmap`, or `heap_alloc` paired with `heap_dealloc`, and `VirtualAlloc` reservations never split/coalesced across `VirtualFree` on Windows).
- **Actual**:
  - **AArch64 Linux LLVM IR** (`map_aligned_region` allocates with `@posix_memalign`, `page_deallocate` frees with `@munmap`; `@free` is NEVER called!):
    ```llvm
      %call = call i32 @munmap(i64 %load_02, i64 %load_13)
      %call = call i32 @posix_memalign(ptr %local_5, i64 %load_3, i64 %load_4)
      %call = call i64 @mmap(i64 0, i64 %load_01, i32 3, i32 34, i32 -1, i64 0)
    ```
  - **x86_64 Windows LLVM IR** (`map_aligned_region` allocates with `@HeapAlloc`, `page_deallocate` frees with `@VirtualFree(..., 0, 32768)`!):
    ```llvm
      %call = call i32 @VirtualFree(i64 %load_01, i64 0, i32 32768)
      %call11 = call i64 @HeapAlloc(i64 %load_810, i32 0, i64 %load_7)
    ```

---

## Formal Z3 SMT Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w71_wave11/verify_w71_soundness.py`:
- `[0226 Page/Slab alloc-free mismatch] SAT`: `is_linux_x86_64=False, align=8192 -> alloc_domain=C_HEAP_ALLOC(1) != free_domain=OS_UNMAP(0)`.

---

## Root Cause Analysis

1. `library/std/mem/page.fl:58` gates the `mmap`-overmap-and-trim path on `build.target.is_linux() and build.target.is_arch(.x86_64)`, even though `sys.alloc_pages` / `sys.free_pages` already implement POSIX `mmap` / `munmap` on ALL Linux and Unix targets (`library/std/sys/unix.fl:320-336`). The `else` branch (`page.fl:82-91`) silently switches to `sys.heap_alloc` when `align > OS_PAGE_SIZE`, while `page_deallocate` (`page.fl:161-172`), `page_reallocate` (`page.fl:231`), and `slab.fl:452` unconditionally call `unmap_pages` (`sys.free_pages`) and ignore `align` completely!
2. On Windows, `VirtualFree(addr, 0, MEM_RELEASE)` cannot trim prefixes/suffixes or partially free sub-ranges, so neither over-map-and-trim nor `MimAllocator`'s `LargeCache` split/coalesce/in-place-shrink (`slab.fl:498-608, 706-711`) is valid for `VirtualAlloc` blocks.

---

## Recommended Fix

1. In `library/std/mem/page.fl`:
   - Enable the `map_pages` + prefix/tail `unmap_pages` over-map-and-trim path for **all POSIX targets** (`build.target.is_linux() or build.target.is_unix()`, regardless of architecture: `x86_64`, `aarch64`, `x86`, `riscv64`, macOS, BSD).
   - For targets that cannot trim VMAs (Windows, WASI, WASM), if `map_aligned_region` uses `sys.heap_alloc(aligned_bytes, align)` for `align > OS_PAGE_SIZE`, then `page_deallocate`, `page_reallocate`, and a matching `unmap_aligned_region(addr, bytes, align)` helper MUST dispatch `align > OS_PAGE_SIZE` to `sys.heap_dealloc(addr, aligned_bytes, align)` (and `slab.fl:452` must call `unmap_aligned_region(seg_addr, SEGMENT_SIZE, SEGMENT_SIZE)`!).
2. In `library/std/mem/slab.fl`, guard `LargeCache` block splitting (`498-508`), adjacent coalescing (`534-561`), and in-place tail shrinking (`706-711`) to POSIX targets where partial `munmap` is legal (on Windows, only reuse exact-size `VirtualAlloc` blocks and never pass split/coalesced/shrunk addresses to `VirtualFree`).
3. Add cross-target LLVM IR verification tests confirming that `PageAllocator` and `MimAllocator` pair `alloc_pages`/`free_pages` and `heap_alloc`/`heap_dealloc` consistently on `aarch64-linux`, `i686-linux`, `macos`, and `x86_64-windows`.
