# Issue 0030 · `Type.needs_drop`、`Type.has_niche` 与 `Type.variant_tag_offset_of` 在 `comptime_vm` 中硬编码返回 `false`/`0`，与 runtime 查询结果直接矛盾

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 严重度：High（Comptime vs Runtime Reflection/ABI Inconsistency）。** 按[类型反射与布局](../docs/type/reflection-and-layout.md)，同一目标上对同一类型查询 `Type.needs_drop(T)`、`Type.has_niche(T)` 与 `Type.variant_tag_offset_of(T)` 在编译期常量求值与运行时表达式求值中必须给出完全一致的真实结果。实测发现在 `const` / `comptime` 求值路径中，`Type.needs_drop(HasDrop)`、`Type.has_niche(bool)` 与 `Type.has_niche(*i32)` **全部错误返回 `false`**，而同一源文件的 `main()` 运行时查询返回 `true`！

## 最小原生复现

### R30-A · `Type.needs_drop` 跨阶段分歧（comptime=`false`，runtime=`true`）

```flurry
struct HasDrop { x: i32 }
impl Drop for HasDrop { fn drop(*self) {} }

const CT_DROP: bool = Type.needs_drop(HasDrop);
const CT_INT: bool = Type.needs_drop(i32);

fn main() -> i32 {
    let rt_drop: bool = Type.needs_drop(HasDrop);
    let rt_int: bool = Type.needs_drop(i32);
    (if CT_DROP { 10i32 } else { 0i32 })
        + (if rt_drop { 1i32 } else { 0i32 })
        + (if CT_INT { 100i32 } else { 0i32 })
        + (if rt_int { 200i32 } else { 0i32 })
}
```

- **规范预期**：`CT_DROP == true` 且 `rt_drop == true`、`CT_INT == false` 且 `rt_int == false`，返回 **11**。
- **实际结果**：`check` 通过，O0 与 O2 均返回 **1**（`CT_DROP == false` 而 `rt_drop == true`）。依赖 `inline if Type.needs_drop(T)` 做泛型容器析构跳过优化的标准库代码（如 `Vec<T>` / `Box<T>`）在 `comptime` 条件分支下会误判 `HasDrop` 不需要析构，直接引发静默内存泄漏。

### R30-B · `Type.has_niche` 跨阶段分歧（comptime=`false`，runtime=`true`）

```flurry
const CT_BOOL: bool = Type.has_niche(bool);
const CT_PTR: bool = Type.has_niche(*i32);

fn main() -> i32 {
    let rt_bool: bool = Type.has_niche(bool);
    let rt_ptr: bool = Type.has_niche(*i32);
    (if CT_BOOL { 100i32 } else { 0i32 })
        + (if rt_bool { 10i32 } else { 0i32 })
        + (if CT_PTR { 20i32 } else { 0i32 })
        + (if rt_ptr { 1i32 } else { 0i32 })
}
```

- **规范预期**：`CT_BOOL == rt_bool == true` 且 `CT_PTR == rt_ptr == true`，返回 **131**。
- **实际结果**：`check` 通过，O0 与 O2 均返回 **11**（两个 `const` 查询均为 `false`，两个 runtime 查询均为 `true`）。

## 实现线索

根因直接位于 `comptime_vm` 两条解释路径中的占位硬编码返回：

1. Tier-0 解释器 [`compiler/comptime_vm/src/vm.rs:3907-3912`](../compiler/comptime_vm/src/vm.rs#L3907-L3912)：
   ```rust
   comptime_intrinsic::TYPE_HAS_NICHE | comptime_intrinsic::TYPE_NEEDS_DROP => {
       Ok(ComptimeVal::FALSE)
   }
   comptime_intrinsic::TYPE_VARIANT_TAG_OFFSET_OF => {
       Ok(ComptimeVal::from_usize_small_unchecked(0))
   }
   ```
2. Tier-1 字节码执行器 [`compiler/comptime_vm/src/vm_tier1.rs:2317-2322`](../compiler/comptime_vm/src/vm_tier1.rs#L2317-L2322)：同样硬编码返回 `ComptimeVal::FALSE` 与 `0`。

这三项查询与 Issue 0016 的布局查询高度互补：即使 `size_of`/`align_of`/`stride_of`/`field_offset_of` 对齐，只要 `comptime_vm` 对这三项继续硬编码占位常量，编译期泛型分支（`inline if Type.needs_drop(T)`、`inline if Type.has_niche(T)`）与运行时查询就会持续背离。

**验收条件**：
- 在 `vm.rs` 与 `vm_tier1.rs` 中将 `TYPE_NEEDS_DROP`、`TYPE_HAS_NICHE` 与 `TYPE_VARIANT_TAG_OFFSET_OF` 接入与 runtime/IIR 共享的统一类型/布局查询宿主（覆盖直接 `Drop`、含 `Drop` 字段的 `struct`/`enum`/`Tuple`/`Array`/`?T`/`!E T`、`bool`、`*T`、有 niche 的 `enum`、以及非零 tag 偏移枚举）。
- R30-A 在 O0/O2 均返回 **11**，R30-B 在 O0/O2 均返回 **131**，且对带 `Drop` 嵌套字段的聚合（如 `Tuple<i32, HasDrop>`、`?HasDrop`）在 comptime 与 runtime 查询结果完全一致。

## 复现环境

2026-12-13，Linux x86_64。基准二进制 `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`（SHA-256 `2a9adce107de7e976e10bbcc5d48ec8192225d62101f3fdf0c747ec80e19e307`），配套干净 sysroot `/home/fin/luna/tmp/formals/row-layout-consistency/library`。以 `check` 及 `build --opt-level 0/2` 实测确认。
