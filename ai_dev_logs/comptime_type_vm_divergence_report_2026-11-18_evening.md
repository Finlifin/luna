# Flurry（`luna`）编译器与内置库实现—设计偏离度深度取证报告（2026-11-18 晚报）

- **评估时间**：`2026-11-18 19:42 CST`（晚间全仓取证审计）
- **评估仓库与提交基线**：`/home/fin/luna`，分支 `dev`，定量冻结快照 `2797e5f6`（`2026-11-18 19:12:20 +0800`，`refactor(comptime): share declaration theory across invocation scopes`）；审计窗口内（`19:25:52`–`19:39:09 +0800`）并行开发流另向 `dev` 合入 3 笔局部提交至 `ca61f86f`（`332d7632` 按捕获望远镜准备 `required` 世界并新增 `required/capture.rs`、但普通源码区域仍要求已检查根且不能挂起于运行中的 `Type` 生产者；`5c291002` 在 `library_std_format.rs` 增补运行时字符串传入 `println` 编译期格式槽的拒绝测试；`ca61f86f` 在观察分期输入时保留并传播故障至模式、投影、生成器与位索引消费点），总计较 `c127b11a` 前进 **55 笔提交**（表 1.2 行号与精确统计锚定于冻结树 `2797e5f6`）。
- **对比历史基线**：
  1. 上期午报基线 `c127b11a`（`2026-11-17 12:26:19 +0800`，`refactor(elaboration): separate packet layout from named supplies`）—— `c127b11a..2797e5f6` 过去约 31 小时内共合入 **52 笔提交**（`268 files changed, +19,252 insertions, -8,362 deletions`，净增 `+10,890` 行；其中 Rust `src/ + tests/` 净增 `+6,841` 行，另有 `2,338` 行历史测试模型从 `elaboration/src/` 迁出至 `elaboration/test_support/`）；
  2. 前序里程碑基线：`2026-11-12` 晚报（`3fba208b`）、`2026-11-11` 晚报（`bfe8221c`）、`2026-11-02` 晚报（`cd892033`）、`2026-10-31` 晚报（`414e2017`）及 `2026-10-29` 首报。
- **语义权威依据**：依次为用户已确认决定、现行正式规范 `docs/`（含 `docs/type/comptime-gradual-dependent-type.md`、`docs/code-organization/packages-and-umbrella.md`、`docs/comptime/*`、`docs/type/*`、`docs/compilation/*`、`docs/functions/*`）及 `AGENTS.md`。`development/` 下的状态核对文档（含 `audit-reply.md`、`type-descriptions-and-admission.md`、`type-models-and-theory-evidence.md`、`elaboration-state-and-publication.md`、`world-storage-and-lifetimes.md`、`module-boundaries-and-retirement.md`）仅作源码事实交叉印证参考，不替代 `docs/` 语义契约。
- **报告纪律声明**：严格遵守只评估实现与设计现状、不附带任何修改意见的准则；全文零改动推演、零目标蓝图铺陈，仅依据 `2797e5f6` 真实代码与正式规范给出客观事实对照，并全程保持工作区只读以保护并行在研文件与历史报告。

---

## 1. 晚间基线全景、52 笔提交结构分布与十二维演进记分卡

### 1.1 `c127b11a..2797e5f6`（`11-17` 午至 `11-18` 晚）区间五条技术主线

过去约 31 小时内合入的 **52 笔提交**没有停留在局部外围修补，而是连续闭合了多项前几期报告持续追踪的核心纵向切片：

1. **显式 `Any`、受检细化类型描述、`std.fmt.Parse(format)` 与异构变参 `println` 全链路贯通**（11 笔提交：`0efb3c81`、`627ab804`、`79e3d971`、`816299fd`、`de9ee80d`、`25f6c1b9`、`50d044a3`、`c1fff960`、`c02f4638`、`ee1958a0`、`472a9581`）：
   - 在 `builtin.prelude` 绑定 `pub const Any: Type = .Any'builtin;`，于 `nir`、`comptime_interpretor` 与 `elaboration` 三层建立独立于具体 `Term` 类型身份的 `DescriptionLiteral::{Any, Refined, Application}`、`Refinements` 世界注册表、`DescribedApplication`（含私有槽位模板 `DataArgument`）及生产者返回头静态验证器 `result_head::guarantees`；
   - 在零编译器库名特判的前提下，正式接通公开标准库接口 `pub fn println(comptime format: str, ...varargs: defer std.fmt.Parse(format)) -> !Error void`，通过真实六包 `sysroot` 与 Linux LLVM O0/O3 原生执行验证（含编译期计算格式串、位置变参、完整具名元组包与用户自定义 `Display`）。
2. **恢复 `luna` 唯一单二进制 CLI，消除 `S14` 独立可执行文件偏离**（`403dcc22`、`65e8e1a0`）：
   - 移除 `compiler/anar` 的独立 `anar` 二进制与 `compiler/fmt` 的独立 `flurryfmt` 二进制，统一收归 `luna lsp`（调用内部库 `anar::cli::run`）与 `luna fmt`（调用内部库 `fmt::run_cli`），同步更新 `eco/vscode-flurry` 查找 `luna` 可执行文件；全仓 28 个 crate 现仅剩 `compiler/luna/src/main.rs` 唯一二进制入口。
3. **`elaboration` 源码检查区域扩至 10 类帧、动态 NF 位置输入合流、停止投机求值与测试模型退役**（14 笔提交：`68a9f409`、`8f47100a`、`30d62729`、`889c500c`、`abf6398e`、`b2685a35`、`aa6eccab`、`f0abe655`、`38f79806`、`f4002dbb`、`a10c82c5`、`688998e5`、`f462bd81`、`4aae5d09`、`4a227ce0`）：
   - `RegionFrame` 新增一元运算（`Unary`）、算术二元运算（`Arithmetic`）与直接编译期可调用子句应用（`CallableApplication`），总数达 **10 类**；
   - 动态 NF 函数值的位置调用接入共享 `declaration_inputs` 准备器（删除合成 HIR 列表分支，`68a9f409`）；停止对编译期被调函数未观察到的依赖实参做越序投机求值（`688998e5`）；并将无生产调用者的旧 `gradual` 与 `type_computations::Session`（共 `2,338` 行）整体移出 `elaboration/src/` 迁入 `elaboration/test_support/`。
4. **编译期 VM 可调用句柄隔离、循环出口恢复、分期实例化统一与共享 `DeclarationTheory`**（17 笔提交 + 2 笔测试迁移：`59b5e89f`、`65015814`、`3567aefe`、`f25a84f2`、`c01ed925`、`6e9ec513`、`0a4f5ba1`、`59d8dc6c`、`9e2dbb06`、`70a458e1`、`36773353`、`0626c27b`、`dc6cf544`、`04d51589`、`a2902b46`、`9902ab60`、`f82c1db6`、`19acb37a`、`2797e5f6`）：
   - 隔离跨 VM 共享 `CodeSession` 主体缓存与每台 VM 私有的可调用准入权（`f25a84f2`）；统一无主体的普通输入帧准入 `validate_input_frame` 与 `nir::callable_source::Callables`；将 `materialization` 的分期操作白名单替换为单一源码 VM 路径（`59d8dc6c`）并在 `iir` 原子发布准备结果（`9e2dbb06`）；在 `comptime_compiler` 新增 `LoopRegion` 支持从受检类型输入片段恢复外层词法循环 `break`/`continue`（`9902ab60`）；并在 `DeclarationSnapshot` 中独立缓存不可变包级类型理论 `ptc::DeclarationTheory`（`2797e5f6`）。
5. **`PTC` 行感知同余议程、可逆等价类成员环与 `program_verification` 借用布局显式帧**（5 笔提交：`20399e6f`、`e315ceb0`、`daae6707`、`61acd615`、`97918570`）：
   - 消除项目录含 `Computation`/`ErrorResult` 时退回全局 `O(N^2)` 结构对扫描的退化路径（`e315ceb0`），以单数组可逆循环链表 `Classes::ordered_members` 取代全目录成员扫描（`daae6707`），在仅新增 `IntLe` 时复用类型理论闭包摘要（`20399e6f`）；并将 `memory.rs` 的递归借用布局遍历拆为显式游标帧 `memory/borrowed_layout.rs`（`61acd615`）。

