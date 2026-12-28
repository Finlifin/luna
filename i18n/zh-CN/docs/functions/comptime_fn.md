# 参数阶段与子句

**语言：** [English](../../../../docs/functions/comptime_fn.md) · 简体中文

## Intro

在一个系统级与元编程统一表达的语言里，函数的全部输入未必在同一时刻具备。类型参数与常量配置可以在编译期率先确定具体要生成哪一个函数实例；普通实参要等到程序真正运行时才携带实际数据进入函数体；`quote` 输入则既不要求在编译期拥有未来的运行时值，也不把参数降格为普通不透明数据，而是保留运行时符号及其绑定关系，使编译期逻辑与验证规格能够准确描述未来的代码或内存访问，而不偷读尚未发生的运行时状态。

阅读任何带有泛型、依赖签名、编译期选择或代码生成能力的函数接口时，最先要划清的边界只有一条：**“在编译期确定哪一个实例”** 与 **“在运行期或目标阶段执行该实例”** 是两件彼此独立的事。前者决定类型身份、成员分派、条件分支裁剪、契约实例化与静态布局；后者决定控制流、实参求值副作用、资源所有权移动与内存读写。只要把这条阶段分界与参数供应协议（位置、命名、可选默认、隐式、变参收集）分开看清，无论多复杂的依赖类型签名、高阶编译期回调或内存效果规格，都可以按固定步骤逐项拆解。

本文与同组其他章节的分工如下：

- 普通调用的求值顺序、所有权交付与返回清理见 [定义、调用与返回](calls-and-returns.md)。
- 位置实参、具名可选参数与变参收集的通用路由规则见 [参数与默认值](parameters.md) 与 [参数 elaboration](parameter-elaboration.md)。
- `requires`、`ensures`、`outcomes`、错误行与代数效应的契约语义见 [函数契约与效果](contracts-and-effects.md)。
- `inline` 与 `quote fn` 的展开与上下文接入规则见 [Inline 与 quote fn](inline-and-quote.md)。
- 编译期纯性、范式头与实例化流水线的核心模型见 [纯性与范式](../comptime/purity-and-normal-form.md) 与 [规范化与实例化](../comptime/normalization-and-instantiation.md)。

## 语法

~~~text
comptime_function -> pure? comptime fn id(parameter*) (-> result)? clauses? (block | (= expr))
comptime_param -> comptime parameter
quote_param -> quote parameter
trait_bound_decl_clause -> id :- expr
quote_decl_clause -> quote decl_clause
optional_decl_clause -> .id : expr = expr
normal_form_head_def -> pure comptime fn id<parameter*> (-> result)? clauses? (block | (= expr))
~~~

子句参数、普通形参和返回类型都复用同一套表达式语法，不需要为“类型层”与“值层”另造两套彼此割裂的语法体系。参数列表按从左到右、先子句后形参再到结果的次序建立依赖关系：普通形参可以依赖子句参数及排在前面的普通形参，返回类型与后置契约可以同时依赖子句参数和普通形参。完整的词法与语法汇总见 [全局语法](../../../../docs/grammar/syntax)。

各核心产生式在函数接口中的语义职责如下：

| 产生式 | 语法形态示例 | 语义职责与边界 |
|---|---|---|
| `comptime_function` | `pure comptime fn Identity(T: Type) -> Type { T }` | 声明在编译期执行的显式 `comptime fn`；圆括号调用执行其函数体并产生编译期值；可选标注 `pure` 纳入编译期纯性核验 |
| `comptime_param` | `fn choose(comptime left_side: bool, a: u32, b: u32) -> u32` | 在普通函数中将单个形参固定为编译期输入，参与实例选择与依赖签名形成，运行期不占形参槽位 |
| `quote_param` | `predicate modify(quote target: lift Any) -> MemoryEffect` | 接收运行时符号或代码描述及其词法／上下文绑定，而非求值后的运行时数据 |
| `trait_bound_decl_clause` | `where T :- Readable + Tagged` | 在 `where` 子句中同时引入类型参数 `T` 与正向 trait 要求；等价于 `T, requires T :- Readable + Tagged` |
| `quote_decl_clause` | `where quote .allocator: lift *A = DefaultAllocator.default` | 在子句位置声明运行时依赖的符号绑定，用于运行时依赖类型（如分配器身份）与环境交付计划 |
| `optional_decl_clause` | `where .Es: meta.List<Type> = [bool]` | 为子句参数提供前导点号标记的可选槽位与默认计算表达式；位置实参跳过它，调用者通过 `.id = expr` 显式覆盖 |
| `normal_form_head_def` | `pure comptime fn Identity<T> -> Type { T }` | 声明保留范式头的定义；使用尖括号 `<...>` 构造应用时保留头与实参作为规范类型身份，不通过展开函数体化简结果 |

需要注意两处关键语法区分：

1. **圆括号 `(...)` 与尖括号 `<...>` 不可混用**：`pure comptime fn F(T: Type) -> Type` 是普通编译期函数，调用 `F(u32)` 会执行函数体；`pure comptime fn F<T> -> Type` 是范式头定义，应用 `F<u32>` 保留范式头身份而不展开函数体。两者属于不同的定义种类，不能通过简单替换括号来互换语义。
2. **可选子句的点号前缀属于声明与调用协议的一部分**：`optional_decl_clause` 中的 `.id` 明确宣告该槽位不参与位置匹配，只能被省略取默认值或通过 `.id = expr` 具名供应，从而避免与位置参数及尾部变参收集发生歧义。

## 正式定义

### 定义种类与执行阶段

在 Flurry 中，“定义是否带编译期参数”与“定义的主体在何时执行”由正交规则决定，不能仅凭声明中出现 `where` 或 `comptime` 就将整个函数归为编译期函数。

1. **显式 `comptime fn`**：主体在编译期执行。其参数默认处于编译期阶段（除非另行标注 `quote` 等特殊输入形态），调用点必须处于允许编译期求值的上下文或经由明确的跨阶段协议（如 `Splice`）交付结果。
2. **带子句参数的普通 `runtime` 定义**：任何带有 `where` 子句参数的函数、结构体、枚举、类型别名或 trait，在语义上都对应一个“接收这些子句参数的外层编译期定义”；该外层定义完成实例化后产生的内层产物，仍然保留其原本的阶段属性——例如参数化的普通 `fn` 实例化后依然是 runtime 函数，参数化的 `quote fn` 实例化后依然是 `quote fn`。
3. **普通函数中的 `comptime` 参数**：在普通 runtime 函数签名中出现的 `comptime` 形参仅约束该输入的求值与交付阶段，不会把该函数整体变成 `comptime fn`。运行时主体中的普通操作不会自动在编译期提前执行。
4. **`quote fn`**：`quote fn` 遵循确定的代码接入与上下文绑定规则，同样不属于 `comptime fn`。它的 `implicit quote` 参数负责对接调用点上下文中的运行时绑定，而非在编译期读取运行时值。
5. **`derive fn`**：派生器的参数遵循 `comptime fn` 的参数规则，派生过程在编译期运行并生成目标 `impl`；但生成出来的各个方法究竟在编译期还是运行期执行，完全由生成的方法声明与实现自身的阶段修饰（`impl` 或 `comptime impl`）决定。
6. **范式头（normal-form head）**：使用 `pure comptime fn id<parameter*> -> Type` 定义的范式头，其尖括号应用保留头身份与全部实参，绝不通过展开函数体来取得普通调用结果。即便某个 `typealias` 指向该范式应用，该类型别名也严格保留范式头的类型身份边界。普通 `comptime` 调用与范式应用的完整语义区别见 [纯性与范式](../comptime/purity-and-normal-form.md#范式头normal-form-head与子句参数)。

下表总结了函数与类型接口中常见输入成分在编译期与运行期各自实际承载的内容：

| 接口中出现的内容 | 编译时取得什么 | 运行时取得什么 | 典型语义边界 |
|---|---|---|---|
| 子句类型参数 `T` | 类型身份、布局元信息及可用约束（trait bound / `requires`） | 不传入任何运行时的 `Type` 值 | 运行时不存在“万能类型对象”；仅在需要动态接口时按显式表示交付 |
| 子句中的值参数 | 对应的实例化值及后续依赖关系 | 按实际依赖规则保留必要对象关系；纯静态编译期值不在运行时占普通形参槽位 | 不同值实参形成不同实例身份，不因擦除后签名相同而合并 |
| 普通函数的 `comptime` 参数 | 决定本次函数实例与延迟签名的编译期值 | 其余普通 runtime 参数与已选定的实例主体 | 调用点必须能在编译期提供该值；不可由普通 runtime 局部直接充当 |
| 普通参数 | 声明类型、资源责任与合法操作契约 | 本次运行时调用实际传入的值 | 编译期仅依据类型与契约核验，不偷读未来实参值 |
| `quote` 输入 | 代码片段／符号身份及其绑定关系 | 接入目标程序后实际对应的运行时对象或访问位置 | 不能在编译期借符号读取未来内存；与数据的 `Splice` 分开核验 |
| `quote fn` 的 `implicit quote` 输入 | 调用点上下文（contextual）中的对应符号描述 | 被上下文绑定的实际 runtime 对象 | 依赖调用点词法与上下文环境，不可通过无上下文的 `Any` 凭空恢复 |

#### 供应方式与阶段的正交判定

**同一个参数“如何由调用者供应”与“它属于哪一个阶段”必须分别判断，互不豁免。** 无论参数是位置供应、具名供应、可选默认（`.name = default`）、`implicit` 自动补齐还是变参收集（`...items`），只要其声明要求编译期阶段，调用点就必须在对应的编译期位置提供合法的编译期输入：

- `comptime implicit` 参数必须在编译期上下文中解析并完成供应；
- `comptime .flag: bool = true` 可选参数在省略时于编译期计算默认值，在显式写成 `.flag = expr` 时，`expr` 也必须是编译期合法表达式，**具名供应绝不豁免阶段要求**；
- `comptime ...labels: Tuple<str, str>` 收集参数中的每一项元素（或通过 `.labels = expr` 提供的完整聚合）都必须在编译期完成。

下面的反例演示了两个常见误解：一是企图用普通 runtime 变量通过具名语法覆盖 `comptime` 可选参数；二是误以为带有 `where` 子句的普通函数可以在编译期常量位置直接调用。

~~~flurry
fn pick(a: u32, b: u32, comptime .use_left: bool = true) -> u32 {
    inline if use_left { a } else { b }
}

fn identity(value: T) -> T where T { value }

-- 拒绝：具名供应不豁免 comptime 阶段要求；runtime_flag 是普通运行时参数。
fn bad_named_stage(runtime_flag: bool) -> u32 {
    pick(1, 2, .use_left = runtime_flag)
}

-- 拒绝：identity 是带类型子句的普通 runtime 函数，实例化产生 runtime 函数，
-- 不能在需要编译期求值的 const 初始化中直接调用其主体。
const BAD_CONST: u32 = identity<u32>(7);
~~~

### 成员函数中的父类型值参数

结构体、枚举等参数化类型可以在自身 `where` 子句中声明值参数；该类型作用域内的成员函数（无论是 `comptime fn` 还是普通 runtime `fn`）都可以直接在其函数体中读取父类型的值参数。更进一步，父类型的值参数域本身还可以依赖排在它前面的父类型参数（例如 `where T, tag: T`）。在选择成员函数实例时，编译器保留父类型完整的类型实参与值实参，绝不会把同一个成员函数在不同值实参下的实例混用。

~~~flurry
struct Holder where T, tag: T {
    pub comptime fn read_at_comptime() -> T { tag }
    pub fn read() -> T { tag }
    pub fn callback() -> fn() -> T { || tag }
}

fn run() -> bool {
    Holder<bool, true>.read() and not Holder<bool, false>.callback()()
}
~~~

在这段代码中，需要从三个层面准确理解 `tag` 的语义地位：

1. **实例化输入而非运行时闭包捕获**：在 `Holder<bool, true>.callback()` 中，返回的闭包类型是无捕获环境的普通函数类型 `fn() -> T`，而不是带捕获环境的闭包类型。这是因为 `tag` 来自父类型的编译期实例化输入，不是运行时栈帧上的局部变量；将其读入闭包主体不会引入任何运行时捕获槽。
2. **不同阶段的取值机制**：
   - 在 `comptime fn`（如 `read_at_comptime`）中，编译期调用直接从选定的父类型实例读取该值。
   - 在普通 runtime 成员函数（如 `read` 和 `callback`）中，实例在进入 IIR 之前，必须把已经确定的父类型值参数重建为具体常量——这一重建覆盖函数主体以及其中嵌套闭包主体里对该参数的全部读取。
3. **域检查与范式边界**：值参数的合法域和固定宽度整数的范围始终由父类型的构造规则严格核验，绝不能借成员函数访问绕过。此处的参数替换只替换参数绑定身份，**不展开任何 normal-form 头**。

#### `BodyIr` 值读取节点的不变量与 IIR 边界

在编译器内部中间表示中，读取父类型或外层声明值参数的 `BodyIr` 节点必须满足以下硬性不变量：

| 检查项 | 合法状态 | 必须拒绝的非法状态 |
|---|---|---|
| 装载值种类 | 符合声明域的闭合编译期值（如布尔、范围内定宽整数、合法记录／标量值） | 装载 `Type` 值、未绑定的调用槽位，或与已知标量域不符的值 |
| 整数范围 | 固定宽度整数（如 `u8`、`i32`）满足目标位宽的上下界 | 超出声明位宽范围的整数值 |
| 抽象域处理 | 当值参数域依赖尚未具体化的前置类型参数（如 `tag: T`）时，在泛型定义期保留抽象域描述，待实例化给出具体 `T` 后执行域检查 | 跳过实例化后的域核验，或以定义期未决为由放行非法实参 |
| 残余调用捕获 | 残余调用对父类型值参数的捕获遵守与主体直接读取完全一致的域与重建边界 | 对闭包或延迟调用放宽域校验或跳过常量重建 |
| 进入 IIR 前的完备性 | 进入 IIR 之前必须全部完成常量重建 | 将未重建的 `BodyIr` 值读取节点直接下发给运行时后端 |

#### 成员函数实例的准入检查（Admission Check）

即使一个成员函数的函数体**完全不读取**父类型的某个值参数，只要调用者显式取得该成员函数的实例（包括调用它、或者把它作为函数值取出），编译器依然必须在**查询实例缓存之前**与**执行函数体之前**先检查继承而来的父类型值参数域：

1. **完整实参替换**：对存在依赖关系的域（如 `tag: T` 或字段类型为 `T` 的记录参数），先按本次提供的完整声明实参完成类型替换。
2. **字段与范围核验**：替换完成后，逐项检查记录字段类型、字段数量与固定宽度整数范围是否匹配。
3. **无函数体的 runtime 函数身份**：外部声明或仅声明签名、无函数体的 runtime 成员函数同样适用上述准入检查；同时，合法取得一个 runtime 函数身份只代表它是一个合规的函数值或调用目标，**绝不授予在编译期执行该 runtime 函数主体的权限**。

下表展示了成员函数实例从解析到降码的完整生命周期，明确准入检查与常量重建所处的位置：

| 流水线阶段 | 执行动作 | 关键不变量 |
|---|---|---|
| 1. 解析父类型与成员路径 | 绑定父类型声明与完整类型／值实参列表 | 保留全部父类型实参，不因成员体未使用就提前丢弃 |
| 2. 准入检查（缓存查询之前） | 用完整声明实参替换依赖域，核验记录字段与定宽整数范围 | 域或范围不合法立即拒绝，不污染实例缓存 |
| 3. 缓存查询与主体检查 | 按声明、完整父类型实参与成员自身实参检索或实例化 | 保留 normal-form 头，不展开头体 |
| 4. 阶段分流 | `comptime fn` 直接由选定实例读取值；runtime 成员进入 IIR 前执行常量重建 | 闭包与残余捕获一并完成常量重建；绝不将未重建的 `BodyIr` 值读取节点交给后端 |

~~~flurry
struct ByteBox where n: u8 {
    pub fn constant_true() -> bool { true }
    pub fn external_probe() -> bool;
}

-- 拒绝：即使 constant_true 的函数体完全没有读取 n，
-- 取得 ByteBox<300>.constant_true 时仍须先通过父类型 n: u8 的范围准入检查。
fn bad_out_of_range_member() -> fn() -> bool {
    ByteBox<300>.constant_true
}

-- 拒绝：即使 ByteBox<7>.external_probe 通过了准入检查并取得了合法函数身份，
-- 它仍然是 runtime 函数，不能在编译期求值调用。
const BAD_CALL: bool = ByteBox<7>.external_probe();
~~~

### 依赖次序

一个函数签名的语义绑定严格按照以下三层顺序建立：

1. **子句参数层（`where`）**：从左到右依次建立子句中的类型参数、值参数、`quote` 子句参数与可选子句参数，以及相应的 `requires` 约束。
2. **普通形参层（`(...)`）**：在全部已建立的子句绑定可见的前提下，从左到右依次建立普通形参（含 `comptime` 形参、`quote` 形参、可选形参与变参收集）。
3. **结果与后置契约层（`-> result` 及结果相关子句）**：在子句参数与普通形参均已建立的前提下，建立返回类型、可选具名结果以及 `ensures` / `outcomes` 等结果契约。

在这条链条中，**后项可以依赖任意前项，但绝不能反向引用尚未建立的后项**。

#### 签名依赖次序 vs. 运行时显式实参求值次序

极易混淆的一点是把“签名的依赖建立次序”误认为“调用点实参的运行时求值次序”。Flurry 严格区分这两者：

| 维度 | 遵循的次序 | 说明 |
|---|---|---|
| 签名形成、类型替换与默认值补齐 | **声明依赖次序**（子句 -> 前序形参 -> 后续形参 -> 返回类型） | 省略的默认值只能引用它之前已经就绪的参数；依赖链不可成环或前向越界 |
| 调用点显式 runtime 实参求值 | **调用点源码书写次序**（从左到右） | 即使调用者以具名形式把后面的形参写在前面（如 `f(.second = g(), .first = h())`），仍然先求值 `g()` 再求值 `h()`，再按声明顺序补齐所有省略的默认值 |

也就是说，依赖次序约束的是**类型签名与参数交付的逻辑依赖关系**，不会把调用点显式书写的 runtime 实参悄悄重排为按形参声明顺序求值。下面的运行示例清晰展示了两者的协作次序：

~~~flurry
fn emit(label: str, value: u32) -> u32 {
    println("{}={}", label, value);
    value
}

fn combine(
    .first: u32 = 10,
    .second: u32 = 20,
    .total: u32 = first + second,
) -> u32 {
    total
}

test {
    -- 源码中先写 .second 再写 .first，因此先打印 "second=2"，再打印 "first=1"；
    -- 显式实参全部完成后，才按声明次序补齐省略的 .total = first + second（结果为 3）。
    let result = combine(.second = emit("second", 2), .first = emit("first", 1));
    println("total={}", result);
}
~~~

运行测试依次输出 `second=2`、`first=1`、`total=3`。可以看到，`.total` 的默认表达式按声明依赖次序引用了前面已经就绪的 `first` 和 `second`，但并没有改变调用点显式实参从左到右的源码求值顺序。

#### 定义端检查（Definition-Site Checking）原则

Flurry 拒绝延迟到实例化才发现定义本身缺乏依据的模板式宽松检查。在检查泛型或参数化函数定义时，编译器只使用接口已经明确给出的依据，不要求也不允许依赖“将来某次具体实例化也许碰巧合法”：

- **对未知类型参数 `T`**：一切方法调用、字段协议、复制或清理操作，都必须有定义端声明的 trait bound 或 `requires` 依据（例如 `T :- Copy` 或 `T :- Readable`）。
- **对未知运行时值**：一切数组下标访问、除数非零、指针解引用或整数防溢出条件，都必须有定义端的程序契约（如 `requires n > 0usize`）或局部变量控制流细化证据。

~~~flurry
-- 拒绝：返回类型或前序参数不能依赖排在它后面的形参。
fn bad_forward_ref(a: defer Selected(flag), comptime flag: bool) -> bool {
    true
}

-- 拒绝：定义端没有为 T 声明 Copy，不能指望调用者只传入 u32 就放行重复按值交付。
fn bad_unconstrained_dup(value: T) -> Tuple<T, T> where T {
    (value, value)
}
~~~

### 裸标识符与 trait bound

在参数列表或子句中仅书写一个裸标识符 `id`（不附带 `: Expr` 类型标注）时，它并不是“无类型”或“动态类型”，而是由其所在的**声明语境**决定精确的语法展开规则：

| 声明语境 | 裸标识符 `id` 的正式展开 | 说明与边界 |
|---|---|---|
| `lambda` 参数列表（如 `\|x\| x + 1`） | 省略显式参数类型的普通形参 | 参数类型由调用上下文与函数体内使用情况共同推导与核验 |
| `typealias` / `newtype` / `where` 类型子句 / 范式头 `<...>` | `id: Type` | 类型参数的最常见简写，等价于显式声明其域为 `Type` |
| 返回 `MemoryEffect` 的 `predicate` 参数列表 | `quote id: lift Any` | 允许内存效果规格直接引用目标对象符号，无需为每个参数重复书写 `quote` 与 `lift Any` |
| 返回 `bool` 的普通 `predicate` 参数列表 | 普通形参（**不**自动 `quote`） | 普通逻辑谓词按常规参数规则检查，需要 `quote` 时必须显式标注 |

#### `:-` 的展开与否定要求边界

在 `where` 子句中，trait bound 简写 `T :- A + B` 是以下完整声明的语法糖：

~~~text
T :- A + B   ===   T, requires T :- A + B
~~~

其中 `T` 首先按类型子句裸标识符规则展开为 `T: Type`，再附加对 `T` 的正向 trait 组合要求 `A + B`。**否定要求（如要求类型不满足某 trait 或满足特定否定约束）必须显式写入 `requires` 子句中，绝不扩张 `:-` 的组合语法。**

~~~flurry
-- 合法：正向 trait 组合写在 :- 简写中，额外约束写在 requires 中。
fn inspect(value: T) -> bool
where T :- Copy,
    requires T :- Eq
{
    value == value
}

-- 拒绝：普通返回 bool 的 predicate 不会自动把裸参数展开为 quote，
-- 若需要接收未求值的运行时符号或显式类型，必须写出完整参数声明。
predicate bad_bool_pred(target) -> bool {
    true
}
~~~

### 普通函数的值子句

普通 runtime 函数的 `where` 子句不仅能声明类型参数，还可以声明**值参数**（value clause parameter）。值子句参数用于在编译期选择函数实例，**不会**在普通 runtime 参数列表中增加任何运行时形参槽位。函数实例的身份同时保留声明本身与完整的子句输入；函数主体中对该值参数的读取会在选定的实例中被替换为对应的常量值。

~~~flurry
struct Flag where enabled: bool {}

fn enabled(value: Flag<flag>) -> bool
where flag: bool, .fallback: bool = flag
{
    fallback
}

fn fixed() -> bool where flag: bool { flag }

fn run() -> bool {
    let off: fn() -> bool = fixed<false>;
    enabled(Flag<true>{}) and fixed<true>() and not off()
}
~~~

围绕值子句的推断、实例区分与跨特性交互，必须遵循以下完整规则：

#### 1. 推断来源、显式选择与实例身份区分

- 在 `enabled(Flag<true>{})` 中，普通实参的类型身份 `Flag<true>` 携带了编译期值实参 `true`，编译器据此推导出子句参数 `flag = true`，随后计算依赖 `flag` 的可选子句默认值 `.fallback = flag`（即 `true`）。
- 在 `fixed<true>()` 和 `let off: fn() -> bool = fixed<false>` 中，由于普通形参列表为空，没有任何实参可用于推导 `flag`，调用者必须通过尖括号显式指定实例。
- 不同的布尔值、不同的整数值或不同的具名结构体值子句实参，**绝不会被当作 `Type` 处理**，也不会仅仅因为擦除子句后产生的运行时函数签名完全相同（例如 `fixed<true>` 与 `fixed<false>` 的运行时类型都是 `fn() -> bool`）就合并为同一个实例。

#### 2. 嵌套调用的部分类型上下文与泛型效应请求

在嵌套函数调用中，当外层期望类型尚未完全确定时，部分类型上下文（partial type context）会严格区分**未知 `Type` 变量**与**未知值索引变量**：

- 例如，外层参数期望 `Flag<flag>`（其中 `flag` 尚未确定），而内层是一个泛型调用，最终返回 `Flag<true>`。编译器先完成内层调用并取得其结果类型 `Flag<true>`，再将结果类型与外层模板 `Flag<flag>` 对齐，从而确定外层的 `flag = true`，不会因把 `flag` 错认成类型变量而混淆求解。
- 泛型代数效应请求同样严格保留这一区分：`echo<Flag<true>>` 与 `echo<Flag<false>>` 是两个**完全不同**的效应操作实例，各自需要匹配的 `handler` 来处理。编译器**绝不会**根据当前作用域中“允许的效应行里恰好只有一个 handler”去反向猜测或补选未指定的值子句实例。

下例对比了“由返回类型上下文正常推导值索引”与“企图依赖效应行猜测值实例”的边界：

~~~flurry
fn identity_value(value: T) -> T where T { value }

fn accept_flag(value: Flag<flag>) -> bool where flag: bool { flag }

-- 合法：内层泛型调用先完成并交付 Flag<true>，再将结果类型对齐到外层模板 Flag<flag>，推出 flag = true。
fn nested_ok() -> bool {
    accept_flag(identity_value(Flag<true>{}))
}
~~~

~~~flurry
effect echo(value: T) -> T where T;

-- 拒绝：echo<Flag<true>> 与 echo<Flag<false>> 是不同效应操作实例；
-- 即使外层允许行仅包含 #echo<Flag<true>>，也不能用 echo<Flag<false>> 冒充，
-- 也不能省略必需的值索引让编译器从外层效应行反向猜测。
fn bad_effect_guess() -> #echo<Flag<true>> bool {
    let _ = echo<Flag<false>>(Flag<false>{})#;
    true
}
~~~

