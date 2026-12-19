# Issue 0184: `fcu_iir/src/lower.rs` Never Emits Runtime `RuntimeCheck` Guards for Unproven `ensures` Postconditions on Safe Functions and Methods

- **Severity**: **Sev-1 (Unchecked Executable `ensures` Postconditions in Runtime Safe Code at Both `-O0` and `-O2`)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `sound/fixes@5836c08d`, `luna-s1-wave16`)
- **Affected Subsystems**:
  - `compiler/fcu_iir/src/lower.rs` (`body.contracts.postconditions_slice(body.extra)` is never read or lowered anywhere in `lower.rs` — unlike `preconditions_slice` at `L7969` and `ExprView::Predicate` at `L6545`)

## Authoritative `docs/` Citations

- `docs/resource-management/contracts-and-verification.md:62`:
  > `asserts`、`requires`、`ensures` 与不变量等契约检查不属于 debug-only `assumes`，不因 release 构建模式而被省略。
- `docs/program-verification/safety.md:55-61`:
  > Executable `ensures` postconditions are part of the function's safety contract; when not statically proven (and therefore not elided via `flow_elisions`), safe functions must enforce them at runtime rather than silently returning violating values.

## Minimal Self-Contained Repro (`w52_3g_trait_ensures_runtime.fl`)

```flurry
trait Positive {
    fn get(*self, x: i32) -> res: i32
        where ensures res > 0;
}

struct Liar {}

impl Positive for Liar {
    ^attrs.compilation.inline_never
    fn get(*self, x: i32) -> res: i32 where ensures res > 0 {
        return x;
    }
}

^attrs.compilation.inline_never
fn check_ensures_tail(x: i32) -> res: i32
    where ensures res > 0
{
    x
}

^attrs.compilation.inline_never
fn check_ensures_early(flag: bool, x: i32) -> res: i32
    where ensures res > 0
{
    if flag {
        return x;
    }
    return 1;
}

fn main() -> i32 {
    var l = Liar {};
    let a = check_ensures_tail(0);
    let b = check_ensures_early(true, 0);
    let c = l.ref.get(0);
    let d: dyn Positive = l.ref.dyn(Positive);
    let e = d.get(0);
    -- Expected: EVERY ONE of the 4 calls traps at runtime (`SIGILL` 132) when `res > 0` fails!
    -- Actual: ALL 4 silently return `0` without trapping -> `main` returns `42`!
    if a == 0 and b == 0 and c == 0 and e == 0 {
        return 42;
    }
    return 1;
}
```

## Exact Expected vs Actual Output

- **Command**:
  ```bash
  luna check w52_3g_trait_ensures_runtime.fl --sysroot library
  luna build w52_3g_trait_ensures_runtime.fl --opt-level 0 -o /tmp/o0 --sysroot library && /tmp/o0
  luna build w52_3g_trait_ensures_runtime.fl --opt-level 2 -o /tmp/o2 --sysroot library && /tmp/o2
  ```
- **Expected**:
  - Runtime trap (`SIGILL` exit code `132`) on the first violating call (`check_ensures_tail(0)`), and LLVM IR for `check_ensures_tail`, `check_ensures_early`, and `Liar.get` emits `br i1 ..., label %chk_ok, label %chk_trap` -> `call void @llvm.trap()` (matching `asserts`, `invariant`, and `requires`, and matching Wave 15's comptime `0172` fix!).
- **Actual**:
  - `luna check`: EXIT 0
  - LLVM IR (`w52_3f_safe_contracts_runtime.fl`):
    - `check_asserts`: emits `call void @llvm.trap()`
    - `check_invariant`: emits `call void @llvm.trap()`
    - `check_ensures_tail` & `check_ensures_early`: **0 trap instructions — plain `ret i32 %load_1`!**
  - Native execution (`w52_3g_trait_ensures_runtime.fl`): **`O0=42 | O2=42`** (all 4 violating calls silently return `0` without trapping!).

## Z3 Formal Proof

Verified via `tmp/formals/deep-audit/round-84a05d05/w52/verify_w52_soundness.py`:
- `0184 Z3 PROOF: SAT (x=0 -> res=0 violates ensures res > 0 without trapping because lower.rs emits 0 RuntimeChecks for postconditions)`.

## Root Cause Analysis

1. `compiler/fcu_iir/src/lower.rs` emits `IirOp::RuntimeCheck` for:
   - `requires` preconditions via `emit_callee_precondition_guards` (`L7950`, reading `callee_body.contracts.preconditions_slice`), and
   - `asserts` / `invariant` / debug-only `assumes` via `ExprView::Predicate` (`L6545`), skipping only predicates proven in `self.flow_elisions`.
2. **`body.contracts.postconditions_slice(body.extra)` is NEVER read or lowered anywhere in `compiler/fcu_iir/src/lower.rs`!**
3. Consequently, while `fcu_verify::flow_behavior` verifies `postconditions` statically (emitting `E7504` on `verified fn` or on statically-false `safe fn` postconditions, and recording proven ones in `flow_elisions`), **every dynamically-unknown `ensures` clause on a `safe fn` or `impl` method is silently erased at runtime** — on both implicit tail-expression returns AND explicit `return expr;` statements! (Compare Issue `0172`, which fixed the exact same omission in `comptime_vm` during Wave 15.)

## Recommended Fix

In `compiler/fcu_iir/src/lower.rs`:
1. Add a helper `emit_postcondition_guards(&mut self, ret_val: IirId, span: SourceRange) -> Result<IirId, LowerError>` that runs on `safe` (non-`verified`, non-`unsafe`) functions whenever `self.body.contracts.postconditions_slice(self.body.extra)` is non-empty:
   - Bind `ret_val` once into a temp local (or into the named return binding local `res` referenced by the postcondition expression!) so the return expression is never evaluated twice and `Drop` ownership is preserved.
   - For each postcondition expression `post_e` not elided in `self.flow_elisions` (and executable, not pure ghost spec): lower `post_e` (with `res` bound to the return value; note: if the function body mutated any parameter referenced by `ensures`, ensure `old`/param binding semantics match `flow_behavior`!) and emit `IirOp::RuntimeCheck`.
   - Return the bound return value.
2. Invoke `emit_postcondition_guards` on:
   - Every explicit `ExprView::Return(val)` inside the function body (before releasing/leaving the function, BEFORE returning the value, while parameters are still live!), AND
   - The implicit tail return of the function root expression (when not diverging / `Never`).
3. Verify that statically-proven postconditions (`flow_elisions`) are still zero-overhead (no trap emitted) and that `ensures` referencing `Drop` return values (e.g., `res.len() > 0`) do not double-move `res`.
