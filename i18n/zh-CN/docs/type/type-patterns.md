# 类型模式

**语言：** [English](../../../../docs/type/type-patterns.md) · 简体中文

## Intro

类型模式（type patterns）允许编译期程序像解构普通数据一样，按声明形态观察一个 `Type` 值已经暴露出来的结构信息，并将提取出的参数、长度或依赖关系安全地引入匹配成功的分支作用域。

理解 Flurry 类型模式必须先确立一条根本边界：**模式匹配观察的是已经保留在类型项中的范式头与结构形态，绝不是对任意编译期类型工厂执行“逆向求解”**。当一个类型由保留的 normal-form 头（如 `Array<u32, 4>`、`Tuple<u32, bool>`、`Box<bool, true>`）构造时，它的头与实参被显式保存在类型项中，因此可以直接按形态解构；相反，当一个普通纯类型工厂在执行后返回了某个具体结构体或 `u32`（丢弃了原始输入）时，类型系统绝不允许幻想出一个通用逆函数来凭空猜回原始输入。

## 语法

与类型模式及范式头解构直接相关的局部产生式如下；通用值模式、守卫（guard）与穷尽性规则见[模式匹配](../control-flow/pattern-matching/index.md)。

~~~text
bool_matches -> expr matches pattern
normal_form_head_application_pattern -> expr<type_pattern_argument*>
type_pattern_argument -> id: pattern
    | type_pattern_expression
    | pattern
type_pattern_binding -> id
type_pattern_expression -> 'id
~~~

务必分清参数模式中裸标识符 `id` 与单引号前缀 `'id` 的根本差别：

| 参数模式写法 | 语义含义 | 典型用途与常见误区 |
|---|---|---|
| `length` / `Element`（裸 `id`） | 引入一个**新的局部模式绑定**，接纳该位置上的任意合法参数 | 提取数组长度、元素类型或依赖值；写 `Array<Element, length>` 会引入两个新绑定，而不是拿外层已有的 `Element` 做比较 |
| `'u32` / `'Expected`（`'id`） | 引用外层作用域中**已有的表达式/变量值**，要求受检参数与之匹配 | 判断数组元素是否恰好等于 `u32` 或外部参数 `Expected`；这里的单引号**不是**跨阶段 `quote`，也**不是**正则表达式式的模式内部回溯引用 |
| `field: pattern`（`id: pattern`） | 按形参声明名称匹配具名参数位置 | 具名匹配允许在源码中重排书写顺序，但实际匹配求值顺序仍按声明顺序进行 |

## 正式定义

### 类型作为受检值与头观察溯源

1. **保留范式头的可观察性**：编译期 `Type` 值可以直接作为 `match`、`inline if ... is do` 或 `matches` 的受检表达式。模式中的范式头本身可以是编译期表达式（如 `Array`、`Box`、`Packet`）。能否命中一个范式头模式，取决于**受检类型项自身是否携带该保留范式头形态**，而**绝不能**仅仅因为某个普通类型工厂的求值结果在语义上与该类型相等就伪造一次头命中。
2. **成功分支的事实与作用域隔离**：一次成功的类型模式匹配会向该候选分支的作用域精确注入三类信息：模式引入的新绑定、该次匹配建立的结构观察事实以及参数之间的等式/依赖关系。匹配失败的分支（包括因 `guard` 失败而退出的候选）**绝不**获得任何来自成功路径的绑定或事实泄漏。
3. **普通纯工厂不可逆解**：普通纯类型工厂（`PairOf(u32)`、`StorageFor(i32)`）按编译期执行后的结果类型处理；结果相等推不出输入相等，不同工厂也可能产出同一个结果类型，因此不能对普通工厂套用范式头逆解。
4. **分类与开放行的最小承诺原则**：
   - 仅知道某个类型为元组或结构体分类，不能顺带假设其长度、字段名或特定元素类型；
   - 仅知道某个开放错误行或效应行包含某一个已知标签，绝不能反推出余行中不包含其他标签；
   - 后续每一项结构观察仍必须逐项验证自身的前提。
