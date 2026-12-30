# Flurry 的 Lean 语义模型

[Neo 原生后端模型](Neo.md)使用独立入口 `Flurry.Neo`，已通过 Lean 4.36.0 检查。在本目录执行 `python3 -B neo_check.py` 可串行复核模型与公理依赖。一般程序的后端正确性仍有待证明。

原有模型研究已实例化 host IIR 的**有限、顺序、标量片段**。Lean 4.36.0 和随附的 Std 即可在本目录执行 `lake build`。默认入口 `Flurry.lean` 导入原有模型的定理及反例，警告按错误处理。没有对 luna 添加构建依赖。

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

## Proposal 0014 阶段 D · 两出口单槽片段

[Slot](Flurry/Slot.lean) 用现有的 `Cmd`、`run` 和单槽堆给程序树赋义。入口带一个布尔值和一份完整的存活单元。成功写 7，版本加一，代际不变。失败原样交回，无事件。只观察成功与错误的区别。[共享程序](slot-v1.sexp) 同时由 [Flurry 用户态 `packages/mml` 单槽模型测试](../packages/mml/src/deduction_tests.fl) 和 Lean 的后序编码检查。改动任一侧都需要再核对该文件。

[SlotReplay](Flurry/SlotReplay.lean) 比较两个信任边界。这里比较的是同一个 Lean 模型里的语义检查，Flurry 的五行 MmL 推导另由 `packages/mml` 的原生测试覆盖。

- V3 收到两个入口的历史，逐一核对出口和值序列。`v3_conditional` 要求外部提供两个历史与程序执行对应的等式。这正是接受错误验证条件会留下的缺口。
- V4 还收到两条规则序列。检查器按消费者给出的程序取分支、字节和返回值，核对每一步和完整历史。`walk_sound` 通过对程序结构归纳把轨迹还原到 `Cmd`。`v4_sound` 由检查成功推出 `Correct c v`，对两个入口、任意旧值、版本和代际成立。`checked_example` 由 Lean 内核归约具体证书。两条定理的 `#print axioms` 结果均为 `propext`、`Quot.sound`。
- 两者都信任实例选择、原始 IIR 到程序树的编码、规格与布局的对应和模型本身。共享程序对照能发现这个样例的字节差异，无法代替一般的编码正确性证明。Lean 证书尚未嵌入编译器交付，也没有证明 Flurry 重放实现与 Lean 的等价性。

### 故障注入

给错误出口增加一次写 7，即使旧值也是 7，写事件和版本变化仍违反契约。`faulty_incorrect` 给出了反证。下表各行都由 Lean 检查。

| 输入 | V3 | V4 |
| --- | --- | --- |
| 正确程序与完整证书 | 接受 | 接受 |
| 额外写入，程序和条件都保留这条边 | 拒绝 | 拒绝 |
| 只在失败入口的验证条件里漏掉写入边 | 接受 | 拒绝 |
| 从程序编码中漏掉写入边，再据此生成条件 | 接受 | 接受 |
| 正确程序，证书少一个终止步骤 | 无路径证书 | 拒绝 |

### 成本与复现

在本工作树 `formal/` 下运行。Linux、Lean 4.36.0，每次启动新进程。一轮计时 100000 次已解码证书的成功检查，包含输入引用读取，不含编译、启动、JSON 往返及故障注入。先构建再串行交错运行。

```sh
lake build
for v in v3 v4 v4 v3 v3 v4 v4 v3 v3 v4
do
  lake env lean --run SlotBench.lean "$v" 100000
done
```

| 版本 | 紧凑 JSON 字节 | 语义检查步数 | 5 轮中位数 | 每次折算 | 进程峰值 RSS 最大值 |
| --- | ---: | ---: | ---: | ---: | ---: |
| V3 | 72 | 2 | 40.52 ms | 405 ns | 769232 KiB |
| V4 | 139 | 7 | 210.53 ms | 2105 ns | 769196 KiB |

[测量程序](SlotBench.lean) 对证书做 JSON 往返并拒绝错误目标。字节数不含双方已有的程序与规格。步数按每个入口一次历史核对，另加 V4 成功匹配的每条路径规则计，未统计 Lean 内核归约次数。峰值取 Linux `VmHWM`，包含 Lean 解释器和已加载的库，不能据此判断哪版检查器占用更少内存。这个样例只说明四节点程序的实验成本。
