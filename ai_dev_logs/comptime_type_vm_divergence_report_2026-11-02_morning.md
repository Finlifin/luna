# Flurry（`luna`）编译器与内置库实现—设计符合度早间检查报告（2026-11-02 早报）

- **检查时间**：`2026-11-02 09:00 CST`（早间检查）
- **检查仓库与基线**：`/home/fin/luna`，分支 `dev`，当前已提交 `HEAD` `2975e0c4`（`2026-11-02 08:55:18 +0800`，`fix(verification): retain bounds of unsigned bit reconstruction`）。对比昨夜晚报基线 `f0ad0fcf`（`2026-11-01 21:19:21`，`fix(nir): rewrite metadata selectors alongside frozen entries`）。
- **权威依据**：作者已确认结论、现行 `docs/`，以及 `AGENTS.md` 第 5 节。本区间已提交的文档修订是 `docs/program-synthesis/bitvec-algebra.md` 与 `docs/resource-management/runtime-purity.md`。
- **评估边界**：第 1–6 节只记录 `f0ad0fcf..2975e0c4` 的已提交代码。工作区里仍未提交的 diff 记在第 7.3 节。

---

## 1. 区间体量与相对昨报的位移

### 1.1 体量

`f0ad0fcf..2975e0c4` 共 **79** 次提交、**212** 个文件、`+15,938 / -1,300` 行。时间从 `2026-11-01 21:29` 的 `bf630388` 到今早 `08:55`。按小时：21 时 3 笔、22 时 5 笔、23 时 6 笔、0 时 6 笔、1 时 9 笔、2 时 7 笔、3 时 7 笔、4 时 14 笔、5 时 11 笔、6 时 8 笔、8 时 3 笔。7 时没有提交。

范围标记：`comptime` 32、`ptc` 12、`meta` 10、`elaboration` 7、`builtin` 4、`cmtt` 4、`iir` 3，其余 `verification`、`purity`、`lowering`、`hir`、`definitions`、`inference`、`nir` 各 1。`query`、`middle`、`comptime_executor`、`codegen` 无提交。

已提交目录净增：

| 路径 | 文件数 | 净增行 |
|---|---:|---:|
| `compiler/comptime_interpretor` | 54 | +4,000 |
| `compiler/luna` | 25 | +3,332 |
| `compiler/ptc` | 17 | +2,151 |
| `compiler/elaboration` | 22 | +1,379 |
| `development/` | 17 | +837 |
| `compiler/type_resolution` | 13 | +697 |
| `compiler/iir` | 7 | +616 |
| `compiler/nir` | 14 | +536 |
| `library/meta` | 13 | +272 |
| `compiler/materialization` | 4 | +189 |
| `compiler/ast_lowering` | 4 | +154 |
| `compiler/comptime_compiler` | 2 | +138 |
| `compiler/hir` | 7 | +126 |
| `library/builtin` | 6 | +91 |
| `compiler/program_verification` | 3 | +64 |
| `compiler/resolve` | 2 | +35 |
| `docs/` | 2 | +21 |

`development/` 的 837 行是记录和示例，不单独构成语义。今早已提交树上 30 个 crate 为 `src/` **381,734** 行、`tests/` **377,148** 行，合计 **758,882** 行。六个内置包 **50** 个 `.fl` 文件、**4,689** 行。昨报公布的 375,019 / 370,501 是当时工作区快照，其中已经含有后来由 `bf630388` 提交的元数据 diff，所以不能把两个绝对数相减当成精确增量。区间增量以上面的 `git diff` 为准。

当前与昨报判断直接相关的行数：`comptime_interpretor` `src/` 56,853、`tests/` 12,070；`ptc` 11,563 / 5,224；`elaboration` 102,798 / 11,430；`iir` 11,248 / 3,525；`luna` 29,425 / 286,773。`comptime_executor` 仍是 `src/` 258 行。

内置包：`builtin` 18 文件 1,951 行，`meta` 21 文件 2,625 行，`build` 5 文件 75 行，`attrs` 4 文件 26 行，`std` 1 文件 10 行，`verification` 1 文件 2 行。

### 1.2 相对昨报十二条的变化

