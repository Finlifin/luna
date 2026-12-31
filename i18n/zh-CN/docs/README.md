# Flurry 语言文档

**语言：** [English](../../../docs/README.md) · 简体中文

Flurry 是一门面向系统级编程的语言，在程序正确性、运行时性能、抽象表达力、工程开发体验与语义健全性之间寻求统一。本目录是 Flurry 的**正式语言规范与架构文档集**，从基础语言要素出发，围绕八个核心设计维度、编译器内部架构、程序合成代数以及惯用工程风格系统阐述 Flurry 的完整语义。

→ [语言愿景与核心原则](introduction.md)

---

## 阅读路线指南

不同目标的读者可以按以下路径高效切入本文档集：

| 读者角色 | 推荐阅读顺序 |
|----------|--------------|
| **首次接触 Flurry 的开发者** | [愿景与原则](introduction.md) → [语法风格](grammar/index.md) → [基本数据类型](basics/primitives.md) → [字面量](basics/literals.md) → [基本控制流](control-flow/basic.md) → [模式匹配](control-flow/pattern-matching/index.md) → [惯用代码风格](style/idiomatic-code.md) |
| **系统与底层库作者** | [资源管理总览](resource-management/index.md) → [函数与闭包](functions/index.md) → [Trait 与 implementation](traits/index.md) → [运算符与后缀协议](basics/operators.md) → [代数效应总览](algebraic-effect-and-delimited-continuation/index.md) → [API 设计与模块组织](style/api-and-modules.md) |
| **元编程与类型系统深入读者** | [编译时计算总览](comptime/index.md) → [类型系统总览](type/index.md) → [PTC](type/propositional-constraints/index.md) → [CMTT 总览](cmtt/index.md) → [属性系统](comptime/attribute.md) → [Pipeline projection 总览](pipeline-projection/index.md) |
| **编译器与验证内核开发者** | [编译流水线](compilation/phases.md) → [Elaboration 与上下文检查](compilation/elaboration.md) → [FCU 架构总览](compilation/fcu-architecture/00-overview-and-roadmap.md) → [IIR 与代码交付](compilation/iir-and-codegen.md) → [安全等级](program-verification/safety.md) |

### 文档权威层级说明

- **正式规范章节**（基础语言、八个核心维度、编译、程序合成、代码风格）：定义 Flurry 语言与官方工具链的目标契约与语义边界。
- **架构提案**（`proposal/`）：记录处于演进或阶段化落地中的重点机制规格（如符号修饰、调试符号、Agent CLI/MCP 与编译期证明内核）。
- **辅助参考材料**：`grammar/syntax` 为底层产生式草稿，各目录下的 `prompt.fl` 为设计备忘片段，[`OLD-2024/`](../../../docs/OLD-2024/SUMMARY.md) 为早期历史归档，均不替代现行正式规范。

---

## 基础语言

基础语言部分规定了 Flurry 程序的词法切分、字面量与算符协议、核心控制流、函数与闭包机制、Trait 接口体系以及包与模块的代码组织方式。

### 词法、字面量与数据基础

| 文档 | 内容 |
|------|------|
| [词法结构](basics/lexical.md) | 标识符、关键字与预留词、运算符空格敏感规则、注释、分号省略 |
| [运算符与后缀协议](basics/operators.md) | 7 类 separated op 后缀、优先级与结合性、移位/回绕/饱和/广播/拼接协议 |
| [字面量](basics/literals.md) | 整数、浮点、字符、字符串、布尔、符号；`LiteralInto` 后缀与 comptime 类型 |
| [单元 / null / undefined](basics/unit-null-undefined.md) | `()`、`null`、`_`、`undefined`（独立构造表达式，非字面量） |
| [基本数据类型](basics/primitives.md) | 整数、浮点、`bool`、`char`、`void`、指针、编译期宇宙与 splice 代理 |
| [符号](basics/symbols.md) | 入口重定向 → 字面量章「符号」 |
| [变量绑定](resource-management/bindings.md) | `let` / `var`、覆盖赋值、失败状态、静态存储与遮蔽 |

### 控制流与模式匹配

| 文档 | 内容 |
|------|------|
| [控制流](control-flow/index.md) | 总览：表达式分支、语句循环与模式匹配入口 |
| [基本控制流](control-flow/basic.md) | `if` / `when`、`for` / `while`、标签、`break` / `continue` / `return` 与 `while` 守卫 |
| [模式匹配](control-flow/pattern-matching/index.md) | 模式语法、`match` / `if is` / `while is` / `let-else`、穷尽性、所有权与视图协议 |
| [位向量模式](control-flow/pattern-matching/bitvec.md) | `BitVec` 分段匹配、base type 对齐、跨元素 DST 布局与守卫位区分析 |

### 函数、闭包与调用机制

| 文档 | 内容 |
|------|------|
| [函数与闭包](functions/index.md) | 调用、参数、阶段、捕获、高阶接口、`quote fn` 与 `template` 总览 |
| [调用与返回](functions/calls-and-returns.md) | 源码求值次序、方法解析、失败准备与结果交付 |
| [参数与默认值](functions/parameters.md) | 命名供应、元组与属性收集、默认表达式与默认纯度 |
| [参数 elaboration](functions/parameter-elaboration.md) | `implicit`、后置 `do`、tactic lambda 与协议边界 |
| [参数阶段与子句](functions/comptime_fn.md) | 子句依赖、comptime 收集、`quote` 输入与范式保留 |
| [函数契约与效果](functions/contracts-and-effects.md) | 前后条件、行为上界、错误／效应与验证边界 |
| [Lambda 与捕获](functions/lambdas.md) | 按值捕获、指针观察与最小独立捕获位置 |
| [闭包环境](functions/closure-environments.md) | 调用状态、逆序清理与逃逸规则 |
| [高阶接口](functions/higher-order-functions.md) | `%c fn`、环境传递与回调契约 |
| [Inline 与 quote fn](functions/inline-and-quote.md) | 确定性接入、上下文替换与实参单次求值 |
| [函数模板与测试模板](functions/templates.md) | 签名复用、正文接入、初始化和清理 |
| [子句模板（提案 0016）](proposal/0016-where-templates.md) | 复用子句参数、默认值和约束的讨论稿 |
| [函数级模式](functions/pattern-functions.md) | `case` 参数、多输入分派与 quoted arm |