### 1.2 全仓 28 个活动 Rust Crate、6 大内置包与 `eco/` 精确代码量盘点（`2797e5f6` 已提交树）

| 模块 / 目录 | `src/` 行数 | `tests/` 行数 | 合计行数 | 相对上期午报 (`c127b11a`) 净变化与结构事实 |
|---|---:|---:|---:|---|
| `luna` | `29,506` | `306,893` | `336,399` | `src/` `-18` 行（删除 `implementation_world.rs`，新增 `invocation/scope.rs` 与 `luna lsp` 分发），`tests/` **`+2,805` 行**；**全仓唯一二进制入口** |
| `elaboration` | `120,012` | `12,121` | `132,133` | `src/` 净增 `+684` 行（实际迁出 `2,338` 行旧模型至 `test_support/`，新增 `+3,022` 行生产代码：`type_data.rs`、3 类新 `RegionFrame`、`open_functions/*`、`source_closure.rs` 等；另有 `examples/` `431` 行 + `test_support/` `2,338` 行） |
| `comptime_interpretor` | `74,925` | `12,831` | `87,756` | `src/` `+816` 行（按 AST 项边界拆分为**非测试生产代码 `38,035` 行 `+416`、`src/` 测试代码 `36,890` 行 `+400`**；另有 `benches/` `1,722` 行） |
| `program_verification` | `72,502` | `741` | `73,243` | `src/` `+182` 行；新增显式游标帧模块 `memory/borrowed_layout.rs`（`496` 行） |
| `nir` | `33,425` | `27,389` | `60,814` | `src/` 净增 **`+1,045` 行**；新增 `described_applications.rs`、`refinements.rs`、`callable_source.rs` 与 `contracts/input_frame.rs` |
| `type_resolution` | `17,012` | `18,830` | `35,842` | `src/` `+174` 行；`DeclarationSnapshot` 独立缓存 `OnceLock<DeclarationTheory>` 与 `OnceLock<Arc<DeclarationMetadata>>` |
| `ptc` | `13,666` | `6,279` | `19,945` | `src/` 净增 **`+563` 行**、`tests/` `+68` 行；新增 `declaration_theory.rs`、`theory_state/members.rs` 及行感知 `congruence::Agenda` |
| `iir` | `11,604` | `3,934` | `15,538` | `src/` `+25` 行、`tests/` `+181` 行；`staging/preparation.rs` 原子发布受检分期输入 |
| `parse` | `10,570` | `3,212` | `13,782` | `src/` `+3` 行、`tests/` `+103` 行；修复连续前缀属性 `^attr1 ^attr2` 表达式边界（`8f47100a`） |
| `fmt` | `12,545` | `1,047` | `13,592` | `src/` `-18` 行、`tests/` `-385` 行；退役独立 `flurryfmt` 二进制，进程契约测试迁入 `luna`（`65e8e1a0`） |
| `verification_core` | `7,260` | `4,599` | `11,859` | 本区间零代码改动 |
| `hir` | `6,097` | `4,736` | `10,833` | 本区间零代码改动 |
| `materialization` | `9,560` | `1,186` | `10,746` | `src/` `+224` 行；分期求值统一路由至源码 VM（`59d8dc6c`），保留可调用实例与方法契约（`0a4f5ba1`、`dc6cf544`） |
| `anar` | `7,692` | `521` | `8,213` | `src/` `+90` 行、`tests/` `-64` 行；移除 `[[bin]]` 独立可执行文件，转为由 `luna lsp` 调用的内部库（`403dcc22`） |
| `ast_lowering` | `7,791` | `0` | `7,791` | 本区间零代码改动；`NodeKind::LiftType` 仍在 `expr.rs:1151-1154` 报不支持诊断 |
| `comptime_compiler` | `5,433` | `1,190` | `6,623` | `src/` `+75` 行；新增 `Op::TypeIdentity`、`Op::{BreakEnclosing, ContinueEnclosing}` 与 `LoopRegion`；仍含 3 处 `Arc<Expr>` |
| `resolve` / `comptime_runtime` / `ast` / `lex` / `query` / `intrinsic` / `comptime_executor` / `diagnostic` / `middle` / `symbol` / `interface` / `vfs` | `14,807` | `5,545` | `20,352` | 其余 12 个基础 crate 零代码行变动（`middle/src` 仍为 `357` 行单查询） |
| **Rust 28 Crate 合计** | **`454,407`** | **`411,454`** | **`865,861`** | 较 `c127b11a`（`859,020` 行）净增 **`+6,841` 行**（另含 `benches/` `1,816` 行 + `examples/`/`test_support/` `2,880` 行共 `870,557` 行） |
| **内置包 `library/` (6 包)** | **65 文件** | — | **`5,642`** | `meta` 25 文件 `2,874` 行、`builtin` 21 文件 **`2,274` 行**（`+1`：绑定 `Any`）、**`std` 9 文件 `392` 行**（`+52`：`Parse` 与变参 `println`）、`build` 5 文件 `74` 行、`attrs` 4 文件 `26` 行、`verification` 1 文件 `2` 行 |
| **编辑器生态 `eco/`** | **29 文件** | — | **`5,415` *(手写)*** | `vscode-flurry` `+26` 行（改调 `luna lsp`）；另含未变动的 Tree-sitter 生成文件 `1,543,542` 行 |

### 1.3 十二维核心契约跨期对照记分卡（`11-17` 午 `c127b11a` → `11-18` 晚 `2797e5f6`）

