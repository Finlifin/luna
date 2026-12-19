# Issue 0241: `std.mem.CursorAllocator` Safe `reset()` Causes Type-Confusion `SIGSEGV`, `allocate()` Alignment Wraparound Returns NULL `0x0`, and 32-Bit Size Truncation

- **Severity**: **Sev-0 (Critical Memory-Safety Soundness in `std.mem`)**
- **Status**: Resolved on branch `swarm/fix-stdlib` (commit `dbfb9fb3`, merged to `dev@59fa191b`, DR-0012) — gated `CursorAllocator.reset` behind `pub unsafe fn` and fixed alignment wraparound (`align_up_usize` + `checked_add_usize`), `from_raw_parts` end overflow, ZST `RawBlock.dangling`, and 32-bit `byte_size_usize`.
- **Affected Subsystem**:
  - `library/std/mem/cursor.fl:16-22` (`CursorAllocator.from_raw_parts`, safe `pub fn reset(*self)`)
  - `library/std/mem/cursor.fl:42-53` (`CursorAllocator.allocate` unsigned alignment wraparound & `.as(usize)` truncation)
  - `library/std/mem/cursor.fl:66-84` (`CursorAllocator.reallocate` `.as(usize)` truncation)
  - Missed sibling of Issue `0174` (which addressed `ArenaAllocator`, `PoolAllocator`, `FixedBufferAllocator`, and `ScratchAllocator`, but left `CursorAllocator` unfixed)

## Authoritative `docs/` Citations

- `docs/memory-model/allocators.md` & `docs/safety/unsafe.md`: Bulk-resetting an allocator invalidates all live allocations owned through that allocator and must be `unsafe` (or statically prove no live allocations exist); `Allocator.allocate` must never return an address outside its backing region or a null address `0x0`, and must reject layouts whose size exceeds `usize`.

## Root Cause Analysis

1. **Defect A — `CursorAllocator.reset(*self)` (`cursor.fl:20-22`) is safe `pub fn`**:
   ```flurry
   pub fn reset(*self) {
       self.pos.* = self.base.*;
   }
   ```
   Resetting `pos` back to `base` while live `Box<*u64, .A = CursorAllocator, .allocator = cur.ref>` allocations exist causes subsequent allocations (`Box<u64, ...>.try_new(0x4141414141414141u64)`) to alias the exact same memory address, allowing safe type confusion and arbitrary pointer forgery (`SIGSEGV` on safe dereference).

2. **Defect B — Unsigned alignment wraparound in `CursorAllocator.allocate` (`cursor.fl:48-50`) returns NULL `0x0` and corrupts `self.pos.*`**:
   ```flurry
   let aligned = builtin.math.bit_and(cur.wrapping_add(mask), inv_mask);
   let next = aligned.wrapping_add(size);
   return error AllocErr.OutOfMemory while next < aligned or next > self.end.*;
   self.pos.* = next;
   unsafe { RawBlock.from_raw_parts(aligned, layout) }
   ```
   `cur.wrapping_add(mask)` is never checked for wraparound (`aligned < cur`). Whenever `cur + mask >= 2^usize_bits` (for example, `base = 0xFFFF_FFFF_FFFF_FF01usize`, `len = 128`, `align = 256`, `size = 8`, OR any high address with large power-of-2 `align`), `aligned` wraps to **`0x0`**, `next = 0 + 8 = 8`, both `next < aligned` (`8 < 0`) and `next > self.end.*` (`8 > 0xFFFF_FFFF_FFFF_FF81`) are **`false`**, and `allocate()` **succeeds**, returning a `RawBlock` at **`0x0` (NULL)** while permanently corrupting `self.pos.*` to `8usize` (outside `[base, end]`)!

