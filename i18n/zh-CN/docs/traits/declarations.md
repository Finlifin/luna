# 接口声明与契约

**语言：** [English](../../../../docs/traits/declarations.md) · 简体中文

## Intro

Trait 声明向调用者承诺一组稳定、可静态验证的能力：方法签名描述可执行的操作及其安全与效应边界，关联项描述操作共同依赖的类型、常量或编译期函数，默认方法则把只依赖接口自身契约的可复用逻辑沉淀在接口内部。

接口契约刻画得越精确，使用该接口的泛型代码就越不需要依赖具体实现的内部布局或私有细节。与此同时，trait 声明也为实现者划定清晰义务：安全契约由类型系统与验证器静态守卫，而类型系统无法仅凭签名证明的底层不变量则通过 `unsafe trait` 显式交由实现者在 `unsafe impl` 处承担。

## 语法

~~~text
trait_def -> (unsafe | pure comptime)? trait id (:- expr)? clauses? { (assoc_decl | definition | statement)* }
assoc_decl -> final? assoc id: expr (= default)? clauses?
impl_trait_def -> comptime? unsafe? final? impl not? expr for expr clauses? { (assoc_decl | definition | statement)* }
trait_bound_decl_clause -> id :- expr
normal_form_head_application -> expr<argument*>
for_type -> for<parameter_type*> expr
~~~

下表总结了接口声明与实现头部中各关键字与语法形式的精确约束：

| 语法形式 | 语义角色 | 关键约束与合法边界 |
|---|---|---|
| `unsafe trait` | 声明携带未机械化安全不变量的接口 | 实现必须写 `unsafe impl`（comptime phase 写 `comptime unsafe impl`）；普通 trait 禁止写 `unsafe impl` |
| `pure comptime trait` | 声明仅存在于 comptime phase 的接口 | `pure` 在此处表示 **only**（仅编译期），不表示方法纯度；实现仍写 `comptime impl` |
| `:- expr` | 声明父接口或 trait bound | 右侧 `expr` 支持正向合取 `A + B + C`；不接受否定约束 |
| `final? assoc id: expr (= default)? clauses?` | 声明关联项 | 唯一合法形式；不存在 `assoc id<parameter*>: expr`；`final` 禁止更高精度特化覆盖该关联项 |
| `for<parameter_type*> expr` | 泛型关联项或高阶纯编译期函数类型糖 | 等价于 `pure comptime fn<parameter_type*> -> expr`，可用于签名、类型、表达式及关联项 |
| `final? impl` | 标记不可覆盖的接口实现 | 在特化下允许关联类型提前归约（DR-0013 B1） |
| `impl not expr for expr` | 声明显式负实现 | 向开放世界提供跨包稳定的否定证据（DR-0013 A1），受孤儿规则与冲突检查约束 |

### `unsafe trait` 与方法安全性边界

`unsafe trait` 声明需要实现者额外保证的不变量。兑现此类接口时，实现头部必须写成 `unsafe impl`，在编译期阶段则写成 `comptime unsafe impl`。具名实现（`impl:name`）在自身定义处承担 `unsafe` 义务，通过 `impl use` 挂载为规范实现时沿用该义务。普通安全接口则必须使用普通 `impl`，不得滥加 `unsafe`。

需要特别区分**实现安全性**与**调用安全性**：调用接口方法时，是否需要 `unsafe` 块只取决于该方法签名自身是否标注为 `unsafe fn`。`unsafe impl` 不会把实现体内部的方法体自动变成不安全上下文，也不会迫使调用者在调用该接口上的安全方法时书写 `unsafe`。

### 关联项声明形式与 `for<...>` 语法糖

`assoc` 只有 `assoc id: type_expr (= default_expr)? clauses?` 这一种声明形式，语言中**不存在**带尖括号参数列表的 `assoc id<parameter*>: expr` 语法。当关联项需要根据参数计算某个类型或编译期值（类似于其他语言中的泛型关联类型 GAT）时，应直接将 `type_expr` 声明为纯编译期函数类型或使用其语法糖 `for<parameter*> type_expr`。

`for<parameter*> type_expr` 是 `pure comptime fn<parameter*> -> type_expr` 的语法糖，可统一用于函数签名、类型位置、表达式位置以及关联项声明中，例如 `assoc Tmp: for<S: Type> Type` 或 `assoc View: for<T: Type> Type`。这样关联项仍保持“具名且带显式类型的普通关联值”的单一正交模型，无需为泛型关联项另造一套语法规则。

### 方法签名、默认主体与 `pure comptime trait`

Trait 内没有默认主体的方法只写签名并以分号结尾；带有默认主体的方法采用与普通函数一致的函数体语法。关于同一接口上 runtime phase 与 comptime phase 成员的组织、属性标注与阶段选择规则，见[Trait 两相](../comptime/the-comptime-phases-of-traits.md)。

`pure comptime trait` 将整个接口限定为 comptime phase。需要注意：**`pure` 在此处表示 only（仅限于 comptime），并不表示接口内的每个方法都是纯函数（无副作用）**。在 `pure comptime trait` 内部，关联项、方法与默认成员都不必逐项添加 `^attrs.comptime_phase` 属性；实现该接口时仍统一写 `comptime impl`，而需要在编译期执行的方法签名仍须显式声明为 `comptime fn`。普通 trait 与 `pure comptime trait` 可以分别为同一类型提供同名方法；在 comptime 上下文中进行未限定成员查找时，编译器优先选择 `pure comptime trait` 的合法实现来源，完整规则与限制见上述两相章节。

下表对比了三类 trait 声明形态在修饰符、实现写法、阶段标注与查找优先级上的全部差异：

