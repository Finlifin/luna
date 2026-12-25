# CMTT 代码组装 (`library/meta/code`)

`library/meta/code/` 提供已类型检查的 CMTT quoted code 元数据模型、不可伪造的实时代码句柄、纯接口契约校验器与强类型代码片段组合原语，并通过 `library/meta/lib.fl` 在 `meta` 根导出（与 `meta/reflection`、`meta/definitions` 约定一致）。严格遵守两阶段、rank-1 上下文、每段 quote 至多一个 splice，以及不把 `quote fn` 当作 `comptime fn` 的边界。

## 架构分层：实时代码片段 vs 纯接口契约

1. **不可伪造的实时句柄（带 `private struct Seal {}`）**：
   - `CodeBinding<T>`：仅由编译器或 `meta` 包内 `mint_live`（基于已校验的 `bindings.*` intrinsic）构造，无公开 `new` / `from_live` 构造器。支持 `as_expr(self) -> ExprCode<T>`、`into_any(self) -> CodeBinding<Any>`、`tuple_elem(self, index)`、`tuple_elem_as(self, index, Elem)` 与 `BindingType(self)`。
   - `ExprCode<T>`：保留静态结果类型 `T` 的实时表达式代码句柄，每个实例均对应真实编译器 `BodyFragment`（消除 `raw_session == 0` 半真实态）。提供：
     - `ExprCode<T>.from_quoted(code)`：包装 `< Γ |- T >` 并在编译期核验实际结果类型与 `T` 一致；
     - `ExprCode<T>.from_closed(code: < |- T >)`：直接从闭合代码类型推导 `T`；
     - `ExprCode<T>.bind(self, port, binding: CodeBinding<U>) -> ExprCode<T>`：绑定端口并保持静态类型 `T`；
     - `ExprCode<T>.select(flag, when_true, when_false) -> ExprCode<T>`；
     - `ExprCode<T>.into_any(self) -> ExprCode<Any>`（用于 `TuplePatternSlot` 等异构拼接边界）与 `interface(self) -> CodeInterface`。
   - `meta.patterns` 中的 `PatternInput`、`MatchPreparation`、`TuplePatternPrefix<S>` 同样通过私有 `PatternSeal` 封闭，且 `MatchPreparation.bind(ExprCode<T>) -> CodeBinding<T>`、`try_bind(ExprCode<?T>) -> CodeBinding<T>`、`check(ExprCode<bool>) -> void` 均保持强静态类型。
2. **纯编译期接口契约检查器（`CodeInterface`）**：
   - `CodeInterface`、`CodeContext`（别名 `Context`）、`ContextEntry`、`Substitution`、`SubstitutionMap`、`PatternCode`、`ArmCode`、`CodeInterfaceSummary` 负责纯接口层的 rank-1 上下文弱化、端口重绑定、模式导出变量消除与组合契约检查，绝不伪造 `raw_session == 0` 的 `ExprCode<T>` 壳对象。
   - 配套接口组合子：`assert_expr_code`、`assert_closed_expr`、`code_sequence`、`code_let`、`code_if`、`code_match`、`code_loop` 全部作用在 `CodeInterface` 上并返回 `!CodeErr CodeInterface`。
3. **实时 CMTT 片段组合原语（`combinators.fl`）**：
   - `compose_seq(first: First, second: Second) -> Second`：串联两个实时代码片段并保留目标类型 `Second`；
   - `compose_branch(cond: Cond, then_branch: Branch, else_branch: Branch) -> Branch`：组合条件与双分支并保留统一分支类型 `Branch`；
   - `compose_sequence(stmts: List<Stmt>) -> Stmt`：按序折叠非空语句片段列表（空列表触发编译期错误）；
   - 闭合表达式代码组合：`keep_expr`、`select_expr`、`first_expr`、`last_expr`、`count_exprs`；
   - `Any` 证据转发：`keep`、`select_any`；`Type.FromCode(witness: CodeWitness) -> Type`。

## 阶段与边界说明

- `CodeInterface` 已定义并导出于 `library/meta/code/types.fl`；合并至 `library/meta/lib.fl` 顶层导出列表后可直接通过 `meta.CodeInterface` 引入，在此之前亦可通过 `meta.CodeInterfaceSummary.expression(...).to_interface()` 或 `ExprCode<T>.interface()` 获取并使用。
- `TuplePatternView` 实时会话校验依赖编译器 `bindings.*` intrinsic（`code_wrap_expr_raw`、`code_bind_port_raw`、`tuple_pat_prep_*` 等），由 `Seal` / `PatternSeal` 静态阻断用户构造伪造句柄。
