# newtype 与 typealias

**语言：** [English](../../../../../docs/type/user-defined-types/newtype-and-typealias.md) · 简体中文

## Intro

在类型建模中，开发者经常面临两种截然不同的工程需求：

- **`typealias`（透明类型别名）**：为已有类型或复杂的编译期类型计算结果起一个易读的新名字，**不引入新的类型身份**。别名与目标类型在类型系统中完全相等，可无条件互换。
- **`newtype`（名义包装类型）**：在保持与底层类型**直接物理表示等价**的前提下，创建一个在类型系统中完全独立区分的新名义类型。

这种“零成本抽象边界”的思想源自 Haskell 的 `newtype` 概念：在不引入任何运行时内存或指令开销的前提下，于类型检查阶段建立严格的身份隔离，从而在编译期拦截语义不同但底层表示相同的值（如用户编号与订单编号、物理坐标与屏幕坐标、毫秒与微秒）之间的意外混用。

选择准则非常清晰：
- 当程序希望**防止两个底层编码相同的概念互相混用**、或需要为某个领域概念建立专属方法与不变量边界时，使用 `newtype`；
- 当程序仅仅希望**简化复杂类型拼写**、给参数化类型特化结果命名、或作为模块重导出便利名称时，使用 `typealias`。

## 语法

以下是透明类型别名、名义包装类型以及显式表示转换的核心语法产生式：

~~~text
typealias_def -> typealias id (<parameter*>)? = expr
newtype_def -> newtype id (<parameter*>)? = pub? expr
as_expr -> expr.as(expr)
~~~

语法成分说明如下：

| 语法形式 | 语义角色 | 关键细节 |
|---|---|---|
| `typealias Name = Target;` | 无参透明别名 | `Name` 与 `Target` 语义完全相等 |
| `typealias Name<params...> = Expr;` | 参数化透明别名 | 支持类型参数、值参数、命名默认参数及形成约束 |
| `newtype Name = Underlying;` | 模块内私密表示的名义新类型 | 底层表示默认仅在定义模块及其子模块内可通过 `.as(...)` 包装／拆包 |
| `newtype Name = pub Underlying;` | 跨模块公开表示的名义新类型 | 显式向外部模块开放强类型双向表示转换 `.as(...)` |
| `newtype Name<params...> = pub? Underlying;` | 参数化名义新类型 | 支持类型参数、依赖前序 `Type` 的值参数及默认值 |
| `value.as(TargetType)` | 显式表示转换表达式 | 沿单条直接声明的表示边完成包装或拆包 |

参数列表（位置参数、命名可选默认参数 `.id: T = default`、约束等）与类型表达式均沿用全局语法。

## 正式定义

### 1. `typealias` 的身份与展开语义

1. **零新增类型身份**：`typealias` 绝不创建新的名义类型身份。任何涉及别名名称的等价比较、trait 解析、成员投影和函数签名匹配，在语义上都指向其展开后的目标类型。
2. **参数化别名的计算与身份**：参数化 `typealias` 的目标类型仍完全按照其右侧类型表达式的计算规则与类型身份规则确定。别名本身不会抹除右侧表达式原有的名义身份，也不会展开右侧的 normal-form 头。
3. **纯类型工厂缓存模型不变**：纯编译期类型工厂的重复调用原本就遵循语言既定的求值缓存与结果复用规则；用 `typealias` 为某个类型工厂调用命名，不会改变该工厂的求值语义或缓存模型。

### 2. `newtype` 的名义身份与物理表示保证

1. **独立名义身份**：每一个 `newtype` 声明都拥有独立于其底层类型以及其他一切 `newtype` 声明的名义身份。即使两个 `newtype` 包装了完全相同的底层类型，它们彼此之间也不相等，且都不能直接传给期望底层类型或另一 `newtype` 的位置。
2. **直接表示等价保证**：`newtype` 严格保持与底层类型本体相同的**内存大小（size）、对齐（alignment）与合法值编码域**。
3. **不推广为任意同大小互转**：上述布局保证仅沿声明所建立的**直接表示边（`Name <-> Underlying`）**成立，绝不能由此推导出“任意两个大小和对齐相同的类型都可以通过 `.as(...)` 互相转换”。
4. **严格接口隔离（零隐式继承）**：`newtype` **不继承**底层类型的以下任何能力：
   - 底层结构体的字段访问与结构体构造语法；
   - 底层枚举的变体构造与模式匹配；
   - 底层类型的固有方法；
   - 底层类型的 trait 实现（包括算术、比较、序列化或分类性质）。
   若要为 `newtype` 提供方法或 trait，必须在 `newtype` 自身之上独立编写 `impl`，并遵守各自的语义契约。

### 3. 包装／拆包可见性与资源安全边界

`newtype` 的表示转换 `.as(...)` 受到严格的模块封装与资源（`Linear` / `Drop`）契约约束，绝不允许通过类型转换破坏封装不变量或跳过资源清理：

| 场景 | 允许包装／拆包的范围 | 语义与安全约束 |
|---|---|---|
| 普通 `newtype Name = Underlying;` | 仅限**定义模块及其子模块**内部 | 外部模块不可直接调用 `.as(Name)` 或 `.as(Underlying)`，从而保护领域构造不变量 |
| 透明表示 `newtype Name = pub Underlying;` | 允许**跨模块**显式调用 `.as(...)` | 显式声明对外公开强类型表示边界，仍需显式转换，不隐式降级为底层类型 |
| 实现 `Linear` 的 `newtype` | **仅限定义模块内**执行包装与拆包 | 即使底层类型普通，外部模块也必须通过定义模块提供的公开接口构造与消费该线性资源 |
| 实现 `Drop` 的 `newtype` | 安全区禁止用 `g.as(Underlying)` 静默拆包 | 防止通过拆包绕过 `newtype` 自身声明的 `Drop.drop` 析构逻辑；需按资源契约显式处置 |

### 4. `typealias` 与 `newtype` 核心语义十维对照表

下表将两者在类型系统、布局、接口与可见性上的全部差异集中对比，方便工程选型与规范审计：

| 对比维度 | `typealias` | `newtype` |
|---|---|---|
| 类型身份（Type Identity） | 透明同义词，与目标类型完全相等 | 独立名义类型身份，与底层类型及其他 `newtype` 均不等 |
| 物理大小与对齐 | 与目标类型相同 | 保证与直接底层类型本体相同（不推广为任意同大小互转） |
| 合法值编码域 | 与目标类型相同 | 保持直接底层类型的合法值编码 |
| 字段／变体／方法继承 | 完全透传目标类型的全部成员与方法 | **零隐式继承**，必须显式拆包或独立定义 `impl` |
| Trait 实现继承 | 完全复用目标类型的 trait 实现 | **零隐式继承**，须为 `newtype` 独立编写 `impl` |
| 标量／结构 PTC 分类 | 与目标类型一致 | 不因底层是整数就自动获得整数分类或接口 |
| 表示转换 `.as(...)` 需求 | 无需转换，直接互换 | 必须沿直接声明表示边显式调用 `.as(...)` |
| 跨模块表示封装 | 不引入封装边界，不改变原成员可见性 | 默认仅定义模块及子模块可包装／拆包；`pub Underlying` 显式公开表示边 |
| `Linear` / `Drop` 资源边界 | 沿用目标类型的资源契约 | `Linear` 包装拆包限定义模块内；`Drop` 在安全区禁止静默拆包跳过析构 |
| Normal-form 头展开 | 绝不展开右侧的 normal-form 头 | 绝不展开底层或参数中的 normal-form 头 |

