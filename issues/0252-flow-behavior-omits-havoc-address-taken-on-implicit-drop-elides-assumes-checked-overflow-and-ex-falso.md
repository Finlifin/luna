# Issue 0252 · `flow_behavior` omits `havoc_address_taken` on implicit `Drop` (block exit / reassignment), causing stale `ArithEnv` facts to elide `assumes`, checked `i64` overflow traps, and `assumes false` via `ex falso` (`O0=42 | O2=42`)

- **Severity**: **Sev-0** (Verifier soundness collapse — implicit `Drop` mutating an address-taken local leaves stale pre-`Drop` facts in `ArithEnv`, causing silent deletion of runtime `assumes` checks, silent deletion of checked integer overflow traps, and `ex falso` contradiction on reachable branches)
- **Status**: Resolved on branch `swarm/fix-verify` (`flow_behavior` collects scheduled drop sites from `affine.cleanup_sites` and havocs address-taken locals and active handler locals at every implicit drop site, `Discard`, and wildcard `LetPattern`).
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/flow_behavior.rs:2111-2151, 3299-3318` (`ExprView::Block`, `ExprView::Let`, `ExprView::AssignLocal`, `ExprView::AssignPlace` never call `self.havoc_address_taken(env)` when implicit `Drop` executes)

## Authoritative `docs/` Citations

- `docs/resource-management/drop-elaboration.md` & `docs/resource-management/contracts-and-verification.md`: Implicit `Drop.drop(*self)` runs arbitrary destructor code at scope exit (`Block`), variable overwrite (`AssignLocal` / `AssignPlace`), and temporary retirement. Any local whose address has been taken (`address_taken_locals`) may be mutated by `Drop.drop` through a stored pointer, so all arithmetic/relational facts on address-taken locals MUST be havoced at every point where an implicit `Drop` can execute.

## Root Cause Analysis

`FlowBehaviorChecker` in `compiler/fcu_verify/src/flow_behavior.rs` pre-scans `address_taken_locals` (line 3503) and calls `self.havoc_address_taken(env)` at explicit calls (`Call`, `CallSimple`, `DynCall`, `EffectRequest`, `WritePtr`).
However, in `walk_expr`:
- `ExprView::Block { statements, result }` (`flow_behavior.rs:2111-2120`),
- `ExprView::Let { binding, value }` (`flow_behavior.rs:2122-2140`),
- `ExprView::AssignLocal { root, value }` (`flow_behavior.rs:2142-2151`),
- `ExprView::AssignPlace { place, value }` (`flow_behavior.rs:3299-3318`)

**NEVER check whether scheduled implicit `Drop`s execute at block exit, temporary retirement, or local/field overwrite, and NEVER call `self.havoc_address_taken(env)`!**

Therefore, when a local RAII guard `let g = SetOnDrop { p: x.ref, v: 100usize };` drops at the end of `do { ... };`, `SetOnDrop.drop` mutates `x` from `0` to `100` (or `n` from `0` to `i64::MAX`), yet `ArithEnv` **still believes `x == 0` and `n == 0`** after the block exits!

Observed directly in `luna dump --emit llvm` on `w78_5_drop_stale_arith_assumes.fl`:
```llvm
call fastcc void @...BumpOnDrop.drop(ptr %local_2)
%load_0 = load i64, ptr %local_0, align 8
%ibin = icmp ult i64 %load_0, 2     ; <-- assumes check computed, TRAP COMPLETELY ELIDED!
%load_01 = load i64, ptr %local_0, align 8
ret i64 %load_01                    ; returns 100 despite `assumes x < 2usize`!
```

This causes three simultaneous live soundness breaches (confirmed against control `w78_5h`, which traps with `SIGILL` `132`):
1. **`assumes x < 2usize;` is completely elided** when `x == 100` at runtime (no trap, returns `100`).
2. **Checked signed overflow `n + 1i64` is completely elided** when `n == i64::MAX` at runtime (no trap, silently wraps to `i64::MIN < 0`).
3. **`if x == 100usize` derives `ex falso` (`x == 0 && x == 100` UNSAT)** on a reachable branch, **eliding `assumes false;`** and returning `77`!

*(Distinct from `issues/0239`: `0239` is `memory_effects.rs` omitting caller write/capture/kill -> false LLVM `readonly` and `E7302` bypass; `0252` is `flow_behavior.rs` omitting `havoc_address_taken` on `ArithEnv` -> `arith_prover` check elision & `ex falso`.)*

## Minimal Self-Contained Repro

Saved at `tmp/formals/deep-audit/round-84a05d05/w78_wave18/w78_5g_drop_elides_all_checks.fl` (control: `w78_5h_control_plain_assumes.fl`):

```flurry
struct SetUsizeOnDrop { p: *usize, v: usize }
impl Drop for SetUsizeOnDrop {
    fn drop(*self) { self.p.*.* = self.v.*; }
}

