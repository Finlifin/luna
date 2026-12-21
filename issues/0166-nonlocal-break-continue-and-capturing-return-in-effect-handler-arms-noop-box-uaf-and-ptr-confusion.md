# Issue 0166: Non-Local `break`, `continue`, and Capturing-Handler `return`/`!` in Outlined Effect Handler Thunks Cause Silent No-Op `Box` Heap UAF/Double-Free, Continuation Pointer Type Confusion (`SIGILL`), and LLVM Pre-Opt ICEs

- **Severity**: **Sev-0 (100% Safe Heap Use-After-Free / Double-Free, Continuation-Runtime Pointer Type Confusion `SIGILL`, Silent Control-Flow Miscompilation, and LLVM Pre-Opt ICE)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `sound/fixes@77e1eeba` / `luna-s1-wave12` with `--sysroot library-s1-wave12`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/llvm_emit.rs`:
    - `IirInstView::Break` (`L5286–5293`) & `IirInstView::Continue` (`L5294–5301`) — silent no-op when `ctx.loop_targets.get(&label)` is `None`!
    - `PendingEffectHandler` (`L2715–2760`) — empty `loop_targets`, no non-local `break`/`continue` exit slot
    - `PendingCapturingHandler` (`L3050–3180`) — `early_return_target: None` AND empty `loop_targets` inside a `ptr`-returning handler thunk
  - `compiler/fcu_elab` / `compiler/fcu_verify` (if cross-handler `break`/`continue` or capturing non-local `return` is permitted, lowering MUST preserve semantics; otherwise it MUST be rejected before codegen — never silently compiled to a no-op or wrong `ret`!)
- **Authoritative Spec Citations**:
  - `docs/algebraic-effect-and-delimited-continuation/effect-abi.md` & `docs/control-flow/loops.md`:
    - `break` and `continue` have type `NoReturn` (`Never`) and transfer control to the target loop exit/header while running enclosing cleanups; `return` / `!` inside a handler arm exits the enclosing function with the declared return value.

---

## Summary

Outlined effect handler thunks (`PendingEffectHandler` for direct-passing handlers and `PendingCapturingHandler` for capturing handlers) are emitted as separate LLVM functions with `loop_targets: FxHashMap::default()`, and `PendingCapturingHandler` additionally sets `early_return_target: None` while having LLVM return type `ptr` (an internal continuation-runtime control pointer).

Because neither `fcu_elab`/`fcu_verify` rejects non-local `break`/`continue`/capturing-`return` nor does `llvm_emit.rs` route them back to the enclosing function, **four distinct Sev-0 / High failures occur in 100% safe Flurry code**:

1. **Defect A — Silent No-Op `break` & `continue` -> 100% Safe `Box` Heap UAF & Double-Free (`O0=58 | O2=58`)**:
   - In `llvm_emit.rs:5286–5301`:
     ```rust
     IirInstView::Break(label) => {
         if let Some(&(_, exit_bb, target_loop_depth)) = ctx.loop_targets.get(&label) {
             self.emit_active_dp_drop_frames(ctx, Some(target_loop_depth));
             self.sink.build_br(exit_bb);
             ctx.terminated = true;
         }
         Ok(self.sink.const_undef(inst_ty))
     }
     ```
   - When `break` or `continue` appears inside a direct-passing or capturing handler arm targeting an outer loop, `ctx.loop_targets.get(&label)` returns `None`, so **`Break`/`Continue` emits ZERO instructions, leaves `ctx.terminated == false`, and silently falls through as a NO-OP**!
   - Because `affine_cleanup` treats `break` as `Never` (exiting the loop after moving `b`), **`eat_box(b); break;` passes `luna check`**, and at runtime the loop executes a second iteration — **reading and double-freeing the already-freed `Box<i32>`** (`O0=58 | O2=58`, 100% safe code!).
   - On plain loops (`w41_5b`, `w41_1g`, `w41_5c`), `break` executes all 5 iterations (`5` instead of `1`) and `continue` executes post-`continue` code on every iteration (`33` instead of `3`).
   - On non-`void` direct-passing effects (`w41_5`), falling through returns `undef` of type `{}` inside an `i32`-returning handler thunk -> **LLVM pre-opt verification ICE** (`ret {} undef` vs `i32`).

2. **Defect B — Capturing-Handler Non-Local `return` -> 100% Safe Continuation-Runtime Pointer Type Confusion `SIGILL` (`O0=132 | O2=132`) & LLVM Pre-Opt ICE**:
   - `PendingCapturingHandler` (`llvm_emit.rs:3050–3180`) compiles handler arms into a `ptr`-returning LLVM function with `early_return_target: None`.
   - When a capturing handler arm executes `return x;` or `fail_now()!`, `IirInstView::Return` emits a raw `ret <fn_ret_ty>` directly into the `ptr`-returning handler thunk:
     - For **pointer-returning functions** (`fn run(p: *i32) -> &p *i32`), `ret ptr %p` **passes LLVM verification** (both are `ptr`!) and returns the user's `*i32` / `*Array<u64, 8>` directly to the continuation runtime as an internal handler-control / continuation pointer -> **100% safe type-confusion crash (`O0=132 | O2=132`, `SIGILL`)**!
     - For **non-pointer return types** (`i32`, `!MyErr i32`), it crashes LLVM pre-opt verification (`ret i32 %fld` vs `ptr`; `ret { i8, [1 x i32] } %err_val` vs `ptr`).

---

## Minimal Self-Contained Repros (All 8 Verified on `luna-s1-wave12` / `77e1eeba`)

### Repro 1 — 100% Safe `Box<i32>` Heap UAF & Double-Free via Silent No-Op `break` (`O0=58 | O2=58`)
File: `tmp/formals/deep-audit/round-84a05d05/w41/w41_10_handler_break_noop_box_uaf.fl`

```flurry
use std.mem.Box;
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static READ_SUM: AtomicU64 = static_atomic_u64(0u64);
effect ping() -> void;

