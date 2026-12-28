# 跨阶段值传递

**语言：** [English](../../../../docs/comptime/quoting-and-splicing.md) · 简体中文

## Intro

在 Flurry 中，编译时（comptime）与运行时（runtime）是两个相互独立的执行世界：它们运行在不同的执行器上，拥有各自的地址空间、对象内存布局、资源生命周期与类型集合。例如，编译期可以自由操作任意精度整数 `Integer`、精确有理／十进制浮点 `Float`、类型对象 `Type` 以及无指针值引用语义下的 `meta.List<T>`；而目标程序运行在具体机器 ABI 之上，使用定宽机器整数（如 `i32`、`u64`）、机器浮点、内存指针与显式分配器。

因此，当一个在编译期算出的值需要进入运行时程序时，不能指望编译器把宿主内存中的字节直接拷贝到目标可执行文件中。跨阶段值传递必须通过明确的契约完成两件事：

1. **确定运行时目标类型**：说明该编译期值在目标程序中应呈现为何种运行时类型（`RuntimeTarget`）。
2. **保留或物化构造过程**：确定目标值在运行时如何被构造出来——有些值可以直接折叠为静态只读常量，另一些值则必须保留为运行时的初始化调用。

知道某个输入来自编译时，本身并不足以断言它进入运行时是“零成本”的；转换的真实代价由该类型对应的转换契约与具体实例决定。

## 语法

在源码表面上，普通值从 comptime 进入 runtime **不要求统一的显式 splice 语法运算符**；当一个编译期值出现在期望运行时值的位置时，编译器依据目标类型的 `Splice` 协议接入转换。以下接口定义了普通值跨阶段转换的标准契约；声明、关联类型与参数形式沿用[全局语法](../../../../docs/grammar/syntax)：

```flurry
trait Splice {
    assoc RuntimeTarget: Type;
    fn splice(comptime data: Self) -> RuntimeTarget;
}
```

与之直接配合的相关局部语法形式如下：

```text
comptime_parameter -> comptime parameter
lift_type -> lift expr
```

各核心构造的职责区分如下：

| 语法／接口 | 所属机制 | 作用 |
| --- | --- | --- |
| `trait Splice` | 普通值跨阶段转换协议 | 将 comptime 阶段的 `Self` 值转换为 runtime 阶段的 `RuntimeTarget` 值 |
| `comptime parameter` | 函数参数阶段标注 | 要求实参在编译期确定；参数本身在运行时调用约定中被擦除 |
| `lift expr` | 类型层级的阶段提升 | 将运行时类型表示带入编译时类型操作（常见于运行时依赖类型与 `quote` 参数） |
| `'(...)` / `~<...>` | CMTT 代码引用与拼接 | 操作类型为上下文模态代码值的程序片段，见 [CMTT](../cmtt/index.md) |

`quote` 的代码表示与 contextual modal 类型规则属于代码引用与程序构造机制；普通数据值的 `Splice` 转换遵循独立的协议，不依赖于在这里展开 CMTT 的完整表面语法。

## 正式定义

### 类型在两阶段中的三种关系

按编译期与运行期的存在方式，Flurry 中的类型与值跨阶段使用时可分为三类：

| 情形 | 跨阶段使用规则 | 典型例子 |
| --- | --- | --- |
| **类型仅在 comptime 存在** | 其值要进入 runtime 时，必须转换到某个合法的运行时目标类型 `RuntimeTarget`；若无对应目标类型或未实现 `Splice`，则禁止直接流入 runtime | `Integer`、`Float`、`Type`、`meta.Object` |
| **类型在两阶段都有对应物** | runtime 一侧表现为该类型的 proxy 表示，按该类型的 `Splice` 与物化规则在目标程序中构造对应值 | `bool`、`u8`..`u64`、`i8`..`i64`、`str`、`Symbol`、满足条件的普通 `struct`/`enum` |
| **结果只作为 comptime 输入使用** | 仅参与类型计算、分支选择、属性元数据或下游 `comptime` 参数；不因参与计算就要求具有任何 runtime 表示或 `Splice` 实现 | 传递给 `inline if` 的条件、传给范式头的 `Type` 或 `meta.List<Type>` |

