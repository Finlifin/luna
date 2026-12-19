# Issue 0352: Generic `impl`s and Parameterized Supertraits Completely Skip Supertrait Verification — 100%-Safe `Vec` Heap Use-After-Free, Double-Drop, `Send` Bypass, and LLVM Codegen ICE

- **Severity**: **Sev-0** (100%-safe heap use-after-free & double-drop, `Send`/`Sync` concurrency soundness bypass, and LLVM codegen crash via `missing linked callee 0`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `a68d3be2`. Originally: `Open` on `luna-s1-astra4` (`dev@f9e2bf73`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/pipeline.rs:588-670` (`validate_impl_coherence_and_conformance` step 2: `is_concrete_subj` gates out every generic `impl`, and `super_args_closed` skips every parameterized supertrait before substituting `effective_trait_args`)

## Authoritative `docs/` Citations

- `docs/traits/declarations.md:85`:
  > "`trait D :- A + B + C` 要求 D 的实现主体同时满足 A、B、C；`where T :- A + B + C` 对 T 提出相同的能力合取。各项都可以是带实参的完整 trait 表达式，不限于单个声明名。"
- `docs/traits/declarations.md:87`:
  > "合取要求每项能力分别成立，不合并各 trait 的声明身份，也不按书写顺序赋予同名成员优先级。提供 D 中同名方法不会自动创建父接口的实现。泛型环境有 D 的合法证据时，可以使用其要求的各项能力；实际调用仍保留各自来源。"

## Minimal Self-Contained Repros

### Repro A: 100%-Safe `Vec<i32>` Heap Use-After-Free via `SuperCopy :- Copy` (`p1g_vec_uaf2.fl`)

```flurry
use std.prelude.*;

trait SuperCopy :- Copy {}
impl SuperCopy for T where T {}

fn dup(x: T) -> Tuple<T, T>
where T, requires T :- SuperCopy
{
    (x, x)
}

fn main() -> i32 {
    var v: Vec<i32> = Vec<i32>.new();
    var i: i32 = 0;
    while i < 64 {
        v.push(11);
        i = i + 1;
    };
    let (a, b) = dup(v);
    builtin.mem.drop(a);
    var c: Vec<i32> = Vec<i32>.new();
    i = 0;
    while i < 64 {
        c.push(77);
        i = i + 1;
    };
    let p? = b.get(0) else { return 0; };
    p
}
```

### Repro B: 100%-Safe Double-Drop on Custom `Drop` Struct (`p1d_custom_drop.fl`)

```flurry
use std.prelude.*;

trait SuperCopy :- Copy {}
impl SuperCopy for T where T {}

struct DropCounter {
    out: *i32,
}
impl Drop for DropCounter {
    fn drop(*self) {
        let p: *i32 = self.*.out;
        p.* = p.* + 1;
    }
}

fn dup(x: T) -> Tuple<T, T>
where T, requires T :- SuperCopy
{
    (x, x)
}

fn main() -> i32 {
    var drops: i32 = 0;
    do {
        let g = DropCounter { out: drops.ref };
        let (a, b) = dup(g);
    };
    drops
}
```

### Repro C: 100%-Safe `Send` Bypass (`NotSend { p: *i32 }` Smuggled Across `T :- Send`) (`p1e_super_send_and_eq.fl`)

```flurry
use std.prelude.*;
use std.sync.Send;

trait SuperSend :- Send {}
impl SuperSend for T where T {}

struct NotSend {
    p: *i32,
}

fn require_send(x: T) -> i32
where T, requires T :- Send
{
    42
}

fn smuggle_send(x: T) -> i32
where T, requires T :- SuperSend
{
    require_send(x)
}

fn main() -> i32 {
    var v: i32 = 7;
    let ns = NotSend { p: v.ref };
    smuggle_send(ns)
}
```

### Repro D: Missing Supertrait Method Dispatch Crashes LLVM Backend (`p1f_super_method_ice.fl`)

```flurry
use std.prelude.*;

trait SuperEq :- Eq {}
impl SuperEq for T where T {}

struct NoEq {
    x: i32,
}

fn do_eq(a: T, b: T) -> bool
where T, requires T :- SuperEq
{
    a.eq(b.ref)
}

fn main() -> i32 {
    let a = NoEq { x: 1 };
    let b = NoEq { x: 1 };
    if do_eq(a, b) { 1 } else { 0 }
}
```

### Repro E: Concrete `impl` of Trait with Parameterized Supertrait (`trait Sub :- Sup<U> where U`) (`p1h_only_impl.fl`)

```flurry
trait Sup where U {
    fn tag(*self) -> i32;
}

trait Sub :- Sup<U> where U {}

struct Foo {}

impl Sub<i32> for Foo {}

fn main() -> i32 {
    0
}
```

## Expected vs Actual

- **Expected**:
  - Repros A–D MUST be rejected at compile time (`E2237`) because `impl Super* for T where T {}` does not prove `T :- Copy` / `T :- Send` / `T :- Eq` under its `where` clause.
  - Repro E MUST be rejected at compile time (`E2237`) because `Foo` does not implement `Sup<i32>`.
- **Actual** (verified with `tmp/formals/deep-audit/luna-current --sysroot library --cache-dir tmp/formals/deep-audit/cache-s1-astra4`):
  - **Repro A (`p1g_vec_uaf2.fl`)**:
    - `luna check`: exit `0`
    - `--opt-level 0`: builds (`0`), exits **`77`** (dangling `b.get(0)` reads `77` from `c`'s reused heap allocation after `builtin.mem.drop(a)` freed `v`'s buffer, then double-frees on exit!).
    - `--opt-level 2`: builds (`0`), exits **`77`**.
  - **Repro B (`p1d_custom_drop.fl`)**:
    - `luna check`: exit `0`
    - `--opt-level 0`: builds (`0`), exits **`2`** (`DropCounter.drop` executed **twice** on a single instance!).
    - `--opt-level 2`: builds (`0`), exits **`2`**.
  - **Repro C (`p1e_super_send_and_eq.fl`)**:
    - `luna check`: exit `0`
    - `--opt-level 0`: builds (`0`), exits **`42`** (`NotSend { p: *i32 }` satisfies `requires T :- Send` via `SuperSend :- Send`).
  - **Repro D (`p1f_super_method_ice.fl`)**:
    - `luna check`: exit `0`
    - `--opt-level 0`: fails in LLVM emission with ICE:
      `luna: error: CGU pkg6_mod0_s0 direct LLVM-C emission failed: (emit-error sink "missing linked callee 0 in _FL3FP20_p1f_super_method_iceN5_do_eqG1_tdP20_p1f_super_method_iceN4_NoEqG0_...")`
  - **Repro E (`p1h_only_impl.fl`)**:
    - `luna check`: exit `0` (`impl Sub<i32> for Foo {}` accepted without `impl Sup<i32> for Foo`).

## Root Cause Analysis

In `compiler/fcu_elab/src/pipeline.rs:588-670`:
1. Lines 590–597 compute:
   ```rust
   let is_concrete_subj = subject != TermId::ANY_TYPE
       && !crate::sigs::term_contains_any_marker(&fcu.pool, subject, 0)
       && !matches!(
           fcu.pool.view(subject),
           TermData::Bound { .. } | TermData::Rigid { .. }
       )
       && decode_param_decls(&fcu.pool, impl_hdr.type_params).is_empty();
   if is_concrete_subj && !trait_hdr.super_capabilities.is_empty() {
   ```
   Whenever an `impl` has **any** generic parameter (blanket `impl Sub for T where T` OR parameterized nominal `impl Sub for Wrap<T> where T`), `decode_param_decls(...).is_empty()` is `false`, so the **entire supertrait verification pass is skipped**.
   Yet downstream generic callers (`fn dup(x: T) where T, requires T :- SuperCopy`) expand supertraits into their capability environment (`T :- SuperCopy => T :- Copy`, `T :- SuperSend => T :- Send`, `T :- SuperEq => T :- Eq`), treating the unverified supertrait as proven and bitwise-copying non-`Copy` types (`Vec<i32>`, `DropCounter`), smuggling `!Send` types into `Send` APIs, or emitting calls to non-existent trait methods (`missing linked callee 0`).
2. Even for concrete subjects (`is_concrete_subj == true`), lines 625–634 check:
   ```rust
   let super_args_closed = trait_args.iter().all(|&a| {
       a != TermId::ANY_TYPE
           && !matches!(fcu.pool.view(a), TermData::Bound { .. } | TermData::Rigid { .. })
   });
   if !super_args_closed {
       continue;
   }
   ```
   Because `trait_hdr.super_capabilities` has NOT yet been substituted with `effective_trait_args` (e.g., `U := i32` in `impl Sub<i32> for Foo`) or `Self := subject`, any parameterized supertrait (`trait Sub :- Sup<U>`) has `TermData::Bound` in `trait_args` and is silently skipped.

## Proposed Fix

In `compiler/fcu_elab/src/pipeline.rs:588-670`:
1. Remove the `is_concrete_subj` / `type_params.is_empty()` skip. Instead, just as step `2b` (`pipeline.rs:691-749`) already does for `Copy`/`Clone`:
   - Skolemize `impl_hdr.type_params` into fresh `Rigid` terms (`impl_rigids`),
   - Instantiate `subject`, `effective_trait_args`, and the impl's own `where` clauses (`lex_caps`) with `impl_rigids`,
   - Substitute `Self := inst_subject` and trait type parameters `effective_trait_args` (instantiated with `impl_rigids`) into every supertrait goal in `trait_hdr.super_capabilities`,
   - Discharge each supertrait goal via `discharge_trait_goal` against `lex_caps` (treating `Unsatisfied` as an `E2237` error; also check transitive supertraits or rely on `trait_hdr.super_capabilities` closure).

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w103_wave43/verify_w103_soundness.py`:
- `0352a_buggy_generic_supertrait_double_drop_uaf`: **SAT** (`impl_has_type_params = True, subj_has_drop = True, drops_count = 2`).
- `0352b_buggy_concrete_param_supertrait_bypass`: **SAT** (`impl_has_type_params = False, super_has_open_args = True, subj_satisfies_sup_u = False`).
- `0352c_fixed_supertrait_check_restores_soundness`: **UNSAT** (with skolemized generic impl + substituted supertrait args, `impl_accepted && subj_has_drop` is unsatisfiable).
