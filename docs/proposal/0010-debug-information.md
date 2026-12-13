# Proposal 0010 — Flurry 原生调试符号与源码定位

2026-12-13 · 分阶段实现 · 配套 [FL3 链接名](0009-symbol-mangling.md)。第 7 节是独立的 LLVM 21 实验。

**当前范围**　Luna 的原生生成支持 `-g`、`-g0`、`--debug-info none|lines|full` 和可重复的 `--remap-path-prefix FROM=TO`。在 Linux ELF 上验证了 LLVM 21 的 DWARF 5。默认为 `none`。调试构建使用实际源码路径，发布前可用前缀映射移除本机目录。编译期展开位置追溯到当前 body 的原始位置，列号以 UTF-8 字节计。上游包镜像缺少位置重定位信息时，调试构建重新分析上游源码。对象缓存分别检查行列和绑定名字。

`full` 当前支持源码子程序、IIR 块、具名参数和简单局部绑定。支持标量、指针和能完整描述字段的普通结构体、记录与结构元组。指针保留已知的标量目标类型，其他目标暂不展开。结构体大小、对齐和成员偏移从当前 LLVM 模块的目标布局读取，完整调试缓存包含字段名与类型。提升的闭包、效应处理器和计算体以人工子程序关联源码，编译器生成的清理函数不借用父函数位置。可用 `break demo.fl:3` 或精确的链接名设断点。LLVM 优化后没有可证位置的值可能显示为不可用。枚举、按位打包的结构体、完整资源失效区间、全局变量、捕获环境的变量位置与 Flurry 实例索引仍待实现。下文描述完整目标。

调试器要回答三个问题。**这条指令来自哪里？此刻可以观察哪些值？哪些源码实例可能执行到这里？** 第一个问题需要行表与内联链，第二个需要作用域、表示和有效位置区间，第三个需要保留单态共享前的关系。三者的精度可以不同。

例如对提案 0009 中 `demo.math.bump` 的加法设断点，期望在加法之前看见参数 `x`。结果 `y` 只在赋值成功后出现。如果优化把加法内联到调用者中，仍应能同时找到这两个位置。

```text
demo.math.bump   /src/demo/math.fl:2:15
  inlined into main   /src/demo/main.fl:7:9
```

## 1. 用户可选的交付内容

调试级别与优化级别正交，`--build-mode` 仍是[按包提供的编译期输入](../../library/build/README.md)。开关调试信息不改变它的值，不改变类型身份、控制 ABI、单态共享、资源清理或链接名。

| 拟议选项 | 交付与保证 |
|---|---|
| `--debug-info none` 或 `-g0` | 建议维持现有默认。不加载可选调试信息接口，不生成调试索引。正常链接仍需符号，运行时需要的展开信息独立保留 |
| `--debug-info lines` | 文件、行列、语句位置、可恢复的内联来源。保留可用的物理符号表供栈解析。不保证提供变量、完整类型或独立的函数调试条目 |
| `--debug-info full` 或 `-g` | 增加函数、参数与局部绑定、全局存储、类型、作用域、可证的位置区间和 Flurry 实例关系。优化后允许值不可用 |
| `--debug-output embedded` 或 `--debug-output separate` | 最终镜像的存放策略。ELF 默认嵌入，分离模式另交付匹配的调试文件。对象和 bitcode 保留供后续链接的调试描述 |
| `--remap-path-prefix FROM=TO` | 可重复，按路径组件最长匹配，同长冲突报错。仅改产物中的调试路径，不影响语言可观察的文件名、宏输入或解析 |

适用于 `build`、`run`、原生 `test` 和相应 LLVM／汇编 dump。仅对最终链接产物接受显式分离请求。对语法 dump、纯检查、解释器、冲突选项或目标不支持的组合，显式请求给出诊断。无调试信息、生成后拆分、删除普通符号是三个操作，不隐式等同。

