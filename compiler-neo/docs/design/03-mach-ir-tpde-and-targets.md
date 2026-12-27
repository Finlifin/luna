# 03 — `luna_mach_ir`、TPDE 极速单遍与多目标原生后端工程规格

> **定位**：将 [Proposal 0013](../../../docs/proposal/0013-pipeline-projection-and-native-compilation-stack.md) §六、§七、§九、§十落地为面向纯 Flurry 自举编译器 `compiler-neo/` 的可直接实现工程规格。
> **覆盖范围**：`luna_mach_ir`（Layer 3B）、`luna_target_x86_64`（`target_x86_64`，Layer 3C）、`luna_target_wasm`（`target_wasm`，Layer 3C）、以及 `luna_backend_llvm`（`backend_llvm`，降格为过渡与三方对拍预言机）。
> **硬性验收红线**：
> 1. **Track 1（`debug` / `-O0`）**：后 IIR 后端 + 水合链接较同机 `LLVM -O0 + ld` **快 $\ge 20\times$**；
> 2. **Track 2（`max-opt` / `-O2`/`-O3 --native-target`）**：产物运行性能较同机同 ISA `LLVM -O3 --native-target` **综合基准集平均快 $\ge 5\%$、极限热点靶场快 $\ge 20\%$**；
> 3. **零外部后端依赖**：纯 Flurry 路径 100% 零 `libLLVM`、零外部汇编器（`as`）、零 TableGen、零 ELF TLS；
> 4. **语义零分叉**：三方对拍 `TPDE == max-opt == backend_llvm` 行为 100% 等价，且所有 IR 均实现 Lisp 风格 S-expression `Display` 及上下文适配器（`AGENTS.md` §5）。

---

## 一、包拓扑、`package.fl` 无环依赖图与复用边界

### 1.1 扩展后的 Layer 3B–3C 无环包 DAG

延续 `compiler-neo/package.fl` 严格无环分层约定（目录名与 `luna_*` 包名对应关系沿用 `backend_llvm -> luna_backend_llvm`、`driver -> luna_driver` 既有惯例；下文中简称 `target_x86_64` / `target_wasm` 分别指包 `luna_target_x86_64` / `luna_target_wasm`）：

```mermaid
flowchart TD
    BASE["luna_base / luna_pool / luna_iir (Layer 0-3A)"]
    PIPE["luna_pipeline (Layer 3A: CguAtomKey / Pass DAG / CguProduct / CertifiedBound)"]
    FLOW["luna_flow_ir (Layer 3B: 唯一中端 RVSDG + NestingTree + SPL-PCSP)"]
    EG["luna_egraph (Layer 3B: ægraph / egglog + Slotted + Statewalk DP + ProofCert)"]

    MACH["luna_mach_ir (Layer 3B: SSA MachIR / TPDE 骨架 / 3-Tier RA / 调度 / 校验器)"]
    X86["luna_target_x86_64 (Layer 3C: BitVec ISA 编码 / Crocus ISel / TPDE & max-opt 发射)"]
    WASM["luna_target_wasm (Layer 3C: FlowIR 结构化直译 Wasm32 + SIMD128)"]
    LLVM["luna_backend_llvm (Layer 3C: 对拍预言机叶子 / 内化旧 256-decl 打包)"]
    HYD["luna_hydrate (Layer 3B: 三路径水合链接器)"]
    DRV["luna_driver (Layer 4: CLI / 调度 / 三方对拍驱动)"]

    BASE --> PIPE --> FLOW --> EG
    FLOW --> MACH
    EG --> MACH
    MACH --> X86
    FLOW --> WASM
    PIPE --> WASM
    PIPE --> LLVM
    FLOW --> LLVM
    PIPE --> HYD
    MACH --> HYD
    X86 --> DRV
    WASM --> DRV
    LLVM --> DRV
    HYD --> DRV
```

> **物理隔离铁律**：`luna_mach_ir`、`luna_target_x86_64`、`luna_target_wasm` 与 `luna_hydrate` **严禁依赖 `llvm_kit`**。`luna_backend_llvm` 仍是 `compiler-neo/` 中唯一允许导入 `packages/llvm_kit` 的包，便于 M5 阶段一键摘除默认主线。

### 1.2 既有 `packages/` 资产复用 vs 自建边界

| 既有包 | 复用决策 | 架构理由 |
|---|---|---|
| `soa_kit`、`index_vec`、`arena_kit` | **直接复用** | 承载 `MachFunc` 热冷 `SoaVec`、密集辅表与单函数可重置草稿竞技场 |
| `graph_kit`、`bitset`、`binary_kit`、`codec_base` | **直接复用** | 辅助图视角、紧凑寄存器位集、字节流游标与 LEB128 编解码（WASM/DWARF） |
| `target_kit`、`dwarf_kit` | **直接复用并按需增补** | `CpuFeatures`、`TargetSpec` 与紧凑 DWARF 5 行号流写入 |
| `packages/machine_code` | **不直接复用，保持教学/独立小工具定位** | 仅覆盖 6 条基础 64 位整数寄存器指令（`mov/add/sub/xor/cmp/imul`），不支持内存寻址、REX/VEX/EVEX、SSE2/AVX2/AVX-512/BMI2 与声明式 `BitVec` 规则表 |
| `packages/regalloc` | **不直接复用，保持独立线性扫描包定位** | 仅提供传统线性扫描 `Intervals`，无法承载 SSA 弦图、SPL 文法 DP、有界 `Unison` 联合求解及多寄存器类约束 |

### 1.3 各包 `package.fl` 与源码目录清单

#### A. `compiler-neo/mach_ir/package.fl`

```flurry
{-
    `luna_mach_ir`: Target-independent SSA-form MachIR, TPDE fast single-pass
    codegen skeleton, CSR pressure-aware DDG scheduler, 3-tier hybrid SSA
    register allocator (SPL-DP / Bounded Unison / SSA Chordal), independent
    linear-time post-RA verifier, and exact CertifiedBound frame layout engine.
-}
pub const PACKAGE = {
    namespace: "lang.flurry.compiler",
    name: "luna_mach_ir",
    version: "0.1.0",
    entry: "src/lib.fl",
    description: "SSA MachIR, TPDE fast skeleton, 3-tier SSA regalloc, scheduling and verifier",
    dependencies: {
        std: { namespace: "lang.flurry" },
        luna_base: { path: "../base" },
        luna_pool: { path: "../pool" },
        luna_iir: { path: "../iir" },
        luna_pipeline: { path: "../pipeline" },
        luna_flow_ir: { path: "../flow_ir" },
        luna_egraph: { path: "../egraph" },
        soa_kit: { path: "../../packages/soa_kit" },
        index_vec: { path: "../../packages/index_vec" },
        arena_kit: { path: "../../packages/arena_kit" },
        graph_kit: { path: "../../packages/graph_kit" },
        bitset: { path: "../../packages/bitset" },
        binary_kit: { path: "../../packages/binary_kit" },
        target_kit: { path: "../../packages/target_kit" },
        dwarf_kit: { path: "../../packages/dwarf_kit" },
    },
}
```

模块布局（`src/lib.fl` 严守显式 `pub use`，禁止 `pub use m.*;`）：

```text
compiler-neo/mach_ir/src/
├── lib.fl              -- 显式 pub use 公开契约汇总
├── errors.fl           -- MachErr / RegAllocErr / VerifyAllocErr / SchedErr
├── ids.fl              -- discrete_tag 零开销 niche 句柄 (VReg/PReg/MachInstId/MachBlockId/...)
├── target_iface.fl     -- TargetIsa / TargetRegInfo / MicroArchProfile 协议 trait
├── ir.fl               -- MachFunc 热冷 SoaVec + ExtraSlice + SPL 树骨架 + MachTx 线性事务
├── views.fl            -- 4B quote 绑定 StableVariantPatternView (MachInstView)
├── display.fl          -- 强制 Lisp 风格 S-expression Display + MachFuncDisplay 上下文适配器
├── abi_lowering.fl     -- Flurry 统一 ABI 降码契约 (!E T / ?T / OSDC / %c fn / dyn / BitVec / quote)
├── tpde_core.fl        -- TPDE 极速单遍通用骨架 (预扫描 / 值分配表 / 时钟驱逐 RA / Fixup)
├── ddg.fl              -- 两趟计数排序扁平 CSR DDG (集成 HO-DOSL 稀疏内存边)
├── sched_pre.fl        -- CC '22 图归约 + 寄存器压力感知 Pre-RA 调度器
├── sched_post.fl       -- 微架构端口保留表 Post-RA 调度器 (宏融合 / 循环对齐 / uOp 缓存)
├── ra_split.fl         -- SPL 边界受控 SSA 活跃区间切分 (保持 SSA)
├── ra_spl_dp.fl        -- Tier A: ASPLOS '25 SPL 文法分解精确/有界 Beam DP 分配器
├── ra_unison.fl        -- Tier B: TOPLAS '19 有界 Unison 联合 RA+调度求解器
├── ra_chordal.fl       -- Tier C: SSA 弦图解耦溢出 (Loop-Aware Belady MIN) + PEO k-着色 + Parallel Copy Lowering
├── ra_verify.fl        -- 独立线性时间 regalloc2 风格事后分配合法性校验器
├── frame_layout.fl     -- 帧槽染色复用 + PLDI '22 缓存局部排布 + CertifiedBound 单调上界校验
├── ipra_summary.fl     -- 单函数物理寄存器破坏位图 + 可收缩 callee-save 补丁点摘要
└── tests.fl            -- 单元测试与属性测试 (含自定义分配器 OOM 路径与校验器反例)
```

#### B. `compiler-neo/target_x86_64/package.fl`

```flurry
pub const PACKAGE = {
    namespace: "lang.flurry.compiler",
    name: "luna_target_x86_64",
    version: "0.1.0",
    entry: "src/lib.fl",
    description: "Declarative BitVec x86_64 ISA encoder, Crocus ISel, TPDE and max-opt emitter",
    dependencies: {
        std: { namespace: "lang.flurry" },
        luna_base: { path: "../base" },
        luna_pool: { path: "../pool" },
        luna_iir: { path: "../iir" },
        luna_pipeline: { path: "../pipeline" },
        luna_flow_ir: { path: "../flow_ir" },
        luna_egraph: { path: "../egraph" },
        luna_mach_ir: { path: "../mach_ir" },
        binary_kit: { path: "../../packages/binary_kit" },
        target_kit: { path: "../../packages/target_kit" },
        dwarf_kit: { path: "../../packages/dwarf_kit" },
        crypto_hash: { path: "../../packages/crypto_hash" },
    },
}
```

