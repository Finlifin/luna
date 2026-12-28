# 源码准备、解析与 HIR

**语言：** [English](../../../../docs/compilation/syntax-and-hir.md) · 简体中文

## Intro

解析阶段的首要任务，是在尚未进入类型推导之前就无歧义地确定每一段源程序的语法范围。例如，`if` 条件之后紧跟的花括号 `{ ... }` 究竟属于条件表达式里的后缀扩展应用（如结构体字面量或扩展调用），还是标志着 `if` 语句主体的开始，将直接决定整段代码被解析为何种语法树与何种控制流结构。

当程序进一步降低（lowering）到 **HIR（High-Level Intermediate Representation，高级中间表示）** 时，这些语法边界已经彻底消除歧义；同时，像取类型（`value'type`）、取位视图（`value'bitvec`）、取目标指令标签（`tag'intrinsic`）等操作也全部落定为各自专用的语义节点种类。后续的 elaboration、类型检查、模式分析和代码生成无需再回头从原始字符串拼写或模糊的后缀形态中猜测它们的含义。

---

## 语法

```text
attribute -> ^expr
multi_element -> base_element
    | ^expr multi_element
parenthesized_expr -> (expr)
parenthesized_pattern -> (pattern)
extended_application -> expr { (property | expr)* }
extended_application_pattern -> pattern { (property_pattern | pattern)* }
take_view -> expr ' id
```

关于上述产生式，需要注意以下语法元记号边界：

- **`multi_element` 与 `base_element`** 是本章为说明语法列表解析而引入的元记号（metanotation）：`base_element` 代表当前具体语法列表位置所允许的基础元素（例如实参列表中的 `argument`、结构体定义中的字段项、枚举体中的变体项等）。它们不是新增的源语言关键字或独立语法构造。
- 并非任意包含重复 token 的原始序列都自动构成 `multi_element` 列表；某个位置是否允许前缀属性链以及使用何种分隔符，完全由[全局语法](../../../../docs/grammar/syntax)中该具体列表产生式规定。
- `parenthesized_expr` 与 `parenthesized_pattern` 提供封闭的内部语法边界，用于隔断外层构造对花括号后缀的限制；而 `take_view` 则以单引号 `'` 将左侧目标表达式与右侧视图标识符连接起来。

---

## 正式定义

### 输入准备

在词法分析与语法解析启动之前，编译器必须先依据工程构建拓扑与包依赖图确定本次编译的权威输入集合：

1. **输入集合确定性**：源码文件列表、包构建实例（包含具体的 `build.mode`、目标平台配置与特性参数）以及前置构造宏均由工程依赖图先行确定。
2. **生成文本显式纳入**：由构建脚本或前置工具生成的源码文本，必须通过工程构建契约显式纳入目标包的源码集合后，才能参与模块发现、名称解析与类型检查；磁盘上偶然存在的未登记文件不得被隐式吸纳。
3. **脚本作用域隔离**：构造宏脚本或构建脚本执行过程中创建的局部绑定、临时变量与辅助定义，绝不会自动渗透进消费该产物的模块词法作用域中。
4. **声明身份保真**：静态容器（无子句的 `mod`、`struct`、`enum`、`union`）与模块导入关系严格遵循[代码组织](../code-organization/index.md)的规范。若两条不同路径（例如通过重导出与原始路径）指向同一个声明，编译器必须保留并归一为同一声明身份；反之，同名但来自不同声明源的两个实体，绝不能因为文件扫描或目录遍历顺序的巧合而被合并。

### 列表元素上的属性

在所有按 `multi` 规则组织的语法列表中，每一个独立元素之前都可以附着任意深度的嵌套属性前缀链：

