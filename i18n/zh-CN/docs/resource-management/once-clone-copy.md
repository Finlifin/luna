# Once、Clone、Copy

**语言：** [English](../../../../docs/resource-management/once-clone-copy.md) · 简体中文

## 概述

在 Flurry 的资源模型中，**消耗（consume）**一个值意味着把该值及其清理责任交付给另一个位置，或者通过清理动作正式结束它所承担的责任。对于非 `Copy` 值，一旦发生按值交付，源位置即刻转为已移出状态，不能再次交付同一个值。

当程序需要继续使用已有数据时，Flurry 提供三条语义清晰的路径：

1. **按值克隆（`Clone`）**：通过显式调用 `.clone()` 按类型的自定义契约产生新值，同时保留源值；
2. **按位复制（`Copy`）**：当类型显式具备 `Copy` 能力时，在按值交付位置自动复制其表示并保留源值；
3. **间接观察与修改（指针 `*T`）**：当只需要读取或原地修改现有对象而不转移所有权时，直接通过[指针与访问](pointers.md)操作目标。

此外，当某类关键资源（如事务令牌、必须提交的凭证、不可静默泄漏的协议状态）要求**必须且恰好**被显式消费一次、禁止离开作用域时隐式清理时，类型通过实现 `Linear` 来收紧默认的 `Once` 仿射边界。

## 语法

~~~text
trait_bound_decl_clause -> id :- expr
impl_trait_def -> comptime? unsafe? final? impl (':' id)? not? expr for expr clauses? { (assoc_decl | definition | statement)* }
derive_def -> derive expr for expr clauses?
clone_call -> expr.clone()
~~~

- 复合正向 trait 约束使用 `+` 连接（例如 `where T :- Copy + Eq`）。
- `impl`、trait 继承、一致性与 `derive` 的完整语义见[Trait](../traits/index.md)与[派生](../traits/derivation.md)。

## 正式定义

### 能力层次总览

Flurry 的四个核心资源能力 trait 构成严格的偏序层次：

```text
Linear  <--  Once  <--  Clone  <--  Copy
(恰好一次)    (至多一次)   (显式复制)   (隐式按位复制)
```

| Trait | 语义契约 | 隐式作用域清理（自动丢弃） | 显式 `.clone()` | 隐式按位复制 | 默认提供范围 |
|---|---|---|---|---|---|
| `Linear` | 在每条可返回路径上**恰好消费一次** | 禁止（离开作用域未消费报 `E7409`） | 禁止 | 禁止 | 所有类型均满足 `Linear`（默认被 `Once` 强化；显式 `impl Linear` 撤销 `Once`） |
| `Once` | **至多消耗一次**（仿射边界） | 允许（按剩余责任自动 `Drop`） | 视实现而定 | 视实现而定 | `builtin` 通过 `impl Once for T where T {}` 默认提供给所有非显式线性类型 |
| `Clone` | 显式构造另一个满足类型契约的合法值 | 允许 | 允许 | 视实现而定 | 须显式 `impl Clone` 或 `derive Clone` |
| `Copy` | 按值交付时直接复制物理表示，不隐式运行用户克隆算法 | 允许 | 允许（继承自 `Clone`） | 允许 | 仅内建数值、布尔、普通指针等内建类型默认提供；用户名义类型须显式 `impl`/`derive` |

### `Once` 与按值交付

运行时值默认遵循 `Once` 的**仿射（affine）**使用边界：每个值至多被按值消耗一次，但**不要求**每个值都必须由程序员手动消费。这一设计借鉴自仿射类型理论——通过静态限制消耗次数，编译器无需垃圾回收即可在编译期确定每份资源的唯一归属，从源头避免重复释放与悬垂引用。当一个 `Once` 值在未被移出的情况下离开其清理范围时，自动清理机制会自动兑现它当前仍然持有的全部责任。

#### 按值交付与观察规则

