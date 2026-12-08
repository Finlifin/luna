//! 64-way power-of-2 sharded concurrent open-addressed hash tables with lock-free
//! Acquire/Release reads, per-shard `parking_lot::Mutex` writes, and bounded
//! retired-table retention (zero read-side UAF, zero `RwLock` contention).

use crate::handles::{DeclId, ExtraSlice, TermId};
use parking_lot::Mutex;
use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::cell::UnsafeCell;
use std::marker::PhantomData;
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

/// Default power-of-2 shard count (64 shards -> <2% write contention at 16-32 cores).
pub const DEFAULT_SHARD_COUNT: usize = 64;

/// Initial open-addressed table capacity per shard (must be a power of two).
pub const INITIAL_SHARD_CAPACITY: usize = 256;

/// Cache-line padded wrapper preventing false sharing across cores.
#[repr(C, align(64))]
pub struct CachePadded<T>(pub T);

impl<T> CachePadded<T> {
    #[inline(always)]
    pub const fn new(value: T) -> Self {
        Self(value)
    }
}

impl<T> std::ops::Deref for CachePadded<T> {
    type Target = T;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> std::ops::DerefMut for CachePadded<T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// Single open-addressed slot inside a [`ShardTable`].
#[repr(C)]
pub struct ShardEntry {
    /// High 32 bits of the deterministic 64-bit key hash.
    /// Written strictly BEFORE `value.store(..., Ordering::Release)`;
    /// read strictly AFTER `value.load(Ordering::Acquire) != u32::MAX`.
    pub hash_hi: UnsafeCell<u32>,
    /// Interned handle raw bits; `u32::MAX` denotes an empty slot.
    pub value: AtomicU32,
}

/// Heap-allocated power-of-2 open-addressed hash table.
///
/// Allocated with a contiguous array of `capacity` [`ShardEntry`] items.
/// Once published via `AtomicPtr::store(..., Ordering::Release)`, a `ShardTable`
/// is never deallocated until the owning [`Shard`] is dropped.
pub struct ShardTable {
    pub mask: u32,
    pub capacity: u32,
    entries: *mut ShardEntry,
}

impl ShardTable {
    fn alloc(capacity: usize) -> *mut Self {
        assert!(capacity.is_power_of_two() && capacity <= (u32::MAX as usize / 2));
        let entry_layout = Layout::array::<ShardEntry>(capacity).expect("shard entry layout");
        // SAFETY: `capacity >= 1`, `ShardEntry` has non-zero size, and we initialize
        // every entry's `value` to `u32::MAX` before publishing the pointer.
        let entries = unsafe { alloc_zeroed(entry_layout) as *mut ShardEntry };
        if entries.is_null() {
            std::alloc::handle_alloc_error(entry_layout);
        }
        for i in 0..capacity {
            // SAFETY: `i < capacity`, exclusive ownership before publication.
            unsafe {
                ptr::write(
                    entries.add(i),
                    ShardEntry {
                        hash_hi: UnsafeCell::new(0),
                        value: AtomicU32::new(u32::MAX),
                    },
                );
            }
        }
        Box::into_raw(Box::new(Self {
            mask: (capacity - 1) as u32,
            capacity: capacity as u32,
            entries,
        }))
    }

    /// # Safety
    /// Caller must have exclusive ownership (no concurrent readers remain).
    unsafe fn dealloc(ptr: *mut Self) {
        if ptr.is_null() {
            return;
        }
        // SAFETY: `ptr` was created by `ShardTable::alloc`.
        let boxed = unsafe { Box::from_raw(ptr) };
        let entry_layout =
            Layout::array::<ShardEntry>(boxed.capacity as usize).expect("shard entry layout");
        // SAFETY: `boxed.entries` was allocated with `entry_layout`.
        unsafe {
            dealloc(boxed.entries as *mut u8, entry_layout);
        }
    }

