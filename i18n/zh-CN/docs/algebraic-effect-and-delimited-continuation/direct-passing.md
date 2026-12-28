# 安装时求值与直接传值

**语言：** [English](../../../../docs/algebraic-effect-and-delimited-continuation/direct-passing.md) · 简体中文

## Intro

在大型软件系统中，一条深层调用链上的数十个函数往往需要读取同一组运行时配置（例如最大并发数、超时阈值、渲染画布宽高、日志级别或区域设置），但每个具体函数实际上只用到其中的一两项。若使用普通显式参数，每一层中间函数都必须机械地转发一个庞大的配置结构体；若使用普通代数效应，每次读取都要经由 handler 入口调用并重新执行提供分支，既产生不必要的重复求值，也让调用者难以确保某份配置在整个作用域内保持一致。

Flurry 通过带 `^attrs.effects.direct_passing` 属性的无参数效应操作解决这一问题。Direct passing 结合了**效应行的按需声明**与**普通传值的零调用开销**：在安装 handler 时，提供值的分支在外部环境中**一次性求值**，求得的结果存入本次安装的专属槽位；之后主体及其整条调用链中的任意次请求都直接读取或按隐式参数接收该值，绝不重复执行提供分支。与此同时，任意内层作用域依然可以通过安装新的 handler 单独覆盖其中某一项配置，无需复制或重建整张配置表。

## 语法

~~~text
direct_passing_effect -> ^attrs.effects.direct_passing effect id() -> expr
effect_variant -> attribute* async? inline? id(parameter*) (-> result)?
effect_enum -> effect enum id clauses? { effect_variant* }
effect_type -> #expr expr
~~~

书写与声明约束如下：

- **独立声明与操作组声明**：无主体的独立声明以分号 `;` 结束；`effect enum` 内部的各项操作以逗号 `,` 分隔。`^attrs.effects.direct_passing` 既可以标注在独立 `effect` 声明上，也可以精确标注在 `effect enum` 内的单个或多个变体上（同一操作组内允许部分变体为 direct passing、其余变体为普通效应）。
- **严格禁止参数（含 `catch` 参数）**：被 `^attrs.effects.direct_passing` 标记的操作参数列表**必须为空**——既不能带有任何普通操作实参，也不能带有 `catch continuation: builtin.Continuation` 参数。

## 正式定义

### 安装时求值与行为契约

`^attrs.effects.direct_passing` 是**一等语义契约，而非可选的编译器优化提示**。它的安装与请求语义严格规定如下：

1. **安装时先求值一次，再启动主体**：当控制流到达一个 direct passing handler 的安装位置时，系统先在其**外层效应环境**中执行提供值的分支恰好一次。只有当该提供分支成功交付类型为 `Y` 的结果并写入当前安装实例的值槽后，被处理主体才会开始执行。
2. **主体内重复请求不重跑分支**：主体及其直接或间接调用链中发起的每一次该操作请求，都直接从本次安装实例的值槽取得先前求得的结果，**绝不再次执行提供分支**。
3. **零请求仍须执行安装求值**：即使被处理主体在运行期间一次也没有请求该操作，安装时的提供分支**仍然必须执行**。如果提供分支具有可观察行为（如打印日志、写入计数或触发错误），编译器绝不能因为主体没有读取该值就静默消去安装阶段的求值过程。
4. **外层检查与禁止混用 `async`**：提供分支所需的错误处理、外层效应与资源依赖全部在**安装处**检查；若提供分支因错误或提前返回而未完成，被处理主体根本不会开始执行。由于无参数操作没有根据每次请求实参动态分派不同分支的需求，且其契约固定为安装时同步提供结果 `Y`，因此不能同时要求每次请求启动一个 `async` handler；当然，提供分支自身在安装阶段仍可按其外层允许行正常调用任意合法外层操作。

### 按需行声明、隐式传值与资源所有权

Direct passing 在类型层与参数交付层具备以下三条清晰边界：

