# 效应 ABI 与可替换控制后端

**语言：** [English](../../../../docs/algebraic-effect-and-delimited-continuation/effect-abi.md) · 简体中文

## Intro

当一段 Flurry 代码发起效应请求时，机器层面需要解决两个彼此独立的问题：**第一，如何定位当前请求对应的处理入口与环境（路由问题）**；**第二，如何把参数、控制权与结果可靠地交接给该入口，并在需要挂起或放弃时保存、切换与清理执行上下文（控制后端问题）**。只有当操作允许捕获剩余计算时，系统才需要介入 continuation 的栈存储与切换；普通直接处理、direct passing 与错误返回均可保持极简低开销的调用约定。

本篇规定 Flurry 效应与控制体系的二进制接口（ABI）与可替换控制后端协议，使独立编译的函数主体、标准库或第三方库提供的栈池与控制后端、异步调度器以及外部 C 代码能够在清晰、无隐式全局状态（Zero-TLS）的契约下协同工作。架构上，**栈池仅负责执行存储的分配与回收**，同步使用 continuation 无需引入或链接任何异步运行时。

## 语法

~~~text
algebraic_effect -> async? inline? effect id(parameter*) (-> result)? clauses?
catch_param -> catch parameter
handler_application -> expr.use(expr)
attribute -> ^expr
~~~

ABI 与后端接入的语法约定如下：

- **外部调用约定属性**：函数面向外部语言（如 C）的二进制接口通过类型化属性声明，例如 `^attrs.abi(.c)`。
- **控制后端与栈池按协议供应**：控制后端、栈池实例与异步运行时均通过 `.use(expr)` 与统一处理协议接入，**不为函数类型签名额外发明另一套独立的“后端能力段”语法**。

## 正式定义

### 线性资源跨越效应边界

Flurry 中的线性资源（必须被用户显式消费、不能仅靠隐式析构代替业务决策的值，例如必须显式选择提交或回滚的事务句柄）在跨越效应请求或带效应的函数调用时，必须满足严格的**必返回（must-return）安全约束**。

检查每次效应请求或带效应调用时，编译器先按标准求值顺序交付全部实参（实参本身消耗的线性值不再视为存活），再检查此时在当前作用域中**仍然存活且必须显式消费**的线性资源。原因在于：控制后端的自动展开（unwinding）只能执行已登记的通用清理动作，无法替程序逻辑作出“提交还是回滚”之类的线性消费抉择。

| 控制转移类型 | 跨越时持有未消费的线性值 | 规范理由 |
|---|---|---|
| 仅读取 `^attrs.effects.direct_passing` 槽 | **允许** | 值已在进入计算前安装求值并交付，读取槽位只是一次普通内存/参数读取，绝不会挂起或中止计算 |
| 普通 `direct` 效应且缺乏必返回保证 | **拒绝（`E7409`）** | 直接处理分支可能通过非局部 `return`/`break` 或外层异常路径中止被处理主体，导致后续线性消费语句永远不会执行 |
| `capturing` 或 `async` 效应 | **拒绝（`E7409`）** | 挂起后的 continuation 可能被持有者放弃（abandon）或因结构化取消而中止，不能保证恢复执行到线性消费点 |
| 未受约束的开放效应行参数 | **拒绝（`E7409`）** | 无法在泛型定义端静态证明未来实例化的所有操作都具备必返回保证 |

违反上述规则时，编译器统一报告诊断码 **`E7409`**。需要特别说明的是：导致整个进程直接终止的 `runtime_abort()` 与 `runtime_panic()` 不存在返回到调用者或外层效应处理器的正常控制路径，因此不产生此类跨效应边界的展开义务。

#### 实参求值顺序与线性消费窗口

理解 `E7409` 检查时，务必明确“先交付实参、再验剩余存活线性值”的两阶段判定顺序：

1. **第一阶段（实参求值与移交）**：按从左到右的标准求值顺序求值请求或调用的所有实参。如果某个线性值 `tx` 本身就在实参列表中被按值移交给该调用（或已在实参表达式中被显式消费），那么当控制转移真正发生时，`tx` 已不再处于当前调用方的未消费存活集合中，因此**不触发 `E7409`**。
2. **第二阶段（跨界存活线性值核验）**：仅对实参交付完毕后**仍留在调用方作用域内、且必须显式消费的线性值**应用上表规则。若控制转移不具备静态必返回保证，则立即报错 `E7409`。

### 五类 ABI 契约总览

Flurry 明确区分五种底层控制与数据交接 ABI；即使它们在源码表面具有完全相同的返回值类型 `Y`（例如都返回 `u32`），在 ABI 层也绝不能相互混淆或静默强转：

| ABI 类别 | 传递的输入与交付方式 | 不可违背的核心不变量 |
|---|---|---|
| **错误结果（`!E T`）** | 普通函数返回通道交付带标签的成功/错误载荷 | 不含恢复权；按错误行集合嵌入；与隐藏中止通道彻底隔离 |
| **普通直接处理（Direct）** | 传递操作实参 + 处理环境，同步返回 `Y` | 分支在外层处理上下文中执行，返回后主体仍在当前 handler 内继续 |
| **直接传值（Direct Passing）** | 安装阶段求值一次，后续请求仅读取/传值交付 `Y` | 绝不重复执行提供分支；零请求时安装求值仍发生 |
| **捕获处理（Capturing）** | 传递操作实参 + 处理环境 + 单次恢复权 `builtin.Continuation` | 严格单次消费，完整保留深层重装、尾切换与隐藏中止清理契约 |
| **异步处理（Async）** | 请求点向 runtime 登记子工作并交付 `Future` | 子工作执行栈、`.await` 挂起与结构化退出全部由 runtime 协议接入 |

