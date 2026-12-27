# Design Spec 02 — 唯一中端 `luna_flow_ir`（RVSDG + HO-DOSL 状态链 + Nesting Tree + SPL-PCSP/LOSPRE + Exo 2 Cursor）与 `luna_egraph`（ægraph + egglog/Slotted + Statewalk DP + ProofCert）

> **状态**：Wave 1 工程详细规格（面向 Proposal 0013 §二、§三、§五、§九，支撑 **M2** 唯一中端贯通与 **M4** `max-opt` 达标）
> **语义依据**：[Proposal 0013](../../../docs/proposal/0013-pipeline-projection-and-native-compilation-stack.md)、[Proposal 0001](../../../docs/proposal/0001-posterior-superoptimization-and-rule-packages.md)、[Proposal 0002](../../../docs/proposal/0002-meta-runtime-invoke-and-layered-execution.md)、[Proposal 0004](../../../docs/proposal/0004-zero-tls-effect-abi-and-osdc-unwinding.md)、[Proposal 0007](../../../docs/proposal/0007-bitvec-and-matching-automata.md)、[Proposal 0008](../../../docs/proposal/0008-simd-superoptimization.md)、[Proposal 0012](../../../docs/proposal/0012-ho-dosl-nir-verification.md)、`AGENTS.md` §1/§5/§6
> **并行关联规格**：
> - `01-pipeline-attrs-and-reflection.md`（上游：`CguAtomKey`、`AugmentPlan`、`TargetLayoutSpec`、`PassRunCtx`、`CertifiedBound`）
> - `03-mach-ir-tpde-and-targets.md`（下游：`TPDE` 直消费轻规范化 `FlowIR`、`MachIR` 消费优化后 `FlowIR` + `NestingTree` + `SplDecompositionView`、`target_wasm` 直译结构化 `FlowIR`）

---

## 1. 核心定位与不可妥协的架构红线

1. **中端仅唯一一层 `FlowIR`**：`IirUnit`（前端冻结非 SSA 语义锚点）降级进入 `FlowIR` 后，**所有**中端分析与变换——第三方自定义方言、内联前重写、跨 CGU RVSDG 内联、内联后结构重写、SPL-PCSP $O(n)$ 活跃分析与 LOSPRE、`Exo 2` 用户态 Cursor 调度、模式自动机与字节扫描提升，以及挂载在其纯/细状态子图上的 E-Graph 饱和——**全部统一发生在 `FlowIR` 之上**，绝不引入第二套中端 IR。
2. **`E-Graph` 是内嵌等式饱和视图，而非第二套中端 IR**：`luna_egraph` 直接以零拷贝节点索引视图绑定到 `FlowGraph` 的纯值流与细粒度状态子图，提取结果直接回写进 `FlowTx` 事务，彻底消除跨 IR 序列化/反序列化税。
3. **零 `undef` / 零 `poison` 与基准兜底（Reference Lowering）**：所有算术显式标注溢出模式（`checked_trap` / `wrapping` / `saturating`），保留完整 `BitVec<N>` 与完备 `pattern enum` 域；任何 E-Graph 饱和、Statewalk DP 或 Cursor 调度在超预算/超时/SMT Unknown 时 100% 零失真回退至合法基准 `FlowIR`。
4. **收编历史分散优化**：现行散落在 `compiler-neo/iir/src/` 与 `compiler-neo/backend_llvm/src/` 的 6 项优化（`opt_inline_effects`、`opt_bitvec`、`opt_scan`、`match_dag`、`digit_chunk`、`str_match`）全部重构为 `luna_flow_ir` 上可独立单测、可 Lisp S-expression dump、与 LLVM 彻底解耦的标准 Pass。

---

## 2. 包拓扑与 `package.fl` DAG（严格无环）

```text
Layer 3A: luna_iir -> luna_pipeline
                         │
Layer 3B:                ├──► luna_flow_ir (唯一中端 IR / IIR降级 / 内联 / NestingTree / SPL-PCSP / LOSPRE / Exo 2 Cursor / Dialect协议)
                         │        │
                         │        ▼
                         └──► luna_egraph  (内嵌 ægraph / 有界 egglog + Slotted E-Graph / Statewalk DP / SMT ProofCert / Tier 0-2 规则加载器)
```

> **消除循环依赖的关键设计**：`luna_flow_ir` **绝不反向依赖** `luna_egraph`。
> - 常规 `-O1` 的 `AeGraphPass` 与 `max-opt` 的 `EgglogStatewalkPass` 均位于 `luna_egraph`，实现 `luna_pipeline.PipelinePass<StageFlow, StageFlow, FlowUnit, FlowUnit>`，由 `luna_pipeline` 的 Typed Pass DAG 在 `before_egraph` / `after_egraph` 锚点上编排调度；
> - `Exo 2` Cursor 的局部触发原语 `apply_rule_subset` 通过高阶回调 `%c fn(*FlowGraph<>, FlowRegionId, RulePkgId) -> ![FlowErr, BudgetErr] bool` 注入求解器，保持 `luna_flow_ir <- luna_egraph` 100% 单向无环！

### 2.1 `compiler-neo/flow_ir/package.fl`

```flurry
{-
    `luna_flow_ir`: The sole mid-end IR of `compiler-neo`.
    Flat SoA RVSDG + HO-DOSL disjoint linear state chains + PLDI '26 Nesting Tree +
    cross-CGU InlineSummary splicing + SPL-PCSP O(n) liveness & LOSPRE +
    MimIR-style typed dialects + Exo 2 quote-bound Cursor scheduling + Lisp S-expr Display.
-}
pub const PACKAGE = {
    namespace: "lang.flurry.compiler",
    name: "luna_flow_ir",
    version: "0.1.0",
    entry: "src/lib.fl",
    description: "Sole mid-end RVSDG FlowIR, HO-DOSL state splitting, NestingTree, "
        ++ "SPL-PCSP/LOSPRE, cross-CGU inlining, and Exo 2 Cursor API",
    dependencies: {
        std: { namespace: "lang.flurry" },
        luna_base: { path: "../base" },
        luna_pool: { path: "../pool" },
        luna_body_ir: { path: "../body_ir" },
        luna_fcu: { path: "../fcu" },
        luna_iir: { path: "../iir" },
        luna_pipeline: { path: "../pipeline" },
        soa_kit: { path: "../../packages/soa_kit" },
        index_vec: { path: "../../packages/index_vec" },
        bitset: { path: "../../packages/bitset" },
        graph_kit: { path: "../../packages/graph_kit" },
        crypto_hash: { path: "../../packages/crypto_hash" },
        ordered_map: { path: "../../packages/ordered_map" },
        small_vec: { path: "../../packages/small_vec" },
    },
}
```

### 2.2 `compiler-neo/egraph/package.fl`

```flurry
{-
    `luna_egraph`: Embedded equality saturation engine over `luna_flow_ir`:
    -O1 append-only acyclic ægraph, max-opt bounded egglog + Slotted E-Graphs +
    OOPSLA '26 Statewalk DP effectful extraction, SMT ProofCert verification bridge,
    Tier 0/1(WASM)/2(Host) rule package loader, and Lisp S-expression Display.
-}
pub const PACKAGE = {
    namespace: "lang.flurry.compiler",
    name: "luna_egraph",
    version: "0.1.0",
    entry: "src/lib.fl",
    description: "Embedded ægraph, bounded egglog + Slotted E-Graphs, Statewalk DP extractor, "
        ++ "SMT ProofCert bridge, and Tier 0/1/2 rule package loader",
    dependencies: {
        std: { namespace: "lang.flurry" },
        luna_base: { path: "../base" },
        luna_pool: { path: "../pool" },
        luna_pipeline: { path: "../pipeline" },
        luna_flow_ir: { path: "../flow_ir" },
        soa_kit: { path: "../../packages/soa_kit" },
        index_vec: { path: "../../packages/index_vec" },
        union_find: { path: "../../packages/union_find" },
        bitset: { path: "../../packages/bitset" },
        crypto_hash: { path: "../../packages/crypto_hash" },
        ordered_map: { path: "../../packages/ordered_map" },
    },
}
```

### 2.3 模块文件组织（严守 `lib.fl` 显式 `pub use` 与 `impl:name` + `impl use` 拆分）

```text
compiler-neo/flow_ir/src/                 compiler-neo/egraph/src/
├── lib.fl            (显式 pub use)       ├── lib.fl             (显式 pub use)
├── errors.fl         (FlowErr/CursorErr) ├── errors.fl          (EGraphErr/RulePkgErr)
├── ids.fl            (discrete_tag IDs)  ├── ids.fl             (EClassId/ENodeId/SlotId)
├── graph.fl          (FlowGraph SoA)     ├── aegraph.fl         (-O1 仅追加无环 ægraph)
├── views.fl          (StableVariantView) ├── slotted.fl         (PLDI'25 Slotted E-Graph + EGraphTx)
├── transaction.fl    (FlowTx Linear)     ├── egglog_rel.fl      (PLDI'23 关系表 + 有界饱和)
├── lower_iir.fl      (83-op IIR 降级)     ├── statewalk_dp.fl    (OOPSLA'26 Statewalk DP + 代价模型)
├── state_split.fl    (HO-DOSL 状态拆分)   ├── proof_cert.fl      (SMT 精化等价验证 + ProofCert)
├── inline_summary.fl (跨 CGU 内联切片)    ├── rule_loader.fl     (Tier 0/1 WASM / 2 Host 规则包加载)
├── nesting_tree.fl   (PLDI'26 嵌套树)     ├── passes.fl          (AeGraphPass / EgglogStatewalkPass)
├── spl_pcsp.fl       (O(n) 活跃+LOSPRE)  ├── display.fl         (EGraphDisplay Lisp S-expr)
├── opt_legacy.fl     (收编 6 项中端 Pass) └── tests.fl           (饱和/提取/ProofCert/沙箱/S-expr 测试)
├── dialect.fl        (MimIR 强类型方言)
├── cursor.fl         (Exo 2 Cursor API)
├── display.fl        (FlowDisplay S-expr)
└── tests.fl          (83-op/回滚/内联/SPL/Cursor 测试)
```

---

## 3. `FlowIR` 扁平 DOD SoA 架构（`luna_flow_ir`）

### 3.1 `discrete_tag` 紧凑密集句柄家族（`luna_flow_ir.ids`）

密集索引句柄统一采用三路模式变体哨兵形态（`invalid: 0xFFFF_FFFF, at: 0..0xFFFF_FFFF`，本体恒定 4B；`FlowValId` 用位前缀区分 `region_arg`/`node_out` 且 `?FlowValId == 4B`）：

