# 限定 continuation 与单次恢复

**语言：** [English](../../../../docs/algebraic-effect-and-delimited-continuation/multi-prompt-delimited-continuation.md) · 简体中文

## Intro

同步直接处理让函数把单次请求委托给外围 handler，但控制权在分支返回后立即交回请求点，调用栈始终呈线性嵌套。但在生成器（generators）、协作式协程、暂停/恢复状态机、用户态调度器以及可取消的并发任务中，handler 需要更强的控制能力：**暂停当前计算，把“从请求点到指定处理边界之间的剩余计算”打包保存为一个对象（即限定 continuation），再决定是立即恢复它、把它放进等待队列延迟恢复，还是直接放弃剩余计算并安全清理其占用的全部资源。**

Flurry 采用**多提示、单次恢复（multi-prompt, one-shot）的限定 continuation** 模型配合 **deep handler** 语义。所谓“多提示（multi-prompt）”，指程序可以同时嵌套多个不同的 handler 边界，每次效应请求精确捕获到所选 occurrence 对应的那一层边界，而非粗暴截取整个线程栈；所谓“单次恢复（one-shot）”，指每个 continuation 仅携带唯一一次恢复权，不可复制也不可重复恢复，从而天然兼容 Flurry 的仿射所有权与确定性资源清理。

## 语法

~~~text
catch_param -> catch parameter
algebraic_effect -> async? inline? effect id(parameter*) (-> result)? clauses?
case_arm -> pattern => (block | statement)
resume_statement -> resume expr? (while expr)?
~~~

关键语法约束如下：

- **声明端捕获许可**：在 `effect` 声明的参数列表末尾通过 `catch continuation: builtin.Continuation` 声明该操作**许可** handler 捕获剩余计算。
- **请求端只传普通实参**：调用方发起 `yield_number(value)#` 时，只需传递普通操作参数 `value`，**绝不**手动传入 `continuation`——该恢复权由控制协议在挂起时自动构造并交给 handler 分支。
- **处理分支端普通绑定**：handler 分支在对应参数位置使用普通模式绑定该恢复权（例如 `yield_number(value, continuation) => ...` 或丢弃它 `yield_number(value, _) => ...`），**不再**在分支模式中重复书写 `catch` 修饰符。
- **`resume` 语句**：在捕获分支中，`resume expr;` 向请求点交付操作结果 `Y` 并以尾恢复方式结束当前分支；当操作返回 `void` 时直接写 `resume;`。

## 正式定义

### 捕获许可与限定边界

1. **许可而非强制捕获**：操作声明中的 `catch` 参数授予 handler 捕获剩余计算的权限。调用者永远只供应普通操作实参；若某次安装使用了直接分支（不绑定 `catch` 位置），则按普通直接处理交付 `Y` 返回；若分支显式占用该 `catch` 参数位置（绑定具名变量或用 `_` 接收后丢弃），则按捕获协议运行。普通操作参数的个数、顺序与模式匹配规则不受 `catch` 参数影响。
2. **精确的多提示限定边界**：捕获的范围严格限定为“从当前 `perform` 请求点向上直到**所选 handler 安装边界**之间的执行链”，绝不是整个线程的任意剩余执行。当多层不同或同名 handler 嵌套安装时，请求的完整操作身份与 occurrence 层次唯一决定应当捕获到哪一层提示边界（prompt）。

下表概括同一操作在不同分支写法下的入口分轨判定：

| 操作声明形态 | Handler 分支写法 | 选定的入口类别 | 语义结果 |
|---|---|---|---|
| 未声明 `catch` 参数 | `op(x) => expr` | 直接处理 | 不允许捕获；分支交付 `Y` 返回调用点 |
| 未声明 `catch` 参数 | `op(x, k) => ...` | **静态拒绝** | 操作未授予捕获许可，多出的参数位置非法 |
| 声明了 `catch k: builtin.Continuation` | `op(x) => expr`（省略 `catch` 位置） | 直接处理 | 按操作结果 `Y` 直接返回，不构造 continuation |
| 声明了 `catch k: builtin.Continuation` | `op(x, k) => ... resume y;` | 捕获处理（尾恢复） | 捕获至选定边界；`resume y;` 消费 `k` 并以尾切换交付 `Y` |
| 声明了 `catch k: builtin.Continuation` | `op(x, _) => default_b` | 捕获处理（立即放弃） | 捕获后立即对 `_` 绑定的恢复权执行隐藏中止清理，交付 `B` |

