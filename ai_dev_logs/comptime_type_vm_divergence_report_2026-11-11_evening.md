# Flurry（`luna`）编译器与内置库实现—设计偏离度深度取证报告（2026-11-11 晚报）

- **评估时间**：`2026-11-11 21:08 CST`（晚间全仓取证审计）
- **评估仓库与提交基线**：`/home/fin/luna`，分支 `dev`，当前已提交 `HEAD = a00e221f`（`2026-11-11 20:57:10 +0800`，`refactor(elaboration): retire duplicate nominal input preparation`；全量静态行数快照采自 `20:35:11` 的 `704af8b4`，并已完整纳入 `20:53` 的 `7f5c054a` 与 `20:57` 的 `a00e221f` 两笔增量提交）。
- **对比历史基线**：
  1. 最近一期晚报基线 `cd892033`（`2026-11-02 22:02:04 +0800`，`fix(query): bind compiler inputs to their session owners`）—— `cd892033` 为当前 `HEAD` 的直接祖先，`cd892033..a00e221f` 共计 **202 笔已提交变更**；
  2. 十月底完整周期基线：`2026-10-29` 首报、`2026-10-30` 午/晚报、`2026-10-31` 午报（`4c22288c`）与晚报（`414e2017` / `eb51378f`）。
- **语义权威依据**：依次为用户已确认决定、现行正式规范 `docs/`（含 `docs/comptime/*`、`docs/type/*`、`docs/compilation/*`、`docs/functions/*`、`docs/grammar/syntax`）及 `AGENTS.md`。`development/` 目录下于 `11-03` 至 `11-11` 重整的设计与状态记录仅作为核对实现现状与未完成边界的参考线索，不构成语言语义修订。
- **报告纪律声明**：严格执行只评估不提改动的客观取证原则，全文零修改方略、零重构蓝图、零目标架构推演，仅呈现源码真实状态与正式设计契约之间的精确事实对照；全过程只读检查，完整保护工作区全部未提交改动及历史报告。

---

## 1. 晚间基线全景、202 笔提交分布与十二维演进记分卡

### 1.1 `cd892033..a00e221f`（`11-02` 晚至 `11-11` 晚）区间体量与工作区成员收敛

自上期晚报基线 `cd892033`（`2026-11-02 22:02`）至当前 `a00e221f`（`2026-11-11 20:57`），`dev` 分支共合入 **202 笔提交**（在 `704af8b4` 截面为 `515 files changed, +76,276 insertions, -84,901 deletions`；叠加 `7f5c054a` 的 `+193 / -8` 与 `a00e221f` 的 `+363 / -1,025` 后，净删减约 `9,300` 行）。按自然日统计，这 202 笔提交分布在：`11-02` 深夜 4 笔、`11-03` 8 笔、`11-04` 91 笔、`11-05` 49 笔、`11-10` 47 笔、`11-11` 3 笔（`704af8b4`、`7f5c054a`、`a00e221f`）。

之所以出现“提交多达 202 笔而全仓总行数反而净减”，源于本区间内发生的三件结构性大事：
1. **`development/` 历史流水账大清理与架构审计重整**（`873af90f`..`20af1c41` 等 22 笔文档提交）：删除了旧 `development/README.md`（逾 2.1 万行）、`comptime-vm.md`（逾 1.1 万行）、`implementation-plan.md`（近 7 千行）等按轮追加的陈旧记录，净删减 `development/` 近 `5.0` 万行，代之以按主题划分的现状边界文档（明确标注目标架构尚未整体实现）；
2. **四个长期停用遗留 crate 正式退役**（`c5f4481d`，`2026-11-04`）：删除了根目录 `Cargo.toml` 中早已注释停用、引用不存在路径 `compiler/ty` 的四个历史遗留目录——`compiler/typeck`、`compiler/mir`、`compiler/mir_build`、`compiler/codegen`（共 11 个跟踪文件、`-3,089` 行），使 `compiler/` 下含 `Cargo.toml` 的 crate 总数从 **30 个正式收敛为 26 个活动 workspace 成员**（此前 `cd892033` 还移除了未使用的 `salsa = "0.22"` 依赖）；
3. **`compiler/middle` 旧类型上下文 `TyCtxt` 整体退役**（`8b5866c0`，`2026-11-04`）：删除了无任何生产消费者写入的 `compiler/middle/src/ty/` 子系统（4 个文件 `759` 行）、`Db::ty_ctxt`、`adt_def` / `def_ty_exists` 空壳查询以及 `intrinsic::initialize` 未使用的 `_ty_ctxt` 形参，使 `middle/src` 从 `1,158` 行精简至 **`357` 行**，仅保留真实在用的 `hir_package` 查询与所有权封装。

与此同时，活动编译器与内置库本身仍在显著扩张：26 个活动 Rust crate 总代码量从 `11-02` 晚间的 `763,275` 行（含当时未删的 4 个停用 crate）增长至 **`803,746` 行**（`704af8b4` 截面为 `804,223` 行，经 `7f5c054a` `+185` 行与 `a00e221f` `-662` 行净变化后为 `803,746` 行，较 `10-31` 晚间的 `732,423` 行净增逾 **`+7.1` 万行**）；六个内置包 `library/` 从 `10-31` 晚间的 40 个文件（`4,271` 行）、`11-02` 晚间的 52 个文件（`4,918` 行）增长至 **53 个 `.fl` 文件（`4,969` 行）**。

### 1.2 全仓 26 个活动 Rust Crate 与 6 大内置包精确代码量盘点

下表列出 `704af8b4` 静态截面全仓 26 个活动 crate 与 6 个内置包的精确行数，并在备注中标明 `11-11` 当晚最新两笔提交（`7f5c054a`、`a00e221f`）及 `src/` 内联测试占比的关键拆解事实：

| 模块 / Crate | `src/` 行数 | `tests/` 行数 | 合计行数 | 相对 `11-02` 晚 (`cd892033`) 位移与结构事实 |
|---|---:|---:|---:|---|
| `elaboration` | `109,085` | `11,608` | `120,693` | 较 `cd892033` (`103,167`) `+5,918` 行；随后 `a00e221f` 退役重复名义输入准备净减 `-774` 行至 `108,311` 行 |
| `program_verification` | `70,290` | `731` | `71,021` | 资源、移动、内存来源与有限域证明检查器（`moves.rs` 逾 1.8 万行、`memory.rs` 逾 1.0 万行） |
| `comptime_interpretor` | `70,022` | `12,384` | `82,406` | 较 `cd892033` (`57,617`) 表面净增 `+12,405` 行；**拆解后非测试生产代码仅 `31,910` 行（`+3,130`），`src/` 内 `#[cfg(test)]` 测试高达 `38,112` 行（占 `54.43%`）** |
| `nir` | `30,488` | `26,960` | `57,448` | 较 `cd892033` (`26,019`) `+4,469` 行；新增 `value_admission.rs`、有界阶段遍历与名义字段替换预算 |
| `luna` | `29,701` | `296,849` | `326,550` | 单二进制 CLI、构建上下文、LLVM 宿主降码及近 30 万行端到端集成测试 |
| `type_resolution` | `16,458` | `18,195` | `34,653` | 较 `cd892033` (`14,497`) `+1,961` 行；新增有界声明目录、分派目录及失败原因保真重放 |
| `ptc` | `12,370` | `6,103` | `18,473` | 较 `cd892033` (`12,297`) `+73` 行；`7f5c054a` 再增 `+71` 行 `src/` / `+108` 行 `tests/`（名义值索引相异性证明） |
| `iir` | `11,623` | `3,737` | `15,360` | 较 `cd892033` (`11,409`) `+214` 行；`staging.rs` 占 `5,577` 行，函数体仍直接包裹 `nir::program::Function` |
| `materialization` | `9,328` | `1,091` | `10,419` | 较 `cd892033` (`7,976`) `+1,352` 行（其中 `src/` 内联测试 `1,601` 行）；新增惰性 `SourceInvocationQueries` |
| `ast_lowering` | `7,788` | `0` | `7,788` | AST → HIR 降级（`lift` 节点在此处仍落入 `unreachable!()`） |
| `verification_core` | `7,260` | `4,599` | `11,859` | 程序验证公共基础层 |
| `parse` | `7,056` | `2,498` | `9,554` | 递归下降语法分析器（`@` 当前仅解析包路径前缀，无宏语法解析） |
| `hir` | `6,097` | `4,736` | `10,833` | 高级语法中间表示（携带 builder `DeliveredType` 通道） |
| `comptime_compiler` | `5,331` | `1,133` | `6,464` | `src/` 较 `cd892033` **0 行净变化**；直接编译 `nir::Expr`，拒绝 104 种 `ExprKind` 中的 13 种 |
| `resolve` | `4,355` | `1,213` | `5,568` | 名称与模块解析器 |
| `ast` | `2,902` | `188` | `3,090` | 抽象语法树定义 |
| `comptime_runtime` | `2,178` | `2,483` | `4,661` | 较 `cd892033` **0 文件改动**；承载 `Integer`、`DecimalValue`、`BitVec`、平铺 `Object<V>` |
| `lex` | `1,779` | `483` | `2,262` | 词法分析器（含 `Symbol` 裸指针 `transmute`） |
| `query` | `822` | `522` | `1,344` | 会话内查询引擎（无跨会话磁盘指纹持久化） |
| `diagnostic` | `699` | `0` | `699` | 诊断渲染基础设施 |
| `intrinsic` | `640` | `431` | `1,071` | 已移除对 `middle::TyCtxt` 的无用依赖，仅维护 `language-items` 表 |
| `middle` | `357` | `139` | `496` | 较 `cd892033` (`1,158`) **净减 `-801` 行**；退役 `middle::ty`，全仓仍仅 `hir_package` 单一查询 |
| `symbol` | `292` | `0` | `292` | 驻留符号表 |
| `comptime_executor` | `264` | `484` | `748` | 调用记忆化缓存容器（在 `elaboration` 中 **0 生产调用者**） |
| `interface` | `237` | `0` | `237` | 编译器会话入口包装（已移除旧类型查询包装） |
| `vfs` | `234` | `0` | `234` | 虚拟文件系统 |
| **Rust 26 Crate 合计** | **`407,656`** | **`396,567`** | **`804,223`** | 叠加当晚 `7f5c054a` + `a00e221f` 后合计 **`803,746` 行** |
| **内置包 `library/` (6 包)** | **53 文件** | — | **`4,969`** | `meta` 24 文件 `2,872` 行、`builtin` 18 文件 `1,984` 行、`build` 5 文件 `75` 行、`attrs` 4 文件 `26` 行、`std` 1 文件 `10` 行、`verification` 1 文件 `2` 行 |

### 1.3 十二维核心契约跨期对比记分卡（`10-31` 晚 → `11-02` 晚 `cd892033` → `11-11` 晚 `a00e221f`）

| 维度 | `10-31` 晚 (`414e2017`) | `11-02` 晚 (`cd892033`) | `11-11` 晚 (`a00e221f`) 核实状态 |
|---|---|---|---|
| **`D01` 单一字节码 VM** | 具体 `IIR` 进字节码；树解释器 `50,235` 行 | 门控未改；`src/` `57,617` 行 | **门控未改（`cleanup`/`effect` 禁用字节码，13 种 `ExprKind` 静默回退树解释器，4 处 `Arc<Expr>` 载体）；`src/` 达 `70,022` 行（生产 `31,910` + 内联测试 `38,112`）；`comptime_compiler` 仍编译 `nir::Expr`** |
| **`D02` 跨调用缓存与世界** | `CodeSession` 初建；`IIR` 旁路 | 会话内索引；无跨查询 VM 世界 | **退役 `memoization` 的 `IIR` 分期，改走源码 VM + `DeclarationSnapshot`；但每次调用仍新建 `Interpreter`，且 `elaboration` 完全未使用 `CodeSession`，`memoization::Invocation` 在生产前端 0 调用者** |
| **`D03` 交织挂起与容器代价** | 同步调用；闭合列表摘要 | 持久平衡树列表；无挂起 | **新增 `InvocationSession`，但仅服务 `AssociatedHostRequest` 且外层同步死循环驱动，对未决 `MetaId` 仍 0% 栈帧挂起；抽象作用域列表、`List<Type>` 准入、`Deref` 切片化与平铺 `Object` 仍为 `O(N)`** |
| **`D04` `Tuple` / `List` 零特判** | `Role` 特权表；13 处 `H::List` | 长度/拼接改普通依赖调用；`Role` 仍在 | **`BuiltinCallable`（2 变体）、`Role`（3 变体）、`NormalFormArgument`（10 变体）、`nir::Term` 三重 `Tuple` 表示未删；`elaboration` 中 `H::List` 特判增至 16 处；动态 NF `F<.Es = Es>` 仍报错** |
| **`D05` NF 头与自定义值域** | 开放依赖元组/不透明域可声明，0 具体值 | 具名函数/方法值可进有限模型 | **用户不透明 NF 头（`Identity<T>`）仍 0% 支持构造或冻结任何具体值；捕获闭包与 `Code` 仍被 NF 准入与冻结全面拒绝；`a00e221f` 统一了声明与名义子句输入规划** |
| **`D06` `TypeCore` / `EnvironmentPlan`** | `IIR` 两处零洞 `TypeRef` 破冰 | 仍为空参数表，`EnvironmentPlan` 无定义 | **`cd892033..a00e221f` 期间 `TypeCore`/`TypeRef` 0 改动：100% 生产绑定仍为 `vec![]` 零洞闭合类型；`elaboration`/`type_resolution`/`ptc` 0 使用（全用 44 变体裸 `Term`）；`EnvironmentPlan` 0 处 Rust 定义** |
| **`D07` `lift` 运行时依赖类型** | 0% 实现 | 0% 实现 | **仅词法/AST 解析为 `NodeKind::LiftType`，进入 `ast_lowering/src/expr.rs:1767` 直接触发 `unreachable!()` 崩溃；HIR 及后续全链路 0% 实现** |
| **`D08` 符号位宽 `BitVec<n>`** | `Primitive::BitVec(usize)` | 原语表示未改 | **未改：开放泛型签名位置 `BitVec<n>` 在 `elaboration/src/program.rs:3939` 直接报错拒绝，仅函数体局部注解可延迟至实例化后求值** |
| **`D09` PTC 命题约束求解** | 4 原子；CDCL + 可逆并查集上线 | 有限 `Type` 模型回溯与唯一投影导出 | **`Atom` 仍仅 4 / 19 种；Tseitin 辅变量未上统一 `Trail`；行/Trait/Kind/整数理论每次从头重算；无跨查询学习；含 `Atom::Trait` 时模型见证直接返回 `None`；`7f5c054a` 补齐保留名义值索引相异性证明** |
| **`D10` 按需增量 Query** | 仅 `hir_package` | 绑会话生命周期、删 Salsa 壳，仍仅 `hir_package` | **退役 `middle::ty` 后 `middle` 仅剩 357 行，生产查询依然只有唯一一个 `hir_package`；无跨会话磁盘缓存，无声明级按需 Query 驱动的 Elaboration** |
| **`D11` CMTT、模板、Builder 与宏** | 单态 `Struct`/`Enum` Builder；反射 46 行 | 新增 `NewtypeBuilder`；反射扩充；局部定义克隆 | **单态 `Struct`/`Enum`/`Newtype` Builder（泛型/函数/Trait/Impl Builder 0%）；反射 121 行 16 方法（无布局/签名反射）；`Splice` 在库中未声明；模板/派生多处 `"not implemented"`；`^attrs.abi(.c)` 编译期报错 0% 降码；宏 0%** |
| **`D12` 内置包与编译期指针** | 40 文件；`Value::Pointer` 仍在；`std` 10 行 | 52 文件；双阶段 `Eq`/`Hash`/`Ord`；`std` 10 行 | **53 文件 `4,969` 行（新增 `ComptimeEq for Type` 与 `?T`/`!E T` 的 `ComptimeOrd`）；无业务体裸 `'builtin` 但 9 个绑定文件存在跨包/跨文件重复及 2 处无类型绑定；运行时 `str` 资源来源仍硬报错；`math` 386+386 双份重复；`std` 仍 10 行空壳；`Value::Pointer` 与指针复制许可钩子仍在** |


---

## 2. 编译期虚拟机（Comptime VM）与解释器双引擎、世界存储及容器代价深度取证

Flurry 设计规范（`docs/comptime/overview.md`、`docs/comptime/index.md` 与 `AGENTS.md` 第 5 节）对编译期系统的终局定位十分明确：**全语言的编译期求值、类型计算与元编程运行在同一个真正的虚拟机（VM）之上，消费统一的中间表示，具备确定性的值引用语义（“comptime 没有指针；comptime 方法的 `self` 使用值引用语义”），并与前端类型推断按需交织**。本节对 `704af8b4` / `a00e221f` 下编译期子系统的真实结构做逐层拆解。

### 2.1 七万行 `comptime_interpretor/src` 的真实构成、字节码准入门控与树解释器静默回退

表面统计显示，`compiler/comptime_interpretor/src` 从 `11-02` 晚间的 126 个文件（`57,617` 行）膨胀至 168 个文件（`70,022` 行），净增 `+12,405` 行；而与此同时，`compiler/comptime_compiler/src`（`5,331` 行）与 `compiler/comptime_runtime/src`（`2,178` 行）在整整 202 笔提交中净增行数为 **`0` 行**。深入对每个 `.rs` 文件执行大括号配平的 `#[cfg(test)]` 剥离统计后，真相如下：

