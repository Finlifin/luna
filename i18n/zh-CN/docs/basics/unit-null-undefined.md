# 单元、null 与其它构造表达式

**语言：** [English](../../../../docs/basics/unit-null-undefined.md) · 简体中文

`()`、`null`、`_` 与 `undefined` 在日常检索中常与字面量并列出现，但在 Flurry 的语法与类型系统中，它们并非普通字面量，而是各自承担特定语义角色的**构造表达式**或**语法占位记号**。真正属于字面量分类的数值、字符、字符串、布尔与符号规则见 [字面量](./literals.md)。

## 概览对比

| 记号 | 分类 | 类型或角色 | 常见用途 |
|------|------|------------|----------|
| `()` | 单元构造表达式 | 唯一类型 `void` | 无返回值函数的显式结果、空分支值、丢弃结果后的占位 |
| `null` | 空可选构造表达式 | 由上下文确定的 `?T` | 构造无载荷的可选值，或在模式匹配中匹配缺失分支 |
| `_` | 通配符标点 | 非值表达式（位置语义） | 模式中忽略值或字段、绑定中丢弃值、类型或参数位置的占位 |
| `undefined` | 未定义占位表达式 | 受限上下文中的未初始化占位 | 显式声明尚未初始化的内存槽位或未定义占位（受安全规则约束） |

---

## `()`（单元值）

`()` 是单元类型 `void` 的唯一合法值，详见 [基本数据类型](./primitives.md#void)。它在运行时通常占据零字节存储（zero-sized type, ZST），不产生额外的寄存器或内存搬运开销。

当函数签名的返回类型为 `void`（或省略 `-> void`）时，函数体可通过隐式末尾分号或显式写 `()` 完成返回：

```flurry
fn ignore_result() {
    do_side_effect();
    ();
}

-- 等价于：
fn ignore_result_implicit() {
    do_side_effect();
}
```

在泛型代码中，`void` 与 `()` 允许“不返回有意义数据”的实例化路径与其他返回类型统一处理，无需针对空返回编写特化分支：

```flurry
fn run_with_log(action: fn() -> T) -> T where T {
    let result = action();
    result
}

fn demo() {
    -- T 实例化为 void，result 的值为 ()
    let unit_val: void = run_with_log(ignore_result);
}
```

在模式位置，`()` 表示匹配单元值的 unit 模式，与单元素元组 `(p,)` 及分组括号 `(p)` 严格区分，详见 [模式匹配：模式优先级与括号](../control-flow/pattern-matching/index.md#模式优先级与括号)。

---

## `null`（空可选值）

Flurry 不在标准库中定义 `Option` 枚举，而是由语言原生提供可选类型 `?T`（见 [可选类型](../type/qualified-types/optional-type.md)）。`null` 是构造 `?T` 缺失分支的专用关键字表达式。

```flurry
let maybe: ?i32 = null;

fn find_first_positive(a: i32, b: i32) -> ?i32 {
    if a > 0 {
        a
    } else if b > 0 {
        b
    } else {
        null
    }
}
```

### 上下文类型要求与边界

- **`null` 本身不携带具体载荷类型 `T`**：它的完整类型 `?T` 必须由期望类型上下文（如变量类型标注、函数返回类型、参数签名或同一 `if` / `match` 的兄弟分支）确定。
- **无法推断 `T` 时为静态错误**：单独写 `let x = null;` 且后续没有任何约束决定 `T` 时，编译器会报告类型无法推断。
- **非可选类型拒绝 `null`**：`null` 不能赋给普通非可选类型或裸指针 `*T`（需要可空指针时应显式写 `?*T`，编译器可通过 niche 优化将其表示为与裸指针同宽的空值零表示）。

```flurry
-- 合法：上下文确定为 ?i32
let ok_opt: ?i32 = null;

-- 静态错误：i32 不是可选类型 ?T
-- let bad_int: i32 = null;

-- 静态错误：无法确定 ?T 中的元素类型 T
-- let ambiguous = null;
```

与 `?` 后缀传播运算符、以及模式中的 `pat?` / `null` 分支的完整交互规则，见 [可选类型](../type/qualified-types/optional-type.md) 与 [模式匹配](../control-flow/pattern-matching/index.md)。

---

## `_`（通配符）

单独的 `_` 是语言保留的通配符标点（不是标识符，也不能像普通变量名那样被读取；以 `_` 开头的普通名字如 `_unused` 则是合法标识符）。其具体语义由所在语法位置决定：

1. **模式位置**：匹配任意值但不建立变量绑定。在 `let _ = expr;` 或多臂 `match` 的兜底分支 `_ => ...` 中使用。注意 `let _ = expr;` 会立即丢弃结果（或按临时值边界执行清理，见 [临时值与丢弃](../resource-management/temporaries.md)），不会像具名绑定 `let _x = expr;` 那样延长值到整个块末尾。
2. **位向量与元组解构**：在 `(first, _)` 或 `0b(_: u1) 11111111 ...` 中显式忽略无需绑定的位置或位段。
3. **非值表达式**：`_` 不能出现在普通右值读取位置（例如 `let x = _ + 1;` 为语法/语义错误）。

```flurry
fn discard_second(pair: Tuple<i32, str>) -> i32 {
    let (first, _) = pair;
    first
}
```

更多模式中的通配与析构责任规则见 [模式匹配](../control-flow/pattern-matching/index.md)。

---

## `undefined`（未初始化 / 未定义占位）

`undefined` 表示未初始化存储或未定义值的显式占位表达式，常用于底层缓冲区预留、延迟初始化或低级系统接口。

- **安全与初始化边界**：读取未经有效初始化的 `undefined` 值属于未定义行为。在 `safe` 代码中，编译器通过初始化与移动分析（见 [移动与初始化](../resource-management/moves-and-initialization.md)）严格限制 `undefined` 的使用位置与读取时机；涉及绕过静态初始化证明的场景必须受 `unsafe` 边界（见 [安全等级](../program-verification/safety.md)）约束并由调用方承担不变量责任。
- **不赋予默认值**：`undefined` 不会将内存清零，也不调用任何默认构造函数；需要确定初值时应显式构造或使用相应类型的初始化接口。

---

## 语法产生式

```text
unit_expr        -> ()
null_construct   -> null
undefined_expr   -> undefined
wildcard         -> _
```

以上四条产生式在解析阶段独立成节点，不经过 `literal` 路径，也不支持字面量后缀协议（如 `LiteralInto`）。例如 `nullu32` 只会被词法分析器切分为普通标识符 `nullu32`，而 `()foo` 为语法错误。
