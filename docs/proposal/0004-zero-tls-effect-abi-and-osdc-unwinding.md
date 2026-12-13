# Proposal 0004: 完全无 TLS 效应 ABI、OSDCU 跨栈直链冷态展开与有界栈上界反射

- **状态**：Implemented（Phases A/B/C 已全部落地并验证；M3+ `-fstack-size-section` post-isel 二次复核留作后续增强）
- **实现提交**：
  - Phase A（Zero-TLS 效应与续体 ABI）：`0d2e6c8b`
  - Phase B（OSDCU 跨栈直链冷态展开）：`d42b5942`
  - Phase C（`bounded_stack_bytes` 反射、边界截断栈界与 1M `BoundedStackPool`）：`37734efb`
- **日期**：2026-12-13
- **关联正式文档**：
  - `docs/algebraic-effect-and-delimited-continuation/effect-abi.md`
  - `docs/algebraic-effect-and-delimited-continuation/multi-prompt-delimited-continuation.md`
  - `docs/algebraic-effect-and-delimited-continuation/async-algebraic-effect.md`
- **关联提案**：
  - [Proposal 0005: 对齐 Nessa 的无抢占异步效应控制链与 100 万并发架构](0005-cooperative-async-control-chain-and-1m-concurrency.md)
  - [Proposal 0006: Silver GUI 灵活异步控制链设计（可中断动画、手势切换与零样板交互）](0006-silver-interruptible-async-control-chains.md)
  - 历史需求源：`tmp/silver-design/04-compiler-wishlist.md`（`P0-3`、`P1-1`）

---

## 1. 背景与核心目标

当前 FCU 后端仅对**不含捕获的同步 `Direct` / `DirectPassing` 效应**实现了无 TLS 的参数化 evidence passing（由 `fcu_continuations_e2e.rs` 验证）。但只要程序涉及 `Capturing` 效应、`async effect`（`AsyncRuntimeOps`）或同步栈池 `.use(pool)`，现行实现存在四大结构性瓶颈，直接阻断 **100 万并发（1M concurrency）** 与 **业界顶尖延迟/内存/优化质量**：

1. **残留重度 TLS 依赖（违背完全无 TLS 的 ABI 硬约束）**：
   - `compiler/fcu_iir/src/llvm_emit.rs`：`EffectAbi::Capturing` perform（`4816`）、捕获作用域内 `tls_mirror`（`3573..3594`, `4805`, `5110`, `5260..5284`）以及 `__flurry_direct_abort_flag`（`3360`, `5356`, `5385`, `7469`）均生成 ELF TLS 全局变量。
   - `compiler/luna/src/host/fcu_continuations.rs:608-629`：`flurry_cont_rt` 仍包含 **6 个 TLS 全局变量**（`flurry_active_cont`、`flurry_c_frame_depth`、`flurry_abort_pending`、`flurry_stack_pool_head`、`flurry_stack_pool_count`、`flurry_default_task`）。
2. **现行中止/展开机制严重损害 LLVM 优化与热路径性能**：
   - `compiler/fcu_iir/src/llvm_emit.rs:7481` 在捕获体内的每一次调用之后都发射外部函数调用 `call i1 @flurry_cont_is_aborting()` 与显式条件分支，破坏内联、SROA、LICM、GVN、尾调用和寄存器分配；
   - 早期 `{ T, ptr }` 控制字返回占用了返回寄存器并逼出 `sret` 内存拷贝；
   - DWARF / Itanium EH 又存在 `invoke` 污染 CFG、展开 2–10 µs/帧（含 `dl_iterate_phdr` 全局锁，100 万并发取消需要数十秒）、无法在 landingpad 内挂起清理等致命缺陷。
