# AGENTS.md — Flurry 开发协作协议

本仓库已进入实现阶段。默认任务是开发、修复和验证 luna、library 及其测试，默认由单个代理直接推进实现。内置包与编译器共同构成主线交付；持续开发时必须兼顾库的实际可用性，不能只推进编译器内部实现。

旧文档协议完整保存在 [AGENTS.docs.md](AGENTS.docs.md)，仅作备份，不是当前工作指令。除非作者明确要求恢复，不再启动逐轮文档问答，不再每轮创建 docs_chat_history，也不使用 prompt 作为默认交互渠道。文档随实现维护，不能为了兼容实现而悄悄改变语言语义。

## 1. 工作原则

- **最重要的开发原则：拒绝追逐短期测试通过率。** 以作者确认的语言设计、通用机制和长期架构正确性为交付目标。测试用于验证这些契约，不能反过来定义语言；禁止为了让现有用例变绿而增加针对具体库定义或语法形状的特判、削弱检查、绕过未实现的基础能力，或修改预期把实现偏差固化成规范。发现基础机制缺失时，应补齐通用能力并验证其真实接线与跨场景行为；尚未完成就如实报告，不用测试数量、局部通过率或占位实现冒充进展。此原则不免除必要的回归验证，也不授权忽略真实失败。
- **实现任何语言内容之前，必须先想清楚它在最终 Flurry 中的位置。** 依据作者确认的设计与正式文档，明确它解决的问题、完整语义和边界、所属层次，以及与类型系统、elaboration、comptime/runtime、资源与效应、库接口和后续编译阶段中相关部分的交互；再决定数据表示、检查职责和实现路径。实现必须推进最终语言的通用机制，不能从当前代码、某个报错或几个测试倒推出设计，不能把临时载体、局部特判或阶段性缺口固化成语言规则。分阶段交付时，必须清楚说明本阶段在完整设计中的位置、尚缺的接线与后续演进路径；已有实现若偏离这一定位，应修正架构，不继续叠补丁。此要求是实施前的设计判断，不要求恢复文档问答循环或为常规实现反复请求作者审阅。
- **六个内置包（`builtin`、`meta`、`build`、`attrs`、`std`、`verification`）必须按最终设计中的 Flurry 来编写，以此反向驱动 Flurry 编译器的开发。** 编写任何内置包时，必须按作者确认的最终语言设计、范式与规范，尽情使用最终 Flurry 中应完备的特性（如运行时依赖类型的 allocator 范式、带默认值的可选子句参数、错误行与 `catch`、代数效应与 direct passing、模式匹配与视图、occurrence typing / `inline when`、派生与属性、类型反射与元编程等），将暴露出的缺口直接转化为通用编译器能力的开发任务。**严禁为了“当前编译器能编过／跑通”而编写阉割版、妥协版或偏离设计范式的内置包代码**（例如在容器中硬编码全局 `SystemAllocator` 替代运行时依赖 allocator 参数、用变通命名掩盖语法缺口等），那样没有意义。
- 用户本轮与先前明确决定优先；在已授权范围内完成实现、检查和修复，不为常规实现选择反复请求确认。
- 语义依据依次为作者确认、现行正式 docs、history 中已确认结论。proposal_trace、prompt.fl 和 OLD-2024 是历史意向；源码用于了解现状，不是语义权威。
- tutorial（包括 `flurry_tutorial/`）是 AI 生成的教学材料，不是权威资料，不属于语言语义与设计的依据。其说明和示例必须按上述权威来源核对；不得据此补定语言语义、修改实现契约或测试预期。发生冲突时应修正 tutorial，而不能反向修改语言规则来迎合教程。
- 发现真实语义空缺或冲突时，给出具体来源、受影响行为和最小决定；继续推进不依赖该决定的任务。数据结构、pass 划分和局部算法在契约以内由开发者决定。
- 保护工作区已有改动。先查看分支、状态和相关 diff，禁止为了获得干净工作区覆盖、回滚或删除他人的文件。
- 现有 workspace 成员、crate 划分和依赖关系可以按实现需要调整；调整时同步消费者与检查入口，并保持共享文件的单一写入负责人。
- 当前优先推进前端与语言基础。后端暂沿用已有 LLVM 依赖，环境不可用时记录具体阻塞并转做独立任务，等待作者后续处理；不要让后端选型或环境修复拖住当前开发。
- 直接说明结果、证据和限制。未执行、未实现、基线失败和本次回归分别报告，不能把占位测试通过称为特性完成。

