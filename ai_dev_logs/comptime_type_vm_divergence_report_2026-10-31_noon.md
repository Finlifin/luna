# Flurry（`luna`）编译器与内置库实现—设计符合度午间检查报告（2026-10-31 午报）

- **检查时间**：`2026-10-31 11:37 — 12:12 CST`（午间检查）
- **检查仓库与基线**：`/home/fin/luna`，分支 `dev`，主取证锚点 `a4b51d13`（并在第七章 `7.5` 节完整覆盖完稿前并发合入至实时最新 `HEAD` `4c22288c` 的全部 5 次增量提交；对比昨夜 `2026-10-30` 晚报锚点 `eda1efb5` / `62ebf424`、昨日午报基线 `4119faeb` 与前日初查基线 `2026-10-29`）
- **权威语义与架构依据**：作者已确认结论、现行正式设计文档 `docs/` 全集，以及 `AGENTS.md`（含第 1 节架构定位原则、第 3 节内置包固有实现纪律与第 5 节不得破坏的语义边界）
- **评估边界声明**：本报告严格保持纯客观静态取证定位，**仅核查并呈现当前编译器（`compiler/`）与内置包（`library/`）的真实代码实现同权威设计之间的对齐进展、实际运行机制与现存结构性偏离，不涉及任何改动设想或规划陈述**。

---

## 第一章：午间基线概况、夜间至晨间 64 次新提交演进全貌与十二维四时点对比总表

### 1.1 过去 12 小时（`eda1efb5..a4b51d13` 共 81 次提交 / `62ebf424..a4b51d13` 新增 64 次提交）演进体量与投向分布

自昨夜 `23:39` 晚间检查主锚点 `eda1efb5` 至今日 `11:36` 午间 `HEAD` `a4b51d13`，`dev` 分支在 12 小时内共合入 **81 次提交**（涉及 `310` 个文件、`+23,777` 行插入、`-5,564` 行删除）；其中自昨夜晚间报告完稿截面 `62ebf424`（`01:27`）至今日 `11:36` 的 10 小时内，又密集推进了 **64 次全新提交**（涉及 `245` 个文件、`+18,955` 行插入、`-5,353` 行删除）。

全仓代码规模随之发生如下量化变化：
- **Rust 编译器工作区（30 个 Crate）**：总行数由昨夜 `eda1efb5` 的 `705,282` 行增长至 **`719,727` 行**（净增 `+14,445` 行），其中 `src/` 目录代码由 `350,531` 行增至 **`355,808` 行**（净增 `+5,277` 行；注目变化包括 `elaboration/src/` 由晚间峰值回落重组至 `100,504` 行，`comptime_interpretor/src/` 增至 `45,986` 行，`nir/src/` 增至 `25,179` 行，`query/src/` 由占位层扩充至 `835` 行），`tests/` 目录测试代码由 `354,751` 行增至 **`363,919` 行**（净增 `+9,168` 行）；
- **Flurry 六大内置包（`library/`）**：源文件数由 36 个增至 **39 个 `.fl` 文件**（新增 `library/meta/data/text.fl`、`library/meta/text_impl/bindings.fl` 与 `library/meta/definitions/fields.fl`），总行数由昨夜的 `3,911` 行增长至 **`4,120` 行**（净增 `+209` 行，集中于 `builtin` `+60` 行与 `meta` `+149` 行）。

对 `62ebf424..a4b51d13` 这 64 次夜间至晨间提交逐笔拆解可见，开发活动高度聚焦于**五大具体战线**，其中既有对昨日报告所列部分表层分裂的实质清理，也出现了新的规范违背点：

1. **退役 `nir::Term::TypeListValue` 与 `nir::ExprKind::TypeListValue`，统一列表冻结载体并引入元组声明布局证据（36 次提交）**：
   - 昨夜晚间报告指出：虽然解释器内部删除了 `Value::TypeList`，但跨阶段冻结边界 `normal_terms.rs` 立刻将 `Value::List` 重新劈裂为 `Term::TypeListValue` 与伪装 `Term::NominalValue`。今日清晨提交链（`32039b11`、`4e6c3f44`、`d237f9ef`、`48b0fae0`、`9b98426c`、`07f71606`、`bfc636a5`、`9de87074`）正式**从 `nir::Term` 中删除了 `Term::TypeListValue` 变体**（`Term` 由 44 变体缩减为 **43 变体**），并**从 `nir::ExprKind` 中删除了 `ExprKind::TypeListValue`**（`ExprKind` 由 103 变体缩减为 **102 变体**）；所有准入后的 `meta.List<T>`（无论 `T` 是否为 `Type`）现统一由 `nir::comptime_values::freeze_admitted_list`（`compiler/nir/src/comptime_values.rs:32-73`）编码为保留精确声明域 `ty = NormalForm(List, [T])` 的 `Term::NominalValue`；
   - 同步推进了 10 余次针对 `Tuple` 的重构（`b483feef`、`ee7c73ed`、`8dbcafab`、`7beeec5e`、`ccb6abfb`、`f151a4f9`、`af12b21b`、`f9fbbdab`、`695fb8e6`），将多处散落的元组字段还原与覆盖率检查改为查询声明侧收集器布局元数据（declaration layout evidence）；
   - **但此轮重构严格止步于内置 `List` 与 `Tuple` 的冻结编码层**：`BuiltinCallable::{List, Tuple}`、`Role::{Opaque, Tuple, TypeList}`、`supported_input_type_with_collections_in` 对一切用户自定义 `NormalForm` 类型的封锁、用户源码 `pure comptime fn -> Type` 0% 头部保留、`NormalFormArgument` 第二微型 AST 及 11 处宿主裸指针 `usize` 映射键依然悉数保留。

2. **打通跨作用域返回结果中无环捕获闭包（`Closure`）、共享存储（`Storage`）与上下文代码见证（`Code`）的类型参数恢复（2 次提交：`3cbdf0ec`、`3d0b39f6`）**：
   - 新增 `compiler/comptime_interpretor/src/scoped_restore.rs`（`594` 行），将昨夜在 `required/restore.rs` 中被硬性拦截报错的 `Value::Closure`、`Value::Storage` 与 `Value::Code`（表达式与模式代码见证）纳入跨调用方望远镜作用域的类型恢复，保持有向无环共享关系且不与生产方存储单元发生别名共享；
   - **残余边界**：环状捕获/存储图、内部指针与值引用仍被拒绝，且捕获闭包与 `Code` 依然不能冻结为 `nir::Term` 充当 `NormalForm` 类型实参，三套并行的跨阶段值转换管线依旧分立。

3. **CMTT 上下文函数签名依赖输入表示与生成器分阶段 `Type` 绑定（8 次提交：`20940b41`..`ca243e92`、`1bb8d3e7`）**：
   - 在 `nir` 上下文代码签名中引入依赖输入表示与防捕获替换，使 CMTT 生成器能够绑定普通分阶段 `Type` 输入、保留上下文展开包中的 `Type` 证据并补全 `Type` 默认值；
   - **残余边界**：`generator_required_type`（`type_inputs.rs:49-50`）仍拒绝定义检查期无静态已知结果身份的开放上下文 `Type` 计算，`PatternKind::CodeEvidence` 仍 100% 阻断字节码编译，函数模板共享体与带参 `derive fn` 仍报 `"not implemented"`。

4. **`compiler/query` 引擎内部线程同步与单实例消费者失效机制落地（2 次提交：`acc03846`、`cfec28ec`）**：
   - `compiler/query`（由占位扩充至 `835` 行 `src/` + `522` 行测试）移除了不安全的裸 `Sync` 假设，增加了基于 `Mutex`/`Condvar` 的重入所有权串行化以及单次 `QueryEngine` 内部的查询依赖边记录与 `update_input` 级联失效；
   - **未接线的现实**：`compiler/middle/src/queries.rs:97-107` 中**全编译器依然只有唯一 1 个 `hir_package` 查询**，且如 `query/src/lib.rs:30-31` 明确注释所言，持久化指纹、未变结果跨轮复用与跨会话存储均未实现，驱动层每次编译依然新建空白数据库跑全量批处理。

5. **内置包容器可失败遍历、`EnumBuilder` 对象载荷扩充，以及最新提交 `a4b51d13` 新引入的 `AGENTS.md` 规范冲突（16 次提交）**：
   - `builtin/protocols/iterator.fl` 与 `meta/data/list.fl` 新增可失败内联遍历、可失败映射折叠与无初值归约；`meta/definitions/{fields,enums}.fl` 支持从有序 `Object` 构建具名枚举变体载荷；`14a4e17e` 在字节码冻结后缀追加时复用底层 `Vec` 缓冲区（但 `list_append.rs:78-97` 的全表扫描计费未变，循环追加仍为 $\Theta(N^2)$）；
   - **新出现的规范偏离**：今日 `11:36` 刚合入的 `HEAD` 提交 `a4b51d13`（`feat(text): expose byte observations through phase-specific traits`）为内置 `str` 新造了 `builtin.TextBytes` 与 `meta.ComptimeTextBytes` 两个承载方法的扩展 Trait，并在 `library/meta/text_impl/bindings.fl` 新增了全库**第 3 处** `.str_byte_length'builtin` / `.str_byte'builtin` 重复绑定，直接违背了 `AGENTS.md` 第 3 节（“不为承载这些方法另造扩展 trait。可选类型与错误限定类型的方法是作者确认的例外”）与第 5 节（集中绑定复用、禁止各处重复绑定）的两条明文纪律。

---

### 1.2 全工作区 30 个编译器 Crate 与 6 个内置包午间精确体量表

以下为 `HEAD = a4b51d13` 时全仓 30 个 Rust Crate 与 6 个内置包的精确代码行数及较昨夜 `eda1efb5` 的增量对照：

| 组件 / Crate | `src/` 行数（午间） | 较昨夜 `eda1efb5` 增量 | `tests/` 行数（午间） | 在现行编译管线中的真实职责与架构状态 |
|---|---:|---:|---:|---|
| `lex` / `parse` / `ast` / `symbol` / `vfs` / `diagnostic` | 12,962 | +32 | 3,169 | 词法与语法解析（昨夜支持 `pure comptime trait` 前缀）；仍无 `lift` 语法，无构造宏与词法模板宏 |
| `hir` / `ast_lowering` / `resolve` | 17,865 | +334 | 5,842 | AST 降级、词法可见 Trait 收集计划与内部 `Definitions` 组装；源语言仍仅暴露单态 `Struct`/`Enum` 构建 |
| `query` / `middle` / `interface` | 2,347 | +241 | 589 | `query` 新增单引擎同步与内存依赖失效；但 `middle::Db` **仍仅 `hir_package` 1 个查询**，无跨会话增量编译 |
| `typeck` / `mir` / `mir_build` | 1,743 | 0 | 0 | 早期遗留空壳层，未接入现行主编译管线 |
| `nir` | 25,179 | +546 | 22,254 | 核心类型与程序 IR；退役 `Term::TypeListValue`（现 **43 变体**）与 `ExprKind::TypeListValue`（现 **102 变体**），新增 `comptime_values.rs` 与上下文签名依赖输入；`TypeCore`/`TypeInterner` **仍 0 生产引用** |
| `type_resolution` | 13,906 | +415 | 14,197 | 合一、关联类型与声明布局证据传递；`Tuple`/`List` 特判角色与 `Role` 枚举仍存留 |
| `ptc` | 3,460 | +159 | 2,552 | 命题类型约束求解器；仅 `7beeec5e` 增加闭合元组 kind 反例见证校验，**仍仅 4 类原子、无 CDCL、无理论求解器** |
| `elaboration` | 100,504 | +1,546 | 11,145 | 单体前端核心；接入 `pure comptime trait` 优先级、CMTT 分阶段 `Type` 输入、声明布局元组检查及模式/守卫证据分离；仍并存 **5 套**检查/求值机制 |
| `comptime_runtime` / `intrinsic` | 2,794 | 0 | 2,744 | 任意精度整数、十进制浮点、`BitVec`、`Object` 底层容器与标量 intrinsic 名单 |
| `comptime_compiler` | 4,681 | +2 | 860 | `nir::Expr` 线性槽位字节码编译器；维持 **103 条 `Op`**，覆盖 **87 / 102** 种现存 `ExprKind`，仍绕过 `IIR` 且内嵌 6 类 `Arc<Expr>`/`Arc<Pattern>` |
| `comptime_interpretor` | 45,986 | +839 | 12,291 | 树求值器与字节码分派器双轨混合体；新增 `scoped_restore.rs`（594 行）与字节码冻结后缀缓冲复用，但在 `self.graph.is_some()` 时**仍 100% 禁用字节码**，且单次 `append` 全表计费未变 |
| `comptime_executor` | 258 | **0** | 429 | 纯 `Type` 结果缓存器；**持续 0 改动**，仍仅接受全 `Sort::Type` 实参且 `set_scope` 整表清空 |
| `iir` / `materialization` | 18,346 | +278 | 3,087 | 单态实例封装与冻结集合折叠（`9de87074`、`bfc636a5`）；`iir::FunctionInstance` **仍原样包裹前端 102 变体 `nir::program::Function`** |
| `verification_core` / `program_verification` | 75,852 | +516 | 5,119 | 仿射移动、嵌套错误行事实传递（`2b0d9e99`）、守卫顺序关系（`b5d437ad`、`c8be0192`）与文本区域分析（`moves/effects.rs` 含在途改动） |
| `codegen` / `luna` | 29,925 | +369 | 279,641 | LLVM 后端与单二进制 CLI（昨夜新增子命令工作流 `da097ddb`）；`memoization.rs` / `invocation.rs` 每次查询仍从零重建 `Interpreter` 世界 |
| **Rust 编译器合计（30 Crates）** | **355,808** | **+5,277** | **363,919** | **总计 719,727 行 Rust 代码（较昨夜净增 +14,445 行）** |
| `library/` 六大内置包（39 个 `.fl`） | **4,120** | **+209** | — | `builtin` 16 文件 2,086 行（+60）、`meta` 14 文件 1,926 行（+149）、`build` 4 文件 72 行、`attrs` 3 文件 24 行、`std` 1 文件 10 行（空壳）、`verification` 1 文件 2 行 |

---

### 1.3 十二维设计—实现符合度四时点演进对比总表

下表将前日初查（`2026-10-29`）、昨日午间（`4119faeb`）、昨夜晚间（`eda1efb5`）与今日午间（`a4b51d13`）在 12 个核心架构维度上的客观状态并列核对：