### Trait 与多态接口

| 文档 | 内容 |
|------|------|
| [Trait 与 implementation](traits/index.md) | 接口、关联项、结构精度、包归属与动态交付 |
| [实现选择](traits/implementation-resolution.md) | 结构索引、未决候选与全局一致性 |
| [替换与依赖交付](type/substitution-inference.md) | 开放实现绑定、环境取得与传递 |
| [派生与策略](traits/derivation.md) | 具名 / default deriver 与产物检查 |
| [动态接口](traits/dynamic-interfaces.md) | 隐藏主体、`Self` 结果与依赖环境 |

### 代码组织与工程入口

| 文档 | 内容 |
|------|------|
| [代码组织](code-organization/index.md) | 包、umbrella、模块、名称解析与构建的完整阅读路线 |
| [源码与模块](code-organization/modules-and-sources.md) | 目录扫描、文件映射、`mod.fl` 与模块属性 |
| [路径与遮蔽](code-organization/scope-and-paths.md) | 统一命名空间、父静态容器、包根与顺序绑定 |
| [导入与再导出](code-organization/imports-and-reexports.md) | 通配导入、别名、来源身份、循环与歧义处理 |
| [可见性](code-organization/visibility.md) | 默认包内可见、`private`、`pub` 与公开入口 |
| [内置包](code-organization/builtin-packages.md) | 六个内置包、prelude 规则、属性与 `build` 上下文 |
| [配置与脚本](code-organization/configuration-and-scripts.md) | comptime 配置、`luna` 调度、宏准备与生成源码 |

---

## 八个核心维度

Flurry 的语言架构围绕以下八个相互支撑的核心维度展开。每个维度既有清晰的独立语义契约，又通过统一的类型系统、编译期求值器与资源检查层彼此衔接。

### 1. 编译时计算（Comptime）

编译时计算负责在编译阶段确定常量值、依赖类型与程序结构。Flurry 将编译期检查拆分为两个阶段：**normalization** 在定义端依据操作契约与命题约束校验泛型逻辑，避免将错误延迟到调用处；**instantiation** 在调用端代入具体实参与类型，继续推进求值、特化与分支裁切。

| 文档 | 内容 |
|------|------|
| [编译时计算总览](comptime/index.md) | 两级类型论心智模型与完整阅读路线 |
| [Normalization 与 instantiation](comptime/normalization-and-instantiation.md) | ordinary / loose 模式、PTC、`defer`、query 图与执行器 |
| [Comptime 函数、纯性与范式](comptime/purity-and-normal-form.md) | 编译时函数、子句参数、默认值、`pure` 与范式缓存 |
| [检查 comptime 函数的纯度（提案 0022）](proposal/0022-checked-comptime-purity.md) | 局部修改、受管理输入与缓存命中时的可观察行为 |
| [Comptime 块与 inline 控制流](comptime/inlining-comptime-code.md) | 分支检查、编译时选择、静态展开与 runtime 主体交互 |
| [跨阶段值传递](comptime/quoting-and-splicing.md) | Splice、同名 proxy、`quote` / `lift` 阶段边界 |
| [独立的 comptime trait](comptime/the-comptime-phases-of-traits.md) | 声明种类、执行阶段、独立的一致性检查、`Eq` / `Hash` 与 Splice |
| [静态形状的张量加法](comptime/static-shaped-tensors.md) | 静态形状广播与分阶段执行的端到端案例 |
| [属性系统](comptime/attribute.md) | 编译时元数据 Object、configuration 与属性读取 |
| [属性求值与消费（提案 0021）](proposal/0021-attribute-evaluation-and-consumption.md) | 本地反射、契约检查和编译阶段共享查询 |
| [编译流水线](compilation/phases.md) | 各阶段输入/输出与实现边界 |

### 2. 类型系统

Flurry 的类型系统将“类型作为编译期值”“命题类型约束（PTC）”“用户数据结构表示”“行多态错误与效应”以及“运行时依赖环境”清晰分层。从 [类型系统总览](type/index.md) 可进入完整阅读路线。

| 文档 | 内容 |
|------|------|
| [类型值与身份](type/type-identity.md) | 两层宇宙、声明身份、类型工厂与类型等价关系 |
| [模态类型（提案 0017）](proposal/0017-modal-types.md) | 错误、效应、闭包与可达性模态的演算规则 |
| [Type ID（不稳定）](type/type_id.md) | 跨会话 / 跨包 / 跨版本 128 位 Merkle ABI 身份与 `__flurry_stable_since` |
| [参数化与 Any](type/comptime-gradual-dependent-type.md) | 上下文检查、分支汇合与实例交付 |
| [PTC](type/propositional-constraints/index.md) | 19 类约束原子、11 个求解模块、组合规则与诊断 |
| [成员与适配](type/receiver-adaptation.md) | 投影来源、接收者自动适配与隐式转换边界 |
| [数据声明](data-structures/index.md) | `struct`、`enum`、`union`、`newtype` 与 `typealias` 总览 |
| [错误与效应行](type/rows.md) | 唯一标签、scoped labels、行统一与路由 |
| [Handler](type/handlers.md) | 错误处理、直接返回、deep 恢复与效应转发 |
| [依赖与环境](type/runtime-dependent-type.md) | `NodeIndex`、共享环境交付、闭包限定与依赖身份 |

### 3. 性能与零开销抽象

