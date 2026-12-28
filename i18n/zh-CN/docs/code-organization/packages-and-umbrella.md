# 包与 umbrella

**语言：** [English](../../../../docs/code-organization/packages-and-umbrella.md) · 简体中文

## Intro

在多模块协作与软件分发场景中，仅仅拥有文件和目录还不足以界定“对外承诺的 API 边界”与“可以安全演进的内部实现”。Flurry 以**包（package）**作为代码归属、默认协作范围与依赖交付的基本单元：调用方通过包依赖使用其公开接口，而包内部各模块则借助默认包内可见性自由协作，无需把内部辅助函数逐一暴露成全局 `pub`。

当一个工程包含多个相互配合的应用程序与库包时，**Umbrella** 提供顶层工程组织、共享配置与统一构建协调能力。但必须明确：**Umbrella 属于工程管理层，不合并语言语义边界**——每个成员包的定义归属、默认访问权限、实现世界与 `open fn` 封闭范围依然严格以各自的 package 为界。

## 语法

~~~text
use_statement -> visibility? use path
module_def -> mod id { (configuration | definition | statement)* }
~~~

包目录布局约定使用 `package.fl` 作为包描述文件，默认以 `src/` 作为源码根目录。`package.fl` 中编写的工程逻辑使用普通的 `comptime` Flurry 语言，具体工程接口与调度规则见[配置、脚本与构建](configuration-and-scripts.md)。

## 正式定义

### 四个核心工程与编译概念

为了避免混淆磁盘工程结构与编译器内部的检查上下文，规范严格定义以下四个概念：

| 概念对象 | 精确职责 | 边界与不变式 |
|---|---|---|
| **`package`（包）** | 定义归属、包内默认访问范围、依赖接口与孤儿规则（coherence）的基本语义边界 | 每个声明在语言层面归属于且仅归属于一个定义包 |
| **构建目标（Build Target）** | 本次构建命令要求交付的具体产物（可执行文件、库、测试、生成任务等）及其所需输入集合 | 选定目标决定调度哪些包与准备任务，不强迫构建无关成员 |
| **构建实例（Build Instance）** | 一份源码在本次特定目标、配置参数与依赖版本组合下接受编译检查的完整语义上下文 | 同一份源码在不同目标或配置下对应不同构建实例，缓存按实际消费输入区分 |
| **`umbrella`（工程伞）** | 组织多个成员包、共享工程配置、统一版本与构建任务协调的工程容器 | **不是**语言作用域，不自动成为路径的一节，也不授予成员间私有访问权 |

#### 默认根文件与唯一包身份

- **可执行包（Application / Binary）**默认以 `src/main.fl` 作为包根文件；
- **库包（Library）**默认以 `src/lib.fl` 作为包根文件。

包根文件中的所有顶层声明直接隶属于**包根作用域**，**不会**额外嵌套在名为 `main` 或 `lib` 的子文件模块下。具体构建流程总是**先依据构建配置确定选定的根文件与源码集合，再对该源码根执行目录发现**；因此，磁盘上恰好同时出现另一个候选文件（例如库包目录下存在未选中的 `main.fl`），其存在本身绝不会凭空建立第二个独立的 package 身份。

### 依赖关系、Umbrella 成员与实现世界

1. **同工程相邻不等于已依赖**：同一个 umbrella 下的包 `A` 如果需要使用成员包 `B` 的公开接口，仍然必须在包配置中显式声明对 `B` 的依赖。目录在磁盘上相邻**绝不授予**名称访问、私有访问或 trait implementation 归属权。
2. **共享配置不合并模块树与路径**：umbrella 提供的共享配置不要求每个成员脱离工程后仍可独立构建，但也**绝不**将多个成员的模块树合并成一个大树。Umbrella 自身的名称不会自动变成语言源码路径中的外层前缀节（用户不能通过 `..` 越过包根跳入 umbrella 或兄弟包）。
3. **实现世界（Implementation World）的精确边界**：当前构建目标的**合法传递依赖集合**与当前静态作用域共同决定参与 trait resolution 与 coherence 检查的实现世界：
   - 仅构建 umbrella 中的某一个成员目标时，不会因为工程目录下还躺着其他无关成员，就把那些旁支成员中的 `impl` 纳入本次检查；
   - 反过来，凡是已经通过合法依赖进入当前实现世界的冲突 `impl`，属于全局一致性违规，**绝不能**试图靠删减源码里的 `use` 语句来隐藏冲突。

