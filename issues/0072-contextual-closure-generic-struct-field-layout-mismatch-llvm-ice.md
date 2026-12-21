# Issue 0072: `lower_term_with_subst` Fails to Substitute `cur_env` Into `ContextualClosure` Fields, Causing LLVM Verification ICE on Generic Closure Structs and `std.sync.LazyLock`

- **Severity**: High
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `dev@84a05d05`)
- **Affected Subsystem**: `compiler/fcu_iir/src/llvm_emit.rs` (`lower_term_with_subst`, `L1521–1543`)
- **Authoritative Spec Citations**:
  - `docs/type/qualified-types/closure-type.md` (contextual closure `%c fn(...) -> ...` instantiated with concrete capture environment `c` must carry its captured environment in its physical layout)

---

## Summary

In `compiler/fcu_iir/src/llvm_emit.rs:1521–1543`, `lower_term_with_subst` lowers `TermData::ContextualClosure { context, signature }` by inspecting `fcu.pool.view(context)` and `fcu.pool.view(signature)` **directly without substituting them through `cur_env`**:

```rust
TermData::ContextualClosure { context, signature } => {
    let is_trait_obj = matches!(fcu.pool.view(signature), TermData::TraitObject { .. });
    let mut fields = if is_trait_obj {
        vec![PhysicalLlvmType::Ptr, PhysicalLlvmType::Ptr]
    } else {
        vec![PhysicalLlvmType::FnPtr]
    };
    if let TermData::ClosureContextValue(env) | TermData::Tuple(env) =
        fcu.pool.view(context)
    {
        for cap in env {
            fields.push(lower_term_with_subst(fcu, cap, cur_env, depth + 1));
        }
    }
    if !is_trait_obj && fields.len() == 1 {
        PhysicalLlvmType::FnPtr
    } else {
        PhysicalLlvmType::Struct {
            fields,
            packed: false,
        }
    }
}
```

When a generic struct (such as any user `struct Holder where c: Type.vars.Closure { f: %c fn() -> i32 }` or `std.sync.LazyLock<T, c>` whose `init` field has type `MaybeUninit<%c fn() -> T>`) is instantiated with a capturing closure context `c = ClosureContextValue([i32, ...])`:
- Inside the nominal struct definition, `context` is still a bound parameter (`TermData::Param`/`TermData::Bound`), whose concrete binding lives in `cur_env`.
- Because `lower_term_with_subst` does NOT resolve `context` (or `signature`) through `cur_env`, `fcu.pool.view(context)` does NOT match `ClosureContextValue(env) | Tuple(env)`.
- Consequently, the struct field is lowered to thin `PhysicalLlvmType::FnPtr` (`ptr` / `{ ptr }`), whereas the instantiated closure value itself has type `{ ptr, i32, ... }`.
- LLVM pre-opt module verification immediately aborts compilation with `Invalid InsertValueInst operands!` for **every** capturing closure stored in a generic struct or `std.sync.LazyLock`!
- Similarly, if `signature` is a type parameter instantiated to a `TraitObject`, `is_trait_obj` on `L1522` also misclassifies it because `signature` is not resolved through `cur_env`.

---

## Minimal Self-Contained Repros

### Repro 1: Minimal Generic Struct with `%c fn() -> i32` Field
File: `tmp/formals/deep-audit/round-84a05d05/w4_more/generic_struct_contextual_closure_ice.fl`
```flurry
struct Holder
where c: Type.vars.Closure
{
    f: %c fn() -> i32,
}

fn make_holder(f: %c fn() -> i32) -> Holder<c>
where c: Type.vars.Closure
{
    Holder<c> { f: f }
}

pub fn main() -> i32 {
    let k: i32 = 42i32;
    let h = make_holder(|| -> i32 { k });
    let cb = h.f;
    cb()
}
```

### Repro 2: Standard Library `std.sync.LazyLock<T, c>` With a Valid Capturing Closure
File: `tmp/formals/deep-audit/round-84a05d05/w4_more/lazylock_valid_send_closure_ice.fl`
```flurry
use std.sync.LazyLock;

fn wrap_lazy(f: %c fn() -> T) -> LazyLock<T, c>
where T: Type, c: Type.vars.Closure
{
    LazyLock<T, c>.new(f)
}

pub fn main() -> i32 {
    let k: i32 = 42i32;
    let lazy = wrap_lazy(|| -> i32 { k });
    lazy.force().*
}
```

---

## Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current` (`dev@84a05d05`) and clean sysroot `tmp/formals/deep-audit/round-84a05d05/library`:

- **Expected**:
  - Both Repro 1 and Repro 2 pass `check`, compile cleanly at `--opt-level 0` and `--opt-level 2`, and exit with code `42`.
- **Actual**:
  - Repro 1:
    - `luna check`: exits `0`
    - `luna build --opt-level 0`: exits `1` with:
      ```text
      luna: error: CGU `pkg6_mod0_s0` direct LLVM-C emission failed: (emit-error sink "LLVM module verification failed (pre-opt): Invalid InsertValueInst operands!
        %agg_ins = insertvalue { ptr } undef, { ptr, i32 } %load_0, 0
      ")
      ```
  - Repro 2:
    - `luna check`: exits `0`
    - `luna build --opt-level 0`: exits `1` with:
      ```text
      luna: error: CGU `pkg4_mod80_s0` direct LLVM-C emission failed: (emit-error sink "LLVM module verification failed (pre-opt): Invalid InsertValueInst operands!
        %agg_ins2 = insertvalue { { { i32 }, { i32 } }, { ptr }, { i1 } } %agg_ins, { { ptr, i32 } } %call1, 1
      ")
      ```

---

## Root Cause & Recommended Fix

In `compiler/fcu_iir/src/llvm_emit.rs:1521–1543`, resolve both `context` and `signature` through `cur_env` (just like `resolve_subst_term(fcu, context, cur_env)` / `collect_list_or_tuple_elems(fcu, context, cur_env, ...)`) before checking `TermData::TraitObject` and before extracting captured element types from `TermData::ClosureContextValue` / `TermData::Tuple` (also handle `TermData::Record` / `TermData::ValRecord` capture environments if applicable, and verify any other callers inspecting `TermData::ContextualClosure` in `fcu_iir` layout/size/ABI helpers such as `c_abi.rs` and `lower.rs` so layout computation and LLVM emission stay 100% consistent).