3. **256 KiB + 逐栈 `mprotect` 撞穿 Linux VMA 墙**：
   - `compiler/luna/src/host/fcu_continuations.rs:34,1106` 默认每栈分配 `256 KiB` 并加 1 个 `mprotect(PROT_NONE)` 保护页（每活栈 **2 个 VMA**），TLS 仅缓存 16 个栈。
   - 在默认 `vm.max_map_count = 65530` 的 Linux 上，并发量不到 **3.3 万**就会 `ENOMEM` 崩溃，更无法支撑 100 万并发。
4. **`bounded_stack_bytes` 反射断链与边界语义错误（Silver `P0-3`）**：
   - 前端 `fcu_elab` 从未发射 `ReflectUnaryOp::BoundedStackBytes`，`comptime_vm/src/vm.rs` 的 `eval_named_builtin_intrinsic` 亦缺 `"bounded_stack_bytes"` 分支；
   - `fcu_verify/src/memory_effects.rs:3175` 与 `flow_behavior.rs:1010` 见到任意 `Capturing`/`Async` perform 就强判 `StackBoundKind::Unbounded`，导致所有含 `pull_event()#` 或 `sleep_ns()#` 的协程函数永远返回 `null`。

本提案通过 **三项正交但高度协同的架构演进** 一次性根治上述全部问题：
1. **100% Zero-TLS 效应与续体 ABI**（全效应参数化 Evidence + 隐式 `TaskContext*`）；
2. **OSDCU（Out-of-Stack Drop-Chain Unwinding，跨栈直链冷态展开）** 统一支撑 Safe Cancellation 与 New Abort；
3. **精确边界 `bounded_stack_bytes` 反射 + 零 TLS `.use(pool)` / `BoundedStackPool` 接线**。

---

## 2. 完全无 TLS 效应与续体 ABI

### 2.1 硬不变量（CI 符号门禁）

编译包含 `Direct`、`DirectPassing`、`Capturing`、`Async`、`.use(pool)`、`.use(runtime)` 与取消/中止展开的原生 ELF/Mach-O 产物后，Flurry 生成代码及 `flurry_cont_rt` 必须满足：
- **0 个 `_FL_eff_*`、0 个 `__flurry_direct_abort_flag`、0 个 `flurry_*` TLS 符号**；
- `.tdata` / `.tbss` 中来自 Flurry 编译器与 `flurry_cont_rt` 的条目数为 **0**；
- 禁止产生任何由效应/续体引入的 `__tls_get_addr` 或 `TPOFF` 重定位。

### 2.2 全四类效应统一 Evidence Passing

| 效应类别 | 传递内容（全部作为函数参数或闭包 `env_frame` 字段） | 说明 |
|---|---|---|
| `DirectPassing` | `val_ptr: *Y`（或小值按值直传） | 安装时求值一次，零查找 |
| `Direct` | `(hdl_fn: ptr, hdl_env: ptr)` | 直接间接调用，无栈切换 |
| `Capturing` | `(prompt_id_or_boundary: ptr, hdl_fn: ptr, hdl_env: ptr)`（或单指针 `CapEvidence*`） | `perform` 直接传给 `flurry_cont_suspend(ctx, ev, ...)`，彻底删除 `_FL_eff_*` TLS |
| `Async` | 外层 `AsyncRuntimeOps` Evidence + `scope_id` + 祖先只读快照指针 | 子任务启动时以只读指针继承外层 `DirectPassing` / 祖先 `Async` / 无 `catch` `Direct` 入口 |

- **彻底移除 `tls_mirror`**：捕获体函数（`PendingCapturingBody`）和闭包（`PendingClosure`）把捕获到的外层 evidence 存入各自的 `env_frame` 结构体，不再读写任何 TLS 镜像。

### 2.3 隐式 `TaskContext*` 取代 `flurry_cont_rt` 全部 6 个 TLS

与 `effect-abi.md` 既有语义对齐，但严格落到零 TLS 实现：

