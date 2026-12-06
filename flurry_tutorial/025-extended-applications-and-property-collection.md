# Flurry 演进手记 (025)：像写 JSON 一样调用函数——扩展调用 fn { k: v } 与匿名结构体属性收集

在 [上一篇 (024)](./024-variadic-tuples-and-direct-supply.md) 中，我们学会了用 `...items: T` 把按位置传入的异构实参收集成一个强类型的**元组（Tuple）**。

但是，随着我们的传感器分析仪功能越来越强大，配置一个采集工作线程或构建一个多层诊断快照时，光靠“位置元组”很快就捉襟见肘了。
想象一下，你想构建一个带嵌套结构的插件配置包：
- 顶层有 `limit: 8u32`、`enabled: true`、`label: "worker"`；
- 里面还嵌套了一层子配置 `nested: keep_properties { value: false }`；
- 甚至有时候，你还想在同一个调用里，既传入一组位置数据 `...inputs()`，又附上几个命名属性 `label: "worker", enabled: true`。

如果只用上一篇的位置元组 `keep_inputs(8u32, true, "worker")`，调用者拿到的结果只能靠按严格顺序解构 `let (limit, enabled, label) = ...` 来读取——一旦字段超过三个，谁还记得第 2 个布尔值是 `enabled` 还是 `auto_retry`？

而如果在传统静态语言（如 Rust、C++ 或 Go）里，你想让每个字段都有名字，你该怎么做？

---

## 一、 `v0`：传统静态语言的“一次性结构体膨胀症”与动态字典的妥协

在传统静态语言里，只要你想传递一组带字段名的数据，你通常面临两种典型的取舍：

- **方案 A（一次性 `struct` 膨胀症）**：哪怕某个配置组合只在两个函数之间传递一次，你也必须先跑到文件顶上，手写一个具名的 `struct WorkerConfig { limit: u32, enabled: bool, label: str }`；如果有嵌套，还得再写一个 `struct NestedConfig { value: bool }`。久而久之，代码库里到处都是 `FooOptions`、`BarParams`、`BazConfig` 这种只用一次的样板结构体定义。
- **方案 B（退化为动态字符串字典 `Map<str, Any>`）**：像写 Python 的 `**kwargs` 一样，把键值对塞进哈希表。结果不仅付出了运行时哈希查找和堆分配的代价，而且拼错了键名（把 `enabled` 写成 `enabeld`）或搞错了值类型，编译器无从静态察觉，全留到线上运行时去崩溃。

让我们看看在 `v0` 中，为了构造和读取一个两层嵌套的配置，我们得写多少样板代码：

```flurry
use std.prelude.*;

-- 为了传一组带名字的嵌套属性，被迫提前定义一堆具名 struct
struct InnerOptionsV0 {
    value: bool,
}

struct WorkerOptionsV0 {
    limit: u32,
    enabled: bool,
    label: str,
    nested: InnerOptionsV0,
}

fn inspect_options(options: WorkerOptionsV0) -> bool {
    -- 读取时倒是可以点出字段名，但前提是你在上面手写了两个 struct 定义！
    options.enabled and not options.nested.value
}

test {
    let opts = WorkerOptionsV0 {
        limit: 8u32,
        enabled: true,
        label: "worker",
        nested: InnerOptionsV0 { value: false },
    }
    println("{}", inspect_options(opts));
}
```

看着上面那两个只为了打包一次参数而存在的 `InnerOptionsV0` 和 `WorkerOptionsV0`，你不禁要问：
> **“位置变参可以把散装的位置输入直接收集成元组 `Tuple<u32, bool, str>`；难道我们不能把花括号里的 `key: value` 属性输入，直接收集成一个保留所有字段名和精确类型的匿名结构体吗？”**

在 Flurry 中，答案不仅是“能”，而且它的语法优雅得就像在写原生 JSON。

---

## 二、 `v1`：扩展调用 `expr { k: v }`、泛型属性收集与编译期 Schema

首先，让我们看 Flurry 语法表（`docs/grammar/syntax` 与 `docs/functions/parameters.md`）中的核心构造——**扩展调用（Extended Application）**：
`extended_application -> expr { (property | extend_arg | expr)* }`，其中 `property` 为 `id: expr`（使用冒号 `:`）。

```text
  普通调用 (Application):           expr ( argument* )
  扩展调用 (Extended Application):  expr { (property | extend_arg | expr)* }
                                            ▲
                                     property 即 `id : expr`（使用冒号 `:`）
```

