# Comptime 函数、纯性与范式

**语言：** [English](../../../../docs/comptime/purity-and-normal-form.md) · 简体中文

## Intro

编译时函数（`comptime fn`）使用与主语言一致的计算步骤，为编译器产生类型检查、代码生成或常量初始化所需的结果。这个结果既可以是普通的标量、集合或对象值，也可以是 `Type` 值；至于它究竟在何时算出，取决于调用处所需的输入在哪个编译阶段已经具备。

在阅读和编写编译时代码时，必须清晰区分三个经常被混淆的概念：

1. **执行阶段（`comptime` vs `runtime`）**：决定一段计算在编译器内部运行还是在生成的目标程序中运行。
2. **编译期纯度**。编译器检查 `pure` 函数的完整输入能否确定结果，以及是否留下其他可观察变化。执行阶段与终止性独立判断。
3. **范式应用（`Head<...>`）vs 普通执行调用（`func(...)`）**：尖括号形式的范式头应用保留“头身份 + 实参”的结构而不展开函数体；圆括号形式的普通 `comptime fn` 调用则在输入具备后实际执行函数体以获取返回值。

## 语法

以下产生式复用[全局语法](../../../../docs/grammar/syntax)中的 `parameter`、`result`、`clauses`、`expr` 和 `block`：

```text
comptime_function -> pure? comptime fn id(parameter*) (-> result)? clauses? (block | (= expr))
normal_form_head_def -> pure comptime fn id<parameter*> (-> result)? clauses? (block | (= expr))
normal_form_head_application -> expr<argument*>
comptime_parameter -> comptime parameter
optional_decl_clause -> .id : expr = expr
defer_expr -> defer expr
```

各语法形式的作用边界如下：

| 产生式 | 语义角色 | 关键约束 |
| --- | --- | --- |
| `comptime_function` | 声明普通编译时函数 | 圆括号 `(...)` 参数列表；调用时在编译期执行函数体并返回结果 |
| `normal_form_head_def` | 声明范式头（normal-form head） | 必须带有 `pure comptime fn` 与尖括号 `<...>` 参数列表；用于类型构造器与不透明头定义 |
| `normal_form_head_application` | 范式头应用 | 以真实表达式实参构造范式项，保留头身份与实参，不展开函数体 |
| `comptime_parameter` | 单个编译时形参 | 可出现在普通 runtime 函数签名中；仅约束该参数的阶段，**不等于将整个函数声明为 `comptime fn`** |
| `optional_decl_clause` | 可选子句参数 | `.id: T = default` 必须提供默认值；默认表达式在 normalization 直接求值，需延迟时显式包 `defer` |
| `defer_expr` | 延迟求值表达式 | 允许表达式在当前 normalization 跳过立即求值，待具体输入就绪后再求值 |

注意：在 Flurry 中，尖括号 `<...>` 用于定义时**仅限范式头声明**（`pure comptime fn id<...>`）；普通函数、结构体、枚举和 trait 的泛型声明一律使用 `where` 子句。

## 正式定义

### Comptime 函数与 comptime 参数

1. **严格的阶段分离**：`comptime fn` 仅在编译时执行，其函数体中使用的所有操作、类型与函数调用都必须在 comptime 阶段合法可用。给一个普通 runtime 函数传入编译期字面量或常量，并不会把它自动提升为 comptime 函数；反之，未标注 `comptime` 的普通函数也不能绕过阶段检查在编译期直接执行。
2. **携带 `comptime` 参数的普通 runtime 函数**：普通 runtime 函数可以在其参数列表中为特定形参标注 `comptime`。这些具体编译时输入在实例化阶段用于确定类型、分支或特化结构；在生成目标程序的运行时调用约定中，`comptime` 参数被完全擦除，仅保留其余 runtime 参数、返回值与函数体中的运行时计算。
3. **两阶段检查路径**：`comptime fn` 的定义体采用 `loose` 检查强度，但它依然要经过 `normalization`（检查签名、已知操作和语法结构）；当调用点提供完整输入后，完成对应的 `instantiation` 与实际字节码执行（详见[Normalization 与 instantiation](./normalization-and-instantiation.md)）。

### `pure` 承诺

