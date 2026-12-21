# 紧凑句柄、位编码与类型化模式视图（Handles, Bit-Encoding & Pattern Views）

本手册汇总 `compiler-neo` 中将 **位级紧凑布局** 与 **静态类型安全 + ADT 可读性** 融为一体的核心技法。

---

## 1. `discrete_tag` 零开销 Niche 句柄与三路模式变体（免手写 `OptionCase`）

在 Flurry 中，与其用 `struct Id { raw: u32 }` 再手写 `unsafe impl OptionCase`，优先用模式变体 + `^attrs.layout.discrete_tag` **直接将合法值域编码进类型布局**：未编码位型自动成为 `?Id` 的 niche（恒定 2B/4B），同时免费获得受检构造 `Self.try_from(raw) -> ?Self`。

**模式变体三路规则**（与 `docs/type/user-defined-types/enums.md` 一致）：
1. **单值集合（无绑定）→ 单元变体**：如 `invalid: 0xFFFF`、`empty = 0`、`zero: 0b0000_0000`，以 `.invalid` / `SlotId.invalid` 构造与匹配。
2. **多值集合且无绑定 → `base_type` 单载荷元组变体**：如 `at: 0..0xFFFF`、`high_odd: 0b1 (_: BitVec<6>) 1`、`even: 0bxxxxxxx0`，以 `.at(v)` / `SlotId.at(v)` 构造与匹配（构造自动校验范围/掩码合法性）。
3. **含绑定 → 结构体变体**：如 `at: (0..0xFFFF) as index`、`at: 0b0 (index: BitVec<31>)`，以 `.at { index }` 构造与匹配。

### 1.1 四种最常用密集 ID 模板

```flurry
-- (0) 内建全容量哨兵（推荐！无需外层 `?SlotId`，本体恒定 2B，支持 0..0xFFFE 共 65,535 个槽位）：
--     单值 `0xFFFF` 自动为单元变体 `.invalid`，无绑定范围 `0..0xFFFF` 自动为元组变体 `.at(u16)`！
^attrs.layout.base_type(u16)
^attrs.layout.width(16)
pub enum SlotId {
    invalid: 0xFFFF,
    at: 0..0xFFFF,
}
-- 同理 4B 版本 `0..0xFFFF_FFFF` + `invalid: 0xFFFF_FFFF` 直接替代 SoA 里的 `?u32` 列！

-- (A) 保留最高位：支持 0..2^31，高位置 1 自动成为 ?DeclId 的 niche（4B）
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum DeclId {
    at: 0b0 (index: BitVec<31>),
}

-- (B) 仅留 u32.MAX：支持 0..0xFFFF_FFFE（适合 Token/AST/HIR 大索引，配合外层 ?AstId 恒定 4B）
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum AstId {
    at: 0..0xFFFF_FFFF, -- 无绑定多值范围 -> 元组变体 .at(idx)；需要命名字段时写 `(0..0xFFFF_FFFF) as index`
}

-- (C) 内建具名零值哨兵：0 是合法语义变体（如空符号/空环境/非宏展开），高半区仍留作 niche
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum SymId {
    empty = 0,
    at: (1..0x8000_0000) as index,
}

impl SymId {
    pub pure fn new(raw: u32) -> ?Self = Self.try_from(raw);
    pub pure fn raw_u32(self) -> u32 = self'bitvec.as(u32);
    pub pure fn index(self) -> usize = self'bitvec.as(usize);
    pub pure fn is_empty_sym(self) -> bool = self matches .empty;
}
```

> **编码原则**：线协议操作码（`RawTermTag`、`RawOp`、`RawPatOp`、`RawIirOp`）同样写成 `base_type(u8)` + `width(8)` + `discrete_tag` 并显式编号 `0..N`：本体 1B、`?RawOp` 仍是 1B（自动用 `N+1..255` 作 niche），写盘 `self'bitvec.as(u8)`，读盘 `RawOp.try_from(byte)` 一次完成校验。

