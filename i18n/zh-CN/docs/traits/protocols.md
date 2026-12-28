# 语法协议与能力入口

**语言：** [English](../../../../docs/traits/protocols.md) · 简体中文

## Intro

语法糖、运算符重载与自定义字面量如果缺乏统一的接口契约，就会让同一段语法在不同类型上呈现出难以预测的求值顺序、错误传播或隐式转换行为。Flurry 采用**语法协议（syntax protocols）**的设计：将语言表面语法（如二元/一元运算符、字面量后缀、解引用与取址、下标、模式视图以及错误与代数效应 handler）明确映射到受检的 trait 入口，从而保证每一种语法形式都兼具一致的控制流语义与强类型契约检查。

在这一分工模型中，**语法规则**与**trait 实现**各司其职：
- 语法规则决定该操作需要查询哪一个协议 trait、操作数的求值次序、短路或控制流结构、行消去与资源清理边界；
- Trait implementation 负责为具体类型提供实际运算或处理行为。

因此，为某种语法操作成功查找到一份 trait 方法实现，绝不会自动证明整段控制流、资源生命周期或行消去关系均已合法。

## 语法

~~~text
literal_suffix -> (integer | float | char | str) id
handler_application -> expr.use(expr)
deref -> expr.*
refer -> expr.ref
normal_form_head_application -> expr<argument*>
~~~

各项语法操作的完整文法与词法细节仍由对应专题文档规定（如[运算符与后缀协议](../basics/operators.md)、[字面量](../basics/literals.md)、[错误处理](../algebraic-effect-and-delimited-continuation/error-handling.md)与[代数效应](../algebraic-effect-and-delimited-continuation/algebraic-effect.md)）。本章只规范这些语法形式如何接入 trait 协议解析管线，绝不用一个大而化之的“通用调用重载”来抹平不同语法操作各自独立的求值规则。

## 正式定义

### 共同查询

所有通过 trait 协议接入的语法操作共享同一条解析主线：首先依据语法形式确定协议 trait 的编译环境绑定身份、操作主体、已知语义实参与待推断参数；随后交由标准的[实现选择与结构索引](implementation-resolution.md)和[替换与依赖交付](../type/substitution-inference.md)管线取得唯一合法入口与环境。

该共同查询遵守三条核心不变量：
1. **协议身份由编译环境绑定**：只有绑定到语言内置协议身份的 trait 才具备对应语法含义；用户在普通模块中声明一个碰巧也叫 `Add` 或 `Deref` 的普通 trait，绝不会自动接管 `+` 或 `.*` 运算符。
2. **关联项不伪造可信证明**：协议实现提供的关联项（例如 `assoc Output: Type`）用于推导后续表达式类型，但普通 trait 实现的声明绝不能凭空伪造类型相等、错误/效应行消去或内存有效性证明。
3. **成员简写沿普通组合路径解析**：带有尖括号实参的普通成员简写（例如 `student.serialize<.json>()`）由普通的“成员投影 + 范式头应用 + 函数调用”三步组合而成。当成员来源被确定为参数化接口 `Serialize` 时，`.json` 直接应用到该接口的开放参数上，再调用普通的 `serialize` 方法；如果方法自身另带泛型参数入口，则按该成员的实际契约处理。若来源无法唯一确定，调用方应使用显式接口视角（`student.as(Serialize<.json>).serialize()`），语言绝不为序列化或某一特定库增设专属 AST 节点。

### 字面量转换

带后缀字面量（如 `32px`、`500ms`、`"abc"re`）将字面量基础主体 `S`、后缀 `Symbol`（例如 `.px`）以及期望结果类型 `R` 共同组成协议查询：

~~~text
LiteralInto<suffix, R> for S
~~~

