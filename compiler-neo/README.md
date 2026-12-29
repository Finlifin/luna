# luna（纯 Flurry 自举编译器）

`compiler-neo/` 是纯 Flurry（`.fl`）实现的自举编译器 **`luna`** 工作区，当前由 Stage-0 Rust `luna` 构建与验证。所有核心包拓扑、DOD 数据结构、Trait / 代数效应 / Pattern View / Allocator 契约与公开 API 已直接沉淀在各包源码与头部 `{- ... -}` 契约注释中，并经 Stage-0 `luna` 静态类型检查与原生测试验证。

[Stage‑1 性能缺陷修复计划](docs/design/06-performance-repair-plan.md)按并发效率、分析效率、增量效率列出复测负载和验收条件。

## 26 包严格无环依赖图（DAG）

```text
Layer 0 — 公共底座
  base (luna_base)
    Pattern-encoded IDs / 1+31 DiskHandle / ItemRelSpan / StringPool / FnModifiers / OpPostfix
    Digest128 & Digest256 / CompilerDiag / emit_diag & spend_fuel & AmbientBuild(direct_passing)

Layer 1 — 无损前端（编译器 / fmt / lsp / manifest 共用）
  lex (luna_lex)               -> base
  syntax (luna_syntax)         -> base, lex            (SoA AstTree + StableVariantPatternView + Stage-3/4)
  fmt (luna_fmt)               -> base, lex, syntax    (无损格式化 + --% 指令 + 自验证，零中后端依赖)
  resolve (luna_resolve)       -> base, lex, syntax    (package.fl/umbrella + ExportSlot + 负依赖 + 宏钩子)
  hir (luna_hir)               -> base, lex, syntax, resolve (单文件 FileHir + 13 TakeView + Stage-5 双 Hash)

Layer 2 — FCU 终态中端（零 nir::Package，对齐 docs/compilation/fcu-architecture/00..04）
  pool (luna_pool)             -> base             (1+31 分页 SemanticPool + 16K 分块 Slab + TypeRef{core,env} + TermView + InferenceArena)
  body_ir (luna_body_ir)       -> base, pool       (扁平 SoA BodyIr + 懒 TypeRefColumn + Witness 槽 + BodyIrBudget)
  fcu (luna_fcu)               -> base, hir, pool, body_ir (24 AnalUnit + Linear InFlightGuard + 96B FnVerificationSummary + .flimg v8)
  resolution (luna_resolution) -> base, pool, body_ir, fcu (唯一权威 TraitSolver + ImplOverlay + PtcSolver)
  comptime (luna_comptime)     -> base, pool, body_ir, fcu, resolution (64-bit ComptimeVal + ComptimeArena + 无指针 Slots + 32-bit Bc + 效应回调)
  elab (luna_elab)             -> base, hir, pool, body_ir, fcu, resolution, comptime (direct_passing + await_fact/BoundedStackPool + probe_candidate + Linear TrialTx)

Layer 3A — 验证、高阶 IIR 与管线契约
  verify (luna_verify)         -> base, pool, body_ir, fcu, resolution (5 子验证器 + 私有局部 Tarjan SCC)
  iir (luna_iir)               -> base, pool, body_ir, fcu, resolution, verify (MonoKey/PhysicalKey + 84-Op IirUnit + 独立 IIR 优化 + CodegenBackend)
  pipeline (luna_pipeline)     -> base, iir        (Proposal 0013 PassDag / CguAtomKey / CguProduct / HydrationGraph 共享契约)

Layer 3B — Proposal 0013 零 LLVM 优化与链接中后端
  flow_ir (luna_flow_ir)       -> base, pool, iir, pipeline (RVSDG FlowIR + Mem2Reg/SROA + SCCP + Vectorize + Inlining)
  egraph (luna_egraph)         -> base, pool, flow_ir, pipeline (Acyclic E-Graph + Tier-0 ProofCert RulePool)
  mach_ir (luna_mach_ir)       -> base, pool, pipeline, flow_ir (SSA MachIR + DDG Sched + 3-Tier SPL-DP/Unison/Chordal RA + ra_verify)
  hydrate (luna_hydrate)       -> base, pipeline   (Path 1 热补丁 / Path 2 并行内存链接 / Path 3 有界流式 ELF64 水合)

Layer 3C — 目标后端与运行时
  flurry_rt (luna_flurry_rt)             -> base, pipeline (原生启动/OSDC 续体/分配器运行时 CGU)
  target_x86_64 (luna_target_x86_64)     -> base, pool, pipeline, flow_ir, mach_ir, hydrate (x86-64 TPDE + max-opt ISel & BitVec 编码)
  target_aarch64 (luna_target_aarch64)   -> base, pool, pipeline, flow_ir, mach_ir, hydrate (ARM64 TPDE + max-opt ISel & BitVec 编码)
  target_wasm (luna_target_wasm)         -> base, pool, pipeline, flow_ir (WebAssembly Core 2.0 发射)
  backend_llvm (luna_backend_llvm)       -> base, pool, iir, llvm_kit (全仓唯一依赖 llvm_kit 的薄适配层)

Layer 4 — 统一请求引擎与单二进制入口
  driver (luna_driver)         -> 全管线 + backend_llvm + Proposal 0013 栈 (统一 DriverEngine + 缓存/锁/链接/LSP/MCP/RPC)
  luna (bin)                   -> base, fmt, driver, cli_kit (单二进制 CLI / fmt / serve rpc / lsp / mcp)
```

## ID 与磁盘编码

`TermId` 采用 **1+31 分页虚拟地址空间**（保持 4 字节零开销 `?TermId` niche 与 8 字节 `TypeRef`）：
- `0..64`（`0x0000_0000..0x0000_0040`）：全局预驻留常量与高频基元（O(1) 零访存识别）；
- `64..2^31`（`0x0000_0040..0x8000_0000`）：本地可写 16K 分块无锁 Slab 空间（最多 131,072 块、21.4 亿项，每块拥有独立 `extra` 缓冲，2 层无锁目录 O(1) 读取）；
- `2^31..2^32-1`（`0x8000_0000..0xFFFF_FFFF`）：只读 `mmap` `.flimg` 连续虚拟挂载空间（21.4 亿项，跨无限数量上游镜像共享，64K 粗粒度目录 O(1) 定位，结构前缀入统一分片表 O(1) 去重，锚定项按单调 `decl_base..decl_end` 二分单镜像探测）；
- `0xFFFF_FFFF`：未编码空值 niche。

