# Issue 0342 · Nominal `Struct` and `Enum` patterns ignore head type identity and skip private-field visibility on omitted fields, shattering cross-module `Linear` capability encapsulation

- **Severity**: Sev-0 (Nominal type-identity bypass in patterns + cross-module private-field `Linear` capability destruction in 100%-safe code)
- **Status**: Resolved on `swarm/fix-elab` (nominal head identity fixed in `50ae3f14`/`deec327f`; owning vs observational struct-pattern visibility and `Linear` complete-field enforcement landed per DR-0020 Option A)
- **Affected Subsystem**: `compiler/fcu_elab/src/patterns.rs:1267-2022, 4902-5161` (`OwnedPatternKind::Struct`, `AppTuple`, `AppStruct`, `Projection`, `resolve_struct_or_variant_fields`, `extract_pat_head_name`, `extract_expr_head_name`)
- **Authoritative Spec**:
  - `docs/resource-management/once-clone-copy.md` §Linear (L111): "合法的线性消费方式包括：按值传参、返回、移入另一线性载体、或对线性结构体做**完整字段解构**（`let Token { id } = tok;`，将其拆解为非线性字段以终结线性义务）。未消费离开作用域、条件分支仅一侧消费、用 `_` 或 `...` 丢弃、表达式语句丢弃返回值、以及覆写存活线性变量均在编译期以 `E7409` 拒绝。"
  - `docs/control-flow/pattern-matching/index.md` §基本模式 (L75-76): struct and enum patterns match their nominal constructor / variant type.
  - See also design-level companion `tmp/flurry-design-review/DR-0020-struct-pattern-field-omission-and-private-linear-encapsulation.md` for the spec-level clarification between silent field omission (`pattern-matching/index.md:311`) and private-field `Linear` encapsulation.

---

## Root Cause Analysis

1. **Nominal type head is completely ignored in `Struct` and `Enum` patterns**:
   - In `OwnedPatternKind::Struct { head, fields, has_rest }` (`patterns.rs:1751-1758`) and `resolve_struct_or_variant_fields` (`patterns.rs:5076-5127`), when `scrutinee_ty` is a nominal struct `A`, `resolve_struct_or_variant_fields` returns `A`'s `DeclId` and fields while **never resolving `head` (`B`) or checking `head_decl == scrutinee_decl`**!
     - Thus `let Seconds { val } = Meters { val: 42 };` passes `luna check` and executes cleanly!
   - In `OwnedPatternKind::AppTuple`, `AppStruct`, and `Projection` (`patterns.rs:1267-1750`), `extract_pat_head_name` / `extract_expr_head_name` (`patterns.rs:5129-5161`) fails to extract `OwnedExprKind::ResolvedDef` / `Path` prefixes (returning `""` for `Signal` in `Signal.red`), reducing `Signal.red(x)` to bare `"red"`. `resolve_enum_variant_with_fields` (`patterns.rs:4940-4984`) then resolves `"red"` against `scrutinee_ty` (`Color`), **never checking that `Signal == Color`**!
     - Thus matching `Color.red(42)` against `Signal.red(x)` / `Signal.blue(y)` (where `Signal` even has swapped variant order!) passes `luna check` and runs!
   - Furthermore, when `scrutinee_ty` is not an enum in `AppTuple` (`patterns.rs:1456`) or `AppStruct` (`patterns.rs:1654`) or not a struct in `Struct` (`patterns.rs:1973`), elaboration silently falls through with `DeclId(0)` / `TermId::ANY_TYPE` instead of emitting a type error.

