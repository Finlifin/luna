# 01 — `SemanticPool` 与两层类型表示规范

> **架构定位**：本规范定义 Flurry FCU（Flurry Compilation Unit）体系的底层语义驻留内核 `SemanticPool`、统一 32-bit 句柄编码、全量 62 种 `Term` 变体的无特判 SoA 布局、运行时依赖类型两层表示（`TypeRef { core, env }`）、临时推导边界（`InferenceArena` → `TermId`）以及 `ptc` / `layout` / `type_id` 的无 `nir::Package` 只读接口。
>
> **目标指标**：支撑 `luna check`（`complex/flurry`）从 `22.51s / 8.06 GB RSS` 降至 **`<= 1.1s / <= 500 MB`（冷编译）** 与 **`<= 150 ms`（单叶文件脏增量）**，并彻底删除 `nir::program::Package`。
>
> **权威语义边界**：严格遵守 `AGENTS.md` 第 5 节、`docs/compilation/dod-and-parallelism.md` 与 `docs/compilation/runtime-dependent-types.md`。
>
> **配套文档**：[`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md)（`Fcu`、`PerThread`、`UnitElab`、`AnalUnit`、`DeclId`）、[`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md)（`BodyIr` 与直连 Comptime VM）、[`04-downstream-no-package.md`](04-downstream-no-package.md)（`FnVerify`、`Iir`、CGU 与 `.flimg`）。

---

## 1. 现状诊断：为何旧 `nir::Term` 是 CPU 与内存的根源瓶颈

对现行 `compiler/nir/src/types.rs`、`compiler/type_resolution/`、`compiler/ptc/` 与 `compiler/elaboration/src/program/{generated_functions.rs,open_functions.rs}` 的完整审计揭示了五个结构性根因：

1. **未驻留递归堆树（`nir::Term`）**：`std::mem::size_of::<nir::Term>()` 在 64 位目标上高达 **48–56 字节**，且复合节点额外携带 `Box<Term>`（64B malloc chunk）与 `Vec<Term>`（每元素 48–56B + 16B 堆头）。单个 `Vec<u8, DefaultAllocator, DefaultAllocator.default>` 占用 **~280 字节**，并在 `Expr.ty`、`Local`、`Function.signature`、`InstanceKey`、`InferenceContext`、`ptc::Terms` 与 19 次整包 `nir::Package::clone()` 间被深拷贝数百万次（实测 `malloc`/`free`/`memcpy` 占热路径周期 `>20%`，`Term::eq` + `memcmp` 占冷路径 LLC 未命中 `>10%`，`Drop` glue 占 L1i 未命中 `>8%`）。
2. **`OpenInstance` 键混入调用点 `RuntimeId`（缓存命中率仅 ~2%）**：现行 `generated_functions::InstanceKey`（`compiler/elaboration/src/program/generated_functions.rs:6-11`）直接把调用点的 `Term::Runtime(RuntimeId { instance, local })` 和调用方局部 `Rigid` 放入 `declaration_inputs` 与 `signature`。凡是使用 `quote .allocator` 的容器方法（`Vec.push`、`String.push_str`、`JsonDoc.parse`），每个调用点都因不同的局部 `RuntimeId` 造成哈希 miss，迫使编译器重复 elaborate 同一方法数十至数百次。
3. **`InferenceContext` 的全局原子与 `BTreeMap` 写时复制**：`type_resolution::InferenceContext` 使用全局 `AtomicU64` 分配 `MetaId` 并以 `Arc<BTreeMap<MetaId, Variable>>` 做候选试探（`trial()` 首次写入触发整棵 `BTreeMap` 克隆），且 `InferenceTerm::Stable(Term)` 反复克隆完整 `Term` 树。
4. **`ptc`、`layout` 与 `type_id` 绑定在 `&nir::Package`**：
   - `ptc::Terms` 每次查询重建 `HashMap<Term, usize>` 并深拷贝全部子项；`DeclarationTheory::from_package_metered` 线性遍历并复制整包声明。
   - `PackageLayoutWorld` 与 `PackageTypeIdWorld` 在 `package.structs`、`package.normal_forms`、`package.implementations` 上做 `O(N)` 线性扫描，且没有基于规范 `TermId` 的共享布局/摘要缓存。
5. **序列化与内存格式割裂**：旧手写 `nir::codec` 必须递归编解码 `Term` 树，冷启动无法零拷贝 `mmap` 挂载上游包（`builtin`/`meta`/`build`/`attrs`/`std`/`json_kit`）。

`SemanticPool` 通过 **“统一 32-bit 句柄 + 分片无锁读 SoA 分块存储 + 两层运行时依赖表示（`TypeRef { core, env }`）+ 零拷贝 `.flimg` 映射”** 一次性根除上述五类瓶颈。

---

## 2. 统一 32-bit 句柄体系与位编码

### 2.1 跨四份规格共享的公开句柄类型

所有核心句柄均为 `#[repr(transparent)]` 32-bit Pod 整数（`Copy + Eq + Hash + Ord`，无堆分配、无 `Drop`），`ExtraSlice` 与 `TypeRef` 为无填充 `#[repr(C)]` 64-bit Pod 结构体：

```rust
/// 驻留于 SemanticPool 的不可变规范类型/值核心句柄（绝不含调用点局部 RuntimeId 或 MetaId）。
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TermId(pub u32);

/// 可选 TermId（NONE = u32::MAX）。
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct OptTermId(pub u32);

/// 驻留于 SemanticPool 字符串池的不可变 UTF-8 符号/字面量句柄（EMPTY = 0）。
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SymId(pub u32);

#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct OptSymId(pub u32);

/// 驻留于 SemanticPool 运行时环境池的替换向量句柄（EMPTY = 0，覆盖 95%+ 无局部洞类型）。
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RuntimeEnvId(pub u32);

/// Fcu 内全程序密集声明句柄（替代旧 16B `DeclarationId { package: u64, local: u32 }`）。
/// 确定性分配规则详见 `02-fcu-and-concurrency.md`。
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeclId(pub u32);

#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct OptDeclId(pub u32);

/// 规范全局运行时单例身份（如 `std.mem.DefaultAllocator.default`、模块级 `static`）。
/// 跨调用点、跨线程唯一且确定，允许直接进入不可变 core `TermId`。
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GlobalRuntimeId(pub u32);

/// 指向所在 16K 分块（或只读 mmap 镜像）中连续 `[u32]` 变长负载的句柄（8 bytes, Copy）。
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ExtraSlice {
    /// 块内或镜像内相对 `u32` 偏移；当 `len == 0` 时固定为 `0`。
    pub start: u32,
    /// `u32` 元素个数。
    pub len: u32,
}

/// 完整语义类型引用：不可变带洞 core + 引用端运行时替换（8 bytes, Copy）。
/// `PartialEq`/`Eq`/`Hash` 同时比较 `core` 与 `env`：共享 `core` 绝不意味着完整类型相等！
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TypeRef {
    pub core: TermId,
    pub env: RuntimeEnvId,
}

/// 零拷贝 mmap 合法标签列元素（全部 256 个位模式在 Rust 中皆合法，零无效判别值 UB）。
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct RawTag(pub u8);

/// 语义域标签（非源码类型），与旧 `nir::Sort` 语义完全一致。
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Sort {
    Type = 0,
    ComptimeValue = 1,
    Runtime = 2,
}
```

### 2.2 运行时 32-bit 位编码：`1+31` 分页虚拟地址空间

`TermId` 在保持 **4 字节零开销 `?TermId` niche（`Type.size_of(TermId) == 4`、`Type.size_of(?TermId) == 4`、`Type.size_of(TypeRef) == 8`）** 的前提下，采用 **1+31 分页虚拟地址空间**（彻底消除旧 8+24 布局下 16.77M 单通道上限、127 上游镜像上限与全局 4 GiB `extra` 溢出风险）：

```text
31  30                                                0
+---+-------------------------------------------------+
| 0 | 0..64 预驻留常量 | 64..2^31 本地可写 16K 分块 Slab |
+---+-------------------------------------------------+
| 1 | 2^31..2^32-2 只读 mmap .flimg 连续虚拟挂载空间   |
+---+-------------------------------------------------+
  0xFFFF_FFFF = 未编码空值 niche（?TermId 零开销 null）
```

| 虚拟地址区间 | 空间归属 | 容量 | 说明 |
|---|---|---|---|
| `0x0000_0000..0x0000_0040` (`0..64`) | **全局预驻留常量/基础类型** | 64 项 | `raw < 64` 单指令零访存 O(1) 判定（详见 §2.3） |
| `0x0000_0040..0x8000_0000` (`64..2³¹`) | **本地可写 16K 分块 Slab** | 21.4 亿项（131,072 块） | 固定 `CHUNK_SHIFT = 14`（16,384 项/块），2 层无锁目录（128 × 1,024），每块独立 `extra` 缓冲；工作线程 `PoolLocal` 经 `AtomicU32` 每 16K 项领取一个独占块，与 31 位 `DiskHandle` 同宽 |
| `0x8000_0000..0xFFFF_FFFF` (`2³¹..2³²-1`) | **只读 `mmap` `.flimg` 挂载空间** | 21.4 亿项（无限上游镜像） | `raw >= 0x8000_0000` 单指令判定；每个挂载镜像领取连续虚拟区间 `[term_base, term_end)`（`len = count - 64`），64K 粗粒度目录 O(1) 定位 |
| `0xFFFF_FFFF` | **空值 Niche** | — | 未编码，供 `?TermId`、`?TypeId` 等零额外字节复用 |

> **跨镜像 O(1) / O(log M) 去重与 `.flimg` v5**：
> - **结构前缀（`64..structural_end`）**：挂载时一次性规范化并将新增规范项注册进统一 64 分片表，后续 `intern` 与兄弟镜像挂载均以 **O(1)** 命中。
> - **锚定项（`structural_end..count`）**：利用镜像单调递增且互不相交的 `[decl_base, decl_end)` 区间，按最大引用 `DeclId` 与最大已挂载子 `TermId` 直接定位唯一候选镜像（**O(log M)**），仅探测该单个镜像的只读 SIMD Swiss Table，彻底消除 O(M) 多镜像线性扫描。
> - **`.flimg` v5**：单镜像项上限提升至 `2³¹`（`0x8000_0000`），且 `DeclTable` 记录（84 字节/条）将 ABI/内建符号索引从 `flags` 高 26 位迁出至独立 31 位字段 `abi_or_builtin_sym: u32`（`u32.MAX` 表示缺失）。

