# Issue 0124: `std.collections.{Vec, BinaryHeap}` Safe Double-Free via `v.append(v.ref)`, Missing `outcomes kill(self.buffer())` Across 14+ Mutators, Self-Realloc `extend_from_slice` UAF, and `with_ref` Provenance Erasure

- **Severity**: Sev-0 (100% Safe Heap Double-Free / Double-Drop of Non-`Copy` Types + Universal Safe Heap UAF Across Core `Vec` & `BinaryHeap` Mutators)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `sound/fixes@24530a89` / `luna-s1-w34` + `library-s1-w34`)
- **Affected Subsystem**:
  - `library/std/collections/vec.fl:473-504` (`try_append` / `append`: self-aliasing `v.append(v.ref)` duplicates raw bytes of non-`Copy` elements like `Box<T>` → double-free / double-drop; also omits `outcomes kill(self.buffer())` and `kill(other.buffer())`)
  - `library/std/collections/vec.fl:175, 240, 261, 297, 316, 325, 350, 354, 373, 405, 418, 428, 473, 497, 551, 569` (`ensure_spare`, `try_shrink_to_fit`, `shrink_to_fit`, `try_push`, `pop`, `try_insert`, `insert`, `remove`, `swap_remove`, `replace`, `set`, `truncate`, `try_append`, `append`, `try_extend_from_slice`, `extend_from_slice` all omit `outcomes kill(self.buffer())`!)
  - `library/std/collections/vec.fl:506-528` (`with_ref`, `for_each_ref`, `try_for_each_ref` construct `*T` via `raw_ptr(T, ...)` severing provenance from `self.buffer()`, and `for_each_ref` caches `base = self.raw_addr.*` across callback mutations!)
  - `library/std/collections/vec.fl:551-571` (`try_extend_from_slice` / `extend_from_slice`: `v.extend_from_slice(v.as_slice())` calls `reserve_slow` freeing old buffer before `copy_bytes_nonoverlapping` reads `src.as_addr()`!)
  - `library/std/collections/binary_heap.fl:52, 145, 151, 155` (`clear`, `try_push`, `push`, `pop` all omit `outcomes kill(self.data.buffer())` while `peek_ref` returns `&self.data.buffer() ?*T`!)

## Authoritative `docs/` Citation

- [`docs/memory/reachability.md`](../docs/memory/reachability.md): Every container mutator that reallocates, moves out, overwrites, or drops elements observed by `&self.buffer()` views MUST declare `outcomes kill(self.buffer())` (and `kill(other.buffer())` when draining another container).
- [`docs/memory/unsafe.md`](../docs/memory/unsafe.md): Safe wrappers around `copy_bytes_nonoverlapping`, `raw_read`, `raw_write`, and `raw_ptr` must uphold affine ownership (never duplicating non-`Copy` values), non-aliasing preconditions, and valid memory provenance for all safe inputs.

## Minimal Self-Contained Repros

### Repro 1 — 1-Line Safe Double-Drop & Safe `Box<i32>` Double-Free / Heap UAF via `v.append(v.ref)` (`vec_self_append_df2.fl`, `vec_self_append_box_uaf.fl`)

```flurry
use std.collections.Vec;
use std.mem.Box;

pub fn main() -> i32 {
    var v = Vec<Box<i32>>.new();
    v.push(Box<i32>.new(11));
    -- Self-aliasing append duplicates Box<i32>(11)'s heap pointer into slot 1!
    v.append(v.ref);
    -- Pop & drop slot 1 -> FREES Box<i32>(11) while slot 0 STILL OWNS IT!
    if true {
        let popped = v.pop();
        let _ = popped;
    }
    -- Reclaim freed Box heap slot with 99!
    let _reuse = Box<i32>.new(99);
    let p = v.get_ref(0usize) match {
        b? => b.as_ptr(),
        null => builtin.control.runtime_abort(),
    };
    p.*
}
```

### Repro 2 — Safe Heap UAF via `Vec.pop()`, `Vec.truncate()`, `Vec.append()`, `Vec.set()`, and `Vec.with_ref()` (`vec_pop_trunc_uaf.fl`, `vec_with_ref_and_set_uaf.fl`)

