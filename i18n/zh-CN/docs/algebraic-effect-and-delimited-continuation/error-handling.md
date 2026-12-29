# 错误结果、传播与 catch

**语言：** [English](../../../../docs/algebraic-effect-and-delimited-continuation/error-handling.md) · 简体中文

## Intro

与请求外部决策并可继续执行的代数效应不同，错误处理面向的是**已经计算完成并交付出来的二态结果**：该结果要么包含预期的成功值，要么携带某个具体的错误载荷。调用方无需保存或恢复失败位置之后的剩余计算，只需要在结果返回点决定是继续向外传播错误，还是在当前位置将错误转换为合法的替代结果。

Flurry 通过原生的错误模态类型（`!E T`、`![E1, E2] T`）、后缀传播运算符 `!` 以及结构化错误消去块 `! { ... }` 统一表达这一流程。当多个错误分支需要共享日志记录、指标上报、资源补偿或统一兜底重试逻辑时，消去块内的**前置与后置 `catch` 分支**允许在具体错误匹配前后清晰组织共同行为，同时严格保持零隐式复制的仿射资源安全。

## 语法

~~~text
error_type -> !expr expr
error_new -> error expr
error_propagation -> expr!
error_elimination -> expr! { error_arm* }
error_arm -> case_arm | catch_arm
catch_arm -> catch pattern => (block | statement)
~~~

语法与命名规范的精确边界如下：

- **错误类型声明与命名约定**：错误类型使用普通 `enum` 声明（例如 `enum InputErr { Missing, }`），不使用虚构的 `error Foo { ... }` 声明语法。按照语言规范，**错误类型名必须采用 `PascalCase` 且以 `Err` 结尾**（如 `InputErr`、`ParseErr`、`RetryErr`、`IoErr`），**错误枚举的变体必须使用 `PascalCase`**（如 `Missing`、`Invalid`、`OutOfMemory`）；普通非错误枚举的变体则沿用 `snake_case`。
- **`catch` 的合法出现位置**：`catch pattern => ...` 仅允许作为 `error_elimination`（即 `expr! { ... }`）内部的 `error_arm` 使用，不能写成独立的后缀 `expr catch { ... }` 或方法调用 `.catch(...)`。
- **普通 `match` 中的错误与成功模式**：在不采用 `! { ... }` 而直接使用普通 `expr match { ... }` 分支时，使用 `error pattern`（如 `error InputErr.Missing`、`error _`）匹配错误分支，使用 `pattern!`（如 `value!`）匹配成功分支。

## 正式定义

### 独立的结果 ABI

错误模态类型 `!E T`（以及多错误行 `![E1, E2] T`）拥有完全独立于代数效应的结果表示与调用约定：

1. **带标签值表示**：错误模态值在数据表示上编码“成功 / 具体错误标签”以及对应的载荷；错误行静态记录该结果可能携带的错误类型集合（行内无重复标签，顺序无关）。
2. **不触及效应与 Continuation**：执行 `error expr` 构造错误值仅仅产生一个带错误标签的普通返回值，不会查找或调用任何 effect handler，也不会捕获失败位置之后的 continuation。
3. **传播与退出清理**：后缀传播表达式 `expr!` 在运行时检查结果标签：
   - 成功路径拆包取出主体值 `T` 并继续执行；
   - 错误路径立即沿当前合法返回边界向外交付该错误（要求当前函数返回类型的错误行能够合法嵌入该错误，即 `EmbedError`），并沿途对当前作用域中尚未消费的活跃局部资源执行标准逆序 `Drop` 清理。

关于错误模态类型的完整数据布局、行合并与剩余错误推导规则，见[错误模态类型](../type/qualified-types/error-type.md)。

### 普通错误消去（`! { ... }`）

在 `expr! { ... }` 中，不带 `catch` 关键字的普通分支（`case_arm`）直接针对剥去外层错误标记后的错误载荷进行模式匹配：