5. **未知不等于不匹配（三值诚实性）**：当受检类型包含尚未具体化的符号参数而无法确定是否匹配某模式时，状态为 **`Unknown`**，绝不等于“已证不匹配”。在必须当场做出编译期决定的位置，编译器要求取得明确依据；在允许延迟的位置（如 `loose` 上下文或依赖未决参数的分支），则完整保留该模式匹配及其依赖等待实例化推进。

### 依赖参数域的候选内证据规则

当一个 normal-form 头的后续参数类型依赖于前面参数的值（例如 `pure comptime fn Box<T, value: T> -> Type` 或 `pure comptime fn Packet<enabled: bool, value: Config<enabled>> -> Type`）时，模式检查器需要知道后续模式绑定（如 `contents`、`item`）究竟处于什么类型域。Flurry 定义了以下六条精确且保守的候选内证据传播规则：

| 证据来源 | 规则与允许形式 | 明确禁止与边界条件 |
|---|---|---|
| **1. 常量 `Type` 模式** | 前面的位置匹配到常量 `Type` 模式（如 `'Bool`）时，后续依赖该位置的 `value: T` 即按 `Bool` 检查；外包 `as` 绑定（`('Bool as Kind)`）、附带 `guard`（失败仍退出候选）以及各分支提供同一类型的 `or` 模式（如 `('Bool or 'Bool)`）均保留该依据 | 不同类型的 `or`（如 `('Bool or 'u32)`）不提供唯一后续域；`(_ if Bool == Bool)` 未限定受检 `Type` 身份，绝不能充当依据；normal-form 头保持不透明，`Identity<Bool>` 不能与 `Bool` 合并满足该条件 |
| **2. 串联（`and`）模式** | 左侧建立的依据向右侧及后续参数传播（如 `('Bool and condition is true)`）；也支持先绑定再直接观察同一绑定（如 `(Kind and Kind is 'T)`），匹配成功后后续 `contents` 按 `T` 检查 | 若后半段检查的是无关表达式（如 `Kind and Bool is 'Bool`），则不为 `Kind` 提供任何依据；中间夹杂改写绑定的计算或 guard 时不擅自追踪等同关系；后半段失败则整个候选失败，后续候选须重新建立自己的依据 |
| **3. 已知确定受检表达式** | 当受检表达式本身已经保留了可确定的 normal-form 头与具体实参（如直接匹配 `Box<bool, true>`），即便模式首参写作普通绑定 `Kind`，模式仍可直接利用已知实参为后续 `contents` 形成 `bool` 域；嵌套头、`let` 解构与串联模式的新受检表达式均适用，具名参数按声明对应关系取上下文（无关书写顺序） | 该观察受明确预算上限约束，保留原表达式的执行计划，**绝不**调用类型工厂或展开 normal-form 头——因此 `Identity<Box<bool, true>>` 不能透传出 `Box` 的参数 |
| **4. 元组类型模式视图** | 元组类型模式会将已知元素类型逐项传入嵌套模式（如匹配 `Wrap<Tuple<Box<bool, true>, bool>>` 时，模式 `Wrap<(Box<Kind, contents>, _)>` 让嵌套 `Box` 获得 `bool` 域） | 必须显式以 `Tuple<...>` 构造元组类型（括号构造的是包含 `Type` 值的元组值，不可充当 `Type` 实参）；模式括号仅通过 `Tuple` 协议定义的元素结构视图观察元素，同时保留 `Tuple` 范式头，其他工厂的函数体绝不充当元组视图；元素数量不匹配时严禁把部分元素冒充成功上下文 |
| **5. 值参数决定名义实例域** | 前面的完成值参数（如 `enabled: bool` 匹配到 `true`）可以决定后续名义参数的类型（如 `item: Config<true>`）；能确定唯一保留值的整数等常量模式、整体别名与各分支同值的 `or` 模式均适用；已知受检值也可让前面普通绑定提供后续域 | 不同值的 `or` 不能推导唯一后续域；**浮点相等不保证唯一位表示（例如 `+0.0` 与 `-0.0`），因此绝不能仅凭浮点常量模式推导保留值身份** |
| **6. 构造期依赖替换与当前实现边界** | 构造这类依赖 normal-form 应用时，位置实参、晚到的具名实参与默认实参均采用**保留 `Type`/值 sort 的依赖替换**；产生值的表达式按源码输入顺序求值恰好一次；替换绝不调用 normal-form 头的函数体；实参与对应名义实例不一致时仍静态拒绝 | 当前实现仅消费已检查模式或可确定受检值提供的**候选内证据**，不向全局求解环境注入临时假设；对任意未知 `Type` 输入，一般 `Box<T, contents>` 中动态绑定的裸 `T` 尚不能据此为 `contents` 构造依赖域，未覆盖的依赖模式仍给出明确诊断 |

