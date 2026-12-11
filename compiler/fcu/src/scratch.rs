//! Cache-line-aligned per-thread reusable scratch arenas (`ThreadScratch`, `BumpSlabLease`),
//! local dependency sink (`LocalDepSink`), and per-thread telemetry (`ThreadStats`).
//!
//! Aligned with `02-fcu-and-concurrency.md` §2.3:
//! - Every worker thread owns one `ThreadScratch` (`#[repr(C, align(64))]`) inside `Fcu`.
//! - When a `UnitElab` finishes, its `BumpSlabLease` resets the bump cursor to 0 in O(1)
//!   and returns the backing chunks (capped at 4 MiB high-water mark) to `bump_pool` —
//!   zero `malloc`/`free` churn between functions!

use std::alloc::{self, Layout};
use std::cell::UnsafeCell;
use std::ops::{Deref, DerefMut};
use std::ptr::{self, NonNull};

use rustc_hash::FxHashSet;
use smallvec::SmallVec;

use crate::dep_graph::Dependee;
use crate::unit::AnalUnit;

/// Default slab size per bump chunk (64 KiB).
pub const DEFAULT_BUMP_CHUNK_BYTES: usize = 64 * 1024;

/// Maximum retained bytes per bump arena on `reset()` (4 MiB high-water mark).
pub const MAX_RETAINED_BUMP_BYTES: usize = 4 * 1024 * 1024;

struct BumpChunk {
    ptr: NonNull<u8>,
    capacity: usize,
    align: usize,
}

impl BumpChunk {
    fn alloc(capacity: usize, align: usize) -> Self {
        let align = align.max(16).next_power_of_two();
        let cap = capacity.max(align);
        let layout = Layout::from_size_align(cap, align).expect("valid bump chunk layout");
        // SAFETY: `cap >= align > 0`.
        let raw = unsafe { alloc::alloc(layout) };
        let ptr = NonNull::new(raw).unwrap_or_else(|| alloc::handle_alloc_error(layout));
        Self {
            ptr,
            capacity: cap,
            align,
        }
    }
}

impl Drop for BumpChunk {
    fn drop(&mut self) {
        let layout =
            Layout::from_size_align(self.capacity, self.align).expect("valid bump chunk layout");
        // SAFETY: `self.ptr` was allocated with `layout`.
        unsafe {
            alloc::dealloc(self.ptr.as_ptr(), layout);
        }
    }
}

/// Fast chunked bump arena designed for per-`AnalUnit` ephemeral allocations.
///
/// Supports O(1) `reset()` retaining chunk memory up to `MAX_RETAINED_BUMP_BYTES`.
pub struct BumpArena {
    chunks: Vec<BumpChunk>,
    active_chunk: usize,
    cursor: usize,
    used_bytes: usize,
}

// SAFETY: `BumpArena` is only accessed through `&mut self` or moved between owners when idle.
unsafe impl Send for BumpArena {}

impl BumpArena {
    pub fn new() -> Self {
        Self {
            chunks: Vec::new(),
            active_chunk: 0,
            cursor: 0,
            used_bytes: 0,
        }
    }

    /// Allocate `size` bytes with `align` alignment.
    pub fn alloc_raw(&mut self, size: usize, align: usize) -> NonNull<u8> {
        let align = align.max(1).next_power_of_two();
        if size == 0 {
            return NonNull::dangling();
        }

        loop {
            if self.active_chunk < self.chunks.len() {
                let chunk = &self.chunks[self.active_chunk];
                let base = chunk.ptr.as_ptr() as usize;
                let cur_addr = base + self.cursor;
                let aligned_addr = (cur_addr + align - 1) & !(align - 1);
                let new_cursor = (aligned_addr - base).saturating_add(size);
                if new_cursor <= chunk.capacity {
                    self.cursor = new_cursor;
                    self.used_bytes += size;
                    // SAFETY: `aligned_addr` lies within `[base, base + capacity)`.
                    return unsafe { NonNull::new_unchecked(aligned_addr as *mut u8) };
                }
                self.active_chunk += 1;
                self.cursor = 0;
            } else {
                let next_cap = if let Some(last) = self.chunks.last() {
                    (last.capacity * 2)
                        .clamp(DEFAULT_BUMP_CHUNK_BYTES, 1024 * 1024)
                        .max(size + align)
                } else {
                    DEFAULT_BUMP_CHUNK_BYTES.max(size + align)
                };
                self.chunks.push(BumpChunk::alloc(next_cap, align.max(16)));
            }
        }
    }

