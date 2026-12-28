# 构造宏

**语言：** [English](../../../../docs/macro/construction-macro.md) · 简体中文

## Intro

在 Flurry 的元编程架构中，**宏系统承担前端可编程性层（frontend programmability layer）的职责**，与语义层编译期计算（`comptime` / 反射）、上下文模态代码生成（[CMTT](../cmtt/index.md)）以及后端流水线投影（[pipeline-projection](../pipeline-projection/index.md)）各司其职、互为补充：

- 当开发者需要在词法或语法解析阶段引入自定义表面语法、领域特定语言（DSL）、声明脚手架或跨语法位置的代码构造时，使用前端宏（[模板宏](./template-macro.md)与本章的**构造宏**）；
- 当代码已经进入类型检查与语义阶段，需要按类型信息、布局、trait 或受检代码片段做类型安全的程序生成时，使用语义 `comptime`、反射与 CMTT。

构造宏（construction macro）的设计核心在于解决“输入粒度”的工程权衡：如果只提供原始字符串输入，常规语法扩展就不得不一遍遍重写词法与语法解析器，难以保证语法安全与 IDE 支持；如果强制所有宏只能接收固定 AST 节点，又会束缚自定义 DSL、配置块或原始文本嵌入的表达力。因此，Flurry 构造宏统一提供**四种递进的输入粒度**——Flurry AST 节点、自定义 PEG 语法、裸 `TokenBuffer` 与原始源码文本——由宏作者按实际需求自由选择，并统一输出结构化的 `TokenBuffer` 接回调用位置。

## 语法

以下是构造宏的导入、调用、定义以及 token 序列构造形式；宏处理函数体中的普通 Flurry 代码沿用[全局语法](../../../../docs/grammar/syntax)：

```text
macro_import -> @use path
ast_macro_call -> @path(argument*)
block_macro_call -> @path { macro_input }
token_buffer -> {{ token_part* }}
token_part -> token
    | $expr
ast_macro_definition -> @define_macro1 { mapping_definition }
peg_macro_definition -> @define_macro2 { peg_rule* mapping_definition }
```

各语法成分的精确说明：
- `mapping_definition` 是由 `@define_macro1` 或 `@define_macro2` 消费的宏处理函数签名与函数体；
- `peg_rule` 使用 `@define_macro2` 约定的 PEG 规则文法；
- 二者仅在各自的定义宏块内有效，**不是**在全局普通函数语法中新增匿名函数声明形式。

四种构造宏输入方式的定义入口、调用形态与输入输出契约汇总如下（裸 token 与原始文本宏的官方属性包装为 `^attrs.macros.macro3`、`^attrs.macros.macro4`，经 `use attrs.macros.*;` 导入后可简写为 `^macro3`、`^macro4`，详见[官方属性键集中规范](../comptime/official-attribute-keys.md)）：

| 级别与输入方式 | 定义入口 | 调用形态 | 处理函数收到的输入类型 | 共同输出类型 |
| --- | --- | --- | --- | --- |
| 1. Flurry AST | `@define_macro1 { ... }` | `@path(arg1, arg2, ...)` | 按处理函数签名声明的 Flurry 语法节点（如 `meta.ast.FlurryPattern`、`Repetition<...>`） | `TokenBuffer` |
| 2. PEG 语法 | `@define_macro2 { ... }` | `@path { ... }` | 按块内声明的 `Entry` PEG 规则解析得到的结构化结果 | `TokenBuffer` |
| 3. 裸 token | `^attrs.macros.macro3`（或 `^macro3`）修饰 `comptime fn` | `@path { ... }` | 已经过 Flurry 词法分析的 `TokenBuffer` | `TokenBuffer` |
| 4. 原始文本 | `^attrs.macros.macro4`（或 `^macro4`）修饰 `comptime fn` | `@path { ... }` | 未经 Flurry 词法处理的原始源码字符 `str` | `TokenBuffer` |

`@use path;` 等宏导入语句以分号结束；实际宏调用所处的分隔符与周边标点，必须使展开后的 `TokenBuffer` 接回原位后符合所在语法位置的合法结构。

## 正式定义

### 前端可编程性层在 Flurry 四层元编程体系中的定位

在 Flurry 中，构造宏不是临时补丁或历史遗留，而是**前端可编程性层**的核心支柱。四层机制各自覆盖不同编译阶段，彼此清晰分工而不互相替代：

