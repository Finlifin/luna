# Issue 0053: 安全区 `undefined` 无 `unsafe` 门禁与未初始化追踪，可任意伪造空指针、`NonNull<T>`、`Linear` 凭证、未初始化 `Drop` 对象与私有字段容器

- **严重度**: Critical（安全区内任意空指针解引用 SIGSEGV / O2 UB 错码、破坏 `NonNull<T>`/`Linear`/私有字段不变量、对未初始化内存执行 `Drop`）
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open（在 Wave 2 基线 `dev@3f3dca1e` 上稳定复现）
- **影响子系统**: `compiler/fcu_elab/src/exprs.rs`（`OwnedExprKind::Undefined` 第 591–595 行）、`compiler/fcu_verify/src/affine_cleanup.rs` & `memory_effects.rs`（未初始化槽位与读取/析构检查）

## 1. 问题概述

在安全代码中，将 `undefined` 赋给**任意类型**的绑定或 `const` 均会被编译器静默放行，并直接作为“已完全初始化的合法值（`emit_unit` → LLVM `zeroinitializer`）”交付给后续读写、解引用与 `Drop`：

1. **安全空指针伪造与 O0/O2 UB 分歧**：`let p: *i32 = undefined; p.*` 通过 `luna check`，在 `O0` 触发 **`SIGSEGV (-11)`**，在 `O2` 因解引用零指针 UB 产出静默错码 **`232`**！
2. **安全伪造 `std.mem.NonNull<T>` 空指针（破坏核心库非空不变量）**：`let p: std.mem.NonNull<i32> = undefined;` 通过 `luna check`，`p.addr() == 0` 在 `O0`/`O2` 均为真（返回 `99`），彻底击穿 `NonNull<T>` 私有构造与 `OptionCase` niche 健全性。
3. **安全凭空伪造 `Linear` 线性凭证**：`let s: Secret = undefined; consume(s)` 无需调用构造器即可制造任意 `Linear` 能力令牌并交给消费者。
4. **对未初始化内存执行 `Drop`**：`let b: Boxed = undefined;`（含 `Drop` 且 `drop` 解引用 `self.p.*.*`）在作用域退出时直接对零初始化的 `Boxed` 执行 `Drop`，`O0` 触发 **`SIGSEGV (-11)`**，`O2` 静默返回 `0`。
5. **绕过私有字段封装凭空构造任意标准库容器**：`var v: std.collections.Vec<i32> = undefined; v.push(42);` 直接绕过 `Vec.new()`、私有字段可见性与运行时依赖 allocator 契约。
6. **编译期 `const` 静默生成零值**：`const X: i32 = undefined;` 通过 `luna check` 并静默求值为 `0`。

## 2. 权威规范依据

