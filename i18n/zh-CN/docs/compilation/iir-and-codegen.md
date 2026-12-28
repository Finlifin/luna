# IIR 与代码交付

**语言：** [English](../../../../docs/compilation/iir-and-codegen.md) · 简体中文

## Intro

当一个函数或类型的具体实例完成了所有编译期类型计算、确定了每一个表达式的类型与调用目标时，它内部仍然可以自然地保留结构化循环、模式匹配、捕获闭包、错误处理与代数效应处理器。在 Flurry 的编译架构中，**“类型与编译期计算准备完成”与“把程序彻底拆散为底层寄存器指令或 SSA 基本块”是两个截然不同的架构边界**。

**IIR（Instantiated Intermediate Representation，高级具体实例中间表示）** 正是驻留在这一关键分水岭上的权威表示：它保存已经完成类型 comptime 计算的高级具体实例，既作为主机代码生成后端（如原生快速后端或 LLVM）的统一上游输入，也作为异构管线投影后端（如 GPU/加速器管线）进行目标能力验证与高级领域转换的正式载体。进入 IIR 绝不要求程序事先完成 SSA 构造。

---

## 语法

```text
while_statement -> while label? expr block
lambda -> |anchored_parameter*| (-> expr)? expr
effect_elimination -> expr# { case_arm* }
error_elimination -> expr! { error_arm* }
```

上述四类核心源语言构造所蕴含的结构化控制流、捕获环境、效应处理与错误消除关系，均可在 IIR 中以高级语义节点的形式完整保留，而无需在前端过早抹平。需要说明的是，IIR 本身的内部数据结构与序列化格式属于编译器实现契约，不引入新的源语言语法。

---

## 正式定义

### 类型已完成的精确含义

一个具体实例被允许进入 IIR，必须满足“类型已完成（type-complete）”的四项严格标准：

1. **Comptime 计算全部闭合**：所有类型位置上的编译期计算（包括 `defer` 延迟类型、静态维度、属性推导与编译期条件类型选择）均已求出最终结果。
2. **模板洞与运行时依赖均已合法解释**：每一个类型引用的不可变模板洞都持有合法替换（`substitution`），而其中的运行时依赖项由当前实例的参数列表、局部不可变绑定或已验证的操作环境交付计划完整解释。
3. **区分合法范式头与未完成计算**：合法的范式头应用（例如 `Identity<u32>`）保留其头声明与实参列表，这本身就是已完成的类型结果，不表示还有一次待展开的函数体求值。相反，任何尚未求值的普通类型计算、未解决的必需推断变量、已失败的 trait 证据或悬空的依赖环境，都**严禁**以“高级 IR 允许保持开放”为借口混入成功的 IIR 实例。
4. **保留合法运行期信息**：类型完成并不要求把全部运行时信息抹平为编译期常量。值相关动态布局尺寸、运行时依赖的操作环境以及源程序编写的动态条件分支，均原样保留并按各自运行时语义降码。

### 高级结构保真与交付门禁

IIR 可以且应当保留以下高级语义结构：结构化控制流（`if`、`while`、`for`、带标签跳出）、模式匹配及其绑定结构、闭包捕获列表与环境责任、代数效应请求与 handler 边界、以及资源移动与清理（`Drop`）交付关系。后续任何优化或降码 pass 都必须严格保持这些结构的可观察语义行为。

进入 IIR 并不意味着此时已经锁死了所有目标架构相关的底层布局细节或具体指令选择：调用约定细节、物理表示与目标硬件能力仍须在目标交付边界上独立核验。然而，在迈入最终机器码生成之前，**所有必需的语义义务与安全等级检查必须已经闭合**，代码生成器绝不允许接收带有未完成必检义务的半成品。

### 错误交付与效应控制的严格隔离

Flurry 明确区分**错误（`!E T`）**与**代数效应（`#E T`）**两种非局部语义，并在 IIR 与降码协议中禁止混为一谈：