## 常见示例

### 示例 1：名义隔离与透明别名的基本对比

下面将普通计数定义为透明别名 `Count`，而将用户编号与订单编号定义为两个独立的 `newtype`。三者在底层都是 `u32`，但接口边界截然不同：

~~~flurry
typealias Count = u32;
newtype UserId = u32;
newtype OrderId = u32;

fn show_user(id: UserId) {
    println("user {}", id.as(u32));
}

fn show_order(id: OrderId) {
    println("order {}", id.as(u32));
}

test {
    let count: Count = 42;
    let user = count.as(UserId);
    let order = count.as(OrderId);

    show_user(user);
    show_order(order);
}
~~~

运行测试输出：

~~~text
user 42
order 42
~~~

两个函数在内部显式通过 `.as(u32)` 回到 `u32` 以接入底层打印接口；调用点交出 `user` 与 `order` 后不再继续使用已移动的包装值。

对照以下两段静态拒绝示例（各自独立于上面的合法程序）：

~~~flurry
-- 拒绝 1：OrderId 与 UserId 是两个独立的名义类型，不能互传
test {
    let order = 42u32.as(OrderId);
    show_user(order);
}

-- 拒绝 2：Count 只是 u32 的透明别名，不具备 UserId 身份
test {
    let count: Count = 42;
    show_user(count);
}
~~~

`Count` 没有建立新身份，等价于 `u32`；`OrderId` 拥有独立于 `UserId` 的名义身份。两者都不能仅仅因为位宽都是 32 位就充当 `UserId`。

### 示例 2：表示关系不自动继承字段与方法

为结构体建立 `newtype` 后，底层结构体的方法与字段不会自动透传到新类型上：

~~~flurry
struct Point {
    x: i32,
    y: i32,

    fn horizontal(self) -> i32 {
        self.x
    }
}

newtype ScreenPoint = Point;

test {
    let screen = (Point { x: 12, y: 8 }).as(ScreenPoint);
    println("x: {}", screen.as(Point).horizontal());
}
~~~

运行测试输出 `x: 12`。调用方必须先通过 `.as(Point)` 显式取得 `Point` 视角，才能调用 `Point.horizontal`。下面的直接调用会被静态拒绝：

~~~flurry
-- 拒绝：ScreenPoint 不继承 Point 的固有方法或字段访问
test {
    let screen = (Point { x: 12, y: 8 }).as(ScreenPoint);
    let bad = screen.horizontal();
}
~~~

### 示例 2.5：模块封装边界（`Underlying` vs `pub Underlying`）与 `Linear`/`Drop` 资源保护

下面的对比展示了默认私密表示与 `pub` 透明表示在跨模块使用时的不同行为，以及资源类型在拆包上的安全护栏：

~~~flurry
-- 模块 token 中定义：
pub newtype OpaquePort = u16;      -- 仅 token 模块及其子模块允许 .as(OpaquePort) / .as(u16)
pub newtype OpenPort = pub u16;    -- 外部模块也可显式调用 .as(OpenPort) 与 .as(u16)

pub fn make_opaque_port(raw: u16) -> ?OpaquePort {
    if raw == 0u16 {
        null
    } else {
        raw.as(OpaquePort)
    }
}

pub fn opaque_port_raw(port: OpaquePort) -> u16 {
    port.as(u16)
}
~~~

在模块 `token` 之外的调用方代码中：

~~~flurry
-- 合法：OpenPort 显式声明了 pub u16，外部模块可执行双向强类型表示转换
fn use_open_port(raw: u16) -> u16 {
    let port = raw.as(OpenPort);
    port.as(u16)
}

-- 拒绝：OpaquePort 的底层表示未标 pub，外部模块不得绕过 make_opaque_port 直接包装或拆包
fn bypass_opaque_port_bad(raw: u16) -> OpaquePort {
    raw.as(OpaquePort)
}
~~~

对于携带资源契约的 `newtype`，规则进一步收紧：
- **实现 `Linear` 的 `newtype`**：包装与拆包严格限制在定义模块内部执行，外部模块必须经由公开工厂构造，并通过公开消费函数显式终结，防止线性义务在跨模块拆包时被悄悄丢弃；
- **实现 `Drop` 的 `newtype`**：在安全代码中禁止通过 `guard.as(Underlying)` 静默拆包，因为一旦把 `guard` 变成底层类型，原本附着在 `newtype` 上的 `Drop.drop` 就会被静默跳过，导致句柄或锁泄漏。

~~~flurry
-- 拒绝：若 FileHandle 实现了 Drop，安全区不允许通过 .as(i32) 静默跳过 Drop.drop
fn leak_handle_bad(handle: FileHandle) -> i32 {
    handle.as(i32)
}
~~~

### 示例 3：容器内部声明的表示类型（捕获外层参数与 `Self`）

声明在泛型结构体或枚举内部的 `typealias` 与 `newtype`，可以直接在右侧表示中引用外层容器的类型参数或 `Self`。这些内部声明会随着所属容器的每一次实例化一起实例化，编译器**绝不会**把不同容器实例里的内部类型合并成同一个仅有裸名称的类型：

~~~flurry
struct Holder where T {
    value: T,

    typealias Payload = T;
    newtype Wrapped = Payload;

    fn get(self) -> T {
        let wrapped = self.value.as(Wrapped);
        wrapped.as(Payload)
    }
}

fn run() -> bool {
    Holder<bool> { value: true }.get()
}
~~~

剖析此处的关键机制：
- `Wrapped` 虽然没有声明自己的显式泛型参数，调用处也无需手写 `Wrapped<T>`，但编译器内部的名义实参列表仍完整保留了所属容器实例 `Holder<T>` 的环境，供底层表示实例化与类型身份比对使用；
- `Holder<bool>.Wrapped` 与 `Holder<u32>.Wrapped` 是两个不同的类型；
- 如果某个内部 `newtype` 将表示写成 `Self`，那么 `Self` 指向的是所属的完整实例 `Holder<T>`，其包装与拆包依然各自只跨越一条直接表示边。

### 示例 4：公开内部类型的参数化容器投影与可见性边界

当容器内部的类型成员标记为 `pub` 时，外部代码可以通过实例化后的容器进行成员投影，外层容器实参与成员自身实参按各自层级分别填写：

~~~flurry
struct Tagged where Context {
    pub typealias Payload = Context;
    pub newtype Wrapped<T> = T;
}

fn accept(value: Tagged<bool>.Payload) -> Tagged<bool>.Wrapped<bool> {
    value.as(Tagged<bool>.Wrapped<bool>)
}

fn run() -> bool {
    accept(true).as(bool)
}
~~~

即使 `Tagged<bool>.Wrapped<bool>` 与 `Tagged<char>.Wrapped<bool>` 的底层表示都是 `bool`，它们依然携带**不同的外层实例环境**（`Context = bool` vs `Context = char`），因此属于两个互不相等的名义类型：

~~~flurry
-- 拒绝：外层容器实例环境不同（bool vs char），两者类型不相等
fn mix_parent_context_bad(value: Tagged<char>.Wrapped<bool>) -> Tagged<bool>.Wrapped<bool> {
    value
}
~~~

此外，成员类型的可见性依然严格受成员自身的可见性修饰符和外层容器的公开入口约束，向外部提供泛型实参绝不能绕过 `private` 或 `package` 可见性边界。

### 示例 5：透明别名保留容器成员、实例环境与链式投影

给已实例化的容器或参数化容器起一个透明 `typealias`，其成员查找与实例环境保持完全透明一致：

