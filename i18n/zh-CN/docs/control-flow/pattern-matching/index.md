# 模式匹配

**语言：** [English](../../../../../docs/control-flow/pattern-matching/index.md) · 简体中文

## Intro

模式（pattern）精确描述如何检验、拆解并绑定一个值的内部结构。在 Flurry 中，模式匹配不仅用于多路分支 `match`，还统一服务于条件分支 `if ... is ... do`、条件循环 `while ... is ... do`、局部绑定 `let` / `var` 解构（含发散 `else` 分支）、位级协议拆解以及自定义视图解构。

Flurry 的模式设计与值构造/控制流表达式之间保持高度对称的对偶关系：

- **`pat?`** 对偶于可选类型 `?T` 的消除与后缀传播 `?`；
- **`pat!`** 对偶于错误限定类型 `!E T` 成功值一侧的消除与后缀传播 `!`；
- **`error pat`** 对偶于错误分支构造 `error expr`。

静态检查依据使用场景施加清晰的完备性要求：**多臂匹配**（`expr match { ... }` 与 `if expr is do { ... }`）必须静态证明穷尽（或显式提供 `_` 兜底臂），而**单臂 `is`**（`if expr is pat do ...` 与 `while expr is pat do ...`）用于筛选特定形态，不强制穷尽。用户类型还可以通过 **`case`** 声明或实现标准模式视图协议（如 `ListPatternView`）接入模式系统。相关控制流外壳语法与退出语义见 [基本控制流](../basic.md)。

---

## 语法

```text
-- 使用处（与 basic.md 一致）
if_is         -> if expr is pattern do block (else ...)?
if_is_arms    -> if expr is do { case_arm* }
post_match    -> expr match { case_arm* }
while_is      -> while label? expr is pattern do block
while_is_arms -> while label? expr is do { case_arm* }
case_arm      -> pattern => (block | statement)

let_decl      -> let pattern (: type_expr)? = expr (else block)?
var_decl      -> var pattern (: type_expr)? = expr (else block)?

-- 模式（核心形态；与 grammar 对齐的增量以本规范已确认规则为准）
pattern -> ... | (pattern) | pattern? | pattern! | error pattern
         | pattern or pattern
         | pattern and expr is pattern
         | pattern as id
         | pattern if expr
         | pattern (pattern*)
         | pattern { ... }
         | list / range / bitvec / symbol / literal / id / _

-- case 定义（常见于 struct / impl 体内）
case_def -> pub? case id (parameter*) -> expr clauses* block
```

说明：

