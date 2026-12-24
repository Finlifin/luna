//! Cache-line aligned per-thread append-only SoA chunk storage (`PoolLocal`) and
//! canonical global runtime singleton registry (`GlobalRuntimeRegistry`).
//!
//! Safety / Miri-soundness invariant:
//! - Each `PoolLocal` belongs to one thread lane (`tid`) for writes (serialized
//!   when necessary by a per-local write mutex only if callers share a `ThreadId`,
//!   and completely uncontended when each worker passes its own `ThreadId`).
//! - Fixed-size chunks are allocated once, zero-initialized, and published via
//!   `AtomicPtr::store(..., Ordering::Release)`.
//! - Readers load chunk pointers via `Ordering::Acquire` and read immutable
//!   slots that were published via `Shard`'s `Release` store.
//! - Published slots are NEVER mutated, reallocated, or moved until `PoolLocal::drop`.

use crate::handles::{
    DeclId, ExtraSlice, GlobalRuntimeId, LARGE_INDEX_MASK, LOCAL_IDX_MASK, MAX_THREADS, RawTag,
    RuntimeEnvId, SymId, TermId, pack_lane_idx, pack_large_extra,
};
use crate::shard::CachePadded;
use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;
use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::cell::UnsafeCell;
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};

pub const TERM_CHUNK_SHIFT: u32 = 12;

pub const TERM_CHUNK_LEN: usize = 1 << TERM_CHUNK_SHIFT; // 4,096 terms / chunk

pub const TERM_CHUNK_MASK: usize = TERM_CHUNK_LEN - 1;

pub const MAX_TERM_CHUNKS: usize = 1 << (24 - TERM_CHUNK_SHIFT); // 4,096 chunks = 16.7M terms

pub const EXTRA_CHUNK_SHIFT: u32 = 14;

pub const EXTRA_CHUNK_LEN: usize = 1 << EXTRA_CHUNK_SHIFT; // 16,384 u32s = 64 KiB / chunk

pub const EXTRA_CHUNK_MASK: usize = EXTRA_CHUNK_LEN - 1;

pub const MAX_EXTRA_CHUNKS: usize = 1 << (24 - EXTRA_CHUNK_SHIFT); // 1,024 chunks

pub const STR_CHUNK_SHIFT: u32 = 16;

pub const STR_CHUNK_LEN: usize = 1 << STR_CHUNK_SHIFT; // 65,536 bytes = 64 KiB / chunk

pub const STR_CHUNK_MASK: usize = STR_CHUNK_LEN - 1;

pub const MAX_STR_CHUNKS: usize = 1 << (24 - STR_CHUNK_SHIFT); // 256 chunks (16 MiB / lane before large_strings)

const LARGE_CHUNK_SHIFT: u32 = 6;

const LARGE_CHUNK_LEN: usize = 1 << LARGE_CHUNK_SHIFT; // 64 large items / chunk

const MAX_LARGE_CHUNKS: usize = 1 << (17 - LARGE_CHUNK_SHIFT); // 2,048 chunks = 131,072 large items / lane

/// Hot/cold separated SoA term chunk (52 KiB).
#[repr(C, align(64))]
pub struct TermChunk {
    /// Hot column 1: 1-byte tags (4 KiB; 64 tags per 64B cache line).
    pub tags: [UnsafeCell<RawTag>; TERM_CHUNK_LEN],
    /// Hot column 2: 4-byte inline payload or local `extra` offset (16 KiB).
    pub data: [UnsafeCell<u32>; TERM_CHUNK_LEN],
    /// Cold column: 8-byte deterministic 64-bit structural hash (32 KiB).
    pub hashes: [UnsafeCell<u64>; TERM_CHUNK_LEN],
}

/// Contiguous `[u32]` payload chunk (64 KiB).
#[repr(C, align(64))]
pub struct ExtraChunk {
    pub words: [UnsafeCell<u32>; EXTRA_CHUNK_LEN],
}

/// Metadata for one interned string (`SymId`).
///
/// If `byte_start` has `LARGE_SYM_BIT` set (bit 31), the string lives in `large_strings`
/// at index `byte_start & 0x7FFF_FFFF`; otherwise it lives in `sym_byte_chunks` starting
/// at `byte_start` with length `byte_len`.
pub const LARGE_SYM_BIT: u32 = 0x8000_0000;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SymMeta {
    pub byte_start: u32,
    pub byte_len: u32,
    pub hash: u64,
}

