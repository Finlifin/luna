---
name: flurry-dod-programming
description: >-
  Design and implement high-throughput, cache-friendly Data-Oriented Design (DOD)
  architectures in Flurry (`.fl`), distilled from the self-hosting `compiler-neo`
  compiler. Covers `discrete_tag` zero-niche handles, phantom domain wrappers,
  `quote` ownership binding, `soa_kit.SoaVec` hot/cold splits, `ExtraSlice` flat
  slabs, lazy columns, `StableVariantPatternView`, zero-walk resettable arenas,
  lock-free geometric paged SoA, on-disk mmap SIMD Swiss tables, O(1) rollback
  transactions with `Linear` guards, CSR graphs, and precise `spec fn`/`outcomes`
  views. Use when building compilers, IRs, engines, ECS, parsers, databases,
  indexers, caches, or any high-performance Flurry data structure or pass.
---

# Flurry 面向数据编程指南（`flurry-dod-programming`）

本 skill 提炼自纯 Flurry 自举编译器 **`compiler-neo/`**（17 包无环工作区，覆盖词法、AST、HIR、并发语义池、BodyIR、FCU、`.flimg` 零拷贝镜像、Comptime VM、Elaboration、验证器与 IIR）及 `packages/` 基础库，专门指导如何在 Flurry 中实现**高吞吐、低占用、类型安全且零样板**的面向数据设计（DOD）。

编写常规 Flurry 语法、惯用控制流与底层微优化时配合 [`flurry-programming`](../flurry-programming/SKILL.md)；规划对外 API、分配器签名与生态协议时配合 [`flurry-api-design`](../flurry-api-design/SKILL.md)。权威语义以 `docs/` 与 `AGENTS.md` §5 为准。

---

## 1. Flurry-Native DOD 的六大核心支柱

传统 C/Zig 式 DOD 往往用“裸整数下标 + 宏解包 + 注释里的不变量”换性能；Flurry 允许把 **DOD 物理紧凑布局** 与 **静态类型安全、可达性证明、代数数据类型级可读性** 零成本统一起来：

1. **用 `discrete_tag` + 单字段幻影包装做零开销强类型句柄，消灭 `u32` 裸下标与哨兵**
   用 `^attrs.layout.discrete_tag` 保留最高位或 `u32.MAX` 未编码，自动为 `?Id` 提供 4B niche 和受检 `try_from`；热常量与通道地址（如 `8+24` `TermId`）直接编码进位段；通过单字段幻影结构体 `Id<Tag>` / `TermHandle<Domain>` 隔离域且**保持 4B niche 不膨胀**；用 `quote` 参数把句柄静态绑定到所属容器实例（零字节运行时存储）。
2. **热冷分离双 `SoaVec` + 固定 64-bit 内联载荷 + 共享 `extra: Vec<u32>` + 稀疏/懒列**
   热区只放扫描必读的 `tag`/`op`/`data`/`core_ty`（`derive SoaRecord` + `SoaVec` 单块堆分配），冷区（`ItemRelSpan`、trivia、冷链接）与低频重字段（`envs` 懒列、`body_indices` 稀疏侧表）彻底剥离；0/1/2 元操作数直接内联进 `data: u64`，变长载荷存 `ExtraSlice` 指向连续 `extra: Vec<u32>`。
3. **用 4B `quote` 绑定 `StableVariantPatternView` 兼得 SoA 布局与 ADT `match` 可读性**
   底层坚持扁平列式存储，对外暴露 4 字节视图句柄（`{ pub id: Id }` + `quote store: *Store`），实现 `VariantPatternView` + `unsafe impl StableVariantPatternView`；在 `tag` 阶段经轻量 `Reader.valid()` 统一校验一次，上层直接写类型安全、零重复边界检查的 `match`。
4. **扁平所有权、零遍历可重置竞技场与 O(1) 投机回滚（`Linear` 凭证）**
   临时求值对象不持有独立堆分配，全部平铺进三槽竞技场（`rows`/`fields`/`data`），`reset()` 仅清零游标、100% 复用容量；多列写入遵循“全预留先行”或“失败截断回滚”；跨多存储投机执行用 `Copy` 长度快照 `Mark` + 最小 `undo_log` 打包成 `impl Linear` 事务凭证，遗漏提交/回滚在编译期直接拒绝；利用 Flurry 字段**逆序 `Drop`** 保证池化句柄先于池释放。