1. **非 `Copy` 交付**：用非 `Copy` 值初始化另一个按值绑定、作为按值实参传入函数或作为返回值转出时，均将该值连同其可达依赖与可转移责任一并移交给目标位置，源位置随之变为**已移出**状态。
2. **禁止重复消耗**：对已移出位置执行读取、再次移出或二次销毁同一份责任，均在编译期被拒绝。
3. **观察不计入消耗**：`Once` 限制的是"按值消耗次数"，不限制消耗前满足内存契约的观察次数。通过指针读取或观察现有对象不会凭空创造出另一份 owner；经指针修改对象内容也仍受对象与方法契约约束。

#### `builtin` 中的默认 `Once` 提供机制

`builtin`（`builtin.resources`）通过默认泛型实现为所有可隐式清理的类型统一提供 `Once`，无需为标量、指针、结构体、元组、可选值或错误结果逐一枚举重复实现：

~~~flurry
pub trait Linear {}
pub trait Once :- Linear {}
impl Once for T where T {}

fn forward(value: T) -> T where T :- Once { value }
~~~

关于该默认实现的三条重要边界：
- 用户定义的结构体、枚举、元组、`?T` 与 `!E T` 自动获得 `Once`（除非其显式声明或包含 `Linear` 成员）；
- `Once` **不授予** `Clone` 或 `Copy`，也**不替代**对内部字段或载荷的实际清理检查：非 `Copy` 值依然只能按移动规则交付；
- 对于 `?T` 与 `!E T`：空值 `null` 没有载荷需要清理；存在值（present）、成功分支（ok）或错误分支（error）在交付时仅转移当前活跃分支中实际存在的清理责任。

#### `!E T` 与 `?T` 的非破坏性观察协议

错误限定类型 `!E T` 通过 runtime trait `ErrorResultOps<T, E>` 提供 `inspect` 与 `inspect_err` 方法：它们接收整个结果的按值所有权，在命中的分支（成功分支或错误分支）把内部载荷的指针交付给回调观察，随后原样返回该分支及其完整载荷，从而在不要求载荷具备 `Copy` 的前提下支持链式观察：

~~~flurry
struct Ticket { valid: bool }
struct Failure { retryable: bool }

fn check_ticket(ticket: *Ticket) { assumes ticket.valid.*; }
fn check_failure(failure: *Failure) { assumes failure.retryable.*; }

fn check(value: !Failure Ticket) -> !Failure Ticket {
    value.as(ErrorResultOps<Ticket, Failure>).inspect(check_ticket)
        .as(ErrorResultOps<Ticket, Failure>).inspect_err(check_failure)
}
~~~

该协议的资源与内存边界如下：
1. **不要求 `Copy`**：`Ticket` 与 `Failure` 均可以是任意非 `Copy` 甚至持有堆资源的仿射类型。
2. **至多一次回调**：每次调用最多执行一次回调，未命中的另一分支直接跳过回调；原载荷的清理责任随返回值完整继续向下游传递。
3. **回调环境的确定性清理**：无论回调是否被实际触发，回调闭包自身捕获的环境都按普通资源规则正常清理（未调用时同样必须正确释放捕获环境，见[闭包环境、调用与清理](../functions/closure-environments.md)）。
4. **回调指针逃逸约束**：回调经 `*Ticket` 或 `*Failure` 执行的操作仍须严格遵守内存契约，不能借此把局部载荷地址逃逸到超出当前观察范围的更长生命周期中。

#### Runtime 与 Comptime 同名双 Trait 策略

可选类型 `?T` 同样在 runtime 侧通过 `OptionalOps<T>` 提供对应方法。在编译期（`comptime`）上下文中，`meta` 内置包提供对应的 `comptime trait`：`ComptimeOptionalOps<T>` 与 `ComptimeErrorResultOps<T, E>`：

| 特性维度 | Runtime 侧（`OptionalOps<T>` / `ErrorResultOps<T, E>`） | Comptime 侧（`ComptimeOptionalOps<T>` / `ComptimeErrorResultOps<T, E>`） |
|---|---|---|
| 方法命名 | `map`、`inspect`、`is_some`、`is_ok` 等 | **完全同名**（不添加 `comptime_` 前缀），在 comptime 上下文中由编译器优先选择 |
| 接收者语义 | 普通按值或 runtime 指针 `*self` | 遵循 **comptime 值引用语义**，不使用 runtime 指针（comptime 没有指针） |
| 回调参数形态 | 观察回调接收 runtime 指针（如 `*T`） | comptime 回调直接接收值 |