即使禁用缓存，编译器也要检查 `pure comptime fn` 的契约。受管理的读取（如构建特性）记录选中的值或其缺失。禁止写入调用者的接收者、捕获或别名，写后恢复仍算写入。允许更新本次求值新建的局部列表或闭包。冻结结果保留内部共享，各次物化彼此独立。

检查所有允许的路径，不执行未选中路径的效应。相对形参和捕获记录读取、写入、失败、对外动作及回调调用，在调用点代入实际输入。经检查的辅助函数可更新新建的局部状态，即使它自身无权独立复用结果。存储回调时检查捕获初始化，调用回调时要求足够的契约或具体且已检查的目标。未知宿主操作保持不透明。递归组保守求解，依赖特化结果前必须履行残余义务。必要的纯度承诺无法证明时报错。

按已准备好的输入检查函数体。检查调用表达式时，还须按规定顺序计入参数域形成、实参、默认值和清理。挂起后从下一个未完成操作继续，新调用重新准备。编译期检查生成器和接入操作数，保留引用代码的运行时义务。默认方法、覆盖方法和生成实现都按锁定的契约检查，不重新选择来源。

普通错误结果是合法答案。即使结果未使用，也必须保留除零等必需失败。发出警告、发布定义和调用外部工具使用普通 `comptime fn`。被丢弃的候选试探不得发布这些动作。纯度不授予终止性或额外 PTC 公理。

### 范式头（Normal-Form Head）与子句参数

范式头是 Flurry 类型系统与编译期计算保持类型安全与抽象边界的核心机制：

1. **头不展开原则**：范式应用（例如 `Identity<i32>` 或 `Packet<.enabled = false>`）在语义与 IR 中严格保留“头部声明身份 + 实参列表”，**不通过展开头的函数体将其化简为返回表达式**。
   - 即使所有实参在编译期都已完全已知，范式应用也不会自动退化为普通执行调用。
   - `pure` 承诺只允许范式头作为确定性类型构造器存在，**不授予任何展开范式头的许可**。
   - 返回 `Type` 的范式头定义遵循 `PascalCase` 类型命名风格。
2. **普通调用与范式应用的对比**：

| 维度 | 普通 `comptime fn` 调用 `f(...)` | 范式头应用 `Head<...>` |
| --- | --- | --- |
| 声明形式 | `pure? comptime fn f(...) -> R` | `pure comptime fn Head<...> -> R` |
| 输入就绪后的行为 | 执行函数体，求得返回值 | 保留头身份与求值后的实参，不执行函数体来替换应用 |
| `Identity<T>` 与 `T` 的关系 | 若写成 `identity(T)`（普通调用），返回 `T` | `Identity<T>` 与 `T` 保持不同类型身份，互不等价 |
| `typealias` 穿透效果 | 别名指向调用算出的具体结果值 | 别名指向范式应用本身，不改变头与实参，也不促使其展开 |

3. **`typealias` 不破坏范式边界**：`typealias` 仅仅为目标类型建立另一个名称。当目标是一个范式应用时，别名指向该范式应用本身，既不改变其头部身份与实参，也不触发任何函数体展开。
4. **子句参数与定义端检查**：函数、结构体、枚举、trait 等定义中的参数化能力通过 `where` 子句参数表达。编译器在定义端（normalization）依据这些子句声明的约束独立验证函数体操作，在实例化端（instantiation）代入具体实参。子句参数不是把源码机械复制到调用点后再放弃定义端检查的宏机制。
5. **真实表达式实参**：范式头的尖括号应用接收的是经过完整语法解析、名称解析与类型检查的真实编译时表达式实参，并非纯词法替换。
6. **范式参数的通用值规则（无特判原则）**：
   - 范式头的所有参数均严格按其声明类型接收**普通 comptime 值**。
   - `meta.List<Type>` 与 `meta.List<bool>` 遵循完全一致的参数绑定、类型检查、求值、替换与身份比较规则；列表里恰好装着 `Type`，并不会使其变成某种特殊的 NF 参数类别或专用参数槽。
   - 前序的 `Type` 输入可以决定后续列表参数的元素类型，代入具体实参后，编译器依然逐项按实际元素类型检查每个值。
   - `Tuple`（经由 `pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;` 绑定）的类型列表输入也不例外：不得因为它的名称或编译器内部提供的布局视图，而绕过普通参数绑定、值校验或范式身份规则。

