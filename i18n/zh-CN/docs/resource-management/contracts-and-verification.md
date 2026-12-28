# 契约、推导与验证

**语言：** [English](../../../../docs/resource-management/contracts-and-verification.md) · 简体中文

## Intro

在模块化系统中，一次安全函数调用不能依赖调用方反复展开被调函数的内部实现。调用方需要通过清晰、稳定的函数契约明确四件事：进入调用前必须满足哪些前提、调用期间可能读写或终结哪些区域、各条返回路径留下怎样的状态关系，以及交付的结果携带哪些资源责任与可达依赖。

Flurry 将契约检查与证明义务分层组织，兼顾开发效率与形式化严谨性：

- **自动静态检查（`safe` 默认层）**：常见的数组下标、结构体字段分离、仿射资源交付与低次算术关系由编译器在归一化中间表示（NIR）上自动检查与推导。
- **显式规格与形式化证明（`verified` 层）**：超出自动推导片段的复杂数据结构不变量、高次代数关系与跨步骤状态性质，由显式 `requires` / `ensures` / `invariant` / `decreases` 契约与 `verified` 证明补足。
- **受检运行时兑现（`assumes`）**：在静态阶段尚未确定、但具备合法无副作用判定器的条件，可通过 `assumes` 在受保护操作之前同步完成运行时检查并向后续步骤发布状态事实。

## 语法

契约子句、程序点断言/假设以及规格与验证函数使用以下局部产生式：

~~~text
verification_clause -> requires (':' id)? expr
    | ensures (':' id)? expr
    | invariant (':' id)? expr
    | decreases (':' id)? expr
outcome_clause -> outcomes outcome_expr
outcome_case -> case (':' id)? (expr | else) '=>' expr
assumes_statement -> assumes (':' id)? expr
asserts_statement -> asserts (':' id)? expr
spec_function -> spec fn id(parameter*) (-> expr)? clauses? (block | '=' expr)
program_predicate -> predicate id(parameter*) (-> expr)? clauses? block
verified_function -> verified fn id(parameter*) (-> result)? clauses? block
~~~

各语法成分的定位、所属层次与诊断标签支持情况如下表所示：

| 语法成分 | 所属层次 | 支持 `:label` 诊断标签 | 核心职责 |
|---|---|---|---|
| `requires` | 契约子句（入口快照 $\sigma_0$） | 是（如 `requires:non_empty`） | 声明调用前调用方必须兑现的状态、权限与算术前提 |
| `ensures` | 契约子句（出口快照 $\sigma_1$） | 是（如 `ensures:preserved`） | 声明函数返回时保证成立的状态与结果关系（`'old` 指入口值） |
| `invariant` | 循环/结构规格子句 | 是（如 `invariant:sorted_prefix`） | 声明循环迭代或抽象数据结构始终维持的不变量 |
| `decreases` | 终止性规格子句 | 是（如 `decreases:remaining_len`） | 声明良基递减度量，用于证明循环或递归有限完成 |
| `outcomes` / `case` | 内存效果子句（入口快照 $\sigma_0$） | `case` 支持（如 `case:need_realloc`） | 声明读写/终结/连接/移动/系统足迹及条件分派上界 |
| `asserts` | 程序点验证语句 | 是（如 `asserts:aligned`） | 要求所有到达该点的路径已静态证明命题成立，随后发布事实 |
| `assumes` | 程序点受检语句 | 是（如 `assumes:in_bounds`） | 若未静态证出则在运行期同步检查谓词，仅成功路径发布事实 |
| `spec fn` | 规格层函数（不标 `comptime`） | 子句内部支持 | 构造 `MemoryView`、`MemoryEffect` 与规格命题，不生成默认 runtime 调用 |
| `predicate` | 程序验证层谓词（不标 `comptime`） | 子句内部支持 | 定义可在当前状态版本下观测真值的无副作用程序谓词 |
| `verified fn` | 形式化验证函数 | 子句内部支持 | 在宿主实例 IR（IIR）上以 OSL 完成严格实现证明 |

语法使用注意事项：