1. **成功路径直通**：若被消去表达式 `expr` 求值为成功，则跳过花括号内的全部错误分支（包括前置和后置 `catch`），直接交付成功值。
2. **错误匹配与结果汇合**：若 `expr` 求值为错误，则按源码书写顺序尝试各个普通分支；命中分支的求值结果成为该错误路径的交付结果，并与成功路径（及其他分支）共同决定整个消去表达式的输出类型。
3. **剩余错误与输出行独立计算**：未被任何普通分支覆盖（且无后置 `catch` 拦截）的错误标签会保留为剩余错误，必须存在合法的外层传播路径（即能嵌入当前函数的返回错误行），否则编译器静态拒绝。尤为重要的是，**输出错误行独立计算**：某个错误处理分支完全可以产生新的错误，甚至重新抛出与被匹配错误同类型的错误——不能因为输入中的某个错误标签出现在某个分支模式里，就无条件从整个表达式的输出错误行中删去该标签。

### 前置与后置 `catch` 的精确规则

为了在多个具体错误分支之前统一观察失败，或在所有具体分支均未命中时提供统一兜底/重试入口，错误消去块支持最多两个 `catch` 分支：

| 位置与形态 | 角色判定 | 绑定值类型 | 触发时机 |
|---|---|---|---|
| 位于全部普通 `case_arm` 之前 | **前置 `catch`**（最多 1 个） | 完整的原始错误模态值（如 `!RetryErr u32`），**而非**剥去标签的裸载荷 | 输入为错误时最先执行；输入成功时不执行 |
| 位于全部普通 `case_arm` 之后 | **后置 `catch`**（最多 1 个） | 完整的原始错误模态值 | 输入为错误时，无论普通 `case_arm` 命中后正常结束还是全部未命中，只要之前未显式退出均进入后置 `catch` 并由其交付结果 |
| 消去块内**没有任何普通 `case_arm`**，仅有 1 个 `catch` | 按**后置 `catch`** 处理 | 完整的原始错误模态值 | 输入为任意错误时执行 |

完整的错误路径执行状态机如下（与[错误模态类型](../type/qualified-types/error-type.md)及[提案 0017 §2](../proposal/0017-modal-types.md)一致）：

1. **只求值一次被消去表达式**：先计算 `expr` 得到结果 `r`；若 `r` 为成功值，立即拆包交付并跳过全部错误分支与 `catch`。
2. **前置 `catch` 阶段**：若存在前置 `catch`，先以完整的错误模态值 `r` 执行前置分支。如果前置分支执行了显式控制流退出（如 `return`、`break`、`continue`），则立即按该控制流目标退出并保留其返回值，不再进入后续普通分支或后置 `catch`。
3. **普通 `case_arm` 阶段**：前置 `catch` 正常结束后，按源码顺序依次尝试各普通 `case_arm`。首个命中的分支执行：
   - 若该分支执行了显式控制流退出（`return`、`break`、`continue`），则立即截断余下步骤，后置 `catch` 不再执行；
   - 若**不存在**后置 `catch`，该命中分支的求值结果直接作为整个消去表达式的交付结果；
   - 若**存在**后置 `catch`，该普通分支不默认返回；其正常执行结束后继续进入后置 `catch`。
4. **后置 `catch` 或余行传播阶段**：若存在后置 `catch`，无论是命中普通分支后正常结束还是所有普通分支均未命中，控制流均携原始完整错误模态值 `r` 进入后置 `catch`，由后置 `catch` 交付最终结果（或执行其显式跳转/返回）；若不存在后置 `catch` 且所有普通分支均未命中，则将未覆盖的剩余错误沿外层合法返回边界传播。

#### 仿射资源与一次性载荷边界

因为同一个原始错误模态值可能依次经过“前置 `catch` 观察 → 普通分支模式匹配 → 后置 `catch` 处理”多个阶段，编译器必须严格执行 Flurry 的资源所有权检查：

- **零隐式复制**：不会为了方便前置、普通分支和后置各自使用，就隐式复制一次性（`Once`）错误载荷；
- **移动失效校验**：如果前置 `catch` 或命中的普通分支已经移出了错误载荷中后续步骤仍需访问的部分，编译器必须静态拒绝后续（包括后置 `catch`）再次消费该错误值。典型做法是在前置或普通分支中只读观察或仅消费一次，禁止沿同一条错误路径对一次性载荷消费两次。

