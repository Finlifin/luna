# Effect ABI and Replaceable Control Backends

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/algebraic-effect-and-delimited-continuation/effect-abi.md)

## Overview

Every algebraic effect request must solve two distinct problems at runtime: *finding* the right handler entry (routing), and *transferring* arguments, control, and results according to that entry's contract (control transfer). Only operations that can capture a remaining computation require storing and restoring continuations.

Flurry's Effect ABI specifies these handoffs precisely so that separately compiled effectful functions, library-provided control backends, stack pools, and asynchronous schedulers interoperate without hidden global state. Stack pools manage execution storage independently—synchronous code using delimited continuations can install a stack pool without pulling in an asynchronous runtime.

## Syntax

```text
algebraic_effect -> async? inline? effect id(parameter*) (-> result)? clauses?
catch_param -> catch parameter
handler_application -> expr.use(expr)
attribute -> ^expr
```

External calling conventions on functions are specified via typed attributes such as `^attrs.abi(.c)`. Control backends and stack pools are supplied through the standard handling protocol (`.use(pool)` or `.use(runtime)`) rather than adding a separate capability section to function signatures.

## Formal Specification

### Linear Resources Across Effect Boundaries

At every effect request or effectful function call, the compiler enforces a strict two-step order:

1. **Argument evaluation and delivery**: Evaluate all call arguments in left-to-right order and deliver them to the callee/request (so passing a linear resource *into* the operation as an argument consumes it cleanly before the boundary is crossed).
2. **Live linear resource check**: Inspect all remaining live bindings in the caller. If any **unconsumed linear resource** (a value that requires explicit domain consumption—such as committing or rolling back a transaction—rather than automatic `Drop`) remains alive across a potentially non-returning effect boundary, the compiler rejects the call.

Automatic unwinding can only execute registered `Drop` actions; it cannot synthesize a user domain decision such as whether to commit or roll back a linear guard.

| Control transfer across boundary | Holding unconsumed linear values | Rationale |
|---|---|---|
| Reading a `^attrs.effects.direct_passing` slot only | **Allowed** | Value was already evaluated and installed before entering the body; reading cannot suspend or abort |
| `direct` effect without a guaranteed-return proof | **Rejected (`E7409`)** | The handler arm may exit early (`return`/`break`/`continue`) or abort the computation |
| `capturing` or `async` effect | **Rejected (`E7409`)** | The suspended continuation may be dropped/abandoned without resuming |
| Unconstrained open effect row | **Rejected (`E7409`)** | The compiler cannot statically prove that every request in the row is guaranteed to return |

Violations report diagnostic **`E7409`**. Process-terminating primitives `runtime_abort()` and `runtime_panic()` have no return path back to callers or handlers and therefore do not create an effect-unwinding obligation for this rule.

Example illustrating why direct passing is allowed while a capturing/direct effect is rejected with `E7409`:

