# mml · 纯库级 Matching μ-Logic 证明构造与独立重放

`packages/mml`（`lang.flurry.packages.mml`）是构建在 `std` 与默认 `meta` 编译期能力之上的**纯用户态 Tier 3 Flurry 库**。它**不修改编译器（`compiler/`、`compiler-neo/`），也不享有任何 sysroot（`library/`）特权**，同时支持编译期静态证明门禁与运行期无 VM 独立证书重放。

## 从一个可达性证明开始

要证明 $\mu X. (T \cup \operatorname{Pre}(X)) \subseteq I$，先声明两条前提 $\operatorname{Pre}(I) \subseteq I$ 和 $T \subseteq I$。调用 `synthesize()` 自动生成候选证书，再用 `require` 在编译期重放。

```flurry
use mml.{CtTheory, CtV1Judgment, ReplayErr}

comptime fn prove_reachability() -> !ReplayErr CtV1Judgment {
    var t = CtTheory.new();
    let target = t.atom(9u32);
    let region = t.atom(8u32);
    let x = t.open_set();
    let body = t.either(target, t.prev(t.use_set(x)!));
    let reaches = t.close_least(x, body)!;
    let goal = t.implies(reaches, region);
    let seed = t.implies(target, region);
    let step = t.implies(t.prev(region), region);

    let task = t.induction(goal, .premises = [step, seed])!;
    task.require(task.synthesize()!)
}
```

`synthesize()` 将上界代入不动点体。它优先使用自反性，其次引用首条完全匹配的前提，最后尝试拆分并集并复用共享子证明。没有依据的分支返回 `ReplayErr.Unfinished`。生成过程不会新增前提，也不会替代重放检查。

需要指定证明路径时，可将最后一行换成以下代码。

```flurry
var proof = task.proof();
let base = proof.fact(seed)!;
let next = proof.fact(step)!;
let both = proof.merge(base, next)!;
let certificate = proof.park(both)!;
task.require(certificate)
```

- `t.induction` 将目标和前提可达的正片段投影到 MMT1。目标必须是最小不动点到封闭上界的蕴含，前提必须是封闭的蕴含。省略 `.premises` 表示无前提。通用演算使用下文的 `t.task`。
- `proof.fact` 按公式查找前提，重复声明时取第一项。`proof.refl(p)` 为任务内的封闭模式生成自反行。同一个 `CtRowRef` 可以重复使用，例如 `proof.merge(row, row)!`。公式编号只在原理论内使用，行引用只在原证明内使用。
- `proof.park` 返回候选 MMP1 字节。`task.replay(certificate, .limits = ...)` 返回可恢复的检查结果，`task.require(certificate)` 在失败时阻断编译。运行期可将 `task.encode()` 和证书分别交给 `replay`。见[外部调用示例](tests/consumer.fl)和[跨阶段重放](src/comptime_tests.fl)。
- 需要精确指定线格式编号或手写证书时，仍可直接使用 `V1Node`、`V1Fact`、`V1Step` 和原有编解码接口。

## 通用推导与定理交换

`t.task(goal, .premises = facts, .signature = signature)!` 创建 `CtGlobalTask`，保留当时的完整公式表、前提顺序、目标和签名。后续向 `t` 添加公式不会改变该任务。

| 用途 | 编译期 | 运行期 |
|---|---|---|
| 检查推导 | `task.check(steps)` 或 `task.require(steps)` | `task.check(steps)` 或 `task.try_check(steps)` |
| 导入定理 | `task.check_import(artifact)` | `task.check_import(artifact)` 或 `task.try_check_import(artifact)` |

`steps` 在编译期为 `meta.List<Line>`，运行期为 `Slice<Line>`。运行期直接构造 `GlobalTask { formulas: formulas.as_slice(), goal: goal }`，需要时再提供 `premises` 与 `signature`。两阶段的本地推导均可省略前提和签名，交换定理时签名必须非空。

```flurry
let artifact = producer.theorem(steps)!;
let result = consumer.check_import(artifact)!;
```

编译期 `theorem` 先检查推导，再把实际使用的有序前提编号写入 `CtTheoremArtifact`。消费方以自己的任务为准，校验版本和任务身份，重新检查每一步并核对依赖。原有 `ct_check_import`、`ct_derive_global` 和 `derive_global` 仍可使用。

## 三层能力边界