1. **生产代码与内联测试的精确占比（测试反超生产代码）**：
   - 在 `comptime_interpretor/src` 的 `70,022` 行中，**非测试生产代码实际为 `31,910` 行**（分布在 112 个文件中，较 `cd892033` 的 `28,780` 行净增 `+3,130` 行，仅占总增量的 `25.23%`；其中主文件 `src/lib.rs` 的生产代码还从 `6,110` 行缩减到了 `5,402` 行）；
   - **放在 `src/` 目录内部的 `#[cfg(test)]` 单元测试高达 `38,112` 行**（占整个 `src/` 目录的 **`54.43%`**，其中 56 个专用测试模块占 `18,722` 行，生产文件尾部的内联测试块占 `19,390` 行，本区间净增测试 `+9,275` 行，占总增量的 `74.77%`）；
   - 新增的 `+3,130` 行生产代码主要落在四大模块：显式堆栈执行会话 `src/invocation/session.rs`（生产 `612` 行）与关联成员宿主请求协议 `src/invocation/host.rs`（生产 `267` 行）、有界被动类型视图与值准入 `src/value_types.rs`（生产 `678` 行）及 `src/type_descriptions.rs`（生产 `449` 行）、可恢复入参收集 `src/input_collection.rs`（生产 `393` 行）、以及阶段声明目录共享 `src/code_session.rs`（新增生产 `118` 行）。

2. **`bytecode_invocation_available` 门控与多点静默回退树解释器原封未动**：
   - 打开 `compiler/comptime_interpretor/src/bytecode.rs:780-785`，字节码总门控一字未改：
     ```rust
     pub(super) fn bytecode_invocation_available(&self) -> bool {
         self.comptime_only
             && self.bytecode_enabled
             && self.cleanup_schedule.is_none()
             && self.effect_state.environment.is_empty()
     }
     ```
   - 任何携带作用域资源清理计划（`cleanup_schedule.is_some()`）或活跃代数效应处理器环境（`!effect_state.environment.is_empty()`）的编译期调用，以及所有运行时参考执行（`Interpreter::new` / `from_iir*` 初始化 `comptime_only: false`）、嵌套深度 `depth > 0` 的分期 NF 输入（`bytecode.rs:865`），均一律被挡在字节码 VM 门外，直接落回 `src/lib.rs` 的 AST 树遍历解释器；而新引入的 `Interpreter::start_invocation`（`src/invocation/host.rs:144`）更是额外加上了 `self.graph.is_none()` 限制，拒绝所有 `IIR` 图构造的解释器实例。
   - 即便通过了入口门控，`comptime_compiler/src/lib.rs:3178` 的 `Builder::compile_expr` 依然通过通配分支 `_ => return Err(Error::Unsupported(source))` **直接拒绝 `nir::program::ExprKind` 全部 104 个变体中的 13 个变体**（包括 5 个代数效应变体 `EffectResume`/`EffectHandle`/`EffectRun`/`EffectComputation`/`EffectRequest`、6 个指针变体 `AddressOf`/`ReadPointer`/`PointerAnonymousField`/`PointerField`/`WritePointer`/`BitWritePointer`，以及 `StagedValue` 和 `TemplateEqual`）。`bytecode.rs:764` 捕获 `Error::Unsupported` 后将其静默映射为 `Ok(None)`，随即在 `invocation/session.rs:332-336` 回退调用树解释器 `vm.eval(&frame.body, &mut frame.environment)`；
   - 更有甚者，即便已在字节码帧内运行，遇到接口契约 `requires` / `ensures` 条件时，字节码器仍通过 `Progress::Contract { expression: Arc<Expr>, .. }`（`bytecode.rs:177-180, 1766-1769`）逃逸回树解释器的 `eval_contract_condition` 执行，从未将契约表达式编译为字节码。

3. **字节码编译器依然直接编译前端 `nir::Expr`，并残留 4 处 `Arc<Expr>` AST 载体**：
   - `compiler/comptime_compiler/Cargo.toml:7` 的唯一依赖仍是 `nir = { path = "../nir" }`，对 `compiler/iir` 零依赖；
   - 在已编译产出的字节码指令与辅助结构中，仍直接嵌有 **4 处未降级的 `Arc<nir::program::Expr>` 语法树引用**：`Op::TypeInputPlan`（`comptime_compiler/src/lib.rs:169-173`）、`Op::DefaultArgument`（`lib.rs:438-443`）、`closures::Constructor.body`（`closures.rs:6-11`）以及供列表下标和对象访问使用的 `leaf_inputs::Selector::Literal(Arc<Expr>)`（`leaf_inputs.rs:4-7`）。

### 2.2 世界存储、跨调用缓存的真实接线断层：`elaboration` 零接入 `CodeSession`，`memoization` 零生产调用者

本区间内，`development/world-storage-and-lifetimes.md` 撰写了分块版本化不可变世界（`WorldRead` / `DraftOwner` / `PreparedWorld` / `PinnedNode`）的目标方案，同时代码层落地了 `DeclarationSnapshot` 共享（`ecbcfa46`..`d4a26c57`）并删除了 `luna/src/memoization/staging.rs` 的 `IIR` 预分期（`80a6581a`、`10d007dd`）。然而逐一核查全仓生产调用链后，暴露出三处极为关键的接线断层：

1. **分块持久化世界存储尚无任何 Rust 实现，每次编译期调用依然新建空白 `Interpreter`**：
   - 正如 `code_session.rs:9-11, 143-145` 与 `world-storage-and-lifetimes.md:798-800` 所印证，当前不存在跨查询存活的 VM 世界；无论是宿主 CLI 调用、键协议比较/哈希还是前端必需常量求值，每次调用均重新构造一个新的 `Interpreter` 实例，仅通过 `DeclarationSnapshot`（包装 `Arc<nir::program::Package>` 与 `OnceLock` 声明目录）共享只读包级索引。

2. **最繁忙的主战场 `compiler/elaboration` 完全没有接入 `CodeSession`**：
   - 核查前端所有触发编译期求值的生产入口——包括执行必需编译期实参求值的 `PreparedRequired::invoke_in_world`（`compiler/elaboration/src/program/required/prepared.rs:384, 458`）以及执行类型级编译期函数调用的 `type_computations::Session::new_resolving_in_scope`（`compiler/elaboration/src/type_computations.rs:417`）——**没有任何一处传入或持有 `CodeSession`**！
   - 这意味着在整个十万行 `elaboration` 类型检查期间，每一次编译期函数调用都在构造全冷态的 `Interpreter::for_comptime_resolving_in_scope_in_budget`，每次从头建立源码声明索引、执行阶段检查并重新把同一函数体编译成字节码；`CodeSession` 目前实际上只在 `luna` 驱动层的直接命令行调用（`PreparedInvocation`）与 `comptime_keys::Protocol` 中生效。

3. **`luna::memoization::Invocation` 与 `comptime_executor::Cache` 在生产编译管线中调用者为零**：
   - 全仓检索 `memoization::Invocation` 与 `comptime_executor` 可见，除 `compiler/luna/src/memoization.rs` 自身定义、`luna/src/lib.rs:28` 导出以及 `compiler/luna/tests/*.rs` 集成测试外，**`elaboration`、`materialization`、`type_resolution` 与 `luna` 正常编译主干中没有任何一处调用它**。前端在编译同一包内成百上千次重复的纯编译期函数调用时，并未经过 `comptime_executor::Cache` 结果记忆化。

4. **VM 栈帧对未决类型推断变量依然是 0% 挂起交织**：
   - 提交 `87b63ab7` 新增的 `InvocationSession`（`comptime_interpretor/src/invocation/host.rs:14-139`）虽然提供了 `poll()` / `resume()` 接口，但该状态机**仅用于线性体内的关联成员选择请求 `AssociatedHostRequest`**，且其唯一非测试调用点 `luna::invocation::invoke_with_resolvers`（`luna/src/invocation.rs:327-346`）是在一个紧邻的同步 `loop` 中立即阻塞跑完的；
   - 在前端 `elaboration` 中，`type_computations::Session`（`type_computations.rs:1220-1235`）依然必须在进入 VM 之前先确认 `pending.inputs.dependencies(context)` 集合为空（否则留在外围 `State::Waiting(BTreeSet<MetaId>)`），一旦启动 `Interpreter` 即同步运行到底，VM 帧内部不存在任何针对未决 `MetaId` 的挂起或让出机制。

### 2.3 容器求值复杂度、`Value::Pointer` 违规残留与全仓 89 处裸指针地址转型清点

1. **持久列表与平铺 `Object` 仍保留的线性 `O(N)` 扫描边界**：
   - 虽然 `ListValues` 底层采用了叶容量 64 的高度平衡持久二叉树（`list_values/storage.rs:9-30`），且闭合标量列表（`UniformScalar`）可跳过逐元素类型重检（`value_types.rs:206-225`），但在以下四类高频场景中仍退化为 `O(N)` 全量遍历或深拷贝：
     - **含抽象参数作用域**：`scoped_representation_work`（`comptime_interpretor/src/lib.rs:608-621`）在 `parameters` 或 `value_parameters` 非空时拒绝为 `List<Type>`、`List<Integer>`、`List<Nominal>` 等非标量列表缓存 `Summary`，每次跨边界检查均重扫全部元素；
     - **非统一标量元素类型准入**：`value_types.rs:226-245` 对 `uniform_scalar()` 为 `None` 的列表（含最重要的 `List<Type>`！）逐元素执行 `O(N)` 类型准入；
     - **`Deref<Target = [Value]>` 连续切片物化**：`list_values.rs:125-135` 实现的 `Deref` 一旦被调用方隐式解引用为 `&[Value]`（如 `visit_owned_graph`），即刻克隆全部 `N` 个元素填入 `flat: OnceLock<Arc<Vec<Value>>>`；
     - **`Object` 平铺数组存储**：`comptime_runtime/src/object.rs:37-39` 的 `Object<V>` 依然是平铺 `Vec<Entry<V>>`，每次 `Append`/`Insert`/`Replace`/`Remove`/`Concat`（`object_edits.rs`）与每次 `scoped_representation_work` 均执行无摘要的 `O(N)` 全表克隆或扫描。

2. **违背“comptime 没有指针”铁律的 `Value::Pointer` 与复制许可钩子依然贯穿全栈**：
   - `compiler/comptime_interpretor/src/lib.rs:167` 依然定义着 `Value::Pointer(PointerValue)`（`src/memory.rs:514`），且树解释器第 `2825-2903` 行与第 `4429` 行完整保留着 `AddressOf`、`PointerAnonymousField`、`PointerField`、`ReadPointer`、`WritePointer`、`BitWritePointer` 六种指针求值分支；
   - 更值得注意的是，`Interpreter::with_budgeted_pointer_copy_permission`（`src/lib.rs:2147-2155`）不仅服务于运行时参考执行，至今仍被**全部五个纯编译期 VM 构造点显式挂载**：`elaboration/src/type_computations.rs:390, 442`、`elaboration/src/program/required/prepared.rs:479`、`luna/src/invocation.rs:299`、`luna/src/memoization.rs:801` 与 `luna/src/comptime_keys.rs:334`。

3. **全仓 26 个 Crate 裸指针转整数（`as *const ... as usize`）地毯式清点**：
   - 扫描全部生产 `.rs` 代码，当前共存在 **89 处**裸指针地址转 `usize` 操作，分布在 4 个 crate（另有 2 处 `std::ptr::hash` 与 4 处 `Symbol` 内部 `Intern<String>` ↔ `u64` 的 `unsafe { transmute }`）：
     - **`compiler/program_verification`：71 处**（`memory.rs` 61 处、`memory/effects.rs` 7 处、`flow.rs` 1 处、`moves/effects.rs` 1 处、`optimization.rs` 1 处），全部将 `expr as *const Expr as usize` 直接充当 `BTreeMap` / `BTreeSet` / `HashMap` 的键，使有序集合的遍历顺序直接取决于宿主堆内存分配器地址；
     - **`compiler/comptime_interpretor`：13 处**（`scoped_restore.rs` 4 处、`bytecode.rs` 2 处、`input_bodies.rs` 2 处、`comptime_graph.rs` 2 处、`lib.rs` 2 处、`memory.rs` 1 处，另有 `bytecode.rs:567` 与 `closure_identity.rs:22` 共 2 处 `std::ptr::hash`），用于对象图环检测集合、`scoped_restore` 别名表及 `Weak<Expr>` 局部缓存桶；
     - **`compiler/luna`：4 处**（`host/llvm/closures.rs` 3 处、`host/llvm.rs` 1 处），在 LLVM 闭包降码中以 `Expr` 裸指针地址索引表项；
     - **`compiler/elaboration`：1 处**（`program/constants.rs:994` 的 `Arc::as_ptr(closure) as usize`）。


---

## 3. NormalForm 通用机制与 `Tuple` / `meta.List` 内置特权残留深度评估

`AGENTS.md` 第 5 节与 `docs/type/type-calculation.md`、`docs/type/tuple.md` 对类型构造机制划定了严明的通用性红线：**不得为 `Tuple`、`meta.List<Type>` 或其他具体库定义设计特异的语言规则；NF 参数按签名接收普通 `comptime` 值，`meta.List<Type>` 及其值不例外；禁止将类型列表硬编码为 NF 参数类别、专用参数槽或唯一允许的变参收集类型；同样的通用机制必须适用于用户定义**。本节对 `a00e221f` 下 NF 机制的真实进展与内置特权残留逐一取证。

### 3.1 声明与名义子句输入规划统一（`704af8b4` + `a00e221f`）与计量化值准入

在 `cd892033..a00e221f` 区间内，围绕 NF 与名义类型的入参准备完成了两项局部收敛：
1. **统一声明输入规划器并退役名义类型重复子句路由**（`5998ba7b`、`704af8b4`、`a00e221f`）：`compiler/elaboration/src/program/declaration_inputs.rs`（`1,160` 余行）统一接管了可调用体子句包、名义类型实例与成员实例的参数路由、默认环境绑定及来源顺序观察，`a00e221f` 一次性从 `clause_inputs.rs` 与 `type_defaults.rs` 删除了逾 `850` 行重复的子句等待队列与身份重建代码，并在 `resolve` / `ast_lowering` 中保留了名义变参声明输入以便名义收集器使用列表值；
2. **集中化预算计量的 NF 值域校验**（`d2633ab0`、`6a6f2747`、`bdb1a350`）：新增 `compiler/nir/src/normal_forms/validation.rs`（`230` 行）与 `compiler/nir/src/value_admission.rs`（`316` 行），移除了旧版不计预算的 `supported_input_type*` 适配器，使 `iir/src/type_links/applications.rs` 在 `iir::Package::validate` 阶段亦能重验闭合 NF 实参的值域合法性（`00b61872`）。

### 3.2 原封未动的五道特判高墙：内置 `Role` 特权、零用户具体值与三重 `Tuple` 表示

尽管外围参数路由做了代码合并，但触及 NF 核心语义的五处内置特判在 `a00e221f` 中无一拆除：

1. **`BuiltinCallable` 与 `Role` 内置身份特权表一字未改，用户自定义不透明 NF 类型依然是“零具体值空壳”**：
   - `compiler/nir/src/normal_forms.rs:16-50` 的 `BuiltinCallable` 依然硬编码 `List` 与 `Tuple` 两个变体；第 `65-71` 行的 `Role` 依然硬编码 `Opaque`、`Tuple`、`TypeList` 三个变体；`normal_forms/validation.rs:76-90` 与 `normal_forms.rs:236-270` 依然显式按 `is_list(*head)` 和 `is_tuple(*head)` 分支放行集合与积类型权限；
   - 对于用户源码声明的不透明 NF 头（如 `pure comptime fn Identity<T> -> Type { T }`，标记为 `Role::Opaque`），虽然可以声明依赖参数 `<T, x: Identity<T>>` 并转发符号刚性变量 `Term::Rigid`，但**全栈不存在任何途径构造、冻结或准入任何一个属于 `Identity<bool>` 的具体值**：在 `comptime_interpretor/src/normal_terms.rs:118-191, 683-769` 中，没有任何具体 `Value` 变体能冻结到 `Role::Opaque` 域；在 `nir/src/value_admission.rs:186-315` 中，具体 `NominalValue` 仅对 `Role::TypeList` 或 `Term::Nominal` 放行，`TupleValue` 仅对 `Role::Tuple` 放行，标量字面量直接报 `"nominal value index lacks matching completed domain evidence"` 拒绝。

2. **独立于主表达式 IR 的微缩语法树 `NormalFormArgument`（10 变体）依然割裂存在**：
   - `compiler/nir/src/program.rs:342-383` 依然定义着专供 NF 输入使用的第二套表达式枚举 `NormalFormArgument`（共 10 个变体：`List`、`Value`、`ListSpread`、`Null`、`Unit`、`Integer`、`If`、`Block`、`Tuple`、`Match`），拥有自己独立的求值与替换通道，尚未为普通 `nir::Expr` 所替代。

3. **`elaboration` 中的 `H::List` 语法特判不降反增至 16 处（跨 10 个文件）**：
   - 全量检索 `compiler/elaboration/src/` 可见，直接匹配 `H::List` 的硬编码位点共 **16 处**，分布在 `declaration_inputs.rs`（`423, 430` 展开字面量列表）、`normal.rs`（`429, 650, 1737` 动态 NF 合成 `H::List` 并降级为 `NormalFormArgument::List`）、`open_functions.rs`（`158, 1359, 3153`）、`expression_values/special.rs`（`790, 812` 将列表字面量降级为专用 `K::TypeList`）、`lexical_inputs/dependencies.rs:960`、`error_handlers/type_labels.rs:11`、`required.rs:3023`、`effects.rs:31`、`spreads/layout.rs:596` 与 `cmtt/generators/inference.rs:1218`；另有 `builtin_bindings.rs:66-72` 直接映射 `BuiltinCallable::{Tuple, List}`。

