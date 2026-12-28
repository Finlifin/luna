# 导入与再导出

**语言：** [English](../../../../docs/code-organization/imports-and-reexports.md) · 简体中文

## Intro

在大型多模块工程中，反复书写冗长的完全限定路径会降低代码可读性，同时库作者也经常需要把分散在内部子模块中的稳定声明统一汇总到包根或门面模块对外发布。Flurry 通过 `use` 与 `pub use` 统一承担这两种职责：`use` 在当前作用域为已有声明建立便捷的局部名称绑定；`pub use` 则进一步把该名字作为所在模块的显式公开再导出入口交付给外部使用者。

理解本篇所有规则的钥匙是一条核心不变式：**导入路径与局部别名可以自由变化，但原始声明身份永远守恒**。无论判断两个名字是否冲突、合并多条菱形路径，还是求解模块间的循环导入，编译器最终裁决的依据都是它们所指向的**原始声明身份（origin declaration identity）**，而非源码文本或导入书写次序。同时，为了支撑单趟闭合的增量编译模块出口计算，Flurry **严格禁止公开通配再导出（`pub use A.*;`，报 `E4015`）**，要求所有对外暴露的再导出接口（包括各包的 `prelude`）均显式列明符号清单。

## 语法

~~~text
use_statement -> visibility? use path
visibility -> pub | private
projection_path -> path . id
projection_multi_path -> path . { path* }
projection_all_path -> path . *
path_as_bind -> path as id
~~~

语法结构与语义分工如下：

| 语法形式 | 典型示例 | 职责与限制 |
|---|---|---|
| **单项导入** | `use codec.Packet;`、`pub use codec.Packet;` | 引入单个具名声明；要求目标唯一且在当前作用域可访问 |
| **分组导入** | `use codec.{Packet, version};`、`pub use a.{Foo, sub.Bar};` | 花括号内每个子 `path` 均接在共同前缀之后逐项展开，并保留各自原始源位置 |
| **别名绑定** | `use codec.Packet as WirePacket;` | 用 `as id` 为所选目标建立新的本地名称（可嵌套在分组导入内，如 `use codec.{Packet as WirePacket, version};`） |
| **局部通配导入** | `use std.prelude.*;`、`private use detail.*;` | 仅允许用于**模块内部局部导入**，汇集来源容器中当前作用域可访问的全部成员 |
| **公开通配再导出（禁止）** | `pub use foo.*;` | **静态拒绝（`E4015`）**；对外再导出必须显式列出符号清单 |

基础标识符起点与前导点 `.` 父级定位规则见[作用域与路径](scope-and-paths.md)。

## 正式定义

### 三档可见性的名称绑定语义

`use` 语句前缀的可见性修饰符决定了新建立的名称入口对谁可见，三者均使合法引入的名称在当前作用域内可用：

| 语句形式 | 新入口的访问范围 | 关键限制 |
|---|---|---|
| **无修饰 `use path;`** | 所在 `package` 内部可见 | 仅提供包内便捷名称，不成为对外公共 API |
| **`private use path;`** | 所在模块及其全部子模块可见 | 兄弟模块及更外层模块不可经此入口访问 |
| **`pub use path;`** | 全局公开出口（供外部包与同包使用者访问） | 必须显式列明符号（禁止 `*`，报 `E4015`），且**原始声明本身必须为 `pub`**（详见[可见性](visibility.md)） |

导入本身具有严格的**零副作用、零身份复制**契约：
1. 导入一个函数、常量或模块**绝不执行**被导入函数或重新运行文件的 `comptime` 主体；
2. 导入**绝不产生**新的名义类型声明、新的 trait implementation 归属权或额外的运行时存储；
3. 为声明建立 `as` 别名**绝不改变**原声明的 `comptime` / `runtime` 阶段属性、纯度或资源契约；
4. 显式导入是对目标名称的强制要求：若路径不存在、中间或目标权限不足，或与本层另一个确定命名项指向不同原始声明，均在声明处直接报静态错误（不享有“尚未使用”的延迟宽容）。

### 局部通配汇集、禁止 `pub use ...*` 与层级优先级