Linux ELF 上 `--debug-output embedded` 为默认值。`--debug-output separate` 要求开启调试信息并生成最终链接镜像，使用 `llvm-objcopy` 将调试节移至同目录的 `<镜像名>.debug` 并写入 GNU debug link。发布前校验 CRC 与 build ID。查询通过 `llvm-symbolizer` 获取地址与内联栈，通过 `llvm-nm` 查找有物理符号的入口和范围。查找工具时优先选择带 `-21` 的程序名，再尝试无版本后缀的程序名。查询分离产物时，将镜像和调试文件放在同一目录，缺失或错配会报错。当前不支持仅靠抽象定义或内联点反查名字。

```sh
luna build . -o demo --opt-level 2 -g --debug-output separate
luna symbolize --object demo --address 0x401132
luna symbolize --object demo --lookup demo.math.bump
```

- 地址查询默认输入链接虚拟地址。运行时程序计数器（PC）需要模块标识和加载偏移，先选择对应镜像并扣除 load bias。可重定位对象要求节与节内偏移。采样 PC 与调用返回地址分开处理，不能无条件减一。
- 名字查询返回匹配的源码定义、精确链接名和全部有效地址区间，包括内联点。仅有抽象定义就标明“无独立入口”。多个实例、不同包版本或链接折叠造成多解时展示全部候选，用户可再选。没有完整来源时只做可证明的 FL3 路径匹配。
- 先找匹配的原生调试记录，再查镜像和已配对调试文件中的物理符号及 FL3，最后显示模块和偏移。可以只有行列没有函数名，也可以只有函数名没有行列。禁止用相邻函数、未知版索引或本地同名源码补猜。

## 2. 从文件到指令

当前 `ColdMetaStore` 有文件行首表、声明路径和反射位置，`BodyIr` 有 `SourceRange` 和 `expansions`，`IirUnit` 有 `spans` 和局部元数据。仅靠 `scope_depth` 无法区分两个同深度兄弟块。生成位置的 `start == u32::MAX` 是指向所属 body 的索引，不能交给文件行表，更不能在丢弃 body 后当作普通位置使用。

按 [FCU 冷数据旁表](../compilation/dod-and-parallelism.md)组织。下列记录是传递契约，表内下标只在所属单元有效。持久化时把文件与外部引用重定位到各自的稳定键。

| 记录 | 所有者与必需字段 |
|---|---|
| `SourceFile` | 源码准备层保存逻辑包、包内逻辑路径、内容校验和、字节长度、行首表及生成来源。区分同路径的不同输入 |
| `SourceSite` | 文件、文件内 UTF-8 字节半开区间、展开父链、原文位置、使用位置、生成角色。无来源用显式空值 |
| `Scope` | 词法父节点、所属函数、种类和定义范围。内联调用链与词法父链分存 |
| `Binding` | 声明点、名字、所属 scope、源类型与替换、参数序号或局部位置、投影和捕获来源。遮蔽产生新绑定 |
| `InstructionSite` | 从 IIR 操作到 site、scope、语句角色、同一行分支区分量和真实内联链的映射。生成的清理和转接有独立角色 |
| `ValueEvent` | 具体发射点前后、绑定、字段片段、值／地址／常量／失效及原因。发射点可在控制流边上 |
| `FunctionOrigin` | FL3 记录、原始定义、逻辑实例集合、物理参数到源绑定的映射、人工辅助项和关联入口 |

**持久化文件内坐标。** 在源码映射有效时把全局字节位置拆成文件与局部偏移。若前端归一过 BOM 或 CRLF，保留到原文件的偏移映射。行列从 1 开始，列按原文 UTF-8 字节计，制表符占一个字节。编辑器显示列另行转换。未知列用 0，目标字段装不下时同样置为未知。无来源可以不设位置，不把所有合成代码归给第 1 行。越界、跨文件的单个区间或循环展开链属于损坏数据。

**保留两种调用关系。** 宏、派生、quote 与模板保留生成者和使用点。普通生成代码默认停在最近可操作的用户使用点，来自用户实参的代码优先指向实参原文。真实函数体内联把被调者位置留在最内层，沿 `inlinedAt` 回到调用者。展开本身不创建虚假的运行时帧。纯 comptime 求值只参与来源说明，已经消去的代码没有可执行断点。