上述分类是跨阶段分析的通用依据。关于整数字面量与浮点字面量在两阶段之间的具体形成与目标域推断规则，见[字面量](../basics/literals.md)与[编译时计算](./index.md#泛型浮点字面量的形成阶段)。

### `Splice` 是普通的 runtime 方法

理解 Flurry 跨阶段值传递最关键的一点在于：**`Splice.splice` 属于默认 runtime phase 的普通 runtime 方法**，而非 `comptime fn`。

```flurry
trait Splice {
    assoc RuntimeTarget: Type;
    fn splice(comptime data: Self) -> RuntimeTarget;
}
```

这一签名精确表达了它的两阶段执行模型：

1. **输入在编译期绑定**：参数 `comptime data: Self` 在编译期确定，用于实例化该次转换对应的 `splice` 方法体。
2. **输出在运行期构造**：实例化完成后，`comptime data` 参数从运行时调用约定中擦除，剩下的函数体按普通 runtime 方法执行，返回 `RuntimeTarget` 类型的运行时值。
3. **实例化不等于编译期求值完毕**：不能把“完成 `Splice.splice` 的实例化”误解为“已经在编译期把整个转换函数体执行完毕”。
   - 如果实例化后的函数体只包含纯静态数据构造，编译器在保持可观察行为不变的前提下，可以将其直接物化为目标程序的静态只读常量区或立即数；
   - 如果实例化后的函数体包含运行时分配、系统调用、状态初始化或不可折叠的运算，编译器必须保留这些 runtime 操作并在程序执行到该点时实际运行。
4. **表示隔离**：一个 comptime 源值能够安全地存放在编译器的 `ComptimeVm` 中，并不意味着其宿主内存地址、内部槽位标识或指针图可以原样复制到目标程序。跨阶段交付的结果必须完全满足 `RuntimeTarget` 在目标架构上的表示、对齐、布局与初始化不变量。

### 有限自动派生（Limited Auto-Derivation）

`Splice` 是显式名义 trait，不是对所有类型无条件开放的隐式能力。为了减少日常数据结构的样板代码，Flurry 允许对指定的复合类型——包括 `struct`、`enum`、`union` 和 `closure`——在满足严格条件时提供**有限自动派生**：

| 判定类别 | 条件详情 |
| --- | --- |
| **满足自动派生的前提** | 1. 所有字段、枚举变体载荷或闭包捕获都各自满足相应的 `Splice` 转换条件；<br>2. 可以按目标类型规则建立合法、完整初始化的 `RuntimeTarget` 布局与构造过程。 |
| **自动派生的明确拒绝情形** | 1. **共享引用或活动值引用**：comptime 内部存储引用与跨节点共享身份不能隐式扁平化为目标字节；<br>2. **循环结构**：包含自引用或环状对象图的结构无法通过无界递归静态展开；<br>3. **未初始化字段**：含未初始化槽位的部分构造值违反目标初始化契约；<br>4. **带 `Drop` 的字段**：析构逻辑与资源获取在编译期与运行期具有不同归属，不能自动猜想如何迁移资源所有权。 |

- **自动派生失败不等于禁止显式实现**：自动派生采取保守策略，仅意味着编译器不会替开发者猜测转换语义，并不禁止开发者为该类型编写显式 `impl Splice for MyType`。显式实现只要满足 `RuntimeTarget` 的类型规则、资源契约与普通 trait 一致性检查，同样完全合法。

#### 自动派生逐项判定对照

下表以具体数据形态说明编译器对有限自动派生的接受与拒绝边界：

| 类型形态 | 是否允许自动派生 `Splice` | 判定理由与替代方案 |
| --- | --- | --- |
| 仅含机器标量与 `bool` 的普通 `struct` | 允许 | 每个字段均有确定 `RuntimeTarget` 且无资源析构或共享别名 |
| 仅含可 `Splice` 载荷变体的普通 `enum` | 允许 | 判别tag 与各变体载荷均可静态建立合法运行时布局 |
| 仅按值捕获可 `Splice` 数据的普通闭包 | 允许 | 捕获环境可按值物化为合法运行时闭包环境 |
| 含 `Integer` / `Float` 字段的 `struct` | 不自动派生（除非显式指定目标映射） | 需明确指定目标定宽类型与溢出边界，应编写显式 `impl Splice` |
| 含活动值引用或共享引用图的结构 | 拒绝 | 编译期内部槽位身份无法原样映射为目标进程内存地址 |
| 自引用或环状数据结构 | 拒绝 | 无法在有限步骤内静态展开对象图 |
| 含未初始化字段的结构 | 拒绝 | 违反目标运行时类型的完备初始化不变量 |
| 含 `Drop` 字段的结构 | 拒绝 | 编译期与运行期资源获取与析构归属不同，须显式实现构造逻辑 |

### `quote`、`lift` 与数据跨界的严格边界

在接触元编程时，容易混淆“引用运行时代码”与“读取运行时数据”。Flurry 在以下三个层面维持清晰边界：

1. **单向数据边界不可突破**：运行时的实际数据值在编译期尚未存在，任何机制（包括 `quote`、`lift`、`defer` 或 `comptime` 块）都不能在编译期读取未来运行时的内存值。
2. **`quote` 操作的是代码／符号表示**：`quote` 表达式与参数看似引用了运行时变量，但它实际操作的是可在编译期合法持有的符号、环境绑定或上下文模态代码值，而非运行时内存中的具体比特。持有某段运行时代码的表示，不等于已经执行了这段代码。
3. **`lift` 服务于类型层面的阶段提升**：`lift T` 将运行时类型表达式的表示提升到编译时类型操作层面（例如运行时依赖类型中携带的句柄约束）。
4. **代码拼接与普通值 `Splice` 分属不同协议**：
   - 受 [CMTT](../cmtt/index.md) 约束的代码引用（`'(...)`）与拼接（`~<...>`）操作的是带上下文契约的代码值，其本身属于 comptime 值，遵循上下文替换与代码接入规则，与普通数据的 `Splice` 协议相互独立；
   - 参数化代码的 [quote fn](../functions/inline-and-quote.md) 保证接入，contextual 输入使用 `implicit quote`；
   - [template](../functions/templates.md) 用于复用签名或在明确上下文下接入正文；
   - `quote fn` 绝不会因为其操作的代码描述属于编译期，就自动变成 `comptime fn`。

下表对比了普通值跨阶段传递与 CMTT 代码拼接的核心区别：

| 维度 | 普通值 `Splice` | CMTT 代码引用与拼接（`'(...)` / `~<...>`） |
| --- | --- | --- |
| 源值性质 | 编译期数据值（数值、字符串、配置结构体等） | 带上下文类型 `<Γ \|- T>` 的程序片段 |
| 转换协议 | 名义 `trait Splice`（runtime phase 方法） | 内置模态类型规则与上下文替换 |
| 表面语法 | 出现在 runtime 值位置时按协议接入 | 显式引用 `'(...)` 与显式拼接 `~<...>` |
| 典型用途 | 把编译期算出的查找表、常量、配置对象交付给运行时 | 生成带绑定、控制流或特化表达式的目标代码 |

## 常见示例

### 常量算术结果流入运行时

```flurry
fn print_total() {
    println("{}", 1 + 23);
}
```

子表达式 `1 + 23` 没有运行时依赖，优先在 comptime 求值为编译期 `Integer` 值 `24`。由于它需要作为实参传给运行时 `println`，编译器按对应目标类型的跨阶段规则将其交付给运行时打印；打印操作本身仍在运行时发生。

### 编译时参数擦除与值跨界区分

```flurry
fn choose_value(comptime first: bool, left: i32, right: i32) -> i32 {
    inline if first {
        left
    } else {
        right
    }
}
```

这里 `first` 仅用于在编译期实例化阶段选择控制流分支，从未进入运行时数据流。生成的运行时实例直接擦除 `first`，只接收 `(left: i32, right: i32)`。这与通过 `Splice` 把一个编译期对象构造为运行时返回值是完全不同的两件事。

### 显式实现 `Splice` 表达受控转换

当一个仅在编译期使用的描述类型（例如包含任意精度 `Integer` 的规格描述符）需要转换为定宽运行时结构体时，可以显式实现 `Splice`：

```flurry
struct ComptimeRangeSpec {
    min_val: Integer,
    max_val: Integer,
}

struct RuntimeRange {
    min_val: i64,
    max_val: i64,
}

impl Splice for ComptimeRangeSpec {
    assoc RuntimeTarget: Type = RuntimeRange;

    fn splice(comptime data: Self) -> RuntimeRange {
        RuntimeRange {
            min_val: data.min_val,
            max_val: data.max_val,
        }
    }
}
```

当 `ComptimeRangeSpec` 在编译期构造并交付给期望 `RuntimeRange` 的运行时位置时，`Splice.splice` 依据具体的 `data` 实例化，验证 `min_val` 与 `max_val` 都在 `i64` 合法表示范围内，并生成对应的 `RuntimeRange` 构造。

### 带运行时副作用的 `Splice` 实例：常量折叠边界

下面的例子说明为什么 `Splice.splice` 是普通 runtime 方法，以及编译器何时**不能**将其折叠为静态数据：

```flurry
struct CounterInit {
    seed: u32,
}

struct LiveCounter {
    current: u32,
}

fn record_init(seed: u32) -> u32 {
    println("init counter with seed {}", seed);
    seed
}

impl Splice for CounterInit {
    assoc RuntimeTarget: Type = LiveCounter;

    fn splice(comptime data: Self) -> LiveCounter {
        let initial = record_init(data.seed);
        LiveCounter { current: initial }
    }
}
```

当 `CounterInit { seed: 7 }` 在编译期构造并交付给运行时变量时：
- `data.seed` 在编译期确定为 `7`，`comptime data` 参数从 `splice` 的运行时签名中擦除；
- 但方法体中调用了产生运行时 I/O 副作用的 `record_init(7)`，因此实例化后的 `splice` 必须在程序运行到该点时实际调用 `record_init(7)` 并构造 `LiveCounter`，绝不能因输入来自编译期就静默跳过打印操作。

### 跨阶段值传递与相关规范的协作边界

| 关联规范 | 交互关系 |
| --- | --- |
| [字面量](../basics/literals.md) | 规定 `Integer`、`Float` 与字符串字面量在两阶段中的形成规则与目标数值域推导 |
| [Trait 的 comptime/runtime 两相](./the-comptime-phases-of-traits.md) | 阐明为何 `Splice` 属于默认 runtime phase，即使其形参带有 `comptime data: Self` |
| [CMTT](../cmtt/index.md) | 规定带上下文模态类型 `<Γ \|- T>` 的代码引用 `'(...)` 与拼接 `~<...>`，独立于普通值 `Splice` |
| [Inline 与 quote fn](../functions/inline-and-quote.md) | 规定参数化代码接入与 `implicit quote` 上下文捕获，不将 `quote fn` 混同为 `comptime fn` |

### 明确的拒绝边界

以下情况在编译期直接拒绝，不会静默降级或按宿主内存布局透传：

```flurry
-- 拒绝 1：仅编译期类型 Type 没有运行时数据表示，不能直接作为 runtime 返回值
fn bad_return_type() -> Type {
    i32
}

-- 拒绝 2：精确 Integer 不能直接作为普通 runtime 函数的返回类型
fn bad_return_integer() -> Integer {
    1 + 2
}

-- 拒绝 3：comptime 块不能读取运行时参数的实际值
fn bad_read_runtime_in_comptime(x: i32) -> i32 {
    const doubled = comptime { x + x };
    doubled
}
```

## 与 Rust / Zig / C / C++ 的关键差异

| 对照语言 | 对应机制与差异 |
| --- | --- |
| Rust | 常量求值（`const` / `const fn`）直接产出常量上下文允许的同一类型值，无独立的跨阶段构造 trait；Flurry 通过携带 `comptime` 输入的普通 runtime 方法 `Splice.splice` 显式建模跨阶段类型转换与构造。[Rust 常量表达式](https://doc.rust-lang.org/reference/const_eval.html#constant-expressions) |
| Zig | 编译期求值得到的值可在满足类型规则时直接用于运行时代码生成；Flurry 为普通值从 comptime 跨越到 runtime 确立了显式的名义 `Splice` trait 契约与保守自动派生边界。[Zig comptime](https://ziglang.org/documentation/master/#comptime) |
| C11 | 标准语言无对等的跨阶段类型转换协议；实际工程中通常将静态初始化数据表与普通运行时构造函数手动组合。[C11 草案 §6.7.9](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf) |
| C++ | 常量表达式求值与普通构造函数可在各自允许的语境中组合使用；Flurry 将转换输入严格固定在 `comptime` 阶段，同时将转换方法本身保持在 `runtime` 阶段实例化执行。[C++ 常量表达式](https://eel.is/c++draft/expr.const) |

## 运行时实现设计引导

### 执行转换实例

目标程序与运行时后端按以下契约执行经过 `Splice` 转换的结果：

1. **获取实例化后的转换体**：接收已完成实例化的 `Splice.splice` 方法体；其中的 `comptime data` 参数已被用于特化方法体并从运行时调用约定中擦除。
2. **执行必要的运行时操作**：执行残余方法体中的运行时计算与构造逻辑，生成 `RuntimeTarget` 值。
3. **交付与资源接管**：将结果交付给消费它的运行时表达式，严格遵守 `RuntimeTarget` 的初始化顺序、移动语义与析构（`Drop`）契约。

**语义保持的常量物化**：当且仅当编译器能够证明某次 `Splice.splice` 实例不含可观察运行时副作用且结果可完全静态表示时，才可以将其折叠为静态只读数据或直接内联构造。绝不能仅仅因为 `data` 在编译期已知，就擅自删除方法体中的运行时副作用（例如日志记录、外部初始化或运行时分配）。

**核心不变量**：
- 目标程序绝不能将 `ComptimeVm` 宿主进程的内存地址当作自身的有效对象地址使用。
- 跨阶段转换的运行时代价完全由具体 `Splice` 实例的残余代码决定，规范不承诺普遍的 $O(1)$ 时间复杂度或零内存分配。

## 编译器实现引导

### 跨界降码流程

编译器在 elaboration 与 IR 降码过程中按以下五步处理普通值跨阶段流转：

1. **判定是否真正跨界**：识别编译期表达式的结果是否实际流入 runtime 数据流。仅用于类型注解、范式头参数、属性对象、`inline` 条件或下游 `comptime` 形参的结果停留在编译期，不触发 `Splice` 转换。
2. **解析 `Splice` 契约**：根据源值的静态类型与消费位置的目标类型约束，查找唯一适用的 `Splice` 实现并核对其关联类型 `RuntimeTarget`。
3. **实例化普通 runtime 方法**：将已求值的 comptime 源值作为 `comptime data` 实参绑定到 `Splice.splice`，完成该方法体的实例化与目标表示校验。
4. **接入 runtime IR 与合法物化**：将实例化后的调用或残余体接入 runtime IR。若残余体满足纯常量物化条件，则执行保持可观察语义的静态数据物化或常量折叠。
5. **失败诊断**：若找不到合法 `Splice` 实现、`RuntimeTarget` 与期望类型不兼容、目标表示无法在目标架构上合法建立，或实例化过程中发生错误／预算耗尽，必须立即报告编译错误，明确指出源编译期表达式、触发跨界的位置以及失败的 `Splice` 实现。

### 自动派生判定算法

对进入有限自动派生范围的聚合类型（`struct`、`enum`、`union`、`closure`），编译器按以下保守步骤判定是否可生成 `Splice` 实现：

1. **结构枚举**：遍历类型定义的所有字段、枚举变体载荷或闭包捕获槽位。
2. **成员能力递归核查**：逐项检查每个成员是否具备合法的 `Splice` 能力及确定的 `RuntimeTarget`。遇到信息不足、未决泛型参数或未知类型时，必须停止或等待，严禁以“原始字节拷贝（memcpy）”冒充跨阶段证明。
3. **拒绝条件扫描**：检查是否存在任一自动派生禁止项——包括共享引用／活动值引用、递归或环状结构引用、未初始化字段以及携带 `Drop` 实现的字段。命中任一项即拒绝自动派生并说明具体触发字段或捕获项。
4. **目标布局与构造验证**：校验以各成员 `RuntimeTarget` 组装出的目标聚合是否满足目标架构的布局、对齐与初始化规则。
5. **生成与一致性检查**：全部条件满足后，生成对应的 `Splice` 实现并将其纳入所在作用域的 coherence 检查体系，防止与手写实现产生重叠冲突。

**复杂度与终止性保护**：对有限已知结构的单层遍历时间复杂度与成员数量成线性关系 $O(m)$；该上界不包含成员递归实例化、自定义 `Splice` 执行或目标布局计算的开销。编译器必须对嵌套派生维护访问集合与预算上限：一旦检测到类型递归环或资源耗尽，立即终止当前派生尝试并报错，绝不允许无限展开或伪造派生成功。
