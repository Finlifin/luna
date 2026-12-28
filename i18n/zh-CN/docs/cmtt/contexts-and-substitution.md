# 上下文、绑定身份与替换

**语言：** [English](../../../../docs/cmtt/contexts-and-substitution.md) · 简体中文

## 引言

开放代码（open code）是一份尚未闭合全部自由变量的程序片段，它需要的输入不是无类型的占位符文本，而是一组具有明确类型与依赖次序的 runtime 绑定。替换（substitution）负责把这些代码接口端口精确连接到接入点已经存在的具体对象上，并同步更新代码主体、结果类型、依赖类型与控制接口。

Flurry 同时提供**默认对应**与**显式替换**两套协同机制：默认对应让模板正文、词法捕获和模式成功路径自然地直接使用已有绑定，避免冗余样板；显式替换则用于端口重命名、输入重定向、双端口同时交换以及同名歧义消解。

## 语法

```text
contextual_expr_type -> unsafe? < runtime_binding* |- expr >
contextual_pattern_type -> < expr -| runtime_binding* >
quote_expr -> '(expr) | '[ substitution* ] (expr)
quote_pattern -> '<pattern> | '[ substitution* ] <pattern>
splice_expr -> ~<expr> | ~[ substitution* ] <expr>
splice_pattern -> ~<expr> | ~[ substitution* ] <expr>
substitution -> id = id
runtime_binding -> id : expr
```

其中，`substitution` 列表中的每一项均写作 `id = id`（逗号分隔），左侧与右侧均严格为标识符；`runtime_binding` 列表按顺序声明上下文 `Ψ` 中的每一项绑定及其类型表达式。

## 正式定义

### 有顺序的上下文 `Ψ`

上下文 `Ψ` 是一组**按依赖次序排列的 runtime 绑定序列**（telescope），它既不是无序集合，也不是错误行（`!E`）或代数效应行（`#Eff`）：

- **前项可被后项类型依赖**：`Ψ` 中靠后的绑定类型可以依赖靠前绑定所允许携带的 runtime 身份（参见[运行时依赖类型](../type/runtime-dependent-type.md)）。例如，后一项端口的类型可以依赖前一项 allocator 句柄或视图源对象的身份。
- **依赖不打破阶段边界**：这种类型层面的身份依赖只记录“哪两个 runtime 对象之间存在关联”，绝不意味着编译时生成器能够提前读取 runtime 对象的实际内存内容。
- **一致改名与对象身份区分**：对端口进行全局一致的 α-重命名不改变上下文接口的语义含义；但两个外部 runtime 对象哪怕类型相同、甚至在源码中恰好同名，也不代表它们是同一个对象。替换检查必须完整维持接口声明的依赖关系，绝不能退化为逐项比对类型形状。

### 替换映射的方向与同时性

无论出现在构造侧（quote）还是接入侧（splice），替换表 `lhs = rhs` 始终遵守统一的方向约定：**左侧是代码接口端口名，右侧是本次构造或接入环境中的具体名字**。

| 出现位置 | 语法示例 | 左侧（接口端口） | 右侧（环境名字） | 语义含义 |
|---|---|---|---|---|
| 表达式 quote 构造 | `'[c = a](a + b)` | 暴露给外部的端口 `c` | 主体中原绑定 `a` | 将主体对源码绑定 `a` 的引用抽象并暴露为可重绑定的开放端口 `c`；`b` 保持原绑定。 |
| 表达式 splice 接入 | `~[c = w]<code>` | 代码要求的端口 `c` | 当前作用域绑定 `w` | 用当前作用域的 runtime 绑定 `w` 供应端口 `c`。 |
| 模式 quote 构造 | `'[out = inner]<inner>` | 对外导出的端口 `out` | 模式内部绑定 `inner` | 将模式匹配成功时产生的绑定 `inner` 以接口名 `out` 对外导出。 |
| 模式 splice 接入 | `~[out = found]<pattern>` | 模式导出的端口 `out` | 接入点新绑定 `found` | 匹配成功时在当前作用域引入新绑定 `found` 承接端口 `out`。 |

替换表遵守四项刚性规则：