1. **编译期无指针证明构造与静态门禁（[comptime_dsl.fl](src/comptime_dsl.fl)）**
   - `CtTheory` 使用纯编译期值引用语义（无指针、`meta.List`/`meta.Map`）驻留拓扑有序的公式 DAG。
   - `open_set` / `use_set` / `close_least` 与 `open_elem` / `use_elem` / `close_every` 为每次绑定分配唯一单调作用域令牌，从活动祖先栈自动计算 de Bruijn 索引，并在编译期拒绝已关闭兄弟作用域泄露的占位符或未闭合绑定（`ReplayErr.LocalScope`）。
   - `ct_derive_global`、`ct_replay_v1`、`ct_check_import` 在编译期独立执行完整规则、极性与有界替换检查；`require_derived` 与 `require_replayed_v1` 在证明失败时直接通过 `meta.compilation.err` 阻断编译。
   - `ct_export_v1_task` / `ct_export_v1_proof` 可在编译期烘焙出零开销 `MMT1`/`MMP1` 字节流，供运行期或外部进程离线复核。

2. **线格式 v1 正不动点独立重放（[wire.fl](src/wire.fl)、[pattern.fl](src/pattern.fl)、[kernel.fl](src/kernel.fl)）**
   - `replay` 与 `try_replay` 仅消费 `Slice<u8>` 任务和证书字节流，不加载证明策略或 comptime VM，返回反向可达去重后的实际前提集合 `CheckedJudgment`。
   - 同时提供 `encode_v1_task` / `encode_v1_proof`（及 `*_into`、`try_*`）规范编码器。
   - 完整遵循 Flurry 运行时依赖 `Allocator` 与 `DecideAllocErr(allocator)` 范式：默认分配器调用零 `AllocErr` 噪声（返回 `!ReplayErr CheckedJudgment`），自定义 `FixedBufferAllocator` / `ArenaAllocator` 调用静态隔离分配器身份并可恢复处理 `AllocErr.OutOfMemory`（OOM 早退零存活泄漏）。

3. **单状态域类型化推导与定理导入（[calculus.fl](src/calculus.fl)、[deduction.fl](src/deduction.fl)、[imports.fl](src/imports.fl)）**
   - 集合变量与单元素变量采用独立 de Bruijn 索引空间（单状态域最多各寻址 64 层绑定）；`least` 检查递归集合变量的正极性，拒绝直接或嵌套负递归（如 $\mu X.\mu Y.\neg X$）。
   - `Context` 严格隔离局部假设栈与全局规则：`frame`、`park`、`substitute`、`generalize`、`specialize` 仅在空局部上下文下可用，且局部引用通过栈深度与 `owner.start` 阻止跨兄弟作用域复用。
   - `GlobalTask.check_import` / `try_check_import` 基于消费方持有的非空版本化签名快照重放内联推导并逐项核对有序前提依赖。
   - [deduction_tests.fl](src/deduction_tests.fl) 演示如何纯在用户态为两出口单槽程序建立观察类理论、校验 `(slot-v1 (ok) (store 7 0) (error) (fork 1 2))`（与 [formal/slot-v1.sexp](../../formal/slot-v1.sexp) 及 [Lean 模型](../../formal/Flurry/SlotReplay.lean) 对齐），无需侵入任何编译器驱动接口。

## 线格式 v1 规范

魔数为四个 ASCII 字节，其余字段均为小端 `u32`，索引从零开始，无填充或尾随数据：

```text
task        = "MMT1" n facts body upper node[n] (lhs rhs)[facts]
certificate = "MMP1" task-copy steps row[steps]
node        = tag a b
row         = opcode x y
```

- `node`：`0 sym 0` 为原子集合；`1 0 0` 为外层 $\mu$ 绑定集合变量；`2 child 0` 为一步存在前驱；`3 left right` 为并集（子节点编号必须严格小于当前节点且结构唯一）。
- `row`：`0 fact_id 0` 引用封闭全局前提；`1 node_id 0` 封闭节点自反包含；`2 row_a row_b` 相同上界并集合并；`3 row_id 0` 唯一且末尾的 `park`（核对 $\text{body}[\text{upper}/X] \subseteq \text{upper}$）。

## 复现验证

在工作树根目录使用 Stage-0 `luna` 执行：

```sh
LUNA=/home/fin/luna/target/cargo/release/luna
"$LUNA" fmt --check packages/mml
"$LUNA" test packages/mml --sysroot library --engine native --no-ansi -j 2
python3 -B packages/mml/tests/compare.py --luna "$LUNA"
python3 -B packages/mml/tests/reference.py task.mmt proof.mmp
```
