# Proposal 0004: Zero-TLS Effect ABI, OSDCU Out-of-Stack Cold Unwinding, and Bounded Stack Reflection

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/proposal/0004-zero-tls-effect-abi-and-osdc-unwinding.md)

- **Status**: Implemented (Phases A, B, and C all landed and verified; M3+ `-fstack-size-section` post-isel secondary verification remains a follow-up enhancement)
- **Implementation Commits**:
  - Phase A (Zero-TLS Effect and Continuation ABI): `0d2e6c8b`
  - Phase B (OSDCU Out-of-Stack Drop-Chain Unwinding): `d42b5942`
  - Phase C (`bounded_stack_bytes` Reflection, Boundary-Truncated Stack Bounds, and 1M `BoundedStackPool`): `37734efb`
- **Date**: 2026-12-13
- **Related Official Specifications**:
  - [Effect ABI](../algebraic-effect-and-delimited-continuation/effect-abi.md)
  - [Multi-Prompt Delimited Continuations](../algebraic-effect-and-delimited-continuation/multi-prompt-delimited-continuation.md)
  - [Asynchronous Effects and Structured Concurrency](../algebraic-effect-and-delimited-continuation/async-algebraic-effect.md)
- **Related Proposals**:
  - [Proposal 0005: Nessa-Aligned Non-Preemptive Async Effect Control Chains and 1M Concurrency Architecture](0005-cooperative-async-control-chain-and-1m-concurrency.md)
  - [Proposal 0006: Silver GUI Flexible Async Control Chains (Interruptible Animations, Gesture Handoff, and Zero-Boilerplate Interactions)](0006-silver-interruptible-async-control-chains.md)
  - Historical Requirements Source: `337af202:tmp/silver-design/04-compiler-wishlist.md` (`P0-3`, `P1-1`)

---

## 1. Background and Core Objectives

Before this proposal, the FCU backend implemented TLS-free parameterized evidence passing only for **non-capturing synchronous `Direct` and `DirectPassing` effects** (verified by `fcu_continuations_e2e.rs`). As soon as a program used `Capturing` effects, `async effect` (`AsyncRuntimeOps`), or synchronous stack pools via `.use(pool)`, the previous implementation hit four structural bottlenecks that directly blocked **1,000,000 (1M) concurrency** as well as top-tier latency, memory efficiency, and LLVM codegen quality:

1. **Residual heavy TLS dependencies (violating the hard Zero-TLS ABI constraint)**:
   - `compiler/fcu_iir/src/llvm_emit.rs` emitted ELF TLS global variables for `EffectAbi::Capturing` performs (line `4816`), `tls_mirror` inside capturing scopes (lines `3573..3594`, `4805`, `5110`, `5260..5284`), and `__flurry_direct_abort_flag` (lines `3360`, `5356`, `5385`, `7469`).
   - `compiler/luna/src/host/fcu_continuations.rs:608-629` retained **6 TLS globals** inside `flurry_cont_rt`: `flurry_active_cont`, `flurry_c_frame_depth`, `flurry_abort_pending`, `flurry_stack_pool_head`, `flurry_stack_pool_count`, and `flurry_default_task`.
2. **Abort and unwinding mechanisms that degraded LLVM optimization and hot-path throughput**:
   - `compiler/fcu_iir/src/llvm_emit.rs:7481` emitted an external call `call i1 @flurry_cont_is_aborting()` plus an explicit conditional branch after every call inside a capturing body, inhibiting inlining, SROA, LICM, GVN, tail-call optimization, and register allocation.
   - An earlier `{ T, ptr }` control-word return convention consumed return registers and forced `sret` memory copies on ordinary value returns.
   - DWARF / Itanium EH carries structural trade-offs incompatible with 1M-concurrency cancellation: `invoke` edges fragment the CFG, table-driven unwinding costs 2–10 µs per frame (and acquires the `dl_iterate_phdr` global lock, stretching 1M concurrent cancellations into tens of seconds), and cleanup logic cannot suspend inside a landingpad.
3. **256 KiB stacks plus per-stack `mprotect` colliding with the Linux VMA limit**:
   - `compiler/luna/src/host/fcu_continuations.rs:34,1106` allocated `256 KiB` per stack by default together with one `mprotect(PROT_NONE)` guard page (**2 VMAs per live stack**), while TLS cached only 16 stacks.
   - Under Linux's default `vm.max_map_count = 65530`, concurrency fails with `ENOMEM` below **33,000** live stacks—far short of 1,000,000 concurrent tasks.
4. **Disconnected `bounded_stack_bytes` reflection and inaccurate boundary semantics (Silver `P0-3`)**:
   - Frontend `fcu_elab` never lowered `.bounded_stack_bytes'builtin` into `ReflectUnaryOp::BoundedStackBytes`, and `eval_named_builtin_intrinsic` in `comptime_vm/src/vm.rs` lacked the `"bounded_stack_bytes"` dispatch arm.
   - `compiler/fcu_verify/src/memory_effects.rs:3175` and `flow_behavior.rs:1010` unconditionally marked any function performing a `Capturing` or `Async` effect as `StackBoundKind::Unbounded`, causing every coroutine calling `pull_event()#` or `sleep_ns()#` to return `null` from `bounded_stack_bytes`.

This proposal resolves all four issues through **three orthogonal yet tightly synergistic architectural changes**:

1. **100% Zero-TLS Effect and Continuation ABI** (unified parameterized evidence across all four effect classes + implicit `TaskContext*`);
2. **OSDCU (Out-of-Stack Drop-Chain Unwinding)** unifying Safe Cancellation and New Abort on a single flat `nounwind` codegen model;
3. **Boundary-accurate `bounded_stack_bytes` reflection + Zero-TLS `.use(pool)` / `BoundedStackPool` integration**.