    /// Allocate and initialize a single `Copy` value in the bump arena.
    #[inline]
    pub fn alloc_val<T: Copy>(&mut self, val: T) -> &mut T {
        let ptr = self
            .alloc_raw(std::mem::size_of::<T>(), std::mem::align_of::<T>())
            .as_ptr() as *mut T;
        // SAFETY: `ptr` is properly aligned and sized for `T`.
        unsafe {
            ptr.write(val);
            &mut *ptr
        }
    }

    /// Allocate a contiguous slice copy of `src` in the bump arena.
    #[inline]
    pub fn alloc_slice_copy<T: Copy>(&mut self, src: &[T]) -> &mut [T] {
        if src.is_empty() {
            return &mut [];
        }
        let bytes = std::mem::size_of_val(src);
        let ptr = self.alloc_raw(bytes, std::mem::align_of::<T>()).as_ptr() as *mut T;
        // SAFETY: `ptr` is non-overlapping, properly aligned, and sized for `src.len()` elements.
        unsafe {
            ptr::copy_nonoverlapping(src.as_ptr(), ptr, src.len());
            std::slice::from_raw_parts_mut(ptr, src.len())
        }
    }

    /// Reset cursor to 0 in O(1), keeping backing chunks up to `MAX_RETAINED_BUMP_BYTES`.
    pub fn reset(&mut self) {
        self.active_chunk = 0;
        self.cursor = 0;
        self.used_bytes = 0;

        let mut retained = 0usize;
        let mut keep = 0usize;
        for chunk in &self.chunks {
            if retained + chunk.capacity <= MAX_RETAINED_BUMP_BYTES || keep == 0 {
                retained += chunk.capacity;
                keep += 1;
            } else {
                break;
            }
        }
        self.chunks.truncate(keep);
    }

    #[inline]
    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    #[inline]
    pub fn retained_bytes(&self) -> usize {
        self.chunks.iter().map(|c| c.capacity).sum()
    }
}

impl Default for BumpArena {
    fn default() -> Self {
        Self::new()
    }
}

/// RAII lease of a `BumpArena` from `ThreadScratch`.
/// Automatically calls `reset()` and returns the arena to the thread's pool on `Drop`.
pub struct BumpSlabLease<'fcu> {
    scratch: &'fcu ThreadScratch,
    arena: Option<BumpArena>,
}

impl<'fcu> Deref for BumpSlabLease<'fcu> {
    type Target = BumpArena;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.arena.as_ref().expect("BumpSlabLease active")
    }
}

impl<'fcu> DerefMut for BumpSlabLease<'fcu> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.arena.as_mut().expect("BumpSlabLease active")
    }
}

impl Drop for BumpSlabLease<'_> {
    fn drop(&mut self) {
        if let Some(mut arena) = self.arena.take() {
            arena.reset();
            // SAFETY: `BumpSlabLease` is `!Send` / `!Sync` and used exclusively on the
            // thread owning `self.scratch`.
            unsafe {
                (*self.scratch.bump_pool.get()).push(arena);
            }
        }
    }
}

/// Thread-local dependency collector for the currently executing `AnalUnit`.
///
/// Deduplicates observed `Dependee`s in O(1) without locking `DepGraph`; flushed once
/// when the unit finishes.
#[derive(Default)]
pub struct LocalDepSink {
    deps: FxHashSet<Dependee>,
}

impl LocalDepSink {
    #[inline]
    pub fn new() -> Self {
        Self {
            deps: FxHashSet::default(),
        }
    }

    #[inline]
    pub fn record(&mut self, dependee: Dependee) {
        self.deps.insert(dependee);
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.deps.is_empty()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.deps.len()
    }

    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = Dependee> + '_ {
        self.deps.iter().copied()
    }

    #[inline]
    pub fn clear(&mut self) {
        self.deps.clear();
    }
}

/// Per-thread cumulative telemetry counters (exact 24 bytes, embedded inside 64B `PerThread`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ThreadStats {
    pub units_executed: u64,
    pub units_hit_fast: u64,
    pub steals: u32,
    pub parks: u32,
}