1. **同时替换（simultaneous substitution）**：同一替换表中的所有 `lhs = rhs` 条目同时生效，按并行映射解释，绝不按从左到右的文本顺序逐项覆写。因此 `~[left = right, right = left]<code>` 精确实现两端口互换。
2. **右侧仅限标识符**：替换表的右侧不允许写任意带副作用的复合表达式（例如禁止 `~[x = compute()]<code>`）。需要先计算实参时，必须先在接入点之外建立普通 runtime 绑定（`let tmp = compute(); ~[x = tmp]<code>`），以确保求值顺序、临时量生命周期与资源清理完全显式可控。
3. **模式接入引入新绑定**：模式 splice（`~[out = found]<pattern>`）在匹配成功路径上**引入全新绑定** `found`，不会对外部已有的同名 `var found` 执行赋值覆盖。
4. **输入别名允许、输出合并禁止**：表达式 splice 允许将两个不同的开放输入端口同时映射到同一个 runtime 对象（如 `~[a = x, b = x]<code>`），随后展开结果必须按真实的别名、借用读写与仿射消费关系接受完整检查；但模式 splice 的两个独立导出端口绝不能在无依据的情况下合并到同一个目标绑定名。

### 默认对应与显式覆盖

当接入处未给出显式替换表（或仅替换了部分端口）时，编译器依据以下四种合法来源建立**默认对应**：

| 默认对应来源 | 适用场景 | 卫生与身份保障 |
|---|---|---|
| **引用保留的原绑定** | quote 主体直接引用外层已解析的局部绑定或形参 | 记录原绑定的唯一声明身份，不受后续同名遮蔽影响。 |
| **模板授予的接口** | `template fn` 通过 `quote lambda` 参数向实例正文授予 `Ψ` | 仅暴露模板签名中明确声明的端口，不泄漏模板内部其他局部变量。 |
| **模式成功上下文** | 经模式 splice 引入并进入匹配成功分支的绑定 | 绑定身份归属于该次匹配成功作用域，失败路径不可见。 |
| **`implicit quote` 参数** | `quote fn` 或规则接收的隐式上下文输入 | 直接沿已有合法绑定对应接入，保持对象身份、别名与依赖。 |

默认对应的核心卫生边界如下：

- **身份一经确立即免疫遮蔽**：名字只在构造或声明所处的接口作用域内参与一次解析。一旦绑定身份确定，接入点之前后来出现的同名变量绝不会自动顶替它；类型恰好相同同样不构成替换依据。
- **缺失与歧义必须显式解决**：若某个开放端口既没有合法默认对应，或在上下文中存在歧义，编译器必须报错要求补充显式替换表，绝不能在作用域里随意挑选一个同类型变量凑数。
- **部分显式覆盖不撬动固定依赖**：显式替换表可以只覆盖一部分可替换的开放端口，其余端口继续使用各自的合法默认对应。但是，**已固定的外部依赖**（未在构造时抽象为端口的外层捕获）不能靠接入侧强行写一条 `~[fixed = other]` 就伪装成自由端口。

### 固定外部依赖与开放端口对比

| 维度 | 开放接口端口（`Ψ` 成员） | 固定外部依赖（词法捕获） |
|---|---|---|
| 构造方式 | 显式标注 `< p: T \|- ... >` 或构造重命名 `'[p = a](...)` | 在 `'(...)` 中直接引用外层已解析绑定且未抽象为端口 |
| 接入侧是否可用 `~[p = v]` 重定向 | 允许 | **拒绝**（固定身份不可重绑定） |
| 同名局部遮蔽是否影响其指向 | 需显式或由合法作用域端口供应 | 不受后续同名遮蔽影响，始终指向原声明 |
| 跨函数传递时的自由度 | 可在任何满足类型与依赖要求的接入点重新供应 | 始终受限于原绑定或原声明的可达性与生命周期 |

### 同时替换的形式化推演步骤

设开放代码 `code` 具有有序上下文 `Ψ = (p_1: T_1, p_2: T_2(p_1), ..., p_n: T_n(p_1, ..., p_{n-1}))`、结果类型 `R(p_1, ..., p_n)` 与主体 `e`。在接入点给出显式替换表 `~[p_i = v_i, ...]` 时，编译器按以下四步构造并检验同时替换 `σ`：

