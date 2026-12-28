# 目标检查与汇编封装

**语言：** [English](../../../../docs/pipeline-projection/target-validation-and-assembly.md) · 简体中文

## Intro

把一个投影入口交给某条编译管线，并不意味着只需检查入口函数本身的几行代码——编译器还必须把该入口**实际使用的全部代码依赖**一并交给同一个目标管线检查。当一个设备 kernel 调用普通 helper 函数时，开发者无需为每个 helper 重复贴上投影属性；但反过来，只要 helper 进入了目标入口的依赖闭包，helper 中使用的类型表示、操作与指令就必须能在该目标上合法执行。

与此同时，Flurry 中的内联汇编封装也统一走 **intrinsic 接口**：

- **包装函数（wrapper）**面向调用者提供清晰的类型签名、编译时目标守卫与安全契约；
- **目标后端**负责校验实际依赖闭包、检查指令与数据表示的合法性，并将合法操作翻译为目标机器代码。

---

## 语法

```text
intrinsic_application -> expr'intrinsic(argument*)
typed_intrinsic_application -> intrinsic_application.as(expr)
inline_if -> inline if expr block (else block)?
```

函数声明、`unsafe` 边界、`comptime` 参数、`inline fn`、`quote fn` 以及属性全部复用[全局语法](../../../../docs/grammar/syntax)。语言层面不引入独立的内联汇编字符串模板产生式。

---

## 正式定义

### 实际依赖闭包

#### 1. 闭包范围覆盖全部实际依赖

当一条 pipeline 验证某个投影入口时，检查对象不仅是入口函数体本身，而是该入口**实际需要的具体实例及其传递依赖闭包**，涵盖：

- 被调用的普通 helper 函数及其泛型/单态化实例；
- 签名与函数体中实际使用的所有类型表示与布局；
- 直接或间接出现的全部 intrinsic 调用。

依赖能否被接受，由目标硬件能力与相应协议共同判定，不能只做入口浅层检查。

#### 2. 复用普通 helper 不污染其原有接口

投影入口沿调用关系使用一个普通 helper，既不要求给所有 helper 都补写相同的投影属性，也不会改变该 helper 面向宿主或其他调用者时原本公开的类型接口。

但需要特别注意：**如果依赖链上遇到另一个已经带有显式投影属性的对象，该对象仍须严格遵守它自己的使用接口**，绝不能因为“同处于某条管线检查中”就将其当作普通函数直接调用。

#### 3. 编译时排除分支与运行时条件分支的界线

| 分支形式 | 未选中分支是否进入目标执行依赖闭包 | 前期静态检查义务 |
|---|---|---|
| `inline if`（编译时条件排除） | **否**（死分支不进入最终目标实例的执行依赖） | 在更早阶段按原语言规则承担的语法与必要静态检查照常完成 |
| `if` / `match`（运行时条件分支） | **是**（所有可能出口均须具备目标合法实现） | 完整类型、资源与目标检查；不能假设某分支在测试中未走到就放行 |

#### 4. 递归、间接调用与运行时服务受目标能力约束

递归调用、函数指针、动态分派接口以及宿主运行时服务（如操作系统 I/O、默认堆分配器或线程调度）在不同目标上可能受限或根本不可用。

特别是当调用目标无法在编译期静态枚举时（例如通过函数指针或动态 trait 对象间接调用），目标后端必须拥有能够支撑该间接调用的明确目标协议；若目标不支持，则必须在目标检查阶段直接报错拒绝，**严禁将宿主 CPU 函数地址直接解释为设备端入口地址**。

### 配置与表示

#### 1. Host 配置与设备配置各司其职

`build` 默认始终描述 host pipeline。宿主侧内联汇编封装（例如 x86-64 AVX2 包装函数）可以直接读取 `build.target.arch` 与 `build.target.features`；而 CUDA 等设备库必须通过包配置（`build.package_metadata`）读取自身目标参数。详细规则见[投影声明与类型接口](declarations-and-interfaces.md)。

