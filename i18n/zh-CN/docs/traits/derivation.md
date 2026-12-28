# 派生与策略

**语言：** [English](../../../../docs/traits/derivation.md) · 简体中文

## Intro

在工程实践中，许多数据类型兑现同一接口时遵循完全一致的结构化模式——例如逐字段比较相等性、计算哈希、打印调试信息或按字段布局执行序列化。如果要求开发者为每个结构体和枚举重复手写这些样板 `impl`，不仅繁琐，而且在增删字段时极易引入遗漏或不一致。

Flurry 的派生机制将这类可复用的实现构造逻辑具名为**策略（deriver）**，再通过 `derive` 声明把选定策略应用到目标类型上，最终产出与手写 `impl` 地位完全平等、接受全套普通一致性与契约检查的 implementation。

同一个接口可以注册多种不同策略（例如面向 JSON 的紧凑格式策略与可读格式策略，或面向相等性的逐字段策略与标识键策略）。选择哪种策略只决定编译期生成什么样的实现代码；一旦生成完成，所有调用点仍然只通过普通 trait 接口与实现进行分派，调用者完全不需要知道也不需要记住生成器的名字。

## 语法

~~~text
deriver_def -> derive fn id (parameter*)? for expr clauses? { (assoc_decl | definition | statement)* }
derive_def -> comptime? unsafe? derive (':' id)? expr (',' expr)* ','? for expr clauses?
handler_application -> expr.use(expr)
attr_def -> ^expr definition
~~~

各语法成分的用途与约束汇总如下：

| 语法形式 | 角色 | 规范约束 |
|---|---|---|
| `derive fn id (...) for TraitExpr clauses? { ... }` | 定义具名派生策略（deriver） | 编译期构造逻辑，体内可用 `Self` 指代目标主体 |
| `^attrs.derivation.default` | 将策略标记为目标接口的默认策略 | 需满足默认注册的本地定义依据 |
| `derive TraitExpr for TypeExpr clauses?;` | 使用默认策略生成实现 | 要求在可见世界中存在唯一的适用默认策略 |
| `derive TraitExpr.use(strategy) for TypeExpr clauses?;` | 显式指定策略生成实现 | 复用 `.use(...)` 语法，不在成员投影中引入特殊参数槽 |
| `derive T1, T2.use(s2), T3, for TypeExpr clauses?;` | 单条匿名多目标派生 | 逗号分隔多个接口表达式（支持可选尾逗号），共享同一目标类型与 `where` 子句，按独立派生实现依次展开 |
| `derive:name TraitExpr for TypeExpr clauses?;` | 具名派生实现 | 对应单个具名实现，只接受单个接口表达式（可配合 `impl use` 挂载） |
| `comptime derive ...` / `unsafe derive ...` | 阶段与安全不变量修饰 | 分别用于生成 comptime phase 实现与承担 `unsafe trait` 的不变量责任 |

用 `^attrs.derivation.default` 标记默认策略。显式选择写成 `derive TraitExpr.use(strategy) for TypeExpr`；该形式直接复用 `.use(...)`，不会在普通成员投影文法中引入特殊参数位置。单条匿名 `derive` 可以用逗号列出多个接口表达式（支持可选尾逗号），例如 `derive Copy, Eq, Clone, Debug for DeserializeErr;`；其中每一项都可以独立使用默认策略或 `.use(strategy)`，共享同一个目标类型与 `where` 子句，并按独立派生实现依次展开检查。带有具名标识的 `derive:name` 对应单个具名实现，因此只接受单个接口表达式。

## 正式定义

### 策略与产物

Deriver 是专门用于构造 trait implementation 的编译期定义。它在给定完整接口实例与目标主体的上下文中构造所需的关联项与方法；目标主体在策略体内部作为 `Self` 使用。需要严格区分**生成阶段**与**产物阶段**：策略的构造逻辑总是执行在编译期，但这绝不意味着生成的方法自动属于 comptime phase 或只能在编译期调用——普通 `derive` 生成的是标准的 runtime phase 实现，只有 `comptime derive` 生成 comptime phase 实现。

#### 策略参数规则

