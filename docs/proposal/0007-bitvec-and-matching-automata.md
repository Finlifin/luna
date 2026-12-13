# Proposal 0007 — BitVec 与匹配自动机的优化上限

2026-12-13 · 设计分析草案 · 代码基线 `dev` 的 `517d66d5`

**目标是让库作者只维护一份可读的语义实现。** 即使关闭所有外部规则包，编译器也应能从普通匹配、切片、拼接和循环得到有竞争力的分类、扫描和定宽装配。遇到实际瓶颈，再让规则包探索跨操作的分解与目标指令组合。浮点舍入、协议错误顺序、资源交付仍需要明确的高层算法与契约。

本提案细化 [0001 的五个热点](0001-posterior-superoptimization-and-rule-packages.md)，采用 [0003 的分层投影](0003-pipeline-projection-ir-and-plugin-architecture.md)和 [0002 的执行边界](0002-meta-runtime-invoke-and-layered-execution.md)。[匹配自动机与位向量合成](../program-synthesis/matching-automata.md)说明通用推导，本文用 [std.text.utf8](../../library/std/text/utf8.fl) 和 [json_kit_neo](../../packages/json_kit_neo/src/lib.fl) 检验它。包名中的 `neo` 与 ARM 的 NEON 指令集无关。

## 1. 替代范围

| 库作者保留的表达 | 默认编译即可追求的结果 | 后验规则包值得搜索的内容 |
|---|---|---|
| 模式、分组、合法编码与拒绝边 | 范围、位集、合并判别和载荷取得，消除临时枚举 | 多谓词共享分类、特定目标的分表和分支布局 |
| UTF-8 单步解码与编码、UTF-16 代理对、四位十六进制 | 长度检查、移位与拼接、按实际长度写回 | 对带端序的装载和多个输出联合选择提取、散布或 shuffle |
| UTF-8 验证循环 | 消除不用的码点计算，生成 ASCII 跳过和有限窗口验证 | 合成查表电路、跨块调度、异常恢复策略 |
| JSON 字符串、空白、关键字 | 首事件扫描、按长度判别字面量，遇到事件进入原处理分支 | 短串与长串的切换点、多块并行、引号与转义的跨块前缀运算 |
| 静态字段集合与字段动作 | 长度分桶、共享前缀与定宽比较，合并相同失败续点 | 字段顺序预测、判别位置组合、热冷拆分和内联预算 |
| 数字词法与按基数累积 | 共享扫描、4/8 位分块规约、范围与溢出检查 | 打包乘加、去小数点和累积的组合、短数特化与长数回退 |
| 十进制与浮点的转换准则 | 选择有独立证明的库算法，优化其定宽子图 | 搜索算法内部的乘高位、移位、表尺寸和常见值快路 |

这里的“默认”描述通用机制成熟后可达到的范围。只要候选语言能表达手写内核、前提在原调用点成立、验证器能证明替换、后端能兑现计划，手写实现本身就可以作为候选。此时搜索有机会追平它，并通过跨调用复用、消除中间表示或目标特化超越它。若缺少任一条件，单纯增加搜索时间没有这个保证。

### 已有代码能提供什么

