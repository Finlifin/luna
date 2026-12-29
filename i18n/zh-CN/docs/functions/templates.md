# 函数模板与测试模板

**语言：** [English](../../../../docs/functions/templates.md) · 简体中文

## 概述

多个定义在工程中常需要共享不同层次的公共结构：有时仅需共享一份统一的参数签名、默认值与前后置契约，各自编写独立的函数体；有时则需要共享一套完整的前置检查、夹具初始化、局部上下文与资源清理骨架，再把使用者提供的正文安全接入其中。

Flurry 将这两类复杂度清晰分层：
- **签名抽象（无主体签名模板）**：统一参数列表、默认表达式、`defer` 延迟注解、返回类型与契约，无需建立任何代码生成框架；
- **基于 CMTT 的正文复用（带主体函数模板与测试模板）**：通过 `quote lambda` 或测试正文参数声明显式的 runtime 上下文接口 `< runtime_binding* |- expr >`，将使用者正文经绑定对应安全 splice 到模板骨架中；
- **分散定义的 open code 衔接**：与[函数级模式与分散定义](pattern-functions.md)配合，通过 `template quote fn` 聚合包内封闭的多入口规则集合。

| 模板形态 | 语法形式 | 解决的核心问题 | 是否包含共享运行骨架 |
|---|---|---|---|
| 签名模板 | `template fn id(...) -> R clauses?;` | 统一接口签名、默认值与程序契约 | 否（各实例自备完整主体） |
| 正文模板 | `template fn id(..., quote lambda body: <...>) -> R { ... ~<body> ... }` | 复用公共控制流、局部上下文与资源骨架 | 是（单正文入口） |
| Open Code 规则模板 | `template quote fn id(...) -> R clauses?;` | 为包内分散的 `case` 规则提供共享接口与上下文 | 由目标匹配结构装配 |
| 测试模板 | `template test id where body: <...>, ... { ... ~<body> ... }` | 为一组测试用例复用夹具初始化、上下文与变参校验 | 是（唯一锚定测试正文参数） |
| 子句模板 | `template where id { item, ... }` | 跨类型、函数、trait、`impl` 与模板复用有序 `where` 子句序列 | 否（签名形成期展开） |

## 语法

~~~text
template_signature -> template fn id(parameter*) (-> result)? clauses?
template_quote_signature -> template quote fn id(parameter*) (-> result)? clauses?
template_function -> template fn id(parameter*) (-> result)? clauses? block
template_instance -> fn id use expr block
    | inline fn id use expr block
    | quote fn id use expr block
body_parameter -> quote lambda parameter
template_test -> template test id clauses block
template_where -> template where id "{" where_template_item ("," where_template_item)* ","? "}"
where_template_item -> decl_clause | requires_clause | where_use
where_use -> use path clause_args? (as "{" (id "=" id) ("," id "=" id)* ","? "}")?
test_template_instance -> test id use expr block
contextual_expr_type -> < runtime_binding* |- expr >
splice_expr -> ~<expr>
case_param -> case pattern
~~~

### 语法要点

- **可复用的函数类别**：上述产生式展示普通 `fn`、`inline fn` 和 `quote fn` 实例形式。模板可复用所有**非 `comptime fn`** 的接口；具体实例仍须满足所用函数修饰（普通、`inline`、`quote` 等）及其原有契约。
- **签名声明结束符**：无主体的签名模板声明以分号 `;` 结束。
- **模板本身不可直接调用**：模板声明不生成可执行函数入口，只能通过 `use expr` 实例化为具体函数或测试定义；直接以函数调用语法调用模板名必须在编译期拒绝。

## 正式定义

### 签名抽象

1. **接口继承与静态绑定**
   简单签名模板提供参数、默认值、返回值及相关契约要求，实例提供具体主体：
   - 实例正文中的参数名与参数依赖按照模板接口在编译期静态绑定，不靠运行时查表取得；
   - **不改变实例的函数类别**：普通实例按普通规则调用，`inline fn` 实例表达内联意向，`quote fn` 实例保证代码接入；包含 `comptime` 参数也不等于整个实例变成 `comptime fn`；
   - **独立函数身份与实现**：实例继承接口中的参数、结果和约束；参数名在实例正文中指向本次接口绑定，函数名则属于实例自身。基于同一模板的两份实例可以拥有完全不同的主体、不同的内存/代数效果和不同的机器代码。

2. **显式 `defer` 延迟类型注解**
   签名模板可以保留显式 `defer` 注解。模板声明端即检查类型计算、默认值与契约；调用具体实例时，先取得 `comptime` 输入，再形成对应的参数域和结果类型。模板自身没有可执行入口，不能直接调用。

   ~~~flurry
   comptime fn Select(flag: bool) -> Type {
       if flag { bool } else { u8 }
   }

   template fn choose(
       comptime flag: bool,
       .value: defer Select(flag) = true,
   ) -> defer Select(flag);

   fn first use choose { value }
   quote fn second use choose { value }

   fn run() -> bool {
       first(true) and second(false, .value = 9) == 9
   }
   ~~~

   **边界与拒绝规则**：
   - `first(true)` 使用 `bool` 默认值 `true`；`second(false, .value = 9)` 显式提供 `u8` 值 `9`；
   - `first(false)` 被**拒绝**：省略 `.value` 时，默认值 `true: bool` 不满足本次形成的 `u8` 域；
   - 调用点全部显式传入实参，也不会使声明端跳过默认表达式的合法性检查；**未使用的模板同样不能隐藏非法类型注解或非法契约**；
   - **显式实例注解与 `defer T` 身份**：显式实例参数注解若与继承注解都形如 `defer T`，且引用本实例同一个先行的 `comptime` 输入，则两者共享同一个待取得的 `Type` 身份（参数一致改名不改变这一点）；相反，两个不同的 `comptime` 输入不能仅因为某次调用恰好提供相同类型就被当作定义端相等；
   - **当前实现边界**：其他延迟计算之间的显式注解兼容证明，以及带共享主体的延迟接口，目前仍未接通。

   ~~~flurry
   -- 拒绝：模板 choose 本身没有可执行入口，不能直接调用。
   fn invalid_direct_template_call() -> bool {
       choose(true)
   }

   -- 拒绝：first(false) 形成 u8 域，但默认实参 true 为 bool，域不匹配。
   fn invalid_deferred_default() -> u8 {
       first(false)
   }
   ~~~

