# 提案 0020 — 移除双相 trait，独立声明 comptime trait

**语言**　[English](../../../../docs/proposal/0020-independent-comptime-traits.md) · 简体中文

**讨论稿 v0.1 · 2026-12-30**　本文提议替换[现行 trait 两相规则](../comptime/the-comptime-phases-of-traits.md)，列出库与编译器的迁移顺序。示例使用提议语法。现行语法和实现尚未迁移。

在编译期写 `a.eq(b)` 和 `a == b`，两者可能最终调用同一个实现，找到它的依据却不同。前者在当前作用域查找成员，后者由相等运算的语言协议选定 trait。写成 `a.as(Eq).eq(b)` 时，作者已经指定了定义。即使此处有可用的 `ComptimeEq` 实现，编译器也必须检查原来指定的 `Eq` 调用。

**每个 trait 只有一个定义身份和一组实现。** 表达式上下文决定从哪里开始查找。选定定义后，所有实现选择、关联项投影和调用检查都受该定义约束。

## 1. 声明与成员的宇宙归属

| 现行形式 | 迁移后 | 实现关系 |
|---|---|---|
| `trait T` | `trait T` | `impl`、`derive` |
| `pure comptime trait T` | `comptime trait T` | `comptime impl`、`comptime derive` |
| 含 `^attrs.comptime_phase` 的普通 trait | 拆为普通 trait 和独立的 comptime trait | 各自检查完整实现 |

移除成员属性 `^attrs.comptime_phase`、其导入别名和底层键 `__flurry_comptime_phase`。原来仅在 trait 声明上表示“仅限编译期”的 `pure` 随之退出。函数签名上的 `pure` 继续表示纯度，原有 `pure comptime fn` 不改写。

需要分别回答三个问题。

1. **实现哪个定义？** trait 的声明种类决定实现、派生应采用的形式。用错形式在声明处报错。派生策略本身仍在编译期执行，生成的实现与手写实现接受相同检查。
2. **成员在哪个宇宙执行？** 由成员自身的 `fn` 或 `comptime fn` 决定。普通 trait 允许声明 `comptime fn`，由普通 `impl` 兑现。进入 `comptime trait` 或 `comptime impl` 不隐式添加函数修饰符。默认方法同理。
3. **实参在哪个宇宙取得？** 依据形参及调用规则。普通函数可以接收 `comptime` 参数。取得编译期输入不会改变函数体的执行宇宙。

例如 [`ImplicitPassing.pass`](../../../../library/builtin/protocols/implicit_passing.fl) 是普通 trait 中的编译期函数。[`Splice.splice`](../../../../library/builtin/protocols/staging.fl) 则接收编译期数据并产生运行时值。两者都保留普通实现。编译期方法的 `self` 仍按无指针的值引用语义工作。运行时的借用、可达性、资源与效应契约保持有效。只有满足[动态接口](../traits/dynamic-interfaces.md)要求的运行时入口才能进入虚表。

## 2. 成员查找由表达式上下文决定

以下两个用户定义没有命名上的联系，也无需注册为语言协议。

```flurry
struct Tag {}

trait Printed {
    fn code(self) -> u32;
}

comptime trait Describe {
    comptime fn code(self) -> u32;
}

impl Printed for Tag {
    fn code(self) -> u32 = 1u32;
}

comptime impl Describe for Tag {
    comptime fn code(self) -> u32 = 2u32;
}

fn read() -> u32 {
    let tag = Tag {}
    tag.code()
}

const recorded: u32 = comptime {
    let tag = Tag {}
    tag.code()
}
```

`read()` 返回 `1`，`recorded` 为 `2`。把 `Describe` 改名并同步修改显式引用，两个结果都保持不变。另一个包也可以提供同名成员，按通常的导入、可见性和歧义规则处理。

### 2.1 在哪里切换上下文

| 表达式位置 | 该处的上下文 |
|---|---|
| 普通函数体、编译期定义内部嵌套的普通函数体 | runtime |
| `comptime fn` 函数体、`const` 初始化器、`comptime { ... }` | comptime |
| 普通调用中要求编译期取得的实参 | 该实参为 comptime，其余位置遵循各自的参数规则 |
| runtime 中的 `inline if` | 选择条件为 comptime，被选中的分支保持 runtime |
| 编译期生成器的 `'(...)` 内部 | 按生成的 runtime 代码检查 |
| 引语内 `~<...>` 的代码值操作数 | 回到 comptime，拼入的代码在目标上下文检查 |

离开子表达式时恢复外层上下文。常量实参、等待类型推断、延迟实例化和优化器折叠都不能自行改变已经确定的来源。参见[编译期求值](../comptime/index.md)和[引语与阶段](../cmtt/quotation-and-stages.md)。

### 2.2 非限定成员调用

