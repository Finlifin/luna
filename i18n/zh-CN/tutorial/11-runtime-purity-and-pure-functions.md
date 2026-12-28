# 11. 运行时纯度阶梯与 pure fn

**语言：** [English](../../../tutorial/11-runtime-purity-and-pure-functions.md) · 简体中文

仅仅知道一个函数“不会写内存”，并不足以判断它的结果能否复用、未使用的调用能否消除，或者它能否安全地写在默认参数表达式里。只读函数仍可能观察到外部可变内存的变化，无副作用的循环也仍可能永远不会终止。

Flurry 将这些保证清晰地划分为六级运行时纯度阶梯（`P0`–`P5`）。本章介绍各级纯度的核心保证、`pure fn` 允许与禁止的行为、纯度属性（`^attrs.purity.p5`）与 `^attrs.purity.value_receiver` 的用法，以及默认参数表达式为何要求 `P3` 稳定性。

## 六级运行时纯度阶梯（`P0`–`P5`）

运行时纯度从最宽松（`P0`）到最严格（`P5`）依次递增。每一个更强的等级都同时满足其下方所有等级的保证：

| 等级 | 名称 | 属性常量 | 核心保证 |
|---|---|---|---|
| **P0** | 一般 / 非纯（General / Impure） | `^attrs.purity.p0` | 可执行任意 I/O、系统调用、`volatile`、原子操作、同步原语或未知外部调用 |
| **P1** | 受限修改（Bounded Mutation） | `^attrs.purity.p1` | 仅在声明的内存足迹内执行 `read`、`write`、`kill` 或分配；不含 `system` / `volatile` / 同步操作 |
| **P2** | 只读观察（Read-Only Observation） | `^attrs.purity.p2` | 不修改也不终结入口可见状态；可读取外部可变内存 |
| **P3** | 稳定观察（Stable Observation） | `^attrs.purity.p3` | 只读观察，且所观察的状态在复用区间内保持不变 |
| **P4** | 值纯（Value-Pure，`pure fn`） | `^attrs.purity.p4` | 输出仅取决于显式输入值与不可变常量；仍允许发散（不终止） |
| **P5** | 全值纯（Total Value-Pure） | `^attrs.purity.p5` | 满足全部 `P4` 保证，并在有效定义域内保证有限步终止、不陷阱、不发散 |

请注意，`attrs.purity` 下的属性键都是**常量**（写 `^attrs.purity.p5`，不要写成可调用形式 `^attrs.purity(.p5)`）。即便普通函数没有标注 `pure` 或纯度属性，编译器仍会执行自动纯度分析，为每个子表达式和调用推导出最强的可证等级。

```flurry
use std.prelude.*;

^attrs.purity.p5
pub pure fn clamp_u32(value: u32, low: u32, high: u32) -> u32
where requires low <= high
{
    if value < low {
        low
    } else if value > high {
        high
    } else {
        value
    }
}
```

### 为什么区分 `P4` 与 `P5`

运行时的 `pure fn` 承诺的是 **`P4`（值纯）**，并不自动承诺终止性：

```flurry
pure fn spin() {
    while true {}
}
```

`spin()` 既不读取外部内存也不向外部写入任何状态，因此满足 `P4`。但它不会终止，所以**不是** `P5`：编译器不能将对 `spin()` 的调用当作死代码静默删除，因为删除它会改变后续代码是否会被执行。标注 `^attrs.purity.p5` 则要求在函数的有效定义域上证明有限步完成。

此外，运行时函数上的 `pure` **不会**使其变成编译期函数；编译期求值需要显式使用 `comptime` 修饰符（`pure comptime fn`），详见[第 21 章](21-compile-time-computation-and-staging.md)。

## `pure fn` 允许与禁止的行为

值纯（`P4`）刻画的是**外部可观察行为**，而不是限制函数内部必须写成纯函数式风格还是命令式风格。

### `pure fn` 内允许的操作

- **私有的局部 `var` 绑定与循环**：修改在本次调用内部新分配且绝不逃逸的局部存储，对调用方完全不可见。
- **私有的局部指针**：对局部变量取 `.ref` 并通过局部指针别名修改其内容，只要所有可能指向的目标都是本次调用私有的，就依然保持 `P4`。
- **读取不可变纯数据 `static` 查找表**：类型不含内部可变性的 `static` 声明（例如 `static LUT: Array<u8, 4> = [10u8, 20u8, 30u8, 40u8]`）与常量数据同等对待。
- **已静态证明的 `assumes`**：条件在所有可达路径上都已被静态证明的 `assumes` 语句不会破坏 `P4`。

```flurry
use std.prelude.*;

static WEIGHTS: Array<u32, 4> = [1u32, 3u32, 7u32, 11u32];

pure fn weighted_sum(count: usize) -> u32 {
    var acc = 0u32;
    var i = 0usize;
    let p = acc.ref;
    while i < count and i < 4usize {
        p.* += WEIGHTS[i].*;
        i += 1usize;
    }
    acc
}
```

尽管 `weighted_sum` 使用了 `var` 绑定、`while` 循环以及指针写入 `p.* += ...`，但 `acc` 和 `i` 严格私有于本次调用，且 `WEIGHTS` 是不可变纯数据，因此整体仍满足 `P4`。

### `pure fn` 内禁止的操作

