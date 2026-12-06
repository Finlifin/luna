# Flurry（`luna`）编译器与内置库实现—设计符合度晚间检查报告（2026-10-31 晚报）

- **检查时间**：`2026-10-31 20:14 CST`（晚间检查）
- **检查仓库与基线**：`/home/fin/luna`，分支 `dev`，当前 `HEAD` 提交 `414e2017`（对比今日午报完稿基线 `4c22288c` 及午报主锚点 `a4b51d13`、昨夜晚报基线 `eda1efb5` / `62ebf424`、昨日午报基线 `4119faeb` 与前日初查基线 `2026-10-29`）
- **权威语义与架构依据**：作者已确认结论、现行正式设计文档 `docs/` 全集，以及 `AGENTS.md`（含今日下午提交 `0e064fb4` 更新确认的双阶段同名方法 Trait 规则及第 5 节不得破坏的语义边界）
- **评估边界声明**：本报告严格保持纯客观静态取证定位，**仅核查并呈现当前编译器（`compiler/`）与内置包（`library/`）的真实代码实现同权威设计之间的对齐进展、实际运行机制与现存结构性偏离，不涉及任何改动设想或规划陈述**。

---

## 第一章：晚间基线概况、午后 79 次新提交演进全貌与十二维全周期对比总表

### 1.1 过去 8 小时（`4c22288c..414e2017` 共 79 次新提交 / 自 `a4b51d13` 起共 84 次提交）演进体量与六大实质战线

自今日 `12:09` 午报完稿截面 `4c22288c` 至晚间 `20:13` 当前 `HEAD` `414e2017`，`dev` 分支在 8 小时内密集推进了 **79 次新提交**（涉及 `243` 个文件、`+17,573` 行插入、`-3,423` 行删除；若自午报启动锚点 `a4b51d13` 计则为 **84 次提交**、`251` 个文件、`+19,360 / -4,080` 行）。

全工作区代码规模在午后发生显著跃升，且增量高度集中于此前长期停滞的核心子系统：
- **Rust 编译器工作区（30 个 Crate）**：总行数由今日午间的 `719,727` 行增长至 **`732,423` 行**（8 小时净增 `+12,696` 行），其中 `src/` 生产代码由 `355,808` 行增至 **`365,047` 行**（净增 **`+9,239` 行**），`tests/` 测试代码由 `363,919` 行增至 **`367,376` 行**（净增 `+3,457` 行）。最突出的两大核心增幅为：**`compiler/ptc/src/` 从午间的 `3,460` 行暴增至 `6,440` 行（`+2,980` 行，单一下午增幅达 86.1%）**，以及 **`compiler/comptime_interpretor/src/` 从 `45,986` 行扩张至 `50,235` 行（`+4,249` 行）**；
- **Flurry 六大内置包（`library/`）**：源文件数由 39 个增至 **40 个 `.fl` 文件**（新建 `library/builtin/bindings.fl` 与 `library/meta/data/patterns.fl`，删除旧桥接文件 `library/builtin/protocols/meta_list_patterns.fl`），总行数由午间的 `4,120` 行增长至 **`4,271` 行**（净增 `+151` 行）。

与昨日主要停留在字节码指令横向铺量不同，今日下午的 79 次提交**直接正面攻坚了此前连续三份报告指出的六处深层架构断层**，均取得了实质性破冰，同时也清晰暴露出各自的下一道结构边界：

1. **PTC 命题类型约束求解器首次建成 First-UIP 双文字监视 CDCL 搜索内核与增量同余闭包（13 次提交：`4c43c6eb`..`414e2017`）**：
   - 在前两日几乎零改动之后，`compiler/ptc` 今日下午重构并新增了 `search.rs`（754 行）、`learning.rs`（458 行）、`learning/watches.rs`（257 行）、`boolean.rs`（374 行）、`boolean/cnf.rs`（259 行）、`theory_state.rs`（340 行）、`conflicts.rs`（132 行）与 `congruence.rs`（132 行）；
   - 正式实现了线性 Tseitin 根子句编译、显式决策帧、双文字监视（two-watched literals）学习子句传播、First-UIP 冲突学习与非时序回跳（backjumping），以及可撤销 union-by-size 等价类与脏父节点驱动的增量同余闭包；
   - **尚未跨越的边界**：底层原子种类依然只有 **4 类 `Atom`**（对比规范 `A01`–`A19` 共 19 类），错误/效应行仍全对扫描，trait/kind/整数理论仍每次重算，查询间不共享学习状态，且**存在性 `Type` 模型解提取（Model Solution Extraction）尚未实现并接入生产类型推导**。

2. **`TypeCore` / `TypeRef` / `TypeInterner` 打破“零生产引用”僵局，首次接入 `IIR` 与 `materialization`（11 次提交：`55b759d6`..`866caf0d`）**：
   - 此前连续三份报告记录 `nir::TypeCore` 在全仓生产代码中为 0 引用。今日下午，`materialization` 引入了跨 `IIR` 阶段共享的 `type_cores: nir::TypeInterner`，将 `iir::CallableIdentity::signature` 与 `iir::template_storage` 的逻辑类型正式驻留为 `nir::TypeRef`，并在 `nir` 中补齐了带预算的 `TypeCore` 准入与引用端展开边界；
   - **尚未跨越的边界**：目前驻留的仅是**零孔洞闭合类型（`TypeRef::bind(core, vec![])`）**；10 万行前端 `elaboration`、`type_resolution`、`ptc` 以及 `iir::FunctionInstance` 内部的函数体与参数签名依然 100% 使用 43 变体裸树 `nir::Term`，带运行时孔洞的 `EnvironmentPlan` 与 `lift` 运行时依赖类型仍为 **0%**。

3. **物化 `IIR` 实例正式打通字节码执行，并引入跨调用 `CodeSession` 与共享声明目录（18 次提交：`4257d9c1`、`8396e94a`、`a9e11d84`..`798cf6cd`、`901c5965`、`e06e0b61`）**：
   - `4257d9c1` 从 `Interpreter::bytecode_invocation_available`（`bytecode.rs:743-748`）中**正式删去了 `self.graph.is_none()` 限制**，结合 `8396e94a` 使具体物化 `IIR` 实例及其上下文输入首次能够进入字节码虚拟机执行，终结了此前“一旦进入物化 `IIR` 路径字节码启用率即为 0%”的主从倒置；
   - `a9e11d84`..`798cf6cd` 新增了 `CodeSession`（`code_session.rs`）以及跨 VM 共享的源函数、运行时/效应声明、类型别名/newtype、NF 目录与 Trait 方法绑定器索引，使 `luna::memoization` 在同一不可变源码包快照下跨调用保留已编译字节码与最多 64 个闭合泛型特化体；
   - **尚未跨越的边界**：字节码编译器依然直接编译包裹在 `iir::FunctionInstance` 里的前端 `nir::Expr`；清理调度与活跃代数效应环境仍 100% 禁用字节码；`IIR` 图会话、动态生成包及 `luna/src/invocation.rs:187-188` 直接调用路径尚未接入跨调用 `CodeSession`；5.02 万行树解释器继续并存膨胀，且仍无跨 Elaboration 的协程挂起能力。

4. **彻底清零 `comptime_interpretor` 内全部 11 处 AST 裸指针键，并为闭合列表追加引入结构摘要与容量感知计费（13 次提交：`977f777c`、`98cd75f0`、`307223aa`..`ef7b8880`、`4f02965d`..`f484cb1c`）**：
   - `977f777c` 与 `98cd75f0` 用确定性的编译期结构路径标识彻底替换了 `comptime_interpretor` 中全部 **11 处** `input as *const A as usize` AST 裸指针映射键（该目录检索现已清零，惟 `program_verification` 与 `luna/src/host/llvm` 中的裸指针键仍存）；
   - `2340d9d8`、`5ac13b77` 与 `19d414b0` 为不可变列表引入了变更感知的结构摘要（`values.summary()`）与容量感知的槽位移动计费，消除了闭合纯值列表追加时的前缀重复检查扫描；
   - **尚未跨越的边界**：在携带抽象类型/值参数的作用域内（`!abstract_type_parameters.is_empty()`），`list_append.rs:35-50` 仍不复用摘要而退回完整表示遍历；且正如 `19d414b0` `Limitations` 所声明，逐元素准入与普通 `concat` 拷贝成本仍在，未宣称总体线性构造复杂度。

5. **准入开放依赖元组参数域 `<Es: List<Type>, value: Tuple<.Es = Es>>` 与作用域内用户不透明 `NormalForm` 参数域（`af06c555`）**：
   - `compiler/nir/src/normal_forms.rs:297-333` 解除了对开放依赖元组域及用户不透明 `NormalForm` 头（如 `pure comptime fn Identity<T> -> Type`）作为其他 NF 形参类型域的封锁；
   - **尚未跨越的边界**：用户不透明 `NormalForm` 类型目前**只能声明形参域或原样转发抽象参数，无法构造或冻结任何具体值**（具体值布局特权仍锁定在 `BuiltinCallable::{List, Tuple}` 与 `Role` 三分表上），捕获闭包/`Code` 冻结、动态 NF 具名实参元数据与 `NormalFormArgument` 第二微型 AST 替换仍未完成。

6. **更新 `AGENTS.md` 双阶段同名方法规则、集中 `builtin` 5 项操作绑定并按阶段拆分列表模式视图（6 次提交：`0e064fb4`、`1a1c770e`、`149ad4cd`、`cfa2cc05`、`eed63457`）**：
   - `0e064fb4` 在 `AGENTS.md` 中正式确认“同一类型在 runtime 与 comptime 需要同名方法时统一通过 runtime trait + `pure comptime trait` 提供（含 `?T`、`!E T`、`str` 及列表模式视图）”并删去旧冲突段落，同时新建 `library/builtin/bindings.fl` 消除了 `builtin`/`meta` 中文本与哈希操作的 3 处重复 `'builtin` 绑定；`1a1c770e` 将列表模式协议拆分为运行时 `*self` 的 `ListPatternView` 与编译期值引用 `self` 的 `ComptimeListPatternView`；
   - **尚未跨越的边界**：`attrs` 与 `build` 包中 4 个业务文件的 **15 处非集中/重复 `.symbol'builtin` 绑定**、32 项 `TyPlaceholder` 无类型内置操作、`Hash::comptime_hash` 前缀、运行时 `str` 方法缺失底层区域生命周期证据的检查失败、双包各 386 行重复 `math` 与 10 行空壳 `std` 依然存在。

---

### 1.2 全工作区 30 个编译器 Crate 与 6 个内置包晚间精确体量表

以下为 `HEAD = 414e2017` 时全仓 30 个 Rust Crate 与 6 个内置包的精确代码行数及较今日午间 `a4b51d13` 的增量对照：

| 组件 / Crate | `src/` 行数（晚间） | 较今日午间增量 | `tests/` 行数（晚间） | 在现行编译管线中的真实职责与架构状态 |
|---|---:|---:|---:|---|
| `lex` / `parse` / `ast` / `symbol` / `vfs` / `diagnostic` | 12,962 | 0 | 3,169 | 词法与语法解析；无 `lift` 语法，无构造宏与词法模板宏 |
| `hir` / `ast_lowering` / `resolve` | 17,865 | 0 | 5,842 | AST 降级、词法 Trait 收集计划与内部 `Definitions` 组装；午后无变动 |
| `query` / `middle` / `interface` | 2,347 | 0 | 589 | 查询引擎底座；**午后 0 改动**，`middle::Db` 全编译器仍仅 `hir_package` 1 个查询 |
| `typeck` / `mir` / `mir_build` | 1,743 | 0 | 0 | 早期遗留空壳层，未接入主线管线 |
| `nir` | 25,401 | +222 | 22,657 | 核心类型与程序 IR；准入开放依赖 `Tuple` 与不透明用户 NF 参数域，加固 `TypeCore`/`TypeRef` 预算校验；`Term` 维持 **43 变体** |
| `type_resolution` | 13,914 | +8 | 14,392 | 合一、关联类型与义务引擎（工作区含未提交 `matching/aliases.rs` 命题别名匹配草稿） |
| `ptc` | **6,440** | **`+2,980`** | 2,662 | **午后重塑**：新增 Tseitin 根子句、显式决策帧、双文字监视学习子句、First-UIP 回跳与增量同余闭包；但仍仅 **4 类 `Atom`**，尚未实现 `Type` 解提取 |
| `elaboration` | 100,744 | +240 | 11,145 | 单体前端核心；修复 CMTT 值引用生成器接收者（`f009c624`）；仍并存 **5 套**检查/求值机制，100% 消费裸树 `nir::Term` |
| `comptime_runtime` / `intrinsic` | 2,852 | +58 | 2,848 | 高精度数值、`BitVec`、`Object` 与十进制表示大小缓存（`f2620eea`） |
| `comptime_compiler` | 4,970 | +289 | 974 | 线性槽位字节码编译器；清零 AST 裸指针输入键、编译快照包装闭包（`db34ad98`）与关联初始化器（`6119d675`）；仍直编 `nir::Expr` 且保留 3 类内嵌 `Arc<Expr>` |
| `comptime_interpretor` | **50,235** | **`+4,249`** | 12,711 | 双轨求值核心（突破 5 万行）；打通具体 `IIR` 字节码执行、跨调用 `CodeSession` 与共享声明目录、列表摘要追加；清理调度与效应环境仍退回树求值，`Value::Pointer` 仍在 |
| `comptime_executor` | 258 | **0** | 429 | 纯 `Type` 结果缓存器；**持续 0 改动** |
| `iir` / `materialization` | 18,760 | +414 | 3,433 | 首次引入跨阶段共享 `TypeInterner`，驻留闭合可调用签名与模板逻辑 `TypeRef`、共享冻结实例输入帧（`616901b8`）；`FunctionInstance` 仍直接包裹 `nir::program::Function` |
| `verification_core` / `program_verification` | 76,274 | +422 | 5,137 | 仿射移动、有界递归文本转移栈（`1e26ccde`）与内存效应验证（仍含 35+ 处裸指针 `usize` 键） |
| `codegen` / `luna` | 30,282 | +357 | 281,388 | LLVM 后端与单二进制 CLI（子命令诊断隔离 `ef7ff93e`、`memoization.rs` 接入 `CodeSession`） |
| **Rust 编译器合计（30 Crates）** | **365,047** | **`+9,239`** | **367,376** | **总计 732,423 行 Rust 代码（较午间净增 +12,696 行）** |
| `library/` 六大内置包（40 个 `.fl`） | **4,271** | **`+151`** | — | `builtin` 16 文件 2,077 行（集中 `bindings.fl`）、`meta` 15 文件 2,086 行（+160）、`build` 72 行、`attrs` 24 行、`std` 10 行（空壳）、`verification` 2 行 |

