# Issue 0120: Trait Specialization Soundness Failures — Caller Inherits Blanket `memory(none)`/`willreturn` (O2 Deletes Atomic Writes & `@llvm.trap()`), Pointer-Receiver Blanket Stealing, and Premature Assoc-Type Reduction

- **Severity**: Sev-0 (O0-vs-O2 Miscompilation Deleting Global Writes & Abort Traps + Wrong Trait Dispatch + Generic Type-Check Unsoundness)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `885c261d`, `90f3d7b6`, `daff2c95`. Originally: Open (reproduced on `sound/fixes@24530a89` / `luna-s1-w34`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs` + `compiler/fcu_iir/src/lower.rs:509` + `compiler/fcu_iir/src/llvm_emit.rs:3482-3498` (unspecialized generic verification summary computed from blanket impl stamped onto caller `IirUnit.behavior`, causing LLVM `-O2` to delete side effects and `@llvm.trap()` in specialized impls!)
  - `compiler/fcu_elab/src/exprs.rs:11334-11424` (`x.as(Trait).method()` runs `select_impl_driving` on `*T` before auto-deref without the blanket-stealing guard present at `exprs.rs:27316-27324`)
  - `compiler/fcu_elab/src/sigs.rs` / `fcu_tyres` (prematurely reduces `T.as(Id).Out` to `T` via an overridable blanket impl during generic elaboration)

## Authoritative `docs/` Citation

- [`docs/traits/implementation-resolution.md`](../docs/traits/implementation-resolution.md#L5-L9):
  > 当多个 implementation 同时适用于一个查询时，语言需要一种确定性的选择规则。Flurry 采用结构精度作为选择依据：实现头中暴露的类型结构越具体，优先级越高。
  > 先找到一个能够工作的实现，也不意味着编译器可以忽略尚未排除的更精确实现。
- [`docs/traits/implementation-resolution.md`](../docs/traits/implementation-resolution.md#L63-L65):
  > 对同一主体和完整接口实例，选择适用候选中结构精度最高者。… **比当前适用者更精确的候选仍未决时，不能提交当前候选。**
- [`docs/resource-management/runtime-purity.md`](../docs/resource-management/runtime-purity.md): LLVM `memory(none)` / `willreturn` / `nosync` attributes are only sound when EVERY reachable dynamic/monomorphized callee satisfies those properties.

## Minimal Self-Contained Repros

### Repro A1 (Sev-0 O0-vs-O2 Miscompilation) — LLVM `-O2` Completely Deletes Atomic Write in Specialized Impl (`spec9_specialized_write_deleted_o2.fl`)

```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};
static COUNTER: AtomicU64 = static_atomic_u64(0u64);

trait Act {
    fn run() -> i32;
}
impl Act for T where T {
    fn run() -> i32 { 1 }
}
impl Act for u64 {
    fn run() -> i32 {
        let _ = COUNTER.fetch_add(41u64, AtomicOrdering.relaxed);
        1
    }
}

fn call_act() -> i32 where T {
    T.as(Act).run()
}

fn wrapper() -> i32 {
    let _ = call_act<u64>();
    1
}

pub fn main() -> i32 {
    let a = wrapper();
    let c = COUNTER.load(AtomicOrdering.relaxed).as(i32);
    a + c
}
```

### Repro A2 (Sev-0 O0-vs-O2 Miscompilation) — LLVM `-O2` Deletes `runtime_abort()` (`@llvm.trap()`) in Specialized Impl (`spec7_zero_unsafe_transmute_sigsegv.fl`)

```flurry
trait Bad {
    assoc Out: Type;
    fn make(x: usize) -> Self.as(Bad).Out;
}
impl Bad for T where T {
    assoc Out: Type = usize;
    fn make(x: usize) -> usize { x }
}
impl Bad for u64 {
    assoc Out: Type = *i32;
    fn make(x: usize) -> *i32 {
        let _ = x;
        builtin.control.runtime_abort()
    }
}
fn call_gen(x: usize) -> T.as(Bad).Out where T {
    T.as(Bad).make(x)
}
pub fn main() -> i32 {
    let p: *i32 = call_gen<u64>(0x1000usize);
    p.*
}
```

### Repro B — Generic `x.as(Pick).val()` on `x: *T` Dispatches to Blanket `impl Pick for *i32` Instead of Specialized `impl Pick for i32` (`spec6_generic_calls_blanket_not_specialized.fl`)

```flurry
trait Pick { fn val(*self) -> i32; }
impl Pick for T where T { fn val(*self) -> i32 { 10 } }
impl Pick for i32 { fn val(*self) -> i32 { 20 } }

