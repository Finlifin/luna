# luna（纯 Flurry 自举编译器）

`compiler-neo/` 是纯 Flurry（`.fl`）实现的自举编译器 **`luna`** 工作区，当前由 Stage-0 Rust `luna` 构建与验证。所有核心包拓扑、DOD 数据结构、Trait / 代数效应 / Pattern View / Allocator 契约与公开 API 已直接沉淀在各包源码与头部 `{- ... -}` 契约注释中，并经 Stage-0 `luna` 静态类型检查与原生测试验证。

## 17 包严格无环依赖图（DAG）

```text
Layer 0 — 公共底座
  base (luna_base)
    OptionCase IDs / 1+31 DiskHandle / ItemRelSpan / StringPool / FnModifiers / OpPostfix
    Digest128 & Digest256 / CompilerDiag / emit_diag & spend_fuel & AmbientBuild(direct_passing)

Layer 1 — 无损前端（编译器 / fmt / lsp / manifest 共用）
  lex (luna_lex)           -> base
  syntax (luna_syntax)     -> base, lex            (SoA AstTree + StableVariantPatternView + Stage-3/4)
  fmt (luna_fmt)           -> base, lex, syntax    (无损格式化 + --% 指令 + 自验证，零中后端依赖)
  resolve (luna_resolve)   -> base, lex, syntax    (package.fl/umbrella + ExportSlot + 负依赖 + 宏钩子)
  hir (luna_hir)           -> base, lex, syntax, resolve (单文件 FileHir + 13 TakeView + Stage-5 双 Hash)

Layer 2 — FCU 终态中端（零 nir::Package，对齐 docs/compilation/fcu-architecture/00..04）
  pool (luna_pool)             -> base             (8+24 SemanticPool + TypeRef{core,env} + TermView + InferenceArena)
  body_ir (luna_body_ir)       -> base, pool       (扁平 SoA BodyIr + 懒 TypeRefColumn + Witness 槽 + BodyIrBudget)
  fcu (luna_fcu)               -> base, hir, pool, body_ir (24 AnalUnit + Linear InFlightGuard + 96B FnVerificationSummary + .flimg v4)
  resolution (luna_resolution) -> base, pool, body_ir, fcu (唯一权威 TraitSolver + ImplOverlay + PtcSolver)
  comptime (luna_comptime)     -> base, pool, body_ir, fcu, resolution (64-bit ComptimeVal + ComptimeArena + 无指针 Slots + 32-bit Bc + 效应回调)
  elab (luna_elab)             -> base, hir, pool, body_ir, fcu, resolution, comptime (direct_passing + await_fact/BoundedStackPool + probe_candidate + Linear TrialTx)

Layer 3 — 验证、高阶 IIR 与严格隔离后端
  verify (luna_verify)         -> base, pool, body_ir, fcu, resolution (5 子验证器 + 私有局部 Tarjan SCC)
  iir (luna_iir)               -> base, pool, body_ir, fcu, resolution, verify (MonoKey/PhysicalKey + 82-Op IirUnit + 独立 IIR 优化 + CodegenBackend)
  backend_llvm (luna_backend_llvm) -> base, pool, iir, llvm_kit (全仓唯一依赖 llvm_kit 的薄适配层)

Layer 4 — 统一请求引擎与单二进制入口
  driver (luna_driver)         -> 全管线 + backend_llvm (统一 DriverEngine + 18 种请求 + 缓存/锁/链接)
  luna (bin)                   -> base, fmt, driver (CLI / fmt / serve rpc / lsp / mcp)
```

## 单文件前端

在仓库根目录构建后可直接检查源码。以下命令只读取文件，格式化默认写标准输出。
`--check` 在有差异时打印统一 diff，`-l` 只打印路径，两者发现差异均返回 1。
前端快照与格式化命令每次处理一个输入文件。语义检查还支持工程目录和依赖包。

