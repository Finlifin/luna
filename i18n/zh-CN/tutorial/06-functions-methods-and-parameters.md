# 06. 函数、方法与参数协议

**语言：** [English](../../../tutorial/06-functions-methods-and-parameters.md) · 简体中文

Flurry 的函数机制将确定性的从左到右调用求值顺序与一套表达力强的参数协议结合在一起，覆盖固有方法的 `self` / `*self` 接收者、自动接收者适配、带默认值的可选具名参数（`.name = default`）、扩展属性调用（`f { k: v }`）以及带类型的变参（`...args`）。

本章介绍函数签名、调用求值顺序、方法接收者以及各类参数在日常代码中的使用方式。

## 函数声明与确定性求值顺序

函数必须显式标注参数类型与返回类型（省略 `-> R` 表示返回 `void`）。简短的单表达式函数可以使用 `= expr;` 表达式体替代 `{ ... }` 代码块：

```flurry
fn decode_u16_be(high: u8, low: u8) -> u16 =
    (high.as(u16) << 8u32) + low.as(u16);

fn clamp_u32(value: u32, lo: u32, hi: u32) -> u32 {
    return lo while value < lo;
    return hi while value > hi;
    value
}
```

每次运行时函数调用都严格遵循固定的确定性求值顺序：

1. **先求值被调对象 / 接收者。**
2. **显式实参按源码从左到右顺序各求值一次**——即使具名实参的书写顺序与参数声明顺序不同，也即使某些参数在函数体内未被使用。
3. **被省略的可选参数默认值**在全部显式实参求值完毕后，按**参数声明依赖顺序**依次求值。

```flurry
use std.prelude.*;

fn trace(val: u32) -> u32 {
    println("eval {}", val);
    val
}

fn show(.left: u32 = 0u32, .right: u32 = 0u32) {
    println("left={} right={}", left, right);
}

test call_eval_order {
    -- 依次输出："eval 2"、"eval 1"、"left=1 right=2"
    show(.right = trace(2u32), .left = trace(1u32));
}
```

如果任意实参经由 `?`、`!` 或 `return` 提前退出，后续实参与被调函数体都不会执行，同时前面已经求值获得的资源会按逆序干净地清理。

## 固有 `impl` 块与接收者（`self` 与 `*self`）

方法定义在固有 `impl` 块（或 `struct` 体内），其首个参数要么是按值接收者 `self`，要么是指针接收者 `*self`。不带接收者的方法是关联函数，直接通过类型名调用（如 `Counter.new(0u32)`）。

```flurry
struct Counter {
    value: u32,
    step: u32 = 1u32,
}

impl Counter {
    pub fn new(start: u32) -> Self {
        Counter { value: start }
    }

    -- 指针接收者 `*self`：原地读写，不移动接收者
    pub fn increment(*self) {
        self.value.* += self.step.*;
    }

    pub fn current(*self) -> u32 {
        -- 目标引导的 Copy 读取：`self.value` 为 `*u32`，返回类型为 `u32`（Copy）
        self.value
    }

    -- 值接收者 `self`：消费仿射值（或复制 Copy 值）
    pub fn into_value(self) -> u32 {
        self.value
    }
}

-- 编译期错误：非法的接收者写法
-- fn bad1(self.ref) {}       -- 应写为 `*self`
-- fn bad2(self: *Self) {}    -- 应写为 `*self`
```

通过 `*self` 访问字段时，请牢记三条规则：

- 由于 `self` 的类型是 `*Counter`，**`self.value` 本身就已经是 `*u32`**（不要写成 `self.value.ref`）。
- 原地修改（`self.value.* += 1u32`）或在没有明确 `Copy` 目标类型的地方（`let p = self.value;` 会保留 `*u32` 类型）时，显式使用 `self.value.*` 解引用。
- 当上下文给出了明确的 `Copy` 目标类型（例如 `let n: u32 = self.value;` 或从 `-> u32` 返回 `self.value`）时，Flurry 会自动插入一次目标引导的指针读取。目标引导读取**绝不会**把非 `Copy` 字段从指针背后移走。

## 接收者适配

调用 `receiver.method(...)` 时，通常不需要手写 `.ref` 或 `.*`。Flurry 按确定性顺序自动适配接收者：

1. 从接收者的当前形态出发（若使用了显式 `.as(View)` 视图，则由外向内查找）。
2. 沿内置指针解引用（`.*`）和唯一 `Deref` 路径由浅入深查找。
3. 一旦唯一选定目标方法，若该方法需要 `*self`，自动在末尾补上一次 `.ref`（若当前已是 `*Self` 指针，则直接复用而不发生拷贝）。

```flurry
fn demo_receiver_adaptation() -> u32 {
    let counter = Counter.new(10u32);
    counter.increment();                -- 为 `*self` 自动取 `counter.ref`

    let ptr: *Counter = counter.ref;
    let ptr2: **Counter = ptr.ref;
    ptr2.increment();                   -- 自动解引用 `**Counter` -> `*Counter`

    counter.into_value()                -- 返回 12
}
```

接收者适配的关键边界：

- 接收者表达式始终只求值**一次**。
- 为方法调用取得 `*self` **不会**在后续实参求值期间冻结接收者；内存契约检查在全部实参求值完毕、进入方法前验证最终状态。
- 两个 trait 提供同名方法时，编译器**绝不会**依靠接收者深度（`self` 与 `*self`）来暗中消歧，必须显式写 `x.as(TraitName).method()`。

