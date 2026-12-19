# Issue 0148: Callee Pointer Capture Not Propagated (`!NOCAPTURE` Dropped Across Calls) — Emits False LLVM `captures(none)` & `noalias`, Silently Miscompiling `std.sync.atomics.AtomicPtr` and `builtin.mem.ptr_addr` at `-O2` (`O0=42 | O2=10`)

- **Severity**: **Sev-0** (Silent `-O0` vs `-O2` miscompilation affecting real `std.sync.atomics.AtomicPtr` and any caller of `builtin.mem.ptr_addr` / `ptr_cast` / capturing callees)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` (reproduced on `sound/fixes@90d3e8f2` / `luna-s1-w7`, `--sysroot library-s1-w7`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:4874-4877, 5162-5164` (`is_ptr_escape` sets `param_captured` inside `ptr_addr`, but records no propagated capture/connect summary)
  - `compiler/fcu_verify/src/memory_effects.rs:7330-8025` (call-site handling of `CalleeOracle` summaries never checks `!callee.param_contracts[k].ptr_attrs.contains(PointerParamAttrs::NOCAPTURE)` to propagate `self.param_captured[caller_src] = true`)
  - `compiler/fcu_verify/src/memory_effects.rs:9968-10021` (`finalize_param_contracts` certifies `PointerParamAttrs::NOCAPTURE` and `PointerParamAttrs::NOALIAS` solely from local `self.param_captured` and `self.output.memory_effect`)
  - Indirectly impacts `library/std/sync/atomics/atomic_ptr.fl` (`AtomicPtr.new`, `AtomicPtr.store`, `AtomicPtr.swap`, `AtomicPtr.compare_exchange`, etc.) and `library/builtin/mem/raw.fl:136-142` (`ptr_addr`)

---

## Authoritative Semantics & Backend Contract

- **`docs/resource-management/index.md` / LLVM LangRef (`captures(none)` / `nocapture`)**:
  - LLVM's `captures(none)` (formerly `nocapture`) parameter attribute promises that the callee does **not** make any copy of the pointer (or any integer/bit pattern derived from its address via `ptrtoint`) that outlives the call or can be observed outside the call (including via return values, global/static storage, or other pointer parameters).
  - Converting a pointer to an integer (`builtin.mem.ptr_addr` -> LLVM `ptrtoint`) **captures** the pointer's address/provenance under LLVM's memory model.
  - Under `captures(none)`, LLVM's `BasicAA` / `CaptureTracking` / `GVN` / `DSE` at `-O2` is legally permitted to assume that a local stack variable whose address was only passed to `captures(none)` parameters cannot be aliased by subsequent loads/stores through globals or other pointers, and may constant-fold reads or eliminate stores.
- **Compiler soundness rule (`fcu_verify` -> `fcu_iir` -> LLVM)**:
  - `fcu_verify` may only certify `PointerParamAttrs::NOCAPTURE` for caller parameter `p` if **every** callee to which `p` (or any pointer/view derived from `p`) is passed at argument position `k` also certifies `PointerParamAttrs::NOCAPTURE` on parameter `k` (or is conservatively proven non-capturing).

---

## Minimal Self-Contained Repros

### Repro A: Real Stdlib `std.sync.atomics.AtomicPtr` (`O0=42 | O2=10`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w33_noalias/nc3d_atomic_ptr_o0_vs_o2_boom.fl`:

```flurry
use std.sync.atomics.{AtomicPtr, AtomicOrdering};

^attrs.compilation.inline_never
fn stash_ap(p: *i32, ap: *AtomicPtr<i32>) {
    unsafe { ap.store(p, AtomicOrdering.seq_cst); }
}

^attrs.compilation.inline_never
fn mutate_ap(ap: *AtomicPtr<i32>) {
    let q = unsafe { ap.load(AtomicOrdering.seq_cst) };
    q.* = 42;
}

^attrs.compilation.inline_never
fn work() -> i32 {
    var dummy: i32 = 0;
    var x: i32 = 1;
    var ap = unsafe { AtomicPtr<i32>.new(dummy.ref) };
    stash_ap(x.ref, ap.ref);
    x = 10;
    mutate_ap(ap.ref);
    x
}

fn main() -> i32 { work() }
```