```flurry
use std.collections.Vec;
use std.mem.Box;

fn vec_pop_box_uaf() -> i32 {
    var v = Vec<Box<i32>>.new();
    v.push(Box<i32>.new(22));
    let p_box = v.get_ref(0usize) match { p? => p, null => builtin.control.runtime_abort() };
    let p_val = p_box.as_ptr();
    if true { let popped = v.pop(); let _ = popped; }
    let _reuse = Box<i32>.new(77);
    p_val.*
}

fn vec_truncate_box_uaf() -> i32 {
    var v = Vec<Box<i32>>.new();
    v.push(Box<i32>.new(33));
    let p_box = v.get_ref(0usize) match { p? => p, null => builtin.control.runtime_abort() };
    let p_val = p_box.as_ptr();
    v.truncate(0usize);
    let _reuse = Box<i32>.new(88);
    p_val.*
}

fn leak_vec_with_ref() -> *i32 {
    var v = Vec<i32>.new();
    v.push(11);
    v.with_ref(0usize, |p: *i32| -> *i32 { p }) match { ptr? => ptr, null => builtin.control.runtime_abort() }
}
```

### Repro 3 — Safe Reallocation UAF via `BinaryHeap.{push, pop, clear}` (`bheap_uaf.fl`, `bheap_methods_uaf.fl`)

```flurry
use std.collections.BinaryHeap;

pub fn main() -> i32 {
    var h = BinaryHeap<i32>.new();
    h.push(11);
    let p = h.peek_ref() match { ptr? => ptr, null => builtin.control.runtime_abort() };
    var i: i32 = 0;
    while i < 64 { h.push(i); i = i + 1; }
    var decoy = BinaryHeap<i32>.new();
    decoy.push(88); decoy.push(88); decoy.push(88); decoy.push(88);
    p.*
}
```

### Repro 4 — Safe Self-Reallocation `copy_bytes_nonoverlapping` UAF via `v.extend_from_slice(v.as_slice())` (`vec_self_extend_uaf.fl`)

```flurry
use std.collections.Vec;

pub fn main() -> i32 {
    var v = Vec<i32>.with_capacity(4usize);
    v.push(10); v.push(20); v.push(30); v.push(40);
    -- len == cap == 4: reserve_slow frees old buffer, then copy_bytes_nonoverlapping reads dangling src!
    v.extend_from_slice(v.as_slice());
    v.len().as(i32)
}
```

## Expected vs Actual Output

Commands executed with `tmp/formals/deep-audit/luna-current` (`sound/fixes@24530a89`, `--sysroot tmp/formals/deep-audit/library-s1-w34`):

| Repro | Expected | Actual |
|---|---|---|
| `vec_self_append_df2.fl` (1 `Tracked` + `v.append(v.ref)`) | 1 Drop (or no-op / rejected) | **`DF2_DROPS=2`** (single non-`Copy` object dropped TWICE!) |
| `vec_self_append_box_uaf.fl` (`Vec<Box<i32>>` + `v.append(v.ref)`) | Safe (no duplicate `Box` ownership) | **`SA_BOX_O0=99`** (live heap UAF + double-free!) |
| `vec_pop_trunc_uaf.fl` (`pop` + `truncate` + `append` UAFs) | `luna check` error `E7302` on all 3 | **`VEC_PT_CHECK=0`**, **`VEC_PT_O0=220`**, **`VEC_PT_O2=220`** (`77 + 88 + 55`) |
| `vec_with_ref_and_set_uaf.fl` (`with_ref` + `set` UAFs) | `luna check` errors `E7306` / `E7302` | **`WRS_O0=143`**, **`WRS_O2=143`** (`44 + 99`) |
| `bheap_uaf.fl` (`BinaryHeap.push` realloc UAF) | `luna check` error `E7302` | **`BHEAP_O0=88`**, **`BHEAP_O2=88`** |
| `bheap_methods_uaf.fl` (`BinaryHeap.clear` + `pop` UAFs) | `luna check` error `E7302` | **`BHEAP_M_CHECK=0`** |
| `vec_self_extend_uaf.fl` (`v.extend_from_slice(v.as_slice())`) | `E7302` or safe self-overlap handling | **`SELF_EXT_CHECK=0`**, **`SELF_EXT_O0=8`** (reads freed old buffer in `copy_bytes_nonoverlapping`) |