下表总结了错误消去块内三阶段对同一个原始结果槽 `r` 的所有权流转矩阵：

| 阶段 | 绑定形态 | 允许的所有权操作 | 对后续阶段的影响 |
|---|---|---|---|
| **前置 `catch`** | `catch _ => ...` 或借用观察 | 只读观察、记录日志或提前 `return`/`break`/`continue` | 若未移出所有权且未提前退出，完整值 `r` 原样交给普通分支 |
| **普通 `case_arm`** | 匹配剥离标签后的错误载荷 | 观察或消费匹配到的变体载荷；无后置 `catch` 时交付 `B`，有后置 `catch` 时正常结束后继续后置阶段 | 若移出了 `Once` 载荷且后置 `catch` 仍绑定消费 `r`，编译器静态拒绝重复消费；若后置 `catch` 仅写 `catch _`，载荷仍只消费一次 |
| **后置 `catch`** | `catch failure => ...` 或 `catch _ => ...` | 消费未被前序阶段移出的原始错误模态值，并交付整个消去块的最终结果 `B`（或执行显式跳转/返回） | 命中普通分支正常结束与全部未命中两条路径均汇入此处，是错误路径的最终交付出口 |

## 常见示例

### 示例一：同一返回类型交付两种错误并全部消去

下面的 `load_number` 在错误行中声明了两个独立错误枚举 `InputErr` 与 `ParseErr`，调用点通过 `! { ... }` 将二者全部消去为普通的 `u32`：

~~~flurry
enum InputErr {
    Missing,
}

enum ParseErr {
    Invalid,
}

fn load_number(present: bool, valid: bool) -> ![InputErr, ParseErr] u32 {
    if not present { return error InputErr.Missing; }
    if not valid { return error ParseErr.Invalid; }
    42u32
}

test eliminate_multiple_errors {
    let value = load_number(true, false)! {
        InputErr.Missing => 0u32,
        ParseErr.Invalid => 1u32,
    };
    println("{}", value);
}
~~~

输出 `1`。错误处理在 `load_number` 返回之后执行，既不会重新执行 `load_number`，也不会从 `return error ParseErr.Invalid;` 之后继续执行它。

### 示例二：前置共同观察、局部匹配与后置统一兜底

下面的测试在同一消去块中同时使用前置 `catch`、普通 `case_arm` 与后置 `catch`，完整演示三条路径的分流逻辑：

~~~flurry
enum InputErr { Missing, }
enum ParseErr { Invalid, }

fn load_number(present: bool, valid: bool) -> ![InputErr, ParseErr] u32 {
    if not present { return error InputErr.Missing; }
    if not valid { return error ParseErr.Invalid; }
    42u32
}

test pre_and_post_catch {
    let value = load_number(false, true)! {
        catch _ => println("before"),
        InputErr.Missing => {
            println("missing");
        },
        catch _ => 9u32,
    };
    println("{}", value);
}
~~~

三条输入路径的可观察输出分别为：
- `load_number(false, true)`（`InputErr.Missing`）：依次输出 `before`、`missing`，随后继续进入后置 `catch` 并输出 `9`（若希望在 `InputErr.Missing` 处截断后置 `catch`，可使用显式 `return`/`break`/`continue`）；
- `load_number(true, false)`（`ParseErr.Invalid`）：依次输出 `before`、`9`（普通分支未命中，直接进入后置 `catch`）；
- `load_number(true, true)`（成功 `42u32`）：两个 `catch` 与普通分支全部跳过，直接输出 `42`。

### 示例三：后置 `catch` 配合带标签循环实现显式重试

当消去块内没有普通 `case_arm` 时，单个 `catch` 按后置分支处理，并绑定完整的错误限定值 `failure`（类型为 `!RetryErr u32`），可直接用于最终传播返回：

~~~flurry
enum RetryErr {
    Again,
    Exhausted,
}

fn attempt(number: u32) -> !RetryErr u32 {
    if number < 2u32 { error RetryErr.Again } else { 42u32 }
}

fn with_retry() -> !RetryErr u32 {
    var number = 0u32;
    while :retry_loop true {
        let value = attempt(number)! {
            catch failure => {
                println("retry requested");
                if number < 2u32 {
                    number += 1u32;
                    continue retry_loop;
                }
                return failure;
            },
        };
        return value;
    }
    error RetryErr.Exhausted
}