Flurry 依靠静态资源证据消除不必要的拷贝、运行时检查与间接分发成本，同时保证所有优化严格维持程序的可观察行为。从 [资源管理总览](resource-management/index.md) 可进入消耗、复制、可达性、自动清理与六层纯度的完整阅读路线。

| 文档 | 内容 |
|------|------|
| [Once / Clone / Copy](resource-management/once-clone-copy.md) | 默认仿射消耗、显式克隆、按位表示复制与所有权责任 |
| [移动与初始化](resource-management/moves-and-initialization.md) | 部分移出、重新初始化、自引用约束与结果交付 |
| [自动清理](resource-management/drop-elaboration.md) | 局部及聚合逆序清理、失败路径析构与 `Drop` 环境交付 |
| [临时值与丢弃](resource-management/temporaries.md) | 完整表达式边界、视图保活与通配模式清理 |
| [指针](resource-management/pointers.md) | 字段指针传播、顺序别名规则与访问资格 |
| [可达依赖](resource-management/reachability.md) | 目标身份、世代追踪、内容事实与逃逸边界 |
| [内存视图](resource-management/memory-views.md) | 字段视图、区间切分、快照与内存分离证据 |
| [内存效果](resource-management/memory-effects.md) | 六种内存效果、函数行为上界与出口状态摘要 |
| [契约与验证](resource-management/contracts-and-verification.md) | 默认摘要推导、受检 `assumes`、`safe` / `verified` 接口边界 |
| [运行时纯度](resource-management/runtime-purity.md) | 六层纯度保证（P0–P5）、责任边界与优化前提 |

### 4. 元编程

Flurry 的元编程体系按抽象层次清晰分工，避免单一机制承担过多职责：**模板宏**在词法层执行基于 token 的替换；**构造宏**解析 AST、PEG 或原始文本等结构化输入；**CMTT**（上下文模态类型论）在显式 runtime 上下文中类型安全地组合带洞表达式、模式与匹配臂；**属性系统**为声明附加可查询的编译期元数据。

| 文档 | 内容 |
|------|------|
| [CMTT 总览](cmtt/index.md) | 两阶段模型、rank-1 约束、三类代码对象与完整阅读路线 |
| [上下文与替换](cmtt/contexts-and-substitution.md) | 默认绑定、显式上下文映射、变量身份与 `unsafe` 能力前缀 |
| [模式与 quoted arm](cmtt/patterns-and-arms.md) | 模式成功上下文与匹配规则接合 |
| [Any 与代码见证](cmtt/any-and-code-evidence.md) | 通配描述、阶段约束与实际接入依据 |
| [组装有限程序](cmtt/program-construction.md) | 单洞代码组合与自动机生成端到端示例 |
| [模板宏](macro/template-macro.md) | 文件内捕获、token 替换与按组展开 |
| [构造宏](macro/construction-macro.md) | AST、PEG、token 流与原始文本输入（如 `@builtin.str.raw`） |
| [属性系统](comptime/attribute.md) | 属性 Object、用户 configuration 与编译期读取 |
| [官方属性键集中规范](comptime/official-attribute-keys.md) | `__flurry_*` 内部键命名、登记表与 `attrs` 包装规范 |

### 5. 代数效应

Flurry 通过代数效应将副作用操作声明、处理能力安装、单次/多提示限定 continuation 以及结构化异步并发统一为可组合的控制契约；同时为错误结果 `!E T` 保留紧凑的独立表示与传播 ABI，兼顾表达力与高频错误路径的底层效率。

| 文档 | 内容 |
|------|------|
| [代数效应总览](algebraic-effect-and-delimited-continuation/index.md) | 完整阅读路线、操作声明与结果边界 |
| [操作与处理](algebraic-effect-and-delimited-continuation/algebraic-effect.md) | 操作组定义、处理器嵌套、效应转发与结果契约 |
| [处理能力](algebraic-effect-and-delimited-continuation/handling-capability.md) | 能力 Trait、环境绑定与 `.use` 接入 |
| [错误与 catch](algebraic-effect-and-delimited-continuation/error-handling.md) | `catch` 前后处理、结果交付与重试控制 |
| [直接传值](algebraic-effect-and-delimited-continuation/direct-passing.md) | 安装时求值、隐式供应与作用域覆盖 |
| [限定 continuation](algebraic-effect-and-delimited-continuation/multi-prompt-delimited-continuation.md) | 单次恢复、尾恢复优化、逃逸约束与栈清理 |
| [异步效应](algebraic-effect-and-delimited-continuation/async-algebraic-effect.md) | Future 抽象、运行期调度与结构化取消退出 |
| [效应 ABI](algebraic-effect-and-delimited-continuation/effect-abi.md) | 效应路由、池化栈后端、中止与跨语言 FFI 边界 |

→ 并发与 STM 设计目录：[concurrency/](../../../docs/concurrency/)（含设计备忘 `prompt.fl`）

### 6. 安全等级（safe · `unsafe` · `verified`）

Flurry 提供三级共存的安全体系：日常代码处于默认的 `safe` 等级，底层控制显式隔离在 `unsafe` 边界内，关键算法与可信内核可借助 `verified` 等级引入机器可检验的形式化规约与证明。

| 文档 | 内容 |
|------|------|
| [安全等级](program-verification/safety.md) | `safe` / `unsafe` / `verified` 三个等级的语义、跨级调用规则与安全哲学 |
| [程序验证与结构化程序观测构想](program-verification/design-vision.md) | OSL + host IIR、渐进验证、运行时验证（RV）与结构化观测（SPO）构想 |
| [Flurry 的 Lean 语义与 OSL 验证设计](program-verification/lean-osl.md) | 有限语义建模、渐进验证路径与渐近成本证明 |
| [Proposal 0014 · Matching μ-Logic 编译期证明框架](proposal/0014-comptime-matching-mu-logic.md) | 已批准进入阶段 A：独立重放内核与参考证明检查器 |