### 2.3 全局预驻留表（`TermId(0..64)` 与 `SymId(0)`、`RuntimeEnvId(0)`）

索引 `0..64` 在 `SemanticPool::new()` 初始化时写入 `PoolLocal[0]` 的前 64 个槽位并写入对应 `Shard` 表，确保所有线程与所有 `.flimg` 镜像共享完全一致的固定 ID：

| `TermId` | 常量名 | 对应旧 `nir::Term` | `RawTag` | `data` |
|---:|---|---|---|---|
| `0` | `TermId::TYPE` | `Primitive(Type)` | `Primitive` | `0` |
| `1` | `TermId::OBJECT` | `Primitive(Object)` | `Primitive` | `1` |
| `2` | `TermId::BOOL` | `Primitive(Bool)` | `Primitive` | `2` |
| `3` | `TermId::CHAR` | `Primitive(Char)` | `Primitive` | `3` |
| `4` | `TermId::STR` | `Primitive(Str)` | `Primitive` | `4` |
| `5` | `TermId::SYMBOL` | `Primitive(Symbol)` | `Primitive` | `5` |
| `6` | `TermId::INTEGER` | `Primitive(Integer)` | `Primitive` | `6` |
| `7` | `TermId::FLOAT` | `Primitive(Float)` | `Primitive` | `7` |
| `8` | `TermId::UNIT` | `Primitive(Unit)` | `Primitive` | `8` |
| `9` | `TermId::VOID` | `Primitive(Void)` | `Primitive` | `9` |
| `10` | `TermId::NEVER` | `Primitive(Never)` | `Primitive` | `10` |
| `11` | `TermId::CONTINUATION` | `Primitive(Continuation)` | `Primitive` | `11` |
| `12` | `TermId::MEMORY_VIEW` | `Primitive(MemoryView)` | `Primitive` | `12` |
| `13` | `TermId::MEMORY_EFFECT` | `Primitive(MemoryEffect)` | `Primitive` | `13` |
| `14..=18` | `I8`, `I16`, `I32`, `I64`, `I128` | `Primitive(I8..I128)` | `Primitive` | `14..=18` |
| `19..=23` | `U8`, `U16`, `U32`, `U64`, `U128` | `Primitive(U8..U128)` | `Primitive` | `19..=23` |
| `24..=25` | `ISIZE`, `USIZE` | `Primitive(Isize / Usize)` | `Primitive` | `24..=25` |
| `26..=29` | `F16`, `BF16`, `F32`, `F64` | `Primitive(F16..F64)` | `Primitive` | `26..=29` |
| `30..=34` | `CLOSURE_CONTEXT_TYPE`, `EFFECT_ROW_TYPE`, `ERROR_ROW_TYPE`, `REACHABILITY_TYPE`, `ANY_TYPE` | 5 个域标记类型 | `DomainMarker` | `0..=4` |
| `35..=39` | `BV1`, `BV8`, `BV16`, `BV32`, `BV64` | `Primitive(BitVec(1/8/16/32/64))` | `PrimitiveBitVec` | `1/8/16/32/64` |
| `40` | `TermId::VAL_UNIT` | `Term::Unit` | `ValUnit` | `0` |
| `41..=42` | `VAL_FALSE`, `VAL_TRUE` | `Term::Bool(false / true)` | `ValBool` | `0 / 1` |
| `43..=45` | `VAL_INT_0`, `VAL_INT_1`, `VAL_INT_NEG1` | `Term::Integer(0 / 1 / -1)` | `ValIntI32` | `0 / 1 / 0xFFFF_FFFF` |
| `46` | `TermId::VAL_EMPTY_STR` | `Term::String("")` | `ValString` | `SymId::EMPTY` (`0`) |
| `47` | `TermId::VAL_EMPTY_TUPLE` | `Term::TupleValue([])` | `ValTuple` | `0` (`len=0`) |
| `48` | `TermId::VAL_EMPTY_CLOSURE_CTX` | `Term::ClosureContextValue([])` | `ClosureContextValue` | `0` (`len=0`) |
| `49` | `TermId::TY_EMPTY_TUPLE` | `Term::Tuple([])` | `Tuple` | `0` (`len=0`) |
| `50..=51` | `TY_PTR_U8`, `TY_PTR_VOID` | `Pointer(U8 / Void)` | `Pointer` | `19 / 9` |
| `52..=54` | `TY_OPT_USIZE`, `TY_OPT_BOOL`, `TY_OPT_U8` | `Optional(Usize / Bool / U8)` | `Optional` | `25 / 2 / 19` |
| `55..=63` | 保留槽位（未来高频基元） | — | — | — |

同样，`SymId::EMPTY = SymId(0)`（空串 `""`）、`RuntimeEnvId::EMPTY = RuntimeEnvId(0)`（零洞替换）、`TypeRef::from_closed(core) = TypeRef { core, env: RuntimeEnvId::EMPTY }`。

### 2.4 持久化 `1+31` 位置无关句柄与零拷贝 `mmap` 规范化协议

遵循 `docs/compilation/dod-and-parallelism.md`（§一.1 与 §二），落盘 `.flimg` 文件中**绝不出现**进程内线程号 `lane` 或临时 `DeclId`，而是使用 **`1+31` 位置无关句柄**（`DiskTermId`、`DiskDeclId`、`DiskSymId`、`DiskRuntimeEnvId`）：

```text
31  30                                                0
+---+-------------------------------------------------+
| 0 | 本镜像内部密集索引（0..64 为全局预驻留，64..N 本包）  |
+---+-------------------------------------------------+
| 1 | 本镜像头部 ImportTable 下标（绑定至上游 128-bit 哈希） |
+---+-------------------------------------------------+
```

**跨多 `.flimg` 镜像的全局唯一性保证（零重复 `TermId`、零拷贝热数据）**：

利用 Flurry 包依赖图的严格 **DAG 单向性**（`builtin → meta → build → attrs → std → json_kit → app`），写入 `.flimg` 时将本包 `TermSection` 拓扑排序为两个连续区间：

1. **`[64 .. structural_end)` — 纯结构 / 无本包声明锚定项**（如 `*u8`、`?usize`、`fn(usize) -> void`，所有传递叶节点均属于基元或上游包）：每包通常仅 **200–1,000 条**。挂载 `.flimg` 时仅对该极小前缀做一次规范化驻留（耗时 `< 0.1 ms`），填充只读侧表 `structural_remap: Box<[TermId]>`。
2. **`[structural_end .. total_terms)` — 本包声明锚定项**（传递引用至少一个本包声明 `DeclId`，如 `JsonDoc`、`JsonValue`、`Vec<JsonValue, ...>`、本包函数签名，占整包 `TermSection` 的 **90%–95%**）：数学上**不可能**与任何上游包或兄弟包冲突！直接挂载为只读 `mmap` 镜像并分配连续虚拟区间 `[term_base, term_end)`（`live_raw = term_base + (disk - 64)`），**零字节拷贝、零解码、零修改映射页**！

读取 `mmap` 镜像中任何子节点 `DiskTermId` 的内联解析函数仅 4 条指令级分支：

```rust
#[inline(always)]
pub fn resolve_disk_term(&self, img: &MountedImage, raw: DiskTermId) -> TermId {
    let bits = raw.0;
    if bits < PREINTERNED_COUNT {
        return TermId(bits);
    }
    if (bits & 0x8000_0000) != 0 {
        return img.term_imports[(bits & 0x7FFF_FFFF) as usize];
    }
    if bits < img.structural_end {
        return img.structural_remap[(bits - PREINTERNED_COUNT) as usize];
    }
    TermId(img.term_base + (bits - PREINTERNED_COUNT))
}
```

当工作线程动态 `intern(key)` 遇到一个引用上游包 `P`（已挂载为 `mmap` 镜像）的项、且在动态 `Shard` 表未命中时：
- 根据 `key` 中引用声明/子项的最大单调区间宿主 `owner_img`（经 `[decl_base, decl_end)` 二分与 64K 目录 O(1) 定位），在 `owner_img` 的**只读静态 `mmap` SwissTable** 上用确定性 `stable_hash64` 做一次 SIMD 控制字节探测；
- 若命中，直接返回该 `mmap` 的 `TermId(owner_img.term_base + (idx - 64))`，无需将 `owner_img` 全部条目预热到内存哈希表中！

由此同时达成：① **冷启动零解码、按页调入（Demand Paging）**；② **全局任意 `TermId` 严格规范唯一（`a == b` O(1) 结构相等）**；③ **只读 `PROT_READ` 映射、内容寻址 `<hash>.flimg` 原子 `rename` 永不原地覆写，杜绝 `SIGBUS` UB**。

---

## 3. 分片并发 SoA 存储架构（`PoolLocal` + `Shard`）

### 3.1 总体内存结构

借鉴 Zig `InternPool.zig` 的“每线程私有写缓冲 + 2 的幂分片并发哈希表”架构，并在 Rust 下用**定长只追加分块（Fixed-Size Append-Only Chunks）**替换 Zig 的 Arena 倍增重分配，彻底消除扩容时的 `2x–3x` 泄漏内存与全局 `malloc` 锁竞争：

