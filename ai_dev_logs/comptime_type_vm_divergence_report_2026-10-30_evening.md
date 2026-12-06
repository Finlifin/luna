# Flurry（`luna`）编译器与内置库实现—设计符合度晚间检查报告（2026-10-30 晚间版）

- **检查时间**：`2026-10-30 23:40 — 2026-10-31 01:40 CST`（晚间检查）
- **检查仓库与基线**：`/home/fin/luna`，分支 `dev`，主取证锚点 `eda1efb5`（并在第七章 `7.4` 节完整覆盖审计期间并发合入至最新 `HEAD` `62ebf424` 的 17 次提交及工作区在途快照；对比今日午间基线 `4119faeb` 与昨日基线 `2026-10-29`）
- **权威语义与架构依据**：作者已确认结论、现行正式设计文档 `docs/` 全集，以及 `AGENTS.md`（含今日晚间提交 `df044b80` 新增的“实施前明确在最终 Flurry 中的位置、禁止把临时载体或局部特判固化成语言规则”条款）
- **评估边界声明**：本报告严格保持纯客观取证评估定位，**仅核查并呈现当前编译器（`compiler/`）与内置包（`library/`）的真实实现同权威设计之间的对齐进展、实际运行机制与现存结构性偏离，不涉及任何改动设想或规划陈述**。

---

## 第一章：晚间基线概况、日间至晚间 44 次提交差分全貌与十二维符合度总表

### 1.1 过去 10 小时（`4119faeb..eda1efb5`）演进体量与投向分布

自今日午间评估基线 `4119faeb`（`2026-10-30 13:38`）至晚间检查点 `eda1efb5`（`2026-10-30 23:39`），`dev` 分支在约 10 小时内新增了 **44 次提交**，累计改动 **171 个文件，新增 16,508 行，删除 3,378 行**（净增 13,130 行；同时工作区存在未提交文档与局部改动，本次检查按只读原则原样保护）。

全仓 Rust 源码总规模从午间的 **695,544 行**增长至 **705,282 行**（其中 30 个 crate 的 `src/` 生产代码从 `345,181` 行增至 **`350,531` 行**，净增 `+5,350` 行；`tests/` 测试代码从 `350,363` 行增至 **`354,751` 行**，净增 `+4,388` 行）；`library/` 下六个内置包的 `.fl` 源码从 `3,676` 行增长至 **`3,911` 行**（净增 `+235` 行，全部集中在 `meta` 与 `build`）。

这 44 次提交在子系统上的真实投向高度集中于**四大局部战役**：

1. **字节码编译器（`comptime_compiler`）与字节码执行器（`comptime_interpretor::bytecode`）的大规模补漏（24 次提交）**：
   - `comptime_compiler/src/` 从午间的 `3,403` 行扩张至 **`4,679` 行**（`+1,276` 行，增幅 37.5%），字节码指令 `enum Op` 从 **71 条扩张至 103 条**；
   - 针对午间报告指出的 43 种未支持 `nir::ExprKind`，下午至晚间密集补齐了其中的 **28 种**——包括带捕获闭包构造（`5b0b5b07`）、`TraitMethod` 接口调用（`2ad01831`）、一等动态 Normal Form 可调用应用（`58f6bb5e`）、动态普通被调表达式（`08bbc132`）、动态声明实例（`1bf3ccab`）、`BitVec` 全部位切片/位拼接/位判等/位转换/位写回与带程序谓词循环（`7a0c654e`..`70fed744`）、动态 `BitVecType` 构造（`eefb650b`）、结构体与枚举反射观察及文本/符号字节查询（`b6740618`、`7ca124e0`）、定义构建发布 `BuildStruct`/`BuildEnum`（`502a2c0f`）、构建元数据读取 `BuildMetadata`（`cbc2388e`）、受检 `NewtypeConvert`（`1dd6ee45`）、整数转换标量路径（`8e4516a4`），以及顺序/事务分支/嵌套值结构/`Type` 结构模式匹配字节码降级（`25c464d5`..`ccc28432`）；
   - 同时引入了单解释器实例内的 `owned_invocation_code` 闭包/默认实参字节码复用（`60d54ea7`、`c35debad`），并将挂起字节码调用深度计数与宿主原生递归栈深度守卫做了分离（`7b5bebe6`）。

2. **移除 VM 运行期专用的 `Value::TypeList` 载体（3 次提交：`1857b865`、`bddd2ffe`、`88a1c7c6`）**：
   - 在 `comptime_interpretor` 内部删除了专门承载 `meta.List<Type>` 的 `Value::TypeList(Vec<Term>)` 枚举变体，使元素为 `Type` 的列表在虚拟机运行期统一使用普通 `Value::List { ty: Term, values: Vec<Value> }` 承载；
   - **但此项统一严格止步于虚拟机内部内存值**：在冻结为 `nir::Term` 的边界（`normal_terms.rs:285-305`），代码依然显式判断元素是否为 `Primitive::Type`，将 `List<Type>` 编码为 `Term::TypeListValue`，而将 `List<T != Type>` 继续伪装编码为 `Term::NominalValue`。

3. **无捕获具名函数身份作为 Normal Form 输入与跨作用域聚合结果恢复（6 次提交：`d8f4ab10`、`2e007cbc`、`e914b154`、`7e7cc8cb`、`54b27452`、`eda1efb5`）**：
   - `nir::normal_forms::supported_input_type_with_collections_in`（`normal_forms.rs:244-254`）新增放行了 `Term::Function`、`Term::ComptimeFunction`、`Term::NormalFormFunction`、`Term::UnsafeFunction` 四类可调用类型域作为 NF 参数输入；
   - 将 VM 中的 `Value::RuntimeFunction` 泛化重命名为阶段中立的 `Value::FunctionInstance { declaration, arguments }`（`comptime_interpretor/src/lib.rs:188-191`），并在 `elaboration/src/program/required/restore.rs`、`iir::CallableIdentity`（`iir/src/lib.rs:35-47, 116`）与 `type_resolution::dispatch::DeclarationWorld` 索引中打通了无捕获具名函数身份及聚合数据跨调用方抽象 `Type` 作用域的还原与保留（同步写入正式文档 `docs/functions/comptime_fn.md:1190-1213`）。

4. **依赖参数域（Completed Parameter Domains）向效应与 CMTT 局部入口延伸及 `meta` 数据方法扩充（11 次提交）**：
   - 将午间刚落地的依赖参数域分阶段升级补齐到了代数效应操作实例（`9a2afad2`）、CMTT 生成器输入与默认值（`30d5b9ad`）、预推断数据包（`e22603b9`）以及嵌套上下文部分结果传递（`b09107e7`）；
   - 在 `library/meta/` 中新增了任意精度 `Integer` 的欧几里得除法与 `gcd`/`lcm` 方法（`694b2d28`）、`List` 的 `dedup_by`/`is_sorted_by`（`362a91c9`）、`Object` 的 `slice`/`replace_range`（`b9aab821`、`5a23d5ea`）以及 `StructBuilder::from_object`（`ddc7f087`）。

---

### 1.2 全工作区 30 个编译器 Crate 与 6 个内置包晚间精确体量表

以下为 `HEAD = eda1efb5` 时各组件精确行数及日间增量对照：

| 组件 / Crate | `src/` 行数（晚间） | 较午间 `src/` 增量 | `tests/` 行数（晚间） | 在现行编译管线中的真实职责与架构状态 |
|---|---:|---:|---:|---|
| `lex` / `parse` / `ast` / `symbol` / `vfs` / `diagnostic` | 12,930 | 0 | 3,114 | 词法、语法解析与基础诊断；无 `lift` 语法，无构造宏与词法模板宏 |
| `hir` / `ast_lowering` / `resolve` | 17,531 | 0 | 5,469 | AST 降级、动态 `Definitions` 组装与名称解析；无任何变更 |
| `query` / `middle` / `interface` | 2,106 | 0 | 156 | 查询外壳层；全编译器仍仅有 **1 个** `hir_package` 查询，无增量依赖图 |
| `typeck` / `mir` / `mir_build` | 1,743 | 0 | 0 | 早期遗留空壳层，未承载现行核心主线 |
| `nir` | 24,633 | +300 | 20,532 | 核心类型与程序 IR；新增 `pattern_structure.rs`（245 行）与可调用 NF 输入证据校验，`Term` 仍维持 **44 变体**，`TypeCore`/`TypeInterner` 仍 **0 生产引用** |
| `type_resolution` | 13,491 | +478 | 13,290 | 合一、关联类型、调用推断与 `DeclarationWorld` 可调用证据索引；`NominalValue` 仍不可分解，`Tuple`/`List` 特判仍在 |
| `ptc` | 3,301 | **0** | 2,528 | 命题类型约束求解器；**全天 0 改动**，仍仅 4 类原子与无 CDCL 的朴素递归 DPLL |
| `elaboration` | 98,958 | +258 | 10,979 | 单体前端核心；补充了 `required/restore.rs` 作用域聚合/具名函数恢复、契约检查期分阶段输入与 CMTT/效应域升级，仍并存 **5 套**检查/求值机制 |
| `comptime_runtime` / `intrinsic` | 2,794 | 0 | 2,743 | 任意精度整数、十进制浮点、`BitVec`、`Object` 底层容器与标量 intrinsic 名单 |
| `comptime_compiler` | 4,679 | **+1,276** | 850 | `nir::Expr` 到线性槽位指令编译器；指令集扩至 **103 条 `Op`**，覆盖 **88 / 103** 种 `ExprKind`，但仍绕过 `IIR` 且保留内嵌 `Arc<Expr>` |
| `comptime_interpretor` | 45,147 | **+2,980** | 10,623 | 树遍历求值器与字节码分派器双轨混合体；内部移除了 `Value::TypeList`，但在 `self.graph.is_some()`（物化 `IIR`）时仍 **100% 禁用字节码** |
| `comptime_executor` | 258 | **0** | 429 | 纯 `Type` 结果缓存器；**全天 0 改动**，仍要求实参全为 `Sort::Type` 且 `set_scope` 整表清空 |
| `iir` / `materialization` | 18,068 | +104 | 2,723 | 单态实例封装与闭包展开；新增 `iir::CallableIdentity`，`FunctionInstance` 仍直接原样包裹 `nir::program::Function` |
| `verification_core` / `program_verification` | 75,336 | +4 | 5,014 | 仿射移动、`Copy`/`Drop` 与内存效应验证（`moves/effects.rs` 含未提交工作区改动） |
| `codegen` / `luna` | 29,556 | -50 | 276,301 | LLVM 后端与单二进制驱动；`luna/src/{invocation,memoization}.rs` 每次查询仍从零重建 `Interpreter` 世界并挂载运行时 `Copy`/`Drop` 指针回调 |
| **Rust 编译器合计（30 Crates）** | **350,531** | **+5,350** | **354,751** | **总计 705,282 行 Rust 代码** |
| `library/` 六大内置包（36 个 `.fl`） | **3,911** | **+235** | — | `builtin` 2,026 行、`meta` 1,777 行（+233）、`build` 72 行（+2）、`attrs` 24 行、`std` 10 行（空壳）、`verification` 2 行 |

---

### 1.3 十二维设计—实现符合度三时点演进对比总表

下表将昨日（`2026-10-29`）、今日午间（`4119faeb`）与今日晚间（`eda1efb5`）在 12 个核心架构维度上的真实状态并列对照：

| 维度编号与评估域 | 权威设计目标（`docs/` & `AGENTS.md`） | 午间基线（`4119faeb`）状态 | 晚间基线（`eda1efb5`）真实状态与定性 |
|---|---|---|---|
| **D01** Comptime 统一字节码 VM | 基于 `IIR` 的单一真实字节码 VM，消除树遍历双轨求值 | 71 条 `Op`，覆盖 60/103 `ExprKind`，直编 `nir::Expr`，`graph.is_some()` 禁用 | **局部覆盖跃升，双轨架构未变**：扩至 **103 条 `Op`**、覆盖 **88/103 `ExprKind`**（`?T`/`!E T` 编译期方法现已可进字节码）；但仍直编 `nir::Expr`、保留 15 种未支持 `ExprKind` 与 5 类内嵌 `Arc<Expr>`，且在物化 `IIR`（`self.graph.is_some()`）路径上**依然 100% 禁用字节码** |
| **D02** VM 实例生命周期、代码缓存与纯 `Type` 记忆化 | 跨查询持久化 VM 世界与已编译字节码；纯 `Type` 调用按完整编译期输入记忆化 | 每次调用重建 `Interpreter` 丢弃 `CodeCache`；`Cache` 仅收 `Sort::Type` 实参且 `set_scope` 清空 | **跨查询重建未变**：`60d54ea7` 仅在**单次 `Interpreter` 实例内部**缓存闭包/默认表达式字节码；`luna/src/{invocation,memoization}.rs` 每次查询仍新建 `Interpreter`（`memoization.rs:575,623` 甚至单次调用新建两个 `Interpreter`）；`comptime_executor::Cache` 0 改动 |
| **D03** Elaboration—VM 交织调度与协程挂起 | 局部依赖未就绪时挂起当前计算注册 waiter，就绪后原地恢复（`local-dependencies.md`） | 5 套求值机制并存；VM 仅支持内部帧切换，不支持向 Elaboration 挂起；深度硬帽 64 | **分离了原生栈深度，仍无跨层挂起**：`7b5bebe6` 使挂起字节码调用不再消耗原生栈递归上限，但 VM 遇到未决外部类型/依赖仍只能报错中止或整函数重跑；`elaboration` 内部 5 套求值器并存未变 |
| **D04** `Tuple` 与 `meta.List<Type>` 零特判通用机制 | 普通 `const` 绑定、通用 NF 值参数、无专用参数槽或角色特判 | 集中绑定已就绪，但 VM 与 `Term` 双双分裂 `TypeList` vs `NominalValue`，且保留 `Role` 白名单与 `NormalFormArgument` | **仅消除了 VM 内存层的 `Value::TypeList`**：VM 内统一为 `Value::List`（`88a1c7c6`），但冻结进 `nir::Term`（`normal_terms.rs:285-305`）时**立刻重新分裂为 `Term::TypeListValue` 与伪装 `Term::NominalValue`**；`Role::{Opaque,Tuple,TypeList}`、用户 NF 封锁白名单、`NormalFormArgument` 第二 AST 与裸指针 `usize` 键原封未动 |
| **D05** 通用 Normal Form 值参数域与可调用身份输入 | 任意合法编译期值（含用户 NF 类型、依赖元组、函数身份、闭包）均可按签名作为 NF 输入 | 拒绝一切可调用类型、一切用户 NF 类型与依赖 `Tuple<.Es = Es>` | **新增无捕获函数身份输入，用户 NF 与依赖元组仍被封锁**：`normal_forms.rs:244-254` 新增准入四类函数签名并打通跨作用域无捕获 `FunctionInstance` 还原；但捕获闭包恢复未实现，且**一切用户自定义 `NormalForm` 类型与依赖 `Tuple<.Es = Es>` 仍在第 `297, 311` 行被直接拒绝** |
| **D06** 两层类型表示（`TypeCore` / `TypeRef` / `EnvironmentPlan`） | 可 intern 带洞 `TypeCore` + 引用端替换 `TypeRef` + `EnvironmentPlan` | `nir/src/types.rs` 定义了 `TypeCore`/`TypeInterner` 但生产 0 引用；`EnvironmentPlan` 不存在 | **完全未变（0% 生产接入）**：全编译器仍 100% 以深拷贝的 44 变体裸树 `nir::Term` 传递类型 |
| **D07** 依赖参数域与运行时依赖类型（`lift`） | 通用编译期依赖域计算 + `lift` 运行时依赖类型与 IIR 保留合法 runtime 依赖 | 仅支持 `<T: Type, x: T>` 语法替换升级，部分入口未迁移；运行时依赖类型 0% | **编译期域升级补齐了效应与 CMTT 入口，语法判等限制与 0% 运行时依赖未变**：`nominal_parameters.rs:527` 仍仅做纯语法 `domain == Primitive::Type` 判等；无 `lift`，`Term::Runtime` 对用户代码 0 接入 |
| **D08** `BitVec<n>` 参数化与开放泛型 | 任意符号编译期位宽 `BitVec<n>` 在类型签名与值表达式中统一成立 | `Primitive::BitVec(usize)` 硬编码宿主 `usize`，类型签名位置拒绝符号位宽 `n` | **值表达式位宽已入字节码，类型位置拒绝符号位宽未变**：`eefb650b` 编译了表达式内的 `ExprKind::BitVecType`，但类型位置 `program.rs:3835-3839` 仍报错拒绝任何抽象符号位宽 `BitVec<n>` |
| **D09** PTC 命题类型约束求解器 | 增量 CDCL 核心 + 19 类规范原子（`A01`–`A19`）+ 11 个可插拔理论求解器 | 朴素递归 DPLL，每次从零建并查集，仅 4 类残缺原子（缺 15 类） | **完全未变（全天 0 行改动）** |
| **D10** 增量 Query 架构（`incremental-queries.md`） | 细粒度查询依赖图、指纹比对与增量失效传播 | 全编译器仅 `hir_package` 1 个查询，`query` crate 无依赖图，`function_templates.rs` 克隆整包 HIR | **完全未变（全天 0 行改动）** |
| **D11** CMTT、反射、构建器、属性 ABI 与宏系统 | 完整 CMTT 模板/派生、全量声明与布局反射、ABI 降码、构造宏与词法模板宏 | 模板共享体/带子句派生未实现；反射仅 7 函数；ABI 未接通后端；两类宏 0% | **仅 `StructBuilder` 增加 `from_object` 并进入字节码，其余缺口完全未变**：两类宏仍为 **0%**，反射仍仅 46 行 7 函数，`^attrs.abi(.c)` 仍未接通降码 |
| **D12** 编译期无指针纪律与六大内置包协同 | comptime 无指针且不耦合 runtime `Copy`；`.symbol'builtin` 集中不重复；`std` 完整可用 | `Value::ComptimeReference` 已落地，但残留 `Value::Pointer` 与 `Copy` 回调；散落重复 `'builtin`；双份 `math`；`std` 10 行 | **`meta` 数据 API 丰富，但底层违规残留未变**：`Value::Pointer` 与 `with_budgeted_pointer_copy_permission` 仍在；33 个无类型 `TyPlaceholder` 操作（新增 `object_slice`）与散落重复 `'builtin` 仍在；双份 386 行 `math` 与 10 行空壳 `std` 未变 |

---