### 7. 流水线映射（Pipeline Projection）

流水线映射允许源码中的核函数声明经由投影属性直接接入异构目标编译管线（如 GPU / 加速器后端）。先行类型接口、开放输入 intrinsic、目标约束检查以及宿主编译器产物交付分别承担清晰职责。

| 文档 | 内容 |
|------|------|
| [Pipeline projection 总览](pipeline-projection/index.md) | Kernel 声明、显式启动与完整阅读路线 |
| [投影声明与类型接口](pipeline-projection/declarations-and-interfaces.md) | 先行接口、参数关系、host 互操作与包配置 |
| [Intrinsic 与输出类型](pipeline-projection/intrinsics.md) | 开放输入、`expr'intrinsic(...)`、`.as(T)` 输出与拒绝例 |
| [目标检查与汇编封装](pipeline-projection/target-validation-and-assembly.md) | Helper 闭包、向量数据路径、目标约束与优化边界 |
| [宿主后端与产物交付](pipeline-projection/backends-and-artifacts.md) | IIR handle、宿主编译器接口、诊断回传与缓存恢复 |

关于跨阶段的通用输入、校验与实例化边界，另见 [编译流水线](compilation/phases.md)。

### 8. 模式匹配

模式匹配贯穿 Flurry 的值解构、控制流分支、位级协议解析与自定义视图协议：支持结构解构、定宽与跨元素位向量模式、`?` / `!` / `error` 对偶解包以及带纯度/稳定性分级的自定义 pattern view；组合范围由显式模式优先级表与分组括号严格确定。

→ 完整规范：[control-flow/pattern-matching/index.md](control-flow/pattern-matching/index.md)
→ 位向量专题：[control-flow/pattern-matching/bitvec.md](control-flow/pattern-matching/bitvec.md)

---

## 编译

本部分阐述官方编译器 `luna` 的内部架构与增量编译模型。Elaboration 与 comptime 求值深度交织，按需推进类型推导、约束求解与单态实例化；各中间产物保留下游验证、优化与代码生成所需的高级语义与依赖信息。

| 文档 | 内容 |
|------|------|
| [编译流水线](compilation/phases.md) | 阶段产物、elaboration 与 comptime 交织以及 IIR 边界 |
| [源码准备、解析与 HIR](compilation/syntax-and-hir.md) | `multi` 属性链、表达式／模式外层边界、`take view` 专用节点 |
| [Elaboration 与上下文检查](compilation/elaboration.md) | 兄弟参数信息传播、刚性参数与调用计划生成 |
| [局部依赖与暂停](compilation/local-dependencies.md) | Goal 调度、等待票据、唤醒、失败传播与取消 |
| [候选求解与提交](compilation/candidate-solving.md) | 完整索引、隔离试探事务、PTC 与执行边界 |
| [两阶段计算与冻结](compilation/staging-and-freezing.md) | Interpretation、invocation、残余保留与实例状态 |
| [运行时依赖类型的表示](compilation/runtime-dependent-types.md) | 带洞类型结构、substitution、类型 identity 与环境传递 |
| [增量查询与诊断](compilation/incremental-queries.md) | 查询粒度、失效传播、循环检测、结果与诊断恢复 |
| [增量加速与语言约束](compilation/incremental-architecture.md) | 推拉混合、五级漏斗、`glob import`、两级孤儿规则与宏边界 |
| [DOD 布局与并行化](compilation/dod-and-parallelism.md) | 64B 缓存行 SoA、`1+31` 句柄、同构 `mmap` 镜像与函数级并行 |
| [FCU 架构总览与实施路线](compilation/fcu-architecture/00-overview-and-roadmap.md) | 淘汰 `nir::Package`、`SemanticPool`、`Fcu`/`PerThread`/`UnitElab`、`BodyIr`、直连 Comptime VM 与 20x 加速规格 |
| [IIR 与代码交付](compilation/iir-and-codegen.md) | 高级操作表示、类型完成条件、降码转换与目标交付 |
| [符号修饰与反解（提案）](proposal/0009-symbol-mangling.md) | FL3 链接名编码、单态共享、跨包符号解析与 ABI 冲突 |
| [原生调试符号与源码定位（提案）](proposal/0010-debug-information.md) | 行表、内联来源、变量有效区间、共享入口与分离调试文件 |
| [Luna Agent CLI、语义查询与原生 MCP（提案）](proposal/0011-luna-agent-cli-and-mcp.md) | 结构化诊断、新版 `luna test` 输出、虚拟覆盖、语义查询/检视/求值/重构与 `luna mcp` |
| [用 Flurry 描述硬件与优化成本（提案 0018）](proposal/0018-hardware-database.md) | 纯 Flurry 硬件模型、目标能力、调优与测量证据 |
| [Flurry 工程配置与增量构建（提案 0019）](proposal/0019-project-configuration-and-incremental-builds.md) | 类型化清单、逐次构建挂载与缓存复验 |
| [移除双相 trait，独立声明 comptime trait（提案 0020）](proposal/0020-independent-comptime-traits.md) | 双向成员查找、builtin 协议身份与库迁移 |

---

## 程序合成

程序合成章节定义 Flurry 在位向量、模式自动机、静态形状张量以及流式组合子四个领域中的代数重写律与代价驱动合成边界。所有合成规则均以语义等价与资源守恒为前提，并在超出分析范围时提供保守的 `Unknown` 回退路径。

| 文档 | 内容 |
|------|------|
| [BitVec 代数与程序合成](program-synthesis/bitvec-algebra.md) | 定宽值、切片与回写、转换、基准降码与等价优化 |
| [匹配自动机与位向量合成](program-synthesis/matching-automata.md) | 从有序匹配推导首事件、有限窗口与块扫描，界定机械优化和后验搜索的边界 |
| [Tensor 代数与静态融合合成](program-synthesis/tensor-algebra.md) | 静态形状代数、张量 IR、已验证融合重写律（TF-R1..TF-R7）、收缩代价模型与 `Unknown` 回退 |
| [Combinator 代数与流融合合成](program-synthesis/combinator-algebra.md) | 推送式 `#emit_item` 与 CMTT 流融合、组合子重写律（CF-R1..CF-R6）、资源守恒与 `Unknown` 回退 |

