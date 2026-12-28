# enum

**语言：** [English](../../../../../docs/type/user-defined-types/enums.md) · 简体中文

## Intro

`enum`（枚举）用于描述一个**封闭的变体集合**：在任意时刻，一个枚举值必然精确属于该集合中的某一个叶变体。变体既可以是无载荷的纯标识，也可以携带位置载荷（元组变体）或命名字段（结构体变体）。

与许多语言只提供“编译器自动分配的隐藏 tag”不同，Flurry 的 `enum` 支持**双重判别机制**：变体既可以依靠编译器管理的常规 tag 区分，也可以直接依靠显式声明的**编码值或位模式约束**区分。这种能力让 `enum` 既能优雅地表达高层业务协议与状态机（如绘图消息、网络事件），又能零额外开销地直接映射底层硬件指令编码、网络报文头与紧凑哨兵索引。因此，阅读或优化 Flurry 代码时，**绝不要假定每一个 `enum` 都会在内存里额外存放一个独立的 tag 字段**。

> **命名约定**：普通 `enum` 的变体遵循 `snake_case`（如 `quit`、`move_to`）；作为错误行标签使用的错误 `enum` 则遵循 `PascalCase` 且类型名以 `Err` 结尾（如 `enum IoErr { UnexpectedEof, }`）。

## 语法

以下是 `enum` 声明及其六种变体产生式的核心语法：

~~~text
enum_def -> enum id clauses? { (configuration | enum_variant | definition | statement)* }
enum_variant -> id
    | id(expr*)
    | id { struct_field* }
    | id: pattern
    | id = expr
    | id.{ enum_variant* }
~~~

六种变体形态的语法与用途对照如下：

| 变体语法 | 形态名称 | 说明与边界 |
|---|---|---|
| `id` | 无载荷单元变体 | 不携带任何载荷字段 |
| `id(expr*)` | 位置载荷元组变体 | 圆括号仅用于声明位置载荷类型列表 |
| `id { struct_field* }` | 命名字段结构体变体 | 大括号用于声明具名字段及可选默认值 |
| `id: pattern` | 模式编码变体 | 按位模式、区间或常量模式约束底层编码，并依三路规则决定载荷形态 |
| `id = expr` | 显式表达式编码变体 | 将该变体直接绑定到一个受支持的编译期常量编码值 |
| `id.{ enum_variant* }` | 变体分组 | 树状组织多个子变体并支持整组模式匹配，不引入独立类型 |

**属性配置规范**：`id: pattern` 与 `id = expr` 是语义截然不同的两种变体声明形式。控制底层表示的官方布局属性——包括 `base_type`、`width`、`discrete_tag`、`dst`——一律通过[属性系统](../../comptime/attribute.md)的 `^attrs.layout.*` 前缀接口声明（详见[官方属性键集中规范](../../comptime/official-attribute-keys.md)），不再使用定义体内部的 `.id expr` configuration 旧写法。

## 正式定义

### 1. 封闭变体集合与分组规则

- **封闭性**：一个 `enum` 的全部叶变体在声明处完全封闭确定；模式匹配是否穷尽依据这组叶变体（或底层合法编码域）判定。
- **判别依据**：普通无编码约束变体由编译器分配 tag 区分；指定了 `pattern` 或 `= expr` 的变体则严格按作者声明的编码约束区分。
- **分组语义**：变体分组 `group.{ ... }` 支持使用 `.group` 对整组执行模式匹配，其准确语义是覆盖该分组子树下的全部叶变体。**分组名称本身不构成独立的类型身份**，也不能被当作值直接构造。
- **表达式变体的合法值域**：`id = expr` 仅接纳当前底层表示机制明确支持的编码值域（例如兼容 `base_type` 的定宽整数或 `Symbol`）。绝不能仅因语法槽写作 `expr` 就认为任意 `comptime` 值都能被编码为 `enum` 变体。

### 2. 模式表示与三路变体规则

`id: pattern` 变体中的模式直接作用于该 `enum` 的 `base_type` 表示域：

