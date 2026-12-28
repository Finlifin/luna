# 25. 带上下文类型的阶段化代码构造（CMTT）

**语言：** [English](../../../tutorial/25-typed-code-construction-with-cmtt.md) · 简体中文

`inline if` 与 `inline for` 适合在单个函数体内部完成静态分支选择与循环展开。但在不少场景下，你需要把开放的运行时代码片段作为一等编译期值来构造、存放、传递和组合——例如在编译期把协议规则表或有限状态机转移表直接编译成平铺的运行时分派代码。

Flurry 通过**上下文模态类型论（CMTT）**提供这一能力：被引用的运行时代码是带类型的编译期值 `< Γ |- T >`，同时记录拼接点所需的运行时绑定上下文（`Γ`）与产出的结果类型（`T`），在代码真正拼接之前就完成类型、卫生性、错误行、效应行以及 `unsafe` 边界的完整检查。

## 带上下文的代码盒：`< Γ |- T >`

上下文代码类型 `< Γ |- T >` 描述一个代表运行时表达式的编译期值：

- `Γ` 是在拼接点必须提供的**有序运行时绑定序列**（如 `x: i32, y: bool`）；空上下文 `< |- T >` 仅表示不依赖局部运行时绑定，并不意味着该代码是纯函数。
- `T` 是运行时结果类型，完整包含未处理的错误行（`!E`）或代数效应行（`#Eff`）。
- 若被引用的代码体使用了 `unsafe` 操作，代码类型必须显式带有 `unsafe` 前缀：`unsafe < Γ |- T >`。

Flurry 中的 CMTT 严格限定为**两阶段**：`comptime` 负责构造 `< Γ |- T >` 值，`runtime` 负责执行拼接后的结果。代码值绝不能从运行时函数返回，也不能存进运行时结构体字段。

## 引用 `'(...)`、拼接 `~<...>` 与显式替换

使用 `'(expr)` 构造代码值，使用 `~<code>` 将其拼接到运行时位置。当引用体包含多条语句时，用 `'(do { ... })` 包裹：

```flurry
pure comptime fn make_logger(prefix: str) -> < value: i32 |- i32 > {
    '(do {
        println("{}: {}", prefix, value);
        value + 1i32
    })
}

fn trace_increment(input: i32) -> i32 {
    const body = make_logger("step");
    -- 显式替换将代码端口 `value` 接到运行时参数 `input`。
    ~[value = input]<body>
}

test trace_increment_test {
    let out = trace_increment(41i32);
    -- 在运行时（绝非编译期）打印 "step: 41"；`out` 为 42。
    let _ = out;
}
```

### 卫生性、端口暴露与同步替换

替换列表 `[ port = target ]` 左侧为接口端口，右侧必须是普通标识符（不能直接放任意表达式——需先用 `let tmp = ...;` 绑定）：

- **词法卫生性：** 引用会固定捕获形成位置处词法作用域中的精确绑定身份；拼接点之后的同名遮蔽绝不会劫持原有绑定。
- **显式端口暴露（`'[port = src](...)`）：** 将某个已捕获的词法绑定转为可替换端口，同时保持其余捕获固定不变。
- **同步交换：** `~[left = right, right = left]<code>` 中的所有替换项同时生效，彼此不会互相覆盖。

```flurry
fn hygiene_and_swap(a: i32, b: i32) -> Tuple<i32, i32> {
    -- `captured` 锁定捕获的是参数 `a`。
    const captured = '(a + 1i32);
    let a = 999i32;
    let hygienic = ~<captured>; -- 使用原参数 `a`，而不是 999。

    -- 显式替换同时交换 `left` 与 `right`。
    const diff: < left: i32, right: i32 |- i32 > = '(left - right);
    let swapped = ~[left = b, right = a]<diff>;
    (hygienic, swapped)
}
```

### 封闭控制边界、错误与 `unsafe`

普通引用 `'(...)` 强制执行**封闭控制边界**：