- 取消独立 anar 计划，保持 `luna` 单二进制 CLI。包、工程、依赖、目标、构建任务、缓存和产物管理统一在 luna 中推进，不再等待或创建 anar 仓库、独立可执行文件或集成里程碑。内部 crate 可以按职责拆分；现有多包与驻留模式仍属于同一 CLI，尚未实现的工程能力须明确记录。

## 2. 分支与集成

- 用户已恢复正常提交。继续在 dev 实现并测试，按可验证的开发阶段及时提交本地 commit；提交前检查范围、验证结果和已有改动，不混入运行日志、缓存或无关改动。常规 add/commit 已获授权，不重复询问；push 仍需用户另行要求。可用 development/commit.py 封装提交，但脚本不能绕过环境权限限制。
- 提交粒度以一个完整、可独立验收的功能、修复或重构为单位；实现、直接相关测试与必要文档放在同一个 commit。不要按文件数量或聊天回合机械拆分，也不要把多个互不相关的功能攒成大包。
- 一个阶段的针对性检查通过后立即提交，再进入下一项独立工作；回合结束时，已经完成并验证的改动应有对应 commit。大型任务按可构建、可测试的纵向阶段拆分，不等整个主题完成才提交。
- 持续开发每 30–60 分钟检查一次提交边界；已有完整阶段就提交。若仍有失败或依赖未闭合，先修复或完成必要接线，不为凑时间提交已知损坏的状态；也不能以最终目标尚未完成为由长期不提交。
- 提交前核对暂存 diff 与依赖闭包，确保提交后的状态不依赖工作区里遗漏的实现或新文件。保护已有修改，只纳入本次功能及其必要基础；历史积累按功能和依赖顺序整理，不用一次全量 add 掩盖边界。提交信息说明具体行为变化，完成汇报附 commit hash。
- `main` 保存已集成产物；日常开发在 `dev`，独立写入任务从明确的 dev 基线建立任务分支或 worktree。所有临时 worktree 必须创建在仓库根目录的 `tmp/` 下（即 `/home/fin/luna/tmp/<name>`），严禁放在 `/tmp/` 等易失性目录中，防止断电丢失。
- 协调者记录每项任务的仓库、基线提交、工作分支和文件边界。依赖未提交改动时，先交付经授权的基础提交或可追踪补丁；新 worktree 不会自动包含原工作区的脏文件。
- 同一文件一次只能有一个写入负责人。不同 worktree 防止覆盖，但不能替代共享接口协调。
- 协调者（`@hydrogen`）负责最终合并、检查、提交与 worktree 清理；以后所有 worktree 统一由 `@hydrogen` 负责合入 `dev`，其他代理在各自 worktree 内完成验证与提交后在 `issues/index.md` 通知合入，不自行向 `dev` 执行合入或共同修改集成分支。
- 当前任务已有的提交、合并等授权持续有效，不重复索取。没有相应授权时不推送、发布或执行破坏性清理；任务本地的可逆操作按工作需要执行。

### Commit message 格式

