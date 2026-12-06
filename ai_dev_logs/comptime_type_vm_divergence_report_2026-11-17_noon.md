# Flurry（`luna`）编译器与内置库实现—设计偏离度深度取证报告（2026-11-17 午报）

- **评估时间**：`2026-11-17 12:42 CST`（午间全仓取证审计）
- **评估仓库与提交基线**：`/home/fin/luna`，分支 `dev`，当前已提交 `HEAD = c127b11a`（`2026-11-17 12:26:19 +0800`，`refactor(elaboration): separate packet layout from named supplies`）。
- **对比历史基线**：
  1. 上期晚报基线 `3fba208b`（`2026-11-12 19:09:35 +0800`，`refactor(nir): share checked scalar expression construction`）—— `3fba208b..c127b11a` 区间共合入 **34 笔提交**（`265 files changed, +1,576,310 insertions, -6,157 deletions`；其中 `eco/tree-sitter-flurry/src/` 自动生成的 C 解析器与 JSON 语法表占 `+1,543,542` 行，Rust 编译器与测试净增 `+19,983` 行，`library/` 净增 `+79` 行）；
  2. 前序里程碑基线：`2026-11-11` 晚报（`bfe8221c`）、`2026-11-02` 晚报（`cd892033`）、`2026-10-31` 晚报（`414e2017`）及 `2026-10-29` 首报。
- **语义权威依据**：依次为用户已确认决定、现行正式规范 `docs/`（含 `docs/code-organization/packages-and-umbrella.md`、`docs/comptime/*`、`docs/type/*`、`docs/compilation/*`、`docs/functions/*`、`docs/grammar/syntax`）及 `AGENTS.md`。`development/` 下的核对文档（含 `audit-reply.md`、`architecture-audit.md`、`callable-input-interfaces.md`、`elaboration-state-and-publication.md`、`type-descriptions-and-admission.md`、`world-storage-and-lifetimes.md`）仅作源码事实交叉核验参考，不替代 `docs/` 语义契约。
- **报告纪律声明**：严格遵守只评估实现与设计现状、不给任何修改意见的准则；全文零改动推演、零目标蓝图铺陈，仅依据 `c127b11a` 真实代码与正式规范给出客观事实对照，并全程保持工作区只读以保护并行在研文件与历史报告。

---

## 1. 午间基线全景、34 笔提交结构分布与十二维演进记分卡

### 1.1 `3fba208b..c127b11a`（`11-12` 晚至 `11-17` 午）区间增量与子系统拆解

自 `2026-11-12` 晚报（`3fba208b`）以来，`dev` 分支合入 **34 笔提交**。剔除 Tree-sitter 自动生成产物（`1,543,542` 行）后，手写源码变更集中在五条主线：

1. **`elaboration` 源码检查区域（`Region`）与声明输入准备驱动帧化**（共 20 笔提交：`488303ff`、`a68e3087`、`c799dc9b`、`d63af106`、`3fd323ca`、`76ed6d98`、`3d3ff138`、`a61a15f7`、`c332eb23`、`1800a2bf`、`aefd82e6`、`80c42b12`、`c98a9e73`、`cf859929`、`78b2ab2b`、`2b3e7b2f`、`7b251da3`、`71981104`、`cfab85f6`、`c127b11a`）：
   - `block_regions` 从仅覆盖块与 `if` 扩展至 **7 类显式区域帧**（`Block`、`Conditional`、`When`、`Match`、`Comparison`、`Logical`、`NormalApplication`），并建立带 `poll`/`accept` 状态转移与 S-expression `Display` 的 `Region` 状态机；
   - `declaration_inputs` 将槽位检查、域依赖、收集器探测、展开包路由、望远镜所有权与完成回调统一收敛到显式准备帧，消除了开放函数中非声明 NF 头触发 `unreachable!()` 的编译器崩溃（`7b251da3`）与默认值依赖域的定义期漏检（`71981104`），并在 `c127b11a` 将固定包宽度推算与具名供应解耦。
2. **`nir` 函数声明/主体分离、无合成体契约蕴含证明与 VM 泛型主体延迟特化**（5 笔提交 + 2 笔测试世界对齐：`6895cdd7`、`115d2d9e`、`9bc7b5a2`、`9a10e7f9`、`7cabbe12`、`b4872073`、`a9f8edc1`）：
   - `nir::program::FunctionDeclaration` 与可执行 `body: Expr` 分离；`program_verification` 新增无合成函数体的 `flow::prove_implication` 并在契约继承回滚中只快照声明接口；
   - `comptime_interpretor` 在源码调用模式借用声明视图而不再复制整包或重置 `CodeSession`（`6895cdd7`），将主体代码持有收敛到激活帧 `Body` 阶段（`115d2d9e`），并以 `Value::FunctionInstance` 将泛型函数主体替换推迟至入口契约通过之后（`7cabbe12`）。
3. **词法/语法诊断标准化与多错误恢复**（`8d9922ec`）：
   - `compiler/parse`（`src/` `+3,511` 行、`tests/` `+611` 行）与 `compiler/lex`（`src/` `+47` 行）建立统一诊断码体系（`1001..1009`、`2001..2007`、`2901..2903`），覆盖运算符空白、分隔符混用、双向花括号归属冲突、C/Rust/JS/Python 跨语言习惯误用提示、单遍多错误同步恢复与多层前缀/中缀/后缀括号化警告。
4. **编辑器生态工具链落地与单二进制边界碰撞**（`2ad3a549`、`d61f84f5`、`4ee9520f`）：
   - 新增第 28 个 workspace crate `compiler/anar`（`8,187` 行，基于 HIR 的零外部依赖 LSP 3.17 服务器）及顶层 `eco/` 目录下的 `tree-sitter-flurry`（手写 `3,038` 行 + 生成 `1,543,542` 行）与 `vscode-flurry`（`2,328` 行）；其中 `compiler/anar` 产出独立二进制 `anar` 的物理形态与 `docs/` 及 `AGENTS.md` 的单二进制 `luna` 约束形成直接碰撞（详见第 `5.4` 节）。
5. **`std.fmt.FormatPlan` 编译期格式串扫描器入库与类型描述边界核定**（`e1c57dc9`、`005567f1`、`48c08512`）：
   - 上期晚报处于工作区未跟踪状态的 `library/std/fmt_impl/parse.fl`（`77` 行）与 `library_std_format.rs` 已正式提交并通过真实 sysroot 验证；`005567f1` 清理了含虚构 builtin 的旧格式化/I/O 原型草稿，并核定了支撑 `defer std.fmt.Parse(format)` 所需的 `Any` 类型描述与准入契约。

### 1.2 全仓 28 个活动 Rust Crate、6 大内置包与 `eco/` 精确代码量盘点（`c127b11a` 已提交树）

