# Proposal 0010 — Flurry 原生调试符号与源码定位

**语言：** [English](../../../../docs/proposal/0010-debug-information.md) · 简体中文

2026-12-13 · 分阶段实现 · 配套 [FL3 链接名](0009-symbol-mangling.md)。第 7 节是独立的 LLVM 21 实验。

**当前范围**　Luna 的原生代码生成已支持 `-g`、`-g0`、`--debug-info none|lines|full` 以及可重复指定的 `--remap-path-prefix FROM=TO`，并在 Linux ELF 上基于 LLVM 21 验证了 DWARF 5 输出。当前默认级别为 `none`。调试构建默认记录实际源码路径，发布前可通过路径前缀重映射移除本机目录。编译期展开位置可追溯回当前 body 的原始位置，列号按 UTF-8 字节计数。当上游包镜像（`.flimg`）缺少位置重定位信息时，调试构建会自动重新分析上游源码；对象缓存则分别校验行列坐标与局部绑定名字。

在 `full` 级别下，当前实现已支持源码子程序、IIR 词法块、具名形参与简单局部绑定；类型层面已支持标量、指针以及能够完整描述字段的普通结构体、记录与结构元组（指针保留已知的标量目标类型，其余复杂目标暂不展开）。结构体大小、对齐与成员偏移直接从当前 LLVM 模块的目标数据布局读取，完整调试缓存同步纳入字段名与字段类型。提升的闭包、效应处理器和计算体以人工子程序身份关联源码，编译器自动生成的清理函数不借用父函数位置。在调试器中已可用 `break demo.fl:3` 或精确 FL3 链接名设置断点；经 LLVM 优化后缺乏可证机器位置的值会如实显示为不可用。**尚未实现的特性**包括：枚举类型、按位打包结构体、完整资源失效区间、全局变量调试描述、捕获环境的变量位置以及 Flurry 逻辑实例扩展索引。下文阐述完整的设计目标与规范契约。

---

原生调试器归根结底需要准确回答三个问题：

1. **这条机器指令来自哪里？**（需要精确的行表与真实内联调用链）
2. **此刻可以安全观察哪些变量值？**（需要词法作用域、真实内存布局表示以及受所有权约束的有效位置区间）
3. **哪些 Flurry 源码实例可能正在执行这段代码？**（需要保留单态共享前的逻辑实例到物理入口映射）

这三个问题在成本、信息密度与优化抗性上各不相同，因此它们的精度可以分层独立控制。例如，对 [Proposal 0009](0009-symbol-mangling.md) 中的 `demo.math.bump` 的加法表达式设置断点时，开发者期望在加法执行前能观察到参数 `x`，而局部变量 `y` 只有在赋值成功交付后才变为可见；如果优化器将 `bump` 内联进了 `main`，单靠一个 PC 仍应能完整还原出内层源码位置与外层调用点：

```text
demo.math.bump   /src/demo/math.fl:2:15
  inlined into main   /src/demo/main.fl:7:9
```

---

## 1. 用户可选的交付内容

**核心不变量**：调试信息级别与优化级别完全正交。`--build-mode` 依然是[按包提供的编译期输入](../../../../library/build/README.md)；开启、降级或关闭调试信息**绝不改变 `--build-mode` 的值，也不得改变任何类型身份、控制流 ABI、单态共享决策、资源 Drop 清理顺序或 FL3 链接名**。同一份源码在相同优化级别下，开关调试信息应当产出语义等价且尽可能逐字节一致的机器指令（`.text`）。

| 拟议选项 | 交付内容与规范保证 |
|---|---|
| `--debug-info none` 或 `-g0` | 建议维持现有默认行为。不加载可选调试信息接口，不生成调试节或调试索引。正常链接所需的普通符号表仍保留，运行时异常处理或栈展开所需的展开表（unwind info）独立保留 |
| `--debug-info lines` | 生成文件、行号、列号、语句位置以及可恢复的真实内联来源；保留可用的物理符号表以支持栈回溯解析。不保证提供局部变量、完整类型树或独立的函数调试条目 |
| `--debug-info full` 或 `-g` | 在 `lines` 基础上增加完整子程序、形参与局部绑定、全局存储、类型布局、词法作用域、可证明的有效位置区间以及 Flurry 逻辑实例关系。高优化级别下允许被消除的值显示为不可用 |
| `--debug-output embedded` 或 `--debug-output separate` | 控制最终链接镜像中调试数据的存放方式。ELF 默认嵌入（`embedded`）；分离模式（`separate`）将调试数据拆出为匹配的独立调试文件。中间对象文件与 bitcode 始终保留供后续链接使用的调试描述 |
| `--remap-path-prefix FROM=TO` | 可重复指定；匹配时按路径组件执行**最长前缀匹配**，出现相同长度冲突时直接报错。仅修改产物中写入的调试源码路径，**绝不影响语言内可观察的文件名、编译期反射、宏输入或模块解析** |

### 1.1 命令适用范围与错误边界

上述选项统一适用于 `build`、`run`、原生 `test` 以及对应的 LLVM IR / 目标汇编 dump。但需要明确区分三项彼此独立的操作——**不生成调试信息**、**生成后分离到独立调试文件**与**剥离普通符号表（strip）**——三者绝不隐式画等号：

- 仅对最终链接产物接受显式的 `--debug-output separate` 请求；
- 若用户在语法 dump、纯类型检查、解释器执行等不产出原生代码的命令上，或传入相互冲突的选项组合、目标平台尚未支持的格式组合时，显式请求必须给出清晰诊断并失败，而非静默忽略。

### 1.2 Linux ELF 分离交付与 `luna symbolize`

在 Linux ELF 目标上，`--debug-output embedded` 为默认值。当请求 `--debug-output separate` 时，必须同时开启调试信息（`lines` 或 `full`）并生成最终链接镜像：驱动调用 `llvm-objcopy` 将调试节移至同目录下的 `<镜像名>.debug` 文件，并在主镜像中写入 GNU debug link（`.gnu_debuglink`），在正式发布前严格校验 CRC 校验和与 ELF build ID。

配套的 `luna symbolize` 命令通过 `llvm-symbolizer` 查询地址对应的源码位置与内联调用栈，并通过 `llvm-nm` 查找带有物理符号的入口与地址区间。查找底层 LLVM 工具时，优先选用带 `-21` 版本后缀的程序名（如 `llvm-symbolizer-21`），若未找到再回退尝试无版本后缀的程序名。查询分离调试产物时，需将主镜像与配对的 `.debug` 文件置于同一目录；文件缺失或校验错配时立即报错。当前版本不支持仅凭抽象定义（未生成独立物理入口）或纯内联点反查函数名。

