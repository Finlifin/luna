# 01 — `SemanticPool` 与两层类型表示规范

**语言：** [English](../../../../../docs/compilation/fcu-architecture/01-semantic-pool.md) · 简体中文

> **架构定位**：本规范定义 Flurry FCU（Flurry Compilation Unit）体系的底层语义驻留内核 `SemanticPool`、统一 32-bit 句柄编码、全量 62 种 `Term` 变体的无特判 SoA 布局、运行时依赖类型两层表示（`TypeRef { core, env }`）、临时推导边界（`InferenceArena` → `TermId`）以及 `ptc` / `layout` / `type_id` 的无 `nir::Package` 只读接口。
>
> **目标指标**：支撑 `luna check`（`complex/flurry`）从 `22.51s / 8.06 GB RSS` 降至 **`<= 1.1s / <= 500 MB`（冷编译）** 与 **`<= 150 ms`（单叶文件脏增量）**，并彻底删除 `nir::program::Package`。
>
> **权威语义边界**：严格遵守 `AGENTS.md` 第 5 节、[`../dod-and-parallelism.md`](../dod-and-parallelism.md) 与 [`../runtime-dependent-types.md`](../runtime-dependent-types.md)。
>
> **配套文档**：[`00-overview-and-roadmap.md`](00-overview-and-roadmap.md)（架构总览与实施路线）、[`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md)（`Fcu`、`PerThread`、`UnitElab`、`AnalUnit`、`DeclId`）、[`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md)（`BodyIr` 与直连 Comptime VM）、[`04-downstream-no-package.md`](04-downstream-no-package.md)（`FnVerify`、`Iir`、CGU 与 `.flimg`）。

---

## 1. 现状诊断：为何旧 `nir::Term` 是 CPU 与内存的根源瓶颈

在现代系统语言编译器中，类型、编译期常量与范式（normal form）是高频跨越前端、类型推导、命题约束求解、编译期求值、程序验证与代码生成的共享词汇。只要这一层的基础表示仍以“未去重的递归堆对象”存在，上层任何局部优化（如增加哈希缓存或多线程拆分）都会被隐式克隆、锁争用与缓存抖动彻底吞噬。

对现行 `compiler/nir/src/types.rs`、`compiler/type_resolution/`、`compiler/ptc/` 与 `compiler/elaboration/src/program/{generated_functions.rs,open_functions.rs}` 的完整审计揭示了五个相互放大的结构性根因：

1. **未驻留递归堆树（`nir::Term`）**：`std::mem::size_of::<nir::Term>()` 在 64 位目标上高达 **48–56 字节**，且复合节点额外携带 `Box<Term>`（64B malloc chunk）与 `Vec<Term>`（每元素 48–56B + 16B 堆头）。单个 `Vec<u8, DefaultAllocator, DefaultAllocator.default>` 占用 **~280 字节**，并在 `Expr.ty`、`Local`、`Function.signature`、`InstanceKey`、`InferenceContext`、`ptc::Terms` 与 19 次整包 `nir::Package::clone()` 间被深拷贝数百万次（实测 `malloc`/`free`/`memcpy` 占热路径周期 `>20%`，`Term::eq` + `memcmp` 占冷路径 LLC 未命中 `>10%`，`Drop` glue 占 L1i 未命中 `>8%`）。
   - 更严重的是，递归堆树使得“比较两个复杂类型是否结构相等”的开销与树节点数成正比，且每次指针追逐都会触发离散缓存行缺失；而在生命周期结束时，编译器又必须沿着同一棵树逐节点执行 `drop_in_place`，把分配器与指令缓存再冲击一遍。
2. **`OpenInstance` 键混入调用点 `RuntimeId`（缓存命中率仅 ~2%）**：现行 `generated_functions::InstanceKey`（`compiler/elaboration/src/program/generated_functions.rs:6-11`）直接把调用点的 `Term::Runtime(RuntimeId { instance, local })` 和调用方局部 `Rigid` 放入 `declaration_inputs` 与 `signature`。凡是使用 `quote .allocator` 的容器方法（`Vec.push`、`String.push_str`、`JsonDoc.parse`），每个调用点都因不同的局部 `RuntimeId` 造成哈希 miss，迫使编译器重复 elaborate 同一方法数十至数百次。
   - 这意味着 Flurry 核心的运行时依赖 allocator 范式在旧架构下被错误地惩罚了：本应共享同一份函数体分析与验证摘要的方法，仅仅因为不同调用方传入了各自的局部变量 `arena1` 与 `arena2`，就被当作完全不同的特化体反复重算。
3. **`InferenceContext` 的全局原子与 `BTreeMap` 写时复制**：`type_resolution::InferenceContext` 使用全局 `AtomicU64` 分配 `MetaId` 并以 `Arc<BTreeMap<MetaId, Variable>>` 做候选试探（`trial()` 首次写入触发整棵 `BTreeMap` 克隆），且 `InferenceTerm::Stable(Term)` 反复克隆完整 `Term` 树。
   - 在 trait 实现解析、方法接收者适配与重载/约束候选搜索中，绝大多数 `trial()` 分支都会快速失败并回滚。写时复制 `BTreeMap` 将每一次试探写入都变成了 `O(N)` 的整表拷贝与分配。
4. **`ptc`、`layout` 与 `type_id` 绑定在 `&nir::Package`**：
   - `ptc::Terms` 每次查询重建 `HashMap<Term, usize>` 并深拷贝全部子项；`DeclarationTheory::from_package_metered` 线性遍历并复制整包声明。
   - `PackageLayoutWorld` 与 `PackageTypeIdWorld` 在 `package.structs`、`package.normal_forms`、`package.implementations` 上做 `O(N)` 线性扫描，且没有基于规范 `TermId` 的共享布局/摘要缓存。
   - 由于三者都要求借用完整的 `&nir::Package`，导致单函数并行查询无法独立触发，整包数据结构也无法退役。
5. **序列化与内存格式割裂**：旧手写 `nir::codec` 必须递归编解码 `Term` 树，冷启动无法零拷贝 `mmap` 挂载上游包（`builtin`/`meta`/`build`/`attrs`/`std`/`json_kit`）。每次增量检查都必须把整个上游依赖图重新反序列化为百万级零散堆块，直接堵死了 `<= 150 ms` 脏叶增量目标。

### 1.1 五类根因与 `SemanticPool` 解法对照

| 结构性根因 | 旧 `nir::Term` 瓶颈表现 | `SemanticPool` 根治机制 |
|---|---|---|
| 递归堆树克隆与比较 | 48–56B/节点 + 离散 `Box`/`Vec`；`malloc`/`Term::eq`/`Drop` 占 >38% 热路径税 | 4B `TermId` / 8B `TypeRef` 全 `Copy` 句柄，单指令相等比较，零逐节点 `Drop` |
| `OpenInstance` 键被局部 `RuntimeId` 污染 | 缓存命中率 ~2%，`Vec`/`String` 方法被重复 elaborate 数十至数百次 | 两层 `TypeRef { core, env }` + `OpenInstanceKey` 左到右洞规范化（命中率 >90%） |
| 推导器全局原子与 CoW `BTreeMap` | 每次候选试探复制整表，`MetaId` 争夺全局缓存行 | 单元局部 `InferenceArena<'bump>` + 8B `undo_log`（0 分配试探、O(writes) 回滚） |
| 求解器强绑定 `&nir::Package` | `O(N)` 线性扫描 + 复制 `ConstructorContracts`，无法并发与按需加载 | 极窄只读 trait `PtcWorld`/`LayoutWorld`/`TypeIdWorld` 直连 `SemanticPool` + `Fcu` |
| 序列化与内存格式割裂 | 冷启动与增量编译反复递归解码上游包 | 4KB 页对齐 `.flimg` 零拷贝 `mmap` + `1+31` 位置无关句柄 + 静态 SIMD SwissTable |

`SemanticPool` 通过 **“统一 32-bit 句柄 + 分片无锁读 SoA 分块存储 + 两层运行时依赖表示（`TypeRef { core, env }`）+ 零拷贝 `.flimg` 映射”** 一次性根除上述五类瓶颈。

### 1.2 内存放大与缓存雪崩的量化拆解

以标准库最高频容器类型 `std.collections.Vec<u8, DefaultAllocator, DefaultAllocator.default>` 为例，可以直观看到旧 `nir::Term` 树在 64 位 Linux（glibc/jemalloc 16B 对齐块头）下如何制造灾难性的内存放大：

```text
旧 nir::Term（每次出现独立深拷贝，共 5 个分散堆对象，总计 ~280 B / 引用）:
  外层 Term::Nominal { decl(16B), args: Vec<Term>(24B) }       --> 56 B（枚举槽）
    └─ Vec 堆缓冲区（16B malloc 头 + 3 × 56B 元素槽）           --> 184 B
         ├─ args[0] = Primitive(U8)                            --> 内联于 Vec 槽
         ├─ args[1] = Nominal(DefaultAllocator, [])            --> 内联于 Vec 槽
         └─ args[2] = Runtime(RuntimeId { inst, local })       --> 内联于 Vec 槽（或附加 Box 路径 ~40 B）
  每次 Expr.ty / Local.ty / Function.signature / InstanceKey 拷贝均复制整棵树 + 触发 1~2 次 malloc/free！

新 SemanticPool（全程序唯一驻留一次，引用端仅传 8B 寄存器值）:
  全局唯一 core TermId（13B SoA + 20B extra [decl, 3, U8, DefaultAlloc, RuntimeGlobal(DEFAULT)] + 16B shard）
                                                               --> 49 B（全局仅 1 份！）
  每处 Expr.ty / Local.ty / Signature 引用：TypeRef { core: TermId(4B), env: EMPTY(4B) }
                                                               --> 8 B（纯寄存器 Copy，0 次 malloc/free）
```

同样，在旧版开函数特化路径中，调用点局部 `RuntimeId` 引发的缓存雪崩链条如下：
1. 函数 `parse_object` 创建局部 `arena1`，调用 `buf.push(b)`；旧 `InstanceKey` 将 `RuntimeId { instance: parse_object, local: slot_arena1 }` 原样塞入 `declaration_inputs` 与 `signature`。
2. 函数 `parse_array` 创建局部 `arena2`，调用完全相同的 `buf.push(b)`；旧 `InstanceKey` 携带 `RuntimeId { instance: parse_array, local: slot_arena2 }`，哈希与步骤 1 完全不同，强制重新 elaborate 整个 `Vec.push` 及其内联辅助函数（`reserve`、`grow_amortized`、`deliver_alloc`）。
3. 即使在同一个函数 `parse_object` 内，不同词法块中的两个 `Arena` 绑定或两次临时借用也会产生不同 `local` 槽号，最终导致整个工程中 `OpenInstance` 命中率跌至 **~2%**，成为冷启动 `22.51 s` 的最大单一 CPU 热点。

---

## 2. 统一 32-bit 句柄体系与位编码

### 2.1 跨四份规格共享的公开句柄类型

所有核心句柄均为 `#[repr(transparent)]` 32-bit Pod 整数（`Copy + Eq + Hash + Ord`，无堆分配、无 `Drop`），`ExtraSlice` 与 `TypeRef` 为无填充 `#[repr(C)]` 64-bit Pod 结构体。跨 `semantic_pool`、`body_ir`、`fcu`、`fcu_ptc`、`fcu_tyres`、`comptime_vm`、`fcu_elab`、`fcu_verify` 与 `fcu_iir` 全部直接复用以下规范定义：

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

#### 句柄布局与语义约束要点

1. **零开销空值契约**：`OptTermId`、`OptSymId`、`OptDeclId` 统一保留 `u32::MAX`（`0xFFFF_FFFF`）作为哨兵空值 `NONE`。由于虚拟地址空间明确保留 `0xFFFF_FFFF` 不予分配，任何合法驻留句柄都不会与 `NONE` 冲突；在 Rust 与 Flurry 侧均保证 `size_of::<OptTermId>() == 4` 且无额外 tag 字节。
2. **明确区分 `EMPTY = 0` 与 `NONE = u32::MAX`**：
   - `SymId::EMPTY = SymId(0)` 表示已存在的空字符串 `""`，而 `OptSymId::NONE = OptSymId(u32::MAX)` 表示“缺失符号”（例如无显式 ABI、匿名参数或无名称字段）。二者绝不可混用。
   - `RuntimeEnvId::EMPTY = RuntimeEnvId(0)` 表示“零洞空替换环境”（闭合类型或仅依赖全局单例的类型），并非缺失或错误状态。
3. **`ExtraSlice` 的规范空切片不变量**：当 `len == 0` 时，`start` 必须固定为 `0`。该不变量保证了两个空 `ExtraSlice` 的逐字段 `Eq`/`Hash` 恒等，不会因不同的历史游标偏移破坏哈希驻留唯一性。
4. **`TypeRef` 不可降格为 `TermId` 做类型相等性判定**：凡涉及运行时依赖类型的语义比较、类型检查、单态化键与方法解析，必须传递完整 `TypeRef`（8B）；只有明确只依赖本体形状的查询（例如非值相关大小的布局计算）才允许显式投影 `ty_ref.core`。
5. **`Sort` 与源码类型的区分**：`Sort` 是编译器内部的三值语义域分类（类型域 `Type`、编译期值域 `ComptimeValue`、运行时身份域 `Runtime`），用于验证 `Hole`、`Bound`、`Rigid`、`NormalForm` 参数槽位是否域匹配，不是 Flurry 源码里的类型。

#### 2.1.1 编译期 ABI 与 Niche 布局静态断言

`semantic_pool` crate 在模块根部强制包含以下编译期断言，确保任何重构不会在无意中引入结构体填充字节或破坏零开销 niche 布局：

