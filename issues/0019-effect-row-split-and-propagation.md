# Issue 0019 · 效应传播遗漏内层声明，单次消去同时抹去多个同名层次

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 仅检查前端。** 未知回调的类型已给出完整闭行。前端会接受缺少处理入口的转发，也会拒绝在第九层明确声明的操作。所有样例只执行 `luna check`，不据此推断运行时选择了哪个处理器。与 [0015](0015-effect-row-identity-and-error-dispatch.md) 的区别在于本报告检查从输入行到输出行的义务，未使用泛型错误类型。

## R1 · 传播时只检查第一段

```flurry
effect alpha() -> i32;
effect beta() -> i32;
fn apply(f: fn() -> #alpha #beta i32) -> #alpha i32 {
    f()#
}
fn main() -> i32 { 0i32 }
```

`apply` 没有安装 handler，返回行只允许 `alpha`。回调仍要求 `beta`，应当拒绝。实测通过。将回调行与输出行分别替换，得到下列对照。

| 输入 | 仅允许 alpha | 仅允许 beta | 两者都允许 | 都不允许 |
|---|---|---|---|---|
| `#alpha #beta` | **通过** | E2243 | 通过 | E2243 |
| `#beta #alpha` | E2243 | **通过** | 通过 | E2243 |
| `#[alpha, beta]` | E2243 | E2243 | 通过 | E2243 |
| `#[beta, alpha]` | E2243 | E2243 | 通过 | E2243 |

两处加粗项缺少第二个入口。相同的两个操作，改变排列或分组会改变可接受的函数签名。回调为形参，调用方不能从具体实现推断它只请求第一个操作。

