# Issue 0157: Shallow `resolve_field_ty` in `default_is_linear_rec` & `default_needs_drop_rec` Silently Erases `Linear` (`E7409`) and Skips 100% of `Drop` Glue on Compound-Field Generic Structs/Enums (Including `std.collections.BinaryHeap` and `HoldOpt<MutexGuard>`!)

- **Severity**: **Sev-0** (Complete erasure of `Linear` resource checking `E7409` AND silent omission of ALL `Drop` glue — leaking 100% of heap buffers/destructors in `std.collections.BinaryHeap`, allocator-parametric `Vec`/`Box` wrappers, generic `?T`/`Tuple`/`Enum` wrappers, and causing permanent `Mutex` deadlocks!)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` (reproduced on `sound/fixes@32e18f04` / `luna-s1-w8`, `--sysroot library-s1-w8`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/provider.rs:1063-1110` (`default_is_linear_rec` — `resolve_field_ty` only substitutes top-level `TermData::Bound`, NEVER recursing into `?T`, `Tuple<T, U>`, `Vec<T, .A = A, .allocator = allocator>`, `Box<T, ...>`, `Array<T, N>`, `Record`, `ErrorResult`, or nested `Nominal` field types!)
  - `compiler/fcu_verify/src/provider.rs:1184-1231` (`default_needs_drop_rec` — identical shallow `resolve_field_ty` bug!)

---

## Authoritative Semantics

- **`docs/resource-management/index.md` & `docs/resource-management/drop-elaboration.md`**:
  - A struct or enum is `Linear` iff it directly implements `Linear` OR any of its instantiated fields/variant payloads (including nested `?T`, `(T, U)`, `Array<T, N>`, or parameterized nominals) is `Linear`.
  - A struct or enum requires structural drop glue iff it implements `Drop` OR any of its **instantiated** fields/variant payloads requires drop (e.g., `BinaryHeap<T>` wrapping `Vec<T, .A = A, .allocator = allocator>`, `OptWrap<T> { x: ?T }`, `TupWrap<T> { x: Tuple<T, i32> }`, `HoldOpt<MutexGuard<i32>>`).

---

## Minimal Self-Contained Repros

### Repro A: 6-Line Complete Erasure of `Linear` (`E7409` Bypassed — `check=0 | O0=99 | O2=99`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w36/w10_generic_opt_erases_linear.fl`:

```flurry
struct Lin { x: i32 }
impl Linear for Lin {}

struct OptWrap where T { x: ?T }
struct TupWrap where T { x: Tuple<T, i32> }

fn main() -> i32 {
    -- BOTH Linear resources are SILENTLY DROPPED with ZERO E7409!
    let a = OptWrap<Lin> { x: Lin { x: 1 } };
    let b = TupWrap<Lin> { x: (Lin { x: 2 }, 0) };
    let _ = a;
    let _ = b;
    99
}
```

### Repro B: Permanent `Mutex` Deadlock (`HoldOpt<MutexGuard<i32>>` Never Runs `MutexGuard.drop()` -> `O0=99 | O2=99`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w36/w9c_mutex_guard_opt_wrap_deadlock.fl`:

```flurry
use std.sync.{Mutex, MutexGuard};

struct HoldOpt where T { inner: ?T }

fn lock_and_leak_guard(m: *Mutex<i32>) {
    let h = HoldOpt<MutexGuard<i32>> { inner: m.lock() };
    let _ = h;
    -- `h` drops here — MUST drop `MutexGuard<i32>` and unlock `m`, but ZERO drop call is emitted!
}

fn main() -> i32 {
    var m = Mutex<i32>.new(42);
    lock_and_leak_guard(m.ref);
    -- `try_lock()` fails with `WouldBlock` (99) instead of returning 42!
    m.try_lock() match {
        g2! => g2.as_ptr().*,
        error _ => 99,
    }
}
```

### Repro C: Real Stdlib `std.collections.BinaryHeap<Item>` Leaks All Unpopped Elements & Its `Vec` Heap Buffer (`O0=2 | O2=2`, Expected `4`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w36/w6_binary_heap_drop_count.fl`:
- Pushes 4 `Drop`-tracked `Item`s into `BinaryHeap<Item>`, pops 2, drops `BinaryHeap` on scope exit: only the 2 popped items drop (**`DROPS == 2`** instead of **`4`**; the remaining 2 items and the `Vec` heap allocation are never dropped!).

### Repro D & E: Generic Wrappers Around `?T` / `Tuple<T, i32>` / `Enum<?T>` / `Vec<T, ...>` / `Box<T, ...>` Emit ZERO Drop Calls (`O0=0 | O2=0`)
Saved at:
- `tmp/formals/deep-audit/round-84a05d05/w36/w8_generic_opt_and_tuple_drop_leak.fl` (`OptWrap<Item>`, `TupWrap<Item>`, `EnumWrap<Item>` -> **`O0=0 | O2=0`** instead of `3`!)
- `tmp/formals/deep-audit/round-84a05d05/w36/w6d_generic_rdep_struct_wrapping_vec_drop_count.fl` (`GenHolder<Item> { data: Vec<T, .A = A, .allocator = allocator> }` -> **`O0=0 | O2=0`** instead of `2`; LLVM IR of `work()` ends in bare `ret void` with zero drop call!)
- `tmp/formals/deep-audit/round-84a05d05/w36/w6g_rdep_struct_wrapping_box_drop_count.fl` (`BoxWrap<Item> { b: Box<T, .A = A, .allocator = allocator> }` -> **`O0=0 | O2=0`** instead of `1`!)

---

## Expected vs Actual Output

