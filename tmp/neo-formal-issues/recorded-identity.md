# Neo identity 快照复核

初查基线为 dev 9ef6f42e8。程序见 formal/capture/leaf.fl。两次采集分别使用 x86_64-linux 和 aarch64-linux，参数为 -Z backend=max-opt -O 1 -j 1。

## 分配后沿用虚拟寄存器语义

反例取 identity(0u64) 和空内存。elideMoves 消除了分配到同一寄存器的移动。若仍以虚拟寄存器号读写，x86-64 会在剩余的移动读取 v0 时停住，AArch64 会在返回读取 v2 时停住。检查输入 42 的完整程序并检查源、分配前后和发码路径。

## 合成位置与零长度源码位置

反例取函数体的第一个 const_unit。Lean 的缺省值 (0, 0) 与实际冷列 (4294967295, 4294967294) 不同。依据 compiler-neo/base/src/span.fl 的 ItemRelSpan.SYNTHETIC 复核，不放宽列比较。

## TPDE 入口代码差异

同一输入换用 -Z backend=tpde -O 0。Linux x86-64 实际前导 push rbp 和帧设置，返回前有相对跳转和恢复帧。Linux AArch64 多一条 b +4。仅用寄存器体预测文件字节会得到错误结论。待复核发码与真机。

## 复核结论

前两项为形式模型问题。RecordedMach.elided_virtual_blocks 对所有输入与初始内存证明了原虚拟语义的阻塞。RecordedMach.recorded 在分配点改用物理寄存器位置后逐阶段验证。Flow.syntheticSpan 恢复 Neo 的合成位置，Recorded.lowered 对包括冷列在内的整图直接证明相等。Recorded.Unoptimized.checked 同时验证两种架构的零优化快照。未改动编译器或降低比较要求。

TPDE 与 max-opt 的函数体确有区别。AArch64 的机器码分别为 01 00 00 14 c0 03 5f d6 和 c0 03 5f d6。两份 Darwin 产物在 ARM64 真机上均返回 42。此差异表明原模型仅适用于无帧代码，不能据此判定编译器执行错误。
