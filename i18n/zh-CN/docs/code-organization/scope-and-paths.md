# 作用域、路径与遮蔽

**语言：** [English](../../../../docs/code-organization/scope-and-paths.md) · 简体中文

## Intro

在静态语言的名称解析中，一个最容易制造隐蔽 bug 的设计陷阱是“多命名空间隐式回退”：某个名字在当前作用域里明明指向局部变量，却因为出现在类型位置或跳转标签位置，编译器悄悄绕过它去外层找了另一个同名类型或标签。

Flurry 选择了极简且完全可预测的**统一命名空间（single unified namespace）**模型：**名字总是先唯一确定指向哪一份声明，然后再检查该声明的种类与类型是否满足当前使用位置的要求**。如果一个局部变量遮蔽了外层的类型名或循环标签，类型位置或 `break` 位置绝不会跳过这个局部绑定去外层另寻替代品。同时，Flurry 提供清晰的前导点 `.` 静态容器相对路径语法，让程序可以精确指明查找起点，并沿选定容器逐段向下投影。

## 语法

~~~text
path -> id
    | projection_path
    | projection_multi_path
    | projection_all_path
    | super_path
    | path_as_bind
projection_path -> path . id
projection_multi_path -> path . { path* }
projection_all_path -> path . *
super_path -> . path
path_as_bind -> path as id
label -> : id
~~~

语法边界说明：

- **导入路径与表达式投影区分**：上述 `path` 产生式用于 `use` 导入与再导出语句（含分组 `. { ... }`、通配 `. *` 与别名 `as id`）；普通表达式内部的成员/字段/方法投影沿用 `expr.id`。
- **宏语法隔离**：前缀 `@` 专用于宏相关语法；文件级宏导入 `@use` 的规则见[构造宏](../macro/construction-macro.md)，不混入普通路径。
- **控制流标签**：循环或代码块标签以 `: id`（如 `while :retry true`）形式声明，但该标签名称直接进入**同一个统一命名空间**。

## 正式定义

### 统一命名空间

Flurry 的普通程序名称——包括**类型、值（函数/常量/局部变量）、模块与控制流 `label`**——全部共享同一张统一命名空间，其核心约束如下：

1. **先选定唯一绑定，再校验使用种类**：语法使用位置（类型位置、值表达式位置、`break`/`continue` 目标位置）只对已经解析选中的绑定提出种类与类型要求，**绝不**用于切换另一张独立名称表或触发隐式回退查找。
2. **禁止静态同层重载与重复字段**：在同一个静态声明容器（如模块、结构体或枚举）内部，不允许用同名函数建立函数重载，也不允许定义重复字段或同名嵌套声明。
3. **词法遮蔽（Shadowing）不篡改原声明身份**：顺序语句块和嵌套作用域中的新绑定可以合法遮蔽外层同名绑定；遮蔽只是在内层或后续环境中改变了该短名的指向，**绝不**改变被遮蔽声明的原始身份，也**绝不**影响在遮蔽之前已经建立的引用或闭包捕获。

### 词法查找次序（从内到外、同层分层）

对一个无前导点的普通标识符 `name` 进行词法查找时，解析器从最内层合法作用域开始逐层向外搜索。在**每一层作用域**内部，严格执行以下四步判定：

| 步骤 | 判定规则 | 命中后动作 |
|---|---|---|
| **1. 确定命名项优先** | 先检查本层的**直接声明**与**显式导入**（含别名） | 优先于本层一切通配导入来源 |
| **2. 同层确定项冲突检查** | 若本层存在两个确定命名项指向**不同原始声明** | 立即判定为静态重名错误（即使其中一项待解，也占位阻止通配填补） |
| **3. 汇集本层通配来源** | 仅当本层不存在任何确定命名项时，汇集本层全部通配来源 | 指向**同一原始声明身份**的候选合并去重；指向不同声明身份的候选保留为歧义 |
| **4. 锁定本层、永不外溢回退** | 一旦本层产生唯一结果或通配歧义，**立即停止向外搜索** | **绝不**因为本层命中项种类不符、访问越权或存在歧义，就跳过本层去外层继续寻找“可用的同名项” |

由此推导出两条重要推论：
- **内层通配可以遮蔽外层显式导入**：因为逐层向外搜索先检查内层全部来源（含内层通配），再看外层；
- **内部通配歧义的报告时机**：局部通配引入的同名竞争延迟到实际引用该名字时报告，详细规则见[导入与再导出](imports-and-reexports.md)。

### 顺序绑定（`let` / `var`）与资源存活