1. **合并默认对应与显式映射**：对 `Ψ` 中的每一个开放端口 `p_k`，若显式替换表包含 `p_k = v_k`，则取 `σ(p_k) = v_k`；否则从合法默认对应来源中解析唯一对应目标。若某个开放端口既未显式提供又无唯一默认对应，或显式表左侧出现了不存在于开放端口集合中的名字（包括试图重绑定已固定捕获的外部变量），立即报错拒绝。
2. **并行而非顺序改写**：将 `σ` 作为一张一次性并行映射表同时作用到所有出现位置。若采用从左到右逐项顺序替换，`~[left = right, right = left]` 会先将 `left` 改写为 `right`，再将所有 `right` 改写为 `left`，彻底破坏交换语义；同时替换保证每个端口仅按原始端口身份映射一次。
3. **沿 telescope 顺序逐项校验依赖类型**：依次检查 `v_1` 满足类型 `T_1`、`v_2` 满足替换后类型 `T_2[p_1 := v_1]`，直至 `v_n` 满足 `T_n[p_1 := v_1, ..., p_{n-1} := v_{n-1}]`。若两项之间存在 runtime 身份依赖（例如后项缓冲区视图依赖前项所有者句柄的精确身份），必须验证目标对象满足同一身份约束，而不仅仅比较类型名是否一致。
4. **同步更新结果类型与刷新内部局部**：最终接入表达式的类型为 `R[σ]`（同时保留并替换其中的错误行 `!E` 与效应行 `#Eff` 中的依赖项），同时对 `e` 内部自行声明的局部变量执行 α-刷新，保证接入后的代码内部名字不会与外层作用域发生意外碰撞。

### 表达式替换与模式替换的对称性及边界对比

| 对比维度 | 表达式替换（`< Ψ \|- R >`） | 模式替换（`< T -\| Ψ >`） |
|---|---|---|
| **数据流方向** | 接入点向代码主体**供应**输入绑定 `Ψ`。 | 模式匹配成功后向接入点**导出**新绑定 `Ψ`。 |
| **构造侧重命名** | `'[port = local](body)` 把内部对 `local` 的读取抽象为输入端口 `port`。 | `'[out = inner]<pat>` 把模式绑定 `inner` 以导出端口 `out` 对外公布。 |
| **接入侧映射** | `~[port = target]<code>` 用已有绑定 `target` 供应端口 `port`。 | `~[out = found]<pat>` 在匹配成功作用域中引入全新绑定 `found`。 |
| **与同名旧变量的关系** | 读取外层已有绑定 `target` 的身份与值。 | 引入全新局部绑定 `found` 遮蔽旧名，**绝不**对同名旧 `var` 赋值。 |
| **多端口映射至同一标识符** | **语法允许**（如 `~[a = x, b = x]`），但展开后必须通过别名与仿射资源检查。 | **拒绝**：模式的两个独立导出端口不能在无依据情况下合并为同一个绑定名。 |
| **替换失败／不匹配路径** | 编译期端口缺失或类型／依赖不符直接报错。 | 模式在运行时匹配失败时，所有导出绑定在失败路径上不可见且不初始化。 |

### 控制边界、安全边界与资源责任

替换不是纯粹的标识符换名，它必须**同时作用于上下文 `Ψ`、程序主体、结果类型以及相关的控制与依赖接口**：

- **控制目标不可被同名边界劫持**：`return`、`break`、`continue`、`resume` 的控制目标在构造时即受规则约束，不能因为接入点外层恰好存在一个循环或函数而被重新解释。普通表达式 quote（`'(...)`）与模式 quote（`'<...>`）建立**封闭控制边界**（DR-0019）：禁止在 quote 中使用未在 quote 内部闭合的 `return`、`break`、`continue`、`resume` 或指向外层函数的错误／可选传播；quote 内部自行声明的函数、闭包与循环各自保留其局部控制目标，而内部未处理的错误行 `!E` 与代数效应行 `#Eff` 必须完整体现在代码结果类型 `R` 中并由接入处按常规规则检查。
- **Quote 内的 `unsafe` 边界（DR-0019）**：若 quote 主体内部包含 `unsafe { ... }` 或其他需要不安全上下文的操作，其 `unsafe` 能力必须自动传播至代码类型（记作 `unsafe < Ψ |- R >`），且在接入点（`~<code_expr>`）必须处于 `unsafe` 函数或 `unsafe { ... }` 块内；普通 `safe` 的 `comptime fn` 不得借 quote 将 `unsafe` 操作静默注入安全的 runtime 函数（参见[安全分级与 `unsafe` 边界](../program-verification/safety.md)）。
- **复制代码值不复制 runtime 资源**：在编译时把同一份代码值赋给多个 `const` 绑定或多次传入生成器，只复制代码描述本身。接入后，编译器按展开后的真实绑定重新核查别名、仿射移动、可变读写以及退出路径上的 `Drop` 清理；默认对应的书写便利性绝不降低任何资源安全要求（参见[移动与初始化](../resource-management/moves-and-initialization.md)与[清理展开](../resource-management/drop-elaboration.md)）。

