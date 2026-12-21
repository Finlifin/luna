# Issue 0021 · 闭包调用不校验捕获视图有效性且结构体/枚举包装闭包绕过 E7306，导致安全代码 UAF 与枚举类型混淆

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 严重度：Critical（Safe Soundness / Use-After-Drop, Layout-Stability Bypass & Stack UAF）。** 在纯安全代码（零 `unsafe`）中，捕获指针或视图的闭包存在两条相互叠加的可达性验证缺口：
1. **调用点缺失捕获依赖校验**：直接调用闭包 `f()` 时，验证器只检查实参依赖，完全不校验闭包自身环境捕获的 `ViewDep`（`callee_deps`）。由此，文档[闭包环境、调用与清理](../docs/functions/closure-environments.md#有类型的闭包仍可能逃逸非法)明确列为**拒绝例**的 `do` 块逃逸闭包被误收，且同一作用域内枚举覆写后经闭包读取旧载荷（绕过 `E7303`）也被误收。
2. **复合载体包装闭包绕过函数逃逸检查**：将捕获局部指针的闭包放入 `struct` 或 `enum` 后从函数返回，完全绕过 `E7306`，在 O2 下直接编译为 `ret i32 undef`。

## 最小原生复现

### C21-A · 文档明确拒绝的 `do` 块闭包逃逸导致安全代码 Use-After-Drop

```flurry
struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99i32; } }

fn main() -> i32 {
    let f = do {
        let local = Boxed { v: 7i32 };
        let p = local.ref;
        || p.*.v
    };
    f()
}
```

该结构直接对应[闭包环境、调用与清理](../docs/functions/closure-environments.md#有类型的闭包仍可能逃逸非法)的拒绝例（原例为 `let local: u32 = 7; let source = local.ref; || source.*`）。在 `do` 块退出时 `local` 执行 `Boxed.drop` 将 `v` 覆写为 `99`，随后 `f()` 读取已析构对象。实际 `check` 零报错通过，O0 与 O2 均输出 **99**。

### C21-B · 同作用域内用闭包绕过枚举 `LayoutStable` 检查（`E7303`）

```flurry
enum Val {
    num(i32),
    pair(Tuple<i64, i64>),
}

fn main() -> i32 {
    var v = Val.num(42i32);
    let p: *i32 = v match {
        .num(n) => n.ref,
        .pair(_) => return 0i32,
    };
    let f = || p.*;
    v = Val.pair((1i64, 2i64));
    f()
}
```

按[可达依赖与有效性](../docs/resource-management/reachability.md#覆写-enum-使旧变体载荷指针失效)，对枚举槽 `v` 整体赋值产生 `write(v'cell)`，使解构得到的 `LayoutStable` 载荷指针 `p` 立即失效。直接写 `p.*` 会正确报 `E7303`，但仅把读取包进 `let f = || p.*;` 并在覆写后调用 `f()` 即可完全绕过 `E7303`，在安全代码中读取已被覆写为 `Val.pair` 布局的内存。

### C21-C · 结构体/枚举包装闭包从函数逃逸局部栈指针（绕过 `E7306`，O2 折叠为 `ret undef`）

```flurry
struct Wrap { f: %{p: *i32} fn() -> i32 }

fn make_wrap() -> Wrap {
    let local = 42i32;
    let p = local.ref;
    Wrap { f: || p.* }
}

fn main() -> i32 {
    let w = make_wrap();
    (w.f)()
}
```

直接返回 `%{p: *i32} fn() -> i32` 会正确触发 `E7306`，但仅包裹一层 `struct Wrap`（或 `enum Wrap { cb(%{p: *i32} fn() -> i32) }`）即完全绕过 `E7306`。实际 `check` 通过，O0 退出码 **42**、O2 退出码 **232**；`luna dump --emit llvm --opt-level 2` 显示 `make_wrap` 返回捕获本地 `alloca i32` 的闭包结构体，而 `main` 被折叠为 `ret i32 undef`：

```llvm
define fastcc { { ptr, ptr } } @_FL3FP...N9_make_wrap...() local_unnamed_addr #0 {
entry:
  %local_0 = alloca i32, align 4
  %cap_ins = insertvalue { ptr, ptr } { ptr @_FL3CP...N7_closure..., ptr undef }, ptr %local_0, 1
  %agg_ins = insertvalue { { ptr, ptr } } undef, { ptr, ptr } %cap_ins, 0
  ret { { ptr, ptr } } %agg_ins
}

define i32 @main() local_unnamed_addr #0 {
entry:
  ret i32 undef
}
```

## 正反对照组

| 用例 | 构造方式 | 规范预期 | 实际 `check` | O0 / O2 |
|---|---|---|---|---|
| `do` 块返回裸 `*i32`（对照） | `let p = do { let x = 42i32; x.ref }; p.*` | 拒绝（`E7302`） | 拒绝（`E7302`） | — |
| `do` 块返回 `dyn Reading`（对照） | `let r = do { let l = Gauge { v: 42 }; l.ref.dyn(Reading) }; r.read()` | 拒绝（`E7302`） | 拒绝（`E7302`） | — |
| 函数直接返回闭包（对照） | `fn() -> %{p: *i32} fn() -> i32 { ... \|\| p.* }` | 拒绝（`E7306`） | 拒绝（`E7306`） | — |
| 将逃逸闭包作为实参传给高阶函数（对照） | `let f = do { ... \|\| p.*.v }; run_cb(f)` | 拒绝（`E7302`） | 拒绝（`E7302`） | — |
| 直接解引用被覆写枚举的 `p.*`（对照） | `v = Val.pair(...); p.*` | 拒绝（`E7303`） | 拒绝（`E7303`） | — |
| `do` 块返回闭包并直接调用（C21-A） | `let f = do { let local = Boxed { v: 7 }; let p = local.ref; \|\| p.*.v }; f()` | 拒绝（`E7302`） | **误收** | `99` / `99` |
| `do` 块闭包直接捕获 `local.ref.*` | `let f = do { let local = 7i32; \|\| local.ref.* }; f()` | 拒绝（`E7302`） | **误收** | `7` / `7` |
| `if` 分支逃逸闭包 | `let f = if true { let local = ...; \|\| p.*.v } else { ... }; f()` | 拒绝（`E7302`） | **误收** | `99` / `99` |
| `do` 块内将闭包赋给外层 `var f` | `var f = ...; do { let dead = ...; f = \|\| dp.*.v; }; f()` | 拒绝（`E7302`） | **误收** | `99` / `99` |
| 同作用域枚举覆写后调用闭包（C21-B） | `let f = \|\| p.*; v = Val.pair(...); f()` | 拒绝（`E7303`） | **误收** | `42` / `42` |
| `struct` 包装闭包从函数逃逸（C21-C） | `fn make_wrap() -> Wrap { Wrap { f: \|\| p.* } }` | 拒绝（`E7306`） | **误收** | `42` / `232` (`ret undef`) |
| `enum` 包装闭包从函数逃逸 | `fn make_wrap() -> Wrap { Wrap.cb(\|\| p.*) }` | 拒绝（`E7306`） | **误收** | `42` / `232` |

注意表中最具诊断价值的对照：同一 `do` 块逃逸闭包 `f`，作为实参传给 `run_cb(f)` 时被 `E7302` 捕获，而直接调用 `f()` 却静默通过——因为 `eval_call` 只验证了 `arg_deps`，遗漏了 `callee_deps`。

## 形式化判据与实现线索

对间接/闭包调用 `callee(args...)`，调用点存活与布局稳定前提必须覆盖被调用对象环境与实参的并集：

$$\forall d \in \mathrm{Deps}(\mathrm{callee}) \cup \bigcup_i \mathrm{Deps}(\mathrm{arg}_i),\quad \mathrm{ValidAt}(S, d)$$

同时，函数返回逃逸载体谓词 $\mathrm{CanCarryClosure}(T)$ 必须对所有复合类型构造子（`Nominal` 结构体字段/枚举变体载荷/类型参数、`NormalForm` 如 `Array`/`Tuple`、`Optional`、`ErrorResult`/`DeferredErrorResult` 的结果与错误行等）结构归纳闭合。Z3 形式化验证脚本 `tmp/formals/deep-audit/verify_carrier_soundness.py` 对当前实现给出的最小反例分别为 `Nominal(Closure)`（绕过返回逃逸）与 `cap_dead = true, arg_dead = false`（绕过调用点检查）。

实现根因位于 `compiler/fcu_verify/src/memory_effects.rs`：

1. **调用点漏检 `callee_deps`**：在 [`eval_call`](../compiler/fcu_verify/src/memory_effects.rs#L3632-L3638) 的间接/闭包调用路径中，先求出了 `let callee_deps = self.eval_expr(state, callee_expr);`，随后仅对 `arg_deps` 循环调用 `self.check_dep_valid(state, dep, call_expr)`，**从未对 `callee_deps` 调用 `self.check_dep_valid`**（后续第 3727 行仅把 `cdep.node` 加入 `nodes_to_inval` 做调用后失效，未检查调用前有效性）。
2. **`type_may_contain_closure` 遗漏 `Nominal` / `NormalForm` / `ErrorResult.errors`**：在 [`type_may_contain_closure`](../compiler/fcu_verify/src/memory_effects.rs#L6614-L6633) 中，仅处理了 `Closure` / `ContextualClosure` / `Optional` / `Lift` / `ErrorResult.result` / `Tuple`，对 `TermData::Nominal`（`struct`/`enum`）与 `TermData::NormalForm`（如 `Array`）全部落入 `_ => false`；同时 [`type_may_carry_view_inner`](../compiler/fcu_verify/src/memory_effects.rs#L5921) 对 `Closure` 返回 `false`，导致任何包着闭包的 `struct`/`enum`/`Array` 在 [`verify_return_deps`](../compiler/fcu_verify/src/memory_effects.rs#L1703-L1705) 中得到 `returns_local_escape_carrier == false`，彻底跳过 `E7306`。

**验收条件**：
- `eval_call` 在间接/闭包调用入口对 `callee_deps` 中的每项 `ViewDep` 执行 `self.check_dep_valid(state, dep, call_expr)`，同时覆盖 `Alive`（`E7302`）与 `LayoutStable`（`E7303`）校验；并确认闭包的 `Drop` 若会访问捕获环境或未调用逃逸时同样满足作用域退出校验。
- `type_may_contain_closure` 递归检查 `Nominal` 的所有字段/变体载荷与类型参数、`NormalForm`（`Array` 等）以及 `ErrorResult`/`DeferredErrorResult` 的错误行，并与 `type_may_carry_view_inner` 的递归深度保护一致。
- 上表全部 7 个误收用例均被静态拒绝（`E7302` / `E7303` / `E7306`），且所有正例（如按值捕获 Copy 数值 `let f = do { let local = 7i32; || local }; f()`、及 `OnceWith`/`Successors` 等合法所有权闭包组合子）继续通过。

## 复现环境

2026-12-13，Linux x86_64。基准二进制 `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`（SHA-256 `2a9adce107de7e976e10bbcc5d48ec8192225d62101f3fdf0c747ec80e19e307`），配套干净 sysroot `/home/fin/luna/tmp/formals/row-layout-consistency/library`。以 `check`、`build --opt-level 0/2` 及 `dump --emit llvm --opt-level 2` 实测确认。
