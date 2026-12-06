# 将纯度与内存信息传递给 LLVM 优化的设计方案（2026-11-21）

> 调研与方案设计：hydrogen（仅分析与设计；基于当前环境 **LLVM 23.1.4**、`compiler/luna/src/host/llvm.rs`、`compiler/iir/src/lib.rs`、`compiler/program_verification/src/purity.rs` 与 `docs/resource-management/runtime-purity.md`）

## 1. 现状与动机

- **当前空白**：[`compiler/luna/src/host/llvm.rs`](../compiler/luna/src/host/llvm.rs) 对 `@flurry_*` 机器函数与调用点**未发射任何** LLVM 副作用／终止／别名属性（`memory(...)`、`willreturn`、`nounwind`、`speculatable`、`readonly`、`captures(none)`、`noalias`）。
- **为什么仅靠 LLVM 自动推导不够**：
  1. 当前之所以在小型示例 `-O3` 下很快，是因为全程序发射为单模块 `define internal`，LLVM 的 `PostOrderFunctionAttrs` + `Inliner` 可以跨内联边界自行推导。
  2. 一旦遇到**未内联大函数、递归、间接调用（`Closure` / `FunctionPointer` / `Direct` 效应 `(entry, env)`）、或未来多 CGU / `^attrs.abi(.c)` 边界**，LLVM 无法穿透间接调用或复杂控制流证明纯度、终止性与无别名，导致 **LICM（循环不变代码外提）、CSE（公共子表达式消除）、DSE/DCE（死调用消除）与去冗余 load** 全部保守放弃。

---

## 2. 不可逾越的 Soundness 红线（错一条即引入 UB）

将 Flurry 的 `P0`–`P5` 映射为 LLVM 23 IR 属性时，必须严格遵守以下四条边界：

1. **红线 1：`P4`（`pure fn`）绝对不能发射 `willreturn`**
   - 依据 `docs/resource-management/runtime-purity.md:38`：**`P4` 不保证终止**（允许无限循环与一般递归）。
   - LLVM 的 `willreturn` 承诺函数对任意调用必然有限返回；若给可能不终止的 `P4` 函数加上 `willreturn` + `memory(none)`，LLVM 的 `DeadArgElim` / `InstCombine` / `SimplifyCFG` 可以把无副作用的死循环或无用调用**直接删除**，改变可观察语义（甚至产生 UB）。
   - **只有 `P5`（总值纯）或已证有限终止的 `P3`/`P4` 才能发射 `willreturn`**。
2. **红线 2：存在残余 `@llvm.trap()` 或 `@flurry_failed` 写入时，禁止 `speculatable` 与 `memory(none)`**
   - 如果函数内仍保留未消除的 `assumes` / 越界检查，失败时会写 `thread_local` 全局变量 `@flurry_failed` 并返回或触发 `@llvm.trap()`。
   - **禁止标 `speculatable`**：LLVM 会把 `speculatable` 函数提升（hoist）到条件分支之外提前执行，导致原本不该执行的路径触发 trap！
   - **禁止标 `memory(none)`**：写 `@flurry_failed` 是内存写效应；只有经 `optimization::elide_proven_checks` 证明函数体无任何残余 trap/failure 写入后，才允许标 `memory(none)` 与 `speculatable`。
3. **红线 3：`nofree` 与 `nosync` 必须独立核验**
   - 仅限制状态足迹（如 `P1`）的函数如果调用了 `free` / `reallocate`，**禁止标 `nofree`**；
   - 未来接入原子操作或 `std.sync` 的函数**禁止标 `nosync`**。
4. **红线 4：带前置条件的纯度只能在守卫已满足的上下文生效**
   - 若 `P5` 依赖入口 `requires` 才无 trap / 终止，不能把它当成任意非法输入下都 `speculatable` 的全局函数属性（或仅在 `requires` 已消去/已校验后才附着）。

---

## 3. Flurry 行为摘要 → LLVM 23.1.4 IR 属性精确映射

建议在 `program_verification` 中汇总一个最小、正交的认证结构 `BehaviorAttributes`（所有布尔默认保守为 `false`）：

```rust
pub struct BehaviorAttributes {
    pub memory: MemoryEffect,         // None | ArgMemRead | ArgMemReadWrite | ReadOnly | Unknown
    pub terminates: bool,             // P5 或已证有限终止 (P3/P4+termination) -> willreturn
    pub no_trap_or_unwind: bool,      // 无 @llvm.trap()、无 @flurry_failed/@flurry_effect_control 写入 -> nounwind (+ 可配合 speculatable)
    pub no_free: bool,                // 不释放堆块 -> nofree
    pub no_sync: bool,                // 无原子/跨线程同步 -> nosync
    pub pointer_params: Vec<PtrAttr>, // 每个 ptr 参数的 readonly / noalias / captures_none / nonnull
}
```

