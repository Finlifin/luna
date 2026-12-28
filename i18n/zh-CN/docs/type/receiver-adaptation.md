# 接收者适配与隐式转换

**语言：** [English](../../../../docs/type/receiver-adaptation.md) · 简体中文

## Intro

在调用方法或访问字段时，值当前的形态（例如值本身 `T`、单层指针 `*T`、多层指针 `**T`、智能指针包装，或带有显式类型视角 `A.as(B)` 的绑定）不一定恰好与目标方法声明的接收者形态完全一致。如果每次调用都需要程序员手工写出所有解引用、取址与类型视角转换，系统代码的日常表达将会极为繁琐。

Flurry 通过一套**确定性、分层且有界**的接收者适配与目标引导读取规则来消除样板代码：编译器沿着严格有序的显式视角与解引用路径寻找成员，再按选定方法的需要执行一次必要的取址或 `Reference` 适配。这些规则仅减少机械重复，不免除对象有效性、资源仿射状态、访问效果或安全等级检查；同时，任何隐式适配的边界都清晰可见，程序员随时可以通过显式 `.ref`、`.*` 与 `.as(...)` 精确指定意图。

## 语法

与接收者适配、视角声明和显式指针操作直接相关的局部产生式如下：

~~~text
take_reference -> expr.ref
dereference -> expr.*
as_expr -> expr.as(expr)
projection -> expr.id
application -> expr(argument*)
normal_form_head_application -> expr<argument*>
~~~

需要区分 `.as(expr)` 在两种语境下的共用形式与不同语义对象：

| 书写形式 | 所在位置与对象 | 语义作用 |
|---|---|---|
| `let x: A.as(B).as(C) = ...` | 类型标注中的**类型视角（type view）** | 绑定本身的类型仍为 `A`，为后续成员查找建立相对于 `A` 的有序转换候选列表 |
| `value.as(Trait).method()` | 表达式中的**显式接口视角（interface view）** | 先将成员来源唯一限定到指定 trait（或完整参数化 trait 实例），排除其他同名接口竞争 |
| `value.as(TargetType)` | 表达式中的**显式类型转换（cast）** | 依据合法的 `Cast` 或 `newtype` 表示关系，执行到 `TargetType` 的显式值转换 |

## 正式定义

### 类型视角（Type Views）

对于带有连续视角标注的类型 `A.as(B).as(C).as(D)`，遵守以下三条严格规则：

1. **绑定本体类型不变**：该绑定值本身存储的类型仍然是原始类型 `A`，视角列表不改变值在内存中的实际表示。
2. **候选均相对于原始类型 `A` 定义，按后声明优先逆序搜索**：`D`、`C`、`B` 各自都是相对于原始类型 `A` 的 cast candidate，每一个都必须与 `A` 之间具备合法的**双向 cast 关系**；查找成员时，按 `D` -> `C` -> `B` -> `A` 的顺序依次考虑。
3. **不是相邻转换链**：`A.as(B).as(C).as(D)` 并非 `A -> B -> C -> D` 的级联传递链。当成员在视角 `D` 上被选中时，编译器直接使用 `A` 与 `D` 之间的合法双向适配，不要求也不能经过 `B` 或 `C` 中转。

此外，对于 `newtype` 声明，其与底层类型共享直接内存表示的布局契约**本身并不自动继承**底层类型的成员方法；若希望以底层类型的视角访问其成员，仍必须具备对应的合法 cast 关系或显式转换。

而对于显式接口视角 `.as(Trait)`，它首先锁定 trait 来源。一旦指定了完整的 trait 实例，其他任何同名 trait 接口都不再参与当前查找的竞争。

### 方法接收者路径与取址适配

在一个已经选定的类型视角内部，编译器按确定顺序搜索能够提供目标成员的接收者形态：

1. **原形态优先，再沿解引用路径由浅入深**：从当前视角下的原始接收者形态出发，若未找到唯一合法成员，再依次考虑内建指针解引用（`*T -> T`）以及唯一确定的 `Deref` 协议解引用路径。
2. **每个形态位置独立执行成员与实现检查**：在每一个候选接收者形态上，均完整遵循[成员投影与来源](member-projection.md)与[实现选择](../traits/implementation-resolution.md)的规则。
3. **按需单次取址或 `Reference` 适配**：当选定的方法签名需要指针接收者（如 `*self`）或引用形态，而当前到达的形态为值形态时，编译器插入一次必要的内建取址（`.ref`）或 `Reference` 适配。
   - `Reference` 适配由选定方法的已知目标需求触发，不反向凭空生成无穷的新查找主体；
   - 若自定义 `Reference` 转换在同一优先级上出现多个合法候选，构成歧义，必须由调用者显式消歧。
