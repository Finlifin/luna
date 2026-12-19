# Issue 0057: `provider.rs` 将 `Primitive::Continuation` 误判为 `Copy`，导致 `?builtin.Continuation` 可在安全区被复制且逃逸 `Continuation` 析构胶水永远不触发（泄漏挂起帧 `Drop`）

- **严重度**: Critical（安全区内 `?builtin.Continuation` 违反仿射单次消费被复制；`default_needs_drop_rec` 对 `Continuation` 成死代码，所有逃逸/保存的 `Continuation` 离开作用域时均不调用 `flurry_cont_abort`，静默泄漏挂起栈与挂起帧 `Drop`）
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open（在 Wave 3 基线 `dev@a33f4340` 上稳定复现；该基线已合入 Issue `0043` 全栈修复）
- **影响子系统**: `compiler/fcu_verify/src/provider.rs`（`default_is_copy_rec` 第 729 行、`default_needs_drop_rec` 第 945–949 行）、`compiler/fcu_verify/src/affine_cleanup.rs`（`is_copy_with_proven_rigids` 第 4892 行）
- **关联议题**: [0043-continuation-tail-resume-drop-leak-and-escape-soundness.md](0043-continuation-tail-resume-drop-leak-and-escape-soundness.md)

## 1. 问题概述

Wave 3 已修复 Issue `0043` 的尾 `resume` 分支清理（`w3b_43_tail_resume_arm_drop` O0/O2=`12`）与逃逸 `Continuation` 的局部指针可达性拦截（`E7302` / `E7306`），并在 `fcu_driver.rs` 实现了 `cont_drop_abort` Drop glue、在 `provider.rs:949` 加入了 `Primitive::Continuation => true`。

然而，对 Wave 3 二进制（`dev@a33f4340`）进行端到端运行期对抗复核时发现，**`provider.rs:729` 的 `default_is_copy_rec` 将所有 `TermData::Primitive(_)`（包含 `Primitive::Continuation`！）一概判为 `Copy = true`**，直接导致两项 Critical 故障：

1. **故障 A：所有逃逸或转交保存的 `builtin.Continuation` 离开作用域时，依然完全不调用 `cont_drop_abort` / `flurry_cont_abort`，挂起帧的 `Drop` 全部静默泄漏！**
   - 无论是 `var saved: ?builtin.Continuation = null; saved = k;`（`w3b_43_escaped_cont_abandoned_runs_drop`）、结构体包装 `struct HoldK { k: ?builtin.Continuation }`（`w3b_43_escaped_cont_in_struct_drop`）、从 handler 返回的 `let escaped: ?builtin.Continuation = ...`（`w3c_43_returned_cont_from_handler_drop`），还是在 handler 分支内绑定的直接局部 `let kept: builtin.Continuation = k;`（`w3c_43_direct_cont_var_drop`），**O0 与 O2 均返回 `2` 而非预期的 `42`**——挂起帧上的 `Tracer.drop`（`+40`）从未执行，LLVM IR 中也完全没有任何 `DropGlue` / `cont_drop_abort` 调用！
2. **故障 B：安全区内 `?builtin.Continuation` 被误判为 `Copy`，可以无 `unsafe` 随意复制同一恢复权句柄！**
   - `let opt: ?builtin.Continuation = k; k1 = opt; k2 = opt;`（`w3f_43_opt_cont_copy_duplicate_bypass`）直接通过 `luna check`（`O0/O2=42`），违反“continuation 不可 `Copy`，每个恢复权至多消费一次”的核心契约，一旦后续对 `k1` 与 `k2` 分别恢复或触发两次 `flurry_cont_abort` 将造成双重释放 / 双重恢复 UB！

## 2. 权威规范依据