| 机制 | IIR 保留的核心语义 | 底层交付协议定位 |
|---|---|---|
| **错误处理（`!E T` / `expr! { ... }`）** | 标明错误结果值表示、传播点与各层消除臂 | 基于值的错误结果判别与返回传播协议，不捕获 continuation |
| **代数效应（`#op R` / `expr# { ... }`）** | 保留操作身份、处理范围、直接返回或 continuation 恢复关系 | 交由所选效应控制 ABI（如 direct passing 或多提示定界续体）实现 |

错误与效应可以在同一函数中自由组合，但**绝不能因为两者都会引发控制流提前离开当前位置，就强行把它们合并为同一种底层 ABI**（例如不能用沉重的续体捕获机制替代轻量错误值传播，也不能用简单错误码抹掉效应恢复能力）。

在能力（Capability）接入方面，Flurry 通过 trait 协议配合 elaboration 完成静态接入。IIR 仅保存已经通过类型检查确立的证据对象与环境交付关系，**不会为函数签名额外发明一套独立于 trait 与环境交付的隐藏处理器列表**。

### 目标投影边界

对于通过[管线投影](../pipeline-projection/index.md)送往异构或专用后端的 IIR 实例：

- 投影后端接收到的 IIR 仍保留足够的高级结构，以便后端执行目标特有的高级转换（如并行核函数变换、内存地址空间核验或专用代数合成）；
- 目标后端必须独立检查实际依赖闭包中的每一个 helper、目标 intrinsic 标签、物理类型表示与调用协议，并严格兑现前端先前已对外公开的类型接口；
- `build` 默认始终指代宿主编译管线（host pipeline），设备或专用目标库必须通过显式包元数据配置读取自身目标参数；**后端绝不能在代码生成阶段偷偷篡改前端已经求出的编译期类型计算结果**。

---

## 常见示例

### 循环保留为结构化操作（不预设 SSA）

```flurry
fn even_by_loop(value: u32) -> bool {
    var remaining = value;
    var even = true;

    while remaining != 0u32 {
        even = not even;
        remaining -= 1u32;
    }
    even
}
```

进入 IIR 时，编译器已经完全确立 `remaining: u32`、`even: bool` 以及返回类型 `bool`，并直接以结构化循环节点保留循环条件、可变更新与最终结果交付。IIR 不必在此边界为每一次 `remaining` 和 `even` 的更新强行插入 φ-节点或改写成 SSA 静态单赋值名；若后续选用的后端（如 LLVM）需要 SSA 形式，再在下一阶段依据控制流图构造相应定义与汇合。

### 闭包的类型已完成，捕获环境仍在 runtime 创建

```flurry
use std.prelude.*;

fn show_shifted(value: i32, bias: i32) {
    let shift = |input: i32| input + bias;
    println("{}", shift(value));
}
```

编译器在进入 IIR 前已经完全确定 `shift` 的输入类型 `i32`、返回类型 `i32` 以及捕获列表 `{ bias: i32 }`，而 `bias` 的具体数值依然由运行时调用提供。IIR 保留捕获绑定关系与清理责任；后续优化可以在严格保持求值次数、顺序与资源清理语义的前提下，消除闭包的堆/栈环境分配或直接内联闭包主体。

### 效应请求保留操作与处理边界

```flurry
use std.prelude.*;

effect read_number() -> u32;

fn twice_input() -> #[read_number] u32 {
    let number = read_number()#;
    number * 2u32
}

test effect_delivery {
    let result = twice_input()# {
        read_number() => 7u32,
    };
    println("{}", result);
}
```

运行输出 `14`。IIR 完整保留 `read_number()#` 操作请求、`twice_input` 的效应限定类型以及外层 `# { ... }` handler 范围的对应关系，交由所选效应控制后端（例如 direct passing 或控制链降码）进一步转换；类型计算已经完成，并不要求前端提前把所有 handler 都静态展平。

### 错误是结果值交付，不捕获 continuation

```flurry
use std.prelude.*;

enum InputErr {
    Missing,
}

fn load_number(present: bool) -> !InputErr u32 {
    if present {
        7u32
    } else {
        error InputErr.Missing
    }
}

test error_delivery {
    let result = load_number(false)! {
        .Missing => 0u32,
    };
    println("{}", result);
}
```

