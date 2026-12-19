# Issue 0162: Unsound LLVM `ptr readonly` and `ptr writeonly` Parameter Certification on Captured, Dynamic-Call (`fn`/`%c fn`/`dyn Trait`), and Effect-Passed Pointers Causes Live `-O2` Miscompilations

- **Severity**: **Sev-0 (Silent `-O2` Miscompilation — Dead-Store Elimination & Stale-Load Folding)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `sound/fixes@77e1eeba` / `luna-s1-wave12` with `--sysroot library-s1-wave12`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs`:
    - `finalize_param_contracts` (`L10257–10308`, specifically `L10275–10286`)
    - `ExprView::DynCall` (`L4761–4875`)
    - `ExprView::EffectRequest` (`L5391–5510`)
    - `eval_call` indirect/closure call branch (`L7110–7187`)
- **Authoritative Spec Citations**:
  - `docs/compilation/fcu-architecture/04-downstream-no-package.md` (§3.2.2 Certified LLVM attribute propagation from `FnVerificationSummary` / `PointerParamAttrs`)
  - LLVM Language Reference Manual (`readonly` / `writeonly` parameter attributes):
    - `readonly` on pointer parameter `%p` promises the function never writes through `%p` (nor through any alias derived from `%p` during the call).
    - `writeonly` on pointer parameter `%p` promises the function never reads through `%p` (nor through any alias derived from `%p` during the call), permitting LLVM Dead Store Elimination (DSE) to delete caller writes to `*p` before the call.

---

## Summary

`finalize_param_contracts` (`compiler/fcu_verify/src/memory_effects.rs:10275–10286`) emits LLVM `readonly` and `writeonly` parameter attributes solely from `self.param_read[i]` and `self.param_written[i]`:

```rust
let rd = self.param_read.get(i).copied().unwrap_or(false);
let wr = self.param_written.get(i).copied().unwrap_or(false);
let cap = self.param_captured.get(i).copied().unwrap_or(false);
if rd && !wr {
    attrs |= PointerParamAttrs::READONLY;
} else if wr && !rd {
    attrs |= PointerParamAttrs::WRITEONLY;
}
if !cap && !self.output.has_dynamic_call {
    attrs |= PointerParamAttrs::NOCAPTURE;
}
```

Unlike `NOCAPTURE`, **`READONLY` and `WRITEONLY` fail to guard against captured pointers (`cap`), dynamic calls (`fn` pointers, `%c fn` closures, `dyn Trait` methods), and effect requests (`EffectRequest`)**:

1. **Indirect `fn` pointer / `%c fn` closure / `dyn Trait` calls (`eval_call` `L7110–7187`, `DynCall` `L4761–4875`)**:
   - Previous fixes (`0128`, `0153`) conservatively marked `param_written[i] = true` (via `FootprintKind::Write`) for impure dynamic calls, which prevented false `readonly` on impure calls, **but never marked `param_read[i] = true`!**
   - Consequently, any function that passes `p: *T` to an indirect `fn(*T)`, closure `%c fn(*T)`, or `dyn Trait` method (which **reads `p.*`**) and subsequently writes `p.* = ...` has `rd == false && wr == true` -> **falsely certifies LLVM `ptr writeonly %p`**!
   - At `--opt-level 2`, LLVM DSE **deletes the caller's store into `x` before the call**, so the callback reads **uninitialized stack garbage** (`O0=42 | O2=107`, 100% safe code, zero `unsafe`!).
   - Additionally, `pure` `DynCall` (`L4764`) omits `param_read[i] = true`, allowing the same false `writeonly` when followed by a write to `p`.
2. **Captured pointers (`cap == true`, `L10278–10283`)**:
   - Even when `param_captured[i]` is already `true` (e.g., `p` escaped into a global/atomic/callee), `finalize_param_contracts` STILL emits `ptr readonly` if `rd && !wr` and `ptr writeonly` if `wr && !rd`!
   - When a helper subsequently writes through the captured pointer, LLVM `-O2` trusts `ptr readonly %0` and folds the caller's post-call read to the **stale pre-call value** (`O0=42 | O2=10`)!
   - When a helper reads through the captured pointer before `p.* = 99`, LLVM `-O2` trusts `ptr writeonly %0` and DSEs the caller's store (`O0=42 | O2=217`)!
3. **Effect requests (`ExprView::EffectRequest`, `L5391–5510`)**:
   - Passing `p: *T` to an effect request `mutate(p)#` or `inspect(p)#` sets `param_captured[i] = true`, **but sets neither `param_read[i]` nor `param_written[i]`!**
   - Thus 100% safe effectful functions `eff_ro(p)` (`let b = p.*; mutate(p)#; b`) emit **`ptr readonly %0`** (despite the handler writing `p.* = 42`!) and `eff_wo(p)` (`let r = inspect(p)#; p.* = 99; r`) emit **`ptr writeonly %0`** (despite the handler reading `p.*`!).