#### 2. 编译时目标判断不等于运行时 CPU 探测

在编译时检查 `build.target.features`（例如判断是否启用了 `.avx2`），只代表“当前编译任务是面向带 AVX2 能力的目标构建的”，**不能代替运行时的硬件部署前提检查**。

读取 `build` 不会自动在程序入口插入 `CPUID` 等运行时特性探测逻辑；按 AVX2 目标编译出的二进制产物，在实际部署运行时仍须保证目标机器满足该指令集要求。

#### 3. 静态类型相同不保证目标表示自动合法

即使某个类型在通用类型系统中完全合法，也并不保证每一条目标管线都接受它的底层表示。目标后端必须独立核对实参、局部变量与返回值的具体内存表示、寄存器类别、调用约定，以及跨宿主/设备入口边界的数据交付要求。

### 优化边界

#### 1. 未获契约的 intrinsic 按保守黑盒处理

对于尚未由目标后端识别并赋予明确行为契约的 intrinsic 节点，编译器将其一律视为**未知操作**。除了调用处显式声明的结果类型（`.as(T)` 或 `void`）外，优化器绝不能自行假设它无副作用、不会触发 trap/失败、不会读写指针指向的内存，或可以与前后的内存/控制操作重排。

#### 2. 先识别并取证，再优化

只有当目标后端成功识别操作标签并绑定了明确的控制流、内存读写、同步范围与数值行为契约后，优化器才能依据这些显式契约执行合法变换。

必须明确：**`unsafe` 仅授权调用者使用需要手工维护前提的底层接口，绝不向优化器赠送任何额外的“纯度”或“无副作用”证明**。

#### 3. `inline fn` 与 `quote fn` 均不绕过目标验证

| 封装形式 | 展开语义 | 实参求值 | 对目标验证的影响 |
|---|---|---|---|
| `inline fn` | 仅表达内联优化意图，不保证必定展开 | 按普通函数调用规则各求值一次 | **不取消目标验证**，也不以“优化恰好内联”作为接受前提 |
| `quote fn` | 按语言规则确定性地在调用点接入展开主体 | 按调用规则保留普通实参各求值一次 | **不取消目标验证**，展开后的操作仍须接受完整目标检查 |

`inline fn` 与 `quote fn` 的完整规则见[Inline 与 quote fn](../functions/inline-and-quote.md)。

---

## 常见示例

### 正例 1：检查宿主架构并明确请求标量结果

以下示例使用 `std.asm.x86` 提供的指令标签封装三输入单精度浮点融合乘加（FMA）：

```flurry
use std.asm.x86.*;

unsafe fn fused_multiply_add(a: f32, b: f32, c: f32) -> f32 {
    inline if build.target.arch != .x86_64 {
        meta.compilation.err("fused_multiply_add requires an x86_64 target");
    }

    X86Instructions.fma'intrinsic(a, b, c).as(f32)
}
```

这里需要注意编译时守卫与后端验证的分工：`inline if` 排除了所有非 `x86_64` 的宿主架构，在架构不符时立刻给出可读的编译期错误；但该 `x86_64` 目标是否开启了 `fma` 指令集扩展，仍由目标后端在验证 `X86Instructions.fma` 时把关——上述架构检查本身并没有证明所有 `x86_64` 处理器都具备 FMA 指令。

### 正例 2：向量 load、add、store 的完整数据路径

下面的 AVX2 向量加法示例把 `Vector` 作为显式传入的编译时类型参数（调用者须传入目标库实际支持的 256 位单精度浮点向量类型，本例不为标准库杜撰向量类型名）：

```flurry
use std.asm.x86.*;

unsafe fn add_arrays_avx2(
    comptime Vector: Type,
    xs: *Array<f32, 8>,
    ys: *Array<f32, 8>,
    zs: *Array<f32, 8>,
) {
    inline if build.target.arch != .x86_64 or not (build.target.features.get(.avx2) matches true?) {
        meta.compilation.err("add_arrays_avx2 requires x86_64 with AVX2");
    }

    let left = X86Instructions._mm256_loadu_ps'intrinsic(xs).as(Vector);
    let right = X86Instructions._mm256_loadu_ps'intrinsic(ys).as(Vector);
    let sum = X86Instructions._mm256_add_ps'intrinsic(left, right).as(Vector);
    X86Instructions._mm256_storeu_ps'intrinsic(zs, sum);
}
```