| 维度编号与评估域 | 权威设计契约（`docs/` & `AGENTS.md`） | 昨夜晚间（`eda1efb5`）状态 | 今日午间（`a4b51d13`）真实状态与定性 |
|---|---|---|---|
| **D01** Comptime 统一字节码 VM | 基于 `IIR` 的单一真实字节码 VM，消除 AST 树遍历双轨求值 | 103 条 `Op`，覆盖 88/103 `ExprKind`；直编 `nir::Expr`；`self.graph.is_some()` 100% 禁用字节码 | **实质未变**：随 `ExprKind::TypeListValue` 退役变为覆盖 **87/102 `ExprKind`**；仍绕过 `IIR` 直编 `nir::Expr`、保留 6 类内嵌 `Arc<Expr>`/`Arc<Pattern>` 与 15 种未覆盖节点，**物化 `IIR`（`self.graph.is_some()`）路径依然 100% 退回树解释器** |
| **D02** VM 实例生命周期、字节码缓存与记忆化 | 跨查询持久化 VM 世界与字节码；纯 `Type` 调用按完整编译期输入记忆化 | 每次查询新建 `Interpreter` 世界丢弃缓存；`memoization.rs` 单次调用双建世界；`Cache` 0 改动 | **完全未变**：`luna/src/memoization.rs:575, 623` 与 `invocation.rs:187-188` 每次调用依然从零构造并销毁 `Interpreter`；`comptime_executor::Cache` 持续 0 改动 |
| **D03** Elaboration—VM 交织调度与协程挂起 | 局部依赖未就绪时挂起当前计算注册 waiter，就绪后原地恢复 | 原生递归深度已与字节码帧深度解耦，但无跨 Elaboration 协程挂起；5 套求值器并存 | **完全未变**：VM 遇到未决外部推断元变量仍无法挂起栈帧等待唤醒；`elaboration` 内部 5 套求值/折叠器继续并存；`list_append.rs` 全表计费仍致循环追加呈 $\Theta(N^2)$ |
| **D04** `Tuple` 与 `meta.List<Type>` 零特判通用机制 | 普通绑定、通用 NF 值参数、无专用参数槽或角色特判 | VM 内已删 `Value::TypeList`，但冻结入 `Term` 时立即分裂为 `TypeListValue` 与伪装 `NominalValue` | **冻结载体已合流，特权角色与前端特判仍存**：`Term::TypeListValue` 与 `ExprKind::TypeListValue` 已退役，所有 `List<T>` 统一冻结为带精确声明域的 `Term::NominalValue`，`Tuple` 多处改走声明布局证据；但 `BuiltinCallable::{List,Tuple}`、`Role::{Opaque,Tuple,TypeList}`、`Term::Tuple`/`TupleValue`、13 处 `H::List` 硬编码、`NormalFormArgument` 与 11 处裸指针 `usize` 键仍在 |
| **D05** 通用 Normal Form 头部保留与值参数域 | 任意 `pure comptime fn -> Type` 保留 NF 头；任意合法编译期值可按签名作 NF 输入 | 新增无捕获具名函数身份输入；封锁一切用户 NF 类型、捕获闭包与依赖元组 | **跨作用域返回已支持无环闭包与 `Code`，但用户 NF 仍为 0%**：`scoped_restore.rs` 打通了普通编译期返回值的无环 `Closure`/`Storage`/`Code` 恢复；但**用户源码 `pure comptime fn -> Type` 仍 0% 保留 NF 头**，`normal_forms.rs:279-315` 仍拒绝一切用户 NF 类型与捕获闭包作为 NF 参数 |
| **D06** 两层类型表示（`TypeCore` / `TypeRef` / `EnvironmentPlan`） | 可 intern 带洞 `TypeCore` + 引用端替换 `TypeRef` + `EnvironmentPlan` | `TypeCore`/`TypeInterner` 生产代码 0 引用；`EnvironmentPlan` 0 出现 | **完全未变（0% 生产接入）**：全编译器仍 100% 传递与深拷贝 43 变体裸树 `nir::Term` |
| **D07** 依赖参数域与运行时依赖类型（`lift`） | 通用编译期依赖域计算 + `lift` 运行时依赖类型与 `IIR` 保留合法 runtime 依赖 | 编译期分阶段域局限于语法 `Primitive::Type` 判等；运行时依赖类型 `lift` 为 0% | **运行时依赖类型仍为 0%**：上下文代码签名补齐了编译期依赖输入表示（`20940b41`），但主声明域仍受语法判等约束，无 `lift` 语法与语义，`Term::Runtime` 对用户代码 0 接入 |
| **D08** `BitVec<n>` 参数化与开放泛型 | 任意符号编译期位宽 `BitVec<n>` 在类型签名与值表达式中统一成立 | 值表达式动态位宽已入字节码；静态类型签名位置仍硬化为 `Primitive::BitVec(usize)` | **完全未变**：开放泛型签名中的符号位宽 `BitVec<n>` 仍被直接拒绝 |
| **D09** PTC 命题类型约束求解器 | 增量 CDCL 核心 + 19 类规范原子 + 11 个可插拔理论求解器 | 仅 4 类残缺原子，朴素递归队列，无布尔子句与 CDCL | **实质未变**：仅 `7beeec5e` 新增 134 行闭合元组 kind 反例见证校验，求解器架构仍为 4 原子无 CDCL |
| **D10** 增量 Query 架构（`incremental-queries.md`） | 细粒度查询依赖图、持久化指纹比对与跨会话增量失效传播 | 全编译器仅 `hir_package` 1 个查询，`query` 无依赖图 | **底座局部补强，编译器主线未接线**：`query` 新增单引擎同步与进程内 `update_input` 消费者失效（`acc03846`、`cfec28ec`），但 `middle::Db` **仍仅 `hir_package` 1 个查询**，无持久化指纹，每次编译仍新建空白 `Db` |
| **D11** CMTT、反射、构建器、属性 ABI 与宏系统 | 完整 CMTT 模板/派生、全量反射、泛型与代码构建器、ABI 降码、两类宏 | CMTT 开放 `Type` 受限；单态 `Struct`/`Enum` 构建；反射 7 函数；ABI 未降码；两类宏 0% | **局部增补，核心缺口未变**：CMTT 生成器支持绑定分阶段 `Type` 输入，`EnumBuilder` 新增 `Object` 具名变体载荷（`63cf1ff7`）；但开放上下文 `Type` 限制、模板/派生 `"not implemented"`、单态构建上限、7 函数反射、ABI 未降码与 **0% 宏系统**均未变 |
| **D12** 编译期无指针纪律与六大内置包协同 | comptime 无指针；方法定义在固有 `impl`（仅 `?T`/`!E T` 例外用双阶段 Trait）；`'builtin` 集中不重复；`std` 完整可用 | `Value::Pointer` 残留；6 文件 19 处散落重复 `'builtin`；33 项（实核 32 项）无类型操作；双份 `math`；`std` 10 行 | **容器 API 扩充，但 `a4b51d13` 新添两项 `AGENTS.md` 违规**：`pure comptime trait` 打通了 `?T`/`!E T` 同名调用，`List`/`Iterator` 补齐可失败遍历归约；但 `a4b51d13` 为 `str` 另造 `TextBytes`/`ComptimeTextBytes` 扩展 Trait（违背 §3 唯一例外规则）并新增第 3 处重复 `.str_byte'builtin`（散落/重复绑定升至 **7 文件 21 处**）；`Value::Pointer`、32 项 `TyPlaceholder` 操作、双份 `math` 与 10 行空壳 `std` 未变 |


---

## 第二章：Comptime 双执行载体架构、字节码虚拟机、缓存生命周期与容器复杂度午间深度评估

权威设计（`docs/comptime/` 全集与 `docs/compilation/iir-and-codegen.md`）对 Flurry 编译期执行引擎的架构定位极其明确：编译期求值由一个**单一、自包含、建立在特化后中间表示（`IIR`）之上的真实虚拟机**统一承载，不依赖 AST 树遍历求值器作为主干或隐式兜底层，并具备跨 Elaboration 局部未决依赖的挂起与恢复能力。在经历昨日下午的大规模字节码补漏以及昨夜至今日清晨的列表重构之后，本章对 `HEAD = a4b51d13` 下的编译期执行子系统逐层核查。

### 2.1 双执行载体并存膨胀与物化 `IIR` 主路径 100% 禁用字节码的倒置格局

截至今日午间 `a4b51d13`，编译器内部不仅没有将编译期求值收敛到单一字节码虚拟机，双轨执行载体的代码体量反而继续同步增长：

1. **第一载体（45,986 行树遍历 AST 解释器）**：
   - 位于 `compiler/comptime_interpretor/src/`（较昨夜 `eda1efb5` 的 `45,147` 行继续净增 `+839` 行），核心主干仍是围绕 `Interpreter::eval(&mut self, expr: &nir::program::Expr, environment: &mut Environment)` 对前端 `nir::Expr` 语法树做递归遍历解释，局部环境直接以 `BTreeMap<LocalId, Value>` 维护；
   - 今日最新合入的 `a4b51d13` 甚至在 `comptime_interpretor/src/lib.rs` 中继续新增了关闭字节码开关（`bytecode_enabled = false`）以专门驱动树解释器做差分校验的入口。

2. **第二载体（4,681 行前端字节码编译器 + 线性寄存器分派器）**：
   - 由 `compiler/comptime_compiler/src/`（`4,681` 行）与 `compiler/comptime_interpretor/src/bytecode.rs`（逾 `3,940` 行）、`bytecode_lists.rs`（今日 `14a4e17e` 大幅扩充）及 `invocation.rs` 组成。

核查两套执行载体之间的门控函数 `Interpreter::bytecode_invocation_available`（`compiler/comptime_interpretor/src/bytecode.rs:628-634`），昨夜存在的三重架构倒置在今日午间**一字未变**：

```rust
pub(super) fn bytecode_invocation_available(&self) -> bool {
    self.comptime_only
        && self.bytecode_enabled
        && self.cleanup_schedule.is_none()
        && self.graph.is_none()
        && self.effect_state.environment.is_empty()
}
```

- **层次倒置一：字节码完全绕过 `IIR`，直接编译前端 `nir::Expr`**：`compiler/comptime_compiler/Cargo.toml` 至今不依赖 `iir` Crate，其编译入口 `comptime_compiler::compile` 直接消费未经后端阶段剥离的 `nir::program::Expr`；
- **层次倒置二：一旦进入物化 `IIR` 会话（`self.graph.is_some()`），字节码被 100% 强制关闭**：在驱动层 `compiler/luna/src/invocation.rs:87-98, 187-188` 与 `compiler/luna/src/memoization.rs:574-577` 中，只要被调编译期函数同时涉及分阶段输入与物化接口分派（`needs_input_staging && needs_materialized_dispatch`），编译器就会调用 `materialization::instantiate` 生成 `iir::Package` 并走 `Interpreter::from_iir_for_comptime(graph, ...)`，此时 `self.graph` 为 `Some(graph)`，`bytecode_invocation_available()` 恒返回 `false`——**越是经过 `IIR` 完整物化的高阶编译期调用，字节码执行率越严格等于 0%**；
- **层次倒置三：代数效应与资源清理上下文 100% 排除在字节码之外**：任何处于活跃代数效应处理器环境（`!self.effect_state.environment.is_empty()`）或携带资源清理调度表（`self.cleanup_schedule.is_some()`）的编译期求值，同样无条件退回树遍历解释器 `self.eval`。

---

### 2.2 103 条 `Op` 对 102 种现存 `nir::ExprKind` 的覆盖现状、6 类内嵌 AST 载荷与整函数回退边界

今日清晨提交 `48b0fae0`（`refactor(nir): retire the specialized Type-list value expression`）从 `compiler/nir/src/program.rs` 中正式删除了 `ExprKind::TypeListValue`，使 `nir::ExprKind` 的变体总数由昨夜的 103 个变为 **102 个**；与此同时，`compiler/comptime_compiler/src/lib.rs` 中的 `pub enum Op` 保持 **103 条指令**，不再产生 `ExprKind::TypeListValue` 分支，因此字节码对现存 `ExprKind` 的直接匹配覆盖比例由昨夜的 `88 / 103` 同步平移为 **`87 / 102`**。

其内部与“纯净低级字节码 ISA”设计要求相偏离的三类结构性边界在今日午间保持原状：

1. **15 种 `nir::ExprKind` 出现任意一个即导致整函数放弃字节码编译**：
   - 包括代数效应全族（`EffectResume`、`EffectHandle`、`EffectRun`、`EffectComputation`、`EffectRequest`）、原生底层指针读写与取址族（`AddressOf`、`ReadPointer`、`WritePointer`、`PointerField`、`PointerAnonymousField`、`BitWritePointer`）、高阶编译期类型构造与比较中的 `ClosureType`、`FunctionType`、`FunctionResultType`、`TemplateEqual`（以及依赖前置脱糖的高层节点）；只要函数体内任意死分支或子表达式含有上述节点，`comptime_compiler::compile` 即返回 `None`，整函数退回 `self.eval`。

2. **6 类字节码指令/描述符直接内嵌未编译的 `Arc<nir::Expr>` 或 `Arc<nir::Pattern>` 语法树**：
   - `Op::TypeInputPlan { destination, expression: Arc<Expr> }`：遇到带分阶段计划的 `NormalFormType`、一切 `NominalType` 与一切 `CheckTypeAlias` 时，不编译其子表达式，原样打包整棵 `Arc<Expr>` 在运行期把寄存器倒回 `BTreeMap` 环境求值；
   - `Op::DefaultArgument { ..., value: Arc<Expr>, .. }`：缺省实参表达式以原始 AST 挂在调用指令旁，推迟至运行期即时编译或解释；
   - `Op::BeginCall { ..., method: Option<Arc<Expr>> }`：动态 Trait 方法调用原样携带整棵 `TraitMethod` 表达式树；
   - `Op::Constant { destination, value: Arc<Expr> }`：无独立字节码常量池，所有常量与函数引用通过克隆 `Arc<Expr>` 驻留指令流；
   - `closures::Constructor { ..., body: Arc<Expr> }`：编译外层函数时不递归编译闭包函数体，待运行期首次调用该闭包实例时再按需编译；
   - `Op::MatchPattern { ..., pattern: Arc<Pattern>, .. }`：尽管结构模式与 `Or` 回溯已编译为线性指令与 `PatternScope`，但 `Wild`、`Unit`、`OptionalAbsent`、`Literal` 等叶子节点依然包裹整棵 `Arc<Pattern>` 回调 `matching.rs`。

3. **CMTT 代码证据模式与复杂嵌套条件退回未消除**：
   - `compiler/comptime_compiler/src/patterns.rs:309-311` 遇到 `PatternKind::CodeEvidence` 依然 100% 返回 `None` 整函数回退；
   - 动态 NF 应用一旦携带非空 `parameter_bindings`（`comptime_compiler/src/lib.rs`），或模式递归拆解深度触及拷贝预算上限，同样整函数回退树解释器。

---

### 2.3 跨查询 `Interpreter` 世界重建、`comptime_executor::Cache` 停滞与零协程挂起核查

在虚拟机生命周期与增量复用层面，今日午间代码与昨夜相比**没有任何变化**：

1. **每次编译期查询依然从零构建并销毁整座 `Interpreter` 与 `DeclarationWorld`**：
   - 核查 `compiler/luna/src/memoization.rs:575-576, 623` 与 `compiler/luna/src/invocation.rs:187-188` 可见，每当 `elaboration` 发起一次编译期函数求值或纯编译期常量记忆化查询，驱动层都在栈上临时调用 `Interpreter::for_comptime(...)` 或 `Interpreter::from_iir_for_comptime(...)` 新建一个全新的解释器实例；
   - 尤其在 `memoization.rs` 的单次受检记忆化调用中，第 `575-576` 行先构造第一个 `Interpreter` 执行主函数体，紧接着第 `623` 行为了做结果准入校验又在同一次调用内构造**第二个**全新的 `Interpreter::for_comptime`（`let mut admission = Interpreter::for_comptime(...)`）；
   - 由于 `bytecode_cache`、默认参数已编译字节码表以及昨夜 `54b27452` 新增的 `DeclarationWorld` 可调用证据预建索引全部保存在单次 `Interpreter` 生命周期内，**跨查询字节码缓存命中率依然严格为 0%**，每次独立调用都要重新建表、重新编译字节码并在返回时连同整个 `Interpreter` 一并丢弃。

2. **`compiler/comptime_executor`（258 行）持续零改动**：
   - 该模块中的纯 `Type` 结果缓存器依然要求所有实参均为纯 `Sort::Type` 项才能入表，且一旦作用域切换调用 `set_scope` 即执行整表清空，无法对携带普通编译期值实参（如 `Integer`、`Symbol`、`Object`、函数身份或 `NominalValue` 列表）的 `pure comptime fn` 提供跨作用域记忆化。

3. **跨 Elaboration 局部未决依赖的协程挂起机制仍为 0%**：
   - 昨夜 `7b5bebe6` 仅将纯字节码显式调用帧栈与宿主 64 层原生 Rust 栈计数解耦；当字节码或树解释器在执行途中遇到尚未由外层类型推断求出的 `MetaId` 或未决关联类型投影时，VM 依然没有任何可捕获寄存器帧并向 Elaboration 注册 `waiter` 的挂起原语，只能直接报错终止或依赖外层同步阻塞式重跑。

---

### 2.4 晨间 `14a4e17e` 后缀缓冲复用与 `list_append.rs` 全表扫描计费的 $\Theta(N^2)$ 复杂度实况，及内部指针残留

1. **`14a4e17e` 仅复用了部分堆内存分配，单次 `append` 的 $\Theta(N)$ 全表扫描与步数计费丝毫未减**：
   - 今日 `07:17` 合入的提交 `14a4e17e`（`perf(comptime): reuse list buffers for frozen append suffixes`）修改了 `compiler/comptime_interpretor/src/bytecode_lists.rs` 与 `list_operations.rs`，使得当被追加的后缀列表来自冻结常量或普通只读引用时，字节码列表追加融合路径能够在唯一持有的目标 `Vec<Value>` 上直接扩展底层缓冲区，减少了一次整表 `Vec` 重新分配；
   - **然而，直接读取今日午间最新的 `compiler/comptime_interpretor/src/list_append.rs:5-98` 可以确认**：
     - 追加前的 `check_list_append`（第 `30-31` 行）依然对目标列表执行 `check_borrowed_representation` 与 `list_operand_length` 检查；
     - 追加完成后的 `charge_appended_list`（第 `78-97` 行）依然对**合并后的完整结果列表 `combined`** 执行 `let count = self.list_value_length(combined, source)` 以及递归遍历**全部已有前缀元素**的 `let work = combined.scoped_copy_work_with_evidence(...)`，并向 VM 步数预算一次性扣除 `count + 1 + work` 步！
   - 该提交自身的 `Limitations` 节亦如实披露：`"Full-value admission costs remain; no linear-time or wall-time speedup claim is made."` 这意味着在 Flurry 编译期代码中，凡是在 `while` 循环内通过 `items.append(x)` 构造长度为 $N$ 的列表（包括 `library/meta/data/list.fl` 中的 `sort_by`、`dedup_by`、今日新增的 `try_map`，以及 `library/meta/definitions/fields.fl:15-31` 中的 `FieldDescription.from_object`），**其宿主 CPU 遍历次数与 VM 步数消耗依然严格呈 $\sum_{k=1}^{N} \Theta(k) = \Theta(N^2)$ 二次方增长**。

2. **违背“comptime 无指针”语义边界的内部 `Value::Pointer` 与预算逃生门依然存活**：
   - `compiler/comptime_interpretor/src/lib.rs:132` 中的 `Value::Pointer(PointerValue)` 及其配套的 `ExprKind::{AddressOf, ReadPointer, WritePointer, PointerField, PointerAnonymousField}` 求值分支（第 `2984-3055, 8135-8215` 行）在今日午间完全保留；
   - 驱动层为在编译期借道运行运行时 `Copy`/`Drop` 协议而挂载的指针拷贝预算逃生门 `with_budgeted_pointer_copy_permission` 亦原封未动（提交 `07f71606` 的 `Limitations` 亦确认：`"Legacy internal pointer transport is unchanged by this list refactor"`）。


