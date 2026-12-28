# 26. 前端宏与全栈可编程选型指南

**语言：** [English](../../../tutorial/26-frontend-macros-and-metaprogramming-map.md) · 简体中文

在日常 Flurry 开发中，语义层的 `comptime`、结构反射、`derive fn` 与 CMTT 已经能够以完整类型检查、零语法层负担的方式覆盖绝大多数元编程需求。在此之上，Flurry 的全栈可编程设计将可编程能力一直延伸到了**前端语法层**，通过两级宏体系——**模板宏**与**构造宏**——来承接真正需要新表面语法、嵌入式 DSL 或词法分析前原始文本块的场景。

本章依次介绍这两级前端宏，并在第四部分结尾给出一张覆盖 Flurry 全部元编程工具的工程选型对照表。

## 第一级：文件局部模板宏（`define` / `$id`）

模板宏在 AST 解析之前执行轻量级、文件局部的**词法 token 替换**。它不需要额外的宏脚本，在单个文件内严格遵循“先定义后使用”的源码顺序，并且每个调用点都以 `$` 显式标记，使词法展开一目了然。

三种捕获形式足以覆盖常见的局部样板代码：

| 形式 | 定义语法 | 调用语法 | 捕获槽位 |
|---|---|---|---|
| **固定 token 数** | `define name N { ... }` | `$name t0 ... t(N-1)` | `$0`..`$(N-1)` 各精确捕获 1 个 token |
| **重复分组** | `define name N ... { ... }` | `$name g0 ... gk $` | 按每组 `N` 个 token 持续捕获，直至终止符 `$` |
| **具名多 token** | `define name(p0, p1) { ... }` | `$name(seq0, seq1)` | `$p0`、`$p1` 各自捕获括号平衡的多 token 序列 |

```flurry
-- 1. 固定计数（2 个 token）：标识符 + 字面量。
define const_fn 2 {
    fn $0() -> i32 {
        $1
    }
}

$const_fn status_ok 200
$const_fn status_missing 404

-- 2. 重复分组（每组 2 个 token，以 `$` 结尾）。
define error_codes 2 ... {
    const $0: u16 = $1;
}

$error_codes ERR_EOF 1u16 ERR_BAD_MAGIC 2u16 ERR_CRC 3u16 $

-- 3. 具名参数：捕获任意多 token 表达式。
define log_expr(expr) {
    println("value = {}", $expr);
}

test template_macro_demo {
    $log_expr(status_ok() + 1)
}
```

使用模板宏时需牢记两条边界：

- **不保证单次求值：** 在替换体中两次写出 `$expr` 会原样复制两份 token，导致该表达式在运行时执行两次。若需要单次求值与定义点类型检查，应使用 `fn`、`inline fn` 或 `quote fn`。
- **完整下游检查：** 重新注入源码流的 token 仍会经过 Flurry 的语法解析器、名称解析器、类型检查器与阶段检查器——模板宏绝不绕过任何语义规则。

## 第二级：构造宏（`@define_macro1`、`@define_macro2`、`^macro3`、`^macro4`）

构造宏是在解析之前编译执行的 `comptime` Flurry 程序，存放在依赖包或当前包的 `scripts/` 目录中，并在源文件内通过 `@use path;` 显式导入（独立于普通 `use`，以便解析器在语义解析之前就获知当前生效的宏）。

每个构造宏都返回 `meta.ast.TokenBuffer`，通常借助准引用 token 字面量 `{{ ... }}` 与 `$expr` 插值拼装。Flurry 提供**四种明确的输入粒度**，让宏可以在最契合的抽象层级接收输入：

| 模式 | 定义形式 | 调用形式 | 传递给处理器的输入 |
|---|---|---|---|
| **模式 1：Flurry AST** | `@define_macro1 { fn(...) -> TokenBuffer { ... } }` | `@path(...)` | 带类型的 Flurry AST 节点（`FlurryExpr`、`FlurryPattern` 等） |
| **模式 2：PEG 语法** | `@define_macro2 { Entry -> ...; fn(...) -> TokenBuffer { ... } }` | `@path { ... }` | 按 `Entry` PEG 规则解析出的结构化语法树 |
| **模式 3：原始 Token** | 标注 `^attrs.macros.macro3` 的 `comptime fn(TokenBuffer) -> TokenBuffer` | `@path { ... }` | 词法分析后的 `TokenBuffer` |
| **模式 4：原始源文本** | 标注 `^attrs.macros.macro4` 的 `comptime fn(str) -> TokenBuffer` | `@path { ... }` | 未经词法分析的原始源码 `str` |

