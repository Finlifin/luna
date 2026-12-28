# 包归属与实现一致性

**语言：** [English](../../../../docs/traits/coherence.md) · 简体中文

## Intro

在开放的多包生态中，如果允许任意包随心所欲地为任意外部类型实现任意外部接口，就会产生严重的菱形依赖冲突：两个彼此互不知晓的第三方库各自合法地为同一对 `(Trait, Type)` 提供了不同实现，一旦某个下游应用同时依赖这两个库，程序便立刻陷入不可调和的歧义。一致性检查（coherence）通过把**包归属权约束（孤儿规则）**与**实现重叠检测**结合在一起，确保程序在任意合法依赖组合下都能得到唯一、可追踪且确定的实现。

具体而言，一个包自然可以为自己定义的接口或自己定义的类型补充实现；而当一个包希望为外部接口与外部包装的组合提供扩展时，必须出示清晰、有序的本地定义归属依据，使潜在的冲突责任始终落在可静态定位的单一包内。

需要区分两道独立门禁：**包归属**决定当前包是否有资格声明某条 `impl`；**一致性检查**决定多条拥有合法归属的 `impl` 能否在同一个实现世界中共存。通过包归属检查绝不免除后续的重叠与一致性检查。

## 语法

~~~text
impl_trait_def -> comptime? unsafe? final? impl (':' id)? not? expr for expr clauses? { (assoc_decl | definition | statement)* }
impl_def -> comptime? impl (':' id)? expr clauses? { (definition | statement)* }
impl_use_def -> impl use use_path ';'?
newtype_def -> newtype id(<parameter*>)? = pub? expr
typealias_def -> typealias id(<parameter*>)? = expr
~~~

需要严格区分普通词法导入与具名实现挂载：
- 普通 `use path;` 仅控制词法名称的可见性与访问路径，绝不向当前模块注入或隐藏规范实现世界中的任何 `impl`；
- `impl use path;` 是包内专用的挂载声明，用于将同包内的包私有具名实现（`impl:name` / `comptime impl:name` / `derive:name`）显式挂载到类型或 trait 的合法定义作用域，使其升级为规范实现。

## 正式定义

### 定义归属

每个名义类型声明（`struct`、`enum`、`union`、`newtype` 以及范式头声明）与每个 trait 声明都具有唯一且不可变更的**定义包**。围绕定义包归属，以下四条基本事实构成一切检查的前提：

1. **`typealias` 不创造归属**：`typealias` 只是透明的类型别名，完全保留右侧归一化类型的原始声明身份与定义包，绝不会因为本地包为外部类型起了新名字就使其变成本地定义。
2. **`newtype` 建立新归属**：`newtype` 创造一个全新的名义类型身份，其定义包即当前包，因此本地包完全拥有为该 `newtype` 实现外部 trait 的资格。
3. **普适值不授予归属**：数值（如 `42`）、字符串（如 `"json"`）、`bool`、`Symbol`（如 `.json`）等任何包都可以自由构造的普适编译期值，本身没有独占归属权，不能作为满足外部 trait 归属检查的本地依据。
4. **固有实现与本地 trait 的直接归属**：
   - 固有实现（`impl T { ... }`）永远属于主体名义类型 `T` 的定义包；
   - 若一条 trait implementation 实现的是**当前包定义的本地 trait**，则无论主体类型来自何处，均可直接在当前包声明（仍须通过重叠与主体资格检查）；
   - 若实现的是**外部包定义的 trait**，则必须通过下节的“有序本地身份规则”。

### 有序本地身份规则

当当前包为外部 trait 声明实现时，编译器首先将实现头归一到允许观察的规范形态，然后构造一条**有序检查序列**：先检查归一化后的主体类型，再按 trait 声明的参数顺序依次检查 trait 的全部显式语义实参。对序列中的每一项，均按其已暴露结构**从外到内、从左到右**逐节点遍历，并强制满足以下四条规则：

