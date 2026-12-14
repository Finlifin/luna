# Flurry 开发入口与实现架构索引

本目录维护 `luna` 编译器与六大内置包的开发脚本、验收入口、示例、复现用例及历史架构归档。语言语义以作者确认与正式 [docs/README.md](../docs/README.md) 为权威依据，日常开发协作规范见 [AGENTS.md](../AGENTS.md)。

## 当前架构：纯 FCU 编译管线

旧的 `nir::Package`、`iir::Package`、`elaboration::Checker`、手写 `nir::codec` 与树解释器已全面退役。当前工作区运行在纯 FCU（Function/Unit-level Compilation Unit）架构之上，核心 crate 划分如下：

| 层次 | Workspace Crates | 职责 |
| --- | --- | --- |
| 词法、语法与解析 | `flurry_hash`, `symbol`, `ast`, `diagnostic`, `lex`, `parse`, `macro_expander`, `pkg_manifest`, `vfs`, `resolve`, `hir`, `ast_lowering` | 源码发现、宏展开、包清单、名称解析、HIR lowering 与相对 Span |
| 语义底座与并发查询 | `semantic_pool`, `body_ir`, `fcu`, `comptime_runtime`, `comptime_vm` | 64 路并发 `SemanticPool`（`TermId`/`TypeRef`）、扁平 SoA `BodyIr`、单飞并发 `Fcu`/`UnitSlot`/`DepGraph`、`.flimg` 零拷贝 `mmap` 镜像、无指针值引用 `ComptimeVm v2` |
| Elaboration、求解与验证 | `fcu_ptc`, `fcu_tyres`, `fcu_elab`, `fcu_verify` | PTC 命题约束求解、结构精度与一致性解析、线程局部 `UnitElab`、函数级 `FnVerify` 与 `FnVerificationSummary` |
| 优化与代码生成 | `bitvec_opt`, `pattern_automata`, `fcu_iir` | `BitVec` 代数/CEGIS 合成、决策 DAG 匹配自动机、`MonoKey -> IirUnit` 与并行 LLVM-C 代码生成 / DWARF / FL3 符号修饰 |
| 统一工具链与 IDE | `luna`, `fmt`, `anar` | `luna` 单二进制 CLI（构建/测试/包管理/Agent 查询/MCP）、格式化器 `luna fmt` 与共享分析器 `anar::WorkspaceAnalyzer`（`luna lsp` / `luna mcp`） |

详细架构规格见：

- [FCU 架构总览与实施路线](../docs/compilation/fcu-architecture/00-overview-and-roadmap.md)
- [DOD 数据布局、同构持久化与并行化架构](../docs/compilation/dod-and-parallelism.md)
- [增量编译加速架构与语言局部性约束](../docs/compilation/incremental-architecture.md)
- [Luna Agent CLI、语义查询与原生 MCP（提案 0011）](../docs/proposal/0011-luna-agent-cli-and-mcp.md)

## 开发与验证入口

| 文档 / 目录 | 用途 |
| --- | --- |
| [working-guide.md](working-guide.md) | `development/cargo.py` / `check.py` 构建与内存保护、`luna` 单二进制 CLI、验收脚本与提交流程 |
| [examples/README.md](examples/README.md) | 持续保留的源码示例与 host 原生运行入口 |
| [repros/](repros/) | 历史与回归复现输入（含 `.fl` 用例与说明） |
| [library-prototypes/README.md](library-prototypes/README.md) | 早期内置库接口原型归档（非当前 sysroot；正式内置包位于 `library/`） |

## 历史架构归档（`development/archive/`）

`development/archive/` 保存了 FCU 全面落地之前（2025 年底）的旧阶段架构审计、全链路重构草图与迁移备忘，仅作历史溯源参考，不再代表当前代码库结构或活跃任务状态：

- [架构审计](archive/architecture-audit.md) · [复核记录](archive/audit-reply.md) · [全链路架构草图](archive/architecture.md) · [迁移计划](archive/refactoring-plan.md)
- [语言契约](archive/language-contracts.md) · [一致性边界](archive/consistency-boundaries.md) · [自举编译器备忘](archive/bootstrap-lessons.md)
- [世界存储与生命周期](archive/world-storage-and-lifetimes.md) · [状态与发布协议](archive/elaboration-state-and-publication.md) · [依赖观察](archive/dependency-observations.md)
- [值、执行与发布](archive/values-staging-and-publication.md) · [可计算类型描述](archive/type-descriptions-and-admission.md) · [跨阶段 runtime 值交付](archive/runtime-value-delivery.md)
- [函数值的参数接口](archive/callable-input-interfaces.md) · [Comptime 值准入](archive/comptime-value-admission.md) · [类型引用与环境](archive/type-references-and-environments.md)
- [求解、资源与降码](archive/solvers-resources-and-lowering.md) · [Type 模型与理论证据](archive/type-models-and-theory-evidence.md) · [布局与调用 ABI](archive/layout-and-call-abi.md)
- [六包与交付](archive/libraries-and-delivery.md) · [构建与产物交付](archive/build-and-artifact-delivery.md) · [包元数据传输协议（旧 v1）](archive/build-input-protocol.md)
- [模块边界与退役](archive/module-boundaries-and-retirement.md) · [标准库演示记录](archive/std-host-foundation.md) · [文档重置记录](archive/documentation-reset.md)
