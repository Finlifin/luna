# Flurry / Luna 代码库全面审计报告（2026-11-22）

> 审计人：hydrogen（基于当前 `dev` `aaac82d5`、7 个活跃 feature worktree、`compiler/` 源码统计、`library/` 源码统计及 `issues/index.md` 实证核对）

---

## 一、全局规模与仓库拓扑

### 1.1 代码体量统计
- **编译器本体（`compiler/`）**：共 **31 个 Rust crate**，源码 **`562,696` 行**，独立测试文件 **`504` 个**（其中 `compiler/luna/tests/` 占 **`249` 个**）。
  - 核心重型 crate 分布：
    - `elaboration`：`146,486` 行（296 文件）
    - `program_verification`：`88,529` 行（61 文件）
    - `comptime_interpretor`：`80,955` 行（192 文件）
    - `luna`（CLI / 缓存 / Host LLVM 后端）：`45,591` 行（66 文件）
    - `nir`：`41,953` 行（90 文件）
    - `type_resolution`：`19,664` 行（39 文件）
    - `ptc`：`14,278` 行（40 文件）
    - `iir` / `fmt` / `materialization` / `parse` / `bitvec_opt` / `pattern_automata` / `verification_core`：`7,400–12,650` 行不等。
- **六个内置包（`library/`）**：共 **`101` 个 `.fl` 文件**，总计 **`23,375` 行**（较 11-21 盘点时的 `12,343` 行接近翻倍）：
  - `std`：`9,190` 行（22 `.fl`）
  - `builtin`：`7,229` 行（27 `.fl`）
  - `meta`：`6,734` 行（36 `.fl`）
  - `build`：`121` 行（5 `.fl`）
  - `attrs`：`99` 行（10 `.fl`）
  - `verification`：`2` 行（1 `.fl`）

### 1.2 分支与 Worktree 收尾拓扑（待合入清单）
当前 `dev` 位于 `aaac82d5`，同时存在 **7 个独立 feature worktree**，绝大部分已完成阶段交付与定向验证，正等待合入 `dev`：

| Worktree / 分支 | 最新提交 | 交付内容 | 合入状态 |
|---|---|---|---|
| `feat/static-def`（`/home/fin/luna/tmp/static-def`） | `1abc8d5b` | 全局 `static id : T (= init)?` 全链路实现与原生/拒绝测试（3/3） | 已 rebase 至 `ef1eac47`，待合入 |
| `carbon/display-format-api`（`/tmp/carbon-display-wt`） | `21c8f076` | 两相 `Display`（`fmt` + `comptime_fmt`）、`std.fmt` `property` 语法、`tuple_indexed`、`str_from_char` | 已完成，待清理主工作区旧 Stage 2E-2b WIP 后合入 |
| `carbon/pattern-automata-lists`（`/tmp/carbon-pattern-automata-wt`） | `b7f0ea6a` | `StableListPatternView`、`Slice<T>`、`pattern_automata` 接入 `elaboration` 产出 `match_plans` | 已完成，待合入 |
| `carbon/case-def-and-tests`（`/tmp/carbon-case-def-wt`） | `2c5321a8` | `CaseDef` 前端 lowering/索引 + `TestDef`/`TestTemplate` 前端及 `luna test` 缺口闭环 | 已完成，待合入 |
| `astra/case-views`（`/tmp/luna-astra-case-views`） | `e189a9b7` | `CaseDef` elaboration/NIR 视图调用与解构（基于 `b017d18b`） | 已完成，待合入 |
| `neon/case-and-pattern-dag`（`/tmp/neon-case-and-pattern-dag-wt`） | `a7867f33` | `Pattern::Then` 拥有型无指针临时值验证与 `Boundary::PatternFailure` LLVM/IIR 清理 | 已完成，待合入 |
| `neon/packed-bit`（`/tmp/neon-packed-bit-wt`） | `e3cdf8e0` | `PackedMode::{None, Byte, Bit}`、`>256` 位警告、`attrs.packed.bit` 直降 `BitVec<W>` 与 `bitvec_opt` | 已完成，待合入 |

> 主工作区 `/home/fin/luna` 仍留有早期未提交的 Stage 2E-2b 格式化 WIP（10 个 `library/`/`tests/` 文件）与少量杂项改动，是当前阻碍 `carbon/display-format-api` 直接 `--ff-only` 合入的主因。

---

## 二、编译器各层级设计实现详细状况

### 2.1 词法、语法、AST、格式化与宏展开（成熟度：高）
- **`lex` / `parse` / `ast` / `fmt`**：
  - 完整覆盖 Flurry 语法（含 `property`、控制流、`case_def`、`test_def` / `test_template`、`static_def`、`^attr`、`.` 路径分隔、Lisp S-expression Display）。
  - `ast` 支持 `Ast::rebase` 与 `NodeKind::from_u32` 反序列化（服务 `.flpkg` 缓存）。
