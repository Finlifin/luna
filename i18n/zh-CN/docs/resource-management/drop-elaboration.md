# 自动清理

**语言：** [English](../../../../docs/resource-management/drop-elaboration.md) · 简体中文

## 概述

当一个持有清理责任的值离开其清理范围（词法作用域、完整表达式或聚合容器）时，Flurry 会自动执行确定性的清理动作以兑现它当前仍持有的责任。如果该值的责任此前已经被完整移交给别处，原位置不再执行清理；如果仅移出了聚合中的部分字段，程序就只清理尚未移出的剩余字段。

自动清理（`Drop`）绝不是纯粹的"后台内存回收细节"：用户自定义的 `Drop` 可以打印日志、刷新缓冲区、释放外部系统句柄，甚至读取作用域内仍然存活的其他对象。因此，规范必须明确规定清理的**确切执行次序**，同时强制保证清理所依赖的外部对象与运行环境在整个清理完成前保持有效。

## 语法

~~~text
drop_implementation -> impl Drop for expr clauses? { definition* }
drop_method -> fn drop(*self) block
~~~

- `Drop` 协议的接口返回类型固定为 `void`。
- `Drop` 的具体实现**不能**私自增加 `Drop` 接口未允许的可恢复错误返回或额外效应要求。

## 正式定义

### 局部责任与作用域退出

1. **词法声明逆序**：正常退出一个词法块或函数作用域时，程序严格按照局部绑定在该作用域内的**声明逆序（LIFO）**清理所有当前仍持有责任的值。
2. **覆盖赋值不改变次序**：对 `var` 绑定执行覆盖赋值会立即清理被替换的旧值，但新安装的值继续沿用该绑定**原有的词法声明位置**参与作用域退出清理，绝不重新排到清理序列的前端或末端。
3. **跳过空位**：编译器自动跳过处于未初始化或已移出状态的位置（及子字段）。
4. **非正常控制流由内向外展开**：执行 `return`、错误传播（`!`）、`break` 或 `continue` 离开一个或多个嵌套词法作用域时，程序按照实际跨越的作用域边界，严格**由内向外**逐层按声明逆序执行清理。
5. **最后一次读取不决定析构时机**：程序对某个具名局部变量的最后一次显式读取（last use）**不定义**其语义析构时机——值的语义析构点始终位于其所属词法作用域的退出边界。后端若想提前释放内存，仅在能够证明该提前操作完全保持所有可观察行为（包括用户 `Drop` 副作用、别名读取与外部同步顺序）的前提下，才可作为透明优化执行。

### 聚合责任与析构顺序

当一个完整聚合对象执行清理时，严格遵守以下三步次序：

1. **先执行用户 `Drop`**：若该类型定义了用户 `impl Drop`，首先调用 `Drop.drop(*self)`。
2. **再自动清理剩余已初始化字段**：用户 `Drop` 返回后，编译器继续自动清理对象内部当前仍处于已初始化状态的所有成员。
3. **成员内部一律逆序**：

| 聚合类别 | 成员自动清理次序 | 特殊说明 |
|---|---|---|
| 结构体（`struct`） | 按字段**声明逆序** | 若用户 `Drop` 内部合法移走了某个字段，后续自动字段清理自动跳过该字段 |
| 元组（`Tuple`） | 按元素位置**逆序**（从最后一个元素到第 0 个） | 同样仅清理未移出的元素 |
| 数组（`Array`） | 按元素下标**逆序**（从 `len - 1` 到 `0`） | 动态初始化失败时仅逆序清理已构造的前缀元素 |
| 枚举（`enum`） | 仅清理**当前活跃变体**的载荷 | 活跃变体若为聚合载荷，其内部继续按逆序清理 |

#### 关键聚合清理边界

- **用户 `Drop` 不隐式取消字段清理**：编写 `impl Drop for Bundle` 是在字段清理之前插入额外逻辑，绝不会自动跳过对字段的清理；只有当 `drop(*self)` 体内显式且合法地移走了某个字段的责任时，该字段才不再由自动清理重复处理。
- **部分初始化失败不调用完整对象 `Drop`**：当构造一个结构体、元组或数组的过程在中途因为错误传播或异常控制流失败时，程序仅按逆序清理**已经成功构造完成**的子字段或前缀元素。由于完整对象从未构造完成，编译器**绝不**调用该聚合类型自身的完整用户 `Drop`。即使底层代码生成采用了直接在目标存储上原地构造的优化，也必须严格保持这一分步构造与局部清理的可观察语义。
- **实现 `Drop` 的 `newtype` 禁止安全拆包跳过析构（DR-0021）**：对于显式实现了 `Drop` 的 `newtype`，`safe` 代码**禁止**通过 `value.as(Underlying)` 将其直接拆包回底层类型从而静默绕过 `Drop.drop`（编译器直接拒绝）。若确需放弃析构并提取底层表示，必须在具备表示可见性的定义模块内，依据显式受检清理契约或通过 `unsafe` / 显式 `forget` 原语处理。

