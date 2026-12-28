# Proposal 0004: 完全无 TLS 效应 ABI、OSDCU 跨栈直链冷态展开与有界栈上界反射

**语言：** [English](../../../../docs/proposal/0004-zero-tls-effect-abi-and-osdc-unwinding.md) · 简体中文

- **状态**：Implemented（Phases A/B/C 已全部落地并验证；M3+ `-fstack-size-section` post-isel 二次复核留作后续增强）
- **实现提交**：
  - Phase A（Zero-TLS 效应与续体 ABI）：`0d2e6c8b`
  - Phase B（OSDCU 跨栈直链冷态展开）：`d42b5942`
  - Phase C（`bounded_stack_bytes` 反射、边界截断栈界与 1M `BoundedStackPool`）：`37734efb`
- **日期**：2026-12-13
- **关联正式文档**：
  - [效应 ABI 与调用约定](../algebraic-effect-and-delimited-continuation/effect-abi.md)
  - [多提示定界延续](../algebraic-effect-and-delimited-continuation/multi-prompt-delimited-continuation.md)
  - [异步代数效应](../algebraic-effect-and-delimited-continuation/async-algebraic-effect.md)
  - [Drop 详化与资源析构](../resource-management/drop-elaboration.md)
  - [内存效应与栈分析](../resource-management/memory-effects.md)
- **关联提案**：
  - [Proposal 0005: 对齐 Nessa 的无抢占异步效应控制链与 100 万并发架构](0005-cooperative-async-control-chain-and-1m-concurrency.md)
  - [Proposal 0006: Silver GUI 灵活异步控制链设计（可中断动画、手势切换与零样板交互）](0006-silver-interruptible-async-control-chains.md)
  - 历史需求源：`tmp/silver-design/04-compiler-wishlist.md`（`P0-3`、`P1-1`）

---

## 1. 背景与核心目标

在本提案落地之前，FCU 后端仅对**不含捕获的同步 `Direct` / `DirectPassing` 效应**实现了无 TLS 的参数化 evidence passing（由 `fcu_continuations_e2e.rs` 验证）。一旦程序引入 `Capturing` 效应、`async effect`（`AsyncRuntimeOps`）或同步栈池 `.use(pool)`，原有实现暴露出四大结构性瓶颈，直接制约 **100 万并发（1M concurrency）** 目标以及低延迟、低内存占用与 LLVM 级优化质量：

1. **残留重度 TLS 依赖（违背完全无 TLS 的 ABI 硬约束）**：
   - `compiler/fcu_iir/src/llvm_emit.rs`：`EffectAbi::Capturing` perform（`4816`）、捕获作用域内 `tls_mirror`（`3573..3594`, `4805`, `5110`, `5260..5284`）以及 `__flurry_direct_abort_flag`（`3360`, `5356`, `5385`, `7469`）均生成 ELF TLS 全局变量。
   - `compiler/luna/src/host/fcu_continuations.rs:608-629`：`flurry_cont_rt` 仍包含 **6 个 TLS 全局变量**（`flurry_active_cont`、`flurry_c_frame_depth`、`flurry_abort_pending`、`flurry_stack_pool_head`、`flurry_stack_pool_count`、`flurry_default_task`）。
   - TLS 不仅在动态链接场景下引入 `__tls_get_addr` 调用与跨共享对象性能退化，更会在多协程复用同一 OS 线程时放大隐式全局状态同步错误的风险。
2. **既有中止/展开机制损害 LLVM 优化与热路径性能**：
   - `compiler/fcu_iir/src/llvm_emit.rs:7481` 在捕获体内的每一次调用之后均发射外部函数调用 `call i1 @flurry_cont_is_aborting()` 与显式条件分支，导致 LLVM 无法对调用点周边实施有效内联、SROA、LICM、GVN、尾调用优化与跨块寄存器分配；
   - 早期 `{ T, ptr }` 控制字返回占用了宝贵的返回寄存器，并把原本可寄存器返回的小聚合体逼入 `sret` 内存拷贝路径；
   - 基于 DWARF / Itanium EH 的表驱动展开则面临另一组工程权衡：`invoke` 边增加 CFG 复杂度、单帧展开耗时 2–10 µs（伴随 `dl_iterate_phdr` 全局锁，100 万并发任务同时取消耗时可达数十秒），且难以在 landingpad 内部安全执行可挂起的异步清理逻辑。
3. **256 KiB + 逐栈 `mprotect` 撞穿 Linux VMA 上限**：
   - `compiler/luna/src/host/fcu_continuations.rs:34,1106` 默认每栈分配 `256 KiB` 并附加 1 个 `mprotect(PROT_NONE)` 保护页（每个活跃协程栈消耗 **2 个 VMA**），且 TLS 仅缓存 16 个栈。
   - 在默认 `vm.max_map_count = 65530` 的 Linux 系统上，并发量尚未达到 **3.3 万** 便会触发 `ENOMEM` 失败，无法支撑 100 万并发工作负载。
4. **`bounded_stack_bytes` 反射断链与边界语义错误（Silver `P0-3`）**：
   - 前端 `fcu_elab` 从未发射 `ReflectUnaryOp::BoundedStackBytes`，`comptime_vm/src/vm.rs` 的 `eval_named_builtin_intrinsic` 亦缺少 `"bounded_stack_bytes"` 分支；
   - `fcu_verify/src/memory_effects.rs:3175` 与 `flow_behavior.rs:1010` 遇到任意 `Capturing` / `Async` perform 时便无条件判定 `StackBoundKind::Unbounded`，导致所有包含 `pull_event()#` 或 `sleep_ns()#` 的协程函数永远返回 `null`，无法经编译期栈界认证接入小槽位栈池。

本提案通过 **三项正交且高度协同的架构演进** 系统性解决上述全部问题：
1. **100% Zero-TLS 效应与续体 ABI**：全四类效应统一参数化 Evidence + 隐式 `TaskContext*`；
2. **OSDCU（Out-of-Stack Drop-Chain Unwinding，跨栈直链冷态展开）**：以零热路径分支的扁平 `nounwind` IR 统一支撑 Safe Cancellation 与 New Abort；
3. **精确边界 `bounded_stack_bytes` 反射 + Zero-TLS `.use(pool)` / `BoundedStackPool` 接线**：打通从编译期栈界证明到百万级连续 Slab 池化栈的端到端通路。

