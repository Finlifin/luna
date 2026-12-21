# Issue 0022 · 跨函数/闭包回调/效应处理器的指针写入缺失 `connect` 传播与逃逸校验，安全代码可直接窃取并解引用悬垂栈指针

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 严重度：Critical（Safe Soundness / Cross-Boundary Stack UAF & Use-After-Drop）。** 在纯安全代码（零 `unsafe`）中，两张图验证器仅在单函数内直接写 `out.* = local.ref` 时报告 `E7306`，却对跨边界指针来源传递（`connect(src, dst)`）完全失明：
1. **效应处理器窃取局部栈指针**：`effect stash(p: *T)` 收到局部地址 `x.ref` 后，handler 分支执行 `stolen = p` 写入外层变量，或 `effect leak(p: *i32) -> *i32` 直接返回 `p` 经 `sender()` 逃逸。`check` 零报错通过，O0/O2 结果分歧（`42` vs `1`）或确定性读取已析构对象（`99`）。
2. **高阶闭包回调窃取局部栈指针**：`sender(|p: *Boxed| { st.* = p; })` 将实参 `p` 写入外层捕获槽 `st.*`，`sender` 传入局部 `b.ref` 后返回，调用方解引用 `stolen.*.v` 稳定读出已析构值 `99`。
3. **跨函数双指针辅助函数窃取局部栈指针**：无论是 `pub fn stash(out: **Boxed, p: *Boxed) { out.* = p; }` 还是私有 `fn stash`，通过一跳调用 `stash(out, b.ref)` 即可完全绕过 `E7306`，在安全代码中产生确定性 Use-After-Drop（`99`）。

## 最小原生复现

### E22-A · 效应处理器窃取被处理函数的局部栈指针（O0/O2 行为分歧）

```flurry
effect stash(p: *i32);

fn sender() -> #[stash] void {
    let x = 42i32;
    stash(x.ref)#;
}

fn main() -> i32 {
    let init = 1i32;
    var stolen: *i32 = init.ref;
    sender()# {
        stash(p) => { stolen = p; },
    };
    stolen.*
}
```

