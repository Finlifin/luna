# Issue 0105: `std.mem` Safe Allocator Forgery (`ScratchAllocator`/`FixedBufferAllocator`/`RawBlock`/`Allocator`), Safe Bulk-Reset UAF (`ArenaAllocator`/`PoolAllocator`), `Box.leak` Local-Allocator UAF, and `Rc.as_ptr` Safe Mutable Aliasing UAF

- **Severity**: Sev-0 (100%-safe arbitrary address `SIGSEGV`, arbitrary heap memory overwrite / type confusion, bulk-reset heap UAF, local-allocator leak UAF, and single-threaded `Rc` mutable aliasing UAF)
- **Status**: Partial — allocator contract and bulk-reset gates landed (`782ce37a`: `unsafe trait Allocator`, `unsafe` reset/rewind, `Box.leak`/`into_raw` `&alloc *T`; `Rc`/`Arc` aliasing via `fc32081f`); remaining: DR-0012 B1 HO-DOSL `outcomes kill(self.alloc_state_view())` wiring to replace the interim `unsafe fn` reset gates. Originally: Open on `dev@84a05d05` / `luna-s1-w12` (`sound/fixes@5992ce01`)
- **Affected Subsystem**:
  - `library/std/mem/scratch.fl:25, 37, 61, 67, 102` (`ScratchAllocator.{from_raw_parts, from_raw_block, rewind, reset, alloc_bytes}`)
  - `library/std/mem/arena.fl:65, 107, 114, 455, 502, 574` (`FixedBufferAllocator.{from_raw_block, rewind, reset}`, `ArenaAllocator.{rewind, reset_retain, reset}`)
  - `library/std/mem/pool.fl:127, 168` (`PoolAllocator.{reset_retain, reset}`)
  - `library/std/mem/allocator.fl:42, 77` (`RawBlock.from_raw_parts` safe, `trait Allocator` safe)
  - `library/std/mem/boxed.fl:82, 100` (`Box.{into_raw, leak}` omit `&allocator` reachability / static-allocator requirement)
  - `library/std/mem/rc.fl:122` (`Rc.as_ptr` exposes safe mutable `*T` on shared-ownership `Rc<T>`)
  - Related design review: `tmp/flurry-design-review/DR-0012-runtime-dependent-allocator-safety-reset-and-leak-contract.md`

## Authoritative Specification

- `docs/type/runtime-dependent-type.md:27`:
  > "依赖对象必须在需要它的操作处可取得，并满足相应资源有效性要求。捕获依赖不会自动延长对象或底层分配的生命。"
- `docs/program-verification/safety.md` & `docs/resource-management/reachability.md`:
  - Safe code must not be able to forge arbitrary `usize` addresses into dereferenceable pointers, alias live heap allocations, dereference freed arena/pool slabs, or perform single-threaded mutable aliasing UAF through shared-ownership smart pointers.
  - Note that `Arc.as_ptr` (`library/std/mem/arc.fl:252-264`) was ALREADY changed to `pub unsafe fn as_ptr` specifically because Flurry `*T` permits mutation; `Rc.as_ptr` (`library/std/mem/rc.fl:122`) was missed and remains `pub fn as_ptr`.

## Minimal Self-Contained Repros

### Repro A — `ScratchAllocator.from_raw_parts` Safe Arbitrary `SIGSEGV` & Memory Overwrite (`p2b_scratch_arb_sigsegv.fl`, `p2a_scratch_type_confusion.fl`)

```flurry
-- 100%-safe SIGSEGV at arbitrary address 0x1000:
use std.mem.{Box, ScratchAllocator};

pub fn main() -> i32 {
    var scratch = ScratchAllocator.from_raw_parts(0x1000usize, 64usize);
    let b = Box<u64, .A = ScratchAllocator, .allocator = scratch.ref>.new(42u64) match {
        v! => v,
        error _ => return 1,
    };
    b.get().as(i32)
}
```

```flurry
-- 100%-safe overwrite of a live Box<u64> (11 -> 77):
use std.mem.{Box, ScratchAllocator};

pub fn main() -> i32 {
    var victim = Box<u64>.new(11u64);
    let addr = victim.address();
    var scratch = ScratchAllocator.from_raw_parts(addr, 8usize);
    let forged = Box<u64, .A = ScratchAllocator, .allocator = scratch.ref>.new(77u64) match {
        b! => b,
        error _ => return 1,
    };
    let _ = forged.get();
    victim.get().as(i32)
}
```

