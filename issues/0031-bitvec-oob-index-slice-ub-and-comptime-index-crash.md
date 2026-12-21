# Issue 0031 · `BitVec<N>` 静态越界位索引/位切片未被拒绝并生成 LLVM `ret poison`/`ret undef`，且 comptime 合法位索引内部崩溃

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 严重度：High（Safe Soundness / LLVM Poison UB & Comptime BitVec Execution Failure）。** 对定宽 `BitVec<N>` 的位索引与位切片测试发现两项直接违背安全与阶段一致性契约的缺陷：
1. **安全代码常量越界位索引与越界位切片被误收，O0/O2 分歧并折叠为 `ret i32 poison` / `ret i32 undef`（B31-A）**：对 4 位 `BitVec<4>` 执行 `b[9]` 或 `b[2..8]`，`check` 零报错通过；其中 `b[9]` 在 O0 返回 `1`，在 O2 被 LLVM 移位溢出折叠为 `ret i32 poison` / `ret i32 undef`（退出码 `232`）。
2. **合法的 comptime `BitVec<4>` 位索引以内部 VM 类型错误失败（B31-B）**：`const OK: bool = do { let b: BitVec<4> = 0b1010; b[1] };` 在 `check` 阶段报错 `[E2503] type mismatch (expected BitVec): got (vm-u64 10)`，因为 `BitVec<4>` 字面量在 comptime VM 中被求值为普通 `vm-u64` 而非 `BitVec` 值。

## 最小原生复现

### B31-A · 安全代码 `BitVec<4>` 常量越界索引 `b[9]` 导致 O0/O2 分歧与 `ret poison`/`ret undef`

```flurry
fn main() -> i32 {
    let b: BitVec<4> = 0b1010;
    if b[9] { 1i32 } else { 0i32 }
}
```

- **规范预期**：`9 >= 4` 属于静态已知越界位索引，应在编译期静态拒绝（或按运行期检查契约触发确定性 trap，绝不得产生 LLVM `poison` UB）。
- **实际结果**：`check` 退出 **0**；O0 返回 **1**，O2 返回 **232**。`luna dump --emit llvm --opt-level 2` 输出：
  ```llvm
  define fastcc i32 @_FL3FP29_C1_15_bitvec_oob_index_rejectN4_main...() local_unnamed_addr #0 {
  entry:
    ret i32 poison
  }
  define i32 @main() local_unnamed_addr #0 {
  entry:
    ret i32 undef
  }
  ```
- 同理，越界位切片 `let hi = b[2..8];`（`8 > 4`）亦以 `check` 退出 **0** 静默放行并产出 O0/O2 退出 `0`。

### B31-B · 合法 comptime `BitVec<4>` 位索引因字面量表示为 `vm-u64` 而崩溃

```flurry
const OK: bool = do {
    let b: BitVec<4> = 0b1010;
    b[1]
};
fn main() -> i32 { if OK { 1i32 } else { 0i32 } }
```

- **规范预期**：`0b1010` 第 1 位（LSB-first）为 `1`，`OK == true`，`main()` 返回 **1**。
- **实际结果**：`check` 失败，报内部 VM 错配：`[E2503] Error: const evaluation failed for OK: type mismatch (expected BitVec): got (vm-u64 10)`。

## 对照总结

| 用例 | 表达式 | 规范预期 | 实际 `check` | O0 / O2 |
|---|---|---|---|---|
| `const CT: BitVec<8> = 0b10101100; CT == rt`（对照） | 同值比较 | 通过，返回 `0` | 通过 | `0` / `0` |
| B31-A1：`BitVec<4>` 越界索引 `b[9]` | 常量索引 `9 >= 4` | 编译期拒绝（或确定性 trap） | **误收** | `1` / `232` (`ret poison`/`undef`) |
| B31-A2：`BitVec<4>` 越界切片 `b[2..8]` | 常量区间 `8 > 4` | 编译期拒绝 | **误收** | `0` / `0` |
| B31-B：合法 comptime `BitVec<4>` 索引 `b[1]` | `const OK = do { let b: BitVec<4> = 0b1010; b[1] };` | 通过，返回 `1` | **误拒**（`E2503`: `got (vm-u64 10)`） | — |

## 实现线索

1. **位索引与位切片越界检查缺失**：在 `fcu_elab` 校验 `ExprView::BitIndex` / `ExprView::BitSlice` / `ExprView::BitWindow` 时，未对已知宽度 `BitVec<N>` 的常量索引 `idx >= N` 或常量窗口 `start > end || end > N` 执行静态边界检查；且 LLVM 降码直接对 `iN` 发射无边界守卫的 `lshr i4 %val, 9`，在 LLVM 语义中 `shift >= bitwidth` 直接产出 `poison`。
2. **comptime `BitVec` 字面量表示不统一**：当 `0b1010` 按目标类型 `BitVec<4>` 在 `comptime_vm` 中求值并绑定到局部 `let b: BitVec<4>` 时，求值器产出了 `vm-u64` 标量而非 `BitVec` 值的规范表示，导致随后的 `ExprView::BitIndex` 断言失败（`expected BitVec, got vm-u64`）。

**验收条件**：
- 静态拒绝 `BitVec<N>` 上已知越界的常量索引（`idx >= N`）与常量切片/窗口（`start > end` 或 `end > N`）；对动态索引生成安全边界检查（绝不向 LLVM 发射未守卫的 `shift >= N` 产生 `poison`）。
- 修复 comptime `BitVec<N>` 字面量与局部变量表示，使 `b[i]`、`b[lo..hi]`、拼接 `++` 等在 comptime 与 runtime 行为完全一致（B31-B 返回 `1`）。

## 复现环境

2026-12-13，Linux x86_64。基准二进制 `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`（SHA-256 `2a9adce107de7e976e10bbcc5d48ec8192225d62101f3fdf0c747ec80e19e307`），配套干净 sysroot `/home/fin/luna/tmp/formals/row-layout-consistency/library`。以 `check`、`build --opt-level 0/2` 及 `dump --emit llvm --opt-level 2` 实测确认。