3. **默认回调与 Tactic Lambda 边界**
   默认回调也属于复用的签名接口。下面的默认值构造一个回调；调用实例时，实例正文才调用它。两个 `apply` 各自建立独立的 tactic lambda 边界，因此内层 `_0` 指代内层接收的 `false`，不与外层 `_0` 共用参数：

   ~~~flurry
   fn apply(value: bool, lambda action: fn(bool) -> bool) -> bool {
       action(value)
   }
   fn always(value: bool) -> bool { true }

   template fn choose(
       value: bool,
       .action: fn(bool) -> bool = |input: bool|
           apply(input, _0 and not apply(false, _0))
   ) -> bool;

   fn first use choose { action(value) }
   fn second use choose { action(value) }

   fn run() -> bool {
       first(true) and not second(false) and first(false, .action = always)
   }
   ~~~

   `run()` 返回 `true`。显式 `.action = always` 覆盖本次默认回调；将签名克隆到每个实例时，保留 tactic lambda 的边界，模板参数和闭包捕获则映射到本实例的新鲜绑定身份。默认值形成仍须满足普通默认值的稳定性与终止性证据，复用签名不免除这些要求。

4. **默认值内部的代码值与 Runtime 端口接入**
   签名模板的默认值内部也可以形成 CMTT 代码值并接入 runtime 端口：

   ~~~flurry
   template fn invert(
       seed: bool,
       .value: bool = do {
           const code: <seed: bool |- bool> = '(not seed);
           ~<code>
       }
   ) -> bool;

   fn first_invert use invert { value }
   fn second_invert use invert {
       -- 即使实例正文声明了局部同名变量 seed，默认值中的 ~<code> 仍沿模板声明词法关联连接到形参 seed。
       let seed = false;
       let _ = seed;
       value
   }

   fn check_invert() -> bool {
       first_invert(false) and not second_invert(true)
   }
   ~~~

   `code` 是 comptime 代码值，其中 `seed` 是它的 runtime 上下文端口。隐式接入 `~<code>` 沿**模板声明保存的词法关联**连接到本实例的参数 `seed`，不按实例正文中新出现的同名变量重新查找。复制签名到每个实例时，contextual 绑定、quote 内部绑定以及 pattern quote 的成功输出一并建立新鲜身份；显式 substitution 和单洞限制仍照常检查。此处接入的是默认值中的代码；函数主体仍由各实例自行提供。

5. **区分定义阶段与调用阶段**
   不要把“使用模板定义一个函数”与“调用这个函数”混为一步：前者决定具体定义、签名绑定及其代码结构；后者才按该实例的普通或 `quote fn` 调用规则供应 runtime 输入。

### 定义时供应子句输入

`use template<...>` 在**形成实例定义时**绑定模板的 `where` 子句输入：
- 实参沿普通子句规则求值，支持按位置或按 `.name = expr` 具名归属；
- 缺省输入在**模板的定义环境**中求值取得；后面的默认值可以使用前面已经取得的输入；
- 取得的子句值同时进入实例的参数类型、返回类型、契约和正文。

~~~flurry
template fn identity(value: T) -> T
where T;

fn keep_flag use identity<bool> { value }
fn keep_any use identity { value }

template fn configured(value: bool) -> bool
where .inverted: bool = false;

fn invert use configured<.inverted = true> { value != inverted }
fn retain use configured<> { value != inverted }

test {
    assumes keep_flag(true);
    assumes keep_any<bool>(true);
    assumes invert(false) and retain(true);
}
~~~

**规则拆解**：
- `keep_flag` 的 `Type` 输入 `T` 已在定义时固定为 `bool`，调用时不再接收 `<bool>`；
- 不带尖括号应用的 `keep_any` 完整继承模板的泛型接口，调用时仍传 `<bool>`；
- 显式空应用 `configured<>` 触发子句默认值 `.inverted = false`，并将取得的值固定到 `retain` 实例；
- 普通值输入遵守各自的声明域，不限于 `Type`。

**形成期约束与边界**：
- **定义即检查**：形成实例时立即检查模板的全部形成要求，未使用的实例也不能绕过它们；
- **外围检查实参**：`use template<args...>` 实参中的 `comptime` 调用在外围环境中检查，不能预先假设尚未形成完毕的实例契约；
- **保护 normal-form 头**：传入的 normal-form 输入保留原来的头与身份，不因绑定到模板参数就展开函数体；
- **共享正文模板的先后次序**：共享正文的模板遵循同样规则——固定子句输入先参与 contextual 接口形成，每个实例随后再取得自己的正文端口与局部绑定。

### 基于 CMTT 的正文复用

高级 `template fn` 通过 `quote lambda` 参数接收正文。完整的代码接口与规则聚合见 [CMTT 模板接入](../cmtt/quote-functions-and-templates.md)。

1. **角色与阶段边界**
   - `quote` 保留正文代码，`lambda` 标记正文入口；模板骨架可以先建立接口授予的 runtime 绑定，再通过 `~<body>`（splice）接入用户正文；
   - **Runtime-Only 上下文**：contextual 接口 `< runtime_binding* |- expr >` 只能包含 runtime 绑定。编译时元信息在自己的编译时阶段处理，不能把全部模板描述塞进代码的 runtime 上下文。