### `Clone`

`Clone` 通过显式方法调用 `.clone()` 产生另一个满足类型契约的合法值，同时保证源值按实现契约保持合法可用。

理解 `Clone` 时必须避免三个常见误区：

1. **共享与独立由具体实现契约规定**：两份值之间的内存共享关系、新堆分配、内存效果以及结果的可达依赖，完全由该类型的 `Clone` 实现契约决定。
2. **`Clone` 不等价于"深拷贝且互不相干"**：一个 `Clone` 实现可以复制内部指针（产生共享同一外部目标的视图副本），也可以分配全新的独立缓冲区（如 `String.clone()`），还可以通过引用计数或共享管理协议递增持有责任（如共享句柄）。因此，编译器和调用方不能仅从"调用了 `.clone()`"推导出两个值的所有可达资源互不相交。
3. **含内部依赖的聚合不能盲目逐字段克隆**：如果一个聚合内部同时包含 owner 与指向该 owner 缓冲区的视图（例如同时持有 `String` 与 `str`），简单地逐字段调用 `.clone()` 会复制出新 `String` 与指向**旧 `String` 缓冲区**的 `str`——逐字段克隆**不会**自动把旧指针重写为指向新缓冲区。具体实现必须显式重建内部视图关系，或者在契约中明确交付真实的共享外部依赖。

### `Copy`

`Copy` 表明该类型的按值交付可以通过**合法的表示复制（representation copy）**完成。当初始化绑定、覆盖赋值、按值传参或函数返回需要交付一个 `Copy` 值时，编译器直接复制其底层表示并保留源位置的已初始化状态，不隐式调用任意用户自定义的 `clone` 方法。

#### `Copy` 的核心规范边界

1. **与 `Clone` 和 `Once` 的关系**：能力继承链为 `Copy :- Clone :- Once`。尽管 `Copy` 是 `Clone` 的子 trait，但隐式复制动作具有独立于显式 `.clone()` 的语言契约——它必须仅由表示复制构成，不引入隐藏分配、I/O 或管理状态变更。
2. **内建提供 vs 显式声明**：内建数值类型（`i8`..`i128`、`u8`..`u128`、`f32`/`f64`、`usize`/`isize`、`bool`、`char` 等）与普通指针 `*T` 按各自定义提供 `Copy`。**用户名义类型必须显式书写 `impl Copy` 或 `derive Copy`**；"所有字段都可 `Copy`"仅仅是 `derive Copy` 的静态检查前提，而不是自动授予名义类型 `Copy` 能力的规则。
3. **禁止复制独占终结责任**：复制操作不得重复一份独占清理责任。一个包装类型哪怕在物理布局上只包含一个可复制的原始指针字段（如底层堆缓冲区的唯一所有权句柄），只要它承担释放该分配的独占责任，就不能仅凭"字段是 `*u8`"就声称该包装可 `Copy`。
4. **复制视图的依赖语义**：复制指针或视图（如 `str` 或 `*i32`）会原样保留真实的目标可达依赖；复制动作既不会让新副本取得目标的释放权，也不会自动保证目标内容此后不再变化。

### 三种按值动作的精确对照

| 动作 | 源位置状态 | 目标位置与责任 | 对外效果与副作用 |
|---|---|---|---|
| **非 `Copy` 交付（Move）** | 立即转为已移出 | 取得原值、真实依赖与可转移责任 | 按真实操作记录，不自动释放目标资源，不触发用户 `clone` |
| **`Copy` 交付** | 保持完整可用 | 取得合法表示副本，完整保留目标依赖 | 纯表示复制，不隐式执行用户克隆算法 |
| **显式 `Clone` 调用** | 按实现契约保持合法 | 取得新值及其实际共享或独立责任 | 按所选实现契约计入读取、分配、错误处理与管理状态变化 |

### `Linear` 与 `Once` 的包含关系

在 Flurry 的资源子类型关系中，每一个值都可以恰好被按值交付一次，因此**所有值都满足 `Linear`**。`Once` 作为 `Linear` 的子 trait（`Once :- Linear`），在"恰好消费一次"的基础上额外授予了"允许在离开作用域时自动清理/丢弃"的宽松权限。

