# Proposal 0006: Silver GUI Flexible Async Control Chains (Interruptible Animations, Gesture Handoff, and Zero-Boilerplate Interactions)

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/proposal/0006-silver-interruptible-async-control-chains.md)

- **Status**: Implemented (Core Control Chains, Retained Diff Patch, Instanced SDF Batcher, and 10K Pooled Widgets Verified)
- **Date**: 2026-12-13
- **Related Proposals**:
  - [Proposal 0004: Zero-TLS Effect ABI, OSDCU Out-of-Stack Cold Unwinding, and Bounded Stack Reflection](0004-zero-tls-effect-abi-and-osdc-unwinding.md)
  - [Proposal 0005: Nessa-Aligned Non-Preemptive Async Effect Control Chains and 1M Concurrency Architecture](0005-cooperative-async-control-chain-and-1m-concurrency.md)
- **Related Design Drafts**: `337af202:tmp/silver-design/{00-overview,01-stack-instance-and-event-loop,02-dsl-and-reactivity-bridge,03-async-and-scheduling}.md`

---

## 1. Core Positioning: Elevating GUI Interaction into First-Class Composable, Interruptible Control Chains

Declarative UI architectures (such as React, Flutter, SwiftUI, and GPUI) typically separate continuous user interaction, animation scheduling, and asynchronous data fetching across distinct callback and state layers. When an interface requires continuous gestures and mid-flight interruption semantics, developers commonly encounter three recurring sources of complexity:

- **Manual finite-state-machine decomposition**: Multi-phase interactions must be flattened into explicit state enums such as `enum GestureState { idle, pressing, dragging, flinging, cancelling }`, scattering transient local state (`origin`, `velocity`, timestamps) into persistent fields across callbacks.
- **Explicit animation-controller lifecycle plumbing**: Running physics or spring animations requires holding `AnimationController` or `Ticker` handles, manually calling `controller.stop()` upon interruption, capturing instantaneous velocity by hand, and manually calling `dispose()` to avoid leaking VSync subscriptions.
- **Pervasive cancellation boilerplate**: Mixing asynchronous network requests with interactive UI flows (debounced search, confirmation dialogs, hover/drag previews) requires threading `CancellationToken`, `AbortController`, or `mounted` flags through every callback; missing a single check lets stale responses overwrite fresh UI state or invoke callbacks against unmounted widgets.

Silver GUI's core architectural insight is to unify **widget stack instances (`pull_event`), the frame clock (`next_vsync`), asynchronous effects (`async effect`), and structured racing cancellation (`await_first` + OSDCU)** into a single linear, zero-boilerplate control chain.

Under this model:

- **An animation is an ordinary `while` loop running inside an async child task**;
- **Interrupting an in-flight animation is simply winning an `await_first` race or exiting a lexical scope**—OSDCU cancels the losing animation task in ~10 ns, deterministically executes its `Drop` guard to unregister its VSync subscription, and leaves the shared position and instantaneous velocity intact for immediate handoff to the next animation phase;
- **The widget tree, animation tree, and in-flight network request tree share one unified structured Task tree**. Unmounting a parent panel automatically cascades cancellation to every active animation and pending request underneath it, while `bounded_stack_bytes` + OSDCU keep every mounted widget stack inside a **`256 B–512 B` `BoundedStackPool`**.

---

## 2. Unified GUI Control-Chain Primitives

Silver GUI brings input event delivery, VSync frame ticks, and background asynchronous work into the exact same `async effect` and cooperative racing protocol used by `async_rt` and `uring_rt`:

```flurry
-- Frame clock and widget event effects (each suspends on the widget's own bounded stack
-- using a 0-heap-allocation stack-resident WaitNode)
pub effect enum SilverLoopOps {
    async next_vsync() -> FrameTick,      -- Wait for the next VSync tick (carries dt_secs & predicted present time)
    async next_event() -> WidgetEvent,    -- Wait for the next interaction event routed to this widget
}

-- Animation channel: an ordinary async effect advancing physics state in a child task
pub async effect run_spring(
    target: f32,
    stiffness: f32,
    damping: f32,
);
```

