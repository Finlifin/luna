# 列式存储、扁平 Slab、无锁分页与零拷贝并发（Storage, SoA & Concurrency）

本手册系统提炼 `compiler-neo` 中从单线程 SoA 表、零遍历竞技场到无锁并发池、`mmap` SIMD Swiss Table 与 CSR 图算法的全部存储与计算技法。

---

## 1. 热冷双 `SoaVec` + 内联 `u64` + 共享 `extra: Vec<u32>` 范式

### 1.1 单块多列布局（`soa_kit.SoaVec` + `derive SoaRecord`）

`soa_kit.SoaVec<Row>` 利用编译期 `meta.reflection` 将结构体各字段平铺在同一块堆内存的不同对齐列区中：
- 头部恒定 **24 字节**（`data: ?NonNull<u8>`, `raw_len: usize`, `raw_cap: usize`），相比 N 个独立 `Vec` 节省 `(N - 1) × 24B` 与 N-1 次扩容分配；
- `hot.col(.tag)` 返回零拷贝连续 `Slice<Tag>`，可直接线性扫描或 SIMD/SWAR 过滤；
- 热冷分离为两张独立 `SoaVec`（原型：`lex/src/stream.fl`、`syntax/src/ast.fl`、`body_ir/src/body.fl`、`iir/src/unit.fl`）：

```flurry
-- 热区：仅 1B op + 8B data + 4B core_ty = 13B/行（无行结构体对齐填充！）
pub struct BodyHotRow {
    pub op: RawOp,
    pub data: u64,
    pub core_ty: TermId,
}
derive Clone, Copy, Eq, Debug, SoaRecord for BodyHotRow;

pub struct BodyIr
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    hot: SoaVec<BodyHotRow, .A = A, .allocator = allocator>,
    -- 懒分配列：无 runtime env 时 0 字节
    envs: Vec<RuntimeEnvId, .A = A, .allocator = allocator>,
    -- 共享变长载荷扁平缓冲
    extra: Vec<u32, .A = A, .allocator = allocator>,
    -- 冷区：源码位置仅在诊断/调试时触碰
    spans: Vec<ItemRelSpan, .A = A, .allocator = allocator>,
}
```

### 1.2 固定内联载荷 vs 共享 `extra` vs 自描述 Packet

1. **0/1/2 元节点内联进 `data: u64`**：如 `expr_binary` 把左右子 `AstId` 用 `(rhs'bitvec ++ lhs'bitvec).as(u64)` 塞入 `data`，读取零间接跳转；
2. **变长节点存 `ExtraSlice { start: u32, len: u32 }`**（8B `^attrs.packed.byte`，原型：`base/src/span.fl`），指向共享 `extra: Vec<u32>`，彻底消除每节点一个 `Vec<ChildId>` 带来的堆碎片与 24B 描述符膨胀；
3. **自描述 Packet 布局**（原型：`iir/src/unit.fl`、`iir/src/views.fl`）：当通用 pass（DCE、校验、可达性、重映射、哈希）需要在不了解每条 opcode schema 的前提下遍历全部子引用时，统一把 packet 编码为：
   ```text
   extra[start .. start + len] = [ n_inputs: u32 | child_0 .. child_{n-1} | aux_0 .. aux_{m-1} ]
   ```
   - `inputs` 与 `aux` 严格分区：标量立即数和元数据绝不会与子指令 ID 混淆；
   - `encode(inputs, aux)` 先 `try_reserve(1 + inputs.len() + aux.len())!` 一次写完并把 `(start, count)` 打包返回为 `u64`。

---

## 2. 三种稀疏与冷数据剥离策略

| 稀疏形态 | 正确策略 | 典型示例（`compiler-neo`） |
|---|---|---|
| 绝大多数行取默认值（如 99% 无 `RuntimeEnv`） | **懒分配列**：初始空 `Vec`（`capacity == 0`，0 字节）；首个非默认项到达时预留并回填前置默认值；`truncate` / `rollback` 归零后重新置空释放 | `body_ir/src/body.fl` `TypeRefColumn` & `BodyIr.envs` |
| 仅少数行拥有重对象（如仅函数有 `BodyIr`、仅声明有 `Header`） | **稀疏间接索引表**：主表只放 4B `?u32`（`links.header` / `body_indices`），重对象紧致存入独立 `Vec<Heavy>` | `syntax/src/ast.fl` `modifiers`、`fcu/src/decl_columns.fl` `bodies` |
| 相对定位 + 顶层索引替代每节点绝对偏移 | 冷区存 8B `ItemRelSpan`（相对所属顶层项起点，`rel_start == u32.MAX` 复用编码宏展开 ID），按顶层项连续区间分配后序节点并记录 `origins: Vec<Tuple<usize, u32>>`；仅冷诊断路径 `O(log #items)` 二分还原绝对字节位置 | `base/src/span.fl`、`hir/src/ir.fl` `diag_span`、`source_map` `GlobalSpan` |

