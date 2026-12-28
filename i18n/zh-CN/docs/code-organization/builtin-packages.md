# 内置包与名称入口

**语言：** [English](../../../../docs/code-organization/builtin-packages.md) · 简体中文

## Intro

一门系统编程语言不仅由语法与类型规则构成，还需要一组与编译器紧密协同的内置包来提供基础原生类型、编译期反射与元编程接口、标准系统库、构建环境信息、官方属性构造器以及形式化验证对象。

Flurry 将全部语言内建与标准基础设施清晰划分为**六个内置包**。使用这六个内置包的任何成员都完全遵循普通的模块路径与名称解析规则，不设立绕过解析器的隐秘关键字后门。同时，规范精确规定了哪些 `prelude` 默认进入包根、为何 `std.prelude` 需要显式导入、`^expr` 属性如何解析名称，以及 `build` 上下文在跨包调用、模板内联与交叉编译中如何保持不可篡改的定义端语义。

## 语法

~~~text
use_statement -> visibility? use path
projection_all_path -> path . *
path_as_bind -> path as id
attribute -> ^expr
~~~

语法使用约定：
- 读取构建上下文信息（例如 `build.mode`、`build.package_metadata("cuda")`）完全使用普通的成员投影与函数调用表达式；
- 检查构建模式（例如 `build.mode matches .debug`）直接使用语言已有的 `matches` 模式匹配表达式，**不额外发明**工程配置专用运算符或条件编译预处理器指令；
- 属性附着 `^expr` 内部可以是任意合法的编译期表达式，既可以直接写完整路径 `^attrs.derivation.default`，也可以先通过普通 `use ... as ...` 起本地别名再使用。

## 正式定义

### 六个内置包的职责与不可逾越的边界

Flurry 的内置基础设施固定由以下**六个内置包**构成（不再另立第七个内置包）：

| 内置包 | 核心职责 | 关键归属与语义边界 |
|---|---|---|
| **`builtin`** | 语言最基础的原语类型、集中 builtin 绑定层、基础资源协议（如 `Once`、`Drop`、`Copy`）、原始字符串 `str` 与 `math` 数学模块 | `str` 归属 `builtin`；`math` 归属 `builtin` 并通过 `builtin.prelude` 导出 `math` 模块入口，**不是第七个内置包** |
| **`meta`** | 编译期（`comptime`）基础设施、AST/类型反射、列表与编译器暴露的 comptime 接口 | 所属包不改变阶段契约：`meta` 提供的操作仍须严格满足对应的 `comptime` 阶段要求 |
| **`std`** | 跨平台系统编程基础库，包括内存分配器范式（`std.mem`）、堆分配字符串 `String`、容器、I/O 与运行时栈池协议 | `String` 归属 `std`；内存相关模块统一命名为 `mem`；**`std.prelude` 不默认导入** |
| **`build`** | 当前工程构建实例的只读配置信息、构建模式、宿主/目标元信息与包元数据查询接口 | 绑定到**定义所属的构建实例**，不因被消费者调用或内联而变成全局可变状态 |
| **`attrs`** | 语言官方属性构造接口（如 `attrs.abi`、`attrs.layout`、`attrs.effects`、`attrs.derivation`） | 经由普通表达式路径解析，属性位置对 `attrs` 无任何查找特权 |
| **`verification`** | 程序形式化验证所需的数学对象与规范操作（如逻辑 `Set`、`Map`） | `verification` 中的程序状态规格归属程序验证层，**绝不**因此混入或成为 PTC（类型命题求解器）的类型命题 |

关于数据类型的两项核心语义边界：
- **没有 `Option` 与 `Result` 库枚举**：Flurry 原生提供可选类型 `?T`（`null`、`x?`）与错误限定结果 `!E T` / `![E1, E2] T`（`error e`、`x!`、`! { ... }`），在六个内置包（含 `builtin` 与 `std`）中均不引入或导出名为 `Option` / `Result` 的标准库枚举；
- **集中绑定层规范**：底层编译器原语符号（`.symbol'builtin`）只允许在内置包内部的集中绑定层建立具名绑定，用户代码与内置包其余实现统一通过具名绑定或公开接口引用。