| 维度 | 昨报 `f0ad0fcf` | 今早 `2975e0c4` |
|---|---|---|
| **D01** 单一字节码 VM | 清理与效应仍禁用字节码；树解释器 53,306 行 | **门控未改，树解释器增至 56,853 行。** `bytecode_invocation_available` 仍要求 `comptime_only`、字节码开启、`cleanup_schedule` 为空且效应环境为空。 |
| **D02** 跨调用缓存 | 会话内索引与弱常量池 | **`IIR` 增加声明索引，并把不可变构建元数据留在编译期实例里。** 见第 3.3 节。`query` / `middle` / `comptime_executor` 仍无提交，没有新的跨查询 VM 世界。 |
| **D03** 交织与容器代价 | 闭合列表摘要可在抽象作用域复用；无挂起 | **列表存储改成可共享的平衡树；挂起仍无。** 拼接共享不可变叶，按下标读取不展平。可变切片会拆出独立快照。调用拷贝计量仍按展开后的载荷计费。见第 3.1 节。 |
| **D04** `Tuple` / `List` 零特判 | `Role`、`NormalFormArgument`、`Term::Tuple` 仍在 | **`list_length` / `list_concat` 改成带显式 `Type` 输入的普通依赖函数。** `BuiltinCallable`、`Role` 和 `NormalFormArgument` 没有删除。`tuple_heads` 仍被排除在 PTC 应用模型之外。 |
| **D05** NF 头与值域 | 有限模型只接受标量和 `Type` 实参 | **模型实参扩到名义值、可选值、错误值、元组值和记录值；方法值可以作 NF 输入。** `Term` 增加 `MethodValue`，现为 44 个变体。浮点、未解析值存储和列表载荷仍不在 `argument_with_types` 里。用户 `Eq`/`Hash` 仍不能由宿主表示相等推出。 |
| **D06** `TypeCore` / `EnvironmentPlan` | 生产绑定是 `bind(core, vec![])` | **未改。** `iir/src/lib.rs` 与 `template_storage.rs` 仍是空参数表。编译器 Rust 源码仍无 `EnvironmentPlan`。 |
| **D07** `lift` | 无运行时依赖类型 | **无对应提交。** |
| **D08** `BitVec<n>` | `Primitive::BitVec(usize)` | **原语表示未改。** 已提交文档和验证补上了无符号重建的源宽度界，见第 4.3 节。开放符号位宽签名没有新的类型表示。 |
| **D09** PTC | 4 类 `Atom`；显式 `Type` 输入已进义务事务 | **`Atom` 仍是 `TypeEqual`、`IntLe`、`Kind`、`Trait` 四种。** 模型侧增加词法作用域见证、闭合效应行、结构值和限定值。效应行解释只作模型证据，不选择处理器，也不重排源行。见第 2 章。 |
| **D10** 增量 Query | 仅 `hir_package` | **零提交。** |
| **D11** CMTT、构造器、反射、宏 | 具体 `NewtypeBuilder`；模板展开仍大段未实现 | **单个上下文体输入的共享函数模板可以检查并装到实例上。** 零个或多个体输入、延迟签名和显式模板子句替换仍拒绝。宏与 ABI 降码无新提交。 |
| **D12** 编译期无指针与内置包 | 40 个操作走 `TyPlaceholder`；`std` 10 行 | **`meta` 的编译器操作绑定写上了显式 `comptime fn` 签名，固定签名走普通调用。** `operation()` 名单仍是 40 个名字。`integer_representation` 与 `comptime_integer_convert` 在原始绑定没有阶段注解时仍直接降级。`std` 仍是 10 行。编译期 `List`、`?T`、`!E T` 和 `Integer` 有了 `ComptimeEq` / `ComptimeHash`。运行时 `Eq`/`Hash` 覆盖可选和单标签错误结果。 |

---

## 2. PTC 模型：词法作用域、结构值与闭合效应行

`Atom` 的四个变体没有增加。本区间的 PTC 工作都在既有求解出口上扩大模型能解释的项。

`de21ce8a` 按绑定深度和索引表示作用域内的 `Type` 赋值，反模型在原作用域回放，歧义仍要求同一个词法环境。`ac0846dd` 把这项用到闭包环境的 `Type` 输入。提交说明写明：带可调用局部绑定器的模型仍不支持；trait 真值仍要实现世界的证据，不能任意赋值。

`model_applications.rs` 的实参判定从昨报的标量加 `Type`，扩成递归包：

- 标量仍是 `Unit`、`Bool`、`Char`、`Integer`、`String`、`Symbol`、`BitVec`。浮点不在其中。
- `NominalValue` 要求类型是 `Nominal`，字段递归满足同一判定。注释写明：形成检查发生在 PTC 准入之前；这个载体不因此获得集合或布局权限。
- `OptionalValue`、`ErrorValue` 分别要求 `Optional` 与 `ErrorResult` 类型。
- `TupleValue` 与 `RecordValue` 可以出现。记录标签必须唯一。
- `Type` 叶只在调用方给出的 `closed_type` 判定通过时成立。待解源类型可以参与应用发现，不参与见证回放。