| 维度 | `11-17` 午 (`c127b11a`) 基线状态 | `11-18` 晚 (`2797e5f6`) 实测状态与区间演进 |
|---|---|---|
| **`D01` 字节码与编译期执行** | 主体收束至 `Body` 阶段；`cleanup`/`effect`/`depth != 0` 门控；3 处 `Arc<Expr>` | **字节码新增 `Op::TypeIdentity` 与受检输入片段跨外层循环 `LoopRegion` 的 `BreakEnclosing`/`ContinueEnclosing` 恢复（`9902ab60`）；`materialization` 分期计算取消白名单统一走源码 VM（`59d8dc6c`）；但 `bytecode_invocation_available`（`bytecode.rs:808-813`）及 `depth != 0`（`L881`）门控与 3 处 `Arc<Expr>` 未变** |
| **`D02` 跨调用世界与缓存** | 源码调用借用原包保留 `CodeSession`；跨 VM 闭包缓存未隔离本地句柄；每次新建 `Interpreter` | **修复热 `CodeSession` 跨 VM 混用本地可调用准入权的漏洞（`f25a84f2`）；`DeclarationSnapshot` 独立缓存包级 `DeclarationTheory` 与实现目录并跨入口/资源/键绑定复用（`2797e5f6`）；共享无主体 `Callables` 目录（`0626c27b`）。每次调用仍新建 `Interpreter`，源码注册表仍要求完整 `Function`，`elaboration` 中 `luna::memoization::Invocation` 仍无调用者** |
| **`D03` 源码—VM 交织挂起** | 7 类 `RegionFrame`；普通调用依赖缺口会越序投机求值；5 处 `#[ignore]` | **`RegionFrame` 扩至 10 类（新增 `Unary`、`Arithmetic`、`CallableApplication`）；停止对编译期被调函数未观察实参的越序投机执行并明确报缺继续点诊断（`688998e5`）；旧 `type_computations::Session` 移入 `test_support`（`889c500c`）。但 `Region` 仍同步借用 `Checker` + HIR，通用源码—VM 挂起恢复未接通，显式标记的 `#[ignore]` 用例由 5 项增至 11 项（新增 5 项恢复边界正例 + 1 项库 `Splice` 缺口）** |
| **`D04` 公开可调用输入接口** | 动态 NF 调用独立合成 HIR 列表，具名供应报 `positional elements` | **动态 NF 位置调用（含固定元组包与混合展开）迁入共享 `declaration_inputs` 准备器，删除合成 HIR 列表（`68a9f409`）；但 `Term::NormalFormFunction` 仍不携带公开入口名，动态 NF 具名供应 `F<.Es = Es>` 现于 `clause_inputs.rs:71` 报 `"unknown named normal-form argument"`** |
| **`D05` NF 头身份与值准入** | `BuiltinCallable`、`Role`、`NormalFormArgument` 仍在；不透明 NF 无具体值 | **新增面向渐进类型描述的闭合 NF 描述应用 `DescribedApplication`（保留头身份与私有描述槽模板 `DataArgument`，`c02f4638`）；但非 `Type` 结果的动态 NF 仍报未实现（`dynamic_inputs.rs:44`），`BuiltinCallable`、`Role` 与 10 变体 `NormalFormArgument` 仍在，用户 `Role::Opaque` NF 头仍无具体值构造/准入路径** |
| **`D06` `TypeCore` / `EnvironmentPlan`** | 仅 `IIR` 两处闭合空代入 `TypeRef`；无 `EnvironmentPlan` | **本区间无变动：`TypeRef` 仍仅在 `iir` 两处绑定零洞闭合类型，`elaboration` / `type_resolution` / `ptc` 零引用，全仓无 `EnvironmentPlan` 定义** |
| **`D07` `lift` 运行时依赖类型** | `ast_lowering/src/expr.rs:1151-1154` 报不支持节点 | **本区间无变动：`NodeKind::LiftType` 仍在 `ast_lowering` 降为 `ExprKind::Invalid`，`hir` 及下游无语义实现** |
| **`D08` 符号位宽 `BitVec<n>`** | 开放泛型签名拒绝抽象宽度 | **检查位置随类型数据重构迁至 `elaboration/src/program/type_data.rs:314`，行为未变：开放泛型签名位置抽象位宽 `BitVec<n>` 仍报不支持错误** |
| **`D09` PTC 命题约束求解** | 含行项时退回全局 `O(N^2)` 扫描；成员观察扫全表；遇 `Trait` 无模型见证 | **行节点及其结构父项并入 `congruence::Agenda` 消除无关结构对全局重扫（`e315ceb0`）；`Classes` 新增可回退循环链表 `ordered_members`（`daae6707`）；仅增 `IntLe` 时复用类型理论闭包摘要（`20399e6f`）；证书共享不可变 `Arc` 构造子集（`2797e5f6`）。但非整数变更时 `trait_truths`/`kinds` 与行配对仍重查，Tseitin 辅变量未入主 `Trail`，`model_search.rs:20` 遇 `Atom::Trait` 仍返回 `None`** |
| **`D10` 按需增量 Query** | `middle::Db` 仅 `hir_package` 单一查询 | **本区间无变动：`middle/src/queries.rs` 仍仅登记包级 `hir_package` 唯一查询** |
| **`D11` CMTT、模板、ABI 与工具链** | 存在 `anar`/`flurryfmt` 独立二进制偏离；多项元编程能力未实现 | **退役 `anar` 与 `flurryfmt` 独立二进制，统一为 `luna lsp` 与 `luna fmt` 单二进制入口（`403dcc22`、`65e8e1a0`）；修复投影编译期可调用字段在接收者 `Splice` 前的源域观察（`30d62729`）与连续前缀属性解析边界（`8f47100a`）。普通 `comptime` 参数异构 `Splice`、默认策略 `derive`、多体/延迟函数模板、`^attrs.abi(.c)` 编译降码与宏语义展开仍未实现** |
| **`D12` 六大内置包与渐进格式化** | `FormatPlan.parse` 已入库，但缺 `Any` 描述与变参 `println` | **里程碑突破：绑定 `builtin.Any`（`816299fd`），接通 `std.fmt.Parse(format)` 与公开异构变参 `println(comptime format: str, ...varargs: defer std.fmt.Parse(format))` 并通过 O0/O3 原生验收（`c02f4638`、`472a9581`）。剩余边界：`print`/`eprint`/`eprintln` 仍为单文本签名，不支持宽度/精度/命名占位符，无浮点/`char`/`str` `Display`，小写值级 `any` 未绑定，运行时 `str` 来源仍在 `memory.rs:626` 与 `borrowed_layout.rs:87` 拦截，无 `String`/分配器** |

---

## 2. 编译期虚拟机（Comptime VM）、共享声明理论、可调用所有权与分期物化取证

### 2.1 可调用所有权隔离、无主体输入帧准入与共享包级 `DeclarationTheory`

围绕编译期执行的安全性与跨调用准备开销，本区间完成了四项底层收口：

1. **共享 `CodeSession` 代码缓存与 VM 本地可调用句柄严格隔离（`f25a84f2`、`c01ed925`）**：
   - 修复了此前两台 `IIR` VM 共用热 `CodeSession` 时，因缓存完整 `Arc<Closure>` 而使第二台 VM 误将第一台 VM 的外部可调用句柄当作本地已准入值接纳的权限混淆漏洞；
   - 现在跨 VM 代码缓存仅保存不可变已特化函数体代码，可调用句柄按每台 VM 独立创建并计费校验本地签名与参数绑定；同时值复制与检查点（`c01ed925`）保留不可变命名函数实例身份而不授予跨 VM 所有权。

2. **无主体的输入帧准入与单源 `Callables` 目录（`70a458e1`、`36773353`、`0626c27b`）**：
   - 新增 `compiler/nir/src/contracts/input_frame.rs`（`134` 行）与 `compiler/nir/src/callable_source.rs`（`215` 行）：通过借用声明视图校验参数身份唯一性、元数与默认值作用域可见性（`CallableProgram::validate_input_frame`），无需访问可执行函数体即可覆盖普通函数、无主体 trait 方法契约与非可执行 quote 模板；
   - 阶段检查、源码解释器与 `CodeSession` 共享同一份精确绑定源包的 `Callables` 位置目录，且 `PreparedRequired` 的类型与值调用统一复用与 CLI 相同的宿主请求驱动协议（`0626c27b`）。

3. **`DeclarationSnapshot` 独立缓存包级 `DeclarationTheory` 与包作用域定义证明（`19acb37a`、`f82c1db6`、`2797e5f6`）**：
   - `compiler/type_resolution/src/dispatch/catalog.rs:11-47` 将 `DeclarationSnapshot` 拆分为两个互不耦合的惰性单元：`theory: OnceLock<DeclarationTheory>`（验证并保存名义构造子、NF 同余头、`Tuple` 头与 `List` 候选提示集合，均以 `Arc<BTreeSet<DeclarationId>>` 跨证明证书零拷贝共享）与 `metadata: OnceLock<Arc<DeclarationMetadata>>`（实现索引与声明目录）；
   - 显式调用、资源协议、键相等/哈希绑定、`luna::memoization::Invocation` 与分期调用均从该快照派生独立的词法证明上下文，不再重复全包校验构造子元数据；`19acb37a` 使显式调用中的结构体/枚举/newtype 生成器共享源包声明查询并在包级理论（排除调用局部临时前提）下验证生成的具体定义；`f82c1db6` 则将耗尽或畸形的求解器查询统一作为消费表达式处的执行错误传播，消除了将查询失败误判为逻辑不相等的分支。

4. **受检类型输入片段恢复外层词法循环退出与分期 VM 路径统一（`9902ab60`、`59d8dc6c`、`9e2dbb06`）**：
   - `compiler/comptime_compiler/src/lib.rs:489-550, 1349-1356` 新增 `Op::BreakEnclosing(LocalId)`、`Op::ContinueEnclosing(LocalId)`、`Program.loop_regions: BTreeMap<(LocalId, usize), LoopRegion>` 与 `compile_lexical_expression`：当包内循环中的受检类型输入计划挂起并由片段完成时，VM 先恢复调用方局部写入再精确跳回外层循环的 `start`/`end` 与作用域深度；
   - `compiler/materialization/src/staged.rs:34-88`（`complete_staged_input`）删除了原先只识别部分表达式形状的分期操作白名单，对已完成静态数据做有界校验复制，对其余一切计算统一交由源码 VM 执行；`compiler/iir/src/staging/preparation.rs`（`9e2dbb06`）改为先完整预检替换与存活残余再一次性写入调用方 IR，防止预算失败留下半改写 AST。

### 2.2 仍未解除的 VM 双引擎门控、完整函数注册依赖与缓存边界

