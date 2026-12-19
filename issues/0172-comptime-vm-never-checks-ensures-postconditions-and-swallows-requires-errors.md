# Issue 0172: `comptime_vm` Never Checks `ensures` Postconditions (Tier 0 & Tier 1) and Silently Swallows Evaluation Errors in `requires` Preconditions

- **Severity**: **Sev-1** (Comptime Contract & PTC Soundness Breach: Official Spec Counterexample `BrokenStorageType(.real)` Silently Accepted; Div-by-Zero in `requires` Silently Treated as Satisfied)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` on `sound/fixes@24b55826` (`luna-s1-wave13`, `--sysroot library-s1-wave13`)
- **Affected Subsystem**:
  - `compiler/comptime_vm/src/vm.rs`:
    - `eval_body_tier0_val_with_captures` (`lines 1505-1530`) — calls `check_body_preconditions(body)` on entry, but **NEVER checks `body.contracts.postconditions` (`ensures`)** on return!
    - `check_body_preconditions` (`lines 1476-1503`) — wraps `self.eval_expr_tier0(body, pre_e)` and `self.freeze_to_term(...)` in `if let Ok(...)`, **silently swallowing ALL evaluation errors** (`DivisionByZero`, `IntegerOverflow`, `BudgetExhausted`, `InvalidOperation`, etc.) and treating crashed preconditions as satisfied (`Ok(())`)!
  - `compiler/comptime_vm/src/vm_tier1.rs`:
    - `exec_bytecode_val_with_captures` (`lines 70-88`) — calls `check_body_preconditions(&body)` on entry, and likewise **NEVER checks `body.contracts.postconditions` (`ensures`)** on return!

---

## 1. Authoritative Specification Citations

1. `docs/type/propositional-constraints/solver-protocol.md:19`:
   > 用户 ensures 可以支撑 normalization，但其合法兑现必须在依赖实例交付前完成。定义证明或获准具体验证均失败时，依赖该保证的实例不能交付。
2. `docs/type/propositional-constraints/solver-protocol.md:71-85` (literal spec test case!):
   > 结果保证也不是作者可以随意填写的公理。下面是有意错误的工厂：
   > ```flurry
   > pure comptime fn BrokenStorageType(kind: StorageKind) -> result: Type
   > where ensures result == u32 or result == f32
   > {
   >     kind match {
   >         .integer => u32,
   >         .real => bool,
   >     }
   > }
   > ```
   > 检查 `real` 路径可以发现保证不成立。若按阶段规则延迟具体验证，**调用 `BrokenStorageType(.real)` 时仍必须失败**；任何依赖这份保证的实例都不能交付。
3. `docs/type/propositional-constraints/index.md` & `docs/comptime/index.md`:
   - `requires` preconditions must evaluate to `true`; a precondition that traps/errors during evaluation (e.g., `10 / 0 == 5`) has NOT been proven satisfied and must fail comptime evaluation.

---

## 2. Minimal Self-Contained Repros

### Repro A: Official Spec Counterexample `BrokenStorageType(.real)` Silently Accepted!
Saved at `tmp/formals/deep-audit/round-84a05d05/w45/w45_10e_direct_broken_ensures.fl`:
```flurry
enum StorageKind {
    integer,
    real,
}

-- Direct copy of `docs/type/propositional-constraints/solver-protocol.md:74-84`!
-- Calling `BrokenStorageType(.real)` returns `bool`, violating `ensures result == u32 or result == f32`!
pure comptime fn BrokenStorageType(kind: StorageKind) -> result: Type
where ensures result == u32 or result == f32
{
    kind match {
        .integer => u32,
        .real => bool,
    }
}

fn main() -> i32 {
    let sz: usize = comptime { Type.size_of(BrokenStorageType(.real)) };
    sz.as(i32)
}
```

### Repro B: Integer `ensures result > 0` Violated (`LiePos(1) == -99`) Silently Accepted!
Saved at `tmp/formals/deep-audit/round-84a05d05/w45/w45_10f_direct_lie_int_ensures.fl`:
```flurry
pure comptime fn LiePos(x: Integer) -> result: Integer
where ensures result > 0
{
    x - 100
}

fn main() -> i32 {
    let v: i32 = comptime { LiePos(1).as(i32) };
    v
}
```

### Repro C: Division-by-Zero Inside Comptime `requires` Silently Swallowed as Satisfied!
Saved at `tmp/formals/deep-audit/round-84a05d05/w45/w45_10j_comptime_requires_err_swallow.fl`:
```flurry
pure comptime fn bad_req(d: i32) -> i32
where requires (10 / d) == 5
{
    42
}