```text
-- 64 字节对齐、单缓存行无伪共享、零 TLS，位于任务/顶层边界栈上或 TaskSlot 中
struct TaskContext {
    drop_chain_head : *DropNode,           -- [0..8]   OSDCU 活跃 Drop 链头（空时指向 boundary_sentinel）
    active_cont     : *ContFrame,          -- [8..16]  当前执行栈所属的限定续体帧（原 flurry_active_cont）
    stack_pool      : *StackPoolVtable,    -- [16..24] 当前 .use(pool) / .use(runtime) 生效栈池（原 flurry_stack_pool_*）
    state_flags     : AtomicU32,           -- [24..28] CANCEL_REQ | UNWINDING_CANCEL | UNWINDING_ABORT
    task_gen        : u32,                 -- [28..32] 代际号（ABA 防护 & 调试内省）
    abort_payload   : *AbortPayload,       -- [32..40] New Abort 诊断与来源（无错误行混杂）
    task_id         : u64,                 -- [40..48] 所属 TaskId（0 = 同步非任务顶层）
    runtime_ctx     : *u8,                 -- [48..56] 调度器上下文指针（供取消钩子与栈回收使用）
    boundary_sp     : *u8,                 -- [56..64] 顶层隔离边界保存点（主 OS 栈直接 Abort 兜底）
}
```

**谁传 `ctx: *TaskContext`？**
- **Tier 0 函数（`NO_TRAP_OR_UNWIND` 且效应行为空，约占全程序 85–90%）**：**不传 `ctx`**！保持原生极简 ABI。
- **Tier 1 / Tier 2 函数（含 `Capturing`/`Async` 效应、拥有跨可中止调用的 `Drop`、或可触发 Abort）**：在 `CallConv::FlurryFast` 下将 `ctx: *TaskContext` 作为隐式参数传递（优先占固定参数寄存器，跨调用保活）。
- **同步顶层入口 / `^attrs.abi(.c)` 出口边界**：在自身栈帧上零初始化一个 64B `TaskContext` 局部槽（`stack_pool = default_pool_vtable`）并把地址向下传入——**彻底消灭 `flurry_default_task` TLS**。
- **C 帧屏障**：跨 `^attrs.abi(.c)` 外部回调包装在 `ctx.drop_chain_head` 上压入一个 32B `CBarrierNode`（返回时弹出），彻底取代 `flurry_c_frame_depth` TLS。

---

## 3. OSDCU：跨栈直链冷态展开（Out-of-Stack Drop-Chain Unwinding）

### 3.1 设计哲学与核心不变量

OSDCU 利用 Flurry 独有的三个语言不变量，绕开了 DWARF、控制字轮询、无栈状态机与返回地址改写（违反 Intel CET / ARM64 PAC）的全部死结：

1. **错误行 `!E T` 与展开严格正交**：用户错误永远走普通返回值 ABI，绝不触发展开。展开只处理 **Safe Cancellation** 与 **New Abort**。
2. **被展开帧永不“中间恢复”**：取消和 Abort 只要求按 LIFO 析构沿途存活的 `Drop` 对象并回到最近的限定/隔离边界，绝不在被展开帧中部恢复 SSA 寄存器现场。
3. **池化有栈模型天然存在宽敞的外层驱动栈 `S0` 与冻结的任务栈 `S`**：只要 `S` 在释放回 `StackPool` 之前保持内存有效，`S` 上所有 `DropFrame` 地址与局部引用全部合法，清理代码完全可以在 **`S0`** 上执行！

### 3.2 `DropNode` 布局与冷态清理 Thunk

仅对**静态存在跨可挂起/可中止调用点的活跃 `Drop` 局部量**的函数（全程序约 10–15%），在其栈帧上分配：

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

### 3.3 热路径代码生成与 LLVM 优化零污染证明

