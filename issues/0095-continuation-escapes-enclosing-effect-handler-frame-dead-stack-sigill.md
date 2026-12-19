# Issue 0095: `builtin.Continuation` Escapes Enclosing Effect Handler Frame Without `E7306` (Second-Order Bypass of `0043C` → Dead-Frame `SIGILL`)

- **Severity**: Sev-0 (Escaped Continuation Outliving Destroyed Enclosing Effect Handler Stack Frame)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `sound/fixes@5992ce01`, `luna-s1-w12`, `--sysroot tmp/formals/deep-audit/library-s1-w12`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:4631-4705` (`ExprView::EffectHandle` `Capturing` continuation dependency propagation)
- **Formal Z3 Proof**: `tmp/formals/deep-audit/round-84a05d05/verify_w12_soundness.py` (`0095-buggy` SAT / `0095-fixed` UNSAT)

## Authoritative `docs/` Citations

- `docs/resource-management/drop-elaboration.md` (L50):
  > “内部资源必须在所需 handler 环境仍有效时清理，再结束 handler 自身责任。挂起清理、取消或丢弃续延，还需能够保持环境并兑现剩余责任的协议。”
- `docs/algebraic-effect-and-delimited-continuation/effect-abi.md` & `docs/resource-management/memory-effects.md`: A captured `builtin.Continuation` (`catch k`) depends not only on local pointers explicitly passed into the inner handled computation, but also on every enclosing active handler frame (and its captured locals/evidence pointers) required by effects performed inside the suspended computation. It MUST NOT escape the lexical scope of an enclosing handler frame (`E7306`).

## Root Cause Analysis

In `compiler/fcu_verify/src/memory_effects.rs:4636-4681`, the `0043C` fix propagates only `raw_comp_deps` (dependencies directly observed while evaluating the inner `computation` expression of the `Capturing` handler) onto `catch k: builtin.Continuation`:

```rust
if has_capturing {
    let mut comp_deps = DepSet::new();
    for dep in &raw_comp_deps {
        if dep.node.0 < pre_comp_node_count {
            insert_dep(&mut comp_deps, dep.clone());
        }
    }
    ...
    if is_cont_param && let Some(slot_deps) = arm_state.local_deps.get_mut(ploc.index()) {
        *slot_deps = comp_deps.clone();
    }
}
```

When `worker() -> #[pause, get_local] i32` takes **no local pointer arguments** (so `raw_comp_deps` is empty!), yet runs inside an outer handler `do { ... }# { get_local() => local }` in `make_escaped_cont()`:
1. `comp_deps` is completely **empty** (`worker()` references no locals directly!).
2. `k` receives **zero** dependency on the enclosing `get_local` handler frame or its captured local `var local: i32 = 42`!
3. Saving `saved = k;` and returning `saved` from `make_escaped_cont()` passes `luna check` with **zero diagnostics (`rc=0`)**, escaping a live `builtin.Continuation` whose ancestor evidence chain points directly into the destroyed stack frame of `make_escaped_cont()`.
4. Invoking the escaped continuation after `make_escaped_cont()` returns crashes immediately with **`SIGILL (-4)`** at both `-O0` and `-O2`.

## Minimal Self-Contained Repros

### Repro A: 100%-Safe Escape Past Enclosing `get_local` Handler (`p11a_nested_handler_cont_escape_dead_frame.fl`)

```flurry
effect get_local() -> i32;
effect pause(catch k: builtin.Continuation) -> i32;

fn worker() -> #[pause, get_local] i32 {
    let x = pause()#;
    x + get_local()#
}

fn make_escaped_cont() -> ?builtin.Continuation {
    var local: i32 = 42;
    var saved: ?builtin.Continuation = null;
    let _ = do {
        do {
            worker()
        }# {
            pause(k) => {
                saved = k;
                0
            },
        }
    }# {
        get_local() => local,
    };
    -- MUST FAIL E7306: `saved` depends on outer `get_local` handler frame (and `local`)!
    saved
}

pub fn main() -> i32 {
    let opt = make_escaped_cont();
    opt match {
        k? => {
            let _ = k;
            88
        },
        null => 0,
    }
}
```

### Repro B: Resuming the Escaped Continuation Crashes With `SIGILL` (`p11b_nested_handler_cont_escape_resume_sigsegv.fl`)

Same `make_escaped_cont()` (100% safe!) + `main()` clobbering the stack and resuming `k` via `TypedContinuation<i32, i32>.from_raw(k).resume_with(10)`.

## Exact Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current --sysroot tmp/formals/deep-audit/library-s1-w12 --cache-dir tmp/formals/deep-audit/cache-s1-w12`:

- **Repro A (`p11a_nested_handler_cont_escape_dead_frame.fl`)**:
  - **Expected**: `luna check` exits `1` with `[E7306]` (continuation `k` captures enclosing `get_local` handler frame / `local` and cannot escape `make_escaped_cont`).
  - **Actual**: `luna check` exits **`0`**; O0 and O2 build and exit `88`.
- **Repro B (`p11b_nested_handler_cont_escape_resume_sigsegv.fl`)**:
  - **Expected**: `make_escaped_cont()` rejected at `luna check` with `[E7306]`.
  - **Actual**: `luna check` exits **`0`**; **O0 crashes with `SIGILL (-4)`**, **O2 crashes with `SIGILL (-4)`**!

## Recommended Fix

1. Maintain a stack of enclosing active `EffectHandle` frame nodes (and their captured handler-arm local dependencies) inside `MemoryEffectsAnalyzer` (`compiler/fcu_verify/src/memory_effects.rs`).
2. Whenever an inner `Capturing` handler binds `catch k: builtin.Continuation`, union onto `k`'s `local_deps`:
   - `raw_comp_deps` (already done by `0043C`), **AND**
   - every enclosing active handler frame's scope/frame node (or all locals captured by enclosing handlers whose handled effects may still be performed by the inner `computation`), so `k` cannot outlive ANY enclosing handler frame that the suspended computation depends on (`E7306` on function return or outer-scope escape).
