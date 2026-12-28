# 30. 渐进契约与 `verified` 形式化验证

**语言：** [English](../../../tutorial/30-progressive-contracts-and-verified-code.md) · 简体中文

前面章节已经分两步引入了 Flurry 的契约词汇：[第 10 章](10-memory-views-and-outcomes.md)展示了 `safe` 代码中日常使用的 `MemoryView` 与 `outcomes` 摘要，[第 20 章](20-building-an-allocator-aware-container.md)将其用于支持自定义分配器的容器接口。本章完成**第三阶段**：将同一套契约词汇无缝推进到 Flurry 的 `verified` 安全等级，用 `assumes` 衔接运行期受检事实，并通过 `template fn` 与 `template test` 复用契约与测试夹具。

## 三档安全等级：`safe`、`unsafe` 与 `verified`

Flurry 将代码划分为三个显式安全等级，允许它们在同一代码库中共存并清晰交接：

| 安全等级 | 关键字 | 核心保障 | 典型适用场景 |
|---|---|---|---|
| **`safe`**（默认） | *（无）* | 仿射所有权（`Once`）、可达性追踪、显式效应、有界三次多项式范围/内存契约（次数 <= 3） | 应用逻辑、标准库、解析器、编译器 Pass |
| **`unsafe`** | `unsafe` | 由开发者在显式审计门禁（`unsafe { ... }`、`unsafe impl`）后手工维护底层不变量 | 系统调用、FFI、分配器、硬件 intrinsic、无锁内部结构 |
| **`verified`** | `verified` | 在具体实例化上基于 Outcome Logic + Separation Logic（OSL）执行完整的功能行为与堆空间证明（`requires` / `ensures` / `outcomes` / `invariant` / `decreases`） | 密码学原语、内核关键路径、分配器证明、关键状态机 |

跨安全等级的调用遵循明确的边界规则：

| 调用方 -> 被调方 | `safe` | `unsafe` | `verified` |
|---|---|---|---|
| **`safe`** | 直接允许 | 需要 `unsafe { ... }` | 直接允许（调用方须满足 `requires` 并继承证明依赖） |
| **`unsafe`** | 直接允许 | 直接允许 | 直接允许 |
| **`verified`** | 直接允许（须证明被调方前置条件） | 需要 `unsafe { ... }` 并证明边界不变量 | 直接允许 |

在 `safe` 代码中调用 `verified fn` 并不会把调用方转为 `verified` 模式；调用方仅按被调方声明的契约检查入口。反过来，只要某个可达的具体 `verified fn` 实例证明失败，构建系统就会拒绝交付最终产物。

## 行为契约：`requires`、`ensures`、`outcomes`、`invariant`、`decreases`

`verified` 直接复用 `safe` 的 `where` 契约子句与 `verification` 内存视图，并进一步引入行为后置条件、后缀 `'old` 入口快照（绝不写 `old(...)`）、循环不变量以及终止下降量。每条子句与语句都可以附加可选的 `:label` 诊断标签，便于精确指出未满足的义务：

```flurry
verified fn copy_slot(dst: *u64, src: *u64)
where
    requires:distinct separated(dst'refcell, src'refcell),
    outcomes read(src) and write(dst),
    ensures:copied dst.* == src'old.*,
    ensures:src_unchanged src.* == src'old.*,
{
    dst.* = src.*;
}
```

注意其中的 `requires:distinct separated(dst'refcell, src'refcell)`。因为 Flurry 的普通 `*T` 指针允许顺序别名（sequential aliasing），验证器绝不会仅仅因为参数表里出现两个指针就猜测它们互不重叠——空间分离必须显式声明，或由不同结构体字段与互不相交的切片区间推导出来。

在循环与递归中，`invariant` 声明每次迭代都保持成立的归纳性质，`decreases` 提供良基终止度量：

```flurry
verified fn sum_prefix(xs: Slice<u32>, count: usize) -> total: u64
where
    requires:in_bounds count <= xs.len(),
    ensures:bounded total <= count.as(u64) * 4294967295u64,
{
    var i: usize = 0usize;
    var acc: u64 = 0u64;
    while i < count {
        invariant:idx_ok i <= count;
        invariant:acc_bound acc <= i.as(u64) * 4294967295u64;
        decreases:remaining count - i;
        acc = acc + xs[i].*.as(u64);
        i = i + 1usize;
    }
    acc
}
```