---

## 代码风格与工程实践

本部分汇总编写地道、可维护且具备系统级高性能特征的 Flurry 代码规范，涵盖日常惯用法、底层无开销优化模式以及包与公共 API 的架构边界。

| 文档 | 内容 |
|------|------|
| [代码风格与高性能工程总览](style/index.md) | 核心工程准则与完整阅读路线 |
| [惯用代码风格](style/idiomatic-code.md) | `! { ... }` / `.use(handler)`、守卫返回与压平嵌套、`?T` / `!E T` 组合子、`do { ... }`、直接点调用 |
| [高性能与 SOTA 优化模式](style/performance-patterns.md) | 寄存器原始游标、编译期 SWAR 帧与 LUT、单次前置预留、推测式 SIMD/SWAR 快慢路径隔离、零 `libc` 与 `DecideAllocErr` |
| [API 设计与模块组织](style/api-and-modules.md) | 位置类型参数 vs 子句参数、正交概念分离（Struct vs Tuple SoA）、文件拆分、`impl use` 与三层生态边界 |

---

## 参考与历史资料

- [语法风格](grammar/index.md) — 后缀表达式、前缀类型、空白规则与命名规范
- [grammar/syntax](../../../docs/grammar/syntax) — 底层语法产生式定义草稿
- 各目录下的 `prompt.fl` — 设计备忘与示例片段（非正式规范）
- [docs/OLD-2024/](../../../docs/OLD-2024/SUMMARY.md) — 2024 年早期设计文档归档（供历史参考，部分内容已由现行规范取代）

---

## 跨章节核心概念速查索引

以下索引按高频语法记号与核心语义机制反查其权威规范入口，便于在阅读或实现编译器/标准库时快速定位跨维度交互边界：

| 记号 / 概念 | 所属核心维度 | 权威规范入口 |
|-------------|--------------|--------------|
| `?T`、`null`、`expr?`、`pat?` | 基础语言 / 类型系统 | [单元与 null](basics/unit-null-undefined.md)、[可选类型](type/qualified-types/optional-type.md)、[模式匹配](control-flow/pattern-matching/index.md) |
| `!E T`、`![E1, E2] T`、`error e`、`catch` | 类型系统 / 代数效应 | [错误类型](type/qualified-types/error-type.md)、[错误与效应行](type/rows.md)、[错误与 catch](algebraic-effect-and-delimited-continuation/error-handling.md) |
| `#Effects T`、`handles`、`resume`、`.use` | 代数效应 | [代数效应总览](algebraic-effect-and-delimited-continuation/index.md)、[直接传值](algebraic-effect-and-delimited-continuation/direct-passing.md)、[效应 ABI](algebraic-effect-and-delimited-continuation/effect-abi.md) |
| `+%`、`+\|`、`+.`、`++`、`<<`、`>>>` | 基础语言 | [词法结构](basics/lexical.md)、[运算符与后缀协议](basics/operators.md) |
| `LiteralInto`、`.id`、`'tag_name`、`@builtin.str.raw` | 基础语言 / 宏 | [字面量](basics/literals.md)、[语法协议](traits/protocols.md)、[构造宏](macro/construction-macro.md) |
| `^attrs.*` 与 `.id expr` | 编译时计算 / 元编程 | [属性系统](comptime/attribute.md)、[官方属性键集中规范](comptime/official-attribute-keys.md) |
| `expr ' id`（`'type`、`'bitvec`、`'intrinsic`） | 语法 / 流水线映射 | [语法风格](grammar/index.md)、[Intrinsic 与输出类型](pipeline-projection/intrinsics.md) |
| `0b` / `0o` / `0x` 分段模式与 `^attrs.layout.dst` | 模式匹配 / 程序合成 | [位向量模式](control-flow/pattern-matching/bitvec.md)、[BitVec 代数](program-synthesis/bitvec-algebra.md) |
| `ListPatternView`、`case`、`pattern_automata` | 模式匹配 / 编译 | [模式匹配](control-flow/pattern-matching/index.md)、[匹配自动机与位向量合成](program-synthesis/matching-automata.md) |
| `Once` / `Clone` / `Copy` / `Linear` / `Drop` | 资源管理 | [Once / Clone / Copy](resource-management/once-clone-copy.md)、[移动与初始化](resource-management/moves-and-initialization.md)、[自动清理](resource-management/drop-elaboration.md) |
| `*T`、`&reach T`、内存视图与六级纯度（P0–P5） | 资源管理 | [指针](resource-management/pointers.md)、[可达依赖](resource-management/reachability.md)、[内存视图](resource-management/memory-views.md)、[运行时纯度](resource-management/runtime-purity.md) |
| `U₁` / `U₀`、`quote` / `lift` / `splice` | 编译时计算 / 类型系统 | [跨阶段值传递](comptime/quoting-and-splicing.md)、[两级类型论](type/2-level-type.md)、[两阶段计算与冻结](compilation/staging-and-freezing.md) |
| `comptime trait` 与成员查找 | 编译时计算 / Trait | [独立的 comptime trait](comptime/the-comptime-phases-of-traits.md)、[Trait 与 implementation](traits/index.md) |
| 运行时依赖类型与 `Allocator` 范式 | 类型系统 / 标准库 | [运行时依赖类型](type/runtime-dependent-type.md)、[替换与依赖交付](type/substitution-inference.md)、[运行时依赖类型的表示](compilation/runtime-dependent-types.md) |
| `PTC`（命题类型约束）与 Occurrence Typing | 类型系统 | [PTC 总览](type/propositional-constraints/index.md)、[Occurrence Typing](type/propositional-constraints/occurrence-typing.md) |
| `< Γ \|- T >`、`< S -\| x: T >`、`unsafe < Ψ \|- R >` | 元编程（CMTT） | [CMTT 总览](cmtt/index.md)、[上下文与替换](cmtt/contexts-and-substitution.md)、[模式与 quoted arm](cmtt/patterns-and-arms.md) |
| `safe` / `unsafe` / `verified` / `Matching μ-Logic` | 安全与验证 | [安全等级](program-verification/safety.md)、[Lean 语义与 OSL](program-verification/lean-osl.md)、[Proposal 0014](proposal/0014-comptime-matching-mu-logic.md) |
| `FCU` / `SemanticPool` / `BodyIr` / `IIR` / `.flimg` | 编译架构 | [FCU 架构总览](compilation/fcu-architecture/00-overview-and-roadmap.md)、[DOD 布局与并行化](compilation/dod-and-parallelism.md)、[IIR 与代码交付](compilation/iir-and-codegen.md) |

