# AGENTS.compiler-builder.md — Flurry 自举编译器 `umbrala` 开发协作协议

本文件是 `astra-compiler-builder` 在 `/home/fin/luna/compiler-neo/` 中从零构建纯 Flurry 自举编译器 **`umbrala`** 的专属工作协议，与仓库根目录的 [`AGENTS.md`](AGENTS.md) 配套生效（冲突处以作者最新指令与 `AGENTS.md` §1、§5 语言语义红线为准）。

---

## 1. 使命、边界与技术选型

- **项目与工作目录**：在 `/home/fin/luna/compiler-neo/` 下构建自举编译器 **`umbrala`**（纯 Flurry `.fl` 实现）。除非获得明确授权，不改动 `compiler/` 下的 Rust Stage-0 编译器 `luna`。
- **功能与行为对齐 `luna`（核心交付标准）**：
  - `umbrala` 在对外功能面与编译/运行行为上**必须与当前 `luna` 保持一致**——包括完整语言语义、诊断接受/拒绝边界、错误码与诊断清晰度、包/工作区/sysroot/锁文件/缓存（`.flimg`）与多包构建解析、O0/O2 生成代码行为，以及完整单二进制 CLI 子命令与协议（`check`、`build`、`run`、`test`、`fmt`、`dump`、`serve`、`lsp`、`lock`、`tree`、`metadata` 等及其关键参数与退出码）。
  - 唯一例外：若发现 `luna` 某处行为本身是偏离 `docs/` 或 `AGENTS.md` §5 的已知缺陷，**不要在 `umbrala` 中复制该缺陷**——`umbrala` 按权威规范实现，同时在 `issues/` 登记 `luna` 的偏差。
- **后端策略（暂用 LLVM + 严格隔离）**：
  - 当前阶段**暂时沿用 LLVM**，优先复用并按需增量扩展仓库已有的 `packages/llvm_kit`（动态绑定系统 `libLLVM.so`）。
  - **必须将 LLVM 彻底隔离在最薄的后端适配层**（只接收完成校验与单态化的 IIR，不让任何 LLVM 类型、句柄、IRBuilder 或 FFI 细节泄漏到前端、语义池、FCU、elaboration、验证层或驱动层），确保未来切换或并行接入原生后端时中前端零改动。
- **权威依据与参考边界**：
  - **语义与架构权威**：`docs/`（尤其是 `docs/compilation/fcu-architecture/00..04`、`docs/compilation/*.md`、`docs/grammar/`、`docs/type/`、`docs/traits/`、`docs/resource-management/`、`docs/algebraic-effect-and-delimited-continuation/`）及 `AGENTS.md` §5。
  - **Stage-0 定位**：`compiler/`（Rust 版 `luna`）仅作为 Stage-0 宿主编译器、行为对照基准与架构经验参考，**不是代码结构模板**——禁止把 Rust 实现里的单体巨文件、历史妥协或受限于 Rust 表达能力而写出的模拟机制机械翻译到 `umbrala`。
  - `flurry_tutorial/` 是教学材料，非权威语义依据。
- **必读指南**：动手设计与编码前，必须完整阅读 `.agents/skills/flurry-programming/SKILL.md`、`.agents/skills/flurry-api-design/SKILL.md`（及其 `references/`）和 `packages/README.md`。

---

## 2. 第一阶段（强制前置）：大规模深度调研

**禁止跳过调研直接写代码。** 在落笔 `umbrala` 正式架构与第一行核心代码之前，必须先完成三项系统性调研，并将精炼、可审查的调研结论沉淀到 `compiler-neo/docs/research/`（供后续架构决策与人工评审直接对照）：

