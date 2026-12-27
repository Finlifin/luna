# Proposal 0014 — Matching μ-Logic 编译期证明框架

2026-12-20 · **已批准进入阶段 A（纯用户态库独立重放内核与参考检查器）** · 面向普通用户态 Flurry 包（[packages/mml](../../packages/mml/README.md)）的编译期与运行期证明检查框架，无编译器改动、无 sysroot 特权。本文提出架构和验收条件，尚未变更语言规范。

**提议**　在 Flurry 中用普通编译期函数定义形式语言、操作语义和证明策略。将一次证明构造的结果编译成有限的推导指令，由独立的小内核执行。执行完成时，内核应能回答“在这些前提下，是否确实推出了指定命题”。对于程序验证，由编译器另行核对命题、前提和实例是否对应本次交付。

**复审决定**　冻结第 1 轮修订的职责与可信边界。阶段 A 实现全局正片段的独立重放与离线参考检查器。V3 的翻译假设及后续验收条件保持显式，批准范围不含 B–D 的交付。第 8 节保留 R1–R6 的决策依据。

## 1. 从一条能执行的证明开始

设 $T$ 是一组故障状态，$\operatorname{Pre}(X)$ 是能一步进入 $X$ 的状态集合。取候选上界 $I$。下面是一个带两个前提的定理。

$$
T \subseteq I,\quad \operatorname{Pre}(I) \subseteq I
\quad\vdash\quad
\bigl(\mu X.\,T\cup\operatorname{Pre}(X)\bigr) \subseteq I
$$

左侧两个前提说明 $I$ 包含故障状态，并且对前驱封闭。因此，任何能在有限步内走到故障的状态都属于 $I$。再证明入口与 $I$ 不相交，才能排除从入口触发故障的执行。

下面节选自[可执行原型](../../tmp/mml-design/demo.fl)。函数构造一棵含集合变量的模式，外层 μ 绑定由 `Goal` 提供。`prove_reach` 从前提中寻找匹配项并构造证据，`require_proof` 在编译期检查证据。

```flurry
pure comptime fn reaches(seed: Pattern) -> Pattern {
    join(seed, prev([Op.bound]))
}
```

```flurry
let target = atom(0u32);
let region = atom(1u32);
let goal = Goal { body: reaches(target), upper: region };
let facts: meta.List<Inclusion> = [
    Inclusion { lhs: prev(region), rhs: region },
    Inclusion { lhs: target, rhs: region },
];
let code = prove_reach(target, region, facts);
require_proof(goal, facts, code);
```

**为什么不能让证明程序自行声明验证成功？** 取两个状态，唯一的边为 $0\to1$，入口为 0，令 $T=I=\{1\}$。此时 $\operatorname{Pre}(I)=\{0\}$，第二个数学前提为假。把它列入前提表，仍能合法推出上面的条件定理。真实程序却一步就能走到故障。即使换成全集作为上界让两个前提都成立，入口分离仍会失败。

由此得到两条独立要求。内核必须核验逻辑推导，编译器必须掌握任务的来源和全部待证前提。两者可以在同一次编译中完成。

## 2. 两类使用者与三种权限

| 使用场景 | 谁提供命题与前提 | 成功意味着什么 |
|---|---|---|
| 数学库、领域理论、独立证明 | 作者选择签名、理论与命题 | 可以公布带完整依赖的条件定理 $\Gamma\vdash\varphi$ |
| `verified` 程序 | 编译器从具体实例及规格生成任务，策略只能读取 | 该实例的一项指定义务已获证明，交付仍须检查全部依赖 |

Flurry 代码可以**提出证据**。内核可以**认可推导**。签发任务的编译器可以**解除义务**。三者的数据接口拟定如下，名称只表达职责。

```text
construct(read_only_task, strategy) -> candidate
replay(authoritative_task, candidate) -> CheckedJudgment
discharge(instance, required_tasks, checked_judgments) -> delivery_decision
```

- 证明策略可以使用编译期循环、模式匹配、宏、反射和已获准的外部工具。返回值、抛出的诊断、缓存中的成功标记、求解器的回答都不能直接解除义务。
- 理论可引入符号、定义、假设与已证引理。普通定义有可检查的展开，递归定义须有合法的不动点解释或其他已证依据。未经证明的重写规则保留为假设。独立理论即使有矛盾，其结论也不得越过理论边界进入程序证明。
- 程序任务只允许确定版本的基础理论、明示的外部信任前提、当前作用域内的局部条件及已核验的依赖。局部条件只在对应的状态和路径上使用。跨理论复用须验证符号映射、所用前提及其实例化。局部假设离开作用域前必须消解，或保留在导出判断中并由使用者兑现。