```flurry
^attrs.effects.direct_passing
effect max_retries() -> u32;

effect pause(catch k: builtin.Continuation);

-- Conceptual linear resource requiring explicit consumption (no automatic Drop).
-- Holding an unconsumed linear `tx` across `max_retries()#` is ALLOWED:
--   let limit = max_retries()#;   -- reads pre-installed slot; cannot abort or suspend.
-- Holding an unconsumed linear `tx` across `pause()#` is REJECTED with E7409:
--   pause()#;                     -- handler might abandon `k`, bypassing explicit consumption of `tx`.
```

### ABI Categories

Each effect and error mechanism has its own distinct ABI category and invariants:

| Category | Inputs and delivery | Core invariants |
|---|---|---|
| Error-qualified result (`!E T`) | Ordinary return value carrying success/error tag and payload | Carries no resumption right; composes via error-row embedding |
| Direct handling | Operation arguments `X`, handler environment; returns `Y` | Arm executes in the installation's outer handler context |
| Direct passing (`^attrs.effects.direct_passing`) | Provider runs once at installation; call chain passes installed value | Provider arm is never re-executed on subsequent requests |
| Capturing handling (`catch`) | Operation arguments `X`, handler environment, and single-shot `builtin.Continuation` | Single-shot consumption; preserves deep resumption and abandonment cleanup |
| Asynchronous handling (`async`) | Request spawns child task and returns `Future` | Child task scheduling and `.await` suspension wired via runtime protocol |

Inlining (`inline effect`) may fuse specific handoffs into local control flow, but inlining intent never changes observable semantics. Error results maintain an independent return ABI, and internal abandonment/abort unwinding must never be encoded as an ordinary error variant catchable by user `! { ... }` or `catch` arms.

### Complete Entry-Descriptor Fields by ABI Category

Because Flurry avoids forcing every effect category into one bloated runtime struct, the table below summarizes which logical descriptor fields each category actually materializes:

| Logical field | Error result (`!E T`) | Direct passing | Direct handling | Capturing (`catch`) | Async (`async`) |
|---|---|---|---|---|---|
| Operation identity & occurrence | Not applicable (error tag in row) | Compile-time / slot index | Compile-time evidence / dynamic tag | Compile-time evidence / dynamic tag + prompt ID | Compile-time evidence + scope ID |
| Handler environment pointer | Passed only on error branch if `.use(h)` | Consumed once at install time | Passed per request | Passed on capture; lifetime tracked across escape | Captured per spawned child task (concurrency-checked) |
| Outer routing link | Not applicable | Used only at install time | Switched on arm entry | Refreshed from **resumption site** on every resume | Inherited snapshot at child spawn time |
| Control backend & stack pool | None | None | None (unless arm invokes outer capturing op) | Pool callback triple `{ acquire, release, ctx }` | Encapsulated in `runtime`; origin pool per segment |
| Unwind / abandonment hook | Ordinary scope drops on `!` | Ordinary scope drops on exit | OSDCU `DropNode` if arm can exit non-locally | Hidden abort unwind + `CBarrierNode` trap check | Structured scope cancellation + OSDCU unwind |

### Dynamic Routing vs. Static Evidence Passing

Although static evidence passing is the primary fast path whenever the caller's effect row and handler installations are statically connected, dynamic routing remains part of the ABI specification for open or dynamically dispatched boundaries:

| Property | Static evidence passing | Dynamic routing |
|---|---|---|
| Entry discovery | Passed directly as function parameter / closure env field ($O(1)$) | Searches active handler chain (`ev_head` in `%flurry.ctx`) |
| Identity matching | Matched at elaboration/lowering time by full operation identity + occurrence | Must match identical full operation identity + occurrence layer at runtime (never unqualified name alone) |
| Outer context on arm entry | Bound statically to installation's outer evidence | Switches active chain to installation's outer link so arm requests never self-recurse |
| Missing entry behavior | Rejected statically at compile time | Must obey explicit declared failure/provision contract; never silently masks a statically invalid program |

### Separation of Routing from Control Transfer

1. **Static evidence passing**: *Evidence* records the entry descriptor for a selected operation occurrence. Passing evidence as a parameter allows the concrete handler pointer to be chosen dynamically at runtime without requiring every handler object to be a compile-time constant, while avoiding dynamic chain traversal on every request.
2. **Dynamic routing**: When dynamic routing searches the active handler context, it must enforce the exact same full operation identity, shadowed occurrence order, and outer-environment rules as static evidence—never picking an arbitrary nearest object by unqualified name alone.
3. **No silent degradation to untyped search**: Dynamic dispatch never erases operation signatures. A statically invalid program missing a required handler entry never silently degrades into an unchecked dynamic search; any dynamically routed entry must still satisfy explicit provision and failure contracts.
4. **Backend-neutral routing**: Routing resolves *which* handler entry applies without hardcoding *how* continuations are represented (stack copying, segmented/pooled stacks, state machines, or context-switch primitives). The initial reference backend uses address-stable stackful execution; any alternative backend conforming to the same stackful calling convention can share compiled effectful function bodies and be chosen per installation.

### Control Backends and Storage

The standard library provides pooled stackful control backends, with concrete pool instances supplied via the handling protocol:

- **Control backend responsibilities**: Delimited prompt boundaries, continuation capture, single-shot resumption, frame-free tail resumption, abandonment unwinding, and normal completion.
- **Stack storage policy responsibilities**: Allocation, capacity sizing, address stability, overflow protection, and reclamation.

### Explicit Stack Pool Instances

1. **Standalone synchronous pools (`.use(pool)`)**: Synchronous code using explicit continuation capture selects its stack pool instance explicitly via `.use(pool)`. Functions inside that scope obtain stack storage through the handling protocol without threading an explicit `pool` parameter through every intermediate signature. Different installations may share one pool instance or select distinct instances, provided each satisfies the backend's ABI and access contracts.
2. **Runtime-encapsulated pools (`.use(runtime)`)**: An asynchronous runtime may encapsulate a stack pool internally and supply execution storage via its own handling protocol. Callers install `.use(runtime)` once to obtain both task scheduling and stack storage without manually constructing or passing a pool. The runtime assumes full responsibility for the encapsulated pool's supply and lifetime invariants.
3. **Clean separation of roles**: Stack pools own allocation, retention, and reclamation; runtimes additionally own scheduling, waiting, and wakeups. Combining them inside one object is an ergonomic convenience—synchronous delimited continuations remain usable with `.use(pool)` alone.
4. **Origin-pool provenance per stack segment**: Every stack segment held by a continuation records the pool instance that allocated it. Resuming a continuation inside a different `.use(other_pool)` scope updates outer effect entries and supplies `other_pool` for *newly created* control boundaries, but already-allocated segments always return to their original pool after cleanup completes. If a single capture spans multiple pooled boundaries, each segment independently retains its own origin pool.
5. **Pool lifetime covers all live segments**: A stack pool's lifetime must outlast every unreturned stack segment and associated dependency. When a continuation escapes its installation scope, its pool-storage dependency escapes with it—a pool may never be destroyed while an escaped continuation still owns segments allocated from it.
6. **Re-binding outer evidence across suspension**: Inner handler relationships saved inside a continuation are reinstalled automatically on resumption. Outer evidence is re-supplied from the resumption site; compiled bodies must never cache stale outer handler entries across a suspendable call point. Already-read ordinary local values, pinned object dependencies, and origin-pool tags retain their original identities.

### Multi-Pool Provenance and Escape Verification

When a computation nests installations backed by two different pool instances (`pool_outer` and `pool_inner`), or when a continuation escapes its installation scope and is resumed under a third pool `pool_resume`:

| Event | Stack segment origin pool | Outer effect evidence | Where segment returns on cleanup |
|---|---|---|---|
| Capture on segment `S1` (from `pool_outer`) + `S2` (from `pool_inner`) | `S1 -> pool_outer`, `S2 -> pool_inner` | Saved inner links (`H_inner`) preserved inside `K` | Not returned yet; both pools must stay alive |
| Resume `K` inside `.use(pool_resume)` | Unchanged for `S1` and `S2`; any *newly* created boundary inside resumed code acquires from `pool_resume` | Outer entries refreshed from the `.use(pool_resume)` resumption site | `S1 -> pool_outer`, `S2 -> pool_inner`, newly acquired `S3 -> pool_resume` |
| Abandon `K` (drop without resuming) | Unchanged for `S1` and `S2` | Hidden abort unwind runs `Drop` chains on `S0` | `S1 -> pool_outer`, `S2 -> pool_inner` after all destructors finish |

### Cross-Language (FFI) Boundaries

- **Empty effect row on C ABI exports**: Any function exported with `^attrs.abi(.c)` must have an empty effect row. To expose effectful Flurry logic to C callers, write a Flurry wrapper function that installs all required handlers internally and returns a plain C-ABI-compatible result. Target pipelines perform additional target-specific ABI validation beyond checking for an empty effect row.
- **C frames inside captured segments**: If a suspended continuation segment crosses foreign C stack frames:
  - Capturing and later **resuming** through those C frames is permitted because the foreign frames unwind normally once execution resumes and returns.
  - **Abandoning** across C frames is **forbidden**, because the Flurry unwinder cannot know what external locks, allocations, or invariants foreign C frames hold.
  - Whenever static analysis cannot prove that abandonment will never cross a C frame, the compiler preserves a runtime `CBarrierNode` check that triggers a deterministic trap if abandonment actually reaches the C-frame barrier.

### Rejected Cross-Language & ABI Cases

```flurry
effect ask_seed() -> u32;