形状检查有 256 层深度和 100,000 次访问上限，避免在正式预算拒绝之前递归扫无限包。`tuple_heads` 里的头仍然不能成为应用模型的头。`f0d232a1` 的后续提交把名义载荷纳入解释；`0442f8d5` 纳入限定值。`e8dbe75d` 当时写的“名义聚合、列表载荷和含 `Type` 的结构尚未解释”只对列表载荷仍然成立：`argument_with_types` 没有 `List` 值分支。用户相等和哈希仍不能从 Rust 表示相等推出。

`model_effects.rs` 重建闭合效应行，只作为模型证据。相等出现保持稳定顺序；只有已经证明不同的标签可以在这个域里交换。它不重排源行，也不选择处理器。`1346d667` 的限制仍然有效：循环行、浮点、未解析值实参、可调用局部绑定器、实现世界里的 trait 模型，以及任意行嵌入证据，都不在这项里。

推断侧 `d9aaf19f` 在候选事务里保留嵌套帧。`c15e87c6` 是限定输入歧义的显式解析测试，没有新的原子种类。

---

## 3. 编译期值：列表树、普通函数操作与 `IIR` 元数据

### 3.1 列表

`98359985` 把列表载荷做成平衡持久树（`list_values/storage.rs` 的 `Leaf` / `Branch`）。普通拷贝和拼接共享不可变叶；唯一的连续缓冲区仍可原地复用；可变视图从快照上拆出独立副本；已检查追加回滚时恢复前缀摘要。表示大小、深度和类型准入不因为共享而省略。

`a73a2c06` 给绑定的 `list_length` 与 `list_concat` 普通依赖签名，显式携带 `Type` 输入。`meta` 的列表方法走这些绑定。Normal Form 头、源求值顺序和已检查的结构观察保留。拼接按分配的路径或移动的槽位计费，不按展开后的结果长度计费。随后 `da1936b0` 读持久元素时不展平，`196d8c5f` 遍历持久载荷时不拷贝。

仍在的边界写在这两个提交的 Limitations 里：调用拷贝计量仍用保守的展开载荷成本；连续视图和一般元素修改会物化平坦载荷；非均匀载荷的检查点仍逐元素查看。普通调用追加的规模回归当时标成仍在调查。这不是“所有列表操作都已是总体线性”。

`9c7d4f9f`、`8f941d27`、`9e6563f0` 把已观察域留在列表构造和操作上，并在执行前拒绝具体 `IIR` 体里域不兼容的下标、长度和拼接。

### 3.2 编译器操作改成带签名的函数值

`2c4cb42e` 开始给 `meta` 绑定写显式签名。今早 `library/meta/bindings.fl` 里，列表、对象、枚举反射和定义构造绑定都是 `comptime fn(...)`，不再是无注解的 `.symbol'builtin`。`472ccd57` 让已有固定签名的操作走函数值上的普通实参、阶段和调用检查，源顺序仍只求值一次。`890f853b` 把这些绑定物化成可放进回调和类型化列表的编译期函数值；整数除法和余数通过具名别名暴露。`b7ef6766` 把定义操作也暴露成编译期函数值。

`compiler_operation_binding` 仍先认出那 40 个操作名。`signatures::callable` 对其中的构造、反射、对象和列表操作返回 `ComptimeFunction` 契约；四个文本查询返回运行时 `Function` 契约。`direct_compiler_operation` 只在签名为 `None` 时保留直接降级。`integer_representation` 与 `comptime_integer_convert` 不在 `callable` 的具名分支里；原始绑定没有阶段注解时，解析直接返回无签名。`builtin/bindings.fl` 里 `str_byte_length` 与 `str_byte` 仍无类型注解，`symbol_byte_length`、`symbol_byte` 和整数表示观察已经有运行时函数类型。`build/bindings.fl` 的 `object_get` 仍无类型注解。

`890f853b` 还写明：不可变聚合接纳尚未支持捕获闭包或源函数实例句柄；准备好的函数体仍属于会话。

对象查询和带类型的对象编辑随后也走普通函数值（`f040b37b`、`c1f5ea0c`）。`9ae94f23`、`f64ff9fa`、`2dad4e9e`、`fdb9ae0f` 把整数观察、整数转换、运行时 `Symbol` 观察和阶段化文本操作暴露成普通函数值。

### 3.3 `IIR` 元数据与声明索引

昨报第 7.4 节里未提交的构建元数据 diff，已经由 `bf630388` 提交：

- 编译期函数保留按来源绑定的不可变元数据快照，调用时再按别名选择。
- 检查已完成引用、选择器域和别名唯一性。
- 运行时函数体里的元数据查询继续拒绝。
- 只有被选中的载荷按结果域准入。缺失提供者、选择器效应和之后的恢复都保留。
- 公开构建元数据在具体树会话和字节码会话里检查，不依赖源声明世界。