## 可选具名参数（`.name = default`）

可选参数以点号 `.` 开头，且在声明时**必须**提供默认表达式。调用方可以省略该参数（运行默认值），也可以通过 `.name = expr` 按名称显式覆盖：

```flurry
fn connect(
    host: str,
    .port: u16 = 443u16,
    .retries: u32 = 3u32,
    .timeout_ms: u32 = retries * 1000u32,
) -> Tuple<str, u16, u32> {
    (host, port, timeout_ms)
}

fn demo_optionals() {
    let a = connect("example.com");                         -- port=443, retries=3, timeout=3000
    let b = connect("example.com", .retries = 5u32);        -- timeout=5000（读取到覆盖后的 retries）
    let c = connect("example.com", .port = 8443u16, .timeout_ms = 500u32);
    let _ = (a, b, c);
}
```

可选参数与默认值遵循四条规则：

1. **锚定参数只能按位置传递。** 不能把普通参数 `host` 写成 `.host = "..."`；反过来，也不能省略名称、按位置给可选参数 `.port` 传值。
2. **默认值在函数定义作用域中解析**，可以引用同一签名中**更早声明**的参数（不能引用自身或后续参数）。
3. **默认值仅在被省略时运行**，且每次调用都会重新求值。
4. **运行时默认值必须通过 P3 稳定观测与有限终止检查：** 它们可以读取先前的参数与稳定内存，但不能修改外部状态、执行 I/O 或进入无终止证明的循环。调用方显式传入的覆盖值（如 `.timeout_ms = compute_with_io()`）不受 P3 限制。

```flurry
-- 编译期错误：
-- connect(.host = "example.com");                    -- `host` 是锚定参数，不是可选参数
-- connect("example.com", .port = 80u16, .port = 443u16); -- 重复的具名参数
-- connect("example.com", .unknown = 1u32);           -- 未知参数名
-- let f = |x: u32, .y: u32 = 1u32| x + y;            -- Lambda 仅接受锚定参数
```

## 变参参数与扩展属性调用（`f { k: v }`）

Flurry 使用 `...name: T` 支持两种变参参数形态：

- **位置变参（`...items: T`）：** 将零个或多个位置实参收集为一个带类型的聚合值（默认为 `Tuple`，也可以是任意实现 `VariadicCollector` 的类型）。
- **扩展属性变参（`...props: T`）：** 将扩展花括号调用 `callee { k: v, ... }` 中的 `key: value` 属性收集为匿名记录（或自定义 `ExtendedVariadicCollector`）。

两种形式都支持经由 `.name = value` **直接整包传入**（绕过逐项收集且不额外套壳），以及使用 `...tuple_expr` 将元组**展开**为位置实参：

```flurry
fn sum_pair(...items: Tuple<u32, u32>) -> u32 {
    let (a, b) = items;
    a + b
}

fn accept_config(...cfg: T) -> T
where T
{
    cfg
}

fn demo_variadics() -> u32 {
    let s1 = sum_pair(10u32, 20u32);              -- 按位置收集
    let pair = (10u32, 20u32);
    let s2 = sum_pair(...pair);                   -- 展开元组到位置槽位
    let s3 = sum_pair(.items = pair);             -- 直接整包供给（不二次包装）

    -- 扩展花括号调用收集 `key: value` 属性
    let cfg = accept_config { retries: 3u32, dry_run: false }
    let cfg_copy = accept_config(.cfg = cfg);     -- 直接整包供给记录
    s1 + s2 + s3 + cfg_copy.retries
}
```

清晰区分调用点的四种语法记号：

| 调用点语法 | 含义 |
|---|---|
| `expr` | 位置实参（绑定下一个锚定参数或送入位置变参） |
| `.name = expr` | 为 `optional`、`implicit` 或整个 `...variadic` 槽位直接具名供值 |
| `{ ... }` 内的 `key: expr` | 送入扩展变参收集的属性项（或 `struct` 字面量字段） |
| `...expr` | 将元组展开为多个位置实参 |

对同一个变参槽位同时混用整包 `.items = ...` 和额外的位置实参属于编译期错误。

## 本章要点

- 调用求值顺序始终确定：先求值被调对象 / 接收者，再按源码从左到右求值显式实参，最后按声明依赖顺序求值被省略的默认值。
- 固有方法接收者只能是 `self`（按值）或 `*self`（按指针）；在 `*self` 上，`self.field` 本身已是 `*FieldType`，在明确 `Copy` 目标处自动触发目标引导读取。
- 接收者适配只对接收者求值一次，自动解引用并在需要 `*self` 时追加末尾 `.ref`。
- 可选参数在声明侧写 `.name: T = default`、调用侧写 `.name = val`；运行时默认值必须满足 P3 稳定且有限终止。
- 位置变参（`...items`）、展开（`...tuple`）、整包供给（`.items = pack`）与扩展属性调用（`f { k: v }`）共享统一参数协议；Lambda 仅支持锚定参数。

---

**上一章：** [05. 数组、切片、动态数组与文本](05-slices-arrays-vectors-and-strings.md) · **目录：** [教程首页](README.md) · **下一章：** [07. 模块组织、可见性与内置测试](07-modules-packages-and-tests.md)

**权威参考：** [定义、调用与返回](../docs/functions/calls-and-returns.md) · [参数与默认值](../docs/functions/parameters.md) · [接收者适配](../docs/type/receiver-adaptation.md)