```rust
const _: () = {
    use core::mem::{align_of, size_of};
    assert!(size_of::<TermId>() == 4 && align_of::<TermId>() == 4);
    assert!(size_of::<OptTermId>() == 4 && align_of::<OptTermId>() == 4);
    assert!(size_of::<SymId>() == 4 && align_of::<SymId>() == 4);
    assert!(size_of::<OptSymId>() == 4 && align_of::<OptSymId>() == 4);
    assert!(size_of::<RuntimeEnvId>() == 4 && align_of::<RuntimeEnvId>() == 4);
    assert!(size_of::<DeclId>() == 4 && align_of::<DeclId>() == 4);
    assert!(size_of::<OptDeclId>() == 4 && align_of::<OptDeclId>() == 4);
    assert!(size_of::<GlobalRuntimeId>() == 4 && align_of::<GlobalRuntimeId>() == 4);
    assert!(size_of::<ExtraSlice>() == 8 && align_of::<ExtraSlice>() == 4);
    assert!(size_of::<TypeRef>() == 8 && align_of::<TypeRef>() == 4);
    assert!(size_of::<RawTag>() == 1 && align_of::<RawTag>() == 1);
    assert!(size_of::<Sort>() == 1 && align_of::<Sort>() == 1);
};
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

#### 为何从早期 `8+24` 演进为 `1+31` 分页虚拟地址空间

在早期的通道切分方案（`[lane: 8 | local_idx: 24]`）中，高 8 位同时被工作线程通道（`0..127`）与只读挂载镜像（`128..254`）瓜分，导致三类工程硬上限：① 单线程/单镜像最多仅 16.77M 项，在超大规模生成代码或长生命周期驻留守护进程中存在逼近上限风险；② 整个依赖图最多只能同时挂载 127 个上游 `.flimg` 包镜像，无法容纳大型多包生态；③ 共享 24 位或 32 位单一线性 `extra` 缓冲会在大型工程中触碰 4 GiB 偏移边界。

切换至 `1+31` 分页虚拟地址空间后：
- **地址空间利用率翻倍且彻底去上限化**：本地可写空间拥有完整的 `2^31 - 64`（约 21.4 亿）项容量，按 16,384 项/块（`CHUNK_SHIFT = 14`）划分为 131,072 个分块，通过 2 层无锁目录（顶层 128 槽 × 二级 1,024 槽）按 `O(1)` 两级索引定位；工作线程 `PoolLocal` 仅在耗尽当前 16K 块时通过一次 `AtomicU32::fetch_add(1)` 领取下一个独占块编号，日常写入 100% 线程私有无竞争。
- **每块独立 `extra` 缓冲消除全局 4 GiB 溢出**：每个 16K Term 分块绑定独立块级 `extra` 缓冲，块内相对偏移天然远小于 32 位上限，彻底根除全局单一 `extra` 偏移溢出的结构性风险。
- **无限上游 `.flimg` 镜像数量**：高位 bit 31 = `1` 的 `2^31 - 1` 空间全部归属只读 `mmap` 挂载镜像。每个镜像按其实际项数 `count - 64` 紧密领取一段连续虚拟区间 `[term_base, term_end)`，无需为小包浪费整整 16.77M 的固定通道槽位；64K 粗粒度页目录（`(raw - 0x8000_0000) >> 16`）在绝大多数情况下只需 1 次数组查表即可直接定位宿主 `MountedImage`（跨 64K 边界的极少数槽位做 1–2 次短区间检查即可）。
- **与 31 位磁盘句柄同宽**：内存中本地可写区间（低 31 位）与磁盘 `DiskHandle` 的本地段（低 31 位）位宽完全一致，使单镜像容量提升至 `2^31` 时不发生截断。

> **跨镜像 O(1) / O(log M) 去重与 `.flimg` v5**：
> - **结构前缀（`64..structural_end`）**：挂载时一次性规范化并将新增规范项注册进统一 64 分片表，后续 `intern` 与兄弟镜像挂载均以 **O(1)** 命中。
> - **锚定项（`structural_end..count`）**：利用镜像单调递增且互不相交的 `[decl_base, decl_end)` 区间，按最大引用 `DeclId` 与最大已挂载子 `TermId` 直接定位唯一候选镜像（**O(log M)**），仅探测该单个镜像的只读 SIMD Swiss Table，彻底消除 O(M) 多镜像线性扫描。
> - **`.flimg` v5**：单镜像项上限提升至 `2³¹`（`0x8000_0000`），且 `DeclTable` 记录（84 字节/条）将 ABI/内建符号索引从 `flags` 高 26 位迁出至独立 31 位字段 `abi_or_builtin_sym: u32`（`u32.MAX` 表示缺失）。

#### 2.2.1 虚拟地址解码算法与 `.flimg` v5 84 字节 `DeclTable` 演进

在 `1+31` 分页虚拟地址空间下，将任意有效 `TermId` 解码至物理存储位置仅需无分支位运算与至多两次 L1d 目录查表：

```rust
pub const PREINTERNED_COUNT: u32 = 64;
pub const MOUNTED_BASE: u32 = 0x8000_0000;
pub const SLAB_CHUNK_SHIFT: u32 = 14;         // 16,384 items / chunk
pub const SLAB_CHUNK_MASK: u32 = (1 << SLAB_CHUNK_SHIFT) - 1;
pub const SLAB_DIR2_SHIFT: u32 = 10;          // 1,024 chunks / L2 dir
pub const SLAB_DIR2_MASK: u32 = (1 << SLAB_DIR2_SHIFT) - 1;
pub const MOUNTED_COARSE_SHIFT: u32 = 16;     // 64K 粗粒度镜像目录页大小

pub enum TermLocation {
    /// 全局预驻留（0..64），直接索引固定常驻块 0。
    Preinterned(u32),
    /// 本地可写 16K Slab：2 层无锁目录 (128 × 1,024) + 块内偏移。
    LocalSlab { dir1: usize, dir2: usize, offset: usize },
    /// 只读 mmap `.flimg` 挂载镜像：通过 64K 粗粒度目录定位宿主镜像与镜像内索引。
    MountedImage { img_idx: u32, disk_idx: u32 },
}

#[inline(always)]
pub fn decode_term_location(&self, id: TermId) -> TermLocation {
    let raw = id.0;
    debug_assert_ne!(raw, u32::MAX, "niche sentinel cannot be dereferenced");
    if raw < PREINTERNED_COUNT {
        return TermLocation::Preinterned(raw);
    }
    if raw < MOUNTED_BASE {
        let chunk_id = raw >> SLAB_CHUNK_SHIFT;          // 0..131,072
        let dir1 = (chunk_id >> SLAB_DIR2_SHIFT) as usize; // 0..128
        let dir2 = (chunk_id & SLAB_DIR2_MASK) as usize;   // 0..1,024
        let offset = (raw & SLAB_CHUNK_MASK) as usize;     // 0..16,384
        return TermLocation::LocalSlab { dir1, dir2, offset };
    }
    // 高位 bit31 == 1：进入 64K 粗粒度目录 O(1) 定位宿主镜像
    let coarse_slot = ((raw - MOUNTED_BASE) >> MOUNTED_COARSE_SHIFT) as usize;
    let img_idx = self.mounted_coarse_dir.locate(coarse_slot, raw);
    let img = &self.mounted_images[img_idx as usize];
    let disk_idx = (raw - img.term_base) + PREINTERNED_COUNT;
    TermLocation::MountedImage { img_idx, disk_idx }
}
```

`.flimg` v5 同步升级 `DeclTable` 为 **84 字节/条**定长记录，解决旧版将 ABI/内建符号索引塞入 `flags` 高 26 位导致符号表超过 `2^26`（6,710 万）或扩展低位标志受限的瓶颈：
- 将 `abi_or_builtin_sym: u32` 独立为完整的 31 位磁盘符号索引（`u32::MAX` 表示无显式 ABI 且非内建符号绑定），与 `DiskSymId` 的 `1+31` 位宽完全匹配；
- 原 `flags` 字得以完整保留给可见性、稳定性、内建豁免、normal-form 角色与安全层级标志，无需与符号下标抢占比特位。

### 2.3 全局预驻留表（`TermId(0..64)` 与 `SymId(0)`、`RuntimeEnvId(0)`）

索引 `0..64` 在 `SemanticPool::new()` 初始化时写入 `PoolLocal[0]` 的前 64 个槽位并写入对应 `Shard` 表，确保所有线程与所有 `.flimg` 镜像共享完全一致的固定 ID。任何新创建的 `SemanticPool`、任何离线生成的 `.flimg` 镜像以及任何编译期求值或测试桩都必须严格遵守下表编号，不得漂移：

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

#### 预驻留快路径带来的工程收益

1. **零哈希、零访存的常数构造**：前端、elaboration、layout 与 Comptime VM 构造任意基元类型、布尔常量、`0`/`1`/`-1`、`*u8`、`*void`、`?usize`、`?bool`、`?u8` 时，无需计算 `xxh3_64`，也无需触碰任何 `Shard` 缓存行，直接返回编译期常量 `TermId`。
2. **跨镜像零导入项**：所有 `.flimg` 镜像引用 `0..64` 时无需写入 `ImportTable`，也不消耗 `structural_remap` 空间，直接以恒等映射复用全局预驻留槽。
3. **保留槽位演化纪律**：`55..=63` 属于保留区间，未来新增预驻留常量必须递增 `.flimg` 格式版本号，确保旧镜像不会因槽位重解释产生静默错配。

#### 2.3.1 启动自举顺序与跨子系统预驻留快路径约定

`SemanticPool::new()` 启动时必须在任何工作线程 spawn 之前，于主线程按槽位 `0..55` 的严格递增顺序向 `PoolLocal[0]` 与 `term_shards` 完成确定性写入，并同时将 `SymId(0) = ""` 写入 `sym_shards`、`RuntimeEnvId(0) = []` 写入 `env_shards`。该自举契约保证以下四项不变性：
- **单指令分类**：`id.is_preinterned()` 退化为 `id.0 < 64`，`id.is_primitive()` 退化为 `id.0 < 30`，无需解引用任何块指针。
- **零分配常量返回**：`ComptimeVm`、`fcu_ptc` 与 `fcu_elab` 在构造布尔值、单位值、`0`/`1`/`-1`、空串、空元组与常用指针/可选类型时，直接返回编译期常量 `TermId`，完全跳过 `PoolLocal` 写入与分片锁。
- **跨进程哈希恒定**：预驻留槽 `0..55` 的 `hashes[i]` 由固定的确定性 `stable_hash64` 预先填充，使其作为复合类型子节点时（如 `Pointer(TermId::U8)` 或 `Nominal(Vec, [TermId::U8, ...])`）与任意动态驻留子项共享完全统一的 O(arity) 哈希公式。
- **空环境与空符号零开销判定**：`env.is_empty()` 即 `env.0 == 0`（单条 `TEST` 指令），覆盖 95%+ 常规类型与默认分配器容器，免除一切替换表访问。

### 2.4 持久化 `1+31` 位置无关句柄与零拷贝 `mmap` 规范化协议

遵循 [`../dod-and-parallelism.md`](../dod-and-parallelism.md)（§一.1 与 §二），落盘 `.flimg` 文件中**绝不出现**进程内线程号 `lane`、分块分配次序或临时 `DeclId`，而是使用 **`1+31` 位置无关句柄**（`DiskTermId`、`DiskDeclId`、`DiskSymId`、`DiskRuntimeEnvId`）：

```text
31  30                                                0
+---+-------------------------------------------------+
| 0 | 本镜像内部密集索引（0..64 为全局预驻留，64..N 本包）  |
+---+-------------------------------------------------+
| 1 | 本镜像头部 ImportTable 下标（绑定至上游 128-bit 哈希） |
+---+-------------------------------------------------+
```

**跨多 `.flimg` 镜像的全局唯一性保证（零重复 `TermId`、零拷贝热数据）**：

一个看似棘手的工程矛盾是：一方面我们希望上游包（`builtin`、`meta`、`build`、`attrs`、`std`、`json_kit`）的 `.flimg` 镜像直接 `mmap` 挂载、零字节拷贝、零解码；另一方面我们又必须保证**全局规范唯一性**——即如果两个兄弟包各自构造了 `*i32` 或 `?str`，或者下游包在运行期动态构造了上游镜像已存在的 `Vec<JsonValue, DefaultAllocator, DefaultAllocator.default>`，它们在内存里必须解析到**同一个 `TermId`**，否则 `a == b` 的 `O(1)` 整数相等契约就会失效。

利用 Flurry 包依赖图的严格 **DAG 单向性**（`builtin → meta → build → attrs → std → json_kit → app`），写入 `.flimg` 时将本包 `TermSection` 拓扑排序为两个连续区间，从而以数学必然性同时解决零拷贝与全局唯一性：

1. **`[64 .. structural_end)` — 纯结构 / 无本包声明锚定项**（如 `*u8`、`?usize`、`fn(usize) -> void`，所有传递叶节点均属于基元或上游包）：每包通常仅 **200–1,000 条**。挂载 `.flimg` 时仅对该极小前缀做一次规范化驻留（耗时 `< 0.1 ms`），填充只读侧表 `structural_remap: Box<[TermId]>`，并将新增规范项注册进统一 64 分片表，使后续 `intern` 与兄弟镜像挂载均以 **O(1)** 命中。
2. **`[structural_end .. total_terms)` — 本包声明锚定项**（传递引用至少一个本包声明 `DeclId`，如 `JsonDoc`、`JsonValue`、`Vec<JsonValue, ...>`、本包函数签名，占整包 `TermSection` 的 **90%–95%**）：由于任何上游包或无依赖兄弟包在包 DAG 中都不可能引用本包的 `DeclId`，这些锚定项在数学上**不可能**与任何上游包或兄弟包冲突！直接挂载为只读 `mmap` 镜像并分配连续虚拟区间 `[term_base, term_end)`（`live_raw = term_base + (disk - 64)`），**零字节拷贝、零解码、零修改映射页**！

#### 挂载与解析四步协议

挂载单个 `.flimg` 镜像时的确定性步骤如下：

1. **校验头部与版本**：检查魔数、`.flimg` 版本号（含 v5 84B `DeclTable` 与 FLIM v8 函数收集位图格式校验）、页面对齐与导入包 128-bit 内容哈希。若上游镜像未挂载或哈希不匹配，立即拒绝挂载并回退重编。
2. **绑定导入表（`ImportTable`）**：按包拓扑顺序，将镜像头部 `ImportTable` 中的每条上游引用解析为已挂载的运行期 `TermId` / `DeclId` / `SymId` / `RuntimeEnvId`，填入该镜像的只读 `term_imports` 等侧表。
3. **规范化极小结构前缀（`64..structural_end`）**：顺序遍历 `[64 .. structural_end)`，将子节点经 `resolve_disk_term` 映射后调用统一 `intern_term`，将得到的全局规范 `TermId` 写入 `structural_remap`。因为该区间已按依赖拓扑排序，子节点必在父节点之前完成重映射。
4. **分配连续只读虚拟区间（`[term_base, term_end)`）**：为 `[structural_end .. total_terms)` 一次性分配连续虚拟地址空间，注册到 64K 粗粒度目录，无需遍历或拷贝该 90%–95% 区域中的任何字节；OS 仅在实际访问对应页时按需调页（Demand Paging）。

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
- 根据 `key` 中引用声明/子项的最大单调区间宿主 `owner_img`（利用镜像单调递增且互不相交的 `[decl_base, decl_end)` 区间做 **O(log M)** 二分，以及子 `TermId` 的 64K 目录 **O(1)** 定位），在 `owner_img` 的**只读静态 `mmap` SwissTable** 上用确定性 `stable_hash64` 做一次 SIMD 控制字节探测；
- 若命中，直接返回该 `mmap` 的 `TermId(owner_img.term_base + (idx - 64))`，无需将 `owner_img` 全部条目预热到内存哈希表中！
- 若未命中（说明这是一个下游首次构造、引用了上游声明的新组合，例如下游首次构造 `Vec<UpstreamType, ...>`），则走常规本地分片写入，新项落入当前可写 `PoolLocal` 空间，绝不修改只读镜像。

#### 内存安全与防 `SIGBUS` 契约

由此同时达成三项硬性系统保证：
1. **冷启动零解码、按页调入（Demand Paging）**：未触及的上游声明与类型甚至不会触发缺页异常进入 RSS。
2. **全局任意 `TermId` 严格规范唯一（`a == b` O(1) 结构相等）**：无论项来自预驻留表、上游镜像的结构前缀、上游镜像的锚定段，还是本轮动态驻留，其全局 `TermId` 唯一且一致。
3. **杜绝 `SIGBUS` UB**：所有 `.flimg` 映射严格采用只读 `PROT_READ` 私有/共享不可变映射；写入新镜像时始终写入同目录临时文件、落盘 `fsync` 后以内容寻址 `<hash>.flimg` 执行原子 `rename`，**永不对已存在镜像做原地 `truncate` 或原地覆写**，彻底消除多进程并发读写导致的 `SIGBUS` 未定义行为。

#### 2.4.1 多包 DAG 挂载实例与拒绝边界

考虑 `builtin → std → json_kit → app` 四层包依赖图，假设 `builtin` 有 1,200 个 `Term`、`std` 有 18,000 个 `Term`、`json_kit` 有 9,500 个 `Term`：

| 挂载顺序 | 包名 | `[64..structural_end)`（规范化前缀） | `[structural_end..total)`（零拷贝锚定段） | 分配的虚拟挂载区间 `[term_base, term_end)` | 耗时与拷贝字节 |
|---:|---|---:|---:|---|---|
| 1 | `builtin` | `64..310`（246 项） | `310..1200`（890 项） | `[0x8000_0000, 0x8000_0470)` | `< 0.05 ms` / 零拷贝热区 |
| 2 | `std` | `64..820`（756 项） | `820..18000`（17,180 项） | `[0x8000_0470, 0x8000_4A80)` | `< 0.12 ms` / 零拷贝热区 |
| 3 | `json_kit` | `64..490`（426 项） | `490..9500`（9,010 项） | `[0x8000_4A80, 0x8000_6F5C)` | `< 0.08 ms` / 零拷贝热区 |
| 4 | `app`（当前编译） | 动态写入本地 16K Slab | 动态写入本地 16K Slab | `0x0000_0040..` 本地可写区 | 仅分析脏文件 |

当镜像加载器遇到以下任意非法或陈旧情况时，**必须直接拒绝挂载**并向上游驱动返回明确的镜像失效原因（触发干净重编，绝不静默容忍或部分加载）：
1. **魔数或格式版本不匹配**：非 `.flimg` v5 / FLIM v8 镜像（例如旧 8+24 镜像或缺少收集位图校验的旧版本）。
2. **上游导入哈希失配**：`ImportTable` 中记录的 128-bit 上游包内容哈希与当前已挂载上游镜像不一致。
3. **拓扑序违例或越界引用**：`[64..structural_end)` 中某项引用了索引 `>= 自身索引` 的本地项（破坏单遍前向规范化前提），或 `ImportTable` 下标越界。
4. **非法标签或非法位图**：出现未定义保留 `RawTag`、FLIM v8 空位图/越界收集位，或出现进程内句柄 `RawTag::ValStoreHandle`（标签 `71`）。
5. **页对齐或截断损坏**：文件大小不足头部声明区段边界，或区段偏移不满足 4KB 页对齐与 4B `u32` 对齐要求。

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

#### 分片数量与并发伸缩性考量

- **默认 64 分片（2 的幂）**：在 16C/32T（如 Ryzen 9 9950X3D）并发编译负载下，写慢路径仅在去重表未命中（`<10%`）时才会获取 `Shard.mutate` 锁，且经由 64-bit `xxh3_64` 低 6 位均匀散列至 64 个独立缓存行分片，实测两线程同时争抢同一写锁的概率低于 2%，且读热路径（`>90%` 命中）全程 0 锁、0 原子写（仅 `Acquire` 加载）。
- **按需延迟初始化 `PoolLocal`**：虽然 `locals` 目录预留最多 128 个线程槽，但仅在实际参与工作的线程首次执行写入时才分配其首个分块；单线程（`threads = 1`）运行时不会为空闲线程槽分配任何 `TermChunk` 或 `ExtraChunk`。
- **`GlobalRuntimeRegistry` 的确定性**：规范全局运行时单例（如 `std.mem.DefaultAllocator.default` 及各模块 `static`）按确定性 `DeclId` 顺序或首次规范注册路径赋予唯一 `GlobalRuntimeId`，其摘要与语义身份不依赖线程调度先后。

### 3.2 每线程只追加分块 SoA（`PoolLocal`）

每个 `PoolLocal` 按 64B 缓存行对齐，彻底杜绝跨核伪共享（false sharing）：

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

> **关于分块粒度的实现对齐说明**：在 §2.2 的 `1+31` 分页虚拟地址空间下，本地可写区进一步将分块目录升级为固定 `CHUNK_SHIFT = 14`（16,384 项/块）的 2 层无锁目录（128 × 1,024）与每块独立 `extra` 缓冲；但 SoA 冷热三列分离（`tags` 1B、`data` 4B、冷 `hashes` 8B）、`CachePadded` 读写缓存行隔离、大负载旁路（`large_extras`/`large_strings`）以及下述连续切片与 Happens-Before 内存模型证明在两种块尺寸下完全同构。

#### SoA 冷热分离的缓存行算术

对比旧 AoS（结构体数组）布局，把 `TermChunk` 拆为 `tags`、`data`、`hashes` 三条独立并行数组，直接改变了 L1d 缓存密度：
- **单 `Sort` / 标签分派**：`pool.tag(id)` 与 `pool.sort(id)` 仅触碰 `tags` 列，单条 64B 缓存行可容纳 **64 个相邻 `Term` 的标签**，完全不把 8B `hash` 和 4B `data` 拉入 L1d。
- **结构匹配与子节点访问**：`pool.data(id)` 仅在标签匹配后按需读取，单条 64B 缓存行容纳 **16 个内联负载**；而 8B `hashes` 独立占据后续 32 KiB 空间，只有在 `intern_term` 计算父节点哈希或增量指纹计算时才会被触及，绝不污染类型检查与匹配热路径的缓存行。
- **读写缓存行物理隔离**：`write: CachePadded<UnsafeCell<PoolLocalCursor>>` 与所有只读 `AtomicPtr` 目录严格分置不同 64B 缓存行，确保写线程递增 `term_len`/`extra_len` 时不会使其他核上正在读 `term_chunks` 的缓存行失效（避免 MESI 乒乓）。

**连续切片与零 UAF 安全证明（Rust 内存模型 / Miri-Sound）**：

1. **切片连续性保证**：写入 `len <= EXTRA_CHUNK_LEN` 的变长负载时，若当前 `ExtraChunk` 剩余空间 `< len`，直接将 `extra_len` 对齐到下一个块起始偏移 `(chunk_idx + 1) << EXTRA_CHUNK_SHIFT`（浪费均摊 `< 0.1%`），从而保证 `extra_slice(slice) -> &[u32]` 始终返回**单个块内的连续 Rust 切片**；若 `len > EXTRA_CHUNK_LEN`，写入 `large_extras` 并将 `ExtraSlice.start` 高位/长度路径导向该 `Box<[u32]>`。字符串 `SymId` 采用相同规则，确保 `pool.sym_str(sym) -> &str` 零拷贝返回不可变 `&str`。
2. **Happens-Before 同步链**：
   - **唯一写者**：仅归属线程 `tid` 向 `PoolLocal[tid]` 追加写入（由 `PerThread<'fcu>` 独占 `&mut` 语义保证，不存在两个线程对同一 `UnsafeCell` 的并发写）。
   - **块发布顺序**：分配新块时，写线程先完成块零初始化，再通过 `chunk_slot.store(ptr, Ordering::Release)` 发布指针。
   - **项发布顺序**：写线程将 `tags`/`data`/`hashes`/`extra` 写完后，通过 `Shard` 槽位 `entry.value.store(id, Ordering::Release)`（或扩容时新表 `table.store(new_ptr, Ordering::Release)`）对外可见；在 `id` 发布之前，其他线程不可能获知该 `id`。
   - **读侧获取顺序**：任意读线程通过 `Shard` 查表或通过同步边（例如 `UnitSlot` 的 `Acquire`）拿到有效 `TermId` 后，按 `Acquire` 路径加载块指针并只读解引用对应下标；由于 `Release` 写先于 `Acquire` 读构成严格 Happens-Before，且已发布槽位在 `SemanticPool` 整个生命周期内**永不修改、永不重分配、永不搬移**，所有并发读均属于合法的共享不可变读。
   - **统一回收屏障**：仅当整个 `SemanticPool` 拥有独占 `&mut self`（`Drop` 或静默 GC 点，此时所有工作线程已汇合，无任何借用存活）时才统一释放所有块。
   - **结论**：在 C++20/Rust 原子内存模型与 Miri Stacked/Tree Borrows 下严格满足 **零数据竞争、零悬空指针、零读写锁、零全局 `malloc` 竞争**。

