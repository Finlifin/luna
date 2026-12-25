# `stm_kit` (`lang.flurry.packages.stm_kit`)

Tier 3 TL2-inspired optimistic Software Transactional Memory (STM) engine for Flurry, evicted from `std` into `packages/stm_kit`.

## Highlights

- **Runtime-Dependent Allocator Paradigm**: `TVar<T, .A, .allocator>`, `Tx<.A, .allocator>`, `atomically`, and `atomically_bounded` use `DefaultAllocator` by default with zero `AllocErr` noise, while custom allocators (`ArenaAllocator`, `FixedBufferAllocator`) propagate `AllocErr` cleanly via `!DecideAllocErr(allocator)` instead of masking OOM as `StmErr.Conflict` livelocks.
- **Reference-Counted `Clone` on `TVar`**: `TVar` implements `Clone`, `Send`, and `Sync`, sharing the versioned `TVarCell<T>` identity across threads and releasing backing storage when the last handle drops.
- **Deadlock-Free Commit & Opacity**: Read-sets enforce eager TL2 version opacity; write-sets lock cells in strictly ascending address order and wake `retry()` waiters via zero-`libc` `std.hal.futex`.
- **Composable Alternatives**: `or_else` executes nested savepoints, rolling back discarded writes on `StmErr.Retry` while retaining observed read dependencies across branches.
