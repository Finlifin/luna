# Issue 0033 · 读取嵌套结构体中的 `Copy` 子字段（`w.inner.id`）误将非 `Copy` 中间字段标为已移出，导致静默泄漏 `Drop` 与误报 `E7408`

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 严重度：Critical（Silent Resource Leak & False Positive `E7408` on Everyday Nested Field Reads）。** 在包含带 `Drop`（或非 `Copy`）嵌套结构体字段的聚合中，仅仅读取最内层的 `Copy` 标量字段（例如 `let id = w.inner.id;` 其中 `id: i32`、`w.inner: Trace`）会触发严重的验证器与清理规划错误：
1. **静默泄漏 `Drop`（N33-A）**：读取 `w.inner.id` 后退出作用域时，`w.inner` 的 `Trace.drop()` 被完全跳过（`log == 0` 而非 `7`）；在三字段结构 `Triple { a, b, c }` 中仅读取 `s.a.id`，退出时只析构 `c`、`b` 而静默泄漏 `a`（`32` 而非 `321`）。
2. **误拒合法后续使用（N33-B）**：读取 `let id = w.inner.id;` 后再按值消费整个 `w`（`eat(w)`）被误报 `[E7408] Error: use of partially moved local w`。

## 最小原生复现

### N33-A · 仅读取 `w.inner.id`（`i32`）就静默泄漏 `w.inner` 的 `Drop`

```flurry
struct Trace { id: i32, log: *i32 }
impl Drop for Trace {
    fn drop(*self) { self.log.*.* = self.log.*.* * 10i32 + self.id.*; }
}
struct Wrap { inner: Trace }

fn main() -> i32 {
    var log = 0i32;
    do {
        let w = Wrap { inner: Trace { id: 7i32, log: log.ref } };
        let id = w.inner.id;
        let _ = id;
    };
    log
}
```

- **规范预期**：`id` 为 `i32`（`Copy`），读取 `w.inner.id` 只复制 `i32` 值，不移出 `w.inner`；退出 `do` 块时 `w.inner` 必须正常执行 `Trace.drop()`，返回 **7**。
- **实际结果**：`check` 通过，O0 与 O2 均返回 **0**（`Trace.drop()` 被静默跳过）。

### N33-B · 读取 `w.inner.id` 后合法移交 `eat(w)` 被误拒（`E7408`）

```flurry
struct Trace { id: i32, log: *i32 }
impl Drop for Trace {
    fn drop(*self) { self.log.*.* = self.log.*.* * 10i32 + self.id.*; }
}
struct Wrap { inner: Trace }
fn eat(w: Wrap) -> i32 { w.inner.id }

fn main() -> i32 {
    var log = 0i32;
    do {
        let w = Wrap { inner: Trace { id: 7i32, log: log.ref } };
        let id = w.inner.id;
        let _ = id + eat(w);
    };
    log
}
```

- **规范预期**：`check` 通过，O0 与 O2 均返回 **7**。
- **实际结果**：`check` 失败，误报 `[E7408] Error: use of partially moved local w`。

## 正反对照组

| 用例 | 表达式 | 规范预期 | 实际结果 |
|---|---|---|---|
| 不读取子字段的 `Triple { a, b, c }`（对照） | 无 `s.a.id` 读取 | 逆序析构 `3, 2, 1`（`321 % 256 = 65`） | O0/O2 = `65` |
| 数组元素读 `Copy` 字段（对照） | `let id = arr[0].id;` | 逆序析构 `2, 1`（`21`） | O0/O2 = `21` |
| `Triple { a, b, c }` 读 `let _ = s.a.id;` | 2 层投影读取 `i32` | `65`（`321 % 256`） | **O0/O2 = `32`（静默泄漏 `a`）** |
| `Wrap { inner: Trace }` 读 `let id = w.inner.id;`（N33-A） | 2 层投影读取 `i32` | **7** | **O0/O2 = `0`（静默泄漏 `inner`）** |
| 读取 `w.inner.id` 后调用 `eat(w)`（N33-B） | 先读 `Copy` 叶子再移动 `w` | 通过，返回 **7** | **误拒（`E7408`）** |

## 实现线索

根因直接位于 [`compiler/fcu_verify/src/affine_cleanup.rs:1396-1413`](../compiler/fcu_verify/src/affine_cleanup.rs#L1396-L1413)：

```rust
ExprView::Field { value, index, .. } | ExprView::AnonField { value, index, .. } => {
    if let ExprView::Local(local) = self.body.expr_view(value) {
        let field_ty = self.body.ty(expr).core;
        let field_is_copy = is_copy_with_proven_rigids(..., field_ty, ...);
        self.use_local_field(state, local, index, field_is_copy, expr);
        return None;
    }
    if let Some(bt) = self.check_expr(state, value) {
        state.release_borrow_target(bt);
    }
    None
}
```

处理嵌套投影 `w.inner.id`（即 `Field(Field(Local(w), inner), id)`）时：
1. 外层 `Field` 发现 `value` 不是 `ExprView::Local`，于是直接落入第 1409 行递归 `self.check_expr(state, value)`（对 `w.inner` 按整值求值），**丢失了最终投影结果 `expr` 是 `Copy` 叶子（`i32`）的上下文**。
2. 内层 `Field(Local(w), inner)` 的结果类型是 `Trace`（非 `Copy`），于是第 1406 行调用 `self.use_local_field(state, w, inner, /*field_is_copy=*/false, ...)`，**把 `w.inner` 错误标记为已移出**！
3. 随后：离开作用域时清理规划器因 `w.inner` 处于 `PartialMoved([inner])` 而跳过 `w.inner` 的 `Drop`（N33-A）；后续 `eat(w)` 因 `w` 处于 `PartialMoved` 被误报 `E7408`（N33-B）。

**验收条件**：
- 在 `ExprView::Field` / `ExprView::AnonField` 中沿完整字段投影链向下解析根局部绑定与字段路径（`Local(w).f0.f1...fk`），依据**最外层被消费投影表达式 `expr` 的类型**判断 `is_copy`（而非把每个中间非 `Copy` 结构体节点当成按值移出）：
  - 若最终叶子为 `Copy`：只检查整条路径上的所有中间节点仍处于存活/未移出状态，绝不将任何中间字段标为已移出；
  - 若最终叶子为非 `Copy`：按位置树（place tree）精确标记该嵌套子路径为已移出，并保留兄弟子字段的存活与析构责任。
- N33-A 返回 `7`、`Triple` 读取 `s.a.id` 后返回 `65`（`321 % 256`）、N33-B 通过检查并返回 `7`；同时真正移出非 `Copy` 嵌套字段（如 `eat(w.inner); eat(w);`）仍正确报 `E7408` 且不双重析构。

## 复现环境

2026-12-13，Linux x86_64。基准二进制 `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`（SHA-256 `2a9adce107de7e976e10bbcc5d48ec8192225d62101f3fdf0c747ec80e19e307`），配套干净 sysroot `/home/fin/luna/tmp/formals/row-layout-consistency/library`。以 `check` 及 `build --opt-level 0/2` 实测确认。
