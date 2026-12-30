# Neo 原生后端的 Lean 模型

**现有模型和证明已通过 Lean 4.36.0 检查。** 本轮对照的 Neo 源码版本为 `2d6ba776d597e83e5fa2e920a67ad98bce3757e1`。入口为 [Flurry.Neo](Flurry/Neo.lean)，命名空间为 `Flurry.Neo`。本目录原有的 `Flurry` 入口保持独立。没有改动编译器、库、提案或构建依赖。

目标是对每个已实例化、合法的 host IIR 程序，在相同入口参数、环境、可见内存及允许的外部行为下，证明由自举 Neo 实际生成并装载的程序只产生源程序允许的行为。当前工作包括可执行模型、局部定理、反例和带前提的组合定理。**尚未建立该全称命题**。

## 从一次执行读起

1. [Capture](Flurry/Neo/Pipeline/Capture.lean) 的 `Example.source_to_fetched` 使用单参数 u64 恒等函数。输入有 IIR 热列和 Flow 热冷列、区域、状态端口及返回包。两份样例由手工构造。符号、池、类型环境、源位置和外部服务由调用者提供。
2. [Replay](Flurry/Neo/Pipeline/Replay.lean) 的 `replay` 检查程序，从入口递归降码，核对中端变换，按单元选择 TPDE 或 Mach，再对静态映像的入口字节做逐字节回读。失败和深度耗尽都不会生成可运行产物。匹配多个快照时严格比较列表长度，禁止遗失末尾的变换。
3. [Identity](Flurry/Neo/Pipeline/Identity.lean) 的 `fetched` 给出 x86-64 的 `48 89 f8 c3` 和 AArch64 的 `c0 03 5f d6`。这两个字节串也出现在下文实测的 max-opt 产物中。TPDE 实际还会生成跳转或栈帧指令。入口按函数调用解释，调用者已完成栈与返回地址准备。这里使用无栈访问的函数体，未建模内核进程入口。
4. [Refinement](Flurry/Neo/Pipeline/Refinement.lean) 的 `Witness.host_refines` 对任意初始内存及满足 `x + y < 2^64` 的两个无符号参数，比较检查加法与两份给定的已分配 Mach 叶函数。它没有从选择器和分配器推导出这两份函数。[Witness](Flurry/Neo/Pipeline/Witness.lean) 保留了最大值加一的反例。缺少范围证明时，回绕加法无法交付源端所要求的溢出陷阱。
5. [Preservation](Flurry/Neo/Pipeline/Preservation.lean) 中 `replay_facts` 只提取实际成功路径上的事实。`conditional_preservation` 还要求为降码、优化、选择、每个非恒等 Mach 变换及发码提供模拟关系。TPDE 路径需要证明区域投影正确和字节执行实现符号产品。`BackendProof` 将义务绑定到本次请求、目标和产物。仅有快照相等、表项一致或结构检查通过，均不能交付这些证明。

## 已经消除的证明前提

- [Lower.Tree.sound](Flurry/Neo/Lower/Preserve.lean) 在双参数、单函数、同符号的 64 位整数表达式上，按前序检查 IIR 引用、按求值顺序核对 Flow 输出。检查接受后，任意深度的加、减、乘树和常量都保持正常结果、内部节点溢出和初始内存。共享子表达式按实际引用次数展开。
- [Projection.replayed](Flurry/Neo/Pipeline/ProjectionNative.lean) 对所有成功的直接重放，从投影前的 Flow 证明到发布后回读的字节。参数为符合入口元数的 64 位字，无隐含环境。[x86-64](Flurry/Neo/X86/RunTPDE.lean) 和 [AArch64](Flurry/Neo/TPDE/ArmRun.lean) 分别验证调用约定、每条指令的字节执行、返回和内存保持。当前仅接受无栈、无溢出槽的直线代码。直接路径仍拒绝一般带溢出陷阱的整数运算。
- [Schedule.Semantics](Flurry/Neo/Schedule/Semantics.lean) 在调度依赖检查、操作数和控制流保护条件下证明 Mach 调度前后的双向精化。固定位置的调用和访存仍可出现。[finish_refines](Flurry/Neo/Schedule/Semantics.lean) 还可消去只改变分配元数据的变换。物理机器码正确性另行证明。
- [Optimizing.source_to_fetched](Flurry/Neo/Pipeline/Optimizing.lean) 为检查加法的两个目标构造了完整的 O3 请求、列快照、分配前后状态和逐阶段证明。量词覆盖任意初始内存及和小于 2^64 的两个无符号数。此例使用手工列快照，中端各轮没有改变图。
- [ELFRead.fetch_origin](Flurry/Neo/Hydrate/ELFRead.lean) 从同一份静态 ELF64 文件读取符号、名字、节和可执行装载段，证明返回的字节与文件偏移一致。要求保留符号表，拒绝不一致的地址和可写代码段。程序入口约定、内核装载和动态链接仍在证明范围外。

