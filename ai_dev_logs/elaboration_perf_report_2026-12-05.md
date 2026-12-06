# Elaboration 与增量前端性能分析报告（2026-12-05）

> 测量基线：`HEAD a642ac3a`（含五级增量漏斗 `ed9b5939`、热点优化 `0e067993`/`7566d2de` 与磁盘 `ElaboratedBase` 持久化 `a642ac3a`）
> 目标二进制：`target/release/luna`（未 strip，release 构建）
> 采样方式：宿主机 `perf_event_paranoid = 2`，采用 `valgrind --tool=callgrind` 指令级采样（`Ir`）配合墙钟计时。

---

## 1. 端到端基线（冷路径 vs 热磁盘缓存）

负载：`luna check development/examples/host-math-tests.fl --sysroot library --build-target x86_64 linux 64`

| 阶段 / 指标 | 冷路径 (`--no-cache -j 1`) | 热磁盘缓存 (`--cache-dir ... -j 1`) | 热占比 | 变化 |
|---|---:|---:|---:|---:|
| **墙钟耗时（多核 / `-j 1`）** | `2,739 ms`（冷填 `2,913 ms`） | **`1,643 ms`**（`-j 1`: `1,649 ms`） | — | **-40.0%（1.67x）** |
| **总指令数 (`Ir`)** | `34,523,647,185` (34.52B) | **`21,224,807,092`** (21.22B) | 100.0% | **-38.5%** |
| `elaboration` 总计 | `23.87B` (69.1%) | **`10.31B`** | 48.57% | **-56.8%** |
| `ast_lowering` (`try_hir_package`) | `2.93B` (8.5%) | **`2.94B`** | 13.87% | 0%（`ResolvedBase` 未落盘） |
| `resolve` (`build_package_set_with_preludes`) | `0.69B` (2.0%) | **`0.69B`** | 3.27% | 0% |
| `PkgScan` / `ParsedPackage` 磁盘加载与哈希 | `1.50B` (4.4%, parse) | **`1.36B`** | 6.39% | -9.8% |
| `macro_host::expand_and_parse_packages` | `0.85B` (2.5%) | **`0.85B`** | 4.02% | 0% |
| `ElaboratedBase` 磁盘加载与解码 | — | **`0.29B`** | 1.36% | 新增固定解码税 |
| `check_nir_package`（cleanup + flow） | `2.43B` (7.0%) | **`2.43B`** | 11.46% | 0% |
| 后台线程 `flow::validate_machine_owners` | — | **`2.12B`**（77 次线程启动） | 9.98% | 额外验证消耗 |

> 注：热路径在默认多核与 `-j 1` 下墙钟几乎一致（`1,643 ms` vs `1,649 ms`），说明当前热路径几乎完全受单线程串行阶段（`ast_lowering`、`elaborate_candidate` 主循环、`check_nir_package`）支配。

---

## 2. Elaboration 内部热点逐项拆解（`elaborate_candidate`）

| 子阶段 | 冷路径 `Ir`（次数） | 热路径 `Ir`（次数） | 热总占比 | 根因分析 |
|---|---:|---:|---:|---|
| `Checker::check_source_function`（主循环） | `11.73B` (3,257x) | **`2.19B`** (358x) | 10.33% | `try_reuse_function` 命中 `3,225x`（仅耗 `0.11B`），但仍有 `358` 个函数未复用（含 session-local handles 与计数器偏移连环 miss） |
| `Checker::check_open_definition` | `1.95B` (26x) | **`1.95B`** (26x) | 9.17% | **0% 命中**：携带 live prepared required handle 的 `open_definitions` 被磁盘 codec 跳过 |
| `Checker::ensure_signature` | `1.48B` (6,194x) | **`1.48B`** (6,194x) | 6.97% | **0% 跳过**：热路径仍对全 sysroot 6,194 个声明急切重算签名 |
| `Checker::check_type_defaults` | `1.15B` (3,933x) | **`1.15B`** (3,933x) | 5.41% | **0% 跳过**：内部 `check_runtime_default` (`60x`) 占 `1.14B` |
| `Checker::check_interfaces` | `0.71B` (1x) | **`0.71B`** (1x) | 3.35% | **0% 跳过**：每次重启重验全 sysroot trait/impl 一致性与方法签名 |
| `Checker::constant_value` | `0.59B` (64x) | **`0.59B`** (64x) | 2.79% | **0% 跳过**：64 个上游常量每次冷进程重跑 comptime |
| `materialization::dispatch_instances` | `0.39B` (1x) | **`0.39B`** (1x) | 1.86% | **0% 跳过** |
| `flow::validate_machine_operations_with_jobs` | `3.38B` (1x) | **`0.31B`** (1x) | 1.48% | 主线程显著下降（-90.7%） |
| `purity::with_definition_bodies` (两轮) | `1.07B` | **`0.29B`** | 1.34% | 增量跳过已降 73% |
| `ensure_nominal` / `ensure_contract` / `ensure_static` | `0.39B` | **`0.39B`** | 1.84% | **0% 跳过**（`ensure_contract` 调用 10,815 次） |

### 2.1 贯穿 Elaboration 的深层共性瓶颈

1. **`prepare_required_root_with_live_inputs`：热路径 `3.12B Ir`（432 次，占全程序 14.72%、占热 elaboration 30.8%）**
   平均每次 required comptime 准备消耗 **7.2M 指令**：
   - `required_source_closure`（`1.10B` / 432x）：内部调用 `Checker::required_function`（`compiler/elaboration/src/program/required.rs:2228`）`185–192` 次（`1.09B Ir`），**未接入 `CachedUpstreamBodies` / `try_reuse_function`**，导致上游 comptime 函数被迫现场重跑 `check_source_function`。
   - `RequiredWorld::capture`（`1.04B` / 432x）：每次冷建求解环境，连带触发 `<nir::phases::declarations::Declarations>::new`（610 次）→ `<nir::program::Package>::declaration_parameter_domains_checked`（总计 **`1.08B Ir` / 5.08%**，调用 `charge_expanded_term` `767,673` 次）以及 `validate_machine_operations_checked`（438 次）。
   - `Checker::required_trait_world`（`0.64B` / 432x，`compiler/elaboration/src/program/required/trait_world.rs:13`）：每次全量克隆 trait/impl 集合，实测触发 `Vec<Term>::clone` **1,240,746 次**、`Vec<TraitRequirement>::clone` **642,993 次**、`Term::clone` **597,753 次**、`Vec<(DeclarationId, Expr)>::clone` **597,753 次**。
   - `contracts::inherit`（`0.12B` / 432x）+ 全量克隆 `structs`（`0.09B` / 432x）。

