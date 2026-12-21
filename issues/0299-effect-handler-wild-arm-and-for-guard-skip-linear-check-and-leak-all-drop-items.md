# Issue 0299: `EffectHandle` Wildcard Handler Arms (`op(_) => {}` and `for pat if guard` / Refutable `for` Fallback `_ => ()`) Never Check `Linear` (`E7409` Bypass) and Silently Leak Every `Drop` Item (`O0/O2=0` vs `37`)

- **Severity**: **Sev-0** (Universal silent `Drop` leak on every idiomatic `for x if cond in iter` and refutable `for pat in iter` loop as well as `inline effect` wildcard handlers, leaking `Vec`/`String`/`Box`/`File`/`MutexGuard`, PLUS complete `Linear` `E7409` bypass on `op(_) => {}`!)
- **Status**: Resolved (`fcu_verify` `Linear`/`Drop` pattern checks in `9a39f4b6`; backend `lower.rs`/`inline_effects.rs`/`llvm_emit.rs` drop glue registration and wildcard/non-moving handler-arm drops in `swarm/fix-backend`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/affine_cleanup.rs:2923-2950` (`ExprView::EffectHandle` Phase 4 never calls `check_pattern_wild_discards_linear`, `check_nested_custom_drop_pattern`, or `record_drop_root` on handler arm patterns against the effect operation's parameter types!)
  - `compiler/fcu_elab/src/exprs.rs:27074-27093` (`elaborate_for_expr` emits a synthetic wildcard fallback arm `wild_pat => ()` whenever the `for` pattern is refutable or has an `if guard`)
  - `compiler/fcu_iir/src/inline_effects.rs:874-1082` (`inline_request_with_handler` lowers `EffectRequest` into `IirInstView::Match` whose top-level `PatView::Wild => ()` arm drops NOTHING for the moved effect argument!)

---

## Authoritative Specification

- **`docs/control-flow/basic.md` & `docs/resource-management/drop-elaboration.md`**:
  - In `for pat if guard in iter { body }` or `for refutable_pat in iter { body }`, every yielded `Drop` element skipped by a failed guard or unmatched pattern MUST run its `Drop.drop(*self)` destructor before continuing to the next iteration.
- **`docs/resource-management/linearity.md` & `docs/algebraic-effect-and-delimited-continuation/effect-abi.md`**:
  - An effect handler arm matching a `Linear` effect argument with a wildcard (`op(_) => {}`) — including the synthetic wildcard fallback of a guarded/refutable `for` loop over a `Linear` iterator — MUST be rejected with `E7409` (`LINEAR_NOT_CONSUMED`).
  - Matching an owning `Drop` effect argument with a wildcard (`op(_) => {}`) MUST drop the discarded argument.

---

## Minimal Self-Contained Repros

### Repro A — Everyday `for` Loop with Guard or Refutable Pattern Leaks 100% of Skipped `Drop` Items (`w89_10b_for_guard_pat_drop.fl`)

```flurry
use std.prelude.*;
use std.collections.Vec;

struct Track {
    id: i32,
    log: *i32,
}

impl Drop for Track {
    fn drop(*self) {
        self.log.*.* = self.log.*.* + self.id.*;
    }
}

fn test_for_guard_drop(log: *i32) -> i32 {
    var v = Vec<Track>.new();
    v.push(Track { id: 10, log });
    v.push(Track { id: 20, log });
    for t if t.id == 999 in v {
        let _ = t.id;
    }
    0
}

fn test_for_refutable_pat_drop(log: *i32) -> i32 {
    var v = Vec<Tuple<i32, Track>>.new();
    v.push((1, Track { id: 3, log }));
    v.push((2, Track { id: 4, log }));
    for (0, t) in v {
        let _ = t.id;
    }
    0
}

fn main() -> i32 {
    var drops: i32 = 0;
    let _ = test_for_guard_drop(drops.ref);
    let _ = test_for_refutable_pat_drop(drops.ref);
    -- Expected: 10 + 20 + 3 + 4 = 37
    drops
}
```

### Repro B — Direct `inline effect` Wildcard Arm Leaks `Drop` AND Bypasses `Linear` (`E7409`) (`w89_10d_inline_effect_wild_drop_leak.fl`)

```flurry
struct Track {
    id: i32,
    log: *i32,
}

impl Drop for Track {
    fn drop(*self) {
        self.log.*.* = self.log.*.* + self.id.*;
    }
}

struct MustUse {
    id: i32,
}

impl Linear for MustUse {}

inline effect send_track(t: Track);
inline effect send_lin(tok: MustUse);

inline fn produce_track(log: *i32) -> #send_track void {
    send_track(Track { id: 10, log })#;
    send_track(Track { id: 20, log })#;
}

