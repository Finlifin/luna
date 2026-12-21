# 04 — `luna_hydrate` 三路径水合链接器、CGU 原生 `flurry_rt` 与验收基准工程规格

> **定位**：将 [Proposal 0013](../../../docs/proposal/0013-pipeline-projection-and-native-compilation-stack.md) §八、§九、§十落地为面向纯 Flurry 自举编译器 `compiler-neo/` 的可直接实现工程规格。
> **覆盖范围**：`luna_hydrate`（Layer 3B）、`flurry_rt`（Layer 3C）、`CguProduct`（`.flprod`）4 KiB `mmap` 二进制线协议、五大水合原语、`HydrationManifest`、三路径 ELF64 链接器、外部 C FFI 导入器，以及完整基准测试与零 LLVM 自举验收方案。
> **硬性验收红线**：
> 1. **纯 Flurry 100% 零外部链接/运行期工具链**：无 `cc`/`ld`/`lld`/`crt*.o`/`libcompiler_rt.a`/`libLLVM`，纯 Flurry Linux x86_64 可执行文件甚至零 `libc`；
> 2. **三路径确定性等价**：同配置下 `threads=1 == threads=N`，且 **Path 2（全内存并行）与 Path 3（有界内存流式）产出 100% 比特一致**；
> 3. **Chromium 级有界内存流式水合**：`--hydrate-mem-budget` 下峰值 RSS 与总机器码/DWARF 体积解耦，彻底杜绝超大规模工程链接 OOM；
> 4. **单调上界契约守卫**：水合期 IPRA、ICF 与重排严禁突破任意 CGU 已签发的 `CertifiedBound`；
> 5. **Lisp 风格 S-expression `Display`**：`CguProduct` 与 `HydrationGraph` 均提供稳定转义的 S-expression `Display` 适配器（`AGENTS.md` §5）。

---

## 一、包拓扑、`package.fl` 无环依赖图与资产复用

### 1.1 Layer 3B–3C 包依赖拓扑

```mermaid
flowchart TD
    BASE["luna_base / luna_pool / luna_iir / luna_pipeline (Layer 0-3A)"]
    MACH["luna_mach_ir (Layer 3B: frozen_mach_ir IPRA 重编码与帧契约校验)"]
    HYD["luna_hydrate (Layer 3B: CguProduct / 水合图 / 三路径 ELF64 / WASM Merge / C FFI 导入)"]
    RT["flurry_rt (Layer 3C: 按需原子 CGU 化 _start / OSDC / 软算术 / SIMD 内存 / 原子回退)"]
    DRV["luna_driver (Layer 4: 调度水合图 / 升级替代 driver/src/linker.fl)"]

    BASE --> MACH --> HYD
    BASE --> HYD
    HYD --> DRV
    RT -->|"被调度器按 EntryRole.rt_primitive 惰性拉取为原子 CGU"| DRV
```

### 1.2 既有 `packages/` 与 `driver/` 资产复用映射

| 既有资产 | 复用方式 | 说明 |
|---|---|---|
| `packages/mmap_kit` | **直接复用** | 4 KiB 对齐只读映射 `.flprod`（复用 `pool/src/mapped_bytes.fl` 按需 64 KiB 块校验模式）与 Path 2 零拷贝输出映射 |
| `packages/object_kit` & `packages/archive_kit` | **直接复用** | 专用于外部 C FFI 导入器解析 `.o`（`ET_REL`）、`.so`（`ET_DYN`）与 `.a`（GNU/BSD ar） |
| `packages/dwarf_kit` & `compiler-neo/driver/src/symbol_dwarf.fl` | **直接复用并扩展** | 复用 DWARF 5 行表编码与 `luna symbolize` 校验回路；新增单遍流式 DWARF 拼接器 |
| `packages/binary_kit`、`codec_base`、`crypto_hash`、`parallel_kit`、`soa_kit`、`graph_kit`、`index_vec` | **直接复用** | 字节流游标、LEB128、Blake3/SHA-256（ICF 与 `NT_GNU_BUILD_ID`）、工作窃取线程池、Tarjan SCC（自底向上 IPRA） |
| `compiler-neo/driver/src/{linker.fl,symbol_elf.fl}` | **平滑演进** | `linker.fl` 退居仅在显式 `--external-linker` 调试排障时使用的兜底入口；`symbol_elf.fl` 的 ELF64 校验逻辑复用于自检门禁 |

### 1.3 `package.fl` 与目录清单

#### A. `compiler-neo/hydrate/package.fl`

```flurry
{-
    `luna_hydrate`: Zero-round-trip 4 KiB mmap `CguProduct` codec, 5-primitive
    Hydration Graph executor, 3-path ELF64 linker (Wild hot-patch / mold+Propeller
    parallel / bounded-memory streaming), Wasm merge, and external C FFI importer.
-}
pub const PACKAGE = {
    namespace: "lang.flurry.compiler",
    name: "luna_hydrate",
    version: "0.1.0",
    entry: "src/lib.fl",
    description: "3-path parallel, incremental hot-patch and bounded-memory streaming hydration linker",
    dependencies: {
        std: { namespace: "lang.flurry" },
        luna_base: { path: "../base" },
        luna_iir: { path: "../iir" },
        luna_pipeline: { path: "../pipeline" },
        luna_mach_ir: { path: "../mach_ir" },
        mmap_kit: { path: "../../packages/mmap_kit" },
        object_kit: { path: "../../packages/object_kit" },
        archive_kit: { path: "../../packages/archive_kit" },
        dwarf_kit: { path: "../../packages/dwarf_kit" },
        binary_kit: { path: "../../packages/binary_kit" },
        codec_base: { path: "../../packages/codec_base" },
        crypto_hash: { path: "../../packages/crypto_hash" },
        parallel_kit: { path: "../../packages/parallel_kit" },
        soa_kit: { path: "../../packages/soa_kit" },
        graph_kit: { path: "../../packages/graph_kit" },
        index_vec: { path: "../../packages/index_vec" },
    },
}
```

模块布局（`src/lib.fl` 严守显式 `pub use`，禁止 `pub use m.*;`）：

```text
compiler-neo/hydrate/src/
├── lib.fl               -- 显式 pub use 公开接口
├── errors.fl            -- HydrateErr / ProductErr / ElfErr / CffiImportErr
├── ids.fl               -- discrete_tag 句柄 (HydrationNodeId / GlobalSymId / InputCguId / OutputSecId)
├── product_format.fl    -- .flprod 4 KiB 三分区二进制编码/mmap 零拷贝读取与校验
├── display.fl           -- 强制 Lisp 风格 S-expression Display (CguProductDisplay / HydrationGraphDisplay)
├── graph.fl             -- HydrationGraph / 5 大原语 (Merge/Embed/Sidecar/ExtractMeta/Bridge) / HydrationManifest
├── symtab.fl            -- mold 风格无锁 CAS 全局符号表 (确定性优先级打破平局)
├── gc_icf.fl            -- 并行可达性 GC + 基于节区内容哈希的零载荷 Safe ICF
├── ipra.fl              -- Tarjan SCC 逆拓扑自底向上全域 IPRA (含 CertifiedBound 单调硬门禁)
├── layout_ext_tsp.fl    -- 零反汇编 Propeller Ext-TSP 块/函数排布 + PLDI '22 缓存感知数据排布
├── elf64_emit.fl        -- ELF64 头/PHDR/SHDR/重定位计算 (R_X86_64_*)/Build-ID/原子发布
├── path_hotpatch.fl     -- Path 1: Wild 风格 Dev 毫秒级增量热补丁链接器 (.flpatch + slack + 跳转槽)
├── path_parallel.fl     -- Path 2: mold + Propeller Release 全并行内存路径
├── path_streaming.fl    -- Path 3: 有界内存三阶段流式链接器 (--hydrate-mem-budget + AtomicUsize 背压)
├── dwarf_stream.fl      -- Phase C: 单遍零 DIE 树流式 DWARF 5 拼接与分离 .debug/.dwp 发射器
├── cffi_import.fl       -- 外部 ELF64 .o/.a/.so 导入器 (PLT/GOT/.dynamic/.dynsym/.gnu.hash)
├── wasm_merge.fl        -- Wasm32 模块 Merge 水合器 (服务用户 Wasm 与 Tier-1 规则插件)
└── tests.fl             -- 三路径比特一致性测试 / 低预算流式压测 / 热补丁回退测试 / C FFI 测试
```

