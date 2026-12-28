# 源码与模块

**语言：** [English](../../../../docs/code-organization/modules-and-sources.md) · 简体中文

## Intro

在 Flurry 中，文件系统目录结构直接映射为包的静态模块树：把一个普通 `.fl` 文件放进选定的源码根目录，它就自动成为对应位置上的一个模块，无需在父文件中手动重复书写一长串外部模块声明。目录同样自然承载模块层次，即使目录内没有专门的入口文件也可以直接容纳子模块。

这种“**目录扫描自动建树 + `mod.fl` 组织目录主体 + 内联 `mod` 局部切分**”的设计，既消除了维护双份文件列表的样板负担，又通过严格的静态重名冲突检查防止不同来源的同名模块悄然覆盖或隐式合并。

## 语法

~~~text
module_def -> mod id { (configuration | definition | statement)* }
filescope -> (configuration | definition | statement)*
configuration -> .id expr
~~~

语法与作用域关系说明：

- **文件作用域（`filescope`）**：每个被纳入源码集合的 `.fl` 文件，其顶层内容共同构成其所属文件模块（或目录 `mod.fl` / 包根）的主体。
- **模块配置（`configuration`）**：形如 `.key expr` 的模块级配置项位于文件或内联 `mod` 主体中，为当前模块本身提供属性元数据；具体属性键与校验规则沿用[属性系统](../comptime/attribute.md)，可见性修饰沿用[可见性](visibility.md)。

## 正式定义

### 源码集合与角色隔离

编译器在构建单个包实例时，按以下规则确定参与编译的源码集合：

1. **默认递归扫描 `src/`**：默认情况下递归扫描包的 `src/` 根目录。凡被纳入本次源码集合的 `.fl` 文件，都会作为完整的 Flurry 源码参与解析与检查——**任何已纳入源码集合的文件中的语法错误，绝不能因为“当前没有其他文件引用它”而被静默忽略**。
2. **工程特殊文件的角色隔离**：`package.fl`（包描述配置）、`scripts/`（工程与宏准备脚本）以及构建任务显式注册的生成源码均按各自的工程角色单独调度处理，**绝不**自动混入 `src/` 的运行时模块树。若包需要额外的源码根目录，必须由构建输入显式纳入。
3. **快照边界（禁止无界追随）**：一次源码目录枚举必须基于确定的文件系统快照与已交付的生成产物集合，**绝不能**在扫描过程中无界地追随仍在运行的生成任务不断写出的新文件。
4. **发现不等于求值或实例化**：将一个文件纳入源码集合并完成模块建树与静态语法/声明登记，**并不意味着**立即执行其中所有的 `comptime` 主体、单态化所有参数化泛型定义或运行其中的全部 `test` 块——这些构造各自遵循其按需检查与触发规则。

### 文件、目录与内联 `mod` 到模块树的映射规则

| 源码来源 | 建立的模块槽位或主体归属 | 关键约束与注意事项 |
|---|---|---|
| **选定的 `src/main.fl` 或 `src/lib.fl`** | 附着为**包根主体** | 不建立名为 `main` 或 `lib` 的子模块；根文件身份由构建输入确定，而非见到任意子目录下的 `main.fl` 都当作包根 |
| **普通文件 `name.fl`** | 在当前父模块下建立名为 `name` 的**文件模块** | 文件名主干（stem）必须构成合法模块标识符 |
| **普通目录 `name/`** | 在当前父模块下建立名为 `name` 的**目录模块** | 目录**无需**包含 `mod.fl` 也能合法存在，直接容纳下级文件与子目录 |
| **目录入口 `name/mod.fl`** | 附着为目录模块 `name` **自身的主体** | **不**额外增加名为 `mod` 的子模块；也不与所在目录 `name/` 构成重名冲突 |
| **内联声明 `mod name { ... }`** | 在所在静态容器下建立名为 `name` 的**内联模块** | 参与与同级自动文件/目录模块完全相同的槽位唯一性检查 |

#### 槽位冲突与合法共存矩阵

为了消除任何歧义，规范明确区分“不同父容器下的合法同名”与“同一父容器下的非法重名”：