**降码同步维护。** 在 `BodyIr` 丢弃之前转存来源与词法树，IIR 拆分、克隆、合并和清除操作同步变换旁表。多个互斥来源合并后只保留共同可证的位置，缺少共同位置就标为隐式。合成检查指向引发检查的表达式，隐式清理关联真实退出点和被清理绑定，用户 Drop 正文仍指向自己的定义。行表的有效范围最终由机器代码决定。

## 3. 变量、类型与资源状态

值跟踪以[初始化与移动](../resource-management/moves-and-initialization.md)的检查结果为准。验证器负责判定状态，调试后端消费事件，不重新做一套所有权推断。机器地址还有效不代表原绑定仍持有值。

| 事件 | 发射行为 |
|---|---|
| 进入函数 | 把可用的源码实参与实际载体绑定。保留源参数顺序，隐式环境、evidence、返回缓冲区和执行上下文标为人工参数或隐藏 |
| 初始化、覆盖、模式绑定 | 在成功交付后建立位置。匹配失败或初始化失败的边不能发布本次新值。覆盖期间按实际旧值失效与新值建立的两个事件处理 |
| Copy、移动、局部移出 | 已验证的 Copy 保留来源位置。移动结束来源区间。部分移出停止整值展示，仅保留可独立定位的剩余字段。重新初始化后才能恢复对应片段 |
| 分支、循环和汇合 | 各前驱单独传递有效性。只有共同有效且位置等价，或有真实合流值／可描述的分段位置时才发布。没有依据则终止旧区间 |
| Drop、作用域退出、槽复用 | 在责任转交或失效处结束旧绑定。用户析构函数可在自己的作用域观察其合法接收者。不得把后一个绑定的内容显示在旧名字下 |
| 优化、尾调用、内联 | 允许寄存器、栈、常量、分片或不可用。只有实际内联记录才展开内联帧。没有机器位置就不展示旧值，不能为调试插入一次额外求值或延长资源寿命 |

例如聚合的 `a` 字段已移动、`b` 仍有效。先使整值位置失效，再按布局描述 `b` 的片段。如果某条路径重新初始化 `a` 而另一条没有，汇合处不能仅凭复用的栈槽恢复整个聚合。原生格式无法精确表达时宁可整值不可用。只有能对应最终 PC 的状态证据才能进一步标成“已移出”，缺证据统一显示“不可用”。

### 类型信息必须与实际布局相符

以已验证的逻辑类型、依赖槽映射和目标布局共同构造调试类型。按规范类型和布局复用，递归类型先登记前向节点再补全。只按 LLVM 类型、大小或 `type_id` 去重会丢失来源。不得调用被调试程序的格式化、判别、清理或环境取得方法来猜值。

| Flurry 构造 | 调试投影 |
|---|---|
| 基元、指针、数组、聚合、静态存储 | 记录位宽、符号、元素、偏移、对齐、地址空间和实际存储。静态量保留源名与链接名，TLS 使用目标支持的位置。无存储的常量只在能精确描述时提供常量值 |
| 别名、newtype、范式 | 别名可作阅读提示，newtype 有独立调试身份。范式保留头与实参，另给布局视图。元组的元素投影沿用普通结构信息 |
| `?T`、枚举、`!E T` | 消费本次目标选用的 tag、niche、空载荷、开放标签或其他判别计划。只展示已证实的活动分支。若需执行用户协议才能判别，显示原始表示和未知状态 |
| 位域、BitVec、动态大小类型 | 按目标端序、位偏移、有效宽度和可取得的动态长度解释。格式不支持时只给出可证实的容器与边界，不把 padding 当字段 |
| 闭包、动态接口、运行时依赖 | 捕获映射到真实环境及投影；分离的环境不伪造为本体字段。主体依赖具体 vtable 或环境而无法识别时展示接口和载体 |
| 错误、效应与恢复 | 错误按结果布局解释。effect 请求、handler、恢复、取消和清理转接标记角色及来源。普通 backtrace 只承诺真实机器帧和内联帧 |

[效应控制后端](../algebraic-effect-and-delimited-continuation/effect-abi.md)中的挂起 continuation 可能已离开当前机器栈。跨栈逻辑回溯需要额外的运行时帧描述和有效快照，单靠 DWARF 行表无法完成。本设计不改 OSDCU、C 边界、展开表或线程状态，也不引入调试专用运行时参数。