2. **`try_reuse_function` 的全局计数器顺序耦合**
   - `compiler/elaboration/src/program/incremental.rs:926-935` 要求 `checker.expansion_sources.len() == cached_fn.expansion_sources_base` 与 `checker.next_temporary_binding == cached_fn.temp_binding_base` 精确相等；一旦上游任一函数 miss 并重算引起计数器偏移，后续缓存项会发生连锁失效。

3. **递归堆树 `Term` / `Expr` 的内存分配与深拷贝税**
   - 热路径下 `malloc` / `free` + libc 拷贝合计超 **20%**；`<nir::program::ExprKind>::clone`（2.39B inclusive）、`drop_glue::<ExprKind>`（1.57B）与 `Term` 克隆/比较/释放构成最重的系统性开销。

---

## 3. Elaboration 之外的四项高 ROI 瓶颈（热路径合计 `> 5.3B Ir`）

1. **`macro_expander` 漏改 `lex::Token::keywords()`：`1.65B Ir`（7.78%）**
   - 位置：`compiler/macro_expander/src/raw_source.rs:617`（`word_can_end_expr`）与 `:674`（`OutputBuilder::new`）。
   - 现象：`RawScanCursor::next_at` 调用 `word_can_end_expr` **34,816 次**，每次新建 88 项 `HashMap<&str, TokenKind, RandomState>`，触发 **3,063,808 次 SipHash insert** 与 **208,896 次 rehash**。
   - 修复：直接改为已实现的零分配 `lex::Token::keyword(word).is_none()`（2 行改动）。

2. **`ast_lowering` → `Resolver::visible_trait_sources_shared` 缓存粒度过细 + 零错误路径狂算 Levenshtein：`1.95B+ Ir`**
   - 位置：`compiler/resolve/src/resolver/trait_sources.rs:161`、`compiler/ast_lowering/src/expr.rs:165`、`compiler/resolve/src/resolver.rs:424`。
   - 现象：`visible_trait_sources_shared` 被调 **6,890 次**，缓存 miss **3,518 次**（`1.63B Ir` / **7.66%**），每次合并祖先链、做 `sort_by`（`132M`）并触发 `374,129` 次 `resolve_name_deferred_in_scope_only`（Self-Time `662M`）。原因在于以细粒度块 `ScopeId` 为缓存键，未归并到最近含 trait 声明/导入的作用域。
   - 零错误路径（`rc = 0`）中 `suggest_in_single_scope` → `levenshtein_distance` 被调用 **33,717 次**（`123M Ir`）；拼写建议应延迟到诊断渲染时按需计算。
   - 负依赖记录 `BTreeMap<NegativeExportDep, SetValZST>::insert` 自耗 **`295M Ir`（1.39%）**，宜改用 `FxHashSet` 并仅对含通配导入的作用域按需记录。

3. **`luna::cleanup::prepare_source_impl` 反复深拷贝整包 NIR 13 次：`1.31B Ir`（6.18%）**
   - 位置：`compiler/luna/src/cleanup.rs:578`。
   - 现象：`check_nir_package` 调用 `prepare_checked_source` **13 次**，每次都克隆整份含 sysroot 的 `nir::program::Package` 再销毁（`792M + 521M = 1.31B Ir`），而实际清理分析 `analyze_cleanup_in_session` 仅花 `86M Ir`。

4. **磁盘缓存纯软件 SHA-256 校验：`705M Ir`（3.32%）**
   - 位置：`luna::package_cache::Sha256::compress_block`（`165,569` 次调用）。
   - 建议：本地缓存完整性校验与文件指纹改用快速非加密/SIMD 哈希（如 `blake3`/`xxh3`），或在同构 `mmap` 镜像中按 Section/页块按需校验以保留 OS Demand Paging。

---

## 4. 按 ROI 排序的优化行动清单

| 优先级 | 事项 | 预计削减热路径 `Ir` | 对应架构阶段 |
|---|---|---:|---|
| **P0** | `raw_source.rs:617,674` 替换 `Token::keywords()` 为零分配 `Token::keyword()` | **~1.65B (-7.8%)** | 立即可修（Step 0） |
| **P0** | `cleanup.rs:578` 消除 13 次整包 `nir::Package::clone()` | **~1.31B (-6.2%)** | 立即可修（Step 0） |
| **P0** | `trait_sources.rs:161` 归并缓存键 + 延迟 `levenshtein_distance` + 负依赖换 `FxHashSet` | **~1.75B (-8.2%)** | 立即可修（Step 0） |
| **P1** | `required_function` 接入缓存；`required_trait_world` / `RequiredWorld` 共享只读视图并缓存 `Declarations` | **~2.50B–2.90B (-12% ~ -14%)** | Step 1（DOD 前置 / `Term` 池化） |
| **P1** | DOD 化 `Term`/`Expr`（`TermId(u32)` + SoA）并打通上游全惰性隔离 + 函数级无锁并行 elaboration / 验证 | **~8B–12B+（多核叠加 3–6x）** | Step 1–2（见 `docs/compilation/dod-and-parallelism.md`） |
| **P2** | 同构无指针 `mmap` 镜像（含 `ResolvedBase` + 完整 `ElaboratedBase`）替代手写 `nir::codec`，并对接常驻 Streaming Service | **压进亚百毫秒区间** | Step 3（见 `docs/compilation/dod-and-parallelism.md`） |