模块布局：

```text
compiler-neo/target_x86_64/src/
├── lib.fl              -- 显式 pub use (X86Target / X86TpdeEmitter / X86MaxOptEmitter / X86Encoder)
├── errors.fl           -- X86EncodeErr / IselErr
├── regs.fl             -- X86Gpr / X86Xmm / X86KMask / RegClass / SysV & FlurryFast & ColdCc 约定表
├── encode_prefix.fl    -- ^attrs.packed.bit: RexByte / Vex2Byte / Vex3Byte / Evex4Bytes / ModRmByte / SibByte
├── encode_scalar.fl    -- 标量 ALU / 乘除 / 位操作 (BMI1/BMI2/POPCNT/LZCNT/TZCNT) / 分支 / 原子指令编码
├── encode_simd.fl      -- SSE2 / SSSE3 / PCLMULQDQ / AVX2 / AVX-512 (F/BW/VL + k-mask) 编码
├── microarch.fl        -- MicroArchProfile (generic_x86_64 / zen4_5 / golden_cove) 端口与宏融合规则
├── tpde_x86.fl         -- Track 1: FlowIR -> x86_64 字节流 + CguProduct 极速单遍融合发射器
├── isel_rules.fl       -- Track 2: 声明式 FlowIR/E-Graph -> MachIR 指令选择规则 (含 Isaria/ACT 规则包接口)
├── crocus_verify.fl    -- Crocus 风格 SMT-LIB 规则等价验真器与 ProofCert 生成
├── emit_elf_prod.fl    -- MachFunc -> 字节流 + CompactReloc + BbLayoutEntry + DebugLineFragment -> CguProduct
└── tests.fl            -- 编码对拍测试 (对照参考字节序列) + TPDE/max-opt 端到端机器码执行测试
```

#### C. `compiler-neo/target_wasm/package.fl`

```flurry
pub const PACKAGE = {
    namespace: "lang.flurry.compiler",
    name: "luna_target_wasm",
    version: "0.1.0",
    entry: "src/lib.fl",
    description: "Structured FlowIR-to-Wasm32+SIMD128 compiler and Tier-1 plugin bootstrap backend",
    dependencies: {
        std: { namespace: "lang.flurry" },
        luna_base: { path: "../base" },
        luna_pool: { path: "../pool" },
        luna_iir: { path: "../iir" },
        luna_pipeline: { path: "../pipeline" },
        luna_flow_ir: { path: "../flow_ir" },
        binary_kit: { path: "../../packages/binary_kit" },
        codec_base: { path: "../../packages/codec_base" },
        target_kit: { path: "../../packages/target_kit" },
    },
}
```

模块布局：`lib.fl`、`errors.fl`、`opcodes.fl`（MVP + `0xFC` 饱和/批量内存 + `0xFD` SIMD128 `pattern enum`）、`sections.fl`（Type/Import/Function/Memory/Global/Export/Code/Data LEB128 编码）、`lower_rvsdg.fl`（`FlowIR` `Seq`/`Gamma`/`Theta` 1-to-1 直译为 Wasm 结构化控制流，零 Relooper）、`plugin_abi.fl`（Proposal 0002 Tier-1 沙箱线性内存 ABI 导出）、`tests.fl`。

#### D. `luna_backend_llvm` 降格策略

- **角色转换**：在 `luna_pipeline` 中降格为普通叶子 `TargetEmitter`（`DomainId.llvm_oracle`），供开发期 M1–M4 三方对拍与性能基准对比，M5 阶段移出默认构建主线。
- **256-decl 分桶下沉**：原先 `compiler-neo/iir/src/cgu.fl` 中的 `decl_idx / 256` 打包逻辑完全迁入 `compiler-neo/backend_llvm/src/legacy_bucket.fl` 作为 LLVM 适配器的内部聚合细节；`luna_iir` 与 `luna_pipeline` 始终只流通原子 CGU。
- **瘦身中端逻辑**：`emit_bits.fl`、`emit_patterns.fl`、`emit_effects.fl` 中的优化特判全部退役，由上游 `luna_flow_ir` 统一完成；`backend_llvm` 仅保留纯机械 `FlowIR/IirUnit -> llvm_kit` 翻译。

---

## 二、双轨后端总览与管线路由

在 `luna_pipeline` 的 Pass DAG 中，每个进入 `host.native` 域的原子 CGU 按其生效配置精确分流至两条物理通道，绝不让 Debug 档为 `max-opt` 的重型图数据结构付费：

```mermaid
flowchart LR
    FLOW["FlowIR (轻量规范化 / 内联完成)"] --> ROUTE{"CompileProfile & 属性路由"}
    ROUTE -->|"debug / -O0 / 快速单飞开发"| T1["Track 1: TPDE 单遍融合出码 (跳过 MachIR)"]
    ROUTE -->|"max-opt / -O2,-O3 / 精确反射"| T2["Track 2: SSA MachIR + 3-Tier RA + DDG 调度"]
    ROUTE -->|"--diff-oracle=llvm"| T3["Oracle: backend_llvm (三方对拍)"]
    T1 --> PROD["CguProduct (.flprod)"]
    T2 --> PROD
    T2 -->|"ensure_cgu_facts"| CERT["CguMetricCert + CertifiedBound"]
```

| 路由策略 | 触发条件 | 经过阶段 | 关键性能/质量指标 |
|---|---|---|---|
| **Track 1 (`TPDE`)** | `-O0` / `debug`（且未贴 `^attrs.pipeline.profile(.max_opt)`） | 轻量 `FlowIR` → 1 遍预分析 → 1 遍融合 ISel+时钟 RA+x86_64 字节编码 | **比 `LLVM -O0 + ld` 快 $\ge 20\times$**；生成代码性能距 LLVM `-O0` 在 $\pm 9\%$ 内 |
| **Track 2 (`max-opt`)** | `-O2`/`-O3` / `^attrs.pipeline.profile(.max_opt)` / `ensure_cgu_facts` 精确帧反射 | `FlowIR` + `luna_egraph` → ISel → `MachIR` → Pre-RA DDG 调度 → 3-Tier SSA RA → Post-RA 校验 → Post-RA 端口调度 → 编码 | **综合平均快 $\ge 5\%$、极限热点快 $\ge 20\%$**；严格满足 `CertifiedBound` |
| **混合单飞（Per-CGU 覆盖）** | 全局 `debug` 构建中对某热函数贴 `^attrs.pipeline.profile(.max_opt)` | 仅该原子 CGU 走 Track 2，其余数千 CGU 仍走 Track 1 | 两者遵守完全相同的 `FlurryFast` / SysV ABI，水合期无缝混链 |

---

## 三、Track 1（`debug` / `-O0`）：TPDE 单遍融合代码生成（目标 $\ge 20\times$）

借鉴 **TPDE（CGO '26, `arXiv:2505.22610`）**，并充分利用 Flurry `FlowIR` 天生结构化（无不可约循环、无任意 `goto`、零 `undef`/`poison`）的先发优势，彻底消除“构造 `MachIR` → 多遍优化 → 活跃性迭代 → 图着色 → 降码”的全部开销。

### 3.1 轻量单遍预分析（`tpde_prepass`）

输入为只读 `FlowIR`，在单次线性前序遍历中填充三张扁平表（全部挂在可 O(1) `reset()` 的三槽线程局部草稿 Arena 中，复用堆容量，零逐节点堆分配）：

```flurry
use luna_base.{ExtraSlice, ItemRelSpan}
use std.mem.{AllocErr, Allocator, DecideAllocErr, DefaultAllocator, deliver_alloc}
use std.prelude.*;

^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
pub enum TpdeAssignKind {
    unassigned = 0,       -- 尚未物化（死值或尚未求值）
    fixed_stack = 1,      -- 逃逸局部变量 / >16B 聚合 / DropFrame 固定栈槽
    evictable_reg = 2,    -- 常规标量/指针/SIMD 值，可随时被时钟手驱逐至栈槽
    remat_const = 3,      -- 零溢出代价的立即数或符号地址（可按需重物质化）
    fixed_preg = 4,       -- 入口参数或特殊 ABI 绑定物理寄存器
}

derive Clone, Copy, Eq, Debug for TpdeAssignKind;

^attrs.packed.bit
pub struct TpdeSlotFlags {
    pub dirty_vs_stack: bool,
    pub live_across_loop: bool,
    pub locked: bool,
    pub _reserved: BitVec<5>,
}

derive Clone, Copy for TpdeSlotFlags;

impl Eq for TpdeSlotFlags {
    fn eq(*self, other: *Self) -> bool = self.*'bitvec.as(u8) == other.*'bitvec.as(u8);
}

-- 仅 16 字节/值，自然对齐零填充平铺于线程局部 Vec<TpdeValueSlot>，全函数一次连续分配；
-- 复用 §4.1 的 1B discrete_tag 句柄 `?PReg`（零开销 niche，杜绝 0xFF 魔法哨兵）
pub struct TpdeValueSlot {
    pub ref_count: u32,          -- 剩余未消费使用次数；归零时立即无条件释放物理寄存器！
    pub stack_off: i32,          -- 相对 rbp 的有符号帧偏移（0 表示尚未懒分配栈槽）
    pub kind: TpdeAssignKind,    -- 1B
    pub reg_class: u8,           -- 0=GPR64, 1=XMM128, 2=YMM256, 3=ZMM512, 4=KMask
    pub preg_lo: ?PReg,          -- 1B（高 3 位 niche 表达 null）
    pub preg_hi: ?PReg,          -- 1B（用于 128-bit 标量 / 16B 寄存器对 / !E T 聚合）
    pub part_count: u8,          -- 1 或 2（>16B 直接走 fixed_stack）
    pub flags: TpdeSlotFlags,    -- 1B 位域标志
    pub _pad: u16,
}

derive Clone, Copy, Eq, Debug for TpdeValueSlot;
```