struct SetI64OnDrop { p: *i64, v: i64 }
impl Drop for SetI64OnDrop {
    fn drop(*self) { self.p.*.* = self.v.*; }
}

^attrs.compilation.inline_never
fn drop_elides_assumes() -> usize {
    var x: usize = 0usize;
    do {
        let g = SetUsizeOnDrop { p: x.ref, v: 100usize };
        let _ = g;
    };
    assumes x < 2usize; -- ELIDED! Runtime x == 100, NO TRAP!
    return x;
}

^attrs.compilation.inline_never
fn drop_elides_overflow() -> i64 {
    var n: i64 = 0i64;
    do {
        let g = SetI64OnDrop { p: n.ref, v: 9223372036854775807i64 };
        let _ = g;
    };
    return n + 1i64; -- ELIDED! Silently wraps i64::MAX + 1 -> i64::MIN!
}

^attrs.compilation.inline_never
fn drop_elides_if_assumes_false() -> i32 {
    var x: usize = 0usize;
    do {
        let g = SetUsizeOnDrop { p: x.ref, v: 100usize };
        let _ = g;
    };
    if x == 100usize {
        assumes false; -- ELIDED via ex falso (`x == 0 && x == 100` UNSAT)!
        return 77;
    }
    return 1;
}

fn main() -> i32 {
    let a = drop_elides_assumes();
    let b = drop_elides_overflow();
    let c = drop_elides_if_assumes_false();
    if a == 100usize and b < 0i64 and c == 77 {
        return 42;
    }
    return 1;
}
```

## Exact Expected vs Actual Output

| Repro | Expected | Actual `check` | Actual `-O0` | Actual `-O2` |
|---|---|---:|---:|---:|
| `w78_5h_control_plain_assumes.fl` (control) | `132` (`SIGILL` trap) | `0` | `132` | `132` |
| `w78_5_drop_stale_arith_assumes.fl` | `132` (`SIGILL` trap) | `0` | **`100` (trap elided!)** | **`100`** |
| `w78_5g_drop_elides_all_checks.fl` | `132` (`SIGILL` trap on all 3) | `0` | **`42` (all 3 checks elided!)** | **`42`** |

## Formal Z3 Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w78_wave18/verify_w78_soundness.py`:
- Stale `prover_believes_x == 0` while runtime `x_after_drop == 100` yields `prover_believes_x < 2 && !(x_after_drop < 2)` (**SAT** unsound check elision).
- Inside reachable `if x == 100`, `x_p == 0 && x_p == 100` is **UNSAT** (`ex falso` derived on a live runtime path).

## Recommended Fix

In `compiler/fcu_verify/src/flow_behavior.rs`:
1. At every point where `affine.cleanups` schedules a `Drop` (block exit in `ExprView::Block` / `CallPrep`, overwrites in `AssignLocal` / `AssignPlace` / `WritePtr`, temporary drops after `Let` / `Discard` / `Match` / `If` / `Loop` iteration), call `self.havoc_address_taken(env)` whenever any dropped type in that cleanup point may execute a `Drop` that writes through pointers (conservatively whenever any non-trivial `Drop` is scheduled at that node/scope).
2. Add regression tests asserting that `drop_elides_assumes`, `drop_elides_overflow`, and `drop_elides_if_assumes_false` all retain their runtime traps (`SIGILL` / exit `132`) and never elide checks or derive `ex falso`.