这段数据路径完整展现了 intrinsic 封装的四项要点：

1. **输出类型逐一明确**：两次非对齐装载与一次向量加法均产生向量结果，因此各自紧接 `.as(Vector)`；最后的向量存储不交付值，因此不写 `.as(...)`（类型为 `void`）。
2. **内存访问前提**：调用者须保证 `xs` 与 `ys` 分别指向可读的 8 个已初始化 `f32`，`zs` 指向可写的 8 个 `f32` 空间，且满足 `_mm256_loadu_ps` / `_mm256_storeu_ps` 的有效性与别名契约。
3. **副作用与顺序保留**：两次装载必然发生在存储之前；即使 `_mm256_storeu_ps` 的结果类型为 `void`，后端与通用优化器也绝不能据此删除该存储操作。
4. **表示验证不可跳过**：如果调用者误传入 `Vector = u32`，即便外围普通参数的准备和前端类型检查都通过了，目标操作检查仍会在核对 `_mm256_loadu_ps` 所请求的向量表示时拒绝该实例。

### 正例 3：普通 helper 随入口进入目标检查

```flurry
use cuda;

fn add_values(left: f32, right: f32) -> f32 {
    left + right
}

^cuda.global
unsafe fn add_kernel(left: *f32, right: *f32, output: *f32) {
    output.* = add_values(left.*, right.*);
}
```

`add_values` 的具体实例随 `add_kernel` 自动进入 CUDA 目标检查闭包：

- 目标后端既可以将其编译为设备内部函数调用，也可以合法地将其内联进 `add_kernel`；但目标检查接受该程序**绝不以“优化器恰好把调用内联消掉了”为前提**；
- 假如后续把 `add_values` 修改为调用某个 CUDA 目标不支持的宿主运行时服务（例如宿主文件 I/O），目标验证必须报错，并在诊断中同时标明不受支持的服务以及从 `add_kernel` 到 `add_values` 再到该服务的完整调用链路径。

### 正例 4：用 `quote fn` 确定接入包装主体

```flurry
quote fn fused_multiply_add_expanded(a: f32, b: f32, c: f32) -> f32 {
    unsafe {
        X86Instructions.fma'intrinsic(a, b, c).as(f32)
    }
}
```

使用 `quote fn` 包装底层 intrinsic 时：

- 函数体会确定性地接入调用位置，普通实参 `a`、`b`、`c` 先按标准调用规则各求值一次（避免文本宏式的重复求值）；
- 包装体内部的 `unsafe` 块承接使用该 intrinsic 的权限（前提是该封装对调用者保证所有参数组合在对应目标上均安全，否则封装自身也应标记为 `unsafe`）；
- 目标后端依然会对展开后的 intrinsic 节点执行完整的目标能力与操作数验证。

相比之下，若将同一封装写成 `inline fn`，仅表达优化器的内联倾向，不能据此依赖“某次优化必定完成展开”。

### 拒绝例 1：运行时分支藏匿不支持的操作

```flurry
use cuda;
use std.asm.x86.*;

^cuda.global
unsafe fn invalid_branch_kernel(use_x86: bool, output: *f32) {
    -- 编译错误（CUDA 目标检查拒绝）：即使运行时永远传入 use_x86 = false，
    -- 运行时 if 分支中的 X86Instructions.fma 仍属于目标实例的必需依赖
    if use_x86 {
        output.* = X86Instructions.fma'intrinsic(1.0, 2.0, 3.0).as(f32);
    } else {
        output.* = 5.0;
    }
}
```

与 `inline if` 不同，运行时 `if` 的两个分支都进入目标依赖闭包；编译器不会假设 `use_x86` 在测试中恒为 `false` 就放行包含非法指令的分支。