| 元编程层次 | 介入编译阶段 | 核心输入与输出 | 典型工程职责 |
| --- | --- | --- | --- |
| **前端宏层**（[模板宏](./template-macro.md)与本章**构造宏**） | 词法与语法解析阶段 | token / AST / PEG / 原始文本 $\to$ `TokenBuffer` | 表面语法扩展、自定义 DSL、原始文本嵌入、跨语法位置代码构造 |
| **语义 `comptime` 与反射层**（[编译时计算](../comptime/index.md)） | Normalization 与 Instantiation | 类型、`meta.Object`、受检编译期值 $\to$ 类型／特化控制流／常量 | 静态形状推导、泛型特化、`^attrs.*` 元数据校验、trait 派生 |
| **受检代码生成层**（[CMTT](../cmtt/index.md)） | 类型检查与阶段化代码生成 | 上下文模态代码 `<Γ \|- T>` $\to$ 受检拼接代码 `~<...>` | 保证自由变量作用域与类型安全的多阶段程序构造 |
| **流水线投影层**（[pipeline-projection](../pipeline-projection/index.md)） | IIR / 优化与后端代码生成 | 标注投影协议的 IR $\to$ 定制优化 Pass / 目标产物 | GPU/异构内核投影、领域规则包（E-Graph）、定制调度策略 |

### 宏准备阶段与符号可用性

1. **由普通 comptime Flurry 编写**：构造宏的处理逻辑本身就是普通的编译期 Flurry 程序，无需切换到外部脚本语言或脱离主语言工具链。
2. **解析前就绪（Phase Ordering）**：因为构造宏直接接入消费方源文件的语法解析阶段，宏程序必须在消费方源码被解析之前完成编译与准备：
   - 可以来自已构建的**依赖包**；
   - 也可以位于当前包中**先于 `src/` 编译的 `scripts/` 目录**内。
3. **独立的宏命名空间导入（`@use`）**：`@use path;` 用于把宏符号引入当前文件的宏解析环境。普通语言的 `use` 与宏导入 `@use` 分别维护各自的名称引入工作，避免普通值／类型命名空间与前端宏扩展命名空间发生意外串扰。

### 四类输入契约详解

| 输入方式 | 解析时机与规则 | 典型适用场景 |
| --- | --- | --- |
| **Flurry AST（Macro 1）** | 解析器直接读取处理函数签名中的参数类型，按对应 Flurry 语法产生式解析调用实参——例如参数声明为 pattern 节点时，实参直接按模式文法解析，绝不先按表达式解析再猜测含义 | 扩展模式匹配臂、声明包装器、表达式变换等需要完整 Flurry 语法支持和精准 IDE 补全的场景 |
| **PEG 语法（Macro 2）** | 对花括号 `{ ... }` 内的 token 序列应用宏体中定义的 `Entry` 规则。PEG 规则可直接复用 Flurry 内置语法规则（如 `FlurryExtendedStatement`），并使用有序选择 `\|`、序列 `~`、重复 `*`、可选 `?` 等组合子；有序选择严格按列出顺序逐项尝试 | 内嵌轻量 DSL（如 SQL 片段、路由表、状态机描述、结构化测试表） |
| **裸 token（Macro 3）** | 直接将花括号内的 token 序列交付为 `TokenBuffer`，不要求其事先符合任何 Flurry AST 或 PEG 语法 | 自定义语法分析、通用 token 级转换或脚手架生成 |
| **原始文本（Macro 4）** | 在常规 Flurry 词法分析介入**之前**直接捕获花括号内的原始源码文本并作为 `str` 交付；内容完全不必遵守 Flurry 的词法规则（如包含任意未配对标点、特殊符号或非 Flurry 字符） | 原始字符串字面量（`@builtin.str.raw`）、内嵌外部格式（JSON/YAML/正则/汇编片段） |

#### 四种输入粒度的选型决策矩阵

在实际编写构造宏时，建议按照“**能用更结构化的粒度，就不退回更原始的粒度**”的原则选型：

| 你的输入长什么样？ | 推荐级别 | 获得的内置保障 | 需自行处理的职责 |
| --- | --- | --- | --- |
| 合法的 Flurry 表达式、模式、类型或语句参数 | **Macro 1（Flurry AST）** | 解析器直接按签名产生式校验输入，IDE 补全与高亮零配置生效 | 仅需遍历强类型 AST 节点并组装 `TokenBuffer` |
| 自定义语法规则，且内部局部嵌入 Flurry 表达式／语句 | **Macro 2（PEG 语法）** | 声明式 `Entry` 规则自动校验 DSL 结构并复用 Flurry 产生式 | 编写无左递归的有序选择 PEG 规则与映射到 `TokenBuffer` 的代码 |
| 合法的 Flurry 词法 token，但组合方式不属于标准 AST 或 PEG | **Macro 3（裸 `TokenBuffer`）** | 保留完整词法跨度、标识符与括号配对结构 | 自行扫描和校验 token 序列并构造诊断 |
| 包含非法 Flurry 词法字符、原始缩进敏感文本或外部语言片段 | **Macro 4（原始文本 `str`）** | 绕过词法分析完整保留原始字符与空白 | 自行完成字符级解析、转义或文本归一化 |