- `parameter`、`result` 与 `clauses` 遵循 Flurry 全局语法。
- `spec fn` 与程序 `predicate` 均处于程序验证的规格层，**不**标注 `comptime`，也不进入编译期类型命题层（PTC）。
- 为提升多条契约同时存在时的诊断定位精度，`requires`、`ensures`、`case`、`asserts`、`assumes`、`invariant`、`decreases` 均支持附加具名标签 `:label`；报错时编译器直接点名未满足的具体标签。
- 在 `verified` 函数体中，抽象分离逻辑谓词的展开与折叠复用全局后缀 take-view 语法，写作 `expr'unfold` 与 `expr'fold`。

## 正式定义

### 契约的四个部分

一份完整的跨边界调用契约由四个正交部分组成，缺一不可：

| 部分 | 调用方需要取得的内容 | 典型表达方式 |
|---|---|---|
| **入口要求** | 本次访问、算术运算、运行环境、访问权限及资源责任转移必须满足的前提 | `requires`、参数类型与 `ghost` 能力前提 |
| **行为上界** | 调用期间允许读取、修改、终结、连接、移动和对外产生可观察事件的范围 | `outcomes`、`pure fn` |
| **出口关系** | 正常返回及其他异常/错误出口中依然成立的状态事实、资源状态与视图保持关系 | `ensures`、条件 `outcomes` 分支 |
| **结果交付** | 返回值以及写入外部对象的值所携带的可达依赖、初始化状态与清理责任 | `&r T`、`Once` / `Drop` 责任转移、`connect` |

这四部分彼此不能替代。仅给出 `outcomes` 行为上界，不足以说明入口下标是否合法、返回值是否依赖某块旧缓冲区，或结果数值满足什么数学关系。同样，两个未知高阶回调即便拥有完全相同的函数类型（例如同为 `fn(*i32) -> i32`），若未附加显式契约，也不能默认它们对调用方的旧缓冲区具有相同的保持保证：

~~~flurry
-- 仅声明了普通函数类型，未限定回调的内存效果上界：
-- 编译器必须保守假设 cb 可能写入或影响调用方未隔离的外部状态。
pub fn apply_unconstrained(buf: *i32, cb: fn(*i32) -> i32) -> i32 {
    cb(buf)
}

-- 通过回调投影将实际效果转发到契约中，调用方得以根据具体实参回调保留未触及区域的事实。
pub fn apply_precise(buf: *i32, cb: fn(*i32) -> i32) -> i32
where outcomes cb(buf)'call_outcomes
{
    cb(buf)
}
~~~

在 `apply_precise` 中，四元组契约与回调投影协作，使静态分析能够按实参回调的真实契约区分“只读观察”与“修改/重分配”，避免把不同行为的同类型回调一概退化为最差上界。

### 默认推导与三次多项式约束

#### 可见性与推导边界