### 清理也要满足访问前提

`Drop` 动作与普通语句一样，必须接受完整的内存访问与可达依赖静态检查：

1. **区分散落指针表示与解引用清理**：如果一个普通原始指针 `*T` 所指的目标已经失效，仅仅丢弃该 `*T` 指针槽位本身是合法的（因为指针的平凡清理不读取目标内存）；但是，如果一个持有指针或视图的结构体实现了会解引用该指针的用户 `Drop`，那么在执行该 `Drop` 的程序点上，目标存储**必须依然存活、已初始化且可读**。
2. **禁止为通过检查而重排可观察析构**：当固定的声明逆序或字段逆序清理无法满足某项访问依赖时（例如较晚清理的对象在其 `Drop` 中读取了较早已被清理的对象），编译器必须直接**拒绝**该程序。编译器**绝不能**为了凑合通过依赖检查而私自交换两个具有可观察行为的析构动作的执行顺序。

### 清理环境与控制流边界

1. **责任建立时固定证据与环境**：执行 `Drop` 所需的具体 trait 实现、分配器句柄（如运行时依赖类型的 `quote .allocator`）以及操作环境证据，均在**该值的清理责任最初建立之时**静态/动态固定，并随按值移动完整传递到新位置。销毁现场**绝不会**按名称重新查找另一个同名分配器或环境绑定；此外，类型视角转换（如向上转型或接口投影）也不会改变该对象已经建立的真实清理责任。
2. **错误与效应契约**：
   - 自动 `Drop` **不新增**可恢复错误返回通道（不会把原本无错误的函数变成 `!E`）；
   - `Drop` 可以执行接口允许且当前清理现场能够兑现的效应；返回 `void` 仅表示无普通返回值，绝不意味着 `Drop` 是纯函数或必然正常终止。
3. **效应 Handler 的嵌套清理顺序**：如果内部创建的资源在清理时需要某个外层效应 handler 提供能力，则该内部资源必须在所需 handler 环境仍然有效之时先行清理，随后才能结束 handler 自身的责任。
4. **挂起、取消与续延丢弃协议**：若清理过程可能遇到可挂起的效应（如异步 I/O 刷盘）、任务取消或被丢弃的定界续延（delimited continuation），程序必须具备能够保持清理环境并最终兑现剩余责任的显式控制协议。已经**开始执行**某个对象的 `Drop` 不等于该对象及其子字段的全部清理责任已经完成。

#### 退出边类型与清理范围对照表

不同控制流退出机制跨越的作用域边界各不相同，清理展开必须严格按实际退出的词法层次逐层生成：

| 退出机制 | 实际跨越的清理范围 | 清理执行顺序 | 返回值/错误载荷与清理的关系 |
|---|---|---|---|
| 块末尾正常落出（fallthrough） | 仅当前词法块 | 块内局部绑定按声明逆序 | 块尾表达式先求值并转交结果，再清理块内局部绑定，最后核验结果有效性 |
| `return expr` | 从当前点直至所在函数体最外层作用域 | 由内向外逐层按声明逆序 | 先求值 `expr` 并转交返回值，再逆序清理所有函数局部绑定与按值形参，最后核验返回值可达依赖 |
| 错误传播 `expr!` | 从失败点直至所在函数体最外层作用域 | 先清理当前表达式中已构造的临时值，再由内向外清理各层局部绑定 | 错误载荷转交出口后，在所有退出清理完成后依然必须有效 |
| `break` / `continue` | 从当前点直至目标循环体内部作用域 | 由内向外逐层按声明逆序（不清理循环外层绑定） | 若 `break` 携带循环值，先求值转交结果，再清理目标循环内局部绑定 |
| 覆盖赋值 `x = rhs` | 仅被覆盖的旧值（及 `rhs` 中的临时值） | `rhs` 求值完成后先清理 `x` 旧值，再安装新值 | 不改变 `x` 在词法作用域中的退出清理顺序 |
| 效应中止（abortive effect） | 从效应调用点直至对应 handler 边界内部所有作用域 | 由内向外清理直至接管该效应的 handler 内层，且在 handler 环境结束前完成 | 持有未消费 `Linear` 值时不得触发可能中止的效应 |