Deriver 可以声明形参列表，其参数种类、修饰符与求值规则与 `comptime fn` 完全一致：
- 策略参数可以依赖 `where` 子句中声明的类型或值参数，各组合严格按照声明次序建立依赖关系；
- 参数的执行阶段、`quote` 输入、可选命名参数（`.name: T = default`）、`implicit` 输入、`lambda` 回调参数、变参收集（`...xs: T`）以及缺省值计算全部遵循[参数阶段与子句](../functions/comptime_fn.md)的通用规范；
- 策略输入服务于编译期实现构造，不会自动变成每个生成方法的运行时形参；若生成方法在方法体中引用策略的编译期输入，必须通过正常的跨阶段 Splice 协议完成冻结或拼接。

下表汇总了策略声明中各类参数形态的供应方式、求值阶段与跨阶段边界：

| 参数形态 | 声明示例 | 调用点供应写法 | 求值与跨阶段边界 |
|---|---|---|---|
| `where` 子句参数 | `where T, N: usize` | 从目标 `TraitExpr` / `Self` 推导或显式实参 | 编译期类型/值参数，先于普通形参建立依赖 |
| 位置普通形参 | `text: str` | `strat("record")` | 编译期按源序求值；方法体使用须遵循 Splice 规则 |
| 可选命名参数 | `.text: str = "record"` | `strat()` 或 `strat(.text = "custom")` | 未提供时计算缺省值，可依赖前方已声明参数 |
| `implicit` 参数 | `implicit enabled: bool` | `strat(.enabled = true)` | 仍属编译期输入；未供应时按普通调用规则诊断，不默认 `false` |
| `lambda` 回调参数 | `lambda action: comptime fn(bool) -> bool` | `strat(...) do { ... }` 或显式 lambda | 按需在编译期调用；未调用也须检查类型与阶段，禁止泄漏到运行时 |
| 变参收集 | `...flags: Tuple<bool, bool>` | `strat(true, false)` / `strat(.flags = ...)` / `strat(...xs)` | 收集为保留 `Tuple` 范式身份的编译期值 |
| `quote` 参数 | `quote body: ...` | 按 `comptime fn` 的 `quote` 供应规则 | 保持语境与代码片元边界，服务于实现体代码构造 |

#### 产物身份与全套实现检查

策略身份**不会**进入生成物的接口身份。对于同一个目标主体、同一个完整 trait 实例和同一个 phase，使用两种不同策略分别派生得到的实现，如果产生同精度重叠，仍然构成一致性冲突——策略名不能充当绕过重叠检查的命名空间。

派生产物必须先完整通过普通 `impl` 的全套检查，才能登记为实现世界中可依赖的事实。这套检查包括且不限于：
- [包归属与一致性](coherence.md)（孤儿规则与重叠/负实现冲突）；
- [接口声明与契约](declarations.md)（关联项完备性、方法签名、安全边界、纯度、错误行、效应行、前置/后置契约与父接口义务）；
- 执行阶段（phase）匹配与运行时依赖交付计划。

策略绝不能以“代码是编译器生成的”为由跳过任何一项静态检查。

#### 策略自身的前置与后置条件

策略自身的 `where` / `requires` / `ensures` 子句负责检验“本次派生构造是否被允许进行以及构造是否满足预期”。例如：

~~~flurry
trait EnabledFlag {
    fn enabled() -> bool;
}

derive fn enabled_only(allowed: bool) for EnabledFlag
where requires allowed
{
    fn enabled() -> bool { true }
}

struct Enabled {}
derive EnabledFlag.use(enabled_only(true)) for Enabled;
-- enabled_only(false) 在构造阶段即被拒绝，不能发布生成实现。
~~~

策略子句的检查边界遵循三条规则：
1. **检查时机**：在全部策略输入完成供应后，策略的前置条件先于策略体计算执行检查；后置条件在本次构造计算完成时检查。即使策略没有声明普通形参或不含计算语句，也不能省略对其子句条件的检查。
2. **`Self` 绑定与命题路由**：策略条件中的 `Self` 指向本次派生请求的目标主体，因此诸如 `requires Self :- Bound` 这样的类型命题直接依据目标主体的普通类型证据求解；布尔程序条件（如 `requires allowed`）则通过普通 comptime invocation 的契约检查路径验证，绝不能将程序条件错误转交给类型命题求解器 PTC。