1. **必须遇到本地名义身份**：在整个有序遍历结束前，必须至少遇到一个归当前包所有的名义定义身份。
2. **本地身份之前禁止开放项**：在首次遇到该本地名义身份之前，绝对不允许遇到任何仍可自由替换的量化参数（如类型变量 `T`、未知值参数）或尚未确定的开放结构。
3. **本地头之后允许量化**：一旦命中一个本地名义头，该本地头内部嵌套的参数以及检查序列中排在其后的位置，均不再受“本地身份之前”的限制，可以自由出现量化参数。
4. **外部包装保持透明顺序**：外部包定义的泛型包装（例如外部 `Pair<_, _>`、`Vec<_>`）内部可以包含本地名义身份，但外部包装本身不会因此变成本地定义；遍历进入外部包装的参数列表时，继续执行完全相同的从左到右顺序检查。

为了防止借助语法伪装绕过归属检查，有序遍历只考察**实际归一化结果中具备真实语义身份的项**：
- 在源码中调用一个本地类型工厂函数，但该函数归一化后的结果是某个外部类型，不会仅仅因为源码里出现了本地函数名就满足归属规则；
- 写在 `where` / `requires` 子句中的类型等式（如 `where T, requires T == Local`）不能把原本不满足归属规则的开放实现头（`impl ForeignTrait for T`）事后追认成本地实现；决定归属权的结构形态必须直接显式写在可观察的实现头中。

下表汇总了外部 trait `Foreign` 与外部泛型包装 `Pair` 下的典型归属判定结果（假设 `Local` 归当前包所有）：

| 实现头 | 有序遍历序列 | 判定结果 | 原因 |
|---|---|---|---|
| `impl Foreign for Local` | `Local` | 通过 | 首位即本地名义身份 |
| `impl Foreign for Local<T>` | `Local<T>` | 通过 | 先遇到本地头 `Local`，其内部允许量化参数 `T` |
| `impl Foreign for Pair<Local, T>` | `Pair` → `Local` → `T` | 通过 | 在到达 `Local` 前仅经过外部头 `Pair`，未遇自由参数；到达 `Local` 后 `T` 合法 |
| `impl Foreign for Pair<T, Local>` | `Pair` → `T` → `Local` | 拒绝 | 在到达 `Local` 前遇到自由量化参数 `T` |
| `impl Foreign<Local> for T` | `T` → `Local` | 拒绝 | 先检查主体再检查 trait 实参；主体位置即遇到自由参数 `T` |
| `impl Foreign<T> for Local` | `Local` → `T` | 通过 | 主体已命中本地身份 `Local`，后续 trait 实参 `T` 允许量化 |
| `impl Foreign<.json> for u32` | `u32` → `.json` | 拒绝 | `u32` 为外部基础类型，`.json` 为普适 `Symbol`，全程无本地名义身份 |

有序本地身份规则的核心工程保证是“让冲突拥有唯一可追踪的定义责任”，它防止两个互不依赖的第三方包各自写出看似合法却必然在下游撞车的开放实现；但它本身不承诺“任意两个依赖库的新版本升级永远向后兼容”。因此，下游包在合流完整依赖图后，仍必须对整个可见实现世界执行一致性检查。

#### 有序归属遍历算法规范

为了保证不同编译单元对同一条外部 trait 实现做出完全一致的准入判断，有序遍历算法按如下确定性状态机执行：

~~~text
check_orphan_ordered(current_pkg, normalized_subject, normalized_trait_args):
    sequence = [normalized_subject] + normalized_trait_args
    for item in sequence:
        status = scan_node(current_pkg, item)
        if status == FOUND_LOCAL:
            return ALLOW
        if status == HIT_UNCOVERED_OPEN:
            return REJECT
    return REJECT   -- 遍历完整个序列仍未遇到任何本地名义身份

scan_node(current_pkg, node):
    node = expand_typealias(node)
    if node is quantified_param or unresolved_term:
        return HIT_UNCOVERED_OPEN
    if node is universal_value (int / float / bool / str / Symbol):
        return CONTINUE
    if node is nominal_head(args...):
        if owner_package(node.head) == current_pkg:
            return FOUND_LOCAL      -- 命中本地名义头，其内部 args 允许自由量化
        for arg in args:
            s = scan_node(current_pkg, arg)
            if s != CONTINUE:
                return s
        return CONTINUE
~~~

