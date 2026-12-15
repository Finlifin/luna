# 编译策略属性

- `attrs.compilation.intrinsic_enum`：产生 `{ __flurry_intrinsic_enum: true }`，标记由编译器提供表示与行为的内置枚举（仅允许附着在 `enum` 声明上，由 elaboration 的 `__flurry_intrinsic_enum` 属性消费者消费，不再在 AST lowering 中按未解析名称特判）。
- `attrs.compilation.pipeline`：产生 `{ __flurry_pipeline: true }`，标记可由 `meta.compilation.IIR` / `meta.runtime.invoke` 驱动的编译管线回调（仅允许附着在 `comptime fn` 声明上）。
- `attrs.compilation.inline_always`、`attrs.compilation.inline_never` 与 `attrs.compilation.cold`：分别产生 `{ __flurry_inline_always: true }`、`{ __flurry_inline_never: true }` 与 `{ __flurry_cold: true }`，仅允许附着在运行时函数声明或方法上，由 host LLVM 后端映射为 `alwaysinline`、`noinline` 与 `cold noinline`；禁止同时将 `inline_always` 与 `inline_never` 设为真。
- `attrs.compilation.target_feature(features: str)`：产生 `{ __flurry_target_feature: features }`，为单个运行时函数声明启用或禁用目标指令集特性（例如 `"+avx2,+fma"`），由 host LLVM 后端合并到该函数的 `"target-features"` 属性中。
