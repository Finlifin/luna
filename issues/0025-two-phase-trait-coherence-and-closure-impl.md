# Issue 0025 · Trait 两相一致性、缺相禁回退、`pure comptime trait` 实现相检查与闭包主体禁令四项规范违背

- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490)

**已修复（原报告标注：待修复）· 严重度：High（Trait Coherence / Resolution & Subject Eligibility Soundness）。** 对[Trait 的 comptime/runtime 两相](../docs/comptime/the-comptime-phases-of-traits.md)与[闭包环境限定](../docs/type/qualified-types/closure-type.md)的专项审计发现 4 项编译器实现直接违背正式规范的行为：
1. **跨相重叠冲突被放行（C25-A）**：同一 trait 的 `impl`（runtime phase）与 `comptime impl`（comptime phase）在同精度头重叠时被当成互不相交的独立域跳过检查，直接违背两相共享 coherence 规则。
2. **特化实现缺相时错误回退到通配 `comptime impl`（C25-B）**：当更精确的实现关系（如 `impl Dual for i32`）未提供 comptime phase 时，编译器未报缺相错误，反而静默回退选择了精度更粗的通配实现 `comptime impl Dual for T`。
3. **`pure comptime trait` 接受普通 runtime `impl`（C25-C）**：对 `pure comptime trait` 编写不带 `comptime` 修饰的普通 `impl` 未被拒绝。
4. **闭包类型被允许作为用户 `impl` 的主体（C25-D）**：对 `%c fn() -> i32` 编写用户 trait `impl` 未被拒绝。

## 最小复现

### C25-A · 两相共享 coherence 漏报重叠冲突

```flurry
use attrs.comptime_phase;

trait Dual {
    fn rt(*self) -> i32;
    ^comptime_phase
    comptime fn ct(self) -> i32;
}

struct Pair where A, B { a: A, b: B }
struct TagA {}
struct TagB {}

impl Dual for Pair<TagA, T> where T {
    fn rt(*self) -> i32 { 1i32 }
}

comptime impl Dual for Pair<U, TagB> where U {
    ^comptime_phase
    comptime fn ct(self) -> i32 { 2i32 }
}

fn main() -> i32 { 0i32 }
```

