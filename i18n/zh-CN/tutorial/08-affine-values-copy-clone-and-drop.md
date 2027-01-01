# 08. 仿射值、Copy / Clone 与确定性清理

**语言：** [English](../../../tutorial/08-affine-values-copy-clone-and-drop.md) · 简体中文

在 Flurry 中，任意时刻每个运行时值都由单一所有者持有。将值传入函数、赋给另一个绑定或从代码块返回时，除非该类型显式支持按位复制，否则所有权会随之转移。当所有者离开作用域时，Flurry 会按固定且确定的顺序执行清理，既不需要垃圾回收器，也不会隐式触发双重释放。

本章系统介绍 Flurry 的值语义模型：默认的 `Once` 仿射规则、移动与部分移动、重新初始化、`Copy` 与 `Clone` 的边界、正常路径与错误路径上的确定性 `Drop` 顺序，以及临时值和 `_` 丢弃的行为规则。

## 默认的 `Once` 仿射语义

默认情况下，Flurry 中的每个运行时值都满足 `Once` trait：它**最多被消费一次**；如果在离开词法作用域时仍处于存活状态，自动清理会履行它的收尾义务。将值从绑定中移出时，值本体与清理责任会一并转移到目标位置，源绑定则进入**已移出（moved-out）**状态：

```flurry
use std.prelude.*;

struct Ticket {
    number: u32,
}

fn redeem(ticket: Ticket) {
    println("redeemed #{}", ticket.number);
}

test affine_move_prevents_reuse {
    let ticket = Ticket { number: 7u32 }
    redeem(ticket);
    -- 编译期错误：`ticket` 已移入 `redeem`，不可再次使用
    -- redeem(ticket);
}
```

即使 `Ticket` 内部只有一个 `u32` 字段，用户自定义的 `struct`、`enum` 和 `newtype` 默认也**不会**隐式按位复制。所有按值传递的位置遵循同一套规则：

- 初始化另一个绑定（`let dst = src;` 或 `var dst = src;`），
- 按值作为实参传入函数、方法或闭包，
- 从代码块或函数返回，
- 放入结构体字面量、枚举载荷或赋值目标中。

“最多一次”限制的是**消费**，而非**观察**。在 `ticket` 被移出之前，你可以通过指针（`ticket.ref`）或 `*self` 方法任意多次观察它，相关规则将在[第 09 章](09-pointers-aliasing-and-reachability.md)展开。

### 资源能力层级

Flurry 用一条四层 trait 继承链刻画所有权与复制能力：

```text
Copy :- Clone :- Once :- Linear
```

- **`Linear`**：在每条退出路径上都必须被**恰好消费一次**，不能在离开作用域时静默丢弃。普通类型默认满足 `Once`（`Once` 细化自 `Linear`），因此只有在类型显式放弃自动清理时才直接使用 `Linear`（例如用 `impl Linear for TxToken {}` 声明的不可伪造事务令牌，离开作用域前未消费就会触发编译期错误）。
- **`Once`**：通过 `builtin` 中的通用实现成为所有普通类型的默认能力；最多消费一次，作用域结束时若仍存活则自动清理。
- **`Clone`**：通过 `.clone()` 显式复制。
- **`Copy`**：隐式按位复制底层表示；要求同时实现 `Clone`。

## `Copy` 与 `Clone`

当你需要把值交出去后源绑定仍可继续使用时，Flurry 将廉价的按位复制（`Copy`）与用户自定义的显式复制（`Clone`）明确区分开。

### 显式启用 `Copy`

内置数值类型（`i32`、`u64`、`f64`）、`bool`、`void`、`char`、`BitVec<N>` 以及普通指针 `*T` 都实现了 `Copy`。用户自定义类型必须通过 `derive` 或 `impl` 显式启用，而且由于 `Copy :- Clone`，实现 `Copy` 时必须同时具备 `Clone`：

```flurry
use std.prelude.*;

struct Point {
    x: i32,
    y: i32,
}

derive Clone, Copy for Point;

test copy_keeps_source_live {
    let origin = Point { x: 3i32, y: 4i32 }
    let copy = origin;
    println("{} {}", origin.x, copy.x);
}
```

`Copy` 传递会逐位复制底层表示，不调用任意用户代码。持有独占资源或实现了 `Drop` 的类型不能可靠地实现 `Copy`——哪怕它的每个字段（例如原始 `*u8` 指针和 `usize` 长度）单独看都是 `Copy`，按位复制也会制造出两个同时宣称拥有独占释放权的所有者。