`6784de3a` 在产物校验之间共享声明索引。`29c0e292`、`e92233d5` 为 `IIR` 模板、可执行身份、方法契约和分派做索引。`72e7f3ff` 在 `IIR` 会话里发布具体定义。这些是会话和产物内的索引，不是 `middle::Db` 的新查询。

### 3.4 方法值、域观察与调用

`nir::Term` 增加 `MethodValue`，注释写明它保留接口方法身份，不替换成被选中的函数体。`372df7be` 允许返回的方法和方法列表作为普通 NF 值输入，不展开头。外来来源、错误的参数划分和失败的契约被拒绝。形成与分派仍由接收世界检查。`b79de02e` 冻结阶段化方法时带上接口身份；`01893161` 把方法身份放回调用者作用域。

一批域修复把观察留到借用和执行之前：依赖域（`52ddb9ff`）、关联结果域（`164c3df7`）、可选构造域（`40663dbd`）、错误转换域（`04adac74`）、newtype 转换端点（`2bb6c68f`）、聚合构造域（`b704dea6`）、惰性声明上的字段域（`ae70fa14`）。`c8ef40eb` 用紧凑帧槽索引已观察的 `Type` 状态。`e0aa4fb1` 与 `da41d378` 在普通 `Type` 输入绑定之后再选择方法和关联值。`4f56957d`、`926dfdc7` 在键协议里解析阶段化的关联值和 trait 调用。`2180891c` 保留声明域上的预算耗尽，而不是改成别的失败类。

`4cf76513` 把 trait 方法身份留在不可变聚合里。`319f2934` 把已实例化的可调用身份接纳为不可变数据。`137eefa8` 让已检查调用的结构结果可观察。`c604f630` 在延迟的已知区域里保留可调用值。

---

## 4. 模板、协议与纯度

### 4.1 共享函数模板体

`44af18f0` 在 HIR 里连接共享函数模板体的接口。`bf49d863` 按词法绑定共享模板拼接端口。`519fc29c` 检查显式模板变参域。`544e1d13` 把实例体作为带显式上下文端口的已检查表达式代码，从运行时签名上拿掉定义期的体输入；每个实例克隆自己的 setup 绑定；未使用的共享声明按抽象代码证据检查，不发出可调用的模板体。`29512bf7` 在阶段化函数实例里组合共享体。`9fef3735` 在声明的效应行里检查模板体。`efe3715f` 隔离阶段化片段的参数存储。`1a714a8d` 验证未使用的普通纯模板 setup。

`function_templates.rs` 里仍然拒绝的路径：

- 共享声明的体输入不是恰好一个引号 lambda（“zero or multiple body inputs is not yet implemented”）。
- 延迟的模板参数注解与继承注解尚未都成为已知类型（“deferred function template parameter compatibility is not implemented”）。
- 显式模板子句替换（“function template clause substitution is not implemented”）。
- 显式模板参数的协议兼容尚有未覆盖形态。

`544e1d13` 与 `29512bf7` 的 Limitations 和这些拒绝一致：延迟接口描述和显式子句替换仍待接入。

### 4.2 相等与哈希

编译期协议，方法名仍是 `eq` / `hash`：

- `edc1a1b8`：任意精度 `Integer` 的 `ComptimeEq` 与 `ComptimeHash`。哈希用规范的符号和量级字节，不做固定宽度截断。
- `25936e7f`、`55ab98d3`：`List<T>` 在元素实现对应协议时比较和哈希。相等先比长度，再在第一个不等元素处停止；两次输入都保持快照。
- `eba95028`、`910fb5aa`：`?T`。
- `438f158b`：`!E T`。比较和哈希都只区分值分支与错误分支；注释写明哈希选桶，相等仍区分标签和载荷。

`25936e7f` 当时写的“列表尚未实现 `ComptimeHash`”已被 `55ab98d3` 接上。多标签错误行的按标签分派不在 `438f158b` 和随后的运行时实现里。

运行时：

- `0dc90399`：`builtin/types/equality.fl` 为 `?T` 和 `!E T` 实现 `Eq`。比较消耗包装，走普通仿射匹配；载荷协议由 `T` 和 `E` 提供。
- `57b60b70`：`builtin/types/hashing.fl` 为这两类实现 `Hash`，摘要编码与编译期协议一致。每个出现的载荷调用一次，保留普通仿射清理。

两笔的 Limitations：异构错误行的按标签相等和运行时 `Hash` 仍分开；运行时混合不承诺 P4 纯度。`e5d204b8` 留下的运行时 `str` 内存来源限制，本区间没有新的提交声明已经解除。