#### 用户 `Drop` 内部移出字段与二次防重复规则

用户自定义的 `fn drop(*self)` 拥有对 `*self` 的合法访问权，但它同样受位置树与责任状态机监管：
- 若 `drop(*self)` 仅通过指针读取字段（如 `println("{}", self.id.*)`），则 `drop` 返回后，所有仍处于已初始化状态的字段继续按声明逆序执行自动清理；
- 若 `drop(*self)` 通过受检移出或显式转移将某个非 `Copy` 字段的责任交给了外部接收者，编译器将该字段标记为已移出，后续自动字段清理跳过该字段，避免重复释放；
- `drop(*self)` 自身不能使仍需后续自动清理的兄弟字段进入悬垂状态（例如释放了后清理字段在 `Drop` 中还要读取的共享缓冲区）。

## 常见示例

### 局部绑定与聚合字段的逆序清理

~~~flurry
struct Trace {
    id: u32,
}

impl Drop for Trace {
    fn drop(*self) {
        println("drop {}", self.id.*);
    }
}

struct Bundle {
    first: Trace,
    second: Trace,
}

impl Drop for Bundle {
    fn drop(*self) {
        println("bundle");
    }
}

test {
    let outside = Trace { id: 0 }
    let bundle = Bundle {
        first: Trace { id: 1 },
        second: Trace { id: 2 },
    }
}
~~~

退出 `test` 块时，输出严格遵循以下顺序：

1. `bundle`（先清理后声明的 `bundle`，且先运行 `Bundle` 自身的用户 `Drop`）；
2. `drop 2`（`Bundle` 字段按声明逆序，先清理 `second`）；
3. `drop 1`（再清理 `first`）；
4. `drop 0`（最后清理先声明的局部绑定 `outside`）。

### 用户 `Drop` 中的未来读取同样要求目标保活

~~~flurry
struct PrintOnDrop {
    text: str,
}

impl Drop for PrintOnDrop {
    fn drop(*self) {
        println("{}", self.text.*);
    }
}

fn valid_cleanup() {
    let text = "hello".to_string();
    let observer = PrintOnDrop { text: text.as_str() }
}

-- 拒绝：push_str 可能导致重分配，使退出时 observer.drop 读取已失效字符缓冲区。
fn invalid_cleanup() {
    let text = "hello".to_string();
    let observer = PrintOnDrop { text: text.as_str() }
    text.push_str(" more");
}
~~~

- 在 `valid_cleanup` 中，`observer` 晚于 `text` 声明，退出作用域时先执行 `observer.drop` 读取 `text` 的字符缓冲区，再释放 `text`，完全满足访问前提。
- 在 `invalid_cleanup` 中，尽管后续显式语句从未再次提及 `observer`，但 `observer` 在作用域末尾必然触发 `PrintOnDrop.drop` 并解引用 `self.text.*`。由于 `text.push_str(" more")` 没有保持原字符分配不变的契约，潜在扩容会令原视图失效，从而破坏退出时 `observer.drop` 的读取前提。编译器因此拒绝 `invalid_cleanup`。

### 部分移出依据实际 `Drop` 的访问前提判定

~~~flurry
struct LabeledText {
    text: String,
    label: u32,
}

impl Drop for LabeledText {
    fn drop(*self) {
        println("label {}", self.label.*);
    }
}

fn take_text(value: LabeledText) -> String {
    value.text
}
~~~

`take_text` 将 `value.text` 移出作为返回值，留在局部参数 `value` 中的只剩下仍已初始化的 `label: u32`。退出函数时执行的 `LabeledText.drop` 仅读取 `self.label.*`，不访问已经移出的 `self.text`，因此该部分移出完全合法。如果后续修改 `LabeledText.drop` 使其也读取 `self.text.*`，编译器会在重新检查时立即拒绝 `take_text`。

### 构造失败仅清理已经建立的部分责任

继续沿用前面的 `Trace` 与 `Bundle` 定义：

~~~flurry
enum BuildErr {
    Refused,
}