当前镜像格式为 [FLIM8](fcu/src/flimg.fl)。函数签名用位图记录各个变参收集器的位置，
C 的省略号标记独立保存。升级后需重新生成旧镜像。
[并发导出回归](fcu/src/concurrency_tests.fl) 比较单线程和 16 个工作线程反序提交时的完整文件，
[菱形依赖回归](fcu/src/relocation_tests.fl) 检查改变挂载顺序后共享类型与各分支类型的身份。

`.flimg` v7 为结构项和声明保存 128 位规范键。契约与验证摘要中的全局及线程局部存储引用以磁盘句柄写入，在挂载时重定位。局部位置编号保持原值，冷元数据不保存会话包编号。旧镜像需要重新生成。

`.flimg` v5 同步将单镜像项上限放宽至 `2^31`（与 31 位 `DiskHandle` 同宽），并将 `DeclTable` 记录的 ABI/内建符号索引从 `flags` 高 26 位独立为专用 31 位字段（84 字节步长）。`DiskHandle` 的最高位区分本地项和导入项，其余 31 位保存索引。密集 ID 只接收最高位为零的值，越界时受检构造器返回空值。

操作码在磁盘边界通过 `try_from` 校验，枚举值通过 `code()` 写回。类型、值、
错误行和效应行仍由语义池检查所属域。构建时需要支持离散枚举及单字段包装的
可选布局的 Stage-0，参见 [0382](../issues/0382-pattern-enum-niche/README.md) 和
[0384](../issues/0384-wrapped-enum-niche/README.md)。

## 单文件前端

在仓库根目录构建后可直接检查源码。`fmt` 默认原地写回并支持多路径输入，
`--stdout` 写标准输出，`--check` 在有差异时打印统一 diff，`-l`/`--list` 只打印路径，后两者保持只读并在发现差异时返回 1。
单独传 `-` 时读取标准输入，默认将结果写入标准输出。`--stdin-filepath PATH` 仅用于此模式，
按指定路径查找 `flurryfmt.fl`、应用忽略规则并显示差异路径，绝不写入该文件。
语义检查还支持工程目录和依赖包。

```sh
/tmp/luna-neo dev dump ast compiler-neo/base/src/modifiers.fl
/tmp/luna-neo dev dump hir library/builtin/protocols/capabilities/errors.fl
/tmp/luna-neo fmt --stdout compiler-neo/base/src/lib.fl
/tmp/luna-neo fmt --check compiler-neo/base/src/lib.fl
/tmp/luna-neo fmt -l compiler-neo/base/src/lib.fl
printf '%s\n' 'fn demo(){call()}' | /tmp/luna-neo fmt --stdin-filepath src/virtual.fl -
python3 -B compiler-neo/tests/format_stdin.py /tmp/luna-neo
```

- 语法分析器沿用手写 PEG 风格，以有序选择和前瞻区分声明与语句，用 Pratt 分别解析表达式与模式。
  解析诊断会随可恢复的树一起返回。复用顶层项前同时校验后继 token，避免漏掉新接入的 `else` 或后缀。
  跨项编辑或无法验证旧边界时，局部重解析可回退到重解析后缀或全量解析。
- `DriverResponse.sources` 保留产生诊断时的源码快照。CLI 按文件、起点、长度和错误码排序，
  再用字节跨度渲染行列、源码、多标签、注记与帮助。`diagnostic.Label.half_open` 可表示文件起点的空区间。
- 格式化读取最近的 `flurryfmt.fl`，按配置文件目录匹配忽略路径。输出前重新分词和解析，
  核对结构指纹及注释数量。方法链、二元表达式和导入列表用嵌套文档计算折行。
  独占一行或紧随左花括号的 `--% .off` 保留后续原文，直到 `--% .on`、所属右花括号或文件末尾。
  空行、长表达式换行和尾逗号的布局与 Stage-0 仍有差异。
- 清单的 PACKAGE、UMBRELLA 和依赖对象分别允许 21、5 和 8 个字段。`tier` 单独拒绝。
  清单对象的显式字段优先于展开的默认值，重复显式字段报错。工作区成员逐段检查规范路径是否仍在根目录内。
  模块树可以从 VFS 快照构建。包级解析要求导入全部解析，单文件分析允许报告缺失导入后继续。
  当前宏展开覆盖包含文件和 `define` 模板，包括具名、定长和重复捕获的嵌套调用。
  组装包时，调用方可以通过 [MacroRegistry](resolve/src/construction.fl) 注册已准备的构造宏处理器。
  选择 `MacroInput.source` 时，词法器在扫描调用正文前确定输入模式，处理器收到外层花括号之间的原始字节，
  包括空白和不符合 Flurry 词法的文本。直接依赖别名、分组导入和通配导入按调用位置的作用域生效。
  `MacroInput.peg` 由注册表准备文法并检查输入。当前还需调用方提供处理器，
  未接通从源码属性自动发现处理器并执行其 comptime 函数的完整路径。
- `dev dump <STAGE> <PATH>` 支持 `ast`、`hir`、`iir`、`flow-ir`、`mach-ir`、`flprod`、`wasm`、`llvm`、`asm` 阶段。
- `dev dump hir` 按单文件建立包根与作用域，并将声明、局部绑定、模式和 13 种 Take View 降级到扁平 HIR。
  限定名只查询目标模块可见成员。单文件 HIR 快照不加载外部包，遇到缺失模块或导入时报告 E4002 或 E4005，
  输出可用的本地 HIR 并返回 1。词法或语法出错时可用 `dev dump ast` 查看恢复后的树。
- `driver/fixtures` 保存词法、AST、格式化与 HIR 的精确快照。`fmt/src/tests.fl` 中的
  `stage_zero_repository_formatting` 列出跨代对照样本。两代编译器的树表示不同，AST 对照顶层项的种类、
  可用名称与顺序，HIR 对照源声明的种类、名称与顺序，跳过 Stage-0 的合成根。格式化对照完整输出字节。

## 工程、查询和编辑器

命令树和选项由 [cli_kit](../packages/cli_kit/) 统一解析。运行 `luna --help` 查看全部命令，
用 `luna build --help` 或 `luna query --help` 查看对应选项。运行程序时，
`luna run main.fl -- --help` 会把分隔符后的 `--help` 交给程序，并返回程序的退出码。