**预分析四大零迭代红利**：
1. **零 CFG 排序**：`FlowIR` 的 `Seq`/`Gamma`/`Theta` 已经天然按结构化 RPO 排列，直接生成线性 `TpdeBlockPlan` 表（记录每个区域的入口偏移、回边目标与循环深度 `loop_depth: u16`）。
2. **精确引用计数 `ref_count`**：单趟扫描操作数累加每个 `FlowValId` 的使用次数；对于跨 `Theta` 循环体仍被循环头/后续迭代消费的值，在 `Theta` 出口点额外叠加一次哨兵引用，确保循环体内部不会提前回收该值（同时将其固定或懒分配至稳定栈槽，彻底避免在循环回边上做复杂寄存器重排）。
3. **固定槽预先定址**：仅对取址局部量、大聚合（`> 16B`）、`DropNode`（32B）与 `DropFrame` 在预分析阶段即分配固定 `rbp - offset`；普通 SSA 临时值的溢出槽严格**懒分配**（仅当被时钟手实际驱逐时才从 `frame_cursor` 切出并复用已释放槽）。
4. **零开销单趟重置**：每个线程持有一个复用的 `TpdeScratch`，函数编译完毕仅将游标归零，单函数零 `malloc`/`free`！

### 3.2 单遍融合代码生成与时钟驱逐快速分配器

```flurry
-- 借用期间持有物理寄存器的线性质押：必须在指令编码结束时释放或显式移交
pub struct TpdeValRef {
    pub val_idx: u32,
    pub preg_lo: PReg,
    pub preg_hi: ?PReg,
    pub locked_mask_gpr: u16,
    pub locked_mask_xmm: u16,
}

impl Linear for TpdeValRef {}

pub struct TpdeClockRa {
    pub gpr_allocable: u16,     -- SysV/FlurryFast 可用 GPR 掩码（排除 rsp/rbp 与当前锁定集合）
    pub gpr_used: u16,          -- 当前已占用物理寄存器掩码
    pub gpr_locked: u16,        -- 当前指令正在使用的操作数寄存器（严禁驱逐！）
    pub gpr_owner: Array<u32, 16usize>,
    pub gpr_hand: u8,           -- 时钟驱逐指针 (0..15)
    pub xmm_allocable: u16,
    pub xmm_used: u16,
    pub xmm_locked: u16,
    pub xmm_owner: Array<u32, 16usize>,
    pub xmm_hand: u8,
    pub dirty_callee_saved: u16, -- 记录实际碰过的 callee-saved 寄存器，尾声精准回填 push/pop！
}
```

**融合循环四步机制**：
1. **懒物化（Lazy Materialization）**：
   - `lit_u64`/`lit_bool`/`static_addr`/`fn_ref` 写入 `TpdeValueSlot { kind: .remat_const }` 时 **发射 0 字节机器码**；
   - `add(base, lit_i32)` / `ptr_field(base, off)` 优先折叠进 `X86MemAddr { base, index, scale, disp }`，直到真正需要寄存器操作数（如跨分支汇合或指令不支持 imm64）才物化。
2. **时钟驱逐（Clock-Eviction）分配**：
   - 分配新寄存器时在 `BitVec<16>` 上计算 `free = allocable and (not used)`（单条 `tzcnt` 1 周期命中）；
   - 无空闲寄存器时推进 `hand = (hand + 1u8) % 16u8`，跳过 `locked` 与不可分配位；选中受害者 `v` 后：
     * 若 `v.kind == .remat_const` 或 `not v.flags.dirty_vs_stack`：直接丢弃寄存器映射（**0 条 store 指令**）；
     * 否则若 `v.stack_off == 0i32` 则懒分配 8B/16B 帧槽，发射 1 条 `mov [rbp - off], reg` 并清除 `dirty_vs_stack`。
   - 操作数消费完毕调用 `release_val_ref(ref)`：解开 `locked` 掩码，若 `slot.ref_count == 0` 立即归还物理寄存器并回收其懒溢出槽。
3. **前向分支补丁与 `Theta`/`Gamma` 边复制**：
   - 遇到未到达的目标块，发射定长 `jmp rel32`（5B，`0xE9`）或 `jcc rel32`（6B，`0x0F 0x8x`），并把 `TpdeFixup { code_off, target_block }` 压入扁平 `fixups: Vec<TpdeFixup>`；目标块落点时一次性按链表原地回填 32 位相对偏移；
   - `Gamma` 汇合与 `Theta` 回边在 `debug` 档将块参数直接落入各自的统一栈槽（或在寄存器充足时走 `r11`/`xmm15` 破环并行复制），零复杂 Phi 解构开销；
   - 函数序言预留定长 `sub rsp, imm32` 占位（7B），待函数体全量发射完知晓精确 `frame_bytes` 与 `dirty_callee_saved` 后原地回填序言与尾声（省去二次扫描！）。
4. **零往返直出 `CguProduct`**：
   - 字节直接写入 `code_buf: Vec<u8>`，同步在每个源码行变化点追加紧凑 `DebugLineDelta` 并在符号引用点追加 `CompactReloc`，循环结束立即封箱为 `ProductPayload.native_sections`，零汇编文本、零 `.o` 编码/反解析。

### 3.3 达成相对 `LLVM -O0 + ld` $\ge 20\times$ 的结构化量化账本

| 耗时来源 | `LLVM -O0 + ld`（基线 = 1.00） | Flurry Track 1 (`TPDE` + `Wild` 水合) | 加速归因 |
|---|---|---|---|
| 中端至后端 IR 序列化 / LLVM C-API 构图 | ~22% | **0%** | 直接消费内存 `FlowIR` SoA，零 LLVM Module/Value 构造 |
| 后端指令选择 + RA + 机器码发射 | ~48% | **~2.2%** | TPDE 单遍融合出码（论文实测单线程 8–24×）+ 原子 CGU 全核无锁并行 |
| `.o` 写入磁盘 + `ld` 全量反解析与重定位 | ~30% | **~0.8%（冷）/ ~0.05%（热）** | 零 `.o` 往返 `mmap` `CguProduct` + `Wild` 毫秒级原地热补丁 |
| **综合端到端（后 IIR + 链接）** | **100%** | **~3.0%（冷 $\ge 33\times$）/ ~0.3%（热 $\ge 300\times$）** | 留足工程安全余量，稳定打穿 $\ge 20\times$ 红线 |

---

## 四、Track 2（`max-opt`）：全程 SSA 的扁平 DOD `MachIR` 架构

### 4.1 `discrete_tag` 紧凑密集句柄体系（`luna_mach_ir/src/ids.fl`）

严格遵循 `flurry-dod-programming` §1 与三路 pattern variant 规范：所有密集表句柄使用 `invalid: 0xFFFF_FFFF, at: 0..0xFFFF_FFFF`（4B 紧凑哨兵编码，热 SoA 列直接存 `Id` 并以 `.invalid` 表示空缺），多变体位标签联合体（`PReg` 1B、`PhysLoc` 4B）保留位模式零开销 niche（`Type.size_of(?PReg) == 1`、`Type.size_of(?PhysLoc) == 4`），绝不向任何公开 API 泄露裸 `u32` 下标或裸 `-1`/`u32.MAX` 魔数：

```flurry
use builtin.fmt.{ByteWriter, Debug}
use std.hash.{Hash, Hasher}
use std.prelude.*;
use std.sync.{Send, Sync}

-- 虚拟寄存器：4B 密集句柄（0..0xFFFF_FFFF，invalid 哨兵为 0xFFFF_FFFF）
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum VReg {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

derive Clone, Copy for VReg;

impl Eq for VReg {
    fn eq(*self, other: *Self) -> bool = self.*.raw_u32() == other.*.raw_u32();
}

impl VReg {
    pub pure fn new(raw: u32) -> ?Self {
        return null while raw == u32.MAX;
        Self.at(raw)
    }
    pub pure fn is_valid(self) -> bool = not (self matches .invalid);
    pub pure fn is_invalid(self) -> bool = self matches .invalid;
    pub pure fn raw_u32(self) -> u32 = self'bitvec.as(u32);
    pub pure fn index(self) -> usize = self'bitvec.as(usize);
}

-- 物理寄存器：1B 紧凑编码 [bank: 3 | hw_index: 5]；bank = 0b111 留作 ?PReg 的 1B niche！
-- bank 0 = GPR(0..31), 1 = VEC(XMM/YMM/ZMM 0..31), 2 = KMASK(k0..k7), 3 = FLAGS(rflags)
^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
pub enum PReg {
    gpr: 0b000 (hw: BitVec<5>),
    vec: 0b001 (hw: BitVec<5>),
    kmask: 0b010 (hw: BitVec<5>),
    flags: 0b011 (hw: BitVec<5>),
}

derive Clone, Copy for PReg;

impl Eq for PReg {
    fn eq(*self, other: *Self) -> bool = self.*.raw_u8() == other.*.raw_u8();
}

impl PReg {
    pub pure fn raw_u8(self) -> u8 = self'bitvec.as(u8);
    pub pure fn hw_index(self) -> u8 = self'bitvec[0..5].as(u8);
    pub pure fn bank_bits(self) -> u8 = self'bitvec[5..8].as(u8);
}

-- 共享 DenseU32 + 幻影标签，零样板派生互不兼容的指令/块/槽/SPL 节点句柄（4B 紧凑哨兵布局）
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
enum MachDenseU32 {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

derive Clone, Copy for MachDenseU32;

pub struct MachId where Tag {
    raw: MachDenseU32,
}

derive Clone, Copy for MachId<Tag> where Tag;

pub struct MachInstTag {}
pub struct MachBlockTag {}
pub struct StackSlotTag {}
pub struct SplNodeTag {}
pub struct MachSymTag {}

pub typealias MachInstId = MachId<MachInstTag>;
pub typealias MachBlockId = MachId<MachBlockTag>;
pub typealias StackSlotId = MachId<StackSlotTag>;
pub typealias SplNodeId = MachId<SplNodeTag>;
pub typealias MachSymId = MachId<MachSymTag>;

impl MachId<Tag> where Tag {
    pub const INVALID: Self = Self { raw: .invalid };

    pub pure fn invalid() -> Self = Self { raw: .invalid };

    pub pure fn is_valid(self) -> bool = not (self.raw matches .invalid);

    pub pure fn is_invalid(self) -> bool = self.raw matches .invalid;

    pub pure fn new(raw: u32) -> ?Self {
        return null while raw == u32.MAX;
        Self { raw: MachDenseU32.at(raw) }
    }

    pub pure fn raw_u32(self) -> u32 = self.raw'bitvec.as(u32);
    pub pure fn index(self) -> usize = self.raw'bitvec.as(usize);
}
```