### 3.1 函数级属性映射表

| Flurry 语义情形 | 必须满足的额外证明 | 发射的 LLVM 23 属性组 | 解锁的 LLVM 优化 |
| --- | --- | --- | --- |
| **P5（总值纯）** | `no_trap_or_unwind && terminates && no_free && no_sync && memory == None` | `nounwind willreturn nosync nofree memory(none) speculatable` | **LICM 跨循环外提**、跨分支投机执行、CSE、无用调用 DCE |
| **P4（值纯，未证终止）** | `no_trap_or_unwind && no_free && no_sync && memory == None` | `nounwind nosync nofree memory(none)`（**无 `willreturn`/`speculatable`**） | 多次相同调用 CSE / GVN（保留至少一次或按支配合并，不误删死循环） |
| **P4（含未消去守卫但无其他内存写）** | 仅可能写 `@flurry_failed` / trap | `nosync nofree`（**不加 `memory(none)`、`speculatable`、`nounwind`**） | 保留失败顺序与资源清理精确性 |
| **P2 / P3（仅读入参 `*T` / `env_parameters`）** | `no_trap_or_unwind && no_free && no_sync` | `nounwind nosync nofree memory(argmem: read)`（若 `terminates` 加 `willreturn`） | 不与无关内存别名时可跨调用缓存值、消除冗余 load |
| **P1（有界读写入参 `*T` / `env`）** | 无全局状态/I/O | `nounwind nosync memory(argmem: readwrite)`（若 `no_free` 加 `nofree`） | LLVM 精确知道不会污染全局/栈外无关对象 |
| **P0（I/O、未知调用、`static` 全局读写）** | — | 保守不加 `memory(...)`（无异常展开时仅可加 `nounwind`） | 保持与 `platform.ll` 一致的保守语义 |

### 3.2 指针参数级属性（针对 `*T` 与 `env_parameters`）

结合 `program_verification/src/moves.rs` 与 `memory.rs` 的借用/不可逃逸证明，可在 LLVM 函数签名形参上附加：
- **只读借用 `*T`（如 `quote .allocator` 只读引用、`*self` 只读方法）**：`readonly captures(none) nonnull noundef`（注：LLVM 20+ 已用 `captures(none)` 取代旧 `nocapture`，当前环境为 LLVM 23.1.4，直接支持 `captures(none)`）。
- **独占可变借用 `*T`（确认无别名）**：`noalias captures(none) nonnull`。
- **意义**：对 `Vec` / `String` / `ArenaAllocator` 等大量依赖 `quote .allocator`（以 `ptr %env0` 传递）的函数，标注 `captures(none)` 与 `readonly` 能直接防止 LLVM 因看见一个 `ptr` 参数就假设全局或栈上局部对象被逃逸修改。

### 3.3 Callsite 级属性（针对间接调用、闭包与 `Direct` 效应，收益最高）

在 `host/llvm.rs` 发射 `call` 指令时：
- 当 `Closure`、`FunctionPointer` 或 `Direct` 效应 `(ptr %effect_entry, ptr %effect_env)` 的签名或前端已知其回调集合满足 P4/P5/P2 时，直接在 LLVM **`call` 指令末尾挂接 `#<attr_group>`**（例如 `call i64 %fn_ptr(ptr %env, i64 %x) #4`）。
- 这能直接穿透间接调用屏障，让 LLVM 优化器对“传入纯闭包的高阶函数循环”执行 LICM 与 DCE。

---

## 4. 分阶段落地路线（零破坏、可渐进验证）

1. **阶段 A（载体与保守默认，低风险）**：
   - 在 `compiler/iir/src/lib.rs` 的 `FunctionInstance`（及调用点摘要）新增可选 `behavior: Option<BehaviorAttributes>`，默认 `None`（等价全保守 P0）。
2. **阶段 B（验证层导出，复用已有结果）**：
   - 在 `program_verification` 完成 `elide_proven_checks` 与 `purity` / `memory` 检查后，只对**已明确证明**的实例填充 `BehaviorAttributes`；任何预算耗尽（`BudgetExhausted`）、未消去 trap 或未知调用一律退回保守。
3. **阶段 C（LLVM 23 发射与回归门禁）**：
   - 在 `compiler/luna/src/host/llvm.rs` 统一生成去重的 `attributes #N = { ... }` 组，分别挂接到 `define internal` 与 `call` 指令。
   - 编写 LLVM `opt -O3` 定向单测：
     - 正例：验证 `P5` 循环内调用被 LICM 提到循环外、`P4` 重复调用被 CSE 合并、只读 `captures(none)` 指针不阻止局部标量寄存器化；
     - 负例（关键）：验证带死循环的 `P4`（无 `willreturn`）不被 `-O3` 删掉、带潜在 trap 的 `P4`（无 `speculatable`）不被提前 hoist 到不可达分支之前。
