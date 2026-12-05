//! Thread-local transient work arena scope for per-body ephemeral state.
//!
//! Flurry separates **persistent cache boundaries** (file syntax trees,
//! top-level item headers, frozen function IR / summaries) from **ephemeral
//! per-body work** (active inference variables, waiters, candidate
//! transactions, control-flow scratchpad).  [`WorkArenaScope`] provides an
//! RAII thread-local bump arena whose entire slab memory is released in one
//! drop when leaving a body scope, guaranteeing ephemeral state cannot leak
//! across persistence boundaries.

use std::cell::RefCell;
use std::fmt;

use crate::fingerprint::write_escaped_str;

const DEFAULT_CHUNK_CAPACITY: usize = 4096;

/// Bump-allocated slab arena holding transient scratch bytes within one body scope.
#[derive(Debug)]
pub struct WorkArena {
    label: String,
    chunks: Vec<Vec<u8>>,
    allocated_bytes: usize,
    allocation_count: usize,
}

impl WorkArena {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            chunks: Vec::new(),
            allocated_bytes: 0,
            allocation_count: 0,
        }
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn allocated_bytes(&self) -> usize {
        self.allocated_bytes
    }

    pub fn allocation_count(&self) -> usize {
        self.allocation_count
    }

    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Copy `bytes` into the transient bump arena and return a slice backed by it.
    pub fn alloc_bytes(&mut self, bytes: &[u8]) -> &[u8] {
        self.ensure_capacity(bytes.len());
        let chunk = self.chunks.last_mut().expect("chunk allocated");
        let start = chunk.len();
        chunk.extend_from_slice(bytes);
        self.allocated_bytes += bytes.len();
        self.allocation_count += 1;
        &chunk[start..start + bytes.len()]
    }

    /// Copy a UTF-8 string into the transient bump arena.
    pub fn alloc_str(&mut self, text: &str) -> &str {
        let slice = self.alloc_bytes(text.as_bytes());
        std::str::from_utf8(slice).expect("valid utf-8 copied from &str")
    }

    /// Reserve `len` zeroed bytes in the transient bump arena for mutable scratch work.
    pub fn alloc_zeroed(&mut self, len: usize) -> &mut [u8] {
        self.ensure_capacity(len);
        let chunk = self.chunks.last_mut().expect("chunk allocated");
        let start = chunk.len();
        chunk.resize(start + len, 0);
        self.allocated_bytes += len;
        self.allocation_count += 1;
        &mut chunk[start..start + len]
    }

    /// Release all slabs held by this arena immediately.
    pub fn reset(&mut self) {
        self.chunks.clear();
        self.allocated_bytes = 0;
        self.allocation_count = 0;
    }

    fn ensure_capacity(&mut self, needed: usize) {
        let fits_current = self
            .chunks
            .last()
            .is_some_and(|chunk| chunk.capacity() - chunk.len() >= needed);
        if !fits_current {
            let cap = needed.max(DEFAULT_CHUNK_CAPACITY);
            self.chunks.push(Vec::with_capacity(cap));
        }
    }
}

/// Deterministic observability counters for thread-local transient work arenas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkArenaStats {
    pub scopes_entered: u64,
    pub scopes_released: u64,
    pub current_depth: usize,
    pub peak_bytes: usize,
    pub total_released_bytes: u64,
}

impl fmt::Display for WorkArenaStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(work-arena-stats (scopes-entered {}) (scopes-released {}) (current-depth {}) (peak-bytes {}) (total-released-bytes {}))",
            self.scopes_entered,
            self.scopes_released,
            self.current_depth,
            self.peak_bytes,
            self.total_released_bytes
        )
    }
}

#[derive(Default)]
struct ThreadArenaStack {
    frames: Vec<WorkArena>,
    stats: WorkArenaStats,
}

thread_local! {
    static ARENA_STACK: RefCell<ThreadArenaStack> = RefCell::new(ThreadArenaStack::default());
}

/// RAII guard for a thread-local transient work arena frame.
///
/// Entering a scope allocates a fresh per-body [`WorkArena`] on the current
/// thread; dropping the guard releases the entire arena in bulk so transient
/// elaboration/analysis allocations never persist across query boundaries.
pub struct WorkArenaScope {
    expected_depth: usize,
    label: String,
    _not_send: std::marker::PhantomData<*mut ()>,
}

/// Alias emphasizing the RAII guard role of [`WorkArenaScope`].
pub type ScopedArenaGuard = WorkArenaScope;