(Identical 100%-safe overwrite via `FixedBufferAllocator.from_raw_block(RawBlock.from_raw_parts(addr, lay))` in `p2c_fixedbuf_type_confusion.fl` and via a safe user `impl Allocator` in `p2f_safe_fake_allocator.fl`.)

### Repro B — `ArenaAllocator.reset_retain()` & `PoolAllocator.reset_retain()` Safe Aliasing / Heap UAF (`p2d_arena_reset_uaf.fl`, `p2e_pool_reset_uaf.fl`)

```flurry
use std.mem.{ArenaAllocator, Box};

pub fn main() -> i32 {
    var arena = ArenaAllocator.new();
    let b1 = Box<u64, .A = ArenaAllocator, .allocator = arena.ref>.new(11u64) match {
        b! => b,
        error _ => return 1,
    };
    arena.reset_retain(); -- SAFE! Rewinds cursor while b1 is still live!
    let b2 = Box<u64, .A = ArenaAllocator, .allocator = arena.ref>.new(99u64) match {
        b! => b,
        error _ => return 2,
    };
    let _ = b2.get();
    b1.get().as(i32) -- Returns 99 (b1 silently aliased by b2; `arena.reset()` frees slab under b1!)
}
```

### Repro C — `Box.leak()` with Local `ArenaAllocator` Escapes Freed Slab (`p3e_box_leak_arena_uaf.fl`)

```flurry
use std.mem.{ArenaAllocator, Box};

fn leak_from_local_arena() -> *i32 {
    var arena = ArenaAllocator.new();
    let b = Box<i32, .A = ArenaAllocator, .allocator = arena.ref>.new(42) match {
        v! => v,
        error _ => {
            var fallback = Box<i32>.new(0);
            return fallback.leak();
        },
    };
    b.leak() -- Returns `*i32` with NO `&arena`; `arena` drops and frees the slab!
}

pub fn main() -> i32 {
    let p = leak_from_local_arena();
    var churn = ArenaAllocator.new();
    let c = Box<i32, .A = ArenaAllocator, .allocator = churn.ref>.new(99) match {
        v! => v,
        error _ => return 1,
    };
    let _ = c.get();
    p.*
}
```

### Repro D — `Rc.as_ptr()` Safe Single-Threaded Mutable Aliasing Heap UAF (`p3d_rc_as_ptr_alias_uaf.fl`)

```flurry
use std.mem.{Rc, Box};

pub fn main() -> i32 {
    var r1 = Rc<Box<i32>>.new(Box<i32>.new(42));
    var r2 = r1.clone();
    let p: *i32 = r1.as_ptr().as_ptr();
    -- Mutate through aliased handle r2, dropping the old Box<i32> while `p` still points to it!
    r2.as_ptr().* = Box<i32>.new(10);
    var churn = Box<i32>.new(99);
    let _ = churn.get();
    p.*
}
```

## Expected vs Actual Output