### 1.2 单字段幻影包装：零样板派生多域 ID 且保持 Niche

当同一模块需要 5–10 种互不兼容的密集索引时，不要复制粘贴 `discrete_tag` 枚举（原型：`body_ir/src/body_ids.fl`）：

```flurry
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
enum DenseU31 {
    at: 0b0 (index: BitVec<31>),
}

-- Tag 是零大小类型（ZST）；单字段结构体自动透传内层 discrete_tag 的 niche！
pub struct Id where Tag {
    raw: DenseU31,
}

pub struct ExprTag {}
pub struct PatTag {}
pub struct LocalTag {}

pub typealias ExprId = Id<ExprTag>;
pub typealias PatId = Id<PatTag>;
pub typealias LocalIdx = Id<LocalTag>;
```

- **同池多语义域细化（`TermHandle<Domain>`）**（原型：`pool/src/typed_ids.fl`）：底层全部存同一个 4B `TermId`，在受检边界用 `inline when { Domain == TypeDomain => ..., Domain == ErrorDomain => ... }` 零开销校验并铸造 `TypeId` / `ValId` / `ErrorRowId` / `EffectRowId`。`Type.size_of(?TypeId) == 4usize` 依然成立，彻底杜绝把值句柄误传成类型或把错误行当成效应行。

---

## 2. 位分区句柄：热点预驻留、分通道寻址与位置无关磁盘字

### 2.1 `8+24` 通道 + 预驻留热点（`pool/src/term_ids.fl`）

```flurry
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum TermId {
    ty_type = 0,
    ty_bool = 2,
    ty_i32 = 16,
    -- ... 0..55 为编译期已知原语与高频常量：O(1) 零访存直接比较！
    val_empty_error_row = 47,
    val_empty_effect_row = 49,
    reserved: 55..64,

    -- lane 0..=127（可写线程局部通道）
    local: 64..0x8000_0000,
    -- lane 128..=254（只读 mmap 镜像通道）
    mmap: 0x8000_0000..0xFF00_0000,
    -- lane 255（0xFF00_0000..=0xFFFF_FFFF）未编码，自动作为 ?TermId 的 niche！
}

impl TermId {
    pub pure fn pack(lane: u8, local_idx: u32) -> ?Self {
        return null while local_idx > 0x00FF_FFFFu32;
        Self.try_from((lane'bitvec ++ local_idx'bitvec[0..24]).as(u32))
    }

    pub pure fn lane(self) -> u8 = self'bitvec[24..32].as(u8);
    pub pure fn local_idx(self) -> u32 = self'bitvec[0..24].as(u32);
    pub pure fn is_preinterned(self) -> bool {
        self match {
            .local(_) or .mmap(_) => false,
            _ => true,
        }
    }
}
```

**收益**：高频类型/常量比较退化为单条整数立即数比较（零池访问、零原子加载）；工作线程各自写专属通道，只读上游缓存直挂高半通道，三类来源共享同一 4B 句柄。

### 2.2 `1+31` 位置无关磁盘句柄（`base/src/ids.fl`）

跨包/跨镜像持久化句柄绝不存进程内通道号或内存地址，改用全覆盖 `1+31` 位编码区分“本镜像局部项”与“导入表项”：

```flurry
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum DiskHandle {
    local: 0b0 (index: BitVec<31>),
    imported: 0b1 (index: BitVec<31>),
}
```

---

## 3. `quote` 零字节实例归属与非对称位宽打包

用 `quote` 参数把句柄静态锁死到具体容器实例，既不增加句柄字节数，又在编译期根除“跨表/跨文件下标串用”（原型：`packages/source_map/src/sources.fl`）：