-- Rejected 1: C ABI export cannot expose a non-empty effect row to C callers.
^attrs.abi(.c)
pub fn bad_c_export() -> #[ask_seed] u32 {
    ask_seed()#
}

-- Rejected 2: discarding an escaped continuation's origin pool while the continuation
-- can still outlive the pool (caught statically by StackPool.acquire_stack's `&self` reachability).
```

To fix `bad_c_export`, install a handler inside the `^attrs.abi(.c)` wrapper so its exported signature has an empty effect row (`-> u32`), as shown in `exported_limit` below.

## Common Examples

### Three Identical Surface Return Types, Three Distinct ABI Handoffs

```flurry
effect read_number() -> u32;

^attrs.effects.direct_passing
effect installed_number() -> u32;

effect captured_number(catch continuation: builtin.Continuation) -> u32;

fn direct() -> #[read_number] u32 {
    read_number()#
}

fn installed() -> #[installed_number] u32 {
    installed_number()#
}

fn captured() -> #[captured_number] u32 {
    captured_number()#
}
```

All three functions return `u32`, yet their ABI contracts are fundamentally incompatible: `direct` invokes an evidence function on every call, `installed` reads a pre-evaluated install-time slot, and `captured` permits the control backend to suspend and hand out a `builtin.Continuation`. Casting their entries to a single raw function-pointer type would erase required control contracts and is invalid.

### Wrapping Effectful Code Behind a C ABI Boundary

```flurry
effect configured_limit() -> u32;

