# Issue 0355: Anonymous `impl` Module-Subtree Locality (`check_anonymous_subtree_locality`) Never Wired & Non-Literal Associated Constants Skip Type Checking (`missing linked function reference 0` ICE)

- **Severity**: **Sev-1** (Coherence / incremental-locality contract unenforced across sibling & package-root child modules; unchecked associated constant initializers pass `luna check` and crash LLVM codegen)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `a68d3be2`. Originally: `Open` on `luna-s1-astra4` (`dev@f9e2bf73`)
- **Affected Subsystem**:
  - `compiler/fcu_tyres/src/coherence.rs:197-279` (`check_anonymous_subtree_locality` is implemented and unit-tested, but **never called anywhere in `compiler/fcu_elab/`**)
  - `compiler/fcu_elab/src/sigs.rs:6630-6651` (calls `check_inherent_ownership` / `check_impl_ownership` only, never `check_anonymous_subtree_locality`)
  - `compiler/fcu_elab/src/pipeline.rs:851-943` (associated value type check only inspects bare literal AST nodes `Bool`/`String`/`Char`/`Integer`/`Float`, silently skipping const identifiers and all non-literal expressions)

## Authoritative `docs/` Citations

- `docs/compilation/incremental-architecture.md:18`:
  > "**所有跨边界语义连接，要么是显式具名的点对点 `ExportSlot` 边（普通声明、`impl:name`、`derive:name` 及显式 `pub use` 重导出），要么被严格封锁在静态可数的局部子树内（匿名 `impl` / `derive` / `open fn` / 默认 `deriver`）。**"
- `docs/compilation/incremental-architecture.md:87`:
  > "**匿名 `impl` / 匿名 `derive`**：**模块子树级**：匿名 inherent `impl`、匿名 `impl Trait for Type`、匿名 `derive` 仅允许定义在 `Type` 或 `Trait` 所在模块及其**非包根子模块**；Blanket `impl` 与默认策略 `^attrs.derivation.default` 锁定在 `Trait` 所在模块及其非包根子模块。**包根模块（`lib.fl` / `main.fl`）不向下扩散**，避免退化为全包扫描。"
- `docs/traits/coherence.md:62`:
  > "模块子树孤儿规则以挂载点所在模块为准"
- `docs/traits/declarations.md:20, 91`:
  > "`assoc` 只有 `assoc id: type_expr (= default_expr)? clauses?` 这一种声明形式……实现方法的参数、接收者、返回值及阶段必须兑现接口。"

## Minimal Self-Contained Repros

### Repro A: Anonymous `impl` in Sibling Module & Package-Root Child Module Accepted (`p6_subtree_locality.fl`)

```flurry
use std.prelude.*;

mod a {
    pub struct LocalA {
        pub x: i32,
    }
}

mod b {
    use @.a.LocalA;
    impl Eq for LocalA {
        fn eq(*self, other: *LocalA) -> bool {
            self.*.x == other.*.x
        }
    }
}

struct RootStruct {
    pub x: i32,
}

mod c {
    use @.RootStruct;
    impl Eq for RootStruct {
        fn eq(*self, other: *RootStruct) -> bool {
            self.*.x == other.*.x
        }
    }
}

fn main() -> i32 {
    let x = a.LocalA { x: 42 };
    let y = a.LocalA { x: 42 };
    let r1 = RootStruct { x: 1 };
    let r2 = RootStruct { x: 1 };
    if x.eq(y.ref) and r1.eq(r2.ref) { 42 } else { 0 }
}
```

### Repro B: Non-Literal Associated Constants With Arbitrary Wrong Types Pass `luna check` and Crash LLVM Codegen (`p5b_assoc_val_use.fl` & `p5c_assoc_val_str.fl`)

```flurry
use std.prelude.*;

trait HasCap {
    assoc CAP: *i32;
}

const BAD_VAL: u64 = 0xDEAD_BEEFu64;

struct S {}
impl HasCap for S {
    assoc CAP: *i32 = BAD_VAL;
}

fn main() -> i32 {
    let p: *i32 = S.CAP;
    p.*
}
```

```flurry
use std.prelude.*;

trait HasCap {
    assoc CAP: i32;
}

const BAD_STR: str = "hello";

struct S {}
impl HasCap for S {
    assoc CAP: i32 = BAD_STR;
}

fn main() -> i32 {
    let x: i32 = S.CAP;
    x
}
```