按[Trait 的 comptime/runtime 两相](../docs/comptime/the-comptime-phases-of-traits.md#共同实现关系与共享-coherence)（第 103 行）：“Trait 的 runtime phase 与 comptime phase 共享同一个实现世界、结构精度排序与一致性检查。不能仅因实现相不同，就允许两个同精度实现产生重叠冲突。”两份实现头在共同实例 `Pair<TagA, TagB>` 上同精度重叠且并非同一归一头的互补 phase，必须报 coherence 冲突。实际 `check` 零报错通过，O0/O2 均退出 `0`。

### C25-B · 最精确实现缺少 comptime phase 时静默回退到通配实现

```flurry
use attrs.comptime_phase;

trait Dual {
    fn rt(*self) -> i32;
    ^comptime_phase
    comptime fn ct(self) -> i32;
}

impl Dual for T where T {
    fn rt(*self) -> i32 { 1i32 }
}

comptime impl Dual for T where T {
    ^comptime_phase
    comptime fn ct(self) -> i32 { 10i32 }
}

impl Dual for i32 {
    fn rt(*self) -> i32 { 2i32 }
}

const C: i32 = comptime { (5i32).ct() };
fn main() -> i32 { C }
```

按[Trait 的 comptime/runtime 两相](../docs/comptime/the-comptime-phases-of-traits.md#共同实现关系与共享-coherence)（第 107 行）：“查询按统一的结构精度选定实现关系后，检查该关系是否已提供所需 phase：若所选最精确实现关系缺少该 phase，直接诊断缺相错误，不会因为缺相而退回到精度较粗的其他实现。”对 `i32` 最精确的实现关系是 `impl Dual for i32`（精度 1），它未提供 comptime phase，因此 `(5i32).ct()` 必须报错拒绝。实际 `check` 通过，O0/O2 均返回 **10**（静默回退到精度 0 的 `comptime impl Dual for T`）。

### C25-C · `pure comptime trait` 接受普通 `impl`

```flurry
pure comptime trait OnlyCt {
    comptime fn val(self) -> i32;
}

struct S { x: i32 }

impl OnlyCt for S {
    comptime fn val(self) -> i32 { self.x }
}

fn main() -> i32 { 0i32 }
```

按[Trait 的 comptime/runtime 两相](../docs/comptime/the-comptime-phases-of-traits.md#仅含-comptime-phase-的接口)（第 43 行）：“实现仍显式使用 `comptime impl`，派生仍使用 `comptime derive`。普通 `impl` 或 `derive` 不能为它建立空的 runtime 相，也不自动改写为 comptime 形式。”实际 `check` 零报错通过。

### C25-D · 用户为闭包类型声明 `impl` 未被拒绝

```flurry
trait Marker { fn mark(*self) -> i32; }

impl Marker for %c fn() -> i32 where c: Type.vars.Closure {
    fn mark(*self) -> i32 { 1i32 }
}

fn main() -> i32 { 0i32 }
```

按[闭包环境限定](../docs/type/qualified-types/closure-type.md#主体与上下文)（第 28 行）与[实现选择](../docs/traits/implementation-resolution.md#匹配与适用性)（第 37 行）：“闭包类型不作为用户 impl 的主体，泛型实现也不能绕过这一资格限制。”实际 `check` 零报错通过。

## 对照总结

| 用例 | 违反的正式规范 | 预期 | 实际 `check` | O0 / O2 |
|---|---|---|---|---|
| 外部 trait 孤儿规则 `impl Eq for Tuple<T, Local>`（对照） | `docs/traits/coherence.md#L33` | 拒绝（`E2601`） | 拒绝（`E2601`） | — |
| 运行时调用 `pure comptime trait` 方法（对照） | `the-comptime-phases-of-traits.md#L88` | 拒绝 | 拒绝（`E2266`） | — |
| C25-A：跨相重叠 `Pair<TagA, T>` vs `Pair<U, TagB>` | `the-comptime-phases-of-traits.md#L103` | 拒绝（coherence 冲突） | **误收** | `0` / `0` |
| C25-B：特化 `impl Dual for i32` 缺 comptime phase 回退通配 | `the-comptime-phases-of-traits.md#L107` | 拒绝（缺相错误） | **误收** | `10` / `10` |
| C25-C：`pure comptime trait` 写普通 `impl` | `the-comptime-phases-of-traits.md#L43` | 拒绝 | **误收** | `0` / `0` |
| C25-D：用户 `impl Marker for %c fn() -> i32` | `closure-type.md#L28` | 拒绝 | **误收** | `0` / `0` |

## 实现线索

1. **跨相重叠跳过（C25-A）**：[`compiler/fcu_tyres/src/coherence.rs:13`](../compiler/fcu_tyres/src/coherence.rs#L13) 的模块注释与 [`coherence.rs:404-411`](../compiler/fcu_tyres/src/coherence.rs#L404-L411) 明确写成了与规范相反的逻辑：
   ```rust
   if hdr_a.trait_decl != hdr_b.trait_decl
       || !QueryPhase::phases_overlap(hdr_a.phase, hdr_b.phase)
   {
       report.assessments.push((decl_a, decl_b, PairAssessment::SeparateDomain));
       continue;
   }
   ```
   正确规则应为：同一 trait 的两份实现即使 phase 不同，仍必须进入统一的重叠检测；**只有当两份实现的归一头（normalized head）与适用条件完全一致且 phase 互补（一为 `Runtime`、一为 `Comptime`）时**，才合并为同一实现关系的互补 phase，其余同精度重叠（如 `Pair<TagA, T>` 与 `Pair<U, TagB>`）一律报重叠冲突。
2. **缺相回退到低精度实现（C25-B）**：[`compiler/fcu_tyres/src/impl_select.rs:426-530`](../compiler/fcu_tyres/src/impl_select.rs#L426-L530) 虽然把缺相候选记录在 `wrong_phase: Vec<(u32, DeclId, ImplPhase)>`（含其结构精度 `precision`），但在计算 `max_app_prec`（L473）与提交胜出者（L512-519）时**从未与 `wrong_phase` 中的最大精度比较**，导致更高精度的 `wrong_phase` 候选被忽略，错误提交精度更低的 `applicable` 候选。正确逻辑应先在 `applicable ∪ pending ∪ wrong_phase` 上按统一结构精度确定最精确实现关系，若最精确关系仅在 `wrong_phase`（且无同头互补 phase 覆盖所需相），立即返回缺相错误。
3. **`pure comptime trait` 普通 `impl`（C25-C）**：在 `impl` 声明 elaboration / coherence 校验入口缺少对 `is_pure_comptime_trait(trait_decl) && impl_phase != ImplPhase::Comptime` 的显式拒绝（同时 `derive` 亦须强制 `comptime derive`）。
4. **闭包主体禁令（C25-D）**：在 `impl` 主体资格校验中缺少对 `TermData::Closure | TermData::ContextualClosure` 的拒绝（以及泛型候选匹配到闭包主体时的资格排除，见 `implementation-resolution.md#L37`）。

**验收条件**：
- C25-A 报 coherence 重叠冲突，同时合法的同一归一头互补两相实现（如 `impl Dual for T where T` + `comptime impl Dual for T where T`，以及 `impl Dual for DeviceTag` + `comptime impl Dual for DeviceTag`）继续通过。
- C25-B 报缺相错误，不再回退到 `comptime impl Dual for T`；补写 `comptime impl Dual for i32` 后再通过并命中 `i32` 实现。
- C25-C 对 `pure comptime trait` 的普通 `impl`/`derive` 静态报错；改为 `comptime impl`/`comptime derive` 后通过。
- C25-D 对用户 `impl ... for %c fn(...)` 静态报错。

## 复现环境

2026-12-13，Linux x86_64。基准二进制 `/home/fin/luna/tmp/formals/row-layout-consistency/temp/luna`（SHA-256 `2a9adce107de7e976e10bbcc5d48ec8192225d62101f3fdf0c747ec80e19e307`），配套干净 sysroot `/home/fin/luna/tmp/formals/row-layout-consistency/library`。以 `check` 及 `build --opt-level 0/2` 实测确认。