| 模块 / 目录 | `src/` 行数 | `tests/` 行数 | 合计行数 | 相对上期晚报 (`3fba208b`) 净变化与结构事实 |
|---|---:|---:|---:|---|
| `luna` | `29,524` | `304,088` | `333,612` | `src/` `-9` 行（`invocation.rs` 移除整包复制），`tests/` `+1,748` 行（新增 `library_std_format`、`staged_variadic_inputs` 等） |
| `elaboration` | `119,328` | `12,071` | `131,399` | `src/` 净增 `+4,726` 行（另有 `examples/` `431` 行）；扩展 7 类 `RegionFrame` 与 `declaration_inputs` 状态机 |
| `comptime_interpretor` | `74,109` | `12,609` | `86,718` | `src/` `+497` 行（按 AST 项边界精确拆分为**非测试生产代码 `37,619` 行 `+78`、内联/子模块测试 `36,490` 行 `+419`**；另有 `benches/` `1,722` 行） |
| `program_verification` | `72,320` | `741` | `73,061` | `src/` `+253` 行；新增无合成体 `flow::prove_implication` 与接口帧/局部帧分离 |
| `nir` | `32,380` | `27,368` | `59,748` | `src/` `+113` 行、`tests/` `+188` 行（另有 `benches/` `94` 行）；拆分 `FunctionDeclaration` 与 `Function` |
| `type_resolution` | `16,838` | `18,830` | `35,668` | `src/` 零改动，`tests/` `+2` 行 |
| `ptc` | `13,103` | `6,211` | `19,314` | 本区间零代码改动 |
| `iir` | `11,579` | `3,753` | `15,332` | 适配 `Function.interface` 字段路径；`FunctionInstance` 仍包裹 `nir::program::Function` |
| `fmt` | `12,563` | `1,432` | `13,995` | 本区间零代码改动；同时供 `luna fmt` 与 `anar` 文档格式化调用 |
| `parse` | `10,567` | `3,109` | `13,676` | `src/` 净增 **`+3,511` 行**、`tests/` `+611` 行；新增 `diagnostics.rs`（`2,127` 行）与多错误同步恢复 |
| `verification_core` | `7,260` | `4,599` | `11,859` | 本区间零代码改动 |
| `hir` | `6,097` | `4,736` | `10,833` | 本区间零代码改动 |
| `materialization` | `9,336` | `1,186` | `10,522` | `src/` `+22` 行；适配 `FunctionDeclaration` 注解重写 |
| `anar` *(新增)* | `7,602` | `585` | `8,187` | **本区间新增第 28 个 crate**：基于 HIR 的 LSP 3.17 服务器及独立 `anar` 二进制 |
| `ast_lowering` | `7,791` | `0` | `7,791` | 本区间零代码改动；`NodeKind::LiftType` 仍在 `expr.rs:1151-1154` 报不支持诊断 |
| `comptime_compiler` | `5,358` | `1,195` | `6,553` | 本区间零代码改动；仍保留 3 处 `Arc<Expr>` 载体 |
| `resolve` / `comptime_runtime` / `ast` / `lex` / `query` / `intrinsic` / `comptime_executor` / `diagnostic` / `middle` / `symbol` / `interface` / `vfs` | `14,807` | `5,545` | `20,352` | 其余 12 个基础 crate 中仅 `lex/src` `+47` 行、`intrinsic/tests` `+2` 行（`middle/src` 仍为 `357` 行单查询） |
| **Rust 28 Crate 合计** | **`450,562`** | **`408,458`** | **`859,020`** | 较 `3fba208b`（`839,037` 行）净增 **`+19,983` 行**（另含 `benches/` `1,816` 行 + `examples/` `542` 行共 `861,378` 行） |
| **内置包 `library/` (6 包)** | **65 文件** | — | **`5,589`** | `meta` 25 文件 `2,874` 行、`builtin` 21 文件 `2,273` 行、**`std` 9 文件 `340` 行**（新增 `fmt_impl/parse.fl`）、`build` 5 文件 `74` 行、`attrs` 4 文件 `26` 行、`verification` 1 文件 `2` 行 |
| **编辑器生态 `eco/` *(新增)*** | **29 文件** | — | **`5,389` *(手写)*** | 手写含 `eco/README.md`（`23` 行）、`tree-sitter-flurry` 手写语法/扫描器/查询/语料（`3,038` 行）与 `vscode-flurry`（`2,328` 行）；另含 Tree-sitter 生成文件 `1,543,542` 行 |

> **统计口径校准说明**：`compiler/comptime_interpretor/src/` 中的 `lib.rs:16`、`cleanup.rs:4`、`admission.rs:5`、`value_types.rs:6` 等文件在顶部声明了 `#[cfg(test)] mod ...;`，而 `bytecode.rs:4175-4225` 挂载了 14 个名称不以 `tests.rs` 结尾的测试专用子模块文件。按完整 Rust 词法/项边界解析器精确切分后，`comptime_interpretor/src` 在 `3fba208b` → `c127b11a` 的非测试生产代码实为 `37,541` → **`37,619` 行**（`+78` 行，占 `50.76%`），`src/` 内联及测试子模块代码为 `36,071` → **`36,490` 行**（`+419` 行，占 `49.24%`）。此口径替代此前按首个 `#[cfg(test)]` 行号粗切的低估算法。

### 1.3 十二维核心契约跨期对照记分卡（`11-12` 晚 `3fba208b` → `11-17` 午 `c127b11a`）

| 维度 | `11-12` 晚 (`3fba208b`) 基线状态 | `11-17` 午 (`c127b11a`) 实测状态与区间演进 |
|---|---|---|
| **`D01` 字节码与编译期执行** | `Unsupported` 显式报错；声明契约入激活帧；`cleanup`/`effect`/`depth != 0` 门控；3 处 `Arc<Expr>` | **可执行函数体收束至 `contracts::Progress::Body` 阶段（`115d2d9e`），命名泛型函数值以 `Value::FunctionInstance` 延迟至入口契约通过后才特化主体（`7cabbe12`）；`bytecode_invocation_available`（`cleanup`/`effect`/`depth != 0`）门控、3 处 `Arc<Expr>` 及直接编译完整 `nir::Expr` 未变** |
| **`D02` 跨调用世界与缓存** | `RequiredWorld` 惰性建目录与 `CodeSession`；CLI 调用剥离实例表仍复制整包；每次新建 `Interpreter` | **`SourceDispatch::instances` 在源码调用与描述准入中隔离物理 `dispatch_instances`，CLI 调用直接借用原包且不再重置 `CodeSession`（`6895cdd7`）；每次调用仍新建 `Interpreter`，源码注册表仍要求完整受检 `nir::Function`，`elaboration` 中 `luna::memoization::Invocation` 调用点仍为 `0`** |
| **`D03` 源码—VM 交织挂起** | 仅块与 `if` 帧化；VM 支持三类宿主请求；普通源码检查不能等待 `Type` 生产者 | **源码 `RegionFrame` 扩至块、`if`、普通/上下文 `when` 与 `match`、部分输入分支探测、比较、`and`/`or` 及声明 NF 输入共 7 类帧并具备 `poll`/`accept` 状态机（`76ed6d98`..`cfab85f6`）；但 `drive_check_region` 与其余表达式仍同步借用 `&mut Checker` + HIR，完整根要求未解除，两项待定 `Type` 正例仍失败并保持 `#[ignore]`** |
| **`D04` 公开可调用输入接口** | `input_routing::Cursor` 与 `DeclarationTelescope` 已合流；动态 NF 具名供应报错 | **`declaration_inputs::routing::Frame` 脱离源码 `OwnerId` 改为直接消费 `Entry` 列表与域，且收集器脱离固定包宽度计算（`c127b11a`）；但公开入口描述仍未随 `Term::NormalFormFunction` / 函数值 / wire tag `35` 传送，动态 NF 具名调用 `F<.Es = Es>` 仍在 `normal.rs:570-575` 报错** |
| **`D05` NF 头身份与值准入** | 聚合索引 NF 值已接入 `query_value_fields`；开放 NF 头用语法白名单；不透明 NF 无具体值 | **删除导致非声明 NF 头崩溃的 `describable_open_type` 语法白名单并统一默认值依赖域检查（`7b251da3`、`71981104`）；但 `BuiltinCallable`、`Role::{Opaque, Tuple, TypeList}` 与 10 变体 `NormalFormArgument` 仍在，含未知局部域的开放声明 NF 仍走独立描述循环，用户 `Role::Opaque` NF 头仍仅有符号参数准入而无具体值构造/准入路径** |
| **`D06` `TypeCore` / `EnvironmentPlan`** | 仅 `IIR` 两处空代入闭合 `TypeRef`；`EnvironmentPlan` 无定义 | **本区间无变动：`TypeRef` 仍仅在 `iir` 两处以空 `vec![]` 绑定闭合类型，`elaboration` / `type_resolution` / `ptc` 零引用，全仓无 `EnvironmentPlan` 定义** |
| **`D07` `lift` 运行时依赖类型** | 仅词法/AST/`fmt` 识别；`ast_lowering` 报不支持节点 | **仅 `parse/src/diagnostics.rs:1548` 新增括号化检查分支；语义链路无变动，`ast_lowering/src/expr.rs:1151-1154` 仍落入 `emit_unsupported_node` 生成 `ExprKind::Invalid`，`hir` 及下游无表示** |
| **`D08` 符号位宽 `BitVec<n>`** | `Primitive::BitVec(usize)`；开放泛型签名拒绝抽象宽度 | **本区间无变动：开放泛型签名位置 `BitVec<n>` 仍在 `elaboration/src/program.rs:3616` 报抽象编译期位宽不支持错误** |
| **`D09` PTC 命题约束求解** | `IntLe` 差分图增量可逆；行/Trait/Kind 重算；遇 `Trait` 无模型见证 | **本区间零提交改动：EUF 与 `IntLe` 保持 `Trail` 增量回滚，错误行/效应行/Trait/Kind 仍按次重算，Tseitin 辅变量未入主 `Trail`，`model_search.rs:20` 遇 `Atom::Trait` 仍返回 `None`** |
| **`D10` 按需增量 Query** | `middle::Db` 仅 `hir_package` 单一查询 | **本区间无变动：`middle/src/queries.rs` 仍仅登记包级 `hir_package` 唯一查询；新增 `anar` 亦自建内存快照而未扩展 `middle` 细粒度语义查询** |
| **`D11` CMTT、模板、ABI 与工具链** | 20 标量 `Splice` 与源字段观察；`fmt` 落地；`derive`/模板/`abi`/宏多处未实现 | **新增完整词法/语法诊断恢复（`8d9922ec`）、`tree-sitter-flurry`、`vscode-flurry` 与基于 HIR 的 `anar` LSP（同时产生独立 `anar` 二进制与单 CLI 规则的偏差）；CMTT 异构参数 `Splice`、默认策略 `derive`、延迟函数模板、`^attrs.abi(.c)` 编译降码与宏语义解析展开均无变动** |
| **`D12` 六大内置包与宿主基础** | 64 文件 `5,510` 行；`std` 8 文件 Linux I/O 与定长 `println`；`str` 来源未实现 | **扩至 65 文件 `5,589` 行：`std.fmt.FormatPlan.parse` 正式入库并通过真实 sysroot 测试（`e1c57dc9`），旧虚构 builtin 原型已删除（`005567f1`）；但 `Any` 类型描述传输与变参 `println(format, ...defer Parse(format))` 尚未实现，`memory.rs:622, 718` 仍拒绝运行时 `str` 内存来源，无 `String`/分配器** |