4. **禁止无谓复制与制造资源权限**：
   - 当已有指针形态已经能够直接满足方法所需的 `*self` 接收者时，不先复制所指对象再对临时副本取址（那既会破坏原地修改语义，也会对非 `Copy` 类型引发虚假错误）；
   - 当选定方法按值消耗接收者（`self`）时，仍必须满足合法的仿射移动（`Once`）或 `Copy` 契约；自动解引用与查找机制不凭空制造读取或搬出所有权的权限。

### 三层决策顺序与防掩盖原则

接收者适配的整体搜索由严格分层的**三层顺序**决定，高层顺序优先于低层顺序，不交叉乱序：

| 层级 | 决策维度 | 优先级方向 |
|---|---|---|
| **第一层** | 显式类型视角 | 按最后附加的视角优先（如 `A.as(B).as(C)` 按 `C -> B -> A`） |
| **第二层** | 当前视角内的解引用深度 | 从浅到深（原形态 -> 1 次解引用 -> 2 次解引用 ...） |
| **第三层** | 同一形态下的同一接口查询 | 按 trait `impl` 的结构特化精度选择（详见[实现选择](../traits/implementation-resolution.md)） |

上述三层顺序必须配合以下四条严格的健全性约束执行：

1. **禁止跨 trait 以“少取一次地址”消歧**：同一形态或相邻形态上，不同 trait 提供的同名方法不能因为其中一个碰巧少做一次内建取址就自动胜出；跨 trait 冲突必须按成员来源规则报告歧义或显式用 `.as(Trait)` 消歧。
2. **高优先来源未排除前禁止提交低优先来源**：只要某个更优先的视角或更浅的解引用深度上还存在尚未解决（未决）的候选来源，编译器必须等待求解推进，不能跳过它直接提交更低优先级的候选。
3. **禁止回退掩盖调用错误**：一旦成员来源已经唯一选定，若随后在检查实参类型、运行时依赖环境、错误/效应行或仿射资源状态时发现错误，编译器必须直接报告该选定调用的错误，**禁止**隐式回退到更深解引用层或另一个视角去寻找另一个同名方法来掩盖错误。
4. **定义端固定符号契约**：在参数化定义中，选定的成员来源及适配路径的符号契约在定义端即被锁定；实例化负责按该契约兑现，不因具体类型后来额外暴露出另一同名成员而重新开启三层竞争。

### 字段指针与目标引导的 `Copy` 读取

在指针上访问结构体字段时，Flurry 遵循明确的两步分离模型，避免隐式按值拷贝或静默搬出资源：

- **原始投影产出字段指针**：对类型为 `*S` 的指针执行 `pointer.field` 投影时，其自然结果是指向该字段存储位置的字段指针 `*FieldType`，而不是直接拷贝出字段值。结构体模式匹配中对指针字段的解构同样遵循指针规则。
- **有明确目标类型时的有限次内建 `Copy` 读取**：当表达式位于具有**明确已知目标类型**的位置（包括带类型标注的变量初始化、函数调用实参、返回值位置等）时，若源表达式为指针类型（单层或有限多层 `*...*T`）且目标为 `T`，编译器可以自动插入有限次内建指针读取（`.*`），前提是：
  1. 每一步指针读取都满足资源有效性、可读性与安全契约；
  2. 最终读出的值类型 `T` 必须具备 `Copy` 能力。
- **严格禁止的越界行为**：
  - 不利用目标引导读取自动搬出（move out）一个非 `Copy` 对象；
  - 不为了满足目标类型而自动搜索任意用户自定义的 `Cast` 转换链；
  - **无目标上下文保留原结果**：如 `let field = pointer.value;` 未提供目标类型标注，则 `field` 的类型保留为字段指针 `*u32`；而 `let snapshot: u32 = pointer.value;` 提供了明确目标 `u32`（且 `u32` 是 `Copy`），因此触发单步读取，使 `snapshot` 获得 `u32` 值；
  - **未知元变量不触发提前固定**：当目标类型本身仍是一个尚未解出的推断元变量时，编译器不能出于便利擅自把它提前固定为某个更深层的 pointee 类型。