[命令注册](luna/src/cli.fl) 使用 `CommandTree<CliAction>`，由同一份声明生成分组帮助和分派结果。
选项按 6 组正交契约（`GlobalOpts`、`DiagOpts`、`SessionOpts`、`OverlayOpts`、`TargetOpts`、`BuildOpts`）按命令挂载，
根命令只携带 `GlobalOpts`（`-C/--dir`、`--format`、`--color`、`-q/--quiet`、`-Z`），不会污染 `explain`、`dev demangle`、`fmt` 或 `init`。
例如 `luna --quiet dev dump -j 2 hir app.fl`。跨层设置同一标量时，最内层显式值生效。
多个 overlay 与链接参数按输入顺序处理，选项值中的 `--` 和 `--help` 保持原义。
编译器内部实验性旋钮统一收口在 `-Z KEY[=VAL]`，可通过 `luna dev help-z` 列出全部旋钮与说明。

在仓库根目录运行以下示例。`new` 创建新目录，`init` 初始化现有目录。
包管理命令统一收口在 `luna pkg`，支持本地路径、工作区成员和 sysroot 依赖，并以 `-C/--dir` 定位项目根目录。
`pkg add` 修改可直接编辑的清单对象。`pkg lock --check` 和 `--locked` 在依赖漂移时报告差异并返回失败。

```sh
tool=/tmp/luna-neo
dir=$(mktemp -d)
"$tool" new "$dir/my-lib" --lib
mkdir "$dir/app"
"$tool" init "$dir/app" --bin
"$tool" pkg add -C "$dir/app" "$dir/my-lib" --alias bytes
"$tool" pkg tree -C "$dir/app"
"$tool" pkg lock -C "$dir/app"
"$tool" pkg lock -C "$dir/app" --check
"$tool" pkg info -C "$dir/app" --locked --format json
"$tool" clean --cache-dir "$dir/cache"
```

CLI 与 MCP/RPC 查询输入及结构化 JSON 结果统一使用从 1 开始的 Unicode 标量行列号，并附带半开字节区间 `[byte_start, byte_end)`。
只有 LSP（`serve lsp`）在边界层转换为从 0 开始的 UTF-16 `line`/`character`。`refactor rename` 默认写回受影响文件，传入 `--dry-run` 仅输出补丁而不写盘。
`--overlay` 从另一个文件读入替代内容，`--overlay-json` 文件与 MCP/RPC 的 `overlays` 字段均接受路径到源码字符串的 JSON 对象或 `[{"path":"a.fl","text":"…"}]` 数组。兼容 `content` 作为 `text` 的别名，两者不可同时提供。
`explain --list` 列出诊断目录，`--stage` 可过滤阶段。查询 `E4xxx` 等分组可读概述。
诊断报告与全部结构化 JSON 输出统一携带 `schema_version: 1` 信封，不再二次转义内嵌 JSON。`span` 中的行列从 1 开始，列按 Unicode 标量计算，
`byte_start` 和 `byte_end` 则是相对于源文件起点的半开字节区间。
文件以换行符结束时，结构化位置把 EOF 记作下一行第 1 列。终端源码片段遵循 Stage 0 的 Ariadne 0.5.1 渲染规则。
LSP 的 `range` 和跨文件 `relatedInformation` 使用从 0 开始的 UTF-16 位置。

终端的 `text` 和 `concise` 默认采用 `-Z diag-order=target`，先显示目标包的错误，
再显示其他错误，最后显示警告和提示。同组内保持规范源码顺序。多根工作区不猜测首选包。
JSON 和 JSONL 默认采用 `-Z diag-order=source`，保留规范顺序和原有截断前缀。
两种顺序可在四种格式中显式选择。`--errors-first` 在源码顺序下把错误提前，保留各组内部顺序。

已知正在编辑的文件时，加 `-Z diag-focus=PATH` 或 `-Z diag-focus=PATH:LINE` 优先显示该文件（及覆盖该行）的错误，行号从 1 开始。
如果删去分支后错误标在上方的 `match`，指定行没有错误时会优先显示距离该行最近的错误。
距离相同的错误保持源码顺序。文件按当前工作目录解析，未匹配的文件回退至目标包。
聚焦启用目标优先顺序，不能与显式 `-Z diag-order=source` 同用。
例如只看此次调用位置的首条错误时可运行以下命令。

```sh
luna check app -Z diag-focus=app/src/main.fl:15 --max-diagnostics 1
```

前端只合并级别、错误码、主位置、消息、标签、注记、帮助与修复建议全部一致的报告。
不同调用点或关联声明仍各自保留。聚焦不会删除其他文件的诊断，也不会修改驻留缓存。
四种输出格式都先排序再应用 `--max-diagnostics`。限额为 0 仍报告总数及省略数，退出状态按完整结果确定。
当驱动确认前置步骤阻止函数体检查时，文本会提示 `Check incomplete`，
JSON 报告和 JSONL 摘要附带 `incomplete`，其中 `blocked_at` 说明中止阶段，
`body_pass_started` 为 `false`，有入口路径时附带 `entry`。缺少该字段不能证明每个函数都已检查。

常量或生成器初始化失败后，若签名和布局已完成，驱动会尝试对单一目标包内的独立运行时函数和测试收集诊断。
已知依赖失败初始化项的函数会跳过。发生恢复时，`incomplete.recovery_attempted` 记录尝试检查的函数体数，
`recovery_blocked` 记录因初始化依赖被跳过的函数体数。这一轮只收集 elaboration 诊断，
不发布函数体，不推进正常的契约与资源验证，不允许构建成功。修正前置问题后仍然需要完整重查。

HO-DOSL 诊断会标出回调中与契约不符的实参、引入越界效应的回调，或需要分离的两个实参。
返回值借用存储时，诊断优先使用声明中的视图名，例如 `data.buffer()`。
找不到唯一对应的视图时，保留能定位的源码名称。只有能写出完整依赖时才建议修改返回类型，
这类修改会改变接口，JSON 中标为 `maybe-incorrect`。

```sh
src=compiler-neo/driver/fixtures/wave6_query
"$tool" query outline "$src" --format json
"$tool" query def "$src/src/lib.fl:6:6" --format concise
"$tool" query refs -C "$src" load --format jsonl
"$tool" query type "$src/src/lib.fl:6:6"
"$tool" refactor rename -C "$src" --dry-run load fetch
"$tool" query expand "$dir/virtual.fl" --overlay "$dir/virtual.fl=$src/overlay.fl" --format json
"$tool" explain E1001
"$tool" dev symbolize "$tool" --lookup main --format json
```