- `case_def` 中的 `parameter` 常见首参数为 `self` 或 `*self`；`clauses` 为 `where`、`requires` 等子句。
- `case_arm*`、字段列表与块内语句的分隔符遵循 [语法风格：分隔符](../../grammar/index.md#分隔符属性与配置项)（臂与臂之间使用逗号 `,`；块内语句之间使用分号 `;`，且**仅当该项最后一个 token 为 `}` 时**省略其后分号）。

---

## 正式定义

### 使用位置与穷尽性

模式可以出现在五类核心语法位置，各自对应的穷尽性与可反驳性（refutability）要求如下：

| 语法位置 | 匹配形态 | 穷尽性 / 可反驳性要求 |
|----------|----------|-----------------------|
| `if expr is pattern do block` | 单臂条件分支（可接 `else`） | 允许可反驳模式；不强制穷尽，失败时走 `else` 或跳过 |
| `if expr is do { case_arm* }` | 多臂模式分支（可加 `inline`） | **必须静态穷尽**，否则必须包含兜底臂（如 `_`） |
| `expr match { case_arm* }` | 后缀多臂模式分支 | **必须静态穷尽**（与 `if ... is do` 共享同一检查入口） |
| `while label? expr is ... do` | 单臂或多臂模式循环 | 允许可反驳；匹配失败即正常结束循环，详见 [基本控制流](../basic.md) |
| `let` / `var` 声明 | 局部解构绑定 | 无 `else` 时要求模式**不可反驳**；可反驳模式必须附带发散的 `else` 块 |

---

### `let` / `var` 解构与 `else`

`let`（不可变绑定）与 `var`（可变绑定）的左侧均为完整模式，可以直接拆解元组、结构体、匿名记录与单变体聚合：

```flurry
let (x, y) = position;
var { name, age } = student;
```

当左侧模式**可能匹配失败**（即可反驳模式，例如解包 `?T`、匹配特定枚举变体或带守卫的模式）时，必须在初始化表达式末尾接 `else` 块（语义锚定为带发散兜底的提前解构，类比常见系统语言的 `let ... else` 形态）：

- **语法**：`let pattern = expr else block` 或 `var pattern = expr else block`（以 `}` 结尾时按通用规则省略分号）。
- **成功路径**：模式中声明的全部绑定进入后方词法作用域，控制流继续执行后续语句。
- **失败路径**：控制流立即转入 `else` 块；该 `else` 块在类型系统上**必须发散**（类型为 `never`，例如执行 `return`、`break`、`continue` 或调用返回 `NoReturn` 的中止函数），从而静态保证控制流绝不会在绑定未初始化的情况下滑落到后方代码。
- **不可反驳模式**：对于必然成功的模式（如单个标识符、穷尽的元组或结构体解构），无需也不应附加冗余的 `else` 分支。

```flurry
-- 合法：else 块通过 return 发散
fn first_positive(maybe: ?i32) -> i32 {
    let val? if val > 0 = maybe else {
        return 0;
    }
    val
}

-- 合法：var 配合嵌套解构与发散 else（支持在循环中使用 break / continue 发散）
fn accumulate_pairs(items: Slice<?Tuple<i32, i32>>) -> i32 {
    var total = 0;
    for entry in items {
        var (a, b)? = entry else {
            continue;
        }
        a += b;
        total += a;
    }
    total
}

-- 静态错误：else 块正常完成（非发散），无法保证 val 在后续代码中有效
-- fn invalid_let_else(maybe: ?i32) -> i32 {
--     let val? = maybe else {
--         println("missing");
--     }
--     val
-- }
```

| 绑定形式 | 可变性 | 模式要求 | 失败路径 |
|----------|--------|----------|----------|
| `let pat = expr;` | 所有绑定不可变 | 必须不可反驳 | 不存在失败路径 |
| `var pat = expr;` | 解构出的绑定可变 | 必须不可反驳 | 不存在失败路径 |
| `let pat = expr else { ... }` | 所有绑定不可变 | 允许可反驳（含守卫、`?`、`!`、变体） | `else` 块必须发散（类型为 `never`） |
| `var pat = expr else { ... }` | 解构出的绑定可变 | 允许可反驳 | `else` 块必须发散（类型为 `never`） |

需要注意：对于普通 `let ... else`，初始化表达式与模式中已经执行的顺序计算及守卫观察记录在语义上必须完整保留——即使守卫恒为 `false`，编译器也不能在优化或降码时把先前的计算步骤连同成功绑定计划一起丢弃。

---

### 基本模式

Flurry 提供正交且可任意嵌套的基本模式构件：

| 模式类别 | 语法示例 | 匹配与绑定语义 |
|----------|----------|----------------|
| **字面量** | `42`、`-3`、`-3.5`、`'a'`、`"ok"`、`true` | 与主语相等则匹配。数值字面量前可带一元负号（如 `-3`、`-3.5`、`(-3) or -4`、`-3..= -1`）；负号**仅允许紧接数值字面量**，不由此引入任意表达式模式。带后缀字面量遵循对应 `LiteralInto` 协议。 |
| **标识符** | `x`、`payload` | 无条件匹配并将该位置的值绑定至名称（遵循仿射移动或复制规则）。 |
| **通配符** | `_` | 无条件匹配任意值但不建立绑定；在按值解构中仍按临时值/析构规则履行清理责任。 |
| **符号** | `.ok`、`.ready` | 匹配 `Symbol` 值或上下文确定的无载荷 `enum` 变体，详见 [字面量：符号](../../basics/literals.md#符号)。 |
| **元组 / 列表** | `(a, b)`、`[]`、`[first, ...rest]` | 按位置依次匹配元素；列表模式可于末尾使用 `...rest` 或 `..._` 匹配剩余切片（须经由 `ListPatternView`）。 |
| **结构体 / 记录** | `{ field: pat, ... }`、`{ x, y }` | 按字段名匹配结构体或匿名记录；`{ x }` 为 `{ x: x }` 的缩写形式。 |
| **应用模式** | `pat(pat*)`、`.variant(pat*)`、`.variant { ... }` | 匹配带位置载荷或命名载荷的枚举变体、自定义 `case` 视图或可应用构造头。 |
| **范围模式** | `a..b`、`a..=b`、`..=b`、`a..` | 检查有序区间边界（支持整数、`char`、精确 comptime `Float`、`f32` 与 `f64`）。 |
| **替代模式（`or`）** | `p1 or p2` | 按从左到右顺序尝试各候选；两侧导出的用户绑定集合与类型必须兼容。 |
| **顺序计算模式（`and is`）** | `pat and expr is pat2` | 可任意连锁；先完整匹配左侧 `pat`，成功后在左侧绑定环境下求值 `expr`，再对结果匹配 `pat2`。 |
| **整体绑定（`as`）** | `pat as name` | 在匹配内层 `pat` 的同时将整个当前主语绑定给 `name`。 |
| **模式守卫（`if`）** | `pat if cond` | 在 `pat` 匹配成功后求值 `bool` 表达式 `cond`，仅当 `cond` 为 `true` 时候选成立（注意模式层守卫关键字为 `if`，与语句守卫 `while` 区分）。 |

---

#### 浮点范围模式、NaN 语义与守卫覆盖证明

范围模式全面支持 IEEE 754 `f32` 与 `f64`（以及编译期精确 `Float`），其边界判断严格遵循普通比较表达式的**有序比较（ordered comparison）**语义：

- **半开区间 `lower..upper`**：等价于 `lower <= value and value < upper`；
- **闭区间 `lower..=upper`**：等价于 `lower <= value and value <= upper`；
- **单侧区间 `..upper` / `..=upper` / `lower..`**：仅检验显式书写的一侧边界。
- **`NaN` 边界规则**：当主语或任何被检验端点为 `NaN` 时，对应有序比较结果恒为 `false`，匹配失败。尤其需要注意，右开上界 `value < upper` **绝不能**错误实现为 `not (upper <= value)`，因为当 `value` 为 `NaN` 时后者会错误求值为 `true`。
- **正负零与无穷**：`+0.0` 与 `-0.0` 按 IEEE 754 比较规则相等（同属一个相等类）；`+Infinity` 与 `-Infinity` 仍正常受开闭区间边界约束。

```flurry
typealias Float = f64;

fn in_unit_interval(value: Float) -> bool {
    value match {
        0.0..1.0 => true,
        _ => false,
    }
}
```

在 `in_unit_interval` 中：

- `0.0` 与 `-0.0` 命中 `0.0..1.0` 并返回 `true`；
- `1.0`（右开上界）与 `Float.NaN` 不命中，落入 `_` 返回 `false`。

浮点范围与守卫覆盖分析的完整边界规范如下：

1. **计算型端点求值次序**：当范围端点为运行时计算表达式时，按源码从左到右顺序各求值一次；若前一个端点发生提前退出（如 `return` / `?` / `!`），遵循普通控制流立即退出，不再求值其后的端点。
2. **取反与 `NaN` 缺口**：`not p` 反转内部模式的完整匹配结果，因此 `not (0.0..1.0)` 会接纳 `NaN`；多层嵌套取反逐层严格反转。仅凭 `..0.0` 与 `0.0..` **不能**覆盖整个 `f32` / `f64` 域，因为 `NaN` 仍未匹配；在匹配中增加一个 `NaN` 常量相等模式也**无法**补上这一缺口（`NaN == NaN` 恒为 `false`）。应当使用 `_` 兜底，或使用纯有序自比较显式区分有序数值与 `NaN`：

```flurry
fn is_ordered(value: Float) -> bool {
    value match {
        _ as number if number == number => true,
        _ as number if number != number => false,
    }
}
```

3. **表示位独立与不执行用户代码**：覆盖分析仅依据 IEEE 754 有序比较行为，不会把 `+0.0` 与 `-0.0` 的底层位表示或不同 `NaN` 载荷视作位级相等——这些表示差异仍可通过 `'bitvec` 等合法操作观察。这里的穷尽性证明在模式覆盖分析器内部完成，**不执行用户代码**，也**不转交给 PTC**。
4. **纯守卫中的局部 `let` 布尔证据**：对整数、`char`、精确 comptime `Float` 以及 `f32` / `f64`，覆盖分析同样保留纯守卫中局部布尔 `let` 绑定的真值证据：别名读取、`not`、布尔结果之间的 `==` / `!=` 以及条件分支都会沿用绑定初始化时的精确证据并与当前分支路径条件求交；同名局部遮蔽不会篡改先前绑定的语义。未知函数调用绝不能通过“先存入局部变量再读取”伪装成覆盖证据。

```flurry
-- 合法：局部布尔 let 的别名、取反与同名遮蔽均保留初始化时的精确真值证据
fn classify_with_local_let(x: i32) -> bool {
    x match {
        n if do {
            let non_neg = n >= 0;
            let alias = non_neg;
            let non_neg = not alias; -- 遮蔽不会篡改已保存的 alias
            alias and not non_neg
        } => true,
        n if n < 0 => false,
    }
}
```

5. **守卫中的嵌套 `match` 与常量主语**：整数、`char`、精确 `Float` 以及 `f32` / `f64` 的纯守卫允许对布尔结果继续执行嵌套 `match`：每个内层臂仅分析此前尚未匹配到的剩余情况，其模式绑定精确保留该布尔结果的真值证据；若内层臂的守卫失败，对应剩余情形继续交给后续内层臂。精确 `Float` 还支持直接对原数值主语进行此类嵌套决策。数值常量也可以作为嵌套 `match` 的主语，其中的模式绑定严格代表该常量本身，绝不与外层匹配主语混同。

```flurry
-- 合法：守卫中对布尔比较结果嵌套 match，每个臂仅接收前序未匹配的剩余情形
fn nested_guard_match(x: i32) -> bool {
    x match {
        n if (n >= 0) match {
            flag if flag => true,
            _ => false,
        } => true,
        n if n < 0 => false,
    }
}

-- 常量作为嵌套 match 主语时，内层绑定代表常量本身（1），不与外层主语 n 混同
fn const_nested_subject(x: i32) -> bool {
    x match {
        n if (1 match { c if c == 1 => n >= 0, _ => false }) => true,
        n if n < 0 => false,
    }
}
```

6. **短路跳过未知调用与聚合实参**：
   - 在 `f32` / `f64` 覆盖分析中，允许布尔短路（`and` / `or`）、`if` 条件分支以及顺序 `match` 跳过**确定不会执行**的普通布尔函数调用；但只要存在任何可达路径能进入该未知调用，该路径便保持 `Unknown`。例如 `x < 0.0 or x >= 0.0` 不能覆盖 `NaN`，因而无法跳过 `NaN` 路径上紧随其后的调用。
   - 这些未知调用的实参可包含元组、结构体、枚举、匿名记录、`newtype` 以及函数声明身份；构造字段会递归保留，不会仅仅因为实参是聚合值就提前否定已被短路排除的路径。分析器绝不执行或展开被调函数正文；复制输入结构同样计入分析预算，超出预算或未支持的调用形态保守拒绝。
   - 以上能力属于覆盖分析层面；守卫实参的资源交付与失败路径清理仍由资源检查器独立核验。临时构造的无指针聚合实参已接入观察区域检查，但消费候选主语、消费外部所有者或可能触发拒绝的析构仍不因此获得许可。
   - 精确 `Float` 分析同样允许短路、`if` 或顺序 `match` 跳过未执行分支中的未知条件；一旦可达路径实际触及未知条件，就不能据此证明真或假，也不能借 `not` 或自相等绕过。内层分支严格按源码顺序选择，后续臂不能覆盖前面已选中的结果；若分析发现嵌套决策存在无臂可匹配的缺口，结果无法给出证明，绝不能当作 `false` 再取反。

```flurry
struct Wrapper {
    val: f64,
}

fn external_check(w: Wrapper) -> bool {
    -- 未知函数正文，分析器绝不展开或执行它
    w.val > 0.0
}

-- 当 x 已经由分支确定非 NaN 且满足有序条件时，短路可安全跳过带临时聚合实参的未知调用；
-- 若存在 NaN 或其他可达路径进入 external_check，则该路径保持 Unknown，须提供额外分支覆盖。
fn short_circuit_aggregate_arg(x: f64) -> bool {
    x match {
        v if v < 0.0 or v >= 0.0 or (v != v) or external_check(Wrapper { val: v }) => true,
    }
}
```
7. **顺序计算模式（`and ... is`）的区间与浮点覆盖**：整数与 `char` 的区间分析完整支持顺序计算模式——左侧匹配产生的绑定可用于纯比较，得到的布尔结果可继续匹配或进入守卫：

```flurry
fn nonnegative(input: i32) -> bool {
    input match {
        value and (value < 0) is true => false,
        value and (value >= 0) is true => true,
    }
}
```

   上例中两支分别精确覆盖负数与非负数；若将第二支改为 `value > 0`，编译器会立即报告 `0` 缺失。顺序分析中每一步计算始终受左侧已匹配子域约束，不能借取反向外扩张至当前候选之外。未知调用绝不会被编译器为了证明覆盖而执行。

   编译期精确 `Float` 以及运行期 `f32` / `f64` 同样支持顺序计算模式，且机器浮点依然严格保留 `NaN` 路径：

```flurry
typealias Number = f64;

fn nonnegative_float(input: Number) -> bool {
    input match {
        value and (value < 0.0) is true => false,
        value and (value >= 0.0) is true => true,
        value and (not (value == value)) is true => false,
    }
}
```

   第三分支精确覆盖 `NaN`，`+0.0` 与 `-0.0` 进入第二分支。计算结果可绑定后交给守卫，或将浮点主语继续送入后续数值模式。
8. **可达未知调用不可被丢弃隐藏**：即使顺序计算后的接收模式是通配符 `_`，可达的未知布尔计算也**不能**被视作无影响步骤跳过；唯有确实被短路排除的未知分支才不妨碍覆盖证明。同理，守卫中的局部 `let` 初始化与嵌套 `match` 主语必须严格保留求值顺序：`do { let unused = false or decide(x); true }` 与 `(false or decide(x)) match { _ => true }` 均不可因结果被丢弃而掩盖可达的 `decide(x)` 调用；唯有将其中的 `false or` 改为 `true or` 时，`decide(x)` 才真正被短路跳过。
9. **精确 `Float` 中 `or` 候选导出布尔绑定至外层守卫**：

```flurry
comptime fn nonnegative_exact(input: Float) -> bool {
    input match {
        (((value if value < 0.0) and false is selected) or
         ((value if value >= 0.0) and true is selected))
            if selected == (value >= 0.0) => selected,
    }
}
```

   分析器精确记录**首个成功候选**与导出绑定值之间的对应关系，并支持嵌套 `or` 模式。外层守卫一旦求值为 `false`，**绝不会回头重试同一个 `or` 中的下一个候选**；因此若移除第一候选中的 `if value < 0.0`，正数将先匹配第一候选得到 `selected = false`，导致外层守卫失败，整个 `match` 变为非穷尽并被静态拒绝。

##### 浮点范围与纯守卫覆盖判定速查表

下表总结了浮点域（`f32` / `f64` 与精确 comptime `Float`）及纯守卫覆盖证明中各类典型写法的精确结论，避免在编写数值判别代码时误判 `NaN` 或短路边界：

| 匹配 / 守卫写法 | `f32` / `f64` 覆盖结论 | 精确 comptime `Float` 结论 | 关键原因 |
|-----------------|------------------------|----------------------------|----------|
| `..0.0` 与 `0.0..` | **非穷尽**（缺失 `NaN`） | **穷尽**（无 `NaN`） | IEEE 754 `NaN` 对任何有序比较均返回 `false` |
| `0.0..1.0` 与 `not (0.0..1.0)` | **穷尽** | **穷尽** | `not` 反转完整匹配结果，将 `NaN` 纳入第二臂 |
| `..0.0`、`0.0..` 与 `f64.NaN` | **非穷尽**（仍缺失 `NaN`） | 不适用 | `NaN == NaN` 恒为 `false`，常量相等模式不匹配 `NaN` |
| `_ as n if n == n` 与 `_ as n if n != n` | **穷尽** | **穷尽** | 有序自相等精确定位全部非 `NaN` 值，非自相等定位 `NaN` |
| `0.0` 与 `-0.0` | 同一相等类（第二臂冗余） | 同一相等类 | IEEE 754 比较下 `+0.0 == -0.0`，不按符号位区分相等 |
| `x if x < 0.0 or x >= 0.0 or decide(x)` | **含可达未知调用（`Unknown`）** | 短路跳过 `decide(x)` | `f64` 中 `NaN` 使前两项均为 `false`，仍到达 `decide(x)` |
| `x if do { let u = false or decide(x); true }` | **含可达未知调用（`Unknown`）** | **含可达未知调用（`Unknown`）** | 丢弃局部 `let` 结果不能隐藏可达未知调用 |
| `x if do { let u = true or decide(x); true }` | **可证明**（`decide(x)` 被短路） | **可证明** | `true or ...` 确实跳过右操作数 |
| `(p1 or p2) if outer_guard` | 守卫失败**不回退**尝试 `p2` | 守卫失败**不回退**尝试 `p2` | `or` 提交首个匹配候选的绑定，外层守卫失败则整臂失败 |

```flurry
-- 常见反例 1：试图用 NaN 常量匹配补齐浮点缺口（静态报错：仍非穷尽）
-- fn broken_nan_match(x: f64) -> bool {
--     x match {
--         ..0.0 => false,
--         0.0.. => true,
--         f64.NaN => false, -- 无效：NaN != NaN，此臂永不命中
--     }
-- }

-- 常见反例 2：顺序计算中用通配符丢弃可达未知调用（不能借此伪造精确覆盖）
-- fn hidden_call_not_provable(x: i32) -> bool {
--     x match {
--         _ and (false or unknown_pred(x)) is _ => true,
--         -- 静态分析因 unknown_pred(x) 可达而保守回退，不视作无条件覆盖
--     }
-- }

-- 正确写法：计算型范围端点按源码顺序各求值一次，支持提前返回
fn check_dynamic_bounds(x: f64, lo: !IoErr f64, hi: !IoErr f64) -> !IoErr bool {
    -- 先求值 lo!（失败则立即返回错误，不求值 hi!），再求值 hi!
    x match {
        lo!..=hi! => true,
        _ => false,
    }
}
```

---

### 观察模式与整体绑定的所有权

Flurry 默认采用仿射移动语义（`Once`）。模式匹配的资源检查必须在“候选失败时完整保留原主语”与“候选成功时精确转移所有权并清理残余字段”之间建立零泄漏、零重复释放的严格保证。

#### 纯观察与 `as whole` 整体交付

当内层模式仅检验字面量、枚举变体或未绑定的字段时，它只执行只读观察，不会凭空制造字段的第二份所有权。此时可以在外层附加 `as whole`，在模式检验（及可选外层守卫）全部成功后移动交付整个仿射值：

```flurry
struct Packet where T {
    ready: bool,
    payload: T,
}

fn retain(packet: Packet<T>) -> Packet<T> where T {
    packet match {
        { ready: true } as whole => whole,
        whole => whole,
    }
}
```

规则要点：

- 第一候选仅观察 `ready == true`，并未绑定或移出 `payload`。检验成功后移动交付完整的 `Packet<T>`；若失败，第二候选仍接收完整无损的 `Packet<T>`。
- 若候选附带外层守卫，则仅当外层守卫同样返回 `true` 时才提交所有权交付；若整个值最终未被交付而需清理，仍完整保留父对象及其实际载荷的析构责任。
- **结构体字段可见性与 `Linear` 约束（DR-0020）**：
  - 带外层 `as whole` 的纯观察模式，以及针对借用指针 `*S` 的模式，由于不拆解结构体自身的所有权，允许仅匹配当前作用域可见的公开字段并静默省略私有字段（省略字段等同于不建立绑定的通配观察）；
  - 相反，不带 `as whole` 的**拥有型按值结构体解构**（主语为按值 `S`）要求该结构体的**全部物理字段**（包括模式中未显式列出的字段）在当前模块均可见；并且对于 `Linear` 结构体，按值解构**禁止使用 `...` 或静默省略任何字段**，必须显式完整列举所有字段以明确终结每一份线性资源义务。

| 结构体匹配形态 | 主语类型 | 允许省略私有字段？ | 对 `Linear` 结构体允许省略 / `...`？ | 原因 |
|----------------|----------|--------------------|--------------------------------------|------|
| `{ pub_field: x } as whole` | 按值 `S` | 允许 | 允许（整体由 `whole` 承接义务） | 纯观察后整体转移所有权，未拆散结构体 |
| `{ pub_field: x }` | 借用 `*S` | 允许 | 允许（不转移所有权） | 仅借用观察可见字段，不消耗结构体 |
| `{ pub_field: x }`（无 `as whole`） | 按值普通 `S` | **禁止**（须全部物理字段可见） | 不适用 | 按值解构将拆解对象并负责全部残余字段清理 |
| `{ pub_field: x }`（无 `as whole`） | 按值 `Linear` `S` | **禁止** | **禁止**（须完整显式列举全部字段） | 线性类型要求每一份字段义务都显式终结 |

- **无内层绑定的 `or` 与重叠交付禁令**：没有内部绑定的 `or` 同样可以配合整体交付，例如 `(.one(true, _) or .two { flag: true }) as whole`。相反，`{ payload: item } as whole` 同时要求移出内部载荷 `payload` 与完整对象 `whole`，构成重叠所有权冲突——除非另外证明被额外提取的值可复制，否则静态拒绝，`as` 绝不自动授予 `Copy`。

```flurry
-- 静态拒绝：payload: T 未声明 Copy，不能同时移出 item 与整体 whole
-- fn overlapping_move(packet: Packet<T>) -> Tuple<T, Packet<T>> where T {
--     let { payload: item } as whole = packet;
--     (item, whole)
-- }
```

#### 额外提取 `Copy` 字段与整体移动并存

当模式在 `as whole` 内部同时提取了具备 `Copy` 能力的字段时，编译器复制该字段的值，同时移动交付整个仿射对象：

```flurry
fn inspect_ready(packet: Packet<T>) -> Tuple<bool, Packet<T>> where T {
    let { ready } as whole = packet;
    (ready, whole)
}
```

上例仅要求 `ready: bool` 具备 `Copy` 依据，**不要求**载荷类型 `T` 或整个 `Packet<T>` 可复制。因为 `Packet<T>` 没有任何字段被移出，父对象保持完整初始化状态，其析构函数仍可安全读取原字段；若复制的是指针字段，该指针副本仍保留对其所指对象的可达性依赖。在多层嵌套的 `as` 绑定中，每一个额外提取的值都必须独立检查 `Copy` 依据，仿射载荷不能借多层绑定绕过该限制；当外层守卫失败时，原主语的所有权与清理责任完整保留。

#### `or` 模式中的同位置与跨位置仿射交付

带绑定的 `or` 模式会在每个候选中独立检验模式，再将成功候选的局部绑定映射到同一组对外导出名字：

```flurry
fn unpack(packet: Packet<T>) -> T where T {
    packet match {
        { ready: true, payload: item }
            or { payload: item, ready: false } => item,
    }
}
```

上例中两候选字段书写顺序不同，但 `item` 均来源于同一 `payload` 字段。第一候选失败时不会移动 `payload`；第二候选成功后仅交付一次；外层守卫失败时同样不提交绑定。

更进一步，当前所有权实现支持在**同一分解布局的不同槽位**中条件选择仿射字段交付：

```flurry
struct Ticket {}

fn take(value: Ticket) {}

fn choose(flag: bool) {
    let pair = (flag, Ticket {}, Ticket {});
    pair match {
        (true, item, _) or (false, _, item) => take(item),
    };
}
```

成功候选在执行期精确记录 `item` 究竟从元组第 1 个还是第 2 个槽位移出，并在守卫全部通过后提交移动。剩余未移出的主语字段严格按照实际初始化状态执行清理：未选中的 `Ticket` 正常析构，已交付给 `take` 的 `Ticket` 绝不重复析构。具名结构体字段、深层嵌套结构、嵌套 `or` 以及 `let ... else` 全部复用同一机制；失败候选立即撤销其绑定与字段来源记录，外层守卫失败时后续臂仍接收完整无损的原主语。

#### 不同枚举变体载荷布局的条件交付与清理计划

即便是载荷布局截然不同的枚举变体，也可以通过 `or` 交付同一个仿射绑定：

```flurry
struct Ticket {}

enum Packet {
    pair(Ticket, Ticket),
    tagged(bool, Ticket, Ticket),
}

fn take(value: Ticket) {}

fn choose(value: Packet) {
    value match {
        .pair(item, _) or .tagged(_, _, item) => take(item),
    };
}
```

此处 `.pair` 移出第一个 `Ticket`，`.tagged` 移出最后一个 `Ticket`。编译器分别校验两种残余布局的所有权与 `Drop` 契约，运行时依据实际枚举标签选定唯一的残余清理计划：先运行父对象自身的析构，再按该变体的残余布局依次清理未被移出的字段；交付出去的 `item` 则完全由其新所有者负责。嵌套枚举从最外层标签开始逐层判别，绝不触碰未选中变体内部的字段路径；同一标签内部仍可叠加按初始化标志判定的条件清理。

对于 `(.one(_) as whole) or (.two {} as whole)` 这类两支均交付完整主语的模式，可直接共享统一的整体交付计划。尚无法仅凭互斥标签区分的异构残余布局、含一般副作用的候选计算，以及产生独立拥有型资源的顺序计算结果，属于当前实现边界而非对 `or` 语言语义的永久限制。条件结构分析设有候选数量与燃料预算；运行时始终执行原始模式树，绝不为了构造清理计划而重放任何观察表达式。

```flurry
-- 1. 共享整体交付计划示例：两支均不拆散载荷，而是移动完整外层枚举
enum Envelope {
    one(Ticket),
    two {},
}

fn forward_envelope(env: Envelope) -> Envelope {
    env match {
        (.one(_) as whole) or (.two {} as whole) => whole,
    }
}

-- 2. 嵌套枚举外层标签优先清理示意：
--    运行时先检查 Outer 标签（.wrapped vs .direct），仅进入实际命中的外层变体，
--    再在 .wrapped 内部按 Packet 标签（.pair vs .tagged）选择唯一残余清理计划，
--    绝不触碰未选中变体内部的载荷路径。
enum OuterPacket {
    wrapped(Packet),
    direct(Ticket),
}

fn take_any_ticket(outer: OuterPacket) {
    outer match {
        .wrapped(.pair(item, _)) or .wrapped(.tagged(_, _, item)) or .direct(item) => take(item),
    };
}
```

在 `take_any_ticket` 中，三个候选分支构成三套互斥的标签路径：

1. 命中 `.wrapped(.pair)` 时，交付内层第一个 `Ticket`，退出时仅清理内层第二个 `Ticket` 及外层残余；
2. 命中 `.wrapped(.tagged)` 时，交付内层第二个 `Ticket`，退出时清理内层第一个 `Ticket` 及布尔标签字段；
3. 命中 `.direct` 时，直接交付唯一的 `Ticket`，不再访问 `.wrapped` 路径下的任何字段。

#### 候选绑定次序差异与析构逆序守恒

`or` 的不同候选允许以不同顺序引入同一组仿射绑定：

```flurry
fn inspect(value: Tuple<bool, Ticket, Ticket>) {
    value match {
        (true, first, second) or (false, second, first) => (),
    };
}
```

按照 Flurry 的逆声明次序析构原则：

- 第一候选成功时，退出臂体时先清理 `second`，再清理 `first`；
- 第二候选成功时，退出臂体时先清理 `first`，再清理 `second`。

导出名字映射到共同绑定后，**不会**强行把第二候选的析构顺序篡改为第一候选的顺序。已被移出的绑定在清理时自动跳过；对已存在绑定的覆盖赋值保留该绑定原有的清理位置；其他词法绑定与主语残余的清理位置保持不变。

**内存依赖全路径校验**：所有可能发生的清理顺序都必须满足内存可达性依赖。如果 `second` 的析构函数需要读取 `first`，但存在先清理 `first` 的成功候选，编译器必须静态拒绝该程序，**绝不允许**通过私自交换析构顺序来让非法程序通过。解释与运行时记录当前成功候选的实际绑定次序；失败候选及失败守卫不安装该记录，且跨函数调用与跨循环迭代各自维持独立的有效记录。

##### 候选仿射交付与析构时序对比示例

以下对照展示 `or` 候选在不同槽位与不同绑定次序下的确定性运行期清理轨迹：

| 匹配模式 | 命中候选 | 交付的绑定来源 | 臂体退出时的确定析构顺序 |
|----------|----------|----------------|--------------------------|
| `(true, item, _) or (false, _, item)` | 第一候选（`flag == true`） | `item` ← 槽位 1 | 若 `item` 已移走则跳过；残余清理槽位 2（跳过已移走的槽位 1） |
| `(true, item, _) or (false, _, item)` | 第二候选（`flag == false`） | `item` ← 槽位 2 | 若 `item` 已移走则跳过；残余清理槽位 1（跳过已移走的槽位 2） |
| `.pair(item, _) or .tagged(_, _, item)` | `.pair` 变体 | `item` ← `.pair.0` | 先执行父 `Drop`（若有），再清理 `.pair.1`；不访问 `.tagged` 路径 |
| `.pair(item, _) or .tagged(_, _, item)` | `.tagged` 变体 | `item` ← `.tagged.2` | 先执行父 `Drop`（若有），再清理 `.tagged.1` 与 `.tagged.0` |
| `(true, first, second) or (false, second, first)` | 第一候选 | `first` 先建立、`second` 后建立 | 先清理 `second`，再清理 `first` |
| `(true, first, second) or (false, second, first)` | 第二候选 | `second` 先建立、`first` 后建立 | 先清理 `first`，再清理 `second` |

```flurry
-- 静态拒绝示例：struct 字段按声明顺序执行匹配，不能把后续字段抄写到前面提前引用
-- struct Pair { first: bool, second: bool }
-- fn bad_field_order(value: Pair) -> bool {
--     value match {
--         -- 错误：类型声明中 first 在 second 之前，因此检查 first 时 b 尚未建立
--         { second: b, first: (a if b) } => true,
--         _ => false,
--     }
-- }
```

#### 守卫中的函数调用与只读指针观察

模式守卫允许调用函数检验尚未提交的绑定中的标量字段：

```flurry
fn accept(ready: bool) -> bool { ready }

fn inspect(packet: Packet<T>) -> bool where T {
    packet match {
        item if accept(item.ready) => true,
        _ => false,
    }
}
```

这里沿用前文的 `Packet<T>`。`accept(item.ready)` 仅复制 `bool` 字段 `ready`：当 `accept` 返回 `false` 时，原 `Packet<T>` 完好保留并交付给后续 `_` 臂；函数调用绝不重放，短路逻辑仍保持短路，被调函数内部自行创建的局部资源按正常调用规则清理。

当前实现支持守卫中的以下观察调用形态：

- 直接具名函数及已单态实例化函数调用、合法默认实参、已知具名代码指针调用与嵌套调用（均经过普通调用检查）；
- 标量及具备 `Copy` 证据的代码实参与返回值；
- **具有已知来源的只读指针实参**：资源检查器先检验实参表达式本身，再核验选定 callee 的内存摘要，严格拒绝任何写入调用者内存、包含未验证清理或可能发生规格拒绝的路径；借条件表达式动态选取指针地址同样不能隐藏写操作。
- **当前明确拒绝的边界**：消费外部仿射值、调用未知回调、调用带捕获环境的闭包以及一般可能拒绝的调用，均需要完整的候选失败路径资源事务机制支撑，目前显式拒绝（这是阶段实现范围，而非对守卫表达式的永久语义限制）。

#### 内层 `or` 与字段级守卫作用域

只读观察守卫同样可以写在 `or` 的单个候选内部或嵌套在单个字段模式上，用圆括号明确划定守卫作用范围：

```flurry
fn inspect_packets(value: Tuple<Packet<T>, Packet<T>>) -> bool where T {
    value match {
        ((first, second) if accept(first.ready)) or
        ((second, first) if accept(first.ready)) => first.ready,
        _ => false,
    }
}
```

当第一候选的守卫 `accept(first.ready)` 返回 `false` 时，第一候选建立的全部绑定及其字段来源立即撤销，随后第二候选在自身独立的名称环境中求值：此时第二候选的 `first` 对应原元组的第二个位置，统一对外导出绑定名绝不会串扰第二候选内部的读取位置。匹配成功后仍按实际胜出候选的绑定次序逆序析构。字段守卫、`as whole` 内部的 `Copy` 观察以及 `let ... else` 全部复用这一规则；守卫中的仿射消费依旧不能绕过失败路径检查。

#### 聚合字段从前向后的候选绑定可见性

元组模式按元素位置从左到右依次建立候选绑定，后续元素上的守卫与顺序计算可以直接读取前面元素已经建立的绑定：

```flurry
fn same_pair(value: Tuple<bool, bool>) -> bool {
    value match {
        (first, (second if first == second)) => true,
        _ => false,
    }
}
```

枚举的位置载荷模式遵循完全相同的顺序规则（例如 `.pair(first, (second if first == second))`）。嵌套元组与嵌套变体自动继承外层此前已建立的候选绑定；前向引用（引用尚未出现的后续字段绑定）静态拒绝，同一完整模式内也不允许重复声明同名绑定。一旦整条模式失败，这些候选局部名称绝不会泄露至下一匹配臂或 `let ... else` 的 `else` 分支，也不会遮蔽初始化表达式中的外部同名绑定。在 `or` 模式中，每个候选独立建立自己的字段绑定，仅在成功时统一导出。这一作用域规则对编译期（comptime）生成器中的匹配同样成立，不会因阶段不同而错用外层同名绑定。

结构体、匿名记录与枚举的命名载荷模式也允许后续字段观察先前建立的绑定：

```flurry
struct Pair { first: bool, second: bool }

fn same_record(value: Pair) -> bool {
    value match {
        { first: a, second: (b if a == b) } => true,
        _ => false,
    }
}
```

**字段执行次序关键规则**：当前实现先按字段名定位所属字段，再**严格按照类型定义中的字段声明顺序**检查和执行模式。因此，字段守卫引用的绑定不仅在源码文本中必须写在前面，还必须**在实际类型字段匹配顺序中已经建立**。仅仅在模式里把后面的字段抄写到前面，不会改变其实际匹配顺序——例如对上面的 `Pair`，写成 `{ second: b, first: (a if b) }` 会被静态拒绝。同时，此处继续遵守前文所述的 DR-0020 规则：带外层 `as whole` 或主语为 `*S` 的纯观察模式允许仅匹配可见公开字段并省略其余字段；拥有型按值解构要求全部物理字段在当前作用域可见，且对 `Linear` 结构体禁止使用 `...` 或静默省略字段；候选失败时的观察保护约束同样不变。

#### 顺序计算模式（`and ... is`）与内存/回调身份摘要

顺序计算模式允许利用前一步绑定计算新的中间值，并对该中间值继续施加模式解构或检验：

```flurry
fn flip(value: bool) -> bool { not value }

fn inspect_computed(packet: Packet<T>) -> bool where T {
    let item and flip(item.ready) is inverted
        and flip(inverted) is restored = packet;
    restored and not inverted
}
```

语义与资源要点：

- `item` 接收原始 `Packet<T>`；`inverted` 与 `restored` 分别来自两次 `flip` 计算的结果，并非从 `Packet<T>` 中移出的字段。
- 严格短路依赖：仅当左侧模式匹配成功后，才执行右侧的计算表达式；若右侧模式匹配失败，则撤销整个候选的全部绑定，后续候选继续接收完整无损的原主语。
- 链式计算、`or` 内部的顺序匹配以及 `let ... else` 均已接入资源检查，且运行时严格保持原始模式树与单次求值。当前中间结果支持内建标量以及具备 `Copy` 依据的无捕获环境代码值，计算表达式遵循前述观察规则；携带拥有型资源、活跃数据指针或副作用的中间结果仍需独立的失败路径清理与来源运输机制，当前显式拒绝。
- **布尔覆盖关联**：对 `bool` 主语，覆盖分析自动关联前项绑定、计算表达式与后项模式（例如 `flag and not flag is true` 与 `flag and not flag is false` 共同穷尽 `bool`）。多个候选由 `or` 连接后再接外层守卫时，守卫使用首个成功候选的导出绑定，失败时不再回退尝试同一 `or` 的后续候选；未知调用的计算结果不能提供精确覆盖证明。
- **数据主语内存摘要与可调用聚合身份传播**：
  - 顺序计算模式完整参与函数内存摘要：计算表达式中的内存读取与调用足迹均被保留，新生成的计算绑定按自身结果类型建立，不错误继承原主语字段的指针来源。`let ... else` 的失败分支使用匹配前的环境，其返回指针来源与成功路径一并汇总。摘要不能替代候选观察规则和仿射检查，也不会导致运行时重放；含数据指针的聚合主语仍需独立的来源运输契约。
  - 含可调用值的聚合采用专门的身份传播路径：枚举载荷字段以 `(variant, field_index)` 精确区分，`match`、`or` 与 `let ... else` 解构均完整保留具名函数及已知闭包捕获信息。不同变体中**不存在的字段**与**来源未知的实际字段**严格区分，未知回调绝不能借某个空变体分支混得合法调用权限。资源检查向内存求解器导出这些证据时同样保留变体路径（含匿名回调载荷以及被闭包再次捕获的枚举）。调用点始终按真实所有者核验读写足迹与返回别名，已移动的所有者不会因为曾被装入枚举而起死回生。
  - 当闭包将捕获的枚举从一个变体覆写为另一个携带固定回调定义的变体时，内存摘要保留初始不活动载荷事实并汇总后续可能遇到的全部回调身份，运行时则仅执行当前活跃变体的回调。不活动载荷的空来源在调试转储中记为 `(absent-variant)`，它必须源自合法构造或已经过校验的枚举标签，严禁用来掩盖未知回调。来自当次调用输入的动态回调替换仍需显式环境状态转移契约，不能当作跨调用复用的固定定义。对可恢复的 `Copy` 捕获，递归工厂返回可更新闭包时，可借助经不动点检验的跨调用候选集合重建代码证据（但不会把已执行过的闭包错误回卷到构造初始态）；当固定定义捕获纯数据枚举时，标签与字段值按运行时数据抽象，所有潜在读取目标照常计入内存摘要。

##### 可调用聚合与闭包变体覆写的摘要规则对照表

| 场景 | 内存摘要 / 代码身份表示 | 静态安全边界 |
|------|--------------------------|--------------|
| 枚举多变体携带不同具名回调 | 按 `(variant, field_index)` 分别追踪各变体位置的回调身份 | 未命中变体的空载荷与“来源未知的实际回调”严格区分，未知回调不得混入权限 |
| 构造或已验标签下不活动的变体载荷 | 摘要调试转储中标记为 `(absent-variant)` | 必须源自确定构造或已校验标签，禁止用来掩盖未知动态回调 |
| 闭包将捕获的枚举改写为另一固定回调变体 | 保留初始 `(absent-variant)` 事实并汇总所有可达固定回调身份 | 运行时仅执行当前活跃变体；动态传入回调替换需显式环境状态转移契约 |
| 递归工厂返回带 `Copy` 捕获的可更新闭包 | 经不动点校验的跨调用候选集合重建代码证据 | 绝不将已执行过的闭包错误回卷至初始构造状态 |
| 固定定义捕获纯数据枚举 | 枚举标签与字段值按运行时数据抽象 | 所有潜在内存读取目标照常汇总进入函数内存摘要 |

```flurry
typealias StepFn = fn(*u32) -> u32;

fn read_first(p: *u32) -> u32 { p.* }
fn read_plus_one(p: *u32) -> u32 { p.* + 1u32 }

enum CallbackState {
    idle,
    stage_a(StepFn),
    stage_b(StepFn),
}

-- match / or / let-else 解构均按 (variant, field_index) 精确保留具名回调身份
fn dispatch_known_callback(state: CallbackState, cell: *u32) -> u32 {
    state match {
        .idle => 0u32,
        .stage_a(cb) or .stage_b(cb) => cb(cell),
    }
}
```

上例中，`.stage_a.0` 与 `.stage_b.0` 各自的已知回调身份在 `or` 汇聚后保留为 `{read_first, read_plus_one}` 候选集，调用点 `cb(cell)` 按两个已知目标的并集核验对 `cell` 的只读足迹，而不会因为 `.idle` 变体不含回调字段就误放行未知动态回调。

#### 观察块、临时聚合、代码值与默认实参

除单个表达式外，顺序计算与模式守卫也支持通过 `do { ... }` 块组织局部步骤，并处理临时聚合、已知代码值与默认参数：

```flurry
fn inspect_block(packet: Packet<T>) -> bool where T {
    let item and do {
        let original = item.ready;
        var result = not original;
        result = not result;
        accept(result)
    } is true = packet else { return false; };
    item.ready
}
```

1. **观察块的局部作用域与写入边界**：
   - `do { ... }` 观察块中的局部声明、嵌套块、内部条件分支、标量调用以及对**当前块内局部 `var` 标量**的赋值均已接通；块结束后，最终表达式的值交付给右侧模式接收。
   - 失败候选不会在作用域中遗留这些局部变量；后续候选各自独立求值，绝不为了构造清理计划而重放前一候选的计算步骤。
   - **禁止操作**：观察块中禁止修改外部变量、建立活跃数据指针绑定、消费候选主语所有者，或直接向外层函数执行 `return`（这些操作需要一般候选事务承担失败路径恢复责任）。块内私有创建的无指针资源可以正常建立并交付，前提是其涉及的调用与析构均具备不拒绝依据。

2. **守卫中的构造表达式、属性调用与临时聚合观测**：
   - 守卫内部的结构体构造与属性调用按普通表达式解析（例如 `_ if Probe { flag: value }.flag`），无需为了避开模式歧义而额外加括号。此规则统一适用于 `match` 守卫、`let ... else`、`if ... is` 守卫以及 `inline for` 的过滤条件；解析同时保留外层控制流大括号与 `if ... is` 的 `do` 边界（遇边界歧义时使用圆括号明确范围）。
   - 守卫中的直接函数调用可以直接交付本次表达式当场构造的拥有型实参，无需额外包一层 `do`：

```flurry
struct Probe { flag: bool }

fn inspect(probe: Probe) -> bool { probe.flag }

fn choose(value: bool) -> bool {
    value match {
        _ if inspect(Probe { flag: value }) => true,
        _ => false,
    }
}
```

   - 工厂函数返回的临时聚合也可直接投影观察其字段（例如 `make_probe().flag` 或 `inspect_bool(make_probe().flag)`）。工厂产物始终保留完整的临时所有者身份与析构责任，读取其中的标量字段不会抹去临时对象的清理责任。
   - 复合条件 `left().flag and right().flag` 严格以**单个完整表达式**为临时值清理边界：左侧求值为 `false` 时短路跳过 `right()`；两侧均求值时，先完成两次观察，再按**逆构造顺序**依次清理 `right()` 与 `left()` 的临时聚合，最后才进入选定分支。无论直接书写还是包裹在 `do { ... }` 中、无论内联展开前后，这一清理次序保持严格一致。
   - 相同的临时观察与完整表达式清理规则同样适用于 `make_flag().as(bool)`（`newtype` 按既定转换规则交付底层表示值）与 `make_choice()'tag_name`（仅提取变体名称，枚举临时载荷仍按临时所有者正常清理）。需要注意：**临时包装绝不授予外部绑定 `Copy` 能力**——试图把已有的非 `Copy` 外部值先包装进临时结构再解包，仍会被资源检查拒绝，不能绕过候选失败后必须保留原值的要求。

```flurry
newtype ReadyFlag = pub bool;

enum TempChoice {
    active(Ticket),
    idle,
}

fn make_flag() -> ReadyFlag { true.as(ReadyFlag) }
fn make_choice() -> TempChoice { TempChoice.active(Ticket {}) }

fn observe_temp_views(x: i32) -> bool {
    x match {
        -- make_flag().as(bool) 交付底层 bool；make_choice()'tag_name 仅读取变体名 "active"，
        -- 随后在完整表达式末尾自动清理临时 TempChoice 及其载荷 Ticket，不泄漏也不重放
        _ if make_flag().as(bool) and make_choice()'tag_name == "active" => true,
        _ => false,
    }
}

-- 静态拒绝：不能借临时包装把非 Copy 外部绑定偷渡进守卫消费
-- struct BoxedTicket { inner: Ticket }
-- fn bad_wrap(t: Ticket) -> bool {
--     0 match {
--         _ if inspect_box(BoxedTicket { inner: t }) => true, -- 错误：t 为外部非 Copy 所有者
--         _ => false,
--     }
-- }
```
   - 守卫实参可以是现场构造值、工厂返回值、合法默认实参或其元组包装。调用前完成普通实参准备，调用后按责清理，守卫成功或失败均不重放。观察检查严格保护进入候选时已存在的资源，因此**禁止把候选主语或外部拥有者移动进守卫实参**，哪怕守卫最终返回 `true`。若工厂函数、被调目标或临时值的析构函数存在拒绝可能，当前明确拒绝（内联展开前后遵守同一标准）。
   - 以上标量调用与局部计算块同样纳入函数内存摘要：调用沿用常规函数契约，指针读取计入足迹，块内赋值限定于本块声明的局部标量。摘要如实记录调用可能拒绝的事实，但是否允许出现在可回退候选中最终由资源检查拍板，绝不能凭摘要成功绕过失败路径检查。

3. **观察块中的私有 `Copy` 代码绑定与高阶代码身份**：
   - 观察块允许声明和改写块内私有的 `Copy` 代码值绑定，守卫可直接调用具有已知具名目标的 `Copy` 代码值；若经条件分支汇合了多个具名目标，则**每一个可能目标**都必须满足观察契约且不会拒绝。未知动态目标、带捕获环境的闭包以及尚未取得不拒绝依据的目标均不允许借此入口绕过失败路径检查。

```flurry
trait Copy {}
typealias Action = fn(bool) -> bool;
impl Copy for Action {}

fn invert(value: bool) -> bool { not value }
fn produce() -> Action { invert }

fn inspect_code() -> bool {
    false match {
        _ and produce() is action if action(false) => action(false),
        _ => false,
    }
}
```

   - 在 `inspect_code` 中，`produce()` 仅执行一次，返回的 `action` 在守卫中先调用一次；仅当守卫返回 `true` 时才进入臂体执行第二次 `action(false)`；若守卫失败，已发生的观察与临时清理记录完整保留，随后撤销候选绑定进入下一臂。
   - 代码身份同样可以从工厂调用、条件表达式或局部 `do` 块结果中取得，因此守卫可直接书写 `produce()(false)`，或把 `produce()` 作为实参传入已知高阶函数。安全校验核对的是**实际结果的代码身份**：工厂本身不会拒绝并不等价于它返回的代码目标不会拒绝，**两层目标都必须通过不拒绝检验**。临时被调用值在当次观察表达式边界内完成清理，工厂不会因契约检查而被重复执行。

4. **观察计算内部的嵌套 `match`**：
   - 观察计算允许内嵌 `match` 来选取标量或 `Copy` 代码结果；每个可达分支在各自独立的模式绑定环境中检查，内层失败候选的计算照常执行，最终由成功分支交付结果：

```flurry
fn unchanged(value: bool) -> bool { value }

fn inspect_choice(flag: bool) -> bool {
    false match {
        _ and (flag match {
            true => produce(),
            false => unchanged,
        }) is action if action(false) => true,
        _ => false,
    }
}
```

   - 当 `flag` 为 `true` 时调用一次 `produce()` 再调用返回的 `invert`；为 `false` 时直接选用 `unchanged` 并落入外层 `_` 分支。内层 `match` 严禁借分支掩盖外部写入、拒绝路径或向外层函数 `return`。当前该观察入口的主语与结果限于内建标量及 `Copy` 代码值；携带拥有型资源的主语仍须一般候选事务处理。

5. **观察块内的不可反驳局部模式绑定与 `let ... else` 记录保真**：
   - 观察块内可使用不带 `else` 的局部模式声明，直接复用前端已证明的不可反驳性：

```flurry
fn inspect_local_pattern() -> bool {
    false match {
        _ and do {
            let _ and produce() is action = false;
            action
        } is next => next(false),
    }
}
```

   - 上例中 `action` 作用域仅限于 `do` 块内部，`next` 接收块交付的 `Copy` 代码值。局部模式计算仍严格遵守观察规则（禁止写外部变量）；观察块内部的 `let ... else` 及向外层控制流退出仍需一般失败路径契约。对普通 `let ... else`，已经执行过的模式计算与守卫观察记录必须完整保留，**即使守卫恒为 `false`**，也不能将其连同成功绑定计划一起静默丢弃。

6. **观察调用中的默认实参**：
   - 观察调用允许省略带有合法默认值的标量或 `Copy` 代码参数。显式传入的实参先在调用者环境中求值准备，默认值再按形参声明顺序在独立形参环境中依次求值，且每个默认表达式只能读取此前已准备好的形参：

```flurry
fn opposite(value: bool) -> bool { not value }

fn select(
    value: bool,
    .second: bool = opposite(value),
    .third: bool = opposite(second),
) -> bool {
    third
}

fn inspect_defaults() -> bool {
    false match {
        _ if select(true) => true,
        _ => false,
    }
}
```

   - 上例中两次 `opposite` 按参数声明顺序各调用一次。若调用处显式供应 `.second`，则跳过其默认表达式，`.third` 随后读取显式传入值。默认值表达式自身必须通过 P3 纯度检查，被调用目标的不拒绝性继续独立检查。默认回调的代码身份仅归属于实际执行的该次默认求值——若调用处显式传入了未知回调，绝不能沿用被跳过默认回调的安全依据。

7. **先执行计算不被后续字段不匹配取消**：
   - 当同一个聚合模式中前面的字段包含顺序计算而后面的字段匹配失败时，先前已经发生的计算及其内存安全义务**绝不能被取消**：

```flurry
struct Pair { left: bool, right: bool }

fn inspect_pair(gate: *bool) -> bool {
    Pair { left: true, right: true } match {
        { left: _ and gate.* is _, right: false } => false,
        _ => true,
    }
}
```

   - 第一候选先执行了 `gate.*` 读取，随后因 `right: false` 不匹配而转入第二候选。编译器必须保留这次 `gate.*` 读取的内存可达性与访问资格义务（该规则对枚举标签不匹配、主语先存局部变量以及守卫失败同样生效）。确定不可达的臂体可以安全排除；仅当纯结构匹配本身不包含任何可执行计算步骤时，编译器才可利用后续字段的确定不匹配进行剪枝。

8. **全 `Copy` 导出绑定的跨位置 `or` 复制**：
   - 当 `or` 模式导出的全部用户绑定都具备 `Copy` 能力时，不同候选允许直接从不同位置复制取值，而无需外层 `as`：

```flurry
enum Signal where T {
    left(bool, T),
    right(T, bool),
}

fn enabled(value: Signal<T>) -> bool where T {
    value match {
        .left(flag, _) or .right(_, flag) => flag,
    }
}
```

   - 两处 `flag` 位置各异，但各自均为 `bool` 副本。实现分别校验两个候选，并按对应导出绑定合并指针来源、回调身份与可用性证据（绝不把单一候选的来源误作全部候选的来源）。原主语的实际变体及完整载荷保持原样直至到达析构边界，无需将父对象拆分为异构残余布局；需要同时转移整个主语时可在外层附加 `as whole`。非 `Copy` 仿射载荷继续走前文的条件移动与残余清理计划，不会误用 `Copy` 路径免除移动责任。

##### 观察阶段许可与拒绝操作速查矩阵

为帮助开发者与编译器实现者清晰界定候选观察表达式（含守卫 `if expr`、顺序计算 `and expr is pat` 与 `do { ... }` 观察块）的合法边界，下表汇总了当前观察检查规则：

| 操作形态 | 是否允许 | 资源与安全检查契约 |
|----------|----------|--------------------|
| 读取候选未提交绑定的标量 / `Copy` 字段 | 允许 | 仅复制标量，失败时原主语完好无损 |
| 在 `do { ... }` 中声明、修改本块局部 `var` 标量 | 允许 | 候选失败时自动丢弃，不污染外部环境 |
| 在 `do { ... }` 中创建并交付块内私有无指针资源 | 允许 | 要求涉及的构造、调用与析构均具备不拒绝依据 |
| 现场构造临时聚合传入守卫调用（`inspect(Probe { ... })`） | 允许 | 按单条完整表达式边界逆序清理临时对象 |
| 观察工厂临时聚合的标量字段 / `.as(bool)` / `'tag_name` | 允许 | 保留临时聚合的完整所有者与逆序析构责任 |
| 向具名/已实例化函数传递已知来源的只读指针实参 | 允许 | 核验实参本身及 callee 摘要：禁止写入调用者内存、未验证清理与规格拒绝 |
| 调用具名或经工厂/条件/块得到的 `Copy` 代码值 | 允许 | 须同时校验工厂层与返回代码目标层均不拒绝；分支汇合时校验全部目标 |
| 观察块内使用嵌套 `match` 与不可反驳局部 `let` | 允许 | 主语与结果限于标量与 `Copy` 代码值；严禁隐藏外部写入或外层 `return` |
| 省略具有合法默认值的标量或 `Copy` 代码参数 | 允许 | 显式实参先求值，默认值按声明序在独立形参环境求值并须通过 P3 检查 |
| 修改外部变量或通过条件选址隐藏对调用者内存的写入 | **拒绝** | 候选失败无法撤销外部写入，需要一般候选事务机制 |
| 将候选主语或外部非 `Copy` 所有者移动进守卫实参 | **拒绝** | 即使守卫最终返回 `true` 也不允许提前消费外部所有者 |
| 在观察块内建立活跃数据指针绑定或向外层 `return` | **拒绝** | 需要完整失败路径事务与控制流恢复契约 |
| 调用未知动态回调、带捕获环境闭包或可能拒绝的工厂/析构 | **拒绝** | 无法静态证明无副作用与不拒绝保证 |
| 先将外部非 `Copy` 值包进临时结构再解包以绕过 `Copy` | **拒绝** | 临时包装绝不授予外部绑定 `Copy` 能力 |

##### 临时聚合清理顺序与两层代码身份校验示例

```flurry
struct GuardBox {
    flag: bool,
}

fn make_left() -> GuardBox { GuardBox { flag: true } }
fn make_right() -> GuardBox { GuardBox { flag: false } }

fn short_circuit_temp_order(x: i32) -> bool {
    x match {
        -- 1. 先求值 make_left()，读取 .flag（true）
        -- 2. 再求值 make_right()，读取 .flag（false）
        -- 3. 按完整表达式边界逆构造顺序先析构 right 临时值，再析构 left 临时值
        -- 4. 守卫结果为 false，进入下一臂；若 make_left().flag 为 false 则短路不调用 make_right()
        _ if make_left().flag and make_right().flag => true,
        _ => false,
    }
}

-- 默认回调代码身份不跨显式实参沿用示意：
-- fn run_cb(.cb: Action = invert) -> bool { cb(false) }
-- 守卫中写 run_cb() 合法（使用已知不拒绝默认回调 invert）；
-- 若显式传入未知动态回调 run_cb(.cb = unknown_fn)，则不能沿用被跳过默认值 invert 的安全依据。
```

---

### 匿名结构体的字段模式

经由属性收集参数生成的匿名结构体同样支持按字段名解构。模式中的字段书写次序不必与构造次序一致，省略字段不参与匹配；字段所有权交付与残余字段清理遵循普通结构体移动规则：

```flurry
fn build(...properties: T) -> T where T { properties }

fn read() -> bool {
    let options = build { enabled: true, nested: build { value: false } };
    let { nested: { value }, enabled } = options;
    enabled and not value
}
```

嵌套字段可继续组合字面量、守卫、绑定或其他任意模式。引用不存在的未知字段、在同一模式中重复列出同一字段，以及在多臂 `match` 中未能覆盖全部可能输入的情况，均会被静态拒绝。

```flurry
-- 合法：嵌套匿名结构体搭配字面量与守卫，字段书写顺序与构造顺序无关
fn check_options() -> bool {
    let opts = build { flag: true, nested: build { code: 200u16, active: true } };
    opts match {
        { nested: { active: true, code }, flag: true } if code == 200u16 => true,
        _ => false,
    }
}

-- 静态拒绝示例：
-- 1. 引用不存在的未知字段：let { nonexistent } = opts;
-- 2. 同一模式重复绑定同一字段：let { flag: a, flag: b } = opts;
-- 3. 多臂 match 未覆盖所有可能取值且缺少 '_' 兜底臂：
--    opts match { { flag: true } => 1 } -- 缺少 flag == false 分支
```

此外，对匿名结构体的部分字段解构同样遵循普通移动与残余清理规则：未被模式提及的省略字段（若持有需要析构的资源）会在解构表达式或匹配臂边界按声明规则自动清理，不会发生静默泄漏。

---

### 模式优先级与括号

模式优先级决定同一模式内部各组合子的结合范围，**不改变**多臂 `match` 自上而下的尝试顺序。下表按结合力**从紧到松**排列；同一层级连续出现时按从左到右结合，圆括号 `(...)` 始终优先界定一个完整子模式。

| 结合层次 | 语法形式 | 结合与校验方式 |
|----------|----------|----------------|
| 1（最紧）名称投影 | `E.variant` | 先解析完整的变体或模式头 |
| 2 应用 | `P(...)`、`P{...}`、`E<...>` | 形成载荷解构或泛型类型模式 |
| 3 成功包装 | `p?`、`p!` | 紧贴作用于左侧已形成的子模式 |
| 4 选择 | `p or q` | 两侧独立检查，导出的用户绑定集合与类型须兼容 |
| 5 整体绑定 | `p as name` | 将左侧整个模式匹配到的完整值绑定为 `name` |
| 6（最松）守卫与顺序匹配 | `p if expr`、`p and expr is q` | 附加在左侧已完整形成的模式之后 |

典型结合解析结果：

- `1 or 2 as value` 解析为 `(1 or 2) as value`；
- `n? as whole` 中 `n` 绑定解包后的内部载荷，`whole` 绑定整个成功的 `?T`；
- 守卫 `if expr` 后的 `expr` 按普通**表达式语法**解析，其中的 `and`、`or` 属于布尔/位逻辑运算，绝不会误判为模式层的 `or` 选择。

#### 前缀模式、范围模式与括号分组

- **前缀模式**：`not`、`error`、`ref`、`async` 取得当前语法范围内其后的完整子模式。
- **范围端点**：范围模式端点按当前语法边界读取；当范围模式与 `as`、`or` 等组合相接时，应使用圆括号显式划定范围，例如 `(10..20) as value`、`(10..20) or 30`。前缀与范围模式遵循模式自身的语法规则，不能仅凭“外观类似表达式运算符”就套用表达式优先级表。
- **括号不新增解构层**：圆括号用于显式分组，与单元素元组及 unit 模式严格区分：

| 形式 | 语义 |
|------|------|
| `(p)` | 分组：直接以 `p` 匹配原主语（不解包元组） |
| `(p,)` | 单元素元组模式（必须带尾随逗号） |
| `(p, q)` | 两元素元组模式 |
| `()` | unit 模式（匹配 `void` 的 `()`） |

例如：

- `(1 or 2)?` 将选择放在可选值内部；而 `1? or 2?` 分别匹配两个存在分支；
- `not (1 or 2)` 否定整组选择；而 `(not 1) or 2` 仅否定第一支；
- 括号只改变语法分组，**不会**让原本非法的模式绑定变合法（例如 `or` 两支导出不兼容绑定时，加括号依然静态拒绝）。

#### 取反模式 `not` 对聚合与各值域的精确覆盖规则

`not` 模式不仅支持基础标量，还支持观察仅含受支持标量字段的 `struct` 与 `enum`（及其任意深度的嵌套组合）：

```flurry
struct Flag { value: bool }
enum State { idle, ready(Flag) }

fn is_not_ready(state: State) -> bool {
    state match {
        not .ready({ value: true }) => true,
        .ready({ value: true }) => false,
    }
}
```

`not` 取反及覆盖分析的完整规范如下：

1. **执行语义与资源门槛**：取反先完整执行内层候选匹配（包含标签检查、字段比较与内层守卫），随后将匹配结果取反；内层建立的任何绑定均**不会**向成功的外层候选导出。运行时执行仍要求被观察的 `State` 与 `Flag` 具备 `Copy` 依据，并递归检查清理责任——类型结构在静态上可观察本身不构成 `Copy` 证明。含指针字段的聚合当前不在取反支持范围内。泛型字段可利用当前作用域中已证明的类型等式，但不会为了寻找字段类型而展开 normal-form 头。
2. **互补穷尽与保守回退**：上例两支精确互补，无需额外 `_` 臂。覆盖分析支持布尔字段、空载荷以及元组/结构体/枚举嵌套构造模式及其 `or` 的精确求补，完整保留跨字段相关性。该求补转换仅用于静态覆盖证明，运行时仍忠实执行原候选与守卫。遇到未知守卫、自定义提取器调用、无法精确求补的结构或分析预算耗尽时，分析返回 `Unknown`，绝不将不可证明分支当作“不匹配”再取反，也绝不放行缺少覆盖的 `match`。
3. **布尔字段的候选局部守卫**：布尔字段上的候选局部守卫可精确求补，例如 `not .ready({ value: flag if flag })` 与 `.ready({ value: flag if flag })` 互补；直接匹配 `bool` 时，`flag if flag` 与 `flag if not flag` 共同穷尽 `bool`。分析支持布尔等值与逻辑组合，但不接受外部变量或未知函数调用作为候选证据；即使静态已证明穷尽，运行时仍按源码顺序执行守卫，并在某个 `or` 候选成功后停止尝试后续候选。
4. **守卫块中的局部标量赋值**：布尔、整数、`char` 以及精确 `Float`、`f32`、`f64` 的守卫 `do` 块均支持声明并更新局部标量（例如 `x if do { var selected = x < 10; selected = not selected; selected }`）。覆盖分析精确保留赋值前已保存的值，并按赋值后的最新状态检查最终结果；浮点阈值与布尔判断均可保存后更新（`f32` / `f64` 继续严格保留 `NaN` 与 `±0.0` 语义）。对外部绑定或投影位置的写入不视为可证明局部计算；先调用未知函数再覆盖其局部变量结果，不会消除该调用已被执行的事实，因此不能借后续赋值伪造精确覆盖证据。
5. **整数与字符字段区间求补**：例如 `not (.number(-5..=5) or .letter('a'..='z'))` 与括号内原模式共同穷尽对应 `enum`。求补前必须先获得精确的字段匹配区域，仅有保守正向估计时严禁取反。范围检查使用候选局部主语观察，不导出内部临时绑定，因此多个范围分支的 `or` 不要求这些内部临时绑定同名。依赖外部变量或未知调用的守卫仍需额外覆盖分支。
6. **浮点字段求补**：精确 comptime `Float` 保留精确端点；`f32` / `f64` 保留 `NaN` 无序类并将 `+0.0` / `-0.0` 归为同一相等类。因此 `not .some(0.0..1.0)` 接纳载荷为 `NaN` 的 `.some`，绝不能改写成两个反向有序比较的并集；`NaN` 字面量模式本身不匹配任何值，对其求补同样不能遗漏 `NaN`。自相等、非自相等与未知守卫仍按完整浮点域检验，不会因为嵌套在枚举内部就获得额外覆盖特权。
7. **`Symbol` 字段的开放域求补**：`Symbol` 字段的补集始终包含所有未在源码中显式列举的符号。例如 `not (.some(.red) or .some(.blue))` 既匹配其他枚举变体，也匹配 `.some(.green)` 以及任何其他 `Symbol`。覆盖分析始终保留代表“其余未列举符号”的相等类；仅列举有限个 `Symbol` 字面量永远无法穷尽开放的 `Symbol` 域。自包含的符号相等比较守卫支持精确求补，依赖外部变量或未知调用的字段守卫则不提供聚合补集证据。
8. **错误结果 `!E T` 的成功与错误分支区分**：

```flurry
enum Failure { bad(bool) }
typealias Outcome = ![Failure] bool;

fn not_bad(value: Outcome) -> bool {
    value match {
        not (error .bad(true)) => true,
        error .bad(true) => false,
    }
}
```

   在 `not_bad` 中，第一分支接纳全部成功值（`true!`、`false!`）以及 `error Failure.bad(false)`；`not true!` 则接纳成功值 `false!` 以及全部错误分支。覆盖分析逐一保留完整的错误类型身份（例如 `Failure<bool>` 与 `Failure<u8>` 绝不错误合并）；成功载荷为 `void` 时同样支持匹配与取反。上述分支规则完全保持错误与代数效应各自的独立 ABI。运行时执行仍要求结果聚合及其非内建载荷具备 `Copy` 依据，并检验所有分支的清理责任，绝不因当前运行时标签而跳过其他分支载荷的检查。

```flurry
-- 1. 成功载荷为 void 时的错误结果匹配与取反
enum WriteErr {
    Full,
    Closed,
}

fn did_not_close(res: !WriteErr void) -> bool {
    res match {
        not (error WriteErr.Closed) => true, -- 匹配 ()! 以及 error WriteErr.Full
        error WriteErr.Closed => false,
    }
}

-- 2. 泛型错误行保留完整错误类型身份：TagErr<bool> 与 TagErr<u8> 绝不合并
enum TagErr where T {
    Code(T),
}

fn classify_generic_err(res: ![TagErr<bool>, TagErr<u8>] bool) -> u8 {
    res match {
        true! => 1u8,
        false! => 2u8,
        error TagErr<bool>.Code(_) => 3u8,
        error TagErr<u8>.Code(_) => 4u8,
    }
}
```

如果将 `classify_generic_err` 中最后一个 `TagErr<u8>` 分支省略，覆盖分析不会因为 `TagErr<bool>` 已经出现就将其合并覆盖，而是精准报告缺失 `error TagErr<u8>.Code(_)` 分支。

##### 全值域 `not` 求补与覆盖证明速查矩阵

| 值域类型 | `not` 补集模型 | 精确求补示例 | 典型不可穷尽 / 拒绝情形 |
|----------|----------------|--------------|--------------------------|
| `bool` | 封闭二值域 `{true, false}` | `flag if flag` 与 `flag if not flag` 互补 | 守卫调用未知外部函数 |
| 整数与 `char` | 离散有限有序区间集合 | `not (-5..=5)` 与 `-5..=5` 互补 | 未知守卫或计算型区间端点 |
| 精确 comptime `Float` | 实数精确有序区间（无 `NaN`） | `not (0.0..1.0)` 与 `0.0..1.0` 互补 | 触及可达未知条件 |
| 运行期 `f32` / `f64` | 有序区间 + 独立 `NaN` 类（`+0.0 == -0.0`） | `not .some(0.0..1.0)`（含 `NaN`）与 `.some(0.0..1.0)` | 试图将 `not (0.0..1.0)` 拆成 `< 0.0` 与 `>= 1.0` 会漏掉 `NaN` |
| `Symbol` | 显式符号集 + 开放“其余未知符号”类 | `not (.some(.red) or .some(.blue))`（包含 `.some(.green)`） | 仅列举有限个 `.a` / `.b` / `.c` 永远无法穷尽 `Symbol` |
| 标量 `struct` / `enum` / `Tuple` | 变体与字段笛卡尔积求补（保留跨字段关联） | `not .ready({ value: true })` 与 `.ready({ value: true })` | 聚合含指针字段，或缺少 `Copy` / `Drop` 依据 |
| 错误限定类型 `!E T` / `![E1, E2] T` | 成功分支 + 各独立错误类型身份分支（不合并不同泛型实例） | `not (error .bad(true))` 与 `error .bad(true)` | 合并 `Failure<bool>` 与 `Failure<u8>` 或跳过其他变体清理检查 |

##### 模式优先级与括号分组对照示例

| 源码模式 | 等价完全加括号形式 | 语义说明 |
|----------|--------------------|----------|
| `1 or 2 as value` | `(1 or 2) as value` | `or`（4 级）紧于 `as`（5 级） |
| `n? as whole` | `(n?) as whole` | `?`（3 级）紧于 `as`（5 级），`n` 得载荷、`whole` 得 `?T` |
| `(1 or 2)?` | `(1 or 2)?` | 选择位于可选载荷内部 |
| `1? or 2?` | `(1?) or (2?)` | 两个存在分支的顶层选择 |
| `not (1 or 2)` | `not (1 or 2)` | 否定整组选择（既非 `1` 也非 `2`） |
| `(not 1) or 2` | `(not 1) or 2` | 否定仅限于第一支（实际匹配所有值，因 `2 != 1`） |
| `(10..20) as value` | `(10..20) as value` | 范围端点配合括号与 `as` 组合，避免边界歧义 |
| `(p)` / `(p,)` / `()` | 分组 / 单元素元组 / unit | 普通分组不增加元组解构层 |

```flurry
-- Symbol 开放域取反示例：not 分支自动涵盖 .green 及一切未列举符号
enum TagBox {
    empty,
    some(Symbol),
}

fn is_primary(box: TagBox) -> bool {
    box match {
        .some(.red) or .some(.blue) => true,
        not (.some(.red) or .some(.blue)) => false,
    }
}

-- 静态拒绝：括号不能使导出绑定集合不一致的 or 模式变合法
-- fn mismatched_or_bindings(pair: Tuple<i32, i32>) -> i32 {
--     pair match {
--         ((0, x) or (y, 0)) => x, -- 静态错误：两支绑定名不匹配（x vs y）
--         _ => 0,
--     }
-- }
```

---

### 与表达式对偶的模式

| 模式写法 | 对应类型 | 对偶的表达式侧 |
|----------|----------|----------------|
| `pat?` | `?T`（可选类型） | 可选值的存在解包 / 后缀传播 `?` |
| `pat!` | `!E T`（错误限定类型） | 错误结果的成功值提取 / 后缀传播 `!` |
| `error pat` | `!E T`（错误限定类型） | 错误分支构造 `error expr` |

---

### 原位借用错误结果

在运行时对指向错误结果的单层指针 `*!E T` 直接应用成功模式 `pat!` 或错误模式 `error pat` 时，模式执行**单层原位借用观察**，不复制也不移出载荷：

- `value!` 将活动成功载荷的地址绑定为 `*T`；
- `error err` 将所选活跃错误载荷的地址绑定为 `*E`（在多错误行 `![E1, E2] T` 上按匹配选中的具体错误类型确定对应指针类型）。
- 按值匹配 `!E T` 时的原有绑定与移动规则保持不变。

```flurry
enum ReadErr { Missing, }

fn success(p: *!ReadErr i32) -> &p ?*i32 {
    p match {
        value! => value,
        error err => null,
    }
}
```

关键契约边界：

- 两个分支得到的内部指针均从原主语 `p` 继承可达性与存活期；
- 匹配过程仅检查结果标签，不拷贝也不移动内部载荷；
- 允许经由取得的载荷指针原位修改其内容；一旦通过外层指针替换整个错误结果，先前取得的内部载荷指针立即失效；
- 严禁经由该借用指针移出非 `Copy` 载荷，也**不会**隐式穿透第二层指针（例如 `**!E T` 须显式解引用一层）。

```flurry
enum ParseErr { BadSyntax, }
enum IoErr { Eof, }

-- 合法：对多错误行指针原位借用，按错误变体匹配并原位修改成功载荷
fn bump_in_place(slot: *![ParseErr, IoErr] i32) -> bool {
    slot match {
        val! => {
            val.* = val.* + 1; -- 经由 *i32 原位更新
            true
        },
        error ParseErr.BadSyntax => false,
        error IoErr.Eof => false,
    }
}

-- 静态拒绝示例：
-- 1. 替换整个错误结果后继续使用先前取得的内部载荷指针（指针已失效）：
--    slot match { val! => { slot.* = error ReadErr.Missing; let _ = val.*; }, _ => () }
-- 2. 经由借用指针移出非 Copy 载荷：
--    fn bad_move(slot: *!ReadErr Packet<Ticket>) -> Packet<Ticket> {
--        slot match { p! => p.*, error _ => ... } -- 静态错误：不能经指针移出非 Copy 值
--    }
-- 3. 试图对 **!ReadErr i32 直接使用 value!（不隐式穿透第二层指针）：
--    需显式写 slot.* match { value! => ..., error _ => ... }
```

---

### 位向量模式

位向量模式（`0b` / `0o` / `0x` 分段匹配、`<expr>` 编译期段、`(pattern : expr)` 定宽绑定与跨元素 DST 布局）仅适用于 `BitVec`（及满足 `base_type` 规则的枚举表示模式），完整规范见 [位向量模式](bitvec.md)。

---

### `case` 定义的自定义模式

用户类型或 `impl` 块可以通过 `case` 声明自定义模式视图，使领域抽象在不暴露内部存储细节的前提下直接融入模式匹配：

```text
case name(self_or_ref_self, ...) -> ReturnType
where ...
{ ... }
```

核心规范：

- **接收者参数**：首参数通常为按值 `self` 或只读指针 `*self`。
- **签名返回类型**：返回类型必须显式写在签名上；解构类 `case` 通常返回**可选元组**（如 `?Tuple<...>`），其中 `null` 表示“本 `case` 不匹配”，非 `null` 则将其元组元素依次交付给匹配臂中的子模式绑定；谓词类 `case` 可返回 `bool` 表示是否命中。
- **匹配侧语法**：写作 `.name` 或 `.name(pat*)`，与符号及枚举变体保持完全一致的点号风格。
- **惰性字段投影优势**：当匹配臂中忽略了部分位置（如 `.adult(name, _)`）时，实现不必强制读取未使用的字段——这是设计 `case` 视图而非要求普通函数强行构造完整元组的重要动机之一。
- **纯度标注与决策 DAG 接入**：接收 `*self` 只读观察的 `case` 可标注 `^attrs.purity.p3`，按值接收 `self` 且无指针解引用的 `case` 可声明为 `pure case`（P4/P5），从而自动接入单次观察懒缓存与 `pattern_automata` 决策 DAG 降码（详见下文「自定义视图纯度/稳定性分级」及 [运行时纯度](../../resource-management/runtime-purity.md)）。

```flurry
struct RangeBox {
    lo: i32,
    hi: i32,

    -- 只读参数内存的谓词型 case（P3 纯度，可进入单次观察缓存）
    ^attrs.purity.p3
    pub case empty(*self) -> bool {
        self.lo.* >= self.hi.*
    }

    -- 解构型 case：返回 ?Tuple<i32, i32>
    ^attrs.purity.p3
    pub case span(*self) -> ?Tuple<i32, i32> {
        if self.lo.* < self.hi.* {
            (self.lo.*, self.hi.*)
        } else {
            null
        }
    }
}

fn describe_range(r: RangeBox) -> i32 {
    r match {
        .empty => 0,
        .span(lo, hi) => hi - lo,
        _ => 0,
    }
}
```

---

## 常见示例

### 基础组合、解构与自定义 `case`

```flurry
-- 字面量 / 范围 / or / _
fn classify_score(score: i32) -> str {
    score match {
        100 => "perfect",
        90..=99 => "excellent",
        60..=89 => "pass",
        0 or 1 => "near_zero",
        _ => "other",
    }
}

-- 符号与枚举变体
fn status_message(status: Status) -> str {
    status match {
        .ok => "ok",
        .pending => "wait",
        .error => "fail",
    }
}

fn handle_msg(msg: Msg) {
    if msg is do {
        .quit => shutdown(),
        .write(text) => write_all(text),
        .move { x, y } => move_to(x, y),
    }
}

-- 结构体、列表、as、守卫
fn on_y_axis(point: Point) {
    if point is { x: 0, y } do {
        println("{}", y);
    }
}

fn split_head(items: List<i32>) {
    items match {
        [] => println("empty"),
        [only] => println("{}", only),
        [first, second, ...rest] => println("{}, {}, {}", first, second, rest),
    }
}

fn same_xy(point: Point) {
    if point is { x, y } if x == y do {
        println("diagonal");
    }
}

fn keep_move(msg: Msg) {
    if msg is .move { x, y } as whole do {
        record(whole);
        move_to(x, y);
    }
}

-- and is：链式继续匹配
fn enroll(student: Student, course: Course) {
    if student is { class_id: id? }
        and get_class(id) is class?
        and get_major(class.major_id) is major?
        if course.satisfied(major)
    do {
        accept(student, course);
    }
}

-- 与表达式对偶：? / ! / error
fn from_option(opt: ?i32) -> i32 {
    if opt is n? do {
        n
    } else {
        0
    }
}

fn from_result(result: !IoErr i32) -> i32 {
    if result is v! do {
        v
    } else if result is error e do {
        eprintln("{}", e);
        0
    } else {
        0
    }
}

-- let / var：解构；可反驳模式可接 else（else 须发散）
fn unpack_pair(pair: Tuple<i32, i32>) -> i32 {
    let (x, y) = pair;
    x + y
}

fn require_adult(student: ?Student) -> str {
    let s? = student else {
        return "missing";
    }
    let .adult(display, _) = s else {
        return "minor";
    }
    display
}

fn mut_coords(start: Point) {
    var { x, y } = start;
    x = x + 1;
    y = y + 1;
    save(x, y);
}

-- case：自定义匹配视图（返回 ?Tuple；null 表示本 case 不匹配）
struct Student {
    name: str,
    age: usize,

    pub case adult(*self) -> ?Tuple<str, usize> {
        if self.age.* >= 18 {
            (self.name, self.age)
        } else {
            null
        }
    }
}

fn greet(student: Student) {
    student match {
        .adult(name, age) => greet_adult(name, age),
        _ => greet_minor(),
    }
}
```

（上例中的 `Status`、`Msg`、`Point`、`Student` 等为示意宿主类型；`?Tuple<>` 表示无元素载荷的可选元组；谓词型 `case` 使用 `-> bool` 亦受支持，详见下文决策 DAG 节。）

### 用括号控制匹配范围

```flurry
fn selected(value: ?u32) -> bool {
    value match {
        (1u32 or 2u32)? => true,
        _ => false,
    }
}

fn selected_number(value: u32) -> u32 {
    value match {
        ((10u32..20u32) or 30u32) as number => number,
        _ => 0u32,
    }
}

fn grouped_value(value: u32) -> u32 {
    let (number) = value;
    number
}

test {
    println("{} {}", selected(2u32), selected(null));
    println("{} {}", selected_number(15u32), selected_number(25u32));
    println("{}", grouped_value(9u32));
}
```

依次输出 `true false`、`15 0`、`9`。最后一个 `let (number) = value;` 使用圆括号对 `u32` 分组，不要求 `value` 是单元素元组 `Tuple<u32>`。

---

## 与 Rust / Zig / C / C++ 的关键设计要点

| 维度 | Flurry 设计选择 |
|------|-----------------|
| 多臂入口 | 同时支持 `if ... is do { ... }`（可加 `inline`）与后缀 `expr match { ... }` |
| 必需 `do` 分隔 | 在 `if ... is` 与 `while ... is` 中要求 `do`，消除模式尾部与记录/块 `{ ... }` 的语法歧义 |
| 表达式对偶模式 | `pat?`、`pat!`、`error pat` 与可选/错误限定类型的构造与传播对称 |
| 自定义视图 | 通过 `case` 声明与 `ListPatternView` 等协议扩展模式匹配，匹配侧统一使用 `.name` 或 `[...]` |
| `let` / `var` 解构与 `else` | 左侧直接接受模式，可反驳模式附加发散 `else` 块（语义类似 `let ... else`） |

---

## 运行时实现设计引导

1. **检验与绑定序列**：将模式树编译为按序执行的检验与绑定步骤（或纯/稳定视图下的单次观察决策 DAG）；`or` 表示按序尝试并汇聚绑定，`and ... is` 表示顺序计算依赖。
2. **对偶布局一致**：`pat?`、`pat!` 与 `error pat` 直接对应 `?T` 与 `!E T` 的标签及载荷布局（含 niche 优化与原位借用指针）。
3. **多臂顺序与穷尽保证**：多臂匹配按源码书写顺序尝试，静态穷尽性证明保证必有一臂命中；`_` 作为兜底分支。
4. **`case` 视图执行**：调用（或内联展开）`case` 定义体；返回 `null`（或谓词返回 `false`）则尝试下一候选，有值时将元组载荷绑定到模式参数，未引用的字段可惰性省略。
5. **静态拒绝边界**：非穷尽多臂匹配、`or` 两侧绑定集合或类型不兼容、无效位段、非法重叠所有权交付与非发散 `let ... else`，均在编译期静态拒绝。

---

## 编译器实现引导

1. **优先级与边界解析**：严格按照模式优先级表构建模式树；圆括号先递归解析完整子模式再参与外层组合，精确区分 `(p)`、`(p,)` 与 `()`，保留守卫的表达式边界以及前缀与范围模式的读取范围。
2. **共享检查管线**：`if ... is do { ... }` 与后缀 `match { ... }` 共享同一套臂类型检查、资源检查与穷尽性证明管线。
3. **`case` 检查**：解析签名返回类型与子句，按 `?Tuple<...>`（或 `bool` 谓词）约定校验定义体，并将匹配侧 `.name` 解析至对应 `case` 声明。
4. **纯度与可分析性接口**：预留并接入统一纯度与可分析性分级接口（当前接入详情见下文「自定义视图纯度/稳定性分级」）。
5. **`let` / `var` 复用与发散校验**：`let` / `var` 复用同一模式检查器，可反驳模式强制检查 `else` 块发散。
6. **`or` 候选的同时重命名（Simultaneous Renaming）**：降低 `or` 候选的导出绑定时必须采用**同时重命名**：所有来源值均先从本候选成功导出的绑定集合中读取完毕，再一次性发布到目标绑定集合。环境中原有的同号局部、前一失败候选撤销后恢复的旧局部，绝不能被误当作本候选的来源。来源与目标各自保持唯一，且绝不能覆盖本候选中未参与重命名的另一个导出绑定。解释执行与编译期常量折叠遵循完全相同的规则；当守卫失败或求值预算耗尽时，必须原子撤销当前候选中新建与改名的全部绑定。

##### `or` 候选同时重命名逐步推演与隔离不变式

考虑交错绑定次序的 `or` 模式 `(true, first, second) or (false, second, first)`：

1. **为什么禁止朴素顺序赋值**：假设目标对外导出槽位为 `(slot_first, slot_second)`，而第二候选在局部将元组第 1 位暂存为 `tmp_second`、第 2 位暂存为 `tmp_first`（或局部号恰好与外层/前一候选槽位号重合）。若采用顺序写入 `slot_first = slot_second; slot_second = slot_first;`，第一次写入会直接覆盖原值导致数据损坏或重复释放。
2. **两阶段原子发布协议**：
   - **读取阶段（Read Phase）**：从**本候选成功提交的局部绑定集合**中一次性读取全部来源值至临时暂存向量 `staged[i]`；验证每个来源局部均来自本候选（绝不读取外层同名旧局部，也绝不读取前一失败候选回滚后恢复的旧局部），且所有来源互不重复。
   - **发布阶段（Publish Phase）**：将 `staged[i]` 一次性绑定到对应的唯一目标槽位 `dst[i]`，并验证目标互不重复且不覆写本候选中未参与重命名的其他导出绑定。
3. **失败回滚与求值预算耗尽**：当外层守卫返回 `false` 或编译期解释执行触发步数/燃料预算上限时，必须将本候选中新建与重命名的全部绑定整体撤销，使后续候选或外层错误处理观察到匹配前的洁净环境。

| 异常情形 | 规范要求 | 原因 |
|----------|----------|------|
| 候选内部来源槽位与外层已有局部变量编号重合 | 仅允许读取本候选成功产出的绑定 | 防止外层旧值泄露替代候选提取结果 |
| 前一失败候选撤销后恢复的局部槽位 | 严禁作为后一候选的重命名来源 | 防止失败候选残留状态污染当前候选 |
| 同一重命名映射中出现重复来源或重复目标 | 静态/IR 不变式拒绝 | 避免仿射值被复制两次或导出绑定被覆盖丢失 |
| 外层守卫失败或 comptime 折叠预算耗尽 | 原子撤销本候选新建与改名的全部绑定 | 保证后续臂或报错诊断看到未污染的原主语 |

---

## 纯度与可分析性（待定）

模式匹配对自定义视图的优化能力高度依赖于视图方法的副作用上界与跨候选稳定性：

- **纯度（Purity）**：语言层存在完整的六层运行时纯度分级（P0–P5）；完整定义与验证规则见 [运行时纯度](../../resource-management/runtime-purity.md)。
- **可分析性（Analyzability）**：模式可分析性分级已预留架构边界；通用语言级分级规范仍在进一步细化中。下文详述当前编译器在 `ListPatternView` 与六类自定义视图上已经接通的纯度/稳定性分级与决策 DAG 降码契约。

---

### `ListPatternView` 的当前实现入口

有限列表模式 `[p0, p1, ...]` 已通过显式绑定的 `ListPatternView` 协议接入编译器。对普通（未证明稳定/纯度的）实现，其基础执行语义遵循严格的按序求值契约：

1. 先调用长度方法 `list_pattern_view_get_len(*self)` 检验主语长度是否满足当前臂的长度要求（精确长度或最小前缀长度）；
2. 仅当长度检查通过后，才从索引 `0` 起按顺序逐项调用 `list_pattern_view_get_element(*self, index)` 并执行对应子模式匹配；
3. 任一前置步骤（长度检查、元素子模式或元素守卫）失败时立即短路，跳过余下索引的提取；
4. 若实现不满足稳定或纯度缓存条件，下一个候选臂会重新发起自己的观察，绝不缓存前一候选的方法结果；
5. 后一个元素位置上的子模式或守卫可以直接读取前面元素已经建立的候选绑定。

#### 显式协议定义与基础示例

以下示例展示了当前编译器入口所接受的完整协议形态与具体实现（本例中 `Size` 显式选用 `u64`）：

```flurry
typealias Size = u64;

trait ListView {
    assoc Element: Type;
    fn list_pattern_view_get_len(*self) -> Size;
    unsafe fn list_pattern_view_get_element(*self, comptime index: Size) -> Element;
}

struct Repeated { length: Size, value: bool }

impl ListView for Repeated {
    assoc Element: Type = bool;

    fn list_pattern_view_get_len(*self) -> Size {
        self.length.*
    }

    unsafe fn list_pattern_view_get_element(*self, comptime index: Size) -> bool {
        self.value.*
    }
}

fn same_pair(value: Repeated) -> bool {
    value match {
        [a, (b if a == b)] => true,
        _ => false,
    }
}
```

#### 协议注册、默认 Sysroot 绑定与索引宽度校验

| 配置入口 | 用途 | 默认 Sysroot 绑定 |
|----------|------|-------------------|
| `Protocols.list_pattern` / `Selectors.list_pattern` / `list-pattern-protocol` | 运行时有限列表视图协议 | `builtin.ListPatternView`（经 `builtin.prelude` 导出，长度与索引类型为 `usize`） |
| `--stable-list-pattern-protocol` / `stable-list-pattern-protocol` | 稳定列表视图标记协议 | `builtin.StableListPatternView` |
| `Protocols.comptime_list_pattern` / `Selectors.comptime_list_pattern` / `comptime-list-pattern-protocol` / `--comptime-list-pattern-protocol` | 编译期列表视图协议 | `meta.ComptimeListPatternView`（经 `meta.prelude` 导出） |

核心注册与类型校验约束：

- **显式身份绑定**：仅仅将某个用户 trait 命名为 `ListPatternView` 并**不会**自动将其注册为列表模式协议；必须通过 sysroot 配置或驱动绑定显式指定声明身份。
- **签名核验**：类型检查器在协议绑定处核验关联类型 `Element`、两个方法的接收者形态以及索引参数类型。完整 sysroot 已默认绑定并导出 `builtin.ListPatternView`（长度与索引统一采用 `usize`，由主机编译目标提供真实指针宽度），普通用户只需为自己的容器实现 `builtin.ListPatternView`，无需重复声明协议或手动传入 CLI 参数。
- **自定义替代协议约束**：当驱动显式绑定替代协议时，长度返回值与索引参数必须使用同一个受支持的无符号整数类型，编译器生成编译期索引常量时严格按该类型检查范围；若编译上下文缺失目标平台宽度依据，编译器绝不凭空猜测 `usize` 布局。

#### `unsafe fn` 元素提取前提与 `Stable*PatternView` 标记契约

1. **有限列表的 `unsafe` 边界**：运行时有限列表协议的 `list_pattern_view_get_element` 声明为 `unsafe fn`。调用方必须保证在调用时刻满足前置条件 `index < self.list_pattern_view_get_len()`。由编译器生成的列表模式降码仅在长度检查已通过的分支内提取元素，因此对模式使用者完全安全；直接手动调用 `list_pattern_view_get_element` 的代码则必须放入 `unsafe` 块并显式承担该边界前提。无限序列协议（`ListPatternViewEndless`）没有长度上界，因而不设此长度前提。
2. **七个稳定标记 trait 统一为 `unsafe trait`**：通过 `unsafe impl` 声明某个类型为稳定视图时，实现者向编译器承诺：只要被观察对象的相关逻辑状态保持不变，重复调用视图观察方法总返回一致结果，且不产生任何可观察副作用。除显式 `unsafe impl` 外，必需方法纯度均经静态验证达到 `P3` 及以上时，同样有资格启用单次观察优化。
3. **`CompactViewCall` 懒缓存跨守卫边界**：单次观察缓存仅允许跨越**无守卫**或**已静态证明纯度至少达到 P3** 的守卫。一旦某个可能执行写操作的守卫求值失败，后续候选臂必须重新观察主语的长度与元素，或者由编译器将整段匹配保守退回按候选顺序求值。
4. **资源与错误契约**：列表视图方法与普通方法一样接受完整资源与内存检查——候选中的指针实参必须具备已知来源，被调方法的内存摘要不得写入调用者内存，也不得包含未经验证的清理路径；方法内部触发的规格拒绝绝不能被吞没伪装成“模式不匹配”。当候选匹配失败时，主语保持完整可用；成功或退出作用域后按正常规则清理。对一般不纯（impure）的 `ListPatternView` 实现，覆盖检查不假设跨候选观察幂等，始终保留每候选重新观察语义，并强制要求 `_` 兜底臂。

#### 默认尾部切片能力与标准库实现

完整 sysroot 在 `builtin.protocols.patterns` 中配套提供默认尾部切片接口与稳定性标记协议：

- **`assoc Rest` 与默认 `list_pattern_view_rest`**：`builtin.ListPatternView` 声明了带默认值的 `assoc Rest: Type = Self;` 以及默认发散实现的 `fn list_pattern_view_rest(*self, comptime start: usize) -> Rest`。仅需支持通配忽略尾部 `[a, b, ..._]` 的类型无需覆盖该方法；需要支持具名尾部绑定 `[a, b, ...rest]` 的类型通过覆盖 `list_pattern_view_rest` 返回尾部视图。
- **标准库内置实现**：`std.collections.Slice<T>`（同时经 `std.prelude` 导出）与 `std.collections.Vec<T, .A, .allocator>`（同时涵盖默认分配器与自定义分配器实例）在 `T :- Copy` 约束下实现 `ListPatternView`，将 `assoc Rest` 设为 `Slice<T>`，并在 `list_pattern_view_rest(*self, start)` 中返回从 `start` 起的不可变切片。
- **稳定标记实现**：`builtin.StableListPatternView`（`pub unsafe trait StableListPatternView :- ListPatternView {}`）声明该视图的长度观测、元素读取与尾部切片跨候选臂稳定且无副作用；`Slice<T>` 与 `Vec<T, .A, .allocator>` 默认实现此标记协议。
- **端到端验证示例**：使用默认 sysroot 协议的完整示例见 [sysroot-list-patterns.fl](../../../../../development/examples/sysroot-list-patterns.fl)，可通过 `python3 -B development/library_check.py --release --stage sysroot-patterns` 运行验证。该用例完整覆盖精确长度匹配、`..._` 前缀匹配、前项绑定用于后项守卫、空列表、失败候选重试，以及携带 `Drop` 的仿射主语只清理一次。需要明确的是，该协议不会自动授予主语或提取元素 `Copy` 能力，也不代表尚未实现的 `TuplePatternView`、映射或字符串模式协议已经处于同等可用状态。

#### 编译期列表模式：`meta.ComptimeListPatternView` 与 `Integer` 协议

编译期上下文中的列表模式使用独立的 `pure comptime trait` —— `meta.ComptimeListPatternView`（由 `meta.prelude` 默认导入）：

- **同名同关联类型、按阶段路由**：运行时 `builtin.ListPatternView` 与编译期 `meta.ComptimeListPatternView` 的方法名与关联类型名（`Element`）完全一致，阶段与结果域由所选 trait 身份决定，不再使用 `ElementComptime` 或 `_comptime` 后缀变体区分。
- **接收者与索引语义差异**：编译期方法的 `self` 严格遵循编译期值引用语义（不使用 `*self` 指针），索引参数是普通编译期值；运行时方法仍使用 `*self` 指针观察主语并显式接收 `comptime index`。在编译期函数中构造的 `quoted` 运行时代码（以及 `quoted pattern`）始终选用**运行时协议**，不会把将来在运行时执行的提取器错误变成编译期调用。

```flurry
struct PairView { value: bool }

comptime impl ComptimeListPatternView for PairView {
    assoc Element: Type = Integer;

    comptime fn list_pattern_view_get_len(self) -> usize { 2 }

    comptime fn list_pattern_view_get_element(self, index: usize) -> Integer {
        if self.value { 11 } else { 22 }
    }
}

comptime fn inspect(value: PairView) -> bool {
    value match {
        [11, 11] => true,
        _ => false,
    }
}
```

多阶段与 `meta.List<T>` 细则：

1. **双阶段独立实现**：同一个类型可以同时分别实现运行时与编译期两个协议，甚至在两阶段返回互不相同的 `Element` 类型；仅实现其中一方绝不自动授予另一阶段的列表匹配能力。显式绑定的编译期协议在模式实际使用前即完成方法签名校验；未单独绑定编译期协议的驱动仍兼容既有的单相或混合协议绑定。
2. **`meta.List<T>` 内置实现**：完整 sysroot 在 `meta` 包内为 `meta.List<T>` 实现了 `ComptimeListPatternView`，元素类型为 `T`，长度与索引通过 `meta.to_usize` / `meta.from_usize` 执行精确无截断转换（负数或超出目标 `usize` 范围一律失败，无目标宽度依据时不猜测 `usize` 布局）。该实现不会赋予 `meta.List<T>` 运行时内存表示，也不混淆 `Integer` 与 `usize` 两种类型。
3. **`Integer` 长度与索引的编译期协议**：编译期协议也支持直接使用任意精度 `Integer` 作为长度与索引类型（与 `meta.List.len` 及编译期列表索引域天然一致，编译器生成的长度与索引恒为非负）；运行时协议仍强制要求无符号机器大小类型。如下所示，提取结果可以是 `Type` 并直接参与后续类型级计算：

```flurry
trait ComptimeListView {
    assoc Element: Type;
    comptime fn list_pattern_view_get_len(self) -> Integer;
    comptime fn list_pattern_view_get_element(self, comptime index: Integer) -> Element;
}

impl ComptimeListView for meta.List<T> where T {
    assoc Element: Type = T;
    comptime fn list_pattern_view_get_len(self) -> Integer { self.len() }
    comptime fn list_pattern_view_get_element(self, comptime index: Integer) -> T {
        self[index]
    }
}

comptime fn First(types: meta.List<Type>) -> Type {
    types match {
        [first, ..._] => first,
        _ => bool,
    }
}
```

   上例中 `meta.List<T>` 的用户实现资格来自已绑定的内置 `List` 契约，编译器不展开其函数体，也不使其他返回 `List` 的不透明工厂函数自动获得该资格。编译期列表观察采用不可变快照语义，不向运行时授予 `Copy`；嵌套列表（如 `meta.List<meta.List<Type>>`）逐层递归调用同一协议，每一层均遵循“先验长度、再取元素”的顺序。
4. **单协议两方法同阶段约束**：同一个协议中的 `list_pattern_view_get_len` 与 `list_pattern_view_get_element` 必须属于同一个执行阶段；若需要单个绑定同时服务编译期与运行时两个阶段，则通过双相协议策略（`^attrs.comptime_phase` / `comptime impl`）分别兑现。

##### 三类列表模式协议签名与阶段能力对照表

| 协议形态 | 默认声明身份 | 长度与索引类型 | 接收者与索引签名 | 适用阶段与特殊约束 |
|----------|--------------|----------------|------------------|--------------------|
| 运行时标准协议 | `builtin.ListPatternView` | `usize`（自定义替代协议可用其他受支持无符号整数） | `*self`；`get_element` 为 `unsafe fn(*self, comptime index: usize)` | 运行时 `match` 及 `quoted pattern`；调用者须保证 `index < len` |
| 编译期标准协议 | `meta.ComptimeListPatternView` | `usize`（`meta.List<T>` 经 `meta.to_usize`/`from_usize` 精确无截断转换） | 值引用 `self`；`index: usize` 普通值参数 | 编译期求值；不要求 runtime `Copy`/`Clone` |
| 编译期 `Integer` 协议 | 显式绑定替代协议（如 `ComptimeListView`） | 任意精度 `Integer`（编译器生成非负长度与索引） | 值引用 `self`；`comptime index: Integer` | 编译期类型/元数据列表匹配；支持提取 `Type` 参与后续类型计算 |

```flurry
-- 跨阶段独立实现示意：同一容器类型可在运行时与编译期各自实现对应协议，甚至返回不同 Element 类型
struct DualSeq {
    tag: bool,
}

impl ListPatternView for DualSeq {
    assoc Element: Type = u8;
    fn list_pattern_view_get_len(*self) -> usize { 1usize }
    unsafe fn list_pattern_view_get_element(*self, comptime index: usize) -> u8 {
        if self.tag.* { 1u8 } else { 0u8 }
    }
}

comptime impl ComptimeListPatternView for DualSeq {
    assoc Element: Type = Type;
    comptime fn list_pattern_view_get_len(self) -> usize { 1usize }
    comptime fn list_pattern_view_get_element(self, index: usize) -> Type {
        if self.tag { u32 } else { bool }
    }
}
```

需要注意：仅实现 `ListPatternView` 不会自动授予编译期匹配资格，反之仅实现 `ComptimeListPatternView` 也不会自动授予运行时匹配资格；且在 `comptime fn` 中构造的 `quoted pattern` 面向未来的运行时主语，因此仍然绑定运行时 `ListPatternView`。

##### 编译期（`U₁`）与运行时（`U₀`）模式匹配行为对比速查

| 对比维度 | 编译期上下文（`comptime fn` / `const`） | 运行时上下文（普通 `fn` 及 `quoted pattern`） |
|----------|----------------------------------------|-----------------------------------------------|
| 列表视图协议 | `meta.ComptimeListPatternView`（或显式绑定的 `Integer` 协议） | `builtin.ListPatternView`（默认长度/索引为 `usize`） |
| 视图方法接收者与索引 | 值引用 `self`；索引为普通编译期值 | 只读指针 `*self`；`get_element` 为 `unsafe fn(*self, comptime index: usize)` |
| 元素复制要求 | 不可变快照语义，**不要求** runtime `Copy` / `Clone` | 提取元素与嵌套聚合须具备递归 `Copy` 依据 |
| 浮点值域 | 精确 comptime `Float`（无 `NaN`，精确端点） | IEEE 754 `f32` / `f64`（含 `NaN` 类别与 `+0.0 == -0.0`） |
| 嵌套绑定作用域 | 元组/枚举/列表字段从前向后建立，绝不回退错用外层同名绑定 | 同样按候选局部作用域从前向后建立，失败不泄露至下一臂 |
| `Type` 提取与元编程 | 可直接从 `meta.List<Type>` 提取 `Type` 并返回或参与类型构造 | 不适用（`Type` 仅存在于 `U₁`） |

```flurry
-- 嵌套编译期列表模式：逐层递归调用 ComptimeListPatternView，先验长度再取元素
comptime fn first_nested_type(matrix: meta.List<meta.List<Type>>) -> Type {
    matrix match {
        [[head, ..._], ..._] => head,
        _ => void,
    }
}

-- 编译期精确 Float 匹配：无 NaN 缺口，两支直接穷尽
comptime fn sign_bucket(x: Float) -> i32 {
    x match {
        ..0.0 => -1,
        0.0 => 0,
        0.0.. => 1,
    }
}
```

> 注：上面 `sign_bucket` 中，由于 `0.0` 在第三臂 `0.0..` 之前已被第二臂精确拦截，且精确 comptime `Float` 不含 `NaN`，三臂共同严格覆盖整个实数轴；若将参数类型改为运行时 `f64`，则因 `NaN` 未被覆盖而必须补充 `NaN` 守卫分支或 `_` 兜底臂。

#### 候选观察隔离、泛型实例化、聚合元素与尾部 `...rest`

1. **候选局部主体观察名隔离**：列表模式在内部建立的主体观察名仅对当前候选匹配过程可见，不属于成功分支导出的用户变量。因此 `or` 模式可独立尝试每个列表分支，仅在成功时统一导出用户绑定；同一规则通用于嵌套元组、`as whole` 以及 `inline` / `quote` 展开。内部主体观察地址严禁经由提取绑定逃逸，候选失败时绝不提前清理原主语。
2. **泛型协议约束与关联元素传递**：泛型函数可直接通过 `T :- ListView`（或 `builtin.ListPatternView`）约束推导元素类型并将提取结果返回给调用方；不同具体实现的 `Element` 各自独立单态实例化：

```flurry
fn first_of_pair(value: T, fallback: T.as(ListView).Element)
    -> T.as(ListView).Element
where T :- ListView
{
    value match {
        [first, _] => first,
        _ => fallback,
    }
}
```

   上例的运行时匹配仍要求关联元素类型具备相应的 `Copy` 依据。
3. **`pure` 函数中的隐式视图调用检查**：`pure` 修饰符绝不会跳过列表模式内部隐式插入的长度与元素提取调用。纯度分析严格检查每个隐式调用的行为，且仅在内部候选作用域内安装观察绑定。当前可接纳已具备独立 P4 依据的提取器；仅凭只读指针访问本身尚不足以构成 P4，跨函数传播私有目标来源亦保持保守限制。

```flurry
-- 在 pure fn（要求 P4/P5 纯度）中使用列表模式时，编译器同样检查隐式插入的
-- list_pattern_view_get_len 与 list_pattern_view_get_element 调用：
-- • 若提取器具备独立 P4 依据，则 pure fn 通过检查；
-- • 若提取器仅依赖 *self 只读指针访问（P3）而未满足 P4 契约，则 pure fn 静态拒绝，
--   避免借模式语法隐式绕过纯度边界。
```

##### 嵌套聚合与变体在 `ListPatternView` 中的校验边界对照

| `Element` 关联类型形态 | 模式写法示例 | 校验规则与当前支持边界 |
|------------------------|--------------|------------------------|
| 标量类型（`bool`、`u8`、`i32` 等） | `[a, b, ..._]` | 直接满足 `Copy`，支持前后项守卫引用与 `or` 重试 |
| 标量元组（`Tuple<bool, bool>`） | `[(a, b), (c, d)]` | 须显式具备 `Tuple` 的 `Copy` 依据；仅元素为标量不自动授予 `Copy` |
| 标量字段用户 `struct` / `enum` | `[{ value: x }, .ok(y)]` | 递归核验全部字段及所有枚举变体的 `Copy` 依据，禁止复制 `Drop` 责任 |
| 混合嵌套（`Tuple<Item, bool>`） | `[({ value: first }, flag)]` | 同时核验外层 `Tuple` 与内层 `Item`；直接使用 `Tuple` 布局视图，不展开 normal-form 头 |
| 含指针字段的结构体 | `[{ ptr: p }]` | 当前不在本提取路径支持范围内，`Copy` 声明不能绕过指针来源与失败路径检查 |
| 编译期 `Type`（`meta.List<Type>`） | `[first, ..._]` | 使用编译期值引用 `self` 与不可变快照，不要求 runtime `Copy` / `Clone` |
4. **聚合元素与递归 `Copy` 校验**：
   - **元组元素**：提取结果可以是 `Tuple<bool, bool>` 等聚合类型，匹配侧直接嵌套写作 `[(a, b), (c, d)]`（协议的 `Element` 类型与模式解构视图保持正交）。具备 `Copy` 依据的标量元组可正常提取并在后项守卫中引用前项绑定；**注意：元组元素全为标量并不自动授予整个 `Tuple` 的 `Copy` 证明**，必须具备明确的 `Copy` 依据。
   - **用户结构体与枚举元素**：仅含标量字段的用户 `struct` 与 `enum` 同样可作为列表提取结果，支持任意层嵌套模式以及守卫失败后的候选重试。其 `Copy` 核验递归覆盖所有内层聚合字段及 `enum` 的全部变体：外层标注 `Copy` 不能替代内层字段缺失的依据，也绝不能复制携带 `Drop` 析构责任的值。含指针字段的结构体目前不在该路径支持范围内，`Copy` 声明不能绕过指针来源与候选失败路径资源传递检查。
   - **混合组合**：例如提取结果为 `Tuple<Item, bool>` 时，可直接写 `[({ value: first }, flag)]`；检查器同时要求外层 `Tuple` 与内层 `Item` 的 `Copy` 依据并递归核验 `Item` 字段，同时直接使用 `Tuple` 的结构布局视图而**不展开其 normal-form 头**。
5. **尾部忽略 `..._` 与具名切片 `...rest` 规则**：
   - 运行时与编译期均已接通 `[first, second, ..._]` 与 `[first, second, ...rest]`；
   - 执行时先校验总长度 `>= 最小前缀长度`，再按序提取前缀元素；**仅当**存在具名 `...rest` 且实现已覆盖 `list_pattern_view_rest` 时，才执行尾部切片提取；
   - 未覆盖默认切片方法的实现使用 `..._` 仍完全合法；若对其使用具名 `...rest`，编译器明确报错 `"list rest patterns require a slicing protocol"`；
   - 语法与结构不变式：`...rest` 或 `..._` 必须位于列表模式最末尾，且同一列表层中最多出现一次。

```flurry
-- 合法：位于末尾且最多出现一次
-- [head, ...tail]
-- [first, second, ..._]

-- 静态错误：rest 必须位于列表末尾，不可出现在中间或重复出现
-- [...prefix, last]
-- [a, ...r1, ...r2]
```

##### 聚合元素提取、递归 `Copy` 校验与尾部切片正反例

```flurry
struct Item {
    value: bool,
}
impl Copy for Item {}

-- 合法：提取结果为 Tuple<Item, bool>，同时具备外层 Tuple 与内层 Item 的 Copy 依据；
-- 结构检查直接使用 Tuple 的布局视图，不展开其 normal-form 头
fn first_item_flag(xs: Slice<Tuple<Item, bool>>) -> bool {
    xs match {
        [({ value: first }, flag), ..._] => first and flag,
        _ => false,
    }
}

-- 合法：Slice<i32> 与 Vec<i32, .A, .allocator> 均已覆盖 list_pattern_view_rest，
-- 支持具名 ...rest 返回 Slice<i32> 尾部视图
fn head_and_tail_len(xs: Slice<i32>) -> usize {
    xs match {
        [] => 0usize,
        [_head, ...rest] => rest.len(),
    }
}

-- 静态错误 1：未覆盖 list_pattern_view_rest 的类型使用具名 ...rest
-- 触发诊断："list rest patterns require a slicing protocol"
-- （若仅使用通配忽略尾部 [..._]，则无需覆盖 list_pattern_view_rest）

-- 静态错误 2：仅凭元素都是标量不会自动授予 Tuple 的 Copy 依据；
-- 含指针字段的结构体或携带 Drop 析构责任的类型也不能经由当前列表提取路径隐式复制
```

---

#### 自定义视图纯度/稳定性分级与 `pattern_automata` 的单次观察决策 DAG 降码

`fcu_elab` 已将 Flurry 全部六类自定义模式视图——`ListPatternView` / `ListPatternViewEndless`、`case` 自定义视图、`RangePatternView`、`ConcatPatternView`、`StructPatternView` 与 `MapPatternView`——统一接入纯度/稳定性分级分析与 `pattern_automata` 决策 DAG 编译管线，同时维持严格、无损的不纯回退边界。

##### 一、三类可启用单次观察、懒缓存去重与决策 DAG 编译的自定义视图

| 分级类别 | 判定条件 | 适用对象与验证契约 |
|----------|----------|--------------------|
| `Comptime` | 实现编译期视图协议的编译期匹配 | 如 `meta.ComptimeListPatternView`（含 `meta.List<T>` 等所有编译期集合视图） |
| `PureMethods` | 实际参与当次匹配的视图方法均满足静态可验证纯度等级 **`PurityTier >= P3`** | 由 `fcu_verify` 强制核验，伪造纯度标注触发错误 **`E7501`**：<br>• 接收 `*self` 只读观察的方法可标注 `^attrs.purity.p3`（仅限只读参数内存 `ArgMemRead`，无写副作用、无全局状态修改、无 I/O 或代数效应）；<br>• 按值接收 `self` 且无指针解引用的方法可声明为 `pure fn` / `pure case`（达到 P4 / P5）。 |
| `StableProtocol` | 运行时类型显式实现对应的 `Stable*PatternView` 标记 trait | 涵盖全部六类标记接口：`StableListPatternView`、`StableListPatternViewEndless`、`StableRangePatternView`、`StableConcatPatternView`、`StableMapPatternView`、`StableStructPatternView`（包括 `Slice<T>`、`Array<T, N>`、`Vec<T>`、`HashMap`、`str` 以及用户通过 `unsafe impl` 声明的稳定视图），用于为底层含 `unsafe` 指针操作但对外只读观察稳定的容器提供稳定契约。 |

##### 二、不纯（Tainted）自定义视图的严格保守隔离

若某个自定义视图既未实现对应的 `Stable*PatternView` 标记协议，其必需方法中又存在纯度低于 `P3` 的成员，则该观察位置会被标记为**不纯（tainted）**：

- **禁止缓存与去重**：绝不纳入单次观察缓存表；
- **强制要求 `_` 兜底臂**：在 `pattern_automata` 中建模为唯一的不可穷尽分支，缺失 `_` 后备臂时直接触发诊断 **`E2301`**；
- **保留按臂顺序重观察**：运行时严格按臂顺序重新求值视图方法；
- **混合路径保守拒绝**：在同一条匹配路径上若同时混用了稳定视图与不纯视图，编译器保守拒绝该位置的单次观察特化，确保副作用顺序不被打乱。

##### 三、跨元素穷尽性证明、反例见证与 `CompactMatchPlan` 交付

对满足稳定/纯度条件的列表视图，编译器无需 `_` 即可基于长度区间 `LenInterval` 与内层构造函数（`Tuple`、`Optional`、`ErrorRow`、`Enum`、`Bool`）完成联合穷尽性证明：

- 例如同时列出 `[]`、`[x]`、`[x, y, ...rest]` 即可证明覆盖全部长度；
- 联合复合主语如 `(bool, meta.List<bool>)` 或 `?meta.List<T>` 同样可跨维度精确证明穷尽。
- **Flurry 语法反例见证**：当模式转换精确但存在遗漏分支时，诊断消息直接合成符合 Flurry 表面语法的最小反例见证（例如 `missing pattern(s): [0]`、`missing pattern(s): [false]`、`missing pattern(s): (false, [])`）；
- **冗余死分支追踪**：已被前序分支完全遮蔽的冗余臂以元数据形式记录在 `unreachable_arms` 中；
- **跨阶段产物交付**：编译生成的 `CompactMatchPlan`（内含预求值视图调用表 `CompactViewCall` 以及便于调试检验的 Lisp S-expression `Display` 文本表示）随函数级 `BodyIr` 与增量二进制镜像 `.flimg` 缓存一致交付至下游 `fcu_iir`（`IirUnit`）。

##### 六类自定义模式视图与 `Stable*PatternView` 完整映射表

| 自定义视图类别 | 基础视图协议 / 声明 | 对应稳定标记（`unsafe trait`） | 典型内置 / 标准库实现 | 不纯回退行为 |
|----------------|---------------------|--------------------------------|-----------------------|--------------|
| 有限列表 | `ListPatternView`（编译期 `ComptimeListPatternView`） | `StableListPatternView` | `Slice<T>`、`Array<T, N>`、`Vec<T>`、`meta.List<T>` | 标记 tainted，禁缓存，缺 `_` 报 `E2301` |
| 无限序列 | `ListPatternViewEndless` | `StableListPatternViewEndless` | 无限只读序列视图 | 无长度检查前提；不纯时禁缓存并要求 `_` |
| 自定义 `case` | 类型/impl 内 `case name(...)` | 依赖 `^attrs.purity.p3` 或 `pure case`（P4/P5） | 用户领域视图 | 低于 P3 时禁缓存并按臂重算 |
| 范围视图 | `RangePatternView` | `StableRangePatternView` | 有序标量与自定义区间类型 | 低于 P3 且未标稳定时按臂重算 |
| 拼接视图 | `ConcatPatternView` | `StableConcatPatternView` | `str`、序列前缀/后缀拆解 | 低于 P3 且未标稳定时按臂重算 |
| 虚拟结构体视图 | `StructPatternView` | `StableStructPatternView` | 虚拟字段投影类型 | 低于 P3 且未标稳定时按臂重算 |
| 映射视图 | `MapPatternView` | `StableMapPatternView` | `HashMap` 等键值映射容器 | 低于 P3 且未标稳定时按臂重算 |

##### 稳定列表跨元素穷尽性、反例见证与纯度诊断示例

```flurry
-- 1. 稳定列表无需 '_' 即可基于 LenInterval 证明穷尽（覆盖 len=0、len=1 与 len>=2）
fn classify_slice(xs: Slice<i32>) -> str {
    xs match {
        [] => "empty",
        [_] => "singleton",
        [_, _, ..._] => "many",
    }
}

-- 2. 跨维度联合穷尽：Tuple 与编译期列表组合
comptime fn has_truthy_pair(pair: Tuple<bool, meta.List<bool>>) -> bool {
    pair match {
        (true, _) => true,
        (false, [true, ..._]) => true,
        (false, [false, ..._]) => false,
        (false, []) => false, -- 若省略此臂，诊断精准给出反例：missing pattern(s): (false, [])
    }
}

-- 3. 纯度伪造诊断（E7501）：
-- 若为实际写入全局状态或调用不纯操作的方法伪造 ^attrs.purity.p3 标注，
-- fcu_verify 将在编译期触发 E7501 拒绝该声明。

-- 4. 不纯自定义视图缺失 '_' 诊断（E2301）：
-- 若自定义 ListPatternView 未实现 StableListPatternView 且方法纯度低于 P3，
-- 即使写齐 []、[x]、[x, y, ..._]，编译器仍因可能存在副作用变化而报 E2301，要求显式 '_' 分支。
```

##### 四、`fcu_iir`（LLVM 后端）决策 DAG 直接降码契约

当 `CompactMatchPlan` 带有 `MatchPlanFlags::STRUCTURAL_EXACT` 标记，并通过后端的结构完整性、类型一致性、`Drop` 安全性与绑定路径全覆盖校验后，`fcu_iir` 直接消费 `pattern_automata` 决策 DAG 生成紧凑原生 LLVM IR：

1. **全形态 `Switch` 降码**：
   - `Bool` 布尔分支；
   - `Optional` 可选值分支（同时覆盖 `OptionCase` niche 零开销表示与显式 tagged 表示）；
   - `Error` 错误行分支（覆盖紧凑 tag 的 `switch` 与开放式 128-bit `type_id` 分派）；
   - `Enum` 枚举分支（覆盖 `ZeroSized`、`SingleVariantPayload`、`UnitTag`、`TaggedUnion`，以及定宽离散 `pattern_enums` 的点值 `switch`、相邻区间合并比较与同掩码分组 `switch`，含 `PatternEnum.try_from` 受检构造）；
   - `Int` 整数点值 `switch` 与区间比较、`Char` 字符点值 `switch` 与区间比较；
   - `BitSlice` 位段提取与合并后的点值 `switch` / 区间比较；
   - `ListLen` 列表长度点值 `switch` 与区间比较；
   - `Case` 自定义视图的谓词 `bool` 判别与 `?T` 载荷存在性判断。
2. **全形态 `Bind` 与控制节点降码**：
   - `Bind` 覆盖定宽 `pattern_enums` 位段字段提取、`BitVec` 类型化位段绑定、列表元素与尾部切片、`case` 载荷解包以及虚拟结构体/映射字段提取；
   - `GuardCheck` 守卫条件检验、`Leaf`（共享单份臂体基本块 `dag_arm`，避免代码膨胀）与 `Fail` 失败转移直接降码为原生控制流。
3. **每 `match` 作用域的懒缓存槽隔离**：
   - 为所有通过纯度/稳定性校验的 `CompactViewCall` 在栈上分配每 `match` 作用域的懒缓存槽；
   - **每次进入 `match` 时必须将缓存有效标志清零**，确保循环迭代之间绝不会错误复用上一轮遗留的陈旧观察结果；
   - 同一观察位置上的同一种视图观察在单次 `match` 执行期间最多触发一次实际调用。
4. **资源与 OSDC 存活守恒**：在胜出臂体入口（即全部模式匹配及外层守卫均已通过之后）精确维护 OSDC 局部存活标记与 `Drop` 资源清理契约。

##### 五、无损回退至顺序事务性 `emit_pattern_match` 的边界清单

凡尚未纳入当前 `pattern_automata` DAG 直接降码路径的以下形态，均会自动无损回退至顺序事务性 `emit_pattern_match` 降码路径，保持完整语言语义不变：

- 不纯自定义视图（自动回退且严禁缓存）；
- 返回值携带 `Drop` 析构类型的缓存自定义视图；
- 带 `^attrs.layout.dst` 属性的跨元素变宽 `pattern_enums`；
- 总位宽超过 128 位，或包含编译期计算段 `<expr>` 的 `BitVec` 位向量模式；
- 使用 `^attrs.packed.bit` 位压缩布局的结构体；
- 指针自动解引用匹配，以及 `by_ref` / `ref` 借用绑定；
- 部分移出后针对残余字段的通配 `_` 清理（`wild_drop`）；
- 多错误行通配错误子联合体协变绑定；
- `not` 取反模式、`and ... is`（`Then`）顺序计算模式、内层 `Guard` 以及 `Remap` 绑定重映射；
- 浮点、字符串以及编译期 `Type` 常量模式。

**最终不变式**：无论走决策 DAG 快路还是顺序事务回退路径，未经资源检查验证通过的执行结果绝不能被视作可执行的语义承诺。

##### 六、`fcu_iir` 决策 DAG 直降与顺序事务回退路由矩阵

下表将 `fcu_iir` 在消费 `CompactMatchPlan` 时的全部直降节点类别与无损回退条件整理为对照矩阵，便于后端开发者与性能分析人员准确预期代码生成形态：

| 类别 | 决策 DAG 直降（`MatchPlanFlags::STRUCTURAL_EXACT`） | 顺序事务回退（`emit_pattern_match`） |
|------|--------------------------------------------------------|--------------------------------------|
| 布尔与标量整数 / 字符 | `Switch(Bool)`、`Switch(Int)`（点值 `switch` + 区间比较）、`Switch(Char)`（点值 `switch` + 区间比较） | 浮点（`f32` / `f64` / comptime `Float`）、字符串 `str`、编译期 `Type` 常量模式 |
| 可选类型 `?T` | `Switch(Optional)`：同时覆盖 `OptionCase` niche 零开销标签与显式 tagged 表示 | 含 `not`、内层 `Guard`、指针自动解引用等复杂形态时回退 |
| 错误限定类型 `!E T` | `Switch(Error)`：紧凑 tag `switch` 与开放式 128-bit `type_id` 分派 | 多错误行通配错误子联合体协变绑定 |
| 枚举 `enum` | `Switch(Enum)`：`ZeroSized`、`SingleVariantPayload`、`UnitTag`、`TaggedUnion`；定宽离散 `pattern_enums` 点值 `switch`、相邻区间合并比较、同掩码分组 `switch` 及 `PatternEnum.try_from` | 带 `^attrs.layout.dst` 的跨元素变宽 `pattern_enums` |
| 位向量 `BitVec<W>` | `Switch(BitSlice)` + `Bind` 类型化位段绑定（位宽 `<= 128` 且无 `<expr>` 计算段） | 位宽超过 128 位，或包含编译期计算段 `<expr>` 的 `BitVec` 模式 |
| 结构体与布局 | 普通对齐结构体字段提取与 `Bind` | 使用 `^attrs.packed.bit` 位压缩布局的结构体；部分移出后的通配 `_` 清理（`wild_drop`） |
| 列表与自定义视图 | `Switch(ListLen)`、`Switch(Case)`（`bool` / `?T`）、`Bind`（列表元素/切片、`case` 载荷、虚拟结构体/映射字段）；带 `CompactViewCall` 懒缓存 | 不纯自定义视图（自动回退且禁缓存）；返回值携带 `Drop` 类型的缓存自定义视图 |
| 指针与借用绑定 | 已校验的直接载荷观察 | 指针自动解引用匹配、`by_ref` / `ref` 借用绑定 |
| 组合控制与守卫 | 外层 `GuardCheck`、共享单份臂体基本块 `Leaf(dag_arm)`、`Fail` | `not` 取反模式、`and ... is`（`Then`）顺序计算模式、内层 `Guard` 与 `Remap` 重映射 |

##### 七、每 `match` 作用域懒缓存槽的生命周期步骤

当 `CompactMatchPlan` 在循环体内部反复执行时，懒缓存槽必须严格隔离各轮迭代，避免陈旧视图结果泄漏：

```flurry
fn scan_all(buffers: Slice<Slice<u8>>) -> usize {
    var total: usize = 0usize;
    for buf in buffers {
        -- 每次进入 match 时，先将本 match 作用域内全部 CompactViewCall 缓存标志清零
        let weight = buf match {
            [] => 0usize,
            [0u8, ..._] => 1usize,        -- 首次调用 list_pattern_view_get_len 与 get_element(0) 并缓存
            [1u8, 2u8, ..._] => 2usize,   -- 复用已缓存的长度与索引 0 结果，仅新增读取索引 1
            [_, ...rest] => rest.len(),   -- 复用已缓存长度，按需提取尾部切片
        }
        total += weight;
    }
    total
}
```

每轮 `match` 执行严格遵循以下五步：

1. **入口清零（Reset on Entry）**：进入 `match` 基本块时将所有 `CompactViewCall` 对应的“已求值”标志位清零，绝不沿用上一轮循环迭代留下的缓存槽值；
2. **按需首次求值（Lazy Populate）**：决策 DAG 首次到达某个视图观察节点时调用对应方法，将结果写入栈槽并置位有效标志；
3. **同次复用（Intra-Match Reuse）**：同一次 `match` 的后续决策路径再次需要同一观察位置与同一视图操作时，直接读取已缓存槽位，确保最多调用一次；
4. **守卫与不纯边界校验（Guard Barrier）**：缓存仅跨越无守卫或静态验证 `PurityTier >= P3` 的守卫；遇到可能产生写副作用的守卫时放弃跨守卫缓存并按序重观察；
5. **胜出臂提交与 OSDC 存活维护（Winning Arm Commit）**：通过全部检验与守卫进入共享 `dag_arm` 基本块后，正式安装导出绑定的 OSDC 存活标记并在离开作用域时履行 `Drop` 析构契约。

---

## 附录：模式匹配核心诊断、不变式与跨章节速查

本附录汇总模式匹配全流程中最常遇到的静态诊断、语义边界与跨子系统契约，便于编写健壮的 Flurry 代码或在编译器实现中核对不变式。

### 一、高频诊断与修复指南

| 诊断类别 / 错误码 | 触发条件 | 典型误写 | 规范修正方式 |
|-------------------|----------|----------|--------------|
| 非穷尽匹配（`E2301`） | 多臂 `match` / `if ... is do` 遗漏可达输入，或包含不纯自定义视图却缺少 `_` | `x match { ..0.0 => false, 0.0.. => true }`（`f64` 缺 `NaN`）；不纯 `ListPatternView` 无 `_` | 补充覆盖剩余域（如 `NaN`、`_`），或为自定义视图验证 `>= P3` 纯度 / 实现 `Stable*PatternView` |
| 伪造纯度标注（`E7501`） | 标注了 `^attrs.purity.p3` 或 `pure` 的视图方法实际执行了写操作、全局状态修改或效应调用 | 在标注 `^attrs.purity.p3` 的 `case` 中写入全局计数器或外部 `*var` | 移除非法写入保持真只读，或移除纯度标注以退回按臂顺序观察 |
| 缺少尾部切片协议 | 对未覆盖 `list_pattern_view_rest` 的 `ListPatternView` 实现使用具名 `...rest` | `[head, ...rest]` 报错 `"list rest patterns require a slicing protocol"` | 若不需要尾部值改用通配 `[head, ..._]`；需要尾部值则覆盖 `list_pattern_view_rest` |
| `let ... else` 非发散 | 可反驳 `let` / `var` 的 `else` 块存在正常完成路径 | `let v? = opt else { println("none"); }` | 在 `else` 块末尾执行 `return`、`break`、`continue` 或发散中止 |
| `or` 绑定不兼容 | `or` 两侧导出的用户绑定名称集合或类型不一致 | `(0, x) or (y, 0)` | 统一两侧导出绑定名与类型，如 `(0, x) or (x, 0)` |
| 结构体私有字段 / `Linear` 省略（DR-0020） | 按值解构（无 `as whole`）省略不可见私有字段，或对 `Linear` 结构体使用 `...` / 省略字段 | `let { pub_a } = owned_linear;` | 纯观察改用 `{ pub_a } as whole` 或 `*S` 借用；按值拆解 `Linear` 须完整显式列举全部字段 |
| 字段守卫逆序引用 | 结构体字段守卫引用了类型定义中排在后面的字段绑定 | `{ second: b, first: (a if b) }`（`first` 声明在 `second` 前） | 将联合条件放在声明靠后的字段守卫上，或提升到整个结构体模式的外层守卫 |
| 重叠仿射交付 | `as whole` 同时提取了非 `Copy` 内部字段 | `let { payload: item } as whole = packet;` | 仅提取 `Copy` 标量字段，或改为拆解字段不再整体移动 `whole` |
| 观察阶段非法副作用 | 守卫或观察 `do` 块写入外部变量、移动外部仿射所有者、调用未知回调或向外层 `return` | `item if consume(item)`、`x if do { ext = 1; true }` | 观察阶段仅做只读标量/受检只读指针/私有无指针临时计算；状态变更移至胜出臂体 |
| 原位借用指针越界 | 经由 `*!E T` 借用指针移出非 `Copy` 载荷，或在替换整个错误结果后继续使用内部载荷指针 | `slot match { v! => v.*, ... }`（`T` 非 `Copy`） | 通过 `*T` 原位读写或显式 `.clone()`；避免在替换 `slot.*` 后继续持有 `v` |
| 列表 `...rest` 位置非法 | `...rest` 或 `..._` 不在列表最末尾，或同一层出现多次 | `[...init, last]`、`[a, ...r1, ...r2]` | 将 `...rest` / `..._` 置于末尾且最多出现一次 |

### 二、关键语义不变式检查清单

在审核新特性、优化 pass 或标准库容器的模式视图实现时，必须逐条守住以下不变式：

1. **阶段一致性**：编译期 `comptime` 匹配使用值引用 `self` 与 `Comptime*` 协议；在 `comptime` 函数内生成的 `quoted pattern` 面向未来运行时求值，必须继续绑定运行时协议。
2. **单次求值与不重放**：计算型范围端点、守卫调用、工厂临时聚合以及顺序计算表达式 `and expr is pat` 均严格按源码从左到右求值一次；编译器绝不为了构造残余清理计划或验证契约而重放任何观察表达式。
3. **外层守卫不回退 `or` 内部**：`(p1 or p2) if g` 中一旦 `p1` 匹配成功即锁定其导出绑定，若 `g` 求值为 `false`，整条臂失败并直接尝试下一臂，绝不回头尝试 `p2`。
4. **覆盖证明保守性**：任何未知函数调用、超预算位/浮点关系、外层变量写入或未证明稳定性的视图都必须保守回退至 `Unknown`；绝不能因为结果被丢弃（如 `let _ = false or decide(x)`）或因为常量掩码（如 `BitVec` 无短路 `(unknown(x) and 0b0000) == 0b0000`）而伪造精确覆盖证明。
5. **资源与析构全路径守恒**：
   - 候选失败时原主语保持完整可用，已建立的候选局部绑定与重命名原子撤销；
   - 候选成功时按胜出候选的实际绑定次序逆序析构，且所有可能胜出的析构次序都必须独立满足内存可达性依赖；
   - 聚合 `Copy` 校验必须递归穿透所有嵌套字段与枚举全部变体，且绝不复制携带 `Drop` 析构责任的值；
   - 任何未经资源检查验证通过的模式执行或 DAG 降码结果均不构成有效语义承诺。
6. **不展开 Normal-Form 头**：在泛型字段查询、`Tuple` 布局观察以及 `meta.List<T>` 协议匹配中，编译器直接通过既定结构视图与已证明的类型等式工作，绝不为了探测内部字段而擅自展开 normal-form 函数头。

### 三、端到端综合实践：多维度模式组合示例

以下综合示例将可选解包、多错误行、原位借用、结构体观察与稳定列表切片组合在同一模块中，展示 Flurry 模式匹配在系统工程中的惯用写法：

```flurry
enum DecodeErr {
    EmptyInput,
    InvalidMagic,
    BadChecksum,
}

struct PacketMeta {
    magic: u8,
    version: u8,
}

-- 结合稳定列表切片（LenInterval 穷尽）、守卫与原生错误行完成协议帧头解析
fn parse_packet_meta(bytes: Slice<u8>) -> !DecodeErr Tuple<PacketMeta, Slice<u8>> {
    bytes match {
        [] => error DecodeErr.EmptyInput,
        [magic] => error DecodeErr.InvalidMagic,
        [0x7Fu8, version, ...payload] if version >= 1u8 and version <= 3u8 => (
            PacketMeta { magic: 0x7Fu8, version: version },
            payload,
        ),
        [0x7Fu8, _, ..._] => error DecodeErr.BadChecksum,
        [_, _, ..._] => error DecodeErr.InvalidMagic,
    }
}

-- 结合 let ... else 发散解构与后缀 match 消费解析结果
fn handle_frame(bytes: Slice<u8>) -> ?u8 {
    let (meta, payload)! = parse_packet_meta(bytes) else {
        return null;
    }
    -- 仅在载荷非空时返回版本号，否则返回 null
    payload match {
        [] => null,
        [_, ..._] => meta.version,
    }
}
```

在这个示例中：

- `parse_packet_meta` 利用 `Slice<u8>` 实现的 `StableListPatternView`，借助长度区间与字节常量判断即可在不写冗余逻辑的情况下清晰覆盖全部输入长度；
- `handle_frame` 通过 `let (meta, payload)! = ... else { return null; }` 一步完成错误结果成功值解包与元组解构，将失败路径平铺提前返回，避免深层嵌套。

### 四、延伸阅读与关联规范

- **控制流外壳与循环**：[基本控制流](../basic.md)（`if` / `when`、`for` / `while`、`while ... is ... do`、`never` 出口分析）
- **位级与跨元素模式**：[位向量模式](bitvec.md)（`0b` / `0o` / `0x` 分段匹配、`^attrs.layout.dst`、守卫位区分析）
- **资源、复制与析构契约**：[Once / Clone / Copy](../../resource-management/once-clone-copy.md)、[移动与初始化](../../resource-management/moves-and-initialization.md)、[自动清理](../../resource-management/drop-elaboration.md)、[临时值与丢弃](../../resource-management/temporaries.md)
- **纯度分级与可达性**：[运行时纯度](../../resource-management/runtime-purity.md)、[可达依赖](../../resource-management/reachability.md)、[内存效果](../../resource-management/memory-effects.md)
- **限定类型与自定义数据结构**：[可选类型](../../type/qualified-types/optional-type.md)、[错误类型](../../type/qualified-types/error-type.md)、[struct](../../type/user-defined-types/structs.md)、[enum](../../type/user-defined-types/enums.md)
- **模式自动机与代码合成**：[匹配自动机与位向量合成](../../program-synthesis/matching-automata.md)、[模式与 quoted arm（CMTT）](../../cmtt/patterns-and-arms.md)