### 4.3 无符号位重建与 P4

`2975e0c4` 在程序验证里保留无符号重建的源 `BitVec` 宽度：N 位输入扩宽后仍在 `0..=2^N-1`，零位输入的结果是 0。操作数按原顺序求值。有符号、名义和收窄转换不使用这条零扩展规则。同一提交用已证明的范围检查建立运行时摘要混合的 P4 纯度，并保留已检查假设和显式截断。

`docs/program-synthesis/bitvec-algebra.md` 写入同一事实，并写明它不授予有符号重解释或一般名义类型额外的值域。`Primitive::BitVec` 仍是 `usize`，这不是开放符号位宽 `BitVec<n>` 的类型表示变更。

`b4d3e7db` 让 P4 分析在私有实例上复用程序验证的证明。已静态证明的检查不因为源码仍写着 `assumes` 就破坏 P4。分析保留条件求值，不改写源 NIR；每个到达检查的上下文都要支持同一结论。未知条件、失败条件、外部写入和未知调用不能借此通过。证明和复制计入同一行为预算；证明不足时保留原检查，也不向 PTC 提交程序状态命题。`docs/resource-management/runtime-purity.md` 记录了这段，并给出 `pure fn retain` 的分支 `assumes` 示例。提交说明写明：检查消除仍受现有验证器限制；P3 的默认验证和一般模板特化没有改变。

---

## 5. 本区间没有移动的结构

1. **字节码门控未改**，树解释器继续变厚。清理调度和效应环境仍使字节码不可用。
2. **`TypeRef::bind(core, vec![])` 仍是 `IIR` 签名和模板逻辑类型的生产绑定。** 无 `EnvironmentPlan`，无运行时依赖类型 `lift`。
3. **`middle` 的编译查询仍是 `hir_package`。** `query` 与 `middle` 无提交。
4. **`Role::{Opaque, Tuple, TypeList}` 与 `BuiltinCallable::{List, Tuple}` 仍在。** `NormalFormArgument` 仍在。本区间的 Normal Form diff 是给实参检查增加方法值查询，没有去掉这些角色。
5. **`std/lib.fl` 仍是 10 行。** `math` 的两份 386 行文件不在本区间 diff 里。
6. **宏系统与 ABI 降码无新的编译器提交。** 昨报所记、仍未提交的 `docs/comptime/attribute.md` 与 `docs/functions/calls-and-returns.md` 继续留在工作区。

---

## 6. 条款对照里相对昨报有位移的项

| 条款 | 今早状态 | 证据 |
|---|---|---|
| **S03** | `std` 与双份 `math` 未动；限定值的运行时比较和哈希增加 | `equality.fl`、`hashing.fl` 只覆盖 `?T` 与单标签 `!E T`。多标签错误行仍分开。 |
| **S04** | `meta` 绑定具备显式签名；无类型直接降级还留着两条整数操作和若干无注解原始绑定 | `bindings.fl` 的 `comptime fn` 注解。`operation()` 仍列出 40 个名字。`callable` 对 `integer_representation` 与 `comptime_integer_convert` 落入 `Ok(None)`。 |
| **S05** | 头仍不展开；方法值可以作为不展开的 NF 输入 | `MethodValue` 与 `372df7be`。模型解释仍不是证明公理。 |
| **S06** | 列表长度和拼接走普通依赖调用；角色表还在 | `a73a2c06`。`tuple_heads` 继续排除在应用模型头之外。 |
| **S08** | 编译期指针纪律没有新的放松；双执行载体仍在 | 本区间有拒绝延迟闭包选择器里指针访问的测试（`f8c1ff91`）和错误存储里的指针阶段限制测试（`336f630f`）。字节码门控未改。 |
| **S09** | 查询面未变；词法 `Type` 输入进入既有证明事务 | `de21ce8a` 写明求解结果仍经现有证明检查的推断事务发布。 |
| **S10** | 与昨报相同 | 空参数 `TypeRef`、无 `EnvironmentPlan`、`BitVec(usize)`。 |
| **S11** | 原子表未扩；模型能解释的闭合项变多 | 第 2 章。效应行扫描理论仍在 `effects.rs`；闭合行重建在 `model_effects.rs`，两者职责不同。 |
| **S12** | 编译期 `IIR` 实例可以保留不可变元数据；运行时体仍拒绝元数据查询 | `bf630388`。没有新的 `lift` 类型进入 `IIR`。 |
| **S13** | 单体输入的共享模板体已检查；其余模板、泛型构造和宏未闭合 | `544e1d13` 与 `function_templates.rs` 的拒绝字符串。 |