## 第二章：Comptime 双执行载体架构与字节码虚拟机（VM）晚间状态深度评估

权威设计对编译期执行引擎的核心定位是建立一个**单一、通用、基于 `IIR` 的真实虚拟机**，作为所有编译期函数求值、类型计算、元编程构建与契约判定的唯一执行核心。今日下午至晚间的 44 次提交中有 24 次直接投入 `comptime_compiler` 与 `comptime_interpretor`。本节逐层核查这轮密集提交之后字节码虚拟机的真实覆盖边界、架构层次、生命周期与复杂度现状。

### 2.1 双执行载体并存现状与物化 `IIR` 路径 100% 禁用字节码的倒置悖论

截至晚间 `eda1efb5`，编译期执行引擎不仅未消除树遍历解释器，反而使双执行载体同时继续膨胀：
- **旧树遍历 AST 解释器**：位于 `compiler/comptime_interpretor/src/`（总代码量从午间的 `42,167` 行进一步膨胀至 **`45,147` 行**），围绕 `Interpreter::eval(&mut self, expr: &nir::Expr, environment: &mut Environment)` 递归求值原始 `nir::Expr` 语法树；
- **新线性槽位字节码编译器与分派器**：由 `compiler/comptime_compiler/src/`（从午间的 `3,403` 行增至 **`4,679` 行**）与 `compiler/comptime_interpretor/src/bytecode.rs`（`3,943` 行）及 `invocation.rs`（`1,124` 行）组成。

核查两套载体的分工入口 `Interpreter::bytecode_invocation_available`（`compiler/comptime_interpretor/src/bytecode.rs:628-633`）与 `docs/compilation/iir-and-codegen.md` 的设计对比，存在一处根本性的**架构层次倒置**：

```rust
pub(super) fn bytecode_invocation_available(&self) -> bool {
    self.comptime_only
        && self.cleanup_schedule.is_none()
        && self.graph.is_none()
        && self.effect_state.environment.is_empty()
}
```

1. **字节码编译器完全绕过 `IIR`，直接编译前端 `nir::Expr`**：
   - `docs/compilation/iir-and-codegen.md` 规定 `IIR` 是完成编译期特化后的共享高级中间表示，向下同时支撑编译期虚拟机降低与后端代码生成；
   - 现实中 `compiler/comptime_compiler/Cargo.toml` 甚至没有依赖 `iir` crate，其入口 `pub fn compile(body: &nir::program::Expr, fuel: &mut usize)`（`comptime_compiler/src/lib.rs:1199`）直接消费 `nir::Expr`。
2. **一旦走入物化 `IIR` 图（`self.graph.is_some()`），字节码虚拟机被 100% 硬性关闭**：
   - 在 `compiler/luna/src/invocation.rs:87-98, 186-189` 与 `compiler/luna/src/memoization.rs:570-577` 中，每当被调编译期函数同时需要输入分阶段与物化接口分派（`needs_input_staging && needs_materialized_dispatch`）时，驱动层会调用 `materialization::instantiate` 构造 `iir::Package` 并走 `Interpreter::from_iir_for_comptime(graph, budget)`（此时 `self.graph = Some(graph)`）；
   - 由于 `bytecode_invocation_available()` 显式要求 `self.graph.is_none()`，**凡是经过 `IIR` 物化的复杂编译期调用、所有携带活跃代数效应环境（`!self.effect_state.environment.is_empty()`）的调用，以及所有携带清理调度表（`self.cleanup_schedule.is_some()`）的混合阶段执行，100% 无法进入字节码虚拟机，全部无条件落回 4.5 万行的树遍历解释器 `self.eval`**（`comptime_interpretor/src/invocation.rs:129-136`）。

---

### 2.2 103 条 `Op` 指令集结构与 6 类内嵌未降级 AST（`Arc<nir::Expr>` / `Arc<Pattern>`）载荷

在下午至晚间的扩展后，`compiler/comptime_compiler/src/lib.rs:44-530` 中的 `pub enum Op` 从午间的 71 个变体扩张至 **103 个变体**（恰好与 `nir::ExprKind` 的 103 个变体同数）。

尽管 `comptime_compiler/src/lib.rs:2` 的文件头注释写有 `"opcodes never evaluate trees"`，但逐字段审查 `Op` 及其辅助构造器结构体可见，当前字节码并非纯净自包含的低级指令流，而是在 **6 类指令/描述符载荷中直接内嵌了未编译的 `Arc<nir::program::Expr>` 或 `Arc<nir::program::Pattern>` 语法树节点**：

1. **`Op::TypeInputPlan { destination: Register, expression: Arc<Expr> }`**（`comptime_compiler/src/lib.rs:161-164, 1885-1912`）：
   - 凡遇到带分阶段计划的 `K::NormalFormType { plan: Some(_), .. }`、一切 `K::NominalType { .. }`（动态名义类型构造）以及一切 `K::CheckTypeAlias { .. }`，字节码编译器**不将其内部子表达式编译为指令序列**，而是把整棵 `nir::Expr` 原样克隆包入 `Arc<Expr>`，在执行到该指令时把寄存器槽位搬回 `BTreeMap` 环境（`bytecode.rs:1342-1357`），切入专门的 `normal_plan` / `nominal_plan` 状态机；
2. **`Op::DefaultArgument { call, destination, value: Arc<Expr>, dynamic }`**（`lib.rs:1691-1701`）：
   - 调用点的缺省参数表达式在编译调用方函数时并未被编译为字节码，而是原样持有 `Arc<Expr>`，推迟到每次动态调用发生时再通过 `owned_invocation_code` 尝试即时编译或回退 `self.eval`；
3. **`Op::BeginCall { ..., method: Option<Arc<Expr>> }`**（`lib.rs:1776-1782`）：
   - 当被调目标是 `K::TraitMethod { .. }` 时，直接把整棵 `TraitMethod` 表达式克隆进 `Option<Arc<Expr>>` 供运行期做接口分派解析；
4. **`Op::Constant { destination, value: Arc<Expr> }`**（`lib.rs:2496-2512`）：
   - 没有独立的编译期常量池表（Constant Pool），字面量、`TypeValue`、`ComptimeValue`、`TypeListValue`、`Function`、`FunctionInstance`、`TraitMethod` 全部通过克隆整棵 `nir::Expr` 充当常量指令载荷；
5. **`closures::Constructor { ..., body: Arc<Expr> }` 与 `leaf_inputs::Selector::Literal(Arc<Expr>)`**（`lib.rs:1638-1646, 2083, 2298`）：
   - 闭包构造指令 `Op::BeginClosure` 不在编译外层函数时递归编译闭包体，而是持有原始 `body: Arc<Expr>`，等到闭包被实际调用时再触发编译或回退；
6. **`Op::MatchPattern { destination, value, pattern: Arc<nir::program::Pattern>, bindings }`**（`lib.rs:315-320`、`patterns.rs:259-282`）：
   - 下午的提交（`25c464d5`..`ccc28432`）确实将 `P::Then`、`P::Guard`、`P::Or`、结构化值模式（`nir::pattern_structure::View`）与类型结构模式（`TypeStructure`）拆解为了线性分支指令，但叶子与兜底模式分支（`patterns.rs:259-341`）仍保留克隆整棵 `Arc<nir::program::Pattern>` 交由运行期模式匹配器解释执行的通道。

---

### 2.3 103 种 `nir::ExprKind` 晚间字节码覆盖全景核对（88 种接入 vs 15 种未支持 + 条件回退）

对 `compiler/nir/src/program.rs` 定义的全部 **103 种 `ExprKind`** 与 `compiler/comptime_compiler/src/` 全模块做精确交叉比对：午间基线仅覆盖 **60 / 103** 种（未覆盖 43 种），晚间基线已提升至覆盖 **88 / 103** 种，仍有 **15 种 `ExprKind` 100% 未接入字节码编译**（命中 `lib.rs:2913` 的 `_ => return Err(Error::Unsupported(source))`），外加 **3 类条件子分支回退**。一旦函数体内（**即便在永远不会执行的死分支中**，见 `lib.rs:1198` 注释 `"including unreachable code"`）出现任一未支持节点，整函数放弃字节码，100% 退回树遍历解释器 `self.eval`。

| 覆盖分类 | 数量 | 具体 `nir::ExprKind` 变体及子分支明细 | 较午间基线变化与实际影响 |
|---|---:|---|---|
| **午间已支持并保持** | **60** | 基础字面量/局部变量/块/分支/循环/跳出/返回（`Literal`, `Unit`, `Local`, `Let`, `LetPattern`, `Assign`, `Block`, `CallPreparation`, `Discard`, `If`, `Loop`, `Break`, `Continue`, `Return`, `UnsafeScope`）、标量算术与比较及 `Intrinsic`（14 种）、聚合与可选/错误值构造（`Tuple`, `Record`, `AnonymousRecord`, `Field`, `AnonymousField`, `Variant`, `OptionalPresent`, `OptionalAbsent`, `ErrorConvert`, `Match`）、列表与对象操作（`TypeList`, `TypeListValue`, `TypeListIndex`, `ListLength`, `ListConcat`, `Object`, `ObjectQuery`, `ObjectEdit`）、部分类型节点（`TypeValue`, `ComptimeValue`, `TypeEqual`, `OptionalType`, `PointerType`, `ClosureType`, `FunctionType`, `FunctionResultType`, `NormalFormType`, `NominalType`, `CheckTypeAlias`, `Function`, `FunctionInstance`, `Call`, `Not`, `And`, `Or`） | 维持已覆盖状态；其中 `Match` 与 `LetPattern` 在下午消除了嵌套 `P::Then` / `P::Guard` / `P::Or` 的回退限制 |
| **下午至晚间新增接入** | **28** | 1. 闭包与 Trait 调用（3 种）：`Closure`（`5b0b5b07`）、`TraitMethod`（`2ad01831`）、`ComptimeFunctionInstance`（`1bf3ccab`）<br>2. 位向量操作与位写回（9 种）：`BitSlice`, `BitIndex`, `BitWindow`, `BitConcat`, `BitEqual`, `BitConvert`, `TakeBits`, `BitAssign`, `BitUpdate`（`7a0c654e`..`069b3b15`）及 `BitVec` 上的 `And`/`Or`（`70fed744`）<br>3. 程序契约谓词（3 种）：`CheckPredicate`, `RequirePredicate`, `EnsurePredicate`（`70fed744`）<br>4. 反射、构建元数据与定义发布（9 种）：`StructFieldTypes`, `StructFieldNames`, `EnumStructure`, `SymbolName`, `EnumName`, `TextQuery`（`b6740618`, `7ca124e0`）、`BuildStruct`, `BuildEnum`（`502a2c0f`）、`BuildMetadata`（`cbc2388e`）<br>5. 动态位向量类型、新类型与整数表示（4 种）：`BitVecType`（`eefb650b`）、`NewtypeConvert`（`1dd6ee45`）、`ComptimeIntegerConvert`, `IntegerRepresentation`（`8e4516a4` 迁入 `Scalar`） | **实质性改善了常用 `meta` 代码的字节码命中率**：特别是午间 100% 触发回退的 `?T` / `!E T` 编译期方法（依赖 `TraitMethod` + `Closure`）、`Hash::comptime_hash`（依赖 `BitVec` 位运算）以及 `StructBuilder::Build` / `EnumBuilder::Build` 现已在无 `IIR` 图模式下可走字节码执行 |
| **晚间仍 100% 未支持的 `ExprKind`** | **15** | 1. **动态元组类型构造（1 种）**：`TupleType`（注意：值级 `K::Tuple` 已支持，但类型级动态元组构造节点 `K::TupleType` 仍未在 `comptime_compiler` 中处理！）<br>2. **关联常量与模板相等（2 种）**：`AssociatedValue`、`TemplateEqual`<br>3. **代数效应全族（5 种）**：`EffectResume`、`EffectHandle`、`EffectRun`、`EffectComputation`、`EffectRequest`<br>4. **指针操作与验证快照（7 种）**：`AddressOf`、`ReadPointer`、`PointerField`、`PointerAnonymousField`、`WritePointer`、`BitWritePointer`、`Snapshot` | 凡涉及关联常量读取 `T.CONST`、`TupleType` 节点或编译期代数效应处理器的函数，依然 100% 编译失败并整函数回退 `self.eval` |
| **晚间仍存在的条件子分支回退** | **3 类** | 1. **带 `parameter_bindings` 的一等动态 NF 调用**（`comptime_compiler/src/lib.rs:1654`）：守卫写为 `if !callee.ty.is_normal_form_callable() \|\| parameter_bindings.is_empty()`，一旦动态 NF 调用携带依赖参数绑定列表，直接落入 `_ => Err(Error::Unsupported)`；<br>2. **带 `Pattern::CodeEvidence`（CMTT 代码模式证据）的模式匹配**（`patterns.rs:309-311`）：显式返回 `Err(Error::Unsupported(source))`；<br>3. **深层嵌套结构模式**：`patterns.rs:299` 在模式克隆深度触及 `CopyBudgetExhausted::Depth` 时返回 `Error::Unsupported` 回退树匹配器。 | 复杂依赖动态 NF 调用与 CMTT `quote` 代码模式解构仍回退树解释器 |

---

### 2.4 虚拟机调用栈、跨层挂起能力与每次查询重建世界的生命周期评估

#### 2.4.1 原生栈深度分离（`7b5bebe6`）与零跨层 Elaboration 协程挂起现状

在今日午间基线中，即便是推入堆上显式 `Vec<StackEntry>` 的字节码函数调用，依然受制于宿主原生递归守卫 `depth.min(64)` 的硬帽。晚间提交 `7b5bebe6`（`compiler/comptime_interpretor/src/invocation.rs:31, 230-233, 536-538`）将两类深度计数做了拆分：
- 当被挂起的调用帧成功进入显式堆栈 `StackEntry::Code` 时，解释器执行 `activation.saved.counts_native_depth = false; self.depth -= 1;`，仅递增独立的调用深度计数器 `self.invocation_depth`（受调用预算 `invocation_depth_limit` 约束，默认 `Budget.depth = 128`），不再占用保护宿主 2 MiB 线程栈的原生 `self.depth` 额度；只有回退树遍历求值或递归结构检查才继续消耗原生 `self.depth`。

然而，对照 `docs/compilation/elaboration.md` 与 `docs/compilation/local-dependencies.md` 所要求的核心能力——**编译期虚拟机作为可向 Elaboration 局部调度器让出执行权（yield / suspend）并等待外部未决类型推断、关联类型或其它条目签名就绪后原地恢复（resume）的协程引擎**——晚间状态**没有任何改变**：
- `Interpreter::run_executions`（`comptime_interpretor/src/invocation.rs:200-390`）是一个完全封闭在单次同步 Rust 函数调用内的循环，其返回值仅为 `Result<Option<Flow>, Error>`，不存在任何 `Suspended(WaitKey, ContinuationState)` 挂起返回分支；
- `bytecode::Waiting`（`bytecode.rs:100-111`）仅包含 `Interface`、`Call(usize)`、`Default { .. }` 与 `Plan { .. }` 四种**虚拟机内部子帧等待状态**；
- 一旦虚拟机在求值中途遇到尚未解出的类型契约或外部未决输入，只能立即报错返回（如 `TypeContractUnresolved`），由外层 `elaboration` 丢弃整个虚拟机现场并在后续轮次从头重新发起整次函数求值。

#### 2.4.2 单解释器内 `owned_invocation_code` 缓存 vs 每次查询销毁重建 `Interpreter` 世界

下午的两次提交 `60d54ea7` 与 `c35debad` 在 `Interpreter` 内部的 `self.bytecode_cache`（`compiler/comptime_interpretor/src/bytecode.rs:635-671`、`bytecode_compilation.rs`）中增加了按 `Arc<Expr>` 存活指针身份索引的 `owned_invocation_code`，使同一个 `Interpreter` 实例在一次顶层调用内部反复执行同一个闭包或同一份已准备缺省参数表达式时，不必每次重复跑 `comptime_compiler::compile`（共享 100,000 权重单位的本地缓存配额）。

但是，如 `60d54ea7` 自身的提交说明与 `development/comptime-vm.md:53-54`（*"package-body reuse does not establish a persistent cross-query code identity"*）所承认，核查驱动层 `compiler/luna/src/invocation.rs:133-214` 与 `compiler/luna/src/memoization.rs:555-635` 可见，**跨编译期查询的持久化虚拟机世界依然不存在**：

1. **每一次编译期查询从零全量重建世界并随手丢弃整个 `bytecode_cache`**：
   - 每当 elaboration 或测试入口触发一次编译期函数求值，`invocation.rs:134-193` 与 `memoization.rs:570-606` 都在函数栈上**全新构造**一套 `ptc::Context`、`implementation_world::index`、`ProtocolContext` 以及一个全新的 `Interpreter` 实例；
   - 该次求值一返回，`Interpreter` 连同其内部刚刚编译好的全部 `bytecode_cache`（包含包内具名函数字节码与 `owned_invocation_code`）**当场随栈帧析构销毁**；紧接着下一条声明或下一个类型参数再次调用同一个纯编译期函数（如 `meta.List` 方法或辅助类型构造函数）时，又必须重新构建 `Interpreter` 并重新跑一遍字节码编译！
2. **`memoization.rs` 在物化 `IIR` 路径上甚至单次求值连建两个 `Interpreter`**：
   - 在 `compiler/luna/src/memoization.rs:574-577` 中，当 `graph.is_some()` 时先构建第一个 `Interpreter::from_iir_for_comptime_metered(graph, &mut vm_budget)` 执行求值；
   - 求值返回后，为了在发布缓存前校验结果值的源形成契约，第 `619-630` 行竟然在同一函数内**又从头构建了第二个全新的 `Interpreter::for_comptime(prepared.as_ref(), ...)`** 专门用于跑一次 `admission` 检查，随后两个 `Interpreter` 一并销毁。

#### 2.4.3 纯 `Type` 结果记忆化缓存（`comptime_executor::Cache`）的原地停滞

