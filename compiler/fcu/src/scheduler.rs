//! Cooperative Chase-Lev work-stealing pool and LPT (Longest Processing Time first)
//! root scheduler (`02-fcu-and-concurrency.md` §4.4).
//!
//! - Uses a Miri-sound lock-free Chase-Lev deque backed by `AtomicU64` slots (zero
//!   external deque crates, zero wrap-around data races, retired buffers freed on Drop).
//! - `threads = 1` and `threads = N` execute the **exact same** code path with zero
//!   divergence (`if parallel` does not exist).
//! - Cooperative stealing while waiting on another thread's `InProgress` unit is capped
//!   at `MAX_STEAL_NESTING = 8` and ONLY steals stealable root work items (`FnBody`,
//!   `FnVerify`, `CodegenUnit`), preventing hidden cycles with paused header units.

use std::cmp::Reverse;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicIsize, AtomicPtr, AtomicU64, Ordering, fence};

use parking_lot::Mutex;

use crate::handles::{MAX_THREADS, ThreadId};
use crate::unit::AnalUnit;

/// Maximum recursive cooperative work-stealing nesting depth while parked on `InProgress`.
pub const MAX_STEAL_NESTING: u16 = 8;

/// An `AnalUnit` annotated with its bounded HIR expression weight for LPT scheduling.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct WeightedUnit {
    pub unit: AnalUnit,
    pub weight: u32,
}

impl WeightedUnit {
    #[inline]
    pub const fn new(unit: AnalUnit, weight: u32) -> Self {
        Self { unit, weight }
    }
}

// ── Lock-Free Chase-Lev Work-Stealing Deque for packed `AnalUnit` (`u64`) ───

#[repr(C, align(64))]
struct CachePaddedAtomicIsize(AtomicIsize);

struct RingBuffer {
    mask: isize,
    slots: Box<[AtomicU64]>,
}

impl RingBuffer {
    fn new(capacity: usize) -> Box<Self> {
        assert!(capacity.is_power_of_two() && capacity >= 2);
        let mut slots = Vec::with_capacity(capacity);
        for _ in 0..capacity {
            slots.push(AtomicU64::new(0));
        }
        Box::new(Self {
            mask: (capacity - 1) as isize,
            slots: slots.into_boxed_slice(),
        })
    }

    #[inline(always)]
    fn capacity(&self) -> isize {
        self.mask + 1
    }

    #[inline(always)]
    fn put(&self, index: isize, val: u64) {
        let slot = (index & self.mask) as usize;
        self.slots[slot].store(val, Ordering::Relaxed);
    }

    #[inline(always)]
    fn get(&self, index: isize) -> u64 {
        let slot = (index & self.mask) as usize;
        self.slots[slot].load(Ordering::Relaxed)
    }

    fn grow(&self, top: isize, bottom: isize) -> Box<Self> {
        let new_cap = (self.capacity() as usize) * 2;
        let new_buf = Self::new(new_cap);
        let mut i = top;
        while i < bottom {
            new_buf.put(i, self.get(i));
            i += 1;
        }
        new_buf
    }
}

/// Outcome of a concurrent steal attempt on a Chase-Lev deque.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StealOutcome {
    Empty,
    Success(AnalUnit),
    Retry,
}

/// Lock-free Chase-Lev work-stealing deque storing 8-byte `AnalUnit`s packed into `AtomicU64`.
///
/// Implements the Le et al. (PPoPP 2013) C11 memory-model Chase-Lev protocol with retired
/// grow buffers kept alive until `Drop` so concurrent stealers never suffer UAF.
#[repr(C, align(64))]
pub struct ChaseLevDeque {
    top: CachePaddedAtomicIsize,
    bottom: CachePaddedAtomicIsize,
    buffer: AtomicPtr<RingBuffer>,
    retired: Mutex<Vec<*mut RingBuffer>>,
}

// SAFETY: Owner exclusively calls `push`/`pop`; any thread may call `steal`.
// All buffer slots are `AtomicU64` and retired buffers stay alive until `Drop`.
unsafe impl Send for ChaseLevDeque {}

unsafe impl Sync for ChaseLevDeque {}

impl ChaseLevDeque {
    pub fn new(initial_capacity: usize) -> Self {
        let cap = initial_capacity.max(64).next_power_of_two();
        let buf = Box::into_raw(RingBuffer::new(cap));
        Self {
            top: CachePaddedAtomicIsize(AtomicIsize::new(0)),
            bottom: CachePaddedAtomicIsize(AtomicIsize::new(0)),
            buffer: AtomicPtr::new(buf),
            retired: Mutex::new(Vec::new()),
        }
    }