#### B. `compiler-neo/flurry_rt/package.fl`

```flurry
{-
    `flurry_rt`: Pure-Flurry CGU-native low-level runtime replacing external
    crt*.o, libcompiler_rt.a, and libc startup dependencies. Every primitive is
    compiled on-demand as an ordinary atomic CGU (`EntryRole.rt_primitive`).
-}
pub const PACKAGE = {
    namespace: "lang.flurry.compiler",
    name: "flurry_rt",
    version: "0.1.0",
    entry: "src/lib.fl",
    description: "Pure-Flurry atomic-CGU runtime: _start, OSDC unwind, soft arith, SIMD mem, atomics",
    dependencies: {
        std: { namespace: "lang.flurry" },
    },
}
```

模块布局：

```text
compiler-neo/flurry_rt/src/
├── lib.fl                  -- 显式 pub use 与运行时符号导出注册表
├── abi_types.fl            -- TaskContext (64B) / DropNode (32B) / StackPoolVtable / ContFrame 精确布局
├── start_linux_x86_64.fl   -- 极简 Linux x86_64 _start (读 auxv/AT_PAGESZ/CPUID)、stack_probe、runtime_abort
├── osdc_switch.fl          -- flurry_ctx_switch / flurry_ctx_seed / flurry_ctx_trampoline (64B 帧)
├── osdc_stack.fl           -- 零 libc 系统调用 (SYS_mmap/mprotect/munmap) 栈池 + 16 槽无锁缓存 + .use(pool)
├── osdc_unwind.fl          -- flurry_c_barrier_{push,pop} + flurry_osdc_unwind (S0 跳帧直调 ColdCc thunk)
├── osdc_lifecycle.fl       -- flurry_cap_start / cont_{yield,resume,prepare,continue,forward,abort} / abort_enter / find_operation
├── soft_arith.fl           -- i128/u128 乘除模 (Knuth D) / f16 & bf16 软件浮点 / 宽 BitVec<N> 原语
├── mem_ops.fl              -- 多版本化 (^attrs.pipeline.multiversion) memcpy / memmove / memset / memcmp
├── atomics.fl              -- 128-bit cmpxchg16b 与无硬件扩展时的条带锁原子回退
└── tests.fl                -- 1M BoundedStackPool 协程压力测试 / 零 TLS 符号门禁 / 软算术与内存对拍测试
```

---

## 二、`CguProduct`（`.flprod`）4 KiB `mmap` 对齐 DOD 二进制格式

彻底取代“后端吐 `.o` → 链接器全量反解析 `.o`”的历史税。`.flprod` 的物理布局专门为 **Phase A 零载荷头部流式扫描** 与 **Path 2 零拷贝 `mmap`** 共生设计，严格划分为 **3 个 4 KiB 页对齐物理区**：

```text
+=============================================================================+
| Region 0: Header & Summary Region (Offset 0, 4 KiB 对齐, 典型体积 1–4 KiB)    |
|   [FlprodHeader (128B POD)]                                                 |
|   [SectionToc[] (56B/节: 含 32B content_hash 支撑零载荷 ICF)]                 |
|   [ExportedSymbol[] + ImportedRef[] + 紧凑内联字符串表]                        |
|   [BbLayoutEntry[] + BbEdgeSummary[] (零反汇编 Ext-TSP 摘要)]                 |
|   [IpraFnSummary (16B: 寄存器破坏位图 + 栈帧大小 + 直接被调边)]                |
|   [HydrationContract[] (interface_match / certified_max_frame / feature)]   |
|   [PatchPointEntry[] (IPRA 序言可收缩位点, 仅 max-opt)]                       |
+=============================================================================+
| Region 1: Loadable Payload Region (4 KiB 对齐, Path 3 Phase A 完全不映射!)   |
|   [Raw Section Bytes: .text.hot / .text / .text.cold / .rodata / .data]     |
|   [CompactReloc[] (16B/条)]                                                 |
|   [OsdcUnwindFragment (跨栈逻辑回溯元数据, 零运行期展开表)]                    |
|   [可选: frozen_mach_ir 载荷 / wasm_module 字节 / ext_blob 二期硬件载荷]      |
+=============================================================================+
| Region 2: Debug / DWARF Stream Region (4 KiB 对齐, 仅 Phase C 单遍顺序流式读) |
|   [DebugLineFragment (预编码 DWARF 5 行程序流 + PC 相对基址占位)]              |
|   [DebugInfoFragment (预编码 DIE 字节流 + 局部重定位列表)]                     |
|   [FlurryOriginFragment (Proposal 0010 逻辑实例 <-> 物理入口映射表)]          |
+=============================================================================+
```

### 2.1 精确 POD 头部与核心记录（规范归属 `luna_pipeline`，`luna_hydrate/src/product_format.fl` 零拷贝复用与编解码）

> **跨包单一事实源约定（对齐 Spec 01）**：`ProductPayloadKind`、`SectionKind`、`FlprodHeader`、`SectionToc`、`BbLayoutEntry`、`BbEdgeSummary`、`IpraFnSummary` 与 `CompactReloc` 作为生产端（`luna_mach_ir`/`luna_target_x86_64`）与消费端（`luna_hydrate`）共享的线协议 POD，其规范定义归属于 Layer 3A `luna_pipeline`（Spec 01）；`luna_hydrate/src/product_format.fl` 直接 `pub use` 并提供 4 KiB `mmap` 零拷贝视图解析与校验器，严格维持无环 DAG。

所有持久化结构均采用 `^attrs.packed.byte` + 显式 `_pad*` 字段（小端定长编码，零隐式结构体对齐填充，跨运行哈希严格跳过填充字节）：