- [`docs/algebraic-effect-and-delimited-continuation/multi-prompt-delimited-continuation.md`](../docs/algebraic-effect-and-delimited-continuation/multi-prompt-delimited-continuation.md#L53-L59):
  > “continuation 不可 `Copy`，也不提供 `Clone`……尚未恢复或转交的恢复权在离开清理范围时执行放弃协议。已经移入队列的恢复权由队列持有，原分支不得再恢复或放弃它。放弃以隐藏中止通道重新进入被挂起计算，执行尚存资源的退出清理，到限定边界停止……不得只归还栈内存而跳过资源责任。”

## 3. 最小复现用例与 LLVM IR 证据

基线二进制：`/home/fin/luna/tmp/formals/deep-audit/luna-wave3`（`dev@a33f4340`），sysroot：`/home/fin/luna/tmp/formals/deep-audit/library-wave3`。

### 3.1 复现 A：逃逸 `?builtin.Continuation` 与直接 `kept: builtin.Continuation` 离开作用域不触发 `Drop`

```flurry
-- w3b_43_escaped_cont_abandoned_runs_drop.fl
struct Tracer { p: *i32, id: i32 }
impl Drop for Tracer { fn drop(*self) { self.p.*.* = self.p.*.* + self.id.*; } }

effect suspend(catch k: builtin.Continuation) -> i32;

fn worker(p: *i32) -> #[suspend] i32 {
    let t = Tracer { p: p, id: 40 };
    let v = suspend()#;
    v + 100
}

fn main() -> i32 {
    var sum = 0;
    do {
        var saved: ?builtin.Continuation = null;
        let r = worker(sum.ref)# {
            suspend(k) => {
                saved = k;
                2
            },
        };
        sum = sum + r;
    };
    -- `saved` 离开 `do` 作用域时必须经 DropGlue 调 `flurry_cont_abort` 触发 `t.drop` (+40) => 期望 42！
    sum
}
```

**实际 O0 LLVM IR（`main` 的 `cap_ok_0` 块）**：

```llvm
cap_ok_0:
  %cap_res = load i32, ptr %cap_out_b, align 4
  store i32 %cap_res, ptr %local_3, align 4
  %load_0 = load i32, ptr %local_0, align 4
  %load_3 = load i32, ptr %local_3, align 4
  %ibin = add i32 %load_0, %load_3
  store i32 %ibin, ptr %local_0, align 4
  %load_04 = load i32, ptr %local_0, align 4
  call void @flurry_ctx_destroy(ptr %root_exec_ctx)
  ret i32 %load_04
```

- Handler 内因为 `k` 被移入 `saved`，正确地将 `%unconsumed_k` 清零为 `null`；
- 但 `main` 退出 `do` 块时**根本没有为 `%local_1`（`saved: ?builtin.Continuation`）生成任何 `DropGlue` 调用**！

### 3.2 复现 B：安全区复制 `?builtin.Continuation`

```flurry
-- w3f_43_opt_cont_copy_duplicate_bypass.fl
effect suspend(catch k: builtin.Continuation) -> i32;
fn worker() -> #[suspend] i32 { suspend()# }
fn main() -> i32 {
    var k1: ?builtin.Continuation = null;
    var k2: ?builtin.Continuation = null;
    let _ = worker()# {
        suspend(k) => {
            let opt: ?builtin.Continuation = k;
            k1 = opt;
            k2 = opt;
            0
        },
    };
    42
}
```

### 3.3 正反对照组汇总

| 用例 | 场景 | 预期 | 实际 (`luna-wave3`) |
|---|---|---|---|
| `w3b_43_tail_resume_arm_drop` | 尾 `resume` 前清理 handler 分支局部 `Drop` | 通过，`O0/O2 = 12` | **通过，`O0/O2 = 12`**（已修复） |
| `w3b_43_escaped_cont_local_ptr_e7302` / `e7306` | 携带局部指针的 `Continuation` 逃逸 | 拒绝 `E7302` / `E7306` | **正确拒绝 `E7302` / `E7306`**（已修复） |
| `w3e_43_cont_copy_duplicate_bypass` | 直接复制裸 `k: builtin.Continuation` | 拒绝 `E7402` | **正确拒绝 `E7402`**（被 `affine_cleanup.rs:4884` 特判挡住） |
| `w3b_43_escaped_cont_abandoned_runs_drop` | 逃逸 `saved: ?builtin.Continuation` 离域放弃 | 运行 `t.drop`，`O0/O2 = 42` | **漏 Drop：`O0/O2 = 2`** |
| `w3b_43_escaped_cont_in_struct_drop` | `struct HoldK { k: ?builtin.Continuation }` 离域放弃 | 运行 `t.drop`，`O0/O2 = 42` | **漏 Drop：`O0/O2 = 2`** |
| `w3c_43_direct_cont_var_drop` | handler 内 `let kept: builtin.Continuation = k;` 离域放弃 | 运行 `t.drop`，`O0/O2 = 42` | **漏 Drop：`O0/O2 = 2`** |
| `w3c_43_returned_cont_from_handler_drop` | handler 返回 `escaped: ?builtin.Continuation` 离域放弃 | 运行 `t.drop`，`O0/O2 = 42` | **漏 Drop：`O0/O2 = 2`** |
| `w3f_43_opt_cont_copy_duplicate_bypass` | `let opt: ?builtin.Continuation = k; k1 = opt; k2 = opt;` | 拒绝 `E7402` | **误放行 (`CHECK OK`, `O0/O2 = 42`)** |

## 4. 精准根因定位

根因位于 [`compiler/fcu_verify/src/provider.rs`](../compiler/fcu_verify/src/provider.rs#L724-L745) 与 [`L941-L951`](../compiler/fcu_verify/src/provider.rs#L941-L951)：

1. **`default_is_copy_rec`（第 729 行）**：
   ```rust
   match fcu.pool.view(ty) {
       TermData::Primitive(_) // <--- 将 Primitive::Continuation 误判为 Copy = true！
   ```
2. **`default_needs_drop_rec`（第 945–949 行）**：
   ```rust
   if default_is_copy_rec(fcu, ty, depth) {
       return false; // <--- 对 Continuation 及 ?Continuation 提前返回 false！
   }
   match fcu.pool.view(ty) {
       TermData::Primitive(semantic_pool::Primitive::Continuation) => true, // <--- 100% 死代码！
   ```
   因此 `affine_cleanup.rs` 在扫描局部变量生成 `ScopeExitDrop` 时，查询 `provider.needs_drop_type(Continuation)` 与 `provider.needs_drop_type(?Continuation)` 全部得到 `false`，从而从未生成任何 `ScopeExitDrop`（使 `fcu_driver.rs:3724` 已写好的 `cont_drop_abort` Drop glue 在真实逃逸场景中完全不被调用）！
3. **`is_copy_with_proven_rigids`（[`compiler/fcu_verify/src/affine_cleanup.rs:4884-4894`](../compiler/fcu_verify/src/affine_cleanup.rs#L4884-L4894)）**：
   第 4884 行仅对**顶层裸 `Continuation`** 返回 `false`，随后第 4892 行直接调用 `provider.is_copy_type(pt, ty)`；当 `ty` 为 `?builtin.Continuation`（或 `Tuple<builtin.Continuation, ...>` / `!E builtin.Continuation`）时，顶层判断跳过并命中 `provider.is_copy_type` → `default_is_copy_rec` → 返回 `true`！

## 5. 修复方向与关闭/验收条件

1. 在 [`compiler/fcu_verify/src/provider.rs:729`](../compiler/fcu_verify/src/provider.rs#L729) 的 `default_is_copy_rec` 中，将 `TermData::Primitive(semantic_pool::Primitive::Continuation) => false` 放在 `TermData::Primitive(_) => true` 之前（同步核查全仓库所有 `is_copy` 实现确保 `Primitive::Continuation` 一律非 `Copy`）。
2. 同时确认：
   - 当 `saved: ?builtin.Continuation` / `kept: builtin.Continuation` / `HoldK { k: ?builtin.Continuation }` 离开作用域触发 `cont_drop_abort` 时，若 `k` 在 `handler` 分支内未被移出（已由 `%unconsumed_k` 自动 abort），不可对同一 `k` 二次 abort；若已移出（`%unconsumed_k == null`），则由新拥有者的 `ScopeExitDrop` 调用 `cont_drop_abort`（注意 `cont_drop_abort` 内 `exec_ctx` 传参：在 `main` 中若调用方尚未销毁 `root_exec_ctx`，`flurry_cont_abort(cont_p, exec_ctx)` 能正确回切并在主栈执行 `Tracer.drop`——需端到端实测确认 `cont_drop_abort` 传入 `null` `exec_ctx` 时 runtime `flurry_cont_abort` 不会崩溃或跳过 `osdc` drop thunk！）。
3. **验收**：
   - `w3f_43_opt_cont_copy_duplicate_bypass`（以及 `Tuple`/`!E` 包装 `Continuation` 复制）在 `luna check` 被拒绝 `E7402`；
   - `w3b_43_escaped_cont_abandoned_runs_drop`、`w3b_43_escaped_cont_in_struct_drop`、`w3c_43_direct_cont_var_drop`、`w3c_43_returned_cont_from_handler_drop` 在 `O0` 与 `O2` 下均返回 **`42`**（`Tracer.drop` 恰好执行一次，无泄漏、无双重释放、无崩溃）；
   - 原有 `fcu_continuations_e2e` 全部回归保持全绿。
