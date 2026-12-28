# Self、Itself 与 itself

**语言：** [English](../../../../docs/type/self-reference.md) · 简体中文

## Intro

在定义数据类型、实现 trait 以及编写嵌套精化要求时，代码常常需要指代“当前正在讨论的类型或对象”。如果把词法外围的声明主体与内层精化谓词正在检查的局部对象混用同一个名字，一旦出现嵌套精化或在方法签名中约束参数类型，指称就会立刻产生歧义。

Flurry 因此明确区分三个反身代词：`Self` 始终指向词法所属的类型或 trait 实现主体，`Itself` 指向最内层正在受检对象的类型，`itself` 则在存在实际受检值时指向该值本身（而在成员签名中以 `itself` / `*itself` 形式充当接收者关系槽）。阅读任何嵌套类型要求时，最可靠的做法是沿着词法作用域与精化边界查找每个名字的绑定位置，而不是笼统地把三者都理解为“自身”。

## 语法

与三个反身代词及接收者位置直接相关的局部产生式如下：

~~~text
self_param -> self
self_ref_param -> *self
itself_param_type -> itself
itself_ref_param_type -> *itself
refinement_type -> refines { expr } expr
~~~

其中：

- `self` 与 `*self` 出现在方法参数列表中，分别表示按值接收与按指针接收词法主体 `Self` 的实例（注意：comptime 方法的 `self` 采用值引用语义，不存在 `*self` 语法，详见[编译时计算](../comptime/index.md)）。
- `itself` 与 `*itself` 出现在成员签名约束或协议接口的参数位置时，表达接收者与受检对象之间的值/指针关系槽；出现在精化谓词体 `{ expr }` 中时，`itself` 仅在存在实际受检值对象时作为普通值绑定出现。
- `refines { expr } expr` 构造精化类型，在花括号内的谓词作用域中建立新的局部受检对象绑定。其余表达式遵循[全局语法](../../../../docs/grammar/syntax)。

## 正式定义

### 三个代词的精确指称

下表给出 `Self`、`Itself` 与 `itself` 在不同语义上下文中的绑定规则与边界：

| 名字 | 绑定来源 | 精确指称 | 嵌套精化时的行为 | 无绑定时的处理 |
|---|---|---|---|---|
| `Self` | 外围 `struct`、`enum`、`union`、`newtype`、`trait` 或 `impl` 声明 | 词法所属的类型主体或 trait 实现主体 | **保持不变**，始终指向外围词法主体，绝不被内层精化覆盖 | 静态错误，拒绝 |
| `Itself` | 最内层明确受检对象（精化类型主体、类型要求或值要求） | 受检对象的类型；当类型要求检查类型 `T` 时，指 `T` 本身 | **重新绑定**为当前最内层受检对象的类型 | 静态错误，拒绝 |
| `itself` | 最内层存在实际值对象的精化要求（值要求）或成员签名接收者槽 | 在值要求中指当前受检的值对象；在成员签名中表示接收者值关系槽 | 在值要求中**重新绑定**为当前受检值；在纯类型要求中不绑定 | 静态错误，拒绝 |

### 四条核心语义边界

1. **避免类型要求中的“多升一层”错误**：当精化要求检查的是一个类型值 `T`（例如约束一个类型为 `Type` 的参数满足元组分类或包含某字段）时，`Itself` 指向的是 `T` 本身，**绝不**因为 `T` 具有类型 `Type` 就把 `Itself` 抬升一层变成 `Type`。只有检查一个类型为 `T` 的普通值 `x` 时，`Itself` 才指向 `x` 的类型 `T`，而 `itself` 指向值 `x`。
2. **纯类型要求不虚构运行时实例**：如果一条精化要求只作用于类型（例如检查某个泛型类型参数 `T: Type` 的分类或布局性质），当前并没有任何实际的运行时对象实例存在。因此，编译器绝不为该类型要求虚构一个假想的 `itself` 值绑定；在纯类型要求中引用普通值 `itself` 是静态错误。
3. **成员签名槽位不是 comptime 指针构造**：出现在成员签名或结构接口约束里的 `itself` 和 `*itself` 是专门的**接收者关系槽（receiver relationship slot）**，用于声明“该成员要求按值接收受检对象，还是按指针接收受检对象”。它描述的是运行时方法接收者的形态关系，绝不是把任意编译期类型值拿来构造一个 comptime 指针类型。
4. **词法栈与局部受检栈正交独立**：进入一层新的 `refines { ... } Base` 时，编译器仅向“局部受检对象栈”压入新的 `Itself`（以及存在值时的 `itself`），退出该精化后恢复外层绑定；外围声明建立的 `Self` 始终保持词法不变。在既无外围类型/trait 主体又无精化受检对象的顶层位置使用这三个名字，编译器必须在名称解析阶段直接报告未绑定错误，不得将其交给类型推断器去猜测。