### Prelude 注入规则与 `math` 模块定位

六个内置包的 `prelude` 遵循明确的分层默认注入策略：

| 内置包 | 是否默认导入包根 | 注入优先级与防自环规则 |
|---|---|---|
| `builtin.prelude` | **是（默认导入）** | 作为普通局部通配来源注入用户包根；**`builtin` 自身不隐式导入自己的 prelude** |
| `meta.prelude` | **是（默认导入）** | 同上；`meta` 自身不隐式导入自己的 prelude |
| `build.prelude` | **是（默认导入）** | 同上；`build` 自身不隐式导入自己的 prelude |
| `attrs.prelude` | **是（默认导入）** | 同上；`attrs` 自身不隐式导入自己的 prelude |
| `verification.prelude` | **是（默认导入）** | 同上；`verification` 自身不隐式导入自己的 prelude |
| `std.prelude` | **否（须显式导入）** | 需要时由用户在包根写 `use std.prelude.*;`；包内子模块经普通词法父级查找使用 |

默认 prelude 的四条解析不变量：

1. **普通通配优先级、零特权**：五个默认 prelude 严格等同于写在包根的普通局部通配导入——它们**不高于**本地直接声明或显式 `use` 导入（用户本地声明或显式 `use` 可以干净地遮蔽 prelude 中的同名项），也**绝不自动成为**当前包的对外公开接口。
2. **原始声明身份去重**：若同一个原始声明经由多个 prelude（例如同时经由默认 prelude 与显式 `std.prelude`）进入包根，名称解析器按原始声明身份自动去重合并；若两个不同来源引入了真正不同的同名声明，则完全遵循普通通配歧义规则。
3. **成员由各 Prelude 显式清单决定**：某个短名是否默认可用，完全取决于对应内置包的 `prelude` 模块实际公开再导出了哪些成员，绝不能仅凭“这个名字很常见”就绕过导入规则。
4. **`math` 的精确归属与语义**：
   - `math` 是 `builtin` 包内的模块，经由 `builtin.prelude` 导出模块入口 `math`，因此常规写法为 `math.sqrt(...)`，也可显式使用完整路径 `builtin.math.sqrt(...)`；
   - `math` 同时定义 `Eq`、`Ord`、`Order` 等核心比较协议；当这些协议被其他入口（如 `std.prelude`）再导出时，严格保留其位于 `builtin.math` 的原始声明身份；
   - `math` 中的数值函数是 LLVM intrinsic 的泛型包装，仍严格按具体数值类型与目标架构契约接受类型检查，绝不因为默认可见而改变任何浮点/整数语义。

### 属性名称的统一解析规则

在 `^expr` 属性标注语法中，`expr` 的名称查找与普通值/类型表达式**完全一致**，遵循统一命名空间：

- 处于 `^` 之后的属性位置**绝不**额外优先搜索 `attrs` 包；
- 使用者既可以写完整路径 `^attrs.derivation.default`，也可以先用普通 `use attrs.derivation.default as default_strategy;` 引入别名，再写 `^default_strategy`；
- 名称选定后，再由[属性系统](../comptime/attribute.md)验证其编译期求值、产出的 `Object` 结果以及附着目标的合法性；
- 如果当前作用域中存在一个同名的普通局部变量遮蔽了某个属性构造器，属性位置**绝不能**因为“此处需要属性”就跳过该局部绑定去外层寻找同名项。

### `build` 上下文的定义端绑定与宿主/目标分离

`build` 内置包向编译期代码暴露当前构建实例的配置信息，但为了保证模块化可组合性与交叉编译正确性，必须守住以下四条边界：

