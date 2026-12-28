# 处理能力与接口接入

**语言：** [English](../../../../docs/algebraic-effect-and-delimited-continuation/handling-capability.md) · 简体中文

## Intro

在较小的局部示例中，内联书写 `# { op() => ... }` 足以表达无状态或仅捕获少量局部变量的处理器；但在真实的大型工程与库设计中，处理器往往携带复杂内部状态（例如连接池、重试策略、诊断记录器、栈池实例或异步调度运行时），并且需要在多处调用点之间复用、组合甚至动态替换。

为了避免每次安装处理器都重复手写样板分支，Flurry 提供了**处理能力（handling capability）与协议接入机制**：库作者通过普通 trait 实现把状态对象封装为具名处理器，调用方则通过 `handles` 能力注解声明对象能够响应哪些错误或效应，再用 `.use(...)` 将选定对象干净地接入目标计算。

需要清晰把握的一个核心边界是：**处理能力只描述“某个对象能回答哪些请求”**，而**安装位置（`.use(...)`、`# { ... }` 或 `! { ... }`）**才最终决定这一次计算究竟绑定哪一个具体实例、拦截哪一层 occurrence、如何交付结果以及在退出时承担怎样的资源清理责任。

## 语法

~~~text
handler_bind -> pattern handles expr
handler_application -> expr.use(expr)
effect_handle -> expr# { case_arm* }
error_handle -> expr! { error_arm* }
~~~

各语法形式的配合规则如下：

| 语法构造 | 典型写法 | 语义角色 |
|---|---|---|
| `handler_bind` | `let h handles LimitErr = ...`、`let rt handles Read and Write = ...` | 在绑定模式中声明该变量提供的处理能力；多项能力用 `and` 连接，可嵌套进元组等已有绑定模式（如 `let (a handles E1, b handles E2) = ...`） |
| `handler_application` | `work().use(handler)`、`work().use(pool)`、`work().use(runtime)` | 通过处理协议把具名处理对象、栈池实例或运行时接入被调用计算 |
| `effect_handle` | `work()# { op(x) => handler.step(x), }` | 显式写出内联效应分支，可在分支体中按普通方法调用有状态对象 |
| `error_handle` | `work()! { .TooLarge(v) => ..., }` | 显式写出内联错误消去分支 |

需要注意：函数签名中声明自身对外部效应或错误的需求时，仍统一使用返回类型的效应限定（`-> #Eff T`）与错误限定（`-> !Err T`），而不把 `handles` 当作函数需求行来书写。

## 正式定义

### Trait 协议与 Elaboration 的分工

Flurry 的处理能力机制不是编译器内置的封闭类型列表，而是由 **Trait 协议**与 **Elaboration 接线**共同构成的两层协作架构：

1. **Trait 协议负责声明入口契约**：协议 trait 规定处理对象必须提供哪些方法签名、关联类型或协议属性；库或用户代码通过常规 `impl` 为具体结构体兑现这些能力。
2. **Elaboration 负责在安装处完成实际接线**：在 `.use(handler)` 或等价安装位置，elaboration 根据被处理计算的错误行与效应行，通过普通 trait resolution 查找到适用的实现，取得选定实例的接收者、捕获环境与参数替换，把协议入口精确接到对应的错误消去点、直接调用槽、捕获边界或安装时求值槽上。

由此衍生出三条不可突破的语义边界：

- **沿用普通一致性与解析规则**：接口选择完全遵守[实现选择与结构索引](../traits/implementation-resolution.md)和[包归属与一致性](../traits/coherence.md)的规则；不存在绕过孤儿规则或模糊竞争的“handler 特权查找”。
- **找到实现不等于自动消去行**：trait resolution 匹配到一个实现方法，仅仅表明对象提供了对应的入口候选；安装处仍必须完整检查标签覆盖度、操作结果 `Y` / 整体结果 `B` 的交付契约、分支自身的外层效应与错误、continuation 恢复约束以及对象生命周期与资源责任。
- **能力注解不虚构实现、不全局生效**：`pattern handles Expr` 是对绑定值的能力声明与约束检查，**绝不会**为对象凭空合成它尚未实现的 trait 方法。同样，在某个作用域里绑定了 `let h handles Op = ...`，并不会隐式拦截该作用域下整个程序中的所有 `Op` 请求——处理能力必须经由明确的 `.use(h)` 等安装位置接入目标计算才会生效。