~~~flurry
typealias FlagTag = Tagged<bool>;

fn preserve(value: FlagTag.Wrapped<bool>) -> Tagged<bool>.Wrapped<bool> {
    value
}
~~~

`FlagTag.Wrapped<bool>` 与 `Tagged<bool>.Wrapped<bool>` 完全相等。`typealias` 既不会重新声明一个新的 `Wrapped`，也不会把原容器中私有成员意外暴露为公开成员；若 `Wrapped` 带有成员默认参数，这些默认值依然在 `Tagged<bool>` 的环境中解释。

透明别名同样可以接收来自 `comptime` 计算的 `Type` 实参，或连续串接多层容器成员投影：

~~~flurry
typealias Tag<Context> = Tagged<Context>;

comptime fn WrappedType(context: Type, value: Type) -> Type {
    Tag<context>.Wrapped<value>
}

struct Catalog where Context {
    pub typealias Selected = Tagged<Context>;
}

comptime fn SelectedType(context: Type, value: Type) -> Type {
    Catalog<context>.Selected.Wrapped<value>
}
~~~

链式投影遵循严格的逐层求值与形成契约：
1. 每一层投影都在该层实际选定的具体容器环境中解析成员；
2. 展开透明别名**不会重复调用**产生外层 `Type` 值的编译期函数；
3. 展开透明别名**绝不会省略**别名自身或容器声明的形成条件检查；
4. 只有外层容器的类型构造与形成检查全部通过后，才会继续求值下一层的成员实参。

### 示例 6：从 `comptime` 函数调用结果与局部函数常量投影成员

当容器类型本身来自一次 `comptime` 函数调用时，类型位置先执行该调用得到已完成的 `Type` 值，再从该结果容器上选取类型成员：

~~~flurry
comptime fn SelectTag(flag: bool) -> Type {
    if flag { Tagged<bool> } else { Tagged<char> }
}

fn character(value: SelectTag(false).Payload) -> char {
    value
}
~~~

此处必须严格区分**执行普通 `comptime fn` 取得已完成 `Type` 值**与**展开 normal-form 头**：
- `SelectTag(false)` 经过编译期求值产出具体类型 `Tagged<char>`，随后以 `Tagged<char>` 的身份与原有访问权限查找成员 `Payload`，得到 `char`；
- 这**不等同于**展开一个 normal-form 头：即使某个保留的 normal-form 类型函数的函数体返回 `Tagged<T>`，类型检查器也不能因此擅自展开该头去查找 `Tagged<T>` 的成员。

已经完成绑定的局部 `const` 函数常量同样保留工厂的 `comptime` 调用类别：

~~~flurry
fn preserve_flag(value: bool) -> bool {
    const Factory = SelectTag;
    let preserved: Factory(true).Payload = value;
    preserved
}
~~~

### 示例 7：动态 `Type` 实参的求值顺序与作用域隔离

外层容器实参与内部成员实参都可以由 `comptime` invocation 中的动态计算产生：

~~~flurry
comptime fn Wrapped(context: Type, value: Type) -> Type {
    Tagged<context>.Wrapped<value>
}
~~~

其求值与作用域规则精确界定如下：

| 规则维度 | 规范行为 |
|---|---|
| 层级顺序 | 先求得并完整检查外层 `Tagged<context>`，通过后再构造成员 `.Wrapped<value>` |
| 实参求值次数 | 每一层的显式实参严格按源码书写顺序**各求值一次**；随后按参数声明顺序补全默认参数，默认参数可直接读取前面已求得的输入 |
| 短路与错误保护 | 若外层形成检查失败，或外层实参通过控制流提前返回，则成员实参完全不执行 |
| 延迟形成检查 | 名义构造完整保留声明的形成条件；依赖动态输入的 trait bound 在实际 `Type` 值求得后立刻检查，只有检查通过才会产出有效类型值 |
| 词法作用域 vs 容器作用域 | **显式成员实参**在**调用者的词法环境**中解释；**成员默认值与成员主体**在**选定的目标容器环境**中解释。因此在 `Tagged<T>` 内部书写 `Tagged<bool>.Wrapped<T>` 时，显式传入的 `T` 仍指代调用者自身的泛型参数 `T`，而不会被选定容器 `Tagged<bool>` 的 `bool` 替换；成员定义体中的 `Self` 则精确指向已经构造并检查完成的外层类型值 |

下面用具体代码示例展示“调用者词法作用域”与“目标容器实例作用域”的精确边界：

~~~flurry
struct ScopedBox where T {
    pub newtype Member<U, .same_as_outer: Type = T> = U;

    fn rewrap(value: T) -> ScopedBox<bool>.Member<T> {
        -- 外层选定 ScopedBox<bool>（容器环境 T = bool）；
        -- 显式实参 <T> 在调用者词法环境解释（指向外层 ScopedBox<T> 的 T）；
        -- 省略的默认参数 .same_as_outer 在选定容器环境解释（等于 bool，而非调用者的 T）。
        value.as(ScopedBox<bool>.Member<T>)
    }
}
~~~

### 示例 8：外层值参数决定成员参数类型，以及完整结构体值作为 `newtype` 参数

外层容器的值参数可以直接决定内部成员参数所需的类型域：

~~~flurry
struct Config where enabled: bool { flag: bool }

struct Holder where enabled: bool {
    pub newtype Wrapped<config: Config<enabled>> = bool;
}

comptime fn Build() -> Type {
    Holder<true>.Wrapped<Config<true> { flag: true }>
}
~~~

在这里，选定外层实例 `Holder<true>` 后，成员 `Wrapped` 的参数类型域即被替换为 `Config<true>`。如果改传 `Config<false> { flag: true }`，即便 `Config<true>` 与 `Config<false>` 的字段布局完全一致，也会因为类型域不匹配而被拒绝。当外层的布尔实参来自一次 `comptime` 调用时，编译器只求值该外层实参一次，随后依据实际布尔值检查成员实参，绝不会把调用者自身的 `enabled` 混同为被选定实例的 `enabled`。

完整结构体值同样可以直接作为 `newtype` 的值参数，并在固有 `impl` 的方法体中读取：

~~~flurry
struct Settings { enabled: bool }
newtype Packet<settings: Settings> = bool;

impl Packet<settings> where settings: Settings {
    fn read(self) -> bool { self.as(bool) and settings.enabled }
}

fn run() -> bool {
    true.as(Packet<Settings { enabled: true }>).read()
}
~~~

剖析调用过程：
- `settings` 是从接收者类型身份 `Packet<Settings { enabled: true }>` 静态推导出的完整编译期结构值；
- 候选实现匹配与最终证据检查都会核对 `settings` 对应的结构体声明布局与每个字段的类型；
- 方法体直接读取该实例已经绑定的 `settings` 参数，**不会**在运行时或每次方法调用时重新执行 `Settings { enabled: true }` 的构造表达式。

同时须牢记一条定义端不变量：**容器内部定义的形成条件会自动继承外层容器已经声明的类型前提**；调用点恰好传入一个满足约束的具体类型，绝不能用来掩盖或弥补泛型定义本身缺失前置约束的错误。

~~~flurry
trait ValidKey {}
impl ValidKey for u32 {}

struct CheckedOuter where K :- ValidKey {
    -- 合法：内部 newtype 自动继承外层已声明的前提 K :- ValidKey
    pub newtype KeyWrap = K;
}

struct UncheckedOuter where K {
    -- 拒绝（若此处引用需要 K :- ValidKey 的目标）：
    -- 不能因为调用者稍后恰好实例化 UncheckedOuter<u32> 而放过定义端缺失的约束。
}
~~~