当被调函数声明了拓展变参 **`...properties: T`** 时，调用处在花括号 `{ ... }` 中书写的各个 `key: value` 属性会被收集为一个**强类型的匿名结构体（Anonymous Struct / Record）**，并作为 `properties` 传入函数体内：

1. **泛型透传收集（`fn keep_properties(...properties: T) -> T where T`）**：
   `keep_properties` 不依赖未知 `T` 的具体字段，把调用处收集到的匿名结构体原样返回；调用处随即获得完整精确的匿名结构体类型，可以直接用点号读取 `config.limit`、`config.enabled`、`config.label`，且各字段完全不必是同一种类型！
2. **具体匿名结构体 Schema（`comptime fn schema` + `MODEL'type`）**：
   如果一个函数需要在**函数体内部**直接读取 `properties.limit`、`properties.enabled`、`properties.label`，该如何给 `...properties` 指定一个确定的记录形状而不必先写具名 `struct`？
   Flurry 官方规范（`docs/functions/parameters.md`）给出了极其简洁的编译期范式：先用 `comptime fn schema(...fields: T) -> T where T { fields }` 构造一个编译期模板常量 `const WORKER_MODEL = schema { ... }`，再通过 **`WORKER_MODEL'type`** 取到它的匿名结构体类型！
   随后函数声明 `fn configure_worker(...properties: WorkerOptions)`，调用方依然可以直接用花括号按**任意字段顺序**传入属性，而函数体内则享有 100% 静态类型检查的字段直接访问！

```text
  属性收集的两种核心形态：

  [形态 1：泛型透传收集]
  keep_properties { limit: 8u32, enabled: true, label: "worker" }
        │
        ▼ 收集为【匿名结构体 (Anonymous Struct)】并返回给调用方
  ┌──────────────────┬───────────────────┬───────────────────┐
  │ .limit : u32 (8) │ .enabled : bool   │ .label : str      │
  └──────────────────┴───────────────────┴───────────────────┘

  [形态 2：具体记录 Schema 入口]
  const WORKER_MODEL = schema { limit: 0u32, enabled: false, label: "" }
  typealias WorkerOptions = WORKER_MODEL'type;
  configure_worker { label: "worker", enabled: true, limit: 8u32 }
        │ (字段书写顺序任意！先按源码顺序求值，再按字段名匹配 WorkerOptions 布局)
        ▼
  函数体内部直接安全读取 properties.limit / properties.enabled / properties.label
```

> **🔍 语法小贴士：分清调用处的 `.id = expr` 与扩展调用里的 `id: expr`（以及省略 `};`）**
> 这两组语法职责分明（详见 `docs/functions/parameters.md`）：
> - **`.id = expr`（点号 + 等号，`named_arg`）**：对函数签名中某个形参（如可选参数 `.limit`、拓展变参 `.properties`）做**显式命名供应**。
> - **`id: expr`（无点号 + 冒号，`property`）**：写在扩展调用 `fn { ... }` 内部，向拓展变参收集器输入一个**名为 `id` 的结构体字段属性**。
> - **以 `}` 结尾省略分号**：`let collected = keep_properties { ... }` 最后一个 token 已经是 `}`，按 Flurry 分隔符规则直接省略末尾分号（不要写成 `};`）。
> 如果手里已经有一个构造好的匿名结构体 `preset`，想将它整体直接传给 `configure_worker(...properties: WorkerOptions)` 而跳过逐项收集，只需使用 **`.properties = preset`**。

下面我们写出 `v1` 完整可运行代码，同时演示泛型属性收集、具体 Schema 属性入口和 `.properties = ...` 整包直接供应：

```flurry
use std.prelude.*;

-- 1. 泛型拓展变参：收集任意异构命名属性为匿名结构体并原样返回
fn keep_properties(...properties: T) -> T
where T
{
    properties
}

-- 2. 用编译期样本 + 'type 视图定义具体匿名结构体 Schema
comptime fn schema(...fields: T) -> T
where T
{
    fields
}

const WORKER_MODEL = schema {
    limit: 0u32,
    enabled: false,
    label: "",
}
typealias WorkerOptions = WORKER_MODEL'type;

-- 以具体记录 Schema 作为属性收集入口，函数体内直接按名访问字段
fn configure_worker(...properties: WorkerOptions) -> u32 {
    println("{} {} {}", properties.limit, properties.enabled, properties.label);
    if properties.enabled {
        properties.limit
    } else {
        0u32
    }
}

test {
    -- A. 泛型属性收集：各字段保留精确类型，调用方直接按名访问
    let config = keep_properties {
        limit: 8u32,
        enabled: true,
        label: "worker",
    }
    let copied_ref = keep_properties(.properties = config);
    println("generic: {} {} {}", copied_ref.limit, copied_ref.enabled, copied_ref.label);

    -- B. 扩展调用具体 Schema：字段按名字对应，书写顺序不必与模型一致！
    let active_limit = configure_worker {
        label: "worker",
        enabled: true,
        limit: 8u32,
    }
    assumes active_limit == 8u32;
    println("active limit: {}", active_limit);

    -- C. 用 `.properties = ...` 直接供应整个已构造的匿名结构体包
    let preset = keep_properties {
        limit: 16u32,
        enabled: true,
        label: "standby",
    }
    let supplied_limit = configure_worker(.properties = preset);
    assumes supplied_limit == 16u32;
    println("supplied limit: {}", supplied_limit);
}
```