---

## 2. 完全无 TLS 效应与续体 ABI

### 2.1 硬不变量（CI 符号门禁）

编译包含 `Direct`、`DirectPassing`、`Capturing`、`Async`、`.use(pool)`、`.use(runtime)` 以及取消/中止展开的原生 ELF / Mach-O 产物后，Flurry 生成代码及 `flurry_cont_rt` 运行时库必须严格满足以下链接后符号门禁：

- **0 个 `_FL_eff_*`、0 个 `__flurry_direct_abort_flag`、0 个 `flurry_*` TLS 符号**；
- `.tdata` 与 `.tbss` 节中来自 Flurry 编译器产物及 `flurry_cont_rt` 的条目数必须严格为 **0**；
- 禁止在产物重定位表中出现任何由效应或续体机制引入的 `__tls_get_addr` 调用或 `TPOFF`（含 `R_X86_64_TPOFF32` / `R_AARCH64_TLSLE_*`）重定位。

该门禁在 `-O0` 与 `-O3` 两个优化级别下同时校验，确保零 TLS 不依赖优化器的死代码消除偶然成立，而是由 ABI 与代码生成阶段结构性保证。

### 2.2 全四类效应统一 Evidence Passing

Flurry 的四类效应 ABI 全部通过显式函数参数或闭包环境帧（`env_frame`）字段传递，取消任何隐式线程局部状态表：

| 效应类别 | 传递内容（全部作为函数参数或闭包 `env_frame` 字段） | 运行时行为与零查找机制 |
|---|---|---|
| `DirectPassing` | `val_ptr: *Y`（或标量/小值按值直传） | 在处理器安装处求值一次，调用处零动态查找、零栈切换 |
| `Direct` | `(hdl_fn: ptr, hdl_env: ptr)` | 直接执行带环境指针的间接调用，无栈切换、不捕获续体 |
| `Capturing` | `(prompt_id_or_boundary: ptr, hdl_fn: ptr, hdl_env: ptr)`（或单指针 `CapEvidence*`） | `perform` 直接将 evidence 传入 `flurry_cont_suspend(ctx, ev, ...)`，彻底删除 `_FL_eff_*` TLS |
| `Async` | 外层 `AsyncRuntimeOps` Evidence + `scope_id` + 祖先只读快照指针 | 子任务启动时以 O(1) 只读指针继承外层 `DirectPassing` / 祖先 `Async` / 无 `catch` `Direct` 入口 |

**彻底移除 `tls_mirror`**：
- 捕获体函数（`PendingCapturingBody`）与闭包（`PendingClosure`）在构造时，将外层作用域活跃的 evidence 直接打包存入各自的 `env_frame` 结构体；
- 被调方无论在同步路径还是跨协程挂起恢复后，一律直接从自身的 `env_frame` 读取 evidence，不再在任何作用域入口或出口读写 TLS 镜像变量。

### 2.3 隐式 `TaskContext*` 取代 `flurry_cont_rt` 全部 6 个 TLS

与 [效应 ABI](../algebraic-effect-and-delimited-continuation/effect-abi.md) 的既有语义严格对齐，本提案将原 `flurry_cont_rt` 的 6 个 TLS 状态整合为单个 64 字节对齐、恰好占据一条 CPU 缓存行（无伪共享）的 `TaskContext` 结构体，直接驻留在任务槽（`TaskSlot`）或同步顶层边界的栈帧上：

```text
-- 64 字节对齐、单缓存行无伪共享、零 TLS，位于任务/顶层边界栈上或 TaskSlot 中
struct TaskContext {
    drop_chain_head : *DropNode,           -- [0..8]   OSDCU 活跃 Drop 链头（空时指向 boundary_sentinel）
    active_cont     : *ContFrame,          -- [8..16]  当前执行栈所属的限定续体帧（原 flurry_active_cont）
    stack_pool      : *StackPoolVtable,    -- [16..24] 当前 .use(pool) / .use(runtime) 生效栈池（原 flurry_stack_pool_*）
    state_flags     : AtomicU32,           -- [24..28] CANCEL_REQ | UNWINDING_CANCEL | UNWINDING_ABORT
    task_gen        : u32,                 -- [28..32] 代际号（ABA 防护 & 调试内省）
    abort_payload   : *AbortPayload,       -- [32..40] New Abort 诊断与来源（与错误行严格正交）
    task_id         : u64,                 -- [40..48] 所属 TaskId（0 = 同步非任务顶层）
    runtime_ctx     : *u8,                 -- [48..56] 调度器上下文指针（供取消钩子与栈回收使用）
    boundary_sp     : *u8,                 -- [56..64] 顶层隔离边界保存点（主 OS 栈直接 Abort 兜底）
}
```

#### 原 6 个 TLS 变量向 `TaskContext` 的完整映射

| 原 TLS 全局变量 | 替代载体与生命周期 | 架构收益 |
|---|---|---|
| `flurry_active_cont` | `ctx.active_cont` | 随任务上下文切换自动切换，无线程状态残留 |
| `flurry_c_frame_depth` | 压入 `ctx.drop_chain_head` 的 32B `CBarrierNode` | 复用 OSDCU 链表，零额外热路径检查 |
| `flurry_abort_pending` | `ctx.state_flags`（`UNWINDING_ABORT` 位）+ `ctx.abort_payload` | 支持单任务隔离，不污染同线程其他协程 |
| `flurry_stack_pool_head` / `flurry_stack_pool_count` | `ctx.stack_pool`（指向 `.use(pool)` 绑定的 `StackPoolVtable`） | 作用域嵌套天然对称恢复，支持任意容量池化 Slab |
| `flurry_default_task` | 同步顶层入口或 `^attrs.abi(.c)` 边界栈上零初始化的 64B `TaskContext` | 零初始化启动成本，彻底消除全局隐式任务状态 |

#### `ctx: *TaskContext` 的分级传递规则

为了防止隐式上下文指针拖累纯计算热路径，编译器按函数静态效应与析构特性实施分级 ABI：