test retry_with_post_catch {
    with_retry() match {
        value! => println("{}", value),
        error _ => println("failed"),
    }
}
~~~

输出两次 `retry requested`，随后输出 `42`。需要注意两点核心语义：
1. `failure` 的类型是完整的 `!RetryErr u32`，因此当重试上限到达时可以直接 `return failure;` 将原始错误原样交付给 `with_retry` 的调用方；
2. 重试完全由外围的显式 `while :retry_loop` 与 `continue retry_loop;` 驱动，而不是恢复之前失败调用的 continuation。

### 示例四：反例——非法出现多个前置或后置 `catch` 与未覆盖剩余错误

以下两类写法均会被编译器静态拒绝：

~~~flurry
enum NetErr {
    Timeout,
    Refused,
}

fn fetch() -> !NetErr u32 {
    error NetErr.Timeout
}

-- 非法示例 1：普通分支之前最多只允许一个前置 catch
fn two_pre_catches() -> u32 {
    fetch()! {
        catch _ => println("first"),
        catch _ => println("second"),
        .Timeout => 0u32,
        .Refused => 1u32,
    }
}

-- 非法示例 2：未覆盖 NetErr.Refused，且外层返回类型为普通 u32（无法传播剩余错误）
fn missing_remaining_path() -> u32 {
    fetch()! {
        .Timeout => 0u32,
    }
}
~~~

在示例 1 中，超过数量上限的 `catch` 直接触发语法/语义拒绝；在示例 2 中，若希望把 `NetErr.Refused` 留给调用方，函数签名必须包含对应的错误行（如 `-> !NetErr u32`），否则必须补齐普通分支或后置 `catch`。

### 示例五：处理分支重新抛出同类或新错误（输出错误行独立计算）

下面的例子演示：即使 `InputErr.Missing` 在普通分支中被匹配，只要分支体自身重新抛出了 `InputErr` 或新的 `DomainErr`，它们仍如实进入输出错误行：

~~~flurry
enum InputErr {
    Missing,
}

enum DomainErr {
    FallbackFailed,
}

fn read_raw(present: bool) -> !InputErr u32 {
    if present { 7u32 } else { error InputErr.Missing }
}

fn translate_error(present: bool) -> !DomainErr u32 {
    read_raw(present)! {
        InputErr.Missing => error DomainErr.FallbackFailed,
    }
}

fn rethrow_same_error(present: bool) -> !InputErr u32 {
    read_raw(present)! {
        InputErr.Missing => {
            println("missing observed, rethrowing");
            error InputErr.Missing
        },
    }
}
~~~

在 `translate_error` 中，输入错误 `InputErr` 被完全消去，输出错误行变为 `!DomainErr u32`；在 `rethrow_same_error` 中，虽然输入分支匹配了 `InputErr.Missing`，但因为分支体再次构造了 `error InputErr.Missing`，最终输出错误行仍精确包含 `InputErr`，不会因为名字曾出现在输入模式里就被错误删除。

## 与 Rust / Zig / C / C++ 的关键差异

