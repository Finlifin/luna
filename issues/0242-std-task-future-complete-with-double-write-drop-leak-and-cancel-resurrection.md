# Issue 0242: `std.task.Future.complete_with` Unconditionally Overwrites `MaybeUninit` — Silent `Drop` Leak, `cancel()` Resurrection, and Non-Atomic State Transition

- **Severity**: **Sev-1 (Resource-Safety / Concurrency Soundness in `std.task`)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `05d36995`. Originally: `Open` on `luna-s1-wave18` (`dev@ba924ba9`)
- **Affected Subsystem**:
  - `library/std/runtime/task.fl:361-371` (`Future.complete_with`)
  - `library/std/runtime/task.fl:373-411` (`Future.cancel`, `Future.try_take`)

## Authoritative `docs/` Citations

- `docs/resource-management/drop-elaboration.md` & `docs/concurrency/async.md`: A `Future` transitions monotonically from `pending` (`0`) to either `completed` (`1`) or `cancelled` (`2`), then `taken` (`3`). Writing a second outcome into an already-completed `Future` must never overwrite a live `MaybeUninit<!TaskErr T>` without dropping the overwritten value, nor resurrect a cancelled `Future`.

## Root Cause Analysis

In `library/std/runtime/task.fl:361-371`:

```flurry
pub fn complete_with(*self, outcome: !TaskErr T) {
    let addr = self.state_addr.*;
    if addr == 0 {
        return;
    }
    let box_ptr = unsafe { builtin.mem.raw_ptr(FutureBox<T>, addr) }
    unsafe {
        let _ = box_ptr.result.write(outcome);
    }
    box_ptr.state_tag.store(1, AtomicOrdering.release);
}
```

`complete_with(*self, outcome)` takes `*self` and performs an unconditional raw write to `box_ptr.result` followed by an unconditional `state_tag.store(1)` without any atomic state reservation (e.g., CAS `0 -> WRITING` before writing `result`, then `store(1)`):

1. **Silent `Drop` leak on second `complete_with`**: Calling `f.complete_with(r1)` then `f.complete_with(r2)` overwrites `r1` inside `MaybeUninit<!TaskErr T>` without ever running `r1`'s destructor (silently leaking heap buffers, file handles, or locks).
2. **Resurrection of a cancelled `Future`**: Calling `f.cancel()` transitions `state_tag` from `0 -> 2`, yet a subsequent `f.complete_with(ok)` blindly overwrites `state_tag` back to `1`, causing `f.try_take()` to return `ok` instead of `TaskErr.Cancelled`.
3. **Unsafe state-machine design for concurrent producers/consumers**: Writing `box_ptr.result` before atomically claiming exclusive transition from `0` allows concurrent `complete_with` vs `cancel` / `try_take` to race on `box_ptr.result`.

## Minimal Self-Contained Repro

File: `tmp/formals/deep-audit/round-84a05d05/w75_wave15/w75_7b_future_leak_and_resurrect.fl`

```flurry
use std.task.{Future, TaskErr};

struct Track {
    acc: *i64,
    id: i64,
}
impl Drop for Track {
    fn drop(*self) {
        self.acc.*.* = self.acc.*.* + self.id.*;
    }
}

fn main() -> i32 {
    var dropped: i64 = 0i64;
    do {
        var f = Future<Track>.new_pending();
        let r1: !TaskErr Track = Track { acc: dropped.ref, id: 10i64 };
        let r2: !TaskErr Track = Track { acc: dropped.ref, id: 20i64 };
        f.complete_with(r1);
        f.complete_with(r2);
    };
    var f2 = Future<i64>.new_pending();
    f2.cancel();
    let ok: !TaskErr i64 = 55i64;
    f2.complete_with(ok);
    let taken? = f2.try_take() else { return 99i32; };
    let got = taken! {
        _ => -1i64,
    };
    if dropped == 20i64 and got == 55i64 { 7i32 } else { 1i32 }
}
```

## Expected vs Actual Output

Command executed with `tmp/formals/deep-audit/luna-s1-wave18 --sysroot tmp/formals/deep-audit/library-s1-wave18 --cache-dir tmp/formals/deep-audit/cache-s1-wave18`:

- Expected: `dropped == 30` (both `Track(10)` and `Track(20)` dropped) and `got == -1` (`TaskErr.Cancelled`), returning `1`.
- Actual: **`CHECK=0`**, **`O0=7`**, **`O2=7`** (`dropped == 20` — `Track(10)` silently leaked — and `got == 55` — cancelled `Future` resurrected!).

## Recommended Fix

Introduce an intermediate `WRITING = 4` state in `FutureBox.state_tag`: in `complete_with`, first execute `state_tag.compare_exchange(0, 4, AtomicOrdering.acq_rel, AtomicOrdering.acquire)`. Only if the CAS succeeds from `0` (`pending`), write `box_ptr.result.write(outcome)` and publish `state_tag.store(1, AtomicOrdering.release)`; otherwise drop `outcome` cleanly (and return `bool` or leave `state_tag` untouched). Update `state()` / `is_ready()` / `cancel()` / `drop()` so `WRITING` (`4`) is treated as in-progress pending.