#### 泛型边界中的默认 `Once` 与显式 `Linear`

- **默认泛型参数假设 `Once`**：书写 `where T` 时，Flurry 在资源使用规则上默认假设 `T :- Once`，因此泛型函数体可以忽略参数、覆盖变量或在异常路径上自动清理 `T`。
- **撤销默认 `Once` 假设**：显式书写 `where T :- Linear` 会撤销默认的 `Once` 假设，要求函数体在**每一条可返回路径**上恰好消费一次按值接收的 `T`。由于 `Once :- Linear`，同一个声明 `where T :- Linear` 的函数既能接收普通 `i32` 或 `String`，也能接收必须显式提交或销毁的线性事务令牌：

~~~flurry
struct Token { id: u32 }
impl Linear for Token {}

fn transfer(value: T) -> T where T :- Linear { value }
~~~

- **向上传递与类型擦除限制**：如果一个泛型上下文只知道 `T :- Linear`（未证明 `T :- Once`），则**不能**将按值 `T` 交给要求默认仿射泛型（`where U`）的函数，也**不能**将其擦除到 `Any`（因为 `Any` 的持有者可能隐式丢弃它）。只有当上下文已知 `T :- Once` 或其子 trait 时，才允许隐式清理。

#### 显式 `Linear` 类型的排斥与传染规则

1. **互斥排斥**：为类型显式声明 `impl Linear for Token {}` 表示该资源必须由程序显式消费，因此自动**排除**默认的 `Once` 实现，同时也**排除** `Clone`、`Copy` 和 `Drop`。
2. **拥有型复合类型自动继承**：凡是按值拥有 `Linear` 字段、元素或载荷的复合载体——包括结构体、枚举、元组、可选值 `?Token`、错误结果 `!E Token` 以及按值捕获 `Token` 的闭包——均自动继承线性义务，不能被隐式丢弃。
3. **非拥有型指针不传染**：普通指针 `*Token` 并不拥有所指向的 `Token`，因此 `*Token` 依然保持普通的 `Copy` / `Once` 能力，其读取与解引用受普通可达性与存活契约约束。

#### 合法的线性消费方式与安全封装边界（DR-0020 / DR-0021）

对于一个存活的线性值，以下四种动作构成合法消费：

1. **按值传参**给另一个接收线性参数的函数；
2. **作为返回值**移交出当前函数；
3. **移入另一线性载体**（如装入结构体字段、枚举变体或按值捕获到线性闭包中）；
4. **对线性结构体执行完整字段解构**（例如 `let Token { id } = tok;`，将其拆解为普通非线性字段以正式终结该结构体的线性义务）。

为防止外部模块通过模式解构或新类型转换绕过库作者精心设计的线性协议，Flurry 强制执行两条模块封装规则：

- **DR-0020（按值解构可见性与完整列举）**：对拥有型结构体执行按值解构时，要求该结构体的**全部物理字段**在当前模块均可见；且对 `Linear` 结构体**禁止**使用 `...` 或静默省略任何字段，必须显式完整列举所有物理字段。仅当模式带 `as whole` 保留整体绑定，或是对 `*S` 执行纯观察模式匹配时，才允许省略私有字段（因为外层线性义务仍完整保留，未被拆毁）。
- **DR-0021（线性 `newtype` 的包装与拆包权限）**：对实现 `Linear` 的 `newtype`，通过 `.as(Newtype)` 构造包装值或通过 `.as(Underlying)` 拆包还原底层类型，**仅限该 `newtype` 的定义模块及其子模块内执行**。外部模块无法借助 `.as(...)` 凭空伪造或私自销毁跨模块的线性 `newtype` 令牌，必须通过定义模块公开的构造与消费 API（如 `commit(token)` / `rollback(token)`）完成生命周期闭环。

#### 触发 `E7409` 的非法线性用法

以下五类行为均违反线性消费契约，在编译期统一以诊断错误 **`E7409`** 拒绝：

