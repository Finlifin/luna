# 原子写入、投机回滚、可达性精确视图与实测陷阱（Transactions, Memory & Pitfalls）

DOD 把对象拆散到多列平行数组与扁平 Slab 后，最容易出错的是**部分写入导致列长错位、投机失败污染状态、扩容误杀借用视图、以及池化句柄析构顺序反转**。本手册总结 `compiler-neo` 用 Flurry 类型与资源系统静态锁死这些不变量的工程套路。

---

## 1. 多列同步写入的两种原子性范式

只要一个逻辑结构体被拆成 2 个以上平行存储（如 `hot` + `cold`、`cores` + `envs`、`bytes` + `entries`、`values` + `ranges` + `heads`），就绝不能让中途 `AllocErr` 留下长度不一致的半成品：

### 范式 A：全预留先行（优先，适合多列均支持 `try_reserve`）

原型：`pool/src/slice_table.fl`、`body_ir/src/body.fl`、`iir/src/unit.fl`、`graph_kit/src/storage.fl`

```flurry
pub fn try_append(*self, op: RawIirOp, data: u64, ty: TypeId, env: RuntimeEnvId, span: ItemRelSpan) -> !AllocErr IirInstId {
    let i = self.inst_count();
    let new_id = IirInstId.from_index(i).ok_or(AllocErr.InvalidLayout)!;

    -- 1. 全部可能失败的容量增长在修改任何长度之前完成
    self.hot.try_reserve(1usize)!;
    self.spans.try_reserve(1usize)!;
    if not env.is_empty() or not self.envs.is_empty() {
        self.envs.try_reserve(i + 1usize - self.envs.len())!;
        while self.envs.len() < i {
            self.envs.try_push(RuntimeEnvId.empty)!;
        }
        self.envs.try_push(env)!;
    }

    -- 2. 此时容量已就绪，同步提交各列
    self.hot.try_push(IirHotRow { op: op, data: data, ty: ty })!;
    self.spans.try_push(span)!;
    new_id
}
```

### 范式 B：失败截断回滚（当后置列/哈希表无法预知或不便预留时）

原型：`syntax/src/ast.fl`、`hir/src/ir.fl`、`base/src/strings.fl`、`source_map/src/sources.fl`

```flurry
let idx = self.hot.len();
self.hot.try_push(AstHotRow { tag: tag, data: data })!;
self.cold.try_push(AstColdRow { rel_span: span, token_bounds: packed_toks, links: AstLinks.EMPTY })! {
    _ as e => {
        self.hot.truncate(idx);
        return error e;
    },
}
```

### 范式 C：私有构建直到完成（适合流式单趟构建器）

原型：`lex/src/columns.fl` — 构建期间 `TokenStream` 为局部私有值，任何 `AllocErr` 早退都会直接整体 `Drop` 未发布的半成品表，调用方永远看不到错位行。

---

## 2. O(1) 零分配投机回滚与 `Linear` 复合事务

在解析前瞻、类型候选求解、约束求解、查询规划中，DOD 扁平数组相比树状堆结构拥有天然优势——**零分配快照与 O(1)/O(writes) 回滚**：

1. **纯追加多列表（`BodyIr`、`LocalScheduler`）**：
   - `checkpoint()` 仅拷贝一组 `usize` 长度 + 小头字段构成 `Copy` `Mark`（**零堆分配**）；
   - `rollback(mark)` 批量调用 `col.truncate(mark.col_len)`——保留已分配 `capacity` 作为下次投机的可复用 scratch，同时若懒列 `mark.env_len == 0` 则重置释放；
   - **副作用**：若列中存放拥有型资源（如 `LocalScheduler.waiters` 中的 `TypedContinuation`），`truncate(mark.waiters)` 会自动按语言规则析构多余元素并归还栈槽！
2. **含原地更新的竞技场（`InferenceArena`）**：
   - 追加列（`metas`/`terms`/`args`）按长度截断，原地覆盖槽位写一条紧凑 `UndoEntry { meta, prev_solution, prev_gen }` 进 `undo_log`；
   - 回滚只逆序回放 `undo_log.len() > mark.undo_len` 且 `idx < mark.metas_len` 的条目，复杂度严格 **O(writes)**。
3. **跨多存储 `impl Linear` 复合事务 + 代数效应隔离**（原型：`elab/src/candidate.fl`）：
   ```flurry
   pub struct TrialTx {
       pub locals: LocalMark,
       pub infer_mark: InferMark,
       pub ptc_mark: PtcMark,
       pub body_mark: BodyMark,
       pub overlay_mark: OverlayMark,
   }

   -- 线性类型强制每条控制路径必须显式 commit(self) 或 rollback(self)！
   impl Linear for TrialTx {}
   ```
   - **明确排除不可退还预算**：燃料/步数/递归预算（`UnitBudgets` / `fuel`）绝不放进 `TrialTx`，避免反复回滚制造无限死循环；
   - **效应隔离取代 `in_speculative_probe` 布尔透传**：外层 `probe_candidate` 用 `# { emit_diag(d) => ..., comptime_side_effect(op) => ... }` 截获诊断与不可重放副作用，底层全部 DOD 写入函数无需知道自己是否处于投机试探期。