#### PEG 规则组合子速查（`@define_macro2`）

`@define_macro2` 块内的 `peg_rule` 使用确定性解析表达文法（PEG），核心语义特点如下：

| 记号 | 含义 | 行为与注意事项 |
| --- | --- | --- |
| `A ~ B` | 顺序连接 | 先匹配 `A`，成功后在剩余输入上继续匹配 `B` |
| `A \| B` | **有序选择（ordered choice）** | 先尝试 `A`；仅当 `A` 失败时才回溯尝试 `B`。较长或更具体的前缀规则必须写在前面 |
| `A*` | 零次或多次贪婪重复 | 尽可能多地重复匹配 `A`，产出 `Repetition<...>` |
| `A?` | 可选匹配 | 尝试匹配 `A`；失败时不报错而是产出缺失分支 |
| `Flurry...` | 复用 Flurry 内置产生式 | 直接衔接主语言的表达式、模式、语句或类型规则，无需手写子文法 |

### 输出构造（`TokenBuffer`）与展开后检查

1. **统一输出载体**：所有四类构造宏的处理函数都必须返回 `TokenBuffer`。
2. **准引用构造 `{{ ... }}` 与插值 `$expr`**：
   - `{{ ... }}` 用于构造一段 token 序列；
   - 其中的 `$expr` 按值的类型调用相应的 token 转换协议，将已有的 `TokenBuffer`、AST 节点或其他可转 token 值插入输出序列的对应位置。
3. **展开后完整受检（无特权豁免）**：
   - 返回的 `TokenBuffer` 直接接回调用点对应的语法位置，随后与普通手写代码一样经历完整的语法分析、名称解析、normalization（类型／契约／资源检查）与 instantiation。
   - **关键边界**：构造宏成功返回 `TokenBuffer`，只说明宏处理函数执行完毕，**绝不等于已经证明展开后的代码语法正确、类型正确或资源安全**；任何展开后的非法结构都会被编译器正常拦截并附带宏展开溯源。
4. **严格阶段隔离**：宏处理函数解析输入与拼接 `TokenBuffer` 的全部工作都在**编译期（comptime）**执行；展开代码中的运行时表达式在**目标程序运行期（runtime）**执行。两者的求值时机与副作用绝不能混同。

## 常见示例

### Macro 1：按 Flurry 模式节点读取输入

以下定义写在宏脚本（如 `scripts/` 或宏依赖包）中，处理函数声明接收任意数量的 Flurry 模式节点 `meta.ast.FlurryPattern`：

```flurry
@use meta.macros.*;

const alternatives = @define_macro1 {
    fn(...patterns: Repetition<meta.ast.FlurryPattern>) -> TokenBuffer {
        let combined_pattern = patterns.fold({{ (not _) }}, |acc, pattern_ast| {
            {{ $acc or $pattern_ast }}
        });

        {{ $combined_pattern => }}
    }
}
```

在已通过 `@use` 导入 `alternatives` 的普通源文件中调用：

```flurry
test match_alternatives {
    let answer = "yes";
    if answer is do {
        @alternatives("yes", "Y") println("accepted"),
        _ => println("unknown"),
    }
}
```

`@alternatives("yes", "Y")` 展开后生成 `(((not _) or "yes") or "Y") =>`，紧随其后的分支语句 `println("accepted")` 仍由调用处自然提供。由于签名声明了 `meta.ast.FlurryPattern`，解析器与编辑器在解析调用实参时直接以 Flurry 模式上下文提供语法检查与补全。

### Macro 2：使用 PEG `Entry` 规则限定语句块

```flurry
@use meta.macros.*;
use meta.ast.*;

const statements = @define_macro2 {
    Entry -> FlurryExtendedStatement*;

    fn(body: Repetition<meta.ast.FlurryExtendedStatement>) -> TokenBuffer {
        {{ $body }}
    }
}
```

在已导入 `statements` 的源文件中：