4. **`Tuple` 在 `nir::Term` 中的三重分裂表示分毫未动**：
   - 在 `compiler/nir/src/types.rs` 的 44 个 `Term` 变体中，元组依然同时占据三套表示：第 `206-210` 行的 `Term::NormalForm`（配合 `Role::Tuple`）、第 `230` 行的 `Term::Tuple(Vec<Term>)`（注释自承为 `"Internal product view and legacy unbound frontend representation"`）以及第 `235` 行的 `Term::TupleValue(Vec<Term>)`。

5. **捕获闭包、`Code` 值与动态局部 NF 具名实参调用（`F<.Es = Es>`）依然全面受阻**：
   - **捕获闭包与 `Code` 值**：`normal_forms.rs:284` 拒绝 `Term::Closure` 与 `Term::ContextualClosure` 作为 NF 参数域；`Code` 类型甚至在 `nir::Term` 中没有对应变体（仅存于函数侧表 `nir::code_interfaces`）；`normal_terms.rs:626-679, 768` 仅允许无任何词法捕获的具名声明实例冻结为 `Term::FunctionValue`，任何非空捕获闭包或 `Value::Code` 一律返回 `ErrorKind::Unsupported`；`value_admission.rs:141-161` 亦拒绝 `Term::ClosureSnapshot`；
   - **动态局部 NF 具名调用**：当把 `Tuple` 或用户 NF 头绑定给局部/高阶变量 `F` 后调用 `F<.Es = Es>` 时，若带变参收集器，`elaboration/src/program/normal.rs:644` 直接报错 `"dynamic normal-form collection currently requires positional elements"`；若不带变参收集器，`program.rs:6791` 因 `Term::Function` 不保存形参名而置 `declarations = None`，在 `arguments.rs:312-314` 直接报错 `"no named parameter entry"`。

---

## 4. `TypeCore` / `EnvironmentPlan`、运行时依赖类型、PTC 求解器与 `IIR` 晚间评估

### 4.1 `TypeCore` / `TypeRef` 零变动现状、`lift` 降级崩溃与 `BitVec<n>` 签名封锁

1. **`TypeCore` / `TypeRef` / `EnvironmentPlan` 在 202 笔提交中实质进展为零**：
   - 核查 `compiler/nir/src/types.rs:1586-1787`，`TypeCore`、`TypeInterner` 与 `TypeRef` 在 `cd892033..a00e221f` 整个区间内 **0 行改动**；
   - **`EnvironmentPlan` 在全仓 `.rs` 源码中依然是 0 处定义、0 处出现**（仅存在于 `docs/compilation/runtime-dependent-types.md:153` 与标注为“未实现”的 `development/type-references-and-environments.md`）；
   - 用于抽取运行时依赖洞的 `TypeInterner::abstract_runtime` / `abstract_runtime_with_budget`（`nir/src/types.rs:1611-1676`）在全仓生产代码中**调用者为 0**（仅在单元测试中被调用）；
   - 全仓仅有的两处生产 `TypeRef` 消费者——`iir::CallableIdentity::intern`（`iir/src/lib.rs:58-61`）与 `iir::TemplateStorage::new_in`（`iir/src/template_storage.rs:174-177`）——**100% 传入空洞表与空实参表 `vec![]`**，且 `CallableIdentity::closed_signature`（`iir/src/lib.rs:65-70`）显式拒绝任何非空洞或非空实参；
   - 前端三大核心 crate（`elaboration`、`type_resolution`、`ptc`）对 `TypeCore` / `TypeRef` / `TypeInterner` 的引用数为 **`0`**，100% 直接操作拥有 **44 个变体**的裸 `nir::Term` 枚举树。

2. **运行时依赖类型 `lift` 在 AST 降级阶段直接触发 `unreachable!()` panic**：
   - 对照 `docs/type/runtime-dependent-type.md` 规定的运行时值提升算子 `lift`，当前仅有词法与语法分析器将其解析为 `ast::NodeKind::LiftType`（`compiler/parse/src/expressions.rs:325`）；
   - 一旦进入 AST → HIR 降级器 `compiler/ast_lowering/src/expr.rs:213-1768`（`lower_non_operator_expr`），由于没有任何分支处理 `NodeKind::LiftType`，编译器直接在第 **`1767` 行命中 `_ => unreachable!()` 当场崩溃**；`compiler/hir` 中亦不存在任何 `Lift` 节点（`elaboration/src/program/effects.rs:316` 合成的 `Term::Runtime` 仅用于内部非依赖效应请求参数）。

3. **开放泛型签名中的符号位宽 `BitVec<n>` 依然被硬性拒绝**：
   - 尽管 `library/builtin/primitives.fl:8` 声明了 `pub typealias BitVec<n: Integer> = .BitVec'builtin<n>;`，但底层 `nir::Primitive::BitVec(usize)`（`nir/src/types.rs:42`）只能存储编译期具体常数 `usize`；
   - 在签名与类型形成入口 `Checker::type_expr`（`elaboration/src/program.rs:3904-3960`）中，若位宽 `n` 是开放泛型参数，第 `3939` 行立即报错：`"BitVec width is still an abstract comptime value; symbolic widths are not supported at this type formation boundary"`（仅开放函数体内部的局部 `let` 注解可通过 `open_functions.rs:1914-1936` 的特判延迟到单态化后求值）。

### 4.2 PTC 命题求解器（`12,441` 行）与 `type_resolution` 的能力边界

在 `cd892033..a00e221f` 区间内，`compiler/ptc` 先在 `1a9771b0` 新增 `model_domain.rs`（允许有限模型重放接纳带不透明 NF 域标签的冻结载荷），又在今晚 `20:53` 的 `7f5c054a` 扩充 `value_indices.rs`（支持从保留的不可变元组、带标签载荷及其标量字段证明名义类型实例相异性，同时不对不透明工厂授予单射性）；`type_resolution`（`+1,961` 行）则重构了有界声明目录并区分了 `Budget` / `Unresolved` / `Invalid` 失败原因。然而对照 `docs/type/propositional-constraints/` 规范，五项根本缺口依然清晰在列：

1. **原子谓词覆盖率仍锁死在 4 / 19（`21.1%`）**：`compiler/ptc/src/lib.rs:41-46` 的 `pub enum Atom` 依然仅有 `TypeEqual`、`IntLe`、`Kind`（仅覆盖 9 种基础分类，不含 `struct`/`enum`/`newtype`）与 `Trait` 四种；正式规范 `docs/type/propositional-constraints/atoms.md:134-155` 定义的 `A03 InUniverse`、`A04 Qualified`、`A05 HasSlot`、`A06 HasHeadShape`、`A07 Matches`、`A08 Compatible`、`A09 Subtype`、`A11 NotSized`、`A13 IntCongruent`、`A14 BVUnsignedLe`、`A15 BVSignedLe`、`A16 RowContains`、`A17 RowSubset`、`A18 RowDisjoint`、`A19 PredicateCall` **共 15 种规范原子在 `ptc::Atom` 中仍为 0 变体**；
2. **Tseitin 辅助布尔变量仍未并入统一 `Trail`，且除 EUF 外全部理论求解器均为非增量全量重算**：`ptc/src/boolean/cnf.rs` 的辅助变量不在 `search/trail.rs` 上；在 `Search::theory_with_classes`（`ptc/src/lib.rs:1615-1781`）中，只有等式并查集 `theory_state::Classes` 支持回跳撤销，而错误行、效应行、`trait_truths` 同余、`kinds` 扫描与 `integer::solve` 差分约束环检测在**每一次理论检查调用时都从零全量重跑**；
3. **零跨查询子句保留、零 Elaboration 挂起**：`learning::Clauses`（上限 128 条子句、`8,192` 文字）随单次 `prove_metered` 栈帧销毁即丢弃；`type_resolution` 在调用 PTC 前必须预先同步算完所有语法可见的 `Formula::Trait` 真值，无法在搜索中途挂起回交前端；
4. **存在量词 `Type` 投影搜索一旦遇到任何 `Atom::Trait` 或局部绑定器即刻失效**：`Context::search_type_input_projection`（`ptc/src/type_inputs.rs:49-185`）并非一般存在模型解提取器，它只导出在所有模型下被二次证明唯一蕴含（`X == e`）的赋值；更关键的是，在 `model_search.rs:18-23` 的 `Search::witness` 开头写有硬拦截 `if matches!(atom, Atom::Trait(_)) { return None; }`——**只要约束问题里出现哪怕一个 `Trait` 原子，模型见证构造立即放弃并返回 `None`（`Unknown(UnvalidatedModel)`）**；含局部绑定变量 `Term::Bound` 的函数类型亦在 `ptc/src/lib.rs:2059` 被拒绝重建，且 `elaboration` 本身对 `search_type_input_projection` 的直接调用数为 `0`。

### 4.3 `materialization` 扩张动因与 `IIR` 零独立函数体 IR 现状

`compiler/materialization/src` 增长至 `9,328` 行（含 `1,601` 行内联测试），核心新增是 `source_queries.rs`（`SourceInvocationQueries` 为源码级编译期 VM 提供按需惰性方法与关联值解析，替代旧版全包 `impl` 预物化）、`query_budget.rs` 与 `publication.rs`。然而在 `compiler/iir`（`11,623` 行，其中 `staging.rs` 占 `5,577` 行）一侧，对照 `AGENTS.md` 与 `docs/compiler/` 对独立高级实例 IR 的定义，**`iir` 至今定义了 0 个独立的指令或表达式节点类型**：`iir::FunctionInstance`（`iir/src/lib.rs:82-87`）依然原封不动地直接包裹前端 `nir::program::Function`（其函数体仍是含 **104 个变体**的 `nir::program::ExprKind`），`NominalDefinition` 与 `InterfaceContract` 同样直接包裹 `nir` 结构。


---

## 5. 前端 `elaboration` 状态机、按需查询引擎（Query / Middle）与 CMTT 元编程全栈评估

Flurry 编译前端与元编程体系的设计核心（见 `docs/comptime/overview.md`、`docs/comptime/attribute.md`、`docs/functions/templates.md`、`docs/functions/calls-and-returns.md` 及 `AGENTS.md` 第 5 节）要求：**以声明级细粒度按需查询（Query）驱动局部类型推断区域与编译期求值交织，单一语义规则贯穿普通调用、类型应用与分期代码，支持完整的 CMTT 上下文模态分期代码（`'expr` / `'pat` / `'arm` / `Splice`）、函数模板、自动派生、通用定义构造器、编译期反射、基于属性的函数调用约定（`^attrs.abi(.c)`，不设 `extern` 关键字）以及构造宏与模板宏**。本节对这整条前端与元编程链路在 `a00e221f` 下的真实代码水位做逐项解剖。

### 5.1 十万八千行 `elaboration` 的单大表事务、七套平行求值器与十一条跨阶段转换管道

在 `cd892033..a00e221f` 的 202 笔提交中，共有 **82 笔提交**直接修改了 `compiler/elaboration`（`704af8b4` 截面达 `109,085` 行，经当晚 `a00e221f` 退役名义重复子句路由净减 `-774` 行后为 **`108,311` 行**，横跨 117 个 `.rs` 文件）。其中体积最庞大的单体文件包括 `program/open_functions.rs`（`9,042` 行）、`program.rs`（`8,669` 行）、`program/constants.rs`（`4,276` 行）、`program/required.rs`（`3,306` 行）、`program/interfaces.rs`（`3,195` 行）、`program/normal.rs`（`3,051` 行）与 `program/cmtt/generators.rs`（`2,823` 行）。

核查这 82 笔提交的实际落点与 `development/elaboration-state-and-publication.md` 的状态标记，可以精确划定前端当前的已完成事实与未动摇的旧骨架：

1. **已落地的局部依赖分析与声明子句规划合并**：
   - 新增词法依赖图与 `SourceProtocolIndex`（`program/lexical_inputs/dependencies.rs` `1,183` 行、`source_index.rs` `273` 行，提交 `38b7dd88`、`15645a0e`、`1d299a6b`、`25ff5b87`），修正了此前在筛选前先构造全包绑定器的膨胀扫描；
   - 新增统一声明输入规划器 `program/declaration_inputs.rs`（约 `1,160` 行，提交 `5998ba7b`、`704af8b4`、`a00e221f`），使普通可调用体子句包、名义类型实例与成员实例共享同一套参数路由、来源求值顺序、默认实参环境及形成性检查；
   - 在签名能力就绪判定中补入了前提推进后的重试循环（`ready_signature_capabilities_with_clauses`，提交 `e0171ba1`）。

2. **单体可变 `Checker` 手工回滚状态机未变，`Region` / `CandidateTrial` 事务隔离仍未实现**：
   - 正如仓库内 `development/elaboration-state-and-publication.md:3, 25-43` 明文标注，`Region`、`Task`、`ObservationKey`、`CandidateTrial`、`RequestRecord` 与 `DefinitionTransaction` 等分域隔离结构目前**全部停留在设计文档阶段，尚未接入生产代码**；
   - 生产入口 `Checker`（`elaboration/src/program.rs`）依然以一个巨型可变结构体同时持有 `owner`、`locals`、`captures`、`returns`、上下文环境与未决义务表，靠手工克隆和恢复多张可变哈希表来模拟候选分支试探；且调用期依赖编译期产物的子句参数域挂起（如被标记忽略的 `pending_clause_domains_can_wait_for_a_type_producer`）与调用期类型依赖函数签名仍未实现。

3. **全工作区依然并存七套互不统属的求值/归约引擎**：
   - 第一套：`comptime_interpretor/src/lib.rs` 及其子模块的 **AST/NIR 树遍历解释器**（承担全部含清理计划、含代数效应、嵌套分期输入、契约条件及运行时参考执行）；
   - 第二套：`comptime_interpretor/src/bytecode.rs` 及其 `bytecode_*.rs` 模块的**操作数栈字节码虚拟机**（仅覆盖 `comptime_only` 且无清理、无效应的子集）；
   - 第三套：`comptime_compiler/src/normal_types.rs`（`616` 行）等字节码编译期专用的**类型与字面量静态折叠器**；
   - 第四套：`nir/src/type_computations.rs`（`evaluate_type_expr`）与 `nir/src/program.rs:742-855` 针对 **`NormalFormArgument` 及标量常量的独立求值器**；
   - 第五套：`elaboration/src/program/normal.rs`（`3,051` 行）、`known_scalars.rs`（`192` 行）、`known_patterns.rs`（`873` 行）与 `observation.rs`（`110` 行）组成的**前端静态 NF / 标量 / 模式观察求值器**；
   - 第六套：`ptc/src/boolean/evaluation.rs`（`410` 行）的**命题布尔与线性整数求值器**；
   - 第七套：`program_verification/src/flow.rs` 与 `verification_core` 内部的**符号控制流与谓词求值器**。

4. **跨阶段值冻结、恢复与准入依然分裂在十一条独立管道中**：
   - 在编译期 `Value`、类型层 `nir::Term`、表达式层 `nir::Expr` 与包元数据之间，当前代码库并行维护着 **11 套独立编码/解码/恢复/准入实现**：① `elaboration/src/program/normal/values.rs`（作用域 NF 值转 `Term`）；② `comptime_interpretor/src/normal_terms.rs`（`1,013` 行，`into_scoped_term` 导出）；③ `comptime_interpretor/src/normal_values/`（`685` 行，`Term` 反向解码为模式匹配 `Value`）；④ `comptime_interpretor/src/scoped_restore.rs`（`677` 行，跨望远镜作用域的 `Value -> Value` 类型实例化恢复）；⑤ `elaboration/src/program/required/restore.rs`（`191` 行，必需调用结果包恢复）；⑥ `elaboration/src/program/constants.rs`（`4,276` 行，局部常量与分期调用输入冻结为 `nir::Expr`）；⑦ `elaboration/src/program/open_functions.rs`（`freeze_open_call_input` 开放调用残余冻结）；⑧ `materialization/src/staged.rs`（`IIR` 分期阶段将 `Value` 冻结为 `nir::Expr`）；⑨ `nir/src/comptime_values.rs` + `value_admission.rs`（`Term` 级集合与名义值域准入）；⑩ `comptime_interpretor/src/admission.rs` + `value_types.rs`（VM 接收世界与被动类型视图准入）；⑪ `luna/src/build_context/metadata/wire.rs`（`669` 行，十六进制二进制线格式 `Term` 编解码）。

### 5.2 单查询 `middle::Db`（仅 `hir_package`）与零持久化增量编译现状

退役 `middle::ty`（提交 `8b5866c0`）并收紧会话所有者生命周期（提交 `cd892033`）后，按需查询子系统的真实版图反而更加一目了然：
- 打开 `compiler/middle/src/queries.rs:40-126`（整个 `middle/src` 共 4 个文件 `357` 行），`Providers`、`QueryCaches` 与 `LunaDatabase` 中注册的生产查询**依然只有唯一一个 `hir_package`**；
- 打开 `compiler/query/src/lib.rs:29-30`（共 `822` 行），源码注释如实写明：`"Persistent fingerprints, unchanged-result reuse and cross-session storage are not implemented; the driver still creates a database per compilation."`
- 除 `luna serve packages-v1` 驻留模式在 `luna/src/compilation_cache.rs`（`147` 行）维护了一个默认容量 8 条的**整包前端粗粒度内存缓存**外，从名称解析、签名检查、类型推断、编译期函数执行、PTC 证明、单态化物化到程序验证与 LLVM 降码，全链路均无细粒度声明级 Query 图，亦无任何跨进程磁盘增量缓存。

### 5.3 CMTT 分期代码、函数模板、自动派生、定义构造器、反射、ABI 属性与宏系统逐项取证