### 三种结果类型与 Deep 恢复语义

检查可恢复 handler 时，必须严格区分三个独立的结果类型——操作结果 `Y`、主体正常完成结果 `A` 以及整个 handler 表达式最终输出 `B`。内部形式化类型关系如下：

~~~text
operation : X -> Y
body      : Comp(inner, A)
resume K  : Y -> Comp(outer, B)
branch    : (X, K) -> Comp(outer, B)
~~~

> **记号边界说明**：上述 `Comp`、`K`、`inner`、`outer` 仅作为类型系统内部规则的分析记号；公开的 `builtin.Continuation` 类型**不带有公开类型参数**。默认情况下，handler 透明保留主体结果（`B = A`）；若需要将正常结果从 `A` 变换为另一个类型 `B`，则正常完成路径也必须提供对应的转换，不能仅通过修改某个捕获分支的返回值类型来隐式改变 `B`。

Deep handler 的恢复行为遵循三条不变律：

1. **分支运行在选定边界之外**：处理分支 `branch` 执行于选定 handler 安装位置的外层环境（`outer`），因此在分支体内发出的同名请求会路由至更外层 handler，不会再次落入自身。
2. **恢复重装内部全部边界（Deep Re-installation）**：恢复 `K` 时，系统会自动把被捕获计算内部原有的全部 handler（包括转发请求时曾跨越的中间内层 handler）原样重新安装回去。因此，主体恢复后再次发出的同一操作请求仍由当前 handler 拦截，而不是脱离保护。
3. **外层入口从恢复点重绑，固定局部状态不变**：被捕获计算所依赖的**外层**效应入口（位于限定边界之外）在每次恢复时从**恢复点**的当前上下文重新供应；与此同时，主体栈帧中已经保存的普通局部变量值、固定对象身份及其可达性依赖保持原样，绝不会因为恢复点作用域里恰好有同名变量而被偷换。

### 尾恢复与非尾恢复

| 恢复形态 | 触发形式 | 栈帧与控制流契约 | 典型用途 |
|---|---|---|---|
| **尾恢复（Tail Resumption）** | 捕获分支内使用语言级 `resume expr;`（或 `resume;`） | 消费当前恢复权、交付 `Y` 并立即结束当前分支；**强保证尾切换**——分支在切入主体前先释放自身的局部帧责任，**绝不**残留一个只为等待本次恢复完成而存在的栈帧 | 生成器迭代、无栈增长的长序列 `yield` 循环、状态机步进 |
| **非尾恢复（Non-Tail Resumption）** | 通过封装底层能力的显式恢复操作（如 `unsafe` 恢复原语）接收本次恢复产出的整体结果 `B` 后继续执行后续代码 | 等待中的分支帧仍然存活以接收 `B` 并执行后续逻辑；反复递归地使用非尾恢复会合法地按需累积这些等待帧，因为它们承载着程序真实保留的后续计算 | 在恢复结果 `B` 之上做后处理包装（如 `resumed + 1u32`）、带后置汇总的遍历 |

### 单次消费、可达性逃逸、栈池归属与放弃清理

Flurry 在内存安全与资源确定性上对 `builtin.Continuation` 施以五条核心约束：