```sh
luna build . -o demo --opt-level 2 -g --debug-output separate
luna symbolize --object demo --address 0x401132
luna symbolize --object demo --lookup demo.math.bump
```

符号化查询遵循三条严格的精确性准则：

- **地址口径区分**：不同采集来源给出的地址具有不同的基准与语义，工具链必须显式区分，绝不混用：

| 地址来源 | 必需输入 | 换算与边界规则 |
|---|---|---|
| 链接虚拟地址（LVA，默认） | 镜像路径 + 虚拟地址 | 直接对照镜像段映射与调试行表查询 |
| 运行期程序计数器（采样 PC） | 模块标识 + 加载偏移（load bias）+ 原始 PC | 先按模块标识选中镜像，扣除 load bias 得 LVA；**直接指向当前指令，严禁减一** |
| 调用栈返回地址（Return Address） | 模块标识 + 加载偏移 + 栈帧返回地址 | 扣除 load bias 后指向 `call` 之后的下一条指令，需按返回地址语义定位前驱调用点，与采样 PC 严格分开处理 |
| 可重定位目标文件（`.o`） | 目标节名（section）+ 节内偏移 | 不同节的偏移均从 0 起算，必须绑定节标识，禁止仅传裸偏移 |

- **名字反查与多解呈现**：名字查询返回匹配的源码定义、精确 FL3 链接名以及全部有效地址区间（含内联展开点）。若某函数已全部内联、仅存抽象定义而无独立机器入口，须明确标示“无独立入口”。当多个泛型实例、不同包版本或链接器 ICF 折叠导致一对多结果时，应完整列出全部候选供用户选择；在缺少完整 Flurry 扩展来源时，仅执行可严格证明的 FL3 路径匹配。
- **降级顺序与禁止瞎猜**：解析优先级固定为：先查匹配的原生调试记录 → 再查主镜像与已配对调试文件中的物理符号及 FL3 反解 → 最后回退显示模块名与偏移。结果允许“有行列但无函数名”（如 `lines` 模式剥离普通符号后），也允许“有函数名但无行列”（如仅有普通符号表）。**严禁使用相邻地址的函数名、未知版本的旧索引或本地碰巧同名的源码文件去猜测补全缺失信息。**

---

## 2. 从文件到指令

将源码位置精准传递到最终机器指令，需要修复旧中间表示中的两处结构性盲区：

1. 当前 `ColdMetaStore` 虽有文件行首表、声明路径与反射位置，`BodyIr` 有 `SourceRange` 和 `expansions`，`IirUnit` 有 `spans` 与局部元数据，但**仅靠整型的 `scope_depth` 无法区分同一个函数体内两个处于相同嵌套深度的兄弟词法块**（会导致同名遮蔽变量在调试器中作用域重叠）。
2. 生成位置的哨兵编码 `start == u32::MAX` 实际上是指向所属 `BodyIr` 的展开索引，**绝不能直接喂给文件行号表查询行列，更不能在释放 `BodyIr` 后继续当作普通字节偏移使用**。

因此，源码定位数据按 [FCU 冷数据旁表](../compilation/dod-and-parallelism.md)架构组织，形成七类核心传递记录（表内整数下标仅在所属编译单元内有效；持久化到 `.flimg` 或跨单元传递时，所有文件与外部引用均重定位为稳定键）：

| 记录 | 所有者与必需字段 |
|---|---|
| `SourceFile` | 源码准备层保存：逻辑包身份、包内逻辑路径、文件内容校验和、字节长度、行首偏移表及生成来源。据此严格区分不同输入产生的同名路径 |
| `SourceSite` | 文件引用、文件内 UTF-8 字节半开区间 `[start, end)`、展开父链、原文位置、使用位置以及生成角色。真正无来源的合成代码使用显式空值 |
| `Scope` | 词法父节点、所属函数、块种类和定义源码范围。**真实内联调用链与静态词法父链严格分存**，互不污染 |
| `Binding` | 声明点、源码名字、所属 `Scope`、源码类型与替换、形参序号或局部槽位置、字段投影及闭包捕获来源。每次词法遮蔽（shadowing）必须创建新的 `Binding` 记录 |
| `InstructionSite` | 从每条 IIR 操作到 `SourceSite`、`Scope`、语句角色、同一行多分支区分量（discriminator）以及真实内联链的映射。编译器生成的清理和转接代码拥有独立角色标记 |
| `ValueEvent` | 绑定在具体发射点（含控制流边上）之前或之后的状态变化：目标 `Binding`、字段片段、载体类别（值 / 地址 / 常量 / 失效）及失效原因 |
| `FunctionOrigin` | 关联的 FL3 `SymbolRecord`、原始声明定义、逻辑实例集合、物理参数到源码绑定的映射、人工辅助项标记以及关联入口 |

### 2.1 坐标持久化、展开链与降码同步

三项不变量贯穿从前端词法到后端发射的全过程：

1. **持久化文件内坐标。** 在源码映射仍然有效时，尽早将全局字节位置拆分为 `(SourceFile, local_byte_offset)`。如果前端对输入执行过 UTF-8 BOM 剥离或 CRLF 换行归一，必须保留到原始文件字节偏移的映射表。行号与列号均从 `1` 开始，**列号按原文 UTF-8 字节数计（制表符 `\t` 计为 1 字节）**；编辑器按视觉宽度或 UTF-16 码元的列换算由 IDE / DAP 端完成。例如某行内容为 `\tlet 计数 = 1;`：`\t` 占第 1 列（1 字节），`let ` 占第 2–5 列，UTF-8 汉字 `计`（3 字节）起始于第 6 列，`数` 起始于第 9 列。未知列号编码为 `0`；若列号超出目标调试格式字段上限，同样置为 `0`（未知）而非截断回绕。确无源码来源的辅助指令允许不设位置，**绝不把所有合成代码统统归因到文件第 1 行**。任何越界偏移、单个区间跨文件、或展开父链成环的数据都视为损坏数据，校验阶段直接拒绝。
2. **严格区分两类来源链：编译期展开 vs 运行期函数内联。** 下表对照二者的语义与调试表现：