#[repr(C, align(64))]
pub struct SymMetaChunk {
    pub entries: [UnsafeCell<SymMeta>; TERM_CHUNK_LEN],
}

#[repr(C, align(64))]
pub struct ByteChunk {
    pub bytes: [UnsafeCell<u8>; STR_CHUNK_LEN],
}

/// Metadata for one interned `RuntimeEnvId` (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct EnvMeta {
    /// `ExtraSlice.start` encoding for the `RuntimeAtom` triples (`3 * len` u32 words).
    pub extra_start: u32,
    /// Number of `RuntimeAtom` entries.
    pub len: u16,
    /// Bitflags (e.g. `HAS_LOCAL`, `HAS_RIGID`, `HAS_BOUND`, `HAS_FIELD`).
    pub flags: u16,
    /// Deterministic 64-bit structural hash.
    pub hash: u64,
}

#[repr(C, align(64))]
pub struct EnvChunk {
    pub entries: [UnsafeCell<EnvMeta>; TERM_CHUNK_LEN],
}

/// Lock-free-read append-only chunked storage for rare oversized payloads (>64 KiB).
pub struct ChunkedImmutableVec<T> {
    chunks: Box<[AtomicPtr<UnsafeCell<Option<T>>>]>,
    len: AtomicU32,
}

unsafe impl<T: Send + Sync> Send for ChunkedImmutableVec<T> {}

unsafe impl<T: Send + Sync> Sync for ChunkedImmutableVec<T> {}

impl<T> ChunkedImmutableVec<T> {
    pub fn new() -> Self {
        let mut chunks = Vec::with_capacity(MAX_LARGE_CHUNKS);
        for _ in 0..MAX_LARGE_CHUNKS {
            chunks.push(AtomicPtr::new(ptr::null_mut()));
        }
        Self {
            chunks: chunks.into_boxed_slice(),
            len: AtomicU32::new(0),
        }
    }

    /// Append an immutable value. Caller must hold the owning store's write lock.
    pub fn push_exclusive(&self, value: T) -> u32 {
        let idx = self.len.load(Ordering::Relaxed);
        let chunk_idx = (idx as usize) >> LARGE_CHUNK_SHIFT;
        let offset = (idx as usize) & (LARGE_CHUNK_LEN - 1);
        assert!(
            chunk_idx < MAX_LARGE_CHUNKS,
            "large chunk capacity exceeded"
        );

        let mut chunk_ptr = self.chunks[chunk_idx].load(Ordering::Relaxed);
        if chunk_ptr.is_null() {
            let mut v: Vec<UnsafeCell<Option<T>>> = Vec::with_capacity(LARGE_CHUNK_LEN);
            for _ in 0..LARGE_CHUNK_LEN {
                v.push(UnsafeCell::new(None));
            }
            let boxed: Box<[UnsafeCell<Option<T>>]> = v.into_boxed_slice();
            chunk_ptr = Box::into_raw(boxed) as *mut UnsafeCell<Option<T>>;
            self.chunks[chunk_idx].store(chunk_ptr, Ordering::Release);
        }
        // SAFETY: Exclusive writer, slot `offset` is unwritten.
        unsafe {
            *(*chunk_ptr.add(offset)).get() = Some(value);
        }
        self.len.store(idx + 1, Ordering::Release);
        idx
    }

    #[inline]
    pub fn get(&self, idx: u32) -> &T {
        let chunk_idx = (idx as usize) >> LARGE_CHUNK_SHIFT;
        let offset = (idx as usize) & (LARGE_CHUNK_LEN - 1);
        let chunk_ptr = self.chunks[chunk_idx].load(Ordering::Acquire);
        debug_assert!(!chunk_ptr.is_null());
        // SAFETY: Reader observed published index via Acquire; slot is immutable.
        unsafe {
            (*(*chunk_ptr.add(offset)).get())
                .as_ref()
                .expect("published large item")
        }
    }

    #[inline]
    pub fn try_get(&self, idx: u32) -> Option<&T> {
        if idx >= self.len.load(Ordering::Acquire) {
            return None;
        }
        let chunk_idx = (idx as usize) >> LARGE_CHUNK_SHIFT;
        let offset = (idx as usize) & (LARGE_CHUNK_LEN - 1);
        let chunk_ptr = self.chunks.get(chunk_idx)?.load(Ordering::Acquire);
        if chunk_ptr.is_null() {
            return None;
        }
        // SAFETY: Reader observed `idx < len` via Acquire; slot is immutable.
        unsafe { (*(*chunk_ptr.add(offset)).get()).as_ref() }
    }
}

