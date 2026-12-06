# Flurry (`luna`) 编译器与 `docs/` 权威设计偏离度深度调查报告
## —— 聚焦 Universal Comptime VM、第一类 `Type`、Normal Form 正交性与硬编码特判解剖

- **调查日期**：2026-10-29
- **调查基线**：`dev` 分支（基于当前工作区只读取证，未改动任何既有源码或脏文件）
- **权威语义依据**：`docs/` 现行正式设计规范（`docs/comptime/*`、`docs/type/*`、`docs/functions/comptime_fn.md`、`docs/cmtt/*`、`docs/compilation/*`、`docs/code-organization/builtin-packages.md`）及 `AGENTS.md` §1、§3、§5 明确确认的语言契约（严格排除 `flurry_tutorial/` 与 `OLD-2024`）
- **取证覆盖范围**：`compiler/` 下全部 30 个 crate（共 **672,784 行** Rust 代码，其中 `src/` 实现代码 **328,889 行**，`tests/` 测试代码 **343,895 行**）以及 `library/` 下六个内置包（`builtin`、`meta`、`build`、`attrs`、`std`、`verification`）与 `library/language-items.conf`、`development/*.md` 阶段记录

---

## 第 1 章：执行摘要与总体架构偏离度总览（Executive Summary & Architectural Scorecard）

### 1.1 核心结论：从“正交的通用两阶段语言内核”滑向“特判驱动的多重树遍历补丁集”

Flurry 在 `docs/` 中确立的核心设计具有极高的理论一致性与正交性（Universality & Orthogonality）：

1. **第一类类型与普通值语义统一**：`Type` 是编译期的第一类值，构造类型的函数（`comptime fn(...) -> Type`）就是普通的编译期函数；`pure comptime fn` 在无法或无需展开函数体时自然形成保留头部身份的 **Normal Form (`NF`)**，其参数严格遵循函数签名接收**普通编译期值**——无论是 `Integer`、名义 `struct`/`enum`、元组，还是 `meta.List<Type>` 或用户自定义编译期容器，在绑定、求值、替换与类型身份比较上**没有任何特权或专用槽位**。
2. **真正的双载体编译期虚拟机（Comptime VM）**：`docs/comptime/normalization-and-instantiation.md`（§两种执行载体）与 `docs/comptime/purity-and-normal-form.md`（§函数执行）明确区分了服务于混阶段 IR 局部化简的 `comptime interpretation` 与服务于独立编译期函数执行的 **`comptime invocation`**——后者必须由 `comptime_compiler` 将函数编译为**引擎字节码（Engine Bytecode）**，并在接入编译器细粒度增量 Query 图的真正字节码虚拟机中执行，原生支持可变局部存储、**无指针的值引用（Value-Reference）语义**、可控代数效应以及与 Elaboration 的挂起/恢复交织。
3. **两层可驻留依赖类型表示（Interned `TypeCore` + `TypeRef` Substitution）**：`docs/compilation/runtime-dependent-types.md` 规定所有类型统一表示为不可变驻留核心 `TypeCore`（带序洞望远镜签名 + 去身份化的类型主体）与引用端替换 `TypeRef = (Arc<TypeCore>, Substitution)`，配合独立的 `EnvironmentPlan` 管理运行时依赖值的合法访问路径。
4. **单一双向 Elaboration + 局部 Goal 依赖调度器**：`docs/compilation/elaboration.md`、`local-dependencies.md`、`candidate-solving.md` 与 `staging-and-freezing.md` 设计了统一的双向类型精化管线——未决推断元变量、关联类型投影、待求值编译期调用通过显式 `Goal` / `WaitTicket` 局部依赖图挂起与唤醒，绝不为不同语法上下文重复编写多套求值器或类型检查器。

然而，对当前 67.2 万行代码的逐层解剖表明：**现行编译器在架构根基上与上述四大支柱发生了系统性偏离**。为了在没有真正字节码 VM、没有接入驻留类型核心、没有细粒度协程化 Goal 挂起调度器的前提下快速通过增量特性测试，实现层走上了一条**“每遇到一类场景就硬编码一套 IR 变体、白名单与局部静态观察器”**的捷径：

- **所谓“字节码编译器”完全不存在**：`compiler/comptime_compiler/src/lib.rs` 全文件仅 **14 行**， literally 是 `cargo new --lib` 生成的 `pub fn add(left: u64, right: u64) -> u64 { left + right }` 占位模板，在整个 workspace 中**零被依赖**。
- **所谓“Comptime VM”实质是递归遍历 `nir::program::Expr` / `iir` 语法树的宿主栈分发器**：`compiler/comptime_interpretor`（31,896 行源码）没有字节码、没有寄存器或显式操作数栈、没有可挂起的堆分配调用帧，完全依赖宿主 Rust 调用栈递归求值 `eval(&mut self, expr, environment)`，靠硬编码 `depth >= 128` 防止宿主线程栈崩溃；甚至为了缓解 `xs = xs + [item]` 的 $O(N^2)$ 深拷贝开销，在树解释器里塞入了专门识别特定 AST 形状的三个 Peephole 函数（`eval_list_append`、`eval_reference_list_append`、`eval_owned_list_append`）。
- **`Tuple` 与 `meta.List<Type>` 的硬编码特判贯穿了从标准库源码一直到底层求解器的每一层**：
  - 在 `library/` 中，`Tuple`（`library/builtin/types/tuple.fl:5-7`）与 `meta.List`（`library/meta/lib.fl:4-6`）竟然都用**无限自递归的伪造源码函数体**（`pub pure comptime fn Tuple<...Es: meta.List<Type>> -> Type { Tuple<...Es> }`）声明，直接违背 `AGENTS.md` §5（禁止用递归函数体伪造绑定，必须用 `pub const Tuple: ... = .Tuple'builtin;`）；
  - 在 `nir::Term`（`compiler/nir/src/types.rs:230-240`）中，专门硬编码了 `Term::Tuple`、`Term::TupleValue`、`Term::TypeListValue`、`Term::TypeListConcat` 四个特权变体，却没有通用的列表值表示，导致普通 `meta.List<Integer>` 和 `Object` 被迫“偷渡”伪装成名义结构体/枚举值 `Term::NominalValue { variant: None, ... }`（`normal_values/mod.rs:95-105`）；
  - 在 `nir::normal_forms`（`compiler/nir/src/normal_forms.rs:14-18`）中，硬编码了 `pub enum Role { Opaque, Tuple, TypeList }`，并在 `supported_input_type_with_collections_in`（L132-257）中用封闭白名单锁死了 NF 值参数允许的类型形状；
  - 在 `nir::program` 中，为了处理带上下文的 NF 参数，专门在普通 `Expr` 之外发明了第二套迷你 AST `NormalFormArgument`（含 `TypeList`、`TypeListSpread`、`Tuple` 等），甚至在解释器 `normal_inputs.rs:55,66,80` 中把 **`NormalFormArgument` 的宿主内存裸指针地址强转为 `usize`**（`input as *const A as usize`）充当 `BTreeMap` 查找键；
  - 在 `type_resolution::matching::decompose`（`matching.rs:508-538`）与 `ptc::Context`（`ptc/src/lib.rs:79-83`）中，硬编码 `tuple_heads` 与 `list_inference_heads`，使得只有 `Tuple` 与 `meta.List` 能在类型匹配时分解参数提案，任何用户自定义的 `pure comptime fn MyHead<T> -> Type` 在泛型推断中直接沦为无法分解参数的二等公民。
- **两层类型驻留核心 `TypeInterner` / `TypeCore` / `TypeRef` 在生产代码中完全未接线（零引用）**：虽然 `compiler/nir/src/types.rs:1445-1640` 完整实现了 `TypeCore`、`TypeInterner` 和 `TypeRef`，但全仓检索证实**它们仅在 `compiler/nir/tests/*.rs` 与 1 个单元测试中被调用**！`elaboration`、`type_resolution`、`ptc`、`nir::program::Expr`、`comptime_interpretor`、`materialization` 与 `iir` 全部直接在结构体字段里持有并深拷贝未驻留的 `nir::Term` 树。
- **Salsa / `query` 增量引擎在 HIR 之后彻底断联，且 Elaboration 内部繁殖出 5 套平行的“迷你检查器/求值器”**：`middle::Db`（Salsa 0.22）仅被用于 `ast_lowering` 生成 HIR（`luna/src/frontend.rs:436`）；此后整个前端与中端完全脱离 Salsa，而 `elaboration/src/program/` 内部则分裂出普通 `Checker`、`open_functions.rs`（8,983 行）、`cmtt/generators/*`（2,782+ 行独立代码生成器检查与执行器）、`constants/observations.rs`（`PartialStagedValue` 抽象解释器）、`normal/known_patterns.rs` 等多套逻辑高度重叠却各自受限的平行子系统。

---

### 1.2 全仓代码规模实测与“双脑割裂（Split-Brain）”工程拓扑

通过脚本对 `compiler/` 下所有 Rust 源文件按 `src/` 与 `tests/` 进行精确统计，当前代码体量分布揭示了极其显著的结构性失衡：

| Crate 名称 | `src/` 行数 | `tests/` 行数 | 合计行数 | 架构角色与真实接线状态 |
|---|---:|---:|---:|---|
| `elaboration` | 98,093 | 10,816 | 108,909 | **现役核心巨石**：杂糅了类型检查、NF 参数路由、静态常量观察、CMTT 生成器求值、开放函数推迟、派生展开、内联展开等职责 |
| `program_verification` | 67,991 | 415 | 68,406 | **现役资源/内存验证**：Move/Copy/Drop/所有权与算术状态验证（甚至被反向拉入 Comptime 指针拷贝权限检查） |
| `comptime_interpretor` | 31,896 | 10,191 | 42,087 | **现役树遍历解释器**：递归遍历 `nir::Expr` 与 `iir`，含大量特殊节点、结构体/枚举构建回调与列表拼接特判 |
| `luna` | 28,251 | 269,244 | 297,495 | **现役单体驱动 + LLVM 后端**：绕过 `interface`/`query` 直接串联 HIR → Elaboration → Materialization → IIR → LLVM，并承载近 27 万行集成测试 |
| `nir` | 23,092 | 19,227 | 42,319 | **现役核心 IR**：定义 `Term`、`NormalFormArgument`、`ExprKind`；内含未接线的 `TypeInterner`/`TypeCore`/`TypeRef` |
| `type_resolution` | 12,592 | 12,322 | 24,914 | **现役推断与 Trait 求解**：`InferenceContext`、`matching`、`obligations`、`implementation` |
| `iir` | 10,232 | 2,511 | 12,743 | **现役实例化 IR**：持有单态化/阶段化后的 `Function` 副本（`iir::FunctionInstance` 直接内嵌 `nir::program::Function`） |
| `materialization` | 7,523 | 207 | 7,730 | **现役单态化与分派闭包构建器**：连接 `nir::Package` 到 `iir::Package` 与 Comptime 调用分派准备 |
| `ast_lowering` / `hir` / `parse` / `resolve` / `ast` / `lex` | 29,209 | 10,536 | 39,745 | **现役语法前端**：唯一接入了 `middle::HirQueryInput`（Salsa 输入）的阶段 |
| `verification_core` | 7,260 | 4,599 | 11,859 | **现役验证基础结构** |
| `ptc` | 3,291 | 2,502 | 5,793 | **现役类型命题求解器**：仅实现 4 种原子，远少于 `docs` 规定的 19 种原子与 11 个理论求解器 |
| `comptime_runtime` | 2,144 | 2,313 | 4,457 | **现役精确标量库**：任意精度 `Integer`、十进制 `Float`、`BitVec`、`Float16`、`Object` 容器底层 |
| `comptime_executor` | 258 | 429 | 687 | **半退化缓存壳**：扁平 `HashMap<(QueryId, Vec<u64>), Vec<Entry>>`，`Scope` 任何版本号变化即 `entries.clear()` 全清空 |
| `comptime_compiler` | **14** | **0** | **14** | **完全空壳**：仅含 `pub fn add(left: u64, right: u64)`，未实现任何字节码或编译逻辑 |
| `middle` / `query` / `interface` | 2,106 | 156 | 2,262 | **首代架构遗留孤岛**：封装了 Salsa 0.22 `Db` 与旧版 `middle::ty::TyKind`（含拼写错误 `NornmalForm`），HIR 之后被现役管线完全架空 |
| `codegen` / `mir_build` / `typeck` / `mir` | 3,030 | 0 | 3,030 | **已废弃死代码**：在根 `Cargo.toml` 中已被注释移出 `members`（真正的 LLVM 降码在 `compiler/luna/src/host/llvm*`） |
| 其他（`diagnostic`/`intrinsic`/`symbol`/`vfs`） | 1,906 | 427 | 2,333 | 基础辅助库 |
| **总计** | **328,889** | **343,895** | **672,784** | 测试行数超过实现行数，但大量测试锁定的是增量补丁边界而非通用正交能力 |

从上表可以直观看出当前仓库的**“双脑割裂（Split-Brain）”架构症状**：
早期设计的 `interface` → `query` (Salsa) → `middle::TyCtxt` (Arena Interning) → `typeck` → `mir` → `codegen` 管线在 HIR 处腰斩；随后另起炉灶生长出的 `elaboration` (9.8 万行) + `nir` + `comptime_interpretor` (3.2 万行) + `luna` (2.8 万行) 既没有继承 Arena 类型驻留，也没有接入 Salsa 增量依赖图，更没有落地 `comptime_compiler` 字节码虚拟机。

---

### 1.3 十二大核心子系统设计偏离度全景评分矩阵

为便于宏观把握全局偏离程度，下表按严重等级（**P0 架构级背离**、**P1 核心语义/通用性受阻**、**P2 局部契约偏差或未完备**）对 12 个关键维度给出定性与定量对照：

| 编号 | 架构/语义维度 | `docs/` 与 `AGENTS.md` 权威设计要求 | 现行编译器与标准库真实状态（核心证据锚点） | 偏离等级 |
|---|---|---|---|---|
| **D01** | **Comptime 执行引擎（字节码 VM vs. 树解释器）** | `comptime_compiler` 编译出引擎字节码，在独立栈帧、可挂起/恢复、接入 Query 图的真正字节码 VM 中执行（`normalization-and-instantiation.md`） | `comptime_compiler/src/lib.rs:1-14` 为 14 行空壳；`comptime_interpretor` 直接在宿主 Rust 栈上递归遍历 `nir::Expr` 与 `iir`，硬限深度 128，无法挂起，靠 AST 形状匹配做局部追加优化 | **P0 架构级背离** |
| **D02** | **`Tuple` 与集中绑定机制** | `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;`，禁伪造递归函数体，禁特设 NF 绑定/求值规则（`AGENTS.md` §5） | `library/builtin/types/tuple.fl:5-7` 用自递归伪函数体 `Tuple<...Es>`；`nir::Term` 特设 `Term::Tuple`/`Term::TupleValue`；`normal_forms::Role::Tuple`、`NormalFormArgument::Tuple` 全链路特判 | **P0 架构级背离** |
| **D03** | **`meta.List<Type>` 与 NF 参数通用性** | NF 参数按签名接收任意合法普通 comptime 值；`meta.List<Type>` 绝非专用槽位或唯一变参收集器（`type-identity.md`、`AGENTS.md` §5） | `library/meta/lib.fl:4-6` 自递归伪函数体；`Term::TypeListValue`/`TypeListConcat` 仅支持 `Type` 元素，普通 `List<T>` 伪装进 `Term::NominalValue`；`Role::TypeList`、`[a, b]` 字面量仅绑定 `meta.List` | **P0 架构级背离** |
| **D04** | **两层类型驻留与运行时依赖类型** | 所有类型经 `TypeInterner` 驻留为 `TypeCore` + 引用端 `TypeRef` 替换 + `EnvironmentPlan` 合法路径表（`runtime-dependent-types.md`） | `nir/src/types.rs:1445-1640` 的 `TypeCore`/`TypeInterner`/`TypeRef` 在生产代码中**零引用**；全管线深拷贝 `Term` 树；缺失完整 `EnvironmentPlan` 跨边界环境传递 | **P0 架构级背离** |
| **D05** | **Elaboration 与 Comptime 交织及 Goal 调度** | 单一双向 Elaboration，未决推断与编译期求值通过局部 `Goal` / `WaitTicket` 挂起与唤醒，候选求解使用隔离事务（`local-dependencies.md`） | 无通用局部 Goal 协程挂起机制；分裂出普通 `Checker`、`open_functions`、`cmtt/generators`、`PartialStagedValue`、`known_patterns` 五套平行求值/检查逻辑 | **P0 架构级背离** |
| **D06** | **增量查询图（Incremental Query Graph）** | 函数签名、Elaboration、PTC 证明、Comptime 调用统一纳入细粒度依赖追踪与早期截断（Early Cutoff）Query 图（`incremental-queries.md`） | Salsa `middle::Db` 在 `ast_lowering` 后断联；`comptime_executor/src/lib.rs:133-138` 只要 `Scope` 任一修订号变化就执行 `self.entries.clear()` 全表作废；每次调用重建世界表 | **P1 严重偏离** |
| **D07** | **泛型替换推断（Substitution Inference）对 NF 的公平性** | NF 头保持不透明（不可随意反演），但同一 NF 头下的结构化候选提议机制应对所有语言/用户声明遵循统一规则（`substitution-inference.md`） | `type_resolution/src/matching.rs:518` 硬编码 `if a == b && (context.is_tuple_head(*a) \|\| context.is_list_inference_head(*a))`，用户自定义 NF 头被完全剥夺参数分解提议能力 | **P1 严重偏离** |
| **D08** | **Comptime 内存模型与无指针值引用语义** | Comptime **没有指针**；方法接收者 `self` 使用值引用语义，严禁用 `*T`/`.ref`/`.*` 或要求 Runtime `Copy`/`Drop`（`AGENTS.md` §5、`comptime/index.md`） | 虽已引入 `ValueReference`（`ArgumentPassing::ComptimeReference`），但 `comptime_interpretor` 与 `elaboration` 仍保留整套 `PointerValue`/`ReadPointer`/`WritePointer` 及 `pointer_copy` Runtime `Copy` 检查体系 | **P1 严重偏离** |
| **D09** | **符号化 `BitVec<N>` 与渐进依赖类型（`Any`/`defer`）** | `BitVec<N>` 支持符号宽度参与类型身份与 PTC 算术证明；`defer` / `any` 全面覆盖参数、前缀契约与依赖模式匹配（`comptime-gradual-dependent-type.md`） | `Primitive::BitVec(usize)` 强制具体 `usize` 宽度，无符号化 `BitVec` 类型节点；`open_functions.rs:147` 依赖 `describable_open_type` 语法白名单；依赖模式匹配 `Box<T, contents>` 未实现 | **P1 严重偏离** |
| **D10** | **PTC（命题类型约束求解器）覆盖度** | 19 种规范原子（`A01`–`A19`）与 11 个理论求解器（含线性整数算术、列表长度/元素/拼接、布局、结构体/枚举字段反射公理）（`propositional-constraints/atoms.md`） | `compiler/ptc/src/lib.rs:24-29` 仅实现 4 种原子（`TypeEqual`、`IntLe` 差分逻辑、`Kind`、`Trait`），缺失 `A06`–`A12`、`A14`–`A19` 等 15 类规范原子理论 | **P1 严重偏离** |
| **D11** | **CMTT 上下文代码、反射与 Definition Builders** | 完整的 Rank-1 上下文代码传输、动态局部 `Type` 入 Quote、通用反射与类型/函数定义构建器、模板宏与构造宏（`cmtt/index.md`、`reflection-and-layout.md`） | Quote 内不支持动态局部 `Type`、字段默认值代码传输受限；32 个编译器操作靠无类型注解 `TyPlaceholder` 后门识别并降级为专用 `ExprKind`；`BuildStruct`/`BuildEnum` 靠宿主特设闭包回调；宏系统未实现 | **P1 严重偏离** |
| **D12** | **内置包（`library/`）完整性与语义合规性** | 无 `Option`/`Result`；`?T` 与 `!E T` 直接用固有 `impl` 而无需 `OptionalOps`/`ErrorResultOps` 承载 trait；集中绑定 `.symbol'builtin`；持续交付 `std`/`build`/`attrs`（`AGENTS.md` §3, §5） | `option.fl`/`result.fl` 仍定义并向 prelude 导出 `OptionalOps`/`ErrorResultOps`（`meta` 另有 `ComptimeOptionalOps`）；`Tuple`/`List` 伪造递归体；`std/lib.fl` 仅 10 行重导出 `builtin`，无 `String`/`mem`/集合/IO | **P1 严重偏离** |