```flurry
use builtin.fmt.{ByteWriter, Debug}
use std.hash.{Hash, Hasher}
use std.prelude.*;
use std.sync.{Send, Sync}

-- 4B 密集 RVSDG 节点句柄（内建 .invalid = 0xFFFF_FFFF 哨兵，直接存 SoA 列）
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum FlowNodeId {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

-- 4B 密集 RVSDG 区域句柄（Seq / Gamma / Theta / Lambda / Handle）
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum FlowRegionId {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

-- 4B 零 Niche 统一 SSA 值端口句柄：最高位 0b1... 留作 ?FlowValId niche，
-- 次高位 0 区分区域输入参数 (region_arg) 与节点输出端口 (node_out)，零额外查表！
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum FlowValId {
    region_arg: 0b00 (index: BitVec<30>),
    node_out: 0b01 (index: BitVec<30>),
}

-- 4B 细粒度线性状态/效应链句柄（0 = 根系统 I/O 链，0xFFFF_FFFF = invalid 哨兵）
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum StateChainId {
    root_io = 0,
    invalid: 0xFFFF_FFFF,
    at: 1..0xFFFF_FFFF,
}

-- 4B 方言操作码句柄（高 16 位 dialect + 低 16 位 opcode；0xFFFF_FFFF = invalid 哨兵）
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum DialectOpId {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

-- 4B 密集 Nesting Tree 节点句柄
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum NestNodeId {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

impl FlowValId {
    pub pure fn arg_at(i: u32) -> ?Self {
        return null while i >= 0x4000_0000u32;
        .region_arg { index: i'bitvec[0..30] }
    }

    pub pure fn out_at(i: u32) -> ?Self {
        return null while i >= 0x4000_0000u32;
        .node_out { index: i'bitvec[0..30] }
    }

    pub pure fn raw_u32(self) -> u32 = self'bitvec.as(u32);
}

impl DialectOpId {
    pub pure fn make(dialect: u16, opcode: u16) -> ?Self {
        return null while dialect >= 0x8000u16;
        .op { dialect: dialect'bitvec[0..15], opcode: opcode'bitvec[0..16] }
    }

    pub pure fn dialect_u16(self) -> u16 {
        self match {
            .op { dialect, opcode: _ } => dialect.as(u16),
        }
    }

    pub pure fn opcode_u16(self) -> u16 {
        self match {
            .op { dialect: _, opcode } => opcode.as(u16),
        }
    }
}
```

### 3.2 热/冷双 `SoaVec`、自描述 `ExtraSlice` Packet 与精确 `spec fn` 视图（`luna_flow_ir.graph`）

1. **自描述操作数 Packet 布局（统一存于共享 `extra: Vec<u32>`）**：
   任何非常量/多操作数节点将其 `ExtraSlice { start, len }` 打包进 `FlowNodeHotRow.data: u64`（`pack2(start, len)`），Packet 头部固定为 4 字自描述头，通用遍历器（DCE、活跃分析、克隆、哈希、序列化）无需硬编码每个 opcode 的字段位置即可安全遍历全部值边与状态边：
   ```text
   extra[start + 0] = n_val_in     (值输入端口个数)
   extra[start + 1] = n_state_in   (线性状态输入边个数)
   extra[start + 2] = n_val_out    (值输出端口个数)
   extra[start + 3] = n_state_out  (线性状态输出边个数)
   extra[start + 4 .. +4+n_val_in]                    = FlowValId[]     (值输入)
   extra[... .. +n_state_in]                          = StateChainId[]  (状态输入)
   extra[... .. +n_val_out]                           = TypeId[]        (各输出端口类型)
   extra[... .. +n_state_out]                         = StateChainId[]  (状态输出)
   extra[... .. start+len]                            = aux_words[]     (opcode 专用标量/区域/表元数据)
   ```

2. **热/冷双 `SoaVec` 与懒列定义**：

```flurry
use errors.FlowErr;
use ids.{DialectOpId, FlowNodeId, FlowRegionId, FlowValId, StateChainId}
use luna_base.{Digest128, Digest256, ExtraSlice, ItemRelSpan, PurityTier, SymId, deliver_domain_alloc}
use luna_iir.{IirInstId, PhysicalCodegenKey}
use luna_pool.{RuntimeEnvId, TypeId}
use soa_kit.{SoaRecord, SoaVec}
use std.mem.{AllocErr, Allocator, DecideAllocErr, DefaultAllocator, deliver_alloc}
use std.prelude.*;

pub enum RegionKind {
    seq,              -- 串行组合 (SPL ⊗)
    gamma,            -- 条件分支 / DecisionDag 多路判别 (SPL ⊕)
    theta,            -- 尾条件结构化循环 (SPL ⊛)
    lambda,           -- 函数 / 闭包区域
    handle,           -- 代数效应与错误行边界区域
}

derive Clone, Copy, Eq, Ord, Hash, Debug for RegionKind;

pub enum OverflowMode {
    checked_trap,     -- 溢出确定性 trap（零 UB / 零 poison）
    wrapping,         -- 模 2^N 回绕
    saturating,       -- 饱和截断
    elided_proven,    -- 已由 HO-DOSL / 范围证明无溢出，降码无需检查分支
}

derive Clone, Copy, Eq, Ord, Hash, Debug for OverflowMode;

^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
pub enum FlowOpKind {
    -- 结构化区域与控制操作 (0..15)
    seq_node = 0,
    gamma_branch = 1,
    gamma_switch = 2,      -- 保留完备 pattern enum DecisionDag，不砸碎为 256B LUT
    theta_loop = 3,
    lambda_fn = 4,
    handle_scope = 5,
    apply_direct = 6,
    apply_indirect = 7,
    apply_dyn = 8,
    intrinsic_call = 9,
    early_exit = 10,       -- 结构化 return / 多层带标签 break（供 SPL 边界追踪）
    -- 常量与地址 (16..27)
    const_unit = 16,
    const_int = 17,
    const_float = 18,
    const_str = 19,
    const_sym = 20,
    const_term = 21,
    fn_addr = 22,
    static_addr = 23,
    const_addr = 24,
    stack_slot = 25,       -- 仅逃逸/取址局部槽；非逃逸局部直接为纯 SSA FlowValId
    -- 算术、比较与零 poison 位向量 (28..45)
    int_unary = 28,
    int_binary = 29,
    float_unary = 30,
    float_binary = 31,
    scalar_cmp = 32,
    bool_logic = 33,
    scalar_conv = 34,
    bit_eq = 35,
    bit_index = 36,
    bit_concat = 37,
    bit_slice = 38,
    bit_window = 39,
    bit_update = 40,
    -- 聚合与内存 (46..58)
    tuple_make = 46,
    array_make = 47,
    record_make = 48,
    variant_make = 49,
    union_make = 50,
    field_get = 51,
    enum_tag_get = 52,
    ptr_field = 53,
    ptr_elem = 54,
    mem_load = 55,
    mem_store = 56,
    bit_mem_write = 57,
    dyn_cast = 58,
    -- 可选、错误行、代数效应与 OSDC 展开 (59..71)
    opt_some = 59,
    opt_none = 60,
    err_wrap = 61,
    err_elim = 62,
    eff_request = 63,
    eff_resume = 64,
    eff_stack_pool = 65,
    osdc_drop_node = 66,   -- 32B 栈上 DropNode 注册/状态位更新（独立 unwind_chain）
    osdc_drop_call = 67,
    runtime_trap = 68,     -- 显式边界检查/OOM 中止（零隐式 UB）
    -- 第三方方言扩展与中端模式原语 (72..75)
    byte_scan_vec = 72,    -- 由 opt_scan 提升的可向量化字节扫描原语（保留标量兜底）
    dialect_ext = 73,      -- 经 DialectRegistry 校验的第三方方言操作（冷区存 DialectOpId）
}

^attrs.packed.bit
pub struct FlowNodeFlags {
    pub purity_bits: u3,          -- 0..=5 对应 P0..P5
    pub is_packet: bool,
    pub has_state_edge: bool,
    pub no_trap: bool,
    pub terminates: bool,
    pub is_cold: bool,
    pub is_volatile: bool,
    pub is_vector_hint: bool,
    pub has_dialect_ext: bool,
    pub is_dead: bool,            -- 惰性墓碑位，避免热点编辑触发全图 ID 重编号
    pub _reserved: u4,
}

impl Clone for FlowNodeFlags {
    fn clone(*self) -> Self = self.*;
}

impl Copy for FlowNodeFlags {}

impl Eq for FlowNodeFlags {
    fn eq(*self, other: *Self) -> bool = self.*'bitvec.as(u16) == other.*'bitvec.as(u16);
}

-- 热区行：扫描与分析热循环只读这 4 列（实际每行 1+2+4+4+8 = 19B，按列紧密对齐无行尾填充）
pub struct FlowNodeHotRow {
    pub op: FlowOpKind,
    pub flags: FlowNodeFlags,
    pub region: FlowRegionId,
    pub result_ty: TypeId,
    pub data: u64,
}

derive Clone, Copy, Eq, Debug, SoaRecord for FlowNodeHotRow;

-- 冷区行：仅诊断、验证溯源与第三方方言解析时按需读取
pub struct FlowNodeColdRow {
    pub span: ItemRelSpan,
    pub origin_inst: ?IirInstId,
    pub dialect_op: ?DialectOpId,
    pub proof_tag: u32,
}

derive Clone, Copy, Eq, Debug, SoaRecord for FlowNodeColdRow;

pub struct FlowRegionRow {
    pub kind: RegionKind,
    pub purity_bound: PurityTier,
    pub owner_node: ?FlowNodeId,
    pub parent: ?FlowRegionId,
    pub args: ExtraSlice,
    pub results: ExtraSlice,
    pub state_in: ExtraSlice,
    pub state_out: ExtraSlice,
    pub nodes: ExtraSlice,
}

derive Clone, Copy, Eq, Debug, SoaRecord for FlowRegionRow;

pub enum StateChainKind {
    system_io,
    volatile_mmio,
    mem_disjoint(u32),            -- 由 HO-DOSL separated 拆分出的独立内存区域槽
    effect_token(u32),            -- 显式代数效应行 #Eff 令牌
    unwind_drop_state,            -- OSDCU DropNode.live_state 锚定链（禁越过可中止调用重排）
}

derive Clone, Copy, Eq, Ord, Hash, Debug for StateChainKind;

pub struct FlowGraph
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    pub physical_key: PhysicalCodegenKey,
    pub symbol: SymId,
    pub root_region: ?FlowRegionId,
    pub epoch: u64,               -- 每次回滚或破坏性重写递增，使旧 Cursor / View 立即失效

    impl use transaction.tx;
    impl use display.sexpr;

    hot: SoaVec<FlowNodeHotRow, .A = A, .allocator = allocator>,
    cold: SoaVec<FlowNodeColdRow, .A = A, .allocator = allocator>,
    regions: SoaVec<FlowRegionRow, .A = A, .allocator = allocator>,
    extra: Vec<u32, .A = A, .allocator = allocator>,
    envs: Vec<RuntimeEnvId, .A = A, .allocator = allocator>,     -- 懒分配列：默认 0B，首次非空回填
    state_chains: Vec<StateChainKind, .A = A, .allocator = allocator>, -- 槽 0 固定为 system_io (StateChainId.root_io)
    undo_log: Vec<FlowUndoEntry, .A = A, .allocator = allocator>,
}

impl FlowGraph<.A = A, .allocator = alloc>
where
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
{
    pub spec fn hot_view(*self) -> MemoryView = self.hot.buffer();

    pub spec fn cold_view(*self) -> MemoryView = self.cold.buffer();

    pub spec fn region_view(*self) -> MemoryView = self.regions.buffer();

    pub spec fn extra_view(*self) -> MemoryView = self.extra.buffer();

    pub spec fn state_view(*self) -> MemoryView = self.state_chains.buffer();

    pub fn node_count(*self) -> usize = self.hot.len();

    pub fn ops_slice(*self) -> &self.hot_view() Slice<FlowOpKind> = self.hot.col(.op);

    -- 全预留先行多列原子写入：绝不在 AllocErr 早退时留下 hot/cold/envs 长度错位
    pub fn try_append_node(
        *self,
        hot: FlowNodeHotRow,
        cold: FlowNodeColdRow,
        env: RuntimeEnvId,
    ) -> !AllocErr FlowNodeId
    where
        outcomes
            modify(self, A.as(Allocator).alloc_state_view(alloc))
                and read(.heap)
                and write(.heap)
                and kill(self.hot_view(), self.cold_view(), self.envs.buffer(), .heap)
                and system(),
    {
        let idx = self.hot.len();
        let new_id = FlowNodeId.from_index(idx).ok_or(AllocErr.InvalidLayout)!;
        self.hot.try_reserve(1usize)!;
        self.cold.try_reserve(1usize)!;
        if not env.is_empty() or not self.envs.is_empty() {
            self.envs.try_reserve(idx + 1usize - self.envs.len())!;
            while self.envs.len() < idx {
                self.envs.try_push(RuntimeEnvId.empty)!;
            }
            self.envs.try_push(env)!;
        }
        self.hot.try_push(hot)!;
        self.cold.try_push(cold)!;
        new_id
    }

    pub fn append_node(
        *self,
        hot: FlowNodeHotRow,
        cold: FlowNodeColdRow,
        env: RuntimeEnvId,
    ) -> !DecideAllocErr(alloc) FlowNodeId
    where
        outcomes
            modify(self, A.as(Allocator).alloc_state_view(alloc))
                and read(.heap)
                and write(.heap)
                and kill(self.hot_view(), self.cold_view(), self.envs.buffer(), .heap)
                and system(),
    {
        deliver_alloc<alloc>(self.try_append_node(hot, cold, env))
    }
}
```