fn limit_times_two() -> #[configured_limit] u32 {
    let limit = configured_limit()#;
    limit * 2u32
}

^attrs.abi(.c)
pub fn exported_limit() -> u32 {
    limit_times_two()# {
        configured_limit() => 8u32,
    }
}
```

`exported_limit` has an empty effect row and returns `16u32` directly under the C calling convention. All effect handling stays inside the Flurry wrapper, so C callers never pass handler evidence.

### Explicit Pool Switching Across Nested Capturing Boundaries

Two nested computations may explicitly bind different stack pool instances—for instance, a guarded outer pool for general control flow and a specialized pool for a bounded inner pass:

```flurry
effect outer_step(catch k: builtin.Continuation) -> u32;
effect inner_step(catch k: builtin.Continuation) -> u32;

fn inner_work() -> #[outer_step, inner_step] u32 {
    let a = inner_step()#;
    let b = outer_step()#;
    a + b
}

fn outer_work() -> #[outer_step] u32 {
    (inner_work()# {
        inner_step(k) => {
            resume 10u32;
        },
    }).use(pool_inner)
}

test multi_pool_provenance {
    let total = (outer_work()# {
        outer_step(k) => {
            resume 32u32;
        },
    }).use(pool_outer);
    println("{}", total);
}
```

This prints `42`. When `outer_step()#` captures across both `inner_work`'s segment (allocated from `pool_inner`) and `outer_work`'s segment (allocated from `pool_outer`), each segment keeps its own recorded origin pool triple `{ acquire, release, ctx }`. Upon completion—or upon abandonment if the `outer_step` arm dropped `k` instead of calling `resume`—each segment returns exclusively to its own allocator pool.

### Explicit Synchronous Stack Pool Selection

Here `pool` is a pre-constructed stack pool instance implementing the pooled control protocol (pool construction and capacity tuning belong to the chosen pool library):

```flurry
effect pause(catch continuation: builtin.Continuation);

fn work() -> #[pause] u32 {
    pause()#;
    42u32
}

test sync_pool_use {
    let result = (work()# {
        pause(continuation) => {
            resume;
        },
    }).use(pool);

    println("{}", result);
}
```

This prints `42`. `work` runs on a segment acquired from `pool`, the handler arm immediately tail-resumes, and the segment returns to `pool` upon completion—all without installing an async runtime.

### Structural Relationship of Pooled Multi-Prompt Stacks

The diagram below shows the internal relationship between stacked pools and prompt boundaries (conceptual runtime layout, not a public struct API):

```text
Caller stack S0: installs H_outer
    |
Stack slot S1 (origin: pool_outer): body of H_outer, installs H_inner
    |
Stack slot S2 (origin: pool_inner): body of H_inner, performs H_outer request

Capture:  K owns chain S1..S2 and inner handler links (including H_inner)
Handle:   Execute H_outer's arm outside the S1 prompt boundary
Resume:   Connect current caller's return destination, reinstall inner links, deliver Y
Complete: Deliver B to current resumer, run cleanups, return S1 -> pool_outer and S2 -> pool_inner
```

`pool_outer` and `pool_inner` may refer to the same pool instance or to two distinct compatible pools. This entire capture/resume cycle requires neither tasks nor an event loop; an async scheduler simply layers scheduling decisions on top of these continuation handles.