```rust
/// 进程级并发语义驻留池，由 Fcu 持有（只读查询 `&SemanticPool` 全程无锁）。
pub struct SemanticPool {
    /// 按线程 ID 索引的私有写缓冲（最多 128 槽，按需延迟初始化）。
    /// 写入严格归属单线程 `tid`；读取面向所有线程 100% 无锁。
    locals: Box<[PoolLocal]>,

    /// 2 的幂分片表（默认 64 分片，覆盖 16–32 核并行写冲突率 < 2%）。
    term_shards: Box<[Shard<TermId>]>,
    sym_shards: Box<[Shard<SymId>]>,
    env_shards: Box<[Shard<RuntimeEnvId>]>,
    /// 纯 comptime 函数调用跨线程共享记忆化表（与 `03-body-ir-and-comptime.md` 对接）。
    memo_shards: Box<[MemoShard]>,

    /// 只读零拷贝挂载的上游 `.flimg` 镜像表（lane 128..254，启动挂载后只读）。
    mounted_images: Box<[MountedImage]>,

    /// 规范全局运行时单例注册表（如 `DefaultAllocator.default`、各 `static`）。
    global_runtimes: GlobalRuntimeRegistry,
}
```

### 3.2 每线程只追加分块 SoA（`PoolLocal`）

每个 `PoolLocal` 按 64B 缓存行对齐，彻底杜绝跨核伪共享：

```rust
pub const TERM_CHUNK_SHIFT: u32 = 12;
pub const TERM_CHUNK_LEN: usize = 1 << TERM_CHUNK_SHIFT;   // 4,096 terms / chunk
pub const MAX_TERM_CHUNKS: usize = 1 << (24 - TERM_CHUNK_SHIFT); // 4,096 chunks = 16.7M terms

pub const EXTRA_CHUNK_SHIFT: u32 = 14;
pub const EXTRA_CHUNK_LEN: usize = 1 << EXTRA_CHUNK_SHIFT; // 16,384 u32s = 64 KiB / chunk
pub const MAX_EXTRA_CHUNKS: usize = 1 << (24 - EXTRA_CHUNK_SHIFT); // 1,024 chunks

pub const STR_CHUNK_SHIFT: u32 = 16;
pub const STR_CHUNK_LEN: usize = 1 << STR_CHUNK_SHIFT;     // 65,536 bytes = 64 KiB / chunk

/// 单个 Term 分块：冷热严格分离的 SoA 布局（总计 52 KiB）。
#[repr(C, align(64))]
pub struct TermChunk {
    /// 热列 1：1B 标签（4 KiB，单 64B 缓存行装 64 个标签）。
    pub tags: [UnsafeCell<RawTag>; TERM_CHUNK_LEN],
    /// 热列 2：4B 内联负载或本线程 extra 偏移（16 KiB，单 64B 缓存行装 16 个负载）。
    pub data: [UnsafeCell<u32>; TERM_CHUNK_LEN],
    /// 冷列：8B 确定性 64-bit 结构哈希（32 KiB，独立页/缓存行，仅 intern/指纹查询触碰）。
    pub hashes: [UnsafeCell<u64>; TERM_CHUNK_LEN],
}

/// 单个 Extra 分块：连续 `[u32]` 变长负载页（64 KiB）。
#[repr(C, align(64))]
pub struct ExtraChunk {
    pub words: [UnsafeCell<u32>; EXTRA_CHUNK_LEN],
}

/// 每线程私有存储：读侧目录与写侧游标分置不同缓存行。
#[repr(C, align(64))]
pub struct PoolLocal {
    // --- 跨线程只读区（仅通过 Acquire 加载块指针，永不释放旧块直至 SemanticPool::drop）---
    term_chunks: Box<[AtomicPtr<TermChunk>; MAX_TERM_CHUNKS]>,
    extra_chunks: Box<[AtomicPtr<ExtraChunk>; MAX_EXTRA_CHUNKS]>,
    /// 超过 64 KiB（> 16,384 u32）的超大不可变负载专用表（极少数大常量数组/长字符串）。
    large_extras: ChunkedImmutableVec<Box<[u32]>>,
    /// SymId 元数据分块（每个 SymId 存储 `byte_start` + `byte_len`）与 64 KiB UTF-8 字节块。
    sym_meta_chunks: Box<[AtomicPtr<SymMetaChunk>; MAX_TERM_CHUNKS]>,
    sym_byte_chunks: Box<[AtomicPtr<ByteChunk>; MAX_EXTRA_CHUNKS]>,
    large_strings: ChunkedImmutableVec<Box<str>>,
    /// RuntimeEnvId 分块（每条记录 `extra_offset: u32` + `len: u16` + `flags: u16` + 冷 `hash: u64`）。
    env_chunks: Box<[AtomicPtr<EnvChunk>; MAX_TERM_CHUNKS]>,

    // --- 单线程独占写游标区（独立 64B 缓存行，仅归属线程 tid 访问，无原子开销）---
    write: CachePadded<UnsafeCell<PoolLocalCursor>>,
}

struct PoolLocalCursor {
    term_len: u32,
    extra_len: u32,
    sym_len: u32,
    sym_byte_len: u32,
    env_len: u32,
}
```

**连续切片与零 UAF 安全证明（Rust 内存模型 / Miri-Sound）**：

1. **切片连续性保证**：写入 `len <= EXTRA_CHUNK_LEN` 的变长负载时，若当前 `ExtraChunk` 剩余空间 `< len`，直接将 `extra_len` 对齐到下一个块起始偏移 `(chunk_idx + 1) << EXTRA_CHUNK_SHIFT`（浪费均摊 `< 0.1%`），从而保证 `extra_slice(slice) -> &[u32]` 始终返回**单个块内的连续 Rust 切片**；若 `len > EXTRA_CHUNK_LEN`，写入 `large_extras` 并将 `ExtraSlice.start` 高位/长度路径导向该 `Box<[u32]>`。字符串 `SymId` 采用相同规则，确保 `pool.sym_str(sym) -> &str` 零拷贝返回不可变 `&str`。
2. **Happens-Before 同步链**：
   - 仅归属线程 `tid` 向 `PoolLocal[tid]` 追加写入（由 `PerThread<'fcu>` 独占 `&mut` 语义保证）。
   - 分配新块时，写线程先完成块零初始化，再通过 `chunk_slot.store(ptr, Ordering::Release)` 发布指针。
   - 写线程将 `tags`/`data`/`hashes`/`extra` 写完后，通过 `Shard` 槽位 `entry.value.store(id, Ordering::Release)`（或新表 `table.store(new_ptr, Ordering::Release)`）对外可见。
   - 任意读线程拿到有效 `TermId` 后，按 `Acquire` 路径加载块指针并只读解引用对应下标；已发布槽位在 `SemanticPool` 整个生命周期内**永不修改、永不重分配、永不搬移**。
   - 仅当整个 `SemanticPool` 拥有独占 `&mut self`（`Drop` 或静默 GC 点）时才统一释放所有块。
   - **结论**：零数据竞争、零悬空指针、零读写锁、零全局 `malloc` 竞争。

### 3.3 分片开放寻址表（`Shard<Id>`）并发协议

```rust
#[repr(C)]
pub struct ShardEntry {
    /// 64-bit 确定性结构哈希的高 32 位（写入先于 `value` 的 Release，读取晚于 `value` 的 Acquire）。
    pub hash_hi: UnsafeCell<u32>,
    /// 原子存储驻留 ID；`u32::MAX` 表示空槽。
    pub value: AtomicU32,
}

#[repr(C)]
pub struct ShardTable {
    pub mask: u32, // capacity - 1（capacity 必为 2 的幂，初始 256）
    pub capacity: u32,
    pub entries: [ShardEntry], // DST，单次对齐堆分配
}

#[repr(C, align(64))]
pub struct Shard<Id> {
    /// 读路径仅触碰此缓存行：单次 Acquire 指针加载，全程无锁。
    table: CachePadded<AtomicPtr<ShardTable>>,
    /// 写路径分片锁（仅未命中插入时竞争，按 `hash & (num_shards - 1)` 均匀分散至 64 路）。
    mutate: CachePadded<parking_lot::Mutex<ShardWriteState>>,
    _marker: PhantomData<Id>,
}

struct ShardWriteState {
    len: u32,
    /// 扩容退役的旧表，保持存活直至 `SemanticPool::drop` 或静默检查点，杜绝读侧 UAF。
    /// 几何级数总和严格 `< 1.0x` 当前活跃表大小（全程序总计 `<= 4 MiB`）。
    retired: Vec<*mut ShardTable>,
}
```

**`SemanticPool::intern_term(tid: ThreadId, key: &TermKey) -> TermId` 执行流**：

1. **预驻留 O(1) 快路径**：对 30 种基元、`DomainMarker`、`ValUnit`、`ValBool`、`ValIntI32(0/1/-1)`、`ValString(EMPTY)` 等直接返回固定常量 `TermId(0..64)`，零哈希、零访存。
2. **O(arity) 确定性哈希**：用固定种子 `xxh3_64` 对 `(RawTag, 立即字段, pool.stable_hash(child_i)...)` 计算 `full_hash: u64`。`shard_idx = (full_hash as usize) & (num_shards - 1)`，`hash_hi = (full_hash >> 32) as u32`。
3. **无锁读探测（热路径，>90% 命中）**：
   - `table = shard.table.load(Ordering::Acquire)`；
   - 从 `slot = (hash_hi as usize) & table.mask` 线性探测：
     - `raw = entry.value.load(Ordering::Acquire)`；
     - 若 `raw == u32::MAX`：跳出探测（未命中）；
     - 若 `*entry.hash_hi.get() != hash_hi`：继续下一槽（99.99999998% 过滤冲突）；
     - 若 `self.term_matches_key(TermId(raw), key)`：**直接返回 `TermId(raw)`**！
4. **按需 `mmap` 静态 SwissTable 探测**：若 `key` 归属某个已挂载上游 `.flimg` 镜像 `img`（由声明/子项最大包秩 O(1) 判定），直接用 `full_hash` 探测 `img.term_swiss_table`；若命中则记录/返回该 `mmap` `TermId`。
5. **分片写慢路径**：
   - 获取 `shard.mutate.lock()`；
   - 重载 `table` 并二次探测（处理并发竞争写入）；若命中直接解锁返回；
   - 在当前线程私有 `PoolLocal[tid]` 无锁追加 `extra` 与 `(tag, data, full_hash)`，得到 `new_id`；
   - 若 `(len + 1) * 8 > capacity * 5`（负载因子 `> 62.5%`）：分配 2× 新 `ShardTable`、重散列旧项、填入 `new_id`、将旧表压入 `retired` 并 `shard.table.store(new_ptr, Ordering::Release)`；
   - 否则原地写 `*entry.hash_hi.get() = hash_hi` 后执行 `entry.value.store(new_id.0, Ordering::Release)`；
   - `len += 1`，释放分片锁并返回 `new_id`。