#### 3. 值子句参与后续 trait bound 与混合声明

同一签名中排在后面的 trait bound 可以直接引用前面的值子句参数，例如：

~~~flurry
struct Config {
    enabled: bool,
}

trait Read where cfg: Config {
    fn read(*self) -> bool;
}

fn read_with_flag(value: *T) -> bool
where flag: bool,
    T :- Read<Config { enabled: flag }>
{
    value.read()
}
~~~

在调用点进行实例化检查时，编译器同时核验两件事：一是实参是否满足 `flag` 自身的声明域（如 `bool`）；二是对应的 `T` 是否确实实现了 `Read<Config { enabled: flag }>` 这一具体 trait 实例。**值域错误或 trait bound 不满足，均会拒绝实例化。** 值子句可以与 `Type` 子句自由混合，也完全支持可选默认值 `.name: Domain = default` 与具名覆盖。

#### 4. 已绑定的 `meta.List<Type>` 作为值子句与 `defer` 延迟签名

在 Flurry 的通用机制中，`meta.List<Type>` 不是特殊的内置“类型列表语法分类”，而是由库绑定提供的普通编译期列表类型。因此，一个已绑定的 `meta.List<Type>` 也可以像 `bool` 或 `u8` 一样，作为普通函数或编译期函数的单个值子句输入：

~~~flurry
comptime fn First() -> Type where Es: meta.List<Type> { Es[0] }
comptime fn Defaulted() -> Type where .Es: meta.List<Type> = [bool] { Es[0] }

fn example() -> bool {
    let first: First<[bool, u8]>() = true;
    let fallback: Defaulted<>() = true;
    first and fallback
}
~~~

此处需要注意四条细节：

1. `Es` 是**一个**完整的类型列表值，而不是把多个独立子句参数打包出来的特判语法。
2. `First<[bool, u8]>()` 分两步执行：尖括号 `<[bool, u8]>` 先向子句槽位 `Es` 供应列表实参，随后的圆括号 `()` 调用这个 `comptime fn` 取得结果类型 `bool`。这个过程调用的是普通 `comptime fn`，**不会展开任何 normal-form 头**。
3. 默认列表可以通过具名语法 `.Es = [...]` 显式覆盖。
4. 列表元素必须全部为 `Type`，下标索引必须在边界内（空列表访问 `Es[0]` 被拒绝），调用输入的域始终按**已绑定的 `meta.List` 真实身份**核验——仅有相同的拼写或相同的函数体不能冒充该绑定身份。

当 runtime 函数的参数类型或返回类型需要检查 `Es` 的内部元素时，可以通过 `defer` 显式延后该类型计算，直到调用点取得具体列表后再形成签名：

~~~flurry
fn identity(value: defer First<Es>()) -> defer First<Es>()
where Es: meta.List<Type>
{
    value
}

fn example_instances() -> bool {
    let flag = identity<[bool]>(true);
    let byte = identity<[u8]>(42);
    flag and byte == 42
}
~~~

在定义检查阶段，尚未提供的 `Es` 仅具有抽象的 `meta.List<Type>` 身份——允许把它原样转交给其他接受 `meta.List<Type>` 的声明，但不能在定义阶段直接断言“它的第 0 个元素是什么”。`defer` 显式保留该类型计算；到调用点取得 `[bool]` 或 `[u8]` 后，编译器立即计算 `First<Es>()` 形成具体签名，并按该签名检查普通实参。传入空列表 `identity<[]>` 或传入与所得签名不匹配的实参（如 `identity<[bool]>(42)`）仍会被严格拒绝。反过来，如果签名中某处常量类型计算**没有引用任何尚未取得的子句值**，它会立即求值完成，不会仅仅因为身处泛型作用域中就被自动延后。

#### 5. 取得带延迟签名或默认子句的函数值

当显式提供的子句输入已经足以完成函数签名时，可以直接把该函数实例化结果作为一个一等函数值取出、保存、传递或捕获：

~~~flurry
fn apply(callback: fn(bool) -> bool) -> bool { callback(true) }

fn example_callback() -> bool {
    let callback: fn(bool) -> bool = identity<[bool]>;
    apply(callback)
}
~~~

形成函数值时遵循以下严格契约：

1. **即时完成签名与主体检查**：取得函数值时就完成具体签名的形成与对应函数体的检查；不同列表实例严格保持各自的参数域与结果域，例如 `identity<[u8]>` 的类型是 `fn(u8) -> u8`，不能赋给 `fn(bool) -> bool`。
2. **保留 `unsafe` 与程序契约，拒绝静默擦除前提**：`unsafe` 标记与程序契约不会在转为函数值时被悄悄剥离。特别地，因为当前的普通函数类型 `fn(...) -> ...` 尚未承载程序前置条件，**带有 `requires gate` 等程序前提的函数实例不能转换为不携带该前提的 `fn(...) -> ...`**——即使下一行看起来只会传入满足条件的实参也必须拒绝。对这类函数的直接调用仍照常检查前置条件。
3. **当前实现接通范围**：当前实现已接通“子句可由显式输入、已明确签名部分及默认值补全，且普通形参全部为 runtime”的函数值路径；仍需依赖普通 `comptime` 实参才能形成开放签名的函数，以及把含 `optional` / `implicit` 调用协议的参数转为普通函数值的能力，尚不能据此视为已经完成。
4. **泛型工厂与外层声明值转发**：泛型工厂可以合法地返回不丢失契约信息的函数值，例如：
   - 转发外层 `Type` 子句：`fn factory() -> fn(T) -> T where T { identity<[T]> }`；外层 `Type` 捕获随具体工厂实例传递，调用 `factory<bool>()(true)` 时先求值被调用表达式（得到函数值），再按源码顺序把普通实参各求值一次。
   - 转发外层声明值参数：外层 `where` 值参数保留各自的声明域，直到具体工厂实例给出值才实例化，绝不在检查泛型函数体时凭空猜测值：

~~~flurry
fn choose(value: defer First<Es>(), state: *bool) -> defer First<Es>()
where Es: meta.List<Type>, flag: bool
{
    state.* = flag;
    value
}

fn value_factory() -> fn(bool, *bool) -> bool where flag: bool {
    choose<[bool], flag>
}

fn use_factories() -> bool {
    var state = false;
    let yes = value_factory<true>();
    let no = value_factory<false>();
    let a = yes(true, state.ref);
    assumes state;
    let b = no(true, state.ref);
    a and b and not state
}
~~~

这里转发捕获的是 `where` 声明值 `flag`，而不是把普通运行时局部变量提升到编译期。不同值实参生成的工厂实例（`value_factory<true>` 与 `value_factory<false>`）必须保持严格区分；实现回归同时覆盖 `bool` 与 `u8`，原生示例通过实际的 `Copy` / `Drop` 协议验证状态指针 `state.ref` 的读写访问。

当默认子句本身已经足以补全全部子句输入时，可以直接通过裸函数名取得对应的函数值：

~~~flurry
fn defaulted(value: defer First<Es>()) -> defer First<Es>()
where .Es: meta.List<Type> = [bool] { value }

fn example_defaulted_callback() -> bool {
    let inferred = defaulted;
    let annotated: fn(bool) -> bool = defaulted;
    let byte: fn(u8) -> u8 = defaulted<.Es = [u8]>;
    inferred(true) and annotated(true) and byte(42) == 42
}
~~~

其规则如下：
- 沿已有的默认子句规则补齐缺失输入后，再形成开放签名并与期望的函数类型上下文核验。
- 上下文与默认补全所得签名不匹配时直接拒绝，**不会为了迁就上下文而反过来改写默认列表**（例如 `let bad: fn(u8) -> u8 = defaulted;` 会被拒绝）。
- 显式写出 `.Es = [u8]` 会跳过该位置的默认供应计算；省略该槽位时，默认表达式计算过程中的任何失败（契约失败、索引越界、预算耗尽）都正常传播。
- 这一规则绝不擦除普通形参上的 `optional` / `implicit` 等调用协议。

如果函数签名中已有部分位置不带 `defer` 且类型明确，编译器可以先从这些已明确的部分推导未知类型子句，再补齐依赖该子句的默认值：

~~~flurry
fn forward(value: T) -> defer First<Es>()
where T, .Es: meta.List<Type> = [T] { value }

fn reverse(value: defer First<Es>()) -> T
where T, .Es: meta.List<Type> = [T] { value }

fn example_context() -> bool {
    let from_parameter: fn(bool) -> bool = forward;
    let from_result: fn(u8) -> u8 = reverse;
    from_parameter(true) and from_result(42) == 42
}
~~~

在 `forward` 中，期望类型 `fn(bool) -> bool` 的参数位置直接推导出 `T = bool`；在 `reverse` 中，期望类型 `fn(u8) -> u8` 的返回位置直接推导出 `T = u8`；随后两者各自求值默认表达式 `[T]` 并完成另一端 `defer First<Es>()` 的签名。下表展示 `forward` 与 `reverse` 的分步推导流水线：

| 步骤 | `let f: fn(bool) -> bool = forward` | `let r: fn(u8) -> u8 = reverse` |
|---|---|---|
| 1. 收集已知非 `defer` 约束 | 从参数位 `value: T` 与 `bool` 推出 `T = bool` | 从结果位 `-> T` 与 `u8` 推出 `T = u8` |
| 2. 跳过待定 `defer` 注解 | `defer First<Es>()` 暂不贡献反向约束 | `defer First<Es>()` 暂不贡献反向约束 |
| 3. 按声明次序补默认子句 | 计算 `.Es = [T] = [bool]` | 计算 `.Es = [T] = [u8]` |
| 4. 形成开放签名 | 计算 `First<[bool]>() = bool`，得 `fn(bool) -> bool` | 计算 `First<[u8]>() = u8`，得 `fn(u8) -> u8` |
| 5. 与完整期望上下文核验 | `fn(bool) -> bool` 匹配，通过 | `fn(u8) -> u8` 匹配，通过 |

需要牢记四类必须拒绝的反例：

~~~flurry
fn gated(x: u32) -> u32
where requires x > 0
{
    x
}

-- 拒绝：普通函数类型 fn(u32) -> u32 尚未承载程序前置条件 requires x > 0，
-- 不能静默剥离前提把 gated 转为普通函数值。
fn bad_drop_precondition() -> u32 {
    let f: fn(u32) -> u32 = gated;
    f(1)
}

-- 拒绝：不会为了迁就期望类型 fn(u8) -> u8 而反向改写 defaulted 的默认子句 .Es = [bool]。
fn bad_override_default_by_context() -> fn(u8) -> u8 {
    defaulted
}

-- 拒绝：从 forward 的参数位推出 T = bool、补齐 .Es = [bool] 后，
-- 完整签名为 fn(bool) -> bool，与期望返回类型 u8 冲突。
fn bad_forward_mismatch() -> fn(bool) -> u8 {
    forward
}

-- 拒绝：identity<[u8]> 的签名是 fn(u8) -> u8，不能赋给 fn(bool) -> bool。
fn bad_list_instance_mismatch() -> fn(bool) -> bool {
    identity<[u8]>
}
~~~

#### 6. 成员方法的值子句与外层捕获

参数化类型的成员方法可以同时拥有外层类型捕获与方法自身的值子句。显式写在方法名后的尖括号只填写**方法自己的子句槽位**，不会覆盖或挤占外层类型已经固定的实参；同时，方法的值子句域与默认值都可以引用外层实例已经捕获的类型和值参数：

~~~flurry
struct Host where T {
    pub fn pick() -> T where value: T { value }
}

fn run() -> bool {
    let off: fn() -> bool = Host<bool>.pick<false>;
    Host<bool>.pick<true>() and not off()
}
~~~

此处 `Host<bool>` 已经确定 `T = bool`，因此 `pick` 的值子句 `value: T` 的具体域为 `bool`：`pick<true>` 与 `pick<false>` 合法，而 `Host<bool>.pick<'x'>` 因域不匹配被拒绝。若外层结构体还带有值参数 `enabled: bool`，方法声明 `where .fallback: bool = enabled`，那么省略 `.fallback` 时将直接使用该外层实例捕获的 `enabled` 值。

#### 7. 普通实参展开与普通 `comptime` 参数的联合推导

普通 runtime 实参的参数包展开（`...expr`）同样参与值子句的推导，包括由函数调用返回的参数包：

~~~flurry
struct Flag where enabled: bool {}

fn packet(value: Flag<flag>) -> Tuple<Flag<flag>, bool>
where flag: bool { (value, true) }

fn read(value: Flag<flag>, tail: bool) -> bool
where flag: bool { flag and tail }

fn run() -> bool {
    read(...packet(Flag<true>{}))
        and not read(...packet(Flag<false>{}))
}
~~~

编译器从参数包类型的各元素类型身份（这里是 `Flag<true>` 或 `Flag<false>`）推导 `flag`，**完全不读取运行时对象内容来选择实例**。若同一子句变量 `flag` 被包内或调用点的两个实参分别约束为 `true` 和 `false`，约束冲突会立即拒绝该调用。

值子句还可以与普通参数表中的 `comptime` 形参共同参与单次调用的推导。两者各自保留自己的阶段与槽位身份：子句从实参类型身份推导值，普通 `comptime` 形参则由调用点显式实参传入，依赖它的后续参数或返回类型在实例化时完成：

~~~flurry
struct Flag where enabled: bool {}

fn read(comptime T: Type, value: Flag<flag>, result: T) -> Tuple<T, bool>
where flag: bool, .fallback: bool = flag
{
    (result, fallback)
}

fn run() -> bool {
    let (value, enabled) = read(bool, Flag<true>{}, true);
    value and enabled
}
~~~

在 `read(bool, Flag<true>{}, true)` 中，返回类型 `Tuple<T, bool>` 与第三个形参 `result: T` 依赖普通 `comptime` 参数 `T = bool`，而可选子句 `.fallback` 等待从第二个实参推导出 `flag = true` 后再求值默认表达式。若传入 `read(bool, Flag<true>{}, 'x')`，仍会因为第三个实参 `'x'` 与 `T = bool` 冲突而被拒绝。

上述规则同样完整适用于成员方法：
1. 先固定外层实例捕获的类型与值实参；
2. 再由实参（含函数计算得到的参数包）推导方法自己的值子句；
3. 带接收者的方法调用严格先求值接收者，再按源码顺序求值参数包，且参数包生产表达式只执行一次；
4. 在展开完成并取得普通 `comptime` 实参之前，依赖该普通 `comptime` 形参的类型位置不会被误当成独立的子句变量参与错误推导，而是等待参数路由完成并取得对应 `comptime` 值后再代入检查。

下面的完整示例演示了带接收者的方法同时结合外层捕获、参数包展开与普通 `comptime` 形参时的求值与推导步骤：

~~~flurry
struct Reader where Base {
    pub fn extract(
        self,
        comptime Out: Type,
        marker: Flag<flag>,
        payload: Out,
    ) -> Tuple<Out, bool>
    where flag: bool, .fallback: bool = flag
    {
        (payload, fallback)
    }
}

fn make_reader() -> Reader<u32> {
    println("receiver");
    Reader<u32> {}
}

fn make_args() -> Tuple<Flag<true>, bool> {
    println("packet");
    (Flag<true> {}, true)
}

test {
    -- 执行与推导顺序：
    -- 1. 外层固定 Base = u32；
    -- 2. 先求值接收者 make_reader()（打印 "receiver"）；
    -- 3. 再按源码顺序求值普通 comptime 实参 bool 与参数包 make_args()（只打印一次 "packet"）；
    -- 4. 由包内元素类型 Flag<true> 推出 flag = true，并补齐 .fallback = true；
    -- 5. 将 Out = bool 代入 payload: Out，验证第二个包字段为 bool 后进入方法体。
    let (v, ok) = make_reader().extract(bool, ...make_args());
    println("{} {}", v, ok);
}
~~~

#### 8. Trait 方法的值子句与接口侧默认值

trait 方法同样可以声明值子句，并在 `impl` 中兑现。接口与实现之间必须保持**声明域兼容**：

~~~flurry
trait Pick {
    fn pick(self, value: T) -> T where T, tag: T;
}

struct Host {}
impl Pick for Host {
    fn pick(self, value: U) -> U where U, marker: U { value }
}

fn run() -> bool {
    Host{}.as(Pick).pick<bool, true>(true)
}
~~~

