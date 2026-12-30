# 属性系统

**语言：** [English](../../../../docs/comptime/attribute.md) · 简体中文

## Intro

属性（attribute）用于将编译时计算得到的元数据附着到代码元素上。编译器各阶段、标准库协议、派生器、宏或外部工具读取这些元数据后，按照各自公开的契约决定如何处理目标元素——例如调整内存布局、指定调用约定、标注纯度层级、挂载流水线优化策略，或驱动代码生成。

在许多语言中，属性语法是游离于主语言表达式之外的专用 DSL，每种新属性都需要扩展解析器。Flurry 采用统一的数据驱动设计：**属性表达式本身就是普通的编译时 Flurry 表达式，其求值结果为结构化的 `meta.Object`**。产生元数据与解释元数据彻底分离：

- **产生侧**：任意合规的编译时表达式（包括对象字面量、`attrs` 包中的 `pure comptime fn` 构造器，以及用户自定义的编译时元数据工厂）都可以返回 `meta.Object`。
- **消费侧**：某个键是否影响布局、诊断、ABI、纯度、效应或代码生成，完全由消费该键的具体功能契约定义；仅仅在对象中放入某个键，并不会自动授予编译器特权。

关于所有官方保留键的命名规则与集中登记表，见[官方属性键集中规范](./official-attribute-keys.md)。

## 语法

`expr`、`definition`、`statement`、`parameter` 与分支产生式沿用[全局语法](../../../../docs/grammar/syntax)。以下是属性与对象相关的局部语法形式：

```text
attribute -> ^expr
multi_element -> base_element
    | ^expr multi_element
attributed_definition -> ^expr definition
attributed_statement -> ^expr statement
attributed_parameter -> ^expr parameter
attributed_condition_arm -> ^expr condition_arm
attributed_case_arm -> ^expr case_arm
property -> id: expr
configuration -> .id expr
```

各产生式的核心职责与边界如下：

| 产生式 | 语法角色 | 说明与边界 |
| --- | --- | --- |
| `attribute` | 前缀属性修饰符 | `^` 后紧跟任意合法的编译时表达式（如 `^attrs.abi(.c)`、`^{ some_attr: 1 }`） |
| `multi_element` | 列表元素属性前缀元记号 | `base_element` 为该列表原本允许的元素；前缀可递归叠加，不设固定层数上限；仅修饰紧随其后的单个元素，不为任意内部操作数或原始 token 序列增加属性语法 |
| `attributed_definition` | 修饰顶层或局部定义 | 适用于 `fn`、`struct`、`enum`、`union`、`newtype`、`trait`、`impl`、`mod`、`const`、`static` 等 |
| `attributed_statement` | 修饰语句 | 将元数据附着到块内的单条语句上 |
| `attributed_parameter` | 修饰形参 | 附着到函数或闭包的单个参数声明上 |
| `attributed_condition_arm` / `attributed_case_arm` | 修饰分支臂 | 附着到 `when` 条件臂或 `match` 模式臂上 |
| `property` | 对象或扩展调用中的命名项 | 写在对象字面量 `{ id: expr, ... }` 或命名实参中的键值项 |
| `configuration` | 定义作用域内部配置 | 写作 `.id expr`，写在模块或类型定义体内部，为**所属定义**编码用户自定义元数据键 |

多个前缀属性依次写在被修饰的元素之前（横向连续书写或纵向分行排列均可）。

