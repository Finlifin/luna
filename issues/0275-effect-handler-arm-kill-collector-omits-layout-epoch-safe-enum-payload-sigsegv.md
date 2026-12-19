# Issue 0275: `memory_effects` `EffectHandle` Arm Kill Collector Omits `layout_epoch` — Safe Enum Payload Type-Confusion `SIGSEGV`

- **Severity**: Sev-0 (100%-safe enum payload type-confusion `SIGSEGV` at both `-O0` and `-O2` when an effect handler arm overwrites an enum while `computation` or post-`EffectHandle` code holds an active payload pointer)
- **Status**: Resolved on `swarm/fix-verify` (`fcu_verify/src/memory_effects.rs`: `ArmInvalidationKind::{Whole, Interior, Layout}` propagates enum `layout_epoch` across `EffectRequest` and post-`EffectHandle` state)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:6231-6249` (`EffectHandle` handler-arm diff loop records `generation` and `interior_generation` into `op_kills` and `all_arm_kills`, completely omitting `layout_epoch`)
  - `compiler/fcu_verify/src/memory_effects.rs:6456-6515` (reentrant conflict check and post-`EffectHandle` kill propagation apply only `generation` / `interior_generation`, omitting `invalidate_layout`)

## Authoritative Specification
- `docs/resource-management/memory-effects.md` & `docs/algebraic-effect-and-delimited-continuation/index.md`:
  - Any pointer derived into an enum variant payload carries a `DepStrength::LayoutStable` dependency tied to the enum storage's `layout_epoch`.
  - Overwriting an enum with a new variant (including through a pointer `ep.* = Slot.num(...)` inside an effect handler arm) invalidates its `layout_epoch` and MUST invalidate active payload views both inside the handled computation (`E7302`/`E7303`) and after the `EffectHandle` expression exits.

## Minimal Self-Contained Repros

### Repro A — Active Payload Pointer Inside Handled Computation (`w84_2b_effect_handler_enum_layout_epoch_sigsegv.fl`)
```flurry
effect flip() -> void;

enum Slot {
    ptr(*u64),
    num(usize),
}

^attrs.compilation.inline_never
fn smash_enum_via_handler() -> u64 {
    var val: u64 = 7u64;
    var e = Slot.ptr(val.ref);
    let ep = e.ref;
    let out: u64 = do {
        ep match {
            Slot.ptr(p) => {
                flip();
                p.*.*
            },
            Slot.num(_) => 0u64,
        }
    }# {
        flip() => {
            ep.* = Slot.num(0x4141414141414141usize);
            resume(());
        }
    };
    return out;
}

fn main() -> i32 {
    return smash_enum_via_handler().as(i32);
}
```

### Repro B — Payload Pointer Outliving `EffectHandle` (`w84_2c_effect_handler_post_enum_layout_sigsegv.fl`)
```flurry
effect flip() -> void;

enum Slot {
    ptr(*u64),
    num(usize),
}

^attrs.compilation.inline_never
fn smash_post_handle_enum() -> u64 {
    var val: u64 = 7u64;
    var e = Slot.ptr(val.ref);
    let ep = e.ref;
    return ep match {
        Slot.ptr(p) => {
            do {
                flip();
            }# {
                flip() => {
                    ep.* = Slot.num(0x4141414141414141usize);
                    resume(());
                }
            };
            p.*.*
        },
        Slot.num(_) => 0u64,
    };
}

fn main() -> i32 {
    return smash_post_handle_enum().as(i32);
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Expected**: `luna check` must reject `p.*.*` in both Repro A and Repro B with `E7303` / `E7302` (invalidated enum layout / reentrant effect-handler invalidation).
- **Actual**:
  - Repro A (`w84_2b`): `check_rc=0`, **`O0=139 (SIGSEGV) | O2=139 (SIGSEGV)`** — `p.*.*` dereferences `0x4141414141414141` as `*u64`!
  - Repro B (`w84_2c`): `check_rc=0`, **`O0=139 (SIGSEGV) | O2=139 (SIGSEGV)`** — post-`EffectHandle` `p.*.*` dereferences `0x4141414141414141` as `*u64`!

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w84_wave24/verify_w84_soundness.py::verify_0275_effect_handler_layout_epoch`:
- Counterexample: `[pre_layout = 0, post_layout = 1, view_layout = 0, compiler_tracks_layout = False]` (SAT).
- Fix soundness: `compiler_tracks_layout == True` proves `unsafe_deref` UNSAT.

## Root Cause Analysis
In `compiler/fcu_verify/src/memory_effects.rs:6231-6249`, after evaluating each handler arm against `pre_state`, the diff loop checks ONLY:
- `after.generation != before.generation`
- `after.interior_generation != before.interior_generation`

When a handler arm overwrites an enum via `ep.* = Slot.num(...)`, `WritePtr` calls `state.invalidate_layout(nid)` — bumping `after.layout_epoch` while leaving `generation` and `interior_generation` unchanged. Consequently:
1. Neither `op_kills` (applied at `EffectRequest` sites inside `computation`) nor `all_arm_kills` (checked against `comp_borrowed` at line 6456 and propagated to post-`EffectHandle` `state` at line 6508) records the enum layout invalidation.
2. Live `DepStrength::LayoutStable` payload pointers remain valid across `flip()` and after `EffectHandle` exits, dereferencing arbitrary forged bit patterns as pointers.

## Recommended Fix
Extend `op_kills` and `all_arm_kills` (e.g., an enum `ArmInvalidationKind { Whole, Interior, Layout }`) to detect `after.layout_epoch != before.layout_epoch` at `memory_effects.rs:6231-6249`, apply `state.invalidate_layout(nid, cause_expr)` at `EffectRequest` sites (line 5718) and post-`EffectHandle` propagation (line 6508), and report `E7303` in the reentrant conflict check (line 6456) whenever `comp_borrowed` holds a layout-dependent view of `nid`.
