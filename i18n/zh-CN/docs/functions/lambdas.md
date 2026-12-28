# Lambda 与捕获

**语言：** [English](../../../../docs/functions/lambdas.md) · 简体中文

## 概述

`lambda` 表达式在表达式位置上直接创建一个匿名可调用值。与具名函数相同，它的显式参数由调用者在调用时提供；与具名函数不同，它还可以引用外围词法作用域中的局部变量，并在**创建时刻**将这些外部位置收入自己的捕获环境（closure environment）。

Flurry 对闭包捕获采取清晰且可预测的默认策略：**默认按值捕获**。希望保留创建瞬间的数值快照或转移对象所有权时，直接引用该值即可；希望在后续调用中观察外部对象未来的修改，则显式捕获指向该对象的指针或视图。这种设计将“捕获时即确立资源责任”与“显式共享外部存储”清晰分开，使每一次所有权转移和每一次外部指针依赖都在源码中一目了然，显著简化生命周期与资源责任分析。

本章规定 lambda 的语法与参数限制、创建与调用的时间边界、按值捕获与指针观察的语义差异、内建字段投影的最小捕获位置算法，以及语义捕获次序。关于捕获建立之后的调用状态、逆序清理与逃逸检查，见[闭包环境、调用与清理](closure-environments.md)；关于如何将 lambda 传递给高阶函数，见[函数值与高阶接口](higher-order-functions.md)。

## 语法

~~~text
lambda -> |anchored_parameter*| (-> expr)? expr
anchored_parameter -> id | id : expr
refer -> expr.ref
deref -> expr.*
closure_type -> %closure_context expr
closure_context -> expr | { environment_binding* }
environment_binding -> id : expr (= expr)?
~~~

### 语法要点与限制

- **零参数形式**：不接收显式参数的 lambda 写成 `|| expr`（例如 `|| 42` 或 `|| { ... }`）。
- **仅允许锚定参数**：lambda 参数列表中只允许普通锚定参数 `id` 或 `id : expr`，**不允许**声明可选参数（`.name: T = default`）、变参（`...args`）或隐式参数（`implicit`）。需要这些参数协议时，应将它们定义在接收 lambda 的具名函数接口或模板签名上。
- **裸标识符的含义**：参数列表中的裸 `id`（如 `|value| value + 1`）表示**省略该参数的类型标注**（由上下文目标类型推导），而**不是**一个 `Type` 参数声明。当周围没有足够的目标类型上下文来确定该参数类型时，必须显式写出 `id : expr`。
- **可选返回类型与主体形态**：返回类型 `-> expr` 可以显式写出以明确接口，也可以省略而由目标类型与主体表达式联合推导。主体既可以是单个表达式，也可以是带大括号的块表达式 `{ ... }`。
- **显式取指针与解引用**：通过 `expr.ref` 取得指向对象的指针，通过 `expr.*` 解引用；这是表达共享观察和后续可变访问的标准手段。

| 参数形态 | 具名 `fn` / `template fn` | `lambda` 表达式 |
|---|---|---|
| 锚定参数 `x: T` | 允许 | 允许 |
| 省略类型的锚定参数 `x` | 不允许（签名必须完整） | 允许（需上下文目标类型推导） |
| 可选命名参数 `.x: T = default` | 允许 | **禁止** |
| 变参 `...xs: meta.List<T>` | 允许（`where` 子句或对应签名） | **禁止** |
| 隐式参数 `implicit` / `implicit quote` | 允许 | **禁止** |

## 正式定义

### 创建与调用

1. **创建时刻与执行时刻的严格分离**
   对一个 lambda 表达式求值时，程序只执行**捕获计划**（取得所需外部位置及其依赖并构造环境），**绝不执行 lambda 主体**。主体的计算、输出、循环、错误传播以及显式参数绑定都推迟到该闭包被实际调用的时刻。
   捕获过程也不是将主体中的子表达式提前求值，而是定位主体引用的自由外部绑定或最小可独立投影位置，并在创建点取得它们的值或指针。

   | 生命周期时刻 | 实际发生的工作 | 绝不发生的工作 |
   |---|---|---|
   | 求值 lambda 表达式（创建） | 按捕获计划取得外部值或指针，建立环境并转移非 `Copy` 责任 | 不执行主体中的副作用、输出、循环或分支；不求值显式参数 |
   | 调用闭包 | 绑定本次传入的锚定参数，基于环境当前状态执行主体 | 不重新从最初的外围源变量补抓一份捕获 |
   | 环境离开作用域（销毁） | 按语义逆序清理环境中仍然持有的捕获责任 | 不为了清理而先执行一次主体 |

