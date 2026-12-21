# Issue 0116: Coercing Contract-Bearing `verified fn` / `fn` (`where requires ...`) to Plain Function Pointer `fn(...) -> ...` Silently Strips Preconditions (`docs/traits/declarations.md:74`)

- **Severity**: High / Critical (Contract Soundness — strips `requires` preconditions on `verified fn` and `fn` when coerced to plain callable `fn(...) -> ...`, directly violating `docs/traits/declarations.md:74`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open on `dev@84a05d05` and verified open on `luna-s1-w34` (`sound/fixes@24530a89`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs` (function-value elaboration `ExprView::Function` / coercion to `TermData::Function` does not reject functions carrying non-empty `requires` program contracts)

## Authoritative Specification

- `docs/traits/declarations.md:74`:
  > "当前普通 callable 尚不能承载程序契约时，带程序契约的 trait 方法值明确拒绝转换，不能退化为实现函数来绕过接口要求。"
- `docs/resource-management/contracts-and-verification.md:62, 70`:
  > "`asserts`、`requires`、`ensures` 与不变量等契约检查不属于 debug-only `assumes`，不因 release 构建模式而被省略。"
  > "一个安全调用需要知道入口条件、调用会做什么，以及各条返回路径留下什么。"

## Minimal Self-Contained Repros

### Repro A — Coercing `verified fn` with `requires b != 0u32` to `fn(u32, u32) -> u32` (`v1_fnptr_strips_requires.fl`)

```flurry
verified fn safe_div(a: u32, b: u32) -> u32
where requires b != 0u32
{
    a / b
}

pub fn main() -> i32 {
    let f: fn(u32, u32) -> u32 = safe_div;
    f(42u32, 0u32).as(i32)
}
```

### Repro B — Passing `verified fn` directly to higher-order `apply(only_pos, 0u32)` (`v3_verified_fn_indirect_closure.fl`)

```flurry
verified fn only_pos(x: u32) -> u32
where requires x > 0u32
{
    100u32 / x
}
fn apply(f: fn(u32) -> u32, v: u32) -> u32 { f(v) }

pub fn main() -> i32 {
    apply(only_pos, 0u32).as(i32)
}
```

## Expected vs Actual Output

- **Expected**: `luna check` MUST reject coercing `safe_div` / `only_pos` / `unchecked_div` (which carry runtime `requires` preconditions) to an uncontracted plain `fn(...) -> ...` function pointer (unless and until callable types carry contract clauses).
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` = `luna-s1-w34`, `--sysroot tmp/formals/deep-audit/library-s1-w34`):
  - `v1_fnptr_strips_requires.fl`: `luna check` **exit 0**; O0 exit **`-4` (`SIGILL`)** | O2 exit **`-4` (`SIGILL`)** (`safe_div` called with `b == 0` violating `requires b != 0u32`!)
  - `v2_req_fnptr_elision_ub.fl`: `luna check` **exit 0**; O0 exit **`-4`** | O2 exit **`-4`**
  - `v3_verified_fn_indirect_closure.fl`: `luna check` **exit 0**; O0 exit **`-4`** | O2 exit **`-4`**
  - (Note: once `verified fn` / `requires`-based trap elision is enabled in `flow_elisions`, stripping `requires` via `fn` pointer coercion will escalate directly from `SIGILL` trap to raw LLVM `udiv`/`sdiv` UB!)
  - Formal Z3 proof in `tmp/formals/deep-audit/round-84a05d05/verify_w18_soundness.py` (T4 PASS).

## Root Cause Analysis

When elaborating a function reference `safe_div` / `only_pos` as a first-class `fn(...) -> ...` value (in variable initialization or call argument position), `fcu_elab` checks parameter/return types and purity/safety modifiers, but does NOT inspect whether the referenced declaration carries runtime `requires` contract clauses (program preconditions that a plain `fn` pointer type cannot represent or enforce at indirect call sites).

## Recommended Fix

In `compiler/fcu_elab/src/exprs.rs`, whenever a function or trait method declaration is coerced/converted into a first-class plain `fn(...) -> ...` callable value (as opposed to a direct call where `requires` obligations are checked at the call site):
- Check whether the declaration has any non-trivial runtime `requires` preconditions; if so, reject the conversion with a clear contract diagnostic citing that plain callable types cannot carry `requires` preconditions (matching `docs/traits/declarations.md:74`).