2. **绑定对应、隔离与清理**
   - 接入使用严格的绑定对应，保留类型与依赖；默认通过合法的 implicit substitution 取得对应，无须每次手写替换映射；
   - **实例隔离**：同一个模板的两次实例化分别建立各自独立的局部身份，不能因为接口中的变量同名就共享存储；
   - **普通后续语句不是退出清理**：写在模板 `~<body>` 后面的普通语句不自动成为退出清理。真正需要覆盖所有正常返回、提前 `return` 与错误传播出口的责任，仍必须通过 `Drop` 等资源与清理机制承担，不能依赖“写在 splice 后面就总会执行”。

   | 参与者 | 提供的内容 | 静态检查依据 |
   |---|---|---|
   | 模板声明 | 公共签名、共同骨架主体、正文的 contextual 接口 | 参数阶段、局部依赖、单洞与代码接入规则 |
   | `fn name use template` | 本实例的具体正文（及可选定义时子句实参） | 模板签名与接口显式授予正文的绑定 |
   | 实例的调用者 | 本次 runtime 实参及所需剩余编译时输入 | 实例化后的调用接口、效果与契约 |

3. **封装与绑定时机**
   - `quote lambda` 正文参数在**定义实例时**静态绑定并接入，不是让每次 runtime 调用临时传一份代码；
   - 模板的私有局部变量不自动暴露给正文；正文只能依其明确的 contextual 接口访问授予的 runtime 绑定。

### 测试正文

`template test` 专门用于复用测试夹具、初始化逻辑与验证上下文：

1. **唯一锚定正文参数**
   `template test` 通过**唯一一个锚定子句参数**绑定测试正文。唯一性仅针对“测试正文”这一参数角色，不禁止在同一 `where` 子句中同时声明其他允许的子句输入（如变参、配置值或 `requires` 约束）。
2. **上下文与清理**
   模板提供初始化和合法上下文，测试正文严格在该上下文下检查；实例退出沿实际控制路径执行局部清理。一个普通测试本身就拥有完整的资源清理机制，不需要为了获得相同清理而先变成模板。
3. **通用的 `meta.List<T>` 变参收集**
   测试模板的 `meta.List<T>` 变参按元素域 `T` 接收普通 comptime 值，不专门限制为 `Type` 列表。展开列表保留元素顺序；完整列表也可直接具名传入：

   ~~~flurry
   template test samples
   where body: <|- void>, ...values: meta.List<u8>,
       .valid: bool = values.len() == 2 and values[0] == 7 and values[1] == 9,
       requires valid
   {
       ~<body>;
   }

   test collected use samples<7, ...[9]> {}
   test supplied use samples<.values = [7, 9]> {}
   ~~~

   **边界与拒绝规则**：
   - 默认子句（如 `.valid`）在变参收集完成后读取完整列表；
   - 空收集得到相应元素域的空列表（例如 `...values: meta.List<u8>` 在无输入时收集为 `[]`）；
   - 嵌套列表仍是普通元素（例如 `meta.List<meta.List<u8>>` 保留内层列表，不自动拍平）；
   - 元素域不匹配，或在同一实例化中**同时**提供完整具名列表（`.values = [...]`）与待收集位置元素时，直接拒绝，不静默转换或合并。

### 分散定义的衔接

template 的 open code 能力还可以组织多入口规则集合，通过 `quote fn` 与函数级模式表达 quoted arm。模式、成功绑定及主体必须作为整体一起交付，不能把同名局部变量当作已有绑定关系。该机制适用于编译器 pass 的大量规则或消息路由表等场景；完整分工见[函数级模式与分散定义](pattern-functions.md)。

## 常见示例

### 只共用签名

~~~flurry
template fn unary_u32(value: u32) -> u32;

fn doubled use unary_u32 {
    value + value
}

quote fn doubled_code use unary_u32 {
    value + value
}

test {
    println("{} {}", doubled(6), doubled_code(6));
}
~~~

两个结果都是 `12`。`doubled_code` 的应用必须展开；共享签名模板本身没有把 `doubled` 改成 `quote fn`。

### 同一签名的普通与 `inline` 实例

~~~flurry
template fn bounded(value: u32, limit: u32) -> result: u32
where ensures result <= limit;

fn clamp use bounded {
    if value > limit {
        limit
    } else {
        value
    }
}

inline fn zero use bounded {
    0
}

test {
    println("{} {}", clamp(20, 8), zero(20, 8));
}
~~~

输出 `8 0`。两个主体都必须兑现 `result <= limit` 的后置保证；`inline` 只改变 `zero` 该实例的内联意向。若把 `clamp` 的主体改为直接返回 `value`，输入 `value > limit` 时便违背共享接口而被拒绝：

~~~flurry
-- 拒绝：当 value > limit 时违背共享签名模板的后置契约 ensures result <= limit。
fn invalid_clamp use bounded {
    value
}
~~~

### 模板建立局部上下文

~~~flurry
template fn with_adjusted(
    value: u32,
    quote lambda body: < adjusted: u32 |- u32 >,
) -> u32 {
    let adjusted = value + 1;
    ~<body>
}

fn doubled_adjusted use with_adjusted {
    adjusted * 2
}

test {
    println("{}", doubled_adjusted(20));
}
~~~

输出 `42`。`body` 在模板授予的 `adjusted` 下检查；调用 `doubled_adjusted` 时只提供实例接口中的 `value`，不再手工传入一份 `body`。模板接入将 `adjusted` 对应到本次建立的局部值。

### 两个实例不共享模板局部变量

接续 `with_adjusted`：