- **`macro_expander`**：
  - Phase 1–6 全部落地：模板宏、`TokenBuffer`（`{{ ... }}`）+ `ToTokens`、Mode 2 PEG 构造宏、Mode 3/4 跨包宿主宏会话（`MacroPackageSession` / `@define_macro1` / `@define_macro2`）、`@builtin.str.raw_aligned` 及 `ExpansionMap` span 溯源。
  - **待对齐**：宏元数据目前仍暂走 `^attrs.metadata({ flurry_macro_kind / ... })`，待统一切换至 `__flurry_macro_*` 保留键；`static_def` 在 `feat/static-def` 分支待合入。

### 2.2 名称解析、HIR 与索引（成熟度：高）
- **`resolve` / `hir` / `ast_lowering` / `anar`**：
  - 支持延迟查找、prelude 隐式注入（除 `std`）、词法可见性、`TestTemplatePort` 绑定与 LSP（`anar`）全套跳转/悬停/大纲索引。
  - `CaseDef` 与 `TestTemplate` 缺口已在 `carbon/case-def-and-tests` 分支补齐，合入后全前端语法无断层。

### 2.3 Elaboration、Comptime 与类型系统（成熟度：核心完备，局部边界收敛中）
- **`elaboration`（14.6 万行）+ `comptime_*`（8.9 万行）+ `ptc` + `type_resolution`**：
  - **已完成**：
    - 树解释器与字节码 VM 双引擎对齐，值引用 `self` 语义已全面取代旧 comptime 指针。
    - 渐进 `Type`、依赖子句（`clauses` / `where`）、runtime-dependent `allocator` 范式、`Struct/Enum/NewtypeBuilder` 定义发布、`target'attribute` 后缀视图、`expr'tuple_indexed`、以及普通调用/局部标注中动态 `Type` 实参的按需特化与作用域收紧（`05530e8e` .. `2cae19ee` .. `d5719250`）。
    - Occurrence Typing 主干完整落地（`if`/`when`/短路逻辑/早退 `Or` 汇合/`TypeValue` 模式与写失效/`flow` 整数区间）。
    - `pattern_automata` 接入 `elaboration::automata`（`carbon/pattern-automata-lists` 分支产出 `iir::Package::match_plans`）。
  - **未完细节**：
    - `elaboration` 源码中仍有 69 处 `TODO`/`not yet implemented` 标记；`IntLe`、`NotSized`/`PredicateCall`/`HasHeadShape` 等少数 PTC 原子尚未全面进入 `TypePredicate`。
    - 开放源码区域中部分“带执行副作用的高阶/间接调用结果型类型标注”与部分循环回边观察仍在收敛。

### 2.4 NIR / IIR / Materialization 与程序验证（成熟度：高）
- **`nir` / `iir` / `materialization` / `program_verification`（8.85 万行）**：
  - 所有权/移动/借用（`moves`）、生命周期与 LIFO/多出口 `Drop`（`drop`/`memory`）、机器整数溢出证明与区间流（`flow`）、P0–P5 纯度分级（`purity`）、以及 Tarjan SCC 函数行为认证（`behavior.rs` -> `BehaviorAttributes`）全部到位。
  - **最新增强**：`neon/case-and-pattern-dag` 分支补齐了 `Pattern::Then` 无指针不拒绝 `Drop` 临时值的 `Boundary::PatternFailure` 清理；`neon/packed-bit` 补齐了 `PackedMode::Bit` 的 POD/指针禁用与 >256 位非致命警告。
  - **边界限制**：`Pattern::Then` 拥有型临时值仍拒绝含指针载荷或可能运行时失败的析构器。

### 2.5 独立优化引擎与 Host LLVM 23 后端（成熟度：中高）
- **去 TLS 控制 ABI（`fa4cd077`）**：
  - `@flurry_failed` 与 `@flurry_effect_control` 两个 `thread_local` 全局变量已**彻底清除**，改由 SSA `ControlWord`（多值返回 `{ T, ptr }`）与 `TaskContext`（`task_context.ll`）传递，`^attrs.abi(.c)`（`__flurry_abi`）生成 C 边界 trampoline。
- **LLVM 23 行为属性认证（`6f4346dd`）**：
  - 发射 `memory(...)`、`willreturn`（严格与循环/P4 隔离）、`nounwind`、`speculatable`、`nosync`、`nofree` 及参数 `readonly`/`noalias`/`captures(none)`/`nonnull`，并消除纯直接调用的冗余失败检查（实测 `-O0` IR 缩减 31%–42%、失败检查减少 80%–99.6%）。
- **`bitvec_opt` 与 `enum` 优化**：
  - `bitvec_opt` 已正式接入 `host/llvm`（`34f27870`）；`enum` 最小单元位宽、连续空隙 niche 布局（`446fcf39`）与连续分组范围比较优化（`b1f2d69b`）已入 `dev`；`attrs.packed.bit` 直降 `BitVec<W>` 已在 `neon/packed-bit` 完成。