```flurry
use luna_base.{Digest128, Digest256, DiskHandle}
use std.prelude.*;

pub const FLPROD_MAGIC: u64 = 0x0100_444F_5250_4C46u64; -- "FLPROD\0\1"
pub const FLPROD_PAGE_ALIGN: u64 = 4096u64;

^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
pub enum ProductPayloadKind {
    native_sections = 0,
    frozen_mach_ir = 1,
    wasm_module = 2,
    llvm_bitcode = 3,
    ext_blob = 4,
}

derive Clone, Copy, Eq, Debug for ProductPayloadKind;

^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
pub enum SectionKind {
    text_hot = 0,
    text_normal = 1,
    text_cold = 2,
    rodata = 3,
    data_rw = 4,
    bss_zero = 5,
    eh_frame = 6,
    flurry_meta = 7,
    custom_named = 8,
}

derive Clone, Copy, Eq, Debug for SectionKind;

^attrs.packed.byte
pub struct FlprodHeader {
    pub magic: u64,
    pub format_version: u32,
    pub flags: u32,                 -- bit0: has_frozen_mach_ir, bit1: has_debug, bit2: has_tls_cffi
    pub payload_kind: ProductPayloadKind,
    pub target_arch: u8,            -- 0=x86_64, 1=wasm32, 2=aarch64(Phase2), ...
    pub target_os: u8,              -- 0=linux, 1=wasi/bare_wasm, ...
    pub _pad0: u8,
    pub region0_bytes: u32,         -- 头部摘要区实际字节数（Phase A 仅读取 [0..region0_bytes]！）
    pub region1_offset: u64,        -- 必为 4096 的整数倍
    pub region1_bytes: u64,
    pub region2_offset: u64,        -- 必为 4096 的整数倍（0 表示无调试区）
    pub region2_bytes: u64,
    pub cgu_digest: Digest256,      -- 32B 内容寻址指纹
    pub interface_hash: Digest128,  -- 16B 前端先行接口指纹
    pub target_feature_mask: u64,   -- 所需 CPU 特性位掩码（SSE2/AVX2/AVX-512/BMI2）
    pub section_count: u16,
    pub export_count: u16,
    pub import_count: u16,
    pub contract_count: u16,
    pub bb_count: u32,
    pub bb_edge_count: u32,
}

-- 零载荷 Safe ICF 依赖此 56B 节区目录项，无需在 Phase A 读取任何机器码字节！
^attrs.packed.byte
pub struct SectionToc {
    pub kind: SectionKind,
    pub align_log2: u8,
    pub icf_flags: u8,              -- bit0: icf_eligible, bit1: address_taken, bit2: executable, bit3: writable
    pub _pad0: u8,
    pub name_str_off: u32,          -- 指向 Region 0 字符串表
    pub payload_rel_off: u32,       -- 相对 region1_offset 的偏移
    pub byte_len: u32,
    pub reloc_start: u32,
    pub reloc_count: u32,
    pub canonical_content_hash: Digest256, -- 节区字节 + 规范化 ImportedRef 符号哈希的 Blake3 摘要
}

-- 16B 零反汇编 Ext-TSP 基本块摘要（ASPLOS '23 Propeller）
^attrs.packed.byte
pub struct BbLayoutEntry {
    pub section_idx: u16,
    pub flags: u16,                 -- bit0: is_cold, bit1: is_loop_header, bit2: can_fallthrough
    pub rel_offset: u32,            -- 块起点相对所属节区首地址偏移
    pub byte_len: u32,
    pub exec_weight: u32,           -- 静态启发式（循环深度 10^d）或 PGO 采样权重
}

^attrs.packed.byte
pub struct BbEdgeSummary {
    pub from_bb: u32,
    pub to_target: DiskHandle,      -- local = 本 CGU 内 BB 下标；imported = 跨 CGU ImportedRef 下标
    pub weight: u32,
    pub kind: u8,                   -- 0=fallthrough, 1=taken_branch, 2=direct_call, 3=tail_call
    pub _pad: Array<u8, 3usize>,
}

-- 16B 紧凑 IPRA 寄存器破坏与帧界摘要（支持全程序 100 万函数仅占 16 MiB！）
^attrs.packed.byte
pub struct IpraFnSummary {
    pub gpr_clobber_mask: u16,      -- 16-bit x86 GPR 破坏掩码
    pub vec_clobber_mask: u16,      -- 16-bit XMM/YMM 破坏掩码
    pub kmask_clobber: u8,          -- 8-bit AVX-512 k0..k7 破坏掩码
    pub abi_flags: u8,              -- bit0: is_flurry_fast, bit1: ymm_upper_dirty, bit2: has_indirect_call, bit3: is_external_c, bit4: has_certified_bound
    pub callee_count: u16,          -- 紧随其后的直接调用 ImportedRef 边数
    pub actual_frame_bytes: u32,    -- 后端真实机器栈帧字节数
    pub certified_bound_bytes: u32, -- 仅当 abi_flags.bit4 置位时生效的 CertifiedBound 硬上界
}

^attrs.packed.byte
pub struct CompactReloc {
    pub section_idx: u16,
    pub kind: u8,                   -- RelocKind (R_X86_64_PC32 / PLT32 / 64 / GOTPCRELX / ...)
    pub _pad0: u8,
    pub offset: u32,
    pub target: DiskHandle,         -- local = 节区内局部符号；imported = ImportedRef 下标
    pub addend: i32,                -- 绝大多数重定位 32 位足够；超 32 位走 aux_addend64 表
}
```

### 2.2 `CguProduct` 与 `HydrationGraph` 的强制 Lisp 风格 S-Expression `Display`

提供携带上下文的 `CguProductDisplay` 与 `HydrationGraphDisplay`（实现 `builtin.fmt.Display`），支持 `luna dump --emit flprod` 与 `luna dump --emit hydrate-graph`：

```flurry
use builtin.fmt.{ByteWriter, Display}
use std.prelude.*;

pub struct CguProductDisplay {
    pub header: *FlprodHeader,
    pub region0_bytes: Slice<u8>,
    pub show_bb_edges: bool = false,
}

impl Display for CguProductDisplay {
    fn fmt(*self, output: *W, comptime .format: str = "") -> !W.Err void
    where
        W :- ByteWriter,
    {
        write_cgu_product_sexpr(self, output)
    }
}
```

**规范 S-Expression 输出样例**（括号结构严格匹配，字符串按双引号与转义规则稳定输出）：

```lisp
(cgu-product
  (atom-key (domain host.native) (role normal_fn) (kind fn_unit)
    (augment-hash "a18c44e9...") (decl 412))
  (digest "9b71e2...") (interface-hash "4f01ab...")
  (payload native_sections (region0 1248) (region1 4096) (region2 512))
  (ipra (cc flurry_fast) (gpr-clobber #x00c7) (vec-clobber #x000f)
    (frame-bytes 64) (certified-bound 128))
  (contracts
    (certified-max-frame 128)
    (target-feature-gate #x000000000000003f))
  (sections
    (sec 0 (kind text_hot) (align 32) (len 184) (icf-eligible true) (relocs 2))
    (sec 1 (kind text_cold) (align 16) (len 42) (icf-eligible true) (relocs 1)))
  (exports
    (sym "_FL3FP4_demoM4_utf8N8_scan_hotG0_H9f1a..." (sec 0) (off 0) (size 184) (bind global)))
  (imports
    (ref 0 "flurry_runtime_abort" (relocs 1))))
```

---

## 三、五大水合原语与单/多文件 `HydrationManifest`

### 3.1 水合图 DOD 模型（`luna_hydrate/src/graph.fl`）

水合图是一张带内容哈希缓存的有向无环图（构建期用 Tarjan 校验严格无环），统一驱动单二进制与多文件工程发布：