#### 3.2.1 `TermChunk` 与 `PoolLocal` 缓存行布局剖面

```text
TermChunk (52 KiB, 64B 对齐，冷热物理分层):
+-------------------------------------------------------------------+
| 0x0000..0x1000 ( 4 KiB) : tags[4096]   — 每 64B 缓存行装 64 个标签 |  <-- Sort/Tag 热扫区
+-------------------------------------------------------------------+
| 0x1000..0x5000 (16 KiB) : data[4096]   — 每 64B 缓存行装 16 个负载 |  <-- 结构匹配按需读取
+-------------------------------------------------------------------+
| 0x5000..0xD000 (32 KiB) : hashes[4096] — 每 64B 缓存行装  8 个哈希 |  <-- 仅 intern/指纹触碰（冷区）
+-------------------------------------------------------------------+

PoolLocal (跨核只读目录 与 单核私有游标 64B 隔离):
+-------------------------------------------------------------------+
| Cache Line 0..N : AtomicPtr<TermChunk/ExtraChunk/SymChunk/Env...> |  <-- 多核共享 Shared (S) 状态
+-------------------------------------------------------------------+
| 64B Padding Boundary (CachePadded)                                |
+-------------------------------------------------------------------+
| Cache Line N+1  : PoolLocalCursor { term_len, extra_len, ... }    |  <-- 仅归属核 Modified (M) 状态
+-------------------------------------------------------------------+
```

在 16 核同时向各自 `PoolLocal[tid]` 写入、同时交叉读取其他线程已驻留的 `TermId` 时，上述布局确保共享读目录所在缓存行稳定停留在 MESI `Shared (S)` 状态，而私有写游标稳定停留在归属核心的 `Modified (M)` 状态，彻底消除伪共享引发的总线嗅探流量。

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

#### `SemanticPool::intern_term(tid: ThreadId, key: &TermKey) -> TermId` 执行流

1. **预驻留 O(1) 快路径**：对 30 种基元、`DomainMarker`、`ValUnit`、`ValBool`、`ValIntI32(0/1/-1)`、`ValString(EMPTY)` 等直接返回固定常量 `TermId(0..64)`，零哈希、零访存。
2. **O(arity) 确定性哈希**：用固定种子 `xxh3_64` 对 `(RawTag, 立即字段, pool.stable_hash(child_i)...)` 计算 `full_hash: u64`。`shard_idx = (full_hash as usize) & (num_shards - 1)`，`hash_hi = (full_hash >> 32) as u32`。
   - 注意这里使用子项已缓存的确定性结构哈希 `pool.stable_hash(child_i)` 而非递归遍历子树，也不混入子项的运行期 `TermId` 编号——这保证哈希值与线程调度、分块分配次序 100% 无关，并且可以直接用于探测只读 `.flimg` 静态 SwissTable！
3. **无锁读探测（热路径，>90% 命中）**：
   - `table = shard.table.load(Ordering::Acquire)`；
   - 从 `slot = (hash_hi as usize) & table.mask` 线性探测：
     - `raw = entry.value.load(Ordering::Acquire)`；
     - 若 `raw == u32::MAX`：跳出探测（未命中）；
     - 若 `*entry.hash_hi.get() != hash_hi`：继续下一槽（32 位指纹过滤 99.99999998% 哈希碰撞，避免触碰冷 `PoolLocal` 内存）；
     - 若 `self.term_matches_key(TermId(raw), key)`：**直接返回 `TermId(raw)`**！
4. **按需 `mmap` 静态 SwissTable 探测**：若 `key` 归属某个已挂载上游 `.flimg` 镜像 `img`（由声明/子项最大包秩 O(1) / O(log M) 判定），直接用 `full_hash` 探测 `img.term_swiss_table`；若命中则记录/返回该 `mmap` `TermId`。
5. **分片写慢路径**：
   - 获取 `shard.mutate.lock()`；
   - 重载 `table` 并二次探测（处理并发竞争写入：另一线程可能刚把相同的 `key` 写入同一槽或触发了扩容）；若命中直接解锁返回；
   - 在当前线程私有 `PoolLocal[tid]` 无锁追加 `extra` 与 `(tag, data, full_hash)`，得到 `new_id`；
   - 若 `(len + 1) * 8 > capacity * 5`（负载因子 `> 62.5%`）：分配 2× 新 `ShardTable`、重散列旧项、填入 `new_id`、将旧表压入 `retired` 并 `shard.table.store(new_ptr, Ordering::Release)`；
   - 否则原地写 `*entry.hash_hi.get() = hash_hi` 后执行 `entry.value.store(new_id.0, Ordering::Release)`；
   - `len += 1`，释放分片锁并返回 `new_id`。

#### 确定性 `stable_hash64` 组合规则与 `intern_term` 参考实现骨架

为确保内存分片表与磁盘只读 `.flimg` 静态 SwissTable 使用**完全相同的 64-bit 哈希值**，`stable_hash64(key)` 严格遵循两条构造规则：
1. **域分离与零运行期 ID 混入**：哈希输入流依次喂入 `(RawTag(u8), 固定标量字段, 规范声明/符号稳定哈希, pool.stable_hash(child_i)...)`，**严禁**喂入子项的运行期 `TermId.0`（因为动态分配项的 `TermId.0` 取决于线程分块顺序）或内存地址；
2. **O(arity) 常量深哈希**：由于每个子项在写入 `TermChunk.hashes`（或 `.flimg` 哈希列）时已预存自身的 `stable_hash64`，父节点仅做 O(子项个数) 次 8 字节读取与 `xxh3_64` 混合，永不递归重算整棵子树。

```rust
pub fn intern_term(&self, tid: ThreadId, key: &TermKey<'_>) -> TermId {
    // 1. 预驻留 O(1) 快路径（0..64）
    if let Some(pre) = key.try_preinterned() {
        return pre;
    }
    // 2. O(arity) 确定性 64-bit 结构哈希（跨进程/跨线程/跨 .flimg 恒等）
    let full_hash = self.compute_stable_hash64(key);
    let shard_idx = (full_hash as usize) & (self.term_shards.len() - 1);
    let hash_hi = (full_hash >> 32) as u32;
    let shard = &self.term_shards[shard_idx];

    // 3. 无锁读探测（>90% 热路径命中，零原子写、零锁）
    let table = unsafe { &*shard.table.load(Ordering::Acquire) };
    if let Some(hit) = self.probe_table(table, hash_hi, key) {
        return hit;
    }

    // 4. 按需探测唯一候选只读 mmap 镜像的静态 SIMD SwissTable（O(log M) 定位宿主）
    if let Some(owner_img) = self.locate_candidate_mounted_image(key) {
        if let Some(hit) = owner_img.probe_static_swiss(self, full_hash, key) {
            return hit;
        }
    }

    // 5. 分片写慢路径：持分片锁 -> 二次探测 -> 写私有 PoolLocal -> 发布或 2x 扩容
    let mut state = shard.mutate.lock();
    let latest = unsafe { &*shard.table.load(Ordering::Acquire) };
    if let Some(hit) = self.probe_table(latest, hash_hi, key) {
        return hit;
    }
    let new_id = self.append_to_local_slab(tid, key, full_hash);
    if (state.len + 1) * 8 > latest.capacity * 5 {
        let new_table = self.rehash_grow_2x(latest, hash_hi, new_id);
        state.retired.push(latest as *const ShardTable as *mut ShardTable);
        shard.table.store(new_table, Ordering::Release);
    } else {
        self.insert_into_free_slot(latest, hash_hi, new_id);
    }
    state.len += 1;
    new_id
}
```