2. **默认按值捕获与资源能力**
   默认按值捕获使闭包的资源责任在创建点就完全确定，避免隐式借用与复杂推断之间的歧义：
   - **`Copy` 类型**：按值复制一份独立副本进入环境，外围原变量保持可用；后续对外围原变量的修改不会影响闭包内的副本。
   - **非 `Copy` 类型**：按值移动（move）进入环境，外围原位置在**创建闭包那一刻**即转为已移出状态，不再承担所有权，也不能在创建之后继续按值使用。
   - **不隐式调用 `Clone`**：即使被捕获类型实现了 `Clone`，捕获过程也绝不自动调用 `.clone()`。`Clone` 可能包含内存分配、计数更新或可观察副作用；需要保留原变量并让闭包持有独立副本时，必须在创建闭包前显式调用 `.clone()`。

3. **名称解析与遮蔽**
   lambda 的锚定参数、主体内部的 `let`/`var` 声明，以及主体内 `match`/`if ... is ...` 解构出的局部绑定，都会遮蔽外围作用域中的同名绑定。捕获分析严格基于名称解析结果，只收集真正指向外围作用域的**自由位置引用**；被局部遮蔽的同名标识符绝不触发外部捕获。

   特别注意同一顺序块中的初始化边界：在 lambda 主体内写 `let x = x + 1;` 时，右侧的 `x` 在新绑定生效前解析到外围作用域（触发外部捕获），而后续语句中的 `x` 解析到局部新绑定。

### 指针与观察