---

## 2. 编译期虚拟机（Comptime VM）、函数接口/主体拆分与世界生命周期取证

### 2.1 `nir::FunctionDeclaration` 拆分（`9bc7b5a2`）与 VM 两阶段主体延迟（`115d2d9e`、`7cabbe12`）

本区间在 `nir` 与 `comptime_interpretor` 之间完成了一组紧密咬合的所有权拆分，消除了“仅观察函数值或入口契约失败时仍被迫克隆、特化整棵函数体 AST”的结构耦合：

1. **受检函数接口 `FunctionDeclaration` 与可执行 `body` 物理分离（`9bc7b5a2`）**：
   - `compiler/nir/src/program/function.rs:8-99` 将原先扁平的 `Function` 拆分为独立持有阶段、纯度、`unsafe`、前后置条件、入口快照、能力要求、类型要求、参数槽及默认表达式的 `pub struct FunctionDeclaration`（`L8-29`），而完整函数定义为 `pub struct Function { pub interface: FunctionDeclaration, pub body: Expr }`（`L96-99`）；
   - `nir/src/copy_budget.rs:102-106` 提供仅按声明规模计费的 `clone_function_declaration`；`elaboration/src/program/required.rs:1855-1874` 在收集运行时可调用身份时直接读取 `function.interface`，不再连带复制生成的运行时函数体。

2. **激活帧仅在 `Body` 阶段持有可执行代码（`115d2d9e`）**：
   - `compiler/comptime_interpretor/src/invocation.rs:19-59` 与 `invocation/contracts.rs:15-108` 移除了 `InvocationFrame` 顶层跨越整个调用周期的 `body` 与 `stable_code` 字段，改为仅在 `Progress::Entry(_)` 全部前置条件求值通过、正式转入 `Progress::Body { code, cache_key }`（`contracts.rs:92-94`）时才调用 `prepare_invocation_body` 取得并重绑定函数体代码；
   - 树求值（`Interpreter::run_invocation`）与字节码会话（`Execution::Invocation`）统一通过 `activation.frame.parts()` 读取当前阶段代码，消除了缺少条件表达式时误回退执行主体的隐患，并在入口契约失败或挂起取消时跳过主体准备。

3. **源码模式命名泛型函数值不再预特化主体（`7cabbe12`）**：
   - `compiler/comptime_interpretor/src/function_instances.rs:125-179` 将源码模式（`self.graph.is_none()`）下的泛型函数值表示为轻量级 `Value::FunctionInstance { declaration, arguments }`：形成函数值时仅校验可调用身份并在 `specialize_function_signature` 中特化 `definition.interface` 签名，不再像旧实现那样克隆并替换整棵 `definition.body` 包装成合成闭包；
   - 只有当调用真正进入 `prepare_invocation_body`（`invocation.rs:537-544`）且前置契约已满足时，`prepare_function_instance_body`（`function_instances.rs:184-269`）才按声明实参替换主体并写入实例代码缓存（同时每次命中热缓存仍重新核验当前调用的入口契约）。

### 2.2 源码声明视图借用与物理分派表隔离（`6895cdd7`）

在 `compiler/comptime_interpretor/src/source_resolution.rs`、`invocation_budget.rs` 与 `compiler/luna/src/invocation.rs` 中：
- 新增 `SourceDispatch::instances(&self, package)`：在源码解析模式（`SourceDispatch::Resolving`）与定义描述准入模式（`SourceDispatch::Admission`）下直接返回空切片 `&[]`，仅在闭合世界模式（`SourceDispatch::Closed`）读取 `package.dispatch_instances`；
- 由此移除了 `Interpreter::prepare_resolving_source` 对非空 `dispatch_instances` 的拒绝，使 `luna::invocation::PreparedInvocation::invoke` 与单次 `invoke` 可直接借用原始 `Package` 声明视图并保留 `CodeSession`，不再为剥离物理分派表而深拷贝整包声明或清空字节码缓存（但需要注意：原 `Arc<Package>` 持有的物理 `dispatch_instances` 内存仍随所有者存活，且具体 `IIR` 路径与需私有所有权的缓存消费者仍执行声明捕获）。

### 2.3 未解除的编译期 VM 双引擎门控、树载体与缓存边界

核查 `c127b11a` 源码确认，上期晚报定位的四处核心边界均原样存续：
1. **字节码可用性门控未变**：`compiler/comptime_interpretor/src/bytecode.rs:760-765` 的 `bytecode_invocation_available` 仍要求 `self.comptime_only && self.bytecode_enabled && self.cleanup_schedule.is_none() && self.effect_state.environment.is_empty()`，且 `bytecode.rs:833` 对嵌套分期输入仍保留 `depth != 0` 门控；凡携带 `Drop`/`defer` 清理调度、活跃效应环境或 `depth > 0` 的求值仍运行于 AST 树求值器；
2. **`comptime_compiler` 仍直接编译 `nir::Expr` 并保留 3 处 `Arc<Expr>` 载体**：分别位于 `compiler/comptime_compiler/src/closures.rs:10`（`ClosureTemplate.body`）、`src/lib.rs:171`（`Instruction::MakeClosure.expression`）与 `src/lib.rs:441`（`Instruction::RetainResidual.value`）；
3. **注册表仍要求完整受检 `nir::program::Function`**：`nir::program::Package.functions`（`nir/src/program.rs:1924`）与 VM 函数索引 `Functions<'a> = Declarations<'a, nir::program::Function>`（`declaration_index.rs:52`）仍只接纳已完成主体检查的 `Function`，不存在按需向宿主请求源码模板或未完成函数体的机制；
4. **每次调用仍新建 `Interpreter`，结果缓存前端零接入**：`CodeSession` 仅在单一不可变世界内复用已编译代码；每次调用仍构造空白 `Interpreter`，且 `luna::memoization::Invocation` 在 `compiler/elaboration/` 中仍为 **`0` 处调用**（`with_budgeted_pointer_copy_permission` 则继续严格限制在 `luna/src/execution.rs:424` 运行时参考执行唯一生产入口）。

---

## 3. 源码检查区域（`Region`）、可调用输入准备与 `NormalForm` 深度取证

