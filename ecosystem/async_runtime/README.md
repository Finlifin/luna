# `async_runtime` (`lang.flurry.async_runtime`)

Official Tier 2 thin protocol package for pluggable asynchronous execution, OS readiness reactors, timers, and non-blocking I/O in Flurry.

## Package Boundary

Layered strictly above Tier 1 primitives (`builtin.Continuation`, `builtin.Slice`, `std.runtime.StackPool` / `BoundedStackPool`, `std.io.IoErr`, `std.time.{Duration, Instant}`), `async_runtime` defines the common contract shared across heterogeneous Tier 3 schedulers—including Linux `io_uring`, POSIX `epoll`/`kqueue`, embedded single-core loops, and cooperative UI frame schedulers such as Silver.

- **Organization namespace**: `lang.flurry`
- **Tier**: `.tier2_protocol`
- **Tier 1 dependencies**: `builtin`, `std`
- **Tier 2 dependencies**: none
- **No implicit prelude**: imported explicitly via `use async_runtime.{...}`

### Explicitly Excluded (Tier 3 Only)

Per Tier 2 thin-protocol rules (`WL-10` §1.3 & §3.5), this package contains **zero** concrete runtime engines:

- No `io_uring`, `epoll`, `kqueue`, or IOCP event loops
- No work-stealing thread pools or OS thread schedulers
- No timer wheels or heap-backed timer queues
- No concrete socket drivers, TLS, or HTTP state machines
- No `async fn` syntax (Flurry models asynchronous suspension exclusively via `async effect` + `.await`)
- No `MutSlice` type (Flurry uses `builtin.Slice<u8>` for both readable and writable contiguous byte buffers)

## Exported API

- **Errors** (`src/errors.fl`): `AsyncRuntimeErr` (`ExecutorShutdown`, `TaskCancelled`, `TimerElapsed`, `QueueFull`, `SpawnFailed`, `Timeout`, `IoFailed(IoErr)`)
- **Descriptors** (`src/types.fl`): `TaskId`, `RawIoHandle`, `Interest`, `PollState<T>`
- **Traits** (`src/traits.fl`): `WakerHandle`, `Executor`, `TaskSpawner`, `Reactor`, `Timer`, `AsyncReader`, `AsyncWriter`
- **Effects & Thin Helpers** (`src/effects.fl`): `effect enum AsyncSchedulerOps` (`async yield_now`, `async sleep`, `async io_wait`), `read_async`, `write_async`, `flush_async`

## Tier 3 Usage Sketch

```flurry
use async_runtime.{AsyncReader, AsyncRuntimeErr, AsyncSchedulerOps, Executor, Interest, PollState, RawIoHandle, WakerHandle, read_async}
use builtin.{Slice, u8, usize}
use std.time.Duration;

-- Application code depends only on the Tier 2 effect & trait protocol:
fn fetch_chunk(
    reader: *R,
    buf: Slice<u8>,
    fd: RawIoHandle,
    waker: *dyn WakerHandle,
) -> #[AsyncSchedulerOps, AsyncRuntimeOps] !AsyncRuntimeErr usize where R :- AsyncReader {
    let wait_tick = AsyncSchedulerOps.yield_now()#;
    wait_tick.await;
    let delay = AsyncSchedulerOps.sleep(Duration.from_millis(5))#;
    delay.await!;
    read_async(reader, buf, fd, waker)
}

-- A Tier 3 runtime (e.g. `io_uring_rt` or `silver`) implements `Executor` /
-- `Reactor` / `Timer` and installs a handler for `#AsyncSchedulerOps` via `.use(rt)`.
```
