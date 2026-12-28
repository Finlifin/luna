# Flurry 语言教程

**语言：** [English](../../../tutorial/README.md) · 简体中文

本教程是一份循序渐进、以实例驱动的 Flurry 编程指南，聚焦于 Flurry 源语言本身及其内置包与标准库（`builtin`、`meta`、`build`、`attrs`、`std`、`verification`）。

> **范围说明：** 工具链目前正在向自举编译器迁移，因此本教程有意省略了命令行参数、包清单与构建开关细节。正式语言规范与编译器内部架构请参阅 [Flurry 文档索引](../docs/README.md)。

## 如何使用本教程

- **初学者请从第 1 部分（L0）开始：** 第 01–07 章覆盖日常读写 Flurry 程序所需的全部基础，暂不引入高阶阶段化编译、代数效应或形式化验证语法。
- **按层递进：** 每一层都直接建立在前一层之上。第 2 部分（L1）讲解值语义、指针与内存视图；第 3 部分（L2）介绍泛型、trait、闭包与参数化分配器容器；第 4 部分（L3）涵盖编译期计算与全栈元编程；第 5 部分（L4）覆盖代数效应、结构化异步与形式化验证。
- **示例约定：**
  - 所有代码片段均采用真实 Flurry 语法以及真实的 `builtin` / `std` 接口。
  - 以 `-- 编译期错误：` 开头的注释展示编译器静态拒绝的写法，帮助你准确把握每条规则的边界。
  - 每章末尾均附有 `i18n/zh-CN/docs/` 中对应权威规范章节的链接。

## 快速导览：六个内置包

Flurry 将核心库划分为六个内置包：

| 包名 | 职责定位 | Prelude 是否自动导入 |
|---|---|---|
| `builtin` | 原始类型（`u32`、`bool`、`char`、`str`、`Array`、`Slice`、`Tuple`）、核心 trait 与 `math` | 是（`builtin.prelude.*`） |
| `meta` | 编译期反射、`meta.List<T>`、AST / 词元类型、宏接口 | 是（`meta.prelude.*`） |
| `build` | 当前构建实例元数据（`build.mode`、`build.target`） | 是（`build.prelude.*`） |
| `attrs` | 带类型的编译器属性（`^attrs.abi(...)`、`^attrs.packed.*`、`^attrs.layout.*`） | 是（`attrs.prelude.*`） |
| `verification` | 内存视图、内存效果与契约原语（`MemoryView`、`MemoryEffect`、`read`/`write`/`modify`、`separated`） | 是（`verification.prelude.*`） |
| `std` | 堆分配集合（`Vec`、`HashMap`）、`String`、`mem` 分配器、I/O、格式化、断言 | 否（需显式 `use std.prelude.*;`） |

## 五层心智模型学习路径

Flurry 按五层心智模型组织，既能让你迅速上手编写工程代码，又允许你在问题需要时按需启用更强的静态保证：

| 层级 | 对应章节 | 核心内容 |
|---|---|---|
| **L0 — 日常语法与数据建模** | 01–07 | 绑定与表达式、结构体/枚举/元组、后缀控制流、原生 `?T` 与 `!E T`、核心集合与文本、函数/方法与参数协议、模块与测试 |
| **L1 — 值语义与内存控制** | 08–14 | 仿射 `Once`/`Copy`/`Clone`/`Drop`、顺序别名指针与可达性、日常 `outcomes` 与内存视图、运行时纯度（`P0`–`P5`）、`BitVec<N>`、`unsafe`/`union`/C FFI、宿主 I/O |
| **L2 — 抽象与分配器范式** | 15–20 | `where` 泛型、trait 与 `derive`、偏特化与一致性、闭包与 `dyn Trait`、运行时依赖 `quote` 分配器、支持自定义分配器的容器 |
| **L3 — 全栈可编程能力** | 21–26 | `comptime` 分层与值引用 `self`、范式头与分支精化、`^attrs.*` 反射与自定义派生器、两相 trait 与 `case` 视图、CMTT 代码构造、前端宏 |
| **L4 — 效应、验证与多目标** | 27–32 | 代数效应与处理器、零开销 `direct_passing` 与 `inline effect`、定界延续与结构化异步、渐进式 `verified` 契约、流水线投影与 intrinsic、工程模式索引 |

## 目录

### 第 1 部分 — L0：日常语法、数据建模与控制流

1. [01. 值、绑定与表达式规则](01-values-bindings-and-expressions.md) — `let`、`var`、`const`、注释、分号省略、空格分隔中缀运算符、`do { ... }` 与 `.as(T)`。
2. [02. 结构体、枚举、元组与类型别名](02-structs-enums-and-tuples.md) — 具名 `struct` 构造与求值顺序、`enum` 变体与变体组、`Tuple`、`typealias` 与 `newtype`。
3. [03. 控制流、后缀匹配与跳转守卫](03-control-flow-and-pattern-matching.md) — `if`、`when`、后缀 `match`、`for`/`while`、带标签循环、`return`/`break`/`continue ... while`、`if`/`while ... is ... do` 与 `let ... else`。
4. [04. 原生可选类型与错误结果](04-optionals-and-error-handling.md) — `?T` 的 `null`/`x?`/`pat?`，`!E T` 与 `![E1, E2] T` 的 `enum *Err`、`error`、`x!`、`! { ... }` 以及前置/后置 `catch`。
5. [05. 数组、切片、动态数组与文本](05-slices-arrays-vectors-and-strings.md) — `Array<T, N>`、`Slice<T>`、`Vec<T>`、`str` 与 `String`、结构化格式化（`println`、`eprintln`、`format`）及 `HashMap` 预览。
6. [06. 函数、方法与参数协议](06-functions-methods-and-parameters.md) — `fn`、固有 `impl`（`self`/`*self`）、接收者适配、可选参数 `.name = default`、扩展属性调用 `{ k: v }` 与变参。
7. [07. 模块组织、可见性与内置测试](07-modules-packages-and-tests.md) — 文件系统模块树、`use` 与 `pub use`、三级可见性、六大内置包及具名 `test` 块。

