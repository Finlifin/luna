# 18. 闭包、高阶函数与动态接口 dyn

**语言：** [English](../../../tutorial/18-closures-higher-order-functions-and-dyn.md) · 简体中文

高阶接口需要接收回调而不强加隐藏堆分配，而多态集合有时需要在同一个运行时接口后存放不同具体类型的值。Flurry 在不隐藏所有权和内存成本的前提下同时满足这两种需求：闭包携带显式环境类型（`%c fn(...)`），而动态分派始终通过 `dyn Trait` 和 `.dyn(Trait)` 显式开启。

## Lambda 与捕获语义

Lambda 表达式直接在表达式位置构造匿名可调用值。单表达式函数体紧跟在参数列表之后；多语句函数体使用 `{ ... }`（省略显式 `-> T` 返回类型标注时也可使用 `do { ... }`）：

```flurry
test lambda_forms {
    let add_one = |x: u32| x + 1;
    let zero_arg = || 42u32;
    let clamp_step = |x: u32, limit: u32| -> u32 {
        let next = x + 1;
        if next > limit { limit } else { next }
    };
    let _ = (add_one(1), zero_arg(), clamp_step(4, 3));
}
```

Lambda 参数**仅支持锚定形参**（`x` 或 `x: T`）；lambda 不能声明可选参数 `.name = default`、变参 `...xs`、`implicit` 或 `comptime` 参数。当上下文已确定预期签名时，诸如 `|x| x + 1` 的裸标识符可以省略类型标注（它们从不被当作类型参数）。

### 按值捕获与显式指针捕获

Flurry 在闭包创建时刻划出清晰边界：

- **`Copy` 值**在创建 lambda 时作为快照按值复制到闭包环境中。之后修改外层变量不会影响已捕获的副本。
- **非 `Copy` 值**在创建时刻立即**移动（move）**进闭包环境，即使该闭包从未被调用。Flurry 从不在捕获时隐式调用 `Clone`；如果需要副本，请在捕获前显式调用 `.clone()`。
- **实时观察或修改**始终显式表达：通过 `.ref` 捕获指针。闭包会记录对被指向对象的可达性依赖，且不能逃逸出该对象的生命周期。

```flurry
test capture_value_vs_pointer {
    var count: u32 = 10;
    let snapshot = |delta: u32| count + delta;

    let ptr = count.ref;
    let live_add = |delta: u32| do {
        ptr.* = ptr.* + delta;
        ptr.*
    }

    count = 20;
    println("snapshot={}", snapshot(5)); -- 15（捕获了 10）
    println("live={}", live_add(5));     -- 25（将 20 修改为 25）
    println("count={}", count);          -- 25
}
```

### 最小位置捕获与清理顺序

当 lambda 访问外层某个未实现自定义整结构体 `Drop` 的结构体字段时，Flurry 只捕获**最小可独立交付位置**：将 `pair.left` 移入闭包后，外层作用域依然可以继续使用 `pair.right`（同时禁止再对整个 `pair` 执行整值移动）。如果结构体实现了 `Drop`，拆分移出非 `Copy` 字段会被拒绝，因为 `Drop.drop(*self)` 需要完整的对象。

闭包环境的清理遵循三条确定性规则：

1. 去重后的捕获项按其在 lambda 体中**首次词法出现顺序**建立语义次序。
2. 当闭包离开作用域时，所有仍然存活的捕获项按语义次序的**逆序**析构——即使该闭包从未被调用。
3. 在调用过程中已被移出的捕获项会被标记为已移出，清理阶段自动跳过（不会二次析构）。

```flurry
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

fn consume(t: Trace) -> u32 {
    t.id
}

test closure_cleanup_order {
    let first = Trace { id: 1 }
    let second = Trace { id: 2 }

    -- 词法首次出现顺序：先 `first`，后 `second`。
    let action = || do {
        let out = consume(first); -- 调用期间移动并析构 `first`
        out + second.inspect()
    }

    let total = action();
    println("total={}", total);
    -- 作用域退出时仅析构 `second`（`first` 已被消费）。
}
```

第二次调用 `action()` 会在编译期被拒绝，因为调用后的环境状态已记录 `first` 被移出。

## 显式闭包环境（`%c fn(...)`）与高阶函数

每个闭包都具有显式带环境限定的函数类型：

| 类型形式 | 含义 | 可接收对象 |
|---|---|---|
| `fn(P) -> R` | 无环境可调用值（`%{} fn(P) -> R`） | 仅顶层函数与无捕获 lambda |
| `%{a: u32} fn(P) -> R` | 具体闭包环境 | 捕获等价环境结构的 lambda |
| `%c fn(P) -> R`（`where c: Type.vars.Closure`） | 环境参数化可调用值 | 同时接受有捕获与无捕获可调用值，且零堆分配 |

带捕获的 lambda 不会静默转换为普通 `fn(P) -> R`；Flurry 不会进行隐式堆装箱。高阶接口通过对环境 `c: Type.vars.Closure` 参数化来统一接纳它们。

### 回调契约与效果转发

跨越公开函数边界时，仅凭参数类型无法说明回调能否被多次调用、是否会私藏参数指针，以及会触发哪些内存效果。Flurry 用显式契约表达这些性质：

- `requires repeatable(f)`：`f` 的每一条正常返回和错误返回路径都完整保留其捕获项，允许再次调用。
- `requires nonescaping_args(f)`：`f` 不会在返回值、错误、捕获环境或外部存储中保留实参依赖——调用方因而可以安全借出局部变量的指针。
- `requires returns_only(f)`：实参依赖只允许沿 `f` 声明的返回路径传出，不进入 `f` 的环境或外部内存（`nonescaping_args(f)` 严格蕴含 `returns_only(f)`）。
- `f(value)'call_outcomes` 与 `&f(value)'call_view`：在规格层多态转发实际回调的内存效果与返回可达性，而不在规格期真正执行 `f`。