| 维度 | 规范要求 | 工程意义与反例界限 |
|---|---|---|
| **单项与整组行身份** | 每个操作依然拥有独立标签身份：`#Settings` 引用整个操作组，而 `#Settings.width` 仅要求其中的 `width` 一项 | 函数在调用约定层只传递自己签名实际要求的那几项值，绝不强制调用方构造包含整组全部字段的运行时大结构体 |
| **与普通 `implicit` 参数区分** | 隐式值传递由效应接口的 elaboration 自动生成，操作名**不会**自动变成函数签名里的命名参数 | 局部覆盖通过安装更内层的 `# { op() => ... }` 完成；而函数显式声明的普通 `implicit` 参数另行遵循[函数参数](../functions/parameters.md)协议 |
| **零隐式 `Clone` 契约** | `^attrs.effects.direct_passing` 绝不为结果类型偷偷合成 `Clone` 或 `Copy` | `Copy` 标量或指针可被任意次请求安全读取（指针复制同时保留其可达性依赖）；若结果类型为非 `Copy` 的一次性拥有者（`Once`），则资源检查严格限制消费次数，**绝不允许**通过多次请求复制出多个所有权实例 |

### 局部覆盖、Continuation 恢复与外层重绑

Direct passing 与嵌套作用域及可恢复限定 continuation 交互时，严格遵守**“新请求看当前外层，旧快照保持原值”**的原则：

1. **嵌套安装独立槽位**：每一次 handler 安装都在当前 occurrence 上建立自己独立的值槽。内层覆盖某个配置项时，只为内层主体提供新槽位，**绝不修改**外层安装实例中保存的值；一旦离开内层安装作用域，后续请求自动继续读取外层槽位中的原值。
2. **恢复时刷新外层供应、不重跑旧分支**：当一段挂起的 continuation 被恢复时，被捕获计算内部的 handler 会随该计算重新安装，而**外层** direct passing 操作的入口则由**恢复点**的当前上下文重新供应。主体恢复后新发出的外层请求直接读取恢复点外层实例中**已经保存好的值**，绝不会重新执行原安装位置的提供分支。
3. **局部快照不被追溯篡改**：在挂起之前已经通过 `op()#` 读出并保存在普通局部变量中的值，在恢复之后**保持原值不变**——恢复点重接外层入口不会追溯修改此前已经读取的数值或指针。如果该旧局部值（例如一个借用指针）携带外部对象可达依赖，则恢复点处仍须满足该外部对象的存活与访问安全条件。

下表对比普通同步 `effect` 与 `^attrs.effects.direct_passing` 在关键语义维度上的精确差异：

| 对比维度 | 普通 `effect` | `^attrs.effects.direct_passing` |
|---|---|---|
| **参数列表** | 允许任意普通参数（及 `catch` 捕获参数） | **必须为空**（不含普通参数与 `catch` 参数） |
| **提供分支求值时机** | 每次主体发出 `op(...)#` 请求时执行一次 | 安装 handler 时在外层环境中同步执行**恰好一次** |
| **零请求时分支是否执行** | 否（从未请求则不执行） | **是**（只要到达安装点即执行，具可观察副作用不可消去） |
| **多次请求是否重复执行** | 是（N 次请求执行 N 次分支） | **否**（N 次请求直接读取同一安装槽位） |
| **与线性资源跨界交互** | 无必返回保证时拒绝跨越（`E7409`） | **允许**（读取已就绪槽位不会挂起或中止） |
| **与 `async` 组合** | 支持 `async effect` 派生子工作 | 禁止要求每次请求派生 `async` handler |
| **恢复点外层重绑** | 后续请求调用恢复点外层的新 handler 分支 | 后续请求读取恢复点外层已保存的槽值，不重跑旧安装分支 |

## 常见示例

### 示例一：两次请求只执行一次安装提供分支

下面的 `limit` 标注了 `^attrs.effects.direct_passing`。`sum_limits` 发出了两次 `limit()#` 请求，但安装分支内的 `println("install limit")` 仅输出一次：

~~~flurry
^attrs.effects.direct_passing
effect limit() -> u32;

fn sum_limits() -> #[limit] u32 {
    let first = limit()#;
    let second = limit()#;
    first + second
}

test direct_passing_evaluates_once {
    let total = sum_limits()# {
        limit() => {
            println("install limit");
            8u32
        },
    };
    println("{}", total);
}
~~~

输出恰好一行 `install limit`，随后输出 `16`。若将声明上方的 `^attrs.effects.direct_passing` 删去改为普通 `effect`，则每次调用 `limit()#` 都会重新运行分支，最终输出两行 `install limit`。这直观印证了该属性改变了程序的可观察语义，而不仅仅是一个优化建议。

### 示例二：零请求时安装分支依然执行