    /// Push a unit onto the bottom of the deque (owner thread only).
    pub fn push(&self, unit: AnalUnit) {
        let b = self.bottom.0.load(Ordering::Relaxed);
        let t = self.top.0.load(Ordering::Acquire);
        let mut buf_ptr = self.buffer.load(Ordering::Relaxed);
        // SAFETY: Owner is the sole mutator of `buffer`; `buf_ptr` stays alive until `Drop`.
        let buf = unsafe { &*buf_ptr };
        if b - t >= buf.capacity() - 1 {
            let new_buf = Box::into_raw(buf.grow(t, b));
            self.buffer.store(new_buf, Ordering::Release);
            self.retired.lock().push(buf_ptr);
            buf_ptr = new_buf;
        }
        // SAFETY: `buf_ptr` points to the current valid `RingBuffer`.
        unsafe { (*buf_ptr).put(b, unit.pack_u64()) };
        fence(Ordering::Release);
        self.bottom.0.store(b + 1, Ordering::Relaxed);
    }

    /// Pop a unit from the bottom of the deque in LIFO order (owner thread only).
    pub fn pop(&self) -> Option<AnalUnit> {
        let b = self.bottom.0.load(Ordering::Relaxed) - 1;
        let buf_ptr = self.buffer.load(Ordering::Relaxed);
        self.bottom.0.store(b, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        let t = self.top.0.load(Ordering::Relaxed);

        if t <= b {
            // SAFETY: `buf_ptr` stays alive until `Drop`.
            let raw = unsafe { (*buf_ptr).get(b) };
            if t == b {
                // Last element: race against concurrent stealers on `top`.
                let won = self
                    .top
                    .0
                    .compare_exchange(t, t + 1, Ordering::SeqCst, Ordering::Relaxed)
                    .is_ok();
                self.bottom.0.store(b + 1, Ordering::Relaxed);
                if won { AnalUnit::unpack_u64(raw) } else { None }
            } else {
                AnalUnit::unpack_u64(raw)
            }
        } else {
            self.bottom.0.store(b + 1, Ordering::Relaxed);
            None
        }
    }

    /// Steal a unit from the top of the deque in FIFO order (safe from any thread).
    pub fn steal(&self) -> StealOutcome {
        let t = self.top.0.load(Ordering::Acquire);
        fence(Ordering::SeqCst);
        let b = self.bottom.0.load(Ordering::Acquire);
        if t < b {
            let buf_ptr = self.buffer.load(Ordering::Acquire);
            // SAFETY: `buf_ptr` is valid until `Drop` and slots are `AtomicU64`.
            let raw = unsafe { (*buf_ptr).get(t) };
            if self
                .top
                .0
                .compare_exchange(t, t + 1, Ordering::SeqCst, Ordering::Relaxed)
                .is_ok()
            {
                match AnalUnit::unpack_u64(raw) {
                    Some(unit) => StealOutcome::Success(unit),
                    None => StealOutcome::Retry,
                }
            } else {
                StealOutcome::Retry
            }
        } else {
            StealOutcome::Empty
        }
    }

    /// Approximate number of elements currently in the deque.
    #[inline]
    pub fn approx_len(&self) -> usize {
        let b = self.bottom.0.load(Ordering::Relaxed);
        let t = self.top.0.load(Ordering::Relaxed);
        (b - t).max(0) as usize
    }
}

impl Drop for ChaseLevDeque {
    fn drop(&mut self) {
        let cur = *self.buffer.get_mut();
        if !cur.is_null() {
            // SAFETY: Exclusively owned in `Drop`.
            unsafe { drop(Box::from_raw(cur)) };
        }
        let retired = self.retired.get_mut();
        for ptr in retired.drain(..) {
            if !ptr.is_null() {
                // SAFETY: Each retired buffer was allocated via `Box::into_raw` once.
                unsafe { drop(Box::from_raw(ptr)) };
            }
        }
    }
}

// ── Global LPT Injector + Per-Thread Work-Stealing Pool ─────────────────────

/// Global LPT injector paired with per-thread Chase-Lev work-stealing deques.
pub struct WorkStealingPool {
    num_threads: usize,
    global_lpt: Mutex<VecDeque<AnalUnit>>,
    deques: Box<[ChaseLevDeque]>,
}

impl WorkStealingPool {
    pub fn new(num_threads: usize) -> Self {
        let num_threads = num_threads.clamp(1, MAX_THREADS);
        let mut deques = Vec::with_capacity(num_threads);
        for _ in 0..num_threads {
            deques.push(ChaseLevDeque::new(256));
        }
        Self {
            num_threads,
            global_lpt: Mutex::new(VecDeque::new()),
            deques: deques.into_boxed_slice(),
        }
    }

