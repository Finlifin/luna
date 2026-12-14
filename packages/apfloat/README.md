# apfloat

用 `APFloat<>.from_ratio(BINARY32, ratio.ref)`、`from_int` 或 `from_bits` 创建浮点常量。Format 指定有效位数（含隐含位，2 至 65536）及指数位数（2 至 16）。内置 BINARY16、BFLOAT16、BINARY32、BINARY64、BINARY128。位模式与精确整数均用 num_big.BigInt，计算全程使用大整数。

`arithmetic(.div, rhs.ref)` 等加减乘除操作要求格式相同，先构造精确中间值，再从商余数执行一次舍入。默认 nearest_even，可指定 nearest_away、toward_zero、toward_positive、toward_negative。`convert` 改变格式，`to_int` 默认向零取整。二进制编码转换用 `to_bits` 和 `from_bits`，最高位为符号位。

`status()` 描述最近一次运算的无效、除零、上下溢和不精确标志。支持渐进下溢，舍入后判定微小。零保留符号，NaN 编码统一为带符号的规范静默 NaN，不保留载荷或信令状态。这里提供二进制常量运算，未实现十进制浮点格式或超越函数。

从仓库根目录运行 `luna test packages/apfloat --sysroot library`。

## 来源与致谢

- 二进制浮点格式与正确舍入规则遵循 **IEEE 754-2019**；编译期任意精度浮点常量的抽象受 **LLVM `APFloat`**（The LLVM Project，上游协议 `Apache-2.0 WITH LLVM-exception`）启发，本包为基于精确整数算术的独立 Flurry 实现。
- 完整致谢与协议说明见仓库根目录 [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md)。
