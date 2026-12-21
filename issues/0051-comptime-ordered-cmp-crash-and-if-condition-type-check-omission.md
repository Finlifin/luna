# Issue 0051: `comptime_vm` 在所有非整数有序比较（`<`/`<=`/`>`/`>=`）上崩溃（`E2503`），且 `elaborate_if_expr` 遗漏 `bool` 条件类型检查

- **严重度**: High（编译期求值对 `f32`/`f64`/`char`/`BitVec` 有序比较全部崩溃；非法非布尔 `if` 条件漏过 `luna check` 并在 LLVM 代码生成或 `comptime_vm` 崩溃）
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open（在 Wave 2 基线 `dev@3f3dca1e` 上稳定复现）
- **影响子系统**:
  - `compiler/fcu_elab/src/exprs.rs`（`emit_binary_op` 第 20741–20760 行；`elaborate_if_expr` 第 4447 行）
  - `compiler/comptime_vm/src/val_ops.rs`（`eval_int_binary_val` 第 228–268 行；`eval_scalar_cmp_val` 第 676–730 行）

## 1. 问题概述

在 Wave 2 二进制（`dev@3f3dca1e`）上对编译期求值与类型检查进行交叉审计时，发现两个紧密相关的前端/编译期缺陷：

1. **缺陷 A：所有非整数有序比较（`<`, `<=`, `>`, `>=`）在 `comptime` 中必然触发 `E2503` 内部类型错配崩溃**
   - 在运行时（`O0`/`O2`）完全合法且正常运行的 `1.5f64 < 2.5f64`、`1.5f32 <= 2.5f32`、`2.5f64 > 1.5f64`、`2.5f64 >= 2.5f64`、`'a' < 'b'`、`BitVec<4> < BitVec<4>`，一旦放在 `const` 或 `comptime fn` 中求值，全部以 `E2503: const evaluation failed: type mismatch (expected integer value)` 崩溃；而同类型的 `==`/`!=`（含 `NaN`、`-0.0`）在 `comptime` 中正常求值且与运行时 IEEE-754 结果一致。
2. **缺陷 B：`elaborate_if_expr` 完全丢弃条件表达式的类型，不校验 `cond_ty == bool`**
   - `if 42 { 10 } else { 20 }`、`if "hello" { 10 } else { 20 }`、`if x.ref { 10 } else { 20 }` 全部静默通过 `luna check`（无任何类型报错），随后在 `luna build` 时直接触发 LLVM-C 代码生成崩溃（`direct LLVM-C emission failed`）；而 `while 0` 能正常报 `E2202: expected bool, found i32`。
   - 同一缺陷导致 `BitVec<4>` 的 `if b[1] and not b[0]` 与 `if not b[0]`（按规范类型为 `BitVec<1>` 而非 `bool`）静默通过 `luna check`，在运行时恰好因 `BitVec<1>` 与 `bool` 均降码为 LLVM `i1` 而偶然返回 `42`，却在 `const`/`comptime` 中触发 `E2503: type mismatch (expected bool): if condition was (vm-arena BitVec #...)`，造成显著的 comptime/runtime 阶段语义分歧。

## 2. 权威规范依据

