# Issue 0201: `std.sync.stm` Permits 100%-Safe Heap UAF, Arbitrary-Address Type Confusion (`SIGSEGV` at `-O0`/`-O2`), and `or_else` OOM Double-Free

- **Severity**: Sev-0 (100%-safe heap use-after-free & double-free on dropped local `TVar`, 100%-safe arbitrary-address dereference / type confusion crashing with `SIGSEGV` (`139`) at `-O0` and `-O2`, and double-drop/double-free in `Tx.merge_writes_from` on partial OOM)
- **Status**: Resolved on branch `swarm/fix-stdlib` (commit `fc32081f`, merged to `dev@59fa191b`) — backed `TVar` with atomic refcounted `TVarCellHeader` and type-erased cell teardown across `Tx.reads`/`Tx.writes` so dropped/retried/rolled-back transactions cannot UAF or double-free.
- **Affected Subsystem**: `library/std/sync/stm.fl` (`Tx.read` lines 493–537, `Tx.write` lines 544–601, `Tx.merge_writes_from` lines 640–676, `Tx.commit` lines 802–864)

## Authoritative `docs/` Citations

- `docs/resource-management/reachability.md`:
  - Any handle/log that retains pointers or raw addresses derived from an argument (`tv: *TVar<...>`) for later dereference must declare the reachability/lifetime relationship so the referent cannot be dropped while the handle still references it.
- `docs/resource-management/drop-elaboration.md`:
  - Every owned heap allocation must be dropped and deallocated at most once (no use-after-free or double-free).

## Root Cause Analysis

`library/std/sync/stm.fl` has two severe memory-safety bugs in its `Tx` log management:

1. **Untracked raw `header_addr`/`value_addr` in `Tx.reads`/`Tx.writes` without `TVar` lifetime/reachability binding or type identity (`stm.fl:493-601, 802-864`)**:
   - `Tx.read(*self, tv: *TVar<...>)` and `Tx.write(*self, tv: *TVar<...>, value: T)` extract raw `usize` addresses (`tv.header_addr()`, `tv.value_addr()`) and store them in `self.reads` / `self.writes` with **no reachability tie** keeping `tv` alive until `tx` completes, and **no type identity tag** on `WriteEntry`.
   - **Consequence A (Heap UAF + Double-Free at commit)**: Creating a local `TVar<TrackBox>` inside `atomically`, calling `tx.write(local_tv.ref, ...)`, and letting `local_tv` drop before `atomically` returns frees `TVarCell<TrackBox>` (dropping its `Box<i32>` once). `tx.commit()` then dereferences the freed `header_addr` and `value_addr`, acquires the freed lock, `raw_read`s the already-freed `TrackBox`, overwrites freed heap memory, and **drops & frees `Box<i32>` a second time**. (Similarly, `tx.read(local_tv.ref)` + `tx.retry()` reads freed `header_addr` in `any_read_changed()`.)
   - **Consequence B (100%-Safe Arbitrary-Address Type Confusion -> `SIGSEGV`)**: Inside a single `atomically` block, dropping `tv1: TVar<FakeWords>` after `tx.write(tv1.ref, FakeWords { w0: 0x4141414141414141, ... })` frees its cell. Allocating `tv2: TVar<RealBox>` of matching cell size reuses the exact same heap address `header_addr`. Calling `tx.read(tv2.ref)` calls `find_staged_addr_chain(h_addr)`, matches `tv1`'s `WriteEntry` purely by `header_addr: usize`, casts `staged_addr` (containing `FakeWords`) to `*RealBox` via `raw_ptr(RealBox, staged_addr)` (`stm.fl:508`), and calls `RealBox.clone()` -> dereferences `0x4141414141414141` -> **live hardware `SIGSEGV` (`139`) in 100%-safe code**!

2. **Partial-transfer OOM double-drop & double-free in `Tx.merge_writes_from` (`stm.fl:640-676`)**:
   ```flurry
   while i < n {
       ...
       null => {
           self.writes.try_push(entry)! {
               _ => return error StmErr.Conflict,
           };
       },
   }
   child.writes.clear();
   ```
   When `child.writes` has multiple entries `[w0, w1, ...]` and `self.writes.try_push(entry)` fails with `AllocErr` at index `i >= 1`, `merge_writes_from` returns `error StmErr.Conflict` **without clearing `child.writes[0..i]`** (and without marking `entry.committed = true` in `child.writes`). Consequently, entries `0..i-1` remain owned by **both** `self.writes` and `child.writes`, so both `child.drop()` and `self.drop()` invoke `entry.drop_fn(entry.staged_addr)` and `alloc.deallocate(entry.staged_addr)` on the exact same staged allocations -> **double-drop + double-free**! (Note: live execution of custom-allocator `Tx.write` is currently also blocked by compiler bug Issue `0202`, which crashes even earlier with `SIGSEGV`.)

## Minimal Self-Contained Repros

### Repro 1: 100%-safe heap UAF + double-drop when local `TVar` drops before commit (`O0=1`, `O2=1`)

File: `tmp/formals/deep-audit/round-84a05d05/w62_stm/w62_2a_stm_uaf_and_type_confusion.fl`

