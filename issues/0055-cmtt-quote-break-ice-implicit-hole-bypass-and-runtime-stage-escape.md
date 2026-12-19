# Issue 0055: CMTT 引用 `break` 触发编译器 ICE Panic、隐式 `quote fn` 绕过单洞规则、且代码值可逃逸至运行时 `let` / `Any`

- **严重度**: High（编译器 ICE 崩溃；违反 CMTT 单洞与两阶段隔离核心不变量）
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open（在 Wave 2 基线 `dev@3f3dca1e` 上稳定复现）
- **影响子系统**:
  - `compiler/body_ir/src/builder.rs`（第 2379 行 `map_local` 越界 panic）
  - `compiler/parse/src/cmtt.rs`（第 304–316 行：单洞计数仅存在于词法/语法阶段）
  - `compiler/fcu_elab/src/exprs.rs`（第 1230–1234 行：对 `CodeExpr`/`CodePattern` 显式豁免 `E2268`，且未阻止经 `Any` 将代码值送入运行时对象/函数）

## 1. 问题概述

在 Wave 2 二进制（`dev@3f3dca1e`）上对 CMTT 跨阶段系统进行对抗审计时，验证了词法卫生遮蔽（`r9c_01`）、同时替换交换（`r9c_02`）、经 splice 的局部地址逃逸拦截（`r9c_03` `E7306`）、上下文类型不匹配（`r9c_04` `E2202`）、显式双洞拒绝（`r9b_14`–`r9b_16` `E2002`）及线性资源消费检查（`r9b_21`/`r9b_22` `E7409`/`E7402`）均工作正常，但发现 **3 项实质性缺陷**（另附 1 项官方 `template fn` 示例回归线索）：

1. **缺陷 A（Compiler ICE Panic）：引用未封闭 `break` 在 splice 阶段触发 `fcu-elab` 线程崩溃**
   - `pure comptime fn rogue_break() -> < |- i32 > { '(do { break; 1 }) }` 在循环内 `~<c>` 接入时，没有给出规范的控制流作用域诊断（拒绝劫持接入处循环），而是直接崩溃：`thread 'fcu-elab-0' panicked at compiler/body_ir/src/builder.rs:2379:26`（`local_map[l.index()]` 越界）。
2. **缺陷 B（违反单洞规则）：`quote fn` 隐式接入不计入 quote 的单洞上限**
   - 显式写 `'(~<left> + ~<right>)` 正确报 `E2002: a quote permits at most one splice in its runtime body`；
   - 但 `'(q1() + q2())`（两个 `quote fn` 隐式接入）与 `'(q1() + ~<x>)`（一个 `quote fn` 隐式接入 + 一个显式 `~<x>`）均静默通过 `check` 并在 `O0`/`O2` 返回 `42`。
3. **缺陷 C（违反两阶段隔离）：引用代码值可直接存入运行时 `let` 并经 `Any` 传入/返回运行时函数**
   - 把 `< |- i32 >` 放进运行时结构体 `struct BoxQ { q: < |- i32 > }; let b = BoxQ { q: '(42) };` 正确触发 `E2268`；
   - 但直接写运行时 `let q: < |- i32 > = '(42);` 或通过 `Any` 包装 `fn leak_any() -> Any { let q: Any = get_code(); q }` / `fn hold(x: Any) -> i32 { 1 }; let q: Any = get_code(); hold(q)` 均静默通过 `check` 并生成运行时空结构体 `{}` 传参/返回！

## 2. 权威规范依据

