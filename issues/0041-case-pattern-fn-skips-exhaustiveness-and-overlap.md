# Issue 0041: `case` Pattern-Functions Skip Exhaustiveness & Overlap Checking, Trapping at Runtime (`SIGILL -4`)

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)
- **Severity**: High (Missing Static Exhaustiveness Check -> Runtime `SIGILL` Trap & Order-Dependent Overlapping Dispatch)
- **Category**: Pattern Matching / Function-Level Pattern Dispatch (`case`)
- **Baseline Binary**: `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`
- **Sysroot**: `/home/fin/luna/tmp/formals/row-layout-consistency/library`
- **Repro Suite**: `/home/fin/luna/tmp/formals/deep-audit/batch_f3/` (`f3_3a`, `f3_3b`, `f3_3c`, `f3_3d`)

---

## 1. Summary

Function-level pattern definitions (`fn f(case ...)` / open-in-package pattern dispatch) pass `check_exhaustive = false` to `compile_match_plan_opts` in `compiler/fcu_elab/src/executor.rs:2001-2009`, and perform no overlap/disjointness checking across arms:

1. **Non-exhaustive single-parameter `case` functions compile cleanly and trap at runtime (`SIGILL -4`)**:
   Missing `.blue` on `enum Color { red, green, blue }` passes `luna check` and lowers the fallthrough to `%match_trap_4`, crashing with `SIGILL (-4)` at both O0 and O2.
2. **Non-exhaustive multi-parameter `case` functions (exact rejection example from `docs/functions/pattern-functions.md#L151`) compile cleanly and trap (`SIGILL -4`)**:
   Omitting `(case first?, case second?)` on `fn smaller(a: ?i32, b: ?i32) -> i32` passes `luna check` and crashes with `SIGILL (-4)` at both O0 and O2.
3. **Overlapping `case` arms silently depend on textual declaration order**:
   Declaring `fn pick(case _) -> i32 { 99 }` before `fn pick(case v?) -> i32 { v }` passes `luna check` with zero errors or warnings and silently shadows `case v?`, returning `99` — violating `docs/functions/pattern-functions.md#L34` ("文件扫描次序不提供程序可以依赖的模式优先级").

---

## 2. Authoritative `docs/` Citations

- `docs/functions/pattern-functions.md` (§正式定义, L28, L34, L151, L217, L224):
  - L28: "多参数分支匹配的是一组输入的组合。一个参数位置上的模式覆盖了其整个类型，不意味着整组组合已经覆盖所有调用。"
  - L34: "**文件扫描次序不提供程序可以依赖的模式优先级。** 下面的例子使用互斥且完整的输入分区，不依赖重叠分支的选择。"
  - L151: "删去最后一个分支会留下‘两者都存在’的未覆盖输入。"
  - L224: "诊断应分别指出：……**输入组合未覆盖**……不能以文件枚举顺序代替未交付的分派依据。"

---

## 3. Minimal Reproducers & Experimental Matrix

### Repro 1: Non-Exhaustive Single-Param `case` fn (`f3_3a_case_non_exhaustive_enum.fl`)

```flurry
enum Color { red, green, blue }

fn code(c: Color) -> i32;
fn code(case .red) -> i32 { 1 }
fn code(case .green) -> i32 { 2 }

fn main() -> i32 {
    code(Color.blue)
}
```

### Repro 2: Non-Exhaustive Multi-Param `case` fn (`f3_3b_case_non_exhaustive_2d.fl`)

```flurry
fn smaller(a: ?i32, b: ?i32) -> i32;
fn smaller(case null, case null) -> i32 { 10 }
fn smaller(case x?, case null) -> i32 { x }
fn smaller(case null, case y?) -> i32 { y }

fn main() -> i32 {
    smaller(7, 9)
}
```

### Repro 3: Overlapping `case` Arms Depend on Textual Order (`f3_3c_case_overlap_order.fl`)

```flurry
fn pick(x: ?i32) -> i32;
fn pick(case _) -> i32 { 99 }
fn pick(case v?) -> i32 { v }

fn main() -> i32 {
    pick(7)
}
```

### Experimental Matrix

| Case | Description | Expected | Actual `check` | O0 Exit | O2 Exit |
|---|---|---|---|---|---|
| `f3_3a` | `enum Color` missing `.blue` | Compile error (`E2301` non-exhaustive) | **PASS (bug)** | **-4 (SIGILL)** | **-4 (SIGILL)** |
| `f3_3b` | `(?i32, ?i32)` missing `(x?, y?)` | Compile error (`E2301` non-exhaustive) | **PASS (bug)** | **-4 (SIGILL)** | **-4 (SIGILL)** |
| `f3_3c` | Overlapping `case _` + `case v?` | Compile error (overlapping / unreachable `case` arm) | **PASS (bug)** | `99` (order-dependent!) | `99` |
| Control `f1_4c` | `pub fn leak(case ...)` returning `local.ref` | Reject `E7306` | **REJECT `E7306`** (correct) | N/A | N/A |
| Control `f1_4d` | `case .one(t)` discarding `Linear` `Tok` | Reject `E7409` | **REJECT `E7409`** (correct) | N/A | N/A |

---

## 4. LLVM IR Evidence (`f3_3a_case_non_exhaustive_enum.fl`, `--opt-level 0`)

```llvm
define fastcc i32 @_FL3FP30_f3_3a_case_non_exhaustive_enumN4_codeG0_... (i8 %0) #0 {
entry:
  %local_0 = alloca i8, align 1
  store i8 %0, ptr %local_0, align 1
  %load_0 = load i8, ptr %local_0, align 1
  br label %arm_test_1
...
arm_test_2:
  %ev_eq1 = icmp eq i8 %load_0, 1
  br i1 %ev_eq1, label %ev_ok_5, label %match_trap_4   ; <-- missing .blue falls straight into trap!
```

---

## 5. Exact Compiler Root Cause

- `compiler/fcu_elab/src/executor.rs:2001-2009` (`elaborate_case_arm_fn_declaration_body`):
  ```rust
  let match_plan = crate::patterns::compile_match_plan_opts(
      self,
      &mut elab,
      scrut_ty,
      pa_arms,
      &[],
      item.span,
      false,   // <-- `check_exhaustive` hardcoded to `false`!
  );
  ```
- Because `check_exhaustive` is passed as `false`, `compile_match_plan_opts` (`compiler/fcu_elab/src/patterns.rs:2128-2139`) skips the `!output.is_exhaustive` diagnostic completely!
- Additionally, because `case` arms of an open-in-package function can be scattered across files/positions (`docs/functions/pattern-functions.md#L34`), `elaborate_case_arm_fn_declaration_body` must also reject pairwise overlapping / shadowed arms (rather than silently using vector order as dispatch priority).

---

## 6. Acceptance Criteria

1. `elaborate_case_arm_fn_declaration_body` passes `check_exhaustive = true` so non-exhaustive single- and multi-parameter `case` pattern-functions fail `check` with `E2301` reporting the uncovered witness (e.g., `.blue`, `(_?, _?)`).
2. Pairwise overlapping / unreachable `case` arms (such as `case _` combined with `case v?`) are statically rejected rather than silently relying on file/declaration order.
3. Disjoint exhaustive single- and multi-parameter `case` functions (including all positive examples from `docs/functions/pattern-functions.md`) continue to compile and execute identically at O0 and O2.