```flurry
-- 仅占 8 字节（u34 偏移支持 16 GiB 虚拟地址空间 + u30 长度支持 1 GiB）；
-- map 与 file 活在类型级运行时环境中，不占结构体任何字节！
^attrs.packed.bit
pub struct SourceSpan where quote map: *SourceMap, quote file: FileId {
    start: u34,
    len: u30,
}

impl Eq for SourceSpan<map, file> where quote map: *SourceMap, quote file: FileId {
    fn eq(*self, other: *Self) -> bool = self.*'bitvec.as(u64) == other.*'bitvec.as(u64);
}

-- 在消费端用 `requires Id<span_map> == Id<self>` 拒绝把 A 表的 span 传进 B 表
pub fn get_file(*self, span: SourceSpan<span_map, file>) -> &self.buffer() ?str
where
    quote span_map: *SourceMap,
    quote file: FileId,
    requires Id<span_map> == Id<self>,
{
    let (start, end) = span.byte_range()?;
    self.slice_bytes(file, start, end)
}
```

---

## 4. 64-bit 位打包动态值与定宽位域 / POD 摘要

### 4.1 旋转浮点标签值 `ComptimeVal`（8B 零装箱，原型：`comptime/src/val.fl`）

对高频解释器/脚本/配置引擎的值表示，避免 24–32B 的大 `enum`，用 64-bit 低位标签 + 旋转 IEEE-754 `f64` 把最常见的标量、句柄、浮点全部塞进 1 个寄存器：

- `bits[0..3] == 0b000`：`ArenaHandle`（`[56..64]` `ArenaObjKind`，`[3..35]` 1-based `arena_idx`）；
- `bits[0..3] == 0b001`：`Immediate`（`[3..7]` 4-bit 子标签 `IMM_*`，`[7..64]` 57-bit 载荷：小有/无符号整数、bool、char、TermId、SlotRef、带类型 `null_of(ty)`）；
- `bits[0..3] == 0b010..=0b111`：`RotatedF64`（`f64_bits.rotate_left(4)`；覆盖绝大多数常规浮点、Inf、NaN，极少数尾数低 4 位落入 `000/001` 的极端浮点走 `IMM_F64` 或装箱）。

```flurry
pub pure fn from_f64_bits(bits: u64) -> ?Self {
    let rotated = Self { bits: bits.rotate_left(4u32) }
    return rotated while rotated.tag().as(u8) >= 2u8;
    return null while bits % 128u64 != 0u64;
    Self.imm(Self.IMM_F64, bits / 128u64)
}

pub pure fn as_f64_bits(self) -> ?u64 {
    return self.bits.rotate_right(4u32) while self.tag().as(u8) >= 2u8;
    return null while self.imm_subtag() != Self.IMM_F64;
    self.payload() * 128u64
}
```

### 4.2 位域标志、增量摘要位与定宽 POD 缓存记录

- **紧凑标志位**（`^attrs.packed.bit`）：显式补齐 `_reserved: uN` 到整字节/整字（如 1B `BodyFlags`、2B `FnModifiers`、4B `VerifyFlags`），`Eq` 永远写成单字 `'bitvec.as(uN)` 比较；
- **压入时增量维护摘要位**（`body_ir/src/body.fl`）：每次 `try_push_expr` 顺手更新 1B `BodyFlags`（`has_runtime_envs`/`has_loops`/`has_unsafe`/`has_async_effect` 等），让后续 pass O(1) 跳过不相关函数体；
- **精确字节 POD 缓存记录**（`fcu/src/verify_summary.fl`）：用 `^attrs.packed.byte` + 显式 `_pad0: Array<u8, 3usize>` + 固定数量 `ExtraSlice` 把高频缓存项精确控在 1–2 个缓存行内（如 96B `FnVerificationSummary`）；**计算语义哈希 `seal()` 时必须显式跳过填充字节、分配偏移与进程局部通道号**，只哈希内容指纹与长度定界后的载荷字。

---

## 5. 4B `quote` 绑定 `StableVariantPatternView`（DOD 上的 ADT `match`）