字面量转换遵循以下规则：
- **目标类型 `R` 的来源**：`R` 可以由外围上下文的期望类型直接提供（如 `let width: Pixel = 32px;`），也可以在上下文未指定时作为本次查询的新建推断元变量参与求解；各候选实现针对 `R` 的试探替换必须严格隔离。
- **同后缀多结果并存**：同一个后缀（如 `.ms`）允许对应多个不同的结果类型 `R1`、`R2`，因为 `LiteralInto<.ms, R1>` 与 `LiteralInto<.ms, R2>` 属于两个不同的完整接口实例。只有当目标上下文无法唯一确定合法结果类型时，编译器才报告该次字面量使用存在歧义。
- **值域与格式契约归属方法**：后缀语法本身不硬编码检查 `Pixel` 的数值范围或某个字符串的内部格式，这些合法性约束由具体 `literal_into` 转换方法自身的前置条件、错误行或编译期验证契约负责。

### 处理能力

Flurry 的能力处理（handling capability）系统由 **trait 协议**与 **elaboration** 协同完成（详见[处理能力](../algebraic-effect-and-delimited-continuation/handling-capability.md)）：trait 负责描述处理入口的参数与返回签名，具体 `impl` 提供处理逻辑，而 elaboration 负责把选定的入口连同其依赖环境精确接入错误分支或效应分支位置。

- **错误处理能力**：错误处理入口接收已经确定的错误类型 `E`，并交付处理位置要求的结果类型 `R`。Handler 自身在执行过程中产生的真实副作用、新抛出的错误以及所依赖的运行时环境，全部必须计入整体计算摘要。处理掉某个错误标签 `E` 绝不意味着剩余错误行中的其他错误自动消失；反之，handler 自身新抛出的错误类型同样会进入处理后的剩余错误行。
- **代数效应处理能力**：效应处理除了通过 trait 解析获得处理入口与环境外，还必须完整保留目标 operation 的完整实例参数、occurrence 层次以及续体恢复（`resume`）约束。操作结果、被处理主体的返回结果以及整个 handler 的最终结果必须分别检查。Trait resolution 永远只负责提供入口与环境，绝不能替代行分解、续体恢复包装与资源清理检查。

### 协议分工

下表汇总了 Flurry 各主要语法操作对应的 trait 协议连接点，以及仍由各自操作专题独立规定的核心语义边界：

| 操作 | Trait 连接点 | 由操作主题规定的部分 |
|---|---|---|
| 算术、比较、连接、移位、布尔组合 | 对应操作能力的实现与替换（`Add`/`Sub`/`Mul`/`Div`/`Rem`/`Lt`/`Gt` 携带 `.postfix: str`，空后缀 `<`/`>` 走 `Ord`，详见[运算符与后缀协议](../basics/operators.md)） | 实参求值顺序、短路语义、结果契约 |
| `.*`、`.ref` | `Deref`、`Reference` | 内存访问合法性、目标身份与接收者适配次序 |
| 下标与空间应用 | `Index`、`SpaceApply` | 参数形式、优先关系与越界/失败传播 |
| Pattern view | 所需 phase、关联项与视图入口 | 变量绑定、依赖次序、匹配失败与穷尽覆盖 |
| 变参收集、隐式传参 | 明确的收集/隐式协议及参数来源 | 实参求值次数、临时对象生命周期与来源描述 |
| 字面量后缀 | `LiteralInto` | 字面量词法范围及转换函数自身契约 |
| Splice（`~<...>`） | 对应跨阶段实例及 phase | 跨阶段输入冻结、proxy 与结果类型 |
| Error / effect handler（`.use(...)`） | 分支处理能力及环境 | 行消去、作用域、续体恢复与退出清理 |

需要守住一条总原则：**语言不存在“某个协议找不到实现，就随意改按另一种语法含义试探”的通用回退规则**。候选缺失、要求尚未证明（未决）以及已选方法在运行/求值期失败，三者属于不同层次的语义事件，必须分别处理与诊断：

| 失败情形 | 发生阶段 | 规范处理方式 | 禁止行为 |
|---|---|---|---|
| 协议候选缺失 | 编译期实现解析 | 直接报“类型未实现对应协议接口”诊断 | 静默改按其他语法含义或无约束鸭子类型重试 |
| 约束或类型实参未决 | 编译期实现解析 | 泛型定义端按 `ordinary` 边界保留未决；闭合实例化时仍未决则报歧义/未决错误 | 按实现声明顺序、导入顺序或先到先得挑一个候选 |
| 同缀/同算符多候选歧义 | 编译期上下文推断 | 要求调用方显式标注结果类型、操作数类型或 `.as(...)` 视角 | 在无上下文时任意固定第一个匹配的 `R` 或 `Rhs` |
| 选定方法前置契约失败或运行期抛错 | 编译期验证或运行时 | 按该方法自身的验证失败、错误行或效应行正常报告/传播 | 因契约或运行失败而回退改选另一份低精度实现 |