## 3. 编译期 DSL 与内核

### 3.1 用户写什么

建议把模式、理论和推导组合子放入普通 Flurry 包。模式描述集合，证明对象保存候选推导。证明策略可自由组合这些值。首版复用 [comptime 函数](../functions/comptime_fn.md)和普通模块系统，后续可用[构造宏](../macro/construction-macro.md)提供数学记法。

以下为拟议 API。与第 1 节原型相比，绑定和行号由库管理。`Pattern.mu` 给闭包一个新鲜的集合变量，`either` 表示并，`prev` 构造前驱模式。`Proof.merge` 和 `Proof.park` 组合推导，导出时再为共享节点编号。

```flurry
comptime fn reaches(seed: Pattern) -> Pattern {
    Pattern.mu() do |x| seed.either(x.pattern().prev())
}

comptime fn prove_reaches(seed: Pattern, region: Pattern, base: Proof, step: Proof) -> Proof {
    base.merge(step).park(reaches(seed), region)
}
```

[verification 内置包](../../library/verification/README.md)在 sysroot 依赖顺序中先于 `meta`。原型依赖 `meta.List`，直接放入该包会产生反向依赖。拟把高层 DSL、OSL 理论和策略放在显式导入的普通包内，需要编译器支持的原语才进入既有集中绑定层。六个内置包、默认 prelude 和 luna 单二进制边界保持不变。

构造层为每次绑定分配新鲜的作用域身份。闭包可以把占位符保存到外层变量，因此闭合时和之后每次引用时都要检查它的创建作用域仍有效且在当前祖先链中。允许内层引用外层，拒绝将已结束的绑定带入同深度的兄弟作用域。闭合后的值只含绑定语法。内核独立检查反序列化后的索引、深度和 sort。

### 3.2 内核检查什么

首个可独立重放的片段取单一状态域、零元符号、存在前驱、并集和一个外层最小不动点。模式解释为状态集合。开放的函数体 $F$ 只允许出现这一个集合变量，前提与上界均封闭。这里的包含式对整个状态域成立，所有前提都是全局前提。并集和存在前驱保持单调性，因此 $F$ 单调。第 1 节的推导可写成以下 S-expression。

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

| 指令 | 执行条件 | 结果 |
|---|---|---|
| `fact i` | i 指向任务允许的前提 | 复制该判断及其依赖 |
| `refl p` | p 是合法封闭模式 | $p\subseteq p$ |
| `merge i j` | 先前两行分别为 $A\subseteq I$ 与 $B\subseteq I$，上界结构相同 | $A\cup B\subseteq I$，合并依赖 |
| `park i` | 对指定目标 $\mu X.F(X)\subseteq I$，先前第 i 行恰为 $F(I)\subseteq I$ | 按最小不动点归纳关闭目标，要求指令流结束 |

例中第 0 行取得 $T\subseteq I$，第 1 行取得 $\operatorname{Pre}(I)\subseteq I$。第 2 行把两者合并。最后一条指令由检查器亲自代入 $I$，与第 2 行比较。不需要枚举状态，也不需要运行被证明的程序。

无前提的对照例为 $(\mu X.\,T\cup X)\subseteq T$。依次执行 `refl T`、`merge 0 0`、`park 1` 即可。这里复用了同一行判断，不依赖外部事实。