### 3.4 确定性 S-Expression `Display` 适配器（符合 `AGENTS.md` §5）

所有句柄仅携带上下文适配器格式化，输出为标准 Lisp 风格 S-expression，**绝不输出 `tid`/`lane`、哈希值或内存地址**，保证单线程与多线程输出逐字节一致：

```rust
pub struct TermDisplay<'a>(pub &'a SemanticPool, pub TermId);
pub struct TypeRefDisplay<'a>(pub &'a SemanticPool, pub TypeRef);
pub struct RuntimeEnvDisplay<'a>(pub &'a SemanticPool, pub RuntimeEnvId);
```

例如：
```lisp
(type-ref
  (core (nominal (head (decl 412)) (arguments (primitive u8) (nominal (head (decl 88)) (arguments ())) (hole (index 0) (sort runtime)))))
  (env (slot 0 (local (owner 19) (binding 3)))))
```

---

## 4. 全部 62 种 `nir::Term` 变体的完整 SoA 编码表

> **严格遵守 `AGENTS.md` §5 语义禁令**：
> 1. **零特判原则**：`Tuple` 与 `meta.List<Type>` **绝不**拥有专用 `RawTag`、专用参数槽或特殊展开规则！`Tuple<...Es: meta.List<Type>>` 与所有用户定义的 normal-form 类型一样，统一编码为 `RawTag::NormalFormType { head: TupleDeclId, args: [ValNominal { ty: NormalFormType(ListDeclId, [TYPE]), variant: NONE, fields: [...] }] }`，normal-form 头永不展开。
> 2. **禁止调用点 `RuntimeId` 入池**：旧 `Term::Runtime(RuntimeId)` 被拆分为规范全局单例 `RawTag::RuntimeGlobal(GlobalRuntimeId)` 与抽象模板洞 `RawTag::Hole(index, Runtime)`（具体局部绑定移至 `TypeRef.env: RuntimeEnvId`）。
> 3. **安全零拷贝**：`RawTag(u8)` 仅使用 `0..=71`（72 个标签，184 个编码保留），所有 `extra` 字段均为无填充 little-endian `u32`。

### 4.1 完整映射表（覆盖 `compiler/nir/src/types.rs:492-717` 全部 62 变体）

