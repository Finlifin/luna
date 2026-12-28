# 03. 控制流、后缀匹配与跳转守卫

**语言：** [English](../../../tutorial/03-control-flow-and-pattern-matching.md) · 简体中文

Flurry 在**产值条件表达式**（`if`、`when`、`match`）与**语句型循环**（`while`、`for`）之间划出了清晰边界。在此之上，四种日常惯用法构成了绝大多数 Flurry 代码的控制流骨架：扁平的 `when` 条件分支、后缀形式的 `expr match { ... }`、带条件守卫的提前退出（`return ... while cond;`），以及可失败模式绑定（`if ... is ... do`、`while ... is ... do` 与 `let ... else`）。

本章介绍如何以最少的嵌套层次组织分支、循环、模式匹配与提前返回。

## 条件表达式：`if` 与 `when`

`if` 是表达式，其条件必须为 `bool` 类型（整数和指针绝不会隐式转换为 `bool`）。当 `if` 产出值时，所有分支必须统一到兼容类型；不带 `else` 的 `if` 类型为 `void`（除非命中分支在静态上发散）。

```flurry
fn abs_diff(a: i32, b: i32) -> i32 {
    if a >= b { a - b } else { b - a }
}

-- 编译期错误：各分支类型不一致（i32 与 str）
-- fn bad_if(flag: bool) -> i32 { if flag { 1 } else { "two" } }
```

需要依次测试三个及以上相互独立的布尔条件时，使用 **`when`**。注意 **`when` 不带被匹配对象**——每个分支按源码顺序依次求值其布尔谓词，执行首个为 `true` 的分支：

```flurry
fn http_category(code: u16) -> str {
    when {
        code >= 200u16 and code < 300u16 => "success",
        code >= 300u16 and code < 400u16 => "redirect",
        code >= 400u16 and code < 500u16 => "client_error",
        code >= 500u16 and code < 600u16 => "server_error",
        else => "other",
    }
}
```

## 后缀 `match` 与核心模式

多分支模式匹配采用后缀形式 `expr match { ... }`，使数据流自然地从左向右推进。多分支 `match` 必须是**穷尽的**：被匹配对象的每一种可能取值都必须被覆盖（或由 `_` 通配分支兜底）。

```flurry
enum Token {
    eof,
    number(i64),
    ident(str),
    punct(char),
}

fn describe_token(tok: Token) -> str {
    tok match {
        .eof => "end of input",
        .number(n) if n < 0 => "negative number",
        .number(0) => "zero",
        .number(_) => "positive number",
        .ident("if" or "when" or "match") => "control keyword",
        .ident(_) => "identifier",
        .punct('(' or ')') => "parenthesis",
        .punct(_) => "punctuation",
    }
}
```

核心模式组合子支持递归嵌套：

| 模式形式 | 语法 | 示例 |
|---|---|---|
| 字面量 / 负数 | `0`、`-3`、`'a'`、`"ok"`、`true` | `-1 => "err"` |
| 绑定 / 通配 | `x`、`_` | `_ => "fallback"` |
| 区间 | `a..b`、`a..=b`、`..=b`、`a..` | `0..=9 => "digit"` |
| 或模式 | `p1 or p2` | `' ' or '\t' or '\n' => true` |
| 整体绑定 | `pat as whole` | `{ ready: true } as whole => whole` |
| 守卫 | `pat if cond` | `n if n % 2 == 0 => "even"` |
| 元组 / 结构体 / 切片 | `(a, b)`、`{ x, y: 0 }`、`[head, ...rest]` | `[first, ..._] => first` |
| 顺序计算 | `pat and expr is pat2` | `n and (n % 2 == 0) is true => "even"` |

关于浮点区间、守卫与谓词匹配，需注意以下三点：

- 在 IEEE 754 的 `f32` / `f64` 匹配中，`NaN` 对所有有序区间都匹配失败（`..0.0` 与 `0.0..` 均不覆盖 `NaN`），因此必须包含 `_`（或自比较守卫 `x if x != x`）才能满足穷尽性。
- 模式守卫使用 **`if`**（`n if n > 0`），而 `return` / `break` / `continue` 的跳转守卫使用 **`while`**。
- 布尔谓词形式 `expr matches pat` 求值为 `bool` 且不向外导出绑定。若在 `if` 条件中使用结构体模式，需要加括号避免 `{` 被解析为 `if` 块体：`if (pt matches Point { x: 0, y: _ }) { ... }`。

## 循环、标签与跳转守卫

`while` 和 `for` 是**语句**而非表达式，且 `break` 不携带返回值。无限循环写作 `while true { ... }`。

- `for pat in iterable { ... }` 可遍历区间（`0usize..n`、`0usize..=n`）、切片、数组以及任意实现了 `Iterator` 或 `IntoIterator` 的类型。
- 任意循环都可以用 `:name` 附带标签（`for :outer ...` 或 `while :scan ...`），并用 `break outer;` 或 `continue outer;` 精确跳转到该层循环。