按照作者确认的设计边界，编译期调用结果缓存明确限定于**纯 `Type` 结果调用**（非 `Type` 结果不缓存属于既定设计，不构成偏离）。但即便针对纯 `Type` 结果函数本身，核查 `compiler/comptime_executor/src/lib.rs`（全天 **0 行改动**）与 `compiler/luna/src/memoization.rs`：
- **非 `Type` 输入实参排除限制仍在**：当一个返回 `Type` 的 `pure comptime fn MakeMatrix(rows: Integer, cols: Integer) -> Type` 或 `SelectType(flag: bool) -> Type` 接收标量、结构体或列表等 `Sort::ComptimeValue` 实参时，只有在 `ExactInputs` 协议能构造不可变快照的路径上才可进入缓存，而在类型计算缓存键要求纯 `Sort::Type` 参数列表的入口仍被排除；
- **作用域一切换即整表清空（`entries.clear()`）**：`comptime_executor/src/lib.rs:147-153` 的 `Cache::set_scope` 依然写为一旦 `self.scope != scope` 立即执行 `self.entries.clear(); self.count = 0;`，不做按作用域无关性的条目保留。

---

### 2.5 算法复杂度与线性重扫开销：冻结 5 重扫描与 `list.append` 字节码路径的 `Theta(K^2)` 膨胀

1. **`list.append` 在字节码路径上依然维持单次 3 遍 `O(N)` 全表重扫与 `Theta(N)` 步数扣费**：
   - 核查晚间 `compiler/comptime_interpretor/src/list_append.rs:5-98`（由字节码指令 `Op::CheckListAppend` 与 `Op::ListAppend` 直接调用）以及树解释器 `list_operations.rs:88-245`：
     - 第一步 `check_list_append`（第 `30-31` 行）先后调用 `self.check_borrowed_representation(value, source, 0)`（**第 1 遍 `O(N)` 递归遍历整个已有列表及所有元素结构**）与 `self.list_operand_length(value, ty, source)`（内部调用 `validate_immutable_input`，**第 2 遍 `O(N)` 递归校验全部已有元素**）；
     - 第二步 `complete_list_append` 在原地 `push` 新元素后调用 `charge_appended_list`（第 `78-97` 行），对合并后的长度为 `N + 1` 的完整列表执行 `combined.scoped_copy_work_with_evidence(...)`（**第 3 遍 `O(N)` 全树遍历**），并向虚拟机预算扣除 **`(N + 2) + work` 步**（即每次 `append` 扣除 `Theta(N)` 步预算）！
   - 这一实现导致：任何在循环中逐项构建长度为 `K` 的 `meta.List` 的标准元编程代码——包括今晚刚刚在内置库新增的 `StructBuilder::add_fields_from_object`（`library/meta/definitions/structs.fl:46-58`，在 `while index < length` 循环内连续调用 `names.append(name); types.append(field_type);`）以及 `List::dedup_by`（`library/meta/data/list.fl`，连 `library/meta/data/README.md:33, 60` 都不得不写明*“当前实现复用 `append`，每次追加仍进行完整表示检查；不承诺线性构造成本”*）——不仅宿主 CPU 耗时呈严格的 **`Theta(K^2)` 二次方退化**，而且编译期 VM 步数配额消耗同样呈 **`Theta(K^2)` 二次方爆炸**。
   - （注：下午提交 `5a23d5ea` 针对 `Object::slice` 优化了先借用切片区间再深拷贝选中条目的逻辑，避免了切片时拷贝区间外条目，但 `List` 与 `Object` 的逐项追加循环仍无常数/摊还线性时间复杂度保障。）
2. **跨阶段结果冻结与恢复的多遍全树重复扫描仍在**：
   - 在 `luna/src/invocation.rs`、`memoization.rs:531-537, 616-640`、`comptime_interpretor/src/normal_terms.rs` 与 `elaboration/src/program/required/restore.rs` 中，一个编译期聚合返回值从计算出炉到冻结进 `nir::Term`，依然要依次经历 `immutable_copy_work`、`validate_immutable_input`、`restore_required_packet`、`charge_term`、`check_scope`、`scoped_type_value_work_with_evidence` 等 5 遍以上彼此独立的整树递归遍历。

---

### 2.6 值模型、编译期残留指针耦合与 33 个无类型内置操作评估

1. **VM 内部成功移除 `Value::TypeList`（`88a1c7c6`）与重命名 `Value::FunctionInstance`（`eda1efb5`）**：
   - 核查 `compiler/comptime_interpretor/src/lib.rs:116-194`：午间尚存的专用变体 `Value::TypeList(Vec<Term>)` 已被彻底删除，`meta.List<Type>` 与 `meta.List<i32>` 在虚拟机运行期统一表示为 `Value::List { ty: Term, values: Vec<Value> }`（第 `146-149` 行）；
   - 原 `Value::RuntimeFunction` 已泛化为阶段中立的无体身份描述符 `Value::FunctionInstance { declaration: DeclarationId, arguments: Vec<Term> }`（第 `188-191` 行）；而午间在树解释器侧临时出现过的独立可调用包装已收敛至函数身份与类型层 `Term::NormalFormFunction`。
2. **违反规范的 `Value::Pointer` 与运行时 `Copy`/`Drop` 权限回调耦合原封未动**：
   - 对照 `AGENTS.md` §5（*“comptime 没有指针……不能把内部表示暴露为 comptime 指针类型或操作……也不能要求 runtime Copy／Clone 来支持 comptime 值引用”*）：
     - `Value::Pointer(PointerValue)`（`comptime_interpretor/src/lib.rs:131`）依然存活，且 `list_operations.rs:8-83`（`eval_list_append` 专门匹配 `if !self.comptime_only { return None; }` 下的 `K::WritePointer` 与 `K::ReadPointer`！）以及 `lib.rs` 中的 `eval_pointer` 在 `comptime_only == true` 时仍可运行；
     - `compiler/luna/src/invocation.rs:145-178, 193` 与 `compiler/luna/src/memoization.rs:579-605` 在晚间基线中**一字未改**：每次启动编译期 VM 依然构造 `pointer_copy` 闭包并挂载 `.with_budgeted_pointer_copy_permission(&pointer_copy)`，在内部调用运行时验证器 `elaboration::verification::copy::acquire` 去检索运行时的 `Copy` 与 `Drop` Trait 实现。
   - 同时，午间报告记录的 `value_reference.rs:216` 边界细节（对不可重绑定的 `ComptimeReferenceNoRebind` 执行非空字段投影 `project` 时 `rebind: self.rebind || !fields.is_empty()` 重新打开子字段写权限）亦保持未变。
3. **无类型编译器操作从 32 个增至 33 个，核心 IR 继续承担库函数分派职责**：
   - 下午为支持 `Object.slice`（提交 `b9aab821`），编译器没有建立带签名的通用 VM Intrinsic 注册协议，而是继续沿用旧模式：在 `compiler/elaboration/src/program/builtin_bindings.rs:26` 的硬编码字符串匹配表中追加了第 **33 个**无类型操作 `"object_slice"`（仍在第 `169-171` 行强制要求 `const` 声明不得书写类型注解 `!matches!(annotation.kind, H::TyPlaceholder) => return Ok(None)`），并在 `nir::program::ObjectEditKind` 中继续扩充专用子操作变体。

---

## 第三章：第一类 `Type`、Normal Form 通用性、可调用身份输入与 `Tuple` / `meta.List<Type>` 特判晚间评估

本章围绕 `docs/comptime/purity-and-normal-form.md`、`docs/functions/comptime_fn.md`（含今晚新增的第 `1190-1213` 行具名函数实例作为 NF 输入章节）与 `AGENTS.md` §5（禁止为 `Tuple`、`meta.List<Type>` 设计特异语言规则，NF 参数按签名接收普通 comptime 值），对晚间基线 `eda1efb5` 的真实推进与底层残留分裂进行深度核查。

### 3.1 下午至晚间实质性推进：无捕获具名函数身份作为 NF 输入及跨抽象 `Type` 作用域恢复

在今日午间基线中，`nir::normal_forms::supported_input_type_with_collections_in` 无条件拒绝一切函数与可调用类型作为 Normal Form 的参数域，导致形如 `pure comptime fn Carrier<T, action: comptime fn(T) -> T> -> Type` 的通用高阶类型构造器完全无法声明。

下午至晚间的 6 次提交（`d8f4ab10`、`2e007cbc`、`e914b154`、`7e7cc8cb`、`54b27452`、`eda1efb5`）在多个编译阶段之间打通了**无捕获具名函数身份（Capture-free Named Function Identity）**与**跨作用域聚合数据结果**的传递链路：

1. **NF 参数域放行四类函数签名类型**：
   - `compiler/nir/src/normal_forms.rs:244-254` 在 `supported_input_type_with_collections_in` 中新增了匹配分支：
     ```rust
     Term::Function { .. }
     | Term::ComptimeFunction(_)
     | Term::NormalFormFunction(..)
     | Term::UnsafeFunction(_) => {
         if !nominal_domain_scope(ty, prior, &mut remaining) {
             return false;
         }
     }
     ```
   - 允许运行时函数、编译期函数、不展开 Normal Form 函数与 `unsafe` 函数的签名类型（含签名内出现指针等仅运行时负载域的情形，因为传递函数身份本身不在编译期执行运行时代码）成为 NF 参数域，只要其引用的前置 `Type` 参数满足作用域顺序。
2. **基于声明世界证据（Declaration Evidence）的冻结准入与 `O(1)` 均摊索引**：
   - `Head::check_arguments_in_scope_with_callables_budgeted_in`（`normal_forms.rs`）要求冻结项 `Term::FunctionValue { declaration, arguments }` 必须由外部 `DeclarationWorld` 提供完整签名、阶段（runtime/comptime）、安全性（unsafe）、变参收集器与形成契约证据，拒绝仅凭裸 `DeclarationId` 存在就放行；
   - `compiler/type_resolution/src/dispatch.rs`（提交 `54b27452`）在构建 `DeclarationWorld` 时对函数、运行时身份与 NF 头建立哈希/有序索引，消除了此前每次校验嵌套可调用输入时对全包无关声明表的线性扫描；
   - `compiler/iir/src/lib.rs:35-47, 116, 171-186, 690-704` 新增了 `pub struct CallableIdentity { pub key: InstanceKey, pub signature: Term }`，使单态化后的 `iir::Package` 在不物化未使用函数体的前提下，保留类型参数中出现的函数身份签名证据。
3. **跨调用方抽象 `Type` 作用域的聚合数据与无捕获具名函数恢复**：
   - `compiler/elaboration/src/program/required/restore.rs:4-280`（`restore_required_packet`）取消了此前仅允许少量白名单结果域携带抽象 `Type` 参数的限制，递归重写结构体、枚举、`newtype`、`?T`、`!E T`、`List`、元组、`Object` 条目域，并将无捕获具名闭包实例（`closure.declaration_instance().is_some()`，第 `237-264` 行）剥离掉生产者调用期间临时特化的函数体，还原为阶段中立的 `Value::FunctionInstance { declaration, arguments }` 并替换回调用方的参数 telescope；
   - 同时提交 `2e007cbc` 修复了声明契约（`requires`）检查在签名发布后找不到分阶段编译期输入的作用域盲区，使 `requires Carrier<describe(T)> == Carrier<Descriptor { item: T }>` 能够正常读取当前契约作用域内的 `T`。

**现存未闭合边界（代码与文档交叉核实）**：
- 在 `compiler/elaboration/src/program/required/restore.rs:265-277`（与 `docs/functions/comptime_fn.md:1210-1213` 披露一致），**任何带捕获环境的闭包（`Value::Closure`）、CMTT 引用代码（`Value::Code`）、Trait 方法身份（`Value::RuntimeTraitMethod`）以及含可变存储引用（`Pointer`/`Storage`/`ComptimeReference`）的结果**一旦跨抽象 `Type` 参数作用域返回，立即触发硬错误：
  ```text
  scoped invocation result retains executable or mutable state; restoration is not implemented
  ```
- 同时，`Term::Closure` 与 `Term::ContextualClosure` 在 `normal_forms.rs:244-312` 中依然落入 `_ => return false`，**带环境闭包类型不能作为 Normal Form 的参数域**。

---

### 3.2 `Value::TypeList` 移除后的真相：冻结边界（`normal_terms.rs:285-305`）立刻重新分裂为两套 `nir::Term`

下午的三次重构提交（`1857b865`、`bddd2ffe`、`88a1c7c6`: *"remove the specialized Type-list VM carrier"*）是今日针对 `meta.List<Type>` 去特判化最受关注的一组改动。核查其在全管线中的真实边界，必须严格区分**虚拟机运行期内存层**与**编译器核心类型表示层（`nir::Term`）**：

1. **虚拟机内部内存层确实完成了统一**：
   - `comptime_interpretor::Value` 删除了 `Value::TypeList(Vec<Term>)`，所有元素类型的 `meta.List<T>`（包括 `T = Type`）在解释器与字节码寄存器中均统一存为 `Value::List { ty: Term, values: Vec<Value> }`，消除了运行期列表拼接、取长、索引在两套 `Value` 枚举变体间的分叉。
2. **一跨过冻结边界进入 `nir::Term`，`List<Type>` 与 `List<T != Type>` 依然当场撕裂为两套截然不同的 IR 节点**：
   - 查看晚间 `compiler/comptime_interpretor/src/normal_terms.rs:282-317` 的 `freeze_list` 源码（含开发者留下的注释）：
     ```rust
     // The existing frozen Type-list encoding is still canonical.
     // VM carriers may be ordinary Lists without creating a second
     // normal-form identity for the same input value.
     if arguments.as_slice() == [Term::Primitive(Primitive::Type)] {
         let elements = values
             .iter()
             .map(|value| match value {
                 Value::Type(_) | Value::TypeParameter(_) => visit(...),
                 _ => Err(ErrorKind::Type),
             })
             .collect::<Result<Vec<_>, _>>()?;
         return Ok(Term::TypeListValue(elements));
     }
     Term::NominalValue {
         ty: Box::new(ty.clone()),
         variant: None,
         fields: values.iter().map(|value| visit(...)).collect::<Result<Vec<_>, _>>()?,
     }
     ```
   - 这段代码清晰证明：**`nir::Term` 层面的特判没有减少一分一毫**（`development/comptime-vm.md:5080-5084` 亦如实记载了该未迁移边界）：
     - `compiler/nir/src/types.rs` 的 `pub enum Term` 依然保持 **44 个变体**，原封不动保留着 `Term::Tuple(Vec<Term>)`、`Term::TupleValue(Vec<Term>)`、`Term::TypeListValue(Vec<Term>)`、`Term::TypeListConcat(Vec<Term>)` 与 `Term::NominalValue`；
     - 当 `meta.List<Type>` 冻结为 NF 参数时，生成专用节点 `Term::TypeListValue`（开区间拼接使用只能装类型的 `Term::TypeListConcat`）；
     - 当 `meta.List<Integer>`、`meta.List<Symbol>` 或 `meta.List<MyStruct>` 冻结为 NF 参数时，依然被**伪装塞入名义结构体/枚举专用的 `Term::NominalValue`**（`variant: None`）；而 `meta.Object`（`normal_terms.rs:194-240`、`nir/src/objects.rs`）同样继续伪装塞入 `Term::NominalValue { ty: Primitive(Object), fields: Vec<TupleValue> }`。

3. **下游 `type_resolution/src/matching.rs` 的分解断层完全未变**：
   - 由于 `Term` 层的分裂原样保留，`compiler/type_resolution/src/matching.rs` 中 `decompose` 只为 `(Term::TypeListValue, Term::TypeListValue)` 实现了逐元素递归合一，而对 `Term::NominalValue`、`Term::TupleValue`、`Term::RecordValue`、`Term::OptionalValue`、`Term::ErrorValue` 与 `Term::TypeListConcat` **依然没有任何结构分解分支**。因此 `List<Type>` 参数可以在类型匹配中逆向解出内部推断元变量，而 `List<Wrapper<T>>`（落入 `NominalValue`）或元组值 `(Wrapper<T>, i32)`（落入 `TupleValue`）依然无法在合一器中分解内部元素类型变量。

---

### 3.3 `Role::{Opaque, Tuple, TypeList}` 与 `supported_input_type_with_collections_in` 对一切用户自定义 NF 类型的封锁

核查晚间 `compiler/nir/src/normal_forms.rs:62-68, 279-355`，午间报告指出的 **Normal Form 值参数准入特权白名单** 在晚间基线中一字未改：

1. **`Role::{Opaque, Tuple, TypeList}` 依然存在且硬编码校验 `Tuple` 的唯一 `TypeList` 输入**：
   - `normal_forms.rs:62-68` 仍保留 `pub enum Role { Opaque, Tuple, TypeList }`；
   - `normal_forms.rs:347-355` 仍在包校验器中硬编码检查：`if head.role == Role::Tuple && (... !package.normal_forms.iter().any(|list| list.is_type_list_instance(&head.parameters[0].ty))) { return Err("Tuple head requires exactly one Type-list input"); }`。
2. **一切用户自定义 Normal Form 类型（`Role::Opaque`）依然被禁止作为 NF 值参数域**：
   - 查看晚间 `normal_forms.rs:279-312` 对 `Term::NormalForm` 参数域的准入判定：
     - 第 `279-291` 行：`if is_list(*head)` —— 仅放行内置 `meta.List`；
     - 第 `292-304` 行：`if is_tuple(*head)` —— 仅放行内置 `Tuple`；
     - 第 `311` 行：`_ => return false`！
   - 任何用户编写的 `pure comptime fn MyVec<T: Type> -> Type`（其 `Role` 为 `Role::Opaque`），依然**不能作为任何其他 Normal Form `UseVec<v: MyVec<i32>>` 的值参数类型**；只有内置 `meta.List` 和 `Tuple` 享有通行特权。
3. **依赖形式的内置 `Tuple<.Es = Es>` 参数域依然在第 `297` 行被误杀**：
   - 在 `is_tuple(*head)` 分支内部，第 `297-299` 行依然写死 `let [Term::TypeListValue(fields)] = arguments.as_slice() else { return false; };`。一旦前置参数是抽象列表 `Es: meta.List<Type>`、后续参数域按 `AGENTS.md` §5 规范写为具名依赖元组 `value: Tuple<.Es = Es>`，由于 `arguments` 是 `[Term::Rigid { .. }]` 而非字面 `Term::TypeListValue`，直接返回 `false` 报错拒绝。

---

### 3.4 第二微型 AST（`NormalFormArgument`）、裸内存地址键、13 处 `H::List` 硬编码与残留特判

核查其余四项与通用 NF / 变参机制偏离的内部设施，晚间 `eda1efb5` 与午间基线相比**完全未变**：

1. **平行于普通调用求值的第二微型 AST `nir::program::NormalFormArgument` 仍在服役**：
   - 定义于 `compiler/nir/src/program.rs`，由 `elaboration/src/program/normal.rs`（`dependent_normal_argument`）专门拦截 `H::Unit`、`H::List`、`H::Tuple`、`H::Match` 单独构造，并在 `comptime_compiler/src/{normal_types,staged_inputs}.rs` 与 `comptime_interpretor/src/normal_inputs.rs` 中维护独立的降级与求值通道。