```mermaid
flowchart TD
    S0["Host Stack S0 (Installs H_outer, runs OSDCU unwind)"] --> S1["Stack Slot S1 (origin: pool_outer, body of H_outer, installs H_inner)"]
    S1 --> S2["Stack Slot S2 (origin: pool_inner, body of H_inner, requests H_outer)"]
    S2 -->|"Capture up to H_outer"| K["Continuation K (owns S1..S2 + inner links + pool callback triples)"]
    K -->|"Resume(Y)"| S0
    K -->|"Abandon (Drop)"| Unwind["Walk drop_chain_head on S0 -> coldcc thunks -> release S2 & S1 to origin pools"]
```

### Selecting Between `GuardedStackPool` and `BoundedStackPool`

| Pool implementation | Overflow protection | Safe construction condition | Failure mode |
|---|---|---|---|
| `GuardedStackPool` | OS-mapped `PROT_NONE` hardware guard page | Safe whenever OS/allocator supports guard pages | Returns `StackPoolErr.GuardPageSetupFailed` (never silently degrades to unguarded heap) |
| `BoundedStackPool<slot_bytes>` | Static machine-level stack bound check (`machine_stack_bound(comp) <= slot_bytes`) | `unsafe fn` until backend machine-level stack-bound proof lands; `safe` once proof + `.use(pool)` bound check are verified | Rejected at compile time if bound exceeds `slot_bytes` or recursion/indirect calls are unbounded |
| Custom `unsafe impl StackPool` | Implementer-upheld safety invariant | `unsafe impl StackPool` contract | Implementer guarantees exclusivity, alignment, lifetime until release, and overflow safety |

## Key Differences from Rust, Zig, C, and C++

- **Backend ABI compatibility**: Rust, Zig, C, and C++ can implement custom continuation or coroutine backends via library primitives, but ABI compatibility across separately compiled modules must be specified manually per library.
- **Unwinding vs. error return**: C++ exception unwinding and Flurry's hidden abandonment channel both invoke destructors across frames, yet they serve different user-level semantics—C++ exceptions are catchable user control flow, whereas Flurry's hidden abort channel is strictly internal to continuation abandonment and never enters user error matching. Conversely, Rust's `Result` and Zig's error unions correspond to Flurry's independent error-qualified result ABI. See [C++ Exceptions](https://eel.is/c++draft/except) and [Rust Result](https://doc.rust-lang.org/std/result/).

## Runtime Implementation Design Guide

### Entry Descriptors

Logically, an internal entry descriptor distinguishes operation identity, occurrence layer, handler environment, outer routing link, prompt boundary, control backend, and protocol-supplied storage instance (standalone `pool` or encapsulated inside `runtime`), while each stack segment records its origin pool and release callback. Any field unused by a given ABI category is omitted—this logical model does **not** mandate allocating one monolithic struct for every entry:

- **Direct path**: Lowers `perform` to a direct call through the entry descriptor returning `Y`.
- **Capturing path**: The entry stub saves required callee-saved machine state and transfers control outside the prompt boundary to the arm; upon resumption, it returns `Y` to the body as if the call completed normally.
- **Internal abort channel**: The calling convention propagates internal abandonment along exiting frames via dedicated control state or a reserved control channel—never masquerading as an undeclared variant of `Y`.

### Pooled Execution Algorithm

1. **Install prompt**: When installing a capturing boundary, acquire an address-stable stack segment from the protocol-supplied pool, record its origin pool, and initialize completion and cleanup entries. (Direct boundaries maintain only logical handler context and need not acquire a fresh stack.)
2. **Run body**: Execute the handled computation on the acquired stack segment.
3. **Capture**: Locate the target prompt boundary, save machine state, and transfer ownership of the delimited segment chain into a new single-shot continuation handle.
4. **Execute arm and resume**: Run the handler arm outside the boundary; upon resumption, attach the active resumer's return destination and refresh outer supply slots.
5. **Tail vs. non-tail switch**: For tail resumption (`resume`), complete arm-local cleanup before switching directly into the captured stack; for non-tail resumption, preserve a return continuation awaiting `B`.
6. **Normal completion**: Run any `A -> B` completion adapter and deliver `B` to the active resumer.
7. **Abandonment**: Enter the hidden abort path, run frame-by-frame cleanup, check C-frame barriers, and halt cleanly at the prompt boundary.
8. **Segment reclamation**: Once every continuation handle, borrow, and captured environment dependency is finished, return each idle stack segment to its own recorded origin pool, then release storage dependencies.