- **Expected**: All 8 exploits MUST be rejected in safe code (either requiring `unsafe` for raw-memory allocator construction/bulk-reset/`Rc.as_ptr`, or enforcing `&allocator` / view invalidation on `reset`/`leak`).
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` = `luna-s1-w12`, `--sysroot tmp/formals/deep-audit/library-s1-w12`):
  - `p2b_scratch_arb_sigsegv.fl`: `luna check` **exit 0**; O0 exit **`-11` (`SIGSEGV`)** | O2 exit **`-11` (`SIGSEGV`)**
  - `p2a_scratch_type_confusion.fl`: `luna check` **exit 0**; O0 exit **`77`** | O2 exit **`77`**
  - `p2c_fixedbuf_type_confusion.fl`: `luna check` **exit 0**; O0 exit **`88`** | O2 exit **`88`**
  - `p2d_arena_reset_uaf.fl`: `luna check` **exit 0**; O0 exit **`99`** | O2 exit **`99`**
  - `p2e_pool_reset_uaf.fl`: `luna check` **exit 0**; O0 exit **`99`** | O2 exit **`99`**
  - `p2f_safe_fake_allocator.fl`: `luna check` **exit 0**; O0 exit **`66`** | O2 exit **`66`**
  - `p3e_box_leak_arena_uaf.fl`: `luna check` **exit 0**; O0 exit **`99`** | O2 exit **`99`**
  - `p3d_rc_as_ptr_alias_uaf.fl`: `luna check` **exit 0**; O0 exit **`99`** | O2 exit **`99`**
  - Formal Z3 proof in `tmp/formals/deep-audit/round-84a05d05/verify_w15_soundness.py` (T6, T7, T8, T9, T10 PASS).

## Root Cause Analysis

1. **Unchecked safe constructors of raw-memory allocators & `RawBlock`**: `RawBlock.from_raw_parts` (`allocator.fl:42`), `ScratchAllocator.{from_raw_parts, from_raw_block}` (`scratch.fl:25,37`), and `FixedBufferAllocator.from_raw_block` (`arena.fl:65`) are declared safe (`pub pure fn` / `pub fn`), allowing any safe code to point an `Allocator` at an arbitrary `usize` address (`0x1000` or `victim.address()`), which `Box.new`/`Vec.push` then writes to via `unsafe { raw_write(...) }`. Also `ScratchAllocator.alloc_bytes(size, 0)` underflows `align - 1` without checking `align == 0`.
2. **Unchecked safe bulk-reclamation (`reset`/`reset_retain`/`rewind`)**: `ArenaAllocator.{reset, reset_retain, rewind}`, `PoolAllocator.{reset, reset_retain}`, `FixedBufferAllocator.{reset, rewind}`, and `ScratchAllocator.{reset, rewind}` are safe `pub fn`s that deallocate/reuse backing memory while `Box`/`Vec`/`String` values allocated from that allocator remain live (and no `kill` invalidates containers parametrized by `quote .allocator`).
3. **Unchecked safe `Box.leak`/`Box.into_raw` on non-static allocators**: `Box.into_raw(self) -> *T` (`boxed.fl:82`) and `Box.leak(self) -> *T` (`boxed.fl:100`) return an untracked `*T` even when `.allocator` is a local `ArenaAllocator`/`PoolAllocator`/`FixedBufferAllocator` whose `Drop` frees the leaked block on scope exit.
4. **Safe mutable `Rc.as_ptr` on aliased shared storage**: `Rc.as_ptr(*self) -> &self.pointee() *T` (`rc.fl:122`) returns a mutable Flurry `*T`. Cloning `r2 = r1.clone()` creates two distinct locals sharing one `RcBox<T>`, so mutating/replacing via `r2.as_ptr().*` frees inner heap allocations (`Box`/`Vec`/`String`) without invalidating views derived from `r1.as_ptr()`. (Unlike `Arc`, which already fixed this via `ArcRef<T>` + `pub unsafe fn as_ptr`.)
5. **Safe `trait Allocator` contract gap**: See `tmp/flurry-design-review/DR-0012-runtime-dependent-allocator-safety-reset-and-leak-contract.md` for the language-level design decision on `unsafe trait Allocator` vs capability-based `unsafe fn RawBlock.from_raw_parts` and allocator-level `kill`/lifetime tracking for `reset`/`leak`.

## Recommended Fix

1. **Immediate stdlib safety fixes**:
   - Mark `RawBlock.from_raw_parts`, `ScratchAllocator.{from_raw_parts, from_raw_block}`, and `FixedBufferAllocator.from_raw_block` as `unsafe fn` (and add a safe `from_slice(buf: Slice<u8>) -> &buf Self` constructor with reachability tracking, plus check `align == 0` in `ScratchAllocator.alloc_bytes`).
   - Mark `ArenaAllocator.{reset, reset_retain, rewind}`, `PoolAllocator.{reset, reset_retain}`, `FixedBufferAllocator.{reset, rewind}`, and `ScratchAllocator.{reset, rewind}` as `unsafe fn` until allocator-region `kill` invalidation is designed and implemented per `DR-0012`.
   - Restrict `Box.leak(self) -> *T` to static/default allocator (`requires Id<alloc> == Id<DefaultAllocator.default>`) OR return `&alloc *T` (and mark `Box.into_raw` accordingly) so leaked blocks cannot outlive local allocators.
   - Mirror `Arc`'s design on `Rc`: mark `Rc.as_ptr` as `pub unsafe fn as_ptr`, expose safe read-only `RcRef<T>` / `get_mut(*self) -> ?*T` (when `strong_count() == 1`), and update `Rc.with_ref` (cf. Issue `0103`).
2. **Design decision**: Resolve `DR-0012` for `trait Allocator` safety (`unsafe trait` vs capability-based `RawBlock`) and safe scoped/checked `ArenaAllocator.reset()`.