---

### 1.3 十二维设计—实现符合度全周期演进对比总表

下表将前日初查（`2026-10-29`）、今日午报（`a4b51d13` / `4c22288c`）与今晚最新基线（`414e2017`）在 12 个核心维度上的真实状态并列核对：

| 维度编号与评估域 | 权威设计契约（`docs/` & `AGENTS.md`） | 今日午报（`a4b51d13` / `4c22288c`）状态 | 今日晚报（`414e2017`）真实状态与定性 |
|---|---|---|---|
| **D01** Comptime 统一字节码 VM | 基于 `IIR` 的单一真实字节码 VM，消除 AST 树遍历双轨求值 | `self.graph.is_some()` 100% 禁用字节码；直编 `nir::Expr`；保留 3 类 `Arc<Expr>` 与 15 种未覆盖节点 | **物化 `IIR` 首次跑通字节码，双轨架构仍在**：`4257d9c1`/`8396e94a` 移除了 `self.graph.is_none()` 门控，具体 `IIR` 实例已可走字节码；但仍编译 `IIR` 内包裹的 `nir::Expr`，清理调度与代数效应仍 100% 退回 5.02 万行树解释器，3 类 `Arc<Expr>` 与 15 种未覆盖节点仍在 |
| **D02** VM 实例生命周期、代码缓存与记忆化 | 跨查询持久化 VM 世界与字节码；纯 `Type` 调用按完整编译期输入记忆化 | 每次查询从零重建 `Interpreter` 丢弃字节码缓存，跨查询命中率 0% | **源码快照级 `CodeSession` 与声明目录实现跨调用共享**：`a9e11d84`..`798cf6cd` 在 `memoization.rs` 中跨调用保留字节码、最多 64 个闭合泛型特化体与共享声明索引；但 `IIR` 图会话、生成包与 `invocation.rs` 直接调用未共享 `CodeSession`，Trait 证据与 VM 执行壳体仍按次重建，`comptime_executor` 0 改动 |
| **D03** Elaboration—VM 交织调度与容器复杂度 | 局部未决依赖协程挂起恢复；容器原语具备合理渐近复杂度 | 无跨层协程挂起；`list_append` 每次全表扫描计费致循环追加恒为 $\Theta(N^2)$ | **闭合列表追加消除重复前缀扫描，仍无协程挂起**：`2340d9d8`/`19d414b0` 用列表摘要与槽位移动计费消除了无抽象参数时的前缀重复检查（含抽象参数作用域仍走全表遍历，逐元素准入仍在）；跨 Elaboration 协程挂起仍为 **0%**，5 套前端求值器继续并存 |
| **D04** `Tuple` 与 `meta.List<Type>` 零特判通用机制 | 普通绑定、通用 NF 值参数、无专用角色或裸指针特判 | 冻结载体已合流至 `NominalValue`，但存留 `Role` 三分表、`NormalFormArgument` 与 11 处 VM 裸指针键 | **清零了 VM 内 11 处 AST 裸指针键，特权角色与微 AST 仍在**：`977f777c` 改用结构路径标识彻底消除 `comptime_interpretor` 内 11 处 `*const A as usize`；但 `BuiltinCallable::{List,Tuple}`、`Role::{Opaque,Tuple,TypeList}`、`Term::Tuple`/`TupleValue` 三重表示、13 处 `H::List` 硬编码与 `NormalFormArgument` 仍在 |
| **D05** 通用 Normal Form 头部保留与值参数域 | 源语言用户 NF 头不展开；任意合法编译期值可按签名作 NF 输入 | 误判/受限于内置布局；封锁开放依赖 `Tuple<.Es = Es>`、用户 NF 形参域与闭包/`Code` 冻结 | **开放依赖 `Tuple` 与用户不透明 NF 形参域已准入，用户 NF 具体值冻结仍缺位**：无圆括号 `pure comptime fn F<T> -> Type` 保留源语言 NF 头，`af06c555` 准入了 `<Es: List<Type>, x: Tuple<.Es = Es>>` 与 `<T, x: Identity<T>>` 形参域；但**用户不透明 NF 类型仍无法构造或冻结具体值**，捕获闭包/`Code` 冻结与动态 NF 具名实参仍不支持 |
| **D06** 两层类型表示（`TypeCore` / `TypeRef` / `EnvironmentPlan`） | 可 intern 带洞 `TypeCore` + 引用端替换 `TypeRef` + `EnvironmentPlan` | `TypeCore`/`TypeInterner` 生产代码 **0 引用**；`EnvironmentPlan` 0 出现 | **破冰接入 `IIR` 闭合签名与模板存储，前端与孔洞环境仍为 0%**：`55b759d6`..`d5fbfc2e` 在 `materialization`/`iir` 中用 `TypeInterner` 驻留无孔闭合 `TypeRef`；但前端 `elaboration`/`type_resolution`/`ptc` 仍 100% 用 43 变体裸树 `Term`，运行时孔洞与 `EnvironmentPlan` 仍为 **0%** |
| **D07** 依赖参数域与运行时依赖类型（`lift`） | 通用编译期依赖域 + `lift` 运行时依赖类型与 `IIR` 保留合法 runtime 依赖 | 运行时依赖类型 `lift` 为 0% | **完全未变（运行时依赖类型 `lift` 仍为 0%）** |
| **D08** `BitVec<n>` 参数化与开放泛型 | 任意符号编译期位宽 `BitVec<n>` 在类型签名与值表达式中统一成立 | 值表达式动态位宽可用，静态开放类型签名拒绝符号位宽 `BitVec<n>` | **完全未变**：`Primitive::BitVec(usize)` 仍拒绝开放类型签名中的符号位宽 `n` |
| **D09** PTC 命题类型约束求解器 | 增量 CDCL 核心 + 19 类规范原子 + 11 个可插拔理论求解器 + `Type` 解提取 | 仅 4 类原子，朴素队列，无布尔子句与 CDCL | **CDCL 内核与增量同余闭包重大跃迁，原子覆盖与 `Type` 解提取仍缺**：午后 `+2,980` 行建成 Tseitin 根子句、双文字监视学习子句、First-UIP 回跳与脏节点同余闭包；但仍仅 **4 类 `Atom`**（缺 15 类）、行/Trait/整数理论非增量、无跨查询状态，且 **`Type` 模型解提取尚未实现** |
| **D10** 增量 Query 架构（`incremental-queries.md`） | 细粒度查询依赖图、持久化指纹比对与跨会话增量失效复用 | `query` 底座支持单实例失效，但 `middle::Db` 全编译器仍仅 `hir_package` 1 个查询 | **完全未变（午后 0 改动）**：全编译器仍仅 `hir_package` 1 个查询，每次编译仍新建一次性 `Db` |
| **D11** CMTT、反射、构建器、属性 ABI 与宏系统 | 完整 CMTT 模板/派生、全量反射、泛型与代码构建器、ABI 降码、两类宏 | CMTT 开放 `Type` 受限；单态 `Struct`/`Enum` 构建；反射 7 函数；ABI 未降码；两类宏 0% | **仅局部修补，核心缺口未变**：`f009c624` 修复 CMTT 值引用接收者，`eed63457` 增加 `StructBuilder` 字段区间编辑；模板/派生 `"not implemented"`、单态构建上限、46 行 7 函数反射、ABI 未降码与 **0% 宏系统**均未变 |
| **D12** 编译期无指针纪律与六大内置包协同 | comptime 无指针；双阶段同名方法走双 Trait；`'builtin` 集中不重复；`std` 完整可用 | `str` 双 Trait 与旧 `AGENTS.md` 冲突；7 文件 21 处散落 `'builtin`；`Value::Pointer` 仍在；`std` 10 行 | **`AGENTS.md` 规则同步且清理了 `builtin`/`meta` 重复绑定，其余偏离仍在**：`0e064fb4` 确认双 Trait 规则并集中 `builtin/bindings.fl`，`1a1c770e` 拆分 `ComptimeListPatternView`；但 `attrs`/`build` 仍留 **4 文件 15 处非集中/重复 `'builtin`**，32 项 `TyPlaceholder`、`Value::Pointer`、运行时 `str` 区域检查失败、双份 `math` 与 10 行空壳 `std` 未变 |


---

## 第二章：Comptime 虚拟机午后突破（物化 `IIR` 字节码接通、`CodeSession` 跨调用保留、裸指针键清零与摘要追加）及残余双轨架构深度评估

今日下午 `12:16` 至 `19:00` 之间，编译器在编译期执行引擎（`comptime_compiler`、`comptime_interpretor` 与 `luna/src/memoization.rs`）上连续投入了 30 余次提交，直接回应了此前报告所记录的多项具体运行瓶颈。本节逐层对账这些午后改动在代码层面的真实落地范围与尚未消除的结构性偏离。

### 2.1 `self.graph.is_none()` 门控解除：具体物化 `IIR` 实例首次跑通字节码，但双执行载体与 `nir::Expr` 直编架构仍存

在今日午间及更早的三个检查截面中，`Interpreter::bytecode_invocation_available` 一直包含硬性条件 `&& self.graph.is_none()`，导致一切经过 `materialization` 生成 `iir::Package` 的编译期会话 100% 禁用字节码、无条件落回树遍历解释器。

今日 `12:16` 提交 `4257d9c1`（`feat(comptime): execute concrete IIR instances through bytecode`）与随后 `17:05` 提交 `8396e94a`（`fix(comptime): execute contextual IIR inputs in bytecode`）正式改写了这一入口。核查晚间 `compiler/comptime_interpretor/src/bytecode.rs:743-748`：

```rust
pub(super) fn bytecode_invocation_available(&self) -> bool {
    self.comptime_only
        && self.bytecode_enabled
        && self.cleanup_schedule.is_none()
        && self.effect_state.environment.is_empty()
}
```

1. **已落地的真实进展**：
   - 在 `compiler/comptime_interpretor/src/iir_execution.rs`、`function_instances.rs` 与 `trait_methods.rs` 中，字节码函数操作数与 Trait 方法操作数现可直接从已校验的 `iir::Package` 实例表与分派表中解析目标实例，不再强制依赖源包声明元数据；
   - 具体物化 `IIR` 函数体、默认实参、闭包隔离与上下文 `IIR` 输入现已能在 `self.graph.is_some()` 会话中进入字节码分派循环并按实例特定身份缓存已编译 `Arc<Program>`。

2. **依然存在的四大双轨与层次偏离**：
   - **字节码编译器依然没有建立在独立后端 `IIR` 之上，而是借道编译 `iir::FunctionInstance` 内原样包裹的前端 `nir::Expr`**：`compiler/comptime_compiler/Cargo.toml` 依然不依赖 `iir` Crate；之所以 `4257d9c1` 能在 `IIR` 会话中跑字节码，恰恰是因为 `iir::FunctionInstance` 内部至今原封不动地包裹着前端 102 变体的 `nir::program::Function`（见第六章 `6.4` 节），字节码编译器只是取出了其中包裹的 `nir::Expr` 进行编译；
   - **树遍历参考解释器不仅未退场，总规模反而首次突破 5 万行大关**：`compiler/comptime_interpretor/src/` 从午间的 `45,986` 行进一步增长至 **`50,235` 行**，树遍历引擎 `self.eval` 依然是所有差分校验与回退路径的必选主干；
   - **清理调度与代数效应上下文依然 100% 硬性关闭字节码**：如上述第 `746-747` 行所示，只要存在资源清理调度表（`self.cleanup_schedule.is_some()`）或活跃代数效应处理器环境（`!self.effect_state.environment.is_empty()`），或处于混合阶段（`!self.comptime_only`），字节码依然被整体关闭；
   - **3 类内嵌原始 `Arc<nir::Expr>` 载体与 15 种整函数回退节点仍在**：午间 `e727195d..91d0c318` 剥离了叶子模式、常量与 Trait 方法三处 AST 载体，但（1）`Op::TypeInputPlan { expression: Arc<Expr>, .. }`（今日 `850dbbec` 仅将环境导入收敛为按自由依赖按需导入，仍原样持有 `Arc<Expr>`）、（2）特化前的缺省参数模板 `Arc<Expr>`、以及（3）`closures::Constructor` 中未预编译的原始闭包体 `Arc<Expr>`（今日 `db34ad98` 仅将快照包装闭包编译入字节码）依然驻留在指令描述符内；代数效应全族、底层指针读写族与 `PatternKind::CodeEvidence` 等 15 类表达式/模式节点仍触发整函数回退 `self.eval`。

---

### 2.2 `CodeSession` 与跨 VM 共享声明索引（16 次提交）的复用范围及未覆盖盲区核查

针对此前“每次编译期查询从零构造 `Interpreter` 并在返回时销毁全部 `bytecode_cache` 与声明目录，跨查询复用率为 0%”的瓶颈，今日下午提交链 `a9e11d84`、`df7edf29`、`dbfa3291`、`884a4fe7`..`798cf6cd`、`7b9dc0a5`、`29ebee5c`、`901c5965`、`e06e0b61` 构建了一套源码快照绑定的会话复用层：

1. **已落地的跨调用共享能力**：
   - 新增 `compiler/comptime_interpretor/src/code_session.rs`（配合文档 `development/comptime-code-sessions.md`）：`CodeSession` 持有一个不可变 `Arc<nir::program::Package>` 快照及其绑定的有界字节码缓存（权重上限 `100,000`，支持过期弱引用优先回收 `7b9dc0a5` 与按最近使用顺序 LRU 驱逐 `29ebee5c`，见 `bytecode.rs:616-652`）、缺省参数特化代码缓存，以及最多 **64 个**闭合无捕获泛型声明特化体（`df7edf29`、`e06e0b61`）；
   - `884a4fe7`..`798cf6cd` 将不可变源码包的源函数索引、带类型运行时与效应声明索引、声明域与方法元数据、名义布局（支持局部生成定义 overlay `5ecbf84e`）、`newtype`/类型别名索引、`NormalForm` 目录以及 Trait 方法绑定器目录抽为跨 VM 共享结构；
   - 在驱动层 `compiler/luna/src/memoization.rs:587` 中，无物化图的源码编译期求值已改走 `Interpreter::for_comptime_in_session(prepared.as_ref(), code_session, &mut vm_budget)`，即使被调函数返回非 `Type` 值（绕过结果记忆化），也能在同一 `CodeSession` 内跨次调用复用已编译字节码。