### 原始声明身份与封闭边界

- **再导出不转移定义包**：经由 `pub use` 再导出或 `use ... as ...` 起别名的类型、trait、效应操作或函数，始终保持其原始定义包归属。下游包无法通过给外部类型取一个本地短名就获得为其编写孤儿 `impl` 或私有访问的权限；若确实需要创建属于本地包的新名义类型，必须使用 [newtype](../type/user-defined-types/newtype-and-typealias.md) 而非 `use` 别名或 `typealias`。
- **`open fn` 的封闭边界**：[Open fn 的分散定义](../functions/templates.md)在单个 `package` 内部封闭，umbrella 不会将该封闭边界扩大到跨成员包范围。

下表清晰对照“同包内”、“有显式依赖的同 Umbrella 成员包”与“无显式依赖的同 Umbrella 成员包”在六项核心语言能力上的权限边界：

| 语言能力 | 同一 `package` 内部 | 同 Umbrella 且已声明依赖 | 同 Umbrella 但未声明依赖 |
|---|---|---|---|
| 访问默认（包内可见）声明 | **允许** | 拒绝 | 拒绝 |
| 访问 `pub` 公开声明与显式 `pub use` 入口 | **允许** | **允许** | 拒绝 |
| 为对方定义的类型添加外部 trait 实现（孤儿规则） | **允许**（属本地定义包） | 拒绝（非定义包） | 拒绝 |
| 扩展对方的 `open fn` 分散定义分支 | **允许**（包内封闭） | 拒绝 | 拒绝 |
| 纳入当前构建目标的 Trait 实现世界 | **是** | **是**（传递依赖均纳入） | **否**（旁支成员不纳入） |
| 共享 Umbrella 顶层工程配置与缓存调度 | **是** | **是** | **是**（仅构建层，无语言作用域共享） |

### `luna` 单二进制 CLI 的工具职责

Flurry 取消独立包管理器计划，由 **`luna` 单二进制 CLI** 统一承担语言前端检查、编译降码以及包、umbrella 工程、依赖解算、目标调度、构建任务、缓存与产物交付的全部职责（不另设 `anar` 仓库或独立可执行文件）。

在内部职责分层上：
- **`luna` 构建层**负责求值工程配置、解析包依赖与目标图、调度前置准备任务，再将确定的包身份、根文件、源码集合与依赖接口交付给编译管线；
- **宿主与目标严格分离**：配置脚本或宏工具在宿主机器环境中执行，绝不意味着所构建的目标程序也以该宿主作为目标平台（交叉编译时，宿主环境信息与目标平台信息分别记录）。

## 常见示例

### 示例一：同一 Umbrella 工程中的应用包与库包协作

以下工程包含应用包 `editor` 与库包 `model`，其中 `editor` 在其 `package.fl` 中显式声明了对 `model` 的依赖：

~~~text
workspace/
├── editor/
│   ├── package.fl
│   └── src/main.fl
└── model/
    ├── package.fl
    └── src/lib.fl
~~~

`model/src/lib.fl`：

~~~flurry
pub fn default_limit() -> u32 {
    64
}

fn internal_limit() -> u32 {
    8
}
~~~

`editor/src/main.fl`：

~~~flurry
use std.prelude.*;
use model.default_limit;

fn main() {
    println("{}", default_limit());
}
~~~