---

## 2. Completely Zero-TLS Effect and Continuation ABI

### 2.1 Hard Invariant (CI Symbol Gate)

After compiling native ELF or Mach-O binaries exercising `Direct`, `DirectPassing`, `Capturing`, `Async`, `.use(pool)`, `.use(runtime)`, cancellation, and abort unwinding, all Flurry-emitted object code and `flurry_cont_rt` must satisfy:

- **0 `_FL_eff_*` TLS symbols, 0 `__flurry_direct_abort_flag` TLS symbols, and 0 `flurry_*` TLS symbols**;
- **0 entries** contributed by the Flurry compiler or `flurry_cont_rt` to `.tdata` or `.tbss`;
- **0 `__tls_get_addr` calls or `TPOFF` relocations** introduced by effect handling or continuation runtime machinery.

This invariant is enforced automatically in CI across both `-O0` and `-O3` builds.

#### Automated Binary Symbol Gate Criteria

| Inspection Target | Command / Binary Section | Pass Condition |
|---|---|---|
| Thread-local data sections | `.tdata` and `.tbss` entries from Flurry / `flurry_cont_rt` | **0 entries** |
| Effect evidence globals | ELF / Mach-O symbol table (`_FL_eff_*`) | **0 TLS symbols** |
| Direct abort flags | ELF / Mach-O symbol table (`__flurry_direct_abort_flag`) | **0 TLS symbols** |
| Continuation runtime globals | ELF / Mach-O symbol table (`flurry_*` with `STT_TLS`) | **0 TLS symbols** |
| TLS relocations | Relocation table (`__tls_get_addr`, `R_X86_64_TPOFF*`, `R_AARCH64_TLS*`) | **0 relocations** attributable to effects or continuations |

Running this gate at both `-O0` and `-O3` guarantees that Zero-TLS is a genuine ABI invariant rather than an accidental side effect of LLVM dead-global elimination at high optimization levels.

### 2.2 Unified Evidence Passing Across All Four Effect Classes

Every effect class passes its evidence explicitly through function parameters or closure/body environment frames—never through thread-local storage:

| Effect Class | Passed Evidence (Function Parameter or Closure `env_frame` Field) | Runtime Semantics |
|---|---|---|
| `DirectPassing` | `val_ptr: *Y` (or small values passed directly by value) | Evaluated once at handler installation; zero runtime lookup |
| `Direct` | `(hdl_fn: ptr, hdl_env: ptr)` | Direct indirect call on the current stack; zero stack switching |
| `Capturing` | `(prompt_id_or_boundary: ptr, hdl_fn: ptr, hdl_env: ptr)` (or single `CapEvidence*` pointer) | `perform` passes `ev` directly to `flurry_cont_suspend(ctx, ev, ...)`, eliminating `_FL_eff_*` TLS completely |
| `Async` | Enclosing `AsyncRuntimeOps` evidence + `scope_id` + read-only ancestor snapshot pointer | Spawned child tasks inherit enclosing `DirectPassing`, ancestor `Async`, and non-capturing `Direct` handlers via a zero-copy read-only pointer |

- **Complete removal of `tls_mirror`**: Capturing body thunks (`PendingCapturingBody`) and closures (`PendingClosure`) store captured outer evidence inside their own `env_frame` structs rather than reading or writing any TLS mirror slots.

### 2.3 Implicit `TaskContext*` Replacing All 6 `flurry_cont_rt` TLS Globals

Aligned with [effect-abi.md](../algebraic-effect-and-delimited-continuation/effect-abi.md) and realized with zero TLS, per-task runtime state lives in a single 64-byte cache-line-aligned `TaskContext` structure placed on a top-level boundary stack frame or inside a `TaskSlot`:

```text
-- 64-byte aligned, single cache line (zero false sharing, zero TLS),
-- located on the task/top-level boundary stack or embedded inside TaskSlot.
struct TaskContext {
    drop_chain_head : *DropNode,           -- [0..8]   Active OSDCU drop-chain head (boundary_sentinel when empty)
    active_cont     : *ContFrame,          -- [8..16]  Delimited continuation frame owning current stack (replaces flurry_active_cont)
    stack_pool      : *StackPoolVtable,    -- [16..24] Active .use(pool) / .use(runtime) stack pool (replaces flurry_stack_pool_*)
    state_flags     : AtomicU32,           -- [24..28] CANCEL_REQ | UNWINDING_CANCEL | UNWINDING_ABORT
    task_gen        : u32,                 -- [28..32] Generation counter (ABA prevention & debug introspection)
    abort_payload   : *AbortPayload,       -- [32..40] New Abort diagnostic & origin (orthogonal to error rows)
    task_id         : u64,                 -- [40..48] Owning TaskId (0 = synchronous non-task top level)
    runtime_ctx     : *u8,                 -- [48..56] Scheduler context pointer (used by cancel hooks & stack reclamation)
    boundary_sp     : *u8,                 -- [56..64] Top-level isolation boundary save point (main OS stack abort fallback)
}
```

#### Field-by-Field Mapping from Legacy TLS to `TaskContext`

| Legacy TLS Symbol (`flurry_cont_rt`) | Zero-TLS Replacement |
|---|---|
| `flurry_active_cont` | `ctx.active_cont` |
| `flurry_c_frame_depth` | 32-byte `CBarrierNode` pushed onto `ctx.drop_chain_head` around `^attrs.abi(.c)` boundaries |
| `flurry_abort_pending` / `__flurry_direct_abort_flag` | `ctx.state_flags` (`UNWINDING_ABORT`) + `ctx.abort_payload` |
| `flurry_stack_pool_head` / `flurry_stack_pool_count` | `ctx.stack_pool` (`*StackPoolVtable`) |
| `flurry_default_task` | Zero-initialized local 64B `TaskContext` slot on the synchronous top-level / C-ABI entry stack |

