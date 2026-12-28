# 代码组织

**语言：** [English](../../../../docs/code-organization/index.md) · 简体中文

## Intro

当程序规模从单个演示脚本成长为多文件、多库协同的系统工程时，语言必须清晰回答四个基础问题：**源码文件如何组成模块树**、**每个名字在任意位置究竟解析到哪一份声明**、**哪些外部调用方被允许访问它**，以及**多个包如何在共享工程下协作而不破坏封装边界**。

Flurry 采用一套从磁盘目录到静态语义层的分层代码组织模型：编译器先从选定的源码目录发现并建立模块树，再由声明、可见性修饰与 `use` 导入规则共同确定名称绑定与公开接口。在这个体系中，**包（package）是定义归属、默认访问范围与依赖接口的根本边界**；**Umbrella** 负责将多个包组织为统一管理的工程并共享构建配置，但**绝不**把多个成员包合并成一个更大的私有作用域。

## 语法

代码组织相关的核心表面语法如下（完整词法、路径与声明规则见[全局语法](../../../../docs/grammar/syntax)）：

~~~text
module_def -> mod id { (configuration | definition | statement)* }
visibility -> pub | private
use_statement -> visibility? use path
configuration -> .id expr
~~~

各语法构造在代码组织体系中的职责：

| 语法构造 | 表面形式示例 | 职责与边界 |
|---|---|---|
| `module_def` | `mod implementation { ... }`、`private mod detail { ... }` | 在当前容器内部声明内联模块；模块体中可包含模块配置、声明与语句 |
| `visibility` | `pub`、`private`（省略时默认包内可见） | 控制声明或 `use` 入口的访问范围，共三档边界 |
| `use_statement` | `use std.prelude.*;`、`pub use detail.answer;` | 在当前作用域引入短名绑定，或对外暴露显式公开再导出入口 |
| `configuration` | `.attr expr` | 为所属文件模块或 `mod.fl` 目录模块附着模块级属性配置 |

需要区分语言语法与工程目录约定：`package.fl` 描述文件、`src/` 源码目录、`src/main.fl` / `src/lib.fl` 默认根文件以及 `mod.fl` 目录入口属于源码组织约定，不是额外的语言保留关键字。

## 正式定义

### 阅读路线

本组七篇子文档由宏观工程边界逐步深入到微观名称查找与构建调度，每篇解决一类正交问题：

| 文档 | 核心主题与解决的问题 |
|---|---|
| [包与 umbrella](packages-and-umbrella.md) | 包身份、依赖图、默认根文件、umbrella 工程成员隔离与 `luna` 单二进制 CLI 职责 |
| [源码与模块](modules-and-sources.md) | 文件/目录到模块树的自动映射、`mod.fl` 角色、源码扫描、模块属性与静态重名冲突 |
| [作用域与路径](scope-and-paths.md) | 统一命名空间（类型/值/模块/label）、词法查找顺序、前导点 `.` 静态容器定位与遮蔽规则 |
| [可见性](visibility.md) | 默认包内 / `private` / `pub` 三档访问范围、逐段路径权限检查与再导出上限约束 |
| [导入与再导出](imports-and-reexports.md) | 单项/分组/别名/局部通配导入、禁止公开通配再导出（`E4015`）、身份去重、歧义与循环求解 |
| [内置包](builtin-packages.md) | 六个内置包职责、五个默认 prelude 与显式 `std.prelude`、`math` 定位、属性解析与 `build` 上下文 |
| [配置、脚本与构建](configuration-and-scripts.md) | `package.fl` 的 comptime 配置计算、scripts 任务、构造宏准备先后、生成源码注册与依赖调度 |

### 四种必须严格区分的关系

理解 Flurry 代码组织最容易犯的错误，是把不同编译阶段的关系混为一谈。规范明确划分以下四种彼此正交的关系：

