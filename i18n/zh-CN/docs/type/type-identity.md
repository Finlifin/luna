# 类型身份与类型关系

**语言：** [English](../../../../docs/type/type-identity.md) · 简体中文

## Intro

两个值在内存中占据相同的字节数、拥有相同的字段排布，并不意味着它们属于同一个类型。Flurry 采用**名义类型系统（nominal type system）**，以声明身份而非底层内存结构决定类型的归属。借助名义身份，程序能够在编译期可靠地区分屏幕坐标与世界坐标、用户句柄与订单编号，以及碰巧共享相同字段集合的两个独立结构体，防止语义上毫无关系的数值在接口之间被静默混用。

与此同时，Flurry 允许程序在编译期将类型作为一等值参与计算。这就引出了名义类型系统与编译期计算交汇时的核心问题：当两个类型分别由声明、别名、包装类型、普通类型工厂或范式头构造出来时，究竟该如何判断它们是否“相等”？哪些计算应当按执行结果比较，哪些计算又必须以不可展开的范式头（normal-form head）保留其构造形态？本篇给出 Flurry 中所有类型身份来源的完整规则，并清晰划分相等、匹配、相容、子类型与实际转换这五种常被混淆的关系。

## 语法

与类型身份定义、调用和纯类型函数直接相关的局部产生式如下：

~~~text
typealias_def -> typealias id (<parameter*>)? = expr
newtype_def -> newtype id (<parameter*>)? = expr
normal_form_head_application -> expr<argument*>
application -> expr(argument*)
for_type -> for<parameter*> expr
~~~

其中，尖括号应用 `expr<argument*>` 与普通括号调用 `expr(argument*)` 在纯度、缓存、范式保留与求值时机上的完整约定见[纯性与范式](../comptime/purity-and-normal-form.md)；其余公共产生式见[全局语法](../../../../docs/grammar/syntax)。

## 正式定义

### 六类类型身份来源

Flurry 中任意类型项的语义身份均严格归属于以下六类来源之一，各类来源遵循明确且互不越界的比较规则：

| 类型来源 | 语法形式示例 | 身份规则与比较契约 |
|---|---|---|
| 独立 `struct`、`enum`、`union` 声明 | `struct UserId { value: u32 }` | 每个声明各自拥有唯一声明身份；字段或变体结构完全相同也不自动相等 |
| 同一参数化声明的应用 | `NodeIndex<storage.ref>`、`Pair<u32>` | 必须源自同一声明，且全部语义实参在各自语义域内相等；参数中的运行时依赖按对象 identity 比较 |
| `typealias` | `typealias CustomerId = UserId;` | 目标类型的完全透明别名；不引入新身份，消解后与目标类型语义相等 |
| `newtype` | `newtype ArchivedUserId = UserId;` | 建立独立名义身份；同时保持底层类型本体的大小、对齐及合法值编码契约 |
| 普通纯类型工厂调用 | `PairOf(u32)` | 按普通编译时执行与缓存模型求值，比较执行得到的最终结果类型；同一调用复用缓存结果 |
| 保留的范式应用 | `Identity<u32>`、`Tuple<u32, bool>` | 保留可观察的范式头与全部规范化实参；**绝不**通过展开范式头的函数体来化简或建立类型等式 |

围绕上述六类来源，以下五条细则构成了类型身份判定的核心边界：

#### 1. 参数比较遵循所属语义域的等式

比较同一参数化声明或同一范式头的两个应用时，必须按每个参数各自所属语义域的等式逐项判断：

- **运行时依赖参数**：依据对象的绑定身份（runtime identity）判断。两个独立的运行时对象即便当前所有字段内容完全一致，也**不足以**互相替换其对象 identity（参见[运行时依赖类型](runtime-dependent-type.md)）。
- **编译期值与形状参数**：依据值语义与 PTC 理论等式判断。例如两个形状表达式在源码中拼写不同（如 `2 + 2` 与 `4`），只要在编译期整数语义域内可证明相等，就不必因表面拼写不同而判为不等。

#### 2. 范式应用的不透明性与 `typealias` 的边界

保留的范式应用（normal-form head application）以“头身份 + 规范实参”定义自身语义，**不会**仅仅因为该范式头的函数体返回了某个参数，就与该参数建立类型相等或子类型关系。例如，对于 `pure comptime fn Identity<T: Type> -> Type { T }`，`Identity<u32>` 依然保留 `Identity` 头，`Identity<u32> == u32` 不成立。