| 非法场景 | 示例形式 | 拒绝原因 |
|---|---|---|
| 未消费离开作用域 | 块结束或提前 `return` 时线性绑定仍存活 | 线性义务未被显式终结 |
| 条件分支仅一侧消费 | `if cond { finish(tok); }` 另一侧未消费 | 合流后并非所有路径都恰好消费一次 |
| 使用 `_` 或 `...` 丢弃 | `let _ = tok;` 或 `let Token { ... } = tok;` | 通配符与省略号不能静默销毁线性义务 |
| 表达式语句丢弃返回值 | `make_token();` | 未接管新产生的线性返回值 |
| 覆写存活线性变量 | `var t = make_token(); t = make_token();` | 覆盖赋值无法隐式 `Drop` 存活的旧线性值 |

#### 线性值与代数效应的交互

在持有尚未消费的线性值期间：
- 允许读取已预先交付的 `direct_passing` 环境槽位（不涉及控制流中止或栈帧挂起）；
- 凡是**可能中止（abort）或挂起（suspend）**的效应请求与带效应函数调用，必须先将当前作用域内所有存活的线性值合法交付或消费掉，防止控制流一去不返导致线性义务永久悬空。完整规则见[效应 ABI](../algebraic-effect-and-delimited-continuation/effect-abi.md)。

## 常见示例

### 非 `Copy` 值交付后不可再读取

~~~flurry
struct Ticket {
    number: u32,
}

fn finish(ticket: Ticket) {
    println("{}", ticket.number);
}

test {
    let ticket = Ticket { number: 7 }
    finish(ticket);
    -- 拒绝：再次执行 finish(ticket) 会重复交付已移出的值。
}
~~~

尽管 `Ticket` 仅包含一个 `u32` 字段，但它并未显式声明 `Copy`，因此编译器按仿射移动规则处理 `finish(ticket)`。调用结束后 `ticket` 已移出，不能再次传参或读取。

### 显式派生 `Clone` 与 `Copy`

~~~flurry
struct Point {
    x: i32,
    y: i32,
}

derive Clone for Point;
derive Copy for Point;

test {
    let first = Point { x: 3, y: 4 }
    let second = first;
    println("{} {}", first.x, second.x);
}
~~~

派生检查确认 `Point` 的全部字段均具备 `Clone`/`Copy` 且与整体资源契约相容。赋值 `let second = first;` 执行按位表示复制，`first` 与 `second` 各自持有独立的内联字段并保持可用。

### `Clone` 保留共享外部目标

~~~flurry
struct NumberView {
    pointer: *i32,

    fn read(*self) -> i32 {
        self.*.pointer.*
    }
}

impl Clone for NumberView {
    fn clone(*self) -> Self {
        Self { pointer: self.pointer.* }
    }
}

test {
    var number = 3i32;
    let first = NumberView { pointer: number.ref }
    let second = first.clone();
    number = 4i32;
    println("{} {}", first.read(), second.read());
}
~~~

程序输出 `4 4`。`NumberView.clone` 复制了指向 `number` 的指针，`first` 与 `second` 都依赖同一个外部 `number`，彼此之间并不互相依赖对方的局部槽位；写入 `number = 4i32` 后，两个视图都读取到最新值。

### 泛型重复交付必须显式提供 `Copy` 证据

~~~flurry
fn duplicate(value: T) -> Tuple<T, T>
where T :- Copy
{
    (value, value)
}
~~~

在泛型函数体中，同一按值参数被交付两次要求编译期已知 `T :- Copy`。若移除 `where T :- Copy`，第二次按值交付立即在定义点被拒绝；同时需要注意，在开放的泛型约束中，编译器不能仅因为"尚未看到 `Copy` 实现"就自动把其当作"证明了 `T` 不是 `Copy`"。

### 线性事务令牌与编译期拒绝边界（`E7409`）

~~~flurry
struct TxToken {
    tx_id: u64,
}

impl Linear for TxToken {}

fn begin_tx(id: u64) -> TxToken {
    TxToken { tx_id: id }
}

fn commit_tx(tok: TxToken) {
    let TxToken { tx_id } = tok;
    println("committed {}", tx_id);
}

fn valid_tx() {
    let tok = begin_tx(101);
    commit_tx(tok);
}