5. **地址稳定分页实现无锁读、`AtomicU64` 状态字与 `mmap` 原地 SIMD 检索**
   共享追加池使用 25 层几何分页目录（`Pages<RowPage>`）确保已有页永不搬迁，写者单次 `release` 存储发布，读者无锁 `acquire` 直读；热点状态机压进单个 `AtomicU64` 位段 + `Linear` 占领守卫；持久化缓存采用 4 KiB 页对齐 `mmap` + `AtomicU64` 64 KiB 块校验位图 + 末尾镜像组的原地 `Simd<u8, 16>` Swiss Table，零反序列化直查。
6. **后序扁平线性算法、精确 `spec fn` 视图与 `outcomes` 最小 `kill` 集合**
   节点按后序分配（子 ID < 父 ID），用单趟线性扫描替代深递归；图结构用两趟计数排序构 CSR（`offsets` + `edges`）配合迭代显式栈帧；拥有型 DOD 容器**不实现 `AsCell`**，而是按存储独立性拆出 `hot_view()` / `buffer()` / `meta_view()` 等具名 `spec fn` 视图，并在 `outcomes` 中只 `kill` 真正会重分配的缓冲区，让已有借用跨追加静态保持有效。

---

## 2. 场景决策矩阵（`compiler-neo` 实战蓝图）

| DOD 场景 / 瓶颈 | 首选 Flurry 模式 | `compiler-neo` 参考原型 | 延伸手册 |
|---|---|---|---|
| 密集索引 + 零开销 `?Id` + 具名空值 | `discrete_tag` 留最高位 / `u32.MAX`；`empty = 0, at: (1..0x8000_0000)` | `base/src/ids.fl`、`lex/src/token.fl` | [handles-encoding-and-views.md](references/handles-encoding-and-views.md) |
| 多域密集 ID / 同池多角色细化 | 共享 `DenseU31` + 幻影 `Id<Tag>` / `TermHandle<Domain>` + `inline when` | `body_ir/src/body_ids.fl`、`pool/src/typed_ids.fl` | [handles-encoding-and-views.md](references/handles-encoding-and-views.md) |
| 句柄跨表防串用 + 8B 紧凑区间 | `^attrs.packed.bit` + `quote map` + `requires Id<m> == Id<self>` | `packages/source_map/src/sources.fl` | [handles-encoding-and-views.md](references/handles-encoding-and-views.md) |
| 热点常量零访存 + 分通道寻址 | `discrete_tag` `[lane: 8 \| idx: 24]`（前 64 预驻留，255 留 niche） | `pool/src/term_ids.fl` | [handles-encoding-and-views.md](references/handles-encoding-and-views.md) |
| 64-bit 无装箱多态动态值 | 3-bit 低位 tag + 4-bit 立即子标签 + `f64.rotate_left(4)` | `comptime/src/val.fl` | [handles-encoding-and-views.md](references/handles-encoding-and-views.md) |
| DOD 节点/指令的 ADT 级模式匹配 | 4B `quote` 绑定 `View` + `Reader.valid()` + `StableVariantPatternView` | `syntax/src/views.fl`、`iir/src/views.fl` | [handles-encoding-and-views.md](references/handles-encoding-and-views.md) |
| 高频扫描结构冷热分层 | 热/冷双 `soa_kit.SoaVec` + `ExtraSlice` + 共享 `extra: Vec<u32>` | `lex/src/stream.fl`、`syntax/src/ast.fl`、`body_ir/src/body.fl` | [storage-soa-and-concurrency.md](references/storage-soa-and-concurrency.md) |
| 通用遍历需无视 opcode schema 找子 ID | 自描述 Packet：`[n_inputs \| child_0..n-1 \| aux_words...]` | `iir/src/unit.fl`、`iir/src/views.fl` | [storage-soa-and-concurrency.md](references/storage-soa-and-concurrency.md) |
| 99% 行为空的辅助列 | 懒分配列（`envs` 初始 0B，首次非空回填，回滚归零释放） | `body_ir/src/body.fl` (`TypeRefColumn`) | [storage-soa-and-concurrency.md](references/storage-soa-and-concurrency.md) |
| 低频重对象（仅声明/函数体拥有） | 稀疏间接表（`Vec<?u32>` -> 密集 `Vec<Heavy>`）或 `SecondaryTable` | `fcu/src/decl_columns.fl`、`syntax/src/ast.fl` | [storage-soa-and-concurrency.md](references/storage-soa-and-concurrency.md) |
| 跨编辑哈希稳定的冷源码位置 | `ItemRelSpan`（相对项起点）+ 顶层 `origins` 区间表二分还原 | `base/src/span.fl`、`hir/src/ir.fl` | [storage-soa-and-concurrency.md](references/storage-soa-and-concurrency.md) |
| 反复求值/构建的零 GC/零 Drop 竞技场 | 三槽 `rows`/`fields`/`data` + 游标 `reset()` 复用容量 | `comptime/src/arena.fl` | [storage-soa-and-concurrency.md](references/storage-soa-and-concurrency.md) |
| 并发只追加去重池（读者完全无锁） | 25 层几何分页 `Pages<RowPage>` + 单次 `release`/`acquire` 发布 | `pool/src/{pages.fl,storage.fl}` | [storage-soa-and-concurrency.md](references/storage-soa-and-concurrency.md) |
| 零拷贝磁盘缓存 + 快速哈希查找 | 4 KiB 对齐 `mmap` + `AtomicU64` 块校验位图 + 镜像组 SIMD Swiss Table | `pool/src/mapped_bytes.fl`、`fcu/src/flimg_swiss.fl` | [storage-soa-and-concurrency.md](references/storage-soa-and-concurrency.md) |
| 静态图/CFG/调用图分析 | 后序扁平遍历 + 两趟计数排序 CSR + 迭代显式栈帧 + 预解码事件表 | `verify/src/{cfg.fl,scc.fl,flow_slots.fl}` | [storage-soa-and-concurrency.md](references/storage-soa-and-concurrency.md) |
| 多列原子追加与 O(1) 投机回滚 | 预留先行 / 截断回滚；`Copy` `Mark` + `undo_log` + `Linear TrialTx` | `pool/src/inference.fl`、`body_ir/src/transaction.fl`、`elab/src/candidate.fl` | [transactions-memory-and-pitfalls.md](references/transactions-memory-and-pitfalls.md) |
| 并行流水线内存水位防爆 | 无锁 `AtomicUsize` CAS 背压器 + 按列无填充字节精确记账 | `body_ir/src/{budget.fl,columns.fl}` | [transactions-memory-and-pitfalls.md](references/transactions-memory-and-pitfalls.md) |
| 追加后保持既有借用视图不失效 | 分离 `spec fn buffer()` / `meta_view()` 与 `outcomes` 最小 `kill` | `base/src/strings.fl`、`packages/source_map/src/sources.fl` | [transactions-memory-and-pitfalls.md](references/transactions-memory-and-pitfalls.md) |

