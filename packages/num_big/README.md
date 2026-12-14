# num_big

提供 `BigNat<>` 自然数、`BigInt<>` 有符号整数和 `BigRational<>` 任意精度有理数。三者都可指定 `.A` 与 `.allocator`。整数用小端 32 位字存储规范化绝对值。负数除法向零截断，余数与被除数同号。十进制允许数字之间使用单个下划线。

`BigNat<>.from_u64(2u64).pow(200u32)` 精确计算 2 的 200 次幂。自然数拒绝负数及减法下溢。`BigRational<>.from_dec_str("3", "-6")` 归约成 -1/2。加减乘除保持正分母和最简形式，零分母、除零返回 NumericErr.DivisionByZero。

`math_linalg` 直接重新导出以上类型和原有固定宽度 `Rational`。为兼容原调用方，BigInt 的旧分配方法保留显式 AllocErr，numerics 代数协议使用默认分配器。BigNat、BigRational 的常规方法使用 DecideAllocErr。Rational 的组件仍为 i128，超出此范围应使用 BigRational。

从仓库根目录运行 `luna test packages/num_big --sysroot library`。

固定宽度 Rational 的 try_add、try_sub、try_mul 和 try_div 先用受检的 i128 运算，必要时切换到 BigRational 计算精确中间值。只有约分后的分子或正分母无法用 i128 表达时才报告 Overflow。负分子可以取 i128.MIN，取反与绝对值在此边界请用 try_neg 和 try_abs。

## 来源与致谢

- 多精度无符号/有符号大整数与有理数基元遵循 **Donald E. Knuth**（*The Art of Computer Programming, Vol. 2: Seminumerical Algorithms*）中的经典多字算术算法。
- 完整致谢与协议说明见仓库根目录 [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md)。