```flurry
test emit_statements {
    @statements {
        println("first");
        println("second");
    }
}
```

该宏先由 PEG `Entry` 规则验证花括号内全部是合法的 `FlurryExtendedStatement`，再将解析结果原样转换为 `TokenBuffer` 输出。相比裸 token 宏，输入中的语法错误在进入处理函数之前就会按 `Entry` 规则被精确捕获。

### Macro 3：原样传递裸 `TokenBuffer`

在宏脚本中通过 `^macro3`（即 `^attrs.macros.macro3`）标注符合裸 token 契约的 `comptime fn`：

```flurry
^macro3
comptime fn passthrough(tokens: TokenBuffer) -> TokenBuffer {
    tokens
}
```

在已导入 `passthrough` 的源文件中：

```flurry
@passthrough {
    const ANSWER: i32 = 42;
}
```

处理函数不把输入解析为语法树，而是直接原样返回 `TokenBuffer`；输出接回顶层声明位置后，再按普通常量声明接受完整的语法与类型检查。

### Macro 4：原始文本输入与内置原始字符串宏

内置原始字符串宏 `@builtin.str.raw` 与 `@builtin.str.raw_aligned` 直观展示了无需先遵守 Flurry 词法规则的原始文本输入能力：

```flurry
const SAMPLE = @builtin.str.raw {
    name = sample
    description = punctuation: $ @ ^
}

const ALIGNED = @builtin.str.raw_aligned {
    line 1: $ @ ^
      line 2 (indented)
};
```

两者的精确文本处理契约如下：
- `@builtin.str.raw`：原样保留花括号内部的原始源码字符，不对其中的 `$`、`@`、`^` 或换行缩进做任何词法转义或裁剪；
- `@builtin.str.raw_aligned`：在进入词法前执行结构化去缩进——跳过开头的首个空白行，计算所有内容行的最长公共水平空白前缀（空格 `' '` 与制表符 `'\t'`）并统一剥离以实现整体左对齐；当闭合 `}` 单独占一行时，去掉该闭合行自身的缩进，同时保留上一行末尾的换行符。因此上例 `ALIGNED` 精确求值为 `"line 1: $ @ ^\n  line 2 (indented)\n"`。

两个宏的展开输出都是合法的 Flurry 字符串字面量 token，自然接入表达式位置，不会改变外围代码的常规语法。

### Macro 2 进阶：有序选择与自定义路由 DSL 示例

下面的示例展示如何用 `@define_macro2` 的 PEG 有序选择与 Flurry 内置产生式组合出一个极简声明式分派表：

```flurry
@use meta.macros.*;
use meta.ast.*;

const dispatch_table = @define_macro2 {
    Entry -> Route*;
    Route -> FlurryLiteral ~ "=>" ~ FlurryExpr ~ ",";

    fn(routes: Repetition<Route>) -> TokenBuffer {
        let arms = routes.fold({{}}, |acc, route| {
            let pat = route.0;
            let body = route.2;
            {{ $acc $pat => $body, }}
        });

        {{ $arms _ => 0, }}
    }
}
```

在已通过 `@use` 导入 `dispatch_table` 的源文件中：

```flurry
fn status_weight(code: i32) -> i32 {
    code match {
        @dispatch_table {
            200 => 1,
            404 => 2,
            500 => 5,
        }
    }
}
```

该例清晰展示了构造宏的两个关键能力：
1. PEG 规则在进入处理函数前就严格验证每条路由遵循 `字面量 => 表达式 ,` 的自定义表面文法；
2. 返回的 `TokenBuffer` 不是一个完整函数或独立表达式，而是直接接回 `match { ... }` 内部的一组匹配臂片段，随后由 Flurry 类型检查器校验所有分支臂都返回 `i32` 且覆盖完备。

### Macro 4 自定义示例：使用 `^macro4` 捕获原始非 Flurry 文本

除内置的 `@builtin.str.raw` 与 `@builtin.str.raw_aligned` 外，用户也可以在宏脚本中使用 `^attrs.macros.macro4`（经导入可写为 `^macro4`）编写自定义的原始文本构造宏：

```flurry
^macro4
comptime fn raw_byte_len(raw: str) -> TokenBuffer {
    let len = raw.byte_len();
    {{ $len }}
}
```

在消费方文件中调用 `@raw_byte_len { key = $$$ ^^^ }` 时，花括号内包含连续 `$` 与 `^` 的原始文本在进入常规 Flurry 词法分析前直接以 `str` 形式交给 `raw_byte_len`，最终展开为一个整数字面量 token 接回表达式位置。