### 环境求值、状态共享与三类入口契约

处理对象的接收者与捕获环境完全遵守 Flurry 的普通传参与资源管理规则：

1. **单次环境求值与共同对象身份**：在一次 `.use(handler)` 安装中，即使该 `handler` 对象同时提供多个操作入口（例如处理整个 `effect enum` 中的三项操作），接收者表达式也只求值**一次**，所有入口共享同一个对象身份。连续的同步请求可在方法接收者与资源契约允许时原地修改该对象的内部状态（例如通过 `*self` 递增计数器）。
2. **并发访问约束**：若同一处理器环境被多个同时执行的异步分支共享，则必须额外满足并发共享或串行访问的对象契约；不能因为它们同属一次安装，就允许对非共享可变状态产生数据竞争。
3. **三类入口严格分轨**：经由协议接入的三类处理入口具有完全不同的类型与控制契约，**绝不能**用未经区分的通用函数指针相互替代：

| 入口类别 | 输入载荷 | 返回 / 交付契约 | 控制流语义 |
|---|---|---|---|
| **错误入口** | 匹配到的错误载荷 `E` | 产出整个错误处理块的输出结果 `B` | 仅在计算返回错误时调用；成功路径完全跳过；不具备恢复失败点的能力 |
| **直接效应入口** | 操作声明的参数 `X` | 产出操作声明的结果 `Y` | 每次请求同步调用并返回调用点，主体在当前 handler 保护下继续 |
| **可恢复效应入口** | 操作参数 `X` + 一次性恢复权 `builtin.Continuation` | 遵守整体结果 `B` 的深层恢复契约 | 允许立即尾恢复、非尾恢复、暂存转交或放弃并沿隐藏中止通道清理 |

### 路由完整性与部分消去

使用对象接入处理能力时，所有关于行结构与 occurrence 层次的保证与内联 handler 完全一致：

1. **操作组不抹平个体身份**：`effect enum` 只是组织多个相关操作的接口打包方式。无论对象是接入其中的单个操作还是整组操作，编译器都必须保留每个完整操作实例及其选中的 occurrence 层次。
2. **分支外层路由不变**：处理器对象的方法或内联分支体内部如果再次发出同名效应请求，该请求一律路由至当前安装位置的**外层效应环境**，绝不回环进入该处理器自身。
3. **严格按覆盖范围消去行**：部分处理器只消去它确实覆盖的那些操作或错误标签，未覆盖的剩余请求必须拥有合法的外部路由证据。错误入口同理——它只从错误行中消去自己处理的错误类型，绝不会仅仅因为处理对象恰好同时实现了其他无关方法，就静默抹去计算中的其余错误或效应标签。

#### 复合能力注解与模式嵌套规则

当一个对象同时实现多项处理能力，或需要从工厂函数一次解构出多个处理对象时，`handles` 注解支持两类组合形态：

| 组合形式 | 合法写法 | 检查语义 |
|---|---|---|
| **单对象多项能力** | `let io handles Read and Write = ...` | 检验该对象同时实现了 `Read` 与 `Write` 对应的处理协议；`.use(io)` 一次接入两项入口且共享同一对象实例 |
| **嵌套于元组/结构模式** | `let (err_h handles LimitErr, eff_h handles Log) = make_pair();` | 分别校验解构出的各绑定元素具备其声明的处理能力，互不混淆 |
| **多对象链式安装** | `work().use(err_h).use(eff_h)` | 按书写顺序由内向外依次安装；外层可响应内层未覆盖或内层处理实现自身向外发出的请求 |

需要牢记：**在 `handles` 中使用 `and` 连接的是同一对象同时兑现的多项能力**；如果某一对象并未实现其中任意一项对应的协议，编译器在绑定处立即拒绝，而不推迟到下游 `.use(...)` 调用点才报错。

## 常见示例

### 示例一：将有状态对象通过普通 Trait 显式接入 Effect

