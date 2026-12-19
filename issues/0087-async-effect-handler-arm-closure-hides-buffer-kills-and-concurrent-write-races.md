# Issue 0087: `async effect` Handler Arms Wrapped in `ExprView::Closure` Hide Buffer Kills & Concurrent Write Conflicts — Safe `Vec`/`Slice` Heap UAF and Concurrent `Vec`/`Rc` Data Races

- **Severity**: Critical (Sev-0 Heap UAF & Concurrent Data Race)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `sound/fixes@5992ce01` / `luna-s1-w12`)
- **Affected Subsystem**: `compiler/fcu_verify/src/memory_effects.rs` (`ExprView::EffectHandle` `L4366–4609`, `ExprView::Closure` `L4900–5002`)
- **Authoritative Spec Citations**:
  - `docs/algebraic-effect-and-delimited-continuation/async-algebraic-effect.md` (`L45`: "handler 的捕获可能被多个子工作访问。共享、复制、所有权转交或串行执行必须满足实际对象契约；不能因为它们来自同一个 handler，就复制 `Once` 资源或允许冲突写入。")
  - `docs/resource-management/memory-effects.md` (reentrant handler buffer reallocation must invalidate active views with `E7302`)

---

## Summary

While **synchronous** effect handlers (both direct `effect ping()` and capturing `effect pause(catch k: builtin.Continuation)`) properly detect when a handler arm reallocates an outer `Vec<i32>` through a captured alias `vp: *Vec<i32>` and reject holding `sl = v.as_slice()` across the effect request with `E7302`, **`async effect` handler arms completely bypass this check AND allow arbitrary conflicting concurrent mutations**:

- `fcu_elab` elaborates `async` handler arm bodies (`async grow() => { ... }`) as an `ExprView::Closure` value.
- During `memory_effects.rs:4366–4604`, `self.eval_expr(&mut arm_state, arm.body)` hits `ExprView::Closure` (`L4900–5002`), which evaluates the closure body on a **discarded local `closure_state`** and returns only `cap_deps`, **NEVER propagating `closure_state.nodes` `generation` / `interior_generation` / `layout_epoch` bumps or write footprints back into `arm_state`!**
- Consequently:
  1. `all_arm_kills` (`L4585–4603`) and `active_handler_kills` (`L4606`) are **ALWAYS EMPTY** for every `async effect`!
  2. Holding `sl = vec.as_slice()` across `let h = grow()#;` while `async grow()` reallocates & frees `vec` via `vp.push(...)` passes `luna check` with **zero errors** — a **100%-safe heap UAF** even on a single-threaded cooperative runtime!
  3. Spawning multiple concurrent `async` subtasks (`let h1 = work(10)#; let h2 = work(20)#;`) that mutate captured `vp: *Vec<i32>` simultaneously with each other and with the parent (`vec.push(30)`), OR capturing `!Send`/`!Sync` `rp: *Rc<i32>` and cloning it across concurrent subtasks, passes `luna check` with **zero errors** — directly violating `docs/algebraic-effect-and-delimited-continuation/async-algebraic-effect.md:45`!

---

## Minimal Self-Contained Repros

### Repro 1: `async effect` Reallocating `Vec` via `vp: *Vec<i32>` While Parent Reads `sl = vec.as_slice()` (Bypasses `E7302`)
File: `tmp/formals/deep-audit/round-84a05d05/w9_async_cmtt/async_arm_ptr_realloc_parent_slice_uaf.fl`
```flurry
use std.collections.Vec;

async effect grow() -> i32;

pub fn run() -> #AsyncRuntimeOps i32 {
    var vec = Vec<i32>.new();
    vec.push(42i32);
    let vp: *Vec<i32> = vec.ref;
    do {
        let sl = vec.as_slice();
        let h = grow()#;
        -- `grow()` runs and reallocates `vec` via `vp.push`, invalidating `sl`!
        let v = sl.get(0usize) match { x? => x, null => 0i32 };
        let _ = h.await;
        v
    }# {
        async grow() => {
            var i: i32 = 0i32;
            while i < 1000i32 {
                vp.push(i);
                i = i + 1i32;
            }
            0i32
        },
    }
}
```