按[操作声明与直接处理](../docs/algebraic-effect-and-delimited-continuation/algebraic-effect.md#直接分支的返回)（第 60 行）与[内存效果](../docs/resource-management/memory-effects.md#L1031-L1045)，handler 分支不得在缺乏来源保持证明的前提下替换外层指针槽，更不得允许被处理计算的局部地址逃逸。实际 `check` 通过，O0 返回 **42**、O2 返回 **1**；`luna dump --emit llvm --opt-level 2` 显示 `sender` 虽把栈槽 `%local_0` 传给 handler 写入外层槽，LLVM 却因 `sender` 带有 `memory(none)` 与 `captures(none)` 将 `main` 直接折叠为 `ret i32 1`。

将 `i32` 换成带 `Drop` 的 `Boxed`（`fn drop(*self) { self.v.* = 99i32; }`）后，O0 与 O2 均稳定输出 **99**（确定性 Use-After-Drop，即使 `do` 块内联触发 `stash(b.ref)#` 亦如此）。

### E22-B · 效应操作经返回值把局部指针带出函数

```flurry
effect leak(p: *i32) -> *i32;

fn sender() -> #[leak] *i32 {
    let x = 42i32;
    leak(x.ref)#
}

fn main() -> i32 {
    let p = sender()# {
        leak(q) => q,
    };
    p.*
}
```

`sender()` 将局部 `x.ref` 传给 `leak(x.ref)#` 并直接把请求结果作为自身返回值返回给 `main()`。`check` 零报错通过，O0/O2 均解引用已弹出栈帧的 `p.*`（退出码 **42**）。

### E22-C · 闭包回调与单跳辅助函数经 `out.* = p` 绕过 `E7306`

```flurry
struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99i32; } }

fn stash(out: **Boxed, p: *Boxed) {
    out.* = p;
}

fn sender(out: **Boxed) {
    let b = Boxed { v: 7i32 };
    stash(out, b.ref);
}

fn main() -> i32 {
    let init = Boxed { v: 1i32 };
    var stolen: *Boxed = init.ref;
    sender(stolen.ref);
    stolen.*.v
}
```

直接写 `out.* = b.ref` 触发 `E7306`；仅抽出 `fn stash(out: **Boxed, p: *Boxed) { out.* = p; }`（私有或 `pub fn` 皆然），或改为高阶回调 `sender(|p: *Boxed| { st.* = p; })`，`check` 立即零报错通过，O0 与 O2 均输出 **99**（安全代码确定性 Use-After-Drop）。

## 正反对照组

| 用例 | 指针逃逸路径 | 规范预期 | 实际 `check` | O0 / O2 |
|---|---|---|---|---|
| 直接写入外层指针形参（对照） | `fn store(out: **i32) { let x = 42; out.* = x.ref; }` | 拒绝（`E7306`） | 拒绝（`E7306`） | — |
| `do` 块直接写入外层 `var p`（对照） | `do { let x = 42; p = x.ref; }; p.*` | 拒绝（`E7302`） | 拒绝（`E7302`） | — |
| 效应 handler 写外层 `var`（E22-A） | `sender()# { stash(p) => { stolen = p; }, }` | 拒绝 | **误收** | `42` / `1`（O2 错码） |
| 效应 handler 写外层 `var` + `Drop` | `Boxed` 带 `Drop` 写 `99` | 拒绝 | **误收** | `99` / `99`（UAD） |
| 内联 `do` 块效应 handler 写外层 `var` | `(do { let b = ...; stash(b.ref)#; })# { ... }` | 拒绝 | **误收** | `99` / `99`（UAD） |
| 效应返回值逃逸局部指针（E22-B） | `effect leak(p: *i32) -> *i32;` + `leak(x.ref)#` | 拒绝 | **误收** | `42` / `42`（UAF） |
| 高阶闭包回调写外层捕获槽 | `sender(\|p: *Boxed\| { st.* = p; })` | 拒绝 | **误收** | `99` / `99`（UAD） |
| 私有双指针辅助函数（E22-C） | `fn stash(out: **Boxed, p: *Boxed) { out.* = p; }` | 拒绝 | **误收** | `99` / `99`（UAD） |
| 公开双指针辅助函数 | `pub fn stash(out: **Boxed, p: *Boxed) { out.* = p; }` | 拒绝 | **误收** | `99` / `99`（UAD） |

## 形式化判据与实现线索

设作用域按生命深度偏序 $d_{\text{outer}} < d_{\text{inner}}$（数值越大越早销毁）。任意指针写入产生依赖图边 `connect(src, dst)`（[内存效果](../docs/resource-management/memory-effects.md#L35,L57)），健全性要求对每次可观察的指针来源迁移满足：

$$\mathrm{connect}(\mathit{src}, \mathit{dst}) \implies d(\mathit{src}) \le d(\mathit{dst})$$

Z3 模型 `tmp/formals/deep-audit/verify_connect_and_dep.py` 验证了在 $d_{\text{dst}} = 0, d_{\text{src}} = 1$ 时，由于单函数检查仅判断被写入值是否来自**当前函数局部**而未建立并重定位 `connect` 摘要，上述四条跨边界路径均产生反例。

实现根因位于 `compiler/fcu_verify/src/memory_effects.rs`：

1. **缺失 `FootprintKind::Connect` 的推导、边界核验与调用点重定位**：
   - `FootprintKind::Connect` 目前仅在解析显式 `outcomes connect(src, dst)` 时构造（[`memory_effects.rs:3578`](../compiler/fcu_verify/src/memory_effects.rs#L3578)、[`4873`](../compiler/fcu_verify/src/memory_effects.rs#L4873)），在解引用写入处理（[`memory_effects.rs:2420-2530`](../compiler/fcu_verify/src/memory_effects.rs#L2420-L2530)）中仅拦截 `ResourceOrigin::Local`/`Temporary` 写入外部存储，对 `ResourceOrigin::Param(src)` 写入外部 `Param(dst)` 或外层捕获槽既不记录 `FootprintKind::Connect`，也不在 `pub fn` 边界检查未声明的 `connect`（参见[内存效果默认规则](../docs/resource-management/memory-effects.md#L76)——未写 `outcomes` 的 `pub fn` 不授予跨参数 `connect` 许可，或调用点必须保守禁止局部指针流入可能被 `connect` 的外层槽位）。
   - 在 [`eval_call`](../compiler/fcu_verify/src/memory_effects.rs#L3915-L4085) 的足迹重定位循环中，缺少 `FootprintKind::Connect` 的处理分支：既未将实参 `src` 的 `ViewDep` 传播并入 `dst` 所指节点的 `local_deps`，也未检查 `src` 的局部地址经 `dst` 逃逸出函数（`E7306`）。
2. **效应处理器与效应请求缺失参数逃逸与返回依赖约束**：
   - [`ExprView::EffectHandle`](../compiler/fcu_verify/src/memory_effects.rs#L3285-L3310) 仅扫描 handler arm 中已有节点的 generation 变更，既未将 handler 模式绑定参数 `p` 标记为“仅在本次 handled computation 激活期存活”的受限来源（阻止 `stolen = p` 写入外层槽位，符合[内存效果](../docs/resource-management/memory-effects.md#L1031-L1045)），也未验证 arm 对外层指针槽的覆写保持原来源。
   - [`ExprView::EffectRequest`](../compiler/fcu_verify/src/memory_effects.rs#L3259-L3263) 对非 `Async` 效应固定返回空 `DepSet::new()`，使 `leak(x.ref)#` 返回的指针彻底丢失对局部 `x` 的依赖；且效应签名未声明 `&p` 时，handler arm `leak(q) => q` 亦未受类似 `E7304` 的返回可达性核验。
3. **高阶回调参数逃逸边界**：在闭包体内把形参 `p` 写入外层捕获指针槽 `st.* = p` 时，需要将其视为向更长生命外层存储的 `connect` 逃逸（或对未承诺不逃逸的高阶回调禁止传入局部地址）。

**验收条件**：
- 为解引用写入补齐 `FootprintKind::Connect` 的推导、公开边界核验及 `eval_call` 重定位，使私有与公开的 `stash(out, b.ref)` 均被静态拒绝（`E7306` / 未声明 `connect` 契约违背）。
- 在 `EffectHandle` 中将 handler 入参绑定为短于外层作用域的受限来源，拒绝将其写入外层指针槽（`E22-A` 及内联 `do` 块变体）或未经签名 `&p` 声明直接作为效应结果返回（`E22-B`）；同时保留 `docs/algebraic-effect-and-delimited-continuation/algebraic-effect.md#L44-L58` 中仅读取/写入既有标量目标的合法 handler 正例。
- 拒绝高阶闭包回调 `|p: *Boxed| { st.* = p; }` 在无相应契约时将形参指针写入外层捕获存储并接收局部地址。

## 复现环境

2026-12-13，Linux x86_64。基准二进制 `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`（SHA-256 `2a9adce107de7e976e10bbcc5d48ec8192225d62101f3fdf0c747ec80e19e307`），配套干净 sysroot `/home/fin/luna/tmp/formals/row-layout-consistency/library`。以 `check`、`build --opt-level 0/2` 及 `dump --emit llvm --opt-level 2` 实测确认。