#### 并发安全性与内存界证明

- **为何不出现并发重复插入**：所有写入同一 `shard_idx` 的线程被 `shard.mutate` 串行化，且持锁后必然重载最新 `table` 执行二次探测。如果线程 A 与线程 B 同时对相同的 `key` 在无锁读路径未命中，先获锁的线程 A 会插入 `new_id` 并释放锁；后获锁的线程 B 在二次探测时必定看到线程 A 写入的 `new_id` 并直接返回，绝不会向 `PoolLocal[B]` 重复追加。
- **为何读线程在并发扩容时无 UAF**：扩容不会释放旧 `ShardTable`，而是将其指针推入 `retired` 保留至 `SemanticPool::drop`（或全局静默检查点）。仍在旧表上执行线性探测的读线程要么命中已有项，要么读到空槽进入步骤 5 持锁重载新表——两种结果都 100% 安全且最终一致。
- **退役表内存上界**：因为每次扩容按 `2x` 翻倍，所有历史退役表容量之和构成严格几何级数 `cap/2 + cap/4 + ... + 256 < cap`，总额外内存严格 `< 1.0x` 当前活跃表大小（在 `complex/flurry` 全程序基准下总计 `<= 4 MiB`），换来了零 epoch-reclamation（EBR）开销与零读侧原子写。

#### 3.3.1 并发 `intern_term` 与扩容交错安全追踪

考虑最苛刻的并发边界场景：**线程 T1 与线程 T2 同时尝试驻留完全相同的 `key = Pointer(Nominal(JsonValue))`，此时目标分片表刚好达到 `62.5%` 负载阈值即将触发 `2x` 扩容**。以下状态机交错证明二者既不会产生重复 `TermId`，也不会出现数据竞争或悬空读：

| 时刻 | 线程 T1（写慢路径，抢先获锁） | 线程 T2（并发无锁读 + 慢路径） | 内存可见性与不变量 |
|---:|---|---|---|
| `t0` | 无锁读旧表 `T_old`，遇到 `u32::MAX` 未命中 | 无锁读旧表 `T_old`（`Acquire`），正在探测槽 `s` | `T_old` 处于只读稳定状态 |
| `t1` | 获取 `shard.mutate.lock()`；二次探测旧表仍未命中 | 仍在旧表 `T_old` 探测槽 `s+1` | T1 独占写权；T2 只读 `T_old` 安全 |
| `t2` | 向私有 `PoolLocal[T1]` 写入 `tags`/`data`/`hashes` 得到 `id1` | 遇到 `u32::MAX` 退出无锁读，阻塞等待 `shard.mutate.lock()` | `id1` 尚未发布，对外不可见 |
| `t3` | 分配 2× 新表 `T_new`，重散列全部旧项 + 写入 `(hash_hi, id1)` | 继续等待锁 | `T_old` 原封不动，不被修改或释放 |
| `t4` | 将 `T_old` 压入 `state.retired`，执行 `shard.table.store(T_new, Release)` 并解锁 | 抢占获取 `shard.mutate.lock()` | `Release` 发布 `T_new` 及其内全部 `id1` 数据 |
| `t5` | 返回 `id1` | 重新加载 `table = shard.table.load(Acquire)` 看到 `T_new`，二次探测立即命中 `id1`，解锁返回 `id1` | T1 与 T2 返回完全相同的 `id1`；`PoolLocal[T2]` 零冗余写入 |

如果另一读线程 T3 在 `t0` 加载了 `T_old` 并一直延迟到 `t5` 才完成读探测：因为 `T_old` 被保留在 `retired` 中直至 `SemanticPool::drop`，T3 的读解引用绝无 UAF；它要么在 `T_old` 命中一个早已存在的旧项，要么在 `T_old` 遇到空槽转入慢路径获取锁后在 `T_new` 命中 `id1`。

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

#### S-Expression 规范化显示约束

1. **零非确定性字段**：输出中只允许出现语义结构标签、规范声明索引（`DeclId`，其分配按 `(PackageId, sorted FilePath, item order)` 确定）、符号文本与槽位索引；禁止泄露 `TermId` 原始数值、`lane` 编号、指针地址、或运行期哈希。
2. **完整区分 `core` 与 `env`**：`TypeRefDisplay` 显式区分 `(core ...)` 与 `(env ...)`；当 `env == RuntimeEnvId::EMPTY` 时按统一规则输出空环境或闭合形式，确保日志、golden 测试与 `ValClosure` 的 alpha 归一化 `body_sexpr` 跨平台、跨线程 100% 稳定。

#### 3.4.1 规范 S-Expression 输出格式矩阵

| 语义节点类别 | 规范 S-Expression 格式示例 | 严禁出现的非确定性字段 |
|---|---|---|
| 基础原语 / 位向量 | `(primitive u8)`、`(bitvec 32)` | 内存地址、原始 `TermId` 数字 |
| 名义类型 | `(nominal (head (decl 412)) (arguments (primitive u8)))` | `lane` 编号、分块索引 |
| 通用 NormalForm | `(normal-form type (head (decl 12)) (arguments ...))` | 展开后的体结构、特殊 `Tuple` 名字特判 |
| 函数签名 | `(fn (params ((type (primitive u8)) (collect true))) (result (primitive void)) (c-variadic false))` | 裸位图整数（必须解码为规范布尔属性） |
| 错误结果 / 计算效应 | `(error-result (errors (nominal ...)) (ok (primitive u64)))`、`(computation (effects ((op (decl 77)))) (result ...))` | 哈希顺序（错误行必须按规范序输出，效应行必须保声明序） |
| 洞 / 绑定 / 刚性 / 全局单例 | `(hole (index 0) (sort runtime))`、`(bound (depth 0) (index 1) (sort type))`、`(rigid runtime (decl 91))`、`(runtime-global (id 0))` | 进程内 `RuntimeId` 指针、随机种子 |
| 完整 `TypeRef` | `(type-ref (core ...) (env (slot 0 (local (owner 19) (binding 3)))))` | 省略非空 `env` 或仅打印 `core` |

---

## 4. 全部 62 种 `nir::Term` 变体的完整 SoA 编码表

> **严格遵守 `AGENTS.md` §5 语义禁令**：
> 1. **零特判原则**：`Tuple` 与 `meta.List<Type>` **绝不**拥有专用 `RawTag`、专用参数槽或特殊展开规则！`Tuple<...Es: meta.List<Type>>` 与所有用户定义的 normal-form 类型一样，统一编码为 `RawTag::NormalFormType { head: TupleDeclId, args: [ValNominal { ty: NormalFormType(ListDeclId, [TYPE]), variant: NONE, fields: [...] }] }`，normal-form 头永不展开。
> 2. **禁止调用点 `RuntimeId` 入池**：旧 `Term::Runtime(RuntimeId)` 被拆分为规范全局单例 `RawTag::RuntimeGlobal(GlobalRuntimeId)` 与抽象模板洞 `RawTag::Hole(index, Runtime)`（具体局部绑定移至 `TypeRef.env: RuntimeEnvId`）。
> 3. **安全零拷贝**：`RawTag(u8)` 仅使用 `0..=71`（72 个标签，184 个编码保留），所有 `extra` 字段均为无填充 little-endian `u32`。

### 4.1 完整映射表（覆盖 `compiler/nir/src/types.rs:492-717` 全部 62 变体）

下表将旧 `nir::Term` 的全部 62 种变体逐一映射至 `SemanticPool` 的 72 个 `RawTag(u8)` 编码（其中高频空参或小立即数变体拆分出“零 `extra` 快路径”以压低内存占用与 L1d 缺失）。标签 `29` 与历史标签 `10` 当前保留不用：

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
| 12 | `CodeExpr(Box<CodeExprType>)` | `34` `CodeExpr` | `extra_idx` | `[result: TermId, ctx_len: u32, (name: SymId, ty: TermId)[ctx_len]]` | CMTT `< x: T \|- R >` |
| 13 | `CodePattern(Box<CodePatternType>)` | `35` `CodePattern` | `extra_idx` | `[subject: TermId, ctx_len: u32, (name: SymId, ty: TermId)[ctx_len]]` | CMTT `< T \|- x: U >` |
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
| 60b | `Integer` (任意精度) | `53` `ValIntBig` | `extra_idx` | `[sign_len: u32 (bit31=neg, low31=limb_len), limbs: u32[limb_len]]` | 小端基 2³²，无高位零 limb，零恒正 |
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

#### 4.1.1 FLIM v8 函数签名收集形参、C 省略号与 ABI 尾部编码规范

FLIM v8 在普通函数签名（`RawTag::Function`，标签 `18`）中保存每个形参的收集标志（collector flags）与可选 C 省略号，其二进制与内存 `extra` 尾部布局遵守以下精确规范：

```text
extra 布局（RawTag::Function）:
[ result: TermId ]
[ param_len: u32 ]
[ param_tys: TermId × param_len ]
[ packed_sorts: u32 × ceil(param_len / 16) ]          -- 每参数 2-bit Sort
--- 可选尾部（仅当存在显式 ABI、收集位图或 C 省略号之一时出现） ---
[ abi: SymId ]                                        -- 仅存在收集入口/省略号且无显式 ABI 时为 SymId::EMPTY (0)
[ collector_bits: u32 × ceil(param_len / 32) ]        -- 仅当 flags bit 1 == 1 时存在
[ flags: u32 ]                                        -- 仅当存在位图或 C 省略号时存在：bit 0 = C 省略号, bit 1 = 存在位图
```

具体强制规则如下：

1. **尾部省略与 `SymId::EMPTY` 占位规则**：
   - 没有显式 ABI 且没有收集入口（亦无 C 省略号）时，**完全省略尾部**，零额外空间开销。
   - 仅有显式 ABI 且无收集入口与 C 省略号时，尾部只包含 `abi: SymId` 一个字。
   - 只有收集入口（或 C 省略号）而无显式 ABI 时，`abi` 槽位固定写入 `SymId.empty`（`SymId(0)`）。
   - 镜像挂载/重定位阶段对尾部的符号重定位**仅处理 `abi` 符号**，绝不把位图字或 `flags` 误当作 `DiskSymId` 重定位。
2. **位图与 `flags` 形状校验（构造与挂载完全一致）**：
   - 尾部包含位图或 C 省略号时，最后一个 `u32` 为 `flags`：第 0 位（`flags & 1`）表示是否存在 C 省略号，第 1 位（`flags & 2`）表示是否存在收集位图；**两位互相独立**（可单独为 C 省略号、单独为收集位图、或同时启用）。
   - 当第 1 位置位时，收集位图紧接在 `abi` 之后、`flags` 之前，占 `ceil(param_len / 32)` 个标量 `u32` 字；第 `i` 个形参（`0 <= i < param_len`）对应第 `i / 32` 个字中的第 `i % 32` 位。
   - **严格拒绝非规范位图**：禁止空位图（即 `flags` 声明存在位图但所有位全为 `0`），并禁止索引 `>= param_len` 的高位填充位置 `1`。构造期 `intern_term` 与 `.flimg` 挂载校验必须执行**完全相同的形状检查**；旧版不兼容镜像（FLIM v8 之前）必须拒绝加载并触发重新构建。
3. **Flurry 收集形参与 C 省略号的语义边界**：
   - Flurry 收集形参（如 `...Es: meta.List<Type>`）保留完整的形参域与 `Sort` 槽位（计入 `param_len`、`param_tys` 与 `packed_sorts`），并在位图中置对应位；C 省略号（`...`）不占用固定形参槽位（不计入 `param_len`），仅由 `flags` 第 0 位表达。
   - 类型实例化（`instantiate` / 替换）**保留所有收集位**，不会因替换类型参数而抹去某形参的收集属性。
   - 调用点依据实例化后的形参域动态选择位置收集入口或属性收集入口；函数签名本身**不预先规定属性入口的顺序**。
   - **普通函数 vs NF 头的调用分派差异**：对普通函数，尖括号应用（`<...>`）只绑定声明子句（`where` 子句参数），圆括号调用（`(...)`）再处理位置输入；对 NF 头（`NormalFormFunction`），尖括号应用（`<...>`）直接提供位置形参。
   - **常量绑定 NF 头保留签名**：由常量绑定提供的 NF 头（例如 `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;`）同样完整保留其声明签名，挂载 `.flimg` 时按该声明签名识别收集入口，绝不依赖名称硬编码。

#### 4.1.2 关键标签族的规范化不变量与边界条件

除上述函数签名规则外，其余关键标签族在 `intern_term` 构造期必须严格维护以下规范化不变量，确保结构相等与语义不变量永不漂移：

- **单目类型包装与互斥校验（标签 `3..=9`）**：
  - `Optional(inner)` 保持单层可观测性，`??T` 编码为 `Optional(Optional(T))`，绝不自动扁平化为 `?T`。
  - `ComptimeFunction(inner)` 要求 `inner` 必为 `RawTag::Function`；`UnsafeFunction` 与 `PureFunction` 互斥，绝不允许二者嵌套组合。
- **错误行与效应行严格分离（标签 `19`、`20`、`21`）**：
  - `ErrorResult { errors, result }` 在构造期立即展开嵌套 `ErrorResult`、去除重复错误类型并按规范声明/结构顺序排序；若归一化后错误集为空（`err_len == 0`），直接退化返回 `result`，不构造空错误行节点。
  - `DeferredErrorResult { errors_list, result }` 用于编译期错误行尚未闭合（如依赖类型参数或 `DecideAllocErr` 残余）的情形；其中已确定的已知错误层必须外提至外层 `ErrorResult`。
  - `Computation { effects, result }` **严禁**像错误行一样随意排序或无证据去重，必须保留 handler 嵌套的精确操作层次顺序，因为代数效应处理器的求值顺序与状态语义对层次敏感。
- **投影与关联成员（标签 `27..=32`）**：
  - `FieldType { subject, field }` 在 `subject` 为闭合 `Record` 且 `field` 为 `ValSymbol` 时立即归约为对应字段类型，仅在残余未闭合时保留节点。
  - `AssociatedType`、`AssociatedValue`、`AssociatedTypeCall` 与 `ValMethod` 均只记录“接口 + 成员 + 主题 + 参数”的查询身份，绝不把当前上下文选中的具体 `impl` 块写入规范类型核心，以保持一致性（coherence）与跨单元复用。
