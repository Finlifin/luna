# Flurry（`luna`）编译器与内置库实现—设计符合度晚间检查报告（2026-11-02 晚报）

- **检查时间**：`2026-11-02 22:28 CST`（晚间检查）
- **检查仓库与基线**：`/home/fin/luna`，分支 `dev`，当前已提交 `HEAD` `cd892033`（`2026-11-02 22:02:04 +0800`，`fix(query): bind compiler inputs to their session owners`）。对比今早早报基线 `2975e0c4`（`2026-11-02 08:55:18`，`fix(verification): retain bounds of unsigned bit reconstruction`）。
- **历史改写**：`2975e0c4` 已经不是 `HEAD` 的祖先。同一棵树被改写为 `b08bfe1d`：两边的 tree id 都是 `2cccebd72eb85f0be5fa20d7847c9e95ec96c355`，`git diff 2975e0c4 b08bfe1d` 为空。`2975e0c4..HEAD` 在提交图上有 201 个提交，其中早于 `b08bfe1d` 的部分是改写后的旧历史和两次 `2026-10-31` 合并，不改变早报当时的树。本报的代码增量只计 `b08bfe1d..HEAD` 的 **31** 次提交。这 31 次提交的 diff 与 `2975e0c4..HEAD` 的树 diff 相同。
- **权威依据**：作者已确认结论、现行 `docs/`，以及 `AGENTS.md` 第 5 节。本区间已提交的文档修订是 `docs/functions/templates.md`。`development/runtime-type-reference-integration.md` 与 `development/text-region-integration.md` 是实现边界记录，不是语言修订。
- **评估边界**：第 1–6 节只记录已提交代码。工作区未提交 diff 记在第 7.3 节。

---

## 1. 区间体量与相对早报的位移

### 1.1 体量

`b08bfe1d..cd892033` 共 **31** 次提交、**102** 个文件、`+6,208 / -833` 行。时间从 `12:37` 的 `7bc65679` 到 `22:02`。按小时：12 时 3 笔、13 时 9 笔、14 时 7 笔、15 时 1 笔、18 时 1 笔、19 时 5 笔、20 时 3 笔、21 时 1 笔、22 时 1 笔。16 时与 17 时没有提交。

范围标记：`ptc` 9、`elaboration` 6、`comptime` 6、`meta` 3、`iir` 3，以及 `query`、`memory`、`library`、`purity` 各 1。

已提交目录净增：

| 路径 | 文件数 | 净增行 |
|---|---:|---:|
| `compiler/ptc` | 11 | +1,315 |
| `compiler/luna` | 17 | +972 |
| `development/` | 16 | +833 |
| `compiler/comptime_interpretor` | 7 | +764 |
| `compiler/iir` | 3 | +360 |
| `compiler/elaboration` | 14 | +350 |
| `compiler/type_resolution` | 2 | +328 |
| `library/meta` | 5 | +250 |
| `compiler/program_verification` | 1 | +107 |
| `compiler/hir` | 6 | +92 |
| `docs/` | 1 | +87 |
| `library/builtin` | 2 | +38 |
| `compiler/middle` | 6 | +26 |
| `compiler/nir` | 2 | +25 |
| `library/build` | 2 | +3 |
| `compiler/query` | 3 | −14 |
| `Cargo.lock` | 1 | −155 |

`development/` 的 833 行是记录和 sysroot 示例。今早已提交树上 30 个 crate 为 `src/` **383,946** 行、`tests/` **379,329** 行，合计 **763,275** 行。六个内置包 **52** 个 `.fl` 文件、**4,918** 行。早报的绝对行数来自当时工作区；本区间增量以上表为准。

与早报判断直接相关的当前行数：`ptc` `src/` 12,297、`tests/` 5,805；`comptime_interpretor` 57,617 / 12,070；`elaboration` 103,167 / 11,430；`iir` 11,409 / 3,724；`type_resolution` 14,497 / 15,837；`middle` 1,158 / 139；`query` `src/` 822。内置包：`meta` 23 文件 2,821 行，`builtin` 18 文件 1,984 行，`build` 5 文件 75 行，`attrs` 4 文件 26 行，`std` 1 文件 10 行，`verification` 1 文件 2 行。

