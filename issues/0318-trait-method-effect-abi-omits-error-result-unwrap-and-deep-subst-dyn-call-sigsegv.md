# Issue 0318: `trait_method_effect_abi` Omits `TermData::ErrorResult` Unwrapping (and Deep `Bound` Subst) — `dyn Trait` Methods Returning `!Err #Eff T` Crash with `SIGSEGV`

- **Severity**: **Sev-0** (100%-safe `SIGSEGV (139)` at `-O0` and `-O2` on every `dyn Trait` method returning `!Err #Eff T`, for both `Direct`/`DirectPassing` and `Capturing`/`Async` effects)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `a68d3be2`. Originally: `Open` (live-verified on `luna-s1-upstream1` built from `dev@6db02240`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/unit.rs:3472-3512` (`trait_method_effect_abi`: matches only top-level `TermData::Computation`, ignoring `TermData::ErrorResult { result: TermData::Computation { .. }, .. }`; also performs shallow top-level-only `TermData::Bound` substitution before calling `type_carries_continuation`)
  - Consumers: `compiler/fcu_iir/src/llvm_emit.rs:7219-7286` (`IirInstView::DynCall`) and vtable thunk emission (`emit_vtable_thunk`)

## Authoritative `docs/` Citations

- `docs/algebraic-effect-and-delimited-continuation/index.md` & `error-handling.md`:
  - Effectful trait methods returning `!E #Eff T` must propagate active evidence pointers (`Direct`/`DirectPassing`) and execution context (`Capturing`/`Async`/`Continuation`) identically across static dispatch and dynamic dispatch (`dyn Trait` / `%c dyn Trait`).

## Minimal Self-Contained Repros

### Repro A — `dyn Trait` Method Returning `!MyErr #GetVal i32` (`Direct` Effect) (`w94_5b_dyn_trait_err_eff_sigsegv.fl`)

```flurry
enum MyErr {
    Boom,
}

effect enum GetVal {
    get_val() -> i32,
}

trait Worker {
    fn run(*self, x: i32) -> !MyErr #GetVal i32;
}

struct Impl1 {
    bias: i32,
}

impl Worker for Impl1 {
    fn run(*self, x: i32) -> !MyErr #GetVal i32 {
        if x < 0 {
            return error MyErr.Boom;
        }
        return GetVal.get_val() + self.*.bias + x;
    }
}

fn invoke_dyn(w: dyn Worker, x: i32) -> !MyErr #GetVal i32 {
    return w.run(x);
}

fn main() -> i32 {
    let w: Impl1 = Impl1 { bias: 10 };
    let d: dyn Worker = w.dyn(Worker);
    let r = (invoke_dyn(d, 5)! {
        MyErr.Boom => 99,
    })# {
        GetVal.get_val() => 27,
    };
    return r;
}
```

### Repro B — `dyn Trait` Method Returning `!MyErr #Yield i32` (`Capturing` Effect) (`w94_5c_dyn_trait_capturing_err_eff.fl`)

```flurry
enum MyErr {
    Boom,
}

effect enum Yield {
    yield_val(x: i32, catch k: Continuation) -> i32,
}

trait Gen {
    fn step(*self, x: i32) -> !MyErr #Yield i32;
}

struct ImplGen {
    bias: i32,
}

impl Gen for ImplGen {
    fn step(*self, x: i32) -> !MyErr #Yield i32 {
        if x < 0 {
            return error MyErr.Boom;
        }
        let y = Yield.yield_val(x + self.*.bias);
        return y + 1;
    }
}

fn call_dyn(g: dyn Gen, x: i32) -> !MyErr #Yield i32 {
    return g.step(x);
}

fn main() -> i32 {
    let g: ImplGen = ImplGen { bias: 10 };
    let d: dyn Gen = g.dyn(Gen);
    let r = (call_dyn(d, 5)! {
        MyErr.Boom => 99,
    })# {
        Yield.yield_val(v, k) => resume (v + 26),
    };
    return r;
}
```

## Exact Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-s1-upstream1 --sysroot tmp/formals/deep-audit/library-s1-upstream1`:

| Repro | `luna check` | Expected Exit | Actual `-O0` | Actual `-O2` |
|---|---|---|---|---|
| Repro A (`w94_5b_dyn_trait_err_eff_sigsegv.fl`, Direct) | `EXIT 0` | `42` (`27 + 10 + 5`) | **`SIGSEGV` (`139`)** | **`0`** (corrupted result!) |
| Repro B (`w94_5c_dyn_trait_capturing_err_eff.fl`, Capturing) | `EXIT 0` | `42` (`15 + 26 + 1`) | **`SIGSEGV` (`139`)** | **`SIGSEGV` (`139`)** |

Observed LLVM IR (`luna dump --emit llvm` on Repro A):
```llvm
; invoke_dyn receives evidence ptrs (ptr %2, ptr %3):
define fastcc { i8, [1 x i32] } @_FL3F...invoke_dyn...({ ptr, ptr } %0, i32 %1, ptr %2, ptr %3) {
  ...
  ; BUG: DynCall drops BOTH evidence pointers when calling %vt_fn!
  %dyn_call = call fastcc { i8, [1 x i32] } %vt_fn(ptr %dyn_data, ptr null, i32 %load_1)
}

; Concrete impl method expects 4 args (self, x, ev_fn, ev_env):
define fastcc { i8, [1 x i32] } @_FL3M...Impl1N3_run...(ptr %0, i32 %1, ptr %2, ptr %3)
```

## Root Cause Analysis

1. In `compiler/fcu_iir/src/unit.rs:3492-3495`:
   ```rust
   let method_eff_row = match fcu.pool.view(result) {
       semantic_pool::TermData::Computation { .. } => result,
       _ => TermId::EMPTY_ROW,
   };
   ```
   When a trait method returns `!MyErr #Eff T`, `result` is `TermData::ErrorResult { errors, result: TermData::Computation { effects, result: T } }` (or `DeferredErrorResult`). `trait_method_effect_abi` matches only `TermData::Computation`, returning `([], false)`.
2. Consequently, both `IirInstView::DynCall` (`llvm_emit.rs:7219-7286`) and the vtable thunk omit ALL `Direct`/`DirectPassing` evidence pointer arguments and the trailing `Capturing`/`Async` `ptr %ctx` argument, while the concrete `impl` method unit unwraps `ErrorResult` and expects them -> ABI mismatch / NULL/garbage evidence call -> `SIGSEGV (139)`.
3. In addition, lines `3503-3509` only substitute top-level `TermData::Bound` when checking `type_carries_continuation(fcu, pty)`, missing nested generic containers carrying `Continuation` (e.g., `Outer<T>` in a generic `dyn Trait<Continuation>`).
4. Note: This is distinct from Issue `0308` (`callable_effect_row` on `CallIndirect` / lifted closures) — fixing `callable_effect_row` alone does NOT fix `trait_method_effect_abi`, which has its own separate `match` at `unit.rs:3492-3495`.

## Formal Z3 Proof

Verified via `tmp/formals/deep-audit/round-84a05d05/w94_wave34/verify_w94_soundness.py` (`prove_0318`):
- **SAT (Attack)**: For any `eff_kind in {Direct, DirectPassing, Capturing}` with `has_error_wrapper == True`, `dyn_call_extra_args = 0 != concrete_extra_args`.
- **UNSAT (Fix)**: Unwrapping `ErrorResult`/`DeferredErrorResult` in `trait_method_effect_abi` restores exact caller/thunk/callee ABI parity.