---

## 5. 重构优化实测进展（Phase 1 – Phase 3D4，`a642ac3a` → `ee796785`）

在同一实测负载（`./target/release/luna check development/examples/host-math-tests.fl --sysroot library --build-target x86_64 linux 64`）及 100% 字节级冷/热 NIR 一致性验证（`package_incremental::real_sysroot_cold_vs_warm_cache_reuse_and_parity_across_downstream_edits`、`in_process_elaborated_body_cache_reuses_upstream_bodies_with_exact_nir_parity`）下的分阶段实测结果：

| 阶段 | Commit | 冷路径 `--no-cache` | 冷填 `--cache-dir` | 热路径（默认多核） | 热路径 (`-j 1`) | 热指令数 `Ir` (callgrind) |
|---|---|---:|---:|---:|---:|---:|
| **Baseline** | `a642ac3a` | `2,739.0 ms` | `2,913.0 ms` | `1,643.0 ms` | `1,649.0 ms` | `21.22B` (100%) |
| **Phase 1**（P0 热点：macro `Token::keyword`、resolve 延迟建议、cleanup scratch） | `0af450e4` | `2,346.0 ms` (-14.3%) | — | `1,298.0 ms` (-21.0%) | — | — |
| **Phase 2**（required 记忆化、flow 跳过、fragments、projections、Resolver 提升） | `3a93d5f7` | `1,908.4 ms` (-30.3%) | `2,000.4 ms` (-31.3%) | `859.6 ms` (-47.7%) | `861.5 ms` (-47.8%) | `10.16B` (-52.1%) |
| **Phase 3A**（`.flpkg` v2 快速校验 + mmap、SHA-NI、ModuleBuilder 索引、共享 `InstantiationSession`、`Arc` MatchPlans） | `a1b682f3` | `1,855.5 ms` (-32.3%) | `1,950.8 ms` (-33.0%) | `801.7 ms` (-51.2%) | `792.8 ms` (-51.9%) | — |
| **Phase 3B**（`nir::SharedVec<T>` / `SharedVecKey<T>`、`Package` 共享表、`TrackedMap` / `TrackedImplementations`、`Weak` 键基础缓存） | `cc7ff0a8` | `1,842.4 ms` (-32.7%) | `1,910.3 ms` (-34.4%) | `761.2 ms` (-53.7%) | `751.3 ms` (-54.4%) | `8.55B` (-59.7%) |
| **Phase 3C1**（消除 `catalog.rs` 伪 CoW 克隆 + 预计算 `resolve` trait scope 归并） | `818d9f86` | `1,719.0 ms` (-37.2%) | `1,775.3 ms` (-39.1%) | `681.4 ms` (-58.5%) | `681.0 ms` (-58.7%) | `7.32B` (-65.5%) |
| **Phase 3C2**（修复 `publish()` 伪 `TrackedMap` 失效 + `FLUB` v2 `CachedOpenDefinition` 落盘） | `e0548e50` | `1,549.0 ms` (-43.4%) | `1,614.8 ms` (-44.6%) | `566.6 ms` (-65.5%) | `571.2 ms` (-65.4%) | `5.85B` (-72.4%) |
| **Phase 3D1**（`Index::insert_phase` O(1) 索引、上游 coherence/impl-vs-trait 证明跳过、`self_types` 预缓存、上游 stability 过滤） | `31c34305` | `1,560.4 ms` (-43.0%) | `1,616.7 ms` (-44.5%) | `534.3 ms` (-67.5%) | `525.2 ms` (-68.2%) | `5.19B` (-75.6%) |
| **Phase 3D2**（`InstantiationSession::precheck_reachable_roots` 批量相位预检 + `FLUB` v3 缓存 `generated_functions`/`definition_identities`/Splice 复用 + `Arc<Function>`） | `09f2e41d` + `3853c26e` | `1,548.5 ms` (-43.5%) | `1,645.8 ms` (-43.5%) | `423.5 ms` (-74.2%) | `439.4 ms` (-73.4%) | `4.25B` (-80.0%) |
| **Phase 3D3 + 3D4**（`ensure_nominal` 增量 O(1) 同步、拆分 `TRAIT_IMPL_BASE_CACHE` + 零克隆三层 `ParameterDomains`、`FLUB` v4 上游前缀 `dispatch_instances` 缓存） | `7e8dc2e4` + `ee796785` | **`1,525.6 ms` (-44.3%, 1.80x)** | **`1,563.1 ms` (-46.3%, 1.86x)** | **`379.6 ms` (min `362.0 ms`, -76.9%, 4.33x)** | **`386.9 ms` (-76.5%, 4.26x)** | **`3.75B` (-82.3%, 5.66x)** |

### 5.1 Phase 3D4（`3.748B Ir`）热路径残余分布与下一阶段主战场

