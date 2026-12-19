# Issue 0050: 多跳指针间接访问（`>= 2` 跳解引用）与 `Connect` 传播截断在安全区内绕过 `E7302`/`E7306`，导致 Use-After-Drop 与跨函数栈 Use-After-Return

- **严重度**: Critical（安全区内任意 Use-After-Drop / 跨函数栈 Use-After-Return）
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open（在 Wave 2 基线 `dev@3f3dca1e` 上稳定复现；该基线已合入 Issue `0022` 修复）
- **影响子系统**: `compiler/fcu_verify/src/memory_effects.rs`（`ExprView::ReadPtr` 依赖追踪、`eval_call` 中 `FootprintKind::Connect` 重定位）
- **关联议题**: [0022-call-site-connect-effect-bypass-uad.md](0022-call-site-connect-effect-bypass-uad.md)（1 跳 / 2 跳已封堵，本问题为多跳间接层面的系统性绕过）

## 1. 问题概述

Wave 2 已修复 Issue `0022`（单层间接写回 `out.* = p` 及 `OptionalOps.inspect` / `ErrorResultOps.inspect` 等 1–2 跳场景），`p1.* = local.ref`（`p1: **Boxed`）和 `stash(slot.ref, local.ref)` 现已正确拒绝 `E7302` / `E7301`。

然而，对 Wave 2 二进制（`dev@3f3dca1e`）的对抗验证发现，`memory_effects.rs` 中的指针依赖传播在 **`ReadPtr` 与 `Connect` 重定位两处均只追踪了 1 跳（浅层）依赖，未展开指向槽位（`state.local_deps`）的传递闭包**。因此，只要存在 2 级以上指针间接（如 `***T` 或 `struct Holder { pp: **T }`），**完全无需 `unsafe`**：

1. **直接 3 跳写回（零辅助函数、零 `Connect`）绕过 `E7302` → 局域 Use-After-Drop**：`p2.*.* = local.ref` 或 `hp.pp.*.* = local.ref` 将已析构 `local` 的地址写入外层 `slot`，退出内层 `do` 块后 `slot.v.*` 静默读取已析构对象（`O0=99, O2=99`）。
2. **直接 3 跳逃逸参数 / 3 跳 `Connect` 辅助函数绕过 `E7306` → 跨函数栈 Use-After-Return**：`fn leak_direct(slot: **Boxed)` 内经 `p2.*.* = local.ref` 或 `stash_deep(p1.ref, local.ref)` 将当前函数栈帧上的 `local.ref` 写入调用方 `slot`，函数返回并销毁栈帧后调用方继续解引用 `slot.v.*`（`O0=99, O2=99`）。
3. **直接 3 跳读取已销毁槽位绕过 `E7302` → 双重 Use-After-Drop / 栈 UAF**：`p1` 指向内层块变量 `inner_slot`（其持有 `local.ref`），`p2` 指向 `p1`；内层块结束后 `inner_slot` 与 `local` 均已失效，但 `let loaded = p2.*.*; loaded.v.*` 仍通过安全检查并读取已析构内存（`O0=99, O2=99`）。

## 2. 权威规范依据

