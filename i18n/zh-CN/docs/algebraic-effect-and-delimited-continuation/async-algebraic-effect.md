# 异步效应与结构化并发

**语言：** [English](../../../../docs/algebraic-effect-and-delimited-continuation/async-algebraic-effect.md) · 简体中文

## Intro

同步效应在请求点立即阻塞当前调用方，直到 handler 完成并返回结果 `Y`；但在高并发 I/O、扇出计算或并行子任务场景中，调用方往往希望**连续发出多个请求、让它们在后台并发推进，直到真正需要某个结果时再等待其完成**。

Flurry 将异步并发模型直接构建在代数效应与限定 continuation 之上，而不是在语言内部硬编码一个全局单例异步运行时。通过 `async effect`，handler 的处理分支会被调度到独立的子 task 中运行，请求点立即取得一个 `Future` 并继续执行；当主体执行 `.await` 时，若结果尚未就绪，等待协议便借助 runtime 安装的可恢复效应将当前计算挂起，并在子工作完成时交由调度器恢复。整个过程由调用方通过 `.use(runtime)` 显式选定运行时实例，同时由安装作用域提供严格的**结构化并发（structured concurrency）**生命周期保障。

## 语法

~~~text
algebraic_effect -> async? inline? effect id(parameter*) (-> result)? clauses?
async_pattern -> async pattern
effect_handle -> expr# { case_arm* }
async_await -> expr.await
handler_application -> expr.use(expr)
~~~

语法对应关系与使用边界如下：

- **声明与分支一一匹配**：使用 `async effect` 声明的异步效应操作，在 handler 中必须使用对应的 `async pattern => ...` 分支处理（`async` 是该操作入口类别的契约部分，不可随意省略）。
- **协议化 `.await`**：`expr.await` 是经由语言协议接入的后缀等待语法，由所选 runtime 及其 `Future` 协议实现结果就绪检测与挂起交接。
- **显式选择 Runtime**：本篇统一通过 `.use(runtime)` 显式选定运行本次异步计算的运行时实例；该 `runtime` 在内部封装并供应所需栈池存储，使用者无需额外再写一次 `.use(pool)`。

## 正式定义

### 请求即启动子工作与 `Future` 交付

设异步效应声明的操作结果为 `Y`（例如 `async effect double(value: u32) -> u32;`）：

1. **请求交付 `Future`，子工作交付 `Y`**：在主体中发起异步效应请求 `double(20u32)#` 时，调用点立即取得代表本次子工作的 `Future` 值，而非直接阻塞得到 `u32`；子工作完成后产生的结果类型为 `Y`。`Future` 的具体类型表示与内部数据布局完全由所选 runtime 协议提供，语言规范不强行绑定单一固定内存布局。
2. **请求点即已登记（Eager Registration）**：发出请求的那一刻，子工作即已向所选 runtime 登记并具备被调度的资格——**`.await` 不是启动子工作的唯一时刻**。同样，单纯丢弃一个尚未 `.await` 的 `Future` 句柄**不会自动取消**该子工作；该子工作的生命周期仍归属其所在的安装范围，由结构化范围在退出时统一负责等待完成或发起取消。
3. **执行栈归属区分**：`async` 分支运行在为该子 task 分配的执行栈上。与此对照，普通同步效应分支在当前工作上下文中执行，不会另建异步子 task；而同步显式 continuation 捕获所需的物理栈切换则由底层控制后端独立管理。

### 等待（`.await`）与协议挂起

执行 `future.await` 时，协议严格按**快路径检测 + 原子挂起交接**两步工作：

1. **就绪快路径**：首先检查对应子工作的结果槽是否已经就绪。若已完成，则直接按照结果所有权契约交付 `Y`，不触发任何效应挂起或上下文切换。
2. **未就绪挂起路径**：若子工作尚未完成，`.await` 通过当前已安装的 `runtime` 提供的可恢复效应将当前计算挂起，并把生成的唯一恢复权（`builtin.Continuation`）登记到该子工作的等待槽中。子工作完成时将这份恢复权推进调度器的就绪队列，随后由调度器消费它并恢复当前计算。
3. **结果所有权与单次等待约束**：同一个 `Future` 是否允许被 `.await` 多次，完全取决于其结果交付协议与类型 `Y` 的资源契约——绝不能默认把只能消费一次的 `Once` 类型 `Y` 复制多份。同样，`Future` 绝不提供复制其内部等待 continuation 的许可。

