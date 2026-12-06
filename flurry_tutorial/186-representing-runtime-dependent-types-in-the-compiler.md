# Flurry 演进手记 (186)：运行时依赖类型的工程模式——多实例身份隔离、外层环境共享与逃逸防线

在[上一篇（第 185 篇）](./185-interleaving-elaboration-comptime-and-freezing.md)中，我们理清了编译期类型构造头与类型计算函数的区别。

在信号处理、图计算与硬件驱动开发中，我们经常需要让一个轻量级的值（如 4 字节的整数读数或数组下标）在类型层面上绑定到某个具体的**运行时对象身份**（如特定的传感器校准器 `Calibration` 或存储池 `NodeStorage`）。这就是我们在第四卷认识的 **运行时依赖类型（Runtime-Dependent Types）**。

今天，我们通过一个双通道传感器校准系统，总结在工程中使用运行时依赖类型的三大核心法则：
1. **相同内存布局下的严格身份隔离**：为什么 `Sensor<first.ref>` 与 `Sensor<second.ref>` 布局完全相同（都只占 4 字节），却在静态类型上严格区分？
2. **外层容器与函数参数的环境供给**：如何在不给每个 `Sensor` 实例增加冗余指针字段的前提下，安全地读取所依赖的运行时校准数据？
3. **局部依赖的作用域逃逸防线**：为什么绑定了局部栈变量 `local_cal.ref` 的依赖类型禁止直接作为函数返回值逃逸？

---

## 一、 实战建模：零指针体积膨胀的通道校准传感器

假设每个传感器采样值本身只是一个 4 字节的原始整数 `raw: i32`，而它的缩放比例存放在运行时的 `Calibration` 结构体中：

```flurry
struct Calibration {
    scale: i32,
}

-- Sensor 的类型身份依赖于运行期校准器指针 cal
struct Sensor
where
    quote cal: lift *Calibration
{
    raw: i32,

    -- 方法直接读取依赖环境 cal，无需在每个 Sensor 实例内部存储指针字段
    fn read_scaled(*self) -> i32 {
        self.raw.* * cal.scale.*
    }
}

-- 跨函数传递时，通过 where quote cal: lift *Calibration 声明保持同一运行期身份
fn show_sensor(sensor: *Sensor<cal>) -> i32
where
    quote cal: lift *Calibration
{
    sensor.read_scaled()
}
```

让我们仔细观察 `Sensor<cal>` 在编译器内部的两层表示（源自 `docs/compilation/runtime-dependent-types.md`）：

```text
  ┌─────────────────────────────────────────────────────────────────────────┐
  │ 1. 编译器内部两层类型表示：Internable Core-with-Holes + Use-Site Subst  │
  │    • 共享不可变 core (可 intern): Apply(SensorDecl, [H0])               │
  │      其中洞签名 H0 : runtime dependency, lift *Calibration              │
  │    • 引用端 TypeRef = (interned_core, substitution):                    │
  │        left  : (core, { H0 ↦ R_first })                                 │
  │        right : (core, { H0 ↦ R_second })                                │
  │    ⚠️ 共享同一 interned core 绝不等于完整类型相等！                      │
  │       比较完整类型时必须继续比较引用端 substitution 中的运行时身份。     │
  ├─────────────────────────────────────────────────────────────────────────┤
  │ 2. 物理内存布局 (Value Body) 与独立环境交付计划 (Environment Plan)      │
  │    • Sensor<cal> 本体只存储 `raw: i32` (4 字节)，不内联 8 字节指针       │
  │    • 环境交付计划另行记录如何从外层作用域/形参合法取得 `cal`             │
  └─────────────────────────────────────────────────────────────────────────┘
```

来看一个包含两个独立校准通道的可运行测试：

```flurry
use std.prelude.*;

struct Calibration {
    scale: i32,
}

struct Sensor
where
    quote cal: lift *Calibration
{
    raw: i32,

    fn read_scaled(*self) -> i32 {
        self.raw.* * cal.scale.*
    }
}

fn show_sensor(sensor: *Sensor<cal>) -> i32
where
    quote cal: lift *Calibration
{
    sensor.read_scaled()
}

test isolated_channel_calibrations {
    let first = Calibration { scale: 2 }
    let second = Calibration { scale: 10 }

    let left = Sensor<first.ref> { raw: 15 }
    let right = Sensor<second.ref> { raw: 15 }

    -- 两个 Sensor 共享同一个底层 interned core，但绑定到不同的运行期校准身份
    let v1 = show_sensor(left.ref);
    let v2 = show_sensor(right.ref);
    println("left={}, right={}", v1, v2);
    assumes v1 == 30;
    assumes v2 == 150;
}
```

---

## 二、 复合结构中的多通道依赖绑定

