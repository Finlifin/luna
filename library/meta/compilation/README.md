# 编译管线接口

已提供基础接口 (`library/meta/compilation/mod.fl`)：`CompileErr`、`SourceLocationInfo`、`TargetCfg`、`FuelCounter`、`cfg()`、`err` / `warn` / `note` / `*_at` / `emit_diagnostic`，以及密封只读 `IIR` 检视接口（`IIR.Func`、`IIR.AccessToken`、`IIR.FuncSnapshot`、`IIR.access` 与 `symbol` / `param_names` / `param_types` / `return_type` / `op_count` / `block_count` / `body_sexpr` / `snapshot` / `emit_artifact`）。编译器仅在 `^attrs.compilation.pipeline` 回调执行窗口内签发并验证 `IIR.Func` 句柄，任务结束后立即撤销句柄，并由 `meta.runtime.invoke` / `invoke_pipeline_tool` 衔接外部后端实现。