- **精确 `spec fn` 视图与 `outcomes` 最小 `kill`**：`FlowGraph` **严禁实现 `AsCell`**，而是分离暴露 `hot_view()`、`cold_view()`、`region_view()`、`extra_view()`、`state_view()`；例如仅修改冷区 `proof_tag` 时不 `kill(self.hot_view())`，保证外层扫描切片借用静态存活。
- **活字节精确记账**：严格按各列实际宽度累计（`self.hot.len() * (1 + 2 + 4 + 4 + 8)` 而非 `Type.size_of(FlowNodeHotRow)`），对接 `AtomicUsize` 内存背压预算。

### 3.3 4B `quote`-绑定 `StableVariantPatternView`（`luna_flow_ir.views`）

沿用 `compiler-neo/iir/src/views.fl` 的验证模式，对外暴露仅占 4 字节的 `FlowNodeView`，在 `variant_pattern_view_tag` 统一经 `Reader.valid()` 一次校验所有边界与端口索引，使上层 Pass 直接写 ADT 级 `match`：

```flurry
pub enum FlowNodeViewTag {
    invalid,
    seq,
    gamma,
    gamma_switch,
    theta,
    lambda,
    handle,
    apply_direct,
    apply_indirect,
    apply_dyn,
    const_val,
    int_binary,
    bit_slice,
    bit_concat,
    mem_load,
    mem_store,
    err_elim,
    eff_request,
    osdc_drop_node,
    byte_scan_vec,
    dialect_ext,
    other_simple,
}

derive Clone, Copy, Eq, Debug for FlowNodeViewTag;

pub struct FlowNodeView
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
    quote graph: *FlowGraph<.A = A, .allocator = allocator>,
{
    pub id: FlowNodeId,
}

impl VariantPatternView
    for FlowNodeView<.graph = graph, .A = A, .allocator = alloc>
where
    A :- Allocator,
    quote alloc: lift *A,
    quote graph: *FlowGraph<.A = A, .allocator = alloc>,
{
    assoc Tag: Type = FlowNodeViewTag;
    assoc View: pure comptime fn(Symbol) -> Type = FlowNodeViewPayload;

    fn variant_pattern_view_tag(*self) -> FlowNodeViewTag {
        let r? = self.reader() else { return .invalid; }
        r.tag()
    }

    fn variant_pattern_view_payload(*self, comptime tag: Symbol) -> View(tag) {
        inline when {
            tag == .invalid => (),
            else => decode_payload(self.reader().unwrap(), tag),
        }
    }
}

-- 仅在稳定只读观察期（未发生 FlowTx.rollback / rewrite）有效
unsafe impl StableVariantPatternView
    for FlowNodeView<.graph = graph, .A = A, .allocator = alloc>
where
    A :- Allocator,
    quote alloc: lift *A,
    quote graph: *FlowGraph<.A = A, .allocator = alloc>,
{}
```

### 3.4 O(1)/O(writes) 回滚 `Linear` 事务守卫（`luna_flow_ir.transaction`）

```flurry
pub struct FlowMark {
    pub hot_len: usize,
    pub cold_len: usize,
    pub region_len: usize,
    pub extra_len: usize,
    pub env_len: usize,
    pub state_len: usize,
    pub undo_len: usize,
    pub root_region: ?FlowRegionId,
    pub epoch: u64,
}

derive Clone, Copy, Eq, Debug for FlowMark;

pub enum FlowUndoEntry {
    hot_row { index: usize, prev: FlowNodeHotRow },
    region_row { index: usize, prev: FlowRegionRow },
}

derive Clone, Copy, Debug for FlowUndoEntry;

-- Linear 事务凭证：编译期强制每条控制路径显式 commit 或 rollback，严禁退还 fuel 预算！
pub struct FlowTx {
    mark: FlowMark,
}

impl Linear for FlowTx {}

impl FlowTx {
    pub fn commit(self, graph: *FlowGraph<.A = A, .allocator = alloc>)
    where
        A :- Allocator,
        quote alloc: lift *A,
    {
        -- 显式解构以履行 Linear 线性消费义务（E7409）
        let FlowTx { mark } = self;
        -- 仅清理本事务范围内的撤销日志并单调前移 epoch
        graph.undo_log.truncate(mark.undo_len);
        graph.epoch.* += 1u64;
    }

    pub fn rollback(self, graph: *FlowGraph<.A = A, .allocator = alloc>)
    where
        A :- Allocator,
        quote alloc: lift *A,
        outcomes
            modify(graph)
                and kill(graph.hot_view(), graph.cold_view(), graph.region_view(), graph.extra_view(), .heap)
                and read(.heap)
                and write(.heap)
                and system(),
    {
        -- 显式解构以履行 Linear 线性消费义务（E7409）
        let FlowTx { mark } = self;
        -- 1. 逆序回放所有原地覆写记录（仅还原落在 checkpoint 之前的旧槽）
        while graph.undo_log.len() > mark.undo_len {
            let entry = graph.undo_log.pop().unwrap();
            entry match {
                .hot_row { index, prev } if index < mark.hot_len => {
                    graph.set_hot_row_unchecked(index, prev);
                },
                .region_row { index, prev } if index < mark.region_len => {
                    graph.set_region_row_unchecked(index, prev);
                },
                _ => {},
            }
        }
        -- 2. O(1) 截断全部纯追加列（保留 capacity 作下次投机 scratch；懒列 envs 归零时释放）
        graph.hot.truncate(mark.hot_len);
        graph.cold.truncate(mark.cold_len);
        graph.regions.truncate(mark.region_len);
        graph.extra.truncate(mark.extra_len);
        if mark.env_len == 0usize and graph.envs.capacity() != 0usize {
            graph.envs.* = Vec<RuntimeEnvId, .A = A, .allocator = alloc>.new();
        } else {
            graph.envs.truncate(mark.env_len);
        }
        graph.state_chains.truncate(mark.state_len);
        graph.root_region.* = mark.root_region;
        -- 单调递增 epoch（严禁写 mark.epoch + 1，否则内层已提交事务后外层回滚会导致 epoch 倒退并放行过期 Cursor！）
        graph.epoch.* += 1u64;
    }
}
```

### 3.5 强制 Lisp 风格 S-Expression `Display` 与上下文适配器（`luna_flow_ir.display`）

遵循 `AGENTS.md` §5，同步为 `FlowGraph`、`InlineSummary`、`NestingTree` 实现携带上下文的 `Display` 适配器（复用 `luna_pipeline.display.write_sexpr_str` 规范转义，类型均输出跨会话稳定的 `pool.content_hash`）：

```flurry
use builtin.fmt.{ByteWriter, Display}
use graph.{FlowGraph, RegionKind}
use ids.{FlowNodeId, FlowRegionId}
use luna_base.StringPool;
use luna_pipeline.display.write_sexpr_str;
use luna_pool.SemanticPool;
use std.prelude.*;

pub struct FlowDisplay {
    pub graph: *FlowGraph<>,
    pub pool: *SemanticPool<>,
    pub strings: *StringPool<>,
}

impl Display for FlowDisplay {
    fn fmt(*self, output: *W, comptime .format: str = "") -> !W.Err void
    where
        W :- ByteWriter,
    {
        let g = self.graph.*;
        let s = self.strings.*;
        output.write_str("(flow-graph (symbol ")!;
        write_sexpr_str(output, s.get(g.symbol.*).unwrap_or(""))!;
        let head = std.fmt.format(
            ") (decl {}) (chains {})",
            g.physical_key.decl.*.raw_u32(),
            g.state_chain_count(),
        );
        output.write_str(head.as_str())!;
        if g.root_region.* is root? do {
            self.write_region(output, root, 2usize)!;
        }
        output.write_str(")")
    }
}
```

典型嵌套 `FlowDisplay` 输出样例（结构化区域与细粒度状态链一目了然，可直接交由编辑器 Lisp formatter 格式化）：