### 示例 9：透明别名的动态形成条件检查

当透明别名声明了参数约束（如 trait bound）时，即使实参来源于 `comptime` 函数中的动态 `Type` 计算，该形成条件也绝不会消失：

~~~flurry
trait Allowed {}
impl Allowed for bool {}

typealias Accepted<T :- Allowed> = T;
typealias PhantomAccepted<T :- Allowed> = u32;

comptime fn AcceptedType(value: Type) -> Type {
    Accepted<value>
}

comptime fn PhantomType(value: Type) -> Type {
    PhantomAccepted<value>
}
~~~

行为边界如下：
- `AcceptedType(bool)` 满足 `bool :- Allowed`，形成检查通过后展开主体得到 `bool`（且不增加额外类型身份）；
- 若传入未实现 `Allowed` 的类型（例如 `AcceptedType(char)`），invocation 在**展开别名主体之前**即宣告失败；
- 显式实参与默认参数先按次序各求值一次，形成检查通过后再展开主体。这与“只检查最终展开结果”有本质区别——即使别名主体根本没有使用受约束参数（如 `PhantomAccepted<char>` 的右侧是常量 `u32`），编译器也绝不能跳过 `char :- Allowed` 的形成条件校验，`PhantomType(char)` 依然必须失败。

## 作为 comptime 输入

`newtype` 值完全可以作为普通运行时函数的显式 `comptime` 参数输入。省略的默认值、引用前序参数的默认别名以及计算型展开包，都会原样保留 `newtype` 的名义包装身份；当编译器实例化该函数并消除 `comptime` 参数槽时，生成的实例身份键（instance key）依然完整记录包装声明、类型实参以及底层表示值：

~~~flurry
newtype Flag = bool;
newtype Policy = Flag;

comptime fn make_policy() -> Policy {
    false.as(Flag).as(Policy)
}

fn enabled(
    comptime .policy: Policy = true.as(Flag).as(Policy),
    comptime .alias: Policy = policy,
) -> bool {
    alias.as(Flag).as(bool)
}

fn default_enabled() -> bool { enabled() }
fn configured_enabled() -> bool { enabled(.policy = make_policy()) }
~~~

`default_enabled()` 返回 `true`，`configured_enabled()` 返回 `false`。在整个阶段传递中：
- `Policy`、`Flag` 与 `bool` 在冻结（frozen）的 `comptime` 输入中保持各自独立的类型身份，多层包装层次绝不会因为底层同为 `bool` 而坍缩；
- 泛型运行时函数在取得具体类型实参后，同样可以调用返回 `newtype` 的编译期工厂，再将结果交付给对应的运行时特化实例；
- **Staging 校验规则**：staging 阶段读取经类型检查的 `newtype` 表示声明，严格区分包装方向（`Underlying -> Name`）与解包方向（`Name -> Underlying`），并逐层核对每一步的表示类型。若目标类型没有合法表示声明、表示类型不匹配或转换方向不成立，则拒绝构造实例键——绝不能仅凭目标看起来像一个名义类型就把普通 `.as(...)` 当成包装。同时，表示查询绝不展开普通的 normal-form 头；

下表列出 staging 阶段处理 `.as(...)` 表示转换时的四类校验路径：

| 转换步骤 | 核对内容 | 通过／拒绝结果 |
|---|---|---|
| `true.as(Flag)`（包装） | 读取 `Flag` 的已检查表示声明 `= bool`，核对源类型 `bool` 与方向 `Underlying -> Name` | 通过，构造保留 `Flag` 身份的冻结值 |
| `policy.as(Flag)`（解包） | 读取 `Policy` 的已检查表示声明 `= Flag`，核对源类型 `Policy` 与方向 `Name -> Underlying` | 通过，解包一层并保留 `Flag` 身份 |
| `policy.as(bool)`（跨多层直跳） | `Policy` 的直接表示边指向 `Flag` 而非 `bool` | 拒绝：必须逐层沿直接声明表示边解包（`policy.as(Flag).as(bool)`） |
| `value.as(OpaqueNFHead<bool>)` | 目标是未展开的 normal-form 头，不具有直接 `newtype` 表示边 | 拒绝：绝不展开 normal-form 头来伪造表示边 |

- **携带回调的 `newtype` 与资源阶段边界**：包装了具名 `comptime` 回调的 `newtype` 可以参与调用点类型计算，且回调依赖会递归保留。但这**绝不会**让捕获可变环境的闭包获得不可变快照表示；可变闭包、指针以及非平凡资源在跨阶段交付时，依然严格服从各自的内存效应与 `Splice` 阶段规则。

~~~flurry
pure comptime fn choose_width(wide: bool) -> Type {
    if wide { u32 } else { u8 }
}

newtype WidthSelector = pure comptime fn(bool) -> Type;

comptime fn ApplySelector(selector: WidthSelector, wide: bool) -> Type {
    (selector.as(pure comptime fn(bool) -> Type))(wide)
}

test {
    const SELECTOR: WidthSelector = choose_width.as(WidthSelector);
    assumes ApplySelector(SELECTOR, true) == u32;
    assumes ApplySelector(SELECTOR, false) == u8;
}
~~~

在此例中，`WidthSelector` 包装了一个具名 `pure comptime` 函数，能够安全参与调用点类型计算并递归追踪其依赖；而如果一个 `newtype` 包装的是捕获了可变局部状态或指针的运行时闭包，staging 仍按既有的内存与阶段规则拒绝将其冻结为跨阶段不可变快照。

## 与 Rust / Zig / C / C++ 的关键差异