## 4. 共享入口和 Flurry 查询

`full` 为每个可发射物理主体创建一个具体子程序描述，`name` 取原始点分路径，`linkageName` 精确复用 [SymbolRecord](0009-symbol-mangling.md) 的 LLVM 名。外部固定名照录，合成 wrapper 和内部主体各有归属。不要把显示串再喂给 mangler。

假设两处调用分别交付 `alloc_a` 和 `alloc_b`，都走同一个统一指针入口。若只知道正在执行的 PC，调试器只能显示该入口的环境槽和可观察载体。即便当前构建只发现一个调用点，也不能把那个局部名字当作每次运行的固定对象。类似地，擦除后共享的 `*A`、`*B` 不可任选其一作为 DWARF 形参。共享主体采用共同可证的描述，必要时使用不透明类型。

**先使用标准调试信息。** 源码断点、行表、类型、变量位置和内联链由原生格式承载。Flurry 专有信息用一份可选的版本化索引补充，供 `luna symbolize` 或后续调试适配器读取。普通调试器不依赖此索引。建议第一版在 `full` 的 ELF 调试载体中置入非装载节 `.debug_flurry`。

```text
Header    (schema, target, symbol_format, image_id, table_directory)
Entry     (linkage, physical_digest, role, owner, instances[], ranges[])
Instance  (entry, declaration, source_types[], binding_to_slot[], choices[])
Origin    (definition, expansion_site, parent_origin, generation_kind)
CallSite  (caller, final_range, inline_chain, callee, possible_instances[])
```

- 编译时按 CGU 收集无地址记录，随对象或 bitcode 缓存，发布归档时按成员保留。链接后、剥离前依据最终符号、重定位结果与原生调试范围合并，不能拿 IIR 顺序推断地址。区间是节和相对起止偏移的半开区间，允许不连续、重叠和空集。被消去的入口不能宣称有独立地址。链接折叠与克隆保留候选集合。
- `CallSite` 只有在产物保留了能唯一对应的调用点证据时才填。调用点、内联链和实际参数映射足够时可缩小候选集。尾调用、间接调用、缺失帧或多义地址不得伪造确定实例。索引保存槽关系与来源，不持久化堆地址、帧地址、运行时对象内容或求解器状态。
- 表按规范键排序，字符串去重，表目录记录偏移、长度和条目数。读取前校验版本、目标、镜像标识、范围、引用及父链。未知或损坏的扩展只停用扩展，仍使用已验证的原生数据。显式要求产出索引却生成失败时构建失败，避免把残缺产物放入缓存。

## 5. FCU 和 LLVM 接线

### 按 CGU 创建和销毁