### 模式 1：带类型的 Flurry AST 输入（`@define_macro1`）

在模式 1 中，处理器参数的类型直接告诉解析器每个实参应采用哪条 Flurry 语法规则解析，因此编辑器也能在 `@macro(...)` 内部提供准确的语法高亮与诊断：

```flurry
-- 位于 `scripts/` 或宏依赖包中：
@use meta.macros.*;

const alternatives = @define_macro1 {
    fn(...patterns: Repetition<meta.ast.FlurryPattern>) -> TokenBuffer {
        let combined = patterns.fold({{ (not _) }}, |acc, pat| {
            {{ $acc or $pat }}
        });
        {{ $combined => }}
    }
}
```

```flurry
-- 位于使用方源文件中：
@use my_macros.alternatives;

fn accept_reply(reply: str) -> bool {
    reply match {
        @alternatives("yes", "y", "YES") true,
        _ => false,
    }
}
```

### 模式 2：基于 PEG 规则解析嵌入式 DSL（`@define_macro2`）

模式 2 允许声明解析表达式文法（PEG）规则——将顺序连接（`~`）、确定性有序选择（`|`）、零或多次重复（`*`）以及可选匹配（`?`）与内置 Flurry 语法规则（`FlurryIdent`、`FlurryExpr`、`FlurryPattern`、`FlurryExtendedStatement`）自由组合：

```flurry
-- 位于 `scripts/` 或宏依赖包中：
@use meta.macros.*;
use meta.ast.*;

const route_codes = @define_macro2 {
    Entry -> Route*;
    Route -> FlurryIdent ~ "=>" ~ FlurryExpr ~ ";"?;

    fn(routes: Repetition<Route>) -> TokenBuffer {
        routes.fold({{ }}, |acc, r| {
            let name = r.field_0;
            let code = r.field_2;
            {{ $acc const $name = $code; }}
        })
    }
}
```

```flurry
-- 位于使用方源文件中：
@use my_macros.route_codes;

@route_codes {
    HEALTH => 200u16;
    NOT_FOUND => 404u16;
    INTERNAL => 500u16
}
```

### 模式 3 与模式 4：原始 Token（`^macro3`）与原始源文本（`^macro4`）

当需要直接操作 token 流而不受固定语法约束时，为 `comptime fn(TokenBuffer) -> TokenBuffer` 标注 `^attrs.macros.macro3`：

```flurry
-- 位于 `scripts/` 或宏依赖包中：
use attrs.macros.macro3;
use meta.ast.TokenBuffer;

^macro3
comptime fn passthrough(tokens: TokenBuffer) -> TokenBuffer {
    tokens
}
```

当需要在 **Flurry 词法分析器运行之前**直接拿到原始字符——例如内嵌 SQL、着色器，或包含未转义 `$`、`@`、`^` 与反斜杠的文本——为 `comptime fn(str) -> TokenBuffer` 标注 `^attrs.macros.macro4`。Flurry 内置的原始字符串宏便直接基于模式 4 实现：