- **Tier 0 函数（`NO_TRAP_OR_UNWIND` 且效应行为空，约占全程序 85–90%）**：**完全不传递 `ctx`**。此类函数保持极简原生调用约定，不消耗任何参数寄存器，与 C 叶子函数 ABI 等价。
- **Tier 1 / Tier 2 函数（含 `Capturing` / `Async` 效应、拥有跨可中止调用的活跃 `Drop`、或可能触发 Abort）**：在 `CallConv::FlurryFast` 下将 `ctx: *TaskContext` 作为隐式上下文参数（`%flurry.ctx`）传递，优先分配固定参数寄存器并在调用间保活。
- **同步顶层入口 / `^attrs.abi(.c)` 出口边界**：在自身栈帧上零初始化一个 64B `TaskContext` 局部槽（`stack_pool = default_pool_vtable`、`drop_chain_head = &local_boundary_sentinel`），并将其地址向下传递——彻底消灭 `flurry_default_task` TLS。
- **C 帧屏障（`CBarrierNode`）**：跨 `^attrs.abi(.c)` 外部回调包装在进入外部 C 代码前向 `ctx.drop_chain_head` 压入一个 32B `CBarrierNode`（`kind_flags = 2`），回调正常返回时弹出，彻底取代 `flurry_c_frame_depth` TLS；若回调期间触发跨 C 帧取消或展开，OSDCU 遍历遇到 `CBarrierNode` 时立即触发确定性 trap，严守 [效应 ABI](../algebraic-effect-and-delimited-continuation/effect-abi.md) 中禁止跨 C 帧放弃栈帧的契约。

### 2.4 ABI 分级调用转换与 `^attrs.abi(.c)` 边界协议

不同层级的函数之间相互调用时，编译器按以下确定性协议维护 `%flurry.ctx` 的传递与隔离，全程不触碰任何 TLS 槽：

| 调用方向 | `%flurry.ctx` 处理方式 | 栈上额外开销 |
|---|---|---|
| **Tier 1/2 -> Tier 0** | 直接丢弃 `%flurry.ctx`，按极简原生 ABI 调用 Tier 0 目标函数 | 0 字节、0 额外指令 |
| **Tier 1/2 -> Tier 1/2** | 直接透传当前 `%flurry.ctx` 寄存器参数 | 0 内存访问（寄存器保活） |
| **同步顶层 / C 回调入口 -> Tier 1/2** | 在入口帧栈上零初始化 64B `TaskContext`（`stack_pool = default_pool_vtable`，`drop_chain_head = &sentinel`）并传址 | 仅边界一次 64B 栈槽初始化 |
| **Tier 1/2 -> `^attrs.abi(.c)` 外部函数** | 调用前在当前帧压入 32B `CBarrierNode`（`kind_flags = 2`），返回后立即弹出 | 仅跨外部 C 回调边界发生 |

```text
  [同步主线程 / C 回调入口]
      │  栈上零初始化 local_ctx (64B) + local_sentinel (kind_flags = 1)
      ▼
  [Flurry Tier 1 函数 f(ctx)] ──(无 Drop 叶子调用)──► [Tier 0 纯计算 g()] (不传 ctx)
      │
      ├──(进入外部 C 回调)──► 压入 CBarrierNode (kind_flags = 2) ──► C 代码
      │                                                               │
      │   (若 C 回调内反调 Flurry 并触发跨 C 帧取消/Abort)              ▼
      │   OSDCU 沿 drop_chain_head 扫描命中 CBarrierNode ──► 确定性 trap！
      ▼
  正常返回时弹出 CBarrierNode，恢复原 drop_chain_head
```

这一设计同时满足两项系统级边界保证：
1. **多实例并发安全**：同一线程上不同隔离边界或不同协程切换时，所有状态完全封装在 `TaskContext` 指针之内，不存在任何线程级隐式状态交叉污染；
2. **静态与动态双防线**：编译期阻止对跨外部 C 帧的捕获型效应做非托管传播，运行时由 `CBarrierNode` 对动态间接回调兜底，确保不会跳过 C 帧栈清理而破坏外部库不变量。

---

## 3. OSDCU：跨栈直链冷态展开（Out-of-Stack Drop-Chain Unwinding）

### 3.1 设计哲学与核心不变量

OSDCU 依托 Flurry 语言层面的三项核心不变量，在保留原生有栈协程人体工学与全平台硬件安全特性（Intel CET 影子栈、ARM64 PAC 指针认证）的前提下，彻底规避了 DWARF 表驱动展开、热路径控制字轮询、无栈状态机代码膨胀以及返回地址篡改的固有弊端：

1. **错误行 `!E T` 与栈展开严格正交**：所有业务/领域错误均通过原生错误行与普通返回值 ABI 传递，绝不触发栈展开。OSDCU 仅服务于两类控制流终止事件：**Safe Cancellation（安全取消 / 续体放弃）** 与 **New Abort（契约违背 / 断言 / 越界 / 默认分配器 OOM / 显式 panic）**。
2. **被展开帧永不“中间恢复”**：无论是安全取消还是 Abort，语义上只要求按严格 LIFO 次序析构沿途存活的 `Drop` 对象，并回到最近的限定作用域或故障隔离边界，绝不会在被展开帧的中间位置恢复 SSA 寄存器上下文继续执行。
3. **池化有栈模型天然存在宽敞的外层驱动栈 `S0` 与冻结的任务栈 `S`**：当任务栈 `S` 处于挂起状态或已切回外层栈 `S0` 时，只要 `S` 在归还 `StackPool` 之前保持内存映射有效，驻留在 `S` 栈帧中的所有 `DropFrame` 地址、字段偏移与局部指针均 100% 合法，因此所有 `Drop` 清理代码完全可以在宽敞的 **`S0`** 上直接执行，既不切换回 `S`，也不占用 `S` 的一字节栈深。

```text
   冻结的任务栈 S (512B/1KiB BoundedStackPool 槽)          外层驱动栈 S0 (宽敞 OS 栈)
  ┌──────────────────────────────────────────┐          ┌───────────────────────────────┐
  │ Frame f3 (无 Drop，完全跳过，0 ns 开销)    │          │ cancel_suspended_task(T, ctx) │
  ├──────────────────────────────────────────┤          │   遍历 node = ctx.drop_head   │
  │ Frame f2:                                │          │     │                         │
  │   DropNode_2 { prev ──► DropNode_1,      │◄─────────┼─────┤ 调用 node.thunk(        │
  │                thunk, frame_ptr, state } │          │     │   node.frame_ptr,       │
  │   DropFrame_2 { file_handle, lock_guard }│◄───(读取)─┼─────┤   node.live_state, ctx) │
  ├──────────────────────────────────────────┤          │     ▼                         │
  │ Frame f1:                                │          │   thunk 在 S0 上执行 Drop     │
  │   DropNode_1 { prev ──► BoundarySentinel }│         │   （支持异步挂起与深层析构）    │
  │   DropFrame_1 { scope_guard }            │          └───────────────────────────────┘
  └──────────────────────────────────────────┘
```