> **Zero function coloring and hot-swappable clocks**: Widget functions do not adopt a separate colored `async fn` syntax; they simply list required effects (such as `#SilverLoopOps`, `#theme_ctx`, `#locale_ctx`) in their effect row. In unit tests, the caller attaches a deterministic virtual frame clock to step frame-by-frame and assert exact animation coordinates at any millisecond and interruption instant; in desktop execution, the same widget code runs against the compositor's real VSync cadence.

### 2.1 Zero-Heap `VsyncHub` Broadcast and Deterministic Virtual-Clock Testing

Because `SilverLoopOps` is an ordinary effect enum, the runtime driver separates *event/tick routing* from *widget control logic*:

- **Idle-zero VSync broadcast (`VsyncHub`)**: Active animations suspend on `SilverLoopOps.next_vsync()#.await`, placing a stack-resident `SyncWaitNode` onto `VsyncHub`'s intrusive waitlist. When all animations settle or are cancelled, `vsync_waiter_count()` drops to `0` and the compositor stops waking the UI loop completely.
- **Deterministic frame-stepping tests**: Replacing the live compositor driver with a virtual-clock `SilverLoopDriver` lets tests inject synthetic `FrameTick { dt_secs: 0.016f32, ... }` frames and `WidgetEvent.click` interrupts at exact frame boundaries—verifying velocity continuity and `ActiveAnimGuard` cleanup without flaky sleeps or OS timers:

```flurry
-- Deterministic test harness stepping a spring animation frame by frame
test interrupt_spring_mid_flight {
    var spring = SpringTrack { pos: 0.0f32, vel: 0.0f32 };
    var active_anims = 0u32;
    -- Mount widget coroutine onto a deterministic virtual-clock SilverLoopDriver:
    -- 1. Inject WidgetEvent.click -> spring begins moving toward 1.0 (active_anims == 1)
    -- 2. Advance 8 virtual frames (dt = 16ms) -> assert 0.2 < spring.pos < 0.8 and spring.vel > 0.0
    -- 3. Inject second WidgetEvent.click mid-flight -> OSDCU cancels old run_spring immediately,
    --    runs ActiveAnimGuard.drop on S0, and starts reverse spring carrying exact (pos, vel)
    -- 4. Advance until convergence -> assert spring.pos == 0.0, active_anims == 0, vsync_waiters == 0
}
```

---

## 3. Four Signature Flexible Control-Chain Paradigms

### Paradigm 1: Mid-Flight Interruptible Spring Animation with Seamless Velocity Handoff

Suppose a card is sliding toward its expanded state (at 40% progress with positive rightward velocity) when the user clicks again to collapse it—or grabs it mid-flight. The entire interaction requires **no `AnimationController`, no `enum Phase`, and no manual `cancel_flag`**:

```flurry
struct SpringTrack {
    pos: f32,
    vel: f32,
}

{-
    RAII guard: whether the animation converges naturally, is interrupted by a new click,
    or is cancelled when the parent widget unmounts, OSDCU deterministically decrements
    the active VSync animation counter on exit.
-}
struct ActiveAnimGuard {
    active_counter: *u32,
}

impl Drop for ActiveAnimGuard {
    fn drop(*self) {
        self.active_counter.*.* -= 1u32;
    }
}

fn interruptible_card(
    spring: *SpringTrack,
    active_anims: *u32,
) -> #[SilverLoopOps, render_dirty] void
{
    var expanded = false;
    while true {
        -- Idle standby: wait for the next click or unmount event (0 VSync wakeups)
        let ev = SilverLoopOps.next_event()#.await;
        ev match {
            .click => {
                expanded = not expanded;
            },
            .unmount => return,
            _ => continue,
        }

        -- Inner animation scope: race the spring child task against the next user event
        while true {
            let target = if expanded { 1.0f32 } else { 0.0f32 };
            let outcome = (do {
                let anim = run_spring(target, 260.0f32, 24.0f32)#;
                let next_ev = SilverLoopOps.next_event()#;
                -- Whichever finishes first wins. If the user clicks mid-flight,
                -- the anim child task is cascade-cancelled immediately,
                -- ActiveAnimGuard.drop runs deterministically on S0, and
                -- spring.pos / spring.vel preserve their exact interruption-instant values.
                await_first(anim, next_ev)#
            }# {
                async run_spring(goal, k, c) => {
                    active_anims.* += 1u32;
                    let _guard = ActiveAnimGuard { active_counter: active_anims };
                    while true {
                        let tick = SilverLoopOps.next_vsync()#.await;
                        let force = (goal - spring.pos.*) * k - spring.vel.* * c;
                        spring.vel.* += force * tick.dt_secs;
                        spring.pos.* += spring.vel.* * tick.dt_secs;
                        render_dirty()#;
                        if f32_abs(goal - spring.pos.*) < 0.001f32
                            and f32_abs(spring.vel.*) < 0.001f32
                        {
                            spring.pos.* = goal;
                            spring.vel.* = 0.0f32;
                            render_dirty()#;
                            return;
                        }
                    }
                },
            });

            outcome match {
                .left(_) => break, -- Converged naturally; return to outer idle standby (0 VSync wakeups)
                .right(interrupt_ev) => {
                    interrupt_ev match {
                        .click => {
                            -- Interrupted mid-air: immediately reverse direction carrying (pos, vel)
                            expanded = not expanded;
                        },
                        .unmount => return,
                        _ => {},
                    }
                },
            }
        }
    }
}
```

