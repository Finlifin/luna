# Issue 0268: `collect_copy_rigids_from_precondition` Unsoundly Marks Arbitrary Generic `T` as `Copy` Under `Or(And(T == i32, ...), ...)` — Universal Safe Non-`Copy` Duplication, Double-Drop, and Heap UAF

- **Severity**: Sev-0 (5-line universal safe `Copy` forgery for ANY non-`Copy` `Drop`-owning type — `Track`, `Vec<u64>`, `Box<u64>`, `String`, `MutexGuard`, etc. — causing double-drop, heap use-after-free, and double-free at `-O0` and `-O2`)
- **Status**: Resolved on `swarm/fix-verify` (`fcu_verify/src/affine_cleanup.rs`: recursive `And`-union / `Or`-intersection lattice in `collect_copy_rigids_from_precondition`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/affine_cleanup.rs:6641-6715` (`collect_copy_rigids_from_precondition`)

## Authoritative Specification
- `docs/resource-management/once-clone-copy.md`:
  - A generic type parameter `T` may only be treated as `Copy` if `T :- Copy` is proven on **every** valid instantiation permitted by the function's `where`/`requires` preconditions.
  - A disjunction `(P and Q) or R` does **not** entail `P` unless `R` also entails `P`.

## Minimal Self-Contained Repro (`w82_6_or_and_precondition_copy_unsoundness.fl`)
```flurry
use std.collections.Vec;
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

struct Track {
    id: u64,
}
impl Drop for Track {
    fn drop(*self) -> void {
        let _ = DROPS.fetch_add(self.id.*, AtomicOrdering.seq_cst);
    }
}

fn dup_any(x: T) -> Tuple<T, T>
where
    T,
    requires (T == i32 and true) or true,
{
    -- Precondition `(T == i32 and true) or true` holds for EVERY type `T`,
    -- yet `collect_copy_rigids_from_precondition` erroneously adds `T` to `proven_copy_rigids`!
    return (x, x);
}

fn main() -> i32 {
    -- (A) Duplicate `Track(10)` -> dropped TWICE (`DROPS == 20`)!
    let (a, b) = dup_any(Track { id: 10u64 });
    let _ = a;
    let _ = b;
    let total = DROPS.load(AtomicOrdering.seq_cst);

    -- (B) Duplicate `Vec<u64>` -> drop first copy (frees heap buffer!), reclaim, read through second copy!
    var v = Vec<u64>.new();
    v.push(11u64);
    v.push(22u64);
    let (v1, v2) = dup_any(v);
    let _ = v1;
    var other1 = Vec<u64>.new();
    other1.push(99u64);
    other1.push(99u64);
    var other2 = Vec<u64>.new();
    other2.push(99u64);
    other2.push(99u64);
    let read_after_free = v2[0].*;
    builtin.mem.forget(v2);

    if total == 20u64 and read_after_free != 11u64 {
        return 42;
    }
    return total.as(i32);
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Expected**: `luna check` must reject `return (x, x);` inside `dup_any` with `E7402` (`use of moved affine local x`), because `(T == i32 and true) or true` does not prove `T :- Copy`.
- **Actual**: `luna check` exits `0` with zero diagnostics; compiled binary exits **`O0=42 | O2=42`** — `Track(10)` is dropped twice (`total == 20`), and `v2[0].*` reads reclaimed freed heap memory (`read_after_free != 11`; removing `forget(v2)` triggers immediate heap double-free)!

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w82_wave22/verify_w82_soundness.py::verify_0268_precondition_or_and_copy_unsoundness`:
- Counterexample: `[T_eq_i32 = False, T_is_copy = False]` satisfies `precond_holds == Or(And(T_eq_i32, True), True)` while `compiler_proves_T_copy == True`.

## Root Cause Analysis
In `compiler/fcu_verify/src/affine_cleanup.rs:6650-6669`:
```rust
    let mut disjuncts: SmallVec<[ExprId; 8]> = SmallVec::new();
    let mut stack: SmallVec<[ExprId; 8]> = SmallVec::new();
    stack.push(expr);
    while let Some(cur) = stack.pop() {
        ...
        match body.expr_view(cur) {
            ExprView::Or(l, r) => {
                stack.push(r);
                stack.push(l);
            }
            ExprView::And(l, r) => {
                collect_copy_rigids_from_precondition(pt, body, l, provider, out);
                collect_copy_rigids_from_precondition(pt, body, r, provider, out);
                return;
            }
            _ => disjuncts.push(cur),
        }
    }
```
The function conflates top-level conjunction splitting with disjunction flattening in the same loop:
- When `expr` is `Or(And(T == i32, true), true)`, the first pop expands `Or` onto `stack = [true, And(T == i32, true)]`.
- The second pop hits `ExprView::And(T == i32, true)`, **immediately recurses on `T == i32` writing `T` directly into `out`**, and executes `return;` — **completely discarding the sibling disjunct `true` still sitting on `stack` (and any previously collected `disjuncts`)**!
- Even for `requires (T == i32 and U == i32) or (T == Track)`, `T` is unconditionally added to `proven_copy_rigids`!

## Recommended Fix
Separate conjunction splitting (top-level `And` -> union of proven sets) from disjunction analysis (`Or` -> **intersection** of proven sets across all disjuncts):
```rust
fn collect_copy_rigids_from_precondition(...) -> SmallVec<[TermId; 4]> {
    match body.expr_view(expr) {
        ExprView::And(l, r) => {
            // Union of copy rigids proven by `l` and by `r`.
            let mut res = collect_copy_rigids_from_precondition(pt, body, l, provider);
            for t in collect_copy_rigids_from_precondition(pt, body, r, provider) {
                if !res.contains(&t) { res.push(t); }
            }
            res
        }
        ExprView::Or(l, r) => {
            // Intersection: a rigid `R` is proven Copy by `l or r` ONLY if proven Copy by BOTH `l` and `r`!
            let left = collect_copy_rigids_from_precondition(pt, body, l, provider);
            let right = collect_copy_rigids_from_precondition(pt, body, r, provider);
            left.into_iter().filter(|t| right.contains(t)).collect()
        }
        _ => /* single equality `Rigid(R) == CopyTy` -> smallvec![R], else empty */
    }
}
```
(Also audit `collect_linear_rigids_from_precondition` or any sibling precondition extractor if present for the exact same `Or`/`And` confusion.)