沿用[成员投影](../type/member-projection.md)的字段、固有方法和接收者适配顺序。在需要查找 trait 来源的位置，所有包遵循同一算法。

1. 从当前位置可见的声明和泛型能力出发。按原始定义身份去重，保留完整 trait 实参。经别名和重导出看到的同一实例只计一次。
2. **两种上下文都可以解析两类 trait。** runtime 先查普通 trait，再查 comptime trait。comptime 先查 comptime trait，再查普通 trait。只有确定首选组没有适用来源，也没有未决来源时，才查另一组。
3. 若尚有可能改变结果的未决候选，等待证据或报告无法求解。若有多个不同的适用来源，报告歧义并提示显式投影。不能跨定义比较实现精度，也不能按名称、导入顺序或包来源打破平局。
4. 唯一来源确定后锁定完整实例。签名、执行宇宙、契约或求值失败，直接报告该调用的错误。禁止更换来源重试。

这里的顺序只决定成员来源。沿用上面的 `Tag`，假设没有普通 trait 提供 `stamp`，runtime 调用仍能找到 `Stamp` 的实现。

```flurry
comptime trait Stamp {
    fn stamp(self) -> u32;
}

comptime impl Stamp for Tag {
    fn stamp(self) -> u32 = 3u32;
}

fn stamped() -> u32 {
    let tag = Tag {}
    tag.stamp()
}
```

`stamped()` 返回 `3`。如果把 `stamp` 的声明与实现都改为 `comptime fn`，查找仍能找到 `Stamp`，但不能据此将它作为运行时函数执行。反过来，comptime 上下文在首选组为空时也能找到普通 trait 的 `comptime fn`。

### 2.3 已指定的来源

显式 `.as(Trait)`、`T :- Trait`、父 trait 和具名关联项投影直接指定定义。泛型体以定义点的能力确定来源，实例化只在已确定的定义内选择实现。对上面的 `tag`，以下三种写法可以区分查找顺序与来源锁定。

| 表达式 | runtime 上下文 | comptime 上下文 |
|---|---|---|
| `tag.code()` | 优先选择 `Printed` | 优先选择 `Describe` |
| `tag.as(Printed).code()` | 调用 `Printed.code` | 拒绝执行运行时函数，不改选 `Describe` |
| `tag.as(Stamp).stamp()` | 调用 `Stamp.stamp`，返回 `3` | 拒绝执行运行时函数，即使 `Stamp` 是 comptime trait |

实现查询必须分开记录“当前表达式的执行宇宙”和“所选 trait 的声明种类”。例如 runtime 中的 `tag.stamp()` 要取得 `comptime impl Stamp for Tag` 的证据，再把 `stamp` 作为普通运行时函数实例化。若求解器把当前上下文直接用作 impl 种类过滤条件，第二组候选即使被发现也永远无法选中。

## 3. 语言协议的唯一特权来源

**编译器只能依据通过 `'builtin` 绑定得到的 builtin ID 赋予语言内置语义。** 允许六个内置包在集中绑定层建立绑定，是对绑定位置的限制。即使声明位于 `builtin` 包，也不能凭包身份、路径、导出名、`Comptime` 前缀、成员拼写或结构相似性获得语言特权。

| 语法 | runtime 下对应的公开协议 | comptime 下对应的公开协议 |
|---|---|---|
| `a == b` | `Eq` | `ComptimeEq` |
| `a + b` | `Add` | `ComptimeAdd` |
| 有限列表模式 `[a, b, ...rest]` | `ListPatternView` | `ComptimeListPatternView` |
| 自定义后缀字面量 `42px` | `LiteralInto` | `ComptimeLiteralInto` |

表中列出库的公开名称。语法和当前上下文直接决定需要哪个 builtin ID。由该 ID 取得相应绑定及其定义身份，再按完整协议实参选择实现。每种入口独立绑定，缺少所需绑定或实现时应明确诊断。无需从运行时定义推导编译期对偶。对仅有一个入口的协议也适用同一身份规则。

用户可以自行定义 `Eq` 和 `ComptimeEq`，也可以调用它们的 `eq`。这些定义不会接管 `==`。同样，改变公开绑定的名称或经其他模块重导出不会改变内置语义。查询缓存使用的编译期相等和散列也必须绑定到各自的 ID，不能替代 PTC 的逻辑相等。

[开放的 `'intrinsic` 标签](../pipeline-projection/intrinsics.md)按实际枚举变体的声明身份交给目标 pipeline。普通声明不会因此取得语言内置语义。[0426](../../../../issues/0426-neo-intrinsics-inherit-builtin-privileges-and-dispatch/README.md) 单独处理这条路径。

## 4. 拆分实现关系