在函数体或顺序语句块中，`let` 与 `var` 声明引入的新局部绑定遵循**“先求值初始化，再切入后续环境”**原则：

1. **初始化表达式可见旧绑定**：`let value = value + 1;` 中右侧的 `value` 在新绑定生效之前解析，因此精确指向同名的旧绑定，而不是尚未初始化的新变量自身。
2. **重复 `let` 是新绑定而非赋值**：在同一顺序块中再次书写 `let x = ...;` 会创建一个全新身份的绑定并遮蔽旧 `x`，**不是**向旧 `x` 的存储位置赋值（原地重新赋值需要使用 `var x` 和赋值语句 `x = ...;`）。
3. **旧绑定的析构责任不受遮蔽影响**：失去短名后的旧绑定依然保留其完整生命周期与清理责任（遵守[绑定与资源管理](../resource-management/bindings.md)），绝不会仅仅因为名字被遮蔽就提前析构或覆盖内存。

### 静态路径起点与逐段投影规则

对于带路径前缀的静态名称引用，查找起点严格区分“普通首名”与“前导点 `.`”两种模式：

| 路径形式 | 查找起点 | 是否回退祖先 |
|---|---|---|
| **普通首名**（如 `codec.Packet`、`std.prelude.*`） | 从当前最内层合法词法环境开始，逐层向外查找首段标识符 | 首段按词法环境向外找；选中首段容器后，后续每一段投影只查已选容器成员，**绝不回退祖先** |
| **前导点 `.`**（如 `.LocalToken`、`..RootToken`） | 当前所属静态容器的**父静态容器**；每多一个前导点 `.` 再向上跳一级静态容器 | **绝不回退祖先**；显式定位后只查询该指定静态容器的直接成员与显式导入成员 |

关于前导点 `.` 静态容器层级的四条精确边界：

1. **运行时块与函数体不计入静态容器层级**：函数体、`if`/`while` 块或局部闭包块不会增加 `.` 所跳过的静态容器深度——在模块 `m` 内的某个函数体中书写 `.Sibling`，`.` 指向的依然是模块 `m` 的父静态容器，而不是“函数外面的模块 `m`”。
2. **无子句类型容器参与静态包含树**：满足无 `where` 子句限制的 `mod`、`struct`、`enum`、`union` 均作为静态容器节点参与 `.` 的父子层级计算。
3. **禁止越过 Package 根**：连续前导点如果向上跳出当前 package 的根节点，属于静态编译错误；umbrella **不**提供高于包根的更外层语言作用域。
4. **词法可见不等于容器成员**：某个子模块 `report` 内部能够经由词法父级找到包根导入的 `println`，绝不意味着 `report.println` 是 `report` 容器自身的成员。成员投影只检查目标容器自己的直接声明与合法导入入口；一旦成员来源在定义端被选中，后续泛型实例化永久保留该来源（详见[成员投影](../type/member-projection.md)）。

下表系统总结了不同语法位置中，前导点 `.` 与普通标识符在静态容器树上的解析起点差异：

| 所在词法位置 | 书写 `.Foo` 的查找容器 | 书写 `..Foo` 的查找容器 | 书写 `Foo`（无前导点）的查找方式 |
|---|---|---|---|
| 包根模块（`src/main.fl` / `src/lib.fl`） | **静态错误**（已越过包根） | **静态错误**（已越过包根） | 包根显式项 → 包根通配（含 5 个默认 prelude） |
| 一级模块 `mod a` 顶层 | 包根容器 | **静态错误**（已越过包根） | `a` 内显式/通配 → 包根显式/通配 |
| 二级模块 `a.b` 的函数体内的 `if` 块 | `a` 容器（函数与 `if` 块不计静态层级） | 包根容器 | `if` 块局部绑定 → 函数参数/局部绑定 → `a.b` → `a` → 包根 |
| `struct Outer { struct Inner { ... } }` 内部 | `Outer` 类型容器 | `Outer` 的父静态容器 | `Inner` → `Outer` → 外围模块 → 包根 |

### 顺序绑定、闭包捕获与遮蔽交互规则

在混合使用顺序遮蔽、可变重绑与闭包捕获时，名称解析严格遵守以下三条不变量：