/// The sentinel payload has 24 address bits. Keep its original 7+17
/// split, but let a full writer continue in a free bank even in a pool
/// with just one active thread. Readers never acquire the writer lock.
#[derive(Default)]
struct ExtraBank {
    writer: Mutex<()>,
    payloads: ChunkedImmutableVec<Box<[u32]>>,
}

pub(crate) struct ExtraOverflow {
    banks: [OnceLock<ExtraBank>; MAX_THREADS],
}

impl ExtraOverflow {
    pub(crate) fn new() -> Self {
        Self {
            banks: std::array::from_fn(|_| OnceLock::new()),
        }
    }

    fn append(&self, preferred: &mut u8, words: &[u32]) -> ExtraSlice {
        let len = u32::try_from(words.len()).expect("extra payload exceeds u32 length");
        for _ in 0..MAX_THREADS {
            let bank = self.banks[*preferred as usize].get_or_init(ExtraBank::default);
            let _guard = bank.writer.lock();
            if bank.payloads.len.load(Ordering::Relaxed) <= LARGE_INDEX_MASK {
                let index = bank.payloads.push_exclusive(words.into());
                return ExtraSlice::new(pack_large_extra(*preferred, index), len);
            }
            *preferred = (*preferred + 1) % MAX_THREADS as u8;
        }
        panic!("all extra overflow banks exhausted")
    }

    pub(crate) fn get(&self, bank: u8, index: u32) -> &[u32] {
        self.banks[bank as usize]
            .get()
            .expect("published extra bank")
            .payloads
            .try_get(index)
            .expect("published extra payload")
    }
}

impl<T> Default for ChunkedImmutableVec<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Drop for ChunkedImmutableVec<T> {
    fn drop(&mut self) {
        for slot in self.chunks.iter_mut() {
            let ptr = *slot.get_mut();
            if !ptr.is_null() {
                // SAFETY: Reconstructs the `Box<[UnsafeCell<Option<T>>]>` of length `LARGE_CHUNK_LEN`.
                let slice_ptr = ptr::slice_from_raw_parts_mut(ptr, LARGE_CHUNK_LEN);
                unsafe {
                    drop(Box::from_raw(slice_ptr));
                }
            }
        }
    }
}

fn alloc_zeroed_chunk<T>() -> *mut T {
    let layout = Layout::new::<T>();
    // SAFETY: All chunk types (`TermChunk`, `ExtraChunk`, `SymMetaChunk`, `ByteChunk`, `EnvChunk`)
    // consist solely of `UnsafeCell` over Pod integers/structs where all-zero is valid.
    let ptr = unsafe { alloc_zeroed(layout) as *mut T };
    if ptr.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    ptr
}

unsafe fn dealloc_chunk<T>(ptr: *mut T) {
    if !ptr.is_null() {
        unsafe {
            dealloc(ptr as *mut u8, Layout::new::<T>());
        }
    }
}

struct PoolLocalCursor {
    term_len: u32,
    extra_len: u32,
    overflow_bank: u8,
    sym_len: u32,
    sym_byte_len: u32,
    env_len: u32,
}

/// Per-thread append-only chunked storage (cache-line aligned).
///
/// Read directories and the write cursor live on distinct 64B cache lines to
/// prevent false sharing between writers and cross-thread readers.
#[repr(C, align(64))]
pub struct PoolLocal {
    lane: u8,
    term_chunks: Box<[AtomicPtr<TermChunk>]>,
    extra_chunks: Box<[AtomicPtr<ExtraChunk>]>,
    overflow: Arc<ExtraOverflow>,
    sym_meta_chunks: Box<[AtomicPtr<SymMetaChunk>]>,
    sym_byte_chunks: Box<[AtomicPtr<ByteChunk>]>,
    large_strings: ChunkedImmutableVec<Box<str>>,
    env_chunks: Box<[AtomicPtr<EnvChunk>]>,
    /// Serializes writes to this lane (uncontended when each thread uses its own `ThreadId`,
    /// and still 100% sound if tests or callers happen to pass the same `ThreadId` concurrently).
    write: CachePadded<Mutex<PoolLocalCursor>>,
}

unsafe impl Send for PoolLocal {}

unsafe impl Sync for PoolLocal {}

fn alloc_ptr_table<T>(len: usize) -> Box<[AtomicPtr<T>]> {
    let mut v = Vec::with_capacity(len);
    for _ in 0..len {
        v.push(AtomicPtr::new(ptr::null_mut()));
    }
    v.into_boxed_slice()
}