内联优化（`inline effect`）可以在合法封闭场景下将部分交接直接消除为局部控制流，但 **`inline` 意向绝不改变任何可观察语义**。同样，隐藏中止通道绝不能编码成一个可能被用户 `! { ... }` 或 `catch` 分支意外截获的普通错误值。

### 路由与控制后端分离

Flurry 在架构上将“**找到谁来处理（Routing）**”与“**如何切换和保存计算（Control Backend）**”正交解耦：

1. **静态 Evidence 路由**：evidence 保存着当前作用域下选定 operation occurrence 的入口依据。需要澄清的是，evidence 在运行时完全可以指向动态构造的具体 handler 对象——静态路由免除了沿调用链线性搜索的开销，并**不**要求所有 handler 对象都是编译期常量。
2. **动态路由契约**：当程序通过动态边界查找入口时，动态路由从当前有效处理上下文中检索匹配项，并且必须严格维持与静态路由完全一致的三项语义——**完整操作身份、同名 occurrence 层次以及分支运行于外层环境**，绝不能仅仅按字符串或简单名称抓取栈上任意一个最近的同名对象。
3. **拒绝隐式退化**：静态检查发现缺失合法处理入口的程序必须直接报错拒绝，**绝不能**自动降级为未检查的运行时动态搜索；即使使用显式动态分派接口，也绝不丢失操作签名，并必须明确规定动态查找的供应与失败契约。
4. **可替换控制后端**：路由结果只交付入口与边界信息，不强行规定 continuation 底层必须采用栈复制、无栈状态机还是某种特定上下文切换指令。首版默认采用**地址稳定的有栈（stackful）控制后端**；凡是兼容同一有栈调用约定的后端实现，都可以共享同一份已编译的主体机器码，在每次安装处按需自由替换。

### 控制后端职责与存储策略

标准库提供池化有栈控制后端实现，具体栈池实例通过处理协议供应。职责边界明确切分为两层：

- **控制后端（Control Backend）**：负责限定边界建立、上下文保存与捕获、单次恢复、无栈增长的尾恢复、隐藏中止放弃以及正常完成结果回传；
- **栈存储策略（Stack Storage / Pool）**：负责执行栈槽的分配、容量与对齐管理、地址稳定性保证、硬件保护页或栈界校验以及使用完毕后的回收复用。

下表清晰划分“路由层”、“控制后端层”、“栈存储池层”与“异步调度器层”四层组件之间的职责边界与可替换性：

| 架构层次 | 核心职责 | 是否可独立替换 | 典型依赖关系 |
|---|---|---|---|
| **路由层（Evidence / Dynamic Lookup）** | 按完整操作实例与 occurrence 定位 handler 入口及环境 | 由编译器与协议生成，支持静态直传与显式动态路由 | 不依赖具体控制后端或调度器 |
| **控制后端层（Control Backend）** | 栈帧上下文保存/切换、尾恢复、限定边界与隐藏中止展开 | 可替换（兼容同一有栈调用约定的后端共享同一主体机器码） | 通过协议向栈存储池领取与归还地址稳定的 `StackSlot` |
| **栈存储池层（`StackPool`）** | 分配、对齐、保护页/栈界校验、来源记录与回收栈槽 | 完全可替换（`GuardedStackPool`、`BoundedStackPool` 或用户 `unsafe impl StackPool`） | 仅依赖分配器/操作系统虚拟内存原语，**不依赖异步调度器** |
| **异步调度器层（Runtime）** | 任务队列、`.await` 挂起登记、完成唤醒、结构化并发取消 | 完全可替换（单线程事件循环、多线程工作窃取、嵌入式静态调度器） | 内部可封装 `StackPool`，复用下层控制后端完成挂起与恢复 |

### 显式栈池实例

池化控制后端的存储供应遵循**显式选择、可封装复用、来源固定**三条核心原则：

1. **独立同步使用 `.use(pool)`**：当程序只需要同步限定 continuation（如生成器或协作状态机）而不涉及异步 I/O 时，通过 `.use(pool)` 显式接入选定的栈池实例。`pool` 经由处理协议向安装范围内的所有捕获边界提供执行存储，无需每一层中间函数都手动在普通参数列表中转发一个 `pool` 参数。不同的安装可以复用同一个 `pool` 实例，也可以各自选用不同的 `pool` 实例，各自均须遵守对应后端的 ABI 与并发访问契约。
2. **异步 Runtime 封装栈池 `.use(runtime)`**：异步 `runtime` 可以在内部封装自己的 `stack pool`，并通过自身处理协议统一供应执行存储。此时使用者只需在入口处写 `.use(runtime)`，即可同时取得任务调度与栈存储服务，既不必重复再写 `.use(pool)`，也无需了解内部栈池的构造细节；由该 `runtime` 全权承担所封装栈池的供应与存活契约。
3. **职责可组合但不捆绑**：栈池只管分配、保留与回收；runtime 另行负责工作调度、等待队列与唤醒。两者在异步场景中通过封装组合，而在纯同步 continuation 场景中保持彻底解耦。
4. **每段栈永久记录来源池**：一个 continuation 持有的每一段执行栈都永久保存当初分配它的来源池实例。即便该 continuation 逃逸并在另一个安装了不同栈池的作用域中被恢复，**恢复点只重新供应外层效应入口，绝不改变已分配栈段的归属池**；此后新建的内层控制边界使用新作用域选定的池，而原有各段栈在完成清理后各自精准归还其原始来源池。当一次捕获跨越多个池化边界时，链表上的每一段栈分别保留各自的来源记录。
5. **池存活覆盖全部未归还栈与逃逸 Continuation**：栈池实例的有效生命周期必须覆盖它所分配出的全部尚未归还的栈槽及其关联环境依赖。当 continuation 逃逸出 `.use(pool)` 词法作用域时，它对来源池的存储依赖一并保留，编译器绝不允许在恢复权尚未消费完之前先销毁其来源池。
6. **恢复点刷新外层 Evidence、禁止陈旧缓存**：保存在 continuation 内部的 handler 关系随恢复自动重装；而边界之外的外层 evidence 必须在恢复点重新取得。主体机器码**绝不能**跨越一个可挂起调用点继续缓存恢复前早已失效的外层入口指针，而普通局部变量值、固定对象依赖与已分配栈槽的来源池身份则各自保持不变。

