# Issue 0027 · Comptime 方法 `self` 未兑现值引用写回语义，所有通过 `self` 的字段修改被静默丢弃

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 严重度：High（Comptime Semantics / Silent Mutation Loss）。** 按 `AGENTS.md §5` 与 `docs/comptime/` 语义契约：“comptime 没有指针；comptime 方法的 `self` 使用值引用语义……修复现有库和 VM 时须实现值引用的实际行为，不能仅删掉指针语法后仍按值复制。”实测表明，在当前编译器与 `comptime_vm` 中，用户定义的固有 `comptime fn foo(self)` 与 `pure comptime trait` 方法对 `self` 字段的所有写入都只作用在临时副本上，返回调用方后**全部被静默丢弃**；且对不可变 `let` 绑定调用修改 `self` 字段的 comptime 方法也未被拒绝。

## 最小原生复现

### C27-A · 固有 `comptime fn inc(self)` 修改 `self.n` 后调用方完全看不到更新

```flurry
struct Counter {
    n: i32,
    comptime fn inc(self) -> i32 {
        self.n = self.n + 1i32;
        self.n
    }
}

const RES: i32 = comptime {
    var c = Counter { n: 10i32 };
    let r1 = c.inc();
    let r2 = c.inc();
    r1 * 100i32 + r2
};

fn main() -> i32 { RES % 256i32 }
```

- **规范预期**：`c` 以值引用传给 `inc(self)`，第一次调用将 `c.n` 改为 `11`（`r1 == 11`），第二次调用将 `c.n` 改为 `12`（`r2 == 12`），`RES == 1112`，`RES % 256 == 88`（调用后读取 `c.n` 应为 **12**）。
- **实际结果**：`check` 通过，O0 与 O2 均输出 **87**（`1111 % 256`，即 `r1 == 11` 且 `r2 == 11`！），且调用两次 `c.inc()` 后直接读取 `c.n` 仍为 **10**——明确证明 `self.n = self.n + 1` 在方法内部修改了副本，但从未写回调用方的 `c` 槽位。

### C27-B · `pure comptime trait` 方法与嵌套字段修改同样静默丢失

```flurry
pure comptime trait Bump {
    comptime fn bump(self);
}
struct Counter { n: i32 }
comptime impl Bump for Counter {
    comptime fn bump(self) {
        self.n = self.n + 5i32;
    }
}
const RES: i32 = comptime {
    var c = Counter { n: 10i32 };
    c.bump();
    c.n
};
fn main() -> i32 { RES }
```

- **规范预期**：**15**。
- **实际结果**：O0 与 O2 均返回 **10**。

## 对照总结

| 用例 | 方法形态 | 规范预期 | 实际 O0 / O2 |
|---|---|---|---|
| C27-A1：固有方法两次 `c.inc()` 后读 `c.n` | `comptime fn inc(self) { self.n = self.n + 1i32; }` | **12** | **`10` / `10`** |
| C27-A2：固有方法返回 `self.n`（`r1*100+r2 % 256`） | 两次调用观察 `r1`, `r2` | **88**（`r1=11, r2=12`） | **`87` / `87`**（`r1=11, r2=11`） |
| C27-B：`pure comptime trait` 方法 `c.bump()` | `comptime impl Bump for Counter` | **15** | **`10` / `10`** |
| C27-C：嵌套字段 `self.inner.v = 42i32` | `o.set_inner(42i32); o.inner.v` | **42** | **`1` / `1`** |
| C27-D：不可变 `let c` 调用修改 `self` 的方法 | `let c = Counter { n: 10 }; c.inc();` | 拒绝（不可变槽位不可修改） | **误收**（返回 `10`） |
| 对照：comptime 内禁用指针 `.ref` / `.*` | `let p = x.ref; p.*` | 拒绝（`E2210`） | 拒绝（`E2210`） |

## 实现线索

1. **`fcu_elab` 调用降级与 `ComptimeReference` 接线**：[`compiler/fcu_elab/src/exprs.rs:14779-14808`](../compiler/fcu_elab/src/exprs.rs#L14779-L14808) 在 `finish_decl_call_with_self` 中已尝试对 `is_comptime_method_call && idx == 0` 发射 `ArgumentPassing::ComptimeReference`，但经由其他方法解析/普通调用入口（如 [`exprs.rs:11378-11381`](../compiler/fcu_elab/src/exprs.rs#L11378-L11381)）或接收者表达式被包成临时节点时，接收者要么降级为 `CallSimple` / `ArgumentPassing::Value`，要么在 [`compiler/comptime_vm/src/vm.rs:3488-3495`](../compiler/comptime_vm/src/vm.rs#L3488-L3495) 落入 ephemeral cell 副本分支。
2. **Tier-1 字节码执行器与 `frame.locals` 同步缺口**：在 [`compiler/comptime_vm/src/vm_tier1.rs:1498-1528`](../compiler/comptime_vm/src/vm_tier1.rs#L1498-L1528) 中，`bc_op::CALL_FULL` 在调用 `self.eval_expr_as_slot_ref(body, arg_expr, true)` 之前**未调用 `self.sync_bc_slots_to_frame(bc, local_slots)`**（对照 `bc_op::QUOTE_CODE` 在 [`vm_tier1.rs:2215`](../compiler/comptime_vm/src/vm_tier1.rs#L2215) 中显式同步），导致 `local_slots` 中的最新值未同步到 `frame.locals` 就进入 `borrow_local_as_ref`；同时 `eval_expr_as_slot_ref` 也未检查目标局部绑定是否声明为可变 `var`（导致 C27-D 误收）。

**验收条件**：
- 固有 `comptime fn` 方法、trait `comptime fn` 方法以及嵌套字段/多层方法转发（`self.sub.inc()`）在 Tier-0、Tier-1 字节码与 JIT 路径上均正确按值引用写回调用方 `var` 槽位（C27-A1=`12`、C27-A2=`88`、C27-B=`15`、C27-C=`42`）。
- 不可变 `let` 绑定不允许被修改 `self` 的 comptime 方法原地改写（C27-D 静态或 comptime 明确报错拒绝，只读 `self` 方法仍可在 `let` 上合法调用）。
- 不允许引入 comptime 指针语法（`E2210` 对照保持通过），且不要求目标类型实现 runtime `Copy`/`Clone`。

## 复现环境

2026-12-13，Linux x86_64。基准二进制 `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`（SHA-256 `2a9adce107de7e976e10bbcc5d48ec8192225d62101f3fdf0c747ec80e19e307`），配套干净 sysroot `/home/fin/luna/tmp/formals/row-layout-consistency/library`。以 `check` 及 `build --opt-level 0/2` 实测确认。