下例同时结合了针对 `Self` 的类型命题与针对策略输入的布尔程序条件：

~~~flurry
trait HasCode {
    fn code(*self) -> u32;
}

trait DiagnosticCode {
    fn diag_code(*self) -> u32;
}

derive fn from_code(enable_offset: bool) for DiagnosticCode
where requires Self :- HasCode, requires enable_offset
{
    fn diag_code(*self) -> u32 {
        self.as(HasCode).code() + 100
    }
}

struct Sensor {
    raw: u32,
}

impl HasCode for Sensor {
    fn code(*self) -> u32 { self.raw.* }
}

-- 合法：Sensor :- HasCode 由类型求解器证明，enable_offset == true 由 comptime 契约检查通过。
derive DiagnosticCode.use(from_code(true)) for Sensor;
~~~
3. **不向生成方法泄漏**：策略的前置/后置条件只约束编译期构造过程本身，绝不会自动复制成为每个生成方法的运行时调用前置条件。每个生成方法仍须独立声明并检查属于自己的契约。

### 显式与默认选择

选择派生策略时，显式指定与默认检索遵循严格分离的两条路径：

| 派生形式 | 策略选择规则 | 失败与冲突处理 |
|---|---|---|
| 显式 `.use(strategy)` | 仅选择指明的 `strategy`，检查它对指定完整接口实例、参数实参与目标主体的适用性 | 不适用或参数/契约失败时直接报错，**绝不暗中回退到默认策略** |
| 隐式默认（省略 `.use(...)`） | 在当前合法可见作用域中检索所有带 `^attrs.derivation.default` 的策略，匹配其目标接口表达式与要求 | 必须存在**唯一**适用来源；存在未决的竞争策略时阻塞提交；多个同时适用的默认策略直接报歧义，**不按导入顺序决胜**，也**不将 impl 主体结构精度算法擅自套用为策略优先级** |

为了防止第三方包向外部接口静默注入相互冲突的默认派生策略，**默认策略注册（`^attrs.derivation.default`）必须具备本地定义依据**：
- 对策略声明中 `for` 后给出的完整 trait 表达式，按声明头与显式实参的声明顺序从外到内、从左到右观察；
- 若该 trait 属于当前包定义的本地 trait，可直接注册默认策略；
- 若为外部 trait，则在首次遇到归当前包所有的名义定义身份之前，不得出现自由量化参数。

需要注意的是：
- 默认注册的本地依据检查只决定“该包能否把策略登记为默认策略”，**不替代**具体派生产物的[包归属](coherence.md)检查；
- 显式具名策略不受默认注册的本地归属限制，可以被其他包通过 `.use(strategy)` 显式调用，但调用外部具名策略也绝不会授予产物额外的包实现权限。

### 与类型适配接合

当目标场景涉及“外部 trait + 外部主体类型”而不满足包归属规则时，开发者可以在本地定义名义包装类型（例如 `newtype`），在该本地类型上应用 `derive` 生成实现，再在调用处通过显式接收者视角（`.as(LocalWrapper)`）提供便捷调用。这种适配视角仅作用于显式转换处，绝不会为底层外部类型注册全局规范实现。

#### 派生 `unsafe trait`