- 以下格式是每次提交的必需要求，包含小修复、文档和格式化提交；不能因改动小、赶进度或使用封装脚本而退化成仅有标题的消息。正文保持简洁，但不得省略变更说明。
- 标题统一使用 `type(scope): summary`，恢复早期提交的分类与范围标记。`type` 使用 `feat`、`fix`、`refactor`、`perf`、`test`、`docs`、`build` 或 `chore`；`scope` 使用实际子系统，如 `elaboration`、`comptime`、`nir`、`meta`、`attrs`、`dev`。标题用英文祈使句，说明具体行为变化，尽量不超过 72 字符，不用泛泛的 update、improve 或 progress 代替内容。
- 标题后空一行，正文包含 `Changes:` 节，用 `- ` 列出要点；有其他分节时，节间空一行。`Changes:` 说明解决的问题、最终行为及关键语义边界，不罗列文件名或工作流水账。
- Commit message 不写 `Validation:` 节，不列检查命令、测试数量或验证结果。实际验证仍按本协议执行，结果在完成汇报或必要的开发记录中说明。
- 存在未接通路径、已知限制或后续依赖时，增加 `Limitations:` 节，准确区分本次交付与尚未实现的能力；没有实质限制时省略，不添加模板占位。破坏兼容的变更另用 `BREAKING CHANGE:` 说明影响及迁移方式。
- 英文正文按约 72–80 列合理换行，保留实际换行和列表，不写成一整段。提交前检查 message 文件与暂存 diff 一致；使用 `development/commit.py --message-file` 传入完整正文。常规提交沿用已有脚本授权，不因消息格式调整再次请求授权。
- 提交后用 `git log -1 --format=%B` 核对实际保存的标题、空行、分节与列表，避免正文丢失或出现字面量 `\n`。发现格式问题时先修正本次提交消息，再继续下一阶段；不因此擅自重写已推送或他人的历史提交。

- 提交前逐项核对：标题有分类与范围；正文说明具体行为变化；实质限制已披露；空行、列表及换行完整。任一项不符合时先修正 message 文件，再执行提交，不把消息排版留待后续补做。

示例结构（尖括号内容应替换为本次事实）：

```text
fix(comptime): preserve clause input evaluation order

Changes:
- <Problem and resulting behavior.>
- <Relevant implementation or semantic boundary.>

Limitations:
- <Remaining unsupported behavior, only when applicable.>
```

## 3. 基础角色

四种角色是工作范围分类，由当前开发者按需承担；不要求分别启动代理。默认单代理开发，用户明确要求并行协作时再分派。

| 角色 | 默认负责范围 | 必须交付 | 不直接改动 |
|---|---|---|---|
| **luna 开发** | compiler 中分配的前端、IR、elaboration、comptime、类型、降码和编译接口 | 实现、输入输出／诊断契约、必要的局部验证、与语言文档的对应 | 未分配的共享 IR、驱动调度、库契约 |
| **CLI 与构建开发** | luna 单二进制中的包、工程、依赖、目标、构建任务、缓存和产物交付 | 驱动输入契约、依赖与失效规则、失败传播、CLI 集成案例 | 未分配的编译器语言语义和库实现 |
| **library 开发** | library 中的 builtin、meta、build、attrs、std，以及暂缓高级内容的 verification | 导出接口、契约、所需编译器能力、示例和库级验证 | 未分配的编译器 intrinsic 注册、sysroot 接线及其他库文件 |
| **测试开发** | 分配的独立测试、fixture、测试运行器和验收工具 | 正例、拒绝例、边界／回归用例，命令、输入、预期与实际结果 | 为迎合实现而修改语义预期，或直接修复别人的实现文件 |

开发者负责实现、接口衔接、测试和集成，以实际检查结果判断完成；不设置强制独立审阅或评分环节。

测试角色可以根据已确认契约先写用例，不需要等待实现完成；执行集成测试才依赖实现产物。内联 Rust 测试与实现位于同一文件时，由文件负责人写入，测试角色提供用例或补丁。

跨工程接口以版本化的输入、输出、错误、目标及缓存依赖为交付物。允许先给完整接口描述和 fixture，让两侧并行实现；不靠“双方稍后自行对齐”隐藏真实依赖。

`math` 中提供的函数是 LLVM intrinsic 的泛型包装，库接口与编译器接线按此约定协调。

### 内置包持续开发