| 语言 | 别名与新类型机制 | 与 Flurry `typealias` / `newtype` 的关键差异 |
|---|---|---|
| Rust | `type Alias = T;` 与单字段元组结构体 `struct Id(u32);` | Rust 的 `type` 别名与 `typealias` 类似（见 [Rust type aliases](https://doc.rust-lang.org/reference/items/type-aliases.html)）；但 Rust 元组结构体默认不保证与单字段布局完全相同，需显式附加 `#[repr(transparent)]`（见 [Rust type layout](https://doc.rust-lang.org/reference/type-layout.html)），且不提供原生参数化依赖值域的 `newtype` 表示边 |
| C++ | `using Alias = T;` / `typedef` 与单成员包装 `struct` / `enum class` | 模板别名与 `typealias` 对应（见 [C++ alias templates](https://eel.is/c++draft/temp.alias)）；包装类是否与底层类型保持 ABI 透明等价需视目标调用约定与平凡性规则而定 |
| C | `typedef` | 仅提供透明类型同义词，缺乏零开销名义强类型隔离构造 |
| Zig | `const Alias = T;` 与 `enum(u32) { _ }` / 包装 `struct` | 类型是一等 `comptime` 值，可直接给类型值命名；但无专门的 `newtype = pub? Underlying` 可见性封装与直接表示边契约 |

Flurry 的 `newtype` 同时将**直接物理表示等价**、**严格接口与成员隔离**以及**可控的模块表示可见性**统一到单一一等语言构造之中。

## 运行时实现设计引导

1. **复用底层存储布局，不复用未声明行为**：后端允许 `newtype` 直接复用其底层类型的物理大小、对齐、寄存器传递类别与内存表示，但绝不能因此复用底层类型未经声明的函数入口、虚表或 trait 方法实现。
2. **零指令转换仍维持静态身份边界**：在大多数目标上，合法的包装与拆包 `.as(...)` 可以降码为零条机器指令（纯静态类型视图切换）；但无论最终是否生成实际指令，中端与 IR 层在类型检查与验证完成之前都必须清晰保留此次名义身份变化，确保不绕过封装可见性、`Linear` 或 `Drop` 契约。

## 编译器实现引导

### 1. 基本表示边与最低验收基线

在语义模型中，`typealias` 解析到其规范目标类型，而 `newtype` 在符号表中保存**独立声明身份**与一条指向直接底层类型的**表示边（representation edge）**。结构字段查找、方法解析与 trait 解析**绝不能**无条件穿透这条表示边。类型等式检查、布局查询、`.as(...)` 转换与成员解析各自通过受控查询接口按需访问信息。

基础实现验收必须同时覆盖六项基本契约：
1. `typealias` 与目标类型相等；
2. `newtype` 与底层类型及其他 `newtype` 不等；
3. `newtype` 与底层类型物理布局（大小、对齐）一致；
4. 字段与方法不继承；
5. trait 实现不自动继承；
6. 合法可见范围内的双向 `.as(...)` 转换正常工作，非法跨模块或破坏 `Linear`/`Drop` 的转换被拒绝。

### 2. `SemanticPool` / FCU 的有序参数域与值子句

共享 `SemanticPool` 与 FCU 中的 `newtype` 描述保存**有序参数域（ordered parameter domain）**，能够精确区分 `Type` binder 与 `comptime` value binder：

- **依赖前序 `Type` 参数**：后续值参数的域可以引用排在它前面的 `Type` 参数（例如 `newtype Tagged<T, tag: T> = T;`）；
- **声明合法性校验**：未声明的参数引用、前向引用、sort 不匹配（例如把值当类型域）以及域数量不匹配均在声明检查阶段拒绝；
- **表示替换与身份隔离**：实例化底层表示时完整保留值索引与 opaque head；即使两个不同值索引的 `newtype` 实例（如 `Flag<true>` 与 `Flag<false>`）底层表示完全相同，也**绝不**获得彼此之间的直接 `.as(...)` 转换；
- **序列化与校验入口**：参数域完整参与 S-expression dump 与复制预算核算，已完成实参另配有独立的域校验入口。

源码级 `newtype` 已经完整接入自身声明的值子句、依赖前序 `Type` 的值域以及默认参数；具体 IIR 布局与 `comptime` 值校验共享同一参数域描述：

~~~flurry
newtype Flag<tag: bool> = bool;

fn read(value: Flag<true>) -> bool { value.as(bool) }

fn run() -> bool { read(true.as(Flag<true>)) }
~~~

在此例中，`Flag<false>` 不能传给 `read`，即使两者的底层物理表示同为 `bool`。对于 `newtype Tagged<T, tag: T> = T;`，第二个实参严格按已选定的 `T` 校验；特别是面对定宽整数值域时，**绝不允许通过静默截断来接收越界索引**。此外，存在于 `comptime` 常量中的 `newtype` 包装值可以在 `comptime` 中安全解包，但若要交付到运行时使用，仍须遵守既有的 `Splice` 跨阶段协议，绝不能借名义转换绕过跨阶段边界。

### 3. 嵌套 `newtype` 的父级参数捕获

嵌套在容器内部的 `newtype` 已接入父级 `Type` 与值子句捕获。父级参数不仅参与内部 `newtype` 的完整类型身份，还可以直接用于内部自身参数的域定义、默认参数表达式和底层表示：

~~~flurry
struct Holder where T, tag: T {
    pub newtype Wrapped<.value: T = tag> = T;
}

fn read(value: Holder<bool, false>.Wrapped) -> bool {
    value.as(bool)
}

fn run() -> bool {
    read(true.as(Holder<bool, false>.Wrapped<.value = false>))
}
~~~

此处的身份与检查顺序须严格区分：
- 显式传入 `.value = false` 与省略该参数（取默认 `tag = false`）产生**完全相同的类型身份**；
- 改为 `.value = true` 或更换外层实例（如 `Holder<bool, true>`）都会导致类型不匹配而被 `read` 拒绝；
- 显式实参在**调用者词法环境**中检查，省略的默认值在**选定父级实例环境**中计算；
- 编译器内部身份键按“**自身参数、父级捕获**”排列，而参数域的良定义检查则按词法作用域顺序“**先检查父级捕获，再检查自身参数**”。注意：此处的值域检查属于类型形成检查，不会将一般性的程序前置规格自动送入 PTC 求解器。

### 4. 调用时的动态名义类型构造、参数包展开与上下文定型

除了静态类型位置，普通的 `comptime` 函数在调用期也能根据动态值实参构造并返回不同身份的名义类型：

~~~flurry
comptime fn Wrapped(tag: bool) -> Type {
    Holder<bool, tag>.Wrapped
}

fn use_wrapped(value: Wrapped(false)) -> bool {
    value.as(bool)
}
~~~

编译器在此路径上对 `struct`、`enum` 与 `newtype` 的独立值域、静态 `Type` 实参以及成员父级值捕获执行统一的求值与定型协议，细则如下：

1. **总体求值次序与原子导出**：父级构造先于成员输入执行；每一层的所有显式输入严格按源码顺序各求值一次，随后按声明顺序补齐省略的默认参数。解释器在返回构造出的类型值之前，必须完成完整值域与全部形成条件的验证，失败时绝不向外导出半完成类型。
2. **混合 Tuple 参数包展开**：支持展开由编译期计算得到的混合 `Tuple` 参数包，并逐字段保留各自的 `Type` 或值类别。包的生产者表达式**只求值一次**；即使是空参数包，其可观察副作用也必须正常执行。多个展开包与具名参数按源码顺序准备，随后统一补齐默认值。解构参数包所使用的结构视图**绝不展开**绑定的 `Tuple` normal-form 头。

~~~flurry
newtype Flags<a: bool, b: bool> = bool;

struct FlagState { value: bool }

impl FlagState {
    comptime fn packet(self) -> Tuple<bool, bool> {
        self.value = not self.value;
        (self.value, not self.value)
    }
}

comptime fn Selected() -> Type {
    var flag = FlagState { value: false };
    Flags<...flag.packet()>
}
~~~

调用 `Selected()` 返回 `Flags<true, false>`：参数包展开不会重复调用 `packet`，且 `packet` 通过 `comptime` 方法的值引用 `self` 语义就地翻转 `flag.value`，完全不需要 comptime 指针。包宽度不匹配、任意字段值域不匹配，或试图展开非 `Tuple` 表达式均被静态或求值期拒绝。

3. **动态依赖域的延迟校验与类型区分**：当某个值参数的域依赖尚未求得的 `Type` 参数时，已经拥有独立具体类型的值表达式会暂存至调用阶段核对（覆盖展开包字段、引用前序值的默认值以及出现在决定其域的具名 `Type` 实参之前的值实参）：

~~~flurry
newtype Tagged<T, value: T> = T;

comptime fn TaggedBool(ty: Type, value: bool) -> Type {
    Tagged<ty, value>
}
~~~

`TaggedBool(bool, true)` 成功得到 `Tagged<bool, true>`；而 `TaggedBool(char, true)` 在 `comptime` invocation 中因域不匹配失败。构造校验入口既检查已完成索引是否落入最终值域，也严格核对值表达式原本的实际类型——绝不能因为 `u8` 与 `u16` 在底层都可以编码为整数索引，就忽略原值的 `u8` / `u16` 类型区别。此过程既不展开 normal-form 头，也不把值域校验误作 PTC 的程序命题。

4. **动态父级实例下的嵌套成员值域替换**：嵌套成员的参数域使用选定父级实例的输入进行替换，而显式实参表达式仍在调用者环境中检查和求值。当父级 `Type` 实参本身在定义端尚未确定时，成员的依赖值域延续到同一次 `comptime` invocation 中完成校验：

~~~flurry
struct Container where T, enabled: bool {
    pub newtype Entry<value: T, .copy: T = value> = T;
}

comptime fn SelectedEntry(ty: Type, enabled: bool, value: bool) -> Type {
    Container<ty, enabled>.Entry<value>
}
~~~

`SelectedEntry(bool, false, true)` 得到 `Container<bool, false>.Entry<true>`；若将 `ty` 改为 `char`，则因成员值域不匹配而失败。调用者自身如果恰好位于另一个 `Container` 实例方法内，也绝不会覆盖这里显式选定的父级实例。

5. **参数包展开中的控制流提前退出**：调用期参数展开完整保留控制流提前退出语义。例如在下面的编译期工厂中，`return` 立即退出当前函数，后续参数求值、默认参数求值以及名义类型构造全部跳过：

~~~flurry
comptime fn EarlyExitFlag(fallback: Type) -> Type {
    Flag<...do { return fallback; (false,) }>
}
~~~

此处必须严格遵守三条检查细则：
- 位于 `return` 之后语法上不可达的尾表达式 `(false,)` 依然接受完整的类型与宽度静态检查；
- 当块内没有尾表达式时，编译器在目标参数宽度无歧义的前提下完成宽度检查；
- 若单次调用同时出现多个未知长度的展开包，编译器**绝不**随意猜测如何划分它们的宽度，必须明确报告歧义或宽度不足。

6. **上下文敏感字面量、分支与块输入**：位置参数、具名参数、字面量展开以及省略默认值均已接入依赖目标类型的上下文输入（包括未定型整数字面量、`if`、`match` 与块表达式）：
   - **值实参可先于具名 `Type` 实参出现**：例如调用 `Indexed<.value = compute_literal(), .T = provide_type()>` 时，编译器依然严格按源码顺序先执行 `.value` 中的控制流与副作用，暂存未定型字面量结构，再执行 `.T` 取得具体类型，待类型就绪后仅完成字面量范围定型，**绝不重放**已经执行过的副作用；
   - **默认参数按声明顺序补齐**：默认参数在全部显式输入之后按声明顺序求值，能够直接引用前序参数结果；当默认 `Type` 就绪后，先前暂存的上下文字面量直接完成定型，同样不重放副作用；
   - **计算展开包与上下文输入组合**：计算包生产者按源码顺序执行一次，包中各字段保留自身具体类型；包中的 `Type` 字段能够为此前暂存的上下文输入提供目标域；空包依然执行其副作用，提前返回跳过后续输入；
   - **严格边界限制**：计算包中已经定型的普通整数（例如明确类型为 `u16` 的字段）**不会**因为展开而被静默重新解释为目标整数类型（例如 `u8`）；也不能把当前的受控上下文定型机制误解为“任意一般表达式都可以无限延迟 elaboration”。

下表梳理了上下文敏感输入与已定型输入在 `newtype` / `typealias` 构造中的完整对照规则：

| 实参形态 | 依赖尚未求得的 `Type` 域时 | `Type` 域就绪后的处理 | 是否重放副作用 |
|---|---|---|---|
| 未定型整数字面量（如 `7`、`255`） | 暂存字面量拼写与源码位置 | 按实际 `Type` 域校验范围并定型（越界失败） | 否 |
| 上下文 `if` / `match` / 块表达式 | 执行前置副作用，保留分支结构 | 检查**全部**分支（含未选中分支）是否均满足目标域 | 否 |
| 已有独立具体类型的值（如 `7u16`、`true`） | 保持原具体类型，暂存待核对 | 严格核对原类型与目标域是否一致（绝不隐式截断或 `u16 -> u8`） | 否 |
| 省略的带上下文默认值 | 不提前固定为默认整数类型 | 在显式输入后按声明顺序依实际 `Type` 域检查全部分支并定型 | 否 |
| 混合计算型 `Tuple` 展开包 | 生产者按源码顺序执行一次 | 字段保留原类型；`Type` 字段可为先前暂存字面量定型 | 否 |

~~~flurry
newtype Indexed<T, value: T> = bool;

comptime fn ByteIndexed(ty: Type, choose: bool) -> Type {
    Indexed<ty, if choose { 7 } else { 255 }>
}
~~~

调用 `ByteIndexed(u8, true)` 时，编译器按 `u8` 检查 `if` 表达式的**全部两个分支**，得到 `Indexed<u8, 7>`。如果把未被选中的 `else` 分支 `255` 改成 `256`，即便 `choose` 传入 `true`，调用依然必须失败——整数字面量的范围合法性不取决于运行时或编译期实际走了哪条分支。普通已具备具体类型的值保留原类型，绝不借上下文输入将 `u16` 隐式转成 `u8`。FCU 的名义构造完整复用该上下文输入表示，dump 保留原始字面量拼写、块、分支结构与源码位置，延迟定型绝不重放既有副作用。

7. **省略默认值的上下文输入与连续默认引用**：

~~~flurry
newtype DefaultedIndexed<T, choose: bool, .value: T = if choose { 7 } else { 8 }> = bool;

comptime fn DefaultIndexed(ty: Type) -> Type {
    DefaultedIndexed<ty, true>
}
~~~

省略的默认值不会在声明处草率把整数字面量固定为某个默认整数类型。调用 `DefaultIndexed(u8)` 得到 `DefaultedIndexed<u8, true, .value = 7>`；若把未选中的 `8` 改成 `256`，调用仍失败。默认值也可以直接引用前面的值参数或串接连续默认项，这些引用直接读取已求得的绑定值，绝不重新执行前序实参的源码表达式。

8. **直接名义父级成员投影复用完整路径**：例如 `Parent<ty, 7>.Wrapped` 会先按实际 `ty` 为字面量 `7` 完成定型、补齐引用它的父级默认参数，再执行成员投影 `.Wrapped`。计算参数包同样只执行一次；若父级形成条件失败，成员实参完全不执行；成员投影直接读取已完成父级类型值中的参数，不重新执行父级输入。

### 5. 透明别名的值参数、上下文默认项与成员别名

源码中的透明别名同样完整支持值参数、命名默认参数以及开放抽象参数的延迟定型：

1. **开放抽象参数与多层透明别名**：对于 `typealias Alias<T> = Parent<T>`（保留父级依赖 `T` 的默认字面量）或 `typealias Alias<T> = Parent<T, 7>`（保留显式未定型字面量），声明检查阶段不会提前擅自选定整数类型；直到具体调用时，再依据实际 `T` 检查全部分支及整数范围。多层透明别名同样沿用该规则，不展开 normal-form 头，也不在不同具体调用之间共享已定型的默认值结果。

~~~flurry
-- 多层透明别名均保持抽象参数开放，直至最外层具体调用时按实际 T 检查
typealias LayerOne<T> = Indexed<T, 7>;
typealias LayerTwo<T> = LayerOne<T>;

comptime fn BuildLayered(ty: Type) -> Type {
    LayerTwo<ty>
}
~~~

2. **带值参数与命名默认参数的透明别名**：

~~~flurry
newtype FlagIndexed<flag: bool, .copy: bool = flag> = bool;
typealias FlagAlias<flag: bool, .copy: bool = flag> = FlagIndexed<flag, .copy = copy>;

comptime fn BuildFlag(flag: bool) -> Type {
    FlagAlias<flag>
}

fn read_flag(value: FlagIndexed<true, .copy = true>) -> bool {
    value.as(bool)
}

fn example() -> bool {
    read_flag(true.as(BuildFlag(true)))
}
~~~

其求值与检查契约如下：
- 显式实参按源码顺序各求值一次，默认参数读取已绑定的前序输入；
- 别名主体可以任意重排或多次引用已绑定参数，但绝不会重新执行调用点实参；
- 即使某个输入参数在别名主体中未被使用，也必须满足其声明参数域；
- 声明检查阶段立即拒绝默认参数的自引用、前向引用及已经可判定的类型错误；全部形成条件必须在展开别名主体之前校验通过。

~~~flurry
-- 拒绝 1：默认参数自引用
typealias BadSelfRef<.a: bool = a> = FlagIndexed<a>;

-- 拒绝 2：默认参数前向引用尚未声明的后续参数 b
typealias BadForwardRef<.a: bool = b, .b: bool = true> = FlagIndexed<a, .copy = b>;
~~~

3. **动态类型输入与成员别名**：当前实现完整支持 `typealias Alias<T, value: T> = Indexed<T, value>` 形式的动态类型输入，且支持容器内的成员别名直接从父级已完成实例读取默认参数：

~~~flurry
struct Parent where T, value: T {
    pub typealias Alias<.copy: T = value> = Indexed<T, copy>;
}

comptime fn BuildFromValue(value: u8) -> Type {
    Parent<u8, value>.Alias
}
~~~

此处先构造并检查 `Parent<u8, value>`，再从已完成的父级类型值中读取参数。`Alias` 的默认值 `.copy` 直接读取父级 `value`，同时允许调用处显式 `.copy = ...` 覆盖。已明确的父级类型输入在投影时完整保留，父级动态值输入仅求值一次；经由指向 `Parent` 的透明父级别名访问 `.Alias` 同样遵循完全一致的规则。

4. **成员别名形成条件中的父级值索引捕获**：若成员别名的形成条件引用了外层容器的值索引（例如父级的 `flag: bool` 出现在成员别名的 `AllowedFlag<flag>` trait 约束中），形成条件会记录捕获域及其依赖，先取得父级捕获参数，再检查成员自身输入与约束。这依然属于类型命题检查，绝不把一般程序状态规格送入 PTC：

~~~flurry
trait AllowedFlag where enabled: bool {}
impl AllowedFlag<true> for u8 {}

struct GuardedParent where flag: bool {
    pub typealias Checked<T :- AllowedFlag<flag>> = T;
}

comptime fn BuildGuarded(flag: bool, ty: Type) -> Type {
    GuardedParent<flag>.Checked<ty>
}
~~~

调用 `BuildGuarded(true, u8)` 通过捕获的 `flag = true` 验证 `u8 :- AllowedFlag<true>` 后展开为 `u8`；调用 `BuildGuarded(false, u8)` 则在展开成员别名主体前因 trait 约束不满足而失败。

5. **动态父级输入带入成员别名主体与私有 IR 隔离**：将上述构造函数进一步泛化为动态父级类型输入：

~~~flurry
comptime fn BuildFromType(ty: Type) -> Type {
    Parent<ty, 7>.Alias
}
~~~

调用 `BuildFromType(u8)` 时的完整内部流水线如下：

| 步骤 | 执行动作 | 失败／隔离保证 |
|---|---|---|
| 1. 构造父级 | 按 `ty = u8` 完成上下文字面量 `7` 的范围校验并构造 `Parent<u8, 7>` | 父级失败时立刻中止，不执行任何成员实参 |
| 2. 读取父级参数 | 从已完成的父级类型值读取 `T = u8`、`value = 7` | 不重新执行父级实参表达式 |
| 3. 检查成员输入与形成条件 | 在调用者环境求值显式成员实参、在父级环境求值省略默认值，校验全部形成约束 | 形成条件失败时**不复制也不执行**别名主体 |
| 4. 私有 IR 副本实例化 | 在本次调用独享的私有 IR 副本上以具体类型实例化别名主体，产出 `Indexed<u8, 7>` | 单次调用失败绝不污染后续或并发调用 |
| 5. 嵌套别名透传 | 若主体仍含嵌套透明别名，沿用同一组具体类型信息继续展开 | 不展开 normal-form 头，不跨调用共享定型结果 |

别名自身的显式与默认上下文输入（例如 `Alias<ty, 7>` 及依赖 `ty` 的默认字面量）复用完全相同的延迟定型规则。

6. **别名参数展开的求值顺序与作用域清理**：
   - 当具名值参数写在提供其类型域的计算型参数包之前时，编译器先按源码顺序执行并保存值参数中的控制流与副作用，再求值计算型参数包；待类型域就绪后仅完成字面量定型，绝不重放前面的计算；
   - 一旦某个实参触发提前返回，后续显式参数、默认参数以及别名主体全部跳过不执行；
   - 别名调用所创建的局部参数绑定，无论以正常完成、错误失败还是提前返回结束，都立即释放，绝不泄漏到调用者词法作用域。

7. **跨调用隔离的上下文默认分支校验**：

~~~flurry
typealias At<T, .value: T = if true { 7 } else { 255 }> = Indexed<T, value>;

comptime fn BuildAt(ty: Type) -> Type {
    At<ty>
}
~~~

`BuildAt(u8)` 与 `BuildAt(u16)` 各自独立定型并分别产出 `Indexed<u8, 7>` 与 `Indexed<u16, 7>`。如果把未选中分支的 `255` 改成 `256`：
- `BuildAt(u8)` 必须失败（`256` 超出 `u8` 值域）；
- `BuildAt(u16)` 依然成功（`7` 与 `256` 均在 `u16` 值域内）。

不同调用之间绝不共享已经定型的默认值；同样的隔离与作用域规则也完整适用于类型域来自动态父级的成员别名（显式实参读取调用者环境，默认参数读取选中的父级实例环境）。

下面再补充两个综合示例如实展示“值实参写在具名 `Type` 实参之前”与“空参数包副作用保留”的精确执行轨迹：

#### 综合示例 A：具名值实参先于计算型 `Type` 参数包的副作用顺序

~~~flurry
struct TraceCounter {
    steps: u8,
}

impl TraceCounter {
    comptime fn step_value(self) -> bool {
        self.steps = self.steps + 1u8;
        self.steps == 1u8
    }

    comptime fn provide_type_pack(self) -> Tuple<Type> {
        self.steps = self.steps + 10u8;
        (u8,)
    }
}

typealias Reordered<T, .value: T = 0> = Indexed<T, value>;

comptime fn BuildReordered() -> Type {
    var trace = TraceCounter { steps: 0u8 };
    -- 源码顺序：先执行 .value 中的分支条件副作用（steps: 0 -> 1），
    -- 暂存未定型字面量 7 / 255；再展开参数包（steps: 1 -> 11）提供 T = u8；
    -- 最后按 u8 检查全部分支定型为 7，绝不重放 step_value()。
    let result = Reordered<
        .value = if trace.step_value() { 7 } else { 255 },
        ...trace.provide_type_pack(),
    >;
    assumes trace.steps == 11u8;
    result
}
~~~

追踪 `BuildReordered()` 的四步状态变化：

| 阶段 | 执行动作 | `trace.steps` | 暂存／绑定状态 |
|---|---|---|---|
| 1 | 按源码顺序求值 `.value` 内的条件 `trace.step_value()` | `0 -> 1` | 条件为 `true`，记录待定型分支字面量 `{ 7, 255 }`，不重放 `step_value` |
| 2 | 按源码顺序求值展开包生产者 `trace.provide_type_pack()` | `1 -> 11` | 解构得到 `T = u8`（不展开 `Tuple` NF 头） |
| 3 | 目标域 `T = u8` 就绪，检查全部分支 `{ 7, 255 }` 落入 `u8` | `11`（不变） | `.value` 定型为 `7u8` |
| 4 | 检查形成条件并展开主体，释放别名局部参数绑定 | `11` | 返回 `Indexed<u8, 7u8>`，局部绑定不泄漏至 `BuildReordered` |

#### 综合示例 B：空参数包副作用保留与已定型整数不隐式重解释

~~~flurry
impl TraceCounter {
    comptime fn empty_pack(self) -> Tuple<> {
        self.steps = self.steps + 1u8;
        ()
    }
}

comptime fn BuildWithEmptyPack() -> Type {
    var trace = TraceCounter { steps: 0u8 };
    let ty = Indexed<...trace.empty_pack(), u8, 7>;
    -- 尽管 empty_pack() 展开 0 个字段，生产者仍按源码顺序执行一次
    assumes trace.steps == 1u8;
    ty
}

-- 拒绝：计算包中已具备具体类型 u16 的值不会因展开而被隐式重解释为 u8
comptime fn typed_u16_pack() -> Tuple<Type, u16> {
    (u8, 7u16)
}

comptime fn BadSpreadReinterpret() -> Type {
    Indexed<...typed_u16_pack()>
}
~~~

#### 综合示例 C：成员别名的动态父级上下文与作用域区分

~~~flurry
struct DynamicParent where T {
    pub typealias MemberAt<.value: T = if true { 7 } else { 255 }> = Indexed<T, value>;
}

comptime fn BuildMemberAt(ty: Type) -> Type {
    -- DynamicParent<ty> 选定父级实例后，MemberAt 的默认字面量依选定父级 T 定型
    DynamicParent<ty>.MemberAt
}

comptime {
    assumes BuildMemberAt(u8) == Indexed<u8, 7u8>;
    assumes BuildMemberAt(u16) == Indexed<u16, 7u16>;
}
~~~

若为 `MemberAt` 传入显式参数 `DynamicParent<u8>.MemberAt<.value = expr>`，则 `expr` 在调用者词法环境中解释求值，而省去 `.value` 时的默认表达式在选定父级 `DynamicParent<u8>` 环境中求值，两套环境界限始终清晰且互不串扰。

#### 综合示例 D：别名参数提前退出与局部绑定释放轨迹

当透明别名调用的参数列表在求值途中经由 `return` 提前退出外层 `comptime` 函数时，不仅后续显式实参、省略默认参数与别名主体完全跳过，别名调用已经创建的任何局部参数绑定也立即随栈帧清理，绝不泄漏到调用者词法作用域中：

~~~flurry
comptime fn EarlyAliasReturn(bail: bool, fallback: Type) -> Type {
    var trace = TraceCounter { steps: 0u8 };
    -- 当 bail == true 时，首个显式参数中的 return 立即返回 fallback：
    -- 1) 后续的 trace.step_value() 与 provide_type_pack() 均不执行；
    -- 2) Reordered 的默认参数与主体展开均不执行；
    -- 3) 任何局部参数绑定立即释放。
    Reordered<
        .value = if bail { return fallback } else {
            let _ = trace.step_value();
            7
        },
        ...trace.provide_type_pack(),
    >
}