2. **客观核实的四大未覆盖边界（与 `development/comptime-code-sessions.md:48-58` 双向印证）**：
   - **物化 `IIR` 图会话、动态生成包与 `invocation.rs` 直接调用路径仍未共享跨调用 `CodeSession`**：
     - 在 `compiler/luna/src/memoization.rs:584-588` 中，一旦 `graph` 为 `Some(graph)`（即走物化 `IIR` 路径），代码走的是第 `585` 行 `Interpreter::from_iir_for_comptime_metered(graph, &mut vm_budget)`，**完全不使用 `code_session`**，每次物化图求值依然使用一次性局部字节码缓存；
     - 在同文件第 `682` 行的结果准入校验函数 `admit_memoized_output` 中，依然每次额外新建第二个 `Interpreter::for_comptime_in_budget(package, &[], budget)`；
     - 在 `compiler/luna/src/invocation.rs:186-189` 的普通编译期调用入口中，无论 `Some(graph)` 还是 `None`，依然调用无会话的 `Interpreter::from_iir_for_comptime` / `Interpreter::for_comptime`；
   - **并非持久化 VM 实例，Trait 证据与执行壳体仍按次重建**：`CodeSession` 只出借代码与静态声明索引，每次调用依然新建并销毁 `Interpreter` 执行壳体，且 Trait 实现证据表仍在每次 VM 初始化时重建；
   - **`compiler/comptime_executor`（258 行）持续 0 改动**：顶层纯 `Type` 结果缓存器仍仅限全 `Sort::Type` 实参，且 `set_scope` 整表清空；
   - **跨 Elaboration 局部未决依赖的协程挂起/恢复机制仍为 0%**：`CodeSession` 不保留任何挂起帧或局部存储，VM 遇到未决推断变量仍无法向 Elaboration 交出控制权并原地恢复。

---

### 2.3 `comptime_interpretor` 内 11 处宿主裸指针键清零与全仓其余裸指针键存留核查

今日 `16:30`–`16:45` 提交 `977f777c`（`refactor(comptime): identify staged inputs by structural paths`）与 `98cd75f0`（`refactor(comptime): complete staged identities from compiled shapes`）彻底清理了午报第三章与第七章重点记录的一处脆弱耦合：
- **解释器分阶段输入层清零**：此前分布在 `normal_inputs.rs`（3 处）、`comptime_interpretor/src/lib.rs`（7 处）与 `staged_bytecode.rs`（1 处）共 **11 处**将 `&NormalFormArgument` 强转为宿主机内存裸指针 `input as *const A as usize` 充当 `BTreeMap` 查找键的代码已被全部删除，替换为编译期按 AST 结构位置编码的确定性路径标识，检索 `compiler/comptime_interpretor/` 与 `compiler/comptime_compiler/` 下的 `as *const .* as usize` 现已返回 **0 命中**（注：`bytecode.rs:657, 675` 中 `CodeCache::owned` 使用 `Arc::as_ptr(body) as usize` 作为单进程内哈希桶加速键，但紧跟 `Weak::upgrade` + `Arc::ptr_eq` 活性身份校验，消除了悬垂地址重用误命中风险）；
- **全仓其余子系统的裸指针地址键仍未清理**：在 `compiler/program_verification/src/`（`memory.rs`、`memory/effects.rs`、`moves/effects.rs`、`flow.rs`、`optimization.rs` 共 **35 处以上**）以及 `compiler/luna/src/host/llvm`（**4 处**）中，直接以 `expr as *const Expr as usize` 充当映射表键的做法在晚间基线中依然原封未动。

---

### 2.4 列表结构摘要与容量感知追加计费（10 次提交）的真实渐近复杂度边界，及内部指针残留

针对此前“`list_append.rs` 每次追加执行 3 遍全表扫描并按完整合并长度扣费，导致循环 `append` 严格呈 $\Theta(N^2)$”的问题，今日下午提交链 `307223aa`、`a9752207`、`2340d9d8`、`763366fe`、`84591329`、`5ac13b77`、`ef7b8880`、`4f02965d`、`19d414b0`、`f484cb1c` 对不可变列表的底层存储与追加计费做了深度改造：

1. **已落地的闭合纯值快速路径**：
   - 底层列表容器维护了变更感知的结构摘要 `values.summary()`（记录树高与闭合表示工作量，并在追加回滚时保留前缀摘要 `763366fe`）；
   - 在 `compiler/comptime_interpretor/src/list_append.rs:35-50` 中，当满足 `self.comptime_only && self.abstract_type_parameters.is_empty() && self.abstract_value_parameters.is_empty()` 且摘要树高未贴近深度上限时，`check_list_append` 跳过对已有前缀的 `check_borrowed_representation` 重复全表遍历；
   - 在第 `83-116` 行的 `charge_appended_list` 中，原先无条件扣除完整合并列表长度 `count + 1` 的逻辑改为按实际发生移动或扩容搬移的槽位数 `moved.saturating_add(1)`（容量充足原地追加时仅计后缀槽位，触发 `Vec` 倍增扩容时计搬移槽位，均摊为线性）加上 `scoped_representation_work` 计费。

2. **精确核实的残余边界**：
   - **含抽象泛型/编译期值参数的作用域仍退回全表扫描**：如 `list_append.rs:35-38, 105-110` 所示，只要当前求值处于携带抽象类型参数或抽象值参数的开放/依赖作用域内（注释明文：`"Scoped evidence is never reused"`），`summarized` 即为 `false`，且 `scoped_representation_work` 仍须检查嵌入的抽象类型证据，无法享受闭合常数摘要跳过；
   - **普通非融合 `concat`（如 `Object.filter` / `flat_map` 中的循环 `output.concat`）与逐元素类型准入未变**：正如 `19d414b0` 提交说明 `Limitations` 所如实披露：`"Per-element admission remains. Ordinary concatenation and legacy pointer accounting are unchanged; no linear total construction claim is made."`
   - **违背“comptime 无指针”语义边界的 `Value::Pointer` 与预算逃生门依然存活**：`comptime_interpretor/src/lib.rs` 中的 `Value::Pointer(PointerValue)` 及指针读写分支，以及 `luna/src/{invocation,memoization}.rs` 挂载的 `with_budgeted_pointer_copy_permission` 在晚间基线中未做任何删减。


---

## 3. NormalForm 通用机制与 `Tuple` / `meta.List` 特判残留深度评估

Flurry 语言设计最核心的公理之一，是在语法、求值与类型身份上把“类型构造子”彻底统一为普通编译期函数或值构造：正式规范 `docs/type/type-calculation.md`、`docs/type/tuple.md` 与 `AGENTS.md` 第 5 节明确规定，Normal Form（NF）的头不展开（`Identity<T>` 不因函数体返回 `T` 就与 `T` 相等），NF 参数按签名接收普通 `comptime` 值（`meta.List<Type>` 及其值不例外），`Tuple` 通过集中绑定 `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;` 提供，且**不得为 `Tuple`、`meta.List<Type>` 或其他具体库定义设计特异的语言规则**。本节对今日晚间基线在 NF 机制上的真实推进与深层结构特判进行逐层核对。

### 3.1 源码 NF 头与函数体不展开语义的真实语法边界核实

在深入排查 `compiler/luna/tests/normal_form_domains.rs:25-74` 与 `development/normal-form-value-inputs.md:55-96, 201-225` 后，首先需要澄清 Flurry 源码中“产生不透明 NF 头的类型函数”与“直接展开函数体的普通编译期函数调用”在当前前端中的精确区分：

1. **无运行时/值参数括号 `()` 的纯子句类型构造签名（`pure comptime fn Identity<T> -> Type { T }`）**：
   - 当源码声明不带 `()` 参数列表、仅携带尖括号子句 `<...>` 且结果域为 `Type` 的纯编译期函数时，前端将其登记为不透明的 Normal Form 构造头（并允许通过常量绑定建立已解析别名 `NormalFormFunction(signature, collector)`）；
   - 在求值与类型归一化期间，调用 `Identity<bool>` 产生的是保留 `head = Identity` 的 `nir::Term::NormalForm`，**不会展开其函数体 `{ T }`**。在 `compiler/luna/tests/normal_form_domains.rs:58-74` 的拒绝测试中，对期望参数域为 `Identity<bool>` 的 `Key<T, value: Identity<T>>` 传入字面量 `Key<bool, true>` 会被类型检查器严格拒绝，证明 `Identity<bool>` 与 `bool` 在类型身份上确实保持不等；
2. **带 `()` 调用括号的普通编译期函数（`pure comptime fn Compute<T>() -> Type { T }`）**：
   - 带 `()` 的调用 `Compute<bool>()` 被视作普通编译期值求值表达式，解释器直接执行函数体并将返回值 `bool` 作为结果类型，不形成以 `Compute` 为头的 `Term::NormalForm`。

这一区分表明：在“保留源码声明的 NF 头身份、阻止函数体透明展开、支持常量别名转发与局部泛型 NF 头参数绑定”这一语法与头部身份层面上，当前前端与 `AGENTS.md`“Normal form 的头不展开；`Identity<T>` 不因函数体返回 `T` 就与 `T` 相等”的要求是一致的。真正的偏离不在“头部是否展开”，而在**谁拥有值布局、谁能冻结具体值、以及参数如何跨过编译期与类型层边界**。

### 3.2 下午 `af06c555` 打通的开放依赖 `Tuple<.Es = Es>` 与不透明 NF 参数域

在今日午报基线 `4c22288c` 时，`compiler/nir/src/normal_forms.rs` 中的参数域准入检查 `admit_normal_form_value_domain_in_scope` 存在一处硬性阻塞：当某个 NF 参数域在签名前缀仍是开放依赖形态（例如 `<Es: meta.List<Type>, value: Tuple<.Es = Es>>` 或 `<T, value: Identity<T>>`）时，准入器因尚未拿到具体闭合的元素列表或具体底层布局而直接拒绝声明，导致开放依赖元组域和用户自定义不透明 NF 域连签名声明都无法通过。

今日下午提交 `af06c555`（`feat(nir): admit scoped opaque and dependent NF parameter domains`）修改了 `compiler/nir/src/normal_forms.rs:297-333` 与相配套的求值准入路径：

- **依赖前序刚性参数的 `Tuple` / `List` 域延迟布局校验**：在 `normal_forms.rs:301-319` 中，当 `NormalFormHead::Role(Role::Tuple)` 或 `Role::TypeList` 的内部参数仍引用当前签名作用域内的前序刚性参数（`ty.mentions_rigid(prior_param)`）时，签名准入阶段不再因缺乏闭合布局而直接报错，而是放行该依赖域，留待实参代入后再对具体化后的 `Tuple<.Es = [bool]>` 与实参 `(true,)` 执行布局与值冻结校验。真实 sysroot 示例 `development/examples/sysroot-normal-domains.fl` 与 `normal_form_domains.rs` 已验证 `Key<[bool], (true,)>` 可在 `<Es: meta.List<Type>, value: Tuple<.Es = Es>>` 签名下完成实例化与类型区分；
- **作用域内用户不透明 NF 头参数域放行**：在 `normal_forms.rs:320-330` 中，指向用户源码 NF 头的 `Identity<T>` 被承认为合法的依赖 NF 值参数域，允许在泛型上下文中接收一个静态类型为 `Identity<T>` 的抽象刚性编译期参数并将其原样转发给下游 NF 头（如 `Forward<T, x>` -> `Key<T, x>`）。

### 3.3 五道未解除的通用性高墙：内置角色特权表、零用户具体值与三套元组表示

尽管 `af06c555` 打通了上述两类参数域的**声明与抽象转发**，但对照“NF 参数按签名接收任意普通 `comptime` 值、不为 `Tuple` 和 `meta.List` 设特异规则”的最终设计，晚间基线在 `nir`、`elaboration` 与 `materialization` 中依然横亘着五道结构性的通用性高墙（其中前四项在仓库自身的 `development/normal-form-value-inputs.md:214-219` 中亦有印证）：

1. **用户自定义不透明 NF 类型无法构造或冻结任何具体值（零具体居民）**：
   - 虽然现在可以声明 `<T, value: Identity<T>>` 并转发抽象参数 `x: Identity<T>`，但整个语言与编译器中**没有任何机制能够构造出一个类型为 `Identity<bool>` 的具体编译期值，也无法将任何具体值冻结进 `Identity<bool>` 参数槽**；
   - 根本原因在于 `compiler/nir/src/normal_forms.rs:13-76` 的内置角色特权表：只有命中 `BuiltinCallable::List` -> `Role::TypeList`、`BuiltinCallable::Tuple` -> `Role::Tuple` 以及少数内置不透明头的类型才拥有编译器硬编码的值表示与冻结逻辑。用户源码定义的 `Identity<T>` 在编译器内部没有关联任何值构造器或结构化冻结协议，因而是一个“只存在抽象变量、不存在任何具体值”的空壳值域。

2. **捕获环境的闭包（`Closure`）与代码块（`Code`）仍无法作为 NF 实参冻结进 `nir::Term`**：
   - 在编译期 VM 内部，`Value::Closure` 和 `Value::Code` 是一等公民；但在跨入类型层冻结为 `nir::Term` 时，只有无捕获的具名函数引用（`Term::FunctionValue`）或经由常量工厂快照退化的 `ClosureSnapshot` 能通过冻结边界，携带活跃词法捕获的普通编译期闭包与 `Code` 值仍被 `normal_forms.rs` 拒之门外。

3. **动态局部 NF 被调值缺失具名参数与混合展开元数据**：
   - 当 NF 头不是静态已知的顶层声明，而是通过高阶类型参数或局部常量传入的动态 NF 值 `F` 时，调用端无法解析具名参数赋值（如 `F<.Es = Es>`）或混合位置/具名展开，`AGENTS.md` 所要求的“已有完整参数列表时优先具名赋值 `Tuple<.Es = Es>`”一旦落到高阶抽象 NF 变量上即告失效。

4. **独立于普通表达式之外的第二套微缩 AST `NormalFormArgument` 与 13 处 `H::List` 硬编码原封未动**：
   - `compiler/nir/src/program.rs:340-378` 依然保留着专供 NF 参数使用的 `pub enum NormalFormArgument`（仅含 `Term`、`Value`、`ListLiteral`、`FunctionValue`、`ClosureSnapshot`、`Concat` 等有限变体），与主语言 102 个变体的 `nir::Expr` 平行割裂；
   - `compiler/elaboration/src/` 中针对 `BuiltinCallable::List` / `H::List` 的 **13 处专用分支**（分布在 `normal_terms.rs`、`clauses/list_concat.rs`、`call_checking/normal_forms.rs` 等文件）在今日下午 **0 处删减**，列表拼接模式匹配与变参收集依然绑定在内置 `List` 身份之上，任何用户自定义的同构序列容器均无法接入。