| 关系类别 | 决定什么 | 明确**不**等价于什么 |
|---|---|---|
| **源码发现（Source Discovery）** | 确定本次构建输入中包含哪些 `.fl` 文件、各文件承担什么角色（包根、普通模块、目录入口、配置或脚本） | 扫描到 `scripts/` 下的脚本**不意味着**自动执行它；发现文件也**不意味着**立即求值其中所有 `comptime` 主体或运行全部测试 |
| **模块包含（Module Containment）** | 确定文件、目录与内联 `mod` 之间的嵌套名称容器关系与 `.` 父级定位路径 | 导入一个模块或声明的名字**不意味着**执行其函数体或重复初始化存储 |
| **包依赖（Package Dependency）** | 使被依赖包的公开接口与合法实现进入当前包的构建与检查世界 | 同处一个 umbrella 目录下的相邻包**不自动获得**对彼此的依赖、名称可见性或私有访问权限 |
| **构建依赖（Build Dependency）** | 规定某项工作（如解析消费宏的源码）开始之前必须先完成并交付的前置产物（如宏脚本或生成源码） | 静态名称解析允许的循环 `use` **不能**授权构建准备环或编译期求值环 |

下面的架构图概括了从 Umbrella 到包、模块树、公开出口与名称绑定的层级流动：

~~~mermaid
flowchart TD
    U[Umbrella] --> A[应用包]
    U --> L[库包]
    A -->|显式依赖| L
    A --> AR[包根与模块树]
    L --> LR[包根与模块树]
    LR --> I[公开声明与再导出]
    I -->|名称绑定| AR
~~~

### 原始声明身份守恒

Flurry 的整个类型系统与 trait 一致性建立在**原始声明身份（origin declaration identity）守恒**之上：

1. **路径与别名不改变归属**：无论一个类型、trait、效应操作或函数经过多少层 `use ... as ...` 别名或跨包 `pub use` 再导出到达使用者，它始终保持最初定义它的那个包与声明身份；
2. **支撑 Coherence 与孤儿规则**：[包归属与一致性](../traits/coherence.md)严格依据原始定义包而非再导出包判定 `impl` 归属权——消费者或中间门面包绝不能靠 `pub use` 或起别名窃取外部类型的本地定义权；
3. **单一语义实体**：经多条路径导入的同一声明在名称解析阶段按原始身份去重，在运行时对应同一份函数实体、静态存储或类型描述。

### 从磁盘目录到可执行程序的端到端组织管线

以下流程概括了 `luna` 从工程目录出发、依次经由代码组织各子系统最终交付类型检查的完整数据流：

~~~text
1. package.fl (comptime) ──► 确定包身份、依赖表、选定根文件 (src/main.fl | src/lib.fl) 与前置任务
2. scripts / 宏 / 生成任务 ──► 先于消费者解析交付构造宏接口与显式注册的生成源码
3. 目录扫描发现 (src/)    ──► 建立文件模块、目录模块、mod.fl 主体并拒绝同级重名冲突
4. 默认 Prelude 注入      ──► 向非自身提供者包根注入 5 个默认 prelude（不含 std.prelude）
5. 统一命名空间与 use 求解 ──► 显式占位 + 局部通配有限工作队列收敛 + 禁止 pub use ...* (E4015)
6. 三档可见性校验          ──► 核验逐段路径权限与原始声明许可上限
7. 类型检查与 Coherence    ──► 依据原始声明身份与合法依赖构建实现世界
~~~

在这一七步链条中，任意上游阶段产出的结构化事实都是下游阶段的只读契约：例如第 5 步的名称解析绝不能反向触发第 2 步的脚本执行，第 6 步的可见性失败也绝不能让第 5 步回退到外层作用域另找同名项。

## 常见示例

### 示例一：单文件内隐藏实现细节并暴露清晰公共入口

通过 `private mod` 隐藏内部模块路径，再用显式 `pub use` 在包根暴露稳定公开接口：

~~~flurry
use std.prelude.*;

private mod implementation {
    pub fn answer() -> u32 {
        42
    }
}

pub use implementation.answer;

fn main() {
    println("{}", answer());
}
~~~

执行输出 `42`。拆解其中的三条核心语义：
1. `implementation` 本身是 `private` 的，外部包不能写 `pkg.implementation.answer`；
2. 但 `answer` 的原始声明是 `pub`，因此包根可以通过 `pub use implementation.answer;` 将其合法提升为包根的公开入口；
3. `use std.prelude.*;` 是普通局部通配导入，仅为包内提供 `println` 等便捷短名，**不会**变成当前包的公共出口（事实上 `pub use ...*` 也会被静态禁止）。