| 维度 | 普通 `trait`（支持单 trait 两相） | `pure comptime trait` | `unsafe trait` |
|---|---|---|---|
| 声明头部 | `trait Name { ... }` | `pure comptime trait Name { ... }` | `unsafe trait Name { ... }` |
| Runtime phase 实现 | `impl Name for T { ... }` | 不存在 runtime phase | `unsafe impl Name for T { ... }` |
| Comptime phase 实现 | `comptime impl Name for T { ... }` | `comptime impl Name for T { ... }` | `comptime unsafe impl Name for T { ... }` |
| 成员 phase 标注 | comptime 成员标注 `^attrs.comptime_phase` | 整接口限定 comptime，无需逐项标属性 | 与普通 trait 相同，两相分别检查安全边界 |
| 未限定 comptime 查找 | 第二层（无合法且无未决 `pure comptime trait` 来源时回退） | **第一层优先来源**（同层唯一即选定） | 按其所属阶段层参与查找 |
| 调用端 `unsafe` 要求 | 仅调用 `unsafe fn` 成员时需要 | 仅调用 `unsafe fn` 成员时需要 | 仅调用 `unsafe fn` 成员时需要（不因 `unsafe trait` 感染安全方法） |

### `where` 子句中的变量声明与约束写法

父接口与 trait bound 中 `:-` 右侧的 `expr` 可以用 `+` 组合多个正向约束，例如 `trait Report :- Reading + Named` 或 `where T :- Reading + Named`。此处复用了表达式层的 `+` 形式；否定约束则不能放在 `:-` 右侧，必须写在子句的 `requires` 命题中，例如 `requires not (T :- Disabled)`。

在 `where` 子句中同时声明类型变量并施加 trait 约束有两种等价写法：
- 分步写法：`where T, requires T :- Reading + Named`，先声明类型变量 `T`，再在 `requires` 子句中以类型命题约束它；
- 合并语法糖：`where T :- Reading + Named`，一次性声明 `T` 并施加正向 trait 约束。

`requires` 本身既不声明新的类型变量，也不是放在变量名与 trait 表达式之间的中缀运算符，因此 `where T requires Reading` 是**非法语法**。例如，一个接受迭代器 `I` 与辅助类型 `U` 的泛型适配器可以写成 `where I :- Iterator, U`，也可以等价写成 `where I, U, requires I :- Iterator`。

## 正式定义

### 身份与参数

每个 trait 声明都具有唯一的声明身份（由定义包与声明位置确定）。一个**完整接口实例**由该声明身份及其全部语义实参共同确定；接口参数既可以是类型参数（`Type` 域），也可以是契约允许的任意编译期值参数（例如 `bool`、`usize`、`Symbol` 或编译期记录）。关联项属于实现提供的输出，不会因为外部代码查询了某个关联项的取值就反向变成接口的输入参数。

Implementation 的主体必须是允许用户实现的类型值，包括满足该条件的运行时依赖类型（例如携带 `quote .allocator` 的容器类型）。普通运行时对象总是通过它的类型、已选定的实现证据以及必要环境来使用接口，绝不因为对象在运行时恰好保存了不同的数据内容而单独衍生出新的实现身份。

并非所有存在于类型系统中的构造都可以作为用户 `impl` 的主体。以下三类类型明确禁止作为用户 `impl` 的主体：
- **嵌入层类型**：例如 Reachability（`&r T`）等表示内存可达性与借用关系的嵌入层限定类型；
- **CMTT 类型**：语境化表达式类型（`<... |- T>`）与语境化模式类型（`<T -| ...>`）；
- **闭包类型**：带环境限定的闭包类型（`%c fn(...) -> ...`）。

上述主体资格限制针对**最终归一化主体**执行：无论是直接为具体类型写 `impl`，还是通过通配/泛型实现（如 `impl Foo for T where T`）进行实例化匹配，都必须检查最终主体资格。`typealias` 只是透明别名，不隐藏也不改变真实主体，因此不能借 `typealias` 绕过主体限制。相反，合法的名义包装（如 `struct`、`enum`、`newtype`）拥有自己独立的名义身份，它们按自身的声明身份与资源契约独立接受检查，不会仅因为“结构体内部碰巧含有一个闭包字段或指针字段”就被一概禁止实现接口。

下表汇总了常见类型构造作为用户 `impl` 主体的资格边界：

| 主体类型形态 | 允许用户 `impl` | 规范依据 |
|---|---|---|
| 名义 `struct` / `enum` / `union` / `newtype` | 允许 | 具有独立名义身份，按各自资源契约与包归属检查 |
| 含运行时依赖参数的容器（如 `Vec<T, .allocator = a>`） | 允许 | 依赖关系通过替换与环境交付计划保持 |
| 拥有合法归属的范式头（如 `meta.List<T>`） | 允许（归属该头的定义包） | 保留范式头身份，不展开其构造体 |
| 嵌入层类型（如 Reachability `&r T`） | **禁止** | 由内存可达性与资源层直接管理 |
| CMTT 代码/模式类型（`<... \|- T>`、`<T -\| ...>`） | **禁止** | 由跨阶段代码接入规则直接管理 |
| 闭包类型（`%c fn(...) -> ...`） | **禁止** | 闭包环境与调用能力由语言内建保障 |
| 指向上述禁止主体的 `typealias` | **禁止** | `typealias` 完全透明，检查作用于展开后的最终主体 |
| 内部持有闭包或指针字段的普通名义 `struct` | 允许 | 按外层名义结构体自身的身份与资源契约独立检查 |

语言本身为闭包、代码片元或可达性视图提供的调用、拼接与资源管理能力，由语言内建规则直接保障，不要求也不允许用户为这些特殊类型手写 `impl`。某个类型能够作为编译期 `Type` 值存在并被反射或传递，并不自动意味着用户可以替它构造语言内部所要求的代码项、绑定或环境。

### 实现者承担的不变量