### 成员简写与显式接口视角的等价展开

下表展示带参数化 trait 的成员简写如何严格分解为普通语法组合，而非特设语法规则：

| 源码写法 | 规范分解步骤 | 歧义时的消歧方式 |
|---|---|---|
| `student.serialize<.json>()` | 1. 投影 `student.serialize` 固定来源为参数化 `Serialize`；2. 将 `<.json>` 应用到 `Serialize` 的开放参数；3. 调用选定实现的 `serialize` 方法 | `student.as(Serialize<.json>).serialize()` |
| `student.as(Serialize<.json>).serialize()` | 直接锁定完整接口实例 `Serialize<.json>`，再解析并调用其 `serialize` 方法 | 已完全显式，无跨 trait 歧义 |
| `value.decode<.utf8>()`（若方法自身也有泛型参数） | 接口开放参数与方法自身泛型参数按各自声明契约依次匹配，不混为一谈 | 分别在 `.as(Trait<...>)` 与方法调用处提供参数 |

## 常见示例

### 算术协议的输入与关联结果

算术协议将右操作数类型（`.Rhs`）声明为接口参数，并将运算结果声明为关联类型 `Output`，不强制要求左操作数、右操作数与结果三者类型相同。下例使用 `builtin` 提供的 `Add` 协议：

~~~flurry
struct Flag {
    enabled: bool,
}

impl Add<.Rhs = bool> for Flag {
    assoc Output: Type = bool;

    fn add(self, rhs: bool) -> bool {
        self.enabled or rhs
    }
}

fn enabled() -> bool {
    Flag { enabled: false } + true
}
~~~

这里的 `+` 查询 `Flag` 对 `Add<.Rhs = bool>`（缺省 `.postfix = ""`）的实现，并通过关联项 `Output` 确定整个表达式的类型为 `bool`。左右操作数严格按源码从左到右顺序各求值一次，再传入选中的 `add` 方法。方法自身的前置契约、执行阶段、错误行与效应行继续完全适用，运算符中缀写法不豁免任何一项检查。

#### 七个空白分隔二元算符的后缀协议

`<`、`>`、`+`、`-`、`*`、`/`、`%` 这 7 个空白分隔二元算符均支持携带 `0..=4` 个后缀字符（合法后缀字符集为 `<>-+/*%^&!#.|`），编译器将后缀字符串直接作为 `.postfix: str` 实参传入对应的协议 trait：

| 表面运算符示例 | 解析到的协议查询 | 标准语义约定 |
|---|---|---|
| `a + b` | `Add<.postfix = "", .Rhs = B>` | 普通加法 |
| `a ++ b` | `Add<.postfix = "+", .Rhs = B>` | 拼接（统一替代原有独立的 `Concat` 协议） |
| `a +% b` | `Add<.postfix = "%", .Rhs = B>` | 回绕（wrapping）加法 |
| `a +\| b` | `Add<.postfix = "\|", .Rhs = B>` | 饱和（saturating）加法 |
| `a +. b` | `Add<.postfix = ".", .Rhs = B>` | 逐元素广播（broadcast）加法 |
| `a << b` / `a <<< b` | `Lt<.postfix = "<", .Rhs = B>` / `Lt<.postfix = "<<", .Rhs = B>` | 非空后缀专用移位/循环左移 |
| `a >> b` / `a >>> b` | `Gt<.postfix = ">", .Rhs = B>` / `Gt<.postfix = ">>", .Rhs = B>` | 非空后缀专用移位/循环右移 |
| `a < b` / `a > b` | `Ord`（空后缀不走 `Lt`/`Gt`） | 常规序比较 |