下面的 `ProvideNumber` 是示例中自定义的普通 trait（并非编译器内置效应协议）。内联 handler 分支通过普通方法调用接入有状态对象 `Counter`：

~~~flurry
trait ProvideNumber {
    fn provide(*self) -> u32;
}

struct Counter {
    value: u32,
}

impl ProvideNumber for Counter {
    fn provide(*self) -> u32 {
        let result = self.value.*;
        self.value.* += 1u32;
        result
    }
}

effect next_number() -> u32;

fn total() -> #[next_number] u32 {
    let first = next_number()#;
    let second = next_number()#;
    first + second
}

test stateful_effect_handler {
    var counter = Counter { value: 10u32 };
    let result = total()# {
        next_number() => counter.provide(),
    };
    println("{} {}", result, counter.value);
}
~~~

输出 `21 12`。第一次 `next_number()#` 调用 `counter.provide()` 取得 `10u32` 并将 `counter.value` 更新为 `11u32`；第二次请求取得 `11u32` 并更新为 `12u32`，最终求和为 `21`。这里 `ProvideNumber` 负责抽象状态提供行为，而 `# { ... }` 负责把效应请求路由到同一份 `counter` 实例。

### 示例二：通过 `handles` 能力绑定与 `.use(...)` 接入错误处理对象

下面的示例完整定义了一个错误处理接口 `HandleError`（泛型参数按规范声明在 `where` 子句中），并通过 `handles` 注解和 `.use(handler)` 将 `ClampTo` 实例接入可能失败的计算：

~~~flurry
trait HandleError
where E, R
{
    fn handle_error(*self, value: E) -> R;
}

enum LimitErr {
    TooLarge(u32),
}

struct ClampTo {
    limit: u32,
}

impl HandleError<LimitErr, u32> for ClampTo {
    fn handle_error(*self, value: LimitErr) -> u32 {
        value match {
            .TooLarge(_) => self.limit.*,
        }
    }
}

fn checked_count(value: u32) -> !LimitErr u32 {
    if value <= 8u32 { value } else { error LimitErr.TooLarge(value) }
}

test capability_bind_and_use {
    let handler handles LimitErr = ClampTo { limit: 8u32 };
    let result = checked_count(12u32).use(handler);
    println("{}", result);
}
~~~

输出 `8`。值得关注的语义细节有两点：
- 若输入改为 `checked_count(5u32).use(handler)`，成功路径直接返回 `5u32`，完全不会调用 `handle_error`；
- 错误值在底层依然使用独立的结果返回 ABI，`.use(handler)` 只是通过协议将错误入口接入消去点，**绝不会**把 `!LimitErr u32` 改造成一次可恢复的 effect 请求。

### 示例三：转换型处理器必须保留外层供应需求

当一个封装函数内部安装了某种处理层，但该处理层自身又依赖外层同名效应时，封装函数的签名必须继续向外声明该效应需求：

~~~flurry
effect next_number() -> u32;

fn total() -> #[next_number] u32 {
    let first = next_number()#;
    let second = next_number()#;
    first + second
}

fn total_with_offset() -> #[next_number] u32 {
    total()# {
        next_number() => {
            let outside = next_number()#;
            outside + 1u32
        },
    }
}

test preserve_outer_supply {
    let result = total_with_offset()# { next_number() => 5u32, };
    println("{}", result);
}
~~~

输出 `12`（两次请求各从外层获得 `5u32` 并加 1 得到 `6u32`，合计 `12`）。`total_with_offset` 内层只是对数值做了 `+ 1u32` 变换，因此它不能把自身分支所依赖的外层 `next_number` 需求一并消去。

### 示例四：反例——仅绑定 `handles` 不等于已安装处理能力

下面的示例展示了一个常见误区：仅仅声明 `let handler handles LimitErr = ...` 并不会自动拦截后续调用中的错误，必须显式接入 `.use(handler)` 或使用 `! { ... }`：

~~~flurry
fn missing_use_rejected() -> u32 {
    let handler handles LimitErr = ClampTo { limit: 8u32 };
    -- 非法示例：checked_count(12u32) 返回 !LimitErr u32，未通过 .use(handler) 消去
    checked_count(12u32)
}
~~~