### 3.1 `elaboration` 源码检查区域扩展至 7 类帧与 `Region` 状态机（`a68e3087`..`cfab85f6`）

在 `compiler/elaboration/src/program/block_regions/` 下，源码表达式检查的显式帧化范围较 `3fba208b` 大幅扩展：
- **`RegionFrame<'b, 'h>`（`block_regions/driver.rs:144-152`）现涵盖 7 类结构**：
  1. `Block`（普通块与上下文块，共享 `Tail` 与词法退出）；
  2. `Conditional`（上下文双分支 `if`、普通单/双分支 `if`、部分结构输入 `if` 探测）；
  3. `When`（`block_regions/when.rs`：上下文 `when` `a68e3087`、普通 `when` `3d3ff138`、含 `ProbeCondition`/`ProbeBody` 的部分输入探测 `c332eb23`）；
  4. `Match`（`block_regions/matches.rs` 与 `matches/ordinary.rs`：上下文 `match` `c799dc9b`、含内联模式选择与绑定物化的普通 `match` `a61a15f7`、部分输入 `Inferring` 分支探测 `c332eb23`，并修复了 `!E T` 部分错误结果域过早锁定 `NoReturn` 的入口遗漏）；
  5. `Comparison`（`block_regions/comparisons.rs` `3fd323ca`：六种关系比较运算符的操作数对等上下文搜索与回滚）；
  6. `Logical`（`block_regions/logical.rs` `1800a2bf`：`bool` 短路类型前提作用域与 `BitVec` 逐位 `and`/`or`）；
  7. `NormalApplication`（`block_regions/normal_applications.rs` `cfab85f6`：直接声明 NF 应用及绑定常量 NF 头应用并入共享表达式检查栈）。
- **`Region` 显式步进协议（`block_regions/driver/region.rs:11-397`，`76ed6d98`）**：定义了 `Ready(None)`、`Ready(Some(CheckedBlock))`、`Waiting(Span)`、`Failed(Error)` 与 `Finished` 五种状态，通过 `poll` 与 `accept` 驱动子结果交付、探测恢复与栈展开，拒绝无等待子项时的重复/越权结果注入，并为 `Region`、`Poll` 及全部 7 类帧提供确定性 S-expression `Display`。

### 3.2 源码检查仍无法跨外部 `Type` 生产者挂起恢复的五处实测断点

尽管局部帧化显著降低了宿主栈深度（如 32 层嵌套 `when`/`match`/混合 NF 区域）并消除了多套重复检查循环，但逐行核查 `elaboration` 生产调用链可见，**前端源码检查与编译期 VM 之间的双向挂起恢复依然尚未接通**：
1. **同步驱动环与借用生命周期锁定**：`Checker::drive_check_region`（`driver.rs:457-477`）仍是同步 `loop`，遇到 `Poll::Child(child)` 立即同步调用 `child.destination.check_expression(self, child.expr)`（`driver.rs:471`）；`Region<'b, 'h>` 直接借用 `&'b hir::Expr<'h>` 并在每次 `poll` 中原地可变借用 `Checker<'a, 'h>`，无法脱离当前栈帧保存为跨调用恢复任务；
2. **大量核心表达式仍走同步递归适配器**：普通与扩展函数调用、名义类型/变体构造、算术/一元/拼接运算、字段与方法投影、左值赋值/取址/解引用、`while`/`loop`/`for`/`let`/`defer`/`assumes`/`return`、闭包、列表/元组/记录/对象字面量、`match` 模式与守卫检查以及非 NF 的 `complete_declaration_inputs`（`declaration_inputs.rs:425-436`）均仍同步递归执行；
3. **缺上下文仍以同步 `Err` 栈展开传播**：缺少类型信息时仍返回 `Err(Error { needs_context: true, .. })` 而非绑定外部 `MetaId`/生产者激活帧的等待票据；
4. **`check_source_function` 与 `PreparedRequired` 的完整根前置依赖**：`function_bodies.rs:14-123` 与 `required.rs:1370-2413` 要求在启动任何 VM 会话前先构造完整受检的根 `nir::Expr` 及所有被引用 `nir::Function` 主体；`PreparedRequired::invoke_in_world`（`required/prepared.rs:451-504`）遇到未决输入直接报错退出；
5. **可调用签名与类型化槽位对未决输入的直接拦截**：`dynamic_instances.rs:303-312` 一旦检测到可调用签名提及 `packet.pending` 中的待求值子句输入，立即报错 `"comptime callable signature still depends on an invocation-time clause input"`；`PreparedDeclarationInputs::into_typed`（`declaration_inputs.rs:71-94`）仍要求所有槽位立即产出 `NormalFormArgument::Value`。全仓 5 处 `#[ignore]` 测试中的 `ordinary_callable_types.rs:269` 与 `ordinary_clause_collectors.rs:455` 正因此继续失败（其余 3 处为 `function_template_local_definitions.rs:420` 泛型默认值 P3 证据、`predicate_calls.rs:93` 值引用稳定性证据及 `nesting.rs:9` 子进程辅助入口）。

### 3.3 输入准备状态机、包布局解耦（`c127b11a`）与 `NormalForm` 现存边界

1. **已完成统一的输入准备与开放 NF 修复**：
   - `declaration_inputs/{preparation,routing,slots,domain,collections,completion}.rs`（`aefd82e6`..`2b3e7b2f`）将槽位检查、传递域依赖、变参收集探测、展开包路由、拥有型参数望远镜 `Arc<[(DeclarationId, Sort, Term)]>` 与默认提供者隔离环境合并为统一驱动；
   - `7b251da3` 删除了 `open_functions.rs` 中将参数/局部变量 NF 头误送入声明专用分支导致 `unreachable!()` 崩溃的 `describable_open_type` 语法白名单；`71981104` 将局部域已知的开放 NF 应用纳入普通输入准备，并在默认值被选用时连带检查其前序声明绑定域；
   - 今日最新提交 `c127b11a` 在 `clause_inputs.rs:57-65`、`declaration_inputs/routing.rs:31-163` 与 `spreads/layout.rs:106-130` 中移除了路由帧对源码 `OwnerId`/`ClauseParam` 的依赖以及将收集器实参伪造为 `Arg::Named` 的临时改写，改用独立的 `excluded` 索引集合排除收集器对固定包宽度的影响并复用已保存的包元素上下文。

2. **在 `c127b11a` 依然存续的四项 `NormalForm` 与可调用接口缺口**：
   - **动态 NF 具名供应仍报错**：`Term::NormalFormFunction(Box<Term>, Option<usize>)`、声明 `Head` 及元数据 wire tag `35` 仍未携带公开参数入口名或默认提供者协议；在 `compiler/elaboration/src/program/normal.rs:533-585`（`dynamic_normal_form_application`）中，高阶/函数值 NF 头的具名调用（如 `F<.Es = Es>` 或 `factory<.Items = items>`）仍在 `normal.rs:570-575` 硬报错 `"dynamic normal-form collection currently requires positional elements"`；
   - **含未知局部域的开放声明 NF 仍保留独立描述路径**：在 `compiler/elaboration/src/program/open_functions.rs:3042-3168` 中，当直接源码 NF 声明应用引用了尚不在 `self.locals` 中的未知局部域绑定时，仍走独立的手工路由与 `describe_open_expression` 循环；
   - **`BuiltinCallable`、`Role` 与 `NormalFormArgument` 未退役**：`nir/src/normal_forms.rs:16-19` 的 `BuiltinCallable::{List, Tuple}`、`L65-71` 的 `Role::{Opaque, Tuple, TypeList}`（由 `elaboration/src/program/normal.rs:401-411` 按协议声明 ID 赋予）以及 `nir/src/program.rs:344-385` 的 10 变体 `NormalFormArgument` 仍在生产管线中承担上下文参数与集合准入职责；
   - **用户自定义 `Role::Opaque` NF 类型无具体值构造与准入路径**：虽然 `Identity<T>` 等不透明头保持严格不展开且允许声明符号/绑定参数（`value_admission.rs:123-140`），但 `normal_forms.rs:476-538, 850-873`、`value_admission.rs:186-314` 与 `comptime_interpretor/src/normal_terms.rs` 仅对 `Role::Tuple` 和 `Role::TypeList` 开放具体编译期值构造与冻结，用户自定义不透明 NF 头无法产生任何具体居民值。

