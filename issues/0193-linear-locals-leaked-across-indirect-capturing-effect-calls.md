# Issue 0193: Live `Linear` Locals Are Silently Leaked Across Indirect Capturing Effect Calls (Helper `fn`, Function Pointer, and `dyn Trait`)

- **Severity**: Sev-1 (Soundness violation of Flurry's `Linear` exact-once resource contract: wrapping a capturing effect request `bail()#` in a 1-line helper function, function pointer, or `dyn Trait` method completely bypasses `E7409`, allowing aborting handlers to drop live `Linear` obligations unconsumed)
- **Status**: Resolved on branch `swarm/fix-verify` (`affine_cleanup::check_call_effects` enforces `Linear` consumption (`E7409`) across `Call`, `CallSimple`, and `DynCall` whenever the callee's effect row or `HAS_NON_DIRECT_EFFECT` flag indicates a potentially aborting non-`DirectPassing` effect).
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/affine_cleanup.rs:2208-2214` (`ExprView::Call`: checks `HAS_NON_DIRECT_EFFECT` for `mark_live_drops_across_unwind`, but never checks live `Linear` locals via `record_exit_cleanup_roots`)
  - `compiler/fcu_verify/src/affine_cleanup.rs:2455-2600` (`ExprView::DynCall`: same omission when trait method has non-direct/capturing effect row)
  - Compare `compiler/fcu_verify/src/affine_cleanup.rs:2784-2789` (`ExprView::EffectRequest` calls BOTH `mark_live_drops_across_unwind(state)` AND `record_exit_cleanup_roots(state, expr)`!)

## Authoritative Specification Citations
- `docs/resource-management/once-clone-copy.md:95-109`:
  > 当某项资源要求**必须恰好显式消费一次**... 通过显式实现 `builtin.Linear` 声明**线性类型**... `Linear` 禁止隐式丢弃、必须显式消费。
- `docs/resource-management/drop-elaboration.md:48-50`:
  > 挂起清理、取消或丢弃续延，还需能够保持环境并兑现剩余责任的协议。

## Minimal Self-Contained Repro (`w57_2d_linear_indirect_effect_3vectors.fl`)
```flurry
use std.prelude.*;

static CONSUMED: i32 = 0;

struct LinToken { id: i32 }
impl Linear for LinToken {}

fn consume_lin(t: LinToken) -> i32 {
    CONSUMED = CONSUMED + 1;
    let { id } = t;
    id
}

effect bail(catch k: builtin.Continuation) -> i32;

-- Vector 1: Direct callee helper `do_bail() -> #bail i32`
fn do_bail() -> #bail i32 {
    bail()#
}

fn body_helper_bail() -> #bail i32 {
    let tok = LinToken { id: 1 };
    let _ = do_bail();
    consume_lin(tok)
}

-- Vector 2: Function pointer / closure performing `#bail`
fn body_closure_bail(f: fn() -> #bail i32) -> #bail i32 {
    let tok = LinToken { id: 2 };
    let _ = f();
    consume_lin(tok)
}

-- Vector 3: `dyn Trait` method performing `#bail`
trait Bailer {
    fn go(*self) -> #bail i32;
}
struct B {}
impl Bailer for B {
    fn go(*self) -> #bail i32 { bail()# }
}

fn body_dyn_bail(d: dyn Bailer) -> #bail i32 {
    let tok = LinToken { id: 3 };
    let _ = d.go();
    consume_lin(tok)
}

