# Issue 0284: `memory_effects` Direct, Indirect, and `dyn Trait` Calls Omit Layout Invalidation for Structs/Aggregates Containing Enums — Safe `SIGSEGV`

- **Severity**: Sev-0 (100%-safe enum payload type-confusion `SIGSEGV` at both `-O0` and `-O2` across direct function calls, indirect calls, and `dyn Trait` calls taking `*Wrap` where `Wrap` contains an enum)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `52709122`. Originally: Open on `luna-s1-astra2` (`dev@f5b1ca64`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:815, 836` (`TwoGraphState::new` sets `node.is_enum` via shallow `type_is_enum` instead of recursive `type_may_contain_enum`)
  - `compiler/fcu_verify/src/memory_effects.rs:5070` (`ExprView::DynCall` `may_own_interior` checks shallow `type_is_enum(pointee)`)
  - `compiler/fcu_verify/src/memory_effects.rs:7373, 7379` (`ExprView::Call` indirect call `may_own_interior` checks shallow `type_is_enum`)
  - `compiler/fcu_verify/src/memory_effects.rs:8329-8335` (`ExprView::Call` direct call `nodes_to_inval_layout` checks `node.is_enum`)

## Authoritative Specification
- `docs/resource-management/memory-effects.md`:
  - Overwriting any struct, tuple, or array that transitively contains an enum (including via a whole-slot write `w.* = Wrap { e: ... }` inside a called helper function, indirect callback, or `dyn Trait` method) invalidates the `layout_epoch` of all active pointers into any nested enum payload (`E7303`).

## Minimal Self-Contained Repros

### Repro A — Plain Direct Call `overwrite_wrap(w.ref)` (`w86_3c_direct_call_wrap_enum_sigsegv.fl`)
```flurry
enum Slot {
    ptr(*u64),
    num(usize),
}

struct Wrap {
    e: Slot,
}

^attrs.compilation.inline_never
fn overwrite_wrap(w: *Wrap) {
    w.* = Wrap { e: Slot.num(0x4141414141414141usize) };
}

^attrs.compilation.inline_never
fn smash_via_direct_call() -> u64 {
    var val: u64 = 7u64;
    var w = Wrap { e: Slot.ptr(val.ref) };
    let ep: *Slot = w.e.ref;
    return ep match {
        Slot.ptr(p) => {
            overwrite_wrap(w.ref);
            p.*.*
        },
        Slot.num(_) => 0u64,
    };
}

fn main() -> i32 {
    return smash_via_direct_call().as(i32);
}
```

### Repro B — `dyn Trait` Call `call_wrap_mut(d, w.ref)` (`w86_3b_dyncall_whole_wrap_enum_sigsegv.fl`)
```flurry
enum Slot {
    ptr(*u64),
    num(usize),
}

struct Wrap {
    e: Slot,
}

trait WrapMut {
    fn smash(*self, w: *Wrap);
}

struct ImplWrapMut {}
impl WrapMut for ImplWrapMut {
    fn smash(*self, w: *Wrap) {
        w.* = Wrap { e: Slot.num(0x4141414141414141usize) };
    }
}

fn call_wrap_mut(m: dyn WrapMut, w: *Wrap) {
    m.smash(w);
}

^attrs.compilation.inline_never
fn smash_via_dyncall_whole_wrap() -> u64 {
    var val: u64 = 7u64;
    var w = Wrap { e: Slot.ptr(val.ref) };
    let ep: *Slot = w.e.ref;
    let m = ImplWrapMut {};
    let d: dyn WrapMut = m.dyn(WrapMut);
    return ep match {
        Slot.ptr(p) => {
            call_wrap_mut(d, w.ref);
            p.*.*
        },
        Slot.num(_) => 0u64,
    };
}

fn main() -> i32 {
    return smash_via_dyncall_whole_wrap().as(i32);
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Expected**: `luna check` must reject `p.*.*` in both Repro A and Repro B with `E7303` (use of invalidated variant payload view).
- **Actual**:
  - Repro A (`w86_3c`): `check_rc=0`, **`O0=139 (SIGSEGV) | O2=139 (SIGSEGV)`** — direct call `overwrite_wrap(w.ref)` overwrites `w` whole-slot without bumping `w`'s `layout_epoch`!
  - Repro B (`w86_3b`): `check_rc=0`, **`O0=139 (SIGSEGV) | O2=139 (SIGSEGV)`** — `DynCall` `call_wrap_mut(d, w.ref)` records no kill/layout invalidation on `w`!

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w86_wave26/verify_w86_soundness.py::verify_0284_call_site_struct_containing_enum_layout`:
- Counterexample: `[is_top_level_enum = False, contains_nested_enum = True, uses_recursive_enum_check = False]` (SAT).
- Fix soundness: `uses_recursive_enum_check == True` proves `stale_payload_sigsegv` UNSAT.

## Root Cause Analysis
`memory_effects.rs` initializes `ResourceNode.is_enum` (`lines 815, 836`) using shallow `type_is_enum(fcu, ty)` (which returns `false` for any struct, tuple, array, or optional containing an enum, such as `struct Wrap { e: Slot }`). Then:
1. Direct calls (`line 8331`) only push `adep.node` into `nodes_to_inval_layout` when `node.is_enum` is `true` — so `overwrite_wrap(w.ref)` (even with a whole-slot write `w.* = ...`!) never invalidates `w`'s `layout_epoch`.
2. `DynCall` (`line 5070`) and indirect `Call` (`lines 7373, 7379`) only emit `FootprintKind::Kill(INTERIOR_SUBVIEW_FIELD)` on pointer parameter `p_ty` when `pointee` is non-`Copy` `Drop` OR shallow `type_is_enum(pointee)` — so `call_wrap_mut(d, w.ref)` records zero layout/interior kill on `w` (and also omits `E7301` on `pub fn`).

*(Note: distinct from Issue `0248` (`WritePtr` field projection) and Issue `0264` (same-function `AssignLocal`/`AssignPlace`); both Repro A and Repro B use whole-slot `w.* = Wrap { ... }` across call boundaries!)*

## Recommended Fix
Introduce a recursive, cycle-safe `type_may_contain_enum(fcu, ty, depth)` helper (traversing `Nominal` struct/newtype/union fields, `Tuple`, `Array`, `Optional`, `ErrorResult`, and conservatively returning `true` for generic `Bound`/`Rigid`/`Any`), and use it in `TwoGraphState::new` (`lines 815, 836`), `DynCall` (`line 5070`), indirect `Call` (`lines 7373, 7379`), and `AssignLocal`/`AssignPlace`/`WritePtr`.