```flurry
use luna_base.{Digest256, ExtraSlice, SymId}
use std.mem.{AllocErr, Allocator, DecideAllocErr, DefaultAllocator, deliver_alloc}
use std.prelude.*;

^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum HydrationNodeId {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

derive Clone, Copy for HydrationNodeId;

impl Eq for HydrationNodeId {
    fn eq(*self, other: *Self) -> bool = self.*.raw_u32() == other.*.raw_u32();
}

impl HydrationNodeId {
    pub pure fn new(raw: u32) -> ?Self {
        return null while raw == 0xFFFF_FFFFu32;
        Self.at(raw)
    }
    pub pure fn is_valid(self) -> bool = not (self matches .invalid);
    pub pure fn raw_u32(self) -> u32 = self'bitvec.as(u32);
    pub pure fn index(self) -> usize = self'bitvec.as(usize);
}

pub enum MergeFormat {
    elf64_executable,
    elf64_shared,
    elf64_static_archive,
    wasm32_module,
}

derive Clone, Copy, Eq, Debug for MergeFormat;

pub enum BridgeKind {
    cpuid_multiversion_dispatch,  -- 为 ^attrs.pipeline.multiversion 合成 CPUID 分发桩与跳转表
    wasm_host_guest_trampoline,   -- 为 Tier-1 Wasm 插件生成宿主/沙箱只读绑定表
}

derive Clone, Copy, Eq, Debug for BridgeKind;

-- 五大一级水合原语（一期全量定型，二期异构后端零破坏复用）
pub enum HydrationOp {
    merge {
        domain: luna_pipeline.DomainId,
        hydrate_group: ?SymId,
        format: MergeFormat,
        separate_debug: bool,
        inputs: ExtraSlice,          -- 上游 Embed / Sidecar / Bridge 注入的合成原子或节区
    },
    embed {
        source: HydrationNodeId,
        target_section: SymId,       -- 如 ".flurry.plugin" 或 ".rodata.assets"
        symbol_prefix: SymId,        -- 合成 __flurry_embed_<prefix>_{ptr,len} 不可变符号对
    },
    sidecar {
        source: HydrationNodeId,
        relative_path: SymId,        -- 伴随文件相对输出路径（如 "plugins/opt_rules.wasm" 或 "app.debug"）
        embed_sha256_manifest: bool, -- 在宿主 .rodata 注入路径 + SHA-256 校验清单
    },
    extract_meta {
        source: HydrationNodeId,
        meta_kind: SymId,            -- .cffi_exports / .debug_symbol_map / .perf_layout / (Phase2: .spo_probes)
    },
    bridge {
        kind: BridgeKind,
        interface_hash: luna_base.Digest128, -- 严守“接口先行”，Bridge 只能兑现前端已冻结接口
        meta_inputs: ExtraSlice,
    },
}

derive Clone, Copy, Eq, Debug for HydrationOp;

pub struct EmitSlot {
    pub node: HydrationNodeId,
    pub output_rel_path: SymId,
    pub role: SymId,                 -- .primary / .debug / .plugin / .meta
    pub executable_perm: bool,
}

derive Clone, Copy, Eq, Debug for EmitSlot;

pub struct HydrationGraph
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    nodes: Vec<HydrationOp, .A = A, .allocator = allocator>,
    inputs_extra: Vec<HydrationNodeId, .A = A, .allocator = allocator>,
    emits: Vec<EmitSlot, .A = A, .allocator = allocator>,
}

impl HydrationGraph<.A = A, .allocator = alloc>
where
    A :- Allocator,
    quote alloc: lift *A,
{
    pub spec fn nodes_view(*self) -> MemoryView = self.nodes.buffer();

    pub fn try_add_node(*self, op: HydrationOp) -> ![AllocErr, HydrateErr] HydrationNodeId
    where
        outcomes
            modify(self, A.as(Allocator).alloc_state_view(alloc))
                and kill(self.nodes_view())
                and read(.heap)
                and write(.heap)
                and kill(.heap)
                and system(),
    {
        let id? = HydrationNodeId.new(self.nodes.len().as(u32)) else {
            return error HydrateErr.BudgetExhausted;
        }
        self.nodes.try_push(op)!;
        id
    }

    pub fn add_node(*self, op: HydrationOp) -> !DecideAllocErr(alloc) !HydrateErr HydrationNodeId
    where
        outcomes
            modify(self, A.as(Allocator).alloc_state_view(alloc))
                and kill(self.nodes_view())
                and read(.heap)
                and write(.heap)
                and kill(.heap)
                and system(),
    {
        luna_base.deliver_domain_alloc<alloc>(HydrateErr, self.try_add_node(op))
    }
}

-- 最终交付清单（同时覆盖单二进制自包含产物与多文件工程包，支持 JSON 与 S-expression 输出）
pub struct HydrationManifest
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
{
    pub graph_digest: Digest256,
    pub entries: Vec<ManifestArtifact, .A = A, .allocator = allocator>,
}
```

### 3.2 五大原语的核心契约与零重编红线

1. **`Merge`**：按 `(domain, hydrate_group)` 收集同域原子 `CguProduct` + 显式输入（来自 `Embed`/`Sidecar`/`Bridge` 产出的合成数据 CGU），执行对应目标链接器（ELF64 三路径或 Wasm32 合并器）。
2. **`Embed` vs `Sidecar` 一键切换零重编**：将 `hydrate.sidecar(plugin, ...)` 改为 `hydrate.embed(plugin, ...)` 时，仅改变水合图节点缓存键，**上游所有宿主 CGU 与 Wasm CGU 缓存 100% 命中，0 个函数重编译**！
3. **`ExtractMeta`**：以只读流式读取已定址产物，抽取出定址符号表/调试索引/性能映射表供下游节点使用（并为二期 SPO 反向探针注入预留完整无环拓扑）。
4. **`Bridge`**：依据前端已冻结的 `interface_hash` 生成只读分发/绑定表（如 `^attrs.pipeline.multiversion([.avx512, .avx2, .scalar])` 生成读取 `__flurry_cpu_features` 的 3 槽分支/间接跳转桩），严禁创造前端未声明的新公开类型。
5. **原子发布纪律**：所有 `EmitSlot` 先落盘至输出同目录私密临时文件 `.luna-hydrate-<pid>-<seq>.tmp`，完成 `fsync` 与可选 SHA-256 自检后一次性 `rename` 替换目标，任何失败绝不损坏上一次可用产物。

---

## 四、三路径 `luna_hydrate` ELF64 链接器详细设计

### 4.1 四条全域硬门禁（三条路径统一执行）

所有错误以规范错误枚举 `HydrateErr`（`PascalCaseErr` + `PascalCase` 变体）交付：

```flurry
pub enum HydrateErr {
    UnresolvedSymbol,
    DuplicateStrongSymbol,
    InterfaceHashMismatch,
    CertifiedBoundExceeded,
    TargetFeatureMismatch,
    HydrationGraphCycle,
    CorruptProductFormat,
    BudgetExhausted,
    ExternalObjectUnsupported,
    IoFailed,
}

derive Clone, Copy, Eq, Debug for HydrateErr;
```

1. **零悬空引用门禁**：所有存活 CGU 的 `ImportedRef` 必须在全局符号表中唯一闭合（Flurry 原子无 C 弱符号歧义；重复强定义直接报 `DuplicateStrongSymbol` 并附双源路径）；
2. **契约与 `CertifiedBound` 硬门禁**：逐项核对 `interface_match`、`target_feature_gate`、`layout_match` 与 `certified_max_frame`（`actual_frame_bytes <= bound_bytes`），任何 IPRA/重编码候选一旦试图增大栈帧突破上界立即拒绝；
3. **绝对确定性门禁**：`threads=1 == threads=N`，且 **Path 2 与 Path 3 产出逐字节 100% 比特相同**；
4. **零 Flurry TLS 门禁**：校验全部来自 Flurry CGU 与 `flurry_rt` 的节区中 **`.tdata`/`.tbss` 条目数 == 0、0 个 `TPOFF` 重定位**（仅允许外部 C FFI `.o` 引入独立 C TLS 段）。

---

### 4.2 Path 1：Dev 增量热补丁路径（`Wild` 风格，`path_hotpatch.fl`）

专为高频修改-编译-测试循环（搭配 Track 1 `TPDE`）设计，实现单函数改动 **< 1–3 ms** 的端到端水合闭环：

1. **首次链接布局（预留 Slack + 间接跳转槽）**：
   - 将每个原子 CGU 的 `.text` 分配为其实际尺寸上取整至 64B 并附带 **+25% 松弛区（最小 +64B 填充 `0xCC` `int3`）**，`.rodata`/`.data` 同样附带 +25% 松弛；
   - 在独立只读可执行页 `.flurry.hotpatch_plt` 为每个导出函数分配 8 字节定长槽位（`jmp rel32` 5B + 3B `nop`；或通过 8B `.got.hotpatch` 间接槽），所有跨 CGU 调用均指向目标跳转槽（CGU 内部局部跳转仍保持直接 `rel32`）；
   - 同步写入紧凑伴随状态文件 `<output>.flpatch`（`mmap` 映射索引表：`CguAtomKey -> { vaddr, file_off, alloc_cap, text_len, plt_slot_idx, outbound_relocs, export_hash }`）。