## 常见示例

### 引用保留原绑定，免疫后续同名遮蔽

```flurry
fn read_original(value: i32) -> i32 {
    const code = '(value + 1i32);
    let value = 100i32;
    ~<code>
}

test { println("{}", read_original(41i32)); }
```

输出 `42`。构造 `code` 时，主体中的 `value` 已经绑定到函数形参的身份；随后的 `let value = 100i32;` 创建的是新的局部绑定，不会改写 `code` 已记录的原身份。

### 构造时暴露开放端口，接入时显式重定向

```flurry
fn redirected(a: i32, b: i32, replacement: i32) -> i32 {
    const code = '[port = a](a + b);
    ~[port = replacement]<code>
}

test { println("{}", redirected(1i32, 2i32, 40i32)); }
```

输出 `42`。构造侧 `'[port = a](a + b)` 仅将 `a` 暴露为开放端口 `port`，而 `b` 继续作为固定绑定指向形参 `b`。接入侧 `~[port = replacement]<code>` 把 `port` 重定向至 `replacement`，从而计算 `40 + 2`。

### 同时替换安全交换两个端口

```flurry
fn swapped(left: i32, right: i32) -> i32 {
    const code: < left: i32, right: i32 |- i32 > = '(left - right);
    ~[left = right, right = left]<code>
}

test { println("{}", swapped(3i32, 10i32)); }
```

输出 `7`。映射 `left = right` 与 `right = left` 同时生效，展开后精确得到 `right - left`（即 `10 - 3`），不会先覆写 `left` 再导致减法两端变成同一个值。

### 模板通过 `quote lambda` 提供默认绑定对应

```flurry
template fn with_adjusted(
    value: i32,
    quote lambda body: < adjusted: i32 |- i32 >,
) -> i32 {
    let adjusted = value + 1i32;
    ~<body>
}

fn doubled use with_adjusted { adjusted * 2i32 }

test { println("{}", doubled(20i32)); }
```

输出 `42`。模板 `with_adjusted` 在接口中明确授予上下文端口 `adjusted: i32`，因此实例 `doubled` 的正文与模板体内的 `~<body>` 之间已经建立合法默认对应，无需重复书写 `~[adjusted = adjusted]<body>`。

### 部分显式覆盖与默认对应协同工作

显式替换表只需列出需要重定向的开放端口；其余开放端口可继续由模板授予的合法默认对应满足，而未抽象为端口的捕获则保持原绑定身份：

```flurry
template fn with_base(
    base: i32,
    quote lambda body: < base: i32 |- i32 >,
) -> i32 {
    ~<body>
}

fn partial_override use with_base {
    let seed = 1i32;
    let alt = 30i32;
    let offset = 2i32;
    const code = '[x = seed](seed + base + offset);
    ~[x = alt]<code>
}

test { println("{}", partial_override(10i32)); }
```

输出 `42`（`30 + 10 + 2`）。这里开放端口 `x` 由显式替换 `x = alt` 重定向，模板授予的 `base` 沿默认对应接入，而未抽象为端口的 `offset` 始终保持对原局部绑定 `offset` 的固定依赖。

### 模式 quote 导出重命名与模式 splice 引入新绑定

模式替换在匹配成功路径上创建全新局部绑定，绝不会覆写外层已经存在的同名 `var`：

```flurry
fn match_with_fresh_binding(input: u32) -> u32 {
    var found = 100u32;
    const pat: < u32 -| out: u32 > = '[out = inner]<inner>;
    let result = input match {
        ~[out = found]<pat> => found + 2u32,
    };
    -- 外层 var found 保持 100u32，未被模式接入覆写
    if found == 100u32 { result } else { 0u32 }
}

test { println("{}", match_with_fresh_binding(40u32)); }
```

输出 `42`。匹配分支中的 `~[out = found]<pat>` 引入了一个全新的分支内局部绑定 `found`（值为 `40u32`），分支外部的 `var found` 始终保持 `100u32`。

### 替换中的代数效应与错误行

