# 运行时纯度

**语言：** [English](../../../../docs/resource-management/runtime-purity.md) · 简体中文

## Intro

在编译优化与程序推理中，关于一段计算至少存在三个彼此独立的问题：它是否只观察而不修改外部状态？它的结果是否依赖可能随时间变化的可变内存？它是否一定会在有限步内正常完成？只知道“这个函数没有写入内存”，远远不足以安全地删除一次未使用的调用，也不足以把它提到循环外部执行。

Flurry 的运行时纯度体系将这些不同维度的行为保证组织为清晰的层级结构；同时明确规定，任何具体的编译器优化不仅要核对纯度层级，还必须完整尊重实参求值次序、仿射资源责任、错误/检查失败路径以及隐式析构清理行为。

## 语法

与运行时纯度及规格行为声明直接相关的函数与谓词语法如下：

~~~text
pure_function -> pure fn id(parameter*) (-> result)? clauses? block
spec_function -> spec fn id(parameter*) (-> result)? clauses? block
program_predicate -> predicate id(parameter*) (-> expr)? clauses? block
~~~

| 声明形式 | 执行阶段 | 显式纯度承诺 | 典型用途 |
|---|---|---|---|
| 普通 `fn` / 普通表达式 | runtime | 无强制标签；编译器仍可按实际主体与契约推导其真实纯度层级 | 常规业务逻辑，内部具有独立证据的子表达式照常可优化 |
| `pure fn` | runtime | 显式承诺至少达到 **P4（值纯）**；不自动承诺终止 | 无外部可变状态依赖、可按值语义推理的纯运行时函数 |
| `spec fn` | specification | 可执行 `spec fn` 要求 P3 + 确定性 + 入口全定义 | 区域视图构造、内存效果组合子、规格抽象 |
| `predicate` | specification / runtime checker | 可执行 `predicate` 要求 P3 + 确定性 + 入口全定义 | `assumes` / `asserts` / `requires` / `ensures` 中的状态观测谓词 |

标注 `pure` **不会**改变函数的执行阶段（runtime `pure fn` 仍是运行时函数，而非编译期求值函数）；普通的运行时表达式与未标 `pure` 的函数同样会参与编译器的纯度分析。

## 正式定义

### 六层纯度金字塔（P0–P5）

运行时纯度划分为六个层级，由下向上逐层增加行为保证。分类对象是**某个表达式或调用在给定计算边界与已知前提条件下的行为**。`P0`–`P5` 是规范中的层级记号，而不是六个源码关键字。

这种分层设计旨在精确匹配不同优化与验证任务所需的最小前提——例如，消除同一路径上的重复求值（CSE）通常只需值纯（P4）配合支配关系，而将计算从循环体内部外提到循环之前则还额外要求有限完成（P5）。将所有性质混为一谈的粗粒度“纯函数”标签往往会放行不安全的变换。

| 层级 | 名称 | 逐层增加的保证 |
|---|---|---|
| **P5** | **总值纯（Total Value-Pure）** | 满足 P4，且在已满足的入口条件下保证有限步完成并交付声明的结果；无 trap、挂起或其他未交付控制转移 |
| **P4** | **值纯（Value-Pure）** | 满足 P3，且结果与完成行为仅由显式输入的值语义和不可变常量决定；不依赖另行变化的存储版本，不产生可观察的新资源身份 |
| **P3** | **稳定观测（Stable Observation）** | 满足 P2，且读取的对象、生命周期世代、内容版本及观察上下文在声明的复用范围内保持有效；相同输入与这些稳定依赖决定相同行为 |
| **P2** | **观测只读（Read-Only Observation）** | 满足 P1，且不修改或终结入口已存在的可观察状态、不交付新的可观察资源身份；读取足迹明确，允许结果依赖所读状态，也允许返回携带真实依赖的视图 |
| **P1** | **有界状态变更（Bounded State Effect）** | 允许 `read` / `write` / `kill`、创建或释放资源，但全部状态影响都有明确契约与足迹上界；不包含 `system`、同步等外界事件，也没有未知调用效果 |
| **P0** | **一般行为（General Effect）** | 包含 I/O、未消去的外界效应请求、时钟/随机环境、同步/原子/易失观测、未知调用或尚未封闭的影响；仅采用局部已单独证出的保证 |

关于层级包含关系与关键边界的精确说明：

1. **自上而下的包含关系**：更高层级严格包含更低层级的保证——满足 P5 的计算可用于任何要求 P4 的位置，P4 可用于要求 P3 的位置，依此类推。同时，较低层级也可以**单独**拥有某项独立性质，例如一个 P2 的只读遍历计算完全可以已被单独证明有限完成（终止），而不必因此宣称自己是 P5。
2. **P3 必须附带有效范围（Scope）**：对于可变存储，只有当两次读取之间已被证明不存在冲突的 `write` 或 `kill` 时，稳定性才能在该区间内成立；一旦跨越未知回调或并发写入边界，稳定性便不再成立。稳定性**绝不**永久附着在某个指针类型上。
3. **“快照”是逻辑状态版本，而非内存拷贝**：规范中所称的“快照”指的是程序验证中的状态版本标识，并不要求运行时自动深拷贝整块内存。同样，给一个状态版本起名字也不会神奇地让现实内存变得不可变——要复用同一快照上的计算结果，必须具备真实的区间保持依据，或者确实持有已独立读出的值副本。
4. **P4 不保证终止**：runtime `pure fn` 承诺的是 **P4**（值纯），因此允许包含尚未证明终止的循环或递归，但其主体仍必须完整兑现 P4 的无外部可变状态依赖与无新可观察身份约束。编译期 `comptime pure` 的终止性与范式核验政策另见[Comptime 函数、纯性与范式](../comptime/purity-and-normal-form.md)。
5. **显式输入不能仅按参数名判断**：两个普通指针拥有相同的地址位值，绝不代表它们所指向的内存内容相同。读取可变指针指向的目标（pointee）本质上属于 P2，只有在确立有效的无写入区间后才可局部提升为 P3。不可变引用只有在契约将其目标内容纳入值语义时才可参与 P4 判定；单纯给函数贴上 `pure` 标记本身不会冻结任何存储。
6. **P5 的总性带有定义域**：P5 仅在入口条件（`requires`）成立的前提下保证有限完成。若优化器试图将计算移动到新位置，必须重新验证 `requires` 在新位置同样成立；总值纯也**绝不**允许把只在合法下标分支内执行的数组元素读取无条件上提到边界检查之前。此外，返回 `?T`（如 `null`）或 `!E T`（如 `error e`）属于声明结果域内的正常有限完成；调用方随后对 `?` / `!` 进行的早退传播与析构清理，按外层实际表达式另行计入控制流效果。

#### 六层纯度与典型优化的前提关系总览

下表直观呈现 P0–P5 在常见优化中的定位。需要特别强调：**达到对应纯度层级只是必要前提之一**，具体变换还必须同时满足后文“各项变换的依据”中列出的支配关系、入口定义域、仿射责任与清理约束。

| 纯度层级 | 重复求值复用（CSE） | 删除未使用调用（DCE） | 循环外提（LICM） | 分支内推测上提 | 与独立操作重排 |
|---|---|---|---|---|---|
| **P5（总值纯）** | 允许（需支配与责任相容） | 允许（需保留实参求值与清理） | 允许（需入口条件在零次迭代下也成立） | 允许（需新位置满足全部前置条件） | 允许（无数据依赖即可） |
| **P4（值纯）** | 允许（已有支配点成功返回即可） | **默认禁止**（可能发散） | **默认禁止**（零次迭代可能引入发散） | **默认禁止**（可能引入原路径不触发的发散） | 需另证双方有限完成 |
| **P3（稳定观测）** | 仅限**声明稳定区间内**允许 | 需另证有限完成且无外部清理 | 仅限区间覆盖循环且另证有限完成 | 需区间覆盖且满足前置访问条件 | 需与写入/终结足迹分离 |
| **P2（观测只读）** | 需先局部升格为 P3 | 需另证有限完成且无外部清理 | 需先证明循环内无冲突写入/终结 | 需保证访问有效性且无冲突写入 | 需与写入/终结足迹分离 |
| **P1（有界状态变更）** | 不适用（改变状态） | 仅当修改全部被覆盖或死写 | 仅当足迹与循环完全无关 | 禁止改变可观察状态 | 仅当双向足迹分离、无写-写冲突且有限完成 |
| **P0（一般行为）** | 禁止（内部纯子表达式除外） | 禁止（外部事件不可删） | 禁止（内部纯子表达式除外） | 禁止 | 禁止跨同步/I/O/volatile 边界重排 |