| 维度 | 编译期展开（宏、派生、quote、模板） | 运行期函数内联（优化器内联调用） |
|---|---|---|
| 来源表示 | 同时记录生成者位置与用户使用点（`SourceSite` 展开父链） | 被调函数正文位置在最内层，经 `inlinedAt` 指回外层调用点 |
| 单步停靠规则 | 普通生成代码默认停在最近可操作的用户使用点；用户实参代码优先指向实参原文 | 步入时呈现被调者内部源码行，回溯同时显示调用者与被调者 |
| 运行期调用帧 | **绝不创建虚假的运行期栈帧** | 创建真实逻辑内联帧（DWARF `DW_TAG_inlined_subroutine`） |
| 消去代码 | 纯 `comptime` 求值与已消去分支无可执行断点，仅作静态来源说明 | 死代码消去后的指令无有效 PC 区间 |

3. **兄弟块与同名遮蔽的词法树分离。** 下面示例说明为何仅靠整数 `scope_depth` 无法正确表示词法作用域：

```flurry
-- 两个同深度兄弟块各自声明同名绑定 tmp，必须生成不同的 Scope 与 Binding
fn sibling_scopes(cond: bool) -> u32 {
    if cond {
        -- Scope A（depth = 1）：Binding(tmp#1, u32)
        let tmp: u32 = 10u32;
        return tmp +% 1u32;
    }
    -- Scope B（depth = 1）：Binding(tmp#2, u32)，与 Scope A 互斥
    let tmp: u32 = 20u32;
    tmp +% 2u32
}
```

若仅记录 `scope_depth = 1`，调试信息会把 `tmp#1` 与 `tmp#2` 错归到同一个作用域；改用显式 `Scope` 父指针与独立 `Binding` 记录后，两个块分别映射为独立的 `DILexicalBlock`，在任一断点处都能唯一解析到当前活跃绑定。
4. **降码与中端变换同步维护旁表。** 在释放 `BodyIr` 之前，完整转存 `SourceSite` 与词法 `Scope` 树。IIR 执行基本块拆分、代码克隆、公共路径合并与死代码清除时，必须同步维护旁表：
   - 多个互斥控制流来源合并为同一条指令时，只保留所有来源共同可证的位置；若无共同位置，明确标为隐式（无特定行号），不可任意挑选其中一条路径的行号误导用户；
   - 编译器插入的隐式检查（如边界检查、溢出检查）指向引发该检查的源表达式；
   - 隐式 Drop 清理动作关联到真实的作用域退出点与被清理绑定，而用户自定义 `Drop` 方法体内的指令依然指向其自身实现源码；
   - 最终机器码地址到行号的覆盖范围由后端指令发射与优化结果决定。

---

## 3. 变量、类型与资源状态

在移动优先（`Once`）的语言中，一个局部变量的栈槽或寄存器在资源被移出后往往仍残留着旧字节。若调试器盲目读取该地址，会把已失效对象的脏内容伪装成存活值，严重误导排障。

Flurry 的原则极其明确：**变量的有效性完全以[初始化与移动](../resource-management/moves-and-initialization.md)验证器的分析结果为准。** 验证器负责在编译期判定每个程序点上每个绑定及其字段的精确所有权状态，调试后端只消费验证器发出的 `ValueEvent` 流，**绝不在调试后端里重做一套近似的所有权推断**。机器地址或寄存器此刻仍然可读，绝不代表原源码绑定仍持有合法值。

| 事件类别 | 调试元数据发射行为 |
|---|---|
| 进入函数 | 将所有可用的源码实参与其实际底层载体绑定。严格保留源码形参顺序；隐式运行时环境指针、effect evidence、返回值缓冲区（sret）和执行上下文等必须标为人工参数（artificial）或隐藏，不得挤占用户参数序号 |
| 初始化、覆盖、模式绑定 | 仅在表达式求值并成功交付目标之后才建立变量位置。模式匹配失败或初始化中途出错返回的控制流边上，绝不能发布本次新值。对已有变量执行覆盖赋值时，按“旧值失效 + 新值建立”两个有序事件发射 |
| Copy、移动、局部移出 | 经验证的 `Copy` 操作保留源绑定的有效位置。整值移动立即终止源绑定的位置区间。**部分移出（partial move）**立即停止整个聚合值的展示，仅保留尚未移出且可独立定位的剩余字段片段；直至被移出字段重新初始化后，才允许恢复对应片段或整值展示 |
| 分支、循环和汇合 | 控制流汇合点（join）按每个前驱路径单独传递有效性。仅当所有前驱均有效且位置等价，或存在真实的合流 SSA 值 / 可精确描述的分段位置时才发布；若任一前驱缺失有效依据，必须终止旧区间 |
| Drop、作用域退出、槽复用 | 在所有权责任转交或变量失效的精确点位终止旧绑定区间。用户自定义析构函数在其自身作用域内仍可正常观察合法接收者。当编译器复用已失效变量的栈槽存放后一个绑定时，绝不得把后一个绑定的内容显示在旧名字下 |
| 优化、尾调用、内联 | 允许变量位于寄存器、栈槽、折叠为常量、拆分为多段分片（fragment）或显示为不可用。只有真实的内联记录才展开内联帧。一旦某值在机器层已无对应位置，直接标记不可用——**严禁为了调试可见性而凭空插入一次额外求值，或人为延长任何资源的生命周期** |

### 3.1 局部移出与控制流汇合示例

考虑如下符合 Flurry 语法的局部移出场景：

```flurry
-- 示例：局部移出后在不同分支上的调试可见性边界
struct Pair {
    a: std.string.String,
    b: u64,
}

fn inspect_partial_move(flag: bool, p: Pair) -> u64 {
    -- 点 1：p 整体有效，p.a 与 p.b 均可观察
    var pair = p;

    -- 仅移出字段 pair.a，字段 pair.b 依然有效
    let moved_a = pair.a;
    -- 点 2：pair 整体位置失效；仅片段 pair.b 保持有效位置，moved_a 有效

    if flag {
        -- 在 true 分支重新初始化 pair.a
        pair.a = moved_a;
        -- 点 3：此分支内 pair 重新完整有效
    }
    -- 点 4（汇合点）：false 分支中 pair.a 未重新初始化。
    -- 即使栈槽地址相同，调试器在点 4 绝不能把 pair 恢复为整体有效，
    -- 只可安全观察 pair.b；若格式无法精确表达分段，则宁可整值标为不可用。
    pair.b
}
```

需要注意一条细致的状态呈现边界：如果底层调试信息能提供与最终 PC 精确对应的状态证据（例如明确的移动终止事件），调试适配器可以进一步把 `pair.a` 标注为“已移出”；一旦经过优化后缺少可证状态证据，统一诚实显示为“不可用”，不得猜测。

类似地，在**失败初始化边**与**覆盖赋值**两类事件上，调试位置区间也必须严格对齐成功交付点：