~~~flurry
fn keep_adjusted use with_adjusted {
    adjusted
}

test {
    let first = doubled_adjusted(20);
    let second = keep_adjusted(5);
    println("{} {}", first, second);
}
~~~

输出 `42 6`。第二个实例不会读取前一个实例的 `adjusted`。

### 带提前失败与清理的共同主体

下面的模板为每次请求建立一个有清理行为的局部对象 `trace`。只有输入存在时，才向具体正文提供 `number`：

~~~flurry
struct RequestTrace {
    id: u32,
}

impl Drop for RequestTrace {
    fn drop(*self) {
        println("finish request {}", self.id.*);
    }
}

template fn checked_request(
    request: ?u32,
    quote lambda body: < number: u32 |- u32 >,
) -> ?u32 {
    let trace = RequestTrace { id: 1 }
    let number = request?;
    ~<body>
}

fn halve_request use checked_request {
    println("halve {}", number);
    number / 2
}

fn clamp_request use checked_request {
    if number > 10 {
        10
    } else {
        number
    }
}

test {
    halve_request(8) match {
        value? => println("result {}", value),
        null => println("absent"),
    }
    clamp_request(null) match {
        value? => println("result {}", value),
        null => println("absent"),
    }
}
~~~

输出依次为 `halve 8`、`finish request 1`、`result 4`、`finish request 1`、`absent`。第二次调用在共同主体中通过 `request?` 提前传播缺失，用户正文不执行，但 `trace` 仍被准确清理。`number` 只在成功路径绑定，因此正文不能接入缺失路径。

这个例子只需要模板提供一个正文入口，无需把两个普通处理函数组织成 open code 规则集合。

### 正文只能使用公开的上下文（拒绝例）

接续 `checked_request`，以下是独立拒绝例：

~~~flurry
-- 拒绝：trace 属于模板私有局部变量，未在正文接口 < number: u32 |- u32 > 中授予。
fn inspect_template_local use checked_request {
    trace.id
}
~~~

`trace` 是模板内部局部变量，正文接口只提供 `number`。模板中存在一个同名变量，并不意味着正文已经获得它的绑定。扩大接口必须明确修改 contextual 类型并在接入点实际交付，而不是让文本拼接绕过检查。

### 测试模板提供上下文

~~~flurry
template test with_counter
where body: < counter: *u32 |- void >
{
    let value: u32 = 0;
    let counter = value.ref;
    ~<body>;
    println("final {}", value);
}

test increment use with_counter {
    counter.* += 1;
}
~~~

输出 `final 1`。`body` 是唯一锚定子句参数，`counter` 是正文可用的 runtime 绑定。测试退出时按实际控制流路径处理局部值；若正文提前离开，不能把后面的 `println` 当作保证执行的清理动作。

### 每个测试有自己的初始化

接续 `with_counter`：

~~~flurry
test increment_twice use with_counter {
    counter.* += 1;
    counter.* += 1;
}
~~~

这个测试单独输出 `final 2`。它的 `value` 初值仍为 `0`，不承接 `increment` 测试的状态；两个测试的总体运行次序由测试执行机制决定，本例不依赖它们的先后。

### 测试模板也保留资源退出

接续 `RequestTrace`：

~~~flurry
template test traced_test
where body: < |- void >
{
    let trace = RequestTrace { id: 2 }
    ~<body>;
}

test prints_message use traced_test {
    println("test body");
}
~~~

该测试输出 `test body`、`finish request 2`。空 contextual 接口 `< |- void >` 表示正文不需要模板局部绑定，不表示代码纯或没有 runtime 行为。清理来自 `trace` 的 `Drop` 责任，不来自一条放在 splice 后面的普通语句。

### 测试模板变参的空收集与非法供应（正例与拒绝例）

~~~flurry
template test allow_empty
where body: <|- void>, ...items: meta.List<u8>,
    .count: usize = items.len()
{
    ~<body>;
}

-- 合法：空收集得到 u8 域的空列表，count 为 0。
test empty_case use allow_empty<> {}

-- 拒绝：同时提供待收集位置元素与完整具名列表 .values。
test invalid_mixed use samples<7, .values = [9]> {}

-- 拒绝：元素类型为 bool，不满足 meta.List<u8> 的声明元素域。
test invalid_domain use samples<true, false> {}
~~~

### 嵌套列表保留与多子句测试模板

`template test` 的“唯一锚定正文参数”规则仅约束测试正文这一角色，不限制同一 `where` 子句中同时声明配置值、变参列表以及前置 `requires` 约束；同时 `meta.List<T>` 变参对嵌套列表元素保持原样，不自动拍平：

~~~flurry
template test matrix_cases
where
    body: < rows: usize |- void >,
    .expected_rows: usize = 2,
    ...rows_data: meta.List<meta.List<u8>>,
    requires rows_data.len() == expected_rows
{
    let rows: usize = rows_data.len();
    ~<body>;
}

test two_rows use matrix_cases<[1, 2], [3, 4]> {
    println("rows {}", rows);
}

test one_row use matrix_cases<.expected_rows = 1, .rows_data = [[9]]> {
    println("rows {}", rows);
}
~~~

输出分别为 `rows 2` 与 `rows 1`。上例展示了三条核心规则：
1. `body` 是唯一的锚定测试正文参数，其余 `.expected_rows` 与 `...rows_data` 按普通可选/变参子句规则参与求值；
2. 变参元素类型为 `meta.List<u8>`，传入的 `[1, 2]`、`[3, 4]` 各自作为完整内层列表元素保留，不会被拍平为 `[1, 2, 3, 4]`；
3. `requires rows_data.len() == expected_rows` 在形成测试实例时立即检验，若传入的行数与 `.expected_rows` 不符，则在实例化期直接报错。

