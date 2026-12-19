# Issue 0091: Nominal `Copy`/`Linear`/`Drop` Predicate Lookups Ignore Type Arguments & `where` Bounds (`std.cmp.Reverse<Vec<i32>>` Safe Double-Drop & Heap UAF)

- **Severity**: Sev-0 (Complete Safe-Code Bypass of Affine Ownership / Move Checking via Standard Library)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `sound/fixes@5992ce01`, `luna-s1-w12`, `--sysroot tmp/formals/deep-audit/library-s1-w12`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/provider.rs:899-912` (`default_is_copy_rec`)
  - `compiler/fcu_verify/src/provider.rs:972-981` (`default_is_linear_rec`)
  - `compiler/fcu_verify/src/provider.rs:1093-1102` (`default_needs_drop_rec`)
  - `compiler/fcu_elab/src/sigs.rs:6143-6159` (`Copy`/`Drop`/`Linear` mutual exclusion check)
  - `compiler/fcu_elab/src/sigs.rs:8224-8232, 8294-8302` (`is_nominal_structurally_linear`, `is_type_linear`)
  - `compiler/fcu_verify/src/affine_cleanup.rs:545, 821, 4162, 4516`
  - `compiler/fcu_iir/src/lower.rs:211, 7153` (`term_needs_drop_iir`)
- **Formal Z3 Proof**: `tmp/formals/deep-audit/round-84a05d05/verify_w11_soundness.py` (`0091-buggy` SAT / `0091-fixed` UNSAT)

## Authoritative `docs/` Citations

- `docs/resource-management/once-clone-copy.md`: `Copy` is an opt-in trait allowing bitwise duplication without invalidating the source binding; conditional implementations (`impl Copy for Wrap<T> where T :- Copy {}`) grant `Copy` **only** to instantiations whose type arguments match the impl subject and satisfy all `where` / `requires` constraints. Non-`Copy` affine types MUST be moved at most once (`E7401`) and dropped at most once.
- `docs/resource-management/linear-types.md`: `Linear` applies only to types matching a `Linear` impl (with satisfied constraints) or structurally containing a linear component.

## Root Cause Analysis

`default_is_copy_rec` (`compiler/fcu_verify/src/provider.rs:899-912`) determines whether a concrete generic nominal instantiation `TermData::Nominal { decl, args }` implements `Copy` solely by testing whether the `Copy` bucket for the uninstantiated declaration `TypeHeadKey::nominal(decl)` is non-empty:

```rust
TermData::Nominal { decl, .. } => {
    if default_is_linear_rec(fcu, ty, depth + 1) {
        return false;
    }
    if let Some(copy_trait) = fcu.protocols.copy_trait {
        let impls = fcu
            .impl_index
            .lookup_bucket(copy_trait, TypeHeadKey::nominal(decl));
        if !impls.is_empty() {
            return true;
        }
    }
    false
}
```

It completely ignores:
1. Whether `ty`'s concrete type arguments `args` match `hdr.subject` (e.g. `impl Copy for Wrap<i32> {}` causes `Wrap<Vec<i32>>` to be treated as `Copy`!).
2. Whether `hdr.constraints` (`where T :- Copy`) are actually satisfied for `args` (e.g. `impl Copy for Reverse<T> where T :- Copy {}` in `library/std/cmp/cmp.fl` causes `Reverse<Counter>`, `Reverse<Vec<i32>>`, `Reverse<Box<i32>>`, `Reverse<File>`, etc. to ALL be treated as `Copy` by `fcu_verify`!).

The exact same bucket-only check appears in:
- `default_is_linear_rec` (`provider.rs:973-981`) and `is_type_linear` (`sigs.rs:8294-8302`): a conditional `impl Linear for Boxy<T> where T :- MustConsume {}` falsely classifies `Boxy<i32>` as `Linear` and emits false-reject `E7409`.
- `default_needs_drop_rec` (`provider.rs:1094-1102`) and `term_needs_drop_iir` (`lower.rs:7153`): ignores subject matching and `where` constraints for conditional `Drop` impls.
- `sigs.rs:6143-6159`: `Copy`/`Drop`/`Linear` mutual exclusion checks only bucket emptiness rather than overlapping concrete/constrained impls.

Because `std.cmp.Reverse<T>` already ships with `impl Copy for Reverse<T> where T :- Copy {}`, **any 100%-safe program can wrap any affine resource (`Vec<T>`, `Box<T>`, `String`, `File`, `MutexGuard`, custom `Drop` types) in `std.cmp.Reverse<T>` to bitwise-duplicate it with zero diagnostics**, causing double-`Drop`, heap UAF, and double-free.

## Minimal Self-Contained Repros

### Repro A: 100%-Safe Stdlib-Only Heap UAF via `std.cmp.Reverse<Vec<i32>>` (`p13c_reverse_vec_uaf99.fl`)

```flurry
use std.prelude.*;
use std.cmp.Reverse;

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(42);
    let r = Reverse<Vec<i32>>.new(v);
    let r1 = r;
    let r2 = r; -- MUST FAIL E7401: Reverse<Vec<i32>> is NOT Copy!
    do {
        let v1 = r1.into_inner(); -- frees Vec buffer!
        let _ = v1.len();
    };
    var p1 = Vec<i32>.with_capacity(4usize);
    p1.push(99); p1.push(99); p1.push(99); p1.push(99);
    var p2 = Vec<i32>.with_capacity(4usize);
    p2.push(99); p2.push(99); p2.push(99); p2.push(99);
    let v2 = r2.into_inner();
    let got = v2.get(0usize) match { x? => x, null => 0 };
    builtin.mem.forget(v2);
    let _ = p1.len() + p2.len();
    got
}
```

### Repro B: 100%-Safe Double-`Drop` via `std.cmp.Reverse<Counter>` (`p13g_reverse_box_double_free_direct.fl`)

```flurry
use std.prelude.*;
use std.cmp.Reverse;