fn eat_box(b: Box<i32>) {
    let v = b.get();
    let _ = READ_SUM.fetch_add(v.as(u64), AtomicOrdering.seq_cst);
}

fn main() -> i32 {
    let b = Box<i32>.new(42);
    var i: i32 = 0;
    while i < 2 {
        i = i + 1;
        do {
            ping()#;
        }# {
            ping() => {
                eat_box(b);
                break;
            },
        };
        let _s1 = Box<i32>.new(88);
        let _s2 = Box<i32>.new(88);
    }
    READ_SUM.load(AtomicOrdering.seq_cst).as(i32)
}
```
- **Expected**: `42` (loop breaks after iteration 1, `b` consumed exact once).
- **Actual (`luna-s1-wave12`)**: `check` exits `0`; **`O0=58 | O2=58`** (`break` silently does nothing, iteration 2 reads freed/reallocated heap memory and double-frees `b`!).

### Repro 2 — 100% Safe Continuation-Runtime Pointer Type Confusion `SIGILL` (`O0=132 | O2=132`)
File: `tmp/formals/deep-audit/round-84a05d05/w41/w41_1b_capturing_handler_return_ptr_hijack.fl`

```flurry
effect ping(catch k: builtin.Continuation) -> i32;

fn run(p: *i32) -> &p *i32 {
    let _ = do {
        ping()#
    }# {
        ping(k) => {
            let _ = k;
            return p;
        },
    };
    p
}

fn main() -> i32 {
    var x: i32 = 42;
    let q = run(x.ref);
    q.*
}
```
- **Expected**: `42` (returns `p` from `run`, printing `42`).
- **Actual (`luna-s1-wave12`)**: `check` exits `0`, builds cleanly at `-O0` and `-O2`, crashes with **`SIGILL` (`O0=132 | O2=132`)**! (Same with `w41_1d_capturing_handler_return_struct_corrupt.fl` passing `*Array<u64, 8>`.)

### Repro 3 — Silent No-Op `break` & `continue` Miscompilations (`w41_5b`, `w41_1g`, `w41_5c`)
- `w41_5b_direct_handler_break_silent_noop.fl`: expected `1`, actual **`O0=5 | O2=5`**.
- `w41_1g_capturing_handler_break_silent_noop.fl`: expected `1`, actual **`O0=5 | O2=5`**.
- `w41_5c_direct_handler_continue_silent_noop.fl`: expected `3`, actual **`O0=33 | O2=33`**.

### Repro 4 — LLVM Pre-Opt Verification ICEs (`w41_1`, `w41_1e`, `w41_5`)
- `w41_1_capturing_handler_return_double_drop.fl`: `check` exits `0`, `build` ICE: `ret i32 %fld` vs `ptr`.
- `w41_1e_capturing_handler_try_err_ice.fl`: `check` exits `0`, `build` ICE: `ret { i8, [1 x i32] } %err_val` vs `ptr`.
- `w41_5_direct_handler_break_body_local_drop.fl`: `check` exits `0`, `build` ICE: `ret {} undef` vs `i32`.

---

## Z3 Formal Proof

Verified by `tmp/formals/deep-audit/round-84a05d05/w41/verify_w41_soundness.py`:
- **`[0166-NOOP-BREAK]`**, **`[0166-CAP-PTR-CONFUSION]`**, **`[0166-CAP-LLVM-ICE]`**: all SAT under current lowering.
- **`[0166-FIX]`**: UNSAT once non-local `break`/`continue`/`return` from outlined handler thunks are explicitly routed through abort/exit slots (or rejected prior to codegen with an explicit diagnostic).

---

## Recommended Fix

1. **Extend `DirectEarlyReturnTarget` (in `fcu_iir/src/llvm_emit.rs`) to support both direct-passing AND capturing handlers AND non-local `break`/`continue` loop targets**:
   - In `PendingCapturingHandler`: wire an `early_return_target` (matching `PendingEffectHandler` with `already_dropped` deduplication from `0165`, dropping any unconsumed `k` in `unconsumed_k_slot`, storing the return value into `val_slot`, setting `flag_slot = 1`, and returning `null` `ptr` to the continuation runtime, which checks `flag_slot` after `EffectHandle` returns and unwinds to the enclosing function's return!).
   - For non-local `break(label)` / `continue(label)` targeting an enclosing loop outside the handler thunk: either encode a `nonlocal_jump_tag` (`0 = normal`, `1 = return`, `2 + idx = break(label_i)`, `2 + N + idx = continue(label_i)`) in the handler env struct and dispatch to the corresponding `exit_bb`/`hdr_bb` in the enclosing function after unwinding the handled computation (releasing `body_t`/`do_t` cleanups!), **AND** make `IirInstView::Break`/`Continue` return an explicit `Err(EmitError)` if `label` is ever missing from `loop_targets` and non-local jump tables so a silent no-op can **NEVER** occur again!
2. Add `-O0` and `-O2` E2E tests covering all 8 repros above (including verifying `Box` is consumed exact once and `body_t`/`do_t` locals drop cleanly on handler `break`/`continue`/`return`).