实现可以自由重命名子句参数（如将 `T, tag` 重命名为 `U, marker`），编译器按参数位置的对应绑定替换后比较后续依赖域（`tag: T` 与 `marker: U` 等价）。**即使某个值子句完全没有出现在普通形参类型或返回类型中，它的声明域依然属于接口契约的一部分**：如果接口声明 `where flag: bool`，实现绝不能擅自把它改成 `where flag: char` 或 `where flag: u8`。

当 trait 方法带有可选值子句（如 `where .flag: bool = true`）时，**默认值的求值时机固定在接口调用点，而非实现体内部**：

~~~flurry
trait Read {
    fn read(self) -> bool where .flag: bool = true;
}

struct Host {}
impl Read for Host {
    fn read(self) -> bool where .flag: bool = false { flag }
}

fn run() -> bool {
    Host{}.as(Read).read()
        and not Host{}.as(Read).read<.flag = false>()
}
~~~

在 `Host{}.as(Read).read()` 中，接口调用点先依据 `Read` 的契约取得默认值 `true`，再将完整的子句输入（`.flag = true`）传递给选中的 `Host` 实现——进入实现后**绝不会**重新计算实现签名上写的 `false`。当调用命中 trait 的默认方法体时，接口捕获与值子句输入同样完整保留；`comptime` trait 方法严格遵循完全相同的规则。

下面的反例汇总了普通函数展开冲突与 trait 方法值子句域不兼容两类错误：

~~~flurry
fn same_flag(a: Flag<flag>, b: Flag<flag>) -> bool
where flag: bool
{
    flag
}

-- 拒绝：两个实参分别将同一值子句变量 flag 约束为 true 与 false，产生推导冲突。
fn bad_conflicting_value_clause() -> bool {
    same_flag(Flag<true>{}, Flag<false>{})
}

trait StrictFlag {
    fn check(self) -> bool where flag: bool;
}

struct BadHost {}

-- 拒绝：即使 flag 未出现在普通形参或返回类型中，其声明域 bool 仍属于接口契约，
-- 实现不能将其改为 u8。
impl StrictFlag for BadHost {
    fn check(self) -> bool where flag: u8 { true }
}
~~~

### 子句位置输入的展开

在尖括号 `<...>` 供应子句实参时，除了逐项手写位置实参和 `.name = value` 具名实参外，还支持使用 `...packet` 展开一个编译期元组或列表。为了防止隐式转换与求值顺序歧义，展开路由、默认补全、`meta.List<Type>` 与 `Tuple` 之间的边界被精确规定如下。

#### 1. 纯类型子句中的 `Tuple` 位置展开

在类型子句入口，可以通过 `...packet` 展开一个 `Type` 值元组：

~~~flurry
struct Pair where A, .B: Type = A {
    first: A,
    second: B,
}

comptime fn packet(T: Type) -> Tuple<Type> { (T,) }

comptime fn Build(T: Type) -> Type {
    Pair<...packet(T)>
}

typealias Flags = Build(bool);

fn run() -> bool {
    let pair: Flags = Pair<...(bool,)> { first: true, second: false };
    pair.first and not pair.second
}
~~~

该路径的核心不变量包括：

1. **位置跳过可选槽位**：展开后的位置项只填入非可选的位置子句槽位，自动跳过带前导点号的可选子句（如 `.B`）；可选子句通过 `.name = value` 显式覆盖，或在省略时取默认值。
2. **求值次序与单次执行**：先按源码书写顺序把全部显式输入（包括展开包表达式与具名实参）各求值一次，再按声明顺序补齐所有省略的默认值。上例中 `packet(T)` 只调用一次，随后 `.B` 的默认值直接复用已经取得的 `A`。
3. **空包的副作用不可消除**：即使某个计算包的类型是空元组 `Tuple<>`（不贡献任何位置实参），其生产表达式仍必须在源码位置执行一次，不能因为“没有位置项”就被优化删除。
4. **统一入口与范式保护**：`typealias`、`struct`、`enum`、`trait` 实参以及泛型函数／方法实例全部共用同一套位置路由规则；展开目标为范式头时，依然保留原范式头，不展开其函数体。
5. **`Tuple` 展开与 `meta.List<Type>` 的区分**：此处参与位置展开的 `Tuple<Type, ...>` 值元组，与 `Tuple` 范式头收集使用的 `meta.List<Type>` 是**两种不同类型的值**；编译器当前接通的是内置元组展开路径，用户自定义类型的通用展开协议须另行接入。

#### 2. `meta.List<Type>` 字面量与具名完整供应

在期望 `meta.List<Type>` 的上下文中，`[T, U]` 构造包含两个类型元素的类型列表，`[]` 构造空类型列表。列表中的每个元素都必须是 `Type` 值，按源码顺序各求值一次；若前一个元素的求值发生提前退出，后续元素不会求值。类型列表是普通编译期值，可以在 `comptime` 代码中作为参数、返回值与常量传递，也可以通过下标索引读取元素；构造列表本身**绝不展开**其中任何元素的范式头。

~~~flurry
comptime fn element_types(T: Type) -> meta.List<Type> {
    [T, bool]
}

comptime fn ProductOf(T: Type) -> Type {
    let elements: meta.List<Type> = element_types(T);
    Tuple<.Es = elements>
}
~~~

当调用方已经持有完整的 `meta.List<Type>` 值时，应当优先使用具名赋值 `Tuple<.Es = elements>` 直接供应整个收集参数，而不是先用 `...elements` 展开再重新收集。此举完整保留 `Tuple` 的范式头身份。需要特别强调：`[T, bool]`（类型为 `meta.List<Type>`）与 `(T, bool)`（类型为 `Tuple<Type, Type>`）是两种截然不同的类型，**绝不可互换**。

#### 3. 固定前缀、默认值与变参尾部的组合路由

带有固定前缀与变参收集尾部的范式头（例如 `pure comptime fn TaggedPack<T, value: T, ...Es: meta.List<Type>> -> Type`），支持将固定前缀的元组展开与尾部的具名完整列表供应组合使用：

~~~flurry
pure comptime fn TaggedPack<T, value: T, ...Es: meta.List<Type>> -> Type { T }

typealias Packet = TaggedPack<...(u8, 9), .Es = [bool, u32]>;
~~~

也可以把字面元组替换为编译期函数计算产生的前缀包，并把 `.Es` 写在前缀之前、中间或之后：

~~~flurry
comptime fn prefix() -> Tuple<Type, bool> { (bool, true) }
comptime fn tail() -> meta.List<Type> { [u32] }

comptime fn BuildPacket() -> Type {
    TaggedPack<.Es = tail(), ...prefix()>
}
~~~

当进一步加入可选默认值（如 `.copy: T = value`）时，位置展开、逐项收集、尾部列表展开与具名默认值可以按清晰、无歧义的协议协同工作：

~~~flurry
pure comptime fn CopiedPack<
    T,
    value: T,
    .copy: T = value,
    ...Es: meta.List<Type>,
> -> Type { T }

typealias EmptyTail = CopiedPack<...(bool, true)>;
typealias SuppliedTail = CopiedPack<...(bool, true), .Es = [u32]>;

comptime fn more_types() -> meta.List<Type> { [u8, u32] }

comptime fn CollectedPacket() -> Type {
    CopiedPack<bool, true, ...more_types(), .copy = false, bool>
}
~~~

为了避免任何实现偏差，下表归纳了所有固定前缀 + 可选默认 + 变参尾部组合的严格判定规则：

| 组合情形 | 合法行为 | 必须拒绝或禁止的行为 |
|---|---|---|
| 省略整个 `...Es` 尾部（如 `EmptyTail`） | 表示收集到零个元素，形成空列表 `[]`；`EmptyTail` 实际保留 4 项输入：`bool`、`true`、默认 `copy = true`、`[]` | 不得报错称“缺失必需参数” |
| `.Es = tail()` 与前缀展开组合（如 `BuildPacket`） | 按源码顺序先调用 `tail()`，再调用并解构 `prefix()` 一次；最终输入按声明顺序存入保留头；前缀包绝不占用 `Es` 槽位 | 多余前缀项不得溢出进入已完整供应的 `Es`；重复供应 `.Es` 或缺失固定前缀项均被拒绝 |
| 逐项收集与具名默认交错（如 `CopiedPack<bool, true, u8, .copy = false, u32>`） | 各项按源码顺序求值（`bool`、`true`、`u8`、`false`、`u32`），最终组装尾部 `[u8, u32]`；任一项提前退出时跳过后续显式项及默认值 | **禁止**在同一调用中同时使用逐项收集与 `.Es = ...` 完整供应 |
| 尾部展开 `meta.List<Type>`（如 `CollectedPacket`） | 在固定前缀位置数已确定后，在尾部收集项之间展开 `...more_types()`，结果组装为 `[u8, u32, bool]`；空列表生产调用仍须执行一次 | **禁止**用 `Type` 值元组 `...(T, U)` 或空元组 `...()` 冒充尾部 `meta.List<Type>`；固定前缀包位置数未确定时不猜测前缀与尾部的分界 |
| 静态形成证据传递 | 即使经过临时绑定或固定前缀包解构，已知的不可变 `Type` 与值证据仍立即参与 `requires`、依赖参数（`value: T`）和后续默认值检查；例如前缀包已明确提供 `(u8, true)` 时 `value: T` 冲突在 elaboration 期立即报错 | 只有确实依赖尚未完成调用的输入才保留 invocation 检查，不得因经过包收集而绕过已知约束；静态观察不提前调用输入函数，也不删除原求值计划 |
| 无默认参数的范式头 | 复用完全相同的输入计划：包只求值一次、尾部列表收集、先对仅固定前缀的字面元组作语法展开、泛型类型别名与计算包保持未具体化 `Type` 身份 | 不得因为未声明可选参数就改变展开或身份规则 |

以下反例集中演示上述位置展开与尾部收集的明确拒绝点：

~~~flurry
-- 拒绝：不能混用逐项收集（u8）与具名完整供应（.Es = [u32]）。
typealias BadMix = CopiedPack<bool, true, u8, .Es = [u32]>;

-- 拒绝：尾部变参槽位期望 meta.List<Type>，不能用 Type 值元组 ...(u8, u32) 冒充列表展开。
typealias BadTupleAsTail = CopiedPack<bool, true, ...(u8, u32)>;

-- 拒绝：空元组 ...() 也不能替代空类型列表 ...[]。
typealias BadEmptyTupleAsTail = CopiedPack<bool, true, ...()>;

-- 拒绝：固定前缀包已静态给出 (u8, true)，value: T（此时 T = u8）在 elaboration 期即冲突。
typealias BadPrefixDomain = CopiedPack<...(u8, true)>;
~~~

#### 4. 混合 Type／值范式头的元组展开与结果上下文传递

对于同时包含 `Type` 参数与依赖值参数的混合范式头，字面元组展开与计算元组展开在“上下文提供”上有细微而关键的差别：

~~~flurry
pure comptime fn Tagged<T, value: T> -> Type { T }
typealias Seven = Tagged<...(u8, 7)>;

typealias Byte = u8;
comptime fn packet() -> Tuple<Type, Byte> { (Byte, 7) }
comptime fn BuildTag() -> Type { Tagged<...packet()> }
~~~

1. **字面元组展开（`Tagged<...(u8, 7)>`）**：编译器先按位置展开字面元组，再使用第 1 项取得的 `u8` 为第 2 项的整数字面量 `7` 提供期望类型上下文（因此 `7` 按 `u8` 检查，而不会被预先默认定型为任意精度 `Integer`）。展开后仍完整核验值域、依赖类型、参数数量与声明 `requires`；带副作用的元素只求值一次，提前退出会跳过后续元素与默认值。
2. **计算元组展开（`Tagged<...packet()>`）**：`packet()` 的返回值已经具有确定类型 `Tuple<Type, Byte>`，其各字段值按位置交付。取得第 1 个 `Type` 值后，仍必须核验第 2 个字段的类型（`Byte`）是否满足依赖参数 `value: T`；**已经定型的字段（例如 `Byte` 或 `bool`）绝不会为了迁就另一个不匹配的 `T` 而被悄悄重新解释**。输入计划保留包生产、解构与逐项交付次序，命名参数可在包前后求值，尾随空包不能删除，默认值只复用已取得绑定，循环中每次迭代都重新建立并清理这组绑定。
3. **与跨阶段 `Splice` 协议无关**：即使作用域中已绑定普通值的跨阶段 `Splice` 协议，类型注解及子句位置中的展开包依然纯在编译期求值，绝不请求运行时转换。

当展开包的位置数（arity）在编译期可以静态确定时，目标参数类型也会反向作为期望类型上下文传入包生产表达式，使 `if`、`block`、`match` 以及泛型包生产函数中的字面量或泛型返回类型获得准确上下文：

~~~flurry
pure comptime fn PairTag<first: Byte, second: Byte> -> Type { bool }

comptime fn Choose(flag: bool) -> Type {
    PairTag<...if flag { (7, 8) } else { (9, 10) }>
}
~~~

结果上下文传递遵守以下精确边界：
- **分支与泛型生产者**：上例中两条分支里的 `7, 8, 9, 10` 都获得 `Byte` 上下文；`block`、`match` 以及可由结果上下文推导的泛型包生产函数（例如 `Pair<...packet()>` 为泛型 `packet` 提供 `Tuple<Type, Type>` 期望返回类型）均遵循同一规则。
- **部分已决字段**：若某个字段的目标类型仍依赖前面尚未确定的 `Type` 参数，则仅该字段保持未决，其余已确定目标类型的字段依然正常接收期望上下文；这种局部上下文传递不构成对未决依赖的证明。
- **多未知包不猜测分界**：同一调用中若存在多个位置数都未知的展开包，编译器不会任意猜测它们各自占据多少目标槽位；调用者应通过显式生产函数签名或元素类型注解补足位置数信息。
- **已定型包不重新解释**：已经明确具有 `Tuple<Integer, Integer>` 类型的包不会被重新解释为 `Tuple<Byte, Byte>`。
- **统一覆盖范围**：`struct`、`enum`、`typealias`、`trait` 与函数／方法实例全部使用同一套规则；可选参数不占用位置展开槽，方法已有的接收者类型实参也不会挤占方法自身的位置展开槽；包始终只求值一次，且期望类型上下文不能替代对生产函数自身契约与约束的检查。

下例对比了“已知 arity 传递期望上下文”与“已定型包不可重新解释”的边界：

~~~flurry
comptime fn ints_packet() -> Tuple<Integer, Integer> { (7, 8) }

-- 拒绝：ints_packet() 已经明确返回 Tuple<Integer, Integer>，
-- 不会为了适配 PairTag<first: Byte, second: Byte> 而被悄悄重新解释为 Byte 包。
typealias BadReinterpret = PairTag<...ints_packet()>;
~~~

### Quote 输入

`quote` 参数的核心职责是**在编译期安全地谈论未来的运行时代码与对象绑定**。它保留运行时符号及其词法／上下文绑定描述，交付给编译期函数或验证谓词的是一份受类型约束的代码或绑定描述，绝不是“在编译期穿透符号去偷读运行时内存”的后门。

`quote` 输入可以在以下位置使用：
- `comptime fn` 的普通形参位置；
- `where` 子句中（`quote_decl_clause`），例如标准库分配型容器携带运行时依赖分配器身份的范式：
  `where T, .A: Type = std.mem.DefaultAllocator, requires A :- std.mem.Allocator, quote .allocator: lift *A = std.mem.DefaultAllocator.default`；
  其中 `allocator` 保留运行时分配器绑定的符号身份（使 `std.mem.Id<allocator>` 在编译期静态区分不同分配器实例并在默认分配器下消去 `AllocErr`），同时把真正的指针交付留给运行时环境交付计划；
- 与可选参数 `.name = default` 组合；
- 在 `quote fn` 中以 `implicit quote` 形式接收调用点上下文绑定。

所有 quoted code 在类型系统中都属于 **comptime 值**，并遵守严格的类型与阶段守恒原则：
1. **经由 `Any` / `any` 传递不擦除代码约束**：把一份 quoted code 暂存或传递经过 `Any` / `any` 后，编译器与运行时元数据不会丢弃它的代码类别、所需上下文、词法绑定关系与阶段限制。
2. **使用前必须恢复合法接口依据**：想要把恢复出来的代码接入（splice）目标程序前，必须具备足够的类型与上下文证据证明其合法接口；信息不足时必须拒绝，绝不因为经由 `Any` 擦除就放行任意拼接。
3. **与普通数据的 `Splice` 分别核验**：把编译期普通数据（如数字、字符串）提升到运行时的 [Splice](../comptime/quoting-and-splicing.md) 协议，与 quoted code 的代码接入检查是两条彼此独立的核验路径，互不替代。

### 默认值与纯性

可选参数的默认表达式在 runtime 阶段与 comptime 阶段面临不同的工程约束，因此两者的核验政策明确区分：

| 阶段 | 默认表达式的执行时机 | 纯性与终止性核验政策 | 失败与缺失处理 |
|---|---|---|---|
| **runtime 可选参数默认值** | 调用点显式实参求值完成后，按声明顺序在 runtime 补齐 | 采用 **P3 纯度等级**外加**合法入口下有限完成**约束（见 [运行时纯度](../resource-management/runtime-purity.md)） | 满足运行时纯度与错误／清理规则，按正常控制流传播 |
| **comptime 可选参数／子句默认值** | 在规范化（normalization）或调用点编译期实例化时直接执行；若需延后到调用点依赖就绪后执行，显式使用 `defer` | 遵循编译期求值与纯性政策（见 [编译时纯性](../comptime/purity-and-normal-form.md)），**不**自动套用 runtime 的 P3 限制 | 若无法在编译期取得必需结果（契约失败、发散或预算耗尽），直接报告编译错误；**绝不**生成一个“留到运行时再补算”的回退实例 |

`comptime pure` 与 `runtime pure` 解决的问题域不同（前者关注编译期求值确定性、范式稳定与无宿主外部副作用，后者关注运行时内存观察／写入分级与可重入性），二者的完整核验政策分别由 [编译时纯性](../comptime/purity-and-normal-form.md) 与 [运行时纯度](../resource-management/runtime-purity.md) 独立规定。

下例说明 `comptime` 默认值在规范化期直接求值与遇到失败时的明确边界：

~~~flurry
comptime fn must_nonzero(n: u32) -> u32
where requires n > 0
{
    n
}

fn scaled(x: u32, comptime .factor: u32 = must_nonzero(0)) -> u32 {
    x * factor
}

-- 拒绝：省略 .factor 时，默认值 must_nonzero(0) 在编译期触发契约失败，
-- 直接在编译期报错，绝不生成一个留到运行时才计算 factor 的回退实例。
fn bad_default_fallback(x: u32) -> u32 {
    scaled(x)
}

-- 合法：显式覆盖 .factor = 4 跳过默认表达式求值，不触发 must_nonzero(0)。
fn ok_explicit_override(x: u32) -> u32 {
    scaled(x, .factor = 4)
}
~~~

## 常见示例

下面按从简单到复杂的顺序展示参数阶段、子句、延迟签名、范式头、trait bound 与 `quote` 绑定的典型用法及明确拒绝边界。所有标为“拒绝”的代码块均独立阅读，不与同节的合法示例构成同一程序。

### 类型参数确定实例，值参数稍后进入

~~~flurry
fn identity(value: T) -> T
where T
{
    value
}

test {
    let number = identity(7u32);
    let flag = identity(true);
    println("{} {}", number, flag);
}
~~~

运行测试输出：

~~~text
7 true
~~~

调用过程分为两个清晰阶段：
1. **编译期实例选择**：`identity(7u32)` 从实参类型推导出 `T = u32`，选定 `identity<u32>` 实例；`identity(true)` 推导出 `T = bool`，选定 `identity<bool>` 实例。运行时不存在承载 `Type` 的隐藏参数。
2. **运行期按值交付与资源语义**：`u32` 和 `bool` 均满足 `Copy`，交付时复制；当 `T` 是默认仿射（`Once`）的非 `Copy` 类型时，调用 `identity(owned)` 会把 `owned` 的所有权移入函数体，再由返回值移回调用点，**绝不会因为泛型函数体只有一行就暗中授予复制许可**。

~~~flurry
struct Handle { id: u32 }

-- 拒绝：Handle 未实现 Copy，按值传给 identity 后所有权已移走，不能再次使用原绑定。
fn bad_use_after_move(h: Handle) -> Tuple<Handle, Handle> {
    let moved = identity(h);
    (moved, h)
}
~~~

### 参数类型依赖子句，结果依赖同一绑定

~~~flurry
fn first(values: Array<T, n>) -> T
where T :- Copy,
    n: usize,
    requires n > 0usize
{
    values[0usize]
}

test {
    println("{}", first([7u32, 8u32, 9u32]));
    println("{}", first([true, false]));
}
~~~

运行测试依次输出 `7` 与 `true`。这个接口展示了类型子句、值子句、trait bound 与程序前置条件如何协同工作：

| 约束 | 推断或核验来源 | 解决的问题 |
|---|---|---|
| `T` 与 `n: usize` | 从实参类型 `Array<u32, 3usize>` / `Array<bool, 2usize>` 的类型身份中同时推导 | 确定元素类型与静态数组长度 |
| `requires n > 0usize` | 编译期由 `n = 3usize` / `2usize` 直接证明 | 证明下标 `0usize` 必然不越界 |
| `T :- Copy` | 编译期核验元素类型实现了 `Copy` | 允许从按值传入的数组元素中复制并交付 `T`，同时保持数组其余元素的正常清理 |