fn main() -> i32 {
    CONSUMED = 0;
    let r1 = body_helper_bail()# { bail(k) => { let _ = k; 10 } };
    let r2 = body_closure_bail(do_bail)# { bail(k) => { let _ = k; 20 } };
    var b = B {};
    let d: dyn Bailer = b.ref.dyn(Bailer);
    let r3 = body_dyn_bail(d)# { bail(k) => { let _ = k; 30 } };
    -- ALL THREE Linear tokens were created and NEVER consumed (`CONSUMED == 0`)!
    if r1 == 10 and r2 == 20 and r3 == 30 and CONSUMED == 0 { return 77; }
    42
}
```

## Expected vs Actual Output
- **Expected**: All 3 functions (`body_helper_bail`, `body_closure_bail`, `body_dyn_bail`) MUST fail `luna check` with `E7409` (`Linear` local `tok` must be consumed before calling a function/closure/`dyn` method that may abort via capturing effect `#bail`), consistent with direct `bail()#` which already emits `E7409`!
- **Actual (`luna-s1-wave17` @ `caae69a5`)**:
  - `luna check`: exit **`0`** (zero errors!)
  - `luna build --opt-level 0` & `--opt-level 2`: exit **`0`**
  - Native execution: **`O0 = 77 | O2 = 77`** (`r1 == 10`, `r2 == 20`, `r3 == 30`, **`CONSUMED == 0`** — all 3 `Linear` tokens silently leaked without ever being consumed!).

## Formal Verification (Z3)
`tmp/formals/deep-audit/round-84a05d05/w57/verify_w57_soundness.py`:
- `[0193] Z3 SAT (Linear leaked across indirect capturing effect): [callee_has_capturing_effect = True, handler_aborts = True, tok_live_at_call = True, is_direct_effect_req = False]`

## Root Cause Analysis
In `compiler/fcu_verify/src/affine_cleanup.rs`:
- `ExprView::EffectRequest` (`L2784-2789`) handles non-`DirectPassing` effect requests by calling BOTH `self.mark_live_drops_across_unwind(state)` AND `self.record_exit_cleanup_roots(state, expr)` (which checks for live unconsumed `Linear` locals and emits `E7409`).
- However, `ExprView::Call` (`L2208-2214`), `ExprView::CallSimple`, and `ExprView::DynCall` (`L2455-2600`) only call `self.mark_live_drops_across_unwind(state)` when the callee has `VerifyFlags::HAS_NON_DIRECT_EFFECT` (or an indirect/closure/`dyn` callee signature with a non-direct effect row), and **never call `record_exit_cleanup_roots` / check live `Linear` locals**!
- Note: Be careful NOT to reject live `Linear` locals across ordinary non-effectful `fn` calls that merely lack `NO_TRAP_OR_UNWIND` (trapping/panicking aborts the process and is not catchable in Flurry), NOR across `DirectPassing`-only effect calls (which cannot abort); reject live `Linear` locals specifically when the callee's effect row (or `callee_contract.flags.contains(VerifyFlags::HAS_NON_DIRECT_EFFECT)`) can perform a non-`DirectPassing` (capturing / abortable / resumable) effect!

## Recommended Fix
1. In `compiler/fcu_verify/src/affine_cleanup.rs`, for `ExprView::Call`, `ExprView::CallSimple`, and `ExprView::DynCall`: determine `call_has_capturing_effect`:
   - For direct calls: `callee_contract.is_some_and(|c| c.flags.contains(VerifyFlags::HAS_NON_DIRECT_EFFECT))` OR the callee's effect row contains any non-`DirectPassing` operation (including open/polymorphic effect row variables!).
   - For indirect calls (`fn(...) -> #E R` / closures) and `DynCall` (`dyn Trait` methods): inspect the callee's function type / trait method signature effect row for any non-`DirectPassing` operation (or open effect tail).
   - When `call_has_capturing_effect` is true, invoke `self.record_exit_cleanup_roots(state, expr)` (rejecting any live unconsumed `Linear` local with `E7409`, matching `ExprView::EffectRequest`)!
2. Add regression tests covering direct helper `do_bail()`, function pointer / closure `#bail`, `dyn Trait` `#bail`, plus positive controls: calling a pure/`DirectPassing`-only helper while holding a `Linear` local MUST still succeed!