### 4.2 热冷分离 `SoaVec` 存储、SSA 块参数、SPL 继承树与 `Linear` 事务

`MachIR` 在**整个指令选择、Pre-RA 调度、活跃区间分裂与 3-Tier 寄存器着色期间 100% 保持严格 SSA 形态**（块入口携带显式 `MachBlockParam`，仅在着色完全通过事后校验后的最后一步执行 Parallel Copy Lowering 退出 SSA）：

```flurry
use luna_base.{Digest256, ExtraSlice, ItemRelSpan}
use soa_kit.SoaVec;
use std.mem.{AllocErr, Allocator, DecideAllocErr, DefaultAllocator, deliver_alloc}
use std.prelude.*;

^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
pub enum RegClass {
    gpr64 = 0,
    gpr32 = 1,
    vec128 = 2,
    vec256 = 3,
    vec512 = 4,
    kmask = 5,
    flags = 6,
}

derive Clone, Copy, Eq, Debug for RegClass;

^attrs.packed.bit
pub struct MachInstFlags {
    pub is_call: bool,
    pub is_terminator: bool,
    pub is_copy: bool,
    pub is_remat: bool,
    pub is_cold: bool,
    pub has_mem_read: bool,
    pub has_mem_write: bool,
    pub has_side_effect: bool,
    pub is_two_addr: bool,          -- x86 目的操作数与首源操作数共享寄存器约束
    pub is_commutable: bool,        -- 分配器/调度器可安全交换两源操作数（如 add/imul/vpmaxub）
    pub is_macro_fusible: bool,     -- 候选宏融合首指令（cmp/test/add/sub）
    pub _reserved: BitVec<5>,
}

derive Clone, Copy for MachInstFlags;

impl Eq for MachInstFlags {
    fn eq(*self, other: *Self) -> bool = self.*'bitvec.as(u16) == other.*'bitvec.as(u16);
}

-- 8 字节紧凑操作数编码：同时表达 SSA 虚拟寄存器、固定物理寄存器约束、tied 约束、内存与符号
^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
pub enum OperandRole {
    use_vreg = 0,          -- payload = VReg
    def_vreg = 1,          -- payload = VReg
    early_def_vreg = 2,    -- 早写破坏（与所有输入干涉）
    tied_use_vreg = 3,     -- 绑定到第 aux_u8 号 def（x86 二地址指令）
    fixed_use = 4,         -- payload = VReg, aux_u8 = PReg
    fixed_def = 5,         -- payload = VReg, aux_u8 = PReg
    clobber_preg = 6,      -- aux_u8 = PReg（调用/指令隐式破坏）
    imm32 = 7,             -- payload = i32 比特
    imm64_idx = 8,         -- payload = imm64_pool 索引
    mem_slot = 9,          -- payload = StackSlotId, aux_u16 = 偏移
    block_target = 10,     -- payload = MachBlockId
    sym_ref = 11,          -- payload = MachSymId
}

derive Clone, Copy, Eq, Debug for OperandRole;

-- 自然对齐零填充 8B 内存操作数（非线协议结构，不加 packed.byte 以保持 4B 自然对齐）
pub struct MachOperand {
    pub role: OperandRole,
    pub reg_class: RegClass,
    pub aux_u8: u8,          -- 固定 PReg 或 tied def 槽号
    pub flags: u8,           -- bit0: is_kill（最后使用）, bit1: is_dead_def
    pub payload: u32,
}

derive Clone, Copy, Eq, Debug for MachOperand;

-- 热区行：扫描/调度/着色仅触碰此 SoaVec（16B/指令，零冷调试信息污染）
pub struct MachInstHotRow {
    pub opcode: u16,            -- 目标 ISA 操作码（target_x86_64.X86InstTag 或伪指令）
    pub flags: MachInstFlags,   -- 2B
    pub sched_class: u16,       -- 微架构调度类索引
    pub mem_chain: u16,         -- 继承自 FlowIR 的 HO-DOSL 独立内存状态链 ID（0 = 无内存）
    pub operands: ExtraSlice,   -- 8B，指向 MachFunc.operands 扁平池
}

derive Clone, Copy, Eq, Debug, SoaRecord for MachInstHotRow;

-- 从 FlowIR 无损继承的 SPL 文法树节点（驱动 Tier A SPL-DP 与循环感知溢出）
pub enum SplKind {
    leaf_block(MachBlockId),
    seq_pair { first: SplNodeId, second: SplNodeId },
    gamma_branch { header: MachBlockId, arms: ExtraSlice, merge: ?MachBlockId },
    theta_loop { header: MachBlockId, body: SplNodeId, exit: MachBlockId, trip_hint: u32 },
    early_exit { block: MachBlockId, is_error_ret: bool },
}

derive Clone, Copy, Eq, Debug for SplKind;

-- 拥有型 DOD 容器不实现 AsCell；按独立缓冲区暴露 spec fn 视图以保护跨追加借用
pub struct MachFunc
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    pub name: luna_base.SymId,
    pub call_conv: luna_iir.CallConv,
    pub certified_max_frame: ?u32 = null,   -- CertifiedBound 单调上界硬锁
    pub ssa_valid: bool = true,             -- 着色完成后经 Parallel Copy Lowering 置 false

    hot: SoaVec<MachInstHotRow, .A = A, .allocator = allocator>,
    operands: Vec<MachOperand, .A = A, .allocator = allocator>,
    vreg_classes: Vec<RegClass, .A = A, .allocator = allocator>,
    vreg_def_inst: Vec<?MachInstId, .A = A, .allocator = allocator>,
    -- 着色结果（并行于 VReg；未着色前为 0B 懒列）
    vreg_assigned: Vec<?PReg, .A = A, .allocator = allocator>,
    vreg_spill_slot: Vec<?StackSlotId, .A = A, .allocator = allocator>,

    blocks: Vec<MachBlock, .A = A, .allocator = allocator>,
    block_insts: Vec<MachInstId, .A = A, .allocator = allocator>,
    block_params: Vec<VReg, .A = A, .allocator = allocator>,
    edge_args: Vec<VReg, .A = A, .allocator = allocator>,
    spl_nodes: Vec<SplKind, .A = A, .allocator = allocator>,
    spl_root: ?SplNodeId = null,

    imm64_pool: Vec<u64, .A = A, .allocator = allocator>,
    stack_slots: Vec<StackSlotDesc, .A = A, .allocator = allocator>,
    -- 冷区：源码行号与 ProofCert 剥离出热扫描路径
    debug_spans: Vec<ItemRelSpan, .A = A, .allocator = allocator>,
}

pub enum MachErr {
    InstIndexOverflow,
    MalformedOperandSlice,
    FrameBoundExceeded { actual: u32, limit: u32 },
    UnsupportedTargetOp,
}

derive Clone, Copy, Eq, Debug for MachErr;

pub enum VerifyAllocErr {
    UseValueMismatch,
    FixedConstraintViolated,
    EarlyClobberOverlap,
    TiedOperandDiverged,
    ClobberedLiveReg,
    CalleeSavedNotRestored,
}

derive Clone, Copy, Eq, Debug for VerifyAllocErr;

impl MachFunc<.A = A, .allocator = alloc>
where
    A :- Allocator,
    quote alloc: lift *A,
{
    pub spec fn hot_view(*self) -> MemoryView = self.hot.buffer();
    pub spec fn debug_view(*self) -> MemoryView = self.debug_spans.buffer();

    pub fn opcodes(*self) -> &self.hot_view() Slice<u16> = self.hot.col(.opcode);

    pub fn try_push_inst(*self, row: MachInstHotRow, span: ItemRelSpan) -> ![AllocErr, MachErr] MachInstId
    where
        outcomes
            modify(self, A.as(Allocator).alloc_state_view(alloc))
                and kill(self.hot_view(), self.debug_view())
                and read(.heap)
                and write(.heap)
                and kill(.heap)
                and system(),
    {
        let idx = self.hot.len();
        let id? = MachInstId.new(idx.as(u32)) else { return error MachErr.InstIndexOverflow; }
        -- 多列原子追加：先预留两列再写入，确保中途 AllocErr 绝不导致列长脱节
        self.hot.try_reserve(1usize)!;
        self.debug_spans.try_reserve(1usize)!;
        self.hot.try_push(row)!;
        self.debug_spans.try_push(span)!;
        id
    }

    pub fn push_inst(*self, row: MachInstHotRow, span: ItemRelSpan) -> !DecideAllocErr(alloc) !MachErr MachInstId
    where
        outcomes
            modify(self, A.as(Allocator).alloc_state_view(alloc))
                and kill(self.hot_view(), self.debug_view())
                and read(.heap)
                and write(.heap)
                and kill(.heap)
                and system(),
    {
        luna_base.deliver_domain_alloc<alloc>(MachErr, self.try_push_inst(row, span))
    }
}
```

**`MachFunc` 的四条 DOD 不变量**：
1. **具名 `spec fn` 视图与最小 `kill`**：暴露 `hot_view(*self)`、`operands_view(*self)`、`blocks_view(*self)`、`debug_view(*self)`；修改 `vreg_assigned` 或冷区 `debug_spans` 的函数在 `outcomes` 中**绝不 `kill(self.hot_view())`**，让调度/着色扫描持有的切片跨写回静态保持有效。
2. **`StableVariantPatternView`**：提供 4B `quote` 绑定句柄 `MachInstView<.func = func> { id: MachInstId }`，将底层 `opcode` 折叠为 `.alu` / `.simd` / `.branch` / `.call` / `.copy` / `.mem` / `.osdc_barrier` / `.invalid` 逻辑视图供通用 pass（DCE、RA、校验器、Display）零重复边界检查地 `match`。
3. **`Linear` 投机事务 `MachTx`**：供指令选择试探与 Tier B 有界 `Unison` 改写使用——保存热/冷列长度 `Copy` 快照 `Mark` 与最小 `undo_log`，`impl Linear for MachTx` 在编译期强制调用 `commit()` 或 `rollback()`，彻底消除半更新坏 IR。
4. **`DecideAllocErr` 双轨构造**：所有追加/扩容 API 内部实现 `try_* -> !AllocErr T`，公开入口经 `deliver_alloc<alloc>` 暴露 `!DecideAllocErr(alloc) T`。