上下文替换绝不擦除或改写被引用主体所携带的代数效应行或错误行：

- 若被引用表达式在 `'(...)` 内部触发了代数效应 `log(x)#`，其上下文类型为 `< x: i32 |- #log i32 >`（或 `< x: i32 |- #log void >`），接入点必须位于声明了 `#log` 的函数内，或由效应处理器 `(~[x = v]<code>)# { log(msg) => ... }` 显式处理。
- 若被引用表达式可能产生错误 `error DecodeErr.Truncated`，其上下文类型完整携带 `!DecodeErr`，接入点必须继续向外传播 `!DecodeErr` 或使用 `(~[...]<code_expr>)! { ... }` 消除错误。
- 效应行与错误行的兼容性核验在替换完成、并且效应或错误签名中涉及的全部依赖类型均已实例化**之后**执行。

### 有序上下文中保留运行时依赖身份

当上下文 `Ψ` 中后一项绑定在类型层面依赖前一项的 runtime 身份时，替换会同步更新绑定与依赖类型，不能仅凭类型形状相同就混搭两个不同对象：

```flurry
struct Handle where quote owner: lift *u32 {
    tag: u32,
}

fn verify_pair(
    owner: *u32,
    handle: Handle<owner>,
) -> u32 {
    const read_tag: < ctx_owner: *u32, item: Handle<ctx_owner> |- u32 > = '(item.tag);
    -- 同步替换 ctx_owner = owner 后，Handle<ctx_owner> 更新为 Handle<owner>
    ~[ctx_owner = owner, item = handle]<read_tag>
}
```

将 `ctx_owner` 替换为 `owner` 后，第二项的期望类型 `Handle<ctx_owner>` 同步变为 `Handle<owner>`，与实参 `handle` 的精确运行时依赖类型一致。若尝试传入关联到另一个 `*u32` 对象的 `Handle<other_owner>`，即便两个所有者的表面类型都是 `*u32`，也会因运行时依赖身份不匹配而被静态拒绝。

### 拒绝例：在安全函数中接入 `unsafe` 代码（DR-0019）

以下为独立拒绝例：

```flurry
fn safe_entry(ptr: *i32) -> i32 {
    const read_ptr: unsafe < p: *i32 |- i32 > = '(unsafe { p.* });
    ~[p = ptr]<read_ptr>
}
```

由于 `read_ptr` 携带 `unsafe` 安全能力前缀，在未包裹 `unsafe { ... }` 块且未声明为 `unsafe fn` 的普通 `safe` 函数 `safe_entry` 中直接接入会被拒绝。

### 拒绝例：缺失上下文供应

```flurry
fn missing() -> i32 {
    const code: < needed: i32 |- i32 > = '(needed);
    ~<code>
}
```

接口中声明的虚拟端口 `needed: i32` 不会凭空变成 runtime 值。接入处既没有默认对应也没有提供 `~[needed = ...]`，程序被拒绝。

### 拒绝例：试图重绑定已固定的外部依赖

```flurry
fn hijack_fixed(a: i32, b: i32) -> i32 {
    const code = '(a + 1i32);
    ~[a = b]<code>
}
```

`code` 在构造时直接捕获了外层形参 `a`，并未通过 `'[a = a](a + 1i32)` 或显式接口 `< a: i32 |- i32 >` 将其开放为可替换端口。因此在接入侧试图用 `~[a = b]` 重定向固定依赖 `a` 会被拒绝。

### 拒绝例：替换表右侧使用带副作用的复合表达式

```flurry
fn compute() -> i32 { 41i32 }

fn bad_substitution_rhs() -> i32 {
    const code: < x: i32 |- i32 > = '(x + 1i32);
    ~[x = compute()]<code>
}
```

替换表右侧只允许标识符，不接收任意表达式。正确写法是先将计算结果绑定到局部变量 `let input = compute();`，再执行 `~[x = input]<code>`。

### 拒绝例：接入后重复消费同一个仿射资源

```flurry
struct Token {
    id: u32,
}

fn consume(tok: Token) -> u32 { tok.id }

fn duplicate_move(tok: Token) -> u32 {
    const use_pair: < first: Token, second: Token |- u32 > =
        '(consume(first) + consume(second));
    ~[first = tok, second = tok]<use_pair>
}
```