1. **定义端绑定（Lexical Build Instance）**：`build` 永远描述**定义所在源码自身所属的具体构建实例**。当依赖库包 `L` 中的函数、常量、内联函数或模板读取 `build.mode` 时，读取的是 `L` 自身构建实例的配置，**绝不会**在被应用包 `A` 调用、内联或实例化后悄悄变成读取消费者 `A` 的全局可变配置。若库函数确实希望依据调用方的配置决定行为，必须通过显式 `comptime` 参数（如 `fn tracing_allowed(comptime requested: bool) -> bool`）让调用方显式传入。
2. **默认指向 Host Pipeline**：`build` 中的默认字段描述的是 **host pipeline** 的配置。即使某项声明被投影到 GPU 或其他异构设备管线，也**不会**使 `build.target` 隐式切换成设备目标；若需读取特定目标库（如 `cuda`）或异构管线的配置，应通过 `build.package_metadata("cuda")` 按该包约定的类型显式查询（详见[投影声明与类型接口](../pipeline-projection/declarations-and-interfaces.md)）。
3. **语义依赖追踪而不分裂名义类型**：源码对 `build` 字段的每次读取都会被编译器记录为增量语义依赖——一旦该构建配置项发生变化，依赖它的结果必须失效并重算；但改变构建配置本身**不会**自动为每个普通 `struct` 声明凭空创造另一个不同的名义类型身份。
4. **宿主执行环境与目标产物环境严格分账**：运行 `luna` 编译器的宿主机（host machine）与 host pipeline 编译产物面向的目标平台（target machine）是两个独立概念。交叉编译时，host pipeline 的目标架构完全可能与运行编译器的机器不同，绝不能把编译器的执行机信息直接混充为默认目标配置。

下表汇总三类容易混淆的环境概念及其在 `build` 包与构建管线中的精确分工：

| 环境角色 | 物理含义 | 在构建与编译中的使用场景 | 禁止混淆的错误做法 |
|---|---|---|---|
| **构建宿主环境（Compiler Host）** | 运行 `luna` 工具、`package.fl` 配置求值与构造宏/生成脚本的当前机器 | 执行构建期 `comptime` 脚本、磁盘生成、宿主机工具调用 | 绝不能把宿主 CPU 架构直接当作默认产物目标架构 |
| **Host Pipeline 目标环境（Default `build.target`）** | 当前构建目标的主程序（CPU 侧可执行文件或库）将要运行的目标平台 | 默认 `build.target`、`build.mode`、条件编译与目标 ABI 校验 | 交叉编译时可能与编译器宿主机不同；投影到设备管线时也不隐式改写此值 |
| **异构/投影目标包配置（`build.package_metadata`）** | 特定加速后端或平台包（如 `cuda`、`vulkan`）注册的专属特性与目标配置 | 通过 `build.package_metadata("cuda").features.get(...)` 按约定类型显式读取 | 缺失时返回 `null`（`?T`），绝不静默回退到 host pipeline 配置 |

### 内置包与孤儿规则（Coherence）的特殊边界

除本篇规定的名称与 prelude 入口外，六个内置包在 trait 实现归属上享有一项严格受限的内置协同规则：

- 对**编译器 builtin 类型**（例如原始标量、指针、切片、`str` 等），`builtin`、`meta`、`build`、`attrs`、`std`、`verification` 六个内置包都可以为其编写固有 `impl` 与 trait `impl`，不受普通孤儿规则限制，不要求目标类型或 trait 归当前内置包所有；
- 该豁免**绝不**自动扩展到用户包或非 builtin 类型，也**绝不**免除重复实现、重叠冲突或其余语义与阶段检查；
- 六个内置包自身实现代码同样遵守**集中 builtin 绑定层规范**——底层原始符号 `.symbol'builtin` 仅允许出现在集中绑定定义（`typealias` / `const` / 绑定函数）中，其余实现与签名一律复用具名绑定，绝不在使用点散落原始 `.symbol'builtin`。