| 对比维度 | Flurry | Rust / Zig / C / C++ |
|---|---|---|
| **基础数据表示** | 原生错误行限定类型 `!E T` / `![E1, E2] T`，支持集合化行组合与自动子集嵌入 | [Rust `Result<T, E>`](https://doc.rust-lang.org/std/result/) 与 [Zig error union](https://ziglang.org/documentation/master/#Errors) 均提供显式成功/错误返回表示；C 可通过返回码配合输出参数或带标签 `struct` 表达 |
| **传播与展开机制** | 纯返回通道值传递，无栈展开表；与隐藏 continuation 中止通道完全分离 | [C++ 异常](https://eel.is/c++draft/except)依赖运行时栈展开机制，与本篇的结果返回 ABI 截然不同；Rust `?` 与 Zig `try` 在早返回思路上更接近 Flurry 的后缀 `!` |
| **共同观察与兜底（`catch`）** | 语法内置至多一个前置 `catch` 与一个后置 `catch`，直接绑定原始完整错误限定值并参与仿射资源检查 | 在其他语言中通常通过显式 `match`、外围辅助函数或重复分支代码来组织；本篇的 `catch` 只是对同一结果值的结构化分流，并不意味着错误结果具备可恢复控制能力 |

## 运行时实现设计引导

运行时与低层控制流生成必须严格遵守以下六步执行规程：

1. **单次求值与完整保存**：仅求值一次被消去表达式 `expr`，将完整的错误限定值及其所有权清理责任保存在局部结果槽中。
2. **成功快路径直通**：检测结果标签为成功时，直接提取成功载荷交付给后续计算，完全跳过前置 `catch`、普通错误分支与后置 `catch`。
3. **错误路径进入前置 `catch`**：标签为错误且存在前置 `catch` 时，先以该结果槽的观察视图执行前置分支；若前置分支发生 `return`/`break`/`continue`，立即按对应退出边执行清理并跳转。
4. **有序尝试普通错误分支**：前置阶段正常结束后，按源码顺序匹配具体错误标签与载荷模式；命中分支若执行显式退出则立即跳转；否则在无后置 `catch` 时交付该分支结果，在存在后置 `catch` 时丢弃普通分支结果并继续汇入后置 `catch`。
5. **后置 `catch` 或余行传播**：若存在后置 `catch`，将普通分支正常结束与全部未命中两条控制边共同汇入后置 `catch` 入口并交付其结果（同时严格验证未重复消费一次性载荷）；若无后置 `catch`，则将剩余未覆盖错误路由至外层返回槽或传播边界。
6. **精确剩余责任清理**：每一条退出边（成功返回、普通分支交付、提前跳转、后置消费、余行传播）均按照该路径实际尚未移出的局部责任生成 `Drop` 清理序列，不通过隐式复制整个错误值来逃避精确所有权追踪。

## 编译器实现引导

1. **结构化 CFG 展开**：在 elaboration 与 IR 构建阶段，先将含前置/后置 `catch` 的 `expr! { ... }` 展开为明确的单入口多出口顺序控制流图，再统一交由普通错误行计算、结果类型汇合与仿射资源检查器处理。
2. **保持后置 `catch` 的输入来源**：后置 `catch` 接收的一定是最初保存的那份**原始错误限定值**，编译器不能把某个普通 `case_arm` 的返回值或已拆包的错误载荷错误地喂给后置 `catch`。
3. **独立检查四类控制边界**：必须分别对（a）成功直通路径、（b）各普通分支命中与未匹配余行传播、（c）前置/普通/后置中的提前非局部退出，以及（d）后置 `catch` 的最终交付结果进行类型、错误行与资源状态核验。
4. **复用清理图但不混淆通道**：错误处理生成的局部资源退出清理图可以被函数的其他早返回路径复用，但其错误标签编码、值返回表示与用户模式匹配分支不能与限定 continuation 的隐藏中止通道混为一谈。

### 展开后的结构化控制流示意

对于同时包含前置 `catch`、若干普通分支与后置 `catch` 的消去块，编译器将其展开为如下清晰的无回溯控制流图：

~~~text
r = eval_once(expr)
if is_ok(r):
    deliver unwrap_ok(r)  ────────────────────────► merge(B)
else:
    [if has_pre_catch]:
        run pre_catch(r)  ──(return/break/continue)──► lexical_exit
    [if has_post_catch]:
        switch tag_and_match(r):
            arm_1 matched ─► run arm_1 (explicit exit ► lexical_exit) ──┐
            ...                                                          │
            arm_k matched ─► run arm_k (explicit exit ► lexical_exit) ──┤
            none matched  ───────────────────────────────────────────────┼─► deliver post_catch(r) ► merge(B)
    [else]:
        switch tag_and_match(r):
            arm_1 matched ─► deliver arm_1_result ────► merge(B)
            ...
            arm_k matched ─► deliver arm_k_result ────► merge(B)
            none matched  ─► propagate remaining(r) ──► return_error_edge
~~~

这一展开保证：每条控制边上原始错误槽 `r` 的存活与已移出状态都可由标准数据流资源分析静态验证，不产生隐式复制或悬垂读取。