当一个 `typealias` 指向某个范式应用时（例如 `typealias Wrapped = Identity<u32>;`），该别名同样严格遵守这一规则：`typealias` 的透明性**只消除别名本身**（`Wrapped == Identity<u32>`），绝不会借此穿透并展开 `Identity<u32>` 的范式头。

#### 3. `Tuple` 的通用范式头规则与括号语法边界

元组类型完全遵循上述通用的范式头与普通参数绑定规则，编译器**不为 `Tuple` 设立任何特异的类型身份或参数类别规则**：

- `Tuple` 通过标准库集中绑定层以普通纯编译时范式函数声明提供：
  `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;`
- 例如 `Tuple<u32, bool>` 按照该签名的常规变参收集协议，将两个元素类型收集为一个普通的 `meta.List<Type>` 值实参，并保留 `Tuple` 的范式头身份。若已有完整的类型列表 `Es`，可直接以具名赋值 `Tuple<.Es = Es>` 传入，而不必先展开再重新收集。
- 编译器在字段访问、模式解构和布局计算中使用的元素结构视图，仅用于读取元组的元素构成，**不能**替代 `Tuple` 自身的范式头类型身份，也不能通过展开头或虚构函数体方程来建立与其他类型的相等关系。
- **括号绝不因目标域是 `Type` 就自动构造元组类型**：下表清晰区分类型位置的 `Tuple<...>` 与值位置的括号表达式：

| 源码写法 | 语法与语义含义 | 是否合法作为 `Tuple` 类型 |
|---|---|---|
| `Tuple<u32, bool>` | 保留 `Tuple` 范式头的二元元组类型 | 是 |
| `Tuple<u32>` | 保留 `Tuple` 范式头的单元素元组类型 | 是 |
| `Tuple<>` | 保留 `Tuple` 范式头的空元组类型 | 是 |
| `(u32, bool)` | 包含两个 `Type` 值的普通运行时/编译期元组**值**（其类型为 `Tuple<Type, Type>`） | **否**，不能代替 `Tuple<u32, bool>` |
| `(u32)` | 普通括号分组，等价于 `u32` | 视内层类型而定，不是单元素元组类型 |
| `(u32,)` 与 `()` | 单元素元组**值**与空元组**值** | **否**，属于值而非类型 |

元组**值**的构造（如 `(10u32, true)`）与模式解构（如 `let (a, b) = pair;`）继续使用括号语法。

#### 4. 普通纯类型工厂的非单射性

普通括号调用的纯类型工厂（如 `PairOf(u32)`、`StorageFor(i32)`）按执行后的结果类型进行比较。这种求值比较具有两项重要边界：

- **不同工厂或不同输入可能产出同一个类型**：因此，编译器不能仅仅看到两个普通调用的函数名不同或实参不同，就提前断言它们的结果类型不等。
- **结果相等不能反推输入相等**：普通类型工厂通常不具备单射性（injectivity），从 `F(A) == F(B)` 逆推出 `A == B` 是不健全的推理。同时，普通调用按结果比较的这一性质，也绝不构成“展开保留范式应用的函数体”的理由。

#### 5. `for<parameter*> expr` 的语义定位

`for<parameter*> expr` 是纯编译时函数（`pure comptime fn`）的轻量语法简写。它描述从编译期参数到结果类型的映射计算，其调用方式、缓存行为与类型身份关系完全遵循对应的纯函数与范式规则；该简写**不会**引入另一套独立于现有机制之外的运行时多态（如隐式字典传递或系统 F 风格的运行时类型擦除）交付机制。

### 五种不同的类型关系

在阅读规格、设计库接口或实现类型检查器时，必须把以下五种问题严格拆开，切忌将它们混为一个模糊的“类型兼容”概念：

| 关系 | 它准确回答的问题 | 它**不会**自动给出的推论 |
|---|---|---|
| **相等（Equality）** | 两个类型项是否指代同一个语义类型？ | 不会自动生成一段任意用户转换程序 |
| **匹配（Matching）** | 受检项当前暴露的形态是否满足指定模式，并产生哪些局部绑定？ | 不会提供普通类型工厂的通用逆函数 |
| **相容（Compatibility）** | 在渐进检查上下文中，当前要求能否接纳这一未知/部分描述（如 `Any`）？ | **不蕴含**相等、**不具备**传递闭包、不保证内存表示相同 |
| **子类型（Subtyping）** | 源类型是否满足已正式定义的方向性接纳关系？ | 不自动赋予所有类型构造子默认的协变/逆变规则 |
| **转换（Conversion）** | 如何通过显式或受控隐式动作（注入、行嵌入、`as`、读取）把源值交给目标？ | 不证明源类型与目标类型相等，也不保证保留原存储身份 |