该算法明确解释了三个常见边界：
- **`expand_typealias` 先行展开**：任何本地 `typealias` 在进入节点判定前都还原为真实归一化目标，因此不会伪造本地身份。
- **普适值返回 `CONTINUE`**：遇到 `42`、`.json` 等普适常量时，既不授予本地归属，也不视作未覆盖的自由量化参数，遍历继续检查后续位置。
- **命中本地头立即返回 `ALLOW`**：一旦遇到当前包拥有的名义头（如 `Local<T>`），遍历即刻终止并通过，该头内部以及序列后方的全部量化参数均合法放行。

#### 本地闭合对与跨包开放对的判定边界

负实现与否定证据在包归属下呈现出清晰的二元划分：

| 对偶类型 | 归属条件 | 缺失正向实现时能否推导 `not (T :- C)` | 跨包稳定性依据 |
|---|---|---|---|
| 本地闭合对（Closed Local Orphan Pair） | 当前包同时拥有主体 `T` 与接口 `C` 的定义包归属 | **可以**（在包内穷尽检查无适用正向实现后成立） | 任何下游包均同时视 `T` 与 `C` 为外部项，按孤儿规则永远无法补充 `impl C for T` |
| 跨包开放对 | 主体 `T` 与接口 `C` 至少有一方不属于当前包，或主体含开放参数 | **禁止**（严禁开放世界 NAF） | 下游包可能合法拥有另一方或未来具体实参的归属权，除非存在显式 `impl not C` 或内建排除规则 |

### 可见世界与冲突

程序的**合法实现世界**由包依赖图与静态作用域共同决定。普通 `use` 语句只控制名称在词法上能否被写出来，既不能用来“遮蔽”或“隐藏”实现世界中已经存在的冲突，也不能靠调整导入先后顺序改变方法或实现的优先级。

在同一个实现世界中，一致性检查覆盖以下五类核心边界：

1. **同精度重叠判定**：针对同一主体与同一完整接口实例，任何两份具有相同结构精度的独立实现，都必须静态证明它们的共同适用范围为空（即不存在同时满足两份实现头与各自 `requires` 的合法实例）。如果求解器无法证明两者互斥，绝不能以“暂时还没找到反例”为由接受最终实现世界。不同结构精度的实现关系则按[实现选择与结构索引](implementation-resolution.md)处理；runtime phase 与 comptime phase 参与共同的一致性关系，详见[Trait 两相](../comptime/the-comptime-phases-of-traits.md)。
2. **显式负实现与跨包封锁（DR-0013 A1、DR-0014）**：显式负实现（`impl not C for T where ...`，DR-0013 A1）遵守与正向 `impl` 完全相同的定义归属与有序本地身份规则，并且参与全局一致性重叠检查：在同一主体与完整接口实例上，负实现与**任何正向实现（不限于同精度）**均不得存在共同适用实例。借助这一机制，标准库对 `*T`、`Rc<T>`、`MutexGuard<T>`、`Continuation`、`Slice<T>` 等非线程安全类型声明的 `impl not Send` / `impl not Sync`（DR-0014），能够在编译期静态封锁下游包试图利用本地类型参数为外部非线程安全包装（例如 `Rc<Local>`、`*Local`、`MutexGuard<Local>`）注入正向 `Send` / `Sync` 实现的行为。当且仅当当前包同时拥有主体 `T` 与接口 `C` 的定义归属权（本地闭合对）时，局部不存在正向实现才可作为开放世界稳定的否定依据；其余跨包开放对必须依赖显式负实现或语言内建排除规则。
3. **派生产物与默认方法**：通过 `derive` 生成的实现产物与手写 `impl` 执行完全相同的包归属和重叠冲突检查，不享有任何豁免。接口内的默认方法隶属于采用它的那份实现，绝不作为第二份独立实现参与重叠竞争。
4. **静态与 `loose` 边界**：静态定义以及在 `loose` 模式下延迟生成的定义，仍须遵守各自的可见性规则与最终一致性检查边界。
5. **证据不可改写**：一份已经通过验证并交付给泛型实例化或动态接口的实现证据，绝不能在下游通过另一次名称导入而被悄然替换成另一份实现。

### 具名实现的显式挂载（`impl use`）