运行输出：

```text
generic: 8 true worker
8 true worker
active limit: 8
16 true standby
supplied limit: 16
```

全程无需提前声明一次性具名 `struct`，既享受 JSON 般的轻量调用语法，又享有 100% 静态类型检查。

---

## 三、 `v2`：嵌套匿名结构体解构，以及位置展开 `...expr` 与属性交错

现在，我们进一步考察两个常见的组合场景：

### 1. 嵌套匿名结构体收集与按名模式解构

当配置属性带有多层嵌套结构（如 `nested: keep_properties { value: false }`）时，属性收集产生的匿名结构体可以直接用 **`let { ... } = options;`** 模式匹配一次性拆出嵌套字段（详见 `docs/control-flow/pattern-matching/index.md` §匿名结构体的字段模式）：
- 模式中的字段书写顺序**不必与构造顺序一致**；
- 未关心的其余字段可以直接省略；
- 支持多层嵌套解构，例如 **`let { nested: { value }, enabled } = options;`**。

### 2. 在同一个扩展调用里混用“位置展开 `...expr`”与“命名属性 `k: v`”

假设任务派发函数 `collect` 的签名同时声明了两个变参入口：
- 第一个入口收集位置元组：`...items: Tuple<u32, bool>`
- 第二个入口收集命名属性：`...properties: T`

当调用方写下这样一个交错的扩展调用时：

```text
collect {
    label: make_label(),
    ...inputs(),
    enabled: make_enabled(),
}
```

这里既有 `label: ...` 和 `enabled: ...` 两个属性（用冒号 `:`），中间还夹着一个位置元组展开 `...inputs()`。
编译器的求值与分派流水线如下：

```text
  扩展调用：collect { label: make_label(), ...inputs(), enabled: make_enabled() }
  函数签名：fn collect(...items: Tuple<u32, bool>, ...properties: T) -> Tuple<Tuple<u32, bool>, T>

  [第 1 步：严格按源码从左到右求值所有输入（各求值一次）]
     1. 求值 `make_label()`   ──► 得到 "worker"
     2. 求值 `inputs()`       ──► 得到元组 (7u32, true)
     3. 求值 `make_enabled()` ──► 得到 true
     (核心规则：若其中任一表达式提前返回或报错，后续表达式与被调函数主体均不再执行)
        │
        ▼
  [第 2 步：按各自语法形态分流路由，互不干扰]
     ├──► 命名属性 (`label: ...`, `enabled: ...`)
     │       └──► 送入属性收集器 `...properties` ──► 组成匿名结构体
     │
     └──► 位置展开 (`...inputs()`)
             └──► 送入位置收集器 `...items`      ──► 按元组次序交付 (7u32, true)
```

把“嵌套匿名结构体解构”和“位置展开与属性交错”结合起来，`v2` 完整可运行代码如下：

```flurry
use std.prelude.*;

-- A. 通用属性收集入口（用于构造任意层级嵌套的匿名结构体）
fn build(...properties: T) -> T
where T
{
    properties
}

-- B. 同时接收位置收集 `...items` 与属性收集 `...properties`
fn collect(...items: Tuple<u32, bool>, ...properties: T) -> Tuple<Tuple<u32, bool>, T>
where T
{
    (items, properties)
}

fn make_label() -> str {
    println("1. evaluating label");
    "worker"
}

fn inputs() -> Tuple<u32, bool> {
    println("2. evaluating inputs()");
    (7u32, true)
}

fn make_enabled() -> bool {
    println("3. evaluating enabled");
    true
}

test {
    -- A. 嵌套匿名结构体构造与乱序模式解构
    let options = build {
        enabled: true,
        nested: build { value: false },
    }
    -- 构造时 enabled 在前、nested 在后；解构时把 nested 写在前同样合法！
    let { nested: { value }, enabled } = options;
    let ok = enabled and not value;
    assumes ok;
    println("destructured: enabled={}, value={}", enabled, value);

    -- B. 扩展调用中位置展开 `...inputs()` 与命名属性交错，严格按源码从左到右求值！
    let ((count, ready), props) = collect {
        label: make_label(),
        ...inputs(),
        enabled: make_enabled(),
    }
    assumes count == 7u32 and ready and props.enabled;
    println("collected: count={}, ready={}, label={}, enabled={}",
        count, ready, props.label, props.enabled);
}
```