旧规则先在同一 trait 内比较两相的实现精度，再检查胜者是否提供所需的一相。拆分后，[一致性检查](../traits/coherence.md)在每个独立定义内进行。保留孤儿规则、规范化实现头、结构精度、同精度重叠检查、`final` 和具名实现挂载规则。删除跨相互补合并、共享关联项一致性和胜者缺相检查。

[0025 的特化案例](../../../../issues/0025-two-phase-trait-coherence-and-closure-impl.md) 展示了可观察的变化。假设普通 trait 对任意 `T` 有通配实现，对 `i32` 另有特化。独立的 comptime trait 只有通配实现。

| 查询 | 拆分后的结果 |
|---|---|
| 普通 trait 对 `i32` 的实现 | 选择普通特化 |
| comptime trait 对 `i32` 的实现 | 选择该定义内的通配实现，普通特化不参与竞争 |
| 移除编译期通配实现后显式要求原 comptime trait | 缺少实现，普通特化不能提供证据 |

同名关联项可以有不同结果。需要两套能力的算法应显式约束两个定义，并在使用处表达算法真正需要的关系。检查父 trait 时也按声明中写出的身份求证。

### 可失败变参收集

将[现有收集协议](../../../../library/builtin/protocols/ops.fl)按实际数据流拆分。以下是两个协议的成员契约，省略语言协议与 builtin ID 的绑定层。

```flurry
pub trait TryVariadicCollector {
    assoc Tmp: pure comptime fn(Type) -> Type = |_s: Type| -> Type { void }
    assoc Err: Type;

    fn try_variadic_init() -> Tmp(S) where S;
    fn try_variadic_collect(tmp: *Tmp(S), args: S) -> &args !Err Self where S;
}

pub comptime trait ComptimeTryVariadicCollector {
    assoc Err: Type;

    comptime fn try_variadic_collect(args: S) -> !Err Self where S;
}
```

runtime 负责初始化临时存储、借用和结果可达性。comptime 直接从参数包构造值。每条路径从自己选中的实现投影 `Err`，分别处理错误行。只支持其中一条路径的类型只需提供对应实现。两边均保留实参的源码顺序与求值次数。

## 5. 库迁移清单

直接迁移现有 `pure comptime trait`，保留其名字、成员签名、完整参数和导出路径，包括没有 `Comptime` 前缀的 `Parse`、`ToTokens`。保留函数上的纯度标记。

下表覆盖当前 [模式视图](../../../../library/builtin/protocols/patterns.fl)、[收集器](../../../../library/builtin/protocols/ops.fl)和[字面量](../../../../library/builtin/protocols/conversion.fl)中的 11 个混合协议。移入独立定义后，去掉仅用于避重名的 `comptime_`、`_comptime` 和关联项的 `Comptime` 后缀。对偶命名是库约定，用户定义不要求成对出现。

| 保留的普通 trait | 编译期目标 | 编译期成员 |
|---|---|---|
| `ListPatternView` | `ComptimeListPatternView` | `Element`, `Rest`, `list_pattern_view_get_len`, `list_pattern_view_get_element`, `list_pattern_view_rest` |
| `ListPatternViewEndless` | `ComptimeListPatternViewEndless` | `Element`, `Rest`, `list_pattern_view_get_element`, `list_pattern_view_rest` |
| `RangePatternView` | `ComptimeRangePatternView` | `Bound`, `range_pattern_view_contains` |
| `ConcatPatternView` | `ComptimeConcatPatternView` | `Part`, `Rest`, `concat_pattern_view_strip_prefix`, `concat_pattern_view_strip_suffix` |
| `MapPatternView` | `ComptimeMapPatternView` | `FieldType`, `map_pattern_view_get` |
| `StructPatternView` | `ComptimeStructPatternView` | `FieldType`, `struct_pattern_view_get` |
| `VariantPatternView` | `ComptimeVariantPatternView` | `Tag`, `View`, `variant_pattern_view_tag`, `variant_pattern_view_payload` |
| `VariadicCollector` | `ComptimeVariadicCollector` | `variadic_collect` |
| `ExtendedVariadicCollector` | `ComptimeExtendedVariadicCollector` | `extended_variadic_collect` |
| `TryVariadicCollector` | `ComptimeTryVariadicCollector` | `Err`, `try_variadic_collect` |
| `LiteralInto` | `ComptimeLiteralInto` | `literal_into` |