### 1.2 相对早报十二条的变化

| 维度 | 早报 `2975e0c4` / `b08bfe1d` | 今晚 `cd892033` |
|---|---|---|
| **D01** 单一字节码 VM | 门控未改；树解释器 56,853 行 | **门控未改，树解释器 `src/` 增至 57,617 行。** 本区间没有提交改 `bytecode_invocation_available`。 |
| **D02** 跨调用缓存 | 会话内索引与弱常量池；无跨查询 VM 世界 | **仍然没有跨查询 VM 世界。** 纯度分析在一次分析内复用不可变资源协议声明。 |
| **D03** 交织与容器代价 | 平衡树共享叶；拷贝计量仍按展开载荷；无挂起 | **已证明不可变的列表快照在拷贝时复用持久载荷；拥有消费不再先展平成第二份数组。** 未预热或带存储身份的载荷仍递归拷贝。显式连续访问仍会物化。无 Elaboration 挂起。 |
| **D04** `Tuple` / `List` 零特判 | 长度和拼接已是普通依赖调用；`Role` 仍在 | **`Role`、`BuiltinCallable` 与 `NormalFormArgument` 未删除。** `IIR` 对保留的 Normal Form 增加了实参数量和闭合值域检查，不因此把 `Tuple` 头放进 PTC 应用模型。 |
| **D05** NF 头与值域 | 结构值和限定值可进模型；方法值可作 NF 输入 | **冻结的具名函数值和 trait 方法值可以出现在不透明 `Type` 头的有限应用模型里。** 模型不展开函数体，不推断分派，也不授予不透明单射。形成和调用权限留在接收 IR。闭包快照、浮点、未解析存储和 trait 模型没有因此被准入。列表载荷仍不在 `argument_with_types` 的值分支里。 |
| **D06** `TypeCore` / `EnvironmentPlan` | 生产绑定是空参数表 | **空参数表未改，`EnvironmentPlan` 仍无定义。** `11c8a255` 把这条边界写成开发记录：现有两处 `TypeRef` 是无环境的可调用证据，不是普通注解或运行时环境传递。`aa27aeb7` 与 `e49fb95a` 检查的是已闭合的保留 NF，开放和运行时依赖应用仍要生产者侧的域证据。 |
| **D07** `lift` | 无 | **无对应实现。** |
| **D08** `BitVec<n>` | `Primitive::BitVec(usize)`；无符号重建保留源宽度 | **原语表示未改。** 本区间没有提交改位宽签名。 |
| **D09** PTC | 4 类原子；词法模型、闭合效应行、结构值 | **原子仍是 4 种。** 搜索可以回退到别的已分类 `Type` 候选，按需生成有界的元组、指针和函数类型候选，并把搜索深度按决策层计。歧义模型里单独被证明唯一的投影可以导出。见第 2 章。 |
| **D10** 增量 Query | 仅 `hir_package` | **生产查询仍是 `hir_package`。** `cd892033` 把 HIR 输入的生命周期绑到会话所有者，去掉裸会话指针和未检查的 `Send`/`Sync`，并删除未使用的 Salsa 壳。提交说明写明持久增量结果和并行编译调度仍未实现。 |
| **D11** CMTT 与模板 | 单体输入的共享体可检查；延迟签名和显式子句替换拒绝 | **只有签名的模板可以保留显式 `defer` 域；实例按普通子句绑定、默认值和契约形成。** 共享体仍拒绝延迟接口。零个或多个体输入、一般延迟注解兼容，以及当时还不可用的词法计算，仍不支持。宏与 ABI 降码无新提交。 |
| **D12** 内置包与编译期指针 | 显式签名已覆盖多数 `meta` 操作；`std` 10 行 | **`build.object_get` 写成显式依赖签名。** 运行时 `str` 绑定仍直接降级，`a2389569` 与 `e2d6f80a` 都把原因记成内存来源证据不足。`ComptimeOrd` 覆盖整数、布尔、字符、`str`、`Symbol` 和 `List<T>`，不含浮点。`std` 仍是 10 行。生成器数据域拒绝指针存储。 |