#### 有限完成与 `?T` / `!E T` 结果域示例

返回原生可选类型 `?T` 或原生错误限定类型 `!E T` 时，交付 `null` 或 `error e` 同样属于声明结果域内的正常有限完成，不破坏 P5：

~~~flurry
enum ParseByteErr {
    OutOfRange,
}

-- 接受（P5）：对于所有 u32 输入均有限完成，正常返回 u8 或 ParseByteErr.OutOfRange。
pure fn parse_byte(raw: u32) -> !ParseByteErr u8 {
    if raw <= 255u32 {
        raw.as(u8)
    } else {
        error ParseByteErr.OutOfRange
    }
}

-- 接受（P5）：除数为 0 时有限返回 null，无 trap。
pure fn checked_div(a: u32, b: u32) -> ?u32 {
    if b == 0u32 { null } else { a / b }
}
~~~

在调用方写 `let b = parse_byte(x)!;` 或 `parse_byte(x)! { .OutOfRange => 0u8 }` 时，由 `!` 引发的早退跳转以及局部对象的逆序 `Drop`，属于调用方外层控制流的真实效果，单独纳入外层摘要，不影响 `parse_byte` 本身的 P5 判定。

#### P2 到 P3 的局部稳定区间升格示例

~~~flurry
fn read_twice_stable(src: *i32, other: *i32) -> i32
where requires separated(src, other),
    outcomes read(src) and write(other)
{
    let a = src.*;       -- 内容版本 v0
    other.* = 10i32;     -- 由 separated(src, other) 证明不影响 src
    let b = src.*;       -- 仍处于版本 v0 的 P3 稳定区间，可复用 a
    a + b
}

fn read_twice_unstable(src: *i32, cb: fn()) -> i32 {
    let a = src.*;       -- 内容版本 v0
    cb();                -- 未知回调可能修改或终结 src，稳定性区间中止
    let b = src.*;       -- 必须按新版本重新读取，禁止复用 a
    a + b
}
~~~

上例清晰表明：稳定性不是 `src: *i32` 类型的固有属性，而是依托于“两次读取之间不存在与 `src` 重叠的 `write`/`kill`”这一区间证据。

### 静态存储（DR-0016）与易失访问（DR-0015）的纯度边界

全局静态对象与硬件易失内存访问的纯度归属遵循以下两条硬性边界：

| 存储 / 访问类别 | 示例 | 纯度归属 | 能否出现在 `pure fn` 中 | 后端属性与安全约束 |
|---|---|---|---|---|
| 默认不可变只读 `static`（无内部可变性，且 `T :- Sync`） | `static LUT: Array<u8, 256> = ...` | 属于不可变常量存储（兼容 **P4**） | **允许安全读取** | 可视为常量存储 |
| 显式可变 `static var` | `static var counter: u32 = 0` | 可变外部状态（**非 P4**） | **禁止**读取或修改 | 实际读写须处于 `unsafe` |
| 含 `Sync` 内部可变性的静态对象 | `Atomic*`、`Mutex`、`RwLock`、`OnceLock` | 可变外部状态（**非 P4**） | **禁止**读取或修改 | 同步/内部可变观测按实际契约归入 P0/P1 |
| `^attrs.mem.volatile` 字段读写、解引用或写入 `*VolatileNewtype` / `*VolatileStruct` | MMIO 寄存器、DMA 易失映射 | **P0**（每次访问均为不可合并/删除的外部事件） | **禁止** | 后端**严禁**对其生成 `nosync`、`readonly` 或 `memory(argmem: read)`；安全代码禁止从 `^attrs.mem.volatile` 字段或结构体投影出逃逸的普通 `*T` 指针以绕过 `volatile` 与 P0 检查 |

下面的反例展示了 `safe` 代码禁止通过字段取址将 `^attrs.mem.volatile` 降级为普通指针以绕过 P0 约束的规则，以及含内部可变性静态量与只读静态量的区分：

~~~flurry
struct VolatileReg {
    ^attrs.mem.volatile
    ctrl: u32,
}

-- 拒绝（DR-0015）：安全代码禁止从 volatile 字段投影出逃逸的普通 *u32 指针，
-- 否则下游调用方会将其误当普通内存执行 CSE/重排或带入 pure fn。
fn bad_strip_volatile(reg: *VolatileReg) -> *u32 {
    reg.ctrl
}

-- 拒绝（DR-0016）：即使绑定本身声明为 static（而非 static var），
-- 若内部包含 Sync 内部可变性（如 AtomicU32、Mutex、OnceLock），仍属于可变外部状态，禁止在 pure fn 中读取。
static ATOMIC_SEQ: AtomicU32 = AtomicU32.new(0);

pure fn bad_read_atomic_static() -> u32 {
    ATOMIC_SEQ.load(.relaxed)
}
~~~

### 静态已证 `assumes` 与 P4

当程序验证层已经静态证明某条 `assumes` 检查必然通过时，该检查不会因为源码中仍保留着 `assumes` 语法形式而破坏 P4 纯度：

~~~flurry
pure fn retain(flag: bool) -> bool {
    if flag { assumes flag; } else { assumes not flag; }
    flag
}
~~~

相对地，只要存在任一可达路径未能独立证明该条件，或者企图借 `assumes` 自身发布的事实反证该次检查，编译器都会拒绝将其视为 P4：

~~~flurry
-- 拒绝：缺少前置证明，绝不能把 assumes flag 成功后的事实反过来当作第一次检查已被证明。
pure fn bad_self_bootstrap(flag: bool) -> bool {
    assumes flag;
    flag
}

-- 拒绝：else 分支未证明 x > 0u32，两条到达 assumes 的路径未能统一支持同一结论。
pure fn bad_partial_path(x: u32, fast: bool) -> u32 {
    var v = x;
    if fast {
        v = 1u32;
    }
    assumes v > 0u32;
    v
}
~~~

编译器处理 P4 中的 `assumes` 时遵守六条严格约束：

1. **复用程序验证层证明**：纯度分析可以在私有函数实例上复用程序验证层的路径证明，完整保留条件求值结构，仅排除那些已被证明在当前上下文中不可能触发的拒绝行为。
2. **不改写原 `BodyIr`**：该复用仅作用于纯度分析摘要，不直接改写原始的 `BodyIr`。
3. **全路径一致要求**：每一条能够到达该检查点的分析上下文都必须独立支持“检查必然通过”的同一结论；只要存在任一可达路径未证出，即拒绝放行。
4. **禁止自举循环论证**：未知条件、可能失败的条件、外部写入及未知调用仍一概不能借此通过。尤其**绝不能**把第一次 `assumes flag` 成功后发布的事实反过来当作第一次检查本身已被静态证明的依据。
5. **共享分析预算**：证明尝试与实例/路径复制消耗同一套分析预算；预算不足或证明失败时保守保留原运行时检查（从而无法满足纯度要求）。
6. **不混入 PTC**：程序状态命题始终留在程序验证层处理，绝不向 PTC 提交。

### 递归检查义务、回调环境与闭包工厂

在 P4 纯度分析中，递归函数与高阶回调的核验按严格的状态空间区分，防止通过共享归纳假设绕过纯度检查：

1. **按三元组区分递归检查义务**：每条递归检查义务由 `(函数定义, 类型实参, 已知回调环境)` 唯一标识。
2. **递归调用可更换已知回调**：递归调用允许传入不同的已知回调（包括默认闭包），但**每一个不同的回调环境都必须完整检查函数体**，绝不能直接借用先前另一个回调环境的纯度结论。
3. **严格相同义务才闭合回边**：只有当递归回边回到完全相同的 `(函数, 类型实参, 已知回调环境)` 义务时，才允许闭合递归归纳回边。
4. **预算与单调性约束**：新环境的探索受到深度预算与总工作量预算的硬性约束；类型参数持续增长的递归仍保守拒绝。同时，**P3 绝不沿用这套递归归纳接受规则来证明有限完成（终止性）**。
5. **闭包工厂与嵌套捕获的代码证据**：闭包工厂返回的代码证据显式记录各个捕获槽位上的回调身份，并继续向后续的资源检查传递；同一工厂在不同参数下产生的不同闭包环境绝不能混用依据。嵌套捕获逐层传递代码身份。
6. **枚举分支与待求解状态区分**：当枚举的某个分支不含回调载荷时，分析器不会把该分支载荷的空证据误判为“未知不可信函数”；但携带回调载荷的分支仍必须逐一证明其回调行为满足要求，未知函数或带外部写入的候选绝不能借此混过。此外，内存摘要求解迭代期间出现的“尚无代码结果”仅表示待求解的中间态，绝不能被误当作最终合法的可调用证据——来源未知的回调一律拒绝。