#### Why This Control Chain Works Cleanly

1. **Zero CPU and zero frame callbacks while idle**: Once the spring settles and exits the inner loop, the widget suspends exclusively on `next_event()` and holds zero VSync subscriptions (`vsync_waiter_count() == 0`).
2. **Instantaneous, jump-free mid-flight interruption**: In the same microsecond a new click arrives, `await_first` cancels the `run_spring` child task suspended on `next_vsync()` via OSDCU, executes `ActiveAnimGuard.drop` on `S0`, preserves the exact `(pos, vel)` state in `spring`, and immediately launches the reversed spring from that velocity.
3. **Lock-free and memory-safe**: Both the widget stack and its spring child task execute cooperatively on the UI thread, and Flurry's static resource/reachability analysis verifies that shared pointers never dangle past the owning scope.

### Paradigm 2: Multi-Phase Gesture Orchestration (Long-Press -> Live Drag -> Mid-Air Catch During Rebound)

Multi-stage gestures read as ordinary sequential control flow rather than fragmented state-machine transitions:

- **Long-press detection in one race**: `await_first(next_event(), sleep_ms(300))` determines whether the pointer stays down for 300 ms; moving out or lifting early cancels the timer automatically.
- **Stack-local drag state**: Entering the drag loop keeps `origin` and `last_vel` directly in stack locals instead of heap-allocated controller fields.
- **Mid-air catch during spring rebound**: Upon pointer release, the widget starts a rebound spring animation raced against `pointer_down`. If the user grabs the card back mid-flight, the race cancels the rebound immediately and jumps straight back into the drag loop—using ordinary structured loops:

```flurry
fn multi_phase_gesture_card(
    spring: *SpringTrack,
    active_anims: *u32,
) -> #[SilverLoopOps, TimerOps, render_dirty] void
{
    while true {
        -- Phase 1: wait for initial pointer down
        let start_ev = SilverLoopOps.next_event()#.await;
        var origin = 0.0f32;
        start_ev match {
            .pointer_down(x) => { origin = x; },
            .unmount => return,
            _ => continue,
        }

        -- Phase 2: 300ms long-press qualification in a single race
        let hold_check = (do {
            let ev_fut = SilverLoopOps.next_event()#;
            let timer_fut = TimerOps.sleep_ms(300u64)#;
            await_first(ev_fut, timer_fut)#
        });
        hold_check match {
            .left(early_ev) => {
                -- Pointer lifted or moved out before 300ms; timer was auto-cancelled
                early_ev match {
                    .unmount => return,
                    _ => continue,
                }
            },
            .right(_) => {}, -- 300ms threshold reached; enter live drag
        }

        -- Phase 3 & 4: live drag loop with mid-air catch during spring rebound
        var dragging = true;
        while dragging {
            var last_vel = 0.0f32;
            while true {
                let drag_ev = SilverLoopOps.next_event()#.await;
                drag_ev match {
                    .pointer_move(x, dt) => {
                        let next_pos = x - origin;
                        if dt > 0.0f32 {
                            last_vel = (next_pos - spring.pos.*) / dt;
                        }
                        spring.pos.* = next_pos;
                        spring.vel.* = last_vel;
                        render_dirty()#;
                    },
                    .pointer_up => break,
                    .unmount => return,
                    _ => {},
                }
            }

            -- Release: launch rebound spring toward 0.0 and race against a mid-air re-grab
            let rebound = (do {
                let anim = run_spring(0.0f32, 240.0f32, 22.0f32)#;
                let ev_fut = SilverLoopOps.next_event()#;
                await_first(anim, ev_fut)#
            }# {
                async run_spring(goal, k, c) => {
                    active_anims.* += 1u32;
                    let _guard = ActiveAnimGuard { active_counter: active_anims };
                    while true {
                        let tick = SilverLoopOps.next_vsync()#.await;
                        let force = (goal - spring.pos.*) * k - spring.vel.* * c;
                        spring.vel.* += force * tick.dt_secs;
                        spring.pos.* += spring.vel.* * tick.dt_secs;
                        render_dirty()#;
                        if f32_abs(goal - spring.pos.*) < 0.001f32
                            and f32_abs(spring.vel.*) < 0.001f32
                        {
                            spring.pos.* = goal;
                            spring.vel.* = 0.0f32;
                            render_dirty()#;
                            return;
                        }
                    }
                },
            });

            rebound match {
                .left(_) => { dragging = false; }, -- Settled at rest; return to idle
                .right(catch_ev) => {
                    catch_ev match {
                        .pointer_down(x) => {
                            -- Caught mid-air: rebound was cancelled on S0; resume dragging seamlessly
                            origin = x - spring.pos.*;
                        },
                        .unmount => return,
                        _ => { dragging = false; },
                    }
                },
            }
        }
    }
}
```