2. **增量热补丁流程（编辑 1 个函数）**：
   - 驱动仅使用 `TPDE` 重编 1 个脏 CGU，耗时 ~0.2 ms；
   - `path_hotpatch` 对比 `.flpatch`：若 `dirty.text_len <= entry.alloc_cap`、导出集合与 `interface_hash` 未增删、且无新增外部未解析符号：
     * 直接向已预留文件区间 `pwrite` 新机器码与尾部 `0xCC` 填充；
     * 仅按脏 CGU 自身的 `outbound_relocs`（典型 2–10 条）查只读 `.flpatch` 符号表原地重定位——**0 个调用方 CGU 需要重修补**（因跳转槽地址不变！）；
     * 若函数落入新 slack 槽，只需原子改写 1 条 5B `plt_slot` 跳转目标；
     * 更新 `.flpatch` 摘要并 `fdatasync`，全程无需重写 ELF 头/节表/其他 CGU！
3. **显式安全回退触发条件（无缝回退至 Path 2/3 全量重排）**：
   - 脏 CGU 新尺寸超过预留 `alloc_cap` 且当前页段无可用相邻 slack；
   - 新增/删除导出符号、修改 `^attrs.pipeline.section` 归属、新增外部 `.so`/`.a` 依赖；
   - 累计热补丁次数导致松弛碎片率 > 40% 或触发 Release 构建。

---

### 4.3 Path 2：Release 全并行内存路径（`mold` + `Propeller` 风格，`path_parallel.fl`）

无 C `.a` 静态库顺序与弱符号包袱，7 个高度数据并行阶段全部跑在 `parallel_kit.ThreadPool` 上：

1. **Stage 1 — 并行只读 `mmap` 载入**：按排序后的 `CguAtomKey` 给所有输入原子分配连续确定性序号 `InputCguId (0..N-1)`，全核并行打开 `.flprod`（映射 Region 0+1）。
2. **Stage 2 — 无锁 CAS 全局符号表（`symtab.fl`）**：
   - 预分配 2 的幂开放寻址表（装载因子 $\le 0.5$），每槽 1 个 `AtomicU64` 打包 `[state_rank: 4 | input_cgu_idx: 28 | sym_local_idx: 32]`；
   - 插入规则：`rank = (is_defined_strong: 3 > is_cffi_weak: 2 > is_undef_ref: 1 > empty: 0)`；同级定义时用 CAS 按最小 `(input_cgu_idx, sym_local_idx)` 确定性打破平局，若两者皆为 Flurry 强定义则立即记录冲突诊断。
   - **线程调度无关性**：最终每槽胜出者只取决于排序后的输入序号，保证 `threads=1 == threads=N`。
3. **Stage 3 — 并行 Mark-Sweep 死代码裁剪（GC）**：
   - 从根集合（`_start` / `main` / 导出公共符号 / `^attrs.abi(.c)` 导出 / 测试入口）出发，通过工作窃取无锁队列沿 `ImportedRef` 边标记可达 `InputCguId`（每 CGU 1-bit 原子位图）；不可达原子（含未使用的 `flurry_rt` 原语！）直接丢弃。
4. **Stage 4 — 并行 Safe ICF（相同代码/常量折叠）**：
   - 对全部 `icf_eligible` 的只读节区按 `SectionToc.canonical_content_hash` 分桶；
   - 若多个函数哈希相同且无外部地址依赖（`address_taken == false`），直接全部折叠至桶内 `InputCguId` 最小的标准代表（Canonical Leader）；若 `address_taken == true`，保留 5B 唯一跳转桩（保持函数指针相等语义不破）并共享大主体。
5. **Stage 5 — 闭合调用图自底向上全域 IPRA（`ipra.fl`）**：
   - 基于存活 CGU 的 `IpraFnSummary.direct_callees` 构建扁平 CSR 调用图并运行迭代式 Tarjan SCC（复用 `verify/src/scc.fl` 范式）；
   - 按 **SCC 逆拓扑序（叶子 → 根）** 并行按层传播精确物理寄存器破坏位图：
     $$\text{Clobber}(f) = \text{LocalClobber}(f) \;\lor\; \bigvee_{g \in \text{Callees}(f)} \text{Clobber}(g)$$
     （非平凡递归 SCC 内部取组件并集；任意外部 C FFI / 间接调用保守置 SysV 全 caller-saved 位）；
   - 对携带 `frozen_mach_ir` 或 `PatchPointEntry` 的 `FlurryFast` CGU：消除调用点多余 callee-save 栈保存/恢复，重算 `actual_frame_bytes` 并强制断言 **`actual_frame_bytes <= certified_bound_bytes`**（单调收缩绝不突破上界！）。
6. **Stage 6 — 零反汇编 `Ext-TSP` 热冷布局 + PLDI '22 数据排布（`layout_ext_tsp.fl`）**：
   - 直接读取 Region 0 的 `BbLayoutEntry` 与 `BbEdgeSummary`（**零机器码反汇编**！）；
   - 使用 **ASPLOS '23 Propeller `Ext-TSP`** 目标函数合并基本块/函数链：
     $$S(\pi) = \sum_{(u,v) \in E} w(u,v) \cdot \text{score}\bigl(\text{dist}_\pi(u, v)\bigr)$$
     其中：
     - $\text{dist} = 0$（直落 fall-through）：$\text{score} = 1.0$；
     - $0 < \text{dist} \le 1024$（正向短跳）：$\text{score} = 0.1 \cdot (1 - \text{dist} / 1024)$；
     - $-640 \le \text{dist} < 0$（反向循环跳）：$\text{score} = 0.1 \cdot (1 - |\text{dist}| / 640)$；
     - 其余：$\text{score} = 0$。
   - 贪心链合并（相等增益按字典序最小的 `(InputCguId, bb_idx)` 确定性打破平局）后，将全部热链连续打包至 `.text.hot`（优先 2 MiB / 4 KiB 连续页，锁定 32 KiB L1 I-Cache），常规代码放 `.text`，冷路径放 `.text.cold`（`^cold` 错误/转义/OSDCU thunk）；
   - 数据段基于共访边（PLDI '22 近似算法）将高频共访 `.rodata` 表（如 UTF-8/JSON 向量常量）聚拢至同一 64B 缓存行。
7. **Stage 7 — 精确虚拟地址定址、并行重定位与直接 ELF64 发射**：
   - 按确定性段序（`RO RX RW` 三段或四段分离 `PF_R` / `PF_R|PF_X` / `PF_R|PF_W`，附 `PT_GNU_STACK (RW, 不可执行)` 与 `PT_GNU_RELRO`）计算所有节区与符号的精确 `vaddr` 与 `file_off`；
   - `ftruncate` + `mmap(PROT_READ|PROT_WRITE)` 预分配输出文件，全核并行拷贝节区字节并应用全部 `R_X86_64_*` 重定位；计算全文件内容 `NT_GNU_BUILD_ID`（SHA-256），写入 ELF64 头部与节头表，`fsync` + 原子 `rename`。

---

### 4.4 Path 3：超大规模工程有界内存流式路径（`--hydrate-mem-budget`，`path_streaming.fl`）

彻底根治传统链接器（包括全内存并行链接器）在数千万行/数十 GB 调试信息工程下耗尽 30–60 GiB 内存导致 OOM 的老大难问题。当估算总载荷+调试体积超过 `--hydrate-mem-budget`（默认自动阈值为系统可用内存的 35%，或用户显式指定如 `--hydrate-mem-budget 512MiB`）时自动切入：

