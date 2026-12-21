# Issue 0296: `apply_drop_effects` (`1a1c6701`) Omits `layout_epoch` Invalidation on `INDIRECT_WRITE` — Implicit `Drop` Overwriting `*Enum` Causes 100%-Safe `SIGSEGV` (`O0=139`, `O2=0`)

- **Severity**: **Sev-0** (Second-order bypass of `1a1c6701` / `#0239`: 100%-safe enum discriminant confusion & NULL-pointer dereference `SIGSEGV` at `-O0` and `-O0`/`-O2` UB divergence `139` vs `0`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `52709122`. Originally: `Open` (reproduced on `luna-s1-astra3` / `dev@d4ad5121`, `--sysroot library-s1-astra3`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:1969-2007` (`apply_drop_effects`, added in `1a1c6701`)

---

## Authoritative Specification

- **`docs/resource-management/memory-effects.md` & `docs/resource-management/reachability.md`**:
  - Any operation — including an implicit `Drop.drop(*self)` destructor executing through a stored pointer — that may overwrite an `enum` (or a `struct` containing an `enum`) MUST invalidate all live interior pointers/views borrowing that enum's variant payload (`E7303`, layout epoch mismatch).

---

## Minimal Self-Contained Repro (`w89_1_drop_enum_layout_sigsegv.fl`)

```flurry
enum Slot {
    ptr(*i32),
    num(u64),
}

struct FlipOnDrop {
    target: *Slot,
}

impl Drop for FlipOnDrop {
    fn drop(*self) {
        self.target.*.* = Slot.num(0u64);
    }
}

fn main() -> i32 {
    var x: i32 = 42;
    var s: Slot = Slot.ptr(x.ref);
    var out: i32 = 0;
    s.ref match {
        Slot.ptr(pp) => {
            if true {
                let g = FlipOnDrop { target: s.ref };
                -- `g` is implicitly dropped at end of `if` block, flipping `s` from Slot.ptr to Slot.num(0)!
                -- `apply_drop_effects` (1a1c6701) never bumps `layout_epoch` on `s`!
            }
            -- `pp` now points at `Slot.num(0u64)` reinterpret-cast as `**i32` -> 100%-safe NULL deref SIGSEGV!
            out = pp.*.*;
        },
        Slot.num(_) => {
            out = 1;
        },
    };
    out
}
```

---

## Exact Expected vs Actual Output

Commands executed against `tmp/formals/deep-audit/luna-s1-astra3 --sysroot tmp/formals/deep-audit/library-s1-astra3`:

- **Expected**: `luna check` and `luna build` MUST reject `pp.*.*` with `E7303` (enum payload pointer invalidated by `FlipOnDrop.drop` overwriting `s`).
- **Actual**:
  - `luna check`: **`CHECK_RC=0`** (ZERO diagnostics!)
  - `luna build --opt-level 0` & `--opt-level 2`: **`BUILD_RC: O0=0 O2=0`**
  - Native execution: **`RUN_O0=139` (`Segmentation fault`)**, **`RUN_O2=0`** (UB divergence!)

---

## Root Cause Analysis

In `compiler/fcu_verify/src/memory_effects.rs:1969-2007` (added in `1a1c6701`), `apply_drop_effects` propagates `INDIRECT_READ`, `INDIRECT_WRITE`, and `INDIRECT_KILL` from a dropped value's receiver summary onto its carried `deps`:

```rust
if attrs.contains(PointerParamAttrs::INDIRECT_WRITE) {
    self.record_access_for_dep(state, dep, FootprintKind::Write, site);
}
if attrs.contains(PointerParamAttrs::INDIRECT_KILL) {
    self.record_access_for_dep_with_field(
        state, dep, FootprintKind::Kill, INTERIOR_SUBVIEW_FIELD, site, None,
    );
    state.bump_interior_generation(dep.node, site);
}
```

1. `record_access_for_dep(..., FootprintKind::Write, site)` records footprint/alias metadata, **but does NOT bump `layout_epoch`** on `dep.node`!
2. Even `INDIRECT_KILL` only calls `state.bump_interior_generation(dep.node, site)` and NEVER bumps `layout_epoch`.
3. As a result, whenever a `Drop` guard (`FlipOnDrop { target: s.ref }`) holds a pointer to an `enum` (or struct containing an `enum`, cf. `#0284`) and overwrites it inside `Drop.drop(*self)`, implicit drop at scope exit/overwrite/discard leaves every live interior payload pointer (`pp: **i32`) at the pre-drop `layout_epoch`, bypassing `E7303` completely!

### Suggested Fix
- In `apply_drop_effects` (`memory_effects.rs:1969-2007`), whenever `INDIRECT_WRITE` or `INDIRECT_KILL` is present for a carried dependency `dep` whose target node is (or transitively contains) an enum/tagged-union layout, call `state.bump_layout_epoch(dep.node, site)` (in addition to recording the write/kill access).
- Formal Z3 proof (`tmp/formals/deep-audit/round-84a05d05/w89_wave29/verify_w89_soundness.py`): `[0296] Bug SAT` + `[0296] Fix UNSAT`.