`unsafe trait` 用于声明那些安全代码可以信赖、但编译器无法仅凭方法签名和类型规则机械验证的全局不变量。接口作者必须在接口文档或契约说明中清楚界定每一条不变量的成立条件；实现者通过书写 `unsafe impl` 显式宣告自己已审查并承担该实现对其全部合法实例（覆盖所有满足 `where` 子句的参数替换）的义务。

具名实现、包内局部实现以及跨包实现都按解析后的真实 trait 声明身份执行 `unsafe` 匹配检查：
- 实现 `unsafe trait` 时漏写 `unsafe impl` 必须报错；
- 为普通安全 trait 或普通固有 `impl` 书写 `unsafe impl` 同样必须报错；
- `unsafe impl` 只承担接口级不变量，不改变各成员原有的安全与纯度边界：成员仍按各自签名检查，调用者只需在调用 `unsafe fn` 成员时满足其安全前提；实现既不能把接口声明的安全方法擅自改为 `unsafe fn`，也不能把接口承诺的 `pure fn` 退化为非纯函数。对于两相接口，runtime phase 与 comptime phase 分别独立检查对应阶段成员的安全与纯度边界。

标准库中所有要求实现者承担底层安全不变量的协议均统一采用 `unsafe trait` / `unsafe impl` 机制，代表性协议包括：

- **`std.mem.Allocator`（DR-0012）**：实现者承诺分配操作返回的 `RawBlock` 指向有效、独占、满足指定对齐且长度不少于请求布局的内存区域，且该区域在合法释放前保持稳定；与 `unsafe fn RawBlock.from_raw_parts` 共同构成内存分配的安全边界。
- **`std.sync.Send` 与 `std.sync.Sync`（DR-0014）**：分别承诺类型的值可安全跨线程转移所有权，以及其共享引用可安全跨线程并发访问。普通用户类型应优先使用由编译器递归检查全部字段的结构性派生 `derive Send, Sync`，仅在编写底层并发原语（如 `Arc`、`Mutex`、`RwLock`、通道）时手写 `unsafe impl`；对于 `*T`、`Rc<T>`、`MutexGuard<T>`、`Continuation`、`Slice<T>` 等非线程安全类型，标准库通过显式负实现（`impl not Send` / `impl not Sync`）从静态上阻止下游包伪造正向实现。
- **核心语言与运行时协议**：`builtin.OptionCase`、`std.runtime.StackPool` 以及稳定模式视图协议等需要底层内存表示或生命周期不变量的协议，同样严格遵循同一套 `unsafe trait` / `unsafe impl` 契约。

### 关联项

关联项允许声明任意合法类型的值，`assoc Element: Type` 只是其类型恰好为 `Type` 的一种特例；`assoc capacity: usize`、`assoc inverted: bool`、`assoc callback: comptime fn(bool) -> bool` 等均遵循完全相同的机制。关联项的声明阶段、编译期求值与使用点仍严格遵守对应类型与执行阶段契约——允许声明任意类型的关联项，并不意味着允许运行时对象的动态内容任意渗入编译期计算。

关联项总是通过选定的**完整接口实例**进行投影和读取，例如 `Counter.as(SampleSource).Element` 或 `Switch<true>.as(Flags<true>).inverted`。两个不同 trait 都声明了名为 `Element` 的关联项，绝不意味着它们相等，也不存在按名称自动合并的规则。若接口中的其他方法或关联项依赖某个关联项，在实现代入后必须重新检查全部关联要求；关联项之间不允许构成循环定义，循环引用绝不能作为自身成立的证明。

关于默认值、必需项与特化隔离，关联项遵循以下规则：

1. **默认值与必需项**：带有 `= default` 的关联项可由具体实现覆盖，未覆盖时采用接口默认值；没有默认值的关联项是必需项，每个实现都必须显式提供，绝不能借用另一个 phase 或另一个 trait 中的同名成员来补齐。
2. **特化下的符号化隔离（DR-0013 B1）**：在支持按结构精度特化的体系中，若某份通配或低精度实现的关联类型在后续实例化时仍可能被更高精度实现覆盖，则该关联类型在泛型定义端的 `ordinary` 归一化中必须保持为抽象符号 `T.as(Tr).Assoc`，不得提前归约为该通配实现的右端定义；只有当该实现或对应关联项显式标记为 `final`（或主体类型本身已完全闭合、不再存在更高精度特化空间）时，才允许在归一化中直接展开其定义：

~~~flurry
trait Storage {
    assoc Slot: Type;
}

struct Wrapper where T { value: T }

-- 标记 final 后，后续更高精度特化不得覆写 Slot，泛型定义端可安全归约 Wrapper<T>.as(Storage).Slot 为 u64。
impl Storage for Wrapper<T>
where T
{
    final assoc Slot: Type = u64;
}
~~~

若上例省略 `final`，且主体 `Wrapper<T>` 仍可能被 `Wrapper<i32>` 等更高精度实现覆盖，则 `Wrapper<T>.as(Storage).Slot` 在泛型定义端必须保持抽象符号，直到具体实例化完成最终选择。
3. **依赖值参数的延迟初始化**：泛型关联值的初始化表达式可以依赖接口的值参数，并调用 `comptime fn`。编译器在泛型定义端先对初始化程序进行类型、阶段与前置契约检查，待调用点选定具体实现并完成参数替换后再真正执行求值；绝不能在泛型定义处把尚未确定的值参数当作闭合常量提前求值。

以下示例展示了依赖接口布尔参数 `enabled` 的关联值初始化：

~~~flurry
comptime fn invert(value: bool) -> bool { not value }

trait Flags where enabled: bool {
    assoc inverted: bool = invert(enabled);
}

struct Switch where enabled: bool {}
impl Flags<enabled> for Switch<enabled> where enabled: bool {}