### 示例二：将程序拆分为两个源码文件（自动文件模块 + 默认包内可见）

目录布局：

~~~text
src/
├── main.fl
└── arithmetic.fl
~~~

`arithmetic.fl`：

~~~flurry
fn twice(value: u32) -> u32 {
    value * 2
}
~~~

`main.fl`：

~~~flurry
use std.prelude.*;
use arithmetic.twice;

fn main() {
    println("{}", twice(21));
}
~~~

执行输出 `42`。这里有三个与常见 C/Rust 习惯不同的要点：
1. `src/arithmetic.fl` 无需在 `main.fl` 中写任何 `mod arithmetic;` 声明，目录扫描会自动在包根下建立 `arithmetic` 文件模块；
2. `arithmetic` 模块与函数 `twice` 未写可见性修饰符，因此**默认在当前包内可见**，同包的 `main.fl` 可以直接协作调用，而无需为了包内共享就把内部函数标成对外部公开的 `pub`；
3. `use arithmetic.twice;` 仅在 `main.fl` 中引入短名 `twice`，不是文本包含，也不触发重复编译。

### 示例三：反例——同处 Umbrella 不授予跨包私有访问权

若工程中有 `app` 与 `lib_core` 两个包（即使 `app` 显式依赖 `lib_core`），`lib_core` 中未标 `pub` 的函数仍受包边界保护：

~~~flurry
-- 在 lib_core/src/lib.fl 中：
pub fn public_api() -> u32 { 10 }
fn package_only_helper() -> u32 { 20 }

-- 在 app/src/main.fl 中：
use lib_core.public_api;          -- 合法：原始声明为 pub 且入口可达
-- use lib_core.package_only_helper; -- 非法：默认包内可见仅限 lib_core 包内部
~~~

即使两个包位于同一个 umbrella 下并共享工程配置，跨包访问仍严格受 `pub` 与显式依赖约束。

### 示例四：多级目录模块配合包根门面再导出

在一个中等规模的库包中，常见的目录分层与接口收口写法如下：

~~~text
src/
├── lib.fl
└── format/
    ├── mod.fl
    ├── encoder.fl
    └── scratch.fl
~~~

`src/format/encoder.fl`：

~~~flurry
pub fn encode_tag(value: u32) -> u32 {
    value + 1
}
~~~

`src/format/scratch.fl`：

~~~flurry
fn scratch_capacity() -> u32 {
    64
}
~~~

`src/format/mod.fl`：

~~~flurry
pub use encoder.encode_tag;
~~~

`src/lib.fl`：

~~~flurry
pub use format.encode_tag;
~~~

该结构的封装效果清晰明了：
- 包内其他模块可以直接使用默认包内可见的 `format.scratch.scratch_capacity()`；
- 外部依赖包只能通过包根公开入口 `my_lib.encode_tag` 访问编码函数，无需了解也无法直接进入 `format.scratch` 内部细节；
- 全程采用显式 `pub use`，符合禁止公开通配再导出（`E4015`）的规范要求。

## 与 Rust / Zig / C / C++ 的关键差异

