# Issue 0024 · 函数签名反向协变、无 thunk 裸函数指针提升与包装器强制转换绕过，导致安全代码 SIGSEGV、SIGILL、伪造指针与栈溢出

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 严重度：Critical（Safe Soundness / SIGSEGV, SIGILL, Arbitrary Pointer Forgery, Stack Buffer Overflow & Unhandled Effect Escape）。** 在纯安全代码（零 `unsafe`）中，`compiler/fcu_elab/src/exprs.rs` 存在两处相邻的类型兼容与强制转换缺陷，完全击穿 Flurry 的类型安全、效应隔离与调用约定（ABI）边界：
1. **函数签名逐项调用 `unify_expected`（参数方向写反 + 裸函数指针无适配器强转）**：
   - **参数型变写反（协变而非逆变）**：`fn(*i32) -> i32` 可直接赋给 `fn(?*i32) -> i32`（传入 `null` 触发 **SIGSEGV**）和 `fn(!BadErr *i32) -> i32`（传入 `error BadErr.Fake(0x1000)` 伪造任意地址解引用触发 **SIGSEGV**）；高阶函数 `fn(fn() -> i32) -> i32` 可直接赋给 `fn(fn() -> #[boom] i32) -> i32`，令未处理的代数效应逃逸到纯 `main() -> i32` 中（O0 **SIGSEGV**，O2 静默返回 `0`）；反过来合法的逆变方向 `fn(?i32) -> i32` 赋给 `fn(i32) -> i32` 却被 `E2202` 拒绝。
   - **返回位置裸函数指针无 thunk 直接重解释 ABI**：`fn() -> i32` 可直接赋给 `fn() -> ?i32`（ABI 不匹配导致 `42` 被当成 `null`，返回 **0**）和 `fn() -> !MyErr i32`（ABI 不匹配在 O0/O2 均触发 **SIGILL**）。
2. **`can_coerce_payload` 绕过指针不变性与函数签名检查**：
   - 将 `*i32` 放入 `?(...)` 目标 `let p: ?(*?i32) = x.ref;` 绕过 `*T` 不变性，经 `q.* = null` 向 4 字节 `alloca i32` 写入 8 字节 `{ i1, i32 }`（安全代码栈缓冲区溢出）。
   - 将任意函数放入 `?(...)` 目标 `let f: ?(fn() -> i32) = take_two;` 绕过全部参数个数与类型检查，以 0 实参调用 2 参指针函数直接触发 **SIGSEGV**。

## 最小原生复现

### V24-A · 反向函数参数型变：安全代码空指针解引用（SIGSEGV）与任意指针伪造（SIGSEGV）

```flurry
-- 1. 安全代码空指针解引用（O0/O2 均为 SIGSEGV / -11）
fn deref_ptr(p: *i32) -> i32 { p.* }
fn main() -> i32 {
    let f: fn(?*i32) -> i32 = deref_ptr;
    f(null)
}
```

```flurry
-- 2. 安全代码任意地址伪造解引用（O0/O2 均为 SIGSEGV / -11）
enum BadErr { Fake(usize) }
fn deref_ptr(p: *i32) -> i32 { p.* }
fn main() -> i32 {
    let f: fn(!BadErr *i32) -> i32 = deref_ptr;
    f(error BadErr.Fake(0x1000usize))
}
```

### V24-B · 高阶参数反向型变导致未处理代数效应逃逸到纯函数（O0 SIGSEGV / O2 静默 0）

```flurry
effect boom() -> i32;
fn call_pure(cb: fn() -> i32) -> i32 { cb() }
fn do_boom() -> #[boom] i32 { boom()# }
fn main() -> i32 {
    let g: fn(fn() -> #[boom] i32) -> i32 = call_pure;
    g(do_boom)
}
```

### V24-C · 裸函数指针返回类型提升缺少 thunk 导致 ABI 错乱（静默 `null` 与 `SIGILL`）

```flurry
enum MyErr { Bad }
fn ret_i32() -> i32 { 42i32 }
fn main() -> i32 {
    let f: fn() -> !MyErr i32 = ret_i32;
    f()! { .Bad => 0i32 }
}
```

`luna dump --emit llvm --opt-level 0` 显示 `main` 将返回 `i32` 的裸函数地址直接存入 `%local_0` 后按 `{ i8, [1 x i32] }` 返回约定间接调用（`%icall = call fastcc { i8, [1 x i32] } %load_0()`），随后读取未初始化的错误标签触发 `match_trap` / `ud2`（O0/O2 均为 `SIGILL / -4`）。同理 `let f: fn() -> ?i32 = ret_i32;` 把 `42`（最低位 0）误判为 `null` 并返回 `0`。

