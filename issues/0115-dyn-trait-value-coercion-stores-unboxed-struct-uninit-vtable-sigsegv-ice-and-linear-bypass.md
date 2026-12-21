# Issue 0115: Value-to-`dyn Trait` Coercion (`val.as(dyn Speak)`) Stores Raw Unboxed Struct Into `{ ptr, ptr }` Slot (Uninit Vtable `SIGSEGV -11` at O0 / `0` at O2), Breaks Generic `%c dyn Trait` Calls (LLVM ICE), and Bypasses `Linear`

- **Severity**: Sev-0 (Catastrophic memory corruption / uninitialized vtable pointer dereference `SIGSEGV -11` at `-O0` vs `0` at `-O2` on valid safe `dyn Trait` code, LLVM pre-opt verifier ICE on `%c dyn Trait` function arguments, and `Linear` bypass on `MustClose.as(dyn Speak)`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open on `dev@84a05d05` and verified open on `luna-s1-w34` (`sound/fixes@24530a89`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs` (`.as(dyn Trait)` elaboration emits concrete struct value without boxing/fat-pointer construction and omits `Linear` check when erasing `MustClose :- Linear` to `dyn Trait`)
  - `compiler/fcu_iir/src/lower.rs:6210-6235` & `compiler/fcu_iir/src/llvm_emit.rs:1548, 5953` (`dyn Trait` local store emits `store { i32 } { i32 10 }, ptr %local_0` directly into `alloca { ptr, ptr }`, leaving `vtable_ptr` uninitialized!)

## Authoritative Specification

- `docs/traits/dynamic-interfaces.md` & `docs/resource-management/linearity.md`:
  - Converting a concrete value to a trait object (`val.as(dyn Trait)`) must construct a valid `{ data_ptr, vtable_ptr }` representation (and properly dispatch methods + `Drop` glue without dereferencing uninitialized memory).
  - A `Linear` type cannot be silently erased into a non-`Linear` `dyn Trait` object whose drop/exit discards it without consuming its linear obligation (`E7409`).

## Minimal Self-Contained Repros

### Repro A — Valid `let d = Loud { n: 10 }.as(dyn Speak); d.val()` crashes `SIGSEGV (-11)` at O0 and returns `0` at O2 (`d3_dyn_trait_local_drop.fl`)

```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};
static DROPS: AtomicU64 = static_atomic_u64(0u64);

trait Speak {
    fn val(*self) -> i32;
}
struct Loud { n: i32 }
impl Drop for Loud {
    fn drop(*self) { let _ = DROPS.fetch_add(1u64, AtomicOrdering.relaxed); }
}
impl Speak for Loud {
    fn val(*self) -> i32 { self.n.* }
}
pub fn main() -> i32 {
    let r = if true {
        let d = Loud { n: 10 }.as(dyn Speak);
        d.val()
    } else {
        0
    };
    let drops = DROPS.load(AtomicOrdering.relaxed).as(i32);
    r + drops * 10
}
```

### Repro B — Passing `Loud { n: 10 }.as(dyn Speak)` to `fn use_dyn(d: %c dyn Speak)` crashes LLVM verifier (`d1_dyn_trait_drop_glue.fl`) & `Linear` bypass (`d2_dyn_trait_linear_bypass.fl`)

```flurry
trait Speak { fn val(*self) -> i32; }
struct MustClose { n: i32 }
impl Linear for MustClose {}
impl Speak for MustClose { fn val(*self) -> i32 { self.n.* } }

fn use_dyn(d: %c dyn Speak) -> i32 where c: Type.vars.Closure { d.val() }

pub fn main() -> i32 {
    use_dyn(MustClose { n: 42 }.as(dyn Speak))
}
```

## Expected vs Actual Output

- **Expected**:
  - `d3_dyn_trait_local_drop.fl`: exit **`20`** (`r = 10`, `drops = 1`) identically at `-O0` and `-O2` (or reject unboxed value-to-`dyn Trait` coercion cleanly at `luna check` if only pointer-to-`dyn` / contextual `%c dyn` is valid per `DR-0007`!).
  - `d2_dyn_trait_linear_bypass.fl`: `luna check` MUST reject erasing `MustClose :- Linear` into non-`Linear` `dyn Speak` with `E7409`.
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` = `luna-s1-w34`, `--sysroot tmp/formals/deep-audit/library-s1-w34`):
  - `d3_dyn_trait_local_drop.fl`: `luna check` **exit 0**; O0 exit **`-11` (`SIGSEGV`)** | O2 exit **`0`** (O0-vs-O2 divergence!)
  - Emitted pre-opt LLVM IR for `d3`:
    ```llvm
    %local_0 = alloca { ptr, ptr }, align 8
    ...
    store { i32 } { i32 10 }, ptr %local_0, align 4        ; BUG: raw 4-byte struct stored into 16-byte { ptr, ptr }!
    %load_0 = load { ptr, ptr }, ptr %local_0, align 8     ; Loads garbage bytes 8..16 as %dyn_vt!
    %dyn_vt = extractvalue { ptr, ptr } %load_0, 1
    %vt_slot = getelementptr ptr, ptr %dyn_vt, i64 1
    %vt_fn = load ptr, ptr %vt_slot, align 8               ; SIGSEGV on uninit vtable pointer!
    ```
  - `d1_dyn_trait_drop_glue.fl` & `d2_dyn_trait_linear_bypass.fl`: `luna check` **exit 0** (including bypassing `Linear` on `MustClose`!), then `luna build` crashes LLVM pre-opt verifier: `Call parameter type does not match function signature!`
  - Formal Z3 proof in `tmp/formals/deep-audit/round-84a05d05/verify_w18_soundness.py` (T3 PASS).

## Root Cause Analysis

1. `val.as(dyn Speak)` (by-value `.as(dyn Trait)` coercion) passes `fcu_elab` with type `dyn Speak` (`TermData::TraitObject`), but fails to emit a `MakeTraitObject` (vtable + backing storage slot) node — instead leaving the raw `Loud { n: 10 }` struct constructor expression (`{ i32 }`) as the initializer!
2. In `d3`, LLVM stores `{ i32 } { i32 10 }` directly into the first 4 bytes of `alloca { ptr, ptr }`, leaving bytes 4..16 (including the entire `vtable_ptr` at offset 8!) completely uninitialized, so `d.val()` immediately dereferences stack garbage (`O0=-11`, `O2=0`).
3. In `d1`/`d2`, passing that unboxed `{ i32 }` expression directly to `use_dyn(d: %c dyn Speak)` (which expects `{ ptr, ptr }`) fails LLVM's call-parameter type verification.
4. `fcu_verify/src/affine_cleanup.rs` does not reject coercing a `Linear` concrete value (`MustClose`) into a non-`Linear` `dyn Trait` object (`E7409`).

## Recommended Fix

1. In `fcu_elab` / `fcu_iir`: ensure every by-value `val.as(dyn Trait)` coercion either emits a proper `MakeTraitObject` instruction (allocating/backing the concrete value + attaching the vtable global with its `Drop` glue slot) OR rejects invalid unboxed `val.as(dyn Trait)` coercions cleanly during elaboration (never allowing a raw `{ i32 }` to flow into a `{ ptr, ptr }` trait object!).
2. In `fcu_verify/src/affine_cleanup.rs`: reject erasing a `Linear` concrete type into a non-`Linear` `dyn Trait` with `E7409`.
