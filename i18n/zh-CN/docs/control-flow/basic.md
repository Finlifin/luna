# 基本控制流

**语言：** [English](../../../../docs/control-flow/basic.md) · 简体中文

## Intro

控制流决定了 Flurry 程序中分支选择、循环迭代以及提前退出的执行顺序与类型结果。Flurry 在基本控制流上确立了清晰的表达式/语句分工：

- **`if` 与 `when` 是表达式**：其求值结果可以直接参与变量绑定、参数传递或作为函数体返回值；
- **`while` 与 `for` 是语句**：用于组织重复执行与推送式迭代，`break` / `continue` 不携带值通道；
- **条件提前退出使用 `while cond` 守卫**：`return`、`break`、`continue` 之后如需附带触发条件，统一写作 `... while cond`（而不使用 `if`），从而避免与作为表达式前缀的 `if` 在复杂语句或错误恢复场景中产生语法缠绕。

本章规范普通控制流结构、推送式 `for` 迭代协议、循环标签与 `never` 出口分析，以及与模式相关的控制流外壳（`if ... is ... do`、后缀 `match`、`while ... is ... do`）。模式本身的匹配、穷尽性与资源语义见 [模式匹配](./pattern-matching/index.md)；编译期展开控制流（`inline if`、`inline when`、`inline for`）见 [Comptime 块与 inline 控制流](../comptime/inlining-comptime-code.md)。

---

## 语法

```text
if_expr       -> if expr block (else (block | if_expr))?
when_expr     -> when { when_arm* }
when_arm      -> expr => (block | statement)
               | else => (block | statement)

for_stmt      -> for label? pattern in expr block
while_stmt    -> while label? expr block
label         -> : id

while_is      -> while label? expr is pattern do block
while_is_arms -> while label? expr is do { case_arm* }

if_is         -> if expr is pattern do block (else (block | if_is))?
if_is_arms    -> if expr is do { case_arm* }
post_match    -> expr match { case_arm* }

case_arm      -> pattern => (block | statement)

return_stmt   -> return expr? (while expr)?
break_stmt    -> break id? (while expr)?
continue_stmt -> continue id? (while expr)?
```