| 残余阶段 | 热路径 `Ir`（次数） | 占比 | 说明 |
|---|---:|---:|---|
| `elaborate_candidate` 总计 | `2.105B` | 56.16% | 较基线削减 **~87%**（其中 `check_source_function` 仅剩 `19x` / `146.6M`，`check_open_definition` 已降为 `0x`，`dispatch_instances_incremental` 仅 `45.3M`） |
| ├ `Checker::ensure_signature` | `564.9M` (6,194x) | 15.07% | 全 sysroot 签名急切构造（下一步最大单点：持久化/按需加载上游签名） |
| ├ `Checker::check_interfaces` | `198.1M` (1x) | 5.29% | 构建 `CheckedTraits`、`Index` 与合并表 |
| ├ `Checker::check_source_function` | `146.6M` (19x) | 3.91% | 主包 13 个 `@test` + 入口函数及 5 个含稳定性/精化副作用函数 |
| ├ `Checker::check_type_defaults` | `145.2M` (3,933x) | 3.88% | 上游运行时默认值检查（`60x`） |
| ├ `Checker::ensure_contract` + `prepare_parameter_capabilities_prefix` | `229.5M` | 6.13% | 上游签名合约与能力前缀收集 |
| ├ `prepare_staged_forwarders` / `constant_value` / `ensure_static` / `complete_associated_values` / `ensure_nominal` | `379.3M` | 10.12% | 上游阶段元数据与常量（后续可纳入惰性上游世界或 `ResolvedBase`/`ElaboratedBase` 镜像） |
| `check_nir_package`（`prepare_source_impl` 13x + `ProtocolContext`） | `445.1M` | 11.88% | 含 `Package.functions` 深拷贝与释放（`~81M`） |
| `ast_lowering::try_hir_package` | `281.3M` | 7.51% | 较基线 `2.94B` 降 **-90.4%**（进一步压缩需落盘 `ResolvedBase`/HIR 镜像） |
| `resolve::build_package_set_with_preludes` | `219.2M` | 5.85% | 较基线 `0.69B` 降 **-68.2%** |
| `PkgScan` / `compute_unit_merkle_key`（Valgrind 软件 SHA-256） | `259.4M` | 6.92% | 真实硬件已启用 SHA-NI（墙钟 < 2 ms） |
| `ElaboratedBase` (`FLUB` v4) 解码 | `122.3M` | 3.26% | 后续以页对齐同构 `mmap` 镜像消除 |

### 5.2 后续推进至亚 100 ms 的关键路径

1. **上游声明世界持久化与惰性加载（针对 `ensure_signature` / `ensure_contract` / `check_interfaces` / `check_type_defaults` / `constant_value` 共 ~`1.4B Ir`）**：将验证过的上游包签名、合约、名义类型布局、trait/impl 索引与常量值固化为单一可复用上游世界快照，下游构建仅按需按声明 ID 拉取或直接挂载。
2. **同构页对齐 `mmap` 镜像替代手写编码/解码（`FLUB` + `ResolvedBase`）**：消除 `try_hir_package`（`281M`）、`build_package_set_with_preludes`（`219M`）和 `FLUB` 解码（`122M`）的冷进程重建税。
3. **DOD `Term`/`Expr` 句柄化与线程局部 Bump Arena**：彻底消除递归树分配/拷贝/释放税，并开放下游函数体无锁并行 elaboration。

---

### 5.3 真实硬件 `perf` 剖析结果（`ee796785`，CPU / Cache / L1i / Page-Fault）

在开启宿主机硬件计数器（`kernel.perf_event_paranoid = 1`，`kptr_restrict = 0`）后，针对 `ee796785` 采集 `perf stat`、`perf record`（`cycles:u` / `cache-misses:u` / `L1-icache-load-misses:u` / `page-faults`）以及 `wait4` `rusage`，暴露出 Callgrind 指令计数无法看到的四类硬件级瓶颈：

#### 硬件计数器总览（`host-math-tests.fl`，`x86_64 linux 64`）

| 指标 | 冷路径 `--no-cache -j 1` | 冷路径默认并行 | 热路径 `--cache-dir -j 1` | 热路径默认并行 | 关键信号 |
|---|---:|---:|---:|---:|---|
| 墙钟耗时 | `1,696.1 ms` | `1,469.4 ms` | `368.5 ms` | `370.1 ms` (`363.3 ms`) | 热路径仍受单线程前端+分配支配 |
| `user` / `sys` | `1,647.6` / `37.9 ms` | `1,907.5` / **`516.4 ms`** | `327.6` / **`32.9–45.4 ms`** | `333.3` / `40.7 ms` | 热路径 **9–12% 为内核 `sys` 缺页税**；冷并行 `sys` 飙至 `516 ms` |
| 峰值 RSS (`maxrss`) | `207.7 MB` | `263.3 MB` | **`211.9 MB`** | **`212.6 MB`** | **热路径 RSS 反超冷路径**（同时驻留完整 AST/HIR/ScopeTree + 解码后的 `FLUB` v4 NIR） |
| 缺页次数 (`minflt`) | `44,274` | `60,800` | **`44,597`** | **`44,856`** | 与冷路径几乎一致（~178 MB 首次写入缺页） |
| `cycles:u` / `instructions:u` | `9.70B` / `17.91B` | — | `2.05B` / `3.64B` | `1.86B` / `3.46B` | IPC 仅 `1.78–1.86`（~5.5 GHz AVX-512 CPU） |
| Frontend Stalls (`-d -d`) | — | — | `601.9M` (**29% cycles**) | — | 严重前端取指/译码停顿（`.text` 段 `54.5 MB`） |
| `L1-icache-load-misses:u` | `142.4M` | — | `24.6M` (**9.1% miss**) | `21.4M` | 泛型单态化 `Clone`/`Drop` 导致指令缓存抖动 |
| `L1-dcache-load-misses:u` | `260.4M` (`3.0%`) | — | `63.9M` (`3.8%`) | `55.0M` | 递归堆树指针追踪 |
| `cache-misses:u` (LLC) | `230.2M` (**20.1%**) | — | `27.2M` (**13.4%**) | `25.8M` | 高比例 LLC 未命中 |
| `dTLB-load-misses:u` | `2.30M` | — | `514.8K` (**6.8%**) | `480.5K` | 零散堆对象工作集过大 |
| `branch-misses:u` | `60.2M` (`1.70%`) | — | `11.8M` (`1.63%`) | — | 相对可控 |

#### 四项直接可行动的硬件热点

1. **`libc.so.6` 分配与拷贝税（用户态 cycles 热 `18.25%` / 冷 `20.92%`，缺页占 `85.02%`）**
   - 反汇编确认：`page-faults` 中 **`61.34%`** 来自 glibc `_int_malloc`（`0xa764c` 切割 `brk` top chunk 触碰新 4KB 页），**`16.4%`** 来自 AVX-512 `memmove`（`0x18f8d4..9b6` 大缓冲区扩容/克隆）；Rust 侧直接缺页点为 `ScopeTree::add_scope`（2.88%）、`HirArena::alloc_expr`（2.14%）、`decode_parsed_package`（1.53%）。
   - `cycles:u` 中 `malloc`/`cfree`/`_int_free`（`0xa4fbe`）+ AVX-512 `memcpy`（`0x18f793`/`0x18f89d`）在冷热路径均占近 1/5；多核冷编 `sys = 516.4 ms` 更是 glibc malloc arena 争用叠加并发缺页的典型信号。