---

## 八大核心维度之间的依赖关系

Flurry 的规范并非彼此孤立的专题集合，而是围绕编译流水线形成的分层依赖网络：

1. **基础语法与代码组织 → Elaboration 与 Comptime**：词法规则（separated op、分号省略）、统一命名空间与模块可见性决定了前端 HIR 形态；elaboration 与 comptime 求值交织运行，驱动 normalization 与 instantiation。
2. **类型系统（2LTT / PTC / Rows）→ Trait、函数与代数效应**：类型身份与命题求解器为 trait 实现选择、函数子句依赖、错误/效应行统一以及运行时依赖环境交付提供统一推理内核。
3. **资源管理（Once / Reachability / Purity）→ 模式匹配、闭包与代码生成**：仿射移动、可达性与六层纯度不仅是安全门禁，也直接决定了模式匹配能否启用单次观察缓存、闭包环境如何清理以及后端能否安全执行内联与消除拷贝。
4. **元编程（宏 / Comptime / CMTT）→ 程序合成与流水线映射**：模板宏与构造宏负责语法前处理，comptime 与 CMTT 在类型检查保护下组装零开销特化代码，程序合成与流水线映射在此基础上完成 BitVec/Tensor/Combinator 代数融合与异构目标交付。
5. **安全等级与验证 → 全栈可信边界**：`safe`、`unsafe` 与 `verified` 贯穿库接口、FFI、栈池契约与编译器 IR，使底层零开销实现与上层形式化保证在统一规范下闭环。

---

## 六个内置 Sysroot 包概览

Flurry 语言规范与六个内置 sysroot 包协同演进；除 `std` 外，其余五个包的 `prelude` 均默认导入到用户包中（完整规则见 [内置包](code-organization/builtin-packages.md)）：

| 内置包 | 默认导入 Prelude | 核心职责 |
|--------|------------------|----------|
| `builtin` | 是 | 基本类型集中绑定、`math` 泛型 intrinsic 包装、算符与迭代/模式核心协议（`Add`、`Ord`、`Iterator`、`ListPatternView`、`Once`/`Copy`/`Clone` 等）、`str` 与 `Symbol` |
| `meta` | 是 | 编译期集合与反射类型（`meta.List<T>` 等）、编译期算符与模式协议（`ComptimeAdd`、`ComptimeListPatternView` 等） |
| `build` | 是 | 基于 comptime 的工程配置、依赖图声明、脚本调度与生成源码入口 |
| `attrs` | 是 | 全部官方编译器属性的类型化包装（`^attrs.layout.*`、`^attrs.abi(...)`、`^attrs.purity.*`、`^attrs.effects.*` 等） |
| `verification` | 是 | 形式化规约原语、不变量、分离逻辑与证明内核接口边界 |
| `std` | 否（需显式 `use std.prelude.*;`） | 运行时依赖 allocator 范式的集合容器（`Box`、`Vec`、`String`、`Slice`、`HashMap`）、内存工具（`DecideAllocErr`、`deliver_alloc`）、I/O、格式化与运行期设施 |

---

## 文档维护与演进约定

- **规范优先原则**：本文档集以语言设计权威规范为准，不因某个编译器后端或局部通道尚未接通而篡改长期语言语义；存在阶段性实现边界时，在对应章节明确标注“当前实现范围”与“语言长期契约”的区别。
- **双语同步**：本中文目录（`i18n/zh-CN/docs/`）与英文主规范目录（`docs/`）保持逐章、逐节、逐规则的一一对应，每篇文档标题下方均提供直达对应语言版本的切换链接。
- **提案流转**：`proposal/` 目录记录经评审进入阶段化实施的新增机制规格；当提案落地并稳定后，其正式规范条目逐步归并至对应的核心维度章节中。

---

## 快速排查：常见入门问题直达