> **懒分配列实现关键**（`body_ir/src/body.fl:68-78, 102-108`）：
> 1. 首个非空项可能出现在 `idx == 0`，需用 `self.cores.len() + 1usize - self.envs.len()` 统一算预留量；
> 2. `truncate(n)` 后扫描残留元素，若全部为 `empty` 则 `self.envs.* = Vec<...>.new()` 回收缓冲区，避免一次投机回滚永久留下无用内存。

---

## 3. 三槽零遍历可重置竞技场（Zero-Walk Resettable Arena）

适合高频短生命周期求值器、模板展开器、查询执行引擎（原型：`comptime/src/{arena.fl,slots.fl}`）：

```flurry
struct Object {
    kind: ArenaObjKind,
    ty: TermId,
    aux: u32,
    fields: usize,  -- 指向 fields 槽起点
    count: usize,
    words: usize,   -- 指向 data 槽起点
    width: usize,
}

pub struct ComptimeArena
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    pub live_bytes: usize = 0usize,
    limit: usize,
    rows: Vec<Object, .A = A, .allocator = allocator>,
    fields: Vec<ComptimeVal, .A = A, .allocator = allocator>,
    data: Vec<u32, .A = A, .allocator = allocator>,
    objects: usize = 0usize,
    values: usize = 0usize,
    words: usize = 0usize,
}

impl ComptimeArena<.A = A, .allocator = alloc> where A :- Allocator, quote alloc: lift *A {
    -- O(1) 零遍历重置：对象不拥有独立堆分配，保留三块已热身 Vec 容量供下次执行复用！
    pub fn reset(*self) {
        self.objects.* = 0usize;
        self.values.* = 0usize;
        self.words.* = 0usize;
        self.live_bytes.* = 0usize;
    }
}
```

配套两项关键技巧：
1. **无指针单调槽引用**（`comptime/src/slots.fl`）：局部变量全存扁平 `Vec<SlotCell>`，值引用编码为 `IMM_SLOT_REF(idx)` 并强制 `next < i`（严格指向更外层栈帧），天然免疫环与悬垂逃逸；
2. **写时惰性物化（Lazy COW Materialization）**：只读路径直接引用全局冻结池 `TermId`；仅当 `write_path` 首次修改字段时才调 `arena.materialize(pool, id)` 在三槽竞技场中生成可变副本并就地替换槽位。

---

## 4. 地址稳定几何分页 + 无锁读并发池（Lock-Free Read Paged SoA）

普通 `Vec`/`SoaVec` 扩容会搬迁内存，迫使所有读者持锁。对“多读少写、只追加去重”的共享池（如类型池、符号池、图节点池），采用 **25 层几何分页目录 + 页内固定 SoA + 单次 `release`/`acquire` 发布**（原型：`pool/src/{pages.fl,storage.fl}`）：

```flurry
-- 1. 几何分页寻址：页号 0 -> L0(1), 1..2 -> L1(2), 3..6 -> L2(4), ...
--    25 层覆盖完整 u32 空间；已初始化页地址在池生命周期内永不搬迁！
fn address(page: usize) -> Tuple<usize, usize, usize> {
    let one = page + 1usize;
    let level = 31u32 - one.as(u32).leading_zeros();
    let width = 1usize.wrapping_shl(level);
    (level.as(usize), width, one - width)
}

-- 2. 页内固定 128 行 SoA（含侵入式冲突链 chain: Array<?TermId, 128>）
const ROWS: usize = 128usize;
struct RowPage {
    tags: Array<RawTermTag, ROWS>,
    data: Array<u32, ROWS>,
    lengths: Array<u32, ROWS>,
    hashes: Array<u64, ROWS>,
    chain: Array<?TermId, ROWS>,
}

-- 3. 写者持单通道 Mutex 填完 extra 与 5 列，最后执行唯一一次 release store；
--    读者完全无锁，仅 load(.acquire) 检查边界后直读不可变页！
fn lookup(*self, id: TermId) -> ?Info {
    let index = Self.index(id);
    return null while index >= self.published.load(.acquire);
    let page = self.rows.read(index / ROWS).get_ref(0usize).unwrap();
    let i = index % ROWS;
    Info { tag: page.tags[i].*, data: page.data[i].*, len: page.lengths[i].*, hash: page.hashes[i].* }
}
```

- **变长词页连续保证**（`storage.fl:106-131`）：每页 `WORDS = 256`；若当前页余量不足 `words.len()`，直接推进到下一页起点，使每个词切片始终位于单页连续区间内；超过 256 字的超大载荷独占一整页精确宽度。
- **对比双段稳定策略**（`base/src/strings.fl` `StringPool`）：若前置构建期单线程、并行期极少新增，可将前缀紧致打包在单一连续 `bytes: Vec<u8>`，并发期新增项追加到各自拥字节的稳定尾列 `generated: Vec<String>`，同样保证已发布 `&self.buffer() str` 永不因扩容失效。

---

## 5. 单字 `AtomicU64` 状态机 + `Linear` 占领守卫