列表分隔符遵循 [语法风格：分隔符](../grammar/index.md#分隔符属性与配置项)：`when_arm*` 与 `case_arm*` 的臂与臂之间使用逗号 `,`；块内语句之间使用分号 `;`，且**仅当该项最后一个 token 为 `}` 时**省略其后分号。

---

## 正式定义

### `if` / `else`

- **条件类型**：条件表达式必须具有 `bool` 类型（不存在整数或指针向 `bool` 的隐式转换）。条件为 `true` 时执行 then 块，为 `false` 时执行 `else` 分支（若存在）。
- **分支类型统一**：作为表达式求值时，所有正常完成的分支结果类型必须能够统一为同一类型；发散分支（类型为 `never`，如执行 `return` / `break` / `continue`）可与任意目标类型兼容。
- **无 `else` 的 `if` 表达式**：合法。当可能正常完成时，整个 `if` 表达式的类型为 `void`（值为 `()`）；当编译器可以静态确定所选分支必然不正常完成时，其类型为 `never`。
- **`else if` 链**：`else if ...` 在语法上是 `else` 直接衔接另一个 `if_expr`，无需额外花括号包裹。

#### 常量布尔条件与确定退出分析

编译器对常量布尔条件保留确定退出（definite exit）信息，使不可达的后续补值无需强行书写：

- 例如 `if true { return true; }` 不会产生正常完成值，类型为 `never`，其后不需要补写多余的返回值表达式。
- 布尔逻辑运算符 `and` 与 `or` 遵循严格短路规则：
  - `true and do { return true; }` 必然执行右操作数，因此确定退出（`never`）；
  - `false and do { return true; }` 在左侧短路，正常完成且结果为 `false`；
  - 左侧为未知运行时布尔值时，不能据此推断确定退出。
- **`BitVec` 差异**：`BitVec` 上的逐位 `and` / `or` 始终求值两侧操作数，不采用布尔短路规则。
- **未选中分支仍须类型检查**：即使条件是静态常量 `false`，普通 `if`（非 `inline if`）中被跳过的分支依然必须通过完整的类型检查与名称解析；需要按编译期条件裁切未选中分支的类型检查时，应使用 `inline if`。

---

### `when`

`when` 用于平铺表达多组互斥或顺序判别的布尔条件，避免深层嵌套的 `if / else if`：

- **顺序短路求值**：按源码书写顺序依次求值各臂左侧的 `bool` 条件表达式，执行**第一个**求值为 `true` 的臂并立即结束整个 `when`，后续臂的条件不再求值。
- **兜底臂**：写作 `else => ...`，当前面所有条件均为 `false` 时执行。
- **结果类型统一**：作为表达式使用时，各可达且正常完成的臂必须统一为同一结果类型。
- **无 `else` 的 `when` 表达式**：合法。当存在任意正常完成的跳过路径时，整体类型为 `void`（与无 `else` 的 `if` 一致）。当编译器按条件顺序可以静态确定所有可达路径均已退出时，整体类型为 `never`——例如 `when { false => false, true => return true }`。反之，前面已存在可达且正常完成的臂时，不会被后面出现的退出臂覆盖成 `never`。

---

### `for` / `while` 与循环标签

- **`for pattern in expr block`**：遍历 `expr` 产出的元素序列；每次交付一个元素时尝试与 `pattern` 匹配。容器类型可实现 `IntoIterator` 提供默认迭代入口；迭代器类型实现 `Iterator`。
- **`while expr block`**：每轮先求值 `bool` 条件 `expr`；为 `true` 则执行循环体 `block`，为 `false` 则正常结束循环。
- **语句身份**：`for` 与 `while` 均为**语句**，不直接产出表达式值。
- **循环标签与统一命名空间**：
  - 循环标签写作 `for:name ...` 或 `while:name ...`；
  - `break name` 与 `continue name` 将控制流精确转移至名为 `name` 的包围循环；省略标签名时作用于最内层循环；
  - 循环标签与普通变量、函数等名称共享[统一命名空间](../code-organization/scope-and-paths.md)。因此，循环体内部声明的同名局部绑定会**遮蔽**外层循环标签；当 `break name` / `continue name` 经名称解析选中了一个非标签绑定时，编译器**静态报错拒绝**，绝不静默跳过该局部绑定继续向外层寻找同名标签。

```flurry
-- 静态错误示意：同名局部变量遮蔽了外层循环标签
fn shadowed_label_error() {
    while:outer true {
        let outer = 10;
        -- break outer; -- 静态拒绝：名称 outer 解析为局部绑定，而非循环标签
        break;
    }
}
```

---

### 推送式 `for` 迭代与 `Iterator` / `IntoIterator` 协议

Flurry 的普通 `for` 循环基于**推送式（push-based）代数效应迭代协议**，与源码绑定的 `Iterator` 和 `IntoIterator` 直接接通：

1. **执行模型与零开销展开**：
   - `for pattern in iterable block` 中的 `iterable` 在元素作用域与交付 handler 之外**严格求值一次**，随后通过普通 trait evidence 调用 `iterate(self)`。
   - 编译器生成的元素交付 handler 与生产者代码可以联合内联展开，**不生成**类似 `__next__` 的状态机拉取调用，也无需额外包装可选值 `?Item` 的拉取 ABI。
   - 元素模式匹配与模式守卫沿用普通 handler 的观察、匹配提交与失败清理规则：若某元素的模式匹配失败，则直接跳过该元素继续接收下一个；匹配成功则进入本轮独立词法作用域执行循环体。
   - `continue` 结束当前轮次并返回生产者继续下一项；`break` 立即终止生产者迭代；`return` 直接从词法所在函数返回；嵌套循环中的具名标签仍精确指向源码中的对应循环。
   - 无论因 `break`、`return` 还是错误传播提前退出，当前正在处理的元素以及生产者内部尚未交付的所有资源都必须严格按照资源协议完成逆序清理。

```flurry
fn contains_true() -> bool {
    let first: ?bool = false;
    let second: ?bool = true;
    for true in first.as(Iterator).chain(second) {
        return true;
    }
    false
}
```

2. **`Iterator` 协议绑定与签名契约**：
   - 上例中的 `Iterator` 来自 `builtin.prelude`。
   - 编译驱动通过 CLI 选项 `--iterator-protocol package.module.Trait` 或 sysroot 配置键 `iterator-protocol` 绑定协议声明身份；随标准 sysroot 提供的默认绑定为 `builtin.iterator.Iterator`。
   - 协议要求包含关联类型 `Item: Type` 以及按值接收 `self` 的运行时方法 `iterate(self)`；`iterate` 返回交付元素的 computation，其唯一效应操作是接收一个 `Item` 并返回 `void` 的 direct inline effect，且该 computation 自身返回 `void`。
   - 该效应操作的身份直接从 `iterate` 方法签名取得，**不要求**在源码中强制命名为 `emit_item`。
   - 泛型函数内使用 `for` 迭代时必须具备相应的 trait evidence（如 `I :- Iterator`），不能仅凭鸭子类型的同名方法获得迭代能力。

3. **`IntoIterator` 容器转换协议**：

```flurry
struct Container { value: ?bool }

impl IntoIterator for Container {
    assoc Iter: Type = ?bool;
    fn into_iter(self) -> ?bool { self.value }
}

fn visit(container: Container) {
    for value in container { assumes value; }
}
```

   - 驱动通过 `--into-iterator-protocol` 或 sysroot 配置项 `into-iterator-protocol` 选定接口，默认身份为 `builtin.iterator.IntoIterator`。
   - 接口声明关联类型 `Iter: Type` 以及按值接收 `self`、返回 `Iter` 的运行时方法 `into_iter(self) -> Iter`；其返回类型 `Iter` 还必须在循环处具备 `Iterator` evidence。
   - 因此，对泛型容器编写 `for` 循环需要同时提供两项约束：`I :- IntoIterator` 与 `I.as(IntoIterator).Iter :- Iterator`。

4. **证据优先级、冲突保留与单次转换规则**：
   - **泛型定义体内**：优先使用当前作用域已声明的 `Iterator` evidence；当仅声明了 `IntoIterator` evidence 时固定使用转换路径，**不会**因为未来某个实例化实参同时实现了 `Iterator` 而改变泛型正文已选定的语义路径。
   - **具体类型处（无已声明泛型证据）**：先查询具体类型是否实现 `Iterator`，仅在确认不存在 `Iterator` 实现时才继续查询 `IntoIterator`。
   - **错误不掩盖**：若对具体类型的 `Iterator` 查询处于未决或存在冲突，编译器直接报错，绝不借回退到 `IntoIterator` 掩盖错误。
   - **求值与清理次序**：源表达式 `iterable` 与 `into_iter` 转换各执行一次，且均发生在循环目标建立与交付 handler 安装之前；转换过程中的资源转移与析构遵循普通函数调用规则。
   - **非递归转换**：`into_iter` 返回的迭代器只安装一次交付 handler，不会递归再次尝试 `IntoIterator` 转换。

5. **阶段边界、守卫限制与 `resume` 约束**：
   - 普通 `for` 是运行时迭代构造，**不**因此成为 comptime effect 的执行入口；有界 `Integer` 范围的编译期展开 `inline for` 以及 comptime invocation 循环见 [Comptime 块与 inline 控制流](../comptime/inlining-comptime-code.md)。
   - 元素模式中的 guard 严格保留模式观察阶段的限制，不能把外部状态修改或未经证明的失败路径清理隐蔽地移入成功后的循环主体。若需要统计或记录生产者交付次数，应在生产者的 `inspect` 适配器中或匹配成功后的循环主体内完成；恒假 guard 同样不能隐藏循环体中的类型错误或阶段错误。
   - 当前 IR 中的 `resume` 尚未携带显式词法目标标识，因此 `for` 循环体内部**不能**跨过编译器自动生成的元素交付 handler 去 `resume` 更外层的 handler（此类路径会被编译器拒绝，防止误恢复到错误的 handler）。在循环体内部显式安装的局部 handler 仍可正常使用它自己的 `resume`。

---

### 循环的 `never` 出口分析

当编译器可以保守证明一个循环不存在任何可达的正常退出路径时，该循环在控制流内部具有 `never` 类型。需要明确的是，这一分析仅用于确定循环之后的代码不可达（从而免去编写不可达的兜底返回值），**并不会**为 `while` 增加表达式求值结果，也**不引入**带值 `break`。

```flurry
fn spin() -> bool {
    while true {}
}

fn ready() -> bool {
    while true {
        return true;
    }
}
```

上述两个函数在循环结束后均不需要补写多余的 `bool` 返回值：`spin` 永不终止，`ready` 通过 `return true;` 离开函数。

#### 保守判定规则与边界

1. **条件与标签追踪**：
   - 字面量布尔条件及其 `not`、`and`、`or` 组合可用于排除不可达分支；
   - 处于未知运行时条件下的 `break` 始终保守视为可能出口；
   - 嵌套循环中的 `break` 按目标标签精确归属到对应循环；
   - 循环内部安装的 handler 中跳出安装者循环的 `break` 同样计入该循环的可能出口。
2. **已知值的纯模式排除**：
   - 对已知字面量、元组、结构体与枚举构造值执行 `match` 时，分析器可按 arm 书写顺序排除确定不匹配的纯模式。例如 `true match { true => continue, false => break }` 确定不会走到 `break`，因此不为所在循环提供正常出口。
3. **保守回退边界**：
   - 模式中包含可执行计算、未知运行时主语或无法静态判定的模式时，保持保守处理，绝不遗漏其中可能发生的控制转移；
   - 出口分析**不试图证明**任意程序的停机性，也**不免除**循环体内部任何类型检查与资源清理检查；
   - 当前实现仅判定具有直接表示的字面量，未规范化的数值拼写以及超出分析预算的深层结构仍按未知保守处理。

```flurry
enum Signal { idle, ready(Tuple<bool, bool>) }

fn wait_forever() -> bool {
    while true {
        Signal.ready((true, false)) match {
            .ready((true, false)) => continue,
            _ => break,
        }
    }
}
```

在 `wait_forever` 中，编译器静态确定每轮都命中第一个臂并执行 `continue`，循环没有可达正常出口，因此函数末尾无需补写 `bool`。若将载荷替换为未知运行时输入，则 `_ => break` 变为可达，函数必须提供循环后的返回值。此外，主语表达式本身的构造求值以及模式守卫中的控制转移始终必须执行与检查，不能因为最终命中模式已知就跳过它们。

---

### `while ... is ... do`

将循环条件与模式解构合二为一，适用于持续从状态机或迭代器中消费特定形态的值：

- **`while label? expr is pattern do block`**：每轮迭代先求值 `expr` 并匹配 `pattern`；匹配成功则将绑定引入 `block` 并执行一轮循环体，匹配失败则立即正常结束循环。
- **`while label? expr is do { case_arm* }`**：多臂模式循环形态；每轮按序尝试各臂，命中某臂则执行对应体并继续下一轮，所有臂均未命中时结束循环。

关键字 `do` 是必需的，用于将模式尾部（尤其是结构体/记录模式或构造表达式）与循环主体花括号 `{ ... }` 无歧义分隔开。

---

### `if ... is ... do` 与后缀 `match`

- **`if expr is pattern do block (else (block | if_is))?`**：单臂模式分支；匹配成功时绑定在 `block` 内可见，失败则进入可选 `else` 分支。不要求单模式穷尽所有情况。
- **`if expr is do { case_arm* }`**：多臂模式分支表达式；其前缀可附加 `inline`（见 [Comptime 块与 inline 控制流](../comptime/inlining-comptime-code.md)），也可退化为在 `do` 之前仅书写单个 `pattern`。
- **`expr match { case_arm* }`**：与 `if expr is do { ... }` 等价的多臂匹配后缀写法，便于直接接入点号与后缀运算链。
- 多臂匹配的穷尽性证明、反例见证、优先级与资源规则完整定义见 [模式匹配](./pattern-matching/index.md)。

---

### `return` / `break` / `continue` 与语句守卫

| 语句 | 形式 | 语义 |
|------|------|------|
| 返回 | `return expr? (while cond)?` | 退出当前词法函数并交付可选返回值（省略 `expr` 时返回 `()`） |
| 跳出循环 | `break label? (while cond)?` | 退出指定标签或最内层循环；**不携带值** |
| 继续下一轮 | `continue label? (while cond)?` | 跳过本轮剩余语句，进入指定标签或最内层循环的下一轮；**不携带值** |

#### 后置 `while cond` 守卫规则

三条控制转移语句均支持在末尾附加 `while cond`：

- 先求值 `bool` 条件 `cond`；
- 仅当 `cond` 为 `true` 时执行转移（`return expr while cond` 在 `cond` 为 `true` 时才求值或交付返值路径——注意若 `cond` 为 `false`，则不发生转移，控制流顺序继续执行下一条语句）；
- 守卫关键字固定为 **`while`** 而非 `if`，从而彻底消除诸如 `return if cond { a } else { b }` 与后置条件守卫之间的视觉及语法混淆。

---

## 常见示例

```flurry
-- if 作表达式：分支值参与后续计算
fn letter_grade(score: i32) -> str {
    if score >= 90 {
        "A"
    } else if score >= 80 {
        "B"
    } else if score >= 60 {
        "C"
    } else {
        "F"
    }
}

-- 无 else：整个 if 表达式类型为 void，只做副作用
fn maybe_log(ready: bool) {
    if ready {
        println("ready");
    }
}

-- when：多条件并列，按序短路求值；else 兜底
fn http_class(code: i32) -> str {
    when {
        code >= 200 and code < 300 => "success",
        code >= 300 and code < 400 => "redirect",
        code >= 400 and code < 500 => "client_error",
        code >= 500 and code < 600 => "server_error",
        else => "unknown",
    }
}

-- for / while：语句；标签精确 break / continue
fn find_cell(grid: List<List<i32>>, target: i32) -> ?Tuple<i32, i32> {
    for:row r in 0..grid.len() {
        for:col c in 0..grid.get(r).len() {
            continue col while grid.get(r).get(c) < 0;
            if grid.get(r).get(c) == target {
                return (r, c);  -- 返回类型为 ?Tuple 时，由类型侧接收非 null 载荷
            }
        }
    }
    null
}

fn drain_queue(q: *Queue<Event>) {
    while not q.is_empty() {
        let ev = q.pop();
        handle(ev);
    }
}

-- 语句守卫：条件为真才转移（关键字是 while，不是 if）
fn first_even(nums: List<i32>) -> ?i32 {
    for n in nums {
        return n while n % 2 == 0;
    }
    null
}

fn skip_noise(lines: List<str>) {
    for line in lines {
        continue while line.len() == 0;
        process_line(line);
    }
}

-- while is：匹配失败即结束循环（必须带 do）
fn sum_available(iter: *Iter<?i32>) -> i32 {
    var total = 0;
    while iter.next() is n? do {
        total = total + n;
    }
    total
}

-- if is / match：控制流形态；模式细节见模式匹配章
fn describe_shape(shape: Shape) -> str {
    shape match {
        .circle(r) => "circle",
        .rectangle(w, h) => "rectangle",
        .point => "point",
    }
}

fn use_circle_only(shape: Shape) {
    if shape is .circle(r) do {
        draw_circle(r);
    } else {
        eprintln("not a circle");
    }
}

fn dispatch(shape: Shape) {
    if shape is do {
        .circle(r) => draw_circle(r),
        .rectangle(w, h) => draw_rect(w, h),
        .point => draw_point(),
    }
}
```

（上述示例中的 `List` / `Queue` / `Shape` / `Event` 等为示意宿主类型；实际标准库容器与接口名称以 `std` 规范为准。）

### 常见拒绝示例

```flurry
-- 静态错误：表达式分支结果类型不一致
-- let bad = if flag { 1i32 } else { "one" };

-- 静态错误：break 不支持携带返回值
-- while true { break 42; }

-- 静态错误：循环外使用 break 或 continue
-- fn outside_loop() { break; }

-- 语法错误：语句守卫必须使用 while，不能用 if
-- return x if ready;
```

---

## 深入机制与交互矩阵

### `for` 循环中 `Iterator` / `IntoIterator` 证据解析决策表

编译器在为 `for pattern in source { body }` 解析迭代协议时，严格区分**泛型定义体（具备已声明证据）**与**具体类型调用点（无已声明证据）**，以保证泛型代码在单态实例化前后语义完全稳定：

| 作用域上下文 | 可用证据 / 实现状态 | 编译器选择行为 |
|--------------|---------------------|----------------|
| 泛型正文 | 已声明 `I :- Iterator`（无论是否同时声明 `IntoIterator`） | 直接使用 `Iterator.iterate(self)` |
| 泛型正文 | 仅声明 `I :- IntoIterator` 且 `I.as(IntoIterator).Iter :- Iterator` | 固定先调用一次 `into_iter(self)` 再调用 `iterate(self)`；即使未来具体实参也实现 `Iterator`，泛型正文选择**不变** |
| 泛型正文 | 仅声明 `I :- IntoIterator`，但缺少 `Iter :- Iterator` | 静态报错：转换结果缺少 `Iterator` 证据 |
| 具体类型 | 唯一匹配 `Iterator` 实现 | 直接使用 `Iterator.iterate(self)` |
| 具体类型 | `Iterator` 查询未决或存在多候选冲突 | **立即报错**，绝不借回退 `IntoIterator` 掩盖冲突 |
| 具体类型 | 确认不存在 `Iterator` 实现，存在唯一 `IntoIterator` 且其 `Iter` 实现 `Iterator` | 调用一次 `into_iter(self)` 后安装一次交付 handler（不递归二次转换） |
| 任意上下文 | 仅有同名 `iterate` 方法但未实现协议 trait | 静态报错：不按鸭子类型授予 `for` 迭代能力 |

#### 推送式 `for` 的生命周期与资源清理时序

对于 `for pat if guard in source { body }`，编译器按以下确定次序编排执行与清理：

1. **阶段 1（源与转换）**：在循环目标和交付 handler 之外对 `source` 求值一次；若选用 `IntoIterator`，紧接着调用一次 `into_iter` 消耗源值并产出迭代器 `iter`（其间产生的临时资源按普通调用边界清理）。
2. **阶段 2（安装交付 handler 并启动生产者）**：安装与循环控制点绑定的元素交付 handler，然后按值调用 `iter.iterate()`。
3. **阶段 3（逐元素交付与匹配）**：生产者每次发出一个元素 `item`：
   - 对 `item` 执行 `pat` 匹配与可选 `guard` 观察（保留模式观察阶段的纯度/不可修改外部状态约束）；
   - 若匹配或守卫失败，按资源协议清理 `item`（及局部临时值），直接返回生产者继续下一项；
   - 若匹配成功，进入本轮独立词法作用域执行 `body`。
4. **阶段 4（轮次结束或提前退出）**：
   - 正常跑完 `body` 或执行 `continue`：逆序析构本轮作用域内绑定与当前元素，恢复生产者继续推送；
   - 执行 `break`（或带标签 `break outer`）：逆序析构本轮作用域内全部活跃资源，终止生产者并触发生产者帧内尚未交付资源的完整逆序清理，随后跳至目标循环出口；
   - 执行 `return expr`：先求值 `expr`（若带 `while cond` 则先检条件），随后自内向外依次清理本轮作用域、生产者未交付资源以及外层函数局部资源，最后交付函数返回值。

### `if` / `when` / 循环的 `never` 出口分析对照表

下表总结了常量条件、短路逻辑与已知主语 `match` 何时能静态证明表达式/循环必然退出（类型为 `never`），以及何时必须保持保守：

| 代码形态 | 推断结果 | 说明 |
|----------|----------|------|
| `if true { return 1; }` | `never` | 常量条件 `true` 确定进入发散分支，后续无需补值 |
| `if false { return 1; }` | `void` | 常量条件 `false` 跳过 then 块，正常完成返回 `()`；then 块仍须类型检查 |
| `true and do { return true; }` | `never` | 布尔 `and` 左侧恒真，必然执行右侧发散块 |
| `false and do { return true; }` | `bool`（值 `false`） | 布尔 `and` 左侧恒假短路，正常完成 |
| `flag and do { return true; }` | `bool` | 未知左值 `flag` 可能为 `false`，不能推断必然退出 |
| `when { false => 1, true => return 2 }` | `never` | 第一臂不可达，第二臂恒真且发散 |
| `when { flag => 1, true => return 2 }` | `i32`（正常完成路径存在） | 前面可达且正常完成的臂不会被后面的退出臂覆盖成 `never` |
| `while true {}` | 内部 `never` | 无可达 `break`，永不正常结束，函数末尾无需补返回值 |
| `while true { if cond { break; } }` | 正常可退出 | 未知条件下的 `break` 视为可能出口，循环后代码可达 |
| `while true { true match { true => continue, false => break } }` | 内部 `never` | 已知字面量匹配确定命中 `continue`，`break` 臂不可达 |
| `while true { x match { true => continue, false => break } }` | 正常可退出 | 未知主语 `x` 保持保守，保留 `break` 出口可能 |

### 多臂 `while ... is do` 与嵌套标签完整示例

多臂 `while ... is do { ... }` 非常适合编写词法扫描、事件泵与状态机消费循环，并可与循环标签及 `while` 守卫自然组合：

```flurry
enum Token {
    number(i32),
    skip,
    stop,
}

fn sum_until_stop(stream: *TokenStream, max_sum: i32) -> i32 {
    var acc = 0;
    while:scan stream.next_token() is do {
        .skip => continue scan,
        .stop => break scan,
        .number(n) => {
            acc += n;
            break scan while acc >= max_sum;
        },
    }
    acc
}
```

解析要点：

- 每轮迭代求值一次 `stream.next_token()` 并依次匹配三个臂；
- `.skip` 触发 `continue scan` 进入下一轮；
- `.stop` 触发 `break scan` 正常结束循环；
- `.number(n)` 在累加后通过 `break scan while acc >= max_sum;` 有条件提前跳出，无需额外嵌套 `if` 块。

### `return` / `break` / `continue` 带 `while` 守卫的求值与清理边界

```flurry
fn find_valid(items: Slice<i32>, threshold: i32) -> ?i32 {
    for x in items {
        -- 仅当 x > threshold 为真时才执行 return，否则顺序继续
        return x while x > threshold;
    }
    null
}
```

- **条件先行**：对于 `break label while cond;` 与 `continue label while cond;`，先求值 `cond`；为 `false` 时不触发任何控制跳转，继续执行下一条语句。
- **不与表达式 `if` 缠绕**：由于守卫使用 `while`，像 `return if flag { a } else { b } while ready;` 这样的组合在语法上完全清晰：`if flag { a } else { b }` 是返回表达式，`while ready` 是外层 `return` 的触发守卫。
- **资源清理精准触发**：仅当守卫求值为 `true` 实际发生跳转时，才触发跨作用域逆序析构；守卫为 `false` 时，守卫表达式自身产生的临时值按单条语句边界正常清理，外层局部绑定保持活跃。

### `if` / `when` 表达式与发散分支（`never`）的类型统一规则

因为 `if` 与 `when` 是表达式，每个分支的类型必须能够统一到共同的目标类型。当部分分支包含 `return`、`break`、`continue` 或调用发散函数（返回 `NoReturn`）时，这些分支的类型为 `never`，可与其余任意正常完成分支的目标类型自然统一：

```flurry
fn find_or_bail(flag: bool, fallback: i32) -> i32 {
    -- then 臂为 i32，else 臂为 never（return），整体统一为 i32
    let chosen: i32 = if flag {
        fallback * 2
    } else {
        return -1;
    }
    chosen + 1
}

fn classify_or_abort(code: i32) -> str {
    when {
        code == 0 => "ok",
        code > 0 => "positive",
        else => return "negative_early", -- 发散分支与 str 统一
    }
}
```

需要注意以下三组常见边界：

1. **省略 `else` 且非 `never`**：若将无 `else` 的 `if cond { 42 }` 赋给 `let x: i32 = ...`，会触发类型错误——因为 `cond` 为 `false` 时表达式正常完成产出 `void`（`()`），与 `i32` 不兼容。
2. **恒假分支依然受检**：在普通运行时 `if false { bad_expr }` 中，即使编译期已知该分支永远不会执行，`bad_expr` 仍必须通过名称解析、类型检查与资源检查；需要按编译期布尔条件跳过未选中分支检查时，必须使用 `inline if`（见 [Comptime 块与 inline 控制流](../comptime/inlining-comptime-code.md)）。
3. **块尾分号改变分支类型**：在 `if flag { compute(); } else { 0 }` 中，then 块因末尾带有 `;` 而类型为 `void`，与 `else` 块的 `i32` 冲突，编译器将报告分支类型不匹配。

### `for` 循环中守卫限制与 `resume` 词法边界示例

以下示例直观说明推送式 `for` 循环在元素守卫和效应 `resume` 上的两条硬边界：

```flurry
-- 1. 元素模式守卫处于只读观察阶段：不应在 guard 中夹带外部状态写操作
fn count_positives(nums: Slice<i32>) -> usize {
    var count: usize = 0;
    for n if n > 0 in nums {
        -- 统计操作放在匹配成功后的循环主体（或生产者的 inspect 适配器）中
        count += 1;
    }
    count
}

-- 2. 循环体内部显式安装的局部 handler 仍可使用自己的 resume，
--    但不能跨过 for 生成的元素交付 handler 去 resume 外层 handler
effect yield_val(v: i32) -> i32;

fn inner_handler_ok(nums: Slice<i32>) -> i32 {
    var sum = 0;
    for n in nums {
        -- 循环体内部自行安装的 handler 拥有独立的词法 resume 目标，完全合法
        let adjusted = handle_step(n);
        sum += adjusted;
    }
    sum
}
```

### 控制流与资源管理的交互速查表

| 控制流动作 | 清理范围与顺序 | 备注 |
|------------|----------------|------|
| 离开普通块 `{ ... }` | 按声明逆序清理块内全部仍初始化的局部绑定 | 已移出绑定自动跳过 |
| `if` / `when` 选定分支结束 | 先清理所选分支内部局部绑定，再交付分支结果值 | 未选中分支不产生运行时清理 |
| `for` 本轮结束或 `continue` | 逆序清理本轮循环体绑定与当前元素，恢复生产者 | 不清理循环外层绑定 |
| `for` 中执行 `break label` | 依次清理本轮局部、当前元素、生产者未交付资源以及内外层中间循环体 | 精确停在目标 `label` 循环出口 |
| `return expr` | 先求值并暂存 `expr`，再自内向外清理直至当前词法函数根作用域（含活跃生产者） | 若带 `while cond`，条件为 `false` 时不触发清理 |
| `while expr is pat do` 匹配失败 | 清理当轮主语临时值与观察期间临时资源后正常离开循环 | 绝不遗留未提交绑定 |

---

### 泛型容器迭代完整示例

下面的示例演示了如何在泛型函数中同时声明 `IntoIterator` 及其关联 `Iter` 的 `Iterator` 证据，从而安全遍历任意可迭代容器并在命中目标时提前返回：

```flurry
fn contains_target(container: C, target: i32) -> bool
where
    C :- IntoIterator,
    requires C.as(IntoIterator).Iter :- Iterator,
    requires C.as(IntoIterator).Iter.as(Iterator).Item == i32,
{
    for item in container {
        return true while item == target;
    }
    false
}
```

如果函数参数本身就是迭代器（而非需要先转换的容器），则只需直接约束 `I :- Iterator`：

```flurry
fn count_matches(iter: I, target: i32) -> usize
where
    I :- Iterator,
    requires I.as(Iterator).Item == i32,
{
    var hits: usize = 0usize;
    for item in iter {
        if item == target {
            hits += 1usize;
        }
    }
    hits
}
```

### 运行时控制流与 `inline` 编译期控制流的选用边界

| 需求场景 | 推荐构造 | 行为差异 |
|----------|----------|----------|
| 运行时布尔条件分支，双分支均须类型检查 | `if cond { ... } else { ... }` | 未选中分支仍按普通类型规则检查 |
| 编译期常量/类型条件裁切分支，不同分支可返回不同类型或调用不同特化方法 | `inline if cond { ... } else { ... }` | 仅对选中分支执行实例化与下游降码 |
| 运行时遍历动态集合或 `Iterator` | `for pat in source { ... }` | 通过推送式 `Iterator` 协议运行 |
| 编译期按有界 `Integer` 范围或静态元数据列表静态展开 | `inline for ...` | 在编译期逐项展开为顺序代码 |

更多编译期分支裁切与静态循环展开规则见 [Comptime 块与 inline 控制流](../comptime/inlining-comptime-code.md)。

---

## 与 Rust / Zig / C / C++ 的关键设计要点

| 维度 | Flurry 设计选择 |
|------|-----------------|
| 分支与循环定位 | `if` / `when` 为表达式；`for` / `while` 为语句 |
| 多条件分支 | `when { expr => ..., else => ... }`（臂之间用逗号分隔） |
| 条件提前退出 | `return` / `break` / `continue` 后置 `while cond` 守卫 |
| 模式控制流 | `if ... is ... do`（支持 `inline`）与后缀 `match` 共用同一套多臂语义 |
| 无限循环 | 直接使用 `while true`（结合 `never` 出口分析），不额外设立 `loop` 关键字 |
| `break` 语义 | 仅作控制跳转，不携带值通道 |

---

## 运行时实现设计引导

1. **`if` / `when` 执行**：求值布尔条件（`when` 按序短路），进入对应块；作为表达式求值时将选中块的结果写入目标槽位；无 `else` 且正常完成时交付 `()`。
2. **`while` / `for` 执行**：条件循环或推送式 `Iterator` 交付 handler 与循环体构成迭代控制流；每个循环标签映射到确定的继续点与出口清理点。
3. **`while is` 执行**：每轮迭代先执行主语求值与模式匹配；成功则运行循环体，失败则按资源协议清理主语临时值并离开循环。
4. **`return` / `break` / `continue` 执行**：若存在 `while cond`，先求值条件；条件为真时按作用域逆序执行从当前位置到目标边界之间的全部资源清理，随后转移控制流；`break` / `continue` 不存在值传递通道。
5. **静态拒绝边界**：表达式分支类型无法统一、引用无效或被局部绑定遮蔽的标签、在非循环上下文中出现 `break` / `continue`，以及在 `for` 循环体内跨交付 handler 恢复外层 `resume`，均在编译期静态报错。

---

## 编译器实现引导

1. **语法解析**：严格按照本章产生式解析——`when` 臂左侧为普通表达式接 `=>`；语句守卫固定识别 `while`；`is` 后必须出现 `do` 划定块边界；列表按元素类别遵循逗号/分号及 `}` 分号省略规则。
2. **表达式与语句分流**：`if` / `when` 进入表达式类型检查与分支类型统一流程（含常量条件与 `never` 出口传播）；`while` / `for` 进入语句检查流程并维护循环出口可达性状态。
3. **标签统一解析**：对具名 `break name` / `continue name` 先按统一命名空间规则执行名称解析，再验证所解析实体确为当前活跃的包围循环标签；无标签时直接绑定至最内层循环。
4. **模式分支共享管线**：`if ... is do { ... }` 与后缀 `match { ... }` 共享同一套 case 臂类型检查、资源观察、穷尽性证明与决策 DAG 入口（详见 [模式匹配](./pattern-matching/index.md)）。
5. **文法同步规范**：凡与 [`docs/grammar/syntax`](../../../../docs/grammar/syntax) 草稿存在不一致之处，一律以本章已确认的正式规范为准并回灌更新语法草稿。