```flurry
pub fn apply(f: %c fn(T) -> U, value: T) -> &f(value)'call_view U
where
    T,
    U,
    c: Type.vars.Closure,
    outcomes f(value)'call_outcomes,
{
    f(value)
}

pub fn run_twice_on_local(seed: u32, f: %c fn(*u32) -> u32) -> u32
where
    c: Type.vars.Closure,
    requires repeatable(f),
    requires nonescaping_args(f),
{
    var local = seed;
    let first = f(local.ref);
    let second = f(local.ref);
    first + second
}
```

向 `apply` 传入纯回调时，`apply` 保持纯度；传入修改状态的回调时，`apply` 会准确转发其内存效果。

注意，闭包类型属于语言的嵌入层，不能作为用户 `impl` 块的主体（即使经由 `typealias` 也不允许）。如需为闭包实现 trait，请将其包裹在名义 `struct` 中。

## 显式类型擦除：`dyn Trait` 与 `.dyn(Trait)`

静态泛型在编译期为每个具体类型特化。当你需要运行时多态——例如异构列表、插件注册表或运行时选定的处理器——时，用 `.dyn(Trait)` 显式擦除具体类型，并以 `dyn Trait` 接口接收：

```flurry
trait Reading {
    fn read(*self) -> u32;
}

struct Gauge {
    value: u32,
}

struct FixedReading {}

impl Reading for Gauge {
    fn read(*self) -> u32 { self.value.* }
}

impl Reading for FixedReading {
    fn read(*self) -> u32 { 100 }
}

fn show_dynamic(reading: *dyn Reading) {
    println("reading={}", reading.read());
}

test dynamic_views {
    let gauge = Gauge { value: 27 }
    let fixed = FixedReading {}
    show_dynamic(gauge.ref.dyn(Reading));
    show_dynamic(fixed.ref.dyn(Reading));
}
```

### 表示、环境与所有权

动态接口主要有三种承载形式：

| 形式 | 物理尺寸 | 可否 `Copy` | 是否调用目标 `Drop` | 职责 |
|---|---|---|---|---|
| `*dyn Trait` | `2 * usize`（数据指针 + 分派指针） | 是 | 否 | 实现环境为空的借用视图 |
| `%c *dyn Trait` | `%c` 载体 + `2 * usize` 视图 | 取决于 `%c` | 否 | 所选 `impl` 依赖运行时上下文的借用视图 |
| `Box<dyn Trait, .A = A, .allocator = alloc>` | 拥有句柄 + 分派元数据 | 否（`Once`） | 是（经分派表析构并归还给 `alloc`） | 跨作用域传递的拥有型类型擦除值 |

类型擦除不削弱可达性检查：若 `local` 位于栈上，从函数返回 `local.ref.dyn(Reading)` 会在编译期被拒绝，因为该借用视图依然依赖 `local`。同理，转发带环境的动态视图会保留 `%c`：

```flurry
fn relay_reading(reading: %c *dyn Reading) -> %c *dyn Reading
where
    c: Type.vars.Closure,
{
    reading
}
```

### 动态兼容性规则

并非每个 trait 成员都能经由运行时分派表调用：

- **允许**：普通具体运行时方法，以及返回 `Self` 的方法（结果会利用分派表中的布局与清理元数据重新封闭回 `dyn Trait`，并安放在调用方提供的存储中——例如显式分配器容器或作用域内的局部结果槽，不执行隐式全局堆分配）。
- **禁止通过 `dyn Trait` 调用**：仅编译期方法（`^attrs.comptime_phase` / `comptime fn`）、带开放泛型子句参数的方法（`fn echo(*self, x: U) -> U where U`）、未固定的抽象关联类型，以及接收第二个 `*Self` 参数却无法证明两个 `dyn` 值隐藏相同具体类型的方法。

## 小结

- Lambda 写作 `|x| expr` 或 `|x| do { ... }`，仅支持锚定形参，在创建时按值捕获，并通过显式 `.ref` 指针观察修改。
- 闭包环境按词法首次出现次序的逆序清理，并自动跳过调用期已被移出的捕获项。
- 无捕获可调用值使用 `fn(P) -> R`，通用回调使用 `%c fn(P) -> R where c: Type.vars.Closure`，配合 `repeatable(f)`、`nonescaping_args(f)`、`returns_only(f)`、`'call_outcomes` 与 `'call_view` 表达精确契约。
- 使用 `.dyn(Trait)` 进行显式运行时擦除：`*dyn Trait` 是占 `2 * usize` 且可 `Copy` 的借用视图，`%c *dyn Trait` 携带非空实现环境，`Box<dyn Trait, ...>` 提供拥有型动态存储。

---

- **上一章：** [17. 偏特化、结构精度与一致性](17-specialization-and-coherence.md)
- **目录：** [教程目录](README.md)
- **下一章：** [19. 运行时依赖类型与 Allocator 范式](19-runtime-dependent-types-and-allocators.md)
- **权威文档：** [Lambda 与捕获](../docs/functions/lambdas.md) · [闭包环境、调用与清理](../docs/functions/closure-environments.md) · [函数值与高阶接口](../docs/functions/higher-order-functions.md) · [动态接口与环境](../docs/traits/dynamic-interfaces.md)