---

## 2. PTC：候选分类、投影与冻结可调用输入

`Atom` 仍是 `TypeEqual`、`IntLe`、`Kind`、`Trait`。本区间没有新的原子变体。

`0c458530` 在初始候选无法完成模型回放时，对已分类的 `Type` 赋值回溯。候选来自数值原语和问题里已经出现的闭合类型；出现本身不是证明。枚举是有限的，耗尽保持 `Unknown`，既不是矛盾也不是唯一性。`83fc5632` 在源约束没有给出具体例子时，生成闭合的元组、指针和函数类型候选，使多个不同的 `Type` 输入可以被结构分类同时满足。已有候选优先于新生成的形状。`dc48267d` 与 `70025a4b` 按需展开这些组合，并且只枚举新展开的部分。`632b8bea` 为自由 `Type` 类构造浅见证。这些生成都受查询规模和燃料限制。

`cb672663` 把搜索深度改成按决策层计。布尔传播、学习子句和理论传播留在当前决策深度，不再把保留下来的传播赋值算进深度。First-UIP 回跳之后从存活的决策层恢复深度。输入和证明嵌套仍有各自的深度限制。

`7a2a16e6` 把要搜索的 `Type` 输入和必须唯一的输出拆开。只有在精确问题作用域里有蕴含证据的赋值才导出。匹配可以在联合歧义之后恢复单独已经确定的输入，其余变量保持未决，原义务保留。`3d1c2ce2` 允许为了确定被选中的输出，在内部解析那些不导出的、已有证明的符号依赖。自由依赖仍是歧义。搜索有界，也可能把证明预算花在无关输入上；这不是完整理论模型，也不做依赖切片。`type_resolution` 的义务封装调用 `search_type_input_projection`。`type_inputs.rs` 写明：唯一投影并不意味着整个模型唯一。

`63792f09` 把冻结的具名函数身份和 trait 方法身份，连同有序实例输入，放进有限应用模型和符号 `Type` 解。已证明的输入相等可以沿同一个可调用身份提升。不展开函数体，不推断分派，不给不透明头单射。`model_applications.rs` 的 `FunctionValue` 与 `MethodValue` 分支只递归检查已经冻结的实参；注释写明形成、调用和方法分派留在接收世界。同一提交的 Limitations 明确排除闭包快照、浮点输入、未解析存储和 trait 模型。`model_search.rs` 在分配类型见证之前，若原子里有 `Trait` 就返回 `None`：裸理论模型不能解释实现世界里的谓词。

---

## 3. 列表消费、`IIR` 闭合域与查询会话

### 3.1 列表

`4172aece` 在编译期值拷贝时，若闭合表示摘要排除了可变存储身份，就复用持久载荷。根导出限制、当前作用域检查和深度限制保留。可变访问拆开载荷并作废摘要。未预热或带身份的载荷仍递归拷贝；非均匀载荷的检查点仍逐元素验证。

`fb840f44` 用有界树前沿消费拥有的列表，不再先把每个元素拷进中间数组。唯一叶可以移动，共享元素只在被消费时克隆。双端顺序、精确长度和快照隔离保留。显式连续访问仍会物化；释放已有平坦缓存可以是线性工作。提交说明没有把整个调用说成亚线性。准入预算和消费者预算未改。

### 3.2 `IIR` 上的保留 Normal Form

`aa27aeb7` 在类型引用一个保留的 Normal Form 头时，拒绝缺失或多余的实参。头存在本身不再等于准入。无条件的 `Type` 参数排序契约逐个参数检查并计费，同时保留普通的 `Type` 值输入。