- **未接通部分**：
  1. **`pattern_automata` 后端降码**：`iir::Package.match_plans` 已由 Carbon 交付，但 `host/llvm` 尚未消费 `MatchPlans` 生成基于决策 DAG 的机器控制流（如列表/切片多元素匹配与跨元素 `enum` 解析）。
  2. **捕获式 continuation / `async` 调度器**：`host/llvm` 目前仅支持 `Direct` 与 `DirectPassing` 效应，尚未实现有栈捕获式 continuation（`stack pool` 切换）与 `async` 运行时调度器。
  3. **C ABI 聚合体分类**：跨 C 边界目前支持标量/指针，`native C aggregate classification`（SysV/AAPCS64 struct 按值传递）尚未实现。
  4. **超出 `u128` 的 `ArbitrarySizedInteger` 独立运行时原语**：当前定宽整数与 `BitVec` 覆盖 `u8..u128`/`usize`/`BitVec<N>`。

---

## 三、六个内置包现状盘点

1. **`builtin`（7,229 行）**：核心原语、资源 trait（`Once`/`Copy`/`Clone`/`Drop`）、迭代器、`math`（LLVM intrinsic 包装）、`Display`/`Debug`、`BitVec`、`Optional`/`ErrorResult` 协议已具备；**缺失**：`builtin/protocols/capabilities/`（仍为空）、非 `Copy` 的 `Clone` 容器/异构错误行通用实现、部分文本资源证明。
2. **`meta`（6,734 行）**：`List`、`Object`、`Integer`、反射（`attrs_of`/`layout`/枚举信息）、`StructBuilder`/`EnumBuilder`/`NewtypeBuilder` 已可用；**缺失**：AST/CMTT 反射与构造器、诊断发射、编译器管线控制、`fn`/`trait`/`impl` Builder。
3. **`std`（9,190 行）**：`mem`（`Allocator`、`DefaultAllocator`、`ArenaAllocator`）、`Box`、`Vec`、`String`、`Slice<T>`（待合入）、`io`/`fs`（Linux x86_64 `File`、`Writer`）、`fmt`（`property` 格式串待合入）已接通；**缺失**：`Reader` 缓冲、完整 `Map`/`Set`、进程/线程/同步原语、async 运行时、非 Linux x86_64 平台适配。
4. **`attrs`（99 行）**：已提供 `abi`、`metadata`、`comptime_phase`、`packed.{byte,bit}`、`direct_passing`、`mem.volatile`；**缺失**：`derivation.default` 导出、优化/调度策略属性。
5. **`build`（121 行）**：仅提供只读 `mode`/`target`/`package_metadata`；**缺失**：包/目标/任务/产物声明与构建脚本执行 API。
6. **`verification`（2 行）**：按计划暂缓高级证明 API，仅保留包身份与空 `prelude`。

---

## 四、核心开发与架构瓶颈

### 瓶颈 1：多分支并行的集成收敛滞后（短期最高优先级）
- 当前 `dev` 之外有 **7 个独立 worktree** 携带了大量彼此交叉的待合入改动（`static-def`、`display-format-api`、`pattern-automata-lists`、`case-def-and-tests`、`case-views`、`case-and-pattern-dag`、`packed-bit`），且主工作区残留旧 Stage 2E-2b WIP。若不尽快按依赖序收敛合入 `dev`，后续改动将面临指数级合并冲突。

### 瓶颈 2：增量编译的“跨进程壁垒”与 `Checker` 单体状态（中期核心性能瓶颈）
- 虽然 Layer 3A/3B-1（`8ebbfe1a`、`fe4d3e38`）已将 `.flpkg` AST 缓存与进程内 `CachedUpstreamBodies` 落地，但**单次 CLI 调用仍需 ~2.2s–2.5s**（最小用户文件也需 `2.515s`），原因在于：
  1. `resolve` 与 `elaboration` 尚未序列化跨进程包快照，每次冷启动 CLI 仍要重跑全部 6 个内置包的 `resolve` 与签名/常量 `elaboration`；
  2. `elaboration::program::Checker`（14.6 万行）共享数十个全局可变表与顺序游标，导致难以做到函数/文件粒度的局部增量重算；
  3. 每次 required comptime 求值仍向 `n::Package` 全量克隆元信息快照。

### 瓶颈 3：共享 Rust 构建锁竞争（开发效率瓶颈）
- Workspace 31 个 crate 共享 `/tmp/luna-dev-002/target` 维护锁与 `source root` 检查；多代理在不同 worktree 频繁切换 `source root` 时会触发整套中间产物清理（单次 ~1 GB，重编 ~20 秒）及长达数分钟的等锁阻塞。

### 瓶颈 4：运行时控制后端与 `pattern_automata` 最后一公里
- `async` / 捕获式 `continuation` / `stack pool` 切换调度器尚未在 native host 落地（影响完整代数效应与异步生态）。
- `pattern_automata` 已接入 `elaboration` 产出 `MatchPlans`，但 `host/llvm` 尚未消费决策 DAG 生成机器码，致使多元素列表/切片模式与跨元素 `enum` 解析暂未能享受完整自动机优化。
