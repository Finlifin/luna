# 投影声明与类型接口

**语言：** [English](../../../../docs/pipeline-projection/declarations-and-interfaces.md) · 简体中文

## Intro

在 Flurry 中，一个声明在源码里的**书写形状**与它向外围程序暴露的**使用接口**可以解耦。例如，一个 GPU kernel 既需要具名形参列表，又需要用普通语句与表达式编写计算主体，因此用 `fn` 语法书写最为自然；然而当宿主程序使用这个 kernel 时，宿主并不想按本地 CPU 调用约定直接跳转进这段代码，而是需要一个可被类型系统校验的目标入口描述与配套的启动配置。

**投影属性**负责在声明端与使用端之间建立正式契约：

- 在前端与类型检查阶段，使用者首先依据投影协议拿到清晰、可验证的**公开类型接口**；
- 在编译与后端阶段，目标管线再基于声明主体及其实际依赖，交付严格符合该接口的目标代码与入口符号。

这种分离带来两项直接的工程收益：

1. **前后端解耦**：宿主代码的类型检查、泛型实例化与错误定位不依赖于目标机器码生成是否已经完成；
2. **接口强锚定**：宿主侧的启动参数校验与设备端入口的参数编码绑定在同一份协议接口上，彻底消除手写 FFI 包装或 `void**` 数组带来的签名漂移。

---

## 语法

```text
attributed_definition -> ^expr definition
attribute -> ^expr
extended_application -> expr { (property | expr)* }
property -> id: expr
```

各语法成分均复用 Flurry 现有核心文法（详见[全局语法](../../../../docs/grammar/syntax)与[函数调用与返回](../functions/calls-and-returns.md)）：

- **声明主体**：投影声明的参数列表、`where` 子句、返回类型与函数体完全沿用常规函数语法；
- **属性解析**：像 `^cuda.global` 这样的属性表达式遵循常规名称解析、导入与可见性规则，不依赖硬编码的专用关键字；
- **协议解释**：属性求值后得到的编译时对象承载投影配置，由所选管线协议负责解释；
- **结构化启动调用**：宿主侧类似 `cuda.launch_kernel { kernel: ..., gridDim: ..., args: ... }` 的写法复用通用的扩展应用（`extended_application`）与属性键值对（`property`）语法。

---

## 正式定义

### 声明接口与主体

#### 1. 公开类型接口的构造前提

投影协议依据以下三类确定输入提供公开类型接口：

1. 声明经过类型检查的完整签名（形参类型、返回类型与子句约束）；
2. 已求值的投影属性对象；
3. 该协议显式声明所需的编译时输入（例如目标库配置或静态元数据）。

这一过程可以触发正常的类型查询与编译时计算依赖（如解析类型别名或计算常量宽度），但**不要求完整的目标代码生成先完成**。

#### 2. 后端交付必须兑现公开接口

目标后端最终生成的设备入口符号、参数布局编码、共享内存配置以及结果/状态交付协议，必须与前端先行公开的类型接口保持严格一致。

编译器**严禁**出现“两张皮”行为——绝不能让同一次声明在宿主类型检查阶段先以接口 A 通过校验，随后在后端代码生成时又根据目标实现细节暗中将其替换为不兼容的接口 B。

#### 3. 源主体形参不是默认宿主 ABI

源主体中的形参仅说明目标计算逻辑所需的输入数据，**不会自动成为宿主平台的普通函数调用 ABI**。以 CUDA kernel 为例：

- 宿主代码不能直接以 `add_kernel(left, right, output)` 替代库的启动接口；
- 对该声明取引用或取得入口句柄，也绝不会自动获得普通宿主函数指针的调用资格。

#### 4. 普通函数接口必须由协议显式授予

对目标入口的宿主包装、模块加载、参数编码、任务提交与完成等待，均由对应的目标库接口定义。