---

## 3. 资产复用 vs 自建边界（`packages/` 速查）

**能复用 `packages/` 成熟原语绝不重复造轮子**，但要认清其物理布局与并发成本边界（实测自 `compiler-neo/docs/research/packages.md`）：

| 既有包 | 适用场景 | 何时应当自建专用结构 |
|---|---|---|
| `soa_kit`（`SoaVec` / `SoaTupleVec`） | 单块堆内存、恒定 24B 头、编译期 `col(.field)` 零拷贝切片的常规热/冷 SoA 表 | 需要并发无锁读且页地址永不搬迁时 → 改用 `Pages<RowPage>` 分页 SoA |
| `index_vec`（`IndexVec` / `SecondaryTable`） | 密集数组索引与可滞后的外部稀疏属性辅表 | 稀疏域最大 ID 极大且占用率极低时 → 避免按最大 ID 扩容，改用哈希/间接表 |
| `arena_kit`（`TypedArena` / `StringArena`） | 分块追加、一次性整体释放的单阶段节点或文本池 | 需要按字节预算 O(1) 游标清零复用容量（如 VM）→ 改用三槽 `ComptimeArena` |
| `intern_kit`（`HashCons` / `ConcurrentInterner`） | 通用哈希驻留 DAG 与并发短池 | 零拷贝 `&self.buffer() str` + 同构磁盘字节 Slab → 改用连续字节 `StringPool`（避免每符号独立堆 `String`） |
| `source_map` / `mmap_kit` | 8B `quote` 绑定 span、快照定位与零拷贝文件映射 | 需按 64 KiB 块延迟校验并分窗共享 → 在 `mmap_kit.Mapping` 上包一层 `MappedBytes` |
| `rollback_kit` / `union_find` | 通用键值表撤销日志与可回滚并查集 | 跨多个纯追加 SoA 列做零分配截断回滚 → 直接用轻量 `Copy` `Mark` + 局部 `undo_log` + `Linear` 凭证 |
| `graph_kit` / `dataflow` | 可变构图转 `Csr`、`DirectedGraphView` 与 `Worklist` 不动点 | 节点本身已是后序密集 ID 时 → 两趟计数排序直构 `Cfg` CSR，省去中间邻接表堆分配 |
| `small_vec` / `thin_vec` / `slot_map` | 短列表内联、缩小外层描述符（24B→8B）、可删代际句柄 | 批量同构变长子节点 → 优先用共享 `extra: Vec<u32>` + 8B `ExtraSlice`，消灭每个节点的独立堆指针 |

