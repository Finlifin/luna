# Intrinsic 与输出类型

**语言：** [English](../../../../docs/pipeline-projection/intrinsics.md) · 简体中文

## Intro

在底层系统编程、向量化计算与异构设备开发中，某些操作必须直接交由目标编译管线按硬件语义解释，例如特定架构的融合乘加指令（FMA）、SIMD 向量装载与存储、线程组同步屏障或设备专用原子操作。**Intrinsic** 在 Flurry 源码中为这类目标专属操作提供结构化的表达载体，同时让外围类型系统清晰地知道该操作是否以及交付何种类型的结果。

核心输出规则极为简洁：

- 当操作产生值时，**紧接调用的 `.as(T)`** 显式声明结果类型 `T`；
- 当调用后没有紧接 `.as(T)` 时，该调用按 **`void`** 处理。

这种“开放输入 + 显式输出”的边界设计，使语言前端无需为成千上万条不断演进的硬件指令硬编码内置签名，又确保外围普通 Flurry 代码在进入目标后端之前就能完成确定、无歧义的类型检查。

---

## 语法

```text
intrinsic_application -> expr'intrinsic(argument*)
typed_intrinsic_application -> intrinsic_application.as(expr)
```

各组成部分全部复用[全局表面语法](../../../../docs/grammar/syntax)，不引入特设的汇编模板字符串产生式或专用指令关键字：

- **操作标签声明**：通过附带 `^intrinsic_enum` 属性的普通 `enum` 定义，枚举变体沿用常规 `snake_case` 命名；
- **调用形式**：通过 `expr'intrinsic(argument*)` 复用 take view 与函数调用语法；
- **输出标注**：通过紧接其后的 `.as(expr)` 复用类型转换后缀语法，向类型系统与目标管线同时宣告请求的输出类型。

---

## 正式定义

### 标签与开放输入

#### 1. 枚举变体即扩展 IIR 操作身份

带有 `^intrinsic_enum` 属性的枚举，其各个变体在语言和 IIR 层分别标识一种扩展目标操作。具体由哪条 pipeline 接受哪些标签、每个标签要求几个操作数、允许哪些操作数类别、是否需要编译期常量立即数、交付什么输出以及依赖哪些目标硬件特性，全部由相应 pipeline 的规范决定。

#### 2. 声明身份而非标识符拼写匹配

`^intrinsic_enum` 枚举定义提供的是操作身份（declaration identity），而不是操作实现本身。两个不同枚举中恰好拼写相同的变体（例如 `ArchA.fma` 与 `ArchB.fma`）具有完全不同的声明身份，绝不能仅凭变体名字拼写相同就被当作同一条目标指令处理。

#### 3. 开放操作数接口与 `unsafe` 要求

在通用语言前端层，intrinsic 的操作数列表是开放的——前端不替目标操作检查实参个数是否齐全、操作数类型/寄存器类别是否匹配，也不校验该操作对指针内存、对齐与可达依赖的实际影响。正因如此，任何 intrinsic 调用都必须处于 `unsafe` 上下文中。

#### 4. 普通实参表达式仍受常规规则约束

开放操作数接口绝不意味着“跳过实参检查”。传给 intrinsic 的每一个实参表达式都必须先按普通 Flurry 规则合法形成输入：

- 所有引用的标识符必须已解析且在作用域内可见；
- 必需的编译时求值必须正常完成；
- 运行时实参表达式必须完整保留其自身的合法性检查、求值步骤与求值顺序。

开放接口绝不允许从不存在的变量、未初始化的绑定或未经接入的代码描述中凭空取得操作数。

### 显式输出

| 源码写法 | 传递给 pipeline 的输出要求 | 外围表达式的静态类型 |
|---|---|---|
| 调用后紧接 `.as(T)` | 要求该操作交付类型为 `T` 的结果 | `T` |
| 调用后没有紧接 `.as(...)` | 不请求结果交付 | `void` |

