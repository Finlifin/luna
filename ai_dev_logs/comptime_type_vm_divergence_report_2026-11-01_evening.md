# Flurry（`luna`）编译器与内置库实现—设计符合度晚间检查报告（2026-11-01 晚报）

- **检查时间**：`2026-11-01 21:22 CST`（晚间检查）
- **检查仓库与基线**：`/home/fin/luna`，分支 `dev`，当前已提交 `HEAD` `f0ad0fcf`（`2026-11-01 21:19:21 +0800`，`fix(nir): rewrite metadata selectors alongside frozen entries`）。对比昨夜晚报收口基线 `eb51378f`（`2026-10-31 20:56:43`，`fix(inference): share reserved head fuel across candidate stages`）。昨报正文主截面是 `414e2017`，其 `7.5` 节已校准到 `eb51378f`；本报的区间统计从 `eb51378f` 起算，避免把昨报已经登记的 5 笔收口提交再算进今日增量。
- **权威语义与架构依据**：作者已确认结论、现行正式设计文档 `docs/`，以及 `AGENTS.md` 第 5 节不得破坏的语义边界。本区间内已提交的文档修订只包括 `docs/cmtt/index.md` 与 `docs/comptime/the-comptime-phases-of-traits.md`。
- **评估边界**：本报告只核对已提交代码与正式文档之间的对齐、运行机制和现存结构边界。工作区里尚未提交的 diff 单独记在第 7.4 节，不计入 `HEAD` 体量，也不当作已交付行为。

---

## 1. 晚间基线、108 次提交的体量与十二维对照

### 1.1 区间体量

`eb51378f..f0ad0fcf` 共 **108** 次提交、**242** 个文件、`+21,679 / -4,146` 行。

时间上分成两段：

- **昨报收口之后、午夜之前的 19 次提交**（`e5d204b8` `21:03` 至 `4cd5d32f` `23:12`，均为 `2026-10-31`）。这 19 笔昨报没有覆盖。`Type` 输入求解、根子句双文字监视、阶段化 `Eq`/`Hash`、`build`/`attrs` 绑定集中，以及抽象作用域里闭合列表摘要复用，都从这里开始。
- **今日 89 次提交**（`c7b5c627` `2026-11-01 14:26` 至 `f0ad0fcf` `21:19`）。按小时计为 14 时 6 笔、15 时 11 笔、16 时 11 笔、17 时 17 笔、18 时 18 笔、19 时 13 笔、20 时 10 笔、21 时 3 笔。

提交范围标记的分布：`comptime` 38、`ptc` 24、`cmtt` 21、`meta` 8、`nir` 3、`elaboration` 3、`materialization` 3、`inference` 3、`templates` 2，另有 `type-resolution`、`cli`、`library` 各 1。`query`、`middle`、`comptime_executor`、`iir`、`codegen`、`verification_core` 在本区间没有提交。

按目录的净增（插入减删除）：

| 路径 | 文件数 | 净增行 |
|---|---:|---:|
| `compiler/ptc` | 27 | +5,537 |
| `compiler/comptime_interpretor` | 63 | +3,452 |
| `development/` | 15 | +3,057 |
| `compiler/luna` | 40 | +2,246 |
| `compiler/elaboration` | 31 | +960 |
| `compiler/type_resolution` | 5 | +838 |
| `compiler/nir` | 12 | +536 |
| `library/meta` | 8 | +533 |
| `compiler/comptime_compiler` | 9 | +314 |
| `compiler/comptime_runtime` | 2 | +74 |
| `compiler/materialization` | 3 | +56 |
| `docs/` | 2 | +47 |
| `compiler/ast_lowering` | 2 | +33 |
| `compiler/hir` | 8 | +30 |
| `compiler/program_verification` | 5 | +7 |
| `library/builtin` | 2 | −195 |
| `library/attrs` + `library/build` | 7 | +7 |

`development/` 的 3,057 行是开发记录、sysroot 示例和检查脚本，不改变编译器语义。`library/builtin` 的净减来自删去 `protocols/traits.fl` 与 `numeric/comparison.fl` 里带 `comptime_` 前缀的编译期方法，对应实现改放到 `meta`。

`HEAD` 上 30 个编译器 crate 的当前行数：`src/` **375,019**，`tests/` **370,501**，合计 **745,520**。六个内置包共 **45** 个 `.fl` 文件、**4,473** 行。昨报在 `414e2017` 公布的数字是编译器 732,423 行、内置包 40 个文件 4,271 行；那一截面早于 `eb51378f`，不能直接当作本区间的起点。

### 1.2 五条实际推进的战线

1. **PTC 从“有 CDCL 骨架”推进到“带原因的赋值轨迹 + 已解释理论传播 + 接入推断的 `Type` 输入求解”。**
   `Atom` 仍然是 4 个变体：`TypeEqual`、`IntLe`、`Kind`、`Trait`（`compiler/ptc/src/lib.rs`）。本区间没有把规范原子表扩到 19 类。变化在搜索状态和见证出口：`search/trail.rs` 按时间顺序持有决策、布尔蕴含、根子句、学习子句和理论原因；回跳撤销轨迹后缀。等式、kind、trait 与整数差分界可以沿这条轨迹给出解释。`Context::search_type_inputs` 对显式请求的 `Type` 输入区分唯一解、歧义、矛盾和未知，并且每个导出绑定都要有等式证明。`type_resolution/src/obligations/type_inputs.rs` 在直接匹配之后调用它；提案仍要走原有事务提交，原问题里的义务保持有效。有限模型可以记录已准入的不透明 `Type` 函数在 `Type` 参数和已完成标量值上的解释，解释本身不是证明搜索里的新公理。

2. **编译期执行继续加索引和域检查，树解释器同时变厚。**
   `comptime_interpretor/src/` 现为 **53,306** 行，`tests/` **11,617** 行。字节码入口 `bytecode_invocation_available` 仍要求 `comptime_only`、字节码开关打开、`cleanup_schedule` 为空且效应环境为空。常量池改为稳定表下标，重复的带类型常量载荷可以共享，`CodeSession` 保留弱常量池。名义类型查找、newtype 转换端点和若干 `IIR` 会话内的声明解析改成索引。元组、单元、可选空值、错误结果存储、变体存储和生成的具体 newtype 都补了域准入。编译期指针运算和标量指针观察在求值前被拒绝；`Value::Pointer` 仍留在值枚举、清理和运行时存储路径里。

3. **CMTT 接收者与回调改走值引用和自有快照。**
   21 次 `cmtt` 提交覆盖上下文数据消费者的值引用 `self`、自有可变闭包快照、回调身份、公开方法出口契约、固有方法结果证据、展开宽度，以及带已建立 `impl` 输入的方法子句探测。`3706f194` 的提交说明把“编译期指针阶段整合”留在未完成状态。`docs/cmtt/index.md` 随这些提交更新了 54 行。