1. **显式指针捕获**
   当需要在闭包调用时观察外围变量在闭包创建之后的新值，或需要通过闭包修改外围状态时，应显式取得指针（`x.ref`）或视图并让闭包捕获该指针：
   - 捕获普通指针只复制指针表示并记录其真实目标依赖（可达关系）；
   - **不复制 pointee（所指对象）**；
   - **不延长所指对象的生存期**（见[逃逸](closure-environments.md#逃逸)）；
   - 后续在目标仍存活且满足访问契约的前提下，通过该指针解引用即可观察到合法修改后的最新内容。

2. **不自动降级为借用捕获**
   如果 lambda 主体直接引用外部变量 `x`（而非指向 `x` 的指针），编译器**不会**因为“主体看起来只是读了一下 `x`”就自动将按值捕获改成隐式借用捕获。
   这一规则保持了按值语义与显式共享语义的绝对边界：
   - 直接写 `x` 永远按值规则处理（`Copy` 则复制快照，非 `Copy` 则移动所有权）；
   - 共享观察或跨调用可变访问永远通过显式指针或视图表达；
   - 因此，读取一个非 `Copy` 对象的某个字段或调用其只读方法时，若直接写 `obj.inspect()` 而未先显式取指针 `let p = obj.ref; || p.inspect()`，仍按捕获 `obj`（或其可独立交付的最小字段）的规则检查，而不是悄悄借用 `obj`。

### 最小捕获位置

当 lambda 主体只访问外部聚合对象（如结构体或元组）中的某个成员时，不必总是把整个父对象移入环境。Flurry 规定按**最小可独立交付位置**进行捕获，但必须严格满足语义与资源健全性条件。

#### 1. 最小捕获分析的逐步判定流程

给定 lambda 主体中收集到的所有自由位置引用，捕获分析按以下五个步骤确定最终捕获集合：

1. **识别内建投影路径**：将每次自由引用拆解为“外围根绑定 + 零个或多个内建字段/元组投影步”（例如 `pair.left` 拆为根 `pair` + 路径 `[.left]`）。一旦遇到方法调用、用户自定义投影或任意函数调用，投影路径即在该调用的接收者或实参处截断。
2. **检验独立交付证明**：对每一条非空投影路径，向类型与资源层查询该字段能否从其父聚合中独立交付。判定必须同时核验：
   - 父聚合是否定义了整体 `Drop`（自定义整体 `Drop` 阻止拆分非 `Copy` 字段）；
   - 父聚合内是否存在跨字段类型依赖或不变式约束使该字段无法脱离整体；
   - 保持对象身份（object identity）、内存可达关系与剩余未捕获字段的清理顺序。
   若无法证明独立交付，则沿路径向父级回退，直到找到最小合法可交付祖先位置。
3. **投影树去重与父子合并**：把所有合法位置插入以根绑定为根的投影树：
   - 同一路径多次出现 -> 合并为单个节点，保留**首次出现的词法位置**；
   - 某祖先节点与后代节点同时出现（例如同时引用 `pair` 与 `pair.left`）-> **祖先吸收后代**，合并为单一祖先捕获，防止生成两份重叠的非 `Copy` 责任，词法位置取该组需求中最早出现的位置。
4. **校验取值方式与剩余状态**：对最终每个捕获叶节点检查是 `Copy` 复制还是非 `Copy` 移动，更新外围源位置的初始化/部分移动状态。若较宽捕获导致与外围后续代码冲突，则直接报错，**绝不通过隐式克隆或堆分配强行通过**。
5. **按首次词法顺序定序**：将最终存活的捕获节点按首次出现词法位置排序，形成闭包环境的语义字段次序。

#### 2. 捕获需求对照表

| 主体对外部位置的需求 | 捕获分析必须确认的事项 | 最终捕获结果 |
|---|---|---|
| 同一字段被读取多次（如 `p.x + p.x`） | 去重为同一个环境字段；主体内读取仍按控制流逐次执行 | 单一字段 `p.x` |
| 同一无整体 `Drop` 聚合的两个互不交叠字段 | 各自独立交付的合法性，以及父对象剩余字段的清理义务 | 分别捕获两个独立字段 |
| 某子字段与其整个父对象同时被引用 | 合并父子重叠需求，绝不生成两份相同责任 | 合并为父对象整体捕获 |
| 含整体 `Drop` 的结构体某非 `Copy` 子字段 | 无法独立拆出，回退到父对象并检查外围是否仍有冲突使用 | 捕获父对象（或冲突时拒绝） |
| 已取得的普通指针（随后在主体内解引用 `ptr.*`） | 捕获该指针及目标可达依赖；不额外复制 pointee 的值副本 | 捕获指针及其依赖 |
| 通过方法或函数调用才能获得的位置（如 `obj.get_left()`） | 按被调接口的真实参数与内存契约分析，不假装成内建字段路径 | 按调用实参位置捕获 |

### 捕获次序与闭包身份

1. **首次捕获词法次序**
   在完成位置去重与父子重叠合并之后，所有环境捕获按**在 lambda 主体中首次出现的词法顺序**排列，形成环境的语义字段次序。
   - 编译器可以自由优化运行时的物理内存布局（如按字段对齐要求重排字节偏移）；
   - 但已确认的依赖关系和可观察的逆序清理顺序必须严格忠实于语义字段次序（详见[清理](closure-environments.md#清理)）。

2. **非名义闭包类型**
   与按每个 lambda 表达式创建点合成唯一匿名名义类型的设计不同，Flurry **不会**仅因捕获值不同或函数体文本不同就制造新的名义闭包类型。
   - 闭包的类型由其环境上下文 `%c` 与函数主体签名 `F` 共同刻画；
   - 然而，两个拥有等价类型的闭包在运行时仍持有各自独立的环境值，调用时必须使用各自的实际捕获，绝不能因为类型等价就互换不同环境中的对象。

## 常见示例

### 数值捕获保存创建时的值

~~~flurry
test {
    var offset: u32 = 10;
    let add_offset = |value: u32| value + offset;
    offset = 20;
    println("{} {}", add_offset(1), offset);
}
~~~

输出 `11 20`。

`u32` 实现 `Copy`。创建 `add_offset` 时，环境取得了 `offset` 当时的副本 `10`。此后 `offset = 20` 仅修改外围局部绑定，不影响闭包环境内已保存的副本。

### 指针捕获观察后续修改

~~~flurry
test {
    var current: u32 = 10;
    let source = current.ref;
    let read_current = || source.*;
    current = 20;
    println("{}", read_current());
}
~~~

输出 `20`。

`source` 在创建 lambda 之前显式取得指向 `current` 的指针。闭包捕获的是指针 `source` 及其对 `current` 的可达依赖。在调用 `read_current()` 时，`current` 依然存活，且修改与读取之间存在明确的顺序，因此读到更新后的值 `20`。

### 创建闭包不执行主体

~~~flurry
test {
    let label: u32 = 7;
    let action = || {
        println("body {}", label);
    }
    println("created");
    action();
    println("finished");
}
~~~

输出 `created`、`body 7`、`finished`。

捕获 `label` 发生在创建 `action` 时，但主体中的 `println("body {}", label)` 必须等到 `action()` 被调用时才执行。若错误地将 lambda 主体当作初始化表达式提前求值，就会破坏这一可观察顺序。

### 创建时就移出非 Copy 捕获

~~~flurry
struct Ticket {
    number: u32,
}

fn finish(ticket: Ticket) {
    println("ticket {}", ticket.number);
}

test {
    let ticket = Ticket { number: 7 }
    let submit = || finish(ticket);
    submit();
}
~~~

输出 `ticket 7`。

`Ticket` 没有声明 `Copy`（只包含一个 `u32` 字段并不使自定义结构体自动成为 `Copy`）。`ticket` 的所有权责任在**创建 `submit` 时**即移入闭包环境，而不是等到调用 `submit()` 时才从外部局部位置拿走。调用 `submit()` 后，环境中的 `ticket` 被交付给 `finish`，因此不能再次以同一责任调用 `submit()`（详见[调用后的状态](closure-environments.md#调用后的状态)）。

下面的拒绝例验证了“创建时即移出”的边界：

~~~flurry
-- 拒绝：ticket 已在创建 submit 时移入环境，外围不能再次使用。
fn invalid_capture() {
    let ticket = Ticket { number: 8 }
    let submit = || finish(ticket);
    finish(ticket);
}
~~~

即使 `submit()` 尚未被调用（甚至永不调用），`ticket` 在创建 `submit` 的那一刻已经移出，紧随其后的 `finish(ticket)` 属于使用已移出值，必须在编译期拒绝。

### 一个字段可以独立进入闭包

接续上面的 `Ticket` 与 `finish`：

~~~flurry
struct Pair {
    left: Ticket,
    right: Ticket,
}

test {
    let pair = Pair {
        left: Ticket { number: 1 },
        right: Ticket { number: 2 },
    }
    let submit_left = || finish(pair.left);
    finish(pair.right);
    submit_left();
}
~~~

输出 `ticket 2`、`ticket 1`。

`Pair` 是没有整体 `Drop` 或跨字段不变式约束的普通聚合体，因此 `pair.left` 与 `pair.right` 可以独立交付：
- 创建 `submit_left` 时，最小捕获分析仅移出 `pair.left`；
- 此时 `pair` 作为整体已不再完整（不能再把整个 `pair` 传给需要完整 `Pair` 的函数），但 `pair.right` 仍保持持有状态，可以独立交给 `finish(pair.right)`；
- 最后调用 `submit_left()` 消费环境中的 `pair.left`。

### 父子重叠需求合并为单一捕获

接续 `Pair` 与 `Ticket`：

~~~flurry
fn consume_pair(pair: Pair) -> u32 {
    pair.left.number + pair.right.number
}

test {
    let pair = Pair {
        left: Ticket { number: 3 },
        right: Ticket { number: 4 },
    }
    let inspect_and_consume = || {
        let preview = pair.left.number;
        preview + consume_pair(pair)
    }
    println("{}", inspect_and_consume());
}
~~~

输出 `10`。主体先读取了子路径 `pair.left.number`，随后又按值消费了整个父对象 `pair`。投影树合并父子重叠需求，最终环境**只捕获一份 `pair`**，不会同时生成 `pair.left.number` 与 `pair` 两份冲突捕获；进入主体后，先从环境中的 `pair` 读出 `3`，再将整个 `pair` 移交给 `consume_pair` 得到 `7`，合计 `10`。

### 含整体 Drop 的聚合体与用户定义访问器（拒绝例）

1. **含整体 `Drop` 阻止拆分非 `Copy` 字段**：

~~~flurry
struct GuardedPair {
    left: Ticket,
    right: Ticket,
}

impl Drop for GuardedPair {
    fn drop(*self) {
        println("drop pair {} {}", self.left.number.*, self.right.number.*);
    }
}

-- 拒绝：GuardedPair 具有整体 Drop，不能只拆出 left 移入闭包而继续单独消费 right。
fn invalid_split_guarded() {
    let pair = GuardedPair {
        left: Ticket { number: 1 },
        right: Ticket { number: 2 },
    }
    let submit_left = || finish(pair.left);
    finish(pair.right);
    submit_left();
}
~~~

由于 `GuardedPair.drop` 需要完整对象，最小捕获分析无法为 `pair.left` 取得“独立拆出后剩余对象仍可合法清理”的证明，回退到整体捕获 `pair` 后又与下一行 `finish(pair.right)` 冲突，因而拒绝。

2. **用户定义访问器方法不自动获得内建字段分离证明**：

~~~flurry
struct Holder {
    left: Ticket,
    right: Ticket,

    fn left_number(*self) -> u32 {
        self.left.number.*
    }
}

-- 拒绝：left_number() 是用户方法而非内建字段路径，不能仅凭方法名拆离 holder.left。
fn invalid_method_split() {
    let holder = Holder {
        left: Ticket { number: 1 },
        right: Ticket { number: 2 },
    }
    let read_left = || holder.left_number();
    finish(holder.right);
    println("{}", read_left());
}
~~~

`holder.left_number()` 通过 `*self` 接收整个 `holder` 的指针视图，捕获分析必须按该方法的真实调用契约处理，而不能因为函数体内只读了 `self.left.number.*` 就把方法调用假装成内建字段路径。

### 显式克隆后再捕获

以下是独立例子，不依赖前面的 `Ticket` 定义：

~~~flurry
struct Ticket {
    number: u32,
}

impl Clone for Ticket {
    fn clone(*self) -> Self {
        println("clone {}", self.number.*);
        Self { number: self.number.* }
    }
}

fn finish(ticket: Ticket) {
    println("finish {}", ticket.number);
}

test {
    let original = Ticket { number: 7 }
    let captured = original.clone();
    let action = || finish(captured);
    finish(original);
    action();
}
~~~

输出 `clone 7`、`finish 7`、`finish 7`。

克隆清晰地发生在显式调用 `original.clone()` 处。`action` 仅取得 `captured` 的责任，而 `original` 继续归外围作用域所有。由于 `Clone` 实现可以带有副作用（如本例中的打印输出或内存分配），Flurry 不会将其隐藏在隐式捕获规则背后。

### 嵌套闭包在各自创建时取得环境

~~~flurry
test {
    var current: u32 = 3;
    let source = current.ref;
    let snapshot = || {
        let saved = source.*;
        || saved
    }
    let first = snapshot();
    current = 9;
    let second = snapshot();
    println("{} {}", first(), second());
}
~~~

输出 `3 9`。

**嵌套捕获分析**：
- 外层闭包 `snapshot` 捕获指针 `source`（指向 `current`）。
- 第一次调用 `snapshot()` 时读取 `current` 的当前值 `3` 到局部绑定 `saved`，并创建内层闭包 `|| saved`（按值复制 `3`）返回给 `first`。
- 随后 `current = 9` 更新外围存储，但 `first` 持有的是独立副本 `3`，不受影响。
- 第二次调用 `snapshot()` 创建了新的局部绑定 `saved`（值为 `9`）并构造全新的内层闭包返回给 `second`，绝不复用第一次的局部身份。

### 局部参数与内部绑定遮蔽外围变量

~~~flurry
test {
    let value: u32 = 100;
    let doubled = |value: u32| value + value;
    let shadowed_inside = || {
        let value = value + 1;
        value * 2
    }
    println("{} {} {}", doubled(4), shadowed_inside(), value);
}
~~~

输出 `8 202 100`。
- `doubled` 的参数 `value` 完全遮蔽了外围 `value`，因此 `doubled` 的捕获环境为空；
- `shadowed_inside` 内部 `let value = value + 1` 的右侧表达式仍解析到外围 `value`（触发对 `100` 的 `Copy` 捕获），随后新局部绑定 `value`（值为 `101`）遮蔽了捕获，最终返回 `202`。

### Lambda 的类型简写、显式返回类型与参数限制

~~~flurry
fn apply(value: u32, action: fn(u32) -> u32) -> u32 {
    action(value)
}

test {
    println("{}", apply(5, |value| value + 1));
}
~~~

输出 `6`。参数 `value` 的类型 `u32` 由目标参数 `action: fn(u32) -> u32` 推导得出。该 lambda 没有外部捕获，经空环境消去后直接接入普通 `fn(u32) -> u32` 目标。

显式标注返回类型可以使接口意图在局部直接可见：

~~~flurry
test {
    let accepted = |value: u32| -> bool {
        value <= 10
    }
    println("{} {}", accepted(7), accepted(12));
}
~~~

输出 `true false`。返回类型可以显式写出，但 lambda 参数列表仍只接受锚定参数；以下两种写法均会被拒绝：

~~~flurry
-- 拒绝：lambda 参数列表不允许声明可选参数。
fn invalid_lambda_optional() {
    let f = |.step: u32 = 1| step + 1;
    let _ = f;
}

-- 拒绝：无目标上下文时，裸参数名无法确定参数类型（裸 id 不是 Type 参数声明）。
fn invalid_lambda_untyped() {
    let f = |x| x;
    let _ = f;
}
~~~

需要默认参数、变参或隐式参数协议时，应将它们定义在接收闭包的函数接口或模板签名上。

### 部分移入闭包后原聚合体的剩余清理次序

当结构体没有整体 `Drop`，但各字段自身实现了 `Drop` 时，捕获其中一个字段仅移走该字段的责任；外围原绑定在离开作用域时，只按剩余存活字段的逆序执行清理，绝不重复清理已经移入闭包的字段：

~~~flurry
struct Trace {
    id: u32,
}

impl Drop for Trace {
    fn drop(*self) {
        println("drop {}", self.id.*);
    }
}

struct Duo {
    first: Trace,
    second: Trace,
}

fn consume_trace(t: Trace) -> u32 {
    t.id
}

fn partial_move_cleanup() {
    let duo = Duo {
        first: Trace { id: 10 },
        second: Trace { id: 20 },
    }
    let use_first = || consume_trace(duo.first);
    println("created closure");
    println("first {}", use_first());
    println("leaving scope");
}

test {
    partial_move_cleanup();
}
~~~

**逐步可观察输出**：
1. 创建 `duo`，此时 `duo.first` 与 `duo.second` 均由 `duo` 持有；
2. 创建 `use_first`：最小捕获分析仅移出 `duo.first`，打印 `created closure`；此时 `duo` 仅剩余持有 `duo.second`；
3. 调用 `use_first()`：`consume_trace` 消耗并在退出时销毁 `first`（输出 `drop 10`），随后打印 `first 10`；
4. 打印 `leaving scope`；
5. 函数退出时按局部声明逆序清理：`use_first` 的环境字段 `first` 已移出跳过；`duo` 仅清理仍持有的 `duo.second`（输出 `drop 20`）。

### 多次读取同一捕获字段与多分支引用去重

即使同一个外部字段在 lambda 主体的不同条件分支或循环体中被多次读取，捕获分析依然将其去重为单一环境字段，且以**首次出现的词法位置**决定其环境次序：

~~~flurry
struct Bounds {
    low: u32,
    high: u32,
}

test {
    let bounds = Bounds { low: 5, high: 15 }
    let clamp = |x: u32| {
        if x < bounds.low {
            bounds.low
        } else if x > bounds.high {
            bounds.high
        } else {
            x
        }
    }
    println("{} {} {}", clamp(2), clamp(10), clamp(25));
}
~~~

输出 `5 10 15`。虽然 `bounds.low` 与 `bounds.high` 在主体中各自出现两次，但投影树将其去重为两个独立 `u32` 副本字段 `[bounds.low, bounds.high]`，既不产生四个重复字段，也不把不需要的其他结构体成员一并搬入环境。

## 与 Rust / Zig / C / C++ 的关键差异

| 维度 | Flurry | Rust | C++ | Zig / C |
|---|---|---|---|---|
| 默认捕获方式 | 默认按值捕获（`Copy` 复制、非 `Copy` 移动）；观察外部状态显式传指针/视图 | 根据主体使用方式自动推断不可变借用、可变借用或移动；`move` 关键字强制按值取得 | 必须显式书写捕获列表（`[=]`、`[&]` 或逐项列举） | 无内建捕获语法；C 手动打包上下文指针，Zig 用结构体携带状态 |
| 字段级最小捕获 | 对可证明独立交付的内建投影执行最小捕获，保留依赖与整体 `Drop` 约束 | 支持不交字段捕获（Rust 2021 起），与借用规则协同 | 仅捕获整个局部对象或显式初始化捕获 `[x = obj.field]` | 手动选择装入结构体的字段 |
| 隐式克隆行为 | 绝不隐式调用 `Clone`，必须显式克隆后再捕获 | 移动非 `Copy` 捕获前需显式 `.clone()` | 按值捕获 `[=]` 会隐式调用类型的拷贝构造函数 | 按值拷贝或手动构造 |
| 捕获与资源检查整合 | 捕获计划直接参与源程序的移动、可达依赖与逆序清理验证 | 由借用检查器与移动语义统一检查 | 程序员需自行保障引用/指针捕获的生存期安全 | 资源生命周期与析构由代码显式管理 |

具体参考：
- Rust 的默认闭包捕获根据使用方式选择借用或移动，`move` 闭包强制相应的按值取得；Flurry 默认按值，需观察外部对象时显式传递指针或视图。C++ 有按值及按引用捕获形式；Flurry 不据此引入 C++ 捕获列表语法。[Rust capture modes](https://doc.rust-lang.org/reference/types/closure.html#capture-modes)、[C++ lambda capture](https://eel.is/c++draft/expr.prim.lambda.capture)
- C 可显式打包上下文并传给函数；Zig 可用结构体携带状态。Flurry 的捕获规则直接参与源程序的移动与清理检查。[C11 §6.7.6.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)、[Zig structs](https://ziglang.org/documentation/master/#struct)

## 运行时实现设计引导

1. **按捕获计划初始化环境字段**
   构造闭包时，按捕获分析生成的语义字段顺序逐项取得每个环境字段：
   - 对 `Copy` 字段执行合法的表示复制；
   - 对非 `Copy` 字段移交所有权，确保构造完成后原位置不再承担同一份清理责任。
2. **中途失败的局部清理**
   若环境构造在取得多个字段的过程中发生中途失败（例如某前置求值产生错误或提前退出），运行时必须**仅逆序清理已经完成取得的字段**，不得清理尚未取得的槽位。
3. **未调用环境与指针捕获**
   - 闭包主体即便从未调用，其环境在离开作用域时仍必须按逆序完成清理；
   - 捕获指针仅保存地址与依赖，绝不取得所指对象（pointee）的独占销毁权。
4. **部分移动后的剩余字段清理**
   当外围聚合体的某一独立字段在创建闭包时被移入环境后，外围作用域对剩余字段继续保持独立追踪，并在外围块退出时仅清理仍留存的未移出字段。

## 编译器实现引导

1. **作用域解析与自由位置识别**：解析 lambda 的锚定参数与主体内部声明，剔除被局部遮蔽的绑定，收集所有指向外围作用域的自由位置引用。
2. **构建投影路径与独立性证明**：将合法的内建字段投影规范化为“根绑定 + 投影路径”；对每条路径请求独立交付依据（核验整体 `Drop`、类型依赖与内存契约），不能独立交付的路径回退到最小合法祖先。
3. **投影树去重与合并**：使用投影树合并 `m` 条自由引用，在总路径长度为 `p` 时以 `O(p)` 的结构遍历完成登记与去重，处理父子路径覆盖，并记录每个最终捕获节点在主体中首次出现的词法位置及所需依赖。
4. **取值方式与资源状态检查**：检查每个捕获节点的 `Copy` / move 语义、外围剩余对象状态（支持部分移动后的剩余字段使用与清理）以及原位置的 `Drop` 义务更新。
5. **环境形成与主体重写**：按首次捕获词法次序生成有序语义环境与独立主体 IR，将主体中的自由外部位置引用重写为对应的环境字段访问。
6. **三阶段效果与依赖计算**：分别为闭包构造、主体调用和环境销毁计算内存效果、纯度及结果可达依赖。

### 关键实现禁忌与诊断验收矩阵

- **禁止以类型相同代替位置相同**：两个同类型局部绑定是不同存储实体，不得合并捕获。
- **禁止以字段偏移互异代替资源分离**：物理内存不重叠并不自动意味着满足整体 `Drop`、类型依赖或高层内存契约的分离条件；独立的分离证明另计。

| 验收测试类别 | 预期行为与诊断要求 |
|---|---|
| 同一捕获多次读取 | 合并为单一环境字段；多次读取仍按主体逻辑逐次执行 |
| 非 `Copy` 创建闭包后外围再用 | 编译拒绝，指出在 lambda 创建点已经移出该绑定 |
| 无整体 `Drop` 聚合体的独立字段捕获 | 仅移出目标字段；外围可继续使用其余字段，不可再整体交付父对象 |
| 父子重叠捕获 | 祖先吸收后代，不重复占有非 `Copy` 责任，按最早词法位置定序 |
| 指针捕获目标提前失效 | 编译拒绝，指明指针来源与目标局部存储结束位置 |
| 环境构造中途失败 | 仅逆序清理已经完成取得的字段，不触碰未取得槽位 |