```lisp
(flow-graph (symbol "validate_utf8_hot") (decl 108) (chains 3)
  (region r0 (kind lambda) (purity p4)
    (args (v0 (ty 81293)) (v1 (ty 99412)))
    (state-in (s1 (mem_disjoint 0)) (s2 unwind_drop_state))
    (nodes
      (n0 (op theta_loop) (purity p4) (in v0 v1) (sin s1) (sout s1)
        (region r1 (kind theta) (purity p4)
          (args (v2 (ty 81293)) (v3 (ty 99412)))
          (nodes
            (n1 (op mem_load) (purity p3) (in v2 v3) (sin s1) (sout s1) (out v4))
            (n2 (op gamma_switch) (purity p5) (in v4) (out v5)
              (region r2 (kind seq) (purity p5) (nodes (n3 (op const_int) (val 1))))
              (region r3 (kind seq) (purity p5) (cold true) (nodes (n4 (op const_int) (val 0))))))
          (results v5)))
      (n5 (op const_int) (purity p5) (val 1)))
    (results v6)
    (state-out s1 s2)))
```

---

## 4. `IirUnit`（83 `RawIirOp`）→ `FlowIR` 精确降级与 HO-DOSL 状态拆分

### 4.1 完整 83-op `RawIirOp` 到 `FlowIR` 映射表

下表覆盖 `compiler-neo/iir/src/unit.fl` 中全部 83 个 `RawIirOp`。编号 78 已停用，后续编号保持不变。分配失败时是否中止由库函数的 `inline if` 决定。特化后，中止分支通过普通 `builtin.control.runtime_abort()` 调用进入控制流。

| 编号段 | `RawIirOp` 成员 | 目标 `FlowOpKind` / 区域构造 | 语义、状态边与零 `undef`/`poison` 不变量 |
|---|---|---|---|
| `0..11` | `unit`, `lit_bool`, `lit_char`, `lit_f16/bf16/f32/f64`, `lit_i64/u64`, `lit_str`, `lit_sym`, `lit_term` | `const_unit`, `const_int`, `const_float`, `const_str`, `const_sym`, `const_term` | 纯值（P5），零状态边，零堆分配内联进 `data: u64` |
| `12..15` | `local`, `fn_ref`, `static_addr`, `const_addr` | 非逃逸 `local` → 直接引用当前作用域 SSA `FlowValId`；逃逸 `local` → `stack_slot` + `mem_load`；其余 → `fn_addr` / `static_addr` / `const_addr` | 非逃逸局部 100% 消除内存槽（零 LLVM SROA 依赖）；`.constant` 静态只读不串行化状态边 |
| `16..20` | `block`, `let_local`, `let_pattern`, `assign_local`, `assign_place` | `block` → `seq` 区域；非逃逸 `let/assign_local` → 更新构建期局部 SSA 映射表；逃逸/路径写入 `assign_place` → `ptr_field`/`ptr_elem` + `mem_store` | 写入精确绑定至 HO-DOSL 分配的独立 `StateChainId`，不污染无关区域 |
| `21..27` | `if_op`, `match_op`, `loop_op`, `break_op`, `continue_op`, `return_op`, `discard_op` | `if_op` → `gamma_branch`（双子区域）；`match_op` → `gamma_switch`（完整保留 `DecisionDag` 与完备 `pattern enum` 域）；`loop_op` → `theta_loop`（含 `vector_width` 提示）；`break/continue/return` → 结构化区域结果与状态出口 + 必要多层早退 `early_exit` 标志（对齐 SPL 树归约） | 零平铺 CFG 转换、零 Phi 节点插入；`loop_op` 自动识别循环变量写入集并生成 `theta` 循环传递端口 |
| `28` | `unsafe_scope` | 展开内部序列，在节点 `FlowNodeFlags` 与 `FlowNodeColdRow` 记录安全边界标签 | 不引入多余运行时指令 |
| `29..33` | `call_direct`, `call_indirect`, `intrinsic_op`, `dyn_cast`, `dyn_call` | `apply_direct`, `apply_indirect`, `intrinsic_call`, `dyn_cast`, `apply_dyn` | 依据 `FnVerificationSummary.callsite_behaviors` 仅接入被调方实际触及的 `StateChainId` 集合（纯 P4/P5 调用零状态边！） |
| `34..42` | `tuple`, `array`, `record`, `anon_record`, `variant_unit`, `variant_op`, `field`, `anon_field`, `closure` | `tuple_make`, `array_make`, `record_make`, `variant_make`, `field_get`, `lambda_fn`（闭包体直接为一等 `Lambda` 区域 + 捕获值列表） | 保留 `PackedBits` 元数据供 `BitVec` 饱和与 `packed.bit` 直降 |
| `43..52` | `int_neg`, `int_binary`, `float_neg`, `float_binary`, `scalar_cmp`, `bit_eq`, `not_op`, `and_op`, `or_op`, `unary_conv` | `int_unary`, `int_binary`, `float_unary`, `float_binary`, `scalar_cmp`, `bit_eq`, `bool_logic`, `scalar_conv` | `int_binary` 显式携带 `OverflowMode`（`check_elided` → `elided_proven`，否则 `checked_trap` 或 `wrapping`）；`and_op`/`or_op` 标量短路降为 `gamma_branch`，`BitVec` 逐位运算保留双侧求值 `bool_logic` |
| `53..59` | `bit_index`, `bit_concat`, `bit_slice`, `bit_window`, `bit_assign`, `bit_update`, `bit_write_ptr` | `bit_index`, `bit_concat`, `bit_slice`, `bit_window`, `bit_update`（值 SSA 更新）, `bit_mem_write`（指针 RMW 状态边） | 精确保留位宽、越界检查证明与零 `poison` 位向量代数，直接喂给 `luna_egraph` |
| `60..66` | `address_of`, `read_ptr`, `write_ptr`, `ptr_field`, `ptr_anon_field`, `optional_present`, `optional_absent` | `address_of`（触发目标局部逃逸标记→`stack_slot`）, `mem_load`, `mem_store`, `ptr_field`, `opt_some`, `opt_none` | `ptr_field` 保持逻辑字段索引（及可选变体 tag）直至 `ComplianceGate` 物化偏移；`read_ptr`/`write_ptr` 若指向 `^attrs.mem.volatile` 绑定至 `volatile_mmio` 链且降为 P0 |
| `67..73, 82` | `error_wrap`, `error_elim`, `effect_computation`, `effect_run`, `effect_request`, `effect_handle`, `effect_resume`, `effect_using` | `err_wrap`, `err_elim`（独立值 ABI，绝不触发展开）；`effect_computation`/`effect_run`/`effect_handle` → `handle_scope` 区域；`effect_request` → `eff_request`（保留 `EffectAbi` 四类分离）；`effect_resume` → `eff_resume`；`effect_using` → `eff_stack_pool`（Zero-TLS `ctx.stack_pool` 绑定） | 严格维持错误行与代数效应分离 ABI；`direct_passing` 零查找读直接作为纯值/只读输入；`capturing`/`async_request` 接入专属 `effect_token` 与 `unwind_drop_state` 屏障 |
| `74..77, 79..81, 83` | `cleanup_scope`, `drop_call`, `drop_trait_object`, `runtime_check`, `drop_call_ptr`, `ptr_elem`, `union_init`, `enum_variant_index` | `cleanup_scope` → 正常路径 `osdc_drop_call` + 跨可中止调用的 `osdc_drop_node`（32B 栈上 `DropNode` 活跃位更新锚定在 `unwind_drop_state` 链，冷清理 thunk 标记 `is_cold = true`）；`runtime_check` → `runtime_trap`；`ptr_elem` → `ptr_elem`；`union_init` → `union_make`；`enum_variant_index` → `enum_tag_get` | 保证 `DropNode.live_state` store 永不被越过可中止调用重排，同时所有非 `Drop` 局部量零逃逸、100% 保持纯 SSA |

### 4.2 HO-DOSL `FnVerificationSummary` → 不相交线性状态边拆分（`luna_flow_ir.state_split`）

消费前端冻结的 96B `FnVerificationSummary`（`compiler-neo/fcu/src/verify_summary.fl`）的 7 个 `ExtraSlice`（`footprint`、`reachability`、`param_contracts`、`cleanup_sites`、`flow_elisions`、`text_regions`、`callsite_behaviors`）与 `VerifyFlags`：

1. **构建分离等价类图**：
   - 收集本函数内所有内存访问源根：逃逸局部槽 `Cell(local_i)`、指针参数 `RefCell(param_k)`、静态全局变量 `Root(.global, decl_id)`、堆分配点 `AllocSite(n)`、以及未知外部根 `Root(.external)`。
   - 查询 `param_contracts` 与 `footprint` 中已证出的 `separated(a, b)` 与 `sub_view(a, b)` 事实，以及 `CapFact(v, ReadOnly)` 能力事实：
     * 任一被证为 `ReadOnly` 或 `.constant` 的访问点 → **无写状态链（只读纯化）**，允许自由重排、CSE 与跨循环外提；
     * 互相具备 `separated` 证明的基底（例如 `fn decode(src: *u8, dst: *u8) where requires separated(src, dst)`、不同结构体字段、独立逃逸局部槽）被划分到**互异的 `StateChainKind.mem_disjoint(k)`**；
     * 无法证明分离的两个可变根保守合并至同一 `mem_disjoint(k)`（严格 default-deny，绝不引入 unsound 别名假设）；
     * `^attrs.mem.volatile` 与 `system()` I/O 分别独占 `volatile_mmio` 与 `system_io` 链；
     * 每种显式代数效应与 OSDCU 展开状态分别独占 `effect_token(eff_id)` 与 `unwind_drop_state` 链。
2. **为何大幅压缩 `Statewalk DP` 复杂度**：
   - 在传统 C/LLVM IR 中，指针别名保守导致几乎所有 load/store/call 串在同一条粗状态边上，或在 E-Graph 中产生高扇入状态耦合；
   - Flurry 经 HO-DOSL 拆分后，热循环（如 `json_kit_neo` 读输入切片写输出缓冲、`std.text.utf8` 只读扫描）中每条 `StateChainId` 高度独立且长度短，使 OOPSLA '26 `Statewalk DP` 的实时前沿宽度（`statewalk width`）常压制在 **$w \le 3$**，多项式级提取仅需亚毫秒至数毫秒！

### 4.3 收编既有 6 项中端优化（`luna_flow_ir.opt_legacy`）

| 既有分散实现 | 收编后的 `FlowIR` 标准 Pass | 架构收益 |
|---|---|---|
| `iir/src/opt_inline_effects.fl` | `FlowInlineDirectEffectsPass`（`before_inline`） | 直接在 `handle_scope` 区域上消除单臂非捕获 handler 与直接 `fn_addr` 去虚化，跨 CGU 内联后可二次触发 |
| `iir/src/opt_bitvec.fl` | `FlowBitVecCanonPass`（`before_inline` + `after_inline`） | 合并嵌套 `bit_slice` / `bit_update` 与常量折叠；深层代数重写（`pdep`/`pext`/`pmaddubsw`）移交 `luna_egraph` |
| `iir/src/opt_scan.fl` | `FlowByteScanLiftPass`（`after_inline`） | 识别单位步长 `theta_loop` 字节扫描并提升为 `byte_scan_vec`（保留标量兜底），直接消费 `gamma_switch` 的 `pattern enum` 分类域 |
| `backend_llvm` `match_dag` | `FlowMatchDagOptPass`（`after_inline`） | 在 `gamma_switch` 上做最小决策 DAG 压缩、冷臂外提与长度优先分发（彻底移出 `backend_llvm`） |
| `backend_llvm` `digit_chunk` | `FlowDigitChunkPass`（`after_inline`） | 将连续十进制数字解析循环归约为 SWAR/SIMD 块解析原语（由 `target_x86_64` 与规则包接手） |
| `backend_llvm` `str_match` | `FlowStrMatchAutomataPass`（`after_inline`） | 将字符串/字段名 `gamma_switch` 编译为长度+8B SWAR 最小自动机（根治 `json_kit` 20.5 KB 代码膨胀） |

