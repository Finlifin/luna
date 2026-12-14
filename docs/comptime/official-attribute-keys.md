# Flurry 官方属性键集中规范

## 规则

1. **统一前缀**：所有 Flurry 官方保留属性键（由编译器各阶段、标准库或官方宏系统识别与消费的键）**必须以 `__flurry_` 开头**，禁止引入无 `__flurry_` 前缀的官方属性键（如 `packed`、`abi`、`flurry_macro_kind` 等）。
2. **禁止裸附 key（含定义作用域内的 `.id expr` configuration），必须包装在 `attrs` 中**：
   - 定义作用域内的 `configuration`（`.id expr`，如结构体内的 `.packed true`）使用的是裸键语法；因此官方属性**不再使用定义作用域 `.id expr`（configuration）或 `^{ key: value }` 裸对象形式直接定义或附着**。
   - 所有官方属性必须通过 `attrs` 包的公开常量或 `pure comptime fn` 构造器（如 `^attrs.abi(.c)`、`^attrs.packed.byte`、`^attrs.packed.bit`、`^attrs.comptime_phase`、`^attrs.effects.direct_passing`、`^attrs.metadata(...)`、`^attrs.stable_since(...)`）对外暴露，避免在社区中形成直接依赖裸键名或用 `.id expr` 拼写官方属性的习惯。
   - 只有 `library/attrs/` 的内部实现模块与编译器对应的属性消费者允许引用 `__flurry_*` 内部键名。
3. **与普通用户数据区分**：除 `__flurry_*` 官方保留前缀外，属性系统对用户自定义元数据与领域属性完全开放，可直接附着非 `__flurry_*` 顶层键对象并按顶层键合并保留；`^attrs.metadata({ ... })` 仅作为可选辅助包装，不强制所有自定义属性经其封装。

---

## 官方属性键集中登记表

> 新增任何官方属性键前，必须先在本表登记，并在 `library/attrs/` 提供公开包装入口。

| 规范内部键名 | `attrs` 公开包装入口 | 值域 | 消费方与现状 |
| --- | --- | --- | --- |
| `__flurry_stable` | `attrs.version.stable()` / `attrs.stable()`（`attrs.prelude`） | `bool` | 声明稳定标记 |
| `__flurry_stable_since` | `attrs.version.stable(.since = v)`、`attrs.version.stable_since(v)`（`attrs.prelude`） | `str` | ABI `type_id` 规范版本锚点（[type_id.md](../type/type_id.md)） |
| `__flurry_experimental` | `attrs.version.experimental` / `attrs.experimental`（`attrs.prelude`） | `bool` | 标记实验性 API / 协议表面 |
| `__flurry_deprecated` / `__flurry_deprecated_reason` / `__flurry_deprecated_since` | `attrs.version.deprecated(.reason = ..., .since = ...)`（`attrs.prelude`） | `bool` / `?str` | 标记弃用 API 及其替代说明与起始版本 |
| `__flurry_enum_base_type` | `attrs.layout.base_type(T)` | `Type` | pattern / discrete-tag enum 的底层表示基类型（`configuration` 仅保留给用户键） |
| `__flurry_enum_width` | `attrs.layout.width(bits: usize)` | `usize` | 定宽 pattern enum 的显式总位宽 |
| `__flurry_enum_discrete_tag` | `attrs.layout.discrete_tag` | `bool` | 声明 enum 判别由位模式/常量模式承担，不额外附加 tag |
| `__flurry_enum_dst` | `attrs.layout.dst` | `bool` | 声明跨元素动态大小 pattern enum（DST） |
| `__flurry_comptime_phase` | `attrs.comptime_phase`（`attrs.prelude`） | `bool` | trait 成员阶段检查（单 trait 两相策略中标注 comptime phase 成员） |
| `__flurry_packed_mode` | `attrs.packed.byte`、`attrs.packed.bit`（亦在 `attrs.layout.{byte, bit}` 导出） | `Symbol`（`.byte` \| `.bit`） | 结构体紧凑布局：`byte` 为 `align = 1` 任意 runtime 字段（禁对齐字段指针）；`bit` 为 POD 位打包直降 `BitVec<W>`（`W > 256` 警告） |
| `__flurry_align` | `attrs.layout.align(bytes: usize)` | `usize`（2 的幂，且 `<= 2^29`） | 为结构体、枚举、`newtype` 或结构体字段指定最小对齐字节数（不得与紧凑布局混用，不得使用配置点语法） |
| `__flurry_direct_passing` | `attrs.effects.direct_passing` | `bool` | 零参非 `async` 直接传递效应检查 |
| `__flurry_effect_strategy` | `attrs.effects.stack_strategy(mode: Symbol)` | `Symbol`（`.bounded_pool` \| `.guarded_pool` \| `.inline_frame`） | 效应或函数的栈分配与内联策略声明 |
| `__flurry_abi` | `attrs.abi(name: Symbol)`（`attrs.prelude`） | `Symbol` | 函数调用约定（如 `^attrs.abi(.c)`，含 C wrapper/trampoline 降码） |
| `__flurry_purity` | `attrs.purity.{p0, p1, p2, p3, p4, p5}` | `Symbol`（`.p0` \| `.p1` \| `.p2` \| `.p3` \| `.p4` \| `.p5`） | 运行时函数纯度层级约束（P0–P5 编译期纯度与终止／无 trap 检查） |
| `__flurry_metadata` | `attrs.metadata(data: Object)`（`attrs.prelude`） | `Object` | 用户自定义元数据可选辅助包装 |
| `__flurry_derivation_default` | `attrs.derivation.default` | `bool` | 默认派生策略标记 |
| `__flurry_volatile` | `attrs.mem.volatile`、`attrs.volatile` | `bool` | 易失内存／MMIO 访问控制（`struct`/`newtype`/字段级 `load volatile`/`store volatile` 与纯度 P0 降级） |
| `__flurry_inline_always` / `__flurry_inline_never` / `__flurry_cold` | `attrs.compilation.{inline_always, inline_never, cold}` | `bool` | 热点强制内联、禁止内联与冷慢路径隔离提示 |
| `__flurry_pipeline` / `__flurry_intrinsic_enum` | `attrs.compilation.{pipeline, intrinsic_enum}` | `bool` | 流水线投影声明与目标 intrinsic 枚举标记 |
| `__flurry_quote_fn_template_for_match_arms` | `attrs.quote_fn_template.for_match_arms` | `bool` | 标记无体 `template quote fn` 为 quoted match arm 模板（`use expr` in `match`） |
| `__flurry_quote_fn_template_allow_non_exhaustive_instance` | `attrs.quote_fn_template.allow_non_exhaustive_instance` | `bool` | 允许单条 `quote fn ... (case ...) use template` 实例非穷尽（最终 `match` 仍须穷尽） |
| `__flurry_pattern_stable` | `attrs.pattern.stable` | `bool` | 标记用户 `case` 视图可稳定重复求值／去重并纳入 `pattern_automata` 决策 DAG |
| `__flurry_macro_kind` / `__flurry_macro_variadic` / `__flurry_macro_grammar` | `attrs.macros.{ast, peg, macro3, macro4}` | `Symbol` / `bool` / `str` | 构造宏种类与语法元数据（禁止使用未加 `__` 前缀或裸附的旧键） |