在大型包内部，开发者常常希望将某个类型或 trait 的实现拆分到辅助子模块中编写，同时保持对外暴露为类型或 trait 的规范实现。为此，Flurry 允许在同包内将不带 `pub` 的包私有具名实现（`impl:name`、`comptime impl:name`、`derive:name`）通过 `impl use path;`（支持普通词法路径、前导 `.` 的父级相对路径以及分组写法 `impl use m.{a, b}`）显式挂载到合法的规范实现位置（模块作用域，或直接写在 `struct` / `enum` 定义体内）。

`impl use` 严格遵循以下四条规范：

1. **只挂载不绑定名称**：`impl use` 的唯一效果是把目标具名实现纳入挂载点的规范实现集合，它不在挂载作用域引入任何词法名称。语法上不支持通配符 `*`、重命名别名 `as`、可见性修饰（`pub` / `private`）或 `comptime` 前缀，且严禁出现在函数体或 `trait`/`impl` 体内。
2. **禁止双重导出与重复视角**：被挂载的目标必须定义在同一包内，且不可声明为 `pub`——这防止了同一份实现既随类型/trait 规范导出、又作为独立的具名视图对外暴露。完成挂载后，该实现不再作为独立具名视图存在，不可再通过 `.as(name)` 显式选中。
3. **一次性升级与完整一致性检查**：每个包私有具名实现至多只能被挂载一次。挂载后它从具名实现表中移出，正式进入全局 `ImplSlot` / `InherentIndex`，参与完整的一阶解析、结构精度特化、两相合并与重叠冲突检查。模块子树孤儿规则以**挂载点所在模块**为准；若 `impl use` 直接写在 `struct` 或 `enum` 定义体内，还额外要求目标实现的主体必须作用于该外层类型本身。
4. **自动随主体导出与增量编译早停**：上游包通过 `impl use` 挂载的实现作为规范实现直接随其关联的类型或 trait 导出给下游包，下游无需也不应重复挂载。在增量编译架构下，仅修改被挂载 `impl:name` 的方法体不会扰动挂载模块或外层类型的 Stage 5 头部哈希，从而实现高效的局部重编。

#### 四类包内组织机制的语义对比

开发者容易混淆普通 `use`、`impl use`、`newtype` 与 `typealias` 对实现世界与包归属的影响，下表逐项厘清四者的职责边界：

| 机制 | 引入词法名称 | 改变规范实现世界 | 创造新定义包归属 | 典型工程用途 |
|---|---|---|---|---|
| `use path;` | 是 | 否（绝不隐藏冲突或改变优先级） | 否 | 在当前词法作用域访问已有符号与 trait 名称 |
| `impl use path;` | 否 | 是（将包私有具名实现一次性升级为规范实现） | 否（按挂载点所在模块检查子树孤儿规则） | 同包内按子模块拆分大型类型或接口的实现 |
| `newtype N = T;` | 是 | 否（需另写 `impl` 或 `derive`） | 是（`N` 归当前包所有） | 为外部类型实现外部 trait 并提供显式 `.as(N)` 适配 |
| `typealias A = T;` | 是 | 否 | 否（完全透明展开为 `T`） | 缩短复杂泛型或参数化类型书写 |

## 常见示例

### 使用本地 `newtype` 适配外部接口

当需要为外部类型（如 `u32`）提供某个外部接口时，在本地定义 `newtype` 建立独立名义身份，再在调用点通过显式视角适配：

~~~flurry
trait Code {
    fn code(*self) -> u32;
}

newtype LocalWord = u32;

impl Code for LocalWord {
    fn code(*self) -> u32 {
        16
    }
}

fn show_word(word: u32.as(LocalWord)) {
    println("code: {}", word.code());
}

test {
    show_word(7);
}
~~~

输出 `code: 16`。即便 `Code` 来自外部依赖包，`LocalWord` 的定义包依然拥有合法的本地归属权来提供这份实现。调用处的显式视角只为该值提供局部适配路径，不会向全局所有 `u32` 注入 `Code` 实现。

### 多包依赖下的有序本地身份检查

下面通过三个独立包片段演示有序本地身份规则如何提前阻断跨包菱形冲突。

基础包 `base` 声明公开接口与泛型二元组：

~~~flurry
-- package base
pub trait Label {
    fn label(*self) -> str;
}

pub struct Pair
where A, B
{
    first: A,
    second: B,
}
~~~