**这两项约束分别解决“下标范围安全”与“元素资源所有权”两类正交问题，绝不能相互替代。** 传入空数组时 `n = 0usize` 无法满足 `requires n > 0usize`，在调用点即被拒绝；若将 `T :- Copy` 删除，则定义端即因无法从数组中安全移出单个元素而报错。

~~~flurry
-- 拒绝：空数组长度 n = 0usize，违反 requires n > 0usize 前置条件。
fn bad_empty_array() -> u32 {
    first([])
}
~~~

### 普通函数带 comptime 选择

~~~flurry
fn choose(comptime left_side: bool, left: u32, right: u32) -> u32 {
    inline if left_side {
        left
    } else {
        right
    }
}

fn produce(value: u32) -> u32 {
    println("{}", value);
    value
}

test {
    println("chosen {}", choose(true, produce(1), produce(2)));
}
~~~

运行测试依次输出：

~~~text
1
2
chosen 1
~~~

这里体现了普通函数中 `comptime` 参数与普通 runtime 参数的分界：
- `comptime left_side: bool` 在编译期固定为 `true`，从而使主体中的 `inline if left_side` 在实例化时裁剪掉 `else` 分支。
- **`inline if` 裁剪函数体分支，绝不改变调用点对普通 runtime 实参的求值语义。** `produce(1)` 和 `produce(2)` 都是普通 runtime 实参，在进入 `choose` 主体之前仍按源码从左到右各求值一次，因此 `1` 和 `2` 都会被打印，随后主体返回 `left`（即 `1`）。如果希望“只求值被选中的分支”，应改用 `quote` / `quote fn` 或显式传递无参闭包，而不是指望普通函数上的 `comptime` 开关延迟普通实参的求值。

### 编译时可选输入也能显式覆盖

~~~flurry
fn configured_choice(first: u32, second: u32, comptime .use_first: bool = true) -> u32 {
    inline if use_first {
        first
    } else {
        second
    }
}

test {
    println("{}", configured_choice(4, 9));
    println("{}", configured_choice(4, 9, .use_first = false));
}
~~~

运行测试依次输出 `4` 与 `9`。第一次调用省略 `.use_first`，在编译期取得默认值 `true` 并选择对应实例；第二次调用通过 `.use_first = false` 显式覆盖，选择另一个实例。两个实例在运行时都只接收 `(first: u32, second: u32)`，不再传递 `use_first`。

下面的调用则缺少编译期输入而被拒绝：

~~~flurry
-- 拒绝：use_first 是此函数的普通 runtime 参数。
fn invalid_choice(use_first: bool) -> u32 {
    configured_choice(4, 9, .use_first = use_first)
}
~~~

当外层确实只有运行时布尔值时，开发者需要在三种清晰的设计之间显式抉择：
1. 把外层函数自身也参数化（例如改为 `fn valid_choice(comptime use_first: bool) -> u32`）；
2. 将 `configured_choice` 改为普通的 runtime 条件分支；
3. 在实际已经具备编译期常量的调用点（例如通过 `if use_first { configured_choice(4, 9, .use_first = true) } else { configured_choice(4, 9, .use_first = false) }` 显式按编译期分支分派）进行调用。

仅仅给参数加上 `comptime` 或 `.name = ...` 命名语法，绝不会把未来的运行时值变成编译期已知值。

### 编译时收集，运行时执行主体

~~~flurry
fn report_pair(
    first: u32,
    second: u32,
    comptime ...labels: Tuple<str, str>,
) {
    let (left_label, right_label) = labels;
    println("{}: {}, {}: {}", left_label, first, right_label, second);
}

test {
    report_pair(3, 8, "accepted", "total");
    report_pair(4, 9, .labels = ("accepted", "total"));
}
~~~

运行测试依次输出：

~~~text
accepted: 3, total: 8
accepted: 4, total: 9
~~~

这个示例展示了“变参收集协议”与“`comptime` 阶段”的正交组合：
- 第一次调用 `report_pair(3, 8, "accepted", "total")` 在编译期把两个字符串字面量按位置收集为同一个 `labels: Tuple<str, str>`；`first`、`second` 以及 `println` 的格式化输出仍属于运行时行为。
- 第二次调用通过具名直接供应 `.labels = ("accepted", "total")` 跳过逐项收集，直接提供完整元组；它同样必须满足 `comptime` 阶段要求，传入运行时构造的 `str` 元组仍会被拒绝。

### 带开放签名的 comptime 调用

`comptime fn` 不仅能做简单常量计算，还可以让自身的后续参数域与返回域依赖调用点前序参数已经完成的编译时计算——即“开放签名（open signature）”或延迟依赖签名（`defer`）。

#### 1. 基本延迟签名与实例阶段保留

~~~flurry
typealias Byte = u8;

comptime fn Selected(flag: bool) -> Type {
    if flag { bool } else { Byte }
}

comptime fn identity(flag: bool, value: defer Selected(flag))
    -> defer Selected(flag) {
    value
}

const FLAG = identity(true, true);
const NUMBER = identity(false, 7);
typealias FlagType = FLAG'type;
typealias NumberType = NUMBER'type;

fn flag() -> FlagType { true }
fn number() -> NumberType { 7 }
~~~

在这段程序中：
1. `identity(true, true)` 形成接收与返回 `bool` 的实例，`identity(false, 7)` 形成接收与返回 `Byte` 的实例；实例缓存按完整语义输入与形成后的签名区分二者，**绝不合并签名**。
2. 生成的实例严格保留 `comptime` 阶段，由编译期必需调用（required invocation）执行；生成实例之间相互调用时，内层目标也作为求值依赖被一并收集。
3. **声明阶段即检查阶段违规**：如果 `comptime fn` 的函数体中出现了非法的 runtime 函数调用，声明检查会当场拒绝，绝不能因为结果域带着 `defer` 尚未形成就推迟或跳过阶段检查。
4. **跨阶段交付与范式边界**：把 `FLAG` 或直接的 `identity(...)` 调用结果当作 runtime 值使用时，仍必须经由已绑定的 `Splice` 协议完成跨阶段交付；仅仅“已经在编译期算出一个具体类型或值”不构成跨阶段转换的豁免。另一方面，若结果本身是 `Type` 值，则可以直接继续用于类型形成。整个过程绝不展开任何 normal-form 头，也不改变 `Identity<T>` 的类型身份规则。

下面的反例演示了声明阶段即拒绝非法 runtime 调用的边界：

~~~flurry
fn runtime_probe() -> bool { true }

-- 拒绝：即使返回类型带有 defer 尚未在定义期具体化，
-- comptime fn 主体中调用普通 runtime 函数仍在声明检查时立即拒绝。
comptime fn bad_stage_in_open_sig(flag: bool) -> defer Selected(flag) {
    runtime_probe()
}
~~~

#### 2. 普通形参捕获、默认依赖链与当前接通边界

在开放签名的 `comptime fn` 调用点，编译器按如下严格流水线完成域形成与实参准备：

| 步骤 | 规则与不变量 |
|---|---|
| 1. 普通形参阶段保持 | `comptime fn` 中未额外重复标注 `comptime` 的普通形参，天然保留其原有普通形参分类（不改造成类型子句）；开放签名计算直接捕获其编译期值 |
| 2. 源码次序准备显式实参 | 按源码从左到右先完成排在依赖输入之前的全部显式实参，再准备后续显式输入；计算型展开包与 `Splice` 交付走同一准备流水线 |
| 3. 声明次序补齐默认值与依赖传播 | 省略的默认值在显式输入之后按声明顺序取得。当某个必需默认值继续引用更早的可选参数时，依赖沿默认表达式逐层收集；显式覆盖某一项会截断该项原本的默认依赖链 |
| 4. 不得跳过无签名依赖的前序默认值 | 当开放签名需要靠后的某个默认值时，排在它前面且被省略的默认值**即使不参与类型形成也必须先按声明顺序执行**，绝不能被“依赖筛选”删除或推迟——其中的契约失败或发散仍然影响本次调用 |
| 5. 编译期默认求值政策 | `comptime fn` 内部的显式 `comptime` 默认参数可以读取排在它前面的普通形参；普通 `comptime` 形参的默认计算遵循编译期求值政策，不套用 runtime 的 P3 限制 |
| 6. 交错收集与保留类型身份 | 输入域已经形成时，交错出现的位置收集项与具名输入按各自源码位置逐项准备，再组装为保留原类型身份的收集值；空收集仍交付空 tuple |
| 7. 已知实现边界 | 收集元素的域依赖**尚未取得**的后续输入、以及其他尚未取得具体值的依赖输入，仍有未接通的恢复情形；含 pending 域的 `pure` 定义仍需要尚未表示的定义侧行为证据。这些属于当前实现限制，**不要求**用户通过额外添加 `comptime` 标记来替代语言规定的阶段语义 |

下面的示例演示交错的位置收集与显式具名可选参数如何与延迟返回域协同工作（沿用前文的 `Selected`）：

~~~flurry
comptime fn both(.flag: bool = true, ...values: Tuple<bool, bool>)
    -> defer Selected(flag) {
    let (first, second) = values;
    first and second
}

const BOTH = both(true, .flag = true, false);
~~~

在 `both(true, .flag = true, false)` 中，求值顺序严格为：第 1 个收集元素 `true` -> 具名实参 `.flag = true` -> 第 2 个收集元素 `false`，最后把两个元素组装为完整 `Tuple<bool, bool>` 交付给 `values`。即便把字面量换成有副作用或可能失败的编译期函数调用，依然严格遵守这一源码次序：前面的契约失败绝不会被后面的计算抢先触发。如果把调用改为 `both(true, .flag = false, false)`，则 `defer Selected(false)` 要求返回 `Byte`，而函数体返回 `bool`，该实例在检查阶段即被拒绝。

下例进一步演示前序无签名依赖的省略默认值在声明次序中绝不可被跳过，以及多级延迟依赖 `relay` 的失败边界：

~~~flurry
comptime fn fail_early() -> bool
where requires false
{
    true
}

comptime fn ordered_defaults(
    .unused: bool = fail_early(),
    .flag: bool = true,
) -> defer Selected(flag) {
    true
}

-- 拒绝：尽管返回域只依赖 flag 而不依赖 unused，
-- 但声明在前的省略默认值 .unused 仍须先于 .flag 执行，其契约失败必须触发。
const BAD_ORDER = ordered_defaults();

-- 合法：显式提供 .unused = false 跳过其默认表达式求值，截断失败路径。
const OK_ORDER = ordered_defaults(.unused = false);
~~~

#### 3. 普通 `Type` 形参的多级延迟依赖

在 `comptime fn` 中，普通 `Type` 形参可以直接驱动后续参数与结果的延迟域，无需为了这一用途多写一次 `comptime`：

~~~flurry
comptime fn identity_type(T: Type, value: defer T) -> defer T {
    value
}

const DIRECT = identity_type(bool, true);
const PACKED = identity_type(...do { (bool, true) });

comptime fn relay(T: Type, U: defer T, value: defer U) -> defer U {
    value
}

const RELAYED = relay(Type, bool, true);
~~~

在 `relay(Type, bool, true)` 中，编译器逐级完成三级域形成：
1. 读取 `T = Type`，将 `U: defer T` 形成为 `U: Type`；
2. 读取 `U = bool`，验证 `U` 确实交付了 `Type` 值，从而将 `value: defer U` 与返回类型 `defer U` 形成为 `bool`；
3. 按 `bool` 检查并交付 `value = true`。

相对地，调用 `relay(bool, true, true)` 时，第 1 级把 `U` 的域形成为 `bool`，第 2 级收到 `U = true`（它不是 `Type` 值），因此 `defer U` 无法形成合法类型域，调用被拒绝。整个过程保持 `T` 和 `U` 作为普通形参的 ABI 分类，类型形成显式等待对应输入值，**既不把普通形参改造成类型子句，也不展开任何 normal-form 头**。

~~~flurry
-- 拒绝：T = bool 使 U 的域成为 bool，进而 U = true 是布尔值而非 Type，
-- 无法作为 value: defer U 的类型域。
const BAD_RELAY = relay(bool, true, true);
~~~

#### 4. 延迟函数类型结构、泛型推断与复合值交付

普通 `Type` 输入还可以嵌在函数类型与指针类型结构内部延迟形成：

~~~flurry
comptime fn keep_callback(T: Type, callback: defer fn(T) -> T)
    -> defer fn(T) -> T {
    callback
}

fn identity_bool(value: bool) -> bool { value }
const CALLBACK = keep_callback(bool, identity_bool);
typealias Callback = CALLBACK'type;

fn apply(callback: Callback) -> bool { callback(true) }
~~~

在声明检查阶段，编译器先确认 `fn(T) -> T` 结构里的各个组成部分都应当产生 `Type`；到调用点取得 `T = bool` 后，再把函数输入域与结果域具体化为 `fn(bool) -> bool`。嵌套函数类型与指针组成部分同样保留这条依赖，即便前置 `Type` 输入自身的域尚待形成（例如 `U: defer T`），外层函数类型也可继续等待。恢复类型结构的过程**绝不执行**作为值传递的 runtime `callback`，而传入错误签名的回调（如 `fn(u8) -> u8`）仍被严格拒绝。需要说明：这一机制涵盖当前接通的函数／指针结构恢复，并不意味着任意泛型应用与全部类型构造均已无条件接通。

已经形成的延迟域同样可以为同一调用中的泛型子句推断提供约束来源：

~~~flurry
comptime fn keep_inferred(U: Type, callback: defer fn(U) -> T)
    -> defer fn(U) -> T where T {
    callback
}

const INFERRED = keep_inferred(bool, identity_bool);
~~~

这里先取得 `U = bool`，形成 `callback` 期望输入域 `bool`，再把实参 `identity_bool`（类型为 `fn(bool) -> bool`）与模板 `fn(bool) -> T` 对齐，推导出 `T = bool`；若换成接收 `bool`、返回 `Byte` 的函数，则 `T` 推断为 `Byte`，两个实例的签名各自独立保留。

在涉及函数值、聚合实参、计算型展开包以及 trait 方法值的复杂交付场景下，编译器遵循如下细粒度规则（表内各项共同界定当前实现契约与未接通边界）：

| 场景 | 准备与交付规则 | 边界与拒绝条件 |
|---|---|---|
| 泛型推断与源码次序 | 为推断准备显式输入时仍严格按源码次序；先从独立且已形成的域完成推断，再准备默认值 | 尚含未求解子句参数的输入域**不得**作为具体 expected type 强加给实参 |
| 函数声明引用与 comptime 产出的函数值 | 作为普通实参交付的函数声明引用本身已是值，可原样保留；普通函数类型的前缀实参也可由 `comptime` 调用产生，求值后通过常量值重建机制交付（包含泛型函数实例） | 生产过程中的契约失败仍先于后续默认计算触发 |
| 位置收集混合标量与函数值 | 位置收集允许混合标量与函数值，并保留与具名参数交错的源码顺序；仅用于交付的收集允许没有完整符号表示，后续默认依赖复用已取得交付值，不重新调用生产函数 | 仅“缺少符号表示”允许继续普通交付；预算耗尽、类型错误与作用域错误仍直接拒绝 |
| 普通聚合实参（`Tuple` / `struct` / `enum`） | 例如 `Tuple<bool, fn(bool) -> bool>` 或含 `callback` 字段的 `struct`，可先完成生产并保留函数身份，再准备后续 `Type` 默认值；交付检查递归覆盖 `Tuple`、结构记录、`struct` 与 `enum`，逐项核对字段类型、数量、记录标签、nominal 声明、泛型参数身份与 enum 变体载荷 | 若聚合本身被**类型计算**直接读取，仍必须取得合法符号；绑定 `Tuple` 的布局仍来自可信协议元数据，nominal 字段布局由常量重建阶段核验，交付阶段不展开类型头 |
| 计算型展开包混含 `Type` 与函数值 | 先求值并重建整个包，**只有签名真正读取的字段才转换为符号**；函数字段保持原函数身份交给 runtime 或 comptime 调用 | IIR 的准备应用只允许完整函数身份作为普通字段交付，绝不把尚未执行的调用表达式当成已完成值 |
| trait 方法值交付 | 保留 elaboration 已选定的接口、成员、subject、接口实参与方法实参（涵盖默认方法、泛型方法及经由子接口取得的父接口方法）；准备交付时不重新按名字查找同名成员 | 实例中涉及的类型必须已完成；若该函数值本身要参与**类型计算**，所需 normal-form 符号表示仍未接通；一般前向依赖恢复也未因此完成 |

下面的示例展示在 `comptime fn` 中先生产包含函数值字段的普通 `struct` 聚合实参，再补齐后续 `Type` 默认值，并对比错误回调签名的拒绝点：

~~~flurry
struct CallbackBox {
    enabled: bool,
    action: fn(bool) -> bool,
}

comptime fn make_box() -> CallbackBox {
    CallbackBox { enabled: true, action: identity_bool }
}

comptime fn keep_box(
    box: CallbackBox,
    .Out: Type = bool,
) -> defer fn(Out) -> Out {
    box.action
}

const BOXED_CB = keep_box(make_box());

fn identity_u8(value: u8) -> u8 { value }

-- 拒绝：keep_callback 取得 T = bool 后形成 fn(bool) -> bool，
-- 传入 fn(u8) -> u8 立即被拒绝，且绝不执行 runtime 回调本体。
const BAD_CALLBACK = keep_callback(bool, identity_u8);
~~~

#### 5. 延迟 `Tuple` 类型结构与接口默认方法展开包

`Tuple` 类型结构同样可以等待普通 `Type` 输入完成具体化：

~~~flurry
comptime fn pair(T: Type, ...values: defer Tuple<T, T>) -> defer Tuple<T, T> {
    values
}

const PAIR = pair(bool, true, false);
typealias Pair = PAIR'type;
~~~

声明检查阶段要求 `Tuple` 的各个元素位置均产生 `Type`；调用点取得 `T = bool` 后，具体化为 `Tuple<bool, bool>`。嵌套结构（如 `Tuple<U, Tuple<U, U>>`）同样可以等待前置 `U: defer T` 的域与值。在绑定了 `Tuple` 协议的环境中，最终形成的类型仍严格保留 `Tuple` 的 normal-form 头，内部结构视图仅用于布局与元素检查；元素类型、元素数量以及非 `Type` 输入均分别核验。

下面的示例则演示了通过计算型展开包同时向 runtime 函数交付 `comptime Type` 与接口默认方法值：

~~~flurry
trait Mapper {
    fn action(value: bool) -> bool { not value }
}

struct Holder {}
impl Mapper for Holder {}

comptime fn packet() -> Tuple<Type, fn(bool) -> bool> {
    (bool, Holder.as(Mapper).action)
}

fn invoke(comptime T: Type, callback: fn(bool) -> bool) -> bool {
    callback(true)
}

fn run() -> bool { invoke(...packet()) }
~~~

调用 `run()` 返回 `false`：`packet()` 在编译期求值，向 `invoke` 交付 `T = bool` 与已选定的 `Holder.as(Mapper).action` 方法身份；包求值阶段**绝不调用** `action`，`action(true)` 只在 runtime 进入 `invoke` 主体执行 `callback(true)` 时才真正发生。

#### 6. 计算型展开包中 `comptime` 闭包的共享捕获图

当 `comptime` 闭包经由计算型展开包交付给另一个 `comptime` 调用时，编译器会保留包内各个字段之间的**共享捕获图（shared capture graph）**：

- **同一闭包的多个引用共享状态**：如果展开包的两个字段引用了同一个 `%{flag: bool} comptime fn() -> bool` 闭包，第一次调用修改了 `flag`，第二次调用必然看到修改后的同一份状态。
- **嵌套闭包共享内层闭包**：如果两个外层闭包共同捕获了同一个内层闭包，通过展开包交付后依然完整维持这一共享关系。
- **跨聚合与多级默认值保持原绑定**：即便包字段被进一步包裹在 `struct` 或 `Tuple` 内部，准备其默认参数时仍保留包的原字段绑定，不会把每个字段各自拆开重建成互不关联的独立捕获环境；多级 `Type` 默认值准备也复用同一个包，不重新创建捕获环境。
- **严格的阶段边界**：这是纯粹的 `comptime` 值图交付机制，绝不会把在 `comptime` 中构造的普通 lambda 自动改写成 runtime 闭包；执行阶段不匹配时一律拒绝。若要将闭包图送入 runtime 的 staged preparation 路径，须由专门路径另行支持，不能据此放开跨阶段捕获。

下面的示例演示同一可变 `comptime` 闭包被放入计算型展开包的两个字段后，在目标 `comptime fn` 内依然观测到共享状态变更：

~~~flurry
typealias Toggle = %{flag: bool} comptime fn() -> bool;

comptime fn make_toggle() -> Toggle {
    var flag = false;
    || {
        flag = not flag;
        flag
    }
}

comptime fn shared_packet() -> Tuple<Toggle, Toggle> {
    let toggle = make_toggle();
    (toggle, toggle)
}