---

## 第 2 章：核心矛盾一 —— 真正的统一 Comptime 字节码 VM vs. 现状的 AST/NIR 树遍历解释器与空壳 `comptime_compiler`

用户在需求中敏锐指出：*“flurry 的 comptime 和 type 设计得非常 universal，并且被期望实现为一个真正的 vm，我明白这对编译器挑战很大，但是对 Tuple、`List<Type>` 这种东西做特殊处理不是期望的。”* 事实上，**“没有实现真正的 Comptime VM”与“到处对 `Tuple`、`List<Type>`、反射和常量观察做特殊处理”之间存在直接的因果关系**——正因为底层缺少一个统一的、高吞吐的、可挂起恢复的字节码虚拟机与统一值表示，前端和中端才不得不发明大量特设 IR 节点、静态抽象观察器和树级 Peephole 补丁来规避树解释器的表达力短板与性能坍塌。

### 2.1 `docs/` 权威设计中的双执行载体与字节码 VM 契约

在权威文档 `docs/comptime/normalization-and-instantiation.md`（§两种执行载体）与 `docs/comptime/purity-and-normal-form.md`（§函数执行）中，Flurry 的编译期执行架构被清晰地界定为协同工作的两层机制：

1. **`comptime interpretation`（编译期局部化简/解释）**：
   - 作用于**混阶段（Mixed-stage）或正在内联展开的函数体 IR**（如 `inline if`、`inline for`、`inline` 函数展开后与 runtime 代码交织的片段）；
   - 在保留周围未知 runtime 绑定的上下文中推进已知的编译期控制流与局部绑定，产出残余的已特化 IR。
2. **`comptime invocation`（独立编译期函数调用 / 字节码 VM 执行）**：
   - 作用于所有已闭合编译期输入的函数调用（包括类型表达式中的类型构造函数调用 `Vec<T>`、`Matrix<R, C>`、`requires` 中的纯编译期谓词、`const` 初始化器、属性求值、`quote` 代码生成器、结构体/枚举定义构建器等）；
   - **明确规定使用 `comptime_compiler` 将目标编译期函数编译为紧凑的引擎字节码（Engine Bytecode），交由真正的字节码虚拟机执行**；
   - 该 VM 必须与编译器的 Query 图深度集成：
     - 纯函数（`pure comptime fn`）调用结果以规范化输入键（通过编译期 `Eq`/`Hash` 协议或驻留值 ID）进行细粒度记忆化（Memoization）；
     - 执行过程中若需查询某类型的 Trait 实现、关联类型、结构反射或触发新定义发布，VM 帧能够安全向宿主编译器发起 Query（必要时在未决局部依赖上挂起当前帧，待 Elaboration 推进后恢复执行）；
     - 统一管理执行步数预算（Fuel/Steps）、调用栈帧深度、堆内存分配（`Storage` / 不可变共享容器）以及编译期效应处理器（Effect Handlers）。

### 2.2 残酷现状之一：14 行 `cargo new` 空壳 `comptime_compiler` 与全量清空的 `comptime_executor`

当我们检查 `compiler/comptime_compiler/src/lib.rs`（全文件共 14 行）时，看到的是：

```rust
// compiler/comptime_compiler/src/lib.rs (Lines 1-14, 全文)
pub fn add(left: u64, right: u64) -> u64 {
    left + right
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_works() {
        let result = add(2, 2);
        assert_eq!(result, 4);
    }
}
```

不仅 `comptime_compiler` 一行字节码定义都没有写，全仓 `Cargo.toml` 检索显示：**没有任何一个 crate 依赖 `comptime_compiler`**。

与此同时，本应承担字节码执行调度与细粒度增量记忆化的 `compiler/comptime_executor/src/lib.rs`（全文仅 258 行）也只是一个极度简化的宿主闭包包装器：

- `Context`（L6-29）仅包含一个 `u64` 计数器：`pub struct Context { remaining_steps: u64 }`；
- `Scope`（L41-46）仅用三个粗粒度 `u64` 版本号概括整个编译世界：`pub struct Scope { pub definitions: u64, pub protocols: u64, pub target: u64 }`；
- 最致命的是 `Cache::set_scope`（`compiler/comptime_executor/src/lib.rs:133-138`）：
  ```rust
  pub fn set_scope(&mut self, scope: Scope) {
      if self.scope != scope {
          self.scope = scope;
          self.entries.clear();
      }
  }
  ```
  这意味着：**只要包内新增或修改了哪怕一个无关的定义（例如通过 `StructBuilder.Build()` 动态发布了一个新结构体导致 `definitions` 修订号递增），整个 `comptime_executor::Cache` 中的所有缓存条目会被瞬间 `clear()` 全部清空！** 这与 `docs/compilation/incremental-queries.md` 所要求的“按实际依赖边精细失效与 Early Cutoff”背道而驰。

### 2.3 `comptime_interpretor` 的真实面目：宿主栈递归的 `nir::Expr` / `iir` 树遍历分发器

`development/comptime-vm.md` 第 5–6 行坦率承认了现状：

> *"It still uses an expression dispatcher, not a complete bytecode VM"*

深入检查 `compiler/comptime_interpretor/src/`（共 31,896 行源码）即可看清其内部运行机制：

1. **无指令集、无程序计数器（PC）、无扁平化基本块**：
   解释器直接拿 `nir::program::Expr` 语法树节点（或通过 `iir_execution.rs` 拿内嵌了 `nir::program::Function` 的 `iir::FunctionInstance`）做递归 `match &expr.kind`。控制流转移不是字节码跳转（`Jump` / `JumpIfFalse`），而是通过 Rust 返回值枚举 `Flow` 在递归树上层层向上冒泡展开（`compiler/comptime_interpretor/src/lib.rs:697-703`）：
   ```rust
   enum Flow {
       Value(Value),
       Return(Value),
       Break(LocalId),
       Continue(LocalId),
       EffectResume(u64, Value),
   }
   ```
   每执行一层子表达式，都必须通过 `value!(self.eval(sub_expr, environment))` 宏检查 `Flow` 是否提前携带 `Return`/`Break`/`Continue`/`EffectResume` 冒泡退出。对于深层嵌套块或循环体内的每一次求值，这种树上冒泡机制带来了巨大的分支预测与宿主栈帧开销。

2. **所谓“寄存器环境”实质是基于 `LocalId` 动态偏移猜测与 `BTreeMap` 回退的动态映射表**：
   `compiler/comptime_interpretor/src/environment.rs:8-14` 虽然在文件头注释中自称 *"Invocation registers"*，但因为没有经过 `comptime_compiler` 做静态寄存器分配（Register Allocation）与词法作用域槽位展平，其真实结构是：
   ```rust
   pub(super) enum Environment {
       Slots {
           entries: Vec<(LocalId, Option<Value>)>,
           live: usize,
       },
       Sparse(BTreeMap<LocalId, Value>),
   }
   ```
   一旦内联展开、闭包捕获或模式重映射引入不同 `owner` 的 `LocalId`，或者 `LocalId.index` 出现空洞（`offset > live * 2 + 16`，见 `environment.rs:97-120`），整个环境就会在运行时退化为堆分配红黑树 `Environment::Sparse(BTreeMap<LocalId, Value>)`！而在进出块作用域（如 `normal_inputs.rs:102-113`、`match` 分支）时，甚至通过收集 `let existing: BTreeSet<_> = environment.keys().copied().collect();` 并在块尾调用 `environment.retain(|id, _| existing.contains(id))` 来清理局部绑定——这是典型的 AST 树解释器做法，与真正的编译期字节码栈帧（固定大小线性寄存器切片 `[ValueReg]`，出块仅移动栈顶游标或无需操作）相差甚远。

3. **借用 Comptime 树解释器兼职跑 Runtime IIR 验证测试（职责混同）**：
   `compiler/comptime_interpretor/src/iir_execution.rs` 以及 `Interpreter` 结构体中大量的 `cleanup_schedule`、`cleanup_scopes`、`cleanup_sites`、`effect_values`、`graph: Option<&'a iir::Package>`（`comptime_interpretor/src/lib.rs:768-783`）表明：同一个树解释器同时在模拟“编译期函数执行”和“运行时 IIR + Drop Cleanup 调度模拟”。结果导致纯编译期路径到处充斥着 `if !self.comptime_only || self.cleanup_schedule.is_some()` 这样的防御分支，使本应极简纯粹的编译期 VM 状态机背上了沉重的运行时内存所有权与析构调度包袱。

---

### 2.4 缺乏显式调用帧与字节码导致的三大系统性顽疾

由于没有真正的字节码编译器与显式堆分配 VM 栈帧（Heap-Allocated Resumable Frames），当前解释器面临三个无法靠局部打补丁根治的架构硬伤：

#### 顽疾一：依赖宿主 Rust 线程栈递归，被迫硬编码 `depth >= 128` 截断并屡遭栈溢出
在真正的字节码 VM 中，被执行的目标语言调用栈与数据遍历栈均分配在 VM 管理的堆缓冲区（`Vec<CallFrame>` / `Vec<Value>`）上，宿主 Rust 调用栈深度始终是 $O(1)$（单一 `loop { match opcode { ... } }` 主分发循环）。
而在 `comptime_interpretor` 中，`eval`、`stage_normal_argument`、`normal_pattern_value_at`、`visit_owned_graph`、`scoped_copy_work_with_evidence` 全部直接在宿主 Rust 线程栈上递归！
- 为了防止深层表达式或深层嵌套类型直接撑爆宿主 OS 线程栈（默认 2MB–8MB，而 Debug 构建下单个 `eval` 栈帧往往高达数 KB），全编译器被迫到处写死魔法数字 **`depth >= 128`**（以及部分契约推导处 **`depth >= 64`**）：
  - `Budget::default()`：`depth: 128`（`comptime_interpretor/src/lib.rs:619`）；
  - `Value::visit_owned_graph`：`if depth >= 128 { return Err(ErrorKind::DepthExhausted); }`（`lib.rs:235`）；
  - `Value::scoped_copy_work_with_evidence`：`if depth >= 128 { return None; }`（`lib.rs:345`）；
  - `normal_pattern_value_at`：`if depth >= 128 { return Err(self.failure(ErrorKind::DepthExhausted, None)); }`（`normal_values/mod.rs:19`）；
  - 即便设置了 `128` 层上限，正如 `development/elaboration-split.md:441-446` 记录的那样，140 层嵌套 `Tuple`/`TupleValue` 在解码阶段曾直接引发宿主线程栈溢出崩溃（Stack Overflow），不得不靠加 `#[inline(never)]`（见 `normal_values/mod.rs:11`）勉强把单个 Rust 栈帧缩小以撑过 127 层测试（`normal_values/mod.rs:137-162`）！
- 这意味着在现行编译器中，一段完全合法、步数远未耗尽的编译期分治算法（例如对一棵深度为 150 的 AST 或类型结构做纯函数递归变换），仅仅因为递归深度超过 128 就会被粗暴拒绝（`DepthExhausted`）。在一个期望支持通用编译期元编程与复杂类型计算的 VM 中，128 层的硬编码宿主递归上限是完全不可接受的。

#### 顽疾二：无法挂起与恢复（No Yield / Suspend-Resume），彻底堵死与 Elaboration 的协程交织
`docs/compilation/elaboration.md`、`local-dependencies.md` 与 `staging-and-freezing.md` 的核心设计前提是：**Elaboration 与 Comptime 执行深度交织**。当一段编译期代码查询某个尚未完成局部推断的类型属性、关联类型或依赖尚未就绪的签名契约时，理想架构应当是：
1. VM 捕获宿主查询返回的 `BlockedOn(WaitTicket)`；
2. 将当前字节码 `PC`、寄存器窗口与调用栈帧保存在堆上的 `SuspendedInvocation` 对象中，向调度器注册 `Waiter` 并立即让出（Yield）宿主控制权；
3. 待 Elaboration 解决目标依赖后，从保存的 `PC` 原地恢复（Resume）字节码执行，既不丢失已执行的局部工作，也不重跑前缀副作用。

然而在当前宿主栈递归解释器中，**调用状态散落在几十层 Rust 宿主栈帧的局部变量里，根本不可能跨越 Rust 返回边界挂起和恢复**！一旦底层回调（如 `type_solver: &dyn Fn(&TypePredicate, &mut u64) -> ContractOutcome`）返回 `ContractOutcome::Unknown`，解释器除了立即报错 `ErrorKind::TypeContractUnresolved`（`lib.rs:638`）并丢弃整个调用过程之外别无他法。正如我们将在第 5 章看到的，正是因为 VM 无法挂起，前端才被迫在调用 VM 之前堆积了大量脆弱的“拓扑预排序”、“优先急切检查”和“5 套平行静态预观察器”。

#### 顽疾三：每次独立调用都要全量扫描 `nir::Package` 重建世界哈希表
请看 `Interpreter::with_assumptions`（`compiler/comptime_interpretor/src/lib.rs:846-1450`，仅这一个构造函数就长达 **600 多行**！）以及驱动层 `luna::invocation::invoke_selected_with_publisher`（`compiler/luna/src/invocation.rs:65-224`）：
每次发起一次独立的 `Interpreter::new(package, budget)` 或 `for_comptime(package, budget)`：
1. 先调用 `invocation_budget::charge_world_tables(package, &mut budget)`，**把扫描整个 Package 所有声明表的成本直接扣在用户本次函数调用的步数预算（`budget.steps`）头上**！
2. 逐个遍历 `package.functions`、`package.runtime_function_identities`、`package.effects`、`package.enums`（逐个重新校验 `validate_encoding_in`！）、`package.structs`、`package.normal_forms`（重新运行 `nir::normal_forms::validate(package)`！）、`package.traits`、`package.implementations`、`package.dispatch_instances`，从零构建十几个 `BTreeMap` 和 `HashMap`（`functions`、`structs`、`enums`、`method_bodies`、`associated_values`、`implemented_interfaces` 等）！
3. 在 `luna/src/invocation.rs:134-144` 中，还要每次重新构造 `ptc::Context::from_package(package)` 和 `implementation_world::index(&package, ...)`。

随着内置包（`builtin`、`meta`、`std` 等）和用户工程规模增长，`package` 中的声明与 `impl` 数量会达到数千乃至数万条。**在一个真正的编译期字节码 VM 中，已编译字节码模块与方法分派索引应当是驻留在 Query 数据库中的只读共享产物，启动一次函数调用的固定开销应是 $O(1)$（仅分配栈帧并填入实参），而绝不可能是 $O(|\text{Package}|)$ 的全包重校验与建表！**

---

### 2.5 `Value` 与 `Term` 的双轨阻抗失配：$O(N)$ 重复准入扫描与 AST 形状 Peephole 补丁

在当前架构中，编译期数据存在两套彼此割裂且转换代价高昂的表示：
- 类型与冻结常量层使用 `nir::Term`（`compiler/nir/src/types.rs:178-329`）；
- 树解释器运行时使用 `comptime_interpretor::Value`（`compiler/comptime_interpretor/src/lib.rs:100-180`），同时由于支持可变局部存储，内部还混杂了 `Value::Storage(Arc<Mutex<Value>>, Arc<Mutex<Responsibility>>)`、`Value::Pointer(PointerValue)` 与 `Value::ComptimeReference(ValueReference)`。

这两套表示均未做 Hash-Consing / Arena 驻留，也没有维护结构不变量标签（如“已验证闭合不可变值”位标记），从而引发了严重的**性能与复杂度灾难**：

1. **每次跨边界传递、读取或写入都要递归整棵树重算 `scoped_copy_work` 与 `validate_immutable_input`**：
   查看 `comptime_interpretor/src/lib.rs:327-495`（`scoped_copy_work_with_evidence`）与 `normal_values/mod.rs:8-120`（`normal_pattern_value_at`）：
   - 当一个 `Term` 作为参数传入解释器时，必须递归整棵树解码并克隆构造全新的 `Value`，同时逐节点调用 `has_type(&value, ty)`；
   - 当解释器产出一个结果要写回类型参数或常量时，又必须调用 `into_scoped_term` 递归整棵 `Value` 树重新编码为 `Term`；
   - 更严重的是，即使在解释器**内部**，每次列表拼接或读取局部变量生成快照时，都要对整个容器递归运行 `scoped_copy_work_with_evidence` 和 `validate_immutable_input`，按整棵数据结构的大小扣减 `budget.steps` 并施加 `100_000` 节点硬上限！

2. **治标不治本的 AST 形状匹配 Peephole 补丁（`list_operations.rs` 三重特判）**：
   因为上述全树克隆与重校验机制，标准库 `meta.List<T>.map` / `filter` / `append`（`library/meta/data/list.fl:25-27, 124-134`）：
   ```flurry
   pub comptime fn append(self, value: T) {
       self = bindings.compiler_list_concat(self, [value]);
   }
   ```
   在一个长度为 $N$ 的循环中原本会产生严格的 $O(N^2)$ 时间与步数消耗（哪怕 $N = 500$ 就会轻易耗尽默认的 `100_000` 步预算！）。
   为了救急而不必实现真正的字节码 VM 与持久化/写时复制（COW）向量表示，开发者在 `compiler/comptime_interpretor/src/list_operations.rs:8-262` 中塞入了**三个专门匹配特定语法树形状的硬编码融合函数**：
   - `eval_list_append`（L8-83）：专门匹配 `WritePointer { pointer: Local(d), value: ListConcat(ReadPointer(Local(d)), right) }`；
   - `eval_reference_list_append`（L88-164）：专门匹配 `Assign { place, value: ListConcat(Local(root), right) }`（针对 `Value::ComptimeReference`）；
   - `eval_owned_list_append`（L169-262）：专门匹配 `Assign { place, value: ListConcat(Local(root), right) }`（针对直接持有的 `Value::List` / `Value::TypeList`）。

   **请看这组补丁有多么脆弱**（`list_operations.rs:111-120, 192-199`）：
   ```rust
   let simple = match &right.kind {
       K::TypeList(fields) => fields
           .iter()
           .all(|field| matches!(field.kind, K::Local(_) | K::TypeValue(_) | K::Literal(_))),
       K::TypeListValue(_) | K::Local(_) => true,
       _ => false,
   };
   if !simple {
       return None;
   }
   ```
   - 第一，如果用户写的是 `xs = bindings.compiler_list_concat(xs, [f(x)])`（列表字面量内直接含函数调用 `f(x)`，而不是先 `let v = f(x); xs.append(v)`），`simple` 立刻判定为 `false`，退回全量深拷贝路径！
   - 第二，如果接收者带有字段投影（例如 `StructBuilder` 中的 `self.field_names.append(name)`，在被展开或直接赋值 `self.field_names = ...` 时 `place.fields` 非空：`if !place.fields.is_empty() { return None; }`），局部融合直接失效！
   - 第三，即便命中了融合分支，看第 147-156 行与第 246-255 行：**每次追加完一个元素后，它依然在闭包里对合并后的整条列表 `combined` 重新执行了一遍 $O(|combined|)$ 的 `combined.scoped_copy_work_with_evidence(...)` 与 `validate_immutable_input(combined, &value.ty)`！** 也就是说，它只省掉了 Rust 侧的 `Vec::clone`，在 VM 步数计费和类型重校验复杂度上**仍然是 $O(N^2)$**（正如 `library/meta/data/list.fl:121-122` 注释无奈承认的那样：*"Full immutable data validation is still required; this is not yet a linear-time builder."*）！

---

### 2.6 以 30+ 专用 `nir::ExprKind` 节点与 `TyPlaceholder` 后门替代通用 VM 内置调用的恶性膨胀

在一个真正的 Universal Comptime VM 设计中，编译期原生能力（如获取列表长度、读取 `Object` 字段、反射结构体字段、注册新结构体定义、整数转换）应当表现为**具有正常第一类函数签名的 VM Intrinsic / Host Call 指令**，通过统一的 `Call` 机制调用，在 IR 层无需增加任何专用 AST 节点。

然而在现行编译器中，打开 `compiler/elaboration/src/program/builtin_bindings.rs:4-79`、`compiler/library/meta/bindings.fl:6-31` 和 `compiler/nir/src/program.rs:983-1345`，我们看到了一幅令人震惊的景象：