这四条指令只覆盖示例片段。扩展依据为 [Chen 与 Roșu 的 Matching μ-Logic，第 IV 节与图 1](https://fsl.cs.illinois.edu/publications/chen-rosu-2019-lics.pdf)。完整系统需要逐组审查命题推理、量词、符号上下文、集合替换和不动点规则。有效性没有通用的完备自动证明保证。

阶段 A 直接核验四条指令。阶段 B 拟保留全局前提引用和 Knaster–Tarski 归纳，将 `refl`、`merge` 编译成命题推理与 Modus Ponens 的派生推导。以同一组引理比较可信代码规模、重放步数和字节数。若保留专用快捷规则，须单独论证健全性并给出收益。

### 3.3 全局有效性与局部假设

拟采用两层判断 $\Gamma;\Delta\vdash\varphi$。在满足 $\Gamma$ 的每个模型和每个赋值下，只要当前状态匹配 $\Delta$ 中全部模式，就须匹配 $\varphi$。$\Gamma$ 中每条公理对所有赋值均解释为相应 sort 的全集。$\Delta$ 记录当前状态的路径条件、局部假设和作用域，不能直接加入 $\Gamma$。阶段 A 只接受 $\Delta=\varnothing$。

| 推理 | 可用的上下文 |
|---|---|
| 局部命题推理与假设消解 | 只在同一状态和作用域中使用局部事实。由 $\Gamma;\Delta,H\vdash P$ 得 $\Gamma;\Delta\vdash H\to P$ |
| Framing、`park`、集合变量替换 | 输入行须已在空局部上下文下导出，并满足各自的替换、正性和变量侧条件。不能删除输入行的局部依赖后重新标记为全局 |
| 在局部使用全局引理 | 可弱化到局部上下文。转回全局时必须给出不依赖局部事实的推导，或消解全部局部条件并保留所得蕴含式 |

取唯一边 $0\to1$，令 $P=\{1\}$、$Q=\varnothing$。在状态 0，$P\to Q$ 为真，但 $\operatorname{Pre}(P)\to\operatorname{Pre}(Q)$ 为假。这排除了把局部蕴含直接提升到符号上下文的做法。同一模型也能检验 `park`。取 $F(X)=P\cup\operatorname{Pre}(X)$、$I=\varnothing$。在 0 处 $F(I)\to I$ 为真，但 $\mu X.F(X)$ 包含 0，故归纳结论在 0 处为假。在局部假设 $X$ 下得到 $X$，不能用集合替换将结论改成 $\neg X$ 而保留原假设。

引入定义性符号及其公理后，$\lfloor H\rfloor=\neg\lceil\neg H\rceil$ 表达当前赋值下 $H$ 在全域成立。**从单个状态上的事实 $H$ 推不出 $\lfloor H\rfloor$。** [原论文的定义 6、图 1 与定理 14](https://fsl.cs.illinois.edu/publications/chen-rosu-2019-lics.pdf#page=4) 区分了全局有效性和普通蕴含。定理 14 针对带定义性公理的基础演算及封闭前提。扩展到含 μ 的规则集前，须另证相应的消解规则。首期保留显式上下文。

阶段 B 的首版约定全局前提一律封闭。理论参数由签名中的零元符号表示，不留自由变量。集合替换和量词泛化均不得改变前提中的固定参数，泛化另须检查未消解假设的自由变量。若以后允许开放前提，必须先定义并检查对实际使用前提的变量侧条件。

### 3.4 重放结果、共享与跨包定理

1. **绑定与替换。** 元素变量和集合变量分别编号，携带 sort。构造闭包只生成语法。闭合时可用 de Bruijn 索引表示绑定，内核独立检查作用域、元数与 sort。替换须避免捕获。任意集合模式不能直接替换要求单元素的变量。
2. **单调性。** 缩写展开后逐个检查 μ 所绑定变量的极性。否定翻转极性。应拒绝 $\mu X.\neg X$ 和 $\mu X.\mu Y.\neg X$，接受 $\mu X.\neg\neg X$。开放子树在不同绑定环境中的检查结果不能仅按节点编号复用。
3. **推导闭合。** 每一行只能引用更早的行和当前允许的上下文。证书不能自行增加公理或执行宿主回调。最终结论必须与外部指定的根目标相符。候选证书只带任务引用，实际任务由消费者取得。
4. **确定性与资源界限。** 检查版本、边界、引用、深度、替换工作量和结束位置。拒绝未知指令、截断和尾随数据。共享节点可复用，但执行器须保留仍有引用的行。预算耗尽报告未完成。只在有已核验反例时报告命题被否证。

阶段 A 起，模式和推导用拓扑有序的 DAG 表示。若 $D_{i+1}=D_i\lor D_i$，深度 $d$ 只需 $d+1$ 个模式节点，按树展开却有 $2^d$ 个叶子。替换按 `(node_id, env_id)` 记忆化，环境含绑定深度、变量类别和替换映射。比较按两侧节点与环境对记忆化，极性检查还需区分正负位置，判断复用还须核对局部上下文。节点身份仅在当前检查会话有效。对不同环境、生成节点、比较工作和内存分别计量，不能从输入 DAG 很小推断检查用量必然很小。

```text
CheckedJudgment = (canonical_task, conclusion, used_assumptions, used_theorems)
TheoremArtifact = (format_version, canonical_task, certificate, used_dependencies)
```

`replay` 在内核中重建 `CheckedJudgment`。从结论行反向取得实际使用的前提和定理，合并父行依赖，扣除按规则消解的局部假设。未引用的行不计入。按身份和实例化记录直接引理引用，并追溯其传递前提。这是推导实际引用集合，无需求解逻辑上最小前提集。交付检查逐项核对依赖，要求根判断无未消解的局部假设。

跨包只导出版本化的 `TheoremArtifact`，拟存入 `.flimg` 独立证书节或同格式缓存。导出前将所需局部条件变成显式蕴含。消费者从自身导入环境取得允许的签名、理论及前提，检查符号映射和实例化，重放证书及依赖，核对声明的依赖集合。缺失证据、伪造依赖、未授权公理或循环引用均不能直接获证。递归组按 §5.1 整体验证。[pure 承诺](../comptime/purity-and-normal-form.md)、私有构造器和跨包传入的 `CheckedJudgment` 值都不能代替本地重放。

## 4. 可信基与方案选择

| 版本 | 得到的能力 | 仍然依赖什么 | 建议 |
|---|---|---|---|
| V1 在线定理句柄 | 每次调用都可立即诊断 | 会话、VM 值和缓存恢复对身份与作用域的维护 | 保留交互体验 |
| V2 独立证书重放 | 消费者不执行证明策略即可核验判断 | 内核实现、所采用的逻辑与前提 | 先实现并单独验收 |
| V3 编译器确定任务 | 将判断绑定到实际程序并控制交付 | 额外信任实例枚举、IIR 到验证条件的翻译及交付检查 | 首个程序验证目标 |
| V4 在逻辑中解释 IIR | 可用通用定理核验生成验证条件的过程 | 仍依赖程序编码、操作语义与实际执行的对应 | 先对封闭片段比较成本 |

**内核的可信范围。** 解码、作用域、替换、规则检查、上下文与结论比较都属于逻辑可信基。策略、宏、求解器和证书生成器可以产生错误数据，检查器须能独立拒绝。检查器完全作为普通用户态 Flurry 库包（[packages/mml](../../packages/mml/README.md)）实现，不进入 sysroot 也不修改编译器；既可在编译期（`comptime`）静态门禁证明，也可编译为原生代码独立消费冻结字节流。其编译与执行环境仍是实现层依赖。同进程模块划分无法隔离任意内存破坏，若要求抵御这种故障，需另行设计隔离和独立复核路径。

**程序保证的范围。** V3 必须披露翻译正确性假设。若翻译器从控制流中漏掉一条故障边，正确的内核仍可能证明错误的模型。V4 将根目标固定为“这份程序编码在给定语义和布局下满足这份契约”，将验证条件生成关系及其正确性定理放进逻辑，逐实例检查推导。若编码本身漏边，仍需从原始冻结 IIR 检出差异。两版都不能据此宣称机器码已获证明。

### 4.1 策略挂载与后置求值

独立数学证明可在普通 comptime 调用中完成。程序验证另设**冻结 host IIR 后的单向求值步骤**。在 elaboration 期间解析策略声明、检查签名并保存引用。实例完成并登记任务之后才调用策略。输入限于只读任务投影及已声明的引理、提示和布局，输出限于候选证书与诊断。禁止回写类型、布局、实例选择、契约、IR 和代码生成配置，禁止通过反射重新启动当前实例的 elaboration。失败只影响证明与交付，不触发另一轮语义选择。

拟在 `verified fn` 上用 `^attrs.verification.strategy(my_proofs.solve)` 选择编译期函数，函数接收一个冻结任务视图，返回候选证书或证明错误。函数级选择优先于包级构建配置中的默认策略，未指定时尝试内置策略或重放已有证据。同一层的冲突选择报错。引理经普通模块显式导入，`asserts`、`invariant`、`decreases` 和折叠提示按源码位置交付。更换策略不得移除这些语义义务。这里的属性及配置是拟议接口，[attrs](../../library/attrs/README.md) 尚未提供该模块。

按 [Proposal 0002](0002-meta-runtime-invoke-and-layered-execution.md) 区分三类输入。

| 层级 | 用途与权限 |
|---|---|
| Tier 0 | 声明式规则与静态证据，检查时不执行外部代码 |
| Tier 1 | 扩展策略的重计算默认经 `meta.runtime.invoke` 进入 WASM 沙箱。禁用 WASI I/O，限制燃料、内存和返回长度 |
| Tier 2 | 工程显式列入白名单的外部子进程，例如独立求解器。执行授权不授予逻辑公理权限 |

跨边界只复制版本化的平坦数据，禁止传递宿主指针。宿主负责核对返回长度、解码和重放。沙箱不可用、超限或异常退出时，不得静默改为宿主原生调用。普通 comptime 包装层和 WASM 策略体的执行隔离须分开报告。阶段 A 同步建立离线参考检查器，供 CI 和高保障构建以同一份任务、证书比较结论和实际依赖。该参考实现不能替代对任务来源的检查。

## 5. 具体 host IIR 的验证与交付

记 $U$ 为具体程序，$C$ 为契约，$A$ 为允许的外部前提，$G(U,C)$ 为编译器签发的全部根命题。V3 依赖翻译器保证以下蕴含，V4 要求对支持的片段提供相应证明。

$$
\left(\forall g\in G(U,C).\ A\models g\right)
\Longrightarrow A\models\operatorname{Satisfies}(U,C)
$$

即使内核正确地检查了每个 $g$，漏发任务仍可能使这个蕴含失效。验收时须单独检查任务生成的覆盖范围。

### 5.1 任务产生与完成

1. **保留前置检查。** PTC 只处理类型命题。`safe` 沿用自己的自动检查及预算。[compiler-neo 的 BodyIR 验证](../../compiler-neo/verify/src/pipeline.fl)和[摘要](../../compiler-neo/fcu/src/verify_summary.fl)仍承担泛型阶段职责。公开调用只读取获准公开的契约。
2. **冻结实例和规格。** 在具体 host IIR 通过结构检查后、[IIR 优化](../../compiler-neo/iir/src/pipeline.fl)前冻结输入。[IirUnit](../../compiler-neo/iir/src/unit.fl) 已有 `verified_hash`、运行时检查与 `instance_drops`，尚无完整实例化规格附表。阶段 C 先从 elaboration 与降码保留只读附表，按逻辑实例和稳定程序点关联 `requires`、`ensures`、`outcomes`、`asserts`、`assumes`、`invariant`、`decreases`、`'unfold`、`'fold`、`:label` 和来源位置。核对原始子句与实例化后义务的对应，缺失或悬空时保持未完成。运行时输入保留为符号。
3. **先登记交付闭包。** 从主入口、库导出和选定测试入口按逻辑实例追踪下表的边。`IirUnit.callees` 保存物理键，不能单独据此枚举。每个可达 `verified` 实例都要登记根目标。无法封闭的目标集合须有获准的外部契约及其履约依据，否则阻断交付。策略不能删掉失败分支、另选契约或通过空返回逃避任务。任务登记后才按 §4.1 调用策略。
4. **按义务处理递归。** 在实例图上计算强连通分量（SCC）。只对满足可容许性条件的安全或部分正确性上界允许使用组内共归纳假设。存在性、终止和成本按下文分别处理。禁止将待证结论直接作为公理。全部成员、全部义务和侧条件通过后整组原子发布。
5. **交付。** `safe` 调用 `verified` 时保留入口检查和被调实现的证明依赖。缺证、超预算、搜索失败或求解未知均不能满足静态证明要求。只有语言已授权的受检前提才能走相应运行时路径。诊断关联实例、规格标签、来源位置、所缺前提和首条无效指令。

| 依赖来源 | 必须追踪的目标 |
|---|---|
| `call_direct`、`fn_ref`、`closure`、`call_indirect` | 直接被调者、可能被调用或逃逸的函数值、闭包体及其候选目标 |
| `dyn_cast`、`dyn_call` | 具体虚表项、可达实现和动态析构入口 |
| `cleanup_scope`、`drop_call`、`drop_call_ptr`、`drop_trait_object` | 所有适用出口的清理计划、析构胶水与实际方法 |
| `effect_using` 及 direct passing | 已选提供者、主体、回调和清理依赖 |

**发现依赖与具备执行语义是两个条件。** 阶段 C 的 V3 翻译器须对 [RawIirOp](../../compiler-neo/iir/src/unit.fl) 逐项声明支持范围。首个两出口用例拟从 `unit`、`lit_bool`、`lit_u64`、`local`、`block`、`let_local`、`if_op`、`return_op`、`read_ptr`、`write_ptr`、`error_wrap`、`cleanup_scope` 和已解析的 `drop_call` 开始。入选指令仍需检查具体载荷、类型、布局及出口。未建模的 `intrinsic_op`、`effect_handle`、`effect_resume`、未支持的动态调用及新增未知操作一律未完成，即使已找到所有目标。不得将其翻译成无效果步骤。

**递归反例。** 设 `spin()` 只调用自身。在允许发散的抽象语义中，假设它没有有限终态。此时 `must (result == 42)` 空真，`may` 和 `atom` 均假。若把整个自身契约作为递归假设，就能虚构返回 42 的见证。该例仅说明结果模态，实际栈耗尽或中止仍需建模。

- 对 `must` 的递归上界，须给出单调且可容许的递归规则，证明初始近似、递推保持和极限闭合，或等价的有守卫共归纳论证。空终态不免除故障安全与进展义务。
- 对 `may`、`atom` 的非空部分和紧确成本见证，须给出实际有限见证，或对**所依赖的递归见证调用**给出 SCC 级良基度量并验证严格下降。可用 `decreases` 提供度量。不能从无下降的循环假设中提取见证。某条有限路径存在不要求其他所有路径也终止。
- `terminates` 和覆盖所有执行的有限总成本保证须对所有相关递归路径证明良基下降或等价的有限性论证。仅约束已有终态轨迹的 [budget](../../formal/Flurry/Cost.lean) 属于全称上界，不能由此推出终止。`WorstCase` 还要求每个规模存在符合前提的入口和达到上界的实际观察。

### 5.2 任务身份与缓存

逻辑任务的规范结构拟定如下，磁盘编码另定。

```text
subject   = package and declaration, type and value arguments, runtime identities and substitutions
target    = TargetSpec, effective ABI, layout, enabled target features
semantics = frozen IIR, instantiated specification, assumptions, InstanceDrop, selected impls,
            callee contracts, semantics version
context   = signature, theory versions, permitted premises, dependency judgments
request   = subject, target, semantics, context, expected root, rule version
```

[TargetSpec](../../compiler-neo/base/src/effects.fl) 当前含架构、操作系统、环境、对象格式、字节序和指针位宽。完整目标还须另计有效 ABI、布局及 `target_feature`。[InstanceDrop](../../compiler-neo/iir/src/lower_drop.fl) 中的指令、方法、接收类型和实参须按实例规范化，不能持久化局部池编号。保留 `quote` 依赖身份、相等关系和替换，允许无语义变化的绑定改名。

[PhysicalCodegenKey](../../compiler-neo/iir/src/keys.fl) 已通过 [EnvAbiKind](../../compiler-neo/iir/src/keys.fl) 的[分类逻辑](../../compiler-neo/iir/src/mono.fl) 区分无需交付环境的 `empty_env` 与需要指针槽的 `pointer_slots`。默认分配器和静态自定义分配器都可以没有物理环境槽，二者的逻辑身份与错误行仍须分别检查。行为差异见 [std.mem](../../library/std/mem/allocator.fl)。检验缓存隔离时应固定同一声明、擦除 ABI、环境类别和分派摘要，改变两个 `pointer_slots` 实例中对契约有意义的自定义分配器身份或依赖关系。即使物理键相同，逻辑任务也要区分。对允许共享物理实现但类型不变量不同的实例同理。不能只凭同为 `pointer_slots` 断言物理键相同。

缓存保存可重放的候选证书。消费者重新构造当前任务，摘要只用于查找，最终核对规范结构及依赖。改变目标特征、清理计划、调用契约或前提须重建任务。策略实现变化只影响构造缓存，仍可在相同任务上重放原有证书。旧成功标记永远不能单独解除义务。

## 6. 与现行语义和相邻提案的关系

### 6.1 OSL 与 Proposal 0012

沿用[安全等级](../program-verification/safety.md)、[契约](../resource-management/contracts-and-verification.md)与[程序验证构想](../program-verification/design-vision.md)中的具体 host IIR 和 OSL 语义。MmL 提供表达和检验这些规则的候选基础。将 OSL 编码进 MmL 所需的语义对应尚待证明。

首期选用**入口索引的模态编码**。固定程序 $c$ 和入口快照 $h$，用 $R_c(h,o)$ 表示可经有限执行产生观察 $o$，观察含出口、出口堆和有序事件。在相同入口解释以下三个缩写。

$$
\begin{aligned}
\operatorname{must}_h(q)&\equiv\forall o.\ R_c(h,o)\to q(o)\\
\operatorname{may}_h(q)&\equiv\exists o.\ R_c(h,o)\land q(o)\\
\operatorname{atom}_h(q)&\equiv\operatorname{must}_h(q)\land\operatorname{may}_h(q)
\end{aligned}
$$

这里的模态沿到达终态观察的关系解释，与 §3.3 的全域有效性不同。首期只接纳已证明等价的结果断言片段，暂不为任意结果集合增加幂集或概括公理。

- **默认覆盖。** 正常返回、可选缺失及允许的错误出口默认要求所有实际观察满足相应后置条件。按 [Logic.lean](../../formal/Flurry/Logic.lean) 的 `within (casesAt ...)`，`outcomes case` 用同一入口选择首个匹配的效果上界，逐事件检查，包含清理事件。它不会自动产生两个存在性见证。[Proposal 0012](0012-ho-dosl-nir-verification.md) 的结果分解简写需按此区分。例如容量足够且无需分配时，允许返回 `AllocErr` 并不要求该入口存在分配失败路径。
- **显式见证。** 只有规格要求可达、非空或紧确性时，才生成相应的见证义务。[vc_split](../../formal/Flurry/VC.lean) 对两个 `atom` 的分解在同一入口要求安全、全称覆盖及各自的可达见证。见证允许重叠。一般结果分裂尚须另证编码，不能无条件套用该特例。
- **空间权限。** 依据已兑现的 `separated`、经布局证明不重叠的区间、已证独立的局部槽位或新分配且未共享的独占块，核对足迹、代际和权限能否组成合法资源分解。普通指针允许顺序别名。两个指针形参不足以推出分离，独占一块也不能单独证明另一视图不指向它。Frame Rule 还要求安全、局部性和帧保持证明。共享一条逻辑推导不能复制仿射资源。

正常返回、缺失、错误返回、验证失败、非法访问和中止要分别建模。区分行为上界、事件顺序、资源交付及失败保持。有限终态的全称命题无法排除卡死或无限执行，故障可达性、进展和终止须各自说明。效应范围沿用现行 direct passing 与受检前提边界。

### 6.2 Proposal 0013 与变换证据

[Proposal 0013](0013-pipeline-projection-and-native-compilation-stack.md) 对 `verified` 函数的后续变换提出核验要求。本文的初始根目标只覆盖优化前实例。若要把保证延伸到变换后，须绑定源与目标程序、适用前提、目标特征及所保留的观察关系，并证明变换满足该关系。

现有 [ProofCert](../../compiler-neo/egraph/src/proof_cert.fl) 记录规则、求解器、摘要等信息。仅有这些字段不能在 MmL 内重建推导。可选方案为提供可重放的证明翻译，或将专用判定器及其适用域列入额外可信基。两种路径须分别报告，不能由一个通用的“已验证”标志隐去差异。

建议交付报告将 `source_iir_proof`（如 `MmLReplayed`）与逐变换的 `backend_transform_trust` 分栏。后者区分没有应用该变换、依赖具名专用判定器、已重放精化推导。基准降码自身的信任依赖另列。对 `verified` 实例，未通过适用检查的可选重写不得应用，必需变换缺少所需依据则阻止相应保证的交付。

接入前须让消费者从实际变换重建规范化的左右项、前提、适用域、目标环境、所保留的观察及求解器版本和参数，逐项对照证据。校验记录自身摘要不足以确认它适用于当前变换。若采用专用判定器，按授权范围重新核验。优先为纯结构变换生成可重放证明，再评估外部求解器轨迹的翻译成本。

## 7. 证据与分阶段验收

**阶段 A 与 B 纯库级实现。** [packages/mml](../../packages/mml/README.md) 作为无 sysroot 特权、无编译器改动的普通用户态 Flurry 包，同时提供：（1）线格式 v1 全局正片段的运行期独立重放（支持运行时依赖 `Allocator` 与 `DecideAllocErr`）及离线 Python 参考对拍；（2）单状态域类型化演算与同签名定理导入检查；（3）纯编译期无指针作用域构造器 `CtTheory`（自动计算 de Bruijn 索引并拒绝兄弟作用域绑定逃逸）与编译期证明门禁 `require_derived` / `require_replayed_v1`。

**阶段 C–D 离线语义与用户态模型实验。** 两出口单槽程序在 [packages/mml 用户态测试](../../packages/mml/src/deduction_tests.fl) 中作为纯领域理论建模，不侵入编译器驱动；[D 的 Lean 对照](../../formal/README.md#proposal-0014-阶段-d--两出口单槽片段) 在共享后序程序 `formal/slot-v1.sexp` 上形式化比较 V3 与 V4 的信任边界、故障注入及重放成本。实验不改变复审批准范围，也不代表编译器侧 host IIR 任务签发（§5）或 R1–R6 全量完成。

**早期原型实验。** [原型及脚本](../../tmp/mml-design/README.md) 位于提交 `5630a419`。在仓库根目录使用已有 Stage-0 luna 和真实 sysroot 复现。

```sh
python3 -B tmp/mml-design/verify.py
```

原型在同一 comptime VM 中检查了一个条件定理和一个无前提定理。13 个改动后的输入均按预期被拒绝。同时更换目标和相应前提后，同一组指令能证明另一个条件定理。独立枚举的 256 种两状态组合中，112 种满足归纳前提，32 种同时满足入口分离。详见[实验记录](../../tmp/mml-design/evidence.md)。有限枚举无法证明内核实现健全。此实验尚未具备独立重放、通用 MmL 演算或真实程序交付能力。

| 阶段 | 应能独立验收的结果 | 必须拒绝或识别的情况 |
|---|---|---|
| A · 独立重放 | 不加载策略和 comptime VM，消费任务与证书，重建第 3.2 节两类判断 | 越界引用、篡改前提、换目标、截断、尾随数据、资源耗尽 |
| B · 可扩展逻辑 | 固定受支持的规则清单及其侧条件，给出相对模型的健全性论证，再用 Flurry 派生引理 | 变量捕获、负递归、混淆两种变量、局部假设泄漏、跨理论偷用公理 |
| C · 实例交付 | 用有两个出口的具体函数，成功时写一个授权槽，失败时保持旧值和代际。逐入口与有限参考语义对照，验证调用方交付行为 | 漏错误出口、失败时多写、重复清理、错误复用分配器身份、递归自证、缺少依赖证书 |
| D · 缩小可信基 | 同一封闭 IIR 片段比较 V3 与 V4，公开假设、证书大小、检查步数、峰值内存和耗时 | 分别注入程序编码漏边与验证条件漏边，指出两版各能检出哪一类 |

复审时用下列对照区分设计选择。这些是后续验收要求，未计入上面的原型实测。

| 编号 | 输入与预期 |
|---|---|
| R1 | 用 §3.3 的两态模型拒绝局部 Framing。分别拒绝从未消解的局部假设执行 `park` 与集合替换。检查嵌套负极性、元素变量多值替换、兄弟绑定逃逸和共享 DAG 的重放用量 |
| R2 | 注入策略超限、畸形返回、译码遗漏错误边或清理边。前两项不得产生判断，后两项应由覆盖检查或与 [Lean 有限语义](../../formal/Flurry/Semantics.lean) 的逐入口对照检出。区分自动拒绝与仅在对照中发现 |
| R3 | 包 A 导出条件定理，包 B 换同名符号、增加矛盾公理或伪造依赖，包 C 拒绝将它用于原任务。只改变策略而保持判断与证据有效时允许重放 |
| R4 | 容量足够时不要求错误见证。两个允许别名的指针不能无依据套用 Frame Rule。拒绝 `spin` 用自身产生见证，同时允许独立的有限见证与另一条发散路径共存 |
| R5 | 仅经函数值、虚表或析构到达的未证明实例仍阻断交付。同物理键不同逻辑身份、改变后置条件、目标特征或清理计划时，旧成功标记均无效 |
| R6 | 对同一函数分别禁用与启用后验重写，比较分栏报告。更换左右项、前提或目标特征后，即使重新计算记录摘要，旧证据仍不得用于新变换 |

A 到 C 是推荐的首期路线。D 目前只有单槽片段的 Lean 实测，尚无编译器性能结论。本文不引入新的语法关键字、函数 ABI、内置包或独立 CLI。

## 8. 多方审查问题

下列编号与第 7 节对照验收对应。复审通过了阶段 A 的设计边界，后续阶段仍须独立验收。

| 编号 | 待决问题 | 提案倾向 |
|---|---|---|
| R1 · 逻辑 | 四条片段指令哪些应保留在长期内核，哪些可从更小的演算派生？ | A 直接检查四条，B 优先派生 `refl`、`merge` |
| R2 · 可信边界 | 首期能否接受 V3 的翻译正确性假设？是否要求独立进程或第二实现复核？ | V3 限定支持集，扩展策略沿用 0002，另做离线复核 |
| R3 · 语言与库 | 普通编译期函数是否足以表达带绑定的理论？跨包引理如何携带上下文？ | 显式挂载，导出版本化任务与证书，由消费方重放 |
| R4 · 资源与结果 | 0012 中每类效果分支何时只需覆盖，何时须给出可达见证？哪些事实支持分离和局部推理？ | 入口索引模态，默认覆盖，显式要求才生成见证 |
| R5 · 编译与交付 | 如何独立发现缺失实例、遗漏出口和递归依赖？哪些输入改变需重建任务？ | 规格附表与实例闭包分别验收，按模态处理递归 |
| R6 · 后端 | 0013 的专用变换证据应翻译成 MmL 推导，还是单列可信判定器？ | 分栏披露，专用判定器绑定实际变换，再逐步翻译 |