### 4.3 扁平 CSR 数据依赖图（`MachDdg`, `luna_mach_ir/src/ddg.fl`）

沿用 `verify/src/cfg.fl` 的两趟计数排序 CSR 构造范式（全程仅 2 次连续分配，零邻接表指针追踪）：

```flurry
^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
pub enum DepKind {
    data_true = 0,       -- SSA RAW 真数据依赖
    anti_war = 1,        -- Post-RA 物理寄存器反依赖
    output_waw = 2,      -- Post-RA 物理寄存器输出依赖
    ho_dosl_mem = 3,     -- 同 mem_chain 内存顺序依赖（跨链由 HO-DOSL 证明 separated，0 边！）
    effect_barrier = 4,  -- OSDC/volatile/call 屏障边
    macro_fuse = 5,      -- 软零延迟偏好边：鼓励调度器将 cmp+jcc 紧邻排放
}

derive Clone, Copy, Eq, Debug for DepKind;

-- 自然对齐零填充 8B 内存边（保持 2B 自然对齐，避免 packed.byte 字段取址受限）
pub struct DdgEdge {
    pub to_local: u16,   -- 基本块/超块内指令相对序号（单块超 65535 指令自动切窗）
    pub latency: u16,    -- 微架构发射到结果就绪周期数
    pub kind: DepKind,
    pub weight: u8,      -- 压力/融合偏好权重
    pub _pad: u16,
}

derive Clone, Copy, Eq, Debug for DdgEdge;

pub struct MachDdg
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    pub node_count: usize,
    offsets: Vec<u32, .A = A, .allocator = allocator>,
    edges: Vec<DdgEdge, .A = A, .allocator = allocator>,
    in_degree: Vec<u16, .A = A, .allocator = allocator>,
    height: Vec<u16, .A = A, .allocator = allocator>,  -- 关键路径高度（逆拓扑线性一趟算出）
}
```

### 4.4 强制 Lisp 风格 S-Expression `Display` 与上下文适配器（`AGENTS.md` §5）

每一层 IR 必须提供稳定、括号结构严谨、字符串正确转义、可直接被编辑器 Lisp formatter 排版的 `Display` 实现。`MachFunc` 依赖外部 `StringPool` 与 `TargetRegInfo` 才能展开符号名和目标助记符，因此提供携带上下文的 `MachFuncDisplay` 适配器：

```flurry
use builtin.fmt.{ByteWriter, Display}
use luna_base.StringPool;
use std.prelude.*;

pub struct MachFuncDisplay
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    pub func: *MachFunc<.A = A, .allocator = allocator>,
    pub strings: *StringPool<>,
    pub isa_mnemonic: fn(u16) -> str,
    pub show_spl: bool = true,
    pub show_spans: bool = false,
}

impl Display for MachFuncDisplay<.A = A, .allocator = alloc>
where
    A :- Allocator,
    quote alloc: lift *A,
{
    fn fmt(*self, output: *W, comptime .format: str = "") -> !W.Err void
    where
        W :- ByteWriter,
    {
        write_mach_func_sexpr(self, output)
    }
}
```

**规范 S-Expression 输出样例**（可由标准 Lisp 格式化器直接排版，符号名按双引号与 `\"`/`\\` 转义，顺序完全确定）：

```lisp
(mach-func (name "_FL3FP4_demoM4_utf8N8_scan_hotG0_H9f1a...")
  (cc flurry_fast)
  (ssa true)
  (certified-max-frame 128)
  (stack-frame
    (slot s0 (size 32) (align 8) (kind osdc_drop_node) (rbp-off -32))
    (slot s1 (size 16) (align 16) (kind spill) (rbp-off -48)))
  (spl
    (seq
      (leaf b0)
      (theta (header b1) (trip-hint 64)
        (body (gamma (header b1) (arms b2 b3) (merge b4)))
        (exit b5))))
  (block b0 (params (v0 gpr64 (fixed rdi)) (v1 gpr64 (fixed rsi)))
    (inst i0 (op x86.vmovdqu_ym) (chain 1)
      (defs (v2 vec256 (alloc ymm0)))
      (uses (v0 gpr64 (alloc rdi)) (imm32 0)))
    (inst i1 (op x86.jmp) (terminator)
      (targets (b1 (args v0 v1 v2)))))
  (block b1 (params (v3 gpr64 (alloc rdi)) (v4 gpr64 (alloc rsi)) (v5 vec256 (alloc ymm0)))
    (inst i2 (op x86.vpmaxub_yrm) (chain 1) (commutable)
      (defs (v6 vec256 (alloc ymm1)))
      (uses (v5 vec256 (alloc ymm0)) (v3 gpr64 (alloc rdi))))
    (inst i3 (op x86.vpshufb_yrr)
      (defs (v7 vec256 (alloc ymm2)))
      (uses (v6 vec256 (alloc ymm1)) (v5 vec256 (alloc ymm0))))))
```

---

## 五、声明式 `BitVec` + `pattern enum` ISA 编码器与 `Crocus` SMT 验真

### 5.1 零 TableGen 的 `target_x86_64` 字节编码器

彻底抛弃 LLVM 动辄数十万行的 TableGen 描述与 C++ 宏。利用 Flurry 原生的 `^attrs.packed.bit`、`^attrs.layout.discrete_tag`、`BitVec<N>`、`++` 拼接与 `[lo..hi]` 位切片，编码规范**即**可编译、可 SMT 验真的单一事实源：

```flurry
use std.prelude.*;

-- 物理 4-bit 通用寄存器编码（0..15），直接拆分为 [ext: 1 | low3: 3]
^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
pub enum X86Gpr {
    rax = 0, rcx = 1, rdx = 2, rbx = 3,
    rsp = 4, rbp = 5, rsi = 6, rdi = 7,
    r8  = 8, r9  = 9, r10 = 10, r11 = 11,
    r12 = 12, r13 = 13, r14 = 14, r15 = 15,
}

derive Clone, Copy, Eq, Debug for X86Gpr;

impl X86Gpr {
    pub pure fn low3(self) -> BitVec<3> = self'bitvec[0..3];
    pub pure fn hi1(self) -> BitVec<1> = self'bitvec[3..4];
}

-- 5-bit 向量寄存器编码（0..32，覆盖 SSE2/AVX2 0..15 及 AVX-512 zmm0..zmm31，0xFF 为 invalid 哨兵）
^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
pub enum X86VecReg {
    invalid: 0xFF,
    at: 0..32,
}

derive Clone, Copy, Eq, Debug for X86VecReg;

impl X86VecReg {
    pub pure fn low3(self) -> BitVec<3> = self'bitvec[0..3];
    pub pure fn bit3(self) -> BitVec<1> = self'bitvec[3..4];
    pub pure fn bit4(self) -> BitVec<1> = self'bitvec[4..5];
}

-- LSB-first 严格对齐 x86-64 Intel SDM Vol.2 位布局
^attrs.packed.bit
pub struct RexByte {
    pub b: BitVec<1>,        -- bit 0: ModRM.rm / SIB.base / opcode reg 扩展
    pub x: BitVec<1>,        -- bit 1: SIB.index 扩展
    pub r: BitVec<1>,        -- bit 2: ModRM.reg 扩展
    pub w: BitVec<1>,        -- bit 3: 64-bit 操作数宽度
    pub fixed: BitVec<4>,    -- bits 4..8: 恒为 0b0100
}

^attrs.packed.bit
pub struct ModRmByte {
    pub rm: BitVec<3>,       -- bits 0..3
    pub reg: BitVec<3>,      -- bits 3..6
    pub mode: BitVec<2>,     -- bits 6..8 (0b00=mem, 0b01=disp8, 0b10=disp32, 0b11=reg)
}

^attrs.packed.bit
pub struct SibByte {
    pub base: BitVec<3>,     -- bits 0..3
    pub index: BitVec<3>,    -- bits 3..6
    pub scale: BitVec<2>,    -- bits 6..8 (0=1x, 1=2x, 2=4x, 3=8x)
}

-- 3-byte VEX 前缀载荷（0xC4 + p1 + p2），覆盖 AVX2 / BMI2 (pext/pdep/shlx) / FMA3
^attrs.packed.bit
pub struct Vex3Byte1 {
    pub mmmmm: BitVec<5>,    -- 1=0F, 2=0F38, 3=0F3A
    pub b_inv: BitVec<1>,    -- ~B
    pub x_inv: BitVec<1>,    -- ~X
    pub r_inv: BitVec<1>,    -- ~R
}

^attrs.packed.bit
pub struct Vex3Byte2 {
    pub pp: BitVec<2>,       -- 0=none, 1=66, 2=F3, 3=F2
    pub l: BitVec<1>,        -- 0=128b(XMM), 1=256b(YMM)
    pub vvvv_inv: BitVec<4>, -- ~ndds
    pub w: BitVec<1>,
}

-- 4-byte EVEX 前缀（0x62 + p0 + p1 + p2），覆盖 AVX-512 F/BW/VL 与 k0..k7 掩码操作
^attrs.packed.bit
pub struct EvexP0 {
    pub mm: BitVec<2>,       -- 1=0F, 2=0F38, 3=0F3A
    pub zero_bits: BitVec<2>, -- 恒为 0b00
    pub r_prime_inv: BitVec<1>, -- ~R' (reg[4])
    pub b_inv: BitVec<1>,
    pub x_inv: BitVec<1>,
    pub r_inv: BitVec<1>,
}

^attrs.packed.bit
pub struct EvexP1 {
    pub pp: BitVec<2>,
    pub one_bit: BitVec<1>,  -- 恒为 0b1
    pub vvvv_inv: BitVec<4>,
    pub w: BitVec<1>,
}

^attrs.packed.bit
pub struct EvexP2 {
    pub aaa: BitVec<3>,      -- k0..k7 写入掩码寄存器
    pub v_prime_inv: BitVec<1>, -- ~V' (ndds[4])
    pub broadcast: BitVec<1>, -- b: 广播 / 舍入控制
    pub l_bits: BitVec<2>,   -- 00=128b, 01=256b, 10=512b
    pub z_mask: BitVec<1>,   -- 0=merging, 1=zeroing
}

-- 编码示例：AVX2 `vpshufb ymm_dst, ymm_src1, ymm_src2` (VEX.256.66.0F38.WIG 00 /r)
pub pure fn encode_vpshufb_ymm(dst: X86VecReg, src1: X86VecReg, src2: X86VecReg) -> Array<u8, 5usize> {
    let p1 = Vex3Byte1 {
        mmmmm: 2u8'bitvec[0..5],
        b_inv: not src2.bit3(),
        x_inv: 1u8'bitvec[0..1],
        r_inv: not dst.bit3(),
    }
    let p2 = Vex3Byte2 {
        pp: 1u8'bitvec[0..2],
        l: 1u8'bitvec[0..1],
        vvvv_inv: not src1'bitvec[0..4],
        w: 0u8'bitvec[0..1],
    }
    let modrm = ModRmByte {
        rm: src2.low3(),
        reg: dst.low3(),
        mode: 3u8'bitvec[0..2],
    }
    [0xC4u8, p1'bitvec.as(u8), p2'bitvec.as(u8), 0x00u8, modrm'bitvec.as(u8)]
}
```