fn make_trace(id: u32, fail: bool) -> !BuildErr Trace {
    if fail {
        error BuildErr.Refused
    } else {
        Trace { id: id }
    }
}

fn make_bundle(fail: bool) -> !BuildErr Bundle {
    let first = make_trace(1, false)!;
    let second = make_trace(2, fail)!;
    Bundle { first: first, second: second }
}

fn attempt_bundle(fail: bool) -> !BuildErr void {
    let bundle = make_bundle(fail)!;
}

test {
    attempt_bundle(true)! {
        .Refused => println("failed"),
    }
}
~~~

当 `fail` 为 `true` 时：`first`（`Trace { id: 1 }`）已构造成功，而 `make_trace(2, true)!` 触发错误传播。退出 `make_bundle` 时仅清理已建立的 `first`（输出 `drop 1`），不会调用未构造的 `Bundle.drop` 或 `second.drop`；随后错误沿 `attempt_bundle` 传播至错误处理器，输出 `failed`。

### 边界反例：声明逆序违反 `Drop` 依赖与禁止绕过 `newtype` `Drop`

~~~flurry
-- 拒绝：observer 早于 text 声明，退出时先释放 text 再执行 observer.drop，
-- 导致 PrintOnDrop.drop 读取已释放缓冲区；编译器不会私自交换析构顺序。
fn wrong_declaration_order() {
    var observer = PrintOnDrop { text: "" }
    let text = "hello".to_string();
    observer.text = text.as_str();
}

newtype GuardedFd = i32;

impl Drop for GuardedFd {
    fn drop(*self) {
        -- 在定义模块内通过底层受检接口释放底层描述符，不在 safe 代码中拆包 self.*。
        println("close guarded fd");
    }
}

-- 拒绝（DR-0021）：safe 代码禁止通过 .as(i32) 拆包实现 Drop 的 newtype 静默跳过析构。
fn leak_fd(fd: GuardedFd) -> i32 {
    fd.as(i32)
}
~~~

在 `wrong_declaration_order` 中，尽管 `observer.text` 在 `text` 之后才被赋值，但 `observer` 的清理位置固定在其声明处，因此按声明逆序会先销毁 `text` 再析构 `observer`，静态检查立即拦截这一悬垂析构。在 `leak_fd` 中，DR-0021 阻止通过 `.as(Underlying)` 绕过 `GuardedFd` 的析构契约。

### 嵌套循环中的 `break`、`continue` 与提前 `return` 清理顺序

~~~flurry
fn loop_cleanup_order(stop_at: u32) {
    let outer = Trace { id: 100 }
    var i = 0u32;
    while i < 3 {
        let iter_guard = Trace { id: i }
        if i == stop_at {
            println("returning at {}", i);
            return;
        }
        if i == 0 {
            let inner = Trace { id: 10 }
            println("continuing");
            i += 1;
            continue;
        }
        i += 1;
    }
}

test {
    loop_cleanup_order(1);
}
~~~

运行 `loop_cleanup_order(1)` 时，每条控制流边按实际离开的作用域由内向外精确清理：
1. `i == 0` 时命中 `continue`：依次输出 `continuing`、`drop 10`（最内层 `if` 块）、`drop 0`（当次循环体），**不会**清理循环外的 `outer`；
2. `i == 1` 时命中 `return`：依次输出 `returning at 1`、`drop 1`（当前循环体）、`drop 100`（函数最外层 `outer`）。

### 元组、数组与枚举活跃变体的逆序清理

~~~flurry
enum Payload {
    empty,
    pair(Trace, Trace),
}

test {
    -- 元组按元素位置逆序清理：先 drop 20，再 drop 10。
    let tup: Tuple<Trace, Trace> = (Trace { id: 10 }, Trace { id: 20 });

    -- 枚举仅清理当前活跃变体 pair，且内部按逆序先 drop 40，再 drop 30。
    let active = Payload.pair(Trace { id: 30 }, Trace { id: 40 });
    let inactive = Payload.empty;
}
~~~

退出该 `test` 块时：
1. `inactive` 处于 `empty` 变体，无载荷需要清理；
2. `active` 处于 `pair` 变体，按字段逆序依次输出 `drop 40`、`drop 30`；
3. `tup` 按元组位置逆序依次输出 `drop 20`、`drop 10`。

### 条件初始化与动态 Drop Flag 示例

