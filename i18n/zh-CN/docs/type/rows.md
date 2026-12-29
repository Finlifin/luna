# 错误行与效应行

**语言：** [English](../../../../docs/type/rows.md) · 简体中文

## Intro

在 Flurry 中，**行（row）**是用来描述“一个结果可能出现哪些错误分支”或“一段计算需要外部提供哪些效应操作”的结构化类型集合。这一机制源自类型理论中的行多态（row polymorphism）研究：通过将关心的标签（label）与尚未展开的余行（tail）分离开来，函数只需处理自己明确知晓的错误或效应，同时以类型安全的方式将余下的任意标签透传给调用方。

尽管错误模态类型（`!E T`）与效应模态类型（`#E T`）在表面上都以行来组织标签，但二者在语义上保留的信息存在根本差异：

- **错误行**刻画的是结果值的可能失败分支——同一种错误身份无论经过多少次传播或检查，都只对应结果空间中的一个唯一分支，因此错误行遵循**唯一标签（set-like）**代数；
- **效应行**刻画的是计算对外部处理层的请求路由——同名效应在不同嵌套层上可能由不同的处理器承担截然不同的职责，因此效应行遵循**分层保留（scoped / multiset-ordered）**代数。

正因为语义目的不同，错误行与效应行不能共用同一套去重或交换规则。本篇系统定义两类行的标签身份、代数规则、合并与嵌入契约，以及编译器内部统一算法的终止性边界。

## 语法

表面源码中，错误行与效应行分别由前置感叹号与井号限定符引入：

~~~text
error_type -> !expr expr
effect_type -> #expr expr
~~~

行表达式复用 Flurry 既有的参数、列表与表达式语法（如 `![InputErr] u32`、`#[read_number] u32`）。后文正式定义与算法骨架中出现的数学与内部记号如下：

| 内部记号 | 含义 | 是否为源码语法 |
|---|---|---|
| `⟨a \| ρ⟩` | 由头部标签 `a` 与余行 `ρ` 构成的扩展行 | 仅内部/数学记号，非新增源码写法 |
| `∅` | 封闭空行（不含任何标签） | 仅内部/数学记号（源码中空限定自动消去） |
| `Lacks(ρ, e)` | 否定命题：余行 `ρ` 中不包含标签 `e` | 仅内部约束记号 |
| `Split` / `Embed` | 行拆解（暴露某标签并给出余行）与行嵌入（建立标签映射） | 仅内部语义操作记号 |

## 正式定义

### 标签身份与开放尾部

1. **完整实例决定标签身份**：
   - 错误标签是**完整的错误类型实例**（包含全部类型实参、编译期值实参与运行时依赖身份）；
   - 效应标签是**完整的独立操作实例**（包含全部实参）。
   比较两个标签是否相等时，所有参数均参与身份判定，不能只比较声明名称。例如 `Ask<u32>` 与 `Ask<bool>` 是两个不同的效应标签；`ArenaErr<a.ref>` 与 `ArenaErr<b.ref>` 在 `a`、`b` 身份不同时是两个不同的错误标签。
2. **效应分组展开**：通过 `effect enum` 或分组机制组织多个操作时，在进入行代数之前按组内各个独立操作实例展开，再逐项参与行规则。
3. **开放尾部不是空行**：在 `⟨a | ρ⟩` 中，若余行 `ρ` 是开放行变量或刚性行参数，它代表“除 `a` 之外还可能存在任意合法标签”，不意味着“默认没有其他标签”。
4. **符号标签的三值比较**：当标签包含尚未具体化的泛型或符号参数（如 `ask<T>` 与 `ask<U>`）时，两者的相等与不等都必须由 PTC 提供证明依据；无法证明相等时不能直接当作不等，反之亦然。

### 错误行：有限唯一标签行

错误行严格刻画有限的、标签互异的错误结果集合：

- **同一错误身份不按层分裂**：同一种错误类型实例无论穿过多少个中间函数或重包装处理器，在最终结果类型中都只代表同一个错误分支，不会变成“第一层 `InputErr`”与“第二层 `InputErr`”。
- **严格扩展要求 `Lacks` 证明**：构造严格扩展 `⟨e | ρ⟩` 时，必须附带否定前提 `Lacks(ρ, e)`（证明余行 `ρ` 不含 `e`）。需要强调的是，**`Lacks` 是一个必须经过证明的否定命题**，并非“在当前已知头部列表中暂时没有看见 `e`”。
- **合并与严格扩展分离**：将两段计算的错误行合并（如顺序执行两个都可能返回 `![InputErr]` 的操作）时，允许对已证明相同的完整标签去重；但**合并（union / merge）**与**严格扩展（strict extension）**是两个截然不同的操作。若同一标签在不同位置出现，其载荷类型与参数关系必须按照完整标签身份契约保持一致。