### 延迟注解 `defer T` 的身份等价与拒绝边界

在签名模板中，当实例的显式类型注解与继承自模板的 `defer T` 注解引用本实例中**同一个先行 `comptime` 输入**时，两者共享同一个待取得的 `Type` 身份，参数一致改名不改变这一身份；而两个不同的 `comptime` 输入即使在某次调用中恰好得到相同类型，在定义端仍不等价：

~~~flurry
template fn passthrough(
    comptime T: Type,
    value: defer T,
) -> defer T;

-- 合法：显式实例参数将 T/value 改名为 U/item，仍引用本实例同一个先行 comptime 输入，
-- 与继承自 passthrough 的 defer T 共享同一个待取得的 Type 身份。
quote fn pass_renamed(comptime U: Type, item: defer U) use passthrough {
    item
}

template fn two_inputs(
    comptime A: Type,
    comptime B: Type,
    left: defer A,
    right: defer B,
) -> defer A;

-- 拒绝：right 的延迟类型是 defer B，与返回类型 defer A 引用不同的 comptime 输入；
-- 即使某些调用恰好传入 A = u32, B = u32，也不能在定义端视为类型相等。
fn invalid_cross_defer use two_inputs {
    right
}
~~~

### 定义时子句依赖默认值、外围检查与 Normal-Form 头保持

使用 `use template<...>` 固定子句输入时，依赖默认值按声明顺序在模板定义环境中求值，而传入的 normal-form 类型实参完整保留其原始头身份，不展开函数体：

~~~flurry
pure comptime fn Boxed<T> -> Type { T }

template fn tagged_id(value: T) -> T
where T, .label: u32 = 1, .doubled: u32 = label * 2;

-- 固定 T 为保留 Boxed 头的 normal-form 类型 Boxed<u32>，label = 5 进而推导出 doubled = 10。
fn keep_boxed use tagged_id<Boxed<u32>, .label = 5> {
    let _ = doubled;
    value
}
~~~

**关键语义核验**：
1. `.doubled` 的默认表达式 `label * 2` 在先行输入 `.label = 5` 确定后求值得到 `10`，并可供实例正文与契约使用；
2. `Boxed<u32>` 绑定到模板参数 `T` 后，依然保留 `Boxed` 的 normal-form 头身份，不会因为 `Boxed` 函数体返回 `T` 就将其退化为裸 `u32`；
3. 若在 `use template<...>` 的实参中调用了一个 `comptime fn`，该调用严格在**外围定义环境**中检查，不能预先假定当前正在形成的模板实例已经满足某项契约。

### 共享正文模板结合定义时固定子句形成 Contextual 接口

当一个带共享骨架正文的模板同时带有 `where` 子句时，定义时通过 `use template<...>` 固定的子句输入**先参与正文 contextual 接口的形成**，随后每个实例再取得自己独立的正文端口与局部绑定：

~~~flurry
template fn with_seeded_state(
    seed: T,
    quote lambda body: < current: *T |- T >,
) -> T
where T
{
    var state: T = seed;
    let current = state.ref;
    ~<body>
}

fn bump_u32 use with_seeded_state<u32> {
    current.* += 1;
    current.*
}

fn toggle_bool use with_seeded_state<bool> {
    current.* = not current.*;
    current.*
}

test {
    println("{} {}", bump_u32(41), toggle_bool(false));
}
~~~

输出 `42 true`。
- `bump_u32` 在定义时将 `T` 固定为 `u32`，正文的 contextual 接口立即具体化为 `< current: *u32 |- u32 >`，并生成对外非泛型签名 `fn(seed: u32) -> u32`；
- `toggle_bool` 将 `T` 固定为 `bool`，正文接口具体化为 `< current: *bool |- bool >`，生成签名 `fn(seed: bool) -> bool`；
- 两个实例各自获得全新的局部状态变量 `state`、指针绑定 `current` 与正文端口，彼此完全隔离。

### 正文提前退出、错误传播与统一逆序清理

为了强调“模板骨架中写在 `~<body>` 后面的普通语句不是退出清理”，下面对比普通后续语句与 `Drop` 资源在正文提前传播错误（`!`）时的行为差异。接续 `RequestTrace`：

~~~flurry
enum BodyErr {
    Rejected,
}

template fn guarded_action(
    input: u32,
    quote lambda body: < value: u32 |- !BodyErr u32 >,
) -> !BodyErr u32 {
    let outer_trace = RequestTrace { id: 100 }
    let value = input;
    let out = ~<body>!;
    println("after splice {}", out);
    out
}

fn fail_on_zero use guarded_action {
    let inner_trace = RequestTrace { id: 200 }
    if value == 0 {
        error BodyErr.Rejected
    }
    let _ = inner_trace;
    value + 1
}

test {
    let _ = fail_on_zero(0)! {
        BodyErr.Rejected => {
            println("caught rejected");
            0
        },
    };
}
~~~

**`fail_on_zero(0)` 的精确执行与清理轨迹**：
1. 模板骨架创建 `outer_trace`（`id = 100`），准备绑定 `value = 0`，进入接入后的用户正文；
2. 用户正文创建 `inner_trace`（`id = 200`）；
3. `value == 0` 成立，执行 `error BodyErr.Rejected`；
4. 离开正文作用域时，先清理 `inner_trace`（输出 `finish request 200`）；
5. 模板骨架处的 `!` 立即向上传播 `BodyErr.Rejected`，**跳过** `println("after splice ...")`；
6. 离开模板骨架作用域时，清理 `outer_trace`（输出 `finish request 100`）；
7. 调用方通过 `! { ... }` 错误消除处理 `BodyErr.Rejected`，输出 `caught rejected`。