编译期对应的 `ComptimeAdd`、`ComptimeSub`、`ComptimeMul`、`ComptimeDiv`、`ComptimeRem`、`ComptimeLt`、`ComptimeGt` 同步携带 `.postfix: str` 参数。完整后缀规则与优先级见[运算符与后缀协议](../basics/operators.md)。

下例展示如何为一个自定义文本标签类型实现 `++` 拼接后缀协议：

~~~flurry
struct Tag {
    code: u32,
}

impl Add<.postfix = "+", .Rhs = Tag> for Tag {
    assoc Output: Type = Tag;

    fn add(self, rhs: Tag) -> Tag {
        Tag { code: self.code + rhs.code }
    }
}

fn combine_tags() -> u32 {
    let merged = Tag { code: 10 } ++ Tag { code: 20 };
    merged.code
}
~~~

#### 操作数上下文推导规则

协议解析同时支持左右操作数的双向类型上下文传递：

1. **左操作数从上下文取得类型**：例如在 `7 / right()` 中，若 `right()` 返回 `i32`，左侧整数字面量 `7` 先根据上下文取得 `i32` 类型，再查询已绑定的除法协议；而最终关联 `Output` 仍不必强制等于 `i32`。由块表达式、条件分支或 `match` 产出的字面量遵循完全相同的规则。语言不默认假定有符号除法或余数的舍入方向：缺少适用协议时仍直接拒绝，无符号整数已有的内建运算则保持各自既有契约。获取上下文类型与选择协议均在编译期完成，绝不会在运行时重复求值操作数。
2. **右操作数从协议约束或唯一实现取得上下文**：当右侧表达式需要期望类型才能解析（例如裸枚举变体 `.ready` 或匿名闭包）时，已成立的协议约束或当前唯一适用的实现可以为其提供目标类型上下文，并且该上下文可以顺畅透传进入块、条件分支与泛型调用：

~~~flurry
enum Choice {
    ready,
    other,
}

impl Add<.Rhs = Choice> for u8 {
    assoc Output: Type = bool;

    fn add(self, rhs: Choice) -> bool {
        self == 9 and (rhs match { .ready => true, .other => false })
    }
}

fn identity(value: T) -> T where T { value }

fn ready(value: u8) -> bool {
    value + identity(.ready)
}
~~~

在此例中，`identity(.ready)` 中的 `.ready` 借助 `u8` 上唯一的 `Add<.Rhs = Choice>` 协议实现取得了 `Choice` 类型上下文。若存在多个尚未排除的候选 `Rhs` 类型，调用方必须通过显式类型标注或限定枚举构造（如 `Choice.ready`）消除歧义，编译器绝不按实现的声明顺序任意挑选。对于内建标量算术，数字字面量仍优先从标量操作数取得上下文；只有当枚举或闭包与该标量上下文明确判定为不兼容时，才继续查询用户协议上下文。类型检查阶段的多分支试探绝不会引起运行时重复求值；同时，未知名称、契约检查失败或求解预算耗尽，均绝不构成改选另一份协议实现的理由。

### 一元运算的关联结果

前缀一元取负 `-value` 映射到 `Neg.neg`，逻辑/逐位取反 `not value` 映射到 `Not.invert`。两者都不带右操作数参数，方法接收按值传递的 `self`，结果类型由关联类型 `Output` 指定：

~~~flurry
use builtin.Not;

impl Not for Flag {
    assoc Output: Type = bool;

    fn invert(self) -> bool {
        not self.enabled
    }
}

fn disabled() -> bool {
    not Flag { enabled: false }
}
~~~

沿用前文的 `Flag` 定义，`disabled()` 返回 `bool` 值 `true`。一元操作数按普通调用规则严格求值一次，方法声明的执行阶段、前置条件与效应均完整保留。内建数值取负、`bool` 与 `BitVec` 的 `not` 保持各自既有行为；此外，负数字面量（例如 `-128` 对应 `i8`）仍整体按目标数值类型检查，因此最小有符号整数不会因为先单独检查正数部分 `128` 超出 `i8` 范围而被误拒：

~~~flurry
fn min_signed_and_context_div(flag: bool) -> i32 {
    let lowest: i8 = -128;
    let lhs = if flag { 14 } else { 21 };
    let quotient = lhs / (7.as(i32));
    quotient + lowest.as(i32)
}
~~~

