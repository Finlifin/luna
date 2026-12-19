# Issue 0020 · 错误载荷逃逸局部栈指针与闭包，绕过 E7306/E7304 并在安全代码产生 UAF 与 `ret undef`

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 严重度：Critical（Safe Soundness / Stack Use-After-Return & Use-After-Drop）。** 在纯安全代码（零 `unsafe`）中，当函数返回类型是错误限定类型 `!E T`（如 `!PtrErr i32`、`![OtherErr, PtrErr] i32`）且成功分支 `T` 为非视图标量（如 `i32`）时，通过 `error` 分支返回的局部变量指针、已析构对象指针或捕获局部指针的闭包完全绕过 `E7306`（局部地址逃逸）和 `E7304`（公开接口未声明返回可达性）。前端 `check` 零报错通过；原生构建后 O0 与 O2 行为分歧，O2 直接将 `main` 折叠为 `ret i32 undef`。

## 最小原生复现

### E20-A · 函数经错误载荷逃逸局部栈指针（O0/O2 分歧、`ret undef`）

```flurry
enum PtrErr { Leaked(*i32) }

fn escape() -> !PtrErr i32 {
    let x = 42i32;
    error PtrErr.Leaked(x.ref)
}

fn main() -> i32 {
    escape()! { .Leaked(p) => p.* }
}
```