### 3.2 `DropNode` 布局与冷态清理 Thunk

仅对**静态分析判定存在跨可挂起或可中止调用点的活跃 `Drop` 局部变量**的函数（典型程序中仅占约 10–15%），编译器才在其栈帧上分配一个 32 字节的侵入式 `DropNode` 与紧凑的 `DropFrame`：

```text
-- 32 字节栈上侵入式节点（只在函数入口入链一次、出口出链一次；循环内绝不入链/出链）
struct DropNode {
    prev       : *DropNode,                             -- 跳帧直指上一个真正有 Drop 的祖先帧
    thunk      : coldcc fn(*u8, u32, *TaskContext),     -- 位于 .text.unlikely 的冷态清理函数
    frame_ptr  : *u8,                                   -- 指向本帧紧凑的 DropFrame（仅含 Drop 局部量）
    live_state : u32,                                   -- 静态状态号或动态位掩码（标记哪些 Drop 槽位活跃）
    kind_flags : u32,                                   -- 0 = normal DropNode, 1 = BoundarySentinel, 2 = CBarrierNode
}
```

关键布局约束：
- **循环零入链/出链**：函数体内无论存在多少层嵌套循环或分支，整个函数仅在入口处将 `DropNode` 链接至 `ctx.drop_chain_head` 一次，并在正常返回前将 `ctx.drop_chain_head` 恢复为 `node.prev` 一次；循环内局部 `Drop` 槽位的生灭仅更新 `live_state` 位掩码（单条整数 store）。
- **冷热代码彻底分离**：清理逻辑整体外提至独立的 `coldcc` 函数并放置于 `.text.unlikely` 节，不占据热函数的指令缓存（L1 I-Cache）空间。
- **紧凑 `DropFrame`**：只有需要跨可挂起/可中止调用点存活且带非平凡 `Drop` 的局部对象才落入 `DropFrame`；所有标量、指针、切片视图与纯值局部变量均不进入 `DropFrame`，保持完全可寄存器化。

### 3.3 热路径代码生成与 LLVM 优化零污染证明

| 函数类别 | 典型程序占比 | 入口/出口开销 | 调用点后开销 | LLVM IR 形态 | 优化影响 |
|---|---|---|---|---|---|
| **无跨调用活跃 `Drop` 的函数**（数学、解析器、SIMD、切片视图、纯函数、叶子函数） | **~85–90%** | **0 指令** | **0 指令、0 分支** | 100% `nounwind` 直线 CFG | **0% 损耗**（与关闭异常表时的纯 C IR 等价） |
| **含跨调用活跃 `Drop` 的函数**（持有 `File` / `Socket` / `Vec` / `AsyncScopeGuard`） | **~10–15%** | 入口 2 store + 出口 1 store | **0 分支、0 `invoke`、0 `landingpad`**；仅在 `Drop` 生命周期变化且跨可中止/可挂起调用前写 1 条 `live_state` store | **完全扁平 `nounwind` CFG**，清理逻辑完全外提至 `.text.unlikely` 独立冷函数 | 非 `Drop` 局部量 100% 参与 SROA / 寄存器分配 / SIMD；热函数体不膨胀，内联不受阻 |

**四项关键健全性保证（防止 LLVM DSE 与指令重排破坏清理正确性）**：

1. **Alias 逃逸锚定**：函数入口将 `&drop_node`（其 `frame_ptr` 字段指向 `&drop_frame`）写入外部指针 `ctx.drop_chain_head`。LLVM 别名分析天然知晓 `drop_frame` 与 `drop_node.live_state` 对所有可能访问 `ctx` 的可中止/可挂起调用可见，因此必然在调用发生前将最新状态刷出到内存，绝不会误判为死存储（Dead Store）而消除；与此同时，**所有非 `Drop` 局部变量均未进入 `drop_frame`**，不会发生伪逃逸，寄存器分配与向量化完全不受干扰。
2. **只读却可能越界 Abort 的 Callee**：对于诸如带边界检查的只读索引访问等函数，LLVM IR 中**不得**标注 `readnone`，而必须标注 `memory(read, inaccessiblemem: readwrite)`（或将 `ctx` 标记为可观测内存域），从建模上阻止 LLVM 把调用点之前的 `drop_node.live_state` 更新下沉到该可能 Abort 的调用之后。
3. **内联与 `DropNode` 合并**：当含 `Drop` 的小函数 `g` 被内联进调用者 `f` 时，`fcu_iir` 将二者的 `DropFrame` 与 `live_state` 位域合并为**同一个 `DropNode`**，消除内联后额外产生的多层链表入链/出链。
4. **Move-Exactly-Once 精确性**：依托 `fcu_verify/src/affine_cleanup.rs` 已精确推导的仿射移动状态，在一个 `Drop` 变量按值 move 进被调函数之前，编译器立即清零其在调用者 `DropNode.live_state` 中的对应活跃位；若被调函数随后在内部触发 Abort，由被调函数自己的 `DropNode` 负责析构该对象，绝不发生二次 `Drop` 或资源泄漏：

```flurry
-- 展示 Move-Exactly-Once 与 live_state 精确位清除语义
fn transfer_handle(h: OwnedHandle) -> #IoOps void {
    -- 进入此处时，h 的所有权已移交本帧；若后续 perform 取消，由本帧 thunk 析构 h
    flush_handle(h.ref)#;
}

fn caller_path(path: str) -> #IoOps !IoErr void {
    let h = open_handle(path)#!;      -- live_state |= (1 << slot_h)
    inspect_header(h.ref)#;           -- 若此处挂起并被取消：thunk 析构 h
    transfer_handle(h)#;              -- 调用前先清零 slot_h 位，再移交所有权；绝不双重 Drop
}
```

### 3.4 两条展开路径的统一执行协议

OSDCU 用同一套 `drop_chain_head` 跳帧遍历引擎统一处理高并发取消与低频任务故障：

#### 路径 A：Safe Cancellation / Continuation Abandonment（100 万并发核心路径）