### 可选子句参数默认值

带有默认值的可选子句参数（`.id: T = default`）在编译时遵循明确且无隐式魔法的求值规则：

1. **默认在 normalization 直接求值**：可选子句参数的默认值表达式在定义端 normalization 阶段直接执行，且**不要求该默认表达式本身是 `pure`**。
2. **延迟必须显式 `defer`**：当默认值依赖前面尚未确定的子句参数或需要推迟到具体应用处求值时，必须显式使用 `defer` 包裹。编译器不会仅仅因为默认表达式引用了未知输入，就静默改变其求值时机。
3. **与 runtime 可选参数的区分**：[runtime 可选参数](../functions/parameters.md)的默认计算要求满足 P3 稳定观测与合法入口下有限完成；该运行时约束不覆盖本节所述的 comptime 子句默认值规则。
4. **与 `implicit` 元数据机制分离**：调用点元数据（如源码位置、调用方环境能力）通过独立的 `implicit` 参数机制传递，不得借用可选子句默认值替代。
5. **名称可见性不变**：默认表达式中可引用的名称完全由标准参数顺序与词法作用域决定；`defer` 只推迟求值时机，不创造新的可见性，也不能反向窥探调用点的局部变量。
6. **结构构造与前序值依赖**：在有括号边界（如 `<...>`）的参数列表中，默认值可以直接书写结构体构造表达式；前面的值参数还可以作为后面默认值的依赖类型输入，只要在依赖未知输入处显式标注 `defer`：

```flurry
struct Config where enabled: bool { flag: bool }

pure comptime fn Packet<
    .enabled: bool = true,
    .value: Config<enabled> = defer Config<enabled> { flag: enabled }
> -> Type { bool }

typealias DefaultPacket = Packet<>;
typealias DisabledPacket = Packet<.enabled = false>;
typealias OverridePacket = Packet<.value = Config<true> { flag: false }>;
```

上述示例清晰展示了四条规则的协同：
- `Packet<>` 中 `.enabled` 取默认值 `true`，随后触发延迟默认值求值，构造出 `Config<true> { flag: true }`；
- `Packet<.enabled = false>` 中 `.enabled` 绑定为 `false`，延迟默认值读取本次应用中前序参数的实际值，构造出 `Config<false> { flag: false }`；
- `Packet<.value = Config<true> { flag: false }>` 显式提供了 `value`，因此完全**不执行** `value` 的默认构造表达式，但仍检查显式值满足 `Config<enabled>`（即 `Config<true>`）的实例身份；
- `Packet` 本身是范式头，三种类型别名分别保留对应的范式头与实参，均不执行函数体把结果替换为 `bool`。

### 资源失败与执行预算

Flurry 允许一般化的编译时计算（包括一般递归与复杂数据结构构造），因此不以牺牲表达力来强制保证所有 comptime 函数必然终止。取而代之的是显式预算治理：

- 工具链可以为 **comptime interpretation**（混合场景中的就地 IR 解释）与 **comptime invocation**（独立编译期函数的字节码执行）配置不同的步数、内存或递归深度预算。
- 当一项必需的编译时求值因预算耗尽而失败时，编译器必须中止受影响的编译路径并报告具体失败上下文，**禁止依靠尚未得到的占位结果继续生成目标实例，也不得降级为运行时回退**。

## 常见示例

### 返回编译时数值并初始化常量

```flurry
pure comptime fn square(value: Integer) -> Integer {
    value * value
}

const AREA = square(12);
```

`square` 是普通 `comptime fn`（使用圆括号声明），在初始化 `AREA` 时实际执行乘法得到 `144`。`pure` 声明的是“结果仅依赖输入 `value`”的依赖承诺，并不免除函数调用与乘法本身的实际求值。

### 保留不透明的类型范式头

```flurry
pure comptime fn Identity<T: Type> -> Type {
    T
}

typealias Element = Identity<i32>;

fn keep_element(value: Element) -> Element {
    value
}
```