| 函数类别 | 占比 | 入口/出口开销 | 调用点后开销 | LLVM IR 形态 | 优化影响 |
|---|---|---|---|---|---|
| **无跨调用活跃 `Drop` 的函数**（数学、解析器、SIMD、切片视图、纯函数、叶子函数） | **~85–90%** | **0 指令** | **0 指令、0 分支** | 100% `nounwind` 直线 CFG | **0% 损耗**（等价 C `-fno-exceptions`） |
| **含跨调用活跃 `Drop` 的函数**（持有 `File`/`Socket`/`Vec`/`AsyncScopeGuard`） | **~10–15%** | 入口 2 store + 出口 1 store | **0 分支、0 `invoke`、0 `landingpad`**；仅在 `Drop` 生命周期变化且跨可中止/可挂起调用前写 1 条 `live_state` store | **完全扁平 `nounwind` CFG**，清理逻辑完全外提至 `.text.unlikely` 独立冷函数 | 非 `Drop` 局部量 100% 走 SROA/寄存器/SIMD；函数体不膨胀，内联不受阻 |

**关键健全性保证（防止 LLVM DSE/重排破坏清理）**：
1. **Alias 逃逸锚定**：函数入口把 `&drop_node`（其内含 `frame_ptr = &drop_frame`）写入 `ctx.drop_chain_head`，LLVM 别名分析天然知晓 `drop_frame` 与 `drop_node.live_state` 对可中止/可挂起调用可见，必然在调用前刷出最新值；同时**所有非 `Drop` 局部变量均未进入 `drop_frame`**，不发生逃逸，寄存器分配与向量化完全不受影响。
2. **只读却可能越界 Abort 的 Callee**：像带越界检查的只读索引函数，在 LLVM IR 中不标 `readnone`，而是标 `memory(read, inaccessiblemem: readwrite)`（或将 `ctx` 标为可观测内存域），阻止 LLVM 把 `drop_node.live_state` 的 store 下沉到该调用之后。
3. **内联与 `DropNode` 合并**：当小函数 `g` 被内联进 `f` 时，`fcu_iir` 将两者的 `DropFrame` 与 `live_state` 位域合并为**同一个 `DropNode`**，避免内联后产生多层入链/出链。
4. **Move-Exactly-Once 精确性**：利用 `fcu_verify/src/affine_cleanup.rs` 已算出的精确移动状态，当一个 `Drop` 变量按值 move 进被调函数前，清零对应 `live_state` 位；若被调函数内部中止，由被调函数自己的 `DropNode` 析构，绝不发生二次 `Drop` 或泄漏。

### 3.4 两条展开路径的统一执行协议

#### 路径 A：Safe Cancellation / Continuation Abandonment（100 万并发核心路径）

当任务 `T` 挂起在池化栈 `S` 上，因父作用域早退、`await_any` / `with_timeout` 败者淘汰或 Silver UI 打断动画/卸载组件而被取消时，调度器已经在**外层栈 `S0`** 上：