每个常驻进程持有一个 `DriverEngine`。`luna serve lsp` 使用带 `Content-Length` 的 stdio 帧，
支持本地文件 URI 和 UTF-16 增量编辑。`luna serve mcp` 和 `luna serve rpc` 按行收发 JSON-RPC。
单条消息体上限为 16 MiB。MCP 的请求覆盖只对本次调用生效，格式化返回内容，LSP 重命名返回工作区编辑。
引擎最多保留四份已检查或已索引的工程快照。输入未变时可以复用 FCU、诊断、符号索引及映射的镜像。
LSP 导航可在其他声明报错后继续使用已恢复的绑定，检查、重命名和构建仍然要求完整结果。
常驻会话在解析后按文件哈希和引用关系失效。普通运行期函数的编辑复用独立模块的函数体、验证摘要与索引。
包配置、声明编号、类型定义、编译期输入或全局实现发生变化时重新建立语义表。
磁盘镜像只从新建的语义表和字符串池发布。损坏的引用和镜像会在首次读取错误时驱逐并从源码重算。

编辑器可以在同一批通知中创建尚未落盘的 `package.fl`、`umbrella.fl`、入口和模块。
服务端按帧顺序应用修改，按受影响的打开工程合并检查。关闭文档会恢复其磁盘版本，
依赖包的修改也会更新调用方的诊断。连续编辑通常在 35 毫秒静默后触发检查，
持续输入时每 200 毫秒尝试一次。更晚到达的编辑可能使后台检查作废。
这些时间是调度间隔，不包含编译时间。

格式化、全文语义标记、折叠范围和选区范围只需当前文档。它们读取请求之前的文本版本，
后台检查期间也能响应。其他语义查询会先处理之前待检查的修改。
使用 `$/cancelRequest` 取消尚未完成的请求时，服务端在下一处可中断点返回 `-32800`，
保留尚未发布的检查任务。已经完成的请求不会使后续复用同一 ID 的请求被取消。

查找引用会汇总打开的相关工程，去重同一声明或使用位置。跨包重命名时，
请同时打开声明所在的工程和需要更新的消费方工程。服务端逐个检查名称冲突，
全部通过后才返回工作区编辑。未打开的下游工程不在搜索范围内。
关闭声明所在工程后，消费方仍可查找依赖中的声明和引用，无法再通过消费方改名。

热查询会校验覆盖层代次、清单内容、候选路径是否存在、成员通配符匹配所用的目录项以及源码时间戳。
遇到符号链接等无法验证的清单路径时会重新发现工程。要让外部工具写盘后主动收到诊断，
客户端应转发 `workspace/didChangeWatchedFiles`，覆盖新增、删除和修改的源文件与清单。

通过符号链接目录打开工程时，服务端按打开时的实际路径识别文件，允许子目录和源文件尚未落盘。
导航和重命名沿用已打开文档的 URI。若链接改指其他工程，已打开的缓冲区仍属于原工程，
关闭再打开即可切换目标。同一实际文件只接受第一个打开路径的版本和编辑。
通过另一条路径重复打开会收到警告，查询仍读取第一个缓冲区。要切换编辑路径，请关闭后重新打开。

客户端若为 `workspace.didChangeWatchedFiles` 声明 `dynamicRegistration` 和
`relativePatternSupport`，服务端还会为 `include_str`、`include_bytes` 读取的外部文件动态注册监听。
首次读取时缺失的文件也可以触发创建后的重新检查。关闭最后一个引用该文件的工程时撤销监听。

默认显示全部诊断。显式传入 `luna serve lsp -Z lsp-ignore-resolve-errors` 或启用
`flurry.diagnostics.ignoreNameResolutionErrors` 可以隐藏 E4000 至 E4999。
该选项只影响 LSP 推送和拉取的诊断。通过 `workspace/didChangeConfiguration`
关闭选项后，未经编辑的文档也会重新显示这些错误。编译器的检查结果不变。

LSP 快速修复要求客户端支持 `workspace.workspaceEdit.documentChanges`。
请求范围与当前文档的诊断主位置或建议修改位置相交时，服务器返回携带文档版本的编辑。
例如，可以在返回表达式或函数签名处查看同一条补全返回依赖的建议。
服务端重新核对源码和建议。需要人工确认的建议以 `Review` 标识，不设为首选。

以下两个进程测试从仓库根目录运行，参数为待测编译器的路径。

```sh
cache=$(mktemp -d)
./target/release/luna build "$src/cli.fl" --sysroot library --cache-dir "$cache" -o "$dir/query-test"
./target/release/luna build compiler-neo/driver/fixtures/wave6_rpc/stdio.fl --sysroot library --cache-dir "$cache" -o "$dir/rpc-test"
"$dir/query-test" "$tool"
"$dir/rpc-test" "$tool"
```

## 验证摘要与高阶 IIR

在仓库根目录构建下方的 `/tmp/luna-neo` 后，可以用同一份源码查看泛型函数的验证摘要与具体实例。

```sh
fixture=compiler-neo/driver/fixtures/wave4/pipeline.fl
cache=$(mktemp -d)
/tmp/luna-neo check "$fixture" --cache-dir "$cache" -j 4
/tmp/luna-neo query verify -C "$fixture" choose --cache-dir "$cache"
/tmp/luna-neo dev dump iir "$fixture" --entry entry -O2
/tmp/luna-neo dev dump iir "$fixture" --entry relay -O2
/tmp/luna-neo dev dump iir compiler-neo/driver/fixtures/wave4/handler.fl -O2
```

- `check` 按函数发布 96 字节摘要和附属切片。同模块私有函数按调用图的强连通分量求解，
  整组验证成功后发布。检查模式随后释放不透明函数体。公开调用只读取声明签名与公开契约。
- `query verify` 在主包源码中按名查找函数。命中缓存时直接读取映射的声明、摘要和清理计划。
  `choose` 在泛型阶段保留条件清理，`entry` 调用的 `u32` 实例可以消去这些清理。
- `dev dump iir` 显示优化前后两份 IIR 和 CGU 缓存键。`--entry` 限定可达实例，省略时从默认根集合出发。
  `relay` 展示实际交付的运行时环境槽。对 `handler.fl` 使用 `-O0` 保留处理器，
  级别 1 至 3 会将单次转发的结果直接连到原实参。原生后端消费同一份经过校验的 IIR。
- 上述示例以独立源码模式运行。完整自举需要显式传入 `--sysroot library`。
  实现索引已保留高阶关联项的绑定器和 lambda。`builtin.mem.array` 的 `assoc Tmp` 现已通过该阶段。
  [0378](../issues/0378-system-layout-abi/README.md) 涉及的 `WinPollFd` 已在本轮基线修复。
  完整标准库的诊断见下方自举实测。

