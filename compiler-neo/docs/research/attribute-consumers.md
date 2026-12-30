# Neo 属性消费现状

调研基线为 `dev` 的 `10e077e7b`，并核对了工作区正在迁移的 host intrinsic 路径。本文只记录现状和待验证项，不修改语言契约。下文的“消费”指读取源码属性并据此改变语义、诊断、反射结果或产物。保存 HIR、看到属性就放弃优化、向 LLVM 添加推导出的属性，分别列为间接使用。

**最重要的分歧发生在属性求值之前。** 反射、PEG 和部分 pipeline 查询会执行表达式。签名和原生驱动各自拆解构造器源码。效应、派生、类型身份和 volatile 又各自识别一部分名字或值。因而两个返回相同对象的表达式，可能在反射中等价，在布局、验证或代码生成时产生不同结果。

## 1. 从源码到消费者

按[语法](../../../docs/grammar/index.md)、[属性语义](../../../docs/comptime/attribute.md)和[官方键登记表](../../../docs/comptime/official-attribute-keys.md)，前缀按普通词法作用域解析，在 comptime 得到 `meta.Object`。对象本身保存有序条目和重复键。附着时先按源码顺序应用配置，再从内向外应用前缀，普通同名键以最外层为准。官方键经 `attrs` 构造，裸对象和 `.id expr` 可承载用户元数据。键的目标、值域与特殊合并约束由消费者定义。