S01、S02、S07 的昨报结论没有被本区间改写：阶段化同名 `eq`/`hash` 仍在，公开路径仍用点号，`Tuple` 的源码绑定未改。

---

## 7. 提交台账、未提交工作区与结论

### 7.1 主题分组

**`IIR` 与会话（21:29–23:37）**

`bf630388` 保留编译期元数据；`9e6563f0` 执行前检查列表操作域；`6784de3a` 共享声明索引；`72e7f3ff` 在 `IIR` 会话发布具体定义；`29c0e292`、`e92233d5` 索引模板、可执行体、方法契约和分派。

**编译器操作与函数值（22:00–04:58，穿插）**

`2c4cb42e`、`890f853b`、`472ccd57`、`b7ef6766` 建立显式签名和普通调用。`c1f5ea0c`、`f040b37b`、`a73a2c06` 把对象编辑、对象查询和列表操作做成普通依赖调用。`9ae94f23` 至 `2dad4e9e` 把整数、文本和 `Symbol` 观察做成普通函数值。

**方法身份与域（22:51–03:23）**

`319f2934` 至 `372df7be` 保留并冻结方法身份，接纳为 NF 输入。`52ddb9ff` 至 `ae70fa14` 把已观察域留到借用、构造和执行之前。`e0aa4fb1`、`da41d378`、`4f56957d`、`926dfdc7` 在 `Type` 输入绑定之后解析方法和关联值。

**PTC 模型（01:41–04:45，以及 05:00 的测试）**

`de21ce8a`、`ee0fce33`、`45397e05`、`1346d667`、`ac0846dd`、`e8dbe75d`、`e46c47c7`、`b57931ff`、`f0d232a1`、`0442f8d5`。原子表未变。

**列表树（04:09–04:20）**

`98359985`、`a73a2c06` 的调用面，以及 `da1936b0`、`196d8c5f` 的读取和遍历。

**模板（05:04–05:38）**

`44af18f0` 至 `1a714a8d`。范围是单个上下文体输入。

**协议、纯度与位宽（05:47–08:55）**

`edc1a1b8` 至 `57b60b70` 为编译期和运行时限定值协议。`b4d3e7db`、`2975e0c4` 为 P4 已证明检查和无符号重建界。

### 7.2 全部 79 次提交（时间正序）