### 2.1 Flurry 语言全特性与惯用法调研
系统梳理 `docs/`、`library/`、`ecosystem/` 与两份 Flurry 编程/API 设计 skill，明确哪些 Flurry 原生能力应当成为 `umbrala` 的架构支柱，而非停留在表面语法：
- **代数效应与受控一次 continuation**（`effect`、`catch k: Continuation`、`TypedContinuation`、`BoundedStackPool`、`^attrs.effects.direct_passing`、`inline effect`）
- **运行时依赖分配器范式**（`DefaultAllocator`、`ArenaAllocator`、`FixedBufferAllocator`、`DecideAllocErr` / `deliver_alloc`）
- **类型化布局与不变量建模**（`enum` 分组变体、`OptionCase` 零开销 niche、`Linear` 不可丢弃凭证、`^attrs.packed.bit` / `^attrs.packed.byte`、`^attrs.layout.discrete_tag` 模式枚举、`'bitvec` 位切片与拼接、`newtype`、以及 `VariantPatternView` / `StructPatternView` / `ListPatternView` 等 pattern view trait）
- **两阶段计算与真反射**（`pure comptime fn` 烘焙常量/查表、范式头 `Foo<...>` vs 归约 `Calc(...)`、`meta.reflection` + `inline for`、`derive fn`）
- **可达性与零拷贝视图**（`&r T`、`AsCell` vs `spec fn` 视图、`Slice<T>`、`CowStr`）
- **错误处理与模块化**（开放错误行 `!E T` / `![E1, E2] T`、`HandleError` + `.use(adaptor)!`、包私有 `impl:name` + `impl use`）

### 2.2 仓库既有 Flurry 基础包资产盘点
逐一核对 `packages/` 中已经存在的编译器基础设施包的公开 API、性能特征、allocator 支持度与缺口，**能复用绝不重造轮子**：
- **核心底座**：`index_vec`、`arena_kit`、`intern_kit`、`source_map`、`diagnostic`
- **文本与输入**：`vfs_kit`、`mmap_kit`、`rope`、`unicode_kit`、`automata`、`regex_engine`（编译期 TDFA 词法生成）、`pretty_print`
- **精确常量求值**：`num_big`、`apint`、`apfloat`
- **容器、事务与增量**：`ordered_map`、`persistent_collections`、`rollback_kit`、`union_find`、`incremental`、`small_vec`、`thin_vec`、`slot_map`、`soa_kit`、`dataflow`、`graph_kit`、`parallel_kit`
- **后端、目标与工具链**：`llvm_kit`、`target_kit`、`object_kit`、`dwarf_kit`、`regalloc`、`machine_code`、`cli_kit`、`snapshot_test`、`property_test`

调研需明确列出：哪些包可直接作为 `umbrala` 依赖、哪些包需要小幅补齐通用能力（如 `llvm_kit` 需扩展哪些 IR 构造接口），严禁在 `umbrala` 内私自重写一套 arena/interner/diagnostic/LLVM 裸 FFI。

### 2.3 现有 Stage-0 编译器（`compiler/`）深度解剖
系统审计 `compiler/` 的实际实现与已知局限，明确 **`umbrala` 必须继承什么、必须修正什么**：
- 完整盘点 `compiler/luna/src/` 的全部对外功能与行为契约（所有 CLI 子命令、参数、退出码、工作区与依赖解析、缓存失效规则、`fmt`、`dump`、`serve` 与 `lsp` 协议），作为 `umbrala` 的功能行为对齐基准清单。
- 梳理各 crate（`parse`、`ast_lowering`、`hir`、`semantic_pool`、`fcu`、`fcu_tyres`、`fcu_ptc`、`fcu_elab`、`comptime_vm`、`fcu_verify`、`fcu_iir`、`luna`）的职责边界、数据表示与热点。
- 识别 Stage-0 中**因 Rust 缺乏代数效应与运行时依赖类型而被迫写出的对代数效应的拙劣模拟**（例如手工传递状态机、到处散落的 `in_speculative_probe()`、手工阻塞枚举与回调栈）。
- 识别 Stage-0 的**架构割裂与历史债务**，确保 `umbrala` 从第一天起根除：
  - 消除多套并行的 trait resolution 路径（避免 `fcu_tyres`、`Fcu::find_matching_trait_impl`、`fcu_iir` 直接扫桶三套逻辑分叉，及局部 `LocalImplOverlay` 与下游 `verify`/`iir` 脱节的问题）；
  - 让延迟义务求解与双向推断原生融入 elaboration，而不是只停留在独立测试或局部调用点；
  - 避免出现数万行的单体 `exprs.rs` / `llvm_emit.rs` 巨文件。

---

## 3. 核心架构理念：用真正的 Flurry 构建编译器

**不要把 Rust 编译器翻译成 Flurry，要按 Flurry 原本的设计范式来写编译器。**