下面的示例具体说明了同环境闭合、异环境独立检查、枚举载荷区分与闭包工厂证据隔离：

~~~flurry
pure fn inc(x: u32) -> u32 { x + 1u32 }
pure fn dec(x: u32) -> u32 { if x > 0u32 { x - 1u32 } else { 0u32 } }
fn log_and_inc(x: u32) -> u32 {
    println("step {}", x);
    x + 1u32
}

-- 接受：第一次递归切换回调环境（inc -> dec），两个已知环境各自完整检查并通过；
-- 第二次再回到相同环境 (step_pair, (), [inc]) 时合法闭合递归回边。
pure fn step_pair(n: u32, cb: fn(u32) -> u32, alt: fn(u32) -> u32) -> u32 {
    if n == 0u32 {
        0u32
    } else {
        step_pair(n - 1u32, alt, cb) + cb(n)
    }
}

pure fn run_pure_pair(n: u32) -> u32 {
    step_pair(n, inc, dec)
}

-- 拒绝：虽然第一轮传入了纯函数 inc，但递归交换环境后必须检查 alt = log_and_inc，
-- 不能借用 inc 环境的纯度结论放行带 I/O 的 log_and_inc。
pure fn bad_mixed_pair(n: u32) -> u32 {
    step_pair(n, inc, log_and_inc)
}

enum StepAction {
    none,
    apply(fn(u32) -> u32),
}

-- 接受：.none 分支不含回调载荷，不误判为未知函数；.apply 分支对已知纯回调 inc 核验通过。
pure fn eval_action(flag: bool, x: u32) -> u32 {
    let act = if flag { StepAction.apply(inc) } else { StepAction.none };
    act match {
        .none => x,
        .apply(f) => f(x),
    }
}

-- 拒绝：.apply 分支携带的 log_and_inc 包含外部 I/O，不能因 .none 分支纯而放行。
pure fn bad_eval_action(flag: bool, x: u32) -> u32 {
    let act = if flag { StepAction.apply(log_and_inc) } else { StepAction.none };
    act match {
        .none => x,
        .apply(f) => f(x),
    }
}
~~~

在闭包工厂场景下，若工厂 `make_runner(cb)` 返回一个捕获了 `cb` 的闭包，则 `make_runner(inc)` 与 `make_runner(log_and_inc)` 虽然源自同一个工厂函数，但其返回的代码证据分别携带不同的捕获槽回调身份，绝不会互相借用或混用纯度依据。

### 只读接收者值输入（`^attrs.purity.value_receiver`）

在面向对象或 trait 抽象中，许多观察型方法（如读取标签、长度、哈希或只读比较）按 `*self` 接收参数以避免按值搬动或复制大对象，但其语义本质上是只读观测接收者当前内容的值纯计算。为此，运行时 trait 可在以 `*self` 开头的 `pure fn` 声明上标注 `^attrs.purity.value_receiver`：

~~~flurry
trait Inspect {
    ^attrs.purity.value_receiver
    pure fn tag(*self) -> u32;
}

struct Header { kind: u32 }

impl Inspect for Header {
    pure fn tag(*self) -> u32 { self.kind.* }
}
~~~

`^attrs.purity.value_receiver` 契约的完整边界如下表所示：

| 维度 | 规范要求 |
|---|---|
| **声明位置** | **仅允许**声明在运行时 `trait` 中以 `*self` 开头的 `pure fn` 上；`impl` 与派生方法自动继承接口契约（且自身仍须写 `pure fn`）。固有方法、自由函数与独立 `impl` **禁止**自行添加此属性 |
| **值输入范围** | 每次调用的显式输入包含接收者在本次观察期间的直接内容，涵盖接收者本身、内嵌值字段以及可静态证明指向这些位置的局部别名 |
| **指针字段边界** | 读取接收者内部的指针字段**仅取得指针位值本身**；沿该指针继续解引用访问其他外部存储需要独立的纯度依据，不在 `value_receiver` 放行范围之内 |
| **禁止行为** | 对接收者写入或终结、易失访问、读取其他指针参数的 pointee，以及调用有外部副作用的函数仍严格受 P4 拒绝；`unsafe` **不解除**这些纯度约束 |
| **调用方责任** | 调用方依然承担对实参存储的 `read` 足迹；通过普通外部指针调用时，该读取不会自动升级为调用者自身的值输入；对调用方内部私有局部对象的读取则可由调用方自身边界消化 |
| **缓存与复制边界** | 两次调用之间若接收者发生写入，输入值即已变化，绝不能仅按指针地址复用旧结果；此契约不要求复制接收者、不授予 `Copy` 能力，也不要求接收者在两次独立调用之间保持不变 |

下面的正反例展示了 `^attrs.purity.value_receiver` 在声明位置、内嵌字段 vs 间接指针字段、以及调用方私有对象消化上的精确边界：

~~~flurry
struct Packet {
    kind: u32,
    ext_payload: *u32,
}

-- 接受：仅读取接收者内嵌字段 kind 与可证指向该字段的局部别名，未追踪 ext_payload 目标。
impl Inspect for Packet {
    pure fn tag(*self) -> u32 {
        let alias = self.kind;
        alias.*
    }
}

-- 接受：调用方在 pure fn 内构造局部私有 Header，对 h.tag() 的读取由调用方自身边界消化。
pure fn local_tag() -> u32 {
    let h = Header { kind: 42u32 };
    h.tag()
}

-- 拒绝：不能在外部指针参数 p 上把 p.tag() 自动当成调用方自身的值输入（须按 P2/P3 计入读取）。
pure fn bad_external_tag(p: *Header) -> u32 {
    p.tag()
}

-- 拒绝：读取指针字段 self.ext_payload 只取得指针值本身；
-- 继续解引用 self.ext_payload.*.* 访问其他外部存储超出 value_receiver 范围。
trait BadInspect {
    ^attrs.purity.value_receiver
    pure fn deep_tag(*self) -> u32;
}

impl BadInspect for Packet {
    pure fn deep_tag(*self) -> u32 {
        self.ext_payload.*.*
    }
}

-- 拒绝：自由函数与固有方法不能自行添加 ^attrs.purity.value_receiver。
^attrs.purity.value_receiver
pure fn bad_free_value_receiver(h: *Header) -> u32 {
    h.kind.*
}
~~~

### 计算边界与私有存储分析

设边界 $B$ 为某个表达式、函数调用或被完整处理的效应计算区域。边界 $B$ 必须对外如实汇总以下三类行为：

1. **对既有可观察区域的作用**：对进入边界 $B$ 之前已经存在的可观察存储区域进行的读取、写入、终结以及保留依赖关系；
2. **控制流与清理行为**：所有实际发生的函数调用、高阶回调、捕获环境访问、效应 handler 行为以及全部正常/异常出口上的隐式 `Drop` 清理；
3. **新资源与身份交付**：新资源的分配、新资源身份的对外交付、对分配器状态产生的影响，以及返回值携带的外部依赖与仿射责任。

#### 私有临时存储的边界隐藏

在边界 $B$ 本次执行期间新建、没有外部别名、且身份从未逃逸出 $B$ 的私有临时存储，可以在边界摘要中完全隐藏。这使得 `pure fn` 的内部实现可以自由使用局部 `var`、局部指针与原地更新，而不丧失值纯性：

~~~flurry
pure fn local_result() -> bool {
    let value = false;
    let p = value.ref;
    let q = p;
    q.* = true;
    value
}
~~~

在上例中，`p` 与 `q` 均指向本次调用栈帧上的私有局部变量 `value`，通过 `q.* = true` 写回只改变了即将销毁的私有临时存储，对调用方完全不可观察。