1. **依靠“省略类型注解（`H::TyPlaceholder`）”才能激活的秘密后门绑定**：
   在 `library/meta/bindings.fl:6-30` 中，30 多个底层操作全部写成**不带类型注解**的私有常量：
   ```flurry
   const compiler_list_length = .list_length'builtin;
   pub const compiler_list_concat = .list_concat'builtin;
   ...
   const CompilerBuildStruct = .build_struct'builtin;
   ```
   为什么它们全都不写显式类型签名（不像 `AGENTS.md` §5 为 `Tuple` 要求的 `pub const Tuple: pure comptime fn<...> -> Type = .Tuple'builtin;`）？
   答案就在 `compiler/elaboration/src/program/builtin_bindings.rs:51-57`：
   ```rust
   let ItemKind::Const(annotation, initializer) = item.kind else {
       return Ok(None);
   };
   if !matches!(annotation.kind, H::TyPlaceholder) {
       return Ok(None);
   }
   ```
   因为这些 `.xxx'builtin` 在编译器里**根本没有被赋予第一类 Flurry 多态函数类型**！一旦库作者按照规范给 `const compiler_list_length` 补上显式类型注解，`!matches!(annotation.kind, H::TyPlaceholder)` 就会直接返回 `None`，整个绑定当场失效！它们不能作为一等函数值传递，只能在直接调用点被 `Checker` 拦截并硬编码降级为专用的 `nir::ExprKind` 变体。

2. **`nir::ExprKind` 沦为数十种业务原语的大杂烩**：
   正因为所有编译期原语都被硬编码成了专用语法树节点，`nir::program::ExprKind`（`compiler/nir/src/program.rs:983-1345`）膨胀出了多达 **80+ 个变体**，其中包含大量本应属于 VM 标准指令或宿主调用的特设节点：
   - 列表专属节点：`TypeListValue`、`TypeList`、`TypeListIndex`、`ListLength`、`ListConcat`；
   - `Object` 专属节点：`Object`、`ObjectEdit`（内含 `Concat`/`Append`/`Replace`/`Remove`）、`ObjectQuery`（内含 `Length`/`Key`/`EntryType`/`Value`/`NamedValue`，甚至把多参数硬打包进一个临时 `K::Tuple(fields)` 塞进 `subject: Box<Expr>`，见 `elaboration/src/program/list_operations.rs:64-71, 149-160`！）；
   - 结构反射与定义构建专属节点：`StructFieldTypes`、`StructFieldNames`、`EnumStructure`（5 种查询子变体）、`BuildStruct`、`BuildEnum`、`BuildMetadata`；
   - 类型构造专属节点：`OptionalType`、`BitVecType`、`TupleType`、`NominalType`、`CheckTypeAlias`、`PointerType`、`ClosureType`、`FunctionType`、`FunctionResultType`、`NormalFormType`；
   - 标量/文本查询专属节点：`TextQuery`（4 种查询子变体）、`SymbolName`、`EnumName`、`ComptimeIntegerConvert`、`IntegerRepresentation`。

   **这种设计的连锁代价是灾难性的**：每新增一个 `nir::ExprKind` 变体，开发者就必须在全仓至少 **7 个大型遍历器**中同步补齐分支——`nir::Expr::Display`、`nir::Rewriter`、`iir::validate`、`iir::staging`、`materialization`、`program_verification`（所有权/纯度/移动分析）、`comptime_interpretor::eval` 以及 `elaboration` 的静态观察器！这正是 `elaboration` 膨胀到 9.8 万行、`comptime_interpretor` 膨胀到 3.2 万行却依然处处受限的直接工程根源。

---

## 第 3 章：核心矛盾二 —— `Tuple`、`meta.List<Type>` 与变参/集合的硬编码特判灾难（反通用性全链路解剖）

如果说第 2 章揭示了执行载体的缺位，那么本章剖析的 **`Tuple` 与 `meta.List<Type>` 全链路特判** 则是现行编译器对 Flurry **Universal Type & Comptime 设计哲学**最直接、最刺眼的破坏。

### 3.1 `docs/` 与 `AGENTS.md` §5 的通用性铁律

在 `docs/type/type-identity.md`、`docs/comptime/purity-and-normal-form.md`、`docs/functions/comptime_fn.md` 以及 `AGENTS.md` §5（不得破坏的语义边界）中，关于 Normal Form、`Tuple` 与 `meta.List<Type>` 的契约写得极其明确、毫无歧义：

1. **Normal Form 头不展开，且参数完全遵循通用 Comptime 值与调用规则**：
   > *"Normal form 的头不展开；`Identity<T>` 不因函数体返回 `T` 就与 `T` 相等。"*
   > *"NF 参数按签名接收普通 comptime 值，`meta.List<Type>` 及其值不例外。禁止将类型列表硬编码为 NF 参数类别、专用参数槽或唯一允许的变参收集类型；参数绑定、类型检查、求值、替换与身份比较必须遵循通用 comptime 值和调用规则。当前实现中的特判是待消除的实现偏差，不是语言契约。"*（`AGENTS.md` §5）

2. **`Tuple` 只是集中绑定到一个内置符号的普通变参纯编译期函数**：
   > *"Tuple 通过集中绑定 `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;` 提供。`Es` 是按该签名收集的普通 comptime 列表值，类型身份保留 Tuple 的 normal-form 头；不得用递归函数体伪造绑定，也不得要求 Tuple 必须声明为源码函数。Tuple 的名称、参数与调用不获得特设的解析、绑定或 NF 语义。编译器的内部结构视图与布局支持不得替代普通绑定、调用和类型身份规则；同样的通用机制须适用于用户定义。"*
   > *"已有完整参数列表时优先具名赋值，例如 `Tuple<.Es = Es>`，不要先用 `Tuple<...Es>` 展开再收集。"*（`AGENTS.md` §5）

换言之，在正交的设计下：
- 编译器只需支持**一套**通用的变参收集机制（`...xs: CollectionType` 按容器构造协议把位置实参/展开项收集为一个普通编译期值）和**一套**通用的 NF 应用表示（`NormalForm { head: CallableIdentity, arguments: Vec<ComptimeValue> }`）；
- 至于 `Tuple`，它仅仅是一个签名恰好为 `pure comptime fn<...Es: meta.List<Type>> -> Type` 的内置 NF 头常量，后端和内存布局层只需认出该 `head` 的内置身份即可计算元组字段偏移，前端、类型系统、求值器与求解器**根本不需要为 `Tuple` 或 `meta.List<Type>` 编写任何特设分支**；
- 用户自己写一个 `pub pure comptime fn MyRow<...Cols: meta.List<Type>> -> Type` 或 `pub pure comptime fn Tensor<...Dims: meta.List<Integer>> -> Type` 或使用自定义收集容器，必须自动享有完全相同的参数绑定、具名赋值（`.Cols = xs`）、展开、求值、替换与推断能力。

下面我们顺着编译管线从顶层 `library/` 一路追踪到底层 `iir` 与 `ptc`，看现行实现是如何逐层违反上述每一条铁律的。

---

### 3.2 第一层偏离：标准库源码被迫用“无限自递归假函数体”伪造 `Tuple` 与 `meta.List`

打开现行标准库中的两个核心文件：

1. `library/builtin/types/tuple.fl`（全文共 7 行）：
   ```flurry
   use primitives.*;

   -- Tuple identity is this pure comptime head applied to one collected Type list.
   -- The compiler-bound layout view does not unfold the head or replace its identity.
   pub pure comptime fn Tuple<...Es: meta.List<Type>> -> Type {
       Tuple<...Es>
   }
   ```
2. `library/meta/lib.fl`（第 3–6 行）：
   ```flurry
   {- Keep the compiler-bound normal-form head at the public meta.List path. -}
   pub pure comptime fn List<T> -> Type {
       List<T>
   }
   ```

这两处代码同时触犯了 `AGENTS.md` §5 的三条禁令：
1. **用自递归函数体 `Tuple<...Es>` / `List<T>` 伪造内置类型构造器绑定**，而非使用 `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;` 与 `pub const List: pure comptime fn<T: Type> -> Type = .List'builtin;`；
2. 在 `Tuple` 假函数体内直接写出了 `Tuple<...Es>`（先把已收集好的 `Es: meta.List<Type>` 用 `...Es` 展开，再重新收集一遍）；
3. 需要依赖外部配置文件 `library/language-items.conf:5-6`：
   ```ini
   meta-list-type = meta.List
   tuple-type = builtin.types.tuple.Tuple
   ```
   由驱动层 `compiler/luna/src/protocols/type_constructors.rs` 按路径字符串反向查找源码 `ItemKind::Fn` 的 `DeclarationId` 注入 `Protocols { meta_list, tuple }`！

**为什么库代码会被迫写成这种荒谬的自递归函数？**
翻开 `compiler/elaboration/src/program/normal.rs:38-66`（`bound_tuple_head`）与 `list_operations.rs:188-193`（`refresh_list_inference_metadata`）就能看到原因：
- 现行 Elaboration **硬性要求所有 Normal Form 头都必须是源码中的 `hir::ItemKind::Fn` 声明**（`sig.modifiers.is_normal_form_head && sig.modifiers.is_pure`），根本不支持将一个绑定到 `.Tuple'builtin` 的 `const` 常量识别为具有一等函数签名 `pure comptime fn<...Es: meta.List<Type>> -> Type` 的 NF 头！
- 更荒唐的是，在 `bound_tuple_head`（`normal.rs:55-62`）中，编译器反过来硬编码检查这个源码函数：
  ```rust
  if parameters.len() != 1
      || !self.normal_type_list_tail(owner)
      || !self.is_type_list_type(&parameters[0].2)
  {
      return Err(error(
          span,
          "bound Tuple head requires one variadic meta.List<Type> input",
      ));
  }
  ```
  也就是说：编译器自己不知道 `.Tuple'builtin` 是什么，非逼着标准库写一个自递归源码函数 `fn Tuple`，然后再在编译器里写死校验“你写的这个源码函数必须恰好有 1 个 `...` 变参且类型必须是 `meta.List<Type>`”！这种“左手绑右手”的循环耦合完全颠倒了内置符号集中绑定的本意。

---

### 3.3 第二层偏离：核心类型 IR (`nir::Term` 与 `Value`) 中的特权变体与“偷渡编码”

在通用的设计中，`Term` 只需要：
- `Term::NormalForm { head, sort, arguments }` 表示一切未展开的纯编译期头应用（包括 `Tuple<.Es = [i32, bool]>` 与 `meta.List<i32>`）；
- 一套统一的不可变编译期聚合值表示（或指向驻留 VM 值池的规范句柄 `ValueId`）表示任意编译期容器/结构体/元组值。

但查看 `compiler/nir/src/types.rs:227-253`，`Term` 内部却专门为 `Tuple` 和 `meta.List<Type>` 开设了 **4 个硬编码顶层枚举变体**：

```rust
// compiler/nir/src/types.rs (Lines 227-253)
    Tuple(Vec<Term>),
    Record(Vec<(String, Term)>),
    TupleValue(Vec<Term>),
    TypeListValue(Vec<Term>),
    TypeListConcat(Vec<Term>),
    RecordValue(Vec<(String, Term)>),
    NominalValue {
        ty: Box<Term>,
        variant: Option<u32>,
        fields: Vec<Term>,
    },
```

不仅如此，在解释器的运行时值 `comptime_interpretor::Value`（`compiler/comptime_interpretor/src/lib.rs:129-136`）中，也同样把 `List` 劈成了两半：
```rust
    /// Immutable meta.List<Type>; distinct from a tuple of Type values.
    TypeList(Vec<Term>),
    /// Immutable homogeneous comptime data with its original list type identity.
    List {
        ty: Term,
        values: Vec<Value>,
    },
```

这种分裂造成了三个极其恶劣的技术后果：

1. **同一概念在编译器内拥有两套甚至三套并存表示，到处需要桥接与防呆**：
   - 一个元组**类型**，在未绑定 `protocols.tuple` 时是 `Term::Tuple(vec![A, B])`；在绑定了 `protocols.tuple` 后又变成 `Term::NormalForm { head: tuple_id, sort: Sort::Type, arguments: vec![Term::TypeListValue(vec![A, B])] }`（见 `normal.rs:67-90` `tuple_value_type`）！为此整个编译器不得不处处同时处理 `Term::Tuple(items)` 和 `is_tuple_head(head)` 两种形态（例如 `structural_type` 视图转换）。
   - 一个列表**值**，当元素恰好是 `Type` 时，在 `Value` 中是 `Value::TypeList(Vec<Term>)`，冻结到 `Term` 后是 `Term::TypeListValue(Vec<Term>)`（若含符号拼接则是 `Term::TypeListConcat(Vec<Term>)`）；而当元素是 `Integer`、`Symbol` 或甚至嵌套的 `List<List<Type>>`（注意外层元素类型是 `List<Type>` 而非 `Type`！）时，它突然就不能用 `TypeListValue` 了！

2. **非 `Type` 元素的 `meta.List<T>` 与 `Object` 在 `Term` 中根本没有合法变体，被迫“偷渡”伪装成 `Term::NominalValue`**：
   请看 `compiler/comptime_interpretor/src/normal_values/mod.rs:95-105` 与 `elaboration/src/program/normal.rs:150-171` 的真实代码：
   ```rust
   // compiler/comptime_interpretor/src/normal_values/mod.rs (Lines 95-105)
   Term::NominalValue { .. } => match ty {
       Term::Primitive(Primitive::Object) => {
           self.decode_object_normal_value(term, ty, depth, reconstruct_callables)?
       }
       Term::NormalForm { .. } => {
           self.decode_list_normal_value(term, ty, depth, reconstruct_callables)?
       }
       _ => {
           self.decode_nominal_normal_value(term, ty, depth, reconstruct_callables)?
       }
   },
   ```
   以及 `nir/src/types.rs:1416-1418` 为此专门改写的报错文案：
   `"frozen aggregate requires a nominal type, or an untagged normal-form type"`！
   看清楚这里发生了什么：因为 `Term` 只硬编码了 `TypeListValue`（专供 `List<Type>`），当后来需要支持 `List<Integer>`、`List<Symbol>`、`List<List<Type>>` 和 `Object` 作为编译期常量或 NF 参数时，开发者没有去统一值表示，而是**借用了本该表示名义 `struct`/`enum` 实例的 `Term::NominalValue { ty, variant: None, fields }` 来偷渡 `List<T>`（当 `T != Type`）和 `Object`**！
   这导致 `elaboration/src/program/normal.rs:92-175` 中，连收集一个已知列表都必须写两个平行的函数：
   - `known_collected_type_list_in`（产出 `Term::TypeListValue`）；
   - `known_collected_list_in`（先特判 `if self.is_type_list_type(ty)` 转发给前者，否则产出 `Term::NominalValue { ty, variant: None, fields }`）！
   甚至在 `constants/observations.rs:144-169` 中，静态观察器解构列表也不得不把 `Term::TypeListValue` 和 `Term::NominalValue` 各写一遍模式匹配！

3. **符号化列表拼接仅限 `List<Type>`（`Term::TypeListConcat`）**：
   `Term` 中存在 `Term::TypeListConcat(Vec<Term>)`（`nir/src/types.rs:240`），专门用于在泛型定义端保留类似 `[...As, T, ...Bs]` 的符号化 `List<Type>` 拼接，并在 `instantiate_parameters` 替换后自动展平。然而**没有任何通用的符号化 `ListConcat` 或通用纯编译期表达式残余项**！如果你写的是 `[...DimsA, N, ...DimsB]`（类型为 `meta.List<Integer>`），它根本无法进入 `TypeListConcat`，在泛型类型位置立刻寸步难行。

---

### 3.4 第三层偏离：`nir::normal_forms::Role` 与 NF 输入值域的封闭白名单墙

打开 `compiler/nir/src/normal_forms.rs`，可以看到编译器对 Normal Form 施加了严格的特权等级制度：

1. **硬编码三种 NF 角色 `Role`（`normal_forms.rs:14-19`）**：
   ```rust
   #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
   pub enum Role {
       #[default]
       Opaque,
       Tuple,
       TypeList,
   }
   ```
   在整个 `nir`、`iir`、`ptc` 和 `comptime_interpretor` 中，`Role::Tuple` 与 `Role::TypeList` 享有 `Role::Opaque`（即所有用户自定义 NF 头）永远无法企及的编译器特权：只有 `Role::Tuple` 能暴露结构化产品布局与元组字面量构造；只有 `Role::TypeList` 能承载 `[...]` 列表字面量、变参收集与 `NominalValue` 无标签列表编码。

2. **`supported_input_type_with_collections_in` 的封闭递归白名单（`normal_forms.rs:132-257`）**：
   在 Flurry 的设计中，任何属于合法编译期不可变值域（或实现了相应编译期相等/冻结契约）的类型都可以作为 `pure comptime fn`（包含 NF 头）的参数。
   但在 `normal_forms.rs:132-257` 中，编译器用一堵封闭的递归 `match` 白名单锁死了哪些类型被允许作为 NF 的值参数（以及 `cmtt` 代码生成器的子句参数，见 `cmtt/generators.rs:194-206`）：
   - 允许的标量：`Type`、`Bool`、`Char`、`Str`、`Symbol`、`Integer`、`Float`、`Unit`、`BitVec(_)`、固定宽度整数与浮点；
   - 允许的复合结构：
     - `Term::Optional(inner)` / `Term::ErrorResult` / `Term::Tuple` / `Term::Record`；
     - 已注册的 `Term::Nominal`（且其类型实参也必须递归通过同一白名单）；
     - **唯独对于 `Term::NormalForm { head, arguments, .. }` 参数类型，第 192-215 行写死了**：
       ```rust
       Term::NormalForm {
           head,
           sort: Sort::Type,
           arguments,
       } => {
           if is_tuple(*head) {
               matches!(arguments.as_slice(), [Term::TypeListValue(fields)]
                   if fields.iter().all(|field| ...))
           } else if is_list(*head) {
               matches!(arguments.as_slice(), [element]
                   if element.sort() == Sort::Type && ...)
           } else {
               false
           }
       }
       ```
   **请看那个刺眼的 `else { false }`！**
   如果用户在库或业务代码中定义了一个自己的 Normal Form 类型构造器（哪怕是一个最简单的包装类型 `pub pure comptime fn Phantom<T> -> Type` 或自定义编译期不可变容器 `pub pure comptime fn MatrixShape<R: Integer, C: Integer> -> Type`），然后试图将这个类型用作**另一个** NF 头或代码生成器的值参数类型——`supported_input_type_with_collections_in` 会走到 `else { false }` **当场拒绝编译**！因为该白名单只认 `is_tuple(*head)` 和 `is_list(*head)`，所有其他 `NormalForm` 类型一律被判定为“非法值域”！这彻底击碎了 Normal Form 类型构造器的可组合性（Composability）。

---

### 3.5 第四层偏离：发明第二套迷你 AST `NormalFormArgument` 与裸指针强转键值 `input as *const A as usize`

为什么一个普通的 `NormalForm` 调用 `Foo<a, b>` 不能直接使用普通的 `nir::program::Expr` 作为参数表示，而要在 `compiler/nir/src/program.rs:410-668` 中专门发明一套独立的递归 AST `NormalFormArgument`？

查看 `NormalFormArgument` 的定义：
```rust
pub enum NormalFormArgument {
    Value(Expr),
    TypeListSpread(Expr),
    Unit { source: SourceRange },
    Integer { source: SourceRange, spelling: String, negative: bool },
    If { source: SourceRange, condition: Box<Expr>, then_input: Box<Self>, else_input: Box<Self> },
    Block { source: SourceRange, statements: Vec<Expr>, result: Option<Box<Self>> },
    TypeList { source: SourceRange, items: Vec<Self> },
    Tuple { source: SourceRange, type_head: Option<DeclarationId>, items: Vec<Self> },
    Match { source: SourceRange, value: Box<Expr>, arms: Vec<NormalFormMatchArm> },
}
```