## 常见示例

### 示例一：显式导入 `std.prelude.*` 并在子模块中自然使用

~~~flurry
use std.prelude.*;

mod greeting {
    fn show() {
        println("hello");
    }
}

fn main() {
    greeting.show();
}
~~~

输出 `hello`。`println` 由包根显式导入的 `std.prelude.*` 提供，子模块 `greeting` 通过普通词法父级作用域访问它；若删去包根的 `use std.prelude.*;` 且不显式导入 `println`，则编译器报错提示 `println` 未定义。

### 示例二：通过普通 `use ... as ...` 为官方属性建立别名

~~~flurry
use attrs.derivation.default as default_strategy;

trait Code {
    fn code(*self) -> u32;
}

struct Marker {}

^default_strategy
derive fn constant_code for Code {
    fn code(*self) -> u32 {
        7
    }
}

derive Code for Marker;
~~~

`default_strategy` 与直接书写 `^attrs.derivation.default` 指向完全相同的属性构造接口。具体派生策略选择规则仍归[派生与策略](../traits/derivation.md)管辖，`use` 仅缩短名称。

### 示例三：定义端固定配置 vs 显式接收调用方 `comptime` 选择

~~~flurry
-- 方式 A：在定义所属构建实例中固定求值
const TRACE_ENABLED: bool = build.mode matches .debug;

fn trace_enabled() -> bool {
    TRACE_ENABLED
}

-- 方式 B：显式接收调用方传入的 comptime 布尔参数
fn tracing_allowed(comptime requested: bool) -> bool {
    requested
}

fn local_choice() -> bool {
    tracing_allowed(build.mode matches .debug)
}
~~~

在方式 A 中，即使 `trace_enabled` 定义在以 release 模式构建的依赖包里，而消费者以 debug 模式构建，调用 `trace_enabled()` 返回的依然是定义包自身的 `false`；在方式 B 中，调用方把自己的 `build.mode matches .debug` 明确作为 `comptime` 实参交付，完全不存在隐式全局配置污染。

### 示例四：显式查询目标包元数据（保留可选性，不回退 Host 架构）

~~~flurry
use cuda;

comptime {
    const features = build.package_metadata("cuda").features;
    const arch: ?cuda.config.TargetArch = features.get(.target_arch, cuda.config.TargetArch);
}
~~~

这里通过 `build.package_metadata("cuda")` 查询 CUDA 包显式注册的 `target_arch` 特性配置，其返回类型为原生可选类型 `?cuda.config.TargetArch`。若未配置该项，结果为 `null`，如何处理缺失完全由 CUDA 库决定，绝不静默回退到 host pipeline 的 CPU 架构。

### 示例五：反例——局部绑定遮蔽属性名时不跳过统一命名空间

~~~flurry
fn bad_shadowed_attribute() {
    let attrs: u32 = 1;
    -- 非法示例：统一命名空间下 attrs 命中局部变量 u32，
    -- 属性位置绝不跳过它去查找内置包 attrs
    ^attrs.effects.direct_passing
    effect cfg() -> u32;
}
~~~

由于 `attrs` 在局部作用域内已被 `let attrs: u32 = 1;` 遮蔽，属性表达式 `^attrs.effects.direct_passing` 解析失败，绝不会绕过局部绑定去检索内置包 `attrs`。

### 示例六：使用默认 `builtin.prelude` 中的 `math` 模块入口与比较协议

`math` 属于 `builtin` 并经 `builtin.prelude` 默认导出 `math` 模块入口，因此无需手写 `use builtin.math;` 即可直接调用 `math.sqrt` 或显式写出完整路径 `builtin.math.sqrt`：

~~~flurry
use std.prelude.*;

fn hypotenuse_sq_root(a: f64, b: f64) -> f64 {
    let sum = a * a + b * b;
    math.sqrt(sum)
}