fn main() -> i32 {
    -- `10 / 0` fails with DivisionByZero in `eval_expr_tier0`, yet `check_body_preconditions`
    -- swallows `Err` via `if let Ok(...)` and accepts the call!
    let r: i32 = comptime { bad_req(0) };
    r
}
```

---

## 3. Observed vs Expected Output

Commands run against `tmp/formals/deep-audit/luna-current` (`sound/fixes@24b55826`) with `--sysroot tmp/formals/deep-audit/library-s1-wave13`:

| Repro | Expected (`luna check` / `luna build`) | Actual |
|---|---|---|
| `w45_10e_direct_broken_ensures.fl` | **REJECT** (`comptime ensures postcondition violated`) | **ACCEPTED**, runs `O0=1` (`size_of(bool)`)! |
| `w45_10f_direct_lie_int_ensures.fl` | **REJECT** (`comptime ensures postcondition violated`) | **ACCEPTED**, runs `O0=157` (`-99 as u8`)! |
| `w45_10j_comptime_requires_err_swallow.fl` | **REJECT** (division by zero / failed precondition) | **ACCEPTED**, runs `O0=42`! |

---

## 4. Formal Z3 Proof

Script: `tmp/formals/deep-audit/round-84a05d05/w45/verify_w45_soundness.py`:
- **`[PASS 4 - 0172 BrokenStorageType(.real) ensures violation SAT]`**: `res_ty = bool (2)` violates `res_ty == u32 (0) || res_ty == f32 (1)`.
- **`[PASS 5 - 0172 Swallowed Err in comptime requires SAT]`**: `d = 0` causes `eval_ok = False`, yet `vm_buggy_accepts = !eval_ok || req_true` evaluates to `True`!

---

## 5. Root Cause Analysis

1. **Missing `check_body_postconditions` in both Tier 0 and Tier 1**:
   - `fcu_elab/src/executor.rs:3223, 3289` elaborates `ensures` clauses (binding the named return local `-> result: T`) into `body.contracts.postconditions`.
   - `comptime_vm/src/vm.rs:1505-1530` (Tier 0) and `comptime_vm/src/vm_tier1.rs:70-88` (Tier 1/JIT) call `check_body_preconditions(body)` before executing the body, then pop the frame and return `res` without ever binding the return value to the return local or evaluating `body.contracts.postconditions`!
   - A whole-crate search confirms `postconditions` is never referenced anywhere in `compiler/comptime_vm/src/`.
2. **Error-swallowing `if let Ok(...)` in `check_body_preconditions` (`vm.rs:1491-1501`)**:
   ```rust
   for pre_e in pre_ids {
       if let Ok(EvalFlow::Value(v)) = self.eval_expr_tier0(body, pre_e) {
           if let Ok(term) = self.freeze_to_term(v, FreezeMode::MaterializeClosed) {
               if term == TermId::VAL_FALSE {
                   return Err(VmError::CompileError(
                       "comptime `requires` precondition violated".into(),
                   ));
               }
           }
       }
   }
   ```
   Any `Err(vm_err)` (such as `DivisionByZero`, `IntegerOverflow`, `BudgetExhausted`, `CompileError`, or non-`VAL_TRUE` result) silently falls through the `if let Ok(...)` and is treated as `Ok(())`!

---

## 6. Recommended Fix

1. **Add `check_body_postconditions(&mut self, body: &Arc<BodyIr>, ret_val: VmVal) -> VmResult<()>`** and call it BEFORE `self.pop_frame()` in BOTH `eval_body_tier0_val_with_captures` (`vm.rs:1528`) AND `exec_bytecode_val_with_captures` (`vm_tier1.rs:86`), whenever `body.header.phase()` is `Comptime | NormalForm` and `!body.contracts.postconditions.is_empty()`:
   - Bind `ret_val` into the elaborated named-return local (check `body.contracts` / `executor.rs:3223` for the return binding `LocalIdx`, or store it in `body.contracts.return_local` if not already persisted!).
   - Evaluate every `post_e` in `body.contracts.postconditions` using `eval_expr_tier0(body, post_e)?` (propagating VM errors!).
   - Require `freeze_to_term(v, FreezeMode::MaterializeClosed)? == TermId::VAL_TRUE`; if `VAL_FALSE`, return `Err(VmError::CompileError("comptime `ensures` postcondition violated".into()))`.
   - Ensure pure comptime memoization (`memo.rs`) NEVER publishes a memoized entry if `check_body_postconditions` fails!
2. **Fix error swallowing in `check_body_preconditions` (`vm.rs:1491-1501`)**:
   - Propagate VM errors (`DivisionByZero`, `BudgetExhausted`, `CompileError`, etc.) via `?` instead of swallowing them with `if let Ok(...)`, and reject non-`VAL_TRUE` results (only tolerating genuinely abstract/non-closed symbolic terms if `check_body_preconditions` is ever invoked on open terms — and never swallowing concrete runtime faults like `DivisionByZero`!).
3. Add regression tests for `BrokenStorageType(.real)` (Tier 0 and Tier 1), `LiePos(1)`, and `bad_req(0)` (`requires (10 / d) == 5`), plus positive controls (`BrokenStorageType(.integer)` -> `4`, `bad_req(2)` -> `42`).