### 参数模式中的候选绑定与双顺序规则

在同一范式头模式内部，后续参数模式及其 `guard` 可以观察前面参数已经建立的绑定（例如比较两个保留参数是否相等）。这一能力同时适用于类型参数、值参数以及嵌套 normal-form 模式，且 `guard` 失败时，当前候选引入的任何绑定都绝不会泄漏到后续候选分支。

为了保证具名参数重排时的求值确定性与可读性，当前实现严格执行**双顺序约束**：

- **词法可见性**：按模式参数在源码中从左到右的**书写顺序**建立名字的词法作用域；
- **实际匹配执行**：按形参在范式头定义中的**声明顺序**执行匹配与绑定赋值；
- **交集约束**：虽然具名参数允许在模式中重排位置，但 `guard` 中引用的每一个绑定**必须在这两个顺序中都已经建立**；任何引用尚未完成匹配的参数的 guard 都会被静态拒绝，重排具名参数本身绝不改变底层的声明匹配顺序。

## 常见示例

### 观察保留数组头并绑定编译期长度

数组 `Array<Element, length>` 保留了范式头，因此类型模式可以在编译期同时筛选元素类型并提取长度。下面的编译期函数只接纳元素类型为 `u32` 的数组类型：

~~~flurry
pure comptime fn word_array_length(T: Type) -> ?usize {
    inline if T is do {
        Array<'u32, length> => length,
        _ => null,
    }
}

test {
    let accepted = word_array_length(Array<u32, 4>);
    let rejected = word_array_length(Array<f32, 4>);

    accepted match {
        length? => println("word count: {}", length),
        null => println("not a word array"),
    }

    rejected match {
        length? => println("word count: {}", length),
        null => println("not a word array"),
    }
}
~~~

运行输出两行：`word count: 4` 与 `not a word array`。模式中裸写的 `length` 引入新绑定，而带单引号的 `'u32` 引用已有类型表达式要求严格匹配。如果误写成 `Array<Element, length>`，两个位置都会引入新绑定，无法起到过滤元素类型的作用。

也可以将期望的元素类型作为外部编译期参数传入，同样用单引号引用它：

~~~flurry
pure comptime fn array_length_of(T: Type, Expected: Type) -> ?usize {
    inline if T is do {
        Array<'Expected, length> => length,
        _ => null,
    }
}

test {
    array_length_of(Array<f32, 8>, f32) match {
        length? => println("sample count: {}", length),
        null => println("element type differs"),
    }
}
~~~