test math_prelude_and_identity {
    let r1 = hypotenuse_sq_root(3.0, 4.0);
    let r2 = builtin.math.sqrt(25.0);
    println("{} {}", r1, r2);
}
~~~

输出 `5 5`。同时，因为 `builtin.prelude` 遵循普通局部通配优先级，如果用户自己在当前包根定义了名为 `math` 的局部模块或变量，本地确定命名项会干净地遮蔽默认 prelude 中的 `math`（此时仍可通过显式路径 `builtin.math.sqrt(...)` 访问内置数学模块）。

### 示例七：反例——未导入 `std.prelude` 时不能默认假定 `String` 或 `println` 存在

~~~flurry
-- 包根未写 use std.prelude.*;
fn missing_std_prelude() {
    -- 非法示例：std.prelude 不默认注入，println 不在当前作用域中
    println("missing import");
}
~~~

由于 `std.prelude` 刻意保持显式导入（避免在裸机、内核或最小化环境中隐式绑定高层系统库），不写 `use std.prelude.*;` 或显式 `use std.io.println;` 时编译器直接报告名称缺失。

### 示例八：跨包内联与模板保持定义端 `build` 实例上下文

假设库包 `metrics` 在 release 配置下编译，其导出一个 `inline fn` 读取自身 `build.mode`：

~~~flurry
-- metrics/src/lib.fl（构建实例：release）
pub inline fn is_metrics_debug() -> bool {
    build.mode matches .debug
}

-- app/src/main.fl（构建实例：debug，依赖 metrics）
use std.prelude.*;
use metrics.is_metrics_debug;

fn main() {
    -- 即使 app 处于 debug 模式且 is_metrics_debug 被内联到 app 中，
    -- metrics 内读取的 build.mode 仍绑定于 metrics 自身的构建实例（release）
    println("{} {}", is_metrics_debug(), build.mode matches .debug);
}
~~~

输出 `false true`。若 `metrics` 希望根据调用方 `app` 的构建模式决定行为，必须将 `comptime enabled: bool` 作为显式参数写入函数签名（见示例三方式 B）。

## 与 Rust / Zig / C / C++ 的关键差异