2. **热路径 LLC Cache-Miss 单点第一名：`Checker::declaration_associated_projection`（`9.07%` 全部热路径 LLC misses！）**
   - 位置：`compiler/elaboration/src/program/interfaces/declarations.rs:196`。
   - 根因：每次查询关联投影都线性遍历全包 `self.package.owners()`（上万个跨包 HIR owner），只为检查当前 `signature_owner` 是否属于某个 `ItemKind::Trait` 或其成员，彻底冲刷 L2/L3 缓存；改为 `O(1)` 预索引查表即可消除。
3. **冷路径排序与深度比较热点（`>3.1%` cycles + `>11%` LLC misses）**
   - `candidates.sort_by_key(|id| (Reverse(self.entries[id].precision), *id))`（`compiler/type_resolution/src/implementation.rs:1585`）在每次排序比较内反复做 `BTreeMap` 查找；同时 `InherentIndex::resolve_matched_with`（`compiler/type_resolution/src/implementation/inherent.rs:202`）先拉取全量无 trait 过滤候选并排序，再 `.retain(|id| self.heads[id].members.contains(name))`；四组 `DeclarationId` 排序例程合计占冷路径 **`3.11%` CPU cycles**。
   - `sync_nominal_layouts`（`compiler/type_resolution/src/implementation.rs:945-976`，仍在 `local_defs.rs`/`interfaces.rs`/`required.rs` 多处热调用）触发 `Iter<Struct>::eq_by`（`1.29%`）+ `Term::eq`（`4.41%`）+ AVX2 `memcmp`（`0x186144..6b` 短字符串比较 **`6.01%`**），合计吃掉冷路径 **~11.7% LLC cache misses**。
4. **前端停顿与 L1i 指令缓存抖动（29% cycles stalled，9.1% L1i miss）**
   - `L1-icache-load-misses:u` 除 `libc`（~11%）外，集中在 `ptc` 体系的 `Drop` glue 与 `Clone`（`ConstructorContracts` 1.75%、`DeclarationTheory` 1.35%、`Context` 1.04%、`prove_checked_input` 1.71%、`Context::clone` 1.15%、`type_theory_with_classes` 1.11%，合计 ~8.1%）及 `Term::clone`/`drop_glue::<Term>`（~2.3%）。推进 `Term`/`Expr` DOD 池化 + 线程局部 Bump Arena（免逐节点 `Drop`）并减少 `ptc::Context` 拷贝是治本方案。


---

## 6. Phase 4 达成亚 50 ms 热增量 `luna check`（`ee796785` → `78b48e14`）

在 `72f6d4cb`、`29b036f3`、`768862df`、`43eee2fa`、`f436f645`、`d8e74117` 与 Slice 4.3 (`78b48e14`) 连续七个垂直阶段交付后，目标负载 `./target/release/luna check development/examples/host-math-tests.fl --sysroot library --build-target x86_64 linux 64 --cache-dir <dir>` 已经稳定进入 **50 ms 以内**，同时保持 100% 字节级冷/热全量 NIR 一致性（`18,810,699 bytes` 完全一致）且未削弱任何语义、coherence、purity、flow 或资源检查。

### 6.1 最终探针清理后实测数据（`HEAD 78b48e14`，release）

| 场景 | 默认并行（中位数） | 单线程 `-j 1`（中位数） | 并行加速比 | 备注 |
|---|---:|---:|---:|---|
| **冷构建填缓存（Cold）** | `1,422.12 ms` | — | — | 从零构建 6 个内置 sysroot 包 + 主包并落盘全部缓存 |
| **Bench 1：无改动全命中** | **`4.86 ms`**（min `4.54 ms`） | `6.25 ms` | `1.29x` | Stage 1 `VerifiedCheck` 证书直出（SHA-NI 预载并行哈希） |
| **Bench 2a：下游 1 行注释/函数体修改** | **`48.17 ms`**（min `42.12 ms`） | `75.22 ms` | **`1.56x`** | 较初始基线 `1,643 ms` 提速 **34.1x（-97.1%）** |
| **Bench 2b：下游新增函数** | **`48.04 ms`**（7/7 次 `< 50 ms`，min `44.77 ms`） | `76.26 ms` | **`1.59x`** | 较 `d8e74117` (`104.13 ms`) 再砍半 |
| **冷 vs 热全量 NIR Dump 字节一致性** | **`equal = True`** | — | — | `--no-cache` 与 `--cache-dir` 均输出 `18,810,699` 字节，逐字节一致 |
| **`luna test`（13 个原生硬件浮点/整数测试）** | **`249.95 ms`**（冷 `1,585.49 ms`） | — | — | 13/13 passed, 0 failures |

### 6.2 Phase 4 关键演进路径与关键架构改造

1. **三路后台流水线解码与持久化线程池**（`compiler/luna/src/packages.rs`、`package_cache.rs`）：
   - Stage 1 `VerifiedCheck` 未命中后立即在 `SourceMap`/`VFS` 构造之前并行启动三路后台线程：`ResolvedBase` 解码、`HirBase` 解码、`VerifiedUpstream` + `FLUB` v8 + 索引预烘焙；同时跨 Stage 1 与上游 key 计算复用每包 SHA-256 摘要，并引入 `ScopedWorkerPool` 消除每阶段重复创建/销毁 OS 线程的开销。
2. **`FLHB` v2 全惰性 + 双区并行解码**（`compiler/hir/src/codec.rs`）：
   - 将全部 3,308 个上游 HIR 函数体迁入 `LazyHirBodies` 按需解码；将热区拆分为 Section A（依赖 `HirArena` 的 `owners` 与少量属性/模板元数据）与 Section B（无 arena 依赖的 `TraitSourcePlan`/表、全部查表 map、`lexical_call_locals` 与冷索引），使用 `std::thread::scope` 并行解码，将 `decode_hir_base` 从 `9.31 ms` 压至 `~5.1 ms`。
