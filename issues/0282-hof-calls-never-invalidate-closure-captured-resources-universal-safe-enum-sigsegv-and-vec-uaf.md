# Issue 0282: `memory_effects` Never Invalidates Closure-Captured Resources Passed to Higher-Order Functions (e.g. `std.sync.OnceLock.get_or_init`, `run_thunk`) — Universal Safe Enum `SIGSEGV` & `Vec` Heap UAF

- **Severity**: Sev-0 (Universal 100%-safe enum payload type-confusion `SIGSEGV` and `Vec` heap UAF across ANY same-module, cross-module, or `std` higher-order function accepting an impure `%c fn(...)` callback, at both `-O0` and `-O2`; second-order bypass of Issue `0128`)
- **Status**: Resolved on `swarm/fix-verify` (`fcu_verify/src/memory_effects.rs`: track exact `expr_closure_invalidations`/`local_closure_invalidations` and apply at non-pure HOF call sites + sibling enum layout invalidation)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:8394-8432` (direct call handler invalidates sibling `*DropType` arguments `pi != ci` across interface-only HOFs, but completely omits `arg_deps[ci]` — the impure closure's own captured dependencies — for BOTH `nodes_to_bump_interior_gen` and `nodes_to_inval_layout`, across both same-module and cross-module/cross-package HOFs)

## Authoritative Specification
- `docs/resource-management/memory-effects.md` & `docs/functions/closures.md`:
  - Passing an impure closure `|| { ... }` that captures pointers (`ep: *Slot`, `vp: *Vec<u64>`) to a higher-order function (`std.sync.OnceLock.get_or_init`, `run_thunk`, etc.) that invokes that closure MAY reallocate captured containers (`kill(v.buffer())`) or overwrite captured enums (`invalidate_layout(ep)`). Any live memory views derived from those captured resources prior to the HOF call MUST be invalidated (`E7302` / `E7303`).

## Minimal Self-Contained Repros

### Repro A — `std.sync.OnceLock.get_or_init` Enum `SIGSEGV` & Cross-Module `hof.run_thunk` `Vec` UAF (`w85_5b_pub_hof_thunk_capture_enum_sigsegv_and_vec_uaf.fl`)
```flurry
use std.collections.Vec;
use std.sync.OnceLock;

enum Slot {
    ptr(*u64),
    num(usize),
}

mod hof {
    pub fn run_thunk(f: %c fn())
    where
        c: Type.vars.Closure,
    {
        f();
    }
}

^attrs.compilation.inline_never
fn smash_enum_via_std_once() -> u64 {
    var val: u64 = 7u64;
    var e = Slot.ptr(val.ref);
    let ep = e.ref;
    let once = OnceLock<u64>.new();
    return ep match {
        Slot.ptr(p) => {
            let _ = once.get_or_init(|| -> u64 {
                ep.* = Slot.num(0x4141414141414141usize);
                0u64
            });
            -- `p.*` is now `0x4141414141414141` -> 100%-safe SIGSEGV!
            p.*.*
        },
        Slot.num(_) => 0u64,
    };
}

^attrs.compilation.inline_never
fn uaf_vec_via_pub_thunk() -> u64 {
    var v = Vec<u64>.new();
    v.push(42u64);
    let p: *u64 = v[0];
    let vp = v.ref;
    hof.run_thunk(|| {
        var i: u64 = 0u64;
        while i < 64u64 {
            vp.push(0x9999u64 +% i);
            i = i + 1u64;
        }
    });
    -- `p` points into the FREED old heap buffer of `v`!
    return p.*;
}

fn main() -> i32 {
    let _ = uaf_vec_via_pub_thunk();
    return smash_enum_via_std_once().as(i32);
}
```

### Repro B — Same-Module `local_run_thunk` Enum `SIGSEGV` (`w85_5c_same_module_thunk_capture_enum_sigsegv.fl`)
```flurry
enum Slot {
    ptr(*u64),
    num(usize),
}

fn local_run_thunk(f: %c fn())
where
    c: Type.vars.Closure,
{
    f();
}

^attrs.compilation.inline_never
fn smash_enum_via_local_thunk() -> u64 {
    var val: u64 = 7u64;
    var e = Slot.ptr(val.ref);
    let ep = e.ref;
    return ep match {
        Slot.ptr(p) => {
            local_run_thunk(|| {
                ep.* = Slot.num(0x4141414141414141usize);
            });
            p.*.*
        },
        Slot.num(_) => 0u64,
    };
}

fn main() -> i32 {
    return smash_enum_via_local_thunk().as(i32);
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Expected**: `luna check` must reject `p.*.*` with `E7303` (overwritten enum layout) and `p.*` with `E7302` (invalidated `Vec` view) in both Repro A and Repro B.
- **Actual**:
  - Repro A (`w85_5b`): `check_rc=0`, **`O0=139 (SIGSEGV) | O2=139 (SIGSEGV)`** — `std.sync.OnceLock.get_or_init` overwrites `e` through captured `ep`, and `hof.run_thunk` reallocates `v` through captured `vp` with ZERO diagnostics!
  - Repro B (`w85_5c`): `check_rc=0`, **`O0=139 (SIGSEGV) | O2=139 (SIGSEGV)`** — even same-module `local_run_thunk` fails to invalidate captured `ep`!

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w85_wave25/verify_w85_soundness.py::verify_0282_hof_thunk_captured_deps_invalidation`:
- Counterexample: `[closure_captures_target = True, target_passed_as_sibling_arg = False, hof_invalidates_cb_captures = False]` (SAT).
- Fix soundness: `hof_invalidates_cb_captures == True` proves `stale_view_uaf` UNSAT.

## Root Cause Analysis
1. In `compiler/fcu_verify/src/memory_effects.rs:8394-8432`, the Issue `0128` HOF guard only loops over `pi != ci` (sibling `*DropType` pointer arguments passed alongside callback `ci`), and only when `contract.from_interface_only` is true.
2. When a caller passes an impure closure `|| { ep.* = ...; }` or `|| { vp.push(...); }` to ANY non-`pure` callee (whether same-module `local_run_thunk`, cross-module `hof.run_thunk`, or `std.sync.OnceLock.get_or_init`), the mutated target (`ep`/`vp`) lives in **`arg_deps[ci]`** (the closure's captured environment dependencies), NOT in a sibling argument `pi != ci`!
3. Because the callee's summary only sees an opaque callback parameter `f: %c fn()`, it cannot list `f`'s caller-side captures in its own `outcomes` contract, and the call site never invalidates `arg_deps[ci]` in `nodes_to_bump_interior_gen` or `nodes_to_inval_layout` (nor checks closure-captured mutations performed by `cb_expr`).

## Recommended Fix
In `memory_effects.rs` (at direct call sites invoking a non-`pure` callee with an impure callable argument `cb_expr` at index `ci` — regardless of `from_interface_only`!):
- Either record the exact kills (`interior_generation` bumps) and layout invalidations (`layout_epoch` bumps) performed inside each local `ExprView::Closure` body (`expr_closure_invalidations`), and apply them at any non-`pure` call site that receives that closure (plus conservatively invalidate all captured deps in `arg_deps[ci]` when `cb_expr` is an opaque/indirect impure closure value), pushing affected nodes into BOTH `nodes_to_bump_interior_gen` and `nodes_to_inval_layout`!
- Also extend the sibling-argument HOF guard (`8416-8428`) to cover non-`Drop` enums (`nodes_to_inval_layout`) when `pointee` is/contains an enum.