impl PoolLocal {
    pub fn new(lane: u8) -> Self {
        Self::with_overflow(lane, Arc::new(ExtraOverflow::new()))
    }

    pub(crate) fn with_overflow(lane: u8, overflow: Arc<ExtraOverflow>) -> Self {
        assert!((lane as usize) < MAX_THREADS);
        Self {
            lane,
            term_chunks: alloc_ptr_table(MAX_TERM_CHUNKS),
            extra_chunks: alloc_ptr_table(MAX_EXTRA_CHUNKS),
            overflow,
            sym_meta_chunks: alloc_ptr_table(MAX_TERM_CHUNKS),
            sym_byte_chunks: alloc_ptr_table(MAX_STR_CHUNKS),
            large_strings: ChunkedImmutableVec::new(),
            env_chunks: alloc_ptr_table(MAX_TERM_CHUNKS),
            write: CachePadded::new(Mutex::new(PoolLocalCursor {
                term_len: 0,
                extra_len: 0,
                overflow_bank: lane,
                sym_len: 0,
                sym_byte_len: 0,
                env_len: 0,
            })),
        }
    }

    #[inline(always)]
    pub fn lane(&self) -> u8 {
        self.lane
    }

    /// Reserve the initial `0..PREINTERNED_COUNT` slots on lane 0 during pool initialization.
    pub fn reserve_preinterned(&self, count: u32) {
        let mut cursor = self.write.lock();
        debug_assert_eq!(self.lane, 0);
        debug_assert_eq!(cursor.term_len, 0);
        let chunk_ptr = self.ensure_term_chunk(0);
        let _ = chunk_ptr;
        cursor.term_len = count;
    }

    /// Write one pre-interned slot at fixed index `idx < PREINTERNED_COUNT` on lane 0.
    pub fn write_preinterned(&self, idx: u32, tag: RawTag, data: u32, hash: u64) {
        debug_assert_eq!(self.lane, 0);
        let chunk_ptr = self.ensure_term_chunk(0);
        // SAFETY: Called only during single-threaded `SemanticPool::new()` before publication.
        unsafe {
            let chunk = &*chunk_ptr;
            *chunk.tags[idx as usize].get() = tag;
            *chunk.data[idx as usize].get() = data;
            *chunk.hashes[idx as usize].get() = hash;
        }
    }

    fn ensure_term_chunk(&self, chunk_idx: usize) -> *mut TermChunk {
        let ptr = self.term_chunks[chunk_idx].load(Ordering::Relaxed);
        if !ptr.is_null() {
            return ptr;
        }
        let fresh = alloc_zeroed_chunk::<TermChunk>();
        self.term_chunks[chunk_idx].store(fresh, Ordering::Release);
        fresh
    }

    fn ensure_extra_chunk(&self, chunk_idx: usize) -> *mut ExtraChunk {
        let ptr = self.extra_chunks[chunk_idx].load(Ordering::Relaxed);
        if !ptr.is_null() {
            return ptr;
        }
        let fresh = alloc_zeroed_chunk::<ExtraChunk>();
        self.extra_chunks[chunk_idx].store(fresh, Ordering::Release);
        fresh
    }

    fn ensure_sym_meta_chunk(&self, chunk_idx: usize) -> *mut SymMetaChunk {
        let ptr = self.sym_meta_chunks[chunk_idx].load(Ordering::Relaxed);
        if !ptr.is_null() {
            return ptr;
        }
        let fresh = alloc_zeroed_chunk::<SymMetaChunk>();
        self.sym_meta_chunks[chunk_idx].store(fresh, Ordering::Release);
        fresh
    }

    fn ensure_sym_byte_chunk(&self, chunk_idx: usize) -> *mut ByteChunk {
        let ptr = self.sym_byte_chunks[chunk_idx].load(Ordering::Relaxed);
        if !ptr.is_null() {
            return ptr;
        }
        let fresh = alloc_zeroed_chunk::<ByteChunk>();
        self.sym_byte_chunks[chunk_idx].store(fresh, Ordering::Release);
        fresh
    }

    fn ensure_env_chunk(&self, chunk_idx: usize) -> *mut EnvChunk {
        let ptr = self.env_chunks[chunk_idx].load(Ordering::Relaxed);
        if !ptr.is_null() {
            return ptr;
        }
        let fresh = alloc_zeroed_chunk::<EnvChunk>();
        self.env_chunks[chunk_idx].store(fresh, Ordering::Release);
        fresh
    }