### 效应行：保留同标签处理层次（Scoped Labels）

效应行表达的是对外部处理栈中具体处理入口的依赖，因此必须精确保留同名效应的嵌套层次：

| 规则维度 | 错误行（`!`） | 效应行（`#`） |
|---|---|---|
| **是否允许重复标签** | 否（唯一标签） | **是**（允许同一标签多次出现） |
| **重复标签的含义** | 不适用（合并即去重） | 表示不同的**处理层次**（内层 vs 外层），**不表示**调用次数 |
| **相邻标签交换条件** | 任意不同标签可交换（无序唯一集合） | **仅当两个标签已证明不同**时才可交换；同标签 occurrence 的相对顺序**严格保留**，禁止去重或任意置换 |
| **同计算内的需求合并** | 取完整标签的唯一并集 | 同一标签**按层共享入口**：若子计算 A 需 2 层、子计算 B 需 1 层，合并后保留 2 层（而不是 3 层） |
| **相同前缀串联** | `![E] ![E] T == ![E] T`（合并去重） | `#[e] #[e] T != #[e] T`（显式连接两层处理入口） |

特别注意符号标签实例化时的两条精微规则：

1. **并行/独立需求合并 vs 显式多层串联**：
   - 对于单一需求集合 `#[ask<T>, ask<U>]`，在实例化时若代入 `T == U`，这两个原本各自请求最近处理层的独立需求都会自然落在最近的那一层处理入口上；
   - 相反，对于显式声明需要两层的类型 `#ask<T> #ask<U>`（以及 `#ask<T> #ask<T>`），即使实例化后代入 `U = T`，它依然明确要求外部提供**两层**不同的 `ask` 处理器（替换前必须保留 `#[ask<T>, ask<U>]` 与 `#ask<T> #ask<U>` 的区别，见[提案 0017 §3](../proposal/0017-modal-types.md)）。
2. **未证明不同的符号标签禁止交换**：若两个效应标签 `ask<T>` 与 `ask<U>` 尚未证明 `T != U`，编译器不能提前交换它们在效应行中的相对位置——因为一旦后续实例化令 `T == U`，先前未经依据的排序置换就已经悄悄把内层路由和外层路由颠倒了，彻底破坏程序语义。

### 相等、包含、嵌入与非行机制边界

- **行相等**：严格遵守上述各自的代数规则（错误行满足交换律与唯一性；效应行仅在已证不等标签间满足交换律，并严格保序保留同标签层次）。
- **错误行包含与嵌入**：若错误行 `ρ` 包含于 `σ`，则支持将 `Error(ρ, T)` 合法嵌入到 `Error(σ, T)`，实际值转换必须保持每个错误的完整身份与载荷内容，并对必要判别标签做确定性重映射。
- **效应行嵌入的唯一路由要求**：将源效应行嵌入目标效应行时，嵌入证据必须明确指出**每一个源 occurrence 精确对应目标行中的哪一个处理入口**，且完整保持已有的内外层路由。需要注意的是，“存在至少一种合法嵌入”不等于“已经确定唯一嵌入”——当目标行存在多个同名层可供映射时，求解器**禁止**任意挑选其中一层。
- **`RowContains` 的局限性**：PTC 中的 `RowContains` 原子仅表达存在性事实（“行中至少存在一个该标签”）。它**不能**独自提供 `Split` 拆分后的余行结果，也**不能**充当 handler 的唯一路由证据。
- **闭包环境不属于行代数**：闭包类型 `%env fn(...) -> ...` 所携带的是捕获的依赖环境载荷，遵循独立的作用域、可达性与仿射消费契约，不进入错误行或效应行的代数体系。

### 组合检查与限定符归一化

组合多个子计算时，编译器先在共同允许的错误行与效应行下检查各子计算：

