# 01. 值、绑定与表达式规则

**语言：** [English](../../../tutorial/01-values-bindings-and-expressions.md) · 简体中文

Flurry 的表层语法围绕四条统一规则展开：点分隔路径（`a.b.c`）、后缀值链式操作（`val.as(u64)`）、前缀类型构造器（`*T`、`?T`、`!E T`），以及两侧以空白分隔的二元中缀运算符（`a + b`）。先掌握这四条规则，后续的结构体、模式匹配、错误处理与泛型代码都会保持一致的从左到右阅读顺序。

本章介绍局部变量与常量绑定（`let`、`var`、`const`）、原始类型与字面量、注释、分号省略规则、中缀运算符、表达式块（`do { ... }`）以及显式类型转换（`.as(T)`）。

## 注释与分号省略规则

Flurry 使用 `--` 表示单行注释，使用可嵌套的 `{- ... -}` 表示块注释。语言不采用 `//` 或 `/* */`，从而将 `/` 完整保留给除法及带后缀的运算符。

```flurry
-- 单行注释
{- 多行块注释
   {- 块注释支持嵌套 -}
   仍处于外层注释中 -}
```

块内语句以分号 `;` 分隔，但有一条严格的分号省略规则：**当一条语句或声明以右花括号 `}` 结尾时，省略末尾分号**（不得写成 `};`）。

```flurry
use std.prelude.*;

fn greet(flag: bool) {
    let message = if flag {
        "ready"
    } else {
        "waiting"
    }                          -- 以 '}' 结尾：不加分号
    println("{}", message);    -- 以 ')' 结尾：必须加分号
}

-- 编译期错误：以花括号结尾的语句后不得附加冗余分号
-- let bad = if flag { 1 } else { 2 };
```

在以逗号分隔的列表内部——例如函数参数列表、结构体字段、元组元素以及 `match` 分支——各项之间使用逗号 `,` 分隔，而不是分号。

## 绑定：`let`、`var` 与 `const`

每个局部绑定都必须提供显式初始化表达式。Flurry 区分三种日常绑定形式：

| 关键字 | 所属阶段 | 整体重新赋值 | 典型用途 |
|---|---|---|---|
| `let` | 运行时（或编译期） | 禁止（拒绝 `x = ...`） | 默认局部绑定 |
| `var` | 运行时（或编译期） | 允许（`x = ...`、`x += 1`） | 可重新赋值的局部变量 |
| `const` | 仅编译期 | 禁止 | 具名编译期常量 |

```flurry
const MAX_RETRIES: u32 = 3u32;

fn compute_total(base: u32) -> u32 {
    let step: u32 = 4u32;
    var acc: u32 = base;
    acc += step * MAX_RETRIES;
    acc
}
```

关于 `let` 与 `var`，有两条关键规则：

1. **`let` 限制的是重新绑定变量名，而不是修改对象内部存储。** 写下 `let x = ...` 会禁止对 `x` 进行整体重新赋值（`x = ...`）和复合赋值（`x += 1`）；而修改结构体字段（`x.field = ...`）、经由指针写入（`x.ref.* = ...`）或调用 `*self` 方法，受对象自身的内存契约约束，而不是由 `let` / `var` 决定。
2. **初始化表达式不可省略。** 写成 `var count: u32;` 而不附带 `= ...` 会触发编译期错误。当初始化表达式或后续上下文能够确定类型时，局部类型标注可以省略（如 `let count = 42u32;`）。

```flurry
fn binding_errors() {
    let fixed = 10u32;
    -- 编译期错误：不能对 `let` 绑定重新赋值
    -- fixed = 20u32;
    -- fixed += 1u32;

    -- 编译期错误：缺少初始化表达式
    -- var uninit: u32;
}
```

### 遮蔽（Shadowing）

在同一代码块中再次用 `let` 声明同名绑定，会引入一个新的绑定而非修改旧绑定。右侧初始化表达式在新绑定进入作用域**之前**求值：