```mermaid
flowchart LR
    IN["N 个 .flprod 输入文件 (总代码+调试可达数十 GB)"]
    PA["Phase A: 仅头部流式扫描 (Region 0)\n符号消解 + GC + 零载荷哈希 ICF + 紧凑位图 IPRA + Ext-TSP + 全域定址\n峰值内存: O(|Syms| + |CGUs|*128B)"]
    PB["Phase B: ftruncate + 分窗并行 Relocate & pwrite (Region 1)\nAtomicUsize 硬背压 + 线程局部可重置 Arena\n峰值载荷内存: O(threads * chunk_budget)"]
    PC["Phase C: 独立单遍流式 DWARF 管线 (Region 2)\n4 MiB 环形缓冲顺序拼接 / 直出 .debug\n峰值调试内存: O(1) 常数级"]
    OUT["100% 比特一致 ELF64 (+ 可选 .debug)"]

    IN --> PA --> PB --> PC --> OUT
```

#### Phase A — 轻量头部流式扫描（0 字节机器码/调试载荷常驻）

- 以固定批大小（`HEADER_BATCH = 256`）对每个 `.flprod` **仅 `pread` 前 `region0_bytes` 字节**（绝不 `mmap` 或读取 Region 1 与 Region 2！）；
- 用与 Path 2 **完全相同的算法与平局打破规则**执行：
  1. 无锁 CAS 符号消解；
  2. 并行 Mark-Sweep GC；
  3. **零载荷内容哈希 Safe ICF**：直接使用 Region 0 中预先计算好的 `SectionToc.canonical_content_hash` 进行分桶合并（若某哈希桶发生极罕见碰撞疑虑，仅对该桶两文件按需流式比对字节后即刻释放）；
  4. **逆拓扑紧凑位图 IPRA**：仅依赖 16B/函数的 `IpraFnSummary`（100 万函数仅 16 MiB RAM）；
  5. **零反汇编 `Ext-TSP` 排布**：仅依赖 Region 0 的 `BbLayoutEntry` 与 `BbEdgeSummary`；
  6. 全量 `HydrationContract`（含 `CertifiedBound`）核验与精确 `(vaddr, file_off)` 冻结定址！

#### Phase B — 固定偏移分窗并行重定位与 `pwrite` 发射（严守 `AtomicUsize` 内存背压）

```flurry
use std.prelude.*;
use std.sync.{AtomicOrdering, AtomicUsize, Send, Sync}

-- 线性内存预算凭证：编译期强制在 pwrite 完成后归还字节配额，杜绝异常路径泄漏背压水位
pub struct MemBudgetLease {
    budget: *AtomicUsize,
    reserved_bytes: usize,
}

impl Linear for MemBudgetLease {}

pub struct StreamBudget {
    pub limit_bytes: usize,
    in_use: AtomicUsize,
}

unsafe impl Send for StreamBudget {}

unsafe impl Sync for StreamBudget {}

impl StreamBudget {
    pub fn try_acquire(*self, bytes: usize) -> &self ?MemBudgetLease {
        var current = self.in_use.load(AtomicOrdering.acquire);
        while true {
            let next? = current.checked_add(bytes) else { return null; }
            return null while next > self.limit_bytes.*;
            self
                .in_use
                .compare_exchange_weak(
                    current,
                    next,
                    AtomicOrdering.acq_rel,
                    AtomicOrdering.acquire,
                ) match {
                _! => return MemBudgetLease { budget: self.in_use.ref, reserved_bytes: bytes },
                error e => current = e.current(),
            }
        }
        null
    }

    pub fn release(lease: MemBudgetLease) {
        let MemBudgetLease { budget, reserved_bytes } = lease;
        let _ = budget.fetch_sub(reserved_bytes, AtomicOrdering.release);
    }
}
```

- 按 Phase A 算定的精确总字节数 `ftruncate(out_fd, total_loadable_bytes)`，先行写出 ELF64 头、PHDR、`.plt`/`.got`/`.dynamic`/`.symtab`/`.strtab`；
- 将存活 CGU 按确定性序号切分为若干 `StreamWindow`，每窗载荷上限 `chunk_budget = min(16 MiB, mem_budget / (2 * threads))`；
- 工作线程向 `StreamBudget` 申请 `MemBudgetLease`（满载时优雅等待其他窗口释放）→ 将本窗内 CGU 的 Region 1（代码/数据/重定位）读入线程局部可重置 Arena → 查只读冻结全局地址表原地应用重定位 → 直接 `pwrite(out_fd, buf, exact_file_off)` → 立即 `arena.reset()`（超阈值缓冲区调用 `MADV_DONTNEED` 归还 OS 页）并 `StreamBudget.release(lease)`；
- 峰值载荷 RSS 严格封顶于 $O(\text{threads} \times \text{chunk\_budget})$（典型 8 线程 × 8 MiB = 64 MiB 载荷窗！）。

#### Phase C — 独立单遍流式 DWARF / 调试管线（`dwarf_stream.fl`）

- 传统链接器 80%+ 内存耗在构建全程序 DWARF DIE 树与字符串去重哈希；`luna_hydrate` 将调试发射彻底剥离为独立尾阶段：
  - 按存活 CGU 的确定性序号逐一流式打开 Region 2，通过固定 4 MiB 输出环形缓冲顺序重定位每个 CU 的 `DW_AT_low_pc`/`DW_AT_high_pc` 与 `.debug_line` 起始地址（查只读全局 vaddr 表，零 DIE 树解析）；
  - `.debug_str` 采用单遍分片指纹去重或按需流式拼接；
  - 若配置 `--debug-output separate` / `Sidecar`：直出独立 `<out>.debug`（或 `.dwp`）并向主程序回填 4B CRC32 `.gnu_debuglink` 与共享 32B `NT_GNU_BUILD_ID`；
  - 若配置 `--debug-output embedded`：直接流式追加至输出 ELF 尾部，最后一次性写入最终 Section Header Table！

#### 比特级确定性证明（Path 2 == Path 3）

| 产物字节区间 | 为何 Path 2 与 Path 3 100% 比特一致 |
|---|---|
| 全局符号表与存活 CGU 集 | 两者输入排序键（`CguAtomKey` 字典序）相同，CAS 优先级仅依赖排序序号，GC 集合与调度无关 |
| Safe ICF 折叠结果 | 两者均按 `canonical_content_hash` 分桶并选择桶内最小 `InputCguId` 为 Leader |
| IPRA 破坏位图与帧收缩 | 两者均运行同一迭代式 Tarjan SCC（组件内按 ID 排序）逆拓扑传播 |
| `Ext-TSP` 块/函数顺序与全部 `vaddr`/`file_off` | 两者消费同一份 Region 0 `BbLayoutEntry`/`BbEdgeSummary`，平局均按最小 `(InputCguId, bb_idx)` 打破 |
| 节区内容与重定位结果 | 每个 CGU 的写回偏移互不相交（只写自己被分配的 `[file_off .. file_off + len]`），并行 `mmap` 写与分窗 `pwrite` 在同一偏移写入完全相同的字节 |
| DWARF 调试段与 Build-ID | 均按存活 CGU 排序序号顺序拼接，Build-ID 按固定顺序流式分块对已定址节区计算 SHA-256 |

---

### 4.5 外部 C FFI ELF64 导入器（`.o` / `.a` / `.so`，`cffi_import.fl`）