即便主体根本没有调用 `limit()#`，安装求值契约仍确保提供分支在主体进入前执行一次：

~~~flurry
^attrs.effects.direct_passing
effect limit() -> u32;

fn ignore_limit() -> #[limit] u32 {
    99u32
}

test install_runs_even_without_perform {
    let total = ignore_limit()# {
        limit() => {
            println("installed even if unused");
            8u32
        },
    };
    println("{}", total);
}
~~~

依次输出 `installed even if unused` 与 `99`。

### 示例三：分组接口按需只要求单项，无需构造完整配置对象

在 `effect enum Settings` 中，`twice_width` 仅在返回类型中声明 `#Settings.width`，而 `area` 声明整个 `#Settings`：

~~~flurry
effect enum Settings {
    ^attrs.effects.direct_passing
    width() -> u32,
    ^attrs.effects.direct_passing
    height() -> u32,
}

fn twice_width() -> #Settings.width u32 {
    let width = Settings.width()#;
    width * 2u32
}

fn area() -> #Settings u32 {
    let width = Settings.width()#;
    let height = Settings.height()#;
    width * height
}

test fine_grained_group_requirement {
    let doubled = twice_width()# {
        Settings.width() => 6u32,
    };
    let size = area()# {
        Settings.width() => 6u32,
        Settings.height() => 4u32,
    };
    println("{} {}", doubled, size);
}
~~~

输出 `12 24`。调用 `twice_width` 时只需要提供 `Settings.width` 的处理分支，不需要为无关的 `Settings.height` 填充占位值。

### 示例四：内层局部覆盖不影响外层实例

接续示例一的 `limit` 与 `sum_limits`，`with_override` 在中间作用域局部覆盖 `limit` 为 `3u32`：

~~~flurry
^attrs.effects.direct_passing
effect limit() -> u32;

fn sum_limits() -> #[limit] u32 {
    let first = limit()#;
    let second = limit()#;
    first + second
}

fn with_override() -> #[limit] u32 {
    let before = limit()#;
    let inside = sum_limits()# {
        limit() => 3u32,
    };
    let after = limit()#;
    before + inside + after
}

test scoped_override {
    let result = with_override()# {
        limit() => 10u32,
    };
    println("{}", result);
}
~~~

输出 `26`（`before = 10`、`inside = 3 + 3 = 6`、`after = 10`）。内层安装只在 `sum_limits()` 的动态作用域内生效，离开后外层槽位仍原样保留 `10u32`。

### 示例五：反例——带参数与带 `catch` 的声明被编译器拒绝

以下两种声明均违反 direct passing 的安装时求值契约，编译器静态拒绝：

~~~flurry
-- 非法示例 1：带有普通参数 key，不同调用可能传入不同 key，无法在安装时一次性求值替代
^attrs.effects.direct_passing
effect lookup(key: u32) -> u32;

-- 非法示例 2：带有 catch 捕获参数，与安装时同步求值传值语义冲突
^attrs.effects.direct_passing
effect pause_cfg(catch k: builtin.Continuation) -> u32;
~~~

对于按键查询（`lookup(key)`）这类场景，正确设计有两种：要么声明为普通 `effect lookup(key: u32) -> u32;`，要么先用无参数的 direct passing 传递只读配置表指针，再通过普通函数在该表上按 `key` 查询。

### 示例六：提供分支可携带外层错误，失败时不启动主体

由于提供分支在安装处的外层环境中求值，它可以合法地通过 `!` 向上传播外层错误；一旦安装求值失败，被处理主体根本不会开始执行：

~~~flurry
enum ConfigErr {
    Unavailable,
}

^attrs.effects.direct_passing
effect batch_size() -> u32;

fn load_batch_size(available: bool) -> !ConfigErr u32 {
    if available { 16u32 } else { error ConfigErr.Unavailable }
}

fn process_items() -> #[batch_size] u32 {
    println("body started");
    batch_size()# * 2u32
}

fn run_with_config(available: bool) -> !ConfigErr u32 {
    process_items()# {
        batch_size() => load_batch_size(available)!,
    }
}
~~~

当 `available` 为 `false` 时，`load_batch_size(false)!` 在安装阶段直接返回 `error ConfigErr.Unavailable`，`println("body started")` 完全不会输出。

### 示例七：反例——非 `Copy` 的一次性拥有者不能经由多次请求被复制

