# Stage-0 行为基线

基线 36477163b，宿主 target/release/luna 0.1.0。下表按本机 help 主题抽取用法和选项拼写，
用于差分测试选点。参数互斥、默认值、重复与空值以
[命令解析](../../../compiler/luna/src/cli/subcommands.rs)、
[兼容参数](../../../compiler/luna/src/cli.rs) 和 [分发](../../../compiler/luna/src/main.rs) 交叉核对。
帮助文本可见不代表执行路径已接通。

- 无参数、help、-h、--help 显示总帮助。-V 或 --version 单独使用。help 支持多段路径。
  普通成功返回 0，参数错误写 stderr 返回 2，执行失败返回 1，run 传递子进程退出码。
  路径、.fl 后缀或选项开头可进入旧入口。interpret 和 analyze 的旧 NIR 执行路径已退役。
- pkg/{mod,ops,sysroot,lockfile}.rs 负责 package.fl、umbrella 成员、路径依赖、sysroot 和 luna.lock。
  对照单包、按拓扑的 --workspace、-p、二进制与示例的 dev_dependencies、缺失和过期锁。
  五个隐式 prelude 去重并排除自身，std 显式导入。运行时参数在 -- 后原样传递。
- fcu_driver.rs 的 compute_package_merkle_keys 对包身份、源码、上游及核心 SCC、
  构建模式、优化、目标 triple/CPU/attrs 和调试配置求 SHA-256。flimg 目录原子写入，
  映射上游，损坏时驱逐重试。验证冷暖结果一致、改依赖失效、无关分支复用。
  package_cache.rs 为 --no-cache 分配临时目录并在退出时清理。
- fmt 支持路径递归、stdin 和配置覆盖，--check 有差异退出 1。dump 按 ast/hir/iir/llvm/asm
  分层过滤，分别对照结构、符号、依赖与截断。build 分别验证 O0/O2 和三种产物。
- serve packages-v1 使用 1 MiB 上限的十六进制 LF 帧和 S-expression 回复。
  serve rpc 支持 NDJSON / Content-Length JSON-RPC，initialize、ping、stats、
  workspace/notifyChanged、cache/clear、compiler/{check,build,test,dump,outline,query,
  inspect,eval,format,explain}、shutdown 和 exit。覆盖变更后重查和未 shutdown 退出。
- lsp.rs 接 anar/src/server.rs。stdio 下按文档版本维护打开、修改、保存和关闭的 overlay，
  测 UTF-16 定位、发布与拉取诊断、补全、悬停、签名、跳转、引用、重命名、符号、
  高亮、代码动作、格式化、折叠、选择区间、内联提示和工作区文件变更。mcp 单独走 stdio 工具协议。

## 迁移边界

|Stage-0 落点|热操作与迁移决定|
|---|---|
|lex、parse、ast_lowering、hir|保留 token 间隔、属性和恢复边界，逐种降低 take view。按文件并行，按源序合并|
|semantic_pool、fcu|共享 intern 的 core，引用端携带 substitution。单飞查询只发布完整结果，缓存用稳定身份|
|fcu_tyres/impl_select、fcu_ptc|结构精度优先，待定高精度候选阻塞低精度提交。PTC 消费类型命题|
|fcu_elab/exprs、undo、impl_scope|把 in_speculative_probe 分支集中到候选 handler。期望类型向下，兄弟实参回填，按版本唤醒延迟义务|
|body_ir、comptime_vm/world|扁平操作与额外载荷分离，解释可请求 elaboration，冻结前完成静态部分并检查可重放性|
|fcu_verify/provider、affine_cleanup|用已选 witness 检查移动、逆序清理和可达性，保留退出边清理计划|
|fcu_iir/lower、luna/host|当前 Drop 可再次调用 find_matching_trait_impl。统一交付含 LocalImplOverlay 选择的 witness，避免全局表重查遗漏局部实现。按操作族拆分代码生成|
|luna|CLI 与驻留服务共用请求模型，传输、缓存、编译和输出分开测试|

## 选项索引