---

## 5. 跨 CGU `InlineSummary` 与零 Phi 维护 RVSDG 内联（`luna_flow_ir.inline_summary`）

### 5.1 里程碑只读冻结制品 `InlineSummary`

每个函数 CGU 在完成早期 `FlowIR` 规范化（`before_inline`）后，冻结发布一份不可变、内容寻址、可 `mmap` 的 `InlineSummary`：

```flurry
use ids.{FlowRegionId}
use luna_base.{Digest128, PurityTier}
use luna_iir.PhysicalCodegenKey;
use luna_pipeline.target_spec.IsaFeatureMask;
use std.mem.{Allocator, DefaultAllocator}
use std.prelude.*;

pub enum InlineHint {
    normal,
    always,           -- ^attrs.compilation.inline_always
    never,            -- ^attrs.compilation.inline_never
    cold,             -- ^attrs.compilation.cold（默认抑制内联进热路径）
}

derive Clone, Copy, Eq, Ord, Hash, Debug for InlineHint;

-- 满足内联预算时附带的紧凑自包含只读 FlowIR 切片（剥离诊断 span 与进程局部 ID）
pub struct FrozenFlowSlice
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    pub root_region: FlowRegionId,
    pub node_count: u32,
    pub region_count: u32,
    pub state_chain_count: u32,
    pub bytes: Vec<u8, .A = A, .allocator = allocator>,
}

pub struct InlineSummary
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    pub callee_key: PhysicalCodegenKey,
    pub summary_hash: Digest128,          -- 写入调用方 PassCacheKey.inline_deps_digest
    pub inst_cost: u32,
    pub est_frame_delta_bytes: u32,       -- 内联后新增局部帧上界估算，用于守卫 CertifiedBound
    pub purity: PurityTier,
    pub hint: InlineHint,
    pub required_features: IsaFeatureMask,
    pub has_capturing_effect: bool,
    pub has_drop_across_unwind: bool,
    pub is_recursive: bool,
    pub body_slice: ?FrozenFlowSlice<.A = A, .allocator = allocator>,
}
```

### 5.2 内联决策门禁与直接 `Lambda` 区域拼接算法

`FlowInlinePass` 仅以只读方式单飞拉取被调方 `InlineSummary`，并强制通过 5 条硬门禁：

1. **DR-0017 ISA 特性超集门禁**：要求 `callee.required_features ⊆ caller.active_features`；否则严格禁止跨特性边界内联（防止 AVX-512 指令泄入未探测 CPUID 的调用方）。
2. **`CertifiedBound` 单调上界守卫**：若调用方携带已签发 `certified_max_frame` 或 `max_frame_bytes` 且 `caller.est_frame + callee.est_frame_delta_bytes > bound`，则跳过该调用点内联（宁可保留一次调用也不允许撑爆协程栈槽）。
3. **显式提示与递归守卫**：`hint == .never`、`hint == .cold`（调用点在热路径）或 `is_recursive`（达到展开深度上限 `MAX_INLINE_DEPTH = 4`）均抑制内联。
4. **缓存依赖精确登记**：一旦读取（无论接受或拒绝内联），立即将 `callee.summary_hash` 注册至调用方 `PassCacheKey.inline_deps_digest`。
5. **零基本块拆分 / 零 Phi 修复的 RVSDG 直接拼接（复杂度 $O(|V_{\text{callee}}| + |E_{\text{callee}}|)$）**：
   - 在 `FlowTx` 事务中将 `callee.body_slice` 节点/区域重映射拷贝入调用方 `FlowGraph` 的同一父区域；
   - 建立 `val_remap[callee_arg_i] = apply_val_in_i` 与 `state_remap[callee_state_j] = apply_state_in_j`；
   - 若调用方与被调方均存在 `osdc_drop_node`（`has_drop_across_unwind`），按 Proposal 0004 §3.3 第 3 条将两者的 `DropFrame` 槽位与 `live_state` 位域**合并进调用方的单个 `DropNode`**（零额外入链/出链指令！）；
   - 将调用点 `apply_direct` 的全部输出端口重定向至拷贝后 `callee_root` 的出口值端口与出口状态链，标死原 `apply_direct` 节点并 `tx.commit(graph)`。
   - **内联后无缝重写**：拼接完成后直接在**同一份 `FlowGraph`** 上继续触发 `FlowByteScanLiftPass`、`FlowMatchDagOptPass`、`SplPcspLosprePass` 与 `luna_egraph`，使 `std.simd` + `BitVec` + `json_kit_neo` 融合在同一片热区域内协同优化。

---

## 6. `NestingTree` + SPL-PCSP $O(n)$ 活跃分析与 LOSPRE（`luna_flow_ir.{nesting_tree,spl_pcsp}`）

### 6.1 PLDI '26 `NestingTree`（高阶闭包与零 TLS OSDC 续体作用域追踪）

针对高阶闭包（`lambda_fn`）与限定续体（`handle_scope`），用基于自由变量的 **Nesting Tree** 替代传统 CFG 支配树，在任意高阶内联/提升后以 $O(n \log n)$ 维护作用域合法性，无需重算支配边界：

```flurry
use ids.{FlowRegionId, NestNodeId}
use luna_base.ExtraSlice;
use soa_kit.{SoaRecord, SoaVec}
use std.mem.{Allocator, DefaultAllocator}
use std.prelude.*;

pub struct NestNodeRow {
    pub parent: ?NestNodeId,
    pub depth: u16,
    pub region: FlowRegionId,
    pub binders: ExtraSlice,              -- 本作用域引入的 FlowValId 列表
    pub free_vars: ExtraSlice,            -- 本作用域自由引用的外层 FlowValId 集合（按 ID 升序）
}

derive Clone, Copy, Eq, Debug, SoaRecord for NestNodeRow;

pub struct NestingTree
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    nodes: SoaVec<NestNodeRow, .A = A, .allocator = allocator>,
    extra: Vec<u32, .A = A, .allocator = allocator>,
    region_to_nest: Vec<?NestNodeId, .A = A, .allocator = allocator>,
}
```

- **合法性不变量**：对任意区域 $r$ 中的每个自由变量 $v \in \text{free\_vars}(r)$，定义 $v$ 的作用域节点 `def_nest(v)` 必为 `nest(r)` 在 `NestingTree` 中的真祖先（即 `depth(def_nest(v)) < depth(nest(r))` 且沿 `parent` 链可达），从而在 $O(\log(\text{depth}))$ 内验证高阶变换（如闭包外提、续体融合）不发生变量逃逸或捕获错乱。

### 6.2 SPL 文法分解树与 $O(n)$ 非迭代活跃分析

因 Flurry **无任意 `goto`**，`FlowIR` 区域树天生就是一棵 **SPL（Series-Parallel-Loop）文法分解树**：`RegionKind.seq` $\leftrightarrow \otimes$，`RegionKind.gamma` $\leftrightarrow \oplus$，`RegionKind.theta` $\leftrightarrow ^\circledast$（仅对少数深层带标签 `break` 超过阈值 `MAX_BREAK_DEPTH = 4` 的区域标注退化标记，供下游 RA 无缝切至 SSA 弦图）。

利用 SPL 树结构，活跃变量分析仅需**严格两遍线性遍历（零不动点位向量迭代）**：

1. **Pass 1 — 自底向上聚合（`UpwardSummary`）**：后序遍历所有区域 $r$，按节点逆序计算 $(U_r, D_r)$（向上暴露使用集 `Use` 与必定义集 `Def`）：
   - **串行 `Seq(A, B)`**：$U = U_A \cup (U_B \setminus D_A)$，$D = D_A \cup D_B$；
   - **分支 `Gamma(C, B_1, \dots, B_m)`**：$U = \text{Use}(C) \cup \bigcup_i U_{B_i}$，$D = \bigcap_i D_{B_i}$；
   - **循环 `Theta(Body)`**：$U = U_{\text{Body}}$，$D = D_{\text{Body}}$（RVSDG `Theta` 至少执行一次且尾条件判定）。
2. **Pass 2 — 自顶向下传播（`DownwardLive`）**：前序遍历传播出口活跃集 $L_{\text{out}}(r)$：
   - **串行 `Seq(A, B)`**：$L_{\text{out}}(B) = L_{\text{out}}(r)$，$L_{\text{out}}(A) = U_B \cup (L_{\text{out}}(B) \setminus D_B)$；
   - **分支 `Gamma(C, B_1, \dots, B_m)`**：每个臂 $L_{\text{out}}(B_i) = L_{\text{out}}(r)$；其中若臂以 `early_exit`（`return` 或 `!` 错误早退）终结，则其局部出口活跃集直接为 **$L = \emptyset$**（零维度开销！）；
   - **循环 `Theta(Body)`**：回边一次闭合，$L_{\text{out}}(\text{Body}) = L_{\text{out}}(r) \cup U_{\text{Body}}$（**一步精确收敛，零迭代循环！**）。

### 6.3 LOSPRE（生命周期最优推测部分冗余消除）与 L1 I-Cache 保护

传统 LLVM LICM 盲目将循环不变量外提至 `preheader`，导致诸如 `decode_json_raw` 等热点函数寄存器活跃数远超 16 个 x86-64 GPR，引发 **35%+ 栈 spill 风暴**。`FlowIR` 直接采用基于 SPL 树的 **LOSPRE（Lifetime-Optimal Speculative PRE）**：

- **算法核心**（源自 `arXiv:2507.16660` / OOPSLA '23 / ASPLOS '25）：
  1. 仅对满足 **P4/P5 纯度**（或已证 `no_trap and not has_state_edge`）的候选表达式等价类 $e$ 构建计算位置决策状态；
  2. 沿 SPL 树在固定小域下运行两遍 DP（通用 $O(|G| \cdot |D|^6)$，对单候选表达式的 2 态可用性域 $|D| = 2$ 退化为线性时间树上 DP），最小化联合代价：
     $$\text{Cost}(e) = \sum_{p \in \text{compute}(e)} w(p)\cdot c_{\text{eval}}(e) + \sum_{u \in \text{live}(e)} w(u)\cdot \mathbb{I}\!\left[\text{LiveCount}(u) \ge R_{\text{budget}}\right]\cdot c_{\text{spill}}$$
  3. 其中 $\text{LiveCount}(u)$ 直接由上节 $O(n)$ 活跃分析提供，$R_{\text{budget}}$ 取目标架构可用调用者/被调者寄存器预算（如 x86-64 为 13 GPR / 14 XMM，扣除 `TaskContext*` 保留槽）；
  4. **压力守卫效果**：当外提不变量会导致某热点 `Theta` 循环内 $\text{LiveCount}(u) \ge R_{\text{budget}}$ 且重算代价低于 spill/reload 代价时，LOSPRE 自动选择**留在循环内计算或重物质化（rematerialize）**，根治盲目外提引发的 spill 风暴！