1. **无固定深度上限与逐元素附着**：前缀链的层数没有语言层面的硬编码语法上限；每一层 `^expr` 均修饰紧随其后的单个元素，而不是把整条属性链错误附着到外层整个列表上。当列表元素内部再次包含嵌套列表（例如函数实参中嵌套结构体字段或子调用实参）时，内层列表独立适用同样的 `multi_element` 规则。
2. **不扩散到任意内部操作数**：支持列表元素属性链，并不意味着在任意二元运算、一元运算或成员访问的内部操作数位置都新增了属性前缀语法。每个位置允许出现什么基础元素、元素之间使用逗号还是分号分隔，仍然严格受该位置的文法约束。
3. **从内到外应用与目标校验分离**：当同一元素上叠加多层属性前缀时，属性合并的先后顺序与同名键覆盖规则完全遵循[属性系统](../comptime/attribute.md)——**从内到外依次应用**（因此更靠外层的属性键覆盖更靠内层的同名键）。需要区分的是：语法上合法接收了一个属性前缀，并不意味着任意属性键在任意目标上都具有语义效力；具体属性消费者仍须在语义检查阶段核验附着目标的种类与键值合法性。

### 表达式与模式的外层边界

Flurry 允许使用花括号书写扩展应用表达式（`extended_application`，如结构体构造 `Flag { enabled: true }`）与扩展应用模式（`extended_application_pattern`，如枚举结构体变体模式 `.data { value: _ }`），同时也使用花括号引导 `if`、`while`、`for`、`when` 等控制流语句的主体块。为彻底消除二义性，解析器实施严格的外层边界传播规则：