`^attrs.effects.direct_passing` 不隐式合成 `Copy` 或 `Clone`。当提供的值为非 `Copy` 资源（`Once`）时，尝试在主体内读取两次会被资源检查器拒绝：

~~~flurry
struct UniqueToken {
    id: u32,
}

^attrs.effects.direct_passing
effect single_token() -> UniqueToken;

fn consume_token(t: UniqueToken) -> u32 {
    t.id
}

fn bad_double_read() -> #[single_token] u32 {
    let first = single_token()#;
    -- 非法示例：UniqueToken 非 Copy，不能再次从同一安装槽复制所有权
    let second = single_token()#;
    consume_token(first) + consume_token(second)
}
~~~

若确实需要多次观察同一只读对象，应使 direct passing 传递其只读指针（并保留对应的可达性依赖），或对确可复制的值类型显式实现 `Copy`。

### 示例八：挂起前局部快照与恢复点外层新值分离示意

以下时间线展示 direct passing 与可捕获 continuation 交互时的精确取值行为：

~~~text
外层 A 安装 limit() => 10u32：
  1. 主体读取 let before = limit()#;        // before = 10u32（固化为普通局部变量）
  2. 主体触发可捕获操作 pause()# 挂起，产生 K
  3. K 逃逸至外层 B（B 安装了 limit() => 99u32）并在此恢复：
  4. 恢复后主体读取 let after = limit()#;   // after = 99u32（取恢复点外层 B 已保存的值）
  5. 主体返回 before + after                // 10u32 + 99u32 = 109u32（before 保持原快照）
~~~

## 与 Rust / Zig / C / C++ 的关键差异

Rust、Zig、C 与 C++ 均没有与 `^attrs.effects.direct_passing` 直接对应的语言构造。在工程实践中，类似需求通常通过以下方式替代：