- **字节码总门控与嵌套深度限制未变**：`compiler/comptime_interpretor/src/bytecode.rs:808-813` 的 `bytecode_invocation_available` 仍要求 `self.comptime_only && self.bytecode_enabled && self.cleanup_schedule.is_none() && self.effect_state.environment.is_empty()`，且 `bytecode.rs:881` 仍保留 `depth != 0` 限制；
- **3 处 `Arc<Expr>` 语法树载体仍在**：位于 `comptime_compiler/src/closures.rs:10`、`src/lib.rs:171` 与 `src/lib.rs:442`；
- **完整受检 `nir::Function` 前置要求与单次 `Interpreter` 构造未变**：`nir::program::Package.functions` 与 VM 函数表仍只接收已完成主体检查的 `Function`（诊断位置仍取自 `f.body.source`）；每次调用仍新建 `Interpreter`，且 `luna::memoization::Invocation` 在 `compiler/elaboration/` 中仍无生产调用者。

---

## 3. 渐进类型描述（`Any` / `Refined`）、10 类源码检查帧与 `NormalForm` 深度取证

### 3.1 `builtin.Any`、受检类型描述图与生产者返回头观察的实现机制（`816299fd`..`ee1958a0`）

本区间最核心的语言特性闭环，是在不破坏 `Term` 类型身份等式与不引入运行时动态装箱（`Any` 无统一运行时表示）的前提下，打通了编译期渐进类型描述的生产、容器传递、细化约束与调用点逐项准入：

1. **三层类型数据与类型身份分离**：
   - **`NIR` 层**：`compiler/nir/src/program.rs:163-175` 新增 `DescriptionLiteral::{Any, Refined(Refinement), Application(DescribedApplication)}`；`nir/src/refinements.rs`（`224` 行）以世界专属句柄 `Refinements(Arc<Vec<Published>>, Arc<()>)` 管理绑定在独立 `Itself` 主体 binder 上的闭合 `TypePredicate` 链并保留底层构造头可见性；`nir/src/described_applications.rs`（`330` 行）以 `DataArgument { template: Term, fields: Vec<DescriptionLiteral> }` 将普通编译期聚合实参（如 `meta.List<Type>`）中的描述出现抽象为私有 `Bound` 槽位（绝不进入 `PTC` 等式），并在匹配具体类型实参时重代回原模板核验完整规范重构；
   - **`VM` 层**：`comptime_interpretor/src/lib.rs:182, 2380-2407` 将 `Value::Description(DescriptionLiteral)` 与 `Value::Type(Term)` 分开存储；数据转发操作（常量、函数入参/返回、`meta.List<Type>` 元素、用户结构体字段）走 `type_data`，而需要具体类型身份的操作（类型相等比较、名义字段存储布局、`Op::TypeIdentity`）走 `type_identity_term` 并显式拒绝未具体化的描述；
   - **`Elaboration` 层**：`compiler/elaboration/src/program/type_data.rs:8-78` 区分 `CompletedType::{Identity, Description}`（`completed_type` 保留数据，普通类型注解 `type_expr` 要求具体身份），并通过 `aliases.rs` 支持透明别名保真转发描述与按声明/实参/捕获去重生成式身份。

2. **开放定义返回头静态保证与调用点变参/具名包逐项准入**：
   - 当开放函数对 `...varargs: defer Producer(...)` 执行 `varargs'tuple_enumerate` 时，`open_functions/inline_evidence.rs:5-37` 调用 `result_head::guarantees`（`required/prepared/result_head.rs:10-120`），在不执行未知输入生产者的前提下，用有界工作栈遍历被调编译期函数及直接转发调用的全部非发散返回路径（含词法 `return`），证明每一条正常返回路径均构造 `Tuple` 头，否则在定义期报错 `"tuple_enumerate requires a tuple head on every normal return of the type producer"`；而循环体内的 `inline if value'type :- Display` 则由 `describe_inline_trait_guard`（`inline_evidence.rs:38-94`）在分支作用域内局部假设并弹出；
   - 在调用点 `println(fmt, a, b)` 或 `println(fmt, .varargs = (a, b))` 处，`open_functions/annotations.rs:248-266` 对每个实参表达式仅检查并求值一次，再由 `refinements.rs:60-127`（`check_description`）核对 `Tuple` 头与字段数量，并在调用方自身的 trait 世界中逐字段独立实例化和证明 `Itself :- Display`（两个 `Any` 槽位可分别接纳 `u32`、`bool` 或用户结构体，互不合并类型）。

3. **渐进类型描述当前仍明确的七处设计—实现边界**：
   - **值级渐进描述 `any` 尚未提供**：正式规范 `docs/type/comptime-gradual-dependent-type.md:7, 27` 同时定义了类型描述 `Any` 与任意编译期值描述小写 `any`；当前 `library/builtin/primitives.fl` 仅绑定了大写 `Any: Type`，全库与编译器尚无小写 `any` 绑定与值描述通道；
   - **构造描述与细化谓词尚不支持捕获外层开放参数**：`DescribedApplication::new`（`described_applications.rs:167-170`）拒绝含刚性外层参数的模板（`"description application captures an outer parameter"`），`Refinements::publish`（`refinements.rs:172-177`）拒绝引用 `Itself` 之外自由参数的细化要求，且下游 NF 参数域不能依赖前序含描述槽位（`input_bindings.rs:124-136`）；
   - **描述上的可执行程序细化谓词未支持**：当基类型为 `CompletedType::Description` 时，`refinements.rs:30-35` 仅允许纯类型/Trait 命题提取，拒绝一般编译期布尔函数谓词；
   - **返回头观察不支持递归、间接调用或局部变量中转**：`result_head.rs:41-49, 108-116` 遇到递归环、闭包/Trait 方法间接调用或经局部变量返回的 `Type` 时保守返回 `Ok(false)`；
   - **渐进返回类型要求调用方提供显式目标上下文**：无预期返回目标的 `-> Any` 调用在 `open_functions.rs:7201-7203` 报错 `"gradual result requires a concrete delivery domain; no result context was supplied"`；
   - **带可选子句或非 `Type` 值子句的类型别名仍走 `Term` 身份路径**（`aliases.rs:194-205`），且 CMTT 代码注解拒绝 `Any`（`cmtt.rs:197`）；
   - **冻结常量列表编码 `encode_admitted_list` 与跨包元数据 `wire.rs` 仍仅编码具体 `Term`**，尚未支持跨包序列化含 `DescriptionLiteral` 的值。

### 3.2 源码检查区域扩至 10 类帧、停止越序投机求值与 11 项 `#[ignore]` 盘点

1. **10 类 `RegionFrame` 与已退役的 `2,338` 行旧模型**：
   - `compiler/elaboration/src/program/block_regions/driver.rs:144-157` 在午报 7 类帧基础上新增 `Unary`（`a10c82c5`：`-` 与 `not` 协议探测与上下文检查）、`Arithmetic`（`f0abe655`：`+ - * / %` 原生/Trait 右操作数探测与对等搜索）及 `CallableApplication`（`f4002dbb`：直接编译期函数子句应用与实例完成），使显式帧覆盖达 **10 类**；
   - `abf6398e` 与 `889c500c` 将无生产消费者的旧 `gradual.rs`（`599` 行）与 `type_computations/{mod,demand,execution}.rs`（`1,739` 行）移入 `compiler/elaboration/test_support/` 并取消公开导出，清理了生产模块中的孤立调度模型。