4. **`meta` 增加具体 newtype 构造器、枚举编码反射和阶段化 `Eq`/`Hash`。**
   `NewtypeBuilder` 发布全新名义身份，表示通过显式转换进出；`from_type` 只复制已应用的表示。`Type` 上增加有序字段 `Object`、显式 `Symbol` 枚举编码和定宽位枚举的宽度、基类型、掩码、值与偏移。`builtin.Eq` / `builtin.Hash` 保留运行时方法名 `eq` / `ne` / `hash`；编译期同名方法改由 `meta.ComptimeEq` / `meta.ComptimeHash` 提供。`docs/comptime/the-comptime-phases-of-traits.md` 已删去“仍保留 `comptime_eq` / `comptime_hash` 入口”的旧现状句。

5. **元组类型的旧构造表达式被删除，通用 Normal Form 特权表还在。**
   `4c6a3680` 删除 `TupleType` 表达式及其树求值、常量折叠和显示分支。类型构造改走普通不透明 Normal Form 调用。`Term` 仍是 43 个变体，其中继续并列 `Tuple` 与 `TupleValue`。`BuiltinCallable::{List, Tuple}` 与 `Role::{Opaque, Tuple, TypeList}` 仍在 `nir/src/normal_forms.rs`。`NormalFormArgument` 仍在 `nir/src/program.rs`。

### 1.3 当前行数（只列出本区间有 diff 的 crate）

| Crate | 当前 `src/` | 当前 `tests/` | 本区间净增（含测试） | 与本报判断直接相关的现状 |
|---|---:|---:|---:|---|
| `ptc` | 11,111 | 3,525 | +5,537 | 轨迹、已解释理论传播、`Type` 输入求解；`Atom` 仍为 4 种 |
| `comptime_interpretor` | 53,306 | 11,617 | +3,452 | 索引、域准入、编译期指针运算拒绝；清理与效应仍绕开字节码 |
| `luna` | 29,373 | 283,527 | +2,246 | `CodeSession` / `PreparedInvocation` 仍在；常量池与 sysroot 用例增加 |
| `elaboration` | 101,521 | 11,328 | +960 | 具体 newtype 发布、复合位更新；十万行前端仍在 |
| `type_resolution` | 14,242 | 15,067 | +838 | 义务引擎调用 `search_type_inputs` |
| `nir` | 25,704 | 22,793 | +536 | 删除 `TupleType`；`Term` 43 变体；元数据选择器随冻结项改写 |
| `comptime_compiler` | 5,193 | 1,065 | +314 | 稳定常量下标、深度耗尽与字节码准备区分 |
| `comptime_runtime` | 2,178 | 2,483 | +74 | 随常量与数值表示配套 |
| `materialization` | 7,790 | 305 | +56 | 发布阶段继续使用剩余燃料；点分递归工厂名 |
| `hir` + `ast_lowering` | 13,614 | 4,640 | +63 | 随 newtype 与位更新降级 |
| `program_verification` | 69,150 | 538 | +7 | 本区间提交量很小 |

未出现在 `eb51378f..HEAD` diff 中的 crate：`lex`、`parse`、`ast`、`symbol`、`vfs`、`diagnostic`、`resolve`、`query`、`middle`、`interface`、`typeck`、`mir`、`mir_build`、`intrinsic`、`comptime_executor`（`src/` 仍为 258 行）、`iir`、`verification_core`、`codegen`。`iir` 的工作区脏 diff 见第 7.4 节。

内置包当前 `.fl` 行数：`builtin` 16 文件 1,882 行，`meta` 18 文件 2,478 行，`build` 5 文件 75 行，`attrs` 4 文件 26 行，`std` 1 文件 10 行，`verification` 1 文件 2 行。

### 1.4 十二维对照

对照昨报在 `414e2017` / `eb51378f` 上的结论。下表只记录本区间结束后、已提交代码里可以复核的状态。