## 原生产物和测试

`/tmp/luna-neo` 在 Linux x86-64 上通过 `llvm_kit` 加载 LLVM-C。可执行文件由系统
`cc`、`clang` 或 `gcc` 驱动链接。指定 `--linker` 时传入兼容的编译器驱动路径。
以下命令在仓库根目录运行，前两个程序的预期退出码都是 42。

```sh
examples=compiler-neo/driver/fixtures/wave5
/tmp/luna-neo build "$examples/app" --release -j 4 -o /tmp/luna-app
/tmp/luna-app
/tmp/luna-neo run "$examples/allocator_buffer.fl" -O0
/tmp/luna-neo test "$examples/tests.fl" --filter succeeds
/tmp/luna-neo build "$examples/capture.fl" --emit object -o /tmp/capture.o
/tmp/luna-neo dev dump llvm "$examples/main.fl" --release
/tmp/luna-neo dev dump asm "$examples/main.fl" -O0
```

- `test` 按名称子串过滤，每个用例运行在独立进程中。去掉上例中的过滤器可观察一个退出码为 7 的失败用例和后续成功用例。
  默认逐个执行。对互不依赖的用例，可用 `--test-threads=3 -j 4` 同时运行最多三个子进程。
  并发数受 `-j` 的工作线程上限约束，`--timeout-ms` 单独限制每个用例，报告按声明顺序输出。
- `build --emit` 可选 `object`、`bitcode`、`llvm`、`asm`，每次生成单个文件。独立产物按需嵌入续体运行时。
  可执行文件按 CGU 并行编译。用 `--cache-dir DIR` 选择缓存位置，`--no-cache` 禁用缓存。
  驱动用内容摘要核验 `.flobj` 和 `.flbc`，通过临时目录链接后再替换目标。
- 单根项目用 TPDE 或 max-opt 构建无调试信息的可执行文件时，默认复用输出校验记录和
  增量包（`.flinc`）。输出被删除或换用新的 `-o` 路径时，可从匹配的增量包重新生成。
  产物目录按 `--cache-dir`、`LUNA_CACHE_DIR`、`$XDG_CACHE_HOME/luna/objects`、
  `$HOME/.cache/luna/objects` 的顺序选取。省略 `--cache-dir` 时仍共享 sysroot 镜像。
- TPDE 和 max-opt 可从 `LUNA_PREBUILT_DIR` 指向的独立目录只读挂载依赖镜像。
  用相同工具链、sysroot 路径和目标特性执行一次 `build --cache-dir DIR`，保留配套的
  `.up.flimg` 与 `.up.flres`。后续构建将 `LUNA_PREBUILT_DIR` 设为该目录，另选可写的
  项目缓存目录。驱动优先使用项目中的完整依赖镜像，再查只读目录中的完整依赖或
  sysroot 镜像。源文件摘要、ABI 或镜像校验不匹配时重建项目缓存。`--no-cache`
  同时禁用镜像挂载和可执行文件复用。
- `--mode` 与 `-O` / `--lto` 联动：`debug`（默认，`-O0`）、`release-safe`（`--release`，`-O2`）、`release-fast`（`-O3` + `--lto thin`）、`release-small`（`-O2` + 体积优化）。显式传入 `-O` 或 `--lto` 仅覆写对应的代码生成参数，不反推改写 `build.mode`；`--mode` 与 `--release` 同时出现报参数冲突（退出码 2）。LLVM 23 使用 `-O2` 配合 `optsize` 或 `minsize` 表达 `-Os` 和 `-Oz`。
  `--lto thin` 需要与 LLVM 动态库版本匹配的 `opt`、`llvm-bcanalyzer` 以及可配合 lld 的 clang。
  `-L`、`-l` 和 `--link-arg` 按原顺序传给链接驱动。
- `packed.fl`、`packed_constant.fl` 和 `array.fl` 使用隔离的 `--sysroot "$examples/sysroot"`。
  同一目录的 `option_case.fl`、`option_generic.fl` 和 `option_specialized.fl` 也使用该 sysroot，
  分别覆盖嵌套可选值、泛型实现和仅对特定实参生效的自定义空值编码。
  这里的最小绑定用于验证布局和构造器身份。完整标准库的前端限制仍见上文。
- 借用型动态调用按 trait 声明顺序选择槽位。驱动收集具体实现，检查参数与返回 ABI 后生成方法表。
  捕获运行时参数或需要自有返回缓冲区的动态调用仍受限。
- 原子、标量、内存和字符串操作通过声明身份传入后端。显式栈池选择检查
  `StackPool` 实现和两端回调 ABI，IIR 记录安装作用域。原生测试覆盖 `BoundedStackPool` 的申请、归还和上层恢复。
- 调试构建从 IIR 相对位置还原行号和字节列，完整模式还记录参数与局部存储。
  合成桥接函数、内联展开链和结构化字段描述还不完整。

## 快速验证命令

在仓库根目录执行（默认缓存不可写时传 `--cache-dir /tmp/luna-neo-cache`）：

```sh
./target/release/luna test packages/llvm_kit --sysroot library --cache-dir /tmp/luna-neo-llvm-cache
./target/release/luna fmt --check compiler-neo packages/llvm_kit
./target/release/luna check compiler-neo --workspace --sysroot library --cache-dir /tmp/luna-neo-cache
./target/release/luna test compiler-neo --workspace --sysroot library --cache-dir /tmp/luna-neo-cache
./target/release/luna build compiler-neo/luna --sysroot library --cache-dir /tmp/luna-neo-cache -o /tmp/luna-neo
/tmp/luna-neo --version
```

### 诊断回归

[Stage 1 诊断体验改进计划](docs/design/09-diagnostic-ux-plan.md)列出首条报错、修复建议和依赖阻塞的目标示例及验收方法。

在仓库根目录用上一步构建的 Stage-1 执行。用 `development/cargo.py` 构建的当前 Rust 宿主提供目录与渲染对照。
目录检查会逐项比较两端的
`explain`，并扫描生产代码的码表引用。对每一组错误和修复示例，测试会让 Stage 1
实际检查两个独立文件，要求前者只出现指定诊断码，后者没有诊断。
E5003、E6004 的正向片段需要外围声明，只参加目录比对。端到端检查会实际运行负例，
单独列出还缺少 CLI 断言的诊断码。损坏的 IIR 等内部输入另由各包测试构造。