comptime {
    assumes EarlyAliasReturn(true, bool) == bool;
    assumes EarlyAliasReturn(false, bool) == Indexed<u8, 7u8>;
}
~~~

#### 综合示例 E：通过透明父级别名投影成员别名

当父级容器本身经由透明 `typealias` 引用时，成员投影与默认值读取的行为与直接书写父级名义类型完全等价，不产生重复求值也不绕过任何形成检查：

~~~flurry
typealias ParentAlias<T, value: T> = Parent<T, value>;

comptime fn BuildViaParentAlias(ty: Type) -> Type {
    -- ParentAlias<ty, 7> 透明展开为 Parent<ty, 7>，
    -- 上下文字面量 7 仍按 ty 定型且仅求值一次，.Alias 读取父级已完成值
    ParentAlias<ty, 7>.Alias
}

comptime {
    assumes BuildViaParentAlias(u8) == Indexed<u8, 7u8>;
    assumes BuildViaParentAlias(u16) == Indexed<u16, 7u16>;
}
~~~

#### 综合示例 F：未展开 Normal-Form 头与透明别名的严格隔离

即使一个保留的 normal-form 类型函数的函数体直接返回某个容器类型，通过它既不能绕过名义身份查找成员，也不能将其当作透明 `typealias` 展开：

