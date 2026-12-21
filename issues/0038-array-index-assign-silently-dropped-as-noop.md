# Issue 0038 · 数组索引赋值 `a[i] = val` 未报错且在代码生成阶段被静默丢弃为空操作（No-Op）

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 严重度：High（Silent Miscompilation / No-Op Assignment）。** 在 Flurry 中，`a[i]` 的索引协议返回元素指针 `*T`（正常写入写作 `a[i].* = val`）。当用户在代码中直接书写 `a[0] = 99i32;`（包括越界下标 `a[1000000] = 99i32;`）时，编译器前端 `check` **零报错通过**，但在降码/代码生成阶段**将整条赋值语句静默丢弃，未生成任何存储或越界检查指令**，导致数组元素保持原值且毫无预警。

## 最小原生复现

```flurry
fn main() -> i32 {
    var a = [10i32, 20i32];
    a[0] = 99i32;
    a[0].*
}
```

- **规范预期**：
  - 若 `a[i]` 结果为不可赋值的右值指针 `*i32`，前端 `check` 必须明确报类型/左值错误（并提示写作 `a[0].* = 99i32;`）；
  - 或者若语言允许 `a[i] = val` 作为索引赋值语法糖，则必须实际写入 `99` 并执行边界检查（`a[0].* == 99`，`a[5] = 99` 触发越界 trap）。
  - 绝不允许 `check` 静默接受、运行期却什么都不做！
- **实际结果**：`luna check` 退出 **0**；O0 与 O2 构建并运行均返回 **10**（`a[0] = 99i32;` 完全未执行）。
- **O0 LLVM IR 证据**（对循环内 `a[i] = 99i32;`）：
  ```llvm
  if_else_3:                                        ; preds = %loop_hdr_0
    br label %if_merge_4
  if_merge_4:                                       ; preds = %if_else_3
    %load_21 = load i64, ptr %local_2, align 8
    %ibin2 = add i64 %load_21, 1
    store i64 %ibin2, ptr %local_2, align 8
  ```
  循环体中的 `a[i] = 99i32;` 甚至没有生成任何 `Index` 求值、边界检查或 `store` 指令，被彻底静默吞掉；`a[1000000] = 99i32;` 同样返回 `10` 而非报错或 trap。

## 对照总结

| 用例 | 写法 | 预期 | 实际 `check` | O0 / O2 |
|---|---|---|---|---|
| 越界读（对照） | `a[5].*` | 越界 trap（`-4`） | 通过 | `-4` / `-4` |
| **合法下标缺 `.*` 赋值** | `var a = [10, 20]; a[0] = 99; a[0].*` | 静态报错（非合法赋值目标）或写入 `99` | **误收** | **`10` / `10`（静默空操作）** |
| **越界下标缺 `.*` 赋值** | `a[1000000] = 99; a[0].*` | 静态报错或越界 trap | **误收** | **`10` / `10`（静默空操作）** |

## 实现线索

在 `compiler/fcu_elab/src/exprs.rs` 处理赋值语句 `lhs = rhs` 时，若 `lhs` 为索引表达式（非 `Local` / `Field` / `Deref` 合法赋值左值且非 `BitVec` 位赋值），elaboration 未报错也未降级为对返回指针的解引用写入，而是退化为空单元表达式 / 丢弃节点，导致后端直接跳过。

**验收条件**：
- 对非法左值赋值（包括返回右值 `*T` 的 `a[i] = val`，除非按正式规范显式降级为受边界检查的 `a[i].* = val`）在 `check` 阶段立即报错并给出清晰诊断提示；
- 绝不允许任何赋值语句在通过 `check` 后被静默编译为无副作用空操作。

## 复现环境

2026-12-13，Linux x86_64。基准二进制 `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`（SHA-256 `2a9adce107de7e976e10bbcc5d48ec8192225d62101f3fdf0c747ec80e19e307`），配套干净 sysroot `/home/fin/luna/tmp/formals/row-layout-consistency/library`。以 `check`、`build --opt-level 0/2` 及 `dump --emit llvm --opt-level 0` 实测确认。