1. **CMTT 分期代码（`12,869` 行）：开放上下文 `Type` 静态身份封锁与库层 `Splice` 缺席**：
   - `elaboration/src/program/cmtt/`（19 个文件）支持 `'expr`、`'pat`、`'arm` 引用与 `quote fn` 生成器；但在 `cmtt/generators/type_inputs.rs:49-51` 中，`generator_required_type` 依然强制要求生成器内每一个上下文 `Type` 计算都必须在定义检查期拥有静态可观察身份，否则直接报错 `"contextual Type computation requires a result identity known during definition checking"`；
   - 跨阶段值拼接协议 `Splice` 虽然在编译器侧写好了校验与调用合成逻辑（`elaboration/src/splice.rs` `91` 行、`program/splicing.rs` `92` 行、`luna/src/protocols/splice.rs` `90` 行），但**在整个 `library/` 全部 53 个 `.fl` 文件与 `library/language-items.conf` 中，`Splice` 的出现次数为 `0`**（`splice_protocol` 默认恒为 `None`），用户与内置包在不手动额外传入私有协议文件的情况下根本无法使用通用值 `Splice`。

2. **函数模板（`function_templates`）与自动派生（`derivation`）遍布硬编码 `"not implemented"` 拦截**：
   - 在 `elaboration/src/program/function_templates.rs` 中：零个或多个 `'lambda` 体输入在第 `76-80` 行报 `"function template expansion with zero or multiple body inputs is not yet implemented"`；非位置上下文表达式接口在第 `84-94` 行被拒；一般延迟形参兼容性在第 `32-38` 行报 `"deferred function template parameter compatibility is not implemented"`；`70214cdd` 新增的 `local_definitions.rs:130-200` 虽支持克隆局部 `fn`/`const`/`typealias`/`newtype`，但拒绝局部 `struct`/`enum`/`trait`/`impl`/`derive`/嵌套模板，且克隆出的局部辅助函数仍全量继承外围整个望远镜参数表（导致带局部 helper 的真实用例仍在基线失败列表中，`architecture-audit.md:34` `R11`）；
   - 在 `elaboration/src/program/derivation.rs` 中：尽管底层 `derivation::Registry` 写了默认策略注册表，但源码 `derive` 入口在第 **`121-123` 行直接报错 `"derivation expansion requires default strategy selection, which is not implemented"`**！此外，策略 `where` 子句参数（`39-44` 行）、非块状策略体（`48-50` 行）、策略体一般语句执行（`88-90` 行）、块内局部 `derive`（`113-120` 行）、计算型策略表达式（`129-131` 行）以及泛型环境中的策略输入（`141-150` 行）共 **7 处分支全部直接返回 `unsupported(...)` 拒绝**。

3. **源码定义构造器（Builders）仅限单态三种名义类型，泛型与函数/Trait/Impl 构造器为 `0%`**：
   - `library/meta/definitions/`（4 个文件共 `423` 行：`structs.fl` `122` 行、`enums.fl` `234` 行、`newtypes.fl` `33` 行、`fields.fl` `34` 行）在 `11-01` 新增了 `NewtypeBuilder` 并在 `enums.fl` 补了 `Object` 具名载荷辅助函数；
   - 然而 `StructBuilder`、`EnumBuilder` 与 `NewtypeBuilder` **全部只接受闭合无泛型的单态字段类型列表**；带泛型参数或 `where` 约束的类型构造器、`FunctionBuilder`、`TraitBuilder`、`ImplBuilder` 在 `library/` 与 `compiler/` 中均为 **`0%` 实现**。

4. **编译期反射（`121` 行）、`^attrs.abi(.c)` 调用约定属性（`0%` 降码）与编译期宏（`0%` 实现）**：
   - **反射**：`library/meta/reflection/structure.fl`（从 `10-31` 的 `46` 行扩至 `121` 行，含 `impl Type` 的 16 个纯编译期方法）覆盖了单态结构体字段、`newtype` 底层表示以及枚举变体路径/载荷/符号编码/位域编码查询，但**内存布局反射（`size_of`、`align_of`、`offset_of`）以及函数签名、泛型子句、Trait、Impl、属性反射全部为 `0%`**；
   - **`^attrs.abi(.c)` 属性**：`library/attrs/calling_convention/constructors.fl:8-11` 仅在编译期构造 `{abi: name}` `Object`，供 `luna dump attributes` / `merged-attributes` 只读查看；一旦进入正常编译（`inspect_only == false`），**`elaboration/src/program/attributes.rs:78-88` 对除 `"comptime_phase"` 以外的一切属性键直接报错 `"elaboration is not implemented for definition attribute or modifier \`abi\`"`**，后端 `luna/src/host/llvm/` 对 C/外部调用约定的降码支持为 **`0%`**（工作区未提交的 `docs/comptime/attribute.md` 与 `docs/functions/calls-and-returns.md` 修改亦如实记录了这一未实现状态）；
   - **构造宏与模板宏**：除词法器 `lex/src/token.rs:96, 169` 预留了 `Define`、`At`（`@`）与 `MacroContent`（`'{ ... }`）三个词法记号外，语法分析器（`parse/src/statements.rs:474-487` 甚至将 `@` 当作包路径前缀而非 `docs/grammar/syntax:601-619` 的宏语法）、HIR、`elaboration` 与 `library/` 中的宏展开实现为 **`0%`**；
   - **CLI 与工程构建能力**：`luna` 单二进制虽已具备子命令 CLI（`check`/`build`/`test`/`dump`/`comptime`/`interpret`/`analyze`/`packages`/`serve`），但工程清单文件解析、外部依赖版本求解、`build` 字段级缓存失效接线、多产物交付清单以及 `build.tasks` 构建管线回调均未实现（`build-and-artifact-delivery.md:10-23`）。


---

## 6. 六大内置包（`library/` 53 文件 `4,969` 行）、集中绑定纪律与运行时资源边界盘点

`AGENTS.md` 第 3 节与第 5 节明确规定：**内置包与编译器共同构成主线交付；严禁在使用处直接写 `.symbol'builtin`，必须先在六个内置包内部的集中绑定层建立具名绑定后复用；同时存在于 `runtime` 与 `comptime` 的类型需要同名方法时，分别通过 `runtime trait` 与 `pure comptime trait` 实现且不添加 `comptime_` 前缀；`str` 位于 `builtin`，`String` 位于 `std`；`math` 归入 `builtin` 并通过 `builtin.prelude` 导出**。本节对 `704af8b4` / `a00e221f` 下全部 53 个 `.fl` 库文件做地毯式核验。

### 6.1 六大内置包全量 53 个 `.fl` 文件逐包逐文件清单（`4,969` 行）

对比 `10-31` 晚报的 40 个文件（`4,271` 行）与 `11-02` 晚报的 52 个文件（`4,918` 行），当前 `library/` 共 **53 个 `.fl` 文件、`4,969` 行源码**（本区间 `cd892033..a00e221f` 新增 `library/meta/types/equality.fl` 1 个文件并扩充了 `meta/data/optional.fl` 与 `meta/data/errors.fl`）。全量逐文件盘点如下：

1. **`builtin` 包（18 个文件，共 `1,984` 行，占全库 `39.93%`）**：
   - 入口与集中绑定（3 文件，`120` 行）：`lib.fl`（`46` 行，含 `prelude` 导出）、`primitives.fl`（`30` 行，26 个原始标量与内置类型 `typealias`）、`bindings.fl`（`44` 行，字节长度/下标与整数机器表示绑定及运行时包装）；
   - 核心协议与迭代器（7 文件，`1,058` 行）：`protocols/iterator.fl`（`627` 行，基于内联代数效应 `#emit_item` 的 `Iterator` 协议及 `chain`/`map`/`filter`/`fold`/`take_while`/`flat_map` 等适配器）、`protocols/traits.fl`（`189` 行，运行时 `Eq`/`Ord`/`Hash` 等核心 Trait）、`protocols/resources.fl`（`120` 行，`Once` 全称默认实现及清理协议）、`protocols/ops.fl`（`79` 行，算术与位运算 Trait）、`protocols/native_resources.fl`（`23` 行）、`protocols/patterns.fl`（`11` 行，`ListPatternView`）、`protocols/conversion.fl`（`9` 行）；
   - 数值与数学包装（2 文件，`565` 行）：`numeric/math_intrinsics.fl`（`386` 行，44 个 `target.Scalar` 宿主数学内建包装）、`numeric/comparison.fl`（`179` 行）；
   - 文本、元组、可选类型与错误结果（6 文件，`241` 行）：`types/option.fl`（`79` 行，`?T` 运行时 `OptionalOps` 方法，注意文件名为历史遗留但内部无 `Option` 枚举）、`types/result.fl`（`66` 行，`!E T` 运行时 `ErrorResultOps` 方法，内部无 `Result` 枚举）、`types/hashing.fl`（`41` 行，`?T` 与 `!E T` 的运行时 `Hash` 实现）、`types/equality.fl`（`26` 行，`?T` 与 `!E T` 的运行时 `Eq` 实现）、`text_impl/bytes.fl`（`23` 行，`str` 与 `Symbol` 字节访问）、`types/tuple.fl`（`6` 行，`Tuple` 集中常量绑定）。

2. **`meta` 包（24 个文件，共 `2,872` 行，占全库 `57.80%`）**：
   - 入口与集中绑定（4 文件，`254` 行）：`lib.fl`（`41` 行，含 `List` 集中绑定与 `prelude`）、`bindings.fl`（`196` 行，全部 34 个编译期操作常量均已补齐显式 `comptime fn(...)` 类型签名）、`numeric/bindings.fl`（`10` 行，编译期整数转换与截断除余绑定）、`text_impl/bindings.fl`（`7` 行，编译期文本/符号字节读取绑定）；
   - 编译期容器、可选/错误值与哈希/排序协议（11 文件，`1,429` 行）：`data/list.fl`（`537` 行，`List<T>` 方法与高阶组合子）、`data/object.fl`（`213` 行，有序键值表查询、可失败遍历与区间编辑）、`data/hashing.fl`（`196` 行，`pure comptime trait ComptimeHash` 及 `Integer`/标量实现）、`data/optional.fl`（`113` 行，`?T` 的编译期操作、`ComptimeEq`、`ComptimeHash` 及 `3c1523f3` 新增的 `ComptimeOrd`）、`data/errors.fl`（`105` 行，`!E T` 的编译期操作、`ComptimeEq`、`ComptimeHash` 及 `3c1523f3` 新增的 `ComptimeOrd`）、`data/text.fl`（`90` 行，编译期 UTF-8 前缀/后缀/子串查询）、`data/integer.fl`（`82` 行）、`data/list_ordering.fl`（`29` 行，`List<T>` 的 `ComptimeOrd`）、`data/list_hashing.fl`（`24` 行，`List<T>` 的 `ComptimeHash`）、`data/list_equality.fl`（`23` 行，`List<T>` 的 `ComptimeEq`）、`data/patterns.fl`（`20` 行，`ComptimeListPatternView`）；
   - 编译期数值、类型相等、定义构造器与结构反射（9 文件，`1,189` 行）：`numeric/scalar_math.fl`（`386` 行，与 `builtin` 逐行镜像的 44 个编译期数学函数）、`definitions/enums.fl`（`234` 行，单态 `EnumBuilder`）、`numeric/ordering.fl`（`165` 行，`ComptimeOrd` 定义及标量/`Integer`/`str`/`Symbol` 实现，不含浮点数）、`definitions/structs.fl`（`122` 行，单态 `StructBuilder`）、`reflection/structure.fl`（`121` 行，`impl Type` 16 个结构反射方法）、`numeric/equality.fl`（`80` 行，`ComptimeEq` 及标量/`Integer` 实现）、`definitions/fields.fl`（`34` 行）、`definitions/newtypes.fl`（`33` 行，单态 `NewtypeBuilder`）、`types/equality.fl`（**`87a5afc9` 新增 `11` 行**，基于类型相等证明的 `comptime impl ComptimeEq for Type`）。

3. **`build` 包（5 个文件，共 `75` 行）**：`lib.fl`（`6` 行）、`bindings.fl`（`15` 行，`a2389569` 为 `object_get` 补齐了显式依赖函数签名）、`info/target.fl`（`26` 行）、`info/package.fl`（`23` 行）、`info/mode.fl`（`5` 行）。
4. **`attrs` 包（4 个文件，共 `26` 行）**：`lib.fl`（`8` 行）、`bindings.fl`（`3` 行）、`calling_convention/constructors.fl`（`11` 行）、`staging/phase.fl`（`4` 行）。
5. **`std` 包（1 个文件，共 `10` 行）**：`lib.fl`（`10` 行，仅含 5 行注释与 `pub use builtin.*;` / `pub use builtin.prelude.*;` 重导出空壳）。
6. **`verification` 包（1 个文件，共 `2` 行）**：`lib.fl`（`2` 行，按作者决定暂缓高级内容，仅保留包边界）。

### 6.2 全库 84 处 `'builtin` 原始绑定扫描、跨包重复绑定与无类型 `_` 操作核查

对全部 53 个 `.fl` 文件逐行扫描 `'builtin` 语法记号，结果精确如下：

1. **业务算法体内的散落 `.symbol'builtin` 已清零，但绑定层仍分散在 9 个文件且存在 6 组跨文件/跨包重复绑定**：
   - 全库共出现 **84 处** `'builtin`，分布在 9 个绑定/入口文件中（其余 44 个业务 `.fl` 文件出现次数为 `0`），较 `10-31` 晚报时 `attrs` 与 `build` 业务文件直接散写 `.symbol'builtin` 的状态已有明显收敛（`attrs` 与 `build` 已各自抽出 `bindings.fl`）；
   - 然而严格对照 `AGENTS.md` 第 5 节**“已有绑定应复用，不得在各使用处重复绑定”**的要求，这 9 个绑定文件之间依然存在明确的分散与重复：
     - `meta` 包自身将原始 `'builtin` 拆散在 4 个文件（`meta/lib.fl`、`meta/bindings.fl`、`meta/numeric/bindings.fl`、`meta/text_impl/bindings.fl`），`builtin` 包拆散在 3 个文件（`primitives.fl`、`bindings.fl`、`types/tuple.fl`）；
     - `.Object'builtin` 被跨包重复绑定了 **3 次**（`meta/bindings.fl:6`、`attrs/bindings.fl:3`、`build/bindings.fl:10`）；
     - `.object_get'builtin` 被跨包重复绑定了 **2 次**（`meta/bindings.fl:16` 与 `build/bindings.fl:11`）；
     - `.str_byte_length'builtin`、`.str_byte'builtin`、`.symbol_byte_length'builtin`、`.symbol_byte'builtin` 各自在 `builtin/bindings.fl:6-9` 与 `meta/text_impl/bindings.fl:4-7` 中被重复绑定了 **2 次**；
     - `.integer_representation'builtin` 在 `builtin/bindings.fl:10-11` 与 `meta/numeric/bindings.fl:4-5` 中合计绑定了 **4 次**；
     - `.comptime_integer_convert'builtin` 在 `meta/bindings.fl:10-11` 与 `meta/numeric/bindings.fl:8` 中绑定了 **3 次**。

2. **无类型签名原始绑定已从 32 处大幅压缩至库层 2 处（编译器侧保留 6 个直降豁免出口）**：
   - 在 `10-31` 晚报时，`meta` 与 `builtin` 中曾有逾 30 个底层操作常量省略了类型注解；经过本区间密集补签，`meta/bindings.fl` 全部 34 个操作与 `build/bindings.fl` 均已写明完整的 Flurry 函数类型签名；
   - 当前全库 53 个 `.fl` 文件中，**仅剩 `library/builtin/bindings.fl:6-7` 的 `pub const str_byte_length = .str_byte_length'builtin;` 与 `pub const str_byte = .str_byte'builtin;` 共 2 处仍无显式类型签名**——之所以不敢给这两个运行时绑定写上 `fn(str, ...)` 类型并经由普通泛型包装函数转发，直接原因正是下一小节所述的运行时 `str` 内存来源检查阻塞！
   - 与此对应，在编译器 `compiler/elaboration/src/program/builtin_bindings.rs:222-236`（共识别 40 个底层操作名）中，`resolve_compiler_operation` 依然对 `"str_byte_length"`、`"str_byte"`、`"symbol_byte_length"`、`"symbol_byte"`、`"integer_representation"`、`"comptime_integer_convert"` **共 6 个操作符号保留了 `H::TyPlaceholder` 无类型直降豁免通道**（另 `build_context.rs:76-80` 仍保留对 `.build_mode'builtin` 的占位符兼容分支）。

### 6.3 双阶段 Trait 对齐进展、运行时 `str` 资源来源硬报错、`math` 双份镜像与 `std` 空壳

1. **双阶段同名方法（消除 `comptime_` 方法名前缀）与残留尾巴**：
   - 提交 `e5d204b8` 已从库源码中彻底清除了旧版 `Hash::comptime_hash` 与 `comptime_eq` 方法名前缀，确立了运行时 `Eq` / `Ord` / `Hash`（位于 `builtin`）与编译期 `ComptimeEq` / `ComptimeOrd` / `ComptimeHash`（位于 `meta`）共享同名方法 `eq`、`ne`、`cmp`、`lt`、`le`、`gt`、`ge`、`hash` 的格局；
   - 但仍有三处未收口细节：① `ComptimeEq`、`ComptimeOrd`、`ComptimeHash` 三个基础协议目前定义在 `meta` 而非 `builtin`；② `Type` 虽然在 `87a5afc9` 获得了 `ComptimeEq` 实现（`meta/types/equality.fl`），但**仍缺失 `ComptimeHash` 实现**，无法作为依赖哈希键协议的通用集合键；③ 编译器 `elaboration/src/key_protocols.rs:34-39, 162-170` 内部依然保留着优先查找历史遗留名字 `"comptime_eq"` 与 `"comptime_hash"` 的旧回退分支。