| 组合情形 | 判定结果 | 原因说明 |
|---|---|---|
| `a/util.fl` 与 `b/util.fl` | **合法** | 所属父模块不同（`a` vs `b`），模块冲突按 `(所属容器, 名称)` 二元组共同判定 |
| `codec/` 目录内含 `codec/mod.fl` 与 `codec/text.fl` | **合法** | `mod.fl` 是 `codec` 目录模块自身的主体，不是争夺 `codec` 名字的第二个定义 |
| 同级同时存在 `foo.fl` 与 `foo/` 目录 | **静态拒绝** | 禁止隐式合并两个模块主体，必须统一为单文件或目录 + `mod.fl` 形式 |
| `foo/mod.fl` 中声明 `mod bar {}` 且同级存在 `foo/bar.fl`（或 `foo/bar/`） | **静态拒绝** | 内联 `mod` 与同级自动发现的文件/目录模块竞争同一槽位，绝不能按扫描先后顺序任意取舍 |

### 模块自身的可见性与属性配置

1. **自动模块的默认可见性**：通过目录扫描自动建立的文件模块与目录模块，默认享有**包内可见**权限（与未加修饰的普通声明保持一致）。
2. **模块级 `configuration` 附着规则**：
   - 写在普通文件 `name.fl` 顶层的 `configuration` 附着到 `name` 文件模块自身；
   - 写在目录入口 `name/mod.fl` 顶层的 `configuration` 附着到 `name` 目录模块自身；
   - 如果需要为一个原本没有入口文件的纯目录配置模块级属性（例如修改该目录模块自身的可见性或平台属性），只需在该目录下添加 `mod.fl` 并在其中书写对应 `configuration` 即可。
3. **成员修饰与模块修饰严格分离**：`configuration` 的键和值受对应属性契约严格检查。模块内部成员自己的 `pub` / `private` 修饰**仅作用于该成员本身**，绝不能代替或反推整个模块自身的访问范围。

### 模块作为类型容器的语义定位

在 Flurry 的统一类型与名称模型中，`mod` 本质上是一种**专门用于组织静态声明的类型容器**，但它没有构造运行时值实例的方法（无法像 `struct` 那样构造一个 `mod` 的值对象）。

凡满足无子句（无泛型/值参数）限制的静态容器——包括 `mod`、`struct`、`enum`、`union`——以及它们之间的词法嵌套包含关系，共同构成静态名称解析与前导点 `.` 相对定位的起点树。需要强调的是：**带有 `where` 子句的参数化定义的归一化（normalization）与实例化（instantiation）属于类型与 comptime 阶段的工作，绝不会被文件系统目录发现替代或提前摊平。**

下表比较了四类常见源码实体在目录发现阶段的角色与行为边界：

| 文件/目录形态 | 是否纳入 `src/` 运行时模块树 | 解析与检查时机 | 关键禁止行为 |
|---|---|---|---|
| `src/` 下的普通 `.fl` 文件与子目录 | **是**（按选定源码根递归纳入） | 源码发现后统一解析语法并登记声明 | 绝不因未被其他文件引用而跳过语法错误检查 |
| `package.fl` | **否**（包描述配置角色） | 构建层配置求值阶段（宿主 `comptime`） | 不作为包内运行时模块 `package` 注入 `src/` |
| `scripts/` 下的脚本文件 | **否**（独立任务或前置宏/生成脚本角色） | 仅在被目标依赖或显式调用时编译执行 | 目录扫描发现脚本绝不自动执行它 |
| 构建任务注册的生成源码 | **是**（仅经显式注册并成功交付后纳入指定目标模块路径） | 生成任务成功交付后进入前端源码集合 | 扫描过程绝不无界追随动态写出的未注册文件 |

### 合法模块标识符与文件命名约束

因为普通文件 `name.fl` 的主干名与目录 `name/` 的目录名会直接成为模块树中的名称槽位，文件系统映射还须遵守以下命名边界：

1. **合法标识符要求**：自动映射的模块名必须符合 Flurry 标识符词法规则；无法构成合法标识符的文件或目录名不能作为普通自动模块槽位被静默改写；
2. **大小写敏感与跨平台一致性**：语言名称解析严格区分大小写；在大小写不敏感的文件系统上，同一目录中不应依赖仅靠大小写区分的不同文件或目录来表达两个独立模块；
3. **空目录与无入口目录**：不含 `mod.fl` 的目录模块只要包含子模块即可合法存在；若需为该目录自身附加模块级 `configuration`（例如改变模块可见性或目标属性），只需在该目录下放置 `mod.fl` 并在顶层写入 `.attr expr`。

## 常见示例

### 示例一：纯目录模块无需空的入口文件

目录结构：

~~~text
src/
├── main.fl
└── utility/
    └── checksum.fl
~~~

`src/utility/checksum.fl`：