- 试图逃逸出引用的未封闭 `return`、`break`、`continue` 或 `resume` 在引用构造阶段即被拒绝（声明在引用*内部*的循环与闭包仍保有各自局部跳转目标）。
- 未处理的错误与效应显式保留在代码类型中（例如 `< len: usize |- !ParseErr usize >`），拼接点必须对其进行处理或在签名中声明。
- 拼接 `unsafe < Γ |- T >` 代码值时，拼接点必须位于 `unsafe` 函数或 `unsafe { ... }` 块内。

```flurry
-- 编译期错误：未封闭的 `return` 不能逃逸出引用。
-- fn bad_escape(flag: bool) -> i32 {
--     const bad = '(if flag { return 1i32; } else { 0i32 });
--     ~<bad>
-- }

-- 编译期错误：不能在安全代码中拼接 `unsafe < p: *i32 |- i32 >`。
-- fn bad_unsafe_splice(ptr: *i32) -> i32 {
--     const load: unsafe < p: *i32 |- i32 > = '(unsafe { p.* });
--     ~[p = ptr]<load>
-- }
```

## 单洞组合规则

每个独立的引用体 `'(...)` 内部**至多只能包含一个**代码拼接洞（`~<...>` 或隐式 `quote fn` 调用）。即便把两个拼接分别放进 `if` 的互斥分支中，或把同一个代码变量拼接两次，也一律被拒绝：

```flurry
-- 编译期错误：单个引用中出现了两个拼接洞（`~<left>` 与 `~<right>`）。
-- pure comptime fn bad_add(left: < |- i32 >, right: < |- i32 >) -> < |- i32 > {
--     '(~<left> + ~<right>)
-- }
```

单洞约束使每次引用检查保持线性与局部性，却丝毫不限制可生成程序的规模：在编译期循环中，每轮迭代围绕上一层代码包装一个单洞层，即可**链式组装**出任意规模的多语句或多分支程序：

```flurry
pure comptime fn repeat_tick(count: usize) -> < |- void > {
    var code: < |- void > = '(());
    for _ in 0usize..count {
        const previous = code;
        code = '(do {
            ~<previous>;
            println("tick");
        });
    }
    code
}

fn emit_three_ticks() {
    ~<repeat_tick(3usize)>;
}
```

## `quote fn` 与 `inline fn`

除了一等值 `< Γ |- T >`，Flurry 还提供 `quote fn` 用于保证零调用帧的参数化拼接：

| 形式 | 函数体阶段 | 调用点契约 | 是否存在运行时调用帧？ |
|---|---|---|---|
| `fn` | `runtime` | 普通函数调用 | 是 |
| `inline fn` | `runtime` | 允许优化器内联的运行时调用 | 可选（保留语义边界） |
| `quote fn` | `runtime` | 强制确定的编译期拼接 | 绝无（不可作为 `fn(...)` 函数指针逃逸） |
| `comptime fn -> < Γ \|- T >` | 生成器 `comptime`；引用体 `runtime` | 编译期运行生成器，经由 `~<...>` 拼接 | 生成器无运行时帧；拼接体在调用方内执行 |

两条规则使 `quote fn` 比文本宏可靠得多：

1. **实参单次求值：** 每个普通运行时实参在拼接体执行前按源码从左到右**恰好求值一次**，即使函数体内多次引用或忽略该参数也不例外。
2. **逻辑完成边界：** `quote fn` 内部的提前 `return` 只结束本次 `quote fn` 应用（将值返回给调用表达式并清理 `quote fn` 自身的局部变量），绝不会直接从外层调用函数返回。

```flurry
quote fn clamp_u32(value: u32, max_val: u32) -> u32 {
    if value > max_val {
        return max_val;
    }
    value
}

quote fn add_bias(value: u32, implicit quote bias: u32) -> u32 {
    value + bias
}

fn bounded_next(raw: u32) -> u32 {
    let clamped = clamp_u32(raw, 100u32);
    clamped + 1u32
}
```

`quote fn` 还支持 `implicit quote` 上下文参数（直接接入调用方绑定而不复制），以及用于函数体和匹配分支拼接的 `template fn` / `template quote fn`。