- **`^cold` 自动外提**：对 `err_elim` 失败臂、越界/OOM `runtime_trap` 臂与 `^attrs.compilation.cold` 路径，在 `gamma_branch`/`gamma_switch` 上标记 `is_cold = true`，引导下游 `MachIR` 与水合期 `Ext-TSP` 将其迁至 `.text.cold`，把热循环锁进 32 KB L1 I-Cache。
- **向 `MachIR` 的清晰交接**：产出不可变 `SplDecompositionView`（区域拓扑树、各节点精确 `LiveCount` 峰值、循环权重、`early_exit` 零活跃边界与退化标记），直接供 Spec 03 的三档混合 SSA 寄存器分配器消费，零重复图分解！

---

## 7. `luna_egraph` 双档融合架构（`-O1` `ægraph` + `max-opt` `egglog`/`Slotted`/`Statewalk DP`/`ProofCert`）

### 7.1 档位 1（`-O1` / 常规档）：无环仅追加 `AeGraph`（`luna_egraph.aegraph`）

借鉴 Cranelift `ægraph`（EGRAPHS @ PLDI '23）：单遍自底向上遍历 `FlowGraph` 纯值与单状态链子图，边构建边应用定向规范化规则，**无破坏性 `rebuild()`、无环路提取、近似线性时间**：

```flurry
use ids.AeNodeId;
use luna_base.{ExtraSlice, deliver_domain_alloc}
use luna_flow_ir.{FlowOpKind, FlowValId}
use luna_pool.TypeId;
use soa_kit.{SoaRecord, SoaVec}
use std.mem.{AllocErr, Allocator, DecideAllocErr, DefaultAllocator}
use std.prelude.*;

^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum AeNodeId {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

-- 仅追加热行：等价替代通过 union_next 单向链向更老/更优节点，天然严格无环（union_next < self）
pub struct AeNodeHotRow {
    pub op: FlowOpKind,
    pub union_next: AeNodeId,             -- 非 .invalid 时构成无环等价链（始终指向更小 ID）
    pub ty: TypeId,
    pub cost: u16,                        -- 局部目标代价估算，支持 O(1) 最优代表选择
    pub flags: u16,
    pub data: u64,                        -- 内联常量或指向 extra 的操作数切片
}

derive Clone, Copy, Eq, Debug, SoaRecord for AeNodeHotRow;

pub struct AeGraph
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    pub max_nodes: u32 = 65_536u32,       -- 严格节点预算上限，超限直接停止扩展保留基准
    nodes: SoaVec<AeNodeHotRow, .A = A, .allocator = allocator>,
    extra: Vec<u32, .A = A, .allocator = allocator>,
    flow_to_ae: Vec<AeNodeId, .A = A, .allocator = allocator>,
}
```

### 7.2 档位 2（`max-opt` / 规则包档）：有界 `egglog` + `Slotted E-Graphs` + `Statewalk DP`

#### A. 紧凑句柄与 `SlottedEGraph` DOD 布局（`luna_egraph.{ids,slotted}`）

借鉴 PLDI '25 *Slotted E-Graphs*，将 RVSDG 区域参数、循环归纳变量与 OSDC 绑定器编码为一等槽位 `SlotId`，每个 `EClass` 仅保留规范化后的自由槽位序列（`slots: ExtraSlice`），引用处附带轻量置换映射 `SlotMap`，彻底消灭 $\alpha$-等价导致的指数级拷贝：

```flurry
-- 4B 密集等价类句柄（内建 .invalid = 0xFFFF_FFFF 哨兵）
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum EClassId {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

-- 4B 密集 E-Node 句柄（内建 .invalid = 0xFFFF_FFFF 哨兵）
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum ENodeId {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

-- 2B 密集槽位句柄（内建 .invalid = 0xFFFF 哨兵，单 E-Class 最多 65,535 自由槽，直接存 SoA 列）
^attrs.layout.base_type(u16)
^attrs.layout.width(16)
^attrs.layout.discrete_tag
pub enum SlotId {
    invalid: 0xFFFF,
    at: 0..0xFFFF,
}

-- 带槽位置换引用的子操作数条目（8B 紧凑值）
pub struct AppliedClass {
    pub class_id: EClassId,
    pub slot_map: ExtraSlice,             -- 指向 extra 的 [(child_slot << 16) | parent_slot]
}

derive Clone, Copy, Eq, Hash, Debug for AppliedClass;

pub struct ENodeRow {
    pub op: FlowOpKind,
    pub state_mask: u32,                  -- 位掩码：本 E-Node 触及的局部 StateChainId 集合（<= 32 条）
    pub ty: TypeId,
    pub parent_class: EClassId,
    pub args: ExtraSlice,                 -- 指向 extra 的 AppliedClass + 标量 aux
}

derive Clone, Copy, Eq, Debug, SoaRecord for ENodeRow;

pub struct EClassRow {
    pub canonical_slots: ExtraSlice,      -- 规范化后的自由槽位集合（去冗余槽 + 字典序归一化）
    pub state_footprint: u32,             -- 该等价类聚合的局部状态链位图
    pub min_purity: luna_base.PurityTier,
    pub flags: u8,
    pub node_head: ?ENodeId,              -- 指向本类 E-Node 链表头
    pub ref_node: ENodeId,                -- 始终保留的基准降码节点（Reference Lowering 兜底！）
}

derive Clone, Copy, Eq, Debug, SoaRecord for EClassRow;

-- Linear 事务守卫：投机规则扩展或预算超限时 O(1) 截断回滚至上一稳定轮次
pub struct EGraphTx {
    pub class_len: usize,
    pub node_len: usize,
    pub extra_len: usize,
    pub uf_mark: usize,
}

impl Linear for EGraphTx {}

impl EGraphTx {
    pub fn commit(self) {
        -- 显式解构履行 Linear 义务（E7409）
        let EGraphTx { class_len: _, node_len: _, extra_len: _, uf_mark: _ } = self;
    }

    pub fn rollback(self, eg: *SlottedEGraph<>) {
        let EGraphTx { class_len, node_len, extra_len, uf_mark } = self;
        eg.truncate_to(class_len, node_len, extra_len, uf_mark);
    }
}
```

#### B. 有界 `egglog` 关系表协同饱和（`luna_egraph.egglog_rel`）

与 E-Graph 等式饱和在每一轮同步运行 Datalog 关系推理（PLDI '23 `egglog`），把 Flurry 的高层静态事实直接转化为重写前提条件：

| 关系表 | 存储键与值 | 对重写规则的直接驱动作用 |
|---|---|---|
| `BitRangeFact` | `(EClassId) -> { known_zero: u128, known_one: u128, umin: u128, umax: u128 }` | 消除无意义掩码/移位、证明 `BitVec` 切片无越界、触发 `pdep`/`pext`/`pmaddubsw` 合成 |
| `PatternDomainFact` | `(EClassId) -> { enum_decl: DeclId, active_variant_mask: u64 }` | 保留完备 `pattern enum` 编码域（如 `Utf8Byte`、`JsonStringByte`），驱动单表 `vpmaxub + vpshufb` 合成（Proposal 0008） |
| `SeparatedFact` | `(StateChainId, StateChainId) -> bool` | 直接继承 HO-DOSL `separated`，放行不重叠 load/store 交错与向量预读合并 |
| `PurityFact` | `(EClassId) -> PurityTier` | 保证所有饱和重写满足纯度单调不降级，拦截对 P0/volatile 节点的非法推测 |

**硬预算守卫**（消除尾延迟失控）：`SaturationBudget { max_iters: u16 = 12u16, max_nodes: u32 = 32_768u32, max_classes: u32 = 16_384u32, fuel_limit: u32 = 2_000_000u32 }`，任意阈值命中即刻停机进入提取阶段，绝不无限膨胀。

#### C. `Statewalk DP` 有副作用免 ILP 多项式级提取（`luna_egraph.statewalk_dp`）

直接实现 OOPSLA '26 `eggcc` / *Statewalk DP*：针对带多条细粒度 `StateChainId` 的有副作用 RVSDG E-Graph，放弃慢速 ILP，按**活跃状态前沿集合（Statewalk Frontier）**自底向上执行动态规划提取：

```flurry
-- 目标微架构多维代价模型（兼顾吞吐、延迟、寄存器压力与 CertifiedBound）
pub struct MicroArchCost {
    pub latency_x10: u32,
    pub uops_x10: u32,
    pub reg_pressure_delta: i16,
    pub code_bytes: u16,
    pub frame_delta_bytes: u16,           -- 受 CertifiedBound 硬过滤：超界候选直接判无穷大！
}

derive Clone, Copy, Eq, Debug for MicroArchCost;

pub const MAX_STATEWALK_WIDTH: usize = 8usize;

pub struct StatewalkExtractorConfig {
    pub max_width: usize = MAX_STATEWALK_WIDTH,
    pub max_frontier_states: u32 = 4096u32,
    pub certified_frame_headroom: ?u32 = null,
    pub prefer_code_size: bool = false,
}

derive Clone, Copy, Eq, Debug for StatewalkExtractorConfig;
```

- **提取核心算法与安全边界**：
  1. **状态拓扑预处理**：仅抽取本子图中实际出现的活跃 `StateChainId` 子集（因 HO-DOSL 拆分，通常仅 $1..4$ 条），将每个依赖状态的 `EClass` 按其前驱/后继状态链关系构造成状态偏序图；
  2. **非法交错检测（Soundness Gate）**：在推进状态前沿 `Frontier = (eclass_set, consumed_state_mask)` 时，严格检验两条约束：① 任何带状态边的提取子图不得形成状态环路（若某 `ENode` 组合引入跨链死锁循环依赖，立即剪枝）；② 任何节点不得跨过同一 `volatile_mmio`、`system_io`、`effect_token` 或 `unwind_drop_state` 链的屏障顺序；
  3. **前沿宽度与预算熔断**：实时监测活跃状态前沿宽度 $w$ 与已展开 DP 状态数；一旦 $w > \text{max\_width}$ 或展开状态超 `max_frontier_states`，立即按最小状态割（min-cut）将子图切分为更小的无耦合段局部求解，或直接回退至每个 `EClassRow.ref_node`（**100% 合法基准降码**）；
  4. **`CertifiedBound` 协同**：任何使 `frame_delta_bytes` 超过 `certified_frame_headroom` 的提取方案在 DP 转移时直接置为不可达，确保优化绝不突破前端反射签发的栈帧上界。