1. **匹配链路。** [pattern_automata](../../compiler/pattern_automata/src/decision.rs) 已表示 Switch、Bind、GuardCheck、Leaf、Fail。[elaboration](../../compiler/fcu_elab/src/patterns.rs) 的 `compile_match_plan_opts` 在成功时生成 [CompactMatchPlan](../../compiler/body_ir/src/match_plan.rs)，失败分支可返回 `NONE`。[IIR 降码](../../compiler/fcu_iir/src/lower.rs)复制计划，[LLVM 发射](../../compiler/fcu_iir/src/llvm_emit.rs)的 `IirInstView::Match` 仍遍历 arms，递归生成模式测试。不能据此推断最终汇编仍然逐臂比较，LLVM 还会优化。
2. **不能直接切换到旧计划。** 这条 elaboration 路径中，普通位模式的 `pa_pat` 使用合成标签 `bitvec:<id>`，内层 guard 在 `pat_id` 保留，`pa_pat` 只取内部模式。`term_to_type_desc` 用变体序号描述名义分支，实际位编码另存于 [PatternEnumLayout](../../compiler/fcu/src/fcu.rs)。必须先接回真实位约束、字段来源、守卫及后继，再证明与逐臂执行一致。仅凭 `EXACT` 标志不足以替换。
3. **位映射链路。** [bitvec_opt](../../compiler/bitvec_opt/src/synth.rs) 已有基准、重写、有界枚举、反例筛选和 SAT 核验，作为 workspace 成员存在，当前其余 compiler crate 未声明对它的依赖。LLVM 发射仍直接处理 BitConcat、BitSlice 等。[Region](../../compiler/bitvec_opt/src/ir.rs) 只有一个根，纯节点尚不能直接表达十进制乘加和向量分类。[ProofCertificate](../../compiler/bitvec_opt/src/smt.rs) 记录求解统计与摘要，跨边界复用时仍需重新检查或可独立重放的证明。
4. **已有基础。** [Issue 0008](../../issues/0008-pattern-enum-dst-and-superopt-roadmap.md) 是早期记录。当前已有[布局缓存读写](../../compiler/fcu_elab/src/flimg_codec.rs)、[受检转换及 DST 入口](../../compiler/fcu_elab/src/exprs.rs)和跨元素发射代码。`emit_pattern_enum_match_word` 的指针路径逐元素读，没有接收剩余长度。对外部字节序列仍须在到达每次读取前证明边界。上述判断来自源码检查，未重跑该 issue 的历史用例。

## 2. 用 UTF-8 分开验证、解码和写回

[std.text.utf8](../../library/std/text/utf8.fl) 已经用 `Utf8Byte` 做分类，`decode_utf8_step` 逐字节匹配后以 `++` 拼接，`validate_utf8_raw` 还手写了 8 字节 ASCII 掩码。目标源码只需描述合法序列、输出字段和错误。迁移到跨元素模式时保留长度依据，不能假设指针后面总有四个字节。

### 从码点拼接推回匹配条件

