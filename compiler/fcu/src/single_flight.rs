//! 16-byte atomic single-flight `UnitSlot` state machine and chunked `UnitTable`.
//!
//! Aligned with `02-fcu-and-concurrency.md` §4.2:
//! - Lock-free fast path (`Acquire` load on `UnitSlot::state`, 1 cache-line read).
//! - Intrusive stack-allocated `WaitNode` parking via `AtomicBool` + `Thread::unpark`
//!   (zero heap allocation, zero lost wakeups, zero UAF).
//! - RAII `InFlightGuard` guaranteeing unwind/panic transitions `InProgress -> Poisoned`
//!   and wakes every parked waiter so no worker thread can ever hang.

use std::cell::UnsafeCell;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::thread::{self, Thread};

use parking_lot::RwLock;
use rustc_hash::FxHashMap;

use crate::handles::{DiagId, ThreadId, UnitSlotIdx};
use crate::unit::{AnalUnit, ElabError, ElabResult};

// ── State bit-packing constants ─────────────────────────────────────────────

const TAG_SHIFT: u32 = 61;

const TAG_MASK: u64 = 0b111 << TAG_SHIFT;

const OWNER_TID_SHIFT: u32 = 54;

const OWNER_TID_MASK: u64 = 0x7F << OWNER_TID_SHIFT; // 7 bits: 0..127

const HAS_WAITERS_BIT: u64 = 1u64 << 53;

const GEN_MASK: u64 = (1u64 << 53) - 1;

const EPOCH_SHIFT: u32 = 32;

const EPOCH_MASK: u64 = ((1u64 << 29) - 1) << EPOCH_SHIFT;

const PAYLOAD_MASK: u64 = 0xFFFF_FFFF;

/// Sentinel value stored in `UnitSlot::wait_head` once a unit has transitioned out
/// of `InProgress` into a terminal state. Prevents any waiter from enqueuing after
/// the owner has drained the wait list.
const CLOSED_WAIT_HEAD: *mut WaitNode = 1usize as *mut WaitNode;

/// Decoded tag of `UnitSlot::state`.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SlotTag {
    Unstarted = 0b000,
    InProgress = 0b001,
    Done = 0b010,
    Failed = 0b011,
    TransitiveFail = 0b100,
    Poisoned = 0b101,
}

impl SlotTag {
    #[inline(always)]
    pub const fn decode(state: u64) -> Self {
        match (state >> TAG_SHIFT) as u8 {
            0b000 => Self::Unstarted,
            0b001 => Self::InProgress,
            0b010 => Self::Done,
            0b011 => Self::Failed,
            0b100 => Self::TransitiveFail,
            _ => Self::Poisoned,
        }
    }
}

/// Decoded snapshot of `UnitSlot::state`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DecodedState {
    Unstarted,
    InProgress {
        owner_tid: ThreadId,
        has_waiters: bool,
        generation: u64,
        raw: u64,
    },
    Done {
        epoch: u32,
        handle: u32,
    },
    Failed {
        diag: DiagId,
    },
    TransitiveFail,
    Poisoned,
}

#[inline(always)]
pub const fn encode_unstarted() -> u64 {
    (SlotTag::Unstarted as u64) << TAG_SHIFT
}

#[inline(always)]
pub const fn encode_in_progress(owner_tid: ThreadId, has_waiters: bool, generation: u64) -> u64 {
    debug_assert!((owner_tid.0 as usize) < crate::handles::MAX_THREADS);
    ((SlotTag::InProgress as u64) << TAG_SHIFT)
        | (((owner_tid.0 as u64) & 0x7F) << OWNER_TID_SHIFT)
        | if has_waiters { HAS_WAITERS_BIT } else { 0 }
        | (generation & GEN_MASK)
}

#[inline(always)]
pub const fn encode_done(epoch: u32, handle: u32) -> u64 {
    ((SlotTag::Done as u64) << TAG_SHIFT)
        | (((epoch as u64) << EPOCH_SHIFT) & EPOCH_MASK)
        | (handle as u64)
}

#[inline(always)]
pub const fn encode_failed(diag: DiagId) -> u64 {
    ((SlotTag::Failed as u64) << TAG_SHIFT) | (diag.0 as u64)
}

#[inline(always)]
pub const fn encode_transitive_fail() -> u64 {
    (SlotTag::TransitiveFail as u64) << TAG_SHIFT
}

#[inline(always)]
pub const fn encode_poisoned() -> u64 {
    (SlotTag::Poisoned as u64) << TAG_SHIFT
}

