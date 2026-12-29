# 语法风格

**语言：** [English](../../../../docs/grammar/index.md) · 简体中文

Flurry 的表面语法在整体形态上亲近现代系统语言，但在路径投影、后缀链式操作、前缀类型限定、视图操作符以及中缀空白规则上做出了针对性的统一设计。本章系统解释这些语法选择背后的工程动机与边界约定；完整的底层产生式草稿见 [grammar/syntax](../../../../docs/grammar/syntax)。

## 本章要点

- 路径、模块成员与类型方法如何统一为点号投影
- 为什么值级表达式偏后缀、类型表达式偏前缀，以及限定前缀的结合边界
- take view（`'`）、目标内建调用（`'intrinsic`）、安全边界声明与封装语法
- 注释、属性前缀、`multi` 列表、分隔符与 `}` 分号省略规则
- 上下文外层边界、separated op 中缀空白、逻辑关键字与位运算入口
- 推荐的标识符命名规范与工程风格索引（详见 [代码风格与高性能工程总览](../style/index.md)）

---

## 路径与类型

Flurry 统一使用点号 `.` 作为**投影（projection）**语法：`a.b.c` 表示在 `a.b` 上投影取得 `c`。无论是包路径、模块路径、结构体字段、枚举变体、trait 关联项还是方法调用，一律使用 `.` 分隔，不使用 `::`。

在 Flurry 中，**类型本身是一等编译期表达式**，因此类型位置与值位置共享同一套投影与调用语法。若要调用 `Type` 类型自身（而非某个具体值或实例）上的方法，为避免与值级成员投影混淆，直接以 `Type` 作为接收者调用：

```flurry
const USIZE_BYTES: usize = Type.size_of(usize);
```

这种统一带来两项直接收益：

1. 不需要为“类型级路径”与“值级路径”维护两套符号（`.` 与 `::`），依赖类型与泛型表达式在语法上自然流畅。
2. 词法解析不必依赖名称大小写或符号表预查找即可完成路径切分。

---

## 表达式：偏后缀

在值级表达式一侧，Flurry 强烈倾向**后缀（postfix）**形态。后缀操作按从左到右的数据流阅读顺序自然串联，避免层层嵌套的前缀括号，也使格式化工具、自动补全与静态分析更易处理。

| 语义操作 | 后缀写法 | 说明 |
|----------|----------|------|
| 取地址 | `some_val.ref` | 取得指向 `some_val` 的指针 `*T` |
| 解引用 | `some_val.*` | 读取或定位指针所指的值 |
| option / error / effect 的传播与消除 | `expr?`、`expr!`、`expr#` 等 | 后缀控制流与结果解包运算符 |
| 模式匹配 | `expr match { ... }` | 后缀多臂匹配，便于直接衔接在链式求值之后 |
| 类型转换 / 协议视角 | `some_val.as(usize)` | `as` 为关键字，调用形态类似方法 |
| 借用动态接口 | `some_val.ref.dyn(TraitExpr)` | `dyn` 为关键字，构造动态分发接口值 |

`as` 与 `dyn` 虽然是语言关键字，但在表达式后缀位置采用类似方法调用的语法形式，使类型转换与动态接口构造可以直接融入点号链中：

```flurry
let kind = age match {
    ..= 18 => "child",
    ..= 60 => "adult",
    _ => "elder",
}

let raw_index = ptr.*.as(usize);
```

### Take View（`expr ' id`）

系统编程与形式化规约经常需要从同一个值切换出不同的“观察视角”（例如读取其编译期类型、查看底层的位向量表示、提取枚举变体名、在后置条件中引用调用前的旧值等）。为每一种视角都增设独立关键字会导致词法膨胀并挤占用户标识符。

受 Ada 属性语法启发，Flurry 提供专门的 **take view** 运算符：`expr ' id`（形式上由成员投影 `.` 演化为单引号 `'`，因此无需引入 `type` 关键字）：

```flurry
const SomeType: Type = some_val'type;
let bits = value'bitvec;
let name: str = status'tag_name;
```

Flurry 已定义并持续扩展多种 view kind，涵盖类型反射、位表示、迭代视图与形式化规约：