5. **`Tuple` 在 `nir::Term` 中的三重分裂表示与实例化键折叠原封未动**：
   - 晚间基线的 `compiler/nir/src/types.rs` 中，元组依然同时存在三种互不统一的表示：`Term::NormalForm { head: Role(Tuple), .. }`、`Term::Tuple(Vec<Term>)` 与 `Term::TupleValue { .. }`；
   - `compiler/elaboration/src/normal_terms.rs` 与 `compiler/materialization/src/lib.rs` 依然执行双向重写与 `InstanceKey` 专用折叠，将内置 `Tuple` 从普通 `Term::NormalForm` 降级为专用结构节点。这种“源码表面绑定为 `pure comptime fn<...Es: meta.List<Type>> -> Type`，编译器内部立刻识别内置角色并拆入专用 AST 变体”的双轨结构在晚间基线中保持不变。

---

## 4. 类型内部表示（`TypeCore` / `TypeRef`）、运行时依赖类型与 PTC 求解器晚间评估

本节聚焦类型系统的三大支柱：可驻留带洞类型核 `TypeCore` / `TypeRef` 的首次生产接线、运行时依赖类型（`lift` / 符号位宽 `BitVec<n>`）的真实状态，以及今日下午投入最大的子系统——命题类型约束求解器 `compiler/ptc` 的 CDCL 架构跃迁。

### 4.1 `TypeCore` / `TypeRef` 首次接入 `IIR` 的精确边界与运行时依赖类型零实现现状

在今日午报及更早的三份报告中，`compiler/nir/src/types.rs` 里定义的 `TypeCore`、`TypeHole`、`TypeRef` 与 `TypeInterner` 处于“仅在单元测试中自我验证、全编译器生产流水线零消费者”的孤岛状态。今日下午的 7 个提交（`55b759d6`、`9a68e3a6`、`a0a0654e`、`d5fbfc2e`、`f4bede56`、`93e3717a`、`866caf0d`）**首次将 `TypeInterner` 与 `TypeRef` 接入了 `materialization` 与 `IIR` 生产代码**：

1. **已落地的两处 `IIR` 生产接线与准入安全边界**：
   - `compiler/materialization/src/lib.rs:114, 410` 在物化上下文中创建并跨 `IIR` 阶段复用了单一的 `type_cores: nir::TypeInterner` 驻留池；
   - 第一处消费者是 `compiler/iir/src/lib.rs:41-60` 中的冻结可调用体身份签名：`iir::CallableIdentity` 的 `signature` 字段从原先裸持有的 `nir::Term` 切换为 `nir::TypeRef`，并在 `comptime` 类型准入时直接借用已驻留签名（`9a68e3a6`），省去了重复克隆整棵类型树；
   - 第二处消费者是 `compiler/iir/src/template_storage.rs:10, 177` 中的模板存储逻辑类型：`logical_type` 字段切换为 `nir::TypeRef`，使共享相同逻辑类型核的模板存储条目直接复用同一个 `TypeCoreId`；
   - 此外，`f4bede56`、`93e3717a`、`866caf0d` 在 `nir` 类型驻留入口补齐了深度、节点数与引用端展开的预检上限（preflight bounds），防止恶意或病态嵌套类型在分配 `TypeCore` 前耗尽内存。

2. **必须如实划清的三条硬边界**：
   - **当前 100% 生产 `TypeRef` 均为“零洞闭合类型”（`TypeRef::bind(core, vec![])`）**：查阅 `iir/src/lib.rs`、`template_storage.rs` 与 `materialization/src/lib.rs` 的全部构造点可见，所有进入 `TypeInterner` 的生产类型都必须先通过“无环境依赖、无未决推断变量、完全闭合”的校验，随后以空实参表 `vec![]` 绑定；任何携带局部环境依赖或运行时洞的类型在驻留前即被显式拒绝。换言之，`AGENTS.md` 第 5 节与 `docs/compiler/type-intern-and-runtime-dependent-types.md` 设计 `TypeCore` + `TypeRef` 时最核心的目标——**“运行时依赖类型使用可 intern 的带洞结构与引用端 substitution；共享 core 不等于完整类型相等，环境取得另行保持（`EnvironmentPlan`）”**——目前仅用到了其“零洞闭合驻留去重”的退化子集，`EnvironmentPlan` 在全仓代码中依然是 **0 处定义、0 处引用**；
   - **前端与求解主干仍是 100% 裸 `nir::Term` 树**：`compiler/elaboration`（`100,744` 行）、`compiler/type_resolution`、`compiler/ptc` 以及 `iir::FunctionInstance` 内部的函数体表达式与局部变量类型，依然 100% 直接克隆和递归遍历拥有 43 个变体的裸 `nir::Term` 枚举树；
   - **运行时依赖类型（`lift`）与开放泛型符号位宽 `BitVec<n>` 仍未实现**：语法层与文档 `docs/type/dependent.md` 规定的运行时值提升 `lift` 在前端求值与 `IIR` 中仍为 0% 实现；`nir::Primitive::BitVec(usize)` 依然把位宽硬编码为编译期常数 `usize`。虽然编译期函数体内部延迟求值可算出具体 `usize`，但在开放泛型类型签名位置书写符号依赖位宽 `fn extend<n: usize>(x: BitVec<n>) -> BitVec<n + 1>` 依然在类型具体化阶段被拒绝。

### 4.2 PTC 命题类型约束求解器的下午 CDCL 架构重构与五项残余语义缺口

今日下午代码量变化最剧烈的单一模块是 `compiler/ptc`：从 `4c43c6eb` 到 `414e2017` 共连续落地 **13 个提交**，`src/` 代码量从午间的 `3,460` 行暴增至 `6,440` 行（净增 `+2,980` 行，`tests/` 亦增至 `3,647` 行），一举拆除了此前维持数日的“深度优先枚举猜测 DPLL 外壳”，建起了真正的 **CDCL（冲突驱动子句学习）+ 增量等式同余闭包框架**。同时，就在晚报撰写收尾时刻（`20:15`），工作区中的配套推断补丁亦作为并发提交 `a86b57d9`（`feat(inference): recover structural inputs from regional equality proofs`）落入 `type_resolution/src/matching/aliases.rs`。

1. **今日下午 `compiler/ptc` 已真实落地的六项核心机制**：
   - **线性 Tseitin 根子句惰性编译与可重放单元传播轨迹**（`boolean.rs` 374 行、`boolean/cnf.rs` 259 行，提交 `4c43c6eb`、`08718f43`、`f9248462`、`2db30571`）：不再靠指数级展开验证源公式模型，而是按索引化布尔骨架生成线性规模的根子句，记录每个单元推导的前置文字原因，并在根冲突发生时按单元依赖图做精确原因切片（dependency slicing）；
   - **显式决策栈帧（Explicit Decision Frames）**（`search.rs` 754 行，提交 `0efdfb1b`）：将原先隐式递归的回溯搜索改写为显式维护决策层级（decision level）与赋值栈帧的迭代状态机；
   - **First-UIP 冲突子句学习与非时序回跳（Backjumping & UIP Restart）**（`learning.rs` 458 行、`conflicts.rs` 132 行，提交 `3e9308b7`、`76a6d906`、`91b12084`、`3158902a`、`2c05fbbe`）：当布尔层或有解释的理论层返回冲突原因集时，按当前决策层逆序消解直至唯一蕴含点（First-UIP），生成带可重放证明痕迹的学习子句，直接跨过无关类型分支非时序回跳至 UIP 断言层重启传播；
   - **双监视文字（Two-Watched Literals）学习子句传播器**（`learning/watches.rs` 257 行，提交 `4369949a`）：为学习子句建立了标准的双监视文字索引，避免每次文字赋值时线性扫描全部已学习子句；
   - **可逆按秩合并等式类与脏父节点增量同余重访**（`theory_state.rs` 340 行、`congruence.rs` 132 行，提交 `4f680fb1`、`414e2017`）：拆除了午报指出的“每次理论检查从零重建 `DisjointSet` 并做 $\mathcal{O}(M^2)$ 全量构造子配对比较”，改为在决策栈上维护可随回跳精确撤销的并查集闭包，且仅重访受等价类合并影响的脏父节点同余对；
   - **顶层匹配向区域等式证明的结构视图恢复**（并发提交 `a86b57d9`，`type_resolution/src/matching/aliases.rs` 87 行）：当直接结构分解在顶层拿不到任何输入提议时，扫描已确立的区域公式中出现的候选类型形状，并调用 PTC 证明蕴含关系后恢复结构输入（严守不把待证需求提升为假设、不拿可满足反例模型充当推断替换的边界）。

2. **对照 `docs/type/propositional-constraints/` 与 `development/ptc.md:49-67` 的五项精确未竟边界**：
   - **原子谓词覆盖率仍停留在 4 / 19（`21.1%`）**：打开晚间基线的 `compiler/ptc/src/lib.rs:32-37`，核心枚举 `pub enum Atom` **一字未增**，依然只有 `TypeEqual(Term, Term)`、`IntLe(IntExpr, IntExpr)`、`Kind { term, kind }` 与 `Trait(TraitConstraint)` 四种原子；正式规范 `docs/type/propositional-constraints/atoms.md` 定义的 **19 种规范原子（`A01`–`A19`）** 中，其余 15 种（子类型/转换关系、字段与方法存在性、元组投影与长度谓词、错误集包含与代数效应行谓词、资源阶谓词、`BitVec` 位宽算术关系等）尚未进入 `Atom`；
   - **行理论、Trait、Kind 与整数理论仍非增量状态机**：虽然基础类型等式用上了可逆并查集与脏父同余，但 `development/ptc.md:53-57` 与 `theory_state.rs` 明确显示，错误行/效应行归一化仍执行全量配对扫描，Trait、Kind 与线性整数差分约束（`IntLe`）每次检查仍按当前赋值重算，尚未纳入可逆增量轨迹；
   - **根子句与学习子句尚未统一到同一条持久化赋值轨迹（Unified Trail）**：当前实现中，双监视文字仅挂载在学习子句上并通过赋值快照同步，而根公式传播每次仍重建辅助 Tseitin 文字赋值，二者尚未合并为单一持久化文字轨迹；
   - **子句学习严格局限于单次查询内部，且搜索栈帧无法向 Elaboration 挂起让出**：学习子句在单次 `entails` 查询返回后即被丢弃，不存在跨查询的增量会话、激活守卫（activation guards）或与 `elaboration` 交织挂起再恢复的协程帧；
   - **存在量词 `Type` 模型解提取（Witness Extraction）仍为 0% 实现**：无论是 `414e2017` 的 PTC 内核还是 `a86b57d9` 的 `matching/aliases.rs`（其提交限制节亦明言：`"This recovers proved structural views, not general existential Type model solutions"`），PTC 目前只能回答布尔蕴含判定（`Yes` / `No` / `Unknown`），尚不能从析取或蕴含约束的唯一模型中直接求解存在类型变量 `?T` 的见证解并回填给推断存储。


---

## 5. Elaboration 与 Comptime 交织协议、按需查询引擎及分期元编程（CMTT）晚间评估

Flurry 编译架构的核心控制流契约由 `docs/compiler/architecture.md`、`docs/comptime/overview.md`、`docs/comptime/staging.md` 与 `AGENTS.md` 第 5 节共同确立：**Elaboration 与 `comptime` 求值／调用按需细粒度交织；依赖图由统一按需查询（Query）数据库驱动；冻结稳定残余和契约，不冻结活动推断变量、等待者或候选事务；分期代码生成遵循上下文模态类型论（CMTT）的 `quote` / `splice`、`Code`、类型反射、结构化定义构造器与编译期宏体系**。本节对这组中枢管道在晚间基线中的实际面貌逐一核验。

### 5.1 十万行 `elaboration` 的五重求值器、三重值转换管道与单查询 `middle::Db`

在今日下午 79 个（含并发收尾共 80 个）提交中，`compiler/elaboration` 仅随外围 NF 域准入与结构匹配做过小幅联动，`src/` 总行数从午间的 `100,664` 行微增至 `100,744` 行；而 `compiler/query`（`388` 行）与 `compiler/middle`（`114` 行）在今日下午 **0 提交、0 行改动**。因此，前端交织与查询调度层的整体架构保持了午报揭示的双轨形态：

1. **五套平行局部求值器与三套跨阶段值转换管道原封未动**：
   - 在 `comptime_interpretor` 主虚拟机之外，`compiler/elaboration/src/` 内部依然维持着五套针对特定语法位置各自运转的局部求值/归约器：子句级常量折叠、类型表面项局部求值、`normal_terms.rs` 的 NF 实参归约、模式边界常量求值以及属性参数预求值；
   - 在类型层 `nir::Term`、`NormalFormArgument` 与解释器运行时 `comptime_interpretor::Value` 之间，编译器依然并行维护着三套彼此独立、手工同步的值转换与恢复通道（`normal/values.rs`、`normal_terms.rs` 与 `scoped_restore.rs`）。每次新增一种可跨边界的编译期结构（例如今日下午的依赖元组域或不透明 NF 域），都必须在多套转换表之间同步增补映射规则。

2. **`compiler/query` 与 `compiler/middle::Db` 依然只有唯一一个 `hir_package` 查询**：
   - 打开晚间基线的 `compiler/middle/src/lib.rs`（共 114 行），全局查询数据库 `middle::Db` 注册的查询条目依然**仅有 `hir_package` 一项**（负责将 AST 降级为包级 HIR）；
   - 从 HIR 之后的名称解析、声明签名 elaboration、编译期函数求值、Trait 求解、PTC 蕴含判定到 `materialization` 与 `IIR` 生成，**100% 仍由 `luna` 驱动层按阶段顺序批处理推进**，每次编译均新建空白 `Db`，不存在细粒度声明级按需查询图，也不存在跨编译会话的磁盘增量指纹持久化；
   - 在交织粒度上，`elaboration` 内部虽具备针对未决类型推断变量的局部等待队列（waiters）与候选事务回滚，但跨进 `comptime_interpretor` 的边界依然遵循“先由驱动器或宿主回调收齐闭合实参并搭建求值世界，跑完整个编译期调用拿到完整 `Value` 后，再一次性冻结回 `elaboration`”的同步请求—响应模式，VM 栈帧本身无法在遇到未决推断变量时挂起并把控制权交还给类型推断器。

### 5.2 CMTT 分期代码、定义构造器（Builders）、反射、属性 ABI 与编译期宏晚间评估

今日下午有 9 个提交触及了 CMTT 分期代码、闭包物化与 `meta.definitions.StructBuilder`，修复了多处边界缺陷，但元编程各子层之间的完成度落差依然十分显著：