关于显式输出，须严格遵守以下五条规范约束：

#### 1. 输出契约而非 `void` 强转

紧接在 `expr'intrinsic(...)` 之后的 `.as(T)` 是该 intrinsic 节点的**输出类型接口**，用于直接告知 pipeline“此操作需交付类型 `T` 的结果”。它的语义**不是**“先构造一个 `void` 值，再把 `void` 类型转换成 `T`”。

#### 2. 外围上下文不替调用补写 `.as(T)`

左侧变量的类型注解（如 `let r: f32 = ...`）、外围函数的返回类型、或后续表达式的期望类型，**均不会**代替调用处紧接的 `.as(T)`。在多步向量或底层指令流水线中，每一个产生中间结果的 intrinsic 都必须在自身调用处显式标注 `.as(T)`。

#### 3. 请求类型须满足出现位置的阶段与类型约束

`T` 本身必须是合法的类型表达式，并满足所在上下文的阶段（comptime/runtime）及类型合法性要求。

#### 4. `.as(T)` 不凭空创造后端支持

通过前端类型检查只代表外围代码认同该表达式的类型是 `T`；目标 pipeline 在后续验证阶段仍会独立检查该操作能否合法交付类型 `T` 及其具体底层表示。写下 `.as(T)` 绝不会迫使后端支持一种该指令原本不能产生的类型表示。

#### 5. 多结果操作使用协议支持的聚合类型

如果某条目标指令同时产生多个输出（例如高低字拆分、带进位加法或双寄存器结果），调用处可以使用该操作协议明确支持的聚合类型（如 `Tuple<u32, u32>` 或指定结构体）。允许哪些聚合形式以及每个分量的排列与语义，全部由该操作的目标协议规定，通用前端不能任意替操作拼接或重排多结果布局。

### 输出类型不描述行为

#### 1. `void` 与未消费结果均不等于无副作用

输出为 `void` 的 intrinsic 完全可以写入内存、执行线程组同步屏障、修改硬件控制寄存器或产生其他可观察副作用。同样地，即使一个带 `.as(T)` 的 intrinsic 其返回值在后续未被使用，该操作本身仍可能携带不可消除的副作用。

#### 2. 通用优化不得凭输出形态擅自变换

在目标后端赋予该操作明确的行为契约之前，通用优化器绝不能仅仅因为“返回类型为 `void`”、“调用位于 `unsafe` 块内”或“返回值没有被读取”，就对该 intrinsic 节点执行死代码消除（DCE）、复制或指令重排。

#### 3. `.as(T)` 不消除目标操作前提

输出类型仅建立外围代码的类型契约。该操作对指针所指内存的有效性、读写权限、对齐、输出值是否满足类型合法编码（例如枚举判别值或非空约束）以及其他硬件约束，仍由操作协议与调用者的 `unsafe` 责任共同界定，不会因为写了 `.as(T)` 而自动免除。

### 拒绝与责任

| 违反类别 | 判定阶段 | 处理方式 |
|---|---|---|
| 未处于 `unsafe` 上下文 | 前端权限检查 | 报告编译错误 |
| 缺少 `.as(T)` 但外围要求非 `void` 类型 | 前端类型检查 | 报告类型不匹配错误 |
| 未受当前 pipeline 支持的操作标签 | 目标验证阶段 | 报告编译错误 |
| 操作数个数、类别、立即数或目标能力不匹配 | 目标验证阶段 | 报告编译错误 |
| 请求的 `.as(T)` 输出类型或 `void` 与操作协议不符 | 目标验证阶段 | 报告编译错误 |
| 违反操作的静态控制流或内存约束 | 目标验证阶段 | 报告编译错误 |
| 仅在运行期可判定的地址有效性、别名或硬件状态前提 | 运行期 | 依具体 `unsafe` 接口契约由调用者保证 |