- **位模式主语豁免**：在 `enum` 的表示声明中，`u8`、`u16`、`u32`、`u64`、`usize`、`u128` 以及无符号 `ArbitrarySizedInteger` 均可直接作为位模式变体的 `base_type` 主语；而在普通表达式中对整数值执行位模式匹配时，仍须按照[位向量模式](../../control-flow/pattern-matching/bitvec.md)要求显式通过 `'bitvec` 取得位视图。
- **统一三路规则**：每一个模式变体 `id: pattern` 的构造方式、载荷类型与匹配形态，完全由该模式所描述的**编码值集合基数**与**命名绑定集合**在静态上唯一决定：

| 规则分支 | 静态条件 | 产生的变体形态 | 构造与匹配示例 | 合法性校验规则 |
|---|---|---|---|---|
| 1. 单值且无绑定 | 模式静态精确对应唯一编码值，且不产生任何命名绑定（如 `invalid: 0xFFFF`、`empty: 0`、`ready: .wire_ready`、`zero: 0b0000_0000`） | **单元变体**（unit variant） | `E.invalid` / `.invalid` | 唯一固定编码，无外部实参 |
| 2. 多值且无绑定 | 模式覆盖多个合法编码值，且不产生任何命名绑定（如 `at: 0..0xFFFF`、`even: 0bxxxxxxx0`、`at: 0b0 (_: BitVec<7>)`、`any: _`） | **单位置载荷元组变体**（载荷类型为 `base_type`；未指定 `base_type` 时为对应位宽的 `BitVec<W>`） | `E.at(v)` / `.at(v)` | 构造时校验实参落入该变体的合法编码域：comptime 阶段静态拒绝非法值，runtime 阶段越界触发 trap；需要受检安全转换时使用 `E.try_from(raw) -> ?E` |
| 3. 产生绑定 | 模式显式产生一个或多个命名绑定——无论来自外层 `as` 绑定（如 `at: (0..0xFFFF) as index`、`low: 0b0001xxxx as raw`）还是位模式中的命名位段（如 `data: 0xA (payload: BitVec<4>)`） | **命名字段结构体变体**（字段名与类型与绑定一一对应） | `E.data { payload: 5 }` / `.data { payload }` | 字段或外层 `as` 值必须满足各段位宽与固定位／区间约束 |

- **`discrete_tag` 的约束**：标注 `^attrs.layout.discrete_tag` 表明判别信息完全由作者书写的模式或常量编码承担，各变体之间必须依赖编码约束本身的互斥性来区分。编译器**严禁**私自再附加一个未声明的额外 tag 字段来掩盖变体之间的编码冲突。
- **`width` 约束整个表示**：`^attrs.layout.width(W)` 约束的是**整个 `enum` 的物理位宽（包含载荷在内）**，绝不能将其误解为只限制判别 tag 字段的宽度。当同时设置了 `^attrs.layout.base_type(T)` 时，以 `base_type` 的表示约束为准，两者不得冲突。

下表汇总了官方布局属性在不同 `enum` 表示模式下的合法组合边界：

| `enum` 表示类别 | `^attrs.layout.base_type(...)` | `^attrs.layout.width(W)` | `^attrs.layout.discrete_tag` | 载荷支持与关键限制 |
|---|---|---|---|---|
| 常规代数 `enum` | 省略 | 省略 | 省略 | 支持任意单元、元组、结构体载荷与变体分组；编译器管理判别 tag 与 niche 优化 |
| 定宽整数／位模式 `enum` | 合法无符号整数（`u8`..`u128`、`usize`、无符号 `ArbitrarySizedInteger`） | 可选（若指定须与 `base_type` 位宽一致） | 推荐／要求（判别由模式承担，禁止附加隐式 tag） | 载荷由三路模式变体规则静态决定，总宽涵盖固定位与载荷位 |
| 无 `base_type` 的纯位模式 `enum` | 省略 | 指定总位宽 `W` | 适用 | 多值无绑定模式载荷类型为 `BitVec<W>`；总宽严格为 `W` |
| `Symbol` 编码 `enum` | **必须**为 `^attrs.layout.base_type(Symbol)` | **禁止**指定 | **必须**显式指定 | 禁止携带载荷；每个叶变体提供可求值 `Symbol` 表达式或单常量 `Symbol` 模式，支持分组 |