DOD 的最大工程痛点是上层业务充斥着手写 `tag` 判断、位切片和 `extra_slice` 偏移。Flurry 用 `VariantPatternView` + `StableVariantPatternView` 彻底消灭这层样板（原型：`syntax/src/views.fl`、`hir/src/views.fl`、`pool/src/views.fl`、`body_ir/src/views.fl`、`iir/src/views.fl`）：

```flurry
-- 1. 声明面向消费者的逻辑标签（可把 80+ 底层 opcode 归并为 10-20 个语义家族，或 1:1 映射）
pub enum NodeViewTag {
    invalid,
    ident,
    binary,
    call,
    other,
}
derive Clone, Copy, Eq, Debug for NodeViewTag;

-- 2. 编译期按标签符号映射精确载荷类型
pub pure comptime fn NodeViewPayload(tag: Symbol) -> Type {
    tag match {
        .invalid => void,
        .ident => SymId,
        .binary => BinaryView,
        .call => CallView,
        .other => RawTag,
        _ => NoReturn,
    }
}

-- 3. 视图本体仅 4 字节（一个 ID）；所属容器通过 quote 零开销绑定
pub struct NodeView
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
    quote tree: *MySoaTree<.A = A, .allocator = allocator>,
{
    pub id: NodeId,
}

-- 4. 实现 VariantPatternView：tag 阶段一次校验，payload 阶段用 inline when 零开销拆包
impl VariantPatternView for NodeView<.tree = tree, .A = A, .allocator = alloc>
where
    A :- Allocator,
    quote alloc: lift *A,
    quote tree: *MySoaTree<.A = A, .allocator = alloc>,
{
    assoc Tag: Type = NodeViewTag;
    assoc View: pure comptime fn(Symbol) -> Type = NodeViewPayload;

    fn variant_pattern_view_tag(*self) -> NodeViewTag {
        -- 关键技巧（来自 iir/src/views.fl）：先经轻量 Reader.valid() 校验包长与子 ID 越界，
        -- 非法编码统一折叠为 .invalid，使所有正常臂免去重复边界检查！
        let r? = self.reader() else { return .invalid; }
        return .invalid while not r.valid();
        r.logical_tag()
    }

    fn variant_pattern_view_payload(*self, comptime tag: Symbol) -> View(tag) {
        inline when {
            tag == .invalid => (),
            tag == .ident => self.reader().unwrap().decode_ident(),
            tag == .binary => self.reader().unwrap().decode_binary(),
            tag == .call => self.reader().unwrap().decode_call(),
            else => self.reader().unwrap().raw_tag,
        }
    }
}

-- 5. 仅当匹配期间底层容器对该节点保持稳定不可变时，授权单次 tag 观察的 jump-table DAG
unsafe impl StableVariantPatternView for NodeView<.tree = tree, .A = A, .allocator = alloc>
where
    A :- Allocator,
    quote alloc: lift *A,
    quote tree: *MySoaTree<.A = A, .allocator = alloc>,
{}
```

### 使用与安全纪律

1. **消费端零负担**：
   ```flurry
   let view = NodeView<.tree = tree> { id: id }
   view match {
       .binary { lhs, rhs } => ...,
       .invalid => return error Err.Malformed,
       _ => ...,
   }
   ```
2. **携带 allocator 参数**：当底层容器带自定义 Arena 时，视图同样透传 `.A` / `quote .allocator`，且调用处使用具名实参绑定所属树（如 `NodeView<.tree = tree>`）。
3. **两层分派更清晰**：若底层 opcode 达 100+（如 `BodyIr` 178 op），先按家族折叠成 20 个 `BodyExprViewTag`（`.arithmetic`、`.control_flow`、`.memory` 等），载荷为轻量 `Copy` 嵌套 `enum`，每个 `match` 臂再委派给专注辅助函数——兼得跳表紧凑性与源码可扫读性。
4. **`Stable*` 红线**：若在投机回滚（`rollback`）或节点原地覆写（`rewrite`）之后继续沿用旧观察结果，将违背 `StableVariantPatternView` 契约；发生回滚/覆写后必须重新观察。