整个过程中，模板骨架的 `outer_trace` 与实例正文的 `inner_trace` 位于同一份统一控制流图中，严格按生命嵌套逆序析构，既不会遗漏任何一方，也不会执行两套互不知情的清理。

### Open Code 模板规则集合的组织模式

当需要将多个分散的 `case` 处理分支组装到共享外部上下文的目标匹配结构时，使用 `template quote fn` 声明统一规则接口，并在当前 package 内分散定义各条 `case` 规则（完整模式语义与接合规则见[函数级模式与分散定义](pattern-functions.md)与 [CMTT 模式与 arm](../cmtt/patterns-and-arms.md)）：

~~~flurry
enum Op {
    nop,
    add { delta: u32 },
    reset,
}

^attrs.quote_fn_template.for_match_arms
^attrs.quote_fn_template.allow_non_exhaustive_instance
template quote fn op_rule(op: Op, implicit quote acc: *u32) -> void;

quote fn op_nop(case .nop) use op_rule {}

quote fn op_add(case .add { delta }) use op_rule {
    acc.* += delta;
}

quote fn op_reset(case .reset) use op_rule {
    acc.* = 0;
}
~~~

每条规则都完整绑定了“输入模式（如 `.add { delta }`）+ 外部 runtime 上下文（`acc: *u32`）+ 分支主体”。规则按模板身份与所属 package 归组后交付目标位置，目标处再统一核验覆盖性、上下文绑定对应与内存/资源契约。

### 声明期与实例化期的严格早检（拒绝例）

Flurry 不允许把非法类型注解、非法默认表达式或违反形成要求的模板实例化隐藏在“尚未被调用”的代码路径背后：

1. **未使用的模板声明仍须在声明期通过检查**：

~~~flurry
-- 拒绝：即使没有任何 fn ... use broken_template 实例化它，
-- 声明端仍立即检查默认值类型与参数域是否相容。
template fn broken_template(
    .flag: bool = 123,
) -> bool;
~~~

2. **未使用的模板实例仍须在定义形成期检查形成要求**：

~~~flurry
template fn require_positive(value: u32) -> u32
where .step: u32 = 1, requires step > 0;

-- 拒绝：即使 zero_step 从未被任何调用者调用，形成实例时即检查 requires step > 0 并报错。
fn zero_step use require_positive<.step = 0> {
    value + step
}
~~~

3. **默认值内部 `quote` 同样遵守单洞限制**：

~~~flurry
-- 拒绝：模板默认表达式内部的一段 quote 出现两次 splice，声明期即违反单洞规则。
template fn invalid_default_two_holes(
    a: bool,
    b: bool,
    .value: bool = do {
        const p: <a: bool |- bool> = '(a);
        const q: <b: bool |- bool> = '(b);
        const combined: <a: bool, b: bool |- bool> = '(~<p> and ~<q>);
        ~<combined>
    }
) -> bool;
~~~

   在向实例克隆签名时，默认值中的每个 contextual 绑定、quote 内部绑定以及 pattern quote 的成功输出绑定都会获得独立的新鲜身份；任何违反单洞限制或显式 substitution 规则的写法都会在声明端被直接拦截。

### 默认回调捕获模板参数时的实例绑定隔离

当签名模板的默认回调捕获了先行模板参数（而非仅引用常量）时，向每个实例克隆签名会把捕获来源精确映射到本实例的参数绑定，不同实例各自独立构造回调：

~~~flurry
template fn with_offset_action(
    offset: u32,
    .transform: %{offset: u32 = offset} fn(u32) -> u32 = |x: u32| x + offset,
) -> u32;

fn apply_once use with_offset_action {
    transform(10)
}

fn apply_twice use with_offset_action {
    transform(transform(10))
}

test {
    println("{} {}", apply_once(5), apply_twice(5));
}
~~~

输出 `15 20`。
- 克隆签名到 `apply_once` 时，默认回调中的 `offset` 映射到 `apply_once` 自身的形参 `offset`，`apply_once(5)` 计算 `10 + 5 = 15`；
- 克隆签名到 `apply_twice` 时，默认回调中的 `offset` 映射到 `apply_twice` 自身的形参 `offset`，`apply_twice(5)` 计算 `(10 + 5) + 5 = 20`；
- 两个实例的默认回调各自满足稳定性与终止性检查，彼此不共享参数或捕获槽位。

### 模板与相关复用机制的边界对照

在 Flurry 中，函数模板、普通高阶函数、`quote fn` 与 `comptime fn` 各司其职，选型边界如下：

| 工程需求 | 推荐机制 | 不应混用的原因 |
|---|---|---|
| 多个函数共享参数/默认值/前后置契约，主体各异 | 简单签名模板（`template fn ...;`） | 无需引入 CMTT 正文接入或运行期回调分发 |
| 多个函数或测试共享前置初始化、错误处理与局部上下文 | 正文模板（`template fn` + `quote lambda`）或 `template test` | 高阶函数无法让用户正文直接沿外层函数控制流早退或共享模板骨架的局部栈绑定 |
| 同一逻辑在每个调用点都必须原地展开 | `quote fn`（见[Inline 与 quote fn](inline-and-quote.md)） | 模板本身不可直接调用，必须先实例化为具名定义 |
| 需要在运行时动态切换或传递可调用对象 | 普通高阶函数与 `%c fn`（见[函数值与高阶接口](higher-order-functions.md)） | 模板正文在定义期静态接入，不能在运行时动态替换正文 |
| 在编译期计算类型或常量值 | `comptime fn`（见[编译时函数](comptime_fn.md)） | 模板仅复用非 `comptime fn` 接口，不替代编译时求值函数 |
| 包内分散组织大量按形态分派的规则分支 | `template quote fn` + 函数级 `case` 模式（见[函数级模式](pattern-functions.md)） | 单正文入口模板不负责多分支模式覆盖与 `arm` 聚合 |