### 明确的拒绝边界

以下四类错误会分别在宏准备、输入解析、执行期与展开后检查四个边界被清晰拦截，绝不会静默降级：

1. **未通过 `@use` 导入就调用宏**：仅写普通 `use pkg.my_macro;` 不会将宏符号引入前端宏解析环境，调用 `@my_macro(...)` 将直接报未解析宏符号错误。
2. **调用分隔符与输入粒度不匹配**：Macro 1（`@define_macro1`）要求圆括号调用 `@path(...)`，Macro 2/3/4 要求花括号调用 `@path { ... }`；混用分隔形式在解析期立即报错。
3. **输入不符合声明粒度契约**：向 `@alternatives(...)` 传入不符合 `FlurryPattern` 文法的片段，或向 `@statements { ... }` 传入违反 `Entry` 规则的 token，会在输入准备阶段直接报错，不调用宏处理函数。
4. **返回非法或类型不兼容的展开代码**：即使宏返回了合法的 `TokenBuffer`（例如把一个 `str` 字面量展开到期望 `u32` 返回值的位置，或在展开结果中引用未定义变量），后续语义检查仍会立即拒绝该展开产物，并同时指向调用点与宏定义来源。

## 与 Rust / Zig / C / C++ 的关键差异

| 对照语言 | 对应机制与区别 |
| --- | --- |
| Rust | 过程宏的基本接口统一接收和产生 `TokenStream`，解析 AST 或 DSL 需由宏库自行实现；Flurry 构造宏在统一输出 `TokenBuffer` 的同时，原生按四种粒度（AST 签名驱动、内置 PEG `Entry`、裸 `TokenBuffer` 与原始文本）接入前端。[Rust 过程宏](https://doc.rust-lang.org/reference/procedural-macros.html) |
| Zig | 语言核心不设独立的源码／语法扩展宏层，代码与类型特化主要通过 `comptime` 完成；Flurry 在保留完整语义 `comptime` 的同时，以构造宏作为前端可编程性层承接调用点源码结构与 DSL 生成。[Zig comptime](https://ziglang.org/documentation/master/#comptime) |
| C | 预处理器宏在词法层做无类型 token 替换，无内置 AST/PEG 宏处理函数，复杂语法生成需依赖外部预编译工具；Flurry 将 comptime 宏处理函数直接集成在解析前的准备阶段。[C 预处理宏](https://gcc.gnu.org/onlinedocs/cpp/Macros.html) |
| C++ | `#define` 执行文本／token 级预处理替换，模板实例化操作语义树但不提供前端 AST/PEG 自定义输入接口；Flurry 构造宏显式返回 `TokenBuffer` 并交回前端完成完整语言检查。[C++ 宏替换](https://eel.is/c++draft/cpp.replace) |

## 运行时实现设计引导

目标程序只运行宏展开后经完整编译得到的最终代码，运行时不包含任何宏输入解析器、`TokenBuffer` 构造器或宏脚本执行器：

1. **消费最终实例化产物**：后端只接收已完成宏展开、语法解析、类型检查与实例化的目标 IR。
2. **完整保留生成代码的运行时语义**：展开后代码中的函数调用、控制流、内存访问与资源清理按普通 Flurry 代码一视同仁处理。
3. **常规语义保持优化**：对展开后的代码施以标准优化；只有被证明保持可观察语义的计算才允许删除、合并或常量折叠。
4. **按实际生成操作计费**：若宏生成了计时、日志记录或堆分配等运行时操作，其时间与空间开销归属于生成后的对应操作本身。

**核心不变量**：宏脚本执行期间发生的编译时副作用，与生成代码执行期间发生的运行时副作用严格归属各自阶段；绝不能因为一段代码由构造宏生成，就把其中的 runtime 操作提前到编译期执行。

## 编译器实现引导

### 构造宏与周边工具链及增量构建的交互

由于构造宏工作在语法解析前端并由普通 comptime Flurry 编写，它与包组织、IDE 支持及增量编译之间存在三项明确的工程契约：

1. **包内 `scripts/` 与依赖包的构建次序**：
   - 在同一个包中，`scripts/` 目录下的宏源码严格先于 `src/` 编译为可执行的编译期宏产物；
   - 来自外部依赖包的宏在依赖包构建阶段完成准备并对外导出宏符号表；
   - 这种显式的阶段先后关系避免了“解析源码需要运行宏、编译宏又循环依赖正在解析的源码”的引导死锁。
2. **IDE 语法高亮、补全与重构的粒度收益**：
   - **Macro 1（AST）**：由于处理函数签名直接声明了每个实参对应的 Flurry 语法节点种类（例如 `meta.ast.FlurryPattern` 或 `meta.ast.FlurryExpr`），语言服务器无需执行宏即可在调用处提供原生的语法高亮、自动补全与跳转；
   - **Macro 2（PEG）**：语言服务器可直接读取 `Entry` 规则集对花括号内的 DSL 文本执行增量语法错误提示；
   - **Macro 3 / Macro 4**：按裸 token 或原始文本区域呈现，仍保持准确的外围配对分隔边界，绝不破坏文件其余部分的语法恢复。
3. **增量缓存与依赖追踪边界**：
   - 宏展开结果对应的增量编译缓存键必须包含：宏定义本身（及其依赖字节码）的哈希、调用处的输入内容、以及宏执行期间访问的所有合法编译期输入依赖；
   - 一旦 `scripts/` 或依赖宏包中的处理函数实现发生变更，所有通过 `@use` 消费该宏的源文件必须自动失效并重新展开。

### 构造宏输出位置灵活性示例：语句片段、模式臂与声明

构造宏之所以统一以 `TokenBuffer` 为输出、并按调用位置原位回填，是因为前端代码生成经常需要跨越多种语法位置：

| 调用位置 | 宏输出示例 | 接回解析后的语法角色 |
| --- | --- | --- |
| 顶层模块作用域 | `{{ const ANSWER: i32 = 42; }}` | 顶层常量／函数／结构体声明 |
| 函数或 `test` 语句块内 | `{{ println("first"); println("second"); }}` | 零条或多条顺序语句 |
| `match` / `if ... is do` 内部 | `{{ "yes" or "Y" => }}` | 模式臂前缀（主体由调用处紧随提供）或完整匹配臂列表 |
| 表达式位置 | `@builtin.str.raw_aligned { ... }` | 字符串字面量或其他任意合法表达式 |

无论展开发生在哪一种语法位置，展开结果均不享有任何语法或类型豁免：若调用位置期望的是表达式而宏输出了顶层 `struct` 声明，解析器在回填位置直接报精确的语法位置不匹配错误。

### `TokenBuffer` 插值类型转换规则

在准引用块 `{{ ... }}` 中使用 `$expr` 插值时，编译器按以下规则将求值后的表达式转换为输出 token：

1. **`TokenBuffer` 值**：直接按原顺序拼接其全部 token，保留原有跨度信息；
2. **Flurry AST 节点（如 `meta.ast.FlurryPattern`、`meta.ast.FlurryExtendedStatement`）**：序列化为等价的受保留跨度 token 序列；
3. **`Repetition<T>` 集合**：按元素先后顺序依次展开并拼接每个元素的 token 表示；
4. **受支持的基本字面量值（如 `Integer`、`bool`、`str`）**：按对应字面量词法形式物化为合法 token；
5. **不受支持或未实现 token 转换协议的类型**：在编译期宏执行或插值检查阶段直接报错，并精确定位到失败的 `$expr` 源表达式。

### 宏准备与前端解析接口

构造宏深度集成在前端解析流程中，编译器按以下六步驱动宏准备与展开：

1. **前置准备与宏环境构建**：在解析消费方源码之前，先编译并准备好依赖包或本包 `scripts/` 中的宏程序，解析消费方文件中的 `@use` 指令并建立当前文件的宏符号表与输入描述符。
2. **调用点识别**：在语法允许宏调用的位置识别 `@path`，记录当前外层解析器所处的语法期望位置（声明位、语句位、表达式位、模式臂位等）。
3. **分隔符与输入分派**：对照宏的输入描述符检查调用分隔形式（`(...)` vs `{ ... }`），按对应输入模式采集并解析宏输入。
4. **编译期执行处理函数**：在 `ComptimeVm` 中执行宏处理函数，严格校验其返回值类型为 `TokenBuffer`。
5. **原位接入解析**：将返回的 `TokenBuffer` 接回原调用位置，继续完成外层语法树的构造。
6. **常规下游语义检查**：对展开并解析完成后的完整 HIR 执行正常的名称解析、normalization、资源检查与 instantiation。

**四类失败边界精确归因**：前端必须将“调用点源码位置”、“宏定义处理函数位置”与“生成 token 片段的虚拟来源”关联保存。以下四类失败必须明确区分并分别报错，绝不能笼统合并为“外围代码缺少标点”：
- 输入违反 AST 签名或 PEG `Entry` 规则；
- 宏处理函数在编译期运行失败、报错或耗尽预算；
- 处理函数返回结果不符合 `TokenBuffer` 契约；
- 展开后的 `TokenBuffer` 在调用位置违反语法或后续类型／资源检查。

### 宏展开四类失败边界诊断对照

| 失败阶段 | 触发条件 | 必备诊断定位信息 | 禁止行为 |
| --- | --- | --- | --- |
| 1. 宏准备与导入 | 依赖脚本未编译、`@use` 目标不存在或不是合法宏 | 指向 `@use` 或 `@path` 与脚本构建日志 | 禁止静默回退到普通值命名空间 |
| 2. 输入粒度解析 | AST 实参不符合签名产生式，或 PEG `Entry` 匹配失败 | 指向调用输入区域内的具体出错 token 与对应参数／规则名 | 禁止把解析失败伪装成外围代码缺少标点 |
| 3. 宏体执行 | 处理函数触发编译期错误、断言失败、返回非 `TokenBuffer` 或耗尽预算 | 指向宏调用点、处理函数内部出错行及预算上下文 | 禁止返回空 `TokenBuffer` 强行继续编译 |
| 4. 展开后检查 | 展开的 token 序列违反外层语法、名称解析、类型或资源规则 | 同时保留展开位置虚拟跨度、原调用点与宏定义跨度 | 禁止因代码来自宏就放宽任何语言检查 |

### 按输入粒度分派算法

```text
prepare_input(mode, source_region, descriptor):
    if mode == AST:
        return parse_flurry_nodes(source_region, descriptor.parameter_rules)
    if mode == PEG:
        tokens = obtain_tokens(source_region)
        return parse_entry(tokens, descriptor.entry_rule)
    if mode == TOKENS:
        return obtain_tokens(source_region)
    if mode == SOURCE:
        return original_source_text(source_region)
```

**关键前置条件**：`source_region` 必须先由外层调用分隔规则（括号／花括号配对边界）准确划定。在 `SOURCE`（原始文本）模式下，前端必须在常规 Flurry 词法分析处理该区域**之前**直接切取原始源码字节切片，**严禁**先做词法分析再从 token 反向拼接出一个丢失原始空白、缩进或字形的替代字符串。

### `TokenBuffer` 插值、复杂度与预算治理

构造宏输出时的插值与回填执行以下五步：

1. 按顺序遍历 `{{ ... }}` 中的固定 token 片段与 `$expr` 插值片段；
2. 对每个 `$expr` 调用其静态类型对应的 token 转换协议；转换失败时精确定位到对应的插值表达式；
3. 按构造顺序拼接输出 `TokenBuffer`，为每个 token 保留原始跨度与宏展开来源链；
4. 将输出作为 token 流片段接回原调用位置继续解析，**绝不假设**每次宏展开输出都必须是一个完整独立的表达式（例如前文的 `@alternatives(...)` 只输出模式与 `=>`，分支体紧随其后）；
5. 将拼接后的完整语法树交付后续语言检查——宏展开本身绝不授予任何类型正确性或绕过安全边界的权限。

**复杂度、缓存与资源预算不变量**：
- 设输入长度为 $N$、处理函数执行成本为 $F$、输出 token 长度为 $E$，总编译成本由四部分共同组成：输入解析成本 + 处理函数成本 $F$ + 输出 `TokenBuffer` 物化成本 $O(E)$ + 展开后源码的解析与检查成本。绝不能因为输出载体是 `TokenBuffer` 就错误断言整个宏展开是 $O(N)$。若 PEG 解析器采用 Packrat 记忆化优化，其记忆表空间开销同样必须纳入空间预算。
- 编译器必须为宏准备依赖图、嵌套宏展开深度以及 `ComptimeVm` 执行设置明确的预算上限与完整溯源链；
- 宏展开缓存必须严格满足输入依赖与纯性契约，绝不能仅凭宏名称或调用处源码字面文本就盲目缓存所有执行结果（例如当宏依赖外部配置或非纯构建元数据时）。

### 同一需求在四种粒度下的横向对比

为帮助开发者直观体会四类构造宏在输入安全、语法自由度与维护成本之间的取舍，假设希望在源码中编写一个编译期日志标签构造器：

| 级别 | 调用写法 | 宏处理函数接收的输入 | 核心优势与适用边界 |
| --- | --- | --- | --- |
| **Macro 1（AST）** | `@tag("net", 3)` | 已按签名解析好的 Flurry 字符串与整数字面量 AST 节点 | 语法错误在调用处即时提示，IDE 自动补全与类型跳转完整生效 |
| **Macro 2（PEG）** | `@tag { net : level=3 }` | 按 `Entry -> Ident ~ ":" ~ "level" ~ "=" ~ Int` 解析的结构化元组 | 可自由定义轻量非 Flurry 表面语法，同时保留声明式文法校验 |
| **Macro 3（裸 token）** | `@tag { net level 3 }` | 经 Flurry 词法器切分好的 `TokenBuffer` | 无需预先编写 PEG 文法，适合处理结构高度动态的 token 序列 |
| **Macro 4（原始文本）** | `@tag { net : $level = ^3 }` | 未经词法切分的原始源码 `str` | 允许包含违反 Flurry 词法规则的任意字符与缩进敏感内容 |

### 宏脚本与消费方包的典型工程目录布局

在标准的 Flurry 包结构中，构造宏的定义与消费遵循单向的阶段顺序：

```text
my_pkg/
├── scripts/
│   └── route_macros.fl    # 1. 先于 src/ 编译：定义 @define_macro1 / @define_macro2 / ^macro3 / ^macro4
└── src/
    └── server.fl          # 2. 解析前通过 @use 导入宏，解析期展开为 TokenBuffer 并接受完整检查
```

当宏位于独立依赖包（如 `dsl_macros`）时，依赖包在主包解析之前完成构建并导出其宏符号表；主包 `src/` 中的任意源文件只需通过 `@use dsl_macros.*;` 即可直接调用。这种单向依赖结构确保前端永远不会在解析某个文件时陷入“需要运行该文件尚未解析完的宏”的循环依赖。

### 构造宏与普通函数／`comptime fn` 的错误定位对比

为了直观理解前端宏为什么要求在 `TokenBuffer` 的每个 token 上保留多层跨度溯源（call site + macro definition + argument span），可以对比三类常见报错场景：

1. **输入参数写错**（如 `@alternatives(1 +)` 中括号不完整或模式非法）：
   - 错误指向消费方调用处实参中的具体 token，而不把开发者带进宏内部实现；
2. **宏体内部逻辑出错**（如宏处理函数在 `ComptimeVm` 中触发断言或预算耗尽）：
   - 错误同时指向宏处理函数出错语句与触发该次展开的消费方调用点；
3. **展开结果类型不兼容**（如 `@dispatch_table { 200 => "bad", }` 在期望返回 `i32` 的 `match` 中展开）：
   - 类型错误同时指出 `"bad"` 源自调用处第 2 行实参，以及它经由 `@dispatch_table` 展开进入 `match` 分支体，确保开发者无需手动打印展开后的中间源码即可直接修正根因。

### 编译器实现核查清单

| 核查项目 | 必须维护的不变量 |
| --- | --- |
| 原始文本零失真（Macro 4） | 必须在常规词法分析前切取原始字节切片，禁止从 token 反向拼接丢失空白与字形的替代文本 |
| 跨度溯源完整 | 输出 `TokenBuffer` 的每个 token 均保留调用点、宏定义与实参跨度，支撑精准报错 |
| 展开后零豁免 | 展开片段接回调用位置后接受与手写代码完全一致的语法、名称、类型与资源检查 |
| 缓存纯性与失效 | 增量缓存须绑定宏字节码哈希、调用输入与合法依赖，禁止仅凭宏名或源码文本盲目缓存 |
| 预算上限保护 | 对宏准备依赖链、嵌套展开深度与 `ComptimeVm` 执行施加显式预算上限，耗尽即报错 |

### 与相关规范的衔接

| 关联规范 | 衔接内容 |
| --- | --- |
| [模板宏](./template-macro.md) | 同一源文件内的轻量词法级 token 替换（`define` / `$name`），无需 `scripts/` 前置准备 |
| [官方属性键集中规范](../comptime/official-attribute-keys.md) | `__flurry_macro_kind` / `__flurry_macro_variadic` / `__flurry_macro_grammar` 键及 `^attrs.macros.*` 包装入口 |
| [编译时计算](../comptime/index.md) | 宏处理函数运行所依赖的 `ComptimeVm` 无指针值引用语义、执行预算与诊断边界 |
| [CMTT](../cmtt/index.md) | 进入类型检查之后的受检上下文模态代码生成，与前端 `TokenBuffer` 构造宏形成清晰分层 |
| [流水线投影](../pipeline-projection/index.md) | 后端 IR 与 Pass DAG 级别的可编程扩展层 |