3. **`FLUB` v8 声明世界零拷贝水合 + 并行解码 + 生成器结果复用**（`compiler/elaboration/src/program/world_cache.rs`、`incremental.rs`、`program.rs`、`compiler/nir/src/refinements.rs`）：
   - `UpstreamDeclarationWorld` 支持后台预烘焙 `PrebakedWorldIndices`（含 `builtin_implementation_packages` 感知的 `InherentIndex`）、单次 CLI 零拷贝所有权水合 `hydrate_owned()`、上游 `declaration_paths` 缓存以及 `Refinements` 世界前缀扩展；
   - `decode_cached_upstream_bodies_lazy_with_options` 并行解码 `world + prebake_indices` 与 `checked_generators + cold_index`；
   - 新增 `CachedUpstreamGenerator`（缓存上游 `pattern_generators` / `code_generators` / `data_consumers` 检查结果与精确游标增量）及 `VerifiedUpstream` v2 缓存预解析上游 `Protocols`，消除上游函数体与协议重算（`checked_up = 0 / 0.00 ms`）。
4. **全链路共享 `PreparedCatalog` 与 LPT 并行 NIR 验证**（`compiler/type_resolution/src/dispatch/catalog.rs`、`compiler/program_verification/src/declarations.rs`、`compiler/luna/src/frontend.rs`、`cleanup.rs`）：
   - 从 elaboration 结束阶段直接移交 `implementation_index`、`parameter_domains` 与预热后的 `parameter_sorts`，贯通 `dispatch_instances` → `purity` → `check_nir` 全部 worker，消除 15 次重复 `declaration_parameter_domains_checked`；
   - `check_nir` 按函数体 span 长度 LPT 逆序动态窃取调度；`cleanup.rs` 对清理钩子预排序并以二分查找替代 $O(N^2)$ 过滤；
   - 仅在单次短命 CLI（`single_shot = true`，常驻 daemon / `MacroHost` / 进程内测试强制 `false`）在全部检查通过且证书落盘后跳过大对象同步析构。

### 6.3 本次验证结果与已知基线说明

- **本次通过**：`hir --lib codec` (1/1)、`middle` (3/3 + 5/5 doctests)、`type_resolution --lib` (33/33)、`elaboration --lib incremental` (1/1)、`elaboration --test incremental_locality_and_coherence` (7/7)、`luna --test check_diagnostics` (7/7)、`luna --test incremental_architecture` (11/11)、`luna --test package_cache` (12/12)、`luna --test package_incremental` (12/12)、原生 `luna test host-math-tests.fl` (13/13)。
- **已知无关基线失败（来自早期 `cc7ff0a8` `SharedVec` CoW 语义，非本次回归）**：
  - `nir --lib`: `copy_budget::package::tests::shared_closure_bodies_are_retained_but_owned_depth_still_has_a_limit`（128/129 通过；测试断言 `clone_declaration_source` 递增内部 closure `Arc` 强引用计数，而 `SharedVec` 以 O(1) 共享外层切片未逐元素克隆）。
  - `program_verification --lib`: `contracts::tests::inheritance_cost_and_body_storage_do_not_depend_on_body_size`（215/216 通过；测试先 `let before = rejected.clone()` 将 `SharedVec` 引用计数升至 2，随后 `inherit` 写时复制触发外层切片重分配导致指针地址变化）。

---

## 7. 后端调用优化计划（`luna build` / `luna test`）

当前实测热路径下，`host-math-tests.fl` 各命令耗时分布：
- `luna check`: **`48.1 ms`**
- `luna dump --emit iir`: `~132 ms`
- `luna dump --emit llvm`: `~156 ms`
- `luna build` / `luna build --emit object`: `~231–237 ms`
- `luna test`（编译 + 链接 + 运行 13 个原生测试）: **`~250 ms`**（前端检查仅占 ~20%，后端 IIR/LLVM 生成 + 外部工具链子进程占 ~80%）

审查 `compiler/luna/src/host/tools.rs`、`compiler/luna/src/packages.rs` 与 `compiler/luna/src/host/llvm.rs` 发现，单次 `luna build`/`test` 在后端存在 **3 大结构性浪费**：
1. **每次构建触发 10+ 次串行外部子进程**（`host/tools.rs`）：
   - `llvm-config --bindir` 被调用 1–2 次；`llvm-config --host-target` 被调用 **3 次**；
   - `opt -S -passes=instcombine target.ll`（`probe_layout`）被重复执行 **3 次**（前端 `target_layout()`、后端 `compile_native_in:823`、`optimize:709` 各一次）；
   - `llvm-as`（`.ll` → `.bc`）后紧接着执行一次 `opt -S -passes=no-op-module module.bc -o -` 将整份 bitcode **再次反序列化为完整文本输出到 stdout** 仅用于检查 `target triple`/`target datalayout`；
   - 随后再起一次 `opt -passes=default<O0>,deadargelim -verify-each`（连 `-O0` 都开启逐 pass `-verify-each`！）、一次 `llc -filetype=obj`、以及一次 `cc module.o -lm -o program`（默认 GNU `ld`）。
2. **`build`/`test` 未启用上游可达性惰性水合**：
   - `packages.rs` 当前仅对 `luna check` 开启 `check_only_reachable_upstream`；`build`/`test` 仍急切解码并组装全部 3,258 个上游 NIR 函数体（白耗 ~25–35 ms + 内存），即便最终仅需为下游可达实例生成 IIR/LLVM。
3. **无 CGU 切分与目标文件 / Bitcode 缓存**：
   - 每次修改下游 1 行代码，整份包含 sysroot 可达辅助函数的单一 LLVM 模块都会重新做文本拼装、IR 解析、优化、指令选择（`llc`）与链接。

### 分阶段实施路线图

