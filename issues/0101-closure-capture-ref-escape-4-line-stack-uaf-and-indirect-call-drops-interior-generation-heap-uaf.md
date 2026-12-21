# Issue 0101: 4-Line Safe Stack UAF via Closure Capture `.ref` Escape (`|| -> *i32 { x.ref }`) & Function-Pointer Heap UAF (`eval_call` Preserving `interior_generation: None`)

- **Severity**: Sev-0 (Trivial 4-Line 100%-Safe Stack UAF + 100%-Safe Function-Pointer Heap UAF)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `sound/fixes@5992ce01`, `luna-s1-w12`, `--sysroot tmp/formals/deep-audit/library-s1-w12`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:4831-4940` (`ExprView::Closure` omits capture bindings from `is_clos_local` escape check and drops capture-node provenance on returned views)
  - `compiler/fcu_verify/src/memory_effects.rs:5407-5428` (`eval_call` indirect-call return propagation only refreshes `if dep.interior_generation.is_some()`, preserving `None` from `*Vec` pointer arguments!)
- **Formal Z3 Proof**: `tmp/formals/deep-audit/round-84a05d05/verify_w13_soundness.py` (`0101A-buggy` SAT / `0101A-fixed` UNSAT; `0101B-buggy` SAT / `0101B-fixed` UNSAT)

## Authoritative `docs/` Citations

- `docs/resource-management/reachability.md` & `docs/resource-management/memory-effects.md`:
  - A closure MUST NOT return a pointer or view to its own captured by-value slot (destroyed when the closure invocation returns) nor launder an outer stack local's address past its defining function (`E7306`).
  - A view (`Slice<T>`, `str`, `*T`) returned from an indirect function pointer call `f(v.ref)` MUST be invalidated when `v`'s interior buffer is reallocated (`v.push(...)` → `E7302`).

## Root Cause Analysis

### Defect A: 4-Line 100%-Safe Stack UAF via `let f = || -> *i32 { x.ref }; f()` (`memory_effects.rs:4836-4940`)

In `ExprView::Closure` (`compiler/fcu_verify/src/memory_effects.rs:4836-4906`):
1. `closure_state` is cloned from `state` (`line 4837`), so every local slot — including `cap.binding` — already has a pre-allocated `ResourceNodeId` **smaller than `closure_pre_node_count`** (`line 4885`, captured *after* `captures` are processed!).
2. For `var x: i32 = 42; let f = || -> *i32 { x.ref };`:
   - `cap.initializer` is `ExprView::Local(x)` of scalar type `i32`, so `self.eval_expr(state, cap.initializer)` returns an **empty `DepSet`**, leaving `cap_deps` empty!
   - Inside the closure body, `x.ref` produces a `ViewDep` pointing to `cap.binding`'s node (`dep.node.0 < closure_pre_node_count`).
   - At `line 4902`: `let is_clos_local = dep.node.0 >= closure_pre_node_count || ...` evaluates to **`false`** because it never checks whether `dep.node` belongs to a capture binding (`closure_inner_locals`)!
   - Finally, `ExprView::Closure` returns `cap_deps` (which is **empty**!), so `f()` returns `DepSet::new()`, allowing `make_dangling()` to return a dangling stack pointer to `x` / `f`'s dead stack slot with **zero diagnostics (`check rc=0`)**!

### Defect B: Function-Pointer Call Drops `interior_generation` Tracking (`memory_effects.rs:5407-5428`)

In `eval_call` (`compiler/fcu_verify/src/memory_effects.rs:5411-5425`), when an indirect call `let f: fn(*Vec<i32>) -> Slice<i32> = get_sl; let sl = f(v.ref);` returns a view-carrying type (`Slice<i32>`):

```rust
let mut ret_deps = callee_deps;
for deps in arg_deps {
    union_deps(&mut ret_deps, deps);
}
for dep in &mut ret_deps {
    if let Some(node) = state.nodes.get(dep.node.0 as usize)
        && node.alive == AliveState::Alive
    {
        dep.generation = node.generation;
        if dep.interior_generation.is_some() {
            dep.interior_generation = Some(node.interior_generation);
        }
    }
}
```

Because `v.ref` is a pointer to the `Vec` struct itself, its argument `ViewDep` has `interior_generation: None`. Line 5420 only updates `interior_generation` when it was *already* `Some(...)`, leaving `sl`'s dependency with **`interior_generation: None`**! When `v.push(1)` later reallocates `v` (bumping `node.interior_generation` while keeping `node.generation` unchanged), `sl` is NEVER invalidated (`E7302` completely bypassed!), reading poisoned freed heap memory `99`!

## Minimal Self-Contained Repros

### Repro A: 4-Line 100%-Safe Stack UAF (`p5d_closure_capturing_local_ref_escape.fl`)

```flurry
fn make_dangling() -> *i32 {
    var x: i32 = 42;
    let f = || -> *i32 { x.ref };
    f()
}

