# Issue 0045: Temporary Rvalue Projection & `'tag_name` Leak `Drop` and Erase `Linear`, `defer` Drops `Linear`, and Compound Assignment Evaluates LHS Twice

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)
- **Severity**: Critical (Silent Resource Leaks on Every Temporary Rvalue Field/Tag Access, Safe `Linear` Destruction via Projection & `defer`, and Wrong Side-Effect Double Evaluation in `+=`)
- **Category**: Resource Cleanup (`affine_cleanup`) / Temporary Lifetimes / `defer` Parameter Verification / Compound Assignment (`AssignOp`)
- **Baseline Binary**: `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`
- **Sysroot**: `/home/fin/luna/tmp/formals/row-layout-consistency/library`
- **Repro Suite**: `/home/fin/luna/tmp/formals/deep-audit/batch_f6/` (`f6_1e`, `f6_2b`, `f6_3c`, `f6_4b`, `p6_1`, `p6_2`, `p6_6`, `p6_7`)

---

## 1. Summary

Three high-frequency language paths violate Flurry's resource-cleanup, linearity, and single-evaluation guarantees:

1. **Defect A — Projecting a field (`.id`) or `'tag_name` from ANY temporary rvalue silently leaks `Drop` and erases `Linear`**:
   - `let id = make(7, log.ref).id;` (`p6_1`), `take_i32(make(7, log.ref).id)` (`p6_6`), `true and (make(7, log.ref).id > 0)` (`f6_4b`), and `Status.ready(Trace { id: 7, log: log.ref })'tag_name` (`f6_1e`) all **never run `Trace.drop`** (`O0/O2: log == 0` instead of `7`/`10`), even though statement-discard `make(7, log.ref);` (`p6_7`) properly drops `Trace` (`log == 7`).
   - `make_tok().id` (`p6_2`) where `Tok` implements `Linear` passes `check` and **silently destroys `Tok` without `E7409`** (`O0/O2: rc=7`).
2. **Defect B — `defer` parameter types bypass `Linear` consumption checking**:
   `fn sink_defer(comptime b: bool, x: defer Pick(b)) -> i32 { 42 }` called with `Pick(true) == Tok` (`Linear`) passes `check` and **silently destroys `Tok`** (`O0/O2: rc=42`, zero `E7409`/`E2237` diagnostics).
3. **Defect C — Compound assignment (`+=`, `-=`, etc.) evaluates side-effecting LHS pointer/place expressions TWICE**:
   `bump_and_ptr(x.ref, cnt.ref).* += 32;` (`f6_3c`) executes `bump_and_ptr` **twice** (`cnt == 2`, returning `O0/O2: rc=242` instead of `142`). For stateful/indexing expressions such as `get_slot().* += 1` or `arr[next_i()].* += 1`, this silently reads from one location and writes to a different location.

---

## 2. Authoritative `docs/` Citations

- `docs/type/user-defined-types/enums.md` (L193):
  - "**临时 enum 的载荷仍按资源规则清理**，返回的字符串不依赖原对象存活。"
- `docs/functions/inline-and-quote.md` (L425):
  - "例如将工厂结果的标量字段传给函数时，取得字段不意味着立即清理其父对象：后续实参和 callee 仍按普通调用顺序执行，**临时父对象随后在所属表达式边界清理**。"
- `docs/resource-management/once-clone-copy.md` (§Linear, L108–L111):
  - `Linear` values must be consumed exactly once; projecting a scalar field from a temporary `Linear` struct cannot silently discard the remaining linear obligation; instantiating a `defer` parameter with a `Linear` type must enforce linear consumption in the instantiated body.
- `docs/resource-management/drop-elaboration.md` & `docs/functions/calls-and-returns.md`:
  - Compound assignment evaluates its target place/pointer expression **once**, reads through it, applies the operator, and writes back to the same location.

---

## 3. Minimal Reproducers & Experimental Matrix

### Repro A1: Temporary Rvalue Field Projection Leaks `Drop` (`p6_1_temp_rvalue_field_drop.fl`)

```flurry
struct Trace { id: i32, log: *i32 }
impl Drop for Trace {
    fn drop(*self) {
        let cur = self.log.*.*;
        self.log.*.* = cur + self.id.*;
    }
}
fn make(id: i32, log: *i32) -> Trace { Trace { id: id, log: log } }

fn main() -> i32 {
    var log = 0i32;
    let id = make(7, log.ref).id;
    id * 10 + log
}
```
- **Expected**: `77` (`id=7, log=7`). **Actual**: `O0/O2: 70` (`log == 0`, `Trace` leaked!).

### Repro A2: Temporary Rvalue Field Projection Erases `Linear` (`p6_2_temp_rvalue_linear_field.fl`)

```flurry
struct Tok { id: i32 }
impl Linear for Tok {}
fn make_tok() -> Tok { Tok { id: 7 } }

fn main() -> i32 {
    make_tok().id
}
```
- **Expected**: `E7409`. **Actual**: `CHECK OK`, `O0/O2: 7`!

### Repro B: `defer` Parameter Silently Drops `Linear` (`f6_2b_defer_linear_drop.fl`)

```flurry
struct Tok { id: i32 }
impl Linear for Tok {}
comptime fn Pick(b: bool) -> Type { if b { Tok } else { i32 } }

fn sink_defer(comptime b: bool, x: defer Pick(b)) -> i32 { 42 }

fn main() -> i32 {
    sink_defer(true, Tok { id: 7 })
}
```