1. **普通通配 `use A.*;` 的汇集边界**：普通通配（包括无修饰 `use A.*;` 与 `private use A.*;`）仅限模块内部局部导入使用。它汇集来源容器 `A` 中**导入位置拥有访问权限的全部有效成员**（包含同包内合法可访问的默认包内成员，但不包含 `A` 对当前导入者不可见的 `private` 成员）。
2. **禁止公开通配再导出（`E4015`）**：任何 `pub use A.*;` 均被静态拒绝并报告诊断码 **`E4015`**。包括各内置包和用户库的 `prelude` 在内，所有公开再导出都必须使用显式单项或分组清单（如 `pub use A.{Foo, Bar};`）。这一硬约束确保编译器只需单趟扫描即可闭合任意模块的公开导出集合，避免下游增量编译因跨包通配扩散发生雪崩失效（详见[增量编译架构](../compilation/incremental-architecture.md)）。
3. **容器成员不继承词法父级**：一个容器 `M` 的有效成员严格等于 **`M` 的直接声明 + `M` 内部合法建立的导入入口**，**绝不包括**仅在 `M` 内部通过词法父级查找到的外围名称。因此，某个子模块内部可以调用包根导入的 `println`，绝不代表该子模块自身拥有或导出了 `println` 成员。
4. **同层优先级与延迟诊断**：在同一作用域层级内，**直接声明与显式导入严格优先于通配导入项**。两条局部通配导入引入了同名但不同原始声明的候选时，导入语句本身不立即报错，歧义延迟到代码实际使用该名字时报告。

### 原始声明身份、去重合并与歧义裁决

当作用域内经由多条路径（例如菱形再导出或多个通配）汇聚出针对同一名字 `N` 的候选来源集合时，解析器严格按以下规则裁决：

| 候选来源集合特征 | 裁决结果 | 补充边界说明 |
|---|---|---|
| 多条路径最终指向**同一个原始声明身份** | **唯一（合并去重）** | 保留至少一条合法访问证明即可通过；导入书写次序无影响 |
| 同一优先级下存在多个**不同原始声明身份** | **歧义（Ambiguous）** | 即使两个结构体字段布局完全相同、两个常量求值结果相等，也不构成同一原始声明 |
| 找不到任何真实的原始声明来源 | **缺失（Missing）** | 包含仅靠空环互相引用而无真实源声明的情况 |
| 原始声明存在，但当前访问者对全部可用路径均无权限 | **访问错误（Access Denied）** | 绝不因为某条路径越权就去外层另寻同名项 |

#### 歧义报告时机精确矩阵

不同种类的导入与导出对歧义的报告时机有着明确分工，绝不把提供方的接口缺陷推卸给下游调用方：

| 场景 | 报告时机 | 理由 |
|---|---|---|
| **内部局部通配竞争**（如 `use first.*; use second.*;` 均含 `value`） | 延迟到**实际引用 `value` 时**报告 | 允许模块引入多个工具通配并在仅用到非冲突项时正常工作，或通过补充一条显式 `use first.value;` 消歧 |
| **同层显式命名项冲突**（如两条显式 `use` 引入不同来源的 `Packet`，或显式 `use` 与直接声明同名） | **定义/导入处立即报告** | 显式声明直接占用确定槽位，不存在延迟消歧空间 |
| **公开出口冲突**（如提供包内两条 `pub use` 或 `pub` 声明暴露不同来源的同名公开项） | **由提供包立即报告** | 即使当前没有任何下游消费者引用该公开出口，提供包自身也必须拒绝存在歧义的公开 API |
| **显式导入缺失/越权** | **导入处立即报告** | 显式导入本身即是对目标路径有效性的断言，不等待后续是否被调用 |

### 循环导入与再导出的收敛语义

大型模块树中难免出现相互引用的模块边界，Flurry 允许模块之间存在循环导入与再导出，但必须满足**有根性（groundedness）**与**无副作用收敛**：

1. **环本身绝不凭空制造声明**：名称必须能沿着有限条导入边追溯到某个真实存在的直接声明来源；同一个原始声明沿着环绕回原模块时，按原始身份去重，**绝不会**分裂出第二个身份。
2. **空通配环稳定为空**：若 `mod a { use .b.*; }` 与 `mod b { use .a.*; }` 相互通配且两侧均无其他声明，则求解稳定收敛为空集合，本身不报错；但若某处显式要求 `use a.Foo;`（而环中并不存在真实声明 `Foo`），则最终在稳定后报告名称缺失并给出循环依赖提示。
3. **严格隔离其他编译阶段的环**：名称导入关系允许成环，**绝不授权**构建准备环（宏脚本与消费者互相等待）或 `comptime` 求值环（常量定义互相递归依赖）。