---

## Minimal Self-Contained Repros (All Verified on `luna-s1-wave12` / `77e1eeba`)

### Repro 1 — 100% Safe `fn(*i32) -> i32` False `ptr writeonly` -> Live `-O2` DSE Garbage (`O0=42 | O2=107`)
File: `tmp/formals/deep-audit/round-84a05d05/w39/o2e_writeonly_live_o2_miscompile.fl`

```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static SINK: AtomicU64 = static_atomic_u64(0u64);
static DEPTH: AtomicU64 = static_atomic_u64(0u64);

fn do_read(p: *i32) -> i32 {
    p.*
}

fn call_wo(p: *i32, f: fn(*i32) -> i32, depth: i32) -> i32 {
    if depth > 0 {
        let _ = SINK.fetch_add(1u64, AtomicOrdering.seq_cst);
        let r1 = call_wo(p, f, depth - 1);
        let _ = SINK.fetch_add(2u64, AtomicOrdering.seq_cst);
        return r1 + call_wo(p, f, depth - 1);
    }
    let r = f(p);
    p.* = 99;
    r
}

fn main() -> i32 {
    var x: i32 = 10;
    let d = DEPTH.load(AtomicOrdering.seq_cst).as(i32);
    x = 42;
    call_wo(x.ref, do_read, d)
}
```

**Observed LLVM IR (`luna-s1-wave12 dump --emit llvm`)**:
```llvm
define fastcc i32 @_FL3FP32_o2e_writeonly_live_o2_miscompileN7_call_woG0_Hmthhzn6ivornmlrfsbq23ouxqydfquq2(ptr writeonly %0, ptr %1, i32 %2) #0 {
```
**Observed Execution**:
- `--opt-level 0`: exit code **`42`** (expected)
- `--opt-level 2`: exit code **`107`** (**MISCOMPILED** — LLVM DSE deleted `x = 42` and passed uninitialized stack memory!)

### Repro 2 — Captured Pointer False `ptr readonly` -> Live `-O2` Stale-Load Folding (`O0=42 | O2=10`)
File: `tmp/formals/deep-audit/round-84a05d05/w39/o3a_captured_readonly_o2.fl`

```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static SAVED_ADDR: AtomicU64 = static_atomic_u64(0u64);
static SINK: AtomicU64 = static_atomic_u64(0u64);
static DEPTH: AtomicU64 = static_atomic_u64(0u64);

fn write_saved() {
    let addr = SAVED_ADDR.load(AtomicOrdering.seq_cst).as(usize);
    if addr != 0usize {
        let q = unsafe { builtin.mem.raw_ptr(i32, addr) };
        q.* = 42;
    }
}

fn stash_and_read(p: *i32, depth: i32) -> i32 {
    if depth > 0 {
        let _ = SINK.fetch_add(1u64, AtomicOrdering.seq_cst);
        let r1 = stash_and_read(p, depth - 1);
        return r1 + stash_and_read(p, depth - 1);
    }
    let before = p.*;
    let addr = unsafe { builtin.mem.ptr_addr(p) }.as(u64);
    SAVED_ADDR.store(addr, AtomicOrdering.seq_cst);
    write_saved();
    before
}

fn main() -> i32 {
    var x: i32 = 10;
    let d = DEPTH.load(AtomicOrdering.seq_cst).as(i32);
    let _ = stash_and_read(x.ref, d);
    x
}
```

**Observed LLVM IR**:
```llvm
define fastcc i32 @_FL3FP24_o3a_captured_readonly_o2N14_stash_and_readG0_Hssttbwv5dlz5eauuxmsieqehxjx46unh(ptr readonly %0, i32 %1) #0 {
```
**Observed Execution**:
- `--opt-level 0`: exit code **`42`** (expected)
- `--opt-level 2`: exit code **`10`** (**MISCOMPILED** — LLVM folded `x` to pre-call `10` because `ptr readonly %0` promised `stash_and_read` cannot write through `%0`!)