## 精化关系与内存

[Behavior](Flurry/Neo/Pipeline/Behavior.lean) 要求保留可启动的输入。对于目标执行的每段可观察前缀、退出、发散及卡死，源端都必须有对应行为。退出带完整可见内存、事件顺序以及正常值、错误行或陷阱。发散可包含无限事件，也允许有限事件后无限静默。[Simulation](Flurry/Neo/Pipeline/Simulation.lean) 用递减自然数排除目标无限空转。[Finite](Flurry/Neo/Pipeline/Finite.lean) 允许多个合法初始寄存器文件，要求确定性机器从每个初态完成。选择输入范围时只限制起点。

采用 [Proposal 0015 v0.1，2026-12-28](../docs/proposal/0015-memory-and-concurrency-model.md) 作为实验性假设。它仍在讨论。模型的附加限制只界定定理适用域。

- [Memory](Flurry/Neo/Memory.lean) 采用 64 位地址、小端字节、存储身份、世代与偏移。权限、初始化、移动、清理义务和指针来源分开检查。地址复用不复活旧指针。私有帧被投影掉之前需要无逃逸依据。整数恢复指针、前端类型与 Copy 判据、跨寄存器和事件的所有逃逸尚未闭合。
- [Concurrency](Flurry/Neo/Concurrency.lean) 在执行图上定义先行发生、读取来源、逐对象修改序、顺序一致序及普通访问的冲突条件。consume 按 acquire 归一化。按提案第 5 节限制 CAS 失败序的读强度。成功 release 配失败 acquire 的例子保留了和库排序判据的差异。
- [Litmus](Flurry/Neo/Concurrency/Litmus.lean) 包含发布、交接与存储缓冲等例子。[Serial](Flurry/Neo/Concurrency/Serial.lean) 的串行化要求有限事件及 `SerialFragment` 条件。混合顺序一致读、弱栅栏配对、凭空产生的值和公平性仍开放。普通非 volatile 访问不进入 Core 事件轨迹。`preserves_channel` 只能传递已有的执行图解释，无法据此推出两种硬件的全部弱内存行为正确。

## 对照 Neo 实现