#### 不同循环形态的收敛与诊断对照表

| 循环形态 | 是否合法 | 不动点收敛结果与诊断行为 |
|---|---|---|
| 有真实种子的局部通配环（`left` 显式引入 `source.Packet`，`left` 与 `right` 互写 `use ...*;`） | **合法** | 种子沿环传播并按原始身份去重，两模块均唯一解析到 `source.Packet` |
| 无真实种子的纯局部通配空环（`a` 与 `b` 互写 `use ...*;` 且无声明） | **合法** | 稳定收敛为空成员集合；仅在外部尝试查询环内不存在的名称时报错 |
| 显式互导环且无真实声明种子（`a` 写 `use .b.X;`，`b` 写 `use .a.X;`） | **静态拒绝** | 显式导入要求目标唯一存在；不动点稳定后无真实来源，报告缺失并打印互赖环 |
| 双种子冲突局部通配环（`left` 含 `source1.P`，`right` 含 `source2.P` 并互写通配） | **视使用情况** | 本地直接/显式项在各自模块优先占位；在第三方同时通配两者处，实际引用 `P` 时报歧义 |
| 任意包含 `pub use ...*;` 的公开通配环 | **静态拒绝（`E4015`）** | 语法/预检阶段直接禁止公开通配再导出，根本不进入环传播 |

#### `use`、`pub use` 与 `typealias` 的精确职责分工

在整理包内短名与对外公共接口时，容易把导入别名与类型别名混为一谈。下表厘清三者的本质差异：

| 机制 | 语法形式 | 适用实体种类 | 是否引入新声明身份 | 是否改变定义包归属 |
|---|---|---|---|---|
| **普通导入/别名** | `use a.Foo as Bar;` | 任意静态声明（类型、值、模块、trait、effect） | 否（仅在当前作用域建立名称入口） | 否 |
| **显式公开再导出** | `pub use a.Foo as Bar;` | 任意原始可见性为 `pub` 的静态声明 | 否（建立公开出口指向同一原始声明） | 否（归属仍属原定义包） |
| **类型别名** | `pub typealias Bar = a.Foo;` | 仅限类型表达式（可含具体类型实参，如 `Vec<u32>`） | 别名本身是具名声明，但其指代的归一化类型与右侧相同 | 否（不创建新名义类型；需新名义类型请用 `newtype`） |

## 常见示例

### 示例一：分组导入与本地别名（同一身份）

~~~flurry
use std.prelude.*;

mod codec {
    struct Packet {}

    fn version() -> u32 {
        2
    }
}

use codec.{Packet, version};
use codec.Packet as WirePacket;

test grouped_and_aliased_import {
    let packet: WirePacket = Packet {};
    println("{}", version());
}
~~~

输出 `2`。`WirePacket` 与 `Packet` 在解析后指向同一个原始声明 `codec.Packet`，因此 `Packet {}` 可以直接赋值给类型为 `WirePacket` 的绑定。

### 示例二：显式导入在同层消除局部通配竞争

~~~flurry
use std.prelude.*;

mod first {
    fn value() -> u32 { 1 }
}

mod second {
    fn value() -> u32 { 2 }
}

use first.*;
use second.*;
use first.value;

test explicit_beats_glob {
    println("{}", value());
}
~~~

输出 `1`。行为要点如下：
- `use first.value;` 是确定命名项，在同一作用域层级中严格优先于 `use first.*;` 与 `use second.*;`；
- 交换 `use first.*;` 与 `use second.*;` 的书写顺序完全不改变解析结果；
- 若删去 `use first.value;`，两条通配语句本身仍然合法，但调用 `value()` 时会在使用点报通配歧义错误。

### 示例三：显式公开再导出精选对外接口并过滤内部辅助项

~~~flurry
mod implementation {
    pub fn version() -> u32 { 4 }
    fn scratch_size() -> u32 { 8 }
}

pub use implementation.version;
~~~

所在包在包根公开了 `version`，而将默认包内可见的 `scratch_size` 留在内部。此处必须显式写出 `pub use implementation.version;`：
- 写成 `pub use implementation.*;` 会直接触发 **`E4015`**（禁止公开通配再导出）；
- 写成 `pub use implementation.scratch_size;` 会因 `scratch_size` 原始可见性不足而被拒绝。