**一期覆盖的 x86_64 指令集全矩阵**（直接对齐 `library/std/asm/x86.fl` 与 Proposal 0007/0008）：

| 指令族 | 关键指令覆盖 | Flurry 受益场景 |
|---|---|---|
| **Baseline x86-64** | 全部 8/16/32/64 位整数 ALU、`imul`/`idiv`/`div`/`cdq`/`cqo`、`lea`、`cmovcc`、`setcc`、`movzx`/`movsx`、`bt`/`bsf`/`bsr`、`lock cmpxchg`/`xadd`/`cmpxchg16b`、`syscall`/`ud2`/`mfence`/`lfence`/`sfence`/`pause`/`rdtsc` | 常规代码、原子同步、零 libc Linux syscall、OSDC `flurry_ctx_switch` |
| **Bit Manipulation** | `popcnt`、`lzcnt`、`tzcnt`（BMI1 `blsr`/`blsi`/`bextr`）、BMI2（`pext`/`pdep`/`shlx`/`shrx`/`sarx`/`bzhi`/`mulx`） | `BitVec<N>` 切片/拼接、UTF-8 码点提取、JSON 掩码迭代、压缩索引 |
| **SSE2 / SSSE3 / PCLMUL** | 标量/128b 浮点（`addss/sd`..`ucomisd`、`cvtsi2sd`、`vmovd`/`vmovq`）、`pcmpeqb`/`pcmpgtb`/`pminub`/`pmaxub`/`pmovmskb`/`pshufb`、`pclmulqdq` | 基准 x86-64 SIMD、JSON 16B 短串、反斜杠奇偶前缀异或 |
| **AVX2** | 256b 全套字节分类与查表（`vmovdqu`/`vpmaxub`/`vpminub`/`vpsubusb`/`vpshufb`/`vpcmpeqb`/`vpmovmskb`/`vpor`/`vpand`/`vpxor`/`vpalignr`/`vpmaddubsw`） | `std.text.utf8` 三表验证、`json_kit_neo` 单表 `vpmaxub+vpshufb` 扫描 |
| **AVX-512 (F/BW/VL)** | 512b ZMM + `k0..k7` 掩码寄存器（`vpcmpeqb k, zmm, zmm`、`vmovb2m`、`vpshufb`/`vpmaxub` 零掩码尾块无越界加载、`kmovq`/`kortestq`） | 64B 单指令超宽扫描 + 无分支安全尾块处理（消除标量尾部回退） |

### 5.2 `target_wasm` 结构化编码器（Wasm32 MVP + SIMD128）

`target_wasm` **不经过 `MachIR`**，直接从 `FlowIR` RVSDG 发射合法 Wasm32 字节码：
- **1-to-1 结构化控制流直译**：`FlowIR` 的 `Seq` → 顺序指令流；`Gamma` → Wasm `if (result T) ... else ... end` 或 `br_table` 嵌套 `block`；`Theta` → `block $exit (loop $head ... br_if $head) end`。完全省去 LLVM WebAssembly 后端的 CFG Relooper/Stackifier 复杂度与冗余状态机变量。
- **Wasm Opcode `pattern enum`**：声明式覆盖 MVP（`0x00..0xC4`）、Bulk Memory（`0xFC 0x0A` `memory.copy` / `0x0B` `memory.fill`）与 **SIMD128**（`0xFD` 前缀：`v128.load`、`i8x16.swizzle`、`i8x16.eq`、`i8x16.lt_u`、`i8x16.bitmask`、`v128.and/or/xor`）。
- **Tier-1 编译器插件自举**：按照 Proposal 0002，第三方规则包与自定义 Pass 通过 `^wasm.export` 路由至 `wasm.plugin` 域，由 `target_wasm` 自举编译为无 WASI I/O 依赖的纯内存 `.wasm` 沙箱模块（导出 `__flurry_plugin_alloc`、`__flurry_plugin_run(ptr, len) -> u64`），彻底摆脱对 LLVM Wasm 后端的依赖。

### 5.3 `Crocus`（ASPLOS '24）风格 SMT 指令选择验真与 `Isaria`/`ACT` 规则包接口

- **模块化规则验真（`target_x86_64/src/crocus_verify.fl`）**：
  - 每条声明式 `IselRule` 由三元组 `(pattern_flow, guard_pred, emit_mach)` 构成；
  - 借助 Flurry 零 `undef`/零 `poison` 的纯净位向量语义，验真器把每条规则机械翻译为 SMT-LIB2 `QF_BV` 否定查询：
    $$\exists x.\; P_{\text{guard}}(x) \land \bigl(\llbracket \text{lhs}_{\text{FlowIR}} \rrbracket(x) \ne \llbracket \text{rhs}_{\text{x86\_64}} \rrbracket(x) \lor \text{trap}(\text{rhs}, x) \ne \text{trap}(\text{lhs}, x)\bigr)$$
  - `unsat` 签发不可篡改的 `ProofCert`（含规则内容哈希、目标 ISA 特性掩码与求解器摘要）并归档至 CI 门禁；`sat` 直接输出反例位向量；超时标记 `Unknown` 且禁止进入默认规则集。
- **离线向量合成接入（`Isaria` / `ACT`）**：
  - 离线合成器针对 AVX2 / AVX-512 / BMI2 生成的重写规则（如 Proposal 0008 的单表 `vpmaxub + vpshufb + vpcmpeqb + vpmovmskb` 与 UTF-8 3-LUT 电路）以标准 Tier-0 `ProofCert` 规则包形态挂载，直接由 `luna_egraph` 与 `isel_rules.fl` 统一消费。

---

## 六、3-Tier 混合 SSA 寄存器分配、事后校验与 `CertifiedBound` 门禁

### 6.1 分配前受控 SSA 活跃区间切分（`ra_split.fl`）

在进入三档分配前，在三类有明确代价收益的结构化边界插入 SSA 拷贝（保持 SSA 与 SPL 树合法性）：
1. **`Theta` 循环入口与出口**：将循环外定义但在循环内只读或冷用的值在循环前切分，使循环体内部可独立着色或低频外提溢出；
2. **冷 `Gamma` 臂（`^cold` / 错误返回路径）**：把热主路径上活跃的变量在冷臂入口处切分，防止冷路径内的 `call` 破坏寄存器并倒逼热路径溢出；
3. **跨常规调用点（`is_call`）**：在调用前后切分跨调用存活的短生命周期值（结合 IPRA 已知破坏掩码，若被调函数不破坏该寄存器类则**跳过切分**！）。

### 6.2 三档分流决策矩阵与精确阈值

每个函数（或独立 `Theta` 热循环区域）先在 $O(n)$ 沿 SPL 树统计各寄存器类的边界最大活跃数 `max_boundary_live`、块数、指令数与属性标记，再按以下确定性阶梯分派：

```flurry
pub enum RaTierChoice {
    tier_a_spl_exact,        -- 无溢出或轻度溢出且边界活跃数在精确 DP 预算内
    tier_b_bounded_unison,   -- 极核心小型热内循环，启用有界联合 RA+调度
    tier_c_ssa_chordal,      -- 大型或高压函数，近线性时间必成功兜底
}

derive Clone, Copy, Eq, Debug for RaTierChoice;
```

| 档位 | 触发条件（确定性硬阈值） | 核心算法与数据结构 | 时间/空间预算与回退不变量 |
|---|---|---|---|
| **Tier B：`Bounded Unison`**（TOPLAS '19，热内循环优先拦截） | 显式标注 `^attrs.pipeline.joint_ra_sched(.bounded_unison)`，**或** `max-opt` 下最内层 `Theta` 循环满足：`insts <= 96`、`blocks <= 6`、`trip_hint >= 16` 且含 SIMD/多发射热点 | 将活跃区间切分、Coalescing、重物质化、溢出与微架构端口调度编码为单一有限域约束模型（分支定界 + 局部搜索），消除“先调度撑爆寄存器 / 先分配锁死流水线”的相序损失 | 硬超时 **`budget_ms = 50`** / **`max_nodes = 200_000`**；求解目标严格纳入 `CertifiedBound` 帧约束；超时直接回退 Tier A / Tier C，零失真 |
| **Tier A：`SPL Grammatical DP`**（ASPLOS '25, `hal-04672403`） | 嵌套带标签 `break` 深度 $\le 4$，且满足以下之一：<br>① 无溢出精确合并：`max_live(class) <= R(class)` 且 `max_boundary_live <= 8`；<br>② 轻度溢出 DP：`max_boundary_live <= 6` 且预期状态数 $\le 4096$ | 直接沿 `MachFunc.spl_nodes` 自底向上做树上 DP：<br>• `Seq(A, B)` 合并接口活跃集并精确消去 `mov`；<br>• `Gamma` 联合择优多臂着色，对齐冷热权重；<br>• `Theta` 闭合循环头尾寄存器映射，最小化回边拷贝与循环内溢出；<br>• **`return` / `!` 错误早退节点的出口活跃集 $L = \emptyset$，维度直接坍缩为 0！** | 单函数总状态硬上限 `MAX_DP_STATES = 65_536`、Beam 宽度 `BEAM_W = 64`；一旦超预算，**无缝将整个函数或高压子树交接给 Tier C** |
| **Tier C：`SSA Chordal Decoupled`**（Braun & Hack / Belady MIN） | 全部超出 Tier A/B 预算的大函数与高压区域（如大型状态机/解析器外层） | **两阶段数学解耦（利用 SSA 干涉图必为弦图 $\chi(G) = \omega(G)$ 定理）**：<br>① **解耦溢出（Loop-Aware Belady's MIN）**：单趟前序遍历 SPL/支配树，记录每条指令到各变量下一次使用的循环加权距离 `next_use(v)`；一旦某点 `|Live(p)| > R`，优先重物质化（`is_remat`），其次驱逐 `next_use` 最远者并将 reload 推至循环外/热区外，精确保证全程序 $\forall p.\; |Live(p)| \le R$；<br>② **近线性 PEO 弦图 $k$-着色 + 亲和合并**：沿 SSA 定义顺序（即弦图完美消除序 PEO 逆序）单趟着色，仅用 1 个 `u64` 位图跟踪当前活跃物理寄存器（**零 $O(V^2)$ 干涉矩阵**！），对拷贝源与 x86 二地址 tied 操作数施加颜色亲和偏好，保证 100% 一次着色成功无回溯 | 严格 $O(|Inst| \cdot \log R)$ 时间与 $O(|VReg|)$ 内存，永不失败 |