2. **停止未观察调用依赖的越序投机执行（`688998e5`）与仍未接通的源码挂起边界**：
   - 此前当编译期调用的某个前序类型/值依赖实参无法静态观察身份时，`dependent_inputs` 会旁路启动一次独立的 `freeze_dependency_input` 投机求值，导致副作用越序执行甚至在未执行的 `return` 之后运行生产者；`688998e5` 在 `dependent_inputs/tasks.rs:608-619`（`complete_unobserved_call_input`）截断了该编译期越序求值，改为明确报 `"dependent call input needs its original comptime invocation; source execution continuation is not yet implemented"`；
   - 与此同时，`Region<'b, 'h>` 仍在 `Checker::drive_check_region`（`driver.rs:521-541`）中同步借用 `&mut Checker` 与 HIR 引用，普通函数/方法调用、构造、投影、循环、闭包、列表/元组/对象字面量、左值与错误处理等表达式仍走同步递归适配器，`check_source_function` 与 `PreparedRequired` 仍要求先生成完整 `nir::Function` 主体，且 `dynamic_instances.rs:418-426` 仍直接拦截依赖调用期子句输入的可调用签名。
   - 全仓 `#[ignore]` 属性从午报的 5 处增至 **11 处**（全部位于 `compiler/luna/tests/`，生产代码 `0` 处）：除保留原有的 5 项外，新增的 6 项均为本轮精确剥离并固化断言的未完成正例——包括 `type_input_execution_order.rs:66, 94, 122`（3 项调用期 `Type` 恢复与求值次序/提前 `return` 保持）、`normal_input_plans.rs:133`（动态 NF 计算包内 `Type` 响应）、`ordinary_input_identity.rs:134`（未知前缀默认值原激活帧执行）以及 `cmtt_methods.rs:231`（`builtin` 尚无运行时可调用类型 `Splice` 实现）。

### 3.3 动态 NF 位置输入合流（`68a9f409`）与公开可调用接口现存缺口

- **位置动态 NF 输入已并入共享准备器**：新增 `compiler/elaboration/src/program/normal/dynamic_inputs.rs`（`152` 行）与 `declaration_inputs/interface.rs`（`155` 行），高阶/局部变量 NF 头的位置调用、固定元组展开包与混合列表展开现统一走 `planned_positional_inputs`，先将 `callee` 保存在临时局部变量中再按源码顺序执行输入生产者，彻底删除了旧实现临时拼装 HIR 列表的分支；
- **动态具名供应仍因类型擦除入口名而失败**：由于 `Term::NormalFormFunction(signature, collector)` 与 wire tag `35` 仍不携带公开参数名或默认提供者，`Interface::positional`（`interface.rs:18-40`）生成的路由条目全部为 `name: None`；因此动态高阶具名调用 `F<.Es = Es>` 或 `factory<.Items = items>` 现于 `compiler/elaboration/src/program/clause_inputs.rs:71` 报错 `"unknown named normal-form argument"`（取代了旧 `normal.rs:573` 文案，但具名动态接口传输缺口本身仍未闭合）；
- **其余 NF 结构边界未变**：动态 NF 调用对非 `Type` 返回域在 `dynamic_inputs.rs:41-45` 明确报 `"non-Type normal-form results are not implemented"`；`nir/src/normal_forms.rs:16, 65` 的 `BuiltinCallable::{List, Tuple}`、`Role::{Opaque, Tuple, TypeList}` 与 `nir/src/program.rs:362` 的 10 变体 `NormalFormArgument` 仍在；含未知局部域的开放声明 NF 仍走 `open_functions.rs` 独立描述分支；用户自定义 `Role::Opaque` NF 头仍无具体编译期值构造与准入路径。

---

## 4. `PTC` 求解器增量化、`program_verification` 借用布局帧与运行时依赖类型取证

### 4.1 `PTC` 同余议程行依赖、可逆类成员环与闭包复用落地（`20399e6f`、`e315ceb0`、`daae6707`）

针对午报指出的“出现行类型即退回全局 `O(N^2)` 扫描”与“成员观察全目录线性扫描”两处瓶颈，`compiler/ptc`（`src/` `+563` 行）在本区间落地了三项实质性改进：

1. **行节点并入 `congruence::Agenda`，消除无关结构对全量扫描（`e315ceb0`）**：
   - `compiler/ptc/src/congruence.rs:31-81` 在 `Agenda` 中记录所有 `Term::Computation` 与 `Term::ErrorResult` 节点索引 `rows: Vec<usize>`；每轮 `refresh` 仅将行节点、代表元发生变化的节点及其祖先结构父项标为 `dirty`，使大量无关指针/名义/函数结构对保持休眠，移除了扩展检查路径上的全局两两扫描回退；
2. **可回退等价类循环链表 `Classes::ordered_members`（`daae6707`）**：
   - `compiler/ptc/src/theory_state.rs:16-74` 与 `theory_state/members.rs:5-34` 在并查集中维护单数组循环链表 `next: Vec<usize>`：合并两根时仅做一次 `next.swap(a, b)`，回跳时逆序执行同一交换即可精确拆分；
   - 错误行视图、效应行视图、闭合尾部检查、构造子不等观察与 `kinds` 一致性检查（`ptc/src/lib.rs:1615`）均改为按目标等价类大小预留预算并调用 `ordered_members`（`O(|class| log |class|)`），复杂度不再随无关类型总数增长；
3. **仅新增整数约束时复用类型理论闭包摘要（`20399e6f`）与共享构造子证书（`2797e5f6`）**：
   - `theory_state::State` 保存已成功同步的类型分类结果 `kinds`；当无新事实或仅新增 `Atom::IntLe` 文字时直接复用该类型闭包，仅对差分约束图做增量松弛（回跳或非整数事实加入时立即失效）；`ptc/src/declaration_theory.rs` 则使证明与反例证书通过 `Arc::ptr_eq` 零拷贝核验共享的包级构造子契约集。
4. **`PTC` 仍存续的四处求解与模型边界**：
   - 当加入非 `IntLe` 类型事实时，`trait_truths`（`lib.rs:1592-1608`）与 `kinds`（`lib.rs:1609-1636`）仍重新遍历全部已赋值原子，且密集行输入每轮 `refresh` 仍保守重查全部行节点；
   - Tseitin 根辅助变量仍独立于主 `Trail`，且无跨查询学习子句缓存；
   - 定宽 `BitVec` 比较（`A14`/`A15`）、独立开放错误行子集/不相交（`A17`/`A18`）与 `NotSized`（`A11`）等一般命题仍未完整覆盖；
   - **含 `Atom::Trait` 的联合模型见证盲区未变**：`compiler/ptc/src/model_search.rs:20` 与 `lib.rs:1693` 遇到任何 `Atom::Trait(_)` 仍立即返回 `None`（产生 `UnknownReason::UnvalidatedModel`）。

### 4.2 `program_verification` 借用布局显式帧（`61acd615`）与运行时 `str` 来源阻断

- **借用叶子布局遍历显式帧化（`61acd615`）与兄弟字段指针观察对齐（`97918570`）**：新增 `compiler/program_verification/src/memory/borrowed_layout.rs`（`496` 行），以显式字段/变体游标栈替代递归借用布局遍历，消除深层合法名义布局耗尽宿主调用栈的风险；同时 `97918570` 修正了不相交兄弟结构字段写入保留后置条件的指针观察回归预期；
- **运行时 `str` 内存来源（provenance）三处拦截未变**：指针专用输入布局 `memory/borrowed_layout.rs:86-88`、可调用字段检查 `memory.rs:626` 以及文本字节读取 `memory/text_regions/transfers.rs:826-835`（`"text byte read has no backing-region origin"`）依然明确拒绝缺少后备字符区域来源证据的运行时动态 `str`（编译期文本子句 `where format: str` 则因携带 `TextRegionOrigin::Static` 而合法通过）。

### 4.3 运行时依赖类型与独立 `IIR` 现状（本区间零推进）

- **`TypeCore` / `TypeRef` 与 `EnvironmentPlan`**：生产管线仍仅在 `compiler/iir/src/lib.rs:42` 与 `iir/src/template_storage.rs:10` 两处以空代入 `vec![]` 绑定闭合类型，无任何带洞运行时依赖消费，全仓无 `EnvironmentPlan` 定义；
- **`lift` 与符号位宽 `BitVec<n>`**：`NodeKind::LiftType` 仍在 `compiler/ast_lowering/src/expr.rs:1151-1154` 触发 `emit_unsupported_node`；开放泛型签名位置的抽象位宽 `BitVec<n>` 仍在 `compiler/elaboration/src/program/type_data.rs:314` 报不支持错误；
- **`iir::FunctionInstance`**：`compiler/iir/src/lib.rs:82-87` 仍直接内嵌 `nir::program::Function`。

---

## 5. `luna` 单二进制收口、`middle::Db`、CMTT、元编程与外围生态取证

