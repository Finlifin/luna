# 从 Flurry 函数到四条检查指令

## 谁执行什么

用户编写两种普通函数。一种构造模式，例如 `reaches(seed)`。另一种观察模式和前提，产生证据，例如 `prove_reach(seed, region, facts)`。策略可以失败、浪费时间或给出错误证据。内核只接收不可变的数据，重新构造结论。一次成功的策略调用没有签发定理的权限。

[demo.fl](demo.fl) 让两段程序都在同一个现有 VM 中执行，便于试用接口。独立实现时，编译器把证据复制到检查器自己的存储，按固定格式解码。检查器也可以用 Flurry 编写，编译为 luna 内的独立模块，运行时不加载策略或调用 comptime VM。要宣称 VM 故障不能篡改检查结果，还需保证检查器输入、状态和交付路径的隔离。仅拆模块不能抵御同进程任意内存破坏。

## 已运行的正片段

用单一非空状态域 C。模式解释为 C 的子集。`atom(i)` 是签名里一个零元符号，其解释可为任意集合。`prev` 是沿同一转移关系取存在前驱，`join` 表示并。唯一的集合变量 `bound` 由目标最外层 μ 绑定。

```text
Closed   ::= atom(i) | prev(Closed) | join(Closed, Closed)
Body     ::= atom(i) | bound | prev(Body) | join(Body, Body)
Fact     ::= Closed ⊆ Closed
Goal     ::= μX.Body ⊆ Closed
Judgment ::= Fact* ⊢ Goal
```

每个模式存为后缀序列。`valid` 从零高度开始，每个叶子压入一个模式，前驱需要一个操作数，并集需要两个。结束时恰有一棵树。前提和上界必须封闭。`plug` 逐个把 `bound` 替换成上界，语法里没有内层绑定，因而没有捕获。此片段中两种构造均单调，结构归纳保证 Body 对 X 单调。

| 指令 | 内核取得的前提 | 产生的结果 |
|---|---|---|
| `fact i` | i 在任务给定的前提表内 | 逐字取第 i 个包含式 |
| `refl p` | p 是封闭模式 | p ⊆ p |
| `merge i j` | 较早的两行分别为 A ⊆ I 和 B ⊆ I，右侧结构相同 | A ∪ B ⊆ I |
| `park i` | 目标为 μX.F(X) ⊆ I，第 i 行恰为 F(I) ⊆ I | 关闭该目标，要求指令流结束 |

四条是本片段的选择。完整 MmL 的原始规则见 [Chen 与 Roșu，LICS 2019，图 1 和第 IV 节](https://fsl.cs.illinois.edu/publications/chen-rosu-2019-lics.pdf)。这里使用的是集合包含的语义解释。对每一行做归纳，前提引用、自反与并集消去保持包含，最后由单调函数的最小不动点小于等于每个前不动点得出目标。这个论证依赖给定的前提在模型中成立。它没有机器验证 Flurry 实现本身。

### 单步看结果

```lisp
(task
  (facts (subset (prev I) I) (subset T I))
  (goal (subset (mu (join T (prev (set 0)))) I)))
(proof
  (fact 1)
  (fact 0)
  (merge 0 1)
  (park 2))
```

| 执行后 | 新判断 |
|---|---|
| 第 0 行 | T ⊆ I |
| 第 1 行 | Pre(I) ⊆ I |
| 第 2 行 | T ∪ Pre(I) ⊆ I |
| 关闭 | μX.(T ∪ Pre(X)) ⊆ I |

第二个例子没有前提。`refl T` 得到 T ⊆ T，`merge 0 0` 复用同一行得到 T ∪ T ⊆ T，故 μX.(T ∪ X) ⊆ T。复用的是逻辑推导。若 T 描述堆权限，证明复用也不推出资源可以复制。

## 下一版 DSL 的写法

目标是让写理论的人只处理变量和证明，不接触后缀编码、编号、变量提升与指令地址。以下是**拟议接口**，沿用 [Flurry 的 lambda 语法](../../docs/grammar/syntax) 和编译期值引用，未实现。设 `Pattern.mu` 将回调得到的模式封闭，`x.pattern()` 引用当前集合变量，`either`、`prev` 为模式方法。`Proof` 保存候选推导，`merge` 和 `park` 组合证据。

```flurry
comptime fn reaches(seed: Pattern) -> Pattern {
    Pattern.mu() do |x| seed.either(x.pattern().prev())
}

comptime fn prove_reaches(seed: Pattern, region: Pattern, base: Proof, step: Proof) -> Proof {
    base.merge(step).park(reaches(seed), region)
}
```

- `Pattern.mu` 调用构造闭包一次，提供局部新鲜变量。嵌套同名绑定的身份不同。构造器闭合时将绑定身份换成 de Bruijn 索引，离开作用域后泄出的占位符须被拒绝。宿主闭包不进入证书。即使构造器出错，内核仍从头检查。
- 集合变量与元素变量有独立的索引空间和 sort。存在量词绑定元素，μ 绑定集合。集合替换在经过同类绑定时提升索引。不能将可多值的模式任意代入元素变量。内核核对每个符号的元数及输入输出 sort，检查索引在当前深度有绑定。
- 扩展否定后，需要对每个 μ 的自由递归出现检查极性。穿过否定翻转极性，合取和普通匹配逻辑符号保持极性。展开蕴含等缩写后检查。拒绝 μX.¬X 和 μX.μY.¬X，允许 μX.¬¬X。开放子树的合法性依赖绑定环境，不能仅按节点编号缓存。
- `Proof` 可以是共享的推导图。导出时先拓扑排序，将共享节点写一次。执行期间只可引用已经产生的行，禁止策略给推导增加任意公理、回调、分支和跳转。证明搜索允许回溯，检查器没有回溯状态。
- 普通定义编译成已知构造。新理论显式列出签名与前提。声明一条重写规则只给出候选命题，应用它需要已证明的引理或任务允许的假设。支持局部假设时，每个推导节点必须携带上下文并按规则消解，不能把依赖局部假设的结论直接导出。
- 完整逻辑应逐组引入命题规则、量词、符号上下文、集合替换和不动点规则。每组列出新鲜性、自由变量、极性和上下文的副条件。能在现有规则内证明的组合子留在库里。没有义务把每个 DSL 函数做成内核操作码。

## 独立检查器的数据边界

建议从一个顺序读取的格式开始。下面是逻辑布局，尚无二进制 ABI。任务由消费者持有，候选证书只引用该任务。

```text
Task        = schema, signature, approved_theory, assumptions, expected_root
Certificate = format_version, task_reference, pattern_nodes, proof_rows, end
PatternNode = opcode, sort_reference, payload, earlier_children
ProofRow    = rule, earlier_rows, pattern_references, rule_arguments
```

内核只接受已知版本。读入前限制字节、节点、深度和替换工作量，读取时检查计数及索引运算，拒绝截断、未知指令、前向引用和结束后的数据。比较采用规范结构相等，摘要仅用于查找。最终判断必须在允许的上下文中推出，依赖不得超出任务授权。检查器可顺序执行，仍需保存被引用的节点和推导行，不能许诺常量内存。原型使用不可变列表与结构比较，可能反复复制，不能用它估算生产性能。

元数据附表可把推导行映射回 Flurry 函数、规格标签与 IIR 源码位置。诊断最好同时给出预期与实际模式。附表丢失只影响可读性。检查失败、资源耗尽、搜索失败和命题被反例否定分别报告，只有最后一种且反例经过核验时才能宣称命题为假。