在 `min_signed_and_context_div` 中，`-128` 直接以整体负数字面量按 `i8` 检查通过；`lhs` 虽由 `if` 分支产出未标注类型的整数字面量，但与右侧 `i32` 结合执行除法时通过上下文取得 `i32` 类型并只求值一次，绝不会在类型试探阶段重复执行分支。

### 自定义像素后缀与同后缀多结果并存

下例为整数字面量注册 `.px` 后缀，使其在期望 `Pixel` 类型的上下文中直接构造像素值；同时演示同一个后缀对应不同结果类型时如何依靠目标上下文清晰消歧：

~~~flurry
struct Pixel {
    value: u32,

    fn new(value: u32) -> Self {
        Self { value: value }
    }
}

struct ScaledPixel {
    tenths: u32,
}

impl LiteralInto<.px, Pixel> for Integer {
    fn literal_into(comptime value: Integer) -> Pixel {
        Pixel.new(value.as(u32))
    }
}

impl LiteralInto<.px, ScaledPixel> for Integer {
    fn literal_into(comptime value: Integer) -> ScaledPixel {
        ScaledPixel { tenths: value.as(u32) * 10 }
    }
}

test {
    let width: Pixel = 32px;
    let scaled: ScaledPixel = 32px;
    println("{} {}", width.value, scaled.tenths);
}
~~~

输出 `32 320`。`LiteralInto<.px, Pixel>` 与 `LiteralInto<.px, ScaledPixel>` 是两个不同的完整接口实例，因此在同一实现世界中完全可以共存。第一条绑定由上下文提供 `R = Pixel`，第二条绑定提供 `R = ScaledPixel`，两者的后缀均为 `.px`、字面量基础主体均为 `Integer`。注意：`literal_into` 是 runtime phase 的普通函数，只是其形参 `comptime value: Integer` 在编译期参与实例化，`Pixel.new(...)` 仍按方法实际阶段执行。若同一作用域同时存在上述两份实现，而使用点又未给出目标类型上下文，编译器会明确报告歧义：

~~~flurry
-- 拒绝：缺少目标类型上下文且 .px 存在多个适用结果类型 R，报告字面量后缀歧义。
fn ambiguous_suffix() {
    let x = 32px;
}
~~~

### 拒绝：同名用户 trait 不接管内置运算符协议

协议身份由编译环境集中绑定，普通模块中声明的同名 trait 与内置协议毫无关系，不会触发运算符解析：

~~~flurry
-- 独立模块中自定义一个碰巧命名为 Add 的普通 trait：
trait Add
where .Rhs: Type = Self
{
    assoc Output: Type;
    fn add(self, rhs: Rhs) -> Output;
}

struct Counter {
    n: u32,
}

impl Add<.Rhs = Counter> for Counter {
    assoc Output: Type = Counter;
    fn add(self, rhs: Counter) -> Counter {
        Counter { n: self.n + rhs.n }
    }
}

-- 拒绝：`+` 只查询编译环境绑定的 builtin Add 协议，不查询上面同名的用户 trait。
fn bad_plus(a: Counter, b: Counter) -> Counter {
    a + b
}
~~~

### 通过接口恢复错误与剩余错误行传播

以下示例完整定义了错误处理能力接口 `HandleError`，并通过 `let handler handles LimitErr` 与 `.use(handler)` 接入错误恢复控制流：

~~~flurry
trait HandleError
where E, R
{
    fn handle_error(*self, value: E) -> R;
}

enum LimitErr {
    TooLarge(u32),
}

struct ClampTo {
    limit: u32,
}

impl HandleError<LimitErr, u32> for ClampTo {
    fn handle_error(*self, value: LimitErr) -> u32 {
        value match {
            .TooLarge(_) => self.limit,
        }
    }
}

fn checked_count(count: u32) -> !LimitErr u32 {
    if count <= 8 {
        count
    } else {
        error LimitErr.TooLarge(count)
    }
}

test {
    let handler handles LimitErr = ClampTo { limit: 8 }
    let result = checked_count(12).use(handler);
    println("count: {}", result);
}
~~~