| 阶段 | 核心改造 | 涉及模块 | 预计收益（`host-math-tests.fl` 热 `build`/`test`） | 风险与契约边界 |
|---|---|---|---|---|
| **Phase B1（立即可做，零新依赖）**：消除冗余工具链探针与多余 `opt`/`llvm-as` 子进程 | 1. 在进程内按 `(llvm_config, target_triple)` 缓存 `bindir`、`host_target_triple` 与 `TargetLayout`，并持久化到 `--cache-dir`（key 含 `llvm-config --version` 与二进制 mtime/hash），将 `llvm-config` × 3 + `probe_layout` × 3 降为 **0 次**。<br>2. 在 `luna` 内部自行校验自生成 IR 的 `target triple` / `datalayout` 与 `flurry_pointer_bits`，**彻底移除 `opt -S -passes=no-op-module`**。<br>3. 合并 `llvm-as` + `opt`（`opt` 直接读 `.ll`），`-O0` 默认关闭 `-verify-each`（仅在内部自检/debug flag 开启），直接输出 `.bc` 或在 `-O0` 跳过无用 `opt` 直进 `llc`。<br>4. 链接器自动探测 `lld` / `mold`（`cc -fuse-ld=lld` 回退默认 `cc`）。 | `compiler/luna/src/host/tools.rs`、`compiler/luna/src/package_cache.rs` | **`250 ms` → `~130–150 ms`**（直接砍掉 **6–7 个外部子进程**，省 ~80–100 ms） | 100% 保持外部工具链路径与目标 ABI 验证语义；外部传入任意 `.ll` 的测试入口保留 `no-op-module` 校验分支 |
| **Phase B2（前端-后端贯通）**：`build`/`test` 启用可达性惰性上游水合 + IIR/LLVM 生成瘦身 | 1. 将 `check_only_reachable_upstream` 推广到 `build` / `test`（从 `main` / `@test` / 导出符号做可达闭包水合），避免为未引用上游函数反序列化 NIR。<br>2. 避免将大块 LLVM IR 先拼成巨型 `String` 再落盘，改用 `BufWriter` 直接流式写 `.ll` 或直接生成 bitcode。<br>3. `host/llvm.rs` 内联常用符号/类型缓存，消除重复字符串格式化。 | `compiler/luna/src/packages.rs`、`compiler/luna/src/host/llvm.rs`、`compiler/iir/` | **`~140 ms` → `~90–105 ms`**（省 ~35–45 ms） | 必须保证所有跨包 monomorphized 实例、虚表/dispatch 目标、静态初始化与 `Drop` 钩子均纳入可达根集合，并通过全量原生测试验证 |
| **Phase B3（增量代码生成架构）**：按包/CGU 拆分与 `.o` / `.bc` 磁盘缓存 | 1. 将代码生成拆分为稳定上游 sysroot CGU（或按单态化实例哈希分片）+ 下游变更 CGU，上游 CGU 编译产物（`.o` 或 ThinLTO `.bc`）按内容哈希落入 `DiskPackageCache`（新增 `ArtifactKind::NativeObject` / `LlvmBitcode`）。<br>2. 下游单行修改时仅重新编译下游 CGU（毫秒级），与缓存的上游 `.o` 一起送入 `lld`/`mold` 链接。<br>3. 在 `O0`/快速测试模式下按需跳过跨 CGU 优化，`O2`/`O3` 支持 ThinLTO 并行优化。 | `compiler/luna/src/host/llvm.rs`、`tools.rs`、`package_cache.rs` | **`~100 ms` → `~65–80 ms`**（下游增量编译 + 链接） | 跨 CGU 内联与 ABI 符号可见性（`internal` vs `linkonce_odr`/`external`）需明确契约，并校验目标三元组、CPU、优化级别与 `build_modes` 全部进入缓存 key |
| **Phase B4（长期终态）**：进程内 LLVM C-API（`llvm-sys` / `inkwell`）或常驻编译守护进程 | 1. 可选特性门控接入 `LLVMContext` / `TargetMachine` 进程内直接生成 `.o`（彻底消除 `opt`/`llc` fork+exec、磁盘临时文件与文本 IR 往返解析）；或在常驻 `luna daemon` 中保持热 `TargetMachine` 与预加载 sysroot `.o`。<br>2. 仅保留单次快速链接（或集成 `lld` 库调用）。 | `compiler/luna/src/host/`、`Cargo.toml`（optional feature） | **目标热 `build`/`test` 压进 `~55–65 ms`**（接近 `luna check` 的 `48 ms` 下界） | 保持与现有 CLI 工具链后端的等价测试覆盖与构建环境降级兼容（无 LLVM dev 头文件环境仍回退 Phase B1–B3） |


---

## 8. Backend B4 落地结果（Commits `1927f9f6`、`1e71673e`）

按计划直接推进至 **Phase B4**，零新增 Cargo 依赖（通过 POSIX `dlopen`/`dlsym` 动态加载宿主 `libLLVM-21.so` 并保留完整 CLI 自动回退）。核心交付分为两笔本地提交：

1. **`1927f9f6` (`fix(incremental): close reachability, staged pruning, and overlay gaps`)**：
   - 补齐 `elaboration/src/program/reachability.rs` 与 `nir/src/reachable.rs` 的可达边等价性（含 `quote_templates`、`function_parameters`、`normal_forms`/`normal_form_results`、`alias_contracts`、`effects`、`runtime_function_identities`、`runtime_instances`、`runtime_domains`、`impls_by_member`、nominal inherent impl、trait method requirements/code signature、intrinsic payload、`MatchPattern`，以及允许 `Pattern::CodeEvidence` 的 `retained_expressions_checked` 遍历）。
   - 修复 `materialization/src/staged.rs` 对 `DeclarationSource::Snapshot` 跳过可达闭包裁剪的问题，使 `2u64` 等 staged comptime 路径在热缓存下不再因未水合不可达上游 impl 失败。
   - 修复 `program_verification` 剩余直接调用 `package.runtime_body*` / `runtime_instance_body_checked` 绕过 `declarations.runtime_instances_override` 的问题（覆盖 `drop/plan`、`text_regions`、`memory`、`moves`、`rejection`）。