```flurry
-- 示例：初始化失败边与覆盖赋值的两阶段事件边界
enum LoadErr {
    Truncated,
}

fn load_and_overwrite(flag: bool) -> !LoadErr u32 {
    -- 若 parse_header() 返回 error LoadErr.Truncated，
    -- 错误传播边上绝不能发布绑定 acc 的有效位置（它从未成功初始化）。
    var acc: u32 = parse_header(flag)!;

    -- 覆盖赋值分为两个有序 ValueEvent：
    -- 1) 在右侧求值失败或写入旧槽前，旧值区间按实际失效点结束；
    -- 2) 仅在新值成功交付后，才建立新的有效区间。
    acc = parse_header(not flag)!;
    acc
}

fn parse_header(ok: bool) -> !LoadErr u32 {
    if not ok {
        return error LoadErr.Truncated;
    }
    42u32
}
```

### 3.2 类型信息必须与实际布局相符

调试类型描述符由**已验证的逻辑类型、运行时依赖槽映射与当前目标布局**三者共同构造：

- 按规范类型与目标布局复用调试类型节点；遇到递归结构体或自引用类型时，先登记前向声明节点，待成员布局完成再回填补全。
- **严禁仅按 LLVM 类型、字节大小或 `type_id` 去重**，否则会把同大小但不同语义来源的类型（例如不同的 `newtype` 或不同的单态实例化）混为一谈。
- **只读不执行原则**：调试器与符号化工具绝不能通过调用被调试程序内部的格式化函数、判别方法、清理函数或环境取得方法来猜测或渲染变量值。

| Flurry 构造 | 原生调试类型与值投影策略 |
|---|---|
| 基元、指针、数组、聚合、静态存储 | 精确记录位宽、有/无符号编码、元素类型、字段偏移、对齐、地址空间与实际存储位置。静态量保留完整源名与 FL3 链接名；TLS 使用目标平台支持的线程局部定位表达式。无物理存储的编译期常量仅在能精确描述其常量值时提供 |
| 别名、`newtype`、normal-form 头 | 透明 `typealias` 可作为阅读提示保留 typedef 视图；`newtype` 拥有独立的调试类型身份。normal-form 类型保留头名与实参显示名，另附实际目标布局视图；元组元素投影沿用普通结构字段机制 |
| `?T`、枚举、`!E T` | 直接消费本次编译目标实际选用的 tag、niche 优化、空载荷省略、开放错误标签或其他判别计划，**只展示经判别器证实处于活动状态的分支**。若某类型需要执行用户自定义协议才能判别，仅显示原始表示并标为未知状态 |
| 位域、`BitVec`、动态大小类型（DST） | 严格按目标端序、位偏移、有效位宽以及可安全取得的动态长度字段解释。当原生格式（如 DWARF 版本子集）无法表达复杂位布局时，只给出可证实的容器与边界，**绝不把未初始化的填充（padding）误标成用户字段** |
| 闭包、动态接口、运行时依赖 | 闭包捕获变量映射到真实环境结构及其字段投影；独立交付的运行时依赖环境不得伪造成容器本体的存储字段。动态接口主体因依赖运行期 vtable 或具体环境而无法静态识别具体类型时，如实展示接口视图与底层载体 |
| 错误、效应与恢复 | 错误结果按 `!E T` 实际判别与载荷布局解释。effect 请求、handler、恢复（resume）、取消与清理转接入口均标记各自的角色与源码来源。普通 backtrace 仅承诺真实机器栈帧与真实内联帧 |

**效应控制栈的明确边界**：在[效应控制后端](../algebraic-effect-and-delimited-continuation/effect-abi.md)中，处于挂起状态的 continuation 可能已经脱离当前线程的机器栈。跨控制栈的完整逻辑回溯需要专门的运行期帧描述与受控快照机制，单靠静态 DWARF 行表和普通栈展开表无法完成。本提案聚焦于原生调试信息基础，**不改动 OSDCU、C 边界 ABI、标准展开表或线程局部状态，也不引入任何调试专用的运行期隐藏参数**。

---

## 4. 共享入口和 Flurry 查询

在 `full` 级别下，每个实际可发射的物理主体都对应一个具体的原生子程序描述（DWARF `DISubprogram`）：

- `name`（`DW_AT_name`）写入原始点分源码路径（如 `demo.math.bump`）；
- `linkageName`（`DW_AT_linkage_name`）**逐字节精确复用 [SymbolRecord](0009-symbol-mangling.md) 的 LLVM 链接名**；
- 外部固定名按实际外部名照录；合成的 wrapper 与其调用的内部主体各自拥有独立归属，互不冒用。
- 严禁把面向显示的 `name` 重新喂给 mangler 去二次推导链接名。

### 4.1 共享物理入口上的诚实描述

FL3 允许满足擦除证明的多个逻辑实例共享同一份物理代码，这要求调试信息在面对多对一映射时保持绝对诚实：

- 假设两处调用点分别向共享入口交付自定义分配器 `alloc_a` 与 `alloc_b`，两者执行同一份机器指令。当程序仅停在函数体内部的某个 PC 时，调试器只能如实展示该物理入口的环境槽及其此刻寄存器/栈中的可观察载体；**即便当前构建中碰巧只发现了一处调用点，也绝不能把那个调用处的局部变量名当作每次运行的固定对象写死进 DWARF 元数据**。
- 同理，当 `*A` 与 `*B` 经擦除证明共享同一个不透明指针入口时，DWARF 形参类型**不可随意挑出 `*A` 或 `*B` 其中之一充当共同类型**，而必须采用所有共享实例共同可证的描述（必要时退回不透明指针类型）。

下面示例说明两处不同自定义分配器调用点如何共享同一个物理入口，以及 `.debug_flurry` 如何无损记录槽位与实例关系（且绝不持久化任何运行期地址）：

```flurry
-- 两处调用分别绑定不同运行期分配器实例，经擦除证明共享同一 FL3 物理入口
fn record_metric(
    buf: *std.collections.Vec<u8, .A = ArenaAlloc, .allocator = alloc>,
    tag: u8,
) -> !std.mem.AllocErr void
where
    quote alloc: lift *ArenaAlloc,
{
    buf.push(tag)!
}

fn dispatch_both(a: *ArenaAlloc, b: *ArenaAlloc) -> !std.mem.AllocErr void {
    -- CallSite #1：逻辑实例关联运行期依赖槽 alloc -> a
    var v1 = std.collections.Vec<u8, .A = ArenaAlloc, .allocator = a>.new();
    record_metric(v1.ref, 1u8)!;

    -- CallSite #2：逻辑实例关联运行期依赖槽 alloc -> b
    var v2 = std.collections.Vec<u8, .A = ArenaAlloc, .allocator = b>.new();
    record_metric(v2.ref, 2u8)!;
}
```