fn call_gen(x: *T) -> i32 where T {
    x.as(Pick).val()
}

pub fn main() -> i32 {
    var n: i32 = 5;
    let direct = n.as(Pick).val();
    let via_gen = call_gen(n.ref);
    direct * 100 + via_gen
}
```

### Repro C — Premature Associated-Type Reduction Against Overridable Blanket Impl (`spec3_safe_generic_assoc_confusion.fl`)

```flurry
trait Id {
    assoc Out: Type;
    fn into_out(self) -> Self.as(Id).Out;
}
impl Id for T where T {
    assoc Out: Type = T;
    fn into_out(self) -> T { self }
}
impl Id for usize {
    assoc Out: Type = *i32;
    fn into_out(self) -> *i32 {
        builtin.control.runtime_abort()
    }
}
fn generic_cast(x: T) -> T.as(Id).Out where T {
    x
}
pub fn main() -> i32 {
    let p: *i32 = generic_cast<usize>(0x1000usize);
    p.*
}
```

## Expected vs Actual Output

Commands executed with `tmp/formals/deep-audit/luna-current` (`sound/fixes@24530a89`, `--sysroot tmp/formals/deep-audit/library-s1-w34`):

1. **Repro A1 (`spec9_specialized_write_deleted_o2.fl`)**:
   - Expected: `O0=42`, `O2=42` (`COUNTER` incremented by 41, `1 + 41 = 42`).
   - Actual:
     - **`O0=42`**
     - **`O2=1`** (LLVM `-O2` deletes the entire call to `wrapper()` / `COUNTER.fetch_add(41)`!)
   - Evidence from `luna dump --emit llvm`:
     ```llvm
     define fastcc i32 @_FL3FP34_spec9_...N7_wrapperG0_...() #1 {
       %call = call fastcc i32 @_FL3FP34_spec9_...N8_call_actG1_tu64_...()
       ret i32 1
     }
     attributes #1 = { nofree nosync nounwind willreturn memory(none) ... }
     ```
     `call_act<u64>()` has `#0 = { nounwind }` (performs `Atomic.fetch_add` on global `COUNTER`), yet its caller `wrapper()` is stamped with `#1 = { nofree nosync nounwind willreturn memory(none) }`!

