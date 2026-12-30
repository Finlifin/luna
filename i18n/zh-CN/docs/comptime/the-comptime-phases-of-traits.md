# 独立的 comptime trait

[English](../../../../docs/comptime/the-comptime-phases-of-traits.md) · 简体中文

trait 声明决定哪些实现能兑现约束，方法签名决定执行阶段，表达式上下文决定未限定成员查找的起点。

## 声明与契约

```text
trait_def -> comptime? unsafe? trait id (:- expr)? clauses? { (assoc_decl | definition | statement)* }
```

| 声明 | 实现 | 派生请求 |
|---|---|---|
| `trait T` | `impl T` | `derive T` |
| `unsafe trait T` | `unsafe impl T` | `unsafe derive T` |
| `comptime trait T` | `comptime impl T` | `comptime derive T` |
| `comptime unsafe trait T` | `comptime unsafe impl T` | `comptime unsafe derive T` |

在实现或派生处检查声明种类，包括具名实现和生成的实现。计入默认成员后，实现必须兑现完整契约。`unsafe` 修饰说明实现者承担的义务。每个方法分别规定调用安全性、[纯度](purity-and-normal-form.md)、执行阶段和参数阶段。派生策略始终在编译期执行。

- 任一类 trait 内的 `fn` 都在运行时执行，可包含单独的 `comptime` 形参。只有符合条件的运行时入口才能进入[动态接口](../traits/dynamic-interfaces.md)。
- 任一类 trait 内的 `comptime fn` 都在编译期执行，`self` 使用值引用语义。编译期没有指针。默认实现与覆盖方法遵循相同规则。
- 因此普通 `impl` 可以提供编译期函数 `ImplicitPassing.pass`。普通接口的 `Splice.splice` 则接收编译期数据，交付运行时值。

## 成员查找

```flurry
struct Tag {}

trait Printed {
    fn code(self) -> u32;
}

comptime trait Describe {
    comptime fn code(self) -> u32;
    fn stamp(self) -> u32;
}

impl Printed for Tag {
    fn code(self) -> u32 = 1u32;
}

comptime impl Describe for Tag {
    comptime fn code(self) -> u32 = 2u32;
    fn stamp(self) -> u32 = 3u32;
}

fn read() -> u32 {
    let tag = Tag {}
    tag.code()
}

const recorded: u32 = comptime {
    let tag = Tag {}
    tag.code()
}

fn stamped() -> u32 {
    let tag = Tag {}
    tag.stamp()
}
```

`read()` 返回 1，常量为 2。`stamped()` 中没有普通 trait 提供该方法，查找转入 `Describe`，选取它的 `comptime impl`，调用其中的运行时函数，得到 3。若在常量中改写为 `tag.as(Printed).code()`，显式选中的方法要求运行时执行，因而报错。

### 表达式上下文

| 位置 | 查找上下文 |
|---|---|
| 普通函数体，包括嵌套在生成器内的普通函数 | 运行时 |
| `comptime fn`、`const` 初始化式、`comptime { ... }` | 编译期 |
| 要求编译期取得的实参 | 仅该操作数进入编译期 |
| 运行时代码中的 `inline if` | 编译期选择条件，运行时检查选中的分支 |
| 运行时代码引用 `'(...)` | 引用内部按运行时检查 |
| 接入 `~<...>` | 编译期取得操作数，插入的代码按目的上下文检查 |

离开时恢复外层上下文。常量折叠、挂起和延迟实例化都保留已确定的来源。

### 选择来源

1. 字段、固有方法与接收者适配遵循[成员投影](../type/member-projection.md)的顺序。进入 trait 查找时，收集可见声明和泛型能力。按完整实例合并别名和再导出，保留所有 trait 实参。
2. 运行时先查普通 trait，再查 comptime trait。编译期顺序相反。仅在第一组既无适用来源也无未决来源时进入第二组，查找结果依赖这条缺失证据。
3. 若未决候选可能改变结果，等待证据或报告未解决的义务。同组内多个不同来源适用就构成歧义，可用显式投影消歧。结构精度只在确定了同一接口定义后用于实现排序。
4. 锁定唯一来源及其实参，随后检查签名、执行阶段、安全性、纯度与求值。此时的失败在调用点报错，禁止改选。延迟查找遵循相同算法。

显式 `.as(Trait)`、约束 `T :- Trait`、父接口和具名关联投影直接指定定义。泛型主体在定义处根据能力确定来源，替换时在该来源内选择实现。可见定义不变时，接口改名或导入顺序变化不影响结果。

## 一致性与投影

每个定义独立维护[实现集合](../traits/coherence.md)。孤儿检查、挂载、归一化实现头重叠、结构精度和 `final` 各自处理。普通接口的 `i32` 特化可以和另一 comptime 接口的泛化实现共存。后者仍可兑现 `i32` 的 comptime 接口约束，移除后该约束即无实现。

不同定义的同名关联项可以不同。需要两者时，应分别约束两个接口并明确所需关系。查询与包镜像须保留完整实例、方法签名和声明身份，拒绝或重建不兼容的镜像。

## 语言协议

语法按当前上下文选取协议的 builtin ID。每个 ID 通过受控的 `'builtin` 绑定独立建立。注册时检查唯一性、声明种类和签名。缺少绑定或实现均报错。导出路径、包名和 `Comptime` 前缀不赋予特权。普通成员调用仍遵循前述查找规则。

| 操作 | 运行时协议 | 编译期协议 |
|---|---|---|
| `a == b` | `Eq` | `ComptimeEq` |
| `a + b` | `Add` | `ComptimeAdd` |
| 有限列表模式 | `ListPatternView` | `ComptimeListPatternView` |
| 无限列表模式 | `ListPatternViewEndless` | `ComptimeListPatternViewEndless` |
| 范围模式 | `RangePatternView` | `ComptimeRangePatternView` |
| 拼接模式 | `ConcatPatternView` | `ComptimeConcatPatternView` |
| 映射模式 | `MapPatternView` | `ComptimeMapPatternView` |
| 结构体模式 | `StructPatternView` | `ComptimeStructPatternView` |
| 变体模式 | `VariantPatternView` | `ComptimeVariantPatternView` |
| 位置变参收集 | `VariadicCollector` | `ComptimeVariadicCollector` |
| 扩展变参收集 | `ExtendedVariadicCollector` | `ComptimeExtendedVariadicCollector` |
| 自定义字面量 | `LiteralInto` | `ComptimeLiteralInto` |
| 可失败变参收集 | `TryVariadicCollector` | `ComptimeTryVariadicCollector` |

运行时收集器初始化临时存储并跟踪借用，编译期协议直接从实参包构造结果。各自投影自己的 `Err`，保持实参求值顺序和次数。查询探测按[复用规则](purity-and-normal-form.md)使用已绑定的编译期相等与哈希协议。PTC 保留独立的逻辑相等语义。