| # | 哈希 | 时间 (CST) | 标题 |
|---:|---|---|---|
| 1 | `bf630388` | `11-01 21:29` | feat(iir): retain immutable metadata in comptime instances |
| 2 | `72e7f3ff` | `11-01 21:48` | feat(comptime): publish concrete definitions in IIR sessions |
| 3 | `9e6563f0` | `11-01 21:52` | fix(iir): validate list operation domains before execution |
| 4 | `6784de3a` | `11-01 22:00` | perf(iir): share declaration indexes across artifact validation |
| 5 | `2c4cb42e` | `11-01 22:12` | feat(meta): check explicit compiler operation signatures |
| 6 | `890f853b` | `11-01 22:32` | feat(comptime): materialize fixed compiler operations as function values |
| 7 | `472ccd57` | `11-01 22:42` | refactor(elaboration): use ordinary calls for fixed compiler operations |
| 8 | `b7ef6766` | `11-01 22:51` | feat(meta): expose definition operations as comptime function values |
| 9 | `319f2934` | `11-01 23:11` | fix(comptime): admit instantiated callable identities as immutable data |
| 10 | `4cf76513` | `11-01 23:25` | feat(comptime): retain trait method identities in immutable aggregates |
| 11 | `e92233d5` | `11-01 23:33` | perf(comptime): index retained IIR method contracts and dispatch |
| 12 | `29c0e292` | `11-01 23:37` | perf(comptime): index IIR template and executable identities |
| 13 | `01893161` | `11-01 23:42` | fix(comptime): restore method identities into caller scopes |
| 14 | `b79de02e` | `11-01 23:57` | feat(comptime): freeze staged methods with their interface identity |
| 15 | `372df7be` | `11-02 00:06` | feat(comptime): admit method values as normal-form inputs |
| 16 | `e0aa4fb1` | `11-02 00:23` | fix(comptime): resolve methods after ordinary Type inputs bind |
| 17 | `f5ad34f9` | `11-02 00:34` | fix(elaboration): preserve Type evidence in staged method defaults |
| 18 | `f8c1ff91` | `11-02 00:36` | test(comptime): reject pointer access in deferred closure selectors |
| 19 | `39095f82` | `11-02 00:41` | fix(nir): retain caller scope in associated value contracts |
| 20 | `da41d378` | `11-02 00:59` | fix(comptime): select associated values after Type inputs bind |
| 21 | `164c3df7` | `11-02 01:04` | fix(comptime): retain observed associated result domains |
| 22 | `52ddb9ff` | `11-02 01:13` | fix(comptime): observe dependent domains before borrowing inputs |
| 23 | `895185a9` | `11-02 01:24` | fix(elaboration): preserve caller scope in inherent method selection |
| 24 | `d9aaf19f` | `11-02 01:31` | fix(inference): retain nested frames in candidate transactions |
| 25 | `de21ce8a` | `11-02 01:41` | feat(ptc): model lexical Type inputs with checked witnesses |
| 26 | `336f630f` | `11-02 01:45` | test(comptime): enforce pointer phase limits in error storage |
| 27 | `ee0fce33` | `11-02 01:45` | fix(ptc): solve row equalities in lexical Type scopes |
| 28 | `45397e05` | `11-02 01:52` | fix(ptc): follow proved error row tail aliases |
| 29 | `37ccdc4a` | `11-02 01:58` | feat(ptc): construct checked error-result Type models |
| 30 | `1346d667` | `11-02 02:05` | feat(ptc): interpret closed effect-row Type models |
| 31 | `8f941d27` | `11-02 02:13` | fix(comptime): retain observed domains during list construction |
| 32 | `9c7d4f9f` | `11-02 02:24` | fix(comptime): retain observed domains across list operations |
| 33 | `40663dbd` | `11-02 02:27` | fix(comptime): preserve observed optional construction domains |
| 34 | `04adac74` | `11-02 02:38` | fix(comptime): resolve scoped error conversion domains |
| 35 | `5eea822e` | `11-02 02:45` | test(definitions): verify generic struct publication contracts |
| 36 | `ac0846dd` | `11-02 02:56` | fix(ptc): solve scoped closure environment Type inputs |
| 37 | `2bb6c68f` | `11-02 03:01` | fix(comptime): observe newtype conversion endpoints before execution |
| 38 | `b704dea6` | `11-02 03:06` | fix(comptime): retain observed aggregate construction domains |
| 39 | `ae70fa14` | `11-02 03:16` | fix(comptime): check field domains across lazy declarations |
| 40 | `c8ef40eb` | `11-02 03:23` | perf(comptime): index observed Type state through compact frame slots |
| 41 | `f040b37b` | `11-02 03:38` | feat(comptime): expose dependent Object queries as callable values |
| 42 | `c1f5ea0c` | `11-02 03:43` | feat(comptime): expose typed Object edits as ordinary function values |
| 43 | `c604f630` | `11-02 03:54` | fix(elaboration): retain callable values in deferred known regions |
| 44 | `137eefa8` | `11-02 04:00` | feat(elaboration): observe structural results across checked calls |
| 45 | `98359985` | `11-02 04:09` | perf(comptime): share list snapshots through balanced payload trees |
| 46 | `a73a2c06` | `11-02 04:14` | feat(comptime): expose List operations through ordinary dependent calls |
| 47 | `da1936b0` | `11-02 04:17` | perf(comptime): read persistent list elements without flattening |
| 48 | `196d8c5f` | `11-02 04:20` | perf(comptime): traverse persistent list payloads without copying |
| 49 | `e8dbe75d` | `11-02 04:24` | feat(ptc): interpret completed structural value arguments in models |
| 50 | `e46c47c7` | `11-02 04:28` | feat(ptc): interpret Type leaves in structural model arguments |
| 51 | `b57931ff` | `11-02 04:30` | fix(ptc): preserve value parameters in nominal Type models |
| 52 | `f0d232a1` | `11-02 04:43` | feat(ptc): interpret nominal payloads in Type models |
| 53 | `0442f8d5` | `11-02 04:45` | feat(ptc): interpret qualified values in Type models |
| 54 | `fdb9ae0f` | `11-02 04:49` | feat(meta): expose staged text operations as ordinary function values |
| 55 | `9ae94f23` | `11-02 04:53` | feat(builtin): bind integer observations as ordinary functions |
| 56 | `f64ff9fa` | `11-02 04:55` | feat(meta): expose checked integer conversions as function values |
| 57 | `2dad4e9e` | `11-02 04:58` | feat(builtin): use ordinary runtime Symbol observation functions |
| 58 | `c15e87c6` | `11-02 05:00` | test(ptc): verify explicit resolution of qualified input ambiguity |
| 59 | `519fc29c` | `11-02 05:04` | fix(elaboration): check explicit template variadic domains |
| 60 | `44af18f0` | `11-02 05:09` | feat(hir): link shared function template body interfaces |
| 61 | `bf49d863` | `11-02 05:16` | fix(lowering): bind shared template splice ports lexically |
| 62 | `544e1d13` | `11-02 05:23` | feat(cmtt): elaborate shared function template bodies |
| 63 | `9fef3735` | `11-02 05:26` | fix(cmtt): check template bodies in their declared effect row |
| 64 | `efe3715f` | `11-02 05:34` | fix(elaboration): isolate staged fragment parameter storage |
| 65 | `29512bf7` | `11-02 05:36` | feat(cmtt): compose shared bodies in staged function instances |
| 66 | `1a714a8d` | `11-02 05:38` | fix(cmtt): verify unused ordinary pure template setup |
| 67 | `edc1a1b8` | `11-02 05:47` | feat(meta): support exact Integer equality and hashing |
| 68 | `25936e7f` | `11-02 05:56` | feat(meta): implement list equality through element protocols |
| 69 | `2180891c` | `11-02 06:10` | fix(comptime): preserve declaration domain budget exhaustion |
| 70 | `55ab98d3` | `11-02 06:20` | feat(meta): compose list hashes through element protocols |
| 71 | `926dfdc7` | `11-02 06:23` | fix(comptime): resolve staged trait calls in key protocols |
| 72 | `4f56957d` | `11-02 06:25` | fix(comptime): resolve staged associated values in key protocols |
| 73 | `eba95028` | `11-02 06:28` | feat(meta): compare optional values through payload equality |
| 74 | `910fb5aa` | `11-02 06:30` | feat(meta): hash optional values through payload protocols |
| 75 | `438f158b` | `11-02 06:32` | feat(meta): compose error result equality and hashing |
| 76 | `0dc90399` | `11-02 06:36` | feat(builtin): compare qualified values with affine payloads |
| 77 | `57b60b70` | `11-02 08:39` | feat(builtin): hash qualified values through owned payloads |
| 78 | `b4d3e7db` | `11-02 08:46` | fix(purity): recognize proved program checks during P4 analysis |
| 79 | `2975e0c4` | `11-02 08:55` | fix(verification): retain bounds of unsigned bit reconstruction |