~~~flurry
fn pair_sum(first: u32, second: u32) -> u32 {
    first + second
}
~~~

`src/main.fl`：

~~~flurry
use std.prelude.*;
use utility.checksum.pair_sum;

fn main() {
    println("{}", pair_sum(10, 20));
}
~~~

执行输出 `30`。即便 `src/utility/` 下没有 `mod.fl`，目录模块 `utility` 与子文件模块 `utility.checksum` 依然自动成立并默认在包内可见。

### 示例二：使用 `mod.fl` 为目录提供聚合门面与受控再导出

目录结构：

~~~text
src/
├── lib.fl
└── codec/
    ├── mod.fl
    └── text.fl
~~~

`src/codec/text.fl`：

~~~flurry
pub fn format_version() -> u32 {
    3
}
~~~

`src/codec/mod.fl`：

~~~flurry
pub use text.format_version;
~~~

`src/lib.fl`：

~~~flurry
pub use codec.format_version;
~~~

下游使用者只需写 `use my_pkg.format_version;` 即可从库包根访问该函数；内部目录 `codec` 与子文件 `text` 保持默认包内可见，无需对外公开。每一层显式 `pub use` 都精确指向同一个原始函数实体。

### 示例三：内联模块用于文件内局部命名空间切分

~~~flurry
mod constants {
    const HEADER_SIZE: u32 = 8;
}

fn header_size() -> u32 {
    constants.HEADER_SIZE
}
~~~

`constants` 直接写在所属文件中，适合将小型常量组、私有辅助数据结构或测试夹具局部隔离。若在同一目录下又新增一个同级文件 `constants.fl`，编译器会立即报静态模块槽位重名错误，绝不会依赖操作系统目录遍历顺序来挑选其中一个。

### 示例四：反例——同级文件与目录冲突及子目录 `main.fl` 不成为新包根

~~~text
// 反例 1：同一目录下同时存在 network.fl 与 network/
src/
├── main.fl
├── network.fl          // 静态冲突：与同级 network/ 争夺槽位 network
└── network/
    └── tcp.fl

// 反例 2：子目录中的 main.fl 是普通文件模块 sub.main，而非第二个包根
src/
├── lib.fl              // 本次构建选定的唯一包根
└── sub/
    └── main.fl         // 映射为模块 sub.main，不创建新 package
~~~

在反例 1 中，必须把 `network.fl` 的内容迁入 `network/mod.fl` 才能消除槽位冲突；在反例 2 中，`sub/main.fl` 按普通文件规则映射为模块 `sub.main`，不会干扰当前包的唯一包根身份。

### 示例五：反例——未被引用的文件语法错误不可被静默忽略

假设 `src/` 目录下存在一个尚未被 `main.fl` 任何语句引用的文件 `src/unused_draft.fl`：

~~~text
src/
├── main.fl
└── unused_draft.fl     // 包含语法错误（例如缺失右花括号）
~~~

即使 `main.fl` 从未书写 `use unused_draft;` 或引用其中任何符号，由于 `unused_draft.fl` 位于选定的 `src/` 源码根下并被纳入当前源码集合，前端解析阶段**必须**对其执行语法解析并报告精确的文件路径与行号错误，绝不能因为“没人用到它”就放过损坏的源码。

### 示例六：不同父目录下的同名文件合法共存

~~~text
src/
├── main.fl
├── v1/
│   └── parser.fl       // 完整模块路径：v1.parser
└── v2/
    └── parser.fl       // 完整模块路径：v2.parser
~~~

`v1/parser.fl` 与 `v2/parser.fl` 虽然文件主干名都是 `parser`，但分别归属不同的父模块容器 `v1` 与 `v2`，因此绝不构成槽位冲突；调用方可通过 `v1.parser` 与 `v2.parser` 清晰区分两者，或在局部使用 `use v1.parser as parser_v1;` 建立无歧义别名。

### 示例七：为纯目录模块补充 `mod.fl` 附着模块级配置

当 `src/internal/` 原本只是一个存放子文件的纯目录（默认包内可见），但开发者需要为整个 `internal` 目录模块附着模块级 `configuration` 属性时，只需添加 `src/internal/mod.fl`：

~~~text
src/
├── lib.fl
└── internal/
    ├── mod.fl          // 顶层 configuration 附着到 internal 目录模块自身
    └── helper.fl       // 仍映射为 internal.helper，不受影响
~~~

添加 `internal/mod.fl` 不会创建名为 `internal.mod` 的子模块，也不与 `internal/` 目录自身发生冲突。