`e49fb95a` 对保留的闭合 NF 应用复用依赖实参验证，拒绝错误的标量域、越界值和可调用签名。载荷布局和可调用契约来自保留的元数据，头身份保留，验证工作计入共享预算。

两笔都把开放应用和运行时依赖应用留在外面：它们需要生产者侧的域证据。头需求与运行时环境传递仍分开。`development/runtime-type-reference-integration.md` 对照 `docs/compilation/runtime-dependent-types.md`，写明 `CallableIdentity::intern` 与 `TemplateStorage` 的空替换是无环境证据，改成任意运行时实参会改变这两处现有契约，而不是实现一般依赖类型传输。`iir::FunctionInstance` 的函数体仍是 `nir::program::Function`。本区间没有定义 `EnvironmentPlan`。

### 3.3 查询

`cd892033` 改的是输入所有权，不是查询种类。`middle/src/queries.rs` 的 `Providers` 仍只有 `hir_package`。`LunaDatabase` 的文档仍把 `hir_package` 写成唯一活例子。变更包括：HIR 输入保留源映射生命周期和共享诊断所有权；两个源编译驱动去掉裸会话指针；拥有的 HIR 经 arena 作用域回调构造，外部借用不能逃逸；输入替换后已发布结果仍然有效；去掉未检查的 `Send`/`Sync` 承诺和未使用的 Salsa 数据库壳。现有查询引擎的记忆化和失效保留。

提交说明的限制是：生产仍使用包级 HIR 查询；持久增量结果和并行编译调度未实现；其他 arena 与 interner 的生命周期擦除需要另审。

---

## 4. 模板、顺序协议与两份缺口记录

### 4.1 函数模板

`5ed06886` 检查只有签名的模板上的延迟输入域和结果域，不制造可执行模板体，也不跳过默认值和契约。实例保留普通特化和体检查。显式 `defer` 注解可以引用实例望远镜里同一个更早的编译期 `Type` 输入；不同输入之间的歧义保留，非 `Type` 交付被拒绝。模板自身没有可执行入口，不能直接调用。`docs/functions/templates.md` 写入了这段签名抽象。

共享模板体仍拒绝延迟接口。不同延迟计算之间的兼容，以及带待定域的纯开放定义，仍要定义侧的额外证据。`function_templates.rs` 里仍有 “deferred function template parameter compatibility is not implemented”。

`40b7740b` 让模板实例经过普通子句绑定、默认值和契约检查，保留不透明 `Type` 身份和值域。定义期应用留在 HIR 里，有稳定的 S-expression。嵌套实例携带外层阶段输入和契约，不接纳运行时值，也不假设尚未形成的接口。公开可选/错误协议和 `StructBuilder` 产生的类型通过真实 sysroot 模板实例检查。

仍不支持的是：零个或多个共享体输入、一般延迟注解兼容，以及不可用的词法计算。源码里还保留 “function template expansion with zero or multiple body inputs is not yet implemented” 和 “this expression in a function template signature requires substitution not yet implemented”。早报里那句 “function template clause substitution is not implemented” 已经不在当前文件中；显式子句输入改走上面的普通绑定，并不是任意签名表达式都能替换。

`5faeff08` 让测试模板列表收集普通值。`f611a72a` 拒绝生成器数据域里的指针存储。

### 4.2 `ComptimeOrd` 与 `build` 查找

`c27005a1` 从 `meta` 及其默认 prelude 导出 `ComptimeOrd`。它继承 `ComptimeEq`，与运行时协议共享 `builtin.Order`。编译期方法发现优先选择这个 trait。`cmp` 的默认方法提供 `lt`、`le`、`gt`、`ge`。实现覆盖精确整数、布尔、字符、`Integer` 和 UTF-8 `str`。浮点没有隐式全序，注释写明普通 NaN 比较不是全序。