```sh
/tmp/luna-neo dump compiler-neo/base/src/modifiers.fl --emit ast
/tmp/luna-neo dump library/builtin/protocols/capabilities/errors.fl --emit hir
/tmp/luna-neo fmt --emit stdout compiler-neo/base/src/lib.fl
/tmp/luna-neo fmt --check compiler-neo/base/src/lib.fl
/tmp/luna-neo fmt -l compiler-neo/base/src/lib.fl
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
  当前宏展开覆盖包含文件和 `define` 模板，包括具名、定长和重复捕获的嵌套调用。尚未接通二类构造宏的 PEG 求值。
- `dump` 的五个阶段均可写为位置参数、`--emit STAGE` 或 `--emit=STAGE`。省略阶段选择时默认输出 AST。
- `dump --emit hir` 按单文件建立包根与作用域，并将声明、局部绑定、模式和 13 种 Take View 降级到扁平 HIR。
  限定名只查询目标模块可见成员。单文件 HIR 快照不加载外部包，遇到缺失模块或导入时报告 E4002 或 E4005，
  输出可用的本地 HIR 并返回 1。词法或语法出错时可用 `--emit ast` 查看恢复后的树。
- `driver/fixtures` 保存词法、AST、格式化与 HIR 的精确快照。`fmt/src/tests.fl` 中的
  `stage_zero_repository_formatting` 列出跨代对照样本。两代编译器的树表示不同，AST 对照顶层项的种类、
  可用名称与顺序，HIR 对照源声明的种类、名称与顺序，跳过 Stage-0 的合成根。格式化对照完整输出字节。

## 工程、查询和编辑器

在仓库根目录运行以下示例。`new` 创建新目录，`init` 初始化现有目录。
包命令读取磁盘上的清单，支持本地路径、工作区成员和 sysroot 依赖。
`add` 修改可直接编辑的清单对象。`lock --check` 和 `--locked` 在依赖漂移时报告差异并返回失败。

```sh
tool=/tmp/luna-neo
dir=$(mktemp -d)
"$tool" new "$dir/my-lib" --lib
mkdir "$dir/app"
"$tool" init "$dir/app" --bin
"$tool" add "$dir/my-lib" --manifest-path "$dir/app/package.fl" --alias bytes
"$tool" tree "$dir/app"
"$tool" lock "$dir/app"
"$tool" lock "$dir/app" --check
"$tool" metadata "$dir/app" --locked --format json
"$tool" clean --cache-dir "$dir/cache"
```

CLI 与 MCP/RPC 查询输入使用从 1 开始的行列号，列按 UTF-16 代码单元计算。JSON 结果中的 `line` 和 `character` 与 LSP 一样从 0 开始。重命名输出跨文件补丁，源文件保持原样。
`--overlay` 从另一个文件读入替代内容，`--overlay-json` 文件与 MCP/RPC 的 `overlays` 字段均接受路径到源码字符串的 JSON 对象或 `[{"path":"a.fl","text":"…"}]` 数组。兼容 `content` 作为 `text` 的别名，两者不可同时提供。
`explain` 对未单独收录的诊断码给出所属阶段的概述。

```sh
src=compiler-neo/driver/fixtures/wave6_query
"$tool" outline "$src" --format json
"$tool" query def "$src/src/lib.fl:6:6" --format concise
"$tool" query refs load "$src" --format jsonl
"$tool" query type "$src/src/lib.fl:6:6"
"$tool" refactor rename load fetch "$src"
"$tool" expand "$dir/virtual.fl" --overlay "$dir/virtual.fl=$src/overlay.fl" --format json
"$tool" explain E1001
"$tool" symbolize --object "$tool" --lookup main --format json
```

每个常驻进程持有一个 `DriverEngine`。`luna lsp` 使用带 `Content-Length` 的 stdio 帧，
支持本地文件 URI 和 UTF-16 增量编辑。`luna mcp` 和 `luna serve rpc` 按行收发 JSON-RPC。
单条消息体上限为 16 MiB。MCP 的请求覆盖只对本次调用生效，格式化返回内容，LSP 重命名返回工作区编辑。
引擎最多保留四份已检查或已索引的工程快照。输入未变时可以复用 FCU、诊断、符号索引及映射的镜像。
LSP 导航可在其他声明报错后继续使用已恢复的绑定，检查、重命名和构建仍然要求完整结果。
常驻会话在解析后按文件哈希和引用关系失效。普通运行期函数的编辑复用独立模块的函数体、验证摘要与索引。
包配置、声明编号、类型定义、编译期输入或全局实现发生变化时重新建立语义表。
磁盘镜像只从新建的语义表和字符串池发布。损坏的引用和镜像会在首次读取错误时驱逐并从源码重算。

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
/tmp/luna-neo check "$fixture" --cache-dir "$cache" --threads 4
/tmp/luna-neo inspect summary choose "$fixture" --cache-dir "$cache"
/tmp/luna-neo dump iir "$fixture" --entry entry --opt-level 2
/tmp/luna-neo dump iir "$fixture" --entry relay --opt-level 2
/tmp/luna-neo dump iir compiler-neo/driver/fixtures/wave4/handler.fl --opt-level 2
```