2. **运行时 `str` 方法在完整资源检查下依然 100% 触发硬错误退出**：
   - 尽管 `program_verification/src/memory/text_regions.rs` 实现了可供 `luna analyze text-regions` 单独查看的 `TextRegionSummary`，但生产资源验证主干 `compiler/program_verification/src/memory.rs:621-623`（`callable_fields`）与第 `717-719` 行（`pointer_input_layout`）至今对 `str` 硬编码返回错误：
     `"string-view memory provenance is not implemented; str requires its backing character storage to remain valid"`；
   - 结果是：在挂载真实六包 sysroot 并开启标准资源检查的生产模式下，调用 `"é🦀".byte_length()` 等运行时 `str` 方法依然以退出码 `1` 失败（见 `architecture-audit.md:36` `R13` 与 `libraries-and-delivery.md:224, 239-240`）。

3. **`math` 44 个函数 `386 + 386` 行双包逐行镜像重复与 `std` 10 行空壳未变**：
   - `library/builtin/numeric/math_intrinsics.fl`（`386` 行）与 `library/meta/numeric/scalar_math.fl`（`386` 行）依然一字不差地按 `pub pure fn` 与 `pub pure comptime fn` 镜像重复声明全部 44 个数学内建及泛型包装（并在 `library/language-items.conf:22-113` 分别绑定 44 条 `host-intrinsic.*` 与 44 条 `comptime-intrinsic.*`）；
   - `library/std/lib.fl` 依然维持 `10` 行重导出空壳，`AGENTS.md` 规定的 `std.String`、`mem` 内存模块、动态容器、格式化与系统 I/O 在 `std` 中仍为 **`0%` 实现**。


---

## 7. 202 笔提交全量取证台账、未提交工作区核查、合规矩阵与全周期总结

本章首先按时间拓扑正序完整梳理从上期晚报基线 `cd892033`（`2026-11-02 22:02`）至今晚 `a00e221f`（`2026-11-11 20:57`）的全部 **202 笔已提交变更**（分上下两卷逐笔标明 commit 哈希、作用子系统、真实交付事实及残余边界），随后在 `7.2` 节单独核查工作区当前的未提交修改与复现夹具，在 `7.3` 节列出对照 `docs/` 与 `AGENTS.md` 的 13 条契约合规矩阵（`S01`–`S13`），最后在 `7.4` 节对横跨两周的五期评估序列给出纯客观定性结论。

### 7.1 `cd892033..a00e221f` 全量 202 笔提交分卷取证台账（上卷：第 001–103 笔，`11-02` 至 `11-04`）

1. **第一簇（第 001–004 笔，`2026-11-02` 深夜收尾）：子句域筛选、PTC 不透明域载荷、可选/错误值排序与模板局部定义克隆**
   - `001` `38b7dd88` (`elaboration`)：在构造全包绑定器之前先行按依赖范围筛选参数域输入，消除无关声明扫描；
   - `002` `1a9771b0` (`ptc`)：新增 `model_domain.rs`，允许 PTC 有限模型重放接纳携带不透明 `NormalForm` `Type` 标签的冻结载荷（`OptionalValue`、`ErrorValue`、`NominalValue`、`Object`），不因此授予不透明头单射性；
   - `003` `3c1523f3` (`meta`)：在 `meta/data/optional.fl` 与 `meta/data/errors.fl` 中为 `?T` 与 `!E T` 补齐组合式 `ComptimeOrd` 实现；
   - `004` `70214cdd` (`elaboration`)：新增 `function_templates/local_definitions.rs`（`287` 行），在函数模板展开时克隆局部 `fn`/`const`/`typealias`/`newtype` 定义，但仍拒绝局部 `struct`/`enum`/`trait`/`impl` 且克隆出的辅助函数仍全量继承外围望远镜参数表。

2. **第二簇（第 005–028 笔，`2026-11-03` 至 `2026-11-04` 上午）：`development/` 历史流水账清退、架构审计重整与四大遗留 Crate / `middle::ty` 退役**
   - `005`–`026`（`873af90f`、`517dc043`、`1dc25be5`、`7178e238`、`f91e3934`、`2f02c158`、`8e1d4f22`、`7ac72f6a`、`4b2955c9`、`a7e8eb09`、`7787ae41`、`7f8236e3`、`63ac0884`、`7ddc13d5`、`6590fef7`、`313ea47c`、`27754806`、`feeda203`、`05b7e45e`、`bdcdbfc6`、`9e86aa16`、`20af1c41`，共 22 笔 `docs(dev)`）：全面清退按轮追加的数万行旧开发日志，固化 `architecture-audit.md`（R01–R20 缺陷账本）、`architecture.md`、`elaboration-state-and-publication.md`、`type-references-and-environments.md`、`world-storage-and-lifetimes.md`、`comptime-value-admission.md`、`libraries-and-delivery.md` 等现状与边界档案（正式语言规范 `docs/` 保持未改）；
   - `027` `c5f4481d` (`compiler`)：**正式删除 `compiler/typeck`、`compiler/mir`、`compiler/mir_build`、`compiler/codegen` 四个长期停用遗留 crate（11 个文件、`-3,089` 行）**及根 `Cargo.toml` 注释块，活动 workspace 成员定格为 26 个；
   - `028` `8b5866c0` (`middle`)：**整体删除无生产消费者的 `compiler/middle/src/ty/`（4 个文件 `759` 行）**、`Db::ty_ctxt`、`adt_def`/`def_ty_exists` 旧查询及 `interface`/`intrinsic` 中的关联包装，`middle/src` 精简至 `357` 行，全仓生产查询仍仅 `hir_package` 一项。

3. **第三簇（第 029–065 笔，`2026-11-04` 中午至下午）：词法输入依赖图、子句与 NF 实参观察无重写化、源码 VM 取代记忆化 `IIR` 分期**
   - `029`–`040`（`15645a0e`、`0d6ba379`、`1d299a6b`、`10f3562e`、`962a03b4`、`bcd5127e`、`c851ac9a`、`b279cf4a`、`828c1fa7`、`972b1948`、`f757da8f`、`5600092d`）：分离调用残余与冻结值（`10f3562e`），共享编译期值域准入（`bcd5127e`），将子句静态检查与运行求值顺序解耦（`828c1fa7`），保留模式与递归观察的精确失败原因（不再折叠为裸 `None`）；
   - `041`–`059`（`c1acf7fb`、`2b903d1e`、`a401f1ac`、`db9aa8da`、`3478e891`、`d93fcd33`、`745e7e6f`、`229aac87`、`43583801`、`c940a789`、`25ff5b87`、`fed1232b`、`9e914108`、`0112ba36`、`9d74ec0d`、`43a24f61`、`1628be9d`、`b8e51f11`、`52817aa0`）：在 `elaboration` 中共享上下文 NF 输入规划与集合准备，每个 HIR 视图复用词法协议拓扑（`25ff5b87`），实现不提前改写 AST/Term 的原地类型依赖与作用域调用输入观察（`0112ba36`、`9d74ec0d`、`b8e51f11`），并对开放函数输入观察施加预算边界；
   - `060`–`065`（`89586c46`、`1682462e`、`125bf887`、`10d007dd`、`80a6581a`、`87a5afc9`）：**删除 `luna/src/memoization/staging.rs`（`80a6581a`）并让显式调用直接在源码世界 VM 中运行（`10d007dd`）**，但 `memoization::Invocation` 在前端生产路径中仍无调用者；`87a5afc9` 在 `library/meta/types/equality.fl` 新增 `comptime impl ComptimeEq for Type`（`Type` 的 `ComptimeHash` 仍缺席）。

4. **第四簇（第 066–103 笔，`2026-11-04` 傍晚至深夜）：NF 与名义布局查询预算化、阶段遍历计量与构造器前提有界展开**
   - `066`–`075`（`6b768362`、`a5f5e543`、`bdb1a350`、`6a6f2747`、`9b65039a`、`901f3b91`、`d0c0d0a5`、`00b61872`、`1ef6f5d6`、`e8b6d7bc`）：键协议复用源码 `CodeSession`（`6b768362`，但 `elaboration` 主干仍未接入），统一 NF 准入查询并退役无预算旧适配器（`bdb1a350`、`6a6f2747`、`1ef6f5d6`），在 `IIR` 校验中保留准入预算失败原因（`00b61872`）；
   - `076`–`088`（`3073c881`、`64aab766`、`147b2393`、`639424ee`、`ff4a77dc`、`fef2c07f`、`37612c1c`、`d680a233`、`797b4006`、`d324b704`、`ec29e52b`、`ff7194b2`、`39a60858`）：对源码存储字段替换、清理载荷展开、所有权视图名义字段展开、`materialization` 名义/新类型实例化、声明表达式特化及 `IIR` 缓存前查找全面施加有界燃料计量，并在控制流分析中接纳值索引枚举载荷（`64aab766`）；
   - `089`–`103`（`baa71adb`、`9038fb04`、`5814cfc2`、`6e264e14`、`0694a36b`、`ed6086b3`、`820a6d26`、`2327d1e0`、`6357b484`、`34470d12`、`51bbc523`、`d2633ab0`、`39f551f9`、`26c6f0e8`、`09a8b7a5`）：在 `nir` 按包建立 Trait 阶段证据索引（`ed6086b3`），共享阶段检查燃料并在节点入队前先行扣费（`34470d12`），将不透明声明元数据校验迁入 `normal_forms/validation.rs`（`d2633ab0`，仍保留 `Role::{Tuple, TypeList}` 硬编码），并对构造器 Trait 前提展开施加预算上限（`09a8b7a5`）。


### 7.1（续）`cd892033..a00e221f` 全量 202 笔提交分卷取证台账（下卷：第 104–202 笔，`11-05` 至 `11-11`）

5. **第五簇（第 104–136 笔，`2026-11-05` 上午至傍晚）：`type_resolution` 失败原因保真、分期方法契约与接收世界名义值校验**
   - `104`–`121`（`a097b9aa`、`10c06f26`、`727522d7`、`c097d64e`、`b2d402ae`、`cf3603e0`、`27291ccc`、`ca7bbc7d`、`36276705`、`8c6e9510`、`11ac73fa`、`1cf5705c`、`75926c2e`、`ad0825ff`、`7fe8f051`、`b291e83c`、`7441aa97`、`c6a4d2cf`）：全面改造 `type_resolution` 的 Trait 适用性、`given` 前提、条件 Trait 形成、投影及重放通道，严格区分 `Budget`（预算耗尽）、`Unresolved`（未决依赖）与 `Invalid`（类型冲突）三类失败原因，不再将预算截断或未决依赖吞没为普通不匹配；跨分叉共享已准备声明世界（`cf3603e0`）；
   - `122`–`136`（`0524c719`、`5b24b9fa`、`95830089`、`3242c5e9`、`d873c5e3`、`74ac4972`、`2076ee43`、`144c12ec`、`dc9536e9`、`02bb91e0`、`dca774b0`、`2ee8bf72`、`b8159e0c`、`fd8e02e2`、`c4b56b2f`）：发布代码实例前先观察签名（`0524c719`），跨分期边界保留公开方法契约（`5b24b9fa`），在接收世界中校验名义值、名义 `Object` 条目及闭包捕获的合法性（`dc9536e9`、`dca774b0`），并在调用作用域中准入私有编译期参数（`b8159e0c`）。

6. **第六簇（第 137–152 笔，`2026-11-05` 夜间）：显式堆栈执行会话 `invocation::Session`、定义安装事务抽取与按需源码分派**
   - `137`–`143`（`a9554cea`、`dea6e098`、`b609f9e9`、`8eb1f4d3`、`a423c2f9`、`28b93c83`、`b7a2aeb1`）：抽取可恢复输入收集器 `input_collection.rs`（`dea6e098`），建立显式堆栈执行会话 `comptime_interpretor/src/invocation/session.rs`（`a423c2f9`），将 `generated_{structs,enums,newtypes}` 的重复安装逻辑合并进 `definition_installation.rs`（`28b93c83`），并对预留源码声明身份建立索引（`b7a2aeb1`）；
   - `144`–`152`（`fa67282a`、`f0984ee5`、`08256492`、`fd29e431`、`11f91643`、`05c17406`、`4f2a13ae`、`6d267e8f`、`7f2b5dac`）：在 `associated_execution.rs` 中将关联项请求与激活解耦（`fa67282a`），隔离类型观察与程序执行副作用（`f0984ee5`），宿主回调前预留执行配额（`05c17406`），栈展开时恢复原生递归深度（`6d267e8f`），并在 `materialization/src/source_queries.rs` 实现按需源码分派解析（`7f2b5dac`）。

7. **第七簇（第 153–179 笔，`2026-11-10` 白天）：方法身份与可执行契约解耦、源码快照声明目录共享与调用燃料全链路传递**
   - `153`–`165`（`1155bbce`、`400fa739`、`5ce879f3`、`a50d4aa8`、`db0111db`、`e8dad226`、`a0b981b3`、`1967721d`、`0a051038`、`b56914a8`、`5c216e13`、`665d031c`、`80c3e56c`）：解耦方法身份与可执行契约（`1155bbce`），随 `DeclarationSnapshot` 共享声明目录并接入资源 `ProtocolContext` 与 `materialization` 运行时构建（`a0b981b3`、`0a051038`、`b56914a8`），分离源码 `CodeSession` 与调用权限并共享阶段声明目录（`665d031c`、`80c3e56c`）；
   - `166`–`179`（`7f432bb3`、`c3f5ac1d`、`8057ccbd`、`0f04b36a`、`4d9c3aef`、`af5c41ee`、`2eac49a8`、`bde90e4f`、`6bf6d3b4`、`e0171ba1`、`d2c4cf2c`、`0030a742`、`adfdad94`）：将阶段准备与关联项准备计入调用/构造燃料（`7f432bb3`、`adfdad94`），解耦 `quote` 声明与可执行体（`8057ccbd`），命令行默认实参调用改用外部独立 `ExprKind::Call`（`4d9c3aef`），并在前提推进后重试签名能力查询（`e0171ba1`）。

8. **第八簇（第 180–202 笔，`2026-11-10` 傍晚至 `2026-11-11` 当晚）：被动类型视图计量、`AssociatedHostRequest` 暴露、PTC 名义值索引相异性与统一声明/名义输入规划**
   - `180`–`191`（`1c087e6a`、`34f062bf`、`7833a59c`、`fb53f568`、`98befa04`、`2a6ec44e`、`c7e07440`、`2c31bbb3`、`1c235992`、`d7480e21`、`c7aa6e8f`、`d32f119c`）：抽出 `value_types.rs` 与 `type_descriptions.rs`（计量被动类型视图 `100,000` 步上限并保留闭合查询失败原因），隔离资源分析递归栈帧（`c7e07440`），仅唤醒依赖变更的参数域（`2c31bbb3`），通过帧票据绑定准备请求（`1c235992`、`d7480e21`），固定元数位运算保持在字节码栈上执行（`c7aa6e8f`）；
   - `192`–`200`（`e3847251`、`87b63ab7`、`4f27e7d3`、`2fd5c194`、`137256a3`、`f7586e63`、`0dda0bc5`、`e81e6210`、`5998ba7b` / `704af8b4`）：`87b63ab7` 暴露 `InvocationSession` 的 `AssociatedHostRequest`（外层仍同步循环驱动，不支持 `MetaId` 挂起）；`5998ba7b` 与 `11-11 20:35` 的 `704af8b4` 统一声明输入规划并与可调用体输入共享；
   - `201` `7f5c054a` (`2026-11-11 20:53`, `ptc`)：在 `ptc/src/value_indices.rs` 扩充名义类型值索引相异性证明，覆盖保留的不可变元组与带标签枚举载荷及其固定标量字段（保持不透明工厂无单射性，浮点数与未决存储维持 `Unknown`）；
   - `202` `a00e221f` (`2026-11-11 20:57`, `elaboration`)：将名义类型与成员实例统一路由至共享声明输入规划器，从 `clause_inputs.rs` 与 `type_defaults.rs` 退役逾 `850` 行重复子句等待与默认绑定代码，并在 `resolve`/`ast_lowering` 保留名义变参声明输入；提交限制节亦如实写明：上下文输入树仍留在共享规划内部，调用依赖的可调用体参数域与签名仍缺前端挂起机制。

---

### 7.2 工作区未提交修改与未跟踪复现用例（Working Tree）静态核查

在严格保护现场、不做任何写入的前提下，对当前工作区未提交的已修改跟踪文件及未跟踪源码夹具核查如下（第 1–6 章主结论均只计已提交代码，此处单独列明未提交工作面）：

1. **文档与库说明更新（3 个文件，无代码语义变动）**：
   - `docs/comptime/attribute.md`（`+4` 行）与 `docs/functions/calls-and-returns.md`（`+1/-1` 行）：增补了 `--emit merged-attributes` 与 `library/attrs/lib.fl` 中 `attrs.abi` 作为普通 `pure comptime fn(Symbol) -> Object` 的现状说明，同时**明文确认 ABI 降码、类型检查与调用检查仍未实现，带 `abi` 属性的函数在生成受检 NIR 前仍被拒绝**；
   - `library/README.md`（`+495/-194` 行）：将历史遗留的 `Option`/`Result` 与双冒号 `::` 描述替换为点路径、原生 `?T`/`!E T`（`OptionalOps`/`ErrorResultOps`）、`builtin.math` 归位、内联效应 `builtin.iterator` 适配器以及不可变运行时域 `meta.List<T>` 的集成说明。
2. **纯格式化差异（1 个文件）**：
   - `compiler/program_verification/src/moves/effects.rs`（`1606-1676` 行，`+31/-13` 行）：纯 `rustfmt` 多行折行与尾逗号调整，零逻辑改动。