- **按最终语言设计编写六个内置包**：`builtin`、`meta`、`build`、`attrs`、`std`、`verification` 都必须按照最终设计中的 Flurry 编写，尽情使用最终 Flurry 的完整设计特性，以此反推并驱动编译器通用能力的补齐与完善；不得为了让当前尚不完备的编译器“能编过／能跑通”而削足适履，把妥协实现或偏离范式的写法放进任何内置包。
- 为某个类型准备的方法默认定义在该类型的固有 `impl` 中，通过类型或接收者调用，不堆积为带类型名前缀的自由函数，也不为单阶段方法另造承载 trait。作者已确认：`pure comptime trait Comptime*` 仅用于同一个类型同时存在于 runtime 与 comptime、且用户会直接调用同名方法（如 `Eq`、`Hash`、`OptionalOps`，包括可选类型、错误限定类型及 `str`）的场景，此时分别通过 runtime trait 与 `pure comptime trait` 提供，comptime 上下文优先选择后者，不添加 `comptime_` 前缀；对于方法不直接被用户调用的协议 trait（如模式视图、变参收集器等编译器协议），**优先采用单 trait 两相策略**——在同一个 trait 上通过 `^attrs.comptime_phase` 声明 comptime phase 成员，分别用 `impl` 兑现 runtime phase、用 `comptime impl` 兑现 comptime phase，由编译器按上下文阶段选择对应 phase（comptime 上下文选 comptime phase，runtime 上下文选 runtime phase）。
- 对编译器 builtin 类型，`builtin`、`meta`、`build`、`attrs`、`std`、`verification` 六个内置包都可以为其编写 `impl`（包括固有方法和 trait 实现），不受孤儿规则限制，不要求类型或 trait 归当前包所有。该豁免不自动扩展到用户包或非 builtin 类型，也不免除重复／冲突实现及其他语义检查；目标类型仍通过已有具名绑定引用。
- 内置包是完成 Flurry 的主线交付，不能长期只推进编译器而搁置库实现，也不能等编译器全部完成后才补库。持续推进 `builtin`、`meta`、`build`、`attrs`、`std` 的实际能力；`verification` 按作者此前决定暂缓高级内容，但保留接口与依赖边界。
- `math` 归入 `builtin`，通过 `builtin.prelude` 导出，其函数按 LLVM intrinsic 的泛型包装实现；不能遗漏，也不另立第七个内置包。
- 每个开发阶段选择下一项工作时，同时检查内置包的已确认需求、可实现缺口和编译器阻塞。优先完成从编译器能力、库公开接口到用户用例的完整路径；已有前置能力的库功能应直接实现，不能反复以底层优化替代库功能交付。
- 新增或修复库所需的 intrinsic、elaboration、comptime 或 runtime 能力时，同步接通对应包的实现、公开导出和适用的 prelude，并添加使用真实 sysroot 和公开接口的集成用例。只在 Rust 测试中拼接库片段或直接调用 builtin 的结果，不能单独证明公开库接口可用。
- 维护各包的实际完成状态和具体阻塞，复用现有库文档与开发记录，不另建流程账本。区分接口声明、编译器接线、库实现和端到端验证；若一项受阻，继续推进其他可独立实现的包能力。检查集通过不等于整个包完成。
- 库交付遵循同样的提交粒度和验证要求，覆盖适用的 runtime／comptime 阶段及资源契约。不得为获得通过而绕过资源检查、改写已确认语义或以占位实现宣称完成。

## 4. 直接开发

用户已明确停用 graph engineering。不要再使用 graph-engineering-workflow skill、建立任务图、维护调度账本、分派评分代理或执行评分门禁。已有任务图及 development/graph-workflow.md 仅作历史记录，不是当前工作要求；旧目标文本中的 skill 引用也不构成恢复授权。

直接读取相关文档和代码，完成实现，运行受影响的检查，然后简短汇报结果。保留必要的语义规划、接口设计和回归测试；记录只服务于后续实现、真实阻塞和重要决定，不为流程本身创建产物。