#### Which Functions Receive `ctx: *TaskContext`?

- **Tier 0 functions (`NO_TRAP_OR_UNWIND` with empty effect row, ~85–90% of a program)**: **Do not pass `ctx` at all.** They retain the minimal native calling convention with zero extra arguments or register pressure.
- **Tier 1 / Tier 2 functions (carrying `Capturing`/`Async` effects, holding `Drop` values live across abortable/suspendable calls, or capable of triggering Abort)**: Receive `ctx: *TaskContext` as an implicit parameter under `CallConv::FlurryFast` (allocated to a dedicated parameter register kept live across calls).
- **Synchronous top-level entrypoints and `^attrs.abi(.c)` outbound/inbound boundaries**: Zero-initialize a 64-byte `TaskContext` local slot on their own stack frame (`stack_pool = default_pool_vtable`) and pass its address downward, eliminating `flurry_default_task` TLS entirely.
- **C-frame barrier**: External callback wrappers crossing `^attrs.abi(.c)` push a 32-byte `CBarrierNode` onto `ctx.drop_chain_head` before invoking foreign C code and pop it on return, replacing `flurry_c_frame_depth` TLS without any thread-local state.

### 2.4 End-to-End Zero-TLS Call-Chain Walkthrough

To trace how evidence and `TaskContext*` propagate without a single thread-local access, consider a call chain crossing all four ABI tiers:

```text
  [1] Top-level sync entry / C-ABI boundary
      Allocates local 64B TaskContext on OS stack (stack_pool = default_pool_vtable,
      drop_chain_head = &boundary_sentinel). Passes ctx downward.
          │
          ▼  (CallConv::FlurryFast, implicit ctx + evidence params)
  [2] Async / Capturing scope installer  ((body).use(pool))
      Constructs child TaskContext with ctx.stack_pool = &pool_vtable;
      captures outer evidence by value into PendingCapturingBody.env_frame (0 TLS mirrors).
          │
          ▼  (switches to pooled stack S; copies { acquire, release, ctx } into %flurry.cont)
  [3] Tier 1 / Tier 2 coroutine frame on S (holds Drop locals + performs Capturing/Async ops)
      Links 32B DropNode onto ctx.drop_chain_head at entry;
      passes explicit CapEvidence* to flurry_cont_suspend(ctx, ev, ...).
          │
          ▼  (native minimal ABI — ctx NOT passed)
  [4] Tier 0 leaf / math / parser function (NO_TRAP_OR_UNWIND, empty effect row)
      Zero ctx register overhead, zero DropNode, zero unwind metadata.
          │
          ▼  (outbound foreign call across ^attrs.abi(.c))
  [5] C-ABI wrapper
      Pushes 32B CBarrierNode onto ctx.drop_chain_head before entering C code;
      pops CBarrierNode upon return. Any abandonment attempt across C sees C_BARRIER
      and traps deterministically instead of corrupting foreign C stack frames.
```

Every piece of state that previously required ELF TLS (`flurry_active_cont`, `flurry_c_frame_depth`, `flurry_abort_pending`, `flurry_stack_pool_*`, `flurry_default_task`, `_FL_eff_*`, and `__flurry_direct_abort_flag`) is now carried explicitly along the active call graph or anchored on the owning boundary stack frame.

---

## 3. OSDCU: Out-of-Stack Drop-Chain Unwinding

### 3.1 Design Philosophy and Core Invariants

OSDCU exploits three invariants intrinsic to Flurry's language and runtime architecture, avoiding DWARF table unwinding, per-call control-word polling, stackless coroutine state-machine codegen, and return-address patching (which conflicts with hardware control-flow integrity such as Intel CET and ARM64 PAC):

1. **Strict orthogonality between error rows (`!E T`) and unwinding**: Domain errors always flow through ordinary return-value ABI and never invoke unwinding. Unwinding handles strictly **Safe Cancellation** and **New Abort**.
2. **Unwound frames are never resumed mid-body**: Cancellation and Abort only require executing `Drop` destructors in strict LIFO order for values live along the abandoned call chain and returning control to the nearest delimited or isolation boundary. Restoring mid-frame SSA register state is never needed.
3. **Pooled-stack execution always separates the spacious driver stack `S0` from the frozen task stack `S`**: As long as `S` remains mapped and unreturned to its `StackPool` until cleanup finishes, every `DropFrame` address and local pointer on `S` remains 100% valid—so all cleanup code can execute directly on **`S0`**!

### 3.2 `DropNode` Layout and Cold Cleanup Thunk

Only functions that statically hold at least one **live `Drop` local variable across a suspendable or abortable call site** (~10–15% of functions in a typical program) allocate an intrusive `DropNode` on their stack frame:

```text
-- 32-byte stack-resident intrusive node.
-- Linked once at function entry and unlinked once at function exit;
-- NEVER linked or unlinked inside loops.
struct DropNode {
    prev       : *DropNode,                             -- Skips directly to the nearest ancestor frame that actually owns a Drop
    thunk      : coldcc fn(*u8, u32, *TaskContext),     -- Cold cleanup function emitted into .text.unlikely
    frame_ptr  : *u8,                                   -- Points to this frame's compact DropFrame (Drop locals only)
    live_state : u32,                                   -- Static state index or dynamic bitmask of currently live Drop slots
    kind_flags : u32,                                   -- 0 = normal DropNode, 1 = BoundarySentinel, 2 = CBarrierNode
}
```