1. **今日下午在 CMTT、物化与 `StructBuilder` 上的真实推进**：
   - **CMTT 生成器值引用接收者修复**（`f009c624` + `b5eedb9d`）：修复了在 `quote` / 分期代码生成器上下文中通过值引用修改接收者时丢失原位更新语义的问题，并补齐了不透明域与展开接收者的契约测试；
   - **分期结果中的捕获闭包、`Object` 与精确十进制 `Float` 物化保真**（`04ab9b09` + `dfc9d56d`）：修复了 `compiler/materialization` 在将编译期产出的分期闭包（staged closure results）降级到后续阶段时遗漏词法捕获环境的问题，同时保留了嵌套 `Object` 值与精确十进制 `Float` 表示（不再在物化边界退化或丢失精度），并在 `74699719`、`8765a8ea`、`f3c45a4b` 中补齐了隐藏在闭包捕获上下文里的类型依赖校验；
   - **快照包装器与关联初始化器的字节码编译**（`db34ad98`、`6119d675`、`0d7bc521`、`84fa8872`、`ca83fd88`）：将保留的闭包快照包装器、关联常量/字段初始化器以及上下文输入片段纳入了 `comptime_compiler` 字节码缓存；
   - **`StructBuilder` 支持通过 `Object` 描述编辑字段区间**（`eed63457`）：`library/meta/definitions/structs.fl`（从 108 行增至 122 行）新增了以 `Object` 描述批量替换或编辑结构体字段区间的接口。

2. **对照 `docs/comptime/` 规范仍未跨越的六项功能空白**：
   - **开放上下文 `Type` 输入的静态身份限制未变**：`compiler/comptime_interpretor/src/type_inputs.rs:49-50` 依然强制要求跨 `quote` 边界注入的开放上下文 `Type` 具备静态闭合可识别身份，任意动态计算出的开放依赖类型表达式仍受阻拦；
   - **函数模板与派生通道中的硬编码 `"not implemented"` 未变**：`elaboration` 中处理通用源码级函数模板展开（`function_templates.rs`）与通用自动派生（`derivation.rs`）的若干分支依然直接返回 `"not implemented"` 诊断；
   - **源码定义构造器仍局限于单态 `StructBuilder` 与 `EnumBuilder`**：浏览 `library/meta/definitions/`（共 3 个文件：`mod.fl` 5 行、`structs.fl` 122 行、`enums.fl` 107 行），当前仅支持构造**无泛型子句的单态结构体与单态枚举**；`docs/comptime/metaprogramming.md` 规划的带泛型参数/约束子句的类型构造器、`FunctionBuilder`、`TraitBuilder`、`ImplBuilder` 在源码库与编译器钩子中均为 **0% 实现**；
   - **编译期结构反射仅停留在 46 行 7 个只读基础查询函数**：`library/meta/reflection/structure.fl` 今日下午 **0 行改动**（维持 46 行），仅暴露字段列表、变体列表等 7 个表层只读查询，既不支持泛型签名/Trait 约束/方法表/属性元数据反射，也不支持字段投影访问器生成；
   - **函数调用约定属性 `^attrs.abi(.c)` 仍未接通后端 LLVM 调用约定降码**：`library/attrs/` 虽定义了 `CallingConvention` 与 `abi` 属性构造器（遵循 `AGENTS.md` 不引入 `extern` 关键字的设计），但后端 `luna/src/host/llvm` 尚未消费该属性元数据来设置实际的 LLVM C ABI 调用约定与结构体按值传递重排；
   - **构造宏与模板宏（Construction / Template Macros）仍为 0% 实现**：`quote fn` 虽已支持基础分期表达式拼装，但 `docs/comptime/` 中基于词法/AST 变换或声明级模板展开的宏系统在语法、HIR 与 elaboration 中均尚未启动。

---

## 6. 六大内置包（`library/`）、`.symbol'builtin` 集中绑定纪律与 `IIR` 边界晚间全面盘点

`AGENTS.md` 第 3 节与第 5 节反复强调：**“内置包与编译器共同构成主线交付；持续开发时必须兼顾库的实际可用性，不能只推进编译器内部实现”**，且严令禁止在使用处直接写 `.symbol'builtin`，要求所有内置符号必须在六个内置包内部的集中绑定层建立具名绑定后复用，并明确了双阶段同名方法通过 `runtime trait` 与 `pure comptime trait` 分离提供的协议。

### 6.1 六大内置包全量 40 个 `.fl` 源文件逐文件清单（`4,271` 行）

截至晚间基线 `414e2017`，`library/` 下六个内置包共包含 **40 个 `.fl` 文件、总计 `4,271` 行源码**（较午间 `4,120` 行净增 `+151` 行；其中 `builtin` 新增 `bindings.fl`、删除了越界命名的 `meta_list_patterns.fl`，`meta` 新增 `data/patterns.fl` 并扩充了 `text.fl`、`object.fl`、`structs.fl`）。全量逐文件盘点如下：

| 内置包 | 文件数 | 总行数 | 逐文件精确行数与晚间实际交付内容 |
|---|---:|---:|---|
| **`builtin`** | 16 | `2,077` | `lib.fl` (16)、`compiler.fl` (77，集中类型与基础算子绑定)、`bindings.fl` (**新增 10 行**，集中绑定 5 个文本/哈希底层操作)、`prelude.fl` (62)、`resources.fl` (4，`Once` 与全称默认 `impl Once for T where T {}`)、`traits.fl` (46)、`constructors/mod.fl` (11)、`constructors/collections.fl` (15，`Tuple` 集中绑定等)、`constructors/memory.fl` (34)、`numeric/mod.fl` (4)、`numeric/conversions.fl` (599)、`numeric/math_intrinsics.fl` (386)、`numeric/math.fl` (308)、`text/mod.fl` (3)、`text/methods.fl` (373)、`optional_error.fl` (129)；**已删除**午间遗留的 `meta_list_patterns.fl` |
| **`meta`** | 15 | `2,086` | `lib.fl` (7)、`bindings.fl` (93，集中绑定层)、`prelude.fl` (28)、`code.fl` (32)、`types.fl` (75)、`data/mod.fl` (6)、`data/list.fl` (250)、`data/patterns.fl` (**新增 20 行**，`ComptimeListPatternView` 编译期列表模式协议)、`data/object.fl` (**213 行**，下午 `+57` 行，新增可失败有序遍历)、`data/text.fl` (**90 行**，下午 `+68` 行，新增编译期 UTF-8 前缀/后缀/子串查询)、`definitions/mod.fl` (5)、`definitions/structs.fl` (**122 行**，下午 `+14` 行，新增 `Object` 字段区间编辑)、`definitions/enums.fl` (107)、`reflection/mod.fl` (3)、`reflection/structure.fl` (46)、`numeric/mod.fl` (3)、`numeric/scalar_math.fl` (386)、`text_impl/bindings.fl` (**缩减至 2 行**，改为 `pub use builtin.compiler.{...}` 复用)、`text_impl/methods.fl` (598) |
| **`build`** | 4 | `72` | `lib.fl` (6)、`prelude.fl` (3)、`info/mode.fl` (11)、`info/target.fl` (34)、`info/package.fl` (18) —— 仅基础构建模式/目标/包名只读查询 |
| **`attrs`** | 3 | `24` | `lib.fl` (6)、`prelude.fl` (3)、`calling_convention/constructors.fl` (15) —— 仅 `CallingConvention` 与 `abi` 属性壳 |
| **`std`** | 1 | `10` | `lib.fl` (10) —— **完全空壳**（无 `String`、无 `mem` 模块、无容器、无 I/O、无 `std.prelude` 实质内容） |
| **`verification`** | 1 | `2` | `lib.fl` (2) —— 按规范暂缓高级内容，仅保留包入口边界 |

### 6.2 `AGENTS.md` 双阶段 Trait 规则修订、`builtin/bindings.fl` 收敛与 4 文件 15 处 `.symbol'builtin` 违规残留

今日下午围绕内置包架构纪律发生了两项直接针对午报问题的修正，但亦留下了清晰的未收口角落：

1. **已完成的纪律对齐**：
   - **`AGENTS.md` 消除旧条款冲突并落地双阶段列表模式协议**（提交 `0e064fb4` + `1a1c770e`）：`0e064fb4` 更新了 `AGENTS.md` 第 3 节“内置包持续开发”首条规则，删去了原先易被误读的历史冲突表述，明确确认为同一同时存在于 `runtime` 与 `comptime` 的类型提供同名方法时，统一通过 `runtime trait` 与 `pure comptime trait` 分别实现并由 `comptime` 上下文优先选择后者（涵盖可选类型、错误限定类型、`str` 等，不加 `comptime_` 前缀）。`1a1c770e` 随即删除了 `builtin` 中越界命名的 `meta_list_patterns.fl`，将列表模式匹配协议按执行阶段正式拆分为运行时 `ListPatternView` 与 `library/meta/data/patterns.fl` 中的 `pure comptime trait ComptimeListPatternView`；
   - **`builtin` 与 `meta` 共享底层文本/哈希操作绑定**（提交 `0e064fb4`）：新建 `library/builtin/bindings.fl`（10 行）集中建立 5 个底层文本与哈希 builtin 操作的具名绑定，并将原先在 `library/meta/text_impl/bindings.fl` 中重复声明 `.symbol'builtin` 的代码缩减为 2 行 `pub use builtin.compiler.{...};` 导入复用。

2. **核实仍未消除的四项内置包绑定与语义违规**：
   - **`attrs` 与 `build` 仍有 4 个业务文件存在 15 处非集中或重复的 `.symbol'builtin` 直接访问**：全量扫描 `library/**/*.fl` 中的 `'builtin` 字面量可见，除 `builtin/compiler.fl`、`builtin/bindings.fl`、`builtin/constructors/*` 与 `meta/bindings.fl` 等集中绑定层外，以下 **4 个业务实现文件**依然直接在业务模块顶部或函数关联项中书写 `.symbol'builtin` 并跨文件重复绑定相同基础类型：
     - `library/attrs/calling_convention/constructors.fl:1-2`：直接写 `typealias Symbol = .Symbol'builtin;` 与 `typealias Object = .Object'builtin;`（2 处重复绑定）；
     - `library/build/info/mode.fl:1, 7`：直接写 `typealias Symbol = .Symbol'builtin;` 与 `.build_optimization_mode'builtin`（2 处）；
     - `library/build/info/target.fl:3-5, 7, 31`：再次重复写 `Symbol`、`Integer`、`Object`、`str` 的 `.symbol'builtin` 别名，并直接绑定 `.object_get'builtin` 与 `.build_target_info'builtin`（6 处）；
     - `library/build/info/package.fl:1-4, 6, 28`：第三次重复写 `Symbol`、`Object`、`Type`、`str` 的 `.symbol'builtin` 别名，并直接绑定 `.object_get'builtin` 与 `.build_package_info'builtin`（5 处）。
   - **编译器侧 `builtin_bindings.rs` 仍有 32 个底层操作使用 `_`（`TyPlaceholder`）无类型签名占位**：在 `compiler/elaboration/src/builtin_bindings.rs:4-40` 中，注册给内置包集中绑定的底层操作里仍有 **32 项**缺少精确的一等 Flurry 类型签名，依赖 `_` 占位符并在调用点由编译器硬编码拦截检查；
   - **`Hash::comptime_hash` 前缀残留**：`library/builtin/traits.fl` 中依然保留着带 `comptime_` 前缀的 `comptime_hash` 方法名，尚未按双阶段同名 `Hash` / `pure comptime trait` 协议彻底拉平；
   - **运行时开启完整资源检查时的 `str` 底层区域来源（provenance）失败未解**：`development/repros/native-text-method-provenance.fl` 记录的运行时 `str` 方法在严格资源与借用来源追踪下的失败用例在晚间基线中依然存在（今日下午 `1e26ccde` 仅限制了递归文本传输的宿主栈深度，未触及运行时区域来源证明）。

### 6.3 `meta` 下午新增能力、`math` 双份 386 行镜像重复与 `std` 10 行空壳现状

从库功能的实际可用性审视，今日下午 `meta` 包取得了两项实在的 API 扩充：`library/meta/data/text.fl`（22 行 -> 90 行，`149ad4cd`）补齐了编译期 UTF-8 字符串的 `starts_with`、`ends_with`、`contains`、`find` 等前缀与子串查询；`library/meta/data/object.fl`（156 行 -> 213 行，`cfa2cc05`）补齐了编译期 `Object` 键值表的可失败有序遍历（支持在遍历回调中传播错误结果并保持插入/字典序确定性）。

然而，两项长期结构性债项在晚间基线中分毫未动：
1. **`math` 在 `builtin` 与 `meta` 之间的 386 + 386 行双份镜像重复**：`library/builtin/numeric/math_intrinsics.fl`（386 行）与 `library/meta/numeric/scalar_math.fl`（386 行）依然各自维护着几乎逐行对称的数学函数包装，未能通过统一的跨阶段泛型声明消除镜像复制；
2. **`std` 标准库依然是 10 行空壳**：`AGENTS.md` 明确列出的“`str` 位于 `builtin`，`String` 位于 `std`；内存相关模块使用 `mem` 命名；`std.prelude` 需要显式导入”在当前 `library/std/lib.fl`（仅 10 行占位导出）中尚未落地任何真实数据结构或内存/系统模块。

### 6.4 `IIR` 独立中间表示层的晚间实际进展与未竟边界

对照 `docs/compiler/ir.md` 与 `AGENTS.md` 第 5 节对 `IIR` 的定位（“IIR 保留高级特征，不预设为 SSA；其中类型的 `comptime` 部分必须完成，合法 `runtime` 依赖仍可存在；每层 IR 同步实现 Lisp 风格 S-expression `Display`”），今日下午 `compiler/iir`（从 `2,216` 行增至 `2,487` 行）与 `compiler/materialization`（从 `3,489` 行增至 `3,573` 行）完成了四项内部加固：
- 将 `CallableIdentity::signature` 与 `template_storage::logical_type` 切换为驻留 `nir::TypeRef`（`55b759d6`、`a0a0654e`、`d5fbfc2e`）；
- 在 `IIR` 实例间共享冻结的输入栈帧 `Arc`（`616901b8`），并在 `comptime` 虚拟机缓存间直接复用该帧（`901c5965`）；
- 共享结构化类型遍历器并建立保留类型链接索引，将 `IIR` 合法性校验中的重复递归扫描收紧为有界索引查找（`3d8e1d57`、`dec0ec75`、`4caee950`）；
- 校验并保留隐藏在闭包捕获上下文中的类型依赖（`74699719`、`8765a8ea`）。

但 `IIR` 最核心的结构偏离依然未变：**`iir::FunctionInstance` 并没有定义独立于前端 `nir` 的函数体指令/表达式节点树，而是依然直接包裹着拥有 102 个变体的 `nir::program::Function`**（其中仍包含前端分期/编译期残余变体枚举定义，靠校验器事后断言这些变体不出现，而非在类型定义层予以静态排除），且由于 `lift` 与非零洞 `TypeRef` 环境代入尚未实现，`IIR` 中“合法 `runtime` 依赖类型仍可存在”的下半句契约在当前实现中仍处于空白状态。


---

## 7. 下午全量提交取证台账、规范逐条合规矩阵与四期演进综合结论