### `AsCell` 目标引导适配（规格层专属规则）

在程序规格与内存视图上下文（例如 `outcomes` 子句中的 `read` / `write` / `kill`、可达性限定 `&e T`，以及形参类型为 `builtin.MemoryView` 的 `spec fn` 调用）中，当明确目标类型为 `builtin.MemoryView` 时，触发一条独立于常规 `Copy` 读取的目标引导适配规则：

1. **最浅层优先，不先执行内建指针自动读取**：若源表达式的类型本身已经是 `builtin.MemoryView`，直接通过；否则按当前显式视角顺序在**最浅层类型**上查找 `AsCell` 实现，并插入单步 `.as_cell()` 适配。
2. **不自动解引用，也不回退 `'cell`**：不得为了寻找内层类型的 `AsCell` 而先行插入 `*T` 自动解引用；若最浅层当前类型未实现 `AsCell`，直接报告类型错误并引导开发者显式使用 `'cell` 或具名 `spec fn` 视图，不隐式回退为 `'cell`。
3. **仅在明确目标为 `builtin.MemoryView` 时触发**：当目标仍为未知类型元变量或非 `builtin.MemoryView` 类型时，不触发该适配。
4. **与方法接收者查找完全正交**：在规格表达式内部调用方法（例如在 `*Vec<T>` 上调用 `self.length()` 或 `self.buffer()`）依然沿常规方法接收者规则自动解引用；**仅当表达式本身被直接交付给期望 `builtin.MemoryView` 的位置**（如 `modify(self)`）时，才停在最浅层走 `AsCell`。这一正交设计确保了精确的内存指称：
   - `*Slice<T>` 停在最浅层命中 `*T` 的 `AsCell`，指代切片描述符自身的存储槽；显式写 `self.*` 才命中 `Slice<T>` 的 `AsCell`，指代切片指向的元素区间；
   - `**i32` 仅解一层，指向外层指针变量所持有的内层指针槽位本身，而不会穿透到最底层的 `i32`。
5. **纯规格层执行**：`AsCell.as_cell` 本身是 `spec fn`，该适配仅参与规格检查与程序验证层求值，不产生任何 runtime 指令，也不触发仿射移动或消耗原值。

### 执行语义与其他限定转换的分界

- **一次求值与零候选副作用**：接收者表达式在运行时**严格只求值一次**。只有最终选中路径上的视角转换与解引用步骤才会实际执行，且其求值次序与手工显式展开完全一致；编译期搜索其他候选路径的过程不产生任何运行时动作。选中路径上产生的所有效应、依赖环境与临时对象清理责任都必须完整保留。
- **与其他独立限定转换正交**：`Symbol` 字面量到明确 `enum` 目标的转换、值进入 `?T` 或 `!E T` 的成功注入，以及错误行嵌入（error row embedding）各自遵循独立的语言规范，**不由**本篇合成为可任意串联的隐式转换链。同时，一次 `Cast` 的类型合法性本身并不单独证明转换结果保留了原对象的存储地址或身份。

## 常见示例

### 多层指针自动解引用与明确目标引导的 `Copy` 读取

下面的示例同时展示了无目标时的字段指针保留、有明确目标时的 `Copy` 读取，以及多层指针上调用 `*self` 方法时的自动解引用：

~~~flurry
struct Counter {
    value: u32,

    fn read(*self) -> u32 {
        self.value
    }
}

test {
    let counter = Counter { value: 7 }
    let pointer = counter.ref;
    let outer = pointer.ref;

    let field = pointer.value;
    let snapshot: u32 = pointer.value;
    println("{} {} {}", field.*, snapshot, outer.read());
}
~~~

运行输出 `7 7 7`。逐步分析每一处适配：

- `let field = pointer.value;` 没有提供目标类型，因此保留原始投影结果 `*u32`，打印时需要显式写 `field.*`。
- `let snapshot: u32 = pointer.value;` 提供了明确目标 `u32`，且 `u32` 实现 `Copy`，因此编译器插入一次合法的内建读取。
- `read(*self) -> u32` 的函数体返回 `self.value`（类型 `*u32`），但函数签名给出了明确返回目标 `u32`，同样触发合法的 `Copy` 读取。
- `outer` 的类型为 `**Counter`。调用 `outer.read()` 时，编译器沿内建指针解引用一层到达 `*Counter`，恰好满足 `read(*self)` 的接收者要求，全程没有复制整个 `Counter`。