impl WorkArenaScope {
    /// Enter a fresh thread-local transient arena scope labeled `label`.
    pub fn enter(label: impl Into<String>) -> Self {
        let label = label.into();
        let expected_depth = ARENA_STACK.with(|cell| {
            let mut stack = cell.borrow_mut();
            stack.frames.push(WorkArena::new(label.clone()));
            stack.stats.scopes_entered += 1;
            stack.stats.current_depth = stack.frames.len();
            stack.frames.len()
        });
        Self {
            expected_depth,
            label,
            _not_send: std::marker::PhantomData,
        }
    }

    /// Execute `body` inside a fresh transient work arena, releasing all
    /// ephemeral allocations as soon as `body` returns (or unwinds).
    ///
    /// Only owned, frozen boundary values `R` may escape the scope.
    pub fn run<R>(label: impl Into<String>, body: impl FnOnce(&mut WorkArena) -> R) -> R {
        let _guard = Self::enter(label);
        ARENA_STACK.with(|cell| {
            let mut local = {
                let mut stack = cell.borrow_mut();
                stack
                    .frames
                    .pop()
                    .expect("active work arena frame just pushed")
            };
            struct Restore<'a>(&'a RefCell<ThreadArenaStack>, Option<WorkArena>);
            impl Drop for Restore<'_> {
                fn drop(&mut self) {
                    if let Some(arena) = self.1.take() {
                        let mut stack = self.0.borrow_mut();
                        let bytes = arena.allocated_bytes();
                        if bytes > stack.stats.peak_bytes {
                            stack.stats.peak_bytes = bytes;
                        }
                        stack.frames.push(arena);
                    }
                }
            }
            let mut restore = Restore(cell, None);
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(&mut local)));
            restore.1 = Some(local);
            drop(restore);
            match result {
                Ok(value) => value,
                Err(payload) => std::panic::resume_unwind(payload),
            }
        })
    }

    /// Borrow the innermost active transient arena on the current thread.
    pub fn with_current<R>(f: impl FnOnce(&mut WorkArena) -> R) -> Option<R> {
        ARENA_STACK.with(|cell| {
            let mut stack = cell.borrow_mut();
            let frame = stack.frames.last_mut()?;
            let result = f(frame);
            let bytes = frame.allocated_bytes();
            if bytes > stack.stats.peak_bytes {
                stack.stats.peak_bytes = bytes;
            }
            Some(result)
        })
    }

    /// Returns `true` if at least one transient arena scope is active on this thread.
    pub fn is_active() -> bool {
        Self::current_depth() > 0
    }

    /// Nesting depth of active transient work arenas on the current thread.
    pub fn current_depth() -> usize {
        ARENA_STACK.with(|cell| cell.borrow().frames.len())
    }

    /// Total bytes currently live across all active transient work arenas on this thread.
    pub fn current_live_bytes() -> usize {
        ARENA_STACK.with(|cell| {
            cell.borrow()
                .frames
                .iter()
                .map(WorkArena::allocated_bytes)
                .sum()
        })
    }

    /// Snapshot thread-local transient arena statistics.
    pub fn stats() -> WorkArenaStats {
        ARENA_STACK.with(|cell| cell.borrow().stats)
    }

    /// Reset cumulative counters on the current thread (preserving `current_depth`).
    pub fn reset_stats() {
        ARENA_STACK.with(|cell| {
            let mut stack = cell.borrow_mut();
            let depth = stack.frames.len();
            stack.stats = WorkArenaStats {
                current_depth: depth,
                ..WorkArenaStats::default()
            };
        });
    }

    pub fn label(&self) -> &str {
        &self.label
    }
}

impl fmt::Display for WorkArenaScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(work-arena-scope (label ")?;
        write_escaped_str(f, &self.label)?;
        write!(f, ") (depth {}))", self.expected_depth)
    }
}

impl Drop for WorkArenaScope {
    fn drop(&mut self) {
        ARENA_STACK.with(|cell| {
            let mut stack = cell.borrow_mut();
            if let Some(frame) = stack.frames.pop() {
                let bytes = frame.allocated_bytes();
                if bytes > stack.stats.peak_bytes {
                    stack.stats.peak_bytes = bytes;
                }
                stack.stats.total_released_bytes += bytes as u64;
                stack.stats.scopes_released += 1;
                stack.stats.current_depth = stack.frames.len();
                // `frame` drops here, releasing all slab Vec<u8> buffers in bulk.
            }
        });
    }
}
