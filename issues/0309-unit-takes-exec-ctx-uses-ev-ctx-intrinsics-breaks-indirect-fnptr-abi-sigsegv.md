# Issue 0309: `unit_takes_exec_ctx` vs `callable_type_takes_exec_ctx` ABI Mismatch on `uses_ev_ctx_intrinsics` Functions (`builtin.ev_swap_ancestor` / `ev_capture_slice`) — Indirect Call `SIGSEGV` at `-O0` vs `0` at `-O2`

- **Severity**: Sev-0 (Calling-convention arity mismatch between function definition and function-pointer call site: callee expects hidden trailing `ptr %ctx`, indirect caller omits it -> dereferences garbage argument register as `ptr %ctx`, causing `SIGSEGV (139)` at `-O0` and UB divergence `0` at `-O2`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `3c1d49b9`. Originally: Open on `luna-s1-upstream1` (`dev@6db02240`, directly affecting upstream commit `0c607317`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/unit.rs:3586-3594` (`unit_takes_exec_ctx` appends a hidden trailing `ptr %ctx` parameter based on the body-only predicate `unit.uses_ev_ctx_intrinsics(fcu)`)
  - `compiler/fcu_iir/src/unit.rs:3620-3655` (`callable_type_takes_exec_ctx` decides indirect-call `ptr %ctx` strictly from the Flurry function signature, ignoring body-only intrinsics)
  - `library/builtin/runtime/continuation.fl:70-83` (`pub unsafe fn ev_capture_slice` and `pub unsafe fn ev_swap_ancestor`, re-exported publicly by `library/builtin/lib.fl:62-63`)

## Authoritative Specification
- `docs/algebraic-effect-and-delimited-continuation/index.md` & `docs/proposal/0004-zero-tls-effect-abi-and-osdc-unwinding.md`:
  - Any Flurry function value that can be coerced to a function pointer `fn(A...) -> R` (or `unsafe fn(A...) -> R`) MUST have an LLVM calling convention completely determined by its Flurry function type (or be wrapped in an ABI-adapting thunk when coerced to a function pointer), so indirect calls NEVER suffer parameter-arity mismatches.

## Minimal Self-Contained Repro (`w92_1b_ev_ctx_sigsegv.fl`)
```flurry
^attrs.compilation.inline_never
unsafe fn call_indirect(f: unsafe fn(usize) -> usize, x: usize) -> usize {
    return f(x);
}

fn main() -> i32 {
    let f: unsafe fn(usize) -> usize = builtin.ev_swap_ancestor;
    -- `call_indirect` receives (rdi=f, rsi=0xDEAD), calls `f(rdi=0xDEAD)` without setting rsi (%ctx)!
    -- `ev_swap_ancestor` reads rsi (0xDEAD!) as `ptr %ctx` -> INSTANT SIGSEGV!
    let prev = unsafe { call_indirect(f, 0xDEADusize) };
    return prev.as(i32);
}
```

## Exact Expected vs Actual Output (`luna-s1-upstream1`, `dev@6db02240`)
Commands:
```bash
luna-s1-upstream1 check w92_1b_ev_ctx_sigsegv.fl --sysroot library-s1-upstream1
luna-s1-upstream1 dump --emit llvm w92_1b_ev_ctx_sigsegv.fl --sysroot library-s1-upstream1
luna-s1-upstream1 build w92_1b_ev_ctx_sigsegv.fl --sysroot library-s1-upstream1 --opt-level 0 -o w92_1b_o0 && ./w92_1b_o0
luna-s1-upstream1 build w92_1b_ev_ctx_sigsegv.fl --sysroot library-s1-upstream1 --opt-level 2 -o w92_1b_o2 && ./w92_1b_o2
```
- **Expected**: Either `builtin.ev_swap_ancestor` / `ev_capture_slice` have an ABI matching their Flurry function type (or cannot be directly coerced to `unsafe fn(usize) -> usize` without an ABI adapter/signature marker), and `-O0` and `-O2` agree without reading an uninitialized register as `ptr %ctx`.
- **Actual**:
  - `luna check`: **exit `0`** (silently allows coercing `builtin.ev_swap_ancestor` to `unsafe fn(usize) -> usize`).
  - Emitted LLVM IR:
    ```llvm
    ; Callee expects TWO parameters `(i64 %0, ptr %1)`:
    define fastcc i64 @_FL3FP7_builtinM7_runtimeM12_continuationN16_ev_swap_ancestorG0_H...(i64 %0, ptr %1) #1 { ... }

    ; Indirect caller passes ONLY ONE parameter `(i64 %load_1)`:
    define fastcc i64 @_FL3FP22_w92_1_ev_ctx_fnptr_abiN13_call_indirectG0_H...(ptr %0, i64 %1) #0 {
      %icall = call fastcc i64 %load_0(i64 %load_1)
    ```
  - `--opt-level 0` execution: **`SIGSEGV` (exit `139`, `Segmentation fault`)** — callee reads stale `rsi = 0xDEAD` as `ptr %ctx` and crashes dereferencing `0xDEAD`!
  - `--opt-level 2` execution: **exit `0`** (**O0-vs-O2 UB miscompilation divergence**)!

## Root Cause Analysis
1. In `compiler/fcu_iir/src/unit.rs:3586-3594`, `unit_takes_exec_ctx` breaks the signature-only ABI invariant by checking a body-only property:
   ```rust
   pub fn unit_takes_exec_ctx(fcu: &Fcu, unit: &IirUnit) -> bool {
       unit.link_attrs.abi == CallConv::FlurryFast
           && (effect_row_needs_exec_ctx(fcu, unit.effect_row)
               || unit.params.iter().any(|p| type_carries_continuation(fcu, p.ty.core))
               || unit.uses_ev_ctx_intrinsics(fcu))
   }
   ```
2. Meanwhile, `callable_type_takes_exec_ctx` (`unit.rs:3620-3655`) ONLY inspects `effect_row` and `params` (since indirect call sites only see the Flurry function type `unsafe fn(usize) -> usize`).
3. When `builtin.ev_swap_ancestor` (or `builtin.ev_capture_slice`, or any function whose body directly calls `ev_capture_slice` / `ev_swap_ancestor` intrinsics) is converted into a function pointer, its LLVM definition expects `(args..., ptr %ctx)` while every `CallIndirect` passes only `(args...)`, leaving the `%ctx` register (`rsi`/`rdx`) holding arbitrary caller garbage!
4. **Fix**: Do not let body-only `uses_ev_ctx_intrinsics` silently alter the calling convention of a function whose Flurry signature does not carry `ptr %ctx` — either reject taking a bare function pointer to `uses_ev_ctx_intrinsics` functions, require an explicit signature-level effect/marker reflected in `callable_type_takes_exec_ctx`, or synthesize a signature-matching wrapper thunk whenever such a function is materialized as a first-class function value.

## Formal Verification (`verify_w92_soundness.py`)
- **SAT (bug)**: `sig_has_cap_eff=False, sig_has_cont_param=False, body_uses_ev_ctx=True => unit_takes_exec_ctx=True != callable_type_takes_exec_ctx=False`.
- **UNSAT (fix)**: Enforcing `unit_takes_exec_ctx == callable_type_takes_exec_ctx` at all function-pointer coercion boundaries guarantees zero indirect-call arity mismatches.