当任务 `T` 挂起在池化栈 `S` 上，因父作用域提前退出、`await_any` / `with_timeout` 竞速败者淘汰或 Silver UI 打断动画/卸载组件而被取消时，调度器已运行在**外层驱动栈 `S0`** 上：

```text
cancel_suspended_task(T, ctx):
  1. 原子置位 ctx.state_flags |= UNWINDING_CANCEL
     -- 屏蔽外层重复下发的取消信号，允许清理期间安全执行异步挂起操作（对齐 Nessa）
  2. 触发 cancel_hook：撤回 T 在 io_uring / 时间轮 / Channel / Mutex 上的等待登记
  3. 级联取消并等待 T 的全部子任务收敛（严格保证子先于父清理）
  4. 【零栈切换】直接检查 ctx.drop_chain_head：
     • 快路径（head == boundary_sentinel，无任何活跃 Drop）：
         直接归还栈槽 S 至来源 StackPool！耗时 ~2 ns（100 万无状态任务取消仅 ~2 ms！）
     • 常规路径（存在活跃 Drop）：
         在 S0 上直接沿 node = head 逐节点跳帧遍历（0 ns 跳过一切无 Drop 中间帧）：
           - 若 node.kind_flags == C_BARRIER -> 触发确定性 trap（遵守 effect-abi.md 禁跨 C 帧放弃契约）
           - 若 node.kind_flags == BOUNDARY_SENTINEL -> 停止
           - 否则调用 node.thunk(node.frame_ptr, node.live_state, ctx)
             （此时 S 完整冻结在内存中，S 上一切局部地址 100% 有效；
              thunk 跑在宽敞的 S0 上，可自由执行 Drop 甚至挂起等待子作用域排空！）
  5. 清除 UNWINDING_CANCEL，将栈槽 S 归还来源 StackPool
```

#### 路径 B：New Abort / Task Panic（低频故障路径）

当正在栈 `S` 上执行的深层函数触发 Abort（前置/后置契约失败、断言失败、数组越界、默认分配器 OOM 或显式 `panic`）：

```text
flurry_abort_enter(ctx, payload):
  1. 若 (ctx.state_flags & UNWINDING_ABORT) != 0 -> Drop 内二次 Abort，立即 trap！
  2. 置位 UNWINDING_ABORT，写入 ctx.abort_payload = payload
  3. 若当前位于独立池化栈 S（ctx.active_cont != null）：
       • 通过 flurry_ctx_switch 直接切回外层栈 S0（100% 正常 ret / CET & PAC 兼容）
       • 在 S0 上运行与路径 A 相同的 drop_chain_head 跳帧展开（遇 CBarrierNode 立即 trap）
       • 归还栈槽 S，向隔离边界交付 AbortPayload（单任务/单请求故障隔离，不拖垮整个进程）
  4. 若当前位于顶层 OS 栈（无独立 S）：
       • 直接在宽敞的 OS 栈上沿 drop_chain_head 展开至顶层隔离边界哨兵并交付/退出进程
```

### 3.5 与主流展开架构的技术权衡矩阵

下表从热路径指令成本、LLVM 优化交互、100 万并发取消延迟、异步清理能力与栈深影响等维度，对比表驱动 EH、控制字/标志轮询、无栈状态机变换与 Flurry OSDCU 的结构性权衡：

| 维度 | 表驱动 DWARF / SEH 展开 | `{T, ptr}` / Flag 轮询（旧实现等） | 无栈状态机变换（Stackless `async`） | **Flurry OSDCU** |
|---|---|---|---|---|
| 无 `Drop` 函数热路径（~85–90%） | 0 正常指令（但 `invoke` 边增加 CFG 约束） | 每调用 1–3 指令 + 占用返回寄存器 | 0 额外栈展开开销 | **0 指令、0 分支、纯 `nounwind`** |
| 有 `Drop` 函数热路径（~10–15%） | 0 正常指令（landingpad 增大函数体并影响内联） | 每调用 1–3 指令 + 多块 CFG | 状态机标签读写与槽位提升 | **入口 2 store + 出口 1 store + 状态变更 1 store；调用后 0 分支** |
| LLVM 优化友好度 | 受 `invoke` / `landingpad` 制约 | 中等（调用后显式分支阻断部分优化） | 中等（跨挂起点变量存入状态机结构体） | **近 100%（扁平 `nounwind` CFG + `.text.unlikely` 冷 thunk）** |
| 100 万并发取消延迟 | **10–50 秒**（全局锁 + 逐帧元数据解码） | 150–400 ms | 50–100 ms | **~2–50 ms**（无 Drop 2 ns 直释，有 Drop 跳帧直调） |
| `Drop` 内支持异步挂起清理 | 不支持 | 难以表达 | 不支持（Drop 为同步签名的单步调用） | **原生支持（运行于 `S0` + `UNWINDING_CANCEL` 屏蔽）** |
| 对 `BoundedStackPool` 栈深影响 | 较高（需预留展开帧空间） | 必须计入整条 `Drop` 调用链栈深 | 不适用（无独立任务栈） | **0 额外栈深（`Drop` 跑在 `S0`，不占任务栈）** |
| 二进制体积增量 | +15–30%（`.eh_frame` + LSDA） | +10–20% | 随异步调用图与泛型实例化增长 | **+2–5%（每 `Drop` 函数仅 1 个冷 thunk，0 EH 表）** |
| CET / PAC / 全平台兼容 | 依赖平台 ABI（DWARF / SEH 差异显著） | 兼容 | 兼容 | **100% 通用（不篡改 RA、纯标准 LLVM 21 IR）** |

### 3.6 `live_state` 编码、内联槽位合并与嵌套栈（`S2 -> S1 -> S0`）展开时序

为了兼顾小函数的零开销与复杂分支函数的精确析构，OSDCU 对 `DropNode.live_state` 采用两级统一表示策略：

1. **位掩码模式（`<= 32` 个需跨调用析构的独立槽位，覆盖 99%+ 含 `Drop` 函数）**：
   - 每个 `DropFrame` 槽位 `i` 对应 `live_state` 的第 `i` 位；
   - 对象构造完成并写入 `DropFrame[i]` 后执行 `live_state |= (1u32 << i)`；
   - 对象在作用域内正常析构或按值 move 移交被调函数前，立即执行 `live_state &= ~(1u32 << i)`；
   - 冷态 `thunk` 按逆声明顺序（LIFO）从高位到低位检查位掩码，仅对置位槽位调用对应 `Drop.drop`。