```text
cancel_suspended_task(T, ctx):
  1. 原子置位 ctx.state_flags |= UNWINDING_CANCEL
     -- 屏蔽外层重复下发的取消信号，允许清理期间执行异步挂起操作（对齐 Nessa）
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

当正在 `S` 上执行的深层函数触发 Abort（契约失败、断言、越界、默认分配器 OOM、显式 `panic`）：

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

### 3.5 与所有已知展开方案的对比矩阵

| 维度 | DWARF EH (C++/Rust) | `{T, ptr}` / Flag 轮询 (Swift / Flurry 旧实现) | Rust Stackless `async` | **Flurry OSDCU** |
|---|---|---|---|---|
| 无 `Drop` 函数热路径（~85–90%） | 0 指令（但 `invoke` 伤优化） | 每调用 1–3 指令 + 抢返回寄存器 | 0 | **0 指令、0 分支、纯 `nounwind`** |
| 有 `Drop` 函数热路径（~10–15%） | 0 指令（landingpad 阻内联） | 每调用 1–3 指令 + 多块 CFG | 状态机标签更新 | **入口 2 store + 出口 1 store + 状态更新 1 store；调用后 0 分支** |
| LLVM 优化友好度 | 差 | 中 | 中 | **近 100%（扁平 `nounwind` CFG + `.text.unlikely` 冷 thunk）** |
| 100 万并发取消延迟 | **10–50 秒**（全局锁+DWARF VM） | 150–400 ms | 50–100 ms | **~2–50 ms**（无 Drop 2ns 直释，有 Drop 跳帧直调） |
| `Drop` 内支持异步挂起清理 | 不可能 | 困难 | 不可能 | **原生支持（运行于 `S0` + `UNWINDING_CANCEL` 屏蔽）** |
| 对 `BoundedStackPool` 栈深影响 | 极大 | 必须计入整条 `Drop` 调用链栈深 | N/A | **0 额外栈深（`Drop` 跑在 `S0`，不占任务栈！）** |
| 二进制膨胀 | +15–30% | +10–20% | 状态机代码膨胀 | **+2–5%（每 `Drop` 函数仅 1 个冷 thunk，0 EH 表）** |
| CET / PAC / 全平台兼容 | 平台差异大（DWARF/SEH） | 兼容 | 兼容 | **100% 通用（不篡改 RA、纯标准 LLVM 21 IR）** |

---

## 4. `bounded_stack_bytes` 反射与 `.use(pool)` 完整接线（Silver `P0-3`）

### 4.1 补齐前端与 VM 断链

1. **`fcu_elab/src/exprs.rs`**：识别集中绑定 `.bounded_stack_bytes'builtin`（`library/builtin/bindings.fl:822`），将其直接降为 `BodyIr` 的 `ExprView::ReflectUnary { op: ReflectUnaryOp::BoundedStackBytes, operand }`（同时在 `comptime_vm/src/vm.rs` 的 `eval_named_builtin_intrinsic` 补充转发分支作为双保险）。
2. **验证路径**：用户侧调用 `meta.runtime.bounded_stack_bytes(worker_fn)`、`std.runtime.bounded_stack_bytes_for(worker_fn)`、`std.runtime.verify_bounded_stack_bytes(worker_fn, 1024)`、`std.runtime.require_bounded_stack_bytes(worker_fn, 1024)` 全部从真实 Flurry 源码端到端跑通。

### 4.2 修正 `fcu_verify` 限定边界栈上界算法

修改 `compiler/fcu_verify/src/memory_effects.rs:3175` 与 `flow_behavior.rs:991-1023`：

1. **核心边界截断语义（修复最关键 Bug）**：
   - 遇到未在本函数内处理的 `EffectAbi::Capturing` 或 `EffectAbi::Async` perform 时，**绝不置 `StackBoundKind::Unbounded`！**
   - 该 perform 是**限定边界截断点**：外层 handler 运行在 `S0` 上，**仅计入本调用点在 `S` 上的最小保存开销**（`CTX_SWITCH_SAVE_BYTES = 64` + 实参/返回值槽对齐字节数 + 调用帧返回地址/对齐 32B）。
   - 真正导致 `Unbounded` 的条件收敛为：
     - `in_cyclic_scc`（单栈直接或互递归环）；
     - `mem.has_dynamic_call`（无静态上界声明的动态接口/函数指针调用）；
     - 被调普通函数本身为 `Unbounded`；
     - 显式调用未知外部 C ABI 函数（无栈界标注）。
2. **与 OSDCU 协同的精准公式**：
   - 因 OSDCU 将所有 `Drop` 清理转移至 `S0` 执行，**`Drop` 调用链栈深不计入协程栈 `S` 的 `bounded_stack_bytes`**！一个持有复杂 RAII 句柄的轻量协程仍可稳定落入 `512B` / `1024B` 槽位。
   - 帧大小估算公式（在 LLVM post-isel `.stack_sizes` 精确复核落地前采用保守安全上界）：
     $$\text{frame\_bytes}(f) = \text{align}_{16}\!\left(\text{locals\_bytes}(f) + \text{drop\_node\_bytes}(f) + \text{spill\_margin}(f) + 64\right)$$
     $$\text{bounded\_stack\_bytes}(f) = \text{frame\_bytes}(f) + \max_{g \in \text{direct\_callees}(f)} \text{bounded\_stack\_bytes}(g)$$
   - 长期（M3+）接入 LLVM `-fstack-size-section` 读取后端实际机器帧大小，在链接/物化前做二次硬校验（发现机器溢出超过声明 `slot_bytes` 时直接编译报错）。

