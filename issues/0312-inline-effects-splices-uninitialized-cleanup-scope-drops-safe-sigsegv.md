# Issue 0312: `inline_effects` Splices Uninitialized `CleanupScope` Drops on Early `return` / `break` / `continue` / `resume`, Causing 100%-Safe `Drop` on Unconstructed Stack Memory (`SIGSEGV` at `-O0` vs UB at `-O2`)

- **Severity**: Sev-0 (100%-safe memory corruption: invokes `Drop::drop` on locals declared AFTER an `inline effect` request or `resume` site that were NEVER initialized, causing immediate `SIGSEGV (139)` at `-O0` and O0-vs-O2 UB divergence)
- **Status**: Resolved (tracked initialized locals in execution order across `RewriteCtx` and `UnitCloner`, skipped `synthetic` `CleanupScope` drops during early exits, and filtered spliced `callee_drops` and `arm_drops` via `drop_inst_is_initialized`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/inline_effects.rs:302-310, 779-782` (`active_outer_drops` / `active_callee_drops` record the entire enclosing `CleanupScope.drops` list without distinguishing locals initialized before vs after the `EffectRequest` site)
  - `compiler/fcu_iir/src/inline_effects.rs:2680-2726, 2757-2840` (`UnitCloner` on `Break`, `Continue`, `Return`, and `EffectResume` unconditionally splices all drops in `callee_drops`, `outer_drops`, and `arm_drops`, dropping unconstructed later locals)

## Authoritative Specification
- `docs/ownership-and-memory/drop-and-cleanup.md` & `docs/algebraic-effect-and-delimited-continuation/algebraic-effect.md`:
  - `Drop::drop` MUST ONLY run on values that have actually been initialized along the executed control-flow path and not yet moved.
  - Eliminating a closed `inline effect` handler MUST preserve exact initialization and destruction semantics relative to the un-inlined program and plain `return`/`break` (`w93_11a_plain_return_uninit_control.fl` returns `7` with `0` uninit drops).

## Minimal Self-Contained Repros

### Repro 1 (`w93_7j_inline_eff_uninit_ptr_sigsegv.fl` — 100% Safe `SIGSEGV` via `return` in `inline effect` arm)
```flurry
static SUM: i32 = 0;

struct SafeRefDrop {
    p: *i32,
}
impl Drop for SafeRefDrop {
    fn drop(*self) {
        -- 100% safe! `self.p.*` is a non-null `*i32` in every constructed `SafeRefDrop`!
        SUM = SUM + self.p.*.*;
    }
}

inline effect enum Bail {
    stop() -> i32,
}

^attrs.compilation.inline_never
fn run_uninit_ptr() -> i32 {
    let x: i32 = 42;
    let res = (do {
        let v = Bail.stop();
        let never_built = SafeRefDrop { p: x.ref };
        v + never_built.p.*
    })# {
        Bail.stop() => {
            return 7;
        },
    };
    res
}

fn main() -> i32 {
    run_uninit_ptr()
}
```

### Repro 2 (`w93_10e_inline_eff_arm_resume_uninit.fl` — 100% Safe `SIGSEGV` via `resume` in `inline effect` arm)
```flurry
static SUM: i32 = 0;

struct SafeRefDrop {
    p: *i32,
}
impl Drop for SafeRefDrop {
    fn drop(*self) {
        SUM = SUM + self.p.*.*;
    }
}

inline effect enum Ask {
    get(x: i32) -> i32,
}

^attrs.compilation.inline_never
fn run_arm_resume_uninit() -> i32 {
    let x: i32 = 42;
    (do {
        Ask.get(5) + 1
    })# {
        Ask.get(v) => {
            if v > 0 {
                resume v + 10;
            }
            let never_built = SafeRefDrop { p: x.ref };
            never_built.p.*
        },
    }
}