### 3. 互斥性、覆盖性与合法编码域

在带编码约束的 `enum` 中，必须把两个不同的验证问题严格分开：

1. **互斥性检查（Disjointness）**：判断任意两个不同叶变体的编码模式，是否可能在 `base_type` 的合法编码域内同时接纳同一个编码值。若存在重叠，则定义非法并报错。
2. **覆盖性检查（Exhaustiveness / Coverage）**：判断 `base_type` 的合法编码域中，是否存在不属于任何叶变体的“空洞编码”。未覆盖全部 `base_type` 编码通常是合法的（例如仅编码部分合法操作码或稀疏 `Symbol`），但这意味着不能将任意原始 `base_type` 值无检查地当作该 `enum`。
3. **带 guard 模式的不对称性**：若模式附带额外条件 guard，纯位掩码互斥仍足以证明完整模式互斥；但纯位掩码兼容不等于带 guard 的完整模式必然相交。
4. **不授予越界访问权限**：编码表示规则只定义如何编码、判别与解码各变体，绝不授予任意混合布局、跨变体强行读取共享位，或绕过变体自身契约自动构造载荷的许可。

## 常见示例

### 示例 1：从载荷补全类型参数并保留值索引

泛型 `enum` 可以同时包含类型参数和编译期值索引参数。当上下文已经固定部分参数时，变体构造能够结合载荷类型补全剩余参数：

~~~flurry
enum Choice where T, enabled: bool {
    none,
    some(T),
}

fn keep(value: Choice<T, true>) -> Choice<T, true> where T {
    value
}

fn run() -> bool {
    let stored = keep(.some(true));
    let .some(value) = stored else { return false; }
    value
}
~~~

在 `keep(.some(true))` 中：
- 目标参数上下文 `Choice<T, true>` 已经把值索引 `enabled` 固定为 `true`；
- 变体载荷 `.some(true)` 的类型 `bool` 进一步确定 `T = bool`；
- 因此 `stored` 的类型精确确定为 `Choice<bool, true>`，无需调用方重复标注。类型推断严格区分 `Type` 参数与值索引参数，绝不会把 `Choice<bool, false>` 误当作同一类型。

位置载荷的展开包以及命名载荷的默认值沿用完全一致的推导次序：先保留目标上下文中已知的输入，再从载荷类型收集剩余证据，最后校验完整参数域与变体字段。更进一步，值索引本身也可以由载荷的**类型身份**推导出来：

~~~flurry
struct Flag where enabled: bool {}
enum Wrapped where flag: bool { item(Flag<flag>) }

fn read(value: Wrapped<flag>) -> bool where flag: bool { flag }

fn run() -> bool {
    read(.item(Flag<true>{})) and not read(.item(Flag<false>{}))
}
~~~

这里的推导完全基于 `Flag<true>` 与 `Flag<false>` 的静态类型身份，绝不读取任何运行时载荷值；经由计算得到的参数包展开同样能提供此类类型证据。边界约束同样清晰：
- 既无目标上下文又无载荷类型证据支撑的值索引，编译器绝不猜测；
- 若同一值索引从多个载荷字段推导出冲突值，拒绝构造；
- 结构体变体的字段默认值只能引用已经确定的输入。

### 示例 2：无载荷、位置载荷与命名字段载荷

下面用一个小型绘图消息协议展示普通 `enum` 的三种常规变体形态及上下文 `Symbol` 变体简写：

~~~flurry
enum Message {
    quit,
    repeat(u32),
    move_to { x: i32, y: i32 },
}

fn dispatch(message: Message) {
    message match {
        .quit => println("quit"),
        .repeat(count) => println("repeat {} times", count),
        .move_to { x: x, y: y } => println("move to ({}, {})", x, y),
    }
}

test {
    dispatch(Message.quit);
    dispatch(Message.repeat(3));
    dispatch(Message.move_to { y: 20, x: 10 });
    dispatch(.quit);
}
~~~

运行测试输出：

~~~text
quit
repeat 3 times
move to (10, 20)
quit
~~~