---

## 第三章：`NormalForm` 通用性、`Term::TypeListValue` 退役后的集合冻结统一与残余特判边界深度评估

`AGENTS.md` 第 5 节对 `NormalForm`、`Tuple` 与 `meta.List<Type>` 划定了极其严格的通用性红线：**不得为 `Tuple`、`meta.List<Type>` 或其他具体库定义设计特异的语言规则；禁止将类型列表硬编码为 NF 参数类别、专用参数槽或唯一允许的变参收集类型；同样的通用机制必须适用于用户定义**。昨夜 `01:28` 至今日 `09:37` 之间，编译器围绕列表与元组连续投入了 **36 次提交**。本章深入源码核查这一轮密集重构究竟消除了哪些分裂，又在哪些层次保留了硬编码与结构性阻断。

### 3.1 夜间至晨间的真实进展：`Term::TypeListValue` 与 `ExprKind::TypeListValue` 双双退役，列表冻结载体合流

回顾昨夜 `eda1efb5` 截面：尽管 VM 运行期删除了 `Value::TypeList`，但一旦跨越冻结边界进入类型系统 `nir::Term`（`normal_terms.rs`），`Value::List` 立即按元素是否为 `Primitive::Type` 被重新一分为二——`List<Type>` 编码进专用变体 `Term::TypeListValue(Vec<Term>)`，而 `List<Integer>` 等非 `Type` 列表则被塞入丢失元素域契约的 `Term::NominalValue`。

在今日清晨合入的提交链（`ca335a39` -> `2a6d186a` -> `32039b11` -> `83f3d2ec` -> `4e6c3f44` -> `d237f9ef` -> `48b0fae0` -> `9b98426c` -> `07f71606` -> `bfc636a5` -> `9de87074`）之后，代码层面发生了四项经核实的结构收敛：

1. **`nir::Term::TypeListValue` 正式从核心类型枚举中移除（`9b98426c`）**：
   - 核查 `compiler/nir/src/types.rs:178-334`，`pub enum Term` 由昨夜的 44 个变体缩减为 **43 个变体**，`TypeListValue` 已彻底消失；原 `Term::TypeListConcat` 亦在 `83f3d2ec` 中泛化为携带显式列表类型域的 `Term::ListConcat { ty: Box<Term>, parts: Vec<Term> }`（第 `238-241` 行）。
2. **`nir::ExprKind::TypeListValue` 正式从程序表达式 IR 中移除（`48b0fae0`）**：
   - `compiler/nir/src/program.rs` 中的 `ExprKind` 由 103 个变体缩减为 **102 个变体**（注：`ExprKind::TypeList` 与 `ExprKind::TypeListIndex` 两个命名仍保留在 `program.rs` 中未重命名）；后端 `iir` 与物化折叠层（`9de87074`、`bfc636a5`）改为通过普通元素表达式折叠已冻结集合。
3. **所有元素类型的 `meta.List<T>` 统一经单一冻结函数编码为带精确声明域的 `Term::NominalValue`（`32039b11`）**：
   - 在新增模块 `compiler/nir/src/comptime_values.rs:32-73`（`freeze_admitted_list` / `encode_admitted_list`）与 `compiler/comptime_interpretor/src/normal_terms.rs:282-299` 中，无论列表元素是 `Type` 还是 `Integer`、`Symbol`、结构体或函数身份，全部统一产出：
     ```rust
     Term::NominalValue {
         ty: Box::new(domain), // Term::NormalForm { head: List, sort: Sort::Type, arguments: [element] }
         variant: None,
         fields,
     }
     ```
   - 其中 `element == Primitive::Type` 仅用于校验内部 `fields` 的 `Sort` 是 `Sort::Type` 还是 `Sort::ComptimeValue`，不再分叉出不同的外层 `Term` 变体。
4. **名义观察边界与 `impl` 参数准入打通了普通集合值（`b5f053df`、`4e6c3f44`、`d237f9ef`、`837829f6`）**：
   - 携带已注册列表布局证据的 `Term::NominalValue` 现可在名义类型实参观察、`impl` 头部集合值参数匹配以及不可变聚合体实参反推（`837829f6`）中按统一 `list_value_payload`（`normal_forms.rs:357-365`）读取元素序列，消除了昨夜“非 `Type` 列表一旦冻结进 `NominalValue` 即沦为完全不可观察黑盒”的断层。

---

### 3.2 `Tuple` 声明布局证据重构链（10 次提交）的真实进展与三重元组表示并存现状

昨夜至晨间的另一组关联重构（`b483feef`、`ee7c73ed`、`8dbcafab`、`7beeec5e`、`ccb6abfb`、`f151a4f9`、`af12b21b`、`f9fbbdab`、`695fb8e6`、`8a5acb1d`）集中在 `Tuple` 的布局识别方式上：
- 在解释器元组还原、关联类型完成值检查、错误传输、纯度字段检查、覆盖率分析与分阶段元组检查中，编译器不再仅凭裸 `Term` 形状猜测某个 `NormalForm` 头是不是元组，而是改为显式传入声明侧注册的收集器布局证据（`is_tuple` / `is_list` 布局谓词），并在 `af12b21b` 中让上下文 `Tuple` 收集器复用上述 `freeze_admitted_list` 冻结其收集到的 `meta.List<Type>` 实参。

**然而，核查 `compiler/nir/src/types.rs:227-235` 与 `compiler/materialization/src/staging.rs` 可见，`Tuple` 在类型与值表示层的特设多轨结构并未消除**：
- `nir::Term` 内部依然同时并存着：（1）语言级 `Term::NormalForm { head: Tuple, arguments: [NominalValue(List<Type>, fields)] }`、（2）编译器内部乘积视图兼前端遗留未绑定表示 `Term::Tuple(Vec<Term>)`（`types.rs:230`，注释自述 `"Internal product view and legacy unbound frontend representation"`），以及（3）专用元组值变体 `Term::TupleValue(Vec<Term>)`（`types.rs:235`）；
- `type_resolution`、`ptc` 与 `materialization` 依然需要在 `Term::Tuple(fields)` 与 `Term::NormalForm(Tuple, [NominalValue(List<Type>, fields)])` 之间维护双向桥接与实例键折叠逻辑。

---

### 3.3 依然阻断通用性的六大编译器特权硬编码与结构性壁垒

尽管冻结后的 `List<Type>` 与 `List<T>` 终于合流到了同一个 `Term::NominalValue` 壳体中，但若对照 `AGENTS.md` §5“不得为 `Tuple`、`meta.List<Type>` 或其他具体库定义设计特异的语言规则……同样的通用机制须适用于用户定义”的终局契约，以下**六道结构性特判壁垒在今日午间 `a4b51d13` 代码中依然完整保留**：

1. **`BuiltinCallable::{List, Tuple}` 与 `Role::{Opaque, Tuple, TypeList}` 编译器特权注册表原封未动**：
   - 在 `compiler/nir/src/normal_forms.rs:13-76` 中，编译器依然硬编码了仅含 `List` 与 `Tuple` 两个成员的 `pub enum BuiltinCallable`（按字符串 `"List"` / `"Tuple"` 识别内置符号并直接为其合成 `Term::NormalFormFunction` 签名），以及三分角色枚举 `pub enum Role { Opaque, Tuple, TypeList }`；
   - 刚刚在 `3.1` 节提到的 `freeze_admitted_list`、`list_value_payload`、`type_list_fields_with_layouts` 之所以能工作，全部建立在“该 `DeclarationId` 已被编译器标记为 `Role::TypeList` 或 `Role::Tuple` 特权语言项”这一前提之上——任何用户在源码或库中自行定义的 `List` 或容器类型都不可能获得该角色授权。

2. **用户源码定义的 `pure comptime fn -> Type` 依然 0% 具备 `NormalForm` 头部保留能力**：
   - `AGENTS.md` §5 明文规定：“Normal form 的头不展开；`Identity<T>` 不因函数体返回 `T` 就与 `T` 相等”；
   - 在今日午间的编译器中，除了通过 `.Tuple'builtin` / `.List'builtin` 硬编码绑定或编译器内部 Rust 测试直接调用 `hir::definitions::assemble_function` 手工置位的工厂桩件外，**Flurry 源语言中的任何用户定义 `pure comptime fn Identity<T: Type>() -> Type { T }` 依然只会被编译为普通编译期函数调用**，在类型位置应用时直接求值函数体并展开为 `T`，完全无法生成保留自身 `DeclarationId` 的 `Term::NormalForm` 类型身份。

3. **`supported_input_type_with_collections_in` 依然硬性封锁一切用户 `NormalForm` 类型与开放依赖元组 `Tuple<.Es = Es>`**：
   - 直接核查 `compiler/nir/src/normal_forms.rs:279-315` 与第 `335-353` 行：
     - 当 `NormalForm` 参数的类型本身是一个 `Term::NormalForm { head, .. }` 时，代码仅放行 `if is_list(*head)`（第 `283` 行）与 `if is_tuple(*head)`（第 `296` 行），其余一切 `NormalForm` 头在第 `311` 行落入 `_ => return false` 直接拒绝；
     - 即便对于内置 `Tuple`，第 `297` 行调用的 `type_list_fields_with_layouts(arguments, &is_list)`（第 `335-353` 行）硬性要求 `arguments` 必须已经是一个静态展开完毕的具体字面量 `Term::NominalValue { fields, .. }`！一旦在开放泛型签名中编写依赖前置类型列表参数的 `<Es: meta.List<Type>, x: Tuple<.Es = Es>>`（此时 `arguments` 为符号参数 `Term::Rigid { declaration: Es, .. }`），`type_list_fields_with_layouts` 立即返回 `None`，导致 `supported_input_type_with_collections_in` 返回 `false` 拒绝该依赖参数签名。

4. **捕获闭包（`Closure`）与代码值（`Code`）依然不能作为 `NormalForm` 参数进入类型级 `Term`**：
   - 尽管昨夜打通了无捕获具名函数声明 `Term::FunctionValue` 作为 NF 输入，且今晨 `3cbdf0ec`/`3d0b39f6` 打通了普通编译期函数返回值的无环闭包与 `Code` 跨作用域恢复，但 `normal_forms.rs:244-254` 的 NF 输入白名单依然不接纳任何带环境捕获的闭包类型（`Term::Closure` / `Term::ContextualClosure`）或 CMTT 代码类型。

5. **平行于普通调用求值的第二微型 AST `NormalFormArgument` 与 11 处宿主裸指针 `usize` 映射键仍在服役**：
   - `ca335a39` 虽然把变体名 `TypeList` / `TypeListSpread` 重命名为了 `List` / `ListSpread`，但 `compiler/nir/src/program.rs:340-378` 中的 `pub enum NormalFormArgument`（含专用 `List`、`ListSpread`、`Unit`、`Integer`、`If`、`Block`、`Tuple`、`Match` 分支）依然作为独立于普通 `nir::Expr` 的第二套微型 AST 存在；
   - `compiler/comptime_interpretor/src/normal_inputs.rs:84, 95, 115`、`comptime_interpretor/src/lib.rs:3766, 3780, 3802, 3833, 3891, 3918, 3944` 与 `staged_bytecode.rs:155` 共 **11 处位置**，依然将宿主 Rust 堆内存引用强转为裸指针地址 `input as *const A as usize` 充当 `BTreeMap` 查找键（此外 `luna/src/host/llvm` 另有 4 处、`program_verification` 另有数十处同类裸指针地址键）。

6. **13 处 `H::List` 硬编码与动态 NF 应用仅限位置实参的前端限制未变**：
   - `elaboration` 中列表字面量与 `...rest` 变参收集依然硬编码绑定内置 `meta.List`；对局部变量持有的一等动态 NF 可调用值调用具名实参 `T<.Es = Es>` 或混合展开 `T<i32, ...Es>` 仍被前端拒绝。


---

## 第四章：两层类型表示、依赖类型体系、`BitVec<n>` 与 PTC 约束求解器午间评估

本章对照 `docs/compilation/runtime-dependent-types.md`、`docs/type/dependent-types.md`、`docs/type/type-patterns.md`、`docs/type/propositional-constraints/` 与 `AGENTS.md` §5，核查今日午间 `HEAD = a4b51d13` 在类型核心数据结构、编译期/运行时依赖类型、`BitVec<n>` 位宽参数化及 PTC 命题求解器上的真实状态。

### 4.1 `TypeCore` / `TypeRef` / `TypeInterner` 持续零生产引用与 `EnvironmentPlan` 零存在

`AGENTS.md` §5 与 `docs/compilation/runtime-dependent-types.md` 明确规定：运行时与跨环境依赖类型采用**可驻留（internable）的带洞核心结构（`TypeCore`）配合引用端环境替换（`TypeRef` + `EnvironmentPlan`）**，以区分“共享类型骨架”与“具体绑定环境下的完整类型相等”。

在今日午间 `a4b51d13` 对全仓 30 个 Crate 执行全量符号引用扫描的结果与昨夜完全一致：
1. **`TypeCore`、`TypeRef` 与 `TypeInterner` 在全编译器生产代码中依然保持 0 引用**：
   - 这三个类型定义于 `compiler/nir/src/types.rs:1566-1695`（附 `Display` 实现于第 `2506` 行），除 `compiler/nir/tests/{types,computations,associated_types,closure_contexts,optional_types}.rs` 与 `compiler/elaboration/tests/effect_requests.rs:145` 中的单元测试自测外，**没有任何一个前端、类型推断、PTC、解释器、`IIR`、物化器或后端生产模块导入或调用过它们**；
   - 全编译器所有阶段传递的“类型”依然 100% 是直接持有完整子树所有权的 **43 变体 `nir::Term` 值树**，每一次泛型实例化、关联类型投影、跨作用域恢复（含今晨新增的 `scoped_restore.rs:43-56`）都通过递归克隆整棵 `Term` 并按拷贝预算扣减燃料来完成。
2. **`EnvironmentPlan` 在全仓代码中依然 0 出现**：
   - 设计文档中负责在 `IIR` 与后端降码阶段规划运行时依赖孔洞捕获与内存布局传递的 `EnvironmentPlan` 数据结构尚未创建。

---

### 4.2 编译期依赖域语法判等局限与运行时依赖类型（`lift`）0% 实现、`BitVec<n>` 动静态分裂

1. **编译期依赖参数域升级仍局限于表层语法判等，类型变量仍绑定死板 `Sort`**：
   - 昨夜至今日清晨，提交 `20940b41` 与 `023f09eb` 将编译期依赖参数望远镜（dependent input frames）扩展到了 CMTT 上下文函数签名（`CodeFunctionSignature`）及其防捕获替换中；
   - 但在主声明参数检查与初步推断中，判断前序形参能否作为后续形参的类型域依然依赖语法层面的 `domain == Term::Primitive(Primitive::Type)` 判等（以及已注册关联类型投影分支），`type_resolution` 中的推断元变量 `MetaId` 依然在创建当刻即写死固定 `Sort::{Type, ComptimeValue}`，无法处理其自身类型域需要经由高阶编译期函数求值后才收束为 `Type` 的一等依赖域。
2. **运行时依赖类型（`lift`）维持 0% 实现**：
   - 词法/语法解析器（`lex` / `parse`）中依然不存在 `lift` 关键字或运行时值提升表达式；
   - `nir::Term::Runtime(RuntimeId)`（`types.rs:298`）虽然存在于枚举定义中，但对源语言用户代码保持 **0 接入**——任何在类型签名或返回值契约中引用普通运行时形参 `x: usize` 的 Flurry 代码在名称解析与阶段检查期即被直接报错拦截。
3. **`BitVec<n>` 在开放泛型类型签名位置的符号位宽阻断未变**：
   - 尽管 `library/builtin/primitives.fl:8` 声明了 `pub typealias BitVec<n: Integer> = .BitVec'builtin<n>;`，且昨日下午 `eefb650b` 已支持在纯编译期值表达式内动态算出整数宽度后构造 `Term::Primitive(Primitive::BitVec(w))`；
   - 但在 `nir::Primitive::BitVec(usize)` 的底层定义中，位宽仍被硬编码为编译期已决的宿主 Rust `usize` 常数，没有能够承载符号表达式或刚性参数 `Term::Rigid` 的类型级 `BitVec(Box<Term>)` 表示——因此在任何开放泛型函数签名（如 `fn xor_words<n: Integer>(a: BitVec<n>, b: BitVec<n>) -> BitVec<n>`）中，未决符号位宽 `BitVec<n>` 依然在静态类型检查当刻即被拒绝。

---

### 4.3 PTC 命题类型约束求解器午间核查：仅增补 134 行元组见证校验，无 CDCL 与理论求解器