### 外围 `comptime` 子句实参与实例修饰类别边界

1. **定义时子句实参在外围环境求值**：
   在 `use template<args...>` 中调用 `comptime fn` 计算子句值时，该调用完全在外围模块/作用域环境中检查并求值，结果随后进入新实例的签名、契约与正文：

~~~flurry
comptime fn align_up(n: u32) -> u32 {
    if n < 8 { 8 } else { n }
}

template fn capped_add(value: u32) -> result: u32
where .limit: u32 = 16, requires limit >= 8, ensures result <= limit;

fn add_to_eight use capped_add<.limit = align_up(3)> {
    let sum = value + 1;
    if sum > limit { limit } else { sum }
}

inline fn fast_cap use capped_add<.limit = align_up(12)> {
    if value > limit { limit } else { value }
}

quote fn inline_cap_code use capped_add<.limit = align_up(16)> {
    if value > limit { limit } else { value }
}

test {
    println("{} {} {}", add_to_eight(10), fast_cap(20), inline_cap_code(30));
}
~~~

输出 `8 12 16`。
- `align_up(3)`、`align_up(12)`、`align_up(16)` 均在外围环境中独立完成检查与求值（不依赖尚未形成完毕的实例契约），所得常量 `8`、`12`、`16` 分别满足 `requires limit >= 8` 并固化到各自实例；
- 三个实例共享同一模板签名与后置契约，同时完整保留各自的函数类别：`add_to_eight` 为普通 `fn`，`fast_cap` 为带内联意向的 `inline fn`，`inline_cap_code` 为保证调用点展开接入的 `quote fn`。

2. **`comptime fn` 不使用普通函数模板实例化（拒绝例）**：

~~~flurry
-- 拒绝：模板仅复用非 comptime fn 的接口，不能用于声明 comptime fn 实例。
comptime fn invalid_comptime_instance use unary_u32 {
    value + 1
}
~~~

模板体系专门服务于 runtime（含普通、`inline`、`quote` 与 `test`）接口与正文复用；纯编译时计算函数应直接声明为独立的 `comptime fn`。

### 模板实例化端到端检查流程总览

| 阶段 | 签名模板（无主体） | 正文模板 / 测试模板（含 `~<body>`） | Open Code 规则模板 |
|---|---|---|---|
| 1. 声明期检查 | 检查参数、默认值、`defer`、契约与默认代码单洞 | 检查骨架、默认值、contextual 接口与骨架单洞 | 检查公共签名、上下文接口与包归属 |
| 2. 实例子句绑定 | 评估 `use tpl<...>`，固定子句与默认值，检验形成要求 | 固定子句先参与形成正文 `< ctx \|- R >` 接口 | 固定规则级子句并归组到所属 package |
| 3. 签名克隆与新鲜绑定 | 克隆参数、tactic 边界、默认代码词法关联到新身份 | 为模板局部与正文端口建立独立新鲜身份 | 为每条 `case` 规则建立独立成功绑定环境 |
| 4. 正文接入与替换 | 实例正文直接在克隆接口下检查（无正文 splice） | 验证 `< ctx \|- R >` 对应与封装边界，绑定层 splice 接入 | 将模式 + 成功绑定 + 外部上下文 + 主体作为完整 `arm` 交付目标 |
| 5. 统一验证与降码 | 按实例修饰（`fn`/`inline`/`quote`）做 `fcu_verify` 与降码 | 在单一统一 CFG 上执行 `fcu_verify` 与清理计划发布 | 目标处统一检查多分支覆盖性、效果、资源与清理 |

## 与 Rust / Zig / C / C++ 的关键差异

| 维度 | Flurry | C++ | Rust | Zig / C |
|---|---|---|---|---|
| 签名与正文复用分离 | 简单签名模板与基于 CMTT 上下文的正文模板分别承担接口复用和代码复用 | 函数模板按实参单态化整个函数体；多实现共享签名靠基类或概念约束 | 共享签名靠 trait；骨架代码复用靠声明宏或过程宏 | Zig 用 comptime 泛型函数组织骨架；C 函数式宏仅做预处理 token 替换 |
| 上下文封装与卫生 | 正文仅能访问 `< ... \|- ... >` 显式授予的 runtime 绑定，模板私有变量自动隔离 | 模板两阶段名称查找，无独立代码上下文类型接口 | 声明宏提供局部卫生，类型与借用检查在展开后执行 | C 宏无任何作用域卫生与类型检查 |
| 检查时机 | 模板声明端即检查签名、默认值、契约与单洞限制；实例端检查正文接口兑现 | 模板体内依赖类型检查常推迟到具体实例化 | 宏展开后由前端类型与借用检查器核验 | Zig comptime 函数按实际实例化路径检查 |

