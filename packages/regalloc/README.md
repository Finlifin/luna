# regalloc

`Intervals` 用 `index_vec` 管理虚拟寄存器。每个 `VReg` 拥有一个非空半开区间，`touch` 把额外使用位置包含到区间里，拒绝越界与结束位置溢出。

`allocate(k)` 按起点和虚拟编号排序，线性扫描编号为 `0..k` 的同类物理寄存器。冲突时将结束最晚的完整区间溢出，之后用最小堆复用无交叠的同宽栈槽。允许零寄存器。分配参数 `.A`、`.allocator` 随结果传递，`try_allocate` 始终可恢复，普通入口使用 `DecideAllocErr`。

`Allocation.location` 给出固定位置，`read` 和 `write` 分别给出使用前重载与定义后存储计划。调用者为溢出操作提供独立的临时寄存器，编号须位于分配区间之外。指令编码、寄存器类别、调用约定和栈槽字节布局由目标后端决定。

```flurry
var live = regalloc.Intervals.new();
let id = live.add(regalloc.Interval.new(1usize, 3usize)!);
live.touch(id, 6usize)!;
let plan = live.allocate(2usize);
let read = plan.read(id, 2usize)!;
```

在仓库根目录运行 `luna test packages/regalloc --sysroot library`。

## 来源与致谢

- 线性扫描寄存器分配算法基于 **Massimiliano Poletto & Vivek Sarkar**（*Linear Scan Register Allocation*, ACM TOPLAS 1999）。
- 完整致谢与协议说明见仓库根目录 [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md)。