### 跨语言边界（C ABI 与 C 帧屏障）

Flurry 与外部 C 代码互操作时遵循严格的双边契约：

1. **导出 C ABI 函数效应行为空**：任何标注了 `^attrs.abi(.c)` 的导出入口，其签名允许的效应行**必须为空**（C 调用方既不懂得也不可能传递 Flurry 的 handler evidence）。若实现逻辑内部需要使用效应，必须在 Flurry 包装层内部安装并完全消去相应处理器，再向 C 返回符合 C ABI 的纯值结果。此外，目标平台 pipeline 还会核验其他目标级 ABI 限制（例如寄存器/聚合传递规则），空效应行只是合规前提之一而非全部条件。
2. **挂起区内的 C 帧允许恢复、严禁放弃**：当 Flurry 代码调用外部 C 函数、C 函数又回调 Flurry 代码并在此处触发 continuation 捕获时，被捕获的执行链中可能夹杂着未知的外部 C 栈帧。Flurry 允许该 continuation **被挂起并在随后原样恢复**（恢复后安全返回 C 帧继续执行），但**严禁对其进行放弃（abandon）**——因为运行时无法得知 C 栈帧上持有哪些外部锁、堆内存或句柄。若编译器无法静态排除对含 C 帧区域的放弃路径，必须在跨 C 边界调用处维护运行时 C 帧屏障；一旦实际放弃展开触及 C 帧屏障，立即触发确定性 trap，绝不静默跳过外部 C 帧。

下表总结 C ABI 交互中的四类边界情形与合规要求：

| 跨语言边界情形 | 允许性 | 强制契约与运行时动作 |
|---|---|---|
| `^attrs.abi(.c)` 函数签名含非空效应行 | **静态拒绝** | 必须先在 Flurry 包装层内部安装 handler 彻底消去全部效应 |
| `^attrs.abi(.c)` 函数内部调用效应函数并在返回前完全处理 | **允许** | 包装函数在自身栈帧初始化局部 `%flurry.ctx`，对外保持纯 C ABI |
| Flurry → 外部 C 函数 → 回调 Flurry 触发挂起并在随后恢复 | **允许** | 跨 C 调用处压入 `CBarrierNode`，恢复时安全返回 C 帧继续执行 |
| 放弃包含 `CBarrierNode` 的挂起 continuation | **禁止（运行时确定性 trap）** | OSDCU 展开触及 `CBarrierNode` 立即 trap，防止静默泄漏外部 C 资源 |

## 常见示例

### 示例一：表面同为 `u32` 结果，底层属于三种互不兼容的 ABI

~~~flurry
effect read_number() -> u32;

^attrs.effects.direct_passing
effect installed_number() -> u32;

effect captured_number(catch continuation: builtin.Continuation) -> u32;

fn direct() -> #[read_number] u32 { read_number()# }
fn installed() -> #[installed_number] u32 { installed_number()# }
fn captured() -> #[captured_number] u32 { captured_number()# }
~~~

三个函数的最终返回值类型虽然都是 `u32`，但它们的调用约定截然不同：`direct` 每次请求同步调用入口函数并传入环境；`installed` 在安装阶段一次性求值，函数内直接读取槽值/隐式参数；`captured` 许可控制后端保存剩余计算并构造一次性恢复权。三者的入口绝不能擦除为同一种裸函数指针互换使用。

### 示例二：C ABI 边界包装——内部消去效应后对外呈现空效应行

~~~flurry
effect configured_limit() -> u32;

fn limit_times_two() -> #[configured_limit] u32 {
    let limit = configured_limit()#;
    limit * 2u32
}

^attrs.abi(.c)
pub fn exported_limit() -> u32 {
    limit_times_two()# {
        configured_limit() => 8u32,
    }
}
~~~

`exported_limit` 对 C 调用方暴露完全干净的 `uint32_t exported_limit(void)` 契约，返回 `16`。所有效应路由与处理均封闭在 Flurry 包装层之内，C 侧无需感知任何 evidence 参数。

### 示例三：纯同步显式栈池 `.use(pool)`（零异步运行时依赖）

以下片段假设 `pool` 是使用者预先构造并满足池化控制协议的同步栈池实例：

~~~flurry
effect pause(catch continuation: builtin.Continuation);

fn work() -> #[pause] u32 {
    pause()#;
    42u32
}

test sync_pool_without_runtime {
    let result = (work()# {
        pause(continuation) => { resume; },
    }).use(pool);

    println("{}", result);
}
~~~

输出 `42`。整个过程只需显式供应同步栈池 `pool`，handler 立即尾恢复主体并在完成后归还栈槽，完全不需要创建异步 `runtime`、任务对象或事件循环。

### 示例四：跨多池化边界捕获与来源归还示意图

以下是内部执行链与存储归属示意（非公开结构体或库 API）：

~~~text
调用栈 S0：安装 H_outer
    │
栈槽 S1（来源 pool_outer）：运行 H_outer 的主体，安装 H_inner
    │
栈槽 S2（来源 pool_inner）：运行 H_inner 的主体，发起请求命中 H_outer

捕获：K 持有 S1…S2 的完整执行链与内部处理关系（含 H_inner）
处理：在 H_outer 的限定边界之外执行 H_outer 的处理分支
恢复：接入本次恢复调用方的返回接收位置，重装 H_inner，从恢复点刷新外层入口，向请求交付 Y
完成：将最终结果 B 交回本次恢复位置，兑现全部清理后将 S2 归还 pool_inner、将 S1 归还 pool_outer
~~~