对比昨夜 `eda1efb5`，`compiler/ptc`（现 `3,460` 行 `src/`，净增 `+159` 行）在过去 12 小时内仅有 **1 次局部提交 `7beeec5e`**（`fix(ptc): validate tuple kind witnesses with ordinary closed inputs`）：
- **该提交的实际内容**：配合 `Term::TypeListValue` 的退役准备，在 `compiler/ptc/src/lib.rs` 中新增了 134 行闭合不可变输入树识别逻辑，使元组 kind 反例见证校验能够识别冻结在 `Term::NominalValue` 中的普通列表与闭合不透明 `Type` 值；
- **完全未变的架构落差**：
  - 原子命题集合依然仅有 **4 类残缺原子**（远少于 `docs/type/propositional-constraints/atoms.md` 规定的 `A01`–`A19` 共 19 类规范原子）；
  - 求解内核依然是每次调用从零构建临时并查集的朴素递归不动点队列，**完全没有 `docs/type/propositional-constraints/` 设计的合取/析取/蕴含/否定布尔子句层、无决策层级与冲突驱动子句学习（CDCL）、无跨查询增量状态保留，也无位宽/线性整数算术等 11 个可插拔理论求解器（Theory Solvers）**。

---

## 第五章：Elaboration 多求值器架构、跨作用域闭包/`Code` 恢复、增量 `query` 引擎与元编程/宏系统午间评估

### 5.1 100,504 行单体 `elaboration`、五套求值器并存与 `scoped_restore.rs` 落地后的三轨值转换边界

1. **单体 `elaboration` 与五套并存检查/求值机制未收敛**：
   - `compiler/elaboration/src/` 今日午间规模为 **`100,504` 行**（今日清晨 `a3d06237` 对模式检查与守卫证据提取做了内部模块拆分，但整体职责边界未变），内部依然同时运行着：（1）主 `Checker` + 外部 VM 调用桥、（2）开放泛型检查器 `open_functions.rs`、（3）常量部分求值器 `constants.rs`（`PartialStagedValue`）、（4）CMTT 生成器草稿数据层 `cmtt/generators/`，以及（5）已知模式与静态标量窥孔折叠器 `normal/{known_patterns,known_scalars}.rs`。

2. **夜间 `3cbdf0ec` / `3d0b39f6` 打通无环捕获闭包与 `Code` 跨作用域恢复后的真实边界**：
   - 昨夜晚间报告指出，`elaboration/src/program/required/restore.rs` 硬性拒绝 `Value::Closure`、`Value::Storage` 与 `Value::Code` 穿越依赖契约返回边界；
   - 昨夜 `01:50`–`02:10` 合入的提交 `3cbdf0ec` 与 `3d0b39f6` 新增了 `compiler/comptime_interpretor/src/scoped_restore.rs`（`594` 行），并将 `required/restore.rs` 精简至 `191` 行委托调用 `Value::restore_scoped_types`：
     - 现已支持在跨调用方参数望远镜返回时递归重写 `Value::Closure`（重写闭包类型签名、克隆重写闭包体 `Expr` 中的类型节点并重建捕获环境）、`Value::Storage`（通过 `BTreeMap<usize, Option<Storage>>` 保持单次返回包内部的共享存储别名拓扑，同时与被调生产方的原始存储单元彻底隔离）以及 `Value::Code`（恢复表达式代码与模式代码见证中的类型、端口与缺省值表达式）；
   - **核查 `scoped_restore.rs:5-7, 300-316` 确认的现存边界**：
     - **环状捕获与自引用存储图不可传输**：当 `Storage` 单元与 `Closure` 捕获环境形成有向环时（`storage`/`closures` 表中命中正在访问的 `None` 占位哨兵），恢复器直接报错拒绝；
     - **内部指针与值引用不可传输**：第 `305-307` 行对 `Value::Pointer(_)`、`Value::ComptimeReference(_)` 与 `Value::RuntimeTraitMethod(_)` 依然直接返回 `Err(ErrorKind::Unsupported)`；
     - **三套跨阶段值转换管线依旧分立**：作用域内局部归一化 `elaboration/src/program/normal/values.rs`、闭合冻结导出 `comptime_interpretor/src/normal_terms.rs` 与跨望远镜值图恢复 `comptime_interpretor/src/scoped_restore.rs` 依然各自独立遍历 `Value` 变体，且被恢复的捕获闭包与 `Code` 仅能作为编译期运行时值继续存活，无法跨越 `normal_terms.rs` 冻结为类型级 `NormalForm` 实参。

---

### 5.2 `compiler/query` 晨间同步与失效升级（`acc03846`、`cfec28ec`）同 `middle::Db` 单查询未接线现实的核查

今日上午 `09:50`–`10:25` 合入的两笔提交 `acc03846`（`fix(query): synchronize shared cache and evaluation state`）与 `cfec28ec`（`feat(query): invalidate observed consumers when inputs change`）使 `compiler/query/src/` 从原本近乎空壳的状态扩充至 **`835` 行生产代码 + `522` 行单元测试**。将 `compiler/query/src/lib.rs` 与 `compiler/middle/src/queries.rs` 对照核查，必须严格区分**“通用底座内部能力”**与**“编译器主管线实际接线状态”**：

1. **`compiler/query` 底座内部新增的两项真实机制**：
   - `QueryEngine`（`query/src/lib.rs:74-130`）废除了旧版非线程安全状态，引入 `owner: Mutex<Option<(ThreadId, usize)>>` 与 `Condvar`，支持同一拥有者线程上的递归查询重入，并串行化阻塞跨线程并发进入；
   - 新增 `dependencies::Dependencies` 图（`query/src/lib.rs:79, 135-150`），在同一次 `QueryEngine` 存活期内记录查询间的调用读取依赖边（含命中缓存读取），并提供 `QueryEngine::update_input` 在修改输入前先行级联失效该键及其所有下游观察者缓存。

2. **编译器主线管线在今日午间的真实接线度：依然仅有 1 个粗粒度查询、0% 跨编译增量复用**：
   - 直接读取 `compiler/middle/src/queries.rs:96-107`：
     ```rust
     pub struct QueryCaches {
         pub hir_package: Arc<QueryCache<(), Arc<HirPackageBox>>>,
     }
     ```
     整个 71.9 万行编译器在 `middle::Db` 中注册的按需查询**依然只有 `hir_package` 这唯一 1 个无参整包查询**！名称解析之后的类型解析、10 万行 `elaboration`、PTC 求解、编译期 VM 执行、定义发布、`IIR` 物化与程序验证**没有任何一个环节被拆分为细粒度 Query 接入 `QueryEngine`**；
   - `compiler/query/src/lib.rs:30-31` 的模块文档亦坦诚写明现状：
     > `"Persistent fingerprints, unchanged-result reuse and cross-session storage are not implemented; the driver still creates a database per compilation."`
   - 换言之，`luna` CLI 每次执行构建依然在 `CompilerInstance::new()` 中创建一个全新的一次性 `Db`，从头到尾跑完单次批处理后整库丢弃，晨间新增的 `update_input` 失效传播目前仅在 `query` / `middle` 的单元测试中自测运行，尚未驱动真实的增量编译管线。

---

### 5.3 CMTT 分阶段 `Type` 输入进展、单态定义构建器、46 行反射、未降码 ABI 与 0% 宏系统核查

1. **CMTT 上下文模态类型论（昨夜至清晨 8 次提交后的状态）**：
   - 提交链 `20940b41` -> `023f09eb` -> `408e3ff8` -> `613d5a97` -> `d405570a` -> `ca243e92` -> `1bb8d3e7` 为 `nir` 上下文代码函数签名补齐了依赖输入帧与防捕获替换，使生成器现已能绑定普通分阶段 `Type` 输入、在上下文展开包中保留 `Type` 证据并补全普通 `Type` 默认参数；
   - **依然原样存在的硬边界**：
     - `compiler/elaboration/src/program/cmtt/generators/type_inputs.rs:49-50`（`generator_required_type`）在定义检查阶段若无法静态获知非闭合上下文 `Type` 计算的结果身份，依然直接报错 `"contextual Type computation requires a result identity known during definition checking"`；
     - `function_templates.rs:20-70` 依然克隆整包 HIR，且共享 CMTT 函数体模板展开、子句替换、显式模板实参兼容性校验与 `derivation.rs:39-44` 带参 `derive fn` 实例化依然全部硬编码返回 `"not implemented"`；
     - `PatternKind::CodeEvidence` 依然 100% 无法编译为字节码。

2. **源语言定义构建器（`library/meta/definitions/`）**：
   - 今日 `02:58` 提交 `63cf1ff7` 新增了共享字段描述模块 `library/meta/definitions/fields.fl`（34 行，`FieldDescription.from_object`），并在 `enums.fl`（扩至 234 行）中支持通过有序 `Object` 构建具名记录载荷枚举变体（`structs.fl` 同步收敛至 108 行复用 `FieldDescription`）；
   - **源语言与内部 Rust HIR 组装层的不对称鸿沟完全未变**：源语言 Flurry 用户代码依然只能构建**无泛型参数、无默认值、无 `where`/`requires` 子句的单态结构体与单态枚举**（且语义发布底层仍克隆整包候选 `hir::Package`），完全没有泛型结构体/枚举、函数、Trait、`impl`、`typealias` 或 `newtype` 的公开源语言 Builder。

3. **反射、属性 ABI 与宏系统（过去 12 小时全部 0 突破）**：
   - `library/meta/reflection/structure.fl` 维持 **46 行、7 个结构体/枚举查询函数**（函数签名、Trait 成员与实现、属性、目标内存布局 `size_of`/`align_of`/`offset_of` 反射全为 0）；
   - `^attrs.abi(.c)` 等调用约定属性依然止步于前端 `Object` 求值与属性合并输出，尚未接入函数类型检查、调用检查与 LLVM 后端降码；
   - `docs/macro/construction-macro.md`（构造宏与 `TokenBuffer`）及 `docs/macro/template-macro.md`（词法模板宏）维持 **0% 实现**。


---

## 第六章：六大内置包（`library/`）39 文件全量对账、晨间新增 `AGENTS.md` 边界冲突与后端 `IIR` 午间评估

### 6.1 六大内置包 39 个 `.fl` 源文件全量清单与实现状态核查

截至今日午间 `HEAD = a4b51d13`，`library/` 目录下共包含 **6 个内置包、39 个 `.fl` 源文件、总计 `4,120` 行 Flurry 代码**（较昨夜 `eda1efb5` 的 36 文件 `3,911` 行新增 3 个文件、净增 `+209` 行）。以下逐一列出全部 39 个文件的精确行数、过去 12 小时变动与实际实现边界：

| 包名 | 源文件路径 | 行数 | 较昨夜 `eda1efb5` 变动 | 实际承载内容与完成度边界 |
|---|---|---:|---|---|
| **`builtin`** | `library/builtin/lib.fl` | 41 | `+2` | 包根导出与 `builtin.prelude`（今日 `a4b51d13` 新增导出扩展 Trait `TextBytes`） |
| **`builtin`** | `library/builtin/primitives.fl` | 30 | 0 | 基础标量、`Type`、`Integer`、`Float`、`Symbol`、`str`、`BitVec<n>` 集中 `typealias` |
| **`builtin`** | `library/builtin/types/tuple.fl` | 6 | 0 | `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;` |
| **`builtin`** | `library/builtin/types/option.fl` | 79 | 0 | 运行时 `OptionalOps` Trait 及 `impl OptionalOps for ?T`（12 个方法） |
| **`builtin`** | `library/builtin/types/result.fl` | 66 | 0 | 运行时 `ErrorResultOps` Trait 及 `impl ErrorResultOps for !E T`（10 个方法） |
| **`builtin`** | `library/builtin/numeric/comparison.fl` | 237 | 0 | 标量比较、极值与受检数值辅助协议 |
| **`builtin`** | `library/builtin/numeric/math_intrinsics.fl` | 386 | 0 | 运行时 LLVM `host-intrinsic.*` 泛型初等数学函数包装 |
| **`builtin`** | `library/builtin/protocols/conversion.fl` | 9 | 0 | `From` / `Into` 转换协议最小声明 |
| **`builtin`** | `library/builtin/protocols/iterator.fl` | 627 | **`+57`** | `Iterator` 协议及适配器集；今晨 `c9501197`、`79b8f466` 新增可失败内联消费与无初值可失败归约 |
| **`builtin`** | `library/builtin/protocols/meta_list_patterns.fl` | 15 | 0 | `meta.List` 模式匹配协议桥接钩子 |
| **`builtin`** | `library/builtin/protocols/native_resources.fl` | 23 | 0 | 原生资源生命周期底层协议声明 |
| **`builtin`** | `library/builtin/protocols/ops.fl` | 79 | 0 | 算术、位运算与索引运算符重载 Trait 声明 |
| **`builtin`** | `library/builtin/protocols/patterns.fl` | 17 | 0 | 自定义模式解构与观察重映射协议声明 |
| **`builtin`** | `library/builtin/protocols/resources.fl` | 120 | 0 | `Once`（含 `impl Once for T where T {}`）、`Drop`、`Move`、`Copy`、`Clone` 资源能力定义 |
| **`builtin`** | `library/builtin/protocols/traits.fl` | 327 | 0 | `PartialEq`、`Eq`、`PartialOrd`、`Ord`、`Hash`（含 `comptime_hash`）；顶部含 5 处散落 `.symbol'builtin` |
| **`builtin`** | `library/builtin/text_impl/bytes.fl` | 24 | `+1` | 今日 `a4b51d13` 改写为运行时扩展 Trait `TextBytes`（违背 §3 固有实现规则；顶部保留 2 处重复 `'builtin`） |
| **`meta`** | `library/meta/lib.fl` | 31 | `+2` | 包根、`List` 集中绑定及 `meta.prelude`（今日 `a4b51d13` 新增导出 `ComptimeTextBytes`） |
| **`meta`** | `library/meta/bindings.fl` | 153 | 0 | `Object` 与 27 项 `meta` 操作集中绑定 + 120 行绕过 `TyPlaceholder` 的具名转发包装函数 |
| **`meta`** | `library/meta/data/errors.fl` | 61 | 0 | 昨夜已升级为 `pub pure comptime trait ComptimeErrorResultOps` |
| **`meta`** | `library/meta/data/integer.fl` | 82 | 0 | `Integer` 固有精确算术方法（`div_euclid`、`rem_euclid`、`gcd`、`lcm` 等） |
| **`meta`** | `library/meta/data/list.fl` | 537 | **`+89`** | `List<T>` 固有方法；昨夜至上午 `62ebf424`、`5db404ac`、`f97f2138` 新增 `get`/`first`/`last` 及可失败映射/折叠/遍历/无初值归约 |
| **`meta`** | `library/meta/data/object.fl` | 156 | 0 | 有序键值 `Object` 固有方法（`slice`、`replace_range`、`foreach`、`fold`、`filter`、`flat_map`） |
| **`meta`** | `library/meta/data/optional.fl` | 73 | 0 | 昨夜已升级为 `pub pure comptime trait ComptimeOptionalOps` |
| **`meta`** | `library/meta/data/text.fl` | 22 | **新增 (`+22`)** | 今日 `a4b51d13` 新增编译期扩展 Trait `ComptimeTextBytes`（违背 `AGENTS.md` §3 固有实现规则） |
| **`meta`** | `library/meta/text_impl/bindings.fl` | 3 | **新增 (`+3`)** | 今日 `a4b51d13` 新增全库**第 3 处** `.str_byte_length'builtin` 与 `.str_byte'builtin` 重复绑定 |
| **`meta`** | `library/meta/definitions/fields.fl` | 34 | **新增 (`+34`)** | 今晨 `63cf1ff7` 抽出的共享单态字段描述 `FieldDescription.from_object` |
| **`meta`** | `library/meta/definitions/structs.fl` | 108 | `-12` | 单态 `StructBuilder`（改为复用 `FieldDescription`，仍无泛型参数与子句能力） |
| **`meta`** | `library/meta/definitions/enums.fl` | 234 | **`+32`** | 单态 `EnumBuilder`；今晨 `63cf1ff7` 新增从 `Object` 构建具名记录变体载荷（仍无泛型参数能力） |
| **`meta`** | `library/meta/numeric/scalar_math.fl` | 386 | 0 | 与 `builtin/numeric/math_intrinsics.fl` 逐行同构的 `comptime-intrinsic.*` 编译期数学副本 |
| **`meta`** | `library/meta/reflection/structure.fl` | 46 | 0 | 仅 7 个名义结构体/枚举字段与变体查询函数；函数、Trait、属性与布局反射为 0 |
| **`build`** | `library/build/lib.fl` | 6 | 0 | `build` 包根导出 |
| **`build`** | `library/build/info/mode.fl` | 7 | 0 | 编译模式查询（含私自重绑 `Symbol = .Symbol'builtin`） |
| **`build`** | `library/build/info/package.fl` | 28 | 0 | 包元数据查询（含私自重绑 `Object`、`Symbol`、`Type`、`str`、`.object_get'builtin`） |
| **`build`** | `library/build/info/target.fl` | 31 | 0 | 目标平台查询（含私自重绑 `Symbol`、`Integer`、`Object`、`.object_get'builtin`） |
| **`attrs`** | `library/attrs/lib.fl` | 8 | 0 | `attrs` 包根与 `attrs.prelude` |
| **`attrs`** | `library/attrs/calling_convention/constructors.fl` | 12 | 0 | `abi` 属性构造器（含私自重绑 `Symbol`、`Object`） |
| **`attrs`** | `library/attrs/staging/phase.fl` | 4 | 0 | 阶段属性标记最小声明 |
| **`std`** | `library/std/lib.fl` | 10 | 0 | **纯空壳重导出**（无 `String`、无 `mem`、无分配器、无动态集合、无 I/O） |
| **`verification`** | `library/verification/lib.fl` | 2 | 0 | 仅模块占位的空包 |