2. **静态状态表模式（超过 32 个活跃槽位或存在条件初始化顺序依赖）**：
   - `live_state` 保存由 `fcu_verify/src/affine_cleanup.rs` 生成的紧凑状态编号，冷态 `thunk` 在 `.text.unlikely` 内通过只读跳转表按状态号逆序析构所有活跃对象。
3. **内联 `DropNode` 合并**：
   - 当被调函数 `g`（含 2 个 `Drop` 槽）被内联入调用者 `f`（含 3 个 `Drop` 槽）时，`fcu_iir` 将 `g` 的槽位并入 `f` 的同一 `DropFrame`（槽位 3、4），仅在调用区间置位与清零对应位，彻底消除内联后的嵌套 `DropNode` 链表操作。
4. **嵌套限定续体（`S2 -> S1 -> S0`）级联展开时序**：
   - 假设驱动栈 `S0` 启动外层续体栈 `S1`，`S1` 又启动内层续体栈 `S2`；
   - 当 `S1` 所属作用域触发取消或 `S2` 内部触发 Abort 时，`S2` 的 `DropNode` 链以 `S2` 的边界哨兵为终点，`S1` 的 `DropNode` 链以 `S1` 的边界哨兵为终点；
   - 调度器在 `S0` 上**先展开 `S2`（执行 `S2` 全部 LIFO `Drop` 并归还 `S2` 栈槽），再展开 `S1`（执行 `S1` 全部 LIFO `Drop` 并归还 `S1` 栈槽）**，严格遵守内层先于外层析构且全部清理执行于 `S0` 的不变量；
   - 若在任一 `Drop` 析构函数内部再次触发 Abort，`flurry_abort_enter` 检测到 `UNWINDING_ABORT` 已置位，立即触发确定性硬件 trap，杜绝双重展开导致的状态破坏。

---

## 4. `bounded_stack_bytes` 反射与 `.use(pool)` 完整接线（Silver `P0-3`）

### 4.1 补齐前端与 VM 断链

为使编译期静态栈界认证对所有标准库与用户包可用，本提案补齐前端与 comptime VM 的完整通路：

1. **`fcu_elab/src/exprs.rs`**：识别集中绑定 `.bounded_stack_bytes'builtin`（位于 `library/builtin/bindings.fl:822`），将其直接降为 `BodyIr` 中的 `ExprView::ReflectUnary { op: ReflectUnaryOp::BoundedStackBytes, operand }`；同时在 `comptime_vm/src/vm.rs` 的 `eval_named_builtin_intrinsic` 中补充 `"bounded_stack_bytes"` 转发分支作为双保险，确保无论走直接求值还是反射求值均产出一致结果。
2. **公开库验证路径**：端到端打通以下四项公开反射与静态断言接口：
   - `meta.runtime.bounded_stack_bytes(worker_fn)`（返回 `?usize`，静态有界时返回上界字节数，无界时返回 `null`）；
   - `std.runtime.bounded_stack_bytes_for(worker_fn)`；
   - `std.runtime.verify_bounded_stack_bytes(worker_fn, 1024)`；
   - `std.runtime.require_bounded_stack_bytes(worker_fn, 1024)`（编译期硬断言，超出或无界时直接产生编译错误）。

```flurry
-- 合法有界协程：含 Capturing / Async perform，经边界截断语义仍获静态栈界认证
fn light_worker() -> #SilverLoopOps void {
    let tick = SilverLoopOps.next_vsync()#.await;
    let _elapsed = tick.dt_secs;
}

-- 编译期校验：确保 light_worker 可安全运行于 1024 字节池化栈槽中
comptime {
    std.runtime.require_bounded_stack_bytes(light_worker, 1024usize);
}

-- 拒绝反例：直接递归构成单栈调用环，bounded_stack_bytes 返回 null
fn unbounded_rec(n: u32) -> u32 {
    if n == 0u32 { return 0u32; }
    1u32 + unbounded_rec(n - 1u32)
}
-- 下行在编译期会被拒绝：unbounded_rec 属于 cyclic SCC，无法证明有限栈深
-- comptime { std.runtime.require_bounded_stack_bytes(unbounded_rec, 1024usize); }
```

### 4.2 修正 `fcu_verify` 限定边界栈上界算法

针对 `compiler/fcu_verify/src/memory_effects.rs:3175` 与 `flow_behavior.rs:991-1023` 实施以下语义修正：

1. **核心边界截断语义（修复关键语义缺陷）**：
   - 当静态分析遇到未在本函数内处理的 `EffectAbi::Capturing` 或 `EffectAbi::Async` perform 时，**绝不置 `StackBoundKind::Unbounded`**。
   - 该 perform 是**限定边界截断点**：外层效应处理器运行在驱动栈 `S0` 上，本任务栈 `S` 仅需承担该挂起点的最小现场保存开销——即 `CTX_SWITCH_SAVE_BYTES = 64` 字节 + 实参/返回值槽对齐字节数 + 调用帧返回地址与栈对齐 32B。
   - 真正导致 `StackBoundKind::Unbounded` 的条件严格收敛为以下四类：
     - `in_cyclic_scc`（单栈上的直接递归或互递归调用环）；
     - `mem.has_dynamic_call`（缺乏静态栈上界声明的动态接口分发或函数指针调用）；
     - 直接调用的普通非截断子函数本身判定为 `Unbounded`；
     - 显式调用未标注静态栈上界的外部 C ABI 函数。
2. **与 OSDCU 协同的精准栈深公式**：
   - 因 OSDCU 将所有 `Drop` 清理 thunk 转移至外层驱动栈 `S0` 上执行，**整条 `Drop` 调用链的栈深完全不计入协程栈 `S` 的 `bounded_stack_bytes`**。即使一个轻量协程在栈上持有多重复杂 RAII 句柄（例如文件描述符、锁守卫与异步作用域守卫），其静态认证栈界仍可稳定落入 `512B` 或 `1024B` 槽位。
   - 在 LLVM post-isel `.stack_sizes` 机器级复核落地前，帧大小与整树栈界采用保守安全上界公式：
     $$\text{frame\_bytes}(f) = \text{align}_{16}\!\left(\text{locals\_bytes}(f) + \text{drop\_node\_bytes}(f) + \text{spill\_margin}(f) + 64\right)$$
     $$\text{bounded\_stack\_bytes}(f) = \text{frame\_bytes}(f) + \max_{g \in \text{direct\_callees}(f)} \text{bounded\_stack\_bytes}(g)$$
   - 其中，当调用目标为未捕获的 `Capturing` / `Async` perform 截断点时，其对 `max` 项的贡献为上述最小保存开销而非处理器自身栈深。
   - 长期演进（M3+）接入 LLVM `-fstack-size-section` 读取后端指令选择与寄存器分配之后的实际机器帧大小，在链接/物化前做二次硬校验：一旦后端溢出导致真实机器帧超过声明的 `slot_bytes`，编译器直接报错拒绝生成不安全产物。