### 使用 `Clone` 显式复制

`Clone` 是普通的 trait 方法（`expr.clone()`）。根据具体类型的契约，`.clone()` 可能分配一份独立的堆缓冲区（如 `String.clone()`），也可能递增引用计数（如 `Arc.clone()`）：

```flurry
use std.prelude.*;

struct Label {
    name: String,
    revision: u32,
}

impl Clone for Label {
    fn clone(*self) -> Self {
        Self {
            name: self.name.*.clone(),
            revision: self.revision.*,
        }
    }
}

test clone_creates_independent_copy {
    let first = Label { name: String.from_str("build"), revision: 1u32 }
    var second = first.clone();
    second.name.push_str("-v2");
    println("{} {}", first.name.as_str(), second.name.as_str()); -- 输出：build build-v2
}
```

调用 `.clone()` 会在保持源值有效的前提下产出第二个有效值，但除非该类型的契约明确承诺，否则不隐含“深拷贝隔离”的假设。

| 机制 | 传递后的源绑定状态 | 是否执行用户代码 | 适用范围 |
|---|---|---|---|
| 移动（`Once`） | 已移出（重新初始化前不可使用） | 否 | 所有非 `Copy` 类型 |
| 隐式 `Copy` | 保持已初始化且可继续使用 | 否（按位复制） | 标量、`*T` 以及未实现 `Drop` 的显式 `Copy` 类型 |
| 显式 `Clone` | 按 `Clone` 契约保持有效 | 是（`expr.clone()`） | 实现了 `Clone` 的类型 |

## 部分移动与重新初始化

编译器按**字段粒度**追踪初始化状态，不会因为移出一个字段就把整个结构体一概作废。其余仍处于已初始化状态的字段可以继续访问，已移出的字段也可以直接重新写入新值：

```flurry
use std.prelude.*;

struct Message {
    header: String,
    body: String,
}

fn replace_header(input: Message) -> Message {
    var msg = input;
    let old = msg.header;
    println("replacing: {}", old.as_str());
    -- 此时 `msg.header` 已移出，`msg.body` 仍保持已初始化。
    -- 直接写入新的 `String` 会重新初始化 `msg.header`，不会对 `old` 触发 `Drop`。
    msg.header = String.from_str("v2");
    -- 两个字段均已重新初始化，`msg` 可以作为一个整体返回。
    msg
}
```

两条规则保证了部分移动既安全又实用：

1. **解构时按字段区分 `Copy` 与移动**：在 `let Job { active, payload, ... } = job;` 中，`active: bool` 这类 `Copy` 字段会被复制（`job.active` 仍处于已初始化状态），而 `payload: String` 这类仿射字段会被移出。
2. **契约驱动的 `Drop` 交互**：为结构体实现 `Drop` 并**不会**一刀切地禁止部分移动。编译器会检查 `Drop.drop(*self)` 实际读取了哪些字段：若 `Drop.drop` 只读取 `self.label.*`，则移出 `value.text` 后无需重新初始化；若 `Drop.drop` 需要读取 `self.text`，则必须在清理前将 `value.text` 恢复为已初始化状态，否则编译期报错。

条件分支中的移动在整体使用聚合体前必须收敛一致：如果 `if` 的某个分支移出了 `pair.first` 且未重新初始化，在 `if` 之后返回整个 `pair` 会在编译期被拒绝。

## 确定性 `Drop` 顺序

实现 `Drop` trait 即可在值离开作用域时执行自定义清理逻辑。`Drop.drop(*self)` 始终返回 `void`，不能向所在作用域的错误行中引入新的可恢复错误：

```flurry
use std.prelude.*;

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
        println("drop bundle");
    }
}

test drop_order_locals_and_fields {
    let outside = Trace { id: 0u32 }
    let bundle = Bundle {
        first: Trace { id: 1u32 },
        second: Trace { id: 2u32 },
    }
}
```

`drop_order_locals_and_fields` 退出时，清理严格按以下确定顺序执行：

1. `drop bundle`（`bundle` 声明晚于 `outside`，且 `Bundle.drop` 先于其字段运行），
2. `drop 2`（`bundle.second` 先于 `bundle.first` 清理——按字段声明逆序），
3. `drop 1`（接着清理 `bundle.first`），
4. `drop 0`（最后清理 `outside`）。

Flurry 在所有作用域与聚合类型上一致贯彻这一逆序规则：

