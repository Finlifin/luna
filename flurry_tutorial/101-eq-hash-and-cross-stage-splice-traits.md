# Flurry 演进手记 (101)：为什么编译期算好的 Hash 能直接带进运行时——Eq/Hash 与跨阶段 Splice 契约

> **系列导读**：在第 100 期里程碑中，我们见证了 Trait 在编译期宇宙（Comptime Phase）与运行期宇宙（Runtime Phase）中的双重生活，以及两相为什么必须共享同一套全局一致性（Shared Coherence）。今天，我们将继续深入探索两个宇宙交界处的三大核心基础设施：支撑编译期记忆化缓存与静态查找表的 **`Eq` / `Hash` 两相契约**，以及负责将编译期计算结果安全运送到运行期程序的跨次元传送门——**`Splice` 跨阶段值传递协议**。

---

## 一、编译期与运行期是个“平行宇宙”：为什么禁止直接把编译期内存拷进可执行文件？

在编写遥测与张量序列化引擎时，我们经常希望在编译期预先算好一张“传感器 ID 到校准参数”的静态查找表（Static Lookup Table），或者在编译期算好一组常量配置结构体，然后在运行期直接使用它们。

在初学者眼里（传统的朴素想象），这似乎再简单不过了：“编译期算出了一个值，编译器直接把当时内存里的字节 `memcpy` 塞进可执行文件的 `.rodata` 段不就行了吗？”

**大错特错。** 让我们看看编译期（Comptime Engine）与运行期（Target Runtime）之间的三道天堑：
1. **类型表示可能根本不同**：比如编译期无界整数 `Integer` 和任意精度浮点数 `Float` **只存在于编译期宇宙**，运行期目标机器上只有定宽的 `i32`、`u64`、`f64`。
2. **宿主地址空间与目标机器完全隔离**：编译期解释器运行在你的开发机（比如 x86_64 Linux 宿主机）上，而编译出的目标程序可能运行在一块 32 位 ARM 嵌入式传感器芯片上。编译期对象里的宿主内存指针或对象图地址，到了目标程序里就是彻头彻尾的非法野指针。
3. **资源与生命周期契约**：如果一个结构体包含带有运行期析构责任（`Drop`）的句柄或共享引用，怎么能靠盲目的字节拷贝跨越阶段？

为了在两个独立宇宙之间建立一条**既类型安全、又遵守资源契约**的通道，Flurry 设计了三大特殊的跨阶段基石 Trait：**`Eq`、`Hash` 与 `Splice`**。

---

## 二、`Eq` / `Hash` 与 `ComptimeEq` / `ComptimeHash`：运行期与编译期的同名双 Trait 协作

在 Flurry 中，`Eq`（相等性比较）和 `Hash`（哈希计算）有一个非常关键的设计区分：用户会在**运行期与编译期两处**，对**同一个类型**直接调用同名方法（如 `eq`、`ne`、`hash`）。

正如第 100 期所讲，对于这类**用户会直接跨阶段调用同名方法**的 Trait，Flurry **不在单个 Trait 上发明 `comptime_eq` 这类带前缀的方法名**，而是采用**配对的常规 Trait + `pure comptime trait`** 策略（详见 `docs/comptime/the-comptime-phases-of-traits.md`）：

| Trait 组合 | 声明位置与实现方式 | 接收者与核心职责 |
| :--- | :--- | :--- |
| **`builtin.Eq` / `builtin.Hash`**（运行期） | 普通 `trait`，由 `impl` / `derive` 提供 | 接收者为运行期指针 `*self`，负责目标程序运行期的相等判断与哈希计算 |
| **`meta.ComptimeEq` / `meta.ComptimeHash`**（纯编译期） | `pure comptime trait`，由 `comptime impl` / `comptime derive` 提供 | 接收者为编译期**值引用 `self`**（无 `*self` / `.ref` / `.*`），保留相同方法名 `eq` / `ne` / `hash`；在编译期上下文优先选中，支撑 Query 缓存键处理与静态查找表构建 |