当我们需要在一个外层结构体或函数中同时管理两个绑定到不同校准器的 `Sensor` 时，可以通过 `where quote ...` 子句将外层环境的绑定清晰地转发给各个字段：

```flurry
struct Calibration {
    scale: i32,
}

struct Sensor
where
    quote cal: lift *Calibration
{
    raw: i32,

    fn read_scaled(*self) -> i32 {
        self.raw.* * cal.scale.*
    }
}

struct DualChannelReading
where
    quote cal_a: lift *Calibration,
    quote cal_b: lift *Calibration
{
    ch_a: Sensor<cal_a>,
    ch_b: Sensor<cal_b>,

    fn total_scaled(*self) -> i32 {
        self.ch_a.read_scaled() + self.ch_b.read_scaled()
    }
}

test dual_channel_calibration {
    let a = Calibration { scale: 2 }
    let b = Calibration { scale: 10 }
    let dual = DualChannelReading<a.ref, b.ref> {
        ch_a: Sensor<a.ref> { raw: 15 },
        ch_b: Sensor<b.ref> { raw: 4 },
    }
    let total = dual.total_scaled();
    assumes total == 70;
}
```

因为 `dual.ch_a` 和 `dual.ch_b` 的类型分别锁死了 `cal_a` 和 `cal_b`，即便两者共享完全相同的 `TypeCore`，也绝不会发生通道错配。

---

## 三、 负例：跨通道混用校准器与局部依赖逃逸

### 负例 1：拿通道 B 的传感器赋给期待通道 A 的绑定

```flurry
struct Calibration {
    scale: i32,
}

struct Sensor
where
    quote cal: lift *Calibration
{
    raw: i32,
}

fn mismatched_calibration() {
    let first = Calibration { scale: 2 }
    let second = Calibration { scale: 10 }
    let sensor_b = Sensor<second.ref> { raw: 15 }

    -- ❌ 编译期报错：[E6001] type mismatch: expected `Sensor<rt#3>`, found `Sensor<rt#2>`
    -- 尽管两者共享同一个 Sensor core，但引用端 substitution 绑定的运行期身份不同，类型不等。
    let bad: Sensor<first.ref> = sensor_b;
}
```

### 负例 2：返回依赖函数内部局部栈变量的类型

运行时依赖类型所引用的对象必须在类型使用处仍然有效且可访问。如果一个函数试图返回绑定在函数局部栈变量 `local_cal.ref` 上的 `Sensor<local_cal.ref>`，在编译期会被立即拦截：

```flurry
struct Calibration {
    scale: i32,
}

struct Sensor
where
    quote cal: lift *Calibration
{
    raw: i32,
}

fn leaked_local_dependency() -> Sensor<local_cal.ref> {
    let local_cal = Calibration { scale: 2 }
    -- ❌ 编译期报错：[E4005] 返回类型引用了函数内部的局部栈变量 local_cal，
    -- 函数签名作用域中根本不存在该局部绑定，函数返回后调用方也无法合法取得该依赖环境。
    Sensor<local_cal.ref> { raw: 10 }
}
```

如果需要跨函数返回带校准的数据，应当由调用方传入长寿命的 `cal: *Calibration`（如 `fn create_sensor(cal: *Calibration, raw: i32) -> Sensor<cal>`），使返回的依赖类型锚定在调用方作用域内依然有效的对象身份上。

---

## 四、 本篇小结

| 工程维度 | 核心契约 | 带来的保障 |
| :--- | :--- | :--- |
| **零膨胀值布局** | `Sensor<cal>` 的值本体只保存数据字段 `raw: i32` | 在数组与紧凑结构体中保持与裸整数一致的缓存密度 |
| **严格身份判等** | 比较完整类型时同时核验类型构造头与所绑定的运行时身份 `cal` | 编译期避免“拿通道 A 的校准参数算通道 B 的数据” |
| **作用域逃逸检查** | 依赖项必须在结果跨越的作用域边界外仍然有效且可取得 | 防止返回依赖已销毁局部栈变量的悬空依赖类型 |

---

## 五、 下一篇预告

在开发包含数百个模块的大型工程时，我们希望修改一个函数的内部实现时，不会迫使整个工程重新检查所有上层模块；同时，当我们在代码中使用 `build.mode` 等编译期配置或定义相互递归的函数与常量时，需要清楚哪些依赖结构是合法的无环图，哪些会构成非法的编译期求值死循环。

下一篇 **[Flurry 演进手记 (187)：大型工程的接口解耦与编译期依赖边界——函数签名隔离、构建配置感知与求值环路防范](./187-fine-grained-incremental-queries-and-cycle-recovery.md)**，我们将探讨模块化工程的最佳实践。