### 值要求 vs 类型要求对照

| 受检场景示例 | 受检对象 | `Self` 指代 | `Itself` 指代 | `itself` 是否绑定为普通值 |
|---|---|---|---|---|
| `struct S` 内的方法体 | `S` 的方法作用域 | `S` | 未绑定（除非进入精化） | 未绑定 |
| `S` 的方法中：`x: refines { P } Any` | 运行时参数值 `x`（其类型未知，描述为 `Any`） | `S` | 参数 `x` 的实际类型 | 是，指参数 `x` 的值（仅在谓词允许观察值时使用） |
| `S` 的方法中：`T: refines { Q } Type` | 编译期类型值 `T` | `S` | 类型 `T` 本身（不是 `Type`） | 否（不存在 `T` 的值实例） |
| 顶层函数：`n: refines { itself > 0 } u32` | 参数值 `n`（类型为 `u32`） | 未绑定 | `u32` | 是，指参数值 `n` |
| 嵌套精化内的成员签名要求 | 要求 `Itself` 提供 `fn f(*itself) -> u32` | 外围主体（若有） | 当前受检类型 | 作为接收者关系槽表示“按指针接收”，非值读取 |

## 常见示例

### 在结构体方法中同时使用词法 `Self` 与局部 `Itself`

下面的例子展示了词法 `Self` 与参数精化中 `Itself` 的清晰分工：`next` 使用 `Self` 构造同类型的新计数器，而 `accepts_tuple` 的参数精化检查传入的另一个值是否为元组类型，两者互不干扰：

~~~flurry
struct Counter {
    value: u32,

    fn next(self) -> Self {
        Self { value: self.value + 1 }
    }

    fn accepts_tuple(*self, value: refines {
        Type.predicates.is_tuple(Itself)
    } Any) -> u32 {
        self.value.*
    }
}

test {
    let counter = Counter { value: 4 }
    let next = counter.next();

    println("counter: {}", next.value);
    println("tuple accepted: {}", next.accepts_tuple((10u32, true)));
}
~~~

运行输出两行：`counter: 5` 与 `tuple accepted: 5`。逐层分析其中的绑定关系：

- 在 `next` 中，`Self` 指向词法外围的 `Counter`，因此 `Self { value: self.value + 1 }` 合法地构造了一个新的 `Counter`。
- 在 `accepts_tuple` 的参数标注 `value: refines { Type.predicates.is_tuple(Itself) } Any` 中，局部受检对象是参数 `value`，因此 `Itself` 绑定为 `value` 的实际类型（在调用点实例化为 `Tuple<u32, bool>`）。`Itself` 既不会变成外围的 `Counter`（那是 `Self` 的职责），也不会多升一层变成 `Type`。

### 在纯类型精化与值精化中区分 `Itself` 与 `itself`

在顶层编译期函数或值参数精化中，可以直观看到两种绑定的差异：

~~~flurry
pure comptime fn require_nonzero(n: refines { itself > 0 } Integer) -> Integer {
    n
}

pure comptime fn tuple_tag(T: refines {
    Type.predicates.is_tuple(Itself)
} Type) -> bool {
    true
}

test {
    const N: usize = require_nonzero(3).as(usize);
    const OK: bool = tuple_tag(Tuple<u32, bool>);
    println("nonzero: {}, is tuple: {}", N, OK);
}
~~~

运行输出为 `nonzero: 3, is tuple: true`。在 `require_nonzero` 中，受检对象是编译期整数值 `n`，因此 `itself` 合法地绑定为该整数值，可用于 `itself > 0`；在 `tuple_tag` 中，受检对象是类型值 `T`，因此 `Itself` 直接指代 `T` 本身（即 `Tuple<u32, bool>`），用于分类谓词检查。

### 拒绝示例 1：实参不满足精化中对 `Itself` 的要求

接续前文的 `Counter` 定义，下面的调用因传入整数而非元组，在精化验证处被静态拒绝：

~~~flurry
-- 拒绝例：u32 不满足 Type.predicates.is_tuple(Itself)。
test {
    let counter = Counter { value: 5 }
    counter.accepts_tuple(10u32);
}
~~~

`10u32` 的类型为 `u32`，不满足 `is_tuple(Itself)` 分类要求。同时注意，上述精化仅要求了元组分类，并没有从 `Itself` 虚构出任何元组实例，也没有假定该元组包含特定数量的元素或字段。