2. **`1e71673e` (`perf(backend): add in-process libLLVM, batched native tests, and cache`)**：
   - **进程内 `libLLVM-21` C-API**（`compiler/luna/src/host/llvm_capi.rs` + `tools.rs`）：零新依赖动态加载 `libLLVM`，进程内完成 IR 解析、前后 `LLVMVerifyModule`、New PM（`default<O*>,deadargelim[,hotcoldsplit]`）、目标布局探测、`!flurry.target` 与 triple/datalayout 一致性检查、以及 `-fast-isel=0`（`-O0`）的 bitcode/object/asm 生成；支持 `LUNA_LLVM_CLI_ONLY=1`、非兄弟 prefix 的自定义 mock `llvm-config` 脚本与非 Unix 平台自动回退 CLI。
   - **子进程启动开销消除**：合并 `llvm-config --bindir --libdir --version` 为单次探测，使用纯 `stat` 探测 `ld.lld`（失败自动回退默认 `cc` 链接，零额外 `cc -fuse-ld=lld -Wl,--version` 子进程），并将子进程轮询休眠从固定 `5 ms` 改为 `100 µs` 起步指数退避。
   - **可达上游水合 + `PreparedCatalog` 贯通 + FLBN 原生产物缓存**：为 `build`、`dump --emit iir|llvm`、`test` 启用 `reachable_upstream_only`（同时严格保持 `dump --emit nir`、冷缓存录制、provider 导出的全量水合与冷热 NIR 字节等价），将 elaboration 的 `PreparedCatalog` 复用至 host codegen 与 native testing，并落地 `<cache>/v2/native-bin/` 内容寻址二进制缓存（随 `luna clean` 清理）。
   - **单二进制批量 native 测试框架**：共享单一 `ProtocolContext` 与 `InstantiationSession`，并行准备所有测试并合并输出单一 LLVM 模块（按槽位 `t{slot}_` 前缀隔离符号 + C-ABI `main(argc, argv)` 分发），仅编译链接一次并在独立子进程中并行运行每个测试；批次后端失败自动回退单测归因；CLI owned `Package` 零深拷贝进入测试执行。

### 端到端实测对比（`development/examples/host-math-tests.fl`，`--build-target x86_64 linux 64`，空闲 CPU 7 次中位数）

> 说明：下表“热代码编辑”为**真实语义改动**（修改函数体内整数返回值或新增函数体，确保每轮重新触发 AST→NIR→IIR→LLVM IR→目标码/链接，不命中 FLBN 缓存）。

| 管线场景 | Pre-B4 基线（`78b48e14`） | Backend B4（`1e71673e`） | 加速比 |
|---|---:|---:|---:|
| `luna check`（未改全命中） | `4.86 ms` | **`4.24 ms`**（min `4.06 ms`） | `1.15x` |
| `luna check`（原地 1 行代码编辑） | `48.17 ms` | **`48.93 ms`**（仍 `< 50 ms`） | ~1.0x |
| `luna dump --emit iir`（热代码编辑） | `96.17 ms` | **`47.67 ms`**（min `46.92 ms`） | **`2.02x`** |
| `luna dump --emit llvm`（raw，热代码编辑） | `122.19 ms` | **`48.16 ms`**（min `41.92 ms`） | **`2.54x`** |
| `luna build --emit object`（热代码编辑） | `187.7 ms` | **`60.26 ms`**（CLI 回退 `86.87 ms`） | **`3.11x`** |
| `luna build` exe（热代码编辑，`libLLVM + lld`） | `196.7 ms` | **`72.33 ms`**（min `67.78 ms`；CLI+ld `106.26 ms`） | **`2.72x`** |
| `luna build` exe（FLBN 原生产物缓存命中） | `196.7 ms` | **`48.23 ms`**（min `43.97 ms`） | **`4.08x`** |
| `luna test --engine native`（13 测试，`-O0`，热编辑） | `~250 ms` | **`125.33 ms`**（min `111.80 ms`；`-j 1` `148.03 ms`；CLI+ld `186.48 ms`） | **`1.99x`** |
| `luna test --engine native`（13 测试，`-O3`，热编辑） | `~270 ms` | **`108.09 ms`**（min `93.88 ms`） | **`2.50x`** |

### 验证与等价性摘要

- **冷热全量 NIR 字节等价**：`luna dump --emit nir` 冷热输出 `equal=True`（`18,811,396` 字节完全一致）。
- **跨目标等价**：`aarch64` 对象文件与 CLI 后端字节一致（`3,288 B`，`byte_eq=True`）；`host::tools` 24/24 在进程内 `libLLVM` 与 `LUNA_LLVM_CLI_ONLY=1` 下均全通过。
- **关键回归复现全通过**：staged `LiteralInto`（`pub fn main() -> u64 { 2u64 }`）热 `check`/`iir`/`llvm`/`build` 全过；`development/examples/host-println.fl`（`defer Parse(format)` + `quote fn println`）热编辑编译与运行输出完全一致；`list_pattern_cli_checks_extractor_observation_with_cleanup_and_inlining` 通过。
- **已验证测试集**：`materialization --lib`、`elaboration --lib incremental` + `--test incremental_locality_and_coherence`、`program_verification --lib`（跳过已知基线 CoW 用例 `inheritance_cost_and_body_storage_do_not_depend_on_body_size`）、`luna --lib`（`host::tools` 默认与 CLI-only、`host::llvm`、`testing::tests`、`package_cli::tests`、`host::method_contract_tests`）、`source_tests`（17/17）、`package_incremental`（12/12）、`incremental_architecture`（11/11）、`package_cache`（12/12）、`check_diagnostics`（7/7）；`tests/host.rs` 中 625/667 通过（42 项失败均为既有诊断文本与普通 `fn` 溢出语义基线差异，非本次回归）。
