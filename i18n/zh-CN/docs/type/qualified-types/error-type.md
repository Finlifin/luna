# 错误模态类型

**语言：** [English](../../../../../docs/type/qualified-types/error-type.md) · 简体中文

## Intro

**错误模态类型（Error Modal Type，`!E T`）**描述一次计算要么交付类型为 `T` 的正常成功值，要么交付错误行 `E` 中列出的某一种错误分支。其中，**错误行 `E`** 精确列出所有可能出现的错误类型身份，**成功主体 `T`** 说明计算正常完成时产出的结果类型（详见[提案 0017 §2](../../proposal/0017-modal-types.md)）。

与传统的隐式异常机制不同，错误模态将所有可预期的错误分支直接编码进函数的静态类型签名中：编译器可以在编译期静态检查每一个错误分支是否已被妥善处理或显式向上传播，同时避免隐式控制流跳转与隐藏的栈展开开销。

在处理错误的过程中，程序可以消去部分错误分支、转换错误载荷或引入新的错误分支，但必须始终保留所有**未处理错误**的准确身份与原始载荷，不能静默丢失或混淆错误类型。

> **命名与声明规范**：Flurry 没有标准库 `Result` 枚举，错误模态类型是原生语言类型构造。错误类型统一使用 `enum` 声明，类型名采用 `PascalCase` 且以 `Err` 结尾（如 `LimitErr`、`IoErr`、`AllocErr`），其变体采用 `PascalCase`（如 `TooLarge`、`OutOfMemory`）。

## 语法

以下是错误限定类型、错误处理器、`catch` 分支与错误传播后缀的核心语法产生式：

~~~text
error_type -> !expr expr
error_handle -> expr! { error_arm* }
error_arm -> case_arm | catch_arm
catch_arm -> catch pattern => (block | statement)
propagate_error -> expr!
~~~

各语法构造的简要说明：

| 语法形式 | 含义与作用 |
|---|---|
| `!Err T` / `![Err1, Err2] T` | 错误限定类型：携带单个错误或错误行 `[Err1, Err2]` 以及成功类型 `T` |
| `error expr` | 构造并交付一个错误分支值（沿用全局错误构造语法） |
| `expr!` | 后缀错误传播：成功时取出 `T`，失败时将错误向上嵌入并从当前函数返回 |
| `expr! { error_arm* }` | 错误消去处理器：对错误分支执行模式匹配、恢复或 `catch` 拦截 |
| `catch pattern => ...` | 错误路径专用 `catch` 臂（支持前置与后置），接收完整的错误限定值 |

> **内部记号说明**：编译器规格中使用的 `Error(E, A)` 仅表示“错误行 `E` 与成功主体 `A`”的内部逻辑记号，不是公开的源码类型工厂。

## 正式定义

### 1. 唯一标签错误行与空行消去

与支持多层嵌套的 scoped effect 行不同，错误行具有**集合式唯一标签语义**：

- **标签身份**：错误行中的每一个标签都是一个完整的错误类型实例（含泛型实参，如 `ParseErr<u8>` 与 `ParseErr<u16>` 为不同标签）。
- **同类模态自动合并**：连续叠加同类错误模态（例如 `!E1 !E2 T`）会将其合并为同一层错误行（标签取并集）；重复出现相同身份的错误标签**不会**形成新的嵌套处理层。
- **空错误模态消去**：当错误行为空（`![] T`）时，错误模态直接消去，等价于普通无错误类型 `T`。这也是默认分配器零 `AllocErr` 范式的类型基础（当编译期条件错误行求值为 `[]` 时，`![] T` 直接化简为 `T`）。

### 2. 成功注入与错误嵌入的严格区分

在类型检查中，两种看似“都可以被 `!E T` 接受”的构造路径对应完全不同的语义操作，不能混为一谈：

| 操作名称 | 源类型 -> 目标类型 | 语义要求与证明义务 |
|---|---|---|
| 成功注入（Success Injection） | `T -> !E T` | 将普通成功值包装进目标错误限定类型的成功分支 |
| 错误嵌入（Error Embedding） | `!E_src T -> !E_dst T` | 需通过 `RowSubset(error, E_src, E_dst)` 证明源错误行中的每一个错误标签都能在目标错误行中表示，并在降码时保持错误身份与载荷完整无损 |

即使在源码表层两者都能直接出现在期望 `!E T` 的返回或表达式位置，编译器也必须分别记录并验证各自的注入或嵌入证据。

### 3. 输入余行与输出行的独立性

当一个错误处理器 `expr! { ... }` 消去输入中的某个错误标签（例如 `LimitErr`）时：

- **输入余行（Input Remainder Row）**：从输入错误行中移除已被完整处理的标签后得到的剩余错误行，不再包含该标签；
- **输出行（Output Row）**：由输入余行与各处理分支自身可能新产生的错误行共同决定。

因此，**输入余行与输出行不能强制要求相同**：即使处理器把输入的 `LimitErr` 全部消去，只要某个处理分支内部在重试或转换过程中再次调用了可能返回 `LimitErr` 的函数，输出类型就可以合法地再次包含 `LimitErr`。