### Repro B: Storing `builtin.mem.ptr_addr(p)` into a Static `AtomicU64` (`O0=42 | O2=10`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w33_deep/d1_boom_nocapture_o0_vs_o2.fl`:

```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};
static SAVED: AtomicU64 = static_atomic_u64(0u64);

^attrs.compilation.inline_never
fn stash(p: *i32) -> i32 {
    SAVED.store(unsafe { builtin.mem.ptr_addr(p).as(u64) }, AtomicOrdering.seq_cst);
    1
}

^attrs.compilation.inline_never
fn mutate_stashed() {
    let addr = SAVED.load(AtomicOrdering.seq_cst).as(usize);
    if addr != 0usize {
        unsafe { builtin.mem.raw_write(addr, 42); }
    }
}

^attrs.compilation.inline_never
fn work() -> i32 {
    var x: i32 = 10;
    let _ = stash(x.ref);
    mutate_stashed();
    x
}

fn main() -> i32 { work() }
```

### Repro C: Returning `builtin.mem.ptr_addr(p)` — Emits BOTH `noalias` AND `captures(none)` (`O0=42 | O2=10`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w33_deep/d1_boom_hide_o0_vs_o2.fl`:

```flurry
^attrs.compilation.inline_never
fn hide(p: *i32) -> usize {
    unsafe { builtin.mem.ptr_addr(p) }
}

^attrs.compilation.inline_never
fn clobber_addr(a: usize) {
    unsafe { builtin.mem.raw_write(a, 42); }
}

^attrs.compilation.inline_never
fn work() -> i32 {
    var x: i32 = 10;
    let a = hide(x.ref);
    clobber_addr(a);
    x
}

fn main() -> i32 { work() }
```

---

## Expected vs Actual Output

### Expected
- All three programs MUST return **`42`** at both `--opt-level 0` and `--opt-level 2`.
- None of `AtomicPtr.new`, `AtomicPtr.store`, `stash_ap`, `stash`, or `hide` may be emitted with LLVM `captures(none)` on the pointer parameter whose address is extracted via `ptr_addr`.

### Actual (on `luna-s1-w7` / `sound/fixes@90d3e8f2`)

1. **Differential `-O0` vs `-O2` execution**:
```text
nc3d_atomic_ptr_o0_vs_o2_boom.fl: O0=42 | O2=10   <-- SILENT MISCOMPILATION!
d1_boom_nocapture_o0_vs_o2.fl:    O0=42 | O2=10   <-- SILENT MISCOMPILATION!
d1_boom_hide_o0_vs_o2.fl:         O0=42 | O2=10   <-- SILENT MISCOMPILATION!
```

2. **Emitted LLVM IR (`luna dump --emit llvm --opt-level 0`)**:
```llvm
; ptr_addr itself correctly omits captures(none):
define fastcc i64 @_FL3FP7_builtinM3_memM3_rawN8_ptr_addrG1_ti32_...(ptr noalias %0) #4

; EVERY CALLER OF ptr_addr FALSELY EMITS captures(none) (and hide also emits noalias!):
define fastcc { { i64 }, {} } @_FL3MP3_stdM4_syncM7_atomicsI9_AtomicPtrN3_newG1_ti32_...(ptr captures(none) %0) #0
define fastcc void @_FL3MP3_stdM4_syncM7_atomicsI9_AtomicPtrN5_storeG1_ti32_...(ptr captures(none) %0, ptr captures(none) %1, i8 %2) #0
define fastcc void @_FL3FP29_nc3d_atomic_ptr_o0_vs_o2_boomN8_stash_apG0_...(ptr captures(none) %0, ptr captures(none) %1) #1
define fastcc i64 @_FL3FP21_d1_boom_hide_o0_vs_o2N4_hideG0_...(ptr noalias captures(none) %0) #0
```