- `check [<input.fl|dir>] [options]` --sysroot --workspace -p --member --locked --release --bin --example --format --max-diagnostics --no-ansi -q --quiet --overlay --overlay-json --no-sysroot --cache-dir --no-cache -j --jobs --dispatch-fuel --build-mode --target --build-target --build-feature --target-cpu --package-build-mode --package-build-target --package-build-feature --comptime-intrinsic
- `build [<input.fl|dir>] [-o <path>] [--entry <name>] [--emit executable|object|bitcode]` --output --fuel --opt-level --debug-output --debug-info -g -g0 --remap-path-prefix --host-intrinsic --host-fma --host-sqrt --host-copysign --inline-functions --list --discard-result --workspace -p --member --locked --release --bin --example --format --max-diagnostics --no-ansi -q --quiet --overlay --overlay-json --sysroot --no-sysroot --cache-dir --no-cache -j --jobs --dispatch-fuel --build-mode --target --build-target --build-feature --target-cpu --package-build-mode --package-build-target --package-build-feature --comptime-intrinsic
- `run [<input.fl|dir>] [--bin <name>] [--example <name>] [-p <pkg>] [--release] [--locked] [options] [-- <args>...]` --fuel --opt-level --debug-output --debug-info -g -g0 --remap-path-prefix --host-intrinsic --host-fma --host-sqrt --host-copysign --inline-functions --list --discard-result --workspace --member --format --max-diagnostics --no-ansi -q --quiet --overlay --overlay-json --sysroot --no-sysroot --cache-dir --no-cache -j --jobs --dispatch-fuel --build-mode --target --build-target --build-feature --target-cpu --package-build-mode --package-build-target --package-build-feature --comptime-intrinsic
- `test [<input.fl|dir>] [--engine native|reference] [--list] [--filter <text>]` --timeout-ms -o --output --fuel --opt-level --debug-output --debug-info -g -g0 --remap-path-prefix --host-intrinsic --host-fma --host-sqrt --host-copysign --inline-functions --workspace -p --member --locked --release --format --max-diagnostics --no-ansi -q --quiet --overlay --overlay-json --sysroot --no-sysroot --cache-dir --no-cache -j --jobs --dispatch-fuel --build-mode --target --build-target --build-feature --target-cpu --package-build-mode --package-build-target --package-build-feature --comptime-intrinsic
- `init [--lib | --bin | --umbrella] [--name <name>] [--namespace <ns>] [dir]`
- `new <dir> [--lib | --bin | --umbrella] [--name <name>] [--namespace <ns>]`
- `add <dep_path_or_member> [--alias <name>] [--dev] [--version <req>] [--manifest-path <path>]`
- `tree [path] [--workspace] [-p <pkg>] [--depth <n>] [--duplicates]`
- `lock [path] [--check]`
- `metadata [path] [--format json|text]`
- `outline [<path>] [--format flurry|json] [--private] [--max-items <N>] [--no-expand] [--overlay <target>=<src>] [--overlay-json <path|->] [-o <path>]`
- `query <symbol|def|refs|impls|type> [args] [options]` --max-results --why-not --format --sysroot --cache-dir --overlay --overlay-json
- `inspect <item|verify> <qualified_path> [<path>] [options]` --format --sysroot --cache-dir --overlay --overlay-json
- `expand [<path>] [--item <name>] [--line <N>] [--format flurry|json] [--overlay <target>=<src>] [--overlay-json <path|->] [-o <path>]`
- `explain [<E-code>] [--list] [--stage <stage>] [--format text|json]`
- `eval <expr> [--pkg <path>] [--comptime|--runtime] [--layout] [--format text|json] [--sysroot <path>] [--cache-dir <path>] [--overlay ...]`
- `refactor rename <file>:<line>:<col> <new_name> [--dry-run] [--format text|json] [--sysroot <path>] [--overlay ...]`
- `demangle [--verbose] [symbol ...]`
- `symbolize --object <ELF> (--address <link address> | --lookup <Flurry path>)`
- `fmt [OPTIONS] [PATH...]` --check --emit --backup -l --files-with-diff --stdin-filepath --config-path --config --print-config --color -v --verbose -q --quiet -h --help -V --version
- `lsp [options]` --stdio --sysroot --cache-dir --jobs --check --ignore-resolve-errors -h --help -V --version
- `mcp [--workspace <dir>] [--sysroot <path>] [--cache-dir <path>]`
- `clean [--cache-dir <path>]`
- `dump [<input.fl|dir>] [--emit ast|hir|iir|llvm|asm] [--item <path>] [--max-lines <N>] [--with-deps]` --entry -o --output --fuel --opt-level --debug-output --debug-info -g -g0 --remap-path-prefix --host-intrinsic --host-fma --host-sqrt --host-copysign --inline-functions --list --discard-result --workspace -p --member --locked --release --bin --example --format --max-diagnostics --no-ansi -q --quiet --overlay --overlay-json --sysroot --no-sysroot --cache-dir --no-cache -j --jobs --dispatch-fuel --build-mode --target --build-target --build-feature --target-cpu --package-build-mode --package-build-target --package-build-feature --comptime-intrinsic
- `comptime [<input.fl|dir>] --entry <name> [--definition-fuel <steps>]` --fuel -o --output --workspace -p --member --locked --release --format --max-diagnostics --no-ansi -q --quiet --overlay --overlay-json --sysroot --no-sysroot --cache-dir --no-cache -j --jobs --dispatch-fuel --build-mode --target --build-target --build-feature --target-cpu --package-build-mode --package-build-target --package-build-feature --comptime-intrinsic
- `serve packages-v1 [--cache-entries <count>]` --workspace --sysroot --cache-dir --jobs
- `packages <check|build|test|dump|comptime|interpret|analyze> [command options]` --package --primary --dependency --builtin --builtin-impl-package --with-inputs --package-metadata-v1
- `analyze <resources|text-regions> [<input.fl|dir>] [--entry <name>]` --copy-protocol --drop-protocol
- `interpret [<input.fl|dir>] [--entry <name>]` -o --output --fuel --inline-functions --list --workspace -p --member --locked --release --bin --example --format --max-diagnostics --no-ansi -q --quiet --overlay --overlay-json --sysroot --no-sysroot --cache-dir --no-cache -j --jobs --dispatch-fuel --build-mode --target --build-target --build-feature --target-cpu --package-build-mode --package-build-target --package-build-feature --comptime-intrinsic
- `help bindings` --copy-protocol --drop-protocol --splice-protocol --meta-list-type --tuple-type --array-type --maybe-uninit-storage-type --manually-drop-storage-type --index-protocol --space-apply-protocol --comptime-index-protocol --ord-protocol --eq-protocol --comptime-ord-protocol --comptime-eq-protocol --list-pattern-protocol --comptime-list-pattern-protocol --stable-list-pattern-protocol --list-pattern-endless-protocol --stable-list-pattern-endless-protocol --range-full-type --range-from-type --range-to-type --range-to-inclusive-type --range-type --range-inclusive-type --range-end-type --range-pattern-protocol --stable-range-pattern-protocol --concat-pattern-protocol --stable-concat-pattern-protocol --map-pattern-protocol --stable-map-pattern-protocol --struct-pattern-protocol --stable-struct-pattern-protocol --type-pattern-protocol --literal-into-protocol --implies-protocol --comptime-implies-protocol --deref-protocol --deref-mut-protocol --reference-protocol --implicit-passing-protocol --call-context-type --call-description-type --source-span-type --iterator-protocol --into-iterator-protocol --variadic-collector-protocol --try-variadic-collector-protocol --extended-variadic-collector-protocol --add-protocol --sub-protocol --mul-protocol --div-protocol --rem-protocol --lt-protocol --gt-protocol --neg-protocol --not-protocol --add-assign-protocol --sub-assign-protocol --mul-assign-protocol --div-assign-protocol --rem-assign-protocol --comptime-add-assign-protocol --comptime-sub-assign-protocol --comptime-mul-assign-protocol --comptime-div-assign-protocol --comptime-rem-assign-protocol --comptime-add-protocol --comptime-sub-protocol --comptime-mul-protocol --comptime-div-protocol --comptime-rem-protocol --comptime-lt-protocol --comptime-gt-protocol --comptime-neg-protocol --comptime-not-protocol --sysroot
