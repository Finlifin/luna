# 可见性

**语言：** [English](../../../../docs/code-organization/visibility.md) · 简体中文

## Intro

可见性（visibility）规定在多模块、多包协作的程序里，**哪些位置的代码有资格通过某个名称入口访问一份声明**。如果语言默认全部全局公开，模块边界很快就会被内部实现细节破坏；如果语言默认严格私有到单文件，同一包内高度内聚的各文件之间又不得不反复书写大量半公开注解或被迫把内部辅助函数标成对外公开的 `pub`。

Flurry 因此选择了清晰务实的**三档可见性体系**：无修饰声明**默认包内可见**，让同一包内的各文件与子模块无需繁琐注解即可顺畅协作，同时天然阻止实现细节泄漏到包外；需要对外承诺的公共 API 使用 `pub` 显式标记；需要严格收窄到单个模块及其子模块内部的不变量细节则使用 `private` 显式封装。

同时，Flurry 严格区分**“隐藏内部组织路径”**与**“隐藏声明本身”**：一个标记为 `pub` 的声明完全可以定义在 `private mod` 内部，再由外层门面模块通过显式 `pub use` 对外提供稳定入口；反之，一个本身不是 `pub` 的内部声明，无论经过多少层别名或 `pub use`，都绝不能被强行公开到包外。

## 语法

~~~text
visibility -> pub | private
visibility_definition -> visibility definition
use_statement -> visibility? use path
configuration -> .id expr
~~~

语法附着位置说明：

- **声明修饰（`visibility_definition`）**：`pub` 或 `private` 可置于 `fn`、`struct`、`enum`、`union`、`trait`、`const`、`typealias`、`effect`、`mod` 等静态声明之前；省略时即为默认包内可见。
- **导入入口修饰（`use_statement`）**：`pub use`、`private use` 或无修饰 `use` 决定新建立名称入口的可见范围。
- **文件与目录模块自身可见性**：通过目录扫描自动建立的文件模块与目录模块默认包内可见；若需修改该文件或目录模块自身的属性与可见性，通过该文件或 `mod.fl` 顶层的 `configuration` 提供（详见[源码与模块](modules-and-sources.md)）。

## 正式定义

### 三档访问范围

| 声明修饰形式 | 允许访问的精确范围（许可域） | 设计意图与典型场景 |
|---|---|---|
| **无可见性修饰（默认）** | 声明所属的整个 `package`（`Package(p)`） | 包内各文件、子模块自然协作；天然防止包内辅助实现意外暴露为外部 API |
| **`private`** | 声明词法所属模块及其全部后代子模块（`Descendants(m)`，包含 `m` 自身） | 封装结构体不变式、底层状态机或模块内部辅助逻辑，连同包兄弟模块也不可越界访问 |
| **`pub`** | 全局任意包（`All`），前提是使用者拥有到达该声明的**合法可达路径** | 声明为对外公共契约的候选实体（可通过包根或门面模块直接访问或显式再导出） |

需要明确三条容易混淆的语义界限：

1. **`private` 的宿主模块固定在词法定义处**：`private` 限定的“所属模块及其子模块”由原始声明的**词法定义模块 `m`** 永久决定。在 `m` 内部通过 `use` 把该声明引入子模块或别处，**绝不会**重新定义或扩大原声明的私有范围。
2. **包内可见不等于自动免路径短名**：默认包内可见仅仅授予“同包内任意模块均有权访问该声明”的许可资格，**并不意味着**包内每个文件都自动获得了它的短名。调用方仍需通过合法路径（如 `limits.default_limit()`）或显式 `use` 引入名称——**名称可达路径与访问许可资格是两个独立检查维度**。
3. **无修饰 `pub` 仍受路径可达性约束**：将定义在私有模块里的项标为 `pub`，表达的是“该声明本身允许被全局消费者使用”，但外部消费者依然必须通过一条全程合法的路径（例如经由外层 `pub use` 暴露的门面入口）才能触达它。

### 路径逐段权限检查与合法再导出通道

Flurry 将“直接走路径访问”与“经由再导出入口访问”两类权限检查规则精确区分：