2. **将宿主堆内存裸指针强转为 `usize` 充当映射表键（11 处）仍在服役**：
   - 在 `compiler/comptime_interpretor/src/normal_inputs.rs:84, 95, 115`、`comptime_interpretor/src/lib.rs:3696, 3710, 3732, 3763, 3821, 3848, 3874` 以及字节码桥接层 `staged_bytecode.rs:155`（`keys.insert(shape.slot, input as *const A as usize)`）共 **11 处位置**，解释器依然直接取 AST 引用在宿主内存中的裸指针地址 `input as *const A as usize` 作为 `BTreeMap` 查找键。
3. **13 处 `H::List` 与变参收集硬编码直绑 `meta.List`，且一等动态 NF 调用仍拒绝具名实参与混合展开**：
   - `compiler/elaboration/src/` 中全部 13 处列表字面量与 `...rest` 变参收集点依然硬编码绑定内置 `meta.List`；
   - `Checker::dynamic_normal_form_application`（`elaboration/src/program/normal.rs:880-898`）虽然在无 `parameter_bindings` 的简单位置实参情形下已由提交 `58f6bb5e` 接入字节码，但其前端 elaboration 入口依然写死只接受纯 `Arg::Positional`（或单一完整 `Arg::Expand`），一旦对局部变量持有的 NF 可调用值使用规范约定的具名赋值 `T<.Es = Es>` 或混合展开 `T<i32, ...Es>`，仍报 `"dynamic normal-form collection currently requires positional elements"`；且如 2.3 节所示，一旦携带非空 `parameter_bindings`（`comptime_compiler/src/lib.rs:1654`），字节码编译依然直接失败回退。
4. **`type_resolution` 与 `ptc` 中的 `tuple_heads` / `list_inference_heads` 专用分支仍在**：
   - `type_resolution/src/calls.rs`（`InputContext::NormalTuple`）、`implementation/applicability.rs`（`eligible_shape` 中的 `tuple_heads` / `list_inference_heads`）、`associated.rs` 以及 `ptc/src/lib.rs` 中将 `Term::Tuple` 与 `NormalForm(Tuple, [TypeListValue(..)])` 双向折叠的特判逻辑均原样保留。

---

## 第四章：两层类型表示、依赖类型体系、`BitVec` 与 PTC 约束求解器晚间评估

本章对照 `docs/compilation/runtime-dependent-types.md`、`docs/type/dependent-types.md`、`docs/type/type-patterns.md`、`docs/type/propositional-constraints/{atoms,theory-solvers}.md` 与 `AGENTS.md` §5，核查晚间基线 `eda1efb5` 在类型核心表示、依赖域分阶段实例化、运行时依赖类型、`BitVec<n>` 与 PTC 求解器上的实现状况。

### 4.1 两层类型表示（`TypeCore` / `TypeRef` / `TypeInterner`）零生产接入与 `EnvironmentPlan` 缺失

`docs/compilation/runtime-dependent-types.md` 规定的两层类型架构——以可 intern 的带洞 telescope `TypeCore` 表达已完成的编译期类型骨架，以引用端 `TypeRef` 携带运行时替换列表（共享 `TypeCore` ID 仅作为比较起点而不等于完整类型相等），并以 `EnvironmentPlan` 管理跨边界隐藏运行时见证捕获——在晚间基线 `eda1efb5` 中**保持 0% 生产接入**：
- `compiler/nir/src/types.rs:1518-1713` 中的 `TypeCore`、`TypeRef` 与 `TypeInterner` 在整个工作区所有生产模块中**引用次数依然为 0**；
- `EnvironmentPlan` 在全仓 70.5 万行 Rust 代码中**出现次数依然为 0**；
- 所有编译阶段继续直接克隆传递 44 变体裸树 `nir::Term`。

---

### 4.2 依赖参数域（Completed Parameter Domains）下午四次扩展与未解除的底层边界

针对 `<T: Type, x: T>` 在 `T = Type` 时动态将 `x` 的期望分类从 `Sort::ComptimeValue` 升级为 `Sort::Type` 的机制，今日下午刚进入晚间窗口前后的 4 次提交（`9a2afad2`、`30d5b9ad`、`e22603b9`、`b09107e7`）补齐了午间尚未覆盖的四个前端调用点：
1. **代数效应操作实例（`9a2afad2`）**：在效应请求与处理器匹配操作实例时接入了依赖域完成化，修复了效应参数依赖前置 `Type` 时的分类失配；
2. **CMTT 生成器输入与默认值（`30d5b9ad`）**：将推迟的 `Type` 与值默认实参保留在同一推断帧内，待前置声明域完成后再施加分类约束；
3. **预推断数据包与属性（`e22603b9`）**：在 packet、property 与延迟输入预推断中传递声明域并保持源求值顺序；
4. **嵌套上下文部分结果传递（`b09107e7`）**：在源顺序生成器输入边界处区分未决依赖值域与固定值域，向内层候选传递部分已知类型证据。

尽管覆盖面有所扩大，但该机制的**三项结构性限制**在晚间基线中依然原封未动（各提交自身的 `Limitations:` 节亦明确记录了剩余缺口）：
1. **纯语法字面判等 `domain == Term::Primitive(Primitive::Type)`**：
   - `compiler/nir/src/nominal_parameters.rs:524-531` 依然仅做纯语法树替换 `instantiate_admitted_parameters` 后直接判等 `if domain == Term::Primitive(Primitive::Type)`；任何需要通过纯编译期函数计算才能规约为 `Type` 的依赖域（如 `<K: Tag, x: ComputeDomain(K)>`）无法在 `nir` 参数准入层触发求值，因而无法升级为 `Sort::Type`；
2. **推断元变量 `Term::Meta { id, sort }` 的静态 `Sort` 锁死与轮次依赖**：
   - 元变量创建时 `sort` 仍静态固定，必须依赖前序轮次先将 `T` 具体解为 `Primitive::Type` 后，后续轮次才能更换槽位 `Sort`；同时 `30d5b9ad` 与 `b09107e7` 的提交说明也指出，特定参数展开（spread-specific）推断、推测性 CMTT 数据结果提示以及任意普通表达式内部嵌套的上下文调用仍受固定 `Sort` 消费者或缺少通用构造调度的限制；
3. **仅限编译期分类（`Sort::Type` / `Sort::ComptimeValue`），不触及 `Sort::Runtime`**。

---

### 4.3 运行时依赖类型（`lift` / `Term::Runtime`）零实现与 `BitVec<n>` 类型签名符号位宽阻断

1. **运行时依赖类型实现度仍为 0%**：
   - 前端词法/语法/HIR 中仍无 `lift` 构造；
   - `elaboration/src/program.rs:3705-3730`、`open_functions.rs`、`expression_values/bindings.rs`、`constants.rs` 与 `lexical_inputs.rs` 继续在一切类型与子句位置拦截并报错拒绝所有运行时参数和局部变量；
   - `Term::Runtime(RuntimeId)` 除 `elaboration/src/program/effects.rs` 内部效应占位符外无任何用户类型构造点，而用户运行时依赖效应继续返回 `"not yet implemented"`；运行时分支无 GADT 类型精细化。
2. **`BitVec<n>` 在表达式层已入字节码，但在类型签名层依然拒绝一切抽象符号位宽**：
   - 下午提交 `eefb650b`（`feat(comptime): compile dynamic BitVec type construction`）将值表达式位置的 `nir::ExprKind::BitVecType(width)` 接入了字节码指令 `Op::PrepareBitVecType` / `Op::BitVecType`（`comptime_compiler/src/lib.rs:1967-1984`）；
   - 然而，由于底层 `nir::Primitive::BitVec(usize)`（`nir/src/types.rs:42`）依然将位宽硬编码为宿主 `usize` 整数而非 `Term`，在任何类型注解、结构体字段或泛型函数签名位置（`elaboration/src/program.rs:3801-3859`）写 `BitVec<n>` 时，只要 `n` 是尚未具体化的编译期参数，依然当场报错：
     ```text
     BitVec width is still an abstract comptime value; symbolic widths are not supported at this type formation boundary
     ```
   - 开放泛型函数检查器 `open_functions.rs`（8,991 行）也依然受制于 40 行封闭语法白名单 `describable_open_type`。

---

### 4.4 PTC（命题类型约束求解器）晚间核查：全天零改动，15/19 规范原子与 CDCL 缺失未变

核查 `git diff 4119faeb..eda1efb5 -- compiler/ptc/`，**`compiler/ptc` 在过去 10 小时内改动力度为 0 行**（维持 3,301 行 `src/`），与 `docs/type/propositional-constraints/{atoms,theory-solvers}.md` 的差距完全保持午间状态：
- **搜索内核**：`Search::solve`（`ptc/src/lib.rs:1407-1463`）仍为无 CDCL、无冲突子句学习、无增量撤销栈的朴素递归 DPLL，每次 `check_theory` 从零重建 `Classes` 并查集；
- **原子与理论覆盖度**：`ptc::Atom`（`lib.rs:24-29`）仍仅有 4 个变体——`TypeEqual`（仅限根项 `Sort::Type`，拒绝顶层 `Sort::ComptimeValue` 等式）、`Kind`（仅实现 21 种规范分类中的 9 种）、`Trait`（仅做未解释函数 EUF 同余，不查 `impl` 候选库，且 `model_atom` 恒返回 `None` 导致 `UnknownReason::UnvalidatedModel`）、`IntLe`（仅支持 `x + c1 <= y + c2` 双变量整数差分逻辑，不支持一般线性算术）；
- **整块缺失的 15 类规范原子与理论**：`A03`（子类型）、`A04`（`MATCH/REL`）、`A05`–`A08`（`LAYOUT` 内存布局理论）、`A09`（内部关联类型归约）、`A11`（资源分类公理）、`A13`（`BV` 位向量理论）、`A14`–`A15`（`SEQ` 序列与列表拼接理论）、`A16`–`A17`（开集行多态理论）、`A18`（纯布尔谓词同步）、`A19`（有界量词 `forall`/`exists`）实现度仍均为 **0%**。

---

## 第五章：Elaboration 多求值器架构、增量 Query、CMTT / 反射 / ABI 与宏系统晚间评估

### 5.1 `elaboration` 五套并存检查/求值机制与单查询无依赖图 `middle::Db` 现状

1. **`elaboration` 内部五套并存机制未做收敛**：
   - `compiler/elaboration/src/program/`（晚间增至 **98,958 行**）内部依然同时维护着：（1）主 `Checker` + 外部 VM 调用桥、（2）8,991 行的开放泛型专用检查器 `open_functions.rs`、（3）逾 3,000 行的常量部分求值器 `constants.rs`（`PartialStagedValue`）、（4）CMTT 生成器草稿数据层 `cmtt/generators/`，以及（5）静态标量与已知模式窥孔折叠器 `normal/{known_patterns,known_scalars}.rs`。
2. **增量 Query 系统（`compiler/query` & `compiler/middle`）全天零改动**：
   - `compiler/middle/src/queries.rs:101-137` 中全编译器依然**只有唯一 1 个粗粒度查询 `hir_package: Arc<QueryCache<(), Arc<HirPackageBox>>>`**；
   - `compiler/query/src/lib.rs:19-22` 依然无依赖图（`DepNode` 仅为占位符）、无增量失效传播，每次编译重建整个 `Db` 从头批处理执行所有前端、类型、编译期与物化阶段。
3. **函数模板与派生策略展开的整包克隆及 `"not implemented"` 断层未变**：
   - `compiler/elaboration/src/program/function_templates.rs:20` 入口依然执行 `let mut package = source.clone();` 克隆整包 HIR，且共享 CMTT 函数体模板展开（第 `24-28` 行）、函数模板子句替换（第 `60-64` 行）、显式模板参数兼容性检查（第 `66-70` 行）以及 `derivation.rs:39-44` 中带子句参数的 `derive fn` 策略实例化依然全部直接报错 `"not implemented"`。

---

### 5.2 CMTT、反射、类型构建器、属性 ABI 与宏系统晚间状态

1. **CMTT 上下文 `Type` 计算限制仍在**：
   - `compiler/elaboration/src/program/cmtt/generators/type_inputs.rs:15-39`（`generator_required_type`）依然要求非闭合（`!free.is_empty()`）的上下文 `Type` 计算必须在定义检查当刻就具备静态已知的结果身份，否则直接拒绝（`"contextual Type computation requires a result identity known during definition checking"`）。
2. **类型构建器（`StructBuilder` / `EnumBuilder`）**：
   - 下午提交 `502a2c0f` 将 `ExprKind::{BuildStruct, BuildEnum}` 接入了字节码指令 `Op::CheckDefinitionBuild` / `Op::BuildDefinition`，提交 `ddc7f087` 在 `library/meta/definitions/structs.fl:36-60` 新增了从有序 `Object` 批量导入具名类型字段的 `StructBuilder.from_object` 与 `add_fields_from_object`；
   - 但源语言公开的构建器 API 依然**仅能构建无泛型参数、无 `where`/`requires` 子句的具体单态结构体与枚举**（尽管底层 Rust `hir::definitions` 已有组装泛型结构体/枚举/函数/Trait/`impl` 的内部测试接口，见 `development/builtin-packages-domains.md:100-120`，源语言 `meta` 包尚未暴露泛型名义构建、函数构建、Trait 构建或 `impl` 构建器）。
3. **反射（`library/meta/reflection/structure.fl`）与属性 ABI（`^attrs.abi(.c)`）**：
   - `library/meta/reflection/structure.fl` 全天 **0 行改动**（仍仅 46 行、7 个结构体/枚举字段与变体查询函数），函数签名反射、Trait 成员与实现反射、属性反射以及目标内存布局反射（`size_of`/`align_of`/`offset_of`）在 `meta` 中仍为 **0 实现**；
   - 工作区未提交文档 `docs/comptime/attribute.md` 与 `docs/functions/calls-and-returns.md` 进一步明确确认：`attrs.abi(.c)` 与 `--emit attributes` / `--emit merged-attributes` 目前仅完成编译期 `Object` 求值与命名属性合并检查，**ABI 信息进入类型检查、调用检查与后端降码尚未接通**，带 `^attrs.abi(.c)` 的函数在普通 NIR 编译中仍被直接拒绝。
4. **构造宏与词法模板宏（`docs/macro/`）**：
   - `docs/macro/construction-macro.md`（`@use`, `@path(...)`, `@path { ... }`, `{{ ... }}`, `TokenBuffer`, 4 种宏定义）与 `docs/macro/template-macro.md`（`define id N { ... }`, `$id`）在晚间基线中保持 **0% 实现**。


---

### 5.3 模式匹配结构拆解（`nir::pattern_structure` / `comptime_compiler::patterns`）与回退边界核查

今日下午提交 `25c464d5`、`32bfadd0`、`a2af56e5`、`ccc28432` 在 `compiler/nir/src/pattern_structure.rs`（245 行）与 `compiler/comptime_compiler/src/patterns.rs`（341 行）中新增了一整套模式结构降码体系，旨在把原本整棵嵌套在字节码指令里的 `nir::Pattern` 拆解为线性字节码指令与事务型作用域栈。晚间逐行审计其实际覆盖范围与边界如下：

1. **已拆解进入线性字节码的模式结构**：
   - `compiler/nir/src/pattern_structure.rs:14-142`（`Structure` 与 `View::from_pattern`）把 `Tuple`（位置字段）、`Record`（具名字段与 rest 绑定）、`Variant`（枚举变体判别与位置/记录载荷）、`AnonymousRecord`（匿名记录字段提取）、`OptionalPresent`（可选值存在分支）以及 `ErrorResult`（`Ok` / `Err` 双路载荷）统一提取为扁平化的结构头描述符；
   - `compiler/nir/src/pattern_structure.rs:144-245`（`TypeStructure::from_pattern`）把类型值模式（`TypeHead::NormalForm` 位置/具名实参、`TupleType`、`Pointer`、`Optional`、`ErrorResult`、`Nominal` 泛型实参、`TraitObject`）映射为 `Op::BeginTypePattern`、`Op::TypePatternField` 与 `Op::FinishTypePattern` 指令序列；
   - `compiler/comptime_compiler/src/patterns.rs:28-235`（`lower_pattern_outcome`）把顺序模式组合子 `PatternKind::Then`、布尔守卫 `Guard`、观察重映射 `Observe` / `Remap` 以及分支回溯模式 `PatternKind::Or` 全部编译成显式控制流跳转与事务作用域管理指令（`Op::EnterPatternScope`、`Op::CommitPatternScope`、`Op::RollbackPatternScope`）；
   - `compiler/comptime_interpretor/src/bytecode.rs:30-98`（`PatternScope`）在 VM 运行时维护绑定快照（`saved_bindings`）与循环累加器栈深度，当 `Or` 左侧分支失配或 `Guard` 求值为假时，由 `leave_scope` 撤销当前模式分支写入的局部寄存器槽位，而无需回退到树解释器重新求值整条 `match` 臂。

2. **仍然保留 `Arc<Pattern>` 或整函数回退的真实边界**：
   - **叶子模式仍以 `Op::MatchPattern { pattern: Arc<Pattern>, .. }` 驻留字节码**：在 `compiler/comptime_compiler/src/patterns.rs:259-282` 中，`PatternKind::Wild`、`Unit`、`OptionalAbsent`、`Literal` 等基础叶子节点并没有被编译为独立的无 AST 标量判等指令，而是继续克隆整棵 `Arc<Pattern>` 放入 `Op::MatchPattern`，在执行期回调 `Interpreter::match_pattern`（`compiler/comptime_interpretor/src/matching.rs`）完成叶节点比较；
   - **CMTT 代码证据模式 `PatternKind::CodeEvidence` 100% 阻断字节码降码**：在 `compiler/comptime_compiler/src/patterns.rs:309-311` 中，只要函数中任意一处 `match` 或 `if let` 出现 `PatternKind::CodeEvidence`（即对 quoted code 执行上下文模式匹配），`lower_pattern_outcome` 立即返回 `None`，导致外层函数整体放弃字节码编译并整函数退回树解释器 `self.eval`；
   - **模式嵌套深度硬预算回退**：`patterns.rs:296-301` 对模式递归拆解施加了固定深度预算（`CopyBudgetExhausted::Depth`），超出深度的深层嵌套模式同样触发 `None` 并整函数退回树解释器；
   - **类型模式匹配在 `NominalValue` 伪装列表前的语义断层仍未弥合**：尽管 `Op::BeginTypePattern` 已把 `TypeStructure` 编译成字节码指令，其底层运行时语义依然调用与 `matching.rs` 相同的类型头解构逻辑——一旦某个泛型或 `NormalForm` 实参在跨阶段冻结时落入了 `Term::NominalValue`（如非 `Type` 元素的 `meta.List<Integer>`），类型模式解构器依然无法将其还原为列表结构元素，只能视作不可拆解的原子常量项。