### 示例四：本地直接声明优先于同层局部通配

~~~flurry
mod source {
    pub struct Packet {}
}

mod facade {
    use .source.*;
    struct Packet {}
}
~~~

在 `facade` 内部，直接声明的 `struct Packet {}` 属于确定命名项，优先于局部通配 `use .source.*;`，因此 `facade` 中解析到的 `Packet` 是本地包内可见的 `facade.Packet`，不会与 `source.Packet` 产生歧义。

### 示例五：菱形再导出路径按原始身份去重合并

~~~flurry
mod source {
    pub struct Packet {}
}

mod first {
    pub use .source.Packet;
}

mod second {
    pub use .source.Packet;
}

use first.*;
use second.*;

fn packet() -> Packet {
    Packet {}
}
~~~

尽管 `Packet` 同时经由 `first.*` 与 `second.*` 两条通配路径进入当前作用域，但由于两者最终追溯到**同一个原始声明 `source.Packet`**，去重合并后结果唯一，函数 `packet()` 合法通过。

### 示例六：带有真实来源的局部通配循环

~~~flurry
mod source {
    pub struct Packet {}
}

mod left {
    use .source.Packet;
    use .right.*;

    pub fn make() -> Packet { Packet {} }
}

mod right {
    use .left.*;

    pub fn make() -> Packet { Packet {} }
}

comptime {
    assumes left.make'type == right.make'type;
}
~~~

追踪收敛过程：
1. `left` 通过显式导入 `use .source.Packet;` 引入了真实来源事实 `source.Packet`；
2. `right` 通过局部通配 `use .left.*;` 接收到 `left` 中的有效包内成员 `Packet`（指向 `source.Packet`）；
3. `left` 中的 `use .right.*;` 将 `source.Packet` 绕环带回 `left`，但与已有原始身份合并且被显式项占位，不动点立即收敛；
4. 因此 `left.make` 与 `right.make` 的返回类型完全同一，`assumes` 成立。若删除 `source.Packet` 及其显式导入，左右通配环将稳定收敛为空，后续尝试引用 `Packet` 时才会报缺失错误。

### 示例七：反例——提供包立即拒绝歧义公开出口与公开通配再导出

以下两个独立拒绝案例均在**提供包自身编译检查阶段**即被拦截，无需等待下游引用：

~~~flurry
mod first {
    pub struct Packet {}
}

mod second {
    pub struct Packet {}
}

-- 拒绝：不同原始声明来源的同名公开再导出冲突
pub use first.Packet;
pub use second.Packet;

-- 拒绝（E4015）：禁止公开通配再导出，必须显式列明符号清单
pub use first.*;
~~~

### 示例八：反例——两跳别名与结构相同类型均不改变身份判定

~~~flurry
mod alpha {
    pub struct Point { x: u32, y: u32 }
}

mod beta {
    pub struct Point { x: u32, y: u32 }
}

mod alias_a {
    pub use .alpha.Point as P1;
}

mod alias_b {
    pub use .beta.Point as P2;
}

-- 非法示例：即便 alpha.Point 与 beta.Point 字段结构完全一致，
-- 它们的原始声明身份不同，显式引入同名别名构成冲突
use alias_a.P1 as SharedPoint;
use alias_b.P2 as SharedPoint;
~~~

结构等价绝不构成声明身份等价；跨越多跳别名的不同名义声明依然会被准确识别为冲突。

### 示例九：合法多级分组导入与嵌套别名

分组路径允许在花括号内部继续嵌套子路径投影与 `as` 重命名，所有子路径共享同一前缀求值并保留各自独立的源位置：

~~~flurry
use std.prelude.*;

mod net {
    mod tcp {
        pub struct Stream {}
        pub fn default_port() -> u32 { 8080 }
    }

    mod udp {
        pub struct Socket {}
    }
}

use net.{
    tcp.{Stream as TcpStream, default_port},
    udp.Socket as UdpSocket,
};

test nested_group_imports {
    let s = TcpStream {};
    let u = UdpSocket {};
    println("{}", default_port());
}
~~~

输出 `8080`。如果分组中任意一项路径无效或权限不足，诊断会精确指向花括号内出错的那一条具体子路径，而不会笼统把整条分组 `use` 标红。