### 拒绝例 2：以不合法类型表示实例化向量包装

```flurry
unsafe fn invalid_vector_instantiation(
    xs: *Array<f32, 8>,
    ys: *Array<f32, 8>,
    zs: *Array<f32, 8>,
) {
    -- 目标检查拒绝：u32 不符合 _mm256_loadu_ps / _mm256_add_ps 的 256 位向量表示契约
    add_arrays_avx2(u32, xs, ys, zs);
}
```

### 正例 5：编译时目标守卫隔离不同架构分支

与运行时 `if` 不同，`inline if` 允许在同一份源码中按宿主目标架构安全隔离不同平台的汇编封装，被排除的死分支不会进入最终目标依赖闭包：

```flurry
use std.asm.x86.*;

unsafe fn arch_guarded_fma(a: f32, b: f32, c: f32) -> f32 {
    inline if build.target.arch == .x86_64 and (build.target.features.get(.fma) matches true?) {
        X86Instructions.fma'intrinsic(a, b, c).as(f32)
    } else {
        -- 非 x86_64 或未启用 FMA 时回退到普通标量乘加路径
        a * b + c
    }
}
```

在 `aarch64` 目标上构建时，`inline if` 的真分支被编译时排除，因此 `X86Instructions.fma` 不会进入 `aarch64` 的目标依赖闭包，不会触发跨架构指令报错；而在开启 `.fma` 的 `x86_64` 目标上则进入硬件指令路径并接受完整目标验证。

### 拒绝例 3：依赖闭包中混入另一个投影声明的直接调用

即使两个函数都面向同一个 CUDA 管线，如果被调用者自身也带有 `^cuda.global`（仅提供宿主启动接口，不提供设备内部普通函数调用协议），在另一个 kernel 中直接调用它同样违反接口契约：

```flurry
use cuda;

^cuda.global
unsafe fn leaf_kernel(output: *f32) {
    output.* = 1.0;
}

^cuda.global
unsafe fn caller_kernel(output: *f32) {
    -- 编译错误：leaf_kernel 是独立投影入口，必须遵守其自身接口，不能当作普通 helper 直接调用
    leaf_kernel(output);
}
```

如果一段逻辑需要被多个 kernel 内部复用，应直接将其写为普通 helper 函数（不加 `^cuda.global`），由闭包收集器自动纳入目标验证。

### 拒绝例 4：共享 helper 间接引入设备不支持的宿主运行时服务

考虑一个同时在宿主和设备侧被引用的普通 helper：如果该 helper 内部调用了仅在宿主操作系统环境可用的服务（例如标准输出打印），宿主侧调用完全合法，但当 CUDA kernel 的依赖闭包追踪到该 helper 时，目标检查必须拒绝并保留完整调用链路：

```flurry
use cuda;
use std.prelude.*;

fn log_and_add(left: f32, right: f32) -> f32 {
    println("adding values");
    left + right
}

-- 宿主侧调用：合法，走 host pipeline
fn host_compute(a: f32, b: f32) -> f32 {
    log_and_add(a, b)
}

-- 设备侧投影入口：CUDA 目标检查拒绝，诊断需指出 println 及 add_with_log -> log_and_add 调用链
^cuda.global
unsafe fn add_with_log(left: *f32, right: *f32, output: *f32) {
    output.* = log_and_add(left.*, right.*);
}
```

这也印证了前文规则：**同一个普通 helper 的合法性按目标管线分别判定**——它在宿主侧合法，不会使设备侧跳过检查；它在设备侧因依赖宿主服务被拒，也不会反过来破坏宿主侧的普通函数接口。

### 目标验证检查清单

对于依赖闭包中的每一个具体实例，目标管线必须按维度逐项完成校验：