    /// Append a slice of `u32` words contiguously and return its [`ExtraSlice`].
    pub fn push_extra(&self, words: &[u32]) -> ExtraSlice {
        if words.is_empty() {
            return ExtraSlice::EMPTY;
        }
        let mut cursor = self.write.lock();
        self.push_extra_locked(&mut cursor, words)
    }

    fn push_extra_locked(&self, cursor: &mut PoolLocalCursor, words: &[u32]) -> ExtraSlice {
        if words.is_empty() {
            return ExtraSlice::EMPTY;
        }
        if words.len() > EXTRA_CHUNK_LEN {
            return self.overflow.append(&mut cursor.overflow_bank, words);
        }
        let mut offset = cursor.extra_len as usize;
        let in_chunk = offset & EXTRA_CHUNK_MASK;
        if in_chunk + words.len() > EXTRA_CHUNK_LEN {
            offset = ((offset >> EXTRA_CHUNK_SHIFT) + 1) << EXTRA_CHUNK_SHIFT;
        }
        let end = offset + words.len();
        if end > LOCAL_IDX_MASK as usize + 1 {
            // Preserve any remaining tail space for a smaller subsequent slice.
            return self.overflow.append(&mut cursor.overflow_bank, words);
        }

        let chunk_idx = offset >> EXTRA_CHUNK_SHIFT;
        let slot = offset & EXTRA_CHUNK_MASK;
        let chunk_ptr = self.ensure_extra_chunk(chunk_idx);
        // SAFETY: Holding `self.write` guarantees exclusive write access to `[slot..slot+words.len()]`.
        // `UnsafeCell<u32>` is `#[repr(transparent)]` over `u32`.
        unsafe {
            let chunk = &*chunk_ptr;
            ptr::copy_nonoverlapping(words.as_ptr(), chunk.words[slot].get(), words.len());
        }
        cursor.extra_len = end as u32;
        ExtraSlice {
            start: pack_lane_idx(self.lane, offset as u32),
            len: words.len() as u32,
        }
    }

    /// Append a term along with any optional extra payload in a single lock acquisition.
    ///
    /// For tags with `extra_words.is_empty()`, `inline_data` is stored directly in `data`.
    /// For tags with non-empty `extra_words`, the extra words are appended first and
    /// `data` stores the local offset or a full sentinel handle for an
    /// oversized payload or a slice that would cross the lane boundary.
    pub fn push_term(
        &self,
        tag: RawTag,
        inline_data: u32,
        extra_words: &[u32],
        hash: u64,
    ) -> TermId {
        let mut cursor = self.write.lock();
        let data = if extra_words.is_empty() {
            inline_data
        } else {
            let slice = self.push_extra_locked(&mut cursor, extra_words);
            // If the payload fit in normal extra chunks (99.999% of terms), `slice.start`
            // has `lane == self.lane`, so its lower 24 bits are the local offset within
            // this lane's `extra_chunks`. If it overflowed into `large_extras`, store the
            // full `SENTINEL_LANE` encoded start (bit 31..24 == 0xFF) so readers detect it!
            if (slice.start >> 24) as u8 == self.lane {
                slice.start & LOCAL_IDX_MASK
            } else {
                slice.start
            }
        };

        let idx = cursor.term_len;
        assert!(idx <= LOCAL_IDX_MASK, "term lane capacity exceeded");
        let chunk_idx = (idx as usize) >> TERM_CHUNK_SHIFT;
        let slot = (idx as usize) & TERM_CHUNK_MASK;
        let chunk_ptr = self.ensure_term_chunk(chunk_idx);
        // SAFETY: Holding `self.write` gives exclusive write access to this fresh slot.
        unsafe {
            let chunk = &*chunk_ptr;
            *chunk.tags[slot].get() = tag;
            *chunk.data[slot].get() = data;
            *chunk.hashes[slot].get() = hash;
        }
        cursor.term_len = idx + 1;
        TermId::from_lane_idx(self.lane, idx)
    }