---

### 6.2 今日最新 `HEAD` 提交 `a4b51d13` 新引入的两项 `AGENTS.md` 明文规则冲突与全库 `.symbol'builtin` 逐行审计

今日 `11:36` 刚刚合入 `dev` 顶端的提交 `a4b51d13`（`feat(text): expose byte observations through phase-specific traits`）是一个极具代表性的静态取证样本——该提交在打通 `str.byte_length()` 与 `str.byte(index)` 双阶段方法调用语法的同时，**直接正面违反了 `AGENTS.md` 第 3 节与第 5 节中的两条明确红线**：

1. **违反 `AGENTS.md` 第 3 节“固有方法禁止另造承载扩展 Trait，`?T` 与 `!E T` 是唯一确认例外”**：
   - `AGENTS.md:81` 原文明确规定：
     > **“为某个类型准备的方法直接定义在该类型的固有 `impl` 中，通过类型或接收者调用，不堆积为带类型名前缀的自由函数，也不为承载这些方法另造扩展 trait。可选类型与错误限定类型的方法是作者确认的例外：通过分别面向 runtime 与 comptime 的 trait 提供，两阶段保留相同方法名，不添加 `comptime_` 前缀。”**
   - `AGENTS.md:83` 亦明确授予内置包跨包固有实现豁免：“对编译器 builtin 类型，`builtin`、`meta`、`build`、`attrs`、`std`、`verification` 六个内置包都可以为其编写 `impl`（包括固有方法和 trait 实现），不受孤儿规则限制”；
   - 然而 `a4b51d13` 没有为内置类型 `str` 编写固有 `impl str`，而是模仿 `?T` / `!E T` 的例外机制，在 `library/builtin/text_impl/bytes.fl:11-24` 与 `library/meta/data/text.fl:9-22` 中**专门为承载 `str` 的两个基础字节读取方法另造了 `pub trait TextBytes` 与 `pub pure comptime trait ComptimeTextBytes` 两个扩展 Trait**，并塞入 `builtin.prelude` 与 `meta.prelude` 默认导出，把作者明确限定的唯一例外扩散成了普通内置类型的常规实现套路；
   - 此外，如 `a4b51d13` 提交说明 `Limitations` 节自述，经过资源检查的运行时 `str` 调用目前依然因缺少底层存储区域生命周期证据（missing backing-region lifetime evidence）而被拒绝，原生运行时链路并未真正闭环（已留作 `development/repros/native-text-method-provenance.fl` 失败复现例）。

2. **违反 `AGENTS.md` 第 5 节“集中绑定层建立具名绑定，已有绑定应复用，不得在各使用处重复绑定”**：
   - 昨夜晚间报告已记录全库有 **6 个文件、19 处**散落或重复建立的 `.symbol'builtin` 绑定（其中 `.str_byte_length'builtin` 与 `.str_byte'builtin` 已在 `traits.fl:1-2` 与 `bytes.fl:3-4` 重复绑定了两次）；
   - 今日 `a4b51d13` 不仅未清理既有重复，反而新建了 `library/meta/text_impl/bindings.fl:2-3`，写下了**全库第 3 份完全相同的原始内置符号绑定**（`pub const byte_length = .str_byte_length'builtin;`、`pub const byte = .str_byte'builtin;`），使全库非集中绑定层的散落/重复 `.symbol'builtin` 上升至 **7 个文件、21 处**：
     - `library/builtin/protocols/traits.fl:1-5`（5 处：`.str_byte_length'builtin`、`.str_byte'builtin`、`.symbol_byte_length'builtin`、`.symbol_byte'builtin`、`.integer_representation'builtin`）；
     - `library/builtin/text_impl/bytes.fl:3-4`（2 处：第 2 次绑定 `.str_byte_length'builtin`、`.str_byte'builtin`）；
     - `library/meta/text_impl/bindings.fl:2-3`（2 处：**今日新增第 3 次重复绑定** `.str_byte_length'builtin`、`.str_byte'builtin`，未放入 `meta/bindings.fl` 亦未复用 `builtin`）；
     - `library/attrs/calling_convention/constructors.fl:1-2`（2 处：重复绑定 `Symbol`、`Object`，其中 `Symbol` 已在 `builtin/primitives.fl:11` 公开定义，`Object` 已在 `meta/bindings.fl:4` 公开定义）；
     - `library/build/info/mode.fl:1`（1 处：重复绑定 `Symbol`，第 `7` 行另绑 `.build_mode'builtin`）；
     - `library/build/info/target.fl:3-5, 7`（4 处：重复绑定 `Symbol`、`Integer`、`Object` 与 `.object_get'builtin`，第 `31` 行另绑 `.build_target'builtin`）；
     - `library/build/info/package.fl:1-4, 6`（5 处：重复绑定 `Object`、`Symbol`、`Type`、`str` 与 `.object_get'builtin`，第 `28` 行另绑 `.build_package_metadata'builtin`）。

3. **32 项操作型 `.symbol'builtin` 强制无类型占位符 `_`（`TyPlaceholder`）的前端特例未变**：
   - 核查 `compiler/elaboration/src/program/builtin_bindings.rs:4-40`（`fn operation(name: &str) -> bool`），名单内共列出 **32 个内置操作名**（从 `"list_length"` 到 `"build_bits_enum_paths"`）；
   - 编译器至今不允许为这 32 项内置操作写出真实的 Flurry 多态或依赖函数类型签名，强制要求它们在 `const` 绑定处省略类型或写 `_`，迫使库层在 `meta/bindings.fl:37-153` 中继续维护百余行手工转发包装函数。

---

### 6.3 晨间新增 `Iterator` / `meta.List` 可失败遍历归约与 `EnumBuilder` 对象载荷实现及复杂度核查

1. **`builtin/protocols/iterator.fl`（627 行）与 `meta/data/list.fl`（537 行）功能增量**：
   - 提交 `c9501197` 与 `79b8f466`（配合 `program_verification` 中的 `2b0d9e99` 嵌套错误行事实传递与 `0dccbc8c` 编译期集合错误行输入）在运行时 `Iterator` 协议中打通了带 `!E` 错误传播的内联消费者与无初始值可失败归约；
   - 提交 `62ebf424`、`5db404ac` 与 `f97f2138` 在 `library/meta/data/list.fl` 中为 `List<T>` 固有实现新增了受检下标访问 `get`/`first`/`last`、可失败映射与折叠（`try_map`、`try_fold`）、可失败遍历与无初值归约；
   - **复杂度特征**：所有仅做只读扫描与标量累加的遍历/折叠方法为线性 $\Theta(N)$；但凡在循环内构造新列表的方法（如 `try_map`、`dedup_by`、`sort_by` 以及 `fields.fl:14-33` 中连续调用 `names.append` / `types.append` 的 `FieldDescription.from_object`），因受制于第二章 `2.4` 节核实的 `list_append.rs:78-97` 单次追加全表长度与拷贝工作量计费，在元素规模增长时依然维持 $\Theta(N^2)$ 步数消耗与宿主扫描开销。

---

### 6.4 `?T` / `!E T` 阶段专属协议、文档内部残留冲突、双份 `math`、空壳 `std` 与后端 `IIR` 边界核查

1. **`?T` 与 `!E T` 双阶段协议现状及文档残留冲突**：
   - 经昨夜 `7537260a..76a5cd60` 落地 `pure comptime trait` 优先级后，`library/meta/data/{optional,errors}.fl` 中的 `ComptimeOptionalOps` 与 `ComptimeErrorResultOps` 已能在默认同时导入 `builtin.prelude` 与 `meta.prelude` 的编译期代码中无歧义响应同名接收者方法调用；
   - `AGENTS.md` 第 `81` 行（确认 `?T`/`!E T` 通过 runtime 与 comptime 双 Trait 提供方法）与紧邻的第 `82` 行（旧文本要求 `?T`/`!E T` 直接用固有 `impl ?T`、称 `OptionalOps`/`ErrorResultOps` 属于待迁移实现）之间的文本自相矛盾在今日午间仍未清理；`library/builtin/protocols/traits.fl:24` 中的 `Hash::comptime_hash` 亦仍保留 `comptime_` 前缀。
2. **`math` 双包各 386 行镜像重复与 10 行空壳 `std` 持续零变化**：
   - `library/builtin/numeric/math_intrinsics.fl`（386 行）与 `library/meta/numeric/scalar_math.fl`（386 行）完全重复；
   - `library/std/lib.fl` 依然只有 **10 行空重导出**，`std.String`、`mem` 内存模块与一切标准库基础设施仍为 **0 实现**。
3. **`IIR` 与 `materialization` 午间边界核查**：
   - 今晨提交 `bfc636a5` 与 `9de87074` 让 `IIR` 与物化器能够将冻结在 `Term::NominalValue` 中的普通集合输入折叠为元素表达式序列；
   - 但 `compiler/iir/src/lib.rs:95-115` 中的 `FunctionInstance` **依然原样包裹前端 102 变体的 `nir::program::Function`**，未建立剥离纯编译期节点的独立后端 IR 类型定义；`Package::validate` 中对 `callable_identities` 的逐引用点 `iter().any(...)` 线性扫描、物化器 `InstanceKey` 的 `TupleValue` 折叠特判，以及 0% 的运行时依赖类型擦除通道均保持昨夜原状。


---

## 第七章：夜间至午间 64 次新增提交（`62ebf424..a4b51d13`）逐笔取证台账、权威规范逐条对账与午报总结论

### 7.1 昨夜晚报完稿（`62ebf424`）至今日午间（`a4b51d13`）全部 64 次新增提交逐笔取证台账

为完整留存今日凌晨 `01:28` 至午间 `11:36` 十小时内全部 64 次新增提交（`245` 个文件变更、`+18,955 / -5,353` 行；昨夜 `eda1efb5..62ebf424` 的前 17 次提交已在昨夜晚报 `7.4` 节逐项登记）的真实代码落地事实与尚未消除的设计偏离边界，下表按拓扑时间顺序对全部 64 次提交逐一取证核对：