输出 `count: 8`。此处的返回目标 `u32` 允许读取 `self.limit` 处的字段值，但这并不代表该函数能够返回任意泛型 `R`。整个错误恢复入口由 `HandleError<LimitErr, u32> for ClampTo` 兑现：当 `checked_count` 抛出 `LimitErr` 时，elaboration 将错误值路由至 `ClampTo.handle_error`；当 `checked_count` 正常返回成功值时，直接跳过 handler 并交付成功结果。

当被处理表达式的错误行包含多种错误，或者 handler 自身在恢复过程中也可能产生新错误时，剩余错误行必须严格反映“消去已处理错误 + 并入新产生错误”的精确行算术：

~~~flurry
-- 接续前文 LimitErr、ClampTo 与 HandleError 的声明。
enum ParseErr {
    EmptyInput,
}

enum AuditErr {
    LogFull,
}

struct AuditedClamp {
    limit: u32,
    can_log: bool,
}

impl HandleError<LimitErr, !AuditErr u32> for AuditedClamp {
    fn handle_error(*self, value: LimitErr) -> !AuditErr u32 {
        if not self.can_log.* {
            error AuditErr.LogFull
        } else {
            value match {
                .TooLarge(_) => self.limit.*,
            }
        }
    }
}

fn parse_and_check(empty: bool, count: u32) -> ![ParseErr, LimitErr] u32 {
    if empty {
        error ParseErr.EmptyInput
    } else if count > 8 {
        error LimitErr.TooLarge(count)
    } else {
        count
    }
}

-- LimitErr 被 handler 消去；未处理的 ParseErr 保留，handler 新增的 AuditErr 进入剩余错误行。
fn handle_limit_only(empty: bool, count: u32) -> ![ParseErr, AuditErr] u32 {
    let handler handles LimitErr = AuditedClamp { limit: 8, can_log: true }
    parse_and_check(empty, count).use(handler)
}
~~~

这一示例直观说明了 trait 协议与 elaboration 之间的职责边界：`HandleError` 解析只负责查明 `AuditedClamp` 的 `handle_error` 入口并返回 `!AuditErr u32`，而“从 `![ParseErr, LimitErr]` 消去 `LimitErr` 并合并 `AuditErr` 得到 `![ParseErr, AuditErr]`”完全由错误行 elaboration 与类型规则强制保证。

### 解引用协议与访问合法性边界

`expr.*` 与 `expr.ref` 分别接入 `Deref` 与 `Reference` 协议，但实现协议本身不替代可达性与指针有效性检查。例如，即使某智能指针类型合法实现了 `Deref`，解引用结果的可写性、借用周期以及逃逸限制仍严格受[指针与可达性](../resource-management/pointers.md)及[接收者适配](../type/receiver-adaptation.md)约束；编译器绝不会因为成功查找到 `Deref` 实现就放行悬空指针解引用。

### 参数化接口的成员简写与显式消歧

下面演示 `student.serialize<.json>()` 如何通过普通“成员投影 + 范式头应用 + 调用”组合解析，而无需为序列化设立专属语法：

~~~flurry
trait Serialize
where format: Symbol
{
    fn serialize(*self) -> str;
}

struct Student {
    id: u32,
}

impl Serialize<.json> for Student {
    fn serialize(*self) -> str {
        "{\"id\":1}"
    }
}

impl Serialize<.text> for Student {
    fn serialize(*self) -> str {
        "student#1"
    }
}

test {
    let student = Student { id: 1 }
    println("{}", student.serialize<.json>());
    println("{}", student.as(Serialize<.text>).serialize());
}
~~~

输出 `{"id":1}` 与 `student#1`。若当前作用域中同时存在另一个也声明了 `serialize` 方法的无关参数化接口，则简写 `student.serialize<.json>()` 因成员来源无法唯一固定而报错，调用方必须改用显式接口视角 `student.as(Serialize<.json>).serialize()`。

### 编译期算术与后缀协议的对等性