| 类别 | 常见 view kind | 典型用途 |
|------|----------------|----------|
| 类型与标签 | `'type`、`'tag_name` | 取得表达式类型；取得 `Symbol` 或 `enum` 的名称字符串 |
| 位与结构视图 | `'bitvec`、`tuple_enumerate`、`multi_deref` | 按位向量视角观察值；带索引元组遍历；多层解引用视角 |
| 内部可变与可达 | `cell`、`refcell`、`reach` | 内部可变单元视图与可达性集合查询 |
| 规约与验证 | `old`、`call_outcomes`、`drop_outcomes`、`call_view`、`unfold`、`fold` | 在前置/后置条件、不变量与分离逻辑规格中表达状态前后对比与谓词展开 |

### 目标操作（`'intrinsic`）

异构流水线或底层目标特定的内建操作使用 `expr'intrinsic(argument*)` 形式调用。紧接在此调用之后的 `.as(T)` 用于直接指定该 intrinsic 操作的输出类型；省略 `.as(T)` 时按 `void` 处理。

需要注意的是，这里的 `.as(T)` 是操作输出类型声明的一部分，**并非**先让 intrinsic 产出 `void` 再将其转换为 `T`。完整写法、参数开放规则与目标校验见 [Intrinsic 与输出类型](../pipeline-projection/intrinsics.md)。

---

## 类型表达式：偏前缀

与值级表达式相反，类型表达式一侧倾向**前缀（prefix）**组合。前缀记法在嵌套读取时由外向内直接呈现外层限定壳（效应、错误、可选、闭包、指针等），同时与类型推断及模式匹配的对偶结构天然对应。

此外，由于 Flurry 的依赖类型与泛型参数足以表达定长数组、动态切片与静态形状张量，语言**不设立** `[T; N]` 或 `&[T]` 这类专用内建容器语法。

| 前缀写法 | 类型含义 |
|----------|----------|
| `?T` | 可选类型（optional type，独立逐层存在性） |
| `!Errors T` | 错误模态类型（error modal type） |
| `#Effects T` | 效应模态类型（effect modal type） |
| `dyn TraitExpr` | 动态接口 / trait 对象类型 |
| `%c T` | 闭包模态类型（closure modal type） |
| `*T` | 指针类型（pointer type） |
| `&reachability_set T` | 可达性模态类型（reachability modal type） |

### 模态前缀的嵌套与结合边界

模态前缀可以按从外到内的层次自由组合（见 [提案 0017](../proposal/0017-modal-types.md)），并严格遵守以下语法结合规则：

1. **多层模态组合**：例如 `#Effects !Errors T` 清晰保存“外层效应模态 + 内层错误模态结果”的两层结构，解析器**不会**把 `!` 错误解析为作用在 `Effects` 表达式上的后缀运算符。
2. **上下文歧义消解**：若模态前缀参数本身（例如效应行或错误行表达式）包含可能与下一层前缀冲突的运算，应使用括号显式划定参数范围。
3. **外层语法边界不可越界**：模态类型始终服从所在构造的语法定界符：lambda 参数列表的闭合 `|`、CMTT 上下文代码类型 `< Γ |- T >` 中的 `|-` 与闭合 `>` 都不属于内部类型表达式的一部分。
4. **函数箭头吸收与命题边界**：模态主体会包含函数结果箭头 `->`，但**不会**吸收外层的相等比较（`==`）、trait 约束（`:-`）或布尔命题连接符：
   - `#Effects fn() -> T == Other` 解析为 `(#Effects fn() -> T) == Other`（比较整个效应模态函数类型与 `Other`）；
   - `#Effects T :- TraitExpr` 解析为 `(#Effects T) :- TraitExpr`（对整个效应模态类型施加 trait 约束）；
   - `!`、`&`、`%` 等其他模态前缀遵循完全相同的结合边界；需要缩小组合范围时使用括号（例如 `#Effects (fn() -> T)` 或内层模态）。

```flurry
-- 外层效应 + 内层错误 + 可选载荷
typealias FetchResult = #Io !NetErr ?Bytes;

-- 限定类型整体参与 trait 约束与类型等式
fn verify_signature()
where
    requires #Io fn() -> i32 == #Io fn() -> i32,
    requires #Io i32 :- Any,
{}
```

