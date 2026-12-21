# Issue 0017 · typealias 改变范式应用的相等性，导致泛型错误被错误合并或拆分

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 既有误合并，也有误拆分。** 只用用户定义的范式头即可重现。把两个不同的类型列表先写入别名，会让比较结果由 false 变成 true。反过来，给同一列表取一个常量名，会让原本相等的应用变成不等。两种现象均可通过错误消去观察到。

## NF1 · 只提取别名就改变结果

直接比较，实际返回 **0**。

```flurry
pure comptime fn Pack<...Es: meta.List<Type>> -> Type { i32 }
pure comptime fn same(x: Type, y: Type) -> bool = x == y;
const eq = same(Pack<.Es = [u8, u64]>, Pack<.Es = [u64, u8]>);
fn main() -> i32 { if eq { 1i32 } else { 0i32 } }
```

仅提取透明别名，实际返回 **1**。

```flurry
pure comptime fn Pack<...Es: meta.List<Type>> -> Type { i32 }
typealias A = Pack<.Es = [u8, u64]>;
typealias B = Pack<.Es = [u64, u8]>;
pure comptime fn same(x: Type, y: Type) -> bool = x == y;
const eq = same(A, B);
fn main() -> i32 { if eq { 1i32 } else { 0i32 } }
```

按[类型身份](../docs/type/type-identity.md)，别名不增加身份，范式应用保留头与语义实参。两个列表长度相同但顺序不同，应当始终返回 0。`Pack` 的函数体返回 `i32` 与这个判断无关。把第二个列表缩短到 `[u8]` 也得到相同反差。

