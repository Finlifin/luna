# Issue 0018 · Type 布局查询接受普通值，却在常量求值时拒绝具体 Tuple

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 参数域、检查阶段与布局解析三个问题可独立复现。** [反射文档](../docs/type/reflection-and-layout.md#L17)将 `Type.size_of(T)` 定义为类型查询，观察普通值的类型使用 `value'type`。在当前版本，直接传入整数字面量可以生成可执行程序，改成本地变量则拖到 IIR 才报错。反过来，完整的 `Tuple<u8, u64>` 在常量位置又被报成未解析类型。

## Q1 · 传入值时，字面量、本地变量与普通调用的检查结果不一致

以下各段独立运行。

```flurry
fn main() -> i32 { Type.size_of(9i32).as(i32) }
```

`check`、O0、O2 均成功，两个程序都返回 **8**。同一位置传 `true` 或 `"abc"` 也得到 8。把第一段的参数改为 `i32`，结果为 4。显式取值的类型也得到 4。

```flurry
fn main() -> i32 { let v = 9i32; Type.size_of(v'type).as(i32) }
```

仅去掉 `'type`，前端仍接受，O0 和 O2 在 IIR 降码时都报告 `expected a concrete type for layout query`。

```flurry
fn main() -> i32 { let v = 9i32; Type.size_of(v).as(i32) }
```

改成普通的 `Type` 参数，前端能准确指出实参与形参不匹配。

```flurry
pure comptime fn f(t: Type) -> usize = Type.size_of(t);
const n = f(9i32);
fn main() -> i32 { n.as(i32) }
```

这一段在 `check` 报 E2202，期待 `Type`，实际为 `i32`。如果直接写 `const n = Type.size_of(9i32);`，则在常量求值时报 E2503，信息中出现未解析的 `TermId`。

| 被查询的表达式 | `size_of` | `align_of` | `stride_of` | `bit_width_of` |
|---|---:|---:|---:|---:|
| `9i32` | 8 | 8 | 8 | 64 |
| `i32` | 4 | 4 | 4 | 32 |
| `v'type`，其中 `let v = 9i32;` | 4 | 4 | 4 | 32 |
| `v` 本身 | IIR 失败 | IIR 失败 | IIR 失败 | IIR 失败 |

第一行应在类型检查时报错。即便考虑一种对值自动取类型的解释，第一行仍与显式取类型的结果不相符。这里的 8 是该目标上的观测值，没有证据表明它代表某种合法的默认类型。

## Q2 · 类型值的元组与元组类型应在检查阶段区分

```flurry
fn main() -> i32 { Type.size_of((u8, u64)).as(i32) }
```

[类型身份规则](../docs/type/type-identity.md#L40)明确规定 `(u8, u64)` 是由两个类型值组成的元组。上例 `check` 通过，两个优化级别都在 IIR 报错。普通函数参数能更早给出期望的 E2202，实际类型为 `(Type, Type)`。

```flurry
pure comptime fn f(t: Type) -> usize = Type.size_of(t);
const n = f((u8, u64));
fn main() -> i32 { n.as(i32) }
```

`(u8,)`、`()` 和 `(1u8, 2u64)` 在直接查询中也都通过检查、在降码失败。对照 `(u8)` 只是分组，直接查询、普通函数与常量三种写法都得到 1。

## Q3 · 合法 Tuple 在顶层常量与函数体的结果不同

```flurry
const n = Type.size_of(Tuple<u8, u64>);
fn main() -> i32 { n.as(i32) }
```

`check` 报 E2503，提示无法计算未解析类型的布局。把类型经 `pure comptime fn measure(t: Type) -> usize = Type.size_of(t);` 转交也报 E2503。仅移动查询的位置即可通过。

```flurry
fn main() -> i32 { Type.size_of(Tuple<u8, u64>).as(i32) }
```

该程序返回 **16**。对同一 `Tuple<u8, u64>`，`align_of`、`stride_of` 在常量位置同样报 E2503，函数体内分别为 **8**、**16**。下例通过值的类型观察同一组元素，常量求值也能得到 16。

```flurry
const sample = (1u8, 2u64);
const n = Type.size_of(sample'type);
fn main() -> i32 { n.as(i32) }
```

把完整的收集参数写成列表字面量，普通函数体的查询又返回 **8**。

```flurry
fn main() -> i32 { Type.size_of(Tuple<.Es = [u8, u64]>).as(i32) }
```

单独给同一列表一个有明确类型的常量名，再通过别名查询，结果回到 **16**。

```flurry
const items: meta.List<Type> = [u8, u64];
typealias T = Tuple<.Es = items>;
fn main() -> i32 { Type.size_of(T).as(i32) }
```

作为对照，`Array<u8, 3>` 和 `struct Pair { a: u8, b: u64 }` 的常量大小分别为 3 和 16。这里要求等价写法在同一配置上保持一致，不要求跨目标固定元组的大小。另见 [0017 的列表身份问题](0017-normal-form-list-identity.md)。

## 可独立核查的实现路径

1. [内置 Type 调用](../compiler/fcu_elab/src/exprs.rs#L9363)先尝试取得类型接收者，回退路径以 `None` 作为期望类型调用 `elaborate_expr`，忽略了返回类型。注意区分允许普通值的 `Type.of` 和要求类型的布局查询。
2. [布局 intrinsic 降码](../compiler/fcu_iir/src/lower.rs#L3624)尝试提取编译期项，取得后走物理类型路径，取不到时才报缺少具体类型。这解释了为何应在更早阶段核对参数域。没有通过插桩确定每个字面量对应的内部项。
3. [语义布局](../compiler/semantic_pool/src/layout.rs#L434)要求元组头接收一个特定表示的 `List<Type>`，提取失败后[报告未解析](../compiler/semantic_pool/src/layout.rs#L952)。[物理布局](../compiler/fcu_iir/src/llvm_emit.rs#L1210)还消费扁平实参等形式。两端的输入要求不同，需核对普通实参绑定到结构视图的整个过程。

## 复验与关闭条件

沿用 [0015 的环境和命令](0015-effect-row-identity-and-error-dispatch.md#复现环境)。遇到前端拒绝则止于 `check`。上文明确标注 IIR 失败的用例分别启动 O0、O2 构建，两次均退出 1。成功程序在两档优化下结果相同。

- 普通值误用和类型值元组误用在 `check` 阶段定位到实参，诊断须说明期待类型。保持 `Type.of(value)`、`value'type` 和合法类型变量的既有语义。
- 完整的元组类型在直接查询、具名完整包、常量、普通函数及透传查询间保持一致。保留范式头，统一结构视图需要的语义参数，不以默认字长替代未解析结果。
- 单独保留 Q1、Q2 的拒绝和 Q3 的正例。仅让降码阶段更早返回错误不能关闭 Q3。