#### 退出 SSA：Parallel Copy Lowering（全三档共享尾段）

在着色完成并生成物理寄存器映射 `vreg_assigned` 后，才对每条控制流边的并行赋值集合 $\{(d_1 \leftarrow s_1), \dots, (d_m \leftarrow s_m)\}$ 执行标准并行拷贝降码：
1. 删除恒等拷贝 $d_i = s_i$；
2. 若存在未被任何剩余右值读取的目标 $d_i$，直接发射 `mov d_i, s_i` 并移除该边；
3. 若剩余全部构成纯置换环（如 `(rax <- rbx, rbx <- rax)`）：
   - 通用寄存器 2-环直接发射 `xchg rax, rbx`（零临时寄存器！）；
   - 长环或向量环优先使用该程序点空闲物理寄存器破环，无空闲寄存器时使用预留专用紧急破环槽（已计入 `CertifiedBound` 帧预算）。

### 6.3 独立线性时间事后分配合法性校验器（`ra_verify.fl`）

借鉴 Cranelift `regalloc2` checker，在 `MachIR` 退出 SSA 后、字节编码前强制运行独立线性时间校验（Debug 与 Release 均开启，耗时 `< 1.5%` 后端时间）：
1. **符号状态追踪**：维护每个基本块入口的物理寄存器与栈槽映射表 `LocState: Array<?VReg, 64>` + `SlotState: Vec<?VReg>`，单遍按 RPO 模拟每条指令对位置的写入/破坏与并行拷贝转移；
2. **五项硬检查**：
   - 每个源操作数读取的 `PReg` / `StackSlot` 当前持有的 SSA 值 ID 严格等于原 SSA 指令要求的值；
   - 每个 `fixed_use` / `fixed_def` 精确落在指定 `PReg`；每个 `early_def_vreg` 未与同指令任何输入共享 `PReg`；每个 `tied_use_vreg` 与对应 `def` 落在同一 `PReg`；
   - 每条指令的 `clobber_preg` 在调用/指令结束后清除对应状态（防止跨调用误用被破坏寄存器）；
   - 块汇合点所有前驱边交付的物理位置状态与块参数定义一致；
   - 所有被修改的 callee-saved 寄存器均在序言保存并在全部出口恢复。
3. **失败处理**：任何违例立即返回 `error VerifyAllocErr.*` 并附带精确 S-expression 指令与位置 diff，**阻断机器码发射**，根除静默误编译。

### 6.4 精确帧布局与 `CertifiedBound` 单调上界强制（`frame_layout.fl`）

```flurry
pub struct FrameLayout {
    pub callee_save_bytes: u32,
    pub locals_bytes: u32,
    pub spill_bytes: u32,
    pub osdc_drop_bytes: u32,       -- 仅跨可中止调用含活跃 Drop 时非零（32B DropNode + DropFrame）
    pub outgoing_arg_bytes: u32,
    pub total_frame_bytes: u32,     -- 严格 16B 对齐（计入 call 返回地址 8B 与齐整填充）
    pub needs_stack_probe: bool,    -- total_frame_bytes > 4096 时调用 flurry_rt.flurry_stack_probe
}

derive Clone, Copy, Eq, Debug for FrameLayout;
```

- **溢出槽生命期染色复用**：对不相交的溢出槽执行区间图复用，避免高压函数栈帧膨胀；热局部槽按 PLDI '22 缓存共访组聚合在 `[rbp - 64 .. rbp]` 首缓存行内（兼得单字节 `disp8` 紧凑编码）。
- **`CertifiedBound` 单调上界门禁**（支撑 Proposal 0004 `bounded_stack_bytes` 与 Proposal 0013 §七）：
  - 若 `func.certified_max_frame` 为 `bound?`（来自前端单飞 `ensure_cgu_facts` 已签发契约，或用户 Push 约束 `^attrs.codegen.max_frame(N)`）：
    1. 校验 `layout.total_frame_bytes <= bound`；
    2. 若某次激进优化/内联/调度重算导致 `total_frame_bytes > bound`，**严禁放行**——自动触发“严格溢出槽复用 + 禁用增大压力的预调度提升 + 回退至满足上界的基准分配方案”；
    3. 若连基准分配仍无法满足用户显式 Push 的 `^attrs.codegen.max_frame(N)`，抛出精确诊断 `MachErr.FrameBoundExceeded { actual, limit }`（对应前端可观测诊断码）。

---

## 七、指令调度：Pre-RA 压力感知 + Post-RA x86_64 微架构保留表

### 7.1 Pre-RA 寄存器压力感知调度（`sched_pre.fl`）

直接消费 `MachDdg`（携带 HO-DOSL 精化后的极稀疏内存依赖边）：
1. **CC '22 DDG 图归约**：对单链高扇出子树插入轻量人工序列化边，防止列表调度器同时展开多条独立计算链把活跃值撑爆至 `> 16` GPR / `> 16` XMM；
2. **动态压力优先级队列**：每步维护各寄存器类的实时 `live_count[class]`；对就绪指令 `u` 计算压力增量 $\Delta P(u) = |\text{Defs}(u)| - |\text{Kills}(u)|$：
   - 当 `live_count[c] >= R[c] - 2` 时，进入**压制模式**：优先挑选 $\Delta P(u) \le 0$（释放寄存器）或紧邻最后使用的指令；
   - 当压力充裕时，按关键路径高度 `height[u]` 优先发射高延迟指令（`load` 4–5c、`imul` 3c、`vpshufb`/`vpmaxub` 1–3c、`pdep`/`pext` 3c），充分隐藏流水线延迟。

### 7.2 Post-RA 微架构端口保留表调度（`sched_post.fl`）

在寄存器分配与校验完成后，基于目标 `MicroArchProfile`（`--native-target` 探测宿主 CPUID，默认 `generic_x86_64`）执行精调：

| 微架构特性 | `generic_x86_64` | `zen4_5`（AMD Zen 4/5） | `golden_cove`（Intel P-Core） | 调度器动作 |
|---|---|---|---|---|
| **整数 ALU / AGU 端口** | 4 ALU + 2 AGU | 4–6 ALU + 3 AGU | 5 ALU (P0/1/5/6/B) + 3 Load/2 Store | 环形位图保留表按周期分配端口，错开端口拥塞 |
| **SIMD / 向量端口** | 2 Vec | 4 Vec (2 FMA + 2 Shuffle/ALU) | 3 Vec (P0/P1/P5) | 交替排布 `vpmaxub`（P0/1）与 `vpshufb`（P5/Pipe1）打满吞吐 |
| **宏融合（Macro-Fusion）** | `cmp`/`test`/`add`/`sub` + `jcc` | 同左（含内存源 `cmp`） | 同左（含 `inc`/`dec` + `jcc`） | 保持 DDG `macro_fuse` 边紧邻，严禁在比较与条件跳转间插无关指令 |
| **循环对齐与 uOp 缓存** | 16B 对齐 | 32B 对齐（Op Cache 64B 窗口） | 32B 对齐 + JCC 32B 边界规避 | `Theta` 热循环头插入多字节 NOP 对齐（max-skip $\le 15$B）；避免跨 32B 边界发射融合分支 |

---

## 八、Flurry 完整语言 ABI 降码规范（`abi_lowering.fl`）

所有 ABI 细节与现行 `compiler-neo/backend_llvm/src/` 及 Proposals 0004/0009/0010 100% 对齐，保证 Track 1、Track 2 与 `backend_llvm` 三方二进制/语义互操作：

### 8.1 调用约定矩阵

| 调用约定 | 整数/指针实参 | FP/SIMD 实参 | 返回值载体 | 隐式 `*TaskContext` | 破坏集与 IPRA |
|---|---|---|---|---|---|
| **`FlurryFast`**（包内默认） | `rdi, rsi, rdx, rcx, r8, r9, r10, rax`（8 槽） | `xmm0..xmm7` / `ymm0..ymm7` | 最多 4 GPR (`rax, rdx, rcx, r8`) + 4 XMM (`xmm0..xmm3`)；超限转 caller `sret` | 仅 Tier 1/2 函数占固定尾槽（或专用保活寄存器） | **水合期 IPRA 可收缩破坏集与 callee-saved 保存** |
| **`ColdCc`**（OSDCU 冷 thunk / 罕见冷路径） | `rdi, rsi, rdx`（`frame_ptr, live_mask, ctx`） | — | `void` | `rdx` | 几乎全寄存器 callee-saved（仅 `r11`/flags scratch），热调用点零保存税 |
| **`SysV64` (`^attrs.abi(.c)`)** | `rdi, rsi, rdx, rcx, r8, r9`；`>16B` 或未对齐聚合走 `byval` | `xmm0..xmm7`（`al` 存变参 XMM 数） | `<=16B` 按 8B 块精确分类为 `INTEGER`/`SSE` 落 `rax/rdx` 或 `xmm0/xmm1`；`>16B` 走 `rdi` `sret` | **禁止**（出口需在 `TaskContext` 压入 32B `CBarrierNode`） | 固定遵循 System V AMD64 ABI，禁止 IPRA 破坏约定 |

### 8.2 六大核心语言构面的精确机器级降码

