//! Cross-thread `WaitGraph` cycle detector (`02-fcu-and-concurrency.md` §4.3).
//!
//! Touched ONLY on the slow path when a worker encounters `InProgress { owner_tid != self.tid }`.
//! Deterministically canonicalizes any detected cycle by rotating to `min(AnalUnit)`, ensuring
//! schedule-independent diagnostics and mathematically eliminating deadlocks.

use smallvec::SmallVec;

use crate::handles::{MAX_THREADS, ThreadId, UnitSlotIdx};
use crate::unit::AnalUnit;

/// Directed wait edge recording that thread `requester` (working on `requester_unit`)
/// is blocked waiting for `target_unit` (`target_slot` at `target_gen`) currently owned
/// by `target_owner`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct WaitEdge {
    pub target_owner: ThreadId,
    pub target_unit: AnalUnit,
    pub target_slot: UnitSlotIdx,
    pub target_gen: u64,
    pub requester_unit: AnalUnit,
}

/// Result of attempting to register a cross-thread wait edge.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum WaitDecision {
    /// No cycle formed; the wait edge is now installed in `WaitGraph`.
    Registered,
    /// Cycle detected! Contains the closed cycle rotated so `min(AnalUnit)` is first.
    /// The wait edge was NOT installed (caller must NOT park).
    Cycle(Vec<AnalUnit>),
}

/// Cross-thread wait-edge graph guarded by `Fcu::wait_graph: Mutex<WaitGraph>`.
///
/// Walk complexity is strictly `O(T <= 128)`, touching 1–2 cache lines.
pub struct WaitGraph {
    pub waiting_on: [Option<WaitEdge>; MAX_THREADS],
    pub active_top: [Option<AnalUnit>; MAX_THREADS],
}

impl WaitGraph {
    pub const fn new() -> Self {
        Self {
            waiting_on: [None; MAX_THREADS],
            active_top: [None; MAX_THREADS],
        }
    }

    #[inline]
    pub fn set_active_top(&mut self, tid: ThreadId, unit: Option<AnalUnit>) {
        self.active_top[tid.index()] = unit;
    }

    #[inline]
    pub fn clear_wait(&mut self, tid: ThreadId) -> Option<WaitEdge> {
        self.waiting_on[tid.index()].take()
    }

    /// Check whether adding `tid -> (target_unit owned by target_owner)` creates a cycle.
    ///
    /// `is_edge_live` verifies that each traversed `WaitEdge`'s target slot is STILL
    /// `InProgress` with matching `(target_owner, target_gen)`. When an owner commits a unit
    /// and immediately claims a new unit that waits on its former waiter before the woken
    /// waiter has acquired `wait_graph` to run `clear_wait`, the waiter's old edge is stale
    /// (`!is_edge_live`); pruning it prevents false cross-thread cycle reports (`E9001`).
    ///
    /// If no cycle is formed, installs `waiting_on[tid] = Some(edge)` and returns `Registered`.
    /// If a cycle is formed, does NOT install the edge and returns `Cycle(canonical_cycle)`
    /// rotated so `min(cycle)` (by `AnalUnit`'s deterministic `Ord`) is at index 0.
    pub fn register_or_detect_cycle<F>(
        &mut self,
        requester_tid: ThreadId,
        requester_stack: &[AnalUnit],
        edge: WaitEdge,
        mut is_edge_live: F,
    ) -> WaitDecision
    where
        F: FnMut(WaitEdge) -> bool,
    {
        // Guard against self-wait (should already be caught by O(1) intra-thread check).
        if edge.target_owner == requester_tid {
            return WaitDecision::Cycle(canonicalize_intra_thread_cycle(
                requester_stack,
                edge.target_unit,
            ));
        }

        let mut cur = edge.target_owner;
        let mut chain: SmallVec<[AnalUnit; 16]> = SmallVec::new();
        chain.push(edge.target_unit);

        // Visited bitmap prevents infinite looping if an unrelated set of threads is
        // mid-unwinding another cycle.
        let mut visited = [false; MAX_THREADS];
        visited[requester_tid.index()] = true;

        while let Some(next_edge) = self.waiting_on[cur.index()] {
            if !is_edge_live(next_edge) {
                // Target unit already completed or changed generation; `cur` has been woken
                // and is simply waiting to acquire `wait_graph` to call `clear_wait`.
                self.waiting_on[cur.index()] = None;
                break;
            }
            if visited[cur.index()] {
                // Unrelated cycle elsewhere — our edge itself does not close a cycle with requester_tid.
                break;
            }
            visited[cur.index()] = true;
            chain.push(next_edge.target_unit);

            if next_edge.target_owner == requester_tid {
                // Cycle closed back to `requester_tid`!
                // If `next_edge.target_unit` is earlier on `requester_stack` than `edge.requester_unit`,
                // splice the intermediate units on `requester_stack` to form the exact closed cycle.
                if let Some(pos) = requester_stack
                    .iter()
                    .position(|&u| u == next_edge.target_unit)
                {
                    for &u in &requester_stack[pos + 1..] {
                        if !chain.contains(&u) {
                            chain.push(u);
                        }
                    }
                }
                return WaitDecision::Cycle(rotate_cycle_to_min(chain.into_vec()));
            }
            cur = next_edge.target_owner;
        }

        self.waiting_on[requester_tid.index()] = Some(edge);
        WaitDecision::Registered
    }

    /// Read-only check whether `requester_tid -> target_owner` would form a cycle (used by
    /// `FnVerify` to promote mutually recursive private functions to local Tarjan SCC fixed-point
    /// rather than reporting a fatal cycle).
    pub fn would_form_cycle<F>(
        &self,
        requester_tid: ThreadId,
        target_owner: ThreadId,
        mut is_edge_live: F,
    ) -> bool
    where
        F: FnMut(WaitEdge) -> bool,
    {
        if target_owner == requester_tid {
            return true;
        }
        let mut cur = target_owner;
        let mut visited = [false; MAX_THREADS];
        visited[requester_tid.index()] = true;
        while let Some(next_edge) = self.waiting_on[cur.index()] {
            if !is_edge_live(next_edge) {
                return false;
            }
            if visited[cur.index()] {
                return false;
            }
            visited[cur.index()] = true;
            if next_edge.target_owner == requester_tid {
                return true;
            }
            cur = next_edge.target_owner;
        }
        false
    }
}

impl Default for WaitGraph {
    fn default() -> Self {
        Self::new()
    }
}

/// Extract the exact closed cycle from a single thread's active stack when `target` is already on it,
/// and rotate so `min(cycle)` is first.
pub fn canonicalize_intra_thread_cycle(stack: &[AnalUnit], target: AnalUnit) -> Vec<AnalUnit> {
    if let Some(pos) = stack.iter().position(|&u| u == target) {
        rotate_cycle_to_min(stack[pos..].to_vec())
    } else {
        vec![target]
    }
}

/// Rotate a non-empty cycle vector so that the deterministically smallest `AnalUnit`
/// (under `AnalUnit::Ord`) sits at index 0.
pub fn rotate_cycle_to_min(mut cycle: Vec<AnalUnit>) -> Vec<AnalUnit> {
    if cycle.len() <= 1 {
        return cycle;
    }
    let mut min_idx = 0usize;
    for i in 1..cycle.len() {
        if cycle[i] < cycle[min_idx] {
            min_idx = i;
        }
    }
    cycle.rotate_left(min_idx);
    cycle
}