Because `prev` links only frames that actually contain live `Drop` locals, unwinding jumps straight from one `Drop`-bearing frame to the next in `O(drop_frames)` time, spending **0 ns** on arbitrarily deep chains of pure, math, parsing, or leaf frames in between.

#### Local Variable Partitioning (`DropFrame` vs. SSA Registers)

| Local Variable Kind | Placement in Frame | Escapes to `DropNode`? | Optimization Eligibility |
|---|---|---|---|
| Scalars, pointers, views, `BitVec`, non-`Drop` structs | Ordinary LLVM SSA / stack alloca | **No** | 100% SROA, register allocation, LICM, SIMD vectorization |
| `Drop` local whose entire lifetime ends before any suspendable/abortable call | Ordinary local slot (inline `Drop` only) | **No** | Eliminates unnecessary `DropNode` slots and `live_state` writes |
| `Drop` local live across at least one suspendable or abortable call | Packed field inside compact `DropFrame` | **Yes** (`frame_ptr`) | Flushed before suspendable/abortable calls; destroyed by `.text.unlikely` cold thunk on cancel/abort |

Linking `DropNode` **strictly once at function entry** and unlinking **strictly once at function exit**—while tracking loop-local `Drop` lifetimes purely through single-store `live_state` bit updates—keeps loop bodies completely free of linked-list manipulation and branch clutter.

### 3.3 Hot-Path Code Generation and Zero-Pollution LLVM Optimization Proof

| Function Category | Typical Share | Entry / Exit Overhead | Post-Call Overhead | LLVM IR Shape | Optimization Impact |
|---|---|---|---|---|---|
| **Functions without live `Drop` across calls** (math, parsers, SIMD, slice views, pure/leaf functions) | **~85–90%** | **0 instructions** | **0 instructions, 0 branches** | 100% `nounwind` straight-line CFG | **0% overhead** (equivalent to C `-fno-exceptions`) |
| **Functions with live `Drop` across calls** (holding `File`, `Socket`, `Vec`, `AsyncScopeGuard`) | **~10–15%** | 2 stores at entry + 1 store at exit | **0 branches, 0 `invoke`, 0 `landingpad`**; 1 `live_state` store only when `Drop` liveness changes before an abortable/suspendable call | **Completely flat `nounwind` CFG**; all cleanup code outlined to an independent `coldcc` function in `.text.unlikely` | Non-`Drop` locals remain 100% eligible for SROA, register allocation, and SIMD; hot function body does not bloat and inlining is unimpeded |

#### Four Key Soundness Guarantees (Preventing LLVM DSE / Reordering Bugs)

1. **Alias escape anchoring**: At function entry, writing `&drop_node` (which stores `frame_ptr = &drop_frame`) into `ctx.drop_chain_head` makes both `drop_frame` and `drop_node.live_state` visibly escaped to any call that may suspend or abort. LLVM's alias analysis therefore guarantees that updates to `drop_frame` and `live_state` are flushed before every such call. Meanwhile, **all non-`Drop` local variables stay outside `drop_frame`**, never escape, and receive full SROA, register promotion, and vectorization.
2. **Read-only callees that may trap/abort on bounds checks**: Read-only helpers that can abort (such as bounds-checked slice indexing) are never marked `readnone` in LLVM IR; instead they carry `memory(read, inaccessiblemem: readwrite)` (or treat `ctx` as an observable memory domain), preventing LLVM from sinking a `drop_node.live_state` store past the call:
   ```text
   -- Correct LLVM attribute on a read-only callee that may bounds-check abort:
   declare i64 @slice_checked_get(ptr readonly %slice, i64 %idx, ptr %ctx)
       nounwind memory(read, inaccessiblemem: readwrite)
   -- Because %drop_node escaped into %ctx->drop_chain_head, LLVM cannot sink
   -- `store i32 3, ptr %drop_node.live_state` below `@slice_checked_get`,
   -- guaranteeing exact Drop state if the bounds check aborts.
   ```
3. **Inlining and `DropNode` merging**: When a small `Drop`-bearing callee `g` is inlined into `f`, `fcu_iir` merges their `DropFrame` layouts and `live_state` bitfields into a **single `DropNode`**, avoiding redundant link/unlink pairs after inlining.
4. **Move-Exactly-Once precision**: Leveraging the exact move-state analysis already computed by `fcu_verify/src/affine_cleanup.rs`, moving a `Drop` value by value into a callee clears its `live_state` bit immediately before the call. If the callee aborts internally, the callee's own `DropNode` destroys the value—making double-`Drop` and resource leaks structurally impossible.

#### Concrete OSDCU Lowering Walkthrough

Consider a function holding two `Drop` handles across suspendable/abortable operations, where the first handle is moved by value into a helper before the second operation executes:

```flurry
fn process_pair(path_a: str, path_b: str) -> #[IoOps] !IoErr usize {
    let f1 = open_file(path_a)#!;       -- Drop slot 0 becomes live  -> live_state = 0b01
    let f2 = open_file(path_b)#!;       -- Drop slot 1 becomes live  -> live_state = 0b11
    let n1 = consume_file(f1)#!;        -- f1 moved into callee      -> live_state = 0b10 BEFORE call
    let n2 = read_summary(f2.ref)#!;    -- f2 still live             -> live_state stays 0b10
    -- Normal return: inline Drop of f2, then unlink DropNode (1 store)
    n1 + n2
}
```

At the LLVM IR level, `process_pair` remains a completely flat `nounwind` function with zero `invoke` edges and zero post-call abort branches:

```text
  -- Hot path in process_pair (nounwind, zero landingpads, zero abort branches):
  entry:
    drop_node = { prev: ctx.drop_chain_head, thunk: @process_pair.drop_thunk,
                  frame_ptr: &drop_frame, live_state: 0b00, kind_flags: 0 }
    ctx.drop_chain_head = &drop_node           -- 2 stores total at entry
    drop_frame.f1 = open_file(path_a)
    drop_node.live_state = 0b01                -- 1 store before next suspendable/abortable call
    drop_frame.f2 = open_file(path_b)
    drop_node.live_state = 0b11                -- 1 store
    arg_f1 = move drop_frame.f1
    drop_node.live_state = 0b10                -- cleared BEFORE consume_file(arg_f1)
    n1 = consume_file(arg_f1)                  -- ordinary `call` (no invoke, no flag check)
    n2 = read_summary(&drop_frame.f2)          -- ordinary `call`
    drop(&drop_frame.f2)
    ctx.drop_chain_head = drop_node.prev       -- 1 store at exit
    ret n1 + n2

  -- Cold cleanup function in .text.unlikely (coldcc, runs on S0 during cancel/abort):
  define coldcc void @process_pair.drop_thunk(frame_ptr, live_state, ctx):
    if (live_state & 0b10) != 0: drop(&frame_ptr.f2)   -- strict LIFO order (slot 1 before slot 0)
    if (live_state & 0b01) != 0: drop(&frame_ptr.f1)
    ret
```

Notice what happens if `consume_file(arg_f1)` aborts or is cancelled internally: `process_pair`'s `live_state` is already `0b10`, so `consume_file`'s own `DropNode` destroys `f1` while `process_pair.drop_thunk` destroys only `f2`. Neither double-drop nor handle leak can occur. Meanwhile, scalar locals `n1` and `n2` never enter `drop_frame` and remain purely in SSA registers.

### 3.4 Unified Unwinding Protocol for Both Paths

#### Path A: Safe Cancellation / Continuation Abandonment (Core 1M-Concurrency Path)

When a task `T` suspended on pooled stack `S` is cancelled—due to early exit from an enclosing scope, losing an `await_any` or `with_timeout` race, or Silver UI interrupting an animation or unmounting a widget—the scheduler is already running on the **outer driver stack `S0`**:

```text
cancel_suspended_task(T, ctx):
  1. Atomically set ctx.state_flags |= UNWINDING_CANCEL
     -- Masks duplicate outer cancellation signals while permitting async suspension
     -- during Drop cleanup (aligned with Nessa semantics).
  2. Invoke cancel_hook: withdraw T's wait registration from io_uring / timing wheel / Channel / Mutex.
  3. Cascade cancellation to all child tasks of T and await their convergence
     (strictly guaranteeing children finish cleanup before parent frames drop).
  4. [ZERO STACK SWITCH] Inspect ctx.drop_chain_head directly:
     • Fast path (head == boundary_sentinel; no active Drop values):
         Return stack slot S immediately to its owning StackPool!
         Cost: ~2 ns (cancelling 1,000,000 stateless tasks takes ~2 ms).
     • General path (active Drop values exist):
         Walk node = head directly on S0, jumping frame-to-frame (0 ns over Drop-free frames):
           - If node.kind_flags == C_BARRIER -> trigger deterministic trap
             (enforcing the effect-abi.md rule against abandoning across foreign C frames).
           - If node.kind_flags == BOUNDARY_SENTINEL -> stop.
           - Otherwise call node.thunk(node.frame_ptr, node.live_state, ctx).
             (S remains completely frozen in memory, so every local pointer on S is 100% valid;
              thunk runs on spacious S0 and may freely run Drop logic or even suspend to drain child scopes.)
  5. Clear UNWINDING_CANCEL and return stack slot S to its owning StackPool.
```

#### Path B: New Abort / Task Panic (Low-Frequency Fault Path)

When a deeply nested function running on `S` triggers an Abort (contract violation, assertion failure, out-of-bounds access, default-allocator OOM, or explicit `panic`):

```text
flurry_abort_enter(ctx, payload):
  1. If (ctx.state_flags & UNWINDING_ABORT) != 0 -> secondary Abort inside Drop; trap immediately!
  2. Set UNWINDING_ABORT and store ctx.abort_payload = payload.
  3. If executing on a pooled continuation stack S (ctx.active_cont != null):
       • Switch back to outer stack S0 via flurry_ctx_switch (100% normal ret; CET & PAC compatible).
       • Execute the exact same drop_chain_head frame-skipping walk on S0
         (trapping deterministically upon encountering any CBarrierNode).
       • Return stack slot S to its StackPool and deliver AbortPayload to the isolation boundary
         (enabling per-task / per-request fault isolation without crashing the whole process).
  4. If executing on the top-level OS stack (no separate S):
       • Walk drop_chain_head directly on the spacious OS stack up to the top-level isolation
         boundary sentinel and deliver the fault or exit the process cleanly.
```

#### OSDCU Edge-Case and Boundary Behavior Matrix