运行 `editor` 输出 `64`。尽管 `editor` 与 `model` 同属 `workspace` umbrella，但：
- `editor` 可以访问 `model.default_limit` 是因为同时满足“显式依赖 `model`”与“`default_limit` 为 `pub`”；
- `editor` **绝不能**以同处一个 umbrella 为由访问默认包内可见的 `model.internal_limit`。

### 示例二：跨包再导出保持唯一原始名义类型身份

库包 `protocol` 定义原始名义类型 `Packet`：

~~~flurry
-- protocol/src/lib.fl
pub struct Packet {}
~~~

依赖 `protocol` 的门面包 `facade` 对外再导出 `Packet`：

~~~flurry
-- facade/src/lib.fl
pub use protocol.Packet;
~~~

同时依赖 `protocol` 与 `facade` 的应用包验证两者指向完全相同的类型身份：

~~~flurry
use protocol.Packet as OriginalPacket;
use facade.Packet as PublicPacket;

comptime {
    assumes OriginalPacket == PublicPacket;
}
~~~

编译期命题 `OriginalPacket == PublicPacket` 成立：两个名字引用的是同一个原始名义类型，`facade` 并未因 `pub use` 而成为 `Packet` 的定义包。

### 示例三：反例——在门面包或无依赖成员中越界操作

以下两类常见误操作均会被编译器静态拒绝：

~~~flurry
-- 反例 1：在未声明依赖 model 的同 umbrella 成员包 tools 中导入 model
-- tools/src/main.fl
use model.default_limit; -- 拒绝：tools 未声明对 model 的依赖，相邻目录不建立依赖关系

-- 反例 2：门面包 facade 试图为外部 trait ExternalTrait 与再导出类型 Packet 定义孤儿 impl
-- facade/src/lib.fl
-- pub use protocol.Packet;
-- impl other_pkg.ExternalTrait for Packet { ... }
-- 拒绝：Packet 的定义包仍是 protocol，facade 对它不拥有本地定义包权限
~~~

### 示例四：使用 Newtype 在本地包建立独立名义类型身份

当门面包确实需要在本地包中拥有一个可为其实现外部 trait 的独立名义类型时，应当显式定义 `newtype`（而非 `pub use` 或 `typealias`），并通过 `.as(...)` 完成显式转换：

~~~flurry
-- facade/src/lib.fl
use protocol.Packet;

pub newtype LocalPacket = Packet;

pub fn wrap_packet(raw: Packet) -> LocalPacket {
    raw.as(LocalPacket)
}
~~~

`LocalPacket` 的原始定义包是 `facade`，因此 `facade` 对 `LocalPacket` 拥有完整的本地定义包归属权，同时它与 `protocol.Packet` 在类型系统中保持严格区分（`LocalPacket != protocol.Packet`）。

### 示例五：实现世界隔离——仅构建单个成员不引入旁支成员实现

假设同一 umbrella 目录下有三个成员包：

~~~text
workspace/
├── core_types/     // 定义 pub trait Format 与 pub struct Item
├── app_a/          // 依赖 core_types
└── experimental/   // 依赖 core_types，但 app_a 未依赖 experimental
~~~

当开发者通过 `luna` 仅构建 `app_a` 时：
- `app_a` 的实现世界仅包含 `app_a` 自身及其合法传递依赖 `core_types`；
- 即使 `experimental` 中包含尚未编译通过的代码或实验性实现，也不会被拉入 `app_a` 的检查范围；
- 反之，如果 `app_a` 同时合法依赖了库 `plugin_x` 与 `plugin_y`，而两者在实现世界中存在冲突实现，那么即便 `app_a` 的源码中删掉了 `use plugin_y.*;`，冲突依然存在于已进入实现世界的依赖闭包中，编译器必须报 coherence 冲突而绝不静默放行。

## 与 Rust / Zig / C / C++ 的关键差异