[后缀请求检查](../compiler/fcu_elab/src/exprs.rs#L2436)从当前 `Computation.effects` 收集请求声明，随后调用 [unwrap_computation](../compiler/fcu_elab/src/exprs.rs#L124) 沿结果连续剥离。两次遍历所覆盖的层不同。

## R2 · 一个分支只能消去选中的一层

```flurry
effect alpha() -> i32;
effect beta() -> i32;
fn apply(f: fn() -> #alpha #alpha i32) -> i32 {
    f()# { alpha() => 7i32, }
}
fn main() -> i32 { 0i32 }
```

只消去一个 `alpha` 后，仍应有一层 `alpha`。当前 `apply` 声称交付普通 `i32`，检查却通过。将输入换成 `#[alpha, alpha]` 仍通过。混合其它操作也能复现。

```flurry
effect alpha() -> i32;
effect beta() -> i32;
fn apply(f: fn() -> #[alpha, beta, alpha] i32) -> i32 {
    f()# { alpha() => 7i32, beta() => 8i32, }
}
fn main() -> i32 { 0i32 }
```

删除 `beta` 分支时，检查能正确报告未处理的 `beta`。恢复该分支后，检查遗漏了第二个 `alpha`。对照 `#[alpha, beta]` 配同样两个分支可以完全消去。三次同名限定、一个处理分支、输出仅保留一层也被接受。

**独立的函数值对照**　此处没有执行回调，也没有安装任何分支。

```flurry
effect alpha() -> i32;
effect beta() -> i32;
typealias X = fn() -> #alpha #alpha i32;
typealias Y = fn() -> #alpha i32;
fn transfer(v: X) -> Y { v }
fn main() -> i32 { 0i32 }
```

检查通过。仅把 `X` 写为 `fn() -> #[alpha, alpha] i32` 即被 E2202 拒绝。两种写法要求相同的 occurrence 数量。即使未来引入额外的函数值适配规则，等价行的处理也必须一致。

[分支覆盖判断](../compiler/fcu_elab/src/exprs.rs#L6455)对输入每一项分别检查是否存在匹配的穷尽分组。同一组可以反复见证不同层。另见[允许行检查](../compiler/fcu_elab/src/exprs.rs#L5688)的声明成员测试。两处都应核对具体 occurrence 的保留和消去。

## 为什么成员测试不够

[行的嵌入规则](../docs/type/rows.md#L42)明确区分包含、拆分和嵌入。[效应限定](../docs/type/qualified-types/effect-type.md#L23)规定同名层次不可去重。[处理器规则](../docs/type/handlers.md#L63)要求保留未选中的外层同名入口。

对无形参、无分组、无开放尾的独立操作，定义 `a,b` 为输入层数，`outA` 为允许转发的 alpha 层数，`handledA` 为本次明确消去的 alpha 层数，`capacityB` 为 beta 可转发及消去的总层数。见证能保留不同层次的必要条件如下。Lean 4.36.0 可独立重放。

```lean
import Std
def Fits (a b outA handledA capacityB : Nat) : Prop :=
  a ≤ outA + handledA ∧ b ≤ capacityB
instance (a b o h c : Nat) : Decidable (Fits a b o h c) := by
  unfold Fits
  infer_instance
theorem residual (n o : Nat) : Fits (n + 1) 0 o 1 0 ↔ n ≤ o := by
  unfold Fits
  omega
theorem no_merge (f : Fin 2 → Fin 1) : f 0 = f 1 := Subsingleton.elim _ _
example : ¬ Fits 1 1 1 0 0 := by decide
example : ¬ Fits 2 0 0 1 0 := by decide
example : ¬ Fits 2 1 0 1 1 := by decide
```

该条件只排除容量不足的情形。满足条件仍须提供有序路由证据。这里数的是逻辑层，重复请求同一个入口不会增加层数，物理 ABI 也可以用一条环境链承载多层。

**有界对照**　固定输出为无效应、一层 alpha 或两层 alpha。输入取 `#alpha`、两层和三层 alpha 各自的连续及列表写法、`#[alpha, beta, alpha]` 和两个不同操作的连续及列表写法。每组分别检查直接转发及只处理 alpha，含 beta 的组再检查同时处理两者。共 `5 × 3 × 2 + 3 × 3 × 3 = 57` 个检查，其中 36 个不满足上述必要条件，21 个报 E2243，**15 个仍被接受**。其余 21 个均通过，不以此宣称其路由唯一。此矩阵和 R1 有重叠，不合计为缺陷数量。

## R3 · 明确声明的第九层操作被报为未声明

```flurry
effect a1() -> i32;
effect a2() -> i32;
effect a3() -> i32;
effect a4() -> i32;
effect a5() -> i32;
effect a6() -> i32;
effect a7() -> i32;
effect a8() -> i32;
effect a9() -> i32;
fn request() -> #a1 #a2 #a3 #a4 #a5 #a6 #a7 #a8 #a9 i32 { a9()# }
fn main() -> i32 { 0i32 }
```

实际 E2243 指出 `a9` 未声明。将九个操作放入单个 `#[a1, …, a9]`，或只把声明次序倒过来让 `a9` 移到最外层，均能通过。倒序后转而请求最后的 `a1`，错误随位置移动。

按 7、8、9、10 个操作，各取单个列表、正序前缀、逆序前缀三种形式，分别请求编号最小及最大的操作，得到 24 项。恰有四项误拒，即 9、10 层前缀各自的最内层请求，正序及逆序各一次。单列表与 7、8 层对照全部通过。

[收集允许行](../compiler/fcu_elab/src/exprs.rs#L5664)和[处理器收集输入](../compiler/fcu_elab/src/exprs.rs#L6116)存在固定八次遍历。此例直接覆盖前者。后者需单独验收。[IIR 收集操作](../compiler/fcu_iir/src/unit.rs#L3137)已经按嵌套结果链遍历，前端仍会先行误拒。

## 复核和关闭条件

使用 [0015 的基线与命令](0015-effect-row-identity-and-error-dispatch.md#复现环境)，每段单独保存，仅执行 `check`。通过为退出 0，诊断为退出 1。独立缓存重复了两个关键误收、同名双层和第九层的对照。所有代码的入口均不调用待检查函数。

- 对未知回调，检查所有相邻效应限定中的完整操作实例。到达不同种类的限定或新的函数类型时停止。
- 处理一个具名层后要求剩余层有合法出口。不能把一次可复用的操作入口当作消去任意多个同名层的证明。
- 保留只处理一层、明确转发余层和两个不同操作都被处理的正例。所有等价闭行写法应得到一致判定。诊断应指向具体缺少的操作及其层次。
