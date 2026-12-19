# Issue 0016 · 同一目标上两条布局查询路径给出不同的大小、步长和字段偏移

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 同一源文件即可复现。** 把 `Type.size_of(T)` 提取到顶层常量会改变程序结果。可选类型、无载荷枚举和带载荷枚举分别出现不同的分界条件。若编译期生成的接口描述与普通函数体使用不同路径，双方会对同一字段的位置产生不同判断。

[类型反射与布局](../docs/type/reflection-and-layout.md)将大小、对齐和字段位置定义为目标表示的属性。[可选类型](../docs/type/qualified-types/optional-type.md)保留每层缺失状态，并允许选择不同编码。下面的判据只要求目标、类型及表示配置相同的两次查询一致，不规定某种类型必须占几个字节。

## L1 · 嵌套可选的差异沿外层聚合传播

```flurry
const frozen = Type.size_of(??u8);
fn main() -> i32 {
    (10usize * frozen + Type.size_of(??u8)).as(i32)
}
```

本例 `const` 查询为 2，函数体内为 3，O0、O2 都返回 **23**。把两项分开，各自作为入口返回值也得到 2 和 3。直接比较 `stride_of` 同样失败。

```flurry
const frozen = Type.stride_of(??u8);
fn main() -> i32 {
    if frozen == Type.stride_of(??u8) { 0i32 } else { 1i32 }
}
```

第二个程序的期望返回值为 0，实际为 1。两处 `align_of(??u8)` 比较相等。差异也出现在外层类型中。

| 查询 | 顶层常量 | 普通函数体 |
|---|---:|---:|
| `size_of(u8)` | 1 | 1 |
| `size_of(?u8)`、`stride_of(?u8)` | 2 | 2 |
| `size_of(??u8)`、`stride_of(??u8)` | 2 | 3 |
| `size_of(???u8)` | 2 | 4 |
| `size_of(?bool)`、`stride_of(?bool)` | 1 | 2 |
| 只有一个 `??u8` 字段的结构大小 | 2 | 3 |
| 两个 `??u8` 字段的结构大小 | 4 | 6 |
| 上一行第二个字段的偏移 | 2 | 3 |
| `size_of(Array<??u8, 2>)` | 4 | 6 |

```flurry
struct Pair { a: ??u8, b: ??u8 }
const frozen = Type.field_offset_of(Pair, .b);
fn main() -> i32 {
    (10usize * frozen + Type.field_offset_of(Pair, .b)).as(i32)
}
```

该程序也返回 **23**。两个最小程序的 O0 LLVM 均已经出现 `ret i32 23`。另用以下程序核对实际按值传递的结构。

```flurry
struct Pair { a: ??u8, b: ??u8 }
fn pass(p: Pair) -> Pair { p }
fn main() -> i32 {
    let v = pass(Pair { a: null, b: null });
    v.a match { null => 0i32, _ => 1i32, }
}
```

O0 的 `pass` 参数和返回值采用 `{ { i1, { i1, i8 } }, { i1, { i1, i8 } } }`。编译器生成了两层显式标记。另用外层缺失、外层有值且内层缺失、两层有值三种输入分别匹配，编码结果在 O0 和 O2 下都为 123。该对照表明当前证据支持布局查询不一致，未观察到三种状态在此例中被合并。

[语义布局](../compiler/semantic_pool/src/layout.rs#L873)会消耗主体的剩余编码空间，首次增加显式标签后仍会记录未用编码。[物理降码](../compiler/fcu_iir/src/llvm_emit.rs#L1031)在未走 `OptionCase` 的路径上逐层构造带标记的结构。`?u8` 和 `??u8` 恰好位于两种算法开始分歧的相邻层。

## L2 · 无载荷枚举在 1 和 257 个变体时出现分歧

```flurry
enum Solo { only }
const frozen = Type.size_of(Solo);
fn main() -> i32 {
    (10usize * frozen + Type.size_of(Solo)).as(i32)
}
```

将枚举体替换成 `v0, v1, …, v(N-1)`，无显式布局属性。下表给出 `size_of` 的字节数。对两个分歧点另各用一个程序分别返回单项结果。

| 变体数 | 顶层常量 | 普通函数体 |
|---:|---:|---:|
| 1 | 0 | 1 |
| 2、255、256 | 1 | 1 |
| 257、258 | 2 | 4 |

[语义标签宽度](../compiler/semantic_pool/src/layout.rs#L383)在这些区间分别使用 0、8、16 位。[物理标签选择](../compiler/fcu_iir/src/llvm_emit.rs#L1180)在 256 处从 8 位跳到 32 位。对照组 255 和 256 均正常，避免将现象泛化到所有枚举。

## L3 · 载荷宽度也会改变两条路径的差值

```flurry
enum Payload { empty, number(u8) }
const frozen = Type.size_of(Payload);
fn main() -> i32 {
    (10usize * frozen + Type.size_of(Payload)).as(i32)
}
```

程序返回 **36**。这里 36 是 `10 × 2 + 16`，不能把十位和个位直接当作两个尺寸。分别只返回常量和函数内查询得到下表。

| `number(T)` 的 T | 顶层常量 | 普通函数体 |
|---|---:|---:|
| `bool` | 1 | 16 |
| `u8` | 2 | 16 |
| `u16` | 4 | 16 |
| `u32` | 8 | 16 |
| `u64` | 16 | 16 |

[语义枚举布局](../compiler/semantic_pool/src/layout.rs#L1090)按变体载荷计算，并考虑可利用的编码空间。[LLVM 枚举降码](../compiler/fcu_iir/src/llvm_emit.rs#L1187)将非空载荷按 64 位字放置。只测 `u64` 会错过其余四项。

## 复验与关闭条件

环境、私有编译器摘要和命令沿用 [0015 的复现环境](0015-effect-row-identity-and-error-dispatch.md#复现环境)。每段单独保存为 `case.fl`。所有表项均通过检查并在 O0、O2 下得到相同的跨阶段差异或对照结果。独立缓存复核了 `??u8` 大小、`Pair.b` 偏移与 257 变体边界。要读 IR，使用同一组参数执行以下命令。

```bash
python3 -B development/reproduce.py --binary "$work/luna" --timeout 40 -- \
  dump "$work/case.fl" --emit llvm --opt-level 0 -o "$work/case.ll" \
  --sysroot "$work/library" --cache-dir "$work/cache" -j 2
```

- 对照 [comptime 查询](../compiler/comptime_vm/src/reflection.rs#L896)和 [IIR 查询](../compiler/fcu_iir/src/lower.rs#L4598)，要求同一具体类型在同一目标上的大小、对齐、步长、字段偏移及实际聚合表示一致。
- 保留 `OptionCase`、无可用编码空间、嵌套缺失状态以及明显跨越标签宽度的对照。编译期常量、内联到函数体的查询和真实调用参数都应核对。
- 验收应比较各路径的结果并验证值语义。表中当前某一列的尺寸不应直接升级为语言规范。以上原生观测限于 x86_64 Linux。