#[inline(always)]
pub const fn decode_state(raw: u64) -> DecodedState {
    match SlotTag::decode(raw) {
        SlotTag::Unstarted => DecodedState::Unstarted,
        SlotTag::InProgress => DecodedState::InProgress {
            owner_tid: ThreadId(((raw & OWNER_TID_MASK) >> OWNER_TID_SHIFT) as u16),
            has_waiters: (raw & HAS_WAITERS_BIT) != 0,
            generation: raw & GEN_MASK,
            raw,
        },
        SlotTag::Done => DecodedState::Done {
            epoch: ((raw & EPOCH_MASK) >> EPOCH_SHIFT) as u32,
            handle: (raw & PAYLOAD_MASK) as u32,
        },
        SlotTag::Failed => DecodedState::Failed {
            diag: DiagId((raw & PAYLOAD_MASK) as u32),
        },
        SlotTag::TransitiveFail => DecodedState::TransitiveFail,
        SlotTag::Poisoned => DecodedState::Poisoned,
    }
}

/// Intrusive stack-allocated waiter node pushed onto `UnitSlot::wait_head` on slow-path contention.
pub struct WaitNode {
    next: *mut WaitNode,
    done: AtomicBool,
    thread: Thread,
}

/// Exact 16-byte atomic single-flight execution slot (`02-fcu-and-concurrency.md` §4.2).
#[repr(C, align(16))]
pub struct UnitSlot {
    pub state: AtomicU64,
    pub wait_head: AtomicPtr<WaitNode>,
}

// SAFETY: `wait_head` points only to live stack-allocated `WaitNode`s whose owning threads
// block in `park_until_done` until the single-flight owner signals `done` with Release.
unsafe impl Send for UnitSlot {}

unsafe impl Sync for UnitSlot {}

impl UnitSlot {
    #[inline]
    pub const fn new() -> Self {
        Self {
            state: AtomicU64::new(encode_unstarted()),
            wait_head: AtomicPtr::new(ptr::null_mut()),
        }
    }

    #[inline(always)]
    pub fn load_decoded(&self) -> DecodedState {
        decode_state(self.state.load(Ordering::Acquire))
    }

    #[inline(always)]
    pub fn load_raw(&self) -> u64 {
        self.state.load(Ordering::Acquire)
    }

    /// Attempt to atomically claim an `Unstarted` slot for `owner_tid`.
    /// Returns `Ok(in_progress_raw)` on claim, or `Err(current_decoded)` if already claimed/done.
    #[inline]
    pub fn try_claim(&self, owner_tid: ThreadId, generation: u64) -> Result<u64, DecodedState> {
        let desired = encode_in_progress(owner_tid, false, generation);
        match self.state.compare_exchange(
            encode_unstarted(),
            desired,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => Ok(desired),
            Err(observed) => Err(decode_state(observed)),
        }
    }

    /// Publish terminal `Done` state and wake all parked waiters.
    #[inline]
    pub fn finish_done(&self, epoch: u32, handle: u32) {
        self.finish_terminal(encode_done(epoch, handle));
    }

    /// Publish terminal `Failed(diag)` state and wake all parked waiters.
    #[inline]
    pub fn finish_failed(&self, diag: DiagId) {
        self.finish_terminal(encode_failed(diag));
    }

    /// Publish terminal `TransitiveFail` state and wake all parked waiters.
    #[inline]
    pub fn finish_transitive_fail(&self) {
        self.finish_terminal(encode_transitive_fail());
    }

    /// Publish terminal `Poisoned` state (called on panic/unwind) and wake all parked waiters.
    #[inline]
    pub fn finish_poisoned(&self) {
        self.finish_terminal(encode_poisoned());
    }

    #[inline]
    fn finish_terminal(&self, terminal_bits: u64) {
        // Release store pairs with readers' Acquire loads so any data written to
        // DenseDeclTable / BodyStore / SummaryStore is visible before Done is observed.
        self.state.store(terminal_bits, Ordering::Release);
        // Close the wait queue and drain all registered WaitNodes.
        let mut cur = self.wait_head.swap(CLOSED_WAIT_HEAD, Ordering::AcqRel);
        while !cur.is_null() && cur != CLOSED_WAIT_HEAD {
            // SAFETY: Waiter thread remains parked in `park_until_done` until `done` is set to true.
            unsafe {
                let next = (*cur).next;
                let thread = (*cur).thread.clone();
                // Last access to `*cur`: after this Release store, waiter may pop its stack frame.
                (*cur).done.store(true, Ordering::Release);
                thread.unpark();
                cur = next;
            }
        }
    }

