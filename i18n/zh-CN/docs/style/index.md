# 代码风格与高性能工程指南

**语言：** [English](../../../../docs/style/index.md) · 简体中文

本指南总结编写惯用、清晰、零开销且可维护的 Flurry 代码的工程约定与实战模式。所有范式均源自 Flurry 最终语言设计以及 `library/std`、`packages/simd` 与 `packages/json_kit` 的工程实践，涵盖三个核心维度：日常语言惯用法、系统级性能优化以及 API 与模块组织架构。

词法单元、语法产生式、后缀表达式优先级与运算符空白约定详见 [语法风格](../grammar/index.md) 与正式文法文件 [syntax](../../../../docs/grammar/syntax)。

---

## 阅读路线

| 文档 | 核心主题 | 适用读者与场景 |
|---|---|---|
| [惯用代码风格](idiomatic-code.md) | 错误处理（`! { ... }` / `.use(handler)`）、守卫返回与压平控制流、`?T`/`!E T` 工具方法、`do { ... }` 与 `{}` 语义区分、直接点调用（消除冗余 `.as(Trait)`）、语法与命名卫生底线 | 所有 Flurry 开发者；日常业务、库实现与代码评审 |
| [高性能与 SOTA 系统级优化模式](performance-patterns.md) | 寄存器提升原始游标、编译期 SWAR `u64` 帧打包与 LUT、一次性前置预留与缓冲区复用、推测式 SIMD/SWAR 快慢路径隔离、无分支分派与零 `libc` 纪律、运行时依赖 Allocator 与 `DecideAllocErr` | 编写编解码器、解析器、容器、SIMD 内核与低延迟系统的开发者 |
| [API 设计与模块组织原则](api-and-modules.md) | 必传位置类型参数 vs 子句参数、正交概念分离（Struct SoA vs Tuple SoA、双轨 vs 单 trait 两相）、固有方法与 `newtype` 视角、模块拆分、`impl use` 挂载与分层生态边界（Tier 1 / 2 / 3） | 设计公开库接口、协议包（`ecosystem/*`）与大型工程架构的开发者 |

---

## 核心工程准则速览

在具体进入各章节细节之前，以下五条工程准则贯穿 Flurry 全栈开发实践，可作为代码设计与评审的首要清单：

### 1. 原语优先，拒绝外源惯性

- **原生可选与错误结果**：统一使用语言原生的 `?T`、`!E T`、`![E1, E2] T`、`null`、`x?`、`x!` 与 `error E.Variant`，不定义也不引入名为 `Option` 或 `Result` 的包装枚举。
- **点分路径与词法一致**：模块、类型与变体路径一律采用点分隔（`std.mem.DefaultAllocator`），不使用 `::`；布尔运算采用 `and`、`or`、`not`；注释采用 `--` 与 `{- ... -}`。
- **严守内置绑定边界**：绝不在六个内置包（`builtin`、`meta`、`build`、`attrs`、`std`、`verification`）的集中绑定层之外直接书写 `.symbol'builtin` 或 `'intrinsic`。

### 2. 扁平控制流优先

- 通过守卫返回 `return expr while cond;`、早退检查（early return）、错误消除块 `! { ... }`、可复用错误适配器 `.use(handler)!` 以及职责单一的小辅助函数，彻底消除深层 `if` / `else` / `match` 嵌套金字塔。
- 让函数主路径始终保持最小缩进（通常不超过 2–3 层），使正常执行流一眼可读。

### 3. 显式、零开销的资源与分配契约

- 所有需要堆分配的容器、编解码器与操作接口统一采用运行时依赖 allocator 子句（`.A: Type = DefaultAllocator` 与 `quote .allocator: lift *A = DefaultAllocator.default`），严禁在容器内部硬编码全局分配器。
- 统一复用 `std.mem.{DecideAllocErr, is_default_allocator, deliver_alloc}`，在默认全局分配器路径下自动消去 `AllocErr` 错误行并实现零本体存储开销，而在自定义或区域（arena）分配器路径下自动保留 `![AllocErr]` 供调用方恢复。
- 返回借用指针、切片或依赖视图时，必须显式标注精确可达性（如 `&self.buf.buffer()`），让编译器在静态阶段守护生命周期安全。

### 4. 把已知工作推向编译期，把热循环留在寄存器中

- 在性能敏感路径上，优先借助 `pure comptime fn` 在编译期完成常量结构帧打包、掩码生成、静态查找表（LUT）构造与最坏字节预算计算。
- 在运行时数据平面，用轻量非泛型原始游标承接热循环状态（将 `cur`/`end` 驻留于寄存器），以 SWAR/SIMD 快路径覆盖常见输入，同时将扩容、转义、乱序回退与错误处理隔离至冷慢路径函数。

### 5. 概念正交则接口分离

- 当两种抽象在寻址方式、类型变换规则或内存所有权形态上本质正交时（如 Struct SoA 与 Tuple SoA，或用户直调双轨 trait 与编译器内部单 trait 两相协议），各自提供清晰独立的一等接口，绝不为追求表面“大一统”而牺牲人体工学与类型推导质量。
- 每个模块、每个 `.fl` 文件与每个 `impl use` 挂载块都应承担清晰、单一的语义职责，兼顾人类可读性与编译器增量早停效果。

---

## 工程评审快速检查表

提交新模块或公开接口前，可按以下维度快速自检：

| 检查维度 | 自检问题 | 参考章节 |
|---|---|---|
| **语法与命名** | 错误类型是否以 `Err` 结尾且变体为 `PascalCase`？普通枚举变体是否为 `snake_case`？是否消除了冗余 `.as(Trait)`？ | [惯用代码风格](idiomatic-code.md) |
| **控制流与错误处理** | 是否用 `return ... while ...;` 和 `! { ... }` 压平了深层分支？是否将重复错误转换抽为 `HandleError` 适配器？ | [惯用代码风格](idiomatic-code.md) |
| **分配与可达性** | 分配型接口是否遵循 `quote .allocator` + `DecideAllocErr`？借用返回值是否标注了精确 `&...` 视图？ | [高性能优化模式](performance-patterns.md) |
| **热冷路径分离** | 热循环是否避免了重复边界检查、反复长度回写与慢路径内联污染？是否提供了缓冲区复用接口 `*_into`？ | [高性能优化模式](performance-patterns.md) |
| **接口与模块边界** | 必传类型是否置于位置参数而非尖括号子句？大 `struct` 的大型实现是否通过 `impl use` 拆分？是否遵守 Tier 1/2/3 分层？ | [API 设计与模块组织](api-and-modules.md) |

---

## 相关正式规范

- [语法风格](../grammar/index.md) — 后缀表达式、前缀类型、空白规则与命名规范
- [错误与 catch](../algebraic-effect-and-delimited-continuation/error-handling.md) — 错误行、消除块与 `HandleError` 能力
- [包归属与实现一致性](../traits/coherence.md) — 孤儿规则、`newtype` 视角与 `impl use` 显式挂载
- [代码组织](../code-organization/index.md) — 包结构、模块映射与可见性规则
- [Trait 两相](../comptime/the-comptime-phases-of-traits.md) — 单 trait 两相（`^attrs.comptime_phase`）与双轨 `pure comptime trait`
- [安全等级](../program-verification/safety.md) — `safe` / `unsafe` / `verified` 边界与 `unsafe` 门禁规范
