# 增量构建系统迁移难度评估报告（2026-11-21）

> 调研者：hydrogen（仅分析；依据 `compiler/query/`、`compiler/middle/`、`compiler/luna/src/compilation_cache.rs`、`compiler/elaboration/src/program.rs`、`compiler/elaboration/src/program/required.rs`、`compiler/luna/src/host/llvm.rs` 与 `docs/compilation/incremental-queries.md` 实代码核对）

## 1. 结论

**是的，直接迁往细粒度增量查询系统的难度确实已经明显升高。**

原因在于：[`compiler/query/`](../compiler/query/src/)（类 Salsa 增量依赖引擎）目前仅接入到 `middle` / `ast_lowering`（`HirQueryInput`）；而 `resolve`、`elaboration`、`comptime`、`program_verification` 与 `host/llvm` 均是在**非 query 化的单体可变状态**上持续演进出来的。随着最近几周大量语言特性（依赖子句、渐进 `Type`、runtime-dependent allocator、`Struct/Enum/NewtypeBuilder`、属性合并、宏展开、`static_def`）陆续落地，整条中后端已经形成了**全包级共享可变状态与顺序敏感 ID 分配**。

---

## 2. 具体增加迁移难度的 6 个结构性耦合点

### 2.1 `elaboration::program::Checker` 是巨型单体可变状态机
- 位置：`compiler/elaboration/src/program.rs`（约 8,000 行 + 40 个子模块）
- 现状：`Checker` 在一次 `elaborate_packages_for_target` 调用中，对整个 sysroot（6 个内置包）+ 用户包共享同一套数十个可变 `BTreeMap`/`BTreeSet`/`Vec`（`signatures`、`interface_signatures`、`open_functions`、`type_parameters`、`normal_parameters`、`implementation_index`、`inherent_index`、`refinements`、`runtime_domains`、`definition_attributes`、`structs`、`enums`、`newtypes` 等）。
- 影响：不存在“单个函数 / 单个类型的独立 query 边界”；任何函数的 elaboration 都可能读写或补充这些全局表。

### 2.2 顺序敏感的 ID 分配与全包快照（隐式全依赖）
- **自增游标**：`Checker` 在遍历过程中顺序分配 `definition_identities`、`next_runtime_id`、`next_temporary_binding`、`local_runtime_origin_ids`。一旦某个前置文件新增/删减一个闭包或生成结构体，后续所有无关文件的 ID 都会整体漂移，导致跨编辑的二进制/IR 缓存失效。
- **全包冷快照**：[`prepare_required_root_with_live_inputs`](../compiler/elaboration/src/program/required.rs#L1483-L1523) 在每次 required comptime 求值时，把 `Checker` 当下所有的 `structs`/`enums`/`newtypes`/`refinements`/`definition_attributes`/`runtime_domains` 全量克隆进 `n::Package`——这在依赖图上等价于“任意 comptime 求值依赖全包”。

### 2.3 进程级整包缓存粒度过粗（`luna/src/compilation_cache.rs`）
- 现状：`CompilationCache` 仅按 `(cwd, Request, canonical_entries, 文件内容)` 做进程内 LRU 整包复用。
- 影响：修改用户代码 1 行（或改动 `build.mode`/`build.feature` 任意 1 项），整个 sysroot + 用户包的解析、elaboration、验证与代码生成全部失效重跑。`build.mode` / `build.target` 尚未接入字段级 `Observation` 依赖。

### 2.4 宏展开（`macro_expander`）与 Builder 带来的动态声明生成
- **宏展开**：前置 raw-source / `TokenBuffer` 宏展开跨文件/跨 `@use` 边界生成源码或语法节点，增量系统必须同时追踪宏定义包、展开输入与生成的虚拟源码 span。
- **Definition Builder**：`StructBuilder` / `EnumBuilder` / `NewtypeBuilder` 在 comptime 执行期发布新名义身份；若没有稳定的“父声明 + 调用站点/内容哈希”锚点，极易受执行顺序影响。

### 2.5 `program_verification` 与 `host/llvm` 的单模块全量模式
- `program_verification`（`CleanupSession`、`flow::Walker`）和 `host/llvm.rs` 面向整张 `iir::Package` 工作，且 LLVM 后端把全部可达函数发射为**单一 LLVM IR 模块的 `define internal`**。
- 影响：只要改 1 个函数体，全模块都需要重新做 LLVM `opt -O3` 与 `llc`（虽然这正是现阶段 `-O3` 能做到零开销内联的原因，但与细粒度增量编译天生存在张力）。

### 2.6 `Static`（全局变量）与跨模块状态
- 新增的 `static_def` 在符号解析、初始化常量检查及未初始化流分析上也会引入包级全局符号表依赖（不过 `static` 显式标注类型且禁用于 comptime，只要禁止跨函数未标注类型推断，对增量边界的破坏其实可控）。

---

## 3. 好消息：已有可复用的增量基础设施（如何不让洞继续变深）

虽然现在整体迁移工程量较大，但仓库里已经有一些非常关键的“止损锚点”与基础组件，**不需要推倒重来**：

1. **已有基础设施**：
   - `compiler/query/`（依赖追踪、环检测、缓存淘汰）已经写好。
   - `compiler/comptime_executor/` + `luna/src/memoization.rs` 已为纯 comptime 函数建立了独立的 `KeyProtocol` / `Snapshot` 记忆化协议。
   - `docs/type/type_id.md` 刚落地的 **128 位 Merkle `type_id`** 设计天然是内容寻址／结构哈希，一旦实现，可以直接作为跨增量会话的稳定类型身份，替代自增整数 ID 漂移。

2. **分阶段迁移建议（不阻塞当前主线功能开发）**：
   - **第一阶段（先做“包级分离 + 稳定身份”，成本低收益大）**：把 6 个内置包（尤其是 `builtin`/`meta`/`attrs`/`build`/`std`）的 elaboration 产物冻结为**可序列化的包级快照（Sysroot/Package Artifact）**，用户包增量只加载预编译好的包快照，不再每次重跑全量 sysroot（直接把 0.65s 的 `luna check` 降到几十毫秒级，且无需立刻把 `Checker` 拆成函数级 Salsa query）。
   - **第二阶段（冻结顺序无关 ID）**：将 `definition_identities` / `runtime_domains` / `Generated` 类型 ID 从全局递增计数器改为 `(owner_def_id, local_index)` 或内容哈希，切断跨文件 ID 漂移。
   - **第三阶段（函数体 vs 签名分离）**：参照 `docs/compilation/incremental-queries.md`，先把 `elaboration` 拆为“签名/接口层 query”与“函数体 check query”，最后再把 LLVM 后端拆为 per-CGU（Codegen Unit）或 ThinLTO 模块。