| 对照语言 | 对应机制与核心差异 |
|---|---|
| **Rust** | 模块、`use`、`pub use` 分别承担组织、绑定与再导出；差异在于 Flurry 的无修饰声明**默认包内可见**（而非默认模块私有），模块由选定源码目录自动扫描发现，且普通名称与控制流 `label` 共用**统一命名空间**。参见 [Rust 可见性](https://doc.rust-lang.org/reference/visibility-and-privacy.html)、[Rust 命名空间](https://doc.rust-lang.org/reference/names/namespaces.html) |
| **Zig** | 通过 `@import` 显式导入文件容器类型，并由 `build.zig` 组织模块；Flurry 先按源码根目录扫描自动建立文件与目录模块树，随后由 `use` 在已有模块树上建立名称绑定。参见 [Zig `@import`](https://ziglang.org/documentation/master/#import) |
| **C** | 不具备语言级包私有模块系统，工程上通过 `#include` 头文件提供文本声明并以翻译单元和链接器组织实现；Flurry 的 `use` 基于已解析的语义声明身份建立绑定，绝不执行源文本包含。参见 [C 头文件](https://gcc.gnu.org/onlinedocs/cpp/Header-Files.html) |
| **C++** | `namespace`、`using` 与 C++20 模块导出承担名称与接口组织；Flurry 的默认包内可见性、自动目录模块与严格禁止公开通配再导出构成不同的封装边界。参见 [C++ `using`](https://eel.is/c++draft/namespace.udecl)、[C++ 模块导入](https://eel.is/c++draft/module.import) |

## 运行时实现设计引导

1. **普通导入零运行时初始化动作**：`use` 与 `pub use` 纯粹是静态编译期名称绑定，不产生任何运行时查找表、模块初始化钩子或动态跳转桩。运行时实际执行的只有程序显式调用的函数、数据读写与已生成的代码。
2. **按原始声明与具体实例生成代码**：代码生成层统一以“原始声明身份 + 归一化实参实例”作为实体键引用实现。同一声明经由多处别名或跨包再导出进入程序时，**不要求**复制函数机器码、静态全局变量存储或类型描述符；至于后端是否对不同名义声明合并相同机器指令（如 ICF），仍须严格遵守语言的类型身份可观察性与程序行为。

## 编译器实现引导

前端从 `luna` 构建层接收选定的构建实例及其源码输入集合，按“建树 → 登记 → 解析 → 权限校验 → 类型/阶段检查”五步流水线推进，每个阶段向后续阶段交付结构化的精确契约：

1. **源码发现阶段**：交付每个文件的工程角色（包根、普通模块、`mod.fl`、配置文件、脚本或生成源码）、所属模块槽位及目录成员结构依赖。
2. **名称解析阶段**：交付每个引用点对应的原始声明身份、当前作用域绑定入口以及经过验证的合法访问路径，杜绝跨命名空间回退。
3. **可见性检查阶段**：交付三档许可域（全局 / 包内 / 模块及后代）证明与公开出口清单，**绝不能**简化成单一的布尔 `is_public` 标志。
4. **编译期上下文绑定阶段**：每个 `comptime` 求值与 `build` 查询沿用其**定义所属的构建实例上下文**；具体泛型/模板实例化精确记录所依赖的配置与输入。
5. **构建调度交接阶段**：将构造宏接口与注册的生成源码作为版本化显式产物交付给依赖它们的消费者解析与检查阶段。

### 三类循环的精确分流诊断

编译器必须将以下三类循环严格区分并分别给出清晰诊断，绝不混为一谈：

| 循环类型 | 允许性 | 负责阶段与规范去向 |
|---|---|---|
| **名称导入/再导出循环** | 允许（只要存在真实声明来源或稳定为空） | 名称解析有限工作队列求解，详见[导入与再导出](imports-and-reexports.md#编译器实现引导) |
| **编译期求值循环** | 静态拒绝（报求值循环诊断） | Comptime 求值器环检测 |
| **构建准备循环**（如解析 A 需先运行脚本 B，而 B 又依赖先解析 A） | 静态拒绝（报构建依赖环诊断） | 构建任务调度器拓扑检查，详见[配置、脚本与构建](configuration-and-scripts.md#编译器实现引导) |

### 跨子系统验收检查表

实现或修改代码组织任意子系统时，必须守住以下六项跨模块全局不变量：

1. 任何新增、删除或重命名 `.fl` 文件的操作都必须触发目录结构缓存失效，不允许残留过期模块槽位；
2. 任意局部通配与显式导入在打乱文件扫描顺序或声明顺序后，产生的绑定结果、身份与诊断必须完全一致；
3. 公开出口的冲突、越权与 `E4015` 必须在提供包自身编译时报错，绝不推迟到下游消费包；
4. `std.prelude` 永不默认注入，五个默认 prelude 绝不注入到其自身提供者包根；
5. 同处 umbrella 的旁支成员包绝不污染当前选定目标的实现世界或作用域查找；
6. 宿主构建脚本的平台信息绝不冒充交叉编译目标的 `build` 上下文配置。