1. **严格单次使用（One-Shot / Affine）**：`builtin.Continuation` 既不是 `Copy`，也不实现 `Clone`。每次恢复或放弃操作都会消费该恢复权；如果恢复后的计算再次挂起，控制协议会交付一个**全新的** continuation 对象。
2. **基于可达性的逃逸判定**：允许 continuation 跨越源码中 handler 的词法安装作用域逃逸（例如存入异步调度队列或返回给调用者），只要静态可达性检查（`&e`）能够证明它运行所依赖的**栈存储、handler 环境对象与全部外部借用引用**在消费前持续有效。
3. **显式栈池实例与固定来源归属**：使用池化控制后端时，执行栈由处理协议供应的栈池实例分配——该实例既可由使用者通过 `.use(pool)` 独立接入，也可由已安装的 `.use(runtime)` 封装供应。continuation 永久保留对其已分配栈段的存储依赖；即使在另一个安装了不同池的作用域中恢复该 continuation，也不会改变已有栈段的分配来源。每段栈在完成清理后必须归还其原始来源池，来源池实例在其分配出的所有栈归还完毕前必须保持存活（详见[显式栈池实例](effect-abi.md#显式栈池实例)）。
4. **放弃（Abandon）与隐藏中止清理通道**：
   - 若持有者把 continuation 移入等待队列或其他容器，则原分支不再拥有该恢复权，绝不能再次恢复或放弃它；
   - 若尚未恢复也未转交的 continuation 离开其作用域（例如分支直接返回而不调用 `resume`），系统对其执行**放弃协议**；
   - 放弃协议通过一条**隐藏中止通道**重新进入被挂起的计算，沿活动栈帧逆序执行全部尚未消费局部资源的 `Drop` 清理，直到本次捕获的限定边界精确停止；
   - 该隐藏中止通道**不属于用户错误行**，绝不会触发用户编写的任何 `! { ... }` 或 `catch` 分支；运行时也**绝不能**仅仅为了省事就把栈槽直接归还栈池而跳过挂起栈帧上的资源析构。
5. **单线程恢复与 C 帧屏障约束**：已经挂起的计算严禁跨 OS 线程恢复（必须在原线程内恢复）。当捕获区域内部包含外部 C ABI 栈帧时，系统**允许挂起并在随后恢复**，但**严禁放弃**——如果编译器无法静态排除对含 C 帧 continuation 的放弃路径，必须在运行时保留 C 帧屏障检查，一旦实际放弃执行越过 C 帧屏障立即触发确定性 trap，绝不静默跳过外部 C 代码未知的资源责任。

### `builtin.Continuation` 的静态检查与 `unsafe` 边界

由于 `builtin.Continuation` 保持无公开类型参数的极简内核表示，语言将安全检查划分为清晰的二层边界：

- **安全语法层（`resume`）**：在 handler 分支内直接使用语言级 `resume expr;` 时，编译器能够依据当前被处理操作的静态签名直接核验交付值 `Y` 的类型、整体结果 `B` 以及尾切换约束，整个过程完全 `safe`。
- **底层原语层（逃逸后的显式恢复）**：当 continuation 逃逸出原分支并交由库封装进行显式恢复时，底层原始恢复操作接近编译器 intrinsic，属于 **`unsafe` 契约**。封装库（例如生成器迭代器、协程任务句柄或异步 runtime）必须通过自身的类型参数与状态机维护“操作结果 `Y`、整体结果 `B`、外层供应入口与存活依赖”之间的一一对应，绝不能仅仅因为所有恢复权共享同一底层类型名 `builtin.Continuation` 就把不匹配类型的载荷喂给错误的目标 continuation。

## 常见示例

### 示例一：三次挂起对应三个独立恢复权（带资源存活追踪）

以下示例假设 `pool` 是测试环境预先创建并实现池化控制协议的栈池实例，通过 `.use(pool)` 显式供应：

~~~flurry
effect yield_number(value: u32, catch continuation: builtin.Continuation);

struct ProducerTrace {}

impl Drop for ProducerTrace {
    fn drop(*self) {
        println("cleanup producer");
    }
}

fn produce() -> #[yield_number] void {
    let trace = ProducerTrace {};
    for value in 0u32..3u32 {
        yield_number(value)#;
    }
    println("finished");
}