- **数值与常量值规范化（标签 `45..=65`）**：
  - 整数值只要落在 `i32::MIN..=i32::MAX` 范围内，**强制**编码为 `ValIntI32`（零 `extra`），绝不允许用单 limb 的 `ValIntBig` 表示小整数；`ValIntBig` 必须使用小端基 2³²、剥离全部高位零 limb、且 `0` 恒为正（实际上 `0` 已落入 `TermId::VAL_INT_0` 预驻留槽）。
  - `ValFloat16`、`ValBFloat16`、`ValFloat32`、`ValFloat64` 按精确 IEEE 754 位模式驻留（区隔 `-0.0` 与 `+0.0` 及不同 NaN payload 的比特保真）；`ValDecimal` 同时保留 `-0.0` 符号位（`b31`）与精确十进制指数符号（`b30`）。
  - `ValBitVec` 在驻留前强制将超出 `width` 的高位填充位清零，避免脏高位破坏哈希与相等判断。
  - `ValListConcat` 在所有片段均已闭合为 `ValNominal` 列表值时立即归一化合并为单一 `ValNominal`。
- **不透明进程内句柄禁落盘（标签 `71`）**：
  - `ValStoreHandle` 仅允许在单次进程内编译期求值/反射边界临时存活；`.flimg` 序列化器在扫描 `TermSection` 时若遇到 `RawTag::ValStoreHandle`，必须显式报错拒绝写盘，防止失效进程内存句柄逃逸至磁盘镜像。

#### 4.1.3 复合项比特级 `extra` 编码与拒绝边界实例

为了消除实现歧义，下面给出三组高频复杂结构的精确 `extra: [u32]` 字序列与非法输入拒绝边界：

**示例 1 — FLIM v8 函数签名尾部编码的四种合法形态与两种非法拒绝形态**：

| 函数签名情形 | `param_len` | `extra` 尾部字序列（紧接 `packed_sorts` 之后） | 合法性判定 |
|---|---:|---|---|
| 普通函数 `fn(u8, bool) -> void`（无 ABI、无收集、无 C 省略号） | `2` | `[]`（完全省略尾部，0 字节额外开销） | 合法 |
| C FFI 变参 `^attrs.abi(.c) fn(*u8, ...) -> i32`（显式 ABI + 仅 C 省略号） | `1` | `[SymId("C"), 0x0000_0001]`（`flags = 0b01`，无位图字） | 合法 |
| `Tuple` 收集器 `pure comptime fn<...Es: meta.List<Type>> -> Type`（无显式 ABI + 仅收集位图） | `1` | `[SymId::EMPTY (0), 0x0000_0001, 0x0000_0002]`（`bit 0` 标示第 0 形参为收集器，`flags = 0b10`） | 合法 |
| 显式 ABI + 收集位图 + C 省略号并存（假设 `param_len = 2`，第 1 形参收集） | `2` | `[SymId("sysv64"), 0x0000_0002, 0x0000_0003]`（`flags = 0b11`） | 合法 |
| 声明 `flags = 0b10` 但位图字为 `[0x0000_0000]`（空位图） | `2` | `[0, 0x0000_0000, 0x0000_0002]` | **构造与挂载双侧拒绝** |
| `param_len = 2` 且 `flags = 0b10`，位图字为 `[0x0000_0004]`（bit 2 越界） | `2` | `[0, 0x0000_0004, 0x0000_0002]` | **构造与挂载双侧拒绝** |

**示例 2 — 错误行扁平规范化 vs 代数效应行保序**：

```flurry
enum IoErr {
    BrokenPipe,
    TimedOut,
}

enum DecodeErr {
    Truncated,
}

effect log(msg: str) -> void;
effect metric(name: str, delta: u64) -> void;

-- 错误行在 SemanticPool 构造期自动扁平化、去重并按规范序排序：
--   ![IoErr, DecodeErr] (!IoErr u64)  ==>  ErrorResult { errors: [DecodeErr, IoErr], result: u64 }
--   ![] u64                           ==>  直接退化为预驻留 U64（不产生空 ErrorResult）
-- 代数效应行严格保留 handler 层次顺序，绝不排序或无证据去重：
--   #log #metric u64  与  #metric #log u64  驻留为两个不同的 Computation TermId！
fn read_and_decode() -> #log #metric ![IoErr, DecodeErr] u64 {
    log("start")#;
    metric("decode_calls", 1)#;
    return 0;
}
```

**示例 3 — 数值边界规范化（`ValIntI32` / `ValIntBig` / `ValDecimal` / `ValBitVec`）**：
- 整数 `42` → 强制 `RawTag::ValIntI32`（`data = 42`，零 `extra`）；整数 `2^32` → `RawTag::ValIntBig`，`extra = [0x0000_0002, 0x0000_0000, 0x0000_0001]`（`sign_len`: 非负 + 2 个小端 limb；绝不允许末尾出现冗余零 limb `[..., 0]`）。
- 十进制 `-0.0` → `RawTag::ValDecimal`，`digits = SymId("0")`，`flags_exp_len` 置 `bit31 = 1`（保负零符号），与 `+0.0` 拥有不同哈希与 `TermId`。
- 5 位位向量 `bv5(0b1_0101)` → `RawTag::ValBitVec`，`extra = [5, 0x0000_0015]`；若输入脏高位 `0xFFFF_FF15`，构造器在哈希计算前强制执行 `& ((1u32 << 5) - 1)` 掩码清零，保证规范唯一。

### 4.2 `Sort` 查询与 O(1) 分类

`pool.sort(id: TermId) -> Sort` 通过对 `RawTag` 的单次跳转表完成（仅 `ComptimeCall` 读取 `extra[1]` 即其结果域 `ty`），全程无需递归遍历：
- `NormalFormType` / `RigidType` / 全部类型构造器 → `Sort::Type`
- `NormalFormValue` / `RigidValue` / `AssociatedValue` / `ClosureContextValue` / `Val*` → `Sort::ComptimeValue`
- `NormalFormRuntime` / `RigidRuntime` / `RuntimeGlobal` / `RuntimeField` → `Sort::Runtime`
- `Hole` / `Bound` / `BoundLarge` → 直接解包内联 2-bit `Sort`

对于 `ComptimeCall`（标签 `33`），其结果域 `ty`（`extra[1]`）在驻留时即已确定，通过 `Sort::of_comptime_domain(ty)` 即可在 O(1) 时间内判定该编译期调用返回的是类型（`ty == TermId::TYPE` → `Sort::Type`）、编译期值（→ `Sort::ComptimeValue`）还是提升后的运行时依赖对象（`Lift(_)` → `Sort::Runtime`）。

#### 4.2.1 全 72 个 `RawTag` 的 `Sort` O(1) 分派总表

| `RawTag` 区间 | 包含变体 | `pool.sort(id)` 行为 | 是否访问 `extra` |
|---|---|---|---|
| `0..=9`、`11..=15`、`18..=23`、`25..=28`、`30`、`32`、`34..=35`、`39`、`44` | 全部基元、单目包装、名义类型、`TraitObj`、`NormalFormType`、`Function`、错误/效应/闭包/元组/记录/投影/`AssociatedType`/`CodeExpr`/`CodePattern`/`RigidType`/`TypeCore` | 常量跳转返回 `Sort::Type` | 否（仅读 1B `tags`） |
| `16`、`24`、`31`、`40`、`45..=71` | `NormalFormValue`、`ClosureContextValue`、`AssociatedValue`、`RigidValue` 及全部 `Val*` | 常量跳转返回 `Sort::ComptimeValue` | 否（仅读 1B `tags`） |
| `17`、`41..=43` | `NormalFormRuntime`、`RigidRuntime`、`RuntimeGlobal`、`RuntimeField` | 常量跳转返回 `Sort::Runtime` | 否（仅读 1B `tags`） |
| `36`、`37` | `Hole`、`Bound` | 直接解包 `data` 高位 2-bit `Sort` | 否（仅读 `tags` + `data`） |
| `38` | `BoundLarge` | 读取 `extra[2]` 解包 `Sort` | 是（极罕见兜底） |
| `33` | `ComptimeCall` | 读取 `extra[1]`（`ty`）并调用 `Sort::of_comptime_domain(ty)` | 是（O(1) 单字读取） |
| `10`、`29`、`72..=255` | 保留未分配标签 | 不可达 / 挂载校验拒绝 | — |

### 4.3 `Tuple` 与 `meta.List<Type>` 无特判校验

在 `SemanticPool` 中：
- `meta.List<Type>` = `NormalFormType { head: DeclId(meta.List), args: [TermId::TYPE] }`；
- 列表值 `[i32, bool]` = `ValNominal { ty: TermId(meta.List<Type>), variant: u32::MAX, fields: [TermId::I32, TermId::BOOL] }`；
- `Tuple<i32, bool>` = `NormalFormType { head: DeclId(builtin.Tuple), args: [TermId([i32, bool])] }`。
- `SemanticPool` **完全不知道** `Tuple` 或 `List` 的名称或角色；任何用户自定义的 `pure comptime fn Foo<...Xs: MyCollector<T>> -> Type` 享有完全等价的存储、驻留、比较与缓存路径。布局角色（`normal_forms::Role`）仅作为声明元数据存放于 `Fcu` 的 `DenseDeclTable` 中，由 `layout` / `ptc` 在需要布局权威时查询。

以下 Flurry 示例对比了内置 `Tuple` 与用户自定义收集器 NF 头在 `SemanticPool` 中的完全对称表示：

```flurry
-- 内置集中绑定层（builtin）提供 Tuple，作为普通 NF 头与通用收集形参：
-- pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;

-- 用户自定义 NF 头享有与 Tuple 完全一致的 SemanticPool 编码与不展开语义：
pure comptime fn TaggedRow<...Fields: meta.List<Type>> -> Type {
    return Tuple<.Es = Fields>;
}

-- 驻留结果对比：
-- 1. Tuple<i32, bool>
--    => NormalFormType { head: DeclId(builtin.Tuple), args: [ValNominal(meta.List<Type>, [I32, BOOL])] }
-- 2. TaggedRow<i32, bool>
--    => NormalFormType { head: DeclId(TaggedRow), args: [ValNominal(meta.List<Type>, [I32, BOOL])] }
-- 两者具有不同 head，NF 头永不展开，因此 TaggedRow<i32, bool> != Tuple<i32, bool>！
-- 已有完整参数列表时优先具名赋值 Tuple<.Es = Fields>，避免多余的展开再收集。
```

---

## 5. 运行时依赖类型两层表示（`TypeRef`）与 `OpenInstanceKey` 规范化

### 5.1 两层分离：`core: TermId` + `env: RuntimeEnvId`

严格兑现 [`../runtime-dependent-types.md`](../runtime-dependent-types.md) 与 `AGENTS.md` §5（**“运行时依赖类型使用可 intern 的带洞结构与引用端 substitution；共享 core 不等于完整类型相等，环境取得另行保持”**）：

```rust
/// 单个运行时替换条目（`PoolLocal.extra` 中紧凑线格式编码为 2 个 `u32` 字；
/// 寄存器解包形态为 `#[repr(C)]` 3 个 `u32` 字 / 12 bytes）。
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

#### 五类 `RuntimeAtom` 的职责边界

| `kind` | 变体 | `payload_a` / `payload_b` | 适用场景与语义边界 |
|---:|---|---|---|
| `0` | `Global` | `GlobalRuntimeId` / `0` | 规范全局单例（如 `std.mem.DefaultAllocator.default` 或模块 `static`）；在大多数场景下直接以 `RawTag::RuntimeGlobal` 嵌入 `core`，仅当作为实参填入带 `Hole` 的复用模板 `core` 时出现在 `env` 中 |
| `1` | `Rigid` | `DeclId` / `0` | 当前泛型定义体的刚性 `quote` 运行时依赖形参（定义侧不可被具体值替换） |
| `2` | `Bound` | `depth` / `param_index` | 函数签名望远镜（telescope）内部被外层 `Function` 绑定的 `quote` 形参 |
| `3` | `Local` | `owner_unit_or_instance` / `local_slot` | 函数体内部局部绑定或局部默认表达式对应的运行时对象身份，绝不允许进入 `TermId` core |
| `4` | `Field` | `base_hole_or_atom_idx` / `field_index` | 对同一 `env` 中前置原子项执行字段地址投影得到的子对象身份，要求严格引用同 `env` 内更小索引以防环 |

#### 核心语义规则与工程收益

- **95%+ 常规类型与默认分配器容器零开销**：
  - `i32`、`*u8`、`JsonErr`、`Vec<u8, .A = DefaultAllocator, .allocator = DefaultAllocator.default>` 均不含局部 `Hole`！
  - 其中 `DefaultAllocator.default` 为规范全局单例 `RawTag::RuntimeGlobal(DEFAULT_ALLOC)`，直接嵌入 `core: TermId`，因此 `TypeRef { core, env: RuntimeEnvId::EMPTY }` 没有任何替换表查找开销。
- **自定义局部运行时依赖（`Sensor<first.ref>`、`Vec<u8, .A = Arena, .allocator = arena.ref>`）**：
  - 共享 `core`：`Nominal(Vec, [U8, NominalNullary(Arena), Hole(0, Runtime)])`——全工程、跨线程、跨所有函数完全共享同一个 4B `TermId`！
  - 引用端 `env`：
    - `first_vec`：`env = env_pool.intern([RuntimeAtom::Local(fn_a, slot_arena1)])` → `RuntimeEnvId(101)`
    - `second_vec`：`env = env_pool.intern([RuntimeAtom::Local(fn_a, slot_arena2)])` → `RuntimeEnvId(102)`
  - **结构相等判定**：
    - `first_vec == second_vec` 即 `(first_vec.core == second_vec.core) && (first_vec.env == second_vec.env)` → **`false`**（即使 `core` 完全相同，也绝不误判为同一类型！）。
    - 同函数内两个引用同一 `arena1` 的 `Vec<u8, .A = Arena, .allocator = arena1.ref>` 具有相同 `core` 与相同 `RuntimeEnvId(101)` → **单条 64-bit 比较 `true`**！
    - `first_vec != other`（结构不等）**绝不直接断言语义永久不等**；需按 [`../runtime-dependent-types.md`](../runtime-dependent-types.md) 交由 PTC / 关联类型规约处理（例如存在显式路径等价约束或关联类型归约后可证相等的情形）。
- **同源重复依赖保真与不越界合并**：
  - `SensorPair<calibration>` 内部含 `first: Sensor<calibration>, second: Sensor<calibration>`：同一外部身份在 `core` 中映射至**同一个 `Hole(0)`**；两个不同对象（`a1`, `a2`）必映射至**不同槽位 `Hole(0)` 与 `Hole(1)`**，严禁为了提高共享率合并不同外部对象。
- **惰性替换组合（`compose_env`）**：
  - 当外层 `TypeRef { core, env: σ }` 跨越 binder 替换 `θ` 时，**永不展开修改 `core`**，只对长度通常为 1–2 的 `σ` 逐项施加无捕获替换得到新 `env' = compose(σ, θ)`，返回 `TypeRef { core, env: env' }`（复杂度为 **O(`|env|`)** 而非 **O(`|core|`)**！）。
  - 唯一需要改写 `core` 的情形是替换结果将一个原本的局部洞替换为 `RuntimeGlobal` 且触发了新的编译期等式折叠（如把泛化的 `quote allocator` 实例化为 `DefaultAllocator.default` 时，需要求值 `DecideAllocErr(allocator)`），此时在冻结边界重新规范化 `core`。