### 示例十：反例——无真实来源的显式循环导入与未使用的局部通配歧义

~~~flurry
-- 反例 1：显式导入环缺少真实声明种子，稳定后直接报错
mod cycle_a {
    use .cycle_b.Ghost;
}

mod cycle_b {
    use .cycle_a.Ghost;
}
~~~

与反例 1 相对，内部局部通配产生的潜在冲突若始终未被使用，则不阻止模块编译；但一旦出现实际引用即报错：

~~~flurry
mod left_num {
    fn value() -> u32 { 1 }
    fn only_left() -> u32 { 10 }
}

mod right_num {
    fn value() -> u32 { 2 }
    fn only_right() -> u32 { 20 }
}

mod consumer_ok {
    use .left_num.*;
    use .right_num.*;

    -- 合法：仅使用无冲突的 only_left 与 only_right，不触发 value 的通配歧义
    fn sum() -> u32 {
        only_left() + only_right()
    }
}

mod consumer_ambiguous {
    use .left_num.*;
    use .right_num.*;

    -- 非法示例：实际使用 value() 时触发内部局部通配歧义
    fn bad() -> u32 {
        value()
    }
}
~~~

### 示例十一：反例——子模块不能把经词法父级看到的名称当作自身成员再导出

~~~flurry
use std.prelude.*;

mod inner {
    -- inner 内部可以经词法父级调用 println，但 println 并非 inner 自身的成员
    fn helper() {
        println("inside inner");
    }
}

-- 非法示例：inner 容器自身既未直接声明也未导入 println
use inner.println;
~~~

容器成员严格限定为直接声明与本容器内的合法 `use` 入口，词法外围可见项绝不渗入子模块的成员列表。

## 与 Rust / Zig / C / C++ 的关键差异