inline fn produce_lin() -> #send_lin void {
    send_lin(MustUse { id: 7 })#;
}

fn main() -> i32 {
    var drops: i32 = 0;
    produce_track(drops.ref) # {
        send_track(_) => {},
    };
    produce_lin() # {
        send_lin(_) => {},
    };
    -- Expected: E7409 on `send_lin(_) => {}`, and Track(10) + Track(20) dropped (`drops == 30`)!
    drops
}
```

---

## Exact Expected vs Actual Output

Commands executed against `tmp/formals/deep-audit/luna-s1-astra3 --sysroot tmp/formals/deep-audit/library-s1-astra3`:

1. **`w89_10b_for_guard_pat_drop.fl`**:
   - `luna check` & `luna build` (`-O0` and `-O2`): exit `0`
   - **Expected**: exit **`37`** (`10 + 20 + 3 + 4` — all four skipped `Track` elements dropped)
   - **Actual**: **`RUN_O0=0 | RUN_O2=0`** (ZERO out of four destructors ever ran!)
2. **`w89_10d_inline_effect_wild_drop_leak.fl`**:
   - **Expected**: `luna check` MUST fail with `E7409` on `send_lin(_) => {}`, and `send_track(_) => {}` MUST drop both `Track`s (`drops == 30`).
   - **Actual**:
     - `luna check`: **`CHECK_RC=0`** (ZERO diagnostics — `MustUse: Linear` silently abandoned!)
     - `luna build` (`-O0` and `-O2`): **`BUILD_RC: O0=0 O2=0`**
     - Native execution: **`RUN_O0=0 | RUN_O2=0`** (both `Track(10)` and `Track(20)` leaked!)

---

## Root Cause Analysis

1. **Missing `Linear` & `Drop` pattern checks in `affine_cleanup.rs:2923-2950`**:
   - In `ExprView::EffectHandle` Phase 4, each handler arm calls `self.bind_pattern(&mut arm_state, arm.pattern, expr)` and checks `arm.guard`/`arm.body`, **but never checks `arm.pattern` against the effect operation's parameter type(s)** via `check_pattern_wild_discards_linear`, `check_nested_custom_drop_pattern`, or `record_drop_root`.
   - Consequently, `send_lin(_) => {}` (and any guarded/refutable `for` loop over a `Linear` iterator) never emits `E7409`, and wildcard handler arms never register drop glue for discarded `Drop` arguments!
2. **Missing drop emission for wildcard handler arms in `inline_effects.rs:874-1082` & `exprs.rs:27074-27093`**:
   - `elaborate_for_expr` (`exprs.rs:27080-27093`) desugars `for pat if guard in iter` / `for refutable_pat in iter` into an `emit_item` handler with a synthetic wildcard fallback arm `PatView::Wild => ()`.
   - `inline_request_with_handler` (`inline_effects.rs:1072-1081`) rewrites each `EffectRequest(arg)` into `IirInstView::Match { value: scrutinee, arms: cloned_arms }`, where `arg` has already been moved out of the producer (`VecIter.iterate`).
   - When the wildcard fallback arm `PatView::Wild => ()` wins, `IirInstView::Match` (`llvm_emit.rs:6180-6280`) sees `pat_moves_non_copy_emit == false` and NO binding local, and emits NO drop call for `scrutinee` — leaking the moved `Drop` value on every single skipped iteration or `op(_) => {}` call!

### Suggested Fix
- In `compiler/fcu_verify/src/affine_cleanup.rs:2923-2950`, extract the effect operation's instantiated parameter type(s) `op_param_ty` (single parameter or tuple of parameters) and run `check_pattern_wild_discards_linear`, `check_nested_custom_drop_pattern`, and `record_drop_root` (when `arm.pattern` discards a non-`Copy` `Drop` argument) for every handler arm.
- In `compiler/fcu_iir/src/inline_effects.rs` (and non-inline effect handler emission in `llvm_emit.rs`), ensure that any handler arm that does not move/bind an owned `Drop` effect argument (such as top-level `PatView::Wild => ()` or partial wildcard destructuring of a tuple/struct argument) drops the discarded argument(s) upon entering that arm (or bind the argument to a fresh local whose scope-exit cleanup drops it when the wildcard arm runs).
- Formal Z3 proof (`tmp/formals/deep-audit/round-84a05d05/w89_wave29/verify_w89_soundness.py`): `[0299] Bug SAT` (both Linear & Drop) + `[0299] Fix UNSAT`.