## 与 Rust / Zig / C / C++ 的关键差异

| 对照语言 | 模块发现与合并模型差异 |
|---|---|
| **Rust** | 外部文件模块需要父模块显式书写 `mod foo;` 声明，并按其文件搜索规则定位；Flurry 在选定的源码根目录中**自动扫描发现**文件与目录，并对同级 `name.fl` / `name/` 或内联 `mod` 冲突直接静态拒绝。参见 [Rust 模块](https://doc.rust-lang.org/reference/items/modules.html) |
| **Zig** | 通过显式 `@import("file.zig")` 在需要处取得文件容器结构体；Flurry 先由源码扫描建立整棵静态模块树，再由 `use` 建立名称绑定。参见 [Zig `@import`](https://ziglang.org/documentation/master/#import) |
| **C / C++** | C 的 `#include` 将头文件源文本直接展开到每个翻译单元，C++ 的 `namespace` 允许在多处文件间自由重新打开并合并成员；Flurry 的文件模块既不做源文本包含，也禁止因名字相同而隐式合并两个模块主体。参见 [C 头文件](https://gcc.gnu.org/onlinedocs/cpp/Header-Files.html)、[C++ `namespace`](https://eel.is/c++draft/namespace.def) |

## 运行时实现设计引导

1. **模块树零运行时容器对象**：目录模块、文件模块与内联 `mod` 纯粹是静态编译期命名与封装容器，运行时不分配代表模块的对象或哈希表；对模块内函数与静态数据的访问直接按各自目标实体的运行时 ABI 生成代码。
2. **文件声明唯一性（防重复执行）**：同一个源码文件无论经由多少条 `use` 或 `pub use` 路径被引用，在语义与运行时层面都严格对应**唯一一份**声明集合。实现上绝不能把每次 `use` 做成重新加载或重新执行文件，否则会导致静态存储被重复分配或 `comptime` 块被意外执行多次。

## 编译器实现引导

### 确定性建树算法

前端目录发现接收三项输入：本次构建选定的包根路径、显式源码根集合以及已完成交付的生成源码清单。实现必须遵循**“快照 → 角色分类 → 槽位预留 → 冲突拦截 → 解析附着 → 递归下钻”**的严格流程：

~~~text
discover(directory, owner):
    entries = snapshot_entries(directory)
    for directory_entry in entries:
        reserve(owner, directory_entry.name, directory_module)
    for source_file in entries:
        if source_file is selected_package_root:
            attach_body(owner, source_file)
        else if source_file is mod.fl:
            attach_body(owner, source_file)
        else:
            reserve(owner, source_file.stem, file_module)
    reject_conflicting_reservations()
    attach_and_parse_bodies()
    recurse_into_registered_directories()
~~~

关键实现约束如下：
- **根文件识别来源唯一**：包根文件由构建输入显式指明，绝不能在任意子目录里看到 `main.fl` 或 `lib.fl` 就误判为新的包根；
- **统一槽位冲突检查**：解析阶段遇到内联 `mod name { ... }` 时，复用上述同一张槽位预留表进行冲突检测；
- **语法错误不静默吞没**：已纳入源码集合的任何文件发生词法或语法错误时，必须保留精确源位置并使本次源码集合检查失败；
- **时间复杂度与身份稳定性**：采用名称哈希索引时，对 `F` 个文件与 `D` 个目录的槽位登记期望复杂度为 **`O(F + D)`**（磁盘 I/O 与语法解析单独计费）。模块身份由 `(包身份, 模块相对路径/父子关系)` 确定，**绝不能**用操作系统不稳定的目录枚举顺序编号作为语义身份。

### 增量发现与失效规则

在增量编译架构中，目录发现的缓存依赖必须覆盖以下三类输入：

1. **目录成员列表快照**：记录每个被扫描目录下的子文件与子目录名集合——新增、删除或重命名任意 `.fl` 文件或目录，都可能改变模块树结构或触发/解除重名冲突；如果只缓存“已读过的文件内容”，就会漏掉新增文件冲突或删除文件导致的失效；
2. **特殊文件角色依赖**：显式追踪包根文件（`main.fl` / `lib.fl`）与每个目录中 `mod.fl` 的存在性与角色绑定；
3. **生成源码交付门禁**：当某个前置生成任务失败时，绝不能复用上次构建遗留在磁盘上的同名旧文件冒充本次生成成功；源码发现层消费的生成源码列表必须严格对应本次已成功验证并交付的构建产物。

#### 目录变更与增量缓存失效矩阵

| 文件系统或构建事件 | 受影响的缓存项 | 必须执行的增量重算动作 |
|---|---|---|
| 在目录 `d/` 新增 `foo.fl` | `d/` 目录快照与槽位表 | 重新登记 `d/` 槽位，检查是否与既有 `d/foo/` 或 `d/mod.fl` 中的内联 `mod foo` 冲突 |
| 在目录 `d/` 新增 `mod.fl` | `d` 目录模块主体与属性表 | 将 `mod.fl` 附着为 `d` 的模块主体，重新求值附着到 `d` 的 `configuration` |
| 删除 `d/bar.fl` | `d/` 目录快照与下游 `use d.bar` 边 | 移除槽位 `d.bar`，使依赖该模块的解析查询全部失效并报缺失诊断 |
| 修改普通文件内部函数体（未增删内联 `mod`） | 仅该文件自身主体 IR | 模块树结构哈希不变，无需重建同级其他文件模块与目录结构 |
| 前置生成源码任务失败 | 该目标的生成输入集合 | 立即标记源码集合构建失败，绝不回退读取磁盘上残留的旧生成文件 |

#### 模块建树诊断对照表

| 冲突/失败类型 | 诊断必须报告的精确信息 |
|---|---|
| `foo.fl` 与 `foo/` 同级冲突 | 同时指出冲突的文件路径、目录路径与共同父模块容器 |
| 内联 `mod foo` 与同级自动文件/目录 `foo` 冲突 | 同时指出内联 `mod` 的源码 span 与冲突的磁盘路径 |
| 同一目录中存在语法损坏的未引用 `.fl` 文件 | 报告该文件的完整源码位置与具体语法错误 |
| 配置指定的源码根或包根文件缺失 | 报告构建配置中声明的缺失路径，而非含糊地报告空包 |

### 多层目录、内联模块与类型容器联合映射示例

为了完整展示文件系统扫描、目录 `mod.fl`、内联 `mod` 以及无子句 `struct` 容器如何在同一棵静态包含树中共存，考察如下工程目录：

~~~text
src/
├── lib.fl
└── wire/
    ├── mod.fl
    ├── header.fl
    └── codec/
        └── v1.fl
~~~

各文件内容如下：

`src/wire/header.fl`：

~~~flurry
pub struct Header {
    magic: u32,
}
~~~

`src/wire/codec/v1.fl`：

~~~flurry
use ..header.Header;

pub fn make_header() -> Header {
    Header { magic: 1u32 }
}
~~~

`src/wire/mod.fl`：

~~~flurry
mod constants {
    const MAGIC_V1: u32 = 1u32;
}

pub use header.Header;
pub use codec.v1.make_header;
~~~

`src/lib.fl`：

~~~flurry
pub use wire.{Header, make_header};
~~~

对应的静态模块树结构如下：

~~~text
<package root> (body: src/lib.fl)
└── wire (directory module, body: src/wire/mod.fl)
    ├── constants (inline module, declared in src/wire/mod.fl)
    ├── header (file module, body: src/wire/header.fl)
    └── codec (directory module, no mod.fl)
        └── v1 (file module, body: src/wire/codec/v1.fl)
~~~

请留意其中四个关键边界点：
1. `wire/codec/` 没有 `mod.fl`，但仍合法构成目录模块 `wire.codec`；
2. 在 `wire/codec/v1.fl` 中，`.` 指向父模块 `wire.codec`，`..` 指向祖父模块 `wire`，因此 `use ..header.Header;` 精确命中 `wire.header.Header`；
3. `wire/mod.fl` 中的内联 `mod constants` 占用 `wire` 下的 `constants` 槽位——如果此时在磁盘上再新建 `src/wire/constants.fl` 或 `src/wire/constants/`，建树阶段立即报槽位冲突；
4. `src/lib.fl` 直接作为包根主体，绝不创建 `lib.wire` 路径。

### 实现阶段回归验收清单

- **目录遍历顺序无关性**：无论底层文件系统按字母序、inode 序还是逆序返回目录项，建树后的模块树、冲突诊断与符号身份必须逐字节一致；
- **非 `.fl` 文件隔离**：源码目录中的说明文档或资源文件不按 `.fl` 模块解析；纳入源码集合的所有 `.fl` 文件必须全部完成语法检查；
- **参数化容器不参与目录自动展开**：带 `where` 子句的泛型结构体或类型函数必须交由 normalization 与 instantiation 管线处理，文件发现只构建静态容器树。