这套“寄生在 `Expr` 旁边的迷你语法树”之所以被造出来，原因在于：
1. 在依赖参数的 NF/名义类型应用（如 `Foo<T, x>`，其中后一个参数 `x` 的预期类型依赖前一个参数 `T` 的求值结果，且 `x` 可能写成整数字面量 `42`、元组 `(1, 2)`、列表 `[a, ...bs]` 或 `if cond { 1 } else { 2 }`）中，Elaboration 在编译期函数内部尚未求值 `T` 时不知道 `x` 的具体目标类型；
2. 如果编译器拥有统一的**带预期类型延迟双向精化 / 字节码局部求值协议（`LiteralInto` / 容器构造字节码）**，`x` 完全可以按统一规则精化；
3. 但现行编译器没有这套统一机制，于是把 `Unit`、`Integer`、`If`、`Block`、`Match`、`TypeList`、`TypeListSpread`、`Tuple` 硬生生从 `ExprKind` 复制了一份做成 `NormalFormArgument`！
4. 更触目惊心的是它在 `comptime_interpretor/src/normal_inputs.rs:54-83, 175-218` 中的执行方式：
   为了实现“按源码顺序先对 `If`/`Block`/`Match` 求值选出分支，等前面的 `Type` 参数算出来之后再回头赋予字面量目标类型”，解释器竟然写了如下代码：
   ```rust
   // compiler/comptime_interpretor/src/normal_inputs.rs (Lines 54-83)
   A::Integer { .. } | A::Unit { .. } => {
       StagedNormalInput::Literal(input as *const A as usize)
   }
   A::TypeList { items, .. } => {
       ...
       StagedNormalInput::TypeList {
           key: input as *const A as usize,
           items: values,
       }
   }
   A::Tuple { items, .. } => {
       ...
       StagedNormalInput::Tuple {
           key: input as *const A as usize,
           items: values,
       }
   }
   ```
   它把 **`&NormalFormArgument` 引用在宿主进程中的内存裸指针地址强转为 `usize`**，作为 `literals: BTreeMap<usize, PreparedNormalInput>` 的键！
   同时，这套 `NormalFormArgument` 只能覆盖它枚举里硬编码的那几种语法形状（`Unit`、`Integer`、`If`、`Block`、`Match`、`TypeList`、`Tuple`）：如果你在依赖上下文的 NF 参数位置写一个浮点字面量 `1.5`、一个匿名记录 `{ .a = 1 }`、或者一个 `when` 表达式 / 循环块，因为 `NormalFormArgument` 没有对应变体，这套特判机制就会立即穿帮失效！

---

### 3.6 第五层偏离：类型匹配与 PTC 求解器中的特权通道 —— 用户自定义 NF 头沦为二等公民

当泛型函数调用需要从实参类型反推类型参数时（例如函数形参为 `Container<T>`，传入实参类型为 `Container<i32>`，期望推断出 `T = i32`），我们来看 `compiler/type_resolution/src/matching.rs:507-555` 是怎么写的：

```rust
// compiler/type_resolution/src/matching.rs (Lines 507-538)
        (
            Term::NormalForm {
                head: a,
                arguments: left,
                sort: Sort::Type,
            },
            Term::NormalForm {
                head: b,
                arguments: right,
                sort: Sort::Type,
            },
        ) if a == b && (context.is_tuple_head(*a) || context.is_list_inference_head(*a)) => {
            // Syntactic candidate substitutions only. The original application
            // equality remains an obligation; no inverse theorem is asserted.
            if let ([left], [right]) = (left.as_slice(), right.as_slice()) {
                decompose(
                    left,
                    right,
                    arguments,
                    actual_arguments,
                    nesting,
                    depth + 1,
                    fuel,
                    limit,
                    context,
                    scope,
                    work,
                )?;
            }
        }
        (Term::Tuple(a), Term::Tuple(b)) | (Term::TypeListValue(a), Term::TypeListValue(b))
            if a.len() == b.len() =>
        { ... }
```

**请仔细阅读第 518 行和注释第 519–520 行！**
注释自己都写得清清楚楚：
> *"Syntactic candidate substitutions only. The original application equality remains an obligation; no inverse theorem is asserted."*（仅仅是提议语法候选替换而已，原始应用的相等性依然会作为 Obligation 交给 PTC 验证，并不会错误断言不透明函数具有单射反演定理！）

既然**提议同头 `NormalForm` 的对应参数作为候选替换（随后由原等式 Obligation 严格把关）在逻辑上对任何 Normal Form 头都是 100% 健全（Sound）的**（即使遇到非单射头 `ConstInt<T>` vs `ConstInt<i32>`，提议 `T := i32` 也能满足 `ConstInt<i32> == ConstInt<i32>`；若有多解或约束冲突，后续 Obligation 仍会验证），为什么第 518 行要加上 **`&& (context.is_tuple_head(*a) || context.is_list_inference_head(*a))`** 且第 521 行还要限制 **`([left], [right])`（仅限单参数）**？！

这一行硬编码直接导致了极其荒谬的不对称行为：
- 当你写 `fn first<T, U>(p: Tuple<T, U>) -> T` 并传入 `(1i32, true)`，或者写 `fn head_ty<T>(xs: meta.List<T>)` 并传入 `meta.List<i32>` 时，因为 `Tuple` 和 `meta.List` 在 `ptc::Context` 中注册进了 `tuple_heads` 和 `list_inference_heads`（`compiler/ptc/src/lib.rs:79-83, 235-240`），`matching::decompose` 顺利帮你推断出 `T = i32`！
- 但是，当用户或标准库用**完全相同的语言机制**定义一个自己的 Normal Form 头：
  ```flurry
  pub pure comptime fn MyVec<T: Type, N: Integer> -> Type { ... }
  fn take_vec<T, N: Integer>(v: MyVec<T, N>) { ... }
  ```
  在调用 `take_vec(v)` 时，`matching::decompose` 看到 `MyVec` 既不是 `tuple_head` 也不是 `list_inference_head`，直接跳过走到底部 `_ => {}`，**拒绝从 `MyVec<i32, 4>` 对 `MyVec<?T, ?N>` 提议 `?T = i32, ?N = 4`**，导致泛型调用直接报 `generic call inference failed`！
- 不仅如此，即便对于 `meta.List<V>` 的**值**分解，第 537 行也只写了 `(Term::TypeListValue(a), Term::TypeListValue(b))`——只分解 `TypeListValue`（即 `List<Type>` 的值），根本不分解被偷渡进 `Term::NominalValue` 的普通 `List<T>` 值！

这就是对“只为通过 `Tuple` 和 `List<Type>` 测试而开特权小灶，却牺牲语言普遍性”的最有力铁证。

---

### 3.7 第六层偏离：列表字面量 `[a, b]` (`H::List`) 与变参展开 `...` 的 8 处分散硬编码

在正交的语言前端中，列表字面量 `[a, b]` 与展开语法 `...expr` 应当基于统一的字面量构造协议与容器迭代/拼接协议工作。而在现行 `compiler/elaboration/src/` 中，全仓检索 `H::List(` 发现它被**分散硬编码在 8 个不同的模块**中，且无一例外绑定死在 `protocols.meta_list` 上：

1. `program/expression_values/special.rs:754-781`：
   - 只有在外部已经传入 `Some(expected)` **且** `self.list_element_type(expected)`（硬编码检查 `head == self.protocols.meta_list`）返回 `Some(element)` 时，才允许精化 `[a, b]`，并直接生成名为 `K::TypeList(fields)` 的节点（哪怕元素是 `Integer` 或 `bool`，IR 节点名字也叫 `K::TypeList`，预算报错文案也写死为 `"type-list construction budget exhausted"`！）；
   - 如果没有外层预期类型（例如 `let xs = [u8, u16];` 或 `let nums = [1, 2, 3];`），第 776 行直接报错 `"list literal requires an element type context"`——连同质元素列表的自底向上类型合成都不支持；
   - 任何非 `meta.List` 的用户或标准库集合类型（如未来的 `std.Array`、`std.Slice`、`std.Vec`）完全无法接入 `[a, b]` 字面量（`LiteralInto` 协议根本不处理列表字面量）。
2. `program/normal.rs:199-300, 1945`：专门为“最后一个子句参数是变参 `meta.List<Type>`”编写了 `normal_type_list_tail`、`normal_type_inputs_need_plan`、`normal_prefix_literal_spreads`、`normal_type_list_route`，与普通函数的参数路由器 `arguments::route_arguments` 分道扬镳。
3. `program/effects.rs:31`：在效应行位置单独拦截 `H::List(items)`。
4. `program/required.rs:2828, 3137`：在必需编译期计算依赖扫描中单独枚举 `H::Tuple(elements) | H::List(elements)`。
5. `program/open_functions.rs:158, 1338, 3084`：在开放函数里又单独写了一遍 `H::List(elements) if matches!(expected, Some(D::Known(ty)) if self.list_element_type(ty).is_some())`。
6. `program/spreads/layout.rs:592` 与 `program/cmtt/generators/inference.rs:1456`：各自在展开布局计算和 CMTT 生成器推断中再次重复编写 `H::List` 的特判逻辑。

这种碎片化实现意味着：**`meta.List` 根本不是作为库中的一个普通类型在运行，而是被拆散成上百处编译器特判硬焊在 HIR → Elaboration → NIR → TypeResolution → PTC → Interpreter → IIR 的每一个角落里。**

---

## 第 4 章：核心矛盾三 —— 类型系统与两层依赖类型架构偏离（`TypeCore`+`TypeRef` 断联、符号化 `BitVec`、渐进与运行时依赖类型、PTC 缺口）

Flurry 的类型系统之所以被称为 **两层（Two-Level）且通用（Universal）的依赖类型系统**（`docs/type/index.md`、`docs/type/2-level-type.md`、`docs/type/comptime-gradual-dependent-type.md`、`docs/type/runtime-dependent-type.md`），是因为它在编译期与运行期两个维度上实现了清晰的职责解耦：
- 在**编译期层**，类型可以依赖任意编译期计算，未知或延迟的编译期依赖通过编译期渐进类型 `Any`（语法 `any` / `defer`）在定义端保持良构，并在实例化时收紧为精确类型；
- 在**运行期层**，类型可以合法引用运行时不可变对象身份（如动态维度数组、带协议句柄的资源视图、局部 arena 切片），并通过**可驻留的两层表示 `TypeCore` + 引用端 `TypeRef` 替换 + 独立的 `EnvironmentPlan`** 在不复制类型结构的前提下精确追踪语义相等性与环境可达性；
- 在**约束层**，所有纯类型命题统一交由 **PTC（Propositional Type Constraints）** 的 19 种规范原子与 11 个理论求解器判定。

对现行代码的取证却揭示出：**上述类型架构中最核心的底层设施要么处于“只写了单元测试、生产代码零接线”的悬空状态，要么被简化成了高度受限的硬编码子集。**

---

### 4.1 惊人的“样板工程”发现：`nir::TypeInterner` / `TypeCore` / `TypeRef` 在生产代码中 **零引用**

打开 `compiler/nir/src/types.rs` 第 1–6 行与第 1442–1640 行，任何初次阅读代码的开发者都会误以为编译器已经按照 `docs/compilation/runtime-dependent-types.md` 实现了完整的两层驻留类型核心：

```rust
// compiler/nir/src/types.rs (Lines 1-3, 1444-1462, 1546-1549)
//! Immutable type cores and reference-side substitutions.
//! Contracts: docs/compilation/runtime-dependent-types.md and docs/type/type-identity.md.
...
pub struct TypeCore {
    holes: Vec<Parameter>,
    body: Term,
}
pub struct TypeInterner {
    cores: HashSet<Arc<TypeCore>>,
}
pub struct TypeRef {
    core: Arc<TypeCore>,
    arguments: Vec<Term>,
}
```

`TypeInterner::abstract_runtime`、`TypeInterner::intern`、`TypeRef::bind`、`TypeRef::check_with`、`TypeRef::substitute`、`TypeRef::runtime_dependencies`、`TypeRef::check_runtime_bindings` 一应俱全，注释也与文档严丝合缝。

然而，对整个 `compiler/` 工作区执行全量符号搜索（`rg "TypeInterner|TypeCore|TypeRef" compiler/`）得出了一个令人瞠目的事实：
**除了 `compiler/nir/src/types.rs` 自身的定义，以及 `compiler/nir/tests/*.rs`（`types.rs`、`optional_types.rs`、`associated_types.rs`、`computations.rs`、`closure_contexts.rs`）和 `compiler/elaboration/tests/effect_requests.rs:145` 中的单元测试之外，`TypeInterner`、`TypeCore` 和 `TypeRef` 在全仓 32.8 万行生产代码中出现的次数是：0 次！**

- `nir::program::Expr`（`nir/src/program.rs`）持有的是裸的 `pub ty: Term`，不是 `TypeRef`；
- `nir::program::Function` 持有的是裸的 `pub signature: Term`，不是 `TypeRef`；
- `type_resolution::InferenceTerm`（`type_resolution/src/lib.rs:24-31`）包装的是裸的 `Stable(Term)` 与 `Instantiate { template: Term, arguments: Vec<InferenceTerm> }`，没有任何 `TypeInterner`；
- `ptc::Equality`（`ptc/src/lib.rs:22`）比较的是 `pub struct Equality(pub Term, pub Term)`；
- `comptime_interpretor::Value::Type(Term)`（`comptime_interpretor/src/lib.rs:121`）持有的是完整拥有的 `Term` 树；
- `iir::InstanceKey`（`iir/src/lib.rs:15-18`）与 `iir::NominalInstance`（`iir/src/lib.rs:60-63`）全部直接持有 `Vec<Term>` 与 `Term`。

#### 全编译器裸传深拷贝 `Term` 树造成的连锁灾难

因为在整个编译管线中没有任何类型驻留（No Type Interning / Hash-Consing）：
1. **每一次类型传递都是整棵 `Vec<Term>` / `Box<Term>` 堆内存树的递归深拷贝（`.clone()`）**；
2. **每一次类型相等判断（`ty_a == ty_b`）或哈希计算（`HashMap<Term, ...>`）都是 $O(|Term|)$ 的全树遍历**，而在带 Hash-Consing 的 `TypeInterner` 中，结构相等原本只需一次 $O(1)$ 的指针/ID 比较（`Arc::ptr_eq` 或 `TypeId(u32)` 相等）！
3. 为了防止深层嵌套类型在 `.clone()`、递归 `Drop` 或遍历时耗尽内存或炸穿宿主调用栈，编译器被迫在整个代码库里到处打满“防爆补丁”：
   - 专门编写 `Term::drop_iteratively` 防止 Rust 默认 `Drop` 栈溢出；
   - 到处插入 `nir::type_computations::charge_term(ty, &mut fuel)`、`charge_term_with_depth`、`nir::copy_budget::charge_substitution`；
   - 在 `InferenceTerm` 每次 `propose_metered` 时先调用 `inference_budget::copy_input` 深拷贝并计费（`type_resolution/src/matching.rs:53-56`）。
   可以说，**未将 `TypeInterner` / `TypeCore` / `TypeRef` 真正接入编译器主干，是当前类型与编译期子系统内存分配沉重、到处受限于人工 step budget 的头号底层病根。**

---

### 4.2 运行时依赖类型（Runtime Dependent Types）的半成品状态与缺失的 `EnvironmentPlan`

对照 `docs/type/runtime-dependent-type.md` 与 `docs/compilation/runtime-dependent-types.md` 的完整设计契约：
1. 运行时依赖类型不仅要能将局部不可变运行时绑定编码进类型项（通过 `Term::Hole` + 引用端 `TypeRef` 替换绑定到 `RuntimeId`）；
2. 更关键的是必须分离**“类型身份（Type Identity）”**与**“环境取得（Environment Delivery / `EnvironmentPlan`）”**：
   - 两个引用同一运行时依赖身份 `RuntimeId` 的类型相等，哪怕它们在不同位置通过不同路径访问该值；
   - 跨函数调用、返回值逃逸、结构体字段封装、闭包捕获及 `Drop` 析构时，编译器必须生成显式的 **`EnvironmentPlan[RuntimeId] = LegalAccessPath`**（指出运行期从哪个参数槽、捕获字段或伴随隐藏环境指针读取该依赖值，就像 Swift 元数据见证或编译后隐式环境传递），并在依赖值发生移动、销毁或不可达时精确报错。

而现行编译器的真实实现状态是：
1. 因为 `TypeCore` / `TypeRef` 根本没接入主干，编译器直接在裸 `Term` 树里塞入 `Term::Runtime(RuntimeId { instance: u64, local: u32 })`（`nir/src/types.rs:34-37, 293`）；
2. 在 `iir::Package` 中，所谓的环境检查仅仅是一个扁平集合 `pub runtime_bindings: BTreeSet<RuntimeId>`（`compiler/iir/src/lib.rs:110`），甚至连它自己的文档注释（L108-109）都直言不讳：
   > *"Explicitly supplied external runtime identities. Availability is not an ownership/lifetime proof; responsible resource passes retain that duty."*
3. 在 `luna/src/protocols.rs:115-117, 131-135` 中，连资源析构层都明确标注：
   > *"Capture fixed-layout destruction choices using the bound language-item identity. This subset rejects selections needing runtime environments."*
   > *"runtime environment capture and cleanup execution are not supplied by this entrypoint."*
4. 整个 `iir` 与 `luna/src/host/llvm*` 降码管线中，**根本不存在 `EnvironmentPlan` 数据结构与运行时依赖环境隐式传递通道**；一旦运行时依赖类型真正影响内存布局计算、跨帧返回或带环境析构，后端便无法为其物化运行时访问路径。

---

### 4.3 `Primitive::BitVec(usize)` 对符号化位宽 `BitVec<N>` 的根源性封死

在 `docs/type/index.md`、`docs/type/propositional-constraints/atoms.md`（原子 `A19: BitWidth`）以及标准库 `library/builtin/primitives.fl:8`（`pub typealias BitVec<n: Integer> = .BitVec'builtin<n>;`）中，`BitVec<n>` 是一个以 `Integer` 为参数的依赖位向量类型。在硬件描述、密码学、协议编解码和 SIMD 泛型库中，编写诸如：

```flurry
fn concat_bits<M: Integer, N: Integer>(a: BitVec<M>, b: BitVec<N>) -> BitVec<M + N>
where requires M >= 0 and N >= 0
{ ... }
```

或定义带符号位宽的结构体 `struct Packet<W: Integer> { header: BitVec<8>, payload: BitVec<W> }` 是最基础、最核心的通用依赖类型用例。

然而，查看 `compiler/nir/src/types.rs:40-43` 与 `nir/src/program.rs:1080-1081`：
```rust
// compiler/nir/src/types.rs (Lines 40-42)
pub enum Primitive {
    /// Concrete intrinsic bit-vector width; symbolic widths require later elaboration.
    BitVec(usize),
    ...
}

// compiler/nir/src/program.rs (Lines 1080-1081)
    /// Intrinsic BitVec constructor with a concrete comptime Integer operand.
    BitVecType(Box<Expr>),
```

看清楚这里的硬伤：
- `nir::Term` 中**根本没有携带 `Term` 参数的 `Term::BitVecType(Box<Term>)`（或以内置 `.BitVec'builtin` 为头的 `Term::NormalForm`）表示**！
- `BitVec` 被写死在了 `Primitive::BitVec(usize)` 里——它的位宽在类型表示层必须是一个已经求值完毕的具体宿主 `usize` 整数！
- 连位切片与赋值节点 `ExprKind::BitSlice { value, start: usize, end: usize }`、`ExprKind::BitAssign { ..., start: usize, end: usize }`（`nir/src/program.rs:1259-1265, 1314-1318`）也把起止偏移硬编码成了宿主 `usize`（虽然后来又补了 `BitWindow` 用于动态端点，但其结果类型依然要求在 Elaboration 时就固定为具体 `Primitive::BitVec(usize)`）！

这一底层表示缺陷直接导致（正如 `docs/type/comptime-gradual-dependent-type.md` 现状说明中被迫承认的限制）：**任何在定义端尚未固定为具体常数的符号化 `BitVec<N>`、`BitVec<M + N>` 都无法在 `Term` 中作为合法 `Type` 存在**，只能退回到用 `defer` 彻底推迟整个函数签名，完全丧失了在泛型定义阶段基于 PTC 证明 `BitVec<M + N> == BitVec<N + M>` 的两层依赖类型核心优势！

---

### 4.4 编译期渐进依赖类型（`Any` / `any` / `defer`）的语法白名单化与能力断层

按照 `docs/type/comptime-gradual-dependent-type.md` 与 `docs/type/type-patterns.md` 的设计：
- 当编译期函数或分阶段函数的参数/返回类型依赖运行于实例化期的复杂计算时，定义端使用渐进类型描述 `Any`（源码 `any` 或 `defer` 延迟签名）完成局部良构性检查，保存稳定的残余计划；
- 实例化时代入具体实参，完成类型计算与严格契约核验。