## Expected vs Actual

- **Expected**:
  - **Repro A**: Both `mod b { impl Eq for LocalA }` (sibling module outside `mod a`'s subtree) and `mod c { impl Eq for RootStruct }` (package root does not diffuse downward into child submodules) MUST be rejected with an anonymous module-subtree locality diagnostic (`OwnershipError::AnonymousImplOutsideSubtree`).
  - **Repro B**: `assoc CAP: *i32 = BAD_VAL;` (`u64` vs `*i32`) and `assoc CAP: i32 = BAD_STR;` (`str` vs `i32`) MUST be rejected during `luna check` with `E2202` type mismatch.
- **Actual** (verified with `tmp/formals/deep-audit/luna-current --sysroot library --cache-dir tmp/formals/deep-audit/cache-s1-astra4`):
  - **Repro A (`p6_subtree_locality.fl`)**:
    - `luna check`: exit **`0`**
    - `--opt-level 0`: builds (`0`), exits **`42`**.
    - `--opt-level 2`: builds (`0`), exits **`42`**.
  - **Repro B (`p5b_assoc_val_use.fl` & `p5c_assoc_val_str.fl`)**:
    - `luna check`: exit **`0`** (both files pass type checking with zero diagnostics!)
    - `--opt-level 0`: crashes LLVM backend with ICE:
      `luna: error: CGU pkg6_mod0_s0 direct LLVM-C emission failed: (emit-error sink "missing linked function reference 0 in _FL3FP17_p5b_assoc_val_useN4_mainG0_...")`

## Root Cause Analysis

1. **Dead `check_anonymous_subtree_locality` (`coherence.rs:197-279`, `sigs.rs:6630-6651`)**:
   `fcu_tyres::check_anonymous_subtree_locality` is fully implemented (including sibling-module rejection, non-diffusing package-root check, `NAMED_IMPL`/`IS_LOCAL_IMPL` exemptions, and 6-builtin-package exemption) and tested in `fcu_tyres_tests.rs:2620-2633`, yet **zero production call sites exist anywhere in `compiler/`** (`rg check_anonymous_subtree_locality compiler/` matches only its definition, re-export, and unit test!). Because `sigs.rs:6630-6651` only calls `check_impl_ownership` / `check_inherent_ownership`, anonymous impls placed anywhere in the package silently enter the global `ImplSlot`, violating Flurry's two-tier orphan & incremental-compilation locality invariant.
2. **Literal-only associated value type checking (`pipeline.rs:851-943`)**:
   Step 3 in `pipeline.rs` checks `assoc` value initializers by pattern-matching only 5 bare literal AST variants (`OwnedLit::Bool | String | Char | Integer | Float`). Any `const` identifier (`BAD_VAL: u64`, `BAD_STR: str`) or compound expression returns `lit_ty_opt = None`, bypassing type checking completely during `luna check` and leaving an unelaborated/ill-typed associated value that crashes LLVM emission when referenced.

## Proposed Fix

1. Wire `fcu_tyres::check_anonymous_subtree_locality(pt.fcu, decl, trait_decl, subject)` (and the corresponding inherent-impl subtree check) in `compiler/fcu_elab/src/sigs.rs:6630-6651` (or on `impl use` mount sites, checking the mount module per `docs/traits/coherence.md:62`).
2. Replace the bare-literal syntactic check in `compiler/fcu_elab/src/pipeline.rs:863-942` with real expression elaboration + unification of `assoc.default` against `asig.sig` (emitting `E2202` on mismatch and lowering valid associated constants into `BodyIr`/comptime values so `S.CAP` compiles cleanly).

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w103_wave43/verify_w103_soundness.py`:
- `0355a_buggy_anonymous_impl_outside_subtree_accepted`: **SAT** (`locality_check_wired = False`, `in_trait_subtree = False`, `in_subject_subtree = False`).
- `0355b_fixed_subtree_locality_rejects_sibling_and_root_diffusion`: **UNSAT**.
- `0355c_buggy_nonliteral_assoc_const_skips_type_check`: **SAT** (`is_bare_literal = False`, `decl_ty != init_ty`).
- `0355d_fixed_assoc_const_always_type_checked`: **UNSAT**.