### 5.1 独立二进制退役与 `luna` 单一 CLI 契约闭合（`403dcc22`、`65e8e1a0`）

上期午报第 `5.4` 节与 `S14` 记录的独立可执行文件偏离已在本区间彻底消除：
- **`403dcc22`（`luna lsp`）**：删除 `compiler/anar/src/main.rs` 与 `compiler/anar/Cargo.toml` 中的 `[[bin]]` 目标，将其入口收敛为内部库函数 `anar::cli::run` 并由 `compiler/luna/src/main.rs:23-25`（`Command::Lsp`）直接分发，同步更新 `eco/vscode-flurry/src/extension.js:218-248`（`resolveLunaBinary`）启动 `luna lsp`；
- **`65e8e1a0`（`luna fmt`）**：删除 `compiler/fmt` 中的独立 `flurryfmt` 可执行目标，统一由 `compiler/luna/src/main.rs:20-22`（`Command::Fmt` -> `fmt::run_cli`）承载格式化入口（保留 `flurryfmt.fl` 配置文件名，标准输入要求显式 `-`）；
- **全仓二进制核查**：遍历 `2797e5f6` 全部 28 个 crate 的 `Cargo.toml` 与 `src/` 目录，全仓库现仅存在 **`compiler/luna/src/main.rs` 唯一一个可执行目标**，完全符合 `docs/code-organization/packages-and-umbrella.md:47` 与 `AGENTS.md:20` 的单二进制 CLI 契约。同时需如实指出：`luna lsp` 底层 `anar` 库本身仍仅依赖至 `hir` 与 `fmt`，不具备 `elaboration` 类型推导、Trait 解析或编译期求值能力；`eco/tree-sitter-flurry/src/parser.c`（`54.7 MB` 生成 C 文件）仍保存在版本库中。

### 5.2 `middle::Db`、CMTT 跨阶段交付、函数模板、`derive`、`^attrs.abi` 与宏现状

- **本区间局部修复**：`8f47100a` 修复了连续前缀属性 `^attr1 ^attr2` 将第二个 `^` 误诊为外语异或运算符的解析边界；`30d62729` 在 `splicing.rs:186-199` 与 `interfaces.rs` 中使嵌套可调用字段投影（如 `data.callback.apply(...)`）在触发接收者 `Splice` 前先完成源域观察，并为隐式 `Splice` 选择失败附加源类型诊断附注；
- **未变动的结构性缺口**：① `compiler/middle/src/queries.rs` 仍仅有包级 `hir_package` 单一查询；② 普通运行时函数的 `comptime` 参数异构 `Splice`、直接读取未投影 `generator_data` 局部变量、未调用生成器的 `Argument::Data(None)` 抽象输入检查以及内置库运行时函数类型的 `Splice` 实现仍未打通；③ `function_templates.rs` 多主体/延迟参数相容性、`program/derivation.rs:121-123` 默认策略 `derive`、`attributes.rs:80-87` 的 `^attrs.abi(.c)` 正常编译与 LLVM C ABI 降码、泛型/函数/Trait Builder、内存布局反射以及模板宏/构造宏解析展开均保持未实现状态。

---

## 6. 六大内置包（`library/`，65 文件 `5,642` 行）与异构变参 `println` 取证

### 6.1 `std.fmt.Parse` 与异构变参 `println` 正式落地（`c02f4638`、`472a9581`）

1. **真实公开库实现（零编译器名称特判）**：
   - `library/std/fmt_impl/parse.fl:79-98` 在 `FormatPlan` 上新增 `pub pure comptime fn argument_domains(self) -> meta.List<Type>`（为每个 `{}` 槽位构造 `refines { Itself :- Display } Any`），并导出 `pub pure comptime fn Parse(format: str) -> Type`，通过具名完整列表赋值 `Tuple<.Es = domains>` 返回变参元组类型描述（遇到格式串词法错误时触发 `assumes false` 在编译期以 `ProgramContractRejected` 拒绝）；
   - `library/std/fmt_impl/arguments.fl:8-41` 将公开 `println` 升级为作者指定的目标签名：
     `pub fn println(comptime format: str, ...varargs: defer std.fmt.Parse(format)) -> !Error void`
     无花括号纯文本走 `inline if` 快速整段写出；含占位符时通过 `inline for (_, value) in varargs'tuple_enumerate` 交替调用 `write_literal<format>`（流式写出字面量字节并折叠 `{{`/`}}`）与 `inline if value'type :- Display { value.write(output.ref)!; }`，首处写入错误立即短路传播且不追加尾随换行；
   - `development/examples/host-println.fl`、`compiler/luna/tests/library_std.rs:65-118` 与 `library_std_format.rs:99-198` 已在真实六包 sysroot 及 Linux O0/O3 原生构建下验证编译期分支计算的格式串元数、异构位置实参、完整具名元组包 `.varargs = (...)`、用户自定义 `Display`、副作用顺序以及元数不匹配/缺 `Display`/非法格式串的编译期拒绝。

2. **`std` 与 `builtin.fmt` 当前仍明确的边界**：
   - **其余输出函数尚未迁至变参签名**：`arguments.fl:5, 42-60` 中的 `print`、`eprint` 与 `eprintln` 仍保持单参数 `fn(comptime text: str) -> !Error void`（不支持 `{}` 格式化），`print_value` / `println_value` 继续保留；且含花括号时 `write_literal` 在运行时逐字节重扫编译期格式串并逐字节调用 `write_byte`，尚未直接按 `FormatPlan.pieces` 区间批量块写；
   - **格式说明符与 `Display` 覆盖范围**：不支持 `{0}`、`{name}`、宽度、对齐、精度或进制说明符（`:x` 等）；`builtin/protocols/formatting/display.fl` 仅覆盖 `bool` 与 12 种有符号/无符号整数，尚无 `f16`/`bf16`/`f32`/`f64`、`char`、`str`、`Symbol` 的 `Display` 实现；
   - **宿主标准库基础设施**：因运行时 `str` 内存来源未打通，所有路径与格式文本仍限于编译期 `str`；`std` 仍无 `String`（`library/std/string/` 仅含 `README.md`）、动态容器 `Vec`、堆内存分配器、缓冲读取器/`Stdin` 及非 `x86_64-linux` 平台支持；完整 sysroot 烟雾阻塞项中的格式化 `Any` 已解除，但 `panic`、`String`、通用集合与分配器仍待实现。

### 6.2 全库 81 处 `'builtin` 集中绑定核查

在 `2797e5f6` 全部 **65 个已提交 `.fl` 文件**中，原始 `'builtin` 出现次数从 80 处增至 **81 处**（唯一新增为 `library/builtin/primitives.fl:6` 的 `pub const Any: Type = .Any'builtin;`）：全部 81 处严格收敛于 `builtin`（34 处，3 文件）、`meta`（44 处，5 文件）与 `build`（3 处，1 文件）共 9 个集中绑定文件中，**56 个业务与协议实现文件（含 `std`、`attrs`、`verification` 全部文件）继续保持 `0` 处裸 `'builtin`**，省略显式类型签名的绑定仍仅剩 `builtin/bindings.fl:6-7` 两处文本操作。

---

## 7. 区间 52 笔提交台账、工作区在研现场核查、`S01`–`S14` 合规矩阵与晚间定性结论

### 7.1 `c127b11a..2797e5f6` 区间 52 笔提交分类技术台账