- [`docs/basics/unit-null-undefined.md`](../basics/unit-null-undefined.md#L30-L32):
  > “`undefined` 表示未初始化或未定义占位；可用上下文见安全与类型相关章节。”
- [`docs/resource-management/moves-and-initialization.md`](../resource-management/moves-and-initialization.md#L25-L29):
  > “移动要求源持有满足类型契约的值……完整初始化、部分初始化与已移出须分别处理。读取整个聚合要求该操作需要的所有部分都可用。”
- [`docs/resource-management/moves-and-initialization.md`](../resource-management/moves-and-initialization.md#L56):
  > “向已移出位置安装新值可以恢复该位置，但不能通过重置一个‘已初始化’标记来代替构造。”
- [`docs/program-verification/safety.md`](../program-verification/safety.md):
  > 安全区禁止读取未初始化内存、伪造无效指针或绕过类型构造不变量；`undefined` 占位若用于延迟初始化，在未写入真实合法值前必须保持“未初始化（Uninitialized）”状态（不可读、不可移动、不可隐式执行 `Drop`），或者必须受 `unsafe` / 初始化状态机严格门禁。

## 3. 最小复现用例与对照结果

基线二进制：`/home/fin/luna/tmp/formals/deep-audit/luna-wave2`（`dev@3f3dca1e`），sysroot：`/home/fin/luna/tmp/formals/deep-audit/library-wave1`。

```flurry
-- r9_01_undef_ptr_deref.fl
fn main() -> i32 {
    let p: *i32 = undefined;
    p.*
}
```

```flurry
-- r9_08_undef_nonnull_forgery.fl
fn main() -> i32 {
    let p: std.mem.NonNull<i32> = undefined;
    if p.addr() == 0 { 99 } else { 1 }
}
```

```flurry
-- r9b_06_undef_linear_forgery.fl
struct Secret { key: i32 }
impl Linear for Secret {}
fn consume(s: Secret) -> i32 {
    let Secret { key } = s;
    key
}
fn main() -> i32 {
    let s: Secret = undefined;
    consume(s)
}
```

```flurry
-- r9_06_undef_drop_uninit_fixed.fl
struct Boxed { p: *i32 }
impl Drop for Boxed { fn drop(*self) { let v: i32 = self.p.*.*; let _ = v; } }
fn main() -> i32 {
    let b: Boxed = undefined;
    0
}
```

| 用例 | 攻击目标 | 预期 | 实际 (`luna-wave2`) | O0 / O2 |
|---|---|---|---|---|
| `r9_01_undef_ptr_deref` | 安全区解引用 `let p: *i32 = undefined` | 静态拒绝 | **误放行 (`CHECK OK`)** | **`-11` (SIGSEGV) / `232` (UB)** |
| `r9_06_undef_drop_uninit_fixed` | 对未初始化 `Boxed` 执行 `Drop` | 静态拒绝（或未初始化不 Drop） | **误放行 (`CHECK OK`)** | **`-11` (SIGSEGV) / `0`** |
| `r9_08_undef_nonnull_forgery` | 伪造 `NonNull<i32>`（`addr == 0`） | 静态拒绝 | **误放行 (`CHECK OK`)** | **`99` / `99`** |
| `r9b_06_undef_linear_forgery` | 伪造 `Linear` 能力令牌 `Secret` | 静态拒绝 | **误放行 (`CHECK OK`)** | **`0` / `0`** |
| `r9b_08_undef_enum_invalid_discriminant` | 伪造带载荷 `enum Tag` | 静态拒绝 | **误放行 (`CHECK OK`)** | **`10` / `10`** |
| `r9c_17_undef_vec_private_fields_drop` | 绕过私有字段构造 `Vec<i32>` | 静态拒绝 | **误放行 (`CHECK OK`)** | **`0` / `0`** |
| `r9c_21_undef_in_safe_struct_with_drop_vec` | 对未初始化 `Vec<i32>` 调用 `push` | 静态拒绝 | **误放行 (`CHECK OK`)** | **`1` / `1`** |
| `r9_09_undef_comptime` | `const X: i32 = undefined` | 静态拒绝 | **误放行 (`CHECK OK`)** | **`0` / `0`** |

## 4. 精准根因定位

[`compiler/fcu_elab/src/exprs.rs`](../compiler/fcu_elab/src/exprs.rs#L591-L595)：

```rust
OwnedExprKind::Undefined => {
    let ty = expected.unwrap_or(TypeRef::from_closed(TermId::VOID));
    let e = elab.body.emit_unit(ty, range);
    Ok((e, ty))
}
```

1. **前端把 `undefined` 直接降码为普通 `emit_unit(ty)`**：在 `body_ir` 中与普通已初始化表达式无法区分，`affine_cleanup.rs` 与 `memory_effects.rs` 完全不知道该绑定处于**未初始化状态**，反而认为该局部绑定已完整初始化、可安全读取/解引用/移动，并在离开作用域时对其生成 `Drop` 胶水！
2. **缺少阶段与安全门禁**：既未在 `comptime` / `const` 上下文拒绝 `undefined`，也未要求非声明占位处的 `undefined` 必须在 `unsafe` 中（且即使在 `let/var x: T = undefined;` 作为延迟初始化占位时，也必须把 `x` 标记为 `Uninitialized` 直到全部字段/元素被写入后才允许读取、移动或析构）。

## 5. 修复方向与关闭/验收条件

1. 在 `body_ir` 保留显式的 `ExprView::Undefined`（不要折叠为 `emit_unit`）：
   - **`comptime` / `const` 阶段**：直接拒绝 `undefined`（不得静默求值为 `0`）。
   - **安全区初始化状态机**：仅允许 `var x: T = undefined;`（或显式延迟初始化声明）将 `x` 置于 `Uninitialized`（未初始化）状态——在 `x` 被完整赋值初始化之前：
     - 禁止读取 `x`、取 `x.ref` 供读取、移动 `x`、传参或返回（报 `USE_BEFORE_INIT` / 未初始化诊断）；
     - 离开作用域时若仍未初始化，**不调用 `Drop`**，且不满足 `Linear` 构造。
   - **任意表达式位置的 `undefined`（如返回、传参、构造字段、不可变 `let x: T = undefined;` 立即读取等）**：在安全区静态拒绝（`unsafe` 块内亦不得静默绕过 `Linear`/私有类型不变量，或要求显式初始化）。
2. **验收**：上述 8 个复现用例（`r9_01`、`r9_06`、`r9_08`、`r9_09`、`r9b_06`、`r9b_08`、`r9c_17`、`r9c_21`）全部在 `luna check` 被静态拒绝；合法的延迟初始化正例（`var x: i32 = undefined; x = 42; x`）在写入后正常通过并返回 `42`，未写入分支离开作用域时不触发未初始化 `Drop`。
