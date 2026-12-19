# Issue 0316: `inline_effects::inline_callee` Drops `ErrorResult` Coercion on `Return`/Tail — 100%-Safe Arbitrary Pointer Forgery (`SIGSEGV`), Silent `Ok->Err` Misinterpretation, and `SIGILL`

- **Severity**: **Sev-0** (100%-safe arbitrary 64-bit pointer forgery + `SIGSEGV (139)` at both `-O0` and `-O2`; silent `Ok(1)` -> `Err(MyErr.Boom)` control-flow corruption; `@llvm.trap()` `SIGILL (132)` on normal `Ok(42)` returns)
- **Status**: Resolved (added `coerce_error_return` for inlined `Return`, bare `return;`, and fallthrough tails in `inline_effects.rs`, unwrapped `ErrorResult` in `effect_row_contains_decl`, and unwrapped `Computation` layers in `llvm_emit.rs` `emit_error_coerce` / `ErrorWrap`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/inline_effects.rs:610-622, 694-706, 2727-2756` (`inline_callee` and `UnitCloner::clone_inst` rewriting `IirInstView::Return` and callee fallthrough tails into raw `IirInstView::AssignLocal` into `ret_slot`)
  - `compiler/fcu_iir/src/llvm_emit.rs:5415-5429` (`AssignLocal` performs raw `build_store` without `emit_error_coerce`, unlike `IirInstView::Return` at `llvm_emit.rs:6035` and function-root tail at `llvm_emit.rs:2626`)
  - Related secondary defect in the same file: `compiler/fcu_iir/src/inline_effects.rs:154-173` (`effect_row_contains_decl` fails to unwrap `TermData::ErrorResult`, causing `is_handler_closed` to misclassify un-inlined `!E #Eff T` callees)

## Authoritative `docs/` Citations

- `docs/algebraic-effect-and-delimited-continuation/error-handling.md`:
  - Returning a normal value `v: T` from a function with return type `!E T` (or `!E #Eff T`) constructs the `Ok(v)` variant (`tag == 0`, payload `v`), never overwriting the error discriminant with raw `T` bytes.
  - Bare `return;` inside a `!E void` function returns `Ok(())` (`tag == 0`).
- `docs/algebraic-effect-and-delimited-continuation/index.md`:
  - `inline effect` inlining is a semantics-preserving optimization; inlining a callee must preserve exact `ErrorResult` wrapping, error-row widening (`!E1 T -> ![E1, E2] T`), and type safety.

## Minimal Self-Contained Repros

### Repro A — 100%-Safe Arbitrary 64-Bit Pointer Forgery (`0xDEAD_BEEF`) + `SIGSEGV (139)` (`w94_2j_safe_arbitrary_ptr_forgery.fl`)

```flurry
struct Pair {
    a: i64,
    b: i64,
}

enum MyErr {
    Bad(*i32),
}

inline effect get_pair() -> Pair;

fn helper(p: *i32) -> !MyErr #get_pair Pair {
    let v = get_pair();
    if v.a < 0 {
        return error MyErr.Bad(p);
    }
    return v;
}

fn main() -> i32 {
    let valid: i32 = 7;
    let r = (helper(valid.ref)! {
        MyErr.Bad(forged) => {
            -- Safe dereference of attacker-chosen address 0xDEAD_BEEF!
            let x: i32 = forged.*;
            Pair { a: x.as(i64), b: 0 }
        },
    })# {
        get_pair() => Pair { a: 1, b: 0xDEAD_BEEF },
    };
    return r.a.as(i32);
}
```

### Repro B — Silent `Ok(1)` Misinterpreted as `Err(MyErr.Boom)` (`w94_2h_inline_eff_err_ok1_forges_err.fl`)

```flurry
enum MyErr {
    Boom,
}

inline effect get_val() -> i32;

fn helper() -> !MyErr #get_val i32 {
    let v = get_val();
    if v < 0 {
        return error MyErr.Boom;
    }
    return v;
}

fn main() -> i32 {
    let r = (helper()! {
        MyErr.Boom => 99,
    })# {
        get_val() => 1,
    };
    return r;
}
```

### Repro C — Normal `Ok(42)` Return Traps with `SIGILL (132)` (`w94_2i_inline_eff_err_ok42_sigill.fl`)

Same as Repro B with `get_val() => 42`.

## Exact Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-s1-upstream1 --sysroot tmp/formals/deep-audit/library-s1-upstream1`:

| Repro | `luna check` | Expected Exit | Actual `-O0` | Actual `-O2` |
|---|---|---|---|---|
| Repro A (`w94_2j_safe_arbitrary_ptr_forgery.fl`) | `EXIT 0` | `1` | **`SIGSEGV` (`139`)** | **`SIGSEGV` (`139`)** |
| Repro B (`w94_2h_inline_eff_err_ok1_forges_err.fl`) | `EXIT 0` | `1` | **`99`** (silently enters `MyErr.Boom` arm!) | **`99`** |
| Repro C (`w94_2i_inline_eff_err_ok42_sigill.fl`) | `EXIT 0` | `42` | **`SIGILL` (`132`)** | **`SIGILL` (`132`)** |

Observed LLVM IR (`luna dump --emit llvm` on inlined `rec_get` / `helper`):
```llvm
  %local_7 = alloca { i8, [1 x i32] }, align 8
...
  %eff_call = call i32 @...direct_handler1(ptr %eff_hdl_env)
  store i32 %eff_call, ptr %local_7, align 4        ; <-- raw i32 overwrites tag byte of { i8, [1 x i32] }!
  br label %loop_exit_1
loop_exit_1:
  %load_7 = load { i8, [1 x i32] }, ptr %local_7, align 4
  %err_tag30 = extractvalue { i8, [1 x i32] } %load_7, 0  ; <-- reads raw i32 low byte as error tag!
```

## Root Cause Analysis

1. In Flurry IIR, a function returning `!E #Eff T` can contain `IirInstView::Return(v)` where `v` has unwrapped type `T` (or a narrower error type `!E_sub T`, or `IirId::NONE` for bare `return;` in `!E void`). Normally, `llvm_emit.rs:6035` (`IirInstView::Return`) and `llvm_emit.rs:2626` (function root tail) invoke `self.emit_error_coerce(v, val_term, ctx.fn_ret_term)` to wrap `v` into `{ i8 tag = 0, payload = v }` (or remap subset error tags, or zero-init `tag = 0` for bare `return;`).
2. When `inline_effects::inline_callee` (`inline_effects.rs:612-622, 694-706`) inlines a callee into a handler, it allocates `ret_slot` with full return type `call_ty` (`!E #Eff T`, LLVM `{ i8, payload }`) and rewrites every `IirInstView::Return(v)` (`inline_effects.rs:2727-2756`) and the fallthrough tail (`inline_effects.rs:696-706`) into `IirInstView::AssignLocal { root: slot, value: nv }`.
3. Neither `inline_callee` nor `llvm_emit.rs:5415-5429` (`AssignLocal`) performs error-result wrapping/coercion:
   - `store { i64, i64 } { 1, 0xDEAD_BEEF }, ptr %ret_slot` overwrites byte 0 (`tag = 1`, forging `MyErr.Bad`) and bytes 8..15 (`payload = 0xDEAD_BEEF`, forging an arbitrary `*i32` pointer).
   - `store i32 1, ptr %ret_slot` sets `tag = 1`, silently misrouting `Ok(1)` into `MyErr.Boom`.
   - `store i32 42, ptr %ret_slot` sets `tag = 42`, hitting `match_trap` (`@llvm.trap()` -> `SIGILL`).
   - Bare `return;` (`v == IirId::NONE`) in `!E #Eff void` leaves `ret_slot`'s tag byte uninitialized.
4. **Fix**: When `callee.return_ty.core` is `ErrorResult`, `inline_callee` / `UnitCloner` must coerce `nv` (wrapping unwrapped `T` with `IirInstView::ErrorWrap`, widening subset error rows, and emitting `Ok(())` for bare `return;`), or `AssignLocal` / a dedicated coercion op must invoke `emit_error_coerce` whenever `src_term != dst_term`. Also unwrap `TermData::ErrorResult` inside `inline_effects.rs:154-173` (`effect_row_contains_decl`).

## Formal Z3 Proof

Verified via `tmp/formals/deep-audit/round-84a05d05/w94_wave34/verify_w94_soundness.py` (`prove_0316`):
- **SAT (Attack)**: `ret_a = 1`, `ret_b = 0xdeadbeef` produces `impl_tag = 1 != spec_tag = 0` and exact forged error pointer `0xdeadbeef`; `v32 = 42` produces `impl_tag = 42 >= 2` (trap).
- **UNSAT (Fix)**: Wrapping `Return`/tail values in `ErrorWrap(Ok, v)` preserves `tag == 0` for all `v`.