### 4.3 Zero-TLS `.use(pool)` 与 `BoundedStackPool` 接线

`5f711a9a` 已在前端打通 `(expr).use(pool)` 语法与 `FlurryStackPoolVtable` 桥接；在 Zero-TLS 架构落地后进一步升级为：

- 彻底消除 `flurry_cont_swap_pool` 对 TLS `flurry_default_task` 的任何修改；
- `(expr).use(pool)` 在构造子作用域 `TaskContext` 时直接将 `ctx.stack_pool = &pool_vtable` 向下传入，离开作用域时自然恢复外层 `ctx`——无论正常返回、错误行 `!` 早退、取消还是 Abort，均 100% 对称安全；
- 构造 `%flurry.cont` 续体对象时，将 `{ acquire, release, ctx }` 按值拷贝进续体头部，防止外层局部 `pool_vtable` 离开词法作用域后造成悬空指针；
- `^attrs.effects.stack_strategy(.bounded_pool)` 在编译期自动结合 `bounded_stack_bytes` 校验目标 `BoundedStackPool<slot_bytes>` 容量充足，并将 `req_bytes = certified_bound` 传入 `flurry_cap_run_with_handlers`，彻底消除旧式 256 KiB + 逐栈 `mprotect` 带来的 Linux 65530 VMA 上限瓶颈。

### 4.4 `bounded_stack_bytes` 判定矩阵与拒绝诊断边界

为确保静态栈界认证健全（sound，绝不低估真实栈深）且对协程实用（不被 `Capturing`/`Async` 截断点误杀），编译器按以下判定矩阵对每个目标函数求值：

| 函数调用图特征 | `bounded_stack_bytes` 返回值 | 说明与处理方式 |
|---|---|---|
| 纯直线计算 / 有界静态调用树（无环、无未标注动态调用） | `certified_bytes`（非 `null`） | 按帧上界公式逐层累加，可直接接入 `BoundedStackPool<slot_bytes>` |
| 含未处理的 `Capturing` / `Async` perform（如 `pull_event()#`、`sleep_ns()#`） | `certified_bytes`（非 `null`） | 仅计入边界截断保存开销（`64B` + 实参/返回值槽对齐 + `32B`），不计外层处理器栈深 |
| 含跨挂起点活跃 `Drop` 对象（如 `File`、`AsyncScopeGuard`） | `certified_bytes`（非 `null`） | 仅计入本帧 32B `DropNode` 与 `DropFrame` 槽位；`Drop.drop` 调用链运行于 `S0`，**不计入 `S` 栈深** |
| 直接递归或互递归调用环（`in_cyclic_scc`） | `null`（`Unbounded`） | `require_bounded_stack_bytes` 在编译期明确报错拒绝，应改用迭代或 `GuardedStackPool` |
| 无静态上界声明的函数指针 / 动态接口调用（`mem.has_dynamic_call`） | `null`（`Unbounded`） | 编译期无法闭合未知目标栈深，拒绝进入固定小槽位池 |
| 调用未标注栈界的外部 `^attrs.abi(.c)` 函数 | `null`（`Unbounded`） | 外部原生库可能执行深层调用或延迟符号解析，拒绝静态认证 |

```flurry
-- 拒绝反例：通过动态函数指针间接调用，触发 mem.has_dynamic_call -> bounded_stack_bytes 返回 null
fn call_indirect(cb: fn(u32) -> u32, x: u32) -> u32 {
    cb(x)
}

-- 下行在编译期会触发栈界认证失败诊断：
-- comptime { std.runtime.require_bounded_stack_bytes(call_indirect, 512usize); }
```

---

## 5. 实施阶段与验收门禁

| 阶段 | 核心交付 | 验收门禁与实测状态 |
|---|---|---|
| **Phase A（Zero-TLS 底座）** | 消除 `llvm_emit.rs` 全部 `_FL_eff_*` / `__flurry_direct_abort_flag` TLS 与 `fcu_continuations.rs` 全部 6 个 TLS；隐式 `%flurry.ctx` 参数传递与 `Once` 化 `LLVMParseCommandLineOptions` | **已通过**（`0d2e6c8b`）：`fcu_continuations_e2e`（含 `-O0` / `-O3` ELF 0-TLS 门禁）与 718 例 `advtest` 0 回归，Flurry / `cont_rt` TLS 符号数 `== 0` |
| **Phase B（OSDCU 落地）** | `fcu_verify` 计算 `HAS_DROP_ACROSS_UNWIND` 与精确 Move-Exactly-Once 活跃位；`fcu_iir` 移除 `call flurry_cont_is_aborting()`，全函数 `nounwind`，仅为跨可中止调用含活跃 `Drop` 的函数生成 32B `DropNode` + `.text.unlikely` `coldcc` 冷 thunk；实现 `S0` 跨栈跳帧取消与 Abort 展开 + `CBarrierNode` trap + 双重 Abort trap | **已通过**（`d42b5942`）：Drop-free 函数 IR 断言 `nounwind` 且 0 展开分支；Safe Cancel 与嵌套 `S2 -> S1` 100% 在 `S0` 执行 LIFO `Drop`；`CBarrierNode` 与双重 Abort 触发确定性 trap |
| **Phase C（`bounded_stack_bytes` + `BoundedStackPool`）** | 打通前端/VM `bounded_stack_bytes` 反射、修复 `fcu_verify` 对 `Capturing` / `Async` perform 的边界截断语义（且 OSDCU `Drop` 链不计入协程栈深）、将 `.use(pool)` 改为 Zero-TLS `ctx.stack_pool` 传递并将 `{ acquire, release, ctx }` 值拷贝入 `%flurry.cont` 防逃逸悬空 | **已通过**（`37734efb`）：源码级 `require_bounded_stack_bytes` 正反例与递归拒绝通过；实跑 **1,000,000 并发 `BoundedStackPool<1024usize>` 协程**（50 万恢复校验 + 50 万 OSDCU 取消、0 槽泄漏、0 ELF TLS、`/proc/self/maps` VMA `< 128`） |