## 实战案例：将有限状态机编译为零开销代码

将单洞链式组装与共享上下文结合起来，我们可以在编译期把声明式转移表（`Array<Transition, n>`）编译成平铺的运行时分派器 `< state: u32, byte: u8 |- ?u32 >`，再由常规运行时 `while` 循环驱动任意长度的输入字节流。

从 `n - 1` **逆序**遍历到 `0`，可以把 `edges[0]` 放在最外层 `if` 上，从而完整保留转移表的声明优先级，同时每轮循环严格只使用一个拼接洞（`~<previous>`）：

```flurry
struct Transition {
    source: u32,
    byte: u8,
    target: u32,
}

pure comptime fn build_step(edges: Array<Transition, n>)
    -> < state: u32, byte: u8 |- ?u32 >
where n: usize
{
    var code: < state: u32, byte: u8 |- ?u32 > = '(null);
    var remaining = n;
    while remaining > 0usize {
        remaining -= 1usize;
        const edge = edges[remaining];
        const previous = code;
        code = '(if state == edge.source and byte == edge.byte {
            edge.target
        } else {
            ~<previous>
        });
    }
    code
}

-- 识别 ASCII 模式 `a[bc]*d`：'a'=97、'b'=98、'c'=99、'd'=100。
fn step(state: u32, byte: u8) -> ?u32 {
    const EDGES: Array<Transition, 4> = [
        Transition { source: 0u32, byte: 97u8, target: 1u32 },
        Transition { source: 1u32, byte: 98u8, target: 1u32 },
        Transition { source: 1u32, byte: 99u8, target: 1u32 },
        Transition { source: 1u32, byte: 100u8, target: 2u32 },
    ];
    const DISPATCH = build_step(EDGES);
    ~[state = state, byte = byte]<DISPATCH>
}

fn matches_pattern(input: Slice<u8>) -> bool {
    var pos: usize = 0usize;
    var state: u32 = 0u32;
    while pos < input.len() {
        let next? = step(state, input[pos].*) else {
            return false;
        }
        state = next;
        pos += 1usize;
    }
    state == 2u32
}
```

留意两个阶段之间干净的职责切分：

- **生成图（`comptime`）：** 一次性遍历 4 条有限转移边，并将 `edge.source`、`edge.byte` 与 `edge.target` 冻结为直接嵌入运行时代码的常量。
- **执行图（`runtime`）：** 以 `O(1)` 额外空间遍历任意长度的字节切片，没有任何表驱动解释器间接开销，并可按输入需要在 `'b'` 与 `'c'` 上任意次重复回到状态 `1`。

## 核心要点

- 上下文代码盒 `< Γ |- T >` 在编译期表示带类型的运行时代码，显式携带序贯运行时上下文、错误行、效应行与 `unsafe` 标记。
- 使用 `'(expr)`（多语句序列用 `'(do { ... })`）引用代码，使用 `~<code>` 或 `~[port = id]<code>` 拼接，使用 `'[port = src](...)` 在保持词法卫生性的前提下暴露可替换端口。
- 每个引用严格遵守**单洞约束**；在编译期循环中链式包装单洞引用即可组装任意多步骤或多分支程序。
- 需要保证零调用帧拼接、实参单次求值与局部 `return` 边界时使用 `quote fn`；普通允许优化器内联的运行时函数则使用 `inline fn`。

---

**导航：** [← 24. 两相 Trait、编译期协议与自定义视图](24-two-phase-traits-and-comptime-protocols.md) · [教程目录](README.md) · [26. 前端宏与全栈可编程选型指南 →](26-frontend-macros-and-metaprogramming-map.md)

**权威参考：** [CMTT：带上下文的代码生成](../docs/cmtt/index.md) · [引用代码与控制生成阶段](../docs/cmtt/quotation-and-stages.md) · [上下文、绑定身份与替换](../docs/cmtt/contexts-and-substitution.md) · [参数化代码、模板与规则接入](../docs/cmtt/quote-functions-and-templates.md) · [在编译时组装有限程序](../docs/cmtt/program-construction.md)