| 维度 | 权威契约 | 昨报收口时的状态 | 今晚 `f0ad0fcf` 的状态 |
|---|---|---|---|
| **D01** 单一编译期字节码 VM | 以 `IIR` 为执行对象的单一字节码机，树遍历退场 | 具体 `IIR` 可进字节码；清理与效应禁用字节码；编译对象仍是 `nir::Expr` | **门控未改，树解释器增至 53,306 行。** `bytecode.rs` 的 `bytecode_invocation_available` 仍要求无清理调度且效应环境为空。字节码编译参数仍是 `Arc<Expr>`。深度耗尽可以穿过字节码准备单独报出。 |
| **D02** 跨调用代码缓存 | 跨查询保留 VM 世界与纯 `Type` 调用记忆化 | `CodeSession` 已按源码快照共享；单次图求值与部分直接调用当时刚接入 | **会话内索引和弱常量池加深，查询级 VM 世界没有新接线。** `query` / `middle` / `comptime_executor` 零提交。常量载荷可共享；名义查找和 newtype 端点在不可变解释器会话里走索引。源世界转换和独立 `IIR` 校验仍扫描声明表（`22d903f0`、`97193044` 的 Limitations）。 |
| **D03** Elaboration 与 VM 交织、容器复杂度 | 局部未决依赖可挂起；容器追加具有合理渐近代价 | 无跨层挂起；闭合列表摘要已跳过前缀扫描；含抽象类型参数的作用域当时仍全表走 | **闭合载荷的摘要复用进入抽象作用域；挂起仍无。** `081d7156` 之后，`list_append.rs` 在摘要高度与当前深度预算允许时跳过检查遍历。摘要不存在的载荷，包括含抽象类型值的载荷，仍走原遍历。`26b90c16` 写明一般 elaboration 挂起不在该改动内。 |
| **D04** `Tuple` / `meta.List` 的通用机制 | 普通绑定与普通编译期值，无专用角色 | 开放依赖域已准入；`Role` 三分表、`NormalFormArgument`、三重元组表示仍在 | **旧 `TupleType` 表达式已删除，特权表还在。** 类型构造走不透明 Normal Form。`BuiltinCallable`、`Role`、`Term::Tuple`、`Term::TupleValue`、`NormalFormArgument` 仍在。`elaboration` 里仍有 8 个文件匹配 `H::List`。 |
| **D05** Normal Form 头保留与值域 | 用户 NF 头不展开；合法编译期值可按签名作输入 | 形参域可声明用户不透明头；具体值冻结仍限于内置布局 | **有限模型可以解释已完成标量实参上的不透明 `Type` 应用；用户值冻结协议没有换掉 `Role`。** 允许的固定实参是 `Unit`、`Bool`、`Char`、`Integer`、`String`、`Symbol`、`BitVec`。浮点、开放值、存储句柄、需要相等协议的聚合，以及 `Tuple` 布局解释，不在这个模型片段里（`model_applications.rs`，以及 `c7b5c627`、`ff207f5f`）。 |
| **D06** `TypeCore` / `TypeRef` / `EnvironmentPlan` | 可 intern 的带洞核加引用端替换 | `IIR` 签名与模板存储使用 `TypeRef::bind(core, vec![])` | **生产绑定仍是空参数表。** `iir/src/lib.rs` 与 `iir/src/template_storage.rs` 的已提交调用点仍是 `TypeRef::bind(core, vec![])`。全仓 Rust 源码没有 `EnvironmentPlan` 定义。`Term` 仍为 43 个变体。 |
| **D07** 运行时依赖类型 `lift` | 通用依赖域加 `lift` | 0 | **本区间没有对应实现。** `elaboration` 里名为 `lift` 的函数提升的是命题公式，不是运行时依赖类型。 |
| **D08** `BitVec<n>` | 符号位宽在签名与值表达式中统一成立 | 值表达式可有具体宽度；`Primitive::BitVec(usize)` 拒绝开放符号宽度 | **表示未改。** `nir/src/types.rs` 的 `Primitive::BitVec` 仍携带 `usize`。本区间没有提交改这个签名门。 |
| **D09** PTC | 增量 CDCL、19 类原子、可插拔理论、`Type` 见证提取 | CDCL 与同余闭包已在；4 类原子；见证提取当时为 0 | **见证提取已接到推断义务；原子表仍是 4 类。** 见第 2 章。效应行同余仍按操作序列扫描（`effects.rs`）。整数理论以 `i128` 为容量，溢出记为 `Unknown`，不充当源语言溢出规则。学习状态随单次 `Search`/`Trail`，没有跨查询子句库。 |
| **D10** 增量 Query | 细粒度依赖、指纹与跨会话失效 | `middle::Db` 的编译查询仍是 `hir_package` | **零提交，状态未改。** |
| **D11** CMTT、构造器、反射、ABI、宏 | 模板/派生、泛型构造、反射、ABI 降码、两类宏 | 值引用接收者有局部修复；模板/派生仍有未实现路径；反射面窄；ABI 未降码 | **具体 newtype 构造器、枚举编码反射和 CMTT 值引用调度落地；泛型构造、模板展开和宏没有闭合。** `function_templates.rs` 仍返回 “not implemented”。`NewtypeBuilder` 不复制方法、trait 证据、形成子句或属性，也不生成泛型声明。ABI 降码没有新的编译器提交。 |
| **D12** 编译期无指针与内置包纪律 | 编译期方法用值引用；`'builtin` 集中绑定；`std` 可用 | `attrs`/`build` 业务文件仍有散落绑定；`Hash::comptime_hash` 仍在；`std` 10 行 | **使用处的散落 `'builtin` 已收进各包 `bindings.fl`；`comptime_` 前缀方法已去掉。** 编译器仍用 `TyPlaceholder` 接受 40 个无类型操作名（昨报记录为 32，本区间追加 newtype 与枚举编码反射共 8 个）。`math` 仍是 `builtin/numeric/math_intrinsics.fl` 与 `meta/numeric/scalar_math.fl` 各 386 行。`std/lib.fl` 仍是 10 行。运行时 `str` 的内存来源契约在 `e5d204b8` 的 Limitations 里仍然成立。 |

---

## 2. PTC：赋值轨迹、已解释理论与 `Type` 输入求解

昨报结束时，PTC 已经有线性 Tseitin 根子句、显式决策帧、双文字监视学习子句、First-UIP 回跳和脏父同余。当时的提交说明把一般存在 `Type` 见证提取标成未实现，`Atom` 为 4 类。今晚这两句要分开写。

### 2.1 搜索状态收成一条轨迹

`3c426f33` 起，决策、布尔蕴含、根子句单元和学习子句单元进入同一个按时间排序的赋值轨迹；回跳撤销后缀，不再扫描全部原子。随后的提交把原因放到轨迹条目上（`Reason::{Decision, Boolean, RootClause, Learned, Theory}`），根子句、学习监视和理论闭包按轨迹通知同步，First-UIP 在回跳前分析活着的原因。宽布尔门维护真值计数，电路值由赋值通知更新。被拒绝的符号 `Type` 输入候选可以复用（`f87e40be`）。

效应行与错误行没有变成新的 `Atom` 变体。`effects.rs` 仍在当前等价类上比较两条 `Term::Computation` 的操作序列：未知标签不能跳过，也不能用来证明缺席。这是分支内的理论步骤，带步数预算，不是跨查询增量理论。

整数片段是差分逻辑。`IntegerTerm` 是可选变量加 `i128` 偏移；加法容量耗尽返回 `UnknownReason`。`db5cc575` 与 `8e7d4943` 为整数传播带上源路径和已解释的差分界。kind 与 trait 后果、等式理论文字同样可以带解释传播（`ef7778d2`、`b8f60756`）。这些理论文字仍然落在现有 4 个 `Atom` 变体上。

### 2.2 `Type` 输入求解已经进入义务引擎

入口是 `ptc::Context::search_type_inputs`。它在私有分叉里临时假定约束，不把该约束发布成区域事实。求解步骤是：

1. 用 `prove_metered(Formula::False)` 取一个满足模型；若约束被反驳，结果是 `Inconsistent`。
2. 对每个请求变量，要求模型里的值在原问题上有等式证明，才写入 `TypeInputSolution.bindings`。
3. 尚未证明的变量进入符号候选闭包。请求顺序不决定能否发现周围环境里的解。
4. 若仍有未决变量，先判断反模型是否处于同一个周围环境。同一环境里的另一个见证给出 `Ambiguous`；环境不同则在固定的周围模型里再找替代见证（`dfbc9abb`）。找不到可用替代时返回 `Unknown(UnvalidatedModel)`。

`type_resolution` 的封装写明：这是直接匹配之后、针对显式未赋值 `Type` 变量的回退；不通过搜索引擎自己的 `requires` 来推断输入；提案必须经原事务接口推进，原义务保持有效。`59a7cb8a` 在结构匹配停住后调用模型搜索，`842618aa` 把提案隔离在候选试验里，`8f04eb14` 从嵌套区域类型恢复符号输入，`2cc54d7a` 与 `4cd5d32f` 保留周围身份并组合有依赖的符号解。

模型能解释的不透明应用由 `model_applications.rs` 限定：头必须在 `congruence_heads` 中且不在 `tuple_heads` 中；实参要么是 `Type`，要么是已完成的固有标量（单元、布尔、字符、整数、字符串、符号、`BitVec`）。函数解释只作为模型证据，不进入证明搜索或合一。浮点比较、用户 `Eq`/`Hash` 和未解析的值存储不能靠 Rust 表示相等猜出来。

