# 临时值与丢弃

**语言：** [English](../../../../docs/resource-management/temporaries.md) · 简体中文

## 概述

函数调用、运算符求值或构造表达式可以在没有命名绑定接收的情况下产生**临时值（temporary）**。同一条调用链或完整表达式可以合法地读取、投影或传递该临时值的视图，但把指向临时值的指针或视图保存到局部绑定中，**绝不会自动延长**临时 owner 的生存期。

因此，如果程序需要跨越语句边界持续使用某个对象的视图或指针，必须先为该 owner 建立明确的命名绑定，用词法作用域直接、透明地表达该资源需要存活到何处，而不是依赖隐式的临时对象生命期延长规则。

## 语法

~~~text
let_decl -> let pattern (: expr)? = expr (else block)?
wildcard_pattern -> _
reference -> expr.ref
application -> expr(argument*)
~~~

关于 `match` 表达式、`if ... is ...` 条件匹配以及可反驳模式的完整语法与控制流规则，见[模式匹配](../control-flow/pattern-matching/index.md)。

## 正式定义

### 完整表达式边界

凡是未被交付给具名 owner 绑定、未被存入存活聚合字段、也未被转交为函数返回值的临时清理责任，均在所属**完整表达式（full expression）**结束时按构造逆序执行清理。

不同语法构造对应的临时值存活范围如下表所示：

| 语法上下文 | 临时 owner 的存活终点 | 说明与边界约束 |
|---|---|---|
| `let` / `var` 初始化右侧 | 整个初始化语句完成时 | 保留整个右侧表达式及绑定建立期间所需的临时值；**不因**左侧保存了 `.ref` 或视图而延长到外层块 |
| 覆盖赋值语句 `lhs = rhs;` | 整个赋值动作完成时 | 保留 `lhs` 定位、`rhs` 求值、旧值清理与新值安装全过程所需的临时值 |
| 表达式语句 `expr;` | 该分号结束时 | 未被接收的拥有型结果立即在该表达式语句末尾清理 |
| 方法与函数调用链 `a().b().c()` | 整条调用链完成本次访问后 | 链中前序步骤产生的临时值在后续步骤读取完成前保持存活，随后在完整表达式末尾逆序清理 |
| 普通 `if` / `while` 的 `bool` 条件 | 进入选定分支正文**之前** | 条件求值产生的临时值在条件得出布尔结果后立即清理，不延续到分支体内部 |
| `match` 的匹配主体（scrutinee） | 整个 `match` 表达式结束时 | 作为匹配主体保留的临时值支撑实际模式匹配及所选臂的整个执行过程；但不能将指向该主体的视图逃逸到 `match` 之外 |
| `if ... is ...` / `while ... is ...` 的匹配主体 | 所选分支（或该次迭代体）结束时 | 相应支撑模式匹配与命中分支体内的访问；同样不得将指向临时主体的视图逃逸到外层作用域 |

#### 临时值与非正常退出

当完整表达式中的某个子表达式因为错误传播（`!`）、提前 `return`、循环控制流或效应中止而中途离开时：

1. 程序仅清理**已经完成构造且尚未转交出去**的临时责任（按构造逆序执行）；
2. 尚未开始构造或构造中途失败的对象不触发 `Drop`；
3. 若本次控制转移携带了返回值或错误载荷，该结果必须在所有退出清理动作执行完毕之后依然满足可达有效性。

### 丢弃已有位置与丢弃新值

通配符模式 `_` 的精确语义是**不建立按值绑定**。因此，将 `_` 置于赋值或声明左侧时，必须严格区分右侧是"已有位置"还是"新产生的值"：

| 场景 | 典型写法 | 是否移出/消耗已有绑定 | 是否执行右侧求值与副作用 | 清理时机 |
|---|---|---|---|---|
| 丢弃已有位置 | `let _ = existing;` | **否**——`_` 不触发对该已有位置的额外按值移出，`existing` 保持完整可用 | 若左侧模式匹配或右侧存在显式求值则正常执行 | `existing` 仍留在其原作用域绑定位置，按原声明逆序清理 |
| 丢弃新产生的拥有值 | `let _ = make_value();` | 不适用（无已有绑定） | **是**——右侧函数调用、内存效果与资源构造全部正常执行 | 新产生的无人接收的拥有值在当前完整表达式末尾立即执行清理 |
| 丢弃新产生且带错误/效应的结果 | `let _ = try_make()!;` | 不适用 | **是**——错误传播与效应照常生效 | 若成功返回拥有值，则在完整表达式末尾立即清理 |