comptime fn step_both(first: Toggle, second: Toggle) -> bool {
    -- first() 将共享 flag 从 false 翻转为 true；
    -- second() 看到同一份状态，将其从 true 翻回 false。
    first() and not second()
}

const SHARED_OK = step_both(...shared_packet());
~~~

如果将 `step_both` 改为普通 runtime 函数并试图直接接收该 `comptime` 闭包包，阶段检查会立即拒绝——展开包传递活动图绝不将 `comptime` 闭包偷偷改写成 runtime 闭包。

### 返回类型值的函数

~~~flurry
pure comptime fn Identity(T: Type) -> Type {
    T
}

typealias Number = Identity(u32);

test {
    let number: Number = 9;
    println("{}", number);
}
~~~

运行测试输出 `9`。按照 Flurry 命名规范，返回 `Type` 值的编译期函数使用大驼峰（`PascalCase`）命名。因为 `Identity` 是使用圆括号形参定义的普通 `comptime fn`，`Identity(u32)` 会真正执行函数体并求值得到 `u32`；因此 `typealias Number = Identity(u32)` 与 `u32` 完全等价，`let number: Number = 9` 合法且可正常使用 `u32` 的全部能力。

### 范式保留另一种关系

与上节完全独立，下面给出的是使用尖括号 `<...>` 定义的**范式头（normal-form head）**：

~~~flurry
pure comptime fn Identity<T> -> Type {
    T
}

typealias Number = Identity<u32>;

fn keep_number(value: Number) -> Number {
    value
}
~~~

在规范化 IR（normalized IR）中，`Identity<u32>` 保留的是“范式头 `Identity` + 实参 `u32`”这一结构化身份，**绝不会展开 `Identity` 的函数体去建立 `Identity<T> == T` 的类型等价关系**。因此：
- `Number` 指向 `Identity<u32>` 而不是 `u32`；
- `keep_number` 只负责把外部已经合法构造出来的 `Number` 原样交付回去；
- 无法从上面的定义推导出 `let n: Number = 9;` 合法，也无法推导出 `Number` 自动拥有 `u32` 的加减乘除算术操作。

上节的圆括号执行示例与本节的尖括号范式示例表达的是两种截然不同的语义关系，绝不能通过仅互换 `(...)` 与 `<...>` 保持原意。下表总结了四种常见类型构造形态在规范化与等价性上的根本区别：

| 定义写法 | 应用形态 | 是否在规范化期展开主体 | 与底层 `u32` 的类型等价性 |
|---|---|---|---|
| `pure comptime fn Identity(T: Type) -> Type { T }` | `Identity(u32)` | **是**（普通编译期调用，执行函数体） | 与 `u32` 完全等价 |
| `pure comptime fn Identity<T> -> Type { T }` | `Identity<u32>` | **否**（保留范式头与实参） | 与 `u32` **不等价**，保留头身份 |
| `typealias Alias = u32;` | `Alias` | 按别名透明展开到目标类型 | 与 `u32` 完全等价；若指向 `Identity<u32>` 则与 `Identity<u32>` 等价 |
| `newtype Meter = u32;` | `Meter` | **否**（独立 nominal 类型） | 与 `u32` **不等价**，需经显式包装／解包协议 |

~~~flurry
-- 拒绝：Number 是范式应用 Identity<u32> 的别名，不能直接用 u32 字面量初始化。
fn bad_init_normal_form() -> Number {
    9
}
~~~

#### 1. 在 `defer` 签名中构造保留头的全 `Type` 应用

普通 `comptime` 形参传入的 `Type` 值可以在 `defer` 签名中直接参与保留范式头的应用：

~~~flurry
pure comptime fn Identity<T> -> Type { T }

fn identity(value: Identity<bool>) -> Identity<bool> { value }

comptime fn keep(
    T: Type,
    callback: defer fn(Identity<T>) -> Identity<T>,
) -> defer fn(Identity<T>) -> Identity<T> {
    callback
}

const CALLBACK = keep(bool, identity);
~~~

在定义检查阶段，编译器验证 `Identity<T>` 中每个位置的输入都具有 `Type` 域；调用点取得 `T = bool` 后，再把 `callback` 与返回类型具体化为 `fn(Identity<bool>) -> Identity<bool>` 并核验类型头的应用约束。因为 `Identity<bool>` 与 `bool` 并不相等，传入普通 `fn(bool) -> bool` 依然被明确拒绝。

当前实现已经完整接通全部参数域为 `Type` 的 normal-form 应用，覆盖以下形态：

| 形态 | 示例写法 | 定义侧与调用侧检查规则 |
|---|---|---|
| 位置、具名可选与依赖默认链 | 设 `Pair<A, .U: Type = A, .V: Type = U>`，可写 `Pair<T>`、`Pair<T, .U = T>`、`Pair<.U = T, T>` | 定义侧按统一槽位规则拒绝重复名称、未知名称、缺失必需项与多余位置项；调用点取得 `T` 后再执行省略项的默认计算 |
| 固定 `Type` 前缀 + 变参收集 | 设 `Pack<A, ...Es: meta.List<Type>>`，可写 `Pack<T>`、`Pack<T, bool, T>`、`Pack<...(T,), bool, T>` | 空尾部形成空类型列表 `[]`；tuple 展开不得越过固定前缀槽位，也不得替代尾部 `meta.List<Type>` |
| 普通 `comptime` 列表完整供应与展开 | `Pack<T, .Es = types>`、`Pack<.Es = types, T>`、`Pack<T, ...types>`、`Pack<T, bool, ...types>` | 列表字面量 `[T]` 与 `[]` 按已绑定的 `meta.List<Type>` 域逐项检查；完整供应（`.Es = ...`）与逐项收集不能混用；单个 `Type` 值或 tuple 不能冒充列表 |
| 签名内调用已解析列表生产者 | `comptime fn types(T: Type) -> meta.List<Type> { [T, bool] }`，配合 `Pack<T, ...types(T)>` 或 `Pack<.Es = types(T), T>` | 定义侧只检查参数域、结果域与执行阶段，**不提前调用生产者**；调用点取得依赖后再执行，生产者的契约失败正常传播 |

需要明确当前边界：上述能力覆盖已解析生产者与接通的延迟签名形态，不能据此宣称包含任意控制流与动态 callee 的签名组合已全部支持。

下面给出全 `Type` 范式应用在 `defer` 签名中使用默认链、列表字面量与列表生产者的完整合法示例及反例：

~~~flurry
pure comptime fn Pair<A, .U: Type = A, .V: Type = U> -> Type { A }
pure comptime fn Pack<A, ...Es: meta.List<Type>> -> Type { A }

comptime fn types(T: Type) -> meta.List<Type> { [T, bool] }

comptime fn keep_pack(
    T: Type,
    callback: defer fn(Pack<T, ...types(T)>) -> Pair<T, .U = T>,
) -> defer fn(Pack<T, ...types(T)>) -> Pair<T, .U = T> {
    callback
}

-- 拒绝：不能传入 fn(bool) -> bool 来冒充 fn(Identity<bool>) -> Identity<bool>，
-- 范式头 Identity<bool> 不展开为 bool。
fn plain_bool(v: bool) -> bool { v }
const BAD_HEAD_COLLAPSE = keep(bool, plain_bool);

-- 拒绝：在 Pack<T, ...> 的尾部不能混用逐项收集与 .Es = ... 完整供应。
comptime fn bad_pack_sig(
    T: Type,
    callback: defer fn(Pack<T, bool, .Es = [T]>) -> bool,
) -> bool {
    true
}
~~~

#### 2. 保留头的值索引、混合依赖域与索引块表达式

普通 `comptime` 值（例如 `bool`、`u8` 或任意精度整数）同样可以在 `defer` 签名中形成保留头的索引应用，例如 `Indexed<index: bool>` 或 `Indexed<index: u8>`：

~~~flurry
pure comptime fn Indexed<index: bool> -> Type { bool }
pure comptime fn Tagged<T, value: T, .copy: T = value> -> Type { T }

fn flip_indexed(value: Indexed<false>) -> Indexed<false> { value }

comptime fn keep_not(
    flag: bool,
    callback: defer fn(Indexed<not flag>) -> Indexed<not flag>,
) -> defer fn(Indexed<not flag>) -> Indexed<not flag> {
    callback
}

const FLIPPED = keep_not(true, flip_indexed);
~~~

围绕值索引与依赖头参数的完整检查规则如下：

1. **不同值索引形成不同类型**：在 `defer fn(Indexed<index>) -> Indexed<index>` 中，`Indexed<true>` 与 `Indexed<false>`、`Indexed<1u8>` 与 `Indexed<2u8>` 严格属于不同类型，绝不因为范式头函数体都返回 `bool` 就合并。
2. **阶段隔离与域检查**：索引实参严格按范式头声明的域检查，runtime 输入绝不能借 `defer` 签名跨阶段进入类型。混合 `Type` 与固定值域的头同样支持具名可选输入与默认值依赖（例如 `Indexed<T, flag: bool, .copy: bool = flag>`）。
3. **依赖参数域的分阶段替换**：对于 `<T, value: T, .copy: T = value>` 这类依赖前面头输入的签名，定义侧会用已经确定的 `Type` 输入替换后续域；对仍然依赖尚未取得普通 `comptime` 输入的域，仅保留类型描述器而**绝不伪造临时 `Type` 值**。调用点取得具体 `T` 后，仍须按具体域检查 `value` 与默认值：
   - 在 `Tagged<bool, value>` 中，若已知 `value` 的类型为 `u8`，在定义侧即刻拒绝；
   - 在 `Tagged<T, value>` 中，定义侧虽接受抽象依赖，但实例化时仍须检查具体类型匹配；
   - 未知抽象域只允许描述器已有证据支持的操作，绝不暗中授予函数调用或算术运算能力。
4. **索引位置的一元与二元运算**：只要在定义侧有类型证据支持，索引位置可以直接包含运算表达式，例如 `Indexed<not flag>`、`Indexed<flag and true>` 以及任意精度整数的 `Indexed<n + 1>`。调用点计算具体索引值时，布尔短路（`and` / `or`）仍跳过未选中的生产分支；机器定宽整数运算依然要求范围与防溢出证据，**绝不因处于 `defer` 签名中就绕过范围检查**。
5. **条件表达式**：索引与类型实参位置支持 `if ... { ... } else { ... }`，例如 `Indexed<if flag { false } else { true }>` 或 `Identity<if flag { bool } else { u8 }>`。定义侧必须检查两条分支的域；调用点取得 `flag` 后仅执行被选中的分支——未被选中分支里的生产函数不会提前执行，但其内部的静态类型错误绝不能因此被忽略。
6. **索引块中的局部变量、可变绑定与循环**：
   - `do { ... }` 块中允许使用局部 `let` / `var`、重新赋值与嵌套遮蔽，例如 `Indexed<do { var selected = flag; selected = not selected; selected }>`。全部绑定遵守常规作用域与可变性检查：给 `let` 重新赋值，或把整数赋给 `bool` 局部变量都会被拒绝。
   - 局部绑定可以转发待完成的 `Type` 与依赖值，例如 `do { let U = T; let item = value; Tagged<U, item> }`。即使内层的 `Tagged<U, item>` 不再直接写出函数形参 `T` 和 `value`，编译器仍须保留经由局部绑定传导过来的未就绪状态，待调用输入取得后再核验实际类型与值身份。
   - 在已有域证据覆盖的索引块中，也可以使用 `while`、`break` 与 `continue`：定义侧检查循环条件与循环体，调用点执行实际迭代并取得最终索引。即使实际迭代次数为零而不执行循环体，也不能借此隐藏循环体里的静态类型错误。编译期循环同样受编译时执行预算约束；这一支持不代表任意迭代协议或动态调用组合都已接通。

以下示例具体展示 `do` 块局部可变绑定、局部转发依赖值与 `while` 索引块的合法用法，以及相应的拒绝边界：

~~~flurry
-- 合法：do 块内使用 var、赋值、条件与循环计算索引，或通过局部绑定转发待完成依赖。
comptime fn keep_block_index(
    flag: bool,
    callback: defer fn(
        Indexed<do {
            var selected = flag;
            var steps: Integer = 0;
            while steps < 1 {
                selected = not selected;
                steps = steps + 1;
            }
            selected
        }>
    ) -> bool,
) -> bool {
    true
}

comptime fn keep_forwarded_dep(
    T: Type,
    value: defer T,
    callback: defer fn(
        do {
            let U = T;
            let item = value;
            Tagged<U, item>
        }
    ) -> bool,
) -> bool {
    true
}

-- 拒绝：在索引块中给不可变 let 重新赋值，在定义检查阶段即报错。
comptime fn bad_index_reassign(
    flag: bool,
    callback: defer fn(Indexed<do { let s = flag; s = not s; s }>) -> bool,
) -> bool {
    true
}

-- 拒绝：即使 while 条件为 false 导致零次迭代，循环体中的静态类型错误仍必须在定义期拒绝。
comptime fn bad_zero_iter_loop(
    flag: bool,
    callback: defer fn(
        Indexed<do {
            var s = flag;
            while false {
                s = 123;
            }
            s
        }>
    ) -> bool,
) -> bool {
    true
}

-- 拒绝：Tagged<bool, value> 已在定义期确定第一参数为 bool，已知为 u8 的 value 立即冲突。
comptime fn bad_known_value_domain(
    value: u8,
    callback: defer fn(Tagged<bool, value>) -> bool,
) -> bool {
    true
}
~~~

#### 3. 索引中的 `match` 表达式与 nominal / 别名延迟应用

`match` 表达式同样可以参与延迟签名中的索引形成，并且支持用户自定义枚举（如 `enum Choice { none, some(bool) }`）的模式匹配与载荷绑定（注意：Flurry 使用原生可选类型 `?T`，此处的 `Choice` 仅为普通用户枚举示例，而非标准库 `Option`）：

~~~flurry
enum Choice { none, some(bool) }

comptime fn keep_choice(
    choice: Choice,
    callback: defer fn(
        Indexed<choice match { .none => false, .some(value) => not value }>
    ) -> bool,
) -> bool {
    true
}
~~~

也可对布尔值直接匹配，例如 `Indexed<flag match { true => false, false => true }>`。此处的关键规则包括：
- **定义侧完整核验不省略**：签名挂起（`defer`）绝不允许跳过模式检查、绑定域推导、各分支类型一致性以及穷尽性检查；调用点仅根据实际值选取对应分支执行。
- **固定值前缀与 `Type` 变参组合**：复用既有输入计划，支持 `Pack<flag, T>`、`Pack<flag, ...types>` 与 `Pack<.Es = types, flag>`。
- **覆盖全部具名类型构造与别名**：相同的位置 `Type` 延迟应用同样适用于 `struct`、`enum`、`newtype` 与 `typealias`（例如 `defer fn(Holder<T>) -> Holder<T>`）。调用点形成具体的 `Holder` 实例并核验其全部 trait 约束与 `requires`；`typealias` 沿原有别名规则展开，而 nominal 实例身份与 `newtype` 的封装边界绝不会被这一步抹去。

下面给出 nominal 结构体延迟应用与非穷尽 `match` 索引在定义期被拒绝的对照示例：

~~~flurry
struct Boxed where T :- Copy {
    item: T,
}

comptime fn keep_boxed(
    T: Type,
    callback: defer fn(Boxed<T>) -> Boxed<T>,
) -> defer fn(Boxed<T>) -> Boxed<T> {
    callback
}

-- 拒绝：即使使用了 defer 挂起签名，match 缺少 .some(_) 分支破坏穷尽性，
-- 仍在定义检查阶段即刻报错。
comptime fn bad_non_exhaustive_index(
    choice: Choice,
    callback: defer fn(Indexed<choice match { .none => false }>) -> bool,
) -> bool {
    true
}
~~~

#### 4. 延迟签名中固定参数头的计算型元组展开

固定参数的范式头在 `defer` 签名中也支持展开编译期函数计算产生的元组，例如 `Pair<...packet(T)>`（其中 `packet` 返回 `Tuple<Type, Type>`）：

~~~flurry
pure comptime fn Pair<A, B> -> Type { Tuple<A, B> }

comptime fn packet(T: Type) -> Tuple<Type, Type> { (T, bool) }

comptime fn empty(...items: Args) -> Args where Args { items }

comptime fn keep_pair(
    T: Type,
    callback: defer fn(Pair<...packet(T)>) -> Pair<...packet(T)>,
) -> defer fn(Pair<...packet(T)>) -> Pair<...packet(T)> {
    callback
}
~~~

其静态与动态检查边界如下：
1. **定义侧依据已形成的元组域检查结构**：编译器根据 `packet(T)` 的返回类型 `Tuple<Type, Type>` 核对字段数量与各个目标槽位的域，不猜测包里的具体 `Type` 值；非 tuple、字段过多或过少、以及已知错误的字段域在定义侧即被拒绝。
2. **调用侧求值并传播失败**：调用点取得 `T` 后执行 `packet(T)` 再完成 `Pair<...>` 的类型应用，生产者的契约失败正常传播。
3. **空元组包与 `void` 的严格区分**：空元组包虽然不供应任何位置实参，但其生产函数仍必须在源码位置执行一次，且其中的失败先于后续默认值求值触发。需要构造空包时，可以使用上例中的 `empty()`（泛型收集 `Args` 得到空元组），**返回 `()` 的普通无返回值（void）函数不能替代空元组包**。

~~~flurry
comptime fn do_nothing() {}

-- 拒绝：do_nothing() 是无返回值（void）函数，不能作为空元组包展开。
comptime fn bad_void_spread(
    T: Type,
    callback: defer fn(Pair<...do_nothing(), T, bool>) -> bool,
) -> bool {
    true
}
~~~

### Trait bound 简写

~~~flurry
fn duplicate(value: T) -> Tuple<T, T>
where T :- Copy
{
    (value, value)
}

test {
    let (first, second) = duplicate(8u32);
    println("{} {}", first, second);
}
~~~

运行测试输出 `8 8`。`T :- Copy` 这一依据使函数体中把 `value` 按值交付两次的 `(value, value)` 合法。一旦去掉该约束，函数定义端就会直接被拒绝——因为默认仿射（`Once`）的未知类型 `T` 在第一次交付后即失去所有权，编译器绝不会无条件允许复制它。

`trait bound` 简写支持以 `+` 连接多个正向 trait 要求；若需要表达否定约束或复杂关系条件，则继续写入同子句的 `requires` 中：

~~~flurry
trait Readable {
    fn read(*self) -> u32;
}

trait Tagged {
    fn tag(*self) -> u32;
}

fn describe(value: *T)
where T :- Readable + Tagged
{
    println("{} {}", value.tag(), value.read());
}
~~~

`T :- Readable + Tagged` 语义上完全等价于 `T, requires T :- Readable + Tagged`：它只声明一个编译期类型参数 `T` 并要求调用点提供两个 trait 实现证据，**不会额外创建两个运行时参数**。具体实现分派仍完全由 trait 系统按静态或显式视图规则处理。

下面给出为具名结构体 `Reading` 同时兑现两个接口并调用 `describe` 的完整程序（注意：`*self`、`self.value.*` 与 `reading.ref` 在此处属于普通 runtime 指针语义，与禁止指针的 `comptime` 方法不同）：

~~~flurry
struct Reading {
    value: u32,
}

impl Readable for Reading {
    fn read(*self) -> u32 {
        self.value.*
    }
}

impl Tagged for Reading {
    fn tag(*self) -> u32 {
        1
    }
}

test {
    let reading = Reading { value: 7 };
    describe(reading.ref);
}
~~~

运行测试输出 `1 7`。`describe` 在定义检查时只依赖接口声明的 `Readable` 与 `Tagged`；调用点 `describe(reading.ref)` 自动推导 `T = Reading` 并提交对应的两份实现证据。如果只实现了 `Readable` 而遗漏了 `Tagged`，调用点将因缺少 `Reading :- Tagged` 证据而被拒绝。

~~~flurry
struct PartialReading {
    value: u32,
}

impl Readable for PartialReading {
    fn read(*self) -> u32 {
        self.value.*
    }
}

-- 拒绝：PartialReading 未实现 Tagged，无法满足 describe 的 T :- Readable + Tagged 约束。
fn bad_missing_trait() {
    let p = PartialReading { value: 3 };
    describe(p.ref);
}
~~~

### 内存效果的裸参数

~~~flurry
predicate modify(target) -> MemoryEffect {
    read<target> and write<target>
}
~~~

因为该 `predicate` 的返回类型是 `MemoryEffect`，形参列表中的裸标识符 `target` 自动展开为 `quote target: lift Any`。因此上面的声明与下面的显式写法完全等价，是同一定义的两种替代书写方式：

~~~flurry
predicate modify(quote target: lift Any) -> MemoryEffect {
    read<target> and write<target>
}
~~~

需要牢记两点语义边界：
1. 这里构造的是一份静态的内存访问规格（specification），在定义 `modify` 时**绝不会实际执行任何内存读取或写入**；
2. 该声明不需要也不要求额外添加 `comptime` 关键字。

### Quote 绑定描述访问位置

~~~flurry
predicate copy_region(source, target) -> MemoryEffect {
    read<source> and write<target>
}

fn copy_value(source: *u32, target: *u32)
where outcomes copy_region(source, target)
{
    let value = source.*;
    target.* = value;
}