~~~flurry
fn maybe_consume(consume_first: bool) {
    let first = Trace { id: 1 }
    let second = Trace { id: 2 }
    if consume_first {
        let moved = first;
        println("moved {}", moved.id);
        -- moved 在此 if 块结束时清理（输出 drop 1）。
    }
    println("after if");
    -- 退出函数时：second 始终静态确定需要清理（输出 drop 2）；
    -- first 仅在 consume_first == false 的路径上仍持有责任，
    -- 编译器为其生成最小条件标记，确保不会重复执行 drop 1。
}
~~~

当 `consume_first` 为 `true` 时，输出顺序为 `moved 1`、`drop 1`、`after if`、`drop 2`；当 `consume_first` 为 `false` 时，输出顺序为 `after if`、`drop 2`、`drop 1`。

### 效应 Handler 覆盖内部资源清理环境

~~~flurry
effect audit_log(code: u32) -> void;

struct AuditedHandle {
    id: u32,
}

impl Drop for AuditedHandle {
    fn drop(*self) {
        -- 内部 AuditedHandle 必须在 handler 作用域退出前先行完成 drop。
        println("release {}", self.id.*);
    }
}

fn scoped_with_handler() {
    (do {
        let handle = AuditedHandle { id: 7 }
        audit_log(handle.id)#;
        -- 块退出时先清理 handle，随后才结束外层 audit_log handler。
    })# {
        audit_log(code) => {
            println("audit {}", code);
            resume ()
        },
    };
}
~~~

内部资源的清理严格发生在 `do` 块结束、外层 `# { ... }` handler 仍保持活跃的时刻；handler 本身在内部资源全部兑现完责任后才退出，保证清理期间所需的环境证据始终有效。

### 跨作用域移动保留责任建立时的固定清理契约

当持有清理责任的对象从一个作用域或函数移动到另一个作用域时，其析构实现与关联的环境证据（例如运行时依赖分配器句柄）已经在构造时固定并随值一起迁移，不会因为目标作用域中存在同名变量而改变：

~~~flurry
struct ScopedResource {
    tag: u32,
}

impl Drop for ScopedResource {
    fn drop(*self) {
        println("release resource {}", self.tag.*);
    }
}

fn transfer_resource(res: ScopedResource) {
    let local_marker = Trace { id: 99 }
    -- 移动后 res 的清理责任归属 transfer_resource 的形参槽位，
    -- 退出时先按声明逆序清理 local_marker（drop 99），
    -- 再清理形参 res（release resource 5）。
    println("using {} with {}", res.tag, local_marker.id);
}

test {
    let res = ScopedResource { tag: 5 }
    transfer_resource(res);
    -- 原绑定 res 已移出，离开 test 时不再重复调用 release resource 5。
}
~~~

输出依次为 `using 5 with 99`、`drop 99`、`release resource 5`。

## 与其他语言的对比视角