### 显式类型视角优先决定成员选择

以下示例使用两个底层均为 `u32` 的 `newtype`，演示连续附加类型视角时“最后附加优先且直接相对于原始类型 `A` 适配”的规则：

~~~flurry
newtype DecimalCode = u32;
newtype ProtocolCode = u32;

impl DecimalCode {
    fn category(self) -> u32 {
        10
    }
}

impl ProtocolCode {
    fn category(self) -> u32 {
        16
    }
}

test {
    let decimal: u32.as(DecimalCode) = 7;
    let protocol: u32.as(DecimalCode).as(ProtocolCode) = 7;
    println("{} {}", decimal.category(), protocol.category());
}
~~~

运行输出 `10 16`。对于 `protocol`，其存储类型仍为 `u32`，视角候选按 `ProtocolCode` -> `DecimalCode` -> `u32` 的顺序检查；命中 `ProtocolCode.category` 后直接使用 `u32` 与 `ProtocolCode` 的合法适配，完全不要求存在 `DecimalCode` 与 `ProtocolCode` 之间的转换。如果某个选中的视角转换本身携带运行时行为（而非零开销 `newtype`），调用时必须忠实执行这些行为。

### 来源固定后不重新竞争消歧

~~~flurry
trait WireCode {
    fn code(*self) -> u32;
}

trait DisplayCode {
    fn code(*self) -> u32;
}

struct Status {}

impl WireCode for Status {
    fn code(*self) -> u32 {
        7
    }
}

impl DisplayCode for Status {
    fn code(*self) -> u32 {
        107
    }
}

fn protocol_code(value: *T) -> u32
where T :- WireCode
{
    value.code()
}

test {
    let status = Status {}
    println("{}", protocol_code(status.ref));
    println("{}", status.as(DisplayCode).code());
}
~~~

运行输出 `7` 与 `107`。`protocol_code` 在定义端已经把 `value.code()` 锁定到 `WireCode`，实例化为 `Status` 时不会因 `Status` 同样实现了 `DisplayCode` 而变为歧义或改选来源。

### 拒绝示例：禁止目标引导读取自动搬出非 `Copy` 对象

~~~flurry
-- 拒绝例：Token 未实现 Copy，目标引导读取不能自动搬出非 Copy 字段。
struct Token {
    id: u32,
}

struct Holder {
    token: Token,
}

fn bad_read_non_copy(holder: *Holder) -> Token {
    holder.token -- 编译错误：字段指针 *Token 指向非 Copy 类型，不能通过目标引导读取自动搬出
}
~~~

目标引导读取只适用于具备 `Copy` 能力的类型；移动或接管非 `Copy` 资源的所有权必须通过显式所有权操作或合法的替换协议完成。

### 三层顺序与不回退原则的逐步追踪

为清晰呈现“显式视角 -> 解引用深度 -> 实现精度”三层次序在实际调用中如何运作，假设存在类型 `Wrapper` 实现 `Deref` 指向 `Inner`，并带有外部类型视角 `Wrapper.as(ViewA).as(ViewB)`，在调用 `w.action(arg)` 时搜索器严格按以下顺序扫描：

```text
第 1 视角：ViewB（相对于原始类型 Wrapper 的直接双向 cast）
  ├── 深度 0：ViewB（原形态）
  │     └── 查固有成员与上下文 trait 成员（按实现精度排优）
  │     └── 若命中方法需要 *self，则执行单次末端取址 / Reference
  ├── 深度 1：*ViewB 解引用或 ViewB.as(Deref).Target
  └── ...（直到无更深解引用且确认本视角无合法来源）

第 2 视角：ViewA（相对于原始类型 Wrapper 的直接双向 cast，不经过 ViewB 中转）
  ├── 深度 0：ViewA
  └── 深度 1：ViewA 的解引用形态 ...

第 3 视角：原始类型 Wrapper 自身
  ├── 深度 0：Wrapper
  ├── 深度 1：Inner（通过 Wrapper 的唯一 Deref 路径）
  └── ...
```

沿着这条扫描路径，以下四条防错红线决定了诊断的清晰性与健全性：

