# 现阶段所有 Runtime ABI 梳理报告（2026-11-21）

> 调研者：hydrogen（仅分析与梳理；依据 `compiler/luna/src/host/llvm.rs`、`compiler/luna/src/host/llvm/*.rs`、`compiler/luna/src/host/llvm/platform.ll`、`compiler/iir/src/`、`development/layout-and-call-abi.md` 及 `docs/` 核对实际已实现与未接通边界）

## 1. 总体定位与现状边界

现阶段 `luna` 的唯一实际机器后端是 **LLVM host 后端**（`compiler/luna/src/host/llvm.rs`），默认将整张 `iir::Package` 发射为单个 LLVM IR 模块（`define internal` 内部函数 + 入口包装 `@main`），仅面向 **64 位 x86_64 Linux 宿主**（`platform.rs` 显式校验 `target_os = "linux"`、`target_arch = "x86_64"`、`pointer_bits == 64`）。

> 关键边界：当前绝大多数数据布局与调用约定属于 **LLVM host 后端私有实现 ABI**，尚未形成全目标公共 ABI；`attrs.abi(.c)` 等外部调用约定虽已有属性构造器，但降码消费者**尚未接通**，普通编译会显式拒绝带 `abi` 属性的函数。

---

## 2. 数据表示与类型布局 ABI（`host/llvm.rs::Ty`）

`repr_at`（`compiler/luna/src/host/llvm.rs:235-330`）在节点预算与深度上限（128）内将 IIR `Term` 映射为 LLVM 物理类型 `Ty`：

| 语言 / IIR 类型 | 物理 `Ty` | LLVM IR 表示 | 说明与约束 |
| --- | --- | --- | --- |
| `void` / 空元字段 | `Unit` | `void`（返回）／ `{}`（字段槽） | 字段中的零大小单位占 `{}`，不省略逻辑字段索引 |
| `bool` | `Bool` | `i1` | 依赖 LLVM target 合法化，不等于字节存储规范 |
| `u8`..`u128` / `i8`..`i128` / `usize` / `isize` | `Int(bits, signed)` | `i{bits}`（`i0` 为 `{}`） | `usize`/`isize` 由 `TargetData.pointer_bits()` 确定 |
| `f16` | `Float16` | `half` | 直接面向半精度格式，避免经 `f32` 二次舍入 |
| `bf16` | `BFloat16` | **`i16`** | **传输与存储使用 `i16`**，仅在算术处转 `bfloat`，防止传值改写 signaling NaN |
| `f32` / `f64` | `Float32` / `Float64` | `float` / `double` | 标准 IEEE 754 |
| `str` / `Symbol` | `String` / `Symbol` | **`{ ptr, i64 }`** | 胖指针（UTF-8 数据指针 + 字节长度）；相等性按字节内容比较，不比地址 |
| `*T`（任意数据指针） | `Pointer` | **`ptr`**（opaque pointer） | **薄指针**：不展开 pointee 递归布局，访问时由 IIR 逻辑类型提供布局 |
| `struct` / `Tuple` / `Record` | `Record` / `PackedRecord` | `{ T0, T1, ... }` / `<{ T0, T1, ... }>` | `^attrs.layout.packed` 生成 `<{ ... }>`（align = 1），禁止对其字段取对齐指针 |
| `newtype` | 透传底层表示 | 同底层 `representation` | 保留独立名义身份与资源检查，物理布局透明 |
| `?T`（原生可选类型） | `Optional(T)` | **`{ i1, T }`**（`T=Never` 时 `{ i1, {} }`） | `zeroinitializer` 为 absent；`i1 true` 为 present；嵌套 `?T` 保留每层标签 |
| `!E T`（闭合错误行） | `ErrorResult` | **`{ i32, T_ok, E_0, E_1, ... }`** | 索引 0 为 `i32` 标签（0 = 成功载荷，1..k = 各错误分支）；**逐分支平铺**（非 union 复用） |
| 普通 `enum`（无Payload） | `Enum` | `i32` | 私有 `u32` discriminant（`0..N-1`） |
| 普通 `enum`（带Payload） | `Enum(aggregate)` | **`{ i32, {F...}, {F...}, ... }`** | 标签 `i32` + 各 variant 的 `{ fields }` 平铺，未做空间重叠优化 |
| 定宽 `enum`（`encoding`） | `Enum(width)` | `i{width}` | 按位宽打包，各 variant 含 `(fixed_value, fixed_mask)` 与位段 `(start, Ty)` |
| 符号 `enum`（`symbol_encoding`） | `Enum(symbols)` | **`{ ptr, i64 }`** | 直接存 UTF-8 字节与长度，无整数 discriminant |
| 无捕获纯函数指针 | `FunctionPointer` | `ptr` | — |
| 捕获闭包 `%c fn(...)` | `Closure(fields)` | **`{ ptr, { env... }, [state_count x i1] }`** | 函数指针 + 捕获环境 struct + 前序状态位图（跟踪已移动/部分初始化的捕获槽） |
| Trait 对象 / 模板身份 | `TemplateIdentity` | `i64` | 局部模板表的索引标签（非裸机器函数指针） |
| `lift T`（仅编译期） | 无 | 拒绝降码 | 纯编译期依赖载体，禁止进入 runtime 表示 |