| 语言结构 | 清理顺序 |
|---|---|
| 代码块中的局部绑定 | 按绑定声明顺序逆序清理 |
| 因 `return`、`!`、`break`、`continue` 退出的嵌套作用域 | 从最内层退出作用域逐层向外 |
| `struct` | 先执行自定义 `Drop.drop(*self)`，再按声明逆序清理剩余已初始化字段 |
| `Tuple<...>` / `Array<T, N>` | 按索引逆序清理（从 `N - 1` 递减至 `0`） |
| `enum` / `?T` / `!E T` | 仅清理当前激活变体或载荷（`null` 为无操作） |

### 覆盖赋值与固定清理槽位

`var` 绑定的清理次序由其**声明顺序**永久固定，不会因后续重新赋值而改变。执行覆盖赋值 `target = rhs` 时严格遵循四个步骤：

1. 先完整求值 `rhs`。
2. 如果 `rhs` 失败退出（例如通过 `!` 向上传播错误），`target` 原先持有的值保持**完好无损**，不会提前被清理。
3. 如果 `rhs` 求值成功且 `target` 当前仍持有存活值，立即对旧值执行 `Drop`。
4. 将新值装入 `target`，并继续沿用 `target` 原本的作用域退出清理槽位。

### 构造中途失败的路径

如果聚合体在构造过程中途失败退出，自动清理**只会**释放已经完成构造的局部绑定和临时值，不会调用外层聚合体自身的 `Drop`：

```flurry
use std.prelude.*;

enum BuildErr {
    Refused,
}

fn make_trace(id: u32, fail: bool) -> !BuildErr Trace {
    return error BuildErr.Refused while fail;
    Trace { id: id }
}

fn make_bundle(fail: bool) -> !BuildErr Bundle {
    let first = make_trace(1u32, false)!;
    let second = make_trace(2u32, fail)!;
    Bundle { first: first, second: second }
}
```

调用 `make_bundle(true)` 时，错误退出路径只会因 `first` 展开而输出 `drop 1`；因为 `second` 与 `Bundle` 从未完成构造，既不会输出 `drop 2`，也不会执行 `drop bundle`。

## 临时值与 `_` 丢弃

未绑定的临时值存活至其所在完整表达式结束（例如语句末尾的分号，或 `match` / `if ... is` 分支结尾）。对临时值取 `.ref` 或构造视图**不会**延长它的生命周期；若视图需要跨语句存活，必须先用 `let` 显式绑定所有者。

通配符 `_` 不会创建新绑定，因此其清理时机取决于右侧是**已有存储位置**还是**新产生的临时所有者**：

```flurry
use std.prelude.*;

fn make_trace(id: u32) -> Trace {
    Trace { id: id }
}

test wildcard_existing_vs_fresh {
    let existing = make_trace(1u32);
    let _ = existing; -- 既不移动也不清理：`existing` 继续存活至作用域结束。

    let _ = make_trace(2u32); -- 新产生的所有者未绑定：在此分号处立即清理。
    println("still running, existing={}", existing.id);
}
```

输出顺序为：`drop 2`、`still running, existing=1`、`drop 1`。写 `let _ = expr;` 时始终完整求值 `expr`（保留其副作用与清理逻辑），并在语句边界立即清理新产生的所有者。

## 小结

- 运行时值默认满足 `Once`（最多消费一次，作用域结束时自动清理）。
- `Copy`（要求 `Clone`）启用隐式按位复制，对用户自定义类型必须显式选择；`Clone` 则是显式方法调用，是否共享底层存储或重新分配由其契约决定。
- 部分移动按字段粒度追踪初始化状态，支持直接重新初始化，并依据自定义 `Drop` 实际访问的字段进行检查。
- 局部绑定、结构体字段、元组和数组均按声明或索引逆序执行确定性 `Drop`，结构体先执行 `Drop.drop(*self)` 再清理字段；构造中途失败时仅清理已完成构造的部分。
- `let _ = fresh()` 会在分号处立即清理未绑定的临时值，而 `let _ = existing` 既不移出也不提前清理 `existing`。

---

**上一章：** [07. 模块组织、可见性与内置测试](07-modules-packages-and-tests.md) · **目录：** [教程首页](README.md) · **下一章：** [09. 指针、顺序别名与可达性追踪](09-pointers-aliasing-and-reachability.md)

**权威参考：**
- [Once、Clone、Copy](../docs/resource-management/once-clone-copy.md)
- [移动与初始化](../docs/resource-management/moves-and-initialization.md)
- [自动清理](../docs/resource-management/drop-elaboration.md)
- [临时值与丢弃](../docs/resource-management/temporaries.md)
