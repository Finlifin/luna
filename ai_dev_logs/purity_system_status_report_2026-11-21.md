# 纯度系统（Purity System）现状调研报告（2026-11-21）

> 调研者：hydrogen（仅分析；依据 `docs/resource-management/runtime-purity.md`、`docs/comptime/purity-and-normal-form.md`、`compiler/program_verification/src/purity.rs`、`compiler/program_verification/src/purity/` 与 `compiler/elaboration/src/program/purity.rs` 核对）

## 1. 设计规范与实现总览

Flurry 的纯度系统分为**两条轨道**：
- **Comptime Pure（`pure comptime fn`）**：按 [`docs/comptime/purity-and-normal-form.md`](../docs/comptime/purity-and-normal-form.md) 为**开发者可信承诺**，编译器不对其实现体做静态纯度证明，用于支撑 `comptime_executor` 结果复用与范式声明契约。
- **Runtime Purity（`P0`–`P5` 六层模型）**：按 [`docs/resource-management/runtime-purity.md`](../docs/resource-management/runtime-purity.md) 划分六个保证层级（`P0 一般行为` → `P1 有界状态变更` → `P2 观测只读` → `P3 稳定观测` → `P4 值纯` → `P5 总值纯`）。

在编译器实现层（`compiler/program_verification/src/purity.rs` 约 5,700 行 + `purity/{defaults,observations,type_domains}.rs`），**目前已经实质性落地并强制检查的是 `P4` 与 `P3（+有限终止）` 两条验证通路**，而通用 `P0/P1/P2/P5` 分级摘要与后端优化消费尚未全面接通。

---

## 2. 已落地的核心能力

1. **Runtime `pure fn` 的 P4 值纯验证（`validate_runtime_promises`）**
   - 位置：`compiler/program_verification/src/purity.rs:691`
   - 能力：
     - **外部边界隔离**：拒绝未知函数调用、外部存储读写、不可追溯的外部副作用或未核算资源清理。
     - **私有局部可变性隐藏**：允许函数内部使用 `var`、局部指针写回（`let p = value.ref; p.* = ...`），只要不逃逸出计算边界，仍可判定为 P4。
     - **参数化递归与高阶回调**：按“函数 + 类型实参 + 已知回调环境（`CodeKey` / `BehaviorCode`）”区分检查义务，支持默认闭包、闭包工厂返回的嵌套捕获身份传递与同义务递归回边闭合（有深度与步数预算上限）。
     - **复用 `flow` 静态证明**：已在所有可达路径上由 `assumes` 静态证明不会失败的检查，不再破坏 P4。
     - **Witness 与残余双世界核验**：`elaboration/src/program/purity.rs:26-62` 的 `with_definition_bodies` 确保开放 witness 与闭合残余世界共享身份而不漏检。

2. **Runtime 默认实参与程序谓词的 P3 + 有限终止验证（`validate_defaults` / `validate_predicates`）**
   - 位置：`compiler/program_verification/src/purity/observations.rs:52`、`elaboration/src/program/purity.rs:70-94`
   - 能力：
     - 保留声明的 `ObservationScope`（类型形参与 `TypePredicate` 前提）与 `staged_parameters`；
     - 要求默认表达式与谓词同时满足 **P3 稳定观测**与**有限终止**（保守拒绝一切 P3 递归回边与无界循环）。

---

## 3. 尚未完成 / 已知缺口

| 项目 | 现状与位置 | 影响 |
| --- | --- | --- |
| **`P0` / `P1` / `P2` / `P5` 分级导出与优化消费** | 当前 `purity.rs` 内部仅区分 P3（带终止）与 P4（允许非终止），未向 IIR/LLVM 后端输出通用 P0–P5 行为摘要 | 无法直接支撑基于 P5 的循环外提（LICM）、基于 P3/P4 的跨调用 CSE/死调用消除等纯度驱动优化。 |
| **`P5` 总值纯与 `decreases` 终止证明** | `validate_predicates` 目前直接复用 `validate_defaults`（P3+终止），尚无完整的 `decreases` 度量与无 trap/挂起证明通路 | 带合理递归但可证明终止的 `spec fn` / `predicate` 仍会保守被拒。 |
| **P3 区间稳定与复杂别名分析** | 尚未实现跨可变对象/并发世代的显式区间范围稳定性证明 | 涉及指针/借用观察的默认表达式大多保守拒绝。 |
| **`static` 全局变量接入** | 新增 `static_def` 后，须在 `purity.rs` 中将 `static` 读写列为外部存储效应（禁止 P4、未证明初始化或可变读取禁止 P3） | 待 `static` 实现时同步补齐。 |
| **已知边缘 Bug（`issues/index.md:328-339`）** | `purity.rs` 在无 sysroot 裸环境下检查含 `comptime t: Type` 形参的默认实参时，误将仅在 comptime 存在的 `Type` 算作需运行时 `Copy` 清理的值，报错 `default expression requires P3` | Astra 已向 Neon 提交最小复现待修。 |