### 4. 前置与后置 `catch` 臂

错误消去块 `expr! { ... }` 除普通错误载荷 `case_arm` 之外，还支持**前置 `catch`** 与**后置 `catch`**：

- 两者都**仅在错误路径**上执行（成功路径直接跳过整个错误块）；
- 与匹配单个错误载荷的普通 `case_arm` 不同，`catch` 臂取得的是**完整的错误模态值**；
- 当同时存在普通 `case_arm` 与后置 `catch` 时，普通 `case_arm` 正常执行完成后会继续进入后置 `catch` 路径，并由后置 `catch` 交付最终结果（显式退出截断余下步骤）。

关于前置／后置 `catch` 的完整执行顺序、重试模式与嵌套规则，见[错误处理完整规范](../../algebraic-effect-and-delimited-continuation/error-handling.md)。

### 5. 与代数效应的清晰边界

- **无续延恢复能力**：错误分支仅表达计算终止并交付错误值，**不附带**任何用于恢复失败点之后剩余计算的 continuation（续延）。
- **效应不转化为错误标签**：如果在错误处理分支（`case_arm` 或 `catch_arm`）内部触发了代数效应（如日志记录 `log(...)#`），该效应请求在当前函数的允许**效应行**中检查，不会变成错误行的标签。

## 常见示例

### 示例 1：带载荷的错误构造、传播（`!`）与显式匹配

下面定义一个表示“数量超限”的错误枚举 `LimitErr`，保留被拒绝的具体数值作为载荷。函数 `checked_count` 构造成功或错误结果，`doubled_count` 使用后缀 `!` 传播错误，`show_count` 通过 `match` 分别处理成功与错误分支：

~~~flurry
enum LimitErr {
    TooLarge(u32),
}

fn checked_count(count: u32) -> ![LimitErr] u32 {
    if count <= 8 {
        count
    } else {
        error LimitErr.TooLarge(count)
    }
}

fn doubled_count(count: u32) -> ![LimitErr] u32 {
    let accepted = checked_count(count)!;
    accepted * 2
}

fn show_count(count: u32) {
    doubled_count(count) match {
        value! => println("doubled: {}", value),
        error .TooLarge(rejected) => println("rejected: {}", rejected),
    }
}

test {
    show_count(3);
    show_count(9);
}
~~~

运行测试输出：

~~~text
doubled: 6
rejected: 9
~~~

在 `doubled_count` 中，后缀 `!` 对 `checked_count(count)` 执行传播：

- 当输入为 `3` 时，取得成功值 `3`，继续执行 `accepted * 2` 并经成功注入交付 `6`；
- 当输入为 `9` 时，立即短路返回 `error LimitErr.TooLarge(9)`，后续乘法不会执行。

### 示例 2：错误消去为无错值，以及处理后重新引入同种错误

借助 `expr! { ... }` 错误处理器，既可以把错误彻底消去并返回普通值 `u32`，也可以在分支中进行降级重试并再次返回 `![LimitErr] u32`：

~~~flurry
fn count_or_zero(count: u32) -> u32 {
    checked_count(count)! {
        .TooLarge(_) => 0,
    }
}

fn retry_with_smaller_count(count: u32) -> ![LimitErr] u32 {
    checked_count(count)! {
        .TooLarge(rejected) => checked_count(rejected / 2),
    }
}

test {
    println("fallback: {}", count_or_zero(9));

    retry_with_smaller_count(20) match {
        value! => println("accepted: {}", value),
        error .TooLarge(rejected) => println("still rejected: {}", rejected),
    }
}
~~~

运行测试输出：

~~~text
fallback: 0
still rejected: 10
~~~

对比两个函数可以清楚看到输入余行与输出行的独立性：

- `count_or_zero` 消去了 `LimitErr` 且分支返回普通 `u32`，输出行化简为空行 `![] u32`，即 `u32`；
- `retry_with_smaller_count` 同样消去了输入中的 `LimitErr`（输入余行为空），但处理分支调用 `checked_count(rejected / 2)` 又可能产生新的 `LimitErr`，因此输出类型依然为 `![LimitErr] u32`。

同时注意匹配语法的分工：在 `expr! { ... }` 的普通 `case_arm` 中直接匹配错误载荷模式（如 `.TooLarge(rejected)`）；而在通用 `match` 中则必须显式区分成功模式（`value!`）与错误模式（`error .TooLarge(rejected)`）。

### 示例 3：多错误合并、错误嵌入与未处理错误拒绝例

当函数调用多个可能产生不同错误类型的子操作时，错误行通过唯一标签合并容纳所有错误；而若两个子操作都可能产生同一种错误，错误行自动去重而不形成两层嵌套：

~~~flurry
enum DecodeErr {
    Truncated,
}

fn decode_and_check(raw: u32) -> ![DecodeErr, LimitErr] u32 {
    if raw == 0 {
        return error DecodeErr.Truncated;
    }
    -- checked_count 返回 ![LimitErr] u32，经错误嵌入融入 ![DecodeErr, LimitErr] u32
    checked_count(raw)!
}