为了在支持实用局部指针模式的同时杜绝任何健全性漏洞，编译器对私有存储来源与别名追踪执行以下细粒度规则：

1. **分支选择与初始化检查**：通过 `if` 或 `match` 选择指针地址时，分析保留所有分支可能产生的私有目标集合；地址初始化过程中的条件、守卫和语句照常接受纯度检查，但后续经由别名读取时不会重放初始化语句。若读取的是函数指针，还必须合并全部候选目标的代码身份，**绝不能**用其中一个纯函数掩盖另一个未知或带副作用的回调。
2. **重新赋值与不可逆外部污染**：局部指针绑定及其副本保留来源信息；顺序代码与条件分支中的重新赋值会保守合并旧目标与新目标。**一旦任意一次赋值引入了未知或外部来源，该绑定即永久失去私有依据，后续分支也不能凭再一次赋值恢复其私有标记。**
3. **循环的有预算不动点合并**：循环体通过带上限的不动点分析合并回边上的指针来源，并用合并后的完整来源集合重新检查整个循环体；仅检查第一轮迭代绝不足以证明后续轮次的读取仍是私有的。候选集合经去重稳定后才予以接受，预算耗尽时保守拒绝。需要明确的是，该不动点分析**不证明循环终止**，也不改变语言对私有存储的定义。
4. **与资源层职责分离**：把外部指针复制到局部变量中绝不会使其 pointee 变成私有存储；同时，纯度层确立的私有依据绝不替代资源层对存活期、初始化、合法 `Copy` 交付和地址逃逸的核验。
5. **模式绑定、守卫与计算模式（`and expr is pattern`）**：
   - 模式绑定保留已知私有来源（例如 `value.ref match { p => p.* }`）；
   - 模式守卫单独接受行为与纯度检查；`or` 模式仅交付所有可行分支**共同支持**的来源依据；
   - 计算模式 `and expr is pattern` 产出的 `Copy` 指针结果同样携带来源：直接取址、已有指针、可解析字段投影和条件选择均会把实际目标传递给后续绑定；条件中允许包含通过候选观察检查的调用或局部计算（实际只求值一次，且不能改写调用方的指针槽或外部存储）；
   - 条件地址之后的字段投影与指针槽加载继续传递全部可能来源，但必须牢记：**指针槽自身是私有存储，绝不代表槽内指针所指向的区域也是私有存储**；目标在后续访问前若被移动或失效，仍由资源层拒绝；复杂观察块和缺少返回来源契约的计算不能仅凭 `pure` 标记放行。

~~~flurry
pure fn computed_address() -> bool {
    let value = true;
    let _ and value.ref is pointer = false;
    pointer.*
}
~~~

在 `computed_address` 中，`false` 是原始匹配对象，而 `pointer` 绑定的是计算表达式 `value.ref` 的结果，因此它的来源指向私有变量 `value`，而非原始匹配对象。当结果模式附带守卫或继续嵌套计算时（包括原始匹配对象本身为指针的情形，如 `p match { q and q.* is true => q, _ => fallback }`），内存摘要先安装指针来源，再按求值顺序检查守卫和后续计算，绝不会因为来源已确定就跳过对守卫行为的核验，后续计算产生的新绑定也独立携带各自的来源。

6. **指针 `newtype` 包装与解包**：指针的 `newtype` 包装与解包（含多层包装、局部复制、模式绑定与分支合并）完整透传原目标来源，不会把外部存储洗白成私有存储；循环中若某次赋值引入外部目标，回边合并后同样失去私有依据；复制与解包本身的合法性由资源层独立核验。

下面的示例集中展示了分支不可逆外部污染、循环回边不动点合并以及指针 `newtype` 包装透传来源的判定边界：

~~~flurry
newtype BoolPtr = *bool;

-- 接受：多层指针 newtype 包装与解包透传私有来源 local，读写仍局限于本次调用。
pure fn wrapped_private_ptr() -> bool {
    var local = false;
    let wrapped = local.ref.as(BoolPtr);
    let unwrapped = wrapped.as(*bool);
    unwrapped.* = true;
    local
}

-- 拒绝：newtype 包装不会把外部指针 ext 洗白为私有存储。
pure fn bad_wrapped_external(ext: *bool) -> bool {
    let wrapped = ext.as(BoolPtr);
    wrapped.as(*bool).*
}

-- 拒绝：一旦分支引入外部来源 ext，绑定 p 永久失去私有依据；
-- 即使后续顺序代码再把 local.ref 赋给 p，也不能恢复其私有标记。
pure fn bad_poisoned_reassign(flag: bool, ext: *bool) -> bool {
    var local = true;
    var p = local.ref;
    if flag {
        p = ext;
    }
    p = local.ref;
    p.*
}

-- 拒绝：循环第一轮 p 指向 local，但回边赋值引入外部指针 ext；
-- 不动点合并后循环体重新检查发现 p 可能指向外部目标，因此拒绝。
pure fn bad_loop_backedge(n: u32, ext: *bool) -> bool {
    var local = false;
    var p = local.ref;
    var i = 0u32;
    var acc = false;
    while i < n {
        acc = p.*;
        p = ext;
        i = i + 1u32;
    }
    acc
}
~~~

7. **多级私有指针槽**：读取私有指针槽时，分析继续递归追查槽内所存地址的来源：

~~~flurry
pure fn update_private() -> bool {
    var flag = false;
    let p = flag.ref;
    let slot = p.ref;
    slot.*.* = true;
    flag
}

-- 拒绝：slot 自身虽是私有指针槽（第一次 slot.* 读取私有槽），
-- 但槽内保存的是外部地址 ext，第二次解引用 slot.*.* 读写外部存储，违反 P4。
pure fn bad_external_in_private_slot(ext: *bool) -> bool {
    let p = ext;
    let slot = p.ref;
    slot.*.*
}
~~~

在 `update_private` 中，`slot` 指向私有变量 `p`，`p` 指向私有变量 `flag`，因此两级解引用写回仍局限于本次调用私有存储。而在 `bad_external_in_private_slot` 中，只有第一次 `slot.*` 是私有槽读取，随后的目标访问 `slot.*.*` 指向外部存储，不能借此取得 P4 依据。当条件选择多个指针槽时，所有候选槽内的目标都必须具有私有来源；对槽变量的重新赋值同样纳入来源合并，不能冻结取址时的旧快照。

8. **纯数据 `newtype` / 聚合值的私有写回**：私有写回允许整体替换具备合法 `Copy` 依据的纯数据 `newtype` 或聚合值，前提是表示检查已排除内部包含指针与代码成员，且资源层另行确认目标已初始化、复制合法以及清理责任一致。该规则不接纳会改变指针来源或函数候选的写回——此类更新必须使用对应的指针/代码来源更新规则，不能沿用写回前的旧依据：

~~~flurry
struct Point {
    x: i32,
    y: i32,
}
derive Clone, Copy for Point;

-- 接受：Point 仅含纯标量成员且具备合法 Copy 依据，私有整体写回合法。
pure fn replace_private_point() -> i32 {
    var pt = Point { x: 1, y: 2 };
    let p = pt.ref;
    p.* = Point { x: 10, y: 20 };
    pt.x + pt.y
}
~~~

9. **块结果与函数槽动态改写**：块表达式结果可以正常传递私有来源（例如 `let p = do { let q = value.ref; q };`）：离开块时结束的是内层别名绑定 `q`，外层 `value` 的存活期不受影响；但若 `value` 本身声明在该块内部，则绝不能通过返回其地址延长生命期。此外，地址证据标识的是**存储位置**而非其中函数值的不可变快照——若后续改写了某个函数指针槽，经由任意别名发起调用时都必须核验该槽当前可能包含的全部代码候选：

~~~flurry
pure fn block_alias_ok() -> bool {
    var value = false;
    let p = do {
        let q = value.ref;
        q
    };
    p.* = true;
    value
}

-- 拒绝：虽然 slot_alias 是在槽中保存纯函数 inc 时取得的，
-- 但随后该槽被改写为带 I/O 的 log_and_inc；经别名调用须核验槽中全部当前代码候选。
pure fn bad_mutated_fn_slot(flag: bool) -> u32 {
    var f: fn(u32) -> u32 = inc;
    let slot_alias = f.ref;
    if flag {
        f = log_and_inc;
    }
    slot_alias.*(1u32)
}
~~~