### 7.3 `ProofCert` SMT 等价验真桥与 Tier 0 / 1 / 2 规则包加载器（`luna_egraph.{proof_cert,rule_loader}`）

承接 Proposal 0001 / 0002 / 0007 / 0008：每条后验超优化重写规则必须满足精确精化语义：
$$P(x) \implies \text{defined}(\text{rhs}, x) \land \text{rhs}(x) = \text{lhs}(x)$$

```flurry
use errors.RulePkgErr;
use luna_base.{Digest128, Digest256, SymId}
use luna_pipeline.plugin_bridge.{PluginTrustTier, SandboxLimits}
use luna_pipeline.target_spec.IsaFeatureMask;
use std.prelude.*;

pub enum SmtSolverKind {
    builtin_bv_decider,   -- 内置轻量定宽位向量/自动机可判定验真器（Tier 0）
    external_z3,          -- Tier 2 显式白名单外部进程
    external_bitwuzla,    -- Tier 2 显式白名单外部进程
}

derive Clone, Copy, Eq, Ord, Hash, Debug for SmtSolverKind;

-- 规则等价性证明证书：规则池准入与 verified 函数变换的硬通行证
pub struct ProofCert {
    pub rule_name: SymId,
    pub rule_digest: Digest256,
    pub solver: SmtSolverKind,
    pub smt_query_hash: Digest256,
    pub cert_digest: Digest128,
    pub target_features: IsaFeatureMask,
    pub preserves_constant_time: bool,    -- 密码学/安全敏感区域防时序侧信道标记
    pub verified_bitwidth_max: u16,
}

derive Clone, Copy, Eq, Hash, Debug for ProofCert;

pub struct RulePackageDescriptor {
    pub pkg_name: SymId,
    pub pkg_digest: Digest256,
    pub tier: PluginTrustTier,
    pub limits: SandboxLimits,
    pub target_features: IsaFeatureMask,
    pub rule_count: u32,
    pub all_rules_certified: bool,
}

derive Clone, Copy, Eq, Debug for RulePackageDescriptor;
```

**三层加载与验真纪律**：
- **Tier 0（纯声明式 `comptime` 规则包）**：直接以 `comptime` 常量数据定义 `lhs <=> rhs`、`BitRangeFact`/`PatternDomainFact` 前提与 `MicroArchCost` 权重；加载时经内核查验离线/缓存 `ProofCert` 或调用内置定宽 BV 验真器核验，**零外部代码执行**。
- **Tier 1（默认插件层 — WASM 沙箱）**：由 `target_wasm` 自举编译的纯 Flurry 规则搜索/自动机压缩插件，在零 WASI I/O 的线性内存沙箱中运行，受 `SandboxLimits.{fuel_budget, max_linear_mem_bytes}` 硬约束；沙箱输出的每条候选重写仍须具备 `ProofCert` 或仅经内核安全微原语应用，结果按 `(pkg_digest, input_digest, target_digest)` 缓存。
- **Tier 2（显式白名单受信任进程）**：仅在工程 `package.fl` 显式授权白名单时启用，以独立子进程通过版本化平坦二进制快照与管道调用 `z3` / `bitwuzla` 等重型求解器，子进程崩溃或超时直接返回 `RulePkgErr.SolverTimeout` 并安全回退至基准降码。

### 7.4 强制 Lisp S-Expression `EGraphDisplay` 适配器（`luna_egraph.display`）

同时支持输出 `AeGraph` 与 `SlottedEGraph`（含槽位参数 `$s0`、等价类节点、Datalog 事实摘要与 `ProofCert` 状态），确保任何 E-Graph 状态可直接 dump 并用 Lisp formatter 校验：

```flurry
use builtin.fmt.{ByteWriter, Display}
use luna_base.StringPool;
use luna_pipeline.display.write_sexpr_str;
use luna_pool.SemanticPool;
use slotted.SlottedEGraph;
use std.prelude.*;

pub struct EGraphDisplay {
    pub egraph: *SlottedEGraph<>,
    pub pool: *SemanticPool<>,
    pub strings: *StringPool<>,
}

impl Display for EGraphDisplay {
    fn fmt(*self, output: *W, comptime .format: str = "") -> !W.Err void
    where
        W :- ByteWriter,
    {
        let eg = self.egraph.*;
        let head = std.fmt.format(
            "(slotted-egraph (classes {}) (nodes {}) (iters {})",
            eg.class_count(),
            eg.node_count(),
            eg.completed_iters(),
        );
        output.write_str(head.as_str())!;
        for c in 0usize..eg.class_count() {
            let row = eg.class_row(c).unwrap();
            let prefix = std.fmt.format(
                "\n  (eclass e{} (purity {}) (state-mask {}) (ref n{})",
                c,
                row.min_purity'tag_name,
                row.state_footprint,
                row.ref_node.index(),
            );
            output.write_str(prefix.as_str())!;
            eg.write_class_slots_sexpr(output, row.canonical_slots)!;
            eg.write_class_nodes_sexpr(output, row.node_head, self.pool.*)!;
            output.write_str(")")!;
        }
        output.write_str(")")
    }
}

-- 同步为 -O1 AeGraph 提供等价的 Lisp S-expression 上下文适配器
pub struct AeGraphDisplay {
    pub aegraph: *aegraph.AeGraph<>,
    pub pool: *SemanticPool<>,
}
```

典型 `EGraphDisplay` 输出样例：

```lisp
(slotted-egraph (classes 2) (nodes 4) (iters 3)
  (eclass e0 (purity p5) (state-mask 0) (ref n0)
    (slots $s0)
    (enode n0 (op bit_concat) (args ($s0) (const 0)))
    (enode n1 (op intrinsic_call) (name "x86.pdep.u64") (args ($s0) (const 2863311530)) (cert "f1a9c2...")))
  (eclass e1 (purity p4) (state-mask 2) (ref n2)
    (slots $s0 $s1)
    (enode n2 (op mem_load) (args (e0 ($s0 -> $s0)) ($s1)))))
```

---

## 8. `Exo 2` 风格用户态 `Cursor` API 与第三方方言/Pass 协议（`luna_flow_ir.{cursor,dialect}`）

### 8.1 `quote`-绑定安全 `Cursor` 与失效/转发规则（`luna_flow_ir.cursor`）

借鉴 ASPLOS '25 *Exo 2*，将变换编排彻底开放给纯 Flurry 用户态调度库（经 `^attrs.pipeline.schedule(cursor_fn)` 挂载），同时把正确性保障死死锁在极小 TCB（Trusted Computing Base）内：

```flurry
use errors.CursorErr;
use graph.FlowGraph;
use ids.{FlowNodeId, FlowRegionId}
use luna_base.{BudgetErr, PurityTier}
use luna_pipeline.ids.RulePkgId;
use std.mem.{Allocator, DefaultAllocator}
use std.prelude.*;

pub enum CursorErr {
    StaleCursor,              -- graph.epoch 已变化，旧游标失效
    InvalidTargetKind,        -- 例如对非 theta_loop 调用 tile_theta
    PurityViolation,          -- 重排或推测违反 P0..P5 纯度边界
    StateAliasing,            -- 无法由 HO-DOSL 证明 separated，拒绝融合/重排
    EffectOrderViolation,     -- 破坏显式代数效应或 volatile/IO 偏序
    LinearityViolation,       -- 破坏 Once/线性状态令牌守恒
    BoundExceeded,            -- 展开/分块导致估计帧突破 CertifiedBound
    InvalidTileFactor,        -- 分块因子为 0 或非合法正整数
}

derive Clone, Copy, Eq, Debug for CursorErr;

-- 零指针开销、由 quote 静态绑定归属图的强类型游标（16B：node + epoch）
pub struct FlowCursor
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
    quote graph: *FlowGraph<.A = A, .allocator = allocator>,
{
    pub node: FlowNodeId,
    pub epoch: u64,
}

impl Clone
    for FlowCursor<.graph = graph, .A = A, .allocator = alloc>
where
    A :- Allocator,
    quote alloc: lift *A,
    quote graph: *FlowGraph<.A = A, .allocator = alloc>,
{
    fn clone(*self) -> Self = self.*;
}

impl Copy
    for FlowCursor<.graph = graph, .A = A, .allocator = alloc>
where
    A :- Allocator,
    quote alloc: lift *A,
    quote graph: *FlowGraph<.A = A, .allocator = alloc>,
{}

-- 转发映射表：一次编辑同时更新多个关联游标
pub struct CursorForwardMap {
    pub from_epoch: u64,
    pub to_epoch: u64,
    pub pairs: Vec<Tuple<FlowNodeId, FlowNodeId>>,
}
```

#### 三大核心机制（Inspection / Actions / Invalidation）

1. **只读性质查询（`Inspection`，不递增 `epoch`）**：
   - `cursor.ensure_fresh() -> !CursorErr void`（检查 `self.epoch == graph.epoch.*` 且节点未标死）；
   - `cursor.parent() -> !CursorErr ?FlowCursor<...>`、`cursor.region() -> !CursorErr FlowRegionId`；
   - `cursor.purity() -> !CursorErr PurityTier`、`cursor.state_chains() -> !CursorErr Slice<StateChainId>`；
   - `cursor.separated_from(other: FlowCursor<...>) -> !CursorErr bool`（直接查询 HO-DOSL 状态链交集）；
   - `cursor.is_countable_theta() -> !CursorErr bool`。
2. **极小 TCB 原子调度原语（`Actions`，内部全走 `FlowTx` 事务）**：
   每个原语均以“**开启 `FlowTx` → 实时检验前置条件（纯度 + HO-DOSL `separated` + 效应偏序 + 线性守恒 + `CertifiedBound`）→ 构造局部 RVSDG 替换 → 提交 `tx.commit(graph)` 并返回新 `epoch` 游标（失败则 `tx.rollback(graph)` 返回精确 `CursorErr`）**”的原子范式执行：
   - `tile_theta(cursor, factor: u32) -> !CursorErr Tuple<FlowCursor<...>, FlowCursor<...>>`（返回外层与内层新游标）；
   - `fuse_thetas(first, second) -> !CursorErr FlowCursor<...>`（仅当跨循环状态链经 HO-DOSL 证明无反向真依赖时放行）；
   - `unroll_theta(cursor, factor: u32, .max_frame_headroom: ?u32 = null) -> !CursorErr FlowCursor<...>`；
   - `split_gamma(cursor, pred_cursor) -> !CursorErr FlowCursor<...>`（按 P4/P5 纯度安全重排守卫）；
   - `hoist_cold_arm(cursor, arm_index: u32) -> !CursorErr FlowCursor<...>`（标记冷臂外提 `.text.cold`）；
   - `vectorize_scan_theta(cursor, lane_bytes: u32) -> !CursorErr FlowCursor<...>`（提升为 `byte_scan_vec` 并保留标量尾部兜底）；
   - `hoist_invariant(cursor, target_region: FlowRegionId) -> !CursorErr FlowCursor<...>`（校验 `NestingTree` 自由变量合法性与压力上限）；
   - `apply_rule_subset(cursor, pkg: RulePkgId, solver: %c fn(*FlowGraph<>, FlowRegionId, RulePkgId) -> ![FlowErr, BudgetErr] bool) -> ![CursorErr, FlowErr, BudgetErr] FlowCursor<...> where c: Type.vars.Closure`。