因此，昨报“见证提取为 0”这一条已经过时。当前出口是**显式请求的刚性 `Type` 输入**上的唯一性、歧义、矛盾和未知，外加上述有限应用表。它还不是任意存在量化类型命题的模型综合，也没有把学习子句留到下一次查询。`dfbc9abb` 写明：有界或不可用的理论模型，以及不兼容的有限应用表，仍可以使歧义停留在未解析。

---

## 3. 编译期执行：索引、域、指针与列表摘要

### 3.1 字节码门控与常量身份

`bytecode_invocation_available` 的四个条件与昨报引用的文本一致：仅编译期、字节码启用、无清理调度、效应环境为空。`comptime_compiler` 与解释器里的函数体载体仍然是 `Arc<Expr>`。`c7f993dd` 让嵌套 `Type` 复制和替换预检能够区分深度耗尽与步数耗尽，并把字节码深度错误传回解释器；提交说明同时保留“深层模式执行和遗留编译期指针夹具仍分开”的限制。

常量侧：`6be3a4e2` 用稳定表下标装载常量，`e59898f5` 共享重复的带类型载荷，`7c0a2a04` 在 `CodeSession` 里保留弱常量池。这是会话内复用，不是新的查询数据库。

### 3.2 声明索引与具体 newtype 的宿主边界

`22d903f0` 把准入、解码、反射、枚举观察和清理里按值扫描名义表的路径，换成完整实例会话查找。`97193044` 让源 newtype 转换的直接边走索引解析器，并在 VM 转换准备与 elaboration 转换检查之间共用；转换结果本身不缓存。两个提交都写明：独立 `IIR` 校验，以及迭代器形态的已完成值客户端，仍使用扫描适配器。

具体 newtype 的已提交路径分成几层，Limitations 随层收缩：

- `35625e5d`：声明会话接纳已检查的具体 newtype 批次，失败、预算耗尽或发布器回绕时回滚临时项。当时源构造请求和 `meta.NewtypeBuilder` 还未接上。
- `439d71f2`：elaboration 经共享定义前沿分配身份，做事务性形成检查和有限存储检查，拒绝按值循环。当时源降级和 VM 派发还未接上。
- `96240bcf`：具名构造请求进入 NIR 和线性字节码，公开 `NewtypeBuilder`。
- `e09a8b36`：`Type.NewtypeRepresentation` 与 `NewtypeBuilder.from_type` 观察已应用表示并发布新身份，树解释器和字节码共用计量反射。复制内容只有表示，不包括方法、trait 证据、形成子句和属性。泛型声明生成不在这个具体构造器接口里。

`0c14f8ca` 在执行前接纳 newtype 转换域。`66697132` 在可变捕获图里重新检查名义域。

### 3.3 值域与编译期指针

今日后半的一串修复把延迟输入留在值域里，避免把空元组或元组语法重新解释成 `Type`：

- `ecbe7c7d`：上下文单元按普通 `void` 契约检查，空元组值不是 `void` 类型。
- `077e56a1`：延迟目标域变成 `Type` 时拒绝元组语法；删除上下文类型头元数据和元组到 `Type` 的合成。
- `a81bad2d`：空元组域保留给延迟的单元输入。
- `4c6a3680`：删除遗留 `TupleType` 表达式。结构元组视图和现有 Normal Form 输入表示仍在。
- `26b90c16`：空字面量等到可选域就绪再解析，包括延迟具名输入、分支/块操作数和集合槽；嵌套可选保持外层缺失。编译期存储域在可选构造之前检查，避免用声明的载荷盖住指针。一般 elaboration 挂起不在此项内。
- `b4e03aaa`、`7ce5c81e`、`a02511e6`：分别检查非活跃错误结果存储域、构造时的全部变体存储域，以及输入替换之后的存储域。

指针方面，`5e163f65` 拒绝编译期声明域里的指针载荷，`27551bd4` 在调用前拒绝运行时指针操作，`8b2014a8` 在求值操作数或修改局部存储之前拒绝编译期指针运算和标量指针观察，并删去过时的指针容器转移。指针类型的描述和运行时指针行为保留。`Value::Pointer` 仍出现在 `comptime_interpretor/src/lib.rs` 的值枚举，以及 `cleanup.rs`、`memory.rs`、`immutable_storage.rs` 等运行时存储路径。`3706f194` 仍把编译期指针阶段整合记为未完成。所以本区间收紧的是**编译期执行不得把指针运算当成编译期值操作**；解释器里的运行时指针值没有删除。

### 3.4 列表摘要

`081d7156`（昨夜 22:40，在昨报之后）使闭合载荷的摘要可以在带有无关抽象调用参数的作用域里复用。今晚的 `list_append.rs` 与提交说明一致：存在摘要、摘要高度小于 128、且摘要高度加上当前深度仍小于预算时，跳过冗余的表示检查遍历；域和嵌入类型仍重新检查；作用域证据不缓存。摘要不存在时保留原遍历和原失败顺序。含抽象类型值的载荷仍走普通扫描。逐元素准入和普通拷贝成本还在，提交说明没有宣称所有追加都是总体线性的。

---

## 4. CMTT、反射与内置包表面

### 4.1 CMTT

`17:29` 到 `18:07` 的 `cmtt` 提交把一批此前用指针或拷贝语义表达的编译期接收者改成值引用和自有快照。可复核的行为包括：

- 自有可变闭包快照跨生成器调用保留身份（`eccf8138`、`46a7e98b`）。
- 公开方法契约对照实现出口状态检查（`5053121c`）。
- 展开宽度和生产者结果证据来自已建立的布局与固有方法（`8f79dafb`、`1b5ae7f9`）。
- 方法结果证据与显式方法子句使用已建立的 `impl` 输入（`819c3287`、`17dc4f73`）。
- 上下文数据消费者经共享方法选择派发，接收者写回和参数求值顺序保留（`3706f194`）。

同目录测试覆盖模式载荷、守卫失败、回调阶段、元组遍历中的有状态回调，以及引号运行时代码里的指针别名。后者是运行时引号代码，和“编译期没有指针”不是同一条规则。`docs/cmtt/index.md` 随实现更新。模板函数展开仍在 `function_templates.rs` 里以 “not implemented” 拒绝共享 CMTT 体、子句替换和延迟参数兼容。

### 4.2 反射与 `Eq`/`Hash`

`meta/reflection/structure.fl` 把字段名和字段类型收成有序 `Object`，并按变体顺序给出每个变体的字段 `Object`。注释写明：反射不授予字段访问或布局权限，不展开不透明头；枚举路径是 `Symbol` 段，不是编码后的判别式；这些描述不含默认代码和属性。定宽位枚举只读显式编码，不推断布局或基类型。`Symbol` 枚举才接受 `enum_symbol_values`；普通枚举和定宽位枚举拒绝该观察。