### 结构化并发范围、Runtime 封装与捕获资源安全

Flurry 通过**安装范围（installation scope）**兑现无泄漏的结构化并发：

| 退出情形 | 安装范围的强制行为 | 资源与环境存活保证 |
|---|---|---|
| **正常退出** | 在退出安装范围之前，先等待所有隶属于该范围的尚未完成子工作全部运行完毕 | 确保在所有子工作彻底结束前，被它们引用的外围栈变量与 handler 捕获环境保持有效 |
| **提前退出**（如主体错误返回、`return`、`break` 或外层取消） | 立即向该范围派生的所有未完成子工作发起协作取消，并**等待全部子工作完成清理**后才离开范围 | 绝不留存“孤儿任务（orphan task）”在后台继续访问已经销毁的宿主栈帧或环境对象 |

关于 `runtime`、内部栈池与并发捕获的四条核心边界：

1. **范围归属独立于 Runtime 存活**：同一个 `runtime` 实例可以同时或先后服务多个不同的安装范围。即使 `runtime` 本身在整个程序运行期间持续存活，也**绝不能**替代每个具体安装范围对自己派生的子工作履行“退出前等待完成/取消并清理”的责任。
2. **Runtime 封装 Stack Pool 的双重身份保留**：`runtime` 可以在内部封装一个 `stack pool`，用户只需调用 `.use(runtime)` 即可同时获得调度服务与执行栈存储。但架构上 **runtime 的调度身份**与 **stack pool 的存储身份**仍然分别保留——在所有子工作、挂起栈与清理过程彻底结束前，实际被使用的栈池及其存储必须保持有效；即使某个任务逻辑上“等待完成”，也不意味着可以提前释放尚被其他 continuation 持有的栈段。
3. **多子工作并发访问 Handler 捕获**：同一个 `async` handler 的捕获环境可能被它派生出的多个子工作并发访问。对捕获对象的共享读取、复制、所有权移交或互斥串行化必须严格满足普通对象与并发资源契约——绝不能因为多个子工作来自同一个 handler 分支，就非法复制 `Once` 资源或允许无同步的冲突写入。
4. **错误结果保持正交**：当异步效应声明返回 `!DivideErr u32` 时，`.await` 交付给主体的是普通的 `!DivideErr u32` 值，随后由主体使用 `!` 或 `! { ... }` 正常处理；取消信号走结构化控制与隐藏中止通道，**绝不**伪装成用户错误行中的业务错误。

### 协作式调度边界与取消协议

Flurry 的异步调度遵循**类型化协作挂起（typed cooperative suspension）**原则：

1. **仅在类型化挂起点让出**：任务只在经过类型系统标记的效应挂起点（如 `.await` 内部使用的可恢复等待效应）交出控制权，不会在任意机器指令处发生未建模的异步抢占。
2. **线程内恢复与跨线程派生区分**：已经挂起的计算严格在**原线程内恢复**；如果多线程 runtime 将一个**全新派生的子工作**调度到另一个工作线程上执行，则传给该子工作的参数与捕获环境必须事先满足跨线程转移的普通资源安全契约。
3. **完成、等待与取消的三方原子协调**：
   - 取消一个**正在运行**的子工作时，只设置取消请求标志，并在下一个合法协作控制点执行退出与资源清理；
   - 取消一个**已经挂起**的子工作时，若取消路径原子赢得该挂起 continuation 的唯一所有权，可直接对其执行放弃（abandon）与隐藏中止清理；
   - 无论哪种取消路径，都**绝不能跳过任何活跃局部资源的 `Drop` 清理**。

下表清晰对照“同步直接效应”、“同步捕获效应”与“异步效应”在执行栈、结果交付与并发归属上的核心差异：