对形如 `1110xxxx 10yyyyyy 10zzzzzz` 的输入，解码结果是 `x ++ y ++ z`。当调用方只观察成功与长度，可把对结果的限制求原像。比如 `cp ≥ 0x800` 在首字节为 E0 时等价于次字节至少 A0，排除代理区在首字节为 ED 时等价于次字节至多 9F。其余普通续字节仍须在 80–BF。相同推导给出下表，字节均为十六进制，依据 [RFC 3629 §4](https://www.rfc-editor.org/rfc/rfc3629.html#section-4)。

| 首字节 | 第二字节 | 再需普通续字节数 |
|---|---|---|
| 00–7F | 无 | 0 |
| C2–DF | 80–BF | 0 |
| E0 / ED | A0–BF / 80–9F | 1 |
| E1–EC、EE–EF | 80–BF | 1 |
| F0 / F4 | 90–BF / 80–8F | 2 |
| F1–F3 | 80–BF | 2 |

因此，前缀位型只是结构。C0、C1、F5–F7 也能匹配相应的 `lead` 位型，仍须拒绝。一般算法是将结果谓词沿位来源反向代入，按输入区间或掩码重新分区。这样，无需识别函数名就能从单步解码得到专用于验证的识别器。

只判定完整字节串是否合法时，最小完备 DFA 有 **9 个状态、12 类输入**。状态为码点边界、待 1/2/3 个普通续字节、E0/ED/F0/F4 后四种受限状态以及拒绝。各状态均可达，所需最短补全长度不同的状态可以区分，长度相同的活状态则由下一字节允许范围区分。按全部状态的转移列合并字节，续字节分成三类，所有非法首字节中对任何状态都拒绝的字节合并为一类。

从 8 个存活状态构造[共同后缀的状态对](../program-synthesis/matching-automata.md)，歧义对数量依次为 **28 → 3 → 1 → 0**。两字节不够，`E1 80 80` 已到边界，`F1 80 80` 仍欠一个续字节。三字节足够判断下一个字节。于是可以机械生成并行条件，令 `L₂/L₃/L₄` 分别表示合法的对应长度首字节。

```text
need(i) = (L₂ ∨ L₃ ∨ L₄)[i−1] ∨ (L₃ ∨ L₄)[i−2] ∨ L₄[i−3]
bad(i)  = illegal_byte(i) ∨ (continuation(i) ≠ need(i)) ∨ bad_second(i)
```

`illegal_byte` 匹配 C0、C1、F5–FF，`bad_second` 检查上表四个特殊首字节之后的范围。开头缺失的首字节标志置零，跨块带上历史，EOF 单独拒绝未完成序列。ASCII 块只有在没有欠续字节时才能整块跳过。后验搜索可以将这些关系分解成半字节查表和邻位比较，参见 [Keiser 与 Lemire 的 lookup 算法](https://arxiv.org/abs/2010.03090)。

### 输出决定还要算什么

- **精确报错。** 对 `41 E1 80 41`，检测位置为 3，出错单元从 1 开始。可从最近一个已知合法码点边界恢复标量执行，跨块时从未完成序列起点开始。当前 `validate_utf8_raw` 把单步失败统一映为 `InvalidByte(i, 1)`，[builtin.text.validate_utf8](../../library/builtin/text/utf8.fl) 在这个例子中报告长度 2，并区分截断的 `IncompleteSequence`。分别保留各入口可观察结果。若要统一诊断，应由库另行决定。
- **解码和编码。** 迭代器消费码点与步长，必须保留载荷。将四字节按逻辑高到低排列为 `b0 ++ b1 ++ b2 ++ b3` 后，提取掩码为 `0x073F3F3F`，散布后补固定前缀 `0xF0808080`。小端直接装载的字节位置不同，需计入换序、验证、常量和访存代价。比较移位组合与 BMI2 等候选，不能把整次操作的代价记成一条指令。编码返回 3 时，哪怕缓冲区可写 4 字节，也不能无依据改动第 4 字节。
- **十六进制与代理对。** 先为 `decode_hex_digit` 合成 256 输入上的“可接受性和成功值”，四路独立后再拼接。任一无效仍返回空。配对时保留两个 u32 的上界检查、高低代理顺序、20 位拼接和加 0x10000。位宽截断不能替代合法性检查。

## 3. 用 JSON 检验按使用点合成

### 先消除非法编码假设

[grammar.fl](../../packages/json_kit_neo/src/grammar.fl) 的五个转换助手直接 `transmute` 原始输入。按声明展开常量和位段，`JsonByte`、`JsonStringByte`、`JsonEscapeByte`、`JsonDelimByte` 分别只覆盖 187、162、137、135 个字节值，`JsonKeyword4` 也只覆盖高位为 1 的字和三个常量。普通字母 A（41）不在 `JsonStringByte` 的合法域中。把它转成枚举再走通配臂，缺少[合法构造依据](../program-synthesis/bitvec-algebra.md#转换)。

建议使用受检的 `try_from` 或直接匹配原始位视图。未命中的含义由当前操作决定，例如扫描字符串时继续，识别转义时拒绝。针对每个使用点合并接纳检查和后续分派，让受检入口无需二次分类。关键字应写成逻辑字节序列，当前 `JsonKeyword4` 的小端常量配合原生 u32 读取还需处理跨端序问题。公开的转换函数如需更改返回类型，须连同调用方迁移。

### 同一声明会产生不同机器计划

比较对象应包括旧版的实际快路。[reader.fl](../../packages/json_kit/src/reader.fl) 的 `scan_string_clean_end` 已有 64 字节扫描和 32/16 字节短路径，[writer.fl](../../packages/json_kit/src/writer.fl) 同时有整字扫描与目标特化写入。只消除 [luts.fl](../../packages/json_kit/src/luts.fl) 的分类表不能证明追平旧版。旧版短串写入的页内地址检查也不能单独证明整个宽读落在已初始化对象内，比较时要对齐可读范围和可写余量。下表中的字节集合按十六进制书写。

| 消费者 | 精确观察 | 可生成的实现 |
|---|---|---|
| `skip_ws` | 首个不属于 09、0A、0D、20 的位置 | 短路判断 `b > 32`，其余按位集测试。直写 `0x100002600 >> b` 须先保证移位合法，或同时限域并掩蔽移位量，见 [LLVM 移位语义](https://llvm.org/docs/LangRef.html#lshr-instruction) |
| `is_json_digit` | 单字节属于 30–39 | 以 u8 模减 0x30 后无符号比较是否 ≤ 9。只接受非零数字时相应改成减 0x31、比较 ≤ 8 |
| [read_json_str](../../packages/json_kit_neo/src/reader.fl) | 首个引号、反斜杠或小于 0x20 的字节及其类别 | 生成无符号比较与相等测试，压缩掩码后取首位。高位字节和普通 ASCII 都继续，不能用有符号小于 32 误判 |
| [write_json_str](../../packages/json_kit_neo/src/writer.fl) | 按顺序写出普通片段和每个转义 | 可重用相同谓词。一次遍历多个命中就需要完整事件集合。控制字节还需保留低位载荷和输出拼写 |
| `from_slice` | 整段 UTF-8 验证，成功后才解析 | 可共用只读分类计算。若头部 JSON 错误、尾部 UTF-8 非法，仍先交付 InvalidUtf8，不能提前分配或提交 JSON 错误 |

对读取中的无转义路径，保持借用原区间和零分配。遇到反斜杠从原位置转交解码。对输出可先加速寻找下一事件，保留原 `reserve`、追加、失败时已写前缀及清理。改变分配次数、调用外部 writer 的次数或部分失败可见性，需要额外契约。不能仅凭效应行批量提交。

### 一个能证明最优的局部问题

设目标支持两张 16 项表，字节的高、低半字节分别索引 H、L，判定 `(H[hi] & L[lo]) ≠ 0`。每个标志位在 16×16 字节矩阵上恰好覆盖一个行集与列集的笛卡尔积。于是求最少标志位可化成只覆盖真格子的矩形覆盖问题。

字符串停止集合可用三个矩形精确表示，分别为高位 0 或 1 的整行、单点 22、单点 5C。三个真格子 00、22、5C 中，任意两个若共用一个矩形，都会引入至少一个假格子。因此这个模板**恰需 3 位**。相同方法可得 JSON 空白恰需 2 位，数字恰需 1 位。机械生成器可按相同行或列构造候选，后验搜索再探索共享分类、取补或额外算术。这里的下界只约束这一表模板，比较指令可能更便宜。

[0008 的 SIMD 超优化实验](0008-simd-superoptimization.md)给出了另一种解。加入无符号最大值和相等比较后，字符串停止集合只需一次查表。对 UTF-8 则可用三表合成相邻字节分类，再对照原 DFA 检查任意长度的输入。

### 从首事件到整段结构索引

只加速某一字符串内部时，当前模式足够。若后验目标是类似 [simdjson](https://arxiv.org/abs/1902.08318) 的结构索引，需跨字符串保留反斜杠串的奇偶性、转义后的引号、字符串内外状态及块首词元边界。块转移可用前缀运算实现。原解析器仍负责转义合法性、嵌套、深度、类型、错误以及按序构造。额外的索引存储和第一遍扫描也有成本，流式只读一个值时尤其如此。

固定 schema 的 key 分派另有机会。让派生代码交付有限的“字段名 → 动作”，机械地按长度、共享前缀和最有区分度的字节拆分，最后确认完整相等。转义 key 如 `"\u0061"` 必须与 `"a"` 落入同一字段。可为常见顺序生成快路，未命中应从未提交点恢复通用分派，保留重复、未知、缺失和已初始化字段清理策略。

[旧版 deriving](../../packages/json_kit/src/deriving.fl) 有成组定宽 key 助手，[neo 的 codec](../../packages/json_kit_neo/src/codec.fl) 主要提供标量、字符串、可选和 Vec 的协议实现。[0005 §4.2](0005-cooperative-async-control-chain-and-1m-concurrency.md) 所列的结构体派生需要先补齐。动态 DOM 没有静态字段集合，不能用它证明固定 schema 分派已达标。

## 4. 以 fast_num 检验哪里还需要算法

### 优先去掉重复扫描

[neo 的 DOM](../../packages/json_kit_neo/src/dom.fl) 先用 `scan_number_span` 决定类型，`read_int` 或 `read_f64` 又调用一次它，然后 [fast_num](../../packages/fast_num/src/lib.fl) 从起点解析。整数转换失败后还可能尝试浮点。优化单个乘法无法消掉这些遍历。

建议在库中共享一次高层扫描结果，提供起止、符号、整数与小数区间、指数以及必要的截断信息。只跳过值时不计算数值，读取数字时让词法状态与数值累积共享输入。保留原始范围供困难案例精确回读。编译器可以在已知稳定的输入上复用等价扫描，不能猜测两个未知调用的指针内容相同。

词法以 [RFC 8259 §6](https://www.rfc-editor.org/rfc/rfc8259.html#section-6) 为准，错误优先级取决于库入口。例如先看到超大整数前缀，再读到残缺指数，`scan_number_span` 应先拒绝语法。快路可以暂存溢出标志，等语法和目标类型确定后再交付，游标只在原提交点更新。

### 从逐位累积推导分块乘加

对已验证的十进制数字，用 `(n, v)` 表示长度和值，保留前导零的长度。连接满足

```text
(n, a) ⊗ (m, b) = (n + m, a × 10^m + b)
```

精确整数上两种结合顺序展开为同一个多项式。对 8 个数字可用三层树并行得到四个两位数、两个四位数和一个八位数，上界依次为 99、9999、99999999。基数、段长和范围已知后，即可机械生成标量或整字并行候选。对受检累积 `a × B + b ≤ limit`，先保证 `b ≤ limit`，再检查 `a ≤ floor((limit − b) / B)`，中间宽度要能表示 B。负数幅值上界要允许最小有符号整数。若接口报告首个溢出位置，应恢复到失败块逐位定位。

后验可尝试向量乘加、压去小数点、并行处理独立数字。0001 中的两级打包乘加若分别按 10 和 100 合并，仍剩两个四位数，需要再合并。必须验证数字前提、通道顺序、符号扩展、饱和和中间宽度。整数格式化可反向使用定长商余分解，机械生成两位数字表，保留最高组去零、负号、零值和实际写入范围。

### 用一次反例界定规则的适用域

按地址低字节放在低位，取 [swar_non_digit_mask8](../../packages/fast_num/src/lib.fl) 的 64 位计算，所有加法按宽度回绕。

```text
x = w xor 0x3030303030303030
m = ((x + 0x7676767676767676) or x) and 0x8080808080808080
```

令 r 是逐字节判断非数字得到的准确高位掩码。对全部 64 位输入做 Z3 反例查询，结果如下。

| 待证结论 | 结果 |
|---|---|
| 最低置位相同，包含二者都为零 | 成立 |
| 所有置位相同 | 不成立。输入 `FF 39 30 30 30 30 30 30` 得到 `m=0x8080`、`r=0x80` |
| 清除最低置位后，下一置位总相同 | 不成立，同一反例即可区分 |
| 首个非数字已确认为小数点，下一置位相同 | 成立 |
| 整块均为 ASCII，所有置位相同 | 成立 |

原因是跨字节进位。数字和小数点经异或后加 0x76 都不向下一字节进位。任意首个非数字仍会置位，但之后可能污染下一个 9。两个用 `blsr64` 取第二位置的快路先检查了小数点，满足上表的局部前提。这里验证的是位公式，不能据此断言完整浮点解析器已正确。把规则存成“首位相同”或“在指定前提下第二位相同”，方可在任意库复用。

### 哪部分不能交给位重写

[现有数值实现方向](../style/performance-patterns.md)包括 Eisel–Lemire 解析和 Schubfach 格式化。可以把平台特化移出库，把数学结构保留为可读的缩放、区间、舍入和十进制输出。快路须证明整个输入可能区间落在同一舍入区间内，跨界时回到能区分原输入的精确算法。输出要分别规定往返、最短、并列选择和最终拼写。参见[十进制解析](https://arxiv.org/abs/2101.11408)与 [Schubfach 的区间推导](https://fmt.dev/papers/Dragonbox.pdf)。

具体反例是 `1.00000000000000011101` 和 `1.00000000000000011103`。二者保留前 19 位有效数字后完全相同，指数相同，丢弃部分都非零，却分处相邻 binary64 值的中点 `1 + 2⁻⁵³` 两侧。按最近舍入，分别应得 1 与 `1 + 2⁻⁵²`。[builtin.text.parse_f64](../../library/builtin/text/parse.fl) 的 `scan_f64_mantissa` 对这两个输入会丢失区分信息，而 `fast_num.parse_f64_slow` 的末端调用了该入口。因此需要独立的精确参照。仅复制旧实现或要求能往返，均不足以证明正确舍入。这里给出数学反例和源码路径，未执行 Flurry 二进制。

## 5. 哪些优化值得先做

对工作区 `tmp/json_bench/data` 中五份 JSON 重新做词法统计。下表为输入分布，不是编译器跑分。文件未纳入仓库，列出 SHA-256 前 12 位便于识别样本。

| 文件名（省略 .json） | 摘要 | key ≤ 8 B | 字符串前缀 ≥ 32 B | 前缀中完整 32 B 块覆盖率 | 数字段 ≥ 8 位 | 数字段中完整 8 位块覆盖率 |
|---|---|---:|---:|---:|---:|---:|
| orders | e94eb03f3f28 | 100.0% | 50.0% | 62.6% | 8.3% | 19.3% |
| complex_api | 879333998ba2 | 85.0% | 29.4% | 54.1% | 26.6% | 40.6% |
| canada_geo | c8d64063c7e2 | 75.0% | 0.0% | 0.0% | 48.0% | 49.6% |
| pretty_events | 84a97c53c537 | 74.9% | 0.0% | 0.0% | 27.2% | 38.5% |
| deep_ast | 8ae5eb49269a | 24.0% | 2.6% | 8.7% | 38.4% | 66.3% |

按原始字节计数，key 不含引号，非 key 字符串前缀止于首个反斜杠或结束引号。数字段为字符串外的连续数字，整数、小数和指数分开。长度占比按出现次数计算，宽度 W 的块覆盖率为 `Σ floor(len/W) × W / Σ len`。它仅估计能整块跳过或规约的比例。短串也可能在第一次合法宽读内命中，0% 不表示 SIMD 无用。

这组数据支持同时做短 key 和长串两条路径。在 orders 上应单列短数字延迟，在 canada_geo 上应优先量化去掉重复数值扫描的收益。即使某个内核提速 s 倍，原耗时占比为 f 且其余不变时，整包加速也只有 `1 / (1 − f + f/s)`。0001 的历史剖面、指令数和体积目标应重新测量，不能从字节占比推出周期占比。

## 6. 推荐的交付顺序

1. **接通受检字节分类。** 在 `decode_hex_digit`、JSON 空白、数字和字符串停止条件上，对照线性匹配验证全部 256 个输入的拒绝、分支和载荷。先消除不完备枚举的无依据构造。把 `CompactMatchPlan` 与真实编码、守卫、失败续点对应起来，未证精确的部分继续执行原模式。在真实 sysroot 上比较冷、热缓存和一组不同名称、不同编码的用户定义。
2. **接通纯位区域。** 在已验证 IIR 仍保留模式、循环和位操作时提取区域，输出可含成功位及多个载荷，保留求值和写回边界。将已核验的计划送回真实 LLVM 发射，先验收 `parse_hex4_bytes`、代理对、UTF-8 编解码。用 IR 和目标汇编确认替换发生，并强制预算耗尽、禁用目标特性验证回退。
3. **提升首事件和有限窗口。** 先用同一机制生成字符串读写扫描、空白跨度和 ASCII 跳过，再验收完整 UTF-8 块验证。覆盖块前后每个位置、尾部截断、跨块错序、页面末尾、零长度、长反斜杠串、借用身份及故障分配器。对每个入口比较首错和游标，写出时比较整个可观察缓冲区。
4. **提升数字规约与静态字段分派。** 先证明语法、值、溢出和游标，再在整型边界、极端指数、舍入中点、负零、次正规数、转义 key、乱序和重复字段上做差分。保留真实 allocator 依赖、错误行和清理。用独立高精度参照验证浮点，分别验收格式化和解析。
5. **按实测差距增加后验规则。** 离线从热点寻找候选，规则按规范化映射和前提匹配，禁止按库名或函数名替换。用 Tier 0 声明数据即可开展前几步。已有 [FLV1](../../compiler/comptime_runtime/src/flat_value.rs) 与 [invoke_fn](../../compiler/comptime_vm/src/runtime_invoke.rs) 的限步 VM 调用，不能把它等同于已接通 0002 的 WASM 后端或 0003 的插件投影。自定义搜索策略经版本化快照提交候选，由编译器独立复核。

规则证明缓存绑定规则内容、规范化区域、IR 版本、观察投影、合法域、内存与行为前提、位宽、端序、指令语义及检查器版本。选优缓存另含 CPU 特性、规则包哈希、代价模型、预算与剖面摘要。规则加载时检查定理，应用时检查前提，最终还须验证组合后的计划及目标降码。搜索失败或超时保留已有合法代码。

0001 提到将 Reader 压到两个寄存器和缩小栈帧。可在证明 `base` 不被观察的局部区间只保留 `cur/end`，遇到别名可见的调用、返回或错误再按需同步。具体寄存器分配、冷路径外提、跨函数内联和栈槽复用由后续阶段决定。应在寄存器分配后检查代价，避免局部位指令减少却引入更多栈访问。

### 怎样判断可以删除手写实现

固定相同的输入契约、目标特性和优化级别，分别测逐步基准、仅机械优化、机械加规则包、旧手写实现。先在同一调用框架替换内核，再分别比较 UTF-8、JSON 的 `str` 与字节切片、typed 与 DOM、读与写。禁止把省略验证、改成借用或删减字段功能的收益计作指令优化。

记录周期/字节、短输入每次调用延迟、吞吐、热代码和常量表大小、栈帧与溢出访存、分配次数、冷编译时间和缓存命中成本。按目标与输入族报告多次测量的分布，使用留出的负载验证后验选择。0001 提出的吞吐、体积与栈帧全面胜出仍是验收目标。至少需要在拟替换的入口证明契约一致、显示真实生成路径并量化剩余差距，才能决定删除哪些手写内核。

## 附录 · 复算

以下三个实验相互独立，在仓库根目录以 Python 3 执行。第二个需要 Z3 的 Python 绑定，第三个需要前述本地样本。实验只检查模型与数据。

<details>
<summary>枚举 Unicode 标量的标准 UTF-8 编码，将完整码字接回根，自底向上合并相同转移行。输出应为 9 行、12 种列和四轮状态对数。</summary>

```python
from itertools import combinations

root = {}
for cp in range(0x110000):
    if 0xd800 <= cp <= 0xdfff:
        continue
    node, bs = root, chr(cp).encode("utf-8")
    for b in bs[:-1]:
        node = node.setdefault(b, {})
    node[bs[-1]] = root

rows = [None, (1,) * 256]  # State 0 accepts, state 1 rejects.
def intern(node):
    row = [1] * 256
    for b, child in node.items():
        row[b] = 0 if child is root else intern(child)
    key = tuple(row)
    if node is root:
        rows[0] = key
    elif key not in rows:
        rows.append(key)
    return rows.index(key)

intern(root)
print(len(rows), len(set(zip(*rows))))
pairs = {pair for pair in combinations(range(len(rows)), 2) if 1 not in pair}
for k in range(4):
    print(k, len(pairs))
    pairs = {tuple(sorted((p, q))) for a, b in pairs for p, q in zip(rows[a], rows[b])
             if p != q and 1 not in (p, q)}
```

</details>

<details>
<summary>按第 4 节表格顺序查询反例。应依次得到 unsat、sat、sat、unsat、unsat。</summary>

```python
import z3 as z

w = z.BitVec("w", 64)
x = w ^ 0x3030303030303030
high = 0x8080808080808080
m = ((x + 0x7676767676767676) | x) & high
bs = [z.Extract(i + 7, i, w) for i in range(0, 64, 8)]
r = z.Concat(*[z.If(z.UGT(b - 48, 9), z.BitVecVal(128, 8), z.BitVecVal(0, 8))
               for b in reversed(bs)])

def first(a):
    return a & -a

def second(a):
    return first(a & (a - 1))

dot = z.Or(*[z.And(first(r) == (128 << (8*i)), b == 46) for i, b in enumerate(bs)])
for claim in (first(m) == first(r), m == r, second(m) == second(r),
              z.Implies(dot, second(m) == second(r)), z.Implies((w & high) == 0, m == r)):
    solver = z.SolverFor("QF_BV")
    solver.set(timeout=6000)
    solver.add(z.Not(claim))
    print(solver.check())
```

</details>

<details>
<summary>复算第 5 节的词法分布。正则只对已解析通过的样本做计数。</summary>

```python
import hashlib
import json
import re
from pathlib import Path

token = re.compile(rb'"((?:[^"\\]|\\.)*)"[ \t\r\n]*(:)?|(-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)')
for name in ("orders", "complex_api", "canada_geo", "pretty_events", "deep_ast"):
    data = Path("tmp/json_bench/data", name + ".json").read_bytes()
    json.loads(data.decode("utf-8"))
    keys, prefixes, runs = [], [], []
    for match in token.finditer(data):
        s, colon, num = match.groups()
        if num is not None:
            runs.extend(map(len, re.findall(rb"\d+", num)))
        elif colon:
            keys.append(len(s))
        else:
            prefixes.append(len(s.split(b"\\", 1)[0]))
    def pct(n, d):
        return f"{100*n/d:.1f}%" if d else "-"
    print(name, hashlib.sha256(data).hexdigest()[:12],
          pct(sum(k <= 8 for k in keys), len(keys)),
          pct(sum(p >= 32 for p in prefixes), len(prefixes)),
          pct(sum(p // 32 * 32 for p in prefixes), sum(prefixes)),
          pct(sum(r >= 8 for r in runs), len(runs)),
          pct(sum(r // 8 * 8 for r in runs), sum(runs)))
```

</details>