| 主题域 | 代表性提交（共 52 笔） | 实际交付的编译/库/工具行为变化 | 明确未解除的边界 |
|---|---|---|---|
| **渐进类型描述与异构变参 `println`（11 笔）** | `0efb3c81`、`627ab804`、`79e3d971`、`816299fd`、`de9ee80d`、`25f6c1b9`、`50d044a3`、`c1fff960`、`c02f4638`、`ee1958a0`、`472a9581` | 绑定 `builtin.Any`；实现 `DescriptionLiteral`、`Refinements`、`DescribedApplication` 与返回头静态验证 `result_head`；交付 `std.fmt.Parse(format)` 与变参 `println` 原生 O0/O3 输出 | 无小写值级 `any`；描述不支持捕获外层参数或可执行谓词；`print`/`eprintln` 未变参化；无格式说明符与浮点/`str` `Display` |
| **CLI 单二进制统一（4 笔）** | `403dcc22`、`65e8e1a0`、`59b5e89f`、`8f47100a` | 退役 `anar` 与 `flurryfmt` 独立二进制，合并为 `luna lsp` 与 `luna fmt`；VS Code 插件改调 `luna`；修复连续属性前缀解析与完整 sysroot 数学宿主测试 | `luna lsp` 仍仅覆盖语法与 HIR 阶段（无类型/编译期感知）；`tree-sitter` 仍跟踪 `54.7 MB` 生成 `parser.c` |
| **`elaboration` 帧扩展、动态 NF 与模型退役（15 笔）** | `68a9f409`、`30d62729`、`889c500c`、`abf6398e`、`b2685a35`、`aa6eccab`、`f0abe655`、`38f79806`、`f4002dbb`、`a10c82c5`、`688998e5`、`f462bd81`、`4aae5d09`、`4a227ce0` | `RegionFrame` 扩至 10 类（含一元、算术、可调用子句）；动态 NF 位置输入接入 `declaration_inputs`；停止编译期调用依赖越序投机执行；`2,338` 行旧模型迁入 `test_support`；按身份闭合 required 源码依赖 | 源码 `Region` 仍同步借用 `Checker` 与 HIR，通用调用期 `Type` 恢复未接通（`#[ignore]` 增至 11 项）；动态 NF 具名供应仍报未知具名参数 |
| **VM 可调用隔离、循环恢复与共享 `DeclarationTheory`（17 笔）** | `3567aefe`、`65015814`、`f25a84f2`、`c01ed925`、`6e9ec513`、`0a4f5ba1`、`59d8dc6c`、`9e2dbb06`、`70a458e1`、`36773353`、`0626c27b`、`dc6cf544`、`04d51589`、`a2902b46`、`9902ab60`、`f82c1db6`、`19acb37a`、`2797e5f6` | 隔离热缓存可调用本地所有权；共享无主体输入帧准入与 `Callables` 目录；`materialization` 分期计算统一走源码 VM 并原子发布；支持类型输入片段恢复外层循环退出；跨调用作用域共享 `DeclarationTheory` | `cleanup`/`effect`/`depth != 0` 字节码门控与 3 处 `Arc<Expr>` 未变；注册表仍要求完整 `Function`；每次调用仍新建 `Interpreter` |
| **`PTC` 行议程/成员环与布局显式帧（5 笔）** | `20399e6f`、`e315ceb0`、`daae6707`、`61acd615`、`97918570` | 行节点纳入 `congruence::Agenda`；并查集新增可回退循环成员环 `ordered_members`；整数扩展复用类型闭包；`memory/borrowed_layout.rs` 显式帧化借用布局遍历 | 含 `Atom::Trait` 时 `model_search.rs:20` 仍返回 `None`；非整数变更时 `trait_truths`/`kinds` 仍重扫；运行时 `str` 来源仍硬报错 |

### 7.2 当前工作区未提交现场核查（严格只读保护）

截至评估时刻，工作区在已提交 `2797e5f6` 之上存在 **10 个已跟踪文件的未提交改动**与 **14 个未跟踪文件**（均未计入第 1–6 章已提交基线统计，现场完好保留）：
1. **并发在研的 required 捕获拆分改动**：已修改 `compiler/elaboration/src/program/{required.rs, required/dependencies.rs, required/scope.rs, required/source_closure.rs}` 与 `development/elaboration-state-and-publication.md`，并新增未跟踪文件 `compiler/elaboration/src/program/required/capture.rs`（`243` 行）；
2. **延续性的文档、资源微调与夹具**：`docs/comptime/attribute.md`（`+4` 行）、`docs/functions/calls-and-returns.md`（`+1/-1` 行）、`library/README.md`（`+495/-194` 行）、`compiler/program_verification/src/moves/effects.rs`（`+32/-12` 行）、`compiler/luna/tests/open_functions.rs`（`+1/-4` 行），以及未跟踪的 `development/repros/iterator-{nested-take-while-chain,temporary-receiver}.fl` 和 `ai_dev_logs/` 下的 11 份前序评估报告。

### 7.3 正式规范（`docs/`）与 `AGENTS.md` 核心语义契约逐条合规矩阵（`S01`–`S14`）

| 条款编号 | 权威设计契约（`docs/` 与 `AGENTS.md`） | `11-18` 晚合规水位 | 源码级精确核实证据与未完成边界 |
|---|---|---|---|
| **`S01`** | 无 `Option`/`Result` 枚举；原生 `?T` 与 `!E T`；双阶段同名方法通过 `runtime trait` 与 `pure comptime trait` 提供，不加 `comptime_` 前缀 | **完全合规** | 新增 `std.fmt` 格式化链路全程使用 `!Error void`、`!FormatError Self` 与 `?u8` 原生语义 |
| **`S02`** | 源码、公开接口、驱动选择器与示例统一用点分隔路径（`.`）；除 `std` 外五包 `prelude` 默认导入且自身隔离 | **完全合规** | `builtin.Any` 经 `builtin.prelude` 默认导出，`std.prelude` 保持显式导入，全库 65 个文件统一使用点路径 |
| **`S03`** | `str` 位于 `builtin`，`String` 位于 `std`；内存模块用 `mem` 命名；`math` 归入 `builtin` 并通过 `builtin.prelude` 导出 | **分层合规，`String` 与运行时 `str` 来源未完成** | `59b5e89f` 已通过完整六包 sysroot 验证 `builtin.math` 原生 O0/O3 执行；`std` 尚无 `String` 与分配器，运行时 `str` 在 `memory.rs:626` 与 `borrowed_layout.rs:87` 仍报未实现 |
| **`S04`** | 禁止在使用处直接写 `.symbol'builtin`；必须在六包集中绑定层建立具名绑定后复用 | **高度合规（56 个业务 `.fl` 零裸绑定）** | 新增 `Any` 在 `builtin/primitives.fl:6` 集中绑定；全库 81 处 `'builtin` 均位于 9 个绑定文件，仅 `builtin/bindings.fl:6-7` 两处文本操作仍省略显式类型签名 |
| **`S05`** | Normal Form 的头不展开；`Identity<T>` 不因函数体返回 `T` 就与 `T` 相等 | **头身份严格保持，自定义不透明 NF 无具体值** | `DescribedApplication` 与 `result_head` 均严格保留不透明 NF 头身份且不执行头主体；但用户自定义 `Role::Opaque` NF 头仍无具体值构造与准入通道 |
| **`S06`** | 不得为 `Tuple`、`meta.List<Type>` 设计特异语言规则；NF 参数按签名接收普通 `comptime` 值 | **动态位置输入与描述应用已走通用机制，角色与具名接口缺口仍在** | `std.fmt.Parse` 通过普通 `meta.List<Type>` 与 `Tuple<.Es = domains>` 工作，无格式器特判；但 `BuiltinCallable`、`Role`、`NormalFormArgument` 仍在，动态 NF 具名供应在 `clause_inputs.rs:71` 仍报未知具名参数，非 `Type` 动态 NF 结果报未实现 |
| **`S07`** | `Tuple` 通过集中绑定 `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;` 提供，已有完整列表时优先具名赋值 `Tuple<.Es = Es>` | **静态绑定与库调用完全合规，高阶转发仍缺入口名传输** | `library/std/fmt_impl/parse.fl:97` 直接使用规范写法 `Tuple<.Es = domains>`；仅在经高阶函数值转发后因丢失 `.Es` 入口名而受阻 |
| **`S08`** | `comptime` 没有指针，`self` 使用值引用语义；编译期执行契约统一 | **阶段指针隔离完备，分期 VM 合流，双引擎门控仍在** | `materialization` 分期计算统一接入源码 VM（`59d8dc6c`），跨 VM 热缓存隔离可调用权限（`f25a84f2`）；`cleanup`/`effect`/`depth != 0` 门控与 3 处 `Arc<Expr>` 未变 |
| **`S09`** | Elaboration 与 `comptime` 交织；按需 Query 驱动；只冻结稳定残余 | **渐进 `Type` 描述已交织，通用源码挂起与细粒度 Query 未通** | 已支持闭合 `Any`/`Refined`/`Application` 描述交付与停止越序投机求值（`688998e5`）；但源码 `Region` 与函数注册表仍要求完整 `Function` 主体，调用期 `Type` 恢复相关 8 项正例保持 `#[ignore]`，`middle::Db` 仍仅单一 `hir_package` 查询 |
| **`S10`** | 运行时依赖类型使用可 intern 带洞结构（`TypeCore` + `TypeRef`）与引用端代入（`EnvironmentPlan`）；支持符号位宽 `BitVec<n>` | **无实质推进（仅有零洞闭合消费者）** | `TypeRef` 仅在 `IIR` 两处做空代入闭合绑定，`EnvironmentPlan` 无定义，`lift` 在 `ast_lowering/src/expr.rs:1151-1154` 报不支持诊断，泛型签名在 `type_data.rs:314` 拒绝抽象位宽 `BitVec<n>` |
| **`S11`** | PTC 只处理类型命题；程序状态与资源由程序验证层负责 | **行议程、成员环与包级理论共享落地，`Trait` 见证仍缺** | `e315ceb0`、`daae6707`、`20399e6f` 与 `2797e5f6` 显著推进了查询内增量性与理论共享；但 `model_search.rs:20` 遇 `Atom::Trait` 仍返回 `None`，Tseitin 辅变量未入 `Trail`，无跨查询子句缓存 |
| **`S12`** | `IIR` 保留高级特征，不预设 SSA；各层 IR 提供确定性 Lisp S-expression `Display` | **S-expression 严格合规，独立 `IIR` 主体未拆分** | 新增 `DataArgument`、`Refinement`、`CompletedType`、`Annotation`、`DeclarationTheory`、`Classes`、`LoopRegion` 及 3 类新 `RegionFrame` 均提供确定性 S-expression `Display`；`iir::FunctionInstance` 仍包裹 `nir::program::Function` |
| **`S13`** | CMTT 分期代码、函数模板、自动派生、通用定义构造器、编译期反射、`^attrs.abi(.c)` 与构造/模板宏 | **可调用字段观察局部修复，多项高阶特性未实现** | `30d62729` 修复源可调用字段投影观察；普通 `comptime` 参数异构 `Splice`、运行时函数 `Splice`、默认策略 `derive`、延迟函数模板、泛型/函数/Trait Builder、布局反射、`^attrs.abi(.c)` 降码与宏系统仍未实现 |
| **`S14`** | `luna` 保持单二进制 CLI，统一包、工程、检查与构建入口，不另设独立 `anar` 可执行文件 | **已恢复完全合规** | `403dcc22` 与 `65e8e1a0` 分别退役独立 `anar` 与 `flurryfmt` 可执行文件，统一收归 `luna lsp` 与 `luna fmt`，全仓仅剩 `luna` 唯一二进制 |