为确保本晚报所有判断均可直接回溯至具体代码变更与正式规范条款，本章按时间正序完整列出从今日午报收尾基线 `4c22288c`（`12:09`）至晚间评估主基线 `414e2017`（`20:04`）的全部 **79 个提交**（并附记撰写期间并发落地的第 80 个收尾提交 `a86b57d9`），随后给出对照 `docs/` 与修订后 `AGENTS.md` 的 13 条核心契约合规矩阵（`S01`–`S13`），最后对 `2026-10-29` 至 `2026-10-31` 晚间的四期演进做纯客观定性总结。

### 7.1 今日下午（`4c22288c..414e2017` + 并发 `a86b57d9`）全量 80 个提交逐笔取证台账

下表按提交拓扑顺序逐一记录每个提交的子系统归属、实际交付行为以及经源码核实后的精确残余边界：

| 序号 | Commit | 子系统 | 实际交付事实与源码核实边界 |
|---:|---|---|---|
| 01 | `4257d9c1` | `comptime` | 移除 `bytecode_invocation_available` 中的 `self.graph.is_none()` 拦截，首次允许闭合具体 `IIR` 实例走字节码 VM 执行；字节码编译器本身仍编译内嵌 `nir::Expr`，含 `cleanup_schedule` / `effect_state` 的帧仍退回树解释器 |
| 02 | `ef7ff93e` | `cli` | 将 `luna` 单二进制 CLI 的帮助信息与未知标志诊断收敛至具体子命令路径作用域 |
| 03 | `149ad4cd` | `meta` | `library/meta/data/text.fl`（扩至 90 行）新增编译期 UTF-8 字符串前缀、后缀、子串包含与位置查找方法 |
| 04 | `850dbbec` | `comptime` | 在执行 `Op::TypeInputPlan` 时按计划依赖集精确导入环境绑定，不再盲目克隆外围完整词法作用域 |
| 05 | `af06c555` | `nir` | `normal_forms.rs:297-333` 放行作用域内依赖前序刚性参数的 `Tuple<.Es = Es>` 域与用户不透明 NF 参数域 `<T, value: Identity<T>>`；用户不透明 NF 类型仍无任何具体值构造或冻结通道 |
| 06 | `91df3e81` | `comptime` | 对失败的记忆化（memoization）求值世界构造过程计入编译期预算消耗，堵住反复构造失败逃避计费的缺口 |
| 07 | `a9e11d84` | `comptime` | 引入 `CodeSession` 跨编译期调用保留无泛型源码函数的已编译字节码缓存，避免每次 VM 实例化重新编译同一源码体 |
| 08 | `df7edf29` | `comptime` | 在 `CodeSession` 中跨调用保留闭合泛型特化实例的已编译字节码（有界容量上限 64 条） |
| 09 | `dbfa3291` | `comptime` | 普通入参绑定期间直接借用复归有的函数体 AST 引用，消除每次调用对 `nir::Expr` 函数体的深拷贝 |
| 10 | `884a4fe7` | `comptime` | 将源码函数声明索引抽取为 `Arc` 共享目录，在多个临时 `Interpreter` 实例之间只读复用 |
| 11 | `fb852ec6` | `comptime` | 跨临时 VM 实例共享带类型的运行时函数与代数效应声明索引，减少 `build_evaluation_world` 重复建表开销 |
| 12 | `15199cd6` | `comptime` | 跨 VM 实例共享声明参数域（declaration domains）与固有/关联方法查找元数据表 |
| 13 | `5ecbf84e` | `comptime` | 跨 VM 共享静态源码结构体/枚举布局表，同时用局部生成的增量覆盖层（local overlays）承载编译期新构造的类型布局 |
| 14 | `fd7756c9` | `comptime` | 跨 VM 实例共享 `newtype` 与 `typealias` 声明索引表 |
| 15 | `d264df44` | `comptime` | 通过共享声明查找层统一跨 VM 复用 Normal Form 构造头目录（NF catalogs） |
| 16 | `798cf6cd` | `comptime` | 跨 VM 共享 Trait 方法绑定器目录（trait method binder catalogs）；至此声明索引共享链成形，但 `IIR` 图求值与 `invocation.rs:187` 仍未接入 `CodeSession` |
| 17 | `307223aa` | `comptime` | 统一局部编译期列表 `append` 的各条类型与表示准入检查入口，为后续摘要复用铺平控制流 |
| 18 | `a9752207` | `comptime` | 当列表元素验证或预算检查中途失败回滚时，同步撤销底层列表已追加的尾部槽位，防止脏元素残留 |
| 19 | `2340d9d8` | `comptime` | 在列表底层存储上维护变更感知的表示摘要（`values.summary()`），记录树高与闭合纯值表示工作量 |
| 20 | `763366fe` | `comptime` | 当 `append` 因校验失败触发回滚时保留原前缀的有效表示摘要，避免回滚后退化为整表失效 |
| 21 | `84591329` | `comptime` | 新增将列表摘要复用计数与实际槽位追加操作分离度量的编译期回归测试 |
| 22 | `5ac13b77` | `comptime` | `list_append.rs:35-50` 在无抽象类型/值参数的纯编译期闭合上下文中直接信任已汇总前缀，消除已有前缀的重复全表遍历 |
| 23 | `ef7b8880` | `comptime` | 补齐预热列表摘要后跨作用域重检内嵌抽象类型证据的回归测试，确保抽象作用域不误用闭合摘要 |
| 24 | `db34ad98` | `comptime` | `comptime_compiler` 支持将保留的闭包快照包装器（snapshot wrappers）直接编译为字节码程序 |
| 25 | `6119d675` | `comptime` | 将类型关联初始化器（associated initializers）移入字节码 VM 操作数栈执行，减少树解释器回退 |
| 26 | `cfa2cc05` | `meta` | `library/meta/data/object.fl`（扩至 213 行）新增可失败的确定性有序键值遍历方法 |
| 27 | `0d7bc521` | `comptime` | 借用并复用关联初始化器的已编译字节码，消除关联项重复求值时的二次字节码编译 |
| 28 | `f5a07a60` | `comptime` | 补齐泛型关联代码求值与词法捕获隔离性的端到端测试集 |
| 29 | `04ab9b09` | `materialization` | 修复分期闭包求值结果在物化（materialization）降级时丢失词法捕获绑定环境的问题 |
| 30 | `dfc9d56d` | `materialization` | 修复分期编译期值在物化时丢失 `Object` 结构或将精确十进制 `Float` 退化截断的问题 |
| 31 | `bcbeca98` | `comptime` | 在树解释器与字节码 VM 之间共享带预算计量的标量字面量物化逻辑 |
| 32 | `69e7d226` | `comptime` | 共享拥有所有权的快照闭包身份标识，消除闭包跨帧传递时的重复身份包装 |
| 33 | `b93f8294` | `comptime` | 构造常量闭包捕获帧时改为借用读取源绑定，减少捕获表初始化克隆 |
| 34 | `f2620eea` | `comptime` | 缓存并复用精确十进制浮点数（exact decimal）的表示尺寸度量，避免每次准入重算十进制位长 |
| 35 | `1a1c770e` | `meta` | 删除 `builtin/meta_list_patterns.fl`，新增 `meta/data/patterns.fl`（20 行），按执行阶段拆分为运行时 `ListPatternView` 与 `pure comptime trait ComptimeListPatternView` |
| 36 | `f009c624` | `cmtt` | 修复 CMTT 分期代码生成器接收者在值引用调用下未能保留原位变更的问题 |
| 37 | `b5eedb9d` | `cmtt` | 新增针对不透明参数域与展开接收者值引用语义的 CMTT 契约与拒绝测试 |
| 38 | `4f02965d` | `comptime` | 将编译期值的只读借用检查成本与实际深拷贝成本拆分为两套独立预算计量曲线 |
| 39 | `19d414b0` | `comptime` | `list_append.rs:99-116` 将融合列表 `append` 的计费改为按实际扩容搬移槽位数 `moved + 1` 扣费；含抽象参数作用域与普通 `concat` 仍保持原状 |
| 40 | `f484cb1c` | `comptime` | 在列表元素准入检查期间复用已知标量元素类型的结构判定，省去逐元素重复分类类型树 |
| 41 | `0e064fb4` | `builtin` / `docs` | 修订 `AGENTS.md` 明确双阶段同名方法统一走 `runtime trait` + `pure comptime trait`；新增 `builtin/bindings.fl` 集中共享 5 个文本与哈希底层绑定，缩减 `meta/text_impl/bindings.fl` 为 2 行重导出 |
| 42 | `1e26ccde` | `memory` | 限制递归文本跨边界传输的宿主调用栈深度；运行时开启完整资源检查时的 `str` 区域来源失败仍未解决 |
| 43 | `977f777c` | `comptime` | 用稳定的编译期结构路径标识替代分期输入的 `Arc::as_ptr(...) as usize` 裸内存地址哈希键，`comptime_interpretor` 内 11 处裸指针键清零 |
| 44 | `98cd75f0` | `comptime` | 从已编译字节码形状补全分期输入的确定性结构身份；`program_verification`（35+ 处）与 `luna/src/host/llvm`（4 处）裸指针地址键仍保留 |
| 45 | `84fa8872` | `comptime` | 在树解释器与字节码入口之间共享上下文输入参数域（contextual input domain）的准备与校验逻辑 |
| 46 | `8396e94a` | `comptime` | 修复携带上下文输入的 `IIR` 实例在字节码 VM 中的绑定与执行路径，补齐 `4257d9c1` 留下的上下文入参缺口 |
| 47 | `ca83fd88` | `comptime` | 缓存并跨调用复用已编译的上下文输入字节码片段，避免同一上下文片段重复走 `comptime_compiler` |
| 48 | `55b759d6` | `iir` | 将 `iir::CallableIdentity::signature` 首次从裸 `nir::Term` 切换为驻留 `nir::TypeRef`（零洞闭合驻留 `bind(core, vec![])`） |
| 49 | `9a68e3a6` | `comptime` | 在编译期类型准入检查中直接借用已驻留的 `CallableIdentity` 签名引用，消除整棵函数签名树的克隆 |
| 50 | `a0a0654e` | `iir` | 将 `iir::template_storage` 的 `logical_type` 切换为共享 `nir::TypeRef` 类型核（同样仅限零洞闭合类型） |
| 51 | `d5fbfc2e` | `materialization` | `materialization/src/lib.rs:114, 410` 在各 `IIR` 构建阶段之间共享单一 `TypeInterner` 类型驻留池 |
| 52 | `74699719` | `iir` | 在 `IIR` 模块完整性校验中深入扫描隐藏在闭包捕获上下文内部的类型依赖引用 |
| 53 | `8765a8ea` | `materialization` | 在物化剪枝阶段保留仅通过闭包捕获上下文间接引用的类型声明依赖，防止过早裁掉闭包依赖类型 |
| 54 | `f3c45a4b` | `comptime` | 在编译期上下文闭包快照准入时同步检查其捕获环境内嵌的类型依赖完整性 |
| 55 | `3d8e1d57` | `nir` | 将 `nir` 结构化类型遍历器抽取为公共基础设施供 `IIR` 校验与依赖收集共同复用 |
| 56 | `dec0ec75` | `iir` | 在 `IIR` 验证阶段对已保留的类型链接建立去重索引，消除对共享类型子图的指数级重复验证 |
| 57 | `4caee950` | `iir` | 在计算结构化类型哈希键之前先执行有界索引合法性校验，防止越界或畸形结构触发不可控哈希遍历 |
| 58 | `7b9dc0a5` | `comptime` | `CodeSession` 字节码缓存满载时优先回收已过期失效条目，避免误逐出仍在活跃复用的有效代码条目 |
| 59 | `29ebee5c` | `comptime` | `CodeSession` 闭合泛型字节码缓存引入按最近访问顺序（LRU recency）的淘汰策略（容量上限维持 64 条） |
| 60 | `f4bede56` | `nir` | 在 `TypeInterner` 共享类型核构造入口施加节点总数与递归深度上限保护 |
| 61 | `93e3717a` | `nir` | 在类型驻留预检（preflight）中完整扫描所有保留的子输入槽位，消除漏检的嵌套参数分支 |
| 62 | `866caf0d` | `nir` | 在实际分配展开后的类型节点前，对 `TypeRef` 引用端展开后的总规模施加预算边界检查 |
| 63 | `eed63457` | `meta` | `library/meta/definitions/structs.fl`（扩至 122 行）新增从编译期 `Object` 描述编辑结构体字段区间的方法；仍仅限单态结构体构造 |
| 64 | `616901b8` | `iir` | 将冻结的 `IIR` 泛型实例输入参数帧封装为共享不可变引用，消除实例复制时的输入帧克隆 |
| 65 | `901c5965` | `comptime` | 在编译期 VM 的实例缓存之间直接共享上述 `IIR` 冻结输入参数帧 |
| 66 | `e06e0b61` | `comptime` | 为 `CodeSession` 中保留的闭合泛型实例字节码建立结构化查找索引，替换原先的线性扫描匹配 |
| 67 | `4c43c6eb` | `ptc` | **PTC CDCL 重构起点**：建立索引化布尔骨架（`boolean.rs`），支持直接在布尔骨架上执行有向文字单元传播 |
| 68 | `3e9308b7` | `ptc` | 当等式/理论求解器返回带最小原因解释的理论冲突时，在单次查询内将其转化为布尔冲突学习子句 |
| 69 | `76a6d906` | `ptc` | 引入跨无关类型分支决策的非时序回跳（non-chronological backjumping），不再退化为朴素相邻层回溯 |
| 70 | `91b12084` | `ptc` | 在 `learning.rs` 中保留消解后的布尔学习子句及其可重放证明链（replayable proof traces） |
| 71 | `4369949a` | `ptc` | 新增 `learning/watches.rs`（257 行），为已学习子句建立标准双监视文字（two-watched literals）单元传播索引 |
| 72 | `0efdfb1b` | `ptc` | 重写 `search.rs`（754 行），以显式决策层级栈帧（explicit decision frames）替代旧版递归猜测控制流 |
| 73 | `3158902a` | `ptc` | 实现基于当前冲突决策层的 First-UIP（第一唯一蕴含点）冲突图逆序消解与断言子句提取 |
| 74 | `2c05fbbe` | `ptc` | 在学出 First-UIP 断言子句后精准回跳至断言决策层并立即以 UIP 文字重启布尔传播 |
| 75 | `08718f43` | `ptc` | 新增 `boolean/cnf.rs`（259 行），通过线性规模 Tseitin 根子句验证源公式模型，彻底告别指数级 DNF/CNF 展开 |
| 76 | `f9248462` | `ptc` | 在线性 Tseitin 根子句上直接驱动单元传播并记录每个派生文字的可重放前置原因轨迹 |
| 77 | `2db30571` | `ptc` | 当根子句传播发生冲突时，沿单元依赖有向图执行反向切片（dependency slicing），收紧冲突原因集 |
| 78 | `4f680fb1` | `ptc` | 重写 `theory_state.rs`（340 行），在决策栈帧之间维护可随回跳增量撤销的按大小合并（union-by-size）等式并查集闭包 |
| 79 | `414e2017` | `ptc` | **晚报主基线**：在 `congruence.rs`（132 行）中引入脏父节点追踪，仅增量重访受等价类合并影响的构造子同余对；`Atom` 仍维持 4 种，存在量词模型解提取仍未实现 |
| 80* | `a86b57d9` | `inference` | *（`20:15` 撰写期间并发落地）* `type_resolution/src/matching/aliases.rs`（87 行）在顶层结构分解无输入提议时，借助 PTC 证明的区域等式蕴含恢复结构视图；不覆盖嵌套未决计算与一般存在 `Type` 模型解提取 |