`c27005a1` 当时把 `Symbol` 和复合容器留在外面。随后 `3eaccd9c` 用与 `str` 共享的阶段化字节比较为 `Symbol` 提供字典序，包括空名和真前缀，不做规范化。`afeb60a0` 为 `List<T>` 提供按元素协议的词典序：先按索引比较公共前缀，只有前缀相等才比较长度。可选、错误结果、元组和记录没有对应的 `ComptimeOrd` 实现。

`a2389569` 给 `build` 的 `object_get` 显式签名 `comptime fn(comptime T: Type, Object, Symbol) -> ?T`。公开目标特性查询作为保存的编译期回调，覆盖启用、禁用和缺失。同一提交写明运行时 `str` 操作绑定仍直接降级，直到支撑存储的来源能够穿过普通函数调用。

### 4.3 其他已提交行为

- `7bc65679`：一次纯度分析内复用已完成的资源上下文和实现索引，每个函数的能力假设仍然分开。失败的准备不缓存。
- `3972dac7`、`f18189a6`：共享输入克隆和共享文本克隆按拥有的工作或引用工作计费，而不是按展开后的副本计费。
- `4e7e3c8e`：键协议世界构造失败也计费。
- `ae694a00`：没有安装宿主类型求解器时，具体 `IIR` 的形成谓词可以从保留的分派里取正证据，从而做受约束的名义转换。缺少证据和否定保持 `Unknown`，不把缺席当成反证。源目录不授予权威。
- `d2f1c492`：保留运行时可调用常量转换。
- `e089ac67`：普通运行时调用进入 `assumes` 决策之前，要求有界稳定性和有限完成证据，包括实参行为。每个决策按普通短路求值一次。成功分支的事实保留，但调用不进入被保留的 IR 检查。编译期调用观察仍标成未支持。一般规格调用和被调用者结果事实需要进一步的契约细化。

`e2d6f80a` 只记录运行时文本区域的集成缺口：真实 sysroot 上的 `str` 准入失败仍在；依赖摘要不等于调用者存活和清理证据。它没有实现文本区域准入，也没有迁移遗留的 `str` 编译器操作绑定。

---

## 5. 本区间没有移动的结构

1. **字节码门控未改。** 清理调度和效应环境仍使字节码不可用。树解释器 `src/` 为 57,617 行。
2. **生产 `TypeRef` 绑定仍是空参数表。** 无 `EnvironmentPlan`，无 `lift`。今晚的开发记录把这写成未实现边界，而不是新的传输路径。
3. **`middle` 的生产查询仍是 `hir_package`。** 会话所有权收紧没有增加查询。
4. **`Role` 与 `NormalFormArgument` 仍在。** PTC 应用模型仍排除 `tuple_heads`。
5. **`Atom` 仍是 4 种。** 效应行解释仍不选择处理器。trait 原子仍使裸理论见证构造直接放弃。
6. **`std/lib.fl` 仍是 10 行。** 两份 `math` 文件不在本区间 diff 里。`Primitive::BitVec` 仍是 `usize`。
7. **宏与 ABI 降码无新的编译器提交。** 属性文档的未提交修订仍在工作区。

---

## 6. 条款对照里相对早报有位移的项