- **纯 Flurry 零外部依赖基线**：当项目未声明任何 `^attrs.ffi.link` 外部库时，发射**零 `PT_INTERP`、零 `.dynamic`、零 `libc`、零 `crt*.o`** 的纯静态/静态-PIE ELF64 原生可执行文件，入口直指 `flurry_rt._start`。
- **按需无缝兼容 C FFI**：一旦项目链接 `libc`/`libm`/第三方 `.o`/`.a`/`.so`：
  1. 复用 `packages/object_kit` 解析 `.o`（`ET_REL`）并转换为内部 `ExternalObjUnit`（支持全套 `R_X86_64_{64,PC32,PLT32,32,32S,GOTPCREL,GOTPCRELX,REX_GOTPCRELX,PC64,TPOFF32,GOTTPOFF}`，包括 C 代码自带的 TLS 段）；
  2. 复用 `packages/archive_kit` 解析 `.a`，仅按需拉取解析当前未定义符号的成员（遵守传统归档迭代闭环）；
  3. 读取外部 `.so`（`ET_DYN`）的 `.dynsym`/`.dynstr`/`.gnu.version_d` 获取导出动态符号，自动合成 `PT_INTERP`（`/lib64/ld-linux-x86-64.so.2`）、`.dynsym`、`.dynstr`、`.gnu.hash`、`.rela.dyn`、`.rela.plt`、`.plt`（支持 Intel CET `endbr64` 16B 标准槽）、`.got`、`.got.plt` 与 `.dynamic`（`DT_NEEDED`/`DT_SYMTAB`/`DT_STRTAB`/`DT_GNU_HASH`/`DT_PLTGOT`/`DT_JMPREL`），全程依然**零调用系统 `cc`/`ld`**！

---

## 五、CGU 原生 `flurry_rt` 纯 Flurry 运行期设计

`flurry_rt` 彻底取代外部黑盒 `libcompiler_rt.a`、`crt1.o`/`crti.o`/`crtn.o` 与 `backend_llvm` 中的内联 LLVM 构造脚本（`cont_rt.fl`、`rt_*.fl`）。核心架构突破：**`flurry_rt` 的每一个函数都是普通的原子 CGU（`EntryRole.rt_primitive`）**。

### 5.1 五大子模块精确职责与 `backend_llvm/src/rt_*.fl` 全量收编映射

| `flurry_rt` 模块 | 吸收来源 / 取代对象 | 纯 Flurry 实现核心细节 |
|---|---|---|
| **`start_linux_x86_64.fl`** | 取代 `crt1.o`/`crti.o`/`crtn.o`、LLVM `stack_probe`、`runtime_abort` | 1. `_start`（裸入口 `^attrs.codegen.naked`，与 `^attrs.codegen.max_frame` 一并登记于 Spec 01 `library/attrs`）：从初始 `%rsp` 读取 `argc`、`argv`、`envp` 与 `auxv`（提取 `AT_PAGESZ` 存入私有静态只读字 `__flurry_page_size`，执行一次 `cpuid` 填充 `__flurry_cpu_features`），在 OS 主栈上零初始化 64B 根 `TaskContext`（**零 TLS！**），调用 Flurry `main`，返回值经 `std.platform.linux.exit_group(code)`（内部于 `library/std` 调用 `unsafe { std.asm.X86.syscall1'intrinsic(231i64, code) }`，`SYS_exit_group`）退出；<br>2. `flurry_stack_probe`：当 `FrameLayout.total_frame_bytes > 4096` 时逐 4 KiB 触页防跳越 guard page；<br>3. `flurry_runtime_abort`：经 `std.platform.linux.write_raw` 向 fd 2 写入简短诊断并触发 `ud2` / `std.platform.linux.exit_group(134i32)`，直接支撑 `DefaultAllocator` OOM 零 `AllocErr` 范式 |
| **`osdc_{switch,stack,unwind,lifecycle}.fl`** | 全量纯 Flurry 收编 `compiler-neo/backend_llvm/src/{runtime_abi,rt_switch,rt_stack,rt_unwind,rt_start,rt_resume,rt_yield,rt_cancel,rt_evidence}.fl` | 1. 逐字节保留 Proposal 0004 ABI：`TaskContext`（64B 对齐）、`DropNode`（32B）、`StackPoolVtable`（24B）、`StackReceipt`（24B）、`EvidenceBinding`（48B）、`ContFrame`（256B 保留区）、`flurry_ctx_switch`/`flurry_ctx_seed`/`flurry_ctx_trampoline`（64B 帧）；<br>2. **彻底去除 `libc` 依赖**：将旧 `cont_rt.fl` 对 `pthread_self`/`getpagesize`/`mmap`/`mprotect`/`munmap` 的 C FFI 调用全部替换为经 `std.platform.linux`（底层由 `library/std` 调用 `std.asm.X86.syscall*'intrinsic`）直发的 Linux x86_64 原生系统调用（`SYS_gettid = 186`、`__flurry_page_size`、`SYS_mmap = 9`、`SYS_mprotect = 10`、`SYS_munmap = 11`），使 100 万 `BoundedStackPool<1024usize>` 协程可在纯零 `libc` 静态 ELF 上全速运行！ |
| **`soft_arith.fl`** | 取代 `libcompiler_rt.a` 算术原语 | 纯 Flurry 实现：`flurry_udivti3` / `flurry_sdivti3` / `flurry_umodti3` / `flurry_smodti3` / `flurry_muloti4`（64 位硬件 `div` 快速路径 + Knuth Algorithm D）；IEEE-754 `f16`/`bf16` 软件加减乘除与转换（无 F16C/AVX512-FP16 时自动拉取）；宽 `BitVec<N>`（$N > 128$）跨字移位、切片、拼接与 `popcnt`/`clz`/`ctz` |
| **`mem_ops.fl`** | 取代 `libc`/`compiler-rt` 内存函数 | 纯 Flurry + `std.simd`（底层经 `library/std` 映射到 `std.asm.X86`）+ `^attrs.pipeline.multiversion([.avx512, .avx2, .scalar])` 实现 `flurry_memcpy` / `flurry_memmove` / `flurry_memset` / `flurry_memcmp`：$\le 32$B 首尾重叠无分支快路（高优先级进入 `InlineSummary` 内联进热循环！）；33–256B AVX2/AVX-512 展开块拷贝；$> 256$B 对齐流式拷贝/ERMS `rep movsb` |
| **`atomics.fl`** | 取代 `libatomic` / LLVM 128-bit 原子库 | 目标含 `cmpxchg16b` 时直降 `lock cmpxchg16b`；无硬件支持时提供按地址哈希的 64 槽缓存行对齐条带自旋锁回退 |

### 5.2 CGU 原生化带来的三大结构红利

1. **无缝参与 `FlowIR` 跨 CGU 内联**：所有 `flurry_rt` 函数正常发布只读 `InlineSummary`——热循环中的小 `flurry_memcpy(dst, src, 16)`、`flurry_u128_mul` 与 `flurry_cont_operation` 自动内联消除调用开销；
2. **无缝参与水合期 IPRA**：`flurry_rt` 原语（如 `flurry_c_barrier_push`、`flurry_find_operation`、`flurry_udivti3`）经由 `IpraFnSummary` 暴露极小物理寄存器破坏集，调用方不再因调用运行期辅助而白白溢出一整排向量寄存器；
3. **精确纳入 `bounded_stack_bytes` 单飞反射**：`ensure_cgu_facts` 遍历目标协程静态调用闭包时，把被调用的 `flurry_rt` 原子（如 `flurry_udivti3` 或 `flurry_memcpy`）与其他用户函数一视同仁地算入机器帧深，彻底消灭“外部 `.a` 黑盒栈深不可知导致 `BoundedStackPool` 静默溢栈”的隐患！

---

## 六、基准测试套件与全链路验收框架（Benchmark & Acceptance Harness）