具体参考：
- C++ 函数模板按模板实参形成函数实例；C 的函数式宏替换预处理 token。Flurry 的签名模板与带绑定上下文的正文接入分别承担接口复用和代码复用，不能只按文本替换理解。[C++ function templates](https://eel.is/c++draft/temp.fct)、[C11 §6.10.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)
- Rust 宏与 Zig `comptime` 可承担各自语言中的代码组织任务；Flurry 的这套模板不是它们的同名机制，其正文必须兑现明确的 CMTT 上下文及接入限制。[Rust macros](https://doc.rust-lang.org/reference/macros.html)、[Zig comptime](https://ziglang.org/documentation/master/#comptime)

## 运行时实现设计引导

1. **静态交付，零运行时模板查找**
   模板实例最终交付的是已经过完整类型与资源检查的具体函数或测试主体。运行时既无需查找模板定义，也不把正文当作源码字符串动态解释。
2. **统一控制流与单一析构体系**
   模板建立的局部值与用户正文共享本实例的合法绑定关系。接入后仍按真实控制流计算、返回、传播错误和清理；不会因为代码分别来自“模板声明”与“实例正文”两个位置，就执行两套互不知情的析构。
3. **分散规则的隔离执行**
   函数级分支可实现为匹配决策结构；quoted arm 在接入后成为目标匹配的一部分。底层布局或代码共享不能把某条成功分支引入的绑定交给另一条未成功匹配的分支。

## 编译器实现引导

### 签名与正文

1. **确定模板与实例类别**：解析模板声明及 `use template<...>` 实参，检查实例所属的非 `comptime` 函数类别（或 `test` 类别），并立即检查模板的形成要求。
2. **建立签名绑定映射**：克隆模板参数、默认值（含 `defer` 延迟注解、默认回调 tactic 边界及默认代码值词法关联）、返回类型与契约，建立本实例的新鲜绑定身份；实例主体在该接口下接受检查。
3. **提取正文代码描述**：若存在 `quote lambda` 正文参数（或 `template test` 唯一锚定正文参数），取得代码描述及其 contextual 接口。
4. **核验上下文对应与单洞限制**：在模板建立绑定的 splice 位置取得合法绑定对应，核验类型、依赖、对象 identity、封装边界以及 CMTT 单洞限制。
5. **绑定层替换与统一验证**：以绑定替换接入正文，交付单一完整控制流图，再执行普通函数的类型、效果、资源和契约检查。

### 缓存键与诊断义务

- **模板缓存身份**：缓存必须保留“模板定义身份 + 实例函数类别 + 语义化子句输入 + 上下文接口”；**不能只用正文源码的文字内容作为缓存身份**。
- **精确诊断定位**：报错必须同时指出**模板接入点**、**实例正文源码位置**以及**具体失败的绑定或契约关系**。

| 诊断场景 | 报错必须包含的关键定位与说明 |
|---|---|
| 直接调用模板名称 | 指出目标为模板声明而非可执行函数，应先使用 `use` 实例化 |
| 延迟 `defer` 默认值域不匹配 | 指出实例调用的 `comptime` 输入值、计算所得目标类型与模板默认表达式的冲突 |
| 正文访问模板私有局部变量 | 指出未授予的局部名、正文实际的 `< ... \|- ... >` 接口以及模板声明位置 |
| `template test` 变参混合或域错误 | 指出变参声明域 `meta.List<T>` 与冲突的实参位置/具名供应 |
| 实例正文违背共享模板契约 | 同时指出模板 `ensures`/`requires` 契约声明与实例主体中的违例出口 |

### 分散规则

分散实例先按模板身份与所属 package 归组，再向目标交付带绑定关系的规则。模板实例形成过程与目标匹配结构的覆盖、效果及资源检查分层执行，详见[函数级模式的编译器引导](pattern-functions.md#编译器实现引导)。

普通模板的静态检查可以把正文接入视为一个带前后接口的控制流节点：进入时提供模板声明授予的 runtime 绑定，退出时接收目标结果及资源状态变换。所有来自模板骨架和用户正文的局部责任最终在同一份控制流中接受核验，不能各自生成一份互不知情的清理计划。

## 子句模板（`template where`）

子句模板允许库声明一段可复用的有序 `where` 子句序列（包含声明子句、仅依赖子句环境的 `requires` 约束以及嵌套 `where use`），并在任意支持 `where` 子句的宿主声明中按位引入，而无需绑定到整个函数签名或正文：

~~~flurry
pub template where alloc_params {
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
}

pub template where alloc_binding {
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
}
~~~

### 解析、特化与改名规则

1. **定义环境解析**：`template where` 内部子句在模板自身的定义环境中按声明顺序解析。自由名称跨包保持定义处声明身份（即使消费方遮蔽了同名标识符）；未绑定名称在模板定义处即报错，不会由宿主同名局部变量补齐。
2. **位置与声明种类边界**：`template where` 仅在子句模板位置表示一段子句序列，不具有值、类型或可调用入口。`where use p` 必须指向 `template where`；`fn f use p`、`test t use p` 与 `impl use p` 均拒绝 `template where`。
3. **显式应用与开放引入**：尖括号是否出现具有明确语义区分：
   - `use p` 保持开放槽位继续对外开放（默认值仅在宿主实例化实际需要时补齐）；
   - `use p<...>`（含显式空的 `use p<>`）显式特化模板并固定全部槽位（省略的可选槽位按依赖顺序补默认值，缺失必需槽位则拒绝）。固定后的绑定在宿主内部仍可见，但调用者不能再次传入或覆写；
   - 被显式覆写的可选默认值会被跳过，不会在编译期求值。
4. **同时改名（`as { 原名 = 新名, ... }`）**：改名映射同时生效，并同步更新宿主绑定名与可选具名槽位的公开实参标签（例如 `use std.mem.alloc_params as { A = OA, allocator = out_alloc }` 后调用方使用 `.OA`、`.out_alloc`，旧标签 `.A` / `.allocator` 被拒绝）。特化实参仍使用改名前的原标签。未知原名、重复映射、最终重名以及与宿主作用域冲突均会被静态拒绝。
5. **定义期检查与循环检测**：宿主展开后的完整签名在定义期即检查顺序、重复供给、变参位置、阶段与全部已确定形成约束（即使无调用者也不得跳过）。展开栈上检测直接与间接循环，同时允许在同一签名中通过改名独立多次使用同一模板。
6. **与分配器类型推导一致**：手写子句与通过 `template where` 引入的子句产生完全一致的公开签名、类型身份、错误行、环境交付计划与通用分配器类型推导行为（参见[替换与运行时依赖交付](../type/substitution-inference.md)）。
