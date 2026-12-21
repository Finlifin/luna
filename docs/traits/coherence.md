# 包归属与实现一致性

## Intro

在开放的包生态中，任何包都可以为任何类型添加接口实现，这会导致不同包提供互相冲突的实现。一致性检查（coherence）通过限制实现的归属权和检测重叠来防止这一问题，从而保证程序在任何合法的依赖组合下都能得到唯一确定的实现。

一个包可以给自己的接口或类型补充实现。第三方扩展也需要明确的归属依据，否则两个独立库可能各自合法，却在使用者处提供互相冲突的实现。

包归属决定能否声明实现；一致性检查决定这些实现能否共同存在。满足前者并不免除后者。

## 语法

~~~text
impl_trait_def -> comptime? unsafe? final? impl (':' id)? not? expr for expr clauses? { (assoc_decl | definition | statement)* }
impl_def -> comptime? impl (':' id)? expr clauses? { (definition | statement)* }
impl_use_def -> impl use use_path ';'?
newtype_def -> newtype id(<parameter*>)? = pub? expr
typealias_def -> typealias id(<parameter*>)? = expr
~~~

普通 `use` 仅控制词法名称访问，不改变规范实现世界；`impl use path;` 用于在同包内将包私有的具名实现（`impl:name` / `derive:name`）显式挂载到类型或 trait 的定义作用域，使其升级为规范实现。

## 正式定义

### 定义归属

名义类型和 trait 声明具有定义包。alias 保留原身份，不因重命名变成本地定义；newtype 建立新的本地身份。数值、字符串、Symbol 等可由多个包构造的普通值，本身不能授予实现归属权。

Inherent implementation 属于主体名义类型的定义包。Trait implementation 若实现本地 trait，可以在该包定义；否则按下述有序本地身份规则检查。

### 有序本地身份规则

对外部 trait，检查 normalized 主体，然后检查 trait 的显式实参，后者按声明参数顺序排列。每项按已暴露结构从外到内、从左到右观察：

1. 必须遇到一个归当前包所有的名义定义身份。
2. 到达这个本地身份以前，不得遇到仍可自由替换的量化参数或未确定的结构。
3. 到达本地名义头后，该头内部的参数不受“本地身份之前”的限制；后续位置也可以量化。
4. 外部包装可以包含本地身份，但不会因此成为本地定义；继续观察其参数时仍执行同一顺序检查。

只考虑实际归一结果中具有语义身份的项。调用一个本地工厂却得到外部类型，不会仅因源码出现本地函数名就满足规则。要求中的等式不能把本来不合归属规则的开放头追认成本地；声明应把决定归属的形态写进可观察的头。

例如外部 `Pair` 中，`Pair<Local, T>` 在 Local 的包可通过；`Pair<T, Local>` 在到达 Local 前遇到自由 T，不能通过。`Local<T>` 则先遇到本地头，可以量化其内部 T。

这保持“冲突有可追踪的定义责任”，而不承诺任何两次库版本升级都能兼容。下游仍必须检查依赖合流后的一致性。

### 可见世界与冲突

合法依赖图和静态作用域共同决定实现世界。普通 use 控制名称访问，不隐藏世界中已存在的冲突；选择方法时不能靠导入顺序改变 implementation 优先级。

同一主体和完整接口实例的同精度实现，必须证明共同适用范围为空。无法证明互斥时，不能以“尚未找到反例”接受最终实现世界。不同精度按[实现选择](implementation-resolution.md)处理。两个 phase 参与共同的一致性关系，具体规则见[两相](../comptime/the-comptime-phases-of-traits.md)。

显式负实现（`impl not C for T where ...`，DR-0013 A1）遵守与正向 `impl` 完全相同的定义归属与有序本地身份规则，且参与一致性重叠检查：同一主体与接口实例上，负实现与任何正向实现（不限于同精度）均不得存在共同适用实例。借此，标准库对 `*T`、`Rc<T>`、`MutexGuard<T>`、`Continuation`、`Slice<T>` 等类型声明的 `impl not Send` / `impl not Sync`（DR-0014）能够静态封锁下游包通过本地类型参数为外部非线程安全包装（如 `Rc<Local>`、`*Local`、`MutexGuard<Local>`）注入正向 `Send` / `Sync` 实现。当且仅当当前包同时拥有 `T` 与 `C` 的定义归属权（本地闭合对）时，局部不存在正向实现才可作为开放世界稳定的否定依据；其余跨包开放对必须依赖显式负实现或内建排除规则。

派生产物执行同样的归属和冲突检查。默认方法属于同一份实现，不作为第二份实现参与竞争。

静态定义和 loose 中生成的定义仍遵守各自可见性与最终检查边界。已经交付的实现证据不能通过另一次名称导入被换成其他实现。

### 具名实现的显式挂载（`impl use`）

