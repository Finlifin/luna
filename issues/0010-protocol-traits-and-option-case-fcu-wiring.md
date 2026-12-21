# Issue 0010: `OptionCase`、Pattern 协议 Trait 与参数协议 Trait 在纯 FCU 中的接线缺口

- **Status**: Resolved — closed per triage #490 (completed/superseded legacy tracker; no open scope remains)
- **日期**：2026-12-11
- **基线提交**：`ad6e7eb2`（`dev`）
- **背景**：按作者设计新增了 `builtin.OptionCase` 零开销可选 niche 协议及其全零判空默认派生产生器（`builtin.deriving.option_case.all_zero_null`），并已接入 `NonNull<T>`、`std.ffi.c.Ptr<T>`、`std.ffi.c.ConstPtr<T>`，同时修复了 `library/language-items.conf` 中残留的旧 `*_impl` 路径。全仓盘点显示，库侧所有 Pattern 协议 trait 与参数协议 trait 均已定义，但纯 FCU 编译器（`compiler/fcu_*`）尚未接通以下协议分发。

---

## 一、`OptionCase` 零开销 `?T` Niche 协议（新增）

- **库侧已落地**：
  - `library/builtin/protocols/patterns.fl`：`pub trait OptionCase`（并在 `library/language-items.conf` 登记 `option-case-protocol = builtin.protocols.patterns.OptionCase`）。
  - `library/builtin/protocols/deriving/option_case.fl`：`^attrs.derivation.default pub derive fn all_zero_null for OptionCase`（内存全 0 为 `null`，任一字节非 0 为 `some`）。
  - `library/builtin/mem/non_null.fl` 与 `library/std/ffi/c.fl`：已为 `NonNull<T>`、`c.Ptr<T>`、`c.ConstPtr<T>` 提供 `impl OptionCase`。
- **编译器待补齐**：
  1. **Trait 内抽象 `case` 成员声明**：当前 `compiler/parse/src/items.rs:2360` 要求 `case` 必须带 `= expr` 或 `{ block }`，不支持在 `trait OptionCase` 中声明抽象 `case some(...) -> ?Self;`。
  2. **`?T` 零开销 niche 布局与代码生成**：当 `T :- OptionCase` 时，`?T` 应省略外层判别 tag（`size_of(?T) == size_of(T)`），构造 `null` 调用 `option_case_null()`，匹配 `v?` / `null` 调用 `option_case_is_some` / `case some`，从而令 `?c.Ptr<T>`、`?c.ConstPtr<T>`、`?NonNull<T>` 与 C 可空指针 8 字节 ABI 直接互通。

---

## 二、Pattern 协议 Trait（库已定义，纯 FCU 均未接通）

以下协议均已在 `library/builtin/protocols/patterns.fl`（及 `library/meta/patterns/`）声明并登记于 `library/language-items.conf`，但在 `compiler/fcu_elab` / `compiler/fcu_iir` 中尚无调用点：

| 协议 Trait | 用途与已有实现 | FCU 缺口 |
|---|---|---|
| `ListPatternView` / `StableListPatternView` | `[a, b, ...rest]` 自定义容器列表匹配 | 仅内建 `Slice`/`Array`/`Tuple`，未走协议分发与 `Stable*` 决策 DAG 去重 |
| `ListPatternViewEndless` / `StableListPatternViewEndless` | 无限流/惰性序列 `[a, ...rest]` 前缀匹配 | 未接通 |
| `RangePatternView` / `StableRangePatternView` | `lo..hi` / `lo..=hi` 自定义类型范围模式 | 仅内建标量范围，未走协议分发 |
| `ConcatPatternView` / `StableConcatPatternView` | `prefix ++ rest` / `rest ++ suffix`（`str` 已有两相 `impl`） | 未接通 |
| `MapPatternView` / `StableMapPatternView` | 开放键值映射模式（`meta.Map` 已有 `comptime impl`） | 未接通 |
| `StructPatternView` / `StableStructPatternView` | 固定 schema 虚拟字段结构模式 | 未接通 |
| `TypePatternView` | 编译期类型视图匹配 | 未接通 |

---

## 三、参数协议 Trait（库已定义，纯 FCU 仅部分接通）

| 协议 Trait | 库定义位置 | FCU 现状与缺口 |
|---|---|---|
| `VariadicCollector` | `builtin/protocols/ops.fl` | 下标 `SpaceApply`（`exprs.rs:7767`）已接通；普通函数变参在 `fcu_tyres/calls.rs` 仅支持单变参，双变参报 `AmbiguousVariadicTarget` |
| `ExtendedVariadicCollector` | `builtin/protocols/ops.fl` | `meta.Object` 与 `meta.Map` 已有 `comptime impl`，但 FCU 无 `extended_variadic_*` 路由与分发（直接阻塞 `c.StaticLink` / `c.DynamicLink`） |
| `TryVariadicCollector` | `builtin/protocols/ops.fl` | `std.collections.Vec` 已有 `impl`，FCU 无 `try_variadic_*` 分发 |
| `ImplicitPassing` | `builtin/protocols/implicit_passing.fl` | `__caller__`/`__module__`/`__package__`/`__file__`/`__line__` 的 `impl` 均已就绪，FCU 无任何调用点 |