3. **正在进行中的局部上下文块区域探索与未跟踪夹具**：
   - 工作区在 `21:07` 前后正处于活跃开发状态，`compiler/elaboration/src/{program.rs, program/constants.rs, program/normal.rs}`、`compiler/nir/src/{preparation.rs, visit.rs}` 存在进行中的局部编辑，并有未跟踪新模块 `compiler/elaboration/src/program/block_regions.rs` 与测试 `compiler/luna/tests/contextual_input_regions.rs`；
   - `development/repros/` 下有 2 个未跟踪迭代器回归夹具：`iterator-nested-take-while-chain.fl`（`32` 行，验证 `a.chain(b).chain(c).take_while(...).chain(tail)` 在前缀停止时不误终止外层 `chain` 尾部）与 `iterator-temporary-receiver.fl`（`40` 行，验证内联效应处理器中直接对临时映射结果调用 `.as(Iterator).iterate()` 的资源检查行为）。


---

### 7.3 正式规范（`docs/`）与 `AGENTS.md` 核心语义契约逐条合规矩阵（`S01`–`S13`）

对照 `AGENTS.md` 第 3、5 节明文列出的不可破坏语义红线及 `docs/` 各分册权威定义，下表将 `2026-11-11` 晚间 `a00e221f` 基线的真实合规水位、已落地证据与残余偏离逐一定格：

| 条款编号 | 权威设计契约（`docs/` 与 `AGENTS.md`） | 晚间合规状态 | 源码级精确核实证据与残余偏离边界 |
|---|---|---|---|
| **`S01`** | Flurry 没有 `Option` 和 `Result`；可选类型 `?T` 与错误结果 `!E T` 遵循语言自身语义与 ABI；双阶段同名方法通过 `runtime trait` 与 `pure comptime trait` 分别提供，不加 `comptime_` 前缀 | **主体已合规（局部残留）** | 库层已清除 `Option`/`Result` 枚举及 `comptime_hash`/`comptime_eq` 方法名前缀，确立了 `Eq`/`ComptimeEq`、`Ord`/`ComptimeOrd`、`Hash`/`ComptimeHash` 双阶段同名方法；残余偏离在于：① `builtin/types/{option,result}.fl` 文件名仍沿用旧称；② 三个编译期基础协议定义在 `meta` 而非 `builtin`；③ `Type` 有 `ComptimeEq`（`87a5afc9`）却无 `ComptimeHash`；④ `elaboration/src/key_protocols.rs:34-39` 仍保留查找旧名 `"comptime_eq"`/`"comptime_hash"` 的回退分支 |
| **`S02`** | 源码、公开接口、驱动选择器与示例统一使用点分隔路径（`.`），不使用双冒号；除 `std` 外其余五包 `prelude` 默认导入且不向提供者自身注入 | **完全合规** | 全部 53 个 `.fl` 库文件、子命令 CLI 选择器、默认 `prelude` 通配解析与声明身份去重均严格遵循点分隔与自身隔离规则 |
| **`S03`** | `str` 位于 `builtin`，`String` 位于 `std`；内存相关模块使用 `mem` 命名；`math` 归入 `builtin` 并通过 `builtin.prelude` 导出 | **半幅合规（`std` 空壳、`str` 资源报错、`math` 双份重复）** | `str` 与 `math` 已位于 `builtin` 并通过 `builtin.prelude` 导出；但 `library/std/lib.fl` 仍为 10 行重导出空壳（`String` 与 `mem` 为 `0%`），运行时 `str` 方法在生产资源检查下于 `program_verification/src/memory.rs:621, 717` 硬报错 `"string-view memory provenance is not implemented"`，且 `builtin/numeric/math_intrinsics.fl` 与 `meta/numeric/scalar_math.fl` 仍维持 `386 + 386` 行双包逐行镜像重复 |
| **`S04`** | 严禁在使用处直接写 `.symbol'builtin`；必须在六个内置包集中绑定层建立具名绑定后复用，不得在各使用处重复绑定 | **业务体合规，绑定层跨包/跨文件重复** | 44 个业务算法 `.fl` 文件中已实现 `0` 处裸 `'builtin`，且 `meta/bindings.fl` 34 个操作均补齐了显式类型；但 84 处 `'builtin` 仍分散在 9 个文件中，存在 `.Object'builtin`（跨 3 包重复）、`.object_get'builtin`（2 次）、文本/符号字节读取（各 2 次）、`.integer_representation'builtin`（4 次）、`.comptime_integer_convert'builtin`（3 次）共 6 组重复绑定；`builtin/bindings.fl:6-7` 仍留有 2 处无类型原始绑定，编译器 `builtin_bindings.rs:222-236` 仍为 6 个符号保留 `TyPlaceholder` 直降豁免 |
| **`S05`** | Normal Form 的头不展开；`Identity<T>` 不因函数体返回 `T` 就与 `T` 相等 | **语法头合规，值域仍为空壳** | 无 `()` 括号的源码子句类型函数生成 `Role::Opaque` 的 `Term::NormalForm`，不会展开为 `T`；但整个编译器与库中没有任何途径构造、冻结或准入任何一个属于用户自定义不透明 NF 类型（如 `Identity<bool>`）的具体值，仅符号刚性变量 `Term::Rigid` 可通过检查 |
| **`S06`** | 不得为 `Tuple`、`meta.List<Type>` 或其他具体库定义设计特异规则；NF 参数按签名接收普通 `comptime` 值 | **深层内置特权持续** | `704af8b4` + `a00e221f` 虽合并了声明与名义子句输入规划，但 `nir/src/normal_forms.rs` 的 `BuiltinCallable::{List, Tuple}` 与 `Role::{Opaque, Tuple, TypeList}` 特权表、`NormalFormArgument`（10 变体微缩 AST）、`elaboration` 中 **16 处 `H::List` 硬编码**、动态局部 NF 具名实参报错（`F<.Es = Es>` 失败）以及捕获闭包/`Code` 无法冻结进 NF 实参的封锁全部原封未动 |
| **`S07`** | `Tuple` 通过集中绑定 `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;` 提供，不获特设解析、绑定或 NF 语义 | **表合里分（三重内部表示）** | `library/builtin/types/tuple.fl:6` 的集中常量绑定符合规范；但编译器内部 `nir/src/types.rs` 依然并存 `Term::NormalForm`（`Role::Tuple`）、`Term::Tuple(Vec<Term>)` 与 `Term::TupleValue(Vec<Term>)` 三套分裂表示，且 PTC 有限应用模型将 `Tuple` 头排除在普通不透明应用之外单独处理 |
| **`S08`** | `comptime` 没有指针；`comptime` 方法的 `self` 使用值引用语义；真正统一的编译期虚拟机（VM） | **值引用已落地，双引擎与内核指针残留未除** | 库层已采用值引用语义；但 `comptime_interpretor/src/lib.rs:167, 2825-2903` 仍完整保留 `Value::Pointer(PointerValue)` 及六种指针求值，且全部 5 个编译期 VM 构造入口仍挂载 `with_budgeted_pointer_copy_permission`；执行层仍是 `31,910` 行非测试树解释器代码（含 `38,112` 行内联测试共 `70,022` 行）与受 `cleanup`/`effect` 门控限制的 `nir::Expr` 字节码器双轨并存，全仓尚存 **89 处** `as *const ... as usize` 裸指针转型（`program_verification` 占 71 处） |
| **`S09`** | Elaboration 与 `comptime` 细粒度交织；由按需 Query 引擎驱动；只冻结稳定残余，不冻结活动推断变量或候选事务 | **粗粒度同步调用 + 单查询 `Db` + 零前端 `CodeSession`** | 冻结边界拦截了活动推断变量；但 `middle/src/queries.rs` 全仓仍**仅有唯一一个 `hir_package` 查询**，无持久化增量；`elaboration` 维持单体可变 `Checker` 手工表回滚、7 套平行求值器与 11 条跨阶段值转换管道；`InvocationSession` 仅处理 `AssociatedHostRequest` 且同步死循环跑完，对 `MetaId` **0% 栈帧挂起**；且 `elaboration` 完全未接入 `CodeSession`，`memoization::Invocation` 在生产前端调用者为 `0` |
| **`S10`** | 运行时依赖类型使用可 intern 的带洞结构（`TypeCore` + `TypeRef`）与引用端代入（`EnvironmentPlan`）；开放泛型支持符号依赖如 `BitVec<n>` | **停滞在零洞闭合破冰点（运行时依赖 `0%`）** | `cd892033..a00e221f` 期间 `TypeCore`/`TypeRef` **0 行改动**：仅 `IIR` 两处元数据槽位做空参数表 `vec![]` 零洞驻留，`elaboration`/`type_resolution`/`ptc` 对 `TypeRef` 使用数为 `0`（全用 44 变体裸 `Term`）；`EnvironmentPlan` 为 `0` 处定义；`lift` 在 `ast_lowering/src/expr.rs:1767` 直接命中 `unreachable!()` 崩溃；开放泛型签名 `BitVec<n>` 在 `program.rs:3939` 直接报错拒绝 |
| **`S11`** | PTC 只处理类型命题（覆盖 19 种规范原子、增量 CDCL + DPLL(T)、跨查询保留与存在类型见证解提取）；程序状态与资源由程序验证层负责 | **职责边界清晰，原子覆盖与联合模型受限** | PTC 严守只处理类型命题的边界，`7f5c054a` 补齐了保留名义值索引相异性证明；但 `ptc::Atom` 仍仅 **4 / 19 种**，Tseitin 辅变量未入 `Trail`，行/Trait/Kind/整数理论每次全量重算，无跨查询学习，且一旦约束含 `Atom::Trait` 或局部绑定变量，模型见证构造（`model_search.rs:18-23`）立即返回 `None` |
| **`S12`** | `IIR` 保留高级特征，不预设为 SSA；类型的 `comptime` 部分必须完成，合法 `runtime` 依赖仍可存在；每层 IR 同步实现 Lisp 风格 S-expression `Display` | **S-expression 合规，独立 `IIR` 节点为 `0`** | 各层 IR 均具备稳定的 Lisp 风格 S-expression dump；但 `compiler/iir` 定义了 **0 个独立指令或表达式节点**，`iir::FunctionInstance` 仍直接包裹含 104 种 `ExprKind` 的前端 `nir::program::Function`，且因 `lift` 崩溃无任何合法运行时依赖类型能进入 `IIR` |
| **`S13`** | CMTT 分期代码、函数模板、自动派生、通用源码定义构造器、深度编译期反射、`^attrs.abi(.c)` 调用约定属性与构造/模板宏 | **基础分期可用，高阶元编程大片未接通** | `'expr`/`'pat`/`'arm` 与单态 `Struct`/`Enum`/`Newtype` Builder、16 个结构反射方法可用；但开放上下文 `Type` 受静态身份限制，库中未声明 `Splice` Trait，模板与 `derivation` 存在近十处硬编码 `"not implemented"`，泛型/函数/Trait/Impl Builder 与布局/签名反射均为 `0%`，`^attrs.abi(.c)` 在 `attributes.rs:78-88` 直接报错（LLVM ABI 降码 `0%`），构造宏与模板宏语义实现为 `0%` |


---

### 7.4 关键子系统深层结构分裂机理剖析：七重求值、十一道值传送边界与证据孤岛

透过前文具体的文件行号与计数可以发现，当前 Flurry（`luna`）代码库之所以在达到 **80.4 万行 Rust 代码**的庞大体量后，仍然在用户自定义 NF 值域、动态具名调用、运行时依赖类型、含 `Trait` 联合类型推断以及运行时 `str` 资源验证等基础通路上频繁受阻，并非源于单个局部函数漏写了某个分支，而是源于当前代码库内部存在着三组相互锁死的结构性分裂机制：

#### 一、“同一个语言动作拥有多套不完整解释器”的求值分裂效应

在 `docs/` 的统一语义模型中，无论是普通函数调用里的默认实参、Normal Form 类型应用里的实参表达式、`quote` 分期块里的上下文类型计算，还是接口契约里的前置/后置条件，本质上都只是在特定阶段环境与燃料预算下求值一个普通 Flurry 表达式。然而在现有实现中，这同一件语义动作被切碎到了多套覆盖范围各不相同的解释路径里：
- 普通无清理、无效应的闭合 `comptime` 函数可以进入 `comptime_interpretor/src/bytecode.rs` 字节码栈执行，但一旦其接口声明了 `requires` / `ensures` 契约，字节码器便在 `Op::Call` 处通过 `Progress::Contract` 把裸 `Arc<Expr>` 抛回外层树解释器的 `eval_contract_condition`；一旦函数体内含有代数效应处理器、指针操作（共 13 种 `ExprKind` 变体）或外层挂载了资源清理计划，`compile_bytecode` 便在 `bytecode.rs:764` 将 `Error::Unsupported` 静默吞成 `Ok(None)`，整帧退回 `lib.rs` 的 AST 树遍历解释器；
- 当表达式出现在 Normal Form 尖括号 `<...>` 位置时，它甚至无法保持普通 `nir::Expr` 的身份，而是先在 `elaboration/src/program/normal.rs` 被筛入只有 10 个变体的专用微缩语法树 `NormalFormArgument`（`List`、`Value`、`ListSpread`、`Null`、`Unit`、`Integer`、`If`、`Block`、`Tuple`、`Match`），再分别由前端 `normal.rs` / `known_scalars.rs`、`nir/src/type_computations.rs` 与 `comptime_interpretor/src/normal_plan.rs` 三处不同的归约器按各自规则处理；
- 与此同时，即便仓库已经花费大量精力构建了 `CodeSession` 字节码缓存与 `comptime_executor::Cache`（`luna::memoization::Invocation`）结果记忆化基础设施，真正承担全包类型检查与常量求值重任的 `compiler/elaboration` 却**既没有向 VM 传入 `CodeSession`，也从未调用过 `memoization::Invocation`**，使得缓存基础设施与最耗时的前端生产主干处于脱节状态。

#### 二、“同一份编译期值跨越十一条手工转换边界”的内置特权固化效应

在 `docs/type/` 的通用设计中，编译期虚拟机产出的普通值只需经过统一的接收世界形成性与阶段准入检查，即可直接作为类型构造子实参或分期常量被引用，因而内置 `Tuple`、`meta.List<T>` 与用户定义的 `Identity<T>` 或自定义序列容器天然处于同等地位。

而在当前代码库中，一个编译期 `Value` 从 VM 内部诞生到进入类型项 `nir::Term`、分期表达式 `nir::Expr`、模式匹配器或跨包元数据，必须穿越前文第 `5.1` 节清点出的 **11 条手工编写的结构转换与准入通道**（`normal/values.rs`、`normal_terms.rs`、`normal_values/`、`scoped_restore.rs`、`required/restore.rs`、`constants.rs`、`open_functions.rs`、`materialization/src/staged.rs`、`nir/src/value_admission.rs`、`comptime_interpretor/src/value_types.rs`、`metadata/wire.rs`）。由于每一条通道都采用按内置形状逐一枚举放行的写法：
- 列表字面量与变参收集在前端被 16 处 `H::List` 分支专门识别，在 `nir` 被绑定到 `BuiltinCallable::List` 与 `Role::TypeList`，从而独享 `value_admission.rs:186-201` 的集合域通行证；
- 元组在 `nir::Term` 中被拆成 `Term::NormalForm(Role::Tuple)`、`Term::Tuple`、`Term::TupleValue` 三种形态，独享 `value_admission.rs:233-245` 的布局通行证；
- 反观用户源码编写的不透明 NF 头（统一归为 `Role::Opaque`），虽然在签名参数域检查时已被允许声明为 `<T, x: Identity<T>>`，但上述 11 条值导出与准入通道中没有任何一条认识它的具体值表示，导致它成为无法承载任何具体居民的纯符号空壳；同理，携带捕获环境的闭包与 CMTT `Code` 值也在 `normal_terms.rs:768` 与 `value_admission.rs:141-161` 被统一挡在门外。

#### 三、“上游丢失生产证据、下游被迫硬拒或全量重算”的跨阶段证据断层

第三类深层偏离体现在类型系统、求解器与程序验证层之间的信息孤岛：
- **运行时依赖证据断层**：由于 `lift` 在 `ast_lowering/src/expr.rs:1767` 直接触发 `unreachable!()`，且前端 `elaboration` 100% 传递无洞的裸 `nir::Term` 而非携带有序环境取得动作（`EnvironmentPlan`）的 `TypeRef`，下游 `IIR` 即使在 `CallableIdentity` 与 `TemplateStorage` 换上了 `nir::TypeRef` 字段，也只能填入零洞闭合的空实参表 `vec![]`；
- **文本区域来源证据断层**：虽然独立分析命令 `luna analyze text-regions` 能在局部算出 `TextRegionSummary`，但前端与 `IIR` 的普通函数调用及类型描述并未向主资源检查器交付底层字符存储区域的存活关系，导致 `program_verification/src/memory.rs:621, 717` 的指针布局消费者一见到 `str` 只能硬报错退出，进而倒逼 `library/builtin/bindings.fl:6-7` 不敢为 `str_byte_length` 与 `str_byte` 写上正常的 `fn(str, ...)` 类型签名；
- **PTC 理论证据与实现世界断层**：`ptc` 求解器内部只有 4 种基础原子，不持有 Trait 实现世界的解释权；当 `type_resolution` 将预先求出的离散 `Atom::Trait` 真值塞进问题后，一旦需要运行 `search_type_input_projection` 寻找类型见证解，`model_search.rs:18-23` 因裸理论模型无法验证候选类型是否满足 `Trait` 谓词，只能一刀切返回 `None` 放弃整个模型搜索。


---

### 7.5 程序验证层（`program_verification`）、`luna/host/llvm` 降码后端与构建交付链路现状核查

除前端类型推断与编译期虚拟机外，要完整衡量当前 `80.4` 万行编译器与 `docs/` 全链路设计的符合度，还需对体量位居全仓第二的 `compiler/program_verification`（`70,290` 行 `src/` + `verification_core` `7,260` 行 `src/`）以及单二进制驱动 `compiler/luna`（`29,701` 行 `src/`）中的 LLVM 宿主后端与包构建管线做客观核实：