`pool_outer` 与 `pool_inner` 既可以是同一个栈池实例，也可以是两个独立的兼容实例。调度器只是在这一控制原语之上决定“哪一个恢复权何时运行”，同步控制后端本身完全独立于调度器。

### 示例五：反例——持有未消费线性资源跨越无必返回保证的效应（`E7409`）与合法对照

~~~flurry
-- 假设 TxHandle 为线性资源类型（须显式 commit/rollback，不可隐式丢弃）
effect log_event(code: u32);

^attrs.effects.direct_passing
effect trace_level() -> u32;

fn bad_linear_across_effect(tx: TxHandle) -> #[log_event] void {
    -- 报告 E7409：log_event 为普通 direct 效应且无必返回保证，
    -- 处理器可能提前中止，导致 tx 无法执行后续显式消费
    log_event(1u32)#;
    tx.commit();
}

fn ok_linear_across_direct_passing(tx: TxHandle) -> #[trace_level] u32 {
    -- 合法：trace_level 是 direct_passing，读取已就绪槽位绝不会挂起或中止
    let level = trace_level()#;
    tx.commit();
    level
}
~~~

在 `bad_linear_across_effect` 中，跨越普通 `direct` 效应持有未消费的 `tx` 触发 `E7409`；而在 `ok_linear_across_direct_passing` 中，读取 `^attrs.effects.direct_passing` 槽不引入挂起或中止边，因此合法通过。若确实需要记录日志，应当先消费 `tx`（或将 `tx` 的所有权移交给操作）后再发起可能中止的效应请求。

### 示例六：反例——C ABI 导出函数携带非空效应行与逃逸池悬垂

以下两类越界写法均被静态检查器拦截：

~~~flurry
effect read_cfg() -> u32;

-- 非法示例 1：^attrs.abi(.c) 入口不允许向外暴露效应行
^attrs.abi(.c)
pub fn bad_c_export() -> #[read_cfg] u32 {
    read_cfg()#
}
~~~

同样，在显式栈池使用场景中，由于 `StackPool.acquire_stack` 的签名为：

~~~flurry
fn acquire_stack(*self, min_bytes: usize) -> &self !StackPoolErr StackSlot;
~~~

其返回的栈槽携带对来源池 `&self` 的可达性依赖。若函数在局部作用域创建临时栈池 `local_pool`，使用 `.use(local_pool)` 捕获了一个 continuation `k`，并试图把 `k` 返回到 `local_pool` 已经被销毁的外层作用域，验证器会直接报可达性逃逸错误——防止恢复或归还栈槽时访问悬垂栈池。

## 与 Rust / Zig / C / C++ 的关键差异

Rust、Zig、C 与 C++ 均可以通过显式回调结构体或第三方协程/纤程库构造某种控制后端，但它们缺乏语言级统一的效应 ABI 契约，各库之间的调用约定与栈帧元数据往往互不兼容。在异常与错误机制的对照上：

