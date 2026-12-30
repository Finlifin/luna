# max-opt 怎样用 Flurry 的上层信息超过 LLVM

2026-12-30。源码定位已对照 dev `4f973364f` 和本地工作区。检索覆盖 2013–2026 年的 PLDI、POPL、OOPSLA、ICFP、CGO、ASPLOS 等会议，按能改变 Flurry 产物的机制筛选。共选 49 篇会议论文，另列两篇领域论文。链接指向原文、出版页或会议摘要。这里记录优化假设和可复核的小实验，不修改语言契约，也没有本版产物的加速数据。

**综合优先做跨调用的状态与值特化，热点优先做按用途生成字节分类和扫描。** 两条线共享一个问题。下游究竟需要哪些值、观察哪些内存、能在哪个出口停止？如果在展开 ABI、标量查表和控制流之前回答这些问题，就有机会消掉整段工作。若只在指令选择时才看到从栈上重读的字段、拆散的条件跳转和通用调用，能挽回的空间就小得多。

最先收集的两份证据是自举与 demo 中按周期排序的重复调用和加载，以及真实 JSON 解码中扫描、数字、分配各占多少时间。下文第 3 节给出跨调用实验，第 4 节可独立复现分类实验，第 6 节给出消融方案，第 7 节按问题索引论文。

## 1. 先确认距离，分开两个目标