fn main() -> i32 {
    run_arm_resume_uninit()
}
```

### Repro 3 (`w93_7d_inline_eff_drop_uninit_after.fl` & `w93_7g_inline_eff_break_uninit.fl` — Counter Proofs for `return` and `break`)
- `w93_7d`: `d_callee_after`, `d_comp_after`, and `d_outer_after` (3 locals declared AFTER `Bail.stop()` in inlined callee, handled block, and outer function) are ALL dropped (`DROPS == 3` vs expected `0` at both `-O0` and `-O2`).
- `w93_7g`: `break;` in `inline effect` arm drops both `d_never` and `d_after_handle` (`DROPS == 2` vs expected `0` at both `-O0` and `-O2`).
- Control (`w93_11a_plain_return_uninit_control.fl`, same `SafeRefDrop` with plain `if b { return 7; }`): cleanly exits `7` at `-O0` with `0` drops.

## Exact Expected vs Actual Output (`luna-s1-upstream1`, `dev@6db02240`)
- **Repro 1 (`w93_7j_inline_eff_uninit_ptr_sigsegv.fl`)**:
  - `luna check`: exit `0`
  - **Expected**: exit `7` at `-O0` and `-O2` (`never_built` was never constructed!).
  - **Actual**: **`--opt-level 0` -> `SIGSEGV` (exit `139`, `Segmentation fault`)**; **`--opt-level 2` -> exit `7`** (**O0-vs-O2 UB divergence!**).
- **Repro 2 (`w93_10e_inline_eff_arm_resume_uninit.fl`)**:
  - `luna check`: exit `0`
  - **Expected**: exit `16` at `-O0` and `-O2`.
  - **Actual**: **`--opt-level 0` -> `SIGSEGV` (exit `139`, `Segmentation fault`)**; **`--opt-level 2` -> exit `16`** (**O0-vs-O2 UB divergence!**).
- **Repro 3 (`w93_7d` / `w93_7g`)**:
  - **Expected**: exit `0` (`DROPS == 0`).
  - **Actual**: `w93_7d` exits **`3`** at `-O0` and `-O2`; `w93_7g` exits **`2`** at `-O0` and `-O2`.

## Root Cause Analysis
1. In `IirUnit`, a lexical block `{ stmt_0; stmt_1; ... }` is wrapped in a single `IirInstView::CleanupScope { body, drops, .. }` whose `drops` vector contains `DropCall` instructions for ALL `Drop` locals declared anywhere in that block (both before AND after any mid-block `EffectRequest` or `EffectResume`).
2. `inline_effects.rs` pushes the entire `drops` vector onto `active_outer_drops` (`line 307`), `active_callee_drops` (`line 779`), and `arm_drops` (`UnitCloner`) upon entering `CleanupScope`.
3. When `UnitCloner` lowers a non-local exit inside an inlined handler arm — `Break` (`lines 2680-2700`), `Continue` (`lines 2702-2725`), `Return` (`lines 2757-2801`), or `EffectResume` (`lines 2804-2840`) — it unconditionally splices every `DropCall` from `callee_drops`, `outer_drops`, and `arm_drops` without filtering out locals whose `Let`/`LetPattern` initialization occurs *after* the exit/request site (or gating them behind live initialization flags).
4. Consequently, `Drop::drop` runs on uninitialized stack slots (even for types with non-null pointer invariants like `SafeRefDrop { p: *i32 }`), dereferencing uninitialized/zero stack memory -> `SIGSEGV`!
5. **Fix**: Track which locals in each active `CleanupScope` have actually been initialized at the point of `EffectRequest` / `EffectResume` (e.g., maintain per-scope initialized-local sets as statements are walked in order, or emit/gate drop flags for scopes split by an inlined early exit) and only splice drops for locals initialized prior to the exit site.

## Formal Verification (`verify_w93_soundness.py`)
- **SAT (bug)**: `req_pos = 0 < decl_pos = 1` -> `is_initialized_at_exit = False`, yet `inline_effects` unconditionally splices `DropCall(local)`.
- **UNSAT (fix)**: Restricting spliced `CleanupScope` drops to locals with `decl_pos < exit_pos` (or gated by initialization flags) eliminates all uninitialized drops.