### Repro 3 — Captured Pointer False `ptr writeonly` -> Live `-O2` DSE Garbage (`O0=42 | O2=217`)
File: `tmp/formals/deep-audit/round-84a05d05/w39/o3b_captured_writeonly_o2.fl`

- `stash_and_write(p: *i32, depth: i32)` captures `p`, calls `read_saved()` (reading `*p == 42`), then writes `p.* = 99`.
- **Observed LLVM IR**: `define fastcc i32 @...stash_and_write...(ptr writeonly %0, i32 %1) #0`
- **Observed Execution**: `--opt-level 0`: **`42`** | `--opt-level 2`: **`217`** (**MISCOMPILED**!)

### Repro 4 — 100% Safe `%c fn` Closure, `dyn Trait`, and `EffectRequest` False LLVM Attributes
- `o2f2_writeonly_closure_o2.fl`: `call_wo_clo(p: *i32, f: %c fn(*i32) -> i32, depth: i32)` emits **`ptr writeonly %0`** despite `f(p)` reading `p.*`.
- `o2g2_writeonly_dyn_o2.fl`: `call_wo_dyn(p: *i32, r: dyn Reader, depth: i32)` emits **`ptr writeonly %0`** despite `r.read_it(p)` reading `p.*`.
- `o3c2_effect_readonly_o2.fl` / `o3c3_effect_readonly_live_o2.fl`: `eff_ro(p: *i32, depth: i32) -> #mutate i32` emits **`ptr readonly %0`** despite `mutate(p)#` writing `p.* = 42`.
- `o3d2_effect_writeonly_o2.fl` / `o3c3_effect_readonly_live_o2.fl`: `eff_wo(p: *i32, depth: i32) -> #inspect i32` emits **`ptr writeonly %0`** despite `inspect(p)#` reading `p.*`.

---

## Z3 Formal Proof

Verified by `tmp/formals/deep-audit/round-84a05d05/w39/verify_w39_soundness.py`:
- **`[0162-RO]` SAT counterexample**: `direct_read=True, direct_write=False, effect_takes_p=True, callee_may_write_p=True` -> current rule certifies `READONLY` while `actual_write` is possible.
- **`[0162-WO]` SAT counterexample**: `direct_read=False, dyn_call_takes_p=True, callee_may_read_p=True` -> current rule certifies `WRITEONLY` while `actual_read` is possible.
- **`[0162-FIX]` UNSAT**: Requiring `!captured && !dyn_call_takes_p && !effect_takes_p` (equivalently marking both `param_read` and `param_written` on capture, indirect/closure/`dyn Trait` calls, and effect requests) eliminates all false `readonly`/`writeonly` certifications.

---

## Recommended Fix

In `compiler/fcu_verify/src/memory_effects.rs`:
1. **In `finalize_param_contracts` (`L10275–10286`)**:
   - Never certify `PointerParamAttrs::READONLY` or `PointerParamAttrs::WRITEONLY` if `cap` (`self.param_captured[i]`) is `true`! (Once a pointer parameter escapes/is captured into a global, callee, or effect handler, subsequent opaque calls or effects can read or write through the escaped address.)
   - Also check whether any impure dynamic call or effect can reach a captured/aliased pointer: gate `READONLY` on `!wr && !cap && !self.output.has_dynamic_call && self.output.observed_effects.is_empty()` (or track exact per-param propagation below, **plus** always gate on `!cap`!).
2. **At every opaque call / effect site (`eval_call` indirect branch, `ExprView::DynCall` both pure and impure, `ExprView::EffectRequest`)**:
   - Whenever a pointer parameter `p_slot` (or any dep rooted at `ResourceOrigin::Param(p_slot)`) is passed to an indirect `fn` call, closure call, `DynCall`, or `EffectRequest`:
     - Mark `self.param_read[p_slot] = true` (even for `pure` `DynCall` / `pure` indirect calls — pure callees STILL READ through pointer arguments!).
     - For impure indirect/closure/`DynCall` and non-pure `EffectRequest`, ALSO mark `self.param_written[p_slot] = true` and `self.param_captured[p_slot] = true`.
3. Add unit tests in `fcu_verify` verifying `PointerParamAttrs` omits `READONLY`/`WRITEONLY` on all 7 patterns above, plus E2E `-O0` vs `-O2` tests in `compiler/luna/tests/`.