1. **直接路径逐段放行原则**：当代码书写一条多段直接路径 `a.b.c.target` 时，路径上经过的**每一个中间入口**（`a`、`b`、`c`）以及最终目标 `target` 都必须允许当前访问者访问。即便 `target` 本身是 `pub`，也**绝不授予**外部访问者强行穿越中间 `private mod` 或默认包内可见模块的资格。
2. **再导出建立新的合法入口**：书写 `pub use backend.Packet;` 的模块必须自身有权走通来源路径 `backend.Packet`（即该 `use` 在导入点通过了完整的逐段权限检查）。一旦该公开入口合法建立，外部使用者后续直接通过新入口访问 `transport.Packet` 时，只需检查新入口自身的可见性与原始声明的许可，**不需要**也不必能够重走原来的隐藏路径 `backend.Packet`。

### 再导出的许可上限（三步独立判定）

再导出绝不能扩大原始声明自身的访问许可。具体而言：

- 若原始声明本身是 `pub`，即使它位于 `private mod` 或包内默认模块中，有权访问该路径的模块仍可通过显式 `pub use` 为其开辟新的全局公开入口；
- 若原始声明本身只有默认包内许可或 `private` 许可，则任何试图对其执行 `pub use` 的语句均被**静态拒绝**；
- 中间经由普通 `use` 建立的包内别名，如果它指向的原始声明是 `pub`，那么后续模块可以对该别名执行显式 `pub use`；但如果原始声明是非 `pub` 的，哪怕连续起十层别名，最终尝试 `pub use` 依然因为原始声明许可不足而被拒绝。

因此，编译器检查任何一次导入与消费者访问时，必须严格拆分以下**三步独立判定**：

| 判定步骤 | 检查问题 | 失败后果 |
|---|---|---|
| **1. 导入点来源路径检查** | 书写 `use` 的当前作用域是否有权访问所写 `source_path` 上的每一段？ | 导入语句处直接报路径越权 |
| **2. 新入口受众范围确定** | 新建立的名称入口（`pub use` / `use` / `private use`）面向哪类使用者可见？ | 决定谁能通过这个新入口引用该名字 |
| **3. 原始声明许可上限核验** | 该名字最终指向的**原始声明**是否允许向新入口所覆盖的范围交付？ | 若尝试 `pub use` 一个非 `pub` 原始声明，立即静态拒绝 |

### 多入口并存与权限隔离

同一个原始声明可以同时拥有多条不同的访问路径（例如一条私有内部路径和一条包根 `pub use` 公开路径）：

- **合法入口互不连坐**：某条路径对当前访问者不可见，绝不会撤销另一条已经合法建立的公开入口；
- **身份去重不洗白非法路径**：即使某个声明同时被一条合法路径和一条非法路径指向，名称解析中的原始身份去重也绝不能把一条未经授权的非法路径“洗白”为合法访问路径。

#### 三档可见性 × 四类访问者权限矩阵

下表直观呈现位于包 `P` 的模块 `P.a.b` 中的声明，面对四类典型访问者时的直接访问资格：

| 声明修饰符 | 本模块 `P.a.b` | 子模块 `P.a.b.sub` | 同包兄弟/父模块（如 `P.a`、`P.other`） | 依赖 `P` 的外部包 `Q` |
|---|---|---|---|---|
| **`private`** | 允许 | 允许 | **拒绝** | **拒绝** |
| **无修饰（默认包内）** | 允许 | 允许 | **允许** | **拒绝** |
| **`pub`**（经全程合法路径） | 允许 | 允许 | **允许** | **允许** |
| **`pub`**（直接穿越 `private mod` 或包内模块） | 视访问者能否进入中间模块而定 | 允许（若同属后代） | 若中间模块为 `private` 且非其后代则**拒绝** | **拒绝**（须改走外层合法 `pub use` 入口） |

#### 再导出组合合法性速查表

在允许访问来源路径的前提下，新建立的 `use` 入口与原始声明可见性的全部 9 种组合判定如下：