### 7.2 正式规范（`docs/`）与修订后 `AGENTS.md` 核心语义边界逐条合规矩阵（`S01`–`S13`）

对照 `AGENTS.md` 第 3、5 节不可破坏的语义边界及 `docs/` 各权威章节，下表将今日晚间基线的真实合规水位与残余偏离逐条定格：

| 条款编号 | 权威设计契约（`docs/` 与 `AGENTS.md`） | 晚间合规状态 | 源码级精确证据与偏离边界 |
|---|---|---|---|
| **`S01`** | Flurry 没有 `Option` 和 `Result`；可选类型 `?T` 与错误结果 `!E T` 遵循语言自身语义与 ABI；双阶段同名方法通过 `runtime trait` 与 `pure comptime trait` 分别提供 | **主体已合规（局部残留）** | 库层已无 `Option`/`Result` 枚举；`0e064fb4` 与 `1a1c770e` 已拉平 `AGENTS.md` 条款并拆分 `ListPatternView` / `ComptimeListPatternView`；仅 `library/builtin/traits.fl` 中仍残留一处历史遗留的 `Hash::comptime_hash` 前缀方法名 |
| **`S02`** | 源码、公开接口、驱动选择器与示例统一使用点分隔路径（`.`），不使用双冒号；`prelude` 除 `std` 外默认导入且不向提供者自身注入 | **完全合规** | 六个内置包共 40 个 `.fl` 文件、公开选择器及 `elaboration` 默认 `prelude` 注入逻辑均严格遵循点路径与声明身份去重规则 |
| **`S03`** | `str` 位于 `builtin`，`String` 位于 `std`；内存相关模块使用 `mem` 命名；`math` 归入 `builtin` 并通过 `builtin.prelude` 导出 | **半幅合规（`std` 空缺、`math` 镜像重复）** | `str` 与 `math` 已位于 `builtin` 并由 `builtin.prelude` 导出；但 `library/std/lib.fl` 仅 10 行空壳（`String` 与 `mem` 均为 0% 实现），且 `builtin/numeric/math_intrinsics.fl` 与 `meta/numeric/scalar_math.fl` 仍存在 386 + 386 行双份镜像重复，运行时 `str` 方法在完整资源检查下仍有区域来源失败 |
| **`S04`** | 严禁在使用处直接写 `.symbol'builtin`；必须先在六个内置包内部的集中绑定层建立具名绑定后复用，且所有绑定须具备真实类型语义 | **局部违规残留** | 今日下午 `0e064fb4` 新建 `builtin/bindings.fl` 收敛了 `meta/text_impl` 的重复绑定，但 `attrs/calling_convention/constructors.fl` 与 `build/info/{mode,target,package}.fl` **共 4 个业务文件仍残留 15 处非集中或跨文件重复的 `.symbol'builtin` 绑定**；编译器 `builtin_bindings.rs:4-40` 仍有 **32 个底层操作使用 `_` 无类型占位符** |
| **`S05`** | Normal Form 的头不展开；`Identity<T>` 不因函数体返回 `T` 就与 `T` 相等 | **语法头合规，值域仍为空壳** | 无 `()` 的子句类型函数 `pure comptime fn Identity<T> -> Type { T }` 保持不透明 NF 头身份且拒绝将 `bool` 值混作 `Identity<bool>`；今日下午 `af06c555` 放行了 `<T, value: Identity<T>>` 抽象域声明，但用户自定义不透明 NF 类型仍 **0% 支持构造或冻结任何具体值** |
| **`S06`** | 不得为 `Tuple`、`meta.List<Type>` 或其他具体库定义设计特异规则；NF 参数按签名接收普通 `comptime` 值 | **深层结构偏离持续** | `af06c555` 打通了开放依赖域 `<Es: meta.List<Type>, value: Tuple<.Es = Es>>`；但 `normal_forms.rs:13-76` 仍靠 `BuiltinCallable` / `Role` 特权表垄断值布局与冻结，`NormalFormArgument` 第二套微缩 AST、`elaboration` 中 **13 处 `H::List` 硬编码**、动态局部 NF 缺失具名参数元数据以及捕获闭包/`Code` 无法冻结进 NF 实参的限制全部保留 |
| **`S07`** | `Tuple` 通过集中绑定 `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;` 提供，不获得特设解析、绑定或 NF 语义 | **表合里分（三重内部表示）** | `library/builtin/constructors/collections.fl` 的源码绑定完全符合规范；但编译器内部 `nir::Term` 仍并存 `Term::NormalForm(Role::Tuple)`、`Term::Tuple`、`Term::TupleValue` 三种分裂表示，并在 `normal_terms.rs` 与 `materialization` `InstanceKey` 中执行专用改写与折叠 |
| **`S08`** | `comptime` 没有指针；`comptime` 方法的 `self` 使用值引用语义；真正统一的编译期虚拟机（VM）与确定性内存身份 | **表层修复、底层双引擎并存** | 库层已清除 `*self`，下午 `f009c624` 修复了 CMTT 生成器值引用接收者，`977f777c` 清零了 `comptime_interpretor` 内全部 11 处裸指针地址哈希键，`4257d9c1` 让具体 `IIR` 实例首次跑进字节码 VM，`CodeSession` 与闭合列表摘要上线；但 `50,235` 行树解释器仍是 `cleanup`/`effect` 唯一引擎，`comptime_compiler` 仍编译 `nir::Expr` 且残留 3 处 `Arc<Expr>` 载体，`Value::Pointer` 与 `with_budgeted_pointer_copy_permission` 仍存于解释器内核 |
| **`S09`** | Elaboration 与 `comptime` 细粒度交织；由按需 Query 引擎驱动；只冻结稳定残余，不冻结活动推断变量或候选事务 | **部分合规（粗粒度同步调用 + 单查询 Db）** | 冻结边界确实拦截了活动推断变量；但 `middle::Db` 全仓仍**仅有 1 个 `hir_package` 查询**（下午 0 改动），`elaboration` 内部维持 **5 套局部求值器与 3 套值转换管道**，跨入 VM 仍为粗粒度同步跑完返回且 `IIR`/`invocation.rs:187` 仍绕开 `CodeSession` |
| **`S10`** | 运行时依赖类型使用可 intern 的带洞结构（`TypeCore` + `TypeRef`）与引用端代入（`EnvironmentPlan`）；开放泛型支持符号依赖如 `BitVec<n>` | **破冰起步（仅零洞闭合驻留，运行时依赖 0%）** | 下午 `55b759d6`..`d5fbfc2e` 首次将 `TypeInterner` / `TypeRef` 接入 `IIR` 的 `CallableIdentity` 与 `template_storage`，但 **100% 生产调用均为 `bind(core, vec![])` 零洞闭合类型**；前端 `elaboration`/`type_resolution`/`ptc` 仍 100% 用裸 `nir::Term` 树，`EnvironmentPlan` 0 处定义，`lift` 运行时依赖类型 0% 实现，泛型类型签名仍拒绝符号位宽 `BitVec<n>` |
| **`S11`** | PTC 处理完整一阶类型命题约束（19 种规范原子、CDCL + DPLL(T)、跨查询增量与存在类型见证提取） | **布尔与等式内核大幅跃升，原子与见证仍缺** | 下午 13 个提交（`+2,980` 行）建起真实线性 Tseitin 根子句、显式决策帧、双监视文字、First-UIP 学习回跳与可逆并查集脏父同余，并发 `a86b57d9` 支持顶层匹配借助已证区域等式恢复结构视图；但 **`Atom` 仍仅 4 / 19 种**，行/Trait/Kind/整数理论非增量，根子句与学习子句轨迹未统一，无跨查询学习，**存在 `Type` 模型解提取仍为 0%** |
| **`S12`** | `IIR` 保留高级特征，不预设为 SSA；类型的 `comptime` 部分必须完成，合法 `runtime` 依赖仍可存在；IR 具备稳定 S-expression `Display` | **部分合规（函数体仍直包前端 `nir`）** | S-expression dump 与 `IIR` 类型链接去重校验已就位；但 `iir::FunctionInstance` 仍直接包裹 102 变体的前端 `nir::program::Function` 而非独立指令节点集，且因 `lift` 缺席尚无任何合法运行时依赖类型能穿透至 `IIR` |
| **`S13`** | CMTT 分期代码、泛型源码定义构造器、深度编译期反射、`^attrs.abi(.c)` 函数调用约定属性与构造/模板宏 | **基础分期可用，高阶元编程大片空白** | 下午修复了分期捕获闭包/`Object`/精确 `Float` 物化与 `StructBuilder` 字段区间编辑；但开放上下文 `Type` 仍受静态身份限制，`function_templates`/`derivation` 仍含 `"not implemented"`，Builder 仅限单态 `struct`/`enum`（0 泛型/函数/Trait/Impl 构造器），反射仅 46 行 7 函数，`^attrs.abi(.c)` 未接通后端 LLVM ABI，构造宏与模板宏 0% 实现 |


### 7.3 四期基线（`10-29` → `10-30` → `10-31` 午间 → `10-31` 晚间）全周期演进轨迹客观对账

将今日晚间基线 `414e2017`（及并发收尾 `a86b57d9`）放回自 `2026-10-29` 首次全仓取证以来的连续四天五份评估序列中，可以清晰地观测到编译器与内置包在体量扩张、工程热点漂移与底层结构收敛速度上的真实轨迹。

#### 一、全仓规模与子系统重心漂移的定量事实

从 `2026-10-30` 晚间（`62ebf424`）经 `2026-10-31` 午间（`4c22288c`）到 `2026-10-31` 晚间（`414e2017`），全仓 30 个 Rust crate 的总代码量从约 `70.5` 万行增长至午间的 `719,727` 行，再在今日下午 8 小时内净增 `+12,696` 行达到 **`732,423` 行**（其中生产源码 `src/` 达 `365,047` 行，测试代码 `tests/` 达 `367,376` 行，测试与实现维持 $1.006 : 1$ 的高密度对等配比）；与此同时，六个内置包 `library/` 从 39 个 `.fl` 文件（`4,120` 行）微增至 **40 个 `.fl` 文件（`4,271` 行，下午净增 `+151` 行）**。

如果按下午 `+9,239` 行 Rust 生产源码的流向拆解，今日下午的研发火力高度集中在三条专线上：
1. **第一重镇 `compiler/ptc`（单下午净增 `+2,980` 行 `src/`，增幅 `+86.1%`，占全仓下午新增生产源码的 `32.3%`）**：一举完成了从朴素枚举回溯外壳到线性 Tseitin 根子句、显式决策帧、双监视文字、First-UIP 学习回跳与可逆并查集增量同余的求解内核换代；
2. **第二重镇 `compiler/comptime_interpretor` + `comptime_compiler` + `luna` 记忆化调度层（合计净增约 `+5,200` 行 `src/`，占全仓下午新增生产源码的 `56.3%`）**：连续推进了具体 `IIR` 实例进入字节码执行、跨调用 `CodeSession` 与只读声明目录 `Arc` 共享、`comptime_interpretor` 内 11 处裸指针地址键清零、以及闭合上下文列表 `append` 的结构摘要与扩容搬移槽位计费；
3. **第三重镇 `compiler/nir` + `iir` + `materialization`（合计净增 `+903` 行 `src/`）**：完成了 `TypeCore` / `TypeRef` 零洞闭合类型在 `IIR` 两处元数据槽位的首次生产破冰、开放依赖 `Tuple<.Es = Es>` 与不透明 NF 参数域的签名准入，以及分期捕获闭包/`Object`/精确 `Float` 的物化保真。

相比之下，前端核心大盘 `compiler/elaboration`（`100,744` 行，下午仅 `+80` 行）、按需查询框架 `compiler/query` + `middle`（合计 `502` 行，下午 `+0` 行）以及标准库 `library/std`（`10` 行，下午 `+0` 行）在今日下午几乎处于静止状态。

#### 二、“局部瓶颈爆破快、跨层骨架收敛慢”的四期共性规律

纵览四天来的连续演进，当前实现呈现出一种非常鲜明且一以贯之的工程特征——**凡是可以在单个子系统边界内部闭环攻坚的算法、缓存、确定性或局部准入缺陷，推进速度极快且验证严密；凡是要求拆除前端与解释器之间双轨历史骨架的跨层统一契约，实质收敛依然极其缓慢**：

1. **在“局部闭环攻坚”一侧，午报揭示的多项具体硬伤在下午 8 小时内得到了实质性解决或破冰**：
   - 午报指出“`bytecode_invocation_available` 因 `self.graph.is_none()` 将 100% `IIR` 拒之门外”，下午 `4257d9c1` 与 `8396e94a` 即打通了具体及带上下文输入 `IIR` 实例的字节码执行；
   - 午报指出“每次编译期调用新建 `Interpreter`、字节码零跨调用复用”，下午 `a9e11d84`..`798cf6cd` 即建起了 `CodeSession` 与共享只读声明目录；
   - 午报指出“`comptime_interpretor` 依赖 11 处裸内存地址 `as usize` 充当哈希键”，下午 `977f777c` 与 `98cd75f0` 即将这 11 处全部替换为确定性结构路径；
   - 午报指出“列表 `append` 每次 3 遍全表扫描并按完整合并长度平方级扣费”，下午 `2340d9d8`..`19d414b0` 即在闭合纯值路径上实现了变更感知摘要跳过与按实际槽位搬移计费；
   - 午报指出“`TypeCore` / `TypeRef` 在生产代码中零消费者”，下午 `55b759d6`..`d5fbfc2e` 即在 `IIR` 的 `CallableIdentity` 与 `template_storage` 中完成了零洞闭合类型的首次生产接线；
   - 午报指出“`PTC` 实为无子句学习、无监视文字、每次重算 $\mathcal{O}(M^2)$ 同余的枚举回溯器”，下午 13 个提交即交付了货真价实的 CDCL + 可逆并查集增量同余内核；
   - 午报指出“`AGENTS.md` 双阶段方法旧条款冲突且 `builtin/meta_list_patterns.fl` 命名越界”，下午 `0e064fb4` 与 `1a1c770e` 即同步厘清了文档条款、抽出了 `builtin/bindings.fl` 并按阶段拆分了列表模式协议。

