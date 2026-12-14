# Flurry 的 Lean 语义模型

这里研究已实例化 host IIR 的**有限、顺序、标量片段**。Lean 4.36.0 和随附的 Std 即可在本目录执行 `lake build`。默认目标包含所有定理及反例，警告按错误处理。没有对 luna 添加构建依赖。

从 [Examples.lean](Flurry/Examples.lean) 的 `strong_failure` 开始读。外部准备操作可能成功或交付 `AllocErr`，调用方只在成功时写描述符。证明同时给出两条路径的见证、各自的堆与完整轨迹。`publish_framed` 将结论推广到有额外资源的调用者。`default_delivery` 单独验证默认分配器身份已选定后的中止分支。例子抽象了分配器内部，不构成对实际 `std.mem` 的证明。

| 模块 | 要核对的内容 |
| --- | --- |
| [Heap](Flurry/Heap.lean) | 同一世代和版本的两份半权限可合并，独占权限不可复制 |
| [Semantics](Flurry/Semantics.lean) | 结构化命令、带轨迹的解释器、错误交付与传播、逆序清理、直接传值 |
| [Locality](Flurry/Locality.lean) | 对命令归纳，证明无非法访问时添加相容堆保持双向可达性 |
| [Logic](Flurry/Logic.lean) | 结果集合分解、顺序与选择、Frame Rule、入口快照与效果上界 |
| [Rules](Flurry/Rules.lean) | 单格规则，写半权限与旧世代读取的拒绝证明 |

模型是独立的研究工件。尚未从 Rust IIR 提取程序，尚未证明编译器对应关系。它不覆盖完整类型系统、任意分数、实际布局、一般递归、并发或可恢复续延。

## 渐进验证

[设计说明](../docs/program-verification/lean-osl.md)解释模型和编译器的接入边界。[VC](Flurry/VC.lean) 对全称保证与存在见证分别生成 Lean 命题。[Gradual](Flurry/Gradual.lean) 把静态证明或带正确性证明的动态判定器转换成执行计划。[Slice](Flurry/Slice.lean) 展示了边界检查与空间权限如何共同保证一次读取。

在 Lean 中导入 `Flurry`，执行 `#print Flurry.vc_split` 可查看整个多出口规则，执行 `#print axioms Flurry.gradual_sound` 可检查证明依赖。

## 渐近成本

[Cost](Flurry/Cost.lean) 从相同轨迹导出预算和紧确最坏成本。[Segment](Flurry/Segment.lean) 将切片区间表示为逐格分离合取。[Scan](Flurry/Scan.lean) 对首个零值查找同时证明结果、访问范围、堆保持和最坏事件数。可重点检查 `Scan.search_contract`、`Scan.erase_search`、`Scan.worst_case`、`Scan.framed_scan` 与 `Scan.linear`。

在 `formal/` 目录运行以下例子，可直接比较同一输入的两条轨迹。长度 3 的切片全部为 1，所以两者都交付缺失。

~~~sh
lake env lean --stdin <<'LEAN'
import Flurry
open Flurry Flurry.Scan
#eval (run (program .checked 3) (ones 3)).map fun o => (o.exit, o.trace)
#eval (run (program .certified 3) (ones 3)).map fun o => (o.exit, o.trace)
LEAN
~~~