但在当前实现中（`compiler/elaboration/src/gradual.rs` 与 `compiler/elaboration/src/program/open_functions.rs`，后者单文件高达 **8,983 行**！）：

1. **受 `describable_open_type` 语法形状白名单限制（`open_functions.rs:147-189`）**：
   因为没有统一的惰性 Goal 挂起与通用字节码残余表示，`open_functions.rs` 用一个纯语法递归谓词 `fn describable_open_type(expr: &Expr<'_>, depth: usize) -> bool` 来决定哪些延迟类型注解允许通过开放定义预检：
   - 诸如带非位置参数的函数类型（第 184-186 行：`H::TyFn(parameters) => parameters.iter().all(|p| matches!(p.kind, TyParamKind::Positional(ty) ...))`——只要函数类型注解里出现具名可选参数 `.x: T = d`、变参 `...xs` 或依赖捕获参数，立刻返回 `false` 拒绝！）、错误限定类型语法、效应限定语法、方法调用表达式、属性块、引用/解引用等大量完全合法的 Flurry 类型计算表达式，统统落在 `_ => false` 中被直接挡在门外！
2. **开放可调用对象（Open Callables）的参数协议与前置条件残缺**：
   正如 `docs/functions/comptime_fn.md` 与 `open_functions.rs` 所示，延迟签名的开放函数目前不支持完整的 `optional` / `implicit` 参数协议组合与开放调用前置条件（Open Callable Preconditions）传递。
3. **依赖模式匹配（Dependent Pattern Matching，如 `Box<T, contents>`）尚未实现**：
   `docs/type/type-patterns.md` 设计了类型模式与值模式协同解构（例如匹配一个携带存在/依赖类型的容器 `Box<T, contents>`，在分支内同时绑定编译期类型 `T` 与类型为 `T` 的值 `contents`）。而在现行 `nir::program::Pattern`（`nir/src/program.rs:1425-1491`）与 `elaboration` 中，仅实现了针对已知具体 `Type` 值做反射拆解的 `Pattern::NominalType`、`Pattern::NormalForm`、`Pattern::TypeTuple`，**真正的依赖负载联合解构（`Box<T, contents>`）完全未实现**。

---

### 4.5 PTC（命题类型约束求解器）：权威规范 19 类原子 & 11 个理论求解器 vs. 实际仅 4 类原子

`docs/type/propositional-constraints/index.md` 与 `docs/type/propositional-constraints/atoms.md` 为 Flurry 的类型命题层制定了一份极为严谨完备的 SMT 风格多理论协同架构（Nelson-Oppen / DPLL(T) 风格），明确列出了 **19 种规范原子（`A01`–`A19`）** 与 **11 个子理论求解器**：

| 规范原子编号与名称（`docs/type/propositional-constraints/atoms.md`） | 所属理论域 | `compiler/ptc/src/` 真实实现状态 |
|---|---|---|
| `A01: TypeEq(T, U)` | EUF + 构造器单射/不相交 + 有限行理论 | **部分实现**（`Atom::TypeEqual`，含基础名义/函数/错误行/效应行及特判的 `Tuple` 头） |
| `A02: TermEq(u, v)`（编译期非类型项相等） | 项 EUF 理论 | **未独立建原子**（仅作为 `Nominal`/`NormalForm` 参数相等附带比较，无一等项等式推理） |
| `A03: Implements(T, Trait<Args>)` | Trait / Coherence 理论 | **已实现基础版**（`Atom::Trait(TraitQuery)`） |
| `A04: AssocEq(T, Trait<Args>, Assoc, Val)` | 关联类型/关联常量投影理论 | **未作为独立 PTC 原子**（散落在 `type_resolution::associated` 与 `selected_types` 外部化简中） |
| `A05: IsKind(T, Kind)` | 类型分类理论（Struct/Enum/Tuple/Primitive 等） | **已实现**（`Atom::Kind(KindQuery)`，见 `ptc/src/classification.rs`） |
| `A06: LayoutOf(T, size, align)` | 目标布局与对齐理论 | **完全未实现** |
| `A07: FieldCount(T, n)` | 结构体/记录反射基数理论 | **完全未实现** |
| `A08: FieldAt(T, idx, name, FieldTy)` | 结构体/记录按位字段理论 | **完全未实现** |
| `A09: VariantCount(T, n)` | 枚举变体基数理论 | **完全未实现** |
| `A10: VariantAt(T, idx, path, Payload)` | 枚举按位变体理论 | **完全未实现** |
| `A11: TupleArity(T, n)` | 元组元数理论 | **完全未实现**（无符号化元数推理，仅支持具体已知长度 `Term::Tuple`） |
| `A12: TupleElem(T, idx, ElemTy)` | 元组按位元素投影理论 | **完全未实现** |
| `A13: IntLe(a, b)` | 整数序理论 | **仅实现差分逻辑子集**（`Atom::IntLe`，见 `ptc/src/integer.rs`：$x - y \le c$） |
| `A14: IntAdd(a, b, c)` ($a + b = c$) | 线性整数算术（LIA / Presburger） | **完全未实现**（差分逻辑无法表达 $x + y = z$！） |
| `A15: IntMulConst(k, a, b)` ($k \cdot a = b$) | 线性整数算术（常数乘法） | **完全未实现** |
| `A16: ListLen(xs, n)` | 编译期列表长度理论 | **完全未实现** |
| `A17: ListElem(xs, idx, elem)` | 编译期列表索引理论 | **完全未实现** |
| `A18: ListConcat(xs, ys, zs)` | 编译期列表拼接幺半群/自由序列理论 | **完全未实现**（仅有具体/半具体 `Term::TypeListConcat` 语法归一化，无序列等式推理） |
| `A19: BitWidth(T, n)` | 位向量宽度关联理论 | **完全未实现**（连符号化 `BitVec<N>` 类型本身都无法构造） |

打开 `compiler/ptc/src/lib.rs:24-29`，真相一目了然：
```rust
pub enum Atom {
    TypeEqual(Equality),
    IntLe(IntLe),
    Kind(KindQuery),
    Trait(TraitQuery),
}
```
全部 `compiler/ptc`（仅 3,291 行源码）只实现了 **4 个枚举变体**，19 个规范原子中缺失了 **15 个**！
尤其致命的是：
- 整数理论仅实现了**差分逻辑（Difference Logic，$x - y \le c$）**（文件头注释 `ptc/src/lib.rs:4` 明确写道 *"integer difference logic"*），缺失 `A14: IntAdd` 与 `A15: IntMulConst`。这意味着一旦泛型子句写下最常见的维度/偏移约束 `requires A + B == C` 或 `requires W == 2 * HalfW`，PTC **连 $A + B = B + A$ 这种最基本的线性算术等式都无法在类型约束层表达和求解**！
- 缺失 `A16`–`A18`（列表长度/元素/拼接理论）与 `A11`–`A12`（元组元数/元素理论），直接导致所有涉及变参列表 `...Es: meta.List<Type>` 的泛型函数无法在未实例化前证明任何关于 `Es.length()`、`Tuple<.Es = A + B>` 的类型命题。

---

## 第 5 章：核心矛盾四 & 五 —— Elaboration 与 Comptime 交织架构、内存引用语义、CMTT / 反射 / 构建器与内置包偏离

### 5.1 五套平行的“迷你检查器/求值器”重复造轮子 vs. 统一局部 Goal 调度器

在 `docs/compilation/elaboration.md`、`docs/compilation/local-dependencies.md`、`docs/compilation/candidate-solving.md` 与 `docs/compilation/staging-and-freezing.md` 中，编译器的前端精化被设计为**单一、正交的事件驱动双向管线**：
- 任何局部表达式精化、子句契约检查、编译期常量/类型求值、重载/方法候选探测，都共享同一套表达式 Elaborator 与同一个字节码 Comptime VM；
- 当某一步计算缺少上下文（如列表/整数字面量等待预期类型、关联类型等待 `MetaId` 绑定、编译期调用等待前置声明签名完成）时，生成细粒度的局部 `Goal` 并通过 `WaitTicket` 挂起在具体的依赖节点上；一旦其他分支填入了 `MetaId` 或完成了前置签名，调度器自动唤醒等待的 `Goal` 继续推进；
- 候选探测（Candidate Solving）在隔离的事务快照（`InferenceContext::trial` + 局部 Obligation 队列 + 诊断缓冲）中运行，绝不通过返回带布尔标记的 `Error` 字符串去驱动回溯。

对照这套设计，审视现行 `compiler/elaboration/src/program/`（单目录 **98,093 行**代码），我们看到的却是**因为缺少统一可挂起 Goal 调度器与可挂起 VM，而被迫复制粘贴衍生出的五套平行子系统**：

1. **第一套：常规急切检查器 `Checker`（`program.rs` + `expression_values/*` + `required.rs`）**
   - 没有局部 `Goal` 队列！遇到缺少类型上下文时，它通过构造一个带布尔标志位的 `Error { needs_context: true, incompatible_context: bool, needs_tactic: bool, needs_capability: bool, ... }`（`compiler/elaboration/src/program.rs:70-78, 116-142`）直接当作 Rust `Err(Error)` 抛出，由外层调用方捕获错误后调整顺序**整棵子树从头重跑一遍 Elaboration**！
2. **第二套：开放/延迟函数平行检查器（`program/open_functions.rs`，单文件 8,983 行！）**
   - 当函数含有 `defer` / `any` 渐进依赖签名时，不能直接走第一套 `Checker` 产出最终 `nir::Expr`，于是另起炉灶写了一个近 9,000 行的平行检查器与特化器，拥有自己独立的控制流追踪（`LoopTransfers`）、模式阶段溯源（`subject_pattern_bindings`）、开放子句推断（`OpenClauseInference`）以及 `H::List` / 算术 / 调用检查逻辑。
3. **第三套：CMTT 上下文代码生成器平行检查与执行器（`program/cmtt/generators/*`，12 个子文件）**
   - 请看 `compiler/elaboration/src/program/cmtt/generators/` 下的文件列表：
     `clauses.rs`、`consumers.rs`、`inference.rs`、`inputs.rs`、`matches.rs`、`methods.rs`、`places.rs`、`properties.rs`、`spreads.rs`、`statements.rs`、`type_inputs.rs`！
   - 为什么返回上下文代码（`quote` / `[ctx |- T]`）的 `comptime fn`（代码生成器）没有直接编译成普通编译期函数交给 Comptime VM 执行，反而要在 `elaboration` 里专门为它重新实现一整套 `clauses`、`inference`、`matches`、`methods`、`places`、`spreads`、`statements`？！
   - 原因在 `comptime_interpretor/src/lib.rs:101-103` 与 `nir/src/types.rs:1361, 1387` 的报错注释中暴露无遗：
     > *"ContextualCodeNotCallable: contextual code signature requires code-method elaboration, not ordinary callable erasure"*
     > *"Completed contextual code, retained only in invocation-local storage. It has no ordinary Term data domain or normal-term export."*
   - 因为上下文代码类型（`[x: A |- B]`）没有被真正纳入统一的一等 `Term` 值域与通用字节码 VM 执行模型，编译器竟然在 `elaboration/src/program/cmtt/generators/` 里**手工为代码生成器又写了一套独立的语法级解释器与类型推断器**！这就是为什么普通 `comptime fn` 支持的特性（如特定依赖参数绑定、复杂参数协议、变参代码容器），一到 `cmtt/generators.rs:238-274` 就纷纷报错：
     - `"code generator dependent parameter bindings are not yet implemented"`
     - `"code generator parameter protocols are not yet implemented"`
     - `"pattern code collections are not yet implemented"`
     - `"code collections require code-container evidence not yet implemented"`！
4. **第四套：静态部分阶段抽象解释器 `PartialStagedValue`（`program/constants.rs` + `constants/observations.rs`，合计 4,551 行）**
   - 为了在不真正运行混阶段代码解释器的情况下“猜”出局部变量里已知的列表前缀、元组字段或常量值，编译器在 `constants.rs:31-49` 与 `observations.rs` 中又发明了一套抽象域 `PartialStagedValue { Unknown, Known(Term), Aggregate(PartialStagedShape, Vec<Arc<PartialStagedValue>>) }`，手工重实现了分支交集（`common`）、列表拼接（`concat`）、列表求长（`list_length`）、字面量 IEEE 相等匹配（`completed_literal_mismatch`）和模式解构（`completed_subject_evidence`）！
5. **第五套：NF 参数静态已知项恢复器（`program/normal.rs` + `normal/known_patterns.rs` + `normal/known_scalars.rs`，合计 3,398+ 行）**
   - 为了在构造 `NormalForm` 类型时尽可能提取静态已知的 `Term`（而不启动完整的 `Interpreter`），`normal.rs` 又实现了一遍 `known_normal_input_in`、`known_collected_type_list_in`、`known_collected_list_in` 以及一套针对标量算术和模式匹配的静态求值器！

**五套高度重叠的检查器/求值器并存，是编译器架构偏离 Universal VM 设计最沉重的工程债务**：任何一项基础语言特性（例如新增一种表达式、调整列表值编码、修改整数字面量规则或修复一个作用域 bug），都必须在上述 **5 套平行系统 + `comptime_interpretor`（第 6 套！）** 中逐一同步修改，稍有遗漏就会产生诡异的跨上下文语义不一致（即“在普通 `comptime fn` 里能跑，放进 `defer` 函数、NF 参数位置或 `quote` 生成器里就报错”）。

---

### 5.2 增量查询图（Salsa / `query`）断层与全量批处理编译流水线

对照 `docs/compilation/phases.md` 与 `docs/compilation/incremental-queries.md`：
- 编译器被设计为按需（Demand-driven）增量查询架构：包解析、名称决议、签名形成、子句契约检查、函数体 Elaboration、PTC 证明缓存、Comptime 字节码编译、Comptime 纯调用记忆化、IIR 单态化实例均应作为具有稳定依赖键的 Query 节点存在，以支撑驻留守护进程模式（Daemon Mode）与大规模多包毫秒级重编译。

现行代码的真实状况是：
1. **Salsa 数据库在 HIR 处戛然而止**：
   全仓搜索 `middle::` 与 `salsa` 证实，`compiler/luna/src/frontend.rs:436` 与 `compiler/luna/src/packages.rs:815` 仅创建 `middle::HirQueryInput::new(...)` 用于把 AST 降级为 HIR；一旦拿到 `hir::Package`，整个后续流水线（`elaboration::program::elaborate_packages_with_protocols` → `materialization::instantiate` → `program_verification` → `iir::Package::validate` → `luna::host::llvm`）全部退化为**一次性全包批处理函数调用**！
2. **模板与派生通过“克隆重造整包 HIR + 递归重跑整包 Elaboration”实现**：
   请看 `compiler/elaboration/src/program.rs:327-355`：
   ```rust
   if package.pending_semantics.iter().any(|(_, feature)| feature == "function template expansion") {
       let arena = hir::HirArena::new();
       let expanded = function_templates::expand(package, &arena)?;
       return elaborate_with_attributes(&expanded, ...);
   }
   if !inspect_attributes && package.pending_semantics.iter().any(|(_, feature)| feature == "derivation expansion") {
       let arena = hir::HirArena::new();
       let expanded = derivation::expand(package, &arena, &mut 100_000)?;
       ...
   }
   ```
   不仅没有按条目按需展开，而是每遇到函数模板或 `derive` 派生，就新建一个 `HirArena`，重写整个 `hir::Package`，然后递归调用 `elaborate_with_attributes` 从头跑整包 Elaboration！

---

### 5.3 Comptime 内存模型偏离：残存的 Comptime 指针体系 vs. 纯净值引用语义

`AGENTS.md` §5 对编译期内存语义给出了不容妥协的规定：

> *"comptime 没有指针；comptime 方法的 `self` 使用值引用语义，不得用 `*self`、`*List<T>`、`.ref` 或 `.*` 模拟接收者及其更新。解释器内部可以引用存储，但不能把内部表示暴露为 comptime 指针类型或操作。修复现有库和 VM 时须实现值引用的实际行为，不能仅删掉指针语法后仍按值复制，也不能要求 runtime Copy／Clone 来支持 comptime 值引用。现存 comptime 指针实现、测试与文档描述属于待纠正的实现偏差，不构成语义依据；runtime 指针规则不受此条改变。"*

取证结果表明，这一纠偏目前**只走了一半（处于新旧两套存储机制混杂共存的状态）**：

1. **已落地的正向进展**：
   - `nir::program::ArgumentPassing`（`nir/src/program.rs:1384-1390`）新增了 `ComptimeReference` 与 `ComptimeReferenceNoRebind`；
   - `comptime_interpretor/src/value_reference.rs:9-13` 实现了 `ValueReference { storage: Storage, fields: Vec<(FieldOwner, usize)>, rebind: bool }`，不引入源语言指针类型，也不检查 Runtime `Copy` 协议；
   - `library/meta/data/list.fl`、`library/meta/definitions/structs.fl`、`library/meta/data/optional.fl` 中的 `comptime fn` 方法接收者已经改为无指针的 `self`（例如 `self = bindings.compiler_list_concat(self, [value]);`）。

2. **尚未清理的严重历史偏差**：
   - 在 `elaboration` 与 `comptime_interpretor` 中，**源语言级的编译期指针（`*T`、`.ref`、`.*`、`AddressOf`、`ReadPointer`、`WritePointer`、`PointerField`）依然在 `comptime fn` 中被全面接纳和执行**（见 `docs/comptime/index.md:172-214` 对现存偏离行为的记录、`comptime_interpretor/src/memory.rs:286-295` `PointerValue`、`list_operations.rs:8-83` 专门为编译期指针拼接保留的 `eval_list_append` 以及 `compiler/luna/tests/comptime_memory.rs` 中的大量编译期指针测试）！
   - 更违反分层原则的是：在 `compiler/luna/src/invocation.rs:156-193` 中，启动每一次**编译期函数调用（`invoke_selected_with_publisher`）**时，驱动层依然在构造并注入 `with_budgeted_pointer_copy_permission(&pointer_copy)`，而该闭包内部调用的竟是 **`elaboration::verification::copy::acquire`（Runtime `Copy` + `Drop` 资源合法性证明器）**！将运行时线性资源与析构证明强行耦合进编译期解释器，直接违背了 `AGENTS.md` §5 的边界约束。
   - 此外，在 `elaboration/src/program/cmtt/generators.rs:282-284` 中，代码生成器的 `self` 参数处理甚至还写着：
     ```rust
     if matches!(parameter.ty.kind, TyParamKind::Itself { is_ref: true }) {
         Term::Pointer(Box::new(ty))
     }
     ```
     依然在编译期生成器签名中构造 `Term::Pointer`！

---

### 5.4 CMTT 上下文代码、反射、Definition Builders、属性与宏系统的偏离清单

将 `docs/cmtt/index.md`、`docs/comptime/quoting-and-splicing.md`、`docs/type/reflection-and-layout.md`、`docs/comptime/attribute.md` 与现行代码逐项比对，还可定位以下显著的能力断层：

1. **Quote 内不支持携带动态局部计算出的 `Type`**：
   正如 `development/definition-builders.md` 与 `docs/cmtt/index.md` 记录（典型阻塞用例 `builder-local-type-in-quote.fl`）：当 `comptime fn` 在函数体局部用 `StructBuilder.Build()` 动态构造出一个局部 `let T = builder.Build();`，随后试图在 `quote { ... }` 中使用这个局部 `T` 作为变量类型、字段类型或构造目标时，现行 CMTT 预检器因为在定义阶段静态扫描 Quote 语法树时无法解析运行期才由 Builder 产出的动态类型身份，直接阻塞报错。只有把 `Build()` 提到顶层模块 `const` 才能绕过——这极大限制了“在单个编译期元函数里边生成辅助结构体边生成配套操作代码”的核心元编程范式。
2. **上下文代码（`CodeValue`）无法作为结构体字段默认值或跨任意容器自由传输**：
   `CodeValue` 被锁死在 `Value::Code` 局部调用存储中（`comptime_interpretor/src/lib.rs:101-103`），不支持导出为 `Term`，也无法放入通用的编译期聚合快照或字段默认值中传输。