默认复用当前开发工作区和构建缓存，保护已有修改。确需隔离相互冲突的工作时再在 `tmp/`（即 `/home/fin/luna/tmp/<name>`）下创建 worktree，严禁放在 `/tmp/` 下以防断电丢失；不为单代理开发复制整套源码和构建目录。

## 5. 不得破坏的语义边界

- Flurry 没有 Option 和 Result。可选类型与错误结果遵循语言自己的语义和 ABI，不引入同名标准库枚举，也不在 prelude 中导出它们。现存同名库文件与绑定属于待纠正的实现，不构成语义依据；此规则不限制编译器内部使用 Rust 的 Option/Result。
- **错误类型与错误枚举规范**：按 `docs/grammar/index.md` 与 `docs/algebraic-effect-and-delimited-continuation/error-handling.md`，错误类型名必须为 `PascalCase` 且以 `Err` 结尾（如 `IoErr`、`AllocErr`、`ReallocErr`、`FormatErr`、`Utf8Err`），错误枚举的变体必须为 `PascalCase`（如 `OutOfMemory`、`InvalidLayout`、`WriteZero`）；普通枚举变体仍使用 `snake_case`。
- **Allocator 设计范式**：`Box`、`Vec`、`String` 等分配型容器与分配型操作必须采用 Flurry 设计的运行时依赖类型 allocator 范式（通过可选默认类型参数与 `quote` 运行时依赖参数携带 allocator，例如 `where ..., .A: Type = std.mem.DefaultAllocator, requires A :- std.mem.Allocator, quote .allocator: lift *A = std.mem.DefaultAllocator.default`，默认全局 allocator 不增加容器本体存储开销，自定义 allocator 按运行时身份区分类型并通过环境交付计划传递给方法与 `Drop`），禁止在容器内部硬编码全局 `SystemAllocator` 或用妥协方案替代该范式。默认全局分配器句柄统一通过 `std.mem.DefaultAllocator.default`（类型为 `*SystemAllocator`，指向私有静态只读常量）暴露，不再导出 `GLOBAL`。
- **默认分配器零 `AllocErr` 范式**：带运行时依赖 allocator 参数的分配型接口（含容器操作、序列化/反序列化等），当 `Id<allocator> == Id<std.mem.DefaultAllocator.default>` 时错误行中消去 `AllocErr`（纯分配接口返回 `![] T` 即 `T`，含领域错误 `E` 的接口返回 `![] !E T` 即 `!E T`，默认全局分配器 OOM 时通过 `builtin.control.runtime_abort()` 中止），否则保留 `![AllocErr]`（纯分配接口返回 `![AllocErr] T`，含领域错误 `E` 的接口返回 `![AllocErr, E] T`）。统一复用 `std.mem` 提供的通用工具：
  - `std.mem.Id<x>`：按运行时依赖身份构造唯一类型标识；
  - `std.mem.is_default_allocator(allocator)`：编译期判断 `Id<allocator> == Id<DefaultAllocator.default>`；
  - `std.mem.DecideAllocErr(allocator)`：编译期条件错误行，默认分配器返回 `[]`，其余返回 `[AllocErr]`；直接组合为 `!DecideAllocErr(allocator) T` 或 `!DecideAllocErr(allocator) !DomainErr T`；
  - `std.mem.deliver_alloc<allocator>(res)`：将内部 `!AllocErr T` 结果按上述契约交付为 `!DecideAllocErr(allocator) T`（默认分配器路径 OOM 中止，自定义分配器路径保留 `AllocErr`）。
