# `verification` — 程序验证与内存规格内置包

`verification` 是 Flurry 的程序验证与规格层内置包，位于严格无环的 sysroot DAG 第二层：

```text
attrs <- verification <- builtin <- meta <- build <- std
```

`verification.prelude` 属于默认自动导入的五个内置 prelude 之一（不向 `verification` 自身注入），因此 `builtin`、`meta`、`build`、`std` 以及用户包可直接使用其中的内存视图、效果与回调契约原语。

## 模块划分

- [`bindings.fl`](bindings.fl)：集中绑定层，唯一合法地承载原始编译器符号 `.MemoryView'builtin`、`.MemoryEffect'builtin`、`.bool'builtin`、`.str'builtin`、`.usize'builtin` 以及 `.mem_*'builtin`。
- [`memory.fl`](memory.fl)：
  - `AsCell` 协议及对 `MemoryView`、`*T`、`str`、`?T` 的内置实现；
  - 六种原子内存效果（`read`、`write`、`kill`、`move`、`connect`、`system`）及组合子（`modify`、`empty_effect`、`empty_view`、`union_view`）；
  - HO-DOSL 两大核心视图关系原语 `sub_view`（$a \subseteq b$）与 `separated`（$a \perp b$）；
  - 纯库 `spec fn` 语法糖 `reach_subset(value, bound)`（`= sub_view(value'reach, bound'reach)`）与 `reach_static(value)`（`= sub_view(value'reach, .immortal)`）；
  - 低层地址视图辅助 `ptr_from_addr`、`spec_ptr_cast`。
- [`contracts.fl`](contracts.fl)：高阶回调契约谓词 `repeatable` 与 `nonescaping_args`（在 HO-DOSL 中统一归约至 `CallSpec` 子契约检验）。

## 与 `builtin.protocols.resources` 的职责边界

- `Once`、`Linear`、`Clone`、`Copy`、`Drop` 属于核心值语义与清理协议，继续归属 `builtin.protocols.resources`；
- 内存视图、内存效果、视图格关系与高阶行为规格统一归属 `verification`，并作为未来 IIR `verified` 层 OSL + 分数权限证明库的共享基底。