10. **按值传入参数与仿射移交的区分**：
    - **按值传入 ≠ 可隐藏私有 scratch**：按值接管一个来自调用方的 `String` 并在内部释放其堆缓冲区、改动外部 allocator 或输出日志，仍属于可观察外部效果，不能隐藏；将局部变量地址转为整数并对外泄露，也不算未逃逸。
    - **仿射责任转交与状态写入分别记录**：单纯将值及其清理责任从参数原样移交到返回值，由编译器单独记录为仿射流，不会自动降级成外部状态写入；但真实的释放、可观察分配与析构清理效果必须如实计入纯度金字塔判定。

### 不同使用位置的保证

纯度与确定性要求会随语法位置的不同而变化：

| 使用位置 | 要求与精确解释 |
|---|---|
| 普通表达式 / 普通 `fn` | 可位于 P0–P5 任意层级，按实际契约执行；即使是 P0 函数内部，有独立证据的子表达式仍可单独优化 |
| runtime `pure fn` | 显式承诺 P4；不自动承诺终止，主体实现仍须完整核验 |
| 可执行 `spec fn` / 计算真值的 `predicate` | 要求 P3 加确定性、入口条件下全定义以及适合规格的结果；状态参数可以是逻辑快照 |
| 纯逻辑规格 | 描述明确状态下的数学命题，不因被声明就自动获得可执行判定器，也不强求所有逻辑命题皆可判定 |
| 描述内存效果的 `spec fn`（原 predicate 角色） | `read` / `write` / `kill` 等属于规格构造，不是实际执行这些内存动作；须区分规格含义与可执行判定器 |
| `MemoryView` 构造 | 元层/规格层构造区域描述，不偷偷执行 runtime 内存读写；为执行生成的寻址、读取和检查代码按各自运行时行为分析 |
| `case` / pattern view | 元层 elaboration 与生成的 runtime 代码分开；生成代码可以有已交付的状态效果，不因名称含 view 就默认纯 |
| 模式 guard | 若证明具备某一级纯度即可应用对应优化；带有合法副作用的 guard 严格按生成的实际控制流顺序执行 |
| `assumes` 的判定主体 | 只观察合法输入/状态，成功才发布事实；失败报告、中止及监控设施另计行为效果 |
| `verified` 主体 | 允许包含写入与资源操作，纯度不是进入 `verified` 的前置条件；由 OSL 等方法证明其完整规格 |
| 回调 / 闭包 | 构造、调用与销毁（`Drop`）三阶段分别求摘要；复杂高阶关系依赖显式契约与 `assumes`，不要求 `safe` 自动推导完整全局关系 |

关于可执行规格与纯逻辑规格的补充界限：

- 可执行 `spec fn` / `predicate` 的“全定义”仅针对已声明的有效输入与合法状态。默认情况下，编译器可从有限直线计算、有界遍历以及已核验的库契约直接取得有限完成依据；一般递归不要求 `safe` 自动证明终止。超出默认范围时，应使用 `verified` 证明或已核验的判定实现——**绝不能**把一次运行超时或陷入 trap 当作谓词返回 `false`。
- 不可执行的数学逻辑规格与可执行 runtime checker 必须严格分清：某条数学规格成立，不代表已经自动拥有可运行的判定算法；反过来，一个会修改被验证对象的算法也不能无条件充当同一规格的只读判定器。

### `unsafe` 与行为保证

Flurry 将“实现是否依赖 `unsafe` 的审计信息”与“调用者可依赖的行为纯度契约”完全分开保存：

- 底层包含 `unsafe` 的安全封装，可以通过完整核验的证明或明确的可信契约对外交付特定纯度层级；缺少契约时，编译器一律保守归入最低安全假设。
- 阻断审计标记向上传播，**绝不会**消除实现中真实存在的 I/O 输出、外部写入或资源终结。runtime `pure` 不是任意免检的信任后门，所有底层可信边界的责任都必须明确记录并受审计。

## 常见示例

### 1. 局部 `var` 不妨碍值纯与总值纯

~~~flurry
pure fn smaller(left: u32, right: u32) -> u32 {
    var result = left;
    if right < result {
        result = right;
    }
    result
}
~~~

`result` 的存储槽完全属于本次调用的私有临时存储，没有地址逃逸、没有分配器交互、也没有隐式清理副作用；其结果仅取决于输入 `left` 与 `right` 且在有限步内必然完成，因此不仅满足显式声明的 P4，还能由编译器进一步判定为 **P5**。

### 2. 观测只读（P2）在内容更新后不能复用

~~~flurry
fn load_value(source: *i32) -> i32
where outcomes read(source)
{
    source.*
}

test {
    var value = 1i32;
    let first = load_value(value.ref);
    value = 2i32;
    let second = load_value(value.ref);
    println("{} {}", first, second);
}
~~~

程序输出 `1 2`。`load_value` 的一般接口级别为 **P2（观测只读）**：两次调用传入的指针位值完全相同，但期间 `value = 2i32` 推进了目标的内容版本，因此优化器绝不能仅以“(函数入口, 指针位值)”作为键来复用 `first`。相对地，在一段已被证明不存在相关写入或终结的区间内，相邻的 `load_value(value.ref)` 调用可以局部升格为 **P3** 并安全复用，且无需把整块内存复制出来再作为值参数重传。

### 3. 无外部效果的发散（P4）不能随意删除

~~~flurry
pure fn spin() {
    while true {}
}

fn never_prints() {
    spin();
    println("done");
}
~~~

`spin` 不读也不写外部可变状态，满足 **P4**，但它可能永不终止，因此**不是 P5**。如果优化器因为返回值未使用就删掉 `spin()`，程序会从永不输出变成输出 `done`，彻底改变可观察行为。

相对地，如果某个确定性的 P4 计算已经在当前控制流路径上**支配性地成功返回过一次**，那么在相同输入与稳定依赖下消除后续重复求值（CSE）并不一定要求证明它对所有输入都终止——因为支配点上的成功返回本身已经为当前输入确立了“该次调用会完成”的事实。

### 4. 整个函数是 P5，不代表内部指令能无条件上提

~~~flurry
pure fn value_or_zero(values: Array<i32, n>, index: usize) -> i32
where n: usize
{
    if index < n {
        values[index]
    } else {
        0
    }
}
~~~

当数组作为合法值传入时，`value_or_zero` 整体对所有输入都有限完成（**P5**）。然而，其 `if` 分支内部的 `values[index]` 依赖分支条件 `index < n` 作为前置安全前提。优化器绝不能因为外层函数是 P5，就将 `values[index]` 的内存读取无条件推测上提到 `if index < n` 判断之前。纯度标签约束的是整个边界；内部每条操作的入口条件仍须逐项保留。

### 5. `predicate` 可观测状态，但事实带版本且 `assumes` 并非死代码

~~~flurry
predicate below_limit(source: *u32, limit: u32) {
    source.* < limit
}

fn read_bounded(source: *u32) -> u32 {
    assumes below_limit(source, 10);
    source.*
}
~~~

读取 `source` 的存活与可读前提必须先行成立，`predicate` 本身不会凭空制造解引用许可。该谓词是对某个合法内存状态版本的确定观察，不要求数据位于只读常量区。

`assumes` 成功通过后发布的事实精确绑定到当前内容版本：如果后续 `source.*` 被改写为 `12`，原有事实立即失效。引用有效性、内容版本与检查结果全部由程序验证层维护，`predicate` 不标 `comptime`，也不进入 PTC。此外，运行时判定失败时的报错、控制转移与清理属于 `assumes` 动作的真实行为，优化器绝不能因为判定主体本身只读，就把整条 `assumes` 当成没有可观察效果的死代码删掉。

### 6. 纯测试仍须保持优先选择次序

~~~flurry
fn classify(value: u32) -> u32 {
    if value < 10 {
        1
    } else if value < 100 {
        2
    } else {
        3
    }
}
~~~