并非所有投影声明都禁止普通函数调用——某个投影协议（例如针对特定 CPU 向量指令集扩展或自定义调用约定的代码生成管线）完全可以向使用者公开普通函数调用接口。但这项能力**必须由所选协议明确授予**，而不能仅仅因为声明的表面写法是 `fn` 就默认推断出来。

### Kernel 与实参的类型联系

#### 1. 通过模式匹配约束锚定入口与参数

CUDA 等异构库可以利用 `Kernel` 类型的参数描述在编译期精确校验启动实参。例如，在启动配置类型中要求类型参数 `F` 满足：

```text
requires F matches cuda.Kernel<A, Any, any>
```

同时令配置结构体中的 `args` 字段具有类型 `A`。通过同一个类型变量 `A`，类型系统将“被启动的设备入口形参列表”与“宿主侧实际准备好的实参集合”牢牢绑定在一起。

#### 2. 占位符 `Any`/`any` 不擦除具体类型与约束

在 `cuda.Kernel<A, Any, any>` 中，`Any`（匹配任意类型）或 `any`（匹配任意值）仅表示该位置的参数在当前约束中不施加额外限定。它们**绝不会**：

- 把 `F` 退化为可以任意调用的无约束动态类型；
- 削弱或取消 `A` 对 `args` 字段的类型匹配约束；
- 覆盖 `F` 自身携带的其他真实类型信息。

`cuda.Kernel` 各个位置参数的具体语义归属于 CUDA 库的公开接口契约。

#### 3. 拓展变参收集严格遵守参数 elaboration 协议

当库的启动接口借助拓展变参或结构化参数收集机制来构造 `args` 时，必须完整遵循既有的[参数 elaboration](../functions/parameter-elaboration.md)协议：

- 每个实参的归属槽位、命名匹配与默认值填充按标准调用规则解析；
- 每个运行时实参的**求值次数（恰好一次）**与**求值顺序（严格按源顺序）**保持不变；
- 协议与库检查逻辑**绝不能**为了校验 kernel 签名而对任何普通运行时实参执行二次求值。

### Host 配置与目标库配置

| 配置来源 | 默认描述对象 | 是否随投影属性自动切换 | 返回类型形态 | 典型用途 |
|---|---|---|---|---|
| `build`（含 `build.target`） | **Host pipeline**（编译宿主程序的管线） | **否**（始终保持宿主语义） | 宿主构建上下文结构 | 宿主架构守卫、宿主内联汇编、宿主条件编译 |
| `build.package_metadata("<pkg>").features` | 指定包（如 `"cuda"`）的显式构建特性 | 按包名显式寻址 | 显式类型查询（返回 `?T`） | 读取目标设备架构、计算能力、专用后端开关 |

本节确立四条不可违背的配置语义边界：

#### 1. Host pipeline 不是“构建机本身”的别名

`build` 默认描述的是编译宿主程序所面向的 host pipeline。在交叉编译场景（例如在 x86-64 Linux 开发机上为 ARM64 宿主 + NVIDIA GPU 构建程序）中，host pipeline 指的是 ARM64 宿主编译管线，而不是“恰好正在运行编译器的那台 x86-64 开发机”。

#### 2. 投影不暗中劫持 `build.target`

将一个函数投影到 CUDA 或其他异构管线，**绝不会**导致该函数体或被其调用的普通 helper 中的 `build.target` 隐式变为描述该设备。需要读取目标设备配置时，必须显式访问 `build.package_metadata`，并按库定义的类型取出对应 feature。

#### 3. 包元数据读取受构建实例规则约束