与[内存效果](memory-effects.md#46-接口边界默认规则与写法优化)及[可达依赖与有效性](reachability.md#接口边界与推导边界)保持一致：

- **包内私有函数与局部闭包**：编译器按函数体的实际状态转移自动推导精确契约摘要，减少内部辅助逻辑的标注负担。
- **公开与分派接口（`pub fn`、`case def`、`trait` 接口）**：**不做基于函数体的自动推导**，必须在函数签名中给出自包含的契约，使调用方检查完全独立于实现细节。

#### `safe` 层的三次多项式确定性代数片段

在 `safe` 自动检查中，算术推理限定在**总次数不超过三次（degree $\le 3$）的多元多项式确定性代数片段**，并受展开项数和推理步骤的硬预算约束。

这一设计选择源于明确的可计算性与工程可预测性考量：

- **定位为确定性受限片段，而非完备非线性判定器**：在数学整数 $\mathbb{Z}$ 上，只要允许多个二次方程联立，就可以编码任意高次丢番图方程，该问题已被证明是不可判定的；而实数域上的柱形代数分解（CAD）最坏时间复杂度为双指数级，且会丢失整数整除与余数性质，均不适合作为 `safe` 编译前端的默认求解器。
- 因此，`safe` 前端**不接入黑盒 SMT 求解器**，而是运行一条确定性、多项式时间的四阶段分层代数流水线：

| 阶段 | 核心机制 | 覆盖范围与硬约束 |
|---|---|---|
| **1. 规范化与硬门禁** | 将算术表达式展开为规范单项式之和；编译期已知常量（如 `sizeof(T)`、静态字面量）仅作为系数，**不增加**单项式次数；每个运行期变量维度计为 1 次 | 任一单项式总次数超过 3 或展开项数超出上限时，立即截断为不透明符号项并返回 `Unknown`，防止通过中间等式链把高次非线性问题偷渡给分析器 |
| **2. 机器溢出前置门禁** | 对所有普通机器整数加减乘除与位移，先在数学整数 $\mathbb{Z}$ 上证出无溢出、无除零与范围前提 | 严格禁止“先执行可能回绕溢出的机器乘法，再把溢出后的结果与上界比较以试图补证安全” |
| **3. 线性层（1 次）** | 差分约束（Difference Constraints）、八角形域（Octagon）与轻量线性不等式求解 | 快速、确定性地覆盖绝大多数数组下标、循环计数、切片分割与缓冲区容量关系 |
| **4. 受限 2–3 次代数规则** | 结合**商余还原**（由 `h <= n / w` 且 `w > 0` 推出 `h * w <= n`）与**非负单调乘积 / 因式配凑** | 直接证明二维矩阵寻址（`row * width + col < height * width <= n`）与三维张量寻址等常见系统计算 |

> [!NOTE]
> 三次多项式门禁只限制 **`safe` 层的自动证明范围**，绝不限制 Flurry 程序本身可以编写或计算多高次的算法。一旦算术关系超过三次或耗尽推理预算，分析器统一返回 `Unknown`（而非误报矛盾或静默放行），并在诊断信息中展示化简后的残余不等式，引导开发者补充前置条件、插入 `assumes` 运行检查，或将该函数交由 `verified` 层证明。

下表展示了不同算术表达式在 `safe` 规范化与次数硬门禁中的具体分类方式：

| 算术表达式示例 | 编译期常量系数 | 运行期变量总次数 | `safe` 自动管道处理方式 |
|---|---|---|---|
| `i + 1usize < n` | `1`（0 次） | 1 次 | 第 3 阶段（线性层）直接求解 |
| `i * sizeof(T) < byte_len` | `sizeof(T)`（0 次） | 1 次 | 编译期已知类型尺寸仅作系数，不增加次数，线性层直接求解 |
| `row * width + col < height * width` | 无 | 2 次 | 第 4 阶段（商余还原 + 非负单调乘积）直接求解 |
| `(z * height + y) * width + x < n` | 无 | 3 次 | 第 4 阶段结合前序 `assumes` 商界在预算内求解 |
| `a * b * c * d <= limit` | 无 | 4 次（超上限） | 第 1 阶段硬门禁截断为不透明符号并返回 `Unknown`，引导改写受检算法或使用 `verified` |
| `let p = a * b; let q = c * d; p * q <= limit` | 无 | 展开后仍为 4 次 | 规范化展开穿透中间绑定，拒绝通过等式链偷渡高次非线性问题，同样返回 `Unknown` |

### `asserts` 与程序点事实

`asserts P` 声明一个**纯静态证明义务**：编译器必须证明，所有能够到达该程序点的可达控制流路径，在到达时刻都已经满足命题 `P`。

`asserts` 遵循四条刚性规则：

1. **依据仅来自到达态**：证明只能使用到达该程序点时的已知状态、路径条件与先前已建立的事实，绝不能使用 `asserts` 之后语句的结果去倒推并证明先前的要求。
2. **纯观测无副作用**：`P` 只能观察当前状态，绝不能通过修改外部状态或触发副作用来“让自己变成真”。
3. **无静默运行时降级**：`asserts P` 在静态无法证出时直接构成编译错误，不会偷偷变成运行时检查；需要运行时兜底检查时必须显式写 `assumes P`。
4. **受版本约束的事实发布**：一旦 `asserts P` 证明通过，后续语句可以在 `P` 所依赖的内存状态与变量版本未发生改变的范围内直接复用该事实。

~~~flurry
var x = 0i32;
asserts x == 0i32;
x = x + 1i32;
asserts x == 1i32;
~~~

下面的对照示例展示了 `asserts` 在分支细化、状态修改失效以及“不得后项倒证前项”上的精确边界：

~~~flurry
-- 接受：进入 then 分支后路径条件已包含 n > 0u32，asserts 静态通过并向下游传递事实。
fn branch_refined(n: u32) -> u32 {
    if n > 0u32 {
        asserts:positive n >= 1u32;
        n - 1u32
    } else {
        0u32
    }
}

-- 拒绝：x 被修改后旧事实 x == 0i32 已按版本失效，不能继续断言。
fn bad_stale_assert() {
    var x = 0i32;
    asserts x == 0i32;
    x = 5i32;
    asserts x == 0i32;
}

-- 拒绝：不能用后面的 if 或 assumes 倒推证明前面尚未成立的 asserts。
fn bad_retroactive_assert(n: u32) -> u32 {
    asserts n > 0u32;
    assumes n > 0u32;
    n - 1u32
}
~~~

### `assumes` 与运行检查

`assumes P` 用于在当前程序点建立一条**受检前提（checked precondition）**。它是连接静态证明与安全运行时验证的核心原语，遵守以下严格契约：

1. **全模式谓词合法性检查**：无论处于何种构建模式，编译器都会检查 `P` 是否为合法、无副作用的程序谓词。缺少合法可执行判定器的命题（例如纯数学量化命题）不能通过 `assumes` 凭空兑现。
2. **仅在已独立证出时消除检查**：只有在到达 `assumes P` 之前，静态分析已经独立证明 `P` 必然成立时，编译器才能消除此次运行时检查；只要静态结果为 `Unknown`，编译器**必须**在受保护操作之前生成同步的运行时判定代码。
3. **构建模式与优化级别不变性**：`--build-mode`、`--package-build-mode` 以及 `-O0` 到 `-O3` **均绝不改变上述规则**。例如，若 `assumes index < n` 是某次数组下标访问安全的唯一依据，即使在最高优化的 release 构建中也必须保留该检查。检查成功之后，同一状态版本下紧随其后的重复检查则可安全消除。

Flurry 严格区分以下三种机制，禁止通过切换构建选项让它们相互伪装：

| 机制 | 静态未知时的行为 | 能否向安全证明提供事实 | 适用场景 |
|---|---|---|---|
| `assumes P` | 在所有构建与优化模式下同步执行运行时检查 | **能**（仅限成功路径，且绑定当前状态版本） | 静态未知但可在运行时受检确立的安全前提 |
| 仅供调试的断言（debug assert） | 仅在调试构建中执行，release 中可能移除 | **绝不能** | 开发期辅助排错与内部一致性自检 |
| 无检查信任假设 | 不执行运行时检查，直接作为前提使用 | 仅在显式 **`unsafe`** 边界内由作者承担证明义务 | 底层 FFI、硬件约定或由外部不变量保证的极限热路径 |

关于 `assumes` 事实边界的四条铁律：

- **只发布实际确立的事实**：一次运行检查不能凭空创造所有权、不能恢复已移出（`MovedOut`）的值，也不能使旧世代悬垂指针复活。
- **失败路径严格隔离**：当运行时判定失败时，控制流沿失败路径（含清理与报告）退出，**绝不得**在失败路径上继续使用成功事实；同时，检查失败（控制转移/中止）并不等价于一个返回 `false` 的普通布尔求值。
- **事实绑定来源与版本**：成功发布的事实与被观测对象的 `MemoryView` 身份及内容版本绑定。一旦后续发生与目标不分离的 `write`、`kill` 或环境变更，该事实立即按实际依赖失效。
- **并发与可重入环境的持续保持**：在存在并发写入或重入回调的环境中，瞬时的 `assumes` 观察只能证明检查那一刻为真，不能自动保证稍后使用时刻依然为真，必须配合额外的持有协议或租约机制。

下面的示例对比了同一状态版本下的冗余检查消除、写入后的事实失效以及 `assumes` 无法“复活”已移出资源的边界：

~~~flurry
fn check_reuse_and_invalidation(p: *u32, other: *u32) -> u32
where outcomes read(p) and write(other)
{
    assumes:bounded p.* < 100u32;
    -- 同一状态版本下，后续相同检查已由静态事实证明，可安全消除冗余运行检查。
    asserts p.* < 100u32;

    -- 若未证明 separated(p, other)，对 other 的写入会使 p.* < 100u32 失效：
    other.* = 200u32;
    -- 此处必须重新 assumes 才能再次建立 p.* < 100u32（除非签名补充 requires separated(p, other)）。
    assumes:recheck p.* < 100u32;
    p.*
}

-- 拒绝：assumes 不能恢复已移出的资源或创造所有权。
fn bad_revive_moved(s: String) -> usize {
    let moved = s;
    let _ = moved;
    -- s 已处于 MovedOut 状态，任何 assumes 均无法令其复活。
    s.len()
}
~~~

### `verified` 与调用边界

`safe` 与 `verified` 之间通过函数签名契约清晰解耦（安全等级总览见[安全等级](../program-verification/safety.md)）：

1. **调用方不切换检查模式**：`safe` 函数调用 `verified fn` 时，仍完全按被调函数的声明契约（`requires` / `outcomes` / `ensures` / 可达性）检查自身代码，不会因为调用了 `verified fn` 就把整个调用方切入 `verified` 模式。
2. **形式化基底与实例级验证**：`verified` 以 **Outcome Logic + Separation Logic（OSL）** 为形式化基底，在 **host pipeline IIR（具体单态实例）** 上完成实现证明。对于泛型 `verified fn`，验证按具体实例化执行；库作者应编写相应的 `test` 用例触发关键实例的验证；任何依赖 `verified` 函数的最终程序，只有在依赖闭包内所有用到的相关实例证明**全部成立**后才允许交付。
3. **代数效应边界**：`verified` 仅支持 **direct passing** 风格的代数效应，不支持非 direct passing（一般可恢复续体）的代数效应。两者之间的协作边界通过 `assumes`（配合渐进验证与运行时验证）衔接。完整架构蓝图见[程序验证与结构化程序观测构想](../program-verification/design-vision.md)。
4. **高阶接口契约策略**：涉及复杂高阶回调的状态关系，优先由用户借助显式契约与 `assumes` 清晰表达；`safe` 层不试图自动把任意高阶回调的全局行为推导提升成一套最强接口。

### 动态证据的边界

运行时验证（RV）可以有效判定数值范围、句柄世代，或者借助访问租约、状态锁与结构化监控维持某些动态不变量。但运行时观测存在本质边界：

- **前后值相同 ≠ 期间未写入**：在时刻 $t_1$ 与 $t_2$ 观察到同一内存槽的值都是 `42`，无法证明期间没有发生过写入（例如 ABA 变更或重入修改）。
- **单次运行未超时 ≠ 对所有输入必然终止**：在运行时设置超时监控，无法等价于证明任意回调在所有合法输入下都有限完成。

对于缺乏实际运行时判定器或持续保持设施的性质，必须依赖静态契约、`verified` 形式化证明或显式可信的 `unsafe` 边界。任何未经核验的裸声明都不会成为优化器无条件相信的事实。

## 常见示例

### 普通下标检查与状态失效边界

~~~flurry
predicate valid_index(index: usize, length: usize) {
    index < length
}

fn read_at(values: Array<i32, n>, index: usize) -> i32
where n: usize
{
    assumes:in_bounds valid_index(index, n);
    values[index]
}

-- 拒绝：index 来源未知且既无 requires 也无 assumes，无法证明 index < n。
fn read_at_unchecked(values: Array<i32, n>, index: usize) -> i32
where n: usize
{
    values[index]
}
~~~

即使数组长度 `n` 在调用处是已知编译期常量，也不代表运行期参数 `index` 自动落入边界。在 `read_at` 中，`assumes:in_bounds` 在元素访问之前同步执行检查并发布 `index < n` 事实；一旦该事实建立，紧接着的 `values[index]` 即被静态确认为安全访问，不重复生成第二次越界检查。

### 三维寻址：先证机器运算合法，再入三次代数片段

~~~flurry
fn read_3d(
    values: Array<i32, n>,
    width: usize,
    height: usize,
    depth: usize,
    x: usize,
    y: usize,
    z: usize,
) -> i32
where n: usize
{
    assumes:pos_dims width > 0usize and height > 0usize and depth > 0usize;
    assumes:coords_in_bounds x < width and y < height and z < depth;
    assumes:plane_fits height <= n / width;
    let plane = width * height;
    assumes:volume_fits depth <= n / plane;
    let row = z * height + y;
    let offset = row * width + x;
    values[offset]
}
~~~

在数学整数 $\mathbb{Z}$ 中，该寻址公式满足：

$$(z \cdot \text{height} + y) \cdot \text{width} + x < \text{depth} \cdot \text{height} \cdot \text{width} \le n$$

其最高单项式总次数为 3，正好落在 `safe` 的三次多项式代数片段之内。更关键的是每一步的**溢出前置门禁**顺序：

1. 先检查 `width > 0`，随后检查 `height <= n / width`；商余还原直接推出 `width * height <= n`，从而证明 `let plane = width * height` 绝不溢出；
2. 同样地，`plane > 0` 与 `depth <= n / plane` 推出 `depth * plane <= n`；
3. 结合 `z < depth`、`y < height` 与 `x < width`，逐步证明 `z * height + y < depth * height` 及最终 `offset < n` 均处于 `usize` 可表示范围之内。

需要强调的是：如果某个复杂组合在分析预算内未能完成推导，编译器会直接报告尚缺的具体残余前提，不会仅仅因为整体表达式总次数不超过三次就宣称必然可解。

### 高次判定可以拥有无溢出的安全执行算法

~~~flurry
predicate four_dimensions_fit(a: usize, b: usize, c: usize, d: usize, limit: usize) {
    if a == 0usize or b == 0usize or c == 0usize or d == 0usize {
        true
    } else {
        if b > limit / a {
            false
        } else {
            let ab = a * b;
            if c > limit / ab {
                false
            } else {
                let abc = ab * c;
                d <= limit / abc
            }
        }
    }
}

fn check_dimensions(a: usize, b: usize, c: usize, d: usize, limit: usize) {
    assumes:fit four_dimensions_fit(a, b, c, d, limit);
}
~~~

四维乘积 $a \cdot b \cdot c \cdot d \le \text{limit}$ 的总次数为 4，超出 `safe` 自动多项式片段，但程序完全可以编写逐级受检除法的安全可执行判定器：每一步乘法（`a * b`、`ab * c`）都在执行前经由商界判断确认绝不溢出。该可执行判定算法与高层数学规格之间的等价关系须由合法的 `verified` 证明支撑；调用它的 `safe` 代码则直接消费契约，无需重新展开全部四次代数推理。

同时需注意：零维分支判定为 `true` 并不意味着任意重排的四连乘机器运算都安全——某些求值顺序会在乘到零之前就先触发中间乘积溢出。

### `safe` 消费 `verified` 的结果契约

~~~flurry
verified fn checked_increment(value: u32) -> result: u32
where requires:no_overflow value < 4294967295u32,
    ensures:incremented result == value + 1
{
    value + 1
}

fn increment_checked(value: u32) -> u32 {
    assumes:no_overflow value < 4294967295u32;
    let next = checked_increment(value);
    asserts next == value + 1;
    next
}

-- 拒绝：调用方未兑现 checked_increment 的 requires:no_overflow 前提。
fn increment_missing_precondition(value: u32) -> u32 {
    checked_increment(value)
}
~~~

调用方 `increment_checked` 通过 `assumes` 兑现入口界限；被调方 `checked_increment` 在 `verified` 层严格证明出口等式 `result == value + 1`，使调用方随后可以直接通过静态 `asserts next == value + 1`。需要明确的是，运行期参数 `value` 并不会因为 `verified fn` 在具体实例上被验证就变成编译期常量。

### `verified fn` 中的循环不变量、终止度量与分离谓词展开/折叠

在 `verified` 函数内部，除 `requires` / `ensures` 外，还可以使用带诊断标签的 `invariant:label` 与 `decreases:label` 为循环和递归提供形式化证据；涉及抽象分离逻辑数据结构时，使用 `expr'unfold` / `expr'fold` 显式展开与折叠抽象谓词：

~~~flurry
verified fn sum_up_to(n: u32) -> result: u64
where requires:bound n <= 1000000u32,
    ensures:non_negative result >= n.as(u64)
{
    var i: u32 = 0u32;
    var acc: u64 = 0u64;
    while i < n {
        invariant:range i <= n;
        invariant:monotonic acc >= i.as(u64);
        decreases:remaining n - i;
        i = i + 1u32;
        acc = acc + i.as(u64);
    }
    acc
}
~~~

对于使用 direct passing 代数效应的 `verified fn`，其处理器与续体保持静态确定结构，可直接纳入 OSL 证明；而涉及非 direct passing（一般可恢复续体）代数效应的计算，不能直接进入 `verified` 实现证明，双方边界通过 `assumes` 与渐进运行时验证清晰衔接。

## 与相邻规范的交互

| 相关章节 | 与契约、推导与验证的衔接点 |
|---|---|
| [内存视图](memory-views.md) | 为 `requires` / `outcomes` / `ensures` 提供区域表达、快照语义与 `sub_view` / `separated` 关系底座 |
| [内存效果](memory-effects.md) | 定义 `outcomes` 与条件 `case:label` 分支如何描述两张图上的操作上界 |
| [可达依赖与有效性](reachability.md) | 定义接口边界推导规则、参数多态元素溯源以及跨作用域逃逸义务 |
| [运行时纯度](runtime-purity.md) | 复用程序验证层证明处理 P4 中静态已证 `assumes`，并共享分析预算与三值结果语义 |
| [安全等级](../program-verification/safety.md) | 界定 `safe` / `unsafe` / `verified` 三个等级的跨级调用规则与信任边界 |
| [程序验证与结构化程序观测构想](../program-verification/design-vision.md) | 阐述 OSL + host IIR、渐进验证、运行时验证（RV）与结构化观测（SPO）的长期路线 |

## 与 Rust / Zig / C / C++ 的关键差异

- **与 C / C++ 的对比**：C/C++ 提供的运行时断言（`assert`）与契约宏通常随构建宏开关启用或彻底移除，不与编译器的内存版本、资源图和后续静态证明联动；后端无条件假设指令（如 [LLVM assume intrinsic](https://llvm.org/docs/LangRef.html#llvm-assume-intrinsic)）在条件为假时直接触发未定义行为。Flurry 的 `assumes` 在静态未知时始终保留合法运行时检查，**绝不能**照搬无条件假设指令来实现，只有静态独立证出后才允许消除检查。
- **与 Rust 的对比**：Rust 通过标准库受检 API（如 `checked_mul`、`get`）与 `unsafe` 内部封装组合管理安全边界。Flurry 在保留安全抽象的同时，进一步提供跨 `safe` 与 `verified` 统一传递的状态版本事实、四元组契约与受检 `assumes` 机制。
- **与 Zig 的对比**：Zig 在不同构建模式下提供运行时安全检查开关。Flurry 将“用于安全证明的受检前提（`assumes`）”与“仅用于调试的诊断断言”彻底区分，确保安全检查在任何构建与优化模式下都不会因缺少静态证据而被悄悄关闭。

## 运行时实现设计引导

1. **受检条件的严格执行次序**：在运行时执行一次 `assumes P` 时，必须严格遵循以下顺序：
   - 先建立 `P` 所需全部内存读取的合法观察资格（存活、初始化、对齐与可读权限）；
   - 再同步运行无副作用的判定器 `P`；
   - **仅在成功路径**发布对应状态版本的事实并继续执行受保护动作；
   - **在失败路径**严格沿着真实控制流执行已构造局部对象与临时值的析构清理，绝不泄露资源或穿透执行受保护操作。
2. **带状态动态协议的完整性**：当动态证据不仅是一次瞬时数值检查，而是跨多步操作维持的协议（如读写锁、访问租约、句柄代次校验、引用计数）时，实现必须完整定义**取得、保持与释放**三个阶段：
   - 租约在什么范围内阻止冲突写入或释放；
   - 发生错误出口、早退或任务取消时如何撤销登记；
   - 外部或并发终结是否可能与当前观察并发发生。
   单个返回 `bool` 的检查函数无法替代上述完整协议。

## 编译器实现引导

### 两种检查载体

Flurry 明确切分两层验证工作的中间表示载体，避免职责混杂：

| 对比维度 | `safe` 层验证 | `verified` 层验证 |
|---|---|---|
| **检查载体** | Normalized IR（NIR，定义端） | Instantiated IR（host pipeline IIR，具体单态实例） |
| **证明引擎与算术范围** | 确定性多项式时间四阶段管道（线性层 + 总次数 $\le 3$ 的受限多项式代数 + 预算控制），不接入黑盒 SMT | Outcome Logic + Separation Logic（OSL），支持循环不变量、良基递减度量与 `'unfold` / `'fold` 分离谓词推理 |
| **泛型验证时机** | 必须在定义端 NIR 上一次性闭合或转化为签名契约义务，**严禁**推迟到单态化碰运气 | 按具体实例化触发验证；库作者通过 `test` 用例覆盖关键实例，最终程序交付前须闭包内实例全证通过 |
| **代数效应支持** | 支持完整代数效应（经显式契约与 `assumes` 协作） | 仅支持 **direct passing** 代数效应；非 direct passing 效应通过 `assumes` 边界衔接 |
| **与 PTC 的关系** | 仅消费 PTC 提供的类型、布局与实现选择依据；绝不向 PTC 提交程序状态命题 | 同左；程序状态命题始终独立于类型原子 |

- **`safe` 层检查全部运行于 Normalized IR（NIR）**：NIR 完整保留了仿射资源责任、显式/隐式语义清理、函数调用契约、内存视图与环境捕获。`safe` 层的每一条验证义务必须在定义端的 NIR 上完成或明确标记为调用契约义务，**严禁**把尚未解决的 `safe` 义务推迟到单态化阶段指望某个具体实例碰巧可证。
- **`verified` 层检查运行于 Instantiated IR（host IIR）**：在具体实例上以 OSL 形式化规则核验循环不变量、终止度量、分离谓词展开/折叠（`'unfold` / `'fold`）以及高阶规格证明。
- **与 PTC 的职责隔离**：PTC（命题类型约束）只负责类型、布局与已选实现依据；程序验证层独立维护内存状态、路径条件、多项式算术、证明预算与运行时检查，**绝不**把程序状态命题塞入 PTC 改造成类型原子。

### 有预算的传播

在 NIR 控制流图上，验证器以严格有预算的数据流传播维护状态与事实：

~~~text
对每个控制流块：
  合并前驱中的可能效果与共同保证
  顺序应用操作及清理契约
  维护区域身份、内容版本、责任与依赖
  尝试预算内的区间、分离及三次以内算术推导
  对未知前提选择显式受检依据、已证明契约或报告缺口
  把各出口状态交给后继
~~~

传播与收敛遵循以下原则：

- **循环与递归的有界不动点**：循环与递归采用带迭代次数和项数上限的不动点计算与保守汇总，确保前端编译时间确定且可控。
- **严格区分三值结果（`Proved` / `Refuted` / `Unknown`）**：
  - `Proved`：已确立必然成立，可安全消除冗余检查或满足 `asserts`/`requires`；
  - `Refuted`：已证出必然违反（例如恒越界或恒溢出），可直接报错拒绝；
  - `Unknown`：当前信息或预算不足以判定——预算耗尽**既不是**真（绝不放行 `asserts` 或消除 `assumes`），**也不是**具体反例（诊断中须如实指出残余未决不等式）。

### 证明依赖与失效

- **实例证明依赖登记**：每当 `safe` 或其他 `verified` 代码依赖某个 `verified fn` 实例的契约时，编译器记录该实例证明依赖边；只有调用入口前提已兑现，且整个依赖闭包中所有被引用实例的 `verified` 证明全部通过，编译产物才允许最终交付。
- **事实溯源与防自拆检查**：每条存入事实库 $\mathcal{F}$ 的事实都记录其来源（前置条件、控制流分支或具体 `assumes` 检查点）、关联 `MemoryView`、状态版本号及有效范围。优化器**绝不得**先利用某条 `assumes` 检查建立安全事实，随后反过来把作为该事实唯一来源的那条运行时检查当作死代码删除。
- **冲突写失效**：任何无法证明与事实依赖视图分离的写入、终结或外部调用，必须在后续使用之前令对应事实失效，迫使程序重新建立或检查。
- **高阶诊断聚焦**：高阶接口缺少必要关系时，编译器直接指出具体的逃逸路径、旧区域保持缺口或重复清理责任；面对复杂回调交互，优先引导开发者通过显式契约与 `assumes` 建模，而不无限制地生成并求解高阶条件约束网络。