test three_suspensions_tail_resume {
    (produce()# {
        yield_number(value, continuation) => {
            println("{}", value);
            resume;
        },
    }).use(pool);
}
~~~

依次输出 `0`、`1`、`2`、`finished`、`cleanup producer`。关键观察点：
1. 三次 `yield_number` 挂起各自产生一个全新的恢复权，每次 `resume;` 仅消费当前那一份，不会复用先前的恢复权；
2. 局部变量 `trace` 跨越三次挂起与恢复全程保持存活，直到 `produce` 正常完成退出作用域时才调用 `Drop`；
3. 因为 `yield_number` 返回 `void`，`resume;` 无需附带结果表达式，并以常数栈深完成尾切换。

### 示例二：提前放弃剩余计算并触发隐藏中止清理

复用上例中的 `yield_number`、`ProducerTrace` 与 `produce`，这次 handler 在收到第一个值后既不调用 `resume`，也不将 `continuation` 转交出去：

~~~flurry
test abandon_triggers_drop_cleanup {
    (produce()# {
        yield_number(value, continuation) => {
            println("first: {}", value);
        },
    }).use(pool);
}
~~~

依次输出 `first: 0`、`cleanup producer`。当分支结束时，未被消费的 `continuation` 自动进入放弃协议：`println("finished")` 不会执行，但挂起栈帧中活跃的 `trace` 仍被隐藏中止通道精确析构，随后栈槽才归还给 `pool`。

### 示例三：显式非尾恢复保留分支后续计算

下面的 `resume_u32` 是本例为演示底层能力而声明的外部适配接口（并非标准库固定 API），其 `unsafe` 契约是消费给定恢复权、交付 `u32` 操作结果 `Y`，并返回整个处理块的最终 `u32` 结果 `B`：

~~~flurry
unsafe fn resume_u32(continuation: builtin.Continuation, value: u32) -> u32;

effect ask(catch continuation: builtin.Continuation) -> u32;

fn twice_answer() -> #[ask] u32 {
    let answer = ask()#;
    answer * 2u32
}

test non_tail_resume_post_processing {
    let result = (twice_answer()# {
        ask(continuation) => unsafe {
            let resumed = resume_u32(continuation, 6u32);
            resumed + 1u32
        },
    }).use(pool);
    println("{}", result);
}
~~~

执行输出 `13`。`twice_answer` 在请求点取得 `6u32`，算出 `12u32` 作为恢复结果 `B` 交回给等待中的分支，分支随后执行 `resumed + 1u32` 产出最终结果 `13u32`。由于分支在恢复之后还有 `+ 1u32` 的后续计算，此次恢复必须保留分支的返回接收帧，绝不能按尾恢复优化抹去。

### 示例四：等待队列封装中的唯一所有权状态迁移

当调度器或异步通道将逃逸的 continuation 存入等待队列时，其内部所有权生命周期遵循如下严格状态流转（此为内部执行图，不代表新增队列 API）：

~~~text
请求挂起 → 分支取得 K1 → 将 K1 移入等待队列（分支丧失所有权，不可再恢复或放弃 K1）
事件到达 → 从队列原子移出 K1 → 消费 K1 并恢复执行
再次挂起 → 产生全新恢复权 K2 → 将 K2 转交至下一个等待状态
正常结束 → 不再产生恢复权 → 兑现清理并将各段栈归还原来源池
~~~

如果“完成通知”与“外部取消”并发竞争同一个等待槽，队列封装必须通过原子状态切换保证**至多一方**取得 `K1` 的唯一所有权，另一方观测到已转交状态并直接退出。将 `K1` 的底层表示拷贝到两个队列中属于严重违反单次恢复契约的未定义行为。

### 示例五：反例——同一恢复权不可消费两次

~~~flurry
effect step(catch k: builtin.Continuation) -> u32;

fn run_step() -> #[step] u32 {
    step()# + 1u32
}