```flurry
use std.sync.{Send, Sync};
use std.mem.Box;
use std.sync.stm.{StmErr, TVar, Tx, atomically};
use std.sync.atomics.{AtomicOrdering, AtomicU32, static_atomic_u32};

static DROPS: AtomicU32 = static_atomic_u32(0u32);

struct TrackBox {
    b: Box<i32>,
}

impl Clone for TrackBox {
    fn clone(*self) -> Self {
        TrackBox { b: Box<i32>.new(self.b.get()) }
    }
}

impl Drop for TrackBox {
    fn drop(*self) {
        let _ = DROPS.fetch_add(1u32, AtomicOrdering.relaxed);
    }
}

impl Send for TrackBox {}
impl Sync for TrackBox {}

pub fn main() -> i32 {
    let d_before = DROPS.load(AtomicOrdering.relaxed);
    let r = atomically(|tx: *Tx| -> !StmErr i32 {
        do {
            let local_tv = TVar<TrackBox>.new(TrackBox { b: Box<i32>.new(111) });
            tx.write(local_tv.ref, TrackBox { b: Box<i32>.new(222) })!;
        };
        42
    });
    let d_after = DROPS.load(AtomicOrdering.relaxed);
    if r == 42 and (d_after - d_before) >= 2u32 { 1 } else { 0 }
}
```

### Repro 2: 100%-safe arbitrary-address type confusion (`FakeWords -> RealBox`) -> live `SIGSEGV` (`O0=139`, `O2=139`)

File: `tmp/formals/deep-audit/round-84a05d05/w62_stm/w62_2b_stm_type_confusion.fl`

```flurry
use std.mem.Box;
use std.sync.{Send, Sync};
use std.sync.stm.{StmErr, TVar, Tx, atomically};

struct FakeWords { w0: usize, w1: usize, w2: usize }
impl Clone for FakeWords {
    fn clone(*self) -> Self { FakeWords { w0: self.w0.*, w1: self.w1.*, w2: self.w2.* } }
}
impl Send for FakeWords {}
impl Sync for FakeWords {}

struct RealBox { b: Box<i32> }
impl Clone for RealBox {
    fn clone(*self) -> Self { RealBox { b: Box<i32>.new(self.b.get()) } }
}
impl Send for RealBox {}
impl Sync for RealBox {}

pub fn main() -> i32 {
    atomically(|tx: *Tx| -> !StmErr i32 {
        do {
            let tv1 = TVar<FakeWords>.new(FakeWords { w0: 0usize, w1: 0usize, w2: 0usize });
            tx.write(tv1.ref, FakeWords { w0: 0x4141414141414141usize, w1: 4usize, w2: 4usize })!;
        };
        let tv2 = TVar<RealBox>.new(RealBox { b: Box<i32>.new(99) });
        let forged: RealBox = tx.read(tv2.ref)!;
        forged.b.get()
    })
}
```

## Exact Expected vs Actual Output

On `luna-s1-wave18` (`dev@ba924ba9`):
- **Repro 1 (`w62_2a`)**: Expected compile-time reachability rejection (cannot drop `local_tv` while `tx` retains references to it) OR reference-counted `TVarCell` keeping the cell alive; Actual **`CHECK=0`**, **`O0=1`**, **`O2=1`** (live heap UAF + double-drop on freed `TVarCell`!).
- **Repro 2 (`w62_2b`)**: Expected compile-time rejection or safe isolation (no type confusion); Actual **`CHECK=0`**, **`O0=139` (`Segmentation fault`)**, **`O2=139` (`Segmentation fault`)**!

## Z3 Formal Proof Summary

Script: `tmp/formals/deep-audit/round-84a05d05/w62_union/verify_w62_soundness.py` (`check_0201_stm_aba_and_oom`):
- Confirms both ABA type confusion (`freed1 ∧ addr2 == addr1 ∧ ty1 != ty2`) and `merge_writes_from` OOM double-free (`oom_idx = 1 > 0` entries doubly owned by `self.writes` and `child.writes`).

## Recommended Fix

1. **Prevent `TVarCell` UAF and ABA type confusion**:
   - Either make `TVarCell<T>` internally reference-counted (strong refcount in `TVarCellHeader` + type-erased cell destructor, incrementing refcount when logged in `Tx.reads`/`Tx.writes` and decrementing in `Tx.discard_writes`/`Tx.reset`, which also guarantees `header_addr` is never freed or reused for a different `T` while `Tx` is alive!),
   - AND/OR bind `TVar` lifetime to `Tx` via reachability + record `TypeId` on `WriteEntry` as defense-in-depth.
2. **Fix `Tx.merge_writes_from` partial-OOM double-free (`stm.fl:640-676`)**:
   - Pre-reserve `self.writes.try_reserve(child.writes.len())!` BEFORE transferring any entry from `child.writes` (so no push inside the loop can fail with OOM!), AND/OR mark each transferred `child.writes[i].committed = true` (or zero `staged_addr`) immediately upon moving ownership into `self.writes`.
3. **Also verify `commit_tvar_value` drop order**: Defer calling `retire_value(old_val)` until **after** `release_locked_writes` (step 6) so a `Drop` impl calling `read_atomic()` or `atomically()` cannot deadlock while write locks are held.