    #[inline(always)]
    fn entry(&self, idx: usize) -> &ShardEntry {
        debug_assert!(idx < self.capacity as usize);
        // SAFETY: `idx < self.capacity` and `self.entries` lives as long as `self`.
        unsafe { &*self.entries.add(idx) }
    }
}

struct ShardWriteState {
    len: u32,
    /// Retired tables kept alive until `Shard::drop` so lock-free readers never UAF.
    /// Geometric doubling keeps total retired memory strictly `< 1.0x` active size.
    retired: Vec<*mut ShardTable>,
}

/// One concurrent shard of an interned handle table (`TermId`, `SymId`, `RuntimeEnvId`).
#[repr(C, align(64))]
pub struct Shard<Id> {
    table: CachePadded<AtomicPtr<ShardTable>>,
    mutate: CachePadded<Mutex<ShardWriteState>>,
    _marker: PhantomData<Id>,
}

// SAFETY: `ShardTable` pointers are published with Release and read with Acquire;
// writes are serialized by `self.mutate`; retired tables live until `Drop`.
unsafe impl<Id: Send> Send for Shard<Id> {}

unsafe impl<Id: Sync> Sync for Shard<Id> {}

impl<Id: Copy> Shard<Id> {
    pub fn new(initial_capacity: usize) -> Self {
        let cap = initial_capacity.max(16).next_power_of_two();
        Self {
            table: CachePadded::new(AtomicPtr::new(ShardTable::alloc(cap))),
            mutate: CachePadded::new(Mutex::new(ShardWriteState {
                len: 0,
                retired: Vec::new(),
            })),
            _marker: PhantomData,
        }
    }

    /// Lock-free read lookup using Acquire loads.
    #[inline]
    pub fn lookup<F>(
        &self,
        full_hash: u64,
        from_raw: impl Fn(u32) -> Id,
        mut matches: F,
    ) -> Option<Id>
    where
        F: FnMut(Id) -> bool,
    {
        let hash_hi = (full_hash >> 32) as u32;
        let table_ptr = self.table.load(Ordering::Acquire);
        // SAFETY: Published table pointer remains valid until `Shard::drop`.
        let table = unsafe { &*table_ptr };
        let mask = table.mask as usize;
        let mut slot = (hash_hi as usize) & mask;
        loop {
            let entry = table.entry(slot);
            let raw = entry.value.load(Ordering::Acquire);
            if raw == u32::MAX {
                return None;
            }
            // SAFETY: `raw != u32::MAX` observed via Acquire synchronizes-with the
            // writer's Release store that occurred after initializing `hash_hi`.
            let entry_hi = unsafe { *entry.hash_hi.get() };
            if entry_hi == hash_hi {
                let id = from_raw(raw);
                if matches(id) {
                    return Some(id);
                }
            }
            slot = (slot + 1) & mask;
        }
    }

    /// Lookup-or-insert with lock-free read fast path and per-shard mutex slow path.
    ///
    /// `alloc_new` is invoked ONLY if the key is still absent after acquiring the
    /// shard write lock, guaranteeing strict deduplication under arbitrary concurrency.
    #[inline]
    pub fn get_or_insert<F, A>(
        &self,
        full_hash: u64,
        from_raw: impl Fn(u32) -> Id,
        to_raw: impl Fn(Id) -> u32,
        mut matches: F,
        alloc_new: A,
    ) -> Id
    where
        F: FnMut(Id) -> bool,
        A: FnOnce() -> Id,
    {
        if let Some(found) = self.lookup(full_hash, &from_raw, &mut matches) {
            return found;
        }
        self.insert_slow(full_hash, from_raw, to_raw, matches, alloc_new)
    }

