# luna_mml · 阶段 A

该包只依赖 std，编译后可独立重放 [Proposal 0014](../../docs/proposal/0014-comptime-matching-mu-logic.md) §3.2 的正片段。调用方持有权威任务。重放既不执行构造证明的 Flurry 代码，也不加载 comptime VM。

```flurry
use luna_mml.{CheckedJudgment, Limits, ReplayErr, replay}
```

`replay(task, certificate, .limits = Limits {})` 接收两个 `Slice<u8>`，返回 `!ReplayErr CheckedJudgment`。结果拥有任务的字节副本、结论的两个节点编号、按升序去重的实际前提编号和空的引理列表。Display 按任务局部编号输出 S-expression，需与任务一起阅读。重放失败只说明证据未通过检查或预算不足。

任务的所有前提都是全域包含式。内核不证明这些前提适用于某个程序。用户自行构造的判断值无权解除编译器义务。调用者应从自己的任务源取输入，禁止从证书回声恢复权威任务。当前没有局部假设、跨包引理、通用量词或 IIR 任务生成。

## 线格式 v1

魔数为四个 ASCII 字节，其他数均为小端 u32，索引从零开始。无填充、对齐要求或尾随区。

```text
task        = "MMT1" n facts body upper node[n] (lhs rhs)[facts]
certificate = "MMP1" task-copy steps row[steps]
node        = tag a b
row         = opcode x y
```

`task-copy` 恰占外部任务的字节长度，逐字节比对。v1 以完整快照作为任务引用，避免依赖摘要或外部名字解析。不同的拓扑编号产生不同任务字节。

| tag | a | b | 模式 |
|---|---|---|---|
| 0 | 符号编号 | 0 | 任意状态集合 |
| 1 | 0 | 0 | 外层 μ 绑定的集合变量 X |
| 2 | 子节点 | 0 | 一步存在前驱 |
| 3 | 左节点 | 右节点 | 并集，按语法顺序比较 |

子节点必须在当前节点之前，结构相同的节点只存一次。目标为 μX.body ⊆ upper。body 可以没有 X。upper 及每条前提两侧都必须封闭。所有节点、前提及指令都要检查，包括未参与最终推导的行。

| opcode | x | y | 结果 |
|---|---|---|---|
| 0 | 前提编号 | 0 | 引用该前提 |
| 1 | 封闭任务节点 | 0 | 自反包含 |
| 2 | 已有行 | 已有行 | 上界相同才合并左侧 |
| 3 | 已有行 | 0 | 核对 body[upper/X] ⊆ upper，必须是唯一且最后一条 park |

[Flurry 内核](src/kernel.fl) 从 park 反向遍历行依赖。[模式表](src/pattern.fl) 在一次调用内按结构驻留节点。只有一个替换环境，按节点编号缓存结果，先标记目标依赖再按拓扑序替换。不会递归展开共享子树。输入字节合计默认限 1 MiB，前提 32768 条，指令 65536 条，驻留节点总数 65536（含推导和替换产生的节点），模式高度 4096，开放 body 的替换表覆盖到 body 编号为止，最多 65536 项。各上限由调用者提供，证书无权提高。预算限制逻辑规模，不提供操作系统级的内存或时间隔离。编译器内部容器使用标准默认分配器。

## 复现

在仓库根目录指定已有 Stage-0 luna。仓库主树与任务工作树可共用该二进制，sysroot 取当前工作树的 library。

```sh
LUNA=/home/fin/luna/target/release/luna
python3 -B development/reproduce.py --timeout 120 --binary "$LUNA" -- test compiler-neo/mml --sysroot library --engine native --no-cache -j 4
python3 -B compiler-neo/mml/tests/compare.py --luna "$LUNA"
python3 -B compiler-neo/mml/tests/reference.py task.mmt proof.mmp
```

最后一条用于单独核验自备的两个二进制文件，输出 JSON 判断摘要。第二条不需要预制文件。[对照脚本](tests/compare.py) 构造带预期结论的字节向量，交给 Python 参考检查器，再生成一个只导入公开接口的临时 Flurry 消费包，运行原生断言。接受例比较根节点和精确依赖，拒绝例要求双方都拒绝。参考检查器独立解析整段记录，通过对象身份比较结构，自顶向下替换，以位集向前传播依赖。它只支持默认预算。两套实现各有深度 128 的共享 DAG 用例。这些对照无法替代内核健全性的机器证明。