3. **反射 API 仅覆盖 Struct/Enum 的表层扁平列表，且强耦合 `meta.List`**：
   `docs/type/reflection-and-layout.md` 规划了覆盖函数签名（参数协议、默认信息、子句、阶段、效应行、错误集）、Trait 接口成员、关联项、类型种类分类、目标布局（`size_of`/`align_of`/`offset_of`）与结构定义的一体化反射体系。而现行 `library/meta/reflection/structure.fl:18-46` 暴露给 Flurry 源码的 `impl Type` 反射方法**仅有 7 个扁平查询**（`struct_field_names`、`struct_field_types`、`enum_group_paths`、`enum_variant_paths`、`enum_variant_shapes`、`enum_variant_field_names`、`enum_variant_field_types`），连函数签名反射、Trait 反射、元组/记录/可选/错误行反射在源码库层均未开放（`comptime_interpretor/src/reflection/callables.rs` 虽有内部 Rust 结构，但未形成完整正交的公开 `meta.reflection` 语言接口）。
4. **Definition Builders 仅支持“具体单态 Struct / Enum”的宿主特设回调，不支持泛型定义、Trait Impl 或函数定义生成**：
   查看 `comptime_interpretor/src/lib.rs:760-763` 与 `luna/src/invocation.rs:194-208`：所谓定义构建器，仅仅是在 `Interpreter` 结构体上挂了两个写死的 Rust 闭包字段 `struct_builder` 与 `enum_builder`，并且**只有在外部调用者显式传入 `StructPublisher` 时才会被安装**（普通编译期求值路径下 `publisher` 为 `None`，调用 `BuildStruct` 直接失败）！更不支持通过 Builder 动态构建泛型结构体、生成函数项或发布新的 `impl Trait for GeneratedType`（现行 `derive` 走的是另一套硬编码在 `elaboration/src/derivation.rs` 里的 HIR 重写通道，而非基于用户可编程的统一编译期反射 + 构建器原语）。
5. **属性（Attributes `^expr`）与宏（Template Macros / Construction Macros）未闭合**：
   - `Object` 属性求值与合并目前主要通过 `--emit attributes` / `--emit merged-attributes` CLI 检查出口验证，尚缺乏完整的编译期反射读取任意声明上已附加 `Object` 属性的通用闭环（且 `Object` 本身在 `Value::Object` 注释 L161 中明确写着 *"No normal-term encoding or runtime representation is admitted yet"*，部分常量路径又靠 `Term::NominalValue` 打包偷渡）；
   - `docs/comptime/quoting-and-splicing.md` 与 `library/meta/macros/README.md` 规划的编译期宏与模板构造体系仍处于未实现状态。

---

### 5.5 内置包（`library/`）语义违规与空心化全面审计

依据 `AGENTS.md` §3（内置包持续开发）与 §5（不得破坏的语义边界），内置六包（`builtin`、`meta`、`build`、`attrs`、`std`、`verification`）与编译器共同构成主线交付。逐一检查 `library/` 全部源码文件后，发现以下必须直面的偏离事实：

1. **违反 `AGENTS.md` §3 关于 `?T` 与 `!E T` 不得新增 `OptionalOps` / `ErrorResultOps` 承载 Trait 的规定**：
   `AGENTS.md` §3 第 107 行明确写明：
   > *"可选类型与错误限定类型也直接使用固有实现，例如 `impl ?T where T { ... }` 和 `impl !E T where T, E { ... }`。它们的专属操作不需要新增 `OptionalOps`、`ErrorResultOps` 等承载方法的 trait；现有此类接口属于待迁移实现，不能据此要求调用方导入 trait 或通过 `.as(Trait)` 访问这些方法。"*

   然而查看现行库代码：
   - `library/builtin/types/option.fl:9-79` 依然定义着 `pub trait OptionalOps where T`，甚至在其内部第 29 行自己都不得不写成 `not self.as(OptionalOps<T>).is_some()`；
   - `library/builtin/types/result.fl:9-66` 依然定义着 `pub trait ErrorResultOps where T, E`（第 28 行写成 `not self.as(ErrorResultOps<T, E>).is_ok()`）；
   - `library/meta/data/optional.fl:6-84` 与 `library/meta/data/errors.fl` 又平行定义了 `pub trait ComptimeOptionalOps` 与 `pub trait ComptimeErrorResultOps`，并分别通过 `builtin.prelude`（`builtin/lib.fl:33-34`）和 `meta.prelude`（`meta/lib.fl:28-29`）默认注入全局作用域！（注：文件名仍沿用 `option.fl` 与 `result.fl` 易引发误解，且四套承载 Trait 均属待迁移为直接固有 `impl ?T` / `comptime impl ?T` 与 `impl !E T` / `comptime impl !E T` 的过渡债务。）
2. **违反 `AGENTS.md` §5 关于 `Tuple`（及 `meta.List`）不得用递归函数体伪造绑定的规定**：
   如 3.2 节已详述，`library/builtin/types/tuple.fl:5-7` 与 `library/meta/lib.fl:4-6` 均使用了伪造的自递归源码函数定义。
3. **`std`、`build`、`attrs` 高度空心化（大量目录仅有 `README.md` 而无一行 `.fl` 实现）**：
   - **`library/std/`**：除根目录 `library/std/lib.fl` 仅有 **10 行**（`pub use builtin.*; pub mod prelude { pub use builtin.prelude.*; }`）外，其下 **11 个子目录**（`collections`、`fmt`、`fs`、`io/reader`、`io/writer`、`mem`、`process`、`runtime`、`string`、`sync`、`time`）全部只有 `README.md`，**`.fl` 实现文件数量为 0**！连 `AGENTS.md` §5 点名要求的 `std` 中的 `String` 与 `mem` 模块均尚未落地。
   - **`library/build/`**：仅实现了 `info/{mode,package,target}.fl` 三个只读元数据查询文件；其余 `generated`、`package`、`targets`、`tasks`、`util` 5 个子目录全部只有 `README.md`，无构建任务或工程描述 API 实现。
   - **`library/attrs/`**：仅实现了 `calling_convention/constructors.fl`（`abi`）与 `staging/phase.fl`（`comptime_phase`）两个极简构造函数；其余 `compilation`、`derivation`、`effects`、`layout`、`quote_fn_template` 5 个子目录全部只有 `README.md`。
   - **`library/meta/`**：`ast`、`code`、`compilation`、`diagnostics`、`macros`、`runtime`、`types` 7 个子目录全部只有 `README.md`，无 `.fl` 源码。

---

## 第 6 章：回归 Universal 设计的目标架构蓝图 —— 真正的字节码 Comptime VM 与无特判统一类型核心

### 6.1 直面核心挑战：为什么 Universal Comptime + First-Class Type VM 极难实现，以及现行编译器为何走偏？

在给出具体重构架构前，必须客观回答一个根本问题：**为什么 `docs/` 中的设计如此简洁正交，而现有 32.8 万行编译器实现却一步步滑向了硬编码 `Tuple`、`List<Type>`、`NormalFormArgument` 与五套平行求值器的泥潭？**

这是因为将“通用图灵完备编译期字节码 VM”与“两层依赖类型系统”真正融合在静态编译器前端中，必须同时攻克传统编译器（如 `rustc` 或 `zig` 早期 Stage1 C++ 实现）曾反复踩坑的**五大硬核架构难题**：

1. **阶段循环与局部未决依赖交织（Interleaving & Bootstrapping Cycle）**：
   在普通语言里，先做完名称解析和类型检查，再生成字节码交给后端或常量求值器（如 Rust MIR `const eval`），阶段边界是单向线性的。但在 Flurry 中，类型表达式本身包含任意 `comptime fn` 调用、子句 `requires` 依赖前序参数求值、泛型实参推断又反过来依赖 `NormalForm` 头与关联类型投影——也就是说，**在当前包甚至当前函数签名尚未完全完成 Elaboration 时，字节码编译器与 VM 就必须已经能够按条目（Per-item / Per-expression）编译并执行部分代码，且能在遇到未决推断变量 `MetaId` 或未决声明契约时安全挂起（Suspend），绝不能要求先产出整包完整 IR 再启动 VM**。现行编译器因为采用整包批处理管线且树解释器依赖宿主 Rust 栈无法挂起，只能退而求其次发明 `NormalFormArgument`、`PartialStagedValue` 和 `open_functions` 语法白名单来逃避真正的交织调度。
2. **局部命令式可变状态与全局纯函数类型身份的边界隔离（Local Mutability vs. Global Referential Transparency）**：
   Flurry 允许在 `pure comptime fn` 内部声明可变局部变量 `var`、通过值引用更新接收者 `self.append(x)`、使用循环与局部闭包；但一旦该函数返回并参与构造一个 `Type` 或 `NormalForm` 参数，其输出值必须瞬间转化为**全局唯一、不可变、可高效哈希比较且绝不泄漏任何 VM 内部存储地址（`Storage` / 闭包活跃帧）的规范化值**。现行实现没有统一的驻留值池（Value Arena / Hash-Consing），只能在 `Value`（可变解释器树）和 `Term`（静态克隆树）之间反复做 $O(N)$ 全树深拷贝与重复准入校验。
3. **任意用户自定义类型的值嵌入类型项后的相等性与记忆化（Arbitrary Comptime Values in Types）**：
   当 `NormalForm` 参数可以是任意编译期类型（不仅限于标量和 `List<Type>`，还包括用户自定义泛型 `struct`、`enum`、嵌套容器乃至编译期函数身份）时，类型相等比较与纯调用缓存键构造必须有统一的结构驻留或两阶段 `Eq`/`Hash` 协议支撑。现行实现为了偷懒规避通用值驻留，直接用 `supported_input_type_with_collections_in` 封闭白名单把用户自定义 `NormalForm` 值域一刀切拒之门外，并为 `List<Type>` 单独开了 `Term::TypeListValue`。
4. **不透明 Normal Form 头下的双向推断与通用变参收集协议（Variadic & Collection Protocol Orthogonality）**：
   当 `Tuple<A, B>` 只是 `Tuple<.Es = [A, B]>` 的变参语法糖，而 `meta.List` 也只是一个普通编译期容器类型时，字面量 `[A, B]`、变参声明 `...xs: C`、实参展开 `...expr` 和泛型匹配 `decompose` 必须建立在**通用协议与统一规则**之上，而不能依赖“看见 `Tuple` 就走分支 A，看见 `meta.List<Type>` 就走分支 B”。Zig 语言在从 Stage1（C++ 树解释器，大量硬编码切片/元组特判，内存爆炸）重写到 Stage2（自举字节码 ZIR + AIR + 统一 InternPool，将所有类型、编译期值与元组/列表统一驻留为 32 位 `InternPool::Index`）的历程已经证明：**只有彻底统一类型与编译期值的底层驻留池和字节码 VM，才能一次性消灭百余处特判并获得数量级的编译速度与内存收益。**
5. **上下文代码（CMTT `[ctx |- T]`）与动态定义构建（Definition Builders）的一等公民化**：
   代码片段（`CodeValue`）和动态生成的名义类型身份（`DeclarationId`）在 VM 内部必须和其他标量/容器一样只是一等寄存器值句柄，使生成代码的函数无需脱离主 VM 另建一套语法级解释器（如现行 12 个文件的 `cmtt/generators/*`）。

下面给出解决这五大难题的完整目标架构设计。

---

### 6.2 真正的寄存器字节码虚拟机架构（`comptime_compiler` + `comptime_vm`）

应当立即激活空置的 `compiler/comptime_compiler` crate，并将现行混杂了运行时 IIR 析构模拟的 `comptime_interpretor` 重构为纯粹、确定性、基于堆分配栈帧与扁平寄存器的 **`comptime_vm`**（同时保留精简的运行时 IIR 参考模拟器作为独立测试工具，彻底解除对编译期主引擎的污染）。

#### 6.2.1 字节码模块与紧凑寄存器指令集（Register-Based Bytecode ISA）

相比栈式字节码，**定长 32 位/64 位指令字的寄存器字节码（类似 Lua 5.4 / Zig ZIR / Cranelift 风格虚拟寄存器）**天然契合已做过局部类型精化的 NIR，能够大幅减少 `Push`/`Pop`/`Dup` 指令分派次数（直接把解释器主循环分派开销降低 60% 以上）：

1. **`BytecodeFunction` 编译产物结构**（按 `(DeclarationId, SpecializationKey)` 由 Query 数据库按需编译并持久化缓存）：
   - `num_registers: u16`：静态分配好的虚拟寄存器总数（彻底取代现行 `Environment::Slots` 的运行时 `LocalId` 偏移猜测与 `Sparse(BTreeMap)` 退化！每个局部变量、参数和临时表达式在编译为字节码时即确定唯一的 `Reg(u16)` 下标）；
   - `instructions: Box<[Instruction]>`：连续紧凑线性指令数组，天然具备极佳的 CPU L1 指令缓存局部性；
   - `constants: Box<[InternedValId]>`：指向全局驻留池的常量表（类型常量、大整数、符号、字符串、函数身份）；
   - `source_map: Box<[(u32, SourceRange)]>`：旁路压缩行号表（正常执行路径完全不触碰 `SourceRange`，仅在报错或诊断追踪时二分查找，消除现行每个 AST 节点携带并传递 `SourceRange` 的开销）；
   - `effect_tables: Box<[HandlerTableEntry]>`：结构化效应处理器异常/代数效应跳转表。

2. **正交精简的五类核心指令族（彻底终结 80+ `nir::ExprKind` 业务节点膨胀）**：
   - **数据移动与标量运算指令**：`LoadConst(dst, const_idx)`、`Move(dst, src)`、`IntBinOp(op, dst, lhs, rhs)`、`FloatBinOp(op, dst, lhs, rhs)`、`BitVecOp(...)`、`Cmp(...)`；
   - **结构化控制流跳转指令**：`Jump(pc_offset)`、`JumpIfTrue(cond_reg, pc_offset)`、`JumpIfFalse(cond_reg, pc_offset)`、`SwitchTag(scrutinee_reg, table_idx)`、`Return(src_reg)`——所有 `if`、`when`、`match`、`loop`、`break`、`continue`、`and`/`or` 短路在 `comptime_compiler` 阶段一次性降级为平面 PC 偏移跳转，**彻底废除树解释器中每步都要解包的 `Flow::{Return, Break, Continue}` 枚举冒泡**；
   - **原生值引用（Value-Reference）存储指令（彻底无源级指针）**：
     - 寄存器中直接存放不可变值 `VmVal`；当局部变量声明为 `var` 或被作为编译期方法 `self` 接收者传递时，`AllocSlot(dst_slot_reg, init_val_reg)` 在 VM 的 `SlotArena` 中分配一个受控可变槽 `SlotId(u32)`；
     - `ProjectRef(dst_ref_reg, base_ref_reg, field_idx)` 生成带路径的值引用句柄 `ValRef { slot: SlotId, path: SmallVec<[u32; 4]>, allow_rebind: bool }`；
     - `LoadRef(dst_val_reg, ref_reg)` 读取当前快照；`StoreRef(ref_reg, new_val_reg)` 沿路径原地做写时复制（COW）更新——**全过程不暴露任何源语言 `*T` 指针类型，不触发任何 Runtime `Copy`/`Drop` 证明**；
   - **通用聚合构造与持久化容器指令**：
     - `MakeAggregate(dst, type_id, tag, start_reg, count)`：统一构造任意 `struct`、`enum` 变体、元组、匿名记录、可选值与错误结果；
     - `ExtractField(dst, src, index)` / `ReadTag(dst, src)`：统一投影与判别；
     - `ListCreate`、`ListLen`、`ListGet`、`ListAppendInPlace(ref_reg, elem_reg)`、`ListConcat(dst, lhs, rhs)`：底层容器采用**持久化分段向量（Persistent Chunked Vector / RRB-Tree，32 路分支）**，`concat` 为 $O(\log N)$，`append` 通过 `Arc::make_mut` 引用计数唯一性检测实现**真正的均摊 $O(1)$ 原地追加**，同时旧快照因共享未修改子树而天然保持不可变！不再需要 `list_operations.rs` 里那三个脆弱丑陋的 AST 形状匹配函数！
   - **一等调用、效应与宿主编译器查询指令**：
     - `Call(dst, callee_reg, arg_base, arg_count)` / `TailCall(...)`（原生支持尾调用消除，进一步节省帧开销）；
     - `HostIntrinsic(dst, intrinsic_id, arg_base, arg_count)`：**所有**编译期内置能力（类型构造 `MakeNormalFormType` / `MakeFunctionType` / `MakeBitVecType`、反射查询、`Object` 读写、定义构建 `PublishDefinition`、Trait/PTC 查询、CMTT 代码拼接）全部收敛为统一的 `HostIntrinsic` 调用表，每个内置操作都具有标准的 Flurry 多态函数签名，可以作为一等函数值自由赋给 `pub const` 或作为高阶回调传递；
     - `EffectPerform` / `EffectPushHandler` / `EffectPopHandler` / `EffectResume`：基于显式堆帧切片（Delimited Frame Slice）实现代数效应。

#### 6.2.2 堆分配可挂起栈帧（Heap-Allocated Resumable Frames）与协程化 Elaboration 交织

在 `comptime_vm` 中，整个虚拟机执行状态是一个完全脱离宿主 Rust 调用栈的纯堆数据结构：

```rust
pub struct VmState {
    frames: Vec<CallFrame>,        // 堆上显式调用栈，支持数千层递归而不占用宿主线程栈
    registers: Vec<VmVal>,         // 所有活跃帧共享的一维连续寄存器栈（按 frame.reg_base 切片访问）
    slots: Vec<VmVal>,             // 仅本次调用局部存活的可变值引用槽（SlotArena）
    fuel: u64,                     // 剩余精确指令步数预算
    max_call_depth: u32,           // 可配置逻辑递归上限（如 4096，而非受迫于宿主栈的 128）
}

pub struct CallFrame {
    bytecode: Arc<BytecodeFunction>,
    pc: u32,
    reg_base: u32,
    return_dst: u16,
}

pub enum VmStepOutcome {
    Completed(InternedValId),
    YieldedOnDependency(WaitTicket), // 遇到未决推断变量或未完成声明时零损挂起！
    Fault(VmFault),
}
```

请看这套状态机带来的**质变**：
1. **宿主栈占用恒定 $O(1)$**：主执行循环只是一个平面的 `loop { let inst = frame.bytecode.instructions[frame.pc]; frame.pc += 1; match inst { ... } }`。目标程序递归 2,000 层也只是往 `frames: Vec<CallFrame>` 里 `push` 2,000 个 24 字节的小结构体（不到 48 KB 堆内存），彻底告别宿主线程栈溢出崩溃与 `depth >= 128` 枷锁。
2. **原生支持在 Elaboration 未决依赖上挂起与恢复（Yield & Resume）**：
   当某条 `HostIntrinsic`（例如查询关联类型、检查某开放契约或读取某常量的类型）发现目标依赖尚处于 `Waiting(WaitTicket)` 状态时：
   - VM 只需把 `frame.pc -= 1` 回退到当前指令，直接返回 `VmStepOutcome::YieldedOnDependency(ticket)`，并将这整个轻量级 `VmState` 挂入局部 `Goal` 调度器的等待队列；
   - 当 Elaboration 解决了该 `WaitTicket` 对应的元变量或前置签名后，调度器重新调用 `vm_state.resume(host_ctx)`，**从刚才暂停的那条字节码指令原地继续往下执行**！之前已完成的所有计算和局部槽状态完好无损。
3. **启动调用的固定开销从 $O(|\text{Package}|)$ 降至 $O(1)$**：
   VM 通过只读 trait 接口 `HostQueryContext` 按需向编译器的增量 Query 数据库查询已编译字节码和 Trait 分派结果，**彻底废除现行 `Interpreter::with_assumptions` 每次调用前扫描全包重建十几个 `BTreeMap`/`HashMap` 的 600 行建表逻辑**。

---

### 6.3 统一的 `InternPool`（类型与不可变编译期值合一驻留池）与彻底拔除 `Tuple` / `meta.List<Type>` 特判

要让 Flurry 的类型系统与编译期计算真正实现 Universal 正交性，最核心的数据结构基石是：**把现行悬空未用的 `TypeInterner` / `TypeCore` / `TypeRef` 升级为全编译器唯一共享的 `InternPool`，将所有类型核心与所有冻结不可变编译期值统一驻留为紧凑的 32 位句柄（`InternId(u32)` / `TypeRef`）**。

#### 6.3.1 统一驻留池消除 `Value` 与 `Term` 的双轨重复校验