严格遵守 Proposal 0013 §一与 §十的防过拟合、零 cherry-pick 纪律，所有脚本固化于 `development/bench_native.py`（由 M3/M4 落地，不修改语言语义，仅采集可复现证据）。

### 6.1 固定基准矩阵

| 基准分组 | 具体目标与仓库锚点 | 对比基线 | 硬性达标门槛 |
|---|---|---|---|
| **A. `debug` 编译速度套件** | 1. `compiler-neo` 全量自举（冷启动 post-IIR + 水合，及单函数编辑热增量）<br>2. `packages/json_kit_neo` 全量编译+测试链接<br>3. 6 包 `library/` sysroot 检查+原生测试构建 | 同机 `LLVM -O0` + 系统 `ld`（剥离前端共享缓存，精确计时 post-IIR 后端 + 链接全阶段） | **冷启动 $\ge 20\times$**；单函数热增量 **< 5 ms**（Path 1 `Wild`） |
| **B1. `max-opt` 极限热点靶场** | 1. `std.text.utf8`（`library/std/text/utf8.fl`：ASCII / 混合多字节 / 错误恢复验证与解码）<br>2. `json_kit_neo`（`packages/json_kit_neo/src/{reader,writer,codec}.fl`：大体积真实 JSON 解析与序列化）<br>3. `BitVec` & 匹配自动机内核（`packages/automata`、`BitVec` 打包/切片/`pext`/`pdep`） | 同机同 CPU 特性 `LLVM -O3 --native-target`（分别报告 **默认 `max-opt`** 与 **`max-opt` + 已验真后验规则包** 两档） | **较 `LLVM -O3 --native-target` 快 $\ge 20\%$**（同时记录指令数、spill 次数与帧大小） |
| **B2. `max-opt` 综合通用基准集** | 1. `compiler-neo` 自举自身运行期负载（词法/语法/Elab/Verify/FlowIR/MachIR 编译 `library/std`）<br>2. OSDC 1,000,000 并发 `BoundedStackPool<1024usize>` 协程创建/恢复/OSDCU 取消吞吐与延迟<br>3. 通用算法与容器（`soa_kit`、`hash_kit`、`btree`、`lz_compress`、`crypto_hash`、`regex_engine`） | 同机同 CPU 特性 `LLVM -O3 --native-target` | **综合基准集几何平均快 $\ge 5\%$**（不许用单点微基准替代全集） |
| **C. 流式水合 RSS 压测** | 合成 + 真实大规模压测包（50,000 原子 CGU + 4 GiB 合成 DWARF 流） | Path 2 全内存 vs Path 3 `--hydrate-mem-budget 512MiB` | 1. Path 3 `MaxRSS <= 512 MiB * 1.15`；<br>2. **`sha256(Path2) == sha256(Path3)`**；<br>3. **`sha256(j=1) == sha256(j=N)`** |
| **D. 零外部依赖与 0-TLS 门禁** | 纯 Flurry 产物（含 1M 协程可执行文件与 Stage-2 `luna`） | `readelf -d / -S / -r / -s` 静态符号审查 | **0 `libLLVM`、0 `libc`（纯 Flurry）、0 `crt*.o`、0 Flurry/rt ELF TLS 符号、0 `TPOFF`** |

### 6.2 可复现测量协议（杜绝噪声与测量偏差）

1. **硬件与环境锁**：固定单逻辑核或固定 NUMA 核集（`taskset -c`），记录 CPU 型号、内核版本、频率策略与 AVX2/AVX-512 标志；编译速度测并发满核（遵守 `AGENTS.md` §6 反 OOM 水位）与单核两档。
2. **统计学采样**：每个基准先预热 2 轮，再独立拉起 $K = 9$ 轮进程 × 每轮 15 次交替采样（交错运行 `flurry_max_opt` 与 `llvm_o3` 抵消温度/降频漂移），统一报告 **中位数、`[min, max]`、IQR 与 95% Bootstrap 置信区间**；跨套件汇总采用**几何平均加速比（Geomean Speedup）**。
3. **归因微架构证据**：同步通过 `perf stat` 采集 `instructions`、`cycles`、`IPC`、`L1-icache-load-misses`、`branch-misses`，并由编译器自报 `spill_reloads_total` 与 `frame_bytes`，验证加速来自真实结构红利（规则包 SIMD 压缩 + LOSPRE/SPL-DP 降 spill + IPRA + `Ext-TSP` I-Cache 收敛），而非偶然对齐运气。

### 6.3 零 LLVM 自举固定点验收门禁（Stage-1 → Stage-2 → Stage-3）

M4 封板必须一次性无人工干预跑穿以下全自动自举闭环：

```text
Step 1 [Stage-0 -> Stage-1]:
  使用 Stage-0 (./target/release/luna, Rust LLVM 驱动) 编译启用纯 Flurry 原生后端且剔除可选 `luna_backend_llvm` 依赖的 compiler-neo/luna
  产出零 LLVM 依赖的 Stage-1 原生二进制 -> stage1/luna
  门禁: readelf -d stage1/luna 确认 0 libLLVM、0 外部 cc/ld 运行期依赖

Step 2 [Stage-1 -> Stage-2]:
  使用 stage1/luna (100% 纯 Flurry 零 LLVM!) 以 --backend=max-opt 自举编译 compiler-neo/luna -> stage2/luna
  门禁: 零错误、零外部 cc/ld 调用、零 CertifiedBound 违例、全量 1,482+ 测试经 stage1/luna 原生编译运行 100% 绿灯

Step 3 [Stage-2 -> Stage-3 固定点校验]:
  使用 stage2/luna 以 --backend=max-opt 再次自举编译 compiler-neo/luna -> stage3/luna
  门禁: sha256(stage2/luna) == sha256(stage3/luna)  (100% 比特级可复现自举固定点!)

Step 4 [三方行为对拍回归]:
  在 stage2/luna 与 Stage-0 LLVM oracle 上运行全量 differential testing (TPDE == max-opt == backend_llvm)
  门禁: 0 语义偏差，所有基准套件达成 debug >= 20x、max-opt 综合 >= +5% / 极限 >= +20%
```

---

## 七、M1 / M3 / M4 逐文件实施路线汇总

| 里程碑 | 本规格覆盖交付 | 关键验收检查点 |
|---|---|---|
| **M1** | `flurry_rt` 骨架与 `abi_types.fl`、`osdc_*.fl` 接口定型；`luna_hydrate/src/{ids,errors,product_format,graph,display}.fl` 落地 | `.flprod` 读写回环与 S-expression `Display` 单测通过；`HydrationGraph` 环检测与 5 原语拓扑调度通过 |
| **M3** | `flurry_rt` 全五模块纯 Flurry 零 `libc` 落地；`luna_hydrate` Path 1（`Wild` 热补丁）+ Path 3（流式三阶段）+ 基础 ELF64 直出 + C FFI 导入器 | 零 `libLLVM`/零 `cc`/`ld` 跑通全量语言测试、1M `BoundedStackPool` 协程与 `Stage-1 -> Stage-2`；**`debug >= 20×`**；512 MiB 预算流式水合不 OOM 且与内存路径比特一致 |
| **M4** | `luna_hydrate` Path 2（`mold` 并行）+ 全域 IPRA（含 `CertifiedBound` 守卫）+ `Ext-TSP` 零反汇编布局 + `wasm_merge` + `dwarf_stream` 分离调试；`development/bench_native.py` 全量验收 | **`max-opt` 综合 $\ge +5\%$ / 极限 $\ge +20\%$**；`Path 2 == Path 3`、`threads=1 == threads=N`；**`sha256(Stage-2) == sha256(Stage-3)`** 零 LLVM 固定点通过 |