~~~flurry
pure comptime fn OpaqueBox<T: Type> -> Type {
    Tagged<T>
}

-- 语义不变量：
-- 1) OpaqueBox<bool> 与 Tagged<bool> 在 normalized IR 中保持不同身份（不展开 NF 头）；
-- 2) 不能把 OpaqueBox<bool> 当作 Tagged<bool> 直接投影 .Payload 或建立 newtype 直接表示边；
-- 3) 只有先经由普通 comptime 函数求值产出完成的 Tagged<bool>（如示例 6 的 SelectTag），
--    或直接经由透明 typealias（如 FlagTag = Tagged<bool>），才能按目标容器身份投影成员。
~~~

### 6. 编译器全链路验收矩阵

针对 `newtype`、`typealias`、有序参数域、参数包展开与上下文定型的编译器实现，推荐维护以下十二项回归验收基线：

| 编号 | 验收主题 | 关键验证断言 |
|---|---|---|
| 1 | 身份与表示基本盘 | `typealias` 相等、`newtype` 不等、布局一致、零字段／方法／trait 继承 |
| 2 | 封装与资源保护 | 默认私密表示跨模块拒绝、`pub Underlying` 跨模块允许、`Linear` 限定义模块、`Drop` 禁止安全区静默拆包 |
| 3 | 有序参数域校验 | 依赖前序 `Type` 的值域合法；未声明引用、前向引用、自引用、错 sort 与参数个数不匹配拒绝 |
| 4 | 值索引隔离与防截断 | `Flag<true>` 与 `Flag<false>` 不可互转；`u8` 域拒绝 `256` 越界而不截断；`u16` 与 `u8` 实参不混淆 |
| 5 | 嵌套捕获与双重作用域 | 显式实参在调用者词法环境求值，默认值与主体在目标容器环境求值；`Self` 指向已检查父级类型 |
| 6 | 混合参数包展开 | 生产者仅执行一次；空包执行副作用；comptime `self` 值引用生效；不展开 `Tuple` NF 头；错宽／非元组拒绝 |
| 7 | 展开提前退出 | `return` 跳过后续参数与构造；尾表达式仍检查类型与宽度；多未知包不随意拆分 |
| 8 | 上下文分支全量校验 | `if`/`match` 的未选中分支同样接受目标域范围校验；延迟定型不重放前置副作用 |
| 9 | 透明别名形成前检 | 形成条件（含幽灵参数约束与父级捕获值索引约束）在展开主体前校验 |
| 10 | 私有 IR 隔离 | 同一别名／成员别名连续以不同 `Type` 调用时不共享定型默认值，失败不污染后续调用 |
| 11 | 局部绑定清理 | 别名调用局部绑定在正常返回、报错或提前返回时均彻底释放，不泄漏至调用者 |
| 12 | Staging 与 `comptime` 输入 | 多层包装身份在冻结实例键中保留；staging 核对每一步表示边与方向；不将可变闭包误作不可变快照 |