fn check() -> bool {
    not Switch<true>.as(Flags<true>).inverted
        and Switch<false>.as(Flags<false>).inverted
}
~~~

在此例中，`Flags<true>` 与 `Flags<false>` 是两个不同的完整接口实例，分别求出 `inverted = false` 与 `inverted = true`。关联值的初始化严格遵守 comptime 调用的前置条件、阶段限制与求值预算；求值完成后只留下冻结结果，初始化程序本身不会作为运行时代码残留在具体实例中。关联项之间允许有向引用，但循环初始化绝不能借由延迟求值获得合法性。

4. **返回运行时函数值的关联初始化**：关联值的编译期初始化也可以选择并返回一个运行时函数值。冻结后的结果完整保留目标函数的声明身份与泛型实参；如果返回的是某个 trait 方法值，还必须同时保留其接口来源、`Self` 类型以及接口与方法的全部实参。选择逻辑在 comptime 执行，而被选中的运行时函数体只在实际运行时调用时才执行。在当前普通 callable 类型尚不能承载任意程序验证契约的边界下，带有未消去程序契约的 trait 方法值必须明确拒绝转换为普通 callable，绝不能退化为裸实现函数指针以绕过接口契约要求。

### 默认方法

默认方法的主体在 **trait 声明自身所提供的要求上下文** 中完成定义端检查。它只能依赖：
- 同一接口声明的其他方法与关联项（包括必需项和带默认值的项）；
- 接口头部通过 `:-` 声明的全部父接口能力；
- 接口 `where` 子句中给出的参数与约束。

默认方法绝不能依赖某个具体实现类型碰巧拥有的结构体字段、私有方法或未在接口中声明的额外 trait 实现。当某个 `impl` 块选择沿用默认方法时，编译器将具体的 `Self`、接口实参以及已选定的关联项代入该默认主体，并兑现由此产生的所有具体义务（包括方法体内的前置条件、效果与资源规则）。实现显式覆盖默认方法时，只是替换该份实现内对应成员的入口，既不会产生第二份独立的 implementation，也不会构成按导入顺序或参数精确度竞争的重载。

### 父接口与契约替换

`trait D :- A + B + C` 声明任何兑现 `D` 的主体类型都必须同时满足 `A`、`B`、`C`；同样，`where T :- A + B + C` 对泛型参数 `T` 提出完全相同的正向能力合取。合取中的每一项都可以是带有实参的完整 trait 表达式（例如 `Encode<.json> + Named`），不局限于裸 trait 名。

能力合取遵循四项严格语义：
1. **逐项独立成立**：合取要求每一项父接口或约束分别拥有合法实现证据，不将多个 trait 合并成单一接口身份。
2. **无书写顺序优先级**：`A + B` 与 `B + A` 在成员解析上完全对称；若 `A` 与 `B` 存在同名方法，不会因为 `A` 写在前面就自动优先选择 `A`。
3. **无隐式父实现生成**：在 `impl D for T` 中提供一个与父接口 `A` 同名的方法，绝不会自动创建 `impl A for T`。
4. **来源保真传递**：当泛型环境持有 `T :- D` 的合法证据时，可以直接使用 `A`、`B`、`C` 提供的各项能力，但每次实际调用在内部 IR 中仍保留各自的原始接口来源（`A`、`B` 或 `C`）。

#### 否定约束与三类合法否定证据（DR-0013 A1）

`:-` 右侧仅用于正向能力合取。否定约束必须写在子句的 `requires` 中，例如 `where T :- A + B, requires not (T :- C)`。在开放包生态中，**严禁开放世界“失败即否定”（Negation as Failure, NAF）**：当前作用域里没有查到 `C` 的实现，或者某个候选仍处于未决状态，绝不自动证明 `not (T :- C)` 成立。否定证据只能由以下三类合法引入规则产生（DR-0013 A1）：

| 否定证据来源 | 形式与触发条件 | 开放世界稳定性依据 |
|---|---|---|
| 1. 显式负实现 | `impl not C for T where ...` | 受与正向 `impl` 相同的孤儿规则与一致性重叠检查约束，严禁与任何正向 `impl C`（不限精度）重叠，因此跨包合并后永久稳定 |
| 2. 本地闭合对（Closed Local Orphan Pair） | 当前包同时拥有主体 `T` 与接口 `C` 的定义归属权，且包内不存在任何适用的正向 `impl C for T` | 依据包归属孤儿规则，任何下游包都不可能为这对均归属上游的 `(T, C)` 合法补充正向实现 |
| 3. 内建互斥与禁止主体 | 规范明确禁止用户实现的主体（如闭包类型、CMTT 类型、嵌入层类型）或语言内建互斥关系（如 `Linear` 与 `Copy` 互斥，以及标准库对 `*T`/`Rc`/`MutexGuard`/`Continuation`/`Slice` 声明的负实现） | 由语言核心契约或标准库显式负实现永久保证 |

#### 实现对接口的契约替换规则

实现中每个成员的参数、接收者、返回值、执行阶段及行为契约都必须合法兑现接口声明。下表概括了实现相对于接口声明所允许的变换方向：

| 契约维度 | 允许方向 | 禁止情形 |
|---|---|---|
| 前置条件（`requires`） | 在合法替换关系下保持或**减弱**（`trait 前提 => impl 前提`） | 增加调用者未在接口中承诺的额外前置条件 |
| 结果保证（`ensures`） | 保持或**加强**（`impl 结果保证 => trait 结果保证`） | 削弱接口承诺的结果不变量或后置保证 |
| 错误行（`!E`） | 保持或**收缩**为接口允许错误行的子集 | 抛出接口签名未声明的新错误类型 |
| 代数效应行（`#op`） | 保持或**收缩**为接口允许效应行的子集 | 引入接口未允许的新效应操作 |
| 安全与纯度 | 保持接口的 `unsafe fn` 边界；保持或加强 `pure fn` | 将接口安全方法改为 `unsafe fn`，或丢失接口承诺的 `pure` |
| 参数与返回类型 | 严格匹配替换后的接口签名或按已定义适配规则匹配 | 未经定义依据的任意参数逆变或返回值协变 |

