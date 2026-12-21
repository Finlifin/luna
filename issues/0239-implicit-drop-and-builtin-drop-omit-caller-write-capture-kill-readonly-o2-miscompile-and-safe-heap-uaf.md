# Issue 0239: Implicit `Drop` and `builtin.mem.drop` Omit Caller Writes, Captures, and Kills — Unannotated RAII `-O0` vs `-O2` `readonly` Miscompile and Universal Safe Heap UAF

- **Severity**: **Sev-0 (Critical Compiler Miscompilation & Memory-Safety Soundness)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `1a1c6701`, `85e7948a`, `7dd7d2d9`. Originally: `Open` on `luna-s1-wave18` (`dev@ba924ba9`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:1969-2044` (`check_dropck_for_local`, `check_scheduled_drops_at_expr`, `exit_top_scope_with_dropck`)
  - `compiler/fcu_verify/src/memory_effects.rs:10946-10985` (folding `affine.drop_footprint_sources` without updating `param_written` / `param_captured` / `TwoGraphState` interior generations)
  - `library/builtin/mem/raw.fl:339-343` (`pub fn drop(value: T) where T, outcomes empty_effect() {}`)

## Authoritative `docs/` Citations

- `docs/resource-management/memory-effects.md` & `docs/resource-management/drop-elaboration.md`: Implicit `Drop.drop(*self)` invocations execute ordinary destructor code at scope exit, reassignment, and temporary retirement. Any writes, captures, or resource kills performed by `Drop.drop` through pointers stored in the dropped value are real memory effects of the enclosing function: they MUST invalidate affected live memory views (`E7302`), be verified against explicit `outcomes` contracts (e.g. `outcomes read(p)`), and prevent unsound LLVM `readonly` / `captures(none)` attributes.

## Root Cause Analysis

1. **Defect A — `memory_effects.rs` never applies implicit `Drop` writes, captures, or kills to `TwoGraphState` or parameter effect flags (`param_written` / `param_captured`)**:
   In `exit_top_scope_with_dropck` (`memory_effects.rs:2027-2044`) and `check_scheduled_drops_at_expr` (`2013-2020`):
   ```rust
   for &local in frame.iter().rev() {
       let idx = local.index();
       if self.scheduled_drops.contains(&(exit_expr, local)) {
           self.check_dropck_for_local(state, local, exit_expr);
       }
       if let Some(&nid) = state.local_nodes.get(idx) {
           state.kill_node(nid, exit_expr, KillReason::ScopeExit);
       }
   }
   ```
   `check_dropck_for_local` only verifies that pointers stored inside `local` are still alive (`check_dep_valid`). It **never**:
   - consults the `Drop.drop` callee summary for `local`'s type (or transitive fields) to mark `param_written[i]` / `param_captured[i]` for any parameter reachable via `state.local_deps[idx]`;
   - records `write(dep)` / `kill(dep.buffer())` in the function's footprint for checking against explicit `outcomes read(p)` clauses;
   - bumps interior generations (`bump_interior_gen`) on outer locals referenced by `state.local_deps[idx]` when `Drop.drop` kills/reallocates their backing buffer!

   Consequently:
   - **Even an ordinary unannotated RAII function** `fn plain_mutate_via_drop(p: *i64) -> i64` that creates a local RAII guard `Mutator { p, v: 77 }` whose `Drop` writes `self.p.*.* = self.v.*` has `param_written[0] == false` and `param_captured[0] == false`, so `fcu_iir/src/llvm_emit.rs` attaches **`ptr readonly captures(none) %0`**! Under `-O2`, LLVM assumes `plain_mutate_via_drop(x.ref)` cannot write to `x`, folds the caller's reload of `x` back to the pre-call value (`10`), and silently returns `0` instead of `67`.
   - **Explicit `outcomes read(p)` contracts are silently violated**: `fn sneaky_readonly(p: *i64) -> i64 where outcomes read(p)` passes `luna check` (`CHECK=0`) despite mutating `p.*` via implicit `Drop`, and also miscompiles `-O0 = 67` vs `-O2 = 0`.
   - **Universal 100%-safe heap UAF (`E7302` bypass)**: dropping a local guard `Killer { target: v.ref }` whose `Drop` reallocates/clears `v` never bumps `v`'s interior generation, leaving `let p = v.get_ref(0usize)` live after `v`'s buffer has been freed and reclaimed!

2. **Defect B — `builtin.mem.drop` (`library/builtin/mem/raw.fl:339-343`) falsely declares `outcomes empty_effect()`**:
   ```flurry
   pub fn drop(value: T)
   where
       T,
       outcomes empty_effect(),
   {}
   ```
   Because `builtin.mem.drop` moves an arbitrary `T` into its body and drops it at function exit, declaring `outcomes empty_effect()` falsely promises callers that dropping `T` performs no reads, writes, or kills — causing `builtin.mem.drop(Killer { target: v.ref })` to bypass `E7302` and yield live heap UAF even if scope-exit drops are fixed separately.

## Minimal Self-Contained Repros

### Repro 1: Unannotated RAII Guard Silent `-O0` vs `-O2` Miscompilation (`ptr readonly captures(none)`)

File: `tmp/formals/deep-audit/round-84a05d05/w75_wave15/w75_5h_plain_drop_readonly_o2.fl`

```flurry
struct Mutator {
    p: *i64,
    v: i64,
}
impl Drop for Mutator {
    fn drop(*self) {
        self.p.*.* = self.v.*;
    }
}

^attrs.compilation.inline_never
fn plain_mutate_via_drop(p: *i64) -> i64 {
    do {
        let _m = Mutator { p: p, v: 77i64 };
    };
    p.*
}

fn main() -> i32 {
    var x: i64 = 10i64;
    let before = x;
    let _ = plain_mutate_via_drop(x.ref);
    let after = x;
    (after - before).as(i32)
}
```

### Repro 2: Explicit `outcomes read(p)` Bypass + `-O0` vs `-O2` Miscompile

File: `tmp/formals/deep-audit/round-84a05d05/w75_wave15/w75_5g_drop_readonly_miscompile.fl` — identical to Repro 1 with `where outcomes read(p)` on `sneaky_readonly(p: *i64) -> i64`.

### Repro 3: Universal 100%-Safe Heap UAF via Implicit Scope-Exit `Drop` (`w75_5c`) and `builtin.mem.drop` (`w75_5b`)

File: `tmp/formals/deep-audit/round-84a05d05/w75_wave15/w75_5c_implicit_drop_uaf.fl`

```flurry
use std.collections.Vec;

struct Killer {
    target: *Vec<u64>,
}

impl Drop for Killer {
    fn drop(*self) {
        var i: u64 = 0u64;
        while i < 64u64 {
            self.target.push(0x9999u64 + i);
            i = i + 1u64;
        }
    }
}

fn main() -> i32 {
    var v = Vec<u64>.new();
    v.push(0x1111u64);
    let p? = v.get_ref(0usize) else { return 1i32; };
    do {
        let _k = Killer { target: v.ref };
    };
    var poison = Vec<u64>.new();
    poison.push(0x41414141u64);
    poison.push(0x42424242u64);
    poison.push(0x43434343u64);
    poison.push(0x44444444u64);
    let val = p.*;
    if val != 0x1111u64 { 7i32 } else { 3i32 }
}
```

(`w75_5b_drop_empty_effect_uaf.fl` replaces `do { let _k = ... };` with `let k = Killer { target: v.ref }; builtin.mem.drop(k);` and reproduces identically.)

## Expected vs Actual Output

Commands executed with `tmp/formals/deep-audit/luna-s1-wave18 --sysroot tmp/formals/deep-audit/library-s1-wave18 --cache-dir tmp/formals/deep-audit/cache-s1-wave18`:

- **`w75_5h_plain_drop_readonly_o2.fl`**:
  - Expected: `CHECK=0`, `O0=67`, `O2=67`, LLVM parameter `%0` NOT marked `readonly`.
  - Actual: **`CHECK=0`**, **`O0=67`**, **`O2=0`**.
  - Emitted LLVM IR (`luna dump --emit llvm`):
    ```llvm
    define fastcc i64 @_FL3FP29_w75_5h_plain_drop_readonly_o2N21_plain_mutate_via_dropG0_Hwrafwu37mwiyke5ybt5yoj6sbz74ybbo(ptr readonly captures(none) %0) #2
    ```
- **`w75_5g_drop_readonly_miscompile.fl`**:
  - Expected: compile error (`outcomes read(p)` violated by `Mutator.drop` writing `*p`).
  - Actual: **`CHECK=0` (false accept)**, **`O0=67`**, **`O2=0`** (`ptr readonly captures(none) %0`).
- **`w75_5c_implicit_drop_uaf.fl` (implicit scope-exit `Drop`)**:
  - Expected: `E7302` (`p` invalidated when `Killer.drop` reallocates `v`).
  - Actual: **`CHECK=0` (false accept)**, **`O0=7`**, **`O2=7`** (live heap UAF reads corrupted/reclaimed heap memory).
- **`w75_5b_drop_empty_effect_uaf.fl` (`builtin.mem.drop`)**:
  - Expected: `E7302`.
  - Actual: **`CHECK=0` (false accept)**, **`O0=7`**, **`O2=7`** (live heap UAF).

## Z3 Formal Verification

`tmp/formals/deep-audit/round-84a05d05/w75_wave15/verify_w75_soundness.py` (`check_0239_implicit_drop_readonly_uaf`) formally models `param_written` omission across implicit `Drop` and proves the `-O0 = 67` vs `-O2 = 0` divergence (`SAT`).

## Recommended Fix

1. In `compiler/fcu_verify/src/memory_effects.rs`, at every drop site (`exit_top_scope_with_dropck`, `check_scheduled_drops_at_expr`, temporary drops, and overwrite drops), propagate the `Drop.drop` callee summary of the dropped type (and all transitive fields/elements) onto `state.local_deps[local]`:
   - If `Drop.drop` may write through a stored pointer (or call unknown/external code), mark `param_written[i] = true` for every parameter node in `local_deps`, record `write(dep)` in the function footprint (so `outcomes read(p)` rejects it), and record `param_captured[i] = true` if `Drop.drop` may capture `self` or stored pointers.
   - If `Drop.drop` may kill/modify interior heap storage reachable through a stored pointer (or has non-empty kill footprint / external call), bump the interior generation (`bump_interior_gen`) of every reachable container node in `local_deps` so live views like `p = v.get_ref(0)` are rejected with `E7302`.
2. Remove the unsound `outcomes empty_effect()` annotation from `builtin.mem.drop` (`library/builtin/mem/raw.fl:339-343`) and ensure call-site verification of generic `fn(value: T)` accounts for `T`'s concrete `Drop` effects when `value` is dropped inside the callee.