关于 `configuration` 与官方属性的边界：`configuration`（`.id expr`）写在定义作用域内部，仅用于为所属定义编码**用户自定义元数据键**（例如 `.my_tag true`）；所有 Flurry 官方属性（布局、ABI、纯度、效应策略、流水线等）一律通过 `^attrs.*` 包装接口附着，不再使用 `.id expr` 或裸键对象（详见[官方属性键集中规范](./official-attribute-keys.md)）。字段、参数和一般项之间的逗号，遵循[语法风格](../grammar/index.md#分隔符属性与配置项)。

## 正式定义

### 对象表达式与 `meta.Object`

属性系统承载元数据的基础类型是编译器内置对象类型 `meta.Object`。相比为每种编译器指令定制一套硬编码的语法树节点，将元数据统一表示为编译期 `meta.Object` 具有三项直接的工程收益：第一，语言解析器只需维护一套极简的前缀 `^expr` 语法，即可承接未来任意数量的新属性与第三方框架注解；第二，属性参数天然享受 Flurry 完整的静态类型检查、可选默认值与模块导入体系；第三，同一个元数据对象既可以被编译器消费，也可以被用户编写的派生器、构建脚本或反射逻辑以一致方式读取。

对象字面量（如 `{ enabled: true, nested: { checked: false }, enabled: false }`）在语义上遵循严格的结构保持规则：

1. **专用 HIR 表示与保序求值**：对象表达式在 AST lowering 中进入专用 HIR `Object` 节点，并在 comptime 阶段完成类型检查与求值。普通项与命名项按源码出现次序各求值一次；嵌套对象与重复键均完整保留原结构，前端不得为了存储方便而提前分组、去重合并或按键名重排。
2. **控制转移传播**：对象条目中的控制转移（如 `return`、`break`、`continue` 或编译期错误）立即向外传播，不继续求值后续条目。
3. **阶段边界**：`meta.Object` 是纯编译期元数据类型，可用于 comptime 函数签名、局部编译期绑定与常量，不能作为 runtime 数据接口的参数、返回值或运行时结构体字段类型。
4. **常量物化与条目类型身份保留**：模块级 `const` 与局部 `const` 可以保存由可物化条目构成的 `meta.Object`。每个条目分别保留自身的静态类型与值，避免从底层载荷反推类型而丢失类型身份；特别地，当条目的值为 `Type` 且其类型为 normal-form 应用（如 `Identity<i32>`）时，物化完整保留该 normal-form 头，不展开函数体。
5. **normal-form 输入冻结**：由可冻结条目构成的 `meta.Object` 支持作为 normal-form 头的输入编码，完整保留条目顺序、键名、原始 `Type` 与值；包含活动值引用等不可冻结值的对象不能进入冻结输入。

下表汇总了 `meta.Object` 在编译期不同上下文中的合法性与能力边界：

| 上下文 | 是否允许 `meta.Object` | 具体行为与约束 |
| --- | --- | --- |
| `^expr` 属性表达式返回值 | 必须 | 结果必须为 `meta.Object`，否则报编译错误 |
| `comptime fn` 参数与返回值 | 允许 | 按无指针值与值引用语义传递和返回 |
| 模块级 / 局部 `const` | 允许（需条目可物化） | 逐条目保留精确类型身份（含未展开的 normal-form 头） |
| 范式头输入实参 `Head<obj>` | 允许（需条目可冻结） | 编码保留条目顺序、键名、原始 `Type` 与值；拒绝活动值引用 |
| 普通 runtime 函数签名或结构体字段 | 禁止 | `meta.Object` 无运行时表示，不得跨越到 runtime 数据流 |

下面的函数仅构造并返回一个 `meta.Object`，并不向任何声明附着属性：

```flurry
comptime fn metadata() -> meta.Object {
    let result = { enabled: true, nested: { checked: false }, enabled: false };
    result
}
```

该函数返回的结果完整保留两个 `enabled` 条目（先 `true` 后 `false`）。将重复键按覆盖语义合并属于后续的属性消费步骤，不能在对象构造时提前执行。

对象值也可以经由模块级与局部常量跨位置复用：

```flurry
const DEFAULT_METADATA = metadata();

comptime fn reused_metadata() -> meta.Object {
    const local_metadata = DEFAULT_METADATA;
    local_metadata
}
```

常量物化完整保留每个条目自身的类型身份（包括 `Type` 条目中未展开的 normal-form 头），不会把类型函数的返回体当作类型身份。

### 属性的值、附着目标与名称解析

1. **编译时求值与类型要求**：`^` 后的表达式在 comptime 阶段求值，求值结果必须为 `meta.Object`。对象中的键值对构成附着到目标代码元素的属性。任何依赖运行时值的表达式都不能用作属性，也不能以运行时延迟计算替代必需的编译时求值结果。
2. **附着目标的归属边界**：
   - 前缀属性 `^expr` 始终属于紧随其后的单个被修饰元素（定义、语句、参数、字段、枚举变体或分支臂）。
   - `configuration`（`.id expr`）始终属于**直接容纳它的外层定义或模块**，而不属于紧随其后的某个字段、变体或子定义。
   - 以 `multi` 规则解析的列表（例如参数列表、结构体字段列表、枚举变体列表）在每个元素前都接受任意层数的属性链，嵌套列表独立应用此规则，没有固定的属性前缀层数上限。每一层前缀都修饰同一个紧随其后的元素，而非整份列表。具体解析边界与实参示例见[源码准备、解析与 HIR](../compilation/syntax-and-hir.md)。
3. **前端 HIR 保留契约**：前端为定义、函数参数、struct 字段、enum variant（含子 enum）及 record variant 字段上的多层前缀属性保留结构化 HIR 表达式、源码范围、目标定义与词法 owner，并在 HIR 中按同一目标的应用顺序记录。文件模块、嵌套模块和定义体内的 `configuration` 同样保留配置键、完整值表达式和所属目标；`configuration` 不建立运行时字段或子定义，且同一目标的内部配置在记录顺序上先于前缀属性。成员属性不会误附着到其所属外层类型，载荷与声明顺序也不会因属性包装而丢失。
4. **普通词法名称解析**：属性表达式严格遵循[普通名称解析](../code-organization/scope-and-paths.md)。表达式中的标识符按原词法作用域绑定。内置包 `attrs` 提供官方属性构造接口，用户既可以写完整路径（如 `^attrs.abi(.c)`），也可以经普通 `use` 引入局部别名（如 `use attrs.abi;` 后写 `^abi(.c)`）。属性位置不会为 `attrs` 开设额外的隐式优先搜索路径，也不会把 `attrs` 的拼写当作绕过名称解析的特殊指令。
5. **结构与语义分离**：生成一个带有某个键的 `meta.Object`，不会凭空赋予该键影响布局、优化或代码生成的能力。每个键允许附着的目标种类、合法值域以及生效语义，均由对应消费功能的契约明确规定。所有 Flurry 官方属性键的 `__flurry_*` 前缀规范、集中登记与禁止裸附规则见[官方属性键集中规范](./official-attribute-keys.md)。

### 每处附着求值一次

在固定语义请求中，按目标、替换、词法绑定和构建输入，对每个到达的附着点求值一次。两个书写位置分别求值。别名和再导出保持值，不复制附着。未被读取或被覆盖的条目也必须通过检查。跨文件模块先应用文件配置，再应用模块声明的前缀。遵循普通调用的求值顺序、移动、清理和分支选择规则。

保存目标的有序条目及其来源，只有顶层条目参与附着。反射和官方检查共用这份序列。

- `target'attribute` 返回本地快照。保留全部位置条目和每个具名键的最后一次出现，维持幸存项的相对顺序。因此 `a₁, b, a₂` 得到 `b, a₂`。快照排除父级策略和推断的默认值，再次附着只传递幸存条目。
- 每个官方契约依据全部出现位置和适用的父级事实检查一次，供验证、布局、调用、优化与发码共用。例如模块栈帧上限为 128 时，局部上限 64 合法，最终上限为 64。局部上限 256 在生成代码前即报错。
- 泛型残余义务在替换后、发布实例前完成检查。追踪实际执行的函数体、读取项、父级策略和目标能力版本。若前缀请求依赖自身结果的布局，报告依赖环。等待、取消和失败均不能解释为空对象。仅提交成功的事务可以发布诊断和效应。

### 多个前缀属性的应用顺序

当同一个代码元素上叠加了多个前缀属性时，它们遵循**从右到左**（纵向书写时**从内到外**，即离被修饰元素最近的一项最先应用）的顺序依次合并：

- 离目标最近的内部属性最先写入映射表；
- 外侧属性随后依次应用，遇到同名键时**覆盖**先前的键值，不同名的键则予以保留。

例如，对于：

```flurry
^{ some_attr: 1, tag: "outer" }
^{ some_attr: 2, note: "inner" }
fn annotated() {}
```

应用过程分为两步：先应用内侧对象得到 `{ some_attr: 2, note: "inner" }`，再应用外侧对象覆盖 `some_attr` 并保留 `note`，最终合并结果为 `{ note: "inner", some_attr: 1, tag: "outer" }`。这一方向让“外层包装或宏注入的覆写属性”自然优先生效，而内层声明的默认元数据作为基础保留。

### Configuration、合并优先级与属性读取

1. **用户自定义 `configuration`**：`configuration` 通过 `.key value` 的形式为所属定义编码用户自定义元数据属性（所有官方编译器属性一律使用 `^attrs.*` 前缀接口，不再使用 `.id expr`）。例如，结构体内的 `.codec_version 2` 将 `codec_version` 的值编码为 `2`，供编译期反射读取；它本身不是运行时数据字段，不占用实例内存布局。
2. **模块级 `configuration`**：模块主体（`mod foo { .owner "core", ... }`）与文件顶层作用域同样可以包含 `configuration`。普通源文件中的顶层配置附着到该文件模块，目录 `mod.fl` 中的顶层配置附着到该目录模块（见[模块属性](../code-organization/modules-and-sources.md#模块自身的可见性与属性配置)）。
3. **Configuration 与前缀属性的相对优先级**：当同一目标同时包含内部 `configuration` 和外部前缀属性时，合并顺序固定为：**先应用内部 `configuration`，再按从内到外的顺序应用前缀属性**。因此，外部前缀属性始终可以覆盖内部 `configuration` 提供的同名键。
4. **通过 `'attribute` 读取属性**：在 comptime 上下文中，表达式 `target'attribute` 产生目标声明合并后的属性 `meta.Object`。
   - 对普通名义声明（函数、结构体、枚举、模块等），读取该声明自身合并后的属性对象。
   - 对范式类型实例（normal-form application，如 `Identity<i32>` 或 `Packet<.enabled = false>`），查询沿其**头部声明**读取属性，同时完整保留该实例的类型身份，不展开其函数体。
   - 通用属性读取机制只负责交付合法的 `meta.Object`；读出某个键后如何校验其值域与含义，属于该键的消费方职责。
5. **与两阶段检查的协作**：与数据定义、函数签名一起执行的属性 comptime 计算遵循[Normalization 与 instantiation](./normalization-and-instantiation.md) 的全部规则。属性求值与 `'attribute` 读取不能绕过既有的依赖关系、阶段边界或预算限制。

### 多目标附着边界明细

在复杂嵌套声明（如带字段属性的结构体、带子枚举与记录变体字段的枚举、带修饰形参的函数）中，每个语法位置的附着目标必须完全无歧义：

| 语法位置 | 属性／配置写法 | 实际附着目标 | 常见误区与防错规则 |
| --- | --- | --- | --- |
| 顶层或嵌套 `struct`/`enum`/`fn` 之前 | `^expr struct S { ... }` | 类型或函数 `S` 本身 | 不会自动传播到 `S` 内部的字段或参数 |
| `struct` 定义体内部 `.key val` | `struct S { .my_tag 1, x: u32 }` | 外层容器 `S` 本身 | 不附着到紧随其后的字段 `x`；也不创建运行时字段 |
| `struct` 字段之前 | `^expr field: u32` | 单个字段 `field` | 不误附着到外层 `struct`；多个前缀仍只修饰 `field` |
| `enum` 变体或子 `enum` 之前 | `^expr variant_a(u32)` | 该变体或子枚举节点 | 载荷类型与变体声明顺序不受属性包装影响 |
| record 变体的字段之前 | `variant_b { ^expr id: u32 }` | 该记录变体内的单个字段 `id` | 仅修饰该字段，不附着到变体或外层枚举 |
| 函数形参之前 | `fn f(^expr x: u32)` | 单个形参 `x` | 不附着到函数 `f` 本身 |
| `when` / `match` 分支臂之前 | `^expr pat => expr` | 该单条分支臂 | 仅修饰该臂，不影响相邻分支臂或整条分支语句 |
| 普通文件顶层 `.key val` | `.module_owner "net"` | 当前文件模块 | 附着到文件模块而非文件内首个定义 |
| 目录 `mod.fl` 顶层 `.key val` | `.layer "core"` | 当前目录模块 | 附着到目录模块，不影响子模块独立属性 |

### 范式类型实例上的 `'attribute` 查询语义

当目标是一个范式类型应用（例如 `Identity<i32>` 或 `TaggedBox<u64>`）时，`target'attribute` 严格遵循“沿头部声明读取、保留范式身份”的原则：

1. **查询目标**：读取头部声明（`pure comptime fn Identity<...>`）合并后的属性对象，而不是展开函数体去读取内部返回类型 `i32` 的属性。
2. **保留类型身份**：执行 `'attribute` 查询本身不会触发范式头展开，也不会让 `Identity<i32>` 与 `i32` 在类型系统中变得等价。
3. **条目类型保真**：若属性对象自身包含 `Type` 类型的元数据条目（例如 `{ wrapped: Identity<i32> }`），通过 `'attribute` 读出后依然完整保留 `Identity<i32>` 的范式头身份。

## 常见示例

### 指定函数 ABI

```flurry
^attrs.abi(.c)
fn identity(value: u32) -> u32 {
    value
}
```

`attrs.abi(.c)` 为运行时函数附着 C 调用约定属性（函数声明与 ABI 契约详见[定义、调用与返回](../functions/calls-and-returns.md#函数-abi)）。

`attrs.abi` 通过普通编译期调用构造官方条目。运行时函数和函数类型可指定目标平台支持的约定，须检查空效应行与 FFI 可表示性。结构体和联合体仅接受 `.c` 表示，聚合布局单独检查。

### 直接提供并读取用户自定义元数据

以下 `some_attr` 是用户自定义的示意元数据键，不触发任何内置运行时行为：

```flurry
^{ some_attr: true }
fn example() {}

comptime {
    let attributes = example'attribute;
    let value = attributes.get(.some_attr, bool);
}
```

在 `comptime` 块内通过 `example'attribute` 取得合并后的 `meta.Object`，并按预期类型 `bool` 读取 `.some_attr`。

### 多个前缀属性的同名键覆盖

```flurry
^{ some_attr: 1 }
^{ some_attr: 2 }
fn annotated() {}
```

`annotated` 的 `some_attr` 最终为 `1`：离 `fn annotated` 最近的属性 `^{ some_attr: 2 }` 先应用，外侧属性 `^{ some_attr: 1 }` 随后覆盖该键。

### 前缀属性覆盖定义内部的配置

```flurry
^{ some_attr: 1 }
struct Configured {
    .some_attr 2,
    value: u32,
}
```

`Configured` 的 `some_attr` 最终为 `1`：结构体内部的 `.some_attr 2` 先作为基础配置应用，随后外部前缀属性 `^{ some_attr: 1 }` 覆盖同名键；`value: u32` 是该结构体唯一的运行时字段。

### 使用官方布局属性（`^attrs.packed.*`）

```flurry
^attrs.packed.byte
struct PackedPair {
    first: u8,
    second: u16,
}
```

官方布局属性通过 `^attrs.packed.byte` 或 `^attrs.packed.bit` 附着到结构体上（详见[struct](../type/user-defined-types/structs.md#3-紧凑布局attrspackedbyte-与-attrspackedbit)）。`first` 与 `second` 是实例的数据字段；不得使用旧的 `.packed true` configuration 写法。

### 在定义内部配置用户自定义元数据

```flurry
struct TaggedPair {
    .codec_version 2,
    first: u8,
    second: u16,
}
```

`.codec_version 2` 修饰 `TaggedPair` 自身，供编译期反射或用户派生器通过 `TaggedPair'attribute.get(.codec_version, Integer)` 读取；它不生成运行时字段，不影响 `TaggedPair` 的内存大小与对齐。

### 在字段、变体与参数上叠加多层前缀属性

下面展示 `multi_element` 如何在结构体字段、枚举记录变体字段以及函数参数上独立附着多层前缀属性，同时通过内部 `configuration` 为外层类型提供自定义元数据：

```flurry
^{ schema_ver: 2 }
struct AuditRecord {
    .schema_ver 1,
    .domain "billing",

    ^{ pii: true }
    ^{ masked: true }
    account_id: u64,

    amount_cents: i64,
}

enum Event {
    ^{ severity: 1 }
    started,

    ^{ severity: 3 }
    failed {
        ^{ indexed: true }
        code: u32,
    },
}

fn log_event(^{ redact: false } code: u32) -> u32 {
    code
}
```

在上述声明中：
- `AuditRecord` 合并后的元数据为 `{ domain: "billing", schema_ver: 2 }`（外侧前缀属性覆盖内部 `.schema_ver 1`，保留 `.domain "billing"`）；
- `^{ pii: true }` 与 `^{ masked: true }` 仅附着到 `account_id` 字段，不会泄漏到 `AuditRecord` 或 `amount_cents`；
- `Event.failed` 变体携带 `severity: 3`，而其内部字段 `code` 独立携带 `indexed: true`。

### 在范式头声明上附着并读取属性

```flurry
^{ kind: "wrapper" }
pure comptime fn Tagged<T: Type> -> Type {
    T
}

typealias TaggedU32 = Tagged<u32>;

comptime fn read_tagged_kind() -> str {
    let info = TaggedU32'attribute;
    info.get(.kind, str)
}
```

`TaggedU32'attribute` 沿范式头 `Tagged` 的声明读取属性并得到 `"wrapper"`，整个过程既不展开 `Tagged` 的函数体，也不把 `Tagged<u32>` 视作 `u32`。

### 通过编译期辅助函数组合领域属性

因为 `^expr` 接受任意返回 `meta.Object` 的 comptime 表达式，团队可以编写类型安全的领域属性构造器，而不是在每个声明上重复手写裸对象：

```flurry
pure comptime fn http_endpoint(method: str, path: str, .retries: Integer = 0) -> meta.Object {
    { http_method: method, http_path: path, http_retries: retries }
}

^http_endpoint("GET", "/v1/status", .retries = 2)
fn status_handler() -> u32 {
    200
}
```

### 通过 `use` 引入官方属性构造器别名

官方属性构造器本质上是普通模块中的编译期常量或 `pure comptime fn`，因此完全遵循普通名称解析与导入规则：

```flurry
use attrs.abi;
use attrs.packed.byte as byte_packed;

^byte_packed
struct WireHeader {
    version: u8,
    length: u16,
}

^abi(.c)
fn header_version(h: *WireHeader) -> u8 {
    h.version.*
}
```

属性位置不依赖任何特殊关键字拼写，别名 `^abi(.c)` 与 `^byte_packed` 和完整路径 `^attrs.abi(.c)`、`^attrs.packed.byte` 具有完全一致的语义。

### 明确的拒绝边界

以下四类写法违反属性系统的阶段、类型或官方键契约，会在编译期直接被拒绝：

```flurry
-- 拒绝 1：属性表达式求值结果不是 meta.Object
^42
fn bad_attr_type() {}

-- 拒绝 2：试图将运行时参数的值用于属性表达式
fn bad_runtime_attr(flag: bool) {
    ^{ enabled: flag }
    let x: u32 = 1;
}

-- 拒绝 3：用裸对象绕过 attrs 包装附着官方保留键
^{ __flurry_packed_mode: .byte }
struct BadRawOfficialKey {
    a: u8,
}

-- 拒绝 4：将 meta.Object 用作普通 runtime 函数的参数或返回值类型
fn bad_runtime_object(obj: meta.Object) -> meta.Object {
    obj
}
```

## 与 Rust / Zig / C / C++ 的关键差异

| 对照语言 | 对应机制与区别 |
| --- | --- |
| Rust | 内置属性多采用专用 meta-item 语法形式，其中的表达式通常须经宏展开为规定字面量形态；Flurry 的属性表达式直接采用主语言的编译时表达式并求值为统一的 `meta.Object`。[Rust 属性](https://doc.rust-lang.org/reference/attributes.html#meta-item-attribute-syntax) |
| Zig | 不提供通用的 `Object` 元数据附着与读取机制；布局等需求通过 `packed struct` 等专用类型构造与编译时设施表达。Flurry 将元数据对象统一交付给各属性消费者。[Zig 文档](https://ziglang.org/documentation/master/#packed-struct) |
| C11 | 标准语言层面不提供通用属性对象，特定需求多依赖编译器扩展属性（如 GCC 类型／函数属性）；Flurry 的元数据由标准化的编译时表达式产生并受类型检查。[GCC 属性](https://gcc.gnu.org/onlinedocs/gcc/Attributes.html) |
| C++ | `[[...]]` 属性的参数语法由各个具体属性各自规定；Flurry 使用统一的 `meta.Object` 结果承载键值，而非为每个属性设计独立的参数文法。[C++ 属性语法](https://eel.is/c++draft/dcl.attr.grammar) |

## 运行时实现设计引导

属性的计算、合并与校验全部发生在编译期。运行时代码生成器与目标程序只接收已经兑现相应属性契约的 IR、布局描述符或调用约定信息。

检验运行时交付产物时，可按以下接口核对：

1. **枚举生效消费者**：识别所有实际影响目标程序行为的属性消费者（例如结构体布局计算、函数 ABI 降码、内联／冷路径提示、段放置、易失读写降级等）。
2. **消费已验证结果**：每个消费者直接读取编译期已完成验证的元数据结果，不在运行时重新求值属性表达式。
3. **按契约落盘**：依据该消费者的规范生成对应的布局、指令序列、符号属性或静态数据；由此引入的任何运行时开销与行为归属于对应功能本身。
4. **纯编译期元数据零运行时足迹**：仅供编译期反射、派生或静态检查消费的元数据，不因附着到类型或函数定义就自动成为运行时实例字段或静态数据段条目。

**核心不变量**：属性元数据的存储与用户数据字段严格隔离，不得混淆；属性表达式在 comptime 中发生的计算（及任何合法的编译期诊断），不能被无意复制为每次运行时调用的副作用。

## 编译器实现引导

### 附着目标记录与值求值

前端与 elaboration 阶段按以下步骤处理属性与配置：

1. **精确记录语法归属**：解析 `^expr` 时记录目标代码元素、词法 owner、源码跨度与完整 HIR 表达式；解析 `configuration`（`.id expr`）时记录所属外层定义／模块与键值表达式。
2. **保序保留**：严格保持同一目标上各前缀属性的源码嵌套次序（以及每个对象字面量内部条目的原始顺序），禁止在收集阶段按键名排序或提前去重。
3. **独立作用域绑定**：属性表达式按所在词法位置执行普通名称解析，不把成员属性误归属到外层容器，也不为 `attrs` 插入特权查找逻辑。
4. **编译时求值与类型检查**：按 comptime 求值规则计算每个属性表达式。若求值失败、遇到非冻结错误或结果类型不是 `meta.Object`，立即报告编译错误。
5. **反射**。从有序条目生成本地快照。
6. **契约检查**。各域集中检查一次并共享结果，保留附着来源与目标位置供诊断使用。

实现中必须保持 `configuration` 与普通 `property` 的语义区分：前者写入所属外层定义的元数据表，后者只是当前对象字面量或命名调用中的键值对。

### 属性合并算法

配置按源码顺序排列，前缀对象按从内到外排列，每个对象内部维持原始次序。反向标记胜者后恢复原序，散列表实现的期望时间和空间均为 $O(K)$，其中 $K$ 为条目总数。

```text
merge_attributes(configuration, objects):
    entries = concat(configuration, flatten(reverse(objects)))
    seen = set()
    retained = []
    for entry in reverse(entries):
        if entry.positional or entry.key not in seen:
            retained.append(entry)
            if entry.named:
                seen.add(entry.key)
    return reverse(retained)
```

### 诊断要求与边界检查清单

编译器实现者对属性系统的诊断质量应满足以下最低要求：

| 失败场景 | 必备诊断要素 | 禁止行为 |
| --- | --- | --- |
| 属性表达式结果非 `meta.Object` | 指出实际求得类型与 `^expr` 源码跨度 | 禁止隐式把标量包装成 `{ value: ... }` |
| 属性表达式引用运行时值 | 指出运行时绑定声明位置与属性表达式位置 | 禁止把属性推迟到运行时求值 |
| 官方属性键被裸对象或 `.id expr` 直接附着 | 指向违规写法并提示对应的 `^attrs.*` 公开入口 | 禁止为了向后兼容静默接受旧裸键 |
| 官方属性键互斥（如 `packed` 与 `align`） | 同时标出两处冲突属性来源与目标声明 | 禁止按书写顺序静默忽略其中一个 |
| 属性求值循环或预算耗尽 | 给出循环依赖链或调用栈预算上下文 | 禁止返回空 `meta.Object` 伪造成功 |

### 依赖追踪、循环检测与预算失败

当属性读取（`target'attribute`）与类型布局、签名归一化或派生展开之间形成查询依赖时，编译器必须在 query 图中完整保留依赖边与求值状态：

- 若属性求值或读取构成循环依赖（例如两个结构体在属性中互相查询对方的最终布局或属性），必须检测循环并报告明确诊断，指出涉及循环的属性表达式与目标声明；
- 若属性求值触发 comptime 资源预算耗尽或编译期错误，必须终止依赖该属性的下游分析，禁止返回伪造的空 `meta.Object` 让后续布局或安全检查错误通过。

### 与相关规范的衔接

| 关联规范 | 衔接内容 |
| --- | --- |
| [官方属性键集中规范](./official-attribute-keys.md) | 所有 `__flurry_*` 保留键清单、`^attrs.*` 唯一包装入口及 `volatile`/`target_feature` 专项安全契约 |
| [源码准备、解析与 HIR](../compilation/syntax-and-hir.md) | `multi_element` 属性链的前端解析边界与 HIR 归属表示 |
| [作用域与路径](../code-organization/scope-and-paths.md) | 属性表达式遵守普通词法名称解析，不特设 `attrs` 优先路径 |
| [模块与源文件](../code-organization/modules-and-sources.md#模块自身的可见性与属性配置) | 文件级与目录 `mod.fl` 级 `configuration` 的归属语义 |
| [Normalization 与 instantiation](./normalization-and-instantiation.md) | 属性表达式与 `'attribute` 查询纳入统一的两阶段依赖与预算治理 |
