# 代码风格与高性能工程指南

本指南总结编写惯用、清晰、零开销且可维护的 Flurry 代码的工程约定与实战模式。所有范式均源自 Flurry 最终语言设计、`library/std`、`packages/simd` 以及 `packages/json_kit` 的实战提炼，涵盖语言惯用法、系统级性能优化以及 API 与模块组织。

语法产生式、词法规则与运算符空白约定见 [语法风格](../grammar/index.md) 与 [syntax](../grammar/syntax)。

---

## 阅读路线

| 文档 | 内容 |
|------|------|
| [惯用代码风格](idiomatic-code.md) | 错误处理（`! { ... }` / `.use(handler)`）、守卫返回与消除深层嵌套、`?T`/`!E T` 工具方法、`do { ... }` 与 `{}`、直接点调用（去冗余 `.as(Trait)`） |
| [高性能与 SOTA 优化模式](performance-patterns.md) | 寄存器提升原始游标、编译期 SWAR `u64` 帧打包与 LUT、一次性前置预留、推测式 SIMD/SWAR 快慢路径隔离、无分支分派与零 `libc` 纪律、运行时依赖 Allocator 与 `DecideAllocErr` |
| [API 设计与模块组织](api-and-modules.md) | 必传位置类型参数 vs 子句参数、正交概念分离（如 Struct SoA vs Tuple SoA）、固有方法与两相策略、文件拆分、`impl use` 挂载与分层边界 |

---

## 核心工程准则速览

1. **原语优先，拒绝外源惯性**：统一使用 `?T` / `!E T` / `![E1, E2] T`、`null`、`x?`、`x!` 与 `error E.Variant`，不定义或引入 `Option`/`Result`；路径一律使用点分隔（`a.b.c`），不使用 `::`；不在六个内置包集中绑定层之外直接书写 `.symbol'builtin`。
2. **扁平控制流优先**：用守卫返回 `return expr while cond;`、早退检查、`! { ... }` / `.use(handler)` 和小函数拆分彻底消除深层 `if`/`match` 嵌套金字塔。
3. **显式、零开销的资源与分配契约**：分配型结构与接口统一采用运行时依赖 allocator 子句，并通过 `std.mem.{DecideAllocErr, is_default_allocator, deliver_alloc}` 在默认全局分配器路径下实现零 `AllocErr` 与零本体存储开销；借用视图必须标注精确可达性 `&...`。
4. **把已知工作推向编译期，把热循环留在寄存器中**：在性能关键路径上，优先用 `pure comptime fn` 烘焙常量字与字节预算，用紧凑原始游标 + SWAR/SIMD 快路径处理常见输入，并将扩容、转义与罕见错误隔离到独立慢路径函数。
5. **概念正交则接口分离**：不为了表面“统一”把正交概念塞进同一个抽象；让每个接口、每个模块只承担清晰、单一的语义职责。

---

## 相关正式规范

- [语法风格](../grammar/index.md) — 后缀表达式、前缀类型、空白规则与命名规范
- [错误与 catch](../algebraic-effect-and-delimited-continuation/error-handling.md) — 错误行、消除块与 `HandleError` 能力
- [包归属与实现一致性](../traits/coherence.md) — 孤儿规则、`newtype` 视角与 `impl use` 显式挂载
- [代码组织](../code-organization/index.md) — 包结构、模块映射与可见性规则
- [Trait 两相](../comptime/the-comptime-phases-of-traits.md) — 单 trait 两相（`^attrs.comptime_phase`）与双轨 `pure comptime trait`