### 第 2 部分 — L1：值语义、指针、内存视图与位级控制

8. [08. 仿射值、Copy / Clone 与确定性清理](08-affine-values-copy-clone-and-drop.md) — `Once` 移动语义、`Copy`、`Clone` 与按逆序执行的确定性清理。
9. [09. 指针、顺序别名与可达性追踪](09-pointers-aliasing-and-reachability.md) — `*T`、`.ref`、`.*`、字段指针、顺序别名与 `&reach` 来源追踪。
10. [10. 内存视图与 outcomes 行为契约](10-memory-views-and-outcomes.md) — `MemoryView`、`spec fn` 视图与渐进式 `outcomes` 标注。
11. [11. 运行时纯度阶梯与 pure fn](11-runtime-purity-and-pure-functions.md) — `P0` 至 `P5` 纯度层级与确定性 `pure fn` 保证。
12. [12. 位向量 BitVec 与位级模式匹配](12-bitvec-and-bit-level-patterns.md) — `BitVec<N>`、`'bitvec` 视图、位切片/拼接与定宽位模式。
13. [13. unsafe 边界、union 与 C FFI](13-unsafe-boundaries-unions-and-c-ffi.md) — `unsafe` 块、`union`、`^attrs.abi(.c)` 与安全封装边界。
14. [14. 实战：文件 I/O、格式化与键值索引](14-working-with-host-io-and-files.md) — 文件读写、缓冲 I/O、结构化格式化与 `HashMap` 索引实战。

### 第 3 部分 — L2：泛型抽象、Trait、闭包与运行时依赖分配器

15. [15. 泛型与 where 子句](15-generics-and-where-clauses.md) — 通过 `where` 声明类型与值参数、约束条件以及定义期检查。
16. [16. Trait、实现与 derive](16-traits-impls-and-derivation.md) — 定义 trait、`assoc` 关联类型、超 trait `:-`、`impl` 与 `derive`。
17. [17. 偏特化、结构精度与一致性](17-specialization-and-coherence.md) — 偏特化排序、`final` 成员、负实现与孤儿规则。
18. [18. 闭包、高阶函数与动态接口 dyn](18-closures-higher-order-functions-and-dyn.md) — 捕获环境 `%c fn`、高阶接口与 `dyn Trait` 类型擦除。
19. [19. 运行时依赖类型与 Allocator 范式](19-runtime-dependent-types-and-allocators.md) — `quote` 分配器参数、`DefaultAllocator`、`DecideAllocErr` 与 `deliver_alloc`。
20. [20. 实战：编写支持自定义分配器的容器](20-building-an-allocator-aware-container.md) — 设计支持自定义分配器、内存视图与 `Drop` 的容器。

### 第 4 部分 — L3：全栈可编程能力：comptime、反射、CMTT 与宏

21. [21. 编译期计算与阶段分层](21-compile-time-computation-and-staging.md) — `comptime fn`、`const`、跨阶段拼接与值引用 `self`。
22. [22. 类型身份、范式头与分支精化](22-type-identity-normal-forms-and-refinement.md) — `pure comptime fn Name<...> -> Type`、不透明范式头与出现类型。
23. [23. 属性系统、结构反射与自定义 derive fn](23-attributes-reflection-and-custom-derivers.md) — `^attrs.*`、`Type.repr_of(T)` 与编写可插拔 `derive fn` 生成器。
24. [24. 两相 Trait、编译期协议与自定义视图](24-two-phase-traits-and-comptime-protocols.md) — `^attrs.comptime_phase`、`comptime impl` 与用户自定义 `case` 视图。
25. [25. 带上下文类型的阶段化代码构造（CMTT）](25-typed-code-construction-with-cmtt.md) — 上下文代码类型 `< Ψ |- R >`、引用 `'(...)` 与拼接 `~<...>`。
26. [26. 前端宏与全栈可编程选型指南](26-frontend-macros-and-metaprogramming-map.md) — `define`、`@define_macro1`、`@define_macro2` 以及各层元编程工具的选型准则。

### 第 5 部分 — L4：代数效应、结构化异步、渐进验证与多目标

27. [27. 代数效应与处理器](27-algebraic-effects-and-handlers.md) — `effect`、`op(...)#`、`expr# { ... }`、`resume` 与 `.use(handler)`。
28. [28. 零开销效应：Direct Passing 与 inline effect](28-zero-overhead-effects-direct-passing-and-inline.md) — `^attrs.effects.direct_passing`、`inline effect` 与静态处理器融合。
29. [29. 定界延续与协作式异步控制流](29-delimited-continuations-and-structured-async.md) — 多提示定界延续与协作式结构化并发。
30. [30. 渐进契约与 verified 形式化验证](30-progressive-contracts-and-verified-code.md) — `safe`、`unsafe` 与 `verified` 三层边界，以及 `requires`、`ensures`、`decreases` 和 `'old`。
31. [31. 异构流水线投影与硬件 Intrinsic](31-heterogeneous-pipeline-projection-and-intrinsics.md) — 多目标流水线投影与 `'intrinsic(...)` 操作。
32. [32. 工程模式总览与内置包速查索引](32-architecture-patterns-and-stdlib-index.md) — 端到端工程惯用法以及 `builtin` / `std` 速查索引。

---

**开始阅读：** [01. 值、绑定与表达式规则](01-values-bindings-and-expressions.md) · **正式规范：** [Flurry 文档索引](../docs/README.md)
