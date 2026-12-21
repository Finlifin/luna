# Issue 0311: `is_outer_resource` Checks `id.0 >= limit` Before Origin, Letting Lazily Allocated `static` Nodes Bypass `E7405` Unsynchronized Concurrent Write Checks in `async effect` Handler Arms

- **Severity**: Sev-0 (100%-safe unsynchronized concurrent data race across `async effect` subtasks on any mutable `static` first referenced inside the handler arm — direct assignment `COUNTER = ...`, pointer write `COUNTER.ref.* = ...`, and helper call `bump_ptr(COUNTER.ref, n)` all silently pass `luna check`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `0f0ce603`. Originally: Open on `luna-s1-upstream1` (`dev@6db02240`, directly introduced in upstream commit `0c607317`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:2112-2125` (`MemoryVerifier::is_outer_resource` returns `false` for any `id.0 >= limit` before inspecting `state.nodes[id.0 as usize].origin`)
  - Callers at `memory_effects.rs:3740, 4465, 7153, 8309` (all four `async_arm_outer_write_limit` enforcement points)

## Authoritative Specification
- `docs/algebraic-effect-and-delimited-continuation/async-algebraic-effect.md:45`:
  - Concurrent `async effect` handler arms MUST NOT perform unsynchronized writes or kills on outer shared storage (locals, parameters, or mutable `static` globals) in safe code (`E7405`).

## Minimal Self-Contained Repros
### Repro 1 (`w92_4a2_async_static_race.fl` — Direct `static` Mutation Silently Accepted!)
```flurry
static COUNTER: i32 = 0;

async effect step(n: i32) -> i32;

fn run() -> #builtin.AsyncRuntimeOps i32 {
    (do {
        let a = step(1);
        let b = step(2);
        a.await + b.await
    })# {
        async step(n) => {
            COUNTER = COUNTER + n;
            COUNTER
        },
    }
}
fn main() -> i32 { 0 }
```

### Repro 2 (`w92_4k_async_static_helper.fl` — Helper Call Mutating `static` Silently Accepted!)
```flurry
static COUNTER: i32 = 0;

async effect step(n: i32) -> i32;

fn bump_ptr(p: *i32, n: i32) -> i32 {
    p.* = p.* + n;
    p.*
}

fn run() -> #builtin.AsyncRuntimeOps i32 {
    (do {
        let a = step(1);
        let b = step(2);
        a.await + b.await
    })# {
        async step(n) => {
            bump_ptr(COUNTER.ref, n)
        },
    }
}
fn main() -> i32 { 0 }
```

### Control (`w92_4n_async_static_direct_pretouch.fl` — Adding a Dead Pre-Read Triggers `[E7405]`)
```flurry
static COUNTER: i32 = 0;

async effect step(n: i32) -> i32;

fn run() -> #builtin.AsyncRuntimeOps i32 {
    let _pre = COUNTER.ref;   -- ONLY DIFFERENCE: forces static node allocation BEFORE arm!
    (do {
        let a = step(1);
        let b = step(2);
        a.await + b.await
    })# {
        async step(n) => {
            COUNTER = COUNTER + n;
            COUNTER
        },
    }
}
fn main() -> i32 { 0 }
```

## Exact Expected vs Actual Output (`luna-s1-upstream1`, `dev@6db02240`)
- **Expected**: Repro 1 (`w92_4a2`), Repro 2 (`w92_4k`), and `COUNTER.ref.* = COUNTER + n` (`w92_4a3`) MUST ALL fail `luna check` with `[E7405] cannot perform unsynchronized write to captured outer static COUNTER inside async effect step handler arm`, identically to the Control (`w92_4n`).
- **Actual**:
  - `w92_4a2_async_static_race.fl` (`COUNTER = COUNTER + n`): **`luna check` exit `0` (SILENT FALSE ACCEPT!)**
  - `w92_4a3_async_static_ptr.fl` (`COUNTER.ref.* = COUNTER + n`): **`luna check` exit `0` (SILENT FALSE ACCEPT!)**
  - `w92_4k_async_static_helper.fl` (`bump_ptr(COUNTER.ref, n)`): **`luna check` exit `0` (SILENT FALSE ACCEPT!)**
  - `w92_4n_async_static_direct_pretouch.fl` (with dead `let _pre = COUNTER.ref;`): **`luna check` exit `1`** (`[E7405] Error: cannot perform unsynchronized write to captured outer static COUNTER inside async effect step handler arm: concurrent subtasks may race on writes`)!

## Root Cause Analysis
In `compiler/fcu_verify/src/memory_effects.rs:2112-2125` (added in commit `0c607317`):
```rust
fn is_outer_resource(
    state: &TwoGraphState,
    id: ResourceNodeId,
    limit: u32,
    depth: usize,
) -> bool {
    if id.0 >= limit {
        return false;
    }
    match state.nodes[id.0 as usize].origin {
        ResourceOrigin::Local(loc) => Self::local_scope_depth(state, loc) as usize <= depth,
        _ => true,
    }
}
```
1. `limit` is `arm_pre_node_count` (`state.nodes.len()` before entering the `async effect` handler arm).
2. Unlike locals (which are pre-allocated), `ResourceOrigin::GlobalStatic(DeclId)` (and `ResourceOrigin::RootRegion(_)`) nodes are allocated **lazily** on first reference in the function.
3. Whenever a mutable `static` is first referenced inside an `async effect` handler arm, its `ResourceNodeId` satisfies `id.0 >= limit`. Because `if id.0 >= limit { return false; }` runs **before** inspecting `origin`, `is_outer_resource` misclassifies global static memory as arm-private local storage and disables `[E7405]` across all four write/kill checks (`AssignLocal`/`AssignPlace`, `WritePtr`, `BitWritePtr`, and `Call` footprints)!
4. **Fix**: Inspect `state.nodes[id.0 as usize].origin` **first**:
   ```rust
   match state.nodes.get(id.0 as usize).map(|n| n.origin) {
       Some(ResourceOrigin::GlobalStatic(_) | ResourceOrigin::RootRegion(_) | ResourceOrigin::Param(_) | ResourceOrigin::EnvParam(_)) => true,
       Some(ResourceOrigin::Local(loc)) => id.0 < limit && (Self::local_scope_depth(state, loc) as usize) <= depth,
       Some(_) => id.0 < limit,
       None => false,
   }
   ```

## Formal Verification (`verify_w92_soundness.py`)
- **SAT (bug)**: `origin == GlobalStatic, node_id >= arm_pre_limit => spec_is_outer = True, buggy is_outer_resource = False`.
- **UNSAT (fix)**: Classifying `GlobalStatic`/`RootRegion`/`Param`/`EnvParam` as outer before checking `node_id < limit` restores exact `E7405` soundness regardless of whether the `static` was touched earlier in the function.
