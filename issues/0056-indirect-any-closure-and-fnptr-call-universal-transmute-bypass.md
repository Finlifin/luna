# Issue 0056: 间接调用路径（闭包 `|x: Any| -> Any` 与函数指针 `fn(Any) -> Any`）绕过 Issue `0039` 修复，构成安全区通用 `transmute`、`Drop` 跳过与 `Linear` 擦除

- **严重度**: Critical（安全区内任意类型 `transmute<A, B>` 伪造指针 SIGSEGV、跳过 `Drop`、擦除 `Linear` 责任）
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open（在 Wave 3 基线 `dev@a33f4340` 上稳定复现；该基线已合入 Issue `0039` 修复）
- **影响子系统**: `compiler/fcu_elab/src/exprs.rs`（`elaborate_call_expr` 间接调用路径 第 12085–12137 行；以及运行时闭包/函数指针类型允许 `Any` 参数/返回值）
- **关联议题**: [0039-any-gradual-transmute-and-bitvec-stack-overflow.md](0039-any-gradual-transmute-and-bitvec-stack-overflow.md)

## 1. 问题概述

Wave 3 修复了 Issue `0039` 中**直接调用** `fn pass_any(x: Any) -> Any { x }` 的通用 `transmute` 漏洞（`pass_any(0x1234usize)`、两跳 `p2(p1(x))` 与异构分支 `pick_any` 均已正确报 `E2202`）。

然而，对 Wave 3 二进制（`dev@a33f4340`）的对抗复核发现，**只要将 `Any` 签名放进闭包或函数指针经由间接调用路径调用**（`let f = |x: Any| -> Any { x }; f(...)`、`let f: fn(Any) -> Any = pass_any; f(...)`、`fn apply(f: fn(Any) -> Any, x: usize) -> *i32 { f(x) }`），`0039` 的防御被**完全绕过**，在 100% 安全代码中恢复出全部三类灾难性破坏：

1. **安全任意整数 → 指针伪造（SIGSEGV）**：`let f = |x: Any| -> Any { x }; let p: *i32 = f(0x1234usize); p.*` 与 `let f: fn(Any) -> Any = pass_any; let p: *i32 = f(0x1234usize); p.*` 均 `CHECK OK`，运行直接 **`SIGSEGV (-11)`**。
2. **安全任意结构体类型双关（SIGSEGV）**：`let b: B = f(A { x: 0x1234usize }); b.p.*` 静默把 `A { usize }` 强转成 `B { *i32 }`，`O0`/`O2` 均 **`SIGSEGV (-11)`**。
3. **安全跳过 `Drop` 与擦除 `Linear` 责任**：
   - `let raw: usize = f(Bomb { p: dropped.ref });` 静默跳过 `Bomb.drop`（`dropped == 0`）；
   - `let n: i32 = f(Tok { v: 42 });` 静默抹除 `Linear` 类型 `Tok` 的必须消费义务并返回 `42`。

## 2. 权威规范依据

- [`docs/type/comptime-gradual-dependent-type.md`](../docs/type/comptime-gradual-dependent-type.md):
  > `Any` 属于编译期渐进类型描述，绝不作为可按值无检查传递与隐式强转的运行时值类型；通过 `Any` 传递值不得擦除或改写其真实运行时类型、`Drop` 或 `Linear` 责任。
- [`docs/resource-management/once-clone-copy.md`](../docs/resource-management/once-clone-copy.md):
  > `Linear` 值必须在每条路径上显式消费，不得经类型擦除或闭包调用静默丢弃。

## 3. 最小复现用例与对照表

基线二进制：`/home/fin/luna/tmp/formals/deep-audit/luna-wave3`（`dev@a33f4340`），sysroot：`/home/fin/luna/tmp/formals/deep-audit/library-wave3`。

```flurry
-- w3a_39_any_closure_transmute_bypass.fl
fn main() -> i32 {
    let f = |x: Any| -> Any { x };
    let p: *i32 = f(0x1234usize);
    p.*
}
```

```flurry
-- w3c_39_fnptr_any_transmute.fl
fn pass_any(x: Any) -> Any { x }
fn main() -> i32 {
    let f: fn(Any) -> Any = pass_any;
    let p: *i32 = f(0x1234usize);
    p.*
}
```

```flurry
-- w3c_39_closure_any_linear_erase.fl
struct Tok { v: i32 }
impl Linear for Tok {}
fn main() -> i32 {
    let f = |x: Any| -> Any { x };
    let n: i32 = f(Tok { v: 42 });
    n
}
```