-- 拒绝（E7409）：分支仅在一侧消费 tok，另一侧未消费即离开作用域。
fn invalid_branch_tx(should_commit: bool) {
    let tok = begin_tx(102);
    if should_commit {
        commit_tx(tok);
    }
}

-- 拒绝（E7409）：不能用通配符 _ 静默丢弃线性值。
fn invalid_discard_tx() {
    let _ = begin_tx(103);
}
~~~

在 `commit_tx` 中，由于当前模块可见 `TxToken` 的全部物理字段，`let TxToken { tx_id } = tok;` 完整解构出普通的 `u64`，合法终结了线性义务。而在两个反例中，未在所有路径消费或试图通配丢弃线性值均在编译期以 `E7409` 被拦截。

### 含内部依赖聚合的正确 `Clone` 实现

如前所述，对同时持有 owner 与内部视图的聚合，简单逐字段克隆会让新副本的视图继续指向**旧 owner 的堆缓冲区**。正确做法是在 `Clone.clone` 中先克隆 owner，再在新 owner 的堆缓冲区上重建视图：

~~~flurry
struct OwnedSlice {
    storage: String,
    view: str,
}

impl Clone for OwnedSlice {
    fn clone(*self) -> Self {
        let cloned_storage = self.storage.clone();
        let cloned_view = cloned_storage.as_str();
        Self { storage: cloned_storage, view: cloned_view }
    }
}

test {
    let original = do {
        let s = "flurry".to_string();
        let v = s.as_str();
        OwnedSlice { storage: s, view: v }
    }
    let copy_item = original.clone();
    println("{} {}", original.view, copy_item.view);
}
~~~

如果此处误写为 `Self { storage: self.storage.clone(), view: self.view.* }`，则 `copy_item.view` 将依赖 `original.storage`；一旦 `original` 先于 `copy_item` 清理，编译器会在可达依赖检查中精准拦截该错误，防止悬垂读取。

### 线性 `newtype` 与跨模块封装（DR-0021）与线性字段传染

~~~flurry
mod ledger {
    pub newtype Receipt = u64;
    impl Linear for Receipt {}

    pub fn issue(id: u64) -> Receipt {
        -- 合法：定义模块内部允许使用 .as(Receipt) 包装线性 newtype。
        id.as(Receipt)
    }

    pub fn settle(receipt: Receipt) {
        -- 合法：定义模块内部允许使用 .as(u64) 拆包以终结线性义务。
        let raw = receipt.as(u64);
        println("settled {}", raw);
    }
}

struct PendingBatch {
    receipt: ledger.Receipt,
    count: u32,
}

-- PendingBatch 因按值持有线性字段 receipt 而自动继承 Linear 义务，
-- 不能在离开作用域时隐式清理，也不能覆写或用 _ 丢弃。
fn finish_batch(batch: PendingBatch) {
    let PendingBatch { receipt, count } = batch;
    println("batch count {}", count);
    ledger.settle(receipt);
}

-- 拒绝（DR-0021）：ledger 外部模块禁止通过 .as(u64) 绕过 settle 拆包线性 newtype。
fn bypass_settle(receipt: ledger.Receipt) -> u64 {
    receipt.as(u64)
}
~~~

`PendingBatch` 未显式书写 `impl Linear`，但因其包含按值线性字段 `ledger.Receipt` 而自动成为线性载体。在 `finish_batch` 中，通过完整解构提取出 `receipt` 并交给 `ledger.settle(receipt)`，在所有路径上精确消费一次；而 `bypass_settle` 试图在定义模块之外使用 `.as(u64)` 销毁线性令牌，直接触发 DR-0021 编译期拒绝。

### 边界反例：泛型的默认 `Once` 与 `Linear` 向上传递

~~~flurry
-- 默认泛型参数假设 T :- Once，因此函数体允许直接忽略 value。
fn drop_any(value: T) where T {
    -- value 离开作用域时按 Once 自动清理。
}

-- 拒绝：U 只承诺 U :- Linear，不能按值交给默认要求 Once 的 drop_any。
fn illegal_forward(value: U) where U :- Linear {
    drop_any(value);
}