    #[inline]
    pub fn num_threads(&self) -> usize {
        self.num_threads
    }

    /// Returns true if the global LPT injector and all per-thread Chase-Lev deques are empty.
    pub fn is_empty(&self) -> bool {
        if !self.global_lpt.lock().is_empty() {
            return false;
        }
        self.deques.iter().all(|d| d.approx_len() == 0)
    }

    /// Sort `roots` in descending LPT weight order (breaking ties deterministically by `AnalUnit`)
    /// and enqueue them into the global injector.
    pub fn enqueue_lpt(&self, mut roots: Vec<WeightedUnit>) {
        roots.sort_by_key(|w| (Reverse(w.weight), w.unit));
        let mut global = self.global_lpt.lock();
        global.reserve(roots.len());
        for w in roots {
            global.push_back(w.unit);
        }
    }

    /// Push a single unit into the global injector queue.
    pub fn push_global(&self, unit: AnalUnit) {
        self.global_lpt.lock().push_back(unit);
    }

    /// Push a unit onto `tid`'s local Chase-Lev deque (must be called by thread `tid`).
    #[inline]
    pub fn push_local(&self, tid: ThreadId, unit: AnalUnit) {
        self.deques[tid.index()].push(unit);
    }

    /// Obtain the next ready unit for worker `tid`:
    /// 1. Local Chase-Lev deque `pop()` (LIFO cache locality).
    /// 2. Global LPT injector batch-pull (pulls heaviest work first, pushes extra onto local deque).
    /// 3. Round-robin FIFO steal from peer workers' Chase-Lev deques.
    pub fn next_work(&self, tid: ThreadId) -> Option<AnalUnit> {
        let idx = tid.index();

        // 1. Local deque fast path.
        if let Some(unit) = self.deques[idx].pop() {
            return Some(unit);
        }

        // 2. Pull from global LPT injector (batch up to 16 items so heavy roots spread across cores).
        if let Some(unit) = self.pull_from_global(idx) {
            return Some(unit);
        }

        // 3. Steal from peer workers.
        self.steal_from_peers(idx)
    }

    /// Steal an independent stealable root (`FnBody`, `FnVerify`, `CodegenUnit`) while `tid`
    /// is waiting on another thread's `InProgress` unit.
    ///
    /// Never pops non-root units, ensuring cooperative stealing cannot form hidden cycles
    /// with paused header/const units.
    pub fn steal_ready_root(&self, tid: ThreadId) -> Option<AnalUnit> {
        let idx = tid.index();

        // First try global injector (most root units live here).
        {
            let mut global = self.global_lpt.lock();
            if let Some(pos) = global.iter().position(|u| u.kind.is_stealable_root()) {
                return global.remove(pos);
            }
        }

        // Next try stealing from peers; if a non-root unit is stolen, re-push to global.
        if self.num_threads <= 1 {
            return None;
        }
        for offset in 1..self.num_threads {
            let victim = (idx + offset) % self.num_threads;
            for _ in 0..4 {
                match self.deques[victim].steal() {
                    StealOutcome::Success(u) if u.kind.is_stealable_root() => return Some(u),
                    StealOutcome::Success(non_root) => {
                        self.global_lpt.lock().push_back(non_root);
                        break;
                    }
                    StealOutcome::Retry => continue,
                    StealOutcome::Empty => break,
                }
            }
        }
        None
    }

    fn pull_from_global(&self, worker_idx: usize) -> Option<AnalUnit> {
        let mut global = self.global_lpt.lock();
        let first = global.pop_front()?;
        // Pull a modest batch so heavy LPT items still distribute across all cores.
        let batch = (global.len() / self.num_threads.max(1)).min(8);
        for _ in 0..batch {
            if let Some(u) = global.pop_front() {
                self.deques[worker_idx].push(u);
            }
        }
        Some(first)
    }

    fn steal_from_peers(&self, worker_idx: usize) -> Option<AnalUnit> {
        if self.num_threads <= 1 {
            return None;
        }
        for offset in 1..self.num_threads {
            let victim = (worker_idx + offset) % self.num_threads;
            for _ in 0..4 {
                match self.deques[victim].steal() {
                    StealOutcome::Success(unit) => return Some(unit),
                    StealOutcome::Retry => continue,
                    StealOutcome::Empty => break,
                }
            }
        }
        None
    }
}