| 原始声明可见性 | `private use`（模块及后代） | 普通 `use`（包内） | `pub use`（全局公开） |
|---|---|---|---|
| **原始为 `private`** | **合法**（仍限于原声明 `Descendants(m)` 内有效） | **合法建立入口**，但消费时仍受原声明 `Descendants(m)` 限制（不可扩大原声明许可） | **静态拒绝**（试图扩大 `private` 声明许可） |
| **原始为默认包内** | **合法**（窄化新入口至本模块及后代） | **合法**（包内别名） | **静态拒绝**（试图扩大包内声明许可） |
| **原始为 `pub`** | **合法**（仅在本模块及后代提供短名） | **合法**（包内短名，后续仍可再被显式 `pub use`） | **合法**（对外提供显式公开入口，可绕开隐藏中间路径） |

## 常见示例

### 示例一：默认包内可见支持同包多模块自然协作

~~~flurry
use std.prelude.*;

mod limits {
    fn default_limit() -> u32 {
        64
    }
}

mod worker {
    fn run() {
        println("{}", limits.default_limit());
    }
}

fn main() {
    worker.run();
}
~~~

执行输出 `64`。`limits`、`default_limit`、`worker` 与 `run` 均未标注 `pub` 或 `private`，默认在当前包内互通，同时对包外完全隐藏，避免了“为了包内跨文件调用而被迫对外暴露 `pub` API”的工程痛点。

### 示例二：`private` 对所属模块及所有子模块可见，对兄弟模块不可见

~~~flurry
mod service {
    private fn secret_limit() -> u32 {
        8
    }

    mod worker {
        fn limit() -> u32 {
            secret_limit()
        }
    }

    fn limit() -> u32 {
        worker.limit()
    }
}
~~~

在 `service` 内部，子模块 `service.worker` 属于 `service` 的后代，因此可以通过词法父级合法调用 `secret_limit()`。而同包内的兄弟模块 `client` 尝试导入它时会被静态拒绝（以下为独立拒绝片段）：

~~~flurry
mod client {
    -- 非法示例：secret_limit 属于 service 私有，兄弟模块 client 无权访问
    use .service.secret_limit;
}
~~~

### 示例三：隐藏内部模块路径，通过 `pub use` 暴露稳定公开门面

库包 `transport` 的根文件 `src/lib.fl`：

~~~flurry
private mod backend {
    pub struct Packet {}

    pub fn protocol_version() -> u32 {
        1
    }
}

pub use backend.{Packet, protocol_version};
~~~

依赖 `transport` 的下游应用包 `src/main.fl`：

~~~flurry
use std.prelude.*;
use transport.{Packet, protocol_version};

fn main() {
    let packet = Packet {};
    println("{}", protocol_version());
}
~~~

运行输出 `1`。`transport` 的包根有权访问自身内部的 `private mod backend`，且 `Packet` 与 `protocol_version` 的原始声明都是 `pub`，因此 `pub use backend.{Packet, protocol_version};` 合法成立。如果下游包试图直接写 `use transport.backend.Packet;`，则会在中间段 `backend` 处被拒绝。

### 示例四：反例——叠加别名层数绝不能扩大原始声明许可

~~~flurry
mod backend {
    struct Scratch {}
}

use backend.Scratch as Workspace;
-- 非法示例：尽管通过本地别名 Workspace 中转，原始声明 backend.Scratch 仅有包内可见许可，
-- 绝不允许通过 pub use 暴露到包外
pub use Workspace as PublicWorkspace;
~~~

编译器在 `pub use Workspace as PublicWorkspace;` 处直接拒绝，并明确指出是原始声明 `backend.Scratch` 的包内许可阻止了本次公开再导出，与中间别名取了什么名字无关。

### 示例五：合法链式再导出——经过普通 `use` 别名再公开原本为 `pub` 的声明

对照示例四，当原始声明本身就是 `pub` 时，先在包内建立普通 `use` 别名再对其执行显式 `pub use` 是完全合法的：

~~~flurry
private mod engine {
    pub struct Frame {}
}

-- 包内便捷别名，原始声明 engine.Frame 为 pub
use engine.Frame as InternalFrame;