- **环境交付计划（`EnvironmentPlan`）独立保活**：
  - `TypeRef` 仅回答“依赖身份是谁”；操作点是否可合法取得、初始化、生命周期世代及清理责任仍由 `BodyIr` / `FnVerify` 独立记录与验证（见 [`03-body-ir-and-comptime.md`](03-body-ir-and-comptime.md) 与 [`04-downstream-no-package.md`](04-downstream-no-package.md)）。

以下 Flurry 示例展示了两层 `TypeRef` 如何在共享 `core` 的同时精确拦截不同局部 allocator 间的误混用：

```flurry
-- 两个局部 Arena 实例在 SemanticPool 中共享同一个 core:
--   core = Nominal(Vec, [U8, NominalNullary(Arena), Hole(0, Runtime)])
-- 但拥有互不相等的 RuntimeEnvId，因此完整 TypeRef 严格不等：
fn reject_cross_arena_assign(a1: *Arena, a2: *Arena) -> !std.mem.AllocErr void {
    var v1: std.collections.Vec<u8, .A = Arena, .allocator = a1> = std.collections.Vec.new();
    var v2: std.collections.Vec<u8, .A = Arena, .allocator = a2> = std.collections.Vec.new();
    v1.push(1)!;
    v2.push(2)!;

    -- 合法：同源同 env（TypeRef 64-bit 完全一致）
    let same_view: *std.collections.Vec<u8, .A = Arena, .allocator = a1> = v1.ref;
    same_view.push(3)!;

    -- 非法（类型检查必须拒绝）：
    -- 尽管 v1 与 v2 的 TypeRef.core 相同，但 env(a1) != env(a2)，
    -- 绝不允许将属于 a2 的 Vec 赋值给属于 a1 的绑定！
    -- v1 = v2;
}
```

#### 5.1.1 `compose_env` 惰性替换组合算法与同源保真边界

当泛型签名中的带洞类型 `TypeRef { core, env: σ }` 跨越外层 binder 替换 `θ` 时，传统树形 IR 必须递归克隆并遍历整棵 `core` 树（复杂度 `O(|core|)`）；而在 `SemanticPool` 中，`core` 永远原封不动，`compose_env` 仅以 **O(`|σ|`)**（通常 `|σ| <= 2`）遍历替换表 `σ`：

```rust
/// 惰性组合环境：对 σ 中的每条 RuntimeAtom 施加外层替换 θ，绝不遍历/克隆 core。
/// 若结果中出现可折叠的新 RuntimeGlobal（如将 quote allocator 实例化为 DefaultAllocator.default），
/// 通过返回的 `needs_core_recheck` 标志提示调用方在冻结边界重新求值条件错误行。
pub fn compose_env(
    pool: &SemanticPool,
    tid: ThreadId,
    sigma: RuntimeEnvId,
    theta: &RuntimeSubst<'_>,
) -> (RuntimeEnvId, bool) {
    if sigma == RuntimeEnvId::EMPTY {
        return (RuntimeEnvId::EMPTY, false);
    }
    let atoms = pool.env_atoms(sigma);
    let mut out = SmallVec::<[RuntimeAtom; 4]>::with_capacity(atoms.len());
    let mut needs_core_recheck = false;

    for &atom in atoms {
        let mapped = match atom.kind() {
            RuntimeAtomKind::Global => atom,
            RuntimeAtomKind::Bound { depth, index } => {
                match theta.lookup_bound(depth, index) {
                    Some(repl) => {
                        if repl.is_global() {
                            needs_core_recheck = true;
                        }
                        repl
                    }
                    None => atom.shift_bound_after_pop(theta.depth_delta()),
                }
            }
            RuntimeAtomKind::Rigid { decl } => {
                match theta.lookup_rigid(decl) {
                    Some(repl) => {
                        if repl.is_global() {
                            needs_core_recheck = true;
                        }
                        repl
                    }
                    None => atom,
                }
            }
            RuntimeAtomKind::Local { .. } => atom,
            RuntimeAtomKind::Field { base_idx, field_index } => {
                // `base_idx` 必小于当前下标，已在 `out` 中完成映射，保持字段投影链无环
                RuntimeAtom::field(base_idx, field_index)
            }
        };
        out.push(mapped);
    }

    (pool.intern_env(tid, &out), needs_core_recheck)
}
```

**同源重复依赖与异源不可合并边界（`SensorPair<calibration>` 实例）**：
- 考虑结构体 `struct SensorPair where quote cal: lift *Calibration { first: Sensor<cal>, second: Sensor<cal>, }`：
  - 在实例 `SensorPair<c1.ref>` 中，`first` 与 `second` 均引用外部同一对象 `c1`，其类型 `core` 共享同一个 `Hole(0, Runtime)`，`env = [Local(fn_x, c1)]`。
  - 相对地，对于双校准源结构 `struct DualSensor where quote c_a: lift *Calibration, quote c_b: lift *Calibration { a: Sensor<c_a>, b: Sensor<c_b>, }`：
    - 当调用点传入相同对象 `DualSensor<c1.ref, c1.ref>` 时，`core` 中两个槽位对应 `Hole(0)` 与 `Hole(0)`（同源保留）；
    - 当调用点传入不同对象 `DualSensor<c1.ref, c2.ref>` 时，`core` 中两个槽位对应 `Hole(0)` 与 `Hole(1)`，`env = [Local(fn_x, c1), Local(fn_x, c2)]`；**严禁**为了提高 `core` 复用率而把两个不同对象折叠为同一洞号，否则 `a` 与 `b` 会被误判为同类型。
- **`EnvironmentPlan` 交付责任分离**：`TypeRef` 只刻画“依赖对象身份”，并不保证调用时刻该对象仍处于可访问或未移动状态。具体在调用点如何把 `c1.ref` 或 `arena.ref` 交付给被调函数及 `Drop` 钩子、对象是否已初始化或是否跨越生命周期边界，由 `BodyIr` 与 `FnVerify` 维护独立的 `EnvironmentPlan` 校验，确保身份等价与可达性/存活期安全严格解耦。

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

#### 确定性左到右 Alpha 规范化算法

在调用点构造 `OpenInstanceKey` 时，按固定确定性遍历顺序执行一次扫描，同时产出 `(OpenInstanceKey, CallSiteRuntimeEnvId)`：

1. **初始化空映射表**：`seen: SmallVec<[(RuntimeAtom, u16); 4]>` 与 `domains: SmallVec<[TermId; 4]>`。
2. **固定顺序扫描**：严格依次扫描 `decl_inputs`（按形参声明序）→ `ordinary_inputs`（按位置序）→ `signature`；对每个出现的 `TypeRef { core, env }` 展开查看其 `env` 中的 `RuntimeAtom`。
3. **全局单例穿透**：凡 `RuntimeAtom::Global(gid)`（如 `DefaultAllocator.default`），**绝不**抽象为 `Hole`，直接以 `RawTag::RuntimeGlobal(gid)` 保留在键中，确保编译期针对默认分配器的特化分支（如 `is_default_allocator`）被精确命中。
4. **非全局依赖按首次出现编号**：遇到非全局 `atom`（`Local`、`Rigid`、`Bound` 或其 `Field` 投影）时：
   - 若 `atom` 已在 `seen` 中出现过，直接复用既有洞号 `Hole(k, Runtime)`（完整保留调用点别名等价类）；
   - 否则分配下一个洞号 `k = seen.len()`，记录 `(atom, k)`，同时将其依赖域规范化后压入 `domains[k]`；
   - 若为 `RuntimeField { base, field_index }`，先递归规范化 `base` 再构造 `RuntimeField(canonical_base, field_index)`，确保同一父对象不同字段的共享基址关系在键内完整保留。
5. **收尾产键与调用点环境**：将规范化后的切片与签名驻留得到 `OpenInstanceKey`；将 `seen` 按洞号 `0..k` 提取原始 `atom` 列表驻留为本调用点专属的 `CallSiteRuntimeEnvId`，写入调用点的 `BodyIr` `Call` 指令中。

**端到端工作流验证（`DefaultAllocator` vs 自定义 `ArenaAllocator`）**：

1. **场景 A — 默认分配器 `Vec<u8, .A = DefaultAllocator, .allocator = DefaultAllocator.default>.push()`**：
   - `DefaultAllocator.default` 是 `RawTag::RuntimeGlobal(DEFAULT_ALLOC)`，**不**抽象为 `Hole`！
   - 因此 `std.mem.is_default_allocator(allocator)` / `DecideAllocErr(allocator)` 中 `Id<RuntimeGlobal(DEFAULT_ALLOC)> == Id<RuntimeGlobal(DEFAULT_ALLOC)>` 在编译期精确求值为 `true`，返回错误行 `[]`（零 `AllocErr`，OOM 走 `builtin.control.runtime_abort()`）。
   - 全工程数百处调用均生成完全相同的 `OpenInstanceKey` → **100% 命中同一份特化实例**！
2. **场景 B — 自定义分配器 `Vec<u8, .A = Arena, .allocator = arena.ref>.push()` 在 50 个不同函数中调用**：
   - 函数 `foo()` 中 `let a1 = Arena.new()` → 规范化映射 `{ a1 ↦ Hole(0) }`，`hole_domains = [Lift(*Arena)]`；
   - 函数 `bar()` 中 `let a2 = Arena.new()` → 规范化映射 `{ a2 ↦ Hole(0) }`，`hole_domains = [Lift(*Arena)]`；
   - 两者产生**逐位一致的 `OpenInstanceKey`**！`foo()` 首次 elaborate 产出一份带 1 个隐式环境形参 `Hole(0): lift *Arena` 的共享 `BodyIr` 与 `FnVerificationSummary`；`bar()` 及后续 48 个调用点直接 **100% 命中缓存**！
   - 同时，因为 `Hole(0)` 属于非全局局部运行时依赖，`Id<Hole(0)> == Id<DefaultAllocator.default>` 不可被误证为 `true`（严格按契约求值为 `false`），`DecideAllocErr` 保留 `[AllocErr]`，语义零偏差！
   - 在各调用点 `BodyIr` 的 `Call` 指令中，除指向共享 `OpenInstanceId` 外，同时记录本调用点的 `RuntimeEnvId`（`foo` 传 `[a1.ref]`，`bar` 传 `[a2.ref]`），确保两处运行期传递各自真实的 `Arena` 指针！
3. **场景 C — 双容器别名区分 `transfer(src: *Vec<u8, .A = Arena, .allocator = a1>, dst: *Vec<u8, .A = Arena, .allocator = a2>)`**：
   - 若调用点 `a1 == a2`（同一 arena）：规范化为 `(Hole(0), Hole(0))`，`hole_domains = [Lift(*Arena)]`；
   - 若调用点 `a1 != a2`（不同 arena）：规范化为 `(Hole(0), Hole(1))`，`hole_domains = [Lift(*Arena), Lift(*Arena)]`；
   - 别名关系被完整编码在键内，绝不破坏依赖等式证明或内存效应别名检查！

| 调用场景 | 规范化 `decl_inputs` 中的 allocator | `hole_domains` | `DecideAllocErr` 结果 | 缓存复用行为 |
|---|---|---|---|---|
| 默认分配器 `Vec.push` | `RuntimeGlobal(DEFAULT_ALLOC)` | `[]` | `[]`（零 `AllocErr`） | 全工程 100% 共享 1 份特化 |
| 50 个函数各自用局部 `Arena` 调 `Vec.push` | `Hole(0, Runtime)` | `[Lift(*Arena)]` | `[AllocErr]` | 50 处调用 100% 共享 1 份特化，调用点各自传 `env` |
| `transfer` 同源调用 `(a1, a1)` | `(Hole(0), Hole(0))` | `[Lift(*Arena)]` | `[AllocErr]` | 同源别名类共享，函数体内可证 `Id<a1> == Id<a2>` |
| `transfer` 异源调用 `(a1, a2)` | `(Hole(0), Hole(1))` | `[Lift(*Arena), Lift(*Arena)]` | `[AllocErr]` | 异源别名类独立建键，不误证两者相同 |

**量化效果**：实测 `complex/flurry` 中 `Vec` / `String` / `JsonDoc` / `JsonWriter` 的开函数实例化键重复率极高，引入规范 `OpenInstanceKey` 后缓存命中率由 **~2% 跃升至 >90%**，开函数 elaboration 次数下降 **10x–20x**。

#### 5.2.1 三类 `OpenInstanceKey` 场景的完整 Flurry 对照示例

以下 Flurry 代码完整演示了上述场景 A、B、C 在源码层面的写法，以及编译器在各调用点构造的 `(OpenInstanceKey, CallSiteRuntimeEnvId)`：

```flurry
-- 内部辅助：统一以 !std.mem.AllocErr void 执行逐字节写入，再由外层 deliver_alloc<alloc2> 交付
fn transfer_inner(
    src: *std.collections.Vec<u8, .A = A1, .allocator = alloc1>,
    dst: *std.collections.Vec<u8, .A = A2, .allocator = alloc2>,
) -> !std.mem.AllocErr void
where
    A1: Type,
    requires A1 :- std.mem.Allocator,
    quote alloc1: lift *A1,
    A2: Type,
    requires A2 :- std.mem.Allocator,
    quote alloc2: lift *A2,
{
    var i: usize = 0;
    while i < src.len() {
        let byte: u8 = src.get(i);
        dst.try_push(byte)!;
        i = i + 1;
    }
}

-- 公共泛型函数：将 src 中的字节转移到 dst，允许两者使用不同 allocator
fn transfer(
    src: *std.collections.Vec<u8, .A = A1, .allocator = alloc1>,
    dst: *std.collections.Vec<u8, .A = A2, .allocator = alloc2>,
) -> !std.mem.DecideAllocErr(alloc2) void
where
    .A1: Type = std.mem.DefaultAllocator,
    requires A1 :- std.mem.Allocator,
    quote .alloc1: lift *A1 = std.mem.DefaultAllocator.default,
    .A2: Type = std.mem.DefaultAllocator,
    requires A2 :- std.mem.Allocator,
    quote .alloc2: lift *A2 = std.mem.DefaultAllocator.default,
{
    return std.mem.deliver_alloc<alloc2>(transfer_inner(src, dst));
}

-- 场景 A：默认分配器（RuntimeGlobal 原样保留，DecideAllocErr 折叠为 []，全工程共享 1 份特化）
fn scenario_a_default() -> void {
    var v: std.collections.Vec<u8> = std.collections.Vec.new();
    -- OpenInstanceKey.decl_inputs 含 RuntimeGlobal(DEFAULT_ALLOC)
    -- CallSiteRuntimeEnvId = EMPTY (0)
    -- 返回类型 ![] void 即 void，无需处理 AllocErr
    v.push(0x41);
}

-- 场景 B：自定义局部 Arena（50 个不同函数各自传入局部 arena.ref，全部命中同一 OpenInstanceId）
fn scenario_b_arena_one(arena1: *Arena) -> !std.mem.AllocErr void {
    var v: std.collections.Vec<u8, .A = Arena, .allocator = arena1> = std.collections.Vec.new();
    -- OpenInstanceKey.decl_inputs = [U8, Arena, Hole(0, Runtime)]
    -- hole_domains = [Lift(*Arena)]
    -- CallSiteRuntimeEnvId = [Local(scenario_b_arena_one, slot_arena1)]
    v.push(0x42)!;
}

fn scenario_b_arena_two(arena2: *Arena) -> !std.mem.AllocErr void {
    var v: std.collections.Vec<u8, .A = Arena, .allocator = arena2> = std.collections.Vec.new();
    -- 生成与 scenario_b_arena_one 逐位相同的 OpenInstanceKey！直接缓存命中！
    -- 仅调用点 Call 指令附带本函数专属 CallSiteRuntimeEnvId = [Local(scenario_b_arena_two, slot_arena2)]
    v.push(0x43)!;
}

-- 场景 C：双容器别名精确区分（同源 vs 异源分配器生成不同 OpenInstanceKey）
fn scenario_c_aliasing(a1: *Arena, a2: *Arena) -> !std.mem.AllocErr void {
    var v1: std.collections.Vec<u8, .A = Arena, .allocator = a1> = std.collections.Vec.new();
    var v2: std.collections.Vec<u8, .A = Arena, .allocator = a1> = std.collections.Vec.new();
    var v3: std.collections.Vec<u8, .A = Arena, .allocator = a2> = std.collections.Vec.new();

    -- 调用 1（同源 a1 == a1）：规范化为 (Hole(0), Hole(0))，hole_domains = [Lift(*Arena)]
    transfer(v1.ref, v2.ref)!;

    -- 调用 2（异源 a1 != a2）：规范化为 (Hole(0), Hole(1))，hole_domains = [Lift(*Arena), Lift(*Arena)]
    transfer(v1.ref, v3.ref)!;
}
```

