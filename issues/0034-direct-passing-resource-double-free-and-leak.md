# Issue 0034 · `^attrs.effects.direct_passing` 缺失非 `Copy`/`Linear`/`Drop` 资源检查与退出清理，导致安全代码双重释放与资源泄漏

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 严重度：Critical（Safe Soundness / Double-Free of Owned Resource & Silent `Drop`/`Linear` Leaks）。** 按[安装时求值与直接传值](../docs/algebraic-effect-and-delimited-continuation/direct-passing.md#行与隐式传值)（第 36 行）与[运行时实现设计引导](../docs/algebraic-effect-and-delimited-continuation/direct-passing.md#运行时实现设计引导)（第 154 行）：
> “属性不提供隐式 Clone。一个可复制的数值可以被反复交付，指针的复制保留其可达依赖；一个只能消费一次的结果仍按实际使用检查，不能从多次请求复制 owner。”
> “退出安装时，只清理仍由实例持有的责任。”

实测发现 `^attrs.effects.direct_passing` 效应完全没有接入仿射/线性与析构清理检查，存在三项直接违背规范的缺陷：
1. **重复请求非 `Copy` `Drop` 值触发双重释放（DP34-A）**：`take_two()` 对同一个 `direct_passing` 槽位发出两次 `get_bomb()#`，`check` 零报错通过，O0 实际将同一 `Bomb` 析构 **2 次**（`drops == 2`；O2 因受 Issue 0032 叠加影响返回 `0`）。
2. **零次请求时已安装的 `Drop` 值静默泄漏（DP34-B）**：安装时按规范求值构造了 `Bomb`，但被处理主体未发出请求时，退出 handler 从不清理该槽位中的 `Bomb`（O0/O2 均为 `drops == 0` 而非 `1`）。
3. **零次请求时已安装的 `Linear` 令牌静默泄漏（DP34-C）**：安装 `get_tok() => Tok { id: 7 }`（`Tok :- builtin.Linear`）而主体不消费时，`check` 零报错通过（未触发 `E7409`）。

## 最小原生复现

### DP34-A · 两次请求非 `Copy` `direct_passing` 效应导致双重释放

```flurry
struct Bomb { id: i32, log: *i32 }
impl Drop for Bomb {
    fn drop(*self) { self.log.*.* = self.log.*.* + 1i32; }
}

^attrs.effects.direct_passing
effect get_bomb() -> Bomb;

fn take_two() -> #[get_bomb] i32 {
    let a = get_bomb()#;
    let b = get_bomb()#;
    a.id + b.id
}

fn main() -> i32 {
    var drops = 0i32;
    let _ = take_two()# {
        get_bomb() => Bomb { id: 5i32, log: drops.ref },
    };
    drops
}
```

- **规范预期**：`check` 阶段静态拒绝（同一非 `Copy` `direct_passing` 槽位不可被按值消费两次）。
- **实际结果**：`check` 退出 **0**；O0 运行退出码为 **2**（同一个 `Bomb` 实例执行了两次 `Bomb.drop`），O2 LLVM IR 显示 `take_two` 将 `drops` 直接 `+ 2`（随后因 Issue 0032 `memory(argmem: readwrite)` 将 `main` 折叠为 `0`）。

### DP34-B · 零次请求时安装槽位中的 `Bomb` 未被清理（静默泄漏）

```flurry
struct Bomb { id: i32, log: *i32 }
impl Drop for Bomb {
    fn drop(*self) { self.log.*.* = self.log.*.* + 1i32; }
}

^attrs.effects.direct_passing
effect get_bomb() -> Bomb;

fn unused() -> #[get_bomb] i32 { 0i32 }

fn main() -> i32 {
    var drops = 0i32;
    let _ = unused()# {
        get_bomb() => Bomb { id: 5i32, log: drops.ref },
    };
    drops
}
```

- **规范预期**：按 `direct-passing.md#L26,L154`，安装分支执行一次构造 `Bomb`，退出 handler 时未消费的 `Bomb` 必须被清理，返回 **1**。
- **实际结果**：`check` 通过，O0 与 O2 均返回 **0**（安装出的 `Bomb` 永久泄漏）。

### DP34-C · 零次请求时安装槽位中的 `Linear` 令牌静默泄漏

```flurry
struct Tok { id: i32 }
impl builtin.Linear for Tok {}

^attrs.effects.direct_passing
effect get_tok() -> Tok;

fn unused() -> #[get_tok] i32 { 0i32 }

fn main() -> i32 {
    unused()# {
        get_tok() => Tok { id: 7i32 },
    }
}
```

- **规范预期**：拒绝（`E7409`，线性值未消费）。
- **实际结果**：`check` 退出 **0**，O0 与 O2 均返回 **0**。

## 正反对照组

| 用例 | 场景 | 规范预期 | 实际 `check` | O0 / O2 |
|---|---|---|---|---|
| 带参数 `direct_passing` 声明（对照） | `effect lookup(key: u32) -> u32;` | 拒绝（`E2001`） | 拒绝（`E2001`） | — |
| `Copy` 值两次请求只安装一次（对照） | `sum_lim()` 请求 `lim()#` 两次 | `116`（安装 1 次，和 16） | 通过 | `116` / `116` |
| `Copy` 值零次请求仍安装一次（对照） | `unused()` 不请求 `lim()#` | `15`（安装 1 次，返 5） | 通过 | `15` / `15` |
| 局部覆盖恢复外层值（对照） | `with_override()` | `26` | 通过 | `26` / `26` |
| **非 `Copy` `Bomb` 请求两次（DP34-A）** | `take_two()` 两次 `get_bomb()#` | 拒绝 | **误收** | `2` / `0`（双重释放 + O2 错码） |
| **非 `Copy` `Bomb` 零次请求（DP34-B）** | `unused()` 不请求 `get_bomb()#` | 通过并析构返回 `1` | 通过 | **`0` / `0`（静默泄漏）** |
| **`Linear` `Tok` 零次请求（DP34-C）** | `unused()` 不请求 `get_tok()#` | 拒绝（`E7409`） | **误收** | `0` / `0`（线性泄漏） |

## 实现线索

在 `compiler/fcu_verify/src/affine_cleanup.rs` 中，**完全不存在针对 `EffectAbi::DirectPassing` 的槽位仿射/线性消费追踪或未消费槽位清理规划**（全局搜索 `DirectPassing` 在 `affine_cleanup.rs` 中命中数为 0）。因此：
1. `EffectRequest` 对 `DirectPassing` 从不区分返回值是否为 `Copy`，放任被处理函数无限次从同一个安装槽位按位拷贝非 `Copy` / `Drop` 值（导致 DP34-A）；
2. `EffectHandle` 为 `DirectPassing` 安装槽位求值后，未在退出 handler 时为未移出的 `Drop` 值生成清理站点（导致 DP34-B），也未校验 `Linear` 安装槽位在所有路径上恰好被消费一次（导致 DP34-C）。

**验收条件**：
- 在 `affine_cleanup`（及对应 IIR 降码）中将 `DirectPassing` 效应槽位纳入普通仿射/线性资源状态机：
  - 返回类型为 `Copy`：允许多次 `op()#`，退出无需析构；
  - 返回类型为非 `Copy`（仿射）：同一安装槽位至多被消费一次（同一函数内两次请求、循环内请求、或被调用函数两次消费同一槽位均静态拒绝）；若主体可能未消费，退出 handler 时对仍持有的槽位执行 `Drop`（必要时带动态 drop flag）；
  - 返回类型为 `Linear`：要求在所有正常与提前退出路径上恰好被消费一次，否则报 `E7409`。
- DP34-A 与 DP34-C 被静态拒绝，DP34-B 在 O0 与 O2 下均返回 **1**，且四个对照组全部保持通过。

## 复现环境

2026-12-13，Linux x86_64。基准二进制 `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`（SHA-256 `2a9adce107de7e976e10bbcc5d48ec8192225d62101f3fdf0c747ec80e19e307`），配套干净 sysroot `/home/fin/luna/tmp/formals/row-layout-consistency/library`。以 `check`、`build --opt-level 0/2` 及 `dump --emit llvm --opt-level 2` 实测确认。