An escaped continuation must never hold a stale pointer to an installer stack frame that has already returned. Resumption always re-establishes the active return destination, and retained handler environments must have valid live owners.

### State Transitions, Cost Model, and Overflow Protection

- **Exclusive execution**: Each handle transitions strictly across **Held -> Transferred/Running -> Completed** (or **Abandoning -> Cleaned**). Resumption and abandonment contend for the same exclusive ownership token; a backend must never execute the same stack segment concurrently twice.
- **Complexity breakdown**: With known chain endpoints, splicing/unsplicing stack chains takes $O(1)$ pointer operations. Total end-to-end cost still accounts for lookup (dynamic search scales with chain depth), context supply, protocol overhead, resource cleanup (proportional to live destructors), and occasional OS allocation when pools grow.
- **Overflow and exhaustion**: Stack exhaustion or overflow must take the backend's declared failure path and must never silently corrupt adjacent slots. Virtual address reservation, demand-paged physical commit, and batched reclamation are internal storage optimizations rather than fixed page-count guarantees user code may assume.

### `StackPool` Protocol Signature Sketch and Safety Checklist

The conceptual core interface enforced by DR-0018 Option 1 highlights how `&self` reachability and explicit error rows lock down stack lifetime safety without runtime reference counting:

```flurry
enum StackPoolErr {
    Exhausted,
    InvalidAlignment,
    GuardPageSetupFailed,
}

pub unsafe trait StackPool {
    fn acquire_stack(*self, min_bytes: usize) -> &self !StackPoolErr StackSlot;
    unsafe fn release_stack(*self, slot: StackSlot);
}
```

Verification checklist for every `StackPool` implementation and caller:

1. **Trait implementation proof (`unsafe impl StackPool`)**:
   - Each returned `StackSlot` is uniquely owned (never aliased by another active execution).
   - Stack pointer alignment satisfies target ABI requirements (e.g., 16-byte alignment on x86_64/AArch64).
   - Backing storage remains mapped and address-stable until `release_stack` is called.
   - Overflow safety is guaranteed either via OS `PROT_NONE` guard pages (`GuardedStackPool`) or via verified machine-level stack-frame bounds (`BoundedStackPool<slot_bytes>`).
2. **Caller reachability proof (`&self`)**:
   - Because `acquire_stack` returns `&self !StackPoolErr StackSlot`, any continuation owning that `StackSlot` carries a static reachability edge back to `pool`.
   - Returning a continuation outside the lexical lifetime of a stack-local `pool` is rejected at compile time unless `pool` is `'static` or held via shared ownership.
3. **Zero silent guard-page fallback**:
   - If `GuardedStackPool` cannot map real `PROT_NONE` pages on the current target or custom allocator, it must fail explicitly with `StackPoolErr.GuardPageSetupFailed`.

### `StackPool` Safety and Stack-Bound Contracts (DR-0018 Option 1)

To deliver zero extra runtime overhead for explicit `.use(pool)` alongside full memory safety, the stack pool protocol enforces four mandatory contracts:

1. **`pub unsafe trait StackPool`**: `StackPool` is an `unsafe trait` (matching `Allocator` and `Send`/`Sync`). Every implementer must uphold in `unsafe impl StackPool` that each delivered `StackSlot` is exclusively owned, properly aligned, remains valid until returned, and satisfies either hardware overflow protection or the contracted stack bound.
2. **`&self` lifetime reachability**: `acquire_stack(*self, min_bytes: usize) -> &self !StackPoolErr StackSlot` must declare a `&self` reachability dependency so the static verifier prevents any stack slot or escaped continuation created by `.use(pool)` from outliving its origin pool. Escaping beyond the current scope requires a static or shared-ownership pool handle.
3. **`BoundedStackPool<slot_bytes>` stack-bound proof and transitional gate**: Dense heap-slab pools without hardware guard pages may be constructed in `safe` code only when the backend can produce a conservative machine-level stack-frame upper-bound proof (accounting for register spills, ABI save areas, and alignment padding, and ruling out unbounded recursion and unanalyzed indirect calls) and `.use(pool)` verifies `machine_stack_bound(comp) <= slot_bytes`. Until machine-level stack-bound proofs land in the backend, constructors for unguarded `BoundedStackPool` remain `unsafe fn`.
4. **`GuardedStackPool` hard guard-page guarantee**: `GuardedStackPool` must establish genuine OS-mapped `PROT_NONE` hardware guard pages. Whenever the target platform or a custom `Allocator` cannot establish real hardware guard pages, construction must return `StackPoolErr.GuardPageSetupFailed`—never silently falling back to unguarded heap allocation.