| 对比维度 | 同步直接效应 | 同步捕获效应（`catch`） | 异步效应（`async effect`） |
|---|---|---|---|
| **请求点返回值** | 直接得到操作结果 `Y` | 恢复后得到操作结果 `Y` | 立即得到 `Future`（完成后产生 `Y`） |
| **执行上下文** | 当前调用栈直接调用 | 挂起并切至边界外分支；恢复切回捕获栈链 | 独立子 task 执行栈（由 `runtime` 封装池分配） |
| **是否需要 `.use(...)`** | 不需要栈池或 runtime | 池化后端需 `.use(pool)`（或 `.use(runtime)`） | 需 `.use(runtime)`（统一供应调度与栈池） |
| **多请求并发推进** | 否（严格顺序） | 需用户代码手工编排队列 | 是（请求即登记，可在 `.await` 前并发扇出） |
| **退出等待与取消** | 不适用 | 未消费 `k` 离开作用域自动执行放弃清理 | 范围正常退出自动等待全部子工作；提前退出先取消并等待全部清理完毕 |

## 常见示例

### 示例一：先并发发出两个请求，再依次等待汇总

下面的使用端代码假设 `runtime` 是调用方预先创建的运行时实例（内部封装栈池并实现 task、`Future`、`.await` 与挂起协议）：

~~~flurry
async effect double(value: u32) -> u32;

test submit_then_await {
    let total = (do {
        let first = double(20u32)#;
        let second = double(1u32)#;
        println("submitted");
        let left = first.await;
        let right = second.await;
        left + right
    }# {
        async double(value) => value * 2u32,
    }).use(runtime);

    println("{}", total);
}
~~~

最终 `total` 为 `42`。两个子工作都在第一次 `.await` 之前便已提交登记；它们具体何时运行、由哪个工作线程执行以及哪一个先完成，均由所选 `runtime` 的调度策略决定，源码本身不作顺序假设。

### 示例二：异步子工作返回错误限定结果

异步效应与错误限定类型正交组合：子工作把 `!DivideErr u32` 作为完成结果 `Y` 交付给 `.await`，主体随后按普通错误处理规则消去错误：

~~~flurry
enum DivideErr {
    Zero,
}

async effect divide(numerator: u32, denominator: u32) -> !DivideErr u32;

test async_error_result {
    let value = (do {
        let pending = divide(12u32, 0u32)#;
        let completed = pending.await;
        completed! { .Zero => 0u32, }
    }# {
        async divide(numerator, denominator) => {
            if denominator == 0u32 {
                error DivideErr.Zero
            } else {
                numerator / denominator
            }
        },
    }).use(runtime);

    println("{}", value);
}
~~~

输出 `0`。错误值经由 `Future` 结果槽原样送达 `.await`，既没有变成另一种 continuation 信号，也没有绕过主体中的 `! { .Zero => 0u32, }` 检查。

### 示例三：未等待的子工作仍归当前结构化范围管理

~~~flurry
async effect report(value: u32);

test unawaited_work_structured_exit {
    (do {
        let pending = report(7u32)#;
        println("body end");
    }# {
        async report(value) => println("report: {}", value),
    }).use(runtime);

    println("scope end");
}
~~~

行为契约如下：
- 局部变量 `pending` 离开 `do` 块时被丢弃，但丢弃 `Future` **不会取消**已登记的 `report(7u32)`；
- 安装范围在正常退出前必须等待 `report(7u32)` 完成并清理完毕，因此 `scope end` **一定晚于** `report: 7` 与 `body end` 输出；
- `body end` 与 `report: 7` 两者之间的相对先后顺序由 `runtime` 调度决定，语言规范不作额外排序承诺。

### 示例四：同步计算作为异步测试 Mock（反例对比）

在单元测试中，开发者常希望用最简单的同步表达式（如示例一中的 `value * 2u32`）作为异步效应的 mock 处理器。即便分支体内部没有任何 `.await` 或阻塞 I/O，分支头**仍然必须写作 `async double(value) => value * 2u32`**，以忠实保持子工作归属与 `Future` 交付契约。

~~~flurry
-- 非法示例：async effect 声明的操作不能用省略 async 关键字的同步分支处理
async effect fetch_id() -> u32;

fn bad_sync_arm_for_async() -> u32 {
    (do {
        let pending = fetch_id()#;
        pending.await
    }# {
        fetch_id() => 7u32, -- 拒绝：入口类别不匹配，不会自动包装为已完成 Future
    }).use(runtime)
}
~~~

删去 `async` 关键字并不表示“自动构造一个已完成的 `Future`”，而是直接导致入口类别不符合操作声明，编译器静态拒绝。

### 示例五：主体提前错误退出触发结构化取消与资源清理