> 💡 **对照回忆**：只有那些方法**不由用户直接调用**的编译器协议 Trait（例如第 102–103 期的 `LiteralInto`、`VariadicCollector`、`ExtendedVariadicCollector` 或模式视图协议），才优先采用单 Trait 两相策略（用 `^attrs.comptime_phase` 标注编译期相成员）。

### 1. 同名双 Trait 实战：为 `SensorKey` 同时兑现运行期与编译期相等比较

```flurry
use std.prelude.*;

struct SensorKey {
    bus: u8,
    addr: u8,
}

-- 运行期相等：普通 impl Eq，使用运行期指针接收者 *self
impl Eq for SensorKey {
    fn eq(*self, other: *Self) -> bool {
        self.bus.* == other.bus.* and self.addr.* == other.addr.*
    }
}

-- 纯编译期相等：comptime impl meta.ComptimeEq
-- 方法名依然是 eq（无 comptime_ 前缀），接收者采用 comptime 值引用语义 self（零 *self）
comptime impl meta.ComptimeEq for SensorKey {
    comptime fn eq(self, other: Self) -> bool {
        self.bus == other.bus and self.addr == other.addr
    }
}

pure comptime fn same_key_at_comptime() -> bool {
    let a = SensorKey { bus: 1u8, addr: 0x48u8 }
    let b = SensorKey { bus: 1u8, addr: 0x48u8 }
    a.eq(b)
}

test {
    assumes same_key_at_comptime();
    let a = SensorKey { bus: 1u8, addr: 0x48u8 }
    let b = SensorKey { bus: 1u8, addr: 0x48u8 }
    if not a.eq(b.ref) {
        std.process.panic("runtime eq failed");
    }
    println("eq ok");
}
```

因为 `builtin.Eq`/`Hash` 与 `meta.ComptimeEq`/`ComptimeHash` 各自严格遵守全局一致性（Coherence），任何人都无法为同一个 `SensorKey` 注入两份同精度重叠冲突的实现；而在编译期上下文中，编译器自动优先选择 `ComptimeEq`/`ComptimeHash`，从而在制度上保障编译期分桶与运行期查表的清晰分工。

### ⚠️ 核心边界：`ComptimeEq` / `ComptimeHash` 缓存相等 $\neq$ PTC 逻辑等式

在这里有一条必须牢记的编译器内部红线：
> **`ComptimeEq` 和 `ComptimeHash` 仅用于编译期值的 Query 缓存键处理与数据比较；禁止将用户自定义的 `Eq`/`Hash` 结果直接当成 PTC（证明论式类型检查器）中的逻辑类型等式证明。**

为什么？因为用户完全可以手写一个“无论什么值都返回 `true`”的胡闹 `comptime impl meta.ComptimeEq` 实现；如果编译器把用户自定义的 `eq` 直接等同于类型系统里的逻辑完全同一（Logical Equality），整个形式化验证与类型安全大厦就会被轻易攻破。

---

## 三、跨次元传送门：揭秘 `trait Splice` 协议

现在，让我们解决最核心的问题：当一段编译期计算产生了一个结果 `data`，并且这个结果**真正需要进入运行期数据流**时，它是如何跨越次元壁的？

在 Flurry 中，普通值跨阶段使用无需你在代码里到处写特殊的拼接符号，编译器会自动接入标准库中的 **`Splice` 协议**：

```flurry
trait Splice {
    -- 关联类型：跨阶段进入运行期后的目标类型。
    assoc RuntimeTarget: Type;

    -- 注意两个关键点：
    -- 1. 没有 ^attrs.comptime_phase 属性 ──► 属于默认的 Runtime Phase（由普通 impl Splice 兑现）。
    -- 2. data 带有 comptime 参数标记，但 fn 本身没有 comptime 修饰 ──► 编译期按 data 实例化，运行期执行。
    fn splice(comptime data: Self) -> RuntimeTarget;
}
```

### 为什么 `Splice.splice` 既属于默认 Runtime Phase，又是“带 `comptime` 参数的 Runtime 方法”？

还记得我们在第 100 期学过的正交原则吗？仔细看 `fn splice(comptime data: Self) -> RuntimeTarget`：
1. 它上面**没有** `^attrs.comptime_phase` 属性，因此它属于默认的 Runtime Phase，由普通的 `impl Splice for T` 实现；
2. 它的 `fn` 前面也**没有** `comptime`，而参数 `comptime data: Self` 带有编译期阶段标记。这意味着 **`Splice.splice` 是一个接收编译期输入进行实例化、但在运行期执行的目标构造方法**。