仅依赖 `base` 的包 `a`（假定已导入 `Pair`、`Label`）将本地类型 `LocalA` 放在首位，满足有序本地身份规则：

~~~flurry
-- package a (depends on base)
struct LocalA {}

impl Label for Pair<LocalA, T>
where T
{
    fn label(*self) -> str {
        "a"
    }
}
~~~

另一个仅依赖 `base` 的包 `b` 不能把自由参数放在本地类型 `LocalB` 之前：

~~~flurry
-- package b (depends on base)
struct LocalB {}

-- 拒绝：在有序遍历到达 LocalB 前已遇到自由量化参数 U。
impl Label for Pair<U, LocalB>
where U
{
    fn label(*self) -> str {
        "b"
    }
}
~~~

如果不拒绝包 `b` 的声明，那么当下游包同时依赖 `a` 与 `b` 并构造 `Pair<LocalA, LocalB>` 时，两份同精度实现就会正面碰撞。有序规则在编译包 `b` 时即刻拒绝其归属，不必等到下游合流才暴露问题。注意，该规则依赖各片段属于不同包这一前提；若把三段代码放进同一个包，`Label` 就成了本地 trait，不会触发跨包孤儿拒绝。

### 包内使用 `impl use` 挂载具名实现

包内可将实现拆分到内部子模块，再在结构体定义体或定义模块中通过 `impl use` 升级为规范实现：

~~~flurry
mod detail {
    use .Format;
    use .Metric;

    impl:metric_format Format for Metric {
        fn format(*self) -> str { "metric" }
    }
}

pub trait Format {
    fn format(*self) -> str;
}

pub struct Metric {
    value: u32,
    impl use detail.metric_format;
}
~~~

挂载后 `detail.metric_format` 成为 `Metric` 的规范 `Format` 实现并随 `Metric` 自动导出。以下两类错误用法均会被拒绝：

~~~flurry
-- 拒绝 1：pub 具名实现不能被 impl use 挂载，防止双重导出。
pub impl:public_fmt Format for Metric {
    fn format(*self) -> str { "public" }
}
impl use public_fmt;
~~~

~~~flurry
-- 拒绝 2：同一包私有具名实现最多挂载一次，不能重复挂载。
impl use detail.metric_format;
~~~

### 负实现封锁下游伪造正向实现

如果上游包为外部包装声明了负实现，下游包即使传入自己的本地类型参数也无法再为其伪造正向实现：

~~~flurry
-- package core_sync
pub unsafe trait Send {}
pub struct LocalHandle where T { ptr: *T }
impl not Send for LocalHandle<T> where T {}
~~~

~~~flurry
-- package app (depends on core_sync)
struct AppData {}

-- 拒绝：与 core_sync 中的 `impl not Send for LocalHandle<T>` 在 LocalHandle<AppData> 上重叠。
unsafe impl Send for LocalHandle<AppData> {}
~~~

### 拒绝：`typealias` 与 `requires` 等式均不绕过孤儿规则

以下两段位于仅依赖 `base`（定义了外部 `Label`）的独立包中的代码，都会在包归属检查阶段被直接拒绝：

~~~flurry
-- package c (depends on base)
typealias LocalAlias = u32;

-- 拒绝 1：typealias 展开后仍是外部类型 u32，不具备本地名义身份。
impl Label for LocalAlias {
    fn label(*self) -> str { "alias" }
}
~~~

~~~flurry
-- package c (depends on base)
struct LocalTag {}

-- 拒绝 2：实现头为开放量化参数 T；requires 中的等式不能把开放头追认成本地实现。
impl Label for T
where T, requires T == LocalTag
{
    fn label(*self) -> str { "tag" }
}
~~~

### 派生产物与两相实现共同接受一致性校验

通过 `derive` 生成的实现与手写 `impl` 位于同一实现世界，不允许重复兑现同一完整接口实例；而 `comptime impl` 与 runtime `impl` 分别兑现同一接口的两个 phase，共同受限于相同的归属与重叠边界：

~~~flurry
trait Tag {
    fn tag(*self) -> u32;
}

^attrs.derivation.default
derive fn default_tag for Tag {
    fn tag(*self) -> u32 { 1 }
}

struct Item {}
derive Tag for Item;