`Element` 是 `Identity<i32>` 的别名。`keep_element` 接收并原样返回 `Element`，所需的类型一致关系由签名直接保证。尽管 `Identity` 的函数体写作 `T`，该范式头不会展开为 `i32`——因此下面的反例会在编译期被直接拒绝：

```flurry
-- 拒绝：Identity<i32> 不等价于 i32，不能直接用 i32 字面量或值充当 Element
fn bad_convert(x: i32) -> Element {
    x
}
```

若开发者确实希望在编译期执行函数体并直接拿到返回的 `Type` 值本身，应使用圆括号声明的普通 `comptime fn`（详见[返回类型值的函数](../functions/comptime_fn.md#返回类型值的函数)）。

### 普通 runtime 函数接收 comptime 参数

```flurry
fn choose(comptime left_side: bool, left: i32, right: i32) -> i32 {
    inline if left_side {
        left
    } else {
        right
    }
}
```

`choose` 仍是普通 runtime 函数。当以 `choose(true, a, b)` 实例化时，`left_side` 选定 `left` 分支并从运行时 ABI 参数表中擦除；生成的实例仅接收 `(left: i32, right: i32)` 并返回 `left`。

### 范式参数的通用值规则与 `Tuple` 示例

范式头对任意 `meta.List<T>` 实参一视同仁。当调用方手里已经持有一个完整的参数列表值（例如 `Es: meta.List<Type>`）时，优先通过具名赋值直接传入（例如 `Tuple<.Es = Es>`），仅在确实需要逐项拼接或展开语义时才使用展开语法 `Tuple<...Es>`：

```flurry
pure comptime fn TaggedList<Elem: Type, items: meta.List<Elem>> -> Type {
    Elem
}

typealias Flags = TaggedList<bool, [true, false]>;
typealias Schema = TaggedList<Type, [i32, bool]>;
```

上例中，`Elem` 先确定为 `bool` 或 `Type`，随后列表实参分别按 `meta.List<bool>` 与 `meta.List<Type>` 的普通 comptime 值规则接受元素类型检查；两者遵循完全一致的绑定、替换与范式头身份比较规则，没有任何针对 `meta.List<Type>` 的特设参数类别。

### 可选子句参数默认值与显式 `defer` 交互细节

下表总结了可选子句参数默认值的不同写法在 normalization 与具体应用处的行为差异：

| 默认值写法 | Normalization 阶段行为 | 应用处省略该参数时的行为 | 应用处显式传参时的行为 |
| --- | --- | --- | --- |
| `.limit: Integer = 16` | 立即求值得到 `16` | 直接使用已求值结果 `16` | 不使用默认值，按显式实参检查 |
| `.limit: Integer = compute_default()` | 立即求值（不要求 `compute_default` 为 `pure`） | 直接复用 normalization 求得的值 | 不使用默认值 |
| `.value: Config<enabled> = defer Config<enabled> { flag: enabled }` | 检查语法、作用域与依赖契约，保留延迟节点 | 读取本次应用中已绑定的 `enabled` 并求值构造 | **完全不执行**默认构造，仅校验显式实参满足 `Config<enabled>` |
| `.value: Config<enabled> = Config<enabled> { flag: enabled }` | 立即尝试求值，因 `enabled` 尚未知而**编译报错** | 不可达 | 不可达 |

### 普通返回类型函数与范式头的工程对比示例

在编写类型级计算时，开发者需要根据“是否希望调用结果透明地等价于返回的 `Type`”来选择普通 `comptime fn` 还是范式头 `pure comptime fn Head<...>`：

```flurry
-- 1. 普通 comptime fn（圆括号）：调用时实际执行函数体，返回值直接就是 i32 或 u64
pure comptime fn select_word(wide: bool) -> Type {
    if wide { u64 } else { i32 }
}

-- 2. 范式头（尖括号）：保留头身份与实参，不展开函数体
pure comptime fn OpaqueWord<wide: bool> -> Type {
    if wide { u64 } else { i32 }
}

typealias PlainWord = select_word(false);
typealias WrappedWord = OpaqueWord<false>;

fn accept_plain(x: PlainWord) -> i32 {
    -- 合法：PlainWord 是普通 comptime 调用求值的结果，直接等于 i32
    x
}

fn forward_wrapped(x: WrappedWord) -> WrappedWord {
    -- 合法：签名两侧都是同一范式应用 OpaqueWord<false>
    x
}
```

如果试图把 `WrappedWord` 直接当作 `i32` 返回，即使实参 `false` 已在编译期完全确定，编译器也会直接拒绝——因为 `OpaqueWord<false>` 是不透明的范式应用，不执行函数体去换出 `i32`。

### `pure comptime fn` 与子句参数在泛型定义中的分工

以下对照表帮助区分何处使用尖括号范式头、何处使用 `where` 子句参数：

| 声明目标 | 正确语法 | 说明 |
| --- | --- | --- |
| 不透明类型构造器（范式头） | `pure comptime fn VecLike<T: Type> -> Type { ... }` | 定义处唯一允许使用 `<...>` 的语法；保留头身份 |
| 普通可求值编译期函数 | `pure comptime fn align_up(n: Integer, a: Integer) -> Integer { ... }` | 圆括号参数，输入就绪时直接执行返回结果 |
| 泛型结构体 / 枚举 / trait | `struct Pair where A, B { first: A, second: B }` | 泛型参数一律声明在 `where` 子句中 |
| 泛型普通函数（runtime 或 comptime） | `fn id(x: T) -> T where T { x }` | 泛型参数一律声明在 `where` 子句中；调用处可显式提供 `id<i32>(1)` |

### 明确的拒绝边界（汇总）

除前文演示的 `Identity<i32>` 非等价与缺少 `defer` 的错误外，以下两类写法也会在编译期被立即拒绝：

```flurry
-- 拒绝 1：给普通 runtime 函数传入编译期常量不会把它变成 comptime fn
fn runtime_double(x: i32) -> i32 {
    x + x
}

const BAD_CONST: i32 = runtime_double(10);
```

```flurry
-- 拒绝 2：范式头声明必须同时标注 pure comptime fn，普通 comptime fn 不能使用尖括号定义
comptime fn BadHead<T: Type> -> Type {
    T
}
```

### 可选默认值缺少 `defer` 的拒绝边界

```flurry
struct Flagged where enabled: bool { active: bool }

-- 拒绝：默认值依赖尚未确定的子句参数 enabled，未显式标注 defer
pure comptime fn BadPacket<
    .enabled: bool = true,
    .value: Flagged<enabled> = Flagged<enabled> { active: enabled }
> -> Type { bool }
```

在定义端 normalization 中直接求值 `.value` 的默认表达式时，`enabled` 尚无具体值；缺少显式 `defer` 会直接触发编译期错误，而不会静默推迟。

## 与 Rust / Zig / C / C++ 的关键差异

| 对照语言 | 对应机制与差异 |
| --- | --- |
| Rust | `const fn` 可在常量上下文与普通运行时上下文两处调用，其函数体受常量求值允许操作子集约束；Flurry 将 `comptime fn` 划归独立执行阶段，并以 `pure` 声明编译器检查的纯度契约。[Rust const fn](https://doc.rust-lang.org/reference/const_eval.html#const-functions) |
| Zig | 同一普通函数可按调用语境在编译时解释执行或在运行时执行；Flurry 显式区分 `comptime fn` 与普通 `fn`，并进一步区分普通执行调用与不展开的范式头应用。[Zig 编译时表达式](https://ziglang.org/documentation/master/#Compile-Time-Expressions) |
| C11 | 语言层面不提供返回类型的编译时函数，类型组织依赖 `typedef`、预处理宏或外部代码生成工具。[C11 草案 §6.7.8、§6.10](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf) |
| C++ | 模板类型计算通过别名模板（alias template）与类模板内的类型成员完成；Flurry 允许编译时函数直接以一等值操作和返回 `Type`，同时用范式头显式控制类型身份的不透明边界。[C++ 别名模板](https://eel.is/c++draft/temp.alias) |

## 运行时实现设计引导

面向目标代码生成与运行时执行器的接口边界如下：

1. **擦除 comptime 参数**：对携带 `comptime` 参数的普通 runtime 函数具体实例，从运行时调用约定的参数列表中彻底移除所有 `comptime` 输入。
2. **保留残余运行时工作**：保留剩余的运行时参数传递、返回值表示以及函数体中经分支选择与展开后留下的全部 runtime 操作。
3. **受控跨阶段转换**：当编译时函数的计算结果流入运行时数据流时，必须经由目标类型的 [Splice 规则](./quoting-and-splicing.md)处理，而非默认任意编译期值都能直接放入目标二进制的只读常量区。

**核心不变量**：运行时不加载或调用 `ComptimeVm` 去补算本应在编译期确定的子句参数。函数的实际运行时代价完全由实例残余 IR 决定，不能从函数体内部曾调用过 `pure comptime fn` 直接推断运行时代价为零。

## 编译器实现引导

### 范式头的保留规则

前端、elaboration 与 normalized IR 必须严格执行以下四步，防止任何路径意外击穿范式头边界：

1. **结构化识别与保存**：识别尖括号范式应用 `Head<args...>`，分别保存头部声明的规范身份与经过常规类型检查和求值的实参列表。
2. **禁止体展开替换**：在 normalized IR 与类型池中始终保留该范式应用节点，不将 `Head` 的函数体代入调用点，也不因所有实参均已具体化就执行函数体替换该应用。
3. **受控别名穿透**：消解 `typealias` 时只取得其指向的目标类型；若目标本身是范式应用，则继续完整保留该范式应用节点。
4. **基于契约的下游检查**：类型等价判定、模式匹配、trait 实现选择与成员投影仅依据保留的范式头身份、实参以及显式契约（如 `requires` / `ensures`）进行，不窥探 `Head` 的函数体来提取未在签名中声明的隐式等式。

例如，在 normalized IR 中 `Identity<T>` 与 `T` 之间不存在由函数体推导出的等价关系：编译器既不能把两者合并为同一类型，也不能把 `T` 拥有的固有方法或 trait 实现无条件赋予 `Identity<T>`。这一不变量与 `pure` 调用的结果缓存机制完全无关。

### 普通函数执行管线

以下四步仅适用于圆括号形式的普通调用（范式应用严格按前节保留）：

1. **Normalization**：检查函数签名、参数阶段、局部可确定表达式与操作契约，同时把依赖未知输入的计算打包为依赖节点。
2. **字节码降码与 query 接线**：将独立的 `comptime fn` 降码为 `ComptimeVm` 字节码，并将输入依赖、返回结果以及可能产生的编译期诊断接入增量 query 图。
3. **Invocation 执行**：调用点所有必需的 comptime 输入就绪后，绑定输入并执行字节码，交付冻结后的结果值或记录编译失败。
4. **混合函数实例化**：对带 `comptime` 参数的普通 runtime 函数，绑定编译时实参、完成残余特化并输出具体 runtime 实例，不提前执行仍依赖 runtime 参数的函数主体。

关于 `comptime interpretation` 与 `comptime invocation` 两种执行载体的分工及语义一致性，见[Normalization 与 instantiation](./normalization-and-instantiation.md#两种执行载体)。

### 结果复用与 `ComptimeEq` / `ComptimeHash`

凡是参与增量 query 缓存键构造或结果复用的编译时值，其类型必须提供 comptime 相的等价与哈希能力（内置绑定为 `meta.ComptimeEq` 与 `meta.ComptimeHash`）。缓存子系统至少须保证以下五条不变量：

1. **键完备性**：查询身份与输入依赖集合足以唯一区分所缓存的计算，不遗漏隐式上下文或版本依赖。
2. **哈希定位 + 等价确证**：`Hash` 仅用于定位候选缓存槽位；发生哈希碰撞时，必须继续调用 `Eq` 做精确判定，不能把哈希相等当作值相等。
3. **语义兼容的等价性**：两个输入在缓存键下判定相等时，被复用的计算结果必须对两者完全等价——不能为一个能区分这两份输入的计算错误复用同一缓存条目。
4. **键构造防递归死锁**：构造缓存键时调用 `Eq` / `Hash` 本身不能递归依赖正在构造中的同一个未完成键；实现必须为键比较提供独立且可终止的引导入口。
5. **不免除诊断与失效管理**：`pure` 承诺不免除编译器正确重放缓存命中的诊断信息、追踪上游依赖变更失效，以及核验输入绑定完整性的责任。

上述规则构成架构不变量，不强制所有 query 共享同一种物理键内存布局。包含不纯计算的 query 不能仅因为其返回值类型实现了 `ComptimeEq` / `ComptimeHash` 就整体缓存——否则会静默吞掉必需的副作用或程序化诊断。

### 查询与逻辑成本

1. 核对声明、已形成签名、替换、所选实现、上下文、资源限制和观测依赖。先检查控制分支的读取，发生变化时放弃旧路径。即使答案不变也要替换观测。缺失记录不能证明读取集为空。
2. 可选探测只在隔离快照上运行已绑定且检查就绪的 `ComptimeHash` 和 `ComptimeEq` 实现，使用独立、有界的编译器预算。重入、等待、探测失败或超限时丢弃试探并正常求值。探测不得发布效应或等待边。显式源码调用照常计费并报告失败。
3. 冻结输入须不可区分，包括顺序、绑定身份和共享关系。插入顺序相反的两个映射即使相等，其 `keys()` 结果仍可能不同。只有证明结果、依赖、失败和成本都保持一致时才可缩小比较范围。
4. 每次逻辑调用都按无缓存时的成本计费一次。十步函数体在九步预算下失败，十步成功，与桶内条目数无关。剩余深度、内存或步数可能影响首次失败时，除非能精确重放，否则重新求值。
5. 答案与新观测一起发布，命中时传递子依赖。诊断按使用位置重绑定。取消一个读取者不影响其他读取者。任务命中仍须检查授权，并恢复请求的产物、关联、合规证据和依赖。检查成功不能代替构建。失败时丢弃未完成产物。外层查询、驻留请求和版本化包镜像同样遵循这些要求。

### 预算治理与失败路径分类

执行器必须严格区分以下三类非正常完成状态，不得混为一谈：

| 状态 | 含义 | 允许的后续动作 |
| --- | --- | --- |
| **输入未具备（Pending / Waiting）** | 依赖的上游 comptime 输入或泛型实参尚未绑定 | 在合法延迟边界（如 `defer`、未实例化泛型定义）上挂起等待 |
| **程序化编译错误（Compile Error）** | 断言失败、`assumes` 不成立、显式编译错误或类型／阶段违规 | 立即报告诊断；不作为成功结果写入缓存，不回退到 runtime |
| **资源耗尽（Budget Exhausted）** | 超过 interpretation 或 invocation 的步数、栈深度或内存预算 | 中止计算并附带调用链上下文报错；不写入成功缓存，不伪造默认值 |

### 诊断与预算边界检查清单

| 场景 | 必须执行的编译器行为 |
| --- | --- |
| 范式头实参自身包含语法或类型错误 | 正常按表达式规则报错；不展开头 |
| 范式头实参包含活动 comptime 值引用 | 拒绝冻结进入范式输入，报告不可冻结值诊断 |
| 缺少 `defer` 的可选子句默认值引用未知前序参数 | 在 normalization 阶段立即报错，不静默推迟 |
| 必需调用无限递归或显式调用 `ComptimeEq` 超预算 | 报告调用链，不写入成功缓存，不回退到运行时 |
| 两个不同 `typealias` 分别指向 `Identity<i32>` 与 `i32` | 判定两者类型不等，不借 `typealias` 穿透触发范式展开 |

一般递归没有统一的静态有限步数上界。仅可选探测超限不得产生源码预算错误。

### 与相关规范的衔接

| 关联规范 | 衔接内容 |
| --- | --- |
| [Normalization 与 instantiation](./normalization-and-instantiation.md) | `comptime fn` 的 `loose` 检查强度、query 图冻结边界及两种执行载体 |
| [类型身份](../type/type-identity.md) | normal-form 头不展开原则、`typealias` 穿透边界与类型等价判定 |
| [参数阶段与子句](../functions/comptime_fn.md) | 返回 `Type` 值的普通 `comptime fn` 与范式头在函数签名中的协作 |
| [独立的 comptime trait](./the-comptime-phases-of-traits.md) | 缓存键所显式绑定的 `meta.ComptimeEq` / `meta.ComptimeHash` 协议 |
| [跨阶段值传递](./quoting-and-splicing.md) | 编译期函数结果流入 runtime 时的 `Splice` 协议与常量物化约束 |