| 序号 | 提交哈希与标题 | 所属子系统 | 实际落地的代码与行为事实 | 该提交未触及或仍残留的设计偏离边界 |
|---:|---|---|---|---|
| 01 | `3cbdf0ec` `feat(comptime): restore scoped closures and their capture graphs` | `comptime_interpretor` / 契约恢复 | 新增 `scoped_restore.rs`，支持跨调用方参数望远镜返回时恢复无环捕获闭包 `Value::Closure` 与共享存储 `Value::Storage` 拓扑且不与生产方发生别名共享。 | 环状捕获/存储图、`Value::Pointer`、`ComptimeReference` 仍报错拒绝；捕获闭包仍无法冻结为 `nir::Term` 作为 `NormalForm` 类型实参。 |
| 02 | `3d0b39f6` `feat(comptime): restore scoped expression and pattern code witnesses` | `comptime_interpretor` / CMTT | 在 `scoped_restore.rs` 中补齐表达式与模式上下文代码见证 `Value::Code` 的类型、端口与缺省表达式作用域恢复。 | `Value::Code` 仅作为编译期运行时值传输，仍不能进入 `NormalForm` 参数白名单，且三套跨阶段值转换管线依旧分立。 |
| 03 | `20940b41` `feat(nir): represent dependent inputs in contextual signatures` | `nir` / CMTT | 在上下文代码函数签名 `CodeFunctionSignature` 中引入有序依赖输入参数帧表示，使后续上下文端口域可引用前序编译期输入。 | 仅限编译期依赖输入帧；无 `TypeCore` + `EnvironmentPlan` 核心表示，运行时依赖类型 `lift` 仍为 0%。 |
| 04 | `023f09eb` `fix(nir): prevent capture in dependent input substitution` | `nir` / 替换 | 修复依赖输入帧做嵌套 `Bound` 替换时的索引偏移与变量意外捕获漏洞，保证多层依赖上下文替换封闭性。 | 每次替换仍递归深拷贝整棵 43 变体 `nir::Term` 树并逐节点扣减拷贝预算。 |
| 05 | `408e3ff8` `refactor(cmtt): share pattern generator argument preparation` | `elaboration` / CMTT | 将表达式生成器与模式生成器的上下文实参准备流程抽取共用，消除两套入口的依赖顺序偏差。 | `PatternKind::CodeEvidence` 在字节码编译器 `patterns.rs:309-311` 中依然 100% 返回 `None` 整函数回退树解释器。 |
| 06 | `613d5a97` `feat(cmtt): bind ordinary staged Type inputs in generators` | `elaboration` / CMTT | 允许 CMTT 生成器绑定普通分阶段 `Type` 输入参数并在后续上下文端口检查中直接消费其类型身份。 | `generator_required_type`（`type_inputs.rs:49-50`）仍要求非闭合上下文 `Type` 计算在定义检查期即具静态已知结果身份。 |
| 07 | `d405570a` `fix(cmtt): preserve Type evidence in contextual spread packets` | `elaboration` / CMTT | 在上下文变参展开数据包（spread packets）传输中保留元素 `Type` 域证据，防止展开后退化为未知值域。 | 变参收集容器本身在前端仍硬编码绑定内置 `meta.List`。 |
| 08 | `ca243e92` `feat(cmtt): complete ordinary Type defaults in contextual calls` | `elaboration` / CMTT | 在上下文代码调用点按前序已决参数补全普通 `Type` 缺省实参表达式。 | `function_templates.rs` 中的共享 CMTT 函数体模板展开与显式模板参数检查仍直接报错 `"not implemented"`。 |
| 09 | `63cf1ff7` `feat(meta): build named enum payloads from Object descriptions` | `library/meta` / 构建器 | 抽出 `meta/definitions/fields.fl`（`FieldDescription.from_object`），并在 `EnumBuilder` 中新增从有序 `Object` 构建具名记录变体载荷的方法。 | 源语言 `StructBuilder` / `EnumBuilder` 依然只能生成无泛型参数、无约束子句的单态类型；循环 `append` 字段仍受 $\Theta(N^2)$ 全表计费制约。 |
| 10 | `46c46b82` `fix(comptime): supply construction values to nested invocations` | `elaboration` / `luna` | 向嵌套编译期调用正确传递外层正在构造中的已决常量/类型值环境，修复嵌套求值找不到外层分阶段绑定的缺失。 | 每次嵌套或独立查询依然在 `memoization.rs` / `invocation.rs` 中新建短命 `Interpreter` 实例，字节码缓存跨查询复用率仍为 0%。 |
| 11 | `1bb8d3e7` `fix(cmtt): infer collected normal-form inputs from their signatures` | `elaboration` / CMTT | 在上下文调用推断中按 `NormalForm` 声明签名反推被收集变参输入的元素域，减少对固定内置列表字面量的假设。 | 仅内置 `Tuple` / `List` 拥有编译器注册的收集器角色；用户源码函数仍无法成为保留头部的 `NormalForm`。 |
| 12 | `ca335a39` `fix(comptime): preserve domains in collected normal-form inputs` | `elaboration` / `nir` / VM | 按声明与替换后的输入域观察收集到的 NF 集合实参（含空列表），并将 `NormalFormArgument` 中的 `TypeList`/`TypeListSpread` 重命名为 `List`/`ListSpread`。 | `NormalFormArgument` 作为平行于 `nir::Expr` 的第二套微型 AST 以及 11 处 `input as *const A as usize` 宿主裸指针映射键依然完整保留。 |
| 13 | `2a6d186a` `refactor(comptime): decode Type lists through ordinary collection inputs` | `comptime_interpretor` | 让解释器在读取 `Type` 列表输入时兼容普通集合冻结载荷解码，为废除专用 `TypeListValue` 编码做读取侧过渡。 | 读取侧仍依赖 `Role::TypeList` 编译器特权角色判定，不适用于用户自定义容器类型。 |
| 14 | `3228bb5b` `refactor(comptime): share list contracts for function clause inputs` | `elaboration` / 子句 | 统一函数子句中列表输入契约的校验入口，消除 `List<Type>` 与普通值列表在子句准入时的双套判断分支。 | `supported_input_type_with_collections_in`（`normal_forms.rs:279-315`）对用户自定义 `NormalForm` 头依然执行 `_ => return false` 硬封锁。 |
| 15 | `b483feef` `refactor(comptime): reconstruct tuples through declaration layout evidence` | `comptime_interpretor` / `Tuple` | 解释器重建元组类型与值时改为查询声明侧注册的元组布局证据，不再仅靠裸 `Term` 形状硬猜元组身份。 | `BuiltinCallable::Tuple` 与 `Role::Tuple` 特权标记仍在 `normal_forms.rs` 中硬编码。 |
| 16 | `ee7c73ed` `refactor(types): use declaration layouts for completed associated values` | `type_resolution` | 在已完成关联类型与关联值归一化检查中改用声明布局证据识别收集器与元组结构。 | `Term::Tuple(Vec<Term>)`、`Term::NormalForm(Tuple, ..)` 与 `Term::TupleValue` 三重元组表示依旧并存。 |
| 17 | `8dbcafab` `refactor(types): carry tuple layout evidence through error transport` | `type_resolution` / 错误行 | 在 `!E T` 错误结果类型跨层传输与归一化过程中显式携带元组与列表声明布局证据。 | 声明布局证据仅服务于内置语言项注册表，未构成面向用户类型的通用代数数据类型协议。 |
| 18 | `7beeec5e` `fix(ptc): validate tuple kind witnesses with ordinary closed inputs` | `ptc` | 在 `compiler/ptc/src/lib.rs` 增加 134 行闭合不可变输入树校验，使元组 kind 反例见证支持普通冻结列表载荷。 | PTC 整体仍仅含 4 类原子命题与朴素队列，无布尔子句组合、无 CDCL 冲突学习、无 11 类理论求解器。 |
| 19 | `9de87074` `refactor(iir): fold staged lists through ordinary element expressions` | `iir` / `materialization` | 物化阶段折叠分阶段列表常量时改走普通元素表达式序列，不再依赖专用 `TypeListValue` 表达式节点。 | `iir::FunctionInstance` 仍直接原样持有前端 102 变体的 `nir::program::Function`。 |
| 20 | `cc750192` `refactor(elaboration): observe lists through their declared value domains` | `elaboration` | 前端静态列表观察改为依据声明的值域提取元素，不再假定所有被观察的静态列表元素必为 `Type`。 | 静态窥孔折叠器 `known_scalars`/`known_patterns`/`constants.rs` 与主 VM 多求值器并存格局未变。 |
| 21 | `32039b11` `refactor(comptime): centralize admitted list freezing` | `nir` / `comptime_interpretor` | 新增 `nir::comptime_values::freeze_admitted_list`，集中所有已准入编译期列表到 `nir::Term` 的冻结编码逻辑。 | 集中后的冻结器仍只认 `Term::NormalForm` 单参内置列表形状，普通用户结构体容器不享有同等集合协议。 |
| 22 | `83f3d2ec` `refactor(comptime): retain domains in generic list concatenation` | `nir` / `elaboration` | 将原无域的 `Term::TypeListConcat` 升级为携带显式列表类型域 `ty: Box<Term>` 的 `Term::ListConcat`。 | 符号级列表拼接在未收敛为具体常量前仍不支持跨任意用户容器的通用代数简化。 |
| 23 | `837829f6` `feat(inference): infer inputs through ordinary immutable aggregates` | `type_resolution` / 推断 | 支持透过普通不可变聚合值（含冻结在 `NominalValue` 中的列表与结构体载荷）反向推断未知泛型与编译期输入参数。 | 推断元变量 `MetaId` 仍静态锁定 `Sort::{Type, ComptimeValue}`，不支持依赖高阶计算才决定 `Sort` 的一等元变量。 |
| 24 | `fe324028` `feat(comptime): capture immutable lists in residual calls` | `elaboration` / 残余调用 | 允许分阶段残余调用（residual calls）按完整声明域捕获不可变编译期列表实参。 | 残余调用一旦落入物化 `IIR` 图（`self.graph.is_some()`），编译期求值仍 100% 退回 AST 树解释器。 |
| 25 | `ccb6abfb` `fix(elaboration): traverse tuple storage through declaration layouts` | `elaboration` / 存储 | 前端遍历元组存储字段时改由声明布局元数据提取元素类型列表，兼容普通 `NominalValue` 列表编码。 | 开放泛型签名中依赖抽象参数 `<Es: meta.List<Type>, x: Tuple<.Es = Es>>` 仍因 `Es` 非字面量 `NominalValue` 而被 `type_list_fields_with_layouts` 拒绝。 |
| 26 | `f151a4f9` `fix(purity): inspect tuple fields through declared collector layouts` | `elaboration` / 纯度检查 | 纯度与资源能力检查器读取元组字段时统一改走声明收集器布局接口。 | 仅替换内置 `Tuple` 字段读取辅助函数，未减少 `Tuple` 在各检查器中的专用分支数量。 |
| 27 | `af12b21b` `refactor(comptime): freeze tuple collectors through declared domains` | `comptime_interpretor` | 上下文 `Tuple` 收集器在冻结实参列表时改为读取注册声明域并调用共享 `freeze_admitted_list`。 | 动态 NF 应用 `Checker::dynamic_normal_form_application` 在前端仍仅接受纯位置实参，拒绝具名实参 `T<.Es = Es>`。 |
| 28 | `b5f053df` `feat(comptime): admit collection-valued implementation inputs` | `elaboration` / `impl` | 允许 `impl` 块头部的编译期参数接收已准入的集合值（如 `List<T>`）并参与实现匹配。 | 孤儿规则豁免与集合匹配仅围绕内置 `List` 布局工作，未开放任意用户自定义 `NormalForm` 头参与同等 `impl` 索引。 |
| 29 | `444afde3` `refactor(nir): admit callable collections through shared value checks` | `nir` / 可调用集合 | 让元素为无捕获具名函数身份（`Term::FunctionValue`）的 `List` 复用共享集合值准入校验。 | 元素若为捕获外层词法环境的普通编译期闭包（`Closure`），依然无法通过集合准入冻结进 `Term`。 |
| 30 | `e6dd3b93` `fix(elaboration): stage runtime bodies over declaration clause inputs` | `elaboration` / 分阶段 | 在检查含声明子句编译期输入的运行时函数体时，确保已决子句集合与依赖值对函数体分阶段特化可见。 | 运行时形参反向进入类型与子句契约的运行时依赖类型（`lift`）依然为 0% 实现。 |
| 31 | `4e6c3f44` `fix(comptime): admit collection inputs through nominal value boundaries` | `comptime_interpretor` | 允许编码在 `Term::NominalValue` 中的普通列表集合跨越名义值准入与还原边界。 | 准入前提依然强绑定编译器 `Role::TypeList` 布局身份校验。 |
| 32 | `d237f9ef` `fix(elaboration): carry collection evidence into nominal observations` | `elaboration` | 在对名义类型与冻结值做字段/元素观察时显式传入集合布局证据，使 `NominalValue` 列表可被正常读取。 | 源语言公开反射 `meta/reflection/structure.fl` 仍停留在 46 行 7 个结构体/枚举查询函数，未新增任何新反射 API。 |
| 33 | `f9fbbdab` `refactor(elaboration): read tuple coverage from declaration metadata` | `elaboration` / 模式覆盖 | 穷尽性与模式覆盖率检查器改为从声明元数据读取元组字段结构，不再硬编码匹配 `TypeListValue`。 | `Tuple` 覆盖率逻辑仍作为区别于普通记录/名义类型的专用元组分支存在。 |
| 34 | `695fb8e6` `refactor(elaboration): inspect staged tuples through declared layouts` | `elaboration` / 分阶段 | 分阶段元组表达式与类型检查统一通过声明布局元数据读取元素域。 | 前端 13 处 `H::List` 列表字面量与变参收集点硬编码直绑内置 `meta.List` 未改变。 |
| 35 | `016513b8` `fix(comptime): check residual clauses on direct runtime invocation` | `elaboration` / 子句 | 修复编译期直接处理含残余 `where`/`requires` 子句的运行时函数引用时的子句契约漏检问题。 | 残余子句判定依然依托朴素 4 原子 PTC 与局部合一，不支持析取或蕴含命题推理。 |
| 36 | `a70e0889` `fix(elaboration): read spread widths from ordinary list carriers` | `elaboration` / 展开 | 变参展开宽度提示查询（`spreads/layout.rs`）支持从普通列表构造器与 `NominalValue` 冻结列表中读取已知静态长度。 | 动态生产者调用与可变列表绑定的展开宽度在静态阶段仍为未知，依赖封闭特化。 |
| 37 | `7fc9ad9b` `refactor(comptime): retain declared domains in frozen Type lists` | `comptime_interpretor` | 冻结元素为 `Type` 的列表时保留完整的 `NormalForm(List, [Type])` 声明域，不再丢弃外层列表类型身份。 | 为正式移除无域 `Term::TypeListValue` 的前置过渡提交。 |
| 38 | `8a5acb1d` `fix(inference): require collection domains for partial tuple contexts` | `type_resolution` / 推断 | 在部分已知的元组推断上下文中要求显式验证收集器集合域身份，防止无域残余混入元组推断。 | `InputContext::NormalTuple` 等元组专用推断上下文分支在 `type_resolution/src/calls.rs` 中依旧保留。 |
| 39 | `8c0de414` `test(library): restore conversion protocol fixture coverage` | `tests` / `library` | 恢复转换协议测试夹具对具名内置原始类型绑定的规范引用覆盖。 | `library/builtin/protocols/conversion.fl` 本身仍仅 9 行最小声明。 |
| 40 | `a521407b` `test(builders): exercise branch-selected ordinary list layouts` | `tests` / 构建器 | 增加条件分支选择产出的普通列表输入喂给 `StructBuilder` / `EnumBuilder` 的回归测试。 | 构建器本体仍仅支持单态结构体与单态枚举。 |
| 41 | `bfc636a5` `feat(iir): fold ordinary frozen collection inputs` | `iir` / `materialization` | 在 `IIR` 常量折叠与实例物化中支持直接消费编码为 `Term::NominalValue` 的普通冻结列表输入。 | 物化 `InstanceKey` 中的 `TupleValue` 折叠特判（`staging.rs:8-9`）仍原样保留。 |
| 42 | `14a4e17e` `perf(comptime): reuse list buffers for frozen append suffixes` | `comptime_interpretor` / VM | 字节码与值引用列表追加融合在后缀为只读冻结值时复用唯一持有的底层 `Vec<Value>` 分配缓冲。 | `list_append.rs:78-97`（`charge_appended_list`）每次追加仍遍历整个合并列表计费，循环追加复杂度仍为 $\Theta(N^2)$。 |
| 43 | `925c9cb6` `fix(cmtt): observe list Type projections without replacing storage` | `elaboration` / CMTT | 在 CMTT 生成器中观察列表 `Type` 元素投影时避免覆盖底层生成器草稿存储槽位。 | CMTT 生成器草稿数据层仍作为独立于主 VM 的平行求值状态层存在。 |
| 44 | `0613d31a` `test(builders): bind primitive names in generated definition fixtures` | `tests` / 构建器 | 清理编译器内部生成定义 Rust 测试夹具中的原始 `.symbol'builtin` 直写，改为先建具名绑定。 | 仅清理测试夹具；`library/` 正式内置包源码中的散落重复 `.symbol'builtin` 未清理。 |
| 45 | `48b0fae0` `refactor(nir): retire the specialized Type-list value expression` | `nir` / `comptime_compiler` | 正式从 `nir::ExprKind` 中删除 `TypeListValue`（`ExprKind` 由 103 变体减为 102 变体）。 | `ExprKind::TypeList` 与 `ExprKind::TypeListIndex` 两个专用表达式变体仍留在 `nir::program::ExprKind` 中。 |
| 46 | `8e4ce6c4` `test(cache): supply primitive bindings and build dependencies` | `tests` / 缓存 | 为构建缓存测试夹具补齐显式内置原始类型绑定与 `build` 包依赖声明。 | 驱动层编译期 VM 跨查询字节码缓存与 `middle::Db` 跨会话缓存仍未实现。 |
| 47 | `819fbc6b` `fix(comptime): require list domains in composition and metadata` | `elaboration` / `build` | 在列表组合操作与构建元数据读取路径上强制校验精确列表类型域。 | `library/build/info/{mode,target,package}.fl` 顶部的 10 处散落重复 `.symbol'builtin` 绑定仍未清理。 |
| 48 | `4bc43424` `fix(comptime): require declared domains for list and tuple inputs` | `nir` / `comptime_interpretor` | 全面要求所有列表与元组冻结输入携带已注册声明域，封堵无域紧凑类型列表写入路径。 | 声明域授权依然写死在 `BuiltinCallable::{List, Tuple}` 与 `Role::{Tuple, TypeList}` 上。 |
| 49 | `9b98426c` `refactor(comptime): retire domainless type-list terms` | `nir` / 全工作区 | **正式从 `nir::Term` 中删除 `Term::TypeListValue`**（`Term` 由 44 变体减为 43 变体），完成冻结列表在 `Term::NominalValue` 上的载体合流。 | `TypeCore` / `TypeRef` / `TypeInterner` 依然 0 生产引用；用户源码 `pure comptime fn -> Type` 依然 0% 保留 `NormalForm` 头。 |
| 50 | `c9501197` `feat(iterator): support fallible inline consumers with error flow facts` | `library/builtin` / 验证 | 在 `builtin/protocols/iterator.fl` 与 `program_verification` 中支持带 `!E` 错误传播的内联迭代器消费方法。 | 仅限内联迭代消费链路；通用高阶代数效应与错误行多态仍受各自 ABI 边界约束。 |
| 51 | `2b0d9e99` `feat(verification): transport facts across nested error row layouts` | `program_verification` | 在移动与初始化流分析中支持跨嵌套 `!E T` 错误行布局传递程序验证事实。 | `program_verification/src/moves/effects.rs` 仍含有未提交工作区改动，且该 Crate 内仍有数十处 `expr as *const Expr as usize` 裸指针键。 |
| 52 | `0dccbc8c` `feat(elaboration): accept comptime collections as error row inputs` | `elaboration` / 错误行 | 允许 `!E T` 错误限定行接收编译期集合展开输入构造复合错误集。 | 错误行规范化（`Term::error_result`，`types.rs:341-361`）仍按 `ToString::to_string` 文本排序去重已完成标签。 |
| 53 | `73830c63` `test(inference): distinguish head proposals from inverse equality` | `tests` / 推断 | 新增回归测试区分不透明 `NormalForm` 头部候选提议与逆向类型等式合一。 | 用户在 Flurry 源码中依然无法声明任何自定义的 `NormalForm` 类型头。 |
| 54 | `79b8f466` `feat(iterator): add fallible reduction without an initial value` | `library/builtin` | 在 `library/builtin/protocols/iterator.fl` 新增无初始种子的可失败归约方法（文件增至 627 行）。 | `std` 标准库依然为 10 行空壳，没有任何真实动态容器（如 `Vec`/`String`/`HashMap`）实现该 `Iterator` 协议。 |
| 55 | `b5d437ad` `fix(verification): preserve nested pattern guard conditions` | `program_verification` | 修复嵌套模式匹配守卫（pattern guards）在控制流与初始化分析中丢失外层前置条件的问题。 | 编译期字节码侧遇到 `PatternKind::CodeEvidence` 或超深嵌套模式仍整函数退回树解释器。 |
| 56 | `c8be0192` `fix(verification): retain ordered cross-field guard relations` | `program_verification` | 在多字段结构模式守卫分析中保留按求值顺序建立的跨字段布尔关系事实。 | 程序状态规格与类型级 PTC 严格分治，PTC 本体仍无算术或布尔子句求解能力。 |
| 57 | `f979ef1c` `test(host): restore explicit primitive bindings in contract fixtures` | `tests` / 宿主契约 | 清理宿主契约集成测试夹具中的原始 `.symbol'builtin` 访问。 | 内置包正式源码中的散落重复 `.symbol'builtin` 仍未清理。 |
| 58 | `5db404ac` `feat(meta): add fallible list mapping and folding` | `library/meta` | 在 `library/meta/data/list.fl` 新增支持 `!E` 错误传播的 `try_map` 与 `try_fold` 固有方法。 | `try_map` 在循环中逐项追加结果列表，底层 `charge_appended_list` 依然产生 $\Theta(N^2)$ 步数计费。 |
| 59 | `07f71606` `refactor(comptime): unify list admission through element domains` | `comptime_interpretor` | 移除解释器内残余的 `is_type_list_input` 回退扫描，统一按已注册列表元素域执行构造、索引、拼接与 NF 输入准入。 | 提交 `Limitations` 明示：内部遗留指针传输（`Value::Pointer`）未做改动。 |
| 60 | `acc03846` `fix(query): synchronize shared cache and evaluation state` | `compiler/query` | 为 `QueryEngine` 与 `QueryCache` 引入 `Mutex`/`Condvar` 线程拥有者重入同步，废除不安全的裸 `Sync` 实现。 | `middle::Db`（`queries.rs:97-107`）全编译器依然只有唯一 1 个 `hir_package` 查询。 |
| 61 | `cfec28ec` `feat(query): invalidate observed consumers when inputs change` | `compiler/query` | 在单次 `QueryEngine` 内记录查询依赖边，提供 `update_input` 级联失效下游观察者缓存。 | `query/src/lib.rs:30-31` 明示：无持久化指纹、无未变结果复用、无跨会话存储，驱动每次编译仍新建空白 `Db`。 |
| 62 | `f97f2138` `feat(meta): add fallible list traversal and seedless reduction` | `library/meta` | 在 `library/meta/data/list.fl` 补齐可失败遍历与无初值归约方法（文件增至 537 行）。 | 32 项底层操作在 `builtin_bindings.rs` 中仍强制使用无类型占位符 `_`（`TyPlaceholder`）。 |
| 63 | `a3d06237` `refactor(elaboration): separate pattern checking and guard evidence` | `elaboration` / 模式 | 将 `elaboration` 中的结构模式类型检查与布尔守卫证据收集拆分为职责清晰的子模块。 | `elaboration` 整体仍达 100,504 行，内部 5 套检查/求值机制并存未收敛。 |
| 64 | `a4b51d13` `feat(text): expose byte observations through phase-specific traits` | `library/builtin` & `meta` | 为 `str` 新增 `builtin.TextBytes` 与 `meta.ComptimeTextBytes` 扩展 Trait，并在 `meta/text_impl/bindings.fl` 新增字节读取绑定。 | **新引入两项 `AGENTS.md` 冲突**：违背 §3“不为承载方法另造扩展 trait（仅 `?T`/`!E T` 例外）”及 §5“禁止各处重复绑定 `'builtin`”（全库第 3 处重复绑定 `.str_byte'builtin`）；且资源检查下的运行时 `str` 方法仍因缺区域生命周期证据而失败。 |