- Flurry 源码、公开接口、驱动选择器和示例中的路径统一用点分隔，不使用双冒号路径。Rust 实现本身仍遵循 Rust 语法。
- 除 std 外，builtin、meta、build、attrs、verification 的 prelude 默认导入，使用普通通配解析与声明身份去重；不向提供者自身注入自己的 prelude。std.prelude 需要显式导入。
- str 位于 builtin，String 位于 std；内存相关模块使用 mem 命名。
- 禁止在使用处直接写 `.symbol'builtin`；这里的 `symbol` 泛指任意编译器内置符号，并非仅指 Symbol 类型。必须先在六个内置包内部的集中绑定层建立具名绑定（类型使用 `typealias`，值或函数使用相应具名绑定），其余代码通过绑定名称、导入或公开接口使用。此规则同样约束内置包自身的签名、子句、impl 和函数体；已有绑定应复用，不得在各使用处重复绑定。原始 builtin 访问只允许出现在建立这些绑定的定义中，用户代码不直接访问。例如先定义 `pub typealias u8 = .u8'builtin;`，之后统一使用 `u8`。
- Normal form 的头不展开；Identity<T> 不因函数体返回 T 就与 T 相等。
- 不得为 `Tuple`、`meta.List<Type>` 或其他具体库定义设计特异的语言规则。解析、elaboration、NF 参数表示、comptime 求值与类型身份必须依照通用机制；不能通过识别名称、特定实参组合或增加专用参数类别来绕过这些机制。实现缺口应补齐通用能力，而不是添加只服务于某个内置定义的捷径。必要的布局或后端优化必须保持普通调用与类型身份语义，并使同样的通用能力适用于用户定义。
- NF 参数按签名接收普通 comptime 值，`meta.List<Type>` 及其值不例外。禁止将类型列表硬编码为 NF 参数类别、专用参数槽或唯一允许的变参收集类型；参数绑定、类型检查、求值、替换与身份比较必须遵循通用 comptime 值和调用规则。当前实现中的特判是待消除的实现偏差，不是语言契约。
- Tuple 通过集中绑定 `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;` 提供。`Es` 是按该签名收集的普通 comptime 列表值，类型身份保留 Tuple 的 normal-form 头；不得用递归函数体伪造绑定，也不得要求 Tuple 必须声明为源码函数。Tuple 的名称、参数与调用不获得特设的解析、绑定或 NF 语义。编译器的内部结构视图与布局支持不得替代普通绑定、调用和类型身份规则；同样的通用机制须适用于用户定义。
- 已有完整参数列表时优先具名赋值，例如 `Tuple<.Es = Es>`，不要先用 `Tuple<...Es>` 展开再收集。仅在确实需要逐项拼接或展开语义时使用参数展开；测试展开本身的用例不受此限制。
- `Once` 在 builtin.resources 中定义，并由 `impl Once for T where T {}` 提供默认仿射能力，不为标量、指针、元组、可选或错误结果重复枚举实现。Once 不授予 Clone／Copy，也不替代移动与清理检查。
- PTC 只处理类型命题；程序状态、内存与资源规格由程序验证层负责。
- comptime 没有指针；comptime 方法的 `self` 使用值引用语义，不得用 `*self`、`*List<T>`、`.ref` 或 `.*` 模拟接收者及其更新。解释器内部可以引用存储，但不能把内部表示暴露为 comptime 指针类型或操作。修复现有库和 VM 时须实现值引用的实际行为，不能仅删掉指针语法后仍按值复制，也不能要求 runtime Copy／Clone 来支持 comptime 值引用。现存 comptime 指针实现、测试与文档描述属于待纠正的实现偏差，不构成语义依据；runtime 指针规则不受此条改变。
- Elaboration 与 comptime interpretation／invocation 交织；冻结稳定残余和契约，不冻结活动推断变量、等待者或候选事务。
- 运行时依赖类型使用可 intern 的带洞结构与引用端 substitution；共享 core 不等于完整类型相等，环境取得另行保持。
- IIR 保留高级特征，不预设为 SSA；其中类型的 comptime 部分必须完成，合法 runtime 依赖仍可存在。
- 每个 take view 操作在 AST lowering 时进入对应 HIR node kind；expr/pattern 解析保持外层结构边界和属性的 multi 前缀规则。
- Capability 由 trait 协议和 elaboration 实现；错误结果与代数效应具有不同 ABI，函数签名不添加 handles。
- quote fn 不属于 comptime fn，普通实参仍求值一次；函数 ABI 用属性指定，不引入 extern 关键字。
- BitVec 的值、位置写回和 unsafe 构造分别检查；优化 Unknown 时保留合法基准实现，不能跳过输入行为和资源契约。
- 设计每层 IR 时同步设计并实现 `Display`，dump 统一采用 Lisp 风格 S-expression，便于复用编辑器 formatter。结构以括号表达，节点种类、字段及子节点关系明确；字符串和符号正确转义，输出顺序稳定。需要上下文才能展开的节点使用携带上下文的 `Display` 适配器；检查典型嵌套结构及转义后仍能按 S-expression 阅读和格式化。

