# 02. 结构体、枚举、元组与类型别名

**语言：** [English](../../../tutorial/02-structs-enums-and-tuples.md) · 简体中文

Flurry 的日常数据建模由四种互补的构造组成：用于具名记录的 `struct`、用于封闭标签变体的 `enum`、用于轻量位置分组的 `Tuple`，以及用于类型命名与隔离的 `typealias` / `newtype`。每个 `struct`、`enum` 和 `newtype` 都会创建独立的名义类型身份，而 `typealias` 则完全透明。

本章介绍这几种类型的声明、构造与解构方式，以及编译器静态强制执行的求值顺序与封装规则。

## 结构体（`struct`）

`struct` 声明一组以逗号分隔的具名字段，字段可以附带默认初始化表达式（`field: T = expr`）。

```flurry
struct Endpoint {
    host: str,
    port: u16 = 8080u16,
    use_tls: bool = true,
}

fn default_endpoint() -> Endpoint {
    -- 只传入必填字段；`port` 与 `use_tls` 自动采用默认值
    Endpoint { host: "api.example.com" }
}

fn custom_endpoint() -> Endpoint {
    -- 显式传入的属性顺序任意
    Endpoint {
        use_tls: false,
        port: 9000u16,
        host: "localhost",
    }
}
```

### 构造规则：具名字段与按声明顺序求值

Flurry 对每一处 `struct` 构造都执行三条严格规则：

1. **必须写成 `field: expr`。** Flurry 不支持按位置构造，也不支持同名省略（如 `Endpoint { host, port }`）——必须显式写成 `Endpoint { host: host, port: port }`。
2. **每个字段必须有且仅有一个来源。** 遗漏无默认值的必填字段、重复提供同一字段，或写出不存在的字段名，都会触发编译期错误。Flurry 绝不会对缺省字段静默填零。
3. **求值顺序遵循字段声明顺序，而非调用点书写顺序。** 即使 `custom_endpoint` 把 `use_tls` 写在 `host` 前面，编译器依然严格按照 `struct Endpoint` 中的声明顺序（先 `host`、再 `port`、最后 `use_tls`）对字段表达式求值。若调用点显式覆盖了某个带默认值的字段，其默认表达式**完全不会**求值；若使用了默认值，则在每次构造时重新求值。

```flurry
use std.prelude.*;

fn supply_host() -> str {
    println("1: host");
    "localhost"
}

fn default_port() -> u16 {
    println("2: default port");
    8080u16
}

fn supply_tls() -> bool {
    println("3: tls");
    false
}

struct ServerConfig {
    host: str,
    port: u16 = default_port(),
    use_tls: bool = true,
}

test struct_eval_order {
    -- 依次输出 "1: host"、"2: default port"、"3: tls"
    let cfg = ServerConfig {
        use_tls: supply_tls(),
        host: supply_host(),
    }
    let _ = cfg;
}

-- 编译期错误：
-- let missing = ServerConfig {}                              -- 缺少 `host`
-- let dup = ServerConfig { host: "a", host: "b" }           -- 重复提供 `host`
-- let unknown = ServerConfig { host: "a", timeout: 10u32 }  -- 未知字段
```

### 求值顺序与物理内存布局

字段声明顺序决定的是**初始化求值顺序**，而非物理内存布局。对于普通 `struct`，编译器可以自由重排字段顺序并插入对齐填充，以优化缓存局部性与 ABI 效率。当协议报文或硬件寄存器要求严格的声明顺序与无填充存储时，应显式标注 `^attrs.packed.byte`（按字节紧排，`align = 1`）或 `^attrs.packed.bit`（基于 `BitVec` 按位紧排，见第 12 章）。

## 枚举与变体组（`enum`）

`enum` 定义一组封闭的名义变体。普通枚举的变体使用 `snake_case` 命名（与第 04 章中采用 `PascalCase` 的错误枚举变体形成明确区分）。每个叶变体可以是单元变体、位置元组变体或具名结构体变体：

```flurry
enum Command {
    quit,
    sleep(u32),
    resize { width: u32, height: u32 = 480u32 },
}

fn run_command(cmd: Command) -> u32 {
    cmd match {
        .quit => 0u32,
        .sleep(ms) => ms,
        .resize { width: w, height: h } => w * h,
    }
}
```

当周围上下文已经确定了目标 `enum` 类型（例如函数参数、返回类型或显式类型标注）时，可以直接使用点前缀简写（`.quit`、`.sleep(50u32)`）。在没有枚举目标类型的上下文中，`.quit` 会被解析为独立的 `Symbol` 字面量，而非枚举变体。

```flurry
fn demo_enum_shorthand() -> u32 {
    let a = run_command(Command.quit);
    let b = run_command(.sleep(25u32)); -- 由参数类型已知目标为 `Command`
    let c = run_command(.resize { width: 640u32 }); -- 使用默认 height = 480
    a + b + c
}
```

### 变体组（`group.{ ... }`）

相关性强的变体可以通过 `name.{ ... }` 组织成层次化的变体组。变体组不会创建新的类型，但在模式匹配中匹配组名即可一次性覆盖其下全部叶变体：

```flurry
enum Event {
    network.{
        connected,
        received(u32),
        disconnected,
    },
    timer_tick,
}

fn is_network_event(ev: Event) -> bool {
    ev match {
        .network => true,        -- 同时覆盖 connected、received(_)、disconnected
        .timer_tick => false,
    }
}

fn inspect_event(ev: Event) -> str {
    -- `'tag_name` 返回声明时的叶路径（如 "network.connected"、"timer_tick"）
    ev'tag_name
}

