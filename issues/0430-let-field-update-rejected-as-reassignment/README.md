# 0430 Stage‑0 将 let 的字段写入误判为整值重赋

**已修复**。在 x86‑64 Linux 上，修复前的 Stage‑0 对下列代码的第 5 行报告 E2261，
要求把 `cell` 声明为 `var`。同一程序由 `compiler-neo` 的 Stage‑1 执行返回 42。

```flurry
struct Cell { value: i32, }

pub fn main() -> i32 {
    let cell = Cell { value: 1i32 }
    cell.value = 42i32;
    cell.value
}
```

[现行绑定契约](../../docs/resource-management/bindings.md#let-不冻结对象) 允许在满足对象契约时更新字段。
直接写 `cell = Cell { value: 42i32 }` 仍须拒绝。

[Stage‑0 的赋值检查](../../compiler/fcu_elab/src/exprs.rs) 现在从左值解析到闭包捕获都保留赋值路径。
局部对象的字段可以按对象契约写入，整值重赋仍要求可变绑定。索引与观察模式的限制保持不变。
[嵌套字段回归](../../compiler/luna/tests/fcu_abi_traps_bitvec_index_e2e.rs#L451)
覆盖直接写入、复合赋值、闭包更新和整值重赋拒绝。

字段写入还会影响 [运行时依赖的稳定性](../../docs/type/runtime-dependent-type.md#依赖输入)。
更新字段后，基于构造时字段值的来源证明应失效。复现中若改用 `cell.ref.value.* = 42i32`，
Stage‑0 也允许写入，不能单凭 `let` 认定字段保持原值。