---

## 4. 运行时依赖类型、`IIR`、`program_verification` 与 `PTC` 求解器深度取证

### 4.1 无合成体契约蕴含证明落地（`9a10e7f9`）vs. 运行时 `str` 内存来源阻断

1. **`program_verification` 去除合成空函数体并隔离接口输入帧（`9a10e7f9`）**：
   - 此前验证 trait 方法契约蕴含与上下文代码方法细化时，`MethodContract` 需先拼装一个带合成 `ExprKind::Unit` 空主体的假 `Function`；本轮 `nir/src/contracts.rs:137-236` 与 `contracts/program_view.rs:38-57` 改为直接生成无主体的 `FunctionDeclaration` 与 `CallableProgram { body: None, .. }`；
   - `compiler/program_verification/src/flow.rs:763-815` 新增 `prove_implication`（内部 `Analysis::Implication`），直接从入口参数前提推导后置结论，不再模拟执行假函数体或伪造返回值；`contracts.rs:77-113` 的事务层 `Overlay` 仅交换和恢复 `package.functions[index].interface`，使大函数体在契约继承校验、回滚与重试期间零拷贝、零触碰；
   - 同时，`flow.rs:3450-3635` 将公开 trait 接口调用的输入帧（`method_summary`）与具体实现体的可变局部变量帧（`selected_target`）显式区分，修复了无主体 trait 契约摘要中指针读取事实的保留边界（而上期晚报记录的两项既有基线用例 `cmtt_methods::transported_runtime_methods_preserve_clause_domains_and_nested_storage` 与 `execution::external_pointer_observations_track_nested_field_paths` 在 `development/elaboration-state-and-publication.md:769-783` 中核实仍为未修复的既有失败）。

2. **运行时 `str` 内存来源（provenance）依然硬报错拦截**：
   - `compiler/program_verification/src/memory.rs:622` 与 `L718` 对 `Primitive::Str` / `BorrowedInputLeaf::Text` 仍明确拒绝并返回 `"string-view memory provenance is not implemented; str requires its backing character storage to remain valid"`；文本后备存储区域尚未打通调用参数、捕获、返回与清理链条。

### 4.2 运行时依赖类型、`IIR` 与 `PTC` 求解器现状（本区间零语义推进）

核查 `c127b11a` 确认，以下四个子系统在本区间无功能或架构演进：
1. **`TypeCore` / `TypeRef` 与 `EnvironmentPlan`**：`nir/src/types.rs:1604, 1747` 定义的 `TypeCore` 与 `TypeRef` 仍仅在 `compiler/iir/src/lib.rs:42`（`CallableIdentity.signature`）与 `iir/src/template_storage.rs:10`（`TemplateStorage.logical_type`）两处通过 `TypeRef::bind(core, vec![])` 绑定零洞闭合类型；`elaboration`、`type_resolution` 与 `ptc` 对其零引用，全仓无 `EnvironmentPlan` 定义；
2. **`lift` 类型提升与开放签名符号位宽 `BitVec<n>`**：`NodeKind::LiftType` 在 `compiler/ast_lowering/src/expr.rs:1151-1154` 仍触发 `emit_unsupported_node` 并降为 `ExprKind::Invalid`；开放泛型签名中的抽象位宽 `BitVec<n>` 仍在 `compiler/elaboration/src/program.rs:3616` 被拒绝（`"BitVec width is still an abstract comptime value; symbolic widths are not supported at this type formation boundary"`）；
3. **`iir::FunctionInstance`**：`compiler/iir/src/lib.rs:82-87` 仍直接包裹 `nir::program::Function`，未建立独立于 `NIR` 的高级 `IIR` 主体表示；
4. **`PTC` 命题约束求解器（`compiler/ptc/` 零改动）**：EUF 与 `integer::State` 差分约束图保持查询内 `Trail` 增量回滚与有界证明导出；但含 `Computation`/`ErrorResult` 项时的 `O(N^2)` 行重算、`trait_truths` 与 `kinds` 的逐次全量重扫、Tseitin 辅变量游离于主 `Trail`、缺少跨查询子句缓存以及 `compiler/ptc/src/model_search.rs:20` 遇到任何 `Atom::Trait(_)` 立即返回 `None`（触发 `UnvalidatedModel`）的断层均保持不变。

---

## 5. 前端诊断恢复、单查询 `Db`、元编程与新增 `anar` / `eco/` 生态取证

### 5.1 词法/语法诊断标准化与单遍多错误恢复落地（`8d9922ec`）

`compiler/lex` 与 `compiler/parse` 在 `8d9922ec` 完成了完整的诊断标准化升级（新增 `parse/src/diagnostics.rs` `2,127` 行与 `parse/tests/diagnostics.rs` `611` 行）：
- **分级编码与多标签结构**：词法错误编码 `1001..1009`（补齐空字符字面量 `1008` 与多标量字符字面量 `1009`），语法错误编码 `2001..2007`，语法警告编码 `2901..2903`，统一携带主次源码跨度、EOF 锚定与客观说明文本；
- **Flurry 专属语法边界与跨语言习惯启发式识别**：精确识别二元 `+ - * / % < >` 两侧缺失空白（`2005`，同时保留合法紧邻前缀/后缀与 `<...>` 尖括号子句）、`;` 与 `,` 或花括号内 `.field = val` 分隔混用及循环标签 `:label` 规则（`2004`）、扩展应用与外层 `if`/`while`/`for`/`match`/`catch`/`when`/签名头的双向花括号归属冲突（`2007`/`2903`）、多层未加括号的前缀与中缀/后缀混用警告（`2901`），以及来自 C/Rust/JS/Python 的 16 类常见写法误用（`2006`/`2902`，如 `&&`/`||`/`!`、`&x`/`&mut x`、`let mut`、`*ptr = val`、`::`、`//`、`/*`、前缀 `match`、中缀 `as`、`: Ret`、`extern fn`、运行时 `fn f<T>` 与 `'a` 生命周期参数，同时保持 `===` 蕴含运算符不受误伤）；
- **单遍同步恢复**：通过投机解析检查点回滚与块/语句/逗号列表/顶层项边界同步器，`Parser::parse` 可在单遍解析中收集多处语法错误与警告。

### 5.2 `middle::Db` 按需查询、CMTT 跨阶段交付、函数模板、`derive`、`^attrs.abi` 与宏现状

上述各维度在本区间均无语义进展：
- **`middle::Db`**：`compiler/middle/src/queries.rs` 仍仅注册唯一查询 `hir_package`；
- **CMTT / `Splice`**：`splicing.rs` 零改动；20 种标量 `builtin.Splice` 与源字段观察可用，但普通运行时函数的 `comptime` 参数异构 `Splice`（`RuntimeTarget != Self`）、直接读取未投影 `generator_data` 局部变量以及未调用生成器的 `Argument::Data(None)` 抽象输入检查仍未打通；
- **`fn!` 函数模板、`derive`、`^attrs.abi(.c)` 与宏**：`function_templates.rs`（`L32-38, 71-81`）仍仅支持单主体且拒绝延迟参数相容性；`program/derivation.rs:113-150` 仍拒绝省略 `with Strategy` 的默认策略选择、局部块内 `derive` 与计算型策略；`attributes.rs:80-87` 在正常编译模式下仍拒绝除 `"comptime_phase"` 以外的一切属性键（含 `^attrs.abi(.c)`）；模板宏与构造宏在 `parse` / `hir` / `elaboration` 中仍无语法解析与展开实现。

### 5.3 新增 `eco/` 编辑器生态（`2ad3a549`、`4ee9520f`）核查