### Paradigm 3: Debounced Async Search + Automatic Stale-Request Invalidation + Synchronized Shimmer Cancellation

Every keystroke enters a fresh lexical search scope:

1. Wait `sleep_ms(150)` to debounce rapid typing.
2. Concurrently spawn `fetch_results(query)#` and `run_shimmer_animation()#`.
3. The moment a newer keystroke arrives, the outer race exits the previous search scope and **cascade-cancels in one atomic sweep**:
   - the 150 ms debounce timer (if still pending);
   - any in-flight HTTP request (emitting `IORING_OP_ASYNC_CANCEL` down to `uring_rt`);
   - the loading shimmer animation (removing its VSync waiter via `Drop`).
4. **Stale-response races are structurally impossible**: Because `await_first` waits for all cancelled losers to complete cleanup before starting the next scope, an old query response can never overwrite results from a newer query, and no animation timer can ever leak.

```flurry
fn debounced_search_controller(
    view: *SearchViewState,
) -> #[SilverLoopOps, TimerOps, SearchNetOps, render_dirty] void
{
    var pending_query: ?str = null;
    while true {
        -- If no pending query, wait idly for the next keystroke
        if pending_query is null do {
            let ev = SilverLoopOps.next_event()#.await;
            ev match {
                .text_changed(q) => { pending_query = q; },
                .unmount => return,
                _ => continue,
            }
        }

        if pending_query is q? do {
            pending_query = null;
            -- Race the entire debounce + network + shimmer scope against the next keystroke
            let step = (do {
                let work = run_search_cycle(q, view)#;
                let next_ev = SilverLoopOps.next_event()#;
                await_first(work, next_ev)#
            }# {
                async run_search_cycle(query, target_view) => {
                    TimerOps.sleep_ms(150u64)#.await;
                    let req = SearchNetOps.fetch_results(query)#;
                    let shimmer = run_shimmer_animation(target_view)#;
                    -- Wait for fetch_results; exiting this scope auto-cancels shimmer cleanly
                    let results = req.await;
                    target_view.results.* = results;
                    render_dirty()#;
                },
            });

            step match {
                .left(_) => {}, -- Search completed; return to idle standby
                .right(interrupt_ev) => {
                    -- Old debounce timer, HTTP request (IORING_OP_ASYNC_CANCEL), and shimmer
                    -- have already finished OSDCU cleanup before this arm runs.
                    interrupt_ev match {
                        .text_changed(newer_q) => { pending_query = newer_q; },
                        .unmount => return,
                        _ => {},
                    }
                },
            }
        }
    }
}
```

### Paradigm 4: Nested Widget Unmounting and Asynchronous Cleanup (`UnwindingCancel`)

When a modal dialog or browser-style tab closes and its `StackInstance` is dropped:

- OSDCU cascades cancellation across the entire child widget subtree, all active spring/shimmer animations, and all in-flight background downloads;
- Every frame's `Drop` handler—such as flushing unsaved drafts, releasing GPU texture slots, or closing network subscriptions—executes in strict LIFO order on the spacious driver stack `S0` (under the `UNWINDING_CANCEL` shield so async cleanup cannot be aborted prematurely), after which every 256B–512B stack slot returns cleanly to `BoundedStackPool`.

```flurry
struct PanelResourceGuard {
    gpu_slot_id: u32,
    released_count: *u32,
}

impl Drop for PanelResourceGuard {
    fn drop(*self) {
        -- Runs on spacious S0 under UNWINDING_CANCEL shield in strict LIFO order
        -- even when the parent modal unmounts mid-animation or mid-download.
        release_gpu_texture_slot(self.gpu_slot_id.*);
        self.released_count.*.* += 1u32;
    }
}
```

### Paradigm Summary

| Interaction Pattern | Core Primitives Used | Automatic Guarantee |
|---|---|---|
| **Interruptible spring** | `await_first(run_spring(...)#, next_event()#)` + `ActiveAnimGuard` | 0 VSync waiters at rest; exact `(pos, vel)` handoff on interruption |
| **Multi-phase gesture** | `await_first(next_event()#, sleep_ms(300)#)` + drag loop + rebound race | Linear readable control flow; mid-air re-grab with zero state-enum sprawl |
| **Debounced search** | `sleep_ms(150)` + concurrent `fetch_results` & `run_shimmer_animation` | Cascading cancellation down to `IORING_OP_ASYNC_CANCEL`; zero stale overwrites |
| **Nested unmount** | Dropping `StackInstance` -> OSDCU `cancel_subtree` + `UnwindingCancel` | LIFO `Drop` on `S0` before returning 256B–512B slots; zero leaked children |

---

## 4. Silver Package Upgrades and Flagship Interactive GUI Demo Plan

### 4.1 Upgrades Across Existing Silver Packages

1. **`packages/silver_gui`**:
   - Unified Layer 1 `pull_event` with Proposal 0005's `async_rt` scheduler, exposing `SilverLoopOps` (`next_event` / `next_vsync`) alongside turnkey `await_first`, `interruptible_spring`, and `debounced_task` control-chain primitives.
   - Upgraded `app.fl` from per-frame cloning and rebuilding via `MountedNodeMeta` to **retained `LayoutScene` differential patching** (`DirtyMask` marking exact dirty subtrees, yielding 0 layout work and 0 redraws on static clean frames).
   - Connected `StackInstance` to `BoundedStackPool<512>` via Proposal 0004's `bounded_stack_bytes` reflection and Zero-TLS `.use(pool)`.
2. **`packages/silver_draw` & `packages/silver_desktop`**:
   - Upgraded `DualRenderBackend` from CPU `RasterCanvas` + `SDL_UpdateTexture` toward a **Vulkan 1.3 Dynamic Rendering single-pass Instanced Analytic-SDF pipeline** (retaining `silver_raster` as a GPU-free golden-frame pixel reference), targeting steady 120–240 FPS (< 1 ms frame time) under rapid mid-flight animation interruptions.

### 4.2 Silver Flagship Interactive Demo

A **"High-Density Interruptible Interaction Panel + Live Concurrent Control-Tree Visualizer"** desktop showcase:

- Displays multiple physics spring cards that can be interrupted and re-grabbed mid-air at any instant, a debounced live search bar with cancellable shimmer loading, and **10,000+ concurrently mounted widget coroutine instances**;
- Renders `task_tree_snapshot` and live stack-pool telemetry in a side panel, demonstrating real-time nanosecond-scale cancellation on click interruption, seamless velocity handoff, exact zeroing of `ActiveAnimGuard` counters, and a few-megabyte total stack footprint across 10,000 live widgets.

### 4.3 Retained `LayoutScene` Differential Patch Matrix

To keep 120–240 FPS animations strictly below a 1 ms frame budget even with 10,000 mounted widgets, `SilverApp` gates every frame stage through `DirtyMask`:

| Frame Change Category | DSL Construction | Layout Recomputation | GPU / SDF Redraw | Patch Strategy |
|---|---|---|---|---|
| **Static clean frame** | **0** | **0** | **0** | `render_if_dirty` returns immediately |
| **Pure visual / spring animation tick** | **0** | **0** | Instanced SDF batch update | Bakes Track-1 spring offsets directly into 144B `SdfInstance` POD records |
| **Text or style property update** | Targeted subtree | Local subtree only | Dirty-rect culled SDF pass | In-place patch onto retained `LayoutScene` nodes (topology preserved) |
| **Structural topology change (mount / unmount)** | Updated subtree | Affected layout subtree | Dirty-rect SDF pass | Automatic fallback to subtree rebuild + OSDCU unmount cascade for removed `StackInstance`s |

---

## 5. Implementation and Verification Record

1. **Unified Async Control-Chain Primitives and All Four Paradigms (`packages/silver_gui/src/control_chain.fl` + `runtime.fl`)**:
   - Implemented `FrameTick`, `SilverLoopOps` (`async next_vsync` / `async next_event`), `render_dirty`, `run_spring` / `run_spring_2d`, `SpringState` / `SpringState2D`, `ActiveAnimGuard` (OSDCU-safe reference counter guard), zero-heap stack-resident `SyncWaitNode` broadcast `VsyncHub` (`vsync_waiter_count() == 0` at rest, zero idle wakeups), and `SilverLoopDriver`.
   - Implemented and verified all four signature control chains:
     - `interruptible_spring_card` (mid-flight click interruption + seamless velocity handoff);
     - `multi_phase_gesture_card` (300 ms long-press qualification -> live drag -> mid-air rebound re-grab);
     - `debounced_search_controller` (150 ms debounce + cascading cancellation of in-flight fetches and shimmer animations + structural elimination of stale-response overwrites);
     - `nested_panel_controller` (nested widget unmount with OSDCU LIFO cascading cleanup).
   - Connected `StackInstance.spawn_on_pool<P>` via Zero-TLS `.use(pool)` to `BoundedStackPool<slot_bytes>`, verifying end-to-end **10,000 simultaneously mounted `StackInstance` widget coroutines** coexisting with live animation control chains and reclaiming every slot with zero leaks (`active_slots() == 0`).
2. **General Compiler and Runtime Capabilities Landed**:
   - Implemented the **O(1) immutable ancestor Handler snapshot** (`ExecCtx.ancestor_ev` + `flurry_ev_capture_slice` / `flurry_ev_swap_ancestor` / `flurry_ev_lookup`) across `compiler/luna/src/host/fcu_continuations.rs`, `fcu_iir`, `builtin`, and `packages/async_rt/src/runtime.fl`, allowing multiple isolated `SilverLoopDriver` instances and their nested `async` child tasks on the same `LocalRuntime` to inherit outer handlers with zero TLS.
   - Fixed `elaborate_as_async_thunk` in `fcu_elab` to preserve enclosing function effect rows and `OwnedExprKind::SelfValue` closure captures; fixed `effect_handler_min_scope_depth` reset on `ExprView::Closure` in `fcu_verify`; upgraded `async_rt`'s intrusive ready queue to a doubly linked list (`ready_unlink`) for O(1) removal when cancelling tasks already in the ready state.
3. **Retained `LayoutScene` Differential Patching (`packages/silver_gui/src/app.fl`)**:
   - Upgraded `SilverApp` to topology-matching in-place differential patching + `DirtyMask`-gated `render_if_dirty`: static clean frames perform 0 DSL construction, 0 layout, and 0 redraws; visual-only updates (such as progress bars or spring ticks) perform 0 layout recomputation; text and style updates patch the retained `LayoutScene` in place; topology changes fall back automatically to full rebuild.
4. **Single-Pass Instanced Analytic-SDF Batching Pipeline (`packages/silver_draw/src/sdf_pipeline.fl` + `backend.fl`)**:
   - Landed the 144-byte (`9 x vec4` std430-aligned) zero-pointer `SdfInstance` POD, reusable `SdfInstanceBatch` (clip-stack intersection, viewport/dirty-rect culling, Track-1 spring offset baking, Vulkan 1.3 `VkBufferCreateInfo` / `VkRenderingInfo` / `VkImageMemoryBarrier2`, and single instanced draw plan `instanced_draw_calls == 1`), while retaining `silver_raster.RasterCanvas` for golden-frame pixel verification.
   - Note: Live physical GPU queue submission (`vkCreateDevice`, SPIR-V shader modules, and Wayland Swapchain presentation) and the interactive desktop window executable remain separate host-graphics integration tasks.