### 安全边界与封装的显式表面语法

Flurry 要求所有跨越安全边界、破坏默认封装或影响全局一致性的声明在表面语法上保持显式可见：

- **不安全协议与负实现**：需要由实现者承担安全不变量的接口声明为 `unsafe trait`，对应实现写作 `unsafe impl`；显式声明类型不满足某项能力（如 `Send` / `Sync`、`Allocator`、`StackPool` 等协议）使用负实现 `impl not C for T`（见 [接口声明与契约](../traits/declarations.md) 与 [包归属与实现一致性](../traits/coherence.md)）；特化体系中禁止下游继续覆盖的项标注 `final`。
- **全局静态存储**：`static id: T = init` 默认不可变，并要求 `T :- Sync` 以保证跨线程共享安全；可变裸全局存储必须显式写作 `static var id: T (= init)?`，且对其读写访问均须置于 `unsafe` 边界之内（见 [变量绑定](../resource-management/bindings.md)）。
- **透明与不透明 `newtype`**：`newtype Name = Underlying` 的底层表示默认仅在当前模块内私有可见；若需要对外公开底层表示的透明转换能力，必须显式声明为 `newtype Name = pub Underlying`（见 [newtype 与 typealias](../type/user-defined-types/newtype-and-typealias.md)）。
- **不安全代码片段类型**：在 CMTT 代码引用中，若 `quote` 内部包含 `unsafe { ... }` 操作，其代码类型会携带 `unsafe` 能力前缀 `unsafe < Ψ |- R >`，强制要求在最终 splice 接入点具备 `unsafe` 上下文（见 [上下文与替换](../cmtt/contexts-and-substitution.md)）。

---

## 注释