fn double_resume_rejected() -> u32 {
    (run_step()# {
        step(k) => unsafe {
            let a = resume_u32(k, 1u32);
            -- 非法示例：k 已在上一行被消费，不可再次使用
            let b = resume_u32(k, 2u32);
            a + b
        },
    }).use(pool)
}
~~~

`builtin.Continuation` 为非 `Copy` 的仿射类型，编译器在资源检查阶段直接拒绝第二次使用 `k`。

### 示例六：嵌套双提示边界与 Deep 重装顺序

当内层安装了 `tag` 处理器、外层安装了可捕获的 `pause` 处理器时，主体触发 `pause()#` 会将内层的 `tag` 处理器一并捕获进 `K`；恢复 `K` 后，`tag` 处理器自动重新生效，主体随后再次调用 `tag()#` 仍由原内层处理器回答：

~~~flurry
effect tag() -> u32;
effect pause(catch k: builtin.Continuation);

fn inner_work() -> #[tag, pause] u32 {
    let first = tag()#;
    pause()#;
    let second = tag()#;
    first + second
}

test nested_prompts_deep_reinstall {
    let result = ((inner_work()# {
        tag() => 10u32,
    })# {
        pause(k) => {
            resume;
        },
    }).use(pool);
    println("{}", result);
}
~~~

输出 `20`。执行路径如下：
1. `first = tag()#` 由内层 `tag` 处理器回答，得到 `10u32`；
2. `pause()#` 跨越内层 `tag` 边界命中外层 `pause` 边界，将包含内层 `tag` 边界在内的剩余计算捕获进 `k`；
3. `resume;` 消费 `k` 并重新安装内层 `tag` 处理器，随后 `second = tag()#` 依然命中内层 `tag` 处理器得到 `10u32`，最终求和返回 `20`。

### 示例七：C 帧屏障与放弃边界对照表

| 捕获链内是否包含外部 C 帧 | 挂起与随后恢复（`resume`） | 放弃（Abandon / Drop `k`） | 原因 |
|---|---|---|---|
| **纯 Flurry 栈帧** | 允许 | 允许（沿隐藏中止通道逆序 `Drop`） | 全部帧的资源清理表对运行时完全可见 |
| **含外部 C ABI 帧** | **允许**（恢复后安全返回 C 帧继续执行） | **禁止**（静态无法排除时保留运行时屏障，实际越界即确定性 trap） | 外部 C 栈帧可能持有未知锁、堆内存或句柄，不能静默跳过 |

## 与 Rust / Zig / C / C++ 的关键差异

