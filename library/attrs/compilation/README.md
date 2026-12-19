# 编译策略属性

- `attrs.compilation.intrinsic_enum`：产生 `{ __flurry_intrinsic_enum: true }`，标记由编译器提供表示与行为的内置枚举（仅允许附着在 `enum` 声明上，由 elaboration 的 `__flurry_intrinsic_enum` 属性消费者消费，不再在 AST lowering 中按未解析名称特判）。
- `attrs.compilation.pipeline`：产生 `{ __flurry_pipeline: true }`，标记可由 `meta.compilation.IIR` / `meta.runtime.invoke` 驱动的编译管线回调（仅允许附着在 `comptime fn` 声明上）。
- `attrs.compilation.project(protocol)`：产生 `{ __flurry_pipeline_projection: protocol }`，将 `fn`、`static` 或 `mod` 路由至指定编译投影协议与目标域（遵守接口先行契约，同声明互斥路由报 `E8301`）。
- `attrs.compilation.inline_always`、`attrs.compilation.inline_never` 与 `attrs.compilation.cold`：分别产生 `{ __flurry_inline_always: true }`、`{ __flurry_inline_never: true }` 与 `{ __flurry_cold: true }`，仅允许附着在运行时函数声明或方法上，由 host LLVM 后端映射为 `alwaysinline`、`noinline` 与 `cold noinline`；禁止同时将 `inline_always` 与 `inline_never` 设为真。
- `attrs.compilation.target_feature(features: str)`：产生 `{ __flurry_target_feature: features }`，为单个运行时函数声明启用或禁用目标指令集特性（例如 `"+avx2,+fma"`），由 host LLVM 后端合并到该函数的 `"target-features"` 属性中。遵守 DR-0017 安全契约：编译器按当前目标架构白名单校验全部特性名（未知或跨架构特性报编译错误）；函数本身可为安全 `fn`，但当调用点不满足 `callee.features ⊆ caller.features ∪ target.baseline_features` 时须在 `unsafe { ... }` 块中调用；禁止将需要额外特性的函数安全转换为普通安全函数指针；禁止与 `attrs.compilation.inline_always` 同时使用，且后端跨不兼容特性边界抑制内联。