-- 合法：原始声明许可为 All（pub），公开出口合法
pub use InternalFrame as PublicFrame;
~~~

外部使用者通过 `PublicFrame` 访问到的依然是同一个原始名义类型 `engine.Frame`。

### 示例六：反例——`pub` 目标不授予穿越 `private` 中间模块的权限

~~~flurry
mod service {
    private mod vault {
        pub fn key_version() -> u32 {
            7
        }
    }

    -- service 自身可以访问直接子模块 vault，若在此写 pub use vault.key_version; 则外部可通过 service.key_version 访问
}

mod sibling {
    -- 非法示例：尽管 key_version 本身标记了 pub，
    -- 中间模块 vault 是 service 的 private 成员，sibling 无权穿越 .service.vault
    use .service.vault.key_version;
}
~~~

如果 `service` 希望向同包兄弟模块开放 `key_version` 但隐藏 `vault` 组织路径，应在 `service` 中写 `use vault.key_version;`（包内可见入口）或 `pub use vault.key_version;`（全局公开入口），随后 `sibling` 即可合法访问 `.service.key_version`。

### 示例七：反例——在子模块建立 `use` 绝不扩大 `private` 声明的原始许可

~~~flurry
mod parent {
    private fn inner_token() -> u32 {
        99
    }

    mod child {
        -- child 位于 parent 内部，可以合法引用 inner_token
        use .inner_token as exposed_token;
    }
}

mod outsider {
    -- 非法示例：即便 child 的普通 use 入口对包内可见，
    -- check_binding_access 仍强制校验原始声明 parent.inner_token 的 Descendants(parent) 许可，
    -- outsider 不在 parent 的后代范围内，因此静态拒绝
    use .parent.child.exposed_token;
}
~~~

这清楚体现了“新入口受众范围”与“原始声明许可域”双重校验的必要性：二者必须同时满足，访问才合法。

## 与 Rust / Zig / C / C++ 的关键差异

