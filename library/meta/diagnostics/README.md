# 生成代码诊断

已提供统一诊断类型与构建接口 (`library/meta/diagnostics/mod.fl`)：`DiagnosticLevel`、`LabelStyle`、`SpanLabel`、`Suggestion`、`FixIt` 与统一的 `Diagnostic`（同时支持流式链式调用 `.primary(...)` / `.secondary(...)` / `.note(...)` / `.help(...)` / `.suggestion(...)` / `.fix_it(...)` / `.with_*` 以及值引用原地更新 `set_code` / `add_*` 与 `.emit()`；`DiagnosticBuilder` 保留为 `Diagnostic` 的兼容类型别名）。

`meta.compilation.{err, warn, note}` 均声明 `implicit __src__: SourceSpan`，自动在调用点锚定源码位置并经由 `builtin.compiler.emit_diagnostic` 接通编译期报错、警告与提示通道；显式锚定位置时可使用 `err_at` / `warn_at` / `note_at` / `emit_at`。完整多 span 渲染细节仍随编译器诊断渲染管线持续扩展。
