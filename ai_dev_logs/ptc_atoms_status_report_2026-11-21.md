# PTC 拟支持原子命题（A01–A19）现状调研报告（2026-11-21）

> 调研者：hydrogen（仅分析；依据 `docs/type/propositional-constraints/atoms.md`、`compiler/ptc/src/` 与 `compiler/nir/src/program.rs`、`compiler/nir/src/types.rs` 逐项核对）

## 1. 总体进度

在正式设计 [`docs/type/propositional-constraints/atoms.md`](../docs/type/propositional-constraints/atoms.md) 规划的 **19 类核心原子模式（A01–A19）** 中：
- **已作为独立 `ptc::Atom` 实现**：**4 类**（`TypeEqual` / `IntLe` / `Kind` / `Trait`）。
- **已接入 `nir::program::TypePredicate`（可在函数签名/约束中保留）**：**3 类**（`Equal`、`Kind`、`Trait`；`IntLe` 目前仅存在于 `ptc` 内部，尚未进入 `nir::TypePredicate`）。
- **尚未成为独立 `ptc::Atom`**：**15 类**（其中行理论 `A16`–`A18` 与头形状 `A06` 在 `TypeEqual` / `declaration_theory` / `type_resolution` 中已有部分内部逻辑，其余尚未实现）。

---

## 2. A01–A19 逐项覆盖矩阵

| 编号 | 规划原子模式 | 当前 `ptc::Atom` / `nir::TypePredicate` 状态 | 实现位置与当前能力边界 |
| --- | --- | --- | --- |
| **A01** | `Eq(sort, a, b)` | **已实现**（`Atom::TypeEqual` / `TypePredicate::Equal`） | `ptc/src/lib.rs`, `congruence.rs`, `declaration_theory.rs`, `error_results.rs`, `effects.rs`：支持 EUF、构造子同余、有限树无环（occurs）检查、opaque NF 与 `Tuple`/`List` 形状区分、错误行集合相等、效应行有序同余。 |
| **A02** | `Kind(T, k)` | **已实现（部分类别）**（`Atom::Kind` / `TypePredicate::Kind`） | `ptc/src/classification.rs`, `nir/src/types.rs:146`：已支持 9 种 `TypeKind`（`Boolean`、`Symbol`、`Integer`、`SignedInteger`、`UnsignedInteger`、`FloatingPoint`、`Tuple`、`Pointer`、`Function`）及 `Signed/Unsigned => Integer` 蕴含；**缺少** `struct`、`enum`、`union`、`newtype`、module 等名义类别。 |
| **A03** | `InUniverse(T, u)` | **未实现** | 无对应原子与宇宙理论。 |
| **A04** | `Qualified(T, q)` | **未实现** | 无独立限定原子（仅在 `TypeEqual` 内比较 `Optional`/`ErrorResult`/`Computation` 结构）。 |
| **A05** | `HasSlot(T, s)` | **未实现** | 无字段/位置/variant 存在性原子。 |
| **A06** | `HasHeadShape(n, h)` | **未成独立原子（部分内部逻辑）** | `declaration_theory.rs` 与 `type_resolution` 在结构视图发现中检查外层头形状，但未作为 `ptc::Atom` 暴露给布尔公式。 |
| **A07** | `Matches(d, x, p)` | **未实现** | 无模式匹配原子。 |
| **A08** | `Compatible(d, a, b)` | **未实现** | 无部分信息相容原子。 |
| **A09** | `Subtype(A, B)` | **未实现** | 无方向性子类型原子。 |
| **A10** | `Implements(x, t, world)` | **已实现**（`Atom::Trait` / `TypePredicate::Trait`） | `ptc/src/traits.rs`：校验 `Type` 主体与 `Type \| ComptimeValue` 参数，经 world proof adapter 对接 `type_resolution` 实例选择与否定判据。 |
| **A11** | `NotSized(T, target)` | **未实现** | 尚无 `is_not_sized` 表示性质原子。 |
| **A12** | `IntLe(a, b)` | **仅 `ptc` 内部实现**（`Atom::IntLe`，**未接入 `nir::TypePredicate`**） | `ptc/src/integer.rs`：已实现 `x + a <= y + b` 数学整数差分逻辑图、`i128` 范围守卫及 `IntegerBoundProof`；但 `nir::TypePredicate` 尚无对应变体，无法从 NIR 签名直接传入。 |
| **A13** | `IntCongruent(a, r, m)` | **未实现** | 无模同余原子。 |
| **A14** | `BVUnsignedLe(a, b, w)` | **未实现** | `ptc` 尚未接入定宽无符号位向量理论（`bitvec_opt` 属独立 crate）。 |
| **A15** | `BVSignedLe(a, b, w)` | **未实现** | `ptc` 尚未接入定宽有符号位向量理论。 |
| **A16** | `RowContains(k, R, l)` | **未成独立原子** | 错误行成员判断目前内嵌于 `error_results.rs` 的 `TypeEqual` 反驳逻辑中，未独立成原子。 |
| **A17** | `RowSubset(error, R, S)` | **未成独立原子** | 未作为独立 `ptc::Atom` 暴露。 |
| **A18** | `RowDisjoint(error, R, S)` | **未成独立原子** | 未作为独立 `ptc::Atom` 暴露。 |
| **A19** | `PredicateCall(def, args, deps)` | **未实现** | 尚不支持 `comptime predicate` 调用作为独立核心原子接入求解器。 |

---

## 3. 核心结论与当前缺口

1. **已能支撑的当前主线**：`TypeEqual`（含结构/错误行/效应行/opaque NF）+ 9 种基础 `TypeKind` + `Trait` 已足够支撑目前的泛型约束、trait 选择、条件实现与基础 occurrence typing。
2. **近期最直接的断层**：
   - `IntLe` 已在 `ptc/src/integer.rs` 完成求解器，但尚未在 `nir::TypePredicate` 暴露，导致依赖整数比较的类型命题尚不能通过 `TypePredicate` 端到端下传。
   - `TypeKind` 尚未覆盖 `struct` / `enum` / `newtype` 等名义分类；`NotSized`（A11）、`HasSlot`（A05）、`Qualified`（A04）等类型反射／布局性质命题仍空缺，限制了 `Type.predicates.*` 的完整落地。
   - `PredicateCall`（A19）、`BVUnsignedLe`/`BVSignedLe`（A14–A15）与独立行原子（A16–A18）尚待后续接入。