### V24-D · `?(...)` 包装器强制转换绕过函数签名与 `*T` 不变性（任意函数强转 SIGSEGV & 栈溢出）

```flurry
-- 任意函数签名强转：check 通过，O0 运行 SIGSEGV（139）
fn take_two(a: *i32, b: *i32) -> i32 { a.* + b.* }
fn main() -> i32 {
    let f: ?(fn() -> i32) = take_two;
    f match { g? => g(), null => 0i32 }
}
```

```flurry
-- 绕过 `*T` 不变性：向 4 字节 `alloca i32` 写入 8 字节 `{ i1, i32 }`（check 通过）
fn main() -> i32 {
    var x: i32 = 42i32;
    let p: ?(*?i32) = x.ref;
    p match {
        q? => { q.* = null; x },
        null => 0i32,
    }
}
```

## 正反对照组

| 用例 | 源类型 → 目标类型 | 规范预期 | 实际 `check` | O0 / O2 |
|---|---|---|---|---|
| 裸指针协变（对照） | `*i32` → `*?i32` | 拒绝（`E2202`） | 拒绝（`E2202`） | — |
| 裸指针错误协变（对照） | `*i32` → `*!MyErr i32` | 拒绝（`E2202`） | 拒绝（`E2202`） | — |
| 合法逆变参数方向（对照） | `fn(?i32) -> i32` → `fn(i32) -> i32` | 若不支持 thunk 则拒绝 | 拒绝（`E2202`） | — |
| 函数参数可选协变（V24-A1） | `fn(*i32) -> i32` → `fn(?*i32) -> i32` + `f(null)` | 拒绝（`E2202`） | **误收** | `SIGSEGV (-11)` / `SIGSEGV (-11)` |
| 函数参数错误伪造指针（V24-A2） | `fn(*i32) -> i32` → `fn(!BadErr *i32) -> i32` | 拒绝（`E2202`） | **误收** | `SIGSEGV (-11)` / `SIGSEGV (-11)` |
| 函数参数错误标签混淆 | `fn(i32) -> i32` → `fn(!BadErr i32) -> i32` | 拒绝（`E2202`） | **误收** | `11` / `11`（读错误 tag=1） |
| 高阶参数效应协变（V24-B） | `fn(fn() -> i32) -> i32` → `fn(fn() -> #[boom] i32) -> i32` | 拒绝（`E2202`） | **误收** | `SIGSEGV (-11)` / `0` |
| 函数返回可选无 thunk | `fn() -> i32` → `fn() -> ?i32` | 拒绝（或生成包装 thunk 返回 42） | **误收** | `0` / `0`（把 42 当 `null`） |
| 函数返回错误无 thunk（V24-C） | `fn() -> i32` → `fn() -> !MyErr i32` | 拒绝（或生成包装 thunk 返回 42） | **误收** | `SIGILL (-4)` / `SIGILL (-4)` |
| 可选包装绕过 `*T` 不变性（V24-D2） | `*i32` → `?(*?i32)` | 拒绝（`E2202`） | **误收** | `0` / `0`（写 8B 进 4B 栈槽） |
| 可选包装任意函数强转（V24-D1） | `fn(*i32, *i32) -> i32` → `?(fn() -> i32)` | 拒绝（`E2202`） | **误收** | `SIGSEGV (139)` |
| 可选包装绕过 `unsafe fn` 边界 | `unsafe fn(*i32) -> i32` → `?(fn(*i32) -> i32)` | 拒绝（`E2202`） | **误收** | `7` / `7`（安全区直接调用 `unsafe fn`） |

## 形式化判据与实现线索