下面的例子展示当主体因错误提前退出安装范围时，尚未完成的子工作如何先接受取消并执行完自身 `Drop` 清理，之后安装范围才释放外围共享环境并返回错误：

~~~flurry
enum AbortErr {
    StopEarly,
}

async effect background_step(id: u32);

struct TaskGuard {
    id: u32,
}

impl Drop for TaskGuard {
    fn drop(*self) {
        println("task guard cleaned: {}", self.id.*);
    }
}

fn early_exit_scope() -> !AbortErr u32 {
    (do {
        let pending = background_step(1u32)#;
        return error AbortErr.StopEarly;
    }# {
        async background_step(id) => {
            let guard = TaskGuard { id: id };
            println("background running: {}", id);
        },
    }).use(runtime)
}
~~~

在 `early_exit_scope` 中，`return error AbortErr.StopEarly;` 触发安装范围的提前退出路径：
1. 安装范围向尚未完成的 `background_step(1u32)` 发出取消信号；
2. 该子工作在合法协作控制点退出（或挂起态进入隐藏中止），执行 `TaskGuard.drop` 输出 `task guard cleaned: 1`；
3. 待所有子工作清理完毕并归还栈槽后，安装范围才退出并向调用方交付 `error AbortErr.StopEarly`。

### 示例六：反例——非法在异步分支中共享未同步的 `Once` 独占资源

~~~flurry
struct UniqueHandle {
    fd: u32,
}

fn consume_handle(h: UniqueHandle) -> u32 {
    h.fd
}

async effect use_handle() -> u32;

-- 非法示例：同一 async handler 可能被多次请求并发派生多个子工作，
-- 不能将外围非 Copy 的 UniqueHandle 按值移入每个子工作
fn bad_move_once_into_async_arm() -> u32 {
    let handle = UniqueHandle { fd: 3u32 };
    (do {
        let a = use_handle()#;
        let b = use_handle()#;
        a.await + b.await
    }# {
        async use_handle() => consume_handle(handle),
    }).use(runtime)
}
~~~

由于 `use_handle()#` 可以被调用多次，编译器在捕获检查阶段即拒绝把仅能消费一次的 `handle` 按值移入可重复派生的 `async` 分支。

## 与 Rust / Zig / C / C++ 的关键差异