| 检查维度 | 检查内容 | 违规后果 |
|---|---|---|
| 类型与内存表示 | 实参、局部变量、返回值及聚合字段的位宽、对齐、地址空间与调用约定 | 目标检查拒绝，报告不兼容类型及来源实例 |
| Intrinsic 合法性 | 操作标签声明身份、操作数个数与类别、常量立即数与目标特性开关 | 目标检查拒绝，定位调用处及 `.as(T)` |
| 间接调用与动态分派 | 函数指针与动态接口是否具备当前目标支持的间接调用协议 | 缺乏目标协议即拒绝；严禁直接把宿主地址当设备入口 |
| 递归与栈资源边界 | 目标是否支持递归调用及动态栈增长，或是否在实例化期产生无限派生 | 超出目标能力或实例化限额时报告清晰诊断 |
| 宿主运行时服务 | 是否间接依赖操作系统 I/O、宿主线程调度或默认宿主分配器等设备不可用服务 | 报告不受支持服务以及从投影入口到该服务的完整调用链 |

### 拒绝条件速查

| 情形 | 预期结果 |
|---|---|
| Intrinsic 标签不受当前 pipeline 支持 | 目标检查阶段拒绝并报编译错误 |
| 向量 `load` 漏写 `.as(Vector)`，却试图将其结果传给向量 `add` | 前端类型检查失败（无法从 `void` 取得所需向量） |
| `.as(T)` 请求了该操作协议不支持的类型表示（如给 AVX2 向量装载传入 `u32`） | 目标检查阶段拒绝并报编译错误 |
| 运行时条件分支中包含目标不支持的操作或运行时服务 | 目标检查阶段拒绝，不能因另一分支可执行而放行整个实例 |
| 间接调用（如函数指针、动态接口）缺少目标可用的调用协议 | 目标检查阶段拒绝并报编译错误 |
| 已通过静态检查的 `unsafe` 操作在运行期收到不满足前提的地址或数据 | 按该操作的运行时契约处理（由调用者承担 `unsafe` 责任） |

---

## 与 Rust / Zig / C / C++ 的关键差异