### 拒绝示例 2：在无值或无词法主体的位置误用反身代词

以下两个片段分别演示了在纯类型要求中误用 `itself`，以及在顶层函数中使用未绑定的 `Self`：

~~~flurry
-- 拒绝例 A：纯类型要求没有对应的受检值实例，不能把 Itself 改成小写 itself 读取。
pure comptime fn bad_type_refinement(T: refines {
    Type.predicates.is_tuple(itself)
} Type) -> bool {
    true
}

-- 拒绝例 B：顶层自由函数不属于任何类型或 trait 声明，Self 未绑定。
fn bad_top_level_self() -> Self {
    0
}
~~~

在纯类型要求中，不要将 `Itself` 机械改成小写 `itself` 后当作可读取的对象；而成员签名约束里的 `itself`、`*itself` 只作为接收者关系槽解析，二者语义边界分明。

## 与 Rust / Zig / C / C++ 的关键差异

| 语言机制 | 对应角色 | 与 Flurry `Self` / `Itself` / `itself` 的关键差异 |
|---|---|---|
| Rust `Self` / `self` | `Self` 指词法 `impl` 或 `trait` 主体，`self` 指方法接收者 | 可直接类比 Flurry 的词法 `Self` 与方法 `self`；但 Rust 没有内建的精化谓词受检对象绑定 `Itself` 与值绑定 `itself`。[Rust Self](https://doc.rust-lang.org/reference/paths.html#self-1) |
| C++ `this` | 成员函数内指向当前对象的指针 | `this` 是运行时对象指针，不能用来类比 Flurry 精化类型中静态绑定的 `Itself` 类型指称或不受嵌套覆盖的词法 `Self`。[C++ this](https://eel.is/c++draft/expr.prim.this) |
| C 与 Zig | 使用显式接收者参数（如 `self: *Counter`）和 `@This()` | Zig 的 `@This()` 对应词法当前结构体类型，类似于 `Self`；Flurry 通过显式区分 `Self`、`Itself` 与 `itself`，使嵌套精化谓词与接收者关系槽无需借助额外类型别名即可保持指称清晰 |

## 运行时实现设计引导

`Self` 与 `Itself` 是纯粹的编译期类型指称，在前端解析与单态化完成后即彻底静态消去，不占用任何运行时存储或传递开销。

对于 `itself`：

1. 在值精化要求中，若某条契约仅在编译期由 PTC 静态证成，其 `itself` 引用同样在编译期消去；只有当存在受契约约束的实际值绑定并参与合法运行时检查时，它才对应于该运行时值本身。
2. 在成员签名中充当接收者关系槽的 `itself` 与 `*itself`，由成员选择与接收者适配阶段解释为对应方法的调用约定（按值传递或按指针传递），绝不能在运行时为此生成假想对象或冗余拷贝。

## 编译器实现引导

为确保嵌套精化与词法主体在解析、约束求解和缓存中的绝对准确，前端应当维护两套正交的作用域栈：

1. **词法主体栈（Lexical `Self` Stack）**：仅在进入 `struct`、`enum`、`union`、`newtype`、`trait` 或 `impl` 声明体时压栈，退出时弹栈。任何 `refines { ... }` 嵌套均不得修改此栈。
2. **局部受检对象栈（Local Subject Stack）**：每次进入精化类型 `refines { pred } Base` 时压入一条结构化记录，明确标注该条记录属于**类型要求**（`SubjectKind::Type(T)`）还是**值要求**（`SubjectKind::Value { val_id, ty }`）：
   - 当为 `SubjectKind::Type(T)` 时，`Itself` 解析为 `T`（绝不对 `T` 再取一次 `'type` 而多升一层变成 `Type`）；在此帧内请求普通值 `itself` 直接报错。
   - 当为 `SubjectKind::Value { val_id, ty }` 时，`Itself` 解析为 `ty`，`itself` 解析为 `val_id`。
   - 解析成员签名参数位置时，单独识别接收者关系槽 `itself` / `*itself`，将其编码为专门的 `ReceiverSlot::ByValue` / `ReceiverSlot::ByPointer` 节点，而不是构造指针类型。

在 PTC 证明器与查询缓存中，严禁直接用源码标识符字符串 `"Self"`、`"Itself"` 或 `"itself"` 作为公式键；所有反身代词在进入约束求解与缓存之前，都必须替换为唯一的稳定绑定身份（如 `BinderId` 或词法主体 `DefId`）。未绑定的代词必须在名称解析阶段即刻拒绝，严禁将其降级为待推断元变量交给类型推断器处理。
