# 31. 异构流水线投影与硬件 Intrinsic

**语言：** [English](../../../tutorial/31-heterogeneous-pipeline-projection-and-intrinsics.md) · 简体中文

系统程序经常需要跨越不同执行域——在宿主编排代码中发射 GPU 计算核函数，或在可移植库内部直接生成特定架构的 SIMD 与同步屏障指令。Flurry 在不引入任何目标专属表面语法扩展（既没有 `<<<...>>>` 启动语法，也没有基于字符串模板的内联汇编）的前提下解决这两类问题：**流水线投影（pipeline projection）**通过普通带类型属性把声明路由到目标编译后端，**开放 intrinsic** 则使用带显式输出类型的名义枚举标签来表达目标指令。

## 流水线投影：分离公开接口与目标执行域

投影属性（例如基于 `^attrs.compilation.project(protocol)` 构建的 CUDA 库属性 `^cuda.global`）同时向编译器传达两件彼此独立的事：

1. **面向调用方的公开接口**：直接依据声明签名与属性计算得出，使宿主代码在无需等待设备代码生成的情况下就能完成启动调用的类型检查。
2. **目标执行域**：由目标流水线对核函数及其整个具体依赖闭包进行目标合法性检查与代码降级。

普通辅助函数被投影核函数调用时，**无需**额外贴上目标专属属性——目标流水线会自动验证核函数可达的每一个具体辅助函数实例，同时完全不干扰宿主侧对该辅助函数的普通调用：

```flurry
use cuda;
use cuda.prelude.*;

pure fn clamp_unit(x: f32) -> f32 {
    if x < 0.0f32 {
        0.0f32
    } else if x > 1.0f32 {
        1.0f32
    } else {
        x
    }
}

^cuda.global
unsafe fn bias_clamp_kernel(input: *f32, bias: f32, output: *f32) {
    output.* = clamp_unit(input.* + bias);
}

unsafe fn submit_bias_clamp(input: *f32, output: *f32) -> !CudaErr void {
    cuda.launch_kernel {
        kernel: bias_clamp_kernel,
        gridDim: (1u32, 1u32, 1u32),
        blockDim: (1u32, 1u32, 1u32),
        args: (input, 0.25f32, output),
    }!;
}
```

在投影声明上写 `fn` 只是描述设备入口的参数列表与实现体，并**不**使该声明成为宿主可直接调用的函数。下面两类错误都会在前端按发布的投影接口直接捕获：

```flurry
-- 编译期错误 1：设备投影核函数不可在宿主侧直接调用，即使在 `unsafe` 中也不允许。
unsafe fn bad_direct_call(input: *f32, output: *f32) {
    bias_clamp_kernel(input, 0.25f32, output);
}

-- 编译期错误 2：`args` 元组与 `Tuple<*f32, f32, *f32>` 不匹配。
unsafe fn bad_launch_args(input: *f32, output: *f32) -> !CudaErr void {
    cuda.launch_kernel {
        kernel: bias_clamp_kernel,
        gridDim: (1u32, 1u32, 1u32),
        blockDim: (1u32, 1u32, 1u32),
        args: (input, output),
    }!;
}
```

## 目标 Intrinsic：`^attrs.compilation.intrinsic_enum` 与 `'intrinsic`

目标专属指令声明为带有 `^attrs.compilation.intrinsic_enum` 属性的 `enum` 变体（例如标准库中的 [`std.asm.X86`](../../../library/std/asm/x86.fl) 与 [`std.asm.AArch64`](../../../library/std/asm/aarch64.fl)）。每个变体拥有独立的**名义标签身份**——两个不同 `^attrs.compilation.intrinsic_enum` 声明中即便变体拼写相同，也绝不会发生冲突。

调用 intrinsic 必须在 `unsafe` 上下文中使用后缀 `'intrinsic(args...)`，并遵守一条严格的输出类型规则：