- **读取外部可变指针**：解引用普通的 `*i32` 参数依赖于外部存储，其内容可能在两次调用之间发生变化（属于 `P2`，而非 `P4`）。
- **访问 `static var` 或含内部可变性的 `Sync` 静态量**：读取 `static var`（即使在 `unsafe` 中）或读取 `AtomicU64` / `Mutex` 会依赖外部可变或同步状态。
- **易失访问（`^attrs.mem.volatile`）**：读写硬件或 MMIO 寄存器无条件属于 `P0`。
- **I/O 与隐藏的 `Drop` 副作用**：构造一个局部值，而其 `Drop.drop` 会向标准输出打印或执行 I/O，即使该变量从未逃逸，也会使外层函数降级为 `P0`。
- **未证明的 `assumes` 检查**：失败分支仍可达的运行时检查可能触发陷阱，因此违反 `P4`。

```flurry
static var GLOBAL_TICKS: u64 = 0u64;

-- 编译期错误：读取外部可变 `static var` 违反 P4。
-- pure fn bad_ticks() -> u64 { unsafe { GLOBAL_TICKS } }

-- 编译期错误：读取任意外部指针属于 P2，不满足 P4。
-- pure fn bad_deref(p: *i32) -> i32 { p.* }
```

### Trait 上的只读值接收者（`^attrs.purity.value_receiver`）

有时 trait 方法为了避免复制结构体而接收 `*self`，但其计算结果完全只依赖 `*self` 的直接字段。运行时 `trait` 声明可以在这样的 `pure fn` 上标注 `^attrs.purity.value_receiver`：

```flurry
trait Tagged {
    ^attrs.purity.value_receiver
    pure fn tag(*self) -> u32;
}

struct Header {
    kind: u32,
}

impl Tagged for Header {
    pure fn tag(*self) -> u32 {
        self.kind.*
    }
}
```

`^attrs.purity.value_receiver` 的三条关键边界：

1. **仅允许**标注在以 `*self` 开头且带有 `pure fn` 的运行时 `trait` 方法声明上（`impl` 会继承该契约并继续写作 `pure fn`；独立的固有方法不能直接附加此属性）。
2. 允许读取 `*self` 中直接内嵌的字段，但**禁止**修改 `*self`，也禁止沿着 `*self` 内部嵌套的指针继续解引用外部存储。
3. 调用端仍会计入对接收者的读取，因此在两次调用之间修改 `hdr.kind` 会阻止复用前一次调用的结果。

## 为什么默认参数表达式要求 `P3` 稳定性

Flurry 的可选参数默认值（`.name: T = default_expr`）会在调用方省略该具名实参时，于调用点现场求值。为了让调用点行为始终可预测——避免省略一个可选参数却静默修改调用方状态、触发隐蔽 I/O 或陷入死循环——默认参数表达式必须满足 **`P3` 稳定观察 + 有限步完成**：

1. **禁止外部修改与 I/O**：默认表达式可以读取前面显式传入的参数以及合法只读状态，但不能写入外部存储或执行 `P0` 效果。
2. **有限步完成（含隐式 `Drop`）**：默认提供器中任意 `let ... else` 的两条分支，以及临时值清理时运行的全部析构函数，都必须被证明有限步终止。包含死循环的 `pure fn`（`P4`），或析构时会发散的类型，都不能用作默认提供器。
3. **每次调用新鲜观察**：通过指针参数读取状态的 `P3` 默认表达式，会在每次调用点读取所指对象的当前值，而不会跨调用缓存旧结果。
4. **禁止隐式消费调用方的仿射绑定**：默认表达式可以构造并消费自身新建的临时值，也可以复制具备完整 `Copy` 证明的调用方实参，但绝不能从调用方的非 `Copy` 绑定中移出值。

```flurry
use std.prelude.*;

struct Config {
    retries: u32,
    timeout_ms: u32,
}

derive Clone, Copy for Config;

pure fn default_timeout(cfg: Config) -> u32 {
    cfg.retries *| 250u32
}

-- 合法：`default_timeout` 为 P5（强于 P3）且有限步终止，
-- 且 `Config` 实现了 `Copy`，因此 `cfg` 仍可完整供函数体使用。
fn connect(cfg: Config, .timeout_ms: u32 = default_timeout(cfg)) -> u32 {
    cfg.timeout_ms + timeout_ms
}

-- 若用作默认参数提供器将触发编译期错误：`spin_or_zero` 可能发散。
pure fn spin_or_zero(flag: bool) -> u32 {
    if flag {
        while true {}
    }
    0u32
}
```

## 小结

- Flurry 将运行时纯度分为六个有序等级：`P0`（一般/非纯）、`P1`（受限修改）、`P2`（只读）、`P3`（区间内稳定观察）、`P4`（值纯，`pure fn`）以及 `P5`（全值纯，`^attrs.purity.p5`）。
- `pure fn` 允许私有局部 `var` 修改、私有局部指针、循环以及读取不可变纯数据 `static`，禁止读取外部可变存储、`static var`、`volatile` 以及产生外部可观察副作用的 `Drop`。
- `P4` 不自动包含终止性；`P5` 在 `P4` 之上增加了有效定义域内的有限步完成保证。
- `^attrs.purity.value_receiver` 允许接收 `*self` 的运行时 `trait` 方法在不复制结构体的前提下将其直接字段视作纯值输入。
- 可选参数默认值要求 `P3` 稳定观察与有限步完成（含析构过程），确保省略实参时无外部修改、必能终止，且每次调用都新鲜观察当前状态。

---

**上一章：** [10. 内存视图与 outcomes 行为契约](10-memory-views-and-outcomes.md) · **目录：** [教程首页](README.md) · **下一章：** [12. 位向量 BitVec 与位级模式匹配](12-bitvec-and-bit-level-patterns.md)

**权威参考：**
- [运行时纯度](../docs/resource-management/runtime-purity.md)
- [绑定与赋值](../docs/resource-management/bindings.md)
- [`library/attrs/purity/mod.fl`](../../../library/attrs/purity/mod.fl)