At `--opt-level 2`, LLVM sees `stash_ap(ptr captures(none) %x, ...)` / `hide(ptr noalias captures(none) %x)`, proves `%x` never escapes the frame of `work()`, proves `mutate_ap` / `clobber_addr` cannot alias `%x`, and folds `work()` to `ret i32 10` while `-O0` reloads `42`.

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w33/verify_w33_soundness.py`:
- **SAT (unsound)**: `uses_ptr_addr = True`, `llvm_ptr_captured = True`, `emits_nocapture = True` => `o0_val = 42 != o2_val = 10`.
- **UNSAT (soundness restored)**: enforcing `callee_captures(k) => caller_param_captured(src)` and `NOCAPTURE => !param_captured` makes `llvm_ptr_captured && emits_nocapture` unsatisfiable.

---

## Root Cause Analysis

1. `library/builtin/mem/raw.fl:136-142` wraps the `ptr_addr` intrinsic in a public function with `outcomes empty_effect()`:
   ```flurry
   pub unsafe fn ptr_addr(ptr: *T) -> usize
   where
       T,
       outcomes empty_effect(),
   {
       target.Memory.ptr_addr'intrinsic(ptr).as(usize)
   }
   ```
2. Inside `ptr_addr`'s own verification (`compiler/fcu_verify/src/memory_effects.rs:4874-4877, 5162-5164`), `is_ptr_escape` matches `"ptr_addr"` and calls `mark_inputs_captured(&mut self.param_captured)`. Thus `ptr_addr`'s own `ParamContractEntry` correctly **omits** `PointerParamAttrs::NOCAPTURE`.
3. **The Missing Inter-Procedural Propagation**: When verifying ANY caller of `ptr_addr` (or ANY other function whose parameter `k` lacks `PointerParamAttrs::NOCAPTURE`, e.g., `AtomicPtr.store`, `ptr_cast`, `raw_ptr`, `borrow_str`, or any recursive/opaque/extern callee), `compiler/fcu_verify/src/memory_effects.rs:7330-8025` only sets `self.param_captured[caller_src] = true` when the callee emits an explicit `FootprintKind::Connect` entry in its footprint!
   - It **never** inspects `callee_summary.param_contracts[k].ptr_attrs.contains(PointerParamAttrs::NOCAPTURE)` (nor handles missing/unavailable `param_contracts` conservatively).
   - Because `ptr_addr` declares `outcomes empty_effect()` and has no `FootprintKind::Connect` entry, `AtomicPtr.new`, `AtomicPtr.store`, `stash_ap`, `stash`, and `hide` all see `self.param_captured[i] == false` at `finalize_param_contracts` (`memory_effects.rs:9989-9997`) and emit LLVM `captures(none)`!
4. Note that `is_known_pure_value_op` (`memory_effects.rs:4884`) also includes `"ptr_addr"`, so `hide` keeps `MemoryEffect::None` and additionally certifies `PointerParamAttrs::NOALIAS` alongside `NOCAPTURE`.

---

## Recommended Fix

1. **General inter-procedural `NOCAPTURE` propagation in `compiler/fcu_verify/src/memory_effects.rs`**:
   - At every call site (`apply_callee_summary` / direct call handling), for every argument `arg_idx` whose `arg_deps` trace back to a caller `ResourceOrigin::Param(caller_src)` (whether directly or via derived pointers/views/aggregates):
     - Query the callee's `param_contracts.get(callee_param_idx)`.
     - Unless the callee's summary **positively certifies** `PointerParamAttrs::NOCAPTURE` for that parameter (and the call is not dynamic/unknown/unverified/extern/cyclic), mark `self.param_captured[caller_src] = true`!
   - For cyclic SCCs (mutual recursion), iterate `param_captured` / `NOCAPTURE` to a conservative fixed point (or conservatively default to captured on cycle/back-edge).
2. **Audit `is_ptr_escape` (`memory_effects.rs:4874-4877`)**:
   - Ensure every intrinsic that converts a pointer to an integer/raw bits/aliased pointer or returns a pointer derived from an input (including `ptr_addr`, `ptr_cast`, `raw_ptr`, `borrow_str`, `enum_variant_field_ptr`, `field_ptr`, `tuple_elem_ptr`, `ptr_offset`/`ptr_byte_add`, `bitcast`/transmute, inline asm) marks `param_captured` (or propagates capture to return/destination deps) so no caller can falsely receive `captures(none)`.
3. **Regression tests**:
   - Add `-O0` vs `-O2` execution tests covering Repro A (`std.sync.atomics.AtomicPtr`), Repro B (`ptr_addr` -> `AtomicU64`), Repro C (`hide` returning `ptr_addr`), and an LLVM IR assertion verifying `AtomicPtr.new`, `AtomicPtr.store`, `stash_ap`, `stash`, and `hide` do **not** emit `captures(none)` on their captured pointer parameters.