| 对比对象 | 原生机制特点 | Flurry 的处理方式 |
|---|---|---|
| Rust 与 Zig 的 inline assembly | Rust `asm!` 与 Zig `asm` 在汇编模板中显式声明寄存器操作数、修饰符及其他汇编约束（参见 [Rust inline assembly](https://doc.rust-lang.org/reference/inline-assembly.html)、[Zig assembly](https://ziglang.org/documentation/master/#Assembly)）。 | Flurry 以结构化的目标指令标签形成 intrinsic 节点，封装函数直接使用普通参数类型、编译时 `inline if` 目标判断以及 `quote fn` 展开机制。 |
| GNU C/C++ extended `asm` | 依靠操作数约束字符串与 `clobber` 列表（如 `"memory"`、`"cc"`、具体寄存器名）告知编译器汇编片段的输入、输出及破坏范围（参见 [GNU extended asm](https://gcc.gnu.org/onlinedocs/gcc/Extended-Asm.html)）。 | Flurry 的目标后端必须显式获取该 intrinsic 标签的行为契约（控制、内存、同步、破坏范围）后才能据此优化；外围的 `.as(T)` 返回类型接口**不承担** clobber 声明的职责。 |

---

## 运行时实现设计引导

1. **保持真实数据依赖与存活期**：
   目标代码生成对装载（load）、算术（add/fma）和存储（store）必须严格兑现源程序确立的数据依赖链。寄存器分配器可以复用已经死亡的临时值的物理寄存器，但绝不能在输入值尚未消费完毕前提前覆盖承载该输入的寄存器或栈槽。
2. **严守跨执行域的调用协议**：
   跨执行域的工作流转只能通过对应库的加载、参数编码与启动接口发生。宿主普通函数调用、设备内部 helper 调用以及宿主启动设备 kernel 三者各自采用完全不同的调用协议；仅仅通过位转换或强转去改写地址的位表示，无法在不同执行域的调用协议之间完成合法切换。
3. **同步操作须维护完整范围与参与者契约**：
   对于线程块屏障、warp 级洗牌或跨设备栅栏等具有同步要求的操作，后端不仅要发出对应机器指令，还必须维护其同步作用域与参与者集合前提（例如不能把屏障移动到条件分支内部导致部分线程永久阻塞）。后端附着在指令上的优化元数据必须足以判定某次移动、复制、合并或删除是否合法，而不能只保留一个不透明的“机器指令名”。

---

## 编译器实现引导

### 建立实际依赖闭包

目标检查阶段围绕每个投影入口构造受检闭包（以下为内部算法示意，并非公开 `meta` 库 API）：

```text
pending = [projected_entry_instance]
visited = {}
while pending is not empty:
    item = pop(pending)
    if item in visited:
        continue
    add item to visited
    check_target_representation_and_calling_contract(item)
    for dependency in required_dependencies(item):
        if dependency is an ordinary concrete instance:
            push dependency to pending
        else:
            check_target_protocol(dependency)
    check_intrinsics(item)
```

实现该遍历过程时必须满足三项工程不变量：

1. **完整实例身份去重**：`visited` 集合中的实例身份必须包含所有影响代码生成结果的泛型替换实参、编译时参数值与目标配置输入；**绝不能**仅按源声明的函数名字去重不同单态化实例（例如 `add_arrays_avx2<Vec8f>` 与 `add_arrays_avx2<u32>` 必须分别检查）。
2. **显式区分复杂度与终止性**：对于已经形成的有限依赖图，图遍历本身可在 `O(V + E)` 次节点与边访问内完成；但泛型/编译时实例化与逐操作目标验证的开销另计。对于可能在实例化过程中不断派生新实例的无限递归，编译器必须设置独立的递归深度/资源限额诊断，不能指望 `visited` 集合自动保证终止。
3. **非普通依赖走目标协议校验**：当 `dependency` 不是普通具体函数实例（例如间接函数指针调用、动态接口分派、外部运行时服务或另一个投影声明）时，必须通过 `check_target_protocol` 验证目标是否支持对应接入方式。

### 保留证据再优化

- **分阶段放开优化权限**：在目标后端识别某个 intrinsic 之前，IR 节点上始终保留最保守的行为摘要（假设可能读写任意可达内存、可能产生不可消除的外部观察、不可随意重排）。目标识别与校验成功后，再替换为具有明确语义的目标 IR 节点，或为原节点附加完整的优化契约。
- **逐性质核验变换前提**：任何中后端优化在移动、合并、复制或删除节点前，都必须核查它真正依赖的性质，不能混淆不同维度的事实——**无内存写入不等于无控制流/同步效果**，**无输出值（`void`）不等于可删除**。
- **可追溯的跨依赖诊断**：当依赖闭包中发现不受支持的操作、类型表示或运行时服务时，诊断记录必须同时携带投影入口、逐跳调用边以及失败操作的源码位置。若多个投影入口共享同一个出错的普通 helper，允许只对 helper 主体报错一次，但每个受影响的投影入口都应能清晰追溯到该根因错误；**绝不能**将目标检查失败误报或伪装成“优化器未能成功内联”。

### 包装函数与内联/展开边界验收表

| 验收项 | 预期编译器行为 | 禁止出现的退化 |
|---|---|---|
| `inline if` 排除的非本架构分支 | 不进入最终目标依赖闭包 | 因死分支含其他架构指令导致跨平台构建失败 |
| 运行时 `if` 含非法目标指令 | 目标检查阶段报错拒绝 | 因某测试路径未执行该分支而放行 |
| 同一泛型包装以合法与非法 `Vector` 实例化 | 分别按完整实例身份检查，合法通过、非法拒绝 | 按函数声明名去重导致跳过第二次检查 |
| 共享普通 helper 调用设备不支持的运行时服务 | 诊断同时指出该服务与从投影入口出发的完整调用链 | 误报成“优化未能内联”或仅报无上下文的内部符号错误 |
| `quote fn` 包装带副作用的实参 | 展开时保留普通实参各求值一次并完整检查目标指令 | 文本宏式重复求值，或跳过目标操作验证 |