`e5d204b8` 是库表面的破坏性变更，提交正文有 `BREAKING CHANGE`：显式编译期调用选择 `meta.ComptimeEq` 或 `meta.ComptimeHash`，方法名为 `eq`、`ne`、`hash`。运行时接口留在 `builtin`。缓存协议必须绑定编译期 trait 的声明身份，绑定到运行时接口不会自动替换。`meta/lib.fl` 的 prelude 导出这两个编译期 trait。运行时 `str` 哈希仍依赖内存来源契约；聚合派生和一般集合存储未完成。

`1df06712` 让 `build/info/*.fl` 和 `attrs/calling_convention/constructors.fl` 引用各包 `bindings.fl`，不再在业务文件里重复 `.symbol'builtin`。今晚全库 `.fl` 里的 `'builtin` 只出现在 `builtin/bindings.fl`、`builtin/primitives.fl`、`builtin/types/tuple.fl`、`meta/bindings.fl`、`meta/lib.fl`、`attrs/bindings.fl`、`build/bindings.fl`。这是集中绑定层，符合“使用处不写 `.symbol'builtin`”。`Object` 的引导绑定仍在 `attrs`、`build`、`meta` 各自的绑定文件里，没有合成一个编译器域注册表。

编译器侧 `compiler_operation_binding` 仍要求这些操作的注解是 `H::TyPlaceholder`，名单现为 40 个字符串。相对昨报的 32 个，新增的是 `newtype_representation`、`enum_symbol_values`、`enum_bit_width`、`enum_bit_base_type`、`enum_bit_masks`、`enum_bit_values`、`enum_bit_offsets`、`build_newtype`。新反射和 newtype 操作进入的是同一条无类型占位路径。

`builtin/numeric/math_intrinsics.fl` 与 `meta/numeric/scalar_math.fl` 仍各 386 行。`library/std/lib.fl` 仍是 10 行，只再导出 `builtin`，并注明拥有字符串、分配、集合和 I/O 待实现。`verification/lib.fl` 仍是保留包身份的 2 行注释。

### 4.3 其他已提交的局部修复

- `8628ac8c`：复合位更新经局部位置降级。
- `29031b51`：位域经值引用接收者写回。
- `e4bb19f5`：`IIR` 发布沿用依赖构建器剩余的燃料，而不是每阶段重置。`daa76fc1` 把递归工厂辅助名改成点分。
- `6816ad21`：属性检查期间接纳构建目标。
- `f0ad0fcf`：冻结项改写时，元数据选择器的类型和绑定身份走普通迭代改写器，保持“先条目、后选择器”的失败顺序。
- `24542256`、`2b3dbc9e`：新模板实例继承泛型签名子句，并检查显式位置实例参数。

---

## 5. 本区间没有移动的结构边界

以下各项以“本区间 diff 未触及对应定义，且当前源码仍呈现昨报所记的结构”为准，不把未改动写成新的进展。

1. **`middle::Db` 的编译查询仍是 `hir_package`。** `compiler/query` 与 `compiler/middle` 无提交。
2. **`EnvironmentPlan` 在编译器 Rust 源码中没有定义。** 生产 `TypeRef` 绑定点仍传空参数表。
3. **`Primitive::BitVec(usize)` 未改。** 没有提交处理开放符号位宽签名。
4. **`comptime_executor` 仍是 258 行纯 `Type` 结果缓存器。**
5. **`iir` 已提交树与昨报收口时相同。** `FunctionInstance` 仍包裹前端 NIR 函数。工作区里有未提交的元数据校验，见下节。
6. **宏系统没有新提交。** ABI 降码没有新的编译器提交。未提交的文档修订说明 `attrs.abi` 构造器已经能求值，同时写明带该属性的函数在已检查 NIR 之前仍被拒绝。
7. **`std` 仍是 10 行空壳。**

---

## 6. 规范条款对照（`S01`–`S13`）

| 条款 | 契约要点 | 今晚状态 | 证据 |
|---|---|---|---|
| **S01** | 无 `Option`/`Result`；同名方法按阶段用 runtime trait 与 `pure comptime trait` | 库表面已按此拆分 `Eq`/`Hash` | `builtin` 保留 `eq`/`hash`；`meta.ComptimeEq` / `ComptimeHash` 使用同名方法。`the-comptime-phases-of-traits.md` 已去掉前缀入口的现状描述。`e5d204b8` 为 `BREAKING CHANGE`。 |
| **S02** | 公开路径用点号；除 `std` 外 prelude 默认导入 | 本区间库改动沿用点路径 | 新增绑定与 `meta` 导出使用 `meta.ComptimeEq` 这类点路径。`std.prelude` 仍需显式导入，见 `std/lib.fl`。 |
| **S03** | `str` 在 `builtin`，`String` 在 `std`；`math` 归入 `builtin` | `std` 与双份 `math` 仍在 | `math` 两文件各 386 行。`std` 10 行。运行时 `str` 哈希的内存来源限制仍写在 `e5d204b8`。 |
| **S04** | `.symbol'builtin` 只出现在集中绑定定义 | 库使用处已收敛；编译器仍接受无类型占位 | `'builtin` 只出现在各包绑定文件及 `primitives.fl`、`tuple.fl`、`meta/lib.fl` 的定义。`operation()` 名单 40 项，注解必须是 `TyPlaceholder`。 |
| **S05** | NF 头不展开 | 头保留；具体值能力仍按模型片段限域 | 删除 `TupleType` 后，类型构造走不透明 NF。有限应用模型不展开函数体，也不把解释写入证明公理。 |
| **S06** | 不为 `Tuple` / `meta.List` 设特异规则 | 角色表与第二套参数表示仍在 | `BuiltinCallable`、`Role`、`NormalFormArgument` 仍在。`H::List` 仍出现在 `elaboration` 的 8 个文件中。 |
| **S07** | `Tuple` 由集中绑定提供 | 源码绑定仍符合；内部表示未合并 | `builtin/types/tuple.fl` 仍是 `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin`。`Term::Tuple` 与 `Term::TupleValue` 并列。 |
| **S08** | 编译期无指针；单一编译期 VM | 编译期指针运算被拒绝；双执行载体仍在 | `8b2014a8` 拒绝编译期指针运算和观察。`Value::Pointer`、53,306 行树解释器、字节码对 `Arc<Expr>` 的编译、清理/效应门控仍在。 |
| **S09** | Elaboration 与编译期执行交织，由按需查询驱动 | 查询面未变；`Type` 输入求解已进义务事务 | `search_type_inputs` 不替换原事务。`hir_package` 仍是 `middle` 的编译查询。提交说明明确排除一般挂起。 |
| **S10** | 带洞 `TypeCore`、`TypeRef`、`EnvironmentPlan`；`BitVec<n>` | 与昨报收口相同的零洞驻留 | 生产 `bind(core, vec![])`。无 `EnvironmentPlan`。`BitVec` 宽度仍是 `usize`。 |
| **S11** | PTC 覆盖类型命题并提取见证 | 4 类原子上的轨迹化搜索，加有限 `Type` 输入出口 | 见第 2 章。效应行仍扫描。无跨查询学习库。歧义在有界模型上可以是 `Unknown`。 |
| **S12** | `IIR` 保留高级特征；合法运行时依赖可以存在 | 已提交 `IIR` 无本区间行为变化 | `iir` 无提交。`lift` 仍无实现，因此没有新的运行时依赖类型进入 `IIR`。 |
| **S13** | CMTT、泛型构造器、反射、ABI、宏 | 具体构造与反射加厚；泛型、ABI 降码和宏仍缺 | `NewtypeBuilder` 仅具体表示。`function_templates.rs` 仍有 “not implemented”。宏与 ABI 降码无新编译器提交。 |