### 7.4 横跨三周六个关键里程碑（`10-31` → `11-02` → `11-11` → `11-12` → `11-17` → `11-18`）规模对账

| 评估时间节点 | 提交基线 | 活动 Crate 数 | 独立二进制数 | Rust `src/` 行数 | Rust `tests/` 行数 | Rust 合计 (`src+tests`) | `library/` 已提交 `.fl` 文件 / 行数 |
|---|---|---:|---:|---:|---:|---:|---:|
| `2026-10-31` 晚报 | `414e2017` | 30 *(含4废弃)* | 1 (`luna`) | `365,047` | `367,376` | `732,423` | 40 文件 / `4,271` 行 |
| `2026-11-02` 晚报 | `cd892033` | 30 *(含4废弃)* | 1 (`luna`) | `383,946` | `379,329` | `763,275` | 52 文件 / `4,918` 行 |
| `2026-11-11` 晚报 | `bfe8221c` | 26 | 1 (`luna`) | `407,656` | `396,567` | `804,223` | 53 文件 / `4,969` 行 |
| `2026-11-12` 晚报 | `3fba208b` | 27 *(+`fmt`)* | 2 (`luna`,`flurryfmt`) | `433,799` | `405,238` | `839,037` | 64 文件 / `5,510` 行 |
| `2026-11-17` 午报 | `c127b11a` | 28 *(+`anar`)* | 3 (`luna`,`flurryfmt`,`anar`) | `450,562` | `408,458` | `859,020` | 65 文件 / `5,589` 行 |
| **`2026-11-18` 晚报** | **`2797e5f6`** | **28** | **1 (`luna`)** | **`454,407`** | **`411,454`** | **`865,861`** | **65 文件 / `5,642` 行** |

### 7.5 晚间终局客观定性结论

站在 `2026-11-18` 晚间 `2797e5f6` 的实测坐标上，过去 31 小时的 52 笔提交完成了两项具有标志意义的架构闭环，同时也使剩余深水区边界更加清晰聚焦：

1. **本区间确已兑现的五项标志性进展**：
   - **以完全通用的语言机制打通了异构变参 `println(comptime format: str, ...varargs: defer std.fmt.Parse(format))`**：从 `builtin.Any`、世界所有的 `Refinements`、带私有描述槽模板的 `DescribedApplication`、生产者全返回路径头验证 `result_head`，到调用方逐字段独立证明 `Itself :- Display` 与原生 O0/O3 执行，全程未给 `Parse`、`println` 或 `Tuple` 添加任何名称识别捷径；
   - **彻底修复单二进制 CLI 偏离（`S14`）**：将 `anar` 与 `flurryfmt` 两个独立二进制全部收归 `luna lsp` 与 `luna fmt`，恢复了全仓唯一 `luna` 可执行文件契约；
   - **持续剥离历史测试替身与越序旁路**：将 `2,338` 行无生产消费者的旧 `gradual` 与 `type_computations::Session` 移出生产模块，删除了 `materialization` 分期操作白名单与动态 NF 的合成 HIR 列表分支，并截断了编译期调用依赖的越序投机求值；
   - **打通包级 `DeclarationTheory` 共享与跨 VM 缓存权限隔离**：消除了热 `CodeSession` 混用跨 VM 可调用句柄的安全隐患，并使包级构造子契约在证明、反例重放与多入口调用间零拷贝复用；
   - **解除 `PTC` 含行项时的全局 `O(N^2)` 退化与全目录成员扫描**：通过行感知同余议程、可回退循环成员环与整数扩展类型闭包缓存显著收紧了求解器查询内工作量。

2. **对照 `docs/` 终局设计仍待跨越的六道核心鸿沟**：
   - **通用源码检查区域与原编译期 VM 激活帧之间的挂起/恢复尚未接通**：`Region`（现已覆盖 10 类帧）仍同步借用 `Checker` 与 HIR，函数注册表仍要求完整 `nir::Function` 主体，依赖调用期 `Type` 生产者的普通可调用签名、收集器元素域、动态计算包与未知前缀默认值正例仍处于未接通状态；
   - **公开可调用输入接口传输与渐进描述的开放扩展尚未完成**：动态高阶 NF 具名调用 `F<.Es = Es>` 仍报未知具名参数，非 `Type` 动态 NF 结果未实现，用户 `Role::Opaque` NF 头无具体值，小写值级 `any` 与捕获外层 binder 的构造/细化描述尚未支持；
   - **运行时 `str` 内存来源阻断与 `std` 动态内存底座缺失**：`memory.rs` / `borrowed_layout.rs` / `text_regions` 仍拦截运行时动态 `str`；`print`/`eprint`/`eprintln` 尚未升级为变参格式化，缺浮点/`char`/`str` `Display` 与格式说明符，`std` 尚无 `String`、`Vec` 与分配器；
   - **运行时依赖类型（带洞 `TypeRef`、`EnvironmentPlan`、`lift`、开放签名 `BitVec<n>`）与细粒度按需增量 `middle::Db` 查询仍停留在零洞/单查询基线**；
   - **`PTC` 遇到 `Atom::Trait` 时联合模型见证搜索仍直接返回 `None`（`UnvalidatedModel`）**；
   - **普通 `comptime` 参数异构 `Splice`、默认策略 `derive`、多体/延迟兼容函数模板、泛型/函数/Trait 定义构造器、布局反射、`^attrs.abi(.c)` 编译降码与构造/模板宏系统仍未实现**。
