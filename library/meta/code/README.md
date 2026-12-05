# CMTT 代码组装 (`library/meta/code`)

`library/meta/code/` 提供已类型检查的 CMTT quoted code 元数据模型、错误分类与代码证据组合原语，并通过 `library/meta/lib.fl` 在 `meta` 根导出（与 `meta/reflection`、`meta/definitions` 约定一致）。严格遵守两阶段、rank-1 上下文、每段 quote 至多一个 splice，以及不把 `quote fn` 当作 `comptime fn` 的边界。

## 已导出 API（`meta.*`）

- `types.fl`:
  - `CodeErr`：代码组装与证据恢复错误枚举（`InvalidCodeKind`、`MissingProgramBody`、`InterfaceMismatch`、`EmptySequence`、`IndexOutOfBounds`、`UnresolvedContext`、`DuplicatePort`、`ControlEscape`、`MissingBinding`、`DuplicateBinding`、`TypeMismatch`、`MultipleSplicesInQuote`、`ControlFlowEscape`、`EvidenceUnavailable`、`UnsatisfiedLinearResource`、`InvalidPatternArm`）。
  - `CodeKind`：区分 `expression` 与 `pattern` 两类 code 证据。
  - `CodeBinding<T>`、`ContextEntry`、`CodeContext`（别名 `Context`）、`Substitution`、`SubstitutionMap`、`CodeInterfaceSummary`：描述 rank-1 runtime 上下文条目、上下文扩展/弱化/统一、端口同时替换与接口摘要，方法均使用 comptime 值引用 `self`（严禁 comptime 指针）。
  - `ExprCode`、`PatternCode`、`ArmCode`、`CodeWitness`：一等 CMTT 表达式/模式/分支代码描述符，内置上下文弱化、端口重绑定、模式导出变量消除与布尔守卫类型检查。
- `combinators.fl`:
  - `Any` 证据转发与分支选择：`keep(value: Any) -> Any`、`select_any(flag: bool, when_true: Any, when_false: Any) -> Any`。
  - 表达式代码组合：`keep_expr`、`select_expr`、`first_expr`、`last_expr`、`count_exprs`。
  - `Type.FromCode(witness: CodeWitness) -> Type`、`assert_expr_code`、`assert_closed_expr`。
  - 多步骤受检组合子：`code_sequence`、`code_let`、`code_if`、`code_match`、`code_loop`。

## 阶段与边界说明

- 编译器 `parse` 已支持 `!Err < ctx |- T >` 等限定前缀后接 CMTT 上下文代码类型。
- `typealias` 与 `!Err < ctx |- T >` 的完整 elaboration 仍依赖 `compiler/nir/src/types.rs` 新增 `Term::CodeExpr`/`Term::CodePattern` 变体及 `compiler/elaboration` 对应接线；`ExprCode`/`PatternCode` 从原生 `Any` 直接恢复底层程序体同样待该跨 crate 接线补齐后进一步扩展。