| 对照语言 | 内置库、Prelude 与构建信息机制对比 |
|---|---|
| **Rust** | Rust 由 edition 与 `#![no_std]` 设置决定默认的 `std::prelude` 或 `core::prelude`（参见 [Rust Prelude](https://doc.rust-lang.org/reference/names/preludes.html)）；Flurry 将五个语言/元编程/构建/属性/验证内置包的 prelude 设为默认注入，而要求显式 `use std.prelude.*;`，且全部统一按普通通配优先级与身份去重参与查找 |
| **Zig** | Zig 通过 `@import("std")` 与 `@import("builtin")` 分别引入标准库与编译目标信息（参见 [Zig `@import`](https://ziglang.org/documentation/master/#import)）；Flurry 将基础语言内容、编译期反射与构建实例信息分别清晰归属到 `builtin`、`meta` 与 `build` 三个内置包 |
| **C / C++** | C/C++ 通过标准头文件、C++ 模块与预处理器宏（`#ifdef` / `-D`）组合库声明与构建开关（参见 [C 头文件](https://gcc.gnu.org/onlinedocs/cpp/Header-Files.html)、[C++ 条件包含](https://eel.is/c++draft/cpp.cond)）；Flurry 取消文本预处理器，用强类型只读 `build` 上下文配合 `comptime` 表达式表达构建配置选择 |

## 运行时实现设计引导

1. **构建常量纯静态物化**：由 `build` 上下文计算出的配置常量严格按跨阶段值传递规则在编译期求值并物化进运行时代码，**绝不能**为每次读取 `build.mode` 生成向构建工具或环境变量发起的运行时动态查询。
2. **实例隔离的代码生成与缓存**：当同一份库源码在两个不同构建实例（如 debug 与 release，或开启不同 feature）下产生不同分支或不同常量值时，代码生成与缓存必须严格绑定到各自的实际构建输入，绝不能把某一次构建物化的常量错误复用到配置不同的另一个实例中。当公开函数返回这类构建常量时，后端按普通函数与返回值 ABI 处理即可。

## 编译器实现引导

1. **包根默认 Prelude 注入机制**：初始化任意非自身提供者的包根作用域时，按已登记的内置包身份注册五个默认 prelude（`builtin`、`meta`、`build`、`attrs`、`verification`）作为普通局部通配来源，严格排除对应提供者自身以防自环；`std` 不参与默认注入。绝不在名称解析器之外另建一套绕过普通遮蔽与身份去重规则的“内建短名快表”。
2. **属性位置复用统一名称解析**：`^expr` 直接走与普通表达式完全相同的名称解析管线；属性前端只负责后续的 `comptime` 求值、校验结果为合法属性 `Object` 以及验证目标附着契约，从而从根源保证属性位置与普通表达式位置绝不会选出两份不同的同名声明。
3. **定义端 `build` 环境句柄与精细缓存键**：每个 `build` 查询隐式绑定当前定义所属构建实例的环境句柄；即便该函数被跨包内联或作为模板展开到消费者包中，其内部对 `build` 的引用仍必须保留原定义包的构建实例句柄。增量缓存仅记录函数或常量**实际读取**的配置字段、依赖结果及必要的宿主/目标标识，不把未读取的无关全局构建字段机械塞进每个缓存键。
4. **构建自举环严格报错**：若某个 `build` 配置或元数据项的计算反过来依赖正在等待该结果的构建任务，必须直接交由构建调度器报依赖环诊断，**绝不允许**用宿主机默认值、其他 umbrella 成员的配置值或上一次构建残留的旧缓存值来凑合填补未决输入。

### 默认 Prelude 注入与查找伪代码

~~~text
init_package_root_scope(pkg, builtin_registry):
    scope = new_module_scope(pkg.root)
    default_providers = [builtin, meta, build, attrs, verification]
    for provider in default_providers:
        if provider.id == pkg.id:
            continue   // 提供者自身绝不隐式注入自己的 prelude
        scope.add_glob_import(provider.prelude_module, source = DefaultPrelude)
    // 注意：std 不在 default_providers 中，须由用户显式写 use std.prelude.*;
    return scope
~~~

### 常见误解与规范核对表

| 常见误解 | 真实规范契约 |
|---|---|
| “`math` 是第七个内置包” | 错：`math` 属于 `builtin`，仅通过 `builtin.prelude` 导出 `math` 模块入口 |
| “`std.prelude` 与 `builtin.prelude` 一样默认可用” | 错：`std.prelude` 必须显式导入，其余五个内置包 prelude 默认作为普通通配注入非自身包根 |
| “`^expr` 会自动优先到 `attrs` 里找名字” | 错：`^expr` 完全复用统一命名空间普通名称解析，可被同名局部变量遮蔽 |
| “在 GPU 投影函数里 `build.target` 会自动变成 GPU 架构” | 错：`build` 默认始终指 host pipeline；设备/目标库配置应通过 `build.package_metadata(...)` 按类型查询 |
| “在依赖包里写 `build.mode` 会跟随最终应用包的构建模式变化” | 错：`build` 绑定到定义包自身的构建实例；跨包传选择必须显式走 `comptime` 参数 |
| “`verification.Set` 可以直接作为 PTC 类型命题使用” | 错：PTC 只处理类型命题，程序状态/内存/资源规格归程序验证层，不因来自 `verification` 包而混入 PTC |

### 六个内置包的核心接口分布速览

以下速览表帮助开发者与编译器维护者快速定位常用语言与库能力归属哪个内置包，避免在错误包中重复造轮子或破坏依赖分层：

| 能力领域 | 归属内置包与典型路径 | 是否经默认 Prelude 可见 |
|---|---|---|
| 原语数值类型（`u8`..`u64`、`i8`..`i64`、`f32`/`f64`、`bool`、`usize`、`void`） | `builtin`（集中绑定层导出） | 是（`builtin.prelude`） |
| 原始字符串切片 `str` 与 `Once` / `Copy` / `Clone` / `Drop` 资源协议 | `builtin` / `builtin.resources` | 是（`builtin.prelude`） |
| 数学 intrinsic 泛型包装与比较协议（`math.sqrt`、`Eq`、`Ord`、`Order`） | `builtin.math` | 是（`builtin.prelude` 导出 `math` 与核心协议） |
| `Type`、`List`、AST / 反射与编译期元编程原语 | `meta` | 是（`meta.prelude`） |
| 当前构建模式、目标元信息与 `package_metadata` 查询 | `build` | 是（`build.prelude`） |
| 官方类型化属性构造器（`abi`、`layout`、`effects`、`derivation` 等） | `attrs` | 是（`attrs.prelude`） |
| 程序验证逻辑集合、映射与规范谓词 | `verification` | 是（`verification.prelude`） |
| 分配器范式（`std.mem`）、堆字符串 `String`、容器 `Vec`/`Box`、I/O 与 `StackPool` | `std` | **否**（须显式写 `use std.prelude.*;` 或按模块路径导入） |

### 典型设计演进示例：在内置包内遵守集中绑定层原则

在实现 `builtin`、`meta`、`build`、`attrs`、`std`、`verification` 六个内置包源码时，底层编译器原语符号（`.symbol'builtin`）严禁散落在各处函数签名或实现体中，而必须先在集中绑定层建立具名绑定，再供其余模块统一复用：

~~~flurry
-- 合法（仅在内置包集中绑定层中定义一次）：
pub typealias u8 = .u8'builtin;
pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;

-- 合法（包内其余模块与用户代码统一复用具名绑定）：
pub fn byte_identity(x: u8) -> u8 {
    x
}
~~~

这一约定确保整个 sysroot 的原语入口单一可审计：无论前端解析器、文档工具还是下游用户包，都能通过清晰统一的具名声明身份追踪每一个基础类型与原语操作。

### 编译器验收测试清单

1. **防自环注入验证**：编译 `builtin`、`meta`、`build`、`attrs`、`verification` 自身时，确认编译器不会向提供者自身注入自己的默认 prelude；
2. **局部遮蔽优先级验证**：在用户包根直接定义与某个默认 prelude 同名的声明或显式 `use`，验证本地确定命名项无歧义覆盖 prelude 项；
3. **身份跨包去重验证**：同时启用默认 `builtin.prelude` 与显式 `use std.prelude.*;` 时，经两者共同暴露的同一原始声明（如 `Eq`）按原始身份合并，不报歧义；
4. **跨包 `build` 实例隔离验证**：依赖包与消费包使用不同 `build.mode` 构建并发生跨包内联时，确认各自读取的 `build.mode` 严格对应定义所属构建实例。

### 内置包之间的合法依赖方向

为了避免在 sysroot 引导构建阶段引入不可解的包级循环，六个内置包保持清晰的层次化依赖视图：

~~~text
builtin  (原语集中绑定层、str、Once/Copy/Drop、math)
   ▲
   ├── meta         (comptime 反射与 AST/类型接口)
   ├── attrs        (官方属性构造器)
   ├── build        (构建实例与包元数据查询)
   ├── verification (程序验证数学集合与规范接口)
   └── std          (分配器范式 std.mem、String、容器、I/O 与运行时栈池)
~~~

这一分层确保最底层的 `builtin` 不反向依赖高层系统库 `std`，也解释了为何裸机或最小化程序在不写 `use std.prelude.*;` 的情况下仍能默认获得完整的核心语言原语、属性、元编程与构建查询入口。
