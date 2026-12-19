# Issue 0195: Inner-Loop Probe Short-Circuit Drops Labeled `continue outer` Back-Edges, Falsely Certifying `willreturn`/`P5`, Loop Invariants, and `verified fn` Postconditions

- **Severity**: Sev-0 (Unsound formal verification, silent `-O0` vs `-O2` miscompilation deleting infinite loops as UB, and runtime division-by-zero crash inside a statically `verified fn`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `6c5555a0`. Originally: `Open` (reproduced on `luna-s1-wave17` / `sound/fixes@caae69a5`, still present in `sound/fixes@1450dae1` and `dev@5d7e15bf`)
- **Affected Subsystem**: `compiler/fcu_verify/src/flow_behavior.rs` (`verify_loop` at lines 1784–1810, `probe_loop_back_edges` at lines 1697–1734, Houdini invariant & `decreases` verification at lines 1830–2000)

## Authoritative `docs/` Citations

- `docs/resource-management/contracts-and-verification.md`:
  - `invariant` must hold at loop entry and on every loop back-edge; `decreases` must strictly decrease along a well-founded order on every back-edge; `verified fn` statically guarantees `asserts`, `invariant`, `ensures`, `decreases`, and checked arithmetic/division safety.
- `docs/resource-management/runtime-purity.md`:
  - `PurityTier::P5` (and LLVM `willreturn`) requires a sound proof of termination on all execution paths.

## Root Cause Analysis

When verifying an outer loop's Houdini `invariant`s and `decreases` termination measure, `verify_loop` calls `self.probe_loop_back_edges(identity, ...)` with `self.in_probe = true` (`compiler/fcu_verify/src/flow_behavior.rs:1697-1734`).

However, when `walk_expr` encounters any nested `ExprView::Loop` during that probe pass, `verify_loop` immediately short-circuits without walking the inner loop body (`compiler/fcu_verify/src/flow_behavior.rs:1790-1810`):

```rust
fn verify_loop(
    &mut self,
    env: &mut ArithEnv,
    identity: LocalIdx,
    loop_body: ExprId,
) -> WalkResult {
    if self.in_probe {
        // Inside an enclosing loop's probe pass: conservatively havoc locals modified by
        // this inner loop so outer loop variants mutated inside an inner loop are never trusted.
        ...
        for loc in inner_mod {
            env.havoc_local(loc);
        }
        for loc in inner_addr {
            env.havoc_local(loc);
        }
        return WalkResult::empty();
    }
```

Because the inner loop body is never walked during `self.in_probe == true`:

1. **Labeled `continue outer` inside an inner loop is completely invisible** to `outer`'s `probe_loop_back_edges`: it never pushes a `continue_env` onto `outer`'s `LoopFlowFrame`.
2. Any assignments that happen **after** the inner loop (e.g., `i = i -% 1u64;` or `x = 1;`) are seen by `outer`'s probe pass as if execution always falls through the inner loop, even when the inner loop jumps directly back to `:outer` via `continue outer;` with unmodified `i` or invalidated `x = 0`.
3. Meanwhile, when step 4 later verifies the inner loop itself (`in_probe == false`), `continue outer;` marks the inner loop's fallthrough unreachable without pushing onto the inner loop's `continue_envs`, leaving the inner loop's `back_edges` empty (`[].iter().all(...) == true`), so the inner loop is also proven to terminate.

As a result:
- **Infinite loops** are certified as `VerifyFlags::TERMINATES` + `PurityTier::P5` + LLVM `willreturn memory(none)`, causing LLVM `-O2` to delete the infinite loop as UB.
- **False `invariant`s** are proven by Houdini, causing `verified fn` to falsely discharge `asserts`, `ensures`, and division-by-zero checks (resulting in runtime `ensures` violations and `SIGILL` div-by-zero traps inside statically verified functions).

## Minimal Self-Contained Repros

### Repro 1: `^attrs.purity.p5` `verified fn` infinite loop miscompiled by LLVM `willreturn` (`O0=124` vs `O2=42`)

File: `tmp/formals/deep-audit/round-84a05d05/w59_loop/w59_1f_nested_continue.fl`

```flurry
^attrs.purity.p5
pub verified fn spin_nested(n: u64) -> u64 {
    var i = n;
    while :outer i > 0u64 {
        decreases i;
        var j = 1u64;
        while j > 0u64 {
            decreases j;
            if i == 10u64 {
                continue outer;
            }
            j = j -% 1u64;
        }
        i = i -% 1u64;
    }
    42u64
}

pub fn main() -> i32 {
    let r = spin_nested(10u64);
    r.as(i32)
}
```

### Repro 2: `verified fn` proves false `invariant x == 1`, `asserts x == 1`, and `ensures res == 1`, then returns `0`

File: `tmp/formals/deep-audit/round-84a05d05/w59_loop/w59_1g_false_invariant_fpe.fl`

```flurry
pub verified fn false_asserts() -> res: i32
where
    ensures res == 1,
{
    var x: i32 = 1;
    var i: i32 = 0;
    while :outer i < 2 {
        invariant x == 1;
        asserts x == 1;
        if i == 1 {
            return x;
        }
        var j: i32 = 0;
        while j < 1 {
            x = 0;
            i = i + 1;
            continue outer;
        }
        x = 1;
        i = i + 1;
    }
    x
}

pub fn main() -> i32 {
    false_asserts()
}
```

### Repro 3: `verified fn` proves false `invariant x != 0` to elide div-by-zero error, then crashes with `SIGILL` (`132`)

File: `tmp/formals/deep-audit/round-84a05d05/w59_loop/w59_1h_div_crash.fl`

```flurry
pub verified fn false_invariant_div() -> i32 {
    var x: i32 = 1;
    var i: i32 = 0;
    while :outer i < 2 {
        invariant x != 0;
        let _q = 100 / x;
        var j: i32 = 0;
        while j < 1 {
            x = 0;
            i = i + 1;
            continue outer;
        }
        x = 1;
        i = i + 1;
    }
    42
}

pub fn main() -> i32 {
    false_invariant_div()
}
```

## Exact Expected vs Actual Output

- **Repro 1 (`w59_1f_nested_continue.fl`)**:
  - **Expected**: `luna check` rejects `spin_nested` with `E7504` (unproven `decreases`) and `E7501` (`P5` requires proven termination), and LLVM IR MUST NOT emit `willreturn`.
  - **Actual (`luna-s1-wave17`)**:
    - `luna-current check ...` -> **`CHECK=0`**
    - `luna-current dump ... --emit llvm` -> `define fastcc i64 @...spin_nested...(i64 %0) #0` with `attributes #0 = { nofree nosync nounwind willreturn memory(none) ... }`
    - `-O0` execution (`timeout 2`) -> **`O0=124`** (hangs in infinite loop)
    - `-O2` execution (`timeout 2`) -> **`O2=42`** (LLVM deletes the infinite loop as UB!)
- **Repro 2 (`w59_1g_false_invariant_fpe.fl`)**:
  - **Expected**: `luna check` rejects `invariant x == 1`, `asserts x == 1`, and `ensures res == 1` with `E7504`.
  - **Actual (`luna-s1-wave17`)**: `CHECK=0`, **`O0=0`**, **`O2=0`** (`ensures res == 1` violated at runtime with zero diagnostics or traps!).
- **Repro 3 (`w59_1h_div_crash.fl`)**:
  - **Expected**: `luna check` rejects `invariant x != 0` (`E7504`) and unproven division `100 / x` (`E7503`).
  - **Actual (`luna-s1-wave17`)**: `CHECK=0`, **`O0=132` (`SIGILL`)**, **`O2=132` (`SIGILL`)**.

## Z3 Formal Proof Summary

Script: `tmp/formals/deep-audit/round-84a05d05/w59_loop/verify_w59_soundness.py` (`check_0195_nested_continue`):
- Models the outer-loop entry state `i = 10, x = 1` and the inner-loop `continue outer` back-edge transition `(i_be = i, x_be = 0)`.
- Z3 confirms `SAT` for `Not(And(i_be < i, x_be == 1))` with witness `[i = 10, x = 1]`, disproving both the prover's `decreases` claim and its Houdini `invariant` claim.

## Recommended Fix

In `verify_loop` under `if self.in_probe` (`compiler/fcu_verify/src/flow_behavior.rs:1790-1810`), before returning, scan `loop_body` (recursively across nested loops/blocks/branches/handlers) for any `ExprView::Continue(target)` targeting an **enclosing** loop on `self.loop_stack`:
1. Either push a conservatively havoc'd environment (after applying `inner_mod` and `inner_addr` havocs to `env`) onto the matching enclosing `LoopFlowFrame.continue_envs` whenever `loop_body` can reach `Continue(target)` for an enclosing loop `target`,
2. Or walk the inner loop body once from the havoc'd `env` with a fresh inner `LoopFlowFrame` (without recursive re-entry on `identity`) so any nested `Continue(outer)` is captured with its sound post-havoc environment (and any `Break(outer)` does not falsely suppress reachable outer back-edges).
