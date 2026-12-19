# Issue 0285: `std.sync.Barrier.wait` Lock-Free Race Causes Duplicate Leaders, Premature Release, and Permanent Deadlock

- **Severity**: Sev-0 (100%-reproducible permanent deadlock at both `-O0` and `-O2`, duplicate `is_leader() == true` per generation, and premature barrier fall-through in `std.sync.Barrier.wait`)
- **Status**: Resolved on branch `swarm/fix-stdlib` (commit `0151ea9f`, merged to `dev@59fa191b`) — replaced lock-free `std.sync.Barrier.wait` with `Mutex<BarrierState>` + `Condvar` generation handoff.
- **Affected Subsystem**:
  - `library/std/sync/locks.fl:907-941` (`Barrier` and `Barrier.wait`)

## Authoritative Specification
- `library/std/sync/locks.fl` & standard multi-threaded reusable barrier contract:
  - A `Barrier.new(n)` synchronizes groups of `n` threads calling `wait()`:
    1. Exactly **one** thread per group of `n` receives `BarrierWaitResult.is_leader() == true`; the other `n - 1` threads receive `false`.
    2. No thread in a group may return from `wait()` before all `n` threads in that group have arrived.
    3. Concurrent callers (including `k > n` threads reusing the barrier across generations, e.g. 4 threads on `Barrier.new(2)`) MUST NOT lose arrivals or deadlock.

## Minimal Self-Contained Repro (`w86_4_barrier_wait_race_deadlock_and_dup_leader.fl`)
```flurry
use std.mem.Arc;
use std.sync.Barrier;
use std.sync.atomics.{AtomicUsize, AtomicOrdering};
use std.sync.thread.{scope, ThreadScope};

fn main() -> i32 {
    let b = Arc<Barrier>.new(Barrier.new(2usize));
    let leaders = Arc<AtomicUsize>.new(AtomicUsize.new(0usize));
    let leaders_main = leaders.clone();
    scope(|s: *ThreadScope| {
        var t: usize = 0usize;
        while t < 4usize {
            let b_c = b.clone();
            let l_c = leaders.clone();
            let _ = s.spawn(|| {
                var r: usize = 0usize;
                while r < 200usize {
                    let res = unsafe { b_c.as_ptr().wait() };
                    if res.is_leader() {
                        let _ = unsafe { l_c.as_ptr().fetch_add(1usize, AtomicOrdering.acq_rel) };
                    }
                    r = r + 1usize;
                }
            });
            t = t + 1usize;
        }
    });
    let total = unsafe { leaders_main.as_ptr().load(AtomicOrdering.acquire) };
    if total == 400usize {
        return 0i32;
    }
    return total.as(i32);
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Expected**: Completes cleanly with `total == 400` (`exit code 0`), matching the 2-thread baseline (`w86_4b_barrier_2threads.fl`: `O0=0 | O2=0`).
- **Actual**: **10/10 runs permanently deadlock** (`timeout 1` kills process with exit code **`124`**):
  - `O0_RUN1..5 = 124, 124, 124, 124, 124`
  - `O2_RUN1..5 = 124, 124, 124, 124, 124`

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w86_wave26/verify_w86_soundness.py::verify_0285_barrier_wait_race`:
- Counterexample: `[arrived_t1 = 1, arrived_t2 = 2, arrived_t3 = 3]` -> `num_leaders == 2 > 1` and `count_after_t3_reset == 0 < 1` (lost arrival -> deadlock, SAT).
- Fix soundness: serializing `(count, generation)` under a `Mutex` proves `deadlock_lost_arrival` UNSAT.

## Root Cause Analysis
In `library/std/sync/locks.fl:922-940`:
```flurry
pub fn wait(*self) -> BarrierWaitResult {
    let gen = self.generation.load(AtomicOrdering.acquire);
    let prev = self.count.fetch_add(1, AtomicOrdering.acq_rel);
    let arrived = ...;
    if arrived >= self.num_threads.* {
        self.count.store(0, AtomicOrdering.release);
        let _ = self.generation.fetch_add(1, AtomicOrdering.release);
        futex_wake_all(self.generation);
        BarrierWaitResult.new(true)
    } else {
        while self.generation.load(AtomicOrdering.acquire) == gen {
            futex_wait(self.generation, gen);
        }
        BarrierWaitResult.new(false)
    }
}
```
Three unsynchronized races break the barrier protocol:
1. **Duplicate leaders**: When `T1`, `T2`, `T3` all execute `count.fetch_add(1)` before `count.store(0)`, BOTH `T2` (`arrived = 2 >= 2`) and `T3` (`arrived = 3 >= 2`) take the leader branch and return `is_leader() == true`.
2. **Lost arrivals -> permanent deadlock**: `T2` executes `count.store(0)` and `generation.fetch_add(1)`; `T1` wakes and enters the next round (`count` becomes `1`); THEN `T3` executes `count.store(0)`, silently wiping `T1`'s arrival -> subsequent threads wait forever!
3. **Premature release**: Reading `gen = self.generation.load()` *before* `count.fetch_add(1)` allows a preempted thread to observe a bumped `generation != gen` immediately after `fetch_add(1)`, skipping the wait loop while leaving a stray `count = 1` that breaks the next generation.

## Recommended Fix
Protect `(count: usize, generation: usize)` inside a `Mutex<BarrierState>` paired with a `Condvar` (standard textbook reusable barrier): lock the mutex, snapshot `let local_gen = state.generation`, increment `state.count`, if `state.count < self.num_threads` wait on `condvar` while `state.generation == local_gen`, else reset `state.count = 0`, increment `state.generation`, `notify_all()`, and return `BarrierWaitResult.new(true)`.