1. **程序验证层（`77,550` 行生产源码）：职责边界符合规范，但内部重度依赖裸地址键与局部重入实例查询**：
   - 在与 PTC 的顶层分工上，当前实现严格遵守了 `AGENTS.md` 第 5 节**“PTC 只处理类型命题；程序状态、内存与资源规格由程序验证层负责”**的契约：`program_verification` 在 `IIR` 之上独立承担仿射资源 `Once` 移动与出口清理检查（`src/moves.rs`，单文件达 `18,800` 余行）、指针别名与借用有效期追踪（`src/memory.rs`，单文件达 `10,700` 余行）、代数效应处理器状态与内联效应转移（`moves/effects.rs`、`memory/effects.rs`）以及控制流与有限域穷尽分析（`src/flow.rs`，逾 `8,000` 行）；
   - 本区间内，该层落地了值索引枚举载荷控制流准入（`64aab766`）、清理载荷与名义字段展开的预算上限保护（`147b2393`、`639424ee`、`ff4a77dc`）、驱动资源协议世界与 `DeclarationSnapshot` 绑定（`0a051038`）以及递归资源分析栈帧隔离（`c7e07440`）；
   - 与此同时，三项结构性事实清晰可见：① 如第 `6.3` 节所述，`memory.rs:621, 717` 仍将指针输入布局假设强加于视图类型，对 `str` 直接报 `"string-view memory provenance is not implemented"` 硬错误，阻断了真实 sysroot 下运行时文本方法的端到端通过；② 如第 `2.3` 节清点，`program_verification` 一家就占据了全仓 **89 处裸指针地址转型中的 71 处**（单 `memory.rs` 即有 61 处 `expr as *const Expr as usize` 作为 `BTreeMap`/`BTreeSet` 的排序键），集合迭代顺序尚未与宿主进程虚拟内存布局解耦；③ `memory.rs` 在分析方法调用时仍直接回调 `materialization` 解析方法实例，尚未完全收敛为纯只读契约摘要消费。

2. **LLVM 宿主降码后端（`luna/src/host/llvm/`）：已承载真实原生降码，但通用布局计划、外部 C ABI 与运行时依赖环境均为缺口**：
   - 随着 `c5f4481d` 正式删除早已废弃的旧 `compiler/codegen` crate，当前全仓唯一的原生代码生成后端明确归口于 `compiler/luna/src/host/` 及其 `llvm/` 子目录；该后端已能消费经 `materialization` 与 `program_verification` 产出的闭合 `IIR` 图及清理计划，发射普通函数、结构体/枚举聚合、薄指针、可选类型 `?T`、错误结果 `!E T` 与代数效应处理器的 LLVM IR 及原生机器码（这遵循了 `AGENTS.md` 第 5 节“错误结果与代数效应具有不同 ABI，函数签名不添加 `handles`”的边界）；
   - 但对照完整编译契约，后端与前端之间仍存在三处硬缺口：① **无跨阶段共享的 `LayoutPlan`**：机器布局计算目前局限于 `luna/src/host/llvm.rs` 内部的私有 `repr_at`（受预算保护），前端编译期反射无法按需查询字段偏移、对齐与字节大小；② **外部调用约定属性 `0%` 接通**：`host/llvm/effects.rs` 中的 `Abi` 枚举仅表达内部效应处理器的 `Direct` / `DirectPassing` 分流，对用户源码标记的 `^attrs.abi(.c)` 等外部调用约定没有任何识别或参数分类降码逻辑（前端 `attributes.rs:78-88` 已提前将其拦截报错）；③ **无运行时依赖环境（`EnvironmentPlan`）传递通道**，且 `host/llvm/closures.rs` 与 `llvm.rs` 仍保留 4 处 `Expr` 裸指针地址映射键。

3. **单二进制 `luna` 工程、构建与缓存交付现状**：
   - 当前仓库严格执行了 `AGENTS.md` 第 1 节“取消独立 `anar` 计划，保持 `luna` 单二进制 CLI”的决定，所有检查、构建、测试、IR S-expression 转储（`ast`/`hir`/`nir`/`iir`/`llvm`/`asm`）、编译期直接求值、参考解释执行、多包构建与 `serve packages-v1` 顺序驻留服务均统一收敛在 `luna` 可执行文件内；
   - 在缓存与工程能力边界上：`luna/src/build_context.rs` 已建立构建模式、目标三元组与包元数据的不可变来源快照，`output.rs` 具备单文件原子替换保护，`metadata/wire.rs` 具备有界十六进制 `Term` 元数据编解码；但**工程级包清单解析、跨包版本依赖求解、`build.*` 字段级读取依赖对 `compilation_cache.rs` 的精细失效接线、多产物交付清单（manifest）以及 `build.tasks` 自定义构建任务管线均尚未实现**。


---

### 7.6 横跨两周评估序列（`10-29` → `10-31` → `11-02` → `11-11`）全周期演进轨迹客观对账

把今晚 `a00e221f`（`2026-11-11`）同 `ai_dev_logs/` 中自 `2026-10-29` 首报以来的历史评估序列并置对照，可以从宏观尺度看清过去十三天内整个仓库的真实演进脉络、已完成的结构减法与仍然屹立的核心壁垒。

#### 一、全周期规模变迁与“真减法 vs. 净扩张”的真实账面

| 评估时间节点 | 提交基线 | Rust Crate 数 | Rust `src/` 行数 | Rust `tests/` 行数 | Rust 总行数 | `library/` `.fl` 文件 / 行数 |
|---|---|---:|---:|---:|---:|---:|
| `2026-10-31` 午报 | `4c22288c` | 30 | `355,808` | `363,919` | `719,727` | 39 文件 / `4,120` 行 |
| `2026-10-31` 晚报 | `414e2017` | 30 | `365,047` | `367,376` | `732,423` | 40 文件 / `4,271` 行 |
| `2026-11-02` 晚报 | `cd892033` | 30 | `383,946` | `379,329` | `763,275` | 52 文件 / `4,918` 行 |
| **`2026-11-11` 晚报** | **`704af8b4` / `a00e221f`** | **26** | **`407,656`** | **`396,567`** | **`804,223`** (`a00e221f`: `803,746`) | **53 文件 / `4,969` 行** |

上表揭示了两组同样重要的客观事实：
1. **仓库首次启动了成建制的历史死代码与文档流水账清退**：在 `11-03` 至 `11-11` 期间，不仅清理了 `development/` 下近五万行相互覆盖的阶段日志，还干净利落地删除了 `typeck`、`mir`、`mir_build`、`codegen` 四个停用遗留 crate（11 个文件 `-3,089` 行）、`middle::ty` 旧类型上下文（`-759` 行）、`salsa` 空壳依赖、`luna/src/memoization/staging.rs` 的旧 `IIR` 记忆化分期（`-126` 行），并在今晚 `a00e221f` 从 `elaboration` 中一次性删去了逾 `850` 行重复的名义类型子句路由与默认绑定代码；
2. **与此同时，活动代码库整体规模仍跨越了 80 万行大关**：即便扣除了 `comptime_interpretor/src` 内部高达 `38,112` 行的 `#[cfg(test)]` 单元测试与 `materialization/src` 内部的 `1,601` 行内联测试，全仓非测试生产 Rust 代码依然达到了约 **`36.7` 万行**（其中仅 `elaboration` `10.8` 万行、`program_verification` `7.0` 万行、`comptime_interpretor` 生产代码 `3.2` 万行、`nir` `3.0` 万行、`luna` `3.0` 万行五者相加即近 `27` 万行），而直接面向用户的内置包 `library/` 总共仍只有 **`4,969` 行**（其中 `std` 仅 `10` 行），编译器内部代码与内置库源码的行数比高达 **`74 : 1`（按全仓含测试计则为 `162 : 1`）**。

#### 二、十三天演进中“确已闭环的局部突破”与“始终未破的通用内核高墙”

对比 `10-29` 首报与今晚 `11-11` 的实测状态，过去两周内**确已发生实质向好转变**的领域集中在六个方面：
1. **PTC 布尔与等式内核完成换代**：从十月底的朴素枚举回溯器演进为具备线性 Tseitin 根子句、显式决策层深度、双监视文字、First-UIP 学习回跳、可逆并查集增量同余、有限应用模型回放与唯一投影导出的 CDCL 求解器，并在今晚 `7f5c054a` 支持了保留名义值索引的相异性证明；
2. **输入观察、预算计量与失败原因分类显著严密化**：`type_resolution`、`nir`、`comptime_interpretor` 与 `materialization` 系统性地补齐了燃料预算传递，严格区分了 `Budget`、`Unresolved` 与 `Invalid` 三类失败原因，消除了大量将超预算或未决依赖误判为“不满足约束”的静默吞错；
3. **声明目录快照共享与局部依赖筛选落地**：`DeclarationSnapshot` 与按需 `SourceInvocationQueries` 取代了原先多处每次调用全包扫描构造绑定器与预物化全部 `impl` 的重型路径，声明与名义子句输入规划在今晚 `704af8b4` + `a00e221f` 合流；
4. **内置包 `meta` 与 `builtin` 基础设施充实**：清除了库层 `Option`/`Result` 枚举、双冒号路径、`*self` 编译期指针语法与 `comptime_hash` 方法名前缀，补齐了 `NewtypeBuilder`、16 个结构反射方法、内联效应 `Iterator` 适配器、双阶段 `Eq`/`Ord`/`Hash`（含 `?T`、`!E T`、`List<T>`、`Integer` 及 `Type` 的 `ComptimeEq`），并将业务 `.fl` 文件中的裸 `'builtin` 清零、`meta/bindings.fl` 全部 34 个操作补齐显式类型签名；
5. **停用旧管线与 `middle::ty` 彻底退场**：消除了工作区中长期误导阅读的四套废弃 crate 与旧 `TyCtxt` 侧表。

然而，若以本系列报告最初立项的核心追问——**“现在的编译器与 `docs/` 中的通用设计偏离了多少，特别是 `comptime` 与 `type` 的通用性、真正的统一 VM、以及不对 `Tuple` 和 `List<Type>` 做特殊处理”**——作为标尺来衡量，横跨整整十三天、逾六百笔提交之后，**最核心的六座跨层结构高墙在今晚依然矗立在原处**：
1. **不是单一 VM**：树遍历解释器与受 `cleanup`/`effect` 门控限制的 `nir::Expr` 字节码器依然双轨并存，`elaboration` 甚至连已建成的 `CodeSession` 与 `memoization` 均未接入，VM 栈帧对前端未决推断变量仍无任何挂起能力；
2. **`Tuple` 与 `meta.List` 依然享有硬编码特权**：`BuiltinCallable`、`Role::{Opaque, Tuple, TypeList}`、`NormalFormArgument`（10 变体）、`elaboration` 中 16 处 `H::List` 分支与 `nir::Term` 三重元组表示原封未动，用户定义的不透明 NF 头至今无法构造或冻结任何一个具体值；
3. **运行时依赖类型仍为 `0%`**：`TypeCore` / `TypeRef` 自 `10-31` 下午写入两处零洞闭合绑定后再无寸进，`EnvironmentPlan` 零定义，`lift` 在 `ast_lowering` 直接 `unreachable!()` 崩溃，开放泛型签名仍拒绝符号位宽 `BitVec<n>`；
4. **PTC 词汇表与联合见证仍停留在半途**：19 种规范原子仍只实现了 4 种，除 EUF 外的理论全部每次从头重算，且一旦出现 `Trait` 原子模型见证立即返回 `None`；
5. **按需增量 Query 与独立 `IIR` 仍未破题**：`middle::Db` 依然只有唯一一个 `hir_package` 查询，单体可变 `Checker` 仍手工保存恢复状态表，`iir::FunctionInstance` 仍零独立指令节点地直接包裹 104 变体 `nir::program::Function`；
6. **高阶元编程、外部 ABI、运行时 `str` 来源与 `std` 标准库仍大片空白**：模板与 `derive` 多处硬报 `"not implemented"`，泛型/函数/Trait/Impl Builder、布局反射、`^attrs.abi(.c)` LLVM 降码与宏系统均为 `0%`，运行时 `str` 在资源检查下硬报错，`std` 仍停留在 10 行空壳。


---

### 7.7 六条代表性语言路径的全管线端到端穿透核查（从源码词法到 LLVM 降码）

为了摆脱孤立模块视角的局限，本节沿着编译器真实的十一级处理管线（`lex` → `parse` → `resolve` → `ast_lowering` → `hir` → `elaboration` / `type_resolution` / `ptc` → `comptime_interpretor` → `materialization` → `iir` → `program_verification` → `luna/host/llvm`），抽取六条最具代表性的 Flurry 语言构造，客观记录它们在今晚 `a00e221f` 基线中究竟在哪一级畅通、在哪一级分叉、又在哪一级中断：

1. **路径一：内置 `Tuple<.Es = Es>` 与用户自定义 `Identity<T>` 的同源分流轨迹**
   - 在 `lex`、`parse`、`resolve` 与 `ast_lowering` 四级中，二者确实共享完全一致的尖括号子句语法与普通标识符绑定，无 Rust 式括号元组类型语法特判；
   - 一旦进入 `elaboration` 与 `nir`，二者立即分道扬镳：`builtin.Tuple` 命中 `builtin_bindings.rs:66-72` 的 `BuiltinCallable::Tuple` 与 `Role::Tuple`，在 `nir::Term` 中被改写或折叠为 `Term::Tuple` / `Term::TupleValue`，获得 `value_admission.rs:233-245` 的布局准入，并一路畅通穿过 `materialization`、`program_verification` 直达 `luna/host/llvm` 生成原生结构体聚合；
   - 而用户编写的 `pure comptime fn Identity<T> -> Type { T }` 虽在签名层获准作为参数域 `<T, x: Identity<T>>`（并在 `a00e221f` 共享声明输入规划），却因落入 `Role::Opaque` 而在 `normal_terms.rs` 与 `value_admission.rs:312` 处中断——没有任何具体值能够穿过编译期到类型层的冻结关卡，更无法将携带具体 `Identity<bool>` 值的依赖实例送达 `IIR` 或 LLVM。

2. **路径二：前端类型检查期 `comptime` 函数调用 vs. 命令行 `luna comptime` 直接调用**
   - 当用户执行命令行 `luna comptime` 时，驱动层走 `PreparedInvocation`（`luna/src/invocation.rs`），挂载共享 `CodeSession` 与 `DeclarationSnapshot`，无清理无效应体进入字节码栈执行，关联项请求通过 `InvocationSession` 的同步 `loop` 处理；
   - 当同一纯编译期函数在 `elaboration` 检查类型注解或子句实参时被调用，管线走 `PreparedRequired::invoke_in_world` 或 `type_computations::Session`：此处**既无 `CodeSession`，也不经过 `comptime_executor::Cache`（`memoization`）**，每次均冷启动创建空白 `Interpreter`，重新扫描源码声明索引并重新编译字节码；若函数体内使用了代数效应处理器或接口 `requires`/`ensures` 契约，则进一步退回或中途逃逸至 AST 树遍历解释器。

3. **路径三：运行时依赖类型 `lift(x)` 与泛型符号位宽 `BitVec<n>` 的提前阻断轨迹**
   - 用户书写 `lift(x)` 时，`lex` 与 `parse` 正常生成 `ast::NodeKind::LiftType`，但在第三站 `ast_lowering/src/expr.rs:1767` 直接触发 `unreachable!()` 进程崩溃，后续 `hir`、`elaboration`、`EnvironmentPlan`、`iir` 与 `llvm` 全程未触达；
   - 用户在泛型函数签名书写 `fn f<n: Integer>(x: BitVec<n>)` 时，可通过 `ast_lowering` 与 `hir`，但在第五站 `elaboration/src/program.rs:3939`（`Checker::type_expr`）因 `n` 尚属抽象编译期值而直接报错终止；唯有写在开放函数体内部的局部 `let y: BitVec<n>` 注解通过 `open_functions.rs:1914-1936` 的延迟包装绕过签名检查，待 `materialization` 代入具体整数常数后再算出 `Primitive::BitVec(usize)`。

4. **路径四：编译期 `str` 方法 vs. 运行时 `str` 方法的阶段分化轨迹**
   - 在 `comptime` 上下文中，`str` 的字节长度、下标及 `meta/data/text.fl` 中的 UTF-8 前缀/后缀/子串查询通过 `meta/text_impl/bindings.fl` 的显式签名绑定进入 VM 内建求值，全链路畅通；
   - 在 `runtime` 上下文中，真实六包 sysroot 下的 `"é🦀".byte_length()` 能顺利通过 `parse`、`hir`、`elaboration`（正确选中运行时 Trait 实现）、`materialization` 与 `iir` 生成，却在倒数第二站 `program_verification/src/memory.rs:621, 717` 被硬编码报错 `"string-view memory provenance is not implemented"` 拦截，无法进入最终的 `luna/host/llvm` 降码。

5. **路径五：反射 + `StructBuilder` 代码生成 vs. `derive` / 外部 `^attrs.abi(.c)` 的截然不同命运**
   - 单态结构体/枚举反射（`meta/reflection/structure.fl`）配合 `Object` 字段编辑与 `StructBuilder`/`EnumBuilder`/`NewtypeBuilder`，已在参考解释器与真实 sysroot 基线中跑通“反射字段 → 编辑 `Object` → 安装新单态类型 → 普通调用”的闭环；
   - 反观源码 `derive` 语句，在进入 `elaboration/src/program/derivation.rs:121-123` 时即因默认策略选择未实现而直接报错；源码函数上的 `^attrs.abi(.c)` 属性则仅能在 `--emit merged-attributes` 转储模式下求值为 `{abi: .c}`，一旦进入正常编译即在 `elaboration/src/program/attributes.rs:78-88` 报错终止，完全到不了 `luna/host/llvm`。