Flurry 提供两种注释形式（词法细则见 [词法结构：注释](../basics/lexical.md#注释)）：

- **单行注释**：`-- ...`，从 `--` 持续到行尾。
- **块注释**：`{- ... -}`，可跨多行且支持任意层级的嵌套。

---

## 分隔符、属性与配置项

### `multi` 列表与递归属性前缀

在语法定义中以 `multi` 规则解析的元素列表允许在每个独立元素之前递归附加一个或多个属性前缀（`^attr_expr`）。这些属性修饰紧随其后的该列表元素，列表自身的分隔符规则仍完全由元素本身决定。该机制严格限定在声明与结构元素列表位置，不会把原始 token 列表或任意内部操作数位置改成属性入口。具体解析边界与 HIR 表示见 [源码准备、解析与 HIR](../compilation/syntax-and-hir.md)。

### Property、Configuration 与官方属性的分工

Flurry 对三种看似相近的元数据/键值写法划定了严格正交的语义边界：

| 语法形态 | 名称 | 语义目标与使用位置 |
|----------|------|--------------------|
| `id: expr` | **Property** | 对象构造、结构体字面量或扩展调用中的命名项 |
| `.id expr` | **Configuration** | 定义作用域内部，用于为所属定义编码**用户自定义元数据属性**（例如 `.my_tag true`） |
| `^attrs.*` | **官方属性前缀** | 全部官方编译器属性（如 `^attrs.packed.byte`、`^attrs.layout.base_type(u8)`、`^attrs.abi(.c)`），不再使用 `.id expr` |

三者的完整求值时机、读取接口与官方键登记表见 [属性系统](../comptime/attribute.md) 与 [官方属性键集中规范](../comptime/official-attribute-keys.md)。

### 逗号与分号分隔约定

在 [`grammar/syntax`](../../../../docs/grammar/syntax) 中，形如 `foo*` 的重复产生式为保持可读性而**省略了显式分隔符**。实际编写 Flurry 源码时遵循统一的分隔符判定规则：

- **一般项列表**（结构体字段、函数参数、`match` / `when` 分支臂、元组与数组元素等）：项与项之间使用**逗号 `,`**（允许尾随逗号）。
- **语句列表**（表达式语句、`let` / `var` 绑定、`return`、块内定义等）：句与句之间使用**分号 `;`**。

关键原则是：**分隔符由该项自身的产生式类别决定，而不是由外层容器“碰巧是 struct 还是代码块”决定**。例如在一个 `struct` 定义体内部：字段定义之间用逗号 `,` 分隔；而其中出现的语句或以语句计的方法/定义项之间则遵循语句分号规则。

### `}` 结尾省略分号规则

若某条语句或以语句计的项，其最后一个 token 已经是闭合花括号 `}`，**其后本应出现的分号省略不写**（不要写成 `};`）：

```flurry
struct Foo {
    man: Man,
    pub fn foo() {}               -- 末尾为 '}'，不写分号
}

fn classify(age: u32) -> str {
    let kind = age match {
        ..= 18 => "child",
        ..= 60 => "adult",
        _ => "elder",
    }                             -- 整个 let 绑定以 '}' 结束，省略分号
    kind
}
```

上例中 `pub fn foo() {}` 与 `let kind = age match { ... }` 均以 `}` 结尾，因此后面不再补写 `;`；而不以 `}` 结尾的普通语句（如 `start();`、`let x = 1;`）之间仍必须使用 `;` 分隔。

---

## 上下文与范围

表达式与模式的解析范围不仅受运算符优先级控制，还受**外层控制流构造边界**的约束：

- 在 `if cond { ... }`、`while cond { ... }` 等构造中，紧随条件之后的块花括号 `{ ... }` 属于控制流主体，**不能**被当前条件表达式吞并成后缀记录构造或后缀扩展应用。
- 这一外层花括号边界同样通过 `matches` 表达式向右侧模式传递，确保 `if x matches Foo { ... }` 中的 `{ ... }` 不会错误吃掉外层 `if` 块（或通过 `do` 与括号显式区分）。
- 当条件内部确实需要书写带花括号的构造或扩展应用时，使用圆括号 `( ... )` 即可为内部表达式划出独立且不受外层边界限制的范围。

外层构造边界与词法层的运算符空白规则正交处理，完整规范与示例见 [表达式与模式的外层边界](../compilation/syntax-and-hir.md#表达式与模式的外层边界)。

---

## 中缀运算符与空白

`<`、`>`、`+`、`-`、`*`、`/`、`%` 这 7 个基础二元运算符（及其后缀变体）是否被切分为**空白分隔中缀运算符（separated op）**，完全由两侧是否紧邻空白决定：

- **作中缀**：首字符之前与末后缀字符之后均必须是空白（空格、制表符、换行等）；首字符之后可附带 `0` 到 `4` 个来自 `<>-+/*%^&!#.|` 的后缀字符，例如 `a - b`、`a < b`、`a +% b`、`a +| b`、`a +. b`、`a ++ b`、`a << 2u32`、`a >>> 1u32`。
- **不作中缀**：只要至少一侧紧贴非空白字符，即不构成 separated op，例如 `Vec<Vec<usize>>`、`-23`、`*self`。
- **例外与正交项**：`--`（行注释）与 `->`（返回箭头）始终优先于 separated op；`<=`、`>=`、普通复合赋值 `+=` / `-=` / `*=` / `/=` / `%=` 以及范围 `..` / `..=` 各自按独立产生式处理；语言不再提供 `+%=` 等回绕复合赋值系列。

这一规则在词法阶段彻底消除了泛型尖括号、一元负号、指针解引用与各类算术/移位/自定义后缀算符之间的歧义。完整词法边界、优先级表与 trait 协议映射见 [运算符与后缀协议](../basics/operators.md)。

---

## 谓词与位运算

### 逻辑谓词关键字

Flurry 中的布尔逻辑组合不使用 `&&`、`||`、`!`，而是统一使用可读性更强的关键字 `and`、`or`、`not`（从而将 `!` 专门留给错误限定类型与错误传播后缀）：

```flurry
let should_retry = not ready or (a and b);
```

### 位运算入口

由于 `&`（可达性前缀）、`|`（并集类型 / lambda 参数定界）、`^`（属性前缀）等符号在语言中另有核心用途，Flurry 不提供独立的按位与/或/异或/取反标点符号。位级操作通过以下三类清晰入口提供：

1. **移位与循环移位**：标准移位 `<<`、`>>` 与循环移位 `<<<`、`>>>` 通过 `<` / `>` 后缀算符协议提供（详见 [运算符与后缀协议](../basics/operators.md)）。
2. **`BitVec` 逐位逻辑与代数合成**：`and`、`or`、`not` 在 `BitVec<W>` 上分别表示逐位与、逐位或、逐位非；需要注意 `BitVec` 上的二元 `and` 与 `or` **总是对两侧各求值一次**，不沿用 `bool` 的短路求值语义。更丰富的切片、拼接（`++`）、掩码与回写操作见 [BitVec 代数与程序合成](../program-synthesis/bitvec-algebra.md)，由编译器直接生成并优化紧凑位操作。
3. **标量整数位函数**：需要对定宽整数直接执行按位与、或、异或时，调用内置 `math` 模块中的泛型包装函数，如 `math.bit_and`、`math.bit_or`、`math.bit_xor`。

```flurry
use builtin.math;

fn mask_low_nibble(value: u32) -> u32 {
    math.bit_and(value, 0x0Fu32)
}
```

---

## 命名规范

一致的命名风格使调用者在阅读代码时无需频繁跳转定义即可区分值、类型、错误与常量。Flurry 确立如下标准命名约定：

| 语法与语义类别 | 命名风格 | 示例 |
|----------------|----------|------|
| 函数、变量、模块、包、宏、普通枚举变体、非类型参数、handler、effect、自定义 `case`、predicate、lemma、axiom、invariant、outcome | `snake_case` | `parse_header`、`socket_fd`、`ready` |
| 常量、全局变量 | `SCREAMING_SNAKE_CASE` | `MAX_PACKET_SIZE`、`DEFAULT_TIMEOUT` |
| 类型名、trait 名 | `PascalCase` | `StructDefinition`、`Allocator` |
| 错误类型名 | `PascalCase`，以 `Err` 结尾 | `IoErr`、`AllocErr`、`Utf8Err` |
| 错误枚举变体 | `PascalCase` | `OutOfMemory`、`InvalidLayout`、`WriteZero` |

### 完整单词原则

当标识符由一个或两个单词构成时，建议写出完整单词而不随意截断缩写；已经在系统编程领域高度约定俗成、接近独立词语的形式可以保留（例如 `vec`、`str`、`id`、`io`）。

- 推荐：`StructDefinition`、`field_count`、`buffer_len`
- 避免：`StructDef`、`fld_cnt`、`buf_l`

---

## 表达式与类型结合边界速查

为便于在复杂声明、高阶函数与泛型约束中迅速确认解析范围，下表汇总了 Flurry 中几组最关键的表面语法结合边界：

| 源码片段 | 实际解析结构 | 背后规则 |
|----------|--------------|----------|
| `a.b.c` | `((a.b).c)` | 统一左结合点投影，值与类型路径同形 |
| `some_val.ref.dyn(Show)` | `((some_val.ref).dyn(Show))` | 后缀链式从左到右结合 |
| `x'intrinsic(a).as(u32)` | `intrinsic` 输出直接声明为 `u32` | 紧接 `'intrinsic(...)` 的 `.as(T)` 直接指定输出类型，不经过 `void` 转换 |
| `#Io !NetErr ?Bytes` | `#Io (!NetErr (?Bytes))` | 前缀类型限定从外向内嵌套，`!` 不被误判为 `Io` 上的后缀操作 |
| `#Io fn() -> T == Other` | `(#Io fn() -> T) == Other` | 限定主体吸收 `->`，但不吸收外层比较 `==` |
| `#Io T :- Show` | `(#Io T) :- Show` | 限定主体不吸收外层 trait 约束 `:-` |
| `if a matches Foo { ... }` | 外层 `{ ... }` 保留为 `if` 块边界 | 条件外层花括号边界经 `matches` 传递，复杂内层记录须加括号 |
| `a == b << 1u32` | `a == (b << 1u32)` | 非空后缀 `<...` 优先级 `55`，高于比较 `40` |
| `a + 1 << 2u32` | `(a + 1) << 2u32` | 非空后缀 `<...` 优先级 `55`，低于加减 `60` |
| `Vec<Vec<usize>>` | 嵌套泛型尖括号 | `>>` 紧贴标识符不构成 separated op |

### 典型误写与修正对照

```flurry
-- 1. 错误：使用双冒号路径或 extern 修饰符
-- use std::prelude::*;
-- extern fn c_puts(s: *u8) -> i32;

-- 正确：点号投影与类型化 ABI 属性
use std.prelude.*;
^attrs.abi(.c)
fn c_puts(s: *u8) -> i32;

-- 2. 错误：使用 && / || / ! 组合布尔表达式，或在 '}' 后添加分号
-- if !ready || (a && b) { run(); };

-- 正确：关键字逻辑运算符与 '}' 省略分号
if not ready or (a and b) {
    run();
}

-- 3. 错误：用旧的 .id expr 书写官方编译器属性
-- struct Packet { .packed_byte true, a: u8, b: u32 }

-- 正确：官方属性统一使用 ^attrs.* 前缀，.id expr 仅用于用户自定义元数据
^attrs.packed.byte
struct Packet {
    .user_schema_v1 true,
    a: u8,
    b: u32,
}
```

---

## 常见声明与构造骨架速览

下表汇总 Flurry 最常用的顶层与块级声明表面骨架，帮助读者快速对照本章所述的前缀/后缀风格、分隔符与属性位置：

| 构造类别 | 典型表面骨架 | 详细规范入口 |
|----------|--------------|--------------|
| 结构体 | `^attrs.* pub? struct Name where ... { field: T, ... }` | [struct](../type/user-defined-types/structs.md) |
| 枚举 | `^attrs.* pub? enum Name where ... { unit_var, tuple_var(T), rec_var { a: T }, }` | [enum](../type/user-defined-types/enums.md) |
| 联合体 | `pub? union Name { a: u32, b: f32, }` | [union](../type/user-defined-types/unions.md) |
| 新类型 / 别名 | `pub? newtype Name = pub? Underlying;` / `pub? typealias Name = TypeExpr;` | [newtype / typealias](../type/user-defined-types/newtype-and-typealias.md) |
| 函数 | `^attrs.* pub? (pure\|comptime\|unsafe\|verified\|inline)* fn name(params) -> Ret where ... { ... }` | [函数与闭包](../functions/index.md) |
| Trait 与 Impl | `pub? unsafe? trait Name where ... { ... }` / `unsafe? impl Trait for T where ... { ... }` | [Trait 与 implementation](../traits/index.md) |
| 负实现 | `impl not Trait for T where ... {}` | [包归属与实现一致性](../traits/coherence.md) |
| 自定义模式视图 | `pub? case name(*self, ...) -> ?Tuple<...> where ... { ... }` | [模式匹配](../control-flow/pattern-matching/index.md) |
| 全局静态存储 | `pub? static NAME: T = init;` / `static var NAME: T = init;` | [变量绑定](../resource-management/bindings.md) |
| 代数效应 | `pub? effect op(args) -> Ret;` / `pub? effect enum Name { ... }` | [代数效应总览](../algebraic-effect-and-delimited-continuation/index.md) |
| 模块与导入 | `pub? mod name { ... }` / `pub? use pkg.path.{a, b as c};` | [代码组织](../code-organization/index.md) |
| 测试块 | `test { ... }` / `test name { ... }` | [函数模板与测试模板](../functions/templates.md) |

注意：上表中所有以 `}` 结束的声明体均无需也不应在其后补写分号 `;`；而以类型表达式或初始化表达式结束的声明（如 `typealias`、`newtype`、`static`、`use`）则以分号 `;` 终止。

---

## 代码风格与工程模式

惯用代码风格（`! { ... }` 与 `.use(handler)`、守卫返回与压平嵌套、`?T` / `!E T` 组合子、`do { ... }` 与 `{}` 的区分、直接点调用去除冗余 `.as(Trait)`）、高性能 SOTA 优化模式，以及位置参数 vs 子句参数等 API 与模块组织准则，已独立整理在专门章节中：

- [代码风格与高性能工程总览](../style/index.md)
- [惯用代码风格](../style/idiomatic-code.md)
- [高性能与 SOTA 优化模式](../style/performance-patterns.md)
- [API 设计与模块组织](../style/api-and-modules.md)