在 `InternPool` 架构下：
- **每个驻留条目在入池时一次性完成良构性校验、作用域深度计算、是否含运行时洞（`has_runtime_holes`）、是否含抽象刚性参数（`has_rigids`）等元数据摘要位（Summary Flags）计算**；
- 一旦驻留为 `InternId(u32)`：
  - **克隆开销为 $O(1)$**（复制一个 `u32`）；
  - **结构相等比较与哈希开销为 $O(1)$**（直接比较 `u32 == u32`）；
  - **准入与不可变性检验开销为 $O(1)$**（直接读取池条目的 `SummaryFlags` 位掩码，**彻底消灭现行 `scoped_copy_work_with_evidence`、`validate_immutable_input`、`into_scoped_term` 在每次函数调用和每次列表追加时的 $O(N)$ 全树重复扫描**！）；
  - VM 寄存器 `VmVal` 对于任何不可变数据（包括 `Type`、标量、不可变结构体、不可变 `List<T>`）可以直接持有 `VmVal::Interned(InternId)`！只有当代码真正对某个容器做局部修改或构造新复合值时，才分配瞬态结构并在函数返回/跨阶段冻结边界以增量方式（仅针对尚未入池的新节点）驻留回 `InternPool`。
- 对于含运行时依赖的类型，严格落地 `docs/compilation/runtime-dependent-types.md` 规定的两层结构：
  - `TypeCoreId(u32)` 驻留抽离了具体运行时身份的 `(HoleTelescope, BodyId)`；
  - 所有表达式、签名与推断上下文统一传递轻量的 `TypeRef { core: TypeCoreId, subst: SubstId }`，并在函数边界与布局/析构层配套生成显式的 `EnvironmentPlan: BTreeMap<RuntimeId, AccessPath>`。

#### 6.3.2 六步彻底根除 `Tuple` 与 `meta.List<Type>` 的全链路特判

建立在 `InternPool` 与 `comptime_vm` 之上，我们可以把第 3 章揭露的所有硬编码特判连根拔除，恢复 100% 通用性：

1. **内置符号赋予一等函数签名，恢复标准库集中常量绑定**：
   - 在编译器内置符号表中，直接为 `.Tuple'builtin` 注册一等类型签名 `pure comptime fn<...Es: meta.List<Type>> -> Type`（标记为内置不透明 Normal Form 头），为 `.List'builtin` 注册 `pure comptime fn<T: Type> -> Type`，为 `.BitVec'builtin` 注册 `pure comptime fn<n: Integer> -> Type`（带前置约束 `n >= 0`），并为全部 32 个编译期原语（`list_length`、`object_get`、`struct_field_types` 等）赋予精确的一等多态 `comptime fn` 类型签名；
   - 标准库 `library/builtin/types/tuple.fl` 立即改为符合 `AGENTS.md` §5 规范的一行集中绑定：
     ```flurry
     pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;
     ```
   - `library/meta/lib.fl` 同步改为：
     ```flurry
     pub const List: pure comptime fn<T: Type> -> Type = .List'builtin;
     ```
   - **彻底删除自递归伪函数体，彻底删除 `builtin_bindings.rs:54` 的 `H::TyPlaceholder` 无类型后门！**

2. **清理 `nir::Term` 中的特权变体与 `NominalValue` 偷渡编码**：
   - 从类型核心表示中**移除** `Term::Tuple`、`Term::TypeListValue`、`Term::TypeListConcat`；
   - 所有 Normal Form 类型应用（包含 `Tuple<.Es = Es>`、`meta.List<T>`、符号位宽 `BitVec<N>` 以及任意用户定义的 `MyNF<Args...>`）**统一使用唯一的 `TermNode::NormalForm { head: CallableId, args: SliceId<InternId> }`**！
   - 所有冻结的编译期容器值（无论是 `meta.List<Type>`、`meta.List<Integer>`、`meta.List<List<Type>>` 还是用户自定义容器）统一使用正交的值节点：
     - `ValNode::Sequence { ty: TypeRef, elements: SliceId<InternId> }`（或符号拼接残余 `ValNode::PureCallResidual { callee, args }`）；
     - `ValNode::Product { ty: TypeRef, variant: Option<u32>, fields: SliceId<InternId> }`（统一承载元组值、匿名记录值、名义结构体值与枚举值）；
     - `ValNode::Object { entries: SliceId<(Option<SymbolId>, TypeRef, InternId)> }`（给 `Object` 正名，终结往 `NominalValue` 里偷渡的历史）。
   - 仅在后端布局计算与元组语法糖构造/解构处提供只读辅助视图函数 `as_tuple_elements(pool, ty) -> Option<&[InternId]>`（检查 `head == builtin_tuple_id` 并读取其唯一列表参数的元素切片），绝不改变或替换其 Normal Form 类型身份。

3. **废除 `nir::normal_forms::Role::{Tuple, TypeList}` 与 `supported_input_type` 封闭白名单**：
   - 删除 `Role` 枚举！所有 Normal Form 头在类型系统中地位完全平等；
   - 将 `supported_input_type_with_collections_in` 的硬编码白名单替换为**开放的编译期值域判定规则**：任何类型为合法编译期可驻留值域（包括**任意**其它 `NormalForm` 类型构造器产出的编译期值类型、任意编译期结构体/枚举、不可变函数身份）均合法准入，恢复 Normal Form 之间的任意高阶组合能力。

4. **废除第二套迷你 AST `NormalFormArgument` 与裸指针地址键 `input as *const A as usize`**：
   - NF 头或泛型名义类型的参数应用在前端**就是一次遵循完全相同 `route_arguments` 参数路由规则的普通函数调用准备**！
   - 位置实参、具名实参（如 `Tuple<.Es = Es>`）、默认参数、变参收集（`...xs: Collection`）与实参展开（`...packet`）全部走**唯一一套**通用调用绑定器（`CallBinder`）；
   - 当后序参数的类型依赖前序参数求值且后序参数包含上下文敏感字面量（如 `42`、`[a, b]`、`(x, y)`）时，由局部 `Goal` 调度器在前序参数通过 `comptime_vm` 算出目标类型 `T` 后，直接唤醒后序参数在预期类型 `Some(T)` 下执行标准 `elaborate_expr`！既不需要克隆一套残缺的 `NormalFormArgument` 迷你语法树，更不需要把宿主内存裸指针强转为 `usize` 当字典键。

5. **统一列表字面量协议（`FromListLiteral`）与通用变参收集协议**：
   - 将 8 处分散硬编码在 `protocols.meta_list` 上的 `H::List(items)` 收敛到唯一的表达式精化入口：
     - 若存在预期类型 `ExpectedTy`，通过编译期/运行期两阶段字面量构造协议（或内置 `meta.List` 实现的该协议）提取元素预期类型 `ElemTy` 并构造目标集合——未来 `std.Array<T, N>`、`std.Vec<T>` 或用户自定义容器只需实现同一协议即可原生使用 `[a, b, c]` 字面量；
     - 若无外层预期类型（`expected == None`）但元素非空且可合一为共同类型 `T`，支持按默认规则合成或挂起等待上下文。
   - 变参形参 `...xs: C` 不再锁死 `C` 必须是 `meta.List<Type>`，而是对任何支持编译期/运行期变参收集协议的容器类型 `C` 通用生效。

6. **向所有 Normal Form 头公平开放 `matching::decompose` 候选提议**：
   - 在 `compiler/type_resolution/src/matching.rs:508-536` 中，删除 `&& (context.is_tuple_head(*a) || context.is_list_inference_head(*a))` 与单参数限制 `([left], [right])`！
   - 对**任意相同头 `a == b` 且参数个数相等的 `NormalForm`**，按位递归调用 `decompose` 提议语法候选替换，同时继续保留外层原始 `Equal(NormalForm(a, left), NormalForm(b, right))` 作为必须由 PTC 验证的 Obligation：
     - 若头函数对所提议实参确实满足等式，Obligation 自然通过，用户自定义 `MyVec<T, N>` 获得与内置 `Tuple`、`meta.List` 完全一致的一等类型推断体验；
     - 若遇到非单射头且存在不等价歧义，未经证明的候选不会绕过 Obligation 校验，健全性（Soundness）丝毫无损。


---

## 第 7 章：工程收敛与纵向演进路线图 —— 调度器统一、内存/PTC 补齐、内置包正交化与分阶段迁移计划

将上述字节码 `comptime_vm` 与统一 `InternPool` 落地到当前已达 **67.28 万行 Rust 代码**（其中 32.89 万行实现、34.39 万行测试）的 `luna` 工作区中，绝不能采用“另起炉灶重写整个编译器”的激进断代方式，也不能容忍在保留旧五套树遍历器的同时再叠加上“第六套求值器”。本章给出将外围子系统（Elaboration 调度与增量查询、Comptime 值引用内存模型与 PTC 理论求解器、CMTT 与六大内置包）全面收敛至正交内核的工程方案，并制定保护现有回归测试资产的**六阶段（Phase 0 – Phase 5）纵向替换路线图**。

### 7.1 收敛五套平行检查器/求值器：单一双向 Elaborator + 局部 `Goal` 调度器 + 全管线增量 Query 图

#### 7.1.1 用单一双向 Elaborator + 局部 `Goal`/`WaitTicket` 调度器终结“五头分裂”

在第 5.1 节中我们看到，现行 `compiler/elaboration` 之所以演化出主 `Checker`、`open_functions.rs`、`cmtt/generators/*`、`constants/observations.rs`（`PartialStagedValue`）与 `normal/known_patterns.rs` 五套彼此割裂的迷你求值/检查循环，根本原因在于缺少统一的**细粒度挂起票据（`WaitTicket`）与局部目标调度队列（`LocalGoalScheduler`）**。

在回归 `docs/comptime/scheduling.md` 与 `docs/compilation/pipeline.md` 的目标架构中，五套特设循环应彻底合并为**唯一一套双向精化器（Bidirectional Elaborator）**，其与 `comptime_vm`、类型合一器（Unifier）及 PTC 求解器通过统一的 `Goal` 状态机协作：

```rust
/// 局部或跨条目精化调度的最小挂起原因（WaitTicket）
pub enum WaitTicket {
    /// 等待另一个声明（常量、函数签名、关联类型、NormalForm 头签名）完成头部精化
    ItemSignature(DefId),
    /// 等待某个纯编译期调用或常量体在 comptime_vm 中产出驻留值 InternId
    ComptimeEval(EvalKey),
    /// 等待某个活跃类型/值推断元变量 ?M 获得具体约束（例如推迟上下文敏感字面量 [a, b] 或 .Variant）
    InferMetaVar(InferVarId),
    /// 等待 Trait / Capability 实现候选消歧完成
    TraitResolution(TraitGoalId),
    /// 等待 PTC 命题约束求解器证成或反驳某个类型等式/精化谓词
    PtcObligation(ObligationId),
}

pub enum GoalState {
    Runnable,
    Suspended(WaitTicket),
    Completed(StabilizedArtifactId),
    Failed(DiagnosticId),
}
```

这一统一调度模型直接消灭了四套冗余旁路代码：
1. **消灭 `constants/observations.rs`（`PartialStagedValue`）与 `normal/known_patterns.rs`**：常量初始化器、枚举判别值、`where`/`requires` 子句中的纯表达式不再需要任何手工 AST 常量折叠器；Elaborator 将表达式编译为微型字节码块并提交 `EvalKey` 给 `comptime_vm`，若依赖未就绪的外部常量则自然收到 `WaitTicket::ComptimeEval` 并挂起当前 `Goal`；
2. **消灭 `open_functions.rs` 的封闭白名单 `describable_open_type`**：带 `Any` / `any` 形参或 `defer` 返回类型的渐进依赖函数在定义处仅完成词法作用域绑定与与具体实参无关的前置合法性检查，产出参数化的 `OpenFunctionTemplate`；在调用处确定编译期实参 `InternId` 后，直接向同一套 Elaborator 派发带实参绑定的实例化 `Goal(DefId, Box<[InternId]>)`，无需任何语法子集白名单即可支持任意类型级控制流与任意 Normal Form 组合；
3. **消灭 `cmtt/generators/*` 的独立 AST 重扫**：`quote { ... }` 块在定义点由同一套 Elaborator 在 `StageMode::Quoted(depth)` 模式下做名称解析与外层 `splice`（`$expr`）类型检查，展开点直接将拼接后的 HIR 片段送回同一套 Elaborator 精化；
4. **严格遵守冻结边界铁律（`AGENTS.md` §5）**：调度器在将任何 `Goal` 标记为 `Completed` 并写入全局缓存前，必须通过 `ArtifactStabilizer` 校验——**只允许冻结稳定的 IIR 残余、字节码 `Chunk`、不可变驻留值 `InternId` 与已闭合的 PTC 契约（`StabilizedContract`），严禁将活跃推断变量（`InferVarId`）、挂起等待队列（Waiters）或未提交的候选回溯事务（Candidate Transactions）泄漏进缓存**。一旦检测到残余未决 `InferVarId`，立即报告明确的欠约束诊断（Under-constrained Inference Error）。

#### 7.1.2 打通 HIR 之后的 Salsa / `middle::Db` 增量依赖图与 Early Cutoff

现行 `compiler/luna/src/invocation.rs` 在 HIR 阶段之后抛弃了 `compiler/query`（Salsa 数据库），退化为每次编译克隆整棵 `hir::Package` 的批处理过程。在引入 `InternPool`（所有类型与编译期值皆为 32 位 `InternId`）与纯字节码 `comptime_vm` 后，Salsa 增量查询图可以顺畅地从源码一路贯通至 `IIR` 与字节码缓存：

- **细粒度条目级 Query 契约（废除整包 `hir::Package` 克隆）**：
  - `db.item_header_sig(def_id: DefId) -> Arc<StabilizedSignature>`：仅计算函数/类型构造器/结构体/Trait 的头部签名与 `where`/`requires` 契约；当用户在某个函数体内修改实现代码而未改动签名时，下游依赖方因 `StabilizedSignature`（内部由 `InternId` 构成）相等触发 **Salsa Early Cutoff（早期截断）**，零重编下游模块！
  - `db.item_comptime_bytecode(def_id: DefId) -> Arc<BytecodeChunk>`：按需将单个 `comptime fn` 或纯函数降级并编译为寄存器字节码，仅在首次被编译期求值触达时触发编译（Lazy Compilation），彻底终结现行 `Interpreter::with_assumptions` 每次调用全包扫描 `nir::Package` 重建哈希表的 $O(|\text{Package}|)$ 开销。
  - `db.eval_pure_comptime(key: PureCallKey) -> Result<InternId, ComptimeDiag>`：其中 `PureCallKey = (DefId, SmallVec<[InternId; 4]>)`。由于纯编译期函数不拥有跨调用可变全局状态且所有实参与返回值均驻留在 `InternPool` 中，Salsa 自动记录该次 VM 执行过程中读取过的所有 `item_header_sig` / `item_comptime_bytecode` / 反射元数据查询作为细粒度依赖边！**彻底取代现行 `comptime_executor::Cache::set_scope` 粗暴清空整张缓存表（`self.entries.clear()`）的伪缓存机制**。
  - **模板特化与 `#[derive]` 按条目增量生成**：废除 `elaboration/src/templates.rs` 与 `derivation.rs` 克隆并变异整包 `hir::Package` 的做法，改为在数据库中分配虚拟派生的 `DefId::Synthetic(OriginDefId, InternId)`，按需生成对应单条目的 HIR/IIR 并纳入统一增量失效追踪。

---

### 7.2 Comptime 内存模型收官、符号化 `BitVec<N>` 升级与 PTC 19 原子 / 理论求解器补齐路径

#### 7.2.1 彻底清除残存 Comptime 指针体系，落地纯净的值引用（Value-Reference）位置投影语义

`AGENTS.md` §5 与 `docs/comptime/limits.md` 明确规定：**“comptime 没有指针；comptime 方法的 `self` 使用值引用语义，不得用 `*self`、`*List<T>`、`.ref` 或 `.*` 模拟接收者及其更新。解释器内部可以引用存储，但不能把内部表示暴露为 comptime 指针类型或操作……也不能要求 runtime `Copy`／`Clone` 来支持 comptime 值引用。”**

在新的 `comptime_vm` 与前端检查中，必须执行以下三项外科手术以彻底清零残存技术债：
1. **前端阶段隔离阻断源级指针进入 Comptime**：在双向 Elaborator 的阶段守卫（Stage Guard）中，凡处于 `Stage::Comptime` 上下文（包括 `comptime fn` 签名与函数体、`comptime` 块、类型表达式与编译期常量），一旦出现指针类型构造 `*T` / `*mut T`、取址后缀 `.ref` 或解引用后缀 `.*`，立即给出清晰的阶段违规诊断（指引用户直接传值或使用编译期方法的值引用 `self`）；
2. **VM 内部以 `PlaceProj`（位置路径投影）实现零拷贝值引用更新，彻底删除 `PointerValue`**：
   - 删除 `comptime_interpretor/src/values.rs` 中的 `Value::Pointer(PointerValue)` 以及 `nir::ExprKind::{ReadPointer, WritePointer}` 在编译期求值器中的全部入口；
   - 在寄存器 VM 中，编译期方法接收者 `self`（例如 `xs.push(elem)` 或 `builder.add_field(...)`）编译为指令层面的**受控位置句柄 `VmSlot::PlaceRef { frame_idx: u32, base_reg: u16, path: SmallVec<[PlaceElem; 4]> }`**（其中 `PlaceElem` 为 `Field(u16)` 或 `Index(usize)`）。该 `PlaceRef` 仅由编译器为方法接收者 `self` 及左值嵌套字段赋值（如 `self.inner.count += 1`）在字节码内部生成，**绝不对应任何源级 Flurry `Type`**，也绝不能被存入结构体字段、逃逸出当前调用栈帧或通过反射观测到；
   - 当对持久化集合（如 `PersistentVec`）或名义结构体执行原地字段写回时，VM 沿 `PlaceRef` 定位到宿主调用帧寄存器槽并以 `Arc::make_mut`（写时复制 COW：引用计数为 1 时原地 $O(1)$ 更新，共享时仅克隆受影响路径节点）写回新值；
3. **斩断 `luna/src/invocation.rs:156-193` 中 Comptime VM 对 Runtime `Copy`/`Drop` 的反向耦合**：编译期值的赋值、传参、槽位覆写与作用域退出完全由 VM 自身的不可变驻留值 + COW 引用计数管理，**不再查询运行时的 `type_is_copy` 或 `value_needs_drop`**。只有当某个编译期类型定义自身显式实现了编译期阶段的资源协议，或编译期计算产出的常量被物化（Materialize）嵌入到运行时代码段时，才对物化后的运行时类型执行 `Once` / 仿射移动与清理检查。

#### 7.2.2 将 `BitVec` 从 `Primitive::BitVec(usize)` 升级为一等符号化 `NormalForm`

为彻底解决第 4.3 节揭示的“泛型位宽 `fn zero_ext<N: usize, M: usize>(x: BitVec<N>) -> BitVec<N + M>` 无法表达”的硬伤：
- **从 `nir::Primitive` 中移除硬编码常数字段 `BitVec(usize)`**；
- 在集中绑定层 `library/builtin/types/bitvec.fl` 建立标准绑定：`pub const BitVec: pure comptime fn(width: usize) -> Type = .BitVec'builtin;`，使其在 `InternPool` 中统一表示为 `TypeCore::NormalForm { head: DefId(builtin.BitVec), args: [width_id] }`：
  - 当 `width_id` 为具体字面量 `InternData::Int(64)` 时，布局计算器与 LLVM 后端（`materialization` / `codegen`）直接读取位宽 `64` 并映射为 LLVM `i64`（或任意精度 `iN`，如 `i24`、`i256`）；
  - 当 `width_id` 在泛型函数检查期为符号项 `Symbolic(N + M)` 时，PTC 求解器直接利用线性算术公理校验 `requires N > 0`、`width(concat(a, b)) == N + M` 以及位切片边界 `hi < N and lo <= hi`；待单态化/实例化阶段代入具体 `N, M` 后，经 `InternPool` 归约自动收敛为具体 `BitVec(concrete_w)`；
- 严格落实 `AGENTS.md` §5 的三分离检查契约：**`BitVec` 值运算**（纯位级算术与逻辑）、**位置写回（Bit-slice Place Writeback，如 `reg.bits(4..8) = mask` 的读-改-写原子位置语义）** 与 **`unsafe` 跨布局构造/重解释（`transmute` / 字节序视图）** 分别建模与校验，且在优化符号 `Unknown` 位状态时完整保留输入求值顺序与 `Once` 资源消费契约。