---

## 7. 提交台账、未提交工作区与结论

### 7.1 按主题压缩的台账

下面先按行为分组，完整时间序在第 7.2 节。哈希均在 `eb51378f..f0ad0fcf` 内。

**昨夜 19 笔（昨报未覆盖）**

- 库：`e5d204b8` 阶段化 `Eq`/`Hash`；`1df06712` 集中 `build`/`attrs` 绑定。
- 会话：`6bb79fef`、`8fb18ce9`、`a0062f7d`、`111e4315` 保留输入绑定图、不可变图校验、阶段结果索引和 `IIR` 会话查找索引。
- PTC / 推断：`508b5f93` 根子句双文字监视；`0e75c98c` 从已检查模型提取确定的 `Type` 输入；`842618aa`、`59a7cb8a`、`8f04eb14` 把模型提案接入候选试验和嵌套区域类型；`e87417bb`、`2cc54d7a`、`4cd5d32f` 单调赋值上恢复根传播、保留周围身份、组合有依赖的符号解。
- 其他：`24542256`、`2b3dbc9e` 模板实例；`081d7156` 抽象作用域复用闭合列表摘要；`2a5d1e7e` 生成成员克隆保留已交付类型。

**今日 PTC（`14:26`–`16:30` 为主）**

`c7b5c627`、`ff207f5f` 扩展有限模型；`3c426f33` 至 `4569e589` 建立带原因的轨迹并让根子句、学习监视和理论闭包跟随轨迹；`b8f60756` 至 `db5cc575` 解释等式、kind、trait 和整数界；`05dc72a7`、`467339e0`、`f87e40be` 处理宽门真值计数、电路通知和被拒绝候选的复用；`dfbc9abb` 在固定周围模型内搜索歧义。

**今日编译期执行与 newtype（`16:35` 之后，以及 `18:34`–`21:19`）**

常量池三连：`e59898f5`、`7c0a2a04`、`6be3a4e2`。指针与域：`5e163f65`、`27551bd4`、`8b2014a8`、`a02511e6`、`26b90c16`、`b4e03aaa`、`7ce5c81e`、`66697132`、`0c14f8ca`。元组/单元值域：`ecbe7c7d`、`077e56a1`、`a81bad2d`、`4c6a3680`。newtype 链：`35625e5d`、`439d71f2`、`96240bcf`、`e09a8b36`、`e2e31a89`、`22d903f0`、`97193044`。燃料与深度：`e4bb19f5`、`c7f993dd`。

**今日 CMTT 与反射**

`794fa3d1` 有序字段 `Object`；`635aba07`、`eb951aed` 枚举编码反射。`1c28392b` 至 `3706f194` 为 CMTT 值引用、自有快照和契约。`29031b51`、`8628ac8c` 为位域写回与复合位更新。

### 7.2 全部 108 次提交（时间正序）