```sh
python3 -B compiler-neo/tests/diagnostic_catalog.py --stage0 target/cargo/release/luna --stage1 /tmp/luna-neo --require-complete
python3 -B compiler-neo/tests/diagnostics_e2e.py --stage0 target/cargo/release/luna --stage1 /tmp/luna-neo --strict
python3 -B compiler-neo/tests/diagnostic_ux.py --stage1 /tmp/luna-neo
python3 -B compiler-neo/tests/syntax_ux.py --stage1 /tmp/luna-neo
python3 -B compiler-neo/tests/semantic_ux.py --stage1 /tmp/luna-neo
python3 -B compiler-neo/tests/ownership_ux.py --stage1 /tmp/luna-neo
python3 -B compiler-neo/tests/ho_dosl_ux.py --stage1 /tmp/luna-neo
python3 -B compiler-neo/tests/editor_ux.py --stage1 /tmp/luna-neo
python3 -B compiler-neo/tests/grand_challenge_diagnostics.py --stage1 /tmp/luna-neo
python3 -B compiler-neo/tests/ariadne_cli.py --stage1 /tmp/luna-neo --cache target/cargo/release
python3 -B compiler-neo/tests/ariadne_parity.py --luna target/cargo/release/luna --cache target/cargo/release
```

`--strict` 要求每项具体诊断都由源码触发，且 Stage-0 对照用例返回 JSON 并匹配核心码。
去掉该参数可单独排查 Stage-1 的消息、位置、截断、LSP 和 MCP，
输出仍会列出 Stage-0 仅写入标准错误的早期失败以及两端差异。
`ariadne_cli.py` 读取 Stage 1 真实诊断及其源码，交给 Ariadne 0.5.1 绘制，逐字节核对彩色和无色终端输出，并核对 JSON 的 `rendered`。
`ariadne_parity.py` 通过宿主编译独立的渲染库用例，复用仓库的 Ariadne 输入和字节比较，只适配构建元数据和公开的标签构造接口。

## Wave 7 自举实测

### 完整 sysroot 复测（`667cd02f4`）