语法上允许把两个输入端口 `first` 与 `second` 同时映射到同一个标识符 `tok`，但展开后控制流对默认仿射（`Once`）的 `tok` 执行了两次移动消费。接入后的资源检查器会依据真实展开结果报错拒绝第二次移动。

### 拒绝例：模式两个独立导出端口合并到同一绑定名

```flurry
struct Pair {
    left: u32,
    right: u32,
}

fn merge_pattern_exports(pair: Pair) -> u32 {
    const pat: < Pair -| a: u32, b: u32 > = '<Pair { left: a, right: b }>;
    pair match {
        ~[a = dup, b = dup]<pat> => dup,
    }
}
```

与表达式输入端口允许别名映射不同，模式 splice 导出的是两个独立的新绑定。试图把 `a` 与 `b` 无依据地合并到同一个目标名 `dup` 会导致绑定冲突，在替换检查阶段即被拒绝。

## 与 Rust / Zig / C / C++ 的关键差异

- **C 与 Rust 宏**：C 预处理宏执行词法 token 替换，Rust 声明宏提供基于语法上下文的卫生规则（[Rust 宏卫生](https://doc.rust-lang.org/reference/macros-by-example.html#hygiene)）；它们都不直接提供本篇所述的“带依赖次序、带类型上下文接口 `Ψ` 的同时替换机制”。
- **C++ 模板与 Zig comptime**：C++ 模板参数与 Zig 的 `comptime` 可以显式传递生成所需的类型、常量或符号信息，但 Flurry 在此基础上对每个开放端口与固定捕获显式区分绑定身份，并在替换后强制复核依赖类型与仿射资源契约，不能据此省略对象身份检查。

## 运行时实现设计引导

上下文替换全部在编译时完成，目标 runtime 程序直接操作实际供应的对象，不存在任何运行时环境字典查找：

- 普通函数形参在接入时可以建立独立的新鲜绑定，但指针所指目标、视图来源与运行时依赖对象绝不能仅仅因为形参或端口改名就被视为全新的独立对象。
- 代码接入后若涉及资源清理，必须严格按实际展开的控制流路径执行 `Drop`。某个开放端口虽然出现在接口 `Ψ` 中但未被主体正文实际读取，不足以证明与该实参关联的资源所有权或清理责任可以凭空消失。

## 编译器实现引导

实现上下文绑定与替换时，编译器按以下六步推进：

1. **绑定身份分型**：在符号表与代码见证中，以稳定且互不冲突的内部身份严格区分四类实体：开放接口端口、代码内部局部绑定、固定外部依赖以及顶层全局声明。
2. **构建单次同时替换表**：将合法默认对应与显式 `~[...]` 替换表合并为一次原子性的同时映射；对重复目标、缺失端口、尝试重绑定固定依赖以及歧义对应立即生成精准诊断。
3. **沿依赖次序校验 `Ψ`**：严格按照 `Ψ` 的声明顺序逐项检查替换后的类型与 runtime 身份约束，绝不对多个未知上下文片段做无依据的自由重排。
4. **刷新内部局部身份**：每次执行 splice 展开时，为代码主体内部自建的局部变量与标签分配全新的内部身份（α-刷新），确保同一份代码被多次接入时内部局部不会意外串扰；同时保持固定外部依赖与全局声明的原声明来源不变。
5. **全界面同步替换**：把同一份同时替换表一致应用于程序主体、结果类型、依赖类型注解以及相关的控制/效应接口，不留半替换状态。
6. **生成后复核资源与效应**：在展开后的真实控制流与绑定关系上重新运行移动检查、别名读写检查、清理展开、错误行检查与效应行检查。

需要明确边界分工：涉及程序状态、内存有效性与资源生命周期的义务由程序验证层和资源管理规则负责；PTC（类型命题约束）只处理其中属于类型层面的命题，不能充当任意绑定解析、内存有效性或控制流分析的通用求解器。

## 相关规范

- [CMTT：带上下文的代码生成](index.md)
- [引用代码与控制生成阶段](quotation-and-stages.md)
- [`Any`、`any` 与代码接入的证据](any-and-code-evidence.md)
- [参数化代码、模板与规则接入](quote-functions-and-templates.md)
- [运行时依赖类型](../type/runtime-dependent-type.md)
- [移动与初始化](../resource-management/moves-and-initialization.md)
- [清理展开](../resource-management/drop-elaboration.md)
- [安全分级与 `unsafe` 边界](../program-verification/safety.md)