```flurry
fn shadow_example() -> u32 {
    let count: u32 = 10u32;
    let count: u32 = count + 5u32; -- 读取外层 `count`（值为 10）
    count                          -- 结果为 15
}
```

## 原始类型与字面量

Flurry 的核心原始类型由 `builtin.prelude` 自动导出，无需显式导入即可使用：

- **定宽整数：** 有符号 `i8`、`i16`、`i32`、`i64`、`i128`，无符号 `u8`、`u16`、`u32`、`u64`、`u128`，以及指针宽度 `isize`、`usize`。
- **浮点数：** `f32`（32 位 IEEE 754）与 `f64`（64 位 IEEE 754），带有 `f64.NAN`、`f64.INFINITY` 等关联常量。
- **其他标量：** `bool`（`true`、`false`）、`char`（单个 Unicode 标量值）、`str`（UTF-8 字符串切片）、`Symbol`（`.name`）与 `void`（单元类型，唯一值为 `()`）。

无后缀整数字面量最初具有编译期任意精度类型 `Integer`，随后拼接到目标上下文要求的运行时整数类型（无约束时默认为 `i32`），并在编译期执行值域检查。无后缀浮点字面量默认为 `f64`。

```flurry
fn literals_demo() {
    let dec = 1_000_000;        -- i32（无约束时的默认类型）
    let byte: u8 = 255;         -- 编译期检查是否落在 u8 范围内
    let mask = 0xFF_00u32;      -- 十六进制字母必须全大写或全小写
    let bits = 0b1010_0101u8;
    let perm = 0o755u16;
    let neg = -42;

    let pi = 3.14159;           -- f64（小数点两侧都必须有数字）
    let eps = 1.0e-6f32;
    let letter: char = 'λ';
    let text: str = "hello, " "flurry"; -- 相邻字符串字面量自动合并
    let tag: Symbol = .ready;
    let unit: void = ();

    let _ = (dec, byte, mask, bits, perm, neg, pi, eps, letter, text, tag, unit);
}
```

词法分析器与类型检查器会强制执行以下字面量规则：

- 十六进制字母必须统一大写（`0xDEAD_BEEF`）或统一小写（`0xdead_beef`），混合大小写（`0xDeadBeef`）会被拒绝。
- 进制前缀只允许小写（`0b`、`0o`、`0x`）。
- 浮点字面量的小数点 `.` 两侧都必须有数字（`0.5`、`1.0e6` 合法；`.5`、`1.`、`1e6` 被拒绝）。
- 字符串字面量仅支持**编译期插值**（使用 `const` 绑定的 `"v$VERSION"` 或 `"${MAJOR}.${MINOR}"`）；运行时格式化请使用 `format` 与 `println`（见第 05 章）。
- 越界拼接会在编译期直接报错：`let bad: u8 = 256;` 与 `let bad_u: u32 = -1;` 均无法通过编译。

## 空白敏感的中缀运算符与布尔逻辑

Flurry 对七个基础二元运算符 `<`、`>`、`+`、`-`、`*`、`/`、`%` 及其带后缀变体实行统一词法规则：**当且仅当运算符两侧都存在空白字符时，它才会被解析为中缀运算符。**

这条规则让嵌套泛型（`Vec<Vec<u32>>`）、一元取负（`-42`）和指针类型（`*u32`）完全无歧义，同时支撑起带后缀的运算符族：

| 运算符族 | 示例 | 语义 |
|---|---|---|
| 标准算术 | `a + b`、`a - b`、`a * b`、`a / b`、`a % b` | 带溢出检查的算术运算 |
| 回绕算术（`%`） | `a +% b`、`a -% b`、`a *% b`、`a /% b` | 模意义下的回绕运算 |
| 饱和算术（`\|`） | `a +\| b`、`a -\| b`、`a *\| b`、`a /\| b` | 钳位到 `MIN` / `MAX` |
| 移位与循环移位 | `a << 2u32`、`a >> 1u32`、`a <<< 3u32`、`a >>> 1u32` | 带检查移位；按位宽取模的循环移位 |
| 拼接（`+`） | `a ++ b` | `BitVec`、`String ++ str`、编译期列表/字符串 |
| 比较 | `a == b`、`a != b`、`a < b`、`a <= b`、`a > b`、`a >= b` | 关系谓词 |

