# Issue 0090: `std` Soundness Sweep — `Atomic.get_mut` Safe Non-Atomic Race, `CString.as_ptr` Untracked Escape UAF, `BinaryHeap.peek_ref` Realloc UAF, and `ScratchAllocator.from_raw_block` Forgery

- **Severity**: Critical (Sev-0 Heap UAF, Concurrency Data Race & Arbitrary Pointer Forgery)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `sound/fixes@5992ce01` / `luna-s1-w12`)
- **Affected Subsystem**:
  - `library/std/sync/atomics.fl` (`Atomic.get_mut`, `L198–200`)
  - `library/std/ffi/c_str.fl` (`CStr.as_ptr` `L81`, `CString.as_ptr` `L166`)
  - `library/std/collections/binary_heap.fl` (`clear` `L52`, `peek_ref` `L56`, `try_push` `L145`, `push` `L151`, `pop` `L155`)
  - `library/std/mem/scratch.fl` (`ScratchAllocator.from_raw_block` `L37`)
- **Authoritative Spec Citations**:
  - `docs/resource-management/pointers.md` (Flurry `*T` permits direct non-atomic writes; shared `Sync` atomics cannot safely hand out raw `*T`)
  - `docs/resource-management/memory-views.md` & `docs/resource-management/reachability.md` (borrowed pointers must declare reachability and be invalidated by container reallocation/clear)
  - `docs/program-verification/safety.md` (safe code must prevent UAF, data races, and arbitrary address forgery)

---

## Summary

Four remaining safe-API soundness bugs discovered across `library/std`:

1. **Defect A — `Atomic<T>.get_mut(*self) -> &self.inner *T` (`library/std/sync/atomics.fl:198`)**:
   - `AtomicUsize` / `AtomicI32` / `AtomicBool` etc. are `Sync` types shared across threads, yet `get_mut(*self)` takes a shared `*self` and returns a safe **non-atomic writable `*T`** directly to `self.inner`!
   - Any safe code can perform unsynchronized non-atomic writes (`a.get_mut().* = 77usize`) concurrently with atomic loads/stores on another thread — a 100%-safe data race on every atomic primitive.
2. **Defect B — `CString.as_ptr(*self) -> *u8` (`c_str.fl:166`) & `CStr.as_ptr(self) -> *u8` (`c_str.fl:81`)**:
   - Neither method declares a reachability annotation (`&self.buffer()` / `&self`), AND both return a safe **writable `*u8`**!
   - Returning `cs.as_ptr()` from a function drops and frees the `CString` while the returned `*u8` escapes with **zero diagnostics**, reading corrupted freed heap memory (`run O0/O2: rc=87 ('W')` after allocating `"WORLD"` in place of freed `"hello"`!).
   - Furthermore, safe code can overwrite the trailing NUL byte (`cs.as_ptr()`) breaking `CString`/`CStr` NUL-termination invariants.
3. **Defect C — `BinaryHeap.{try_push, push, pop, clear}` Omit `outcomes kill(self.data.buffer())` (`binary_heap.fl:52,145–160`)**:
   - `BinaryHeap.peek_ref(*self) -> &self.data.buffer() ?*T` (`L56`) returns a borrowed pointer into `self.data.buffer()`, but `push` / `try_push` / `pop` / `clear` omit `outcomes kill(self.data.buffer())` (unlike `Vec.push`).
   - Calling `h.push(...)` 1000 times reallocates and frees the heap buffer without invalidating `p` from `h.peek_ref()`, causing **100%-safe heap UAF (`run O0/O2: rc=99`)**!
4. **Defect D — Safe `ScratchAllocator.from_raw_block(block: RawBlock)` (`library/std/mem/scratch.fl:37`)**:
   - Identical to `FixedBufferAllocator.from_raw_block` in Issue `0074`, `ScratchAllocator.from_raw_block` is a safe `pub fn` trusting `RawBlock.from_raw_parts(0x1234usize, lay)` as writable backing storage!

---

## Minimal Self-Contained Repros