| # | 旧 `nir::Term` 变体 | `RawTag(u8)` 编码 | `data: u32` 含义 | `extra: [u32]` 布局（`0` 表示零 extra 负载） | 备注 / 规范化不变量 |
|---:|---|---|---|---|---|
| 1a | `Primitive(Type..F64)` (30 种) | `0` `Primitive` | `prim_id: u32 (0..29)` | `0` | 全部预驻留于 `TermId(0..30)` |
| 1b | `Primitive(BitVec(w))` | `1` `PrimitiveBitVec` | `width: u32` | `0` | `w ∈ {1,8,16,32,64}` 预驻留于 `35..39` |
| 17-21 | `ClosureContextType` / `EffectRowType` / `ErrorRowType` / `ReachabilityType` / `AnyType` | `2` `DomainMarker` | `kind: u32 (0..4)` | `0` | 预驻留于 `TermId(30..35)` |
| 33 | `Optional(Box<Term>)` | `3` `Optional` | `inner: TermId` | `0` | 单层可观测，绝不扁平化 |
| 34 | `Pointer(Box<Term>)` | `4` `Pointer` | `inner: TermId` | `0` | `Pointer(U8/Void)` 预驻留 |
| 35 | `Lift(Box<Term>)` | `5` `Lift` | `inner: TermId` | `0` | 运行时依赖域包装 |
| 36 | `ComptimeFunction(Box<Term>)` | `6` `ComptimeFunction` | `inner: TermId` | `0` | `inner` 必为 `Function` |
| 38 | `UnsafeFunction(Box<Term>)` | `7` `UnsafeFunction` | `inner: TermId` | `0` | 不可与 `PureFunction` 嵌套 |
| 39 | `PureFunction(Box<Term>)` | `8` `PureFunction` | `inner: TermId` | `0` | 不可与 `UnsafeFunction` 嵌套 |
| 37 | `NormalFormFunction(inner)` | `9` `NfFn` | `inner: TermId` | `0` | 由内部函数签名描述收集参数，旧标签 `10` 保留不用 |
| 14a | `Nominal { decl, args: [] }` | `11` `NominalNullary` | `decl: DeclId` | `0` | **高频零 extra 快路径**（`Layout`/`AllocErr` 等） |
| 14b | `Nominal { decl, args }` (`len>0`) | `12` `Nominal` | `extra_idx` | `[decl: DeclId, len: u32, args: TermId[len]]` | 结构体/枚举/Newtype 通用实例化 |
| 15a | `TraitObject { iface, args: [] }` | `13` `TraitObjNullary` | `interface: DeclId` | `0` | `dyn Trait` 零参数快路径 |
| 15b | `TraitObject { iface, args }` | `14` `TraitObj` | `extra_idx` | `[interface: DeclId, len: u32, args: TermId[len]]` | 永不展开，固定 2-word 表示 |
| 16a | `NormalForm { head, Type, args }` | `15` `NormalFormType` | `extra_idx` | `[head: DeclId, len: u32, args: TermId[len]]` | **通用 NF 头（含 `Tuple`/`List`/`Array` 及用户 NF）** |
| 16b | `NormalForm { head, ComptimeValue, args }` | `16` `NormalFormValue` | `extra_idx` | `[head: DeclId, len: u32, args: TermId[len]]` | 头不展开 |
| 16c | `NormalForm { head, Runtime, args }` | `17` `NormalFormRuntime` | `extra_idx` | `[head: DeclId, len: u32, args: TermId[len]]` | 头不展开 |
| 40 | `Function { parameters, result }` | `18` `Function` | `extra_idx` | `[result: TermId, param_len: u32, param_tys: TermId[param_len], packed_sorts: u32[ceil(param_len/16)], (abi: SymId, (collector_bits: u32[]?, flags: u32)?)?]` | 每参数 2-bit `Sort`，引入 1 层 de Bruijn 帧 |
| 2 | `ErrorResult { errors, result }` | `19` `ErrorResult` | `extra_idx` | `[result: TermId, err_len: u32, errors: TermId[err_len]]` | 构造期扁平化嵌套、去重、按规范序排序；空行退化为 `result` |
| 3 | `DeferredErrorResult { errors, result }` | `20` `DeferredErrorResult` | `extra_idx` | `[errors_list: TermId, result: TermId]` | 已知错误层外提至外层 `ErrorResult` |
| 7 | `Computation { effects, result }` | `21` `Computation` | `extra_idx` | `[result: TermId, op_count: u32, (op_decl: DeclId, arg_len: u32, args: TermId[arg_len])*]` | 保留 handler 层次顺序，不无证据去重 |
| 23 | `ContextualClosure { context, sig }` | `22` `ContextualClosure` | `extra_idx` | `[context: TermId, signature: TermId]` | 空上下文归约至 `signature` |
| 24 | `Closure { environment, signature }` | `23` `Closure` | `extra_idx` | `[signature: TermId, env_len: u32, env: TermId[env_len]]` | 保持捕获类型顺序 |
| 22 | `ClosureContextValue(Vec<Term>)` | `24` `ClosureContextValue` | `extra_idx` | `[len: u32, tys: TermId[len]]` | `len == 0` 预驻留于 `TermId(48)` |
| 25 | `Tuple(Vec<Term>)` | `25` `Tuple` | `extra_idx` | `[len: u32, items: TermId[len]]` | 仅内部积视图/遗留前端；不替代 `NormalFormType(Tuple)` |
| 26 | `Record(Vec<(String, Term)>)` | `26` `Record` | `extra_idx` | `[len: u32, (name: SymId, ty: TermId)[len]]` | 保留声明字段顺序 |
| 4 | `FieldType { subject, field }` | `27` `FieldType` | `extra_idx` | `[subject: TermId, field: TermId]` | 闭合 `Record` + `ValSymbol` 立即归约 |
| 5 | `VariantFieldType { subj, var, fld }` | `28` `VariantFieldType` | `extra_idx` | `[subject: TermId, variant: TermId, field: TermId]` | 符号枚举变体字段投影 |
| 8 | `AssociatedType { origin, args, subj }` | `30` `AssociatedType` | `extra_idx` | `[iface: DeclId, member: DeclId, subject: TermId, arg_len: u32, args: TermId[arg_len]]` | 记录查询，不记录选中实现 |
| 9 | `AssociatedValue(Box<...>)` | `31` `AssociatedValue` | `extra_idx` | `[iface: DeclId, member: DeclId, subject: TermId, arg_len: u32, args: TermId[arg_len]]` | `Sort::ComptimeValue` |
| 10 | `AssociatedTypeCall(Box<...>)` | `32` `AssociatedTypeCall` | `extra_idx` | `[iface: DeclId, member: DeclId, subject: TermId, arg_len: u32, call_arg_len: u32, args: TermId[..], call_args: TermId[..]]` | 类型返回关联可调用应用 |
| 11 | `ComptimeCall(Box<...>)` | `33` `ComptimeCall` | `extra_idx` | `[decl: DeclId, ty: TermId, ty_arg_len: u32, arg_len: u32, ty_args: TermId[..], args: TermId[..]]` | `sort = Sort::of_comptime_domain(ty)` |
| 12 | `CodeExpr(Box<CodeExprType>)` | `34` `CodeExpr` | `extra_idx` | `[result: TermId, ctx_len: u32, (name: SymId, ty: TermId)[ctx_len]]` | CMTT `< x: T |- R >` |
| 13 | `CodePattern(Box<CodePatternType>)` | `35` `CodePattern` | `extra_idx` | `[subject: TermId, ctx_len: u32, (name: SymId, ty: TermId)[ctx_len]]` | CMTT `< T |- x: U >` |
| 41 | `Hole { index, sort }` | `36` `Hole` | `(sort << 16) \| (index as u16)` | `0` | **零 extra**！核内显式槽位，通过 `TypeRef.env` 解释 |
| 42a | `Bound { depth, index, sort }` | `37` `Bound` | `(sort << 30) \| ((depth as u16) << 14) \| (index & 0x3FFF)` | `0` | **零 extra**！覆盖深度 ≤65535、参数 ≤16383 |
| 42b | `Bound` (超大深度/索引兜底) | `38` `BoundLarge` | `extra_idx` | `[depth: u32, index: u32, sort: u32]` | 极端生成代码兜底 |
| 43a | `Rigid { decl, Sort::Type }` | `39` `RigidType` | `decl: DeclId` | `0` | **零 extra**！定义侧刚性类型参数 |
| 43b | `Rigid { decl, Sort::ComptimeValue }` | `40` `RigidValue` | `decl: DeclId` | `0` | **零 extra**！定义侧刚性值参数 |
| 43c | `Rigid { decl, Sort::Runtime }` | `41` `RigidRuntime` | `decl: DeclId` | `0` | **零 extra**！定义侧刚性 `quote` 运行时依赖参数 |
| 44 | `Runtime(RuntimeId)` (全局单例) | `42` `RuntimeGlobal` | `origin: GlobalRuntimeId` | `0` | **仅限规范全局单例**；调用点局部 `RuntimeId` 禁止入池 |
| 45 | `RuntimeField { base, index }` | `43` `RuntimeField` | `extra_idx` | `[base: TermId, field_index: u32]` | `base` 必为 `Sort::Runtime`（`Hole`/`Bound`/`RigidRuntime`/`RuntimeGlobal`/`RuntimeField`） |
| — | `TypeCore { holes, body }` | `44` `TypeCore` | `extra_idx` | `[body: TermId, hole_len: u32, hole_tys: TermId[hole_len], packed_sorts: u32[ceil(hole_len/16)]]` | 完整依赖洞望远镜（telescope）签名包装 |
| 46 | `Unit` | `45` `ValUnit` | `0` | `0` | 预驻留于 `TermId(40)` |
| 47 | `Bool(bool)` | `46` `ValBool` | `0 \| 1` | `0` | 预驻留于 `TermId(41/42)` |
| 48 | `Char(char)` | `47` `ValChar` | `ch as u32` | `0` | 零 extra |
| 50 | `Float16(u16)` | `48` `ValFloat16` | `bits as u32` | `0` | 保留 IEEE 位模式 |
| 51 | `BFloat16(u16)` | `49` `ValBFloat16` | `bits as u32` | `0` | 保留 IEEE 位模式 |
| 52 | `Float32(u32)` | `50` `ValFloat32` | `bits: u32` | `0` | 保留 IEEE 位模式 |
| 53 | `Float64(u64)` | `51` `ValFloat64` | `extra_idx` | `[lo: u32, hi: u32]` | 保留 IEEE 位模式 |
| 60a | `Integer` (适合 `i32`) | `52` `ValIntI32` | `val as i32 as u32` | `0` | **零 extra 快路径**（覆盖 99% 常量整数）；`0/1/-1` 预驻留 |
| 60b | `Integer` (任意精度) | `53` `ValIntBig` | `extra_idx` | `[sign_len: u32 (bit31=neg, low31=limb_len), limbs: u32[limb_len]]` | 小端基 $2^{32}$，无高位零 limb，零恒正 |
| 61 | `Float(DecimalValue)` | `54` `ValDecimal` | `extra_idx` | `[digits: SymId, flags_exp_len: u32 (b31=neg_val, b30=neg_exp, low30=exp_limbs), exp_limbs: u32[..]]` | 保留 `-0.0` 符号与精确十进制指数 |
| 49 | `BitVec(BitVec)` | `55` `ValBitVec` | `extra_idx` | `[width: u32, words: u32[ceil(width/32)]]` | 高位填充位强制清零 |
| 54 | `String(Arc<str>)` | `56` `ValString` | `sym: SymId` | `0` | 零 extra，UTF-8 按值去重 |
| 55 | `Symbol(Arc<str>)` | `57` `ValSymbol` | `sym: SymId` | `0` | 零 extra，UTF-8 按值去重 |
| 27 | `TupleValue(Vec<Term>)` | `58` `ValTuple` | `extra_idx` | `[len: u32, items: TermId[len]]` | 不可变 comptime 元组值 |
| 29 | `RecordValue(Vec<(String, Term)>)` | `59` `ValRecord` | `extra_idx` | `[len: u32, (name: SymId, val: TermId)[len]]` | 保持字段名与顺序 |
| 30 | `NominalValue { ty, variant, fields }` | `60` `ValNominal` | `extra_idx` | `[ty: TermId, variant_or_none: u32 (u32::MAX=None), len: u32, fields: TermId[len]]` | 统一承载 nominal 值、`Object` 条目包及 `meta.List<T>` 值 |
| 28 | `ListConcat { ty, parts }` | `61` `ValListConcat` | `extra_idx` | `[ty: TermId, len: u32, parts: TermId[len]]` | 列表拼接残余，闭合后归一化为 `ValNominal` |
| 31a | `OptionalValue { ty, value: None }` | `62` `ValOptNone` | `ty: TermId` | `0` | 零 extra |
| 31b | `OptionalValue { ty, value: Some(v) }` | `63` `ValOptSome` | `extra_idx` | `[ty: TermId, value: TermId]` | 精确外层 `Some` |
| 32a | `ErrorValue { ty, label: None, val }` | `64` `ValErrSuccess` | `extra_idx` | `[ty: TermId, value: TermId]` | 成功分支或 pending-inner |
| 32b | `ErrorValue { ty, label: Some(l), val }` | `65` `ValErrLabel` | `extra_idx` | `[ty: TermId, label: TermId, value: TermId]` | 显式错误标签身份 |
| 57a | `FunctionValue { decl, args: [] }` | `66` `ValFnNullary` | `decl: DeclId` | `0` | 零 extra |
| 57b | `FunctionValue { decl, args }` | `67` `ValFn` | `extra_idx` | `[decl: DeclId, len: u32, args: TermId[len]]` | 函数值身份（不授予调用权限） |
| 56 | `MethodValue(Box<TraitMethodIdentity>)` | `68` `ValMethod` | `extra_idx` | `[iface: DeclId, member: DeclId, subject: TermId, iface_len: u32, method_len: u32, iface_args: TermId[..], method_args: TermId[..]]` | 保留接口方法身份，非选中实现体 |
| 58 | `ClosureSnapshot { factory, args }` | `69` `ValClosureSnap` | `extra_idx` | `[factory: DeclId, len: u32, args: TermId[len]]` | 不可变捕获常量图工厂 |
| 59 | `ClosureValue { ty, body, captures }` | `70` `ValClosure` | `extra_idx` | `[ty: TermId, body_sexpr: SymId, cap_len: u32, captures: TermId[cap_len]]` | alpha 归一化 staged 闭包值 |
| 62 | `Value { store: u64, index: u64 }` | `71` `ValStoreHandle` | `extra_idx` | `[store_lo: u32, store_hi: u32, idx_lo: u32, idx_hi: u32]` | 仅限进程内不透明值句柄；`.flimg` 写盘明确拒绝 |

FLIM v8 在普通函数签名中保存每个形参的收集标志。没有显式 ABI 且没有收集入口时省略尾部。只有收集入口时，ABI 符号使用 `SymId.empty`。重定位仅处理 ABI 符号。尾部包含位图或 C 省略号时，最后一字的第 0 位表示 C 省略号，第 1 位表示存在位图，两者互相独立。位图占 `ceil(param_len / 32)` 个标量字，第 `i` 个形参对应第 `i / 32` 个字中的第 `i % 32` 位。禁止空位图和索引超出形参数量的置位，构造与挂载使用相同的形状检查。旧版镜像需要重新构建。

Flurry 收集形参保留完整的域和排序槽，C 省略号不占固定形参。类型实例化保留所有收集位。调用以实例化后的域选择位置或属性入口，签名不预先规定属性入口的顺序。对普通函数，尖括号应用只绑定子句，圆括号调用再处理位置输入。对 NF 头，尖括号应用直接提供位置形参。由常量绑定提供的 NF 头也保留声明签名，挂载时按该签名识别收集入口。

### 4.2 `Sort` 查询与 O(1) 分类

`pool.sort(id: TermId) -> Sort` 通过对 `RawTag` 的单次跳转表完成（仅 `ComptimeCall` 读取 `extra[1]` 即其结果域 `ty`），全程无需递归遍历：
- `NormalFormType` / `RigidType` / 全部类型构造器 → `Sort::Type`
- `NormalFormValue` / `RigidValue` / `AssociatedValue` / `ClosureContextValue` / `Val*` → `Sort::ComptimeValue`
- `NormalFormRuntime` / `RigidRuntime` / `RuntimeGlobal` / `RuntimeField` → `Sort::Runtime`
- `Hole` / `Bound` / `BoundLarge` → 直接解包内联 2-bit `Sort`

### 4.3 `Tuple` 与 `meta.List<Type>` 无特判校验

在 `SemanticPool` 中：
- `meta.List<Type>` = `NormalFormType { head: DeclId(meta.List), args: [TermId::TYPE] }`；
- 列表值 `[i32, bool]` = `ValNominal { ty: TermId(meta.List<Type>), variant: u32::MAX, fields: [TermId::I32, TermId::BOOL] }`；
- `Tuple<i32, bool>` = `NormalFormType { head: DeclId(builtin.Tuple), args: [TermId([i32, bool])] }`。
- `SemanticPool` **完全不知道** `Tuple` 或 `List` 的名称或角色；任何用户自定义的 `pure comptime fn Foo<...Xs: MyCollector<T>> -> Type` 享有完全等价的存储、驻留、比较与缓存路径。布局角色（`normal_forms::Role`）仅作为声明元数据存放于 `Fcu` 的 `DenseDeclTable` 中，由 `layout` / `ptc` 在需要布局权威时查询。