1. **闭包捕获冻结定义点绑定身份**：当闭包在 `let x = 10u32;` 之后定义并捕获 `x` 时，闭包内部保存的是第一个 `x` 的稳定绑定身份；随后在同一块中再写 `let x = 20u32;` 进行词法遮蔽，**绝不会**改变该闭包已经捕获的绑定目标；
2. **`let` 遮蔽 vs `var` 原地改写**：重复 `let x = ...` 产生全新的绑定身份与独立存储生命周期，而对 `var x` 执行 `x = ...` 是在同一绑定身份上覆写新值；
3. **禁止同一作用域内用非控制流绑定充当标签**：由于标签与局部变量共用统一命名空间，任何内层局部变量只要与外层 `:label` 同名，就会在该局部变量生效区间内遮蔽该标签名，使 `break label` / `continue label` 直接因种类不匹配报错。

## 常见示例

### 示例一：包根导入供子模块词法使用，但不成为子模块成员

~~~flurry
use std.prelude.*;

mod report {
    fn show() {
        println("ready");
    }
}

fn main() {
    report.show();
}
~~~

执行输出 `ready`。`report.show` 内部通过词法父级作用域找到包根引入的 `println`；但如果在 `main` 中写 `report.println("ready")`，编译器会报告 `report` 没有成员 `println`。

### 示例二：前导点 `.` 与 `..` 沿静态模块容器逐级向上定位

~~~flurry
struct RootToken {}

mod codec {
    struct LocalToken {}

    mod decoder {
        use .LocalToken;
        use ..RootToken;

        fn local_token() -> LocalToken {
            LocalToken {}
        }

        fn root_token() -> RootToken {
            RootToken {}
        }
    }
}
~~~

在 `codec.decoder` 中：
- `.LocalToken` 向上一级定位到父静态容器 `codec`，查得 `codec.LocalToken`；
- `..RootToken` 向上两级定位到包根，查得 `RootToken`；
- 若在此处多写一个点 `...RootToken`，则因越过包根边界而被静态拒绝。

### 示例三：无子句类型容器同样充当 `.` 的静态父级起点

~~~flurry
struct Outer {
    struct Token {}

    struct Inner {
        use .Token;

        fn token() -> Token {
            Token {}
        }
    }
}
~~~

在 `Outer.Inner` 中，前导点 `.` 指向的是直接包含它的静态类型容器 `Outer`，而非文件所在的目录模块。同时，`Token`（首字母大写）与 `token`（首字母小写）在大小写敏感的统一命名空间中互不冲突。

### 示例四：顺序绑定中初始化表达式读取同名旧绑定

~~~flurry
use std.prelude.*;

test sequential_shadowing {
    let value: u32 = 20;
    let value = value + 1;
    println("{}", value);
}
~~~

输出 `21`。第二个 `let value` 的右侧 `value + 1` 在新绑定进入作用域之前求值，读取第一个绑定 `20u32`，随后引入新的不可变绑定 `value = 21u32`。

### 示例五：反例——局部值遮蔽循环标签，绝不另开标签通道回退

以下程序在静态检查阶段被严格拒绝：

~~~flurry
fn invalid_label() {
    while :retry true {
        let retry: u32 = 1;
        break retry;
    }
}
~~~

按照统一命名空间规则，`break retry;` 先在最内层作用域查找到局部变量 `retry: u32`，随后种类检查发现 `u32` 值不能作为 `break` 的循环标签目标，直接报错。解析器**绝不会**绕过局部值 `retry` 去外层拾取 `:retry` 循环标签。

### 示例六：反例——局部值遮蔽类型名，类型位置同样不回退

~~~flurry
struct Counter {
    n: u32,
}

fn invalid_type_shadowing() -> u32 {
    let Counter: u32 = 10;
    -- 非法示例：类型位置中的 Counter 命中局部值绑定，不回退到外层 struct Counter
    let c: Counter = Counter { n: 1 };
    c.n
}
~~~

无论在值位置、类型位置还是标签位置，Flurry 均执行完全一致的统一查找规则，消除隐式跨类别歧义。

### 示例七：内层局部通配遮蔽外层显式导入

由于词法查找按作用域由内向外逐层锁定，内层作用域中的通配导入优先于外层作用域中的显式导入：

~~~flurry
use std.prelude.*;

mod outer_src {
    fn tag() -> u32 { 1 }
}

mod inner_src {
    fn tag() -> u32 { 2 }
}

use outer_src.tag;

mod inner_scope {
    use .inner_src.*;

    fn read_tag() -> u32 {
        tag()
    }
}

test inner_glob_shadows_outer_explicit {
    println("{}", inner_scope.read_tag());
}
~~~

输出 `2`。`inner_scope` 内部没有 `tag` 的显式命名项，因此先检查 `inner_scope` 的局部通配 `use .inner_src.*;` 并唯一命中 `inner_src.tag`，随即停止向外搜索，不会继续向上层寻找包根的 `use outer_src.tag;`。