上述规则的关键工程意义在于：**不牺牲任何运行时依赖类型的语义精度，却让泛型容器与开函数的编译成本退化到与普通单态泛型相同的量级**。

---

## 6. 临时推导与持久池边界（`InferenceArena` → `SemanticPool`）

严格隔离**分析单元内临时状态**与**进程级不可变驻留池**，确保活动推导元变量（`MetaId`）、未决 waiter 与候选试探事务**绝对不可能**泄漏到 `SemanticPool`（遵循 [`../staging-and-freezing.md`](../staging-and-freezing.md) 中“冻结稳定残余和契约，不冻结活动推断变量、等待者或候选事务”的铁律）：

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

### 6.1 `InferenceArena` 生命周期与四步冻结协议

每个 `UnitElab<'pt>` 在开始分析单个 `AnalUnit` 时从所属 `PerThread<'fcu>` 借用一块可复用 `BumpArena`，创建全新的 `InferenceArena<'bump>`。其完整生命周期包含四个明确阶段：

1. **零争用局部变量分配**：`infer.fresh_meta(sort, flags)` 仅向 `self.vars` 尾部追加一个 8 字节 `MetaSlot`，返回从 `0` 开始连续递增的 `MetaId`；不再触碰任何全局 `AtomicU64`，消除多核缓存行乒乓并保证单线程与多线程下 `MetaId` 编号 100% 一致。
2. **零分配候选试探（`checkpoint` / `rollback` / `commit`）**：
   - **建立检查点**：`let cp = infer.checkpoint();` 仅记录二元组 `(undo_log.len(), vars.len(), terms.len())`，**0 字节堆分配**。
   - **路径写入**：每次 `assign(meta, term_id)` 仅将 `(meta, prev_assigned)`（8 字节）压入 `undo_log` 并原地覆盖 `vars[meta].assigned = term_id.0`；绝不触发旧版 `Arc::make_mut(&mut BTreeMap)` 的整表拷贝。
   - **失败回滚**：`infer.rollback(cp)` 从 `undo_log` 尾部逆序弹出至 `cp.undo_len`，逐条恢复 `vars[meta].assigned = prev_assigned`，再将 `vars` 与 `terms` 截断回 `cp.vars_len` / `cp.terms_len`（严格 **O(本分支写入数)**）。嵌套试探天然按栈序严格可组合。
   - **提交成功**：外层试探确认唯一合法候选后直接丢弃 `cp`（**0 周期**）；若处于最外层非试探上下文，`undo_log` 可在确认提交后清空。
3. **一次性冻结屏障（`freeze`）**：
   - 仅当调用、表达式或声明签名的全部类型与约束义务解除后，调用 `infer.freeze(pool, tid, root) -> Result<TypeRef, InferenceError>`。
   - **迭代后序展开**：使用显式工作栈（防深层嵌套栈溢出）后序遍历 `InferTerm`：
     - `InferTerm::Frozen(ty_ref)`：若无外层替换，直接 O(1) 返回，零重新驻留；
     - `InferTerm::Meta(id)`：沿着 `vars[id].assigned` 路径压缩追随；若遇到 `u32::MAX`（未赋值）或自环（occurs-check 失败），**立即中止并返回 `Err(InferenceError::Unresolved(id))` / `Err(InferenceError::OccursCycle(id))`**，全程未向 `SemanticPool` 写入任何脏节点；
     - `InferTerm::Instantiate { template, env, args }`：先冻结所有 `args`，再对 `template` 执行无捕获 `Bound` 替换，并按 §5.1 的 `compose_env` 组合替换环境。
   - **局部运行时依赖抽象与驻留**：收集结果中的非全局运行时依赖并抽象为 `Hole(0..k, Runtime)` + `RuntimeEnvId`，调用 `pool.intern_term` 得到不可变 `TermId`，封装返回 `TypeRef { core, env }`。
4. **O(1) 单元释放**：当前 `AnalUnit` 完成并产出冻结签名 / `BodyIr` / `FnVerificationSummary` 后，直接调用 `bump.reset()` 归零游标并清空复用向量（保留底盘容量供下一单元复用），**零堆碎片、零 `drop_glue` 遍历**。

#### 关键架构收益汇总

| 架构属性 | 旧 `InferenceContext` | 新 `InferenceArena<'bump>` |
|---|---|---|
| `MetaId` 分配 | 全局 `AtomicU64`（多核争用 + 编号依赖调度顺序） | 单元局部 `vars.len()`（无原子、确定性编号） |
| 候选试探 `trial()` | `Arc<BTreeMap>` CoW 整表克隆，O(N) 内存与周期 | `checkpoint()` 0 字节，`rollback()` O(本分支写入数) |
| 稳定项引用 | `InferenceTerm::Stable(Term)` 反复克隆完整 `Term` 树 | `InferTerm::Frozen(TypeRef)` 8B 零克隆直引 |
| 防止未解变量泄漏 | 运行时断言检查 | **类型层静态隔离**：`SemanticPool` 无 `RawTag::Meta` 变体 |
| 单元结束清理 | 逐节点 `Drop` `BTreeMap` 与 `Term` | `bump.reset()` O(1) 归零复用 |

#### 6.1.1 候选试探回滚与迭代后序 `freeze` 参考流程

在 trait 实现解析与接收者适配过程中，编译器常常需要连续试探 3–8 个候选 `impl` 块。使用 `InferenceArena` 的零分配回滚机制，整个搜索过程完全在当前线程私有 `BumpArena` 内完成：

```rust
pub struct InferCheckpoint {
    undo_len: usize,
    vars_len: usize,
    terms_len: usize,
}

impl<'bump> InferenceArena<'bump> {
    #[inline]
    pub fn checkpoint(&self) -> InferCheckpoint {
        InferCheckpoint {
            undo_len: self.undo_log.len(),
            vars_len: self.vars.len(),
            terms_len: self.terms.len(),
        }
    }

    #[inline]
    pub fn assign(&mut self, meta: MetaId, val: InferTermId) {
        let slot = &mut self.vars[meta.0 as usize];
        let prev = slot.assigned;
        self.undo_log.push((meta, prev));
        slot.assigned = val.0;
    }

    /// O(本分支写入数) 精确回滚，零堆释放、零克隆。
    pub fn rollback(&mut self, cp: InferCheckpoint) {
        while self.undo_log.len() > cp.undo_len {
            let (meta, prev) = self.undo_log.pop().unwrap();
            if (meta.0 as usize) < cp.vars_len {
                self.vars[meta.0 as usize].assigned = prev;
            }
        }
        self.vars.truncate(cp.vars_len);
        self.terms.truncate(cp.terms_len);
    }
}
```

当全部义务求解完毕进入冻结屏障时，`freeze(pool, tid, root)` 采用**迭代后序遍历 + 访问状态染色**（`Unvisited / Visiting / Frozen(TypeRef)`），彻底规避深层泛型嵌套引发的宿主机栈溢出，并严格执行两条原子失败守卫：

1. **未解变量守卫（`InferenceError::Unresolved(MetaId)`）**：沿 `vars[meta].assigned` 追随到达 `u32::MAX` 时立即中止；由于 `SemanticPool` 只有在子项全部成功冻结后才按需驻留父节点，且失败时不会向任何全局 `Fcu` 签名槽发布句柄，全局池与跨线程状态保持 100% 干净。
2. **自环（Occurs-Check）守卫（`InferenceError::OccursCycle(MetaId)`）**：若在 `Visiting` 栈中再次遇到同一个 `MetaId`（例如非法无限推导方程 `T == Vec<T>`），立即中止返回 `OccursCycle` 诊断，防止无限递归或内存耗尽。
3. **快速穿透路径**：对于大多数无需推导的子树（节点为 `InferTerm::Frozen(ty_ref)` 且外层无新替换帧），`freeze` 在 O(1) 内直接透传 `ty_ref`，不触碰 `SemanticPool` 分片哈希表，也不产生任何冗余拷贝。

### 6.2 `type_resolution`（`Implementation`、`InherentIndex`、`Capabilities`）迁移要点

与 `InferenceArena` 配套，类型解析层（`fcu_tyres`）彻底断绝与 `nir::Term` 及 `&nir::Package` 的一切耦合：