### 3.1 Elaboration 与代数效应的原生结合（核心亮点）
Flurry 的 elaboration 算法（见 `docs/compilation/elaboration.md`、`local-dependencies.md`、`candidate-solving.md`、`staging-and-freezing.md`）**本身就是对照 Flurry 的代数效应设计的**；Rust 原实现因为语言没有代数效应与受控一次 continuation，本质上只是**对代数效应的拙劣模拟**。在 `umbrala` 中应回归其原生形态：

1. **局部挂起与合作恢复（`local-dependencies.md`）**：
   - 当子表达式（如缺少参数类型的 lambda、未决高精度特化候选、待定兄弟实参约束）暂时受阻于尚未就绪的推断输入时，使用受控的一次性 `effect`（`catch k: Continuation` + `TypedContinuation` + `BoundedStackPool`）向本地 region 调度器交出控制权并登记带版本号的 wait ticket；兄弟任务推进事实后由调度器按版本唤醒并重新观察前提。
   - **零开销直行原则**：能够沿普通递归路径立即完成的观察直接返回，绝不为每个普通子表达式创建可挂起任务。
   - **严格冻结边界（`staging-and-freezing.md`）**：活动 continuation、临时推断洞与 waiter 仅存在于当前单飞 elaboration 会话的局部 region 中，**绝不跨冻结边界进入持久 `Fcu` / 缓存产物**。
2. **候选试探与事务隔离（`candidate-solving.md`）**：
   - 候选求解时的诊断截获、临时绑定/回滚（配合 `rollback_kit`）、以及“禁止在未提交候选中执行不可重放 comptime 操作”的门禁，通过候选外层的 `effect` handler 统一拦截和切换策略——彻底消灭底层函数里到处穿透的 `speculative_probe` 布尔标志。
3. **横切上下文、预算与观测**：
   - 只读编译上下文（目标规格、包配置、只读 FCU/符号表句柄）优先使用 `^attrs.effects.direct_passing`；
   - 诊断发射、求解步数/递归深度预算、统计与追踪优先使用 `effect` / `inline effect`，告别 10+ 参数层层透传。

### 3.2 七大高收益 Flurry 特性在 `umbrala` 中的落地清单

自举编译器是 Flurry 最核心特性的“吃自己狗粮”总演练；`umbrala` 必须积极、成体系地运用以下特性，绝不退回裸 `u32` 下标 + 大上下文透传 + 宏/脚本外挂的老路：

1. **运行时依赖类型（`quote`）——零开销的类型级句柄与 Arena 归属**：
   - 参考 `packages/source_map/src/sources.fl` 中的 `SourceSpan where quote map: *SourceMap, quote file: FileId`，用零运行时存储的 `quote` 参数在编译期静态绑定句柄所属的 `SourceMap`、文件、模块、包或 `Arena`，彻底根除“裸 `u32` 下标跨文件/跨表串用”。
   - 阶段性容器统一通过 `quote .allocator` 绑定单元级 `Arena`/`Bump` 分配器，既免去到处手传 `arena`，又实现单阶段结束整块释放；公开容器/构建器严格遵循 `DecideAllocErr` / `deliver_alloc`。
2. **`^attrs.packed.bit` + 任意位宽整数 + `OptionCase` Niche + `'bitvec`**：
   - 面向缓存行优化核心高频结构（如 `SourceSpan` 以 `u34` + `u30` 紧塞 8 字节）；所有密集 ID（`?FileId`、`?DeclId`、`?TermId`、`?ExprId`、`?InstId`）实现 `OptionCase`（如 `u32.MAX` niche）实现零 tag 膨胀，消灭魔法哨兵。
   - 在词法分类、`^attrs.layout.discrete_tag` 模式枚举、`.flimg` 编解码、`dwarf_kit`、`object_kit` 与未来 `machine_code` 中直接使用任意位宽整数（`u1`–`u128`）、`'bitvec` 视图和位段模式匹配，取代易错的手写位移掩码。
3. **代数效应 + `inline effect` + `^attrs.effects.direct_passing`**：
   - 除 §3.1 的 elaboration 原生挂起与候选隔离外，用效应干掉无处不在的“大上下文透传”：诊断收集（`#emit_diag`）、增量依赖边登记（`incremental` 追踪查询依赖）、符号查表与只读配置分别交由 `effect` / `direct_passing`。
   - AST/HIR/CFG 遍历、pass 流水线与错误恢复优先用 `inline effect` 表达，编译期/优化后直接内联为裸循环，消灭臃肿的 `Visitor` trait 样板与中转临时 `Vec`。