运行输出 `0`。`load_number(false)! { .Missing => 0u32, }` 对错误结果值执行判别与消除，完全不涉及捕获或恢复 `load_number` 的 continuation。它与上例中的 `read_number` 效应处理在 IIR 中明确区隔，各自走向匹配的底层交付协议。

### 错误与代数效应在同一实例中正交组合

错误行与代数效应可以同时出现在同一个函数签名与调用链中，但 IIR 必须为两者保留完全独立的语义节点与消除层级：

```flurry
use std.prelude.*;

enum ParseErr {
    ZeroNotAllowed,
}

effect fetch_raw() -> u32;

fn fetch_nonzero() -> #[fetch_raw] !ParseErr u32 {
    let raw = fetch_raw()#;
    if raw == 0u32 {
        error ParseErr.ZeroNotAllowed
    } else {
        raw
    }
}

test combine_effect_and_error {
    let handled = fetch_nonzero()# {
        fetch_raw() => 0u32,
    };
    let final_val = handled! {
        .ZeroNotAllowed => 1u32,
    };
    println("{}", final_val);
}
```

运行输出 `1`。在 `combine_effect_and_error` 中，外层先通过 `# { ... }` 消除 `fetch_raw` 效应请求，得到类型为 `!ParseErr u32` 的错误限定值 `handled`；随后再通过 `! { ... }` 按值判别并消除 `ParseErr`。IIR 分别记录这两套交付协议，确保降码阶段不会把错误返回路径与效应控制流混作一谈。

### 拒绝例：不同运行时依赖身份不能仅因本体位宽相同而在汇合点强行合并

```flurry
struct Calibration {
    offset: i32,
}

struct Sensor
where quote calibration: lift *Calibration
{
    value: i32,
}

-- 拒绝例：两个分支返回物理布局完全相同（均为单个 i32）但依赖身份互异的 Sensor
fn invalid_join_different_deps(flag: bool) {
    let first = Calibration { offset: 3i32 };
    let second = Calibration { offset: 8i32 };
    let chosen = if flag {
        Sensor<first.ref> { value: 10i32 }
    } else {
        Sensor<second.ref> { value: 10i32 }
    };
    let _ = chosen;
}
```

虽然两个分支产生的 `Sensor` 在物理内存中都只占一个 32 位整数的宽度，但它们的引用端替换分别是 `R_first` 与 `R_second`。在 IIR 验证以及后续 SSA φ-节点构造边界上，编译器绝不能仅按本体宽度相同就将两分支强行合并为同一类型值——必须因依赖身份不相容而在接口处直接拒绝。

### IIR 保留位向量宽度与高级位操作

```flurry
fn pack_header(version: u8, flags: u8) -> u16 {
    let hi = version.as(u16);
    let lo = flags.as(u16);
    (hi << 8u16) | lo
}
```

在位向量视图与位操作场景下，IIR 可以直接保留明确位宽的拼接、切片提取与局部写回节点，将有限位宽映射完整交给下游代数合成器或目标指令选择器，而不是在进入 IIR 前就过早拆散为失去高层宽度信息的零散掩码指令。

### 管线投影入口与目标 Intrinsic 在 IIR 中的保真

当声明带有管线投影属性并调用目标 intrinsic 时，IIR 完整保存该声明与目标后端的绑定关系、参数类型契约以及显式 `.as(T)` 输出类型：

```flurry
^intrinsic_enum
enum ComputeOp {
    lane_id,
    sync_group,
}

unsafe fn current_lane() -> u32 {
    ComputeOp.lane_id'intrinsic().as(u32)
}

unsafe fn barrier_and_lane() -> u32 {
    ComputeOp.sync_group'intrinsic();
    current_lane()
}
```

在进入 IIR 时，`current_lane` 与 `barrier_and_lane` 的全部类型均已完成确定（`u32` 与 `void`），同时保留了 `ComputeOp.lane_id` 和 `ComputeOp.sync_group` 的原始操作标签身份，供目标管线在最终交付前验证目标架构是否支持该指令及相应约束，而绝不会在前端过早丢失标签信息或篡改输出类型。

