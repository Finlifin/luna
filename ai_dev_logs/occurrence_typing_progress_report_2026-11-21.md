# Occurrence Typing（出现位置类型 / 分支事实）进度报告（2026-11-21）

> 调研者：hydrogen（仅分析；依据 `docs/type/propositional-constraints/occurrence-typing.md`、`compiler/elaboration/src/program/refinements.rs`、`refinements/match_evidence.rs`、`block_regions/{conditionals,when,logical,matches}.rs` 与 `program_verification/src/flow.rs` 核对）

## 1. 总体进度

Flurry 的 occurrence typing（分支流敏感类型与事实精化）**主干框架已落地并稳定运行**，覆盖类型级条件分支、`when`、短路逻辑、模式匹配与早退延续流；目前的主要缺口集中在 **PTC 尚未接入的原子类别**（如 `IntLe` 整数条件、`NotSized`、`PredicateCall`）以及 **运行时 `Any`/动态对象窄化**。

---

## 2. 已落地能力

### 2.1 条件分支与短路逻辑事实提取（`elaboration/src/program/refinements.rs`）
- **`condition_type_fact`（NIR 表达式）与 `staged_condition_fact`（HIR 混合条件）**：
  - 支持从 `if` / `else`、`when`、`and` / `or` 短路右操作数（含混合普通 `bool` 与类型条件，如 `active and (T :- Ready)`）、`not` 取反中提取正/负分支事实。
  - 已支持的原子事实：**`TypeEqual`（`T == U` / `T != U`）**、**`TypeKind`（`is_tuple` / `is_struct` / `is_enum` / `is_newtype` 等）**、**`Trait`（`T :- Trait`）**，以及它们的 `And`/`Or`/`Not` 组合。
- **作用域隔离（`TypeConditionScope`）**：
  - 在 `block_regions/{conditionals,when,logical,matches}.rs` 中，进入分支前保存父 `ptc::Context` 并 `assume(fact)`，离开分支立即恢复父上下文，严防分支事实泄漏。

### 2.2 延续流（Continuation / Early-Exit）事实传播（`continuation_type_fact`）
- **早退传播**：`if cond { return ... }` 或 `Never` 分支退出时，自动将反事实（`!cond`）并入后续语句上下文。
- **多路汇合**：`If`（双非早退分支取 `Or` 析取）、`Match`（各非 `Never` 臂取 `Or` 析取）、`LetPattern`（模式 + guard 事实）、`Block`/`CallPreparation`（顺序合取）。
- **循环保守边界**：显式跳过 `Loop`（因为 `break` 出口不能无条件假设循环条件为假）。

### 2.3 模式匹配精化与写失效（`pattern_type_fact` & `refinements/match_evidence.rs`）
- 支持对 `K::TypeValue` 的 `match` 模式提取类型事实（`enter_matched_pattern_type_facts`）。
- 在 `match` guard 与模式匹配求值期间，通过 `invalidate_mutated_type_bindings` 追踪对局部变量的写入，自动杀死被修改绑定的旧类型事实，防止陈旧绑定保留到后续分支或汇合点。

### 2.4 运行时值层面精化（`program_verification/src/flow.rs`）
- 运行时 `?T`（存在/缺失）、`!E T`（成功/各错误分支）、整数边界（`DifferenceBounds`）与 `assumes` 事实已由 `flow` 沿控制流精确传播，并可反哺 `purity`（消去已证安全检查对 P4 的破坏）。

---

## 3. 尚未覆盖 / 待扩展边界

| 缺口项 | 现状与原因 | 影响示例 |
| --- | --- | --- |
| **整数比较（`IntLe`）未接入分支类型事实** | `condition_type_fact` / `staged_condition_fact` 未提取 `value > 0` 等数学整数比较（`ptc::Atom::IntLe` 尚未进入 `nir::TypePredicate`） | `occurrence-typing.md` 中的 `inline if value > 0 { checked_positive(value) }` 尚不能自动通过 PTC 证明 `where requires 0 < value`。 |
| **其余未实现 PTC 原子** | 缺乏 `NotSized`、`HasSlot`、`Qualified`、`PredicateCall`、`Matches`、`RowContains` 等独立 `ptc::Atom` | `Type.predicates.is_not_sized(T)` 或 `comptime predicate` 调用尚不能在 `if`/`when` 中自动提取为 PTC 分支事实。 |
| **结构/数组模式匹配提取参数** | 依赖于对应 normal-form/模式协议的 `HasHeadShape`（A06）与字段绑定在 PTC 中的进一步打通 | 复杂泛型结构匹配反推长度/元素类型（如 `Array<'u32, length>`）尚需对应理论支撑。 |
| **运行时动态 `Any` 窄化** | `TypeConditionScope` 仅处理编译期不可变类型观察，不对运行时 `Any` 盒子做动态 tag 到静态类型的自动窄化 | — |