    /// Park the calling thread on this slot's intrusive wait queue until the owner transitions
    /// the slot out of `InProgress` (with generation matching `expected_gen`).
    ///
    /// Returns the terminal `DecodedState` observed once woken (or immediately if already finished).
    pub fn park_until_done(&self, expected_gen: u64) -> DecodedState {
        let mut node = WaitNode {
            next: ptr::null_mut(),
            done: AtomicBool::new(false),
            thread: thread::current(),
        };

        // Attempt to enqueue `node` onto `wait_head` while slot is still InProgress.
        loop {
            let cur_state = self.state.load(Ordering::Acquire);
            let decoded = decode_state(cur_state);
            match decoded {
                DecodedState::InProgress { generation, .. } if generation == expected_gen => {}
                other => return other,
            }

            let cur_head = self.wait_head.load(Ordering::Acquire);
            if cur_head == CLOSED_WAIT_HEAD {
                // Owner already finished and closed the wait queue; reload terminal state.
                return self.load_decoded();
            }

            node.next = cur_head;
            if self
                .wait_head
                .compare_exchange_weak(
                    cur_head,
                    &mut node as *mut WaitNode,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                // Best-effort set `HAS_WAITERS_BIT` while still in the same generation.
                if (cur_state & HAS_WAITERS_BIT) == 0 {
                    let _ = self.state.compare_exchange(
                        cur_state,
                        cur_state | HAS_WAITERS_BIT,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    );
                }
                break;
            }
        }

        // Wait until owner drains our node and releases `node.done`.
        while !node.done.load(Ordering::Acquire) {
            thread::park();
        }

        self.load_decoded()
    }

    /// Reset this slot back to `Unstarted` at a quiescent epoch boundary (between incremental runs).
    ///
    /// # Safety contract
    /// Must only be called when no worker threads are concurrently executing or waiting on this slot.
    pub fn reset_quiescent(&self) {
        self.wait_head.store(ptr::null_mut(), Ordering::Relaxed);
        self.state.store(encode_unstarted(), Ordering::Release);
    }
}

impl Default for UnitSlot {
    fn default() -> Self {
        Self::new()
    }
}

/// Convert a terminal `DecodedState` into `ElabResult<u32>`.
#[inline]
pub fn terminal_state_to_result(state: DecodedState) -> Option<ElabResult<u32>> {
    match state {
        DecodedState::Done { handle, .. } => Some(Ok(handle)),
        DecodedState::Failed { diag } => Some(Err(ElabError::Failed(diag))),
        DecodedState::TransitiveFail => Some(Err(ElabError::TransitiveFail)),
        DecodedState::Poisoned => Some(Err(ElabError::Poisoned)),
        DecodedState::Unstarted | DecodedState::InProgress { .. } => None,
    }
}

/// RAII guard for an owned `InProgress` `UnitSlot`.
///
/// If dropped without calling `commit_*`, automatically transitions the slot to `Poisoned`
/// and wakes all parked waiters so panics/unwinds never deadlock the thread pool.
pub struct InFlightGuard<'a> {
    slot: &'a UnitSlot,
    finished: bool,
}

impl<'a> InFlightGuard<'a> {
    #[inline]
    pub fn new(slot: &'a UnitSlot) -> Self {
        Self {
            slot,
            finished: false,
        }
    }

    #[inline]
    pub fn commit_done(mut self, epoch: u32, handle: u32) {
        self.finished = true;
        self.slot.finish_done(epoch, handle);
    }

    #[inline]
    pub fn commit_failed(mut self, diag: DiagId) {
        self.finished = true;
        self.slot.finish_failed(diag);
    }

    #[inline]
    pub fn commit_transitive_fail(mut self) {
        self.finished = true;
        self.slot.finish_transitive_fail();
    }
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.slot.finish_poisoned();
        }
    }
}

// ── Chunked pointer-stable UnitTable ────────────────────────────────────────

const SLOT_CHUNK_SHIFT: u32 = 12;

const SLOT_CHUNK_LEN: usize = 1 << SLOT_CHUNK_SHIFT; // 4,096 slots/chunk (64 KiB)

const MAX_SLOT_CHUNKS: usize = 256; // 1,048,576 AnalUnits max