3. **严格失效规则**：
   - 任何 `Action` 提交都会递增 `graph.epoch`；
   - 旧游标若未经 `CursorForwardMap.forward(old)` 转发便再次传给任意 `Inspection` 或 `Action`，立刻返回 `error CursorErr.StaleCursor`，彻底杜绝悬挂节点句柄与误改写。

### 8.2 `MimIR` 风格强类型第三方方言协议（`luna_flow_ir.dialect`）

借鉴 POPL '25 *MimIR*，第三方生态包无需修改编译器源码、无需 TableGen，直接用纯 Flurry 注册强类型方言操作族并接入 `FlowOpKind.dialect_ext`：

```flurry
use ids.{DialectOpId, FlowNodeId}
use luna_base.{Digest128, PurityTier, SymId}
use luna_pipeline.ids.DialectId;
use luna_pool.TypeId;
use std.prelude.*;

pub struct DialectOpSpec {
    pub op_id: DialectOpId,
    pub name: SymId,
    pub max_purity: PurityTier,           -- 内核强制单调性：实参/子区域纯度不得低于此契约违背上界
    pub reads_state: bool,
    pub writes_state: bool,
    pub may_trap: bool,
    pub is_commutative: bool,
    pub min_val_inputs: u16,
    pub max_val_inputs: u16,
    pub val_outputs: u16,
    pub spec_digest: Digest128,
}

derive Clone, Copy, Eq, Debug for DialectOpSpec;

-- 第三方方言注册接口（每个自定义 Op 必须提供类型核验与向核心 FlowIR 的基准降码契约）
pub trait FlowDialect {
    fn dialect_name(*self) -> str;
    fn dialect_abi_hash(*self) -> Digest128;
    fn op_specs(*self) -> Slice<DialectOpSpec>;

    fn verify_op_types(
        *self,
        op_id: DialectOpId,
        in_tys: Slice<TypeId>,
        out_tys: Slice<TypeId>,
    ) -> !errors.FlowErr void;

    -- 基准降码契约：在进入不认识该方言的通用后端（如 TPDE / llvm.oracle）前必能无损降回核心 FlowIR
    fn lower_to_core(
        *self,
        graph: *graph.FlowGraph<>,
        node: FlowNodeId,
    ) -> !errors.FlowErr void;
}
```

### 8.3 端到端用户态调度与属性挂载示例（地道 Flurry）

```flurry
-- 用户态调度库：无需修改编译器内核，用极小 TCB Cursor 编排热点字节扫描与分块
pub fn json_hot_schedule(
    root: luna_flow_ir.FlowCursor<.graph = graph>,
) -> !luna_flow_ir.CursorErr void
where
    quote graph: *luna_flow_ir.FlowGraph<>,
{
    let loop_cur? = root.find_innermost_theta()! else { return; }
    let tiled = if loop_cur.is_countable_theta()! {
        let (outer, inner) = loop_cur.tile_theta(32u32)!;
        let _ = outer;
        inner
    } else {
        loop_cur
    }
    let _ = tiled.vectorize_scan_theta(32u32)!;
}

-- 业务代码：保持高层声明式编写，零手写架构 intrinsic，由官方属性声明式挂载规则与调度
^attrs.pipeline.with_rules(json_opt_avx2)
^attrs.pipeline.schedule(json_hot_schedule)
^attrs.pipeline.profile(.max_opt)
pub fn scan_json_string_hot(input: Slice<u8>, start: usize) -> usize {
    var i = start;
    while i < input.len() {
        let b = input[i].*;
        break while b == 0x22u8 or b == 0x5Cu8 or b < 0x20u8;
        i += 1usize;
    }
    i
}
```

---

## 9. M2（与 M4 增强）逐文件实施清单与验收测试矩阵

### 9.1 逐文件实施清单

| 阶段 | 文件路径 | 动作 | 核心交付内容 |
|---|---|---|---|
| **M2** | `compiler-neo/flow_ir/{package.fl, README.md}` | 新建 | 包清单（Layer 3B，依赖 `luna_iir` + `luna_pipeline`，零 LLVM 依赖） |
| **M2** | `compiler-neo/flow_ir/src/{lib.fl, errors.fl, ids.fl}` | 新建 | 显式 `pub use`、`FlowErr`/`CursorErr` 与 6 个零 Niche `discrete_tag` 句柄 |
| **M2** | `compiler-neo/flow_ir/src/{graph.fl, views.fl, transaction.fl, display.fl}` | 新建 | 热/冷 `SoaVec` + 自描述 `ExtraSlice` + `FlowNodeView` (`StableVariantPatternView`) + `FlowTx` (`Linear`) + Lisp S-expr `FlowDisplay` |
| **M2** | `compiler-neo/flow_ir/src/{lower_iir.fl, state_split.fl}` | 新建 | 全 83 `RawIirOp` → `FlowIR` 降级与 `FnVerificationSummary` HO-DOSL 细粒度状态拆分 |
| **M2** | `compiler-neo/flow_ir/src/{inline_summary.fl, nesting_tree.fl, spl_pcsp.fl}` | 新建 | 冻结 `InlineSummary` + RVSDG `Lambda` 拼接 + `NestingTree` + $O(n)$ 活跃分析 + LOSPRE |
| **M2** | `compiler-neo/flow_ir/src/{opt_legacy.fl, dialect.fl, cursor.fl, tests.fl}` | 新建 | 收编 6 项历史优化、`FlowDialect` 协议、`Exo 2` Cursor API 与全量单测 |
| **M2** | `compiler-neo/egraph/{package.fl, README.md, src/{lib.fl, errors.fl, ids.fl, aegraph.fl, passes.fl, display.fl, tests.fl}}` | 新建 | M2 先落 `-O1` 无环 `AeGraph`、`AeGraphPass` 与 `EGraphDisplay` S-expr |
| **M2** | `compiler-neo/backend_llvm/src/` & `compiler-neo/package.fl` | 更新 | 新增 `FlowIR -> LLVM` 适配器并删除 `backend_llvm` 中被收编的 `match_dag`/`digit_chunk`/`str_match` 重复代码；注册 `flow_ir` 与 `egraph` 入工作区 DAG |
| **M4** | `compiler-neo/egraph/src/{slotted.fl, egglog_rel.fl, statewalk_dp.fl, proof_cert.fl, rule_loader.fl}` | 新建 | 补齐 `max-opt` 有界 `egglog` + `Slotted E-Graphs` + `Statewalk DP` + SMT `ProofCert` + Tier 0/1 WASM / 2 Host 规则包加载器 |

### 9.2 Stage-0 验收测试矩阵（严格 `-j 4`、零裸 `cargo`）

1. **格式与单元门禁**：
   - `timeout 600 ./target/release/luna fmt --check compiler-neo/flow_ir compiler-neo/egraph`
   - `timeout 600 ./target/release/luna test compiler-neo/flow_ir --sysroot library -j 4`
   - `timeout 600 ./target/release/luna test compiler-neo/egraph --sysroot library -j 4`
2. **必须覆盖的核心测试类别**：
   - **紧凑句柄与哨兵布局断言**：全部 10 个句柄（9 个 4B：`FlowNodeId`、`FlowRegionId`、`FlowValId`、`StateChainId`、`DialectOpId`、`NestNodeId`、`AeNodeId`、`EClassId`、`ENodeId`；1 个 2B：`SlotId`）均验证 `Type.size_of(Id) == 4/2`、`.invalid` 哨兵拒绝，且位前缀句柄验证 `Type.size_of(?FlowValId) == 4usize`。
   - **83-op 全覆盖降级测试**：每个有效的 `RawIirOp`（`0..=77` 与 `79..=83`）至少 1 个最小 fixture 验证 `IirUnit -> FlowIR` 降级、结构合法性校验与 `FlowDisplay` S-expression 往返解析稳定（含引号/反斜杠/控制字符转义）。
   - **HO-DOSL 状态拆分测试**：验证 `separated(a, b)` 双指针读写生成 2 条独立 `StateChainId`，`ReadOnly` 指针不串行化状态边，`volatile` 指针强制进 `volatile_mmio` 链且保留 P0；`osdc_drop_node` 锚定在 `unwind_drop_state` 链且不导致非 `Drop` 局部量逃逸。
   - **事务回滚与 `Linear` 拒绝测试**：`FlowTx.rollback` 精确恢复多列长度、懒列 `envs` 与原地 `undo_log` 并递增 `epoch`；遗漏 `commit`/`rollback` 的 fixture 必须被编译器线性检查拒绝；自定义受限 `Allocator` 注入 OOM 零列长错位。
   - **跨 CGU 内联与合并测试**：RVSDG `Lambda` 拼接零 Phi 修复；内联双 `DropNode` 合并为单个 `DropNode`；DR-0017 跨 `target_feature` 边界内联被拒绝；突破 `CertifiedBound` 的内联被拒绝。
   - **SPL-PCSP 与 LOSPRE 回归测试**：两遍 $O(n)$ 活跃分析与迭代数据流预言机 100% 等价；高寄存器压力循环下 LOSPRE 拒绝盲目外提（验证峰值 `LiveCount <= R_budget`）。
   - **`Exo 2` Cursor 与 `FlowDialect` 拒绝测试**：修改后复用旧 `epoch` 游标返回 `CursorErr.StaleCursor`；对存在别名依赖或 P0 副作用的循环调用 `fuse_thetas` / `hoist_invariant` 精确返回 `StateAliasing` / `PurityViolation` 并完整回滚；非法方言纯度提升被 `FlowDialect` 校验拦截。
   - **E-Graph 与 `ProofCert` 测试（M2/M4）**：`AeGraph` 无环单遍折叠与节点上限熔断；`SlottedEGraph` 槽位归一化消除 $\alpha$-等价拷贝；`Statewalk DP` 拒绝非法状态交错并遵守 `MAX_STATEWALK_WIDTH = 8` 与 `CertifiedBound`；未认证规则被拒绝进入规则池；Tier-1 WASM 沙箱超 fuel/内存精确返回 `RulePkgErr`。
   - **M2 端到端对拍门禁**：全量 `compiler-neo` 回归测试在 `IirUnit -> FlowIR -> backend_llvm` 上与旧 `IirUnit -> backend_llvm` 路径行为 100% 一致，`backend_llvm` 移除重复优化代码后显著瘦身。