在 `comptime` 求值上下文中，7 个空白分隔二元算符与一元算符沿用完全相同的词法、后缀解析与优先级规则，只是将协议查询自动路由至编译期对应的 `pure comptime trait`（`ComptimeAdd`、`ComptimeSub`、`ComptimeMul`、`ComptimeDiv`、`ComptimeRem`、`ComptimeLt`、`ComptimeGt` 等），并同样传递 `.postfix: str` 参数。具体阶段选择优先级遵循[Trait 两相](../comptime/the-comptime-phases-of-traits.md)的规定：未限定的编译期操作优先解析到 `pure comptime trait`，不会把普通 runtime 运算符实现误当作编译期可求值入口，也不为编译期运算符另造一套词法规则。

## 与 Rust / Zig / C / C++ 的关键差异

Rust 的运算符 trait（`core.ops.*` 对应物）与 C++ 的运算符重载同样将表面运算符连接到用户自定义实现，但具体操作数求值顺序、短路规则与约束模型仍由各语言自身的操作规则决定。Zig 可借助 `comptime` 显式调用泛型操作，C 则主要依靠普通函数与预处理器宏表达替代方案。需要注意：不能仅因为不同语言都“通过接口连接运算符”，就推断它们的语法协议拥有相同的控制流、错误传播或隐式转换语义。[Rust operators](https://doc.rust-lang.org/reference/expressions/operator-expr.html)、[C++ operator overloading](https://eel.is/c++draft/over.oper)、[Zig](https://ziglang.org/documentation/master/)、[C11](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)

## 运行时实现设计引导

1. **严格保持操作原有控制流与短路语义**：将语法操作降码为协议调用时，必须原样保留操作本身的求值次序与分支结构。以错误处理为例：成功路径绝对不能调用 handler，匹配到的错误分支仅调用对应的处理入口，未被处理的错误则沿剩余错误行继续向外传播；运行时绝不能先求值或调用全部候选再挑选结果。
2. **协议效应计入整体摘要**：协议方法在执行期间产生的内存读写、异常/错误抛出、代数效应以及资源所有权转移，必须完整计入外层表达式与函数的整体效果摘要。一个被 handler 消去的错误标签虽然从返回错误行中消失，但绝不会抹去该 handler 方法体自身对内存或外部状态造成的真实读写影响。

## 编译器实现引导

语法协议在前端与 elaboration 中的接入按以下五步推进：

1. **构造协议查询而不提前锁死元变量**：从具体语法节点提取对应的编译环境绑定协议 trait、操作主体及已知参数；尚未确定的目标结果类型或右操作数类型保持为新鲜推断元变量，不在查询前草率固定。
2. **执行标准实现选择与替换**：将协议查询送入普通[实现选择](implementation-resolution.md)管线，完成候选隔离求解、phase 验证、主体资格检查与运行时依赖替换。
3. **依据关联项检查剩余输入与作用域**：从选定实现投影出协议关联项（如 `Output` 或模式视图类型），据此校验剩余操作数与上下文类型，并精确维护模式绑定或临时对象的词法作用域。
4. **交回操作专属规则检查**：在对应操作的专题检查器中验证控制流结构、错误行/效应行分解与消去、续体恢复约束、内存可达性以及全部退出路径上的资源清理义务。
5. **仅为选定入口降码并保留溯源**：仅为最终唯一提交的协议入口生成调用 IR，并在诊断元数据中同时保留原始表面语法位置与选定的实现来源。

在能力处理（`.use(...)`）的 elaboration 阶段，编译器必须将协议查询得到的入口地址与环境精确接入目标控制流分支：成功路径直接交付正常返回值，已处理错误/效应分支调用选定入口，其余未处理标签严格按剩余行关系继续向外转发。对于代数效应分支，还必须按恢复契约将操作结果与 `resume` 续体路径正确连接——仅仅查到一份 trait 实现，远远不足以完成这一步的合法性证明。

最后，虽然字面量后缀、handler 与模式视图共用同一套底层的 trait resolution 引擎，但三者拥有截然不同的输入输出类型关系：字面量后缀是上下文驱动的结果推断，handler 是错误/效应标签与主结果类型的合流，模式视图是主体到多绑定变量的解构。编译器绝不能因为它们共用实现解析，就在三者之间复用未经规范定义的类型合并或隐式回退规则。
