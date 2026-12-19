# Issue 0035 · CMTT 代码引用跨作用域逃逸导致安全代码 Use-After-Drop，且 `^attrs.purity.{p4,p5}` 纯度约束未接通验证

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 严重度：Critical（Safe Soundness / CMTT Scope Extrusion UAD & Unenforced Purity Attributes）。** 审计 CMTT 阶段边界与运行时纯度金字塔发现两项直接违背正式规范的缺陷：
1. **CMTT `'(local.v)` 跨 `do` 块逃逸导致确定性 Use-After-Drop（S35-A，Critical）**：在 `do { let local = Boxed { v: 7 }; '(local.v) }` 中构造引用局部变量 `local` 的代码值并逃逸到 `do` 块之外，随后在 `local` 已被析构之后执行 `~<escaped>`，`check` 零报错通过，O0 与 O2 均读出已析构对象的写入值 **99**。
2. **`^attrs.purity.{p4,p5}` 官方纯度属性完全未执行检查（S35-B，High）**：按[运行时纯度](../docs/resource-management/runtime-purity.md#正式定义)与[官方属性键集中规范](../docs/comptime/official-attribute-keys.md#L34)，`^attrs.purity.p4` 禁止外部指针写入、`^attrs.purity.p5` 要求有界终止且无 trap / 无 volatile 访问。实测 `^attrs.purity.p4` 放行 `p.* = 1i32`，`^attrs.purity.p5` 放行 `while true {}`、无界递归 `rec(n + 1)`、可能除零的 `a / b` 及 `^attrs.volatile` 字段读取。

## 最小原生复现

### S35-A · CMTT 代码引用逃逸已结束 `do` 块触发安全代码 Use-After-Drop

```flurry
struct Boxed { v: i32 }
impl Drop for Boxed { fn drop(*self) { self.v.* = 99i32; } }

fn main() -> i32 {
    const escaped = do {
        let local = Boxed { v: 7i32 };
        '(local.v)
    };
    ~<escaped>
}
```

按 [CMTT 规范](../docs/cmtt/index.md#当前实现边界)（第 28 行）与[自动清理](../docs/resource-management/drop-elaboration.md)：“生成程序继续接受原有的资源、清理、效应及阶段检查。”`local` 的词法作用域在 `do` 块末尾结束并执行 `Boxed.drop`（将 `v` 改为 `99`）；将捕获 `local` 的代码片段在作用域外展开 `~<escaped>` 属于典型的**作用域外泄（scope extrusion）**，必须被静态拒绝。

- **实际结果**：`check` 退出 **0**，O0 与 O2 均输出 **99**（确定性读取已析构对象）。
- **对照**：把 `'(local.v)` 改为 `'(local.ref.*.v)` 时，因 `.ref` 建立了 `ViewDep` 而正确报 `E7302`；同样直接逃逸 `'(local)`（`local: i32 = 42`）亦被误收并返回 `42`。

### S35-B · `^attrs.purity.p4` 与 `^attrs.purity.p5` 完全未接入验证

```flurry
-- 1. P4 允许外部指针写入（对照：关键字 `pure fn` 会正确报 E7501）
^attrs.purity.p4
fn bad_p4(p: *i32) -> i32 {
    p.* = 1i32;
    0i32
}

-- 2. P5 允许无限循环、无界递归、除零 trap 与 volatile 读取
^attrs.purity.p5
fn inf() -> i32 { while true {} 0i32 }

^attrs.purity.p5
fn rec(n: i32) -> i32 { rec(n + 1i32) }

^attrs.purity.p5
fn div_fn(a: i32, b: i32) -> i32 { a / b }

fn main() -> i32 { 0i32 }
```

实际 `check` 全部零报错通过，O0/O2 正常构建并退出 `0`。

## 正反对照组

| 用例 | 构造 | 规范预期 | 实际 `check` | O0 / O2 |
|---|---|---|---|---|
| CMTT 正常卫生遮蔽（对照） | `selected(true)`（`docs/cmtt/index.md#L20`） | 通过，返回 `1` | 通过 | `1` / `1` |
| CMTT 重复 splice 移动非 `Copy`（对照） | `const c = '(eat(t)); ~<c> + ~<c>` | 拒绝（`E7402`） | 拒绝（`E7402`） | — |
| CMTT splice 返回局部指针（对照） | `const c = '(x.ref); ~<c>` | 拒绝（`E7306`） | 拒绝（`E7306`） | — |
| CMTT `'(local.ref.*.v)` 逃逸 `do` 块（对照） | 带 `.ref` 的跨块代码逃逸 | 拒绝（`E7302`） | 拒绝（`E7302`） | — |
| **CMTT `'(local.v)` 逃逸 `do` 块（S35-A）** | `Boxed` 带 `Drop` 写 `99` | 拒绝（作用域外泄 / 已析构） | **误收** | `99` / `99`（UAD） |
| **CMTT `'(local)` 逃逸 `do` 块** | `let local = 42; '(local)` | 拒绝（作用域外泄） | **误收** | `42` / `42` |
| `pure fn` 写指针 / 不纯 `Drop` / 不纯闭包（对照） | 关键字 `pure fn` | 拒绝（`E7501`） | 拒绝（`E7501`） | — |
| **`^attrs.purity.p4` 写外部指针（S35-B1）** | `p.* = 1i32` | 拒绝（`E7501`） | **误收** | `0` / `0` |
| **`^attrs.purity.p5` 无限循环 / 递归 / 除零 / volatile（S35-B2）** | `while true {}`、`rec(n+1)`、`a/b`、`^attrs.volatile` | 拒绝（`E7501` / P5 违背） | **误收** | `0` / `0` / `5` / `7` |

## 实现线索

1. **CMTT 作用域外泄（S35-A）**：当 `const escaped = do { let local = ...; '(local.v) };` 将绑定在 `do` 块内层的 `LocalIdx(local)` 封进 quoted code 并返回到外层作用域展开 `~<escaped>` 时，展开点直接发出了指向已结束词法块 `LocalIdx(local)` 的 `ExprView::Local`；而 `fcu_elab` 未在代码值跨块返回或 `~<...>` 展开处校验所捕获的固定 runtime binder 仍在当前活跃词法作用域内，且 `affine_cleanup` 在块退出清理 `local` 后未将 `local` 的状态置为不可再读取的终结态（或未拦截作用域外对已析构 `LocalIdx` 的字段访问）。
2. **`^attrs.purity.*` 未接通验证（S35-B）**：全局搜索 `__flurry_purity` 仅命中属性键白名单 [`compiler/fcu_elab/src/sigs.rs:5887`](../compiler/fcu_elab/src/sigs.rs#L5887)，从未解析写入函数头或传递给 [`compiler/fcu_verify/src/flow_behavior.rs:1132-1172`](../compiler/fcu_verify/src/flow_behavior.rs#L1132-L1172) 进行声称纯度层级与实测 `(purity_tier, terminates, no_trap)` 的核验（`flow_behavior.rs` 虽然已经完整计算了 `terminates`、`no_trap` 与 `purity_tier`，却只对关键字 `pure fn` 检查了 `declared_pure`，从未核对 `^attrs.purity.{p0..p5}`）。

**验收条件**：
- 禁止引用内层局部绑定的 CMTT quoted code 在该局部离开作用域（或已被析构）后于外层 `~<...>` 展开，使 S35-A 与 `'(local)` 逃逸例均被静态拒绝，同时保留所有合法的卫生遮蔽与同作用域展开正例。
- 将 `^attrs.purity.{p0..p5}` 完整接通至 `fcu_verify`：校验实测 `purity_tier >= declared_purity`，且对 `p5` 额外校验 `terminates && no_trap`（拒绝无限循环、无界递归、未证非零除法及 `^attrs.volatile` 降级）。

## 复现环境

2026-12-13，Linux x86_64。基准二进制 `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`（SHA-256 `2a9adce107de7e976e10bbcc5d48ec8192225d62101f3fdf0c747ec80e19e307`），配套干净 sysroot `/home/fin/luna/tmp/formals/row-layout-consistency/library`。以 `check` 及 `build --opt-level 0/2` 实测确认。