pub struct Counter {
    drops: *i32,
}
impl Drop for Counter {
    fn drop(*self) {
        self.drops.*.* = self.drops.*.* + 1;
    }
}
pub fn main() -> i32 {
    var drops: i32 = 0;
    do {
        let r = Reverse<Counter>.new(Counter { drops: drops.ref });
        let r1 = r;
        let r2 = r;
        let _ = r1;
        let _ = r2;
    };
    drops
}
```

### Repro C: False Reject `E7409` on Conditional `Linear` (`p13f_cond_linear_false_reject.fl`)

```flurry
use builtin.Linear;
pub trait MustConsume {}
pub struct Boxy where T {
    val: T,
}
impl Linear for Boxy<T> where T :- MustConsume {}
pub fn main() -> i32 {
    let b = Boxy<i32> { val: 42 };
    let _ = b.val;
    0
}
```

## Exact Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current --sysroot tmp/formals/deep-audit/library-s1-w12 --cache-dir tmp/formals/deep-audit/cache-s1-w12`:

- **Repro A (`p13c_reverse_vec_uaf99.fl`)**:
  - **Expected**: `luna check` exits `1` with `[E7401]` (use of moved affine local `r` because `Vec<i32>` does not implement `Copy`, so `Reverse<Vec<i32>>` does not implement `Copy`).
  - **Actual**: `luna check` exits `0`; `build --opt-level 0` runs with **exit code `99`** (reads poisoned freed heap slab); `build --opt-level 2` runs with **exit code `99`**.
- **Repro B (`p13g_reverse_box_double_free_direct.fl`)**:
  - **Expected**: `luna check` exits `1` with `[E7401]`.
  - **Actual**: `luna check` exits `0`; **O0 exit code `2`**, **O2 exit code `2`** (`Counter.drop` runs twice on the same value).
- **Repro C (`p13f_cond_linear_false_reject.fl`)**:
  - **Expected**: `luna check` exits `0` (`i32` does not implement `MustConsume`, so `Boxy<i32>` is affine, not `Linear`).
  - **Actual**: `luna check` exits `1` with `[E7409] Error: Linear local b must be consumed exactly once (before leaving scope)`.
- Also confirmed with user generic `struct Wrap where T { val: T }` + `impl Copy for Wrap<T> where T :- Copy {}` (`p13a`: `check rc=0`, **O0 `rc=2`**, **O2 `rc=2`**).

## Recommended Fix

1. Replace all nominal bucket-emptiness checks (`!impl_index.lookup_bucket(trait_id, nominal(decl)).is_empty()`) for `Copy`, `Linear`, and `Drop` across `fcu_verify/src/provider.rs`, `fcu_elab/src/sigs.rs`, `fcu_verify/src/affine_cleanup.rs`, and `fcu_iir/src/lower.rs` with full trait-satisfaction resolution (`fcu_tyres` / concrete subject unification + recursive `hdr.constraints` verification on substituted `args`).
2. Add regression tests covering:
   - `std.cmp.Reverse<Vec<i32>>` and `std.cmp.Reverse<Counter>` rejected with `E7401` on double move;
   - `impl Copy for Wrap<i32> {}` allowing double move of `Wrap<i32>` while rejecting `Wrap<Vec<i32>>`;
   - `impl Linear for Boxy<T> where T :- MustConsume {}` accepting `Boxy<i32>` drop while enforcing `E7409` on `Boxy<Tok>` where `Tok :- MustConsume`.
