# Issue 0140: `verified fn` Never Checks Callee `requires` Preconditions (Neither Statically Nor at Runtime), Silently Breaking `ensures` and Allowing Runtime Traps (`SIGILL`)

- **Severity**: **High (Program-Verification Soundness Violation of `docs/program-verification/safety.md:71–75`)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` on `sound/fixes@f43fa7a2` (`luna-s1-w6`, `--sysroot library-s1-w6`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/flow_behavior.rs` (`ExprView::Call` / `CallSimple` omits checking callee `requires` preconditions against the caller's `ArithEnv`!)
  - `compiler/fcu_iir/src/lower.rs` (safe/unverified callers calling a function with `requires` emit no runtime precondition guard either)

## Authoritative `docs/` Citations
- `docs/program-verification/safety.md:61, 71–75`:
  - *"调用方依照声明契约检查入口及后续操作；相关实现证明失败时，不得交付依赖它的程序。"*
  - Call matrix:
    - `safe → verified`: *"✓（兑现入口契约并保留实现证明依赖）"*
    - `verified → safe`: *"✓（需证明调用满足前置条件）"*
    - `verified → verified`: *"✓"* (callee `requires` MUST be statically discharged at the call site!)

## Summary
While `fcu_verify/src/flow_behavior.rs` soundly verifies intra-procedural `asserts`, `ensures`, `decreases`, and division-by-zero / `INT_MIN / -1` (`E7503`/`E7504`) inside a `verified fn` **assuming** the callee's own `requires` clauses hold at entry, **callee `requires` preconditions are NEVER checked at call sites — not even when a `verified fn` calls another `verified fn` with a blatantly false constant argument!**

This breaks `verified fn`'s core contract in two ways:
1. **Silent `requires` & `ensures` violation (`t_ver_callee_requires_violated.fl`)**:
   ```flurry
   verified fn need_pos(x: i32) -> result: i32
   where
       requires x > 0,
       ensures result > 0,
   {
       x
   }
   verified fn bad_caller() -> i32 { need_pos(-5) }
   ```
   `luna check` exits **`0`** (zero diagnostics!), and running the binary executes `need_pos(-5)` returning **`-5` (`251`)** — violating BOTH `requires x > 0` AND `ensures result > 0` with zero error and zero runtime trap!
2. **`verified fn` crashes at runtime with `SIGILL` (`-4`) (`r1_div_pos_zero.fl`, `r5_verified_oob_direct.fl`)**:
   - `verified fn div_pos(x: i32) -> i32 where requires x > 0 { 100 / x }` passes `E7503` because it assumes `requires x > 0`.
   - `verified fn caller() -> i32 { div_pos(0) }` passes `luna check` with **exit `0`** and **crashes with `SIGILL` (`-4`)** at runtime!
   - Likewise, `verified fn get_unchecked(arr: *Array<i32, 4>, i: usize) -> i32 { arr[i].* }` (calling `Array.index` whose bounds check fails for `i = 1000000usize`) passes `luna check` with **exit `0`** and crashes with **`SIGILL` (`-4`)** at runtime!
   - And `verified fn inf_rec(n: i32) -> i32 { inf_rec(n + 1) }` / `verified fn inf_while(n: i32) -> i32 { var i = n; while i > 0 { i = i + 1; } i }` (unbounded recursion / loop without `decreases`) pass `luna check` with **exit `0`**.

## Minimal Self-Contained Repros

### Repro 1: `verified fn` Violates Callee `requires x > 0` and Returns `-5` Despite `ensures result > 0` (`t_ver_callee_requires_violated.fl`)
```flurry
verified fn need_pos(x: i32) -> result: i32
where
    requires x > 0,
    ensures result > 0,
{
    x
}

verified fn bad_caller() -> i32 {
    need_pos(-5)
}

fn main() -> i32 { bad_caller() }
```

### Repro 2: `verified fn` Calls `div_pos(0)` and Crashes at Runtime with `SIGILL` (`r1_div_pos_zero.fl`)
```flurry
verified fn div_pos(x: i32) -> i32 where requires x > 0 {
    100 / x
}

verified fn caller() -> i32 {
    div_pos(0)
}

fn main() -> i32 {
    let _ = caller();
    42
}
```

### Repro 3: `verified fn` Indexes `Array` Out-of-Bounds Without Static Bounds Proof (`r5_verified_oob_direct.fl`)
```flurry
verified fn get_unchecked(arr: *Array<i32, 4>, i: usize) -> i32 {
    arr[i].*
}

fn main() -> i32 {
    var arr = [10, 20, 30, 40];
    get_unchecked(arr.ref, 1000000usize)
}
```

## Exact Expected vs Actual Output
Commands run against `tmp/formals/deep-audit/luna-current` (`luna-s1-w6`, `sound/fixes@f43fa7a2`) with `--sysroot tmp/formals/deep-audit/library-s1-w6 --cache-dir tmp/formals/deep-audit/cache-s1-w6`:

| Repro | Expected | Actual `check` | Actual `-O0` / `-O2` run |
|---|---|---|---|
| `t_ver_callee_requires_violated.fl` | `E7504` rejecting `need_pos(-5)` (precondition statically false!) | **exit 0** | **exit 251 (`-5`)** (violates `requires` & `ensures`!) |
| `r1_div_pos_zero.fl` | `E7504` rejecting `div_pos(0)` | **exit 0** | **exit -4 (`SIGILL`)** |
| `r5_verified_oob_direct.fl` | `E7504`/bounds error in `verified fn` | **exit 0** | **exit -4 (`SIGILL`)** |

## Formal Verification (Z3)
Modeled in `tmp/formals/deep-audit/round-84a05d05/w30/verify_w30_soundness.py`:
- `0140 Unchecked callee requires in verified fn breaks ensures/traps`: **SAT** (`x = -5`, `requires => ensures` holds, yet `ensures` is false!).
- `0140 Enforcing callee requires at verified call sites preserves ensures`: **UNSAT**.

## Root Cause & Recommended Fix
1. **`compiler/fcu_verify/src/flow_behavior.rs`**:
   - At every `ExprView::Call` / `CallSimple` to a callee with declared `requires` clauses: substitute the call's argument expressions (evaluating them in the caller's `ArithEnv`) into each callee `requires` predicate and check via `eval_bool_predicate`:
     - If statically **`Some(false)`**: emit `E7504` ("callee precondition `requires` statically evaluates to false") for ALL callers (both `safe` and `verified`)!
     - If **`None`** (unproven): in `SafetyLevel::Verified`, emit `E7504` ("verified function cannot prove callee precondition `requires`"); in `SafetyLevel::Safe`, mark `clears_no_trap = true` and require a runtime precondition guard (in `fcu_iir/src/lower.rs`, emit `if !req { trap(); }` at entry or call boundary for non-elided `requires` so `safe -> verified` actually enforces entry contracts per `safety.md:73`!).
   - Once callee `requires` is proven at call sites, `flow_behavior` can ALSO soundly import the callee's `ensures` into the caller's post-call `ArithEnv`!
2. **Array / Slice indexing & `verified fn` termination**:
   - Declare `requires index < N` on `Array<T, N>.index` (and enforce it via step 1!) so `verified fn` statically requires proving array bounds (and closes `r5_verified_oob_direct.fl` & `a6_closure_mut_array_oob.fl`).
   - Also check whether `verified fn` should require `decreases` on recursive functions / `while` loops per `docs/program-verification/safety.md` (currently `inf_rec` and `inf_while` pass `verified fn` without error).