| # | 哈希 | 时间 (CST) | 标题 |
|---:|---|---|---|
| 1 | `e5d204b8` | `10-31 21:03` | feat(meta): expose phase-specific Eq and Hash with shared method names |
| 2 | `1df06712` | `10-31 21:09` | refactor(library): centralize build and attribute compiler bindings |
| 3 | `6bb79fef` | `10-31 21:19` | perf(comptime): retain input-bound graphs and their code sessions |
| 4 | `8fb18ce9` | `10-31 21:25` | perf(comptime): retain validation for immutable graph sessions |
| 5 | `a0062f7d` | `10-31 21:30` | perf(comptime): reuse source indexes for staged result admission |
| 6 | `508b5f93` | `10-31 21:35` | perf(ptc): watch two literals during root clause propagation |
| 7 | `0e75c98c` | `10-31 21:42` | feat(ptc): extract determined Type inputs from checked models |
| 8 | `842618aa` | `10-31 21:48` | feat(inference): isolate Type model proposals in candidate trials |
| 9 | `59a7cb8a` | `10-31 21:57` | feat(inference): search Type models after structural matching stalls |
| 10 | `8f04eb14` | `10-31 22:02` | feat(inference): recover symbolic inputs from nested regional types |
| 11 | `24542256` | `10-31 22:19` | feat(templates): inherit generic signature clauses in fresh instances |
| 12 | `e87417bb` | `10-31 22:25` | perf(ptc): resume root propagation across monotone assignments |
| 13 | `2cc54d7a` | `10-31 22:31` | fix(ptc): preserve ambient identities in determined Type inputs |
| 14 | `ac5ed97d` | `10-31 22:38` | test(comptime): derive nominal input budget boundaries from actual work |
| 15 | `081d7156` | `10-31 22:40` | perf(comptime): reuse closed list summaries in abstract scopes |
| 16 | `2b3dbc9e` | `10-31 22:49` | feat(templates): check explicit positional instance parameters |
| 17 | `111e4315` | `10-31 22:58` | perf(comptime): share lookup indexes across IIR session invocations |
| 18 | `2a5d1e7e` | `10-31 23:06` | fix(meta): preserve delivered types in generated member clones |
| 19 | `4cd5d32f` | `10-31 23:12` | fix(ptc): compose dependent symbolic Type input solutions |
| 20 | `c7b5c627` | `11-01 14:26` | feat(ptc): reify finite models for opaque Type applications |
| 21 | `794fa3d1` | `11-01 14:31` | feat(meta): expose ordered field Objects through Type reflection |
| 22 | `ff207f5f` | `11-01 14:37` | feat(ptc): interpret completed scalar normal-form inputs |
| 23 | `2d0e72d8` | `11-01 14:44` | perf(comptime): retain phase evidence for source snapshots |
| 24 | `f21901ba` | `11-01 14:50` | perf(comptime): share validated source dispatch environments |
| 25 | `42eff063` | `11-01 14:54` | perf(comptime): measure source session preparation and execution |
| 26 | `8d7f60cc` | `11-01 15:00` | feat(ptc): retain root propagation trails across backtracking |
| 27 | `3c426f33` | `11-01 15:05` | refactor(ptc): centralize search assignments in an ordered trail |
| 28 | `b18f1d72` | `11-01 15:10` | perf(ptc): drive learned watches from trail notifications |
| 29 | `df52e694` | `11-01 15:16` | perf(ptc): synchronize root clauses from independent trail events |
| 30 | `2da5f62f` | `11-01 15:28` | perf(ptc): synchronize theory closure from trail changes |
| 31 | `d2a4822c` | `11-01 15:32` | refactor(ptc): own propagation reasons on the assignment trail |
| 32 | `d124caac` | `11-01 15:36` | feat(ptc): retain antecedents from Boolean propagation |
| 33 | `4569e589` | `11-01 15:40` | feat(ptc): analyze live trail reasons before first-UIP backjump |
| 34 | `3e6e6e16` | `11-01 15:44` | perf(ptc): share immutable proof nodes and payloads |
| 35 | `b8f60756` | `11-01 15:49` | feat(ptc): propagate explained equality-theory literals |
| 36 | `ef7778d2` | `11-01 15:55` | feat(ptc): propagate explained kind and trait consequences |
| 37 | `8e7d4943` | `11-01 16:00` | feat(ptc): propagate explained integer difference bounds |
| 38 | `db5cc575` | `11-01 16:07` | feat(ptc): certify integer propagation with source paths |
| 39 | `05dc72a7` | `11-01 16:17` | perf(ptc): update circuit values from assignment notifications |
| 40 | `467339e0` | `11-01 16:22` | perf(ptc): maintain truth counts for wide Boolean gates |
| 41 | `dd790529` | `11-01 16:27` | test(elaboration): verify disjunctive Type input inference |
| 42 | `f87e40be` | `11-01 16:30` | perf(ptc): reuse rejected symbolic Type input candidates |
| 43 | `5ddd2b42` | `11-01 16:35` | fix(comptime): reject definition evidence before VM fallback |
| 44 | `e59898f5` | `11-01 16:38` | perf(comptime): share repeated typed constant payloads |
| 45 | `7c0a2a04` | `11-01 16:43` | perf(comptime): retain weak constant pools in code sessions |
| 46 | `6be3a4e2` | `11-01 16:46` | refactor(comptime): load constants through stable table indices |
| 47 | `635aba07` | `11-01 16:53` | feat(meta): reflect explicit Symbol enum encodings |
| 48 | `eb951aed` | `11-01 17:00` | feat(meta): reflect fixed-bit enum encoding metadata |
| 49 | `da5d60e5` | `11-01 17:08` | test(comptime): exercise reflection through value-reference receivers |
| 50 | `29031b51` | `11-01 17:12` | fix(comptime): write bit fields through value-reference receivers |
| 51 | `1c28392b` | `11-01 17:24` | test(meta): replace pointer-based callback instrumentation |
| 52 | `8628ac8c` | `11-01 17:29` | fix(elaboration): lower compound bit updates through local places |
| 53 | `1b5ae7f9` | `11-01 17:33` | fix(cmtt): derive producer result evidence from inherent methods |
| 54 | `8f79dafb` | `11-01 17:37` | fix(cmtt): derive spread widths from established result layouts |
| 55 | `819c3287` | `11-01 17:42` | fix(cmtt): infer method result evidence with established impl inputs |
| 56 | `f8982211` | `11-01 17:44` | test(cmtt): enforce value semantics for mutable type schemas |
| 57 | `c58b3678` | `11-01 17:45` | test(cmtt): verify callback inputs retain private value snapshots |
| 58 | `b4cd9c02` | `11-01 17:47` | test(cmtt): check range invalidation through value-reference methods |
| 59 | `17dc4f73` | `11-01 17:47` | fix(cmtt): probe explicit method clauses with established impl inputs |
| 60 | `ddd379b8` | `11-01 17:49` | test(cmtt): preserve error payload snapshots and callback phases |
| 61 | `7f6109dc` | `11-01 17:50` | test(cmtt): preserve pattern argument snapshots and contracts |
| 62 | `c2c3f340` | `11-01 17:50` | test(cmtt): exercise pointer selection in quoted runtime bodies |
| 63 | `eccf8138` | `11-01 17:54` | feat(cmtt): transport owned mutable closure snapshots |
| 64 | `46a7e98b` | `11-01 17:58` | fix(cmtt): preserve owned callback identity across generator calls |
| 65 | `5053121c` | `11-01 18:04` | fix(cmtt): check public method contracts against implementation exit state |
| 66 | `3706f194` | `11-01 18:07` | feat(cmtt): dispatch contextual data consumers with value-reference self |
| 67 | `6b28bf53` | `11-01 18:08` | test(cmtt): preserve owned entry snapshots across parameter updates |
| 68 | `e8e75522` | `11-01 18:09` | test(cmtt): verify owned pattern payloads and failed guard effects |
| 69 | `6fc74570` | `11-01 18:10` | test(cmtt): verify stateful callbacks in inline tuple traversal |
| 70 | `9be4ee5a` | `11-01 18:11` | test(cmtt): retain callback identity across collected arguments |
| 71 | `1a0e99d4` | `11-01 18:15` | test(cmtt): exercise pointer aliasing in quoted runtime code |
| 72 | `fd913bd2` | `11-01 18:16` | test(cmtt): check receiver contracts and callback argument ordering |
| 73 | `3c82914a` | `11-01 18:17` | test(cmtt): preserve pattern effects through owned state |
| 74 | `4a05d9ac` | `11-01 18:20` | test(comptime): trace staged input ordering through value receivers |
| 75 | `d7e2dcc7` | `11-01 18:22` | test(comptime): run type default checks through both comptime engines |
| 76 | `77839a30` | `11-01 18:23` | test(comptime): observe type pattern effects through value receivers |
| 77 | `5e163f65` | `11-01 18:29` | fix(nir): reject pointer payloads in comptime declaration domains |
| 78 | `a02511e6` | `11-01 18:34` | fix(comptime): validate storage domains after input substitution |
| 79 | `6816ad21` | `11-01 18:43` | fix(cli): admit build targets during attribute inspection |
| 80 | `27551bd4` | `11-01 18:44` | fix(comptime): reject runtime pointer operations before invocation |
| 81 | `b80322aa` | `11-01 18:45` | docs(comptime): record phase boundary integration and remaining gaps |
| 82 | `4b7a0b6b` | `11-01 18:59` | fix(comptime): validate captured value graphs before reuse |
| 83 | `8b2014a8` | `11-01 19:03` | fix(comptime): remove pointer execution and observation escape paths |
| 84 | `daa76fc1` | `11-01 19:05` | fix(materialization): use dotted recursive factory helper names |
| 85 | `e4bb19f5` | `11-01 19:09` | fix(materialization): carry remaining fuel through IIR publication |
| 86 | `4a5e1a19` | `11-01 19:12` | test(materialization): compare substitution costs under shared fuel |
| 87 | `c7f993dd` | `11-01 19:17` | fix(comptime): preserve depth exhaustion through bytecode preparation |
| 88 | `a75191b5` | `11-01 19:23` | test(comptime): migrate list storage coverage to value references |
| 89 | `196461b0` | `11-01 19:29` | test(comptime): distinguish linear and native recursion limits |
| 90 | `dfbc9abb` | `11-01 19:33` | fix(ptc): search ambiguity within a fixed ambient model |
| 91 | `ef9cebf2` | `11-01 19:37` | test(type-resolution): cover model-search transaction boundaries |
| 92 | `4c6a3680` | `11-01 19:43` | refactor(nir): remove the legacy tuple type construction expression |
| 93 | `ecbe7c7d` | `11-01 19:48` | fix(comptime): keep contextual unit inputs in the value domain |
| 94 | `077e56a1` | `11-01 19:53` | fix(comptime): keep contextual tuple syntax in the value domain |
| 95 | `a81bad2d` | `11-01 19:58` | fix(comptime): honor empty tuple domains for delayed unit inputs |
| 96 | `26b90c16` | `11-01 20:05` | feat(comptime): resolve deferred null inputs in optional domains |
| 97 | `b4e03aaa` | `11-01 20:11` | fix(comptime): validate inactive error result storage domains |
| 98 | `7ce5c81e` | `11-01 20:16` | fix(comptime): admit all variant storage domains at construction |
| 99 | `66697132` | `11-01 20:19` | fix(comptime): recheck nominal domains in mutable capture graphs |
| 100 | `35625e5d` | `11-01 20:24` | feat(comptime): admit generated newtypes into declaration sessions |
| 101 | `439d71f2` | `11-01 20:29` | feat(elaboration): publish checked concrete newtype requests |
| 102 | `96240bcf` | `11-01 20:38` | feat(meta): expose checked concrete newtype builders |
| 103 | `0c14f8ca` | `11-01 20:46` | fix(comptime): admit newtype conversion domains before execution |
| 104 | `e2e31a89` | `11-01 20:52` | perf(comptime): index concrete nominal admission lookups |
| 105 | `e09a8b36` | `11-01 20:59` | feat(meta): reflect applied newtype representations into builders |
| 106 | `22d903f0` | `11-01 21:07` | perf(comptime): share indexed nominal lookup across IIR execution |
| 107 | `97193044` | `11-01 21:12` | perf(comptime): index source newtype conversion endpoints |
| 108 | `f0ad0fcf` | `11-01 21:19` | fix(nir): rewrite metadata selectors alongside frozen entries |