特别警惕以下三类常见的错误混用：

1. **禁止相容关系的传递合并**：`Any` 与 `u32` 相容，也与 `bool` 相容，但这绝不能借助传递性推出 `u32 == bool`，也不能把两条分支的类型偷偷合并。
2. **禁止不同子结构关系互代**：结构体字段集合的包含关系、错误行的包含关系以及 trait 成员能力的满足关系分别属于不同层次，彼此不能互相替代。
3. **禁止由转换反推身份**：某个函数调用成功接受了 `u32` 进入 `?u32`，是因为存在明确的可选成功注入转换，而不是因为 `u32 == ?u32`。

## 常见示例

### 名义结构体、`typealias` 与 `newtype` 的边界

先观察两个字段完全相同的独立结构体，以及 `typealias` 与 `newtype` 在函数调用中的行为差异：

~~~flurry
struct UserId {
    value: u32,
}

struct OrderId {
    value: u32,
}

typealias CustomerId = UserId;
newtype ArchivedUserId = UserId;

fn show_user(id: UserId) {
    println("user {}", id.value);
}

test {
    let customer = CustomerId { value: 7 }
    show_user(customer);

    let archived = (UserId { value: 8 }).as(ArchivedUserId);
    show_user(archived.as(UserId));
}
~~~

运行输出两行：`user 7` 与 `user 8`。

- `CustomerId` 是 `UserId` 的透明别名，因此用 `CustomerId { value: 7 }` 构造出的值就是 `UserId`，无需任何转换即可传给 `show_user`。
- `ArchivedUserId` 是独立身份的 `newtype`，因此从 `UserId` 构造它以及将它交还给 `show_user` 时，都必须通过 `.as(...)` 显式跨越名义边界；同时因为 `newtype` 保持底层直接表示，这种转换不增加额外字段开销。

### 拒绝示例：字段相同的独立结构体不可混用

接续上文的 `UserId` 与 `OrderId` 声明，下面的调用即使底层均为单个 `u32` 字段，也会被静态拒绝：

~~~flurry
-- 拒绝例：OrderId 与 UserId 是不同名义声明，字段相同不产生类型相等。
fn bad_order_as_user(order: OrderId) {
    show_user(order); -- 编译错误：期望 UserId，得到 OrderId
}
~~~

### 纯类型工厂的缓存复用与编译期等式验证

普通纯类型工厂按执行结果比较，并且同一纯调用复用同一缓存结果，可直接通过 `comptime { assumes ...; }` 验证：

~~~flurry
pure comptime fn PairOf(T: Type) -> Type {
    struct Pair {
        first: T,
        second: T,
    }

    Pair
}

typealias FirstPair = PairOf(u32);
typealias SecondPair = PairOf(u32);
typealias FloatPair = PairOf(f32);

comptime {
    assumes FirstPair == SecondPair;
    assumes FirstPair != FloatPair;
    assumes CustomerId == UserId;
    assumes ArchivedUserId != UserId;
}

test {
    let pair: SecondPair = FirstPair { first: 4, second: 6 }
    println("pair: {}, {}", pair.first, pair.second);
}
~~~

运行输出 `pair: 4, 6`。因为 `PairOf(u32)` 是相同的纯调用，两次求值复用同一生成的结构体身份，所以跨 `FirstPair` 与 `SecondPair` 的赋值完全合法；而 `PairOf(f32)` 传入了不同类型实参，产出的结构体拥有不同身份。

### 非单射类型工厂与不透明范式头

并非所有类型工厂都对输入保持单射。下面的 `StorageFor` 对任何输入类型都返回 `u32`：

~~~flurry
pure comptime fn StorageFor(T: Type) -> Type {
    u32
}

comptime {
    assumes StorageFor(i32) == StorageFor(f32);
}
~~~

`StorageFor(i32)` 与 `StorageFor(f32)` 的执行结果都是 `u32`，两者语义相等。因此，如果类型检查器草率地从 `F(A) == F(B)` 反推 `A == B`，就会得出 `i32 == f32` 的荒谬结论。

相比之下，保留的范式头不会展开其函数体，且 `Tuple` 类型必须用尖括号构造：

~~~flurry
pure comptime fn Identity<T: Type> -> Type {
    T
}