| Neo 源码位置，均相对 compiler-neo | 模型入口与已表达的契约 | 尚待闭合 |
| --- | --- | --- |
| `iir/src/{unit,views,verify_operands}.fl` | [IIR](Flurry/Neo/IIR.lean) 的指令包、类型环境、后序依赖、作用域、求值栈、调用、清理和效应 | 复杂模式、按引用调用、聚合内存、赋值清理与所有效应分派 |
| `flow_ir/src/{graph,ops,verify}.fl` | [Flow](Flurry/Neo/Flow.lean) 的列解码、支配、状态链、区域、gamma 和 theta、执行证书 | 外部服务实现、浮点与 SIMD 的逐目标精确语义、原子事件图接线 |
| `mach_ir/src/ir.fl` 和两端 `isel.fl` | [Mach](Flurry/Neo/Mach.lean) 的平面表、操作数、边参数、CFG、虚拟和物理位置、指令求值 | 全部复合指令、浮点、目标特有隐式状态和实际调用边界 |
| `flow_ir/src/native_lower*.fl` | [Lower](Flurry/Neo/Lower.lean) 的递归降码、内存访问、双参数 64 位有符号和无符号检查加减乘，含陷阱 | 多单元递归、完整控制流、聚合、清理和效应 ABI。部分路径显式拒绝 |
| `driver/src/native_inline.fl` | [FlowOpt](Flurry/Neo/FlowOpt.lean) 的调度重放、常量传播、内存重写、循环与代数规则 | 一般跨区域变换、内联和向量化的整图语义保持 |
| `target_*/src/{abi,regs}.fl` 与 `flow_ir/src/abi.fl` | [ABI](Flurry/Neo/ABI.lean)、[Agreement](Flurry/Neo/Pipeline/Agreement.lean) 和 [PrivateReturn](Flurry/Neo/Pipeline/PrivateReturn.lean) 的分类、调用端口、可变参数、错误存储、隐藏结果与私有返回 | 全部跨单元调用点的一致性、实际栈建立与回收 |
| `driver/src/native_pipeline_codegen.fl` | [Driver](Flurry/Neo/Pipeline/Driver.lean) 的分流、x86 基线 SIMD 回退和分配前后顺序。[TPDE](Flurry/Neo/TPDE.lean) 检查直线 64 位回绕整数、缓存、溢出槽、立即数和符号结果 | 一般 TPDE 控制流和任意帧的机器码证明。入口重放只接受无栈叶函数 |
| `target_*/src/isel.fl`、`mach_ir/src/{ddg,ra_verify}.fl` | [Select](Flurry/Neo/Select.lean)、[Schedule](Flurry/Neo/Schedule.lean) 和 [Allocation](Flurry/Neo/Allocation.lean) 的标量选择、检查加减、寻址、调度依赖、CFG 证书及分配前后路径 | 调度的真实指令读写集，别名、重物化和活跃区间的来源，分配器总能生成有效证书的证明 |
| `target_*/src/emit_mach.fl` | [X86](Flurry/Neo/X86.lean) 与 [ARM](Flurry/Neo/ARM.lean) 的部分编码、译码、分支修补、字节执行和返回 | 完整调用、SIMD、原子和所有目标操作。指令语义本身仍须独立核对 |
| `driver/src/native_rt.fl`、`pipeline/src/facts.fl` | [Runtime](Flurry/Neo/Runtime.lean) 的效应请求、续延、异步交接、回收、栈布局和界限证书 | 回调实现和合成运行时代码的对应 |
| `hydrate/src`、`driver/src/native_pipeline_hydrate.fl` | [Hydrate](Flurry/Neo/Hydrate.lean) 的静态符号、GC、ICF、IPRA、布局、重定位与 ELF／Mach-O 装载视图 | 完整文件元数据、动态链接、自动跳板、签名及真实系统加载器 |

IIR、Flow、x86-64 Mach、AArch64 Mach 四张表有 85、65、361、124 个操作标签。IIR 保留 31 作为投影后的宿主操作，84 和 85 分别携带 intrinsic 与 builtin 的绑定。模型校验三种包形状并区分外部服务，具体目标操作的可用性和签名仍由外部世界提供。[CheckedMul](Flurry/Neo/Mach/CheckedMul.lean) 验证了 AArch64 的 `muls_checked` 按两倍位宽加符号位解包。[发射与执行证明](Flurry/Neo/ARM/CheckedMul.lean) 覆盖 8、16、32、64 位的有符号和无符号乘法。原始指令 `BRK #1` 交付 `abort`，Mach 交付 `overflow`。[raw_refines_iff](Flurry/Neo/ARM/CheckedMulRefinement.lean) 证明该叶函数在原始观察下精化的充要条件是输入域排除溢出。若另有精确的陷阱位置和原因映射，`site_refines` 给出全输入结论。目前没有证明 Neo 实际发布了该映射。未定义的后继、拒绝操作及外部服务是不同边界。完整枚举不能代替操作语义。模型没有对自举编译器自身的构建、宿主系统或实际硬件给出正确性结论。

## 需要核实的差异