| 对照语言 | 导入与再导出机制对比 |
|---|---|
| **Rust** | Rust 的 item 与显式导入同样可以遮蔽同层 glob，同一原始项经多条 glob 引入也可去重合并（参见 [Rust `use`](https://doc.rust-lang.org/reference/items/use-declarations.html)、[Rust 名称解析](https://doc.rust-lang.org/reference/names/name-resolution.html)）。核心差异有两点：（1）Flurry 使用统一命名空间而非多命名空间；（2）Flurry **禁止公开通配再导出（`pub use A.*;` 报 `E4015`）**以保障单趟闭合的增量导出表 |
| **Zig / C++** | Zig 可通过 `pub const Foo = @import("...").Foo;` 将成员绑定为公开声明，C++ 通过 `using`-declaration 引入成员（参见 [Zig `@import`](https://ziglang.org/documentation/master/#import)、[C++ `using`](https://eel.is/c++draft/namespace.udecl)）。Flurry 的 `pub use` 额外受原始声明许可上限与显式符号清单约束 |
| **C** | C 没有声明级再导出语句，通常通过头文件 `#include`、包装函数或预处理宏暴露接口；头文件包含做源文本拼接，而 Flurry 的 `use` / `pub use` 严格保持已有声明的语义身份（参见 [C 头文件](https://gcc.gnu.org/onlinedocs/cpp/Header-Files.html)） |

## 运行时实现设计引导

1. **零运行时派发与转发开销**：解析完成后的普通导入与再导出不生成任何查找表、重映射跳板或运行时包装函数。无论源码通过原始路径还是多跳再导出别名调用函数，代码生成层均直接引用同一目标函数符号（调试信息 DWARF/符号表仍可保留用户书写的本地入口与别名映射以改善调试体验）。
2. **不替代显式转换契约**：`pub use` 只改变名字可达性，**绝不**自动合成动态接口封装（`dyn`）、C ABI 包装桩或资源所有权转换。只有当源码显式编写了相应语言转换操作时，后端才按其自身契约生成代码。

## 编译器实现引导

### 核心语义数据结构与查询模型

实现导入与再导出解析器时，逻辑上至少需要维护四类独立概念（物理布局可采用 DOD/SoA 紧凑存储）：

| 逻辑实体 | 必须保存的核心字段 |
|---|---|
| **原始声明（Origin Declaration）** | 稳定声明身份 `DefId`、所属定义包、声明许可域（全局/包内/模块及后代）、直接承载作用域 |
| **名称入口（Binding Entry）** | 所在作用域、入口可见性、来源类别（直接声明 / 显式导入 / 通配候选）、最终指向的原始声明身份 |
| **导入关系（Import Edge）** | 路径起点定位、每一段的解析依赖、来源访问证明（`source_proof`）、依赖该导入的下游消费者集合 |
| **查询状态（Resolution State）** | 五态枚举：`Pending`（待解）/ `Missing`（无来源）/ `Unique`（唯一）/ `Ambiguous`（歧义）/ `AccessDenied`（访问失败） |

实现时务必注意：**本地查找必须同时考虑普通 `use` 与 `pub use`；来源容器成员查询必须读取来源容器的全部有效成员（直接声明 + 合法导入入口），绝不能只扫描直接声明表。**

### 六步“先登记，后传播”求解管线

1. **静态预登记与显式占位**：先扫描登记每个静态容器中的全部直接声明，并预先为每条显式 `use` / `pub use` 登记其引入的确定名字槽位。不同确定项的冲突在获得真实原始身份后裁决；处于待解态的显式导入**必须保持占位**，阻止同层通配项趁虚填补。同时在语法/预检阶段直接拦截所有 `pub use ...*` 并报告 `E4015`。
2. **分组路径拆解**：将 `path.{a, b as c}` 拆解为共享前缀求解任务与各子选择任务，严格保留每项原始源码 span 用于精确诊断；定位与逐段访问沿用统一路径权限规则。
3. **构建分类查询依赖图**：区分三类查询节点——**容器成员查询**、**普通词法查询**与**公开出口查询**，避免混淆词法父级与容器成员。
4. **强连通分量（SCC）分析**：对存在循环导入依赖的模块子图建立强连通分量；明确标记**已有直接声明**为事实传播的唯一真实种子来源，纯导入引用边本身不产生新声明。
5. **受控通配不动点传播**：在未被显式命名项占位的槽位上沿导入边传播局部通配候选，按原始声明身份去重合并，同时为每个入口保留至少一条合法访问证明边。
6. **分量收敛后统一验证发布**：待当前 SCC 稳定收敛后，统一执行显式导入唯一性校验、访问权限复核以及提供包的公开出口无歧义检查，确认无误后再向后续阶段发布冻结符号表。

### 有限工作队列不动点算法

对于路径前缀已确定、同层显式遮蔽占位已登记完毕的一个导入分量，可以采用如下可证终止的有限工作队列算法：

~~~text
facts = direct_declaration_facts()
queue = newly_added_facts(facts)
while queue is not empty:
    fact = queue.pop()
    for edge in consumers(fact):
        if blocked_by_explicit_name(edge, fact.name):
            continue
        if eligible_for_this_import(edge, fact):
            add_origin_and_support(edge.destination, fact, queue)
validate_required_names_and_public_exports()
~~~

算法健全性的四条关键约束：
- **有限状态去重保证终止**：事实集合以四元组 `(作用域, 名字, 原始声明身份, 入口许可)` 去重，支持关系仅记录直接导入边，**绝不保存无限长的绕环路径列表**，从而保证在有限声明集上必然终止；
- **未决前缀隔离**：路径前缀本身尚未解出的导入边**绝不能**提前当作已确定边加入工作队列；待解前缀必须保留全部可能来源，直至前缀完成唯一性与访问检查后才向消费者发布边；
- **禁止无条件求并集**：显式占位阻断、可见性过滤与路径唯一性是传播的先决条件，不能粗暴地对所有可达声明求并集；
- **失败不泄漏**：任何被要求的显式导入路径一旦最终判定为歧义、越权或无来源，其绑定结果以及依赖该结果的下游绑定均不得交付，且必须保留支持依赖追踪以防止悬空候选变成孤立的假来源。

### 终止诊断与时间复杂度

- **空环 vs 缺失显式名**：纯由局部通配构成的空分量可以合法收敛为空；若分量中包含对某名字的显式导入要求却无任何真实声明种子，则报告缺失并打印相互等待的导入链。当分量中出现多个不同原始来源竞争同一名字时，绝不允许以任意顺序挑选其一强行破环，而应按“内部使用延迟报歧义 / 公开出口立即报冲突”的规则精确诊断。
- **复杂度边界**：设分量内有效候选事实总数为 `F`，固定导入边数为 `E`，工作队列的传播上界为 **`O(F * E)`**（通过按名称建索引可将无关边访问大幅削减）。路径前缀求解、属性求值与访问证明成本单独计费；实现者**绝不能**假设每条 `use` 语句线性扫描一遍即可处理任意传递与循环导入。

### 增量编译缓存失效与回归验收清单

- **缓存依赖集合**：每条名称解析缓存条目至少依赖（a）来源容器的有效成员集合、（b）所查询名字的存在/缺失状态、（c）公开出口集合、（d）相关声明的许可域，以及（e）当前层的显式遮蔽占位表。向来源模块**新增**一个同名声明必须使此前唯一的局部通配结果失效并重算；**删除**某个声明源必须连带撤销所有失去全部支持边的传播事实。
- **强制回归验收矩阵**：全量编译与增量编译在以下九类场景中必须产出**完全一致**的声明身份、访问权限与诊断结果：

| 验收场景 | 核心检查点 |
|---|---|
| 两跳及以上别名链 | 最终原始声明身份与权限上限保持不变 |
| 菱形多路径导入 | 同一原始声明正确去重合并，不误报歧义 |
| 带种子的局部通配循环 | 稳定收敛至唯一原始声明，且不生成无限路径 |
| 空局部通配循环 | 稳定收敛为空；显式查询不存在项时报缺失与依赖链 |
| 公开出口冲突 | 提供包无下游消费者时立即报错 |
| 公开通配再导出（`pub use A.*;`） | 立即报 `E4015`，拒绝开放式通配导出 |
| 同包内默认通配 | 正确汇集包内可见成员并过滤不可见 `private` 项 |
| 本地非公开项遮蔽外部公开项 | 确定命名项优先于通配，不回退到外部公开项 |
| 交换声明与文件扫描顺序 | 解析结果、身份与诊断完全与声明/枚举次序无关 |

### 单趟闭合公开导出表与 `E4015` 架构意义

为什么 Flurry 在语言规范层明确禁止 `pub use A.*;`（`E4015`）而仅允许模块内部局部通配 `use A.*;`？其架构依据可直接归结为三条增量编译不变量：

1. **包外接口表可单趟静态枚举**：对任意库包 `L`，只需扫描各模块的直接 `pub` 声明与显式 `pub use` 列表，即可无需递归展开外部依赖的通配集合就精确封闭出 `L` 的公开导出清单；
2. **消除跨包通配雪崩失效**：若允许 `pub use dep.*;`，则上游依赖 `dep` 仅仅新增一个不相关的 `pub` 辅助函数，就会改变中间包 `L` 的公开导出表面积，进而触发所有间接依赖 `L` 的下游包大面积名称重解析甚至突发歧义；
3. **显式 `prelude` 可审计**：即便各内置包和用户库提供 `prelude` 模块供消费者写局部 `use pkg.prelude.*;`，`prelude` 模块自身也必须通过显式 `pub use ...` 清单维护对外承诺的符号集合，使每一次公共 API 增删都在源码 diff 中清晰可见。

### 完整工作队列不动点演化追踪示例

以示例六中的 `left` / `right` 局部通配循环为例，工作队列的实际收敛步数严格有限：

~~~text
初始事实（Step 0）：
  direct(source, "Packet")  = origin(source.Packet)
  explicit(left, "Packet")  = origin(source.Packet)  [已由显式导入求解并占位]
  direct(left, "make")      = origin(left.make)
  direct(right, "make")     = origin(right.make)

传播队列（Step 1）：
  pop (left, "Packet", origin(source.Packet))
    ─► 沿边 right <- left.* ：right 无显式 "Packet" 占位且访问合法
    ─► 新增事实 (right, "Packet", origin(source.Packet)) 入队

传播队列（Step 2）：
  pop (right, "Packet", origin(source.Packet))
    ─► 沿边 left <- right.* ：被 left 的显式占位 "Packet" 阻断，跳过
  pop (left, "make", origin(left.make))
    ─► 沿边 right <- left.* ：被 right 的直接声明 "make" 阻断，跳过
  pop (right, "make", origin(right.make))
    ─► 沿边 left <- right.* ：被 left 的直接声明 "make" 阻断，跳过

队列清空（Step 3，不动点到达）：
  校验通过，向类型检查阶段发布冻结结果：left.Packet == right.Packet == source.Packet。
~~~

整个过程无需保存任何无限路径序列，且完全不依赖模块登记或边遍历的物理顺序。

### 完整错误码与诊断对照矩阵

为了保证用户与工具链获得稳定、可定位的报错信息，导入与再导出解析器应按以下六类错误精确分流诊断：

| 诊断类别 | 典型触发语句 | 必须包含的诊断上下文 |
|---|---|---|
| **禁止公开通配再导出（`E4015`）** | `pub use a.*;`、`pub use a.sub.*;` | 指向 `*` 位置，并提示改用显式符号清单 `pub use a.{...};` |
| **提供包公开出口歧义** | 同模块内 `pub use first.Packet; pub use second.Packet;` | 同时标出两个不同原始声明的定义位置与竞争入口位置 |
| **同层显式命名项冲突** | 同一作用域存在 `struct T {}` 与 `use other.T;` | 标明两项分别指向的不同原始声明身份，说明确定项同层不可重名 |
| **局部通配使用点歧义** | `use a.*; use b.*;` 后实际引用冲突符号 `value()` | 标出使用点以及提供不同原始声明的全部通配来源边 |
| **显式导入目标缺失 / 无根循环** | `use missing.Foo;` 或无种子互导环中的 `use .b.Ghost;` | 若涉及循环，完整列出环上的相互依赖边，说明环本身不产生声明 |
| **再导出扩大原始可见性** | 对默认包内或 `private` 声明执行 `pub use` | 明确指出原始声明的定义处及实际许可域，说明别名层数不能提升许可 |

### 与其他子系统的边界接口

- **与[可见性](visibility.md)协同**：每一条 `use` 边在建立时即执行来源路径逐段权限检验，并保存 `source_proof`；消费者通过 `pub use` 访问时只需检验新入口与原始声明许可，不重验隐藏中间路径；
- **与[内置包](builtin-packages.md)协同**：五个默认 prelude 以普通包根局部通配边的方式注入上述同一张依赖图，天然享有原始身份去重与本地确定项优先遮蔽语义，绝不走任何硬编码旁路；
- **与[增量编译架构](../compilation/incremental-architecture.md)协同**：由于 `E4015` 保证了每个模块的公开导出表可在单趟扫描内闭合，跨包依赖失效的粒度可精确收敛到实际被消费的公开符号集合。

### 局部通配与显式再导出速查清单

日常编写库包与应用程序时，可对照以下四条简洁守则避免几乎全部导入相关编译错误：

| 编码需求 | 推荐写法 | 应避免的错误写法 |
|---|---|---|
| 在模块内部便捷引入标准库或内部辅助符号 | `use std.prelude.*;` 或 `use detail.{a, b};` | 假定 `std.prelude` 自动生效而不写导入 |
| 在包根或 `prelude` 对外统一导出子模块公开 API | 显式 `pub use sub.{Foo, Bar};` | `pub use sub.*;`（直接触发 **`E4015`**） |
| 消除两条局部通配引入的同名竞争 | 在同层补写一条显式 `use first.value;` | 尝试调换两条 `use ...*;` 的先后顺序（次序无效） |
| 为外部依赖包的类型创建可写本地 `impl` 的新类型 | 使用 `pub newtype Local = dep.T;` | 使用 `pub use dep.T as Local;`（不转移定义包归属） |

### 典型跨包门面与 `prelude` 组织范式

一个规范的库包 `prelude` 应当以显式分组清单声明其全部对外承诺的符号，例如：

~~~flurry
-- src/prelude.fl
pub use .codec.{Packet, Header};
pub use .limits.default_limit;
~~~

消费者模块随后可以在自身包根或局部模块中写：

~~~flurry
use my_lib.prelude.*;
~~~

这种组合方式兼具两项优势：
1. 库包侧 `src/prelude.fl` 通过显式 `pub use` 清单满足单趟闭合导出契约（完全规避 `E4015`），每一次增删公共导出都清晰可审计；
2. 消费者侧仍可通过一条局部 `use my_lib.prelude.*;` 便捷引入全部精选常用符号，且在发生同名竞争时可随时通过局部显式 `use` 精确消歧。

通过将“内部便捷通配”与“外部显式导出清单”明确分界，Flurry 在不牺牲包内编码简洁性的前提下，换取了确定性的跨包接口审计能力与高效增量编译性能。