需要强调两项对称的责任边界：

- **`unsafe` 不宽容静态违规**：`unsafe` 绝不要求或允许后端对静态非法的 intrinsic 调用“随意生成点代码”；所有可静态判定的目标违规都必须硬拒绝。
- **静态通过不担保运行前提**：静态验证通过也绝不构成对任意运行时指针地址、未初始化数据或错误硬件执行环境的无条件安全担保。

---

## 常见示例

### 正例 1：一个有结果的操作与一个无结果的操作

下面的 `Inst` 是用于演示的教学指令族，假定目标后端支持三输入 `f32` 融合乘加（`fma`）以及带编号的线程组同步屏障（`barrier`）：

```flurry
use std.prelude.*;

^intrinsic_enum
enum Inst {
    fma,
    barrier,
}

unsafe fn fused_multiply_add(a: f32, b: f32, c: f32) -> f32 {
    Inst.fma'intrinsic(a, b, c).as(f32)
}

unsafe fn wait_group() {
    Inst.barrier'intrinsic(0u16);
}
```

在这两个封装函数中：

- `fused_multiply_add` 通过 `.as(f32)` 向 pipeline 明确请求 `f32` 结果，外围函数体直接将该表达式作为 `f32` 返回；
- `wait_group` 不请求任何输出值，调用结果为 `void`；但屏障的同步语义不会因为返回 `void` 而被通用优化器消除。

在支持该操作的目标环境下，可以直接在测试中调用并观察结果：

```flurry
test {
    let result = unsafe {
        fused_multiply_add(3.0, 4.0, 5.0)
    };
    println("{}", result);
}
```

输出数值结果为 `17`。该测试仅验证这组输入的数值结果；融合乘加具体的 IEEE-754 单次舍入契约由目标操作定义。

### 拒绝例 1：外围类型不能补写 `.as(T)`

以下示例试图依靠左侧 `let result: f32` 的类型注解省略 `.as(f32)`，属于**静态编译错误**：

```flurry
unsafe fn missing_result_type(a: f32, b: f32, c: f32) -> f32 {
    -- 编译错误：intrinsic 调用未紧接 .as(...)，类型为 void，无法初始化 f32
    let result: f32 = Inst.fma'intrinsic(a, b, c);
    result
}
```

因为调用处没有紧接 `.as(...)`，该调用表达式本身的类型就是 `void`，无法交付左侧要求的 `f32`。正确写法是在调用处显式指定输出类型（此时左侧变量甚至可以直接依赖类型推断）：

```flurry
unsafe fn explicit_result_type(a: f32, b: f32, c: f32) -> f32 {
    let result = Inst.fma'intrinsic(a, b, c).as(f32);
    result
}
```

### 正例 2：一个结果继续成为另一操作的输入

链式使用多个 intrinsic 时，每一步的输出类型在各自调用处立即确定：

```flurry
unsafe fn two_steps(a: f32, b: f32, c: f32, d: f32) -> f32 {
    let first = Inst.fma'intrinsic(a, b, c).as(f32);
    Inst.fma'intrinsic(first, d, c).as(f32)
}
```

由于 `first` 在第一条语句的 `.as(f32)` 处即已定型为 `f32`，外围程序完全不需要等待目标后端介入就能推导并检查后续数据流；目标后端仍会独立验证两条 `Inst.fma` 操作及其数据依赖关系。

### 拒绝例 2：开放输入不代表错误输入也被接受

按照本节 `Inst.fma` 的目标契约，该操作需要三个 `f32` 输入并交付一个 `f32` 输出。以下两个独立示例都会在目标检查阶段被拒绝：

```flurry
-- 拒绝例 A：缺少第三个操作数
unsafe fn missing_operand(a: f32, b: f32) -> f32 {
    Inst.fma'intrinsic(a, b).as(f32)
}
```