1. **禁止跨 trait 凭取址次数胜出**：若在深度 `0` 上 `TraitA` 提供 `fn f(self)`，而 `TraitB` 提供 `fn f(*self)`，两者同处同一视角与同一形态，编译器报告来源歧义，不因为 `TraitA` 少做一次取址就判 `TraitA` 胜出。
2. **禁止跳过未决候选**：若在 `ViewB` 深度 `0` 发现一个依赖未知泛型参数的候选 `impl`（求解状态为 `Unknown`），搜索器必须挂起等待，不跳过它去命中 `ViewA` 或 `Wrapper` 上的具体方法。
3. **禁止因实参错误回退到下一层**：若在 `ViewB` 深度 `0` 已经唯一选定 `ViewB.action(u32)`，但调用者传入了 `bool` 实参，编译器必须直接报错“实参类型 `bool` 不匹配 `ViewB.action` 的形参 `u32`”，不悄悄回退到 `Wrapper.action(bool)` 掩盖错误。
4. **禁止对已有指针先拷贝再取址**：若接收者已是 `*Counter` 且选定方法为 `fn read(*self)`，直接传递该指针本身，不插入 `counter.*` 拷贝再 `.ref` 取副本地址。

### 规格层 `AsCell` 目标引导适配与方法调用的正交示例

在程序验证与内存视图规格（如 `outcomes` 子句）中，最浅层 `AsCell` 适配与常规方法自动解引用泾渭分明：

```text
-- 场景 1：直接交付给期望 builtin.MemoryView 的位置（如 modify(self)）
--   *Slice<T>  --> 停在最浅层，命中 *T 的 AsCell（指代切片描述符自身的存储单元）
--   self.*     --> 显式解引用一层后为 Slice<T>，命中 Slice<T> 的 AsCell（指代切片指向的元素区间）
--   **i32      --> 停在最浅层，仅剥一层指向外层指针变量持有的内层指针槽位本身

-- 场景 2：在规格表达式内部调用方法（如 self.length() 或 self.buffer()）
--   *Vec<T>    --> 沿常规方法接收者查找自动解引用，不走 AsCell 最浅层规则

-- 场景 3：最浅层类型未实现 AsCell
--   直接报类型错误，提示使用显式 'cell 或具名 spec fn 视图，不静默回退到 'cell
```

下表汇总三类隐式目标引导规则的触发条件与严格禁止事项，防止在实现或阅读时混淆：

| 适配机制 | 唯一触发条件 | 核心行为 | 明确禁止的行为 |
|---|---|---|---|
| **方法接收者适配** | 成员投影后进入方法调用 `expr.method(...)` | 按“视角 -> 解引用深度 -> 实现精度”查找，末端按需单次取址/`Reference` | 不因少取址跨 trait 消歧；不在选定后因实参/资源错回退；不制造移动权限 |
| **内建指针 `Copy` 读取** | 初始化/实参/返回位置具有**明确已知**非元变量目标类型 `T`，且 `T :- Copy` | 插入有限次合法的 `.*` 内建指针读取 | 不搬出非 `Copy` 对象；不搜索用户自定义 `Cast`；无目标或未知元变量时不触发 |
| **规格层 `AsCell` 适配** | 规格上下文中具有**明确已知**目标 `builtin.MemoryView` | 在最浅层按显式视角顺序查 `AsCell` 并插入单步 `.as_cell()`（纯 `spec fn`） | 不先自动解引用 `*T`；未实现 `AsCell` 时不回退 `'cell`；不产生 runtime 动作 |

### 拒绝示例 2：无目标上下文不触发自动读取，未知元变量不提前固定 pointee

~~~flurry
-- 拒绝例：未标注目标类型时 pointer.value 保留为 *u32，不能直接当作 u32 参与整数加法。
struct BoxedNum {
    value: u32,
}

fn bad_untyped_field_ptr(p: *BoxedNum) -> u32 {
    let field = p.value; -- field 的类型为 *u32（字段指针），不是 u32
    field + 1            -- 编译错误：*u32 不能直接与 u32 相加，应写 field.* + 1 或 let field: u32 = p.value;
}
~~~

### 拒绝示例 3：视角不构成相邻传递链 `A -> B -> C`

~~~flurry
-- 拒绝例：类型视角 A.as(B).as(C) 要求 A 与 B、A 与 C 各自存在直接双向 cast 关系，
-- 不能依赖 A <-> B 与 B <-> C 拼出传递链。
struct RawBytes {
    word: u32,
}

