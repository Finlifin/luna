# 控制流

**语言：** [English](../../../../docs/control-flow/index.md) · 简体中文

控制流规定了 Flurry 程序在条件分支、多路判别、数据解构、循环迭代以及提前退出时的求值次序与控制转移契约。Flurry 的控制流设计遵循三个一以贯之的原则：

1. **分支为表达式，循环为语句**：`if`、`when`、`match` 与 `if ... is ... do` 均可直接求值为结果并参与绑定或返回；`for` 与 `while`（含 `while ... is ... do`）作为语句组织迭代，不通过带值 `break` 混淆控制出口与数据流。
2. **模式匹配是一等控制结构**：模式不仅用于多臂 `match`，还无缝嵌入 `if ... is ... do`、`while ... is ... do`、`let` / `var` 声明（含发散 `else` 分支）以及位向量分段解析，并由静态穷尽性分析与资源协议统一守护。
3. **跨阶段与跨效应的清晰边界**：普通控制流运行在当前阶段；涉及编译期分支裁切、静态展开或类型细化的场景使用 `inline if` / `inline when` / `inline for`；涉及可恢复非局部控制转移与错误处理时，则交由代数效应与错误行处理。

## 章节导航

| 文档 | 核心主题 |
|------|----------|
| [基本控制流](./basic.md) | `if` / `else`、`when`、`for` / `while`、循环标签、`return` / `break` / `continue` 与 `while` 语句守卫、`never` 出口分析、以及 `Iterator` / `IntoIterator` 推送式迭代协议 |
| [模式匹配](./pattern-matching/index.md) | 模式语法与优先级、穷尽性与反例见证、`let` / `var` 可反驳解构、`or` / `and ... is` / `as` / 守卫的资源与所有权规则、`?` / `!` / `error` 对偶模式、自定义 `case` 与 `ListPatternView` 等视图协议 |
| [位向量模式](./pattern-matching/bitvec.md) | `0b` / `0o` / `0x` 进制分段匹配、`<expr>` 编译期段与 `(pattern : expr)` 定宽绑定、base type 对齐与跨元素 DST 布局、以及守卫中的位区覆盖分析 |

## 相关控制机制

除本章涵盖的核心运行期控制流外，以下专题文档定义了与其协同工作的互补机制：

- **编译期与静态展开控制流**：`inline if`、`inline when`、`inline for`、`inline if ... is do` 的分支裁切、依赖类型细化与循环展开规则见 [Comptime 块与 inline 控制流](../comptime/inlining-comptime-code.md)。
- **错误传播与 `catch` 恢复**：错误限定类型 `!E T` 的 `?` / `!` 后缀传播、`catch` 前后处理与重试循环见 [错误与 catch](../algebraic-effect-and-delimited-continuation/error-handling.md)。
- **代数效应与限定 continuation**：`resume`、处理器嵌套、尾恢复以及异步结构化退出见 [代数效应总览](../algebraic-effect-and-delimited-continuation/index.md)。
- **资源清理与提前退出**：`return` / `break` / `continue` 路径上的局部对象与聚合残余逆序析构规则见 [自动清理](../resource-management/drop-elaboration.md)。

## 快速一览

下面的示例展示了 Flurry 中分支表达式、守卫式提前退出与模式匹配的惯用组合方式：

```flurry
enum Command {
    noop,
    step(i32),
    halt,
}

fn run_until_halt(commands: Slice<Command>, limit: i32) -> i32 {
    var total = 0;
    for cmd in commands {
        let delta = cmd match {
            .noop => 0,
            .step(n) => n,
            .halt => break,
        }
        total += delta;
        return limit while total >= limit;
    }
    total
}
```

上例体现了多项核心约定：

- 后缀 `match` 作为表达式直接产出一个 `i32`（`break` 分支类型为 `never`，可与 `i32` 统一），且因末尾为 `}` 而省略分号。
- 条件提前返回写作 `return limit while total >= limit;`，以 `while` 引出语句守卫，避免与前缀 `if` 表达式产生语法歧义。
- `for cmd in commands` 经由 `Iterator` / `IntoIterator` 推送式协议运行，`break` 精确终止生产者并按资源契约完成清理。
