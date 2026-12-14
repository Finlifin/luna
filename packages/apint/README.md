# apint

用 `APInt<>.from_int(width, n.ref)`、`from_u64` 或 `from_i64` 构造固定宽度位模式，按 2 的 width 次幂取模。宽度必须非零并留出字长计算空间。底层使用 num_big 的任意精度整数，不受原生整数位宽限制。可通过 `unsigned()` 借用无符号值，`signed()` 取二进制补码解释，`bit(i)` 按最低位为零号查询，越界返回 null。

`a.arithmetic(.add, b.ref, .signed = true)` 返回 `Arithmetic`，包含回绕后的 value 和精确结果是否溢出的 overflow。加减乘除与余数均先精确计算，有符号除法向零截断，除零返回 NumericErr.DivisionByZero。逻辑操作使用 `logic` 或 `bit_not`，二元输入宽度不一致返回 NumericErr.DimensionMismatch。

`shift(.left, count)` 检查丢失的高位，右移可选 logical_right 与 arithmetic_right。移位量不取模，大于等于位宽时所有位均为补入位。右移不报告算术溢出。`truncate` 只能缩窄，`widen(width, .signed = true)` 符号扩展，默认零扩展。常规入口根据分配器消去 AllocErr。

从仓库根目录运行 `luna test packages/apint --sysroot library`。

## 来源与致谢

- 任意位宽二进制补码常量抽象受 **LLVM `APInt`**（The LLVM Project，上游协议 `Apache-2.0 WITH LLVM-exception`）启发，本包为独立 Flurry 实现。
- 完整致谢与协议说明见仓库根目录 [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md)。
