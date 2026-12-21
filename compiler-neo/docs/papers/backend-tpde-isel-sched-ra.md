# 后端前沿论文机制档案（一）：TPDE 极速单遍编译、可验证指令选择、三档 SSA 寄存器分配与微架构指令调度

> **文档定位**：面向 [Proposal 0013](../../../docs/proposal/0013-pipeline-projection-and-native-compilation-stack.md) §六的实施级技术机理档案，服务 `luna_mach_ir`、`target_x86_64` 与 `target_wasm` 后端研发与设计评审。
> **核心目标**：将关键顶会/顶刊论文的精确算法、数学不变量、复杂度上界、边界退化条件与 **Flurry 面向数据设计（DOD）** 落地映射完整固化，使下游实现者无需重复通读原始论文即可直接编码。
> **权威语义边界**：所有 Flurry DOD 映射严格遵循 [`AGENTS.md`](../../../AGENTS.md) §5（无 `Option`/`Result`、点分隔路径、`PascalCaseErr` 错误枚举、运行时依赖 allocator 与 `DecideAllocErr`、零 `undef`/`poison`、`CertifiedBound` 单调帧上界）及 `flurry-dod-programming` 规范。

---

## 目录

1. [TPDE（CGO '26）：面向 $\ge 20\times$ Debug 吞吐的单遍融合后端](#1-tpdecgo-26面向-ge-20times-debug-吞吐的单遍融合后端)
2. [可验证指令选择与规则合成：Crocus（ASPLOS '24）、Isaria（ASPLOS '24）与 ACT（OOPSLA '26）](#2-可验证指令选择与规则合成crocusasplos-24isariaasplos-24与-actoopsla-26)
3. [三档融合 SSA 寄存器分配：SPL 文法 DP、有界 Unison、SSA 弦图解耦与线性时间校验器](#3-三档融合-ssa-寄存器分配spl-文法-dp有界-unisonssa-弦图解耦与线性时间校验器)
4. [指令调度：CC '22 图归约、压力感知 Pre-RA 列表调度与 x86-64 微架构 Post-RA 保留表调度](#4-指令调度cc-22-图归约压力感知-pre-ra-列表调度与-x86-64-微架构-post-ra-保留表调度)
5. [跨机制交互契约与参考文献](#5-跨机制交互契约与参考文献)

---

## 1. TPDE（CGO '26）：面向 $\ge 20\times$ Debug 吞吐的单遍融合后端

- **核心文献**：Tobias Schwarz, Tobias Kamm, Alexis Engelke. *TPDE: A Fast Adaptable Compiler Back-End Framework*. CGO 2026 (`arXiv:2505.22610`).
- **在 Flurry 中的定位**：承担 `debug` / `-O0` 档位及增量/Comptime-JIT 快速通道，跳过重型 `MachIR` 构图，直接从轻量规范化后的 `FlowIR` 单遍直出 `x86_64` 机器字节流、紧凑重定位与行号调试表并封入 `CguProduct`。

### 1.1 为什么能稳定突破 $\ge 20\times$ vs `LLVM -O0`

TPDE 论文实测在单线程消费 LLVM-IR 时已比 `LLVM -O0` 快 **8–24×**，且生成代码性能保持在 `LLVM -O0` 的 $\pm 9\%$ 区间内。其根本原因在于消除了传统后端（SelectionDAG / GlobalISel → MachineInstr → RegAllocFast → MCInst → MCAssembler → ELFObjectWriter）的 **5–7 次中间 IR 物化与多遍遍历**。在 Flurry 中，叠加以下四项结构红利后，冷/热编译吞吐对 `LLVM -O0 + ld` 形成远超 $20\times$ 的结构性优势：

1. **零 LLVM-IR 序列化/构造税**：直接消费内存中的扁平 SoA `FlowIR`；
2. **原子 CGU 无锁函数级并行**：每个函数 CGU 独立运行 TPDE，线程间零共享可变状态；
3. **零 `.o` 往返**：直接向 `CguProduct` 发射已编码字节流与紧凑重定位表；
4. **增量热补丁水合**：配合 `luna_hydrate` 的 `Wild` 路径（见档案二），单函数编辑仅重编 1 个原子 CGU 并原地修补二进制。

### 1.2 轻量预分析遍（Lightweight Pre-Analysis Pass）

TPDE 将所有必须全局预知的信息压缩为 **仅 1 遍 $O(|V| + |E|)$ 线性预分析**，绝不构建支配树、SSA 干涉图或通用数据流不动点：

1. **RPO 块序与循环森林（Loop Forest）构建**：
   - 在通用 SSA IR（如 LLVM-IR）上，TPDE 通过一次基于显式栈的深度优先遍历（DFS）计算基本块的逆后序（RPO）编号 `block_idx: u32`，同时识别回边并构建自然循环森林（`Loop { begin_block, end_block, parent, level }`）；
   - 通过局部重排保证同一循环体内的基本块在 RPO 编号空间中占据连续闭区间 `[loop.begin, loop.end]`，使得任意值在循环内外的活跃判定退化为简单的整数区间比较。
2. **粗粒度最后使用点与引用计数（Last-Use & Refcount）**：
   - 预分析遍按 RPO 线性扫描每个指令的操作数，对每个 IR 值 $v$ 维护：
     - `last_full_use_block: u32`：值 $v$ 最后一次被使用的块编号（若某使用位于循环 $L$ 内部且 $v$ 定义在 $L$ 外部，则将 `last_full_use_block` 向上延展至覆盖最外层仍跨越该值的循环终点 `L.end`，确保值在循环回边期间不被提前释放）；
     - `ref_count: u32`：值 $v$ 的总使用次数（用于单块内或末块内到达 0 时即时回收物理寄存器）；
     - `local_only: bool`：若 $v$ 的所有使用均在定义块内，则标记为块局部值，永远不必为跨块存活预留固定槽位；
     - `cross_block_in_inner_loop: bool`：标记定义于内层循环且跨多块使用的值（尤其是循环头 $\phi$ / 归纳变量），作为固定寄存器（Fixed Register）启发式的候选。
3. **多部分值拆解（Multi-Part Value Decomposition）**：
   - 超宽或复合标量值（如 `i128`/`u128` 拆为 2 个 64-bit GPR part，Flurry 紧凑 `!E T` / `?T` 拆为 tag + payload parts）在分析阶段即确定其 `part_count` 与每个 part 所属寄存器组（`RegBank`: GP / XMM / YMM）。
4. **扁平 `ValueAssignment` 表与静态栈槽预分配**：
   - TPDE 论文强调：**`ValueAssignment` 以稠密值编号直接下标索引，单 part 值压缩至仅 16 字节，每增加 1 个额外 part 仅追加 2 字节**；
   - 入口处的局部栈对象（`alloca` / 非逃逸可变局部变量 / 大结构体返回区）在预分析末尾一次性按对齐降序分配固定负偏移 `[rbp - off]`，写入 `frame_size` 初始值；动态寄存器溢出槽（spill slot）则采用按尺寸类（4B/8B/16B/32B）组织的空闲链表按需懒分配，并在值 `ref_count` 归零时立即回收复用。

```text
ValueAssignment（单 part 精确 16 字节布局，对应 TPDE 论文 §3.2）:
  +0..+4  : frame_off: i32          -- 溢出槽或栈对象相对 rbp 偏移（0 表示未分配）
  +4..+8  : ref_count: u32          -- 剩余未消费使用计数（跨块值在末块消费后归零）
  +8..+10 : flags: u16              -- [delay_free | fixed_assigned | trivially_recomp | multi_part | bank_bits]
  +10..+12: part0: ValuePartSlot    -- [reg_id: 6 | reg_valid: 1 | locked: 1 | modified: 1 | bank: 3 | fixed: 1 | ...]
  +12..+16: aux_or_extra: u32       -- 单 part 时存 last_use_block / 常量句柄；多 part 时指向 extra_parts 下标
```

### 1.3 单遍融合代码生成（Single Fused ISel + Fast RA + Direct Encoding Pass）

预分析完成后，TPDE 按 RPO 线性遍历每个基本块与每条指令，在**单次遍历**内同步完成指令选择、局部贪心寄存器分配与机器码字节写入。

#### A. `ValuePartRef` 锁定与即时释放协议

每条指令发射时，通过 `val_ref(v, part)` 获取操作数句柄 `ValuePartRef`，遵循严格的不变量（在 Flurry 中可直接由 `impl Linear` 静态守卫，杜绝漏解锁）：

1. **锁定（Lock）**：一旦为指令的第 1 个操作数将其载入物理寄存器 `r1`，立即在 `RegisterFile.locked_mask` 置位 `r1`；随后为第 2 个操作数或结果分配寄存器时，驱逐器绝对跳过所有 `locked_mask | fixed_mask` 置位的寄存器，防止“载入操作数 2 把操作数 1 踢回栈”的经典死锁。
2. **就地复用（Reuse / Two-Address Optimization）**：在 x86-64 二地址指令（如 `add dst, src`）中，若左操作数 `lhs` 的 `ref_count == 1`（本次即最后一次使用）且非固定寄存器，直接通过 `into_try_reuse()` 将 `lhs` 的物理寄存器移交给结果 `dst`，免去额外 `mov` 指令！
3. **析构解锁与回收**：指令编码完毕后销毁 `ValuePartRef`：清除 `locked_mask`；将 `ref_count` 减 1；若 `ref_count == 0` 且当前块已达到 `last_full_use_block`，立即清除 `assigned_mask` 与对应溢出槽占用位（将其归还空闲链表）。

#### B. 惰性物化（Lazy Materialization）与平凡可重算值

- 对整数字面量、`alloca` 栈地址（`rbp + disp`）、静态符号 RIP 相对地址（`rip + rel32`）以及无副作用的地址偏移计算，TPDE 在定义点**不发射任何机器指令、不分配寄存器也不写栈**，仅在 `ValueAssignment` 中标注 `trivially_recomp = true`；
- 只有当消费者指令确实需要寄存器操作数（无法折叠进 x86-64 的 `imm32` 或 `[base + index*scale + disp]` 寻址模式）时，才在 `load_to_reg()` 中即时物化；
- 当寄存器压力触发驱逐时，若被选中的寄存器持有 `trivially_recomp` 值或 `modified == false`（与已有栈槽内容一致）的值，**直接丢弃（零 `store` 溢出指令）**，下次需要时重新物化或重载。

#### C. 时钟/轮转驱逐（Round-Robin / Clock Eviction）与内层循环固定寄存器

TPDE 论文（`arXiv:2505.22610`）定义的寄存器分配策略兼顾 $O(1)$ 延迟与循环代码质量：

```text
RegFileBank（每寄存器组：GPR 16位 / XMM 16位，均压缩为单个 u32 位图）:
  allocatable_mask : u32   -- 可分配集合（GPR 剔除 rsp/rbp 及 1 个保留 scratch）
  assigned_mask    : u32   -- 当前持有活跃值的寄存器
  fixed_mask       : u32   -- 固定分配（内层循环跨块值 / 参数），不可被普通驱逐
  locked_mask      : u32   -- 当前指令正在锁定的操作数/结果
  used_mask        : u32   -- 函数内累计被写过的寄存器（用于函数尾声决定保存哪些 callee-saved）
  evict_cursor     : u8    -- 轮转/时钟驱逐指针（Clock Hand）
  owner[16]        : ValPartId

alloc_reg(bank):
  1. free = bank.allocatable_mask & ~(bank.assigned_mask | bank.fixed_mask | bank.locked_mask)
  2. if free != 0:
       r = tzcnt(free)                       -- 优先最低编号空闲寄存器（caller-saved 排在低位）
       return r
  3. evictable = bank.allocatable_mask & ~(bank.fixed_mask | bank.locked_mask)
     assert(evictable != 0)                  -- 保证单条指令锁定的寄存器数 < 可分配数
  4. -- Clock / Round-Robin 扫查：优先选择未脏（!modified）或 trivially_recomp 的槽位，
     -- 否则从 evict_cursor 顺时针选首个 evictable 寄存器并推进 evict_cursor = (r + 1) & 15
     r = clock_select(evictable, &bank.evict_cursor)
  5. spill_if_dirty(bank.owner[r], r)        -- 若 modified 且非 trivially_recomp，懒分配栈槽并发射 mov [rbp-off], r
  6. clear bank.assigned_mask[r]; return r
```

- **内层循环固定寄存器启发式（Fixed Registers for Loops）**：对于预分析标出的内层循环跨块活跃值（如循环头归纳变量 $\phi$），在进入循环头时从 callee-saved（或未被调用破坏的）池中授予固定物理寄存器（置 `fixed_mask`），上限保留至少 4 个普通寄存器供循环体内计算使用；出循环时统一解除 `fixed_mask`。这一轻量启发式是 TPDE 代码质量接近 `LLVM -O0`（$\pm 9\%$）的关键。
- **函数调用点（Call Site）处理**：发射 `call` 前，仅需扫描 `assigned_mask & caller_saved_mask`（位图 `AND` 后循环 `tzcnt`），对仍存活的 caller-saved 值执行 `spill_if_dirty` 并解绑寄存器；已持有 callee-saved 固定寄存器的值零开销跨调用存活。
- **延迟序言/尾声（Deferred Prologue / Backpatch）**：函数入口先按最大可能帧头预留固定字节窗口（或采用 `sub rsp, imm32` 4 字节立即数占位 + 尾部确定 `used_mask & callee_saved_mask` 后回填 `push`/`sub` 精确字节），单遍结束时同时完成 `CertifiedBound` 检查。

#### D. Phi / 块参数并行拷贝消解与前向分支回填（Forward Branch Fixups）

1. **Phi / 块参数并行拷贝消解**：
   - 在通用 CFG 中，TPDE 为每个需要跨块传播的 $\phi$ 在块入口预先确立目标位置（固定寄存器或预分配栈槽），在前驱块终止跳转指令**之前**发射一组并行赋值 $\{(src_i \to dst_i)\}$；
   - 使用精简的环打破算法（与 §3.4 `parmov` 同源）：先发射所有 `dst` 不在待读 `src` 集合中的就绪移动；对剩余置换环，使用预留的不可驱逐 scratch 寄存器（或栈-栈移动时的 scratch）打破循环；
   - 若前驱块有多个后继且目标块有多个前驱（临界边），需在条件分支中插入跳板（trampoline）或在边拆分块内放置移动。
2. **前向分支回填（`LabelFixup`）**：
   - 当发射跳转到尚未到达的后继块 `target_bb` 时，机器码缓冲区写入 4 字节占位 `0x0000_0000`（近跳转 `E9 rel32` 或条件跳转 `0F 8x rel32`），并将修复记录压入挂在 `target_bb` 上的单向扁平链表 `fixup_head[target_bb]`（零堆分配，复用一个共享 `Vec<LabelFixup>`）；
   - 当线性扫描到达 `target_bb` 并确定其代码起始偏移 `cur_off` 时，立即遍历 `fixup_head[target_bb]`，写入 `rel32 = cur_off - (patch_off + 4)`；
   - 调试档统一先发 `rel32`（免除二次松弛迭代，保证严格单遍），对已知后向循环边且偏移在 `[-128, 127]` 内可直接发 2 字节短跳 `EB rel8` / `7x rel8`。

### 1.4 Flurry `FlowIR`（RVSDG + Nesting Tree）对 TPDE 的结构性简化

相比 TPDE 消费通用 LLVM-IR，Flurry 的唯一中端 `FlowIR`（RVSDG + Nesting Tree）在 4 个维度彻底消除了 TPDE 的边角复杂度：

| 通用 LLVM-IR 上的 TPDE 难点 | Flurry `FlowIR`（RVSDG）的原生零开销简化 |
|---|---|
| 需要 DFS + Tarjan / 自然循环识别重建 RPO 与循环森林 | `FlowIR` 原生为 `Seq` / `Gamma` / `Theta` 结构化区域树：**一次前序线性遍历即得 RPO，且每个 `Theta` 节点天生就是连续闭区间循环**，零回边探索、零不可约图兜底！ |
| 非结构化 `phi` 节点伴随临界边拆分与支配边界风险 | `Gamma` 的出口端口（Region Results）与 `Theta` 的循环反馈端口（Loop-Carried Inputs/Outputs）**天然无临界边**：拷贝严格放置在 `Gamma` 各分支末尾与 `Theta` 回边前，语义与块序 1-to-1 对应。 |
| 启发式猜测哪些 `phi` 是循环归纳变量 | `Theta` 的循环反馈输入端口**显式标明了全部循环携带变量**，直接按使用频度排序授予 `fixed_mask` 寄存器，无需模式猜测。 |
| 需处理 `undef`/`poison`/异常 `invoke`/`landingpad` | Flurry 零 `undef`/`poison`；`!E T` 是普通值流（寄存器/栈多 part），代数效应 `#Eff` 经 OSDC 降为显式调用与普通控制流，零异常着陆垫（landingpad）碎片化。 |

### 1.5 Flurry DOD 映射（`luna_mach_ir.tpde`）

```flurry
use luna_base.Digest256;
use soa_kit.SoaVec;

{- 紧凑 4B 密集句柄（`invalid: 0xFFFF_FFFF, at: 0..0xFFFF_FFFF`） -}
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum TpdeValId {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum TpdeBlockId {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

{- 单 part 槽位状态打包为 16-bit：寄存器号/有效位/锁定/脏位/组/固定标记 -}
^attrs.packed.bit
pub struct PartSlotBits {
    pub reg: u5,             -- 0..31 物理寄存器编码
    pub reg_valid: bool,     -- 当前是否驻留在物理寄存器中
    pub locked: bool,        -- 当前指令锁定不可驱逐
    pub modified: bool,      -- 相对溢出槽为脏，驱逐时需写回
    pub fixed: bool,         -- 内层循环固定寄存器
    pub bank: u2,            -- 0=GP, 1=XMM, 2=YMM, 3=ZMM
    pub reserved: u5,
}

{- 精确 16B ValueAssignment（对齐 TPDE 论文空间目标） -}
pub struct ValueAssignment {
    pub frame_off: i32,          -- 负值表示相对 rbp 偏移；0 表示未分配栈槽
    pub ref_count: u32,          -- 剩余引用计数
    pub flags: u16,              -- bit0=local_only, bit1=trivially_recomp, bit2=multi_part, bit3=loop_fixed_cand
    pub part0: PartSlotBits,     -- 2B
    pub last_use_or_extra: u32,  -- 单 part 存 last_use_block；多 part 存 extra_parts 下标
}

pub struct LabelFixup {
    pub patch_off: u32,          -- 机器码缓冲区中 rel32 起始字节偏移
    pub next: ?u32,              -- 挂在同一目标块上的下一条 fixup 索引（扁平链表，零堆指针）
}

{- Linear 凭证守卫 ValuePartRef：编译期杜绝忘记解锁物理寄存器或漏减 ref_count -}
pub struct ValuePartGuard where quote state: *TpdeState {
    pub val: TpdeValId,
    pub part_idx: u8,
    pub reg: u8,
}

impl Linear for ValuePartGuard<state> where quote state: *TpdeState {}

pub enum TpdeErr {
    FrameLimitExceeded,          -- 触发 CertifiedBound 单调栈帧上界违约
    UnsupportedFlowOp,           -- 遇到未合规降级的 FlowIR 算子
    CodeBufferOverflow,          -- 单函数机器码超过 2 GiB rel32 寻址范围
}
```

- **时空复杂度界**：设函数有 $N$ 个 `FlowIR` 节点、$B$ 个结构化基本块、$V$ 个值部分。
  - **时间**：预分析 $O(N)$ + 融合编码 $O(N)$（含寄存器分配位图操作 $O(1)$ 与前向回填均摊 $O(1)$），总计严格 **$O(N)$ 单遍线性时间**；
  - **空间**：$16V + 8B + |\text{code}|$ 字节，全部落于线程局部可重置竞技场（每编译完 1 个原子 CGU 仅游标 `reset()`，零反复 `malloc`/`free`）。

---

## 2. 可验证指令选择与规则合成：Crocus（ASPLOS '24）、Isaria（ASPLOS '24）与 ACT（OOPSLA '26）

在 `max-opt` 路径中，Flurry 彻底告别 LLVM 的 TableGen + SelectionDAG（数万行难以维护且暗藏 UB/位宽漏洞的手工规则），构建 **「声明式规则 + Crocus 模块化 SMT 验真 + Isaria/ACT 离线 SIMD 规则合成 + 原生 `BitVec`/`pattern enum` 零 TableGen 编码器」** 的四位一体指令选择架构。

### 2.1 Crocus（ASPLOS '24）：声明式指令选择规则的模块化 SMT 验真

- **核心文献**：Alexa VanHattum, Monica Pardeshi, Chris Fallin, Adrian Sampson, Fraser Brown. *Lightweight, Modular Verification for WebAssembly-to-Native Instruction Selection*. ASPLOS 2024, DOI: `10.1145/3617232.3624862`.

#### A. 核心思想：按规则模块化验证（Per-Rule Modular Verification）

传统翻译验证（如 Alive2）对单个编译实例做整函数等价性检查，无法穷尽所有可能触发该规则的输入模式。Crocus 的突破在于**直接对指令选择 DSL（Cranelift ISLE）中的每一条项重写规则（Term-Rewriting Rule）独立建立形式化验证条件（VC）**：

给定一条降级规则 $R$：
$$\text{rule } R: \quad \text{LHS}(x_1, \dots, x_m) \;\xrightarrow{\;\text{if } G_1 \land \dots \land G_k\;}\; \text{RHS}(x_1, \dots, x_m)$$

其中 $\text{LHS}$ 是源 IR 模式（可包含嵌套提取器 extractor），$G_i$ 是显式守卫谓词或隐式偏函数提取成功条件（如“立即数可编码为带移位的 12 位常量”），$\text{RHS}$ 是目标 ISA 指令构造表达式。

#### B. 精确 SMT 验证条件与前置条件提取

Crocus 在 SMT-LIB 位向量逻辑（`QF_BV`）下为规则 $R$ 构造**反例搜索查询（UNSAT 即证明通过）**：

1. **符号语义建模**：
   - 每个 `FlowIR` 算子（源）与目标 `MachIR`/ISA 指令（目标）各配有一份精确位向量语义定义 $\llbracket \cdot \rrbracket : \text{BV}^n \to (\text{BV}^m \times \text{DefinedBool})$；
   - **多态位宽实例化（Bitwidth Monomorphization）**：对位宽多态规则，按目标支持位宽集合 $\{8, 16, 32, 64, 128, 256, 512\}$ 展开为具体固定宽度的 `QF_BV` 公式，消除量词，使 Z3 / Bitwuzla 在毫秒至秒级收敛。
2. **前置条件自动提取（Precondition Extraction）**：
   - 将模式匹配中的**非线性变量重复**（如 `(add x x) => (shl x 1)` 提取为 $x_1 = x_2$）、**偏函数提取器**（如 `imm_fits_i32(c)` 仅当 `sext(trunc_32(c)) == c` 时匹配）以及**外部辅助函数契约**（用显式 SMT 规范注解外部 helper）统一合取为前置条件 $P_R(\vec{x})$；
   - 对调用子规则的复合重写，采用**假设-保证（Assume-Guarantee）模块化抽象**：把子降级调用替换为源语义规范本身（因为子规则自身会独立通过 Crocus 验证！），从而避免递归展开导致公式爆炸。
3. **最终验证条件（结合 Flurry 零 `undef`/`poison` 契约）**：
   $$\forall \vec{x}.\quad P_R(\vec{x}) \land \text{Defined}_{\text{LHS}}(\vec{x}) \;\Longrightarrow\; \Big(\text{Defined}_{\text{RHS}}(\vec{x}) \;\land\; \llbracket \text{LHS} \rrbracket(\vec{x}) = \llbracket \text{RHS} \rrbracket(\vec{x})\Big)$$
   - 若存在任意位向量赋值 $\vec{x}^*$ 违反该蕴含，SMT 求解器立刻返回具体反例（例如标志位 `CF`/`OF` 差异、符号扩展与零扩展混淆、移位量模 32/64 掩码缺失），Crocus 借此在生产级 Cranelift 中复现已知 CVE 并发现多个新漏洞。
   - **Flurry 的零历史包袱优势**：LLVM/Wasm 规则常受 `undef`/`poison`/`nsw` 精化关系困扰，而 Flurry `FlowIR` **零 `undef`、零 `poison`**，所有溢出口与位切片（`BitVec<N>`）均有精确语义，上述等式直接构成充要正确性契约，可全自动作为 CI 门禁运行！

#### C. 边界与工程约束

- **规则优先级与重叠**：当多条规则的 LHS 重叠时，每条规则的独立正确性已经保证无论按何种优先级命中，输出语义都等价于源 IR（只要前置条件不遗漏）；但“完备覆盖性”（至少有一条兜底规则匹配所有合法 `FlowIR` 节点）需由完备性检查器（对应 Flurry `pattern enum` 穷举检查）独立保证。
- **内存与副作用规则**：纯标量/位向量/SIMD 算术规则由 `QF_BV` 100% 覆盖；访存/原子/分支规则需显式传入抽象内存数组 `(Array (_ BitVec 64) (_ BitVec 8))` 与控制流目标标签，限定在单次访存地址等价与对齐前提下验证，且在规则库中要求所有外部 helper 必须携带可验证前置契约，禁止未注解的“黑盒断言”。

### 2.2 Isaria（ASPLOS '24）与 ACT（OOPSLA '26）：离线规则合成与分相饱和

- **核心文献**：
  - Samuel Thomas, James Bornholt. *Automatic Generation of Vectorizing Compilers for Customizable Digital Signal Processors* (`Isaria`). ASPLOS 2024 (Best Paper), DOI: `10.1145/3617232.3624873`.
  - Devansh Jain et al. *ACT: Automatic Generation of Production Compiler Backends for Tensor Accelerators*. OOPSLA 2026, DOI: `10.1145/3839457` (`arXiv:2510.09932`).

#### A. Isaria 离线向量化规则合成与分相饱和发现

手工为 AVX2 / AVX-512 / BMI2 / PCLMUL（及二期 SVE / RVV）编写数千条 SIMD 指令选择规则既容易漏掉高收益指令（如 `vpshufb` 查表、`vpternlogd` 三元逻辑、`vpmaddubsw` 饱和点积、`pext`/`pdep` 位提取），又容易因规则双向循环导致在线 E-Graph 爆炸。Isaria 通过三阶段离线流水线彻底解决该问题：

1. **形式化 ISA 规格输入**：以统一小核语言描述每条硬件向量指令的逐 lane 位向量语义（如 `vpmaddubsw` = 16 对 `(u8 * i8)` 相邻饱和加到 16-bit lane）；
2. **基于 Ruler（OOPSLA '21）的等价规则自动合成**：
   - 在小位宽/短向量上用基于 E-Graph 的枚举 + 模糊测试候选等价类 + SMT 验真合成候选重写规则；
   - 通过 **向量长度泛化（Vector-Length Generalization）** 与规则去冗余（去除可由已有规则推导出的派生规则），产出最小完备的已验证规则集（全部附带 `ProofCert`）；
3. **自动分相饱和调度发现（Phased Equality Saturation）**：
   - 若将所有合成规则在单一 E-Graph 阶段同时施加，结合律/交换律/向量重排规则会引发组合爆炸；
   - Isaria 离线将规则集自动划分为有序阶段序列 $P_1 \to P_2 \to \dots \to P_m$（例如：**Phase 1** 标量/位向量代数规范化 → **Phase 2** 向量打包与掩码规范化 → **Phase 3** 目标 ISA 指令覆盖重写 → **Phase 4** 提取剪枝），每阶段结束可裁剪未命中或高代价中间节点，在线编译时延可控且代码质量超越手工规则。

#### B. ACT（OOPSLA '26）的演进与 Flurry 协同

ACT 将 Isaria 的 ISA 规格驱动思想扩展至多维张量/矩阵加速器（如 Intel AMX、AWS Trainium、Gemmini），核心将编译后端拆分为：
1. **基于等价饱和（EqSat）的指令选择**：自动将高层算子图覆写为目标 ISA 原语；
2. **基于约束规划（CP）的片上存储/寄存器瓦片分配**：在有限局部暂存器与显式数据搬运约束下联合优化内存排布。

在 Flurry 一期中，离线合成管线面向 **`target_x86_64` 的 AVX2 / AVX-512 / BMI2 / PCLMUL / SSSE3**，将合成并经 Crocus/SMT 验真的分相规则冻结为 **Tier-0 声明式规则包**（`ProofCert` 签名）；二期无缝平滑扩展至 SVE/RVV/AMX/GPU，零架构重构。

### 2.3 零 TableGen：Flurry `BitVec<N>` + `pattern enum` 原生 ISA 编码器

LLVM 依赖独立的 TableGen 语言与代码生成器维护指令表、编码位段与操作数约束，导致前后端两套类型系统割裂。Flurry 原生具备**精确任意位宽 `BitVec<N>`、位级结构体 `^attrs.packed.bit` 与编码域穷举 `pattern enum`**，使 x86-64 与 Wasm32 编码器既是直接可执行的零开销原生代码，又是 Crocus SMT 语义提取的单一真相源：

1. **x86-64 变长字节流位级建模**：
   - **REX 前缀（1B）**：`0b0100 ++ W:BitVec<1> ++ R:BitVec<1> ++ X:BitVec<1> ++ B:BitVec<1>`；
   - **VEX 2B (`0xC5`) / 3B (`0xC4`) 与 EVEX 4B (`0x62`)**：直接由 `^attrs.packed.bit` 声明精确位段（`R'`, `X`, `B`, `R2`, `mm`, `W`, `vvvv`, `L'L`, `pp`, `z`, `b`, `aaa`），非法位组合在编译期被类型系统拒绝；
   - **ModRM（1B）与 SIB（1B）**：`mod:BitVec<2> ++ reg:BitVec<3> ++ rm:BitVec<3>` 与 `scale:BitVec<2> ++ index:BitVec<3> ++ base:BitVec<3>`，封装 `rsp`/`r12`（需强制 SIB）与 `rbp`/`r13`（`mod=00` 强制 `disp8=0`）编码陷阱为穷举 `pattern enum AddrMode`！
   - **确定性位串发射**：所有前缀与字节通过 `++` 位拼接与零拷贝写入 `CodeSink`，彻底杜绝手工位掩码移位笔误。
2. **Wasm32 结构化编码器（自举 Tier-1 插件目标）**：
   - `FlowIR` 的 `Seq`/`Gamma`/`Theta` 直接 1-to-1 对应 Wasm32 的结构化控制指令 `block (0x02)`、`loop (0x03)`、`if (0x04)`、`else (0x05)`、`end (0x0B)`、`br (0x0C)`、`br_if (0x0D)`、`br_table (0x0E)`——无需 Stackifier 或 Relooper CFG 重构！
   - 指令操作码直接定义为 `^attrs.layout.discrete_tag` `base_type(u8)` 枚举（MVP + SIMD128 `0xFD` 前缀），操作数经 LEB128 编码直接写入 `ProductPayload.wasm_module`。

### 2.4 Flurry DOD 映射（`target_x86_64.encode` & `luna_mach_ir.isel`）

```flurry
{- 物理 GPR 编码：0..15，高 4 位保留作为 ?Gpr 的 1B niche -}
^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
pub enum Gpr {
    rax = 0, rcx = 1, rdx = 2, rbx = 3,
    rsp = 4, rbp = 5, rsi = 6, rdi = 7,
    r8  = 8, r9  = 9, r10 = 10, r11 = 11,
    r12 = 12, r13 = 13, r14 = 14, r15 = 15,
}

impl Gpr {
    pub pure fn low3(self) -> BitVec<3> = self'bitvec[0..3];
    pub pure fn high1(self) -> BitVec<1> = self'bitvec[3..4];
}

^attrs.packed.bit
pub struct RexByte {
    pub b: BitVec<1>,
    pub x: BitVec<1>,
    pub r: BitVec<1>,
    pub w: BitVec<1>,
    pub fixed: BitVec<4>, -- 恒定 0b0100
}

^attrs.packed.bit
pub struct ModRmByte {
    pub rm: BitVec<3>,
    pub reg: BitVec<3>,
    pub mod_bits: BitVec<2>,
}

{- 离线合成并经 Crocus 验证冻结的分相 ISel 规则条目（扁平只读表） -}
pub struct VerifiedIselRule {
    pub rule_id: u32,
    pub phase_idx: u8,          -- Isaria 发现的分相索引 0..M-1
    pub target_isa_mask: u64,   -- 所需 CPU 特性位图（AVX2 / AVX512 / BMI2 / PCLMUL）
    pub lhs_pat_slice: u64,     -- ExtraSlice 指向只读扁平模式树
    pub rhs_tmpl_slice: u64,    -- ExtraSlice 指向目标 MachIR 模板
    pub cost_uops: u16,         -- 微架构代价估计
    pub proof_cert: Digest256,  -- Crocus/SMT ProofCert 摘要，缺失不得进入准入池
}

{- 无外部汇编器的直接字节流发射器，遵循 DecideAllocErr 分配器范式 -}
pub struct CodeSink
where
    .A: Type = std.mem.DefaultAllocator,
    requires A :- std.mem.Allocator,
    quote .allocator: lift *A = std.mem.DefaultAllocator.default,
{
    pub bytes: Vec<u8, .A = A, .allocator = allocator>,
    pub relocs: Vec<CompactReloc, .A = A, .allocator = allocator>,
}

impl CodeSink<.A = A, .allocator = alloc>
where
    A: Type,
    requires A :- std.mem.Allocator,
    quote alloc: lift *A,
{
    pub fn try_emit_rex_modrm(*self, w: BitVec<1>, reg: Gpr, rm: Gpr, opcode: u8) -> !std.mem.AllocErr void {
        let rex = RexByte {
            b: rm.high1(),
            x: 0,
            r: reg.high1(),
            w: w,
            fixed: 0b0100,
        };
        let modrm = ModRmByte {
            rm: rm.low3(),
            reg: reg.low3(),
            mod_bits: 0b11,
        };
        self.bytes.try_reserve(3usize)!;
        self.bytes.try_push(rex'bitvec.as(u8))!;
        self.bytes.try_push(opcode)!;
        self.bytes.try_push(modrm'bitvec.as(u8))!;
    }

    pub fn emit_rex_modrm(*self, w: BitVec<1>, reg: Gpr, rm: Gpr, opcode: u8) -> !std.mem.DecideAllocErr(alloc) void {
        std.mem.deliver_alloc<alloc>(self.try_emit_rex_modrm(w, reg, rm, opcode))
    }
}
```

- **时空复杂度界**：
  - **离线验证/合成**：Crocus 单条标量规则 SMT 验证 $10\text{ ms} \sim 2\text{ s}$（可并行按规则缓存）；Isaria 规则合成仅在编译器构建/规则包发布时离线运行一次；
  - **在线 ISel**：普通函数走定向树/DAG 匹配 $O(N)$；热函数走分相 `ægraph`/有界 `egglog` 匹配受硬节点预算 $B_{\text{nodes}}$ 约束，最坏 $O(B_{\text{nodes}} \log B_{\text{nodes}})$ 且始终保留基准降级兜底；机器码编码严格 $O(|\text{MachInst}|)$、零中间汇编文本分配。

---

## 3. 三档融合 SSA 寄存器分配：SPL 文法 DP、有界 Unison、SSA 弦图解耦与线性时间校验器

**核心架构不变量**：`max-opt` 下的 `MachIR` **全程严格保持 SSA 形态直至寄存器着色完成**，仅在最后一步执行并行拷贝消解（SSA Destruction），并经由**独立线性时间事后校验器**验证后才进入 Post-RA 调度与编码。

### 3.0 分配前受控分裂与三档分流阈值矩阵

进入三档分配器之前，在 `MachIR` 上先执行一次**结构边界受控活跃区间分裂（Controlled Boundary Live-Range Splitting）**：在 `Theta` 循环出入口、`^cold` 冷 `Gamma` 分支入口与跨调用点插入轻量 SSA 拷贝（保持 SSA 完备性），使热循环体与冷错误处理解耦。随后按以下确定性判据路由：

| 档位 | 核心算法 | 触发条件（精确阈值） | 兜底/退化策略 |
|---|---|---|---|
| **Tier B（优先截获极热小内核）** | **有界 `Unison`（TOPLAS '19）** 联合 RA + 调度 | 满足全部：① 函数或内层 `Theta` 标注 `^attrs.pipeline.joint_ra_sched(.bounded_unison)` 或位于 PGO Top 5% 热点；② 区域指令数 $|O| \le 64$；③ 活跃临时变量 $|T| \le 96$；④ 单入口单出口结构化内循环/直链块。 | 节点预算/时间燃料耗尽（如 `fuel = 200_000` CP 节点或单区域 `50 ms` 硬上限）时，取已找到的合法最优解或零失真回退至 Tier A / Tier C。 |
| **Tier A（默认精确快路）** | **SPL 文法分解 DP（ASPLOS '25, `hal-04672403`）** | 满足全部：① 无不可约控制流（纯结构化 SPL 树，带标签多层 `break` 嵌套深度 $d_{\text{lbl}} \le 1$）；② 无溢出快速判定通过（所有程序点最大压力 $P_{\max} \le r$，对 x86-64 GP $r \le 14$，XMM/YMM $r \le 16$），**或** 轻度溢出区域满足边界活跃集 $|B(H)| \le r + 2$ 且 DP 状态表条目数未达硬预算 $B_{\text{dp}} = 16384$；③ 无未支持的多重别名子寄存器约束。 | 若出现不可约 CFG、$d_{\text{lbl}} > 1$、高压溢出（$P_{\max} > r + 2$）或 DP 状态数触及 $B_{\text{dp}}$，**立即 $O(1)$ 中止并无缝切入 Tier C**。 |
| **Tier C（全场景高压兜底）** | **SSA 弦图解耦分配**（Braun & Hack CC '09 MIN 溢出 + Hack/Grund/Goos CC '06 弦图着色 + `parmov`） | 所有未命中 Tier A/B 或从 Tier A/B 超预算回退的函数/区域；无论函数多大、压力多高（甚至数万指令、百级活跃变量）均保证多项式近线性时间必成功。 | 无回退需求（算法本身完备且必成功）；唯一硬失败为显式违反用户/反射签发的 `CertifiedBound` 栈帧上限（此时报错或拒绝触发超界的优化候选）。 |

---

### 3.1 Tier A：SPL 文法分解 DP（ASPLOS '25, `hal-04672403`）

- **核心文献**：Xuran Cai, Amir Kafshdar Goharshady, S. Hitarth, Chun Kit Lam. *Faster Chaitin-like Register Allocation via Grammatical Decompositions of Control-Flow Graphs*. ASPLOS 2025, DOI: `10.1145/3669940.3707286` (preprint `hal-04672403`). 前序路径宽基础：Giovanna Kobus Conrado, Amir Kafshdar Goharshady, Chun Kit Lam. *The Bounded Pathwidth of Control-Flow Graphs*. OOPSLA 2023, DOI: `10.1145/3622807`.

#### A. 精确 SPL 图文法（Series-Parallel-Loop Graph Grammar）

传统参数化寄存器分配用一般图树宽（Treewidth, C 结构化程序 $t \le 7$，Krause 等 2020）或路径宽（Pathwidth, Conrado 等 OOPSLA '23）刻画 CFG 稀疏性，但这会把大量不可能成为真实 CFG 的图（如 $n$ 个 $K_6$ 团）也纳入求解域。Cai 等人（ASPLOS '25）提出精确刻画全部结构化 CFG 的 **SPL 图文法**。

每个 SPL 图是一个六元组 $G = (V, E, S, T, B, C)$，带有 4 个区分边界顶点：**入口 $S$（Start）、正常出口 $T$（Terminate）、跳出出口 $B$（Break）、继续出口 $C$（Continue）**。

1. **原子图（Base Cases）**：
   - $A_\epsilon$：单边 $(S, T)$（普通语句/基本块）；
   - $A_{\text{break}}$：单边 $(S, B)$；
   - $A_{\text{continue}}$：单边 $(S, C)$。
2. **三种组合算子**（对两个顶点不相交的 SPL 图 $G_1 = (V_1, E_1, S_1, T_1, B_1, C_1)$ 与 $G_2 = (V_2, E_2, S_2, T_2, B_2, C_2)$）：
   - **串行组合（Series）$G_1 \otimes G_2$**：取并集并合并顶点对 $M = (T_1, S_2)$、$B = (B_1, B_2)$、$C = (C_1, C_2)$，新边界元组为 $(S_1, T_2, B, C)$；
   - **并行组合（Parallel）$G_1 \oplus G_2$**：取并集并合并 $S = (S_1, S_2)$、$T = (T_1, T_2)$、$B = (B_1, B_2)$、$C = (C_1, C_2)$，新边界元组为 $(S, T, B, C)$（对应 `if/else` 或归约后的多路 `match`）；
   - **循环组合（Loop）$G_1^\circledast$**：新增 4 个边界顶点 $(S, T, B, C)$ 并添加 5 条控制边：
     $$e_1 = (S, S_1),\quad e_2 = (S, T),\quad e_3 = (T_1, S),\quad e_4 = (C_1, S),\quad e_5 = (B_1, T)$$
     新边界元组为 $(S, T, B, C)$（闭合性：顶层闭合程序无指向 $B$ 或 $C$ 的入边）。
3. **Flurry 控制流扩展与不可约回退**：
   - **`return` 与 `!E` 错误早退**：在早退点之后不再有任何局部变量存活（$L(\text{ret}) = \emptyset$），因此早退目标顶点在边界活跃集中贡献 **0 维状态开销**！
   - **多层带标签 `break 'outer`**：每增加 1 层跨循环标签出口，会多引入 1 个额外边界顶点（使单次合并涉及的活跃边界顶点数从 5 增至 $5 + d_{\text{lbl}}$）；Flurry 规定 $d_{\text{lbl}} \le 1$ 留在 Tier A，超过时自动切入 Tier C；
   - **不可约控制流**：Flurry 源码无任意 `goto`，`FlowIR` 原生自带精确 SPL 语法树（零 CFG 重构与零树分解耗时）；仅对外部导入或极特殊低级 IR 检测到非 SPL 结构时直接路由至 Tier C。

#### B. 精确自底向上 DP 状态与递推方程

设可用物理寄存器集合 $[r] = \{0, 1, \dots, r-1\}$，变量集合 $\mathcal{V}$，溢出标记 $\perp$。合法赋值 $f : \mathcal{V} \to [r] \cup \{\perp\}$ 满足任意干涉变量对 $\{u, v\} \in E_{\mathcal{I}}$（即 $\text{lt}(u) \cap \text{lt}(v) \neq \emptyset$）若均非 $\perp$ 则 $f(u) \neq f(v)$。每条边 $e \in E$ 的代价 $c(e, f) \in [0, \infty)$ 仅依赖于 $L(e)$ 上活跃变量的分配（溢出读写开销、频率加权复制/重物质化开销；无溢出判定时，若 $f$ 合法且不映射任何变量到 $\perp$ 则 $c=0$，否则 $+\infty$）。

对分解树中每个子图 $H = (V_H, E_H, S_H, T_H, B_H, C_H)$，令其边界活跃变量集为：
$$\partial(H) = L(S_H) \cup L(T_H) \cup L(B_H) \cup L(C_H)$$
定义 DP 表项：
$$\text{Opt}[H, f'] = \min_{\substack{f \text{ valid on } H \\ f|_{\partial(H)} = f'}} \sum_{e \in E_H} c(e, f)$$
记两个局部赋值 $f_1, f_2$ **相容（compatible）**为 $f_1 \leftrightarrows f_2 \iff \forall v \in \text{dom}(f_1) \cap \text{dom}(f_2),\ f_1(v) = f_2(v)$。四类节点的精确递推方程为（`hal-04672403` §3.2）：

1. **原子图** $H \in \{A_\epsilon, A_{\text{break}}, A_{\text{continue}}\}$（唯一边 $e$）：
   $$\text{Opt}[H, f'] = c(e, f')$$
2. **串行组合** $H = H_1 \otimes H_2$（共同边界 $B_{H_1}=B_{H_2}=B_H,\ C_{H_1}=C_{H_2}=C_H,\ T_{H_1}=S_{H_2}$）：
   $$\text{Opt}[H_1 \otimes H_2, f'] = \min_{\substack{f' \leftrightarrows f_1',\ f' \leftrightarrows f_2',\ f_1' \leftrightarrows f_2'}} \left( \text{Opt}[H_1, f_1'] + \text{Opt}[H_2, f_2'] - \sum_{e \in E_{H_1} \cap E_{H_2}} c(e, f_1') \right)$$
   - **关键不变量**：减去 $E_{H_1} \cap E_{H_2}$ 是为了避免同时存在于两子图共享边界上的边被重复计费（至多 $O(1)$ 条边）；参与联合枚举的不同边界顶点恰有 **5 个**：$\{S_{H_1}, T_{H_1}, T_{H_2}, B_H, C_H\}$。
3. **并行组合** $H = H_1 \oplus H_2$（四边界完全重合）：
   $$\text{Opt}[H_1 \oplus H_2, f'] = \min_{\substack{f' \leftrightarrows f_1',\ f' \leftrightarrows f_2',\ f_1' \leftrightarrows f_2'}} \left( \text{Opt}[H_1, f_1'] + \text{Opt}[H_2, f_2'] - \sum_{e \in E_{H_1} \cap E_{H_2}} c(e, f_1') \right)$$
   - 仅涉及 **4 个** 边界顶点 $\{S_H, T_H, B_H, C_H\}$。
4. **循环组合** $H = H_1^\circledast$（新增 5 条边 $e_1..e_5$）：
   $$\text{Opt}[H_1^\circledast, f'] = \min_{f_1' \leftrightarrows f'} \left( \text{Opt}[H_1, f_1'] + \sum_{i=1}^{5} c(e_i, f' \cup f_1') \right)$$
   - **核心降维洞察（8 顶点压至 5 顶点）**：表面上涉及 $H$ 与 $H_1$ 共 8 个边界顶点，但因为 $B_{H_1}$ 仅有唯一出边指向 $T_H$，且 $T_{H_1}, C_{H_1}$ 仅有唯一出边指向 $S_H$，必有：
     $$L(B_{H_1}) \subseteq L(T_H), \quad L(T_{H_1}) \subseteq L(S_H), \quad L(C_{H_1}) \subseteq L(S_H)$$
     因此独立活跃变量集合仅来自 **5 个顶点** $\{S_H, T_H, B_H, C_H, S_{H_1}\}$！

#### C. 精确时间/空间复杂度对比与对称性破缺

| 问题变体 | Treewidth 算法（$t \le 7$） | Pathwidth 算法（OOPSLA '23, 实测 $p \le 17$） | **SPL 文法分解 DP（ASPLOS '25）** |
|---|---|---|---|
| **最小代价含溢出 RA**（常数 $r$） | $O(|G| \cdot |\mathcal{V}|^{2(t+1)r}) = O(|G| \cdot |\mathcal{V}|^{16r})$（Krause CC '13） | — | **$O(|G| \cdot r^5 \cdot |\mathcal{V}|^{5r})$**（固定 $r$: $O(|G| \cdot |\mathcal{V}|^{5r})$） |
| **无溢出 RA 判定**（显式含 $r$） | $O(|G| \cdot r^{2tr + 2r}) = O(|G| \cdot r^{16r})$（Bodlaender SODA '98） | $O(|G| \cdot p \cdot r^{pr + r + 1})$（一般 $p \le 6$ 时 $r^{7r+1}$，最坏无常数界） | **$O(|G| \cdot r^{5r+5})$**（实测首次扩展至 **$r \le 20$**，SDCC 15,888 实例均值 **3.87 $\mu$s**！） |

- **寄存器重命名对称性破缺（Canonical Quotienting）**：在无预着色/无寄存器偏好的区域，对物理寄存器编号做任意置换 $\sigma \in S_r$ 均不改变分配合法性。按边界变量固定次序将首次出现的寄存器规范化编号为 $0, 1, 2, \dots$（Bell 数商空间压缩），将 DP 状态数在实践中削减数个数量级。
- **Flurry 实战增强**：
  - 在 `c(e, f)` 中直接计入 **phi/端口拷贝合并惩罚**（$f(u) \neq f(v)$ 触发加权 `mov` 代价）以及跨调用的 **callee-saved 一次性保存成本**；
  - 对含固定 ABI 寄存器（如 `rdi`/`rsi`/`rax`/`rcx`）的变量，直接锁定其候选域为单点集 $\{r_{\text{fixed}}\}$，反而进一步缩小状态空间；
  - 对含轻度溢出的热循环启用 **Beam 剪枝（保留 Top-$K$ 最小代价状态，$K \le 256$）** 与硬条目预算 $B_{\text{dp}} = 16384$，且在状态中跟踪已用溢出槽上限以强制满足 `CertifiedBound`。

---

### 3.2 Tier B：有界 `Unison` 联合寄存器分配与指令调度（TOPLAS '19）

- **核心文献**：Roberto Castañeda Lozano, Mats Carlsson, Gabriel Hjort Blindell, Christian Schulte. *Combinatorial Register Allocation and Instruction Scheduling*. ACM TOPLAS 2019, Vol. 41(3), Article 17, DOI: `10.1145/3301488`.

#### A. 为何针对极小极热内核引入联合求解

在 `std.text.utf8`、`json_kit_neo` 字节分类与内层 SIMD 循环中，传统解耦流水线存在根本性相序矛盾：Pre-RA 调度器追求隐藏指令延迟（如 `vpshufb`/`vpcmpeqb`/`pmovmskb`/`tzcnt` 链路并行发射），会人为拉长活跃区间从而把寄存器撑爆诱发 spill；反之，若先做寄存器分配，引入的伪依赖（WAR/WAW）又锁死了指令级并行度。`Unison` 通过约束规划（Constraint Programming, CP）将 **活跃区间切分、复制合并（Coalescing）、溢出（Spilling）、重物质化（Rematerialization）、指令选择微调与指令调度** 建模为单一联合优化问题。

#### B. 精确 CP 模型：决策变量与约束家族

针对单入口小区域（操作集 $O$、操作数集 $P$、候选临时值集 $T$、机器指令集 $I$、处理器资源集 $R_{\text{res}}$、统一寄存器+栈槽原子空间 $A_{\text{reg}}$）：

1. **核心决策变量**：
   - **激活布尔变量** $a(o) \in \{0, 1\}$：指示操作 $o \in O$ 是否出现在最终代码中。必选计算操作固定 $a(o)=1$；可选拷贝（copy）、溢出存储（store）、重载（load）与重物质化（remat）操作为自由变量 $a(o) \in \{0, 1\}$；
   - **指令选择变量** $ii(o) \in I(o)$：为操作 $o$ 选定的具体机器指令变体（如寄存器-寄存器 vs 内存折叠操作数），决定其延迟与资源消耗；
   - **发射周期变量** $c(o) \in [0, C_{\max}]$：操作 $o$ 的调度周期；
   - **操作数连接变量** $y(p) \in T(p)$：将每个操作数 $p$ 绑定到由同源值衍生出的某一个临时副本 $t$（通过将单值分裂为多个通过可选 copy 互联的临时值实现自动 live-range splitting！）；
   - **临时值活跃区间与寄存器分配**：活跃标志 $l(t) \in \{0, 1\}$、活跃起点 $ls(t) = c(\text{def}(t))$、活跃终点 $le(t) = \max_{p : y(p)=t} c(\text{use}(p))$、以及物理位置 $r(t) \in A_{\text{reg}}$（统一编码 GPR、XMM/YMM 与固定步长栈槽）。

2. **六类核心全局约束**：
   - **数据依赖与延迟约束（Precedence）**：若 $y(p) = t$ 且 $p$ 属于操作 $o_2$、$t$ 定义于操作 $o_1$，则当 $a(o_2) = 1$ 时必有 $a(o_1) = 1$ 且：
     $$c(o_1) + \text{lat}(ii(o_1), ii(o_2)) \le c(o_2)$$
   - **微架构处理器资源约束（`cumulative`）**：对每类硬件执行端口/功能单元 $u \in R_{\text{res}}$（容量 $\text{cap}(u)$），所有消耗该资源的活跃操作构成 1D 累积资源约束：
     $$\text{cumulative}\big(\{c(o)\},\ \{\text{dur}(o, u)\},\ \{a(o) \cdot \text{con}(o, u)\},\ \text{cap}(u)\big)$$
   - **二维矩形无重叠寄存器分配约束（`diffn` / `no_overlap`）**：每个活跃临时值 $t$ 在「时间 $\times$ 寄存器原子空间」二维平面上占据矩形 $[ls(t), le(t)) \times [r(t), r(t) + \text{width}(t))$，全部活跃矩形严格互不重叠：
     $$\text{diffn}\Big(\big\{\big(ls(t),\ r(t),\ l(t)\cdot(le(t)-ls(t)),\ l(t)\cdot\text{width}(t)\big) \mid t \in T\big\}\Big)$$
     该单一全局约束同时精确建模了**寄存器干涉、非均匀寄存器宽度（如 64-bit / 128-bit / 256-bit 别名）、以及栈槽复用**！
   - **自动复制合并（Coalescing）**：对可选拷贝 $o_{\text{copy}}: t_s \to t_d$，约束 $a(o_{\text{copy}}) = 0 \implies r(t_s) = r(t_d)$；求解器为降低 makespan 会自动驱动两端同色以关闭拷贝指令；
   - **调用破坏（Caller-Saved Clobber）**：函数调用操作 $o_{\text{call}}$ 在周期 $[c(o_{\text{call}}), c(o_{\text{call}})+1)$ 上对所有 caller-saved 寄存器注入固定占用的虚拟阻挡矩形；
   - **Flurry 单调帧上界硬约束（`CertifiedBound`）**：若区域/函数存在已签发的 `certified_max_frame`，强制所有分配至栈空间的临时值最大偏移 $\max_{t \in T_{\text{stack}}} (r_{\text{off}}(t) + \text{bytes}(t)) \le B_{\text{frame}}$。

3. **目标函数、预求解与硬燃料退化**：
   - **目标函数**：最小化频率加权总周期（Makespan）与次级代码体积/溢出代价：
     $$\min \sum_{b \in \text{Blocks}} \text{freq}(b) \cdot c(\text{exit}_b) + \lambda \sum_{o \in O_{\text{opt}}} a(o) \cdot \text{size}(ii(o))$$
   - **预求解（Presolver）**：推导隐含支配约束、对称性破缺与不可达 copy 剪枝（这是 Unison 论文证明的 10×+ 求解加速关键）；
   - **有界求解纪律**：采用内嵌纯 Flurry 轻量 CP-CDCL / 约束传播分支定界引擎（绝不依赖外部 C++ Gecode/MiniZinc 二进制），实施严格**燃料上限**（如单内核搜索树节点 $\le 200{,}000$、墙钟 $\le 50\text{ ms}$）；找到首个满足 `CertifiedBound` 的可行解即记录为当前 incumbent，超预算立即停止并采用 incumbent，若尚未找到则 100% 确定性回退到 Tier A / Tier C。

---

### 3.3 Tier C：SSA 弦图解耦分配（Spill → Chordal Color → Parallel Copy Lowering）

- **核心文献**：
  - Sebastian Hack, Daniel Grund, Gerhard Goos. *Register Allocation for Programs in SSA-Form*. CC 2006, LNCS 3923, pp. 247–262.
  - Matthias Braun, Sebastian Hack. *Register Spilling and Live-Range Splitting for SSA-Form Programs*. CC 2009, LNCS 5501, pp. 174–189.
  - Quentin Colombet, Florian Brandner, Alain Darte. *Studying Optimal Spilling in the Light of SSA*. CASES 2011, DOI: `10.1145/2038698.2038706`.
  - Laurence Rideau, Bernard P. Serpette, Xavier Leroy. *Tilting at Windmills with Coq: Formal Verification of a Compilation Algorithm for Parallel Moves*. Journal of Automated Reasoning (JAR) 2008, Vol. 40(4), pp. 307–326, DOI: `10.1007/s10817-007-9096-8`.

#### A. 核心数学定理：为何 SSA 允许彻底解耦“溢出”与“着色”

**定理（Hack, Grund, Goos, CC '06）**：任意严格 SSA 程序的干涉图 $\mathcal{I} = (\mathcal{V}, E_{\mathcal{I}})$ 必为**弦图（Chordal Graph）**——因为每个 SSA 变量 $v$ 的活跃集合在程序支配树 $T_{\text{dom}}$ 上构成一棵连通子树，而树的子树交图恰是弦图。弦图是完美图（Perfect Graph），其色数严格等于最大团大小：
$$\chi(\mathcal{I}) = \omega(\mathcal{I}) = \max_{p \in \text{Points}} |L(p)|$$

由此导出决定性工程推论：**只要 Phase 1 溢出遍将每个程序点 $p$ 的同时活跃寄存器变量数（MaxLive）精准压低至 $\le k$（可用物理寄存器数），Phase 2 的 $k$-着色在多项式线性时间内 100% 必成功，永不回溯、永不二次溢出！**

#### B. Phase 1：广义 Bélády MIN 溢出与活跃区间分裂（Braun & Hack, CC '09）

传统 Chaitin-Briggs 图着色采用“整变量全周期溢出”，往往把一个仅在某单条冷语句处超压的变量在整个热循环中全部踢出寄存器。Braun & Hack（CC '09）将直线代码最优的 **Bélády MIN 算法（驱逐下一次使用最远的变量）** 精确推广到含分支和循环的 SSA CFG：

1. **全局下一次使用距离（Next-Use Distance）数据流方程**：
   对每个基本块 $B$ 入口/出口与每个变量 $v$，定义到下一次使用的最短路径距离 $d_{\text{use}}(v, p) \in \mathbb{N} \cup \{\infty\}$：
   $$d_{\text{use}}(v, \text{exit}(B)) = \min_{B' \in \text{succ}(B)} \Big( \delta(B \to B') + d_{\text{use}}(v, \text{entry}(B')) \Big)$$
   - 若 $(B \to B')$ 是**离开循环的边**，附加一个大惩罚常量 $\delta_{\text{exit}} \gg |G|$（如 $10^5$），确保循环内部使用的变量距离远小于仅在循环外使用的变量，从而**自动将循环外变量的溢出推到循环外部，绝不在循环体内反复溢出/重载**！
   - 若基本块 $B$ 内距离入口 $i$ 条指令处使用了 $v$，则 $d_{\text{use}}(v, \text{entry}(B)) = i$；否则为 $|B| + d_{\text{use}}(v, \text{exit}(B))$。
   - **在 Flurry `FlowIR` / SPL 树上**：按后序/逆向两遍即可收敛（仅在 `Theta` 回边上至多传播 2 轮即可稳定，无需高开销通用不动点迭代）。

2. **前向单遍溢出与分裂算法（维护 $(W, S)$ 双集合）**：
   沿支配树（即 SPL 树）前序遍历每个基本块 $B$，维护两个紧凑位集：
   - $W$：当前驻留在物理寄存器中的变量集合，严格维持不变量 $|W| \le k$；
   - $S$：当前在栈槽中已有最新拷贝（已溢出过）的变量集合（**关键优化**：若 $v \in S$，再次被驱逐时**零 store 开销**，避免重复写回同一份只读 SSA 值！）。

   ```text
   -- 块入口初始化 W_entry(B), S_entry(B)
   init_block(B):
     if B 是循环头 (Theta header):
       -- initLoopHeader（Braun & Hack §4.2）：
       -- 1. 优先将循环体内活跃且使用的变量按 d_use 升序装入 W（上限 k）
       -- 2. 设 max_loop_pressure 为循环体内部最大并发压力；若仍有剩余槽位
       --    free = k - max_loop_pressure > 0，则将“穿透循环但循环内不用”的
       --    循环不变量按前驱已有状态优先保留在寄存器中，避免无谓出/入循环拷贝！
       -- 3. 其余入口活跃变量置入溢出集 S（在前驱边必要时写入栈槽）
     else:
       -- 普通合并块：优先保留在所有前驱出口均位于 W 的变量（零重载）；
       -- 其余按 d_use(v, entry(B)) 升序补满至 |W| <= k；
       -- S_entry(B) = ∪_{P ∈ pred(B)} S_exit(P) ∩ live_in(B) （取并集确保只读值不重复 store）

   -- 块内逐指令推进 limit(W, S, m)
   for inst in B:
     -- (1) 先确保所有寄存器操作数 in W（若缺席则标记待 reload）
     R = { u in inst.reg_uses | u not in W }
     W = W ∪ R
     -- (2) 先将非本次使用的变量驱逐至 |W| <= k（按 d_use 从大到小踢出）
     limit(W, S, k, forbid = inst.reg_uses)
     -- (3) 发射 R 中各变量的重载指令（重物质化优先于 load [rbp-off]）
     -- (4) 释放最后一次使用的死操作数，再为 inst.defs 腾出 |defs| 个空位
     limit(W, S, k - |inst.defs|, forbid = ∅)
     -- (5) 若为 call 指令：强制将跨调用活跃的 caller-saved 压力控制在 callee-saved 槽数以内
     W = W ∪ inst.defs

   limit(W, S, cap, forbid):
     while |W| > cap:
       v = argmax_{x ∈ W \ forbid} d_use(x, cur_pos)   -- Bélády 最远下一次使用
       if v not in S and d_use(v, cur_pos) < ∞:
         if is_rematerializable(v):
           -- 借鉴 Colombet/Brandner/Darte (CASES '11)：低代价常量/地址优先重物质化而非占栈槽
           mark_remat(v)
         else:
           emit_spill_store(v)                         -- 仅首次溢出写 1 次 store（SSA 值不可变！）
           S = S ∪ {v}
       W = W \ {v}
   ```

3. **跨块边界衔接与 SSA 重建**：
   - 遍历完所有块后，在每条控制流边 $(P \to B)$ 上修补差异：对 $v \in W_{\text{entry}}(B) \setminus W_{\text{exit}}(P)$ 插入 reload；对 $v \in S_{\text{entry}}(B) \setminus S_{\text{exit}}(P)$ 插入 spill store（注意仅在首次落盘边写一次）；
   - 因插入了 reload，原单一 SSA 变量现在拥有多个定义点（原定义 + 各 reload），使用轻量 **SSA 重建**（Braun et al. CC '13 或沿支配树单遍重命名）恢复严格 SSA 形态——新干涉图**重新满足弦图性质且全局 $\omega(\mathcal{I}') \le k$**！
   - **参考 Colombet, Brandner, Darte（CASES '11）**：其 ILP 最优溢出研究表明，SSA 下通过“重物质化替代 store”与“在循环外提升首次 store（避免热循环内重复 spill）”即可逼近理论最优值（与全局 ILP 差距 $< 2\%$），以上算法直接内化了这两项原则。

#### C. Phase 2：支配树前序 $O(|V|+|E|)$ 必成功弦图着色与偏好合并

因为支配树（或 SPL 树）的**逆前序**正是弦图 $\mathcal{I}'$ 的一条**完美消除序（Perfect Elimination Ordering, PEO）**，所以直接沿支配树**前序**做一次贪心着色即可在严格线性时间内 100% 完成合法 $k$-着色，**完全不需要构建显式邻接矩阵**！

```text
chordal_color_and_coalesce(dom_root):
  -- 仅维护当前程序点每个物理寄存器被占用的位图 live_reg_mask: u32（16B 栈上状态！）
  for B in preorder(dom_tree):
    live_regs = { color[v] | v in live_in(B) and v 已着色（由支配者定义） }
    -- (1) 先为 B 入口的 phi 定义着色（尝试与多数前驱源操作数同色以实现 Coalescing）
    for phi in B.phis:
      preferred = best_coalesce_color(phi, live_regs)
      color[phi.def] = pick_free_or_preferred(preferred, live_regs)
      live_regs |= (1 << color[phi.def])
    -- (2) 按序扫描指令，释放死操作数颜色，为新定义着色
    for inst in B.insts:
      for u in inst.last_uses:
        live_regs &= ~(1 << color[u])
      for d in inst.defs:
        -- 二地址指令优先复用同指令内刚死亡的 lhs 寄存器；copy 优先复用 src 寄存器
        preferred = fixed_abi_or_copy_hint(inst, d)
        color[d] = pick_free_or_preferred(preferred, live_regs)
        live_regs |= (1 << color[d])
```

- **偏好合并（Recoloring Coalescing）**：着色完成后，对未能自动同色的热 `phi`/copy 边 $(u, v)$ 执行局部重着色尝试（参考 Hack & Goos 2008 / Bouchez 启发式）：仅当改变 $v$ 颜色且递归推挤其小范围冲突邻居不超出热环预算、且不破坏任何固定预着色约束时提交重着色（由 Flurry `Linear` 事务快照 $O(1)$ 回滚）。

#### D. Phase 3：形式化验证并行拷贝消解（Rideau, Serpette, Leroy, JAR '08）

SSA 退出时，每个合并块入口的 $\phi$ 组（以及调用约定重排、二地址约束修复）表现为一条**并行移动（Parallel Move）** $M = \{(s_1 \to d_1), \dots, (s_m \to d_m)\}$，语义为**同时**读取全部 $s_i$ 并同时写入全部 $d_i$（其中所有 $d_i$ 两两互异，但多个 $d_i$ 可共享同一 $s_j$，且 $s_j$ 可与 $d_k$ 重叠形成链或环）。

**`parmov` 精确算法（CompCert `Parmov` 模块，Coq 机械证明等价）**：

- 过滤平凡自赋值 $s_i = d_i$；维护每个源位置的待读引用计数 `src_count[loc]`。
- 迭代推进：
  1. **树/链消解（Ready Moves）**：只要存在 $(s \to d) \in M$ 满足 `src_count[d] == 0`（即 $d$ 不会再被其他尚未发射的移动读取），立即发射 `mov d, s`，从 $M$ 中删除该边，并将 `src_count[s]` 减 1；
  2. **置换环打破（Cycle Breaking）**：若 $M$ 非空且已无就绪边，则 $M$ 必然分解为若干互不相交的有向纯环 $c_0 \to c_1 \to \dots \to c_{L-1} \to c_0$（因为每个 $d$ 唯一且入度=出度=1）。任选一环：
     - **通用路径（寄存器/栈混合，需 1 个按类预留的临时位置 `tmp`）**：
       `mov tmp, c_0` → 将边 $(c_0 \to c_1)$ 改写为 `(tmp -> c_1)`（此时 `src_count[c_0]` 降为 0，整条环在下一轮立即顺次展开为 $L-1$ 条就绪 `mov` + 最终 `mov c_1, tmp`）；
     - **x86-64 寄存器纯环零临时优化**：当环内全部为 GPR 且无空闲寄存器时，可直接发射 $L-1$ 条 `xchg c_{i}, c_{i+1}`（无需保留永久 scratch 寄存器，保留全部 14 个 GPR 可分配！注意：`xchg reg, reg` 无 `LOCK` 前缀，3 uOps 延迟约 2 周期，仅在无空闲寄存器时启用；若有空闲寄存器优先用 3 条 `mov`）。
  3. **内存到内存拷贝**：x86-64 无 `mov [mem], [mem]`，凡源和目的均为栈槽的移动自动拆分为 `mov scratch_reg, [src_slot]; mov [dst_slot], scratch_reg`（在环打破前先识别，或固定经由临时寄存器中转）。
- **复杂度**：严格 **$O(|M|)$** 时间与空间，最多需要 **1 个同类型临时寄存器**（对 GPR 在 x86-64 上借 `xchg` 甚至可降至 0 个！）。

---

### 3.4 独立线性时间事后分配合法性校验器（`regalloc2`-Style Symbolic Verifier）

- **核心文献与工程来源**：Chris Fallin, *Symbolic Execution / Abstract Interpretation Register Allocator Checker* (`regalloc.rs` / `regalloc2` checker, Cranelift).

无论寄存器分配结果来自 **TPDE、Tier A（SPL DP）、Tier B（Unison）还是 Tier C（SSA 弦图）**，在最终机器码编码前均可经由同一套**极小 TCB（约 400 行纯 Flurry）、完全独立于分配器逻辑**的事后校验器验证，彻底消灭静默误编译。

#### 精确抽象解释算法

1. **抽象域（Abstract State）**：
   对每个基本块入口及当前指令点，维护抽象映射 $\sigma : \text{PhysLoc} \to \text{VReg} \cup \{\top\}$（其中 $\text{PhysLoc}$ 为全部物理寄存器 + 本函数已分配栈槽编号；$\top$ 表示“值未知/已损坏/路径不一致”）。
   - 每个 `VReg` 视作一个不可伪造的**符号令牌（Symbolic Value）**，校验器把所有普通算术/内存指令视为**不透明黑盒**，完全不需要理解 ISA 语义。
2. **指令转移函数（Transfer Function）**：
   - **普通指令 `inst`（原 SSA 指令 + 分配后物理位置绑定）**：
     - **检查阶段（Use Check）**：对每个源操作数 $(v_i, \text{loc}_i)$，校验 $\sigma[\text{loc}_i] == v_i$；若为固定寄存器约束，额外校验 $\text{loc}_i == \text{req\_reg}_i$；失败则立即精准报错（哪个块、哪条指令、期望 `v_i` 实际为 $\sigma[\text{loc}_i]$）；
     - **更新阶段（Clobber & Def Update）**：对所有 `clobbers` 集合中的物理位置置 $\sigma[r] \leftarrow \top$；对每个输出定义 $(v_d, \text{loc}_d)$ 置 $\sigma[\text{loc}_d] \leftarrow v_d$（若存在早期定义 `early_def` 约束，则在 Use Check 前先检查目标位置与非复用源位置互不冲突！）。
   - **分配器插入的编辑移动 `EditMove(src_loc -> dst_loc)`**（包括 spill、reload、split copy、parmov）：
     - 直接复制符号令牌：$\sigma[\text{dst\_loc}] \leftarrow \sigma[\text{src\_loc}]$（不创造新 `VReg`！）。
   - **块间合并与 Phi 检验（Join & Edge Transition）**：
     - 沿边 $(P \to B)$ 顺序执行所有边上插入的 `EditMove` 后得到 $\sigma_{P \to B}$；
     - 对 $B$ 入口每个 $\phi$ 定义 $(v_\phi, \text{loc}_\phi)$（来自前驱 $P$ 的源值为 $v_{\text{in}}$）：先校验 $\sigma_{P \to B}[\text{loc}_\phi] == v_{\text{in}}$，然后生成重命名后的边出口态 $\sigma'_{P \to B}[\text{loc}_\phi] \leftarrow v_\phi$；
     - 块入口格汇合（Meet / Intersection）：
       $$\sigma_{\text{in}}(B)[\text{loc}] = \begin{cases} v & \text{if } \forall P \in \text{pred}(B),\ \sigma'_{P \to B}[\text{loc}] = v \\ \top & \text{otherwise} \end{cases}$$
3. **复杂度与完备性**：
   - 借助 `MachIR` 原生结构化拓扑（SPL 树 / RPO 序），单遍前向数据流仅在循环回边处做交集收紧（每个 `PhysLoc` 在格中高度仅为 2：`unvisited -> VReg -> ⊤`，因此每个位置在每个块入口至多下降 1 次！）；
   - 时间复杂度为 $O(|I| + |E| \cdot |\text{LiveLocs}|)$（对常规函数亚毫秒级），在 Debug/测试/Fuzz 全量开启，在 Release 可按需开关或用于验证 Tier A/B 新求解器输出。

### 3.5 Flurry DOD 映射（`luna_mach_ir.regalloc`）

```flurry
use soa_kit.SoaVec;

{- 紧凑 4B VReg 与 1B PReg 句柄 -}
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum VReg {
    invalid: 0xFFFF_FFFF,
    at: 0..0xFFFF_FFFF,
}

^attrs.layout.base_type(u8)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
pub enum PReg {
    gp:  (0..16) as idx,
    xmm: (16..32) as idx,
    -- 32..255 全部自动留作 ?PReg 的 1B niche！
}

{- 分配结果槽：压缩为 4B，区分物理寄存器、栈槽与重物质化常量句柄 -}
^attrs.layout.base_type(u32)
^attrs.layout.width(32)
^attrs.layout.discrete_tag
pub enum PhysLoc {
    reg:   0b00 (preg: BitVec<8>, pad: BitVec<22>),
    stack: 0b01 (slot_idx: BitVec<30>),
    remat: 0b10 (const_id: BitVec<30>),
    -- 0b11... 留作 ?PhysLoc niche（Type.size_of(?PhysLoc) == 4usize）
}

{- SPL 文法分解树节点（扁平后序数组，子 ID < 父 ID，零堆指针） -}
pub enum SplOp {
    atom_block,   -- 基本块原子（绑定 MachBlockId）
    atom_break,
    atom_continue,
    series,       -- G1 ⊗ G2
    parallel,     -- G1 ⊕ G2
    loop_node,    -- G1^⊛
}

pub struct SplNodeRow {
    pub op: SplOp,
    pub left: u32,            -- atom_block 时存 MachBlockId；否则存左子 SplNode 下标
    pub right: u32,           -- series/parallel 时存右子下标；loop_node 存循环头元信息
    pub boundary_slice: u64,  -- ExtraSlice 指向预计算的 ∂(H) 边界活跃 VReg 切片
}

{- Tier A DP 状态键（精确 16B 零填充规范化紧凑编码，支持 <= 16 边界变量直接按值哈希） -}
pub struct SplDpKey {
    pub regs_packed: u64,     -- 16 个 4-bit 寄存器槽位（0xF 表示溢出 ⊥）
    pub spill_mask: u32,      -- 溢出位图快判
    pub max_frame_slots: u16, -- 用于硬拦截超出 CertifiedBound 的 DP 状态
    pub var_count: u8,
    pub pad: u8,
}

{- 统一三档分配错误枚举 -}
pub enum RegAllocErr {
    CertifiedFrameBoundExceeded,  -- 真实溢出后栈帧超出 CertifiedBound 单调契约
    VerifierMismatch,             -- 事后符号执行校验器检出非法分配（ICE）
    InvalidSsaForm,               -- 输入 MachIR 破坏了严格 SSA 不变量
}
```

---

## 4. 指令调度：CC '22 图归约、压力感知 Pre-RA 列表调度与 x86-64 微架构 Post-RA 保留表调度

### 4.1 扁平 CSR 数据依赖图（DDG）与 HO-DOSL 稀疏内存边红利

每个基本块/超块采用**两趟计数排序直接构造扁平 CSR（Compressed Sparse Row）DDG**（零邻接链表堆分配）：
- 边类型包含：**真依赖（RAW）**、**反依赖（WAR，Pre-RA 严格 SSA 下除隐式 `RFLAGS`/固定 ABI 寄存器外几乎为零！）**、**输出依赖（WAW）**、**控制屏障**与**内存/效应依赖**；
- **Flurry 的结构红利**：在 LLVM 中，由于 C/C++ 指针别名保守，同一循环内的不同数组读写常被迫连成串行内存依赖链，既扼杀 ILP 又失真调度决策；而 Flurry 的 **`FlowIR` 显式细粒度状态边（由 HO-DOSL `separated` 事实切分）** 直接传递到 `MachIR`——互不重叠的切片读写、栈局部变量与纯计算段之间**零虚假内存依赖边**！
- **随之而来的挑战**：更稀疏的 DDG 意味着更大的合法并行重排自由度；若不控制寄存器压力，激进的延迟隐藏列表调度会极易把活跃值数推过 16 个 GPR / YMM 上限。这正是引入 CC '22 图归约与压力感知 Pre-RA 调度的核心动因。

### 4.2 CC '22 图归约与压力感知 Pre-RA 调度（Shobaki et al.）

- **核心文献**：
  - Ghassan Shobaki, Justin Bassett, Mark Heffernan, Austin Kerbow. *Graph Transformations for Register-Pressure-Aware Instruction Scheduling*. CC 2022, DOI: `10.1145/3497776.3517771`.
  - 配套元启发式：Ghassan Shobaki et al. *Register-Pressure-Aware Instruction Scheduling Using Ant Colony Optimization*. ACM TACO 2022, DOI: `10.1145/3505558`.

#### A. 精确寄存器压力目标函数（PERP & SLIL）

对每种寄存器类 $c \in \{\text{GP}, \text{XMM/YMM}\}$（物理上限 $R_c$），定义调度方案 $\sigma$ 在第 $t$ 步的瞬时活跃压力为 $P_c(\sigma, t)$，导出两项标准精确指标：

1. **峰值超额寄存器压力（Peak Excess Register Pressure, PERP）**：
   $$\text{PERP}(\sigma) = \sum_{c} w_c \cdot \max\Big(0,\ \max_{t} P_c(\sigma, t) - R_c\Big)$$
   - 当 $\text{PERP}(\sigma) = 0$ 时，存在零溢出调度！
2. **活跃区间总长度和（Sum of Live Interval Lengths, SLIL）**：
   $$\text{SLIL}(\sigma) = \sum_{v \in \mathcal{V}_{\text{block}}} \Big( \text{last\_use}_\sigma(v) - \text{def}_\sigma(v) \Big)$$
   - 在满足 $\text{PERP}$ 最小的前提下压低 $\text{SLIL}$，大幅降低跨指令簇压力与后续分裂代价。

#### B. 保持最优性的 DDG 图归约变换（Optimality-Preserving Graph Transformations）

Shobaki 等人（CC '22，延续 Heffernan/Wilken/Shobaki 路线）通过向 DDG **安全添加有向优先边（Tightening / Precedence Edges）**，在不丢失全局最优（兼顾 PERP 与调度长度）解的前提下指数级削减分支定界（B&B）搜索树：

1. **优势节点剪枝（Superior / Dominated Node Ordering）**：
   - 若两个独立就绪节点 $u, v$ 满足：① $u$ 的寄存器净增压 $\Delta P(u) \le \Delta P(v)$（即 $u$ 释放的死寄存器不少于 $v$ 且新定义不多于 $v$）；② $u$ 的关键路径尾部延迟 $\text{height}(u) \ge \text{height}(v)$；③ $u$ 与 $v$ 消耗相同硬件资源类且 $u$ 的延迟不劣于 $v$；则先调度 $u$ 严格支配先调度 $v$，安全插入有向边 $u \to v$！
2. **单消费者零增压链归约（Single-Use Non-Expanding Chain Serialization）**：
   - 若节点 $u$ 的结果仅被唯一后继 $v$ 使用（`use_count(u) == 1`），且 $v$ 是纯单输入变换或能立即消费释放 $u$ 的寄存器（$\Delta P(v) \le 0$），将 $(u, v)$ 折叠或收紧为紧密跟随约束，防止其他无关长延迟子树插队其间拉长 $u$ 的生命期。
3. **无共享祖先/后代独立连通分量序列化（Component Ordering by Sethi-Ullman / Peak Pressure）**：
   - 对互相独立的表达式子树 $T_1, T_2$，按经典 Sethi-Ullman 原则——**峰值寄存器需求更高（且净输出寄存器更少）的子树先算**——添加分量间顺序边，避免两棵高压力子树交错执行把峰值压力翻倍（$P(T_1) + P(T_2)$ vs $\max(P(T_1), P(T_2) + 1)$）！
4. **分层求解策略**：
   - 小/中型热基本块（$|V| \le 48$）：应用上述 DDG 图归约后运行带节点预算（如 `budget = 8192`）的精确 **PERP-First 分支定界（B&B）**（固定 `PERP` 下界剪枝后最小化调度长度）；
   - 大型基本块（$|V| > 48$）：直接运行**寄存器压力感知 Pre-RA 列表调度**（极热循环可选运行有限迭代 ACO，例如 16 只蚂蚁 $\times$ 8 轮，确保微秒/毫秒级硬时限）。

#### C. 寄存器压力感知 Pre-RA 列表调度算法

```text
pre_ra_rp_list_schedule(ddg, R_limit, margin):
  -- 初始化每个节点的关键路径高度 height[u] 与入度 in_deg[u]
  -- 维护实时寄存器压力 live_cnt[bank] 与每个 VReg 的剩余未调度使用计数 rem_uses[v]
  ready = { u | in_deg[u] == 0 }
  while ready != ∅:
    high_pressure = exists bank: live_cnt[bank] >= R_limit[bank] - margin
    for u in ready:
      -- 计算调度 u 带来的净压力增量：新定义数 - 本条指令释放的末次使用数
      delta_p(u) = |defs(u)| - |{ v in uses(u) | rem_uses[v] == 1 }|
      if high_pressure:
        -- 高压模式：优先最小化 delta_p（立刻消灭活跃变量），次级按 height[u] 降序
        score(u) = (-delta_p(u), height[u], -sethi_ullman[u])
      else:
        -- 宽松模式：以关键路径高度（ILP 隐藏延迟）为主，同时轻微惩罚高增压节点
        score(u) = (height[u] * 4 - max(0, delta_p(u)), -delta_p(u))
    pick u* = argmax_{u in ready} score(u)
    emit(u*); update rem_uses, live_cnt, ready
```

- **与乱序执行（OoO）CPU 标定**：现代 x86-64（Zen 4/5、Golden Cove / Lion Cove）拥有 256–576 项 ROB 重排序窗口，能硬件隐藏局部 3–5 周期 ALU 延迟，但**无法消除一次寄存器溢出带来的内存端口竞争与栈帧膨胀**。因此 Flurry 的 Pre-RA 调度在 `margin = 2` 时即果断切入高压保护模式，宁可让 OoO 窗口多吸收 1–2 周期延迟，也绝不制造多余的 stack spill。

### 4.3 Post-RA 微架构保留表调度（x86-64）

寄存器分配与并行拷贝消解完成后，物理寄存器已固化（此时 DDG 包含真实的 RAW / WAR / WAW 物理寄存器边与精细内存边）。Post-RA 调度不再担心破坏寄存器数上限，专注压榨目标 x86-64 微架构吞吐：

#### A. 滑动窗口位图保留表（Reservation Table）

针对目标 CPU 模型（`--native-target` 或通用 `x86-64-v3` 基线），每条 `MachInst` 携带紧凑的微架构调度描述符 `(latency: u8, uops: u8, port_mask: u8, issue_slots: u8)`：
- **端口位图（以现代 x86-64 8-port 抽象为例）**：`p0`（ALU/VecMul/Branch）、`p1`（ALU/VecALU/LEA）、`p2/p3`（Load AGU）、`p4/p9`（Store Data）、`p5`（ALU/VecShuffle）、`p6`（ALU/Branch）、`p7/p8`（Store AGU）；
- **滑动窗口保留表**：仅需一个定长 64 周期环形缓冲区 `port_busy[64]: u16` 与 `uop_count[64]: u8`（总计 192 字节，全驻留 L1 缓存！）；调度周期 `cur_cycle` 递增时只需单条清零指令回收旧槽位；
- **发射决策**：在就绪集合中按 `(slack = latest_start - earliest_start, critical_height, port_contention)` 选择最早可满足端口与总发射宽度（如 4–6 uOps/cycle）约束的指令，并优先错开竞争瓶颈端口（如把单周期简单加法路由到 `p0/p1/p5/p6`，将 `vpshufb`/`vpperm` 独占的 `p5` 端口优先让给关键路径上的洗牌指令！）。

#### B. 四项 x86-64 关键微架构规则（纳入 Post-RA 约束）

1. **宏融合保护（Macro-Fusion Protection）**：
   - Intel/AMD 前端可将紧邻的标志位生产指令（`cmp`/`test`/`add`/`sub`/`inc`/`dec`/`and`）与后续条件跳转 `jcc` 融合为 **1 条微操作**；
   - Post-RA 调度器在 DDG 中将可融合 `(flag_op, jcc)` 标记为不可拆分的 **融合簇（Fusion Bundle）**，禁止将任何其他指令插到两者之间，同时保证 `flag_op` 不采用“同时带立即数与内存位移”的不可融合编码形态。
2. **循环缓冲 / DSB uOp-Cache 对齐与 JCC 勘误规避**：
   - 对热 `Theta` 循环头发射 **16B（小循环）/ 32B（热内核）对齐填充**（多字节 `NOP`），最大化 DSB（Decoded Stream Buffer）命中率与 LSD（Loop Stream Detector）锁存率；
   - 在代码编码阶段检查条件/无条件跳转指令是否跨越或结束于 32B 边界（Intel Skylake 系列 JCC Erratum），必要时通过前置指令多字节前缀或 1–2B NOP 微调避开，零成本消除前端 DSB 退化。
3. **零开销惯用法与部分寄存器停顿规避**：
   - 清零统一用 `xor r32, r32` / `vpxor xmm, xmm, xmm`（前端寄存器重命名阶段 0 周期消除执行依赖）；
   - 严禁产生“写 8/16-bit 低位寄存器后紧跟读 64-bit 全宽寄存器”的部分寄存器停顿（Partial Register Stall），统一使用 32-bit 零扩展写或 `movzx`/`movsx`。
4. **访存-运算配对与 `lea` 端口分流**：
   - 利用三操作数 `lea dst, [base + index*scale + disp]`（仅在无缩放+无位移或单步简单形式下走快速 1-cycle 端口）将高压力加法从 `p0/p6` 分流，同时对 `RFLAGS` 零污染（保护宏融合窗口！）。

### 4.4 Flurry DOD 映射（`luna_mach_ir.sched`）

```flurry
{- 扁平 CSR DDG：两趟计数排序构造，零节点级 Vec 堆分配 -}
pub struct CsrDdg
where
    .A: Type = std.mem.DefaultAllocator,
    requires A :- std.mem.Allocator,
    quote .allocator: lift *A = std.mem.DefaultAllocator.default,
{
    pub node_count: u32,
    pub succ_offsets: Vec<u32, .A = A, .allocator = allocator>,  -- 长度 node_count + 1
    pub succ_targets: Vec<u32, .A = A, .allocator = allocator>,  -- 长度 edge_count
    pub succ_lat_kind: Vec<u16, .A = A, .allocator = allocator>, -- [kind: 3 | latency: 13]（RAW/WAR/WAW/MEM/FUSE）
    pub pred_counts: Vec<u16, .A = A, .allocator = allocator>,   -- 入度计数，调度过程中递减
    pub height: Vec<u16, .A = A, .allocator = allocator>,        -- 逆拓扑单遍算出的关键路径高度
}

{- x86-64 微架构 64 周期环形保留表：纯值类型 192B，零堆分配 -}
pub struct X64ReservationTable {
    pub port_occ: Array<BitVec<16>, 64usize>, -- bit 0..9 对应各执行端口占用位向量
    pub uop_used: Array<u8, 64usize>,         -- 每周期已发射 uOps 计数
    pub issue_width: u8,                      -- 目标 CPU 前端发射宽度（如 4 / 5 / 6）
    pub cur_cycle: u32,
}

impl X64ReservationTable {
    pub fn can_issue(*self, cycle: u32, uops: u8, port_mask: BitVec<16>) -> bool {
        let slot = cycle'bitvec[0..6].as(usize);
        if self.uop_used[slot].*.as(u16) + uops.as(u16) > self.issue_width.*.as(u16) {
            return false;
        }
        -- 端口掩码中至少存在 1 个未占用端口（BitVec 逐位 and / not）
        (port_mask and not self.port_occ[slot].*) != 0
    }

    pub fn reserve(*self, cycle: u32, uops: u8, port_mask: BitVec<16>) {
        let slot = cycle'bitvec[0..6].as(usize);
        let free_u16 = (port_mask and not self.port_occ[slot].*).as(u16);
        -- 选取最低位空闲端口置位占用（最低 1-bit = free & (0 - free)）
        let chosen = free_u16'bitvec and (0u16.wrapping_sub(free_u16))'bitvec;
        self.port_occ[slot].* = self.port_occ[slot].* or chosen;
        self.uop_used[slot].* += uops;
    }
}
```

- **时空复杂度界**：
  - CSR DDG 构建：$O(N + E_{\text{ddg}})$，HO-DOSL 精化后平均出度极低（$E_{\text{ddg}} \approx 1.8N \sim 3N$）；
  - CC '22 图归约 + B&B：受单块 $|V| \le 48$ 与 `budget = 8192` 硬预算保护；
  - Pre-RA / Post-RA 列表调度：$O((N + E_{\text{ddg}}) \log N)$（就绪堆规模远小于 $N$），Post-RA 保留表每指令查询严格 $O(1)$。

---

## 5. 跨机制交互契约与参考文献

### 5.1 后端全链路不变量汇总

1. **三方行为等价不变量（Differential Testing Contract）**：同一 `FlowIR` 原子 CGU 分别经由 **TPDE 极速路径**、**`max-opt` 路径** 与 **过渡 `backend_llvm`** 编译后，必须对任意合法输入产生比特完全一致的外部可观察结果。
2. **单调帧上界不变量（`CertifiedBound`）**：无论使用 TPDE、Tier A、Tier B 还是 Tier C，凡 `CguProduct.contracts` 携带 `certified_max_frame { bound_bytes }`，帧布局完成后必须断言 `actual_frame_bytes <= bound_bytes`；一旦突破，宁可拒绝激进调度/内联候选或报错，绝不静默越界。
3. **无静默分配错误不变量**：所有 `max-opt` 三档分配器输出统一通过线性时间 `regalloc2` 风格符号执行校验器后才允许进入 Post-RA 与编码器；所有声明式 ISel 规则必须携带 Crocus SMT `ProofCert`。
4. **S-Expression `Display` 调试可见性**：`MachIR`、`SplNodeRow` 与 `CsrDdg` 均实现 Lisp 风格 S-expression `Display`（`AGENTS.md` §5），支持将每一阶段快照以可读文本转储并对拍定位缺陷。

### 5.2 经核实核心参考文献

1. Tobias Schwarz, Tobias Kamm, Alexis Engelke. *TPDE: A Fast Adaptable Compiler Back-End Framework*. CGO 2026 (`arXiv:2505.22610`).
2. Alexa VanHattum, Monica Pardeshi, Chris Fallin, Adrian Sampson, Fraser Brown. *Lightweight, Modular Verification for WebAssembly-to-Native Instruction Selection* (`Crocus`). ASPLOS 2024, DOI: `10.1145/3617232.3624862`.
3. Samuel Thomas, James Bornholt. *Automatic Generation of Vectorizing Compilers for Customizable Digital Signal Processors* (`Isaria`). ASPLOS 2024 (Best Paper), DOI: `10.1145/3617232.3624873`.
4. Devansh Jain et al. *ACT: Automatic Generation of Production Compiler Backends for Tensor Accelerators*. OOPSLA 2026, DOI: `10.1145/3839457` (`arXiv:2510.09932`).
5. Xuran Cai, Amir Kafshdar Goharshady, S. Hitarth, Chun Kit Lam. *Faster Chaitin-like Register Allocation via Grammatical Decompositions of Control-Flow Graphs*. ASPLOS 2025, DOI: `10.1145/3669940.3707286` (preprint `hal-04672403`).
6. Giovanna Kobus Conrado, Amir Kafshdar Goharshady, Chun Kit Lam. *The Bounded Pathwidth of Control-Flow Graphs*. OOPSLA 2023, DOI: `10.1145/3622807`.
7. Philipp Klaus Krause. *Optimal Register Allocation in Polynomial Time*. CC 2013, LNCS 7791, pp. 1–20.
8. Hans L. Bodlaender, Jens Gustedt, Jan Arne Telle. *Linear-Time Register Allocation for a Fixed Number of Registers*. SODA 1998, pp. 574–583.
9. Roberto Castañeda Lozano, Mats Carlsson, Gabriel Hjort Blindell, Christian Schulte. *Combinatorial Register Allocation and Instruction Scheduling* (`Unison`). ACM TOPLAS 2019, 41(3), DOI: `10.1145/3301488`.
10. Sebastian Hack, Daniel Grund, Gerhard Goos. *Register Allocation for Programs in SSA-Form*. CC 2006, LNCS 3923, pp. 247–262.
11. Matthias Braun, Sebastian Hack. *Register Spilling and Live-Range Splitting for SSA-Form Programs*. CC 2009, LNCS 5501, pp. 174–189.
12. Quentin Colombet, Florian Brandner, Alain Darte. *Studying Optimal Spilling in the Light of SSA*. CASES 2011, DOI: `10.1145/2038698.2038706`.
13. Laurence Rideau, Bernard P. Serpette, Xavier Leroy. *Tilting at Windmills with Coq: Formal Verification of a Compilation Algorithm for Parallel Moves*. Journal of Automated Reasoning (JAR) 2008, 40(4):307–326, DOI: `10.1007/s10817-007-9096-8`.
14. Chris Fallin. *The `regalloc2` Symbolic Execution Register Allocation Checker*. Cranelift / Bytecode Alliance technical design (cfallin.org).
15. Ghassan Shobaki, Justin Bassett, Mark Heffernan, Austin Kerbow. *Graph Transformations for Register-Pressure-Aware Instruction Scheduling*. CC 2022, DOI: `10.1145/3497776.3517771`（配套 ACO 调度：ACM TACO 2022, DOI: `10.1145/3505558`）.