test {
    let source: u32 = 7;
    let target: u32 = 0;
    copy_value(source.ref, target.ref);
    println("{}", target);
}
~~~

运行测试输出 `7`。这里把编译期规格绑定与运行期指针分得清清楚楚：
- `copy_region` 中的 `source`、`target` 是 `quote` 绑定，用于在编译期表达“访问哪些符号所指称的位置”；
- `copy_value` 中的 `source: *u32`、`target: *u32` 是真正的运行时指针形参，实际的解引用读取（`source.*`）与写入（`target.* = value`）只在 `copy_value` 运行时执行；
- `outcomes copy_region(source, target)` 声明的是该函数**允许产生的内存效果上界**——它本身不单独证明 `target` 必然可写，也不隐式断言 `source` 与 `target` 互不别名（aliasing）。关于内存效果、可达性与别名约束的完整规范见 [内存效果](../resource-management/memory-effects.md)。

下面的反例演示了超出声明 `outcomes` 上界的写入与 `outcomes` 不授予额外写入权限的验证边界：

~~~flurry
-- 拒绝：copy_region(source, target) 仅允许 read<source> 与 write<target>，
-- 函数体反过来向 source.* 写入超出了声明的 outcomes 上界。
fn bad_exceeds_outcomes(source: *u32, target: *u32)
where outcomes copy_region(source, target)
{
    source.* = target.*;
}
~~~

## 与 Rust / Zig / C / C++ 的关键差异

不同系统语言在处理“编译期求值”“类型构造”与“运行时执行”的边界时选择了不同的设计权衡。下表从工程语义维度客观归纳 Flurry 与四门常见语言的关键差异：