    /// Append an interned string and return its `SymId`.
    pub fn push_sym(&self, text: &str, hash: u64) -> SymId {
        let mut cursor = self.write.lock();
        let bytes = text.as_bytes();
        let (byte_start, byte_len) = if bytes.is_empty() {
            (0, 0)
        } else if bytes.len() > STR_CHUNK_LEN
            || (cursor.sym_byte_len as usize + bytes.len() >= (MAX_STR_CHUNKS << STR_CHUNK_SHIFT))
        {
            let large_idx = self.large_strings.push_exclusive(text.into());
            (LARGE_SYM_BIT | large_idx, bytes.len() as u32)
        } else {
            let mut offset = cursor.sym_byte_len as usize;
            let in_chunk = offset & STR_CHUNK_MASK;
            if in_chunk + bytes.len() > STR_CHUNK_LEN {
                offset = ((offset >> STR_CHUNK_SHIFT) + 1) << STR_CHUNK_SHIFT;
            }
            let end = offset + bytes.len();
            if end > (MAX_STR_CHUNKS << STR_CHUNK_SHIFT) {
                let large_idx = self.large_strings.push_exclusive(text.into());
                (LARGE_SYM_BIT | large_idx, bytes.len() as u32)
            } else {
                let chunk_idx = offset >> STR_CHUNK_SHIFT;
                let slot = offset & STR_CHUNK_MASK;
                let chunk_ptr = self.ensure_sym_byte_chunk(chunk_idx);
                // SAFETY: Exclusive writer, contiguous slice within `ByteChunk`.
                unsafe {
                    let chunk = &*chunk_ptr;
                    let dst = chunk.bytes[slot].get();
                    ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
                }
                cursor.sym_byte_len = end as u32;
                (offset as u32, bytes.len() as u32)
            }
        };

        let idx = cursor.sym_len;
        assert!(idx <= LOCAL_IDX_MASK, "sym lane capacity exceeded");
        let chunk_idx = (idx as usize) >> TERM_CHUNK_SHIFT;
        let slot = (idx as usize) & TERM_CHUNK_MASK;
        let meta_ptr = self.ensure_sym_meta_chunk(chunk_idx);
        unsafe {
            let chunk = &*meta_ptr;
            *chunk.entries[slot].get() = SymMeta {
                byte_start,
                byte_len,
                hash,
            };
        }
        cursor.sym_len = idx + 1;
        SymId::from_lane_idx(self.lane, idx)
    }

    /// Append an interned runtime environment and return its `RuntimeEnvId`.
    pub fn push_env(&self, words: &[u32], atom_len: u16, flags: u16, hash: u64) -> RuntimeEnvId {
        let mut cursor = self.write.lock();
        let extra = self.push_extra_locked(&mut cursor, words);
        let idx = cursor.env_len;
        assert!(idx <= LOCAL_IDX_MASK, "env lane capacity exceeded");
        let chunk_idx = (idx as usize) >> TERM_CHUNK_SHIFT;
        let slot = (idx as usize) & TERM_CHUNK_MASK;
        let chunk_ptr = self.ensure_env_chunk(chunk_idx);
        unsafe {
            let chunk = &*chunk_ptr;
            *chunk.entries[slot].get() = EnvMeta {
                extra_start: extra.start,
                len: atom_len,
                flags,
                hash,
            };
        }
        cursor.env_len = idx + 1;
        RuntimeEnvId::from_lane_idx(self.lane, idx)
    }

    // ── Lock-free Acquire read paths ─────────────────────────────────────────

    #[inline(always)]
    pub fn raw_tag(&self, local_idx: u32) -> RawTag {
        let chunk_idx = (local_idx as usize) >> TERM_CHUNK_SHIFT;
        let slot = (local_idx as usize) & TERM_CHUNK_MASK;
        let chunk_ptr = self.term_chunks[chunk_idx].load(Ordering::Acquire);
        debug_assert!(!chunk_ptr.is_null());
        // SAFETY: Published immutable slot.
        unsafe { *(*chunk_ptr).tags[slot].get() }
    }

    #[inline(always)]
    pub fn raw_data(&self, local_idx: u32) -> u32 {
        let chunk_idx = (local_idx as usize) >> TERM_CHUNK_SHIFT;
        let slot = (local_idx as usize) & TERM_CHUNK_MASK;
        let chunk_ptr = self.term_chunks[chunk_idx].load(Ordering::Acquire);
        debug_assert!(!chunk_ptr.is_null());
        unsafe { *(*chunk_ptr).data[slot].get() }
    }

    #[inline(always)]
    pub fn raw_hash(&self, local_idx: u32) -> u64 {
        let chunk_idx = (local_idx as usize) >> TERM_CHUNK_SHIFT;
        let slot = (local_idx as usize) & TERM_CHUNK_MASK;
        let chunk_ptr = self.term_chunks[chunk_idx].load(Ordering::Acquire);
        debug_assert!(!chunk_ptr.is_null());
        unsafe { *(*chunk_ptr).hashes[slot].get() }
    }

