# Issue 0155: Captured `builtin.Continuation` Silently Escapes With Dangling Stack Pointer to Outer `var` Local — Stack Use-After-Free & Stack Corruption (`O0=99 | O2=42`)

- **Severity**: **Sev-0** (Safe escaping `builtin.Continuation` holds dangling pointer to dead stack frame; resuming reads clobbered stack memory and writes into caller's active stack frame!)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` (reproduced on `sound/fixes@32e18f04` / `luna-s1-w8`, `--sysroot library-s1-w8`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:1798-1805, 5920-5990` (`effect_comp_dep_sets` only records pointer/view `ViewDep`s inside a `Capturing` `EffectHandle` computation, omitting outer `var` / stack locals captured by stack pointer via direct `ExprView::Local` reads or `ExprView::Assign` mutations!)
  - `compiler/fcu_iir/src/lower.rs` (`Capturing` `EffectHandle` computation closure captures outer `var` locals by stack pointer `&local` pointing into the enclosing function's stack frame!)

---

## Authoritative Semantics

- **`docs/algebraic-effect-and-delimited-continuation/index.md` & `docs/resource-management/memory-effects.md`**:
  - A captured continuation `k: builtin.Continuation` suspends the `EffectHandle` computation body together with all outer stack-frame locals captured by reference (`var local_x`) by that computation.
  - Returning `k` (directly or inside `?builtin.Continuation` / `Tuple` / `struct`) out of the function frame that owns `local_x` MUST be rejected with **`E7306: local address escapes function scope`** (matching Issue `0043` Defect C and Issue `0095`, which already reject returning `k` when the computation borrows `b.as_ptr()` on a local `Box`).

---

## Minimal Self-Contained Repro

Saved at `tmp/formals/deep-audit/round-84a05d05/w35/so0136b9_cont_reads_dead_stack_var.fl`:

```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static OBSERVED: AtomicU64 = static_atomic_u64(0u64);
effect ping(catch k: builtin.Continuation) -> i32;

^attrs.compilation.inline_never
fn escape_k_with_var() -> ?builtin.Continuation {
    var local_x: i32 = 10;
    let saved = do {
        let r = ping()#;
        -- Computation captures `var local_x` by stack pointer into `escape_k_with_var`'s frame!
        -- Resuming after `escape_k_with_var` returns reads & writes a DEAD stack frame!
        local_x = local_x +% r;
        OBSERVED.store(local_x.as(u64), AtomicOrdering.seq_cst);
        null
    }# {
        ping(k) => k,
    };
    saved
}

^attrs.compilation.inline_never
fn clobber_stack() -> i64 {
    var a: i64 = 0x5555555555555555;
    var b: i64 = 0x5555555555555555;
    var c: i64 = 0x5555555555555555;
    var d: i64 = 0x5555555555555555;
    var e: i64 = 0x5555555555555555;
    var f: i64 = 0x5555555555555555;
    var g: i64 = 0x5555555555555555;
    var h: i64 = 0x5555555555555555;
    a + b + c + d + e + f + g + h
}

fn main() -> i32 {
    let k? = escape_k_with_var() else { return 1; };
    let _ = clobber_stack();
    var arg: i32 = 32;
    var out: i32 = 0;
    let _ = unsafe {
        k.resume_raw(builtin.mem.ptr_addr(arg.ref), builtin.mem.ptr_addr(out.ref))
    };
    let obs = OBSERVED.load(AtomicOrdering.seq_cst);
    if obs == 42u64 { 42 } else { 99 }
}
```

(Also reproduced with `so0136b7_cont_capturing_local_escape.fl` where `local_x` is only read (`let _ = local_x + r;`), and `so0136b5_cont_in_tuple_escape.fl` / `so0136b4_dead_cont_typed_escape.fl` — all pass `luna check` with exit code `0`! Contrast: `so0136b10_cont_writes_dead_box_uaf.fl` with `b.as_ptr()` IS properly rejected with `E7306`!)

---

## Expected vs Actual Output

### Expected
- `escape_k_with_var()` (which uses ZERO `unsafe`!) MUST be rejected at compile time with **`E7306`** (captured continuation `k` references stack local `local_x` in the enclosing frame and cannot escape `escape_k_with_var`).

### Actual (on `luna-s1-w8` / `sound/fixes@32e18f04`)
```text
so0136b9_cont_reads_dead_stack_var.fl: check=0 | O0=99 (stack UAF: read 0x55555555!) | O2=42
so0136b7_cont_capturing_local_escape.fl: check=0
```

At `--opt-level 0`, `escape_k_with_var()` returns a `builtin.Continuation` whose captured environment holds a raw stack pointer to `local_x`; `clobber_stack()` overwrites that dead stack slot with `0x5555555555555555`; resuming `k` reads `0x55555555`, computes `0x55555575` (`!= 42`), writes back into the dead/reused stack slot, and returns **`99`**!

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w35/verify_w35_soundness.py`:
- **SAT (unsound)**: `captures_outer_var_by_ptr = True`, `recorded_in_comp_deps = False`, `k_escapes_frame = True` => `!e7306_rejected`.
- **UNSAT (soundness restored)**: recording a `ViewDep` onto `ResourceOrigin::Local(outer_loc)` in `effect_comp_dep_sets` whenever a `Capturing` `EffectHandle` computation reads or assigns an outer local (declared prior to the `EffectHandle`) makes `captures_outer_var_by_ptr && k_escapes_frame && !e7306_rejected` unsatisfiable.

---

## Root Cause Analysis

1. In `compiler/fcu_iir/src/lower.rs`, a `Capturing` `EffectHandle`'s `computation` is outlined onto a stackful continuation coroutine that captures outer locals (especially mutable `var` locals like `local_x`) by **stack pointer** (`&local_x`) into the enclosing function's stack frame.
2. In `compiler/fcu_verify/src/memory_effects.rs:5925-5989`, `EffectHandle` relies on `self.effect_comp_dep_sets` (populated by `record_comp_deps`) to attach dependencies onto `catch k: builtin.Continuation`.
3. However, `record_comp_deps` only receives `ViewDep`s produced by pointer/view expressions (`AddressOf`, deref, method call receiving `*self` like `b.as_ptr()`). When `computation` directly reads (`ExprView::Local(outer_loc)`) or mutates (`ExprView::Assign(Local(outer_loc), ...)`) a scalar/value outer local `local_x` whose `node.0 < pre_comp_node_count`, **no `ViewDep` for `ResourceOrigin::Local(outer_loc)` is ever added to `effect_comp_dep_sets`!**
4. Furthermore, line `5974` only attaches `frame_nid` when `handlers.len() > 1` (or an outer handler exists), so a single-handler `EffectHandle` whose computation captures `var local_x` gives `k` an **empty `DepSet`**, letting `k` escape its owning function frame completely unchecked!

---

## Recommended Fix

1. **Track ALL outer-local accesses & mutations inside `Capturing` `EffectHandle` computations (`compiler/fcu_verify/src/memory_effects.rs`)**:
   - While `!self.effect_comp_dep_sets.is_empty()`:
     - On `ExprView::Local(loc)` (read of any local whose resource node `nid` has `nid.0 < pre_comp_node_count` — or whenever `loc` is mutable / captured by pointer by the lowered continuation coroutine), record a `ViewDep { node: nid, strength: DepStrength::Alive, .. }` into `self.effect_comp_dep_sets`!
     - On `ExprView::Assign { target, .. }` (direct assignment to an outer local `loc` or field of an outer local), ALWAYS record a `ViewDep` on `ResourceOrigin::Local(loc)` into `self.effect_comp_dep_sets`!
   - Better yet: mirror the exact capture rule of `fcu_iir/src/lower.rs` for `Capturing` `EffectHandle` computations — if ANY outer local is captured by address (all `var` locals, or any outer local captured by pointer), its `ResourceNodeId` MUST be in `comp_deps` attached to `catch k: builtin.Continuation` (so returning `k` from the enclosing function or letting `k` outlive the enclosing block triggers `E7306`/`E7302`)!
2. **Regression tests**:
   - Negative `E7306` tests for `so0136b9_cont_reads_dead_stack_var.fl` (outer `var` mutated in computation), `so0136b7_cont_capturing_local_escape.fl` (outer `var` read in computation), and inner-scope `var` captured by `k` stored in an outer variable (`E7302`).
   - Positive test confirming a self-contained continuation capturing no outer stack references still compiles cleanly.