6. **路径六：原生可选类型 `?T`、错误结果 `!E T` 与内联效应 `Iterator` 的贯通状态**
   - 这是当前全栈贯通度最高的一条现代语言特性链路：无 `Option`/`Result` 枚举包装的原生 `?T` 与 `!E T`、默认仿射 `Once` 资源约束、以及 `library/builtin/protocols/iterator.fl`（`627` 行）基于内联代数效应 `#emit_item` 实现的惰性迭代器协议，已从前端类型检查、PTC 错误行/效应行同余（限于 `TypeEqual` 内部）、`materialization` 内联效应特化、`program_verification` 移动与处理器状态验证一直贯通至参考解释与 LLVM 降码（当前仅剩如工作区两个未跟踪夹具所检验的嵌套 `chain` + `take_while` 与临时接收者边界场景在持续打磨）。


---

### 7.8 权威规范目录（`docs/`）各主题分册与现行代码库真实完成度全景映射

为使语言规范文档体系与编译器代码实现之间的对应关系毫不含糊，以下按 `docs/` 现行各大主题域逐一核对每一份正式设计契约在 `2026-11-11` 晚间 `a00e221f` 代码树中的真实落点与未兑现空白：

1. **语法与词法分册（`docs/grammar/syntax` 及关联语法说明）**：
   - **已兑现部分**：点分隔模块与成员路径（`.`）、取址后缀 `.ref` 与解引用后缀 `.*`、后缀类型投影与 `.as(...)` 转换、布尔逻辑词 `and` / `or` / `not`、嵌套块注释 `{- ... -}`、多前缀属性附着顺序保留、每个 take view 在 AST 降级时进入独立 HIR 节点种类、可选类型 `?T` 与错误限定 `!E T` 表面语法均已在 `lex`、`parse` 与 `ast_lowering` 中落地；
   - **未兑现与偏差部分**：① `lift` 表达式虽在 `parse/src/expressions.rs:325` 生成 `NodeKind::LiftType`，但在 `ast_lowering/src/expr.rs:1767` 直接命中 `unreachable!()` 崩溃；② `docs/grammar/syntax:601-619` 规定的 `@use`、`@define_macro1`、`@define_macro2` 与 `@path(...)` 宏语法在 `parse` 中完全未按宏规则解析（当前 `@` 在 `parse/src/statements.rs:474-487` 仅解析包路径前缀）。

2. **类型系统总纲、元组、依赖类型与类型计算分册（`docs/type/type-calculation.md`、`tuple.md`、`runtime-dependent-type.md`、`compilation/runtime-dependent-types.md`）**：
   - **已兑现部分**：类型作为编译期一等值（`Type`）传递、源码无 `()` 子句类型构造产生不展开函数体的不透明 `Term::NormalForm` 头、开放依赖参数域 `<Es: meta.List<Type>, value: Tuple<.Es = Es>>` 与 `<T, value: Identity<T>>` 的签名准入、基于证明的 `ComptimeEq for Type`（`meta/types/equality.fl`）均已可用；
   - **未兑现与偏差部分**：① `Tuple` 与 `meta.List` 仍依赖 `BuiltinCallable` 与 `Role::{Opaque, Tuple, TypeList}` 硬编码特权，用户自定义不透明 NF 头无法构造或冻结任何具体值；② `Tuple` 在 `nir::Term` 内分裂为三套表示，动态局部 NF 变量调用具名实参 `F<.Es = Es>` 直接报错；③ 运行时依赖类型全线未通：`TypeCore` / `TypeRef` 仅在 `IIR` 两处做零洞空实参驻留，`EnvironmentPlan` 零定义，`lift` 降级崩溃，泛型签名位置拒绝符号位宽 `BitVec<n>`。

3. **命题类型约束分册（`docs/type/propositional-constraints/` 与 `atoms.md`）**：
   - **已兑现部分**：PTC 独立承担纯类型命题判定（不越界承揽程序内存与资源验证），具备索引化布尔骨架、线性 Tseitin 根子句、显式决策层深度计数、双监视文字学习子句传播、First-UIP 冲突消解与非时序回跳、可逆并查集与脏父节点增量同余、不透明域冻结载荷有限模型重放、名义值索引相异性证明（`7f5c054a`）以及唯一确定输入的投影导出（`search_type_input_projection`）；
   - **未兑现与偏差部分**：① `atoms.md` 规定的 **19 种规范原子（`A01`–`A19`）仅在 `ptc::Atom` 中实现了 4 种**（其余 15 种原子变体数为 `0`）；② Tseitin 辅助变量未进入主 `Trail`，错误行、效应行、Trait 同余、Kind 分类与 `IntLe` 差分约束在每次理论检查中均从零全量重算；③ 无跨查询学习子句缓存与守卫复用；④ 遇到任何 `Atom::Trait` 或局部绑定变量时，模型见证构造立即返回 `None`，一般存在量词 `Type` 见证提取尚未实现。

4. **编译期执行、属性、Trait 阶段与元编程分册（`docs/comptime/index.md`、`overview.md`、`attribute.md`、`the-comptime-phases-of-traits.md`）**：
   - **已兑现部分**：编译期方法接收者值引用语义（消除库层 `*self`）、`runtime trait` 与 `pure comptime trait` 双阶段同名方法解析与 `comptime` 优先选择、持久平衡树列表与有界被动类型视图计量、CMTT `'expr` / `'pat` / `'arm` 与 `quote fn` 基础分期生成、单态 `StructBuilder` / `EnumBuilder` / `NewtypeBuilder` 与 16 个结构反射查询、`--emit merged-attributes` 属性合并转储均已落地；
   - **未兑现与偏差部分**：① 编译期执行仍分裂在树解释器与受门控限制的 `nir::Expr` 字节码器之间，`elaboration` 未接入 `CodeSession` 与 `memoization`，VM 无法对未决 `MetaId` 挂起；② 解释器内核与五个编译期入口仍保留 `Value::Pointer` 及 `with_budgeted_pointer_copy_permission`；③ 开放上下文 `Type` 计算仍受定义期静态身份限制，库中未声明 `Splice` 协议；④ 泛型与函数/Trait/Impl 定义构造器、内存布局与签名反射均为 `0%`；⑤ 正常编译路径拒绝除 `comptime_phase` 外的一切定义属性（含 `abi`），构造宏与模板宏为 `0%`。

5. **函数、调用约定、模板、效应与资源分册（`docs/functions/calls-and-returns.md`、`templates.md` 等）**：
   - **已兑现部分**：原生可选类型 `?T`、错误限定结果 `!E T` 与代数效应处理器的语义及 ABI 严格分流（函数签名不加 `handles`）、内联效应 `Iterator` 协议、`Once` 全称默认仿射能力（不授予 `Copy`/`Clone`）及移动/清理验证均已打通；声明、名义与可调用体子句输入规划已在 `704af8b4` + `a00e221f` 统一；
   - **未兑现与偏差部分**：① `function_templates.rs` 对零/多体输入、一般延迟参数兼容及局部复杂声明仍硬报 `"not implemented"`，克隆出的局部辅助函数仍全量继承外围望远镜；② `derivation.rs` 对默认策略选择等 8 处入口直接报 `"not implemented"`；③ `^attrs.abi(.c)` 外部函数调用约定检查与 LLVM 降码为 `0%`；④ 运行时 `str` 因缺失字符存储区域来源传递而在 `program_verification` 中硬报错。


---

### 7.9 晚间终局定性结论：Flurry“极繁表面与极简通用内核”在 `80.4` 万行仓库中的真实落位

回望整座仓库从十月底至今的演进脉络，Flurry 语言设计最令人瞩目的特质，在于它试图用一套**毫无内置特权、跨阶段完全同构的极简主义核心机制**——即“一切编译期计算与类型构造都只是运行在唯一权威虚拟机上的普通函数或保留头部身份的通用 Normal Form，一切运行时依赖类型都只是带洞驻留类型核 `TypeCore` 配上有序环境取得计划 `EnvironmentPlan`，一切类型级逻辑关系都归约为 19 种规范原子的命题约束求解，一切表层生态能力都由六大内置包通过受控集中绑定向用户交付”——去自然生长出足以覆盖系统编程、代数效应、仿射资源安全、形式化契约与分期元编程的极繁主义语言表达力。

站在 `2026-11-11` 晚间 `a00e221f` 基线（26 个活动 Rust crate 共 `803,746` 行代码、6 个内置包共 53 个 `.fl` 文件 `4,969` 行源码）的实测坐标上，将现有实现与上述设计蓝图做最终客观校准，其真实工程面貌可以浓缩为以下五点终局事实判断：

第一，**工作区已完成首轮历史死资产剥离与预算纪律加固，但活动编译器的核心复杂度仍在高位运行**。过去九天合入的 202 笔提交清除了 `typeck`、`mir`、`mir_build`、`codegen` 四个停用遗留目录、`middle::ty` 旧类型侧表、`memoization` 的旧 `IIR` 预分期以及数万行过期开发流水账，并在今晚 `a00e221f` 从 `elaboration` 退役了逾 `850` 行重复的名义输入准备逻辑；同时，`type_resolution`、`nir`、`comptime_interpretor` 与 `materialization` 全面补齐了有界燃料传递与 `Budget` / `Unresolved` / `Invalid` 三态失败保真。但剥离 `comptime_interpretor/src` 内部 `38,112` 行内联测试后，全仓非测试生产 Rust 代码仍达约 `36.7` 万行，单体可变 `Checker`、7 套平行求值器、11 条跨阶段值转换管道以及仅含唯一一个 `hir_package` 查询的 `middle::Db`，构成了当前前端与中端最真实的物理底座。

第二，**编译期子系统尚未成为“唯一、自足、可挂起的通用虚拟机”**。当前的编译期求值在物理上仍是由 `31,910` 行非测试树遍历解释器代码兜底、由直接编译前端 `nir::Expr` 的栈式字节码器在无清理（`cleanup_schedule.is_none()`）且无效应（`effect_state.environment.is_empty()`）闭合子集上加速的双引擎体系：104 种 `ExprKind` 中仍有 13 种在字节码编译时触发静默回退，接口 `requires`/`ensures` 契约仍在字节码中途逃逸回树解释器，字节码指令内部仍携带 4 处 `Arc<Expr>` 语法节点；更关键的是，承担全包类型检查主负荷的 `elaboration` 至今既未接入 `CodeSession` 字节码会话缓存，也未调用 `memoization::Invocation` 结果缓存，VM 栈帧对未决类型推断变量（`MetaId`）的挂起交织能力仍为 `0%`，而违背“编译期无指针”铁律的 `Value::Pointer` 与 `with_budgeted_pointer_copy_permission` 依然留存在解释器内核及全部五个编译期入口之中。

第三，**类型构造的“内置特权层”与“运行时依赖维度”仍是偏离原初通用设计最深的两处断层**。一方面，虽然源码无括号类型函数已能生成不展开函数体的不透明 NF 头，且声明与名义子句输入规划已完成合并，但具体值布局与跨阶段冻结依然被 `BuiltinCallable::{List, Tuple}` 与 `Role::{Opaque, Tuple, TypeList}` 垄断——内置 `Tuple` 与 `meta.List` 独享 `NormalFormArgument` 专属节点、`elaboration` 中 16 处 `H::List` 硬编码与 `nir::Term` 三重元组表示，而用户源码定义的不透明 NF 类型（`Identity<T>`）至今造不出也冻不住任何一个具体值，捕获闭包、`Code` 值与动态局部 NF 具名实参调用（`F<.Es = Es>`）同样被挡在门外。另一方面，运行时依赖类型自 `10-31` 写入两处 `IIR` 零洞闭合 `TypeRef` 后再无推进：`EnvironmentPlan` 在 Rust 代码中为 `0` 处定义，`lift` 在 `ast_lowering/src/expr.rs:1767` 直接触发 `unreachable!()` 崩溃，开放泛型签名位置依然拒绝符号位宽 `BitVec<n>`，而 `iir::FunctionInstance` 依然零独立指令节点地直接包裹前端 `nir::program::Function`。

第四，**PTC 命题求解器已建成坚实的 CDCL 与增量等式推理骨架，但仍受困于 `21.1%` 的原子覆盖率与模型见证的 `Trait` 盲区**。`ptc` 在布尔搜索、First-UIP 学习回跳、可逆并查集同余以及今晚 `7f5c054a` 的名义值索引相异性证明上表现稳健，但 `ptc::Atom` 依然只有 4 个变体（规范 19 种原子中仍有 15 种缺席），错误行、效应行、Trait、Kind 与整数差分理论每次检查仍从头重算，无跨查询子句复用，且只要问题中含有任何一个 `Atom::Trait` 或局部绑定变量，模型见证搜索便立即返回 `None` 退出。

第五，**六大内置包在 `builtin` 与 `meta` 上形成了真实可用的核心底座，但编译器与标准库之间 `74 : 1` 的体量悬殊以及运行时文本、外部 ABI、高阶元编程与 `std` 的大片空白依然醒目**。原生 `?T` / `!E T`、默认仿射 `Once`、内联效应 `Iterator`、双阶段同名 `Eq` / `Ord` / `Hash`、单态 `Struct`/`Enum`/`Newtype` Builder 与 16 项结构反射已在 `4,969` 行库代码中实际运转，业务算法体内的裸 `'builtin` 已清零；与此同时，9 个绑定文件间的 6 组重复原始绑定、`builtin` 中因运行时 `str` 内存来源未实现（`memory.rs:621, 717` 硬报错）而被迫保留的 2 处无类型绑定、`math` 在双包间 `386 + 386` 行的逐行镜像重复、库中缺席的 `Splice` 与 `Type: ComptimeHash`、遍布 `"not implemented"` 的函数模板与 `derive`、编译期直接报错的 `^attrs.abi(.c)`、语义实现为 `0%` 的宏系统，以及依旧只有 `10` 行重导出空壳的 `library/std/lib.fl`，共同构成了 `2026-11-11` 晚间 Flurry 编译器与内置库最完整、最真实的客观全景。


---

### 7.10 成稿窗口期（`21:15`–`22:01`，`a00e221f..bfe8221c`）四笔并发增量提交实时校准

在本晚报以 `704af8b4` / `a00e221f` 为静态基准完成主体章节撰写期间，`dev` 分支在 `21:15` 至 `22:01` 之间又连续合入了 **4 笔紧扣前端输入检查、`elaboration` 字节码会话复用与接收者方法分类的提交**，将自 `cd892033`（`11-02` 晚报）以来的新增提交总数推进至 **206 笔**，最新 `HEAD` 前移至 `bfe8221c`（`2026-11-11 22:01:40 +0800`）。为确保本报告在交付时刻具备零时差的源码取证精度，此处将这 4 笔实时提交所改变的局部事实与未改变的结构边界逐一校准：

1. **`4830092f`（`21:15:49`，`refactor(elaboration): share block checks with pending inputs`）**：
   - **最新推进**：将此前第 `7.2` 节观察到的工作区在研文件 `compiler/elaboration/src/program/block_regions.rs`（`125` 行）与 `contextual_input_regions.rs`（`167` 行）正式提交合入，使普通代码块与待决（pending）输入代码块共用同一套语句、绑定及词法作用域检查器，并在两个编译期执行引擎上保持分支条件证据局部化；
   - **核实未变的硬边界**：正如该提交 `Limitations` 明文记录，**待决参数域依然使用专用微缩语法树 `NormalFormArgument` 及 VM 域准备通道；可挂起恢复的前端检查与依赖调用结果的可调用体签名依然未实现**。

2. **`2d15c6ce`（`21:25:45`，`perf(comptime): retain code across prepared required invocations`）**：
   - **最新推进**：**直接修补了前文第 `2.2` 节指出的“`elaboration` 完全未接入 `CodeSession`”断层**——在 `compiler/elaboration/src/program/required/prepared.rs`（`+222` 行）与 `compiler/elaboration/src/type_computations.rs`（`+51` 行）中，将必需 `Type` 与值调用绑定到了由对应不可变声明世界惰性持有的 `CodeSession` 上（通过无锁租借避免跨宿主回调持锁，并在重入或展开后归还单个缓存），使同一不可变声明快照内的重复前端编译期调用首次得以复用声明元数据与已编译字节码；
   - **核实未变的硬边界**：正如 `2d15c6ce` 的 `Limitations` 所如实披露，① 每次调用依然各自新建独立的 `Interpreter` 执行状态（无跨查询持久 VM 世界）；② 新收集生成的声明快照仍需独立准备，无跨编辑缓存；③ **不保留调用结果（即 `luna::memoization::Invocation` / `comptime_executor::Cache` 在生产前端依然是零调用者）**。

3. **`f98c782e`（`21:48:53`，`fix(elaboration): align computed receiver category observation`）与 `bfe8221c`（`22:01:40`，`refactor(traits): share trait and inherent candidate resolution`）**：
   - **最新推进**：`f98c782e` 在普通调用与 CMTT 生成器上下文分类（`cmtt/generators/classification.rs`）之间统一了计算型 `Type` 接收者域观察，随后 `bfe8221c` 在 `type_resolution/src/implementation/{applicability.rs, inherent.rs}` 中将 Trait 实例与固有成员域并入同一套候选搜索、闭合头反驳与预算分配器，修复了此前遗留的两例不透明/泛型 `Type` 接收者源码反射方法分类失败用例（`source_reflection.rs`）；
   - **核实未变的硬边界**：两笔提交的 `Limitations` 共同指出，枚举构造子探测（enum constructor probing）依然会在普通方法路由之前急切要求活跃的 Normal Form 输入（相关回归用例仍保持 `ignore` 状态），统一的调用类别观察与输入准备尚未最终收口；本文第 `7.3`–`7.9` 节定格的单一 VM 门控、NF 内置角色特权、`TypeCore`/`lift` 运行时依赖缺口、PTC 4/19 原子覆盖率以及 `library/` 其余结构边界均保持不变。