---

## 5. 运行时依赖类型两层表示（`TypeRef`）与 `OpenInstanceKey` 规范化

### 5.1 两层分离：`core: TermId` + `env: RuntimeEnvId`

严格兑现 `docs/compilation/runtime-dependent-types.md` 与 `AGENTS.md` §5（**“运行时依赖类型使用可 intern 的带洞结构与引用端 substitution；共享 core 不等于完整类型相等，环境取得另行保持”**）：

```rust
/// 单个运行时替换条目（8 bytes, #[repr(C)]，存入 `PoolLocal.extra` 每条 2 个 u32）。
/// 与调用点访问路径（EnvironmentPlan）严格分离：仅表达对象身份，不表达内容或内存地址。
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RuntimeAtom {
    /// 标签（u8）+ 辅助位：
    /// - 0: Global   -> `a = GlobalRuntimeId`, `b = 0`（如 `std.mem.DefaultAllocator.default`）
    /// - 1: Rigid    -> `a = DeclId`（外层泛型函数的 `quote` 形参）, `b = 0`
    /// - 2: Bound    -> `a = depth: u32`, `b = param_index: u32`（函数签名望远镜中的 `quote` 形参）
    /// - 3: Local    -> `a = owner_unit_or_instance: u32`, `b = local_slot: u32`（函数体局部绑定/局部默认值）
    /// - 4: Field    -> `a = base_hole_or_atom_idx: u32`, `b = field_index: u32`（基于同 env 内前置项的字段地址身份）
    pub kind: u32,
    pub payload_a: u32,
    pub payload_b: u32,
}
```

- **95%+ 常规类型与默认分配器容器零开销**：
  - `i32`、`*u8`、`JsonErr`、`Vec<u8, DefaultAllocator, DefaultAllocator.default>` 均不含局部 `Hole`！
  - 其中 `DefaultAllocator.default` 为规范全局单例 `RawTag::RuntimeGlobal(DEFAULT_ALLOC_ID)`，直接嵌入 `core: TermId`，因此 `TypeRef { core, env: RuntimeEnvId::EMPTY }` 没有任何替换表查找开销。
- **自定义局部运行时依赖（`Sensor<first.ref>`、`Vec<u8, Arena, arena.ref>`）**：
  - 共享 `core`：`Nominal(Vec, [U8, NominalNullary(Arena), Hole(0, Runtime)])`——全工程、跨线程、跨所有函数完全共享同一个 4B `TermId`！
  - 引用端 `env`：
    - `first_vec`：`env = env_pool.intern([RuntimeAtom::Local(fn_a, slot_arena1)])` → `RuntimeEnvId(101)`
    - `second_vec`：`env = env_pool.intern([RuntimeAtom::Local(fn_a, slot_arena2)])` → `RuntimeEnvId(102)`
  - **结构相等判定**：
    - `first_vec == second_vec` 即 `(first_vec.core == second_vec.core) && (first_vec.env == second_vec.env)` → **`false`**（即使 `core` 完全相同，也绝不误判为同一类型！）。
    - 同函数内两个引用同一 `arena1` 的 `Vec<u8, Arena, arena1.ref>` 具有相同 `core` 与相同 `RuntimeEnvId(101)` → **单条 64-bit 比较 `true`**！
    - `first_vec != other`（结构不等）**绝不直接断言语义永久不等**；需按 `runtime-dependent-types.md` 交由 PTC / 关联类型规约处理。
- **同源重复依赖保真与不越界合并**：
  - `SensorPair<calibration>` 内部含 `first: Sensor<calibration>, second: Sensor<calibration>`：同一外部身份在 `core` 中映射至**同一个 `Hole(0)`**；两个不同对象（`a1`, `a2`）必映射至**不同槽位 `Hole(0)` 与 `Hole(1)`**，严禁为了提高共享率合并不同外部对象。
- **惰性替换组合（`compose_env`）**：
  - 当外层 `TypeRef { core, env: σ }` 跨越 binder 替换 `θ` 时，**永不展开修改 `core`**，只对长度通常为 1–2 的 `σ` 逐项施加无捕获替换得到新 `env' = compose(σ, θ)`，返回 `TypeRef { core, env: env' }`（O(`|env|`) 而非 O(`|core|`)！）。
- **环境交付计划（`EnvironmentPlan`）独立保活**：
  - `TypeRef` 仅回答“依赖身份是谁”；操作点是否可合法取得、初始化、生命周期世代及清理责任仍由 `BodyIr` / `FnVerify` 独立记录与验证（见 `03-body-ir-and-comptime.md` 与 `04-downstream-no-package.md`）。

### 5.2 `OpenInstanceKey` 规范化：将开函数缓存命中率从 ~2% 提升至 >90%

针对 `complex/flurry`（`json_kit` + `std.collections.Vec` + `std.string.String`）中大量使用 `quote .allocator` 的容器方法，定义**规范内容寻址 `OpenInstanceKey`**：

```rust
/// 跨函数、跨线程共享的开函数特化缓存键（存入 `Fcu.open_instance_table`）。
/// 彻底消除调用点局部 `RuntimeId` 与调用方私有 `Rigid` 导致的缓存雪崩！
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OpenInstanceKey {
    /// 开函数源码声明 ID。
    pub owner: DeclId,
    /// 规范化声明实参列表（TermId 切片）：
    /// - `RuntimeGlobal`（如 `DefaultAllocator.default`）原样保留！
    /// - 所有非全局运行时依赖（`Local`、调用方 `RigidRuntime`、`RuntimeField` 根）按确定性
    ///   左到右首次出现顺序 alpha-canonicalize 为 `Hole(0, Runtime)`, `Hole(1, Runtime)`, ...
    /// - 严格保留别名等价类：若两处实参指向同一调用点对象，映射为同一 `Hole(k)`；
    ///   若指向不同对象，映射为不同 `Hole(i) != Hole(j)`！
    pub decl_inputs: ExtraSlice,     // &[TermId]
    /// 规范化普通 staged 实参列表（`OptTermId::NONE` 表示运行时普通实参）。
    pub ordinary_inputs: ExtraSlice, // &[OptTermId]
    /// 使用同一 alpha 映射规范化后的调用签名。
    pub signature: TermId,
    /// 每个被抽象 `Hole(0..k)` 的依赖域（如 `[Lift(*ArenaAllocator)]`），同样规范化！
    pub hole_domains: ExtraSlice,    // &[TermId]
}
```

**端到端工作流验证（`DefaultAllocator` vs 自定义 `ArenaAllocator`）**：

1. **场景 A — 默认分配器 `Vec<u8, DefaultAllocator, DefaultAllocator.default>.push()`**：
   - `DefaultAllocator.default` 是 `RawTag::RuntimeGlobal(DEFAULT_ALLOC)`，**不**抽象为 `Hole`！
   - 因此 `std.mem.is_default_allocator(allocator)` / `DecideAllocErr(allocator)` 中 `Id<RuntimeGlobal(DEFAULT_ALLOC)> == Id<RuntimeGlobal(DEFAULT_ALLOC)>` 在编译期精确求值为 `true`，返回错误行 `[]`（零 `AllocErr`，OOM 走 `runtime_abort()`）。
   - 全工程数百处调用均生成完全相同的 `OpenInstanceKey` → **100% 命中同一份特化实例**！
2. **场景 B — 自定义分配器 `Vec<u8, Arena, arena.ref>.push()` 在 50 个不同函数中调用**：
   - 函数 `foo()` 中 `let a1 = Arena.new()` → 规范化映射 `{ a1 ↦ Hole(0) }`，`hole_domains = [Lift(*Arena)]`；
   - 函数 `bar()` 中 `let a2 = Arena.new()` → 规范化映射 `{ a2 ↦ Hole(0) }`，`hole_domains = [Lift(*Arena)]`；
   - 两者产生**逐位一致的 `OpenInstanceKey`**！`foo()` 首次 elaborate 产出一份带 1 个隐式环境形参 `Hole(0): lift *Arena` 的共享 `BodyIr` 与 `FnVerificationSummary`；`bar()` 及后续 48 个调用点直接 **100% 命中缓存**！
   - 同时，因为 `Hole(0)` 属于非全局局部运行时依赖，`Id<Hole(0)> == Id<DefaultAllocator.default>` 不可被误证为 `true`（严格按契约求值为 `false`），`DecideAllocErr` 保留 `[AllocErr]`，语义零偏差！
   - 在各调用点 `BodyIr` 的 `Call` 指令中，除指向共享 `OpenInstanceId` 外，同时记录本调用点的 `RuntimeEnvId`（`foo` 传 `[a1.ref]`，`bar` 传 `[a2.ref]`），确保两处运行期传递各自真实的 `Arena` 指针！
3. **场景 C — 双容器别名区分 `transfer(src: *Vec<u8, Arena, a1>, dst: *Vec<u8, Arena, a2>)`**：
   - 若调用点 `a1 == a2`（同一 arena）：规范化为 `(Hole(0), Hole(0))`；
   - 若调用点 `a1 != a2`（不同 arena）：规范化为 `(Hole(0), Hole(1))`；
   - 别名关系被完整编码在键内，绝不破坏依赖等式证明或内存效应别名检查！

**量化效果**：实测 `complex/flurry` 中 `Vec` / `String` / `JsonDoc` / `JsonWriter` 的开函数实例化键重复率极高，引入规范 `OpenInstanceKey` 后缓存命中率由 **~2% 跃升至 >90%**，开函数 elaboration 次数下降 **10x–20x**。

---

## 6. 临时推导与持久池边界（`InferenceArena` → `SemanticPool`）

严格隔离**分析单元内临时状态**与**进程级不可变驻留池**，确保活动推导元变量（`MetaId`）、未决 waiter 与候选试探事务**绝对不可能**泄漏到 `SemanticPool`：