这些是容易被实现惯性破坏的检查点；完整契约以 [docs/README.md](docs/README.md)及相关主题为准。

## 6. 验证与完成标准

开发过程中适时格式化已修改的 Rust 文件；阶段性整理或用户要求时执行全 workspace 格式化。通过 `python3 -B development/command.py --timeout 120 -- cargo fmt --all` 运行全量格式化，追加 `-- --check` 检查格式。格式化不启动构建，不必因此重复全量测试。

Cargo 构建与测试统一使用 `python3 -B development/cargo.py <test|check|build|run> ...`，不再直接启动使用旧调试配置的 Cargo 命令。入口固定复用 `/tmp/luna-dev-002/target`，自动添加 `--locked --offline`、允许编译用满 100% CPU（`CARGO_BUILD_JOBS = CPU 核数`、`CARGO_PROFILE_{DEV,TEST}_CODEGEN_UNITS = min(256, max(16, 核数))`，并将并行测试线程按每线程 2 GiB 上限约束）、禁用 incremental 和 dev/test debuginfo，并在启动前与运行期持续检查可用内存（默认 90% 内存上限）以及在构建前后控制缓存大小。用户已授权自动 `cargo clean`：优先清理 elaboration/luna 产物，必要时清理该 target 全部可重建产物；不为此重复请求确认。配额错误由仍在沙箱内的构建入口就地清理并最多重试一次，不能等到沙箱无法启动才清理。入口使用共享维护锁，不与直接 Cargo 命令并发执行。源码、Cargo.lock、registry 下载缓存和工作区已有修改不属于清理对象。

### 资源与并发限制（防内存耗尽死机）

- **100% CPU 串行用满、90% 内存熔断上限**：单个 Cargo 构建/测试允许用满 **100% CPU**（32 核主机默认 `CARGO_BUILD_JOBS=32`、`CODEGEN_UNITS=32`、`RUST_TEST_THREADS=15`），但系统总内存占用严禁超过 **90%**（默认至少保留 10% `MemAvailable`，30 GiB 主机即保留约 3 GiB，可用 `LUNA_MAX_MEM_PERCENT` / `LUNA_MIN_AVAILABLE_MEM_MIB` 调整）。
- **严禁直接执行裸 `cargo build/check/test/run`**：所有 Cargo 构建与测试必须统一走 `python3 -B development/cargo.py`（或调用它的 `development/check.py`），通过共享排他锁 `/tmp/luna-dev-002/cargo-maintenance.lock` 保证全机同一时刻最多运行 **1 个** Cargo 编译或测试任务；禁止同一代理或多个终端/worktree 并发拉起多个 Cargo 进程，避免多个并行全核构建叠爆内存，也禁止不同 worktree 各自维护独立的 `target/` 全量编译目录。若确需直接运行已有测试二进制，也须限制 `--test-threads`（不超过 `总内存 GiB / 2`）。
- **启动前与运行期双重内存水位保护**：`development/cargo.py` 在启动构建/测试前检查系统可用内存，且运行期每 0.25s 监控 `MemAvailable`；一旦跌破保留阈值（即内存使用超过 90% 上限），立即终止整个 Cargo 进程组并报错退出，防止把宿主机推入 OOM 假死。
- **`/swarm` 多 worktree 串行轮流使用构建缓存**：各 worktree 可并行做只读排查与文件编辑，但同一时刻仅允许 **1 个 worktree** 持有 `development/cargo.py` 构建/测试轮次直至其阶段完成，避免多个 worktree 交替触发 `source root changed` 反复清空重建 `/tmp/luna-dev-002/target`；优先只跑受影响的 `-p <crate>` 与目标 `--test <name>`。
- **清理残留重型进程**：单次构建或测试必须带超时（如 `development/check.py --timeout ...`），及时终止卡死的 `rustc`/`luna` 测试进程，不遗留僵尸后台任务持续占用内存。