1. **`eco/tree-sitter-flurry`（手写 `3,038` 行 + 生成 `1,543,542` 行）**：`grammar.js`（`1,670` 行）与外部无状态 C 扫描器 `src/scanner.c`（`393` 行）实现了嵌套块注释 `{- ... -}`、空白敏感二元运算符与紧邻尖括号消歧、take-view `'` 与字符/引用区分、原始字符串、模块/契约/效应声明及 `BitVec` 段模式，并配套高亮、局部作用域、缩进、折叠、符号标签 5 套 `.scm` 查询（`448` 行）与 3 组语料测试（`422` 行）；需注意仓库一并提交了 `src/parser.c`（`1,515,531` 行，约 `54.7 MB`）等生成产物。
2. **`eco/vscode-flurry`（8 文件，`2,328` 行）**：零外部 npm 依赖，内置自定义 JSON-RPC 2.0 `Content-Length` 流式分帧客户端（`src/lsp_client.js` `385` 行）、`anar` 与 `library/` sysroot 自动发现及 13 项 VS Code 语言特性注册（`src/extension.js` `1,018` 行）、TextMate 语法（`285` 行）、符合 Flurry 规范的代码片段（无 `Option`/`Result`、无 `::`）及 Node 烟雾测试（`247` 行）。

### 5.4 新增 `compiler/anar`（`8,187` 行）的技术边界与单二进制契约碰撞核实

`d61f84f5` 新增的第 28 个 workspace 成员 `compiler/anar`（`src/` `7,602` 行 + `tests/` `585` 行）实现了零外部 JSON/LSP 依赖的 stdio LSP 3.17 语言服务器：支持多包 + 真实六包 `sysroot` 默认 `prelude` 注入（对 `std` 保持显式导入、对正在编辑的 sysroot 自身包隔离自注入）、增量 UTF-16 缓冲区同步、单文件语法错误隔离与上次成功 `SymbolIndex` 快照保留，提供诊断、悬停、跳转定义/声明、引用、重命名、补全、签名帮助、符号、折叠、语义着色及调用 `compiler/fmt` 的文档格式化。

对照正式规范与协作协议，必须如实记录以下两项客观边界：
1. **语义深度仅停留在 `HIR` 与早期名称解析阶段**：`compiler/anar/Cargo.toml:14-26` 仅依赖 `lex`、`parse`、`ast`、`resolve`、`ast_lowering`、`hir`、`fmt`、`vfs`、`diagnostic` 与 `symbol`，**完全未接入 `middle`、`elaboration`、`type_resolution`、`ptc`、`nir` 或 `comptime_interpretor`**。因此其跳转、悬停、成员投影与补全均基于语法/HIR 表层索引，不具备类型推导、Trait 方法解析、关联类型投影、编译期求值或生成定义感知能力。
2. **独立 `[[bin]] name = "anar"` 可执行文件与正式规范/`AGENTS.md` 单二进制条款存在直接物理偏离**：
   - 正式规范 `docs/code-organization/packages-and-umbrella.md:47` 明确规定：*“`luna` 以单二进制 CLI 统一提供语言编译、检查以及包、工程和构建入口……不另设 anar 工具。”*
   - `AGENTS.md` 第 1 节亦明确规定：*“取消独立 anar 计划，保持 `luna` 单二进制 CLI……不再等待或创建 anar 仓库、独立可执行文件或集成里程碑。”*
   - 尽管 `compiler/anar` 位于同一仓库且职责是 HIR 阶段语言服务器而非早先取消的独立包管理/构建器，但 `compiler/anar/Cargo.toml:10-12` 物理定义了第二个独立 CLI 可执行文件 `anar`（且 `anar --check` 亦提供独立命令行语法/HIR 检查入口），而非收纳于 `luna` 单一二进制子命令之下，构成了与上述单二进制契约的明确偏离。

---

## 6. 六大内置包（`library/`，65 文件 `5,589` 行）与格式化链路取证

### 6.1 `std.fmt.FormatPlan.parse` 入库（`e1c57dc9`）与变参 `println` 的六道未通边界（`005567f1`）

1. **已落地的纯编译期格式串扫描器（`library/std/fmt_impl/parse.fl`，`77` 行）**：
   - 公开导出 `FormatPiece { text(u64, u64), argument(Integer) }`、`FormatError { unclosed_field(u64), unmatched_close(u64), unsupported_field(u64) }` 与 `FormatPlan.parse(format: str) -> !FormatError Self`；
   - 在纯 `comptime` 阶段通过 `format.byte_length()` 与 `format.byte(cursor)` 扫描原始 UTF-8 字节区间（零文本拷贝、零运行时分配），识别空占位符 `{}`、`{{`/`}}` 转义并精确报告 UTF-8 字节偏移错误，内部循环通过 `assumes next < length;` 通过程序验证；`compiler/luna/tests/library_std_format.rs`（`97` 行）已在真实六包 sysroot 下覆盖多字节 UTF-8、内嵌 NUL、相邻字段、畸形花括号及拒绝运行时 `format` 输入。

2. **距离目标 `fn println(comptime format: str, ...varargs: defer std.fmt.Parse(format))` 仍未打通的完整链路**：
   - 当前 `library/std/fmt_impl/arguments.fl:5-29` 的 `print` / `println` 仍只是 `fn println(comptime text: str)`（花括号原样输出），单值动态打印仍靠独立的 `println_value(value)`（仅限 `bool` 与 12 种整数的 `Display`）；
   - 如 `development/repros/refined-any-type-producer.fl` 与 `development/type-descriptions-and-admission.md:19-34` 所核实，目标变参格式化接口横跨六处尚未实现的编译器与库能力：① `Any` 的内置源绑定与类型表达准入（复现用例在名称解析 `Any` 处即失败）；② 编译期 `Type` 返回值区分已完成描述图（含 `Any` 与 `refines { Itself :- Display } Any`）与具体 `Term` 类型身份（不再强绑单一推断元变量）；③ 调用处按每个变参实参独立检验延迟的 `Itself :- Display` 细化约束；④ `meta.List<Type>` / `Tuple<...>` 等普通值容器与跨世界冻结对类型描述载荷的保真传输；⑤ 定义端对 `Parse(format)` 返回结构满足可遍历元组（支撑 `tuple_enumerate`）的结果证据观察；⑥ 运行时动态 `str` 参数的内存来源验证（`memory.rs:622, 718`）以及浮点、`char`、`str`、`Symbol` 的 `Display` 实现与位置/宽度/进制格式说明符。

### 6.2 六包整体状态与全库 80 处 `'builtin` 集中绑定复核

- **清理无消费者的虚构原型（`005567f1`）**：移除了 `development/library-prototypes/` 中使用虚构 builtin 的旧格式化与 I/O 草稿，保持仓库原型与真实平台接线一致；
- **全库 `'builtin` 原始绑定零泄漏保持**：在 `c127b11a` 全部 **65 个已提交 `.fl` 文件**中，**56 个业务与协议实现文件（含 `std` 全部 9 个文件、`attrs` 全部 4 个文件、`verification` 1 个文件）保持 `0` 处裸 `'builtin`**；全部 **80 处** `'builtin` 严格收敛于 `builtin`（33 处，3 文件）、`meta`（44 处，5 文件）与 `build`（3 处，1 文件）共 9 个集中绑定文件中（省略显式 `: Type` 的绑定仍仅限 `library/builtin/bindings.fl:6-7` 的 `str_byte_length` 与 `str_byte` 两处）；
- **尚未实现的标准库核心能力**：`std` 仍无拥有型 `String`、动态集合 `Vec`/映射、堆内存分配器、缓冲读取器/`Stdin`/`Reader`、动态 `str`/字节切片 I/O 及非 `x86_64-linux` 平台支持；完整 sysroot 烟雾阻塞项（`panic`、`String`、格式化 `Any`、通用集合与分配器）状态未变。

---

## 7. 区间 34 笔提交台账、工作区在研现场核查、`S01`–`S13` 合规矩阵与午间定性结论

### 7.1 `3fba208b..c127b11a` 区间 34 笔提交分类技术台账