在这段代码中，`record_metric` 只生成一个物理子程序 `Entry`；两个逻辑实例分别登记在 `Entry.instances[]` 中，并通过 `binding_to_slot[]` 记明“环境参数槽 0 对应 `alloc`”。在 `dispatch_both` 的两个调用点处，若保留了调用帧与 `CallSite` 证据，`luna symbolize` 可准确缩窄至对应实例；若仅在 `record_metric` 内部采样到一个孤立 PC，则诚实列出全部候选实例。

下面对照共享物理入口在不同观察上下文下的真实呈现结果：

| 观察场景 | 原生 DWARF 显示 | 结合 `.debug_flurry` 扩展索引 |
|---|---|---|
| 仅知共享主体内某个 PC（无调用栈上下文） | 显示统一物理入口名、环境槽及共同可证形参类型 | 列出 `Entry.instances[]` 中的全部可能逻辑实例（如 `alloc_a` 与 `alloc_b` 两个实例），不捏造单一归属 |
| 存在完整调用栈且匹配唯一 `CallSite` 证据 | 按调用栈展示外层调用点与内层共享入口 | 依据 `CallSite.possible_instances[]` 将当前实例缩窄为具体调用者对应的逻辑实例 |
| 经尾调用消除或通过函数指针间接调用进入 | 栈帧缺失或调用目标多义 | 如实保留多候选或标明无法唯一归因，**绝不伪造确定实例** |

### 4.2 标准调试信息优先与 `.debug_flurry` 扩展索引

Flurry 坚持**标准原生格式优先**原则：源码行断点、行表、类型布局、变量位置和内联调用栈全部由标准 DWARF（以及后续目标的 dSYM / PDB）承载，通用调试器（GDB、LLDB）无需安装任何插件即可完成核心调试。

仅对原生格式无法完整表达的 Flurry 专有语义——如物理入口与全部逻辑实例的多对一关系、宏/派生/模板的静态展开树、以及调用点候选实例缩窄——通过一份可选的版本化扩展索引补充，供 `luna symbolize` 及未来的 DAP 调试适配器读取。建议第一版在 `full` 级别的 ELF 调试载体中置入一个非装载节（non-alloc section）`.debug_flurry`，其逻辑结构如下：

```text
Header    (schema, target, symbol_format, image_id, table_directory)
Entry     (linkage, physical_digest, role, owner, instances[], ranges[])
Instance  (entry, declaration, source_types[], binding_to_slot[], choices[])
Origin    (definition, expansion_site, parent_origin, generation_kind)
CallSite  (caller, final_range, inline_chain, callee, possible_instances[])
```

该索引的生产、合并与读取遵守三条硬纪律：

1. **延迟地址绑定**：编译阶段按 CGU 收集与最终地址无关的结构记录，随 `.o` 或 `.flbc` 一起缓存，打包归档时按成员保留。直到最终链接完成、执行剥离（strip）之前，才依据最终符号表、重定位结果和原生调试地址区间完成合并——**严禁根据 IIR 声明顺序提前猜测机器码地址**。每个地址区间表示为“节 + 相对起止偏移”的半开区间，合法允许不连续、重叠或空集；已被优化彻底消去的入口绝不能宣称拥有独立地址区间；经 ICF 链接折叠或函数克隆的入口须完整保留所有候选实例集合。
2. **`CallSite` 证据门槛**：只有当最终产物保留了能够唯一对应某调用点的证据时，才填充 `CallSite` 表项。当调用点地址、内联链与实参槽映射足够充分时，工具链可据此将当前物理入口缩小到特定逻辑实例子集；面对尾调用消除、间接函数指针调用、缺失调用帧或多义地址，**绝不得伪造“唯一确定实例”**。索引只保存静态槽关系与源码来源，严禁持久化运行期堆地址、栈帧地址、对象内存快照或求解器内部状态。
3. **规范布局与容错降级**：各表按规范键确定性排序，字符串表统一去重，头部目录明确记录每张表的偏移、字节长度与条目数。读取工具在解析前必须严格校验版本号、目标 triple、镜像 `image_id`、边界范围、内部引用合法性以及父链无环性。读取端遇到未知版本或损坏的扩展节时，应仅停用扩展索引并继续安全使用已验证的原生调试信息；但在构建阶段，若用户显式要求产出扩展索引却生成失败，整个构建必须失败报错，防止把残缺产物写入缓存。

---

## 5. FCU 和 LLVM 接线

### 5.1 按 CGU 创建和销毁

为了保持并行 CGU 编译的线程安全与增量隔离，调试元数据生成严格限定在单个 `LLVMContext` 与单个 `LLVMModule` 的生命周期内。其完整执行顺序与强制校验点如下：

```text
begin_module（按需加载 LLVM-C DI → 创建 DIBuilder / DICompileUnit / 复用 DIFile）
  │
  ├─► emit_unit_body_unchecked（创建 DISubprogram + LLVMSetSubprogram + 词法块）
  │     │
  │     └─► emit_inst（压栈/恢复 DILocation；call 用调用点；发射 #dbg_declare / #dbg_value / kill）
  │
  └─► end_module
        ├─► LLVMDIBuilderFinalize（无条件执行，补齐全部前向引用）
        ├─► pre-opt module verify（若启用）
        ├─► LLVM 优化管线（遵守位置维护与变量终止规则）
        └─► post-opt verify → 发射 IR / bitcode / 目标对象（错误路径销毁 builder 与 context）
```

