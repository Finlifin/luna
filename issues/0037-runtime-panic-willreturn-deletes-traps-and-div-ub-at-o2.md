# Issue 0037 · `builtin.control.runtime_panic` 被误标 LLVM `willreturn` 导致 O2 删除 panic trap，且整数除法缺失零除/`MIN / -1` 守卫在 O2 产生 `ret poison`

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 严重度：Critical（O0 vs O2 Trap Elimination & Safe-Code LLVM Poison UB）。** 两项底层代码生成/属性缺陷导致纯安全代码在 O0 与 O2 下出现严重的 panic 消失与未定义行为：
1. **`builtin.control.runtime_panic` 被错误标注 LLVM `willreturn`，O2 删除全部必然触发的 panic trap（T37-A）**：`1i32 << 33u32` 在 O0 中正确触发 `runtime_panic`（`SIGILL / -4`），但在 O2 下因 `runtime_panic` 同时具备 `willreturn` 与 `llvm.trap() + unreachable`（`noreturn`）自相矛盾，LLVM 合法地将整个调用折叠为 UB `unreachable`，**直接删除了 `@llvm.trap()` 并静默退出 `0`**！该缺陷影响全语言所有调用 `runtime_panic` 的路径（移位越界、`unwrap`、`assumes`、用户 panic）。
2. **整数除法缺少除数为 0 与 `MIN / -1` 的安全守卫，O2 折叠为 `ret i32 poison`（T37-B）**：`10i32 / 0i32` 与 `i32.MIN / -1i32` 在 O0 触发硬件 `SIGFPE (-8)`，在 O2 直接被 LLVM 常量折叠为 `ret i32 poison`（静默退出码 `232`）。

## 最小原生复现

### T37-A · `1i32 << 33u32`：O0 正确 trap（`-4`），O2 删除 trap 静默返回 `0`

```flurry
fn sh(x: i32, s: u32) -> i32 { x << s }
fn main() -> i32 { sh(1i32, 33u32) }
```

按[运算符](../docs/basics/operators.md#L269)：“标准 `<<` / `>>` 在移位量 `n >= bit_width` 时必须执行确定的越界检查并触发 panic，不能直接落到 LLVM 未定义行为（poison）。”

- **实际结果**：O0 = **`-4`（`SIGILL`）**，O2 = **`0`（静默成功退出！）**。
- **O0 LLVM IR 证据**：
  ```llvm
  define fastcc void @_FL3FP7_builtinM7_controlN13_runtime_panic...({ ptr, i64 } %0) #1
  attributes #1 = { nofree nosync nounwind willreturn ... }
  ```
- **O2 LLVM IR 证据**：
  ```llvm
  define fastcc noundef i32 @_FL3FP28_E2_5_int_shift_u32_overshiftN4_main...() local_unnamed_addr #1 {
  entry:
    unreachable
  }
  ```
  因为 O0 给 `runtime_panic` 贴了 `willreturn`，LLVM O2 认定“任何调用 `runtime_panic` 的路径既必须正常返回（`willreturn`）又绝不返回（`unreachable`）”，于是将整条路径判为 UB 并把 `@llvm.trap()` 优化删除！

### T37-B · `10 / 0` 与 `i32.MIN / -1` 在 O2 折叠为 `ret i32 poison`

```flurry
fn d(a: i32, b: i32) -> i32 { a / b }
fn main() -> i32 { d(10i32, 0i32) }
```

```flurry
fn d(a: i32, b: i32) -> i32 { a / b }
fn main() -> i32 { d(-2147483647i32 - 1i32, -1i32) }
```

- **实际结果**：两例均在 O0 触发 `SIGFPE (-8)`，在 O2 均返回 **`232`**；`luna dump --emit llvm --opt-level 2` 显示 `define i32 @main() { entry: ret i32 poison }`。

## 对照总结

| 用例 | 规范预期 | O0 | O2 | O2 LLVM IR |
|---|---|---|---|---|
| `sh(1i32, 33u32)`（T37-A） | 确定性 panic trap（`-4`） | `-4` (`SIGILL`) | **`0`（panic 消失）** | `entry: unreachable`（`@llvm.trap()` 被删） |
| `d(10i32, 0i32)`（T37-B1） | 确定性零除 trap | `-8` (`SIGFPE`) | **`232`（静默 UB）** | `ret i32 poison` |
| `d(i32.MIN, -1i32)`（T37-B2） | 确定性溢出 trap（`/%` 才回绕） | `-8` (`SIGFPE`) | **`232`（静默 UB）** | `ret i32 poison` |

## 实现线索

1. **`runtime_panic` 误标 `willreturn`（T37-A）**：
   - 在 [`compiler/fcu_verify/src/memory_effects.rs:2823-2827`](../compiler/fcu_verify/src/memory_effects.rs#L2823-L2827)，识别 `abort` / `panic` / `trap` / `runtime_abort` / `unreachable` 时只清除了 `no_trap`，**未同步设置 `clears_terminates = true`**（或未阻止为非正常返回 / trap / `Never` 函数发射 `willreturn`）。
   - 在 [`compiler/fcu_iir/src/llvm_emit.rs:8,127`](../compiler/fcu_iir/src/llvm_emit.rs#L127)，只要 `VerifyFlags::TERMINATES` 为真就无条件发射 LLVM `willreturn`，即使 `VerifyFlags::NO_TRAP_OR_UNWIND` 为假或函数包含 `trap`/`abort`/`unreachable`！在 LLVM LangRef 语义下，`willreturn` 严格要求函数**不会 trap / abort 且必将正常返回给调用者**，因此必须要求 `TERMINATES && NO_TRAP_OR_UNWIND`（且不以 `Never`/`unreachable` 终结）才可发射 `willreturn`！
2. **整数除法未插安全守卫（T37-B）**：对标准 `/` 与 `%` 运算符，LLVM 的 `sdiv` / `udiv` / `srem` / `urem` 在除数为 0 或有符号 `MIN / -1` 时属于**立即未定义行为（immediate UB / poison）**，而非保证发出硬件 SIGFPE。按 `docs/basics/operators.md#L177,L267`，在未静态证明 `b != 0`（及有符号 `!(a == MIN && b == -1)`）时，必须在发射 LLVM `sdiv`/`udiv`/`srem`/`urem` 前插入确定性检查并在失败分支调用非 `willreturn` 的 `runtime_panic` / `@llvm.trap()`。

**验收条件**：
- 绝不为可能 trap/abort/panic 或返回 `Never` 的函数发射 LLVM `willreturn`（`runtime_panic` 必须带有 `noreturn` 且不含 `willreturn`）；`sh(1i32, 33u32)` 在 O0 与 O2 下均确定性触发 trap（`-4`）。
- 标准 `/`、`%` 在未静态证出安全前提时具备零除与有符号 `MIN / -1` 确定性 trap 守卫，`10 / 0` 与 `i32.MIN / -1` 在 O0 与 O2 下均确定性 trap，绝不折叠为 `ret poison`。

## 复现环境

2026-12-13，Linux x86_64。基准二进制 `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`（SHA-256 `2a9adce107de7e976e10bbcc5d48ec8192225d62101f3fdf0c747ec80e19e307`），配套干净 sysroot `/home/fin/luna/tmp/formals/row-layout-consistency/library`。以 `build --opt-level 0/2` 及 `dump --emit llvm --opt-level 0/2` 实测确认。