    #[cold]
    fn insert_slow<F, A>(
        &self,
        full_hash: u64,
        from_raw: impl Fn(u32) -> Id,
        to_raw: impl Fn(Id) -> u32,
        mut matches: F,
        alloc_new: A,
    ) -> Id
    where
        F: FnMut(Id) -> bool,
        A: FnOnce() -> Id,
    {
        let hash_hi = (full_hash >> 32) as u32;
        let mut state = self.mutate.lock();
        let table_ptr = self.table.load(Ordering::Relaxed);
        // SAFETY: We hold `self.mutate` and the table lives until `Shard::drop`.
        let table = unsafe { &*table_ptr };
        let mask = table.mask as usize;
        let mut slot = (hash_hi as usize) & mask;
        loop {
            let entry = table.entry(slot);
            let raw = entry.value.load(Ordering::Relaxed);
            if raw == u32::MAX {
                break;
            }
            // SAFETY: Holding `self.mutate` guarantees exclusive write access; slot is initialized.
            let entry_hi = unsafe { *entry.hash_hi.get() };
            if entry_hi == hash_hi {
                let id = from_raw(raw);
                if matches(id) {
                    return id;
                }
            }
            slot = (slot + 1) & mask;
        }

        let new_id = alloc_new();
        let new_raw = to_raw(new_id);
        debug_assert!(
            new_raw != u32::MAX,
            "u32::MAX is reserved as empty sentinel"
        );

        // Maintain <= 62.5% load factor: `(len + 1) * 8 > capacity * 5`.
        if ((state.len as u64) + 1) * 8 > (table.capacity as u64) * 5 {
            let new_cap = (table.capacity as usize)
                .checked_mul(2)
                .expect("shard table capacity overflow");
            let new_table_ptr = ShardTable::alloc(new_cap);
            // SAFETY: Newly allocated table is exclusively owned until published below.
            let new_table = unsafe { &*new_table_ptr };
            let new_mask = new_table.mask as usize;

            for i in 0..(table.capacity as usize) {
                let old_entry = table.entry(i);
                let raw = old_entry.value.load(Ordering::Relaxed);
                if raw == u32::MAX {
                    continue;
                }
                // SAFETY: Initialized slot in old table while holding `self.mutate`.
                let old_hi = unsafe { *old_entry.hash_hi.get() };
                let mut dst = (old_hi as usize) & new_mask;
                loop {
                    let dst_entry = new_table.entry(dst);
                    if dst_entry.value.load(Ordering::Relaxed) == u32::MAX {
                        unsafe {
                            *dst_entry.hash_hi.get() = old_hi;
                        }
                        dst_entry.value.store(raw, Ordering::Relaxed);
                        break;
                    }
                    dst = (dst + 1) & new_mask;
                }
            }

            // Insert new item into the resized table.
            let mut dst = (hash_hi as usize) & new_mask;
            loop {
                let dst_entry = new_table.entry(dst);
                if dst_entry.value.load(Ordering::Relaxed) == u32::MAX {
                    unsafe {
                        *dst_entry.hash_hi.get() = hash_hi;
                    }
                    dst_entry.value.store(new_raw, Ordering::Relaxed);
                    break;
                }
                dst = (dst + 1) & new_mask;
            }

            state.retired.push(table_ptr);
            self.table.store(new_table_ptr, Ordering::Release);
            state.len += 1;
        } else {
            let entry = table.entry(slot);
            // SAFETY: Slot is empty (`raw == u32::MAX`) and we hold `self.mutate`.
            // Writing `hash_hi` before Release-storing `value` establishes Happens-Before.
            unsafe {
                *entry.hash_hi.get() = hash_hi;
            }
            entry.value.store(new_raw, Ordering::Release);
            state.len += 1;
        }

        new_id
    }

    /// Insert an already-allocated ID unconditionally if not yet present (used for pre-interning
    /// and caching mounted-lane hits).
    pub fn insert_existing<F>(
        &self,
        full_hash: u64,
        id: Id,
        from_raw: impl Fn(u32) -> Id,
        to_raw: impl Fn(Id) -> u32,
        matches: F,
    ) -> Id
    where
        F: FnMut(Id) -> bool,
    {
        self.get_or_insert(full_hash, from_raw, to_raw, matches, || id)
    }