| 用例 | 路径 | 预期 | 实际 (`luna-wave3`) | O0 / O2 |
|---|---|---|---|---|
| `w3a_39_any_usize_to_ptr_reject` | 直接调用 `pass_any(0x1234usize)` | 拒绝 `E2202` | **正确拒绝 `E2202`** | — |
| `w3a_39_any_two_hop_transmute_bypass` | 直接两跳 `p2(p1(0x1234usize))` | 拒绝 `E2202` | **正确拒绝 `E2202`** | — |
| `w3a_39_any_closure_transmute_bypass` | 闭包 `\|x: Any\| -> Any { x }` 伪造 `*i32` | 静态拒绝 | **误放行 (`CHECK OK`)** | **`-11` / `-11` (SIGSEGV)** |
| `w3c_39_fnptr_any_transmute` | 函数指针 `fn(Any) -> Any` 伪造 `*i32` | 静态拒绝 | **误放行 (`CHECK OK`)** | **`-11` (SIGSEGV) / `0`** |
| `w3c_39_runtime_fn_taking_any_fnptr` | 高阶函数 `fn apply(f: fn(Any) -> Any, ...)` | 静态拒绝 | **误放行 (`CHECK OK`)** | **`-11` (SIGSEGV) / `0`** |
| `w3c_39_closure_any_struct_pun` | 闭包 `A { usize }` → `B { *i32 }` | 静态拒绝 | **误放行 (`CHECK OK`)** | **`-11` / `-11` (SIGSEGV)** |
| `w3c_39_closure_any_skip_drop` | 闭包 `Bomb` → `usize` 跳过 `Drop` | 静态拒绝 | **误放行 (`CHECK OK`)** | **`0` / `0` (漏 Drop)** |
| `w3c_39_closure_any_linear_erase` | 闭包 `Linear Tok` → `i32` | 静态拒绝 | **误放行 (`CHECK OK`)** | **`42` / `42` (擦除 Linear)** |

## 4. 精准根因定位

[`compiler/fcu_elab/src/exprs.rs`](../compiler/fcu_elab/src/exprs.rs#L12085-L12137)（`elaborate_call_expr` 间接调用路径）：

1. **允许运行时闭包与运行时函数指针类型携带 `Any`**：运行时 `|x: Any| -> Any { x }`、`let f: fn(Any) -> Any = pass_any`、`fn apply(f: fn(Any) -> Any, ...)` 未被视为非法的运行时 `Any` 擦除（`Any` 在运行时没有统一布局或动态类型标签，不可能通过单态化 `OpenInstanceKey` 恢复间接调用的未知目标体）。
2. **第 12087 行与第 12102–12108 行直接以 `expected` 盖章返回类型**：
   ```rust
   if exp_tr.core != TermId::ANY_TYPE ... {
       unify_expected(elab, ir_a_ty, exp_tr, file.expr(ae).span)?;
   }
   ...
   let final_ret = if ret_ty != TermId::ANY_TYPE {
       TypeRef::new(ret_ty, callee_ty.env)
   } else {
       expected
           .filter(|e| e.core != TermId::ANY_TYPE)
           .unwrap_or(TypeRef::new(ret_ty, callee_ty.env))
   };
   ```
   当 `callee_ty` 是含 `Any` 的闭包或函数指针时，参数端跳过类型检查，返回端直接把调用方的 `expected`（如 `*i32`、`B`、`usize`、`i32`）盖章为返回类型，在 LLVM 层演变为无检查的任意位模式 `transmute`。

## 5. 修复方向与关闭/验收条件

1. **禁止在运行时函数指针类型（`fn(...) -> ...` / `%c fn(...) -> ...`）与运行时闭包签名/擦除位置使用 `Any`**（`^attrs.abi(.c)` 的尾随变参 `...args: Any` 除外，因 C 变参走独立 ABI 规则）：
   - 运行时闭包的显式 `Any` 参数/返回注解应静态拒绝（或要求使用泛型参数/具体类型）；
   - 将含 `Any` 参数或返回类型的 `fn` 衰变为运行时函数指针 `fn(Any) -> Any` 应静态拒绝（`Any` 函数只能作为编译期开放模板直接特化，不能成为间接调用的函数指针）；
   - 纵深防御：在 `elaborate_call_expr` 第 12102–12108 行，**严禁**在间接调用返回 `TermId::ANY_TYPE` 时直接采用调用方的 `expected` 作为具体运行时类型。
2. **验收**：上述 6 个绕过用例（`w3a_39_any_closure_transmute_bypass`、`w3c_39_fnptr_any_transmute`、`w3c_39_runtime_fn_taking_any_fnptr`、`w3c_39_closure_any_struct_pun`、`w3c_39_closure_any_skip_drop`、`w3c_39_closure_any_linear_erase`）全部在 `luna check` 被静态拒绝；合法的 `comptime` `Any` 用法及直接特化正例不受影响。