2. **Repro A2 (`spec7_zero_unsafe_transmute_sigsegv.fl`)**:
   - Expected: Traps via `builtin.control.runtime_abort()` (`SIGILL`, exit `132`) at both `-O0` and `-O2`.
   - Actual:
     - **`O0=132` (`Illegal instruction`)**
     - **`O2=232`** (LLVM `-O2` deletes `@llvm.trap()` as UB because `main()` inherited `willreturn memory(read)` from the blanket impl's summary!)

3. **Repro B (`spec6_generic_calls_blanket_not_specialized.fl`)**:
   - Expected: `direct == 20`, `via_gen == 20`, exit `(2020 & 0xff) = 228` (note: by-value `fn call_gen(x: T)` in `spec10_by_value_dispatch.fl` returns `20`).
   - Actual: `direct == 20`, **`via_gen == 10`**, exit **`218`** (`2010 & 0xff`) at both `-O0` and `-O2`.
   - Evidence from `luna dump --emit llvm`:
     ```llvm
     define fastcc i32 @_FL3FP43_spec6_...N8_call_genG1_ti32_...(ptr noalias captures(none) %0) #0 {
       %call = call fastcc i32 @_FL3MP43_spec6_...I4_implN3_valG1_tpi32_...(ptr %local_0)
       ret i32 %call
     }
     ```
     `call_gen<i32>` calls `impl Pick for *i32` (`G1_tpi32`, returning `10`) instead of auto-deref `impl Pick for i32` (`20`)!

4. **Repro C (`spec3_safe_generic_assoc_confusion.fl`)**:
   - Expected: `luna check` MUST reject `fn generic_cast(x: T) -> T.as(Id).Out { x }` with a type mismatch error because `impl Id for T` is overridable by more specific impls (`impl Id for usize { assoc Out = *i32 }`), so `T == T.as(Id).Out` does NOT hold universally.
   - Actual:
     - **`luna check` exits 0 (FALSE ACCEPT!)**
     - **`luna build` crashes during monomorphization**:
       `luna: error: failed to specialize 'spec3_safe_generic_assoc_confusion.generic_cast' with 1 type arg(s): Failed(DiagId(0)) (type mismatch: expected '*i32', found 'usize')`

## Formal Z3 Proof

Verified via `python3 tmp/formals/deep-audit/round-84a05d05/verify_w20_soundness.py`:
- `[PASS 5]` Unsound LLVM attribute inheritance proven: `caller_mem_none ∧ callee_writes_global` and `caller_willreturn ∧ callee_traps` are SAT under blanket summary propagation.
- `[PASS 6]` Pointer-receiver blanket stealing divergence proven: `direct(20) != generic(*T)(10)`.
- `[PASS 7]` Associated-type non-equality counterexample: `Out(usize) = *i32 != usize`, refuting `∀ T. T == Out(T)`.

## Root Cause Analysis

1. **Defect A (Specialization breaks interprocedural `FnVerificationSummary` soundness)**:
   - `fcu_verify` summarizes unspecialized generic functions (`call_act<T>`) using the blanket impl (`impl Act for T` → `memory(none) willreturn nofree nosync`).
   - When `wrapper()` (which calls `call_act<u64>()`) is summarized by `fcu_verify`, it merges `call_act`'s unspecialized blanket summary (`memory(none) willreturn`) into `wrapper`'s `FnVerificationSummary`.
   - Later, `fcu_iir/src/lower.rs:509` (`let behavior = BehaviorAttributes::from_summary(summary);`) copies `wrapper`'s stale pre-specialization summary onto `wrapper`'s `IirUnit.behavior`, and `llvm_emit.rs:3482-3498` emits `nofree nosync nounwind willreturn memory(none)` on `wrapper()` — even though its monomorphized callee `call_act<u64>()` has `#0` (writes global atomic / traps).
   - **Fundamental rule**: A function calling ANY trait method or generic callee whose impl can be overridden by a more specific specialization CANNOT inherit `memory(none)` / `readonly` / `nosync` / `nofree` / `willreturn` / `no_trap` from a blanket/generic summary; behavior attributes must either be conservatively cleared whenever a call crosses a specializable trait boundary OR recomputed bottom-up over the concrete monomorphized IIR call graph!

2. **Defect B (`x.as(Trait).method()` missing blanket-stealing guard)**:
   - In `compiler/fcu_elab/src/exprs.rs:11334-11424`, explicit `x.as(Trait).method()` runs `select_impl_driving` on `search_ty = *T` before dereferencing to `T`.
   - Unlike ordinary method lookup at `compiler/fcu_elab/src/exprs.rs:27316-27324`, this loop does NOT skip unconstrained blanket impls (`hdr.subject == Bound(0)`) when `search_ty` is a pointer (`*T`) so that auto-deref can inspect `T` first. Thus `impl Pick for U` (`U = *T`) steals `*T`, permanently locking `call_gen(x: *T)` to `impl Pick for *i32`.

3. **Defect C (Premature associated-type normalization under open specialization)**:
   - When evaluating `T.as(Id).Out` with rigid `T`, the type checker commits to the blanket `impl Id for T` and reduces `T.as(Id).Out` to `T` even though more specific impls (`impl Id for usize`) exist / remain pending — violating `docs/traits/implementation-resolution.md:65` (*"比当前适用者更精确的候选仍未决时，不能提交当前候选"*).

## Recommended Fix

1. **For Defect A (`fcu_verify` + `fcu_iir`)**:
   - In `fcu_verify`, treat calls to any trait method or generic callee that may dispatch to a specialization (any non-final/overridable impl or `TraitMethod`) as conservatively opaque (may write memory, may sync, may trap, may diverge) for unspecialized summaries; AND/OR propagate concrete `IirUnit.behavior` bottom-up across the monomorphized IIR call graph before `attach_certified_fn_attrs` (`llvm_emit.rs:3466`) emits LLVM `memory(...)`/`willreturn`/`nosync`/`nofree` attributes!
2. **For Defect B (`fcu_elab/src/exprs.rs:11334-11424`)**:
   - Apply the same pointer auto-deref / blanket-stealing guard as `exprs.rs:27316-27324` (and defer to `ExprView::TraitMethod` whenever a more specific impl could apply after monomorphization).
3. **For Defect C (`fcu_elab` / `fcu_tyres`)**:
   - Never normalize an associated type `T.as(Tr).Assoc` using a blanket or less-specific impl when `T` is still rigid/symbolic and more specific impls are not ruled out (keep `TermKey::AssociatedType` unreduced during generic checking until monomorphization, or reject `x: T` as `T.as(Id).Out` unless proved via a `where` equality bound).