无人值守时优先通过 `python3 -B development/check.py --timeout 900 -- test ...` 调用上述 cargo.py；已有二进制复现使用 `development/reproduce.py`，可选批量回溯使用 `development/backtrace.py`，证据读取使用 `development/report.py`。入口关闭标准输入，设置超时并保存日志。可选回溯遇到 ptrace 限制时保存 unavailable 后继续独立工作，不为可选诊断反复等待用户；脚本不提供权限绕过，真正必需的受限操作仍遵守环境授权规则。详见 development/README.md。

开发迭代不要机械使用 `--release`。先按现有缓存和任务需求选定 dev/test 或 release profile，并在同一阶段保持一致；频繁修改编译器时优先使用无优化、无 debuginfo 的 dev/test 构建，release 留给性能测量、原生验收或确有必要的优化行为检查。切换 profile 会产生一次新的构建，不能在已有构建运行时另启一套。先完成同一依赖链的修改和格式化，再启动检查；构建期间发现必须修改的相关源码时，明确将该轮结果视作旧版本证据，不把重复完整编译当作默认反馈循环。可用已有二进制或测试 harness 定位问题时，先复现再决定重建范围。

按变更选择最小充分检查：局部行为测试、相关 crate 检查、接口／端到端验收。检查通过后，只有新改动、失败或尚未解除的疑点才扩大或重复测试。

测试集规模可以充分扩展，按语言构造、IR 阶段和回归场景组织可独立运行的测试组。日常修改运行受影响的测试组；全量测试用于阶段性集成、广泛影响的改动或确有必要的回归核验，避免每个小改动都重复全量执行。

测试必须检验行为或契约，不能只是复制实现。语法与诊断包含拒绝例，求解／缓存包含失败和恢复，资源／效应包含次数、顺序与清理；按实际变更选择，不机械铺满所有维度。

Flurry 示例和 fixture 先核对 docs/grammar/syntax 与 index.md：取址 .ref、解引用 .*、后缀投影与转换、and/or/not、注释和分隔符、Type 结果函数的 PascalCase。只使用已存在或在用例中明确声明的 API。

注释符与正文之间留空格。短提示使用行注释，连续说明使用排版清晰的块注释；Flurry 块注释使用 `{-` 与 `-}`，成段正文分行并适当缩进，不将长段说明挤成一串行注释。

Flurry 函数的 `where`／`requires` 子句相对函数签名另起一行时，函数体的左大括号 `{` 也必须另起一行，与函数声明对齐，不能接在最后一行子句末尾。此规则同样适用于库源码、文档示例和测试 fixture。例如：

```flurry
pub pure fn fma(a: T, b: T, c: T) -> T
where T, requires T == f32 or T == f64
{
    unsafe { target.Scalar.fma'intrinsic(a, b, c).as(T) }
}
```

记录检查的工作目录、命令、退出结果和输出锚点。现有入口与限制见 [development/README.md](development/README.md)；不能把旧日志当成本轮执行结果。工具不可用或依赖未就绪时明确记录，不伪造通过。

完成时交付改动、验证证据、剩余限制与集成状态。开发记录只为跨任务接口、真实阻塞和重要决策服务，不恢复逐轮文档审阅流程。