| 语言 | 对应机制 | 与 Flurry 的语义差异 |
|---|---|---|
| Rust | 词法作用域与聚合 `Drop`（参见 [Rust 析构规则](https://doc.rust-lang.org/reference/destructors.html)） | 两者局部变量均按声明逆序清理；主要差异在于 Rust 的结构体字段按声明正序、数组按下标正序清理，而 Flurry 的结构体、元组与数组成员统一采用**逆序**清理，使内层与外层的构造/析构完全对称 |
| C++ | 类析构函数与成员析构（参见 [C++ 析构规则](https://eel.is/c++draft/class.dtor)） | C++ 在执行类析构函数体之后继续按声明逆序析构所有成员，与 Flurry 的聚合清理次序高度相近；区别在于 Flurry 静态跟踪部分移出并跳过已移出字段，同时将 `Drop` 读取纳入可达有效性检查 |
| C | 显式释放与 `goto cleanup` 惯用法 | C 依靠手工维护每条正常与错误退出路径的释放次序；Flurry 从静态维护的剩余责任自动生成全部退出边的清理序列 |
| Zig | `defer` / `errdefer`（参见 [Zig defer](https://ziglang.org/documentation/master/#defer)） | Zig 通过作用域语句显式注册清理动作；Flurry 的自动清理由值的实际剩余责任自动推导，无需在每个使用点手写重复的清理语句 |

## 运行时实现设计引导

1. **静态展开与条件初始化标记**：后端为每条正常与非正常退出路径生成确定有序的清理序列。对于编译期静态确定初始化状态的槽位，直接生成或省略对应 `Drop` 调用；仅当多条控制流分支导致某槽位处于"条件初始化"状态时，才在栈上分配最小初始化标记（drop flag）。初始化标记**只允许**在值成功交付或责任完整转移之后更新。
2. **三态清理状态机与挂起安全**：在涉及可挂起效应或异步取消的运行时中，一条清理责任至少必须区分三个状态：**未开始（Unstarted）**、**正在执行（Running）**与**已完成（Completed）**。若在清理中途发生合法挂起，运行时必须保存尚未兑现的剩余清理责任及其所需环境证据；若当前位置缺少支持挂起或丢弃剩余动作的控制协议，实现绝不能把该清理安排到可能中途丢弃剩余动作的执行点上。
3. **共享清理后缀优化**：为了控制多出口函数的代码体积膨胀，不同退出路径（如多个 `return` 或多处 `!` 错误传播点）可以跳转到同一个共享的清理后缀块，前提是各汇合入口处的**责任集合、初始化状态、环境证据和可观察清理次序**必须完全一致。

## 编译器实现引导

清理展开（Drop Elaboration）是 `safe` 静态检查流水线的核心环节，按以下六步执行：

1. **建立清理范围与责任表**：为每个局部绑定、临时值以及聚合子位置登记所属词法清理范围与初始责任记录。
2. **沿控制流同步责任变更**：在每次移动、覆盖赋值、部分移出与重新初始化处精确更新对应位置树节点的责任状态。
3. **按退出边生成逆序清理序列**：枚举每条正常退出边与非正常退出边（`return`、`!`、`break`、`continue`、效应中止），列出实际离开的清理范围，由内向外、按声明逆序展开清理动作。
4. **分解聚合清理**：对每个需要清理的聚合，先应用用户 `Drop` 的契约（若有），再对用户 `Drop` 执行完毕后仍处于已初始化状态的字段按逆序展开子清理。
5. **核验清理动作本身的前提**：逐条检查每个清理动作所需的内存访问权限、目标存活与初始化状态、允许的效应集合以及固定环境证据。
6. **执行清理后结果检查**：在所有离开作用域的清理动作执行完毕后，最后核验函数返回值、错误载荷以及所有逃逸到外层作用域的保留视图依然完全有效。

#### 在 NIR 层参与 `safe` 检查

自动清理动作**必须**在 **normalized IR（NIR）** 阶段显式展开并直接参与 `safe` 层的资源与内存检查，绝不能推迟到低层代码生成阶段才作为"后端细节"事后补入。对于跨模块或未内联的用户 `Drop` 实现，编译器直接消费该函数已交付的操作契约与效果摘要参与验证。

#### 诊断可追踪性要求

当某条隐式清理动作因目标已失效或前置条件被破坏而检查失败时，编译器诊断**不能**仅仅指向词法作用域末尾的右花括号 `}`，而必须同时指出三个关键位置：
- 导致未来清理前提被破坏的具体操作位置（如 `text.push_str(...)`）；
- 实际触发读取或访问的用户 `Drop` 方法与字段路径；
- 被依赖资源的来源位置及冲突的清理顺序原因。

#### 清理展开的关键回归验收清单

实现或重构清理展开与 NIR 资源检查时，以下七类边界用例必须全部覆盖并通过验证：

| 验收维度 | 预期行为 |
|---|---|
| 声明逆序与覆盖赋值 | 多次覆盖 `var` 绑定后，作用域退出仍按声明逆序清理，绝不按最后一次赋值时间重排 |
| 聚合逆序（结构体/元组/数组/枚举） | 先执行用户 `Drop`，再按字段/元素/下标逆序清理仍已初始化成员；枚举仅清理当前活跃变体 |
| 部分构造失败 | 构造聚合中途因 `!` 失败时，仅逆序清理已构造字段，绝不调用完整对象用户 `Drop` |
| 用户 `Drop` 未来读取保活 | 即使后续代码不再显式使用某绑定，其 `Drop` 读取的目标在作用域退出前仍不得失效 |
| 部分移出与 `Drop` 前提 | 用户 `Drop` 不读取已移出字段时允许部分移出；读取已移出字段且未恢复时编译期拒绝 |
| `newtype` 与 DR-0021 | `safe` 代码禁止用 `.as(Underlying)` 拆包实现 `Drop` 的 `newtype` 以跳过析构 |
| 固定环境与效应 Handler 嵌套 | 移动后仍沿用建立时固定的分配器/清理环境；内部资源在所需外层 handler 退出前完成清理 |