- 沿调用链逐层传递显式只读上下文结构体或指针（C、Zig、Rust、C++）；
- 使用编译期模板参数或常量（C++、Zig），但这无法承载动态运行时覆盖的配置；
- 使用闭包捕获外围配置（参见 [Rust 闭包捕获模式](https://doc.rust-lang.org/reference/types/closure.html#capture-modes)），但闭包捕获无法沿任意普通具名函数调用链按单项需求透明组合与局部覆盖。

Flurry 通过效应行精确追踪每个函数实际需要的单项配置，并由 handler 安装点确定每个值的精确求值时机与覆盖范围，同时保持接近普通隐式传参的运行时效率。

## 运行时实现设计引导

运行时对每一个 direct passing 安装实例严格维护**未就绪（Uninitialized）→ 已就绪（Ready）→ 正在退出（Exiting）**三阶段生命周期状态机：

1. **外层求值（未就绪态）**：在安装点的外层环境中求值提供分支；在此期间该槽位不可被主体观测，主体尚未启动。
2. **落槽发布（转入已就绪态）**：将提供分支交付的值及其所有权清理责任写入当前 occurrence 的值槽，随后将槽标记为已就绪。
3. **主体读取与隐式传参**：启动被处理主体；主体及其下游调用链按当前合法入口直接读取槽值，或经由函数调用参数/寄存器直接接收该值。
4. **退出清理（进入正在退出态）**：退出安装边界时，仅对**仍然由该安装实例持有**的所有权责任执行清理（若非 `Copy` 值已在主体中被合法消费移出，则不再重复析构）。

需要特别守住以下实现细节：

- **禁止读取未就绪槽与事后补算**：如果提供分支在求值过程中因错误或提前返回失败，必须立即按其真实退出路径清理已构造的局部对象并退出安装，**绝不能**在未就绪状态下启动主体或延迟到首次请求时再补算。
- **确定性的多项安装次序**：同时安装多项 direct passing 处理器时，各提供分支的求值顺序与依赖关系必须严格按照安装接口的声明/书写次序确定，**绝不能**依赖哈希表迭代顺序。
- **普通路径与可挂起路径分离优化**：在不含可挂起调用的路径上，后端可直接将值放进普通寄存器或隐藏值参数传递；而在跨越可挂起边界（capturing / async）的路径上，必须把**已读入普通局部变量的固定快照**与**后续请求要查询的外层供应槽**明确区分开——恢复时刷新外层供应槽指针，绝不覆写已保存的局部变量快照。

### 安装槽生命周期状态机图

~~~text
[未就绪 Uninitialized]
    │  在外层环境求值提供分支（仅一次）
    ├──(分支失败/提前退出)──► 清理分支局部资源 ──► 退出安装（主体绝不启动）
    ▼  写入结果与所有权责任
[已就绪 Ready]
    │  启动主体；任意次 op()# 直接读取/隐式传参（不重跑分支）
    ▼  主体正常完成或提前/中止退出
[正在退出 Exiting]
    │  仅对仍由安装槽持有的所有权责任执行一次 Drop
    ▼
[已销毁 Released]
~~~

## 编译器实现引导

1. **属性校验与非法签名拦截**：读取 `^attrs.effects.direct_passing` 属性，静态拒绝任何带普通参数、带 `catch` 捕获参数或与 `async` 声明契约冲突的 direct passing 声明。
2. **操作实例与 Occurrence 建模**：为每个完整操作实例保留精确结果类型 `Y` 与 occurrence 身份，区分单项要求（`#Settings.width`）与整组要求（`#Settings`）。
3. **安装点外层接线**：将提供分支接入安装位置的外层环境中，完整检查分支自身的错误、外层效应、提前退出与内存依赖。
4. **最小化隐式值接口计算**：沿函数签名、直接调用与开放效应行实例化计算每个函数真正需要接收的隐式值参数列表，不传递未请求的冗余项。
5. **降码请求为取值/参数读取**：将主体内的 `op()#` 降码为从当前隐式参数或值槽合法取值/交付，而非生成对提供分支的重复函数调用。
6. **常规仿射资源与可达性验证**：将取值与消费纳入普通资源检查管线，验证 `Copy` 可重复读取、指针可达依赖传递、非 `Copy` 值的单次消费约束以及退出清理计划。
7. **恢复点重绑与快照保护**：在所有可挂起调用点之后生成外层供应刷新逻辑，同时保持被捕获计算内部已安装的 direct passing 实例以及挂起前已读取的局部值快照不受污染。

测试验收必须至少覆盖六类场景：无请求仍执行安装求值、重复请求只执行一次提供分支、嵌套局部覆盖与退出恢复、操作组单项行要求、非 `Copy` 结果遭重复消费被静态拒绝，以及 continuation 恢复前后既有局部变量快照不被改写。

### 编译器验收测试矩阵

| 验收维度 | 输入构造 | 预期静态/运行时结果 |
|---|---|---|
| **零请求安装求值** | 主体不调用 `op()#`，提供分支打印日志 | 日志仍输出恰好一次，证明安装求值不被误删 |
| **重复请求不重跑** | 循环内调用 `op()#` 10 次，提供分支递增外部计数 | 外部计数仅递增 1 次，10 次读取得到相同值 |
| **嵌套覆盖隔离** | 外层安装 10、内层覆盖 3、退出内层后再读 | 内层读到 3，退出后外层仍读到 10 |
| **单项行最小传递** | `effect enum` 含 4 项，函数只声明 `#Cfg.a` | 调用点只需提供 `Cfg.a`，其余 3 项无需安装 |
| **非 `Copy` 消费限制** | 操作返回 `Once` 结构体，主体连续请求两次 | 编译器静态拒绝第二次移动/复制所有权 |
| **非法参数/捕获声明** | 给带参或带 `catch` 的操作加 `^attrs.effects.direct_passing` | 声明处静态拒绝 |
| **恢复点重绑与旧快照** | 挂起前读 `a = op()#`，在另一外层恢复后再读 `b = op()#` | `a` 保持原值，`b` 反映恢复点外层已保存的值 |

### 隐式值传递与普通 `implicit` 参数的选型指引

在设计库与工程 API 时，可根据配置需求在以下两种机制间做出清晰选择：

- **选用 `^attrs.effects.direct_passing` 效应**：当配置项需要跨越深层调用链、各中间函数只需声明实际使用的子集（如 `#Settings.width`）、并期望任意内层通过 `# { ... }` 做局部作用域覆盖时。
- **选用函数签名的普通 `implicit` 参数**：当依赖对象直接与某个具体函数或容器类型身份绑定（例如带运行时依赖身份的 `allocator` 参数），需要由调用点静态或按类型环境显式传递时。

两者在 elaboration 层各自独立工作，互不干扰，也不会将 direct passing 的操作名隐式混入函数的普通命名参数表。
