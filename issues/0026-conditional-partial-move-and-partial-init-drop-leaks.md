# Issue 0026 · 条件部分移出与部分求值错误传播路径静默泄漏 `Drop` 资源

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 严重度：High（Resource Cleanup / Silent Drop Leak）。** 按[自动清理](../docs/resource-management/drop-elaboration.md#局部责任)与[聚合责任](../docs/resource-management/drop-elaboration.md#聚合责任)：“退出词法作用域时，程序按局部绑定的声明逆序清理仍持有的值……部分初始化失败只清理已成功建立的责任；由于没有构造完成的整个对象，编译器不调用其完整对象 Drop。”实测发现在两类高频控制流场景中，验证器与清理规划器会**静默跳过仍存活值的 `Drop`**：
1. **条件部分移出泄漏未移出路径上的字段（D26-A）**：`if flag { eat(p.a); }` 在 `flag == false` 分支退出时静默跳过 `p.a` 的 `Drop`（仅析构 `p.b`），直接泄漏字段资源（对照：整变量条件移出 `if flag { eat(t); }` 已正确生成动态 drop flag 并通过）。
2. **复合表达式与函数调用部分求值遭遇 `!` 错误传播时泄漏已求值前序操作数（D26-B）**：在结构体字面量 `Bundle { first: mk(1)!, second: mk(2)! }`、元组 `(mk(1)!, mk(2)!)`、数组 `[mk(1)!, mk(2)!]` 及函数调用 `take2(mk(1)!, mk(2)!)` 中，当第二个子表达式触发 `!` 提前错误返回时，已经成功构造的第一个 `Trace` 的 `Drop` 被完全跳过。

## 最小原生复现

### D26-A · 条件部分移出在未移出分支静默泄漏 `p.a`

```flurry
struct Trace { id: i32, log: *i32 }
impl Drop for Trace {
    fn drop(*self) { self.log.*.* = self.log.*.* * 10i32 + self.id.*; }
}
struct Pair { a: Trace, b: Trace }
fn eat(t: Trace) { let _ = t.id; }

fn run(flag: bool) -> i32 {
    var log = 0i32;
    do {
        let p = Pair {
            a: Trace { id: 1i32, log: log.ref },
            b: Trace { id: 2i32, log: log.ref },
        };
        if flag { eat(p.a); }
    };
    log
}

fn main() -> i32 { run(false) }
```

- **规范预期**：`flag == false` 时 `p.a` 与 `p.b` 均保持存活，退出 `do` 块应按字段声明逆序析构 `b(2)`、`a(1)`，返回 **21**（而 `run(true)` 返回 `12`）。
- **实际结果**：`check` 通过，O0 与 O2 均返回 **2**（`p.a` 被静默泄漏）。

### D26-B · 部分求值遭遇 `!` 错误传播时泄漏已构造字段 / 元组元素 / 数组元素 / 实参

```flurry
struct Trace { id: i32, log: *i32 }
impl Drop for Trace {
    fn drop(*self) { self.log.*.* = self.log.*.* * 10i32 + self.id.*; }
}
enum E { Fail }
fn mk(id: i32, log: *i32, fail: bool) -> !E Trace {
    if fail { error E.Fail } else { Trace { id: id, log: log } }
}
fn take2(a: Trace, b: Trace) -> i32 { a.id + b.id }
fn run(log: *i32) -> !E i32 {
    take2(mk(1i32, log, false)!, mk(2i32, log, true)!)
}
fn main() -> i32 {
    var log = 0i32;
    let _ = run(log.ref)! { .Fail => 0i32 };
    log
}
```

- **规范预期**：`mk(1, log, false)!` 已成功构造出 `Trace(1)`，随后 `mk(2, log, true)!` 传播错误退出 `run()` 时必须先清理已求值的第一个实参 `Trace(1)`，故 `log` 应为 **1**。
- **实际结果**：`check` 通过，O0 与 O2 均返回 **0**（`Trace(1)` 静默泄漏）。同样的泄漏完整复现于结构体字面量、元组字面量与数组字面量。

## 正反对照组

| 用例 | 场景 | 规范预期 | 实际 O0 / O2 | 结论 |
|---|---|---|---|---|
| 整变量条件移出（对照） | `if flag { eat(t); }`（`run(true)*10 + run(false)`） | `77` | `77` / `77` | 正常 |
| 条件移出后重新初始化（对照） | `if flag { eat(t); t = Trace { id: 2 }; }` | `121` | `121` / `121` | 正常 |
| 捕获效应中止不恢复（对照） | `work()# { stop(_) => 1 }`（内含 `Trace(7)`） | `71` | `71` / `71` | 正常 |
| 条件部分移出 `flag == true` | `if true { eat(p.a); }` | `12` | `12` / `12` | 正常 |
| **条件部分移出 `flag == false`（D26-A）** | `if false { eat(p.a); }` | **21** | **`2` / `2`** | **泄漏 `p.a`** |
| **结构体部分初始化 `!` 错误** | `Bundle { first: mk(1, false)!, second: mk(2, true)! }` | `15943 % 256 = 71` | **`55` / `55`**（`= 5943 % 256`） | **泄漏 `first`** |
| **元组部分初始化 `!` 错误** | `(mk(1, false)!, mk(2, true)!)` | **143** | **`43` / `43`** | **泄漏元素 0** |
| **数组部分初始化 `!` 错误** | `[mk(1, false)!, mk(2, true)!]` | **143** | **`43` / `43`** | **泄漏元素 0** |
| **调用前序实参 `!` 错误（D26-B）** | `take2(mk(1, false)!, mk(2, true)!)` | **1** | **`0` / `0`** | **泄漏实参 0** |

## 实现线索

1. **条件部分移出汇合丢弃未移出字段（D26-A）**：[`compiler/fcu_verify/src/affine_cleanup.rs:2543-2559`](../compiler/fcu_verify/src/affine_cleanup.rs#L2543-L2559) 与 [`L2501-2526`](../compiler/fcu_verify/src/affine_cleanup.rs#L2501-L2526) 在 `join_flow_states` 中将 `(PartialMoved { moved_fields }, Live)` 直接合并为 `PartialMoved { moved_fields }`（以及把两条不同分支的 `PartialMoved` 直接取 `moved_fields` 并集），**从未为条件移出的字段建立每字段动态 drop flag**。结果清理计划静态认定 `moved_fields` 在汇合后已全部移出，导致未走移出分支的路径永久跳过这些字段的 `Drop`（同时两条不同分支各移出不同字段如 `if flag { eat(p.a); } else { eat(p.b); }` 也会把两个字段都标成已移出而双双泄漏）。
2. **嵌套 rvalue 临时值的部分初始化清理缺失（D26-B）**：当 `Record` / `Tuple` / `Array` / `Call` 的子表达式按从左到右求值并产生拥有 `Drop` 的临时值，而后续子表达式通过 `!` 提前错误返回时，这些已求值但尚未绑定到具名 `let` 的临时值未被纳入早期退出清理栈（`CleanupSite`），导致在 `ErrorPropagate` 的错误返回边上完全遗漏析构调用。

**验收条件**：
- 为条件部分移出（`PartialMoved` 与 `Live` 或另一不同 `PartialMoved` 汇合）建立字段级动态 drop flag（仅对路径相关的字段，静态确定路径保持零额外开销），使 `run(true) == 12`、`run(false) == 21`，以及 `if flag { eat(p.a); } else { eat(p.b); }` 两条路径均精确析构剩余的那个字段。
- 在 `Record`、`Tuple`、`Array`、`Variant` 与 `Call` 的多操作数求值期间追踪已求值临时值的析构责任，在后续操作数通过 `!` / `return` / 中止效应提前退出时按逆序清理已构造的前序临时值（且不调用未完成聚合的完整对象 `Drop`），使 D26-B 及结构体/元组/数组四例全部返回规范预期值（`71`、`143`、`143`、`1`）。

## 复现环境

2026-12-13，Linux x86_64。基准二进制 `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`（SHA-256 `2a9adce107de7e976e10bbcc5d48ec8192225d62101f3fdf0c747ec80e19e307`），配套干净 sysroot `/home/fin/luna/tmp/formals/row-layout-consistency/library`。以 `check` 及 `build --opt-level 0/2` 实测确认。
