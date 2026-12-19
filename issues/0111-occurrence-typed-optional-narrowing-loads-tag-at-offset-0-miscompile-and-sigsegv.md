# Issue 0111: Occurrence-Typed `?T` Narrowing (`if x != null`) Loads Tag Byte at Offset 0 Instead of Unwrapping Payload — Silent Miscompilation (`42 + 1 == 2`) and Guaranteed `SIGSEGV (-11)` on Valid `?*T`

- **Severity**: Sev-0 (Catastrophic codegen miscompilation & uninitialized-padding read / `SIGSEGV (-11)` on completely valid, idiomatic 100%-safe occurrence-typed Flurry code at both `-O0` and `-O2`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open on `dev@84a05d05` and verified open on `luna-s1-w34` (`sound/fixes@24530a89`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/lower.rs:3743-3762` (`ExprView::Local(l)` lowers `IirOp::Local` using the occurrence-narrowed `ty` instead of checking `body.locals[l].ty` and emitting `OptionalUnwrap` / payload extraction!)
  - `compiler/fcu_elab/src/exprs.rs` / `unit_elab.rs:664-680` (occurrence-typing emits `ExprView::Local(l)` with narrowed expression type `T` while `body.locals[l].ty` remains `?T`)

## Authoritative Specification

- `docs/type/occurrence-typing.md` & `docs/type/qualified-types/optional-type.md`:
  - After checking `if x != null`, `x` is narrowed from `?T` to `T` in the `then` branch, and evaluating `x` MUST yield the unwrapped payload value of type `T`.

## Minimal Self-Contained Repros

### Repro A — Valid `?*i32` occurrence typing crashes `SIGSEGV (-11)` (`n_valid_opt_ptr_deref.fl`)

```flurry
pub fn main() -> i32 {
    var v: i32 = 42;
    let x: ?*i32 = v.ref;
    if x != null {
        return x.*;
    }
    0
}
```

### Repro B — Valid `?i32` occurrence typing miscompiles `42 + 1` to `2` (`n_valid_opt_i32_add.fl`)

```flurry
pub fn main() -> i32 {
    let x: ?i32 = 42;
    if x != null {
        return x + 1;
    }
    0
}
```

## Expected vs Actual Output

- **Expected**:
  - `n_valid_opt_ptr_deref.fl`: exit **`42`** at both `-O0` and `-O2`.
  - `n_valid_opt_i32_add.fl`: exit **`43`** at both `-O0` and `-O2`.
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` = `luna-s1-w34`, `--sysroot tmp/formals/deep-audit/library-s1-w34`):
  - `n_valid_opt_ptr_deref.fl`: `luna check` exit 0; O0 exit **`-11` (`SIGSEGV`)** | O2 exit **`-11` (`SIGSEGV`)**!
  - `n_valid_opt_i32_add.fl`: `luna check` exit 0; O0 exit **`2`** (`1 + 1`, reading the `i1 true` tag byte + 3 bytes of uninitialized padding as `i32`!) | O2 exit **`2`**!
  - Emitted pre-opt LLVM IR for `n_valid_opt_ptr_deref`:
    ```llvm
    %local_1 = alloca { i1, ptr }, align 8
    ...
    %opt_val = insertvalue { i1, ptr } { i1 true, ptr undef }, ptr %local_0, 1
    store { i1, ptr } %opt_val, ptr %local_1, align 8
    ...
    if_then_2:
      %load_11 = load ptr, ptr %local_1, align 8    ; BUG: reads offset 0 ({ i1 true, pad }) as ptr!
      %ptr_load = load i32, ptr %load_11, align 4   ; Dereferences 0x...01 -> SIGSEGV!
    ```
  - Formal Z3 proof in `tmp/formals/deep-audit/round-84a05d05/verify_w17_soundness.py` (T1, T2 PASS).

## Root Cause Analysis

1. When occurrence typing refines a local `x` of declared slot type `?T` (`{ i1, T }`) to `T` inside `if x != null { ... }`, `fcu_elab` emits `ExprView::Local(x)` whose expression type is `T` while `body.locals[x].ty` remains `?T`.
2. In `compiler/fcu_iir/src/lower.rs:3761`:
   ```rust
   Ok(self.unit.push_inst(IirOp::Local, l.0 as u64, ty, span))
   ```
   `fcu_iir` lowers `ExprView::Local(l)` directly to `IirOp::Local` typed as `ty` (`T`) without checking whether the local's actual storage type `slot_ty` is `Optional(T)` (or a broader error/union wrapper) that differs from `ty`!
3. The LLVM backend then emits `load <T>, ptr %local_l` directly from offset 0 of the `{ i1, T }` alloca, reading the `i1` presence tag byte plus uninitialized struct padding bytes instead of extracting field 1 (`payload`) — silently corrupting every narrowed `?i32` (`42 + 1 == 2`) and crashing every narrowed `?*T` with `SIGSEGV (-11)`!

## Recommended Fix

In `compiler/fcu_iir/src/lower.rs:3743-3762` (and/or in `fcu_elab` by emitting an explicit unwrap node when reading a narrowed local):
- Compare the concrete substituted slot storage type `slot_ty = self.subst_term_concrete(self.body.locals[l.index()].ty.core)` against the expression's narrowed type `ty`.
- Whenever `slot_ty` is `Optional(inner)` (repeatedly for nested `??T`) and `ty` matches `inner`, emit `IirOp::Local` with `slot_ty` followed by `IirOp::OptionalUnwrap` (or the appropriate niche-aware payload extraction) so offset-1 payload extraction is always performed cleanly (and likewise handle `AddressOf(Local)` / `FieldProj(Local)` on narrowed locals if applicable!).