1. **开放方案 vs 固定刚性行**：带有开放行元变量的计算方案，可以通过实例化与行统一自然适配到共同环境；而已经固定为封闭行（如 `![E1]` 与 `![E2]`）或独立刚性行参数的计算，必须通过有依据的显式嵌入或转换协调，不能把两个不同的封闭行强行宣告相等。
2. **同类限定符归一规则**：
   - 连续同类错误前缀合并唯一错误分支（`![E] ![E] T` 归一为 `![E] T`）；
   - 连续同类效应前缀连接显式处理层（`#[e] #[e] T` 保留两层）；
   - 顺序组合中的多个子计算效应需求按前述“同标签按层共享入口”规则合并；
   - 空错误行 `![] T` 与空效应行 `#[] T` 均自动消去为 `T`。
3. **跨种类限定符不自动交换**：错误限定符 `!` 与效应限定符 `#` 处于不同控制流层次（处理效应时可能拦截或重放含错误的子计算，反之亦然），本篇规则**不会**自动交换 `!E1 #E2 T` 与 `#E2 !E1 T` 的先后顺序。

## 常见示例

### 错误行：多次传播同一错误自动去重

下面的示例演示两次可能产生 `InputErr` 的检查：虽然 `byte_pair` 两次调用 `checked_byte(...)!`，返回类型仍只需列出唯一的 `![InputErr]`：

~~~flurry
enum InputErr {
    OutOfRange(u32),
}

fn checked_byte(value: u32) -> ![InputErr] u32 {
    if value <= 255 {
        value
    } else {
        error InputErr.OutOfRange(value)
    }
}

fn byte_pair(left: u32, right: u32) -> ![InputErr] Tuple<u32, u32> {
    let first = checked_byte(left)!;
    let second = checked_byte(right)!;
    (first, second)
}

test {
    byte_pair(12, 300) match {
        (left, right)! => println("pair: {}, {}", left, right),
        error .OutOfRange(value) => println("invalid byte: {}", value),
    }
}
~~~

运行输出 `invalid byte: 300`。错误分支的身份是完整错误类型 `InputErr`，载荷 `300` 记录具体越界的数值；`byte_pair` 的错误行不记录失败发生在第几次调用，也不因为传播了两次就生成两个重复的 `InputErr` 分支。

### 效应行：重复调用共享同层，嵌套处理器保留内外两层

下面的例子对比了“同一计算内连续调用两次同一效应”与“内层 handler 分支向外请求同名效应”：

~~~flurry
effect read_number() -> u32;

fn number_pair() -> #[read_number] Tuple<u32, u32> {
    let first = read_number()#;
    let second = read_number()#;
    (first, second)
}

fn translated_pair() -> #[read_number] Tuple<u32, u32> {
    number_pair()# {
        read_number() => {
            let outside = read_number()#;
            outside / 2
        },
    }
}

test {
    let (left, right) = translated_pair()# {
        read_number() => 10,
    }
    println("pair: {}, {}", left, right);
}
~~~

运行输出 `pair: 5, 5`。观察两层路由：

- 在 `number_pair` 中，连续两次调用 `read_number()#` 共享同一个最近的处理入口，因此 `number_pair` 只需要单层 `#[read_number]`，而不是两层。
- 在 `translated_pair` 中，内层 handler 接管了 `number_pair` 的请求，而内层处理分支本身位于该 handler 边界之外，它再次发起的 `read_number()#` 必须路由到**外层**的 `read_number` 处理器（返回 `10`）。如果错误地把同名效应两层去重为一，内层分支就无法稳定取得外层数值。

### 同类限定符归一的编译期验证

接续上述 `InputErr` 与 `read_number` 声明，可以用编译期等式直接验证错误行去重与效应行保层之间的根本差异：

~~~flurry
typealias OneErr = ![InputErr] u32;
typealias RepeatedErr = ![InputErr] ![InputErr] u32;
typealias OneLayer = #[read_number] u32;
typealias TwoLayers = #[read_number] #[read_number] u32;

comptime {
    assumes OneErr == RepeatedErr;
    assumes OneLayer != TwoLayers;
}
~~~

`OneErr == RepeatedErr` 成立，因为同类错误前缀按唯一标签合并；而 `OneLayer != TwoLayers` 成立，因为连续的两个 `#[read_number]` 显式声明了两层嵌套的同名处理入口。开放行会将这些代数关系继续携带至尚未具体化的尾部 `ρ`，不能仅凭当前已经露出的几个头部标签就代替对整个余部的证明。

### 边界示例：嵌套两层效应不可用单层处理器完全消去

接续上文 `read_number` 声明：

~~~flurry
-- 拒绝例：显式需要两层 read_number 的计算，仅安装一层处理器后仍残留一层未处理效应。
fn consume_two_layers(f: fn() -> #[read_number] #[read_number] u32) -> u32 {
    f()# {
        read_number() => 42,
    } -- 编译错误：仍残留外层 #[read_number]，无法交付无效应的 u32
}
~~~

