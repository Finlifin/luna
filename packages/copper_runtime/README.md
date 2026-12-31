# Copper runtime

`copper_runtime` adapts Silver's stackful widgets, scheduler and reactive
state to terminal events. It depends on Flurry `std` and `copper_input`.
The host owns the terminal, the monotonic clock and the poll loop.

## One controller

For a synchronous stream of input, use `drag.dispatch(pool.ref, event)`
as in [Copper's application loop](../copper_tui/src/application.fl).
The gesture state retains capture across events. A tail resumption
finishes each event and returns its stack slot before the next event.

[The pooled drag test](src/tests.fl) uses the same gesture logic in a
mounted widget. Allocate a bounded stack pool and the shared gesture
state before mounting the controller. Keep both at stable addresses for
its lifetime.

```flurry
use copper_input.{Event, Key}
use copper_runtime.{Gesture, StackInstance, WidgetEvent, WidgetId, gesture_controller}
use std.prelude.*;
use std.runtime.BoundedStackPool;

fn example() {
    var pool = unsafe { BoundedStackPool<65536usize>.new(2usize) }! {
        _ => builtin.control.runtime_abort(),
    }
    var drag = Gesture.new();
    let state = drag.ref;
    var inst = StackInstance.spawn_on_pool<BoundedStackPool<65536usize>>(
        WidgetId.from_index(0usize), pool.ref, || gesture_controller(state)#,
    );
    assert(inst.send(WidgetEvent.input(Event { key: Key.click, button: 1usize, x: 2usize })));
    assert(drag.active and drag.pressed);
    inst.unmount();
    assert(pool.active_slots() == 0usize);
}
```

Each send resumes one typed continuation and returns at the next suspension
or completion. Repeated non-tail suspensions retain caller stacks until
completion or cancellation. For long event streams use the synchronous
dispatch API above. Read the controller state between sends. Unmount lets an
ordinary `pull_event()#` listener handle shutdown, then cancels any remaining
continuation. Dropping the instance also unmounts it. A controller parked on
`next_frame()#`, `frame_yield()#` or `await_completion()#` receives cancellation
directly so that a shutdown cannot masquerade as a frame, idle turn or result.

## Driving a tree

- Mount stacks on one UI thread. Address each mount by its returned `SlotId`.
  Queued work for an old generation cannot reach a replacement. Unmounting
  a parent releases its descendants first.
- `post` and `drain_input` deliver input in order. A parked listener coalesces
  adjacent drag samples from the same button and adjacent dirty masks.
  `complete`, `invalidate` and `enqueue` feed the parent-first `flush_updates`.
- If `needs_frame()` is true, call `pulse(tick)` and then `drain_input()`.
  Hidden stacks keep their frame request until shown. Use `run_idle(budget_us)`
  when higher priority queues are empty.
- `reconcile` preserves live stacks by unique record key across reordering.
  It rejects duplicates before changing mounts and retires outgoing keys
  before allocating new stacks. For stable indexing, `virtual_list` mounts
  only the half-open interval from `VirtualRange.fit`.

## Time and state

A `State<T>` write marks a signal only when the value changes. Assign slots
0 through 63 and publish the combined `DirtyMask` to a `FrameClock`.
`debounce` replaces the deadline for one slot. Each clock also supports
one interruptible animation with a 16 ms frame interval. Pass monotonic
milliseconds to `timeout_ms(now, maximum)` and `take(now)`. A maximum of
`-1` allows indefinite sleep when no work is pending. Paint once for the
mask returned by `take`. `SpringState.advance` takes elapsed seconds.

## Optional asynchronous controls

The separate [copper_async package](async) adds `async_rt` for controls
that race an owned task against input. A bounded `ControlChain` reports
channel errors on `post`. `interrupt` joins cancellation of the losing
subtree before returning. `debounced` waits for quiet between actions,
while shutdown interrupts immediately. `spring` keeps position and velocity
in caller-owned state and emits `render_dirty` on each step. Delays use
nanoseconds. See [virtual-time tests](async/src/tests.fl).

Run both test targets from the repository root with a stage-1 executable.

```sh
"$STAGE1" test packages/copper_runtime --sysroot library
"$STAGE1" test packages/copper_runtime/async --sysroot library
```

The optional async tests also pass with TPDE at `-O 0` and max-opt at
`-O 1`. Explicit max-opt at `-O 0` triggers SIGSEGV in the current stage-1
async tests, including the independent `async_rt` test
`select_group_await_first_and_loser_drop_convergence`.