/// Cache-line-aligned per-worker reusable scratch storage (`02-fcu-and-concurrency.md` §2.3).
///
/// Accessed exclusively by its owning worker thread (`PerThread<'fcu>`).
#[repr(C, align(64))]
pub struct ThreadScratch {
    bump_pool: UnsafeCell<Vec<BumpArena>>,
    dep_sink_pool: UnsafeCell<Vec<LocalDepSink>>,
    active_stack: UnsafeCell<SmallVec<[AnalUnit; 16]>>,
    /// Thread-local cache of `AnalUnit -> UnitSlotIdx` (immutable once allocated in `UnitTable`),
    /// avoiding repeated sharded `RwLock` lookups on hot `PerThread::drive_unit` paths.
    unit_slot_cache: UnsafeCell<rustc_hash::FxHashMap<AnalUnit, crate::UnitSlotIdx>>,
}

// SAFETY: Each `ThreadScratch` slot in `Fcu::thread_scratches[tid]` is exclusively accessed
// by the single thread running with `PerThread { tid }`.
unsafe impl Send for ThreadScratch {}

unsafe impl Sync for ThreadScratch {}

impl ThreadScratch {
    pub fn new() -> Self {
        Self {
            bump_pool: UnsafeCell::new(Vec::with_capacity(4)),
            dep_sink_pool: UnsafeCell::new(Vec::with_capacity(4)),
            active_stack: UnsafeCell::new(SmallVec::new()),
            unit_slot_cache: UnsafeCell::new(rustc_hash::FxHashMap::default()),
        }
    }

    /// Lock-free thread-local lookup/insert for `UnitTable::get_or_alloc`.
    ///
    /// # Safety
    /// Must only be called by the worker thread owning this `ThreadScratch`.
    #[inline]
    pub unsafe fn get_or_alloc_unit_slot(
        &self,
        units: &crate::UnitTable,
        unit: AnalUnit,
    ) -> crate::UnitSlotIdx {
        let cache = unsafe { &mut *self.unit_slot_cache.get() };
        if let Some(&idx) = cache.get(&unit) {
            return idx;
        }
        let idx = units.get_or_alloc(unit);
        cache.insert(unit, idx);
        idx
    }

    /// Lease a reset `BumpArena` (reused from pool if available, else created fresh).
    ///
    /// # Safety
    /// Must only be called by the worker thread owning this `ThreadScratch`.
    #[inline]
    pub unsafe fn lease_bump(&self) -> BumpSlabLease<'_> {
        let arena = unsafe { (*self.bump_pool.get()).pop() }.unwrap_or_default();
        BumpSlabLease {
            scratch: self,
            arena: Some(arena),
        }
    }

    /// Take a cleared `LocalDepSink` from the thread-local pool.
    ///
    /// # Safety
    /// Must only be called by the worker thread owning this `ThreadScratch`.
    #[inline]
    pub unsafe fn take_dep_sink(&self) -> LocalDepSink {
        let mut sink = unsafe { (*self.dep_sink_pool.get()).pop() }.unwrap_or_default();
        sink.clear();
        sink
    }

    /// Return a `LocalDepSink` to the thread-local pool for reuse.
    ///
    /// # Safety
    /// Must only be called by the worker thread owning this `ThreadScratch`.
    #[inline]
    pub unsafe fn return_dep_sink(&self, mut sink: LocalDepSink) {
        sink.clear();
        unsafe { (*self.dep_sink_pool.get()).push(sink) };
    }

    /// Push `unit` onto this thread's active stack.
    ///
    /// # Safety
    /// Must only be called by the worker thread owning this `ThreadScratch`.
    #[inline]
    pub unsafe fn push_active(&self, unit: AnalUnit) {
        unsafe { (*self.active_stack.get()).push(unit) };
    }

    /// Pop the top unit from this thread's active stack.
    ///
    /// # Safety
    /// Must only be called by the worker thread owning this `ThreadScratch`.
    #[inline]
    pub unsafe fn pop_active(&self) -> Option<AnalUnit> {
        unsafe { (*self.active_stack.get()).pop() }
    }

    /// Read this thread's current active unit stack slice.
    ///
    /// # Safety
    /// Must only be called by the worker thread owning this `ThreadScratch`.
    #[inline]
    pub unsafe fn active_stack(&self) -> &[AnalUnit] {
        unsafe { (*self.active_stack.get()).as_slice() }
    }
}

impl Default for ThreadScratch {
    fn default() -> Self {
        Self::new()
    }
}

const _: () = {
    assert!(std::mem::size_of::<ThreadStats>() == 24);
    assert!(std::mem::align_of::<ThreadScratch>() == 64);
};