具名结构不变量使用 `predicate` 声明，并在 `verified` 函数体中通过 Flurry 的后缀视图语法（`'unfold` / `'fold`）显式展开与折叠：

```flurry
struct Meter {
    used: u32,
    cap: u32,
}

predicate meter_valid(m: *Meter) {
    m.used.* <= m.cap.*
}

verified fn reset_meter(m: *Meter)
where
    requires:valid meter_valid(m),
    outcomes read(m.cap) and write(m.used),
    ensures:still_valid meter_valid(m) and m.used.* == 0u32,
{
    meter_valid(m)'unfold;
    m.used.* = 0u32;
    meter_valid(m)'fold;
}
```

对于返回 `!E T` 的多出口函数，`outcomes` 会区分每条退出分支的保障（例如证明分配失败返回错误时，缓冲区的指针与长度依然等于其 `'old` 值）。

## 受检事实：`asserts` 与 `assumes` 及效应边界

Flurry 将纯静态证明义务（`asserts`）与受检前提（`assumes`）严格区分：

| 构造 | 静态已证出时 | 静态为 `Unknown` 时 | 发布构建中是否剥离？ |
|---|---|---|---|
| `asserts P;` | 通过；将 `P` 保留在当前事实集中 | **编译期错误** | 不适用（仅静态检查） |
| `assumes P;` | 可消除冗余的运行期检查 | **在受保护操作前执行强制同步运行期检查** | **绝不剥离**（安全不变量） |

三条规则确保 `assumes` 的健全性：

1. **顺序不可颠倒**：`assumes` 必须位于依赖它的操作**之前**，机器整数运算的防溢出前提也必须在乘法或加法执行之前成立。
2. **受状态版本约束的失效**：`assumes` 建立的事实绑定在它所读取内存视图的当前状态版本上；一旦发生可能重叠的写操作，该事实立即失效。
3. **衔接非 `direct_passing` 效应**：在 `verified` 内部，纯代码与 `^attrs.effects.direct_passing` 效应可直接获得静态支持；一般的可恢复定界延续效应位于 `verified` 的静态模型之外，调用方通过受检 `assumes` 将其返回值桥接进 `verified` 的前置条件：

```flurry
verified fn checked_inc(value: u32) -> result: u32
where
    requires:no_overflow value < 4294967295u32,
    ensures:exact result == value + 1u32,
{
    value + 1u32
}

effect next_sample() -> u32;

fn sample_and_inc() -> #next_sample u32 {
    let raw = next_sample()#;
    assumes:fits raw < 4294967295u32;
    checked_inc(raw)
}
```

把 `assumes` 写在受保护访问**之后**会在编译期被直接拒绝：

```flurry
-- 编译期错误：访问 `values[index]` 时 `index < n` 仍为 Unknown。
fn bad_late_assumes(values: Array<i32, n>, index: usize) -> i32
where n: usize
{
    let item = values[index].*;
    assumes index < n;
    item
}
```

## 用 `template fn` 与 `template test` 复用契约与测试夹具

当多份实现需要遵循同一份契约，或者多个测试需要共享同一套前置准备与基于 `Drop` 的清理骨架时，Flurry 提供 `template fn` 与 `template test`。

**签名模板**抽离公共参数、返回类型与契约；具体实例通过 `use` 复用签名，同时保留各自的函数类别（`fn`、`inline fn`、`quote fn` 或 `verified fn`）：

```flurry
template fn bounded_u32(value: u32, limit: u32) -> result: u32
where
    ensures:within_limit result <= limit;

fn clamp_u32 use bounded_u32 {
    if value > limit { limit } else { value }
}

inline fn zero_u32 use bounded_u32 {
    0u32
}
```

**共享主体模板**接受一个 `quote lambda` 上下文代码参数（`< runtime_bindings |- Result >`），并用 `~<body>` 接入每个实例的正文。同理，**`template test`** 锚定唯一的 `body` 子句参数，用于复用测试夹具：

