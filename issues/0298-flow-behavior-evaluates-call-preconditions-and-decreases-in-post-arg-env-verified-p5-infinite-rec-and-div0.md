# Issue 0298: `flow_behavior` Evaluates Call Preconditions & Self-Recursion `decreases` in Post-All-Args `env` — Infinite Recursion Certified `verified` + `P5` (`O0=139` Stack Overflow vs `O2=0` `willreturn` UB) & `verified` P5 Div-by-Zero Trap (`O0/O2=132`)

- **Severity**: **Sev-0** (Soundness collapse of BOTH the `verified fn` / `decreases` termination prover AND callee `requires` precondition verification: certifies infinite recursion as `^attrs.purity.p5` `TERMINATES` + LLVM `willreturn`, causing stack overflow at `-O0` and LLVM `willreturn` UB deletion at `-O2`; certifies division-by-zero in a `verified fn` + `^attrs.purity.p5` `NO_TRAP_OR_UNWIND` function -> `SIGILL` `132`)
- **Status**: Resolved on `swarm/fix-verify` (`fcu_verify/src/{arith_prover.rs,flow_behavior.rs}`: freeze per-argument `ARG_SNAP_BASE` snapshots at argument evaluation order for `Call`, `CallSimple`, `DynCall`, and `BitSelection::Window`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/flow_behavior.rs:2876-2955` (`ExprView::Call` & `ExprView::CallSimple` walk all arguments mutating `env`, then pass post-all-args `env` and raw `arg_exprs` to `check_direct_self_call` and `check_callee_preconditions`)
  - `compiler/fcu_verify/src/flow_behavior.rs:1705-1845` (`check_callee_body_preconditions` & `check_direct_self_call` re-evaluate `arg_exprs[i]` in the final `env` instead of using each argument's `ArithVal` captured when `arg_i` was evaluated)
  - Sibling site: `compiler/fcu_verify/src/flow_behavior.rs:2803-2825` (`ExprView::BitWindow` walks `start` then `end`, then re-evaluates `start` in post-`end` `env`)

---

## Authoritative Specification

- **`docs/resource-management/contracts-and-verification.md` & `docs/resource-management/runtime-purity.md`**:
  - Function call arguments are evaluated left-to-right; each argument's runtime value is the value produced at the moment that argument is evaluated, BEFORE subsequent arguments execute.
  - A `verified fn` with `decreases M` and `^attrs.purity.p5` (`TERMINATES` + `NO_TRAP_OR_UNWIND`, emitting LLVM `willreturn`) MUST ONLY be accepted when every recursive call's actual runtime argument values strictly decrease `M` in `(N, <)` and every callee's `requires` preconditions hold on the actual runtime argument values passed.

---

## Minimal Self-Contained Repros

### Repro A — Infinite Recursion Certified `verified fn` + `^attrs.purity.p5` (`O0=139` Stack Overflow, `O2=0` LLVM `willreturn` UB!) (`w89_4c_verified_p5_infinite_rec.fl`)

```flurry
^attrs.purity.p5
verified fn loop_forever(n: i32, dummy: i32) -> i32
where
    requires n >= 0,
    decreases n,
{
    if n == 0 {
        return 0;
    }
    var m: i32 = n;
    -- arg 0 evaluates `m` == n (NO decrease!) BEFORE arg 1 mutates `m = n - 1`!
    -- `check_direct_self_call` re-evaluates `arg_exprs[0]` (`m`) in post-arg-1 `env` where `m == n - 1 < n`!
    loop_forever(m, if true { m = n - 1; 0 } else { 0 })
}

fn main() -> i32 {
    loop_forever(5, 0)
}
```

### Repro B — Division by Zero Certified `verified fn` + `^attrs.purity.p5` (`O0=132 | O2=132` `SIGILL`) (`w89_4b_verified_p5_div0.fl`)

```flurry
^attrs.purity.p5
verified fn div_pos(a: i32, dummy: i32) -> i32
where
    requires a > 0,
{
    100 / a
}

^attrs.purity.p5
verified fn verified_div_by_zero() -> i32 {
    var x: i32 = 0;
    -- arg 0 passes `x == 0`, THEN arg 1 sets `x = 1`!
    -- `check_callee_body_preconditions` re-evaluates `arg_exprs[0]` (`x`) in post-arg-1 `env` (`x == 1 > 0`)!
    div_pos(x, if true { x = 1; 0 } else { 0 })
}

fn main() -> i32 {
    verified_div_by_zero()
}
```

---

## Exact Expected vs Actual Output

Commands executed against `tmp/formals/deep-audit/luna-s1-astra3 --sysroot tmp/formals/deep-audit/library-s1-astra3`:

1. **`w89_4c_verified_p5_infinite_rec.fl`**:
   - **Expected**: `luna check` MUST reject `loop_forever` with `E7504` (`decreases n` cannot be proven: arg 0 passes `m == n`, not `n - 1`) and `E7501` (`P5` requires proven termination).
   - **Actual**:
     - `luna check`: **`CHECK_RC=0`** (ZERO diagnostics!)
     - `luna build --opt-level 0` & `--opt-level 2`: **`BUILD_RC: O0=0 O2=0`**
     - Native execution:
       - **`RUN_O0=139` (`Segmentation fault` — stack overflow from infinite recursion `loop_forever(5, 0) -> loop_forever(5, 0) -> ...`)**
       - **`RUN_O2=0` (LLVM deletes the infinite recursion as UB due to the unsound `willreturn` attribute certified by `P5` `TERMINATES`!)**
2. **`w89_4b_verified_p5_div0.fl`**:
   - **Expected**: `luna check` MUST reject `div_pos(x, ...)` with `E7504` (violates `requires a > 0` since arg 0 is `0`).
   - **Actual**:
     - `luna check` & `luna build`: **`CHECK_RC=0`**, **`BUILD_RC: O0=0 O2=0`**
     - Native execution: **`RUN_O0=132 | RUN_O2=132` (`Illegal instruction` — division-by-zero trap inside a `verified` P5 function!)**

---

## Root Cause Analysis

In `compiler/fcu_verify/src/flow_behavior.rs:2887-2900` (and identically in `CallSimple` at lines 2926-2936):

```rust
for arg in arguments.iter() {
    let o = self.walk_expr(env, arg.value);
    arg_origins.join(&o.text);
    arg_exprs.push(arg.value);
}
if is_self_call {
    self.check_direct_self_call(env, &arg_exprs);
}
if let Some(cdecl) = callee_decl {
    self.check_callee_preconditions(env, expr, cdecl, &arg_exprs);
}
```

1. As `walk_expr(env, arg.value)` iterates over arguments left-to-right, any mutation in argument `j > i` (e.g., `if true { m = n - 1; 0 } else { 0 }` or `{ x = 1; 0 }`) mutates `env` in place.
2. Afterward, `check_direct_self_call` (`flow_behavior.rs:1823-1829`) and `check_callee_body_preconditions` (`flow_behavior.rs:1737-1741`) re-evaluate every `arg_exprs[i]` using `eval_expr_arith(..., env, arg_e, ...)` under the **final post-all-arguments `env`**!
3. Therefore, any local `m` or `x` passed as an earlier argument `i` is checked using its **post-argument-`j`** value rather than the value actually evaluated and passed at argument `i` (which LLVM IR confirms is loaded BEFORE argument `j` runs: `%load_2 = load i32, ptr %local_2` before `store i32 %ibin3, ptr %local_2`, followed by `call @loop_forever(i32 %load_2, i32 %if_res)`!).
4. The exact same post-later-operand re-evaluation bug exists in `ExprView::BitWindow` (`flow_behavior.rs:2803-2825`), which walks `start` then `end` and re-evaluates `start` in post-`end` `env` to decide `flow_elisions`!

### Suggested Fix
- During argument evaluation in `ExprView::Call` and `ExprView::CallSimple` (and `ExprView::BitWindow`), bind each argument `i`'s abstract value (`o.arith` / snapshot local `synth_arg_i`) into a call-site `ArithEnv` **at the exact point `arg_i` finishes evaluating** (before `arg_{i+1}` mutates `env`), and evaluate `check_direct_self_call` and `check_callee_body_preconditions` exclusively against those frozen per-argument snapshots!
- Formal Z3 proof (`tmp/formals/deep-audit/round-84a05d05/w89_wave29/verify_w89_soundness.py`): `[0298] Bug SAT` + `[0298] Fix UNSAT`.