| 主题域 | 提交列表（共 34 笔） | 实际交付的编译/库/工具行为变化 | 明确未解除的边界 |
|---|---|---|---|
| **源码检查区域 `Region` 扩展（9 笔）** | `a68e3087`、`c799dc9b`、`3fd323ca`、`76ed6d98`、`3d3ff138`、`a61a15f7`、`c332eb23`、`1800a2bf`、`cfab85f6` | 建立带 `poll`/`accept` 状态机与 S-expression dump 的 `Region`；将普通/上下文 `when` 与 `match`、部分输入分支探测（含 `!E T` 错误行保留）、比较、`and`/`or` 及声明 NF 应用全部迁入显式 `RegionFrame` | `drive_check_region` 与调用/构造/投影/循环/模式等表达式仍同步借用 `Checker` 与 HIR；不能跨外部 `Type` 生产者挂起恢复 |
| **输入准备驱动与开放 NF 修复（11 笔）** | `488303ff`、`d63af106`、`aefd82e6`、`80c42b12`、`c98a9e73`、`cf859929`、`78b2ab2b`、`2b3e7b2f`、`7b251da3`、`71981104`、`c127b11a` | 收束分期收集准备边界与声明侧默认代码；将槽位、传递域依赖、收集器、展开路由、拥有型望远镜与完成消费者并入统一准备状态机；消除非声明开放 NF 头 panic 与默认依赖漏检；解耦固定包宽度与具名供应 | 动态 NF 调用仍走 `normal.rs` 旧路径，具名供应 `F<.Es = Es>` 仍报错；含未知局部域的开放声明 NF 仍走独立描述分支；两项待定 `Type` 正例仍 `#[ignore]` |
| **函数声明拆分、验证与 VM 生命周期（7 笔）** | `6895cdd7`、`115d2d9e`、`9bc7b5a2`、`9a10e7f9`、`7cabbe12`、`b4872073`、`a9f8edc1` | 拆分 `nir::FunctionDeclaration` 与 `Function`；无合成体证明契约蕴含并隔离接口帧；源码 VM 借用声明视图保留 `CodeSession`；主体持有收束至 `Body` 阶段；`Value::FunctionInstance` 推迟泛型主体特化至入口契约通过后；对齐测试源码查询服务 | 包注册表、VM 函数表与 `IIR` 仍要求完整 `Function`；每次调用仍新建 `Interpreter`；字节码 `cleanup`/`effect`/`depth != 0` 门控未变 |
| **语法诊断与编辑器生态（4 笔）** | `2ad3a549`、`d61f84f5`、`4ee9520f`、`8d9922ec` | 标准化词法/语法错误与警告码、跨语言习惯诊断及单遍多错误同步恢复；新增 `tree-sitter-flurry`、`vscode-flurry` 与 `compiler/anar` LSP 3.17 服务器 | `anar` 仅工作在 HIR 阶段（零类型/编译期感知），且产出独立 `anar` 二进制与单二进制 `luna` 约定偏离；`tree-sitter` 提交了 `54.7 MB` 生成 C 文件 |
| **`std.fmt` 扫描与重构边界文档（3 笔）** | `e1c57dc9`、`005567f1`、`48c08512` | 提交纯编译期 UTF-8 格式串扫描器 `std.fmt.FormatPlan.parse` 及真实 sysroot 集成测试；清理虚构 builtin 原型；核定源码—VM 交接与 `Any` 类型描述契约 | `Any` 类型描述传输、`defer std.fmt.Parse(format)` 准入与变参格式化 `println` 尚未实现 |

### 7.2 当前工作区未提交现场核查（严格只读保护）

截至评估时刻，工作区在已提交 `c127b11a` 之上存在 **11 个已跟踪文件的未提交改动**与 **12 个未跟踪文件**（均未计入第 1–6 章已提交基线统计，现场完好保留）：
1. **并发推进中的动态 NF / 声明输入路由在研改动**：`compiler/elaboration/src/program/{declaration_inputs.rs, declaration_inputs/preparation.rs, declaration_inputs/routing.rs, declaration_inputs/slots.rs, normal.rs}` 与 `compiler/luna/tests/normal_input_plans.rs`（合计约 `+318 / -100` 行，正在工作区进一步衔接动态输入准备）；
2. **延续性的文档、资源微调与夹具**：`docs/comptime/attribute.md`（`+4` 行）、`docs/functions/calls-and-returns.md`（`+1/-1` 行）、`library/README.md`（`+495/-194` 行）、`compiler/program_verification/src/moves/effects.rs`（`+32/-12` 行）、`compiler/luna/tests/open_functions.rs`（`+1/-4` 行），以及未跟踪的 `development/repros/iterator-{nested-take-while-chain,temporary-receiver}.fl` 和 `ai_dev_logs/` 下的 10 份前序评估报告。

### 7.3 正式规范（`docs/`）与 `AGENTS.md` 核心语义契约逐条合规矩阵（`S01`–`S13` + 工具链契约 `S14`）

| 条款编号 | 权威设计契约（`docs/` 与 `AGENTS.md`） | `11-17` 午合规水位 | 源码级精确核实证据与未完成边界 |
|---|---|---|---|
| **`S01`** | 无 `Option`/`Result` 枚举；原生 `?T` 与 `!E T`；双阶段同名方法通过 `runtime trait` 与 `pure comptime trait` 提供，不加 `comptime_` 前缀 | **已合规（覆盖范围持续保持）** | `c332eb23` 修复了部分输入分支探测对 `!E T` 错误结果域的转发；新增 `vscode-flurry` 代码片段与 `std.fmt.FormatPlan`（返回 `!FormatError Self` 与 `?u8` 匹配）均严格使用原生可选/错误类型 |
| **`S02`** | 源码、公开接口、驱动选择器与示例统一用点分隔路径（`.`）；除 `std` 外五包 `prelude` 默认导入且自身隔离 | **完全合规** | 全部 65 个 `.fl` 库文件一致使用点路径（`parse` 新增 `2006` 诊断专门拦截 `::` 误写）；`anar/src/analysis.rs:28-35` 亦精确复刻了五包默认 `prelude` 注入、`std` 显式导入与自身包隔离规则 |
| **`S03`** | `str` 位于 `builtin`，`String` 位于 `std`；内存模块用 `mem` 命名；`math` 归入 `builtin` 并通过 `builtin.prelude` 导出 | **命名与分层合规，`String` 与运行时 `str` 来源未完成** | `std.fmt.FormatPlan` 在编译期消费 `builtin.str`；`std` 尚无 `String` 与分配器，且运行时 `str` 在 `program_verification/src/memory.rs:622, 718` 仍报内存来源未实现 |
| **`S04`** | 禁止在使用处直接写 `.symbol'builtin`；必须在六包集中绑定层建立具名绑定后复用 | **高度合规（56 个业务 `.fl` 零裸绑定）** | 65 个库文件中 80 处 `'builtin` 全部位于 9 个集中绑定文件（`std`/`attrs`/`verification` 为 `0` 处），仅 `builtin/bindings.fl:6-7` 两处文本操作仍省略显式类型签名 |
| **`S05`** | Normal Form 的头不展开；`Identity<T>` 不因函数体返回 `T` 就与 `T` 相等 | **头身份严格保持，自定义不透明 NF 无具体值** | `7b251da3` + `71981104` 修复了开放函数中 NF 头的检查路径并保持头不展开；但用户自定义 `Role::Opaque` NF 头仍仅有符号参数准入，无任何具体值构造或冻结通道 |
| **`S06`** | 不得为 `Tuple`、`meta.List<Type>` 设计特异语言规则；NF 参数按签名接收普通 `comptime` 值 | **输入准备进一步收敛，值域角色与动态接口缺口仍在** | `cfab85f6` 与 `c127b11a` 将声明 NF 输入并入共享 `Region` 并解耦固定包宽度与收集器；但 `BuiltinCallable`、`Role::{Opaque, Tuple, TypeList}` 与 `NormalFormArgument` 仍在，动态 NF 具名供应仍在 `normal.rs:570-575` 报错 |
| **`S07`** | `Tuple` 通过集中绑定 `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;` 提供 | **声明绑定合规，高阶转发仍缺公开入口传送** | 直接调用 `Tuple<.Es = Es>` 正常，但经函数值或类型别名转发后丢失 `.Es` 公开入口名，触发 `normal.rs:573` 拒绝 |
| **`S08`** | `comptime` 没有指针，`self` 使用值引用语义；编译期执行契约统一 | **阶段指针隔离保持，主体延迟就位，双引擎门控仍在** | 编译期指针静态拒绝与零冗余复制权限保持；`115d2d9e` + `7cabbe12` 收束了主体阶段所有权与泛型函数值主体延迟特化，但 `cleanup`/`effect`/`depth != 0` 字节码门控与 3 处 `Arc<Expr>` 未变 |
| **`S09`** | Elaboration 与 `comptime` 交织；按需 Query 驱动；只冻结稳定残余 | **局部表达式帧化大幅推进，跨层挂起与细粒度 Query 仍未通** | 7 类表达式已进入显式 `RegionFrame`，`6895cdd7` 消除了源码调用的整包复制；但 `Checker` 与 `PreparedRequired` 仍要求完整受检函数体，两项待定 `Type` 正例仍失败，`middle::Db` 仍仅单一 `hir_package` 查询 |
| **`S10`** | 运行时依赖类型使用可 intern 带洞结构（`TypeCore` + `TypeRef`）与引用端代入（`EnvironmentPlan`）；支持符号位宽 `BitVec<n>` | **无实质推进（仅有零洞闭合消费者）** | `TypeRef` 仅在 `IIR` 两处做空代入闭合绑定，`EnvironmentPlan` 无定义，`lift` 在 `ast_lowering/src/expr.rs:1151-1154` 报不支持诊断，泛型签名拒绝抽象位宽 `BitVec<n>` |
| **`S11`** | PTC 只处理类型命题；程序状态与资源由程序验证层负责 | **职责边界清晰，联合 `Trait` 模型见证与多理论增量未完** | `9a10e7f9` 使程序契约蕴含证明脱离合成函数体并保持在 `program_verification` 内；`PTC` 本区间零改动，行/Trait/Kind 理论仍按次重算，含 `Atom::Trait` 时 `model_search.rs:20` 仍返回 `None` |
| **`S12`** | `IIR` 保留高级特征，不预设 SSA；各层 IR 提供确定性 Lisp S-expression `Display` | **S-expression 严格合规，独立 `IIR` 主体未拆分** | 新增 `Region`、`Poll`、7 类检查帧、`FunctionDeclaration` 与 VM `Body` 均实现了稳定转义的 S-expression `Display`；`iir::FunctionInstance` 仍包裹 `nir::program::Function` |
| **`S13`** | CMTT 分期代码、函数模板、自动派生、通用定义构造器、编译期反射、`^attrs.abi(.c)` 与构造/模板宏 | **本区间无变动，多项高阶特性未实现** | 普通 `comptime` 参数异构 `Splice`、默认策略 `derive`、多体/延迟兼容函数模板、泛型/函数/Trait Builder、布局反射、`^attrs.abi(.c)` 编译降码与宏语义展开均未实现 |
| **`S14`** | `luna` 保持单二进制 CLI，统一包、工程、检查与构建入口，不另设独立 `anar` 可执行文件（`docs/code-organization/packages-and-umbrella.md:47`、`AGENTS.md:20`） | **出现物理偏离** | `d61f84f5` 新增 `compiler/anar` crate，在提供 HIR 级 LSP 服务的同时定义了第二个独立二进制 `[[bin]] name = "anar"`（含 `anar --check`），偏离了单二进制 `luna` 约定 |