    /// Approximate number of live entries in this shard.
    pub fn len(&self) -> usize {
        self.mutate.lock().len as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<Id> Drop for Shard<Id> {
    fn drop(&mut self) {
        let current = *self.table.get_mut();
        // SAFETY: `&mut self` guarantees no concurrent readers remain.
        unsafe {
            ShardTable::dealloc(current);
        }
        let state = self.mutate.get_mut();
        for &old in &state.retired {
            // SAFETY: `&mut self` guarantees no concurrent readers remain.
            unsafe {
                ShardTable::dealloc(old);
            }
        }
        state.retired.clear();
    }
}

// ── Cross-thread Pure Comptime Call Memoization Shards ───────────────────────

/// Reference to a recorded `DepGraph` dependee slice for a memoized pure call.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct DepSliceId(pub u32);

impl DepSliceId {
    pub const EMPTY: Self = Self(0);
}

/// Canonical pure comptime call memoization key (see `03-body-ir-and-comptime.md` §5.1).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct MemoizedCallKey {
    /// Target `pure comptime fn` declaration ID.
    pub func: DeclId,
    /// Interned `ExtraSlice` of canonical `TermId` arguments (type + value args).
    pub args: ExtraSlice,
    /// Target layout fingerprint tag (`0` = target-independent; non-zero = target-sensitive).
    pub target_tag: u16,
    /// Reserved mode/ABI flags.
    pub flags: u16,
}

/// Atomically published memoized result for a pure comptime call.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct MemoizedCallEntry {
    pub result: TermId,
    /// Evaluation steps spent, deducted on cache hit to preserve deterministic budget semantics.
    pub steps_spent: u32,
    /// Transitive `Dependee` slice merged into the caller's `DepGraph` on cache hit.
    pub deps: DepSliceId,
}

#[repr(C)]
struct MemoSlot {
    /// Stored entry payload; initialized before `state` transitions to `1` via Release.
    hash: UnsafeCell<u64>,
    key: UnsafeCell<MemoizedCallKey>,
    entry: UnsafeCell<MemoizedCallEntry>,
    /// `0` = empty, `1` = published.
    state: AtomicU32,
}

struct MemoTable {
    mask: u32,
    capacity: u32,
    slots: *mut MemoSlot,
}

impl MemoTable {
    fn alloc(capacity: usize) -> *mut Self {
        assert!(capacity.is_power_of_two());
        let layout = Layout::array::<MemoSlot>(capacity).expect("memo slot layout");
        let slots = unsafe { alloc_zeroed(layout) as *mut MemoSlot };
        if slots.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        Box::into_raw(Box::new(Self {
            mask: (capacity - 1) as u32,
            capacity: capacity as u32,
            slots,
        }))
    }

    unsafe fn dealloc(ptr: *mut Self) {
        if ptr.is_null() {
            return;
        }
        let boxed = unsafe { Box::from_raw(ptr) };
        let layout = Layout::array::<MemoSlot>(boxed.capacity as usize).expect("memo slot layout");
        unsafe {
            dealloc(boxed.slots as *mut u8, layout);
        }
    }

    #[inline(always)]
    fn slot(&self, idx: usize) -> &MemoSlot {
        debug_assert!(idx < self.capacity as usize);
        unsafe { &*self.slots.add(idx) }
    }
}

struct MemoWriteState {
    len: u32,
    retired: Vec<*mut MemoTable>,
}

/// Lock-free-read sharded memoization table for `pure comptime fn` invocations.
#[repr(C, align(64))]
pub struct MemoShard {
    table: CachePadded<AtomicPtr<MemoTable>>,
    mutate: CachePadded<Mutex<MemoWriteState>>,
}

unsafe impl Send for MemoShard {}

unsafe impl Sync for MemoShard {}

impl MemoShard {
    pub fn new(initial_capacity: usize) -> Self {
        let cap = initial_capacity.max(16).next_power_of_two();
        Self {
            table: CachePadded::new(AtomicPtr::new(MemoTable::alloc(cap))),
            mutate: CachePadded::new(Mutex::new(MemoWriteState {
                len: 0,
                retired: Vec::new(),
            })),
        }
    }