---

## 4. DOD 架构与代码自检清单

交付或重构 Flurry DOD 数据结构与核心 pass 前逐项核对：

- [ ] **紧凑与 Niche**：所有句柄用 `discrete_tag` 或 `OptionCase` 验证 `Type.size_of(?Id) == Type.size_of(Id)`；无裸 `u32` 下标混用、无 `-1`/`u32.MAX` 泄漏到公开 API；布尔标志已合并为 `^attrs.packed.bit`（且 `Eq` 走整字 `'bitvec` 比较）。
- [ ] **冷热与稀疏度**：热区 `SoaVec` 不含诊断 span、源码文本、低频可选大结构；低频列采用懒分配（默认 0B）或稀疏间接索引；热循环内不按行 gather 整个大结构体，只扫所需列 `col(.tag)`。
- [ ] **内存统计与预算**：`SoaVec` 字节估算按各列真实步长之和计算（绝不乘以带对齐填充的行结构体 `size_of`）；并行流水线有显式内存背压或步数预算。
- [ ] **多列原子性与回滚**：所有同步多列写入均采用「全预留先行」或「失败 `! { ... }` 截断回滚」，无中途 `AllocErr` 导致列长脱节；跨存储投机事务由 `impl Linear` 凭证静态强制提交/回滚，且不退还防死循环燃料预算。
- [ ] **视图与稳定性**：高频解构已封装 4B `quote` 绑定 `VariantPatternView`；`Reader.valid()` 在 tag 观察处一次收口校验；仅在不可变或稳定观察期标注 `unsafe impl StableVariantPatternView`，回滚后不复用旧观察。
- [ ] **并发与持久化安全**：无锁读路径保证页地址永不搬迁且只经单次 `release`/`acquire` 发布；`mmap` 镜像写入走“临时文件 + `fsync` + 原子 `rename`”（绝不原地覆写）；磁盘结构内容哈希排除进程局部通道号、指针地址与填充字节。
- [ ] **可达性与析构顺序**：拥有型 DOD 容器不实现 `AsCell`，按独立缓冲区拆分 `spec fn` 视图并在 `outcomes` 中只 `kill` 受影响视图；持有池化句柄的结构体已按 Flurry **逆序 `Drop`** 规则将池声明在句柄字段之前；大容器实现已按职责用 `impl:name` + `impl use` 拆分。

---

## 5. 延伸参考（按需读取）

- [references/handles-encoding-and-views.md](references/handles-encoding-and-views.md) — `discrete_tag` Niche 句柄、幻影域包装、8+24 通道与 1+31 磁盘句柄、`quote` 归属约束、64-bit 旋转浮点标签值、`packed.bit`/`packed.byte` 摘要，以及 4B `StableVariantPatternView` 完整模板。
- [references/storage-soa-and-concurrency.md](references/storage-soa-and-concurrency.md) — 热冷双 `SoaVec`、`ExtraSlice` 自描述 Packet、懒列与稀疏侧表、相对偏移区间二分、三槽零遍历竞技场、25 层几何分页无锁读、单字 `AtomicU64` 状态机、`mmap` 按需块校验 + 原地 SIMD Swiss Table，以及后序 CSR / 迭代图算法。
- [references/transactions-memory-and-pitfalls.md](references/transactions-memory-and-pitfalls.md) — 多列原子写入与 `Linear` 复合回滚事务、`BodyIrBudget` 无锁背压、精确 `spec fn` / `outcomes` 借用存活证明、逆序 `Drop` 池安全、以及 `compiler-neo` 实测的 DOD 陷阱清单。
- 通用 Flurry 习惯用法与语法陷阱见 [`flurry-programming`](../flurry-programming/SKILL.md)；接口/分配器/协议设计见 [`flurry-api-design`](../flurry-api-design/SKILL.md)。
