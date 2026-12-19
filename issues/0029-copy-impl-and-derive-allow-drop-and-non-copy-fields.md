# Issue 0029 · `impl Copy` 与 `derive Copy` 未检查字段可复制性与传递 `Drop`，安全代码可直接双重释放任意 `Drop` 资源并复制仿射值

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 严重度：Critical（Safe Soundness / Double-Free of `Drop` Resources & Affine `Once` Violation）。** 在纯安全代码（零 `unsafe`）中，只要将任意带 `Drop` 的类型（如 `String`、`Vec`、`Box` 或用户自定义析构类型 `Inner`）或任意非 `Copy` 仿射类型包装进一层 `struct Wrap { inner: Inner }`，即可通过 **`impl Copy for Wrap {}`** 或 **`derive Copy for Wrap;`** 静默通过检查：
1. **安全代码双重释放（Double-Free）**：`let b = a;` 按位复制 `Wrap` 后再分别取出 `let x = a.inner; let y = b.inner;`，两个独立持有的 `Inner` 副本都会触发 `Inner.drop()`（实测 `drops == 2`）。
2. **静默抑制字段析构（Resource Leak）**：若不手动解出 `a.inner`，因 `Wrap` 被标记为 `Copy`，清理规划器直接跳过整个 `Wrap` 的析构，导致 `Inner.drop()` 一次都不执行（实测 `drops == 0`）。
3. **违反 `Once` 仿射契约**：对包含非 `Copy` 仿射字段 `Ticket` 的 `Wrap` 执行 `derive Copy for Wrap;`，`check` 通过且允许将同一份 `Ticket` 消费两次（`eat(a.t) + eat(b.t) == 14`）。

## 最小原生复现

### C29-A · `derive Copy for Wrap;` 触发安全代码双重 `Drop`（`drops == 2`）

```flurry
struct Inner { id: i32, log: *i32 }
impl Drop for Inner {
    fn drop(*self) { self.log.*.* = self.log.*.* + 1i32; }
}
impl Clone for Inner {
    fn clone(*self) -> Self { Inner { id: self.id.*, log: self.log.* } }
}

struct Wrap { inner: Inner }
derive Clone for Wrap;
derive Copy for Wrap;

fn main() -> i32 {
    var drops = 0i32;
    do {
        let a = Wrap { inner: Inner { id: 1i32, log: drops.ref } };
        let b = a;
        let x: Inner = a.inner;
        let y: Inner = b.inner;
        let _ = x.id + y.id;
    };
    drops
}
```

按[Once、Clone、Copy](../docs/resource-management/once-clone-copy.md#copy)（第 79–81 行）：“字段都可 Copy 是派生的检查条件……复制不得重复独占终结责任。”按 `impl Copy for Wrap {}` 与 `derive Copy for Wrap;` 均必须拒绝含非 `Copy` 字段或含 `Drop` 字段的类型。实际 `check` 零报错通过，O0 与 O2 均返回 **2**（同一 `Inner` 被 `Drop` 两次）。

### C29-B · `derive Copy` 绕过 `Once` 重复消费非 `Copy` 仿射结构体

```flurry
struct Ticket { id: i32 }
impl Clone for Ticket {
    fn clone(*self) -> Self { Ticket { id: self.id.* } }
}
struct Wrap { t: Ticket }
derive Clone for Wrap;
derive Copy for Wrap;

fn eat(t: Ticket) -> i32 { t.id }

fn main() -> i32 {
    let a = Wrap { t: Ticket { id: 7i32 } };
    let b = a;
    eat(a.t) + eat(b.t)
}
```

`Ticket` 未实现 `Copy`，但 `derive Copy for Wrap;` 零报错通过，O0 与 O2 均返回 **14**（同一份仿射值被按值交付两次）。

## 正反对照组

| 用例 | 写法 | 规范预期 | 实际 `check` | O0 / O2 |
|---|---|---|---|---|
| 同类型直接 `impl Copy` + `impl Drop`（对照） | `impl Drop for Bomb` + `impl Copy for Bomb` | 拒绝（`E2001`） | 拒绝（`E2001`） | — |
| 同类型直接 `derive Copy` + `impl Drop`（对照） | `impl Drop for Bomb` + `derive Copy for Bomb` | 拒绝（`E2001`） | 拒绝（`E2001`） | — |
| `impl Copy` 缺少父 trait `Clone`（对照） | `impl Copy for NoClone {}` | 拒绝（`E2237`） | 拒绝（`E2237`） | — |
| `impl Copy` 含 `Drop` 字段并解出（C29-A1） | `struct Wrap { inner: Inner }` + `impl Copy` | 拒绝 | **误收** | `2` / `2`（双重释放） |
| `derive Copy` 含 `Drop` 字段并解出（C29-A2） | `struct Wrap { inner: Inner }` + `derive Copy` | 拒绝 | **误收** | `2` / `2`（双重释放） |
| `impl Copy` 含 `Drop` 字段不解出 | `let a = Wrap { inner }; let b = a;` | 拒绝 | **误收** | `0` / `0`（静默跳过析构） |
| `derive Copy` 含非 `Copy` 字段（C29-B） | `struct Wrap { t: Ticket }` + `derive Copy` | 拒绝 | **误收** | `14` / `14`（重复消费） |
| `derive Copy` 含非 `Copy` 且无 `Clone` 字段 | `struct Wrap { inner: NonCopy }` + `derive Copy` | 拒绝 | **误收** | `0` / `0` |

## 实现线索

根因位于 [`compiler/fcu_elab/src/sigs.rs:5140-5193`](../compiler/fcu_elab/src/sigs.rs#L5140-L5193)：

1. 在第 5151–5161 行，`conflicts_copy_drop` **只检查了当前主体类型 `subj_decl` 自身是否直接实现了 `Drop`**（`has_impl(drop_tr)`），与紧随其后的 `Linear` 检查调用递归辅助函数 `is_nominal_structurally_linear(pt.fcu, subj_decl, 0)`（第 5164 行）形成鲜明对比。
2. 对 `impl Copy for S` 与 `derive Copy for S`（以及 `enum` 变体载荷、`Tuple`/`Array`/泛型参数化结构体实例化），**从未递归核验所有字段/变体载荷满足 `Copy` 且无传递 `Drop`**；且对于泛型 `struct Wrap<T> { inner: T }`，`impl Copy for Wrap<T> where T`（缺少 `T :- Copy` 约束）同样必须被拒绝。

**验收条件**：
- 为 `impl Copy` 与 `derive Copy` 补齐结构递归校验：任何字段或枚举变体载荷若包含直接或传递 `Drop`、或未满足 `Copy` 约束（泛型字段须由 `where` 约束证明 `FieldTy :- Copy`），一律静态拒绝（对 `derive Clone` 亦核验所有字段满足 `Clone`）。
- 上表全部 5 个误收用例均被静态拒绝；所有字段均已实现 `Copy` 且无 `Drop` 的合法 `struct`/`enum`/`newtype` 继续通过。

## 复现环境

2026-12-13，Linux x86_64。基准二进制 `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`（SHA-256 `2a9adce107de7e976e10bbcc5d48ec8192225d62101f3fdf0c747ec80e19e307`），配套干净 sysroot `/home/fin/luna/tmp/formals/row-layout-consistency/library`。以 `check` 及 `build --opt-level 0/2` 实测确认。