### Repro 1: `AtomicUsize.get_mut()` Safe Non-Atomic Write (`atomic_get_mut_nonatomic_race.fl`)
File: `tmp/formals/deep-audit/round-84a05d05/w10_probes/atomic_get_mut_nonatomic_race.fl`
```flurry
use std.sync.atomics.{AtomicUsize, AtomicOrdering};

pub fn main() -> i32 {
    let a = AtomicUsize.new(10usize);
    let p: *usize = a.get_mut();
    p.* = 77usize;
    a.load(AtomicOrdering.relaxed).as(i32)
}
```

### Repro 2: `CString.as_ptr()` Escaping Dropped `CString` (`cstring_as_ptr_escape_uaf.fl`)
File: `tmp/formals/deep-audit/round-84a05d05/w10_probes/cstring_as_ptr_escape_uaf.fl`
```flurry
use std.ffi.CString;

fn make_dangling_c_ptr() -> ?*u8 {
    let cs = CString.new("hello")! { _ => return null };
    cs.as_ptr()
}

pub fn main() -> i32 {
    let p? = make_dangling_c_ptr() else { return 1i32; };
    let cs2 = CString.new("WORLD")! { _ => return 2i32 };
    let b = p.*.as(i32);
    let _ = cs2;
    b
}
```

### Repro 3: `BinaryHeap.peek_ref()` Surviving `push()` Reallocation (`binary_heap_peek_ref_realloc_uaf.fl`)
File: `tmp/formals/deep-audit/round-84a05d05/w10_probes/binary_heap_peek_ref_realloc_uaf.fl`
```flurry
use std.collections.BinaryHeap;

pub fn main() -> i32 {
    var h = BinaryHeap<i32>.new();
    h.push(42i32);
    let p? = h.peek_ref() else { return 1i32; };
    var i: i32 = 0i32;
    while i < 1000i32 {
        h.push(i + 100i32);
        i = i + 1i32;
    }
    if p.* == 42i32 { 0i32 } else { 99i32 }
}
```

### Formal Z3 Counterexample
Script: `tmp/formals/deep-audit/round-84a05d05/verify_w10_soundness.py`
```text
[Issue 0090: CString.as_ptr escapes dropped CString] sat [cstring_dropped = True, as_ptr_has_reach_annot = False]
```

---

## Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current` (`luna-s1-w12`, `sound/fixes@5992ce01`) and `--sysroot tmp/formals/deep-audit/library-s1-w12`:

- **Expected**:
  - Repro 1: `Atomic.get_mut` must be `unsafe fn` (or by-value `into_inner(self)`).
  - Repro 2: rejected with `E7306` (`CString.as_ptr` / `CStr.as_ptr` must carry `&self.buffer()` / `&self` AND be `unsafe fn` because `*u8` is writable and could clobber the NUL terminator / `.rodata`).
  - Repro 3: rejected with `E7302` (`BinaryHeap.push` kills `self.data.buffer()`).
- **Actual**:
  - Repro 1 (`atomic_get_mut_nonatomic_race.fl`): `check rc=0`; `run O0/O2` exits **`77`** (non-atomic write through shared `*AtomicUsize`).
  - Repro 2 (`cstring_as_ptr_escape_uaf.fl`): `check rc=0`; `run O0/O2` exits **`87`** (`'W'` from `cs2` reusing freed `"hello"` buffer!).
  - Repro 3 (`binary_heap_peek_ref_realloc_uaf.fl`): `check rc=0`; `run O0/O2` exits **`99`** (freed heap buffer UAF!).

---

## Root Cause & Recommended Fix

1. `library/std/sync/atomics.fl:198`: mark `Atomic.get_mut` as `pub unsafe fn` (exclusive non-atomic access cannot be guaranteed from shared `*self` in Flurry).
2. `library/std/ffi/c_str.fl:81,166`: mark `CStr.as_ptr` (`-> &self *u8`) and `CString.as_ptr` (`-> &self.bytes.buffer() *u8`) as `pub unsafe fn` (keep `as_addr() -> usize` safe, and ensure `as_bytes()`/`as_c_str()` carry proper reachability!).
3. `library/std/collections/binary_heap.fl:52,145–160`: add `outcomes ... and kill(self.data.buffer())` to `clear`, `try_push`, `push`, and `pop`.
4. `library/std/mem/scratch.fl:37`: mark `ScratchAllocator.from_raw_block` as `pub unsafe fn` (and check `ScratchAllocator.reset` / `rewind` alongside Issue `0074`!).