2. **在“跨层统一架构”一侧，横亘在现有编译器与 `docs/` 理想设计之间的核心结构断层依然稳固存在**：
   - **树解释器不仅未退场，反而突破了五万行大关（`50,235` 行）**：字节码 VM 至今仍是挂载在树解释器之上的“无清理、无效应快速路径加速器”，而非唯一权威的编译期执行内核；字节码编译器编译的对象依然是前端 `nir::Expr` 而非独立的 `IIR` 指令集，且 `IIR` 图求值与 `invocation.rs:187` 甚至尚未接入新建的 `CodeSession`；
   - **`elaboration`（十万行）与 `comptime` 依然隔墙对话**：五套前端局部求值器、三套跨阶段值转换管道、单查询 `middle::Db`（仅 `hir_package`）使得“按需查询驱动下 Elaboration 与 VM 栈帧细粒度挂起交织”的设计停留在远景状态；
   - **编译器对内置 `Tuple` 与 `meta.List` 的内部特权垄断未曾松动**：尽管开放依赖域 `<Es: meta.List<Type>, value: Tuple<.Es = Es>>` 与抽象域 `<T, value: Identity<T>>` 已获准声明，但值布局与冻结特权依旧锁死在 `BuiltinCallable` / `Role` 硬编码表中——用户自定义的 `Identity<T>` 造不出也冻不住任何一个具体值，`NormalFormArgument` 第二套微缩 AST、`elaboration` 中 13 处 `H::List` 硬编码、以及 `nir::Term` 中 `Tuple` 的三重分裂表示原封未动。


### 7.4 晚间终局定性结论：Flurry“极繁表面与极简通用内核”在当前代码库中的真实镜像

回望 `docs/` 所描绘的 Flurry 语言全景，其最核心的架构美学在于**用高度收敛、毫无特判的“极简主义通用内核”，支撑起能够表达任意现代编程范式与领域抽象的“极繁主义表层能力”**：
- 在设计蓝图中，类型计算、元组、列表、变参收集与高阶类型构造子不需要专门的编译器子语言，因为**所有的类型构造都只是运行在唯一权威编译期虚拟机上的普通 `comptime` 函数或保留头部身份的通用 Normal Form**；
- 运行时依赖类型与大规模泛型特化不需要复制成千上万棵语法类型树，因为**所有类型都归约为驻留的带洞结构核 `TypeCore` 配上轻量引用端环境代入 `TypeRef` + `EnvironmentPlan`**；
- 复杂的子句分支、错误集与效应行多态、位宽算术与资源约束不需要散落在各处的启发式特判，因为**所有命题约束都汇入覆盖 19 种规范原子的增量 CDCL + DPLL(T) 求解器（PTC）并与按需 Query 驱动的 Elaboration 细粒度交织**；
- 语言表面丰富的容器、文本、数学、构建元数据、调用约定属性与反射构造器不需要写死在编译器关键字里，因为**六大内置包通过严格受控的集中绑定层复用同一套通用核心机制向用户交付完整标准库生态**。

站在 `2026-10-31` 晚间 `HEAD = 414e2017`（及 `20:15` 并发落地的 `a86b57d9`）的真实代码基线上，将 `732,423` 行 Rust 编译器源码与 `4,271` 行内置包 Flurry 源码同上述“极简通用内核”相对照，当前工程的真实水位可以客观定格为以下五组事实结论：

1. **编译期执行层已从“隔离重算的临时解释器”迈入“跨调用共享缓存的字节码加速阶段”，但尚未收敛为“单一 `IIR` 虚拟机内核”**：
   - 今日下午 `CodeSession` 跨调用字节码与只读声明目录共享、具体 `IIR` 实例进入字节码执行、`comptime_interpretor` 内 11 处裸指针地址键清零、以及闭合列表追加摘要与容量感知计费的落地，标志着编译期子系统在执行效率与确定性上迈出了扎实一步；
   - 与此同时，`50,235` 行的 AST 树遍历解释器仍是资源清理（`cleanup_schedule`）与代数效应（`effect_state`）的唯一执行承载者，字节码编译器依然直接编译内嵌的前端 `nir::Expr` 并保留 3 处 `Arc<Expr>` 载体，`IIR` 图求值与 `invocation.rs:187` 仍绕开 `CodeSession`，内核中也依旧留存着违背“编译期无指针”契约的 `Value::Pointer` 与 `with_budgeted_pointer_copy_permission`。当前编译期引擎的本质仍是**“以五万行树解释器为全功能底座、以 `nir::Expr` 字节码 VM 为无效应闭合路径加速器”的双引擎复合体**。

2. **Normal Form 与 `Tuple` / `meta.List` 已在“源码声明表面与依赖参数域准入”上对齐设计，但在“值布局与冻结特权”上仍由编译器内置角色表垄断**：
   - 无 `()` 括号的源码类型构造声明确实生成不展开函数体的不透明 NF 头，下午 `af06c555` 更进一步打通了 `<Es: meta.List<Type>, value: Tuple<.Es = Es>>` 与 `<T, value: Identity<T>>` 的作用域内依赖参数域准入；
   - 然而一旦触及具体值的构造、布局与跨阶段冻结，`BuiltinCallable` / `Role` 特权表依然划出了不可逾越的分界线：内置 `Tuple` 与 `List` 享有编译器硬编码的布局冻结、`NormalFormArgument` 专属节点、`elaboration` 内 13 处 `H::List` 匹配分支以及 `nir::Term` 三重元组表示；而用户源码定义的 `Identity<T>` 虽能声明为参数域，却没有任何具体值能够被构造或冻结进去，捕获闭包、`Code` 值以及动态局部 NF 头的具名参数调用同样停留在冻结边界之外。**编译器内部的“内置特权层”尚未消融为对内置定义与用户定义一视同仁的通用值冻结协议**。

3. **类型表示与运行时依赖类型完成了 `TypeCore` / `TypeRef` 在 `IIR` 元数据上的首次零洞破冰，但带洞环境代入与 `lift` 整个维度仍未开启**：
   - `materialization` 与 `IIR` 首次建立共享 `TypeInterner`，并将 `CallableIdentity::signature` 与 `template_storage::logical_type` 切换为 `nir::TypeRef`，打破了此前 `TypeCore` 零生产消费者的僵局；
   - 但当前 100% 生产 `TypeRef` 均绑定空参数列表 `vec![]`（纯闭合零洞类型），前端十万行 `elaboration`、`type_resolution`、`ptc` 与 `IIR` 函数体内部依然 100% 运行在 43 变体裸 `nir::Term` 树上，`EnvironmentPlan` 为 0 处定义，运行时值提升 `lift` 为 0% 实现，开放泛型类型签名中的符号位宽 `BitVec<n>` 依然无法跨越具体化检查。**`TypeCore` 设计中最核心的“带洞运行时依赖类型与引用端环境代入”能力尚未进入生产流水线**。

4. **PTC 命题求解器在布尔与基础等式推理内核上实现了质的飞跃，但距离完整类型命题引擎仍隔着“15 种缺失原子、非增量行/算术理论与存在见证提取”三道门槛**：
   - 下午 13 个提交用 `+2,980` 行生产代码建起了真正的线性 Tseitin 根子句、显式决策栈帧、双监视文字、First-UIP 冲突学习与非时序回跳、以及可逆并查集脏父增量同余，加上并发 `a86b57d9` 在顶层匹配无提议时借助 PTC 等式证明恢复结构视图，彻底终结了旧版朴素枚举回溯器的指数级退化；
   - 但求解器所能理解的语言词汇表（`pub enum Atom`）依然停留在 4 种原子（仅占规范 19 种原子的 `21.1%`），错误行/效应行/Trait/Kind/整数理论尚未增量轨迹化，学习子句无法跨查询留存或向 Elaboration 挂起，更尚未支持从唯一满足模型中提取存在量词 `Type` 变量的见证解。**PTC 已经拥有了现代 CDCL 求解器的强健骨架，但尚未装入完整的 Flurry 类型理论词表与见证合成出口**。

5. **前端调度、分期元编程与六大内置包呈现“局部工具链日趋精细、顶层按需架构与标准库主体尚待成形”的非均衡格局**：
   - 一方面，`middle::Db` 依然只有唯一一个 `hir_package` 查询，十万行 `elaboration` 内部并存五套局部求值器与三套值转换管道；CMTT 虽修复了生成器值引用接收者与分期闭包/`Object`/精确 `Float` 物化，但开放上下文 `Type` 静态身份限制、模板/派生中的 `"not implemented"`、单态局限的 `StructBuilder`/`EnumBuilder`、46 行的表层反射、未接通后端 LLVM 的 `^attrs.abi(.c)` 与 0% 实现的宏系统共同标示出高阶元编程的未竟版图；
   - 另一方面，在 `library/` 共 40 个文件 `4,271` 行源码中，`builtin`（`2,077` 行）与 `meta`（`2,086` 行）承载了 `97.5%` 的库代码并在下午进一步对齐了双阶段 Trait 规则、收敛了 `builtin/bindings.fl`、扩充了编译期 UTF-8 文本与 `Object` 有序遍历能力；然而 `attrs` 与 `build` 中 4 个业务文件仍残留 15 处非集中或重复的 `.symbol'builtin` 访问，编译器侧仍有 32 个 `_` 无类型操作占位，`math` 仍维持 386 + 386 行双包镜像重复，运行时 `str` 在完整资源检查下仍有区域来源阻塞，而面向最终用户的 `std` 包依然停留在 10 行空壳状态。

综上所述，截至 `2026-10-31` 晚间，Flurry（`luna`）在 **PTC CDCL 求解内核、编译期跨调用 `CodeSession` 与声明共享、`IIR` 具体实例字节码准入、列表闭合摘要计费、分期闭包物化以及 `TypeRef` 零洞闭合驻留破冰** 上取得了高密度、可验证的实质进展；与此同时，在 **单一 `IIR` 字节码 VM 替代五万行树解释器、消除 `Tuple` / `meta.List` 内置冻结特权与三重表示、启用带洞 `TypeRef` 与 `lift` 运行时依赖类型、补齐 PTC 其余 15 种规范原子与存在见证提取、以细粒度 Query 统一十万行 `elaboration` 五重求值器、以及充实 `std` 与高阶元编程生态** 等根本性通用架构维度上，现有实现与 `docs/` 确立的“极简通用内核”设计之间依然保持着清晰、具体且可度量的结构距离。


---

### 7.5 晚报成稿窗口期（`20:04`–`20:56`，`414e2017..eb51378f`）五笔并发提交实时校准

在本晚报以 `20:04` 的 `414e2017` 为静态截面完成全仓代码度量与前七节撰写期间，`dev` 分支在 `20:15` 至 `20:56` 之间又连续合入了 **5 笔紧接主线的增量提交**（使今日自午报 `4c22288c` 以来的新增提交总数推进至 **84 笔**，最新 `HEAD` 前移至 `eb51378f`）。为保证本报告在交付时刻对仓库状态具有零时差的取证精度，此处对这 5 笔并发提交所改变的精确局部边界与未改变的顶层判断逐一校准：

1. **`a86b57d9`（`20:15`，`feat(inference): recover structural inputs from regional equality proofs`）与 `d8c73dfd`（`20:21`，`feat(inference): recover proved alias views inside structural matches`）**：
   - **最新推进**：`compiler/type_resolution/src/matching.rs` 与 `matching/aliases.rs` 先后打通了顶层及**嵌套未决结构子项（unresolved structural subterms）**上的已证区域别名视图恢复——即便某复合类型的其他字段已产出了候选输入，只要剩余子项无法直接结构分解，匹配器即可在禁用递归别名发现的前提下，借助 PTC 蕴含证明从区域公式中恢复具体结构视图；
   - **核实未变的硬边界**：正如 `d8c73dfd` 提交说明 `Limitations` 所披露，局部绑定器（local binders）下方的别名视图发现仍待上下文重定位支持，且**一般性的存在量词 `Type` 模型见证解提取（general existential `Type` model extraction）依然未实现**。

2. **`f6b09d3b`（`20:38`，`feat(comptime): reuse prepared invocation and immutable graph code`）**：
   - **最新推进**：直接触及了本文第 `2.2` 节记录的两处 `CodeSession` 旁路缺口——在 `compiler/luna/src/invocation.rs` 中新增了 `PreparedInvocation`，使多次独立计费的直接宿主调用可跨调用复用入口/默认参数准备结果与同一个 `CodeSession`；同时将 `CodeSession` 绑定至精确的源码或不可变 `IIR` 图分配身份（`iir_execution.rs`、`code_session.rs`），把不可变 `IIR` 图可调用体纳入有界实例缓存，从而在重复预热调用中避免了 `IIR` 字节码的重复编译；
   - **核实未变的硬边界**：单次借用调用（one-shot borrowed invocation）与发布器（publisher）/协议配置路径尚未并入 `PreparedInvocation`；**`memoization.rs` 对输入相关的 `IIR` 图依然按单次调用现场准备，跨调用共享 VM 状态、Elaboration 挂起交织以及纯 `IIR` 单一执行内核（剥离 `nir::Expr` 与树解释器）依然未完成**。

3. **`26e4a9e6`（`20:50`，`fix(verification): prove finite type covers before enumerating cases`）与 `eb51378f`（`20:56`，`fix(inference): share reserved head fuel across candidate stages`）**：
   - **最新推进**：`compiler/program_verification/src/flow/finite_domains.rs` 要求仅在 PTC 从原始需求等式操作数中严格证出有限覆盖后才收窄全称整数证明分支枚举（并补齐了 `builder_invocations` 测试夹具缺失的 `builtin.compiler` 共享绑定）；紧接着 `eb51378f` 修复了 `type_resolution/src/implementation/applicability.rs` 在资格筛查、反驳与匹配阶段将初步耗尽的配额乘算归零的燃料分区缺陷，使此前在父接口建立阶段触发 `BudgetExhausted` 的完整 sysroot 上下文数据构造器集成测试得以通过（在 `dev` 构建下耗时约 42 秒）；
   - **核实未变的硬边界**：这两笔修复聚焦于有限域枚举收敛与候选推断燃料记账，PTC 的 4 / 19 原子覆盖率、非增量行/算术理论以及全仓双引擎、NF 内置特权与 `std` 空壳等顶层架构水位均保持第 `7.2`–`7.4` 节的定格结论不变。