- **直接紧接 `.as(T)`**：当指令产生类型为 `T` 的值时，写作 `Tag'intrinsic(args...).as(T)`。
- **省略 `.as(T)`**：当指令不产生值时，其静态类型默认为 `void`。

```flurry
^attrs.compilation.intrinsic_enum
enum Inst {
    fma,
    barrier,
    split_word,
}

unsafe fn hardware_fma(a: f32, b: f32, c: f32) -> f32 {
    Inst.fma'intrinsic(a, b, c).as(f32)
}

unsafe fn sync_threads() {
    -- 未附带 `.as(...)`：静态类型为 `void`，但同步副作用仍完整保留。
    Inst.barrier'intrinsic(0u16);
}

unsafe fn split_u64(value: u64) -> Tuple<u32, u32> {
    -- 多结果指令直接使用已有的聚合类型。
    Inst.split_word'intrinsic(value).as(Tuple<u32, u32>)
}
```

四条规则杜绝 `'intrinsic` 的隐蔽误用：

1. **不做双向输出类型推导**：外围类型标注（如 `let x: f32 = ...` 或函数返回类型）绝不会代替紧接在调用后的 `.as(T)`。只要未紧接 `.as(T)`，该调用的类型就是 `void`。
2. **链式 `.as(...)`**：在 `Inst.fma'intrinsic(a, b, c).as(f32).as(u32)` 中，**第一个** `.as(f32)` 指定该 intrinsic 的输出类型，而**第二个** `.as(u32)` 则是对所得 `f32` 执行的普通值转换。
3. **强制 `unsafe` 边界**：在 `unsafe fn` 或 `unsafe { ... }` 之外调用 `'intrinsic(...)` 会在编译期直接被拒绝，即便标签与类型都完全正确。
4. **对通用优化器不透明**：`void` 绝不意味着“无用死代码”。在目标验证阶段为该操作绑定明确的行为契约之前，通用优化 Pass 不得删除、复制、外提或重排任何 intrinsic 调用。

```flurry
-- 编译期错误 1：缺少 `.as(f32)` 使该 intrinsic 调用的类型为 `void`，而非 `f32`。
unsafe fn missing_output_type(a: f32, b: f32, c: f32) -> f32 {
    let result: f32 = Inst.fma'intrinsic(a, b, c);
    result
}

-- 编译期错误 2：在 `unsafe` 之外调用 intrinsic。
fn missing_unsafe(a: f32, b: f32, c: f32) -> f32 {
    Inst.fma'intrinsic(a, b, c).as(f32)
}
```

## 目标特性、编译期剪枝与运行期 ISA 门禁

Flurry 将三类不同的目标特性问题清晰分开，避免把编译期静态标志与运行期 CPU 探测混为一谈：

| 查询 / 属性 | 作用域与求值时机 | 用途 |
|---|---|---|
| `build.target`（`arch`、`os`、`pointer_bits`、`features`） | 编译期（宿主流水线目标） | 宿主目标静态分派与 `inline if` 剪枝；绝不会被设备投影属性改写 |
| `build.package_metadata("cuda").features` | 编译期（显式依赖包元数据） | 读取设备专属构建配置（返回 `?T`，由库显式处理 `null`） |
| `^attrs.compilation.target_feature("avx2")` | 编译期代码生成 + `unsafe` 调用门禁 | 生成特定 ISA 宿主函数，供运行期 CPU 探测后动态分派 |

编译期 `inline if` 会在目标验证构造依赖闭包**之前**直接裁剪未选中分支。相比之下，运行期 `if` 会把**两条**分支都留在依赖闭包中，因此用运行期 `bool` 守卫当前目标不支持的指令会被目标验证拒绝：