---

### 5.4 三套跨阶段值归一化、冻结与作用域恢复管线的职责重叠及状态阻断核查

在权威设计（`docs/type_system/dependent.md` 与 `AGENTS.md` §5“Elaboration 与 comptime interpretation／invocation 交织；冻结稳定残余和契约，不冻结活动推断变量、等待者或候选事务”）中，编译期运行时值与类型系统规范项之间应当具有单一、正交的表示边界。晚间对全仓代码的交叉核查表明，当前编译器在 `elaboration` 与 `comptime_interpretor` 之间实际上**并行维护着三套彼此独立、覆盖集合各不相同的值转换管线**：

| 管线模块与核心入口 | 所在 Crate 与行数 | 接收输入与产出目标 | 特殊处理与硬性拒绝边界 |
|---|---|---|---|
| **管线 A：作用域内局部归一化**<br>`optional_normal_term_at`<br>(`elaboration/src/program/normal/values.rs:1-258`) | `compiler/elaboration`<br>258 行 | `comptime_interpretor::Value` -> `Option<nir::Term>`（允许保留当前参数环境中的 `Term::Bound`） | 第 `45-56` 行将无捕获 `Value::FunctionInstance` 转为 `Term::FunctionValue`；对 `List` 仍按元素是否全为 `Value::Type` 拆分为 `TypeListValue` 与其他列表；拒绝闭包、指针、可变存储与代码值。 |
| **管线 B：闭合调用导出冻结**<br>`value_to_closed_term` 等<br>(`comptime_interpretor/src/normal_terms.rs:1-970`) | `compiler/comptime_interpretor`<br>970 行 | `comptime_interpretor::Value` -> 闭合 `nir::Term`（严禁任何自由 `Bound` 变量逃逸出独立求值会话） | 第 `285-305` 行刚享受完 VM 统一 `Value::List` 之后立即将其重新劈成 `Term::TypeListValue` 与伪装 `DefId` 的 `Term::NominalValue`；递归施加节点拷贝预算。 |
| **管线 C：依赖契约跨作用域恢复**<br>`restore_required_packet`<br>(`elaboration/src/program/required/restore.rs:4-306`) | `compiler/elaboration`<br>306 行 | 跨作用域求值产出的 `Value` + 参数望远镜映射 -> 恢复到调用方作用域的 `Value` / `Term` | 今日晚间新增 `d8f4ab10` 与 `eda1efb5`：遍历 11 类聚合 `Value`（`Type`、`Tuple`、`List`、`Struct`、`Enum`、`Object`、`Optional`、`ErrorResult`、`Newtype`、`TraitObject`、`FunctionInstance`）重写作用域绑定身份；但在第 `265-277` 行对 **`Code`、`Closure`、`RuntimeTraitMethod`、`Pointer`、`Storage`、`ComptimeReference` 一律硬性阻断报错**。 |

这一三轨并立结构的客观后果是：
1. **每增加一种新的编译期值能力，必须在三处手工同步**：今日晚间为了让无捕获具名函数实例作为 NF 实参跑通，提交链不得不先后在 `elaboration/src/program/normal/values.rs`、`comptime_interpretor/src/normal_terms.rs` 与 `elaboration/src/program/required/restore.rs`（提交 `eda1efb5`）三处分别补齐对 `Value::FunctionInstance` 的重写与身份还原逻辑；
2. **第一等高阶编译期值与 CMTT 代码值无法穿越依赖契约恢复边界**：由于 `restore.rs:265-277` 明确拒绝 `Value::Closure` 与 `Value::Code`，任何返回捕获闭包或 quoted code 且其返回类型带有依赖参数作用域契约的编译期函数，在跨越契约恢复阶段时都会被直接阻断，无法作为通用一等编译期值在依赖签名间自由传递；
3. **语义发布依然靠整包克隆而非事务型增量 overlay**：正如 `development/builtin-packages-domains.md:135-136` 所自述，`elaboration::definitions::publish` 在每次验证一批编译期生成的类型草稿时，依然**克隆出一份完整的候选 `hir::Package` 及其索引副本**（仅把复制容量计入预算），并在克隆包上重跑检查，尚未实现增量候选事务层。

---

### 5.5 编译器内部 `hir::definitions` 组装能力与源语言 `meta.definitions` 公开接口的落差核查

结合 `compiler/hir/src/definitions/`、`compiler/elaboration/tests/generated_*.rs`、`development/builtin-packages-domains.md:100-136` 与 `library/meta/definitions/` 的双向对账可以确认，当前编译器在“编译期定义生成”这一维度上呈现出显著的**“内部 Rust 组装接口远宽于源语言 Flurry 公开 API”**的不对称状态：

1. **编译器内部 Rust 侧已具备的 HIR 组装与语义发布入口**：
   - `hir::definitions` 内部已经实现了 `assemble_struct_definition`（支持泛型子句、字段类型表达式、默认值与嵌套成员）、`assemble_enum_definition`（支持泛型子句、配置与变体载荷）、`assemble_function`（含 `NormalForm` 工厂标记）、`assemble_trait`、`assemble_impl`、`assemble_associated`、`assemble_type_alias` 与 `assemble_newtype`；
   - 上述内部接口仅通过 Rust 集成测试（如 `generated_structs.rs`、`generated_enums.rs`、`generated_type_declarations.rs`、`generated_normal_forms.rs`）在编译器进程内直接由 Rust 代码拼装 HIR 节点并调用 `elaboration::definitions::publish` 进行验证。

2. **源语言 Flurry `library/meta/definitions/` 实际暴露给用户的公开能力**：
   - 源语言层面仅有 `library/meta/definitions/structs.fl`（120 行）与 `library/meta/definitions/enums.fl`（202 行）两个文件，且底层仅接通了 `.build_struct'builtin`（`nir::ExprKind::BuildStruct`）与 `.build_enum'builtin`（`nir::ExprKind::BuildEnum`）两个内置原语；
   - `StructBuilder` 内部仅持有 `(name: ?Symbol, field_names: List<Symbol>, field_types: List<Type>)` 三个字段，既无泛型参数列表字段，也无字段默认值表达式、`where`/`requires` 约束子句或可见性控制字段；
   - `EnumBuilder` 内部同样仅持有变体名称与单态载荷 `Type` 列表，不支持任何泛型枚举生成；
   - `assemble_function`、`assemble_trait`、`assemble_impl`、`assemble_type_alias`、`assemble_newtype` 在 `.symbol'builtin` 注册表、`nir::ExprKind` 以及 `library/meta/` 中**完全没有对应的源语言绑定与公开 Builder 类型**。Flurry 用户代码在 `.fl` 源文件中目前完全无法以编程方式生成任何泛型类型、任何函数、任何 Trait 或任何 `impl` 块——`AGENTS.md` §3 所强调的“从编译器能力、库公开接口到用户用例的完整路径”在定义生成子系统上仍停留在单态结构体与单态枚举两项最小子集。


---

## 第六章：六大内置包（`library/`）36 文件全量对账与后端 `IIR` / `materialization` 边界晚间评估

### 6.1 六大内置包 36 个 `.fl` 文件全量清单与实现状态核查

截至晚间提交 `eda1efb5`，`library/` 目录下共包含 **6 个内置包、36 个 `.fl` 源文件、总计 3,911 行 Flurry 代码**（较下午 `4119faeb` 的 3,676 行净增 `+235` 行）。以下按包与文件路径逐一列出全部 36 个文件的精确行数与实际实现状态：

| 包名 | 源文件路径 | 行数 | 下午以来变动 | 实际承载内容与完成度边界 |
|---|---|---:|---|---|
| **`builtin`** | `library/builtin/lib.fl` | 39 | 0 | 包根模块导出与 `builtin.prelude` 公开重导出面 |
| **`builtin`** | `library/builtin/primitives.fl` | 30 | 0 | `u8`..`usize`、`i8`..`isize`、`f16`..`f128`、`bool`、`char`、`str`、`void`、`never`、`Type`、`BitVec` 集中 `typealias` |
| **`builtin`** | `library/builtin/types/tuple.fl` | 6 | 0 | `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;` |
| **`builtin`** | `library/builtin/types/option.fl` | 79 | 0 | 运行时 `OptionalOps` Trait 及 `impl OptionalOps for ?T`（12 个方法） |
| **`builtin`** | `library/builtin/types/result.fl` | 66 | 0 | 运行时 `ErrorResultOps` Trait 及 `impl ErrorResultOps for !E T`（10 个方法） |
| **`builtin`** | `library/builtin/numeric/comparison.fl` | 237 | 0 | 数值与基础标量比较、极值与饱和/检查运算辅助协议 |
| **`builtin`** | `library/builtin/numeric/math_intrinsics.fl` | 386 | 0 | 面向 `f16`/`f32`/`f64`/`f128` 与整数的运行时 LLVM `host-intrinsic.*` 泛型数学包装 |
| **`builtin`** | `library/builtin/protocols/conversion.fl` | 9 | 0 | `From` / `Into` 转换协议最小声明 |
| **`builtin`** | `library/builtin/protocols/iterator.fl` | 570 | 0 | `Iterator` / `IntoIterator` 协议及适配器结构体集合（全库单文件最大模块） |
| **`builtin`** | `library/builtin/protocols/meta_list_patterns.fl` | 15 | 0 | `meta.List` 模式匹配协议桥接钩子 |
| **`builtin`** | `library/builtin/protocols/native_resources.fl` | 23 | 0 | 原生资源生命周期底层协议声明 |
| **`builtin`** | `library/builtin/protocols/ops.fl` | 79 | 0 | 算术、位运算与索引运算符重载 Trait 声明 |
| **`builtin`** | `library/builtin/protocols/patterns.fl` | 17 | 0 | 自定义模式解构与观察重映射协议声明 |
| **`builtin`** | `library/builtin/protocols/resources.fl` | 120 | 0 | `Once`（含 `impl Once for T where T {}`）、`Drop`、`Move`、`Copy`、`Clone` 资源能力定义 |
| **`builtin`** | `library/builtin/protocols/traits.fl` | 327 | 0 | `PartialEq`、`Eq`、`PartialOrd`、`Ord`、`Hash`（含 `comptime_hash`）及标量/文本实现 |
| **`builtin`** | `library/builtin/text_impl/bytes.fl` | 23 | 0 | `str` 字节长度与单字节访问固有/辅助方法（顶部含重复 `.symbol'builtin` 绑定） |
| **`meta`** | `library/meta/lib.fl` | 29 | `+5` | 包根导出、`List` 集中绑定及 `meta.prelude`（导出 `ComptimeOptionalOps`、`ComptimeErrorResultOps` 等） |
| **`meta`** | `library/meta/bindings.fl` | 153 | `+13` | 28 项集中 `.symbol'builtin` 绑定 + 120 行绕过 `TyPlaceholder` 的具名包装函数（下午新增 `object_slice`） |
| **`meta`** | `library/meta/data/integer.fl` | 82 | **`+63`** | 下午 `694b2d28` 扩充：`Integer` 固有方法 `to_usize`、`from_usize`、`div_trunc`、`rem_trunc`、`abs`、`div_euclid`、`rem_euclid`、`gcd`、`lcm` |
| **`meta`** | `library/meta/data/list.fl` | 448 | **`+41`** | `List<T>` 固有方法集；下午 `362a91c9` 新增 `dedup_by` 与 `is_sorted_by` |
| **`meta`** | `library/meta/data/object.fl` | 156 | **`+79`** | 有序键值 `Object` 固有方法；下午 `b9aab821`、`5a23d5ea` 新增 `slice`、`replace_range`、`foreach`、`fold`、`filter`、`flat_map` |
| **`meta`** | `library/meta/data/optional.fl` | 73 | 0 | 编译期 `ComptimeOptionalOps` Trait 及 `impl ComptimeOptionalOps for ?T` |
| **`meta`** | `library/meta/data/errors.fl` | 61 | 0 | 编译期 `ComptimeErrorResultOps` Trait 及 `impl ComptimeErrorResultOps for !E T` |
| **`meta`** | `library/meta/definitions/structs.fl` | 120 | **`+32`** | 单态 `StructBuilder`；下午 `ddc7f087` 新增 `from_object` 与 `add_fields_from_object` |
| **`meta`** | `library/meta/definitions/enums.fl` | 202 | 0 | 单态 `EnumBuilder`（无泛型参数、无约束子句支持） |
| **`meta`** | `library/meta/numeric/scalar_math.fl` | 386 | 0 | 与 `builtin/numeric/math_intrinsics.fl` 逐行同构的 `comptime-intrinsic.*` 编译期数学副本 |
| **`meta`** | `library/meta/reflection/structure.fl` | 46 | 0 | 仅 7 个名义结构体/枚举字段与变体查询函数；函数、Trait、属性与布局反射为 0 |
| **`build`** | `library/build/lib.fl` | 6 | 0 | `build` 包根导出 |
| **`build`** | `library/build/info/mode.fl` | 7 | 0 | 编译模式查询（顶部私自重绑 `Symbol = .Symbol'builtin`） |
| **`build`** | `library/build/info/package.fl` | 28 | 0 | 包元数据查询（顶部私自重绑 `Object`、`Symbol`、`Type`、`str`、`.object_get'builtin`） |
| **`build`** | `library/build/info/target.fl` | 31 | `+2` | 目标平台查询（下午仅加 `use builtin.bool;`，未清理第 `3-7` 行 4 处重复 `.symbol'builtin`） |
| **`attrs`** | `library/attrs/lib.fl` | 8 | 0 | `attrs` 包根与 `attrs.prelude` |
| **`attrs`** | `library/attrs/calling_convention/constructors.fl` | 12 | 0 | `abi` 属性构造器（顶部私自重绑 `Symbol`、`Object`） |
| **`attrs`** | `library/attrs/staging/phase.fl` | 4 | 0 | 阶段属性标记最小声明 |
| **`std`** | `library/std/lib.fl` | 10 | 0 | **纯空壳重导出**（无 `String`、无 `mem`、无分配器、无容器、无 I/O） |
| **`verification`** | `library/verification/lib.fl` | 2 | 0 | 仅模块占位的空包（按协议暂缓高级验证内容） |

---

### 6.2 `.symbol'builtin` 全库逐行审计与 33 项 `TyPlaceholder` 无类型内置操作限制

对照 `AGENTS.md` §5 强制规定（“必须先在六个内置包内部的集中绑定层建立具名绑定……已有绑定应复用，不得在各使用处重复绑定”），晚间对全部 36 个 `.fl` 文件中的所有 `'<identifier>` / `'builtin` 语法节点进行了零遗漏扫描：

1. **合规的集中绑定层（共 4 个文件）**：
   - `library/builtin/primitives.fl:4-30`：集中建立全部基础标量类型、`Type` 与 `BitVec` 的 `pub typealias`；
   - `library/builtin/types/tuple.fl:6`：集中建立 `Tuple = .Tuple'builtin`；
   - `library/meta/lib.fl:4`：集中建立 `List = .List'builtin`；
   - `library/meta/bindings.fl:4-31`：集中建立 `Integer`、`Symbol`、`Code`、`Object`、`StructBuilder`、`EnumBuilder` 及 22 项 `meta` 操作原语绑定。

2. **仍在普通业务模块中散落与重复建立 `.symbol'builtin` 绑定的违规点（共 6 个文件、19 处原始访问）**：
   - `library/builtin/protocols/traits.fl:1-5`：在协议实现文件顶部直接绑定 `.str_byte_length'builtin`、`.str_byte'builtin`、`.symbol_byte_length'builtin`、`.symbol_byte'builtin` 与 `.integer_representation'builtin`（共 5 处）；
   - `library/builtin/text_impl/bytes.fl:1-2`：再次重复绑定 `.str_byte_length'builtin` 与 `.str_byte'builtin`（共 2 处，与 `traits.fl:1-2` 完全重复）；
   - `library/attrs/calling_convention/constructors.fl:1-2`：不复用 `meta` 已公开导出的类型，私自重新定义 `typealias Symbol = .Symbol'builtin;` 与 `typealias Object = .Object'builtin;`（共 2 处）；
   - `library/build/info/mode.fl:1`：私自重新定义 `typealias Symbol = .Symbol'builtin;`（1 处）；
   - `library/build/info/target.fl:3-7`：私自重新定义 `Symbol`、`Integer`、`Object` 及 `.object_get'builtin`（共 4 处；尽管今日下午提交 `cbc2388e` 修改了该文件第 1 行并为其接通了字节码 `Op::ReadBuildMetadata`，这 4 处重复绑定原封未动）；
   - `library/build/info/package.fl:1-6`：私自重新定义 `Object`、`Symbol`、`Type`、`str`（连 `builtin.prelude` 默认导出的 `Type` 与 `str` 都重新用 `.Type'builtin` / `.str'builtin` 绑了一遍）以及 `.object_get'builtin`（共 5 处）。

3. **33 项操作型 `.symbol'builtin` 无法赋予一等 Flurry 函数类型的编译器根因**：
   - 在 `compiler/elaboration/src/program/builtin_bindings.rs:4-40`（`OPERATION_BINDING_NAMES`，今日下午新增 `"object_slice"` 后增至 **33 项**）与第 `169-171` 行中，编译器硬性强制所有操作型内置绑定在 `const` 声明处**必须写作无类型占位符 `_`（`H::TyPlaceholder`）**，一旦库作者尝试为其写出真实的多态或依赖函数签名，编译器立即报错：`"builtin operation binding '...' must omit an explicit const type annotation or use '_'"`；
   - 正因为这 33 个操作原语在类型系统中没有合法的一等函数类型，`library/meta/bindings.fl:37-153` 不得不手写 120 余行二次转发包装函数（如 `fn list_append<T: Type>(items: List<T>, item: T) -> List<T>`），通过固定形状的直接调用触发 `elaboration` 内部针对每个内置操作名的专用类型检查分支。

---

### 6.3 下午新增 `meta` 数据接口与底层 `list_append` 叠加后的真实渐近复杂度核查