```text
[ 编译期宇宙 (Comptime) ]                     [ 运行期宇宙 (Runtime) ]
  计算出 comptime 值：data: Self
              │
              ├── 1. 作为 comptime 实参传入 ──► 实例化 Splice.splice<data>()
              │                                （目标类型为 Self.as(Splice).RuntimeTarget）
              │                                        │
              └───────────────────────────────► 2. 在运行期执行该实例。
                                                   （若无副作用且可直表为常量，
                                                     编译器可优化物化为静态常量；
                                                     否则保留必要的 runtime 构造操作。）
```

为什么要把 `Splice.splice` 设计成“编译期根据 `data` 实例化、运行期执行构造”？
因为有些编译期值（比如 `1 + 23` 得到 `24`）固然可以直接物化成运行期机器指令里的立即数常量；但另一些复杂的跨阶段对象，在进入运行期时**必须执行运行期的内存分配、资源注册或代理对象初始化**。如果把 `splice` 当成纯粹在编译期跑完的函数，目标程序里根本无从获取合法的运行期资源。

---

## 四、并非所有编译期值都需要 `Splice`：两种核心跨阶段命运

为了避免过度使用 `Splice`，Flurry 编译器在降码（Lowering）时会精准识别编译期值的去向，区分哪些值可以彻底擦除、哪些值必须经由 `Splice` 跨入运行期：

### 情形 1：结果仅作为 `comptime` 输入使用（零 `Splice` 开销，运行期完全擦除）

如果一个编译期值只是用来控制 `inline if` 分支或者作为泛型类型参数，它**根本无需进入运行期数据流**，因此全然无须经过 `Splice`。

```flurry
use std.prelude.*;

-- first 只在编译期实例化时决定选哪条分支，
-- 运行期生成的机器码里既没有 first 参数，也无需调用 Splice。
fn choose_value(comptime first: bool, left: i32, right: i32) -> i32 {
    inline if first {
        left
    } else {
        right
    }
}

test {
    let picked = choose_value(true, 10i32, 20i32);
    if picked != 10i32 {
        std.process.panic("unexpected branch");
    }
    println("{}", picked);
}
```

### 情形 2：编译期常量结果进入运行期数据流（触发 `Splice` 物化）

```flurry
use std.prelude.*;

fn print_total() -> void {
    -- 1 + 23 先在编译期算出无界整数 24，
    -- 绑定为运行期目标类型 i32 后，经由跨阶段物化进入运行期数据流并传给 println。
    let total: i32 = 1 + 23;
    println("{}", total);
}

test {
    print_total();
}
```

---

## 五、`Splice` 的有限自动派生与四大禁区

对于我们自己定义的遥测配置结构体（`struct`）、枚举（`enum`）、联合体（`union`）或闭包（`closure`），难道每次都要手写 `impl Splice` 吗？

无需。Flurry 为满足安全条件的聚合类型提供了 **`Splice` 的有限自动派生（Limited Automatic Derivation）**：只要所有字段/变体成员都满足 `Splice` 转换条件，且目标类型的内存布局合法，写一句 `derive Splice for MyType;`（或由内建自动派生规则处理）即可安全地将编译期构造的值带入运行期。

但是，为了守住我们在本节开头提到的内存与资源底线，编译器在自动派生 `Splice` 时，如果遇到以下**四大禁区**，会**立即拒绝自动派生**：

```text
[ Splice 自动派生的四大安全禁区（编译期直接拒绝自动派生） ]
  ├── 1. 含有共享引用 / 指针字段（宿主编译期内存地址无法原样带入目标运行期）
  ├── 2. 含有循环结构（Cyclic Structures，防止无限展开）
  ├── 3. 含有未初始化字段（Uninitialized Fields，破坏目标类型有效性契约）
  └── 4. 含有带 Drop 析构责任的字段（Drop Fields，编译期对象不能逃避或伪造运行期析构责任）
```