#### 7.2.3 `compiler/ptc` 从 4 原子差分逻辑向 19 原子模块化理论组合（DPLL(T) / Nelson-Oppen）演进

针对第 4.5 节指出的“`docs/type/propositional-constraints/atoms.md` 规定 19 类规范原子与 11 个理论求解器，而 `compiler/ptc` 仅实现 4 类原子与 `x - y <= c` 差分逻辑”的巨大鸿沟，应按**模块化理论插件架构（Modular Theory Combination）**分三梯队补齐，且**严禁在 PTC 中掺入程序内存状态、指针别名或资源所有权推理**（恪守 `AGENTS.md` §5 “PTC 只处理类型命题；程序状态、内存与资源规格由程序验证层负责”的边界）：

| 演进梯队 | 覆盖 `docs/` 规范原子编号 | 核心理论求解器算法升级 | 解锁的关键语言与标准库能力 |
|---|---|---|---|
| **第一梯队：等式闭合与完整线性算术** | `A01`–`A06`（`TypeEq`, `ValEq`, `Subtype`, `IntLt/Le`, `LinArith`, `BitVecWidth`） | 1. 基于 `InternId` 的 **E-graph / Congruence Closure（EUF 同余闭包）**：天然支持*任意*用户自定义 `NormalForm(head, args)` 的同余推理（$x_i = y_i \implies f(\vec{x}) = f(\vec{y})$），无需任何 `Tuple` 特权；<br>2. 将 Bellman-Ford 差分图升级为 **Simplex / Omega 完整线性整数算术（LIA）**，支持 `A + B == C`、`2 * N`、常量整除与模约束。 | `BitVec<N + M>`、`Array<T, N + M>` 拼接、步长/分块矩阵维度证明、消除 `matching.rs` 中用户自定义 NF 的推断歧视。 |
| **第二梯队：有限序列/列表与代数数据类型理论** | `A07`–`A13`（`ListLen`, `ListElemAt`, `ListPrefix/Concat`, `EnumVariant`, `BooleanProp`, `TraitSat`） | 1. **有限序列理论（Theory of Finite Sequences/Lists）**：公理化 `len([]) == 0`、`len(xs.append(x)) == len(xs) + 1`、`len(concat(xs, ys)) == len(xs) + len(ys)` 及索引读写消解，面向通用 `meta.List<T>` 而非特判 `TypeList`；<br>2. **ADT 构造器单射性与不相交性（Constructor Injectivity & Disjointness）** + 受控 CNF/DPLL 布尔析取分支（处理 `requires T == f32 or T == f64`）。 | 变参元组/异构HList索引证明、`builtin.math` 浮点族 `T == f32 or T == f64` 约束精确消解、依赖模式匹配分支不可达剪枝。 |
| **第三梯队：结构反射/布局公理与运行时依赖 `EnvironmentPlan`** | `A14`–`A19`（`FieldSet`, `LayoutSize/Align`, `PureFnContract`, `RuntimeWitness`） | 1. **结构与布局理论**：对接 `TypeInterner` 与布局引擎，求解编译期已知或半具象类型的 `size_of(T)`、`align_of(T)` 与字段投影存在性；<br>2. **运行时依赖类型 `EnvironmentPlan` 提取器**：对 `TypeRef { core, captures }` 中的运行时孔洞生成精确的捕获槽位映射与进入作用域时的前置断言证人（Witness）。 | 安全零拷贝序列化库、`std.mem` 对齐分配契约、完整的运行时依赖切片 `Slice<T, n>` 与依赖模式解构 `let Box<T, k>(v) = b`。 |

---

### 7.3 CMTT 完备化与内置六包（`library/`）正交化迁移规划

#### 7.3.1 解除 CMTT `quote` 局部动态 `Type` 阻塞，补齐完整反射与直接式声明构建器

在拥有统一 `InternPool` 与寄存器字节码 `comptime_vm` 后，第 5.4 节列出的 CMTT（Contextual Modal Type Theory，`docs/cmtt/index.md`）与元编程瓶颈将迎刃而解：
1. **以一等 `SpliceValue(InternId)` 解除 `quote` 块内局部计算动态 `Type` 的硬报错**：
   - 现行 `elaboration/src/cmtt/quotes.rs:423-444` 之所以拒绝把 `comptime` 函数局部变量计算出的动态 `Type` 拼入 `quote` 代码模板，是因为旧生成器试图把拼接结果反向还原成源码级文本符号路径（若该类型是匿名 `Tuple`、局部 `BuildStruct` 产物或复杂 `NormalForm` 实例，根本不存在全局路径名）；
   - 在新架构下，被引号包裹的 HIR 模板直接持有 **`HirTyKind::SplicedInterned(InternId)`**（以及对编译期常量值的 `HirExprKind::SplicedInterned(InternId)`）！由于 `InternId` 在当前编译会话的 `InternPool` 中具有全局唯一且确定性的语义身份，展开后的 HIR 在送交双向 Elaborator 时无需任何“反解析回标识符”的过程即可直接获得精确的 `TypeRef`；同时严格恪守 `AGENTS.md` §5 铁律——**`quote fn` 不属于 `comptime fn`，其普通运行时实参在调用点仍按正常求值策略求值一次，仅通过卫生绑定（Hygienic Let-Binding）拼入生成代码中，绝不发生重复求值或编译期误求值**。
2. **将 `BuildStruct` / `BuildEnum` 从回调闭包妥协式 API 升级为直接式编译期构建器**：
   - 借助 7.2.1 节的值引用 `PlaceRef` 语义，用户可以像操作普通可变编译期对象一样按循环动态添加字段与变体：
     ```flurry
     pub comptime fn MakeRecord(fields: meta.List<FieldSpec>) -> Type {
         var builder = meta.BuildStruct.new("GeneratedRecord");
         for spec in fields {
             builder.add_field(spec.name, spec.ty);
         }
         return builder.finish();
     }
     ```
   - `builder.finish()` 通过 VM 的 `HostIntrinsic::FinishNominalType` 在 `InternPool` 中注册新鲜但具备确定性内容哈希/调用点身份的名义 `DefId` 与字段表，立刻返回一等 `Type`（`InternId`），彻底告别回调闭包限制。
3. **补齐 `meta.reflection` 与分阶段宏/属性钩子**：在现有 7 个结构查询原语之上，通过同一张 `HostIntrinsic` 表补齐函数签名反射（`fn_params_of`、`fn_return_type_of`、`fn_capabilities_of`）、Trait 协议成员反射（`trait_methods_of`、`impls_of`）、精确布局查询（`size_of`、`align_of`、`offset_of`）以及受控的声明级属性变换钩子（Attribute Macros）。

#### 7.3.2 六大内置包（`builtin`、`meta`、`build`、`attrs`、`std`、`verification`）语义合规迁移清单

依据 `AGENTS.md` §3（内置包持续开发）与 §5（不得破坏的语义边界），内置包绝不是编译器完成后的附属品，而是与编译器共同构成 Flurry 主线交付的一等公民。针对第 5.5 节审计出的库层违规与空心化现状，制定以下强制对齐清单：

1. **废除 `OptionalOps` / `ErrorResultOps` / `ComptimeOptionalOps` / `ComptimeErrorResultOps` 承载 Trait，回归 `?T` 与 `!E T` 固有实现**：
   - 现行 `library/builtin/optional.fl` 与 `library/builtin/result.fl` 要求通过扩展承载 Trait 挂载 `.is_some()`、`.unwrap_or()` 等方法并为编译期版本另立 Trait，直接违反 `AGENTS.md` §3 最新确认规则（*“可选类型与错误限定类型也直接使用固有实现，例如 `impl ?T where T { ... }` 和 `impl !E T where T, E { ... }`。它们的专属操作不需要新增 `OptionalOps`、`ErrorResultOps` 等承载方法的 trait；两阶段保留相同方法名，不添加 `comptime_` 前缀”*）；
   - 在编译器固有方法查找表（`InherentImplRegistry`）中正式放通内置六包对 `?T`、`!E T`、标量、指针、`str`、`BitVec<N>`、`Tuple` 等全部编译器 builtin 类型的固有 `impl` 与 Trait `impl`（豁免孤儿规则，保留重复/冲突实现检查），并将可选类型与错误限定类型的核心方法直接迁移至 `impl ?T where T` 与 `impl !E T where T, E` 中，确保调用方无需导入任何额外承载 Trait、也无需写 `.as(OptionalOps)` 即可直接调用，同时绝不引入任何名为 `Option` 或 `Result` 的标准库枚举。
2. **收拢全部 `.symbol'builtin` 至集中绑定层，清零伪递归源码体与双冒号路径**：
   - 将 `library/builtin/types/tuple.fl` 与 `library/meta/lib.fl` 中的无限自递归假函数体分别替换为集中绑定层的唯一合法声明：
     ```flurry
     -- library/builtin/types/tuple.fl
     pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;

     -- library/meta/lib.fl
     pub const List: pure comptime fn(T: Type) -> Type = .List'builtin;
     ```
   - 在已有完整参数列表 `Es` 的库代码与编译器生成代码中，统一遵循具名赋值写法 `Tuple<.Es = Es>`，拒绝无意义的 `Tuple<...Es>` 展开再收集往返；
   - 增加 CI / Workspace 静态扫描检查：除六个内置包各自指定的集中绑定文件外，任何库源码或测试用户源码中一旦出现 `'<ident>` 形式的 `.symbol'builtin` 原始访问或 `::` 双冒号路径，立即判定检查失败；
   - 核验默认 Prelude 注入契约：`builtin`、`meta`、`build`、`attrs`、`verification` 的 `prelude` 默认按普通通配解析与声明身份去重注入（且不向提供者自身反向注入自己的 `prelude`），`builtin.math` 作为 LLVM 数学 intrinsic 的泛型包装通过 `builtin.prelude` 完整导出，而 `std.prelude` 严格保持显式导入。
3. **实质性充实 `library/std`（告别 10 行空壳）**：
   - 依托正交化后的类型系统、固有 `impl`、`Once` 默认仿射资源语义（`impl Once for T where T {}`）与 Capability Trait 协议，分批交付真正可用的标准库核心模块，且每一模块必须配备基于真实 `sysroot` 公开导入接口的端到端集成测试（而非在 Rust 单元测试中拼接源码字符串）：
     - `std.mem`：内存对齐布局计算、`Allocator` 能力协议、原始缓冲区与受控移动/交换原语；
     - `std.string`：基于 UTF-8 所有权缓冲区的 `String`（与 `builtin` 中的切片视图 `str` 形成清晰分工）；
     - `std.collections`：动态数组 `Vec<T>`、哈希表 `HashMap<K, V>` 及带长度精化契约的视图切片；
     - `std.io` 与 `build`：基于 Capability 协议与 `!IoError T` 错误限定结果的输入输出流，以及直接服务于 `luna` 单二进制构建图编排的 `build` 包公开构建脚本接口。

---

### 7.4 保护 34.4 万行回归测试资产的六阶段（Phase 0 – Phase 5）纵向演进路线图

为了在演进过程中始终保持 `dev` 分支可构建、可验证、可按小步纵向阶段独立提交（严格遵循 `AGENTS.md` §2 与 §6），绝不能做“停工数月一次性大爆炸切换”。正确的工程策略是**自底向上植入正交基础设施 → 用影子双跑（Shadow Equivalence Harness）在全量现有用例上对齐行为 → 逐层切换主路径并立即物理删除旧特判代码**。

整体演进划分为以下六个可独立验收的纵向阶段：

| 阶段 | 核心架构交付目标 | 主要涉及 Crate / 目录 | 本阶段必须物理删除的旧特判与技术债 | 阶段验收门禁（Acceptance Gate） |
|---|---|---|---|---|
| **Phase 0**<br>驻留池接线与双跑基座 | 1. 激活 `nir::TypeInterner`（`TypeCore` + `TypeRef`）并升级为统一类型与编译期值的 `InternPool`（`InternId`）；<br>2. 建立 VM 影子等价对比测试框架（Shadow Harness）。 | `nir`, `middle`, `type_resolution` | 废除各处裸传深拷贝 `Term` 的高频克隆热点；标记 `Term::{Tuple, TupleValue, TypeListValue, TypeListConcat}` 为待迁移废弃层。 | 现有 `nir` 与 `type_resolution` 测试 100% 通过；类型相等判定在无运行时捕获场景降至 $O(1)$ ID 比较。 |
| **Phase 1**<br>寄存器字节码编译器与可挂起 VM 落地 | 1. 在 `comptime_compiler` 实现 `IIR -> BytecodeChunk` 编译器；<br>2. 新建/重构 `comptime_executor` 为堆分配 `CallFrame`、支持 `YieldedOnDependency` 的寄存器 VM + 持久化 `PersistentVec` + 统一 `HostIntrinsic` 表；<br>3. 清除 Comptime 指针与 Runtime `Copy`/`Drop` 反向耦合。 | `comptime_compiler`, `comptime_executor`, `comptime_interpretor`, `luna` | **彻底删除** 31,896 行树遍历 `comptime_interpretor` 主循环、`depth >= 128` 宿主栈硬限制、`Value::Pointer`、30+ `TyPlaceholder` 后门及 `list_operations.rs` 的 3 个 AST Peephole 补丁。 | 影子双跑在全部合法编译期测试上 100% 结果一致；递归深度 > 5,000 层无宿主线程栈溢出；`meta.List.append` 循环达 $O(N)$ 线性耗时；拒绝所有编译期源级指针用例。 |
| **Phase 2**<br>彻底拔除 `Tuple` 与 `meta.List<Type>` 全链路特判 | 1. `Tuple` 与 `meta.List` 切换为集中绑定层 `.Tuple'builtin` / `.List'builtin` 普通编译期函数头；<br>2. 统一通用调用绑定器 `CallBinder` 与列表字面量协议；<br>3. 向所有用户自定义 NF 头公平开放 `matching::decompose`。 | `nir`, `elaboration`, `type_resolution`, `library/builtin`, `library/meta` | **彻底删除** `tuple.fl`/`meta/lib.fl` 伪递归体、`Term::{Tuple, TupleValue, TypeListValue, TypeListConcat}`、`normal_forms::Role`、`supported_input_type` 封闭白名单、`NormalFormArgument` 迷你 AST、裸指针 `as usize` 字典键及 `matching.rs` 中的 `tuple_heads` 特权分支。 | 用户自定义 `pure comptime fn MyTuple<...Es: meta.List<Type>> -> Type` 与多参 NF 头在类型表示、具名传参、模式推断与反射中获得与内置 `Tuple` 完全对等的行为。 |
| **Phase 3**<br>单一双向 Elaborator、局部 `Goal` 调度器与 Salsa 全管线贯通 | 1. 引入 `LocalGoalScheduler` 与 `WaitTicket`，与 `comptime_vm` 协程挂起/恢复正式闭环；<br>2. 收敛 5 套平行检查/求值器为唯一双向 Elaborator；<br>3. 将 Salsa `query` 延伸至条目级 IIR、字节码与纯编译期求值缓存（Early Cutoff）。 | `elaboration`, `query`, `middle`, `iir`, `luna` | **彻底删除** `constants/observations.rs`（`PartialStagedValue`）、`normal/known_patterns.rs`、`open_functions.rs` 的 `describable_open_type` 语法白名单、`comptime_executor::Cache::set_scope` 的 `entries.clear()` 及整包 `hir::Package` 克隆模板展开。 | 跨条目乱序互引用的 `comptime fn` 与依赖类型函数无需手排声明顺序即可自动挂起求解；修改函数体不改签名时触发 Salsa Early Cutoff；缓存产物零活跃 `InferVar` 泄漏。 |
| **Phase 4**<br>符号化 `BitVec<N>`、PTC 19 原子理论组合与 `EnvironmentPlan` | 1. `BitVec` 迁出 `Primitive::BitVec(usize)` 升级为一等符号化 `NormalForm`；<br>2. `ptc` 升级为 EUF + LIA（Simplex/Omega）+ 有限序列理论 + 结构布局公理（覆盖 `A01`–`A19`）；<br>3. 落地运行时依赖类型 `EnvironmentPlan` 与依赖模式匹配精化。 | `ptc`, `nir`, `elaboration`, `materialization`, `codegen` | **彻底删除** `Primitive::BitVec(usize)` 常数字段与仅支持 4 原子差分图的旧版约束特判。 | `fn concat<N: usize, M: usize>(a: BitVec<N>, b: BitVec<M>) -> BitVec<N + M>`、依赖切片 `Slice<T, n>` 跨边界捕获与依赖解构 `let Box<T, contents>(x) = b` 端到端编译运行通过。 |
| **Phase 5**<br>CMTT 完备化与六大内置包主线交付 | 1. `quote` 支持 `SplicedInterned(InternId)` 动态局部 `Type` 拼接，落地直接式 `BuildStruct`/`BuildEnum` 与完整反射；<br>2. `?T` 与 `!E T` 迁回固有 `impl`，清理全部承载 Trait；<br>3. 交付可用的 `std.{mem, string, collections, io}` 与真实 `sysroot` 验收套件。 | `elaboration/src/cmtt`, `library/builtin`, `library/meta`, `library/std`, `library/build`, `library/attrs` | **彻底删除** `OptionalOps` / `ErrorResultOps` / `ComptimeOptionalOps` / `ComptimeErrorResultOps` 承载 Trait 及 `quotes.rs` 局部动态 `Type` 拦截报错。 | 六大内置包零 `.symbol'builtin` 越界泄漏、零 `Option`/`Result` 枚举残留；基于真实 `sysroot` 的标准库与元编程端到端集成测试套件全绿通过。 |

---

### 7.5 结语：以正交内核驾驭通用性，拒绝用特判换取短期假象

回顾本次对 `luna` 编译器 **30 个 crate、67.28 万行源码与测试** 以及 **`docs/` 权威规范** 的全景式解剖，我们可以得出一个极为清晰的架构判断：

Flurry 语言之所以在设计上极具魅力与野心，恰恰在于它拒绝像传统静态语言那样把“泛型模板元编程”、“编译期常量折叠”、“类型族（Type Families）”与“普通运行时编程”割裂成四套语法和四套语义——在 `docs/` 的蓝图中，**`Type` 只是一个普通的编译期值，Normal Form 只是一次保留了受控头部身份的纯编译期函数应用，而 `Tuple` 与 `meta.List<Type>` 只是这套通用机制下最自然不过的两个普通公民**。

现行编译器之所以在已经付出 67 万行代码的巨大工程投入后，仍然在用户自定义类型级数据结构、复杂编译期算法、高阶类型组合与增量编译性能上处处碰壁，**并不是因为 Flurry 的 Universal 设计不可实现，而是因为早期实现绕过了“真正的堆帧可挂起字节码 VM（`comptime_compiler` + `comptime_vm`）”、“统一驻留池（`InternPool` / `TypeCore` + `TypeRef`）”与“细粒度 `Goal` 挂起调度器”这三块最关键的基石**。一旦绕过这三块基石，每一次为了跑通某个具体特性（如元组、变参、`List<Type>`、渐进 `Any`、常量求值、`quote` 代码生成）而打下的硬编码补丁，都会反向侵蚀语言的通用性，并迫使后续每个 pass（`nir`、`elaboration`、`type_resolution`、`comptime_interpretor`、`ptc`、`materialization`）为同一批特权类型编写成倍膨胀的对称特判代码——最终形成了“14 行空壳字节码编译器 vs. 3.2 万行树遍历解释器”、“定义完却零引用的 `TypeInterner` vs. 满天飞的 `Term::Tuple / TypeListValue` 深拷贝”、“五套各自为战的迷你求值器”以及“源码层用无限自递归伪造 `Tuple` 与 `List`”的系统性背离。

幸运的是，`luna` 已经拥有扎实的前端词法/语法/HIR 基础、`TypeCore` + `TypeRef` 的雏形设计、清晰的 `docs/` 权威契约以及高达 34.4 万行的丰富行为测试资产。只要按照第 6 章与第 7 章规划的架构蓝图，**先把 `InternPool` 与真正可挂起的寄存器字节码 `comptime_vm` 树起来，再用通用的调用绑定、驻留值引用与同余约束求解逐一抽掉 `Tuple`、`meta.List<Type>` 及五套平行求值器的特判拐杖**，`luna` 完全可以在不损失现有验证覆盖率的前提下脱胎换骨，真正兑现 Flurry 作为一门“拥有第一类类型与真正通用编译期虚拟机的现代系统编程语言”的核心承诺。