---

## 3. 函数调用、环境传递与全局状态 ABI

见 `compiler/luna/src/host/llvm.rs:2635-2770`：

1. **函数可见性与调用约定**
   - 所有内部函数发射为 `define internal <ret> @flurry_<idx>(<args>)`，使用 LLVM 默认 C/fast 内部调用约定。
   - **参数顺序**：
     1. 显式 runtime 参数：`%arg0, %arg1, ...`（`Unit` 跳过）
     2. **运行时依赖环境参数（`env_parameters`）**：`%env0, %env1, ...`（例如 `Vec`/`String`/`Box` 的 `quote .allocator: lift *A` 以薄 `ptr` 或值直接作为隐式尾随参数传入，**零容器本体存储开销**）
     3. 闭包外部清理环境槽（`ext_env`）：`ptr %ext_env0, ...`
     4. 效应参数（`bind_effect_parameters`）：见第 4 节
2. **Thread-Local 运行时控制与失败状态**
   - 当 `checked == true` 时，模块注入两个 TLS 全局变量：
     - `@flurry_failed = internal thread_local global i1 false`：前置条件／断言／运行时守卫失败标志，由 `@flurry_check_failure()` 检查并触发 `@llvm.trap()`。
     - `@flurry_effect_control = internal thread_local global ptr null`：效应非局部返回／控制转移槽。
3. **宿主入口 ABI（`@main`）**
   - `product_main`（`entry.rs:4-52`）为开发期打印包装：要求入口函数无参数、无 `env_parameters`、无效应；调用 `@flurry_entry()` 或 `@flurry_<root>()` 后打印结构体/返回值并调用 `@flurry_output_finish()` 返回 `i32` 退出码。
4. **C ABI 边界（`^attrs.abi(.c)`）**
   - **未实现**：当前仅能在前端构造与合并属性，LLVM 后端与驱动尚未接通 `extern "C"` 包装层、C 调用约定与效应空行隔离。

---

## 4. 代数效应与错误处理 ABI

1. **错误结果 `!E T`（`host/llvm/errors.rs`）**
   - 不使用栈展开或异常表，完全通过值返回 `{ i32, T_ok, E_0, ... }` 传递。
   - 行子类型扩展（`Conversion::Embed`）按 `tag` 分支重新打包到目标错误行的对应槽位，无恢复 continuation。
2. **跨函数代数效应（`host/llvm/effects.rs:405-460`）**
   - **Direct 效应（`Abi::Direct`）**：向被调函数追加一对参数 `(ptr %effect{i}_entry, ptr %effect{i}_env)`（即 handler 函数指针 + 捕获环境指针）。
   - **DirectPassing 效应（`Abi::DirectPassing`）**：若满足零参数且无指针数据签名（`data_passing_signature`），**直接在安装点求值并将结果值 `%effect{i}` 按值传入**，无需回调指针。
   - **Captured Continuation（`catch continuation` / 池化栈后端）**：跨函数捕获与恢复的栈池 ABI 在当前 LLVM host 后端**尚未接通**（`effects.rs:88-92, 439` 明确拒绝非 `Direct`/`DirectPassing` 的处理器）。

---

## 5. 平台与运行时原语 ABI（`host/llvm/platform.ll`）

面向 `x86_64` Linux libc 的内部适配层（`i64` 返回约定：非负为成功结果，负值为 `-errno`；`read_byte` 返回 `256` 表示 EOF）：
- **I/O / 文件**：`@write`、`@read`、`@open`、`@close`、`@unlink`、`@getpid`、`@memchr`（路径通过 `flurry_linux_path` 在栈上做 4096 字节上限与内嵌 NUL 校验，不转义或截断；错误即时读取 `@__errno_location()`）。
- **内存分配**：`@posix_memalign`（`flurry_linux_alloc`）与 `@free`（`flurry_linux_dealloc`）。
- **缺失平台 ABI**：macOS / BSD / Windows、非 `x86_64` 架构、网络／进程／时钟／线程同步 syscall 包装均尚未实现。