### 4.3 Zero-TLS `.use(pool)` 与 `BoundedStackPool` 接线

`5f711a9a` 已在前端接通 `(expr).use(pool)` 语法与 `FlurryStackPoolVtable` 桥接，但在 Zero-TLS 演进后升级为：
- 消除 `flurry_cont_swap_pool` 对 TLS `flurry_default_task` 的修改；
- `(expr).use(pool)` 在构造子作用域 `TaskContext` 时直接将 `ctx.stack_pool = &pool_vtable` 传入，离开作用域自动恢复外层 `ctx`（异常/早退/正常退出 100% 对称安全）；
- `^attrs.effects.stack_strategy(.bounded_pool)` 在编译期自动结合 `bounded_stack_bytes` 校验目标 `BoundedStackPool<slot_bytes>` 容量充足，并将 `req_bytes = certified_bound` 传入 `flurry_cap_run_with_handlers`，彻底消除 256 KiB + 逐栈 `mprotect` 的 65530 VMA 上限。

---

## 5. 实施阶段与验收门禁

| 阶段 | 核心交付 | 验收门禁与实测状态 |
|---|---|---|
| **Phase A（Zero-TLS 底座）** | 消除 `llvm_emit.rs` 全部 `_FL_eff_*`/`__flurry_direct_abort_flag` TLS 与 `fcu_continuations.rs` 全部 6 个 TLS；隐式 `%flurry.ctx` 参数传递与 `Once` 化 `LLVMParseCommandLineOptions` | **已通过**（`0d2e6c8b`）：`fcu_continuations_e2e`（含 `-O0`/`-O3` ELF 0-TLS 门禁）与 718 例 `advtest` 0 回归，Flurry/cont_rt TLS 符号数 `== 0` |
| **Phase B（OSDCU 落地）** | `fcu_verify` 计算 `HAS_DROP_ACROSS_UNWIND` 与精确 Move-Exactly-Once 活跃位；`fcu_iir` 移除 `call flurry_cont_is_aborting()`，全函数 `nounwind`，仅为跨可中止调用含活跃 `Drop` 的函数生成 32B `DropNode` + `.text.unlikely` `coldcc` 冷 thunk；实现 `S0` 跨栈跳帧取消与 Abort 展开 + `CBarrierNode` trap + 双重 Abort trap | **已通过**（`d42b5942`）：Drop-free 函数 IR 断言 `nounwind` 且 0 展开分支；Safe Cancel 与嵌套 `S2 -> S1` 100% 在 `S0` 执行 LIFO `Drop`；`CBarrierNode` 与双重 Abort 触发确定性 trap |
| **Phase C（`bounded_stack_bytes` + `BoundedStackPool`）** | 打通前端/VM `bounded_stack_bytes` 反射、修复 `fcu_verify` 对 `Capturing`/`Async` perform 的边界截断语义（且 OSDCU `Drop` 链不计入协程栈深）、将 `.use(pool)` 改为 Zero-TLS `ctx.stack_pool` 传递并将 `{ acquire, release, ctx }` 值拷贝入 `%flurry.cont` 防逃逸悬空 | **已通过**（`37734efb`）：源码级 `require_bounded_stack_bytes` 正反例与递归拒绝通过；实跑 **1,000,000 并发 `BoundedStackPool<1024usize>` 协程**（50 万恢复校验 + 50 万 OSDCU 取消、0 槽泄漏、0 ELF TLS、`/proc/self/maps` VMA `< 128`） |

> **后续演进（M3+）**：接入 LLVM `-fstack-size-section` 读取 post-isel 机器帧实际字节数，在链接/物化前对声明 `slot_bytes` 做机器级二次硬校验。