- 复用已有的 [`meta.ComptimeListPatternView`](../../../../library/meta/data/patterns.fl)。同一声明经多个 prelude 导出时保持同一身份。连同各视图迁移 `Stable*PatternView` 的父约束、实现和稳定性承诺。只有满足原有观察稳定性条件时才能共享匹配结果。
- 同步迁移 `str`、`meta.List`、`meta.Map`、`meta.Object`、`std.path.Path` 的相关实现和调用方。分别保留运行时借用与编译期值引用。检查内置数值字面量和 [Silver Layout](../../../../packages/silver_layout/src/geometry.fl) 的 `px`、`pct` 后缀。
- 用户定义须按契约拆分。[Measure](../../../../tests/grand_challenge/gc_ds_persistent/src/ds_17/measure.fl) 的运行时逐项合并和编译期整体折叠可以保留各自的方法名。更新泛型约束、投影、默认成员、派生目标、元编程生成器与公开导出，避免全局字符串替换。

## 6. 编译器迁移顺序

以下步骤描述实施依赖。Stage-0 和自举 Neo 需要在同一套 sysroot 上完成交接。

1. **先建立独立身份。** 接入 `comptime trait` 的解析、格式化、HIR、签名、反射和 [TraitBuilder](../../../../library/meta/definitions/traits.fl)。分别保存 trait 种类、函数执行宇宙及形参阶段。为语言协议建立经 `'builtin` 验证的绑定，验证缺失、冲突和契约不符的诊断。先让引导编译器能读取迁移后的库。
2. **按协议切换公开接口和消费者。** 同步迁移 impl、derive、prelude、语法降码和实际用户。旧入口只在迁移期间供尚未切换的消费者使用，禁止按名称猜测新入口。覆盖运算符、模式、变参、字面量以及资源和效应协议。保留普通方法查找独立于语言协议注册的路径。
3. **收紧实现查询。** 删除 Neo [按前缀和包名注册](../../../../compiler-neo/elab/src/ingest.fl)、[跨定义追加候选](../../../../compiler-neo/resolution/src/overlay.fl)和[互补合并](../../../../compiler-neo/resolution/src/two_phase.fl)。查询、延迟求解和最终证据必须指向同一 trait 实例。[成员探测](../../../../compiler-neo/elab/src/expr_methods.fl)须区分无匹配和约束未决。[非限定查找](../../../../compiler-neo/elab/src/expr_methods.fl#L617)须补齐 runtime 的第二组候选，延迟查找与直接查找采用相同顺序。同步清理 [Stage-0](../../../../compiler/fcu_tyres/src/impl_select.rs) 的对应逻辑。
4. **切换持久化格式并收尾。** 跨包镜像重映射普通声明身份，保留 builtin ID 和成员签名。更新相关版本及缓存依赖，拒绝把旧的双相记录解释成新的独立实现。清理旧语法、阶段属性及其导出、旧成员名回退、过期测试与开发指南。同步修订[全局语法](../../../../docs/grammar/syntax)、双语规范及示例。

### 仍需落实的表示

- 协议必须通过 `'builtin` 取得身份。具体如何把源码中的 trait 契约与该 ID 绑定，仍需确定声明表示，并覆盖重导出、挂载和冲突诊断。上表的名字不构成注册表。
- [现行语法](../../../../docs/grammar/syntax)把 `unsafe` 与 `pure comptime` 列为互斥选择。迁移原有 `comptime unsafe impl` 时须保留安全义务。独立编译期标记 trait 的修饰符组合仍需定稿。

## 7. 验收条件

| 场景 | 应观察到的行为 |
|---|---|
| 两个无命名关联的用户 trait | 第 2 节示例在普通包可用，互换定义顺序、改名、改用别名均不改变结果 |
| 嵌套上下文 | 同一接收者在 runtime、局部 `const`、引语、拼接操作数及返回外层后逐次选择正确来源 |
| 双向查找 | `stamped()` 返回 `3`。comptime 可调用普通 trait 的 `comptime fn`。两种方向都用首选组存在但调用失败的反例验证不重选 |
| 同名与未决 | 两个合法 comptime 来源报歧义，显式限定可消歧。未决来源阻止提前选择，证据补齐后可恢复。已锁定调用失败不重选 |
| 显式投影与泛型 | 显式普通 trait 不会被同名编译期实现替换。具体类型新增其他实现不改变已检查的泛型调用来源 |
| 成员宇宙 | 普通 `impl` 的 `comptime fn` 可在编译期调用。普通函数收到常量也不能因此在编译期执行。错用 impl 或 derive 形式应拒绝 |
| 独立一致性 | 第 4 节的特化和不同 `Err` 均成立。同一 trait 内的同精度重叠仍被拒绝 |
| 协议身份 | 同名、同结构或位于内置包的普通声明都不取得协议特权。真实绑定改名、重导出、镜像往返后保持原 ID。缺失绑定不能靠同名声明补齐 |
| 真实 sysroot | 通过公开接口验证两种上下文的运算、列表及拼接匹配、收集、字面量和错误行。检查实参求值次数、清理、接收者写回以及稳定性证明 |

这些是迁移验收要求。通过源码核对发现的 Neo 风险仍需用上述场景在实际编译器上复现。