| 对比维度 | Flurry `async effect` | Rust / Zig / C / C++ |
|---|---|---|
| **启动时机** | 请求点即向选定 runtime 登记子工作并交付 `Future`；`.await` 只负责按需等待结果 | [Rust `async` 块](https://doc.rust-lang.org/reference/expressions/block-expr.html#async-blocks)构造惰性 `Future`，直到被外层执行器轮询（`poll`）才推进执行 |
| **结构化归属** | 每个 handler 安装范围天然充当结构化并发边界，正常退出前自动等待、提前退出前自动取消并等待清理 | C/C++ 的回调、线程与 [C++ 协程](https://eel.is/c++draft/dcl.fct.def.coroutine)本身不内置作用域化任务归属，通常需依赖额外库级作用域对象手动维护 |
| **运行时与控制层解耦** | 通过 `.use(runtime)` 按作用域显式注入，底层挂起与恢复复用代数效应的统一控制后端 | 许多语言将执行器、任务调度与语言级协程机制紧耦合，难以在同一语义框架下同时服务同步与异步效应 |

## 运行时实现设计引导

### 结果槽状态机与无空隙交接

一个健壮的异步结果槽至少需要清晰区分四个状态：**未完成（Pending）**、**已完成（Completed）**、**已取消（Cancelled）**与**结果已交付（Delivered）**。等待登记与结果发布之间必须具备**原子交接点**（即便在单线程事件循环运行时中，也必须防范登记期间同步完成造成的重入竞态）：

~~~text
await(result):
    若状态已是 Completed：按所有权交付契约取出结果并转为 Delivered
    否则：建立唯一等待权；原子地将等待权登记进结果槽，或观测到槽已转为 Completed
    仅在确认已完成登记且确实需要挂起后：把当前 continuation 转交给等待状态

complete(result, value):
    原子取得结果槽的发布权（与 cancel 互斥）
    写入 value 并将状态置为 Completed
    若已有已登记的唯一等待权：取出并投入调度器就绪队列

cancel(work):
    与 complete 原子争用同一完成/恢复权
    若取得已挂起的 continuation：执行隐藏中止放弃协议并完成栈帧清理
    最终向所属结构化安装范围递减活跃计数并报告已彻底停止
~~~

实现中必须杜绝两类致命缺陷：
- **丢失唤醒空隙（Lost Wakeup Window）**：绝不允许“先无锁检查未完成，再无保护登记等待者”的两段式逻辑，否则完成事件若恰好落在两步之间就会导致等待方永久挂死；
- **双重消费（Double Resume / Resume + Abort）**：绝不允许把已经投入调度器就绪队列的 continuation 再次交给取消路径执行恢复或放弃。

### 结构化安装范围与多子工作退出时序图

~~~text
父任务安装范围 (Scope) ── .use(runtime)
  ├── 派生子任务 T1（栈槽 S1，来源 pool_rt）
  ├── 派生子任务 T2（栈槽 S2，来源 pool_rt）
  └── 主体到达退出点：
        ├── [正常退出] ─► 等待 T1、T2 完成 ─► S1/S2 归还 pool_rt ─► 清理 Scope 捕获环境
        └── [提前退出] ─► 向未完成子任务发 cancel ─► 等待全部隐藏中止/Drop 完成
                        ─► S1/S2 归还 pool_rt ─► 清理 Scope 捕获环境 ─► 交付提前退出目标
~~~

### 任务归属、环境继承与栈槽归还

运行时内部应将**任务归属树**、**handler 上下文环境**与**continuation 栈链**作为三组正交数据结构分别维护：

- 子工作在派生时继承安装点的合法外层入口环境快照，**绝不能**通过回溯读取父任务随时可能变化的当前运行栈去动态查找 handler；
- 每一段执行栈槽在释放时必须精确归还给当初分配它的**原始来源 `pool`**，绝不能仅凭当前线程所处的 `runtime` 或恢复点当前绑定的池实例就随意归还到错误的池中。

## 编译器实现引导

1. **区分完成类型与请求交付类型**：在类型检查中严格区分异步操作声明的完成结果 `Y` 与请求表达式 `op(...)#` 交付的 `Future` 接口类型。
2. **声明与分支类别核验**：校验 `async effect` 声明与 `async` 分支的一致性，并通过处理协议接入用户通过 `.use(runtime)` 选定的运行时实例。
3. **并发捕获与实参资源检查**：将异步分支捕获的外围变量以及每次请求传入的参数完整纳入并发所有权、共享与移动检查管线。
4. **`.await` 快慢路径与允许行接线**：将 `.await` 降码为就绪快路径与类型化效应挂起路径，并确保当前函数签名携带 runtime 挂起效应所要求的允许行。
5. **结构化范围出口生成**：为含 `async` 分支的安装范围生成三条完整出口逻辑——正常退出时的未完成子工作等待、提前退出时的取消触发与等待清理，以及全部子工作停止后的共享环境析构。
6. **错误行与取消通道隔离**：完整保留 `!E T` 错误结果的独立值返回与传播语义，绝不把结构化取消或放弃信号包装进用户可见的错误行。
7. **跨线程与唯一恢复权约束验证**：检查挂起计算不得跨线程恢复、捕获依赖与栈池实例的存活范围覆盖所有关联子工作，并验证生成代码不会向多个路径重复交付同一恢复权。

**内联优化禁令**：编译器绝不能仅仅因为存在 `inline` 优化意向，就消去具有可观察行为的子工作登记、并发完成关系或结构化安装范围边界；任何内联或融合优化仅在严格等价保持上述可观察行为时方可成立。

### 并发边界与诊断检查表

| 违规场景 | 编译器/运行时诊断边界 |
|---|---|
| `async effect` 使用非 `async` 分支处理 | 静态入口类别不匹配错误，绝不隐式包装为同步 `Future` |
| 在无 `.use(runtime)` 或无外层 `async` 供应的封闭上下文中使用 `async` 分支 | 静态缺少运行时协议供应错误 |
| 非 `Copy` / 非共享可变对象被多次派生子工作非法捕获 | 静态所有权与并发借用冲突拒绝 |
| 取消路径与完成路径同时触达同一结果槽 | 运行时原子状态机保证至多一方消费恢复权，杜绝双重恢复或丢失唤醒 |