### Repro 2: Conflicting Concurrent Writes Across Two `async` Subtasks and Parent
File: `tmp/formals/deep-audit/round-84a05d05/w9_async_cmtt/async_arm_ptr_concurrent_mut_vec_race.fl`
```flurry
use std.collections.Vec;

async effect work(v: i32) -> i32;

pub fn run() -> #AsyncRuntimeOps i32 {
    var vec = Vec<i32>.new();
    vec.push(1i32);
    let vp: *Vec<i32> = vec.ref;
    do {
        let h1 = work(10i32)#;
        let h2 = work(20i32)#;
        vec.push(30i32);
        h1.await + h2.await
    }# {
        async work(v) => {
            vp.push(v);
            vp.len().as(i32)
        },
    }
}
```

### Repro 3: `async` Subtasks Capturing `!Send`/`!Sync` `*Rc<i32>` and Cloning Concurrently
File: `tmp/formals/deep-audit/round-84a05d05/w9_async_cmtt/async_arm_ptr_captures_rc_race.fl`
```flurry
use std.mem.Rc;

async effect bump() -> i32;

pub fn run() -> #AsyncRuntimeOps i32 {
    let r = Rc<i32>.new(42i32);
    let rp: *Rc<i32> = r.ref;
    do {
        let h1 = bump()#;
        let h2 = bump()#;
        h1.await + h2.await
    }# {
        async bump() => {
            let r2 = rp.clone();
            r2.strong_count().as(i32)
        },
    }
}
```

### Formal Z3 Counterexample
Script: `tmp/formals/deep-audit/round-84a05d05/verify_w9_soundness.py`
```text
[Issue 0087: async effect arm Closure hides Vec kills -> safe UAF] sat [arm_reallocates_vec_via_ptr = True,
 parent_holds_slice_across_req = True,
 arm_is_async = True,
 closure_propagates_kills_to_arm_state = False]
```

---

## Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current` (`luna-s1-w12`, `sound/fixes@5992ce01`) and `--sysroot tmp/formals/deep-audit/library-s1-w12`:

- **Expected**:
  - Repro 1: rejected with `[E7302] use of invalidated memory view: effect handler may reallocate or kill local 'vec' while handled computation holds an active view` (matching the synchronous handler `sync_effect_alias_ptr_realloc_slice_uaf.fl`, which IS rejected with `E7302`!).
  - Repro 2 & Repro 3: rejected because `async` handler arms spawn concurrent subtasks that may run simultaneously with each other and with the parent `computation`, prohibiting unsynchronized writes to captured mutable pointers (`vp: *Vec<i32>`) and `!Sync` shared pointer captures (`rp: *Rc<i32>`) per `docs/algebraic-effect-and-delimited-continuation/async-algebraic-effect.md:45`.
- **Actual**:
  - All 3 repros exit `luna check` with **`rc=0`** (zero diagnostics)!

---

## Root Cause & Recommended Fix

1. **Propagate kills & writes out of `EffectAbi::Async` handler arms (`compiler/fcu_verify/src/memory_effects.rs:4366–4609`)**:
   - When `h.abi == EffectAbi::Async` and `arm.body` is an `ExprView::Closure { body: inner_body, .. }` (or evaluates an async task body), unwrap and evaluate `inner_body` directly on `arm_state` (just like synchronous handler arms!) — or propagate `closure_state.nodes`'s generation/interior_generation/layout_epoch/write deltas back into `arm_state` — so `all_arm_kills` and `active_handler_kills` capture every reallocation/kill performed by the async subtask!
2. **Enforce `async` handler concurrent-capture & conflict-write checks (`async-algebraic-effect.md:45`)**:
   - Because multiple invocations of an `async` arm run concurrently with each other AND with the parent `computation`, reject safe writes/kills to shared captured outer storage inside an `async` handler arm unless synchronized (e.g. via `Atomic*` / `Mutex` / `Channel`), and reject capturing unsynchronized `*T` pointers where `T` is mutated without synchronization or is `!Sync` in multi-threaded runtimes.