-- 拒绝：Item 已由 derive Tag 拥有同精度实现，再手写同精度 impl Tag 构成冲突。
impl Tag for Item {
    fn tag(*self) -> u32 { 2 }
}
~~~

## 与 Rust / Zig / C / C++ 的关键差异

Rust 同样通过孤儿规则与重叠检查维护 trait 一致性，但其具体的 covered parameter 规则与 `#[fundamental]` 类型标注并不等同于 Flurry 的有序本地身份遍历算法；Flurry 直接对归一化后已暴露的类型与实参结构按固定顺序检查本地依据，并把显式负实现与 `impl use` 挂载纳入同一套一致性模型。[Rust implementations](https://doc.rust-lang.org/reference/items/implementations.html)

C 没有语言级 trait 注册体系，多态函数表通常由使用者显式拼装；Zig 的 `comptime` 泛型基于编译期求值与结构检查，不维护跨包的全局名义实现世界；C++ 的模板特化与概念约束受限于翻译单元可见性与 ODR 规则，不采用包级有序归属准入算法。[C11 §6.7.6.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)、[Zig comptime](https://ziglang.org/documentation/master/#comptime)、[C++ constraints](https://eel.is/c++draft/temp.constr)

## 运行时实现设计引导

1. **编译期一次性裁决**：包归属与实现冲突完全在编译期静态检查；运行时绝不通过动态库加载顺序、链接顺序或初始化时序来裁决两份冲突实现。所有静态调用点与动态接口分派表都必须引用经过一致性验证的唯一实现身份。
2. **世界变更驱动重新验证**：如果构建配置、条件编译或依赖图更新改变了最终实现世界，所有受影响的泛型实例、特化选择以及动态入口表都必须重新验证一致性，绝不能仅凭函数签名表面未变就复用旧的编译产物。

## 编译器实现引导

实现包归属与一致性检查器时，按以下七步流水线组织：

1. **维护稳定声明身份**：为每个名义声明记录所属定义包与全局稳定身份；归一化前展开所有 `typealias`，完整保留 `newtype` 与范式头的独立身份。
2. **构建有序归属遍历**：将实现头与显式 trait 实参归一到允许观察的结构形态，生成“先主体、后 trait 实参、由外向内、由左向右”的遍历序列。
3. **执行孤儿归属检查**：本地 trait（或主体为本地类型的固有 `impl`）直接通过归属检查；外部 trait 严格检查首次出现的本地名义身份之前不存在自由量化参数或未决结构。`impl use` 挂载点按挂载所在模块执行子树归属检查。
4. **检索潜在重叠对**：在共同实现世界中，利用[结构索引](implementation-resolution.md)定位可能相交的同精度正向实现声明对；对于显式负实现，则需跨所有精度层检索可能相交的正向实现。
5. **构造联合可满足性查询**：对候选对中两份声明的量化参数分别进行 alpha 重命名以避免冲突，随后将“主体头相等 ∧ 接口实参相等 ∧ 双方 `requires` 约束”组成合取式，提交给类型命题求解器检查可满足性。
6. **按三态结果裁决**：若合取式可证明不可满足，则两份实现互斥可共存；若可满足，则直接构造反例/共同实例并报出冲突诊断；若求解结果为未决，则按定义检查边界保留，直到最终世界闭合时仍未决则必须拒绝。
7. **闭合检查派生与开放产物**：所有 `derive` 派生产物、`impl use` 挂载后的规范实现以及 `loose` 阶段生成的定义，全部进入同一套一致性流水线复验，不设任何豁免通道。

实现中需额外守住两条边界：
- **跨接口与开放环境隔离**：两个不同的完整接口实例不会仅因包含同名方法就进入重叠检查（那是成员投影阶段的消歧职责）；实现内部携带的开放环境参数也不能当作额外维度来区分同一主体、同一接口实例上的两份冲突实现。
- **算法复杂度**：固定实现头的有序归属遍历复杂度为 O(n)（n 为归一化头节点数）。当同一结构键桶内存在 k 份实现时，朴素两两重叠检查需要 O(k²) 次查询；实现中可以通过深层兼容结构预过滤明显互斥的声明对以加速，但绝不能用“哈希或浅层索引键不相等”替代规范所要求的互斥逻辑证明。