内层 `f()# { ... }` 仅消去了最内层的 `#[read_number]`，外层 `#[read_number]` 依然留在结果效应行中，必须由外围继续处理或在函数返回签名中显式声明。

### 顺序组合中的同标签按层共享 vs 显式两层需求

下面的例子清晰对比“子计算 A 与子计算 B 各自请求不同层数的同名效应时如何合并”以及“不同标签在已知不等时如何自由交换”：

~~~flurry
effect ask() -> u32;
effect trace(value: u32) -> void;

fn one_layer_ask() -> #[ask] u32 {
    ask()#
}

fn sequenced_with_trace(two_layers: fn() -> #[ask] #[ask] u32) -> #[ask, trace] #[ask] u32 {
    let a = two_layers()#;
    let b = one_layer_ask()#;
    trace(a + b)#;
    a + b
}

fn run_sequenced(two_layers: fn() -> #[ask] #[ask] u32) -> u32 {
    ((sequenced_with_trace(two_layers)# {
        ask() => 10,
    })# {
        trace(v) => println("trace: {}", v),
    })# {
        ask() => 100,
    }
}
~~~

逐步核算合并后的需求、路由与消去顺序：

1. `two_layers` 显式需要两层 `ask`（`#[ask] #[ask] u32`），`one_layer_ask` 只需要一层 `ask`（`#[ask] u32`）；
2. 二者在 `sequenced_with_trace` 中顺序组合时，同标签按层共享入口：`one_layer_ask()` 的单层请求与 `two_layers()` 的**最近一层**共享同一处理入口，因此合并后保留 `max(2, 1) = 2` 层 `ask`，**而不是**机械相加变成 `3` 层；
3. `trace` 与 `ask` 是不同声明的独立效应（已证明不等），因此 `trace` 可以在行中跨越已证不等的 `ask` 层进行交换，并由中间的 `trace` 处理器接管，同时外层与内层两层 `ask` 之间的相对顺序严格保持不变；
4. 在 `run_sequenced` 中，最内层处理器先消去第一层 `ask`（回答 `10`，同时服务 `one_layer_ask` 与 `two_layers` 的内层请求），中间层消去 `trace`，最外层消去第二层 `ask`（回答 `100`，专供 `two_layers` 的外层请求），最终产出无效应的 `u32`；
5. 反之，若某段代码仅调用了 `one_layer_ask()` 并在其外包一层 `ask() => ask()# + 1`（如前文的 `translated_pair`），则内部处理消去一层、分支再引入一层，对外净需求仍只有 **1** 层 `#[ask]`，而非两层。

### `effect enum` 分组展开与完整参数化操作身份

当多个关联操作通过 `effect enum` 组织在一起时，行代数按组内各个独立操作实例展开，且类型参数归属于外层 `effect enum` 声明身份（写作 `State<u32>.get`、`State<u32>.put`）：

~~~flurry
effect enum State where T {
    get() -> T,
    put(value: T) -> void,
}

fn bump_counter() -> #[State<u32>.get, State<u32>.put] u32 {
    let current = State<u32>.get()#;
    State<u32>.put(current + 1)#;
    current + 1
}
~~~

在此例中，`State<u32>.get` 与 `State<u32>.put` 是同一分组展开后的两个独立操作实例；若函数同时使用 `State<u32>.get` 与 `State<bool>.get`，二者因参数实例不同而属于互异标签，不会仅因操作名都是 `get` 而混同。

### 符号标签实例化：`#[ask<T>, ask<U>]` 与 `#ask<T> #ask<T>` 的分界

对于带类型参数的泛型效应 `effect ask() -> T where T;`，必须严格区分以下两种写法在实例化 `T == U` 时的不同语义：

| 源码声明 | 实例化前（`T`、`U` 未知） | 代入 `T = u32, U = u32` 后 | 是否允许预先交换位置 |
|---|---|---|---|
| `#[ask<T>, ask<U>] R` | 两个并列需求，未证明 `T != U` | 两个原本各自面向最近层的需求合并落在**同一最近层** `#[ask<u32>] R` | **禁止**：未证明 `T != U` 前交换可能破坏潜在层次语义 |
| `#ask<T> #ask<U> R` | 显式串联的两层效应模态 | 代入 `U = T = u32` 后**依然需要两层** `#ask<u32> #ask<u32> R` | **禁止**：替换前必须与单层 `#[ask<T>, ask<U>] R` 保持区分 |
| `#[ask<u32>, ask<bool>] R` | 两个已证明不等的具体标签（`u32 != bool`） | 保持两个独立具体标签，处理顺序可交换 | **允许**：PTC 已证 `u32 != bool` |