3. **Defect C — Unchecked `u64 -> usize` truncation in `allocate` (`cursor.fl:43`) and `reallocate` (`cursor.fl:67-68`)**:
   ```flurry
   let size = layout.byte_size().as(usize);
   ```
   On 32-bit targets (`i686`), `Layout.new(0x1_0000_0000u64, 1u64)` has `byte_size() == 4 GiB`, which `.as(usize)` truncates to `0usize`, causing `allocate` to succeed with a 0-byte bump while returning a `RawBlock` claiming 4 GiB. (`layout.byte_size_usize()` must be used instead.)

## Minimal Self-Contained Repro

File: `tmp/formals/deep-audit/round-84a05d05/w75_wave15/w75_8b_cursor_alloc_exploit.fl`

```flurry
use std.mem.{Allocator, Box, CursorAllocator, Layout};

fn test_cursor_align_wraparound() -> i32 {
    var hi_cur = unsafe { CursorAllocator.from_raw_parts(0xFFFFFFFFFFFFFF01usize, 128usize) };
    let big_layout? = Layout.new(8u64, 256u64) else { return 1i32; };
    let wrapped = hi_cur.allocate(big_layout) match {
        b! => b.address(),
        error _ => 999usize,
    };
    let after_pos = hi_cur.cursor_addr();
    if wrapped == 0usize and after_pos == 8usize { 7i32 } else { 2i32 }
}

fn test_cursor_reset_sigsegv() -> i32 {
    var backing: Array<u8, 256> = [
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
        0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8
    ];
    let base = unsafe { builtin.mem.ptr_addr(backing.as_ptr()) };
    var cur = unsafe { CursorAllocator.from_raw_parts(base, 256usize) };
    var target: u64 = 123u64;
    let b_ptr = Box<*u64, .A = CursorAllocator, .allocator = cur.ref>.try_new(target.ref)! {
        _ => return 2i32,
    };
    cur.reset();
    let b_int = Box<u64, .A = CursorAllocator, .allocator = cur.ref>.try_new(0x4141414141414141u64)! {
        _ => return 3i32,
    };
    let p: *u64 = b_ptr.into_inner();
    let _ = b_int.into_inner();
    p.*.as(i32)
}

fn main() -> i32 {
    let w = test_cursor_align_wraparound();
    if w != 7i32 { return w; }
    test_cursor_reset_sigsegv()
}
```

## Expected vs Actual Output

Commands executed with `tmp/formals/deep-audit/luna-s1-wave18 --sysroot tmp/formals/deep-audit/library-s1-wave18 --cache-dir tmp/formals/deep-audit/cache-s1-wave18`:

- Expected: `cur.reset()` rejected as `unsafe` (and `test_cursor_align_wraparound` returns `AllocErr.OutOfMemory` instead of address `0x0`).
- Actual: **`CHECK=0`**, `test_cursor_align_wraparound()` confirms `wrapped == 0usize` and `after_pos == 8usize`, and `test_cursor_reset_sigsegv()` crashes with **`O0=139 (SIGSEGV)`**, **`O2=139 (SIGSEGV)`**.

## Z3 Formal Verification

`tmp/formals/deep-audit/round-84a05d05/w75_wave15/verify_w75_soundness.py` (`check_0241_cursor_allocator_wraparound`) proves `SAT` for `base = 0x8200000000000000, align = 2^63, size = 1 -> aligned = 0x0 (NULL), next = 0x1 <= end`.

## Recommended Fix

1. Mark `CursorAllocator.reset(*self)` as `pub unsafe fn reset(*self)` (matching Issue `0174` for `ArenaAllocator` / `FixedBufferAllocator` / `ScratchAllocator`).
2. Use `builtin.mem.align_up_usize(cur, align)` and `builtin.mem.checked_add_usize(aligned, size)` in `CursorAllocator.allocate` (and `checked_add_usize` in `from_raw_parts` and `reallocate`) so alignment or size wraparound returns `error AllocErr.OutOfMemory`.
3. Replace `layout.byte_size().as(usize)` with `layout.byte_size_usize()` in `allocate` and `reallocate` so 32-bit targets cannot truncate `u64` sizes.