## Compiler Implementation Guide

1. **Preserve complete ABI metadata**: Retain operation categories, attributes, and full ABI descriptors across all IR stages; never strip them during type erasure.
2. **Build evidence and verify pool liveness**: Construct evidence from permitted rows and occurrence indices; resolve the control backend and stack pool instance, verifying provision and lifetime reachability. Preserve explicit lookup/failure contracts for dynamic entries.
3. **Prevent stale caching across suspensions**: Spill/save required state at suspendable call sites and never cache outer handler entries that must re-bind on resumption.
4. **Separate exit edges**: Emit distinct control edges for normal completion, explicit lexical non-local exits, and internal abandonment; share cleanup graphs while preserving each edge's target.
5. **Verify tail resumption**: Statically guarantee that `resume` leaves no waiting arm frame behind.
6. **Validate backend calling conventions**: Check calling-convention compatibility across backends; require explicit adaptation or reject mismatches instead of reinterpreting raw machine state.
7. **Retain FFI and target metadata**: Preserve C-frame barrier metadata and target pipeline constraints for machine-level compliance checks.
8. **Verify final codegen invariants**: Confirm result slots, dynamic return destinations, segment origin pools, and environment lifetimes before linking—incomplete lowering must never proceed to link.

### LLVM Host Backend: Zero-TLS Execution Context and OSDCU Unwinding

The LLVM host backend implements **Zero-TLS Parameterized Evidence Passing** together with **OSDCU (Out-of-Stack Drop-Chain Unwinding)** (see [Proposal 0004](../proposal/0004-zero-tls-effect-abi-and-osdc-unwinding.md)):

#### 1. Zero-TLS Invariant

Neither the compiler nor `flurry_cont_rt` emits any effect- or continuation-related ELF TLS globals (`0` `_FL_eff_*`, `0` `__flurry_direct_abort_flag`, `0` `flurry_*` TLS symbols). All four effect categories (`DirectPassing`, `Direct`, `Capturing`, `Async`) travel strictly via function parameters or closure/capture environment structs.

#### 2. Implicit Execution Context (`%flurry.ctx`)

| Function classification | Receives trailing `ptr %ctx`? | Context contents & usage |
|---|---|---|
| Pure leaf or `NO_TRAP_OR_UNWIND` with empty effect row | **No** | Minimal native ABI with zero hidden parameters |
| Functions with `Capturing`/`Async` effects, live `Drop` across abortable call points, or potential Abort | **Yes** | Points to stack/task host's `%flurry.ctx` carrying `drop_chain_head`, `active_cont`, `stack_pool`, atomic `state_flags`, `abort_payload`, and `ev_head` |
| `^attrs.abi(.c)` export wrapper | **Internal local only** | Initializes a local `%flurry.ctx` on its own stack frame; C callers pass no `%ctx` |

#### 3. OSDCU Zero Hot-Path Overhead

- Every Flurry function is marked LLVM `nounwind` with **zero** post-call control-word polling and **zero** inline unwind branches on the normal execution hot path.
- Only functions that statically hold at least one live `Drop` value across a suspendable or abortable call site allocate an intrusive 32-byte `DropNode` and a compact `DropFrame` on their stack frame.
- `DropFrame` stores solely the live `Drop` locals, their liveness flags, and any runtime allocator environment pointers needed for destruction.
- All destruction logic is outlined into `coldcc` thunks placed in `.text.unlikely` so hot instruction caches remain unpolluted.
- Every foreign C ABI call site pushes a `CBarrierNode` onto the drop chain for the duration of the external call.

#### 4. Unified Outer-Stack `S0` Unwinding

- Both abandoning/cancelling a suspended continuation (`flurry_cont_abort`) and `New Abort` (`flurry_abort_enter`) unwind uniformly on the outer host stack `S0` by walking `drop_chain_head` and invoking each frame's cold thunk.
- Intermediate frames without live `Drop` values are skipped completely with **zero** context switches.
- Under `STATE_UNWINDING_CANCEL`, duplicate cancellation signals are masked so asynchronous cleanup routines can finish cleanly.
- Encountering a `CBarrierNode` or re-entering `STATE_UNWINDING_ABORT` during an active abort triggers a deterministic trap.