1. **禁止抢占外层主体花括号**：当外层构造正在解析条件或头部表达式，且语法期待紧随其后的 `{` 作为该外层构造的主体块起始符时，当前层表达式解析必须抑制后缀 `extended_application`，不得把属于外层主体的 `{` 抢走并拼成扩展应用。
2. **向内嵌模式同步传播限制**：上述“禁止消费外层花括号”的上下文限制，必须同步传递给嵌入在条件表达式中的未封闭模式位置（最典型的是 `expr matches pattern` 中的 `pattern`）。否则，即使表达式本身停止消费后缀 `{`，其右侧的 `pattern` 仍可能把 `if` 语句的主体花括号误解析为 `extended_application_pattern`，导致严重语法错位。
3. **封闭范围重置边界与元组区分**：一旦进入圆括号 `( ... )`、方括号 `[ ... ]` 或其他已经由配对定界符封闭的内部语法范围，外层对花括号的抑制限制即在内部局部解除，允许在括号内完整书写结构体字面量、扩展调用或结构体变体模式；离开该封闭范围后立即恢复外层限制。在模式位置中，`(pattern)` 仅用于分组划定模式范围，单元素元组仍需借助逗号区分，两者绝不是同一语法形式（详见[模式匹配优先级与括号](../control-flow/pattern-matching/index.md#模式优先级与括号)）。

| 解析上下文 | 当前层是否允许后缀 `{ ... }` | 内部 `( ... )` 中是否允许 `{ ... }` | 典型构造 |
|---|---|---|---|
| 普通语句/表达式位置 | 允许 | 允许 | `let x = Flag { enabled: true };` |
| `if` / `while` 条件顶层 | **禁止**（花括号归外层块） | 允许 | `if (Flag { enabled: true }).enabled { ... }` |
| `if expr matches pat` 中未加括号的 `pat` | **禁止**（限制由 `matches` 透传） | 允许 | `if (msg matches .data { value: _ }) { ... }` |
| 函数调用实参 `(arg1, arg2)` 内部 | 允许（已被 `(...)` 封闭） | 允许 | `submit(Flag { enabled: true })` |

### Take view

`expr ' id`（`take_view`）是 Flurry 统一的视图与元操作后缀语法，其解析与 HIR 降级遵循四项核心边界：

1. **按视图名固定操作种类**：`take_view` 的操作种类由右侧视图名 `id` 确定（如 `'type`、`'bitvec`、`'intrinsic`、`'attribute` 等），而该操作是否合法、接受何种阶段或安全等级的输入，则由对应专题机制规定。
2. **取视图不等于越权读取**：取一个表达式的类型视图（`value'type`）只观察其静态类型描述，绝不触发对该表达式 runtime 内容的求值或内存读取；同样，取得某种视图也不自动授予原本不具备的可变写入、unsafe 访问或生命周期延长许可。
3. **HIR 确立种类与延迟求值正交**：在 AST 降级到 HIR 阶段即把 `take_view` 映射为专用的 HIR 节点种类，是为了确立其语义分类并阻断与普通成员查找的混淆；这并不意味着在进入 HIR 时就已经完成了该视图的计算或确定了所有关联类型。
4. **保留 Intrinsic 的直接 `.as(...)` 邻接契约**：当 `tag'intrinsic(...)` 紧接 `.as(OutputType)` 出现时，它构成带显式输出类型的 intrinsic 调用（详见[Intrinsic 与输出类型](../pipeline-projection/intrinsics.md)）。HIR 降级必须保留这一直接邻接关系，绝不能把 `.as(OutputType)` 误降级为“先产出 `void`，再对 `void` 做普通类型转换”。

---

## 常见示例

### 每个实参元素可以有自己的属性链

```flurry
use std.prelude.*;

fn keep_flag(value: bool) -> bool {
    value
}

test argument_attr_chain {
    let result = keep_flag(
        ^{ some_attr: 1 }
        ^{ some_attr: 2 }
        true,
    );
    println("{}", result);
}
```

上例中的 `some_attr` 是用于演示属性附着顺序的自定义元数据键，本身不引入额外的运行时行为。两层属性前缀均附着在实参元素 `true` 上；按从内到外应用的合并规则，内层 `^{ some_attr: 2 }` 先附着，外层 `^{ some_attr: 1 }` 后附着并覆盖同名键，因此最终该实参上观察到的 `some_attr` 值为 `1`。程序运行仍输出 `true`——属性链既不会附着到整个实参列表，也不会导致 `true` 被求值两次。

### 嵌套列表中的属性链互不干扰

```flurry
struct Entry {
    ^{ tag: "id" }
    id: u32,
    ^{ tag: "weight" }
    weight: u32,
}

fn make_entry() -> Entry {
    Entry {
        ^{ trace: 1 }
        id: 7u32,
        ^{ trace: 2 }
        weight: 9u32,
    }
}
```

在 `Entry` 的字段声明列表与字段初始化列表中，每个元素前的属性前缀链各自严格限定于紧随其后的单个字段声明或单个属性初始化项，不会跨越逗号污染相邻字段。

### 条件的花括号属于 `if`

```flurry
struct Flag {
    enabled: bool,
}

fn classify(enabled: bool) -> u32 {
    if enabled {
        1u32
    } else {
        0u32
    }
}

fn from_object() -> u32 {
    if (Flag { enabled: true }).enabled {
        1u32
    } else {
        0u32
    }
}
```

在 `classify` 中，`enabled` 位于 `if` 条件顶层，因此紧随其后的 `{` 必须作为 `if` 语句主体的起始，而不能将 `enabled { 1u32 }` 误解析为扩展应用。在 `from_object` 中，`Flag { enabled: true }` 被圆括号封闭，括号内解除外层花括号限制以允许结构体构造，括号外的 `.enabled` 再次回到条件顶层，从而使最终的 `{ 1u32 }` 无歧义地成为 `if` 主体。

### 模式同样需要外层边界传播

```flurry
enum Message {
    data { value: u32 },
    empty,
}

fn is_empty(message: Message) -> bool {
    if message matches .empty {
        true
    } else {
        false
    }
}

fn has_data(message: Message) -> bool {
    if (message matches .data { value: _ }) {
        true
    } else {
        false
    }
}
```

在 `is_empty` 中，外层 `if` 的花括号边界通过 `matches` 透传到右侧模式 `.empty`，因此 `{ true }` 明确归属 `if` 主体，而不会被 `.empty` 抢占为结构体变体模式。在 `has_data` 中，圆括号封闭了整个 `message matches .data { value: _ }`，于是内层 `{ value: _ }` 明确属于 `.data` 变体模式，外层 `{ true }` 则明确属于 `if` 主体。

### 拒绝例：条件顶层未加括号的扩展应用模式引起语法歧义

```flurry
-- 拒绝例：if 条件顶层禁止未加括号的扩展应用模式，{ value: _ } 会被当作 if 主体而报错
fn invalid_unparenthesized_pattern(message: Message) -> bool {
    if message matches .data { value: _ } {
        true
    } else {
        false
    }
}
```

由于 `if` 条件顶层的边界限制透传到了 `matches` 右侧的模式，解析器在 `.data` 之后停止模式解析并将第一个 `{ value: _ }` 识别为 `if` 的主体块，随后紧接的 `{ true }` 会直接触发语法错误。修正方式即如 `has_data` 所示，用圆括号显式封闭该模式匹配表达式。

### `while` 条件与单元素元组模式的边界分辨

外层花括号边界不仅作用于 `if`，同样作用于 `while` 等以块为主体的控制流构造；同时，在模式位置中必须严格区分括号分组 `(pattern)` 与单元素元组模式 `(pattern,)`：

```flurry
struct Counter {
    limit: u32,
}

fn count_down(start: u32) -> u32 {
    var n = start;
    while n > 0u32 {
        n -= 1u32;
    }
    n
}

fn check_wrapped(limit_reached: bool) -> bool {
    var active = limit_reached;
    while (Counter { limit: 1u32 }).limit > 0u32 and active {
        active = false;
    }
    active
}

fn unpack_single(pair: (u32,)) -> u32 {
    pair match {
        (v,) => v,
    }
}

fn unpack_grouped(value: u32) -> u32 {
    value match {
        (v) => v,
    }
}
```

在 `check_wrapped` 中，`Counter { limit: 1u32 }` 位于圆括号封闭范围内，因此花括号明确归属结构体构造，而 `and active` 之后的 `{` 明确开启 `while` 循环体。在 `unpack_single` 与 `unpack_grouped` 中，逗号决定了 `(v,)` 匹配单元素元组 `(u32,)`，而无逗号的 `(v)` 仅作模式分组，匹配普通 `u32`。

### Take view 的操作可以组合且保留独立身份

```flurry
pure comptime fn ValueType(quote value: Any) -> Type {
    value'type
}

pure comptime fn BitVecOfValueType(quote value: Any) -> Type {
    value'bitvec'type
}
```

`value'type` 仅观察输入表达式的类型描述，不触发对 `value` 运行时数据的读取；组合写法 `value'bitvec'type` 按从左到右结合为 `(value'bitvec)'type`。进入 HIR 时，编译器必须把 `'bitvec` 与 `'type` 分别降级为各自的专用视图节点，绝不能把 `type` 或 `bitvec` 混同为普通结构体字段或方法名进行常规成员查找。

### Intrinsic 视图与直接 `.as(T)` 的邻接保留

```flurry
-- 演示 tag'intrinsic(...) 与紧邻 .as(T) 在 HIR 中的直接邻接关系
^intrinsic_enum
enum DemoOp {
    read_cycle,
    fence_all,
}

unsafe fn read_timestamp() -> u64 {
    DemoOp.read_cycle'intrinsic().as(u64)
}

unsafe fn emit_fence() {
    DemoOp.fence_all'intrinsic();
}
```

在 `read_timestamp` 中，`DemoOp.read_cycle'intrinsic()` 紧接 `.as(u64)`，HIR 降级必须保留这一直接邻接关系，将其识别为输出类型为 `u64` 的 intrinsic 调用，而不能先把它当成返回 `void` 的表达式再对 `void` 附加一次普通类型转换；而在 `emit_fence` 中省略 `.as(...)` 时，该 intrinsic 调用按规则默认交付 `void` 类型。

### 拒绝例：非法属性附着位置与未知视图名

```flurry
-- 拒绝例 1：普通二元运算内部操作数不是 multi_element 列表，不允许任意插入属性前缀
fn invalid_operand_attr(a: i32, b: i32) -> i32 {
    a + ^{ some_attr: 1 } b
}

-- 拒绝例 2：未定义的视图名称必须在 HIR 分派阶段报错，不能静默回退为普通字段访问
pure comptime fn InvalidView(quote value: Any) -> Type {
    value'nonexistent_view
}
```

拒绝例 1 说明属性前缀链严格受制于文法中按 `multi` 规则定义的列表位置，不会污染普通算术表达式的操作数解析；拒绝例 2 说明 `take_view` 在 AST 到 HIR 降级期间依据官方视图操作表封闭分派，任何未登记的视图名称都会立即触发明确的语义/解析错误，绝不降级成常规成员查询。

### 属性前缀链在枚举变体与函数形参中的从内到外合并

```flurry
enum PacketKind {
    ^{ code: 10, label: "base" }
    ^{ code: 20 }
    control,
    ^{ code: 30 }
    payload { size: u32 },
}

fn handle_packet(
    ^{ role: "primary" }
    ^{ role: "inner" }
    kind: PacketKind,
) -> bool {
    kind matches .control
}
```

在 `PacketKind.control` 变体上，内层属性 `^{ code: 20 }` 先附着，外层属性 `^{ code: 10, label: "base" }` 后附着并覆盖 `code` 键（最终观察到 `code = 10` 且 `label = "base"`）；在 `handle_packet` 的形参 `kind` 上，外层 `role: "primary"` 同样覆盖内层 `role: "inner"`。两条属性链各自只作用于紧随其后的单个变体或单个形参，绝不跨越逗号外溢到相邻元素。

---

## 与 Rust / Zig / C / C++ 的关键差异

- **Rust**：`rustc` 同样在 AST 之后引入 HIR（参见 [Rust HIR](https://rustc-dev-guide.rust-lang.org/hir.html)）作为语义分析的主要载体，并支持在项与部分元素上书写属性（`#[...]`）。Flurry 的 HIR 同样不要求与表面 AST 节点一一对应，但进一步规定所有已定义的 `take_view` 必须在 HIR 层按操作种类彻底分派为专用节点，并规定了通过 `matches` 向模式传播的外层花括号边界。
- **GCC / C / C++**：GCC 使用 GENERIC（参见 [GCC GENERIC](https://gcc.gnu.org/onlinedocs/gccint/GENERIC.html)）为多前端提供独立于表面文法的公共树表示；C++ 的 `[[...]]` 与 C 的编译器扩展属性提供了附加元数据的机制。Flurry 的属性则是普通一等表达式求值得到的 `meta.Object`，支持任意深度的逐元素前缀链与从内到外的键合并规则。
- **Zig**：Zig 借助内建函数（`@TypeOf`、`@bitCast` 等）与 `comptime` 结构表达类型观察、布局控制和元操作，而不采用统一的后缀 `take_view` 与对象属性链模型。

Flurry 的 `meta.Object` 属性链与上述语言属性机制的完整语义差异，参见[属性系统对照](../comptime/attribute.md#与-rust--zig--c--c-的关键差异)。

---

## 运行时实现设计引导

语法分组、外层边界裁决与属性附着规则均在前端彻底消化，**它们本身绝不会在目标程序中生成额外的运行时函数调用、对象分配或间接跳转**。运行时代码仅执行解析完毕后确立的控制流路径，并按属性消费者（例如布局引擎、调用约定或目标管线）已经兑现的物理表示运行。

同样地，HIR 为每一种 `take_view` 建立专用语义节点，并不意味着每一种视图在机器码中都对应一条专用指令：

- `'type`、`'attribute` 等纯编译期观察视图仅参与编译期类型计算与元信息查询，在进入最终机器码前完全消解；
- `'bitvec`、`'intrinsic` 等操作则由对应的代数合成、位操作降码或目标管线后端严格依照其语义契约生成高效的本地或设备指令。

---

## 编译器实现引导

### 列表解析与外层边界上下文

解析器应显式维护语法边界标志，并以迭代方式收集前缀属性链，避免将源码中的属性链深度直接映射为宿主递归调用栈深度：

```text
parse_multi_element(context):
    prefixes = []
    while current_token == '^':
        attr_expr = parse_attribute_expr(context)
        prefixes.push(attr_expr)
    element = parse_base_element(context)
    check_element_separator(element, context)
    return wrap_from_inner_to_outer(prefixes, element)

parse_condition_before_block():
    parse_expression(stop_before_outer_block = true)
    -- stop_before_outer_block propagates into unclosed pattern positions (e.g., `matches`)
    -- entering `( ... )`, `[ ... ]`, or call argument lists resets the flag locally
    parse_outer_block()
```

实现这一过程须守住三项边界：

1. **属性表达式与目标元素隔离**：解析 `^expr` 时必须有明确的后缀终止边界，防止读取属性值的逻辑把紧随其后的目标声明关键字或实参标识符误吞为属性表达式的后缀调用。
2. **上下文栈成对压栈与恢复**：进入括号、方括号或调用实参等封闭范围时建立局部解禁上下文，离开封闭范围时无条件恢复外层 `stop_before_outer_block` 标志。
3. **迭代收集与资源预算报错**：迭代收集属性链可以避免恶意超长属性链引发编译器栈溢出；若超出配置的分析资源预算，必须明确报告资源耗尽错误，严禁静默截断前缀链后宣称解析成功。

### 专用 HIR 节点分派表

AST 到 HIR 的降级过程必须依据 `take_view` 操作表，将每一种已定义视图直接构造为专用 HIR 节点，并携带操作数与精确源码来源，而不得保留为通用字符串投影节点：

| AST 形态 | 专用 HIR 形态（内部表示示意） | 语义归属与后续消费方 |
|---|---|---|
| `value'type` | `TypeOf(lower(value))` | 编译期类型观察，不触发 runtime 求值 |
| `value'bitvec` | `BitVecView(lower(value))` | 位向量视图构建与局部写回（见[位向量匹配](../control-flow/pattern-matching/bitvec.md)） |
| `value'bitvec'type` | `TypeOf(BitVecView(lower(value)))` | 组合视图：按左结合逐层构造专用节点 |
| `tag'intrinsic` | `IntrinsicView(lower(tag))` | 与相邻调用及 `.as(T)` 组合成目标管线 intrinsic |
| `target'attribute` | `AttributeView(lower(target))` | 读取目标的合并后 `meta.Object` 属性集合 |

该分派规则覆盖语言中定义的每一种视图，不能只为高频的 `'type` 或 `'bitvec` 写死特判而把其余视图降级回通用字符串查找。对于 `tag'intrinsic(...)` 紧跟 `.as(T)` 的组合，HIR 降级必须保持两者的直接结构关联，防止提前把 intrinsic 调用的类型固化为 `void` 后再套一层普通转换节点。

### 名称、身份与来源追踪

1. **声明身份先于位置解析**：先基于静态容器建立完备的声明身份表与模块可见性结构，再按词法与导入规则执行位置敏感的名称解析。凡是需要接收者类型或上下文期望才能最终确定的成员解析（如点号方法、枚举缩略变体 `.empty`），在 HIR 层必须保留真实的待解析语义节点与上下文依赖，绝不能贪心地选取词法上首个同名候选作为最终绑定。
2. **双轨来源追踪与稳定身份隔离**：每个 HIR 节点都必须保留可追溯的源码 span 与宏生成来源（macro provenance），以支持精确诊断与增量重映射。HIR 内部节点编号仅在当前表示与当前会话内有效，不能直接充当跨编辑持久化缓存的语义身份；持久化缓存须依据独立的内容指纹与声明身份进行核验。
3. **成本拆分计量**：对于给定的已展开 token 流，属性前缀链扫描、括号边界判定与普通 AST-to-HIR 遍历应按线性输入规模计费；而前置构造宏执行、歧义回退尝试以及后续跨模块语义查询必须单独统计成本，以便在大型工程中准确定位前端瓶颈。

### AST 到 HIR 降级验收清单

前端实现与回归测试在验证“源码准备 → 解析 → HIR”阶段时，应逐项覆盖以下不变量：

| 验收维度 | 正例覆盖要求 | 拒绝例与错误恢复要求 |
|---|---|---|
| **源码与静态容器** | 多路径重导出归一为同一声明身份；无子句 `mod`/`struct`/`enum`/`union` 形成静态容器 | 同名不同来源声明不合并；脚本局部绑定不泄漏至消费者 |
| **嵌套属性链** | 实参、字段、变体与嵌套列表均支持多层 `^expr`，且从内到外合并 | 非列表内部操作数报错；超深链由迭代收集并按预算报错而非栈溢出 |
| **外层花括号边界** | `if`/`while` 顶层抑制后缀 `{`，`( ... )` 内部恢复，限制透传给 `matches` 模式 | 未加括号的条件顶层扩展应用模式触发精准语法定位错误 |
| **专用 HIR 视图节点** | `'type`、`'bitvec`、`'intrinsic`、`'attribute` 及组合视图全部分派为专用节点；保留直接 `.as(T)` 邻接 | 未定义视图名直接报错，绝不回退为普通字符串成员查找 |
| **来源与增量位置** | 保留项内相对偏移 `SpanMap` 与宏展开链，支持错误位置准确回溯 | 文件头部插入注释不破坏后续声明 AST 语义哈希 |