| Edge Case | Runtime State Observed | Required Deterministic Behavior |
|---|---|---|
| **Stateless / Drop-free task cancelled** | `ctx.drop_chain_head == &boundary_sentinel` | Fast path (~2 ns): skip thunk loop entirely and return stack slot `S` directly to its `StackPool` |
| **Nested continuations (`S2 -> S1 -> S0`)** | Inner stack `S2` and outer stack `S1` both hold `DropNode` entries | Unwind walks `S2`'s `DropNode`s in LIFO order on `S0`, releases `S2`, then walks `S1`'s `DropNode`s in LIFO order on `S0` and releases `S1` |
| **Foreign C frame on active call chain** | Encounter `node.kind_flags == C_BARRIER` during cancel or abort walk | Immediate deterministic trap (never silently skip or longjmp across foreign C frames) |
| **Async suspension inside `Drop` during Safe Cancel** | `UNWINDING_CANCEL` is set in `ctx.state_flags` | Outer duplicate cancellation requests are masked; `Drop` runs on `S0` and may suspend cleanly (e.g., draining child tasks or flushing close handshakes) |
| **Secondary Abort triggered inside `Drop`** | `(ctx.state_flags & UNWINDING_ABORT) != 0` on re-entry to `flurry_abort_enter` | Immediate deterministic trap (prevents infinite unwind recursion and corrupted resource state) |
| **Abort on main OS stack (no pooled `S`)** | `ctx.active_cont == null` | Walk `drop_chain_head` directly on the OS stack until `BOUNDARY_SENTINEL` and deliver `AbortPayload` to the top-level isolation boundary or terminate cleanly |

### 3.5 Comparison Matrix Across Unwinding Architectures

| Dimension | Table-Driven DWARF / SEH Unwinding | `{T, ptr}` / Flag Polling (Legacy Implementation) | Stackless `async` State Machines | **Flurry OSDCU** |
|---|---|---|---|---|
| **Drop-free hot path (~85–90%)** | 0 instructions (but `invoke` inhibits optimization) | 1–3 instructions/call + return-register pressure | 0 | **0 instructions, 0 branches, pure `nounwind`** |
| **`Drop`-bearing hot path (~10–15%)** | 0 instructions (`landingpad` blocks inlining) | 1–3 instructions/call + multi-block CFG | State-tag updates across yields | **2 stores at entry + 1 store at exit + 1 state store on change; 0 branches after calls** |
| **LLVM optimization friendliness** | Limited | Moderate | Moderate | **Near 100% (flat `nounwind` CFG + `.text.unlikely` cold thunk)** |
| **1M concurrent cancellation latency** | **10–50 s** (global lock + DWARF VM) | 150–400 ms | 50–100 ms | **~2–50 ms** (~2 ns drop-free fast release; frame-skipping direct calls with `Drop`) |
| **Async suspension inside `Drop`** | Not possible | Difficult | Not possible | **Natively supported (runs on `S0` under `UNWINDING_CANCEL` shield)** |
| **Impact on `BoundedStackPool` depth** | Large | Entire `Drop` call chain must fit on task stack | N/A | **0 extra task-stack bytes (`Drop` runs on `S0`, not on `S`)** |
| **Binary size overhead** | +15–30% | +10–20% | State-machine code growth | **+2–5% (1 cold thunk per `Drop` function, 0 EH tables)** |
| **CET / PAC / cross-platform support** | Platform-specific (DWARF vs. SEH) | Compatible | Compatible | **100% portable (never rewrites return addresses; standard LLVM 21 IR)** |

---

## 4. `bounded_stack_bytes` Reflection and `.use(pool)` Wiring (Silver `P0-3`)

### 4.1 Closing the Frontend and Comptime VM Gap

1. **`fcu_elab/src/exprs.rs`**: Recognize the centralized binding `.bounded_stack_bytes'builtin` (`library/builtin/bindings.fl:822`) and lower it directly to `BodyIr`'s `ExprView::ReflectUnary { op: ReflectUnaryOp::BoundedStackBytes, operand }`. As a defense-in-depth safeguard, `eval_named_builtin_intrinsic` in `comptime_vm/src/vm.rs` also implements the `"bounded_stack_bytes"` forwarding arm.
2. **End-to-end user verification surface**: Real Flurry source calls to `meta.runtime.bounded_stack_bytes(worker_fn)`, `std.runtime.bounded_stack_bytes_for(worker_fn)`, `std.runtime.verify_bounded_stack_bytes(worker_fn, 1024)`, and `std.runtime.require_bounded_stack_bytes(worker_fn, 1024)` evaluate end to end from canonical library definitions:

| API Entrypoint | Return / Behavior | Typical Use |
|---|---|---|
| `meta.runtime.bounded_stack_bytes(f)` | `?usize` (`null` if unbounded) | Low-level metaprogramming & custom pool sizing |
| `std.runtime.bounded_stack_bytes_for(f)` | `?usize` (`null` if unbounded) | Standard-library wrapper over the builtin reflection op |
| `std.runtime.verify_bounded_stack_bytes(f, limit)` | `bool` (`true` iff bounded and `<= limit`) | Conditional compile-time dispatch (e.g., choosing `BoundedStackPool` vs. `GuardedStackPool`) |
| `std.runtime.require_bounded_stack_bytes(f, limit)` | Compile-time assertion (`void` or error) | Hard static gate guaranteeing safe execution inside `BoundedStackPool<limit>` |

```flurry
-- Compile-time stack bound verification for a pooled coroutine worker
const WORKER_BOUND: ?usize = std.runtime.bounded_stack_bytes_for(worker_step);

-- Static gate: compilation fails if worker_step exceeds the 1024-byte slot budget
comptime {
    std.runtime.require_bounded_stack_bytes(worker_step, 1024usize);
}
```

#### Accepted vs. Rejected `bounded_stack_bytes` Cases