typealias IdentityAlias = Identity<u32>;

comptime {
    assumes IdentityAlias == Identity<u32>;
    assumes Identity<u32> != u32;
    assumes Tuple<u32, bool> != Tuple<bool, u32>;
}
~~~

对保留范式头的合法解构与参数观察详见[类型模式](type-patterns.md)。

### 拒绝示例：在类型位置误用括号构造元组类型

~~~flurry
-- 拒绝例：(u32, bool) 是包含两个 Type 值的元组值，不是 Tuple<u32, bool> 类型。
fn bad_tuple_type(pair: (u32, bool)) -> u32 {
    0
}
~~~

正确的参数类型写法是 `pair: Tuple<u32, bool>`。

### 完整元组类型构造与具名列表传参示例

由于 `Tuple` 使用普通变参收集签名 `pure comptime fn<...Es: meta.List<Type>> -> Type`，除了逐个列出元素类型外，当编译期已经持有一个完整的类型列表 `Es: meta.List<Type>` 时，推荐直接用具名赋值 `Tuple<.Es = Es>` 传入，保留同一范式头身份而不必先展开再重新收集：

~~~flurry
comptime fn make_pair_type() -> Type {
    let fields: meta.List<Type> = [u32, bool];
    Tuple<.Es = fields>
}

typealias PairFromList = make_pair_type();

comptime {
    assumes PairFromList == Tuple<u32, bool>;
    assumes Tuple<> != Tuple<u32>;
}

test {
    let value: PairFromList = (42u32, true);
    let (num, flag) = value;
    println("num: {}, flag: {}", num, flag);
}
~~~

运行输出 `num: 42, flag: true`。可以看到：

1. 类型构造始终显式使用 `Tuple<...>` 或 `Tuple<.Es = ...>`，保持单一通用的 `meta.List<Type>` 参数收集规则；
2. 运行时元组**值**的构造 `(42u32, true)` 与模式解构 `let (num, flag) = value;` 继续使用简洁的括号语法；
3. `PairFromList` 与 `Tuple<u32, bool>` 拥有完全相同的规范头与列表实参，因此语义相等。

### 拒绝示例：试图从普通纯工厂的结果相等反推输入相等

接续前文的 `StorageFor` 定义：

~~~flurry
-- 拒绝例：StorageFor(A) == StorageFor(B) 不蕴含 A == B。
fn bad_injective_assumption(a: A) -> B
where
    A,
    B,
    requires StorageFor(A) == StorageFor(B),
{
    a -- 编译错误：无法从普通纯工厂结果相等证明 A == B
}
~~~

由于 `StorageFor` 对任意 `A`、`B` 都返回 `u32`，`StorageFor(A) == StorageFor(B)` 恒成立却无法给出关于 `A` 与 `B` 之间关系的任何证据。

### 关系误用对照清单

下表进一步总结在实际编写泛型代码时容易混淆的五类边界判定：

| 常见场景 | 实际成立的关系 | 绝不能由此推导的结论 |
|---|---|---|
| `x: u32` 传入 `?u32` 参数 | 成功注入转换（Conversion） | `u32 == ?u32` 或 `u32` 可直接访问 `?u32` 的方法 |
| `x: u32` 与 `y: bool` 分别满足 `Any` | 各自与 `Any` 相容（Compatibility） | `u32 == bool` 或两分支可无统一表示地合并 |
| `newtype WorldPos = Pos;` | 底层直接表示兼容 + 显式 `.as(...)` 转换 | `WorldPos == Pos` 或 `WorldPos` 自动继承 `Pos` 的方法 |
| `typealias ScreenPos = Pos;` | 语义相等（Equality） | 若目标为 `Identity<Pos>`，消除别名后仍不展开 `Identity` 头 |
| `StorageFor(i32) == StorageFor(f32)` | 普通工厂执行结果相等（Equality） | `i32 == f32` 或可对 `u32` 反推 `StorageFor` 参数 |

## 与 Rust / Zig / C / C++ 的关键差异