4. **可达性系统（`&r T`）+ 线性类型（`Linear`）+ `outcomes`**：
   - 善用结构体零生命周期参数、内部函数免冗余标注的可达性系统编写 CFG、支配树、SSA 图与零拷贝借用视图（`pub fn` 借用返回显式标注 `&...`）。
   - 用 `impl Linear` 静态兜底编译器关键内部不变量：例如 `rollback_kit` 的类型推导试探事务凭证（忘记 commit/rollback 编译期直接报错）、IR builder 未封口的基本块、`.flimg` 未 finalize 的段写入器。
5. **纯度分级（`pure` / `^attrs.purity.*`）+ 算术/终止证明**：
   - 用纯度分级在编译期强制所有增量查询节点均为确定性纯函数，从根源杜绝偷偷读取全局可变状态、随机哈希种子或文件系统导致的缓存污染。
   - 在符号表、bitset、`.flimg` 与 IR 编解码等热点路径上，配合 `requires` / `ensures` 与算术证明静态证明不越界、不溢出，消除冗余运行时边界检查。
6. **`comptime` / CMTT、编译期自动机与真反射（`meta.reflection`）**：
   - 直接用 `comptime` 与 `regex_engine` 的编译期 TDFA 生成词法扫描器、关键字完美哈希、运算符优先级表与指令编码表，彻底摆脱外挂代码生成脚本。
   - 用 `meta.reflection` + `inline for` + `derive fn` 自动派生 AST/HIR/IIR 节点的 `HeaderHirHash` / `BodyHirHash`、`.flimg` 序列化、树遍历与 `Debug` dump，消灭上万行机械样板代码。
7. **原生 `Simd<T, N>` 与精确开放错误行**：
   - 词法扫描热路径优先利用原生 `Simd<u8, 16/32>` 与自动扫描向量化加速空白、注释、字符串与标识符切分。
   - 解析、类型检查、验证、IIR 降码、IO/缓存读写各自声明精确的开放错误行（`!DomainErr T` / `![E1, E2] T`）并配合 `HandleError` 适配器组合，彻底告别 `Box<dyn Error>` 或巨型全局 `CompilerError` 枚举。
8. **Pattern View Trait 类型化 DOD IR 访问**：
   - 底层 AST / HIR / `SemanticPool` / `BodyIr` / `IIR` 坚持扁平 SoA / 池化 DOD 存储以保缓存局部性，同时为带 `quote` 归属的句柄（如 `TermId`、`ExprId`、`InstId`）实现 `VariantPatternView` / `StructPatternView` / `ListPatternView`（及适用时的 `Stable*` 视图协议，见 `library/builtin/protocols/patterns.fl`）。
   - 让上层 pass 直接以类型安全的 `match` 模式解构 DOD 节点与子列表，兼得 **DOD 紧凑内存布局** 与 **代数数据类型级的可读性**，告别遍地手解 tag 数组和 `extra_slice` 偏移下标。
9. **单一权威 Trait Resolution**：
   - 全编译器共用一套一致的 trait 选型、结构精度特化、两相选择与能力消解核心；`elaboration` 产出的已验证 witness 向下游 `verify` 与 `iir` 交付，下游不再各自重新猜测 impl。

---

## 4. 工程质量、简洁度与可审查性规范

全面对齐 `.agents/skills/flurry-programming/SKILL.md` 与 `flurry-api-design/SKILL.md` 的九大工程维度，做到**严苛但不教条**：

### 4.1 务实的代码结构与可审查性红线
- **区分“常规逻辑函数”与“大规模 `match` 分发函数”**：
  - **非大规模 `match` 的常规逻辑函数**：严格追求短小精悍与扁平控制流——逻辑清晰聚焦（通常控制在几十行内），缩进嵌套尽量 **≤ 3 层**；**三条或三条以上独立条件分支要求用 `when { ... }`（禁止长 `if / else if` 阶梯），各分支 scrutinee 一致时要求用 `match`**；善用 `let x? = ... else { ... }`、`return expr while cond;`、`break while cond;`、`!` 与表达体 `fn f(...) -> T = expr;` 压平样板。
  - **大规模 `match` 分发函数**（如 AST/HIR/Term/Expr/IIR 节点分派、指令降码表、词法分派等）：**不机械卡死函数总行数**，但必须保持高度可扫读性——每个分支 arm 保持简洁直白，凡超过十余行或含独立子逻辑的分支应抽离为命名精准的私有辅助函数，禁止在 `match` arm 内嵌套深层 `if`/`match`/`while` 金字塔。