[提案 0013](../../../docs/proposal/0013-pipeline-projection-and-native-compilation-stack.md#L21) 用同机、同 ISA 的 LLVM O3 native 作基线。[验收设计 B1/B2](../design/04-hydrate-linker-and-flurry-rt.md#L739) 把热点和综合分开。记每项加速比为 `S = median(T_llvm) / median(T_max)`。1.05 倍和 1.20 倍分别要求相对 LLVM 少用约 4.76% 和 16.67% 的时间。

| 要回答的问题 | 目前能看到的证据 | 下一轮必须补的证据 |
|---|---|---|
| 综合是否达到 1.05 | [脚本](../../tests/bench_phase1/run_phase1_bench.py#L71) 默认只有六项，包含两个扫描工作负载。[历史 P5](../design/06-performance-repair-plan.md#L198) 三个 demo 的耗时比是反方向的 11.29 倍，退休指令为 LLVM 的 13–16 倍。之后已有多轮改动 | 固定 B2 的自举编译、容器、算术、状态机、协程等输入与权重。重测 freight、rollup、relief 作纵向诊断。历史数字不能代表今天，也不能当成 B2 |
| 热点是否达到 1.20 | [脚本取所有选中项的最大值](../../tests/bench_phase1/run_phase1_bench.py#L995)。[json_scan](../../tests/bench_phase1/workloads/json_scan.fl#L151) 是独立 SIMD 扫描器。[utf8_validate](../../tests/bench_phase1/workloads/utf8_validate.fl#L186) 混测多个接口、分类和校验 | 对 0013 指定的 UTF-8、真实 json_kit_neo 分列吞吐、端到端时间和分布。B1 另列 BitVec。逐项显示 1.20 线，公布组内几何均值和最差项，避免任挑最快项代表整组 |
| 收益由谁产生 | [默认驱动](../../tests/bench_phase1/run_phase1_bench.py#L1498) 是 Stage-1 native 对 target/release/luna，两边前端可能不同。Stage-0 [会发出已认证的 noalias](../../../compiler/fcu_iir/src/llvm_emit.rs#L5095)，Neo [也有参数属性和函数属性](../../backend_llvm/src/emit_fn.fl#L383) | 保留端到端对照，再用同版本 Neo 相同验证后 IIR 分流 native 与 LLVM 做归因。核实实际 O3 管线、链接优化、CPU、特性、库、错误检查与栈约束。无法对齐的项标出差异，不单归因给后端 |

一个反例足以说明口径问题。六项中两项各快 20%，另四项持平，混算得到 `1.2^(2/6) = 1.0627`，脚本可过，四项综合工作没有任何改善。建议保留六项做快速回归，另跑固定 B1/B2。默认、挂载后验规则包分表，带训练数据的 PGO 另开对照，两边同等获得训练机会。

**先算一个候选最多值多少钱。** 设当前加速比为 `S0`，当前 native 时间中占比 `f` 的代码加速 `k` 倍，新增守卫等占当前总时间 `g`，则估算 `S1 = S0 / (1 - f + f/k + g)`。在已追平、零额外开销时，局部提速两倍至少要覆盖 1/3 的耗时才能达到 1.20。若当前只有 0.80，覆盖率至少要 2/3。若 JSON 扫描只占 10%，即便耗时归零，追平后的端到端上限也只有 1.111。先量各项占比，再决定做扫描、数字转换、字符串处理还是分配。

## 2. 论文给出的尺度和反例

| 原论文的实验 | 这对 Flurry 的取舍意味着什么 |
|---|---|
| [Relaxing Alias Analysis，PLDI 2025](https://pldi25.sigplan.org/details/pldi-2025-papers/9/Relaxing-Alias-Analysis-Exploring-the-Unexplored-Space) 在其 LLVM / SPEC CPU 2017 实验中约 3% 的别名信息改变了最终二进制 | 优先找出具体被阻塞的热加载和循环，记录从证明到机器码的变化。不能拿新增证明条数当收益 |
| [goSLP，OOPSLA 2018](https://commit.csail.mit.edu/papers/2018/oopsla-goslp.pdf) 相对当年的 LLVM SLP，在 SPEC2017fp、SPEC2006fp、NAS 上几何平均分别提升 7.58%、2.42%、4.07% | 同一算法换一组负载便可能跨过或跌破 5%。先评价候选打包和重排成本，再决定是否值得求解 |
| [SuperVectorization，PLDI 2022](https://pldi22.sigplan.org/details/pldi-2022-pldi/34/All-you-need-is-Superword-Level-Parallelism-Systematic-Control-Flow-Vectorization-wi) 在 PolyBench 和串行图形基准上相对 LLVM 默认向量化分别达 1.36、1.47 倍 | 跨分支、跨循环选包值得试。两组结果均无法直接预测带错误返回的解析器 |
| [Minotaur，OOPSLA 2024](https://2024.splashcon.org/details/splash-2024-oopsla/109/Minotaur-A-SIMD-Oriented-Synthesizing-Superoptimizer) 在 Cascade Lake 上报告 GMP 平均提升 7.3%，SPEC CPU 2017 平均提升 1.5% | 离线合成适合反复出现的 SIMD 子图。让整个自举编译等待在线搜索的依据不足 |
| [Propeller，ASPLOS 2023](https://research.google/pubs/propeller-a-profile-guided-relinking-optimizer-for-warehouse-scale-applications/) 在 PGO 和 ThinLTO 之上对内部负载报告 1.1%–8%，Clang 约 7% | 若自举已经接近指令量平价却有明显前端停顿，布局值得提前。若还在反复装载、查表和调用，先消除这些工作 |

各行的机器、基线、语言和统计量不同，不能相加。也要区分三种贡献。共享库算法改进可同时加快两边。共享 IIR 的优化可降低两边工作量。只有在相同上游条件下观察到的差值才能说明 native 如何相对 LLVM 胜出。

## 3. 综合路线，跟踪一个事实直到机器码

[已有覆盖面](../design/23-native-optimizer-coverage.md) 和 [跨函数设计](../design/24-flow-interprocedural-optimization.md) 提供背景。下面以实际调用点为准。

| 已有通路 | 可以试的增量 | 怎么判断有用 |
|---|---|---|
| [HO-DOSL 分区](../../flow_ir/src/ho_dosl.fl#L309) 从验证摘要恢复参数分离和只读信息。[调用状态链](../../flow_ir/src/native_lower_state.fl#L512) 对可控直调缩小链集，仍接 fallback 链。[SCCP](../../flow_ir/src/sccp.fl#L3151) 已能跨区域复用部分加载 | 在可证明的直调点将形参的读、写、失效和逃逸投影到实参的具体字节区间。允许保留调用并复用与写集分离的加载 | 热循环里实际消失的加载、重复地址计算、范围检查和 spill。若只是图上少一条边，继续查谁没消费 |
| [内联与特化](../../driver/src/native_inline.fl#L409) 已有只读摘要、试拼和预算。[私有聚合拆分](../../flow_ir/src/mem2reg_snapshot.fl#L964) 可提升部分栈字段 | 在试拼时传播已知标签、动态目标、只读视图和调用方实际读取的返回字段。比较原调用、简化后内联和共享内部特化三个版本 | 按调用次数加权的热路径净指令、外溢、代码增长、帧上界。只减少 call 数却引入更大栈帧时退回 |
| [IIR 优化](../../iir/src/pipeline.fl#L518) 已做局部效应内联、BitVec 折叠和扫描标记。[原生调用降码](../../flow_ir/src/native_lower_calls.fl#L459) 已有绑定版本 | 沿调用链传播已安装的操作和槽身份，保留只读封闭上下文的内部入口。先测现有绑定版本还剩多少动态查找 | 每次请求的环境遍历、间接跳转、保存恢复次数。分别测无请求、一次、多次、嵌套覆盖、异常和取消 |
| [向量器](../../flow_ir/src/vectorize.fl#L2287) 已检查写依赖，未证成时可拒绝。[驱动](../../driver/src/native_inline.fl#L890) 已统计别名、陷阱、循环携带依赖等拒绝 | 先消费静态事实，再考虑循环入口一次验证、不成立则走原循环的双版本。对带条件的块按谓词选包 | 统计动态命中率、守卫成本、标量尾比例、向量有效通道和降频。拒绝原因互相遮挡，解除一个后重新统计 |

### 3.1 一个应该先跑的跨调用实验

取一个真实容器访问循环，读视图 A 的长度，调用只修改 B 子区间的函数，再读 A 的长度。分别做独立分配、同一分配内相邻切片、部分重叠、未知回调四版。先禁止试验调用点内联以隔离摘要收益，再恢复默认内联判断实际价值。另用用户自定义聚合复测。

1. 在验证层记录事实的来源、适用路径、内存根、投影区间、生命周期代次和内容版本。区分容器头、缓冲区和指针槽。[内存视图](../../../docs/resource-management/memory-views.md#L121) 的分离可向子视图传递。不同参数、不同地址或不同 allocator 身份本身不能证明分离。
2. 过调用边时把摘要代入实际视图。只有对所有可能写入和失效都证明无交集，且对象代次、观察环境、有效路径未变，才能复用第一次读取。保留调用的其他效应。未知调用、可能重分配、同步、volatile、无法表达的投影保守处理。发生合流时取各可达前驱共同成立的事实，循环回边也要验证。
3. [P2 允许读可变状态，P3 要求区间内观察稳定](../../../docs/resource-management/runtime-purity.md#L26)。复用加载和把可能不执行的调用提前是两个不同证明。后者还需入口定义域、终止与无陷阱等保证。分离不能消除下标越界、整数溢出或错误传播。
4. 查看 FlowIR 的第二次读取、机器码中的实际内存操作及循环分支。若 LLVM 已同样消除，记为追平。若两边均未消除，分别定位事实缺失、投影丢失、变换拒绝或寄存器分配后重载。把读取过的摘要、目标、规则和成本版本纳入增量依赖，改动被调方写集后验证调用方失效。

### 3.2 特化的边界由语义决定

- **错误行与资源。** 在单态化已确定默认 allocator 身份且错误行已化简处，检查残留的标签搬运、临时返回槽与永远不可达分支。保留默认 OOM 中止、其他领域错误、自定义 allocator 的 AllocErr、参数求值和 Drop 顺序。不能用运行时指针相等替换依赖身份。分配、释放或失败可观察时，禁止以私有临时对象为由消掉它们。
- **效应。** [direct passing](../../../docs/algebraic-effect-and-delimited-continuation/direct-passing.md#L28) 的提供者在外层环境安装时执行一次，即使没有请求也可能有副作用。可以简化槽的查找，不得重复或延迟提供者。嵌套覆盖、捕获与恢复改变可用上下文。Once 不授予复制。普通错误返回与可恢复请求保留各自 ABI。
- **编译时参数与布局。** 只对已确定的实参、已验证的事实和稳定环境生成内部版本。运行时身份以参数交付，不能把地址烘入共享代码。保留外部、取址和动态入口。版本按简化后的有效差异去重，按新增活节点、机器码字节和编译时间裁剪。帧预算预筛后仍须做最终调用闭包认证。

## 4. 热点路线，保留字节谓词直到知道用途

[现有有限域求值](../../driver/src/native_finite.fl#L351) 已能枚举 256 种输入，部分路径经 [emit_lookup](../../driver/src/native_finite.fl#L419) 生成标量表。[原生驱动](../../driver/src/native_pipeline_lower.fl) 在多个阶段调用 fold_byte_selections。下一步可以在物化表之前保留同一字节上多个谓词的真值，等消费者确定后比较范围判断、位集、标量表、向量比较和半字节查表。提取条件是值语义可证、输入只求值一次，任何未覆盖值、陷阱或可观察行为都保留原路径。禁止识别包名、枚举名或特定常量串。

### 4.1 一个可复现的有限域实验

借鉴 [simdjson](https://arxiv.org/abs/1902.08318) 与 [UTF-8 lookup](https://arxiv.org/abs/2010.03090) 的表驱动分类。把任意字节谓词写成 16 × 16 真值矩阵。每个高四位对应一行，把低四位集合相同的非空行分成一组，每组用一个比特。对字节 b 计算 `high[b >> 4] & low[b & 15]`，再用各谓词的掩码测试。下例按 [JSON 文法](../../../packages/json_kit_neo/src/grammar.fl#L39) 手工列出集合，验证的是表示能力，尚未从 Flurry IR 自动提取。

```python
def factor(classes):
    high, low = [0] * 16, [0] * 16
    masks, bits = [], 0
    for accepted in classes:
        groups = {}
        for h in range(16):
            row = tuple(l for l in range(16) if h * 16 + l in accepted)
            if row:
                groups.setdefault(row, []).append(h)
        mask = 0
        for cols, rows in groups.items():
            for h in rows:
                high[h] |= 1 << bits
            for l in cols:
                low[l] |= 1 << bits
            mask |= 1 << bits
            bits += 1
        masks.append(mask)
    for b in range(256):
        tag = high[b >> 4] & low[b & 15]
        assert all(bool(tag & m) == (b in c) for m, c in zip(masks, classes))
    return bits, masks

ws, structural = {9, 10, 13, 32}, set(b'{}[]:,')
quote, slash, ctrl = {34}, {92}, set(range(32))
classes = [ws, structural, quote, slash, ctrl]
print(factor(classes))
print(factor(classes + [set(range(48, 58))]))
print(factor([quote | slash | ctrl]))
```

Python 3 穷举结果如下。这个简单分组算法没有搜索最少比特数。

| 调用者的需求 | 每个表项总位数 | 各谓词的十进制掩码 | 含义 |
|---|---:|---|---|
| 空白、六个结构符、双引号、反斜杠、控制字符 | 8 | 3、28、32、64、128 | 两张各 16 字节的表可同时给出五个谓词，制表符等同时属于空白和控制字符 |
| 再加十进制数字 | 9 | 3、28、32、64、128、256 | 本构造超出单字节，可把数字留给范围比较，不能截断 |
| 只问是否需要停下处理引号、反斜杠或控制字符 | 3 | 7 | 也要和两次相等加一次小于、短串标量方案竞争，不能只看表大小 |

这 32 字节是逻辑表大小。还要计入目标上的索引提取、分通道复制、shuffle、提取位图、常量常驻和 spill。只有消费者共享同一次合法读取时才合并。测试选用有限域穷举、不同排列的用户谓词、随机块及反例，不能从单字节测试推出跨字节状态正确。

### 4.2 为什么要区分“第一个命中”和“全部命中”

[真实 reader 的 string_run](../../../packages/json_kit_neo/src/reader.fl#L60) 每次处理 8 字节，用整字减法筛选，再取最低置位。后续通道允许假阳性。低地址起两个字节为 `22 23` 时，异或 `2222` 得 `0100`，减 `0101` 低 16 位为 `ffff`，与反转的原字和 `8080` 相交得 `8080`。实际只有第一个字节是引号。这个结果可用于首命中，若被当成精确位图去计数或算前缀奇偶便会错。

因此从用途反推需要的等价关系。只判断存在、返回最小位置、输出完整掩码、计数、携带状态这几种情况各有条件。现有整字代码只有在证明首位置等价后才能换实现。对已丢失高层分类的整字算术，优先用独立可验证的通用扫描接口或保留原实现，避免反向猜测作者意图。

- **JSON。** [微基准](../../tests/bench_phase1/workloads/json_scan.fl#L121) 已含显式 SIMD、前缀异或和逐位转义处理。可测试将反斜杠奇偶作为二状态转换，按块组合，覆盖任意切块、奇偶长串、末尾转义、引号和无效尾通道。深度与摘要更新仍按输入顺序执行。[真实 reader](../../../packages/json_kit_neo/src/reader.fl#L158) 从字节切片构造时先验证 UTF-8，[读字符串](../../../packages/json_kit_neo/src/reader.fl#L459) 区分借用和拥有。将 UTF-8 与扫描合并时，必须保留整个输入的验证优先级、失败时游标位置和分配行为。先测纯分类、string_run、完整 reader、codec 和 writer，再看差值。
- **UTF-8。** [布尔接口](../../../library/std/simd/bytes.fl#L182) 和 [精确诊断接口](../../../library/std/text/utf8.fl#L350) 都已有 SIMD 和 ASCII 快路。比较现有比较链与局部查表，避免重复向量和整数掩码转换。失败时从已证明的码点边界恢复标量诊断，保留首错位置、种类和错误长度。测试跨块 2–4 字节序列、过长编码、代理区、截断、空串、页尾和短串。不得依赖输入外填充。
- **推广。** 在词法分类、空白扫描、转义输出和用户协议解析中复用同一变换。有限状态才考虑为每个输入状态计算块转换，再按顺序合成。状态数、输出量或边界成本过大就退回原循环。无界嵌套不能直接当成有限状态。

## 5. 哪些搜索值得付编译时间

[主中端](../../driver/src/native_inline.fl#L760) 已在向量化之前运行表达式提取。[Statewalk 桥](../../egraph/src/bridge_statewalk.fl#L1443) 包含纯节点、标量访存处理和多根提取。建议先测一个很窄的顺序变化。在有限域分类保留为候选时生成向量版本，仅对新暴露的、无副作用的 mask 子图追加一轮有预算的重写。比较原顺序、保留谓词、保留谓词加局部重写三组。若没有缩短关键依赖或减少转换，停止扩大饱和范围。

[Statewalk 原文](https://2026.splashcon.org/details/oopsla-2026/156/Efficient-Extraction-for-Effectful-E-Graphs) 的一般效应安全提取问题是 NP 完全的，可处理性依赖 statewalk width。内存链拆分可能放松不必要的顺序，也可能增加同时活跃的状态。不能假定链越细宽度必然越小，更不能从论文推出本实现全局最优。记录分区前后宽度分布、候选数、提取耗时、预算耗尽与回退比例。对 [已有的求解式寄存器分配](../../mach_ir/src/ra_unison.fl) 同样先看实际进入比例和相对普通分配的净收益。

对生成的规则，要求目标特性、位宽、溢出模式、无效通道、可读范围、状态边和失败行为都在前提中。小域可穷举，大域需要相应证明或受限验证，超出保证范围不自动启用。以标量语义和独立参考结果为准，做 TPDE、max-opt、LLVM 三路差分。三者共享的上游错误可能共同通过差分。

## 6. 建议的实验顺序与停止条件

1. **测量当前差距。** 每项保存输入哈希、编译器与库版本、CPU、有效 ISA、命令、输出、动态指令、周期、分支失误、数据与指令缓存、代码字节、spill/reload、栈认证和构建耗时。用 [LUNA_OPT_STATS](../../driver/src/timings.fl#L85) 联结热点符号与拒绝原因。静态统计只用于定位。没有硬件计数器就明确缺项。
2. **综合先按差距选题。** 若退休指令成倍偏高，按热函数对比汇编中的残留调用、宽整数辅助函数、细碎复制和重复检查，优先处理覆盖时间最大的项。若接近指令平价但前端停顿高，再对自举试热冷布局。若时间主要耗在数据访问，先看工作集和局部性，避免一味扩大内联。
3. **独立测量四个变化。** A 为调用读写集投影，B 为上下文特化，C 为字节分类的延迟物化，D 为向量化后局部重写。对综合测基线、A、B、A+B，对热点测基线、C、D、C+D，再跑组合。每一项同时给出相对旧 native 和同版 LLVM 的比值。把共享 IIR 或库改动单独两边开关，区分追平、共同改善和相对领先。
4. **固定输入与统计规则。** 按 [设计 04 §6.2](../design/04-hydrate-linker-and-flurry-rt.md#L744) 绑核、预热、分轮交替采样，保留原始配对数据。按独立轮次重采样，在每次重采样中重算中位数比和整组几何均值，报告 95% 区间。单侧耗时的置信区间不能代替加速比区间。训练、选择阈值与最终留出语料分开。缺项或校验失败时不发布完整达标结论。
5. **停止与回退。** 语义差异、未满足栈认证或引入更强输入前提立即拒绝。收益只出现在单个固定长度、误差区间过宽、编译长尾或代码膨胀抵消收益，均不升为默认。公布所有回退，包括平均数背后的慢项。

本次在仓库根目录运行 `python3 -B compiler-neo/tests/bench_phase1/run_phase1_bench.py --mode max-opt-perf --dry-run`，退出 0，列出 6 对构建命令。默认 Stage-1 路径当时不存在。上面的 Python 实验完成全部断言。没有执行原生编译、计时、性能计数器采样或三路差分。

## 7. 论文索引与迁移判断

每行给出可定位的题名或短名。右列是针对 Flurry 的工程判断。原论文的实验对象和保证各不相同。优先读第 2 节的五篇，再按当前瓶颈查下表。

### 跨调用、状态、资源与效应

| 会议 | 论文 | 采用范围与限制 |
|---|---|---|
| CGO 2014 | [Partial Escape Analysis and Scalar Replacement for Java](https://doi.org/10.1145/2544137.2544157) | 把私有聚合的物化推迟到真正逃逸的路径。先限无观察身份的值，不能照搬 JVM 对分配和回收的假设 |
| CGO 2017 | [ThinLTO](https://ieeexplore.ieee.org/document/7863733/) | 摘要选导入，调用方本地改写。增量依赖必须覆盖拒绝决策，避免重做全程序 IR |
| PLDI 2017 | [Futhark](https://elsman.com/pdf/pldi17.pdf) | 借鉴唯一性与数组原地更新的配合。Flurry 还需证明子视图、旧内容和 Drop 的可观察性 |
| OOPSLA 2018 | [AnyDSL](https://www.prog.uni-saarland.de/papers/anydsl.pdf) | 把目标、布局和策略实参留到可部分求值的位置，检查抽象消除后的残余代码 |
| OOPSLA 2018 | [Reconciling High-Level Optimizations and Low-Level Code in LLVM](https://2018.splashcon.org/details/splash-2018-OOPSLA/54/Reconciling-High-level-Optimizations-and-Low-level-Code-in-LLVM) | 指针与整数互转会影响高层推理。对地址投影保留来源和失效边界 |
| OOPSLA 2020 | [Dynamic Dispatch of Context-Sensitive Optimizations](https://2020.splashcon.org/details/splash-2020-oopsla/43/Dynamic-Dispatch-of-Context-Sensitive-Optimizations) | 区分调用上下文，共享等价特化。已有静态实例时优先消除分派，控制版本数 |
| ICFP 2020 | [Effect Handlers, Evidently](https://icfp20.sigplan.org/details/icfp-2020-papers/19/Effect-Handlers-Evidently) | 把操作证据带到使用点，按作用域解析最近安装的实例 |
| ICFP 2021 | [Generalized Evidence Passing for Effect Handlers](https://icfp21.sigplan.org/details/icfp-2021-papers/10/Generalized-Evidence-Passing-for-Effect-Handlers) | 对已知处理器专门化证据传递。保留开放行和真实控制转移 |
| OOPSLA 2021 | [Efficient Compilation of Algebraic Effect Handlers](https://lirias.kuleuven.be/retrieve/a0e1f2cc-c3bf-479c-90f1-29b7f360de52) | 利用已证实的纯度和不可达操作裁剪处理代码，避免在纯路径上支付通用协议费用 |
| PLDI 2021 | [Retrofitting Effect Handlers onto OCaml](https://pldi21.sigplan.org/details/pldi-2021-papers/14/Retrofitting-Effect-Handlers-Onto-OCaml) | 单独评估普通调用、捕获和恢复开销。栈组织与 Flurry 的有界栈契约不同 |
| PLDI 2021 | [Perceus](https://pldi21.sigplan.org/details/pldi-2021-papers/7/Perceus-Garbage-Free-Reference-Counting-with-Reuse) | 借最后使用点发现复用机会。不引入其引用计数模型，不消除可观察析构 |
| PLDI 2023 | [Flux](https://pldi23.sigplan.org/details/pldi-2023-pldi/64/Flux-Liquid-Types-for-Rust) | 借鉴精化信息和强更新的结合，保留下标、长度及其适用版本。验证论文不提供机器码收益保证 |
| ICFP 2023 | [FP²](https://icfp23.sigplan.org/details/icfp-2023-papers/10/FP-Fully-in-Place-Functional-Programming) | 研究何时可静态证明复用。单独的 Once 无法证明无别名或布局兼容 |
| OOPSLA 2023 | [Graph IRs for Impure Higher-Order Languages](https://continuation.passing.style/static/papers/oopsla23.pdf) | **综合首读。** 将精确效应依赖传过高阶调用，使重排、融合和消除共享同一组依据 |
| PLDI 2025 | [Tree Borrows](https://pldi25.sigplan.org/details/pldi-2025-papers/42/Tree-Borrows) | 学习对重排合法性的逐条论证。[Flurry 允许顺序可变别名](../../../docs/resource-management/memory-effects.md#L82)，不能套用 Rust 借用规则 |
| PLDI 2026 | [Virtualizing Continuations](https://pldi26.sigplan.org/details/pldi-2026-papers/46/Virtualizing-Continuations) | 词法处理器与多次恢复的运行时设计参考。不能预期它改善普通直接传值，暂缓 |

### 循环、向量化与扫描

| 会议 | 论文 | 采用范围与限制 |
|---|---|---|
| PLDI 2013 | [Halide](https://users.cs.duke.edu/~lkw34/papers/halide-pldi2013.pdf) | 分离算法和调度。让扫描语义独立于分块、宽度和具体目标序列 |
| ASPLOS 2014 | [Data-Parallel Finite-State Machines](https://www.microsoft.com/en-us/research/wp-content/uploads/2016/02/asplos302-mytkowicz.pdf) | **热点首读。** 对小状态机枚举入口状态，合成块转换。估算多算的工作和状态规模 |
| PLDI 2016 | [FlexVec](https://pldi16.sigplan.org/details/pldi-2016-papers/12/FlexVec-Auto-Vectorization-for-Irregular-Loops) | 动态冲突决定可处理前缀。论文扩展了 ISA，现有 CPU 上只能评估等价的可用指令序列 |
| PLDI 2016 | [Verified Lifting of Stencil Computations](https://pldi16.sigplan.org/details/pldi-2016-papers/40/Verified-Lifting-of-Stencil-Computations) | 对已展开循环，先证明它符合较高层操作再重排。优先在上游保留已有信息 |
| POPL 2017 | [Stream Fusion, to Completeness](https://popl17.sigplan.org/details/POPL-2017-papers/60/Stream-Fusion-to-Completeness) | 对生产和消费链消除中间表示，须保留短路、求值次数、错误顺序和清理 |
| CGO 2017 | [Optimistic Loop Optimization](https://compilers.cs.uni-saarland.de/papers/doerfert_cgo17.pdf) | 将优化所需条件化简为入口守卫，证明地址运算无溢出并保留原慢路 |
| NSDI 2019 | [Hyperscan](https://www.usenix.org/conference/nsdi19/presentation/wang-xiang) | 把大自动机拆成字串筛选与较小状态机，避免重复扫描。适合词法和模式库 |
| ICFP 2020 | [Lower Your Guards](https://icfp20.sigplan.org/details/icfp-2020-papers/17/Lower-Your-Guards-A-Compositional-Pattern-Match-Coverage-Checker) | 从覆盖检查保留已排除的域。仅可在对应分支使用，仍需执行有行为的 guard |
| ASPLOS 2021 | [VeGen](https://dspace.mit.edu/entities/publication/d0c862c5-206c-413f-aa21-6087feaf0eaf) | 从指令语义生成非逐通道候选，优先覆盖掩码、重排和水平操作 |
| ASPLOS 2021 | [Diospyros](https://www.cs.cornell.edu/~asampson/media/papers/diospyros-asplos2021.pdf) | 在小型纯计算核同时搜索打包与表达式。DSP 的成本不能移植到 x86 |
| ASPLOS 2022 | [Rake](https://people.eecs.berkeley.edu/~akcheung/papers/asplos22.pdf) | 分开处理计算指令与数据移动。目标指令语义、拼接与通道布局须一起校验 |
| PLDI 2022 | [Exocompilation](https://pldi22.sigplan.org/details/pldi-2022-pldi/21/Exocompilation-for-Productive-Programming-of-Hardware-Accelerators) | 让库作者表达合法调度选择，编译器负责适用条件、验证和回退 |
| STACS 2023 | [An Algebraic Approach to Vectorial Programs](https://drops.dagstuhl.de/entities/document/10.4230/LIPIcs.STACS.2023.51) | 从可识别的正则语言子类推导位并行程序，不能将一般解析器直接归入此类 |
| ASPLOS 2026 | [Static Analysis for Efficient Streaming Tokenization](https://kmamouras.github.io/papers/streaming-tokenization-ASPLOS-2026.pdf) | 用静态分析判断最长匹配的确认延迟，处理块末尚不能决定的词法状态 |

### 搜索、验证与布局

| 会议 | 论文 | 采用范围与限制 |
|---|---|---|
| PLDI 2015 | [Alive](https://pldi15.sigplan.org/details/pldi2015-papers/31/Provably-Correct-Peephole-Optimizations-with-Alive) | 每条位操作规则同时写出前置条件和反例。重新按 Flurry 定义算术与陷阱 |
| CGO 2019 | [BOLT](https://ieeexplore.ieee.org/abstract/document/8661201) | 最终机器码的热路径可不同于 IR 估算。利用水合阶段已有边界做布局对照 |
| PLDI 2021 | [Alive2](https://pldi21.sigplan.org/details/pldi-2021-papers/5/Alive2-Bounded-Translation-Validation-for-LLVM) | 比较变换前后程序，明确循环验证上限。LLVM 语义验证不能覆盖 Flurry 的资源和效应契约 |
| ASPLOS 2022 | [Finding Missed Optimizations through the Lens of Dead Code Elimination](https://ethz.ch/content/dam/ethz/special-interest/infk/ast-dam/documents/Theodoridis-ASPLOS22-DCE-Paper.pdf) | 在专用测试中标记应消失的分支，二分定位哪层丢了事实。标记构建不能用于计时 |
| PLDI 2022 | [Efficient Approximations for Cache-conscious Data Placement](https://pldi22.sigplan.org/details/pldi-2022-pldi/11/Efficient-Approximations-for-Cache-conscious-Data-Placement) | 用访问关系指导私有数据摆放，理论近似界有缓存与图结构前提，不改变公开布局 |
| PLDI 2023 | [Better Together](https://pldi23.sigplan.org/details/pldi-2023-pldi/20/Better-Together-Unifying-Datalog-and-Equality-Saturation) | 在有限区域联动范围、可达性和等式。避免把带路径条件的事实变成全局等价 |
| ASPLOS 2024 | [Crocus](https://cfallin.org/pubs/asplos2024_veri_isle.pdf) | 把每条机器降码的适用条件和输入输出规范放在一起验证。支持的规则集合与最终编码还需分别检查 |
| ASPLOS 2024 | [Isaria](https://jamesbornholt.com/papers/isaria-asplos24.pdf) | 从指令规范离线生成规则并划分执行阶段。优先选择高频、跨场景的掩码子图 |
| PLDI 2024 | [Refined Input, Degraded Output](https://pldi24.sigplan.org/details/pldi-2024-papers/28/Refined-Input-Degraded-Output-The-Counterintuitive-World-of-Compiler-Behavior) | 对同一合法程序加减可证明信息，比较变换顺序及最终退化，尤其关注内联和压力 |
| POPL 2024 | [Guided Equality Saturation](https://popl24.sigplan.org/details/POPL-2024-popl-research-papers/60/Guided-Equality-Saturation) | 由规则作者提供中间目标，把搜索分成分类、打包和目标降码，限制编译时间 |
| PLDI 2025 | [Slotted E-Graphs](https://pldi25.sigplan.org/details/pldi-2025-papers/77/Slotted-E-Graphs-First-Class-Support-for-Bound-Variables-in-E-Graphs) | 共享仅绑定名不同的区域。不能合并不同运行时依赖身份或状态版本 |
| PLDI 2026 | [Versioned E-Graphs](https://pldi26.sigplan.org/details/pldi-2026-papers/6/Versioned-E-Graphs) | 多分支等式共享的候选方案。先测分支复制是否为瓶颈，区分优化器自身速度与产物速度 |
| OOPSLA 2026 | [Seeking Evidence of Further Optimization](https://2026.splashcon.org/details/oopsla-2026/80/Seeking-Evidence-of-Further-Optimization-Detecting-Missed-Optimizations-through-Comp) | 优化后只读重跑原生分析，找仍可消除的读、常量分支和循环守卫。先排除预算拒绝与合法性约束，再判断是否漏优化 |

另两篇领域实验见 [Parsing Gigabytes of JSON per Second](https://arxiv.org/abs/1902.08318) 和 [Validating UTF-8 In Less Than One Instruction Per Byte](https://arxiv.org/abs/2010.03090)。它们展示了适合生成的算法形态。与其他解析库或标量实现的差距，不能当作对同源 LLVM 产物的领先幅度。