| 条款 | 今晚状态 | 证据 |
|---|---|---|
| **S03** | `std` 与双份 `math` 未动；`str` 来源缺口被再次记录 | `e2d6f80a`、`a2389569`。运行时 `str` 绑定仍直接降级。 |
| **S04** | `build.object_get` 补上显式依赖签名 | `library/build/bindings.fl`。运行时 `str` 的无类型直接降级仍在。 |
| **S05** | 冻结函数值和方法值可以进入不透明头的有限模型，头不展开 | `63792f09` 与 `model_applications.rs` 的注释。 |
| **S06** | 列表存储继续走通用持久树；`Tuple` 角色未取消 | 第 3.1 节。`tuple_heads` 仍被排除在应用模型头之外。 |
| **S08** | 生成器数据域拒绝指针存储；双执行载体仍在 | `f611a72a`。字节码门控未改。 |
| **S09** | 查询仍是包级 HIR；输入不再使用裸会话指针 | `cd892033`。持久增量和并行调度未实现。投影求解不解除原匹配义务。 |
| **S10** | 与早报相同，并有一份对照文档 | `11c8a255` 明确不实现 `EnvironmentPlan`。闭合 NF 域检查不覆盖运行时依赖应用。 |
| **S11** | 4 类原子上的有界候选、投影和冻结可调用输入 | 第 2 章。耗尽是 `Unknown`。trait 世界仍不能由裸模型解释。 |
| **S12** | 保留 NF 的实参形状和闭合值域进入 `IIR` 校验 | `aa27aeb7`、`e49fb95a`。函数体仍包前端 NIR。无新的 `lift` 类型。 |
| **S13** | 签名模板的显式 `defer` 和实例子句绑定落地；共享体与任意签名替换未闭合 | `5ed06886`、`40b7740b`，以及 `function_templates.rs` 里仍在的拒绝字符串。 |

S01、S02、S07 的早报结论没有被本区间改写。`ComptimeOrd` 使用与 `ComptimeEq` 相同的阶段化同名方法模式，方法名是 `cmp`。

---

## 7. 提交台账、未提交工作区与结论

### 7.1 主题分组

**模型搜索（13:19–14:13，以及 19:45–20:05）**

`0c458530`、`83fc5632`、`dc48267d`、`70025a4b`、`632b8bea`、`cb672663` 做有界分类候选和决策层深度。`7a2a16e6`、`3d1c2ce2`、`63792f09` 做投影和冻结可调用输入。

**列表与计费（12:44、13:10、13:30、20:16）**

`4172aece`、`3972dac7`、`f18189a6`、`fb840f44`。

**模板（13:02、13:48、21:25）**

`5ed06886`、`5faeff08`、`40b7740b`。

**`IIR` 与文档边界（14:45–15:10，19:27）**

`11c8a255`、`aa27aeb7`、`e49fb95a`、`e2d6f80a`。

**协议与查询（12:37–14:38，18:54–22:02）**

`7bc65679`、`a2389569`、`c27005a1`、`afeb60a0`、`3eaccd9c`、`ae694a00`、`d2f1c492`、`e089ac67`、`cd892033`。

### 7.2 全部 31 次提交（时间正序）

| # | 哈希 | 时间 (CST) | 标题 |
|---:|---|---|---|
| 1 | `7bc65679` | `12:37` | perf(purity): reuse immutable resource protocol declarations |
| 2 | `4172aece` | `12:44` | perf(comptime): share proven immutable list snapshots on copy |
| 3 | `a2389569` | `12:52` | refactor(library): declare the build lookup callable contract |
| 4 | `5ed06886` | `13:02` | feat(elaboration): retain deferred function template signatures |
| 5 | `3972dac7` | `13:10` | perf(comptime): charge shared input clones by owned work |
| 6 | `4e7e3c8e` | `13:14` | fix(comptime): charge failed key protocol world construction |
| 7 | `0c458530` | `13:19` | feat(ptc): search alternative classified Type models |
| 8 | `83fc5632` | `13:24` | feat(ptc): construct distinct structural Type model candidates |
| 9 | `f18189a6` | `13:30` | perf(comptime): charge shared text clones by reference work |
| 10 | `dc48267d` | `13:34` | perf(ptc): expand structural model candidates on demand |
| 11 | `70025a4b` | `13:40` | perf(ptc): enumerate only newly expanded model combinations |
| 12 | `5faeff08` | `13:48` | fix(elaboration): collect ordinary values in test template lists |
| 13 | `f611a72a` | `14:02` | fix(elaboration): reject pointer storage in generator data domains |
| 14 | `632b8bea` | `14:09` | perf(ptc): construct shallow witnesses for free Type classes |
| 15 | `cb672663` | `14:13` | fix(ptc): meter search depth by decision levels |
| 16 | `c27005a1` | `14:33` | feat(meta): provide phase-specific total ordering |
| 17 | `afeb60a0` | `14:38` | feat(meta): compose list ordering through element protocols |
| 18 | `11c8a255` | `14:45` | docs(iir): identify the runtime type-reference integration boundary |
| 19 | `aa27aeb7` | `14:58` | fix(iir): validate retained normal-form input shapes |
| 20 | `e49fb95a` | `15:10` | fix(iir): check closed normal-form value domains |
| 21 | `ae694a00` | `18:54` | fix(comptime): consume retained trait formation evidence |
| 22 | `d2f1c492` | `19:19` | fix(elaboration): preserve runtime callable constant conversions |
| 23 | `e2d6f80a` | `19:27` | docs(memory): map the runtime text-region integration gap |
| 24 | `3eaccd9c` | `19:35` | feat(meta): order symbols through shared byte comparison |
| 25 | `7a2a16e6` | `19:45` | feat(ptc): solve determined projections of ambiguous Type models |
| 26 | `3d1c2ce2` | `19:52` | fix(ptc): resolve proved dependencies of projected Type outputs |
| 27 | `63792f09` | `20:05` | feat(ptc): model frozen callable inputs of opaque Type heads |
| 28 | `fb840f44` | `20:16` | perf(comptime): consume persistent list payloads without flattening |
| 29 | `e089ac67` | `20:46` | feat(elaboration): certify runtime calls in checked decisions |
| 30 | `40b7740b` | `21:25` | feat(elaboration): bind explicit function template clause inputs |
| 31 | `cd892033` | `22:02` | fix(query): bind compiler inputs to their session owners |