运行输出清晰展示了求值次序与字段读取结果：

```text
destructured: enabled=true, value=false
1. evaluating label
2. evaluating inputs()
3. evaluating enabled
collected: count=7, ready=true, label=worker, enabled=true
```

### 编译器防呆：调用方拼错属性名或解构未知字段？编译期直接拦截

匿名结构体的静态检查严格程度与具名 `struct` 完全一致：
如果接口期望的记录 Schema 包含 `enabled: bool` 与 `limit: u32`，而调用方手滑把 `enabled` 拼成了 `enabeld`，编译器会在编译期立刻报出记录字段不匹配错误，绝不会把拼写错误留到运行时：

```flurry
comptime fn schema(...fields: T) -> T
where T
{
    fields
}

const MODEL = schema {
    enabled: false,
    limit: 0u32,
}
typealias Config = MODEL'type;

fn check_enabled(...properties: Config) -> bool {
    properties.enabled
}

-- ❌ 编译期直接报错：
-- 调用处传入的属性 `{ enabeld: true, limit: 8u32 }` 与期望记录结构 `Config` 字段不匹配！
fn invalid_property_call() -> bool {
    check_enabled { enabeld: true, limit: 8u32 }
}
```

既有 JSON 般随手书写的表现力，又具备 100% 静态类型检查的保障。

---

## 本篇小结

对比位置变参与拓展变参（属性收集），我们现在拥有了一套完整的结构化参数收集工具箱：

| 特性维度 | 位置收集 (`fn(a, b)`) | 属性收集 (`fn { k1: v1, k2: v2 }`) |
| :--- | :--- | :--- |
| **调用处形态** | 普通调用或展开 `...tuple_expr` | 扩展调用 `{ id: expr, ... }`（结尾为 `}` 时省略分号） |
| **默认收集结果** | **元组（Tuple）**，按位置顺序对齐 | **匿名结构体（Anonymous Struct）**，保留字段名与各自类型 |
| **直接完整供应** | `.items = my_tuple` | `.properties = my_record` |
| **读取与约束方式** | `let (a, b) = items;` | 泛型透传由调用方访问/解构 `let { k2, k1 } = opts;`，或借助编译期 `MODEL'type` Schema 在函数体内直接点号访问 `properties.k1` |
| **混合交错规则** | 在 `fn { label: "x", ...inputs(), enabled: true }` 中，严格按源码顺序求值，再分别路由到位置入口与属性入口 | 位置展开 `...inputs()` 进入位置变参，冒号属性进入属性变参，互不干扰 |

### 下一篇预告

到现在为止，我们已经掌握了五种参数类别中的四种：**锚定参数**、**可选参数（`.id = expr`）**、**位置变参（`...items`）** 和 **拓展变参（`...properties`）**。

只差最后一块拼图了。
在为传感器分析仪编写业务代码时，我们发现了两个新的美学与核心问题：

1. **问题一（上下文传递太啰嗦）**：分析仪的很多算子都需要一个校准偏移量 `bias: u32` 或编译期模式开关 `use_first: bool`。大部分时候我们希望编译器能通过参数 elaboration 协议自动供应这个上下文，只有在少数特殊测试里才用 `.bias = 3` 手动覆盖它。
2. **问题二（回调闭包的小尾巴与命名噪音）**：当我们写一个带回调函数的比较或过滤接口时，比如：
   - `compare_pair(2, 3, |first, second| first < second)` —— 只为了写一个 `<` 号，却要写一遍 `|first, second|` 参数声明。能否直接用占位符写成 **`compare_pair(2, 3, _0 < _1)`**？
   - 当回调函数是一大段多行代码块时，写在圆括号里面 `quote_price(80, |price| { ... })` 会在最后留下一串繁琐的 `})` 小尾巴。能否像原生控制流一样，写在圆括号外面的尾随块里：**`quote_price(80) do |price| { ... }`**？

在下一篇 **《Flurry 演进手记 (026)：上下文自动注入与尾随块——`implicit` 参数、`post do` 与 `tactic lambda`》** 中，我们将揭开参数 Elaboration 的核心机制，让你的高阶函数调用进化得像内置语法一样丝滑。
