# Issue 0272: Inherent Method Resolution Omits Visibility Checks Across Packages and Modules — Safe Uninitialized `OnceLock` Deref `SIGSEGV` via Private `finish_init`

- **Severity**: Sev-0 (Complete cross-package and cross-module visibility bypass on inherent receiver and static methods; calling private `std.sync.OnceLock.finish_init(2u32)` causes 100%-safe uninitialized memory dereference `SIGSEGV` at both `-O0` and `-O2`)
- **Status**: Resolved on `swarm/fix-elab` (persisted `DeclFlags::IS_PRIVATE` during HIR ingestion and enforced three-tier inherent member visibility `E2271` across static, receiver, and associated member lookups)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:11724-11731` (static associated method lookup `Type.method(...)` via `inherent_members` omits visibility check)
  - `compiler/fcu_elab/src/exprs.rs:12512-12523` (receiver method lookup `val.method(...)` via `inherent_members` omits visibility check)

## Authoritative Specification
- `docs/code-organization/visibility.md`:
  - Flurry defines three visibility tiers for declarations, including inherent `impl` methods: default package-private (accessible only within the defining package), `private` (defining module and its submodules), and `pub` (globally accessible).
  - Safety-critical `std` types (such as `OnceLock`, `Vec`, `HashMap`, `Future`, `Arena`) rely on package-private / `private` helper methods to protect internal `unsafe` invariants (`MaybeUninit`, buffer capacity, atomic state machines).

## Minimal Self-Contained Repros

### Repro A — Calling Cross-Package Private `OnceLock.finish_init(2u32)` Causes 100%-Safe `SIGSEGV` (`w83_4_private_inherent_method_oncelock_sigsegv.fl`)
```flurry
use std.sync.OnceLock;

^attrs.compilation.inline_never
fn fill_stack() -> u64 {
    var a = [
        0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64,
        0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64, 0x4141414141414141u64,
    ];
    return a[0].* +% a[15].*;
}

^attrs.compilation.inline_never
fn call_private_oncelock_finish_init() -> u64 {
    let cell = OnceLock<*u64>.new();
    -- `finish_init` (`library/std/sync/locks.fl:588`) is package-private to `std`!
    -- Calling it sets `state = 2` while `value: MaybeUninit<*u64>` is UNINITIALIZED!
    cell.finish_init(2u32);
    let p? = cell.get() else { return 0u64; };
    return p.*.*;
}

fn main() -> i32 {
    let _ = fill_stack();
    return call_private_oncelock_finish_init().as(i32);
}
```

### Repro B — Static `private fn`, Receiver `private fn`, and Cross-Package `Vec.reserve_slow` (`w83_4b_private_static_and_receiver_methods.fl`)
```flurry
use std.collections.Vec;

mod vault {
    pub struct Secret {
        private val: u64,
    }
    impl Secret {
        private fn make_secret() -> Self {
            return Secret { val: 42u64 };
        }
        private fn read_secret(*self) -> u64 {
            return self.val.*;
        }
    }
}

fn main() -> i32 {
    let s = vault.Secret.make_secret();
    let a = s.read_secret();
    var v = Vec<u64>.new();
    let _ = v.reserve_slow(0usize, 0usize, 4usize) ! { _ => {} };
    return a.as(i32);
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Expected**: `luna check` must reject `cell.finish_init(2u32)`, `vault.Secret.make_secret()`, `s.read_secret()`, and `v.reserve_slow(...)` with a visibility diagnostic (`E2271` / `E4012`).
- **Actual**:
  - Repro A (`w83_4`): `check_rc=0`, **`O0=139 (SIGSEGV) | O2=139 (SIGSEGV)`** — `cell.finish_init(2u32)` corrupts `OnceLock`'s state machine so `cell.get()` exposes uninitialized stack memory `0x4141414141414141` as `*u64`!
  - Repro B (`w83_4b`): `check_rc=0`, **`O0=42 | O2=42`** — static `private fn`, receiver `private fn`, and cross-package package-private `Vec.reserve_slow` all compile and execute freely!

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w83_wave23/verify_w83_soundness.py::verify_0272_private_inherent_method_visibility`:
- Counterexample: `[caller_pkg = 1, callee_pkg = 0, callee_is_pub = False, compiler_checks_method_vis = False]`.

## Root Cause Analysis
`compiler/fcu_elab/src/exprs.rs:11724-11731` (static associated method calls `T.m(...)`) and `lines 12512-12523` (receiver method calls `x.m(...)`) resolve candidates via `inherent_members` / `select_inherent_member*` without ever checking `meta.visibility` (`Visibility::Public` vs `Visibility::Package` vs `Visibility::Private`) against `(elab.pkg, elab.module)`. (Same check should also be audited in `eval_inherent_comptime_method_call` at `sigs.rs:5759`.)

## Recommended Fix
Add a shared `check_decl_visibility(elab, method_decl, span)` helper (enforcing `docs/code-organization/visibility.md`: `Public` always allowed, `Package` requires `elab.pkg == meta.pkg`, `Private` requires `elab.pkg == meta.pkg && is_module_within_subtree(fcu, elab.module, meta.module)`) and call it whenever an inherent static method, inherent receiver method, or inherent comptime method is selected (emitting `E2271` / `E4012` when an inaccessible inherent method is resolved).