- **键与头句柄化**：`implementation::Head` 与 `implementation::Key` 中的 `DeclarationId` / `Term` / `Vec<String>` 全部切换为 `DeclId` / `TermId` / `ExtraSlice(SymId)`，实现头匹配从树递归变为扁平 `RawTag` + 整数比较。
- **静态只读实现索引（`FrozenImplIndex`）**：由 `Fcu` 持有（详见 [`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md)），按 `(TraitDeclId, TypeHeadDiscriminant)` 构建只读静态 SwissTable，并与 `.flimg` 落盘格式同构；查询候选实现时无需锁、无需克隆 `Vec<Implementation>`。
- **消除 `required_trait_world` 与 `sync_nominal_layouts` 热点**：`capabilities::World` 不再接受 `&[Implementation]` / `&[Trait]` / `Option<&nir::Package>`，改为借用 `&Fcu` + `&SemanticPool` 只读视图，彻底消除旧 `required_trait_world` 每次调用克隆 **`1.24M` 次 `Vec<Term>`** 的热点，以及 `sync_nominal_layouts` 每次做 `Term::eq` 与 `memcmp` 造成的 **11.7% LLC 未命中**。

---

## 7. `ptc`、`layout` 与 `type_id` 直接运行于 `SemanticPool` + `Fcu` 只读 Trait

彻底移除 `PackageLayoutWorld(&nir::Package)`、`PackageTypeIdWorld(&nir::Package)` 与 `DeclarationTheory::from_package_metered(&nir::Package)`，改由极窄的只读 Trait 桥接 `SemanticPool` 与 `Fcu`。这种抽象同时达成两个目标：① 三个求解器成为纯语义引擎，不感知 `Fcu` 并发调度细节，可直接用轻量测试桩做全量单元测试；② 在真实编译中由 `&mut PerThread<'fcu>` 实现这些 Trait，使每一次声明查询自动触发单飞 `ensure_*` 并向 `DepGraph` 记录精确增量依赖，做到“零漏记依赖、零整包扫描”。

### 7.1 `ptc`（类型命题求解器）直接消费 `TermId`

依据 `AGENTS.md` §5，PTC（Propositional Type Constraints）只处理类型命题，不承担程序状态、内存与资源规格验证（后者由程序验证层 `fcu_verify` 负责）。PTC 面向 `SemanticPool` 与 `Fcu` 的唯一外部接口如下：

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

#### PTC 内部表示与求解器改造要点

- **全量 `Atom` / `Formula` / `TypePredicate` 句柄化**（彻底消除 `Term` / `String` / `Arc<str>` 堆分配）：
  - `Equality(pub TermId, pub TermId)`（8B `Copy`）
  - `IntegerTerm { variable: OptDeclId, offset: i128 }`
  - `SlotSelector`: `Field(SymId) | Index(u32) | Variant(SymId)`（8B `Copy`，无 `Arc<str>`）
  - `MatchPattern`: `Wild | Exact(TermId) | Head(DeclId) | Tuple(ExtraSlice) | Or(ExtraSlice)`
  - `RowLabel`: `Error(TermId) | Effect { decl: DeclId, args: ExtraSlice }`
- **E-Graph `ptc::Terms` 零克隆**：
  - 旧 `HashMap<Term, usize>`（深拷贝 + 递归哈希）替换为 `FxHashMap<TermId, u32>`（4B 整数键 O(1) 哈希）+ `nodes: Vec<TermId>`；
  - `Context` 变为轻量不可变句柄栈（`scope`、`assumptions` 驻留于 `UnitElab` 局部 `LocalPtcStack` 并复用 `Classes` 缓冲），消除旧 `Context::clone` / `Drop` 导致的 **8.1% L1i 指令缓存未命中**！
- **证明与反例契约（`Proof` / `Witness`）**：
  - 每次证明或反例生成仅记录本次查询实际触及的 `(DeclId, DeclFingerprint)` 列表（或 `Fcu` 版本戳），不再复制全包 `ConstructorContracts` 的 7 张 `BTreeMap`/`BTreeSet`；
  - 独立重放（replay）契约完整保留：给定相同的 `SemanticPool` 与声明指纹集合，证明检查器可在不运行完整搜索的情况下 O(步数) 重放并独立验证任意证明对象。
- **与 `Tuple` / `NormalForm` 通用原则一致**：PTC 仅通过 `PtcWorld::normal_form_role(decl)` 获取声明的角色元数据（例如是否为积类型布局），绝不硬编码名称或绕过 `NormalForm` 头部不可展开规则。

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

#### 布局缓存与运行时依赖解耦规则

- **本体布局与运行环境解耦（[`../runtime-dependent-types.md`](../runtime-dependent-types.md)）**：
  - `compute_layout_and_niche(world, core: TermId, fuel)` 仅消费 `TypeRef.core`（除非某个字段显式依赖值相关大小）；
  - 原因在于 Flurry 的运行时依赖参数（如 `quote .allocator`）不增加容器本体存储字段——默认分配器与自定义分配器的 `Vec<u8, A, alloc>` 均只依赖 `core` 即可完整确定大小、对齐、字段偏移与 niche 位置（例如 `?TermId` 的 `0xFFFF_FFFF` niche、`?*T` 的空指针 niche）。
  - `Fcu` 维护并发缓存 `layout_cache: ShardedMap<(TermId, TargetId), LayoutWithNiche>`：所有 `Vec<u8, Arena, a1.ref>` 与 `Vec<u8, Arena, a2.ref>` 共享同一个 `TermId` 键，**O(1) 单次计算、全程序复用**！
- **彻底消除 O(N) 整包扫描**：
  - 旧 `PackageLayoutWorld` 的 6 处 `O(N)` 线性扫描（`structs.iter().find`、`normal_forms.iter().any`、`implementations.iter()` 等）全部降为 `Fcu.decls[decl_id]` 密集数组索引与 `FrozenImplIndex` 的 **O(1)** 查表。
- **燃料（`fuel`）与递归类型护栏**：`nominal_layout` / `nominal_implements_drop` / `nominal_field_index` 继续携带 `&mut usize` 燃料计数器，在遇到非法无限尺寸递归结构体时确定性返回 `Err(LayoutError)`，绝不陷入死循环或栈溢出。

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

#### `type_id` 的运行时依赖边界与稳定性契约

- **非全局运行时依赖严格拒绝**：`compute_type_id(world, ty_ref: TypeRef, fuel)` 的第一条检查是判断 `ty_ref.env == RuntimeEnvId::EMPTY`；若存在任意非全局 `RuntimeAtom::Local` / `Rigid` / `Bound`（或其 `Field` 投影），**立即返回 `Err(TypeIdError::NonGlobalRuntimeOrigin)`**，保持现有 ABI 语义契约不变。这是因为局部栈帧对象或函数局部 allocator 不存在跨编译单元、跨二进制边界可复现的稳定身份。
- **全局单例稳定指纹**：`RawTag::RuntimeGlobal(origin)` 直接通过 `global_runtime_origin_digest(origin)`（基于规范声明路径与包元数据生成的 32 字节摘要）混入 Merkle SHA-256 流，使 `Vec<u8, DefaultAllocator, DefaultAllocator.default>` 具备跨编译单元、跨进程稳定的 128-bit `type_id`。
- **结果记忆化**：通过前置空环境检查后，摘要仅由 `(ty_ref.core, target_id)` 唯一确定，因此计算结果缓存在 `Fcu.type_id_cache: ShardedMap<(TermId, TargetId), NonZeroU128>`，避免对同一复合类型重复运行 SHA-256 与递归图遍历。

| 查询类型示例 | `ty_ref.env` | `compute_type_id` 结果 | 原因 |
|---|---|---|---|
| `u64` / `?usize` / `Tuple<i32, bool>` | `EMPTY` | `Ok(NonZeroU128)` | 闭合类型，仅由 `core` 与目标布局确定 |
| `Vec<u8, DefaultAllocator, DefaultAllocator.default>` | `EMPTY` | `Ok(NonZeroU128)` | `DefaultAllocator.default` 为规范 `RuntimeGlobal`，混入 `global_runtime_origin_digest` |
| `Vec<u8, Arena, local_arena.ref>` | 非空（含 `Local`） | `Err(NonGlobalRuntimeOrigin)` | 局部运行时身份不具备跨 ABI 边界稳定性 |
| 泛型体内 `Vec<u8, A, quote_alloc>` | 非空（含 `Rigid`） | `Err(NonGlobalRuntimeOrigin)` | 未实例化刚性依赖参数无法确定具体 ABI 身份 |

### 7.4 三大只读 World Trait 与 `DepGraph` 联动契约

在实际编译过程中，`PtcWorld`、`LayoutWorld` 与 `TypeIdWorld` 均由 `&mut PerThread<'fcu>` 直接实现（详见 [`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md)）。每一次通过这三个 Trait 发起的声明查询，都会自动完成“单飞按需计算 + 细粒度依赖边记录”闭环：

| Trait 方法族 | 自动触发的单飞 `AnalUnit` | 自动写入 `DepGraph` 的依赖边 | 增量早期截断收益 |
|---|---|---|---|
| `PtcWorld::nominal_kind` / `struct_fields` / `enum_variants` / `predicate_rule` | `NominalHeader(decl)` / `DeclSig(decl)` | `(current_unit -> DeclFingerprint(decl))` | 仅修改其他函数体或不改结构体字段签名时，PTC 证明与依赖方 100% 复用 |
| `LayoutWorld::nominal_layout` / `field_alignment` / `nominal_implements_drop` | `NominalLayout(decl)` / `ImplIndex` | `(current_unit -> LayoutFingerprint(core, target))` | 修改容器方法体不触动结构体字段布局时，所有布局消费者直接命中缓存 |
| `TypeIdWorld::stable_since_attr` / `global_runtime_origin_digest` / `concrete_*_info` | `DeclAttrs(decl)` / `NominalLayout(decl)` | `(current_unit -> TypeIdDigest(core, target))` | 仅当影响 Merkle ABI 摘要的声明路径、布局或 `stable_since` 变化时才触发失效 |

下面通过一段 Flurry 伪示例对比 `layout` 与 `type_id` 在运行时依赖类型上的精确语义分界：

```flurry
-- 1. Layout 共享：两个不同局部 Arena 的 Vec 共享同一个 TypeRef.core，
--    因此 LayoutWorld 按 (core, target) 仅计算一次布局并全程序缓存复用。
fn layout_shared_across_arenas(a1: *Arena, a2: *Arena) -> void {
    let s1: usize = Type.size_of(std.collections.Vec<u8, .A = Arena, .allocator = a1>);
    let s2: usize = Type.size_of(std.collections.Vec<u8, .A = Arena, .allocator = a2>);
    -- s1 == s2，且两次查询共享同一条 layout_cache[(core, target)] 记录
}

-- 2. type_id 边界：
--    - 合法：DefaultAllocator.default 是规范 RuntimeGlobal，ty_ref.env == EMPTY，
--      global_runtime_origin_digest 混入 Merkle 流，产出跨编译单元稳定的 128-bit type_id。
--    - 拒绝：local_arena 是局部运行时身份（ty_ref.env 含 Local 运行时原子），
--      compute_type_id 立即返回 NonGlobalRuntimeOrigin 错误。
fn type_id_boundary(local_arena: *Arena) -> void {
    let default_id: u128 = meta.type_id(
        std.collections.Vec<u8, .A = std.mem.DefaultAllocator, .allocator = std.mem.DefaultAllocator.default>
    );
    -- 非法（编译期必须拒绝，返回 NonGlobalRuntimeOrigin 诊断）：
    -- let bad_id: u128 = meta.type_id(std.collections.Vec<u8, .A = Arena, .allocator = local_arena>);
}
```

---

## 8. 精确内存与 CPU 预算分析（`complex/flurry` 基准）

### 8.1 单个 `Term` 占用对比（x86-64 Linux）

在 `SemanticPool` 中，每条普通驻留项的摊销元数据成本由三部分构成：
- `TermChunk` SoA 三列：`1 B (tags) + 4 B (data) + 8 B (hashes) = 13 B`；
- `ShardEntry`（`4 B hash_hi + 4 B value = 8 B`，按平均 ~50%–62.5% 负载因子摊销约 `16 B`）；
- 可选 `ExtraChunk` 负载：每 `u32` 字 `4 B`（零 `extra` 变体为 `0 B`）。

与旧 `nir::Term`（每次引用独立持有 48–56 B 栈/枚举槽 + 堆 `Box`/`Vec` + 16 B malloc 头）对比如下：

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

#### 规模伸缩特征

- **瞬态推导内存与程序规模解耦**：并发 `UnitElab` 临时区仅与**并发工作线程数**成正比（`O(threads)`），与源码行数或包数量无关；因为每个 `AnalUnit` 结束立即执行 `bump.reset()`，即使工程规模扩大 10 倍，瞬态推导峰值仍被封顶在 `~24 MB`。
- **持久化池内存亚线性增长**：由于结构共享与 `.flimg` 按页调入，上游 6 个内置包在脏叶增量编译中仅将实际被引用的极少数页调入 RSS，避免全量驻留。

### 8.3 CPU 收益量化（对照 2026-12-05 历史 elaboration 性能基线实测热点）

1. **消除 `Term::clone` / `drop_glue::<Term>` / `malloc` 分配税（~20% 总周期）**：`TermId`（4B）与 `TypeRef`（8B）全为 `Copy`，`UnitElab` 结束即 `BumpArena::reset()`，零逐节点 `Drop`、零全局 glibc arena 锁争用（`sys` 缺页税从 `516 ms` 降至 `< 30 ms`）。
2. **消除 `Term::eq` / `memcmp`（~10.4% 冷路径 LLC 未命中）**：`TermId == TermId` 与 `TypeRef == TypeRef` 退化为单条 32-bit / 64-bit 寄存器比较，完全免递归遍历。
3. **消除 `ptc::Context` 克隆与 `Drop` 抖动（~8.1% L1i 未命中）**：`ptc::Terms` 改为 `FxHashMap<TermId, u32>`，无 `Term` 拷贝。
4. **消除开函数 98% 缓存未命中**：规范 `OpenInstanceKey` 将 `Vec` / `String` / `JsonDoc` 的开函数缓存命中率从 **~2% 提升至 >90%**，配合单飞并行查询引擎（[`02-fcu-and-concurrency.md`](02-fcu-and-concurrency.md)）直接砍掉 `complex/flurry` 最重的重复 elaboration 时间。
5. **消除上游热解码税**：`.flimg` 零拷贝 `mmap` 挂载 + 按需静态 SwissTable 探测，使单叶文件修改（dirty-leaf）完全跳过上游 `Term` 重建，支撑 `<= 150 ms` 增量目标。

### 8.4 `SemanticPool` 专项验收指标与回归门禁

在 Wave 2（独立单测）与 Wave 6（`complex/flurry` 全链路 `--release` 验收）阶段，`semantic_pool` 必须通过以下量化门禁，防止后续演进重新引入隐藏拷贝或线性扫描退化：

| 门禁项 | 验收方法 | 硬性红线 |
|---|---|---|
| **句柄 ABI 与零开销 Niche** | 编译期 `const assert!` | `TermId/OptTermId/SymId/DeclId == 4 B`，`TypeRef/ExtraSlice == 8 B`，`RawTag == 1 B` |
| **多线程并发驻留一致性** | 16 线程高频同时 `intern_term` 含扩容压力测试 + Miri 检查 | 零重复 `TermId`、零数据竞争、零 UAF、`threads=1` 与 `threads=16` S-expr 逐字节一致 |
| **FLIM v8 位图双侧校验** | 合法 4 形态 + 空位图/越界位负向单测（构造 + 挂载双路径） | 合法 100% 往返一致，非法 100% 拒绝且错误码一致 |
| **`.flimg` 零拷贝与 `ValStoreHandle` 拦截** | `mmap` 挂载多包 DAG 测试 + `ValStoreHandle` 写盘负向测试 | 锚定段 `[structural_end..total)` 零字节拷贝，`ValStoreHandle` 写盘必报错 |
| **`OpenInstanceKey` 命中率与池 RSS** | `complex/flurry` `--release` 冷编译统计 | `OpenInstance` 命中率 `> 90%`，`SemanticPool` + 推导层总峰值 RSS `<= 50 MB` |

---

## 9. 跨文档接口对齐清单（供 `02` / `03` / `04` 直接引用）

为保证四份 FCU 架构规格零偏差对齐，本规范对外冻结以下公共类型与不变量。所有实现 crate 必须在构建期通过 `const _: () = assert!(size_of::<T>() == ... && align_of::<T>() == ...);` 强制锁定下列 ABI 尺寸：

| 公开类型 / 接口 | 布局 / 签名 | 主要消费方 |
|---|---|---|
| `TermId(u32)`, `OptTermId(u32)` | `#[repr(transparent)]`, `[lane:8 \| idx:24]`（§2.2 已升级为 `1+31` 分页虚拟地址空间）, `0..64` 预驻留, `NONE = u32::MAX` | `02` (`Fcu`/`DeclSig`), `03` (`BodyIr`/VM), `04` (`FnVerify`/`Iir`/`.flimg`) |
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

### 9.1 消费方对接自检清单

任何接入 `semantic_pool` 的下游 crate 在提交前应逐项确认：
1. **无 `Term` 树回退**：不得引入向旧 `nir::Term` 的双向转换桥，不得在签名、索引或缓存键中持有 `String` / `Vec<Term>`。
2. **完整 `TypeRef` 语义传递**：所有涉及运行时依赖类型相等性、方法分派、类型检查与 `type_id` 计算的入口必须消费 `TypeRef` 而非裸 `TermId`；仅布局缓存允许按 `core` 建键。
3. **FLIM v8 构造/挂载双侧校验**：凡构造或挂载 `RawTag::Function` 尾部收集位图与 C 省略号的代码，必须调用统一的形状校验函数，严禁跳过空位图或越界位校验。
4. **S-Expression 与磁盘确定性**：所有诊断快照、golden 测试与 `.flimg` 写入必须完全脱离进程内 `tid`/分块分配次序与指针地址，并通过 `threads = 1` 与 `threads = N` 逐字节比对测试。

### 9.2 跨文档边界禁止模式（Anti-Patterns）

为防止在 `02` / `03` / `04` 的实现阶段悄然破坏 `SemanticPool` 的核心不变量，以下六类错误做法被明确禁止：

| 禁止模式 | 破坏的不变量 | 正确替代方案 |
|---|---|---|
| 仅比较 `a.core == b.core` 判定两类型相等 | 违背 `AGENTS.md` §5（共享 core 不等于完整类型相等），导致不同局部 `Arena` 的容器被错误等价 | 始终比较完整 8B `TypeRef`（`a == b` 同时比较 `core` 与 `env`），不等时按规则交由 PTC 求解 |
| 将 `MetaId`、调用点局部 `RuntimeId` 或 `ComptimeVal::ArenaHandle` 写入 `SemanticPool` | 污染全局不可变共享池，破坏线程安全、缓存命中率与 O(1) 内存回收 | 推导变量留驻 `InferenceArena<'bump>`；局部运行时身份入 `TypeRef.env`；求值中间值留驻 `ComptimeArena` 并在边界 `freeze_to_term` |
| 为 `Tuple` 或 `meta.List<Type>` 增设专用 `RawTag` 或名称特判展开 | 违背 `AGENTS.md` §5 零特判原则与 NF 头不展开原则 | 统一编码为 `RawTag::NormalFormType` + 通用 `ValNominal` 实参，布局角色仅通过 `DenseDeclTable` 元数据查询 |
| 用运行期 `TermId.0` 计算结构哈希或将运行期 `TermId` 直接落盘 | 破坏单线程/多线程确定性与 `.flimg` 跨进程零拷贝去重 | 哈希仅使用预存 `stable_hash64`；落盘一律经 `1+31` 位置无关 `DiskTermId` 编码 |
| 将小整数编码为 `ValIntBig` 或跳过 `ValBitVec` 高位清零 / FLIM v8 位图校验 | 导致同一语义值产生多个不同 `TermId`，破坏 `O(1)` 句柄相等性 | 在 `intern_term` 与 `.flimg` 挂载双侧执行完全一致的规范化与形状校验 |
| 对已存在的 `.flimg` 文件执行原地 `truncate` 或原地覆写 | 触发其他只读 `mmap` 读者的 `SIGBUS` 未定义行为 | 写临时文件并 `fsync` 后，以内容寻址 `<hash>.flimg` 执行原子 `rename` |