编译器会因为返回类型不匹配（期望 `u32`，实际为 `!LimitErr u32`）而拒绝该函数：`handles` 注解只检验并记录 `handler` 的能力，绝不暗中接管作用域内的未处理错误或效应。

### 示例五：反例——部分错误处理对象不会静默抹去其余错误

假设 `parse_and_check` 的返回类型同时包含两种错误 `![ParseErr, LimitErr] u32`，而 `ClampTo` 仅实现了针对 `LimitErr` 的错误处理协议：

~~~flurry
enum ParseErr {
    Malformed,
}

fn parse_and_check(valid: bool, value: u32) -> ![ParseErr, LimitErr] u32 {
    if not valid { return error ParseErr.Malformed; }
    checked_count(value)!
}

-- 合法：.use(handler) 仅消去 LimitErr，剩余 ParseErr 继续保留在返回错误行中
fn keep_remaining_error(valid: bool, value: u32) -> !ParseErr u32 {
    let handler handles LimitErr = ClampTo { limit: 8u32 };
    parse_and_check(valid, value).use(handler)
}

-- 非法示例：声称返回普通 u32，但 ParseErr 既未被 handler 覆盖也未传播
fn drop_unhandled_error(valid: bool, value: u32) -> u32 {
    let handler handles LimitErr = ClampTo { limit: 8u32 };
    parse_and_check(valid, value).use(handler)
}
~~~

在 `keep_remaining_error` 中，`LimitErr` 被 `ClampTo` 消去后，类型系统精确推导剩余错误行为 `!ParseErr u32`；在 `drop_unhandled_error` 中，由于没有任何路径处理 `ParseErr`，编译器直接拒绝。

### 示例六：反例——未实现对应协议的对象无法通过 `handles` 绑定

~~~flurry
struct PlainBox {
    limit: u32,
}

fn unimplemented_capability_rejected() -> u32 {
    -- 非法示例：PlainBox 未实现针对 LimitErr 的处理协议，handles 不会为其合成实现
    let bad handles LimitErr = PlainBox { limit: 8u32 };
    checked_count(12u32).use(bad)
}
~~~

即使 `PlainBox` 与 `ClampTo` 拥有完全相同的字段布局，Flurry 的名义 trait 系统依然拒绝在 `handles` 绑定处为 `PlainBox` 赋予处理能力。

## 与 Rust / Zig / C / C++ 的关键差异