同包内可将不带 `pub` 的包私有具名实现（`impl:name`、`comptime impl:name`、`derive:name`）通过 `impl use path;`（支持普通词法路径、前导 `.` 父级相对路径及分组 `impl use m.{a, b}`）显式挂载到合法的规范实现位置（模块作用域，或直接写在 `struct` / `enum` 定义体内）：

1. **只挂载不绑定名称**：`impl use` 不在挂载作用域引入任何词法名称，不支持通配符 `*`、别名 `as`、可见性修饰（`pub` / `private`）或 `comptime` 前缀，且不得出现在函数体或 `trait`/`impl` 体内。
2. **不再单独导出**：被挂载的目标必须来自同一包且不可声明为 `pub`，防止同一份实现既随类型/trait 规范导出又以具名视图单独对外导出；挂载后的实现不可再通过 `.as(name)` 显式选中。
3. **升级为规范实现并执行完整局部性与一致性检查**：每个具名实现至多被挂载一次。挂载后它从具名实现表中移出，并进入全局 `ImplSlot` / `InherentIndex` 参与完整的一阶/特化/两相合并与重叠检查；模块子树孤儿规则以挂载点所在模块为准，写在 `struct` / `enum` 体内时还要求目标实现作用于该外层类型。
4. **随类型/trait 自动导出与增量早停**：上游包通过 `impl use` 挂载的实现作为规范实现直接随类型或 trait 导出给下游包；仅修改被挂载 `impl:name` 的方法体不会扰动挂载模块或类型的 Stage 5 头部哈希。

## 常见示例

本地适配类型提供接口，调用方使用明确视角：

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

输出 `code: 16`。若 Code 来自依赖包，LocalWord 的定义包仍可提供这份实现。调用中的视角只为该值提供适配路径，不会向所有 u32 注入 Code 实现。

下面用独立包片段展示顺序检查。base 定义：

~~~flurry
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

在只依赖 base 的包 a 中，假定已导入 Pair、Label：

~~~flurry
struct LocalA {}

impl Label for Pair<LocalA, T>
where T
{
    fn label(*self) -> str {
        "a"
    }
}
~~~

另一个只依赖 base 的包 b 不能声明下列实现：

~~~flurry
struct LocalB {}

-- 拒绝：到达 LocalB 前已经遇到自由 U。
impl Label for Pair<U, LocalB>
where U
{
    fn label(*self) -> str {
        "b"
    }
}
~~~

否则两包合流后，`Pair<LocalA, LocalB>` 会同时匹配两份同精度实现。拒绝的是包 b 的归属，不需要等到下游构造该实例才发现问题。片段中的包身份由各文件所属包决定，不能把三个片段放入同一包验证这一拒绝理由。

## 与 Rust / Zig / C / C++ 的关键差异

Rust 也有孤儿与重叠检查，但其 covered parameter、fundamental type 等具体规则不等于本篇有序遍历规则；Flurry 按归一后的已暴露结构确定本地依据。[Rust implementations](https://doc.rust-lang.org/reference/items/implementations.html)

C 没有相应 trait 注册体系；函数指针表由使用者显式组合。Zig 的 comptime 代码也不提供这套名义实现归属规则。C++ 的模板与约束选择有自己的声明和实例化限制，不采用本篇包级准入算法。[C11 §6.7.6.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)、[Zig comptime](https://ziglang.org/documentation/master/#comptime)、[C++ constraints](https://eel.is/c++draft/temp.constr)

## 运行时实现设计引导

包归属和冲突在编译时检查；运行时不通过加载顺序裁决它们。分派表与静态调用都必须引用已验证的实现身份。

若构建过程改变了实现世界，相关实例与动态入口表需要重新验证，不能仅因函数签名未变而复用旧选择。

## 编译器实现引导

1. 给名义声明保留定义包和稳定声明身份；展开 alias，保留 newtype 身份。
2. 归一实现头到允许观察的形态，生成有序归属遍历。
3. 本地 trait 直接通过归属检查；外部 trait 检查首个本地依据及其之前的开放项。
4. 在共同实现世界中，用结构索引找出可能相交的同精度声明对。
5. 对声明参数分别改名，建立头相等、接口相等和双方要求的合取，查询可满足性。
6. 不可满足则允许共存；可满足则报告共同实例；未决按定义检查边界保留，最终仍未决则拒绝。
7. 对派生产物、开放定义完成后的世界执行同一检查。

不同接口实例不会仅因方法同名进入 overlap 检查；同名消歧是成员规则。实现内部开放环境参数也不能当作区分同一主体两份实现的额外身份。

固定头的归属遍历为 O(n)。同桶有 k 份实现时，朴素冲突检查可能需要 O(k²) 对查询；可用兼容结构进一步过滤，但不能用索引不相同替代已定义的互斥证明。