关键规范边界：
- **`let _ = make_value();` 绝不等价于"删掉这次调用"**：新构造出而无人接管的拥有值背负着真实的清理责任，程序必须在完整表达式结束时兑现该责任；只有当编译器依据[运行时纯度](runtime-purity.md)与资源契约证明整个构造及清理均完全无外部可观察副作用时，才属于后端优化范畴，而非 `_` 本身的语言语义。
- **线性值禁止通配丢弃**：对于显式实现 `Linear` 的资源类型（见[Once、Clone、Copy](once-clone-copy.md#linear-与-once-的包含关系)），用 `_` 丢弃新产生的线性值或表达式语句直接忽略线性返回值会在编译期被直接拒绝（`E7409`）。

### 模式生成的代码

在 Flurry 中，模式视图（pattern view）的展开属于**编译期代码生成（elaboration）**。展开完成后，程序在运行时实际发生的访问、临时资源构造、控制流跳转以及清理顺序，一律以**实际生成后的程序**作为检查对象：

- 模式中的 `_` 仅表示"不为该子位置创建用户可见绑定"，**绝不能**静默删除为了给后续匹配臂或后续子模式提供判定依据而生成的视图计算步骤；
- 如果模式展开过程中为某个自定义视图协议构造了中间临时对象，该临时对象的清理同样严格服从所属匹配表达式的临时作用域与依赖检查。

#### 临时值与其他控制流构造的交互明细

为了避免在复杂嵌套表达式中对临时值的释放点产生歧义，规范对常见复合表达式给出逐项界定：

| 复合表达式形式 | 临时值的构造与清理顺序 | 关键注意事项 |
|---|---|---|
| 二元逻辑短路 `lhs and rhs` / `lhs or rhs` | 先求值 `lhs`；若短路则不求值 `rhs`；所有已构造的临时值在所属完整表达式结束时按构造逆序清理 | 若处于普通 `if` / `while` 条件中，所有已构造临时值在进入分支正文前清理完毕 |
| 块表达式 `do { stmt1; stmt2; tail }` | `stmt1`、`stmt2` 各自作为独立完整表达式在其分号处清理临时值；`tail` 中未转交为块结果的临时值在块退出时清理 | 块结果本身转交给外层接收表达式，归属外层完整表达式或外层绑定 |
| 带错误传播的调用链 `f(a()!, b()!)` | 按实参求值顺序构造临时值；若 `b()!` 触发错误传播，先逆序清理已经成功构造的 `a()` 临时结果，再执行作用域退出清理 | 不会清理尚未构造完成的 `b()` 或未进入调用的 `f(...)` 结果 |
| 结构体/元组字面量 `Pair { first: make_a(), second: make_b()! }` | `first` 字段在 `make_b()!` 失败时已成功构造但聚合尚未成型，因此仅清理已构造的 `first` 字段，不触发 `Pair` 整体 `Drop` | 完整遵循[自动清理](drop-elaboration.md#聚合责任与析构顺序)中的部分初始化失败契约 |
| 函数参数中的临时视图 `use_view(make_string().as_str())` | `make_string()` 产生的临时 `String` 在整个 `use_view(...)` 调用返回之前保持存活，随后在该完整表达式末尾清理 | `use_view` 若试图将收到的 `str` 返回并保存到跨语句绑定中，编译期直接拒绝 |

## 常见示例

首先定义一个带有可观察析构日志的类型 `Trace` 及其构造函数，供后续示例复用：

~~~flurry
struct Trace {
    id: u32,

    fn inspect(*self) -> u32 {
        self.id.*
    }
}

impl Drop for Trace {
    fn drop(*self) {
        println("drop {}", self.id.*);
    }
}

fn make_trace(id: u32) -> Trace {
    Trace { id: id }
}
~~~

### 在同一调用链中读取临时值

~~~flurry
test {
    let number = make_trace(1).inspect();
    println("number {}", number);
}
~~~

输出顺序依次为：
1. `drop 1`（`make_trace(1).inspect()` 整条初始化语句求值完毕，临时 `Trace` 在分号处立即清理）；
2. `number 1`（提取出的 `number: u32` 是独立值，不依赖临时 `Trace` 的存储）。

### 保存指针不延长临时 owner

~~~flurry
-- 拒绝：初始化语句结束后临时 Trace 已被清理，pointer 成为悬垂指针。
fn expired_temporary() {
    let pointer = make_trace(2).ref;
    println("{}", pointer.inspect());
}

fn named_owner() {
    let owner = make_trace(3);
    let pointer = owner.ref;
    println("number {}", pointer.inspect());
}
~~~

- 在 `expired_temporary` 中，`make_trace(2)` 产生的临时值仅存活到 `let pointer = ...;` 这一完整表达式结束；到下一行 `pointer.inspect()` 时目标已经析构，编译器在静态可达检查中拒绝该函数。
- 在 `named_owner` 中，`owner` 是当前块中的具名绑定，覆盖了 `pointer` 的后续使用。运行后输出 `number 3`，随后在退出 `named_owner` 时按逆序输出 `drop 3`。

### 两种通配丢弃的行为对照

~~~flurry
fn ignore_existing() {
    let value = make_trace(4);
    let _ = value;
    println("number {}", value.inspect());
}

fn ignore_created() {
    let _ = make_trace(5);
    println("after");
}
~~~

两段代码的输出截然不同：
- `ignore_existing`：`let _ = value;` 不产生按值绑定，也不移出 `value`。程序先输出 `number 4`，最后在函数退出时输出 `drop 4`。
- `ignore_created`：`make_trace(5)` 构造出一个无人接收的新 `Trace`，在 `let _ = make_trace(5);` 完整表达式末尾立即触发清理。程序先输出 `drop 5`，再输出 `after`。

### `match` 主体覆盖选定臂但不得逃逸

~~~flurry
test {
    make_trace(6) match {
        { id: 6 } => println("number 6"),
        _ => (),
    }
}
~~~

临时匹配主体 `make_trace(6)` 保持存活直到被选中的匹配臂执行完毕，因此先输出 `number 6`，随后在整个 `match` 表达式结束时输出 `drop 6`。

下面的反例展示了 `match` 主体的逃逸边界：

~~~flurry
-- 拒绝：不能把指向临时 match 主体的指针返回到 match 之外继续使用。
fn escape_match_scrutinee() -> u32 {
    let dangling: *u32 = make_trace(7) match {
        { id } as whole => whole.id.ref,
    };
    dangling.*
}
~~~

`match` 表达式结束时临时 `Trace` 被清理，返回给 `dangling` 的指针在分号后立即失效，因此被编译器拒绝。

### 普通 `if` 条件临时值在进入分支前清理

~~~flurry
test {
    if make_trace(8).inspect() == 8 {
        println("inside branch");
    }
}
~~~

输出顺序依次为 `drop 8`、`inside branch`。普通 `bool` 条件求值结束后，临时 `Trace` 在进入 `if` 分支正文之前即完成清理，避免在分支体中不必要地持有仅用于判断条件的临时资源（如锁守卫或缓冲区）。

### `if ... is ...` 匹配主体覆盖命中分支正文

与普通 `bool` 条件不同，当使用模式匹配条件 `if ... is ...` 时，作为匹配主体的临时值必须存活至整个选定分支执行完毕，从而支撑分支体中对匹配绑定的合法观察：

~~~flurry
struct Entry {
    tag: u32,
    label: String,
}

impl Drop for Entry {
    fn drop(*self) {
        println("drop entry {}", self.tag.*);
    }
}

fn make_entry(tag: u32) -> Entry {
    Entry { tag: tag, label: "ok".to_string() }
}

test {
    if make_entry(9) is { tag: 9, label } do {
        println("matched {}", label.as_str());
    }
    println("after if-is");
}
~~~

输出顺序依次为：
1. `matched ok`（在命中分支体中安全使用匹配绑定）；
2. `drop entry 9`（整个 `if ... is ...` 分支结束时清理剩余临时匹配主体）；
3. `after if-is`（继续执行后续语句）。

如果把指向该临时主体的视图带出 `if ... is ...` 之外，同样会在静态可达检查中被拒绝。

### 子表达式错误传播时仅清理已构造的临时值

~~~flurry
enum StepErr {
    Aborted,
}

fn try_trace(id: u32, fail: bool) -> !StepErr Trace {
    println("create {}", id);
    if fail {
        error StepErr.Aborted
    } else {
        Trace { id: id }
    }
}

fn pair_sum(a: Trace, b: Trace) -> u32 {
    a.id + b.id
}

fn run_chain() -> !StepErr u32 {
    pair_sum(try_trace(10, false)!, try_trace(11, true)!)
}

test {
    let _sum = run_chain()! {
        .Aborted => do {
            println("caught");
            0u32
        },
    };
}
~~~

执行 `run_chain()` 时：
1. 第一个实参 `try_trace(10, false)!` 成功构造出临时 `Trace { id: 10 }`（输出 `create 10`）；
2. 第二个实参 `try_trace(11, true)!` 输出 `create 11` 后抛出 `StepErr.Aborted`；
3. 错误传播路径在离开 `run_chain` 前，立即清理已成功构造且尚未交付给 `pair_sum` 的第一个临时实参（输出 `drop 10`），不会清理从未构造成功的 `11`；
4. 随后外层错误处理器捕获 `.Aborted` 并输出 `caught`。

### 边界反例：表达式语句中的临时视图保存与 `_` 丢弃差异

~~~flurry
fn read_text(s: str) {
    println("{}", s);
}

test {
    -- 合法：临时 String 在 read_text(...) 整条调用表达式结束前保持存活。
    read_text("inline".to_string().as_str());
}

-- 拒绝：临时 String 在 let view = ...; 分号处清理，下一行读取 view 非法。
fn dangling_str_view() {
    let view = "inline".to_string().as_str();
    read_text(view);
}
~~~

在需要跨语句使用 `str` 时，正确写法是先建立 `let owned = "inline".to_string();`，再由 `let view = owned.as_str();` 取得视图，使 owner 的词法生存期一目了然。

## 与其他语言的对比视角

| 语言 | 对应机制 | 与 Flurry 的语义差异 |
|---|---|---|
| Rust | 临时值生命期延长（Temporary Lifetime Extension） | Rust 对特定形式的 `let r = &temp();` 自动把临时值延长至外层词法作用域；Flurry 明确不提供隐式延长，要求通过具名绑定显式声明 owner 的生存期（参见 [Rust 临时生命期延长](https://doc.rust-lang.org/reference/destructors.html#temporary-lifetime-extension)） |
| C++ | 绑定到 `const T&` 或 `T&&` 的临时对象延长 | C++ 在特定引用绑定场景下延长临时对象生命周期，但经函数返回引用或成员函数调用时容易出现隐晦的悬垂边界；Flurry 通过统一的无延长规则保持心智模型简单一致（参见 [C++ 临时对象](https://eel.is/c++draft/class.temporary)） |
| C | 复合字面量与自动存储期对象 | C 中指向已结束自动对象的指针同样不能继续解引用，但缺乏编译期静态拒绝保证 |
| Zig | 显式局部绑定与 `defer` | Zig 依赖程序员显式定义局部值与清理安排；Flurry 在此基础上把临时责任及其可达依赖纳入统一的静态资源检查 |

## 运行时实现设计引导

1. **存储位置独立于语义范围**：临时值在机器层面可以分配在寄存器、栈帧槽位，或通过目的位置优化直接构造在最终接收者所在的存储中。无论物理存储位于何处，运行时行为都必须严格遵守其所属的完整表达式清理边界与责任转交点。
2. **转交即解绑原临时记录**：一旦临时值被按值交付给具名绑定、聚合字段或函数返回值，原本的临时清理记录立即失效，绝不再对该值重复执行清理。
3. **异常路径的精确清理**：发生错误传播或其他提前控制转移时，展开/清理逻辑只能兑现当前已经完整构造且仍由本表达式持有的剩余临时责任，绝不能对尚未构造完成或构造失败的槽位调用 `Drop`。

## 编译器实现引导

1. **在降级与归一化中保留源码语义边界**：将高级表达式降级并归一化为多条低层 IR 指令（例如把 `let x = f(g(), h());` 拆分为多次临时绑定与调用指令）时，编译器必须为所有产生的临时值保留它们在源码中所归属的完整表达式作用域 ID。绝不能因为一条初始化右侧被拆成多条 IR 语句，就让每条中间 IR 指令各自成为新的临时清理边界。
2. **通配符 `_` 的精确区分**：处理 `let _ = expr` 或解构中的 `_` 时，编译器必须区分右侧是"已有位置观察"、"带副作用的表达式求值"还是"新产生的拥有型结果"：
   - 仅省略该通配符模式本身不需要的用户绑定；
   - 不得提前把 `_` 等同于死代码删除；后续任何死代码消除（DCE）优化都必须经过[运行时纯度](runtime-purity.md)、资源清理责任和模式匹配依赖的完整检验。
3. **匹配主体的保活边传递**：对 `match` 与 `if-is` / `while-is` 的临时主体，编译器在控制流图中记录该主体的实际有效范围，并将其必要的保活依赖边自动传递到模式展开后生成的各个分支与清理块中；无需为模式视图的编译期 elaboration 额外发明一套独立的运行时所有权协议。