| 对比维度 | Flurry | Rust / Zig / C / C++ |
|---|---|---|
| **多提示限定捕获** | 按效应操作与 occurrence 层次精确捕获至选定 handler 边界，恢复时自动重装全部内层 handler（deep handler） | 四种语言均无语言内置的通用多提示限定 handler 恢复机制 |
| **与 C `setjmp`/`longjmp` 对比** | 单次仿射消费、自动重装内层、显式放弃触发逆序 `Drop` 清理、C 帧屏障保护 | `setjmp`/`longjmp` 仅做原始寄存器跳转，不提供 deep handler 路由、单次所有权检查或结构化栈帧清理协议 |
| **与 C++ 协程对比** | 效应请求与处理边界解耦，普通中间函数只需声明效应行即可透明跨越多个挂起点 | [C++ 协程](https://eel.is/c++draft/dcl.fct.def.coroutine)通过函数级状态机与 `promise_type` 规定挂起/恢复帧，不提供跨任意调用深度按效应 occurrence 路由的多提示捕获 |

## 运行时实现设计引导

### 恢复权内部状态要素

一个完整的运行时 continuation 对象在逻辑上至少关联六项核心状态：

1. **挂起执行位置**：恢复时需要切入的机器指令与寄存器保存状态；
2. **执行栈/帧存储及其来源池实例**：已分配栈槽的地址范围及对应的归还目标池句柄；
3. **限定边界标记**：确定正常完成和隐藏中止应当精确停止的位置；
4. **内部处理上下文链**：挂起计算内部原本安装的 handler 链，恢复时原样重装；
5. **清理状态与责任链**：指向挂起栈帧上活跃局部资源清理记录的链表头；
6. **本次恢复的返回接收位置**：正常完成或中止结束后将整体结果 `B` 交回当前恢复调用方的目标位置。

### 状态迁移与切换协议

恢复权的生命周期严格在以下状态间单向演进：

~~~text
挂起并持有 (Suspended/Owned)
  ├──► 转交 (Transferred) ──► 运行 (Running) ──► 正常完成 (Completed)
  └──► 放弃清理 (Abandoning) ──► 已清理完成 (Aborted/Completed)
~~~

实现上必须守住四项硬约束：
- **唯一执行权竞争**：恢复与放弃在进入前都必须先原子/独占取得该恢复权的唯一消费权，绝不允许同一份执行栈同时被切入两次；
- **新挂起必建新身份**：已消费的句柄永远失效；计算恢复后如果再次挂起，必须创建全新句柄身份；
- **尾恢复与非尾恢复分轨**：尾恢复先清理当前 handler 分支自身的局部资源并释放分支帧，再直接切入被保存的计算；非尾恢复则保留当前分支帧作为本次恢复的返回后继以接收 `B`；
- **动态重建接收方**：正常完成或放弃清理结束后，控制流必须返回至**本次执行恢复/放弃的调用方**，绝不能错误跳回早已退出的原安装者栈帧。

### 尾恢复与非尾恢复的栈帧演化对照

~~~text
尾恢复（resume expr;）：
  [Installer S0] ─► [Branch 局部帧清理并弹出] ─► 直接切入 [Captured Stack S1..Sk]
  循环挂起 N 次时，外层栈深度保持 O(1)，绝不累积等待帧。

非尾恢复（unsafe resume_u32(k, v) + 1u32）：
  [Installer S0] ─► [Branch 帧保留，等待 B] ─► 切入 [Captured Stack S1..Sk]
  捕获段正常完成交付 B 后返回 Branch 帧执行 (+ 1u32)。
  若连续嵌套非尾恢复 N 次，自然保留 N 个待执行后置工作的 Branch 帧。
~~~

## 编译器实现引导

1. **声明解析与限定边界定位**：读取 `effect` 声明中的 `catch` 捕获许可，在请求点依据 occurrence 绑定精确的目标限定边界。
2. **分支模式分轨**：依据具体 handler 分支是否占用 `catch` 位置，决定为其生成直接返回入口还是捕获入口。
3. **三元结果与控制目标校验**：严格区分并核验操作结果 `Y`、主体结果 `A`、整体结果 `B` 以及分支内的 `return`/`break`/`continue` 词法目标。
4. **内部重装与外层重绑分析**：记录被捕获区域内部须随恢复重装的 handler，并标记跨越可挂起调用后必须从恢复点重新读取的外层入口，同时保持固定局部值与对象依赖不被破坏。
5. **可达性与 `unsafe` 边界检查**：对 continuation 的移动、入队与逃逸执行普通可达性（`&e`）与仿射资源检查；对逃逸后的底层显式恢复原语强制履行 `unsafe` 契约。
6. **尾切换与非尾后继生成**：将语言级 `resume` 降码为不残留等待帧的尾切换，为显式非尾恢复生成保存 `B` 接收位置的常规调用后继。
7. **隐藏中止与 C 帧屏障**：生成与用户错误行完全隔离的放弃清理入口，并在可能包含外部 C 帧的路径上插入 C 帧屏障检查。
8. **全链路静态/动态防御验证**：系统性拦截二次消费、悬垂池/环境引用、跨线程非法恢复以及封装层中不兼容类型的恢复载荷。

### 关键不变量验收清单

- **无泄漏单次性**：任意控制流分支（包括早返回与错误传播）退出时，未移交的 `builtin.Continuation` 必触发且仅触发一次放弃清理；
- **隐藏中止隔离**：主体内的 `! { ... }` 与 `catch` 分支在放弃展开期间**绝不被触发**；
- **来源池保活**：静态可达性检查阻止返回或存放比其 `.use(pool)` 来源池活得更久的 continuation。

### 跨边界恢复与放弃对照表

下表按运行时的四个关键问题，逐项汇总“恢复（Resume）”与“放弃（Abandon）”两条控制路径的完整契约，便于后端与运行时库作者对照实现：

| 运行时维度 | 恢复路径（`resume` / 显式恢复） | 放弃路径（未消费离开作用域 / 显式取消） |
|---|---|---|
| **唯一消费权获取** | 原子/独占从 `Suspended` 迁至 `Running`；失败说明违规重入 | 原子/独占从 `Suspended` 迁至 `Abandoning`；已移交则不执行 |
| **执行栈与返回点** | 将本次恢复调用方的返回槽绑定为接收 `B` 的目标，切入挂起栈执行 | 无需切回用户指令流，沿 `drop_chain_head` 在宿主栈上逆序执行冷态 `Drop` thunk |
| **内部 Handler 链** | 自动完整重装被捕获区域内的所有 handler（deep handler 语义） | 不再触发任何新请求；随帧清理一并释放内部 handler 环境 |
| **外层效应入口** | 从本次恢复点上下文重新供应，主体不得沿用挂起前的陈旧缓存 | 不向外部发起普通效应请求 |
| **用户错误行（`!E T`）** | 若主体后续返回错误，沿普通结果通道正常交付 | **完全绕过**，绝不进入用户的 `! { ... }` 或 `catch` 分支 |
| **C 帧屏障（`CBarrierNode`）** | 允许跨 C 帧恢复并正常返回 C 帧继续执行 | 触及 `CBarrierNode` 立即触发确定性 trap，绝不静默跳过 |
| **栈槽归还时机** | 本次恢复最终正常完成（或后续再次挂起后最终终结）且清理完毕后归还原来源池 | 全部活跃局部资源按逆序 `Drop` 完毕后归还原来源池 |

### 局部可达性与逃逸判定示例

以下对照阐明何时允许 continuation 逃逸、何时必须静态拒绝：

~~~text
允许逃逸：
  pool 声明于外层作用域（或具备共享/静态所有权）
  捕获环境仅包含按值移入的拥有型数据，无指向已销毁局部栈帧的借用指针
  ─► 将 K 移入外层队列并在外层安全恢复，完成后将栈槽归还 pool

静态拒绝：
  1. local_pool 声明于函数内部，试图将基于 .use(local_pool) 捕获的 K 返回给调用方
     ─► 违反 &self 可达性依赖（K 活过来源池 local_pool）
  2. 被捕获主体持有指向安装者局部栈变量的指针，且该变量在 K 恢复前离开作用域
     ─► 违反普通指针可达性依赖，防止恢复后访问悬垂栈内存
~~~

### 常见误用与诊断边界

| 误用形态 | 拒绝阶段 | 规范依据 |
|---|---|---|
| 在分支模式中重复写 `yield_number(v, catch k)` | 语法阶段 | `catch` 仅出现在 `effect` 声明处，分支位置使用普通绑定模式 |
| 调用点手动传 `yield_number(1u32, k)#` | 类型/参数阶段 | 调用方只传普通操作实参，恢复权由控制协议构造 |
| 对同一 `k` 执行两次恢复或移入队列后再恢复 | 资源检查阶段 | `builtin.Continuation` 为单次消费仿射类型，不可 `Copy`/`Clone` |
| 在非原始声明线程上恢复已挂起的 `k` | 运行时/线程契约 | 挂起计算严格在原线程内恢复，严禁跨 OS 线程切入 |
| 逃逸恢复封装中向 `k` 传入与原操作 `Y` 不匹配的值 | `unsafe` 契约违背 | 底层 `builtin.Continuation` 无公开类型参数，封装库必须通过自身类型状态保证载荷匹配 |
