# Issue 0015 · 交换独立效应的顺序会改变泛型错误分派

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 已复现原生结果错误和前端误拒。** 两个操作分别声明、无类型参数，且没有开放行尾。交换它们在函数返回类型里的顺序，前端就把同一函数类型拆成两个身份。用这个类型实例化错误枚举后，程序可以观察到两个错误分支。该例没有执行效应，也没有安装处理器。

## 最小原生复现

```flurry
effect alpha() -> i32;
effect beta() -> i32;
typealias Left = fn() -> #[alpha, beta] i32;
typealias Right = fn() -> #[beta, alpha] i32;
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

按[行相等与限定归一](../docs/type/rows.md#组合与限定归一)，不同操作可以交换，同类前缀连接，空限定消去。按[类型身份](../docs/type/type-identity.md)和[错误限定类型](../docs/type/qualified-types/error-type.md)，相同实参给出同一错误实例。故两次都应命中 `Right`，得到 **22**。实际 `check` 通过，O0、O2 均为 **12**。只改变形参类型的写法就改变了可观察分派。

下表仅替换 `Left` 和 `Right` 中 `fn() ->` 后面的部分。最后一行另声明 `enum AlphaErr { Bad }` 和 `enum BetaErr { Missing }`。

| 左 | 右 | 应得 | O0、O2 |
|---|---|---:|---:|
| `#[alpha, beta] i32` | `#[beta, alpha] i32` | 22 | 12 |
| `#alpha #beta i32` | `#[alpha, beta] i32` | 22 | 12 |
| `#alpha #alpha i32` | `#[alpha, alpha] i32` | 22 | 12 |
| `#[alpha, beta, alpha] i32` | `#[beta, alpha, alpha] i32` | 22 | 12 |
| `#[] i32` | `i32` | 22 | 12 |
| `#alpha i32` | `#[alpha] i32` | 22 | 22 |
| `#[alpha, alpha] i32` | `#alpha i32` | 12 | 12 |
| `#alpha i32` | `#beta i32` | 12 | 12 |
| `![AlphaErr, BetaErr] i32` | `![BetaErr, AlphaErr] i32` | 22 | 22 |

## 从类型相等定位到分派

在第一例中保留操作和别名，分别做以下替换。

- 只求 `pure comptime fn same(a: Type, b: Type) -> bool = a == b;`，将 `same(Left, Right)` 冻结为常量。结果为 false。
- 定义 `fn transfer(f: Left) -> Right { f }` 和返回 0 的入口，检查报 E2202。两种前缀写法也报 E2202。空限定这组能转交函数值，但比较仍为 false。
- 保留错误定义，把 `make` 改为无参数、只返回 `!LabelErr<Left> i32`，只构造左分支。以 `LabelErr<Right>.Hit` 和通配分支消去，检查报 E2243。交换两个错误标签的对照组可以通过，且命中具名分支。

由此可在生成机器码前观察到分歧。仅调整物理参数槽的排序无法纠正已经选错的类型身份。

## 形式化判据与实现线索

对闭行，把每层逐次连接。对每个完整操作身份 `k`，记录它在连接序列中的有序 occurrence 见证。交换相邻且身份不同的两项时，任一 `k` 最多保留其中一项，各投影不变。相同操作的两个不同见证反序则会改变投影。见证表示层次，不能用源行号作身份。

本轮用 Lean 4.36.0 检查了上述交换、连接、空前缀和同名保序性质。下面是可独立重放的分派推论。`respects` 明示了从行语义到错误身份所需的前提，当前观测与该前提冲突。

```lean
import Std
abbrev Entry := Nat × Nat
abbrev Layers := List (List Entry)
def trace (r : Layers) (op : Nat) : List Nat :=
  (r.flatten.filter (fun e => e.1 == op)).map Prod.snd

theorem dispatch {K : Type} (identity : Layers → K)
    (respects : ∀ x y, trace x = trace y → identity x = identity y)
    (select : K → Nat) (l r : Layers) (hr : trace l = trace r) (hit : select (identity r) = 2) :
    10 * select (identity l) + select (identity r) = 22 := by
  rw [respects l r hr, hit]
```

[签名构造](../compiler/fcu_elab/src/sigs.rs#L1890)为每层建立 `Computation`。[语义池](../compiler/semantic_pool/src/pool.rs#L1653)写入结果、长度与各操作的输入顺序，[类型摘要](../compiler/fcu/src/hash/term.rs#L243)也逐层按序编码。对照[错误行规范化入口](../compiler/semantic_pool/src/pool.rs#L1351)。这些位置解释了不同拼写如何被保留下来，尚未证明某一处是唯一根因。

**验收**　同时检查类型比较、函数值转交、单标签覆盖和双标签原生分派。保留表中两个负对照。对符号操作身份尚未证明不等的情形保留约束，不能无条件排序或按名字去重。本例不判断动态路由、跨模块链接或开放行统一。

## 复现环境

2026-12-13，Linux x86_64。编译器来自 `dev@be4d504f` 加构建时既有工作区改动，构建前后核对了 `compiler/` 差异。标准库从该提交单独导出，避免并行工作影响。私有开发版 luna 的 SHA-256 为 `2a9adce107de7e976e10bbcc5d48ec8192225d62101f3fdf0c747ec80e19e307`。首例另用独立空缓存复测，结果相同。编译器、检查、构建均退出 0，表中数字为用户程序的退出值。未重跑全量工作区测试。

从仓库根目录执行。把首段保存到新目录 `$work/case.fl`，同组其它例换用新的文件名。Lean 片段可另存为 `Check.lean` 执行 `lean -DwarningAsError=true Check.lean`。

```bash
work=$(mktemp -d)
git archive be4d504f library | tar -x -C "$work"
LUNA_SKIP_AUTO_FMT=1 python3 -B development/command.py --timeout 500 -- \
  python3 -B development/build_host_driver.py "$work/luna"
# 在此处保存 case.fl
python3 -B development/reproduce.py --binary "$work/luna" --timeout 40 -- \
  check "$work/case.fl" --sysroot "$work/library" --cache-dir "$work/cache" -j 2
for level in 0 2; do
  python3 -B development/reproduce.py --binary "$work/luna" --timeout 40 -- \
    build "$work/case.fl" --opt-level "$level" -o "$work/out$level" \
    --sysroot "$work/library" --cache-dir "$work/cache" -j 2 || break
  code=0
  timeout 5 "$work/out$level" || code=$?
  printf 'O%s = %s\n' "$level" "$code"
done
```