- [`docs/cmtt/contexts-and-substitution.md`](../docs/cmtt/contexts-and-substitution.md#L55):
  > “替换同时作用于上下文、主体、结果类型和相关控制接口。`return`、`break`、`continue` 的目标不能因接入处恰好有一个同名边界而被重解释。”
- [`docs/cmtt/quotation-and-stages.md`](../docs/cmtt/quotation-and-stages.md#L47-L49):
  > “每个 quote 的 runtime 主体至多一个接入点……`quote fn` 在 quote 内的应用计一个隐式接入；它自己的主体独立检查。”
- [`docs/cmtt/quotation-and-stages.md`](../docs/cmtt/quotation-and-stages.md#L30):
  > “不能生成一个 runtime 通用 quote 值，也不能通过 Any 把只有编译时表示的代码放进运行时对象。”
- [`docs/cmtt/any-and-code-evidence.md`](../docs/cmtt/any-and-code-evidence.md#L45):
  > “Type 和代码值即使经过 Any，仍是其原有阶段的值，不能直接成为 runtime-only 上下文成员。”

## 3. 最小复现用例与对照结果

基线二进制：`/home/fin/luna/tmp/formals/deep-audit/luna-wave2`（`dev@3f3dca1e`），sysroot：`/home/fin/luna/tmp/formals/deep-audit/library-wave1`。

### 3.1 复现 A：引用 `break` 导致编译器 ICE Panic

```flurry
-- r9c_12_cmtt_quote_break_hijack.fl
pure comptime fn rogue_break() -> < |- i32 > {
    '(do { break; 1 })
}
fn main() -> i32 {
    var x = 0;
    while x < 1 {
        const c = rogue_break();
        x = ~<c>;
    }
    x
}
```

- **实际**: `thread 'fcu-elab-0' panicked at compiler/body_ir/src/builder.rs:2379:26`。

### 3.2 复现 B：`quote fn` 隐式接入绕过单洞限制

```flurry
-- r9c_05_cmtt_two_holes_via_quote_fn.fl
quote fn q1() -> i32 { 20 }
quote fn q2() -> i32 { 22 }
pure comptime fn two_implicit() -> < |- i32 > {
    '(q1() + q2())
}
fn main() -> i32 {
    const c = two_implicit();
    ~<c>
}
```

```flurry
-- r9c_06_cmtt_two_holes_one_explicit_one_qfn.fl
quote fn q1() -> i32 { 20 }
pure comptime fn mixed_holes(x: < |- i32 >) -> < |- i32 > {
    '(q1() + ~<x>)
}
fn main() -> i32 {
    const c = mixed_holes('(22));
    ~<c>
}
```

### 3.3 复现 C：引用代码值经 `let` / `Any` 逃逸到运行时函数

```flurry
-- r9c_09_cmtt_runtime_return_quote_via_any.fl
pure comptime fn get_code() -> < |- i32 > { '(42) }
fn leak_any() -> Any {
    let q: Any = get_code();
    q
}
fn main() -> i32 {
    let x: Any = leak_any();
    0
}
```

（O0 LLVM IR 实际为 `leak_any` 发射了 `%local_0 = alloca {}, align 8; store {} zeroinitializer, ptr %local_0; ret void`。）

### 3.4 正反对照组汇总

| 用例 | 场景 | 预期 | 实际 (`luna-wave2`) |
|---|---|---|---|
| `r9b_14` / `r9b_15` / `r9b_16` | 显式双洞 `'(~<l> + ~<r>)` / 分支双洞 / 复用 `~<x>` | 拒绝 `E2002` | **正确拒绝 `E2002`** |
| `r9c_08` | `struct BoxQ { q: < \|- i32 > }; let b = BoxQ { ... }` | 拒绝 `E2268` | **正确拒绝 `E2268`** |
| `r9c_12_cmtt_quote_break_hijack` | `'(do { break; 1 })` 在循环内 splice | 优雅报错拒绝 | **编译器 ICE Panic (`builder.rs:2379:26`)** |
| `r9c_05_cmtt_two_holes_via_quote_fn` | `'(q1() + q2())`（双隐式 `quote fn` 洞） | 静态拒绝（违反单洞） | **误放行 (`CHECK OK`, O0/O2=`42`)** |
| `r9c_06_cmtt_two_holes_one_explicit_one_qfn` | `'(q1() + ~<x>)`（1 隐式 + 1 显式） | 静态拒绝（违反单洞） | **误放行 (`CHECK OK`, O0/O2=`42`)** |
| `r9c_07_cmtt_runtime_quote_local_without_const` | 运行时 `let q: < \|- i32 > = '(42);` | 拒绝 `E2268`（需 `const`） | **误放行 (`CHECK OK`, O0/O2=`0`)** |
| `r9b_18` / `r9c_09` | 运行时 `let q: Any = get_code(); hold(q)` / `fn leak_any() -> Any` | 静态拒绝（代码值不可入运行时 `Any`） | **误放行 (`CHECK OK`, 生成空 `{}` 运行时传参/返回)** |

*(附注：`docs/cmtt/contexts-and-substitution.md#L104-L114` 的官方 `template fn` 示例 `fn doubled use with_adjusted { adjusted * 2i32 }` 在 `luna-wave2` 下触发 `E2202: expected i32, found void`，说明 `use <template_fn>` 签名返回类型继承也存在接线缺口。)*

## 4. 精准根因定位

1. **ICE Panic（[`compiler/body_ir/src/builder.rs`](../compiler/body_ir/src/builder.rs#L2375-L2381)）**：引用主体中脱离外层循环的 `break` 未在 quote elaboration 阶段被拒绝（或产生无效控制流/局部引用），导致 `splice_body` 重定位 `LocalIdx` 时 `local_map[l.index()]` 越界 panic。
2. **隐式洞未计数（[`compiler/parse/src/cmtt.rs`](../compiler/parse/src/cmtt.rs#L304-L316)）**：单洞规则仅在 parser 的 `code_splice` 中针对显式 `~` token 计数；parser 阶段无法识别 `q1()` 是 `quote fn` 调用，而 elaboration 阶段没有在 quote 主体内统计“显式 `~<...>` + 隐式 `quote fn` 应用”的总洞数（违背 `quotation-and-stages.md#L133` 的编译引导步骤 3：“在代码接口分类完成后统计显式与隐式接入点”）。
3. **阶段逃逸放行（[`compiler/fcu_elab/src/exprs.rs`](../compiler/fcu_elab/src/exprs.rs#L1230-L1234)）**：
   ```rust
   && !matches!(
       elab.pool().view(bind_ty.core),
       TermData::CodeExpr { .. } | TermData::CodePattern { .. }
   )
   ```
   明确将 `CodeExpr` / `CodePattern` 从 `E2268` 运行时 comptime-only 检查中豁免；同时运行时函数参数/返回值与 `let q: Any = ...` 未拦截 comptime-only 值（含 `< Ψ |- T >` 与 `Type`）落入运行时 `Any`（与 `0039` 中 `Any` 运行时语义缺陷同源，需按阶段严格拒绝运行时 `Any` 携带 comptime-only 值）。

## 5. 修复方向与关闭/验收条件

1. 在 quote 主体 elaboration 阶段检查孤立 `break`/`continue`/`return`（拒绝未在 quote 内部声明对应循环/控制边界的跳转），避免进入 `splice_body` 触发 panic。
2. 在 elaboration 阶段对每个 quote 的 runtime 主体统一计数“显式 `~<...>` + 隐式 `quote fn` 调用”，超过 1 个时发出指向第二个接入点及所属 quote 的静态错误。
3. 移除 `exprs.rs:1230-1233` 对 `CodeExpr`/`CodePattern` 的运行时 `let`/`var` 豁免（或明确要求 `const`），并禁止将 `< Ψ |- T >` / `< T -| Ψ >` 等 comptime-only 值赋给运行时 `Any` 绑定、传入运行时函数或作为运行时函数返回值。
4. **验收**：`r9c_12` 返回干净诊断且不 panic；`r9c_05`、`r9c_06`、`r9c_07`、`r9b_18`、`r9c_09` 全部在 `luna check` 被静态拒绝；`r9c_01`–`r9c_04` 及合法单洞 `quote fn` 继续正常通过。