包元数据的读取严格受[构建实例规则](../code-organization/builtin-packages.md#build-上下文的定义端绑定与宿主目标分离)约束。一个普通 helper 不会仅仅因为被某个带投影属性的入口调用或内联，就偷偷改读调用者的一份动态全局配置；配置读取的来源始终具有词法与构建实例层面的确定性。

#### 4. 已完成的编译时查询不得被后端事后重解释

凡是已经由编译时表达式求得的数值（例如某次对宿主类型布局或大小的编译时查询结果），在后续所有编译阶段都必须按其原有语义使用。

- 目标后端**不能**把一次已经完成的布局查询事后重新解释成另一个设备端结果；
- 若设备逻辑确实需要设备专属的布局、对齐或能力信息，必须从对应的设备目标接口显式查询，而不能把默认的 `build` 查询当作设备查询；
- 设备端实际表示与先行公开类型接口之间的一致性，由目标合规检查负责把关。

### 失败边界

| 触发条件 | 发生阶段 | 预期结果与诊断归属 |
|---|---|---|
| 投影属性的值不符合所选协议的结构或回调类型要求 | 属性求值 / 协议接入 | 报告**编译错误**，不降级为普通函数 |
| 宿主代码按普通函数调用一个不提供宿主调用接口的 kernel | 前端类型检查 | 报告**编译错误**（即使在 `unsafe` 内） |
| 启动配置中的 `args` 与 kernel 参数接口类型不匹配 | 前端类型检查 | 报告**类型检查失败** |
| 必需的目标包配置缺失、非法或不受目标后端支持 | 库配置检查 / 目标后端 | 由相应库或后端报告**编译诊断** |
| 目标后端产出的代码或符号无法兑现已公开的类型接口 | 后端验证 / 产物发布 | 判定**编译任务失败**，禁止发布产物 |

**缺省配置显式化原则**：当可选配置查询（例如 `features.get(.target_arch, cuda.config.TargetArch)`）得到 `null` 时，`null` 明确表示“未显式指定配置”，与某个具体的架构值截然不同。是否允许缺省、以及缺省时采用什么默认目标值，完全由对应库的接口契约决定；**编译器绝不能在遇到 `null` 时悄悄探测并填入当前运行机器的硬件配置来补齐**。

---

## 常见示例

### 正例 1：一个普通 helper 被目标主体使用

普通辅助函数无需为了供设备 kernel 调用而重复添加设备端属性：

```flurry
use cuda;
use cuda.prelude.*;

fn add_values(left: f32, right: f32) -> f32 {
    left + right
}

^cuda.global
unsafe fn add_kernel(left: *f32, right: *f32, output: *f32) {
    output.* = add_values(left.*, right.*);
}
```

这里有两点关键语义：

- `add_values` 不必重复标记为 `^cuda.global` 或专用设备标记；它自动进入 `add_kernel` 实际需要的依赖集合，能否在该目标上合法执行由 CUDA pipeline 在目标检查阶段统一验证；
- 如果宿主程序中的其他函数也调用 `add_values`，宿主侧依然按普通函数接口使用它，两种执行域互不干扰彼此的公开类型接口。

### 正例 2：用配置类型表达 kernel 与参数的联系

下面定义一个教学用启动配置结构体 `LaunchConfig`，字段采用标准 `snake_case` 命名。它用于清晰说明类型系统如何通过 `where` 与 `requires` 约束关联 kernel 与实参，并不替代真实 CUDA 库的 `LaunchConfig` API：

```flurry
struct LaunchConfig
where
    F,
    A,
    requires F matches cuda.Kernel<A, Any, any>,
{
    kernel: *F,
    grid_dim: Tuple<u32, u32, u32>,
    block_dim: Tuple<u32, u32, u32>,
    args: A,
    shared_mem_bytes: u32 = 0,
}

fn take_arguments(config: LaunchConfig<F, A>) -> A
where
    F,
    A,
    requires F matches cuda.Kernel<A, Any, any>,
{
    config.args
}
```

在该定义中：

- `kernel` 与 `args` 共用类型约束中的同一个类型参数 `A`；
- 任何收集或构造 `LaunchConfig` 的协议都必须在类型检查期产出满足 `F matches cuda.Kernel<A, Any, any>` 的配置实例；
- 类型系统绝不允许先传入一个任意元组作为 `args`，再寄希望于设备运行时碰巧读懂其二进制布局。

### 正例 3：显式读取 CUDA 包配置并处理缺省分支

当编译时逻辑或库封装需要了解 CUDA 目标架构时，显式从 `"cuda"` 包的元数据中读取，并按原生可选类型 `?T` 分支处理：

```flurry
use cuda;

comptime {
    const features = build.package_metadata("cuda").features;
    const arch: ?cuda.config.TargetArch = features.get(.target_arch, cuda.config.TargetArch);
}
```

如果某个库接口要求必须显式配置 `.target_arch`，可以在编译时显式诊断 `null` 分支：

```flurry
use cuda;

pure comptime fn require_cuda_arch() -> cuda.config.TargetArch {
    const features = build.package_metadata("cuda").features;
    features.get(.target_arch, cuda.config.TargetArch) match {
        arch? => arch,
        null => meta.compilation.err("cuda package requires explicit target_arch feature"),
    }
}
```

在此过程中：

- `arch` 保持为按 CUDA 库给出的配置类型读取的可选值；
- `build.target` 的默认宿主含义丝毫未变；
- 缺失配置时的处理策略完全由消费该配置的库接口显式决定。

### 拒绝例 1：普通宿主调用不能替代启动

接续第一个示例，下面是有意展示的编译期拒绝例：

```flurry
unsafe fn invalid_host_call(left: *f32, right: *f32, output: *f32) {
    -- 编译错误：add_kernel 通过 ^cuda.global 投影，未提供宿主直接调用接口
    add_kernel(left, right, output);
}
```

`unsafe` 绝不会把一个设备入口变成可以直接调用的宿主函数。正确的宿主启动方式见[总览中的常见示例](index.md#常见示例)。

### 拒绝例 2：属性结构不符合投影协议

如果给声明附加了一个字段值类型不符合管线接入协议的属性对象，编译器在协议接入阶段直接报错：

```flurry
-- 拒绝例：__flurry_pipeline_projection 字段值不是合法的管线回调协议对象
^{ __flurry_pipeline_projection: 42u32 }
unsafe fn bad_projection_attr(output: *f32) {
    output.* = 1.0;
}
```

编译器绝不会静默忽略无法识别或类型错误的投影回调，也不会在出错时偷偷退化为普通宿主函数继续编译。

### 拒绝例 3：启动配置 `args` 与 kernel 参数接口不匹配

接续 `LaunchConfig` 示例，下面的调用试图把 `(left, output)` 二元组传给要求三个 `*f32` 参数的 `add_kernel`，会在前端类型检查阶段直接被拦截：

```flurry
unsafe fn invalid_launch_arity(left: *f32, output: *f32) -> !CudaErr void {
    -- 类型检查失败：add_kernel 匹配 cuda.Kernel<Tuple<*f32, *f32, *f32>, Any, any>，
    -- 但 args 的类型为 Tuple<*f32, *f32>，不满足同一类型参数 A 的绑定要求
    cuda.launch_kernel {
        kernel: add_kernel,
        gridDim: (1u32, 1u32, 1u32),
        blockDim: (1u32, 1u32, 1u32),
        args: (left, output),
    }!;
}
```

### 拒绝例 4：把宿主 `build.target` 误当设备配置

在 CUDA kernel 或其依赖的 helper 中读取 `build.target.arch`，得到的仍然是**宿主平台架构**（例如 `.x86_64` 或 `.aarch64`），而非 GPU 架构：

```flurry
use cuda;

-- 误用示意：这里读到的是 host pipeline 的架构，而不是 CUDA 设备架构
comptime fn host_arch_only() -> build.TargetArch {
    build.target.arch
}
```

需要查询 GPU 架构时，必须显式读取 `build.package_metadata("cuda").features`，绝不能依赖 `build.target` 自动切换。

### 跨阶段交互矩阵

| 交互问题 | 权威行为 | 常见误区（禁止） |
|---|---|---|
| 宿主侧仅类型检查 `launch_kernel` 是否需要等待 PTX/SASS 生成？ | **不需要**；仅依赖 `projection_interface` 产出的公开类型接口 | 强制阻塞前端等待后端生成目标机器码 |
| 同一普通 helper 被宿主和设备共同调用 | 各自独立实例化与检查；不污染宿主公开接口 | 强迫给 helper 补写设备属性，或把 helper 从宿主接口中剥离 |
| `args` 中传入带副作用的表达式（如 `prepare_buf()`） | 按[参数 elaboration](../functions/parameter-elaboration.md)仅求值一次 | 为检查 kernel 类型对实参表达式重复求值 |
| 包元数据中未配置 `.target_arch` | `features.get(...)` 返回 `null`，由 CUDA 库决定缺省或报错 | 编译器悄悄探测本机 GPU 型号替用户填值 |
| 编译时已在宿主层求得 `size_of` 数值 | 数值语义固定；设备表示合规性由目标检查独立验证 | 后端把已完成的编译时查询值事后改写成另一个值 |

---

## 与 Rust / Zig / C / C++ 的关键差异

| 对照机制 | 语义与工程差异 |
|---|---|
| CUDA C++ 的 kernel 与启动配置 | CUDA C++ 通过专用语言扩展（`__global__`、`<<<...>>>`）同时表达入口与启动语法；Flurry 将通用属性 `^expr` 与库的常规调用协议连接起来，不把单一厂商的异构语法硬编码进核心文法。[CUDA kernel](https://docs.nvidia.com/cuda/cuda-programming-guide/02-basics/writing-cuda-kernels.html) |
| C/C++ 使用 CUDA Driver API | Driver API（如 `cuLaunchKernel`）允许显式加载模块入口并传递 `void**` 参数数组，但参数类型对齐主要靠人工或外部代码生成维护；Flurry 的配置类型可以在类型系统内直接把入口参数描述与 `args` 的类型关联起来。[CUDA Driver API](https://docs.nvidia.com/cuda/cuda-driver-api/group__CUDA__EXEC.html) |
| Rust、Zig 的普通函数指针 | Rust 的 `fn(...)` 指针与 Zig 的函数指针描述的是对应平台的常规函数调用接口，不能直接充当 Flurry 意义下的设备入口协议；在 Rust/Zig 中异构编程通常借助外部设备编译工具链与配套运行时库完成。[Rust 函数指针](https://doc.rust-lang.org/reference/types/function-pointer.html)、[Zig 函数](https://ziglang.org/documentation/master/#Functions) |

---

## 运行时实现设计引导

启动库（例如 CUDA 运行时绑定包）在实现宿主到设备的调用路径时，必须遵循自身公开的接口契约，依序完成以下五个步骤：

1. **定位目标入口**：在当前有效的设备、上下文或已加载模块中，取得与目标声明精确匹配的设备入口句柄。
2. **编码已求值实参**：按照该入口公开的参数接口，把宿主侧已经完成求值的实参编码为目标参数缓冲区，并核对值表示、字节对齐与目标地址空间约束。
3. **交付执行配置**：将网格维度、线程块维度、动态共享内存字节数、流/队列及其他显式启动属性传递给设备驱动。
4. **提交并报告状态**：提交设备工作，并严格按接口约定交付提交期错误（如 `!CudaErr`）、异步工作句柄或同步完成状态。
5. **维护完成边界与资源责任**：保证在规定的设备完成边界之前，仍被设备工作引用的缓冲区、上下文和句柄不被提前释放；待完成边界确认后，再结束对应的资源责任。

以上步骤描述的是**入口与实参类型检查在运行时必须兑现的语义关系**，并不是强制所有异构库采用同一套固定的函数签名。不同库可以自由选择同步阻塞接口或显式异步工作对象，但二者各自的返回语义、错误处理与资源清理边界绝不能混用。

---

## 编译器实现引导

### 属性接入

投影属性本质上是普通编译时表达式：编译器先按常规名称解析与作用域规则解析属性表达式，并求值得到对应的 `Object`。像 `^cuda.global` 这样的库封装属性，本质上是将所选的管线回调编码进编译器协议约定的属性字段中。下面展示了与 `^cuda.global` 等价的显式底层写法：

```flurry
^{ __flurry_pipeline_projection: cuda.pipelines.global }
unsafe fn add_kernel_explicit(left: *f32, right: *f32, output: *f32) {
    output.* = left.* + right.*;
}
```

编译器接入投影属性时必须遵守以下三项原则：

- 从**已求值的属性对象**中读取回调配置字段，并完整保留属性表达式与目标声明的源码位置（span）用于诊断；
- 严格校验回调对象是否满足管线接入协议的类型与阶段要求；
- **严禁按字面名称启发式派发**：不能因为属性路径的最后一段名字碰巧叫 `global`，就未经协议校验直接选择 CUDA 后端。

### 接口与生成的依赖分离

编译器内部应将“计算公开类型接口”与“执行目标后端代码生成”拆分为两个独立的查询入口（以下为内部实现伪代码，并非公开的 `meta` 库 API）：

```text
projection_interface(declaration):
    attributes = checked_attributes(declaration)
    protocol = select_projection(attributes)
    signature = checked_signature(declaration)
    interface = protocol.interface(signature, attributes, required_inputs)
    check_interface_is_a_valid_type_description(interface)
    return interface

generate_projection(declaration):
    interface = projection_interface(declaration)
    body = instantiated_body_with_recorded_dependencies(declaration)
    result = invoke_pipeline(body, interface, explicit_configuration)
    check_delivery_matches(interface, result)
    return result
```

实现时须守住两条底线：

1. `projection_interface` 中显式声明依赖的正常编译时输入（`required_inputs`）不能被随意跳过或缓存穿透；
2. `generate_projection` 消费 `interface` 并通过 `check_delivery_matches` 核验后端交付物，但绝不允许代码生成反过来修改或覆写已经被宿主程序使用的 `interface`。

### 配置来源与增量失效

- **按来源隔离记录**：编译器必须分别记录每一次 `build` 查询所属的构建实例，以及每一次显式读取的包元数据来源。Host pipeline 配置与目标库配置分别归档；绝不能因为某个函数带有投影属性，就将其内部全部 `build` 查询一并替换为设备配置。
- **精确缓存键与失效**：一旦包元数据、投影属性或公开接口发生变化，必须使实际依赖它们的类型检查结果与后端产物全部失效。仅凭进程内内存 handle 相同、源码文件路径相同或后端名称字符串相同，都不足以证明两次编译任务语义等价。

### 检查成本与失败诊断

- **接口检查成本可控**：计算公开接口的时间与空间成本应仅取决于声明签名、投影属性与实际读取的元数据规模；编译器绝不应为了回答“某处启动调用的实参是否匹配 kernel 类型”而无条件扫描或触发整个目标后端的代码生成。
- **分层精确诊断**：接口查询环（循环依赖）、目标配置计算失败、实参类型不匹配以及后端代码生成失败必须分别报告独立、清晰的诊断信息，并同时关联投影属性位置、入口声明位置与宿主调用位置，方便开发者迅速定位根因。

### 常见诊断归因对照表

| 失败类型 | 诊断主位置 | 附带上下文位置 | 禁止的误导行为 |
|---|---|---|---|
| 投影属性协议不合法 | 声明前的 `^expr` 属性 | 被修饰的声明头 | 忽略属性并退化为普通宿主函数 |
| 宿主直接调用设备 kernel | 宿主调用表达式 | kernel 声明与 `^expr` 属性 | 允许在 `unsafe` 中跳过接口校验 |
| 启动配置 `args` 类型不匹配 | `launch_kernel` 的 `args` 字段 | kernel 形参列表与配置 `where` 约束 | 报模糊的后端编码错误而非前端类型错误 |
| 接口查询形成循环依赖 | 触发循环的查询起点 | 完整声明与属性依赖环路 | 填入占位接口掩盖循环 |
| 后端交付物未兑现公开接口 | 目标后端任务与入口声明 | 先行公开的接口签名 | 静默覆盖前端已经通过的接口类型 |