### 拒绝例：未完成类型计算与目标不支持的操作不得越过 IIR 门禁

以下两类缺陷分别在 IIR 入口验证与目标交付验证边界被严格拦截：

| 拦截阶段 | 非法输入形态 | 必须拒绝的理由 |
|---|---|---|
| **IIR 入口验证** | 仍带有未求值 `defer SelectType(wide)` 或未决推断变量 `?T` 的函数体进入 IIR | 违反“进入 IIR 前类型 comptime 部分必须全部完成”的前置不变量 |
| **IIR 入口验证** | `TypeRef` 中的运行时依赖项在当前实例环境 `Γ` 或 `EnvironmentPlan` 中无绑定 | 存在悬空运行时依赖，无法生成合法的环境取得代码 |
| **目标后端验证** | 某投影入口在其实际依赖闭包中调用了目标硬件不支持的 intrinsic 或宿主专属系统调用 | 目标能力核验失败，绝不允许产出在目标设备上崩溃或语义未定义的制品 |
| **发布门禁验证** | `verified` 函数仍存在未闭合的规格或内存视图证明义务 | 必须满足对应安全等级的全部必检义务，方可签发可执行产物 |

---

## 与 Rust / Zig / C / C++ 的关键差异

- **Rust MIR**：`rustc` 使用基于控制流图（CFG）的 MIR 承载借用检查与中层优化（参见 [Rust MIR](https://rustc-dev-guide.rust-lang.org/mir/index.html)）。
- **GCC GENERIC**：GCC 提供高层树状中间表示 GENERIC，在更晚阶段才降低为 GIMPLE 与 SSA（参见 [GCC GENERIC](https://gcc.gnu.org/onlinedocs/gccint/GENERIC.html)）。
- **LLVM IR**：LLVM 采用显式 SSA 指令集作为平台无关优化与机器码生成输入（参见 [LLVM IR](https://llvm.org/docs/LangRef.html)）。

上述成熟编译器各自依据自身语言语义划分内部管线，提供了有益的架构参照；但 Flurry IIR 的契约必须以本章规范为准，不能按名称把 IIR 简单等同于 MIR 或 SSA IR。对源程序用户而言，真正依赖的是语言承诺的调用、资源、错误与效应交付契约（详见[效应 ABI](../algebraic-effect-and-delimited-continuation/effect-abi.md)），而非某一特定后端内部采用了多少道转换 pass。

---

## 运行时实现设计引导

1. **按契约分别落实调用、捕获、错误与效应**：运行时代码生成须严格兑现每个具体实例的调用约定与操作环境传递计划，准确实现闭包捕获顺序、仿射移动与逆序清理责任，并分别实现错误值传播与效应控制协议。**绝不能为了图省事共用一套底层跳转机制而丢失返回目标、破坏恢复次数约束或打乱局部资源的清理顺序**。
2. **彻底消费编译期类型工作，完整保留运行期逻辑**：已在编译期求出的类型计算绝不泄露到运行时；但源程序显式编写的运行期条件检查、合法的值相关布局尺寸计算以及 Splice 方法中的运行时逻辑必须完整保留，且运行时依赖身份与实际环境取得方式必须在所有调用边界保持一致。
3. **执行域入口严格隔离**：异构或投影目标入口的模块加载、参数编组、启动与同步完成全部由对应目标库接口负责。普通宿主函数指针与另一执行域（如 GPU kernel）的入口句柄在语义与表示上完全不同，绝不能仅通过强制位转换（bitcast）混为一谈。

---

## 编译器实现引导

对于位向量等可代数化简的高级构造，IIR 允许直接保留宽度明确的拼接、切片提取与局部位置更新，再提取有限映射交由目标综合优化器处理；具体交付协议与候选等价核验见[BitVec 代数与程序合成](../program-synthesis/bitvec-algebra.md#编译器实现引导)。

### IIR 入口验证器

每一个具体实例在移交任何下游降码或投影后端前，都必须通过统一的 IIR 验证器：

```text
verify_instance_iir(instance):
    check all type references under their active binding environments
    reject any pending required comptime type computations
    reject unresolved mandatory inference metavariables and failed trait evidence
    check local control-flow targets (labels, breaks, returns), value roles, and op interfaces
    check runtime dependency identities and environment-delivery plans (projections & ref-taking)
    preserve resource, reachability, and specification obligations for responsible verification passes
    retain precise diagnostic origins for every operation and macro expansion
```

IIR 验证器明确不要求指令序列已经 SSA 化。同时，程序验证层（如内存视图、可达性与安全等级合约）拥有独立的规格验证通道——在 IIR 中完整保留这些交付对象，不意味着要把内存命题塞给 PTC 求解器；但在产出最终目标制品前的发布门禁上，依然必须确认当前安全等级（`safe` / `unsafe` / `verified`）所要求的全部验证义务已经通过。

### 高级操作的降码契约矩阵

无论采用哪一种后端架构，从 IIR 向更低层表示降码时，每类高级操作都必须严格守住对应的语义不变量：

| 高级操作转换 | 降码过程必须保持的核心语义关系 |
|---|---|
| **结构化控制流 → 控制流图（CFG）** | 分支条件求值顺序、词法标签跳转目标、循环回边语义与最终结果值交付 |
| **模式匹配 → 判别树与解构** | 匹配臂优先级、成功路径变量绑定、失败回退路径以及守卫表达式副作用次序 |
| **闭包 → 代码体与捕获环境** | 捕获来源绑定、捕获求值次序、仿射（`Once`）所有权状态与环境清理时机 |
| **资源操作 → 具体移动、复制与清理** | 已确立的所有权转移责任、部分移动追踪及所有正常/异常出口路径上的逆序 `Drop` |
| **错误处理 → 结果判别与传播** | 原始错误结果值与载荷完整性、外层与内层 `expr! { ... }` 的精确捕获顺序 |
| **效应处理 → 所选效应控制 ABI** | 效应操作身份、动态处理范围、直接返回或 continuation 恢复及退出清理顺序 |
| **Intrinsic → 目标特定操作** | 紧接 `.as(T)` 声明的显式输出类型，以及目标内存、控制流与数值异常契约 |

上述矩阵规定的是**必须守住的语义责任**，并不强制所有后端采用完全相同的 pass 数量或一成不变的全局 pass 顺序。相互依赖的转换必须显式声明并交付前置条件；如果后端为了编译速度将多个降码 pass 融合执行，也必须逐项证明每一条不变量在融合后依然成立。

### IIR 多通道降码拓扑

由于 IIR 保持结构化与高层次特性，不同目标后端可以在通过统一 IIR 验证器后按需选择最契合的降码路径：

```mermaid
flowchart TD
    IIR["已通过入口验证的具体实例 IIR"]
    V["安全等级与规格终检（safe / unsafe / verified）"]
    IIR --> V
    V --> H1["开发期极速原生 / Cranelift 后端（低延迟机器码）"]
    V --> H2["发布期 CFG → SSA → LLVM 后端（-O2/-O3 深度优化）"]
    V --> P1["异构管线投影后端（GPU / 加速器目标验证与专用代码生成）"]
    V --> S1["程序合成与代数优化通道（BitVec / 张量 / 匹配自动机）"]
    S1 --> H2
    S1 --> P1
```

### 与类型替换同步转换及 SSA 边界

在执行变量重命名、代码块移动、循环变换或闭包环境封闭时，转换器必须**同步更新受影响表达式与类型引用中的 `substitution` 和 `EnvironmentPlan`**。特别是在构造控制流汇合点（如 `if/else` 合并或 SSA φ-节点构造）时，绝不能仅仅因为两个分支上的运行时依赖类型本体位宽相同（例如两个都是 32 位整数字段的 `Sensor`）就把它们强行合并为一个值——必须同步保留分支与操作环境的对应关系，或在接口不允许异构依赖汇合时明确拒绝。

下表列出常见中低层优化/降码变换对 `TypeRef` 替换与环境计划的同步维护要求：

| 中层变换操作 | 对局部绑定与值的影响 | 必须同步执行的替换与环境维护 |
|---|---|---|
| **SSA 构造（Mem2Reg / φ 插入）** | 单一局部槽拆分为多个版本化 SSA 值 | 将旧局部 binder 映射到对应支配 SSA 值；不同依赖身份禁止跨分支合成单 φ |
| **函数内联（Inlining）** | 被调函数形参与局部变量并入调用者槽位 | 对被调体全部 `TypeRef` 执行无捕获替换组合，同步平移 `EnvironmentPlan` 槽位与字段投影 |
| **闭包环境封闭（Closure Conversion）** | 外部局部绑定转为环境结构体字段 | 将捕获的运行时依赖路径重写为从环境结构体对应字段读取 |
| **标量替换（SROA）** | 聚合局部槽拆分为独立标量槽 | 精确折叠字段序号（如 `pair.right`）到对应标量槽，绝不误指同类型兄弟字段 |

需要 SSA 形式的后端（如 LLVM 或 Cranelift 通道）应在 IIR 入口验证完成之后再自行构造 SSA 形式，并把旧局部绑定与新 SSA 值之间的对应关系准确带入运行时依赖描述；而能够直接消费高级结构化 IR 的后端（如某些 GPU/加速器投影或专用合成后端）则可直接基于 IIR 开展工作，但最终都必须完成目标操作与物理表示的独立核验。

### 交付检查矩阵与回归验收

在对外发布二进制、对象文件或异构产物之前，编译器必须逐项通过最终交付门禁（详细后端桥接与缓存恢复协议见[宿主后端与产物交付](../pipeline-projection/backends-and-artifacts.md)）：

| 交付门禁项 | 正例通过标准 | 典型拒绝例 |
|---|---|---|
| **类型与阶段闭合** | 所有类型 comptime 计算已完成；合法范式头保真；零未决推断变量 | 残余未求值 `defer` 类型混入 IIR |
| **环境与依赖有效** | 所有 runtime 依赖项均由有效绑定或交付计划解释，投影与取址语义完整 | 悬空运行时依赖环境或非法跨身份汇合 |
| **错误与效应 ABI 分离** | `!E T` 走结果值判别传播，`#op R` 走所选效应控制 ABI | 混淆错误返回与 continuation 恢复或破坏清理顺序 |
| **目标操作与安全等级** | 实际依赖闭包内全部 helper 与 intrinsic 均受目标支持，安全等级义务闭合 | 目标后端不支持的 intrinsic 或未通过 `verified` 义务 |
| **产物完整性与接口兑现** | 导出与投影入口严格兑现公开类型接口，产物可完整验证与缓存恢复 | 后端擅自改写前端已确立的类型计算或 ABI 布局 |

IIR 与代码交付的验收套件应同时涵盖六类正例与三类核心拒绝例，回归验收应核查每一步转换所依赖与交付的语义契约，而不是只机械比对生成的某几行特定汇编文本：

- **正例集**：
  1. 结构化循环（`while` 含可变局部状态，验证非 SSA 进入与后续正确降码）；
  2. 捕获闭包（验证捕获绑定顺序、环境分配消除与清理责任保真）；
  3. 运行时依赖类型（验证内联、重命名与析构路径上的 `substitution` 和 `EnvironmentPlan` 同步更新）；
  4. 原生错误处理（验证 `!E T` 值传播与 `expr! { ... }` 消除不涉及 continuation 捕获）；
  5. 直接效应处理（验证 `#op R` 与 `expr# { ... }` 在所选控制 ABI 下的请求、返回与恢复语义）；
  6. 管线投影入口（验证目标能力校验、intrinsic 输出类型保真与宿主接口兑现）。
- **拒绝例集**：
  1. 携带未完成 `defer` 或未决推断变量的类型实例企图越过 IIR 入口验证；
  2. 存在悬空运行时依赖环境或非法跨依赖身份汇合的控制流合并；
  3. 目标投影后端不支持的 intrinsic 或宿主专属操作混入目标实际依赖闭包。