让我们先看一段通过 `derive Splice` 将编译期配置带入运行期的正例：

```flurry
use std.prelude.*;

-- ✅ 正例：纯值字段组成的遥测配置结构体，所有成员均可安全跨阶段。
struct CalibrationConfig {
    offset: i32,
    scale: u32,
    enabled: bool,
}

derive Splice for CalibrationConfig;

comptime fn default_config() -> CalibrationConfig {
    CalibrationConfig {
        offset: -4i32,
        scale: 10u32,
        enabled: true,
    }
}

test {
    let cfg: CalibrationConfig = default_config();
    if cfg.offset != -4i32 or cfg.scale != 10u32 or not cfg.enabled {
        std.process.panic("unexpected spliced config");
    }
}
```

而一旦结构体踩中共享指针或 `Drop` 禁区，编译器就会在 `derive Splice` 处直接拒绝：

```flurry
-- ❌ 禁止自动派生示例 1：包含指向编译期宿主内存的共享指针字段
struct HostPointerBad {
    ptr: *i32,
}

derive Splice for HostPointerBad;
```

```flurry
-- ❌ 禁止自动派生示例 2：包含带有运行期 Drop 清理责任的字段
struct OwnedFile {
    fd: i32,
}

impl Drop for OwnedFile {
    fn drop(*self) {
        let _ = self.fd.*;
    }
}

struct ArmedResourceBad {
    handle: OwnedFile,
}

derive Splice for ArmedResourceBad;
```

> 💡 **工程贴士**：自动派生失败，并不意味着禁止你为该类型**显式手写 `impl Splice`**。如果你的自定义类型确实需要跨阶段传递（例如在编译期记录文件路径字符串，在 `fn splice(comptime data: Self)` 的运行期函数体里重新打开文件构造运行期句柄），你完全可以显式编写一份符合契约的 `impl Splice`。

---

## 六、本节核心概念速查表

| 核心机制 | 关键语法 / 接口 | 语义边界与安全规则 |
| :--- | :--- | :--- |
| **`Eq` / `ComptimeEq` 双 Trait** | `impl Eq` + `comptime impl meta.ComptimeEq` | 同名方法 `eq`/`ne`/`hash`（无 `comptime_` 前缀），comptime 侧用值引用 `self`；不可替代 PTC 逻辑类型等式 |
| **`Splice` 跨阶段协议** | `trait Splice { assoc RuntimeTarget: Type; fn splice(comptime data: Self) -> RuntimeTarget; }` | `splice` 是接收 `comptime` 参数的 **Runtime 方法**：编译期按值实例化，运行期产出目标值 |
| **宿主地址隔离核心规则** | 编译期引擎 $\not\to$ 运行期指针 | 目标程序不把编译期解释器的宿主内存地址当作有效运行期对象地址 |
| **`Splice` 有限自动派生** | `derive Splice for T;`（适用于 `struct` / `enum` / `union` / `closure`） | 自动检查所有成员；遇到**共享引用、循环结构、未初始化字段、Drop 字段**时严禁自动派生 |

---

## 七、下一期预告

到这里，我们已经打通了 Trait 在编译期与运行期两个宇宙的底层脉络。
现在，让我们回到日常写得最多、最顺手的 Flurry 表面语法：
- 当你为自定义传感器度量写下 `a + b`、`-value`、`not flag` 时；
- 当你写下指针解引用 `ptr.*`、取址 `val.ref`、数组下标 `tensor[i]` 时；
- 甚至当你写下酷炫的自定义物理量字面量后缀 **`32px`**、**`25ms`**，或者用 **`checked_count(12).use(handler)`** 优雅地恢复错误时——

在这些看似浑然天成的语法糖背后，编译器到底连接了哪些正规的 **Trait 语言协议（Language Protocols）**？如果右操作数是一个需要上下文推导类型的枚举字面量（如 `value + .Ready`），算术协议又是如何反向为右操作数提供类型上下文的？

下一期 **《Flurry 演进手记 (102)：揭秘语法糖背后的正规军——算术、比较、索引与 LiteralInto 语言协议全览》**，我们将为你献上一份完整的 Flurry 语言级协议藏宝图。