    #[inline]
    pub fn get<F>(&self, full_hash: u64, mut key_eq: F) -> Option<MemoizedCallEntry>
    where
        F: FnMut(MemoizedCallKey) -> bool,
    {
        let table_ptr = self.table.load(Ordering::Acquire);
        let table = unsafe { &*table_ptr };
        let mask = table.mask as usize;
        let mut idx = (full_hash as usize) & mask;
        loop {
            let slot = table.slot(idx);
            if slot.state.load(Ordering::Acquire) == 0 {
                return None;
            }
            let h = unsafe { *slot.hash.get() };
            if h == full_hash {
                let k = unsafe { *slot.key.get() };
                if key_eq(k) {
                    return Some(unsafe { *slot.entry.get() });
                }
            }
            idx = (idx + 1) & mask;
        }
    }

    pub fn put<F>(
        &self,
        full_hash: u64,
        key: MemoizedCallKey,
        entry: MemoizedCallEntry,
        mut key_eq: F,
    ) -> MemoizedCallEntry
    where
        F: FnMut(MemoizedCallKey) -> bool,
    {
        if let Some(existing) = self.get(full_hash, &mut key_eq) {
            return existing;
        }
        let mut state = self.mutate.lock();
        let table_ptr = self.table.load(Ordering::Relaxed);
        let table = unsafe { &*table_ptr };
        let mask = table.mask as usize;
        let mut idx = (full_hash as usize) & mask;
        loop {
            let slot = table.slot(idx);
            if slot.state.load(Ordering::Relaxed) == 0 {
                break;
            }
            let h = unsafe { *slot.hash.get() };
            if h == full_hash {
                let k = unsafe { *slot.key.get() };
                if key_eq(k) {
                    return unsafe { *slot.entry.get() };
                }
            }
            idx = (idx + 1) & mask;
        }

        if ((state.len as u64) + 1) * 8 > (table.capacity as u64) * 5 {
            let new_cap = (table.capacity as usize) * 2;
            let new_ptr = MemoTable::alloc(new_cap);
            let new_table = unsafe { &*new_ptr };
            let new_mask = new_table.mask as usize;
            for i in 0..(table.capacity as usize) {
                let old = table.slot(i);
                if old.state.load(Ordering::Relaxed) == 0 {
                    continue;
                }
                let oh = unsafe { *old.hash.get() };
                let ok = unsafe { *old.key.get() };
                let oe = unsafe { *old.entry.get() };
                let mut dst = (oh as usize) & new_mask;
                loop {
                    let ds = new_table.slot(dst);
                    if ds.state.load(Ordering::Relaxed) == 0 {
                        unsafe {
                            *ds.hash.get() = oh;
                            *ds.key.get() = ok;
                            *ds.entry.get() = oe;
                        }
                        ds.state.store(1, Ordering::Relaxed);
                        break;
                    }
                    dst = (dst + 1) & new_mask;
                }
            }
            let mut dst = (full_hash as usize) & new_mask;
            loop {
                let ds = new_table.slot(dst);
                if ds.state.load(Ordering::Relaxed) == 0 {
                    unsafe {
                        *ds.hash.get() = full_hash;
                        *ds.key.get() = key;
                        *ds.entry.get() = entry;
                    }
                    ds.state.store(1, Ordering::Relaxed);
                    break;
                }
                dst = (dst + 1) & new_mask;
            }
            state.retired.push(table_ptr);
            self.table.store(new_ptr, Ordering::Release);
            state.len += 1;
        } else {
            let slot = table.slot(idx);
            unsafe {
                *slot.hash.get() = full_hash;
                *slot.key.get() = key;
                *slot.entry.get() = entry;
            }
            slot.state.store(1, Ordering::Release);
            state.len += 1;
        }
        entry
    }

    pub fn len(&self) -> usize {
        self.mutate.lock().len as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Drop for MemoShard {
    fn drop(&mut self) {
        let current = *self.table.get_mut();
        unsafe {
            MemoTable::dealloc(current);
        }
        let state = self.mutate.get_mut();
        for &old in &state.retired {
            unsafe {
                MemoTable::dealloc(old);
            }
        }
        state.retired.clear();
    }
}