运行输出 `sample count: 8`。对比[类型身份](type-identity.md#常见示例)中的普通纯工厂 `StorageFor`：由于 `StorageFor` 执行后直接返回 `u32` 并丢弃了输入，不能套用上述模式从 `u32` 逆解回输入类型。

### 常量 `Type` 模式与串联模式为后续依赖参数提供类型域

```flurry
typealias Bool = bool;
pure comptime fn Box<T, value: T> -> Type { T }

comptime fn Contents(value: Type) -> Bool {
    value match {
        Box<('Bool as Kind), contents> => Kind == Bool and contents,
        _ => false,
    }
}
```

首参匹配 `'Bool` 成功后，`contents` 获得 `Bool` 类型域，因此 `Kind == Bool and contents` 良构；`as Kind` 绑定与外加 guard 均保持该依据。

借助串联模式 `and`，还可以先绑定 `Kind` 再要求 `Kind is 'T`，把外部泛型参数 `T` 传递为后续 `contents` 的类型域：

```flurry
comptime fn ContentsOr(value: Type, fallback: T) -> T where T {
    value match {
        Box<(Kind and Kind is 'T), contents> => contents,
        _ => fallback,
    }
}
```

### 已知确定受检值与元组类型视图的嵌套传播

当受检表达式自身已经显式保留了 `Box<bool, true>` 的头与参数时，无需重复写 `'bool` 常量模式即可检查 `contents`：

```flurry
comptime fn KnownContents() -> bool {
    Box<bool, true> match {
        Box<Kind, contents> => Kind == bool and contents,
        _ => false,
    }
}
```

同样，嵌套在 `Tuple<...>` 内的受检元素类型也会通过 `Tuple` 协议的元素结构视图传播给内层模式：

```flurry
pure comptime fn Wrap<T> -> Type { T }

comptime fn NestedContents() -> bool {
    Wrap<Tuple<Box<bool, true>, bool>> match {
        Wrap<(Box<Kind, contents>, _)> => Kind == bool and contents,
        _ => false,
    }
}
```

### 完成值参数决定后续名义类型与参数间守卫比较

前面匹配到的布尔值 `true` 可以直接确立后续 `item` 的名义类型为 `Config<true>`：

```flurry
struct Config where enabled: bool { flag: bool }
pure comptime fn Packet<enabled: bool, value: Config<enabled>> -> Type { bool }

comptime fn inspect(input: Type) -> bool {
    input match {
        Packet<true, item> => item.flag,
        _ => false,
    }
}
```

下面的 `Same` 演示同一范式头模式内后续参数的 `guard` 引用前面建立的候选绑定：

```flurry
pure comptime fn Pair<Left, Right> -> Type { Left }

comptime fn Same(value: Type) -> bool {
    value match {
        Pair<A, (B if A == B)> => true,
        _ => false,
    }
}
```

比较的是保留在 normal form 中的 `Left` 与 `Right` 两个参数，全程不调用 `Pair` 的函数体。

### 拒绝示例：不合法的依据来源与未建立的 guard 绑定

以下片段独立展示几类必须被拒绝的模式边界：

```flurry
-- 拒绝例 A：(_ if Bool == Bool) 未约束首参身份，不能为 contents 建立 bool 域。
comptime fn bad_guard_evidence(value: Type) -> bool {
    value match {
        Box<(_ if Bool == Bool), contents> => contents, -- 编译错误：contents 的类型域未知
        _ => false,
    }
}

-- 拒绝例 B：异质 or 模式不提供唯一后续类型域。
comptime fn bad_heterogeneous_or(value: Type) -> bool {
    value match {
        Box<('bool or 'u32), contents> => contents, -- 编译错误：无法唯一确定 contents 的域
        _ => false,
    }
}
```

### 更多依赖模式边界与双顺序守卫示例

#### 1. 串联模式 `and` 合法观察 vs 无关表达式反例

在串联模式 `(P1 and P2)` 中，只有当后半段确实是在约束前面引入的同一个绑定（如 `Kind is 'T`）时，才会为后续依赖参数提供类型域：

```flurry
-- 合法例：左侧建立 'Bool 依据，右侧串联条件继续保留该依据。
comptime fn checked_box(value: Type, condition: bool) -> bool {
    value match {
        Box<('Bool and condition is true), contents> => contents,
        _ => false,
    }
}
```

```flurry
-- 拒绝例：后半段 Bool is 'Bool 只检查了另一个无关表达式，未给 Kind 提供任何依据。
comptime fn bad_unrelated_chain(value: Type) -> bool {
    value match {
        Box<(Kind and Bool is 'Bool), contents> => contents, -- 编译错误：contents 的域未确立
        _ => false,
    }
}
```

#### 2. `Identity<Box<bool, true>>` 不透明边界

即使受检表达式是已经完全确定的编译期常量，只要外层包裹了一层保留的 normal-form 头 `Identity<...>`，模式观察器也**绝不**展开 `Identity` 的函数体去偷看里面的 `Box<bool, true>`：

```flurry
pure comptime fn Identity<T: Type> -> Type {
    T
}

comptime fn opaque_identity_check() -> bool {
    -- Identity<Box<bool, true>> 的最外层头是 Identity，而非 Box；
    -- 不能通过展开 Identity 函数体来命中 Box<Kind, contents>。
    Identity<Box<bool, true>> match {
        Box<Kind, contents> => false,
        Identity<inner> => inner == Box<bool, true>,
        _ => false,
    }
}
```

上例精准命中第二个分支 `Identity<inner>` 并返回 `true`，验证了范式头不透明性在类型模式中的严格贯彻。

#### 3. 浮点常量模式不可推导保留值身份

对于整型（如 `u32` / `Integer`）或布尔值（`bool`），常量模式确定唯一的保留值身份，因此可以支撑后续名义实例类型（如 `Config<true>` 或 `SizedPacket<4>`）；但浮点值存在不同位模式相等的问题（如 `+0.0` 与 `-0.0`），因此规范明确禁止仅凭浮点常量模式推导保留值身份：

| 前置参数常量模式 | 能否为后续依赖参数建立唯一域依据 | 原因 |
|---|---|---|
| `bool` 常量（如 `true` / `false`） | **可以** | 唯一确定保留值身份 |
| 整数常量（如 `0`、`4`） | **可以** | 唯一确定保留值身份 |
| `Type` 常量引用（如 `'Bool`）与同型 `or`（`('Bool or 'Bool)`） | **可以** | 唯一确定后续类型域 |
| 异质 `or`（如 `('Bool or 'u32)` 或 `(1 or 2)`） | **不可以** | 不确定唯一类型或唯一保留值 |
| 浮点常量模式（如 `0.0`） | **不可以** | 浮点相等不保证唯一位表示，无法确立唯一保留值身份 |
| 裸绑定 `T`（无已知受检值上下文） | **当前实现不支持** | 当前仅消费候选内已检查模式或已知受检值证据，不向全局求解器加假设 |

#### 4. 具名参数重排与双顺序 guard 合法性对照

考虑声明顺序为 `(first: Type, second: Type)` 的范式头 `pure comptime fn Pair<first: Type, second: Type> -> Type { first }`。在模式中使用具名参数时，词法可见性按**源码书写顺序**建立，实际匹配执行按**参数声明顺序**进行，`guard` 中引用的绑定必须在两个顺序中都已就绪：

| 模式写法 | 源码词法顺序 | 声明匹配顺序 | `guard` 是否合法 |
|---|---|---|---|
| `Pair<first: A, second: (B if A == B)>` | `A` 在 `B` 前 | `first` 在 `second` 前 | **合法**：两个顺序中 `A` 均先于 `B` 建立 |
| `Pair<second: B, first: (A if A == B)>` | `B` 在 `A` 前 | `first` 先于 `second` 匹配 | **拒绝**：匹配 `first` 时 `second` 尚未按声明顺序完成匹配 |
| `Pair<second: (B if A == B), first: A>` | `A` 在 `B` 后 | `first` 先于 `second` 匹配 | **拒绝**：在词法作用域中 `A` 尚未声明可见 |

#### 5. 元组类型模式与普通工厂的严格隔离

```flurry
-- 合法：Tuple<Box<bool, true>, bool> 绑定到 Tuple 协议，模式括号读取其元素结构视图。
-- 拒绝：若某个普通工厂返回结构体而非 Tuple，或元组模式元素数量不匹配，
-- 编译器绝不把部分元素冒充成功上下文传播给内层模式。
comptime fn tuple_arity_mismatch() -> bool {
    Wrap<Tuple<Box<bool, true>, bool>> match {
        -- 元素个数为 3 != 2，整体不匹配，绝不会为内层 Box 伪造部分上下文
        Wrap<(Box<Kind, contents>, _, _)> => false,
        Wrap<(Box<Kind, contents>, _)> => Kind == bool and contents,
        _ => false,
    }
}
```

#### 6. 构造依赖 normal-form 应用时的参数求值与 sort 保持

构造如 `Packet<true, cfg>` 或带晚到具名参数 `Packet<.value = cfg, .enabled = true>` 的 normal-form 应用时，遵循以下四步确定性协议：

1. **按源码输入顺序单次求值**：每个产生值的实参表达式严格按源码书写顺序求值恰好一次；
2. **保留 `Type` / 值 sort 的依赖替换**：位置实参、晚到具名实参与默认值按声明槽位执行依赖替换，保持每个参数的 `Type` 宇宙或值类型 sort 不错位；
3. **绝不调用范式头函数体**：整个替换与类型核验过程完全不展开或执行 `Packet` 自身的函数体；
4. **实例一致性验证**：若实际传入的 `cfg` 类型为 `Config<false>` 而 `enabled` 为 `true`，名义实例不匹配立即静态拒绝。

## 与 Rust / Zig / C / C++ 的关键差异

| 语言机制 | 对应能力 | 与 Flurry 类型模式的关键差异 |
|---|---|---|
| C++ 模板偏特化（Partial Specialization） | 按模板参数形态匹配并选择不同实现 | C++ 偏特化仅作用于声明级模板匹配；Flurry 将类型模式直接融入统一表达式 `match` / `inline if ... is do`，且清晰区分保留范式头观察与普通求值型工厂，不允许逆解普通工厂。[C++ 偏特化](https://eel.is/c++draft/temp.spec.partial) |
| Rust `match` 模式 | 解构运行时值与枚举变体 | Rust 模式不能直接解构编译期 `Type` 值或范式头依赖参数。[Rust 模式](https://doc.rust-lang.org/reference/patterns.html) |
| Zig `switch (@typeInfo(T))` | 先反射出类型信息联合体再按标签分支 | Zig 依赖反射结构体解包；Flurry 直接对保留的 normal-form 头与依赖参数进行模式解构，并在候选分支内自动传播依赖类型域与 PTC 事实 |
| C | 手动枚举标签或外部宏生成代码 | 无一等类型值与编译期类型模式解构机制 |

## 运行时实现设计引导

编译期类型模式匹配在 elaboration 与实例化阶段完成分支选择与绑定替换，所选中的分支直接决定最终生成的目标实例代码，**绝不**要求在运行时留下任何用于判断 `Type` 形态的分支跳转或 RTTI 比较。

只有当 `match` 或 `if` 条件本身依赖真正的运行时值时，才按照常规运行时控制流契约生成分支代码。

## 编译器实现引导

实现类型模式检查与匹配求值器时，建议按以下六步流水线组织：

1. **解析范式头表达式**：先在当前词法作用域解析模式头部表达式，验证其是否对应合法的保留范式头或支持结构视图的协议（如 `Tuple`）。
2. **区分具名项与位置项**：遍历参数模式列表，优先识别 `id: pattern` 具名参数并映射到声明参数槽位，再处理位置参数；分别维护**源码词法顺序**与**声明匹配顺序**以校验 guard 绑定合法性。
3. **区分新绑定与外层引用**：将裸 `id` 解析为当前候选的新模式绑定，将 `'id` 在模式外围作用域解析为已有编译期表达式，严禁混同。
4. **递归形态检查与候选内域传播**：依据合法保留头形态、已知确定受检表达式或 `Tuple` 元素结构视图递归检查每个子模式；在预算限制内将前面已确立的 `Type` 或唯一保留值依据传播给后续依赖参数域（严禁由浮点常量模式推导保留值身份）。
5. **移交专业理论求解**：将等式比较、数组/序列长度关系以及位模式约束移交对应的 PTC 理论求解器处理。
6. **完整成功后提交分支作用域**：仅当全部参数模式与 `guard` 完整匹配成功时，才把产生的绑定、结构事实与等式证据提交至该分支体作用域；失败时彻底回滚候选内临时依据。

### 关键不变量与防错要点

- **结构化匹配结果**：类型模式匹配器返回的结果必须完整携带**状态（匹配成功 / 明确不匹配 / `Unknown` 未决）**、**新绑定表**、**头观察溯源**以及**未决残余依赖**。
- **严禁类型等式抹除头溯源**：不要因为两个类型项在语义等式层等价，就抹掉其中一个项原本记录的头观察溯源，或把普通工厂结果伪造成保留范式头。
- **预算耗尽诚实上报**：受检表达式或嵌套头观察触发有限展开预算上限时，结果必须保持 `Unknown`（未决）并清晰诊断，**严禁**将预算耗尽草率判定为“完整匹配失败”而落入兜底 `_` 分支。

### 候选内证据传播状态机示意

在检查 `Head<p_1, p_2, ..., p_k>` 类型的依赖模式时，模式检查器按以下受控状态机在单个候选内维护局部依赖替换表 `cand_subst`：

```text
初始化：cand_subst := empty（绝不写入全局 PTC 求解环境）
按参数声明顺序遍历 i = 1 .. k：
  1. 确定第 i 个形参的期望域 Domain_i：
     - 用 cand_subst 替换形参声明域中的前置依赖；
     - 若受检表达式已知携带保留头 Head 且在展开预算内，直接提取对应实参作为辅助域证据；
     - 若仍包含无法确定的前置依赖，按当前保守规则报明确诊断（不向全局加假设）。
  2. 在词法可见性（按源码顺序）与已匹配集合（按声明顺序）的交集内检查模式 p_i 与其 guard：
     - 常量 Type 模式（'T）、整体别名与同型 or -> 向 cand_subst 写入确定 Type 证据；
     - 唯一保留值常量（bool / 整数，排除浮点）与同值 or -> 向 cand_subst 写入确定值证据；
     - 串联模式 (a and b) -> 左侧证据流入右侧，仅当右侧约束同一绑定时保留证据；
     - Tuple 协议元素视图 -> 仅在元素个数严格匹配时逐项传播元素类型到嵌套模式。
  3. 任一位置匹配失败或 guard 失败：
     - 立即丢弃全部 cand_subst 与本候选引入的所有绑定，切入下一候选分支。
  4. 全部 k 个位置匹配通过：
     - 将绑定表、结构观察与等式事实提交给当前分支体作用域。
```

### 类型模式关键边界验收清单

1. `Array<'u32, len>` 过滤元素类型并提取长度，对比 `Array<Elem, len>` 引入双绑定；
2. 普通纯工厂 `StorageFor(i32)` 返回的 `u32` 不被逆解为原输入；
3. `Box<('Bool as Kind), contents>` 与 `Box<(Kind and Kind is 'T), contents>` 正确为 `contents` 建立域；
4. `(_ if Bool == Bool)`、异质 `or`、无关串联 `Kind and Bool is 'Bool` 与浮点常量模式均被拒绝充当依赖域依据；
5. `Identity<Box<bool, true>>` 保持头不透明，不展开 `Identity` 函数体；
6. `Wrap<Tuple<Box<bool, true>, bool>>` 经 `Tuple` 协议视图传播元素类型，元素数不匹配时不泄露部分上下文；
7. `Packet<true, item>` 确立 `item: Config<true>`，且实参与名义实例不一致时拒绝；
8. 具名参数重排时，guard 引用在词法顺序或声明顺序中尚未建立的绑定时静态拒绝。

### 类型模式与出现位置事实（Occurrence Typing）的衔接

类型模式匹配不仅在 `match` / `inline if ... is do` 的分支体内引入参数绑定，还通过 `expr matches pattern` 布尔谓词与控制流出现位置事实协同工作：

| 表达形式 | 成立路径获得的事实 | 失败路径的边界 |
|---|---|---|
| `T match { Array<'u32, n> => ... }` | 在该 arm 内绑定 `n: usize` 并确立 `T` 携带 `Array<u32, n>` 保留头 | 后续 arm 不继承前序 arm 的绑定与候选内依据 |
| `inline if T is do { Array<'Expected, n> => ... }` | 仅在编译期命中分支中生成对应代码并展开 `n` | 未命中分支不参与当前实例的代码生成 |
| `T matches Array<'u32, _>` | 在 `if` 真分支或 `requires` 契约内向 PTC 注入对应结构事实 | 在 `else` 分支中，若结果为 `Unknown` 则绝不视作已证不匹配 |

进一步阅读见 [类型身份](./type-identity.md)、[出现位置类型（Occurrence Typing）](./propositional-constraints/occurrence-typing.md) 与 [模式匹配总览](../control-flow/pattern-matching/index.md)。