### 7.3 撰写时仍未提交的工作区

`git status` 在 `2975e0c4` 之外仍有昨报已经记录的未提交文件：`compiler/program_verification/src/moves/effects.rs`、`development/README.md`、`development/frontend-checkpoint.md`、`docs/comptime/attribute.md`、`docs/functions/calls-and-returns.md`、`library/README.md`。昨报里未提交的 `iir`、`materialization` 和 `nir/src/program.rs` 元数据改动已经进入 `bf630388` 一带，不再留在工作区。

`effects.rs` 的未提交 diff 仍是处理器安装代码的格式整理。两份属性文档仍描述 `attrs.abi` 可以求值，同时写明 ABI 降码未接通、带该属性的函数在已检查 NIR 之前被拒绝。这些文档还不是 `HEAD`。

未跟踪文件包括既有 `ai_dev_logs` 报告、`development/builtin-packages-domains.md`、`development/builtin-packages-proposal.md` 和两个迭代器复现。本报不把它们当作实现或规范。

### 7.4 结论

从昨报 `f0ad0fcf` 到今早 `2975e0c4`，已提交代码的位移是：

1. PTC 仍是 4 类原子。模型可以解释词法作用域里的 `Type` 输入、闭合效应行，以及名义值、可选值、错误值、元组值和记录值。列表载荷、浮点和用户 `Eq`/`Hash` 不在这个判定里。效应行解释不选择处理器。
2. 列表载荷成为可共享的平衡树，长度和拼接走带显式 `Type` 输入的普通依赖调用。拷贝计量、平坦物化和非均匀检查点仍在。`Role` 与 `NormalFormArgument` 还在。
3. `meta` 的编译器操作绑定有了显式签名，固定签名走普通函数值。40 个操作名的识别表还在；两条整数操作在无阶段注解的原始绑定上仍直接降级。
4. 编译期 `IIR` 实例保留不可变构建元数据，运行时体继续拒绝元数据查询。`TypeRef` 生产绑定仍是空参数表。没有 `EnvironmentPlan`，没有 `lift`，查询面仍是 `hir_package`。
5. 恰好一个上下文体输入的共享函数模板可以检查并装入实例。零个或多个体输入、延迟签名和显式子句替换仍拒绝。
6. 编译期 `Integer`、`List<T>`、`?T` 和单标签 `!E T` 有 `ComptimeEq` / `ComptimeHash`。运行时 `Eq` / `Hash` 覆盖可选和单标签错误结果，多标签行未覆盖。P4 可以复用已证明的程序检查；无符号位重建保留源宽度界。`BitVec` 的原语宽度仍是 `usize`。`std` 仍是 10 行。字节码门控未改，树解释器 `src/` 为 56,853 行。
