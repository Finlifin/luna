# Issue 0156: Second-Order Bypass of `0140` — `dyn Trait` Methods Silently Bypass BOTH `verified fn` Static `requires` Proving (`E7504`) AND Safe-Caller `IirOp::RuntimeCheck` Guards

- **Severity**: **High** (Soundness bypass of `verified fn` contract verification — `verified fn` statically compiles with zero diagnostics yet executes `100 / 0` trapping `SIGILL`, and safe callers execute `op(-5)` violating `requires x > 0` with zero runtime check!)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` (reproduced on `sound/fixes@32e18f04` / `luna-s1-w8`, `--sysroot library-s1-w8`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/flow_behavior.rs:2828-2843` (`ExprView::DynCall` never calls `check_callee_preconditions` on the trait method `member`!)
  - `compiler/fcu_iir/src/lower.rs:5552-5635` (`ExprView::DynCall` never emits `IirOp::RuntimeCheck` for `member`'s `requires` preconditions!)

---

## Authoritative Semantics

- **`docs/verification/index.md` & `docs/resource-management/memory-effects.md`**:
  - A trait method declaring `where requires P(args)` requires every caller to establish `P(args)` before invoking it (statically proven in `verified fn` callers with `E7504` on failure/unprovable; enforced by a runtime precondition check in non-`verified` safe callers, matching Issue `0140` for direct calls and `E2268` for plain function pointers).
  - Dispatching the trait method through a `dyn Trait` object (`d.div_pos(0)` / `d.op(-5)`) MUST NOT erase or bypass the trait method's `requires` contract!

---

## Minimal Self-Contained Repros

### Repro A: `verified fn` Calling `dyn DivOp.div_pos(0)` Passes `check=0` and Traps `SIGILL` (`O0=132 | O2=132`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w35/so0140k2_verified_dyn_div_zero.fl`:

```flurry
trait DivOp {
    verified fn div_pos(*self, d: i32) -> i32 where requires d > 0;
}

struct Impl {}
impl DivOp for Impl {
    verified fn div_pos(*self, d: i32) -> i32 where requires d > 0 {
        100 / d
    }
}

verified fn main() -> i32 {
    var imp = Impl {};
    let d: dyn DivOp = imp.ref.dyn(DivOp);
    -- Statically violates `requires d > 0` inside a `verified fn`, yet `luna check` exits 0!
    d.div_pos(0)
}
```

### Repro B: `verified fn` Calling `dyn PosOp.op(-5)` Violates `requires x > 0` and Returns `-5` (`O0=99 | O2=99`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w35/so0140k3_verified_dyn_pos_violation.fl`:

```flurry
trait PosOp {
    verified fn op(*self, x: i32) -> i32 where requires x > 0;
}

struct Impl {}
impl PosOp for Impl {
    verified fn op(*self, x: i32) -> i32 where requires x > 0 { x }
}

verified fn main() -> i32 {
    var imp = Impl {};
    let d: dyn PosOp = imp.ref.dyn(PosOp);
    let r = d.op(-5);
    if r == -5 { 99 } else { 1 }
}
```

### Repro C: Safe Non-Verified Caller Calling `dyn PosOp.op(-5)` Skips `RuntimeCheck` (`O0=99 | O2=99`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w35/so0140k_dyn_trait_bypasses_requires.fl`:
- `fn call_dyn(d: dyn PosOp, x: i32) -> i32 { d.op(x) }` called with `-5` skips BOTH `E7504` and `IirOp::RuntimeCheck` and returns **`-5`** (`O0=99 | O2=99`)!

(Contrast: direct trait calls `imp.as(PosOp).op(-5)` (`so0140b`) ARE properly rejected with `E7504`, and plain function pointers `apply(need_pos, -5)` (`so0140h`–`j`) ARE properly rejected with `E2268`!)

---

## Expected vs Actual Output

### Expected
- Repro A (`so0140k2`) and Repro B (`so0140k3`) MUST be rejected at compile time with **`E7504`** (callee precondition `requires` statically violated in `verified fn`).
- Repro C (`so0140k`) MUST either emit `E7504` (if statically violated) or trap at runtime via `IirOp::RuntimeCheck` (never returning `-5`!).

### Actual (on `luna-s1-w8` / `sound/fixes@32e18f04`)
```text
so0140k2_verified_dyn_div_zero.fl:     check=0 | O0=132 (SIGILL) | O2=132 (SIGILL)
so0140k3_verified_dyn_pos_violation.fl: check=0 | O0=99           | O2=99
so0140k_dyn_trait_bypasses_requires.fl: check=0 | O0=99           | O2=99
```

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w35/verify_w35_soundness.py`:
- **SAT (unsound)**: `is_dyn_call = True`, `callee_has_requires = True`, `arg_violates_requires = True` => `static_e7504 = False && runtime_check_emitted = False`.
- **UNSAT (soundness restored)**: checking `member`'s `requires` in `ExprView::DynCall` (statically via `E7504` in `flow_behavior.rs` and via `IirOp::RuntimeCheck` in `fcu_iir/src/lower.rs`) makes `arg_violates_requires && !static_e7504 && !runtime_check_emitted` unsatisfiable.

---

## Root Cause Analysis

1. In `compiler/fcu_verify/src/flow_behavior.rs:2828-2843`, `ExprView::DynCall` walks `receiver` and `arguments` and immediately returns `ArithVal::unknown` — it **never calls `self.check_callee_preconditions(env, expr, member, ...)`** (even though `member: DeclId` is the trait method declaration whose `BodyIr` / signature holds the trait-level `requires` clauses!).
   - Note also: in `DynCall`, `arguments` excludes `self` (parameter 0), so parameter index mapping must shift argument `i` to callee parameter `i + 1` (just like `self` + non-receiver args)!
2. In `compiler/fcu_iir/src/lower.rs:5552-5635`, `ExprView::DynCall` lowers directly to `IirOp::DynCall` and **never emits `IirOp::RuntimeCheck`** for `member`'s executable `requires` preconditions (unlike `lower_call_common` for direct calls!).
3. Additionally, check whether an `impl` method is allowed to *strengthen* `requires` compared to the trait declaration: if an `impl` adds a stronger `requires` than the trait method declares, `dyn Trait` dispatch could never check it at the call site, so `impl` methods must not add stricter preconditions than their trait declaration (Liskov substitution / behavioral subtyping).

---

## Recommended Fix

1. **`compiler/fcu_verify/src/flow_behavior.rs:2828-2843`**:
   - In `ExprView::DynCall { receiver, member, arguments, .. }`, invoke `self.check_callee_preconditions` against `member` (passing `[receiver, arg_0, arg_1, ...]` so parameter slot indices align with `member`'s signature!), emitting `E7504` in `verified` callers (and on statically false preconditions in safe callers) and setting `clears_no_trap` when dynamic.
2. **`compiler/fcu_iir/src/lower.rs:5552-5635`**:
   - For non-`verified` safe callers invoking `ExprView::DynCall`, emit `IirOp::RuntimeCheck` guards for `member`'s executable `requires` preconditions (binding non-literal args once so side effects are not duplicated, matching `lower_call_common`).
3. **Regression tests**:
   - Negative `E7504` tests for `so0140k2_verified_dyn_div_zero.fl` and `so0140k3_verified_dyn_pos_violation.fl`.
   - Runtime-trap test (`O0=132 | O2=132`) for `so0140k_dyn_trait_bypasses_requires.fl` (safe caller calling `call_dyn(d, -5)`).
   - Positive test confirming `d.op(42)` succeeds cleanly (`42`) in both `verified fn` and safe callers.