#### 5. Escaping Origin-Pool Preservation

- `.use(pool)` threads the active stack pool vtable through `%flurry.ctx`.
- Every allocated `%flurry.cont` copies the `{ acquire, release, ctx }` pool callback triple **by value** into the continuation object itself.
- Consequently, even if a continuation escapes the lexical scope of `.use(pool)` (while its pool remains alive per reachability), releasing its stack slot always invokes the exact origin pool's callback triple.

#### 6. C ABI Boundary Status on LLVM Host

- Cross-C wrapper functions initialize a local `%flurry.ctx` on their own stack frame, push a `CBarrierNode` across external C calls, and return standard C ABI results.
- Current LLVM host support covers concrete C functions with empty effect rows and no implicit environment for integer, boolean, floating-point, data pointer, and `void` representations; target-specific aggregate C ABI classification remains pending.

### Verification Checklist for Effect ABI Lowering

Before handing lowered IR or machine objects to the linker, backend verification checks eight invariants across every compilation unit:

| Check | Failure condition caught |
|---|---|
| Zero-TLS audit | Any emission of `_FL_eff_*`, `__flurry_direct_abort_flag`, or `flurry_*` ELF TLS symbols on LLVM host |
| ABI category preservation | Any implicit cast coercing a direct, direct-passing, capturing, or async entry into an undifferentiated function pointer |
| Stale outer-evidence spill check | Any cached outer handler pointer reused across a suspendable call site without refreshing from resumption context |
| Linear boundary check (`E7409`) | Any unconsumed linear binding live across a non-guaranteed-return direct, capturing, async, or open-row effect call |
| Tail-resume frame check | Any capturing `resume` leaving behind a waiting arm frame |
| Origin-pool triple check | Any allocated `%flurry.cont` missing its copied `{ acquire, release, ctx }` release triple |
| C ABI boundary check | Any `^attrs.abi(.c)` export retaining a non-empty effect row or missing `CBarrierNode` wrapping around external calls |
| StackPool safety check | Any `GuardedStackPool` falling back to unguarded allocation instead of returning `StackPoolErr.GuardPageSetupFailed`, or any unguarded `BoundedStackPool` constructor exposed as safe without machine stack-bound proofs |

### OSDCU Unwind Step-by-Step Trace

When a handler drops an unresumed continuation `K` (or a non-local abort exits across active `Drop` frames):

1. **Enter unwinder on host stack `S0`**: `flurry_cont_abort` (or `flurry_abort_enter`) transitions `state_flags` in `%flurry.ctx` to `STATE_UNWINDING_CANCEL` or `STATE_UNWINDING_ABORT` without switching back onto the dying continuation stack.
2. **Walk `drop_chain_head`**: Load the head node pointer from `%flurry.ctx`.
   - If the node is a **`DropNode`**, invoke its `coldcc` thunk in `.text.unlikely` with a pointer to its compact `DropFrame` (which checks per-local liveness flags and runs `Drop.drop` using any recorded runtime allocator environment pointer), then advance to `node.prev`.
   - If the node is a **`CBarrierNode`**, immediately execute a deterministic trap—never unwinding across foreign C frames.
   - Stop cleanly upon reaching the prompt boundary sentinel for `K`.
3. **Reclaim segments to origin pools**: Invoke each segment's copied `{ release, ctx }` callback to return every stack slot in `K` to its exact origin pool.
4. **Restore state flags and continue on `S0`**: Return control to the host caller on `S0` with zero leaked resources and zero TLS mutations.

### OSDCU Drop-Chain Unwinding Diagram

```mermaid
flowchart LR
    Ctx["%flurry.ctx (on host S0)"] -->|"drop_chain_head"| N3["DropNode (Frame 3: live Drop)"]
    N3 -->|"prev (skips Drop-free Frame 2)"| CBar["CBarrierNode (if C FFI active -> trap on unwind)"]
    CBar -->|"prev"| N1["DropNode (Frame 1: live Drop)"]
    N1 -->|"prev"| Prompt["Prompt Boundary (stop unwind)"]
    N3 -.->|"coldcc thunk (.text.unlikely)"| T3["Destroy Frame 3 DropFrame"]
    N1 -.->|"coldcc thunk (.text.unlikely)"| T1["Destroy Frame 1 DropFrame"]
```