fn handle_decode_only(raw: u32) -> ![LimitErr] u32 {
    decode_and_check(raw)! {
        DecodeErr.Truncated => 1,
    }
}
~~~

在 `handle_decode_only` 中：
- 处理器消去了 `DecodeErr`，输入余行保留未处理的 `LimitErr`；
- 处理分支返回普通 `u32`（经成功注入交付），因此最终输出类型为 `![LimitErr] u32`，未处理的 `LimitErr` 及其载荷原封不动地保留给上游调用方。

相反，以下两段代码均会被静态拒绝：

~~~flurry
-- 拒绝 1：checked_count(count) 的类型为 ![LimitErr] u32，不能直接与 u32 相加
fn ignore_error_bad(count: u32) -> u32 {
    checked_count(count) + 1
}

-- 拒绝 2：当前函数返回类型不含 LimitErr，无法使用后缀 ! 向外传播
fn propagate_without_row_bad(count: u32) -> u32 {
    let accepted = checked_count(count)!;
    accepted + 1
}
~~~

## 与 Rust / Zig / C / C++ 的关键差异

| 语言 | 错误表达机制 | 与 Flurry 错误限定类型的关键差异 |
|---|---|---|
| Rust | 标准库泛型枚举 `Result<T, E>` 与 `?` 运算符 | Rust 的 `Result` 是普通和类型，多错误组合通常需自定义包装枚举或 `From` 转换；Flurry 原生提供唯一标签错误行与自动去重合并（参考 [Rust Result](https://doc.rust-lang.org/std/result/)） |
| Zig | 内建 error set 与 `E!T` error union | Zig 的 error tag 本身不携带独立载荷；Flurry 的每个错误标签都是完整错误类型实例，可直接携带任意结构化载荷 |
| C | 返回错误码（`int` / `errno`）加输出指针参数 | 缺乏静态类型边界保护，载荷通常需由调用双方另行约定 |
| C++ | 异常机制（`throw` / `try` / `catch`） | C++ 异常属于动态栈展开控制流且不强制在函数签名中静态列举错误集合；Flurry 错误行不引入异常栈展开，也不附带可恢复续延（参考 [C++ exceptions](https://eel.is/c++draft/except)） |

## 运行时实现设计引导

1. **判别表示与嵌入重编码**：错误限定类型的物理表示方案负责明确区分“成功值”与“具体哪一种错误标签及其载荷”。当发生从较窄错误行 `!E_src T` 到较宽错误行 `!E_dst T` 的错误嵌入时，后端允许重编码内部的错误判别索引（tag index），但必须严格保证**不丢失错误类型身份**且**不改变错误载荷的内存解释**。
2. **三路控制流完备覆盖**：任何一次错误处理（`expr! { ... }`）在控制流降码时都有且仅有三种输入来源：
   - **成功路径**：直接跳过错误块交付成功主体；
   - **被处理错误路径**：按顺序匹配对应 `case_arm`（并在配置了前置／后置 `catch` 时执行对应钩子），将结果交付至输出类型；
   - **未处理错误路径**：将不属于目标处理集合的错误分支完整保留并按输出错误行编码嵌入向外返回。
   后端必须分别验证三条路径的值转换与目标表示，禁止让未处理错误落入未定义行为或不可达陷阱。

## 编译器实现引导

检查并降码错误限定类型与错误处理器时，编译器按以下六步流水线执行：

1. **规范化唯一错误行**：去除重复的同身份错误标签；对所有严格行扩展操作生成并证明 `lacks`（缺失）约束（参见[行类型](../rows.md)）；
2. **区分并验证注入／嵌入证据**：分别检查成功注入 `T -> !E T` 或错误行包含 `RowSubset(error, E_src, E_dst)` 所需的全部证明证据；
3. **拆分目标标签与输入余行**：在检查 `expr! { ... }` 时，先从输入错误行中准确拆分出处理器覆盖的目标错误标签，得到不含这些标签的输入余行；
4. **独立检查输出行与各分支结果**：结合输入余行与全部 `case_arm`、`catch_arm` 的返回类型独立推导并验证输出类型，允许输出行再次包含已在输入端消去的标签；
5. **保留部分覆盖的向外返回路径**：若处理器对某个错误枚举仅覆盖了部分变体载荷（未穷尽），必须为未覆盖载荷保留向外的错误传播路径，且该错误标签保留在输出错误行中；
6. **交付载荷映射与控制流计划**：将验证通过的标签重编码表、载荷移动／清理计划与三路控制流结构一并交付给 IIR 与代码生成。

**两条实现边界提醒**：
- 错误行包含关系（`RowSubset(error, R, S)`）只是错误行本身的语义关系，**不等同于**整个类型系统的通用子类型规则（例如不能自动推出容器 `Vec<!R T>` 是 `Vec<!S T>` 的子类型）；
- 对于带有开放尾部的泛型错误行（含行变量），判断包含或互斥时必须拥有显式证据，不能仅仅因为当前静态列出的那几个具体标签满足条件就跳过尾部约束直接放行。