要点说明：
- `repeat` 按位置构造与解构；`move_to` 按字段名对应，构造时写成 `{ y: 20, x: 10 }` 不会交换坐标；
- `dispatch(.quit)` 之所以合法，是因为函数签名已经为该参数提供了明确的 `Message` 目标上下文；脱离目标上下文的任意裸 `Symbol` 并不自动具有某个 `enum` 类型。

当变体身份本身已经嵌入底层比特流中时，可以使用定宽位模式变体——完整的 RISC-V `ADD`/`SUB` 指令声明、原始指令字解码与寄存器载荷提取见[固定位宽 enum 教学](fixed-width-enum-example.md)。

### 示例 3：显式编码值与位模式共用表示

在同一个固定宽度表示中，既可以使用 `= expr` 指定精确编码，也可以使用 `: pattern` 划分带载荷的位段：

~~~flurry
^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
enum Packet {
    empty = 0,
    data: 0xA (payload: BitVec<4>),
}

fn encode(packet: Packet) -> u8 {
    (packet'bitvec).as(u8)
}

fn example() -> bool {
    encode(Packet.empty) == 0
        and encode(Packet.data { payload: 5 }) == 0xa5
}
~~~

编码检查严格拦截两类非法声明：
- **越域编码拒绝**：`empty = 256` 超出 `base_type(u8)` 的合法值域，静态拒绝；
- **编码重叠拒绝**：`empty = 0xa5` 落入 `data` 变体（高四位 `0xA`）接纳的编码空间，互斥性检查失败，静态拒绝。

此外，无载荷的表达式变体依然通过变体名构造和匹配，**不会**隐式授予任意 `u8` 整数直接转换为 `Packet` 的能力；两个不同 `enum` 即使恰好声明了相同的底层编码，也依然是两个完全独立的名义类型。

### 示例 4：零额外 Tag 的紧凑哨兵索引（三路规则应用）

借助三路模式变体规则，可以直接用 `u16` 精确构造无额外 tag 字节的 2 字节哨兵索引：

~~~flurry
^attrs.layout.base_type(u16)
^attrs.layout.width(16)
enum SlotId {
    invalid: 0xFFFF,
    at: 0..0xFFFF,
}

fn slot_or_default(id: SlotId) -> u16 {
    id match {
        .invalid => 0u16,
        .at(index) => index,
    }
}

test {
    assumes Type.size_of(SlotId) == 2usize;
    assumes slot_or_default(SlotId.invalid) == 0u16;
    assumes slot_or_default(SlotId.at(42u16)) == 42u16;
}
~~~

这里 `SlotId.invalid` 是单值无绑定模式，自动成为单元变体；`SlotId.at` 是多值无绑定模式，自动成为载荷类型为 `u16` 的单位置元组变体。整个 `SlotId` 的大小精确等于 2 字节。若试图构造 `SlotId.at(0xFFFFu16)`，在 `comptime` 下被静态拒绝，在 `runtime` 下越界触发 trap；需要处理潜在越界原始值时应调用受检入口 `SlotId.try_from(raw) -> ?SlotId`。

再把外层 `as` 绑定与命名位段放在同一个定宽枚举中，对比三路规则的第三分支（结构体变体）：

~~~flurry
^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
enum FrameByte {
    sync: 0x00,                            -- 规则 1：单值无绑定 -> 单元变体
    low_ctrl: (0x01..0x10) as code,        -- 规则 3：外层 as 绑定 -> 结构体变体 { code: u8 }
    data: 0b10 (channel: u2) (val: u4),    -- 规则 3：命名位段 -> 结构体变体 { channel: u2, val: u4 }
    reserved: 0b11 (_: BitVec<6>),         -- 规则 2：多值无绑定 -> 单位置元组变体 (u8)
}

fn inspect_frame(frame: FrameByte) -> u8 {
    frame match {
        .sync => 0u8,
        .low_ctrl { code: code } => code,
        .data { channel: _, val: val } => val.as(u8),
        .reserved(raw) => raw,
    }
}
~~~

以下三类违规定义均在静态检查阶段被拒绝（拒绝例）：

~~~flurry
-- 拒绝 1：常量编码 256 超出 base_type(u8) 合法值域
^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
enum OutOfRangePacket {
    empty = 256,
}

-- 拒绝 2：常量编码 0xa5 与 data 变体（高四位 0xA）重叠，互斥性检查失败
^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
enum OverlappingPacket {
    empty = 0xa5,
    data: 0xA (payload: BitVec<4>),
}

-- 拒绝 3：Symbol 编码域禁止搭配 width(...) 或携带载荷
^attrs.layout.base_type(Symbol)
^attrs.layout.width(8)
^attrs.layout.discrete_tag
enum InvalidSymbolEnum {
    ready = .wire_ready,
}
~~~

### 示例 5：`Symbol` 独立编码域

`Symbol` 也可以作为 `enum` 的离散编码底层域：

~~~flurry
comptime fn ready_code() -> Symbol { .wire_ready }

^attrs.layout.base_type(Symbol)
^attrs.layout.discrete_tag
enum WireMessage {
    ready = ready_code(),
    waiting: .wire_waiting,
    closed = .wire_closed,
}

fn is_ready(message: WireMessage) -> bool {
    message match {
        .ready => true,
        _ => false,
    }
}
~~~

使用 `Symbol` 编码域必须遵守以下完整契约：
1. **必需属性**：必须显式同时标注 `^attrs.layout.base_type(Symbol)` 与 `^attrs.layout.discrete_tag`；
2. **允许形式**：每个叶变体提供可求值的 `comptime` `Symbol` 表达式或单个常量 `Symbol` 模式，支持变体分组；
3. **禁止搭配**：`Symbol` 表示没有隐含整数位宽，**禁止**同时指定 `^attrs.layout.width(...)`，也**不能**携带载荷；
4. **名义与互斥保护**：`WireMessage.ready` 的底层编码是 `.wire_ready`，但其类型仍是 `WireMessage`（另一套使用相同编码的 `enum` 依然是不同名义类型）。各变体编码必须两两互斥，重复时诊断报告冲突的两个变体名及冲突的 `Symbol`。有限个变体不覆盖所有 `Symbol`，未列出的符号不属于合法编码域；
5. **IR 保留与验证**：该表示映射表随 FCU/IIR 完整保留并在执行入口校验，底层编码与判别接口共用同一张表；runtime `Symbol` 的独立存储不替代 `enum` 的合法编码接纳检查。

### 示例 6：`'tag_name` 视图、分组构造与整组匹配

内置视图 `'tag_name` 取得当前叶变体的声明路径名称并返回 `str`——例如 `WireMessage.ready'tag_name` 得到 `"ready"`，而**不会**返回其底层编码 `"wire_ready"`。对于分组内的叶变体，`'tag_name` 完整保留点分隔分组路径：

~~~flurry
enum Status where T {
    network.{ready(T)},
    closed,
}

fn describe(value: Status<bool>) -> str {
    value'tag_name
}

test {
    assumes describe(Status<bool>.network.ready(true)) == "network.ready";
    assumes describe(Status<bool>.closed) == "closed";
}
~~~

关于 `'tag_name` 与阶段边界的细则如下表所示：

| 操作情境 | `'tag_name` 行为 | 资源与求值不变量 |
|---|---|---|
| 读取已有局部或结构体字段 | 返回该叶变体的声明路径 `str`（如 `"network.ready"`） | 操作数只求值一次；**不移动或消费载荷**，取名后原值仍可正常使用 |
| 读取已被移动走的变量 | 静态错误（拒绝） | 遵守标准移动检查规则，已移动值不可再观察标签 |
| 读取临时 `enum` 表达式 | 返回静态标签名 `str` | 临时值的载荷仍按资源契约在语句末清理；返回的 `str` 不依赖原临时对象存活 |
| `Symbol` 编码 `enum` | 返回声明变体名（如 `"ready"`） | **绝不**返回其底层编码符号名（如 `"wire_ready"`） |
| `comptime` / `runtime` 阶段 | 两阶段均支持 | 所得 `str` 可直接作为 normal-form 值参数或 staged 参数；具有闭合可冻结载荷的 `enum` 值本身亦可作为普通函数的 `comptime` 参数（见[阶段参数的 nominal 值](../../functions/comptime_fn.md)） |

再看多层嵌套变体分组与整组匹配：

~~~flurry
enum Event {
    network.{
        connected,
        received(u8),
        nested.{stalled},
    },
    stopped,
}

fn is_network(value: Event) -> bool {
    value match {
        .network => true,
        .stopped => false,
    }
}

fn example() -> bool {
    is_network(Event.network.connected)
        and is_network(.network.received(3))
        and is_network(.network.nested.stalled)
        and not is_network(Event.stopped)
}
~~~

分组与整组匹配的边界规则与反例：
- `.network` 覆盖该组下的全部后代叶变体（包括深层 `nested.stalled`），它不绑定任何载荷，也不免除匹配后原值载荷的资源清理责任；需要提取载荷时必须写具体叶模式（如 `.network.received(byte)`）；
- 分组名不是值也不能作类型：下面的构造与类型标注均为静态错误：

~~~flurry
-- 拒绝 1：分组名 network 本身不是可构造的叶变体值
let bad_val = Event.network;

-- 拒绝 2：分组名不产生独立类型身份，不能用作参数类型
fn bad_param(ev: Event.network) {}
~~~

- 整组匹配按完整路径段严格计算成员集合：组 `a` 绝不包含名称前缀相似的邻组 `ab`；空分组（`empty_group.{}`）不匹配任何值；
- 嵌套叶变体的命名字段默认值仍使用叶变体自身声明；泛型叶变体仍隶属于外层泛型 `enum` 的同一次实例化；编码互斥性检查跨越全部分组边界，绝不能用分组掩盖两个叶变体之间的编码重叠。

**当前实现与 LLVM 后端整组匹配降码策略**：

前端统一将整组模式展开为该组全部后代叶模式的析取，并保留分组路径与稳定叶索引。进入 LLVM 后端后，依据该组叶变体底层编码的分布特征选择等价且不重排作者编码的降码方案：

| 组内叶变体编码特征 | 适用枚举布局类别 | LLVM 后端降码策略 | 是否允许重排作者显式编码 |
|---|---|---|---|
| 编码确实连续（显式连续常量、`usize`/固定字整数 tag、前缀型位模式） | 单元 / Tagged-Union / Niche / 固定编码 | 降低为等价的无符号范围比较（`lo <= tag and tag <= hi`） | **严禁重排** |
| 恰为单点补集（覆盖除一个叶编码外的全部合法域） | 单元 / Tagged-Union / Niche / 固定编码 | 降低为等价的单点不等比较（`tag != excluded`） | **严禁重排** |
| 非连续离散常量或非前缀位掩码集合 | 固定编码 / 位模式 | 保留精确的逐项或掩码检查 | **严禁重排** |

### 示例 7：泛型 `enum` 推断拒绝边界与分组路径边界

以下两类不充分或冲突的值索引场景在静态检查阶段被拒绝：

~~~flurry
-- 拒绝 1：既无目标上下文，载荷 .none 也不携带类型或值索引证据，无法猜定 Choice<T, enabled>
fn unguided_choice_bad() {
    let x = Choice.none;
}

-- 拒绝 2：同一值索引从两个载荷位置推导出冲突的 bool 值（true vs false）
enum ConflictWrapped where flag: bool {
    pair(Flag<flag>, Flag<flag>),
}

fn conflict_index_bad() {
    let bad = ConflictWrapped.pair(Flag<true>{}, Flag<false>{});
}
~~~

再看分组名称前缀边界与空分组语义的明确验证：

~~~flurry
enum PathCheck {
    a.{
        one,
    },
    ab.{
        two,
    },
    empty.{},
}

fn classify_path(v: PathCheck) -> u8 {
    v match {
        .a => 1u8,      -- 仅匹配 a.one，绝不匹配邻组 ab.two
        .ab => 2u8,     -- 匹配 ab.two
        .empty => 3u8,  -- 空分组不匹配任何合法叶变体
    }
}

test {
    assumes classify_path(PathCheck.a.one) == 1u8;
    assumes classify_path(PathCheck.ab.two) == 2u8;
    assumes PathCheck.a.one'tag_name == "a.one";
    assumes PathCheck.ab.two'tag_name == "ab.two";
}
~~~

跨分组边界的编码冲突检查同样不会因为变体分属不同分组而放行：

~~~flurry
-- 拒绝：a.first 与 b.second 虽处于不同分组，但编码同为 1，互斥性检查跨越分组边界直接报错
^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
enum CrossGroupOverlap {
    a.{ first = 1 },
    b.{ second = 1 },
}
~~~

最后对比 `try_from` 与非法构造的阶段差异：对于多值无绑定模式变体（如 `SlotId.at: 0..0xFFFF`），以下两处行为严格区分：

~~~flurry
-- comptime 阶段静态拒绝：0xFFFF 不在 0..0xFFFF 合法编码域内
comptime {
    let bad = SlotId.at(0xFFFFu16);
}

-- runtime 安全受检入口：越界原始编码返回 null 而非触发 trap
fn parse_slot(raw: u16) -> ?SlotId {
    SlotId.try_from(raw)
}
~~~

### 示例 8：带闭合可冻结载荷的 `enum` 作为普通函数的 `comptime` 参数

当 `enum` 值的变体及载荷均闭合且可冻结时，它可以直接作为普通运行时函数的 `comptime` 参数参与静态分派与单态特化：

~~~flurry
enum ScaleMode {
    identity,
    shift(u8),
}

fn apply_scale(value: u32, comptime mode: ScaleMode) -> u32 {
    inline if mode is do {
        .identity => value,
        .shift(amount) => value << amount.as(u32),
    }
}

test {
    assumes apply_scale(3u32, .identity) == 3u32;
    assumes apply_scale(3u32, .shift(2u8)) == 12u32;
}
~~~

在这个例子中，`ScaleMode.identity` 与 `ScaleMode.shift(2u8)` 均在编译期冻结并作为实例键的一部分驱动函数特化，使运行时函数体只保留选定分支的指令。

## 与 Rust / Zig / C / C++ 的关键差异

| 语言 | 枚举／和类型能力 | 与 Flurry `enum` 的关键差异 |
|---|---|---|
| Rust | 代数和类型 `enum`（支持单元、元组、结构体变体及显式整型 discriminant） | Rust `enum` 无法直接通过位模式约束将载荷位段与判别固定位融合在单一 `base_type` 内（无 `id: pattern` 与 `discrete_tag`）；需手工编写掩码移位解析（参考 [Rust enumerations](https://doc.rust-lang.org/reference/items/enumerations.html)） |
| Zig | `enum`（整型标签）与 `union(enum)`（tagged union） | 将纯标签枚举与带载荷 tagged union 分为两种类型构造，不支持内建位模式变体三路规则与分组整组匹配 |
| C / C++ | 整型常量命名 `enum` / `enum class` | 仅命名整数值，带载荷和类型需手工组合 `struct` + `union` 或 `std::variant`（参考 [C++ enum](https://eel.is/c++draft/dcl.enum)） |

## 运行时实现设计引导

1. **按契约分派物理布局**：后端为每个叶变体生成专属的判别条件和载荷提取／构造计划。常规 tag 枚举、位模式枚举、表达式常量枚举与 `Symbol` 编码枚举分别遵守各自表示契约，不强行统一成单一物理结构。
2. **优化不得改写作者编码**：整组匹配仅在底层叶编码确实连续且语义严格等价时才能降为范围判断；绝不能为了凑成范围优化而擅自重排作者显式指定的模式或常量编码。
3. **构造与判别共享单一编码真相**：变体构造、模式判别与 `try_from` 校验必须读取同一份编码域与合法值约束表，防止出现“能构造却无法匹配”或“非法编码绕过校验”的不一致。

## 编译器实现引导

检查与降码 `enum` 声明的推荐七步流水线：

1. **构建封闭变体树与稳定叶索引**：递归展开变体分组，建立叶变体全路径名、稳定叶索引与分组隶属表；
2. **区分变体语法类别**：明确划分常规载荷变体、模式变体（应用三路规则确定单元／元组／结构体形态）、表达式编码变体与分组节点；
3. **确定表示基线**：解析 `^attrs.layout.*` 属性，确定 `base_type`、`discrete_tag` 与整体 `width` 约束，拦截非法组合（如 `Symbol` 搭配 `width` 或载荷）；
4. **校验定义域与载荷契约**：检查每个模式或常量表达式均落入 `base_type` 合法域，验证所有位段总宽与载荷类型合法性；
5. **检查互斥性与覆盖性**：跨分组边界在合法编码域内执行互斥检查，并在需要穷尽时执行覆盖检查；
6. **生成构造、判别与载荷访问计划**：产出一致的构造校验（comptime 报错 / runtime trap）、判别条件、载荷解码与 `'tag_name` 静态表；
7. **验证分组优化等价性**：对任何降为范围比较的整组匹配，验证其接纳集合与原始叶变体析取在合法编码域上完全一致。

### 模式变体三路判定与编译期检查伪代码

编译器前端将每个 `id: pattern` 变体归类为单元、元组或结构体形态的参考流程如下：

~~~text
classify_pattern_variant(variant_id, pattern, base_type, width):
    validate_pattern_in_domain(pattern, base_type, width)
    bindings := collect_named_bindings(pattern)
    if bindings is non-empty:
        -- 规则 3：含外层 as 绑定或命名位段 -> 结构体变体
        return StructVariant(variant_id, fields = bindings)
    domain_cardinality := compute_matched_value_count(pattern, base_type, width)
    if domain_cardinality == 1:
        -- 规则 1：静态单值集合且无绑定 -> 单元变体
        return UnitVariant(variant_id, exact_code = single_value(pattern))
    else:
        -- 规则 2：多值集合且无绑定 -> 单位置载荷元组变体
        payload_ty := base_type if specified else BitVec<width>
        return TupleVariant(variant_id, payload = payload_ty, constraint = pattern)
~~~

### 求解器分工与验收检查清单

**求解器分工边界**：纯定宽位掩码的互斥与覆盖查询直接走 PTC 的 `BV` 快路径；附带复杂 `guard` 或含未知符号宽度的模式按 PTC 规则保留残余。通用匹配自动机与跨元素流解析遵循各自的专门契约，绝不能仅用一次定宽 SAT 检查替代。

任何 `enum` 前端与后端实现的回归验收清单至少应包含以下十项：

| 验收项 | 验证重点 |
|---|---|
| 1. 常规变体三形态 | 单元、位置元组、命名结构体变体构造与匹配（含字段乱序命名输入） |
| 2. 泛型载荷补全与值索引 | 已知上下文固定值索引、载荷类型推导类型参数、由载荷类型身份反推值索引、冲突索引拒绝 |
| 3. 三路模式变体规则 | 单值单元、多值无绑定 `base_type`/`BitVec<W>` 元组（comptime 拒绝 / runtime trap / `try_from`）、外层 `as` 与命名位段结构体 |
| 4. `discrete_tag` 与 `width` | 禁止附加隐式 tag 掩盖冲突；`width` 约束整体大小含载荷；与 `base_type` 冲突拒绝 |
| 5. 互斥与覆盖分离 | 重叠编码静态拒绝；稀疏编码合法但不可任意原始值隐式转换 |
| 6. `Symbol` 编码域 | 必须同时带 `base_type(Symbol)` 与 `discrete_tag`；拒绝 `width` 与载荷；互斥诊断报告冲突变体与符号；跨 FCU/IIR 保留表示表 |
| 7. `'tag_name` 视图 | 返回声明路径名（非编码符号）；单次求值；不移动原值载荷；已移动值拒绝；临时值清理后 `str` 仍有效；支持 comptime/runtime |
| 8. 分组与整组匹配 | 深层嵌套后代覆盖；不绑定载荷不消除清理；组名不可作值或类型；`a` 不含 `ab`；空组不匹配；跨分组互斥检查 |
| 9. LLVM 范围／补集优化 | 连续编码与单点补集降为无符号范围／不等比较，绝不重排作者显式编码；非连续掩码保留精确检查 |
| 10. 跨阶段 nominal 参数 | 闭合可冻结载荷的 `enum` 值可作为普通函数的 `comptime` 参数参与特化 |