今日下午 `library/meta/` 在 `integer.fl`、`list.fl`、`object.fl` 与 `structs.fl` 四个文件中新增了十余个公开方法。将源语言实现与 `comptime_interpretor` 运行时原语逐行联立分析后，可精确测算出它们的真实执行特征：

1. **`meta/data/integer.fl:22-82`（新增 9 个精确整数算术方法）**：
   - 新增 `to_usize`、`from_usize`、`div_trunc`、`rem_trunc`、`abs`、`div_euclid`、`rem_euclid`、`gcd`、`lcm` 全部以 `impl Integer` 固有方法提供，符合 `AGENTS.md` §3“固有方法直接定义在该类型的固有 `impl` 中”的要求；
   - 配合下午提交 `8e4516a4`（将 `integer_to_usize` / `integer_from_usize` 移入字节码 `Scalar` 路径），`gcd` 中的欧几里得 `while current_rhs != zero` 循环在纯编译期上下文中已可全程驻留字节码寄存器执行。

2. **`meta/data/list.fl` 中 `sort_by` / `dedup_by` 与底层 `list_append.rs` 的高阶复杂度退化**：
   - 如第二章 `2.5` 节所证，`compiler/comptime_interpretor/src/list_append.rs:5-98` 在每次执行单元素 `append` 时，即使满足 `Arc::make_mut` 原地追加条件，仍会对前缀所有元素做 **3 遍完整的 `O(N)` 扫描与深度步数计费**；
   - 在此底层之上审视 `library/meta/data/list.fl` 的算法实现：
     - 今日新增的 `dedup_by`（第 `409-430` 行）在 `while index < total` 循环中逐元素调用 `output = output.append(candidate)`，对长度为 `N` 且无相邻重复的列表产生 $\sum_{i=1}^{N} \Theta(i) = \Theta(N^2)$ 次元素扫描与 VM 步数消耗；
     - 已有的归并排序 `sort_by` / `merge_sorted_by`（第 `333-397` 行）在每一层归并合并长度为 `M` 的两个有序子表时，都在 `while` 循环中逐元素执行 `output = output.append(...)`（耗费 $\Theta(M^2)$），跨 $\log N$ 层递归累加后，**名义上的归并排序在当前 VM 中的真实时间复杂度与步数计费高达 $\Theta(N^2)$（主项由顶层合并 $\Theta(N^2)$ 主导，常数因子含 3 倍全表扫描，且每层递归切片 `slice` 亦重复拷贝）**，稍大规模的编译期列表排序即会迅速撞上默认 `max_steps = 10_000` 上限。

3. **`meta/data/object.fl:92-156` 与 `meta/definitions/structs.fl:36-60` 的循环拼接开销**：
   - 提交 `5a23d5ea` 为 `Object.slice` 引入了先借用切片再按区间拷贝底层条目的优化，使单次 `slice` 避免了整表克隆；
   - 但同批新增的 `Object.filter`（第 `129-142` 行）、`Object.flat_map`（第 `144-155` 行）在 `while` 循环内每命中一项就构造单元素对象并调用 `output = output.concat(...)`（每次克隆整个已有 `Object` 条目数组），而 `StructBuilder.add_fields_from_object`（`structs.fl:40-59`）则在循环中连续调用 `names.append(entry.key)` 与 `types.append(field_type)`，在字段数增长时同样全部呈现 $\Theta(K^2)$ 渐近复杂度。

---

### 6.4 `?T` 与 `!E T` 双阶段协议的字节码新通路及文档内部残留冲突

1. **字节码覆盖变化（对比下午报告）**：
   - 下午基线 `4119faeb` 时，由于字节码尚不支持动态 Trait 方法调用，即便 `ComptimeOptionalOps` 与 `ComptimeErrorResultOps` 的简单取值方法也 100% 退回树解释器；
   - 晚间基线 `eda1efb5` 在合入提交 `2ad01831`（`ExprKind::TraitMethod` 编译为 `Op::ResolveTraitCall` + `Op::CallResolved`）与 `5b0b5b07`（捕获闭包字节码构造）之后，在 `self.graph.is_none()` 的独立求值器会话中，`?T` 与 `!E T` 的双阶段 Trait 方法（含接收闭包的高阶组合子 `map`、`and_then`、`unwrap_or_else`）已经能够进入字节码 VM 执行；但在 `self.graph.is_some()` 的物化 `IIR` 会话中，它们仍随整个 VM 开关一并退回树解释器。
2. **协议文档内部与命名规则残留的两处不一致**：
   - `AGENTS.md` 第 `80` 行写明“可选类型与错误限定类型的方法是作者确认的例外：通过分别面向 runtime 与 comptime 的 trait 提供，两阶段保留相同方法名，不添加 `comptime_` 前缀”，紧接着第 `81-82` 行却仍保留着旧段落“可选类型与错误限定类型也直接使用固有实现……不需要新增 `OptionalOps`、`ErrorResultOps` 等承载方法的 trait；现有此类接口属于待迁移实现”，两段相邻规则在 `AGENTS.md` 内部直接冲突（当前库代码执行的是第 `80` 行的双 Trait 方案）；
   - `library/builtin/protocols/traits.fl:24` 中的 `Hash` Trait 依然保留着带阶段前缀的 `comptime fn comptime_hash(self) -> u64` 方法名。

---

### 6.5 `math` 386 行双包镜像重复与 10 行空壳 `std` 晚间核查

1. **`math` 双轨 intrinsic 镜像零收敛**：
   - `library/builtin/numeric/math_intrinsics.fl`（386 行，绑定 `host-intrinsic.*`）与 `library/meta/numeric/scalar_math.fl`（386 行，绑定 `comptime-intrinsic.*`）以及 `compiler/luna/assets/language-items.conf:21-112` 中的双套条目在晚间基线中**一字未改**，同一批初等数学函数依然在运行期与编译期被拆成两套完全平行的库文件与语言项表。
2. **`std` 包仍为 10 行空壳**：
   - `library/std/lib.fl` 全天 **0 行改动**，依然仅有 10 行对 `builtin` 基础原语的空重导出；`AGENTS.md` §5 明确点名的 `std.String`、`mem` 内存模块，以及动态集合、I/O、文件系统与并发标准库均尚未开始建设。

---

### 6.6 `IIR` 新增 `CallableIdentity`、原样包裹 103 变体 `nir` 与后端降码边界核查

晚间对后端中间表示 `compiler/iir`（2,390 行）与物化器 `compiler/materialization`（5,112 行）的代码核查揭示了以下客观事实：

1. **`iir::Package` 新增 `CallableIdentity` 表及其 `validate` 线性扫描开销**：
   - 提交 `7e7cc8cb` 在 `compiler/iir/src/lib.rs:35-47, 116` 为 `iir::Package` 新增了 `pub callable_identities: Vec<CallableIdentity>`，用于承接冻结在类型参数中的具名函数身份（`Term::FunctionValue { index }`，采用与实例池合并偏移的编码）；
   - 在 `compiler/iir/src/lib.rs:687-704` 的 `Package::validate` 校验逻辑中，每当在任意类型或表达式里的 `nir::Term` 树中遇到一个 `Term::FunctionValue { index }` 节点且其指向 `callable_identities` 区间时，校验器都会执行一次 `self.callable_identities.iter().any(|entry| entry.id.0 == callable_index)` 线性全表扫描，当包内函数值类型参数与可调用身份条目增多时形成 $O(|T_{\text{fn}}| \times |C|)$ 的二次校验开销。

2. **`IIR` 依然没有独立的后端表达式与类型定义，原样包裹 103 变体前端 `nir::program::Function`**：
   - `compiler/iir/src/lib.rs:95-115` 中的 `FunctionInstance` 结构体依然直接持有 `pub function: nir::program::Function`；
   - 这意味着 `IIR` 根本没有在类型系统层面剥离那数十种仅服务于编译期求值、CMTT 代码引用、反射观察与类型构建器的 `nir::ExprKind`（如 `Quote`、`BuildStruct`、`BuildEnum`、`ReflectedFieldCount`、`BitVecType` 等），而是依靠 `validate` 遍历整棵 `nir` 树做运行时黑名单断言来维持阶段边界。

3. **物化器 `InstanceKey` 中的 `TupleValue` 折叠特判与零依赖类型擦除保持未变**：
   - `compiler/materialization/src/staging.rs:8-9` 的模块注释与代码逻辑依然保持着针对冻结元组参数的 `TupleValue` 特殊折叠规则，以避免单态化实例键分裂；
   - 由于前端运行时依赖类型（`lift` 与运行时参数依赖索引）仍为 0% 实现，`materialization` 与 `llvm_backend` 中也完全不存在从运行时依赖类型核心（`TypeCore` + `EnvironmentPlan`）向物理内存布局（`Layout`）擦除的降码通道。


---

## 第七章：今日 44 次提交逐笔取证台账、权威设计规范逐条对账与晚间综合评估结论

### 7.1 今日午间（`4119faeb`）至晚间（`eda1efb5`）全部 44 次提交逐笔取证与残余边界台账

为完整留存今日下午 `13:38` 至晚间 `23:39` 十小时内 44 次提交（涉及 171 个文件、`+16,508 / -3,378` 行变更）在各子系统的真实作用与架构边界，下表按拓扑时间顺序对每一笔提交的代码落地事实与尚未消除的偏离边界逐一登记：

