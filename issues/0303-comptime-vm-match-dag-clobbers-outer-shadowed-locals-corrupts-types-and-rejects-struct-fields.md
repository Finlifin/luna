# Issue 0303: Comptime VM `eval_match_plan_dag` Clobbers Outer Shadowed Immutable Locals (Corrupting `Type` Values & Triggering Cross-Type Confusion) and Rejects All Comptime Struct Field Matches

- **Severity**: **Sev-0** (Comptime soundness & type-level corruption: shadowing an outer immutable `let x` inside a comptime `match` arm silently overwrites the outer `let x` slot — silently corrupting comptime `Type` values (`i32` -> `u64`, changing `Type.size_of` from `4` to `8`), causing silent comptime-vs-runtime value divergence (`15` vs `108`), and causing cross-type runtime confusion in the comptime VM; separately, every guardless comptime `match` on a named struct field fails with spurious `E2503: unknown field`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f9e2bf73`. Originally: `Open` (reproduced on `luna-s1-astra3` / `dev@d4ad5121` with `--sysroot library-s1-astra3`)
- **Affected Subsystem**:
  - `compiler/comptime_vm/src/vm.rs:8743-8809` (`eval_match_in_body`: lines 8794–8803 write `hit.named_bindings` by scanning `body.locals` for the **first** local with matching `SymId`, clobbering any outer shadowed local; lines 8751–8763 only populate `variant_names` for top-level `ValNominal`, omitting nested enums)
  - `compiler/comptime_vm/src/ops_kernel.rs:2182, 2206, 2232` (`project_dag_place` passes `None` for field-name resolution to `eval_named_field_read`, breaking every `CompactPlaceStep::RecordField` / `VariantRecordField`; `CompactSwitchView::Case` unconditionally returns `Some(on_miss)` instead of falling back)

## Authoritative `docs/` Citations

- `docs/pattern-matching/index.md` & `docs/comptime/index.md`: Pattern bindings introduced by a `match` arm are lexically scoped to that arm and MUST NOT mutate or overwrite an outer immutable `let` binding with the same identifier. Comptime evaluation of `match` MUST agree identically with runtime semantics, and named struct patterns (`Point { x, y }`) MUST work in comptime `match`.

## Root Cause Analysis

In `compiler/comptime_vm/src/vm.rs:8765-8807`, when a `match` has no guards and has an attached `CompactMatchPlan`, the comptime VM enters `eval_match_plan_dag` and then initializes pattern locals TWICE:

```rust
let mut bindings: SmallVec<[(LocalIdx, TermId); 8]> = SmallVec::new();
if !arm.pattern.is_none() {
    let _ = self.match_pat_in_body(body, arm.pattern, scrutinee, &mut bindings)?;
}
for (local, bval) in bindings {
    self.init_local(body, local, VmVal::term(bval))?;
}
for (sym, bval) in hit.named_bindings {
    if let Some((idx, _)) = body
        .locals
        .iter()
        .enumerate()
        .find(|(_, m)| m.name == sym.some())
    {
        self.init_local(body, LocalIdx(idx as u32), VmVal::term(bval))?;
    }
}
```

1. **Outer shadowed local clobber & cross-type confusion (`vm.rs:8794-8803`)**:
   - `match_pat_in_body` ALREADY bound the arm's exact scoped `LocalIdx`s (lines 8783–8793).
   - Then lines 8794–8803 iterate `hit.named_bindings` (which carry only `SymId`, not `LocalIdx`) and call `body.locals.iter().enumerate().find(|(_, m)| m.name == sym.some())`, which ALWAYS matches the **lowest-numbered (outermost)** local in the function with that name!
   - It then calls `self.init_local(body, LocalIdx(outer_idx), VmVal::term(bval))`, silently overwriting an outer **immutable** `let x`:
     - If outer `let x: i32 = 100` is shadowed by `v match { x? => x + 1, null => 0 }` with `v = 7`, outer `x` is clobbered to `7` (`r + x == 15` at comptime vs `108` at runtime!).
     - If outer `let x: Type = i32` is shadowed by `v match { x? => x, null => bool }` with `v = u64`, outer `x` is silently corrupted from `i32` to `u64`, changing `Type.size_of(pick_type(u64))` from `4` to **`8`**!
     - If outer `let x: bool = true` is shadowed by `x?: ?i32`, outer `x` is overwritten with an `i32` value `7`, causing a cross-type VM type mismatch crash (`if condition was (vm-term <term>)`)!

2. **All comptime struct field matches falsely rejected (`ops_kernel.rs:2206, 2232`)**:
   ```rust
   CompactPlaceStep::RecordField(sym) => eval_named_field_read(pool, cur, sym, None)?,
   CompactPlaceStep::VariantRecordField { field, .. } => eval_named_field_read(pool, cur, field, None)?,
   ```
   Passing `None` for the field-name resolver causes `eval_named_field_read` to fail with `unknown field` on every `ValNominal` struct/record variant, breaking even trivial `p match { Point { x: 0, y } => y, Point { x, y } => x + y }` at comptime!

3. **Additional DAG fast-path gaps**:
   - `vm.rs:8751-8763` only inserts `variant_names` for the top-level `scrutinee`, omitting any nested `ValNominal` enum if `CompactVariantTag::Named` is used.
   - `ops_kernel.rs:2182`: `CompactSwitchView::Case { on_miss, .. } => Some(on_miss)` unconditionally misses custom pattern views instead of returning `Ok(None)` to fall back to sequential `match_pat_in_body`.

## Minimal Self-Contained Repros

### Repro 1 — Silent Comptime-vs-Runtime Divergence (`15` vs `108`) & Silent `Type` Value Corruption (`i32` -> `u64`, `size_of == 8` instead of `4`)
File: `tmp/formals/deep-audit/round-84a05d05/w90_wave30/w90_15e_ct_vs_rt_match_dag.fl`

```flurry
pure comptime fn ct_shadow_match(v: ?i32) -> i32 {
    let x: i32 = 100;
    let r = v match {
        x? => x + 1,
        null => 0,
    };
    -- Outer immutable `x` MUST remain 100!
    -- Comptime (`vm.rs:8794-8803`): clobbers outer `x` to 7 -> 8 + 7 = 15!
    r + x
}

fn rt_shadow_match(v: ?i32) -> i32 {
    let x: i32 = 100;
    let r = v match {
        x? => x + 1,
        null => 0,
    };
    -- Runtime: 8 + 100 = 108!
    r + x
}

pure comptime fn pick_type(v: ?Type) -> Type {
    let x: Type = i32;
    let _ = v match {
        x? => x,
        null => bool,
    };
    x
}

const CT_VAL: i32 = ct_shadow_match(7);
const CT_SZ: usize = Type.size_of(pick_type(u64));

fn main() -> i32 {
    let rt_val = rt_shadow_match(7);
    -- Expected: 0 (`rt_val == CT_VAL == 108`, `CT_SZ == 4`)
    -- Actual:   (108 - 15) + (8 - 4) = 93 + 4 = 97!
    (rt_val - CT_VAL) + (CT_SZ.as(i32) - 4)
}
```

### Repro 2 — Cross-Type Comptime Local Corruption (`let x: bool = true` Clobbered With `7: i32`)
File: `tmp/formals/deep-audit/round-84a05d05/w90_wave30/w90_15c_comptime_dag_deep.fl`
- `let x: bool = true; let arm_res = v match { x? => x + 1, null => 0 }; if x { ... }`
- Fails with `[E2503] Error: const evaluation failed for S2: type mismatch (expected bool): if condition was (vm-term <term>)`.

### Repro 3 — Comptime Struct Pattern Match False Reject (`ops_kernel.rs:2206`)
File: `tmp/formals/deep-audit/round-84a05d05/w90_wave30/w90_15f_ct_struct_match.fl`
```flurry
struct Point { x: i32, y: i32 }
pure comptime fn sum_point(p: Point) -> i32 {
    p match {
        Point { x: 0, y } => y,
        Point { x, y } => x + y,
    }
}
const P_SUM: i32 = sum_point(Point { x: 10, y: 20 });
fn main() -> i32 { P_SUM }
```
- Fails with `[E2503] Error: const evaluation failed for P_SUM: unknown field y`.

## Exact Expected vs Actual Output

| Repro | Expected | Actual `check` | Actual `-O0` | Actual `-O2` |
|---|---|---:|---:|---:|
| `w90_15e_ct_vs_rt_match_dag.fl` | `0` (`CT_VAL=108, CT_SZ=4`) | `0` | **`97`** (`CT_VAL=15`, `CT_SZ=8`!) | **`97`** |
| `w90_15c_comptime_dag_deep.fl` (`S2`) | `0` (`S2=58`) | **`1` (`E2503`: `expected bool`)** | N/A | N/A |
| `w90_15f_ct_struct_match.fl` | `0` (`P_SUM=30`) | **`1` (`E2503`: `unknown field y`)** | N/A | N/A |

## Formal Z3 Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w90_wave30/verify_w90_soundness.py`:
```text
[PASS] 0303 (DAG named_bindings clobbers outer immutable local): SAT outer=1, pat=0
[PASS] 0303 fix soundness (LocalIdx-scoped binding preserves outer shadowed locals): UNSAT
```

## Fix Guidance

1. In `compiler/comptime_vm/src/vm.rs:8781-8804`: remove the broken global-name search `for (sym, bval) in hit.named_bindings { body.locals.iter().find(...) }` completely — `self.match_pat_in_body(body, arm.pattern, scrutinee, &mut bindings)` already produces the exact lexically scoped `(LocalIdx, TermId)` pairs for `arm.pattern` (and if `match_pat_in_body` ever disagrees or returns `false`, fall through to the sequential path).
2. In `compiler/comptime_vm/src/ops_kernel.rs:2206, 2232`: pass a field-name resolver callback from `vm.rs` into `eval_match_plan_dag` -> `project_dag_place` -> `eval_named_field_read` (and similarly resolve variant names recursively / on demand via a closure rather than only pre-populating the top-level scrutinee).
3. In `compiler/comptime_vm/src/ops_kernel.rs:2182`: return `None` on `CompactSwitchView::Case` (instead of `Some(on_miss)`) so custom pattern views fall back cleanly to sequential `match_pat_in_body`.