```flurry
-- 拒绝例 B：请求了操作协议不支持的输出类型 u32
unsafe fn wrong_output(a: f32, b: f32, c: f32) -> u32 {
    Inst.fma'intrinsic(a, b, c).as(u32)
}
```

需要特别厘清第二个拒绝例的语义：`.as(u32)` 向 pipeline 提出的要求是“**让 `Inst.fma` 直接交付一个 `u32` 结果**”，而**不是**“先取得 `f32` 结果再做浮点到整数的数值转换”。若确实需要后续数值或位表示转换，必须先按协议请求受支持的输出 `.as(f32)`，再对已经取得的值执行普通转换：

```flurry
unsafe fn fma_then_convert(a: f32, b: f32, c: f32) -> BitVec<32> {
    let sum = Inst.fma'intrinsic(a, b, c).as(f32);
    sum'bitvec
}
```

### 正例 3：操作协议可以交付聚合结果

下面的教学操作 `split_word` 将一个 `u64` 拆分为低 32 位与高 32 位，并在协议中规定结果按 `(low, high)` 顺序封装为 `Tuple<u32, u32>`：

```flurry
^intrinsic_enum
enum WordInst {
    split_word,
}

unsafe fn split_word(value: u64) -> Tuple<u32, u32> {
    WordInst.split_word'intrinsic(value).as(Tuple<u32, u32>)
}
```

该示例表明：多结果目标操作可以直接使用语言已有的聚合类型作为输出接口，既不假定所有后端都内置 `WordInst.split_word`，也无需为“多返回值指令”额外发明一套特殊调用语法。

### 拒绝例 3：在 `safe` 上下文中直接调用 intrinsic

```flurry
fn safe_caller(a: f32, b: f32, c: f32) -> f32 {
    -- 编译错误：intrinsic 调用要求 unsafe 上下文
    Inst.fma'intrinsic(a, b, c).as(f32)
}
```

即便外围函数已具备明确的返回类型，未进入 `unsafe` 边界的 intrinsic 调用依然会被前端直接拒绝。

### 拒绝例 4：不同枚举中的同名变体互不通用

```flurry
^intrinsic_enum
enum OtherInst {
    fma,
}

unsafe fn wrong_tag_identity(a: f32, b: f32, c: f32) -> f32 {
    -- 目标检查拒绝：OtherInst.fma 与 Inst.fma 声明身份不同，不凭名字拼写互通
    OtherInst.fma'intrinsic(a, b, c).as(f32)
}
```

### 正例 4：实参表达式的常规检查与求值顺序保持

即便 intrinsic 的操作数列表在前端保持开放，每一个实参表达式仍然完整遵守 Flurry 常规的名称解析、类型检查、编译时求值以及从左到右的求值顺序：

```flurry
use std.prelude.*;

fn next_factor(label: str, value: f32) -> f32 {
    println("eval {}", label);
    value
}

unsafe fn ordered_fma() -> f32 {
    Inst.fma'intrinsic(
        next_factor("a", 3.0),
        next_factor("b", 4.0),
        next_factor("c", 5.0),
    ).as(f32)
}
```

运行 `ordered_fma()` 时，三次 `next_factor` 必须严格按照源码从左到右依次输出 `eval a`、`eval b`、`eval c`，然后才把三个求得的值交给 `Inst.fma`；若其中任意一个实参引用了未定义标识符，前端无需等待目标后端即直接报错。

### 拒绝例 5：结果未使用的有副作用操作不可静默消除

```flurry
^intrinsic_enum
enum AtomicInst {
    fetch_add_u32,
}

unsafe fn increment_counter(slot: *u32) {
    -- 即使丢弃返回值 _，也不得在未知契约或带内存写契约下消除此操作
    let _ = AtomicInst.fetch_add_u32'intrinsic(slot, 1u32).as(u32);
}
```

此处丢弃结果仅表示调用者不关心旧值，绝不授权通用中端优化把 `AtomicInst.fetch_add_u32` 当作死代码删除。