| 序号 | 提交哈希与标题 | 所属子系统 | 实际落地的代码与行为事实 | 该提交未触及或仍残留的设计偏离边界 |
|---:|---|---|---|---|
| 01 | `9a2afad2` `fix(effects): complete dependent domains across operation instances` | `elaboration` / 效应 | 在代数效应操作实例签名检查中为前置参数与后续依赖参数域建立分阶段补全，使后续参数类型可引用前序编译期参数。 | 仍基于 `Term` 树即时重写与 `Completed Parameter Domains` 局部补全，未建立 `TypeCore` + `EnvironmentPlan` 表示，亦不支持运行时参数提升依赖。 |
| 02 | `30d5b9ad` `fix(cmtt): stage dependent domains for generator inputs and defaults` | `elaboration` / CMTT | 为 CMTT 生成器输入参数及其默认值表达式补齐前置参数环境分阶段求值，允许后续参数域与默认值依赖前序编译期输入。 | `type_inputs.rs:15-39` 仍要求非闭合上下文 `Type` 计算在定义检查期即具静态已知身份，开放依赖类型生成仍被拒绝。 |
| 03 | `e22603b9` `fix(elaboration): complete dependent inputs in preliminary inference` | `elaboration` / 推断 | 在调用点初步类型推断（preliminary inference）阶段按望远镜顺序传播已决前置实参，修复后续依赖形参域在初推阶段拿不到前序绑定值的问题。 | `type_resolution` 里的 `MetaId` 仍绑定死板 `Sort::{Type, Value}`，高阶计算出的 `Type` 域仍未与语法 `Primitive::Type` 全面等价。 |
| 04 | `b09107e7` `fix(cmtt): evaluate contextual data arguments with partial contexts` | `elaboration` / CMTT | 允许 CMTT 上下文数据实参在部分已决上下文中执行分阶段求值，不再要求所有外围无关参数全部闭合后才启动数据实参检查。 | CMTT 数据草稿层仍独立于主 VM 运行，且 `PatternKind::CodeEvidence` 仍完全无法进入字节码编译器。 |
| 05 | `58f6bb5e` `feat(comptime): compile dynamic normal-form callable applications` | `comptime_compiler` / VM | 为动态求值得到的 `NormalForm` 可调用头部新增字节码指令 `Op::ApplyDynamicNormalForm`，不再对动态 NF 应用直接放弃字节码编译。 | 仅服务于内置 `.Tuple'builtin` / `.List'builtin` 等已注册 NF 头；用户自定义 `pure comptime fn -> Type` 仍因缺少 `NormalForm` 路由而无法受益。 |
| 06 | `08bbc132` `feat(comptime): compile computed ordinary callees` | `comptime_compiler` / VM | 将计算型普通被调表达式（如闭包变量、高阶函数返回值调用）编译为字节码 `Op::CallValue`，摆脱此前仅静态 `DefId` 直调才走字节码的限制。 | 被调函数若自身含 15 种未覆盖 `ExprKind`，或在 `self.graph.is_some()` 会话下执行，仍退回树解释器 `self.eval`。 |
| 07 | `5b0b5b07` `feat(comptime): construct captured closures in bytecode` | `comptime_compiler` / VM | 新增 `Op::MakeClosure`，支持在字节码寄存器帧上直接捕获外层词法寄存器构造 `Value::Closure`。 | `Op::MakeClosure` 内部直接包裹未降码的 `function: Arc<nir::ClosureFunction>` AST，闭包体直到每次被调用时才按需即时查表或重编译。 |
| 08 | `60d54ea7` `perf(comptime): reuse immutable owned invocation bytecode` | `luna` / `comptime_executor` | 在单次独立 `Invocation` 执行器内部让无图不可变调用共享已构建的 `Arc<Bytecode>` 句柄，减少同一次调用链内的重复拷贝。 | 跨查询（`memoization.rs`）每次仍从零新建 `Interpreter` 世界，进程级 `bytecode_cache` 跨调用复用率依然为 0%。 |
| 09 | `c35debad` `perf(comptime): reuse prepared default-expression bytecode` | `comptime_interpretor` / VM | 为函数缺省参数表达式缓存已编译的 `Arc<Bytecode>`，避免同一会话内每次省略实参都重跑 `compile_expression_value`。 | 缓存同样绑定在短命 `Interpreter` 实例的 `RefCell<HashMap>` 上，随单次查询结束即销毁；物化 `IIR` 会话下不启用。 |
| 10 | `7a0c654e` `feat(comptime): compile bit selections and concatenation` | `comptime_compiler` / `BitVec` | 将位向量单比特/区间选取（`BitSelect`、`BitRange`）与拼接（`BitConcat`）接入字节码指令集。 | 仅覆盖编译期值层位操作；类型位置 `BitVec<N>` 仍被硬化为 `Primitive::BitVec(usize)`，拒绝任何符号宽度参数 `N`。 |
| 11 | `c988536d` `feat(comptime): compile bit equality and representation conversion` | `comptime_compiler` / `BitVec` | 将 `BitVec` 相等比较与整数/位向量表示转换接入字节码指令执行。 | `Unknown` 四态位与精确定义位掩码仍只在解释器运行时数据结构维护，未进入类型级位宽代数。 |
| 12 | `ee92a200` `feat(comptime): compile defined representation reads` | `comptime_compiler` / `BitVec` | 将已定义位表示读取（`IntegerRepresentation`、`FloatBits` 等观察）编译进字节码路径。 | `.integer_representation'builtin` 在 `builtin/protocols/traits.fl:5` 仍以散落原始绑定方式直接声明。 |
| 13 | `624ac34f` `feat(comptime): compile fixed-range bit writeback` | `comptime_compiler` / `BitVec` | 新增静态固定区间的位向量位置写回（place writeback）字节码指令，支持局部比特段原地更新。 | `assign.rs` 中复杂嵌套左值路径仍保留对 `Op::AssignPlace { place: Arc<Expr>, .. }` 的 AST 级回退。 |
| 14 | `069b3b15` `feat(comptime): compile dynamic bit selection writeback` | `comptime_compiler` / `BitVec` | 新增动态索引/动态区间位向量位置写回字节码指令，补齐运行时计算偏移的位段赋值。 | 同样受 `self.graph.is_some()` 全局门控制约，在 `IIR` 物化图会话中完全不走该字节码路径。 |
| 15 | `b6740618` `feat(comptime): compile text and name observations` | `comptime_compiler` / 文本观察 | 将 `str` 与 `Symbol` 的字节长度及按下标取字节操作编译为字节码 `Op::ObserveTextOrName`，打通 `Hash::comptime_hash` 字节循环。 | `traits.fl:1-4` 与 `bytes.fl:1-2` 仍各自重复绑定 `.str_byte_length'builtin` 等原始内置符号。 |
| 16 | `70fed744` `feat(comptime): compile bitwise loops with program predicates` | `comptime_compiler` / 循环 | 放开含程序谓词/契约断言的位运算 `while` 循环进入字节码，消除位哈希与位扫描循环上的整函数回退。 | `ExprKind::For` 高层迭代循环本身仍为未降码的 `None` 节点（依赖前置 HIR/NIR 脱糖为 `while` 后才能入字节码）。 |
| 17 | `2ad01831` `feat(comptime): compile trait calls with interface contracts` | `comptime_compiler` / Trait | 将动态 `ExprKind::TraitMethod` 及关联接口契约检查编译为 `Op::ResolveTraitCall` + `Op::CallResolved`，打通泛型编译期协议分派。 | 每次分派仍通过解释器宿主方法查表并克隆契约信息，尚非扁平虚表偏移指令；`self.graph.is_some()` 下仍回退。 |
| 18 | `1bf3ccab` `feat(comptime): compile dynamic declaration instances` | `comptime_compiler` / 声明实例 | 将带动态泛型/编译期实参的声明实例化引用（`ExprKind::DeclarationInstance`）接入字节码求值。 | 实例化产出的类型身份对用户 `pure comptime fn -> Type` 仍无 `NormalForm` 头保护，函数体仍被直接求值展开。 |
| 19 | `25c464d5` `feat(comptime): lower sequential pattern computations to bytecode` | `nir` / `comptime_compiler` | 新增 `nir::pattern_structure`，将 `Then`、`Guard`、`Observe`、`Remap` 等顺序模式计算降为线性字节码跳转。 | 叶子模式（`Wild`、`Unit`、`OptionalAbsent`、`Literal`）仍包裹 `Arc<Pattern>` 走 `Op::MatchPattern`。 |
| 20 | `32bfadd0` `feat(comptime): compile transactional pattern alternatives` | `comptime_compiler` / `bytecode` | 引入运行时 `PatternScope` 与 `Enter/Commit/RollbackPatternScope` 指令，实现 `PatternKind::Or` 失配时的寄存器绑定事务回滚。 | `PatternKind::CodeEvidence` 仍 100% 拒绝降码，深层嵌套模式超深度预算后亦整函数退回 `self.eval`。 |
| 21 | `a2af56e5` `feat(comptime): compile nested value-structure patterns` | `nir` / `comptime_compiler` | 将嵌套的元组、结构体记录、枚举变体、匿名记录、可选值与错误结果模式递归展平为 `Op::CheckPatternStructure` / `PatternStructureField`。 | 模式解构的对象若是跨阶段冻结进 `Term::NominalValue` 的非 `Type` 列表，依然不可拆解。 |
| 22 | `ccc28432` `feat(comptime): compile computations inside Type patterns` | `nir` / `comptime_compiler` | 将 `Type` 值模式解构及其内部嵌套守卫/重映射计算编译为 `Op::BeginTypePattern` / `TypePatternField` / `FinishTypePattern`。 | 类型模式仅能解构 `Term` 已显式建模的特定头部，无法匹配用户自定义 `NormalForm`（因用户 NF 头尚未存在）。 |
| 23 | `362a91c9` `feat(meta): add adjacent grouping and sortedness queries` | `library/meta` | 在 `library/meta/data/list.fl` 新增固有方法 `List.dedup_by` 与 `List.is_sorted_by`（`+41` 行）。 | `dedup_by` 循环调用 `output.append`，受 `list_append.rs` 每次 3 遍 `O(N)` 全表扫描拖累，实际复杂度退化为 $\Theta(N^2)$。 |
| 24 | `7ca124e0` `feat(comptime): compile checked structure observations` | `comptime_compiler` / 反射 | 将现有的 7 项结构体/枚举字段与变体反射观察 `ExprKind` 编译为 `Op::ObserveReflectedStructure`。 | 仅加速既有 7 个窄反射原语；函数签名、Trait、属性与内存布局反射原语在编译器与 `meta` 中仍为 0。 |
| 25 | `502a2c0f` `feat(comptime): compile checked definition publication` | `comptime_compiler` / 定义构建 | 将单态结构体与枚举构建原语 `BuildStruct` / `BuildEnum` 编译为 `Op::CheckDefinitionBuild` / `Op::BuildDefinition`。 | 发布底层仍执行候选 `hir::Package` 整包克隆验证；源语言仍无法构建任何泛型类型、函数、Trait 或 `impl`。 |
| 26 | `cbc2388e` `feat(comptime): compile origin-bound build metadata reads` | `comptime_compiler` / `build` | 将调用点包来源绑定的构建元数据读取编译为字节码 `Op::ReadBuildMetadata`。 | `library/build/info/{mode,target,package}.fl` 顶部的 10 处散落重复 `.symbol'builtin` 绑定未做任何清理。 |
| 27 | `eefb650b` `feat(comptime): compile dynamic BitVec type construction` | `comptime_compiler` / `BitVec` | 在纯编译期值求值中将动态位宽 `ExprKind::BitVecType` 编译为 `Op::MakeBitVecType`，运行时检验宽度后构造 `Primitive::BitVec(w)`。 | 在静态开放类型表达式位置（`types.rs`），未决符号宽度 `BitVec<N>` 仍被立即拒绝，无法形成参数化位向量类型。 |
| 28 | `8e4516a4` `perf(comptime): execute integer conversions on the scalar VM path` | `comptime_compiler` / `Integer` | 将高精度 `Integer` 与 `usize` 之间的转换原语下沉到字节码标量栈/寄存器快速通道。 | 其他 30 余项 `.symbol'builtin` 操作绑定在前端仍强制使用 `TyPlaceholder`（`_`），无法拥有一等函数签名。 |
| 29 | `1dd6ee45` `feat(comptime): execute checked newtype transfers on the VM stack` | `comptime_compiler` / `newtype` | 将带契约检查的 `newtype` 包装与解包转换编译进字节码寄存器路径执行。 | 生成泛型 `newtype` 的源语言 `meta` Builder 仍未公开暴露。 |
| 30 | `b9aab821` `feat(meta): add ordered Object interval editing` | `library/meta` / `Object` | 在 `library/meta/data/object.fl` 新增 `slice`、`replace_range`、`foreach`、`fold`、`filter`、`flat_map` 等有序区间与高阶操作。 | `filter` 与 `flat_map` 在 `while` 循环中反复执行 `output.concat(...)` 整表拷贝，在条目数上呈 $\Theta(K^2)$ 复杂度。 |
| 31 | `5a23d5ea` `perf(comptime): borrow Object slices before copying selected entries` | `elaboration` / VM / `meta` | 新增第 33 个无类型内置操作 `.object_slice'builtin`，在 VM 中先借用区间再复制选中键值，降低单次 `Object.slice` 拷贝量。 | 新增的 `"object_slice"` 继续沿用 `OPERATION_BINDING_NAMES` 的 `TyPlaceholder` 特例机制，进一步扩大了无类型内置操作特判表。 |
| 32 | `7b5bebe6` `fix(comptime): separate invocation and native recursion limits` | `comptime_interpretor` / 递归 | 将 VM 字节码显式调用帧深度 `max_call_depth` 与宿主 Rust 递归深度 `native_recursion_depth` 拆离，纯字节码深递归不再误触 64 层宿主栈上限。 | 字节码一旦通过回调进入 `eval_expr` / `match_pattern` / 动态求值仍消耗宿主 Rust 栈，且 VM 仍无跨 Elaboration 的协程挂起/恢复帧。 |
| 33 | `694b2d28` `feat(meta): add exact Integer arithmetic methods` | `library/meta` / `Integer` | 在 `library/meta/data/integer.fl` 新增 `div_trunc`、`rem_trunc`、`abs`、`div_euclid`、`rem_euclid`、`gcd`、`lcm` 等 9 个固有方法。 | `math` 侧标量初等函数仍维持 `builtin` 与 `meta` 各 386 行的双轨重复文件。 |
| 34 | `ddc7f087` `feat(meta): construct struct drafts from ordered Object fields` | `library/meta` / `StructBuilder` | 在 `library/meta/definitions/structs.fl` 新增 `StructBuilder.from_object` 与 `add_fields_from_object`，打通 `Object` 到单态结构体的桥接。 | 循环追加字段名与类型列表依然触发 `list_append.rs` 逐次 3 遍全表扫描，且依然不支持泛型参数或默认值字段。 |
| 35 | `1857b865` `refactor(comptime): admit ordinary lists containing Type values` | `comptime_interpretor` | 让解释器普通 `Value::List` 路径合法接纳元素为 `Value::Type` 的列表并保持列表方法一致行为，为移除 `Value::TypeList` 铺路。 | 仅限解释器运行时 `Value` 层；`nir::Term` 层并未同步统一列表表示。 |
| 36 | `bddd2ffe` `refactor(comptime): produce ordinary lists for Type elements` | `comptime_interpretor` | 将解释器内原本构造 `Value::TypeList` 的列表字面量、变参收集与 `list_*` 原语全部改为产出普通 `Value::List`。 | 跨阶段冻结函数 `normal_terms.rs` 仍在出口处拦截 `Value::Type` 元素列表并转回专用 `Term::TypeListValue`。 |
| 37 | `88a1c7c6` `refactor(comptime): remove the specialized Type-list VM carrier` | `comptime_interpretor` | 正式从 `comptime_interpretor::Value` 枚举中删除 `Value::TypeList` 变体，消除 VM 内部值层的类型列表双轨制。 | `Value::Pointer` / `Storage` / `ComptimeReference` 仍在 VM 中存活；且 `nir::Term::TypeListValue`、`Role::TypeList` 与 13 处 `H::List` 硬编码原封未动。 |
| 38 | `d8f4ab10` `fix(elaboration): restore scoped types across aggregate results` | `elaboration` / 契约恢复 | 在 `required/restore.rs` 中递归遍历 `Tuple`、`List`、`Struct`、`Enum`、`Object`、`Optional`、`ErrorResult` 等聚合返回值以恢复作用域内类型参数引用。 | 同一 `restore.rs` 对 `Closure`、`Code`、`Pointer`、`Storage` 等返回载体仍直接报错拒绝，且形成了与 `normal/values.rs`、`normal_terms.rs` 并立的第三套转换管线。 |
| 39 | `2e007cbc` `fix(elaboration): expose staged inputs while checking type contracts` | `elaboration` / 契约检查 | 在检查函数返回类型与关联类型契约时暴露前序已分阶段求值的输入绑定，使返回契约能引用依赖实参的计算结果。 | 仍局限于编译期参数望远镜，运行时参数 `x: usize` 向类型契约的 `lift(x)` 通道仍为 0%。 |
| 40 | `e914b154` `feat(nir): require declaration evidence for callable NF inputs` | `nir` / `elaboration` | 新增 `Term::FunctionValue` 与声明级可调用证据校验，允许无捕获的具名函数/关联函数身份进入 `NormalForm` 参数类型检查（`normal_forms.rs:244-254`）。 | 仅放行静态具名无捕获函数身份，**捕获编译期环境的普通闭包（`Closure`）仍被明确排除在 NF 参数之外**；且用户自定义函数依然不能成为 `NormalForm` 头。 |
| 41 | `df044b80` `docs(dev): require final-language design before implementation` | `AGENTS.md` / 协作协议 | 在 `AGENTS.md` §1 写入强制开发原则：“实现任何语言内容之前，必须先想清楚它在最终 Flurry 中的位置……已有实现若偏离这一定位，应修正架构，不继续叠补丁”。 | 该提交为治理规范增补，其前后已积存的多轨补丁架构（如 44 变体 `nir::Term`、`Role` 三分硬编码、零引用的 `TypeCore`）尚未随之收敛。 |
| 42 | `7e7cc8cb` `feat(comptime): retain callable NF inputs through invocation and IIR` | `luna` / `iir` / `materialization` | 打通 `Value::FunctionInstance` / `Term::FunctionValue` 跨 `Invocation` 冻结、单态化实例键与 `iir::Package::callable_identities` 持久化的完整链路。 | `iir::Package::validate`（`iir/src/lib.rs:687-704`）对每个函数值 `Term` 执行 `callable_identities.iter().any(...)` 线性扫描；`IIR` 仍直接包裹 103 变体 `nir::program::Function`。 |
| 43 | `54b27452` `perf(comptime): index callable evidence per immutable world` | `comptime_interpretor` | 在 `DeclarationWorld` 构建阶段预建具名可调用声明索引表，使单次 `Interpreter` 内部按身份查找函数证据由线性扫包降为 $O(1)$ / $O(\log N)$ 索引查询。 | 由于 `luna/src/memoization.rs` 与 `invocation.rs` 每次查询仍重新构造全新的 `Interpreter` 与 `DeclarationWorld`，预建索引的固定建表成本在每次查询中都被重复支付（`memoization.rs:575, 623` 单次调用甚至建两次）。 |
| 44 | `eda1efb5` `fix(comptime): restore scoped named function results by identity` | `elaboration` / 契约恢复 | 在 `required/restore.rs:237-264` 补齐 `Value::FunctionInstance` 实参列表的作用域参数恢复，闭环依赖签名函数返回具名函数实例时的身份还原。 | 再次印证三套值转换管线需逐变体手工同步的现状；捕获闭包与 `Code` 依然在紧随其后的第 `265-277` 行被硬性拦截。 |


---

### 7.2 权威设计文档（`docs/`）与 `AGENTS.md` §5 逐条晚间对账总表

以下将权威设计文档（`docs/comptime/`、`docs/type_system/`、`docs/functions/`、`docs/macro/`）及 `AGENTS.md` 第 5 节《不得破坏的语义边界》中的每一项硬性契约，与晚间基线 `eda1efb5` 的真实代码状态逐条核对：

| 规范编号与权威出处 | 权威设计契约原文要点 | 晚间基线（`eda1efb5`）真实代码实现事实 | 晚间吻合度定性 |
|---|---|---|---|
| **S01**<br>`docs/comptime/overview.md`<br>`docs/functions/comptime_fn.md` | 编译期执行由统一、自包含的虚拟机承载，不依赖 AST 树遍历求值作为主干或隐式后备执行层。 | 字节码已扩展至 103 条指令、覆盖 88/103 种 `nir::ExprKind`；但（1）`bytecode.rs:628-633` 的 `self.graph.is_some()` 在全部物化 `IIR` 会话中 **100% 禁用字节码**；（2）15 种 `ExprKind`、`PatternKind::CodeEvidence` 及超深模式仍整函数回退 `self.eval`；（3）6 条字节码指令仍直接内嵌 `Arc<Expr>` / `Arc<Pattern>`；（4）跨查询每次重建 `Interpreter` 世界，进程级字节码缓存复用率为 0%。 | **主从倒置未解（局部覆盖率提升，物化主路径仍为 0% 字节码）** |
| **S02**<br>`AGENTS.md` §5<br>`docs/comptime/limits.md` | `comptime` 没有指针；`comptime` 方法的 `self` 使用值引用语义，解释器内部存储引用不得暴露为 `comptime` 指针类型或操作，亦不得要求 `Copy`/`Clone`。 | 源语言语法与 `library/meta/` 已移除 `*self` 接收者写法；解释器在今日提交 `88a1c7c6` 删除了 `Value::TypeList`，但 **`Value::Pointer`、`PointerTarget`、`Value::Storage` 与 `with_budgeted_pointer_copy_permission` 预算逃生门仍在 `comptime_interpretor` 核心值域中存活**。 | **表层语法已对齐，VM 内部仍残存指针值变体与逃生门** |
| **S03**<br>`AGENTS.md` §5<br>`docs/functions/comptime_fn.md:1190-1213` | Normal form 的头不展开；`Identity<T>` 不因函数体返回 `T` 就与 `T` 相等；NF 参数按签名接收普通 `comptime` 值。 | 今日晚间新增 `e914b154`..`eda1efb5` 允许无捕获具名函数实例作为内置 NF 参数并经 `Term::FunctionValue` 保留至 `IIR`；但**用户自定义 `pure comptime fn -> Type` 依然 0% 具备 `NormalForm` 头部保留机制**，调用时函数体仍被直接求值展开，且 `Role::{Opaque, Tuple, TypeList}` 与 `supported_input_type_with_collections_in` 白名单仍排除捕获闭包与用户 NF 头。 | **仅内置绑定与无捕获具名函数实参可用，用户定义 NF 头仍为 0%** |
| **S04**<br>`AGENTS.md` §5 | 不得为 `Tuple`、`meta.List<Type>` 或其他具体库定义设计特异语言规则；禁止将类型列表硬编码为 NF 参数类别、专用参数槽或唯一允许的变参收集类型。 | VM 值层已合并为单一 `Value::List`；但跨阶段冻结入口 `normal_terms.rs:285-305` **立刻将 `Value::List` 重新劈裂为专用 `Term::TypeListValue` 与伪装 `DefId` 的 `Term::NominalValue`**；`NormalFormArgument` 三变体枚举、`elaboration` 中 13 处 `H::List` 硬编码、11 处 `input as *const A as usize` 裸指针缓存键以及依赖展开 `Tuple<.Es = Es>` 失败均未消除。 | **VM 值层已统一，类型/IR/Elaboration 层特判原封未动** |
| **S05**<br>`AGENTS.md` §5<br>`docs/type_system/dependent.md` | 运行时依赖类型使用可 intern 的带洞结构（`TypeCore`）与引用端替换（`EnvironmentPlan`）；共享 core 不等于完整类型相等；支持 `lift` 将纯运行时值提升入类型索引。 | `compiler/nir/src/core_types.rs`（746 行）中的 `TypeCore`、`TypeRef`、`TypeInterner` 在整个 workspace 生产代码中仍保持 **0 引用**；`EnvironmentPlan` 全仓 **0 出现**；`lift` 关键字与运行时依赖类型索引保持 **0% 实现**；`BitVec<N>` 在静态类型位置仍硬化为 `Primitive::BitVec(usize)`，拒绝一切未决符号宽度参数 `N`。 | **核心架构未接线，运行时依赖类型为 0%** |
| **S06**<br>`AGENTS.md` §5<br>`docs/type_system/ptc.md` | PTC 只处理类型命题（含等式、Trait 蕴含、布尔组合与冲突学习 CDCL）；程序状态、内存与资源规格由程序验证层负责。 | 职责边界划分清晰（程序状态与移动/效应检查位于 `compiler/program_verification`，未混入 PTC）；但 `compiler/ptc`（1,528 行）全天 **0 行改动**，仍仅含 4 种原子 `Atom` 与朴素 `worklist` 不动点队列，无合取/析取/否定子句、无决策栈与冲突子句学习（CDCL）、无算术或位宽约束理论。 | **层间职责边界合规，求解器本体能力远未达设计规格** |
| **S07**<br>`AGENTS.md` §5 | Elaboration 与 `comptime` interpretation／invocation 交织；冻结稳定残余和契约，不冻结活动推断变量、等待者或候选事务。 | 交织目前通过同步阻塞式新建子 `Interpreter` 会话加三套并行的冻结/归一化/恢复管线（`normal/values.rs`、`normal_terms.rs`、`required/restore.rs`）模拟；VM 无可挂起等待未决 `MetaId` 的协程帧，且 `restore.rs:265-277` 阻断 `Closure` 与 `Code` 穿越依赖契约恢复边界。 | **局部同步阻塞桥接，无协程挂起交织且三套冻结管线分裂** |
| **S08**<br>`docs/comptime/cmtt.md`<br>`docs/comptime/reflection.md`<br>`docs/comptime/type-builder.md` | 完整的两阶段上下文模态类型论（CMTT）、覆盖类型/函数/Trait/属性/布局的编译期反射，以及支持泛型/函数/Trait/`impl` 的定义构建与发布。 | CMTT 非闭合上下文 `Type` 计算仍要求定义期静态已知结果身份，且 `PatternKind::CodeEvidence` 100% 退回树解释器；反射仅 46 行 7 个结构体/枚举查询函数；源语言构建器仅支持无泛型单态 `StructBuilder` / `EnumBuilder`（底层 Rust `hir::definitions` 虽有泛型及函数/Trait/`impl` 组装入口，但未向源语言公开，且发布仍靠克隆整包 `hir::Package`）。 | **CMTT 受限，源语言反射与定义构建仅交付最窄单态切片** |
| **S09**<br>`docs/comptime/attribute.md`<br>`docs/functions/calls-and-returns.md` | 函数 ABI 用属性（如 `^attrs.abi(.c)`）指定，不引入 `extern` 关键字；属性经编译期求值与合并后驱动类型检查、调用约定校验与后端降码。 | 未引入 `extern` 关键字；属性编译期求值产出 `Object` 与命名合并已可在 `--emit attributes` / `--emit merged-attributes` 观察，但**尚未接入函数类型检查、调用检查与 LLVM 降码**，带 `^attrs.abi(.c)` 的函数在常规编译中仍被直接报错拒绝。 | **前端求值已通，类型检查与后端 ABI 降码未接通** |
| **S10**<br>`docs/macro/construction-macro.md`<br>`docs/macro/template-macro.md` | 提供基于 `TokenBuffer` 的 4 类构造宏（`@use`、`@path(...)`、`@path { ... }`、`{{ ... }}`）以及词法级模板宏（`define id N { ... }`、`$id`）。 | 全仓除保留词测试外无宏展开器、无 `TokenBuffer` API、无模板宏预处理器，全天 **0 行改动**。 | **0% 实现** |
| **S11**<br>`AGENTS.md` §3 & §5 | Flurry 没有 `Option` 和 `Result`；`?T` 与 `!E T` 通过分别面向 runtime 与 comptime 的 Trait 提供同名方法（无 `comptime_` 前缀）；`Once` 在 `builtin.resources` 由泛型覆盖实现提供；`str` 在 `builtin`，`String` 在 `std`；`math` 归入 `builtin`。 | 已无标准库 `Option` / `Result` 枚举；`?T` / `!E T` 双阶段同名方法 Trait 已就位且晚间已能进入独立会话字节码（惟 `AGENTS.md:80-82` 自身残留相邻冲突段落，且 `Hash::comptime_hash` 仍带阶段前缀）；`Once` 覆盖实现合规；但 `math` 仍存在 `builtin` 与 `meta` 各 386 行的双份镜像重复，`std` 仅 10 行空壳（无 `String`、无 `mem`）。 | **核心类型契约已对齐，`math` 双轨重复与 `std` 空壳未解** |
| **S12**<br>`AGENTS.md` §5 | 禁止在使用处直接写 `.symbol'builtin`；必须在六个内置包集中绑定层建立具名绑定，其余代码复用绑定，不得在各使用处重复绑定。 | `builtin/protocols/traits.fl`、`builtin/text_impl/bytes.fl`、`attrs/calling_convention/constructors.fl`、`build/info/{mode,target,package}.fl` **共 6 个非绑定层业务文件仍残留 19 处散落或重复的 `.symbol'builtin` 绑定**；且 `builtin_bindings.rs` 强制全部 **33 项**操作型绑定使用无类型占位符 `_`（`TyPlaceholder`）。 | **仍存在 6 文件 19 处散落/重复绑定与 33 项无类型特例** |
| **S13**<br>`AGENTS.md` §5 | `IIR` 保留高级特征，不预设为 SSA；其中类型的 `comptime` 部分必须完成，合法 `runtime` 依赖仍可存在；每层 IR 同步实现稳定 Lisp 风格 S-expression `Display`。 | `IIR` 非 SSA 且提供 S-expression dump；但 `iir::FunctionInstance` **直接原样包裹前端 103 变体的 `nir::program::Function`**，未在 IR 类型定义上剥离纯编译期节点；新增 `callable_identities` 在 `Package::validate` 中引入按引用点的线性全表扫描；合法 `runtime` 依赖在 `IIR` 与前端一样为 0%。 | **阶段隔离靠运行时黑名单校验而非独立 IR 类型定义** |