### 示例八：遮蔽不提前销毁旧绑定，且闭包捕获固定身份

~~~flurry
use std.prelude.*;

struct Trace {
    id: u32,
}

impl Drop for Trace {
    fn drop(*self) {
        println("drop {}", self.id.*);
    }
}

test shadowing_preserves_drop_and_capture {
    let item = Trace { id: 1u32 };
    let base: u32 = 10;
    let read_base = || base;
    let base: u32 = 99;
    let item = Trace { id: 2u32 };
    println("{} {}", read_base(), base);
}
~~~

输出顺序为 `10 99`、`drop 2`、`drop 1`：
- `read_base()` 捕获的是第一个 `base`（`10`），不受后续 `let base: u32 = 99;` 遮蔽影响；
- 第一个 `item`（`id = 1`）失去短名后仍然存活至当前语句块结束，并按标准逆序先析构 `id = 2`、再析构 `id = 1`。

### 示例九：反例——显式定位后找不到成员绝不回退祖先

~~~flurry
struct TopValue {}

mod alpha {
    mod beta {
        -- 非法示例：.TopValue 显式定位到父容器 alpha，但 TopValue 定义在包根而非 alpha 中；
        -- 显式定位后绝不自动继续向祖先包根回退
        use .TopValue;
    }
}
~~~

若要从 `alpha.beta` 访问包根的 `TopValue`，必须显式写足两级前导点 `use ..TopValue;` 或直接依赖词法查找写 `TopValue`。

## 与 Rust / Zig / C / C++ 的关键差异