| 问题场景 | 直达章节 |
|----------|----------|
| 为什么 `a+b` 报错而 `a + b` 正常？为什么没有 `+%=`？ | [词法结构：运算符与空格敏感性](basics/lexical.md#运算符与空格敏感性)、[运算符与后缀协议](basics/operators.md) |
| 为什么没有 `Option` / `Result`、没有 `&&` / `\|\|` / `!`、没有 `::`？ | [语法风格](grammar/index.md)、[单元与 null](basics/unit-null-undefined.md) |
| `if` / `when` 缺 `else` 合法吗？为什么提前返回守卫写 `while` 不写 `if`？ | [基本控制流](control-flow/basic.md) |
| 为什么 `for` 循环不需要 `__next__`？泛型容器迭代需要哪些约束？ | [基本控制流：推送式 for 迭代](control-flow/basic.md#推送式-for-迭代与-iterator--intoiterator-协议) |
| `let ... else` 为什么要求 `else` 块发散？`as whole` 何时允许省略私有字段？ | [模式匹配](control-flow/pattern-matching/index.md) |
| 如何按精确比特边界拆解协议帧或 UTF-8 变长编码？ | [位向量模式](control-flow/pattern-matching/bitvec.md) |
| 如何选择默认全局分配器零 `AllocErr` 与自定义分配器？ | [运行时依赖类型](type/runtime-dependent-type.md)、[高性能与 SOTA 优化模式](style/performance-patterns.md) |
| 为什么自定义 `ListPatternView` 在 `match` 中仍要求 `_` 分支？ | [模式匹配：自定义视图纯度/稳定性分级](control-flow/pattern-matching/index.md#自定义视图纯度稳定性分级与-pattern_automata-的单次观察决策-dag-降码) |

---

## 仓库与工具链入口

- 仓库总览与当前构建/运行指南：[`README.zh-CN.md`](../../../README.zh-CN.md)（英文版：[`README.md`](../../../README.md)）
- 命令行驱动、测试与原生 MCP 协议规格：[Proposal 0011 · Luna Agent CLI、语义查询与原生 MCP](proposal/0011-luna-agent-cli-and-mcp.md)
- 代码格式化与工程风格规范：[代码风格与高性能工程总览](style/index.md)

---

## 按工程任务直达专题规范

下表按常见系统编程与编译器开发任务归类，将需要联合阅读的多篇规范组织为紧凑的工作包：

### 1. 设计一个零开销标准库容器（如 `Vec` / `HashMap`）

1. **数据结构与封装**：[struct](type/user-defined-types/structs.md)、[反射与布局](type/reflection-and-layout.md)、[newtype / typealias](type/user-defined-types/newtype-and-typealias.md)
2. **运行时依赖分配器**：[运行时依赖类型](type/runtime-dependent-type.md)、[替换与依赖交付](type/substitution-inference.md)、[参数阶段与子句](functions/comptime_fn.md)
3. **资源、移动与自动析构**：[Once / Clone / Copy](resource-management/once-clone-copy.md)、[移动与初始化](resource-management/moves-and-initialization.md)、[自动清理](resource-management/drop-elaboration.md)
4. **迭代与模式匹配集成**：[基本控制流：Iterator / IntoIterator](control-flow/basic.md#推送式-for-迭代与-iterator--intoiterator-协议)、[模式匹配：ListPatternView](control-flow/pattern-matching/index.md#listpatternview-的当前实现入口)
5. **公共 API 与高性能实践**：[API 设计与模块组织](style/api-and-modules.md)、[高性能与 SOTA 优化模式](style/performance-patterns.md)

### 2. 实现协议帧解析器、词法扫描器或指令解码器

1. **位级声明式匹配**：[位向量模式](control-flow/pattern-matching/bitvec.md)、[定宽枚举表示示例](type/user-defined-types/fixed-width-enum-example.md)
2. **位向量代数与自动机合成**：[BitVec 代数与程序合成](program-synthesis/bitvec-algebra.md)、[匹配自动机与位向量合成](program-synthesis/matching-automata.md)
3. **算术后缀与无歧义移位**：[运算符与后缀协议](basics/operators.md)
4. **结构化错误传播与守卫返回**：[错误与 catch](algebraic-effect-and-delimited-continuation/error-handling.md)、[惯用代码风格](style/idiomatic-code.md)

### 3. 编写编译期元程序、自定义派生或领域构造宏

1. **两级类型论与阶段边界**：[编译时计算总览](comptime/index.md)、[跨阶段值传递](comptime/quoting-and-splicing.md)、[独立的 comptime trait](comptime/the-comptime-phases-of-traits.md)
2. **前端宏与属性系统**：[模板宏](macro/template-macro.md)、[构造宏](macro/construction-macro.md)、[属性系统](comptime/attribute.md)、[官方属性键集中规范](comptime/official-attribute-keys.md)
3. **类型安全代码组装（CMTT）**：[CMTT 总览](cmtt/index.md)、[上下文与替换](cmtt/contexts-and-substitution.md)、[组装有限程序](cmtt/program-construction.md)
4. **自定义派生策略**：[派生与策略](traits/derivation.md)

### 4. 构建异步运行时、效应处理器或安全 FFI 封装

1. **代数效应与限定 continuation**：[操作与处理](algebraic-effect-and-delimited-continuation/algebraic-effect.md)、[处理能力](algebraic-effect-and-delimited-continuation/handling-capability.md)、[直接传值](algebraic-effect-and-delimited-continuation/direct-passing.md)、[限定 continuation](algebraic-effect-and-delimited-continuation/multi-prompt-delimited-continuation.md)
2. **异步与底层 ABI**：[异步效应](algebraic-effect-and-delimited-continuation/async-algebraic-effect.md)、[效应 ABI](algebraic-effect-and-delimited-continuation/effect-abi.md)
3. **安全等级与底层布局**：[安全等级](program-verification/safety.md)、[union](type/user-defined-types/unions.md)、[指针](resource-management/pointers.md)、[可达依赖](resource-management/reachability.md)

### 5. 参与 `luna` 编译器前端、增量引擎与后端开发

1. **前端与求解架构**：[源码准备、解析与 HIR](compilation/syntax-and-hir.md)、[Elaboration 与上下文检查](compilation/elaboration.md)、[局部依赖与暂停](compilation/local-dependencies.md)、[候选求解与提交](compilation/candidate-solving.md)
2. **增量、并发与数据导向布局**：[增量查询与诊断](compilation/incremental-queries.md)、[增量加速与语言约束](compilation/incremental-architecture.md)、[DOD 布局与并行化](compilation/dod-and-parallelism.md)
3. **FCU 新一代管线与后端**：[FCU 架构总览与实施路线](compilation/fcu-architecture/00-overview-and-roadmap.md)、[IIR 与代码交付](compilation/iir-and-codegen.md)、[符号修饰与反解（提案）](proposal/0009-symbol-mangling.md)、[原生调试符号与源码定位（提案）](proposal/0010-debug-information.md)

---

## 专题提案目录总览

除正文中已交叉引用的提案外，仓库 `proposal/` 目录包含以下演进规格（按编号索引，均位于同级中文规范目录中）：

| 编号 | 提案主题 | 状态 / 定位 |
|------|----------|-------------|
| [0001](proposal/0001-posterior-superoptimization-and-rule-packages.md) | 后验超优化与规则包 | 优化与程序合成演进规格 |
| [0002](proposal/0002-meta-runtime-invoke-and-layered-execution.md) | `meta` 运行时调用与分层执行 | 元编程执行边界规格 |
| [0003](proposal/0003-pipeline-projection-ir-and-plugin-architecture.md) | 流水线投影 IR 与插件架构 | 异构后端插件规格 |
| [0004](proposal/0004-zero-tls-effect-abi-and-osdc-unwinding.md) | 零 TLS 效应 ABI 与 OSDC 栈展开 | 代数效应与清理 ABI 规格 |
| [0005](proposal/0005-cooperative-async-control-chain-and-1m-concurrency.md) | 协作式异步控制链与百万并发 | 异步运行时架构规格 |
| [0006](proposal/0006-silver-interruptible-async-control-chains.md) | Silver 可中断异步控制链 | 异步抢占与取消规格 |
| [0007](proposal/0007-bitvec-and-matching-automata.md) | BitVec 与匹配自动机 | 位向量与模式自动机规格 |
| [0008](proposal/0008-simd-superoptimization.md) | SIMD 超优化 | 向量化合成规格 |
| [0009](proposal/0009-symbol-mangling.md) | FL3 符号修饰与反解 | 链接名与 ABI 规格 |
| [0010](proposal/0010-debug-information.md) | 原生调试符号与源码定位 | 调试信息生成规格 |
| [0011](proposal/0011-luna-agent-cli-and-mcp.md) | Luna Agent CLI、语义查询与原生 MCP | 工具链与交互接口规格 |
| [0012](proposal/0012-ho-dosl-nir-verification.md) | HO-DOSL 与 NIR 验证 | 形式化验证架构规格 |
| [0013](proposal/0013-pipeline-projection-and-native-compilation-stack.md) | 流水线投影与原生编译栈 | 原生编译管线规格 |
| [0014](proposal/0014-comptime-matching-mu-logic.md) | Matching μ-Logic 编译期证明框架 | 已批准进入阶段 A |
| [0015](proposal/0015-memory-and-concurrency-model.md) | Flurry 内存模型与并发模型 | 讨论稿 |
| [0016](proposal/0016-where-templates.md) | 用 `template where` 复用签名子句 | 讨论稿 |
| [0017](proposal/0017-modal-types.md) | Flurry 的模态类型演算 | 讨论稿 |
| [0018](proposal/0018-hardware-database.md) | 用 Flurry 描述硬件与优化成本 | 讨论稿 |
| [0019](proposal/0019-project-configuration-and-incremental-builds.md) | Flurry 工程配置与增量构建 | 讨论稿 |
| [0020](proposal/0020-independent-comptime-traits.md) | 移除双相 trait，独立声明 comptime trait | 讨论稿 |
| [0021](proposal/0021-attribute-evaluation-and-consumption.md) | 属性只求值一次，编译阶段共享检查结果 | 讨论稿 |
| [0022](proposal/0022-checked-comptime-purity.md) | 检查 comptime 函数的纯度 | 讨论稿 |

### 实验特性区

| 提案 | 主题 | 状态 |
|---|---|---|
| [0023](proposal/0023-bounded-cubic-inference-and-runtime-refinements.md) | 有限三次多项式自动推理与运行时精化类型 | 待作者审批 · 仅设计 · 未启用 |

---

## FCU 编译器架构分卷索引

新一代函数编译单元（FCU）架构规格由五篇连贯文档组成，均位于 `compilation/fcu-architecture/` 目录下：

| 分卷 | 文档 | 核心内容 |
|------|------|----------|
| 00 | [总览与实施路线](compilation/fcu-architecture/00-overview-and-roadmap.md) | 架构目标、阶段迁移路线与 20x 吞吐规格 |
| 01 | [SemanticPool 设计](compilation/fcu-architecture/01-semantic-pool.md) | 紧凑语义池布局、去重驻留与只读跨线程共享 |
| 02 | [FCU 与并发调度](compilation/fcu-architecture/02-fcu-and-concurrency.md) | 函数级并发编译单元、`PerThread` / `UnitElab` 与无锁同步 |
| 03 | [BodyIr 与 Comptime 直连](compilation/fcu-architecture/03-body-ir-and-comptime.md) | 紧凑 `BodyIr` 表示、直连 Comptime VM 与 `.flimg` 缓存 |
| 04 | [下游无 Package 管线](compilation/fcu-architecture/04-downstream-no-package.md) | 淘汰 `nir::Package`、直达 `fcu_iir` 与原生后端交付 |

---

## 专题深潜入口

- **类型系统的限定类型族**：[可选类型](type/qualified-types/optional-type.md)、[错误类型](type/qualified-types/error-type.md)、[效应类型](type/qualified-types/effect-type.md)、[闭包类型](type/qualified-types/closure-type.md)
- **PTC 求解器内核**：[约束原子](type/propositional-constraints/atoms.md)、[求解器协议](type/propositional-constraints/solver-protocol.md)、[理论求解模块](type/propositional-constraints/theory-solvers.md)、[Occurrence Typing](type/propositional-constraints/occurrence-typing.md)
- **CMTT 阶段化元编程细则**：[引用与阶段](cmtt/quotation-and-stages.md)、[Quote 函数与模板](cmtt/quote-functions-and-templates.md)