## 常见示例

### 关联类型、关联常量与默认方法

以下接口同时声明了必需的关联类型 `Element`、带默认值的关联整数 `capacity`，以及仅依赖接口自身能力的默认方法 `declared_capacity`：

~~~flurry
trait SampleSource {
    assoc Element: Type;
    assoc capacity: usize = 1;

    fn sample(*self) -> Element;

    fn declared_capacity(*self) -> usize {
        Self.as(SampleSource).capacity
    }
}

struct Counter {
    value: u32,
}

impl SampleSource for Counter {
    assoc Element: Type = u32;

    fn sample(*self) -> u32 {
        self.value.*
    }
}

test {
    let counter = Counter { value: 12 }
    let sample: Counter.as(SampleSource).Element = counter.sample();
    println("{} {}", sample, counter.declared_capacity());
}
~~~

输出 `12 1`。`Element` 是类型为 `Type` 的关联项，`capacity` 是类型为 `usize` 的关联常量。`declared_capacity` 的默认主体不触及 `Counter` 的任何私有字段，因此在 `SampleSource` 定义端即可完整检查。`Counter` 的实现既可以沿用默认值 `1`，也可以显式写出 `assoc capacity: usize = 16;` 将其覆盖。

### 使用 `for<...>` 声明参数化关联项

当关联项本身需要接收编译期类型参数时，使用 `for<...>` 语法糖将其类型声明为纯编译期函数类型：

~~~flurry
trait ContainerView {
    assoc Wrapped: for<T: Type> Type;
}

struct Slot
where T
{
    item: T,
}

struct BoxedTag {}

impl ContainerView for BoxedTag {
    assoc Wrapped: for<T: Type> Type = |T: Type| -> Type {
        Slot<T>
    };
}
~~~

这里 `assoc Wrapped` 仍遵守 `assoc id: type_expr = expr` 的唯一声明形式，不使用 `assoc Wrapped<T>: Type` 这样的非法语法。

### 多父接口合取与契约组合

多个父接口分别提供独立能力，空实现体沿用默认方法，不会重复生成父接口实现：

~~~flurry
trait Reading {
    fn read(*self) -> u32;
}

trait Named {
    fn name(*self) -> str;
}

trait Report :- Reading + Named {
    fn report(*self) {
        println("{}: {}", self.as(Named).name(), self.as(Reading).read());
    }
}

struct Meter {
    value: u32,
}

impl Reading for Meter {
    fn read(*self) -> u32 {
        self.value.*
    }
}

impl Named for Meter {
    fn name(*self) -> str {
        "meter"
    }
}

impl Report for Meter {}

fn show_reading(value: *T)
where T :- Reading + Named
{
    println("{}: {}", value.as(Named).name(), value.as(Reading).read());
}

test {
    let meter = Meter { value: 8 }
    meter.report();
    show_reading(meter.ref);
}
~~~

两次输出均为 `meter: 8`。`Report` 的父接口合取与 `show_reading` 的参数约束都要求 `Reading` 和 `Named` 分别成立。如果移除 `Meter` 上任意一份父接口实现，空的 `impl Report for Meter {}` 就会因父接口义务未满足而被拒绝；若把 `Meter` 的 `read` 改成返回 `str`，同样无法兑现 `Reading` 承诺的 `u32` 返回值。

### 否定约束与 `unsafe trait` 边界

否定要求放在普通 `requires` 子句中，不放进 `:-` 后的 `+` 组合：

~~~flurry
-- 接续上例的 Reading、Named 声明。
trait Disabled {}

fn show_enabled(value: *T)
where T :- Reading + Named,
    requires not (T :- Disabled)
{
    show_reading(value);
}
~~~

调用方既必须提供 `Reading` 与 `Named` 两项正向证据，也必须提供 `not (T :- Disabled)` 的合法否定证明（例如通过 `impl not Disabled for Meter {}` 或本地闭合对）。

`unsafe trait` 要求实现者在实现处承担不变量，而安全方法在调用端无需 `unsafe` 块：

~~~flurry
unsafe trait NonZeroTag {
    -- 不变量：tag_id() 永远返回大于 0 的稳定标识。
    fn tag_id(*self) -> u32;
}

struct SensorTag {}

unsafe impl NonZeroTag for SensorTag {
    fn tag_id(*self) -> u32 {
        42
    }
}

fn read_tag(x: *T) -> u32
where T :- NonZeroTag
{
    -- tag_id 本身是安全方法，调用端不需要 unsafe。
    x.tag_id()
}
~~~

### `pure comptime trait` 与普通 runtime trait 同名共存

当同一类型既需要在运行时调用某方法，又需要在编译期执行同名操作时，可分别提供普通 trait 与 `pure comptime trait`。编译期方法接收值引用 `self`（comptime 中没有指针，不使用 `*self`）：

~~~flurry
trait SameTag {
    fn same_tag(*self, other: *Self) -> bool;
}

pure comptime trait ComptimeSameTag {
    comptime fn same_tag(self, other: Self) -> bool;
}

struct Version {
    major: u32,
}

impl SameTag for Version {
    fn same_tag(*self, other: *Self) -> bool {
        self.major.* == other.major.*
    }
}

comptime impl ComptimeSameTag for Version {
    comptime fn same_tag(self, other: Self) -> bool {
        self.major == other.major
    }
}