两个比较表达式均为 **P5**，但若颠倒两层判断次序，输入 `3` 会从返回 `1` 变成返回 `2`。模式匹配优化同样必须严格保持编译期展开所确定的臂优先级：编译器在有充分证据时可以重组决策树、合并公共测试或并行准备彼此独立的纯测试结果，再按原语义选出获胜臂，但绝不能以“测试只读”为由改变匹配优先顺序；依赖前项绑定、枚举 tag 或合法区间的后项测试，更必须保留其数据与有效性前置依赖。`TuplePatternView` 等视图协议在编译期展开出这些测试与控制流，上述纯度分析仅作用于生成的 runtime 代码。

### 7. 新建拥有值必须保留独立资源身份

~~~flurry
fn fresh_text() -> String {
    "same".to_string()
}

test {
    let first = fresh_text();
    let second = fresh_text();
    println("{} {}", first.as_str(), second.as_str());
}
~~~

尽管两次调用返回的字符内容同为 `"same"`，但按照 `String` 与分配器的真实契约，两次构造分别交付两份独立的堆缓冲区所有权，且可能伴随不同的分配失败路径、分配器状态变化以及各自独立的析构行为。因此优化器绝不能把 `second` 合并为 `first` 的按位副本。已封闭的分配器契约可归入 **P1**，影响未知时归入 **P0**，绝不能仅因内容相等就判为 P4。若某库提供专门的不可变共享表示，则按其真实的共享与引用释放契约另行分析。

### 8. 源码未见显式 I/O，退出清理仍可降为 P0

~~~flurry
struct Trace {
    id: u32,
}

impl Drop for Trace {
    fn drop(*self) {
        println("drop {}", self.id.*);
    }
}

fn apparently_quiet() {
    let local = Trace { id: 7 };
}
~~~

`apparently_quiet` 的源码体中没有任何直接打印调用，但局部变量 `local` 在离开作用域时会触发 `Trace.drop` 并产生外部输出，因此整个函数的真实纯度层级为 **P0**。局部变量不逃逸，绝不能掩盖其隐式 `Drop` 产生的可观察外部行为。

同理，当一段代码使用效应处理器 `expr# { ... }` 处理掉了某个代数效应标签时，实际 `handler` 内部执行的内存写入与系统调用依然计入该边界的组合行为：只有组合后的全部实现均无剩余外部可观察事件，才能获得更强的纯度摘要，而不是仅仅因为外层效应行变成了空集。

### 9. 仿射责任交付与外部状态写入正交记录

~~~flurry
fn pass_text(value: String) -> String {
    value
}
~~~

若 `String` 的移动契约仅将描述符以及同一块堆缓冲区的清理责任原样交付给返回值，`pass_text` 的函数体本身具备值纯（P4/P5）的纯度摘要——它既未 `kill` 字符缓冲区，也未创建新的堆分配身份。但与此同时，调用方在仿射资源流上依然**消耗**了传入 `String` 的所有权：优化器绝不能因为主体是纯的，就把一次按值交付复制成两次，也必须严格保留最终由谁、在何时触发 `Drop` 的语义。

### 10. 有界写入（P1）在分离证据下仍可局部重排

~~~flurry
struct Pair {
    left: i32,
    right: i32,
}

fn set_left(pair: *Pair, value: i32)
where outcomes write(pair.left)
{
    pair.left.* = value;
}

fn set_right(pair: *Pair, value: i32)
where outcomes write(pair.right)
{
    pair.right.* = value;
}

fn set_both(pair: *Pair) {
    set_left(pair, 1);
    set_right(pair, 2);
}
~~~

`set_left` 与 `set_right` 均为 **P1（有界状态变更）**。在 `set_both` 中，结合 `Pair` 的结构体布局（`separated(pair.left, pair.right)`）、已满足的调用前提、两次写入均有限完成且无其他外部事件或析构清理，编译器可以安全交换这两次写入的顺序而不改变任何可观察结果。需要警惕两点：

- 分离依据来自 `MemoryView` 与真实布局，绝不能仅凭字段名不同就推广到 `union` 或可能重叠的视图；
- 顺序语义下允许重排，**并不自动蕴含**并发观察模型下允许任意重排；涉及跨线程可见性时仍须遵守并发内存序契约。

### 11. 拒绝反例：静态可变存储与易失访问禁止进入 `pure fn`

~~~flurry
static LUT: Array<u8, 4> = [1, 2, 3, 4];
static var global_hits: u32 = 0;

struct MmioReg {
    ^attrs.mem.volatile
    status: u32,
}

-- 接受（DR-0016）：只读无内部可变性的 static 属于常量存储，允许在 pure fn 中安全读取。
pure fn lookup(idx: usize) -> u8
where requires idx < 4
{
    LUT[idx]
}

-- 拒绝（DR-0016）：static var 属于可变外部状态（非 P4），禁止出现在 pure fn 中。
pure fn bad_read_static_var() -> u32 {
    unsafe { global_hits }
}

-- 拒绝（DR-0015）：读写 volatile 字段属于 P0，禁止出现在 pure fn 中。
pure fn bad_read_mmio(reg: *MmioReg) -> u32 {
    reg.status.*
}
~~~

## 与 Rust / Zig / C / C++ 的关键差异