- [`docs/resource-management/reachability.md`](../docs/resource-management/reachability.md#L5-L7):
  > “一个视图能否使用，取决于它实际指向的资源。复制视图、把它放进容器或传给另一个函数，都不会改变这个来源。”
- [`docs/resource-management/reachability.md`](../docs/resource-management/reachability.md#L66-L70):
  > “结果、写入外部对象的值和捕获环境，都必须在作用域退出清理（含逆序 `Drop`）之后仍满足依赖。把局部地址装进堆容器不会延长局部对象的生命；擦除类型也不会删除这项要求。”
- [`docs/resource-management/memory-effects.md`](../docs/resource-management/memory-effects.md):
  > 内存连接效应 `connect(src, dst)` 与间接写入必须在可达性依赖图上完整维持从写入值到所有可能被修改的目标槽位（含多层间接可达的局部槽位与外部参数/全局存储）的依赖传播与逃逸检查。

## 3. 最小复现用例与正反对照组

基线二进制：`/home/fin/luna/tmp/formals/deep-audit/luna-wave2`（`dev@3f3dca1e`），sysroot：`/home/fin/luna/tmp/formals/deep-audit/library-wave1`。

### 3.1 复现 A：纯局部 3 跳写入（零辅助函数，绕过 `E7302`）

```flurry
-- d01_direct_3hop_write_no_helper.fl
struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99; } }

fn main() -> i32 {
    var dummy = Boxed { v: 1 };
    var slot: *Boxed = dummy.ref;
    var p1: **Boxed = slot.ref;
    var p2: ***Boxed = p1.ref;
    do {
        let local = Boxed { v: 42 };
        p2.*.* = local.ref;
    };
    slot.v.*
}
```

- **预期**: 静态拒绝 `E7302`（`local` 离开 `do` 块时已被 `Drop`，`slot` 中持有悬垂指针）。
- **实际**: `luna check` 通过；`O0` 与 `O2` 运行退出码均为 **`99`**（读取已执行 `Drop` 的 `local.v`）。

### 3.2 复现 B：跨函数 3 跳栈逃逸（直接写入 & `Connect` 辅助函数，绕过 `E7306`）

```flurry
-- d26_direct_2hop_local_escape_via_fn_param.fl (无辅助函数)
struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99; } }

fn leak_direct(slot: **Boxed) {
    var p1: **Boxed = slot;
    var p2: ***Boxed = p1.ref;
    let local = Boxed { v: 42 };
    p2.*.* = local.ref;
}

fn main() -> i32 {
    var dummy = Boxed { v: 1 };
    var slot: *Boxed = dummy.ref;
    leak_direct(slot.ref);
    slot.v.*
}
```

```flurry
-- d07_fn_return_3hop_escape_param.fl (经 Connect 辅助函数)
struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99; } }

fn stash_deep(out: ***Boxed, p: *Boxed) { out.*.* = p; }

fn leak_into(slot: **Boxed) {
    var p1: **Boxed = slot;
    let local = Boxed { v: 42 };
    stash_deep(p1.ref, local.ref);
}

fn main() -> i32 {
    var dummy = Boxed { v: 1 };
    var slot: *Boxed = dummy.ref;
    leak_into(slot.ref);
    slot.v.*
}
```

- **预期**: 静态拒绝 `E7306`（局部栈变量 `local` 的地址通过参数 `slot` 逃逸出函数作用域）。
- **实际**: 两者均 `luna check` 通过；`O0` 与 `O2` 均返回 **`99`**（跨栈帧 Use-After-Return）。

### 3.3 复现 C：纯局部 3 跳读取已销毁槽位（绕过 `E7302`）

```flurry
-- d03_direct_3hop_read_dead_slot.fl
struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99; } }

fn main() -> i32 {
    var dummy = Boxed { v: 1 };
    var dslot: *Boxed = dummy.ref;
    var p1: **Boxed = dslot.ref;
    var p2: ***Boxed = p1.ref;
    do {
        let local = Boxed { v: 42 };
        var inner_slot: *Boxed = local.ref;
        p1 = inner_slot.ref;
    };
    let loaded: *Boxed = p2.*.*;
    loaded.v.*
}
```

- **预期**: 静态拒绝 `E7302`（`p2.*` 读出的指针指向已结束作用域的 `inner_slot`，其内容又指向已 `Drop` 的 `local`）。
- **实际**: `luna check` 通过；`O0` 与 `O2` 均返回 **`99`**。

### 3.4 完整正反对照组汇总

| 用例 | 模式 | 预期 | 实际 (`luna-wave2`) | O0 / O2 |
|---|---|---|---|---|
| `d02_direct_2hop_write_no_helper` | 直接 2 跳 `p1.* = local.ref` | 拒绝 `E7302` | **正确拒绝 `E7302`** | — |
| `d04_struct_pp_2hop_write` | 直接 2 跳 `h.pp.* = local.ref` | 拒绝 `E7302` | **正确拒绝 `E7302`** | — |
| `d05_pub_fn_3hop_connect` | `pub fn stash_deep(out: ***Boxed, p: *Boxed)` | 拒绝 `E7301` | **正确拒绝 `E7301`** | — |
| `d01_direct_3hop_write_no_helper` | 直接 3 跳 `p2.*.* = local.ref` | 拒绝 `E7302` | **误放行 (`CHECK OK`)** | **`99` / `99`** |
| `d06c_direct_struct_pp_write` | 结构体间接 `hp.pp.*.* = local.ref` | 拒绝 `E7302` | **误放行 (`CHECK OK`)** | **`99` / `99`** |
| `w2b_22a_3hop_connect_escape` | 私有辅助 3 跳 `stash_deep(p1.ref, local.ref)` | 拒绝 `E7302` | **误放行 (`CHECK OK`)** | **`99` / `99`** |
| `d06b_helper_struct_pp_connect` | 结构体辅助 `stash_h(h.ref, local.ref)` | 拒绝 `E7302` | **误放行 (`CHECK OK`)** | **`99` / `99`** |
| `d26_direct_2hop_local_escape_via_fn_param` | 跨函数直接 3 跳写 `slot` 参数 | 拒绝 `E7306` | **误放行 (`CHECK OK`)** | **`99` / `99`** |
| `d07_fn_return_3hop_escape_param` | 跨函数 3 跳 `Connect` 写 `slot` 参数 | 拒绝 `E7306` | **误放行 (`CHECK OK`)** | **`99` / `99`** |
| `d03_direct_3hop_read_dead_slot` | 直接 3 跳读取已死 `inner_slot` & `local` | 拒绝 `E7302` | **误放行 (`CHECK OK`)** | **`99` / `99`** |

## 4. 精准根因定位

问题集中在 [`compiler/fcu_verify/src/memory_effects.rs`](../compiler/fcu_verify/src/memory_effects.rs) 的两处浅层依赖处理：

1. **`ExprView::ReadPtr` 未展开被读槽位的 `local_deps`（第 2875–2888 行）**：
   ```rust
   let res_ty = self.body.ty(expr).core;
   if type_is_pointer(self.pt.fcu, res_ty) || res_ty == TermId::STR {
       for dep in &mut ptr_deps {
           dep.indirect_deref = true;
       }
       ptr_deps
   } else {
       DepSet::new()
   }
   ```
   当 `p2: ***Boxed = p1.ref` 且 `p1: **Boxed = slot.ref` 时：
   - `eval_expr(p2)` 返回 `{ Local(p1) }`；
   - `ReadPtr(p2)`（即 `p2.*`）仅检查 `Local(p1)` 存活后，直接将 **`{ Local(p1) }`** 作为 `p2.*` 的依赖返回，**完全没有将 `state.local_deps[p1]`（即 `{ Local(slot) }`、`{ Param(0) }` 或 `{ Local(inner_slot) }`）展开并入返回值**！
   - 后果 1（写路径）：外层 `WritePtr { pointer: ReadPtr(p2), value: local.ref }`（第 2890–2920 行）只看到 `ptr_deps = { Local(p1) }`：
     - 若 `p1` 持有 `slot.ref`（`d01`），仅向 `state.local_deps[p1]` 写入 `Local(local)`，而 `state.local_deps[slot]` 保持只有 `{ Local(dummy) }`，逃过 `E7302`；
     - 若 `p1` 持有参数 `slot: **Boxed`（`d26`），`Local(p1)` 的 `target_is_external` 为 `false`，未发现实际被写目标是 `Param(0)`，逃过 `E7306`；
   - 后果 2（读路径）：外层 `ReadPtr(ReadPtr(p2))`（即 `p2.*.*`，`d03`）只校验 `{ Local(p1) }`（仍存活），从未校验 `state.local_deps[p1]` 中的 `Local(inner_slot)` 与 `state.local_deps[inner_slot]` 中的 `Local(local)`（均已死亡），逃过 `E7302`！

2. **`eval_call` 中 `FootprintKind::Connect` 重定位未做传递闭包展开（第 4801–4830 行）**：
   ```rust
   match dnode_origin {
       ResourceOrigin::Local(dst_loc) => {
           if let Some(slot_deps) = state.local_deps.get_mut(dst_loc.index()) {
               union_deps(slot_deps, src_deps);
           }
       }
   ```
   当 `stash_deep(p1.ref, local.ref)` 或 `stash_h(h.ref, local.ref)` 带有 `Connect(Param(1) -> Param(0))` 契约时：
   - 实参 0（`p1.ref` 或 `h.ref`）的 `dst_deps` 为 `{ Local(p1) }` / `{ Local(h) }`；
   - `eval_call` 仅向 `state.local_deps[p1]` / `state.local_deps[h]` 注入 `src_deps`，**没有沿着 `state.local_deps[dst_loc]`（以及更深层）做不动点 / 工作列表遍历**：
     - 既未把 `src_deps` 传播到间接可达的 `Local(slot)`（导致 `w2b_22a`、`d06b` 绕过 `E7302`）；
     - 也未把 `src_deps` 与间接可达的 `Param`/`GlobalStatic`/`RootRegion` 做逃逸检查或传递 `Connect` 摘要记录（导致 `d07` 绕过 `E7306`）。

## 5. 修复方向与关闭/验收条件

### 修复方向（通用机制，非特判跳数）

1. **`ReadPtr` 返回指针/视图/含指针聚合时的依赖展开**：
   - 当 `ReadPtr(pointer)` 读取出的值本身是指针、视图或可能包含指针的复合类型（如 `Holder`、元组、可选等），应对 `ptr_deps` 中每个 `Local(loc)` 将 `state.local_deps[loc]` 的元素（标记 `indirect_deref = true`）并入结果（若存在 `Param` / `GlobalStatic` / `RootRegion` 则继续保留外部依赖），而不能只返回 `Local(loc)` 自身。
   - 同时需确保读取多级指针后解引用会检查底层所有可达目标节点的有效性（防止 `d03` 漏检已死 `inner_slot`）。
2. **`WritePtr` 与 `eval_call` `Connect` 重定位的传递闭包含盖**：
   - 编写公共工作列表辅助函数（带 `visited` 防环，处理自引用指针如链表节点），沿 `state.local_deps` 从目标 `dst_deps` 出发收集所有经多层间接可能被写入的 `Local` 与外部目标（`Param` / `GlobalStatic` / `RootRegion`），对所有可达 `Local` 弱更新并入 `src_deps`，对所有可达外部目标执行 `E7306` 逃逸拦截与传递 `Connect` 摘要记录。
   - 注意避免对无害的浅层只读或独立重绑产生误报（确保正常 2–3 跳有效读写、`var` 重绑到存活对象等正例继续通过）。

### 验收条件

1. `d01`、`d03`、`d06b`、`d06c`、`w2b_22a` 均在 `luna check` 阶段被静态拒绝（`E7302`）。
2. `d07`、`d26` 均在 `luna check` 阶段被静态拒绝（`E7306`）。
3. 推广至 4 跳（`****Boxed`）及嵌套结构体（`Outer { h: *Holder }`）同样被静态拒绝，且存在自引用指针环路时分析保证终止不死循环。
4. 合法的多跳读写正例（如 `p2.*.* = outer_alive.ref`、内层 `local` 仅在存活期内通过 `p2.*.*` 读写）在 `check`、`O0`、`O2` 均正常通过并返回正确值。