| 位置 | 复核方向 |
| --- | --- |
| [Lower.Access](Flurry/Neo/Lower/Access.lean) | [指针索引检查](../compiler-neo/iir/src/verify_operands.fl#L91) 要求结果是元素类型。[降码末支](../compiler-neo/flow_ir/src/native_lower_aggregates.fl#L2720) 发出地址计算。需核实后续是否另有读取及该路径是否可达 |
| [ABI.Classify](Flurry/Neo/ABI/Classify.lean) | Darwin 匿名大聚合的 Flow 分类与目标分类适用不同传递方式 |
| [ABI.Returns](Flurry/Neo/ABI/Returns.lean) | AArch64 普通返回包 `[3,24,32]` 按活动宽度取三字，调用端按总宽度取四字。需证明包可达性与未使用字的要求 |
| [ARM.Fixups](Flurry/Neo/ARM/Fixups.lean) | 对 AL 求逆仍是 AL。普通反向条件远跳扩展只覆盖条件码小于 14 的分支 |
| [Runtime.Bounds](Flurry/Neo/Runtime/Bounds.lean) | 32 字节挂起参数对应的预算为 128 字节，AArch64 上下文切换帧为 176 字节。其他计费、容量检查及应答尺寸不匹配时的清理仍需对应 |

这些都是模型对照线索，尚无真实程序复现。本次没有修改 Neo 行为或语言契约。

## 核验入口

在 Linux 的 `formal/` 目录运行以下命令。需要 Python 3 和仓库指定的 Lean 4.36.0。

```sh
python3 -B neo_check.py
```

[串行检查器](neo_check.py) 先运行 [源码检查](neo_sources.py)，再按依赖顺序将所有模块编译到独立的临时目录，最后运行 [NeoAudit](NeoAudit.lean)。每个 Lean 进程使用 `-j1 -M3072 -DwarningAsError=true`，限时 180 秒。检查器每 0.1 秒采样进程常驻内存和系统可用内存。常驻内存超过 3 GiB 或系统可用内存低于 5 GiB 与总内存 10% 中较大者时停止。此保护仅适用于这个脚本启动的检查。

只核对源码可用 `python3 -B neo_sources.py`。它在临时目录重建四张操作表和八种 ABI 寄存器描述，检查入口可达性、导入环和常见占位记号。提取器依赖源码格式。表项一致无法证明分类、传参或发码符合具体实现。

在 `formal/` 目录可用 `lake build Flurry.Neo` 构建聚合入口。已有 Lake 构建缓存时，可单独复查公理依赖。

```sh
lake env lean -j1 -M3072 -DwarningAsError=true NeoAudit.lean
```

审计按定义所在的模块筛选定理，包含私有声明和 Lean 自动生成的引理。传递依赖只使用 `propext`、`Classical.choice`、`Quot.sound`。审计还逐项输出关键定理的公理依赖。声明数量不衡量后端覆盖率，带前提的定理仍需逐项证明其前提。

## 从同一次 Neo 编译读回产物

在仓库根目录运行以下命令。构建脚本复制私有源码树，在已提交的列上采样。它会检查插入点，保留生产编译器源码，使用 luna_safe.py 限制内存与运行时间。采集器构建和单个样例编译均使用一个作业。构建采集器要求可用内存至少 12288 MiB，进程树上限 9216 MiB。采集叶函数要求可用内存至少 8192 MiB，进程树上限 2048 MiB。两种作业在运行中可用内存低于 6144 MiB 时均会终止。

```sh
python3 -B formal/capture/build.py target/cargo/release/luna formal/.lake/recording
python3 -B formal/capture/record.py formal/.lake/recording/luna formal/capture/leaf.fl identity x86_64 > formal/.lake/recording/AMD64.lean
python3 -B formal/capture/test_record.py
```

换成 aarch64 可采集另一目标。默认使用 max-opt 和 -O 1。追加 `--group Unoptimized -O 0` 生成独立命名空间。每次使用新工程缓存，`--sysroot-cache DIR` 仅复制已有 sysroot 镜像与索引，防止工程缓存命中导致采集点被跳过。源码版本、sysroot 与目标影响列内编号，复现时应比较完整文件。

[Recorded.verified](Flurry/Neo/Recorded/Proof.lean) 对两次 Linux 编译分别证明了原始 IIR 解码、整图降码、优化前后 Flow 行为、Mach 顺序与分配检查、发码和 ELF 符号读回。优化前后的 Flow 有一个 unit 节点从执行列表中删除，保留死标记。中端只采集了首尾两图，证明覆盖净效果。对任意合法 u64 参数和初始内存，函数返回相同值且内存不变。[RecordedMach](Flurry/Neo/Pipeline/RecordedMach.lean) 对同一条路径的每份 Mach 快照证明行为，分配后按实际寄存器位置解释。移动消除后继续按虚拟号解释会阻塞。

[Unoptimized.verified](Flurry/Neo/Recorded/Unoptimized/Proof.lean) 使用另一次真实编译。零优化下中端为空，因此可以检查完整的 Snapshot.check 和 replay。它通过最终字节相等复用目标执行证明。两个拒绝例覆盖缺失 Mach 路径与截断函数体。

采集器限制为受支持的单元和单代码段、无重定位的函数。模式表、带类型实参的特化和部分环境投递仍会被拒绝。采集器和编译器本身不在 Lean 的可信证明范围内。函数调用约定、入口参数和符号体有明确边界，以上结论不覆盖完整进程启动或任意源程序。

## Darwin ARM64 实测

采集时用 `aarch64 --system macos --group Darwin`。零优化变体使用 `--group DarwinO0 -O 0`，直接发码使用 `--group DarwinDirect --backend tpde -O 0`。三个组的程序均在 ARM64 Darwin 真机验签并执行，退出码为 42。Linux AArch64 文件仅计入 Lean 检查。

[MachORead.origin](Flurry/Neo/Hydrate/MachORead.lean) 通过 LC_SEGMENT_64、LC_SYMTAB 和 nlist_64 追溯唯一外部符号在可执行节中的文件字节。符号没有长度字段，读取长度由单次发码的产品提供。解析器限定为首两段是无节段和单节 __TEXT 的布局，核对权限、页对齐和范围。它不证明加载器、代码签名或后续动态修补正确。

[Darwin.verified](Flurry/Neo/Recorded/Darwin/Proof.lean) 覆盖三个实测 Mach-O 的 _identity。shared 证明其采集列与 Linux 同配置的列完全相同，generation 对两个优化后端请求按 Darwin ABI 重新发码。[直接发码](Flurry/Neo/Recorded/Direct/Arm.lean) 额外执行了到返回块的跳转。完整进程验收与叶函数精化的证明范围不同。[重名反例](../tmp/neo-formal-issues/macho-entry.md) 保留了修复前的 _main 查找歧义。旧版的三份真实镜像独立保存在 [Legacy](Flurry/Neo/Recorded/Darwin/Legacy.lean)，不参与当前版本的重采集。

[Darwin.Entry](Flurry/Neo/Recorded/Darwin/Entry.lean) 从重采集的三个恒等函数和一个加法程序检查 LC_MAIN、唯一外部 _main、局部 main 和启动包装函数内的 BL。四份镜像的入口文件偏移均为 656，调用从 0x100000298 跳到 0x1000002c0。branch 证明此指令更新 PC 和 X30，保持内存和空轨迹。该证明未执行包装函数中的栈序言和尾声。

## x86-64 私有栈帧

[PrivateStack](Flurry/Neo/X86/PrivateStack.lean) 在调用者已经提供返回地址、私有栈可用的前提下执行无前缀通用寄存器压栈和弹栈。保存槽记录地址、值和来源。弹栈核对栈顶地址，返回要求栈为空。该视图拒绝显式内存寻址，不能证明任意堆栈别名、跨调用访问或系统级栈溢出行为。

[Direct.frame_run](Flurry/Neo/Recorded/Direct/X86Frame.lean) 证明了从 Linux TPDE 产物读回的全部七条指令，包括经过跳转的帧恢复。对所有 64 位初始寄存器值、至少留有 8 字节的栈地址、任意合法 u64 参数和可见内存，RSP、RBP 和内存恢复原值。以 `x86_64 --group Direct --backend tpde -O 0` 重新采集。直接发码证明从实测列和 ELF 字节分别出发，现有无帧 directBytes 仍无法复建这个帧。

## 双参数检查加法

[实测输入](capture/sum.fl) 的两个参数均为 u64。[Source](Flurry/Neo/Recorded/Sum/Source.lean) 证明带块尾表达式的 IIR 执行，保留各目标的符号编号。[Flow](Flurry/Neo/Recorded/Sum/Flow.lean) 检查优化前后的整图列和执行。[Mach](Flurry/Neo/Recorded/Sum/Mach.lean) 逐份解释实测快照，寄存器分配后改用物理位置，立即数仍携带检查宽度和符号属性。[Stages](Flurry/Neo/Recorded/Sum/Stages.lean) 检查 Mach 阶段顺序、ABI、分配和发码。x86-64 的 [CheckedLeaf](Flurry/Neo/X86/CheckedLeaf.lean) 逆序计算到共享 UD2 的跳转距离，保留 ADD 产生的标志，并检查完整字节流可解码。

[verified](Flurry/Neo/Recorded/Sum/Verified.lean) 对任意两个 u64 参数和任意初始内存证明了从 IIR 到实测 Mach 各阶段的精化。相加不溢出时结论延伸至从两个 Linux ELF 和 Darwin ARM64 Mach-O 读回的指令。[raw_iff](Flurry/Neo/Recorded/Sum/Proof.lean) 给出了精确终止原因下该范围前提的必要性。[溢出反例](../tmp/neo-formal-issues/checked-add.md) 包含真机复核和降码元数据差异。

[Located.lower](Flurry/Neo/Lower/Located.lean) 在原有标量构图器上交付诊断位置和区域纯度，重新检查整图。对于无调用、无内存效应、无资源动作且没有易失访问的运行时标量叶函数，从 P5 起按 [验证器的控制规则](../compiler-neo/verify/src/purity_stack.fl) 限制纯度。该片段依赖 IIR 中已有的行为事实，尚未重建前端验证证书。缺少摘要时的回退规则与使用证书的路径分开建模。[recorded_lower](Flurry/Neo/Recorded/Located.lean) 重建了加法和恒等函数在两个架构上的优化前整图。加法的源位置来自 IIR 第 2 行，根区域为 P4。

[DeadUnit.validate](Flurry/Neo/FlowOpt/DeadUnit.lean) 从优化前图自行读取调度表、算术行与末尾返回。它检查单区域的首个 const_unit 未被读取，并要求优化后仅改变该节点的 dead 位、调度与失效 epoch。[ScalarRun.run](Flurry/Neo/FlowOpt/ScalarRun.lean) 逐步证明余下任意长度的标量算术和返回，保留首次失败原因、内存和轨迹。证明允许时钟和寄存器文件不同，因此检查器排除了时钟读取、弱原子操作和其他服务调用。[实测应用与拒绝例](Flurry/Neo/Recorded/Optimized.lean) 覆盖恒等函数与加法，保留整图冷列比较。该结论覆盖两个采集点之间的净变化，未推断中间各个 pass 的图。

[Endpoint.check](Flurry/Neo/Pipeline/Endpoint.lean) 把原始 IIR 解码、带位置的降码、两张实测 Flow 图、净变化验证、全部 Mach 记录、发码和按符号读回放在同一检查中。ELF 使用目标架构和符号，Darwin ARM64 使用带下划线的符号和已生成的字节数。检查成功可提取寄存器分配证书。另由 Chain 沿实测顺序逐个证明 Mach 执行视图之间的精化，覆盖重复出现的快照。[leaf_verified 和 Sum.via_capture](Flurry/Neo/Recorded/Endpoint.lean) 对 O1 的三种主机目标分别给出了完整组合，恒等函数接受任意 u64，加法精确原始终止原因要求结果可表示。证明入口是叶函数的调用 ABI，未覆盖进程启动代码、操作系统加载器或前端构造证书的过程。

[Sum.all_words](Flurry/Neo/Recorded/Sum/Attribution.lean) 另外证明了带外部故障位置表的观察结果。x86-64 的 UD2 在偏移 9，模型完成解码后 PC 为 11。ARM64 的 BRK #1 在偏移 8，PC 保持为 8。只有终止原因、指令和位置同时匹配时，观察器才交付 overflow。此时任意两个 u64 参数均可沿所有实测 Mach 步骤精化至读回的指令。截断指令及错误位置保留原始原因。这个表只用于证明，未假定操作系统或运行时自带该表。

[Recovery.recover](Flurry/Neo/Recorded/Recovery.lean) 只接收单次采集、驱动选项和 IIR 递归深度。它解码两张图和有序 Mach 路径，重新发码，再检查全部输入和目标文件。sound、complete 与 unique 证明在默认分配和调度参数下，重建与检查一致，合格的计划唯一。identity 和 sum 分别覆盖三个目标。from_recording 使用恢复出的字节连接两种终止观察。

要重采集并比较当前版本的 12 个样例，可在仓库根目录运行以下命令。可选参数 `--sysroot-cache DIR` 指向一个含各目标配套镜像的只读缓存目录。每个批次会创建私有的 sysroot 缓存。单个样例采集成功后，仅把 sysroot 的 .up.flimg、.up.flres 和 .sysroot.flst 复制回该缓存。每次编译仍使用独立的临时工程缓存，防止工程回执跳过采集。检查器不会运行生成的程序。

```sh
python3 -B formal/capture/recheck.py formal/.lake/recording/luna
```