| 语言 | 典型机制 | 与 Flurry 的核心语义差异 | 参考规范 |
|---|---|---|---|
| **Rust** | `const fn` 常量求值 | Rust 的 `const fn` 允许同一函数在受限常量上下文与常规运行时上下文中复用；Flurry 则显式区分 `comptime fn` 的编译期执行与带子句／`comptime` 参数的 runtime 函数实例化，二者不会隐式互换执行阶段 | [Rust const evaluation](https://doc.rust-lang.org/reference/const_eval.html) |
| **Zig** | `comptime` 通用解释 | Zig 允许在 `comptime` 环境下直接解释执行普通函数；在 Flurry 中，普通 runtime 函数不会因此自动获得任意提前到编译期执行的权限，必须明确标记为 `comptime fn` 或通过正式的 `comptime` 参数与子句协议进入编译期 | [Zig comptime](https://ziglang.org/documentation/master/#comptime) |
| **C** | `typedef`、预处理器宏与外部代码生成 | C 语言没有返回 `Type` 值的语言级函数，通常借助 `typedef`、文本宏或外部脚本组织类型抽象；Flurry 将 `Type` 纳入编译期一等值，并明确区分求值型 `comptime fn` 与保留头的范式定义 | [C11 §6.7.8](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf) |
| **C++** | 类／函数模板与别名模板（alias templates） | C++ 使用独立的模板语言与别名模板组织类型计算，并通常在实例化阶段检查模板体操作；Flurry 复用统一表达式语法组织 `where` 子句、`comptime fn` 与范式头，并在定义端即依据显式契约与 trait bound 完成检查 | [C++ alias templates](https://eel.is/c++draft/temp.alias) |

## 运行时实现设计引导

从运行时视角看，完成阶段分离与实例化后的目标代码应当具备零冗余抽象成本，同时保持严格的表示安全性：

1. **只保留真正运行期交付的输入与操作**：所有 `comptime` 参数槽、纯类型子句与已在编译期消耗完毕的值子句槽位，在生成最终 runtime 函数签名时全部消除。但**消除参数槽位绝不等于消除该参数值所选定的分支、依赖实例与副作用**；同理，`quote` 输入经展开接入后产生的运行时操作，也必须完整进入最终实例。
2. **按真实布局交付运行时对象**：当返回值、闭包环境或动态 trait 接口确实需要运行时存储时，必须按照其确切的布局与所有权契约交付。
3. **禁止未经定义的运行时万能容器**：编译期的 `Type` 值、未消除的 `BodyIr` 值读取节点、或者仅存于编译期的代码／符号描述，**绝不能**在缺乏显式运行时表示协议的情况下被偷偷塞进某种通用指针或万能容器交给运行时后端。任何未能完成的编译期依赖都必须在编译期报错终止，绝不向运行时渗透。

## 编译器实现引导

本节面向编译器前端、elaboration、comptime 解释器、IIR 降码与验证层开发者，系统阐述参数阶段与子句机制的数据结构划分、检查流水线、闭合值冻结、活动闭包图传递以及已接通和未接通的实现边界。

### 输入登记、规范化、依赖图与实例缓存

#### 1. 输入元数据登记与两阶段衔接

编译器应当为函数、类型与 trait 的每一个声明输入分别登记四项正交属性，而不是用单一枚举强行混合：

| 登记字段 | 承担的职责 |
|---|---|
| **绑定身份（binding identity）** | 稳定的声明级唯一标识，跨规范化与实例化传递，绝不靠文本名字重新猜测绑定 |
| **供应方式（supply mode）** | 区分位置必填、可选默认（`.name = expr`）、`implicit` 协议供应、变参收集（`...items`）与 `lambda` 路由 |
| **阶段（stage）** | 区分 `comptime`、普通 `runtime` 与 `quote` 代码／符号描述 |
| **所需接口（required interface）** | 声明域、依赖域描述器、trait bound、`requires` 前提与 `quote` 所需上下文类别 |

在这套登记之上，**规范化（normalization）** 负责在抽象绑定层面检查全部可用操作与结构合法性，**实例化（instantiation）** 负责代入具体实参并完成延迟域与常量重建；两阶段之间通过绑定身份与依赖边直接衔接，不退化为按文本名称重新解析。

#### 2. 范式头保护、分层验证与 `quote` 登记

1. **normalized IR 严格保留范式头**：在 normalized IR 中，任何范式应用（如 `Identity<T>`、`Tuple<.Es = Es>`）都必须保留头身份与实参列表。即便范式头的函数体仅仅返回其中一个参数，编译器也**绝不能**据此把范式应用化简替换为该参数，也**绝不能**向类型求解器注入“两者相等”的隐式公理。
2. **PTC 与程序验证层的职责切分**：
   - 类型参数、`Type` 相等关系、trait bound 与类型级 `requires` 归入类型检查与 PTC 层；
   - `MemoryEffect` 谓词、运行时对象可达关系、指针别名上界以及默认计算行为归入程序验证层；
   - **PTC 绝不负责求解运行时内存规格**，两层共享签名依赖信息但各自维持独立公理体系。
3. **`quote` 输入登记真实符号与上下文**：`quote` 参数必须登记它所指称的**符号身份与词法／上下文身份**，绝不能仅仅保存一个同名字符串。当 quoted code 经由 `Any` / `any` 传递并尝试恢复代码接口时，必须核验其实际代码种类与目标点所需的上下文是否匹配；如果动态或静态查询结果未知，一律拒绝，绝不因此开放任意 splice。

#### 3. 声明次序依赖图与三类错误区分

编译器严格按照声明次序为每个签名构建依赖图：

1. 先登记全部 `where` 子句绑定及其约束；
2. 再按从左到右顺序登记普通形参的类型域及其默认／供应表达式；
3. 最后登记返回类型、具名结果与结果契约（`ensures` / `outcomes`）。

依赖图中的每一条边都必须显式标注它对源绑定所需的信息种类：

| 依赖边类型 | 是否要求当场完成求值 | 缺失时报告的诊断类别 |
|---|---|---|
| **需要具体值（concrete value）** | **是**（必须在对应编译期阶段取得具体结果） | 缺少 `comptime` 值 / 阶段违规 |
| **需要类型事实（type fact）** | 否（只需接口声明的类型身份与 trait / `requires` 证据） | 缺少操作依据（如缺少 `Copy` 或字段协议） |
| **需要运行时符号（runtime symbol）** | 否（只需 `quote` 绑定及其上下文身份） | 缺少代码／符号上下文 |

通过区分这三类依赖边，编译器能够在诊断层面精准分辨“缺少编译期值”“缺少操作依据”与“缺少代码上下文”三种根本不同的错误，而不是抛出含糊的统一报错。

#### 4. 实例缓存键与失败非缓存原则

实例缓存的键必须完整覆盖以下四个维度：
- 目标声明的身份；
- 全部语义实参（含 `Type` 实参、值子句实参、普通 `comptime` 实参与已形成签名）；
- 相关的环境与上下文依赖；
- 实际选中的实现来源（例如不同 trait `impl` 或外层捕获实例）。

**失败绝不入缓存**：阶段违规、编译期诊断错误、契约失败或编译期执行预算耗尽，绝不能被缓存为某种“错误但可复用”的合法实例；同时，运行时代码生成与执行路径中**绝不保留**“编译期求值失败时留到运行时补算”的回退分支。

下表汇总了实例缓存键四元组在典型复用与隔离场景下的行为对照：

| 对比调用 | 是否命中同一实例缓存 | 原因 |
|---|---|---|
| `identity<[bool]>(true)` 与 `identity<[bool]>(false)` | **是** | 声明、子句实参 `[bool]`、环境依赖与实现来源均一致；`true`/`false` 为普通 runtime 实参 |
| `fixed<true>()` 与 `fixed<false>()` | **否** | 值子句实参不同（`true` vs `false`），即便擦除后签名同为 `fn() -> bool` 也独立缓存 |
| `keep(SelectFixed<bool>, true)` 与 `keep(SelectFixed<u8>, 7)` | **否** | 回调虽同为 `SelectFixed` 声明，但泛型特化实参不同且延迟签名结果不同 |
| `Host{}.as(Read).read()` 与 `Other{}.as(Read).read()` | **否** | 选中的 trait 实现来源（impl）不同 |
| `choose(alternating_selector(), true)` 产生 `(bool) -> u8` 与另一次调用产生 `(u8) -> bool` | **否** | 活动选择器形成的具体签名不同，分别参与实例身份区分 |
| 预算耗尽或前置条件失败的实例化尝试 | **不入缓存** | 失败不发布合法实例；提高预算后允许重新检查 |

### 闭合 struct 与 enum 的编译时输入及阶段折叠

#### 1. 闭合 nominal 值的冻结表示与重建

当前实现不仅支持将 `bool`、整数与 `Type` 传给普通函数的 `comptime` 参数，也完整支持传递闭合的 `struct` 与 `enum` 值——包括嵌套载荷、泛型 nominal 实例以及经由默认参数转发的配置对象：

~~~flurry
struct Settings { enabled: bool }

enum Mode where T {
    disabled,
    configured(T),
}

fn enabled(comptime mode: Mode<Settings>) -> bool {
    mode match {
        .disabled => false,
        .configured(settings) => settings.enabled,
    }
}

fn example() -> bool {
    enabled(Mode<Settings>.configured(Settings { enabled: true }))
        and not enabled(Mode<Settings>.disabled)
}
~~~

闭合 nominal 值的冻结（freezing）与重建（reconstruction）严格遵守以下契约：
- **完整保留名义身份**：冻结表示必须同时保存完整的 nominal 类型声明、泛型实参、`struct` 与 `enum` 的种类区别、枚举变体索引以及逐项字段值。两个不同类型、不同变体或不同载荷的值，绝不会因为内存布局或字段形状相似而共享同一个实例身份。
- **重建期按声明校验**：重建冻结值时，必须依据真实类型声明实例化各字段类型，严格拒绝错误变体索引、字段数量不符或字段类型不匹配。
- **闭合值边界**：聚合体内的所有字段本身也必须属于已支持的闭合值表示。**指针、活动可变环境或运行时句柄绝不能借“包装进 `struct` 或 `enum`”来偷渡绕过阶段边界。**

#### 2. 字段投影、解构转发与失效边界

已经取得的 `comptime struct` 参数，既可以直接通过点号投影为后续可选参数提供默认值，也可以先经过不可变局部绑定或记录模式解构再转发给下一个要求 `comptime` 参数的函数：

~~~flurry
fn choose(comptime flag: bool) -> bool { flag }

fn configured(
    comptime settings: Settings,
    comptime .flag: bool = settings.enabled,
) -> bool {
    flag
}

fn forward(comptime settings: Settings) -> bool {
    let { enabled } = settings;
    choose(enabled)
}
~~~

这里的证据传递受三条硬性规则约束：
1. **连续字段投影保留完整 nominal 身份**：`a.b.c` 沿整条链维持真实名义类型与泛型实参；局部不可变别名直接复用已完成值，**绝不重新调用**配置值的生产函数。
2. **写入与地址逃逸立即失效**：一旦某个字段在函数体中发生了 runtime 写入，或其根对象地址逃逸（例如取了 `.ref` 并传出或可变借用），编译器就**不能继续**把此前的字段值当作已确定的 `comptime` 输入复用。
3. **普通 runtime 局部不自动升级**：一个普通的 runtime 局部结构体，哪怕其字段类型和字面构造与 `Settings { enabled: true }` 外观完全相同，也绝不会仅仅因为结构一致就自动获得 `comptime` 参数身份。

以下反例集中演示上述写入失效、地址逃逸失效以及 runtime 结构体不自动升级的边界：

~~~flurry
fn touch(ptr: *Settings) {
    ptr.enabled.* = false;
}

-- 拒绝：对 settings 取址并传入 touch 后，根对象地址已逃逸，
-- 不能继续将 settings.enabled 当作未变的 comptime 输入传给 choose。
fn bad_after_escape(comptime settings: Settings) -> bool {
    var local = settings;
    touch(local.ref);
    choose(local.enabled)
}

-- 拒绝：对字段执行 runtime 写入后，旧的已完成字段证据立即失效。
fn bad_after_write(comptime settings: Settings, runtime_val: bool) -> bool {
    var local = settings;
    local.enabled = runtime_val;
    choose(local.enabled)
}

-- 拒绝：普通 runtime 局部结构体即使字段全部来自字面量，
-- 也不会因此自动成为 comptime 参数。
fn bad_runtime_struct_arg() -> bool {
    let runtime_settings = Settings { enabled: true };
    choose(runtime_settings.enabled)
}

struct BadPointerHolder {
    ptr: *bool,
}

fn accept_holder(comptime holder: BadPointerHolder) -> bool {
    true
}

-- 拒绝：指针不属于支持的闭合编译期值表示，不能借包装进 struct 绕过阶段边界。
fn bad_pointer_in_comptime_struct() -> bool {
    let flag = true;
    accept_holder(BadPointerHolder { ptr: flag.ref })
}
~~~

#### 3. 枚举配置与结构值的阶段模式匹配折叠

已经确定的 `comptime` 枚举或复合配置值，可以通过 `match` 表达式产生后续阶段输入（例如作为后续 `comptime` 默认参数的值）：

~~~flurry
fn configured_mode(
    comptime mode: Mode<Settings>,
    comptime .flag: bool = mode match {
        .configured({ enabled }) if enabled => true,
        _ => false,
    },
) -> bool {
    flag
}
~~~

当前阶段匹配折叠的能力与边界如下：

| 特性维度 | 当前阶段折叠规则 |
|---|---|
| 支持的主语形态 | `Tuple`、`struct`、`enum` 以及结构记录（structural record） |
| 模式语义保真 | 严格保留候选分支顺序、守卫（`if guard`）、析取模式（`or`）中的绑定重命名以及 `and ... is ...` 的顺序计算语义 |
| 隔离与短路 | 失败候选的局部绑定绝不泄漏到下一候选；模式未匹配成功时绝不求值其守卫；一旦选中某个分支，其余分支的主体不再求值 |
| 中间绑定转发 | 匹配产出的闭合值可以先绑定到不可变局部变量，再作为实参传给另一个 `comptime` 参数 |
| 明确边界 | 此路径基于当前已支持的不可变表达式折叠实现；**任意函数调用、含副作用表达式以及所有高级模式特性并未因此自动获得阶段折叠支持** |

#### 4. 闭合 nominal 值作为范式头实参与共享检查预算

闭合的 `struct` / `enum` 值也可以直接作为 normal-form 头的值实参；如果参数域依赖排在前面的 `Type` 参数，检查时先代入已知类型，再依据真实声明核验变体与字段：

~~~flurry
pure comptime fn Configured<T, mode: Mode<T>> -> Type { bool }

typealias Enabled = Configured<
    Settings,
    Mode<Settings>.configured(Settings { enabled: true }),
>;

comptime fn is_enabled(ty: Type) -> bool {
    ty match {
        Configured<'Settings, .configured({ enabled: true })> => true,
        _ => false,
    }
}
~~~

上例展示了三项关键语义点：
1. **常量模式前置定型**：在 `ty match` 中，`'Settings` 是常量模式；只有它成功匹配后，后续的 `.configured({ enabled: true })` 载荷模式才获得具体类型 `Mode<Settings>`。
2. **恢复实参而不展开范式头**：范式模式匹配恢复的是 `Configured` 保留头中保存的实参，`Configured` 的函数体并未因此执行，`Enabled` 也绝不会因为函数体写着 `{ bool }` 就变成 `bool`。
3. **元数据与当前模式边界**：缺少声明元数据时绝不接纳 nominal 值；错误类型、错误变体、字段数量或字段类型不符都会被拒绝。若通用值模式依赖一个**尚未确定**的前置类型绑定（而不是 `'Settings` 这样的已知常量），仍受当前上下文模式 elaboration 实现的限制。

此外，为了防止深层递归类型或病态嵌套展开耗尽编译资源，实现为同一组范式输入配置了**共享检查预算（shared check budget）**：
- 预算同时计入类型替换步数与 nominal 布局展开次数；
- 检查 `enum` 值时，**只实例化当前所选变体的载荷**，不无谓展开其他未选变体；但对于无载荷的变体（如 `.disabled`），依然必须检查该枚举完整的类型实参；
- **预算耗尽原子失败**：预算不足时绝不对外发布一个“只检查了一半”的范式应用或重建值；随后在提供充足预算的环境下可以重新执行完整检查并成功通过。

### 高阶 comptime 输入与具名回调冻结

#### 1. `comptime fn` 接收高阶编译期函数

高阶 `comptime` 函数可以作为普通形参传入另一个 `comptime fn`，并直接驱动后续参数域与返回域的 `defer` 延迟计算。注意下例中的 `Select` 是带显式 `comptime` 修饰的普通 `comptime fn`，调用 `select(T)` 会真正执行函数体算出 `Type`：

~~~flurry
comptime fn Select(T: Type) -> Type { T }

comptime fn keep(
    select: comptime fn(Type) -> Type,
    T: Type,
    value: defer select(T),
) -> defer select(T) {
    value
}

const answer = keep(Select, bool, true);
~~~

其执行与核验规则如下：
1. 调用点先求得 `select` 与 `T`，再以实际传入的 `select` 函数身份计算 `value` 的期望类型与返回类型；如果另一个同签名函数返回不同的 `Type`，绝不能因为函数类型签名相同而把二者混同。
2. 回调自身依赖的具名函数会一并进入检查后的编译期求值环境；回调执行过程中的契约失败会立即终止类型计算并报错。
3. 普通 runtime 函数绝不能冒充 `comptime fn(...) -> ...` 回调传入。

#### 2. 具名函数与泛型特化实例的冻结路径

当前输入冻结路径支持两类高阶函数实体：
- **无捕获的具名 `comptime fn`** 及其**已特化泛型实例**；
- 由编译期生产函数返回并交付的上述函数实体。

冻结表示只保存**声明身份与完整的特化实参**，不保存解释器临时运行环境。特别地，同一泛型函数的不同特化实例即使具有完全相同的调用签名，也必须按特化实参严格区分：

~~~flurry
comptime fn SelectFixed(ignored: Type) -> Type where T { T }

const first = keep(SelectFixed<bool>, bool, true);
const second = keep(SelectFixed<u8>, bool, 7);
~~~

这里 `SelectFixed<bool>` 与 `SelectFixed<u8>` 的类型都是 `comptime fn(Type) -> Type`，但返回类型截然不同。从冻结输入恢复调用时，编译器依然必须走完整的函数实例化与约束检查流程——**仅仅保存了一个声明编号绝不能绕过 `requires` 约束，也绝不能丢弃特化实参去错误调用未特化的泛型主体**。

关于更一般的高阶输入，需明确两项实现边界（这些属于当前实现边界，而非语言对闭包能力的语义限制）：
- 捕获闭包需要严格区分“可重建的只读快照”与“共享可变环境”（详见后文）；
- 内部嵌套了可执行成员的复合聚合体，其通用跨路径冻结传递表示仍需继续完善；
- 所有高阶冻结逻辑均不改变 normal-form 头的身份规则。

#### 3. 捕获闭包作为活动值进入 `comptime fn` 延迟注解

捕获了已完成 `Type` 或 builtin 标量的 `comptime` 闭包，也可以在普通 `comptime fn` 调用点作为**活动值（live value）**驱动后续参数与返回类型的 `defer` 注解：

~~~flurry
typealias Selector = %{selected: Type} comptime fn() -> Type;

comptime fn make_selector(selected: Type) -> Selector {
    || selected
}

comptime fn keep_selected(
    select: Selector,
    value: defer select(),
) -> defer select() {
    value
}

const selected = keep_selected(make_selector(bool), true);
~~~

在同一次调用中：
- 参数域与返回域按声明顺序共享**同一份活动捕获图**；
- 如果注解求值期间修改了闭包的捕获状态，这些状态变化会真实保留到最终进入 `keep_selected` 函数体执行时；
- 活动捕获图关联的依赖声明、泛型 `Type` 绑定以及调用者已经成立的类型前提会一并保留；
- **关键隔离**：活动值仅用于本次调用期的即时求值与注解计算，**绝不会**被直接写入 normal-form 身份或持久化的静态类型描述中。

#### 4. runtime 函数的显式 `comptime` 回调参数与固定签名主体依赖传播

普通 runtime 函数的显式 `comptime` 形参同样可以接收具名 `comptime fn` 及其泛型实例，用于完成自身的延迟参数域与返回域：

~~~flurry
comptime fn Selected() -> Type where T { T }

fn keep(
    comptime select: comptime fn() -> Type,
    value: defer select(),
) -> defer select() {
    value
}

fn boolean() -> bool { keep(Selected<bool>, true) }
fn byte() -> u8 { keep(Selected<u8>, 9) }
~~~

在此路径下：
- **调用点补入回调依赖**：定义 `keep` 时保存的计算环境无法预先猜测调用者将来会传入哪个具体 `select`，因此必须在调用点把实际回调的声明依赖补入检查环境；
- **实例身份与签名擦除**：生成的 runtime 实例身份保留回调声明及其泛型实参，最终生成的 runtime 签名消除 `select` 参数槽；
- **复用统一路径**：可选回调默认值、显式具名覆盖、延迟签名函数之间的转发以及由编译期函数计算产生的具名回调交付，全部走同一条路径；普通 runtime 函数仍不可冒充 comptime 回调，普通实参仍按回调实际算出的类型检查；
- **明确边界**：这并不意味着具有固定签名的函数体已经能延迟任意调用点类型计算，也不意味着捕获可变环境的闭包已经接通 runtime 实例化。

不过，当一个外层 runtime 函数自身签名是固定的，但函数体内部把它的 `comptime` 回调参数直接转发给了带延迟签名的内层函数（如上面的 `keep`）时，编译器会自动追踪并保留这项主体依赖：

~~~flurry
fn forward_boolean(
    comptime select: comptime fn() -> Type,
    value: bool,
) -> bool {
    keep(select, value)
}

fn selected_boolean() -> bool {
    forward_boolean(Selected<bool>, true)
}
~~~

`forward_boolean` 自身的参数与返回值都是固定的 `bool`，但主体调用 `keep(select, value)` 的实参域依赖实际传入的 `select`。编译器不在定义阶段凭空索要回调值，而是将此依赖沿多层直接转发向上传播（且不依赖函数声明的先后顺序）：
- 当调用 `forward_boolean(Selected<bool>, true)` 时，内层 `keep` 期望 `bool`，合法通过；
- 当调用 `forward_boolean(Selected<u8>, true)` 时，内层 `keep` 期望 `u8` 而固定实参 `value` 为 `bool`，在调用点明确拒绝；
- **已知静态错误不隐匿**：如果一个从未被调用的函数体内存在与 `select` 无关的已知类型错误，绝不能借延迟检查隐藏过去，必须在定义检查时即刻报错。

~~~flurry
fn runtime_type_fn() -> Type { bool }

-- 拒绝：普通 runtime 函数不能冒充 comptime fn() -> Type 回调。
fn bad_runtime_as_callback() -> bool {
    keep(runtime_type_fn, true)
}

-- 拒绝：Selected<u8>() 生成 u8，与 forward_boolean 转发的固定 bool 实参冲突。
fn bad_forwarded_type() -> bool {
    forward_boolean(Selected<u8>, true)
}

-- 拒绝：即使此函数从未被调用，与 select 无关的已知类型错误（把整数当 bool 返回）
-- 仍在定义检查阶段立即报错，不能借主体延迟依赖隐藏。
fn bad_uncalled_static_error(
    comptime select: comptime fn() -> Type,
    value: bool,
) -> bool {
    let _ = keep(select, value);
    123
}
~~~

### 局部别名、字段投影、混合解构与模式阶段证据

在将 `comptime` 输入转发到内层依赖调用之前，工程代码经常会对配置参数起局部别名、做字段投影、拆解元组／记录，或者配合 `let-else`、守卫与枚举匹配进行前置过滤。下面系统规定这些局部操作如何保持或失效阶段证据，以及纯编译期绑定如何安全消除而不破坏运行时资源清理。

#### 1. 不可变局部别名与字段投影

仅仅把一个 `comptime` 值当作普通 runtime 参数交付，**不会**自动触发上节的主体延迟依赖。但在函数体内，对显式 `comptime` 输入建立不可变局部别名链可以完整保留其已完成输入身份，且连续别名绝不重新执行该输入的生产函数：

~~~flurry
fn forward_alias(
    comptime select: comptime fn() -> Type,
    value: bool,
) -> bool {
    let chosen = select;
    let again = chosen;
    keep(again, value)
}
~~~

同样规则也适用于对已完成配置执行字段投影（如 `let chosen = config.select;` 或从嵌套配置取出 `bool` 标志用于类型选择），以及先建立连续不可变别名再投影字段（`let alias = config; let chosen = alias.select;`）：
- **身份与布局校验**：投影保留 nominal 类型及其完整泛型实参身份；结构记录还按字段标签核对位置；投影只读取已取得输入，不重新执行配置生产函数。
- **纯阶段绑定消除 vs. 运行时存储保留**：当某个局部绑定（或别名指向的配置类型）属于纯编译期类型，且它的**全部使用都已被阶段计算消耗**时，编译器将其从运行期消除，不产生任何 runtime 存储。相对地，**具有正常 runtime 表示的值绝不因此省略其运行时绑定与 `Drop` 清理**；无论经过多少层别名，实际回调选出的类型依然严格约束后续实参，别名绝不擦除类型差异。
- **写入／取址失效与边界**：普通 runtime 输入绝不能借 `let` 变成 `comptime` 输入；一旦对某个配置或字段执行了 runtime 写入或取址使其地址逃逸，编译器就不再复用该存储原先的已完成值证据。需要说明：高阶函数值、成员方法及任意局部表达式计算中的普遍依赖恢复仍有未接通的情形。

#### 2. 混合结构解构与多步嵌套纯阶段子包消除

不可变 `Tuple` 或结构记录解构（如 `let (chosen, unused) = config;`、`let { select } = config;`，含嵌套元组）同样保留解构出的阶段身份。更关键的是，单个配置包往往**同时包含仅用于类型计算的 `comptime` 回调与将在运行时使用的普通字段**：

~~~flurry
fn from_config(comptime config: Tuple<comptime fn() -> Type, bool>) -> bool {
    let (chosen, value) = config;
    keep(chosen, value)
}
~~~

编译器处理这类混合解构时执行精确的**消除与物化（materialization）计划**：
1. 取得实际输入并按 `chosen` 算出的类型完成 `keep` 的签名检查后，把普通字段 `value` 物化为正常的 runtime 绑定，而纯阶段回调 `chosen` 不占任何 runtime 存储。
2. 物化直接读取已经完成的字段值，**绝不重新执行** `config` 的生产函数。
3. 解构后继续给 `chosen` 起不可变别名也共用同一套消除计划，已消耗的中间别名不会阻止普通字段生成 runtime 存储。
4. **初始化快照与后续存储状态分离**：一旦 `value` 物化为 runtime 绑定，之后对 `value` 的取址、写入或闭包捕获都作用于这个新生成的 runtime 存储槽，绝不会被错误地改写成对初始常量的读取。
5. 如果仍存在未被阶段计算消耗的 `comptime` 字段引用，或包含尚未支持的模式内计算，则不能借此结构转换消除阶段专属存储。

纯 `comptime` 子包也支持分多步解构，不要求在一条 `let` 语句中一次性展开所有嵌套层次：

~~~flurry
fn nested_config(
    comptime config: Tuple<Tuple<comptime fn() -> Type>, bool>,
) -> bool {
    let (callbacks, value) = config;
    let (chosen,) = callbacks;
    keep(chosen, value)
}
~~~

纯阶段子包解构甚至可以携带 runtime 守卫与 `let-else` 退出分支：

~~~flurry
fn checked_nested_config(
    comptime config: Tuple<Tuple<comptime fn() -> Type>, bool>,
    ready: bool,
) -> bool {
    let (callbacks, value) = config;
    let (chosen,) if accept(ready) = callbacks else { return fallback(); };
    keep(chosen, value)
}
~~~

这里的不变量非常明确：
- `callbacks` 的纯阶段解构纳入同一消除计划，多层子包与多个回调各自保留真实身份，选择返回错误类型的回调仍按常规调用域检查拒绝；
- 转换**只消除**对已完成子包主语本身的读取，而**完整保留** runtime 守卫（`accept(ready)`）与失败退出分支（`else { return fallback(); }`）；
- 多层守卫严格按源码顺序各求值一次，前层失败时绝不执行后层；
- 外层配置中已物化的普通 runtime 资源字段**绝不参与**纯阶段消除——正常返回与守卫失败提前退出都必须严格履行原有 `Drop` 清理责任；其他存活的 runtime 引用也不会因主语读取消除而消失，阶段专属值仍绝不能进入 runtime 存储。

#### 3. 未使用字段、`_` 忽略、`let-else`、守卫与资源清理责任

在处理带 runtime 布局字段的混合解构时，资源所有权与清理边界必须一寸不让：

| 模式形态 | 阶段消除与资源清理规则 |
|---|---|
| 绑定后未读取的普通字段 | 即使同包内的 `comptime` 回调已被消耗，未读取的普通 runtime 字段仍完整保留其存储与 `Drop` 清理责任；正常离开作用域与提前 `return` 均严格遵守原有清理次序 |
| `_` 忽略字段 | 忽略字段**绝不消除资源责任**。转换保留具有 runtime 布局的完整子模式与剩余主语，由常规模式清理负责销毁未交付字段与父对象：被 `_` 忽略的剩余资源在**该模式语句结束时**立即清理，具名绑定则继续存活至其所在作用域结束。生成的构造节点各有独立清理边界，并保留原源码 span 供诊断定位 |
| 穷尽 `or` 候选子模式 | 例如 `(chosen, (true or false))`：`chosen` 保留显式 `comptime` 输入身份；runtime 候选走正常的模式匹配、绑定重映射与清理规则 |
| 带退出分支的 `let-else` | 见下方 `require_ready` 示例：`config` 的类型与值在 comptime 取得，但绝不把 `else` 分支里的普通函数 `fallback()` 变成 comptime invocation；`else` 仍须发散退出，未调用定义中的已知类型错误仍照常检查；匹配失败时不交付成功绑定，原主语仍履行清理责任（例如 `return fallback()` 先算出返回值，再随退出清理） |
| 顶层守卫（`guarded_config`） | 模式匹配成功后才求值守卫，守卫为真后才交付绑定；守卫内部既可读取候选普通字段，也可将已完成回调传给要求 `comptime` 输入的函数，普通调用仍在 runtime 执行。**即使整个输入只含可消除的 comptime 回调，也不能把守卫条件与退出分支一并删除。** 守卫内临时资源按调用边界清理；守卫失败不重复求值、不取消主语清理；定义检查先建立候选绑定类型与阶段身份，再检查守卫中的依赖调用，未调用定义里的已知错误仍立即拒绝 |

~~~flurry
fn fallback() -> bool { false }
fn accept(value: bool) -> bool { value }

fn require_ready(comptime config: Tuple<comptime fn() -> Type, bool>) -> bool {
    let (chosen, true) = config else { return fallback(); };
    keep(chosen, true)
}

fn guarded_config(comptime config: Tuple<comptime fn() -> Type, bool>) -> bool {
    let (chosen, value) if accept(value) = config else { return fallback(); };
    keep(chosen, value)
}
~~~

#### 4. 字段守卫、`and ... is ...`、`or` 统一绑定与枚举变体证据

具有 runtime 布局的子模式还允许携带字段守卫、`or` 内部守卫以及 `and ... is ...` 顺序模式计算：

~~~flurry
fn invert(value: bool) -> bool { not value }

fn transform_config(comptime config: Tuple<comptime fn() -> Type, bool>) -> bool {
    let (chosen, (value and invert(value) is result)) = config;
    keep(chosen, result)
}
~~~

在此类复杂模式中，编译器严格区分“来自原已完成输入的绑定”与“来自运行时计算的绑定”：

1. **原输入绑定 vs. 运行时计算结果**：上例中 `config` 虽在编译期取得，但 `invert(value)` 仍在 runtime 执行，因此 `result` 是普通 runtime 值，**不能**当作已完成 `comptime` 输入使用（这一阶段错误在定义检查时即被拒绝，不要求先调用函数）。相对地，守卫内部引用的原主语绑定，以及 `and ... is ...` 左侧直接从原输入取得的绑定（如 `value`），依然保留已完成值证据，可供匹配成功后的依赖调用使用——这既不把守卫搬去编译期，也不把右侧计算结果错认成输入别名。
2. **`or` 统一绑定的双重约束**：
   - **定义侧阶段继承**：`or` 模式合并出来的统一绑定，**只有当每一个候选分支都从原输入取得该绑定时**才能继承 `comptime` 输入阶段；候选重命名按同时映射（simultaneous mapping）处理，杜绝借交换变量名把某分支的 runtime 计算结果偷渡为编译期输入证据。
   - **实例侧一致值身份**：当实际输入在调用点完成后，编译器进一步要求所有**仍可能匹配**的候选分支为该绑定提供**完全相同的值身份**，才保留可供依赖调用使用的已完成值：
     - 例如 `((flag, _) if ready) or (_, flag)`：如果输入的两个布尔字段都是 `true`，则无论 runtime 守卫 `ready` 走哪一支，`flag` 必为 `true`，可保留 `flag = true`；如果两个字段值不同，编译器绝不猜测 runtime 守卫的走向，拒绝将其作为确定 comptime 输入。
     - 如果已完成输入本身已经证明某个字面量候选**不可能匹配**，则该候选被排除在一致值比较之外：例如 `(true, flag, _) or (false, _, flag)` 在第 1 个字段已知为 `true` 时直接排除第 2 个候选。
     - 浮点字面量按运行时数值相等规则判定匹配可能性：`+0.0` 与 `-0.0` 相等，`NaN` 不匹配自身。
     - 整个检查绝不执行 runtime 守卫、绝不展开 normal-form 头、也绝不将 `and ... is ...` 右侧普通计算结果纳入一致值证据；原模式树、runtime 守卫、失败分支、清理路径以及取址／写入失效规则全部原样保留。
3. **具有 runtime 布局的枚举字段证据**：

~~~flurry
enum Choice where T {
    left(T, bool),
    right(bool, T),
}

comptime fn Pick(flag: bool) -> Type {
    if flag { bool } else { u8 }
}

fn consume_choice(
    comptime flag: bool,
    value: defer Pick(flag),
) -> defer Pick(flag) {
    value
}

fn from_choice(comptime choice: Choice<bool>) -> bool {
    let (.left(flag, _) or .right(_, flag)) = choice;
    consume_choice(flag, true)
}
~~~

在 `from_choice` 中，已完成输入的实际枚举变体（`.left` 或 `.right`）直接排除了另一变体，使其不参加 `flag` 的一致值比较；泛型实例仍保留完整 nominal 类型身份，错误实例或实际 `flag = false`（导致 `Pick(false) == u8` 与 `true` 冲突）照常拒绝。这同样只是已完成输入的证据传递——枚举的 runtime 构造、模式分派、守卫与载荷清理仍走原有路径；字段取址或写入后立即失效。

4. **模式执行次序与控制流分支失效**：
   - 模式计算沿原模式树按候选顺序执行：左侧失败则跳过右侧，失败候选撤销绑定，成功候选只交付一次。此机制复用模式观察已有的调用与资源限制，尚不意味着任意拥有型中间结果或阶段专属容器内的复杂计算均已全部支持；上述规则针对可完整保留的 runtime 子模式。
   - **失败分支中的失效传播遵循真实可达控制流**：如果失败分支以 `return` 等方式发散退出当前函数，该分支内部的取址或写入只在分支内部生效，**不会**抹掉成功路径上仍可使用的已完成输入证据；反之，若失败分支经由 `break` 或 `continue` 跳回外层循环，则必须把该失效信息传播出去，禁止后续循环迭代或循环之后的代码复用旧值。这是静态检查器对控制流分支状态的精确切分，而非运行时的写入回滚。

下表与代码示例直观对比了复杂模式证据传递中的合法路径与拒绝边界：

| 模式与控制流情形 | 证据状态 | 判定原因 |
|---|---|---|
| `let (chosen, (value and invert(value) is result)) = config;` 中用 `value` 调依赖函数 | **合法** | `value` 直接来自已完成原输入，保留已完成值证据 |
| 同上模式中把 `result` 传给 `comptime` 参数 | **拒绝（定义期）** | `result` 来自运行时调用 `invert(value)`，非编译期输入 |
| `let (((flag, _) if ready) or (_, flag)) = (true, true);` | **合法（`flag = true`）** | 两候选均源自原输入且在实例化后提供完全相同的值身份 `true` |
| `let (((flag, _) if ready) or (_, flag)) = (true, false);` | **拒绝（实例期）** | 两仍可能匹配的候选提供不同值（`true` vs `false`），绝不猜测 `ready` 走向 |
| `let ((true, flag, _) or (false, _, flag)) = (true, true, false);` | **合法（`flag = true`）** | 第 1 字段已知为 `true`，静态排除不可能匹配的 `(false, _, flag)` 候选 |
| `let (0.0, flag) or (-0.0, flag)` vs `NaN` 字面量匹配 | 按运行时数值规则 | `+0.0 == -0.0` 视为可能匹配；`NaN` 不匹配自身，直接排除 |
| `let ... else { local = runtime_val; return false; };` 之后的成功路径 | **保留证据** | `else` 分支以 `return` 发散退出，其写入不可达成功路径 |
| 循环内 `let ... else { local = runtime_val; continue; };` 的下一次迭代 | **证据失效** | `continue` 将写入后的状态带回循环头，后续迭代禁止复用旧值 |

~~~flurry
-- 合法：((flag, _) if ready) or (_, flag) 两个可能候选均提供 true。
fn ok_or_same_value(comptime pair: Tuple<bool, bool>, ready: bool) -> bool {
    let (((flag, _) if ready) or (_, flag)) = pair;
    consume_choice(flag, true)
}

fn call_ok_or() -> bool {
    ok_or_same_value((true, true), true)
}

-- 拒绝：传入 (true, false) 时两个仍可能匹配的候选为 flag 给出不同值，
-- 编译器不执行也不猜测 runtime 守卫 ready。
fn bad_or_different_value(ready: bool) -> bool {
    ok_or_same_value((true, false), ready)
}

-- 合法：已知第一字段为 true 时，字面量候选 (false, _, flag) 静态不可能匹配而被排除。
fn ok_or_eliminated_literal(comptime triple: Tuple<bool, bool, bool>) -> bool {
    let ((true, flag, _) or (false, _, flag)) = triple;
    consume_choice(flag, true)
}

fn call_ok_literal() -> bool {
    ok_or_eliminated_literal((true, true, false))
}

-- 拒绝：or 的两个候选按同时映射重命名时，右侧候选来自运行时计算 invert(v)，
-- 统一绑定 flag 不能继承 comptime 阶段（定义期即拒绝）。
fn bad_or_runtime_arm(comptime pair: Tuple<bool, bool>) -> bool {
    let ((flag, _) or (_, (v and invert(v) is flag))) = pair;
    consume_choice(flag, true)
}

-- 合法：else 分支以 return 发散退出，其内部对 local 的写入不影响成功路径的已完成证据。
fn ok_diverging_else(comptime flag: bool, ready: bool) -> bool {
    var local = flag;
    let true = ready else {
        local = false;
        return false;
    };
    consume_choice(local, true)
}

-- 拒绝：else 分支通过 continue 回到循环头，写入后的 local 证据失效，
-- 后续迭代不能继续把它当作已完成 comptime 输入使用。
fn bad_loop_continue_invalidation(comptime flag: bool, ready: bool) -> bool {
    var local = flag;
    var i: u32 = 0;
    while i < 2 {
        i = i + 1;
        let true = ready else {
            local = false;
            continue;
        };
        let _ = consume_choice(local, true);
    }
    true
}
~~~

### 复合配置输入与泛型签名中的回调结果

#### 1. 嵌入具名回调的复合配置输入与 `newtype` 边界

具名 `comptime` 回调不仅可以单独作为形参传入，还可以直接嵌入 `Tuple`、结构记录、`struct` 与 `enum` 配置值之中。冻结调用输入时，编译器递归保留其中每一个回调的声明身份与泛型实参；在准备依赖注解时，递归收集这些声明的全部执行依赖：

~~~flurry
struct Config {
    select: comptime fn() -> Type,
}

comptime fn SelectedConfig(config: Config) -> Type {
    config.select()
}

comptime fn boolean_config() -> Config {
    Config { select: Selected<bool> }
}

fn configured(
    comptime .config: Config = boolean_config(),
    comptime .alias: Config = config,
    .value: defer SelectedConfig(alias) = true,
) -> defer SelectedConfig(config) {
    value
}

fn configured_boolean() -> bool { configured() }
~~~

该路径具备以下关键性质与限制：
- **默认复用与延迟生产**：默认参数 `.alias = config` 直接复用已取得的 `config`（不重复调用 `boolean_config()`），`.value` 与返回类型的域均读取配置中的真实回调；在取得泛型实参之后才执行的 `struct` / `enum` 生产函数也同样可以交付此类配置输入。
- **IIR 严格名义核对**：IIR 冻结层会逐项核对 nominal 声明、泛型类型实参、字段布局与枚举分支，绝不仅仅因为字段形状相同就错误接受另一个结构体。
- **`newtype` 包装边界**：`newtype` 包装同样保留外层声明身份与底层表示值，包装与解包必须经过对应的表示声明核验，详见 [newtype 的 comptime 输入](../type/user-defined-types/newtype-and-typealias.md#作为-comptime-输入)。
- **能力定位边界**：这本质上是**调用输入的受检查表示能力**——它绝不把具名函数变成可以任意跨模块导出的纯静态数据，也绝不把捕获环境、指针或可变存储强行降格为不可变快照。

#### 2. 泛型签名中的回调结果与抽象 `Type` 作用域保留

具名 `comptime` 函数的泛型实例，也可以作为编译期函数的返回值直接送入泛型签名中的 normal-form 实参位置。此时，回调携带的 `Type` 实参可能仍然属于调用者自身的泛型参数作用域，**绝不能提前替换成某个临时具体类型**：

~~~flurry
comptime fn identity(value: T) -> T where T { value }

comptime fn callback(comptime T: Type) -> comptime fn(T) -> T {
    identity<T>
}

pure comptime fn Carrier<T, action: comptime fn(T) -> T> -> Type { bool }

fn accept(comptime T: Type, value: Carrier<T, callback(T)>) -> bool { true }
~~~

在此签名检查过程中：
1. `callback(T)` 的返回结果精确保留 **`identity` 的声明身份 + 调用者的抽象类型参数 `T`**，而绝不把此次编译期求值期间按临时 `Type` 身份特化出来的临时函数体一并泄漏或固化进去。
2. 当后续代码真正调用这个保存下来的函数身份时，接收方按照常规实例化规则获取函数体并重新核验所有适用的 `requires` 约束。
3. 仅仅持有一个函数类型签名或一个 runtime 函数身份，绝不能借此获得 `comptime` 执行权限。
4. `Carrier<T, callback(T)>` 的 normal-form 头依然严格保持不展开。
5. **适用范围与未完成边界**：这一机制适用于**无捕获的具名实例**（包括聚合结果中携带的此类字段）；带捕获环境的闭包拥有自身独立环境与共享状态，无法压缩为单纯的声明身份，跨上述抽象 `Type` 作用域恢复此类闭包环境的实现目前仍未完成。

~~~flurry
fn runtime_id(value: T) -> T where T { value }

-- 拒绝：runtime_id 是普通 runtime 函数，不能冒充 comptime fn(T) -> T 回调，
-- 也不能仅凭签名获得 comptime 执行权限。
comptime fn bad_runtime_callback(comptime T: Type) -> comptime fn(T) -> T {
    runtime_id<T>
}
~~~

### 活动闭包捕获图、只读快照与泛型推断交织

编译期闭包在注解求值、展开包传递、默认值补齐与泛型推断中同时存在两类需求：一类是必须进入持久化／冻结表示的**只读快照（read-only snapshot）**，另一类是单次调用期内允许状态流转与共享别名的**活动捕获图（live capture graph）**。编译器对二者的边界划分如下：

| 机制维度 | 只读快照工厂（冻结证据路径） | 活动捕获图（单次调用期求值路径） |
|---|---|---|
| 典型场景 | 需要持久化或跨作用域重建的冻结输入、模块常量导出、跨实例校验 | 普通 `comptime fn` 调用点的参数准备、延迟注解、默认值链、位置收集与泛型推断 |
| 允许包含的内容 | `Type`、`Type` 列表、builtin 标量，以及由它们、具名 `comptime` 实例和**只读闭包**组成的 `Tuple`／结构记录图 | 包含可变捕获状态（`var`）的闭包及其跨字段、跨包装、跨默认值的完整共享引用图 |
| 可变共享状态 | **禁止**（绝不用重建工厂去模拟共享可变状态） | **保留**（同一调用内注解、默认值与函数体共享真实状态与别名） |
| 与 `normal-form` 关系 | 可按闭合与声明绑定规则进入受检查表示 | **绝不**将活动值写入 normal-form 身份或持久化类型描述 |
| 当前未接通边界 | 指针与用户资源捕获仍须分别满足交付与内存协议；未完成域与未确定声明类型实参仍须等待 | runtime 函数中显式 `comptime` 参数对应的活动图路径仍需继续接通 |

#### 1. 从计算型展开包传递活动闭包图

当活动选择器经由计算产生的 `Tuple` packet 展开进入普通 `comptime` 调用时，编译器直接复用该 packet 已经求得的值：

~~~flurry
comptime fn selector_packet() -> Tuple<Selector, bool> {
    (make_selector(bool), true)
}

const from_packet = keep_selected(...selector_packet());
~~~

- 类型注解直接使用所选闭包的活动值；**绝不**为了满足某个字段的类型依赖而第二次执行 `selector_packet()`。
- 向最终调用交付全部实参时，必须完整保留整个 packet 内部的共享引用关系——包括那些根本没有被类型注解读取过的其他字段。
- 凡是需要冻结证据的路径，依然严格遵守只读快照边界。

#### 2. 嵌套包装闭包的传递性与作用域化只读检查

闭包捕获图支持多层嵌套包装，例如将内层 `Selector` 包装在外层 `WrappedSelector` 之中：

~~~flurry
typealias WrappedSelector = %{inner: Selector} comptime fn() -> Type;

comptime fn wrap_selector(inner: Selector) -> WrappedSelector {
    || inner()
}

comptime fn keep_wrapped(
    select: WrappedSelector,
    value: defer select(),
) -> defer select() {
    value
}

const wrapped = keep_wrapped(wrap_selector(make_selector(bool)), true);
~~~

围绕嵌套闭包的检查必须守住三条精确规则：
1. **传递性只读校验**：在活动值路径中，外层自然保留内层选择器的状态；但在要求冻结证据的路径上，**外层闭包自身只读绝不足以证明整个捕获图只读**——只要内层选择器会写入自己的捕获状态，包装后的外层闭包同样不能作为只读快照。
2. **嵌套泛型实例的作用域核验**：如果捕获图内部嵌套了具名泛型函数实例，冻结表示必须连同特化实参一起保留，并核验这些实参在当前类型作用域内合法，绝不能只保存一个裸声明编号。
3. **按闭包环境划分作用域的只读检查**：冻结路径的只读检查严格按闭包环境划分作用域，**不会把外层闭包体内新建的一个局部闭包误认成对外层捕获的非法写入**。例如，外层只读闭包每次被调用时都可以构造一个拥有独立局部计数器的内部闭包并用它算出返回值。但需要注意：捕获初始化表达式、默认实参以及 `handler` 分支本身仍属于必须检查的路径，绝不能靠粗暴跳过所有嵌套控制流来偷懒实现；且所有**已经存在于捕获图中的闭包**都必须逐个接受完整的只读环境检查。

下例对比了“外层只读但内层可变（不可冻结为只读快照）”与“外层只读并在调用时创建独立局部可变闭包（允许通过作用域化只读检查）”的精确差异：

~~~flurry
-- 合法（仅在活动捕获图路径）：外层虽不写自身捕获，但内层 alternating_selector 会写入 flag；
-- 若将该包装闭包送入要求冻结只读快照的路径，会因传递性只读检查失败而被拒绝。
comptime fn wrap_mutable() -> %{inner: AlternatingSelector} comptime fn() -> Type {
    let inner = alternating_selector();
    || inner()
}

-- 合法（可通过冻结路径的作用域化只读检查）：
-- 外层闭包只读取自身不可变捕获 base，每次调用时在局部新建独立的计数器闭包并消费它，
-- 不存在对外层捕获环境的写入。
comptime fn make_scoped_readonly(base: Type) -> %{base: Type} comptime fn() -> Type {
    || {
        var count: Integer = 0;
        let bump = || {
            count = count + 1;
            count
        };
        let _ = bump();
        base
    }
}
~~~

#### 3. 泛型声明的 `Type` 参数进入只读捕获图

泛型 `comptime` 函数的 `Type` 子句参数也可以合法进入只读捕获图。快照工厂会把这些稳定的声明类型绑定列为显式参数，在实例化调用时按实参替换，**绝不会**把它们错当成无作用域的闭合常量：

~~~flurry
comptime fn forward_selected(value: T) -> T where T {
    keep_selected(make_selector(T), value)
}

const forwarded = forward_selected<bool>(true);
~~~

同一份泛型主体可以用不同 `Type` 实参多次调用，也可以先把闭包包装起来或放进 packet 再展开。恢复延迟注解时，输入携带的抽象 `Type` 身份以及调用者已经成立的类型前提依然有效，因此闭包内部对泛型函数的 `requires` 核验可以直接使用这些合法声明前提。同时：
- 调用者自身的全部约束仍须满足，定义侧对未知输入的检查绝不因此放宽；
- 快照工厂保存的只能是**稳定的声明绑定及显式替换**，绝不能包含活动中的推断变量；
- 模块级 `const` 导出依然严格使用闭合边界。

#### 4. 有状态活动选择器与多次注解求值顺序

在活动值路径下，带可变捕获状态的选择器可以在同一个函数签名的两次 `defer` 注解求值中返回不同的类型：

~~~flurry
typealias AlternatingSelector = %{flag: bool} comptime fn() -> Type;

comptime fn alternating_selector() -> AlternatingSelector {
    var flag = false;
    || {
        flag = not flag;
        if flag { bool } else { u8 }
    }
}

comptime fn choose(
    select: AlternatingSelector,
    value: defer select(),
) -> defer select() {
    7
}

-- 参数域第一次调用 select 得到 bool，返回域第二次调用得到 u8。
const chosen = choose(alternating_selector(), true);
~~~

整个求值与实例区分流程严格按以下四步执行：
1. 按声明顺序，参数域 `value: defer select()` 第一次调用 `select()`，`flag` 翻转为 `true`，形成参数类型 `bool`；
2. 返回域 `-> defer select()` 第二次调用 `select()`，`flag` 翻转为 `false`，形成返回类型 `u8`；
3. 准备并交付实参 `value = true` 时，直接复用已经形成的参数类型 `bool`，**绝不再次执行** `defer select()`；
4. 进入 `choose` 函数体时，`select` 保持两次注解调用之后的最新状态（`flag == false`），如果函数体再调用一次 `select()`，将得到第三次结果 `bool`。

**实例身份隔离**：不同调用点经由活动选择器形成的具体签名（如 `(bool) -> u8` 与 `(u8) -> bool`）必须分别参与实例身份区分，绝不能因为活动参数没有冻结符号而错误复用此前生成的实例。

#### 5. 默认表达式中的活动闭包与声明次序副作用

当普通 `comptime` 调用必须先求值默认参数才能计算后续依赖签名时，默认表达式本身既可以构造新的活动闭包，也可以直接复用或捕获前面已经取得的活动闭包：

~~~flurry
comptime fn choose_default(
    .select: AlternatingSelector = alternating_selector(),
    .value: defer select() = true,
) -> defer select() {
    7
}

const with_default = choose_default();
const with_explicit = choose_default(.select = alternating_selector());
~~~

必须遵守以下四项不变量：
1. **省略的默认闭包只构造一次**：在 `choose_default()` 中，`.select` 的默认值 `alternating_selector()` 只执行一次，后续 `.value` 的注解域、返回域以及函数体共同共享这一份捕获图。
2. **完成值直接交付，绝不二次求值**：默认表达式可以返回前面已有的闭包，或构造捕获该闭包的新闭包（二者均保留共享状态）。一旦默认值求值完成，最终进入函数体时直接交付结果，绝不重新执行默认表达式，也绝不把其共享图搬进一个看不到原绑定的新求值环境。
3. **严格声明顺序执行副作用**：默认表达式严格按照声明次序执行。即使排在前面的某个省略默认值根本不参与签名计算，它的副作用、状态变更或契约失败依然先于后面被签名依赖的默认值发生；显式以 `.name = ...` 覆盖某项时，才跳过该项默认表达式。
4. **全路径共享图一致**：最终交付给函数体时，默认值、显式实参以及展开包中的字段共同维持同一份完整的共享捕获图——包括默认闭包经由内层捕获间接引用了某个 packet 字段的情形。

#### 6. 位置变参收集中的活动闭包图与空收集边界

位置变参收集同样完整保存活动闭包捕获图。例如，当同一个 `AlternatingSelector` 被放进收集元组的两个位置时，两次读取操作共享同一状态：

~~~flurry
comptime fn selector_pair() -> Tuple<AlternatingSelector, AlternatingSelector> {
    let select = alternating_selector();
    (select, select)
}

comptime fn SelectFirst(
    selectors: Tuple<AlternatingSelector, AlternatingSelector>,
) -> Type {
    let (first, second) = selectors;
    first()
}

comptime fn SelectSecond(
    selectors: Tuple<AlternatingSelector, AlternatingSelector>,
) -> Type {
    let (first, second) = selectors;
    second()
}

comptime fn collect_choice(
    ...selectors: Tuple<AlternatingSelector, AlternatingSelector>,
    .value: defer SelectFirst(selectors) = true,
) -> defer SelectSecond(selectors) {
    7
}

const collected_choice = collect_choice(...selector_pair());
~~~

在 `collected_choice` 中，`SelectFirst(selectors)` 驱动共享选择器翻转并得到 `bool`，随后 `SelectSecond(selectors)` 驱动同一个选择器再次翻转并得到 `u8`。围绕收集与交错参数的精确边界如下：
- **不合并独立 producer**：收集保留每个元素自身的真实值身份，绝不因为两个独立 `alternating_selector()` 调用拥有相同的闭包主体和初始捕获值就错误合并为同一个实例；默认参数直接返回该收集值时同样保留内部别名关系；共享关系同时覆盖固定参数以及 packet 中未被任何注解读取的嵌套字段。
- **源码顺序与错误不越序**：收集元素与交错书写的具名实参严格按源码顺序求值，绝不能为了提前凑齐一个收集参数而越过中间某个会失败的具名实参。
- **空收集的声明顺序域形成**：空收集虽然没有任何元素 producer，但它自身的依赖域依然在声明顺序推进到该参数时才形成，绝不能提前执行，也不能重复执行域中的 `comptime` 调用。
- **保留 `Tuple` 身份**：收集值保持原 `Tuple` 类型身份，所有活动图传递规则绝不改变 `Tuple` normal-form 头的既定规则。

#### 7. 泛型推断与活动参数准备的交织

在包含泛型子句的 `comptime fn` 调用中，泛型类型推断与活动参数准备可以按需交织推进，而不强行要求“先求出全部类型子句再准备任何实参”：

~~~flurry
comptime fn inferred_choice(
    select: AlternatingSelector,
    value: defer select(),
    marker: T,
) -> defer select() where T {
    7
}

const inferred_choice_result = inferred_choice(
    alternating_selector(),
    true,
    false,
);
~~~

交织推进遵循清晰的前后依赖判定：
1. **已形成域先行准备**：`select: AlternatingSelector` 的域本身不依赖未求解的 `T`，因此无需等待 `T` 确定即可先行准备 `select`，并立即用它形成 `value` 的参数域（`bool`）与返回域（`u8`），让后续参数检查得以继续推进，同时从 `marker = false` 推导出 `T = bool`。
2. **复用活动图，零重复求值**：完成泛型推断后，最终调用直接复用这份已经准备好的活动图与已形成域，绝不重新执行 `alternating_selector()` 或再次求值注解。默认值、位置收集以及 packet 中的共享引用均遵循相同规则。
3. **反方向等待未决 `T`**：相反，如果某个默认表达式本身依赖尚未确定的声明类型实参（例如 `.select: Selector = make_selector(T)`），该默认计算必须严格等待 `T` 确定后再执行——绝不能把未知的推断占位 `T` 当作已完成的闭包捕获值提前交付，排在它后面的其他省略默认值也绝不能越过这个等待项抢先执行。
4. **调用期状态严格隔离**：活动准备对象保存的仅仅是**本次调用**的瞬时求值状态；即使多个调用点复用了同一份已经检查通过的函数实例，不同调用之间也绝不共享这份活动状态。

下面通过两张步骤表并排对比“已形成域先行交织”与“默认表达式等待未决 `T`”的执行时序：

| 阶段步骤 | `inferred_choice(alternating_selector(), true, false)` | `wait_default(marker: T, .select: Selector = make_selector(T), .value: defer select() = true)` |
|---|---|---|
| 1. 源码顺序检查显式实参 | `select` 域 `AlternatingSelector` 已完成 -> 立即求值 `alternating_selector()` 得到活动闭包 | `marker` 接收实参 `true`，先据其类型推导出 `T = bool` |
| 2. 交织形成延迟域 | 立即调用 `select()` 得参数域 `bool`，核验 `true: bool`；再调用 `select()` 得返回域 `u8` | 在 `T` 尚未确定前，`.select` 的默认表达式 `make_selector(T)` 挂起等待，后续省略默认 `.value` 不得越序抢跑 |
| 3. 完成剩余泛型推断与默认补齐 | 从 `marker = false` 推出 `T = bool` | `T = bool` 确定后，按声明顺序先求值 `.select = make_selector(bool)`，再形成 `.value: defer select()` 为 `bool` 并核验默认值 `true` |
| 4. 交付函数体与状态收尾 | 直接交付已有活动图与具体签名 `(bool, bool) -> u8`，不重跑 producer 或注解；本次调用状态随调用结束释放 | 交付完成后的 `.select` 与 `.value`，不重复求值默认表达式；若另一调用点再次调用同实例，重新独立建立新的调用期状态 |

~~~flurry
comptime fn wait_default(
    marker: T,
    .select: Selector = make_selector(T),
    .value: defer select() = true,
) -> defer select() where T {
    value
}

-- 合法：先由 marker = true 确定 T = bool，再依次求值 .select = make_selector(bool)
-- 与 .value: defer select() = true。
const WAITED_OK = wait_default(true);

-- 拒绝：marker = 7u8 推出 T = u8，随后 .select 返回 u8，
-- 导致默认实参 .value = true（类型为 bool）与延迟域 u8 冲突。
const WAITED_BAD = wait_default(7u8);
~~~

### 当前实现接通范围与未完成边界速查

为便于编译器开发、库作者与测试编写者准确区分“已接通的正式路径”与“尚待补齐的实现边界”（绝不将后者误认为语言设计限制），下表汇总本章涉及的全部主要实现边界：

| 机制主题 | 当前已接通路径 | 尚未完全接通的实现边界 |
|---|---|---|
| 带延迟签名／默认子句的函数值 | 子句可由显式输入、已明确非 `defer` 签名部分及默认值补全，且普通形参全为 runtime 的路径；外层 `Type` / 值参数工厂转发 | 仍需普通 `comptime` 实参才能形成的开放签名转函数值；含 `optional` / `implicit` 参数协议转普通函数值；普通函数类型承载 `requires` 前置条件 |
| 子句位置展开与 `meta.List<Type>` | 内置 `Tuple` 位置展开、`meta.List<Type>` 字面量与列表展开、固定前缀 + 可选默认 + 变参尾部组合路由、已知 arity 期望上下文传递 | 用户自定义类型的通用展开协议；多个未知 arity 展开包的自动槽位划分 |
| 开放签名 `comptime fn` 与 `defer` 注解 | 具体 `comptime` 输入完成域形成、多级普通 `Type` 依赖、函数／指针／`Tuple` 结构、全 `Type` 与值索引范式头、`if`/`do`/`while`/`match` 索引块、已解析列表与固定元组生产者 | 收集元素域依赖尚未取得的后续输入；含 pending 域的 `pure` 定义侧行为证据；任意控制流与动态 callee 组合；trait 方法值参与类型计算的 normal-form 符号表示；一般前向依赖恢复 |
| 闭合 nominal 值与阶段匹配折叠 | 闭合 `struct` / `enum` / `Tuple` / 记录输入、字段投影、不可变别名、基本阶段 `match` 折叠、范式头值实参与共享检查预算 | 通用值模式依赖尚未确定的前置类型绑定；含任意调用、副作用或全部高级模式的阶段折叠 |
| 高阶 `comptime` 回调与活动闭包图 | 无捕获具名 `comptime fn` 及其泛型特化冻结；`comptime fn` 调用点的活动捕获图（含展开包、默认值链、位置收集与泛型推断交织）；冻结路径的作用域化只读快照工厂；runtime 函数的具名 `comptime` 回调与直接转发主体依赖 | 捕获可变环境的闭包接通 runtime 实例化与跨抽象 `Type` 作用域恢复；含可执行成员聚合体的通用跨路径冻结表示；高阶函数值、方法及任意局部计算中的普遍主体依赖恢复；阶段专属容器内部的复杂模式计算 |