comptime fn check_comptime() -> bool {
    let a = Version { major: 1 }
    let b = Version { major: 1 }
    -- 未限定 comptime 查找优先选择 pure comptime trait ComptimeSameTag。
    a.same_tag(b)
}
~~~

在 `check_comptime` 中，未限定的 `a.same_tag(b)` 优先命中 `ComptimeSameTag`；而在运行时函数中对 `*Version` 调用 `a.same_tag(b.ref)` 则命中 runtime trait `SameTag`。若存在第二个 `pure comptime trait` 同样提供 `same_tag`，同层不再唯一，调用方必须使用 `.as(...)` 显式消歧。

### 关联项依赖图与循环定义拒绝

接口内的关联项可以按有向无环顺序互相引用，但构成循环定义的关联项在定义端即被拒绝，绝不能借延迟求值蒙混过关：

~~~flurry
trait LayoutSpec {
    assoc header_bytes: usize = 8;
    assoc total_bytes: usize = Self.as(LayoutSpec).header_bytes + 16;
}
~~~

~~~flurry
-- 拒绝：关联项形成有向环，无法通过依赖图拓扑检查。
trait CyclicAssoc {
    assoc first: usize = Self.as(CyclicAssoc).second;
    assoc second: usize = Self.as(CyclicAssoc).first;
}
~~~

### 典型拒绝例与边界验证

以下独立示例分别展示了非法子句、契约替换违规、安全修饰误用、禁止主体、默认方法越界、开放世界 NAF 以及关联函数值契约保护七类核心边界：

~~~flurry
-- 拒绝 1：非法子句语法；requires 不能作为变量与 trait 之间的运算符。
fn bad_clause(x: *T) -> u32
where T requires Reading
{
    x.read()
}
~~~

~~~flurry
-- 拒绝 2：实现为安全接口增加了调用者未承诺的错误分支，违反契约替换。
enum ReadErr {
    Unavailable,
}

impl Reading for Gauge {
    fn read(*self) -> !ReadErr u32 {
        error ReadErr.Unavailable
    }
}
~~~

~~~flurry
-- 拒绝 3：普通安全 trait 不能使用 unsafe impl；反之 unsafe trait 不可省略 unsafe impl。
unsafe impl Reading for Gauge {
    fn read(*self) -> u32 {
        self.value.*
    }
}
~~~

~~~flurry
-- 拒绝 4：闭包类型禁止作为用户 impl 主体，即便经由 typealias 重命名也同样拒绝。
typealias MyClosure = %{offset: u32} fn(u32) -> u32;

impl Reading for MyClosure {
    fn read(*self) -> u32 { 0 }
}
~~~

~~~flurry
-- 拒绝 5：默认方法只能在 trait 自身要求下检查，不能访问具体类型碰巧拥有的字段。
trait BadDefault {
    fn read_hidden(*self) -> u32 {
        self.value.*
    }
}
~~~

~~~flurry
-- 合法示例（显式负实现提供开放世界稳定否定证据）vs 拒绝 6（开放世界无否定证据）：
-- 假设 Disabled 与 Meter 归属不同包，或 Meter 为开放泛型参数。
impl not Disabled for Meter {}

fn use_enabled_meter(meter: *Meter) {
    -- 合法：显式负实现提供了 not (Meter :- Disabled) 的稳定证明。
    show_enabled(meter);
}

fn bad_open_naf(item: *T)
where T :- Reading + Named
{
    -- 拒绝 6：当前未见 T :- Disabled 的正向实现，不自动证明 not (T :- Disabled)（禁止 NAF）。
    show_enabled(item);
}
~~~

~~~flurry
-- 关联初始化返回运行时函数值：编译期完成选择，运行时仅调用所选函数。
fn inc_one(x: u32) -> u32 { x + 1 }
fn inc_two(x: u32) -> u32 { x + 2 }

comptime fn pick_step(fast: bool) -> fn(u32) -> u32 {
    if fast { inc_two } else { inc_one }
}

trait Stepper where fast: bool {
    assoc step_fn: fn(u32) -> u32 = pick_step(fast);
}

struct Runner where fast: bool {}
impl Stepper<fast> for Runner<fast> where fast: bool {}

fn apply_step(x: u32) -> u32 {
    Runner<true>.as(Stepper<true>).step_fn(x)
}
~~~

上例中 `pick_step(true)` 在编译期求值并冻结出对 `inc_two` 的函数引用，`apply_step(5)` 在运行时直接调用 `inc_two(5)` 得到 `7`。如果接口方法本身带有程序验证契约（如 `requires x > 0`），而目标普通 callable 类型无法承载该程序契约，则试图将该 trait 方法值隐式降级为普通裸函数指针的做法会被编译器明确拒绝。

~~~flurry
-- 拒绝 7：接口形成条件不能循环自证。
trait NeedsFlag where enabled: bool, requires enabled {}

-- 即使约束中写了 T :- NeedsFlag<flag>，也必须独立证明 flag 满足 NeedsFlag 的形成条件，
-- 不能从“假定 T :- NeedsFlag<flag>”反向推出 flag 为 true 以使该接口合法形成。
fn bad_formation(x: *T)
where flag: bool, T :- NeedsFlag<flag>
{
    let _ = x;
}
~~~

## 与 Rust / Zig / C / C++ 的关键差异