布尔逻辑使用英文关键字 `and`、`or`、`not`，不使用 C 风格符号 `&&`、`||` 或 `!`。

```flurry
fn operator_demo(a: u8, b: u8, ready: bool) -> bool {
    let wrapped = a +% b;
    let clamped = a +| b;
    let shifted = a << 2u32;
    -- 非空后缀移位运算符优先级高于 ==（优先级 55 > 40）
    let matches_mask = shifted == 1u8 << 2u32;

    -- 编译期错误：中缀 '+' 两侧缺少空白
    -- let bad = a+b;

    -- 编译期错误：不存在回绕复合赋值运算符
    -- var x = a; x +%= b; -- 请改写为 `x = x +% b;`

    (wrapped <= clamped) and (matches_mask or not ready)
}
```

## 表达式块与 `do { ... }`

Flurry 在表达式位置**不**把裸 `{ ... }` 当作语句块：空 `{}` 表示一个空的 `meta.Object` 字面量。只要需要在表达式中创建独立的语句块或引入内层词法作用域，请使用 `do { ... }`。

块中最后一个不带末尾分号 `;` 的表达式作为整个块的值；如果最后一条语句以 `;` 结尾（或没有尾部表达式），块的值为 `()`。

```flurry
fn clamped_area(width: u32, height: u32, max_area: u32) -> u32 {
    let scaled = do {
        let raw = width * height;
        if raw > max_area { max_area } else { raw }
    }
    scaled
}
```

注意 `let scaled = do { ... }` 以 `}` 结尾，因此后面不写分号。

## 使用 `.as(T)` 进行显式类型转换

Flurry 不会在定宽数值类型之间做隐式加宽或截断。需要使用后缀运算符 `.as(T)` 显式转换，它能够与方法调用和字段访问自然地从左到右串联：

```flurry
fn combine_bytes(high: u8, low: u8) -> u32 {
    (high.as(u32) << 8u32) + low.as(u32)
}

fn ratio(hits: u32, total: u32) -> f64 {
    return 0.0 while total == 0u32;
    hits.as(f64) / total.as(f64)
}

-- 编译期错误：u8 不会隐式加宽为 u32
-- fn bad_widen(b: u8) -> u32 { b }
```

后缀 `.as(T)` 还用于 `newtype` 的包装与解包（第 02 章）以及显式 trait 消歧（第 06 章与第 16 章）。

## 本章要点

- 单行注释用 `--`，可嵌套块注释用 `{- ... -}`；不使用 `//`。
- 以 `}` 结尾的语句与声明一律省略 `;`，其余语句保留 `;`。
- `let` 禁止重新绑定变量名（不禁止经由指针修改内部存储）；`var` 允许重新赋值；`const` 定义编译期常量。
- 二元 `+ - * / % < >` 及带后缀运算符（`+%`、`+|`、`<<`、`++`）两侧必须留空格；布尔运算使用 `and`、`or`、`not`。
- 独立表达式块用 `do { ... }`，显式类型转换用 `.as(T)`。

---

**目录：** [教程首页](README.md) · **下一章：** [02. 结构体、枚举、元组与类型别名](02-structs-enums-and-tuples.md)

**权威参考：** [语法规范](../docs/grammar/index.md) · [词法结构](../docs/basics/lexical.md) · [字面量](../docs/basics/literals.md) · [运算符](../docs/basics/operators.md) · [原始类型](../docs/basics/primitives.md) · [绑定与赋值](../docs/resource-management/bindings.md)