### 7.3 结论

相对昨报收口基线，今晚已提交代码里可以确认的位移是：

1. PTC 的搜索状态收成带原因的轨迹，等式、kind、trait 和整数差分在这条轨迹上传播；显式 `Type` 输入可以在义务事务里得到唯一解、歧义、矛盾或未知。原子词汇仍是 4 类，效应行仍扫描，学习子句不跨查询保留，有限模型不含浮点、聚合、trait 世界和 `Tuple` 布局。
2. 编译期会话增加了常量身份、名义索引和具体 newtype 的检查发布链。字节码仍然在无清理、无效应时编译 `nir::Expr`。树解释器 `src/` 为 53,306 行。编译期指针运算和观察被拒绝，`Value::Pointer` 仍服务运行时存储。
3. 闭合列表摘要可以在抽象作用域中复用；含抽象类型值的载荷仍走完整遍历。Elaboration 挂起没有实现。
4. `TupleType` 表达式已删除。`Role`、`BuiltinCallable`、`Term::Tuple` / `TupleValue` 和 `NormalFormArgument` 仍把内置元组与列表的布局和参数表示与普通用户 Normal Form 分开。
5. `TypeRef` 的生产绑定仍是空参数表。没有 `EnvironmentPlan`，没有运行时依赖类型 `lift`，`BitVec` 的原语宽度仍是 `usize`。`middle` 的编译查询仍是 `hir_package`。
6. 内置包完成了阶段化同名 `eq`/`hash`、绑定集中、具体 `NewtypeBuilder` 和一批显式枚举/字段反射。`std` 仍是 10 行。`math` 仍是两份 386 行。40 个编译器操作仍通过 `TyPlaceholder` 绑定。

### 7.4 撰写时的未提交工作区

`git status` 在 `HEAD = f0ad0fcf` 之外还有未提交改动。它们不是本报第 1–6 节的已交付基线。

已跟踪文件的 diff：`compiler/iir/src/lib.rs`、`compiler/materialization/src/lib.rs`、`compiler/nir/src/program.rs`、`compiler/program_verification/src/moves/effects.rs`、`compiler/luna/tests/build_context.rs`、`development/README.md`、`development/frontend-checkpoint.md`、`docs/comptime/attribute.md`、`docs/functions/calls-and-returns.md`、`library/README.md`。合计约 `+1,924 / -237` 行，其中 `frontend-checkpoint.md` 与 `library/README.md` 占大部分。

与编译器行为相关的未提交源码 diff 是构建元数据：

- `iir` 对运行时函数体中的包元数据查询直接拒绝；编译期函数仍可保留元数据表达式。
- 元数据选择器的类型必须是 `str`；别名不得为空或重复；每条保留的值引用都要做链接检查。燃料按别名长度扣减。
- `materialization` 不再一见到包元数据就在已有实例时失败。实例存在时，对保留的不可变快照调用 `iir::completed_type`。运行时残留查询交给具体产物的阶段校验。
- `nir` 的一处表达式遍历不再把 `BuildMetadata` 的选择器当作普通值子节点。
- `program_verification/src/moves/effects.rs` 的未提交 diff 是处理器安装代码的格式整理，控制流与昨报基线相同。

未提交文档 `docs/comptime/attribute.md` 与 `docs/functions/calls-and-returns.md` 把 `attrs.abi` 描述为已经可以按普通 `pure comptime fn` 求值，并说明 `--emit merged-attributes` 的合并顺序。同一段写明 ABI 降码未接通，带该属性的函数在生成已检查 NIR 之前仍被拒绝。这段文字尚未进入 `HEAD`。

未跟踪文件包括既有 `ai_dev_logs` 报告、`development/builtin-packages-domains.md`、`development/builtin-packages-proposal.md`，以及两个 `development/repros/iterator-*.fl`。本报不把这些未跟踪笔记当作实现或规范。