```flurry
struct GuardFixture {
    id: u32,
}

impl Drop for GuardFixture {
    fn drop(*self) {
        -- 在每条退出路径（包括提前返回）上执行确定性清理。
    }
}

template test with_counter
where
    body: < counter: *u32 |- void >,
{
    let guard = GuardFixture { id: 1u32 }
    let _ = guard;
    var value: u32 = 0u32;
    let counter = value.ref;
    ~<body>;
    assumes value > 0u32;
}

test increment_once use with_counter {
    counter.* += 1u32;
}

test increment_twice use with_counter {
    counter.* += 2u32;
}
```

由于泛型 `verified fn` 是在具体实例化处完成验证的，`template test` 与具名 `test` 也是库作者覆盖并触发泛型 `verified` 接口关键实例化的标准做法。注意：写在 `~<body>` **之后**的语句仅在正常顺序落出时运行；无论何种路径都必须执行的清理应当放在 `GuardFixture` 这类局部 `Drop` 资源中。

## 将关键函数从 `safe` 平滑升级到 `verified`

因为 `safe` 与 `verified` 共享同一套语法与内存视图模型，将关键例程升级为形式化验证是渐进演进，而非推倒重写。

**第一步——带运行期 `assumes` 的日常 `safe` 实现：**

```flurry
pub fn swap_slots_safe(buf: *Array<u32, n>, a: usize, b: usize)
where
    n: usize,
    outcomes modify(buf'refcell(a)) and modify(buf'refcell(b)),
{
    assumes:a_in_bounds a < n;
    assumes:b_in_bounds b < n;
    let tmp = buf[a].*;
    buf[a].* = buf[b].*;
    buf[b].* = tmp;
}
```

**第二步——升级为 `verified`，将越界检查前移为调用方履行的 `requires` 并补充 `'old` 后置条件：**

```flurry
pub verified fn swap_slots_verified(buf: *Array<u32, n>, a: usize, b: usize)
where
    n: usize,
    requires:a_in_bounds a < n,
    requires:b_in_bounds b < n,
    outcomes modify(buf'refcell(a)) and modify(buf'refcell(b)),
    ensures:swapped_a buf[a].* == buf'old[b].*,
    ensures:swapped_b buf[b].* == buf'old[a].*,
{
    let tmp = buf[a].*;
    buf[a].* = buf[b].*;
    buf[b].* = tmp;
}
```

函数体无需改动一字。把边界条件从运行期 `assumes` 上移为 `requires` 后，已经知道 `a`、`b` 合法的调用方不再付出冗余检查；同时引入带 `'old` 的 `ensures` 后，下游 `verified` 代码可以直接对交换后的元素进行推理——即使 `a == b` 也同样成立。

## 本章要点

- Flurry 的三档安全等级（`safe`、`unsafe`、`verified`）在调用边界上清晰协作，不必把整个工程强行划入单一等级。
- 使用 `where requires`、`outcomes`、`ensures`、`invariant` 与 `decreases` 编写行为契约，配合 `:label` 诊断标签和后缀 `'old` 快照（绝不写 `old(...)`），并用 `separated` 显式声明指针空间分离。
- `asserts` 要求静态证明通过；`assumes` 提供受检前提，除非静态独立证出否则绝不剥离运行期检查，也是将一般可恢复效应桥接进 `verified` 的健全入口。
- 用 `template fn` 与 `template test` 复用契约、上下文环境以及基于 `Drop` 的夹具清理，避免重复编写签名与脚手架。

---

**导航：** [← 29. 定界延续与协作式异步控制流](29-delimited-continuations-and-structured-async.md) · [教程目录](README.md) · [31. 异构流水线投影与硬件 Intrinsic →](31-heterogeneous-pipeline-projection-and-intrinsics.md)

**延伸阅读：** [安全等级](../docs/program-verification/safety.md) · [契约、推导与验证](../docs/resource-management/contracts-and-verification.md) · [程序验证与结构化程序观测构想（OSL + SPO）](../docs/program-verification/design-vision.md) · [函数模板与测试模板](../docs/functions/templates.md)