1. **统一策略传递与隔离句柄**：`luna` 的编译、原生测试、单模块输出和并行 CGU 入口统一向下传递调试策略配置。`fcu_iir::LlvmBuilderSink` 扩展按模块、函数、指令位置与变量事件划分的回调接口。上游只向 sink 传递纯结构化数据与单元内句柄；**任何 LLVM metadata 指针引用都严禁跨 `LLVMContext` 传递或直接持久化到磁盘**。
2. **模块初始化与 `DIBuilder` 装配**：`LlvmCapiBuilderSink::begin_module` 按需加载并核验 [LLVM-C 调试接口](https://llvm.org/doxygen/group__LLVMCCoreDebugInfo.html)，在当前模块内创建独立的 `DIBuilder`，写入 `Debug Info Version` 与目标调试格式标志（如 `Dwarf Version = 5`）。每个编译单元创建对应的 `DICompileUnit`，并按逻辑源文件去重复用 `DIFile`（允许来自不同源文件的函数共存于同一个 CGU 中）。真实优化开关、`producer` 标识以及经 `--remap-path-prefix` 重映射后的路径写入编译单元元数据，**不透传包含本机敏感路径或无关参数的整条原始命令行**。
3. **函数子程序与作用域绑定**：`emit_unit_body_unchecked` 在创建 LLVM 函数定义后构造 `DISubprogram`，并通过 `LLVMSetSubprogram` 绑定。必须清晰区分源码函数、真实人工辅助入口以及仅有外部声明的函数。子程序类型数组严格按 DWARF 约定把返回类型置于索引 0，其后依次排列源码形参类型，人工参数不得挤占用户参数序号。局部块映射为嵌套的 `DILexicalBlock`，跨文件来源位置保留各自真实的 `DIFile`。
4. **递归位置栈与调用点校验**：`emit_inst` 递归进入子表达式时压栈保存当前 `DILocation`，在返回、错误分支、切换基本块以及临时生成辅助函数时严格恢复或清空当前调试位置。每条指令发射前通过 `LLVMDIBuilderCreateDebugLocation` 与 `LLVMSetCurrentDebugLocation2` 显式设置位置。编译器合成的函数序言、局部槽 `alloca` 分配与控制跳板不得继承上一条用户语句的位置。特别需要复核：**函数调用指令（`call`/`invoke`）必须绑定到调用表达式本身的位置，而不是最后一个实参的位置**。
5. **变量描述与精确失效记录**：对整个生命周期均可持续用固定栈地址描述的变量，可使用 `#dbg_declare`；对会因移动、重赋值或优化而分段失效、迁徙寄存器或拆分成片段的变量，优先发射 `#dbg_value`、带解引用的 `DIExpression` 地址表达式或字段片段表达式。在 LLVM 21 中统一通过新记录接口 `LLVMDIBuilderInsertDeclareRecord*` 与 `LLVMDIBuilderInsertDbgValueRecord*` 发射。当验证器指示某变量失效时，必须在对应的控制流边上显式发出 kill 记录（例如将值置为 `poison`），**防止一个覆盖整个词法作用域的 `#dbg_declare` 在移动之后继续向调试器暴露脏栈槽**。中端与后端的优化变换遵守 [LLVM 调试位置维护规则](https://llvm.org/docs/HowToUpdateDebugInfo.html)，变量区间终止机制遵循 [LLVM Source Level Debugging](https://llvm.org/docs/SourceLevelDebugging.html)。
6. **终结、验证与 ThinLTO**：`end_module` 必须在现有的优化前模块验证（pre-opt verify）之前执行一次 `LLVMDIBuilderFinalize`——**即使关闭了模块验证，也必须执行 finalize**，以补齐所有递归类型与作用域的前向引用，之后才能写出 LLVM IR、bitcode 或目标文件；优化完成后再执行一次验证。任何错误路径都必须可靠销毁 `DIBuilder` 与 `LLVMContext`，严禁发布未终结的半成品。ThinLTO 跨模块导入函数时，必须完整保留原始 `DIFile` 归属与跨模块内联链，所有最终机器地址留待链接后统一解析。

### 5.2 语言码的兼容边界

检查 [LLVM 21 的 C 调试枚举定义](https://github.com/llvm/llvm-project/blob/llvmorg-21.1.0/llvm/include/llvm-c/DebugInfo.h)可见，当前上游枚举尚未包含 Flurry 语言项；并且其[底层实现](https://github.com/llvm/llvm-project/blob/llvmorg-21.1.0/llvm/lib/IR/DebugInfo.cpp#L963-L972)通过固定 `switch` 将 C 枚举映射为 DWARF `DW_LANG_*` 常量，不允许调用方透过 LLVM-C 直接传入自定义供应商语言码。

因此，第一版 ELF 实现在 LLVM-C 接口上务实地采用 **`LLVMDWARFSourceLanguageC` 兼容模式**，同时在 `DICompileUnit` 的 `producer` 字段及 `.debug_flurry` 扩展索引中明确标明 Flurry 身份。待未来向 DWARF 委员会与上游 LLVM 注册专用语言码并获得主流调试器支持后，再平滑切换并相应递增调试格式版本号。

这一过渡选择带来的可预期行为边界必须向用户透明说明：

| 调试交互能力 | 首版兼容模式（`LLVMDWARFSourceLanguageC`） | 归属与后续演进 |
|---|---|---|
| 按源码文件与行号设断点（`break math.fl:2`） | **原生支持** | 标准 DWARF 行表直接承载 |
| 按精确 FL3 链接名设断点 | **原生支持** | `DW_AT_linkage_name` 逐字节对齐 |
| 真实内联回溯与只读变量 / 结构体查看 | **原生支持** | 标准 `DISubprogram` / `DILocalVariable` / `inlinedAt` |
| 点分源码路径名反查（如 `demo.math.bump`） | 通用调试器可能按 C 成员访问解析而失败；由 `luna symbolize --lookup` 辅助提供 | 待上游注册专用 DWARF 语言码后由调试器原生识别 |
| 交互式 Flurry 表达式求值与函数调用 | **首版不承诺**（通用调试器默认按 C 语法解释） | 后续结合专用语言码与 DAP 适配器推进 |

- 部分通用调试器（如未配插件的 GDB）会默认按 C 语法解析交互式求值表达式，或因点号 `.` 在 C 中是成员访问运算符而优先按链接名解析断点；
- 首版明确交付的通用调试器核心能力是：**源码文件行号断点、精确 FL3 物理名断点、真实内联回溯以及只读变量与结构体查看**；
- 点分路径名反查由 `luna symbolize` 辅助提供，首版不承诺未修改的通用调试器原生支持 Flurry 表达式求值或交互式调用 Flurry 函数；
- 该语言码仅影响调试器前端的语法解释提示，**完全不参与目标调用约定或 ABI 选择**。

---

## 6. 产物、路径和缓存

### 6.1 多平台目标路线

不同操作系统与目标文件格式拥有迥异的调试生态，不能把 ELF 的分离脚本机械套用到其他平台：

| 目标平台 | 调试格式与交付计划 |
|---|---|
| **ELF（首版）** | 输出 LLVM DWARF 5，链接阶段强制生成 ELF build ID。`separate` 模式先保留完整调试节与符号表，注入 `.debug_flurry` 扩展并生成独立 `.debug` 文件，最后从主镜像剥离调试节并写入 `.gnu_debuglink`。读取与加载时校验 build ID 与可用 CRC，拒绝任何错配。规范参见 [GDB 分离调试文件](https://sourceware.org/gdb/current/onlinedocs/gdb.html/Separate-Debug-Files.html) |
| **Mach-O（后续）** | 输出 DWARF 并调用 [dsymutil](https://llvm.org/docs/CommandGuide/dsymutil.html) 生成 `.dSYM` 包，按架构与 Mach-O UUID 精确配对。链接驱动必须在 `dsymutil` 收集完毕之前保留所需的中间目标文件（`.o`） |
| **Windows MSVC 目标（后续）** | 经目标工具链输出 [CodeView 与 PDB](https://llvm.org/docs/PDB/index.html)，按 PDB GUID 与 age 精确配对。严禁将 ELF 的 `objcopy` 分离流程直接套用到 PDB |
| **其他目标** | 由对应目标后端显式声明支持的调试级别、格式及依赖外部工具能力。若用户显式请求目标尚未支持的输出模式，直接报告目标名称与缺失能力 |

### 6.2 路径归一化与发布隐私

为了兼顾可重现构建与发布安全，源码路径处理遵循默认最小暴露原则：

- 默认采用可重定位的**逻辑源码根**区分不同包及代码生成来源，同时支持通过 `--remap-path-prefix` 显式映射到本地开发目录或统一虚拟根（如 `/src/demo`）；
- 保留源文件内容校验和，以便调试器在源码已被修改时及时发出过期提示；
- 默认**不嵌入**源码全文、本机绝对构建目录、构建进程环境变量或任意编译期字符串；
- 必须如实告知发布者：真实的类型名、变量名和部分可观察常量仍会出现在 `full` 调试文件中，生产发布流程应配合 `--debug-output separate` 将调试文件剥离并单独归档保管；
- 一旦为分离调试文件计算并写入了 CRC 或校验摘要，**此后绝不可再修改该调试文件的任何字节**。

### 6.3 增量缓存分层与一致性

沿用[增量查询](../compilation/incremental-queries.md)的实际依赖追踪机制，将“语义代码生成复用”与“调试信息复用”拆开建模，防止调试选项或空白行变动引发不必要的全量语义重分析：

```text
CodeKey   = 原有代码生成输入 + FL3 版本及解析过的定义和引用契约
DebugKey  = 级别 + 格式与版本 + producer + 目标工具能力 + 实际输出的调试描述
ObjectKey = hash(CodeKey, DebugKey)
LinkKey   = hash(对象及归档输入, 链接选项, 分离与剥离策略, 扩展版本, 索引输入)
```

该键分解确立了五条精确的缓存失效与发布规则：

下表汇总常见开发者改动对各层缓存键的影响（`命中` 表示直接复用，`失效` 表示仅重算该层及下游）：

| 变更场景 | 前端语义查询 | `CodeKey` | `DebugKey`（`lines`） | `DebugKey`（`full`） | `ObjectKey` | `LinkKey` |
|---|---|---|---|---|---|---|
| 在函数上方插入空行（无编译期位置读取） | 命中 | 命中 | 失效 | 失效 | 失效 | 失效 |
| 仅重命名局部变量（不改变行为） | 命中 | 命中 | 命中 | 失效 | 仅 `full` 失效 | 仅 `full` 失效 |
| 仅切换 `embedded` 与 `separate` | 命中 | 命中 | 命中 | 命中 | 命中 | 失效（重跑链接与分离） |
| 修改 `--remap-path-prefix` 规则 | 命中 | 命中 | 失效 | 失效 | 失效 | 失效 |
| 修改函数正文（不改变 FL3 投影契约） | 命中（调用方） | 定义方失效 | 定义方失效 | 定义方失效 | 定义方失效 | 失效 |
| 修改被编译期反射读取的位置或属性 | 失效 | 失效 | 失效 | 失效 | 失效 | 失效 |

1. **按级别按需依赖**：`none` 使用固定的空 `DebugKey`。`lines` 与 `full` 纳入位置坐标、行表、路径重映射结果、源码校验和及内联来源；只有 `full` 额外依赖局部变量名、词法作用域、调试类型树与 `ValueEvent`。仅在链接后组装的 `.debug_flurry` 实例索引独立失效。当用户仅切换 `embedded` / `separate` 存放策略而中间 `.o` 内容不变时，直接复用全部对象文件缓存，只需重跑链接与分离步骤。
2. **空白行与重命名的精准边界**：在源码上方插入空行会使行号表变化，进而使 `DebugKey` 失效并刷新对象调试节，但前端语义查询与 `CodeKey` 保持命中。重命名局部变量会使消费该名字的 `full` 调试缓存失效，而不影响 `lines` 或 `none`。反之，如果某次源码修改触及了编译期反射读取的源码位置、属性或文件内容，则仍按原语义依赖规则使对应语义查询失效。
3. **`.flimg` 与 ThinLTO 缓存完整性**：`.flimg` 包镜像按需持久化可重定位的来源表与绑定表；当本次调试构建请求更高级别而镜像缺少对应数据时，自动从源码恢复或重算。若仅剩旧镜像且缺少源码无法恢复，明确报出包名与缺失信息，**绝不能拿编译期反射位置去冒充每条指令的调试行号**。ThinLTO 缓存键同样必须纳入调试输入，特别是跨模块内联导入函数的原始来源信息。
4. **ThinLTO 位码实查要求**：当前 host 端的 `.flbc` 路径使用 `LLVMWriteBitcodeToMemoryBuffer`。在正式接入 ThinLTO 调试缓存时，必须实查产出的 bitcode 是否真正包含模块摘要（module summary）与模块哈希，并核验链接器的实际导入记录——仅能读出 bitcode 文件本身，绝不足以证明 ThinLTO 已启用或跨模块导入缓存被正确复用。
5. **原子发布与完整命中校验**：分离模式下，主镜像与配对 `.debug` 文件必须先写入临时文件并完成 CRC / build ID 双向核验，再以同一代产物清单原子发布。缓存命中检查必须逐一核对本次请求的所有组成文件；一旦发现分离 `.debug` 文件丢失、截断或校验错配，立即重建受影响的交付步骤，**严禁只因为主可执行文件存在就误报缓存命中**。

---

## 7. 独立实验与后续验收

为了在接入 Luna 管线前验证底层工具链的真实表达能力与行为边界，在 x86_64 Linux 上直接使用 LLVM 21.1.8 的 C API 构造了 [Proposal 0009](0009-symbol-mangling.md) 中的 `demo.math.bump` 函数，从 bitcode 生成目标对象，再与独立调用方模块链接。需要强调：**以下实验仅验证 LLVM 21 / LLD / GDB 目标工具链能否精确表达这些契约，尚未使用 Luna 编译真实 Flurry 源码**；表中相对偏移地址以本次生成函数的起点为零，不构成其他构建或优化器版本的固定偏移。

| 实验场景 | 实际观察结果 |
|---|---|
| 无 DI、`LineTablesOnly`、`FullDebug`（均为 `O0`） | 三个对象的 `.text` 机器码字节完全相同。两种 DI 均无误通过 `llvm-dwarfdump-21 --verify`；行表将 `+2`、`+5` 分别精确映射到 `math.fl:2:15` 与 `math.fl:3:5` |
| 完整信息（`O0`） | `DW_AT_name` 为 `demo.math.bump`，`DW_AT_linkage_name` 为完整 FL3 名称。参数 `x` 在 `[2, 5)` 可用，局部变量 `y` 在 `[5, 6)` 可用；同一个物理寄存器先后精确对应两个不同源码绑定 |
| 人工插入位置终止（`O2`） | 在加法指令后为 `x` 插入 `#dbg_value(i32 poison, !9, !DIExpression(), !12)`。对照组的 `RDI` 位置描述覆盖整个函数，实验组精确收缩为 `[0, 3)`，返回点处仅 `y` 在 `RAX` 中可用，且两组 `.text` 字节完全一致。（注：本实验仅验证 kill 机制本身，正常的 `u32` 加法并不要求移出 `x`） |
| 两个模块经 `llvm-link-21` 合并后执行 `default<O2>` | `llvm-symbolizer-21 --functions=short --inlines` 准确返回本文开篇展示的两层内联位置，DWARF 中包含真实内联记录（`DW_TAG_inlined_subroutine`） |
| 独立 ThinLTO 链接（LLVM 21.1.8 + LLD 23.1.5） | 两个模块分别经 `thinlto-pre-link<O2>` 并附带 `-module-summary -module-hash` 交给 LLD，复用同一缓存目录。仅修改被调者的调试行号（2 → 3 → 2），内联帧行号精确跟随为 `2`、`3`、`2`，调用点始终保持 `main.fl:7:9`，缓存对象数依次为 `2`、`4`、`4`（恢复后命中缓存），两版 `.text` 字节完全一致 |
| 分离文件与 GDB 18.1 | 剥离主镜像并配对正确 `.debug` 后，`break math.fl:2` 与按完整 FL3 链接名设断点均准确解析到 `+2`，`info scope` 正确读出上述变量有效范围。同时观察到 GDB 提示忽略 `.debug_names`，且受 C 语言码兼容边界影响 `break demo.math.bump` 未解析。故障注入替换为另一个 `.debug` 文件后，CRC 校验不匹配，GDB 拒绝加载 |
| 仅行表并剥离普通符号 | 直接对剥离后的主程序做地址查询，成功返回文件名与行列号，函数名如预期显示为 `??`；显式对配对 `.debug` 文件使用 `--functions=linkage` 查询，成功读出完整 FL3 链接名。工具链必须清晰区分[源码名查询与链接名查询](https://llvm.org/docs/CommandGuide/llvm-symbolizer.html) |

<details>
<summary>可复跑的最小完整信息向量</summary>

将下面的 LLVM IR 保存为 `bump.ll`。该向量由独立 `DIBuilder` 实验生成，文本形式仅用于复现验证；Luna 内部的实际发射路径依然通过 LLVM-C API 直接构造，不经由文本 IR 拼接。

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

在安装有 LLVM 21 工具链的环境中，执行以下命令即可复现验证：

```sh
llvm-as-21 bump.ll -o bump.bc
llc-21 -O0 -filetype=obj bump.bc -o bump.o
llvm-dwarfdump-21 --verify bump.o
llvm-dwarfdump-21 --debug-info --debug-line bump.o
llvm-symbolizer-21 --obj=bump.o --functions=short 0x2 0x5
llvm-symbolizer-21 --obj=bump.o --functions=linkage 0x2
```

如需复现 `O2` 下的变量位置终止行为，可在 `%y = add` 之后插入上表中的 kill 记录 `#dbg_value(i32 poison, !9, !DIExpression(), !12)`，再分别将对照组与实验组两份 IR 交给 `opt-21 -passes='default<O2>,verify'` 和 `llc-21 -O2 -filetype=obj`，随后逐一对比两份输出中的变量位置覆盖范围与反汇编机器指令（不能仅以模块验证通过作为验收标准）。

</details>

### 7.1 接入 Luna 后的验收顺序

在完整能力逐步接入 Luna 编译器之后，按以下四个递进阶段组织端到端真实验收：

1. **行表与源码定位**：在真实 sysroot 下的多文件、多包工程中，覆盖跨包函数调用、提升闭包、宏展开与模板实例化，验证文件路径与断点落点。边界矩阵须涵盖不同目录下同名文件、制表符、CRLF 换行、多字节 UTF-8 标识符与字符串、无源码位置的辅助指令以及嵌套函数调用后的位置恢复；同时对照冷编译、热加载、插入空行和移动 checkout 目录四种增量场景。
2. **变量状态与复杂类型**：在同一个真实可执行文件的多个不同断点 PC 处停下，实际读取并核对形参、兄弟块同名遮蔽、局部移出、初始化中途失败边、分支重初始化汇合、闭包捕获变量以及用户 `Drop` 内的接收者值。类型覆盖必须实测常规结构体、枚举判别与 niche、按位打包与位域、错误结果 `!E T` 与可选类型 `?T`，**绝不能仅以元数据节点存在作为通过依据**。
3. **单态共享与高优化级别**：使用真实的默认全局分配器与两份独立自定义分配器构造调用，核验最终物理入口数量、`CallSite` 实例缩窄以及在信息不足时是否诚实呈现全部候选而不误归因。联合测试错误行与代数效应并存、效应恢复辅助项、`O0` 与 `O2`、跨 CGU 内联、ThinLTO、死代码消去与链接折叠；并横向比对开关调试信息前后的程序运行输出、Drop 清理顺序与外部 C ABI 一致性。
4. **发布交付与故障恢复**：逐项实测分离 `.debug` 文件生成与配对、多条 `--remap-path-prefix` 规则与冲突报错、调试级别切换、旧版缓存隔离、替换错配镜像、注入损坏的 `.debug_flurry` 扩展节以及系统缺少 `llvm-objcopy`/`llvm-symbolizer` 工具时的诊断提示。同步报告各级别的编译耗时增量、峰值内存占用、中间对象体积与最终调试文件体积。对于 Mach-O（dSYM）与 Windows MSVC（CodeView / PDB），必须各自在对应目标工具链上完成完整端到端验收后，方可正式声明支持。