> **后续演进（M3+）**：接入 LLVM `-fstack-size-section` 读取 post-isel 机器帧实际字节数，在链接/物化前对声明的 `slot_bytes` 做机器级二次硬校验，闭合静态保守估算与最终机器栈帧之间的最后一环。

---

## 6. 端到端集成示例与 CI 门禁验证清单

### 6.1 编译期栈界认证与 Zero-TLS `.use(pool)` 组合示例

下面的完整示例展示了业务协程如何在不引入任何 TLS 或手写取消标志的前提下，组合 `bounded_stack_bytes` 静态认证、`BoundedStackPool` 连续 Slab 池化栈与 OSDCU 自动清理：

```flurry
struct LeaseGuard {
    released: *u32,
}

impl Drop for LeaseGuard {
    fn drop(*self) {
        -- OSDCU 保证此清理在驱动栈 S0 上执行，不消耗任务栈 S 的 1024B 槽位
        self.released.*.* += 1u32;
    }
}

-- 含 Capturing/Async perform 与跨挂起点活跃 Drop 的轻量任务函数
fn pooled_worker(released: *u32) -> #YieldOps void {
    let _lease = LeaseGuard { released: released };
    YieldOps.suspend_once()#;
}

-- 1. 编译期静态认证：含 perform 截断与 Drop 仍满足 1024B 槽位上界
comptime {
    std.runtime.require_bounded_stack_bytes(pooled_worker, 1024usize);
}

-- 2. 运行时通过 Zero-TLS .use(pool) 将整段作用域绑定至连续 Slab 有界栈池
fn run_on_bounded_pool(
    pool: *std.runtime.BoundedStackPool<1024usize>,
    released: *u32,
) -> void
{
    (do {
        pooled_worker(released)#;
    }# {
        YieldOps.suspend_once(k) => {
            -- 放弃续体 k 时，OSDCU 在 S0 上跳过无 Drop 中间帧并确定性调用 LeaseGuard.drop，
            -- 随后将 1024B 栈槽归还 pool，全程 0 TLS 访问、0 堆分配
        },
    }).use(pool);
}
```

### 6.2 自动化 CI 回归与门禁检查矩阵

为防止后续编译器演进在无意间回引入 TLS 符号、展开分支或栈界回归，以下 6 项门禁持续纳入集成测试套件：

| 门禁类别 | 检查方法与断言条件 | 覆盖风险 |
|---|---|---|
| **ELF / Mach-O 零 TLS 门禁** | 在 `-O0` 与 `-O3` 产物上扫描符号表与节头：`.tdata`/`.tbss` 来自 Flurry 与 `flurry_cont_rt` 的条目数为 `0`，无 `_FL_eff_*` / `__flurry_direct_abort_flag` / `__tls_get_addr` / `TPOFF` | 防止任何新 pass 或 runtime helper 隐式引入 TLS |
| **LLVM IR `nounwind` 零分支门禁** | 对无跨调用活跃 `Drop` 函数断言 LLVM IR 具备 `nounwind` 属性且不含 `flurry_cont_is_aborting`、`invoke` 或 `landingpad` | 防止热路径回退至旧式控制字轮询或 EH 表 |
| **OSDCU 跨栈 LIFO 清理门禁** | 验证单层 `S1 -> S0` 与嵌套 `S2 -> S1 -> S0` 在取消与 Abort 下全部 `Drop` 按严格逆序于 `S0` 执行，Move 后变量绝不双重析构 | 防止活跃位掩码更新滞后或遗漏清除 |
| **安全红线确定性 trap 门禁** | 分别构造跨 `CBarrierNode` 放弃续体与 `Drop` 内部二次 Abort 用例，断言二者均触发确定性硬件 trap | 防止未定义栈破坏或无限递归展开 |
| **`bounded_stack_bytes` 正反例门禁** | 验证含 `Capturing`/`Async` perform 协程通过认证，同时验证直接递归、互递归、函数指针与未标注 extern C 均被编译期拒绝 | 防止栈界分析误拒协程或放行无界递归 |
| **百万并发 VMA 与零泄漏门禁** | 实跑 1,000,000 并发 `BoundedStackPool<1024usize>` 协程（50 万恢复 + 50 万取消），断言 `active_slots == 0` 且 `/proc/self/maps` VMA `< 128` | 防止回归至逐栈 `mprotect` 或槽位/上下文泄漏 |

### 6.3 面向下游提案的稳定契约接口

本提案交付的三项底层能力直接构成 [Proposal 0005](0005-cooperative-async-control-chain-and-1m-concurrency.md) 与 [Proposal 0006](0006-silver-interruptible-async-control-chains.md) 的不可变基础契约：

1. **零 TLS 调度自由度**：由于任务执行状态完全收敛于显式传递的 `TaskContext*`（64 字节单缓存行）与不可变祖先 evidence 快照，调度器可在任意时刻以单次指针切换在同一 OS 线程上复用数十万乃至上百万个挂起任务槽，不存在任何需要随上下文切换保存/恢复的隐式线程局部状态。
2. **可组合的取消与故障隔离**：上层结构化并发作用域（`AsyncScopeGuard`）、竞速组合子（`await_first` / `with_timeout`）与 GUI 组件卸载统一建立在 OSDCU 的 `drop_chain_head` 跳帧展开协议之上；单个任务的 Abort 仅沿本任务链展开至隔离边界并交付 `AbortPayload`，不会破坏宿主进程中其他并发任务的状态。
3. **小槽位有界栈池的静态安全底线**：借助 `bounded_stack_bytes` 对 `Capturing` / `Async` perform 的边界截断语义以及 OSDCU 将 `Drop` 链外移至 `S0` 的特性，上层运行时得以在不牺牲 RAII 资源清理与线性可读控制流的前提下，将百万级并发协程安全装载进 `512B`–`1024B` 的连续 Slab 池化栈槽，并由编译期断言与后续 M3+ `-fstack-size-section` post-isel 复核共同兜底栈安全。