| 位置 | 保存形式及去向 |
|---|---|
| 解析 | [Cursor.attrs](../../syntax/src/parse_postfix.fl#L104) 按书写顺序收集 `aux_attribute`，表达式使用 `attribute_operand` 边界。[默认预算](../../syntax/src/parser.fl#L43) 每次 64 个前缀。[element](../../syntax/src/parse_members.fl#L75) 在非语句块位置还收集 `aux_configuration`。 |
| 声明和模块 | [add_owner](../../hir/src/lower_item.fl#L194) 从直接子节点抽取 `HirOwnerRecord.attrs/configs`，保留原有子节点和位置。内联模块有 owner。[文件根](../../hir/src/materialize.fl#L167) 是 `file_scope`，未见把它的配置并入声明查询或跨文件模块继承的步骤。 |
| 成员 | [lower.leave](../../hir/src/lower.fl#L378) 将[字段、union/enum 变体、参数和子句参数](../../hir/src/lower.fl#L439)的前缀移到 `member_attrs` 旁表，语义子节点的位置不变。[实例化](../../hir/src/instantiate.fl#L190)另行复制这些边。字段和变体有反射入口，参数未见对应的通用读取入口。 |
| 语句、实参、分支和类型 | [语句](../../syntax/src/parse_stmt.fl#L53)和[实参](../../syntax/src/parse_postfix.fl#L152)可产生 `expr_attributed`。[普通表达式检查](../../elab/src/exprs.fl#L1663)只取最后一个子节点。[分支](../../syntax/src/parse_stmt.fl#L284)保留前缀子节点，未进入上述成员旁表，需核对[按位置取条件的代码](../../hir/src/materialize.fl#L287)。[类型检查](../../elab/src/infra_types.fl#L1230)另有专门路径，要求运行时函数类型和 ABI。 |

### 通用求值路径

1. [attribute_view](../../elab/src/expr_inline.fl#L870) 限定 `target'attribute` 在 comptime 使用。直接声明走 `DECL_ATTRIBUTES`，无自身属性和配置的类型别名转查类型。类型值或实例类型走 `TYPE_ATTRIBUTES`。[VM](../../comptime/src/reflection.fl#L291) 经 [host](../../elab/src/host.fl#L592) 或[类型反射](../../elab/src/infra_reflect.fl#L1576)回到 `infra_attrs.observe`。
2. [merge_attributes](../../elab/src/infra_attrs.fl#L131) 找到声明或 NF 头，保留实例替换，观察 `src_header_hash`，用声明、实例、成员三者检查循环和深度。查询成员只取其自身前缀。[fold_attributes](../../elab/src/infra_attrs.fl#L217) 在目标环境里用普通表达式检查和折叠求值，配置正序、前缀逆序。
3. [MergedObject](../../elab/src/infra_attrs.fl#L43) 按 `SymId` 定位。重复键原位替换值和类型，首次位置不变。结果可冻结为 `val_record`。可跟踪一个键的最终来源，PEG 用它定位诊断。合并结果本身不能恢复被覆盖的条目、每次出现的位置或构造器来源。
4. [成员反射](../../elab/src/infra_reflect.fl#L166) 按字段或展平的变体序号返回对象列表，无前缀者也占一个空对象。生成类型没有源前缀，构建器字段走空对象路径。[阶段判断](../../elab/src/expr_stage.fl#L379)用 `independent_prefixes` 保守判断能否提前折叠，依赖实例的查询需保留到实例化。

这条路径由查询触发。未见一个遍历所有附着点、统一求值并验证每个 `^expr` 的步骤。[meta 反射库](../../../library/meta/reflection/structure.fl#L1013)也通过这条路径读取 packed、align 和 stable_since，可与编译器内部读法对照。

## 2. 直接消费点

以下键名均省略 `__flurry_`。按登记表逐键对照 [library/attrs](../../../library/attrs/lib.fl)，44 个登记键都有库构造入口。其中 28 个在 Neo 找到专用处理逻辑（含按名字识别的 direct_passing），其余 16 个见第 3 节。库和签名检查还使用了未登记的 [value_receiver](../../../library/attrs/purity/mod.fl#L10)。表中的“读取”只代表有对应代码路径，不保证公开调用已通过端到端验证。

| 直接消费点 | 键 | 实际读取方式和影响 |
|---|---|---|
| [派生预展开](../../driver/src/derivations.fl#L121) | `derivation_default` | 在策略选择前检查直接对象，或跟一跳到 const 对象。首个同名字段须为字面量 true，任一前缀命中即标为默认。未走通用合并。[上游文件筛选](../../driver/src/semantic.fl#L139)仅用键存在性决定候选文件。 |
| [声明布局](../../elab/src/infra_headers.fl#L611)、[字段对齐](../../elab/src/infra_attrs.fl#L1208)、[枚举表示](../../elab/src/discrete.fl#L299) | `packed_mode`、`align`、`enum_base_type`、`enum_width`、`enum_discrete_tag`、`enum_dst` | 从构造器体识别键，按键读取符号、字面量、整数或类型实参。产出 nominal kind、最小对齐和枚举编码。字段分支只读 align。重复 align、packed 与 align 冲突等直接拒绝。 |
| [签名与声明表](../../elab/src/infra_headers.fl#L692)、[方法](../../elab/src/infra_methods.fl#L97)、[impl](../../elab/src/infra_impls.fl#L877) | `abi`、`comptime_phase`、`value_receiver` | 同一套构造器识别，检查函数、聚合或 trait 成员的适用性。ABI 进入签名、C 变参及聚合标记，阶段影响成员选择。接收者标记要求特定 pure trait 方法和 self 形状。 |
| [intrinsic 枚举](../../elab/src/infra_headers.fl#L727) | `intrinsic_enum` | 标在枚举声明上。[调用处](../../elab/src/expr_intrinsics.fl#L98)读声明元数据并检查无载荷叶子。工作区中的 host 迁移另按声明和叶序号绑定具体操作，枚举标记本身只解决前端资格。 |
| [ISA 检查](../../elab/src/infra_attrs.fl#L873) | `target_feature`、`inline_always` | 要求字符串字面量，按架构校验、拼接并展开隐含特性，检查强制内联冲突。[调用](../../elab/src/calls.fl#L2570)和[函数值转换](../../elab/src/expr_intrinsics.fl#L808)重新读取声明，读取失败可回到无特性。LLVM 的[配置来源](../../driver/src/native_build.fl#L105)是会话，未见这条逐函数结果送达该处。 |
| [effect 操作](../../elab/src/effects.fl#L158) | `direct_passing` | 比较前缀表达式节点的名字 `direct_passing`，不读对象键或包身份。检查零参数、非 async 等约束，写入 operation ABI，构造操作时又调用同一函数。 |
| [类型身份](../../elab/src/infra_reflect.fl#L429) | `stable_since` | 先查配置，再查同名调用或对象，接受无保留前缀的同名键。取首个匹配的 token 写入 [canonical_decl_digest](../../elab/src/infra_reflect.fl#L511)。没有按值处理 [stable(.since = …)](../../../library/attrs/version/mod.fl#L12) 这一等价入口。 |
| [PEG 检查](../../driver/src/jobs.fl#L655) | `macro_kind`、`macro_grammar` | 在常量可用后扫描带前缀的 comptime 函数，跳过派生模板成员。[macro_grammar](../../elab/src/infra_attrs.fl#L371)先按 attrs 包预筛，再读合并值，仅处理 `.peg`，将胜出 grammar 的 span 交给语法检查。求值失败报 E2511。 |
| [pipeline 发现](../../driver/src/pipeline_session.fl#L108) | `pipeline`、`pipeline_projection`、`pipeline_profile` | [pipeline_attributes](../../elab/src/infra_attrs.fl#L406)预筛后读合并值。标记限 comptime 函数定义，投影限运行时函数定义，profile 限函数声明或定义。检查回调资格及签名，按具体 IIR [执行并收集产物](../../driver/src/pipeline_session.fl#L1328)。发现阶段未把校验后的 profile 交给 native。 |
| [volatile 验证](../../verify/src/volatile_attrs.fl#L85) | `volatile` | 识别路径拼写、投影、声明名字、已冻结 const 对象或直接对象，任一命中算真。查 nominal、static、字段及嵌套类型。[内存分析](../../verify/src/memory_effects.fl#L1262)记录访问，[纯度](../../verify/src/purity_stack.fl#L314)降至 P0 并撤销若干保证。[静态区分类](../../verify/src/graphs.fl#L245)也读取它。 |

**签名路径的共同限制。** [read / apply](../../elab/src/infra_attrs.fl#L966) 顺序扫描 owner 前缀，不读配置。先用 [constructor](../../elab/src/infra_attrs.fl#L940) 校验已解析声明所属包，解析缺失时还会按根名 `attrs` 和唯一同名顶层声明回找。它能看直接对象、单子节点块，或两子节点块中首条 let 的初始化式。后一种没有验证尾表达式确实返回了这个对象。未识别的形状往往直接跳过，识别后才做目标和实参检查。

**预筛与授权有区别。** [may_set_keys](../../elab/src/infra_attrs.fl#L304) 沿 HIR、const 和 comptime 声明查找可能出现的键。PEG 限制候选键的提供包，pipeline 没有这一限制。即使预筛命中，也不能由此推断合并后胜出的值来自哪个包。

## 3. 原生驱动为何会得到另一份答案

[resolve_item_attrs](../../driver/src/native_attrs.fl#L1387) 从会话默认值和 IIR 的 cold 标记开始。只有保留了 [pipeline.sources](../../driver/src/semantic.fl#L1804) 且能找到输入时，才沿 `lexical_parent` 向上收集最多 32 层，再从外向内合并。这里能证明的是词法父链，不能据此认定包、目录模块和文件配置都已继承。

- [scan_owner_attrs](../../driver/src/native_attrs.fl#L1296) 先读配置，再逆序读前缀。配置和直接对象可以把内部键直接送进分派。调用和引用则经[另一份包身份识别](../../driver/src/native_attrs.fl#L995)后再拆构造器。
- [apply_official_constructor](../../driver/src/native_attrs.fl#L1243) 只看直接对象或单子节点块中的对象。它按形参位置取实参，[eval_attr_expr](../../driver/src/native_attrs.fl#L1062)只读字面量、符号或已有的冻结标量，不执行一般 comptime 调用。未识别的构造器可以静默返回，标量缺失时各键处理不一。
- [apply_official_key](../../driver/src/native_attrs.fl#L1123) 逐条改写 `AugmentPlan` 和独立的 `InlineHint`。[同层设置](../../pipeline/src/attrs_plan.fl#L204)检查路由冲突、section 对齐重复和帧上界。[跨层合并](../../pipeline/src/attrs_plan.fl#L289)中，子层覆盖普通标量，naked 取或，帧上界只能收紧，规则、pass、调度有序追加去重，非空子层 multiversion 列表整体替换。

| 键 | 公开入口与实际去向 |
|---|---|
| `inline_always`、`inline_never`、`cold` | [库中是对象常量](../../../library/attrs/compilation/mod.fl#L5)，符合扫描器形状。三个不同键写同一个 hint 槽，遍历顺序会决定最终策略。传入[内联摘要](../../driver/src/native_pipeline_lower.fl#L2070)及[冷段选择](../../driver/src/native_rt.fl#L258)。 |
| `pipeline_profile`、`pipeline_joint_ra_sched`、`pipeline_hydrate_group`、`pipeline_section`、`pipeline_align_section`、`codegen_max_frame` | 若值进入计划，下游分别有[优化与分组](../../driver/src/native_pipeline_lower.fl#L1722)、[调度和帧约束](../../driver/src/native_pipeline_codegen.fl#L243)、[段名和对齐](../../driver/src/native_rt.fl#L242)等读取点。但 [pipeline 构造器](../../../library/attrs/pipeline/mod.fl#L28)及 [max_frame](../../../library/attrs/codegen/mod.fl#L7) 都是 **let 绑定对象再返回局部变量**。两子节点块会在该扫描器提前返回。尤其 profile 能在发现阶段通过校验，native 仍可能沿用默认值。 |
| `naked` | 是对象常量。可影响优化资格，[产物封存前](../../driver/src/native_rt.fl#L273)检查实际帧大于 16 字节则拒绝。仅凭此检查无法证明要求 unsafe 且没有序言和尾声。 |
| `pipeline_projection` 与路由 | [compilation.project](../../../library/attrs/compilation/mod.fl#L15) 产生前者，由发现路径作为回调处理。native 的域路由实际读的是 `pipeline_project`、`compilation_project`，均未在登记表或库构造器中找到。另外还接受 `inline`、`inline_hint` 两个未登记键。 |

贯穿[全量](../../driver/src/native_pipeline_lower.fl#L1675)、[单叶热补丁](../../driver/src/native_pipeline_lower.fl#L2823)和[增量重编](../../driver/src/native_pipeline_lower.fl#L3276)的都是这套 resolver。[计划指纹](../../pipeline/src/attrs_plan.fl#L358)包含组编号、优化选项、帧、段和扩展列表等，域另入 atom key。hint 单独传递，组编号由[出现顺序](../../driver/src/native_attrs.fl#L43)分配。提案需验证仅改 hint、组名或构造器实现时的失效范围。

### 其余登记键

以下 16 个键在库中有构造入口，本轮未在 Neo 生产代码中定位到相应的专用读键分支。它们仍可作为数据出现在通用反射结果中。

| 类别 | 键及证据边界 |
|---|---|
| 版本与元数据 | `stable`、`experimental`、`deprecated`、`deprecated_reason`、`deprecated_since`、`metadata`。元数据包装本就可以只供用户反射，不能一律视作编译器缺陷。 |
| 语言契约 | `effect_strategy`、`purity`、`pattern_stable`、`quote_fn_template_for_match_arms`、`quote_fn_template_allow_non_exhaustive_instance`、`macro_variadic`。例如已有纯度推导和 PEG 检查，分别不能证明消费了显式纯度级别和宏变参键。 |
| 流水线扩展 | `pipeline_with_rules`、`pipeline_with_pass`、`pipeline_schedule`、`pipeline_multiversion`。计划有容器、合并和哈希，未见来自公开属性的填充路径。单独改变构造器体形状也不能补上缺失的分派。 |

## 4. 传播边界与现有证据

- **缓存和上游挂载**。[HIR 哈希](../../hir/src/hash.fl#L245)显式遍历成员旁表，[快照](../../hir/src/snapshot.fl#L397)校验边。[声明镜像](../../fcu/src/flimg_decl.fl#L397)携带 ABI、阶段、接收者、effect ABI 和 intrinsic 标记等选定事实。另一些路径仍要找 HIR，例如 [upstream 依赖扫描](../../driver/src/pipeline_session.fl#L521)、[volatile 回查](../../verify/src/volatile_attrs.fl#L33)。[增量缓存](../../driver/src/codegen_cache.fl#L483)和[热补丁](../../driver/src/native_hotpatch.fl#L2522)会因存在属性或配置而限制快路径。
- **后端属性**。LLVM 的[参数与函数标记](../../backend_llvm/src/emit_fn.fl#L908)还来自布局、行为摘要和构建选项。显式 volatile intrinsic 在 [LLVM](../../backend_llvm/src/emit_memory.fl#L147) 和 [FlowIR](../../flow_ir/src/native_lower_intrinsics.fl#L3310) 各有降码。没有从字段的 `^attrs.mem.volatile` 一路追到普通 load/store 的对应标志，验证层 P0 不能替代这项证据。
- **测试边界**。[合并与实例反射](../../elab/src/infra_attrs.fl#L1361)覆盖了动态值、递归、成员序号和 NF 头。[回调测试](../../driver/src/pipeline_session.fl#L1602)覆盖求值后投影，[挂载测试](../../driver/src/native_attrs.fl#L1504)走公开 inline_never 和 cold。[帧约束测试](../../driver/src/native_pipeline_tests.fl#L204)直接给内部键，[volatile 测试](../../verify/src/volatile_attrs.fl#L596)手建 HIR。后两者不能单独验证库构造器、真实名称解析和最终机器行为。

### 最小对照实测

在仓库根目录用已有的 `target/stage1/luna`（SHA-256 前缀 `8d3ffe2072264d9c`）运行 `check <file> --no-cache --no-sysroot -j 2`。此二进制未按当前工作区重建。以下结果只证明该二进制上的行为，可与上述源码分支互证。每组独立成文件，前两组附加 `pub fn main() -> i32 { 0i32 }`。

| 输入与唯一变动 | 实际结果 |
|---|---|
| `^1u32 struct Sample {}`，再追加 `const value = Sample'attribute;` | 未查询时退出 0。加查询后退出 1，E2503 指向查询处。保留查询并把前缀换成 `^{ note: 1u32 }` 后退出 0。 |
| `const note = { label: true }` 修饰 `^note effect echo(x: u32) -> u32;`，只把定义和引用的 note 改名为 direct_passing | 原名退出 0，改名后退出 1，签名报 E2511。对象没有任何官方键。 |
| 同一用户常量用于 `struct Record { ^note value: u32, }`，由 `pub pure fn get(p: Record) -> u32 { p.value }` 读取，只把 note 改名为 volatile | 原名退出 0，改名后退出 1，访问处报 E7501。按值传参排除了普通指针读取也会触发的纯度错误。 |

另外用同一二进制对移除文件级 `use bindings` 的库源码副本执行 `dump hir`，只核对函数体结构。上述六个受影响的标量构造器均生成两个子节点，`with_pass` 为三个。该检查不涉及真实 sysroot 解析或最终产物。

## 5. 提案前优先核对的行为

| 问题 | 具有区分力的对照 |
|---|---|
| 哪一阶段可以依赖完整求值？ | 派生发生在 FCU 分配前，布局和 ABI 在建签名时就要用，反射还可能依赖具体实例。比较直接引用、导入别名、转交官方对象的用户函数、同名但无关的用户绑定，分别观察诊断和生效结果。 |
| 哪些消费者需要原始出现序列？ | 同一目标上叠加用户键、重复 align、多次 target_feature、多个 with_pass，再叠加模块约束。区分普通覆盖、冲突、追加、单调收紧，记录冲突双方的来源。只交付最后一个值会丢失部分证据。 |
| 如何统一读取事实和缓存依赖？ | 用真实 sysroot 对照 `stable_since(v)` 与 `stable(.since = v)` 的反射和类型身份，比较 volatile 的访问检查、纯度和输出 IR，比较 profile、max_frame 的发现结果与实际 CGU。再分别用冷构建、挂载和只改构造器后的增量构建复核。 |
| 哪些目标只保留了语法？ | 对文件根、目录模块、参数、字段、语句及分支分别放入合法用户对象和非对象前缀。检查归属、求值次数、错误位置及未被反射时的行为。 |
