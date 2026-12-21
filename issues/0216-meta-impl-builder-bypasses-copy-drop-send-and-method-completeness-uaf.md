# Issue 0216: `meta.ImplBuilder.new_trait` Bypasses `Copy`/`Drop`, `Send`/`Sync`, and Method Completeness Checks (100%-Safe Heap UAF, Double-Drop, `Send` Forgery)

- **Severity**: Sev-0 (Complete memory safety & concurrency soundness bypass in 100%-safe Flurry — live heap UAF, double-drop, `!Send` teleportation, and backend crash)
- **Status**: `Resolved` (fixed on `swarm/fix-backend`: `comptime_vm` prewarms trait/nominal headers & impl buckets and validates `unsafe trait` gating, `Copy`/`Drop`/`Linear` mutual exclusion & structural `Copy` fields, `Send`/`Sync` structural safety, required trait method/assoc completeness, and method modifier parity in `stage_impl`; regression-tested in `fcu_comptime_vm_soundness_e2e`)
- **Affected Subsystem**:
  - `compiler/comptime_vm/src/vm.rs`: lines 7665–7708 (`build_trait_impl`)
  - `compiler/comptime_vm/src/synth.rs`: lines 560–611 (`stage_impl`), lines 1674–1980 (`commit_to_fcu` publishes `StagedImplDef` directly into `fcu.decls.impls` without running any of `fcu_elab/src/sigs.rs`'s trait-impl semantic validators!)

## Authoritative Semantics (`docs/`)
- `docs/types/resources.md` & `docs/types/traits.md`:
  - `Copy` and `Drop` are mutually exclusive; a struct may implement `Copy` only if it does not implement `Drop` and every field implements `Copy` (enforced for source-level `impl` in Issue `0029`).
  - `Send` and `Sync` are unsafe/validated marker traits; safe code must not forge `impl Send` / `impl Sync` for types containing `!Send` / `!Sync` fields such as `Rc<T>` or raw pointers (enforced for source-level `impl` in Issue `0130`).
  - Every `impl Trait for T` must implement all required trait methods and associated items.
  - Comptime metaprogramming (`meta.ImplBuilder`) must obey the exact same soundness invariants as source-level `impl` declarations.

## Root Cause Analysis

In `compiler/comptime_vm/src/vm.rs:7680-7689`, `"build_trait_impl"` only verifies orphan ownership (`self.staged_synth.owns_trait_impl(...)`), then stages the impl via `stage_impl`. During `StagedSynthDefs::commit_to_fcu` (`compiler/comptime_vm/src/synth.rs:1674-1980`), the staged `Impl` is published directly into `fcu.decls.impls` without executing ANY of the trait-impl soundness validators from `fcu_elab/src/sigs.rs`:

1. **No `Copy` + `Drop` mutual-exclusion or `Copy` field check**: Safe comptime code calls `ImplBuilder.new_trait(OwnVec, Copy).publish()` on a struct owning `Vec<u64>` (and/or implementing `Drop`). The forged `Copy` impl satisfies `requires T :- Copy`, allowing 100%-safe bitwise duplication of an owning heap container -> **live heap use-after-free (`O0=99 | O2=99`) and live double-drop (`O0=2 | O2=2`)**!
2. **No `Send` / `Sync` structural safety check (nor `unsafe impl` gate)**: Safe comptime code calls `ImplBuilder.new_trait(BadSend, Send).publish()` on a struct wrapping `!Send` `Rc<i32>`, bypassing `E2237` and allowing `Rc<i32>` to cross thread boundaries (`O0=42 | O2=42`).
3. **No required trait method / associated item completeness check**: `ImplBuilder.new_trait(Mute, Speak).publish()` with **zero methods** passes `luna check` (`CHECK=0`), then crashes codegen in `luna build` with `missing linked callee 0`.

## Formal Verification (Z3 SMT Proof)
Script: `tmp/formals/deep-audit/round-84a05d05/w67_wave7/verify_w67_soundness.py`
```text
[PASS] Meta ImplBuilder Copy+Drop/NonCopy violation: SAT (double-free / heap UAF reachable in safe code)
```

## Minimal Self-Contained Repros (100% Safe Flurry, ZERO `unsafe`)

### Repro 1: Live 100%-Safe Heap Use-After-Free (`w67_4j_meta_copy_heap_uaf.fl`)
```flurry
use meta.ImplBuilder;
use std.collections.Vec;

struct OwnVec {
    v: Vec<u64>,
}

comptime fn inject_copy() -> i32 {
    var ib = ImplBuilder.new_trait(OwnVec, Copy);
    let _ = ib.publish()! { _ => return 1, };
    0
}

const _INJECTED: i32 = inject_copy();

fn dup_via_copy(x: T) -> Tuple<T, T> where T, requires T :- Copy {
    (x, x)
}

^attrs.compilation.inline_never
fn drop_it(x: OwnVec) {
    let _ = x;
}

pub fn main() -> i32 {
    let _ = _INJECTED;
    var v = Vec<u64>.new();
    var i: u64 = 0u64;
    while i < 16u64 {
        v.push(42u64);
        i = i + 1u64;
    }
    let ov = OwnVec { v: v };
    let (a, b) = dup_via_copy(ov);
    -- Free the underlying Vec<u64> heap buffer via `a`!
    drop_it(a);
    -- Reclaim the freed heap chunk with 99s!
    var spray = Vec<u64>.new();
    var j: u64 = 0u64;
    while j < 16u64 {
        spray.push(99u64);
        j = j + 1u64;
    }
    -- Read through dangling alias `b` -> reads 99 instead of 42!
    let got = b.v.get(0usize) match {
        val? => val,
        null => 0u64,
    };
    let _ = spray;
    got.as(i32)
}
```

### Repro 2: Live 100%-Safe Double-Drop (`w67_4a_meta_impl_copy_for_drop_double_free.fl`)
- `TrapBox { b: Box<i32>, drops: *i32 }` with `impl Drop for TrapBox` + `ImplBuilder.new_trait(TrapBox, Copy).publish()`.
- Passing `tb` into `dup_via_copy(tb)` executes `TrapBox.drop` twice (`drops == 2`).

### Repro 3: Live 100%-Safe `Send` Forgery on `Rc<i32>` (`w67_4b_meta_impl_send_for_rc.fl`)
```flurry
use meta.ImplBuilder;
use std.mem.Rc;
use std.sync.Send;

struct BadSend { r: Rc<i32>, }

comptime fn inject_send() -> i32 {
    var ib = ImplBuilder.new_trait(BadSend, Send);
    let _ = ib.publish()! { _ => return 1, };
    0
}

const _INJECTED: i32 = inject_send();

fn send_only(x: T) -> i32 where T, requires T :- Send { let _ = x; 42 }

pub fn main() -> i32 {
    send_only(BadSend { r: Rc<i32>.new(7) })
}
```

### Repro 4: Empty Trait Impl False Accept -> Backend Crash (`w67_4i_meta_incomplete_trait_impl.fl`)
- `ImplBuilder.new_trait(Mute, Speak).publish()` with zero methods passes `luna check` (`CHECK=0`) and fails `luna build` with `missing linked callee 0 in call_speak`.

## Exact Observed vs Expected Output
Commands run against `tmp/formals/deep-audit/luna-s1-wave18 --sysroot tmp/formals/deep-audit/library-s1-wave18`:
- **Repro 1 (`w67_4j`)**: Expected compile-time rejection (`Copy` requires all fields `Copy` and no `Drop`). Actual: **`CHECK=0 | O0=99 | O2=99`** (live heap UAF reading reclaimed chunk!).
- **Repro 2 (`w67_4a`)**: Expected compile-time rejection (`Copy` + `Drop` mutually exclusive). Actual: **`CHECK=0 | O0=2 | O2=2`** (double-drop of single `Box<i32>` owner!).
- **Repro 3 (`w67_4b`)**: Expected compile-time rejection (`BadSend` contains `!Send` `Rc<i32>`). Actual: **`CHECK=0 | O0=42 | O2=42`**.
- **Repro 4 (`w67_4i`)**: Expected compile-time rejection (missing required method `Speak.speak`). Actual: **`CHECK=0`**, then `luna build` crashes with `missing linked callee 0`.

## Recommended Fix
Run the exact same shared trait-impl soundness validators used by `fcu_elab/src/sigs.rs` on every synthesized trait impl (both at `build_trait_impl` staging/publication and during `commit_to_fcu` / post-commit verification):
1. Enforce `Copy` legality (no `Drop`, not `Linear`, all fields `Copy`).
2. Enforce `Send` / `Sync` safety (reject forging `Send`/`Sync` via safe `ImplBuilder` when fields do not satisfy `Send`/`Sync`).
3. Enforce completeness of all required trait methods & associated types/consts and signature compatibility with the trait definition.
4. Enforce `Drop` legality (only on structs/enums, matching `fn drop(*self)` signature).