-- 编译期错误：变体组既不是值，也不是独立类型
-- let bad_val = Event.network;
-- fn bad_param(e: Event.network) {}
```

注意 `'tag_name` 视图：对任意枚举值取 `'tag_name` 会返回该激活叶变体的声明路径（类型为 `str`），且不会移动枚举携带的载荷。

## 元组与解构

元组按位置组合固定数量的异构值。元组类型写作 `Tuple<T1, T2, ...>`，元组值写作 `(v1, v2, ...)`，单元素元组需要保留尾随逗号 `(v1,)`。

```flurry
fn split_bounds(low: u32, high: u32) -> Tuple<u32, u32> {
    if low <= high {
        (low, high)
    } else {
        (high, low)
    }
}

fn tuple_usage() -> u32 {
    let bounds = split_bounds(20u32, 8u32);
    -- 使用 `let` 解构
    let (min_val, max_val) = bounds;
    -- 对 Copy 元素可通过编译期索引调用 `.get(idx)`
    let first = bounds.get(0usize);
    let single: Tuple<u32> = (first,);
    let (only,) = single;
    (max_val - min_val) + only
}
```

也可以在 `let` / `var` 绑定中直接解构结构体（在模式内部，`{ host }` 是 `{ host: host }` 的简写）：

```flurry
fn extract_endpoint(ep: Endpoint) -> Tuple<str, u16> {
    let { host, port, use_tls: _ } = ep;
    (host, port)
}
```

## `typealias` 与 `newtype`

为已有类型赋予领域名称时，Flurry 明确区分透明别名与名义类型隔离：

| 构造 | 类型身份 | 物理布局 | 继承方法与 Trait？ | 转换方式 |
|---|---|---|---|---|
| `typealias A = T;` | 同一类型（`A == T`） | 与 `T` 完全一致 | 是（它本身就是 `T`） | 无需转换 |
| `newtype N = T;` | 独立类型（`N != T`） | 与 `T` 完全一致 | **否** | 显式 `.as(N)` / `.as(T)` |

当值之间允许自由互换、只需提高可读性时使用 `typealias`；当不同领域概念共享底层表示（例如同样以 `u64` 存储的 `UserId` 与 `OrderId`）却绝不能混用时，使用 `newtype`。

```flurry
typealias ByteCount = usize;
newtype UserId = u64;
newtype OrderId = u64;

fn load_user(id: UserId) -> u64 {
    id.as(u64)
}

fn id_demo() -> u64 {
    let raw: ByteCount = 42usize;     -- 与 usize 完全互通
    let uid = raw.as(u64).as(UserId);
    let oid = 99u64.as(OrderId);
    let _ = oid;

    -- 编译期错误：OrderId 与 UserId 是不同的名义类型
    -- load_user(oid);
    -- 编译期错误：u64 不会隐式转换为 UserId
    -- load_user(42u64);

    load_user(uid)
}
```

### `newtype` 的底层表示可见性

默认情况下，`newtype Name = Underlying;` 将 `.as(Name)` 与 `.as(Underlying)` 转换限制为**仅在定义该类型的模块及其子模块内可见**。这样模块就可以通过公开构造函数强制维护领域不变量：

```flurry
pub newtype Port = u16;

pub fn make_port(raw: u16) -> ?Port {
    return null while raw == 0u16;
    raw.as(Port)
}

pub fn port_value(port: Port) -> u16 {
    port.as(u16)
}

-- 若需允许跨模块直接 `.as(...)` 转换，可显式标注 `= pub Underlying`：
pub newtype Milliseconds = pub u64;
```

即使写为 `= pub u64`，`Milliseconds` 仍然是独立于 `u64` 的名义类型，不会自动继承 `u64` 的算术方法或 trait。凡是希望 `newtype` 具备的方法与 trait，都需要在该 `newtype` 上显式声明或派生。

## 本章要点

- `struct` 字面量必须写全 `field: expr`，禁止缺漏、重复或未知字段，按**字段声明顺序**求值；除非标注 `^attrs.packed.*`，否则物理内存布局由编译器决定。
- 普通 `enum` 变体采用 `snake_case`，支持单元/元组/结构体载荷与 `group.{ ... }` 分层匹配，且在目标类型已知时支持 `.variant` 简写。
- `Tuple<T1, T2, ...>` 按位置组合异构值，可通过 `let (a, b) = pair;` 简洁解构。
- `typealias` 是透明别名（`A == T`）；`newtype` 创建零开销的独立名义类型，其 `.as(...)` 表示转换默认仅模块内可见（可通过 `= pub T` 公开）。

---

**上一章：** [01. 值、绑定与表达式规则](01-values-bindings-and-expressions.md) · **目录：** [教程首页](README.md) · **下一章：** [03. 控制流、后缀匹配与跳转守卫](03-control-flow-and-pattern-matching.md)

**权威参考：** [结构体](../docs/type/user-defined-types/structs.md) · [枚举](../docs/type/user-defined-types/enums.md) · [Newtype 与 Typealias](../docs/type/user-defined-types/newtype-and-typealias.md) · [模式匹配](../docs/control-flow/pattern-matching/index.md)