| 对照工具 / 语言 | 相似点 | 与 Flurry 包与 Umbrella 模型的差异 |
|---|---|---|
| **Rust / Cargo workspace** | Cargo workspace 同样用于组织多个 package 并共享锁文件与工程级配置（参见 [Cargo workspace](https://doc.rust-lang.org/cargo/reference/workspaces.html)） | 两者都坚持以 package/crate 为访问与孤儿边界；Flurry 进一步将配置计算与编译统一在单二进制 `luna` 中，并由 comptime Flurry 编写 `package.fl` |
| **Zig 构建系统** | `build.zig` 以通用代码组织多模块依赖图与构建产物（参见 [Zig 构建系统](https://ziglang.org/learn/build-system/)） | Flurry 在构建图之外，明确以 `package` 定义名义类型归属、默认包内可见性边界与全局 trait coherence 世界 |
| **C / C++ 与 CMake** | CMake 可在同一工程下声明多个库与可执行目标及自定义构建步骤（参见 [C 头文件](https://gcc.gnu.org/onlinedocs/cpp/Header-Files.html)、[C++ 模块](https://eel.is/c++draft/module.import)、[CMake 自定义命令](https://cmake.org/cmake/help/latest/command/add_custom_command.html)） | C 翻译单元与 C++ 命名空间/模块不等同于 umbrella；CMake 目标间的构建链接关系本身不建立语言层的包内默认访问资格与孤儿归属规则 |

## 运行时实现设计引导

1. **Umbrella 零运行时实体**：工程成员关系与包边界在链接期与代码生成期消解为实际被引用的函数符号、数据段与链接依赖，运行时不存在代表 umbrella 或工程目录树的对象。
2. **身份保真与实例缓存**：符号修饰、链接去重与增量实例缓存必须同时锚定**原始声明身份**与**实际构建实例输入**：
   - 两个包同时再导出同一个静态常量或函数时，运行时共享同一份原始存储/符号，**绝不**因入口包不同而复制出两份独立的全局可变状态；
   - 两个不同包各自定义的同名同结构 `struct` 属于不同的名义类型，绝不能因为字段布局碰巧一致就在类型反射、动态接口或类型身份比较中合并为同一个语言类型。

## 编译器实现引导

`luna` 的构建层向编译管线交付确定性的构建上下文：包身份、选定根文件、源码文件集合、合法依赖表以及当前构建环境。编译与构建层的协作按以下五步组织：

1. **按选定目标精确裁剪依赖图**：从用户指定的构建目标出发收集所需成员包与前置准备任务，**绝不**先把 umbrella 中全部成员合并为一个大作用域再做过滤。
2. **原始身份与导入边分离存储**：每个原始声明永久记录其定义包与定义模块身份；跨包再导出和局部引入仅记录指向原始身份的导入边与访问证明。
3. **解耦可见性检查与 Coherence 归属检查**：可见性回答“能否通过路径引用它”，coherence 归属回答“当前包是否有权为它编写 `impl`”；两者独立判定，绝不能用“名字可见”冒充“拥有归属权”。
4. **保持生成定义的阶段一致性**：由构建脚本生成的源码纳入某包后，遵循与手写源码完全一致的包归属、线性可见性与整体 coherence 约束。
5. **精确消费依赖缓存**：以本次构建实例**实际读取**的配置键、依赖接口摘要与工具产物作为缓存失效依据，不把未触及的无关 umbrella 成员改动扩散到当前包。

### 复杂度与诊断分离规范

- **图遍历复杂度**：设已知合法依赖图包含 `P` 个包与 `E` 条依赖边，收集目标所需的可达依赖集合可在 **`O(P + E)`** 时间内完成；配置文件的 comptime 求值、版本解算、宏准备与源码语义检查单独计费。
- **精细化错误分类**：必须将以下四类错误分别精确诊断，**绝不能**全部笼统退化为模糊的“找不到包”：

| 错误情形 | 精确诊断方向 |
|---|---|
| 目标包未在配置中声明对某兄弟包的依赖 | 缺失包依赖（指出需要添加依赖的源包与目标包） |
| 依赖已声明，但尝试访问目标包内未标 `pub` 的项 | 可见性访问越权（指出目标声明仅在原包内或原模块私有） |
| 目标包内部或传递依赖间存在重叠 trait 实现 | 全局 coherence 实现冲突（指出冲突双方所在包与声明位置） |
| 磁盘存在多个候选根文件但未通过构建配置消歧，或试图用 `..` 越过包根 | 根文件选择错误 / 路径越过包根边界错误 |

### 可达依赖集合与构建实例构建伪代码

~~~text
build_instance_graph(selected_target, umbrella_config):
    visited = empty_set()
    queue   = [selected_target.root_package]
    while queue is not empty:
        pkg = queue.pop()
        if pkg in visited:
            continue
        visited.insert(pkg)
        resolve_root_file_and_source_roots(pkg, selected_target)
        for dep in pkg.explicit_dependencies(selected_target):
            assert_dependency_exists(pkg, dep)
            queue.push(dep)
    // 实现世界仅由 visited 闭包构成，绝不扫描无关 umbrella 成员
    return BuildInstance(packages = visited, target = selected_target)
~~~

该流程确保每个构建实例在进入前端解析之前，其包身份集合、根文件选择与依赖闭包都已完全确定且最小化。

### 典型工程布局与多目标配置模式

在实际多包工程中，一个 umbrella 仓库通常同时包含库包、命令行应用、共享测试夹具与工具包。以下目录与依赖边界对照表说明各类成员包的推荐组织方式：

~~~text
project_umbrella/
├── package.fl                 // umbrella 共享工程描述与成员清单
├── crates_or_pkgs/
│   ├── protocol/              // 纯库包：src/lib.fl，零平台依赖
│   ├── storage/               // 库包：src/lib.fl，显式依赖 protocol
│   ├── server/                // 可执行包：src/main.fl，显式依赖 protocol 与 storage
│   └── cli_tool/              // 可执行包：src/main.fl，仅显式依赖 protocol
~~~

在这种布局下：
1. 构建 `cli_tool` 目标时，`luna` 的可达依赖集合只包含 `{cli_tool, protocol}`，`storage` 与 `server` 完全不进入本次实现世界与编译队列；
2. `protocol` 定义的公开类型即便被 `storage` 通过 `pub use` 再导出给 `server`，其原始定义包仍为 `protocol`，`server` 中同时引用 `protocol.T` 与 `storage.T` 自动合并为同一名义类型；
3. `server` 无法仅凭同处 `project_umbrella` 就引用 `storage` 内部的默认包内辅助模块，也无法越过包根向 `project_umbrella` 做 `..` 父级定位；
4. 若 `storage` 内部为自己的 `open fn` 分散定义了多个实现分支，这些分支严格封闭在 `storage` 包内，不会因为 `server` 同属一个 umbrella 就被外部包扩展。

### 缓存与重新检查边界验收清单

- **修改无关旁支成员**：修改 `cli_tool` 的源码不得使 `storage` 或 `server` 的编译缓存失效；
- **修改共享配置中的无关字段**：若某构建目标未读取该字段，其构建实例缓存保持有效；
- **新增或删除成员间显式依赖**：立即触发受影响包的实现世界重算与全局 coherence 复检；
- **同包内同时存在 `src/main.fl` 与 `src/lib.fl`**：由本次选定目标明确指定哪一份作为当前构建实例的包根，磁盘上另一份未选中的候选文件不会隐式建立第二个 package。

### 跨目标配置隔离示意

同一个库包 `protocol` 可以同时服务 debug 测试目标与 release 生产目标：

~~~text
Target A (server-debug)   ──► BuildInstance(protocol, mode=debug)
Target B (cli-release)    ──► BuildInstance(protocol, mode=release)
~~~

两个构建实例共享同一份 `protocol` 源码与原始声明包身份，但各自独立求值其 `build` 上下文并缓存对应的生成代码，互不污染彼此的配置常量与优化产物。