fn clobber() -> i32 {
    var a: Array<i32, 32> = [99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99];
    a[0].* + a[31].*
}

pub fn main() -> i32 {
    let p = make_dangling();
    let _ = clobber();
    p.*
}
```

### Repro B: 100%-Safe Function-Pointer Heap UAF (`p5b_fn_ptr_return_vec_slice_uaf.fl`)

```flurry
use std.prelude.*;

fn get_sl(v: *Vec<i32>) -> &v.buffer() Slice<i32> {
    v.as_slice()
}

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(10); v.push(20);
    let f: fn(*Vec<i32>) -> Slice<i32> = get_sl;
    let sl = f(v.ref);
    var i: i32 = 0;
    while i < 64 { v.push(1); i = i + 1; }
    var p1 = Vec<i32>.with_capacity(4usize);
    p1.push(99); p1.push(99); p1.push(99); p1.push(99);
    var p2 = Vec<i32>.with_capacity(4usize);
    p2.push(99); p2.push(99); p2.push(99); p2.push(99);
    let got = sl.get(0usize) match { x? => x, null => 0 };
    let _ = p1.len() + p2.len();
    got
}
```

## Exact Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current --sysroot tmp/formals/deep-audit/library-s1-w12 --cache-dir tmp/formals/deep-audit/cache-s1-w12`:

- **Repro A (`p5d_closure_capturing_local_ref_escape.fl`)**:
  - **Expected**: `luna check` exits `1` with `[E7306]` (`cannot return pointer or view to local/capture declared inside closure`).
  - **Actual**: `luna check` exits **`0`**; **O0 exits `99`** (reads clobbered stack!), **O2 exits `232`** (UB!).
- **Repro B (`p5b_fn_ptr_return_vec_slice_uaf.fl`)**:
  - **Expected**: `luna check` exits `1` with `[E7302]` (`use of invalidated memory view: backing storage of local v may have been reallocated or killed`).
  - **Actual**: `luna check` exits **`0`**; **O0 exits `99`**, **O2 exits `99`** (reads poisoned freed heap!).

## Recommended Fix

1. **Defect A (`memory_effects.rs:4836-4940`)**:
   - Allocate fresh closure-local `ResourceNodeId`s for every `cap.binding` via `closure_state.declare_local(cap.binding, expr)` *after* recording `closure_pre_node_count` (or explicitly treat every `cap.binding`'s node as a closure-owned node in `is_clos_local`), so returning `cap.binding.ref` is ALWAYS rejected with `E7306`.
   - For by-reference captures (if any), also record the outer captured local's node in `cap_deps` so a closure capturing an outer local by reference cannot outlive it either.
2. **Defect B (`memory_effects.rs:5415-5425`)**:
   - When an indirect/closure call returns a view-carrying type (`type_may_carry_view(call_ret_ty)`), unconditionally set `dep.interior_generation = Some(node.interior_generation)` on every alive carried `ViewDep` (unless the call signature explicitly proves a non-interior pointer-only reachability), so subsequent buffer reallocations (`v.push`) invalidate `sl` with `E7302`.
