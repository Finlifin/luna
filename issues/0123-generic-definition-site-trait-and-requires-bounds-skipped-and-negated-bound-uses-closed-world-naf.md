# Issue 0123: `enforce_instantiated_capabilities` Skips Definition-Site Trait/`requires` Bounds on Rigid Generics and Discharges `requires not (T :- Trait)` via Closed-World Negation-as-Failure

- **Severity**: High / Critical (Spec Violation of Ordinary Definition-Site Checking + Open-World Negative-Bound Coherence Violation)
- **Status**: Resolved (ordinary definition-site checks for `TraitBound`/`NotTraitBound`/`TypeEq`/`TypeNeq`/`ComptimePred` enforced in `enforce_instantiated_capabilities`; closed-world NAF replaced by DR-0013 A1 open-world negative bound discharge with explicit `impl not C for T`, PTC hypotheses, built-in mutual exclusions, and closed local orphan pairs per `docs/traits/coherence.md:52`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:20810-20829` (`is_checkable_subj` returns `false` for `TermData::Rigid` and `TermData::Bound`)
  - `compiler/fcu_elab/src/exprs.rs:20973-20994` (`ClauseItem::TraitBound` skipped whenever `!is_checkable_subj(inst_subj)`)
  - `compiler/fcu_elab/src/exprs.rs:20995-21036` (`ClauseItem::NotTraitBound` skipped on rigid generics AND discharged via closed-world negation-as-failure `!check_trait_sat(...)` on concrete types!)
  - `compiler/fcu_elab/src/exprs.rs:21049-21053, 21070-21086` (`TypeEq`/`TypeNeq` and `ComptimePred` silently skipped when operands contain rigid generic parameters!)

## Authoritative `docs/` Citation

- [`docs/comptime/normalization-and-instantiation.md`](../docs/comptime/normalization-and-instantiation.md#L35-L43):
  > | 上下文 | 检查规则 |
  > |---|---|
  > | ordinary | 要求规定的操作合法性检查在 normalization 完成 |
  > | loose | 允许相应约束检查留到 instantiation；当前即可发现的错误仍须检查 |
- [`docs/comptime/normalization-and-instantiation.md`](../docs/comptime/normalization-and-instantiation.md#L61):
  > ordinary 中要求完成的证明不能以“求解结果未知”冒充成功；无法满足相应要求时为编译错误。
- [`docs/traits/declarations.md`](../docs/traits/declarations.md#L89):
  > 否定要求放进子句的 requires，例如 `where T :- A + B, requires not (T :- C)`。**否定需要有效证明；没有找到 C 的实现或查询仍未决，不自动证明 T 不满足 C。**

## Minimal Self-Contained Repros

### Repro 1 — Ordinary Generic Function Skips Positive Trait Bound (`pos_bound_generic_bypass.fl`)

```flurry
trait Secret {
    fn tag() -> i32;
}
struct Plain {}

fn need_secret(x: T) -> i32 where T :- Secret {
    let _ = x;
    1
}

-- Ordinary (non-loose) generic fn without `where U :- Secret`:
fn bad_generic(x: U) -> i32 where U {
    need_secret(x)
}

pub fn main() -> i32 { 0 }
```

### Repro 2 — Ordinary Generic Function Accepts Direct Contradiction `U :- Marker ∧ ¬(U :- Marker)` (`neg_bound_bypass1.fl`)

```flurry
trait Marker {}
struct Foo {}
impl Marker for Foo {}

fn only_non_marker(x: T) -> i32 where T, requires not (T :- Marker) {
    let _ = x;
    42
}

-- Direct logical contradiction: U explicitly requires Marker yet calls `not (T :- Marker)`!
fn contradict_generic(x: U) -> i32 where U :- Marker {
    only_non_marker(x)
}

fn open_generic_bypass(x: U) -> i32 where U {
    only_non_marker(x)
}

pub fn main() -> i32 {
    contradict_generic(Foo {}) + open_generic_bypass(Foo {})
}
```

### Repro 3 — Ordinary Generic Function Skips `requires T == i32` (`req_eq_generic.fl`)

```flurry
fn only_i32(x: T) -> i32 where T, requires T == i32 {
    let _ = x;
    42
}

-- Unconstrained U without `requires U == i32` (silently accepted!):
fn bad_eq_caller(x: U) -> i32 where U {
    only_i32(x)
}

pub fn main() -> i32 { 0 }
```

### Repro 4 — Open-World Negative Bound Discharged by Negation-as-Failure (`coh3_negative_bound_open_world.fl`)

```flurry
trait Marker {}
fn only_non_marker(x: T) -> i32 where T, requires not (T :- Marker) {
    let _ = x;
    42
}
struct Bar {}
pub fn main() -> i32 {
    -- `Bar` has NO negative proof of `not (Bar :- Marker)`!
    only_non_marker(Bar {})
}
```

## Expected vs Actual Output

Commands executed with `tmp/formals/deep-audit/luna-current` (`sound/fixes@24530a89`, `--sysroot tmp/formals/deep-audit/library-s1-w34`):

| Repro | Expected (`luna check`) | Actual (`luna check` / `build`) |
|---|---|---|
| `pos_bound_generic_bypass.fl` (`bad_generic` calling `T :- Secret`) | Error `E2237`: `U` does not satisfy `Secret` in ordinary normalization | **`luna check` exits 0** (FALSE ACCEPT!) |
| `neg_bound_bypass1.fl` (`contradict_generic` with `U :- Marker` calling `not (T :- Marker)`) | Error `E2237` at definition site (`contradict_generic` & `open_generic_bypass`) | **`luna check` exits 0** (only fails later in `luna build` during monomorphization!) |
| `req_eq_generic.fl` (`bad_eq_caller` calling `requires T == i32`) | Error `E2237`: `U == i32` not proved in ordinary normalization | **`bad_eq_caller` produces ZERO errors** (only `bad_eq_contra` with `U == u64` fails) |
| `coh3_negative_bound_open_world.fl` (`only_non_marker(Bar {})`) | Error: `not (Bar :- Marker)` has no negative proof (absence of impl is NOT a negative proof per `docs/traits/declarations.md:89`) | **`luna check` exits 0**, **`O0=42`**, **`O2=42`**! |

## Formal Z3 Proof

Verified via `python3 tmp/formals/deep-audit/round-84a05d05/verify_w21_soundness.py`:
- `[PASS 5]` Open-world NAF contradiction proven: `PkgA` assumes `¬impl_in_pkgA ⇒ ¬(Bar :- Marker)`, while linked world has `impl_in_pkgB ⇒ (Bar :- Marker)`.
- `[PASS 6]` Direct contradiction `Marker(U) ∧ ¬Marker(U)` is UNSAT, yet `luna check` exits 0 on `contradict_generic`.

## Root Cause Analysis

In `compiler/fcu_elab/src/exprs.rs:20741-21091` (`enforce_instantiated_capabilities`):
1. **Definition-site checks are skipped for all rigid generic parameters**:
   - `is_checkable_subj` (lines 20810-20829) requires `is_closed_concrete_term_rec(...)` and explicitly excludes `TermData::Rigid` and `TermData::Bound`.
   - Line 20973 (`TraitBound`), line 21015 (`NotTraitBound`), lines 21049-21053 (`TypeEq`/`TypeNeq`), and line 21074 (`ComptimePred`) all silently `continue` / skip enforcement whenever the instantiated subject is a rigid type parameter `U`, WITHOUT checking `lex_caps` or PTC entailment in ordinary (non-`loose`) context!
   - Thus every ordinary generic `fn` behaves like an unchecked C++ template for `where` trait bounds, `requires not (...)`, `requires T == U`, and comptime predicates, violating `docs/comptime/normalization-and-instantiation.md:39, 61, 95`.
2. **Closed-world negation-as-failure for `NotTraitBound` (`exprs.rs:21015-21035`)**:
   - Line 21017 checks `if check_trait_sat(...) { emit_error(...) }` and otherwise **succeeds silently**!
   - Absence of an impl in the current lookup (`CapabilityOutcome::Unsatisfied`) is treated as a proof of `not (T :- Trait)`, directly violating `docs/traits/declarations.md:89` (*"没有找到 C 的实现或查询仍未决，不自动证明 T 不满足 C"*).

## Recommended Fix

1. **Enforce ordinary definition-site capability checking (`exprs.rs:20898-21088`)**:
   - When NOT in a `loose` / comptime context, check `TraitBound`, `NotTraitBound`, `TypeEq`/`TypeNeq`, and `ComptimePred` against `lex_caps` + `elab.ptc` even when `inst_subj` is `TermData::Rigid` (e.g. `U` in `fn bad_generic<U>`). Reject with `E2237` unless entailed by lexical capabilities, global impls, or PTC facts!
2. **Replace negation-as-failure for `NotTraitBound` with sound negative proof**:
   - Only discharge `requires not (T :- C)` when backed by a valid negative proof (explicit lexical `requires not (T :- C)` hypothesis, mutual exclusion such as `Linear` vs `Copy`/`Clone`/`Once` or `Drop` vs `Copy`, closed/non-user-implementable subject rules such as closure types or `Send`/`Sync` negative impls, or closed-package negative evidence) — NEVER merely because no positive impl was found!