### 跨种类限定符（`!` 与 `#`）不自动交换的语义原因

错误限定符 `!E` 与效应限定符 `#eff` 在类型和运行时结构上代表不同的嵌套层次：

- `#eff (!E T)` 表示：执行一段请求效应 `eff` 的计算，该计算本身可能正常返回 `T` 或返回错误 `E`（外层效应处理器看到的是可能失败的计算）；
- `!E (#eff T)` 表示：首先可能立刻失败返回 `E`，或者成功交付一个尚未执行（或携带效应需求 `eff`）的计算。

正因控制流与失败边界不同，同类限定符各自归一（`![E] ![E] T == ![E] T`、`![] T == T`、`#[] T == T`），但跨种类限定符不由行归一规则自动交换位置。

### 错误行合并 vs 严格扩展对照

| 操作 | 内部记号 | 是否要求 `Lacks` | 典型语义用途 |
|---|---|---|---|
| **严格扩展** | `⟨e \| ρ⟩`（伴 `Lacks(ρ, e)`） | **必须证明 `Lacks(ρ, e)`** | 错误 handler `Split` 拆解输入行，保证被处理错误 `e` 不会同时残留在未处理余行 `ρ` 中 |
| **错误行合并** | `MergeError(ρ1, ρ2)` | 否（相同完整标签自动去重） | 顺序调用两个都可能返回 `![InputErr]` 的函数，合并为唯一 `![InputErr]` |
| **错误行嵌入** | `EmbedError(ρ, σ)` | 仅要求 `ρ ⊆ σ` 及载荷/标签一致 | 将较窄错误行 `![ParseErr]` 的结果安全提升进更宽返回行 `![ParseErr, IoErr]` |

### `Expose` 与公共尾部保护的逐步推演示例

理解为什么 `⟨a | α⟩ = ⟨b | α⟩`（当 `a != b`）必须依靠 `protected_tail` 终止，可以追踪没有保护与有保护两种执行过程：

```text
求解目标：Unify(error, ⟨a | α⟩, ⟨b | α⟩)，已知 a != b

1. 左侧为扩展 ⟨a | α⟩，先提取左侧最终尾部：protected_tail := α
2. 在右侧 ⟨b | α⟩ 中调用 Expose(error, a, ⟨b | α⟩, protected_tail = α)：
   - 检查头部 b：已知 b != a，跳过 b 并递归检查尾部 α
   - 进入尾部 α：α 是可赋值元变量，检查是否与 protected_tail 别名！
   - 命中条件：α aliases protected_tail (α)！
   - 立即返回 structural_conflict（无有限解），算法在 O(1) 步内安全终止！

对照——若没有 protected_tail 保护：
   - 会把 α 赋值为 ⟨a | γ⟩，于是左侧变成 ⟨a | ⟨a | γ⟩⟩、右侧变成 ⟨b | ⟨a | γ⟩⟩
   - 剥离 a 后剩余 ⟨a | γ⟩ = ⟨b | γ⟩，与原问题完全同构，陷入永不终止的无限展开！
```

相反，对于两个独立元变量 `Unify(error, ⟨a | α⟩, ⟨b | β⟩)`（已知 `a != b`）：

```text
1. 左侧最终尾部 protected_tail := α
2. 在右侧 ⟨b | β⟩ 中 Expose a：跳过 b，到达 β；β 不与 α 别名！
3. 生成新元变量 γ，绑定 β := ⟨a | γ⟩（错误行附加 Lacks(γ, a)），返回余行 ⟨b | γ⟩
4. 接着统一剩余行 Unify(error, α, ⟨b | γ⟩)：
   - α 是可赋值元变量且不出现在 ⟨b | γ⟩ 中（occurs-check 通过），绑定 α := ⟨b | γ⟩（附加 Lacks(γ, b)）
5. 统一成功，得到精确的共享余行解：α = ⟨b | γ⟩, β = ⟨a | γ⟩（伴 Lacks(γ, a), Lacks(γ, b)）
```

## 与 Rust / Zig / C / C++ 的关键差异