1. `luna` 的编译、测试、单模块输出和并行 CGU 入口共同传递调试策略。`fcu_iir::LlvmBuilderSink` 增加按模块、函数、位置和变量事件划分的接口。上游只传结构化数据与单元内句柄。LLVM metadata 引用不得跨 `LLVMContext` 或持久化。
2. `LlvmCapiBuilderSink::begin_module` 按需加载并核验 [LLVM-C 调试接口](https://llvm.org/doxygen/group__LLVMCCoreDebugInfo.html)，在该模块内创建 DIBuilder，写入调试元数据版本与目标格式标志。按编译单元创建 `DICompileUnit`，按逻辑文件复用 `DIFile`。不同源文件可在同一 CGU 中。真实的优化开关、producer 和重映射后的路径写入元数据，不透传整条命令行。
3. `emit_unit_body_unchecked` 定义函数后创建 `DISubprogram`，用 `LLVMSetSubprogram` 绑定。源码函数、真实辅助入口、仅外部声明分开处理。类型列表先放结果再放参数，人工参数不挤占用户参数序号。局部作用域使用词法块，跨文件位置保留实际文件。
4. `emit_inst` 递归进入子表达式时保存当前位置，返回、报错、切换基本块和生成辅助函数时恢复或清除。用 `LLVMDIBuilderCreateDebugLocation` 和 `LLVMSetCurrentDebugLocation2` 在发射指令前设置位置。合成序言、槽分配和跳板不继承上一条语句的位置。特别检查调用指令使用调用点而非最后一个实参的位置。
5. 对可持续用地址描述的值使用 `#dbg_declare`。会分段失效或改变位置的变量优先使用 `#dbg_value`、带解引用的地址表达式或片段。LLVM 21 走 `LLVMDIBuilderInsertDeclareRecord*` 和 `LLVMDIBuilderInsertDbgValueRecord*`。需要失效时在对应边发出 kill 记录，不能让一个覆盖整个作用域的地址声明重新暴露旧值。优化变换按 [LLVM 位置维护规则](https://llvm.org/docs/HowToUpdateDebugInfo.html)保留、合并或丢弃位置，变量终止规则见 [LLVM Source Level Debugging](https://llvm.org/docs/SourceLevelDebugging.html)。
6. `end_module` 必须在现有 pre-opt 验证之前执行一次 `LLVMDIBuilderFinalize`，即便关闭模块验证也要执行。补齐前向引用后才能输出 IR、bitcode 或目标文件。优化后再验证。失败路径销毁 builder 与上下文，不发布半成品。ThinLTO 导入时带上原始文件和内联链，最终再解析地址。

### 语言码的兼容边界

[LLVM 21 的 C 枚举](https://github.com/llvm/llvm-project/blob/llvmorg-21.1.0/llvm/include/llvm-c/DebugInfo.h)没有 Flurry 项。[对应实现](https://github.com/llvm/llvm-project/blob/llvmorg-21.1.0/llvm/lib/IR/DebugInfo.cpp#L963-L972)通过 switch 把枚举映射到 DWARF 语言码，不能传入任意供应商编号。建议首版 ELF 在该接口上使用 `LLVMDWARFSourceLanguageC` 兼容模式，并在 producer 与扩展索引中明确写 Flurry。未来有专用语言码及工具链支持后切换，变更调试格式版本。

这一选择会让部分调试器按 C 解释表达式或优先显示链接名。源码行断点、精确物理名断点和只读值查看是首版目标。点分名解析由 Luna 辅助，不能据此承诺通用调试器原生支持 Flurry 表达式、函数调用或求值。语言码不参与实际调用约定选择。

## 6. 产物、路径和缓存

| 目标 | 计划 |
|---|---|
| ELF，首版 | LLVM DWARF 5。链接时生成 build ID。分离模式先留存调试节与完整符号表，加入扩展并完成调试文件，再从镜像剥离调试节并写入 `.gnu_debuglink`。校验 build ID 与可用的 CRC，拒绝错配。见 [GDB 分离调试文件](https://sourceware.org/gdb/current/onlinedocs/gdb.html/Separate-Debug-Files.html) |
| Mach-O，后续 | DWARF 和 [dsymutil](https://llvm.org/docs/CommandGuide/dsymutil.html) 生成的 dSYM，按架构与 UUID 匹配。收集结束前保留所需对象 |
| Windows MSVC 目标，后续 | 由目标工具链传递 [CodeView 与 PDB](https://llvm.org/docs/PDB/index.html)，按 GUID 与 age 匹配。不能将 ELF 分离流程直接用于 PDB |
| 其他目标 | 由目标后端声明级别、格式和工具能力。显式请求未支持的输出时报告目标与缺少的能力 |

默认用可重定位的逻辑源码根区分包与生成来源，允许显式映射到开发者的文件系统。保留校验和用于提示源码不匹配。默认不嵌入源码全文、绝对构建目录、进程环境或任意 comptime 字符串。真实类型名、变量名和可观察常量仍可能出现在调试文件中，发布流程可以单独保管它。计算分离文件校验值后不得再改文件内容。

沿用[增量查询](../compilation/incremental-queries.md)的实际依赖规则，拆开语义复用与调试复用。

```text
CodeKey   = 原有代码生成输入 + FL3 版本及解析过的定义和引用契约
DebugKey  = 级别 + 格式与版本 + producer + 目标工具能力 + 实际输出的调试描述
ObjectKey = hash(CodeKey, DebugKey)
LinkKey   = hash(对象及归档输入, 链接选项, 分离与剥离策略, 扩展版本, 索引输入)
```

- `none` 使用固定空调试键。其余级别计入位置、行表、重映射结果、源码校验和及内联来源。仅 `full` 需要局部名字、作用域、类型和变量事件。只在链接后使用的实例索引独立失效。单独改变嵌入／分离策略，若对象内容不变可直接复用对象。
- 前面插入空行使行表失效，即使语义主体完全命中。重命名局部变量会使引用该名字的完整信息失效。若修改触及编译期读取的位置、属性或源码内容，还要按原规则使有关语义查询失效。
- `.flimg` 按需持久化可重定位的来源和绑定表，缺少所需级别时从源码恢复或重新生成。仅有旧镜像且无法恢复时指出包和缺失信息，不能拿反射位置冒充每条指令的来源。ThinLTO 缓存要区分调试输入，尤其是跨模块导入的来源。
- 当前 host 的 `.flbc` 分支使用 `LLVMWriteBitcodeToMemoryBuffer`。接入时还须实查产物中的模块摘要、模块哈希及链接器的导入记录。能读出 bitcode 不足以证明启用了 ThinLTO 或正确复用了导入缓存。
- 以临时文件生成并校验镜像和配对文件，最后发布同一代产物清单。缓存命中要检查所有请求的组成部分。分离文件丢失、截断或错配时重建受影响的交付步骤，禁止只因主程序存在就报命中。

## 7. 独立实验与后续验收

在 x86_64 Linux 上使用 LLVM 21.1.8 的 C API 构造提案 0009 的 `bump`，从 bitcode 生成对象，再与独立调用方链接。仅验证目标工具链可表达这些信息，未使用 Luna 编译 Flurry。以下地址以本次函数起点为零，不能作为其他构建的固定偏移。

| 实验 | 观察 |
|---|---|
| 无 DI、`LineTablesOnly`、`FullDebug`，均为 O0 | 三个对象的 `.text` 字节相同。两种 DI 均通过 `llvm-dwarfdump-21 --verify`，行表将 +2、+5 分别映到 `math.fl:2:15`、`math.fl:3:5` |
| 完整信息，O0 | `DW_AT_name` 是 `demo.math.bump`，`DW_AT_linkage_name` 是 FL3 全名。参数 `x` 在 [2,5) 可用，局部 `y` 在 [5,6) 可用。相同寄存器先后对应两个值 |
| 人工插入位置终止，O2 | 在加法后为 `x` 发出 `#dbg_value(i32 poison, !9, !DIExpression(), !12)`。对照组的 RDI 描述覆盖整个函数，实验组变为 [0,3)，返回处仅 `y` 在 RAX 中可用。两组 `.text` 一致。此处仅测试 kill 机制，正常的 `u32` 加法不要求移出 `x` |
| 两个模块经 `llvm-link-21` 合并后执行 `default<O2>` | `llvm-symbolizer-21 --functions=short --inlines` 返回开篇的两层位置，DWARF 含真实内联记录 |
| 独立 ThinLTO 链接，LLVM 21.1.8 与 LLD 23.1.5 | 两个模块分别经 `thinlto-pre-link<O2>`、`-module-summary -module-hash` 交给 LLD，复用同一缓存目录。只变更被调者的调试位置，内联帧行号依次为 2、3、2，调用点始终为 `main.fl:7:9`，缓存对象数依次为 2、4、4。两版 `.text` 相同 |
| 分离文件与 GDB 18.1 | 剥离镜像配正确文件后，`break math.fl:2` 和按完整链接名设断点均解析到 +2。`info scope` 能读取上述变量范围。GDB 提示忽略 `.debug_names`，`break demo.math.bump` 未解析。故障注入换成另一个文件后 CRC 不匹配，GDB 拒绝使用 |
| 仅行表并剥离普通符号 | 对主程序查询得到了文件与列，函数名为 `??`。显式对匹配的 `.debug` 查询 linkage 可读到 FL3。须区分[源码名查询与链接名查询](https://llvm.org/docs/CommandGuide/llvm-symbolizer.html) |

<details>
<summary>可复跑的最小完整信息向量</summary>

将下面的 IR 存为 `bump.ll`。它来自独立 DIBuilder 实验，文本只用于复现，Luna 的发射路径仍采用 LLVM-C。

```llvm
source_filename = "math.fl"
target triple = "x86_64-unknown-linux-gnu"

define fastcc i32 @_FL3FP4_demoM4_mathN4_bumpG0_Hu2lg3vc4ejhe5isyhjcos5aap6ocasxb(i32 %0) !dbg !4 {
entry:
    #dbg_value(i32 %0, !9, !DIExpression(), !11)
  %y = add i32 %0, 1, !dbg !12
    #dbg_value(i32 %y, !10, !DIExpression(), !12)
  ret i32 %y, !dbg !13
}

!llvm.module.flags = !{!0, !1}
!llvm.dbg.cu = !{!2}

!0 = !{i32 2, !"Debug Info Version", i32 3}
!1 = !{i32 2, !"Dwarf Version", i32 5}
!2 = distinct !DICompileUnit(language: DW_LANG_C, file: !3, producer: "Luna Flurry design probe", isOptimized: false, runtimeVersion: 0, emissionKind: FullDebug, splitDebugInlining: false)
!3 = !DIFile(filename: "math.fl", directory: "/src/demo")
!4 = distinct !DISubprogram(name: "demo.math.bump", linkageName: "_FL3FP4_demoM4_mathN4_bumpG0_Hu2lg3vc4ejhe5isyhjcos5aap6ocasxb", scope: !3, file: !3, line: 1, type: !5, scopeLine: 1, spFlags: DISPFlagDefinition, unit: !2, retainedNodes: !8)
!5 = !DISubroutineType(types: !6)
!6 = !{!7, !7}
!7 = !DIBasicType(name: "u32", size: 32, encoding: DW_ATE_unsigned)
!8 = !{!9, !10}
!9 = !DILocalVariable(name: "x", arg: 1, scope: !4, file: !3, line: 1, type: !7)
!10 = !DILocalVariable(name: "y", scope: !4, file: !3, line: 2, type: !7, align: 32)
!11 = !DILocation(line: 1, column: 13, scope: !4)
!12 = !DILocation(line: 2, column: 15, scope: !4)
!13 = !DILocation(line: 3, column: 5, scope: !4)
```

```sh
llvm-as-21 bump.ll -o bump.bc
llc-21 -O0 -filetype=obj bump.bc -o bump.o
llvm-dwarfdump-21 --verify bump.o
llvm-dwarfdump-21 --debug-info --debug-line bump.o
llvm-symbolizer-21 --obj=bump.o --functions=short 0x2 0x5
llvm-symbolizer-21 --obj=bump.o --functions=linkage 0x2
```

比较 O2 的失效行为时，在 `%y = add` 后插入表中的 kill 记录，再分别将两份 IR 交给 `opt-21 -passes='default<O2>,verify'` 和 `llc-21 -O2 -filetype=obj`。对比输出中的变量位置范围与机器指令，不能只看模块验证是否成功。

</details>

### 接入 Luna 后的验收顺序

1. **行表**。用真实 sysroot 的多文件工程、跨包调用、闭包、宏与模板验证路径和断点。包含同名文件、制表符、CRLF、多字节文字、无位置辅助指令、嵌套调用位置恢复。对照冷编、热加载、改空行和换 checkout。
2. **变量与类型**。在同一个可执行文件的不同 PC 检查参数、同名遮蔽、部分移动、失败初始化、分支恢复、捕获和 Drop。实际停下读取值，对照程序应有状态。覆盖常见布局、位域、错误和可选分支，不能仅检查元数据存在。
3. **共享与优化**。用真实的默认及两份自定义 allocator，验证入口数、调用点和无法唯一归因时的显示。覆盖错误与效应并存、恢复辅助项、O0 与 O2、跨 CGU 内联、ThinLTO、消去和折叠。开关调试信息后对照程序输出、资源清理顺序与外部 ABI。
4. **发布与恢复**。逐项检查分离文件、路径重映射、调试级别切换、旧缓存、错镜像、损坏扩展和缺失工具。报告编译耗时、峰值内存、对象与最终调试文件体积。Mach-O 和 Windows 必须各自完成目标工具链验收后才声明支持。