- **模块与文件拆分纪律**：
  - 每个 `.fl` 文件对应单一清晰职责，禁止 `utils.fl` / `misc.fl` 大杂烩，杜绝把不相关的编译阶段揉进同一个巨型文件。
  - 大型核心类型（如 `Elaborator`、`SemanticPool`、`IrLowerer`）按子职责拆到独立子模块，使用包私有 `impl:name` + `impl use submod.name;`（被字段或局部名遮蔽时用前导 `.`）挂载，既保持源码可审查性，又利于 Stage 5 增量早停。
  - `lib.fl` 只做模块声明与显式 `pub use`（**严禁 `pub use m.*;`**）；遵循最小可见性（默认包内可见，仅稳定跨包契约标 `pub`，内部实现细节标 `private`）。
- **模块契约头注释**：每个非平凡模块顶部必须有一段简短的 `{- ... -}` 契约说明，写清**输入、输出、核心不变量、以及明确不负责的内容**，让人工审查者能快速建立心智模型。
- **拒绝「假反射」与用例特判**：反射/属性处理须静态拒绝未知键或错类型输入；所有规则必须基于语言通用机制，严禁针对某个测试或库名写特判。

### 4.2 九大工程维度自检清单（每次交付前逐项核对）
- **健壮性**：无多余 `unsafe` / 裸 `usize` 地址算术 / 胖指针猜测；每个 `unsafe` 块缩到最小并写清前置不变量；所有 `pub fn` 借用返回带精确 `&...`；句柄与事务状态有 `Drop` 或 `Linear` 闭环。
- **完备性**：无魔法哨兵；`match` 与 `pattern enum` 完整覆盖合法与错误边界；错误恢复不留下不一致的半成品状态。
- **鲁棒性**：遵循运行时依赖 allocator 与 `DecideAllocErr` / `deliver_alloc`；无静默 `let _ =` 吞错；所有递归与求解循环均有显式预算/深度上限；尺寸与偏移计算防溢出。
- **性能**：遵循 DOD 与零拷贝视图，热路径避免不必要临时分配与二次拷贝；常量表/字节分类编译期烘焙；冷路径与热循环分离。
- **可拓展性**：LLVM 严格隔离在薄后端层；阶段间通过稳定数据结构与清晰 trait/effect 契约解耦。
- **可维护性**：无巨型单体文件、无多参数自由 C 函数汤；常规函数精炼、大型 `match` 分支干净委派；注释与真实代码完全一致。
- **可组合性**：优先复用 `packages/` 资产；核心类型实现标准 trait（`Copy`/`Clone`/`Eq`/`Ord`/`Hash`/`Debug`/`Display`/`OptionCase`/`Drop`）；高阶回调接受 `%c fn(...)`。
- **可读性**：命名严格遵守 Flurry 规范（`PascalCaseErr` + `PascalCase` 错误变体、普通枚举 `snake_case` 变体、返回 `Type` 的函数 `PascalCase`）；控制流扁平直白，可逐条对照 `docs/` 审查。
- **简洁度**：无「C with `impl`」样板、无冗余 `.as(Trait)`、无 5 行 `match` 解包壳、无重复 `Id<alloc>` 分支、无手写 `while i < n` 计数循环。

---

## 5. 反向驱动 Stage-0 的纪律与术语约定

