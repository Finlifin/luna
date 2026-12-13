# 宿主桥接

已提供基础契约与静态栈界查询 (`library/meta/runtime_impl/mod.fl`)：`HostInvokeErr`、`HostCapability`、`HostOutput` 与 `bounded_stack_bytes(entry_fn: F) -> ?usize where F: Type`。

其中 `bounded_stack_bytes` 基于 FCU `fcu_verify` 的直接调用图与显式/声明对齐局部存储给出静态上界，并已与 Proposal 0004 的限定边界语义及 OSDCU 对齐：
- 未在当前函数内处理的 `Capturing` / `Async` `perform` 视为限定边界截断点（外层 handler 运行于 `S0`，仅计入 `S` 侧保存槽与实参/返回值槽开销，不再误判 `Unbounded`）；
- OSDCU 函数的 `Drop` 调用链运行于外层栈 `S0`，任务栈 `S` 仅计入 32B `DropNode` / `DropFrame` 局部开销；
- 遇到单栈直接/互递归环、无静态上界的动态/间接调用或未知外部 C ABI 调用时返回 `null`；
- post-isel LLVM `-fstack-size-section` 机器帧精确复核留作后续 M3+ 增强。

完整外部进程/文件系统宿主桥接尚待后续能力授权层实现。