- [`docs/control-flow/basic.md`](../docs/control-flow/basic.md#L41):
  > “条件为布尔表达式；为真执行 then 块，否则走 `else`（若有）。”
- [`docs/program-synthesis/bitvec-algebra.md`](../docs/program-synthesis/bitvec-algebra.md#L134-L138):
  > `a and b`、`a or b`、`not a` 对 `BitVec<n>` 返回 `BitVec<n>`；`bits[i]` 返回 `BitVec<1>`；`a == b`、`a != b` 返回 `bool`。
- [`docs/program-synthesis/bitvec-algebra.md`](../docs/program-synthesis/bitvec-algebra.md#L146):
  > “数值算术及有符号比较使用相应数值解释，不因内部求解器支持某种运算就自动成为 BitVec 的源操作。”（需同步确认 `BitVec < BitVec` 是否应静态拒绝，或若允许无符号字典序则两端行为必须一致。）
- [`docs/comptime/index.md`](../docs/comptime/index.md):
  > 同源标量运算在 comptime 与 runtime 必须遵守一致的类型规则与求值语义，不得因 IR 降码节点选择差异在 comptime VM 崩溃。

## 3. 最小复现用例与正反对照组

基线二进制：`/home/fin/luna/tmp/formals/deep-audit/luna-wave2`（`dev@3f3dca1e`），sysroot：`/home/fin/luna/tmp/formals/deep-audit/library-wave1`。

### 3.1 缺陷 A：编译期有序比较崩溃（`f64`/`f32`/`char`/`BitVec`）

```flurry
-- d08_ct_float_lt_f64.fl
const R: i32 = do { if 1.5f64 < 2.5f64 { 42 } else { 1 } };
fn main() -> i32 { R }
```

```flurry
-- d13_ct_char_lt.fl
const R: i32 = do { if 'a' < 'b' { 42 } else { 1 } };
fn main() -> i32 { R }
```

### 3.2 缺陷 B：非法非布尔 `if` 条件漏过 `luna check` 并导致后端/VM 崩溃

```flurry
-- d27_if_i32_cond.fl
fn main() -> i32 {
    if 42 { 10 } else { 20 }
}
```

```flurry
-- d17_ct_bitvec_if_cond_and_not.fl (comptime) vs d18_rt_bitvec_if_cond_and_not.fl (runtime)
const R: i32 = do {
    let b: BitVec<4> = 0b1010;
    if b[1] and not b[0] { 42 } else { 1 }
};
fn main() -> i32 { R }
```

### 3.3 正反对照组汇总

| 用例 | 内容 | 预期 | 实际 (`luna-wave2`) |
|---|---|---|---|
| `d24_rt_float_lt_f64` | 运行时 `1.5f64 < 2.5f64 and 'a' < 'b'` | 通过，返回 `42` | `CHECK OK`, `O0=42`, `O2=42` |
| `d12b_ct_vs_rt_float_eq_ne_nan_negzero` | 编译期 & 运行时 `0.0 == -0.0`, `NaN != NaN` | 通过，返回 `33` | `CHECK OK`, `O0=33`, `O2=33` |
| `d08_ct_float_lt_f64` | 编译期 `1.5f64 < 2.5f64` | 通过，返回 `42` | **崩溃 `E2503`**: `expected integer value: got (vm-f64 1.5)` |
| `d09_ct_float_le_f32` | 编译期 `1.5f32 <= 2.5f32` | 通过，返回 `42` | **崩溃 `E2503`**: `expected integer value: got (vm-narrow F32 0x3fc00000)` |
| `d10_ct_float_gt_f64` | 编译期 `2.5f64 > 1.5f64` | 通过，返回 `42` | **崩溃 `E2503`**: `expected integer value: got (vm-f64 2.5)` |
| `d11_ct_float_ge_f64` | 编译期 `2.5f64 >= 2.5f64` | 通过，返回 `42` | **崩溃 `E2503`**: `expected integer value: got (vm-f64 2.5)` |
| `d13_ct_char_lt` | 编译期 `'a' < 'b'` | 通过，返回 `42` | **崩溃 `E2503`**: `expected integer value: got (vm-char 'a')` |
| `d25_rt_bitvec_lt` vs `d16_ct_bitvec_lt` | `BitVec<4> < BitVec<4>`（运行时 vs 编译期） | 两端一致（按规范统一拒绝或统一支持） | 运行时 `O0/O2=42`；编译期 **崩溃 `E2503`** `expected integer value: got arena Some(BitVec ...)` |
| `d30_while_i32_cond` | `while 0 { break; }` | 拒绝 `E2202` | **正确拒绝 `E2202`**: `expected bool, found i32` |
| `d29_if_struct_cond` | `let s = S{...}; if s { ... }` | 拒绝 `E2202` | **正确拒绝 `E2202`**: `expected bool, found S`（因标识符合并检查了 `expected`） |
| `d27_if_i32_cond` | `if 42 { 10 } else { 20 }` | 拒绝 `E2202` | **`luna check` 误放行**；`luna build` **LLVM 发射崩溃** |
| `d28_if_str_cond` | `if "hello" { 10 } else { 20 }` | 拒绝 `E2202` | **`luna check` 误放行**；`luna build` **LLVM 发射崩溃** |
| `d31_if_ptr_cond` | `if x.ref { 10 } else { 20 }` | 拒绝 `E2202` | **`luna check` 误放行**；`luna build` **LLVM 发射崩溃** |
| `r9_21_when_i32_cond` | `when { 42 => 10, else => 20 }` | 拒绝 `E2202` | **`luna check` 误放行**；`luna build` **LLVM 发射崩溃** |
| `r9_22_return_while_i32_cond` | `return 10 while 42;` | 拒绝 `E2202` | **`luna check` 误放行**；`luna build` **LLVM 发射崩溃** |
| `d17` vs `d18` (`if b[1] and not b[0]`) | `BitVec<1>` 作为 `if` 条件 | 拒绝 `E2202`（或规范明确后两端统一） | 运行时 `CHECK OK, O0/O2=42`；编译期 **崩溃 `E2503`**: `expected bool: if condition was (vm-arena BitVec #5)` |
| `d19` vs `d19b` (`if not b[0]`) | `BitVec<1>` 取反作为 `if` 条件 | 拒绝 `E2202`（或两端统一） | 运行时 `CHECK OK, O0/O2=42`；编译期 **崩溃 `E2503`**: `expected bool: if condition was (vm-arena BitVec #3)` |
| `d20` (`if b[1]`) | 单个 `BitVec` 索引作 `if` 条件 | 规范 `bits[i]: BitVec<1>`，与 `d17`/`d19` 不自洽 | `CHECK OK, O0/O2=42`（因 `exprs.rs:9034` 对单索引特判 `expected == BOOL` 返回 `bool`） |

## 4. 精准根因定位

### 4.1 缺陷 A：`emit_binary_op` 发射 `IntBinary` + `eval_int_binary_val` 遗漏有序比较转发

1. [`compiler/fcu_elab/src/exprs.rs`](../compiler/fcu_elab/src/exprs.rs#L20741-L20760)：`emit_binary_op` 仅对浮点加减乘除余发射 `FloatBinary`，对所有类型的 `==`/`!=`/`<`/`<=`/`>`/`>=` 一律发射 `emit_int_binary(IntegerOp::..., lhs, rhs, ty, range)`，没有对非整数有序比较发射 `ScalarLt`/`ScalarLe`/`ScalarGt`/`ScalarGe`（或交由通用标量比较指令）。
2. [`compiler/comptime_vm/src/val_ops.rs`](../compiler/comptime_vm/src/val_ops.rs#L242-L267)：`eval_int_binary_val` 在 `op.is_comparison()` 分支中，**只对 `Equal | NotEqual` 判断 `!l_is_int || !r_is_int` 并转发给 `eval_scalar_eq_val`**；对于 `Less | LessEqual | Greater | GreaterEqual` 直接落入第 255 行 `arena.read_integer(pool, left)?`，从而对所有非整数（`f64`、`f32`、`f16`、`bf16`、`char`、`BitVec`）抛出 `VmError::TypeMismatch { expected: "integer value", ... }`——尽管同一文件第 676–730 行已经完整实现了支持浮点（含 IEEE-754 `NaN` 语义）、`char`、`str`、`bool` 的 `eval_scalar_cmp_val`！

### 4.2 缺陷 B：`elaborate_if_expr` 丢弃 `cond_ty` 未做 `bool` 类型检查

1. [`compiler/fcu_elab/src/exprs.rs`](../compiler/fcu_elab/src/exprs.rs#L4447-L4453)：
   ```rust
   let (cond_e, _) = elaborate_expr(
       exec,
       elab,
       file,
       cond_id,
       Some(TypeRef::from_closed(TermId::BOOL)),
   )?;
   ```
   将 `expected = Some(BOOL)` 传入后**直接忽略返回的实际类型 `_`**，没有调用 `check_type_compat` / `unify` 校验 `cond_ty` 确实为 `bool`（对比 `while` 循环有显式校验，所以 `while 0` 正常报 `E2202`）。
2. 因此凡是不在内部主动校验 `expected` 的表达式（整数字面量 `42`、字符串字面量 `"hello"`、取址 `x.ref`、`BitVec` 按位运算 `b[1] and not b[0]` / `not b[0]`）全部以非 `bool` 类型进入 `body_ir::ExprView::If`，直到 LLVM 发射或 `comptime_vm` 执行 `ExprView::If`（`compiler/comptime_vm/src/vm.rs:1670`）才崩溃。
3. 另外，[`compiler/fcu_elab/src/exprs.rs`](../compiler/fcu_elab/src/exprs.rs#L9034-L9048) 对单个 `bits[i]` 在 `expected == Some(BOOL)` 时把类型改成 `bool`，但 [`compiler/fcu_elab/src/exprs.rs`](../compiler/fcu_elab/src/exprs.rs#L20058) 在 `and`/`or` 时把 `lhs_exp` 置为 `None`，导致 `if b[1]` 与 `if not b[0]` / `if b[1] and not b[0]` 类型行为互相矛盾。

## 5. 修复方向与关闭/验收条件

### 修复方向

1. **缺陷 A**：
   - 在 `emit_binary_op`（`exprs.rs:20741-20760`）对非整数标量的有序比较发射 `ScalarLt`/`ScalarLe`/`ScalarGt`/`ScalarGe`（或统一在 `eval_int_binary_val` 第 242 行把 `!l_is_int || !r_is_int` 的 `Less | LessEqual | Greater | GreaterEqual` 也转发给 `eval_scalar_cmp_val`——建议两处协同，保持 IR 语义清晰且 VM 健壮）。
   - 对 `BitVec` 有序比较（`<`/`<=`/`>`/`>=`），依 [`docs/program-synthesis/bitvec-algebra.md`](../docs/program-synthesis/bitvec-algebra.md#L146) 在 `check_binary_op_types` 明确是否允许：若禁止则统一报 `E2269`，若允许则在 `eval_scalar_cmp_val` 补齐 `BitVec` 分支，杜绝 comptime/runtime 分裂。
2. **缺陷 B**：
   - 在 `elaborate_if_expr`（`exprs.rs:4447`）捕获 `cond_ty` 并与 `while` 一致地校验其为 `bool`（拒绝非 `bool` 报 `E2202`，含 `if 42`、`if "hello"`、`if x.ref`、`if not b[0]`、`if b[1] and not b[0]` 等；也需检查 `when` 条件和 `return/break/continue while cond` 守卫是否存在同样遗漏）。

### 验收条件

1. `const` / `comptime fn` 中对 `f32`/`f64`（含 `NaN`、`-0.0`、`+Inf`/`-Inf`）与 `char` 执行 `<`、`<=`、`>`、`>=` 均能正常编译并通过，且 `comptime` 与 `runtime`（`O0`/`O2`）结果完全一致。
2. `if 42`、`if "hello"`、`if x.ref`、`if b[1] and not b[0]`、`if not b[0]` 在 `luna check` 阶段即稳定拒绝并报 `E2202`（不再漏到 LLVM 代码生成崩溃或 `comptime_vm` 报 `E2503`）。
3. `BitVec` 有序比较在 `comptime` 与 `runtime` 行为完全一致（统一拒绝 `E2269` 或统一求值）。