### 正例 5：编译期常量立即数与运行时寄存器操作数并存

许多底层硬件指令要求部分操作数为运行时值、另一些操作数为编译期确定范围内的常量立即数（例如向量洗牌控制字、预取提示或位域提取偏移）。借助 `comptime` 形参，包装函数可以在外围签名就清晰表达这一要求，同时由目标后端最终校验立即数范围：

```flurry
^intrinsic_enum
enum ShuffleInst {
    permute_lanes,
}

unsafe fn permute_lanes_imm(
    comptime Control: u8,
    lanes: BitVec<128>,
) -> BitVec<128> {
    ShuffleInst.permute_lanes'intrinsic(lanes, Control).as(BitVec<128>)
}
```

在前端层，`Control` 经普通编译时求值后作为常量输入进入 `Intrinsic` 节点；在目标验证层，后端检查该操作数是否满足指令编码要求的立即数位宽与合法值域。若调用者改传运行时变量作为要求立即数的槽位，前端虽放行其作为合法普通表达式，但目标后端验证阶段会直接报出非法操作数诊断并拒绝编译。

### 显式输出语法边界与分组括号速查

| 源码表达式形态 | 是否直接向该 intrinsic 提供输出类型 | 最终表达式类型 | 语义说明 |
|---|---|---|---|
| `Inst.fma'intrinsic(a, b, c).as(f32)` | **是**（`f32`） | `f32` | 标准显式输出形式 |
| `(Inst.fma'intrinsic(a, b, c)).as(f32)` | **是**（`f32`） | `f32` | 普通分组括号不打断紧接的 `.as(T)` 输出指定 |
| `Inst.barrier'intrinsic(0u16)` | **否** | `void` | 无输出操作，副作用仍完整保留 |
| `let x: f32 = Inst.fma'intrinsic(a, b, c);` | **否** | 类型错误 | 左侧注解不回填 intrinsic 输出槽，右侧类型为 `void` |
| `Inst.fma'intrinsic(a, b, c).as(f32).as(u32)` | 仅第一个 `.as(f32)` 供 intrinsic | `u32` | 先请求操作交付 `f32`，外层再对 `f32` 执行常规 `.as(u32)` 转换 |

### 与中端优化和目标验证的交互矩阵

| 场景 | 前端通用层行为 | 目标后端行为 |
|---|---|---|
| 未知或尚未验证的 intrinsic | 保留独立 `Intrinsic` 节点与保守黑盒行为摘要，禁止 DCE/重排/复制 | 按声明身份查表；未识别即报错中止 |
| 已验证的无副作用纯数学 intrinsic（如 `fma`） | 仅凭 `.as(f32)` 确定类型 | 识别后赋予精确数值/舍入与无内存写契约，允许合法公共子式复用 |
| 已验证的内存写入或同步屏障（如 `barrier`） | 确定为 `void`，不得当作空语句消除 | 赋予精确内存/同步屏障语义，阻止跨屏障非法重排 |
| `.as(T)` 请求聚合输出（如 `Tuple<u32, u32>`） | 校验 `Tuple<u32, u32>` 为合法类型 | 校验目标操作是否支持该聚合布局及分量交付顺序 |

### 诊断分类与定位契约

为了避免开发者在排查底层指令错误时面对晦涩的后端内部报错，编译器诊断必须清晰区分以下五种情况并精确定位到对应源码跨度（span）：

1. **缺少 `unsafe` 权限**：指向 `expr'intrinsic(...)` 调用位置，提示 intrinsic 要求 `unsafe` 上下文；
2. **遗漏输出指定引发的外围类型不匹配**：同时高亮无 `.as(...)` 的 intrinsic 调用（说明其类型为 `void`）与外围期望的非 `void` 类型位置；
3. **未知或跨管线不兼容的操作标签**：指向标签表达式，输出完整枚举声明路径与当前目标 pipeline 名称；
4. **非法操作数（数量、类别、立即数或硬件特性缺失）**：同时指向具体违规实参表达式与当前目标配置；
5. **不支持的输出类型表示**：直接指向紧接的 `.as(T)` 类型表达式，说明该操作支持的输出表示集合。