struct SlotChunk {
    slots: [UnitSlot; SLOT_CHUNK_LEN],
    units: [UnsafeCell<AnalUnit>; SLOT_CHUNK_LEN],
}

impl SlotChunk {
    fn new_boxed() -> Box<Self> {
        // Allocate directly on heap without blowing stack frame.
        let mut slots_vec = Vec::with_capacity(SLOT_CHUNK_LEN);
        for _ in 0..SLOT_CHUNK_LEN {
            slots_vec.push(UnitSlot::new());
        }
        let mut units_vec = Vec::with_capacity(SLOT_CHUNK_LEN);
        for _ in 0..SLOT_CHUNK_LEN {
            units_vec.push(UnsafeCell::new(AnalUnit::NONE));
        }
        let slots: [UnitSlot; SLOT_CHUNK_LEN] = slots_vec
            .try_into()
            .unwrap_or_else(|_| unreachable!("exact chunk len"));
        let units: [UnsafeCell<AnalUnit>; SLOT_CHUNK_LEN] = units_vec
            .try_into()
            .unwrap_or_else(|_| unreachable!("exact chunk len"));
        Box::new(Self { slots, units })
    }
}

const UNIT_INDEX_SHARDS: usize = 64;

#[inline]
fn unit_shard_idx(unit: AnalUnit) -> usize {
    let raw = ((unit.kind as u64) << 48) | ((unit.sub as u64) << 32) | (unit.id as u64);
    let h = raw.wrapping_mul(0x517cc1b727220a95);
    ((h >> 32) as usize ^ h as usize) & (UNIT_INDEX_SHARDS - 1)
}

/// Concurrent single-flight table mapping every `AnalUnit` to a pointer-stable 16B `UnitSlot`
/// and a dense `UnitSlotIdx(u32)` shared with `DepGraph`.
pub struct UnitTable {
    chunks: Box<[AtomicPtr<SlotChunk>; MAX_SLOT_CHUNKS]>,
    len: AtomicU32,
    next_gen: AtomicU64,
    epoch: AtomicU32,
    /// Sharded map from `AnalUnit` -> dense `UnitSlotIdx` (64 shards to eliminate cross-core
    /// `RwLock` contention during parallel elaboration).
    shards: Box<[RwLock<FxHashMap<AnalUnit, UnitSlotIdx>>; UNIT_INDEX_SHARDS]>,
}

// SAFETY: `chunks` are write-once append-only pointers freed only in `Drop`;
// `units[idx]` is written before publishing `idx` in `shards`.
unsafe impl Send for UnitTable {}

unsafe impl Sync for UnitTable {}