-- 合法：指针 *U 不拥有 U，本身满足 Copy 与 Once。
fn inspect_linear_ptr(ptr: *U) -> *U where U :- Linear {
    ptr
}
~~~

这组对比清楚地划出了 `Linear` 与 `Once` 的泛型界限：凡是未显式写 `:- Linear` 的普通类型参数都自带隐式清理权限，因此无法接管仅满足 `Linear` 的按值实参；而指向线性类型的普通指针 `*U` 不承担消费义务，仍可自由复制与传递。

## 与其他语言的对比视角

| 语言 | 对应机制 | 与 Flurry 的语义差异 |
|---|---|---|
| Rust | `Copy` 与 `Clone` trait（参见 [Rust Copy](https://doc.rust-lang.org/std/marker/trait.Copy.html)、[Rust Clone](https://doc.rust-lang.org/std/clone/trait.Clone.html)） | 两者同样区分隐式按位复制（`Copy`）与显式自定义克隆（`Clone`），且 `Clone` 不强制深复制；Flurry 在此之上通过 `Linear` 与默认 `Once` 把线性资源（禁止静默丢弃）作为一等能力纳入核心类型层次 |
| C | 结构体按值赋值 | C 的结构体赋值始终按位复制底层表示，不为持有资源句柄的指针自动转移释放责任或阻止源位置二次使用 |
| C++ | 复制构造函数与移动构造函数 | C++ 的复制与移动行为由用户自定义构造函数实现；Flurry 的普通非 `Copy` 交付是语言内建的仿射状态转移，不隐式运行任意移动构造代码，且静态禁止继续使用已移出位置 |
| Zig | 普通值复制 | Zig 默认允许任意值按位复制，所有权与防重复释放依赖库协议与人工约定；Flurry 在语言静态分析层提供 `Once`/`Linear`/`Copy` 交付保证 |

## 运行时实现设计引导

1. **物理传输与零额外擦除**：`Copy` 可直接降码为寄存器复制或按布局内存复制；`move` 在机器层面完全可以采用相同的物理传输指令，区别仅在于静态语义上清理责任只保留在目标位置。运行时**无需**为了表达"已移出"而额外清零或擦除源槽位的物理字节。
2. **保留 `Clone` 的完整副作用语义**：`Clone` 必须按已解析的具体实现正常生成调用。分配失败、引用计数增减、闭包捕获环境操作以及潜在的清理行为均属于该调用的真实契约，优化器不能把任意 `.clone()` 误当作可随意消除或合并的纯按位复制。
3. **线性契约零运行时开销**：`Linear` 消费检查完全在编译期静态完成（含跨分支消费一致性检查与 `E7409` 报错），不会为线性值本身增加任何运行时标志位或析构调度开销。

## 编译器实现引导

对程序中的每一次按值交付操作，编译器按以下五步统一处理：

1. **核验源状态**：验证源位置在当前控制流路径上完整持有满足类型契约的合法值。
2. **分类交付方式**：查询当前环境中是否已成立 `T :- Copy` 证据；若成立则执行表示复制，否则执行仿射/线性移动交付。
3. **更新源位置**：若为 `Copy`，保持源位置原有已初始化状态不变；若为移动，将源位置（或对应子字段节点）标记为已移出。
4. **建立目标状态**：在目标位置安装值、真实可达依赖以及可转移的清理/线性责任，完整保留原来源区域身份。
5. **同步清理计划**：更新后续词法退出与异常退出路径的自动清理序列，确保只清理当前仍持有的 `Once` 责任，同时核查所有 `Linear` 责任在退出前已全部清零。

### 派生检查与诊断质量要求

执行 `derive Clone` 或 `derive Copy` 时，编译器先按字段收集各字段的能力与资源条件，再对聚合整体核验不变量。当聚合字段之间存在交叉依赖（如某字段是指向另一字段内部缓冲区的视图）时，逐字段通过检查**不代表**整体派生合法。当派生或交付检查失败时，编译器诊断应当明确指出真正原因——例如重复独占清理责任、未重建的内部依赖目标、缺失 `Copy` 能力或违反 `Linear` 消费约束（`E7409`）——而不仅仅笼统地输出"不能复制"。