- [C++ 异常展开](https://eel.is/c++draft/except)与 Flurry 的隐藏中止通道都会沿调用链触发资源析构清理，但 C++ 异常是用户可通过 `catch` 截获的常规错误/控制通道，而 Flurry 的隐藏中止通道严格服务于 continuation 放弃与结构化取消，永不进入用户错误分支；
- [Rust `Result`](https://doc.rust-lang.org/std/result/) 与 Zig error union 则更接近 Flurry 独立于效应之外的 `!E T` 错误返回 ABI。

## 运行时实现设计引导

### 逻辑入口描述

在运行时模型中，一个完整的逻辑处理入口需要能够识别以下七项要素：操作身份、occurrence 层次、处理分支环境、外层路由指针、限定边界标识、所选控制后端以及协议供应的存储池实例（可来自独立 `pool` 或 `runtime` 封装）。同时，每段已分配执行栈独立保存其来源池句柄与归还回调。**这是一张逻辑视图而非僵化的胖结构体要求**——对于某类 ABI 不使用的字段（例如直接处理无需栈池、direct passing 无需分支函数指针），后端可以完全消去。

调用约定层面：
- **直接路径**：将 `perform` 降码为经由入口调用处理函数并返回 `Y`；
- **可捕获路径**：入口桩（trampoline/stub）按目标机器 ABI 保存必要寄存器状态并切出至限定边界外的分支；恢复时，入口桩对主体表现为正常带回 `Y` 并继续后续指令；
- **隐藏中止通道**：调用约定必须允许内部中止沿退出调用链可靠传递，它可以采用独立控制状态字或约定返回通道，但绝不能编码为 `Y` 的某个未声明变体。

### 池化执行算法（八步闭环）

1. **按需领栈**：安装需要捕获能力的边界时，从协议供应的栈池实例领取地址稳定的执行栈，记录来源池句柄并建立完成与清理出口；纯直接处理边界只需维护逻辑入口，无需单独领栈。
2. **主体执行**：在所选执行栈上运行被处理主体。
3. **挂起捕获**：触发捕获请求时定位目标限定边界，保存当前机器状态，将边界内的整条执行链打包移交给新构造的单次恢复权。
4. **边界外执行与恢复重接**：在边界外运行处理分支；恢复时将本次恢复调用方的返回槽接入该恢复权，并按恢复点上下文刷新外层供应槽。
5. **尾/非尾分轨切入**：尾恢复先完成当前分支局部清理再直接切入保存的计算；非尾恢复保留等待 `B` 的分支帧后继。
6. **正常完成交付**：主体正常退出限定边界时，经过正常结果转换（若 `A != B`），把最终结果 `B` 写入本次恢复接收位置。
7. **放弃隐藏中止**：恢复权被放弃时切入隐藏中止路径，逐帧执行活跃资源清理，实时核验 C 帧屏障，到达限定边界精确停止。
8. **滞后安全归还**：仅当确认全部恢复权、内部借用与环境依赖均已彻底终结后，才把各段不再存活的栈槽依次归还其原始来源池，并随后释放存储池依赖。

**逃逸防悬垂禁令**：逃逸出原安装作用域的 continuation 绝不能继续把早已退出的原安装者栈地址当作结果返回位置；每次恢复都必须动态绑定本次恢复调用方的新接收槽，且被保留的 handler 环境必须具有合法的存活 owner。

### 状态迁移与复杂度边界

每份恢复权只能在**持有、运行、转交、清理、完成**五态间按协议合法迁徙。恢复与放弃互斥竞争同一消费权，后端必须确保同一执行栈绝不会在同一时刻被两个执行流并发运行。

性能特征方面：当控制链端点已知时，栈链的拆离与拼接只需常数次（`O(1)`）指针操作；但完整端到端开销仍应如实计入四部分——动态路由搜索可能与活跃边界链长相关、资源清理与挂起帧上活跃 `Drop` 数量成正比、协议外围封装开销以及栈池扩容可能引发的操作系统页映射调用。

栈容量保护方面：栈槽耗尽或栈溢出必须进入后端声明的失败/保护路径，绝不能静默覆写相邻栈槽。保留大块虚拟地址空间、按需提交物理页以及批量延迟回收均属于可选的后端存储优化策略，用户程序不得依赖固定的物理页提交数。

### `StackPool` 安全与栈界契约（DR-0018 选项 1）

为同时保证显式栈池 `.use(pool)` 的零额外运行期开销与内存安全，栈池协议遵循四项强制契约：

1. **`pub unsafe trait StackPool`**：`StackPool` 是 `unsafe trait`（与 `Allocator`、`Send`/`Sync` 一致），实现者须在 `unsafe impl StackPool` 处承诺交付的 `StackSlot` 独占、对齐、在归还前保持有效，并满足溢出保护或契约栈界。
2. **`&self` 存活可达性**：`acquire_stack(*self, min_bytes: usize) -> &self !StackPoolErr StackSlot` 必须声明 `&self` 可达性依赖，由验证器静态阻止 `.use(pool)` 产生的栈槽或逃逸 continuation 活过其来源池（若需脱离当前作用域存活，须使用 `'static` 或共享所有权池句柄）。
3. **`BoundedStackPool<slot_bytes>` 栈界证明与过渡门禁**：无硬件保护页的密集堆 Slab 栈池仅在后端可给出机器级保守栈帧上界证明（计入寄存器溢出、ABI 保存区与对齐裕量，并排除无界递归与未绑定间接调用）且 `.use(pool)` 核验 `machine_stack_bound(comp) <= slot_bytes` 时方可在安全区构造；在后端机器级栈界证明落地前，无保护页 `BoundedStackPool` 构造函数保持为 `unsafe fn`。
4. **`GuardedStackPool` 保护页硬保证**：`GuardedStackPool` 必须通过操作系统页映射建立 `PROT_NONE` 硬件保护页；在目标平台或自定义 `Allocator` 无法建立真实保护页时，必须返回 `StackPoolErr.GuardPageSetupFailed`，绝不静默降级为无保护页堆分配。

下表汇总两种标准栈池实现的安全保证模型与适用场景对比：

| 栈池形态 | 溢出保护机制 | 安全区构造条件 | 典型适用场景 |
|---|---|---|---|
| **`GuardedStackPool`** | 操作系统虚拟内存映射 + 硬件 `PROT_NONE` 保护页（失败返回 `StackPoolErr.GuardPageSetupFailed`） | `safe` 构造；绝不静默降级为无保护页堆分配 | 通用服务端并发、含深递归或动态间接调用的任务栈 |
| **`BoundedStackPool<slot_bytes>`** | 密集堆 Slab 槽 + 后端机器级保守栈帧上界静态证明（计入溢出区、ABI 保存区与对齐裕量） | 后端证明落地且 `.use(pool)` 核验 `machine_stack_bound(comp) <= slot_bytes` 后开放安全构造；过渡期内保持 `unsafe fn` | 极致高密度百万级协程、受限地址空间与无 MMU/保护页开销场景 |

## 编译器实现引导

1. **完整保留 ABI 元信息**：贯穿类型检查、泛型实例化与类型擦除全过程保留操作类别、属性与完整 ABI 描述，杜绝信息丢失。
2. **Evidence 与池实例接线**：依据允许行与 occurrence 构建 evidence，通过协议获取所选控制后端与栈池实例，静态验证供应完备性与池存活覆盖。对动态路由入口同步保留签名检查与查找失败契约。
3. **禁止跨挂起点缓存陈旧外层入口**：在可挂起调用点准确规划活跃状态保存，并禁止把需要按恢复点重绑的外层 evidence 缓存在跨越挂起点的寄存器或栈槽中。
4. **多出口控制边与清理图复用**：分别建立正常完成、显式非局部退出（`return`/`break`/`continue`）与隐藏中止三条独立控制边；复用局部资源清理图时保持各自最终目标不混淆。
5. **尾恢复机器级验证**：验证语言级 `resume` 生成的机器码确实不遗留任何仅用于等待本次恢复的冗余分支帧。
6. **后端调用约定一致性检查**：对混用或对接的不同控制后端核验共同调用约定；不兼容时要求显式适配层或直接拒绝，绝不静默重解释机器寄存器状态。
7. **外部帧屏障与目标 Pipeline 交接**：完整保留 C 帧屏障以及目标平台所需的调用约定与栈界元数据，交付下游目标 pipeline 执行机器级合规核验。
8. **链接前终态自检**：在生成代码中强制校验结果返回槽、恢复接收位置、各段栈的来源池句柄及环境存活证明；任何未完成交付验证的目标代码均不得进入链接阶段。

### LLVM host 的 Zero-TLS 执行上下文与 OSDCU 展开

当前 LLVM host 后端已全面采用 **Zero-TLS 参数化 Evidence Passing** 与 **OSDCU（Out-of-Stack Drop-Chain Unwinding，跨栈直链冷态展开）**架构（详细设计见 [Proposal 0004](../proposal/0004-zero-tls-effect-abi-and-osdc-unwinding.md)）：

- **零 TLS 硬约束**：编译器与 `flurry_cont_rt` 运行时库不发射任何与效应或续体相关的 ELF TLS 全局变量（0 个 `_FL_eff_*`、0 个 `__flurry_direct_abort_flag`、0 个 `flurry_*` TLS）。全部 4 类效应（`DirectPassing`、`Direct`、`Capturing`、`Async`）均通过显式函数参数或闭包/捕获体环境结构参数化传递，天然兼容跨纤程迁移、无锁多实例与嵌入式无 TLS 环境。
- **隐式执行上下文 `ptr %ctx`（`%flurry.ctx`）**：对含 `Capturing`/`Async` 效应、存在跨可中止调用点的活跃 `Drop` 或可能触发 Abort 的函数，后端通过尾随隐式参数 `ptr %ctx` 传递栈宿主/任务宿主的 `%flurry.ctx` 结构（内含 `drop_chain_head`、`active_cont`、`stack_pool`、原子 `state_flags`、`abort_payload`、`ev_head` 等字段）；对于效应行为空且满足纯叶子 / `NO_TRAP_OR_UNWIND` 条件的函数，后端保持原生极简机器 ABI，完全不传递 `%ctx`。
- **OSDCU 零热路径污染**：所有 Flurry 函数均标注 LLVM `nounwind`，正常调用点之后**零控制字轮询、零展开分支指令**。仅当函数静态存在跨越可挂起或可中止调用点的活跃 `Drop` 局部量时，才在自身栈帧分配 32B 侵入式 `DropNode` 与紧凑 `DropFrame`（仅包含需要析构的局部量、活跃位标志与运行时 allocator 环境指针），并将具体析构逻辑整体外提至 `.text.unlikely` 段的 `coldcc` 冷态 thunk 中；跨越 C ABI 外部调用时压入 `CBarrierNode`。
- **统一外层栈 `S0` 跳帧展开**：放弃/取消挂起 continuation（`flurry_cont_abort`）与新型中止（`flurry_abort_enter`）统一在外层宿主栈 `S0` 上沿 `drop_chain_head` 链表直接跳帧调用冷态 thunk——**零上下文切换即可跳过全部不含 `Drop` 的中间栈帧**。在 `STATE_UNWINDING_CANCEL` 状态下自动屏蔽重复取消以支持异步清理逻辑安全完成；一旦触及 `CBarrierNode` 或发生 `STATE_UNWINDING_ABORT` 重入，立即触发确定性 trap。
- **逃逸来源池句柄按值保活**：`.use(pool)` 通过当前 `%flurry.ctx` 传递栈池 vtable，而分配出的每个 `%flurry.cont` 对象都在内部按值拷贝 `{ acquire, release, ctx }` 池回调三元组，确保即便 continuation 逃逸出原 `.use(pool)` 词法作用域，在最终释放并归还栈槽时仍持有完整有效的来源池句柄。
- **C ABI 边界支持现状**：跨 C 边界的包装函数在自身栈帧初始化局部 `%flurry.ctx`，并在调用外部 C 函数前压入 `CBarrierNode`，完成后交付符合 C ABI 的返回值。当前 host 后端已支持空效应行、无隐式环境的具体 C 函数，以及整数、布尔、浮点、数据指针与 `void` 的完整表示；复合聚合类型（`struct`/`union`）的目标平台 C ABI 分类规则仍在持续接入中。

#### Zero-TLS `%flurry.ctx` 与 OSDCU 展开数据流总览

下表列出 LLVM host 后端中 `%flurry.ctx` 各核心字段与 OSDCU 节点的职责分工，便于实现者与调试器快速核对机器级 ABI：

| 结构 / 字段 | 职责与访问模式 | 零热路径开销设计要点 |
|---|---|---|
| `%flurry.ctx.drop_chain_head` | 侵入式 `DropNode` 链表头，串联当前执行流上跨挂起/中止点存活的析构帧 | 仅静态存在跨可中止点活跃 `Drop` 的函数才压栈/弹栈 32B `DropNode`；普通无 `Drop` 函数零开销跳过 |
| `%flurry.ctx.active_cont` | 指向当前正在运行的 `%flurry.cont` 句柄（外层宿主栈 `S0` 上为空） | 协助定位限定边界与栈归属，不依赖 ELF TLS |
| `%flurry.ctx.stack_pool` | 当前作用域 `.use(pool)` / `.use(runtime)` 供应的栈池 vtable 指针 | 分配新栈槽时将 `{ acquire, release, ctx }` 按值拷贝进 `%flurry.cont` 实现逃逸保活 |
| `%flurry.ctx.state_flags` | 原子状态字，区分正常执行、`STATE_UNWINDING_CANCEL` 与 `STATE_UNWINDING_ABORT` | 取消展开中屏蔽重复取消以支持异步清理；中止重入立即触发确定性 trap |
| `%flurry.ctx.abort_payload` | 内部中止载荷槽 | 与用户 `!E T` 返回通道彻底物理隔离 |
| `%flurry.ctx.ev_head` | 动态路由或跨边界转发所需的 evidence 链头 | 静态已知入口直接经函数参数传递，避免链式查找 |
| `DropFrame` + `coldcc` thunk | 紧凑保存活跃 `Drop` 局部量、活跃标志位与运行时 allocator 环境指针 | 全部析构代码外提至 `.text.unlikely`，保持主路径全 `nounwind` 且零指令缓存污染 |
| `CBarrierNode` | 跨 C ABI 外部调用压入 `drop_chain_head` 的屏障节点 | 正常返回时弹出；OSDCU 展开命中时确定性 trap |

#### 后端合规核对清单

1. 检查目标二进制的符号与重定位表，确认 0 个 `_FL_eff_*`、0 个 `__flurry_direct_abort_flag`、0 个 `flurry_*` TLS 段符号；
2. 确认所有纯叶子函数及 `NO_TRAP_OR_UNWIND` 且空效应行函数未携带隐式 `ptr %ctx` 参数；
3. 确认正常调用点后不存在针对控制字的条件跳转轮询指令，且全部 Flurry 函数携带 `nounwind` 属性；
4. 确认跨多个 `pool` 边界捕获并逃逸的 `%flurry.cont` 在恢复完成与放弃清理两条路径上均将各段栈槽精准归还其原始来源池。

#### 不同函数类别的 LLVM Host 降码 ABI 对照表

下表总结编译器为不同效应与析构特征的函数所生成的精确机器签名与栈帧布局，便于跨 crate / 后端验证保持一致：

| 函数静态特征 | 是否传递尾随 `ptr %ctx` | 是否生成 `DropNode` / `DropFrame` | Evidence 传递方式 | 正常调用点后热路径开销 |
|---|---|---|---|---|
| **纯叶子 / `NO_TRAP_OR_UNWIND` 且空效应行** | 否（原生极简 C/Fast ABI） | 否 | 无 | 零额外指令 |
| **仅含 `DirectPassing` 效应、无跨挂起点 `Drop`** | 否（除非自身可能触发 Abort） | 否 | 按普通值参数/寄存器直传已就绪槽值 | 零额外指令（直接读参） |
| **仅含 `Direct` 效应、无跨可中止点 `Drop`** | 视下游可中止/Abort 需求决定 | 否 | 经显式函数参数传入 `(fn_ptr, env_ptr)` | 零控制字轮询，直接调用返回 `Y` |
| **含 `Direct`/`Capturing`/`Async` 且存在跨可中止点活跃 `Drop`** | 是（尾随 `ptr %ctx`） | 是（栈上 32B `DropNode` + 紧凑 `DropFrame`，`coldcc` thunk 位于 `.text.unlikely`） | 参数化传递 evidence / `%flurry.ctx.stack_pool` | 全 `nounwind`，零展开分支与热路径指令污染 |
| **跨外部 C ABI 调用的包装函数** | 局部在自身栈帧初始化 `%flurry.ctx` | 调用外部 C 前压入 `CBarrierNode`，返回后弹出 | 包装层内部完全消去效应，对外效应行为空 | 仅跨边界一次节点压/弹，无 TLS 访问 |

#### OSDCU 跨栈直链展开伪代码示意

当挂起的 continuation 被放弃（`flurry_cont_abort`）或触发新型中止（`flurry_abort_enter`）时，运行时在外层宿主栈 `S0` 上直接沿 `drop_chain_head` 执行如下确定性清理循环：

~~~text
osdc_unwind_to_boundary(ctx, target_boundary, mode):
    if mode == ABORT and (ctx.state_flags & STATE_UNWINDING_ABORT):
        deterministic_trap()                 // 严禁 Abort 期间重入 Abort
    enter_unwind_state(ctx, mode)            // CANCEL 态屏蔽重复取消以保护异步清理
    node = ctx.drop_chain_head
    while node != target_boundary:
        if node.kind == C_BARRIER:
            deterministic_trap()             // 禁止放弃越过外部 C 栈帧屏障
        if node.kind == DROP_NODE:
            next = node.prev
            ctx.drop_chain_head = next
            call_coldcc(node.drop_thunk, node.drop_frame)
            node = next
    leave_unwind_state(ctx, mode)
~~~

这一设计实现了三个关键工程目标：
1. **零栈切换跳帧**：全部不含活跃 `Drop` 的中间栈帧甚至不在链表中出现，直接跳过；
2. **冷热代码物理隔离**：所有析构逻辑以 `coldcc` 存放在 `.text.unlikely`，正常执行热路径的分支预测器与 L1 指令缓存不受任何清理代码干扰；
3. **跨栈多池来源安全**：链上每个节点的清理结束后，关联的 `%flurry.cont` 通过其内部按值保活的 `{ acquire, release, ctx }` 三元组把每一段栈槽归还原始来源池，彻底摆脱任何线程局部全局状态。

#### 典型诊断与运行时故障对照表

| 触发阶段 | 诊断码 / 行为 | 触发原因 |
|---|---|---|
| **静态类型/资源检查** | `E7409` | 持有未消费的线性资源跨越无必返回保证的 `direct`/`capturing`/`async` 效应或未约束开放效应行 |
| **静态接口/ABI 检查** | C ABI 效应行非空拒绝 | `^attrs.abi(.c)` 导出函数未在内部包装层彻底消去效应行 |
| **静态可达性检查** | `&self` 存活逃逸拒绝 | 基于 `.use(pool)` 捕获的 `StackSlot` 或 continuation 逃逸出其来源池 `pool` 的生命周期 |
| **运行时栈池初始化** | `StackPoolErr.GuardPageSetupFailed` | `GuardedStackPool` 无法在当前平台或自定义分配器上建立真实 `PROT_NONE` 硬件保护页（绝不静默降级） |
| **运行时 OSDCU 展开** | 确定性 trap | 放弃展开越过 `CBarrierNode`，或在 `STATE_UNWINDING_ABORT` 状态下发生 Abort 重入 |

#### 动态路由与静态 Evidence 的对比与协同

尽管 Flurry 默认以静态参数化 evidence 实现零搜索路由，但在需要跨越类型擦除边界（例如 `dyn` 接口或插件边界）时，动态路由仍作为合法机制协同工作。两者在语义契约上完全一致，仅在查找时机与数据结构表示上存在分工：

| 对比维度 | 静态参数化 Evidence | 显式动态路由（`ev_head`） |
|---|---|---|
| **路由定位方式** | 编译期确定槽位，运行时经函数参数或闭包环境直接传递入口指针 | 沿当前活动上下文 `%flurry.ctx.ev_head` 匹配完整操作身份与 occurrence 层次 |
| **handler 对象是否可动态构造** | **可以**；evidence 指针在运行时指向具体已构造对象，不要求编译期常量 | **可以**；支持运行时动态装配的处理器链 |
| **同名外层环境契约** | 进入分支前切换到外层 evidence，绝不回环进入自身 | 遍历时严格跳过当前分支层，保持与静态路由相同的 occurrence 层次语义 |
| **缺失入口处理** | 静态类型检查直接拒绝，绝不退化为未检查动态搜索 | 仅在显式声明的动态供应协议下允许按明确失败契约处理 |
| **时间复杂度** | `O(1)` 直接取参/调用 | 与当前活动边界链长成正比，仅用于真正需要动态分派的边界 |

#### 多池嵌套下的存储生命周期与归还时序

当捕获链跨越外层 `pool_a` 与内层 `pool_b` 两段栈槽，且恢复发生在一个使用第三池 `pool_c` 的外部作用域时，后端与运行时必须严格遵循如下生命周期不变量：

~~~text
阶段 1（安装与捕获）：
  H_outer 安装于 .use(pool_a) ─► 分配 S1（内部记录 release_a, ctx_a）
  H_inner 安装于 .use(pool_b) ─► 分配 S2（内部记录 release_b, ctx_b）
  捕获形成 K（同时携带对 pool_a 与 pool_b 的 &self 存储存活依赖）

阶段 2（逃逸到 .use(pool_c) 作用域并恢复）：
  恢复点重装 H_inner 并刷新外层 evidence
  若恢复后主体再新建内层捕获边界 H_deep ─► 从 pool_c 分配 S3（记录 release_c, ctx_c）
  但 S1 与 S2 的来源记录保持 pool_a、pool_b 绝对不变

阶段 3（完成或放弃清理）：
  1. 完成所有活跃 DropNode 析构与结果 B 写回
  2. 按段分别归还：S3 ─► pool_c，S2 ─► pool_b，S1 ─► pool_a
  3. 至此才解除对 pool_a、pool_b、pool_c 的存活借用约束
~~~

这种按段自描述来源的设计确保了：
- 任意数量的独立栈池可以在同一线程和同一调用树中共存，互不串池；
- 逃逸 continuation 无需依赖任何线程全局池指针，完整贯彻 Zero-TLS 架构原则；
- 静态可达性检查与运行时按值拷贝的 `{ acquire, release, ctx }` 三元组形成编译期与运行期双重防线，既阻止池悬垂，又保证跨作用域归还路径零查找开销。

#### 目标 Pipeline 合规边界

对于面向 GPU、嵌入式裸机或 WebAssembly 等非标准 host 目标的编译管线，本篇定义的逻辑效应 ABI 与目标 pipeline 的职责明确划分如下：

1. **前端与中端共享统一契约**：操作类别、允许行、occurrence 层次、`E7409` 线性跨界约束与 `inline effect` 联合展开规则在所有目标上完全一致；
2. **目标 Pipeline 裁决机器级能力**：目标平台若不支持有栈上下文切换或操作系统硬件保护页（例如无 MMU 嵌入式核或 GPU 核函数），目标 pipeline 必须在机器级合规检查阶段明确拒绝未消除的 `capturing` 边界或 `GuardedStackPool`，而不能静默生成不安全的栈切换或无保护页堆分配；
3. **封闭展开与静态可证路径优先**：在受限目标上，开发者仍可安全使用 `!E T` 错误结果、direct passing、封闭消除后的 `inline effect` 以及满足后端机器级栈界证明的 `BoundedStackPool`。

| 目标类型 | `!E T` / Direct / Direct Passing | 封闭消除的 `inline effect` | `BoundedStackPool`（有栈界证明） | `GuardedStackPool`（硬件保护页） |
|---|---|---|---|---|
| **通用桌面 / 服务端 Host** | 完整支持 | 完整支持 | 支持（过渡期 `unsafe fn`） | 完整支持（OS `PROT_NONE` 页） |
| **无 MMU 嵌入式目标** | 完整支持 | 完整支持 | 支持（满足保守栈界证明） | 返回 `GuardPageSetupFailed` 或目标拒绝 |
| **GPU / 异构计算核目标** | 支持符合目标规则的子集 | 支持（展开后无动态调度） | 视目标调用栈能力而定 | 目标 pipeline 静态拒绝 |

#### 跨模块独立编译与 ABI 版本兼容要求

当调用方与被调用方分布在不同包或独立编译单元中时，二者通过效应签名达成的二进制契约必须满足三项稳定性条件：

1. **操作顺序与类型实参规范化**：同一效应行在不同编译单元中按归一化后的操作身份与 occurrence 顺序生成一致的参数槽映射，不因导入顺序或别名变化导致调用约定错位；
2. **`ptr %ctx` 传递判定完全由公开签名推导**：下游调用方仅凭被调用函数的公开签名与目标契约即可确定是否需要追加尾随 `ptr %ctx`，无需窥视被调用函数体内部细节；
3. **跨库控制后端兼容**：只要两个控制后端库遵循同一栈切换寄存器保存集、限定边界帧标记以及 OSDCU `DropNode` 内存布局，已编译的 Flurry 主体机器码无需重新编译即可在调用点按需切换后端实例。

综上，Flurry 将语言级效应语义与机器级控制存储分层解耦，使得同一份效应抽象既能在服务端支撑高密度 Zero-TLS 协程，也能在受限硬件目标上经由静态约束与联合展开安全落地。