impl UnitTable {
    pub fn new() -> Self {
        let mut chunks_vec = Vec::with_capacity(MAX_SLOT_CHUNKS);
        for _ in 0..MAX_SLOT_CHUNKS {
            chunks_vec.push(AtomicPtr::new(ptr::null_mut()));
        }
        let chunks: Box<[AtomicPtr<SlotChunk>; MAX_SLOT_CHUNKS]> = chunks_vec
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("exact MAX_SLOT_CHUNKS"));
        let mut shards_vec = Vec::with_capacity(UNIT_INDEX_SHARDS);
        for _ in 0..UNIT_INDEX_SHARDS {
            shards_vec.push(RwLock::new(FxHashMap::default()));
        }
        let shards: Box<[RwLock<FxHashMap<AnalUnit, UnitSlotIdx>>; UNIT_INDEX_SHARDS]> = shards_vec
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("exact UNIT_INDEX_SHARDS"));
        Self {
            chunks,
            len: AtomicU32::new(0),
            next_gen: AtomicU64::new(1),
            epoch: AtomicU32::new(1),
            shards,
        }
    }

    #[inline]
    pub fn len(&self) -> u32 {
        self.len.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn current_epoch(&self) -> u32 {
        self.epoch.load(Ordering::Acquire)
    }

    #[inline]
    pub fn bump_epoch(&self) -> u32 {
        self.epoch.fetch_add(1, Ordering::AcqRel) + 1
    }

    #[inline]
    pub fn next_generation(&self) -> u64 {
        self.next_gen.fetch_add(1, Ordering::Relaxed)
    }

    /// Look up or allocate a dense `UnitSlotIdx` for `unit`.
    pub fn get_or_alloc(&self, unit: AnalUnit) -> UnitSlotIdx {
        let shard = &self.shards[unit_shard_idx(unit)];
        {
            let map = shard.read();
            if let Some(&idx) = map.get(&unit) {
                return idx;
            }
        }
        let mut map = shard.write();
        if let Some(&idx) = map.get(&unit) {
            return idx;
        }
        let raw_idx = self.len.fetch_add(1, Ordering::AcqRel);
        let chunk_idx = (raw_idx as usize) >> SLOT_CHUNK_SHIFT;
        let in_chunk = (raw_idx as usize) & (SLOT_CHUNK_LEN - 1);
        assert!(
            chunk_idx < MAX_SLOT_CHUNKS,
            "UnitTable capacity exceeded ({MAX_SLOT_CHUNKS} chunks)"
        );

        let chunk_ptr = self.ensure_chunk(chunk_idx);
        // SAFETY: `raw_idx` was uniquely claimed by `fetch_add`; `units[in_chunk]` is written
        // before `slot_idx` is published in `shard`.
        unsafe {
            *(*chunk_ptr).units[in_chunk].get() = unit;
        }
        let slot_idx = UnitSlotIdx(raw_idx);
        map.insert(unit, slot_idx);
        slot_idx
    }

    /// Lookup an existing `UnitSlotIdx` without allocating.
    #[inline]
    pub fn lookup(&self, unit: AnalUnit) -> Option<UnitSlotIdx> {
        self.shards[unit_shard_idx(unit)].read().get(&unit).copied()
    }

    /// Lock-free O(1) access to the `UnitSlot` at `idx`.
    #[inline]
    pub fn slot(&self, idx: UnitSlotIdx) -> &UnitSlot {
        let chunk_idx = idx.index() >> SLOT_CHUNK_SHIFT;
        let in_chunk = idx.index() & (SLOT_CHUNK_LEN - 1);
        let chunk_ptr = self.chunks[chunk_idx].load(Ordering::Acquire);
        debug_assert!(!chunk_ptr.is_null(), "UnitSlotIdx {idx:?} out of bounds");
        // SAFETY: Chunks are append-only and never freed until `UnitTable::drop`.
        unsafe { &(*chunk_ptr).slots[in_chunk] }
    }

    /// Lock-free O(1) reverse lookup from `UnitSlotIdx` to `AnalUnit`.
    #[inline]
    pub fn unit_of(&self, idx: UnitSlotIdx) -> AnalUnit {
        let chunk_idx = idx.index() >> SLOT_CHUNK_SHIFT;
        let in_chunk = idx.index() & (SLOT_CHUNK_LEN - 1);
        let chunk_ptr = self.chunks[chunk_idx].load(Ordering::Acquire);
        debug_assert!(!chunk_ptr.is_null(), "UnitSlotIdx {idx:?} out of bounds");
        // SAFETY: `units[in_chunk]` was written before `idx` was published.
        unsafe { *(*chunk_ptr).units[in_chunk].get() }
    }

    /// Reset a single unit slot to `Unstarted` at a quiescent incremental boundary.
    pub fn reset_slot_quiescent(&self, idx: UnitSlotIdx) {
        self.slot(idx).reset_quiescent();
    }

    /// Reset all unit slots matching a predicate at a quiescent incremental boundary.
    pub fn reset_units_quiescent(&self, indices: &[UnitSlotIdx]) {
        for &idx in indices {
            self.slot(idx).reset_quiescent();
        }
    }

    fn ensure_chunk(&self, chunk_idx: usize) -> *mut SlotChunk {
        let existing = self.chunks[chunk_idx].load(Ordering::Acquire);
        if !existing.is_null() {
            return existing;
        }
        let boxed = SlotChunk::new_boxed();
        let raw = Box::into_raw(boxed);
        match self.chunks[chunk_idx].compare_exchange(
            ptr::null_mut(),
            raw,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => raw,
            Err(winner) => {
                // SAFETY: `raw` was never published.
                unsafe { drop(Box::from_raw(raw)) };
                winner
            }
        }
    }
}

impl Default for UnitTable {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for UnitTable {
    fn drop(&mut self) {
        for slot in self.chunks.iter_mut() {
            let ptr = *slot.get_mut();
            if !ptr.is_null() {
                // SAFETY: Exclusively owned in Drop; originally allocated via `Box::into_raw`.
                unsafe { drop(Box::from_raw(ptr)) };
            }
        }
    }
}

const _: () = {
    assert!(std::mem::size_of::<UnitSlot>() == 16);
    assert!(std::mem::align_of::<UnitSlot>() == 16);
    assert!(TAG_MASK == 0xE000_0000_0000_0000);
};