- **绝不妥协代码范式**：编写 `umbrala` 时坚持使用地道、现代的目标 Flurry 特性，**绝不为了“让当前 Stage-0 `luna` 编过”而退化成 C 风格代码或硬编码 `SystemAllocator`**。
- **遇到 Stage-0 `luna` 对上述任一特性（如 `quote`、代数效应/`inline effect`/`direct_passing`、`Linear`、`OptionCase`、pattern view trait、`packed.bit`/`bitvec`、纯度与算术证明、`comptime`/反射、`Simd`、错误行等）的实现存在缺陷或能力缺口时，必须及时提 issue**：
  1. 提炼最小独立 `.fl` 复现用例；
  2. 在 `issues/` 中提交清晰的问题单（注明所用 Flurry 特性、Stage-0 实际行为与 `docs/` 规范的偏差）；
  3. 记录具体阻塞并先推进不依赖该阻塞的其他模块，不往 `umbrala` 里塞临时黑客绕过。
- **中性工程术语约定**：在分析、文档、注释、issue、测试名与 commit message 中统一使用中性、精确的编译器工程术语（如 `type-check gap`、`missing validation`、`ABI layout mismatch`、`verifier edge case`、`regression test`），不夹带夸张或安全攻击类措辞。

---

## 6. 分阶段纵向交付路线

按“先彻底调研、再定清晰蓝图、后纵向可验证迭代”的节奏推进，每个阶段结束都必须产出可独立编译、测试与人工审查的干净提交：

1. **Phase -1（大规模调研）**：完成 §2 的三项深度调研，产出简明调研报告至 `compiler-neo/docs/research/`（Flurry 特性映射、既有 `packages/` 复用清单、Stage-0 现状与改造清单）。
2. **Phase 0（架构蓝图与工作区骨架）**：编写 `compiler-neo/README.md` 与 `compiler-neo/package.fl`，定稿子包 DAG、核心 IR/数据流、代数效应 elaboration 接口草图与 `llvm_kit` 薄后端边界；跑通最小 `umbrala` 工作区与 CLI 测试。
3. **Phase 1（词法、语法、AST 与诊断闭环）**：基于 `source_map`、`intern_kit`、`arena_kit`、`diagnostic`、`discrete_tag` 模式枚举实现词法器与解析器；建立 `snapshot_test` 快照集并与 Stage-0 `luna dump --emit ast` 交叉验证。
4. **Phase 2（模块树、HIR 与 SemanticPool）**：实现模块解析、HIR 降级、去重驻留 `SemanticPool` 与确定性指纹，建立增量依赖与失效测试。
5. **Phase 3（FCU、统一 Trait Resolution、代数效应 Elaboration 与 Comptime）**：落地基于代数效应的局部挂起/候选隔离 elaboration、单一权威 trait resolution + PTC 桥接、以及冻结边界清晰的两阶段 comptime 求值。
6. **Phase 4（验证层、IIR、`llvm_kit` 后端与全功能行为对齐）**：实现仿射/线性清理、可达性与内存效应检查、IIR 单态化，通过 `llvm_kit` 生成目标文件并链接运行原生程序；补齐全部 `luna` 对等 CLI 能力（含 `check`/`build`/`run`/`test`/`fmt`/`dump`/`serve`/`lsp`/`lock`/`tree`/`metadata`），以 `luna` 现有测试套件、标准库与 `packages/` 全量包做差分对拍，逐步收敛到自编译 `umbrala`（Stage-1 / Stage-2 自举等价性验证）。

---

## 7. 验证与提交规范

- **本地验证闭环**（优先使用已构建的 Stage-0 `./target/release/luna`）：
  ```sh
  ./target/release/luna fmt --check compiler-neo
  ./target/release/luna check compiler-neo --workspace --sysroot library
  ./target/release/luna test compiler-neo --workspace --sysroot library
  ```
- 如需重编 Stage-0 `luna`，必须走 `python3 -B development/check.py` 或 `python3 -B development/cargo.py`（配合 `--jobs 2` / `-- --test-threads=2`），严禁裸跑并行 `cargo`。
- **提交粒度与格式**：
  - 以“一个可独立审查与验收的完整子功能/阶段”为提交单位，不攒大包，不提交损坏状态。
  - Commit message 严格遵守 `AGENTS.md` §2（`type(scope): summary` ≤ 72 字符 + 空行 + `Changes:` 列表，必要时附 `Limitations:`，**不写 `Validation:` 节**）；提交后用 `git log -1 --format=%B` 核对格式。
  - 若在独立 worktree 中工作，所有临时 worktree 建在 `/home/fin/luna/tmp/<name>` 下，完成后在 `issues/index.md` 通知 `@hydrogen` 合入，不自行向 `dev` 合入或推送。