### 高频惯用法：`return` / `break` / `continue ... while cond;`

为了避免单行提前退出演变成层层嵌套的 `if` 块，可以直接在 `return`、`break` 或 `continue` 后追加 **`while cond`**。只有当 `cond` 求值为 `true` 时，该跳转才会执行：

```flurry
fn find_in_matrix(rows: Slice<Slice<i32>>, target: i32) -> ?Tuple<usize, usize> {
    for :row r in 0usize..rows.len() {
        let line? = rows.get(r) else { continue row; }
        for :col c in 0usize..line.len() {
            let cell? = line.get(c) else { break col; }
            continue col while cell < 0;           -- 跳过负数项
            break row while cell == -999;          -- 哨兵值终止搜索
            return (r, c) while cell == target;    -- 找到目标位置
        }
    }
    null
}
```

跳转守卫一律使用 `while`（而非 `if`），从而与前缀 `if` 表达式保持完全无歧义。

```flurry
-- 编译期错误：
-- fn bad_guard(x: i32) -> i32 { return x if x > 0; 0 }   -- 应使用 `while`，而非 `if`
-- let bad_val = while true { break 42; }                  -- `while` 是语句；`break` 不带值
```

循环标签与变量共享 Flurry 的统一词法命名空间：如果在 `for :row ...` 内部声明了局部变量 `let row = ...;`，该变量会遮蔽标签 `:row`，此后的 `break row;` 会在静态阶段被拒绝，而不会越过局部变量去匹配外层标签。

## 模式驱动的分支与循环

当只需要匹配单个模式，或者循环要在某模式持续匹配时继续执行时，使用 `is ... do` 形式或 `let ... else`。

### `if expr is pat do { ... }`

单模式分支必须写明 `do` 关键字并使用花括号块体（可选附带 `else` 分支）：

```flurry
fn extract_number(tok: Token) -> i64 {
    if tok is .number(n) do {
        n
    } else {
        0i64
    }
}

-- 编译期错误：`if ... is` 中必须写 `do`
-- if tok is .number(n) { n }
```

### `while expr is pat do { ... }`

`while ... is ... do` 在每次迭代时重新求值被匹配对象，只要匹配成功就执行循环体，匹配失败时正常退出循环：

```flurry
struct Countdown {
    remaining: u32,
}

impl Countdown {
    fn next(*self) -> ?u32 {
        return null while self.remaining.* == 0u32;
        let current = self.remaining.*;
        self.remaining.* = current - 1u32;
        current
    }
}

fn sum_countdown(start: u32) -> u32 {
    var cd = Countdown { remaining: start }
    var total: u32 = 0u32;
    while cd.next() is n? do {
        total += n;
    }
    total
}
```

多分支形式 `while :pump source.poll() is do { .data(x)? => ..., .done? => break pump }` 同样在任意列出的分支匹配时持续循环，并在无分支匹配时自动退出。

### `let pat = expr else { ... }`

使用 `let ... else` 可以在当前作用域中绑定可失败模式，并在匹配失败时立即发散退出。`else` 块**必须发散**（例如执行 `return`、`break`、`continue` 或调用返回 `never` 的函数），并且由于它以 `}` 结尾，后面不加分号：

```flurry
fn parse_port_pair(input: str) -> ?Tuple<u16, u16> {
    let (left, right)? = input.split_once(":") else {
        return null;
    }
    let a = left.parse<u16>()! { _ => return null }
    let b = right.parse<u16>()! { _ => return null }
    (a, b)
}

-- 编译期错误：`else` 块必须发散
-- fn bad_let_else(opt: ?u32) -> u32 {
--     let n? = opt else { 0u32 }
--     n
-- }
```

## 本章要点

- `if` 和 `when` 是表达式（`when` 不带被匹配对象）；`for` 和 `while` 是语句，且 `break` 不带值。
- 后缀 `expr match { ... }` 必须穷尽；模式守卫使用 `if`（`pat if cond`）。
- 优先使用扁平的跳转守卫（`return x while cond;`、`break label while cond;`、`continue label while cond;`）替代单行提前退出的嵌套 `if`。
- 可失败模式匹配使用 `if expr is pat do { ... }`、`while expr is pat do { ... }` 与 `let pat = expr else { diverge }`（`}` 后不加分号）。

---

**上一章：** [02. 结构体、枚举、元组与类型别名](02-structs-enums-and-tuples.md) · **目录：** [教程首页](README.md) · **下一章：** [04. 原生可选类型与错误结果](04-optionals-and-error-handling.md)

**权威参考：** [基本控制流](../docs/control-flow/basic.md) · [模式匹配](../docs/control-flow/pattern-matching/index.md) · [惯用代码风格](../docs/style/idiomatic-code.md)