| 对照语言 | 命名空间与遮蔽模型差异 |
|---|---|
| **Rust** | 将类型、值、宏、生命周期/标签分置于多个独立命名空间，同名局部值不会遮蔽同名类型或标签；Flurry 采用**统一命名空间**，按单表查找后再检种类。参见 [Rust 命名空间](https://doc.rust-lang.org/reference/names/namespaces.html) |
| **Zig** | 明确禁止在局部作用域中用同名遮蔽外层标识符（shadowing 为编译错误）；Flurry 允许在顺序绑定和嵌套作用域中进行词法遮蔽。参见 [Zig Shadowing](https://ziglang.org/documentation/master/#Shadowing) |
| **C / C++** | C 对 `label`、结构体 `tag`、成员与普通标识符维护各自独立的命名空间；C++ 的名称查找包含依赖上下文与 ADL 等规则。Flurry 不因处于类型或标签位置就跳过已选中的同名局部绑定。参见 [C11 §6.2.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)、[C++ 名称查找](https://eel.is/c++draft/basic.lookup) |

## 运行时实现设计引导

1. **遮蔽绑定的独立存储语义**：发生遮蔽的两个局部绑定在语义上是两个完全独立的绑定身份。后端寄存器分配器或栈槽着色器仅在证明旧绑定生命周期已结束且析构责任已完成后，才可以复用同一物理寄存器或栈槽；**名字相同绝不是提前销毁旧对象或共享存储槽的理由**。
2. **标签合法性校验先于降码**：控制流 `label` 在前端解析为指向具体外围循环/块头的确定控制流目标；在降码为无条件跳转指令之前，必须确认绑定种类确实是当前词法结构中合法的活跃标签，绝不能把同名局部整数变量误解释成跳转编号或目标地址。

## 编译器实现引导

前端应使用全局唯一的**稳定绑定身份（BindingId / DefId）**记录所有解析结果。静态容器名字表与顺序局部环境各自追踪声明的可见区间，但严禁拆分成“类型表 / 值表 / 标签表”三套可互相回退的命名空间。

### 统一查找伪代码

~~~text
lookup(name, environment):
    for frame in environment.innermost_first():
        explicit = frame.explicit_binding(name)
        if explicit exists:
            return validate_selected(explicit)
        candidates = frame.glob_candidates(name)
        if candidates is not empty:
            return validate_selected(deduplicate_origins(candidates))
    return Missing
~~~

关键实现不变量：

1. **未决显式绑定必须占位**：在多文件或循环导入解析尚未收敛时，一个暂处待解状态的显式绑定仍占住本层的显式槽位，**绝不能**在收敛前临时用同层通配项填补它；
2. **`validate_selected` 绝不继续外层循环**：当 `validate_selected` 检测到通配歧义、访问越权或种类不符（例如 `break` 命中 `u32` 变量）时，必须直接返回对应诊断结果，**绝不**跳过当前层继续向上搜索外层作用域；
3. **顺序绑定与闭包捕获锚定身份**：进入 `let`/`var` 声明时，先在旧环境下完整解析初始化表达式，再分配新的稳定绑定身份并推进后续环境；闭包捕获直接保存所选定的绑定身份，绝不因闭包定义之后出现同名遮蔽绑定而篡改已捕获对象；
4. **缓存键防串访**：静态路径先定位起点容器，再逐段执行指定容器成员查询。名称解析查询缓存键必须至少区分**词法查找 vs 指定容器成员查找**，并显式携带**访问者身份（包 + 词法模块位置）**，避免不同权限作用域错误复用彼此的解析结果；
5. **复杂度特性**：单次查找成本取决于作用域嵌套深度、路径段数以及当前层通配候选数量；同名来源的全部候选必须完整参与原始身份去重与歧义判定，不能遇到第一个合法候选就草率截断。

### 路径求解与诊断区分清单

对于多段路径 `start.seg_1.seg_2...seg_k`，解析器拆分为两步：

~~~text
resolve_path(path, env, visitor):
    // 第一步：确定起点容器（词法查找 或 按前导点计数沿静态父容器上跳）
    current = resolve_anchor(path.anchor, env, visitor)
    // 第二步：逐段仅查询当前容器的直接/导入成员，永不回退词法祖先
    for seg in path.segments:
        current = lookup_container_member(current, seg, visitor)
        if current is Error(kind):
            return Error(kind)   // 精确区分：非容器、成员缺失、歧义、访问越权
    return current
~~~

下表列出前端必须清晰区分的五类名称查找错误，避免将不同根因合并为含糊的“未找到标识符”：

| 错误类别 | 触发条件 | 建议诊断信息要素 |
|---|---|---|
| **名称缺失（Missing）** | 遍历全部合法作用域或目标容器成员均无任何候选 | 标明是词法查找缺失还是显式容器成员缺失（并提示“词法父级项不作为容器成员”） |
| **同层重名 / 歧义（Ambiguous）** | 同层确定项冲突或通配汇集出多个不同原始声明 | 列出全部竞争候选的原始声明位置 |
| **种类不符（Kind Mismatch）** | 统一命名空间已唯一选中某绑定，但其种类不满足当前位置（如 `break` 命中局部变量） | 明确指出选中的绑定定义处及其实际种类，说明统一命名空间不回退查找 |
| **路径越过包根（Super Beyond Root）** | 连续前导点 `.` 数量超出当前容器到包根的静态深度 | 指出当前容器的静态深度与允许的最大前导点数 |
| **成员访问越权（Access Denied）** | 路径上某段存在对应声明，但对当前访问者不可见 | 标明被阻挡的具体路径段与原声明的可见性范围 |

### 完整查找追踪对照案例

为了直观检验统一命名空间、顺序绑定、前导点定位与内层通配遮蔽四条规则如何协同工作，以下给出同一作用域内四个查询的完整解析轨迹：

~~~text
已知环境（从内到外）：
  Frame 0（函数块局部顺序环境）：let retry: u32 = 1;
  Frame 1（循环标签环境）     ：label :retry
  Frame 2（模块 inner 静态层） ：use .alt.*;（提供 alt.tag），直接声明 fn helper()
  Frame 3（包根静态层）        ：use outer.tag;，use std.prelude.*;（提供 println）

查询 1：`break retry;`
  ─► 命中 Frame 0 的显式绑定 `retry: u32` ─► 锁定本层、绝不继续查 Frame 1
  ─► validate_selected 检测到种类为 Value 而非 LoopLabel ─► 报种类不符错误

查询 2：`tag()`（在 inner 的函数体内）
  ─► Frame 0 / Frame 1 无 `tag`
  ─► Frame 2 无显式 `tag`，汇集局部通配 `use .alt.*;` 命中唯一声明 `alt.tag`
  ─► 锁定 Frame 2、绝不继续查 Frame 3 的显式 `use outer.tag;` ─► 返回 `alt.tag`

查询 3：`println("ok")`（在 inner 的函数体内）
  ─► Frame 0 / Frame 1 / Frame 2 无 `println`
  ─► Frame 3 经包根 `use std.prelude.*;` 命中 `println` ─► 返回 `std.io.println`

查询 4：`inner.println`（在包根或其他模块中通过路径投影访问）
  ─► 先定位容器 `inner` ─► 仅查 `inner` 自身容器成员（直接声明 + `inner` 内合法 `use`）
  ─► `println` 仅是包根词法可见项，不是 `inner` 成员 ─► 报成员缺失错误
~~~

这一组对照完整体现了 Flurry 名称解析的“零隐式回退、零跨类别猜谜”原则。