| 语言机制 | 对应关系 | 阅读 Flurry 时需要注意的差异 |
|---|---|---|
| Rust `type` alias 与 C++ `using` alias | 都提供已有类型的透明名称 | 可直接对应 Flurry 的 `typealias`；而建立隔离名义接口在 Flurry 中由 `newtype` 承担，且 `newtype` 明确承诺保持底层类型的直接表示契约（无需像 Rust 元组结构体那样通过 `.0` 拆装布局属性）。[Rust type alias](https://doc.rust-lang.org/reference/items/type-aliases.html)、[C++ alias](https://eel.is/c++draft/temp.alias) |
| C `typedef` | 仅声明同义名称，不建立独立类型 | 与 `typealias` 类似，但 C 中缺乏一等类型计算与名义 `newtype` |
| Zig `comptime` 类型函数 | 通过编译期执行返回 `type` 值 | 可类比 Flurry 的普通纯类型工厂 `PairOf(u32)`；但不能据此推导 Flurry 的保留范式头（`expr<...>`）及其不展开函数体的匹配规律，基础对照见[总览](index.md#与-rust--zig--c--c-的关键差异) |

## 运行时实现设计引导

名义类型身份的核心作用是在编译期隔离接口与分派规则，**绝不**要求每个运行时值都在内存中携带一份类型编号。具体交付遵循以下原则：

1. **`newtype` 的表示复用与操作独立**：`newtype` 承诺与底层类型共享本体大小、对齐与合法值编码，后端可以直接复用相同的内存布局与寄存器传递约定；但其关联的方法入口、trait 实现选择与资源清理责任仍须按 `newtype` 自身的名义身份独立确定。
2. **禁止先擦除再反推**：在跨接口传递 `newtype` 值时，检查与降码的正确顺序必须是：**目标接口要求 -> 允许的转换（如 `.as(...)`） -> 目标交付表示**。绝不能先擦除名义身份，再根据底层都是 32 位整数去倒推某个接口可用。
3. **跨边界 ABI 身份的正交机制**：当程序需要在独立编译会话、不同包或不同版本边界之外标识具体类型（例如错误限定类型 `!E T` 的错误分支标签或未来稳定的二进制接口）时，Flurry 使用独立的 128 位 Merkle 摘要（见 [Type ID（不稳定）](type_id.md)）。这属于 ABI 级摘要身份，与编译期的语义类型相等判断保持严格正交。

## 编译器实现引导

为避免类型相等、范式头观察和底层布局相互污染，编译器内部建议将以下三类信息分开存储：

- **语义身份（Semantic Identity）**：声明 ID、规范实参、运行时依赖身份与等式类；交给共享等式层维护。
- **头形状来源（Head Shape Provenance）**：记录某个类型项以何种范式头构造而来；必须绑定到具体适用对象与来源，**严禁**沿着所有语义等式无条件传播（防止把 `StorageFor(i32)` 的头信息错误传播给 `u32` 或 `StorageFor(f32)`）。
- **表示描述（Representation / Layout Plan）**：尺寸、对齐、偏移与编码规则；独立于等式判断按需计算。

### 语义类型比较算法

比较两个类型项 `L` 与 `R` 是否语义相等时，建议严格遵循以下五步算法：

1. **消解透明别名与受控求值**：剥离外层 `typealias`；若结果为保留的范式应用，则保持该范式项不动；若结果为普通纯类型工厂调用，则按普通编译时执行与有效缓存取得其求值结果。
2. **比较名义项与语义实参**：若两边均为同一名义声明（`struct`/`enum`/`union`/`newtype`）的应用，先核对声明身份，再按各参数所属语义域递归比较实参（运行时依赖参数比较绑定 identity，而非值内容）。
3. **应用构造子等式与受限单射反推**：对具备正式构造规律的类型项（如指针、可选、错误行、效应行、函数类型及已确认为自由且单射的范式头）应用其结构等式；**只对明确自由且单射的构造子**反推参数相等，绝不对普通类型工厂反推输入相等。
4. **交由 PTC 或阶段允许的续算**：对剩余项向 PTC 提交等式证明目标，或在当前阶段允许时继续求值待求值项；**严禁**为建立类型等式而展开范式头的函数体。
5. **诚实保留未决状态**：无法证明相等时返回 `Unknown`（保留未决）；只有具备明确不等证据（如不同名义声明、不同已知构造头、已证不等的实参）时才断言不等。

### 实现防错要点

- **哈希只是索引，不是等式证明**：intern 表与缓存哈希用于快速定位已知完全相同的结构项；包含符号参数或未决表达式的项，绝不能仅仅因为当前哈希键不同就被永久判为“类型不等”。
- **递归比较的访问集合管理**：比较可能自引用的类型图时，必须维护成对访问记录 `(L, R)` 以保证终止；需谨记“已访问过某对节点”仅防止无限循环，并不在缺乏共归纳依据时自动证明任意递归结构无条件相等。