按[可达依赖与有效性](../docs/resource-management/reachability.md#跨作用域交付)与[移动与初始化](../docs/resource-management/moves-and-initialization.md#返回对象前还要考虑函数退出时的剩余清理)，任何跨作用域交付的结果（包括错误分支载荷）在函数退出并清理局部存储后都必须仍满足依赖有效，局部栈地址不得逃逸。该程序应被拒绝（`E7306`）。

实际 `check` 退出 0；O0 退出码为 **42**（读取已弹出栈帧上的残留字节），O2 退出码为 **232**。`luna dump --emit llvm --opt-level 2` 显示 `escape` 返回指向其自身 `alloca i32` 的悬垂地址，而 `main` 被 LLVM 直接折叠为未定义值：

```llvm
define fastcc { i8, [2 x i64] } @_FL3FP...N6_escape...() local_unnamed_addr #0 {
entry:
  %local_0 = alloca i32, align 4
  %0 = ptrtoint ptr %local_0 to i64
  %err_val.fca.1.1.insert = insertvalue { i8, [2 x i64] } { i8 1, [2 x i64] [i64 0, i64 poison] }, i64 %0, 1, 1
  ret { i8, [2 x i64] } %err_val.fca.1.1.insert
}

define i32 @main() local_unnamed_addr #0 {
entry:
  ret i32 undef
}
```

### E20-B · 错误载荷逃逸已 `Drop` 局部对象（确定性 Use-After-Drop）

```flurry
struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99i32; } }
enum PtrErr { Leaked(*Boxed) }

fn escape() -> !PtrErr i32 {
    let b = Boxed { v: 7i32 };
    error PtrErr.Leaked(b.ref)
}

fn main() -> i32 {
    escape()! { .Leaked(p) => p.*.v }
}
```

`escape()` 退出时先对 `b` 执行 `Boxed.drop` 将 `b.v` 写为 `99`，随后把悬垂的 `b.ref` 装入 `PtrErr.Leaked` 返回给调用方。实际 `check` 通过，O0 与 O2 均稳定输出 **99**（在安全代码中读出已析构对象的写入值）。

### E20-C · `pub fn` 经错误载荷返回参数指针绕过 `E7304` 并在调用方引发跨函数 UAF

```flurry
struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99i32; } }
enum PtrErr { Bad(*Boxed) }

pub fn fail_with(p: *Boxed) -> !PtrErr i32 {
    error PtrErr.Bad(p)
}

fn main() -> i32 {
    var init = Boxed { v: 1i32 };
    var leaked: *Boxed = init.ref;
    do {
        let b = Boxed { v: 7i32 };
        let _ = fail_with(b.ref)! {
            .Bad(q) => {
                leaked = q;
                0i32
            },
        };
    };
    leaked.*.v
}
```

按[可达依赖与有效性](../docs/resource-management/reachability.md#接口边界与推导边界)，公开函数返回依赖输入参数的视图/指针而未声明 `&p` 时应报 `E7304`。实际 `fail_with` 静默通过检查且向调用方导出空的返回可达性摘要，导致 `main` 在 `b` 离开 `do` 块并析构后仍解引用 `leaked.*.v`，O0/O2 均输出 **99**。

## 正反对照组

| 用例 | 返回路径与类型 | 规范预期 | 实际 `check` | O0 / O2 |
|---|---|---|---|---|
| 成功分支逃逸（对照） | `fn() -> !DummyErr *i32 { x.ref }` | 拒绝（`E7306`） | 拒绝（`E7306`） | — |
| 单错误行指针载荷（E20-A） | `fn() -> !PtrErr i32 { error PtrErr.Leaked(x.ref) }` | 拒绝（`E7306`） | **误收** | `42` / `232` (`ret undef`) |
| `return error` 包装结构体指针 | `fn() -> !WrapErr i32 { return error WrapErr.Bad(Wrap { p: x.ref }); }` | 拒绝（`E7306`） | **误收** | `42` / `232` |
| 多错误行指针载荷 | `fn() -> ![OtherErr, PtrErr] i32` | 拒绝（`E7306`） | **误收** | `42` / `232` |
| 经 `!` 传播错误载荷 | `let r: !PtrErr i32 = error PtrErr.Leaked(x.ref); id_err(r)` | 拒绝（`E7306`） | **误收** | `42` / `232` |
| 错误载荷携带闭包 | `enum CbErr { Bad(%{p: *i32} fn() -> i32) }` 返回 `error CbErr.Bad(\|\| p.*)` | 拒绝（`E7306`） | **误收** | `42` / `232` |
| 已析构对象指针（E20-B） | `error PtrErr.Leaked(b.ref)`（`Boxed` 有 `Drop`） | 拒绝（`E7306`） | **误收** | `99` / `99` |
| `pub fn` 未声明 `&a`（`str` 载荷） | `pub fn fail_view(a: str) -> !StrErr i32 { error StrErr.Bad(a) }` | 拒绝（`E7304`） | **误收** | `0` / `0` |
| `pub fn` 跨函数 UAF（E20-C） | `pub fn fail_with(p: *Boxed) -> !PtrErr i32` | 拒绝（`E7304`） | **误收** | `99` / `99` |

## 形式化判据与实现线索

对任意返回类型 $T$，定义载体谓词 $\mathrm{CanCarry}(T)$ 表示 $T$ 的任一可达值位置（包括 `ErrorResult` / `DeferredErrorResult` 的 `result` 与 `errors` 行中的每个错误成员、以及 `Computation` 所关联的结果/错误）可能携带内存视图、指针、动态接口或捕获指针的闭包。健全性要求：

$$\forall T,\quad \mathrm{CanCarry}(T) \implies \mathrm{CheckedAtReturn}(T)$$

以 Z3 对两层类型构造 `ErrorResult(ok, err)` 检验实现谓词 `CheckedByImpl(ErrorResult(ok, err)) = CanCarry(ok)`，立即给出最小反例 `ok_ptr = false, ok_cls = false, err_ptr = true`（以及 `err_cls = true`）；脚本位于 `tmp/formals/deep-audit/verify_carrier_soundness.py`。

实现根因位于 `compiler/fcu_verify/src/memory_effects.rs`：

1. [`type_may_carry_view_inner`](../compiler/fcu_verify/src/memory_effects.rs#L5910-L5912) 在匹配 `TermData::ErrorResult { result, .. }` 与 `TermData::DeferredErrorResult { result, .. }` 时，**只递归检查 `result`，完全忽略错误行（`errors` / 延迟错误项）**：
   ```rust
   TermData::ErrorResult { result, .. }
   | TermData::DeferredErrorResult { result, .. }
   | TermData::Computation { result, .. } => type_may_carry_view_inner(fcu, result, depth + 1),
   ```
2. [`type_may_contain_closure`](../compiler/fcu_verify/src/memory_effects.rs#L6623-L6626) 同样只检查 `ErrorResult { result: inner, .. }` / `DeferredErrorResult { result: inner, .. }` 的 `result`，完全忽略错误行中的闭包载荷。
3. 在 [`verify_return_deps`](../compiler/fcu_verify/src/memory_effects.rs#L1703-L1711) 中，由于 `returns_view_carrier` 与 `returns_local_escape_carrier` 均返回 `false`，即使 `eval_expr` 已在 `deps` 中收集到了指向 `ResourceOrigin::Local` / `ResourceOrigin::Param` 的 `ViewDep`，整个 `LOCAL_ADDRESS_ESCAPE`（`E7306`）与返回参数可达性记录（进而驱动 [`UNDECLARED_RETURN_REACHABILITY`](../compiler/fcu_verify/src/memory_effects.rs#L5516) `E7304` 和调用方 [`eval_call`](../compiler/fcu_verify/src/memory_effects.rs#L4132) 的可达性重定位）都被整段跳过。

**验收条件**：
- `type_may_carry_view_inner` 与 `type_may_contain_closure`（及调用点 `eval_call` 中返回可达性重定位判断）对 `ErrorResult`、`DeferredErrorResult` 同时检查 `result` 与错误行中的所有错误成员（包含递归结构体/枚举/元组/闭包/开放错误行保守为真）。
- 上表中全部 8 个误收用例均被静态拒绝（局部逃逸报 `E7306`，公开函数缺声明报 `E7304`），且原成功分支对照与不携带指针/视图的普通错误返回（如 `enum CodeErr { Bad(i32) }`）不产生误报。
- 若 `pub fn fail_with(p: *Boxed) -> &p !PtrErr i32` 显式声明了 `&p`，则 `fail_with` 通过检查，且调用方 `main` 在 `b` 离开作用域后解引用 `leaked.*.v` 必须触发 `E7302`。

## 复现环境

2026-12-13，Linux x86_64。基准二进制 `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`（SHA-256 `2a9adce107de7e976e10bbcc5d48ec8192225d62101f3fdf0c747ec80e19e307`），配套干净 sysroot `/home/fin/luna/tmp/formals/row-layout-consistency/library`。以 `check`、`build --opt-level 0/2` 及 `dump --emit llvm --opt-level 2` 实测确认。