### Expected
- Repro A (`w10`): MUST be rejected with **`E7409`** (`Linear` local must be consumed exactly once).
- Repro B (`w9c`): MUST unlock `m` when `h` drops and return **`42`**.
- Repro C (`w6`): MUST drop all 4 `Item`s and return **`42`** (`DROPS == 4`).
- Repros D–E (`w8`, `w6d`, `w6g`): MUST drop all wrapped items (`3`, `2`, `1` respectively).

### Actual (on `luna-s1-w8` / `sound/fixes@32e18f04`)
```text
w10_generic_opt_erases_linear.fl:                      check=0 | O0=99 | O2=99  (Linear E7409 ERASED!)
w9c_mutex_guard_opt_wrap_deadlock.fl:                  check=0 | O0=99 | O2=99  (Mutex NEVER unlocked!)
w6_binary_heap_drop_count.fl:                          check=0 | O0=2  | O2=2   (Expected 4! BinaryHeap leaks!)
w8_generic_opt_and_tuple_drop_leak.fl:                 check=0 | O0=0  | O2=0   (Expected 3! ZERO drops!)
w6d_generic_rdep_struct_wrapping_vec_drop_count.fl:    check=0 | O0=0  | O2=0   (Expected 2! ZERO drops!)
w6g_rdep_struct_wrapping_box_drop_count.fl:            check=0 | O0=0  | O2=0   (Expected 1! ZERO drops!)
```

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w36/verify_w36_soundness.py`:
- **SAT (unsound)**: `field_is_compound = True`, `arg_is_linear_or_drop = True`, `deep_subst_performed = False` => `classified_linear_or_drop = False`.
- **UNSAT (soundness restored)**: recursively substituting nominal `args` into compound field types makes `field_is_compound && arg_is_linear_or_drop && !classified_linear_or_drop` unsatisfiable.

---

## Root Cause Analysis

Both `default_is_linear_rec` (`compiler/fcu_verify/src/provider.rs:1064-1071`) and `default_needs_drop_rec` (`compiler/fcu_verify/src/provider.rs:1185-1192`) contain the exact same broken closure:

```rust
let resolve_field_ty = |fty: TermId| -> TermId {
    match fcu.pool.view(fty) {
        TermData::Bound { index, .. } => {
            args.get(index as usize).copied().unwrap_or(fty)
        }
        _ => fty,
    }
};
```

This ONLY replaces a bare top-level `TermData::Bound { index }` field (e.g. `field: T`). For **any** compound field type containing `Bound` parameters:
1. `x: ?T` (`Optional(Bound(0))`): `resolve_field_ty` returns `Optional(Bound(0))` unchanged! `default_is_linear_rec(Bound(0))` returns `false`, and `default_needs_drop_rec(Bound(0))` fails to see `Item`/`MutexGuard`'s `Drop` (or hits `Bound`!).
2. `x: Tuple<T, i32>` (`Tuple([Bound(0), i32])`): unchanged -> `false`!
3. `data: Vec<T, .A = A, .allocator = allocator>` (`Nominal(Vec, [Bound(0), Bound(1), Bound(2)])`): unchanged! When `default_needs_drop_rec` queries `fcu.find_matching_trait_impl(drop_trait, Vec<Bound(0), Bound(1), Bound(2)>)`, `impl Drop for Vec` requires `A :- Allocator`, which fails for uninstantiated `Bound(1)`! It then recurses into `Vec`'s raw fields (`raw_addr: usize, raw_len: usize, raw_cap: usize`), finds all `usize` (`Copy`), and returns **`false`**!

Consequently, `AffineChecker` computes `local_needs_drop[loc] = false` and `local_is_linear[loc] = false`, emitting **zero** `ScopeExitDrop` cleanup sites and **zero** `E7409` diagnostics!

---

## Recommended Fix

1. **Carry an active type-argument substitution stack `&[&[TermId]]` (or perform recursive `Bound` substitution without interning, or intern via `&mut PerThread`) in BOTH `default_is_linear_rec` and `default_needs_drop_rec` (`compiler/fcu_verify/src/provider.rs`)**:
   - Note that `VerifyBodyProvider::needs_drop_type(&self, pt: &mut PerThread<'_>, ty: TermId)` and `is_linear_type` already have `&mut PerThread<'_>` (or can recursively substitute `TermData::Bound { index, .. }` across `Optional`, `Tuple`, `Record`, `ErrorResult`, `Nominal { decl, args }`, `NormalForm { head, args }`, `Closure`, `ContextualClosure` using a read-only `env: &[TermId]` parameter — and when checking `find_matching_trait_impl(drop_trait/linear_trait, ...)` on a nested `Nominal` whose `args` contain `Bound`, substitute `args` using `pt` or `substitute_bound_terms` before querying `find_matching_trait_impl`!).
   - Also check `default_is_copy_rec` (`provider.rs:950-1024`) and any other `resolve_field_ty` helper across `fcu_verify`, `fcu_elab`, `fcu_iir`, and `luna/src/fcu_driver.rs` for the exact same shallow `Bound` substitution bug!
2. **Regression tests**:
   - Negative `E7409` test for `w10_generic_opt_erases_linear.fl` (`OptWrap<Lin>`, `TupWrap<Lin>`, `EnumWrap<Lin>`).
   - Positive `-O0` & `-O2` execution tests for `w9c_mutex_guard_opt_wrap_deadlock.fl` (`42`), `w6_binary_heap_drop_count.fl` (`42`, `DROPS==4`), `w8_generic_opt_and_tuple_drop_leak.fl` (`3`), `w6d_generic_rdep_struct_wrapping_vec_drop_count.fl` (`2`), and `w6g_rdep_struct_wrapping_box_drop_count.fl` (`1`).