在 Linux x86-64 上用 Stage-0 的默认构建配置和 `-j 12` 生成 Stage-1。
Stage-0 格式检查通过，冷缓存工作区检查 17/17 包通过，复用构建缓存的工作区测试
17/17 包通过，1,482 项通过，0 失败，0 过滤，耗时 137.20 秒。
Stage-1 使用下方[真自举复现](#真自举复现)的 `hello_std.fl`，以 `-j 20` 检查完整六包。
两套源码分别从空缓存开始。耗时为单次命令墙钟秒数，峰值为子进程最大常驻集。

| Stage-1 检查输入 | 退出码 | 秒 | 峰值 RSS（KiB） | 诊断 |
| --- | ---: | ---: | ---: | --- |
| 仓库原样的 `library` | 1 | 44.361 | 139,724 | E7308 × 19、E7306 × 1、E7302 × 2 |
| 应用四份库补丁的隔离副本 | 0 | 81.516 | 144,824 | 0 错误、0 警告 |
| 同一副本复用上一行缓存 | 0 | 0.881 | 23,244 | 0 错误、0 警告 |

**M1 尚未通过。** 隔离副本用于确认迁移范围。Stage-0 仍在
[错误结果原位借用](../issues/0419-borrow-error-result/README.md)、
[析构效果投影](../issues/0422-drop-outcomes/README.md) 和
[空携带视图分离](../issues/0423-empty-carried-record/README.md)
的最小复现中分别报 E2236、E5001 和 E7307。四份补丁仅应用于独立源码副本，
保留原有 `Vec.push_raw` 实现。可以从仓库根目录复现这一对照。

```sh
study=$(mktemp -d /tmp/luna-sysroot.XXXXXXXX) || exit 1
cp -R library "$study/" || exit 1
printf '%s\n' 'use std.prelude.*;' 'pub fn main() -> u32 { 42u32 }' >"$study/hello_std.fl"
for change in issues/0419-borrow-error-result/library.patch \
              issues/0422-drop-outcomes/library.patch \
              issues/0423-empty-carried-record/vec-contract.patch \
              issues/0423-empty-carried-record/deque-contract.patch
do
    patch -d "$study" -p1 --fuzz=0 --no-backup-if-mismatch <"$change" || exit 1
done
for root in library "$study/library" "$study/library"
do
    cache="$study/migrated"
    if [ "$root" = library ]; then cache="$study/original"; fi
    /tmp/luna-stage1 check "$study/hello_std.fl" --sysroot "$root" --cache-dir "$cache" \
        -j 20 --max-diagnostics 500 --format json || [ "$root" = library ] || exit 1
done
```

用相同的四份库补丁和仓库原样的 `packages`、`ecosystem` 继续定位 M2。
Stage-1 对每个包单独运行 `test`，使用独立空缓存、`-j 16` 和最多 500 条诊断。
六包均在进入用例前失败，诊断未截断。下表仅用于定位后续阻塞。

| 包 | 秒 | 峰值 RSS（KiB） | 错误数 |
| --- | ---: | ---: | ---: |
| `index_vec` | 44.366 | 149,656 | 4 |
| `hash_kit` | 47.878 | 161,648 | 1 |
| `source_map` | 45.410 | 148,712 | 6 |
| `soa_kit` | 45.090 | 150,736 | 51 |
| `diagnostic` | 45.996 | 152,704 | 13 |
| `llvm_kit` | 55.604 | 154,812 | 33 |

| 产物 | SHA-256 |
| --- | --- |
| Stage-0 | `592c07fe84a0375f5ee5fd3b733552c19fae6ecd270607cebdb8742a76a44df9` |
| Stage-1（47,260,272 字节） | `f06766bfa1533f08b875e65b63c84325bee2f5cfa9a0993b62da9c1bfd908f62` |

本次没有生成 Stage-2 或 Stage-3，尚无固定点哈希。

### 历史基线（`0345d19a9`）

在 Linux x86-64 的 `dev` 提交 `0345d19a9` 上使用完整六包 `library`。
Stage-0 能构建 Stage-1。Stage-1 检查 sysroot 时失败，未生成 Stage-2。
各次工作区检查和测试使用独立空缓存。构建 Stage-2 复用 Stage-1 检查使用的缓存。
时间按单次命令的启动到退出计算。峰值取 Linux `getrusage(RUSAGE_CHILDREN).ru_maxrss`，
每条命令使用独立的测量进程，数值为单个子进程的最大常驻集。

| 步骤 | 退出码 | 墙钟时间（秒） | 峰值 RSS（KiB） | 结果 |
| --- | ---: | ---: | ---: | --- |
| Stage-0 格式 | 0 | 1.416 | 12,724 | 通过 |
| Stage-0 检查工作区 | 0 | 40.292 | 786,424 | 17/17 包 |
| Stage-0 测试工作区 | 0 | 143.352 | 1,181,820 | 17/17 包，769 项通过，0 失败，0 过滤 |
| Stage-0 构建 Stage-1 | 0 | 116.298 | 1,917,668 | 6,111,720 字节 |
| M1 检查完整 sysroot | 1 | 1.066 | 67,520 | 84 条诊断 |
| M2 测试 `index_vec` | 1 | 1.066 | 69,240 | 84 条诊断 |
| M2 测试 `hash_kit` | 1 | 1.266 | 79,500 | 84 条诊断 |
| M2 测试 `source_map` | 1 | 1.066 | 69,456 | 84 条诊断 |
| M2 测试 `soa_kit` | 1 | 0.765 | 66,312 | 3 条诊断 |
| M2 测试 `diagnostic` | 1 | 1.116 | 70,016 | 84 条诊断 |
| M2 测试 `llvm_kit` | 1 | 1.116 | 70,996 | 84 条诊断 |
| M3 检查工作区 | 1 | 2.318 | 146,936 | 1,120 条诊断 |
| M3 测试工作区 | 1 | 2.218 | 148,260 | 1,120 条诊断 |
| M3 构建 Stage-2 | 1 | 2.318 | 148,432 | 1,120 条诊断 |

| 产物 | 字节 | SHA-256 |
| --- | ---: | --- |
| `./target/release/luna` | 28,919,200 | `a0fcd6771c60b9c86b499358e17fe2607f87422565e84240183556de8edfd307` |
| `/tmp/luna-stage1` | 6,111,720 | `8951bf66d52831debc6e6fb9d361d4080d94f10ad29ab08ac14bb2d418df67cc` |

- M1 有 `E4101` × 10、`E5100` × 43、`E5101` × 14、`E5102` × 15、`E5108` × 1、`E5223` × 1。计数按输出中的诊断条目统计，同一位置可能重复出现。
  原先 `builtin/mem/array.fl:531` 的关联 lambda 和 `meta/data/list.fl:345` 的元组循环不再报错。
  当前首处失败在 `builtin/numeric/comparison.fl:211` 的 `TotalFloat<F>` 构造。
  其余包括 `builtin/protocols/implicit_passing.fl` 引用外层编译期绑定、
  `meta/bindings.fl` 的 IIR 与代码操作、`std/simd/bytes.fl:15` 的 `native_lanes(u8)` 求值。
- M2 六包均在测试用例运行前失败。除 `soa_kit` 外，其余五包的诊断输出与 M1 逐字节相同。
  `soa_kit/src/tuple_schema.fl:19,33` 在 `meta.structs.StructBuilder.new` 处报名称解析错误。
- M3 工作区检查有 `E4101` × 3、`E5101` × 6、`E5200` × 1111。签名和实现检查阶段已失败，工作区测试未执行用例。
  `E5200` 均指向 `nf_call`，首处在 `std/sync/atomics.fl:294` 的 `Atomic<u32>`。
  另有 `soa_kit` 中的构造器解析及类型不匹配。工作区检查、测试和构建 Stage-2 的诊断输出相同。
- M4 没有可执行的 Stage-2，未运行其格式检查、工作区检查、测试与 Stage-3 构建。
  两级二进制及其镜像和对象文件均无可比的哈希，尚未验证自举不动点。

Stage-1 在默认并行度、`-j 1` 和 `-j 4` 下分别检查 M1 和 M3，两个输入各自的诊断输出逐字节一致。
此记录使用仓库绝对路径 `/home/fin/luna`，更换目录会改变含路径的诊断文本。

| 诊断输出 | SHA-256 |
| --- | --- |
| M1 | `cda7afcf2a04e2a3ce527d45ff5886e50a9ac126258cb34fae792088f88d1cd2` |
| M3 | `8a84829b23c768513e7b9d579c4f37588ffb3bfbb11745401edbff8a440f7935` |

### 已验证的边界

- 普通 `comptime fn` 中的 `for` 支持 `'tuple_indexed` 和 `'tuple_enumerate`。
  每个元素按静态域独立检查，空元组仍检查一次循环体。普通运行时 `for` 拒绝这两种视图。
  已知元组形状可用于运行时 `inline for`，泛型编译期循环在调用时依赖源 HIR 重新特化。
- 声明收集保留高阶关联函数的声明身份、子句参数和调用签名。
  工作区先收集实现，再用完整候选集检查方法域和关联投影。验证失败会阻止函数体消费者使用索引。
- `GraphView` 分别声明节点和边权重的存储视图。
  [图借用反例](../packages/graph_kit/tests/stale/src/lib.fl) 中两个扩容后的指针读取均触发 `E7302`。
  该测试单独运行，未把预期失败输入放入正常构建。
- [0381](../issues/0381-variant-view-cache/README.md) 记录 Stage-0 在跨模块枚举标签变化后复用旧调用者对象的问题。
  同一用例在初始冷构建、插入一个标签后的增量构建和再次冷构建中分别返回 42、7 和 42。
  工作区合入独立的 Stage-0 修复 `e4afd77b4` 后，使用更新的二进制复测得到 42、42、42。

### 仍需接通的路径

- 列表、引用和位向量模式，非字面量范围端点，完整的区间穷尽证明，以及部分派生和声明展开。
- 运行时通用范围构造和跨函数迭代控制传递，通用 handler 适配，部分字符串插值和字面量协议。
- 闭包和代码片段的跨阶段环境、编译期 IIR 句柄、精确十进制浮点运算，
  完整的 SIMD 与内建操作集合及外部符号表。显式栈池的原生实现目前限于 64 位目标。
- 局部测试覆盖的操作不能替代完整标准库或编译器工作区的自举验证。

## 真自举复现

在仓库根目录使用完整的 `library` 执行。每次复测使用新的缓存根目录，
并分别记录每个进程的退出码。下面的命令允许在前一项失败后继续收集独立诊断。
下一阶段的编译器必须由本轮上一个编译器成功生成。

```sh
D=$(mktemp -d /tmp/luna-bootstrap.XXXXXX)
S0=./target/release/luna
S1=/tmp/luna-stage1
S2=/tmp/luna-stage2
S3=/tmp/luna-stage3
printf '%s\n' 'use std.prelude.*;' 'pub fn main() -> u32 { 42u32 }' >"$D/hello_std.fl"

"$S0" fmt --check compiler-neo packages/llvm_kit
"$S0" check compiler-neo --workspace --sysroot library --cache-dir "$D/cold0check" -j 4
"$S0" test compiler-neo --workspace --sysroot library --cache-dir "$D/cold0test" -j 4
"$S0" build compiler-neo/luna --release --sysroot library --cache-dir "$D/final-release" -j 4 -o "$S1" || exit 1
stat -c '%s %n' "$S1"
sha256sum "$S1"

"$S1" check "$D/hello_std.fl" --sysroot library --cache-dir "$D/c_m1"
for pkg in index_vec hash_kit source_map soa_kit diagnostic llvm_kit
do
    "$S1" test "packages/$pkg" --sysroot library --cache-dir "$D/c_$pkg"
done
"$S1" check compiler-neo --workspace --sysroot library --cache-dir "$D/c1"
"$S1" test compiler-neo --workspace --sysroot library --cache-dir "$D/c1test"
"$S1" build compiler-neo/luna --release --sysroot library --cache-dir "$D/c1" -o "$S2" || exit 1

"$S2" fmt --check compiler-neo
"$S2" check compiler-neo --workspace --sysroot library --cache-dir "$D/c2"
"$S2" test compiler-neo --workspace --sysroot library --cache-dir "$D/c2test"
"$S2" build compiler-neo/luna --release --sysroot library --cache-dir "$D/c2" -o "$S3" || exit 1
stat -c '%s %n' "$S2" "$S3"
sha256sum "$S2" "$S3"
cmp "$S2" "$S3" || exit 1
for cache in c1 c2
do
    (cd "$D/$cache" && find . -type f \( -name '*.flimg' -o -name '*.o' -o -name '*.flobj' -o -name '*.flbc' \) -print0 |
        LC_ALL=C sort -z | xargs -0r sha256sum) >"$D/$cache.sha256"
done
test -s "$D/c1.sha256" && test -s "$D/c2.sha256" && diff -u "$D/c1.sha256" "$D/c2.sha256"
```

### 如何核对诊断与重复性

检查失败时也可以独立复测诊断。以下命令复用前文的 `D` 和 `S1`，在新的缓存目录中分别运行两次检查。
每次都要核对退出码以及是否正常产生诊断。输出相同只能说明这两组输入的诊断顺序可复现。

```sh
for j in 1 4
do
    "$S1" check "$D/hello_std.fl" --sysroot library --cache-dir "$D/m1-jobs-$j" -j "$j" >"$D/m1_j$j.out" 2>&1
    echo "M1 -j $j exit $?"
    "$S1" check compiler-neo --workspace --sysroot library --cache-dir "$D/s1check-jobs-$j" -j "$j" >"$D/s1check_j$j.out" 2>&1
    echo "M3 -j $j exit $?"
done
cmp "$D/m1_j1.out" "$D/m1_j4.out"
cmp "$D/s1check_j1.out" "$D/s1check_j4.out"
```

## 已知上游与 Stage-0 边界记录

本轮使用包含 0366 至 0380 修复的 Stage-0。这一编号范围的链接保留为历史复现记录。

- `AstNodeView<map, file, .tree = tree>` 和 `HirExprView<.hir = hir>` 用具名实参指定所属树。
  使用 Arena 时同时传入与树一致的 `.A` 和 `.allocator`。诊断和源码映射可分别使用不同的分配器。
- `resolve/src/assemble.fl` 的 `build_package_set_base`、`extend_package_set` 和 `resolve_file` 仍使用默认分配器。
  后续需要同时贯通源文件计划、导入链接、冻结树复制和分配错误传播，并以自定义分配器验证构建和扩展。
- [0357](../issues/0357-quote-argument-identity/README.md)、[0358](../issues/0358-local-quote-effect-row/README.md) 和
  [0360](../issues/0360-local-quote-in-allocator-scope/README.md) 涉及运行时依赖身份、局部效应行和原生调用。
  格式化内部分析快照使用默认分配器，布局、返回文本与 diff 使用调用方分配器。
  驱动内部的源码映射与单条诊断仍使用默认分配器，响应文本和诊断列表使用调用方分配器。
- [0359](../issues/0359-enum-array-context/README.md) 记录泛型数组实参的枚举元素类型与 ABI 偏差。
- [0361](../issues/0361-packed-associated-constant/README.md) 记录打包结构关联常量的值方法读取偏差。
- [0362](../issues/0362-string-array-iteration/README.md) 记录遍历字符串数组触发的 E7305 诊断。
- [0363](../issues/0363-manifest-object-spread.md) 记录 Stage-0 对清单对象展开的解析和字段覆盖偏差。
- [0374](../issues/0374-branch-cleanup/README.md) 和 [0375](../issues/0375-loop-match-temporary/README.md)
  分别记录条件取出错误限定值载荷和循环分支内临时字符串清理时的原生崩溃。
- 冷缓存首次检查 `source_map` 依赖可能触发 [issues/0356-source-map-cold-cache-view-diagnostics.md](../issues/0356-source-map-cold-cache-view-diagnostics.md)（同缓存二次运行或先 build `compiler-neo/luna` 可绕过）。
- [0376](../issues/0376-raw-string-const/README.md) 记录 Stage-0 格式化原始字符串常量时丢失分号的问题。
- [0377](../issues/0377-consuming-loop-exit/README.md) 记录嵌套向量消费循环提前退出时的清理崩溃。
- [0379](../issues/0379-cold-release-effect.md) 记录冷缓存 release 构建中随缓存状态变化的 E7301。
- [0380](../issues/0380-summary-extra-capacity/README.md) 记录大函数验证摘要超过固定块容量时的崩溃。

## 版权与第三方致谢

Luna 的扁平列式 AST、HIR 和 IR、紧凑的指令编码、分通道语义池及函数体内存预算，
参考了 Andrew Kelley 和 Zig 贡献者开发的 [Zig 编译器](https://github.com/ziglang/zig)。
这些机制由 Luna 独立实现。上游 MIT 许可、版权归属及具体参考范围见
[第三方声明第 3 节](../THIRD_PARTY_NOTICES.md#3-language-design--compiler-mechanisms-compiler-compiler-neo-docs)。