| 对照语言 | 默认范围与模块隐私模型差异 |
|---|---|
| **Rust** | 默认严格私有到当前模块及后代，跨模块包内协作需显式标注 `pub(crate)`（参见 [Rust 可见性与再导出](https://doc.rust-lang.org/reference/visibility-and-privacy.html)）。Flurry 将**包内可见设为默认**，用 `private` 收窄到模块及后代，同时两者都支持通过 `pub use` 暴露隐藏模块内的 `pub` 项 |
| **Zig** | 使用 `pub` 控制跨文件容器成员访问（参见 [Zig 容器与导入](https://ziglang.org/documentation/master/#import)）；Flurry 在私有与全局公开之间额外提供**默认包内可见**层级 |
| **C / C++** | C 的文件级 `static` 控制翻译单元内部链接（[C11 §6.2.2](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)），C++ 的类 `private` 控制类型成员访问（[C++ 成员访问](https://eel.is/c++draft/class.access)），C++20 模块 `export` 控制模块接口导出（[C++ 模块导出](https://eel.is/c++draft/module.interface)）；三者均不等同于 Flurry 以 package 为默认协作边界、以模块树后代为 `private` 边界的三档统一可见性模型 |

## 运行时实现设计引导

1. **纯编译期检查、零运行时访问令牌**：可见性检查完全在静态前端阶段完成，函数调用与数据访问不附带任何运行时访问权限检查或令牌参数。
2. **链接器符号可见性不替代语言规则**：后端生成的目标文件符号可见性（如 ELF `hidden` / `default`）仅服务于链接优化与动态库导出，**绝不能**替代前端语言可见性检查——优化器可能内联或消除某个 `pub` 辅助函数，调试构建也可能保留某个 `private` 函数的符号，但这些后端行为绝不改变源码层面的访问资格。
3. **多入口共享同一运行时实体**：无论外部通过包根再导出入口还是内部直接路径触达同一个类型或函数，运行时始终对应同一份语义实体，绝不能为了隐藏原始模块路径而复制静态存储或捏造两份不同的名义类型描述符。

## 编译器实现引导

### 许可域表示与 `O(1)` 祖先判定

编译器应将每个**访问者（User / Importer）**表示为 `(package_id, lexical_module_id)`，并将每个声明或绑定入口的**许可域（Audience）**建模为精确的三元代数数据类型：

| 许可域变体 | 语义含义 | 包含判定算法 |
|---|---|---|
| `All` | `pub` 全局可访问 | 恒为真（仍须配合路径逐段检查） |
| `Package(p)` | 默认包内可访问 | `user.package_id == p` |
| `Descendants(m)` | `private` 所属模块及所有子模块（含 `m` 自身） | 利用模块树 DFS 进出时间戳区间 `[enter(m), exit(m)]` 实现 **`O(1)` 祖先判定**（或沿父链上溯） |

### 导入检查与访问校验核心伪代码

每个名称绑定入口需保存四个要素：所属作用域、入口许可域 `audience`、原始声明身份 `origin` 以及导入点来源路径已通过校验的证明 `source_proof`：

~~~text
check_import(importer, source_path, requested_visibility):
    source = resolve_and_check_every_step(importer, source_path)
    if requested_visibility is Public:
        require source.original_declaration.visibility is Public
    return Binding(
        origin = source.origin,
        audience = requested_visibility.domain(importer),
        source_proof = source.access_proof
    )

check_binding_access(user, binding):
    require user in binding.audience
    require user in binding.origin.declaration_audience
~~~

实现中必须守住以下四条关键不变量：

1. **消费再导出不重验隐藏旧路径**：消费者使用 `pub use` 建立的新入口时，只校验新入口路径上的每一段与 `binding.origin.declaration_audience`，**绝不**把 `source_proof` 里原本隐藏的中间模块路径（如 `backend`）重新强加给外部消费者；
2. **建立绑定必须逐段验权**：反之，在 `check_import` 创建新绑定时，绝不能仅凭查到了最终 `origin` 身份就跳过 `source_path` 中每一段的权限校验；
3. **缓存键必须包含访问者或可复用许可域证明**：缓存可见性查询结果时，绝不能只以 `(container, name)` 为键——同包内部某次访问返回 `true`，绝不能让后续外部包的访问复用同一个 `true`；
4. **可操作的精确诊断**：权限失败时必须明确区分两类根因——是“直接路径上的哪一个具体中间模块或目标入口阻挡了访问”，还是“`pub use` 试图越权扩大哪一个非 `pub` 原始声明的许可范围”。

### 多段路径与再导出访问追踪对比

为了在实现中杜绝“把隐藏旧路径错算给消费者”或“漏检原始声明许可”这两类对称缺陷，下表对比两条典型访问路径的精确校验序列：

| 访问方式 | 校验步骤 | 结果 |
|---|---|---|
| 外部包 `app` 访问 `transport.backend.Packet` | 1. 检 `transport`（包依赖：通过）<br>2. 检 `backend`（`Descendants(transport)`：外部包失败） | **拒绝**（阻挡段：`backend`） |
| 外部包 `app` 访问 `transport.Packet`（由 `transport` 的 `pub use backend.Packet;` 建立） | 1. 检 `transport`（包依赖：通过）<br>2. 检入口 `transport.Packet` 的 `audience = All`（通过）<br>3. 检原始声明 `backend.Packet` 的 `declaration_audience = All`（通过） | **允许**（不重验隐藏段 `backend`） |
| 外部包 `app` 在包内看到某模块 `pub use backend.Scratch;`（原 `Scratch` 为包内可见） | 在提供包 `transport` 编译 `check_import` 时即检测 `requested_visibility == Public` 且 `origin.visibility != Public` | **在提供包即刻静态拒绝** |

### 增量编译中的可见性失效规则

当开发者在某模块中修改一个声明或 `use` 语句的可见性修饰（例如将 `pub` 收窄为默认包内可见，或将默认包内可见收窄为 `private`）时：
- 所有直接以该声明为目标或经由该模块作为路径中间段的绑定缓存必须失效；
- 任何原先合法的 `pub use` 若其原始声明从 `pub` 降级为包内可见，必须在提供包重新检查时立刻报错；
- 仅修改函数体内部语句而不改变模块树结构与任何声明/导入可见性修饰时，跨模块可见性证明缓存完全可复用。

### 结构体、枚举与 Trait 成员的可见性一致性原则

虽然本篇聚焦模块与声明的访问控制，但相同的三档可见性模型也贯穿所有复合声明容器内部：

| 容器内部项 | 无修饰（默认） | `private` | `pub` |
|---|---|---|---|
| **模块内顶层声明** | 所属包内可见 | 所属模块及其子模块可见 | 全局可见（经合法可达路径） |
| **文件/目录模块自身** | 默认包内可见（自动建立） | 经文件/目录 `mod.fl` 的 `configuration` 收窄 | 经 `configuration` 或 `pub mod` 公开 |
| **内联模块 `mod m { ... }`** | 所属包内可见 | `private mod m`：仅外层模块及 `m` 自身后代可见 | `pub mod m`：对外开放路径段 |
| **嵌套静态类型（如 `struct Outer { struct Inner {} }`）** | 所属包内可见 | 仅 `Outer` 及内部后代可见 | 全局可见（须 `Outer` 路径可达或经 `pub use` 暴露） |

### 工程实践模式：最小公开表面积设计

借助 Flurry 的默认包内可见性与显式 `pub use` 门面机制，大型库包推荐采用以下三层封装模式：

1. **内部实现模块保持默认或 `private`**：将底层算法、缓冲池、平台适配与内部协议结构体放在默认包内模块或 `private mod` 中，包内测试与同包其他模块可以自由调用与白盒验证，同时彻底隔绝外部包依赖内部目录布局；
2. **稳定公开声明精确标 `pub`**：仅将真正准备长期维护的数据类型、trait 与函数标为 `pub`，并在包根 `src/lib.fl` 或专门的门面模块中用显式 `pub use` 清单统一对外导出；
3. **跨包重构零破坏**：未来重构内部文件拆分、合并子目录或重命名内部辅助模块时，只要包根的显式 `pub use` 清单保持指向兼容的 `pub` 声明，所有下游依赖包无需改动一行导入代码。

### 回归验收要点

实现可见性检查器时，必须通过以下六项边界测试：
1. 默认声明在同包跨文件/跨子模块可自由访问，在外部依赖包中被静态拒绝；
2. `private` 声明在定义模块及其任意深度子模块中合法访问，在同包兄弟模块与父模块中被拒绝；
3. `pub` 声明置于 `private mod` 中时，直接穿越该 `private mod` 的路径被拒绝，而经包根显式 `pub use` 暴露的入口可被外部包正常访问；
4. 对默认包内或 `private` 声明无论叠加多少层普通 `use ... as ...` 别名，最终 `pub use` 均在提供包被静态拒绝；
5. 同一声明同时存在一条非法路径与一条合法公开路径时，访问合法路径必须成功，而访问非法路径仍被拒绝（身份去重绝不洗白非法路径）；
6. 同一查询在同包内访问者与外部包访问者之间绝不共享未带访问者权限证明的缓存结果。

### 可见性校验与名称解析的阶段接口示意

为了保持编译器各层职责清晰，名称解析与可见性检查通过带证据的绑定结构衔接：

~~~text
1. 路径段投影（resolve_and_check_every_step）：
   输入：(visitor, container, segment_name)
   输出：ResolvedStep(binding, access_proof) | AccessDenied(blocked_segment, required_audience)

2. 再导出登记（check_import）：
   校验所有路径段均返回 ResolvedStep
   若 requested_visibility == Public：
       校验 origin.declaration_audience == All（否则报权限扩大错误）
   保存 Binding(origin, audience, source_proof)

3. 下游消费（check_binding_access）：
   仅核验 visitor in binding.audience 且 visitor in origin.declaration_audience
   不再回溯重验 source_proof 中隐藏的内部路径段
~~~

通过这种显式证据传递，编译器既能给出精准的报错路径段定位，又能保证跨包增量查询的高命中率与零权限泄漏。