newtype StageOne = RawBytes;
newtype StageTwo = StageOne;

-- 若仅存在 RawBytes <-> StageOne 与 StageOne <-> StageTwo，而无 RawBytes <-> StageTwo 的直接双向关系，
-- 则 RawBytes.as(StageOne).as(StageTwo) 在视角合法性检查处被静态拒绝。
~~~

### 拒绝示例 4：方法按值消耗接收者时，自动解引用不能跳过仿射所有权检查

~~~flurry
-- 拒绝例：UniqueHandle 未实现 Copy；对 *UniqueHandle 调用按值接收 self 的 consume 仍被拒绝。
struct UniqueHandle {
    fd: u32,

    fn consume(self) -> u32 {
        self.fd
    }
}

fn bad_consume_through_ptr(h: *UniqueHandle) -> u32 {
    h.consume() -- 编译错误：无法通过解引用指针搬出非 Copy 值以满足按值接收者 self
}
~~~

## 与 Rust / Zig / C / C++ 的关键差异

| 语言机制 | 对应能力 | 与 Flurry 接收者适配的关键差异 |
|---|---|---|
| Rust 方法调用（auto-deref / auto-ref） | 沿 `Deref` 链构造候选并尝试 `&self` / `&mut self` | Rust 的候选表构造次序及借用检查规则不同于 Flurry 的**显式类型视角 -> 解引用深度 -> 实现精度**三层次序；此外 Flurry 额外定义了字段指针投影与明确目标下的 `Copy` 读取分离，以及规格层的最浅层 `AsCell` 规则。[Rust method calls](https://doc.rust-lang.org/reference/expressions/method-call-expr.html) |
| C / C++ 成员访问与左值转换 | `p->field` 与 lvalue-to-rvalue conversion | C/C++ 的 `p->field` 得到左值并按上下文隐式读值；Flurry 的指针字段投影 `p.field` 显式保留 `*FieldType` 字段指针，仅在明确目标位置对 `Copy` 类型执行有限次读取。[C11 §6.5.2.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)、[C++ lvalue conversion](https://eel.is/c++draft/conv.lval) |
| Zig 指针自动解引用 | 单层指针字段访问 `p.field` 直接得到字段值或左值 | Zig 不存在基于 trait 的 `Deref` 路径、显式类型视角栈和三层次序重载选择。[Zig pointers](https://ziglang.org/documentation/master/#Pointers) |

## 运行时实现设计引导

将已通过类型检查的接收者适配路径降码到 IIR 与目标代码时，应严格按以下五步执行：

1. **单次稳定求值接收者**：首先对原始接收者表达式求值恰好一次，将其结果或存储位置固定到稳定槽位。
2. **沿选中路径执行转换与解引用**：按三层决策最终锁定的唯一路径，依次执行选中视角的转换（若有）以及每一级内建指针解引用或 `Deref` 调用。
3. **末端就地取址**：当目标方法需要指针接收者且当前已处于有效存储位置时，直接取得该位置的地址，不将对象多余地移动到无关临时副本后再取址。
4. **调用与全路径清理**：执行选定方法，并在正常返回、错误传播或控制流提前退出的所有退出路径上，按逆序清理适配过程中产生的任何临时对象。
5. **等价检查隐式读取**：由目标引导规则插入的内建 `Copy` 读取，在内存访问前提、效果标注与可达性验证上与程序员手写的 `.*` 享有完全一致的契约，不得因“隐式插入”而跳过检查。

在后端优化层，指针字段投影（计算字段偏移地址）与紧随其后的 `Copy` 读值在语义上是两步不同操作；优化器仅在能够证明合并后严格保留原有访问前提、对齐与内存效应契约时，才可将其融合为单条基址加偏移加载指令。

## 编译器实现引导

为避免候选搜索期间产生脏状态或陷入无限展开，搜索器应当为每个候选状态显式维护不可变或可回滚的结构化上下文，至少包含：**原始主体、当前视角、当前形态、已走过的动作路径、成员来源及待证义务**。

建议按以下七步执行接收者适配与目标引导读取：

1. **只读收集候选**：在当前视角与当前形态下收集合法成员，搜索阶段不执行任何候选转换的运行时或副作用动作。
2. **判断实现适用性与推进门禁**：检查候选实现适用性；若当前形态存在未决候选，则保留依赖并暂停推进；只有在确认当前形态确定没有更优先来源时，才向下一解引用深度或下一视角推进。
3. **受控 `Deref` 推进**：仅当 `Deref` 关联类型 `Target` 已经唯一确定时，才生成下一接收者形态；不能对未知关联结果凭空构造假想形态继续搜索。
4. **末端取址或 `Reference` 适配**：唯一选定方法来源后，再检查末端内建取址或 `Reference` 适配是否成立。
5. **合并选定推断并保留排除证据**：仅将最终胜出候选的推断结果提交回外层约束环境，同时保留对更高优先候选的排除依据以供增量验证与诊断使用。
6. **独立处理目标引导适配**：在明确目标位置单独运行常规内建 `Copy` 读取适配，或在规格层目标为 `builtin.MemoryView` 时单独运行最浅层 `AsCell` 适配。
7. **后置全面核验**：对最终确定的完整动作序列逐项验证执行阶段、内存效果、可达性与仿射资源状态，全部通过后再降码。

### 终止性保证与缓存隔离

- **循环检测与展开预算**：解引用路径中若重复出现相同的查询状态（例如自引用智能指针 `Deref` 到自身），必须立即诊断循环错误。对于每次解引用都构造出不同包装类型（如 `Wrap<T> -> Wrap<Wrap<T>>`）的非终止路径，必须设置明确的展开预算上限；**预算耗尽属于求解未决（`Unknown`），并非“无成员”的证据**，禁止据此静默回退到更低优先级的候选视角。
- **缓存分层**：查找缓存可以记录来源、视角顺序、实现世界与符号类型依赖；但涉及程序执行状态的对象有效性、初始化状态与仿射权限必须在每个使用点实时检查，不能从跨语句复用的类型匹配缓存中偷取运行时访问许可。

### 接收者适配关键边界验收清单

为确保三层次序、字段指针读取与规格层 `AsCell` 互不侵蚀，实现验收应独立覆盖以下八项场景：

| 测试编号 | 场景描述 | 预期行为 |
|---|---|---|
| 1 | `**Counter` 调用 `fn read(*self)` | 沿内建解引用一层直达 `*Counter`，不复制 `Counter` |
| 2 | `A.as(B).as(C)` 调用 `B` 与 `C` 均有的同名方法 | 优先命中 `C`（最后附加视角），且直接走 `A <-> C` 双向 cast |
| 3 | `let f = p.value;` vs `let v: u32 = p.value;` | 前者保留 `*u32`，后者对 `Copy` 类型触发单步内建读取 |
| 4 | `let v: NonCopy = p.field;` | 静态拒绝，禁止自动搬出非 `Copy` 字段 |
| 5 | 同形态两 trait 分别提供 `f(self)` 与 `f(*self)` | 报告同级歧义，不凭“少取一次址”消歧 |
| 6 | 高优先视角唯一命中但实参类型不匹配 | 直接报告该候选的实参错误，不回退到低优先视角 |
| 7 | 规格上下文 `modify(self)` 传入 `*Slice<T>` vs `self.*` | 前者停在最浅层走 `*T` 的 `AsCell`，后者走 `Slice<T>` 的 `AsCell` |
| 8 | 自循环或发散 `Deref` 包装类型（如 `Wrap<T> -> Wrap<Wrap<T>>`） | 命中循环诊断或展开预算上限并报错，不把预算耗尽当作“无成员”回退 |

### 接收者适配与隐式读取的降码对照

下面以概念伪代码展示前端将高层表面语法展开为确定性中间步骤后的执行次序（均保持接收者单次求值）：

```text
-- 例 1：outer: **Counter 上调用 outer.read()（签名 fn read(*self) -> u32）
let tmp0: **Counter = outer;        -- 接收者恰好求值一次
let tmp1: *Counter = tmp0.*;        -- 内建解引用 1 层，已满足 *self，不拷贝 Counter
Counter.read(tmp1)                  -- 调用选定入口

-- 例 2：let snapshot: u32 = pointer.value;（pointer: *Counter，目标明确为 u32 且 u32 :- Copy）
let field_ptr: *u32 = pointer.value; -- 第 1 步：指针字段投影产生字段指针
let snapshot: u32 = field_ptr.*;     -- 第 2 步：明确 Copy 目标触发单步内建读取
```