---

### 7.3 晚间检查三时点（`2026-10-29` -> `4119faeb` -> `eda1efb5`）综合评估结论

综合昨日初查（`2026-10-29`）、今日午间检查（`4119faeb`，`13:38`）与今晚最新基线（`eda1efb5`，`23:39`）跨 30 个编译器 Crate（**705,282 行 Rust 代码**）与 6 个内置库包（**36 个 `.fl` 文件、3,911 行 Flurry 代码**）的全量源码取证，可以将当前 Flurry（`luna`）编译器与 `docs/` 权威设计之间的真实关系客观归纳为以下六个维度的事实结论：

#### 一、今日十小时 44 次提交的真实进展定性：在既有双轨骨架上大幅横向拓宽了独立求值器的字节码覆盖面，并消除了两处表层值分裂

与午间基线 `4119faeb` 相比，今日下午至晚间的 44 次提交并非停滞不前，而是在三个明确可见的局部战线上交付了实质性行为变化：
1. **独立编译期求值会话（`self.graph.is_none()`）内的字节码指令覆盖率由“窄标量快速路径”跃升至“覆盖大多数一阶与高阶控制流”**：`comptime_compiler::Op` 从 53 条扩充至 **103 条**，`nir::ExprKind` 的字节码分支覆盖数从约 45 种提升至 **88 / 103 种**。午间完全退回树解释器的捕获闭包构造（`Op::MakeClosure`）、动态被调值与动态 Trait 方法分派（`Op::CallValue` / `Op::ResolveTraitCall`）、`BitVec` 位选取/拼接/区间写回、嵌套值结构与 `Type` 模式匹配及 `Or` 事务回滚（`PatternScope`）、7 项反射观察、单态结构体/枚举构建发布、`build` 元数据读取、`newtype` 检查转换以及 `Integer` <-> `usize` 标量转换，在晚间均已能在无物化图的独立求值会话中留驻字节码循环，且纯字节码调用帧深度已与 64 层宿主 Rust 递归深度（`native_recursion_depth`）解耦。
2. **解释器运行时 `Value` 内部消除了 `Value::TypeList` 专用变体**：提交链 `1857b865` -> `bddd2ffe` -> `88a1c7c6` 让 `comptime_interpretor::Value` 内部的 `List<Type>` 与普通 `List<T>` 统一共享单一 `Value::List` 载体，结束了此前同一 `meta.List` 在解释器内存里还要按元素是否为 `Type` 分装两种枚举变体的状态。
3. **内置 `NormalForm` 参数与跨阶段依赖契约打通了“无捕获具名函数身份”**：提交链 `e914b154` -> `7e7cc8cb` -> `54b27452` -> `eda1efb5` 在 `Value::FunctionInstance`、`nir::Term::FunctionValue`、`DeclarationWorld` 预建索引、`restore_required_packet` 与 `iir::Package::callable_identities` 之间贯通了静态具名函数的身份传递，同时 `meta` 库补充了 `Integer` 精确算术、`List` 相邻分组/有序性查询、`Object` 区间切片/高阶变换与 `StructBuilder.from_object`。

#### 二、编译期虚拟机（Comptime VM）的核心架构偏离：主从倒置、物化图全量旁路、世界重建与高阶复杂度退化依然原封未动

尽管字节码指令数量在十小时内翻倍，对照“真正通用、自包含的编译期虚拟机”这一设计定位，底层运行模型的结构性偏离并未因指令扩充而发生质变：
1. **物化主路径 100% 旁路字节码**：`compiler/comptime_interpretor/src/bytecode.rs:628-633` 顶部的 `if self.graph.is_some() { return self.eval_function(...); }` 分支原封未动——凡是在携带已物化 `IIR` 图的会话中触发的编译期执行，今晚新增的全部 50 条字节码指令与模式降码器执行率严格为 **0%**，100% 退回 25,650 行的 AST 树遍历解释器。
2. **字节码与 AST 树强耦合，非独立低层 IR**：103 条指令中有 6 条指令（`MakeClosure`、`MatchPattern`、`AssignPlace`、`EvalDynamic` 等）直接内嵌 `Arc<nir::Expr>` 或 `Arc<nir::Pattern>` 并在运行时回调树解释器；另有 `Quote`、`For`、异步/句柄效应与 `PatternKind::CodeEvidence` 等 15 种表达式和模式直接整函数放弃字节码编译。
3. **无持久化 VM 实例与无跨阶段协程挂起帧**：`compiler/luna/src/memoization.rs` 与 `invocation.rs` 仍在每次独立求值查询时从零构造并随后销毁整座 `Interpreter` 与 `DeclarationWorld`（`memoization.rs:575, 623` 在单次调用中甚至连续构造两套完整世界），致使 `bytecode_cache` 与今晚新增的 `54b27452` 可调用声明索引在跨查询间完全无法留存复用；VM 遇到未决类型推断元变量时依然无法挂起栈帧等待 Elaboration 唤醒。
4. **基础容器原语的渐近复杂度失真直接拖垮上层标准库算法**：`list_append.rs:5-98` 单次追加执行 3 遍 `O(N)` 扫描与线性步数计费的机制未变，导致今晚在字节码上运行的 `List.dedup_by`、`StructBuilder.from_object` 均呈 $\Theta(N^2)$ 复杂度，而 `meta.List.sort_by` 归并排序更退化为 $\Theta(N^2)$ 宿主耗时与步数消耗；同时 VM 内部依然保留着违背“编译期无指针”原则的 `Value::Pointer` 与 `with_budgeted_pointer_copy_permission` 预算逃生门。

#### 三、`NormalForm`、`Tuple` 与 `meta.List<Type>` 的通用性偏离：VM 内部刚合流，跨阶段边界立即重新劈裂，用户定义 NF 仍为 0%

晚间代码最典型地展现出“局部层消除特判、相邻层立刻重建特判”的结构张力：
1. **冻结出口重劈 `Value::List`**：`Value::TypeList` 刚从 VM 中移除，`comptime_interpretor/src/normal_terms.rs:285-305` 就在跨阶段冻结出口按“元素是否全为 `Value::Type`”将 `Value::List` 重新一分为二——`List<Type>` 落入硬编码变体 `nir::Term::TypeListValue`，而 `List<Integer>` 等任意其他元素列表则被强行塞入伪装 `DefId` 的不可拆解黑盒 `nir::Term::NominalValue`，导致非 `Type` 列表在类型系统与类型模式匹配中完全丧失列表结构。
2. **专用分类器与特判全面驻留**：`Role::{Opaque, Tuple, TypeList}` 三分硬编码、`NormalFormArgument::{Value, TypeList, Function}` 专用枚举、`elaboration` 中 13 处 `H::List` 硬编码、11 处 `input as *const A as usize` 宿主裸指针地址缓存键、以及 `Tuple<.Es = Es>` 依赖展开失败在晚间基线中悉数保留。
3. **用户自定义 `NormalForm` 与捕获闭包实参仍被彻底阻断**：只有编译器硬编码的内置符号拥有 `Term::NormalForm` 头部保留权；任何用户在 Flurry 源码中编写的 `pure comptime fn Identity<T: Type>() -> Type { T }` 依然被直接求值展开为 `T`；今晚放行的可调用 NF 实参也严格限定为无捕获具名函数声明，普通捕获闭包在 `normal_forms.rs` 与 `restore.rs` 双双被拒。

#### 四、依赖类型核心表示、位宽参数化与 PTC 求解器偏离：设计蓝图级数据结构仍处于 0% 接线状态

1. **`TypeCore` / `EnvironmentPlan` 零接线与运行时依赖类型零实现**：`compiler/nir/src/core_types.rs` 里的 `TypeCore`、`TypeRef`、`TypeInterner` 依然在全仓生产代码中 **0 引用**，整个类型检查器仍直接克隆和递归替换 44 变体的庞大 `nir::Term` 树；运行时参数向类型索引提升的 `lift` 机制与运行时依赖类型擦除通道保持 **0% 实现**。
2. **`BitVec` 动静态分裂**：下午提交 `eefb650b` 虽让纯编译期值求值能够动态算出具体 `usize` 并拼出 `Primitive::BitVec(w)`，但在开放泛型函数的参数/返回值静态类型位置上，一切依赖符号宽度的 `BitVec<N>` 仍因无法立即可求值为宿主机 `usize` 而被 `types.rs` 直接拒绝。
3. **PTC 保持 4 原子朴素队列**：`compiler/ptc` 全天零改动，距离 `docs/type_system/ptc.md` 设计的布尔子句组合与冲突驱动子句学习（CDCL）类型命题引擎仍有代际落差。

#### 五、前端 Elaboration 复杂度、跨阶段转换管线与元编程/宏系统现状：多套平行机制并存，源语言公开能力远窄于内部桩件

`compiler/elaboration` 单 Crate 生产代码在今晚已膨胀至 **102,424 行**（占全编译器生产代码总量的 **29.2%**），内部同时并存着 5 套求值/折叠器与 3 套彼此独立且需逐变体手工同步的值冻结/归一化/契约恢复管线（`normal/values.rs`、`normal_terms.rs`、`required/restore.rs`）；增量编译层 `middle::Db` 依然只有唯一 1 个粗粒度 `hir_package` 查询，无任何细粒度依赖图；语义发布（`definitions::publish`）与函数模板展开依然依赖克隆整包 `hir::Package`。在用户可见的元编程与语言扩展面上，源语言 `meta.definitions` 仅暴露无泛型的单态 `StructBuilder` / `EnumBuilder`（远窄于编译器内部 Rust `hir::definitions` 已有的组装桩件），反射仅 46 行 7 个结构体/枚举查询函数，`^attrs.abi(.c)` 尚未接入类型检查与后端降码，构造宏与词法模板宏保持 **0% 实现**。

#### 六、内置包生态（`library/`）与后端 `IIR` 边界现状：`meta` 工具面持续丰富，但绑定纪律违规、双轨重复、空壳 `std` 与 `IIR` 包裹前端 `nir` 未变

`library/meta/` 今日净增 233 行实用数据操作与构建辅助接口，且 `?T` / `!E T` 的编译期协议方法已可在无图会话中跑在字节码之上；与此同时，6 个非集中绑定业务文件中的 **19 处散落/重复 `.symbol'builtin` 绑定**、前端强制使用无类型占位符 `_` 的 **33 项操作型内置绑定**、`builtin` 与 `meta` 各 **386 行的双份镜像 `math` 文件**、仅 **10 行空重导出的 `std` 包**，以及后端 `iir::FunctionInstance` **直接原样包裹前端 103 变体 `nir::program::Function`**（并新增 `Package::validate` 对 `callable_identities` 的线性扫描校验）等结构性现状，在晚间基线 `eda1efb5` 中均如实保留。

以上即为 `2026-10-30` 晚间基线（`eda1efb5`）下 Flurry 编译器与内置包相对于 `docs/` 权威设计及 `AGENTS.md` 语义边界的完整客观取证评估。


---

### 7.4 审计期间并发合入的 17 次提交（`eda1efb5..62ebf424`）及工作区在途变更最新增量核查

在本报告自 `23:39`（锚点 `eda1efb5`）启动全仓静态取证至完稿期间，`dev` 分支并发合入了 **17 次新提交**（推进至最新 `HEAD` `62ebf424`），同时工作区存在一处围绕跨作用域闭包恢复的在途未提交改动。为保证晚间报告与仓库最新现场零时差对齐，现将这 17 次增量提交与工作区在途快照的真实变化及残余边界补充登记如下：

1. **`pure comptime trait` 阶段专属接口与编译期成员优先级机制落地（共 12 次提交：`7537260a`、`6de9789e`、`125ac293`、`831a0737`、`c312c5a6`、`8c850eaf`、`f1c05039`、`09b2930c`、`bdd4c6c9`、`78cf7d4d`、`847685c6`、`76a5cd60`）**：
   - **已交付事实**：`docs/comptime/the-comptime-phases-of-traits.md` 正式定义了 `pure comptime trait`（仅编译期阶段接口，方法执行阶段与纯度相互独立，非限定编译期成员查找优先匹配编译期专属接口）；语法解析器、`ast_lowering`、`hir`、`resolve` 与 `elaboration` 随即将 `pure comptime trait` 身份、词法可见 Trait 收集计划、具体接收者方法与继承方法发现、隐式关联可调用源解析及通配导入（glob）按相关成员消歧完整打通；`library/meta/data/optional.fl:6` 与 `library/meta/data/errors.fl` 已将 `ComptimeOptionalOps` 与 `ComptimeErrorResultOps` 声明为 `pub pure comptime trait`，使 `?T` 与 `!E T` 在同时默认导入 `builtin.prelude` 与 `meta.prelude` 的编译期上下文中可直接做非限定同名方法调用而不触发双 Trait 歧义。
   - **未改变的边界**：`AGENTS.md:81-82` 中关于“不需要新增 `OptionalOps`、`ErrorResultOps` 等承载方法的 trait”的遗留冲突文本仍未同步清理；`Hash::comptime_hash`（`builtin/protocols/traits.fl:24`）仍保留 `comptime_` 方法名前缀；字节码侧对 Trait 方法调用的执行仍受 `bytecode.rs:628-633` 的 `self.graph.is_some()` 全局门控限制。

2. **`library/meta` 容器遍历与受检索引查询补充（共 2 次提交：`4967e7fc`、`62ebf424`）**：
   - **已交付事实**：`4967e7fc` 完成了 `Object` 的 `foreach`、`fold`、`filter`、`flat_map` 及文档/集成用例闭环；`62ebf424` 在 `library/meta/data/list.fl` 新增了接收精确 `Integer` 下标并返回外层可选值的 `List.get`、`List.first`、`List.last`（保留嵌套可选层与不透明 `Type` 身份）。
   - **未改变的边界**：如第六章 `6.3` 节所核查，`Object.filter` / `flat_map` 的循环 `concat` 与 `List` 构造类方法的循环 `append`（底层 `list_append.rs` 逐次 3 遍 `O(N)` 扫描）依然维持 $\Theta(N^2)$ 渐近复杂度。

3. **CLI 命令工作流与原生库示例规范化（共 3 次提交：`da097ddb`、`25d0989b`、`9241fe17`）**：
   - **已交付事实**：`da097ddb` 在单二进制 `luna` CLI 中引入了面向子命令的编译器工作流入口；`25d0989b` 与 `9241fe17` 清理了 `development/examples/host-library-*.fl` 示例中的原始 `.symbol'builtin` 访问，并在示例层改用 `Tuple<.Es = Es>` 具名实参传递已有类型列表。
   - **未改变的边界**：`library/` 六大内置包正式源码中的 **6 个业务文件 19 处散落/重复 `.symbol'builtin` 绑定**（见 `6.2` 节清单）并未随示例清理而消除。

4. **工作区在途未提交改动快照（`compiler/comptime_interpretor/src/scoped_restore.rs` 与 `elaboration/src/program/required/restore.rs`）**：
   - 当前工作区未提交文件 `scoped_restore.rs`（427 行）正在为 `Value` 增加 `restore_scoped_types`，尝试在跨作用域返回结果中克隆并重写捕获闭包（`Closure`）与局部共享存储（`Storage`）内部携带的类型参数；
   - 即便计入该在途草稿，其自身顶部注释（`scoped_restore.rs:7`：`"Cycles and contextual code need separate transport rules"`）亦明确证实：**循环引用图与 CMTT 上下文代码值（`Value::Code`）仍无法跨越该传输边界**，且该文件进一步使跨阶段值转换逻辑扩展至第四处维护点，同时 `NormalForm` 参数白名单（`normal_forms.rs:244-254`）对捕获闭包与用户自定义 `NormalForm` 头的排除仍完全不变。