| 语言机制 | 对应能力 | 与 Flurry 错误行与效应行的关键差异 |
|---|---|---|
| Rust `Result<T, E>` 与 Zig error union (`E!T`) | 静态追踪可能失败的错误返回类型 | Zig 的错误集合合并接近 Flurry 错误行的唯一标签合并；但 Flurry 的错误标签是完整的参数化/依赖类型实例（含载荷），而非扁平全局错误码，且原生不采用标准库 `Result` 枚举。[Rust Result](https://doc.rust-lang.org/std/result/) |
| C 错误码与 C++ 异常 / `std::expected` | 错误传递机制 | C/C++ 无语言级可扩展行多态与静态穷尽行统一 |
| 代数效应与 Scoped Labels 理论 | 行多态与允许重复标签的有序作用域行 | Flurry 的效应行直接借鉴 scoped labels 思想，但将其完整实例化身份、参数化依赖以及与错误行的分离规则精确固化在语言契约中。[Scoped labels](https://www.microsoft.com/en-us/research/wp-content/uploads/2016/02/scopedlabels.pdf) |

## 运行时实现设计引导

1. **错误行的运行时交付**：错误限定值携带当前判别分支（`0` 为成功，非零为错误标签身份）及对应载荷。执行错误行嵌入时，后端可以对内部闭行判别值做确定性重编码，但必须完整保留错误语义身份与载荷数据（跨会话稳定判别参见 [Type ID（不稳定）](type_id.md)）。
2. **效应行的静态路由与证据槽位**：效应计算需要在运行时取得对应的处理器入口。静态确定路由的效应可直接降为隐藏环境参数或直接调用入口（参见[直接传递](../algebraic-effect-and-delimited-continuation/direct-passing.md)）。
3. **禁止按名字查找同标签 occurrence**：由于效应行允许同名标签嵌套多层，运行时**禁止**仅凭效应声明名称在栈上盲目匹配最近一个处理器。编译器应为每个静态解析的 occurrence 分配明确的处理槽位或传递显式路由证据；所有后端优化都必须严格保持“源 occurrence -> 目标处理入口”的映射不变。
4. **共享与分层成本分离**：同一处理层内多次调用同一效应不要求复制环境或处理器帧；只有真正新增一层嵌套处理器时才建立新的处理入口，即使其效应声明身份与外层完全相同。

## 编译器实现引导

### 刚性行参数、可赋值元变量与 `Split` 结果

编译器内部表示必须严格区分两类行变量：

- **定义端刚性行参数（Rigid Row Parameter）**：由函数或类型签名引入，在定义体内不可被赋值，只能通过已知前提参与相等与包含证明；
- **调用推断元变量（Assignable Row Metavariable）**：在调用点或表达式检查时生成，仅在词法作用域与阶段允许的前提下可被统一赋值。

`Split(kind, wanted, row)` 操作的返回值不仅是一个布尔值，而必须包含三部分结构化信息：

1. 被暴露出的头部标签签名（`head_signature`）；
2. 拆分后的余行（`tail`）；
3. **选择证据（Selection Evidence）**：对于错误行，额外附带 `Lacks(tail, wanted)` 证明；对于效应行，精确记录被选中的是哪一个 occurrence 以及跨越了哪些已证不等标签的交换证据。

### `Expose` 与 `Unify` 算法骨架

以下针对有限扩展行的核心算法将标签相等与不等判断委托给 PTC 求解器：

~~~text
Expose(kind, wanted, row, protected_tail):
    row := current_substitution(row)
    if row is an extension and its head provably equals wanted:
        return head_signature, tail(row), selection_evidence

    if row is an extension and its head provably differs from wanted:
        result := Expose(kind, wanted, tail(row), protected_tail)
        rebuild skipped head and record valid exchange
        return result

    if row is closed empty:
        return conflict

    if row is assignable metavariable beta:
        if beta aliases protected_tail:
            return structural_conflict
        gamma := fresh row metavariable in permitted scope
        Bind(beta, Extend(wanted, gamma))
        if kind is error: require Lacks(gamma, wanted)
        return exposed_head, gamma, extension_evidence

    return residual
~~~

执行 `Expose` 时必须遵守两条铁律：当头部标签身份相对于 `wanted` 尚处于 `Unknown`（未决）时，保留残余项或由布尔层探索有依据的等式分支，不能直接把未决当成“不相等”跳过；并且 `protected_tail` 必须按当前替换后的规范身份进行比较，防止元变量别名链绕过公共尾部保护。

~~~text
Unify(kind, left, right):
    apply current substitutions
    if same row term: succeed
    if either is assignable metavariable:
        Bind with kind, occurs, scope and lacks checks
    else if left is an extension:
        protect current ultimate tail of left
        expose left head in right using that protection
        unify head signatures
        unify remaining rows
    else if both are empty:
        succeed
    else:
        conflict or residual according to known structure
~~~

`Bind` 必须联合校验四项条件：**行种类匹配（`error` vs `effect`）**、**occurs-check（防自包含循环）**、**词法作用域与阶段不逃逸**以及**既有 `Lacks` 约束一致性**。所有替换、标签等式/不等式事实以及交换证据都必须纳入事务性决策回退栈；一旦搜索回溯撤销了某条标签不等前提，任何依赖该前提完成的规范化与交换都必须同步撤销。

### 终止性边界与共享余行解

有限行统一必须正确拦截以下三类关键等式，防止无限扩展循环：

~~~text
⟨a | α⟩ = ⟨a⟩           gives α = ∅
α = ⟨a | α⟩             has no finite solution
⟨a | α⟩ = ⟨b | α⟩      has no finite solution when a ≠ b
~~~

第三式尤其关键：单纯依靠常规的 occurs-check 会在 `Expose` 时反复把同一个尾部 `α` 展开为 `⟨a | γ⟩`、`⟨b | δ⟩` 从而陷入死循环。引入 **`protected_tail`（公共尾部保护）** 正是为了在发现 `beta aliases protected_tail` 时立即以 `structural_conflict` 终止。有限行统一不允许把无解方程隐式“逼近”成一个无限行。

相反，当两侧是两个**不同的可赋值元变量** `α` 与 `β` 时，存在良定义的共享余行解：

~~~text
⟨a | α⟩ = ⟨b | β⟩
α = ⟨b | γ⟩
β = ⟨a | γ⟩
~~~

其中：若是错误行，必须把对 `a`、`b` 的 `Lacks` 排除要求一并传播给新尾部 `γ`；若是效应行，则不为扩展本身添加 `Lacks`。如果 `α`、`β` 是定义端的刚性行参数，上式只是待证关系，不执行元变量赋值。

### 包含检查、数据结构索引与诊断要求

- **包含与嵌入**：唯一错误行的包含检查必须核验所有显式标签并保留开放尾部之间的包含关系，不能只检查已知头部就宣布成功；效应行的一般嵌入必须产出完整的 occurrence 路由映射表，不能用仅表达存在性的原子（如 `A17`）替代。
- **索引与复杂度**：对于封闭行，错误行可按规范标签键建立唯一哈希/有序映射，效应行可按标签键维护有序 occurrence 列表。朴素链表式反复 `Expose` 的最坏时间复杂度可达 `O(n²)`，且还需叠加标签等式查询、签名统一与约束传播的成本。
- **精准诊断**：面对含符号标签、任意开放拼接或跨理论关系的复杂行问题，求解器不承诺完备自动统一。一旦无法推进，诊断必须精确指出卡在**哪一个标签的身份比较**、**哪一个开放尾部无法消解**，或**哪一处效应嵌入存在多个歧义路由**，而不能笼统输出一句“行不匹配”。

### 事务性回退与行推理状态管理

由于行统一与 PTC 布尔分支求解交织运行，行求解器必须完整接入事务快照（trail / backtracking）机制：

```text
进入试探分支前：snapshot := trail.mark()
分支内产生的可撤销条目：
  1. 行元变量赋值：Bind(beta, Extend(wanted, gamma))
  2. 错误行新增排除约束：Lacks(gamma, wanted)
  3. 效应行跳过不同标签产生的交换证据：Exchange(head, wanted, proof_neq)
  4. 依赖标签不等前提完成的头部规范化与重排记录

分支冲突或回溯时：trail.rollback(snapshot)
  - 完整撤销上述四类全部记录，确保被撤销的“a != b”假设不会留下任何残留交换或错误排序！
```

### 行代数核心性质与验收矩阵

测试错误行与效应行的实现时，必须分别验证以下九类独立契约：

| 类别 | 验收测试场景 | 预期行为 |
|---|---|---|
| 错误去重 | `![InputErr] ![InputErr] u32` 与 `![InputErr] u32` 比较 | 语义相等，且多次传播同一错误不增加重复分支 |
| 错误 `Lacks` | 严格扩展 `⟨e \| ρ⟩` 且 `ρ` 可能含 `e` | `Lacks` 未证时不放行严格扩展 |
| 错误嵌入 | `![ParseErr] u32` 嵌入 `![ParseErr, IoErr] u32` | 合法嵌入并保持标签身份与载荷完整 |
| 效应保层 | `#[read_number] #[read_number] u32` vs `#[read_number] u32` | 语义不等，单层处理后仍残留一层 |
| 效应按层共享 | 顺序调用 2 层子计算与 1 层子计算 | 合并后需求保留 2 层（非 3 层） |
| 符号标签不交换 | `#[ask<T>, ask<U>]` 在未证 `T != U` 前尝试交换 | 禁止交换，保留残余等待实例化 |
| 实例化折叠 vs 显式两层 | `#[ask<T>, ask<U>]` 与 `#ask<T> #ask<T>` 代入 `T == U` | 前者共享最近一层，后者仍需两层 |
| 公共尾部终止 | 统一 `⟨a \| α⟩ = ⟨b \| α⟩`（`a != b`） | 经 `protected_tail` 立即报 `structural_conflict` 并终止 |
| 共享余行解 | 统一 `⟨a \| α⟩ = ⟨b \| β⟩`（`a != b`，可赋值元变量） | 产出 `α = ⟨b \| γ⟩`、`β = ⟨a \| γ⟩`（错误行向 `γ` 传 `Lacks`） |
| 效应嵌入路由歧义 | `#[ask]` 嵌入 `#[ask] #[ask]` 且未指明目标层 | 拒绝由求解器任选一层，要求唯一路由证据 |

### 封闭行内部索引结构与复杂度对照

在工程实现中，对**封闭行**与**开放扩展行**采取分层内部表示，可以显著降低常见场景的开销，同时严格维持完全相同的语义代数：

| 行形态 | 推荐内部数据结构 | 查询与 `Split` 复杂度 | 必须保持的语义不变量 |
|---|---|---|---|
| **封闭错误行** | 按规范标签键索引的唯一集合 / 有序映射 | 查找与合并近似 `O(n log n)` 或摊还 `O(n)` | 每个完整错误标签最多出现一次，顺序无关 |
| **封闭效应行** | 按规范标签键映射到**有序 occurrence 列表**的索引表 | 定位最内层 occurrence 为 `O(1)` 均摊 | 同标签 occurrence 的内外相对顺序绝对保留，不去重 |
| **开放扩展行（链表式）** | `Extend(head, tail)` 递归链 + 替换表 | 朴素反复 `Expose` 最坏 `O(n²)`（另加 PTC 标签等式、签名统一与约束传播开销） | 未证明不等的符号标签不提前越过；始终维护 `protected_tail` 防止无限展开 |

此外，在多模块组合或高阶效应组合器中，一旦因为符号标签未决、刚性尾部冲突或多重路由歧义而无法推进，诊断信息应当并排打印出**左侧规范行、右侧规范行、阻塞标签身份以及具体冲突原因**（例如 `Lacks` 无法证明、触发公共尾部保护，或存在两条合法效应嵌入路由），帮助开发者直接定位需要补充的约束或显式处理层。

### 常见行诊断归类与修复建议

| 诊断情形 | 根因说明 | 推荐修复方式 |
|---|---|---|
| **错误行 `Lacks` 未证明** | 对开放错误行 `ρ` 执行严格扩展 `⟨e \| ρ⟩` 时无法证明 `ρ` 不含 `e` | 在 `where` 子句补充相应的排除前提，或改用错误行合并操作 |
| **公共尾部结构冲突** | 试图统一 `⟨a \| α⟩ = ⟨b \| α⟩`（`a != b`），无有限行解 | 检查函数签名是否误将两个不同分支绑到了同一开放行参数 `α` |
| **符号效应标签未证不等** | 试图交换或越过尚未证明与目标不同的符号效应 `ask<T>` | 补充 `T != U` 约束，或显式分层处理避免隐式重排 |
| **效应嵌入多路由歧义** | 目标行含多层同名效应，存在多种合法映射 | 显式指明目标处理层或补充唯一路由证据，不依赖求解器任选 |
| **跨种类限定符不匹配** | 将 `!E #eff T` 与 `#eff !E T` 直接当成相等类型交付 | 显式处理或重排嵌套层次，明确失败与效应的先后控制流边界 |

遵循上述诊断分类与事务回退契约，错误行与效应行能够在保持严格健全性的前提下，为高阶组合器与大型跨模块工程提供可预测、可定位的编译期反馈。