    #[inline(always)]
    pub fn term_header(&self, local_idx: u32) -> (RawTag, u32) {
        let chunk_idx = (local_idx as usize) >> TERM_CHUNK_SHIFT;
        let slot = (local_idx as usize) & TERM_CHUNK_MASK;
        let chunk_ptr = self.term_chunks[chunk_idx].load(Ordering::Acquire);
        debug_assert!(!chunk_ptr.is_null());
        unsafe {
            let chunk = &*chunk_ptr;
            (*chunk.tags[slot].get(), *chunk.data[slot].get())
        }
    }

    #[inline]
    pub fn extra_slice_local(&self, local_offset: u32, len: u32) -> &[u32] {
        if len == 0 {
            return &[];
        }
        let offset = local_offset as usize;
        let chunk_idx = offset >> EXTRA_CHUNK_SHIFT;
        let slot = offset & EXTRA_CHUNK_MASK;
        let chunk_ptr = self.extra_chunks[chunk_idx].load(Ordering::Acquire);
        debug_assert!(!chunk_ptr.is_null());
        debug_assert!(slot + (len as usize) <= EXTRA_CHUNK_LEN);
        // SAFETY: Contiguous initialized slice within immutable `ExtraChunk`.
        unsafe {
            let base = (*chunk_ptr).words[slot].get() as *const u32;
            std::slice::from_raw_parts(base, len as usize)
        }
    }

    /// Read starting at a term's `data` offset where length is encoded inside the payload itself.
    #[inline]
    pub fn extra_word_at(&self, local_offset: u32) -> u32 {
        let offset = local_offset as usize;
        let chunk_idx = offset >> EXTRA_CHUNK_SHIFT;
        let slot = offset & EXTRA_CHUNK_MASK;
        let chunk_ptr = self.extra_chunks[chunk_idx].load(Ordering::Acquire);
        debug_assert!(!chunk_ptr.is_null());
        unsafe { *(*chunk_ptr).words[slot].get() }
    }

    #[inline]
    pub fn large_extra(&self, large_idx: u32) -> &[u32] {
        self.overflow.get(self.lane, large_idx)
    }

    #[inline]
    pub fn sym_meta(&self, local_idx: u32) -> SymMeta {
        let chunk_idx = (local_idx as usize) >> TERM_CHUNK_SHIFT;
        let slot = (local_idx as usize) & TERM_CHUNK_MASK;
        let chunk_ptr = self.sym_meta_chunks[chunk_idx].load(Ordering::Acquire);
        debug_assert!(!chunk_ptr.is_null());
        unsafe { *(*chunk_ptr).entries[slot].get() }
    }

    #[inline]
    pub fn sym_str(&self, local_idx: u32) -> &str {
        let meta = self.sym_meta(local_idx);
        if meta.byte_len == 0 {
            return "";
        }
        if (meta.byte_start & LARGE_SYM_BIT) != 0 {
            return self.large_strings.get(meta.byte_start & !LARGE_SYM_BIT);
        }
        let offset = meta.byte_start as usize;
        let chunk_idx = offset >> STR_CHUNK_SHIFT;
        let slot = offset & STR_CHUNK_MASK;
        let chunk_ptr = self.sym_byte_chunks[chunk_idx].load(Ordering::Acquire);
        debug_assert!(!chunk_ptr.is_null());
        unsafe {
            let ptr = (*chunk_ptr).bytes[slot].get() as *const u8;
            let slice = std::slice::from_raw_parts(ptr, meta.byte_len as usize);
            std::str::from_utf8_unchecked(slice)
        }
    }

    #[inline]
    pub fn try_sym_str(&self, local_idx: u32) -> Option<&str> {
        let chunk_idx = (local_idx as usize) >> TERM_CHUNK_SHIFT;
        let slot = (local_idx as usize) & TERM_CHUNK_MASK;
        let chunk_ptr = self.sym_meta_chunks.get(chunk_idx)?.load(Ordering::Acquire);
        if chunk_ptr.is_null() {
            return None;
        }
        let meta = unsafe { *(*chunk_ptr).entries[slot].get() };
        if meta.byte_len == 0 {
            return Some("");
        }
        if (meta.byte_start & LARGE_SYM_BIT) != 0 {
            let lidx = meta.byte_start & !LARGE_SYM_BIT;
            return self.large_strings.try_get(lidx).map(|s| s.as_ref());
        }
        let offset = meta.byte_start as usize;
        let bchunk_idx = offset >> STR_CHUNK_SHIFT;
        let bslot = offset & STR_CHUNK_MASK;
        let bchunk_ptr = self
            .sym_byte_chunks
            .get(bchunk_idx)?
            .load(Ordering::Acquire);
        if bchunk_ptr.is_null() || bslot.saturating_add(meta.byte_len as usize) > STR_CHUNK_LEN {
            return None;
        }
        unsafe {
            let ptr = (*bchunk_ptr).bytes[bslot].get() as *const u8;
            let slice = std::slice::from_raw_parts(ptr, meta.byte_len as usize);
            std::str::from_utf8(slice).ok()
        }
    }