Rust 同样提供默认方法、关联项、supertrait 与 `unsafe trait`；区别在于 Rust 将关联类型（`type Item;`）与关联常量（`const N: usize;`）分为不同声明形式，而 Flurry 统一通过 `assoc id: type_expr` 直接给出关联值的类型，并用 `for<...>` 承载参数化关联项，同时把编译期值求值与 `final` 特化边界纳入统一规则。[Rust traits](https://doc.rust-lang.org/reference/items/traits.html)

Zig 可以在 `comptime` 代码中检查类型是否包含指定声明或常量；C 通常把相关常量与函数指针表打包进结构体一并传递；C++ 的 concepts 检查表达式合法性，由类模板及其特化提供成员类型与实现。这些机制各有其组织方式，但均不等同于 Flurry 中“一份名义 trait implementation 作为关联项、契约与两相成员统一来源”的模型。[Zig comptime](https://ziglang.org/documentation/master/#comptime)、[C11 §6.7.6.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)、[C++ constraints](https://eel.is/c++draft/temp.constr)

## 运行时实现设计引导

1. **编译期关联项消去**：类型为 `Type` 的关联项以及编译期已冻结的常量关联值在进入最终机器码生成前应完全消去，不占用对象内存或运行时寄存器。
2. **默认方法静态/动态绑定**：默认方法内部调用同一接口的其他成员时，必须直接绑定到当前实现证据所支持的入口，绝不能在运行时按字符串重新查表。
3. **父接口证据交付**：调用父接口成员时，静态已知路径可直接展开为对应父实现的入口调用；通过动态接口调用时，则从动态接口所携带的父接口分派证据取得入口。两种路径都必须完整兑现父接口的契约与环境要求。
4. **运行时关联函数值**：经关联初始化冻结的运行时函数值在运行时退化为对应的直接函数入口或带已验证环境的调用描述，初始化阶段自身的编译期计算不进入运行时产物。

## 编译器实现引导

实现 trait 声明与契约检查时，前端按以下六步推进：

1. **建立接口声明表**：为每个 trait 建立唯一声明身份、参数上下文、父接口列表、`unsafe`/`pure comptime` 标志与成员表，分别记录每个成员的 phase（runtime / comptime）与执行阶段。
2. **定义端检查默认项与关联依赖图**：在 trait 声明自身的要求上下文下检查所有关联项默认值与默认方法主体，同时构建关联项依赖图以尽早发现循环依赖。
3. **成员匹配与补全**：针对每份 `impl`，将实现成员与接口成员逐一配对，补入未覆盖的默认关联项与默认方法，并严格诊断缺项、重复项、非法 `unsafe` 标注以及不属于目标接口的多余项。
4. **代入与全契约验证**：将具体 `Self`、接口实参与关联项代入签名后，验证全部成员的参数类型、返回类型、执行阶段、纯度、安全边界、错误行、效应行以及前置/后置条件。在特化可覆盖边界上保留 DR-0013 B1 的符号化隔离。
5. **父接口合取消解与环检测**：将父接口与 trait bound 中的 `+` 合取拆解为对同一主体的逐项能力义务，分别取得有效实现证据；保留各自独立的成员来源，并检测递归父接口要求中的无进展环。
6. **提交结构化证据**：仅当全部检查通过后，才向实现世界登记完整成员表与实现证据；任何检查失败的实现都不得留下半成品供后续查询依赖。

### 契约与否定查询的分层职责

- **契约检查**：可按内部验证义务 `trait 前提 => impl 前提` 与 `impl 结果保证 => trait 结果保证` 组织，但这两条蕴含必须建立在签名匹配与合法适配前提均已成立的基础之上。错误行与代数效应行的兼容性必须使用行子集/行消去关系判定，不能简化成普通布尔蕴含。
- **否定查询**：`requires not (T :- C)` 必须交由 PTC 的否定查询路径处理，完整保留当前实现世界及其三类合法排除依据（DR-0013 A1）；严禁把正向候选检索未命中直接翻转为否定证据。
- **复杂度与诊断**：关联项依赖图检查在固定图上为 O(V + E)；具体关联项求值与 PTC 求解的开销另行受预算控制。求值超限与循环依赖必须作为明确诊断报告，绝不能静默回退到任选默认值。

### 初始化返回匿名编译时函数

关联值初始化不仅能返回标量或类型，还可以返回无捕获的匿名编译时函数（`comptime fn(...) -> ...`）。无捕获 lambda 保留其已类型检查的主体与参数绑定；冻结操作本身不会提前调用 lambda 主体，也不会将匿名 lambda 伪装成具名顶层函数。下例在具体实现选定后取得编译期回调，于编译期调用它，再把计算出的布尔值交给运行时实例：

~~~flurry
comptime fn select(enabled: bool) -> comptime fn(bool) -> bool {
    if enabled { |value| not value } else { |value| value }
}
fn decide(comptime flag: bool) -> bool { flag }
trait Flags where enabled: bool {
    assoc callback: comptime fn(bool) -> bool = select(enabled);
    fn get() -> bool { decide(Self.as(Flags<enabled>).callback(true)) }
}
struct Holder where enabled: bool {}
impl Flags<enabled> for Holder<enabled> where enabled: bool {}
fn run() -> bool {
    not Holder<true>.as(Flags<true>).get()
        and Holder<false>.as(Flags<false>).get()
}
~~~

在 `Holder<true>` 实例中，`select(true)` 冻结出 `|value| not value`，调用 `callback(true)` 得到 `false`；在 `Holder<false>` 实例中得到 `true`，因此 `run()` 返回 `true`。当前这条分阶段关联值冻结路径仅直接支持无捕获匿名函数；带有捕获环境的闭包若需要独立跨阶段冻结，仍需完整的环境图传递机制，编译器绝不能通过悄悄丢弃捕获变量或擅自提前求值主体来绕过该边界。

### 名义类型参数提供的域证据

名义结构体或枚举的编译期值参数可以直接传递给 trait 的值参数。在泛型定义端检查时，编译器使用该值参数的**声明域**（declared domain）来验证类型合法性，随后再匹配对应实现；编译器不会仅仅因为目标 trait 声明要求一个 `bool` 就把未知参数反推认作 `bool`。接续上例的 `Flags`、`select` 与 `decide`：

~~~flurry
struct Switch where enabled: bool {
    pub fn get() -> bool {
        decide(Switch<enabled>.as(Flags<enabled>).callback(true))
    }
}
impl Flags<enabled> for Switch<enabled> where enabled: bool {}
~~~

在 `Switch` 的泛型定义内部，`enabled` 尚未取得具体值 `true` 或 `false`，但它的声明身份以及属于 `bool` 域的事实已经静态确立。待实例化为 `Switch<true>` 或 `Switch<false>` 后，再依据实际参数值执行关联项初始化。需要注意：两个不同声明的值参数即使拥有相同的声明域（例如同为 `bool`），也绝不能仅凭域相同就判定为同一个值；值域证据只回答“参数属于什么类型域”，既不替代额外的 trait bound，也不替代程序级验证规格。

名义类型头部的 trait bound 同样会向其方法与成员保留接口所承诺的全部类型保证，包括通过父 trait 继承而来的保证。下例中，`convert` 在泛型定义端就能直接利用 `Same` 提供的 `S == T` 保证，不必等到 `bool` 实例出现才完成类型检查：

~~~flurry
trait Same where T, enabled: bool, requires Self == T {}
impl Same<T, enabled> for T where T, enabled: bool {}
struct Conversion where enabled: bool, T, S :- Same<T, enabled> {
    pub fn convert(value: S) -> T { value }
}
fn example() -> bool { Conversion<true, bool, bool>.convert(true) }
~~~

如果去掉 `S :- Same<T, enabled>` 这一约束，`convert` 函数体便立刻丧失 `S == T` 的依据并在定义端报错；同理，在调用点传入不满足 `S == T` 的具体类型（如 `Conversion<true, bool, u32>`）也会被立即拒绝。此外，对于接口中仅约束接口参数而不涉及 `Self` 的良构形成条件，调用点仍须独立证明这些形成条件成立——绝不能循环论证，从“先假定该接口成立”反向推导出“该接口可以合法形成”。

### 调用带捕获的关联 comptime 回调

当一次关联 comptime 回调调用的全部输入均已在实例化时确定、且整个调用表达式不再依赖调用者的运行时局部绑定时，实例化管线可以将“关联项初始化”与“对该回调的编译期调用”合并在同一次编译期求值（invocation）中执行，最终只冻结这次调用产出的结果值。这样捕获环境在本次调用结束前一直处于活跃状态，不必先把带捕获的闭包本身冻结成独立的跨阶段值：

~~~flurry
typealias Callback = %{flag: bool} comptime fn() -> bool;
comptime fn make(flag: bool) -> Callback { || flag }
trait Flags where enabled: bool {
    assoc callback: Callback = make(enabled);
}
fn decide(comptime value: bool) -> bool { value }
struct Holder where enabled: bool {
    pub fn get() -> bool {
        decide(Holder<enabled>.as(Flags<enabled>).callback())
    }
}
impl Flags<enabled> for Holder<enabled> where enabled: bool {}
fn example() -> bool { Holder<true>.get() and not Holder<false>.get() }
~~~

在同一次合并求值内部，嵌套闭包与可变捕获完整保留其状态语义，且一切程序前置/后置条件仍按正常规则检查。必须明确该路径的语义边界：
- 它不代表带捕获闭包已经可以任意作为独立值跨阶段传递；如果闭包作为返回值或独立实例输入离开本次合并调用，仍需要对应的环境传递支持。
- 运行时回调（普通 `fn`）绝不会借此路径获得编译期执行权限。

必需的编译期实参表达式也可以先在局部建立绑定、执行条件分支，再把结果传给关联回调。例如，将上例回调扩展为接收一个布尔实参，并配合带前置条件的编译期辅助函数 `identity`：

~~~flurry
typealias Callback = %{flag: bool} comptime fn(bool) -> bool;
comptime fn make(flag: bool) -> Callback { |value| flag and value }
comptime fn identity(value: bool) -> bool where requires value { value }

-- Holder.get 的主体：
decide(do {
    let value = if enabled { identity(true) } else { false };
    Holder<enabled>.as(Flags<enabled>).callback(value)
})
~~~

`enabled` 尚未在泛型定义端确定时，整个 `do { ... }` 实参表达式保持为未求值的编译期残余并保留到实例化阶段；待 `enabled` 确定为 `true` 或 `false` 后，局部绑定、条件分支、`identity` 的调用以及关联回调的执行全部在同一次 invocation 中求值。`identity` 的前置条件 `requires value` 仍在求值时严格检查（例如分支误写为 `identity(false)` 将在实例化求值时失败）。最后，在关联值尚未完成具体化之前，程序验证层只知道它的静态类型范围，绝不会擅自穿透并猜测其初始化函数的返回值，也不会把属于程序验证层的布尔契约错交给类型命题求解器 PTC。

下表总结了四类关联函数值与回调在跨阶段冻结和求值上的精确边界：

| 关联值/回调形态 | 实例化与冻结方式 | 核心语义限制 |
|---|---|---|
| 无捕获 `comptime fn` 匿名函数 | 冻结已检查主体与参数绑定，不提前执行主体 | 不伪装成具名顶层函数；调用时按编译期阶段求值 |
| 带捕获 `comptime` 回调且输入闭合的即时调用 | 将关联初始化与回调调用合并在同一次 invocation 中，只冻结最终结果 | 嵌套闭包与可变捕获保留状态；不代表闭包可独立跨阶段逃逸 |
| 带捕获 `comptime` 闭包作为返回值或独立实例输入离开调用 | 需要完整跨阶段环境图传递支持 | 严禁丢弃捕获变量或提前执行主体来绕过边界 |
| 运行时函数值 / trait 方法值 | 在 comptime 完成选择并冻结声明身份、来源与实参，运行时再调用 | 带未消去程序契约的 trait 方法值拒绝退化为普通裸 callable |