```flurry
pub fn portable_fma(a: f32, b: f32, c: f32) -> f32 {
    inline if build.target.arch == .x86_64 and (build.target.features.get(.fma) matches true?) {
        unsafe {
            Inst.fma'intrinsic(a, b, c).as(f32)
        }
    } else {
        a * b + c
    }
}

-- 在未开启 FMA 的目标上报错：运行期 `if` 的两条分支都会进入目标验证。
unsafe fn bad_runtime_guard(use_hw: bool, a: f32, b: f32, c: f32) -> f32 {
    if use_hw {
        Inst.fma'intrinsic(a, b, c).as(f32)
    } else {
        a * b + c
    }
}
```

当宿主可执行文件需要在基线 CPU 上运行、同时在支持 AVX2 的机器上按运行期探测结果走加速路径时，用 `^attrs.compilation.target_feature("avx2")` 标注专用函数。该函数本身可以保持为安全 `fn`，而任何静态特性集合不包含 `avx2` 的调用方，必须在运行期探测硬件支持后于 `unsafe { ... }` 块中调用它（且不能将其安全转换为普通安全函数指针）：

```flurry
^attrs.compilation.target_feature("avx2")
fn dot_avx2(a: Slice<f32>, b: Slice<f32>) -> f32 {
    -- 使用 AVX2 的向量实现。
    0.0f32
}

fn dot_scalar(a: Slice<f32>, b: Slice<f32>) -> f32 {
    0.0f32
}

fn dot_dispatch(has_avx2: bool, a: Slice<f32>, b: Slice<f32>) -> f32 {
    if has_avx2 {
        unsafe { dot_avx2(a, b) }
    } else {
        dot_scalar(a, b)
    }
}
```

## 宿主 / 设备契约边界与封装函数设计

围绕投影核函数或目标 intrinsic 编写封装接口时，需牢记三条工程规则：

- **`inline fn` 与 `quote fn` 封装**：`inline fn` 传达内联意图并保留普通函数身份；`quote fn` 保证确定性的调用点展开，同时保持每个普通实参只求值一次。**两者都绝不会绕过目标验证**——展开后的每条 intrinsic 与每个可达辅助函数依然由当前目标后端完整校验。
- **宿主与设备元数据隔离**：即使身处 `^cuda.global` 核函数内部，`build.target` 依然描述宿主流水线。设备能力必须始终显式通过 `build.package_metadata("<pkg>").features` 读取。
- **宿主到设备的生命周期契约**：通过启动 API 提交核函数时，调用点处遵守常规的仿射移动与 `Drop` 规则；而缓冲区在异步设备执行完成前的存活期保障与错误路径清理，则明确归属启动库的同步契约。

## 本章要点

- 流水线投影（`^cuda.global` / `^attrs.compilation.project`）将前端接口检查与目标代码生成分离，允许普通辅助函数无需重复标注即可进入核函数的具体依赖闭包，同时禁止宿主侧直接调用设备入口。
- 用 `^attrs.compilation.intrinsic_enum` 声明目标指令标签，并在 `unsafe` 中通过 `Tag'intrinsic(args...).as(T)` 调用（省略 `.as(T)` 时默认为 `void`，不依赖外围类型推导）。
- 用 `inline if` 搭配 `build.target.features.get(.feat) matches true?` 完成编译期目标剪枝，用 `build.package_metadata(...)` 读取设备配置，用 `^attrs.compilation.target_feature(...)` 与 `unsafe` 调用门禁实现运行期 CPU 动态分派。

---

**导航：** [← 30. 渐进契约与 verified 形式化验证](30-progressive-contracts-and-verified-code.md) · [教程目录](README.md) · [32. 工程模式总览与内置包速查索引 →](32-architecture-patterns-and-stdlib-index.md)

**延伸阅读：** [流水线投影总览](../docs/pipeline-projection/index.md) · [投影声明与类型接口](../docs/pipeline-projection/declarations-and-interfaces.md) · [Intrinsic 与输出类型](../docs/pipeline-projection/intrinsics.md) · [目标检查与汇编封装](../docs/pipeline-projection/target-validation-and-assembly.md) · [`std.asm.X86`](../../../library/std/asm/x86.fl)