- **与 Rust `const fn` / C++ `constexpr` / Zig `comptime` 的对比**：这些机制的核心定位是“能否在编译期求值”，它们并不直接等同于一套完整的运行时纯度分层或运行时终止性保证。Flurry 将执行阶段（`comptime` vs runtime）与运行时纯度层级（P0–P5）严格正交分离。
- **与 C / C++ 编译器属性及 LLVM IR 属性的对比**：C/C++ 编译器和 LLVM 通过一组独立的函数属性（如内存效果、返回保证、可推测执行等，参见 [LLVM 函数属性](https://llvm.org/docs/LangRef.html#function-attributes)）分别表达不同优化前提。这恰恰印证了单一的 `readonly` 或 `pure` 标记不足以安全授权所有变换；Flurry 在源语言和验证层就将这些保证显式拆分为六层纯度与独立摘要维度，使高层语义能够精确、逐项地翻译到后端属性。

## 运行时实现设计引导

1. **零运行时纯度标签**：纯度层级完全停留在静态分析与优化阶段，不要求在运行时为值、闭包或函数指针携带任何纯度标签。未触发静态消除或移动的操作照常执行。
2. **缓存键与版本一致性**：应用层或运行时实现记忆化缓存时，缓存键必须完整涵盖计算所依赖的全部状态维度。当可变存储的身份相同但内容版本已推进时，绝不能复用旧值；若依靠动态版本号校验，校验与失效维护本身的开销和并发顺序也必须计入行为设计。
3. **封闭效应计算的真实组合摘要**：一个被 handler 完整处理掉的效应计算，能否获得更强纯度保证，取决于原计算、handler 实现及其捕获环境的**组合行为**；效应行变空本身绝不意味着 handler 内部没有系统调用、失败路径或资源责任变化。

## 编译器实现引导

### 分析摘要

对于任意边界 $B$，编译器构造结构化的行为摘要 `Summary(B)`，而非单一整数等级：

~~~text
Summary(B) =
  读取／写入／终结足迹与依赖身份
  入口条件、相关状态版本、执行上下文依赖
  结果依赖、仿射责任转移、新身份与逃逸
  外界事件、同步／volatile／atomic 等顺序要求
  完成方式：正常结果、错误值、检查失败、挂起、其他控制转移、可能发散
  依据来源：本地推导、已核验契约、verified 证明、受检动态依据、可信底层边界
~~~

摘要中的各项保证可以独立成立。当某一项依据缺失时，编译器对该项采取保守结论，绝不因为综合纯度等级较高就顺带假定所有变换条件均已满足。

分析与优化实现必须严防以下四类经典混淆：

1. **无写入 ≠ 无事件**：原子读取、volatile 读取、MMIO 设备观测和同步原语具有不可删除、不可随意合并的次数与顺序语义。它们一律归入 **P0**，同时在摘要中保留更精细的同步描述以供并发协议分析使用。
2. **无内存效果 ≠ 可随意复制或删除调用**：输入或返回值可能携带 `Once` 仿射责任。删除一条调用指令绝不意味着可以顺带丢弃实参表达式求值、所有权转移语义或结果清理。
3. **相同内容 ≠ 相同身份**：两次构造产生内容相同的拥有型资源（如两个 `"same"` 字符串），承载的是两份独立资源责任，绝不能合并成同一份身份。
4. **确定计算 ≠ 任意代数恒等式成立**：浮点运算结合律、整数溢出边界、错误传播顺序均严格遵守实际运算语义；`pure` 标注绝不凭空授予浮点重结合或忽略溢出的额外代数公理。

同时，必须清晰区分三个核心资源 trait 在纯度分析中的角色：

- **`Copy`**：仅表示按位表示复制合法；复制一个指针得到的副本仍指向同一目标存储。
- **`Clone`**：是一次拥有独立函数契约的普通调用，其实现可能读取外部存储、执行堆分配或修改原子引用计数，因此**绝不能**仅凭 trait 名字 `Clone` 就认定其纯度。
- **`Once`**：约束的是仿射责任的最终交付次数，不能因此把交付之前通过合法借用/观察进行的多次只读访问误判为重复消耗。

### 摘要实战示意与四类反例

以 `set_left(pair: *Pair, value: i32)` 为例，其完整的结构化 `Summary(B)` 包含：

| 摘要维度 | `set_left(pair, value)` 的摘要值 |
|---|---|
| 读取/写入/终结足迹 | `write(pair.left)`；无 `read`、无 `kill` |
| 入口条件与状态版本 | `pair` 及 `pair.left` 存活且 `pair.ghost.mutability == .writable`；写后递增 `pair.left` 内容版本 |
| 结果依赖与仿射责任 | 返回 unit；不转移所有权、不创建新资源身份、不产生地址逃逸 |
| 外界事件与顺序要求 | 无 `system()`、无 `volatile`、无 `atomic` 同步事件 |
| 完成方式 | 在入口条件满足下必然有限完成并正常返回（无 trap、无发散） |
| 依据来源 | 本地主体推导并与显式 `outcomes write(pair.left)` 核验一致 -> 综合判定 **P1 + 有限完成** |

对照上文四条防混淆原则，下列四个反例说明了为何绝不能仅凭直觉简化摘要：

1. **无写入 ≠ 无事件**：从 `AtomicU32.load(.acquire)` 或 `^attrs.mem.volatile` 寄存器连续读取两次，均未产生任何写入，但两次读取的次数与跨线程/硬件同步次序必须原样保留，禁止合并或删除。
2. **无内存效果 ≠ 可随意复制调用**：`pass_text(s)` 不修改任何内存，但消费 `s` 的 `Once` 所有权；若把 `pass_text(s)` 复制成两次调用或跳过实参表达式的求值与清理，会直接破坏仿射健全性。
3. **相同内容 ≠ 相同身份**：两次调用 `fresh_text()` 都生成内容为 `"same"` 的 `String`，但它们在堆上占据独立分配并分别绑定独立 `Drop`，绝不能合并。
4. **确定计算 ≠ 任意代数恒等式**：在 `pure fn sum3(a: f64, b: f64, c: f64) -> f64 { (a + b) + c }` 中，`pure` 并不授权把 `(a + b) + c` 重排为 `a + (b + c)`，因为 IEEE-754 浮点加法不满足结合律。

### 各项变换的依据

下表给出了常见编译器优化变换的**充分条件**。只要任一项核心前提无法建立依据，编译器必须保留原始计算，而无需试图判定所有程序的完全语义等价。

> [!IMPORTANT]
> 优化级别（`-O0` 至 `-O3`）只决定编译器搜索和应用变换的积极程度，**绝不**改变下列语义前提；最高优化级别也不能以任何理由放宽对失败路径、发散行为或清理责任的保留要求。

| 变换 | 必须全部满足的核心检查条件 |
|---|---|
| **复用重复求值（CSE）** | 输入、调用身份与全部依赖版本完全相同；已有结果支配新位置；不存在必须保留的外部事件或新资源身份；结果复用与仿射责任相容 |
| **删除未使用求值（DCE）** | 不存在必须保留的外部行为、事件或清理；能够排除可观察失败、挂起及发散（或有等价的局部控制流证明）；实参求值不能被顺带静默丢弃 |
| **循环外提（LICM）** | 数据依赖与内存状态版本在整个移动范围内保持稳定；**即使循环执行零次**，新位置也满足全部访问前提与有限完成条件；不破坏资源责任与清理次序 |
| **从分支内提前推测求值** | 新位置已满足表达式的全部入口前提；额外执行不会引入新的失败、发散、外部事件或身份差异；完整保留所有必要的前置边界/有效性检查 |
| **交换两个计算（$A; B \to B; A$）** | 彼此无数据值依赖；$A$ 的写/终结足迹与 $B$ 的读/写/有效性需求分离，且反向亦然（同时检查双向写冲突）；控制流、外部事件与资源责任转移均可交换 |
| **并行执行** | 满足上述交换条件之外，还需具备并发访问资格、合法的线程/handler 上下文，以及取消与终结协议；两次普通 `read` 本身不构成完整并行安全证明 |
| **重排模式测试** | 满足相应纯度与依赖条件，并严格保持匹配臂优先顺序、前缀绑定依赖、失败控制流以及实际析构清理 |

以计算交换为例：记 $\text{Mut}(A) = \text{write}(A) \cup \text{kill}(A)$，$\text{Need}(B)$ 包含 $B$ 的读取区域及其全部继续有效所需区域。$\text{Mut}(A) \perp \text{Need}(B)$ 仅仅是重排条件的一部分，还必须对称核验 $\text{Mut}(B) \perp \text{Need}(A)$、写-写冲突 $\text{write}(A) \perp \text{write}(B)$、资源责任流以及外界事件次序：

| 冲突检查项 | 检查公式 | 若不满足将导致的错误 |
|---|---|---|
| 写后读（RAW）/ 终结后使用 | $\text{Mut}(A) \perp \text{Need}(B)$ | 交换后 $B$ 读到旧值或访问到尚未来得及准备/已失效的区域 |
| 读后写（WAR）/ 使用后终结 | $\text{Mut}(B) \perp \text{Need}(A)$ | 交换后 $A$ 读到 $B$ 提前写入的新值或访问到被 $B$ 提前 `kill` 的对象 |
| 写后写（WAW） | $\text{write}(A) \perp \text{write}(B)$ | 交换后同一存储槽最终留下的覆盖值颠倒 |
| 控制/事件/责任可交换 | 无数据流、无外部事件序依赖、无清理次序耦合 | 交换后输出顺序、错误早退点或 `Drop` 析构顺序改变 |

向底层后端翻译属性时同样不能简单粗暴：不能把 P4 直接映射成 LLVM `memory(none)`，也不能把 P2 直接映射成 `readonly`——后端属性各自带有关于捕获、内存位置范围、异常退出与返回保证的精确契约，编译器必须依据 `Summary(B)` 逐项安全翻译已成立的保证（参见 [LLVM 内存效果与其他函数属性](https://llvm.org/docs/LangRef.html#function-attributes)）。

### 计算与核验流水线

纯度分析按六个步骤在归一化中间表示（NIR）上完成：

1. **收集操作与清理行为**：在 NIR 上收集全部内存操作、函数调用以及所有正常/异常路径上的显式与隐式清理行为；
2. **识别计算边界与私有存储**：确定边界 $B$，依据逃逸分析结果将未逃逸的局部私有存储从外部摘要中隐藏；
3. **合成控制流转移**：顺序合成语句的状态转移；在分支汇合点保留可能发生效果的并集，并仅保留所有分支共同成立的保证（交集）；
4. **跨调用契约代入**：按被调契约将形参区域、捕获环境与上下文依赖替换为实际调用点参数；
5. **推导层级与核验显式 `pure`**：综合得出最高可证纯度层级及各项独立保证，严格核验所有显式 `pure fn` 声明；
6. **变换点二次局部核验**：每项优化在执行移动、复用或删除前，针对实际移动区间重新检查状态版本、入口前提、控制流与资源责任。

无法证明终止的 P4 计算仍可合法用于所有只要求 P4 的位置，但因缺少有限完成证据，编译器不会据此执行死代码删除或推测执行；反之，外层为 P0 的函数中，凡是具备独立充分证据的内部子表达式仍可照常优化。

整套分析复用[契约、推导与验证](contracts-and-verification.md)中的预算控制与证明来源：编译器不通过 PTC 求解程序行为，也不要求 `safe` 自动证明任意高阶函数的全局纯性；复杂性质交由显式契约、`verified` 证明或具备真实观察能力的运行时验证支撑。

### `let-else` 的纯度路径

在 runtime `pure fn` 中，编译器对 `let-else` 的**成功路径**与**发散失败路径**实施隔离核验：

~~~flurry
pure fn checked_flag(flag: bool) -> bool {
    let true = flag else {
        return false;
    };
    true
}
~~~

具体规则如下：

1. **失败路径与成功路径严格隔离**：失败分支绝不能引用尚未交付的模式绑定；失败分支内部产生的局部代码候选或指针状态也不会向后污染成功路径。
2. **双路径均承担清理与调用义务**：成功路径与失败路径各自独立核验隐式析构与实际调用的纯度与资源责任。
3. **提前返回函数值的候选保留**：当 `else` 分支提前返回一个函数值或闭包时，函数总摘要必须合并并保留该失败出口的代码候选，绝不能只依据成功路径的返回值去证明调用方的后续调用是纯的。
4. **默认实参调用中的 `let-else`**：默认实参表达式或其供应函数中的 `let-else` 同样可以合法通过检查，但必须**分别证明两条路径均有限完成且满足 P3 观察要求**。失败分支里的无限循环、发散递归或外部写入不会因为采用了提前返回语法而获得豁免。
5. **有限完成覆盖隐式 `Drop`**：即使默认实参的供应函数声明为 runtime `pure fn`，只要其任意出口选中的 `Drop` 实现可能发散，该函数仍不能作为有限默认值供应函数。此外，只读指针默认值在每次调用时观察当次的内存状态，P3 依据绝不授权跨独立调用复用先前读到的旧值。

下面的正反例展示了 `let-else` 早退代码候选合并与默认实参供应函数终止性检查：

~~~flurry
-- 拒绝：虽然成功路径返回纯函数 inc，但 else 失败出口提前返回了带 I/O 的 log_and_inc；
-- 合并全部出口的代码候选后，后续在 pure fn 中调用该返回值会被拒绝。
pure fn pick_handler(flag: bool) -> fn(u32) -> u32 {
    let true = flag else {
        return log_and_inc;
    };
    inc
}

pure fn bad_call_picked(flag: bool) -> u32 {
    let h = pick_handler(flag);
    h(1u32)
}

-- 拒绝作为默认实参供应函数：else 分支包含无限循环，不满足双路径有限完成要求。
pure fn supply_divergent_else(flag: bool) -> bool {
    let true = flag else {
        while true {}
        return false;
    };
    true
}

struct SpinDrop {}
impl Drop for SpinDrop {
    fn drop(*self) {
        while true {}
    }
}

-- 拒绝作为默认实参供应函数：即使函数本身标注 pure fn，退出时隐式 Drop 可能发散，
-- 不能满足默认实参供应函数的有限完成义务。
pure fn supply_with_divergent_drop() -> bool {
    let _guard = SpinDrop {};
    true
}
~~~

### 默认表达式的资源验证边界与 `Copy` / `Drop` 协议

当已绑定 `Drop` 协议且外部输入具备安全复制依据时，函数默认实参表达式可以直接构造局部仿射实参并传给默认值供应函数：

~~~flurry
trait Copy {}
trait Drop { fn drop(*self); }

struct Flag { value: bool }
impl Copy for Flag {}
struct Owned {}
impl Drop for Owned { fn drop(*self) {} }

fn consume(value: Owned, flag: Flag) -> bool { flag.value }
fn take(flag: Flag, .result: bool = consume(Owned {}, flag)) -> bool {
    result and flag.value
}
fn run() -> bool { take(Flag { value: true }) }
~~~

围绕默认表达式及其内部值加载，编译器执行五条严格边界规则：

1. **独立的默认表达式资源验证边界**：编译器为整个默认表达式建立独立的资源验证边界，完整核验实参准备、调用交付、所有新建临时值以及所有出口路径上的析构清理，而不仅仅检查被调供应函数体。该边界拥有其内部新建的临时值（如上例中的 `Owned {}`），**绝不**夺取调用方仿射参数的所有权，也**禁止**改写外部绑定。外部非 `Copy` 绑定继续沿用只读观察检查，绝不能借默认实参求值被隐式消费。
2. **用户 `Copy` 的表示与析构一致性检查**：可安全复制的输入包含通过已绑定 `Copy` 协议获得完整复制依据的用户类型（如上例的 `Flag`）。但仅仅查到一行 `impl Copy` 远远不够——编译器必须同时核验该类型底层表示中的全部成员与清理责任均允许按位复制；**带有自定义 `Drop` 析构函数的类型绝不能借标记 `impl Copy` 绕过检查**。
3. **指针 `newtype` 默认值与调用点二次核验**：上述复制规则同样适用于复制资格已核验的指针 `newtype`，且复制严格保留原目标存储来源。P3 分析可以在“假设输入指针有效”的前提下检查只读供应函数，但每次实际调用点仍必须独立核验输入目标的存活期、初始化状态与合法访问范围：把已经移出的对象地址传入默认值供应函数仍是编译错误，向外部目标执行写入同样不满足 P3；两次调用之间若目标存储发生改变，默认值分别读取各次调用时的最新值。
4. **指针整值加载必须核验外层完整 `Copy` 依据**：通过指针解引用加载整个用户定义值时（例如 `let copied = p.*; copied.value`），第一步 `p.*` 已经执行了对整个外层值的加载与复制，绝不能仅仅因为随后读取的字段 `copied.value` 是 `bool` 就省略外层类型的完整 `Copy` 检查。当默认表达式或供应函数处于资源验证边界内时，该项检查由资源层完整把关；缺少合法 `Copy` 依据或带有自定义析构的类型一律禁止如此整值加载。

下面的反例汇总了上述默认表达式资源边界与整值加载的拒绝情形：

~~~flurry
struct NonCopyBox {
    value: bool,
}
impl Drop for NonCopyBox {
    fn drop(*self) {}
}

-- 拒绝：p.* 先尝试按值加载整个 NonCopyBox（带自定义 Drop 且无合法 Copy 依据）；
-- 不能因为后续只读取了 bool 字段 copied.value 就省略外层 Copy 核验。
fn bad_whole_load(p: *NonCopyBox) -> bool {
    let copied = p.*;
    copied.value
}

-- 接受：直接做字段指针投影再读取 Copy 标量字段，未复制整个 NonCopyBox。
fn ok_field_load(p: *NonCopyBox) -> bool {
    p.value.*
}

-- 拒绝：外部非 Copy 绑定不能借默认实参求值被隐式消费，
-- 且把已经移出的对象地址传给默认值供应函数同样在调用点被资源层拒绝。
fn read_flag_ptr(p: *Flag) -> bool
where outcomes read(p)
{
    p.value.*
}

fn use_ptr_default(p: *Flag, .cached: bool = read_flag_ptr(p)) -> bool {
    cached
}

fn bad_call_moved_default() -> bool {
    let owned = NonCopyBox { value: true };
    let moved = owned;
    let _ = moved;
    -- owned 已移出，传其地址给任何默认实参供应函数均在调用点被拒绝。
    ok_field_load(owned.ref)
}
~~~

## 与相邻规范的交互

| 相关章节 | 与运行时纯度的衔接点 |
|---|---|
| [Comptime 函数、纯性与范式](../comptime/purity-and-normal-form.md) | 区分编译期 `comptime pure` 终止与范式策略和运行时 `pure fn`（P4）边界 |
| [内存视图](memory-views.md) | 提供区域身份、`Singleton` / `Summary` 基数与 `separated` 证据，支撑私有存储分析与 P1 重排 |
| [内存效果](memory-effects.md) | 提供 `read` / `write` / `kill` / `move` / `connect` / `system` 足迹及 `outcomes` 契约 |
| [可达依赖与有效性](reachability.md) | 与纯度分析正交协作：纯度私有依据绝不替代资源层的存活、初始化、合法 `Copy` 与逃逸检查 |
| [契约、推导与验证](contracts-and-verification.md) | 共享证明预算、三值结果语义与静态已证 `assumes` 的复用机制 |
| [自动清理](drop-elaboration.md) | 将隐式 `Drop` 析构行为与终止性义务完整计入计算边界与默认实参验证边界 |
| [Once、Clone、Copy](once-clone-copy.md) | 界定 `Once` 责任交付、`Clone` 独立契约与 `Copy` 表示一致性对优化变换的约束 |