| Function Pattern | `bounded_stack_bytes(f)` Result | Rationale |
|---|---|---|
| Coroutine performing `pull_event()#` or `sleep_ns()#` (`Capturing` / `Async`) | **Bounded (`?usize` non-null)** | Unhandled `Capturing`/`Async` performs are delimited truncation boundaries; outer handler runs on `S0` and only the local save frame (`CTX_SWITCH_SAVE_BYTES = 64` + slots + 32B) is charged to `S` |
| Coroutine holding heavy RAII `Drop` guards (e.g., logging/flushing destructors) | **Bounded (excludes `Drop` depth)** | OSDCU executes all `Drop` thunks on `S0`, so `Drop` call chains add 0 bytes to the coroutine's stack slot `S` |
| Direct or mutually recursive function (`in_cyclic_scc`) | **`null` (Unbounded)** | Single-stack recursion depth has no static upper bound; rejected by `require_bounded_stack_bytes` |
| Indirect call through `dyn Trait` or unannotated function pointer (`mem.has_dynamic_call`) | **`null` (Unbounded)** | Target callee set is open without a static bound contract |
| Direct call to an unknown foreign C-ABI function without stack-bound annotation | **`null` (Unbounded)** | External C frame size is opaque to `fcu_verify` |

```flurry
-- Rejected at compile time: direct recursion yields null from bounded_stack_bytes_for
fn bad_recursive_worker(n: u32) -> u32 {
    if n == 0u32 { 0u32 } else { 1u32 + bad_recursive_worker(n - 1u32) }
}

-- Compile-time check: bounded_stack_bytes_for(bad_recursive_worker) evaluates to null,
-- so require_bounded_stack_bytes(bad_recursive_worker, 1024usize) fails compilation.
```

### 4.2 Fixing the Delimited-Boundary Stack Bound Algorithm in `fcu_verify`

Updated in `compiler/fcu_verify/src/memory_effects.rs:3175` and `compiler/fcu_verify/src/flow_behavior.rs:991-1023`:

1. **Delimited-boundary truncation semantics (fixing the core bug)**:
   - Encountering an unhandled `EffectAbi::Capturing` or `EffectAbi::Async` perform inside a coroutine **never marks the function `StackBoundKind::Unbounded`**.
   - That perform is a **delimited boundary truncation point**: the enclosing handler executes on `S0`, so the analysis charges only the minimal suspension save footprint on `S` (`CTX_SWITCH_SAVE_BYTES = 64` plus aligned argument/return slots plus `32` bytes for return address and stack alignment).
   - The true conditions yielding `StackBoundKind::Unbounded` narrow precisely to four causes:
     - `in_cyclic_scc` (direct or mutual recursion cycle on the same stack);
     - `mem.has_dynamic_call` (indirect call through a dynamic interface or function pointer without a static stack-bound declaration);
     - Calling a regular function whose own bound is `Unbounded`;
     - Calling an unknown external C-ABI function without an explicit stack-bound annotation.
2. **OSDCU-aware exact bound formula**:
   - Because OSDCU executes all `Drop` cleanup thunks on `S0`, **the stack depth of `Drop` call chains is excluded from the coroutine stack `S`'s `bounded_stack_bytes`**. A lightweight coroutine holding rich RAII handles still fits comfortably inside a `512 B` or `1024 B` slot.
   - Before LLVM post-isel `.stack_sizes` verification lands, the compiler computes a conservative, sound upper bound:
     $$\text{frame\_bytes}(f) = \text{align}_{16}\!\left(\text{locals\_bytes}(f) + \text{drop\_node\_bytes}(f) + \text{spill\_margin}(f) + 64\right)$$
     $$\text{bounded\_stack\_bytes}(f) = \text{frame\_bytes}(f) + \max_{g \in \text{direct\_callees}(f)} \text{bounded\_stack\_bytes}(g)$$
   - **Follow-up (M3+)**: Enable LLVM `-fstack-size-section` to inspect actual post-isel machine frame sizes before linking/materialization and emit a hard compile error if backend register spilling causes a frame to exceed the declared `slot_bytes`.

#### Worked Stack-Bound Calculation Example

Consider a pooled widget/worker coroutine `worker_step` that holds a 64-byte local state struct, a 32-byte OSDCU `DropNode` (plus a 16-byte `DropFrame` holding a resource handle whose `Drop` implementation invokes a 4 KiB logging/flushing routine), an estimated 32-byte register-spill margin, and calls `pull_event()#` (a `Capturing` perform with a 16-byte argument/return slot):

1. **Local frame footprint on `S`**:
   `frame_bytes(worker_step) = align_16(64 + 16 + 32 + 32 + 64) = align_16(208) = 208 B`
2. **Delimited suspension boundary charge on `S`** (at `pull_event()#`):
   `suspend_save = CTX_SWITCH_SAVE_BYTES (64) + arg_ret_slots (16) + ret_align (32) = 112 B`
3. **Excluded outer-stack work**:
   - The handler body for `pull_event` executes on the outer driver stack `S0` (**0 B charged to `S`**).
   - The 4 KiB logging/flushing `Drop` chain runs via OSDCU cold thunk on `S0` (**0 B charged to `S`**).
4. **Total certified bound**:
   `bounded_stack_bytes(worker_step) = 208 + 112 = 320 B <= 512 B <= 1024 B`

Accordingly, `std.runtime.require_bounded_stack_bytes(worker_step, 512usize)` succeeds statically, allowing 1,000,000 instances to run comfortably inside `BoundedStackPool<512usize>` or `BoundedStackPool<1024usize>` with zero risk of stack overflow.

### 4.3 Zero-TLS `.use(pool)` and `BoundedStackPool` Wiring

Building on the frontend `(expr).use(pool)` syntax and `FlurryStackPoolVtable` bridge introduced in `5f711a9a`, Zero-TLS upgrades pool installation as follows:

- Eliminates `flurry_cont_swap_pool`'s mutation of `flurry_default_task` TLS;
- `(expr).use(pool)` constructs a child-scope `TaskContext` with `ctx.stack_pool = &pool_vtable` and passes it downward; leaving the scope automatically restores the outer `ctx` across normal exit, early return, error propagation, and cancellation with 100% symmetry;
- Copies `{ acquire, release, ctx }` by value into `%flurry.cont` so a continuation cannot observe a dangling pointer if the pool vtable wrapper goes out of scope;
- `^attrs.effects.stack_strategy(.bounded_pool)` verifies at compile time using `bounded_stack_bytes` that the target `BoundedStackPool<slot_bytes>` has sufficient capacity, passing `req_bytes = certified_bound` into `flurry_cap_run_with_handlers` and eliminating the 256 KiB + per-stack `mprotect` 65,530-VMA wall.

```flurry
-- Zero-TLS pooled execution: pool vtable travels via TaskContext.stack_pool
-- and is copied by value into %flurry.cont to prevent dangling stack-pool handles.
fn run_with_bounded_pool(pool: *BoundedStackPool<1024usize>) -> u32 {
    (do {
        worker_step()#
    }# {
        yield_val(x) => x + 1u32,
    }).use(pool)
}
```

#### Why By-Value `{ acquire, release, ctx }` Capture Inside `%flurry.cont` Matters

A subtle lifetime edge case occurs when a continuation suspends inside a nested `.use(pool)` scope and is later cancelled or resumed after the temporary `FlurryStackPoolVtable` wrapper struct on the installer's stack has been popped or relocated. By copying the three-word `{ acquire, release, ctx }` triple directly into `%flurry.cont` at stack acquisition time, `flurry_cont_rt` can always return the acquired stack slot `S` to the exact originating `BoundedStackPool` without dereferencing any transient stack-allocated vtable wrapper and without consulting any TLS pool pointer.

---

## 5. Implementation Phases and Acceptance Gates

| Phase | Core Deliverables | Acceptance Gates and Verified Status |
|---|---|---|
| **Phase A (Zero-TLS Foundation)** | Eliminated all `_FL_eff_*` and `__flurry_direct_abort_flag` TLS in `llvm_emit.rs` and all 6 TLS globals in `fcu_continuations.rs`; wired implicit `%flurry.ctx` parameter passing and `Once`-guarded `LLVMParseCommandLineOptions` | **Passed** (`0d2e6c8b`): `fcu_continuations_e2e` (including `-O0`/`-O3` ELF 0-TLS symbol gate) and 718 `advtest` cases with 0 regressions; Flurry and `cont_rt` TLS symbol count `== 0` |
| **Phase B (OSDCU Implementation)** | `fcu_verify` computes `HAS_DROP_ACROSS_UNWIND` and exact Move-Exactly-Once liveness bits; `fcu_iir` removes `call flurry_cont_is_aborting()`, marks all functions `nounwind`, and emits 32B `DropNode` + `.text.unlikely` `coldcc` thunks exclusively for functions with live `Drop` across abortable/suspendable calls; implements `S0` frame-skipping cancellation & abort unwinding + `CBarrierNode` trap + double-Abort trap | **Passed** (`d42b5942`): Drop-free function IR asserts `nounwind` and 0 unwind branches; Safe Cancel and nested `S2 -> S1` unwind execute 100% LIFO `Drop` on `S0`; `CBarrierNode` and double-Abort trigger deterministic traps |
| **Phase C (`bounded_stack_bytes` + `BoundedStackPool`)** | Wired frontend and VM `bounded_stack_bytes` reflection; fixed `fcu_verify` boundary truncation on `Capturing`/`Async` performs (excluding OSDCU `Drop` chains from coroutine stack depth); converted `.use(pool)` to Zero-TLS `ctx.stack_pool` passing with by-value `{ acquire, release, ctx }` capture inside `%flurry.cont` | **Passed** (`37734efb`): Source-level `require_bounded_stack_bytes` positive, negative, and recursion-rejection cases pass; end-to-end **1,000,000 concurrent `BoundedStackPool<1024usize>` coroutines** verified (500,000 resumed and checked + 500,000 OSDCU-cancelled, 0 leaked slots, 0 ELF TLS, `/proc/self/maps` VMA `< 128`) |

> **Follow-up Evolution (M3+)**: Integrate LLVM `-fstack-size-section` to inspect post-isel machine frame sizes and enforce a machine-level hard verification pass against declared `slot_bytes` prior to linking and materialization.

### 5.1 Verification Matrix Summary

| Verification Suite | Scope Covered | Verified Outcome |
|---|---|---|
| `fcu_continuations_e2e` (`-O0` & `-O3`) | `Direct`, `DirectPassing`, `Capturing`, `Async`, `.use(pool)`, ELF 0-TLS gate | 0 Flurry / `cont_rt` TLS symbols; 0 `__tls_get_addr`/`TPOFF` relocations |
| Full `advtest` regression suite | 718 language & runtime end-to-end tests | 718/718 passing, 0 regressions |
| OSDCU IR & unwinding invariants | Drop-free `nounwind` assertion, nested `S2 -> S1 -> S0` LIFO drops, `CBarrierNode` trap, double-Abort trap | All IR shape assertions and deterministic trap behaviors verified |
| Source-level stack-bound reflection | `require_bounded_stack_bytes` positive, over-budget negative, and recursive rejection | Compile-time pass/fail behavior verified end to end |
| 1M `BoundedStackPool<1024usize>` stress test | 1,000,000 concurrent coroutines (500,000 resumed + 500,000 OSDCU-cancelled) | 0 leaked slots, 0 ELF TLS, `/proc/self/maps` VMA `< 128` |