```flurry
const RAW_CONFIG = @builtin.str.raw {
    host = 127.0.0.1
    symbols = $ @ ^ \n
}

-- 去掉 `{` 后的首行空行、剥离公共前导缩进，
-- 并保留相对缩进与末尾换行符。
const SQL_QUERY = @builtin.str.raw_aligned {
    SELECT id, name
      FROM users
     WHERE active = 1;
}
```

与模板宏一样，模式 1–4 返回的每个 `TokenBuffer` 都会重新进入语法解析与完整语义检查。返回类型错误的 token 绝不可能绕过 Flurry 的类型、阶段、纯度或资源检查；调用定界符不匹配或漏写 `@use` 导入也会被立即诊断：

```flurry
-- 编译期错误：模式 1（`@define_macro1`）使用圆括号 `@path(...)`，而非花括号。
-- @alternatives { "yes", "y" }

-- 编译期错误：普通 `use` 不会填充前端宏命名空间；
-- 构造宏必须通过 `@use` 导入。
-- use my_macros.alternatives;
```

## 选择合适的元编程工具

Flurry 的全栈可编程设计把每种机制摆在“语义检查强度”与“语法自由度”光谱上的明确位置。工程实践中，应优先选用能解决问题的**最高检查层级**：

| 要解决的问题 | 推荐工具 | 操作对象 | 使用前是否受检？ | 说明 |
|---|---|---|---|---|
| 参数化数据结构、trait 约束、静态分支、循环/元组展开 | 泛型（`where`）+ `inline if` / `inline when` / `inline for` | 类型与值 | 是（完整定义点检查） | 绝大多数参数化运行时代码的默认选择 |
| 预计算常量、构建模式/目标切换、类型级逻辑、布局查询 | `comptime fn`、`const`、`build.*`、`Type.*`、`meta.*` | 编译期值与 `Type` | 是（统一类型与阶段检查） | 零语法仪式开销；无指针值引用 `self` |
| 由字段、变体或属性驱动的自动 trait 实现 | `^attrs.*` + 结构反射 + `derive fn` | 类型结构与元数据 | 是（生成的 `impl` 经完整一致性与类型检查） | 同时适用于标准 trait 与开放二层协议 trait |
| 组合开放运行时代码片段、DSL 到代码编译器、零调用帧辅助函数 | CMTT（`< Γ \|- T >`、`'(...)`、`~<...>`、`quote fn`） | 带上下文的运行时类型化代码 | 是（拼接前检查上下文、卫生性、错误、效应与 `unsafe`） | 严格两阶段；单洞循环可组装任意有限程序 |
| 单文件内短小重复的声明样板 | 模板宏（`define` / `$id`） | 原始 token 切片 | 仅展开后检查 | 文件局部、先定义后使用；注意重复求值风险 |
| 可复用语法扩展、自定义匹配分支语法、嵌入式 DSL | 构造宏（`@define_macro1` / `@define_macro2`） | 类型化 Flurry AST / PEG 语法树 | 处理器前检查输入文法；展开后检查输出 | 经由 `@use` 跨模块复用；具备精确 IDE 与诊断定位 |
| 自定义 token 变换或原样外语/原始文本块 | 构造宏（`^macro3` / `^macro4`） | `TokenBuffer` / 原始 `str` | 展开后检查输出 | 适用于输入不遵循 Flurry 标准语法或词法规则的场景 |

## 核心要点

- 语义层的 `comptime`、结构反射、`derive fn` 与 CMTT 覆盖了 Flurry 的绝大多数日常元编程；前端宏则在表面语法本身需要可编程时补齐最后一层。
- 模板宏（`define` / `$id`）以固定计数、重复分组与具名多 token 三种形式提供零仪式感的文件局部 token 替换。
- 构造宏（`@use` + `@define_macro1`、`@define_macro2`、`^macro3`、`^macro4`）在 AST、PEG 语法、`TokenBuffer` 或原始源文本之上运行编译后的 `comptime` 处理器，并通过 `{{ ... }}` 与 `$expr` 输出 `TokenBuffer`。
- 无论哪一级宏生成了 token，所有展开结果都必须完整通过 Flurry 的语法解析、名称解析、类型检查、阶段检查与资源分析。

---

**导航：** [← 25. 带上下文类型的阶段化代码构造（CMTT）](25-typed-code-construction-with-cmtt.md) · [教程目录](README.md) · [27. 代数效应与处理器 →](27-algebraic-effects-and-handlers.md)

**权威参考：** [模板宏](../docs/macro/template-macro.md) · [构造宏](../docs/macro/construction-macro.md) · [编译时计算](../docs/comptime/index.md) · [CMTT：带上下文的代码生成](../docs/cmtt/index.md)
