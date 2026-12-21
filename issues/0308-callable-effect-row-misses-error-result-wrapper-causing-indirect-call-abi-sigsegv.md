# Issue 0308: `callable_effect_row` Fails to Unwrap `ErrorResult`, Dropping All Evidence & `ptr %ctx` Arguments on Indirect Calls to `fn(...) -> !Err #Eff T` — Instant 100%-Safe `SIGSEGV` at `-O0` and `-O2`

- **Severity**: Sev-0 (100%-safe indirect function-pointer / closure call ABI mismatch: callee expects evidence pointers and/or trailing `ptr %ctx`, caller omits all of them -> immediate `SIGSEGV (139)` at both `-O0` and `-O2`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `a68d3be2`. Originally: Open on `luna-s1-upstream1` (`dev@6db02240`, directly affecting upstream commit `0c607317`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/unit.rs:3596-3616` (`callable_effect_row`, shared by `uses_capturing_continuations` at `unit.rs:1689-1693` and LLVM lowering at `llvm_emit.rs:4856-4858, 6570-6577, 7623-7626`)

## Authoritative Specification
- `docs/algebraic-effect-and-delimited-continuation/index.md` & `docs/algebraic-effect-and-delimited-continuation/error-handling.md`:
  - Functions and closures combining an error row and an algebraic effect row (`fn(T) -> !E #Eff U`, represented as `ErrorResult { errors: E, result: Computation { effects: Eff, result: U } }`) MUST use identical Evidence Passing / Zero-TLS `ptr %ctx` ABI on direct calls, indirect calls (`CallIndirect`), and lifted closures.

## Minimal Self-Contained Repro 1 (`w92_3c_direct_err_eff_fnptr.fl` — 100% Safe, Direct Effect)
```flurry
enum MyErr {
    Boom,
}

effect enum GetVal {
    get_num() -> i32,
}

^attrs.compilation.inline_never
fn read_plus(x: i32) -> !MyErr #GetVal i32 {
    let n = GetVal.get_num();
    return x + n;
}

^attrs.compilation.inline_never
fn call_via_ptr(f: fn(i32) -> !MyErr #GetVal i32, x: i32) -> !MyErr #GetVal i32 {
    return f(x);
}

fn main() -> i32 {
    let fp: fn(i32) -> !MyErr #GetVal i32 = read_plus;
    ((call_via_ptr(fp, 10)! {
        MyErr.Boom => 99,
    })# {
        GetVal.get_num() => 32,
    })
}
```

## Minimal Self-Contained Repro 2 (`w92_3_err_eff_fnptr.fl` — Capturing Effect)
```flurry
use builtin.Continuation;

enum MyErr {
    Boom,
}

effect enum Yield {
    yield_val(x: i32, catch k: Continuation) -> i32,
}

^attrs.compilation.inline_never
fn eff_err_fn(x: i32) -> !MyErr #Yield i32 {
    let y = Yield.yield_val(x);
    return y + 1;
}

^attrs.compilation.inline_never
fn call_via_ptr(f: fn(i32) -> !MyErr #Yield i32, x: i32) -> !MyErr #Yield i32 {
    return f(x);
}

fn main() -> i32 {
    let fp: fn(i32) -> !MyErr #Yield i32 = eff_err_fn;
    let res = ((call_via_ptr(fp, 41)! {
        MyErr.Boom => 99,
    })# {
        Yield.yield_val(x, k) => {
            var arg: i32 = x;
            var out: i32 = 0;
            let _ = unsafe { k.resume_raw(builtin.mem.ptr_addr(arg.ref), builtin.mem.ptr_addr(out.ref)) };
            out
        },
    });
    res
}
```

## Exact Expected vs Actual Output (`luna-s1-upstream1`, `dev@6db02240`)
- **Repro 1 (`w92_3c_direct_err_eff_fnptr.fl`)**:
  - `luna check`: exit `0`
  - **Expected**: exit `42` at `-O0` and `-O2`.
  - **Actual**: **`SIGSEGV` (`139`) at BOTH `--opt-level 0` and `--opt-level 2`!**
  - Emitted LLVM IR:
    ```llvm
    define fastcc { i8, [1 x i32] } @read_plus(i32 %0, ptr %1, ptr %2) #0 { ... }
    define fastcc { i8, [1 x i32] } @call_via_ptr(ptr %0, i32 %1, ptr %2, ptr %3) #0 {
      %icall = call fastcc { i8, [1 x i32] } %load_0(i32 %load_1)   ; <-- DROPPED BOTH ptr %2, ptr %3!
    ```
- **Repro 2 (`w92_3_err_eff_fnptr.fl`)**:
  - `luna check`: exit `0`
  - **Expected**: exit `42` at `-O0` and `-O2`.
  - **Actual**: **`SIGSEGV` (`139`) at BOTH `--opt-level 0` and `--opt-level 2`!**
  - Emitted LLVM IR:
    ```llvm
    define fastcc { i8, [1 x i32] } @eff_err_fn(i32 %0, ptr %1) #1 { ... }
    define fastcc { i8, [1 x i32] } @call_via_ptr(ptr %0, i32 %1, ptr %2) #1 {
      %icall = call fastcc { i8, [1 x i32] } %load_0(i32 %load_1)   ; <-- DROPPED ptr %2 (%ctx)!
    ```

## Root Cause Analysis
In `compiler/fcu_iir/src/unit.rs:3596-3616` (extracted and shared in commit `0c607317`):
```rust
pub(crate) fn callable_effect_row(fcu: &Fcu, mut ty: TermId) -> TermId {
    loop {
        match fcu.pool.view(ty) {
            semantic_pool::TermData::Function { result, .. } => {
                return match fcu.pool.view(result) {
                    semantic_pool::TermData::Computation { .. } => result,
                    _ => TermId::EMPTY_ROW,
                };
            }
            ...
```
1. For `fn(i32) -> !MyErr #GetVal i32` (and `fn(i32) -> !MyErr #Yield i32`), the function's `result` term is `TermData::ErrorResult { errors: [MyErr], result: TermData::Computation { effects: [#GetVal], result: i32 } }`.
2. Because `callable_effect_row` matches `result` directly against `TermData::Computation` without unwrapping `TermData::ErrorResult { result: inner, .. }`, it returns `TermId::EMPTY_ROW` for EVERY error-and-effect function pointer or closure!
3. Consequently:
   - `llvm_emit.rs:6570-6577` computes `indirect_ev_slots = []` and `indirect_takes_ctx = false`, omitting all Direct/DirectPassing evidence pointers AND the Capturing/Async `ptr %ctx` argument on `CallIndirect`.
   - `unit.rs:1689-1693` (`uses_capturing_continuations`) fails to recognize indirect calls to `!Err #CapturingEff` callables as needing an execution context.
   - `llvm_emit.rs:7623-7626` omits evidence/`ptr %ctx` parameters on lifted closures returning `!Err #Eff T`.
4. **Fix**: Loop/peel `TermData::ErrorResult { result: inner, .. }` (and any wrapper like `Lift`) on `result` inside `callable_effect_row` (and correspondingly in `llvm_emit.rs:7640` closure return lowering if needed) before checking `TermData::Computation { .. }`.

## Formal Verification (`verify_w92_soundness.py`)
- **SAT (bug)**: For `has_err_wrapper=True, has_eff_row=True, ev_slots_needed=2`, callee expects `2` hidden ptr args while buggy `callable_effect_row` makes caller pass `0`.
- **UNSAT (fix)**: Peeling `ErrorResult` before matching `Computation` restores exact caller/callee hidden-parameter parity across all error/effect combinations.