### 7.3 撰写时仍未提交的工作区

`git status` 在 `cd892033` 之外还有：

- `compiler/elaboration/src/program/trait_inputs.rs`：未提交。空别名环境直接走域验证，不再扫描声明表；非空替换只为域里实际提到、且替换表里存在的身份取排序。这不是已提交行为。
- `compiler/program_verification/src/moves/effects.rs`：仍是早报已经记录的格式整理。
- `docs/comptime/attribute.md`、`docs/functions/calls-and-returns.md`：仍是未提交的 `attrs.abi` 说明。ABI 降码未接通这句话还在工作区，不在 `HEAD`。
- `development/README.md`、`development/frontend-checkpoint.md`、`library/README.md`。
- 未跟踪的 `compiler/luna/tests/trait_domain_substitution.rs` 与 `development/trait-domain-substitution-performance.md`，以及既有报告、内置包笔记和迭代器复现。

### 7.4 结论

从早报那棵树到今晚 `cd892033`，已提交代码的位移是：

1. PTC 仍是 4 类原子。搜索可以在有界范围内尝试别的已分类 `Type` 和生成的元组、指针、函数类型候选，并按决策层计深度。歧义模型中单独确定的投影可以导出。冻结的函数值和方法值可以进入不透明头的有限模型，不展开函数体。trait 世界、浮点、闭包快照和列表载荷仍不在这个模型判定里。
2. 已证明不可变的列表快照在拷贝时共享持久载荷，拥有消费不再先展平。未预热载荷、连续访问和检查点验证仍在。`Role` 未取消。
3. 只有签名的函数模板可以保留显式 `defer` 域，实例按普通子句绑定形成。共享体上的延迟接口、零个或多个体输入，以及任意签名表达式替换，仍拒绝。
4. `IIR` 检查保留 NF 的实参数量和闭合值域。生产 `TypeRef` 仍是空参数表。没有 `EnvironmentPlan`，没有 `lift`。查询面仍是 `hir_package`，输入改由会话所有者持有，持久增量和并行调度未实现。
5. `ComptimeOrd` 覆盖整数、布尔、字符、`str`、`Symbol` 和 `List<T>`，不含浮点、可选、错误结果、元组或记录。`build.object_get` 有了显式签名。运行时 `str` 的内存来源缺口被再次记录，没有实现。`std` 仍是 10 行。字节码门控未改。