1. **函数类型子类型律**：在健全的类型系统中，函数箭头在参数位置**逆变**、在返回位置**协变**：
   $$(A_1 \to R_1) <: (A_2 \to R_2) \iff (A_2 <: A_1) \land (R_1 <: R_2)$$
   并且对不生成包装 thunk 的裸函数指针（[类型身份与类型关系](../docs/type/type-identity.md#五种不同的问题)：“转换不等于源与目标相等、原存储身份保留”；[代数效应与限定 continuation](../docs/algebraic-effect-and-delimited-continuation/index.md#编译器实现引导)：“不同 ABI 的入口不能仅因表面结果类型相同而互换”），参数与返回值还必须**物理 ABI 兼容**（值提升 `T -> ?T` / `T -> !E T` / `T -> #[eff] T` 是对**值表达式**插入表示转换，不是裸函数指针类型的零成本子类型关系）。Z3 检验给出直接反例 `a1 = i32 (0), a2 = ?i32 (1)`：当前实现检查 `a1 <= a2`（协变）而非 `a2 <= a1`（逆变）。
2. **可变指针不变性**：`*T` 同时支持读与写，对 `T` 必须严格**不变**（invariant）：`*A <: *B` 当且仅当 `A == B`。

实现根因位于 `compiler/fcu_elab/src/exprs.rs`：

1. **[`unify_expected`](../compiler/fcu_elab/src/exprs.rs#L22478-L22525)** 对 `(TermData::Function { params: fp, result: fr }, TermData::Function { params: ep, result: er })` 逐项递归调用 `unify_expected(elab, fpt, ept, span)` 与 `unify_expected(elab, fr, er, span)`：
   - `unify_expected` 在尾部（[`exprs.rs:22772-22867`](../compiler/fcu_elab/src/exprs.rs#L22772-L22867)）包含值级隐式提升（`T -> ?T`、`T -> !E T`、`T -> #[eff] T`、`!E1 T -> !E2 T`）。将其直接套用于函数签名成员，既把参数位置做成了**反向协变**（`found_param` 提升为 `expected_param`），又对不兼容 ABI 的返回类型允许零 thunk 裸函数指针赋值。
   - 函数签名成员比较应当使用**类型相等/严格统一**（如 `try_unify` + 关联类型规约），不得激活值级隐式提升。
2. **[`can_coerce_payload`](../compiler/fcu_elab/src/exprs.rs#L150-L218)** 在被 [`coerce_to_expected_wrapper`](../compiler/fcu_elab/src/exprs.rs#L222-L315) 调用时：
   - [`L185`](../compiler/fcu_elab/src/exprs.rs#L185)：`(TermData::Pointer(s), TermData::Pointer(d)) => can_coerce_payload(pool, s, d, depth + 1)` 允许可变指针协变；
   - [`L201-214`](../compiler/fcu_elab/src/exprs.rs#L201-L214)：任意两个 `Function`/`Closure` 类型直接返回 `true`（连参数个数、参数类型、返回类型与捕获环境都不检查）；
   - [`L215`](../compiler/fcu_elab/src/exprs.rs#L215)：`(_, TermData::TraitObject { .. }) => true` 允许任意非实现类型进入 `?dyn Trait`；
   - [`L186-200`](../compiler/fcu_elab/src/exprs.rs#L186-L200)：对 `Tuple` / `Nominal` 同样递归放宽内部载荷而未生成元素级转换 IR。
   由于 `coerce_to_expected_wrapper` 一旦返回 `exp` 就直接以 `exp` 覆盖表达式类型，后续 `unify_expected` 看到 `ty == exp` 直接放行，完全跳过了类型检查！

**验收条件**：
- 函数类型赋值/传参对参数与返回值执行严格类型统一（含关联类型规约与效应行规范化），彻底禁止无 thunk 的裸函数指针隐式值提升（尤其是参数协变与不兼容 ABI 的返回提升）。
- `coerce_to_expected_wrapper` 只允许在最外层合法执行值级提升（`T -> ?T`、`T -> !E T`、`!E1 T -> !E2 T`），内层载荷必须经真正的 `try_unify` / 严格相等校验，严禁在 `Pointer`、`Function`/`Closure`、`Nominal`、`Tuple` 或 `TraitObject` 内部使用 `can_coerce_payload` 放水。
- 上表全部 8 个误收用例（V24-A1/A2、标签混淆、V24-B、V24-C 及可选返回、V24-D1/D2）均被静态拒绝（`E2202`），同时保留普通值提升（如 `let x: ?i32 = 42i32;`、`let r: !MyErr i32 = 42i32;`）与合法关联类型函数签名统一。

## 复现环境

2026-12-13，Linux x86_64。基准二进制 `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`（SHA-256 `2a9adce107de7e976e10bbcc5d48ec8192225d62101f3fdf0c747ec80e19e307`），配套干净 sysroot `/home/fin/luna/tmp/formals/row-layout-consistency/library`。以 `check`、`build --opt-level 0/2` 及 `dump --emit llvm --opt-level 0` 实测确认。