    #[inline]
    pub fn env_meta(&self, local_idx: u32) -> EnvMeta {
        let chunk_idx = (local_idx as usize) >> TERM_CHUNK_SHIFT;
        let slot = (local_idx as usize) & TERM_CHUNK_MASK;
        let chunk_ptr = self.env_chunks[chunk_idx].load(Ordering::Acquire);
        debug_assert!(!chunk_ptr.is_null());
        unsafe { *(*chunk_ptr).entries[slot].get() }
    }

    pub fn counts(&self) -> (u32, u32, u32, u32) {
        let c = self.write.lock();
        (c.term_len, c.extra_len, c.sym_len, c.env_len)
    }
}

impl Drop for PoolLocal {
    fn drop(&mut self) {
        for slot in self.term_chunks.iter_mut() {
            unsafe { dealloc_chunk(*slot.get_mut()) };
        }
        for slot in self.extra_chunks.iter_mut() {
            unsafe { dealloc_chunk(*slot.get_mut()) };
        }
        for slot in self.sym_meta_chunks.iter_mut() {
            unsafe { dealloc_chunk(*slot.get_mut()) };
        }
        for slot in self.sym_byte_chunks.iter_mut() {
            unsafe { dealloc_chunk(*slot.get_mut()) };
        }
        for slot in self.env_chunks.iter_mut() {
            unsafe { dealloc_chunk(*slot.get_mut()) };
        }
    }
}

// ── Canonical Global Runtime Singleton Registry ──────────────────────────────

/// Metadata describing a canonical global runtime singleton (such as
/// `std.mem.DefaultAllocator.default` or a module-level `static`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GlobalRuntimeDescriptor {
    /// Owning declaration ID (`static` or `const` singleton root).
    pub owner: DeclId,
    /// Optional canonical field path (e.g. `DefaultAllocator.default`).
    pub field_path: Vec<u32>,
    /// Deterministic 256-bit digest used by `type_id` Merkle hashing.
    pub digest: [u8; 32],
    /// Human-readable canonical label for S-expression formatting.
    pub label: String,
}

/// Thread-safe content-addressed registry mapping canonical global runtime descriptors
/// to dense deterministic `GlobalRuntimeId(u32)` handles.
pub struct GlobalRuntimeRegistry {
    inner: RwLock<GlobalRuntimeState>,
}

struct GlobalRuntimeState {
    entries: Vec<GlobalRuntimeDescriptor>,
    by_key: FxHashMap<(DeclId, Vec<u32>), GlobalRuntimeId>,
}

impl GlobalRuntimeRegistry {
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(GlobalRuntimeState {
                entries: Vec::new(),
                by_key: FxHashMap::default(),
            }),
        }
    }

    /// Register or retrieve the canonical `GlobalRuntimeId` for `(owner, field_path)`.
    pub fn intern(&self, desc: GlobalRuntimeDescriptor) -> GlobalRuntimeId {
        let key = (desc.owner, desc.field_path.clone());
        {
            let guard = self.inner.read();
            if let Some(&id) = guard.by_key.get(&key) {
                return id;
            }
        }
        let mut guard = self.inner.write();
        if let Some(&id) = guard.by_key.get(&key) {
            return id;
        }
        let id = GlobalRuntimeId(guard.entries.len() as u32);
        guard.entries.push(desc);
        guard.by_key.insert(key, id);
        id
    }

    pub fn get(&self, id: GlobalRuntimeId) -> Option<GlobalRuntimeDescriptor> {
        let guard = self.inner.read();
        guard.entries.get(id.index()).cloned()
    }

    pub fn digest(&self, id: GlobalRuntimeId) -> Option<[u8; 32]> {
        let guard = self.inner.read();
        guard.entries.get(id.index()).map(|d| d.digest)
    }

    pub fn len(&self) -> usize {
        self.inner.read().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Default for GlobalRuntimeRegistry {
    fn default() -> Self {
        Self::new()
    }
}