2. **Private-field visibility check is skipped on omitted fields (`patterns.rs:1865-1890, 1969-1971`)**:
   ```rust
   for fp in fields {
       if let Some(pos) = ordered_fields.iter().position(|(n, _)| n == &fp.name) {
           if !is_enum && let Some(sdecl) = enum_decl {
               crate::exprs::check_struct_field_visibility(exec, elab, sdecl, pos, &fp.name, fp.span)?;
           }
       } ...
   }
   ```
   `check_struct_field_visibility` is ONLY called for fields explicitly written in `fields`. Any omitted field is silently padded with `pat_wild` (`patterns.rs:1970`) with **zero visibility check**!
   Consequently, for ANY cross-module `Linear` capability token whose linearity is guarded by private fields (`mod secret { pub struct TxToken { id: i32 } impl Linear for TxToken {} }`), an external caller can silently discharge the `Linear` obligation in one line using ANY of:
   - `let Fake {} = tok;` (unrelated nominal struct head + 0 fields)
   - `let secret.TxToken {} = tok;` (0 fields, no `...`)
   - `let secret.TxToken { ... } = tok;` (rest wildcard `...` over private field)
   - `let {} = tok;` (anonymous empty struct pattern)
   Because `TxToken.id` has type `i32` (not itself `Linear`), `fcu_verify::affine_cleanup` treats the struct pattern as having destructured `TxToken` into its non-`Linear` fields and discharges the `Linear` obligation — completely shattering Flurry's private-field capability token pattern!

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: Cross-Module Private-Field `Linear` Token Discharged via `let Fake {} = tok;` / `let secret.TxToken {} = tok;` / `let secret.TxToken { ... } = tok;` / `let {} = tok;` (`w100_5q`, `w100_5q2`, `w100_6a`, `w100_6i`)
```flurry
mod secret {
    pub struct TxToken {
        id: i32,
    }

    impl Linear for TxToken {}

    pub fn mint() -> TxToken {
        TxToken { id: 99 }
    }
}

struct Fake {}

fn main() -> i32 {
    let tok = secret.mint();
    let Fake {} = tok; // also reproduces with: let secret.TxToken {} = tok; / let secret.TxToken { ... } = tok; / let {} = tok;
    42
}
```
- **Expected**: Compile-time error: `Fake` does not match `secret.TxToken`, and external code cannot destructure/discharge `secret.TxToken` across inaccessible private fields (nor discard a `Linear` struct via `{}` / `{ ... }`, `E7409`).
- **Actual (`luna-s1-perf2`)**: ALL FOUR forms pass **`CHECK=0 | B0=0 B2=0 | O0_RC=42 | O2_RC=42`**!

### Repro 2: Destructuring `struct Meters` Using Unrelated `struct Seconds` (`w100_5e_struct_wrong_nominal_head.fl`)
```flurry
struct Meters { val: i32 }
struct Seconds { val: i32 }

fn main() -> i32 {
    let m = Meters { val: 42 };
    let Seconds { val } = m;
    val
}
```
- **Expected**: Compile-time type mismatch (`E2202`: expected `Meters`, found `Seconds`).
- **Actual (`luna-s1-perf2`)**: `CHECK=0 | B0=0 B2=0 | O0_RC=42 | O2_RC=42`.

### Repro 3: Matching `enum Color` Using Unrelated `enum Signal` (`w100_5f_enum_wrong_nominal_head.fl`)
```flurry
enum Color { red(i32), blue(i32) }
enum Signal { blue(i32), red(i32) }

fn main() -> i32 {
    let c = Color.red(42);
    c match {
        Signal.red(x) => x,
        Signal.blue(y) => y,
    }
}
```
- **Expected**: Compile-time type mismatch (`E2202`: `Signal` does not match scrutinee enum `Color`).
- **Actual (`luna-s1-perf2`)**: `CHECK=0 | B0=0 B2=0 | O0_RC=42 | O2_RC=42`.

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w100_wave40/verify_w100_soundness.py`:
- `0342-A`: **SAT** witness (`has_explicit_head=True, scrut_decl=10, pat_head_decl=20 => accepted=True`); **UNSAT** when nominal head resolution checks `pat_head_decl == scrut_decl`.
- `0342-B`: **SAT** witness (`field_vis(0)=False, field_written(0)=False` passes named-only visibility); **UNSAT** when owning struct destructuring verifies visibility for every field of `sdecl`.

---

## Recommended Fix

1. In `compiler/fcu_elab/src/patterns.rs` (`Struct`, `AppTuple`, `AppStruct`, `Projection`, and `Const` path/projection arms): resolve any explicit nominal head path/type (`Seconds`, `Signal`, `secret.TxToken`) and verify its `DeclId` (and any explicit type arguments) matches the scrutinee's nominal `DeclId`, rejecting mismatches with `E2202`.
2. Reject `AppTuple` / `AppStruct` / `Struct` patterns on incompatible non-enum / non-struct scrutinees (when no pattern view applies) instead of silently degrading to `DeclId(0)` / `TermId::ANY_TYPE`.
3. Enforce field visibility on omitted fields when performing owning struct destructuring (and never allow `{}` / `{ ... }` to discharge a `Linear` struct without complete accessible field destructuring per `once-clone-copy.md:111`; see `DR-0020` for the spec-level distinction between owning unpack and observation-only `as whole` patterns).
