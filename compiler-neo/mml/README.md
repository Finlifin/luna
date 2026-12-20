# luna_mml · 阶段 A 与 B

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

## B · 单状态域的类型化推导

[derive_global](src/deduction.fl) 直接消费只读 Flurry 数据。v1 字节流继续按 A 的演算重放。B 的公式表是按拓扑顺序驻留的 DAG。原子是签名确定的集合，元素变量解释为单元素集合，集合变量解释为任意子集。两者各自使用 de Bruijn 索引。只接受封闭全局前提和封闭根。中间行可含自由变量，判断逐赋值成立。每种变量最多同时寻址 64 个外层位置，超限拒绝。

### 相对健全性

在满足所有全局前提的模型中，对每行证明下述不变式。对任意赋值，匹配该行所有活动局部假设的状态也匹配结论。

- fact 直接使用全局有效性。assume 在当前状态加入模式。discharge 删除最内层假设并保留蕴含。apply 是逐态肯定前件，cases 按并集成员分别应用两个蕴含。每个局部引用还要检查其创建行不早于同层当前作用域的开始。关闭后不能从兄弟作用域取回旧行。
- 以下规则只接受空局部上下文。frame 用存在前驱的单调性保持包含。least 的绑定变量只允许正出现，否定和蕴含前件交换极性，内层绑定退出时移除对应位。由结构归纳及最小不动点对单调算子的单调依赖，函数体单调。park 检查代入封闭上界后得到前不动点，再使用最小性。
- substitute 把自由集合 0 的解释改成封闭实参的解释。所有全局前提封闭，因此赋值改变不影响它们。只接受没有其他自由集合变量的源。替换按源节点和绑定深度对照结果，进入 least 提升索引，进入 every 不改变集合深度。相同子问题必须映到同一结果节点。
- generalize 对元素 0 全称量化，原行已对所有元素赋值成立。specialize 只将量词体重新打开到新鲜元素 0，要求体中没有其他自由元素变量。没有用集合替换元素的指令。

[Flurry 派生例](src/deduction_tests.fl) 用假设消解得到自反性，用分情况和消解得到共同上界，再重建阶段 A 的两条定理。这是规则的语义论证，未对实现进行机器证明。

[GlobalTask.check_import](src/imports.fl) 从消费方取得独立解析的非空签名快照，检查版本、完整公式表、前提、根，再重放并逐项核对有序去重的实际前提。版本 1 的类型化导入仅允许相同签名与内联证明。签名快照必须包含包、理论版本和符号映射。调用者仍负责从授权来源取得这些数据。尚无 .flimg 持久化或任意跨签名替换。

## C · 封闭单槽实例

通过 [DriverEngine.execute_semantic](../driver/src/engine.fl) 请求 `.dump_cmd(.iir)`，在 `SemanticRequest` 指定 `entry` 和 `slot_commit: 7u8`。这是一条显式、进程内的实验入口。每次都重新遍历单态队列，至少要遇到一个 `verified` 实例。每个这样的实例都要在通过 IIR 结构检查后、优化前重放。未标记的调用方没有获得证明。失败丢弃整个报告。普通构建不启用此路径。

```flurry
enum UpdateErr { Rejected, }

pub verified fn publish(p: *u8, ok: bool) -> !UpdateErr void
where outcomes case ok => write(p), case else => empty_effect(),
{
    if ok { p.* = 7u8; } else { return error UpdateErr.Rejected; }
}
```

[编码器](../driver/src/slot.fl) 要求两个不可变形参和上面的入口效果分支。额外请求明确指定写入字节，源码的效果上界本身不要求写入。入口假设是槽位存活且有完整写权限。错误只观察是否错误，不观察具体构造器。成功恰好写一次，失败不产生事件。两者都保持代际。无读操作，故旧值保持符号化。写后版本递增，失败保留原版本。

| 输入 | 处理 |
|---|---|
| block、if_op、return_op | 顺序写前缀和尾表达式，按第二个参数选择，显式返回不得有未执行的后缀 |
| local、lit_u64、write_ptr | 只允许参数零指向的 u8 与范围内的 u8 字面量，守卫只能读取参数一 |
| error_wrap、variant_unit | 无载荷错误或 void 成功注入，拒绝其他转换 |
| 其余操作、环境、依赖或清理 | 拒绝。最多 128 条指令，每条必须被编码恰好一次 |

[验证条件](../driver/src/slot_vc.fl) 用互斥原子表示入口、出口和有序写入历史的组合。写两次以上统一归入不允许的类。令 S 为请求允许的成功类，F 为允许的失败类，Q 为规范。只引入 S → Q 和 F → Q 两个定义性前提。对编码求得的两类 A、B，重放五行推导，分别引用前提、假设 A ∨ B、分情况、消解，得到 (A ∨ B) → Q。信任队列发现、类型和结构检查、契约投影、编码及这两条轨迹的计算。没有复用物理键或成功标志的缓存。

[Lean 参考例](../../formal/Flurry/Slot.lean) 用已有的 `run` 对每个入口和任意初始单槽堆证明精确观察。原生测试比对同一个四节点程序及两个入口的轨迹。两侧使用共同的预期值，未证明 Flurry 编码器的正确性。输出将 `source_iir_proof` 和 `backend_transform_trust` 分栏，后者始终为 `unclaimed`。不涉及机器码、通用实例规格表、递归 SCC、动态调用闭包、合法清理或对自定义分配器的正向支持。

```sh
python3 -B development/reproduce.py --timeout 420 --binary "$LUNA" -- test compiler-neo/driver --sysroot library --cache-dir /tmp/luna-mml-c --engine native --no-ansi -j 6 --filter mml_slot
(cd formal && lake build Flurry.Slot)
```