Rust trait（参见 [Rust Trait 参考](https://doc.rust-lang.org/reference/items/traits.html)）、C++ 虚函数或概念模板、Zig 编译时接口以及 C 手写函数指针表，都可以用来承载带状态的处理对象。Flurry 与它们的根本差异在于**安装点处的类型与控制流接线契约**：

- 在普通面向对象或 trait 动态分派中，调用对象方法只是一次普通函数调用，与行消去、occurrence 层次、错误/效应隔离或 continuation 恢复毫无关系；
- 在 Flurry 中，trait 与 `impl` 仅负责抽象对象的能力接口，而 elaboration 在 `.use(...)` 安装处把这些方法与**行消去、外层转发路由、单次恢复权交接以及统一环境清理**精确绑定起来。

## 运行时实现设计引导

运行时在兑现处理能力安装时，重点守住“单次构造、精确分轨、不重复析构”三条原则：

1. **安装产物与分轨调用**：安装表达式的计算结果保存选定入口及其实际接收者/环境句柄。执行期间：
   - 直接效应入口按操作参数调用并返回 `Y`；
   - 错误入口仅在结果标签为错误时触发；
   - 捕获入口按照 continuation 协议交接一次性恢复权，并在恢复或放弃时遵守限定边界契约。
2. **环境单次求值与身份共享**：`.use(expr)` 中的处理对象表达式严格求值一次。即使该对象同时为某 `effect enum` 提供多达五六个操作入口，运行时也只维护这一份环境存储和对象身份，绝不为了每个操作入口各复制一份对象。
3. **按剩余责任单次清理**：离开安装作用域时（包括正常完成、提前退出与异常中止），运行时按实际尚未移出的所有权责任对共享环境执行且仅执行**一次**析构清理，绝不能因为注册了多个入口句柄就重复调用同一对象的 `Drop`。

### 安装与退出生命周期图

当单个处理对象 `H` 通过 `.use(H)` 同时接入一个包含多项操作（例如 `op_a`、`op_b`）的协议时，运行时的内存与清理生命周期严格遵循单一所有权模型：

~~~text
1. 求值表达式 expr ─► 构造唯一环境实例 H（仅求值一次）
2. 注册入口槽：op_a ──► (fn_a, ptr(H))
               op_b ──► (fn_b, ptr(H))
3. 运行主体：多次触发 op_a / op_b 均通过同一 ptr(H) 访问共享状态
4. 退出边界（正常完成 / 提前退出 / 隐藏中止）：
   仅沿 H 的唯一所有权槽执行一次 Drop(H)（绝不按入口数量重复销毁）
~~~

## 编译器实现引导

编译器在 elaboration 与下游降码阶段应按以下七步实现处理能力接入：

1. **提取能力需求**：从 `handles` 绑定注解和 `.use(...)` 安装位置收集待匹配的处理能力目标与被处理计算的完整行类型。
2. **标准 Trait 解析**：沿用普通 trait resolution 查明适用实现，提取关联类型、方法入口、接收者形态与参数替换。
3. **入口分类构建**：严格区分并分别构造错误消去映射、直接操作入口、可恢复捕获入口或 direct passing 安装值，禁止把不同控制契约压缩成无类型的通用回调。
4. **行覆盖与 Occurrence 校验**：核对已覆盖与未覆盖路径，确保剩余请求拥有合法外部转发证据，并保留同名层的 occurrence 次序。
5. **对象资源与并发访问检查**：对处理对象及其捕获环境执行完整的可用性、共享/独占借用、移动、并发安全以及退出清理检查。
6. **分支外层环境接线**：将处理实现内部发出的任何错误或效应精确路由至安装点的外层环境，不误入当前处理器自身。
7. **明确类别交付 ABI 层**：向代码生成与 ABI 层交付带有完整类别标识的入口描述符，不以普通方法调用掩盖底层控制流与恢复契约。

**增量编译失效约束**：在增量编译缓存中，处理入口的编译产物必须将**所选 `impl` 身份、完整参数替换、接收者/环境接口以及所属协议版本**纳入缓存键；仅仅操作名称与表面结果类型相同，不足以安全复用旧的入口代码。

### 诊断边界检查表

| 失败场景 | 应报告的精确错误类别 | 禁止行为 |
|---|---|---|
| `let h handles E = x` 但 `x` 未实现对应协议 | 缺失 trait 实现 / 能力不满足 | 不得延迟到调用点或隐式合成默认实现 |
| 存在多个重叠实现满足同一 `.use(h)` 目标 | Trait 实现选择歧义（遵循 coherence 规则） | 不得按声明顺序静默任选其一 |
| 协议方法内部抛出外层未声明的效应或错误 | 分支外层行不匹配 | 不得借用当前被安装 handler 自身消去其同名外层效应 |
| 同一对象同时用于两个并发 `async` 子工作且需独占可变借用 | 并发共享/可变访问冲突 | 不得跳过普通资源与并发安全检查 |

#### 接入流程端到端伪代码

~~~text
elaborate_use(computation, handler_expr):
    handler_ty = check_expr(handler_expr)              // 仅求值一次
    req_rows   = extract_error_and_effect_rows(computation)
    impl_set   = resolve_protocol_impls(handler_ty, req_rows)
    verify_coherence_and_uniqueness(impl_set)
    entries    = classify_entries(impl_set)            // Error | Direct | Capturing | DirectPassing
    verify_coverage_and_outer_forwarding(req_rows, entries)
    verify_outer_env_for_impl_bodies(entries)
    verify_ownership_sharing_and_single_drop(handler_expr, entries)
    return lower_typed_installation(computation, handler_expr, entries)
~~~

这一流程保证：trait resolution、行覆盖校验、外层路由与单一环境析构按明确顺序各司其职，任何一步失败均不会向下游泄露类型模糊或控制契约不完整的入口。