### 7.4 横跨近三周五个关键里程碑（`10-31` → `11-02` → `11-11` → `11-12` → `11-17`）规模对账

| 评估时间节点 | 提交基线 | 活动 Crate 数 | Rust `src/` 行数 | Rust `tests/` 行数 | Rust 合计 (`src+tests`) | `library/` 已提交 `.fl` 文件 / 行数 |
|---|---|---:|---:|---:|---:|---:|
| `2026-10-31` 晚报 | `414e2017` | 30 *(含4废弃)* | `365,047` | `367,376` | `732,423` | 40 文件 / `4,271` 行 |
| `2026-11-02` 晚报 | `cd892033` | 30 *(含4废弃)* | `383,946` | `379,329` | `763,275` | 52 文件 / `4,918` 行 |
| `2026-11-11` 晚报 | `bfe8221c` | 26 | `407,656` | `396,567` | `804,223` | 53 文件 / `4,969` 行 |
| `2026-11-12` 晚报 | `3fba208b` | 27 *(新增 `fmt`)* | `433,799` | `405,238` | `839,037` | 64 文件 / `5,510` 行 |
| **`2026-11-17` 午报** | **`c127b11a`** | **28 *(新增 `anar`)* ** | **`450,562`** | **`408,458`** | **`859,020`** | **65 文件 / `5,589` 行** *(另新增 `eco/`)* |

### 7.5 午间终局客观定性结论

站在 `2026-11-17` 午间 `c127b11a` 的实测坐标上，过去五天合入的 34 笔提交呈现出清晰的两面性：

1. **已扎实落地的五项结构与工具进展**：
   - **`elaboration` 内部状态所有权显著收束**：`when`、`match`、分支探测、比较、逻辑短路与声明 NF 应用全面进入带 `poll`/`accept` 的 `RegionFrame` 栈，`declaration_inputs` 合并了槽位、传递域依赖、收集器与路由驱动，排除了固定包布局对收集器名字的伪造依赖，并消除了非声明开放 NF 头 panic 与默认值依赖域漏检；
   - **函数声明接口与可执行主体在 `NIR`、验证层与编译期 VM 三端成功解耦**：`FunctionDeclaration` 的拆出使契约蕴含证明彻底告别合成空函数体，并让源码模式泛型函数值（`Value::FunctionInstance`）与入口契约检查不再提前复制或特化函数体 AST，同时 `SourceDispatch::instances` 免除了源码调用剥离分派表的整包克隆；
   - **`std.fmt.FormatPlan.parse` 纯编译期扫描器入库**：以零文本拷贝和程序验证保证完成了 UTF-8 格式串词法切分，清理了虚构 builtin 原型；
   - **前端词法/语法诊断与恢复体系成熟**：建立了带编码、跨语言习惯识别与单遍多错误同步恢复的解析诊断层；
   - **外围编辑器工具链成型**：一次性补齐了 Tree-sitter 语法、VS Code 扩展与 HIR 阶段语言服务器。

2. **对照 `docs/` 与 `AGENTS.md` 依然悬置的七项核心差距与偏离**：
   - **源码检查帧与编译期 VM 会话之间仍缺最后一公里桥接**：`Checker` 与 `Region` 仍同步借用 HIR 且要求在启动 VM 前产出完整 `nir::Function` 主体，依赖调用期 `Type` 生产者的普通可调用签名与子句收集器正例依然失败；
   - **公开可调用输入接口与 `Any` 类型描述尚未打通**：动态 NF 具名供应 `F<.Es = Es>` 仍因类型/值擦除入口名而失败；`Any` 与 `refines { Itself :- Display } Any` 描述值无法生产和准入，致使真正的变参格式化 `println(format, ...defer std.fmt.Parse(format))` 尚未实现；
   - **内置角色特权与用户不透明 NF 空值域未变**：`BuiltinCallable`、`Role::{Opaque, Tuple, TypeList}` 与 `NormalFormArgument` 仍在，用户自定义 `Role::Opaque` NF 类型仍无具体值构造与准入机制；
   - **运行时 `str` 内存来源阻断与 `std` 动态基础设施空白未解**：`memory.rs:622, 718` 仍硬报错拦截运行时 `str`，`std` 仍无 `String`、容器与分配器；
   - **运行时依赖类型（带洞 `TypeRef`、`EnvironmentPlan`、`lift`、开放签名 `BitVec<n>`）与细粒度增量 `middle::Db` 查询本区间零推进**；
   - **`PTC` 联合 `Atom::Trait` 模型见证断层、非整数/EUF 理论重算、CMTT 普通参数异构 `Splice`、默认策略 `derive`、`^attrs.abi(.c)` 降码与宏系统本区间零推进**；
   - **新增 `compiler/anar` 独立二进制与 `docs/code-organization/packages-and-umbrella.md:47` 及 `AGENTS.md:20` 的 `luna` 单二进制 CLI 约束存在明确物理偏离**（且 `anar` 自身仅具备 HIR 级静态索引能力，同时 `eco/tree-sitter-flurry` 将 `54.7 MB` 自动生成 `parser.c` 直接纳入了版本库）。