---

## 3. 精准内存记账与无锁 CAS 背压（`BodyIrBudget`）

### 3.1 `SoaVec` 活字节精确记账陷阱（`body_ir/src/columns.fl`）

在 `SoaVec<BodyHotRow>` 中，`RawOp`（1B）、`u64`（8B）、`TermId`（4B）分别存于独立对齐列，实际每行占用 **`1 + 8 + 4 = 13` 字节**，而非 `Type.size_of(BodyHotRow) == 16` 字节（行结构体本身含 3B 尾填充）！记账必须逐列求和：

```flurry
-- 正确：按各列真实元素大小累计
var live = self.hot.len() * (Type.size_of(RawOp) + Type.size_of(u64) + Type.size_of(TermId));
live += self.envs.len() * Type.size_of(RuntimeEnvId);
live += self.spans.len() * Type.size_of(ItemRelSpan);
```

### 3.2 无锁 CAS 在途内存背压（`body_ir/src/budget.fl`）

并行编译/流水线处理大工程时，把大 IR 体积纳入共享 `AtomicUsize` 预算：
- `acquire(bytes)` 用 `compare_exchange_weak` 检查 `bytes <= cap - old` 并原子记账 + 更新 `peak` 水位；超限时返回 `false` 而不阻塞，让调度器刷盘/驱逐不透明中间体后重试；
- 每个被接纳的中间体在释放/落盘时严格 `release(bytes)` 一次，保证无内存泄露与峰值可控。

---

## 4. 精确 `spec fn` 视图与 `outcomes` 最小 `kill` 集合

DOD 容器往往同时包含**多块生命周期独立的缓冲区**（如热区 vs 冷区、内容字节 vs 哈希桶索引、外层目录 Vec vs 内层独立拥有字符串）。若粗暴地把整个容器当单个视图 `kill`，会导致无关的只读借用全部提前失效。

### 4.1 铁律：拥有型 DOD 容器绝不实现 `AsCell`

改为按物理存储独立性声明具名 `spec fn` 视图（原型：`lex/src/stream.fl`、`base/src/strings.fl`、`packages/source_map/src/sources.fl`、`packages/graph_kit/src/storage.fl`）：

```flurry
-- 示例 1：热/冷分离视图（写冷区或追加 trivia 不影响热区切片可达性）
pub spec fn hot_view(*self) -> MemoryView = self.hot.buffer();
pub spec fn trivia_view(*self) -> MemoryView = self.trivia.buffer();

-- 示例 2：数据视图 vs 索引元数据视图（StringPool 并发期只追加稳定尾列）
pub spec fn buffer(*self) -> MemoryView = union_view(self.bytes.buffer(), self.generated);
pub spec fn meta_view(*self) -> MemoryView =
    union_view(self.entries.buffer(), self.buckets.buffer(), self.generated.buffer());

-- intern_generated 只 kill(self.meta_view())，不 kill(self.buffer())！
-- 因此已有 &pool.buffer() str 借用在并发新增符号后静态保持有效！
pub fn intern_generated(*self, text: str) -> !DecideAllocErr(alloc) !BaseErr SymId
where
    outcomes
        modify(self, A.as(Allocator).alloc_state_view(alloc))
            and read(text, .heap)
            and write(.heap)
            and kill(self.meta_view(), .heap)
            and system(),
{ ... }
```

### 4.2 递归 `spec fn` 保护外层目录扩容时的内层只读文本（`source_map/src/sources.fl`）

当外层 `files: Vec<Snapshot>` 扩容只会搬迁描述符、不会移动每个 `Snapshot` 内部已分配的 `String.buffer()` 时，用递归 `spec fn` 表达内层并集：

```flurry
spec fn snapshot_storage(*self, count: usize) -> MemoryView {
    if count == 0usize {
        empty_view()
    } else {
        union_view(
            self.snapshot_storage(count - 1usize),
            self.files[count - 1usize].name.buffer(),
            self.files[count - 1usize].text.buffer(),
        )
    }
}

pub spec fn buffer(*self) -> MemoryView = self.snapshot_storage(self.files.length());
```

随后 `try_add` / `add` 的 `outcomes` 只写 `kill(self.files.buffer()) and kill(self.names.buffer())`（不 `kill(self.buffer())`），调用方即可在持续向 `SourceMap` 加载新文件的同时，安全长期持有旧文件的 `&map.buffer() str` 切片！