- `check` 按函数发布 96 字节摘要和附属切片。同模块私有函数按调用图的强连通分量求解，
  整组验证成功后发布。检查模式随后释放不透明函数体。公开调用只读取声明签名与公开契约。
- `inspect summary` 在主包源码中按名查找函数。命中缓存时直接读取映射的声明、摘要和清理计划。
  `choose` 在泛型阶段保留条件清理，`entry` 调用的 `u32` 实例可以消去这些清理。
- `dump iir` 显示优化前后两份 IIR 和 CGU 缓存键。`--entry` 限定可达实例，省略时从默认根集合出发。
  `relay` 展示实际交付的运行时环境槽。对 `handler.fl` 使用 `--opt-level 0` 保留处理器，
  级别 1 至 3 会将单次转发的结果直接连到原实参。原生后端消费同一份经过校验的 IIR。
- 上述示例以独立源码模式运行。完整自举需要显式传入 `--sysroot library`。
  目前实现索引还不能处理 `builtin.mem.array` 中的高阶关联项定义，
  且 [WinPollFd 的布局属性](../issues/0378-system-layout-abi/README.md) 不满足结构体 ABI 要求。
  下方构建和测试使用 Stage-0 加载完整 sysroot。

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
/tmp/luna-neo dump llvm "$examples/main.fl" --release
/tmp/luna-neo dump asm "$examples/main.fl" -O0
```

- `test` 按名称子串过滤，每个用例运行在独立进程中。去掉上例中的过滤器可观察一个退出码为 7 的失败用例和后续成功用例。
- `build --emit` 可选 `object`、`bitcode`、`llvm`、`asm`，每次生成单个文件。独立产物按需嵌入续体运行时。
  可执行文件按 CGU 并行编译。用 `--cache-dir DIR` 选择缓存位置，`--no-cache` 禁用缓存。
  驱动用内容摘要核验 `.flobj` 和 `.flbc`，通过临时目录链接后再替换目标。
- `--release` 对应 `-O2`。LLVM 23 使用 `-O2` 配合 `optsize` 或 `minsize` 表达 `-Os` 和 `-Oz`。
  `--lto=thin` 需要与 LLVM 动态库版本匹配的 `opt`、`llvm-bcanalyzer` 以及可配合 lld 的 clang。
  `-L`、`-l` 和 `--link-arg` 按原顺序传给链接驱动。
- `packed.fl`、`packed_constant.fl` 和 `array.fl` 使用隔离的 `--sysroot "$examples/sysroot"`。
  同一目录的 `option_case.fl`、`option_generic.fl` 和 `option_specialized.fl` 也使用该 sysroot，
  分别覆盖嵌套可选值、泛型实现和仅对特定实参生效的自定义空值编码。
  这里的最小绑定用于验证布局和构造器身份。完整标准库的前端限制仍见上文。
- 动态方法表、内建操作和栈池回调目前有后端级用例。自举前端还没有完整的动态表、内建操作表
  和显式栈池选择接线。调试元数据暂未覆盖逐指令真实源位置和局部变量。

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

## 已知上游与 Stage-0 边界记录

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
- 当前 `packages/fast_num` 与 `packages/cli_kit` 在本机 Stage-0 基线上有既有检查失败，`driver` 与 `luna` 暂未在 `package.fl` 中挂接 `json_kit_neo` 与 `cli_kit`，待上游修复后再接入。
- [0376](../issues/0376-raw-string-const/README.md) 记录 Stage-0 格式化原始字符串常量时丢失分号的问题。
- [0377](../issues/0377-consuming-loop-exit/README.md) 记录嵌套向量消费循环提前退出时的清理崩溃。
- [0379](../issues/0379-cold-release-effect.md) 记录冷缓存 release 构建中随缓存状态变化的 E7301。
- [0380](../issues/0380-summary-extra-capacity/README.md) 记录大函数验证摘要超过固定块容量时的崩溃。
