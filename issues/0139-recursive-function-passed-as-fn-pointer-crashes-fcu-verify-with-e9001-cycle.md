# Issue 0139: Recursive / Mutually Recursive Function Passed as `fn` Pointer Crashes Verification Driver with `error[E9001]: cyclic dependency detected`

- **Severity**: **High (Verification Driver Crash / False Reject on Valid Recursive Function-Pointer Programs)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` on `sound/fixes@f43fa7a2` (`luna-s1-w6`, `--sysroot library-s1-w6`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/provider.rs:1540–1556` (`collect_direct_callees`)
  - `compiler/fcu_verify/src/scc.rs:83–105` (Tarjan private-SCC discovery)

## Authoritative `docs/` Citations
- `docs/functions/index.md` & `docs/compilation/fcu-architecture/02-fcu-and-concurrency.md`: First-class function values (`fn(T) -> R`) may freely reference the enclosing function or mutually recursive sibling functions in the same module (e.g., passing `fact` or `fb` to a higher-order helper `apply(f: fn(i32) -> i32, x: i32)`). The FCU verification driver MUST handle such references via its private SCC fixed-point coordinator without triggering an internal `E9001` query-cycle abort.

## Summary
Any same-module recursive or mutually recursive private function that passes itself (or its mutual partner) as a function pointer value (`apply(fact, n - 1)` or `apply(fb, n - 1)` / `apply(fa, n - 1)`) crashes `luna check` with an internal query-cycle error:
```text
error[E9001]: cyclic dependency detected: (fn-verify 17766) -> (fn-verify 17766)
```
This happens because:
1. `collect_direct_callees` (`compiler/fcu_verify/src/provider.rs:1540–1556`) ONLY inspects `ExprView::Call { callee, .. } | ExprView::CallSimple { callee, .. }`, ignoring function references (`ExprView::DeclRef` / `ExprView::FnRef`) passed as arguments or stored in values.
2. As a result, `discover_private_scc` (`compiler/fcu_verify/src/scc.rs:83`) does NOT see the edge `fact -> fact` (or `fa -> fb -> fa`), so `fact` (or `{fa, fb}`) is NOT verified inside a private SCC fixed-point coordinator.
3. During `memory_effects.rs` (`callable_borrows_of_expr` / `check_no_borrowing_callable_escape`), inspecting the `fn` argument `fact` (or `fb`) queries `oracle.callee_contract(decl)` -> `fn_verify(fact)` directly on the FCU query engine, causing an immediate self-cycle / mutual-cycle `E9001` crash!

## Minimal Self-Contained Repros

### Repro 1: Valid Terminating Recursive Function Passed as `fn` Pointer (`t_valid_rec_fn_ptr_e9001.fl`)
```flurry
fn apply(f: fn(i32) -> i32, x: i32) -> i32 { f(x) }

fn fact(n: i32) -> i32 {
    if n <= 1 { 1 } else { n * apply(fact, n - 1) }
}

fn main() -> i32 { fact(5) }
```

### Repro 2: Valid Terminating Mutually Recursive Functions Passed as `fn` Pointers (`x1_mutual_rec_fn_ptr.fl`)
```flurry
fn apply(f: fn(i32) -> i32, x: i32) -> i32 { f(x) }
fn fa(n: i32) -> i32 { if n <= 0 { 0 } else { apply(fb, n - 1) } }
fn fb(n: i32) -> i32 { if n <= 0 { 0 } else { apply(fa, n - 1) } }
fn main() -> i32 { fa(4) }
```

## Exact Expected vs Actual Output
Commands run against `tmp/formals/deep-audit/luna-current` (`luna-s1-w6`, `sound/fixes@f43fa7a2`) with `--sysroot tmp/formals/deep-audit/library-s1-w6 --cache-dir tmp/formals/deep-audit/cache-s1-w6`:
- **Expected**:
  - `t_valid_rec_fn_ptr_e9001.fl`: `luna check` exits `0`; running binary exits `120`.
  - `x1_mutual_rec_fn_ptr.fl`: `luna check` exits `0`; running binary exits `0`.
- **Actual**:
  - `t_valid_rec_fn_ptr_e9001.fl`: `luna check` exits `1` with:
    ```text
    error[E9001]: cyclic dependency detected: (fn-verify 17766) -> (fn-verify 17766)
      note: in `t_valid_rec_fn_ptr_e9001.fact`
    ```
  - `x1_mutual_rec_fn_ptr.fl`: `luna check` exits `1` with:
    ```text
    error[E9001]: cyclic dependency detected: (fn-verify 17766) -> (fn-verify 17767) -> (fn-verify 17766)
      note: in `x1_mutual_rec_fn_ptr.fa`
    ```

## Formal Verification (Z3)
Modeled in `tmp/formals/deep-audit/round-84a05d05/w30/verify_w30_soundness.py`:
- `0139 FnRef self/mutual cycle omitted from SCC -> E9001 crash`: **SAT**.
- `0139 Fixed SCC including DeclRef/FnRef edges eliminates E9001 cycle crash`: **UNSAT**.

## Root Cause & Recommended Fix
In `compiler/fcu_verify/src/provider.rs:1540–1556` (`collect_direct_callees`, or a dedicated `collect_verify_dep_callees` used by `scc.rs:83`):
- In addition to `ExprView::Call { callee, .. } | ExprView::CallSimple { callee, .. }`, collect every referenced function `DeclId` from `ExprView::DeclRef` / `ExprView::FnRef` (any expression node whose `extract_direct_callee_decl` returns `Some(decl)` for a `DeclKind::Function`) that `memory_effects.rs` may query via `oracle.callee_contract(decl)`.
- Also ensure `oracle.callee_contract(self_decl)` inside `memory_effects.rs` short-circuits to the in-progress SCC draft / self signature rather than re-entering the query engine when `decl == self.body.header.decl`!