1. **错误行（`!E T`，与展开严格分离）**：
   - 判别字宽由标准化错误变体总数 $N$ 决定：$N \le 255 \Rightarrow \text{u8}$，$N \le 65535 \Rightarrow \text{u16}$，否则 `u32`；**`0` 永远表示成功**，`1..=N` 对应按类型身份规范排序后的错误标签；载荷紧随于 `align(row)` 偏移处。
   - **寄存器直传优化**：在 `FlurryFast` 下，若 `size(!E T) <= 32B`（覆盖绝大多数 `!IoErr usize`、`!AllocErr *T`、`!ParseErr Token`），拆分至 `(rax = tag, rdx/rcx = payload)` 返回——错误传播 `!` 退化为单条 **`test al, al; jnz .err_cold`**（`.err_cold` 自动打标 `is_cold = true` 外提至 `.text.cold`），零栈拷贝、零展开表！
   - 行强制转换（`error_coerce`）仅当目标行标签编号与源行不同时按常数查表或短比较重映射 tag。

2. **原生可选类型（`?T` 与 `OptionCase`）**：
   - 严格消费 `PoolLayoutWorld` 选定的 `NicheKind`（零名字特判）：
     * `.non_zero`（指针/`NonNull`）：`null == 0`；判定 `test reg, reg; jz`；
     * `.bool_niche`：`null == 2u8`；
     * `.u32_max` / `discrete_tag` 未编码位型：如高位置 1 的 `VReg`/`DeclId` 判定 `test reg, reg; js`（单条指令零加载！）；
     * `.option_case_custom`：调用预解析的 `CodegenOptionCase.{is_some, make_null}`（经 `FlowIR` 内联后直接化简为比较指令）；
     * `.none`：仅无 niche 时退化为 `{ tag: u8, pad, payload: T }`（偏移 `align(T)`）。

3. **代数效应、`^attrs.effects.direct_passing` 与零 TLS OSDC（Proposal 0004）**：
   - **0 ELF TLS 铁律**：生成代码中严禁出现任何 `%fs:` 偏移访问、`TPOFF` 重定位或 `__tls_get_addr` 调用。
   - **Tier 0 函数（无效应、无跨可中止调用的活跃 `Drop`、不可 Abort，占 ~85–90%）**：不接收 `ctx: *TaskContext`，0 序言开销，0 展开分支。
   - **Tier 1/2 函数**：
     * `DirectPassing`：安装时求值一次写入 `EvidenceBinding.entry`，`perform` 降为单次指针解引用加载（静态内联后退化为纯 SSA 寄存器直传）；
     * `Direct`：直接沿显式 `EvidenceBinding` 间接调用 `(entry, env, ctx, args)`，不切栈；
     * `Capturing` / `Async`：`perform` 打包参数指针数组与应答槽，调用 `flurry_rt.flurry_cont_yield(ctx, args, answer_slot, answer_bytes, op_key)` → `flurry_ctx_switch`（64B x86_64 切换帧：`rbp, rbx, r12..r15, mxcsr, x87cw`）；
     * **OSDCU `DropNode`**：含跨可挂起/可中止调用活跃 `Drop` 的函数在帧上分配 1 个 32B `DropNode { prev, thunk, frame_ptr, live_mask, kind }`，仅在入口链入 `ctx.cleanup_head` 一次（2 stores）、出口解链一次（1 store），仅在 `Drop` 活态跨越调用点变化前写 1 条 `mov [rbp - off], imm32`；冷清理函数 `thunk` 标 `.cold_cc` 发射至 `.text.unlikely`，取消/Abort 时由外层栈 `S0` 直接调用，**协程栈 `S` 额外栈深恒为 0**！
     * 跨 `^attrs.abi(.c)` 外部调用前后自动链入/弹出 `kind = CLEANUP_BARRIER (2)` 屏障节点。

4. **闭包（`%c fn`）与动态接口（`dyn Trait` / `%c dyn Trait`）**：
   - 无捕获函数指针：`8B` 裸代码地址；
   - 捕获闭包：`{ fn_ptr, cap_0, ... }`（或 `contextual_closure` `{ env_frame, fn_ptr }`），调用时把闭包地址作为隐式首参传给静态提升的 `.lambdaN`（`FlurryFast`）；若返回类型为效应限定，尾部追加 `ctx: *TaskContext`；
   - `dyn Trait`：`16B` 胖值 `(data_ptr, vtable_ptr)`（寄存器对 `rax:rdx` 传递），`vtable[0]` 为析构入口，`vtable[1..N]` 为擦除适配器（`table_unit` 原子 CGU）；`%c dyn Trait` 额外携带运行时环境指针或内嵌环境槽。

5. **`^attrs.packed.bit` 与 `BitVec<N>`**：
   - LSB-first 紧密排布；位宽 $W \le 64$ 全部落入单 GPR，固定切片 `x[lo..hi]` 降为 `shr + and` 或 BMI1 `bextr`，动态切片先发射无符号边界检查（失败跳 `.text.cold` 调 `flurry_runtime_abort`）再移位掩蔽；
   - $65 \le W \le 256$ 采用 GPR 寄存器对（`shld`/`shrd` 跨字移位）或 XMM/YMM 寄存器（`vpalignr`）；
   - `f32`/`f64` 与 `BitVec<32>`/`BitVec<64>` 间的 `'bitvec` 视图直降为 `vmovd`/`vmovq`（零内存往返、零浮点舍入）。

6. **运行时依赖 `quote` 参数的物理环境**
   - `PhysicalCodegenKey.env_abi_kind == .empty_env` 表示调用无需交付任何物理环境槽。无运行时依赖的函数和只依赖静态全局身份的实例都可使用此 ABI。不同全局对象仍具有各自的逻辑身份。
   - `.pointer_slots` 与 `.value_slots` 在函数签名中显式追加环境参数槽位，优先占用 `FlurryFast` 参数寄存器。只有不观察指向类型的代码才允许共享擦除后的指针载体。
   - 分配器错误行取决于 [std.mem 的身份判断](../../../library/std/mem/allocator.fl)。只有默认分配器消去 `AllocErr`，分配失败时中止。自定义静态分配器即便不占环境槽仍保留 `AllocErr`。

---

## 九、M3 / M4 逐文件实施清单与 `backend_llvm` 三方对拍体系

### 9.1 M3 里程碑清单（`debug` $\ge 20\times$ 零 LLVM 跑通）

| 序号 | 目标文件 | 核心交付与验收契约 |
|---|---|---|
| 1 | `mach_ir/src/{errors,ids,target_iface,ir,views,display}.fl` | 全部零开销 niche ID、热冷 `SoaVec`、4B `StableVariantPatternView`、`MachTx`、以及 Lisp S-expression `MachFuncDisplay` 单测通过 |
| 2 | `mach_ir/src/{abi_lowering,frame_layout,tpde_core}.fl` | SysV + `FlurryFast` + `!E T` / `?T` / OSDC 降码、精确帧布局与 `CertifiedBound` 门禁、TPDE 预扫描 + 时钟驱逐 RA 骨架 |
| 3 | `target_x86_64/src/{errors,regs,encode_prefix,encode_scalar,encode_simd}.fl` | 完整声明式 `BitVec` x86-64 编码器（Baseline + SSE2 + AVX2 + BMI1/2），通过指令编码对照测试 |
| 4 | `target_x86_64/src/{tpde_x86,emit_elf_prod}.fl` | Track 1 单遍融合发射器直出 `CguProduct`（含 `CompactReloc`、`BbLayoutEntry`、`DebugLineFragment`） |
| 5 | `backend_llvm/src/legacy_bucket.fl` + `driver/src/codegen.fl` | 256-decl 分桶下沉完毕，驱动接入 `--backend=tpde|llvm` 与 `ensure_cgu_facts` 单飞反射 |

### 9.2 M4 里程碑清单（`max-opt` 综合 $+5\%$ / 极限 $+20\%$ 与零 LLVM 自举）

| 序号 | 目标文件 | 核心交付与验收契约 |
|---|---|---|
| 1 | `target_wasm/src/{lib,errors,opcodes,sections,lower_rvsdg,plugin_abi}.fl` | `FlowIR -> Wasm32 + SIMD128` 直译器，自举编译 Tier-1 规则包插件并过沙箱测试 |
| 2 | `target_x86_64/src/{isel_rules,crocus_verify,microarch}.fl` | `max-opt` ISel 规则（含 AVX-512 / BMI2 / Proposal 0008 单表 SIMD）、`Crocus` SMT 验真 CI 门禁与 `zen4_5`/`golden_cove` 微架构表 |
| 3 | `mach_ir/src/{ddg,sched_pre,sched_post}.fl` | CSR DDG（集成 HO-DOSL 稀疏链）、CC '22 压力感知 Pre-RA 调度与宏融合/循环对齐 Post-RA 调度 |
| 4 | `mach_ir/src/{ra_split,ra_spl_dp,ra_unison,ra_chordal,ra_verify,ipra_summary}.fl` | 3-Tier 混合 SSA RA + Parallel Copy Lowering + 独立线性 `regalloc2` 校验器 + IPRA 破坏摘要 |

### 9.3 三方 Differential Testing 对拍框架（`TPDE == max-opt == backend_llvm`）

在 `luna_driver` 集成自动化对拍测试入口（`luna test --diff-oracle=llvm`）：
1. **对拍覆盖域**：
   - 全量 `library/` 与 `compiler-neo/` 单元测试（1,482+ 例）及 `packages/json_kit_neo` / `std.text.utf8` 测试；
   - **确定性种子随机程序生成器**（复用 `packages/property_test`）：覆盖 8/16/32/64/128 位有符号/无符号/饱和/回绕算术、跨字 `BitVec<N>` 切片写回、`discrete_tag` 模式匹配、嵌套 `!E T` 行传播、`?T` 自定义 `OptionCase`、多层 `Capturing` OSDC 续体挂起/恢复/跨栈取消、SIMD 128/256/512 位内核、以及 SysV C FFI 聚合（1..32B 混合整型/浮点结构体）边界测试。
2. **三轨等价断言**：
   - 同一输入分别经 `TPDE`（Track 1）、`max-opt`（Track 2，强制通过 `ra_verify`）与 `backend_llvm`（Oracle）编译执行；
   - 逐项断言 **退出码、标准输出字节流、内存哈希快照、捕获信号（trap 一致性）100% 比特相同**；且 Track 1/2 产物均通过 `readelf -S / -r` 零 ELF TLS 门禁与 `CertifiedBound` 帧上限断言；
   - 任何差异自动最小化并导出双侧 `FlowIR` / `MachIR` S-expression dump 与反汇编对照报告。