当派生目标是 [unsafe trait](declarations.md#实现者承担的不变量) 时，必须在请求头部显式书写 `unsafe derive`（编译期阶段则配合 `comptime`），以明确宣告调用方已审查目标类型的内部表示并承担该接口的全部安全不变量：
- 多目标派生中若包含 `unsafe trait`，每个目标均独立检查 `unsafe` 义务；
- 无论采用显式策略 `.use(...)` 还是默认策略，都同样要求 `unsafe derive`；
- 策略本身在作用域中可用且前置条件通过，**并不自动证明**目标类型的内存表示满足接口不变量（编译器结构性验证的内建派生除外，详见 `Send`/`Sync` 规范）；
- 生成的成员仍必须严格满足接口声明的安全边界（`unsafe fn`）与纯度（`pure fn`）要求。

#### 两相派生与派生修饰符矩阵

`comptime derive` 指示生成目标接口的 comptime phase 实现，普通 `derive` 指示生成 runtime phase 实现。两者复用同一套策略选择、实例化与产物一致性检查管线，只是最终将产物登记到对应 phase 的实现槽位中。下表汇总四类常见 `derive` 头部修饰的语义组合：

| 派生头部 | 生成目标 phase | 允许接口数量 | 登记位置与责任 |
|---|---|---|---|
| `derive T1, T2 for S;` | runtime phase | 1 个或多个（逗号分隔，支持尾逗号） | 按独立规范实现分别检查并登记 |
| `comptime derive T1, T2 for S;` | comptime phase | 1 个或多个 | 登记到 comptime phase 实现槽位 |
| `unsafe derive U for S;` | runtime phase（可叠加 `comptime`） | 1 个或多个（逐项校验 `unsafe` 义务） | 显式承担目标 `unsafe trait` 的不变量责任 |
| `derive:name T for S;` | runtime phase（可叠加 `comptime` / `unsafe`） | **仅允许 1 个** | 登记为具名实现，可用 `.as(name)` 或在同包内用 `impl use` 挂载 |

## 常见示例

### 参数化接口的显式与默认策略

编写策略并不强制依赖反射。下例为一个按 `Symbol` 参数化的接口分别提供显式策略与默认策略：

~~~flurry
trait FormatLabel
where format: Symbol
{
    fn label(*self) -> str;
}

derive fn json_label for FormatLabel<.json> {
    fn label(*self) -> str {
        "json"
    }
}

^attrs.derivation.default
derive fn text_label for FormatLabel<.text> {
    fn label(*self) -> str {
        "text"
    }
}

struct Record {
    id: u32,
}

derive FormatLabel<.json>.use(json_label) for Record;
derive FormatLabel<.text> for Record;

test {
    let record = Record { id: 7 }
    println("{}", record.label<.json>());
    println("{}", record.label<.text>());
}
~~~

输出 `json` 与 `text`。`label` 方法自身没有子句参数；调用处的 `<.json>` / `<.text>` 用于在已确定的参数化接口 `FormatLabel` 上指定 `format` 参数。`FormatLabel<.json>` 与 `FormatLabel<.text>` 是两个不同的完整接口实例，因此在 `Record` 上完全可以共存。

### 携带普通形参的策略

派生器可以将构造所需的编译期配置直接声明为形参：

~~~flurry
derive fn label_from_text(text: str) for FormatLabel<.text> {
    fn label(*self) -> str {
        text
    }
}
~~~

`text` 是策略的编译期输入，而生成的 `label` 仍是普通 runtime 方法，调用 `record.label<.text>()` 时无需再传入 `text`。将上例中 `.text` 的派生请求替换为：

~~~flurry
derive FormatLabel<.text>.use(label_from_text("record")) for Record;
~~~

字符串 `"record"` 在派生展开时交付给策略；生成方法体读取该编译期值时仍遵循正常的跨阶段 Splice 规则，策略参数不赋予绕过跨阶段转换协议的特权。

### 可选命名参数与缺省依赖

策略的可选命名参数（`.name: T = default`）遵循普通函数调用规则：未显式提供时在本次派生中计算缺省表达式，显式提供时跳过缺省计算；排在前面的参数可以参与后面参数的缺省表达式：

~~~flurry
derive fn label_with_default(.text: str = "record") for FormatLabel<.text> {
    fn label(*self) -> str { text }
}

struct DefaultRecord {}
struct CustomRecord {}
derive FormatLabel<.text>.use(label_with_default()) for DefaultRecord;
derive FormatLabel<.text>.use(label_with_default(.text = "custom")) for CustomRecord;
~~~

实参的求值顺序严格按照源码书写顺序执行，不因命名参数与声明顺序不同而重排。重复供参、未知参数名以及实参类型不匹配均按普通调用规则诊断。

### `implicit` 参数输入

`implicit` 修饰不改变策略参数属于编译期输入这一阶段属性。显式供应依然写成 `.name = value`，且前面的 `implicit` 参数可以参与后面参数的缺省值计算：

~~~flurry
trait FeatureFlag {
    fn enabled() -> bool;
}

derive fn configured(implicit enabled: bool, .value: bool = enabled)
for FeatureFlag {
    fn enabled() -> bool { value }
}

struct Feature {}
derive FeatureFlag.use(configured(.enabled = true)) for Feature;
~~~

生成方法对 `value` 的使用仍须满足普通 Splice 协议。显式命名供应始终受支持；未供应的 `implicit` 输入按普通调用系统规则诊断，绝不会把缺失的隐式输入静默降级为默认 `false` 或擅自省略。

### `lambda` 与 post-do 编译期回调

通过 `lambda` 参数标记，派生请求可以使用 `do { ... }` 语法将编译期回调交付给策略。回调在构造实现时按需执行，生成方法只捕获最终计算结果：

~~~flurry
derive fn transformed(value: bool, lambda action: comptime fn(bool) -> bool)
for FeatureFlag {
    let result = action(value);
    fn enabled() -> bool { result }
}

struct Transformed {}
derive FeatureFlag.use(transformed(false) do { not _0 }) for Transformed;
~~~

也可以显式传入匿名函数 `transformed(false, |value| not value)`。回调严格按需执行：未被策略体调用的回调仍须完整通过类型与阶段检查，但不会仅仅因为作为实参被传入就提前执行其主体。多个 `lambda` 参数入口引起的歧义，以及把编译期回调非法泄漏到运行时调用，均按普通 comptime 调用规则拒绝。

### 变参输入与 `Tuple` 收集

策略支持变参输入，将多个位置实参收集为一个完整的值再在编译期解构，生成方法只保留计算后的最终结果：

~~~flurry
trait PairFlags {
    fn enabled() -> bool;
}

derive fn from_flags(...flags: Tuple<bool, bool>) for PairFlags {
    let (enabled, blocked) = flags;
    let allowed = enabled and not blocked;
    fn enabled() -> bool { allowed }
}

struct Feature {}
derive PairFlags.use(from_flags(true, false)) for Feature;
~~~

本例同样支持以具名方式整包供应 `from_flags(.flags = (true, false))`，或使用展开语法 `from_flags(...(true, false))`。收集类型严格保留 `Tuple` 的 normal-form 身份；空收集、末尾固定参数以及扩展调用中的属性包收集，全部遵循[定义、调用与返回](../functions/calls-and-returns.md)的统一规则。

### 多目标匿名派生与 `unsafe derive`

当一个类型需要按同一组约束派生多个接口时，可用单条匿名 `derive` 列表写出；对于 `unsafe trait` 则显式使用 `unsafe derive`：

~~~flurry
unsafe trait StableLayout {
    fn byte_tag() -> u8;
}

^attrs.derivation.default
derive fn default_stable_layout for StableLayout {
    fn byte_tag() -> u8 { 1 }
}

struct PacketHeader {
    version: u8,
    flags: u8,
}

-- 匿名多目标派生，可独立混合默认策略与 .use(...)：
derive FeatureFlag.use(configured(.enabled = true)), PairFlags.use(from_flags(true, false)) for PacketHeader;

-- 派生 unsafe trait 必须显式书写 unsafe derive：
unsafe derive StableLayout for PacketHeader;
~~~

### 拒绝：不同策略产出的重叠实现仍冲突

更换另一个策略名不会为生成的方法创造第二层接口身份，也不绕过一致性重叠检查：

~~~flurry
-- 接续上例的 FormatLabel 与 Record；加入最后一行将产生一致性冲突。
derive fn compact_json_label for FormatLabel<.json> {
    fn label(*self) -> str {
        "compact json"
    }
}

-- 拒绝：Record 已有同一完整接口实例 FormatLabel<.json> 的同精度实现。
derive FormatLabel<.json>.use(compact_json_label) for Record;
~~~

面向序列化的派生复用完全相同的策略入口，例如 `derive Serialize<.json>.use(by_repr) for Student`。策略体可以借助 Flurry 的编译期类型反射合法观察 `Student` 的字段与布局，从而生成编码逻辑，但具体的字段编码格式、协议版本选择与失败错误行仍然严格由 `Serialize` 接口以及 `by_repr` 策略自身的契约规定。

### 借助本地 `newtype` 与 `derive` 适配外部类型

当外部接口 `ExternalShow` 与外部类型 `u32` 在当前包中均无本地归属权时，不能直接 `derive ExternalShow for u32;`；标准做法是在本地声明 `newtype` 承载派生实现，并在使用点通过 `.as(...)` 显式适配：

~~~flurry
-- 假设 ExternalShow 与默认策略来自外部依赖包。
newtype DisplayId = u32;

derive ExternalShow for DisplayId;

fn print_id(raw: u32.as(DisplayId)) {
    println("{}", raw.show());
}
~~~

此处派生产物归属于本地名义类型 `DisplayId` 的定义包，满足包归属检查，且不会向全局所有 `u32` 注入 `ExternalShow` 实现。

### `comptime derive` 生成编译期阶段实现

当目标接口声明了 comptime phase（包括 `pure comptime trait`）时，使用 `comptime derive` 将策略产物登记到 comptime phase：

~~~flurry
pure comptime trait ComptimeTag {
    comptime fn tag_name(self) -> str;
}

^attrs.derivation.default
derive fn fixed_comptime_tag for ComptimeTag {
    comptime fn tag_name(self) -> str {
        "tagged"
    }
}

struct CompileItem {}
comptime derive ComptimeTag for CompileItem;
~~~

生成的 `tag_name` 遵循 comptime 值引用接收者 `self`（不使用 `*self`），并在编译期阶段参与未限定成员查找与契约校验。

### 具名派生 `derive:name` 与包内 `impl use` 挂载

包私有具名派生（不带 `pub` 的 `derive:name`）可以写在辅助子模块中，再于目标类型定义体或定义模块内通过 `impl use` 一次性挂载升级为规范实现（完整规则见[包归属与实现一致性](coherence.md#具名实现的显式挂载impl-use)）：

~~~flurry
mod generated {
    use .FormatLabel;
    use .label_from_text;
    use .ArchiveRecord;

    derive:record_text FormatLabel<.text>.use(label_from_text("record")) for ArchiveRecord;
}

pub struct ArchiveRecord {
    id: u32,
    impl use generated.record_text;
}
~~~

挂载后，`generated.record_text` 退出具名实现表并成为 `ArchiveRecord` 对 `FormatLabel<.text>` 的规范实现，随 `ArchiveRecord` 自动导出，且不再支持通过 `.as(record_text)` 单独选中。

### 更多典型拒绝例

以下五段独立示例分别对应策略前置条件、显式选择不回退、安全边界、具名派生数量与默认策略归属五项硬约束：

~~~flurry
-- 拒绝 1：策略前置条件 `requires allowed` 不成立，在构造阶段直接拒绝。
struct DisabledTarget {}
derive EnabledFlag.use(enabled_only(false)) for DisabledTarget;
~~~

~~~flurry
-- 拒绝 2：显式 .use(...) 指定的策略不适用时直接诊断，绝不暗中回退到默认策略 text_label。
struct BadTarget {}
derive FormatLabel<.text>.use(json_label) for BadTarget;
~~~

~~~flurry
-- 拒绝 3：派生 unsafe trait 时漏写 unsafe derive，即使策略本身合法且可用也必须拒绝。
struct UncheckedHeader { version: u8 }
derive StableLayout for UncheckedHeader;
~~~

~~~flurry
-- 拒绝 4：具名 derive:name 仅对应单个具名实现，禁止一次列出多个接口表达式。
derive:pair_impl FeatureFlag, PairFlags for PacketHeader;
~~~

~~~flurry
-- 拒绝 5：在未拥有 ForeignFmt 归属权的包中，注册默认策略时在本地身份前遇到自由参数 T。
-- package downstream (depends on upstream defining ForeignFmt where A, B)
struct LocalMark {}
^attrs.derivation.default
derive fn bad_default for ForeignFmt<T, LocalMark>
where T
{
    fn fmt(*self) -> str { "bad" }
}
~~~

## 与 Rust / Zig / C / C++ 的关键差异

Rust 通过 `#[derive(...)]` 属性调用过程宏在语法树层面展开生成 `impl` 代码块；Flurry 将具名策略、编译期参数与默认策略选择直接纳入 `derive` 声明的类型与接口表达式模型中，使策略本身具备强类型签名与契约检查。[Rust derive](https://doc.rust-lang.org/reference/attributes/derive.html)

C 没有语言内建派生机制，常通过外部代码生成器或预处理器宏生成样板函数；Zig 通过 `comptime` 反射在泛型结构体或函数中直接构造逻辑；C++ 借助模板、CRTP 或编译期元编程复用实现。在 Flurry 中，所有派生策略生成的产物最终都统一汇入普通 `impl` 的一致性、归属与契约检查管线，不形成另一套平行规则。[C11](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)、[Zig comptime](https://ziglang.org/documentation/master/#comptime)、[C++ constraints](https://eel.is/c++draft/temp.constr)

## 运行时实现设计引导

1. **零生成器运行时残留**：运行时可执行文件只需包含派生最终生成的方法体及其实际依赖，完全不需要保留 deriver 的编译期求值引擎、策略元数据或反射代码。
2. **保留生成方法的真实运行时行为**：生成方法完全可能在运行时分配内存、读写外部环境或触发代数效应与错误行；绝不能因为策略本身在 comptime 执行，就把生成方法体的运行时副作用错误提前执行或在优化中擅自消除。

## 编译器实现引导

派生请求在前端按以下七步流水线展开与校验：

1. **解析接口列表与显式策略**：解析 `derive` 中的接口表达式列表（对 `derive:name` 限制为单个接口）；对带有 `.use(...)` 的项提取显式策略身份与策略实参。
2. **确定主体、阶段与策略来源**：解析目标归一化主体与目标 phase（runtime 或 comptime）；检查 `unsafe derive` 与目标 trait 的匹配性；未指定 `.use(...)` 时在可见默认注册表中检索候选策略。
3. **隔离候选推断与唯一性验证**：为每个默认策略候选建立独立回退点，检查接口匹配与开放要求，验证存在唯一适用策略且无未决竞争者。
4. **实例化并求值策略**：建立包含 `Self`、完整接口实参、策略输入参数以及合法编译期反射能力的求值环境，先校验策略前置条件，再执行策略体构造，最后校验策略后置条件。
5. **保留生成溯源并执行全套 impl 检查**：为生成物附带“源 `derive` 位置 + 策略声明”的溯源元数据，随即送入与手写 `impl` 完全相同的归属、重叠、关联项、方法契约、阶段与依赖交付检查流水线。
6. **原子性登记产物**：仅当整条生成实现全部验证通过后，才将其登记进目标实现世界（或具名实现表）；任何检查失败都不得留下半成品可见实现。
7. **交付下游实例化**：将已验证的生成代码交给后续单态化与代码生成阶段，完整保留其运行时依赖、错误行、效应行与资源清理契约。

### 递归控制、缓存键与诊断溯源

- **递归派生保护**：当结构体的字段派生触发嵌套派生（例如递归类型或嵌套容器）时，展开器必须以 `(目标主体, 策略身份, 参数替换)` 记录在途栈，检测无进展环并施加上限预算，防止无限展开。
- **完备缓存键与精确失效**：派生展开缓存的键必须完整覆盖影响生成产物的全部语义输入；仅以策略名和类型名作为缓存键会混淆不同反射观察或不同接口参数下的产物：

| 缓存键维度 | 变更影响 | 必须失效的原因 |
|---|---|---|
| 策略主体与参数实参 | 修改策略实现逻辑或传入参数 | 直接改变生成方法体与前置/后置条件 |
| 归一化目标主体类型 | 字段增删、变体调整或泛型实参变更 | 改变 `Self` 与生成成员的签名和布局 |
| 实际观察到的反射结构视图 | 字段属性、可见性或布局标注变化 | 依赖反射的策略可能生成不同编码/比较逻辑 |
| 完整接口实参 | 例如 `.json` 变为 `.cbor` | 目标完整 trait 实例与关联项发生变化 |
| 目标 phase | `derive` 与 `comptime derive` 切换 | 产物登记槽位与允许的阶段操作完全不同 |
| 相关实现世界摘要 | 字段类型的依赖实现新增或移除 | 策略内对字段执行的 trait bound 或默认选择可能变化 |

- **三点溯源诊断与去重边界**：派生产物检查失败时，诊断必须同时指向 `derive` 使用点、策略定义处以及失败的具体生成成员。编译器对同一条 `derive` 请求的重复求值可以按请求身份去重，但两条**独立** `derive` 声明产生的重叠实现，绝不能因为生成的源码文本碰巧一模一样就静默合并去重——它们在语义上仍属于冲突实现。