---

### 7.2 权威设计文档（`docs/`）与 `AGENTS.md` §3 & §5 逐条午间对账总表

以下将 `docs/` 核心设计契约及 `AGENTS.md` 第 3、5 节硬性纪律同今日午间 `HEAD = a4b51d13` 的代码现场逐条核对：

| 规范编号与权威出处 | 权威设计契约要点 | 今日午间（`a4b51d13`）真实代码实现事实 | 午间吻合度定性 |
|---|---|---|---|
| **S01**<br>`docs/comptime/overview.md`<br>`docs/compilation/iir-and-codegen.md` | 基于 `IIR` 的单一自包含编译期字节码虚拟机，消除 AST 树遍历双轨求值。 | 字节码保持 103 条 `Op`、覆盖 **87/102** 种现存 `ExprKind`，但（1）完全绕过 `IIR` 直编 `nir::Expr`；（2）`bytecode.rs:628-634` 在 `self.graph.is_some()`（物化 `IIR`）时 **100% 禁用字节码**；（3）6 类指令内嵌 `Arc<Expr>`/`Arc<Pattern>`，15 种 `ExprKind` 与 `CodeEvidence` 整函数回退 45,986 行树解释器；（4）每次查询重建 `Interpreter` 世界，跨查询字节码缓存命中率 0%。 | **双轨与主从倒置未解（物化主路径仍为 0% 字节码）** |
| **S02**<br>`AGENTS.md` §5<br>`docs/comptime/limits.md` | `comptime` 没有指针；`self` 使用值引用语义，内部存储引用不暴露为指针类型或操作，不耦合 runtime `Copy`。 | 源语言已无编译期指针语法，但 `comptime_interpretor/src/lib.rs:132` **仍保留 `Value::Pointer` 及整套指针读写求值分支**，驱动层仍保留 `with_budgeted_pointer_copy_permission` 预算逃生门。 | **表层语法已对齐，VM 内部仍残存指针值变体与逃生门** |
| **S03**<br>`AGENTS.md` §5<br>`docs/functions/comptime_fn.md` | Normal form 的头不展开；`Identity<T>` 不因函数体返回 `T` 就与 `T` 相等；NF 参数按签名接收普通编译期值。 | 内置 `List`/`Tuple` 保留 NF 头，无捕获具名函数声明可作为 NF 参数；但**用户在 Flurry 源码中定义的任何 `pure comptime fn -> Type` 依然 0% 保留 `NormalForm` 头**（调用即求值函数体展开），捕获闭包与 `Code` 亦不能作为 NF 参数冻结入 `Term`。 | **仅内置语言项具备 NF 头，用户定义 NF 头仍为 0%** |
| **S04**<br>`AGENTS.md` §5 | 不得为 `Tuple`、`meta.List<Type>` 设计特异规则；禁止将类型列表硬编码为 NF 参数类别或专用参数槽；通用机制须适用于用户定义。 | 今晨正式**退役了 `Term::TypeListValue` 与 `ExprKind::TypeListValue`**，所有 `List<T>` 统一冻结为带声明域的 `Term::NominalValue`；但 `BuiltinCallable::{List,Tuple}`、`Role::{Opaque,Tuple,TypeList}`、`supported_input_type_with_collections_in` 对用户 NF 类型与开放依赖 `Tuple<.Es = Es>` 的拒绝、`NormalFormArgument` 第二 AST、13 处 `H::List` 硬编码与 11 处宿主裸指针 `usize` 键均完整保留。 | **冻结编码已合流，特权角色与前端/求值特判仍全面存留** |
| **S05**<br>`AGENTS.md` §5<br>`docs/compilation/runtime-dependent-types.md` | 运行时依赖类型使用可 intern 的带洞 `TypeCore` 与引用端 `EnvironmentPlan`；支持 `lift` 运行时依赖索引。 | `nir/src/types.rs:1566-1695` 中的 `TypeCore`、`TypeRef`、`TypeInterner` **全仓生产代码 0 引用**；`EnvironmentPlan` **0 出现**；`lift` 与运行时依赖类型 **0% 实现**；开放类型签名位置仍拒绝符号位宽 `BitVec<n>`。 | **核心两层类型架构 0% 接线，运行时依赖类型 0%** |
| **S06**<br>`AGENTS.md` §5<br>`docs/type/propositional-constraints/` | PTC 只处理类型命题（19 类规范原子、布尔子句与增量 CDCL + 11 个理论求解器）；程序状态归验证层。 | 层间边界清晰；但 `compiler/ptc` 仅在 `7beeec5e` 增加 134 行闭合元组见证校验，**仍仅 4 类残缺原子、无布尔子句、无 CDCL、无理论求解器**。 | **职责边界合规，求解器本体远未达设计规格** |
| **S07**<br>`AGENTS.md` §5<br>`docs/compilation/local-dependencies.md` | Elaboration 与 `comptime` 交织；局部未决依赖挂起注册 waiter、就绪恢复；冻结稳定残余。 | 今晨 `scoped_restore.rs` 打通了跨作用域返回值的无环 `Closure`/`Storage`/`Code` 类型恢复；但 VM 仍无跨 Elaboration 的协程挂起/恢复帧，且 `normal/values.rs`、`normal_terms.rs`、`scoped_restore.rs` 三套值转换管线继续并立。 | **返回值恢复补齐无环闭包与 `Code`，仍无协程交织调度** |
| **S08**<br>`docs/compilation/incremental-queries.md` | 细粒度按需查询依赖图、持久化指纹比对与跨会话增量失效复用。 | 今晨 `acc03846`/`cfec28ec` 在 `compiler/query` 底座实现单引擎同步与进程内 `update_input` 失效；但 `middle::Db`（`queries.rs:97-107`）**全编译器仍仅 `hir_package` 1 个查询**，无持久化指纹，每次编译仍新建空白 `Db` 跑全量批处理。 | **底座新增单实例失效，编译器主线未拆分接线（仍仅 1 查询）** |
| **S09**<br>`docs/comptime/{cmtt,reflection,type-builder}.md` | 完整两阶段 CMTT 模板/派生、全量声明与内存布局反射、支持泛型与函数/Trait/`impl` 的源语言定义构建。 | CMTT 生成器已支持绑定分阶段 `Type` 输入，但开放上下文 `Type` 仍要求定义期静态身份，模板共享体与带参 `derive fn` 仍报 `"not implemented"`；`EnumBuilder` 新增 `Object` 具名变体载荷，但源语言构建器仍仅限单态 `Struct`/`Enum`；反射仍仅 46 行 7 函数。 | **局部易用性补强，泛型构建、代码构建与全量反射仍缺位** |
| **S10**<br>`docs/comptime/attribute.md`<br>`docs/macro/` | 函数 ABI 用属性（`^attrs.abi(.c)`）驱动类型检查与降码；提供 4 类构造宏与词法模板宏。 | `^attrs.abi(.c)` 仍止步于编译期 `Object` 求值与属性合并输出，未接通类型检查与 LLVM 降码；构造宏与词法模板宏 **0% 实现**。 | **ABI 降码未接通，两类宏系统 0%** |
| **S11**<br>`AGENTS.md` §3 & §5 | 方法直接定义在固有 `impl` 中，不为承载方法另造扩展 Trait（**仅 `?T` 与 `!E T` 为确认例外**）；无 `Option`/`Result`；`math` 归 `builtin`；`String`/`mem` 归 `std`。 | `?T`/`!E T` 已通过 `pure comptime trait` 实现双阶段同名无歧义调用（`AGENTS.md:81-82` 自身仍残留旧冲突段落，`Hash::comptime_hash` 仍带前缀）；**今日 `a4b51d13` 为 `str` 另造 `TextBytes` / `ComptimeTextBytes` 扩展 Trait，直接违背 §3 唯一例外规则**；`math` 仍维持双包各 386 行镜像重复；`std` 仍为 10 行空壳。 | **`?T`/`!E T` 已打通，但 `a4b51d13` 新违背 §3 固有方法纪律，`std` 仍空壳** |
| **S12**<br>`AGENTS.md` §5 | 禁止各处直写或重复绑定 `.symbol'builtin`，必须在六包集中绑定层建立并复用具名绑定。 | 今日 `a4b51d13` 新建 `meta/text_impl/bindings.fl` 写下全库第 3 份 `.str_byte'builtin` 重复绑定，使非集中绑定层散落/重复 `.symbol'builtin` 增至 **7 个文件、21 处**；`builtin_bindings.rs` 仍强制 **32 项**操作型绑定使用无类型 `_`（`TyPlaceholder`）。 | **散落重复绑定反增至 7 文件 21 处，32 项无类型特例未变** |
| **S13**<br>`AGENTS.md` §5 | `IIR` 保留高级特征且完成编译期部分、保留合法 runtime 依赖；每层 IR 具备稳定 S-expression `Display`。 | S-expression dump 已具备，今晨 `bfc636a5`/`9de87074` 支持折叠普通冻结集合；但 `iir::FunctionInstance` **仍直接包裹前端 102 变体 `nir::program::Function`**，`callable_identities` 校验仍做线性全表扫描，合法 runtime 依赖在 `IIR` 为 0%。 | **未建立独立于前端 `nir` 的后端表达式/类型定义** |


---

### 7.3 跨子系统数据表示断层矩阵与宿主裸指针地址键（`*const _ as usize`）全仓取证核查

为了把上述散落在各 Crate 中的偏离点还原为清晰的全局结构图景，本节对当前 `HEAD = a4b51d13` 下贯穿前端、类型系统、编译期虚拟机、物化器与程序验证层的两类横切结构现象进行定量汇总：

#### 一、五层核心数据结构（`HIR` / `nir::Term` / `nir::Expr` / `VM Value` / `IIR`）边界映射矩阵

在权威设计中，`HIR` 经类型推导与编译期交织后收敛为以 `TypeCore` + `TypeRef` 表示类型、以独立高级 `IIR` 表示程序的清晰分层结构，编译期 VM 直接执行 `IIR` 降码产物。而在今日午间的真实代码库中，同一语义对象在五个层次间的载体形态如下表所示：

| 语义对象类别 | 前端 `hir` 表示 | 类型与冻结层 `nir::Term`（43 变体） | 程序表达式层 `nir::ExprKind`（102 变体） | 编译期运行时 `comptime_interpretor::Value` | 后端物化层 `iir::Package` |
|---|---|---|---|---|---|
| **内置列表 `meta.List<Type>` 与 `meta.List<T>`** | 普通路径调用 / 13 处 `H::List` 字面量硬编码 | 今晨 `9b98426c` 合流为 `Term::NominalValue { ty: NormalForm(List, [T]), variant: None, fields }`（依赖 `Role::TypeList` 授权） | 今晨 `48b0fae0` 删除 `TypeListValue`，但仍保留 `ExprKind::TypeList` 与 `TypeListIndex` 专用节点 | 昨夜 `88a1c7c6` 合流为单一 `Value::List { ty, values }` | `9de87074`/`bfc636a5` 折叠为普通元素表达式，但 `FunctionInstance` 仍直接包裹 `nir::program::Function` |
| **内置元组 `Tuple<...Es>` 与元组值** | 元组类型语法 / 具名或展开调用 `Tuple<.Es = Es>` | **三轨并存**：`Term::NormalForm(Tuple, [NominalValue])`、`Term::Tuple(Vec<Term>)`、`Term::TupleValue(Vec<Term>)` | `ExprKind::TupleType`、`ExprKind::Tuple` + 第二微型 AST `NormalFormArgument::Tuple` | `Value::Type(Term)` / `Value::Tuple(Vec<Value>)` | `materialization/src/staging.rs` 在 `InstanceKey` 中对冻结元组执行 `TupleValue` 专用折叠 |
| **用户源码 `pure comptime fn -> Type`** | 普通函数项 `ItemKind::Fn`（带 `pure comptime` 修饰） | **0% 独立头部**：调用时直接求值展开为返回体 `Term`，无法产生用户 `Term::NormalForm` 头 | 普通 `ExprKind::Call` / `ComptimeFunctionInstance` | 求值期间为计算帧，返回后直接退化为结果 `Value::Type(Term)` | 完全无用户 `NormalForm` 痕迹（已在前端被彻底展开抹平） |
| **具名函数身份 vs 捕获闭包 vs `Code` 见证** | 函数路径引用 / 闭包表达式 / `quote` 表达式 | 仅无捕获具名函数有 `Term::FunctionValue`（另有常量工厂 `ClosureSnapshot`）；**普通捕获闭包与 `Code` 不可冻结入 `Term`** | `Function`、`FunctionInstance`、`Closure`（字节码内嵌原始 `body: Arc<Expr>`） | `Value::FunctionInstance`、`Value::Closure`、`Value::Code`（今晨 `scoped_restore.rs` 支持无环跨望远镜恢复） | `iir::Package::callable_identities` 线性表（`validate` 按引用点做 $O(|C|)$ 线性扫描） |
| **依赖类型与位宽 `BitVec<n>`** | 泛型/编译期子句参数与类型应用 `BitVec<n>` | **43 变体全树深拷贝**（`TypeCore`/`TypeRef` 0 生产引用）；`Primitive::BitVec(usize)` 硬编码宿主常数，`Term::Runtime` 0 用户接入 | `ExprKind::BitVecType` 支持纯值期动态计算宽度，静态开放签名拒绝符号 `n` | `Value::BitVec`（含四态 `Unknown` 掩码）与 `Value::Type(Primitive::BitVec(w))` | 0% 运行时依赖类型保留、0% `EnvironmentPlan` 孔洞布局擦除 |
| **引用与存储单元** | 值引用 `self` / 局部变量 `var` / 运行时指针 `.ref`、`.*` | `Term::Pointer(Box<Term>)` | `AddressOf`、`ReadPointer`、`WritePointer`、`PointerField`（字节码全部拒绝，100% 退回树解释器） | `Value::ComptimeReference`、`Value::Storage` 与**违规残存的 `Value::Pointer`** | 原样保留 `nir` 指针节点交由 `program_verification` 与 LLVM 后端消费 |

从上表可以直接观察到：昨夜至今日清晨的 64 次提交主要消除了第一行（内置 `meta.List` 在 `VM Value` 与 `nir::Term` 之间的枚举变体分裂）以及第四行中的跨望远镜无环返回值传输阻断，而其余各行的多轨并存、用户定义 `NormalForm` 空白、两层类型核心零接线以及 `IIR` 包裹前端 `nir` 的结构形态均未发生改变。

#### 二、将宿主 Rust 内存裸指针地址强转为 `usize` 充当映射表键的全仓分布核查

在具备持久化缓存、跨线程查询引擎（如今日刚加锁同步的 `compiler/query`）以及确定性序列化需求的现代编译器架构中，AST/IR 节点的身份通常由稳定的显式索引（如 `ExprId` / `NodeId`）承载。对今日午间 `a4b51d13` 全仓源码搜索 `as *const .* as usize` 可确认，当前编译器仍在三个核心子系统中直接把**宿主机堆内存裸指针地址**当作 `BTreeMap` / `HashSet` 的逻辑键值使用：

1. **编译期解释器与分阶段字节码桥接层（共 11 处）**：
   - `compiler/comptime_interpretor/src/normal_inputs.rs:84, 95, 115`；
   - `compiler/comptime_interpretor/src/lib.rs:3766, 3780, 3802, 3833, 3891, 3918, 3944`；
   - `compiler/comptime_interpretor/src/staged_bytecode.rs:155`（`keys.insert(shape.slot, input as *const A as usize)`）；
   - 这些位置要求分阶段预求值时的 `&NormalFormArgument` 借用地址与后续正式消费时的内存地址严格指向宿主机同一块未移动堆分配——一旦中间发生任何 AST 克隆（例如今日 `scoped_restore.rs` 对闭包体 `Expr` 的克隆重写，或候选包克隆），裸指针键值即刻失效失配。
2. **程序验证与内存/移动效应分析层（逾 35 处）**：
   - 广泛分布于 `compiler/program_verification/src/memory.rs`（第 `2323, 3003, 3008, 3168, 3565, 6228..7208, 9404` 行等）、`memory/effects.rs`（第 `475, 498, 939, 1181, 1215, 1238, 1928` 行）、`moves/effects.rs:2100`、`flow.rs:5378` 与 `optimization.rs:99`；
3. **宿主 LLVM 代码生成层（4 处）**：
   - 分布于 `compiler/luna/src/host/llvm.rs:1844` 与 `compiler/luna/src/host/llvm/closures.rs:189, 300, 311`。