### 完整生命周期与验证验收清单

实现或扩展任何目标后端的 intrinsic 协议时，须同时满足以下六项验收要求：

1. **标签唯一性**：以枚举变体的完整声明身份作为键，两个不同 `^intrinsic_enum` 中的同名变体绝不混淆；
2. **实参先成型**：所有操作数实参在进入 `Intrinsic` 节点前已完成常规名称解析、编译期求值与源顺序固定；
3. **输出仅来自紧接 `.as(T)`**：未紧接 `.as(T)` 一律为 `void`，外围变量注解或返回类型绝不回填输出槽；
4. **未知即保守**：在目标后端识别并绑定行为契约之前，中端优化器禁止删除、复制或重排该节点；
5. **静态违规硬拒绝**：未知标签、错误操作数、非法立即数与不支持的 `.as(T)` 均报告编译错误，绝不用常量或 NOP 替代；
6. **多结果不造新语法**：多输出指令统一通过操作协议约定的现有聚合类型（如 `Tuple<...>`）交付。

---

## 与 Rust / Zig / C / C++ 的关键差异

| 语言与机制 | 输出与操作契约的表达方式 | 与 Flurry Intrinsic 的对比 |
|---|---|---|
| Rust 内联汇编（`asm!`） | 在汇编模板中通过输出操作数（如 `out(reg) dst`）及寄存器约束描述结果，详见 [Rust asm](https://doc.rust-lang.org/reference/inline-assembly.html#operand-type)。 | Flurry 以结构化的 `^intrinsic_enum` 操作标签和紧接的 `.as(T)` 输出类型作为接口，不嵌入裸汇编文本模板。 |
| Zig 内联汇编（`asm`） | 在 `asm` 表达式内部声明输出约束并直接作为表达式结果返回，详见 [Zig asm](https://ziglang.org/documentation/master/#Assembly)。 | Flurry 同样让有结果的操作自然融入表达式求值，但将指令语义与约束检查解耦给对应的目标 pipeline 协议。 |
| C/C++（GNU extended `asm` 与厂商 intrinsic 函数） | GNU extended `asm` 依赖输出、输入和 clobber 列表字符串（见 [GNU extended asm](https://gcc.gnu.org/onlinedocs/gcc/Extended-Asm.html)）；而 `<immintrin.h>` 等目标 intrinsic 函数则依赖头文件预先声明固定 C 签名。 | Flurry 的开放操作数接口不强制在通用前端维护一套庞大的统一函数签名表，而是将实参合法性、目标能力与输出表示校验交由所选 pipeline 统一负责。 |

---

## 运行时实现设计引导

在目标代码执行时，intrinsic 的运行时求值必须严格遵循以下数据流与副作用契约：

1. **输入先求值**：所有普通实参表达式按源程序规定的求值顺序完成求值，生成本次操作所需的全部输入值。
2. **目标表示映射**：后端依照该操作的契约将输入装入合适的目标表示（寄存器、向量寄存器、立即数字段或约定内存槽），执行操作并将产出交付为请求的输出类型 `T`。使用 SSA 临时值、物理寄存器还是栈上临时存储完全属于后端的表示选择，但无论如何选择，都必须完整保留源程序的实参求值次数、数据依赖链以及 `Once`/`Drop` 资源关系。
3. **保留 `void` 操作的真实行为**：对于不返回结果的 `void` 操作，其执行语义绝不可被退化为空操作。对于线程组屏障（`barrier`），仅仅保留一个“类型为 `void` 的占位节点”远不足以实现跨线程同步；对于内存写入或设备控制操作，调用结果未被使用或本身为 `void` 也绝不意味着可以删除这次写入。

---

## 编译器实现引导

### 输出类型接入

前端 elaboration 识别 intrinsic 及其紧接输出类型时，按如下逻辑处理（内部伪代码，非公开 API）：

```text
elaborate_intrinsic(expression):
    if expression directly supplies as(T) to an intrinsic call:
        output = check_type_expression(T)
        call = that intrinsic call
    else:
        output = void
        call = expression

    tag = resolve_intrinsic_variant(call)
    inputs = prepare_input_expressions_in_source_order(call)
    require_unsafe_permission(call)
    return Intrinsic(tag, inputs, output, source_origin)
```

实现这一接入过程时必须注意三条细节：

1. **括号边界**：识别“紧接在 intrinsic 调用后的 `.as(T)`”时须尊重普通分组括号的表达式范围；例如 `(Inst.fma'intrinsic(a, b, c)).as(f32)` 与 `Inst.fma'intrinsic(a, b, c).as(f32)` 的界定必须与语法树结构一致且无歧义；
2. **禁止事后改写输出槽**：只有直接提供给该调用的 `.as(T)` 会被写入 `Intrinsic` 节点的 `output` 字段；通过变量注解、赋值目标或普通函数调用传播过来的外围期望类型绝不能事后偷偷回填 `output`；
3. **保留独立节点形态**：内部 `Intrinsic` IR 节点至少保存操作标签的完整声明身份（`tag`）、按源顺序准备好的输入列表（`inputs`）、显式输出类型（`output`）以及源码位置（`source_origin`），不伪装成具有固定通用形参表的普通函数调用。

### 目标验证

在目标后端（或管线验证 pass）中，对实际依赖闭包内的每一个 `Intrinsic` 节点必须依次执行以下五步验证：

1. **定位操作协议**：按标签的声明身份（而非仅按变体名字）在目标操作表中查找描述；未找到即报告未知/不支持的标签错误。
2. **校验操作数约束**：检查操作数数量、每个操作数的类型与底层表示、要求编译期常量的立即数范围，以及当前目标配置是否启用了所需硬件特性（如 AVX2、特定 SM 版本）。
3. **校验输出契约**：确认该操作是否允许 `void` 输出；若请求了具体类型 `T`，确认该操作能够合法交付 `T` 的表示；若 `T` 为聚合类型，逐一验证分量类型与交付顺序。
4. **校验控制与内存约束**：检查该操作是否满足目标的控制流位置要求（如收敛性/屏障约束）、地址空间要求、对齐前提及其他硬件限制。
5. **降码或附加语义**：仅对全部验证通过的节点，才生成具有已知语义的目标 IR、机器指令或附上正式的优化行为契约。

**保守回退底线**：在节点通过目标验证之前，所有中端通用优化必须将其视为具有未知副作用与未知内存影响的黑盒操作；若验证失败，编译器必须报错中止，绝不允许用任意常量、零值或空操作（NOP）替代失败节点来伪造“编译成功”。

### 成本与诊断

- **复杂度控制**：对固定的 intrinsic 节点集合而言，前端接入成本与实参表达式的规模成线性关系，标签查找可通过声明身份索引完成；具体每条操作的验证成本取决于其目标规则的复杂度。涉及类型求值、布局计算或后端指令求解的步骤不应被误记或假设为常数时间 `O(1)`。
- **精细错误归因**：诊断系统至少必须明确区分四类错误：
  1. 缺少 `.as(T)` 导致外围得到 `void` 而引发的类型不匹配；
  2. 当前 pipeline 不支持的未知标签；
  3. 非法操作数个数、类型或立即数；
  4. 操作不支持所请求的输出表示。
  所有诊断都必须精确定位到原始 intrinsic 调用表达式及其 `.as(T)` 子句，而不能只打印内部 IR 节点编号。