---

## 5. 逆序 `Drop` 池安全与大容器模块化

### 5.1 利用字段逆序 `Drop` 锁死池与句柄析构顺序（`elab/src/scheduler.fl`）

Flurry 规定结构体字段按**逆声明顺序**析构（与 Rust 相反）。凡同一结构体同时拥有“底层池/Slab”与“借用该池槽位的句柄队列”时，**必须把池声明在前、句柄声明在后**：

```flurry
pub struct LocalScheduler {
    pools: Vec<BoundedStackPool<524288usize>>, -- 声明在前 => 最后 Drop！
    publications: Vec<Publication>,
    floor: usize,
    waiters: Vec<Waiter>,                      -- 声明在后 => 先 Drop，安全归还全部栈槽！
}
```

即使外层早退或异常展开未调用 `drain()`，编译器也会严格先析构 `waiters` 中的全部 `TypedContinuation`，再释放 `pools` 内存；并且 `pools` 采用首次挂起才初始化的懒分配策略，直行路径零栈池开销。

### 5.2 用 `impl:name` + `impl use` 拆分大型 DOD 容器

大型 DOD 容器（如 `BodyIr`、`IirUnit`、`FileHir`、`InferenceArena`、`ComptimeArena`）通常有构建、列访问、事务回滚、序列化、校验与哈希多个维度。避免千行巨文件：
- 各子职责模块内编写包私有 `impl:columns BodyIr<...>`、`impl:transaction BodyIr<...>`、`impl:wire BodyIr<...>`；
- 在 `struct BodyIr` 定义体内用 `impl use columns.columns;`（被字段名遮蔽时用前导 `.`）集中挂载（只暴露稳定头，保护 Stage-5 增量早停）；
- 只读环境配置（`TargetSpec`、`BuildMode`）走 `^attrs.effects.direct_passing`，跨层诊断与燃料计费走 `effect emit_diag` / `effect spend_fuel`，告别在每个 DOD 遍历函数签名上透传 10+ 个指针参数。

---

## 6. `compiler-neo` 实测 DOD 高频陷阱清单

1. **误把逻辑哈希和物理标识混为一谈**：计算缓存指纹（`FnVerificationSummary.seal`、Stage-4/5 AST/HIR 哈希、`.flimg` Merkle）时，**严禁混入 `ItemRelSpan`、进程内 `lane` 编号、内存分配偏移或结构体未初始化填充字节**；跨包比较必须哈希内容摘要。
2. **忘记验证单字段包装或 `discrete_tag` 的 Niche 尺寸**：在模块单元测试中显式断言 `std.panic.assert_eq(Type.size_of(?MyId), 4usize)`、`Type.size_of(Summary) == 96usize` 以及非法位型 `MyId.new(0x8000_0000u32).is_none()`，防止重构字段意外打破零开销布局。
3. **带自定义 Arena 的 `quote` 视图漏传 allocator 参数**：`AstNodeView` / `HirExprView` / `BodyExprView` 绑定使用自定义 Arena 的树时，必须同时传入与树一致的 `.A` 和 `.allocator`，并在视图实参中具名绑定 `.tree = tree` / `.hir = hir`。
4. **原地覆写 `mmap` 缓存文件引发 `SIGBUS`**：任何被并发读取或共享缓存映射的二进制镜像，必须写临时文件 + `fsync` + 原子 `rename` 替换。
5. **在 `StableVariantPatternView` 观察期间或回滚后复用旧观察**：一旦对底层 DOD 容器做了 `rollback` 或 `rewrite`，之前提取的任何 `View` 或解码结果必须作废重读。
6. **把稀疏超大 ID 域塞进密集 `IndexVec`/`SecondaryTable`**：若 ID 空间稀疏且最大值极大（如全局 `DeclId` 映射到单函数局部属性），绝不要按 `id.index()` 扩容数组，改用局部密集编号（`id - base`）或哈希/间接表。
7. **把逻辑单态键当成物理代码生成键导致膨胀**：在泛型容器/函数（特别是运行时依赖 `quote` 参数与不同指针类型）下层，区分逻辑键 `MonoKey` 与物理 ABI 键 `PhysicalCodegenKey`（原型：`iir/src/keys.fl`），合并相同物理 ABI 的实例，同时为 `DefaultAllocator.default` 保留零环境槽的 `zero_default_alloc` 快速形态。
8. **忽视单线程 vs 并发的容器边界**：`StringPool` 这类“冷构建密集 Slab + 并发稳定尾列”一旦进入并发追加状态（`not self.generated.is_empty()`），后续即使独占写入也必须继续追加到稳定尾列，以守住所有已分发密集 `SymId` 的连续性与借用有效性。