这一全仓裸指针寻址现状客观上表明：从 `nir::program::Expr` 到 `iir` 再到验证与后端，表达式树至今没有建立稳定的无指针节点 ID 索引体系，这也是字节码指令直接包裹 `Arc<Expr>` 以及跨会话持久化缓存难以直接落地的底层数据表示原因之一。


---

### 7.4 `2026-10-31` 午报四时点（`10-29` -> `10-30 午` -> `10-30 晚` -> `10-31 午`）综合评估结论

纵览自 `2026-10-29` 初次全仓普查、`2026-10-30` 午间（`4119faeb`）与晚间（`eda1efb5` / `62ebf424`）两次复核，直至今日 `2026-10-31 11:37` 午间最新基线 `a4b51d13`（横跨 **30 个 Rust Crate 共 `719,727` 行代码**与 **6 个内置包 39 个 `.fl` 文件共 `4,120` 行代码**）的连续演进轨迹，可以对当前编译器与内置库的真实实现状态做出如下六点纯客观定性结论：

#### 一、昨夜至今日午间（64 次新提交）的真实结构进展：消除了冻结层 `Term::TypeListValue` 的载体分裂，并打通了跨作用域无环闭包/`Code` 返回恢复

对比昨夜晚间报告，过去十小时内的开发在三个具体技术点上完成了可验证的收敛：
1. **内置列表在 VM 运行时与 `nir::Term` 冻结层的枚举载体终于合流**：继昨夜从 VM 删除 `Value::TypeList` 之后，今晨提交 `9b98426c` 与 `48b0fae0` 正式从核心 IR 中删除了 `nir::Term::TypeListValue` 与 `nir::ExprKind::TypeListValue`（`Term` 降至 **43 变体**，`ExprKind` 降至 **102 变体**）。所有经准入的 `meta.List<T>`（不论 `T` 是否为 `Type`）现统一通过 `nir::comptime_values::freeze_admitted_list` 编码为携带完整声明域 `NormalForm(List, [T])` 的 `Term::NominalValue`，并在名义观察、`impl` 集合参数匹配以及 `IIR` 常量折叠中共享同一套载荷读取接口，终结了昨夜“VM 内刚合并、一冻结立刻重新劈成两套变体且非 `Type` 列表沦为黑盒”的断层。
2. **依赖签名函数的返回结果恢复覆盖到了无环捕获闭包、共享存储与 CMTT 代码见证**：`compiler/comptime_interpretor/src/scoped_restore.rs`（`594` 行，`3cbdf0ec`、`3d0b39f6`）消除了昨夜 `required/restore.rs` 对 `Value::Closure`、`Value::Storage` 与 `Value::Code` 的一刀切拦截，在保持生产方存储隔离的前提下保留了有向无环捕获图的内部共享拓扑，同时 CMTT 上下文函数签名补齐了编译期依赖输入帧与分阶段 `Type` 生成器参数绑定（`20940b41`..`ca243e92`）。
3. **内置包实用容器接口与 `query` 底座基础设施有所扩充**：昨夜落地的 `pure comptime trait` 使 `?T` 与 `!E T` 的双阶段同名方法在默认 prelude 下实现了无歧义调用；今晨 `iterator.fl` 与 `meta/data/list.fl` 补齐了带 `!E` 错误传播的可失败遍历、映射折叠与无初值归约，`EnumBuilder` 支持从 `Object` 构建具名记录变体载荷，`compiler/query` 底座内部则补齐了单引擎重入锁同步与单实例 `update_input` 依赖失效。

#### 二、编译期虚拟机（Comptime VM）的根本架构差距：双执行载体并存、物化 `IIR` 路径 100% 旁路字节码、跨查询零缓存复用与 $\Theta(N^2)$ 追加计费未发生质变

对照“真正通用、自包含、建立在 `IIR` 之上的单一编译期虚拟机”这一设计目标，编译期执行引擎的底层骨架与昨夜相比没有任何结构性变化：
1. **双轨规模继续增长且物化主路径 100% 禁用字节码**：AST 树遍历解释器增至 **45,986 行**；字节码编译器完全绕过 `IIR` 直编 `nir::Expr`（覆盖 **87 / 102** 种现存 `ExprKind`），且 `bytecode.rs:628-634` 的 `self.graph.is_none()` 门控原封未动——凡进入物化 `IIR` 图（`self.graph.is_some()`）、活跃代数效应环境或清理调度的编译期调用，**字节码启用率依然严格为 0%**；另有 6 类指令直接内嵌 `Arc<Expr>` / `Arc<Pattern>`，15 种 `ExprKind` 与 `PatternKind::CodeEvidence` 整函数退回树解释器。
2. **无跨查询持久化 VM 世界、无跨 Elaboration 协程挂起帧**：`luna/src/memoization.rs:575, 623` 与 `invocation.rs:187-188` 每次查询依然从零构建并在返回时销毁整座 `Interpreter`（`memoization.rs` 单次受检调用仍连续构造两套 `Interpreter`），跨查询字节码缓存与声明证据索引复用率保持 **0%**；`comptime_executor::Cache` 持续 0 改动；VM 遇到未决外部类型推断元变量时依然无法挂起栈帧等待唤醒。
3. **循环追加的 $\Theta(N^2)$ 复杂度与内部指针残留仍在**：今晨 `14a4e17e` 仅在字节码冻结后缀追加时复用了底层 `Vec` 缓冲，而 `list_append.rs:78-97`（`charge_appended_list`）在每次单元素或后缀追加后依然遍历**整个合并后列表**计算长度与 `scoped_copy_work_with_evidence` 并全额扣除步数（提交说明亦明示未实现线性时间），导致 `List.sort_by`、`dedup_by`、`try_map` 与 `FieldDescription.from_object` 全部维持 $\Theta(N^2)$ 步数与扫描复杂度；同时 `Value::Pointer` 与 `with_budgeted_pointer_copy_permission` 预算逃生门仍在解释器核心中存活。

#### 三、`NormalForm`、`Tuple` 与列表的通用性差距：特权角色硬编码与用户定义 `NormalForm` 的 0% 空白完全未破除

尽管冻结列表合流到了 `Term::NominalValue`，但这套集合与类型级计算机制依然**只对编译器硬编码的内置符号生效，尚未成为语言级通用机制**：
1. **`BuiltinCallable::{List, Tuple}` 与 `Role::{Opaque, Tuple, TypeList}` 特权注册表完全保留**：所有列表冻结、观察与元组收集器布局还原均以编译器内部角色标记为前提，普通库定义或用户定义容器无法获得同等地位；`Tuple` 在 `nir::Term` 中仍维持 `NormalForm(Tuple)`、`Term::Tuple` 与 `Term::TupleValue` 三重表示。
2. **用户源码 `pure comptime fn -> Type` 依然 0% 保留 `NormalForm` 头**：用户在 Flurry 源文件中编写的任何返回 `Type` 的纯编译期函数在类型位置调用时仍被直接求值展开，无法形成不展开头部的 `Term::NormalForm` 类型身份。
3. **`NormalForm` 参数白名单、第二微型 AST 与裸指针键未变**：`normal_forms.rs:279-315` 与 `335-353` 依然封锁一切用户自定义 `NormalForm` 类型、一切带捕获的闭包/`Code` 以及开放依赖签名 `<Es: meta.List<Type>, x: Tuple<.Es = Es>>`；平行于 `nir::Expr` 的 `NormalFormArgument` 微型 AST、13 处 `H::List` 硬编码以及解释器内 11 处（全仓逾 50 处）`as *const _ as usize` 宿主内存裸指针映射键悉数保留。

#### 四、两层类型核心表示、运行时依赖类型、`BitVec<n>` 与 PTC 求解器差距：核心设计蓝图仍处于 0% 生产接线状态

- `compiler/nir/src/types.rs:1566-1695` 中早已写好的 `TypeCore`、`TypeRef` 与 `TypeInterner` 在全仓生产代码中依然保持 **0 引用**，`EnvironmentPlan` 全仓 **0 出现**，整个编译器继续在 43 变体裸树 `nir::Term` 上做全树深拷贝替换；
- 运行时依赖类型（`lift` 语法、语义、孔洞捕获与擦除降码）保持 **0% 实现**；
- 开放泛型函数签名中的符号位宽 `BitVec<n>` 仍因底层 `Primitive::BitVec(usize)` 硬编码宿主常数而在静态类型检查期被直接拒绝；
- `compiler/ptc` 除 134 行闭合元组见证辅助校验（`7beeec5e`）外无架构演进，依然只有 4 类残缺原子与朴素不动点队列，距离规范要求的 19 类原子、布尔子句与增量 CDCL + 11 类理论求解器存在代际距离。

#### 五、增量编译主线、前端复杂度与元编程/宏系统现状：`query` 底座未接入主线单查询 `Db`，源语言扩展能力仍停留在极窄切片

- **增量编译名实分离**：尽管今晨 `compiler/query` 增加了单引擎锁同步与内存依赖失效，但 `compiler/middle/src/queries.rs:97-107` 全编译器依然**只有唯一 1 个无参整包查询 `hir_package`**，且每次编译均新建一次性 `Db`、无任何持久化指纹或跨轮复用；
- **前端与跨阶段多管线并存**：`compiler/elaboration` 单 Crate 达 **100,504 行**，并存 5 套求值/折叠器与 3 套独立的跨阶段值冻结/归一化/恢复管线；语义发布与函数模板入口仍靠克隆整包 `hir::Package`；
- **元编程、ABI 与宏缺口未变**：CMTT 开放上下文 `Type` 静态身份限制、函数模板共享体与带参 `derive fn` 的 `"not implemented"` 报错未变；源语言 `StructBuilder` / `EnumBuilder` 仍仅能生成无泛型的单态类型（无泛型、函数、Trait、`impl` 源语言 Builder）；反射仍仅 46 行 7 个函数；`^attrs.abi(.c)` 仍未接通类型检查与后端降码；构造宏与词法模板宏仍为 **0% 实现**。

#### 六、内置包生态（`library/`）与规范纪律遵循度：今日最新提交 `a4b51d13` 新添两处 `AGENTS.md` 明文违规，`std` 空壳与 `IIR` 包裹 `nir` 未变

在内置包开发纪律上，今日 `11:36` 刚合入的 `HEAD` 提交 `a4b51d13` 暴露出明显的规范偏离惯性：面对 `AGENTS.md` 第 3 节“方法直接定义在该类型的固有 `impl` 中，不为承载这些方法另造扩展 trait；可选类型与错误限定类型的方法是作者确认的例外”以及第 5 节“集中绑定层建立具名绑定，已有绑定应复用，不得在各使用处重复绑定”的两条硬性规则，`a4b51d13` 仍为内置 `str` 新造了 `TextBytes` 与 `ComptimeTextBytes` 两个承载扩展 Trait，并在 `library/meta/text_impl/bindings.fl` 写下全库第 3 份重复的 `.str_byte_length'builtin` / `.str_byte'builtin` 绑定（使全库散落/重复 `.symbol'builtin` 绑定反增至 **7 个业务文件、21 处**，且运行时受资源检查的 `str` 方法调用本身仍因缺少底层区域生命周期证据而失败）。与此同时，**32 项**强制使用 `_`（`TyPlaceholder`）的无类型内置操作绑定、`builtin` 与 `meta` 各 **386 行的双份镜像 `math` 文件**、仅 **10 行空重导出的 `std` 包**，以及后端 `iir::FunctionInstance` **直接原样包裹前端 102 变体 `nir::program::Function`** 等结构性偏离，在今日午间基线 `a4b51d13` 中均如实存留。

以上即为 `2026-10-31` 午间基线（`a4b51d13`）下 Flurry 编译器与内置包相对于 `docs/` 权威设计及 `AGENTS.md` 契约的完整客观评估。


---

### 7.5 审计完稿期间并发合入的 5 次字节码操作数重构提交（`a4b51d13..4c22288c`）最新现场补充核查

在本报告自 `11:37`（锚点 `a4b51d13`）启动静态取证至 `12:10` 完稿期间，`dev` 分支在 `comptime_compiler` 与 `comptime_interpretor` 子系统上又并发合入了 **5 次连续提交**（推进至实时最新 `HEAD` `4c22288c`），专门针对第二章 `2.2` 节所记录的“字节码指令内嵌未降级 `Arc<Expr>` / `Arc<Pattern>` 载荷”中的 3 类载体进行了剥离。为确保午报与当前仓库最新 `HEAD` 零时差对齐，现将这 5 次提交的落地事实与仍未消除的字节码架构边界逐笔补充核查如下：

| 序号 | 提交哈希与时间 | 提交标题 | 已落地的代码与操作数剥离事实 | 提交自身 `Limitations` 及现存架构边界 |
|---:|---|---|---|---|
| 65 | `e727195d`<br>`11:48` | `refactor(comptime): execute pattern leaves without tree matching` | 新增 `comptime_compiler/src/leaf_patterns.rs` 与 `comptime_interpretor/src/bytecode_patterns.rs`，将原本包裹 `Arc<nir::program::Pattern>` 的叶子模式匹配指令替换为有界叶子描述符，直接在字节码引擎内执行字面量/空值叶比较，不再回调 `matching.rs` 树匹配。 | `PatternKind::CodeEvidence`（`patterns.rs`）与超深度预算嵌套模式依然无法编译为字节码，整函数退回树解释器 `self.eval`。 |
| 66 | `d2babed9`<br>`11:53` | `refactor(comptime): load typed constants without expression carriers` | 新增 `comptime_compiler/src/constants.rs`，将 `Op::Constant` 中原本持有的 `Arc<Expr>` 替换为仅含操作数的类型化常量描述符（覆盖标量字面量、已冻结值、`Type` 与直接函数身份）。 | 仍无跨函数共享的模块级去重常量池表（描述符按指令内联持有）。 |
| 67 | `0d336cc7`<br>`11:56` | `refactor(comptime): form function instances from checked operands` | 新增 `comptime_compiler/src/instances.rs` 与 `comptime_interpretor/src/function_instances.rs`，将静态泛型函数引用与动态计算子句实例从表达式载体改为有界实例描述符指令。 | 被调目标函数体若含未覆盖表达式或处于非纯编译期环境，调用分派时仍退回参考树解释器。 |
| 68 | `91d0c318`<br>`12:01` | `refactor(comptime): retain interface methods as bytecode operands` | 新增 `comptime_compiler/src/methods.rs` 与 `comptime_interpretor/src/trait_methods.rs`，将 `Op::BeginCall` 与接口方法值中持有的 `TraitMethod` `Arc<Expr>` 载体替换为有界接口身份描述符。 | 提交 `Limitations` 明示：清理调度与代数效应上下文的字节码禁用限制、其余表达式载体以及向 `IIR` 执行层的迁移均未完成。 |
| 69 | `4c22288c`<br>`12:09` | `perf(comptime): reuse specialized default code across calls` | 新增 `comptime_interpretor/src/default_code.rs`（`333` 行），在单次 `Interpreter` 内部按模板身份、声明绑定器与实参 `Term` 缓存特化后的缺省参数已编译字节码，省去同一会话内重复特化编译。 | 提交 `Limitations` 明示：**缺省参数模板在特化前依然使用 `Arc<Expr>` 表达式载体**；且该缓存同样挂在短命 `Interpreter` 实例上，跨 `memoization.rs` / `invocation.rs` 独立查询时随 `Interpreter` 销毁而清零。 |

将上述 5 次实时提交并入全局视图后，第二章关于字节码虚拟机的核心核查结论呈现以下精确更新：
1. **第二章 `2.2` 节列出的 6 类内嵌 AST 载荷由 6 类缩减为 3 类**：`Op::MatchPattern`（叶子模式）、`Op::Constant` 与 `Op::BeginCall`（`TraitMethod` 方法表达式）三处已剥离 `Arc<Pattern>` / `Arc<Expr>` 改为专用有界描述符；但**其余 3 类内嵌原始 `Arc<nir::Expr>` 载体——（1）`Op::TypeInputPlan { expression: Arc<Expr>, .. }`（分阶段 NF 类型、一切动态 `NominalType` 与 `CheckTypeAlias`）、（2）`Op::DefaultArgument` 特化前的缺省模板 `Arc<Expr>`、以及（3）`closures::Constructor { body: Arc<Expr>, .. }` 未预编译的闭包函数体——在实时 `HEAD = 4c22288c` 中依然完整保留**。
2. **字节码虚拟机的四大根干结构偏离丝毫未变**：这 5 笔提交自身的 `Limitations` 说明逐条印证了本报告第二章的核心诊断——（1）字节码依然完全绕过 `IIR` 直编前端 `nir::Expr`（`"does not complete IIR VM migration"`）；（2）`bytecode.rs` 的 `self.graph.is_none() && self.cleanup_schedule.is_none() && self.effect_state.environment.is_empty()` 门控原封未动，**物化 `IIR` 主路径字节码启用率仍为 0%**；（3）驱动层每次独立编译期查询依然从零新建并销毁整个 `Interpreter` 世界，包括 `4c22288c` 刚加入的 `default_code` 缓存在跨查询间依然 0% 留存；（4）4.6 万行 AST 树遍历参考解释器依然作为主干与必选兜底引擎并存运行。