再声明 `const items: meta.List<Type> = [u8, u64];`，将第二个列表换成 `items`。两边现在表示同一列表，直接比较返回 1，提取别名后返回 0。换成 `Tuple`，以及[带固定前缀](../docs/functions/comptime_fn.md#L351)的 `TaggedPack<u8, 9u8, .Es = …>`，两种方向的差异都存在。

形式上，若 `A`、`B` 分别透明地表示 `X`、`Y`，任一类型相等判定都必须满足 `eq(A,B) = eq(X,Y)`。仅这一条替换律已足以否定两组观测同时正确，无需先裁定如何在内存中存列表。

## NF2 · 以错误分派独立观察类型身份

```flurry
pure comptime fn Pack<...Es: meta.List<Type>> -> Type { i32 }
typealias Left = Pack<.Es = [u8, u64]>;
typealias Right = Pack<.Es = [u64, u8]>;
enum LabelErr
where T: Type
{
    Hit,
}
fn make(b: bool) -> ![LabelErr<Left>, LabelErr<Right>] i32 {
    if b { return error LabelErr<Left>.Hit; }
    error LabelErr<Right>.Hit
}

fn tag(b: bool) -> i32 {
    make(b)! {
        LabelErr<Right>.Hit => 2i32,
        _ => 1i32,
    }
}
fn main() -> i32 { tag(true) * 10i32 + tag(false) }
```

`tag(true)` 产生左标签，`tag(false)` 产生右标签。两标签不同时应得到 12，相同时应得到 22。以下每组均经 `check`、O0 和 O2，两个优化级别给出相同结果。将 `Pack` 换成 `Tuple`，下表结果不变。`items` 同上，`reversed` 是绑定到 `[u64, u8]` 的同类型常量。

| 左侧参数 | 右侧参数 | 应得 | 实得 |
|---|---|---:|---:|
| `.Es = [u8, u64]` | `.Es = [u64, u8]` | 12 | **22** |
| `.Es = [u8, u64]` | `.Es = [u8]` | 12 | **22** |
| `u8, u64` | `.Es = [u8, u64]` | 22 | **12** |
| `u8, u64` | `.Es = items` | 22 | **12** |
| `.Es = [u8, u64]` | `.Es = items` | 22 | **12** |
| `u8, u64` | `u64, u8` | 12 | 12 |
| `.Es = items` | `.Es = reversed` | 12 | 12 |

这里只实例化一个有唯一变体的错误枚举，不构造 `Pack` 的运行期值。两标签中应该只有一个时，重复同一身份仍应遵守[错误行唯一性](../docs/type/qualified-types/error-type.md)。直接的类型比较和原生分派给出相同方向的偏差。

## NF3 · 具名参数校验与位置收集也依赖上下文

[显式命名供应](../docs/functions/parameters.md#显式命名供应)要求命名输入提供完整的收集值，一个位置不能重复供应，也不能在收集时再追加整个包。[类型列表规则](../docs/functions/comptime_fn.md#L333)要求列表元素均为 Type。

```flurry
pure comptime fn Pack<...Es: meta.List<Type>> -> Type { i32 }
typealias A = Pack<.Es = [u8], .Es = [u64]>;
pure comptime fn same(x: Type, y: Type) -> bool = x == y;
const eq = same(A, A);
fn main() -> i32 { if eq { 1i32 } else { 0i32 } }
```

本例 `check` 通过，O0 和 O2 均返回 1。`same(A, A)` 强制使用该别名。问题出在形参绑定已经应当失败。保持其它行不动，替换 `A` 中的实参，可分别得到以下结果。

| 实参 | 应检查的条件 | 别名中实测 |
|---|---|---|
| `.Other = [u8, u64]` | 没有名为 Other 的形参 | 通过 |
| `.Es = [u8], .Es = [u64]` | 重复供应 | 通过 |
| `u8, .Es = [u64]` | 同时追加和完整供应 | 通过 |
| `.Es = [3i32]` | 元素不是 Type 值 | 通过 |
| `.Es = u8` | 整包不是 `meta.List<Type>` | 通过 |

直接表达式中也存在误收。例如下面的未知名称被接受，结果为 1。

```flurry
pure comptime fn Pack<...Es: meta.List<Type>> -> Type { i32 }
pure comptime fn same(x: Type, y: Type) -> bool = x == y;
const eq = same(Pack<.Other = [u8, u64]>, Pack<.Es = [u8, u64]>);
fn main() -> i32 { if eq { 1i32 } else { 0i32 } }
```

另一个方向是合法位置收集被拒。

```flurry
pure comptime fn Pack<...Es: meta.List<Type>> -> Type { i32 }
pure comptime fn same(x: Type, y: Type) -> bool = x == y;
const eq = same(Pack<u8, u64>, Pack<u8, u64>);
fn main() -> i32 { if eq { 1i32 } else { 0i32 } }
```

这里 `check` 报 E2202，期待 `List<Type>`，实际得到 `Type`。相同的 `Pack<u8, u64>` 先取别名再比较自己可以通过，直接使用 `Tuple<u8, u64>` 也通过。已有固定前缀的 `TaggedPack` 仍可复现误拒。

## 实现线索与关闭条件

- [类型表达式实参](../compiler/fcu_elab/src/sigs.rs#L2333)先分别求值。[具名解析](../compiler/fcu_elab/src/sigs.rs#L3062)把具名值追加到位置向量，在[范式头分支](../compiler/fcu_elab/src/sigs.rs#L3139)直接用该向量建立应用。此处需与[普通表达式的范式实参验证](../compiler/fcu_elab/src/exprs.rs#L25271)对照。`Tuple<_>` 等诊断与信息丢失一致，但本轮没有逐节点记录实际中间项。
- 统一依据签名决定位置输入、具名供应、阶段和目标类型。对同一个头，先收集出完整有序的值，再按值比较。保留不同长度、顺序和不同范式头的区别。禁止从函数体推导头相等。
- 同时验收直接调用、别名、带前缀的用户范式头及 `Tuple`。错误身份比较、覆盖检查和原生分派须共享结论。NF3 的拒绝应发生在参数绑定或类型检查阶段，不能依赖后端排错。

复现采用 [0015 的环境与命令](0015-effect-row-identity-and-error-dispatch.md#复现环境)，每个代码块独立运行。NF1 的别名反例与 NF2 首例在第二份独立缓存保持相同结果。E2202 用例只运行到检查失败。未由这些案例推断开放实参或运行时依赖参数的行为。