## Formal Z3 Proof

Verified via `python3 tmp/formals/deep-audit/round-84a05d05/verify_w22_soundness.py` (4/4 PASS):
- `[PASS 1]` `Vec.append(v.ref)` double-ownership proven: `addr_self == addr_other => owners_after = 2 > 1`.
- `[PASS 2]` Missing `kill(self.buffer())` UAF proven across `Vec` & `BinaryHeap` mutators.
- `[PASS 3]` `Vec.extend_from_slice(v.as_slice())` self-reallocation UAF proven (`4 + 4 > 4` frees old buffer before memcpy).
- `[PASS 4]` `Vec.with_ref` `raw_ptr` provenance erasure escape proven.

## Root Cause Analysis

1. **`Vec.try_append` (`vec.fl:473-495`) does not check pointer equality `self == other` (nor require disjointness)**:
   - When `self` and `other` point to the same `Vec`, `try_reserve(other_len)` reallocates `self` (updating `self.raw_addr.* == other.raw_addr.*`), `copy_bytes_nonoverlapping` bitwise-copies `T` elements (even non-`Copy` `Box<T>` / `Drop` / `Linear`!), `other.raw_len.* = 0` is immediately overwritten by `self.raw_len.* = next_len`, leaving `2 * len` elements owning each heap allocation twice!
2. **Missing `outcomes kill(self.buffer())` across 14+ `Vec` methods and 4 `BinaryHeap` methods**:
   - Only `try_reserve`, `reserve`, `push_raw`, `push`, `clear`, `extend_from_raw`, `try_extend_from_str`, `extend_from_str` in `vec.fl` declare `outcomes kill(...)`. All other mutating methods (`ensure_spare`, `try_shrink_to_fit`, `shrink_to_fit`, `try_push`, `pop`, `try_insert`, `insert`, `remove`, `swap_remove`, `replace`, `set`, `truncate`, `try_append`, `append`, `try_extend_from_slice`, `extend_from_slice`) and all mutating methods on `BinaryHeap` (`clear`, `try_push`, `push`, `pop`) omit `outcomes kill(self.buffer())` / `kill(self.data.buffer())`.
3. **`Vec.with_ref` / `for_each_ref` / `try_for_each_ref` (`vec.fl:506-528`)**:
   - Construct `*T` with `raw_ptr(T, slot_address(...))`, severing provenance from `self.buffer()`, and `for_each_ref` caches `base = self.raw_addr.*` before iterating so re-entrant push/realloc inside `f` causes immediate heap UAF.
4. **`Vec.try_extend_from_slice` (`vec.fl:551-567`)**:
   - Calls `reserve_slow` before reading `src.as_addr()`, so when `src` aliases `self.buffer()`, `src.as_addr()` points to freed memory.

## Recommended Fix

1. In `Vec.try_append`, check `if unsafe { builtin.mem.ptr_addr(self) == builtin.mem.ptr_addr(other) } { return; }` (identical to Rust's `Vec::append` / or statically reject aliased `self` & `other` via `outcomes`), AND add `outcomes ... kill(self.buffer()) and kill(other.buffer())`.
2. Add `outcomes ... kill(self.buffer())` to all 16 mutating methods of `Vec` (`ensure_spare`, `try_shrink_to_fit`, `shrink_to_fit`, `try_push`, `pop`, `try_insert`, `insert`, `remove`, `swap_remove`, `replace`, `set`, `truncate`, `try_append`, `append`, `try_extend_from_slice`, `extend_from_slice`) and `outcomes ... kill(self.data.buffer())` to `BinaryHeap.{clear, try_push, push, pop}`.
3. In `Vec.try_extend_from_slice`, handle (or statically forbid via `kill(self.buffer())` + `read(src)`) self-overlapping `src` within `[old_addr, old_addr + old_cap * stride)` by adjusting `src_addr` to the new buffer offset after `reserve_slow` (and using `copy_bytes` instead of `copy_bytes_nonoverlapping` when overlapping).
4. In `Vec.with_ref` / `for_each_ref` / `try_for_each_ref`, derive element pointers via `self.get_ref(i)` (preserving `&self.buffer()` provenance) instead of raw `raw_ptr(T, ...)` and do not cache stale `base`/`len` across arbitrary user callbacks.