高频任务槽/单飞（single-flight）去重状态机无需每槽一把 `Mutex`（原型：`fcu/src/slot.fl`）：
- 用 1 个 `AtomicU64` 打包 `[63..61: state(u3) | 60: waiters(u1) | 59..32: epoch(u28) | 31..0: owner_tid/handle(u32)]`；
- 编解码全部用 `'bitvec`（`(tag'bitvec ++ 0u1'bitvec ++ gen'bitvec[0..28] ++ data'bitvec).as(u64)`），声明式可读且零位运算错误；
- 槽位用 `Box<UnitSlot>` 固定地址（目录扩容仅持写锁，不移动槽位与 `Condvar`）；
- 占领槽位返回 `InFlightGuard<fcu>` 并 `impl Linear`——编译期强制调用 `publish_done`/`publish_failed`/`transitive_fail`/`poison` 之一，彻底杜绝异常路径忘记唤醒等待者导致死锁。

---

## 6. 零拷贝 `mmap` 镜像、按需块校验与原地 SIMD Swiss Table

持久化增量缓存/只读索引（原型：`pool/src/mapped_bytes.fl`、`fcu/src/{flimg.fl,flimg_swiss.fl}`）：

1. **4 KiB 页对齐分区 + 原子落盘防 `SIGBUS`**：
   - 分区头按 4 KiB 对齐，段写入器 `FlimgSectionWriter` 实现 `impl Linear` 强制 `seal_section()` / `abort()`；
   - **永不原地覆写可能已被其他进程 `mmap` 的镜像文件**：统一写临时文件 → `fsync` → 原子 `rename`。
2. **按需 64 KiB 块校验位图（`MappedBytes`）**：
   - 映射打开时只校验头部与校验表（O(1) 冷启动）；
   - `Arc<Image>` 持有 `mmap_kit.Mapping` 与 `checked: Vec<AtomicU64>`，首次读取某范围时仅对其覆盖的 `[low..=high]` 块算 Blake3 并 `checked[c / 64].fetch_or(mask, .release)`；已校验块仅一次 `.acquire` 加载跳过。
3. **零反序列化原地 SIMD Swiss Table（`flimg_swiss.fl`）**：
   - 编码期写入 `[cap: u32 | ctrl[0..cap] | ctrl[0..16] 镜像尾组 | slots[0..cap]]`，其中控制字节为 7-bit 指纹 `hash'bitvec[57..64].as(u8)`，`EMPTY = 0x80u8`；
   - **末尾镜像 16 字节控制组**让任意起始偏移 `pos` 的 16B `Simd<u8, 16>` 加载都无需环绕拆分；
   - 探测直接在 `mmap` `ReadView` 上执行：
     ```flurry
     typealias Group = Simd<u8, 16>;
     let group = Group.from_slice(lane.as_slice()).unwrap();
     let end = group.eq(Group.splat(EMPTY)).first_set().unwrap_or(16usize);
     let first = group.eq(Group.splat(ctrl)).first_set().unwrap_or(16usize);
     for j in first.min(end)..end {
         continue while lane[j].* != ctrl;
         -- 控制字节命中只是过滤器，仍须校验真实键与符号字节！
         ...
     }
     return null while end < 16usize;
     ```

---

## 7. 扁平图与线性数据流算法（无递归、无散落指针）

1. **后序扁平 IR 消除递归**（`verify/src/cfg.fl`）：
   - 构造 IR 时按后序追加，保证所有操作数 `child.index() < current.index()`；
   - 构造 CFG 与入口表 `first[i]` 只需一趟线性 `for i in 0usize..n`，即使极深表达式树也零调用栈溢出。
2. **两趟计数排序构造不可变 CSR（Compressed Sparse Row）**（`verify/src/cfg.fl:765-790`）：
   - 收集扁平 `links: Vec<Arc>` → 统计每节点出度写入 `offsets[from + 1]` → 前缀和 → 逆序回填 `edges` → 左移 `offsets`；
   - 产出的 `Cfg { offsets: Vec<usize>, edges: Vec<Edge> }` 全程仅 2 次连续分配，`outgoing(id)` 零拷贝返回 `&self.edges.buffer() Slice<Edge>`。
3. **迭代式显式栈帧 Tarjan SCC**（`verify/src/scc.fl`）：
   - 用 `Frame { node: usize, next: usize }` 存于堆上 `Vec<Frame>` + 平行密集数组 `low`/`number`/`pending`/`stack` 遍历 `graph_kit.Csr`，零栈溢出风险，组件内按稳定 ID 插入排序保跨运行确定性。
4. **预解码密集事件表（Pre-Decoded Analysis Table）**（`verify/src/flow_slots.fl`）：
   - 数据流不动点迭代需要对多个变量反复扫描 CFG；先用一趟线性扫描把每条指令解码成紧凑 `Event` 存入密集 `events: Vec<Event>`（变长路径/捕获存入共享 `paths`/`moved` + `ExtraSlice`），迭代期直接按 `ExprId.index()` 索引，彻底消除热点循环里的重复 IR 解码与跨表查询。
5. **无序密集数组倒序 `swap_remove` 压缩**（`verify/src/graphs.fl:267-275`）：
   - 删除满足条件的全部条目时，倒序循环配合 `swap_remove(i)` 实现 O(N) 原地压缩、零搬移、零分配。