### Repro C: Compound Assignment Evaluates LHS Twice (`f6_3c_assign_op_deref_eval_once.fl`)

```flurry
fn bump_and_ptr(p: *i32, cnt: *i32) -> *i32 {
    cnt.* = cnt.* + 1;
    p
}

fn main() -> i32 {
    var x = 10i32;
    var cnt = 0i32;
    bump_and_ptr(x.ref, cnt.ref).* += 32;
    cnt * 100 + x
}
```
- **Expected**: `142` (`cnt == 1, x == 42`). **Actual**: `O0/O2: 242` (`cnt == 2`!).

### Experimental Matrix

| Case | Description | Expected | Actual `check` | O0 Exit | O2 Exit |
|---|---|---|---|---|---|
| `p6_1` | `let id = make(7, log.ref).id;` | `77` (`log=7`) | PASS | **`70` (LEAK!)** | **`70` (LEAK!)** |
| `p6_6` | `take_i32(make(7, log.ref).id)` | `77` (`log=7`) | PASS | **`70` (LEAK!)** | **`70` (LEAK!)** |
| `f6_4b` | `true and (make(7, log.ref).id > 0)` + `or` | `10` (`7 + 3`) | PASS | **`0` (BOTH LEAKED!)** | **`0` (BOTH LEAKED!)** |
| `f6_1e` | `Status.ready(Trace { id: 7, ... })'tag_name` | `7` (`log=7`) | PASS | **`0` (LEAK!)** | **`0` (LEAK!)** |
| `p6_2` | `make_tok().id` (`Linear` temp projection) | Reject `E7409` | **PASS (bug)** | `7` (`Tok` erased!) | `7` |
| `f6_2b` | `sink_defer(true, Tok { id: 7 })` (`defer` param) | Reject `E7409` / `E2237` | **PASS (bug)** | `42` (`Tok` erased!) | `42` |
| `f6_3c` | `bump_and_ptr(x.ref, cnt.ref).* += 32;` | `142` (`cnt=1, x=42`) | PASS | **`242` (`cnt=2`!)** | **`242` (`cnt=2`!)** |
| Control `p6_7` | `make(7, log.ref);` (statement discard) | `7` | PASS | `7` (correct) | `7` |
| Control `f6_1c` | Grouped enum `.network => 10` on `Trace` | `17` (`10 + 7`) | PASS | `17` (correct) | `17` |
| Control `f6_1d` | Grouped enum `.network => 10` on `Linear` `Tok` | Reject `E7409` | **REJECT `E7409`** (correct) | N/A | N/A |

---

## 4. Exact Compiler Root Causes

1. **Defect A (Temporary rvalue projection / `'tag_name` cleanup & linearity missing)**:
   - `compiler/fcu_verify/src/affine_cleanup.rs:1396-1420` (`ExprView::Field` / `AnonField` / `NamedField`, plus `TagName`): when `value` is NOT `ExprView::Local(local)` (i.e. `value` is a temporary rvalue such as a `Call`, `StructLit`, or `EnumLit`), `affine_cleanup` recurses via `self.check_expr(state, value)` and returns `None` without:
     - rejecting `is_linear(value_ty)` (`E7409`) when a temporary `Linear` aggregate is discarded after projecting a non-linear field;
     - registering a temporary drop cleanup site (`CleanupAction::DropTemp` / materializing the temporary into a synthetic local at expression boundary) when `needs_drop(value_ty)` is true (dropping unmoved fields/payload at the enclosing statement/expression boundary, respecting `and`/`or` short-circuiting so an unevaluated branch never drops an unconstructed temporary!).
2. **Defect B (`defer` parameter linearity skipped)**:
   - When elaborating `sink_defer(comptime b: bool, x: defer Pick(b))`, `x` is initially elaborated with `TermId::ANY_TYPE` before `Pick(b)` is instantiated, and the instantiated specialization (`Pick(true) = Tok`) is not re-verified by `affine_cleanup` (or checked at call-site specialization) for `Linear` consumption of `x`.
3. **Defect C (`elaborate_assign_op_expr` elaborates `lhs` twice)**:
   - `compiler/fcu_elab/src/exprs.rs:18756` elaborates `lhs` once via `elaborate_expr(exec, elab, file, lhs, None)` to produce `lhs_e` for the binary op `lhs_e + rhs_e`, and then passes the original HIR `lhs` AST node AGAIN to `elaborate_assign_target(...)`! For `Deref(ptr_expr)` or indexed/projected expressions with side effects, `ptr_expr` / index expressions are emitted and executed twice. The fix is to evaluate the target pointer/place address once into a fresh synthetic local `tmp_ptr`, read `tmp_ptr.*`, compute the binary op, and write back to `tmp_ptr.*`.

---

## 5. Acceptance Criteria

1. Temporary rvalue field projections (`p6_1`, `p6_6`, `f6_4b`) and `'tag_name` (`f6_1e`) drop the temporary owner cleanly at the enclosing expression boundary (respecting `and`/`or` short-circuiting), returning `77`, `77`, `10`, and `7` at both O0 and O2.
2. Projecting a field from a temporary `Linear` value (`p6_2`: `make_tok().id`) and passing a `Linear` value into an unconsumed `defer` parameter (`f6_2b`) are statically rejected with `E7409` / `E2237`.
3. Compound assignment (`f6_3c`: `bump_and_ptr(x.ref, cnt.ref).* += 32;`) evaluates the target pointer/index expression strictly once (`cnt == 1`, returning `142` at O0 and O2).
