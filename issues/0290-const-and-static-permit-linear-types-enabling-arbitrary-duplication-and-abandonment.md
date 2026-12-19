# Issue 0290: `const` and `static` Declarations Permit `Linear` Types — Arbitrary `Linear` Duplication and Permanent Abandonment

- **Severity**: Sev-0 (Complete violation of `Linear` exact-once resource semantics: a single `const C: MustUse` can be consumed 0, 2, or N times, and `static S: MustUse` permanently abandons a `Linear` value with zero diagnostics)
- **Status**: Resolved on `swarm/fix-elab` (rejected `Linear` types in module `const`, `static`, and local `const` declarations with `E7404`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/sigs.rs` / `compiler/fcu_elab/src/pipeline.rs` (`const` and `static` item validation omits checking whether the declared type is `Linear` / structurally `Linear`)

## Authoritative Specification
- `docs/resource-management/once-clone-copy.md:91-110`:
  - A `Linear` type MUST be explicitly consumed **exact-once** (`Linear` is mutually exclusive with `Copy`, `Clone`, and `Drop`, and propagates structurally to aggregates containing `Linear` fields).
  - `const` items are evaluated once at compile time and copied by value at every use site (allowing 0 uses or `>= 2` duplicates of a single value), while `static` items live for the entire program and are never consumed — both fundamentally violate `Linear` exact-once consumption.

## Minimal Self-Contained Repro (`w87_5c_const_and_static_linear_duplication_and_leak.fl`)
```flurry
struct MustUse {
    tag: i32,
}
impl Linear for MustUse {}

-- `C_LIN` is constructed ONCE yet duplicated at every use site (or abandoned if unused)!
const C_LIN: MustUse = MustUse { tag: 21i32 };
-- `S_LIN` is constructed in global static storage and NEVER consumed!
static S_LIN: MustUse = MustUse { tag: 99i32 };

fn consume(m: MustUse) -> i32 {
    let MustUse { tag } = m;
    return tag;
}

fn main() -> i32 {
    -- Consumes TWO copies of the single `Linear` constant `C_LIN`, while `S_LIN` is consumed 0 times!
    let a = consume(C_LIN);
    let b = consume(C_LIN);
    return a + b;
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Expected**: `luna check` MUST reject both `const C_LIN: MustUse` and `static S_LIN: MustUse` with a clear linearity diagnostic (e.g. `E7404` / `E2225`: `const` / `static` items cannot have `Linear` type).
- **Actual**: `check_rc=0`, **`O0=42 | O2=42`** — `C_LIN: MustUse` is duplicated twice (`21 + 21 = 42`) and `S_LIN: MustUse` is abandoned without ever being consumed!

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w87_wave27/verify_w87_soundness.py::verify_0290_const_static_linear_violation`:
- Counterexample: `[uses = 2, allowed_in_const_or_static = True]` (SAT).
- Fix soundness: `allowed_in_const_or_static == False` proves `violates_exact_once` UNSAT.

## Root Cause Analysis
Neither `const` nor `static` signature/body elaboration checks `is_type_linear(fcu, item_ty)` (including structural `Linear` aggregates such as `struct`, `enum`, `Tuple`, `Array`, `?L`, `!E L`). Because `const` evaluation materializes a closed `ValNominal` term that is re-emitted independently at every reference site (and never checked if unreferenced), and `static` allocates global storage with no consumption obligation, any `Linear` type placed in `const` or `static` silently breaks exact-once linearity.

## Recommended Fix
During `const` and `static` signature/declaration validation in `fcu_elab` (`sigs.rs` / `pipeline.rs`), check whether the resolved item type is `Linear` (or structurally contains a `Linear` type) and emit a hard error (`E7404` / `E2225`) rejecting `Linear` types in `const` and `static` declarations.