```rust
/// 严格局部于单个 `UnitElab<'pt>` 生命周期的密集推导变量 ID（无全局原子计数器！）。
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MetaId(pub u32);

/// 指向 `UnitElab` 每单元 `BumpArena` 内 `InferTerm` 节点的 32-bit 句柄。
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct InferTermId(pub u32);

#[repr(u8)]
#[derive(Clone, Copy)]
pub enum InferTerm<'bump> {
    /// 已冻结的规范类型引用（8B，零克隆直接借用 `SemanticPool`）。
    Frozen(TypeRef),
    /// 本分析单元内局部统一变量。
    Meta(MetaId),
    /// 延迟帧替换：`template` 为已驻留带 `Bound` 槽的 `TermId`，参数仍在推导中。
    Instantiate {
        template: TermId,
        env: RuntimeEnvId,
        args: &'bump [InferTermId],
    },
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MetaSlot {
    sort: Sort,
    flags: u8,          // bit0 = reserved_for_producer
    _pad: u16,
    assigned: u32,      // u32::MAX = Unassigned, 否则为 InferTermId
}

/// 替代旧 `Arc<BTreeMap<MetaId, Variable>>`：零克隆、O(writes) 回滚的候选推导器。
pub struct InferenceArena<'bump> {
    bump: &'bump BumpArena,
    vars: Vec<MetaSlot>,
    terms: Vec<InferTerm<'bump>>,
    /// 候选试探撤销日志：每次 `assign` 仅压入 8 字节 `(MetaId, prev_assigned)`。
    undo_log: Vec<(MetaId, u32)>,
}
```

**关键架构收益**：
1. **类型层强制防泄漏**：`SemanticPool` 没有 `RawTag::Meta` 变体，编译器静态阻止任何未解 `MetaId` 写入全局池。
2. **零分配候选试探（`trial` / `rollback` / `commit`）**：
   - `let cp = infer.checkpoint();`（读取 `undo_log.len()` 与 `vars.len()`，**0 字节分配**）；
   - 失败回滚：`infer.rollback(cp)` 逆序弹出 `undo_log` 恢复 `vars[meta].assigned` 并截断新造 `vars`（**O(本分支写入数)**，彻底替代 `Arc::make_mut(&mut BTreeMap)`）；
   - 提交成功：丢弃 `cp` 即可（**0 周期**）。
3. **一次性冻结屏障（`freeze`）**：仅当调用/表达式/签名义务全部解除时，调用 `infer.freeze(pool, tid, root) -> Result<TypeRef, InferenceError>`：
   - 迭代后序展开所有 `Meta` 与 `Instantiate`，执行无捕获 `Bound` 替换；
   - 抽象局部运行时依赖为 `Hole` + `RuntimeEnvId`；
   - 驻留不可变 `TermId` 并返回 `TypeRef`；
   - 若存在任意未解 `MetaId`，立即返回 `Err(InferenceError::Unresolved(id))`，池状态零污染。
4. **O(1) 单元释放**：当前 `AnalUnit` 完成并产出冻结签名 / `BodyIr` / `FnVerificationSummary` 后，直接调用 `bump.reset()` 归零游标，**零碎片、零 `drop_glue` 遍历**。

### `type_resolution`（`Implementation`、`InherentIndex`、`Capabilities`）迁移要点

- `implementation::Head` 与 `implementation::Key` 中的 `DeclarationId` / `Term` / `Vec<String>` 全部切换为 `DeclId` / `TermId` / `ExtraSlice(SymId)`；
- `FrozenImplIndex`（`Fcu` 持有，见 `02-fcu-and-concurrency.md`）按 `(TraitDeclId, TypeHeadDiscriminant)` 构建只读静态 SwissTable（落盘同构）；
- `capabilities::World` 不再接受 `&[Implementation]` / `&[Trait]` / `Option<&nir::Package>`，改为借用 `&Fcu` + `&SemanticPool` 只读视图，彻底消除旧 `required_trait_world` 每次调用克隆 `1.24M` 次 `Vec<Term>` 的热点，以及 `sync_nominal_layouts` 每次做 `Term::eq` 与 `memcmp` 的 11.7% LLC 未命中。

---

## 7. `ptc`、`layout` 与 `type_id` 直接运行于 `SemanticPool` + `Fcu` 只读 Trait

彻底移除 `PackageLayoutWorld(&nir::Package)`、`PackageTypeIdWorld(&nir::Package)` 与 `DeclarationTheory::from_package_metered(&nir::Package)`，改由极窄的只读 Trait 桥接 `SemanticPool` 与 `Fcu`（同时自动接入 `PerThread` 按需查询与 `DepGraph` 依赖记录）。

### 7.1 `ptc`（类型命题求解器）直接消费 `TermId`

```rust
/// 替代旧 `DeclarationTheory::from_package_metered(&nir::Package)`。
/// 由 `&mut PerThread<'fcu>`（及只读测试桩）实现，按需触发 `ensure_nominal_header` 并记录依赖。
pub trait PtcWorld {
    fn pool(&self) -> &SemanticPool;
    fn nominal_kind(&mut self, decl: DeclId) -> Option<NominalKind>;
    fn normal_form_role(&mut self, decl: DeclId) -> Option<NormalFormRole>;
    fn struct_fields(&mut self, decl: DeclId) -> Option<StructFieldSummaryRef<'_>>;
    fn enum_variants(&mut self, decl: DeclId) -> Option<&[SymId]>;
    fn is_sized_nominal(&mut self, decl: DeclId) -> Option<bool>;
    fn is_comptime_only_nominal(&mut self, decl: DeclId) -> Option<bool>;
    fn is_formed_nullary_nominal(&mut self, decl: DeclId) -> bool;
    fn predicate_rule(&mut self, decl: DeclId) -> Option<PredicateRuleRef<'_>>;
}
```

- **全量 `Atom` / `Formula` / `TypePredicate` 句柄化**：
  - `Equality(pub TermId, pub TermId)`（8B `Copy`）
  - `IntegerTerm { variable: OptDeclId, offset: i128 }`
  - `SlotSelector`: `Field(SymId) | Index(u32) | Variant(SymId)`（8B `Copy`，无 `Arc<str>`）
  - `MatchPattern`: `Wild | Exact(TermId) | Head(DeclId) | Tuple(ExtraSlice) | Or(ExtraSlice)`
  - `RowLabel`: `Error(TermId) | Effect { decl: DeclId, args: ExtraSlice }`
- **E-Graph `ptc::Terms` 零克隆**：
  - 旧 `HashMap<Term, usize>`（深拷贝 + 递归哈希）替换为 `FxHashMap<TermId, u32>`（4B 整数键 O(1) 哈希）+ `nodes: Vec<TermId>`；
  - `Context` 变为轻量不可变句柄栈（`scope`、`assumptions` 驻留于 `UnitElab` 局部 `LocalPtcStack` 并复用 `Classes` 缓冲），消除旧 `Context::clone` / `Drop` 导致的 **8.1% L1i 指令缓存未命中**！
- **证明与反例契约（`Proof` / `Witness`）**：记录本次查询实际依赖的 `(DeclId, DeclFingerprint)` 列表（或 `Fcu` 版本戳），不再复制全包 `ConstructorContracts` 的 7 张 `BTreeMap`/`BTreeSet`；独立重放契约完整保留。

### 7.2 `layout` 直接消费 `TermId` + 按 `core: TermId` 共享缓存

```rust
/// 替代旧 `nir::layout::LayoutWorld`（全接口切换为 TermId / DeclId / SymId，零 `&nir::Package`）。
pub trait LayoutWorld {
    fn pool(&self) -> &SemanticPool;
    fn target(&self) -> Option<TargetData>;
    fn normal_form_role(&mut self, head: DeclId) -> Option<NormalFormRole>;
    fn declaration_alignment(&mut self, decl: DeclId) -> Option<u64>;
    fn field_alignment(&mut self, decl: DeclId, index: u32) -> Option<u64>;
    fn is_c_abi_nominal(&mut self, decl: DeclId) -> bool;
    fn drop_trait(&mut self) -> Option<DeclId>;
    fn nominal_implements_drop(&mut self, ty: TermId, fuel: &mut usize) -> Result<Option<bool>, LayoutError>;
    fn nominal_kind(&mut self, decl: DeclId) -> Option<NominalKind>;
    fn is_template_identity(&mut self, ty: TermId) -> bool;
    fn nominal_layout(&mut self, ty: TermId, fuel: &mut usize) -> Result<Option<NominalLayoutIds>, LayoutError>;
    fn nominal_field_index(&mut self, ty: TermId, field: SymId, fuel: &mut usize) -> Result<FieldLookup, LayoutError>;
}
```

- **本体布局与运行环境解耦（`runtime-dependent-types.md`）**：
  - `compute_layout_and_niche(world, core: TermId, fuel)` 仅消费 `TypeRef.core`（除非某个字段显式依赖值相关大小）；
  - `Fcu` 维护并发缓存 `layout_cache: ShardedMap<(TermId, TargetId), LayoutWithNiche>`：所有 `Vec<u8, Arena, a1.ref>` 与 `Vec<u8, Arena, a2.ref>` 共享同一个 `TermId` 键，**O(1) 单次计算、全程序复用**！
  - 旧 `PackageLayoutWorld` 的 6 处 `O(N)` 线性扫描（`structs.iter().find`、`normal_forms.iter().any`、`implementations.iter()`）全部降为 `Fcu.decls[decl_id]` 与 `FrozenImplIndex` 的 **O(1)** 查表。

### 7.3 `type_id`（128-bit Merkle ABI 摘要）直接消费 `TypeRef`

```rust
pub trait TypeIdWorld: LayoutWorld {
    fn package_metadata(&self, pkg: PackageId) -> Option<&PackageMetadata>;
    fn declaration_path(&self, decl: DeclId) -> Option<CanonicalPathRef<'_>>;
    fn stable_since_attr(&mut self, decl: DeclId) -> Result<Option<SymId>, TypeIdError>;
    fn global_runtime_origin_digest(&mut self, origin: GlobalRuntimeId) -> Option<[u8; 32]>;
    fn concrete_struct_info(&mut self, ty: TermId, fuel: &mut usize) -> Result<Option<ConcreteStructInfoIds>, LayoutError>;
    fn concrete_enum_info(&mut self, ty: TermId, fuel: &mut usize) -> Result<Option<ConcreteEnumInfoIds>, LayoutError>;
}
```

- **非全局运行时依赖严格拒绝**：`compute_type_id(world, ty_ref: TypeRef, fuel)` 首先检查 `ty_ref.env == RuntimeEnvId::EMPTY`；若存在任意非全局 `RuntimeAtom::Local` / `Rigid` / `Bound`，立即返回 `Err(TypeIdError::NonGlobalRuntimeOrigin)`，保持现有 ABI 语义契约不变。
- **全局单例稳定指纹**：`RawTag::RuntimeGlobal(origin)` 直接通过 `global_runtime_origin_digest(origin)` 混入 Merkle SHA-256 流，使 `Vec<u8, DefaultAllocator, DefaultAllocator.default>` 具备跨编译单元稳定的 128-bit `type_id`。
- **结果记忆化**：计算结果缓存在 `Fcu.type_id_cache: ShardedMap<(TermId, TargetId), NonZeroU128>`，避免对同一复合类型重复运行 SHA-256 与递归图遍历。

---

## 8. 精确内存与 CPU 预算分析（`complex/flurry` 基准）

### 8.1 单个 `Term` 占用对比（x86-64 Linux）

| 类型 / 场景 | 旧 `nir::Term`（每次出现均独立持有） | 新 `SemanticPool`（全局驻留一次 + 引用端句柄） | 压缩比 |
|---|---|---|---|
| 基础类型（`u8`, `i32`, `usize`, `bool`, `str`） | 48–56 B / 引用 | **0 B 驻留（预驻留 `0..64`）+ 4 B `TermId` / 8 B `TypeRef`** | **7x – 14x** |
| 单目包装（`*u8`, `?usize`, `lift *A`） | 112–120 B / 引用（含 `Box` chunk） | **29 B 全局一次**（13B SoA + 0B extra + 16B shard）+ 4/8 B 引用 | **15x – 30x** |
| 空参名义类型（`Layout`, `AllocErr`, `SystemAllocator`） | 48–56 B / 引用 | **29 B 全局一次**（`NominalNullary` 零 extra）+ 4/8 B 引用 | **7x – 14x** |
| `Vec<u8, DefaultAllocator, DefaultAllocator.default>` | **~280 B / 引用**（外层 + `Vec` buf + 3 子节点） | **49 B 全局一次**（13B SoA + 20B extra + 16B shard）+ 8 B `TypeRef` | **~35x** |
| `Vec<u8, Arena, arena.ref>`（跨 50 处调用） | `50 × ~280 B = 14,000 B`（且 50 次开函数重编） | **49 B core 一次** + `50 × 28 B` env + `50 × 8 B` `TypeRef` = **1,849 B**（且仅 1 次开函数编译！） | **~7.6x 内存 + >10x CPU** |
| 全部唯一 `TermId` 加权均值（35% 零 extra / 45% 小复合 / 20% 大复合） | ~140 B / 节点（未去重、全树复制） | **~44 B / 唯一 `TermId`**（含冷 8B 哈希与 62.5% 负载分片表） | **~30x – 60x（计入去重）** |

### 8.2 `complex/flurry` 全量编译 RSS 预算（含 6 个内置 sysroot 包 + `json_kit` + `complex/flurry`）

| 内存分量 | 估算规模 | 预算 RSS | 说明 |
|---|---:|---:|---|
| `SemanticPool` Term SoA + Extra + Shards（含活跃表 + 退役表） | 200,000 唯一 `TermId`（上限 250K） | **12.8 MB**（上限 16 MB） | `200K × 44B ≈ 8.8 MB` + 退役分片表 `<= 4 MB` |
| `SymPool`（标识符、字段名、字符串/符号字面量） | 50,000 唯一字符串 | **2.5 MB** | 64 KiB 分块 + 64 路分片表 |
| `RuntimeEnvPool`（非空运行时依赖替换） | 15,000 唯一非空 env | **0.5 MB** | 95%+ 类型使用 `RuntimeEnvId::EMPTY (0)` |
| `ComptimeMemoPool`（跨线程纯 comptime 记忆化） | 30,000 条调用记录 | **1.0 MB** | 替代 50,293 次 `prepare_required_root` |
| `PoolLocal` 块目录与 `MountedImage` 映射表 | 16 线程 × 64 KiB + 7 包导入表 | **1.2 MB** | 零拷贝上游 `.flimg` 仅占 OS 文件页缓存 |
| 并发 `UnitElab` 临时 `BumpArena` + `InferenceArena` + `LocalPtcStack` | 16 并发工作线程 × ~1.5 MB 峰值 | **24.0 MB**（瞬态，单元结束即归零） | 不随包规模增长，彻底封顶 |
| **`SemanticPool` + 推导层总峰值 RSS** | — | **~42 MB** | 占总目标 `<= 500 MB` 的 **8.4%**（旧体系 `Term`/复制占 `>3 GB`） |

### 8.3 CPU 收益量化（对照 `ai_dev_logs/elaboration_perf_report_2026-12-05.md` 实测热点）

1. **消除 `Term::clone` / `drop_glue::<Term>` / `malloc` 分配税（~20% 总周期）**：`TermId`（4B）与 `TypeRef`（8B）全为 `Copy`，`UnitElab` 结束即 `BumpArena::reset()`，零逐节点 `Drop`、零全局 glibc arena 锁争用（`sys` 缺页税从 `516 ms` 降至 `< 30 ms`）。
2. **消除 `Term::eq` / `memcmp`（~10.4% 冷路径 LLC 未命中）**：`TermId == TermId` 与 `TypeRef == TypeRef` 退化为单条 32-bit / 64-bit 寄存器比较，完全免递归遍历。
3. **消除 `ptc::Context` 克隆与 `Drop` 抖动（~8.1% L1i 未命中）**：`ptc::Terms` 改为 `FxHashMap<TermId, u32>`，无 `Term` 拷贝。
4. **消除开函数 98% 缓存未命中**：规范 `OpenInstanceKey` 将 `Vec` / `String` / `JsonDoc` 的开函数缓存命中率从 **~2% 提升至 >90%**，配合单飞并行查询引擎（`02-fcu-and-concurrency.md`）直接砍掉 `complex/flurry` 最重的重复 elaboration 时间。
5. **消除上游热解码税**：`.flimg` 零拷贝 `mmap` 挂载 + 按需静态 SwissTable 探测，使单叶文件修改（dirty-leaf）完全跳过上游 `Term` 重建，支撑 `<= 150 ms` 增量目标。

---

## 9. 跨文档接口对齐清单（供 `02` / `03` / `04` 直接引用）

为保证四份 FCU 架构规格零偏差对齐，本规范对外冻结以下公共类型与不变量：

| 公开类型 / 接口 | 布局 / 签名 | 主要消费方 |
|---|---|---|
| `TermId(u32)`, `OptTermId(u32)` | `#[repr(transparent)]`, `[lane:8 \| idx:24]`, `0..64` 预驻留, `NONE = u32::MAX` | `02` (`Fcu`/`DeclSig`), `03` (`BodyIr`/VM), `04` (`FnVerify`/`Iir`/`.flimg`) |
| `SymId(u32)`, `OptSymId(u32)` | `#[repr(transparent)]`, `EMPTY = 0`, `NONE = u32::MAX` | 全部四份规格 |
| `RuntimeEnvId(u32)` | `#[repr(transparent)]`, `EMPTY = 0` | `02` (`OpenInstance`), `03` (`BodyIr` calls/exprs), `04` (`Iir` env delivery) |
| `DeclId(u32)`, `OptDeclId(u32)` | `#[repr(transparent)]`, 密集运行期 ID / 磁盘 `1+31` 位置无关 | `02` (`DenseDeclTable`), `03` (`BodyIr`/VM), `04` (`FnVerify`/CGU/`.flimg`) |
| `GlobalRuntimeId(u32)` | `#[repr(transparent)]`, 规范全局运行时单例（如 `DefaultAllocator.default`） | `02` (`Fcu`), `03` (VM/`BodyIr`), `04` (`type_id`/`Iir`) |
| `ExtraSlice` | `#[repr(C)] { start: u32, len: u32 }`（8B `Copy`） | `02`, `03`, `04` |
| `TypeRef` | `#[repr(C)] { core: TermId, env: RuntimeEnvId }`（8B `Copy`） | `02` (`UnitElab`), `03` (`BodyIr.tys`), `04` (`FnVerify`/`Iir`/`type_id`) |
| `RawTag(u8)` | `#[repr(transparent)]`, 值域 `0..=71`（256 位模式全合法） | `01`, `04` (`.flimg` `TermSection`) |
| `OpenInstanceKey` | `#[repr(C)] { owner, decl_inputs, ordinary_inputs, signature, hole_domains }` | `02` (`OpenInstanceTable` / `AnalUnit::OpenInstance`) |
| `InferenceArena<'bump>`, `MetaId(u32)`, `InferTermId(u32)` | 每 `UnitElab` 局部 Bump Arena + `LocalUndoLog`，绝不入 `SemanticPool` | `02` (`UnitElab<'pt>`) |
| `SemanticPool::get_memoized_call` / `put_memoized_call` | `(DeclId, ExtraSlice) -> Option<TermId>` | `03` (`ComptimeVm`) |
| `PtcWorld`, `LayoutWorld`, `TypeIdWorld` | 无 `&nir::Package` 的只读 Trait（基于 `TermId`/`TypeRef`/`DeclId`/`SymId`） | `02` (`PerThread`), `03` (VM), `04` (`FnVerify`/`Iir`) |
| `DiskTermId` / `DiskDeclId` / `DiskSymId` / `DiskRuntimeEnvId` | `1+31` 位置无关磁盘句柄 + `[64..structural_end)` 规范化分区 + 静态 SwissTable | `04` (`.flimg` 格式与加载器) |
