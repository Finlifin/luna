# Issue 0227: `inline_effects` Shadowing Check Ignores Generic `op_args`, Deleting Live Outer Handler and Causing 100%-Safe `SIGSEGV`

- **Severity**: **Sev-0 (100%-Safe Live `SIGSEGV` at Both `-O0` and `-O2`)**
- **Status**: Resolved (checked `(op_decl, op_args)` with `op_args_equal` and exhaustive-handler check in `is_handler_closed` and `eliminate_handlers_requests`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/inline_effects.rs:361, 461, 520` (`is_handler_closed` — `shadowed` check ignores `op_args`)
  - `compiler/fcu_iir/src/inline_effects.rs:841` (`eliminate_handler_requests` — `shadowed` check ignores `op_args`)
- **Authoritative Citations**:
  - `docs/algebraic-effect-and-delimited-continuation/algebraic-effect.md` (distinct instantiations of a parameterized effect such as `emit<i32>` and `emit<u64>` are distinct effect operations and must not shadow each other)
  - `docs/algebraic-effect-and-delimited-continuation/effect-abi.md` (closed `inline effect` handler elimination soundness)

---

## Summary

In `compiler/fcu_iir/src/inline_effects.rs`, both `is_handler_closed` (line 520) and `eliminate_handler_requests` (line 841) check whether an inner `EffectHandle` shadows an outer handler solely by comparing **`h.op_decl == op_decl`** — completely ignoring the generic type arguments `op_args` (even though line 810 checks `op_decl == hd.op_decl && op_args_equal(self.fcu, op_args, hd.op_args)` when matching individual `EffectRequest`s!):

```rust
// inline_effects.rs:520 (is_handler_closed)
let shadowed = handlers.iter().any(|h| h.op_decl == op_decl);
if !shadowed && !self.is_handler_closed(computation, op_decl) { ... }

// inline_effects.rs:841 (eliminate_handler_requests)
let shadowed = handlers.iter().any(|h| h.op_decl == hd.op_decl);
let new_comp = if shadowed {
    computation
} else {
    self.eliminate_handler_requests(computation, hd)
};
```

When an outer `EffectHandle` handles `emit<i32>` and an inner non-eliminated `EffectHandle` handles `emit<u64>` (same generic `op_decl`, different `op_args`):
1. `is_handler_closed` falsely concludes `shadowed == true` and does not inspect the inner computation, falsely certifying the outer `emit<i32>` handler as closed.
2. `eliminate_handler_requests` also falsely concludes `shadowed == true` and **skips rewriting `emit<i32>(42)#`** inside the inner `EffectHandle`.
3. `optimize_inline_effects` then **deletes the outer `emit<i32>` `EffectHandle` completely**!
4. At runtime, `emit<i32>(42)#` executes with no installed handler -> **100%-safe `SIGSEGV` (exit code 139) at both `-O0` and `-O2`**!

---

## Minimal Self-Contained Repro

`w72_1g_inline_effect_generic_shadow_live.fl`:
```flurry
inline effect emit(v: T) -> void where T;

^attrs.compilation.inline_never
fn perform_u64() -> #emit<u64> void {
    emit<u64>(1u64)#;
}

inline fn inner_block(f: fn() -> #emit<u64> void) -> #emit<i32> #emit<u64> void {
    f();
    emit<i32>(42)#;
}

-- Inner `EffectHandle` for `emit<u64>` calls `f()` indirectly so it stays in IIR.
-- Outer `EffectHandle` for `emit<i32>` falsely treats `emit<u64>` as shadowing `emit<i32>`,
-- skips rewriting `emit<i32>(42)#`, and deletes the outer `emit<i32>` handler!
inline fn run_inner(f: fn() -> #emit<u64> void) -> #emit<i32> void {
    inner_block(f)# {
        emit<u64>(_) => resume (),
    };
}

pub fn main() -> i32 {
    var got: i32 = 0;
    let fp: fn() -> #emit<u64> void = perform_u64;
    run_inner(fp)# {
        emit<i32>(x) => {
            got = got + x;
            resume ()
        },
    };
    if got == 42 { 0 } else { 99 }
}
```

---

## Exact Expected vs Actual Output

Commands:
```bash
luna check --sysroot library w72_1g_inline_effect_generic_shadow_live.fl
luna build --opt-level 0 --sysroot library -o /tmp/w72_1g_o0 w72_1g_inline_effect_generic_shadow_live.fl && /tmp/w72_1g_o0
luna build --opt-level 2 --sysroot library -o /tmp/w72_1g_o2 w72_1g_inline_effect_generic_shadow_live.fl && /tmp/w72_1g_o2
```

- **Expected**: `CHECK_RC=0`, `B0_RC=0`, `R0_RC=0` (`got == 42`), `B2_RC=0`, `R2_RC=0`.
- **Actual**: `CHECK_RC=0`, `B0_RC=0`, **`R0_RC=139` (Segmentation fault)**, `B2_RC=0`, **`R2_RC=139` (Segmentation fault)**.

---

## Formal Z3 SMT Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w72_wave12/verify_w72_soundness.py`:
- `[0227 Generic Effect Shadowing] SAT`: `decl=100, outer_arg=32, inner_arg=64 -> spec_shadowed=False vs impl_shadowed=True (outer handler deleted -> SIGSEGV!)`.

---

## Root Cause Analysis

`is_handler_closed` only takes `op_decl: DeclId` rather than `(op_decl: DeclId, op_args: ExtraSlice)`, so line 520 checks `h.op_decl == op_decl`. Similarly, `eliminate_handler_requests` line 841 checks `h.op_decl == hd.op_decl` without checking `op_args_equal(self.fcu, h.op_args, hd.op_args)`. In addition, if an inner handler for the **same** `(op_decl, op_args)` is **partial** (forwarding unmatched requests to an outer handler), shadowing must only apply when the inner handler is exhaustive — otherwise `is_handler_closed` must still traverse the inner computation to check whether unmatched requests can escape through un-inlined calls!

---

## Recommended Fix

1. Pass `(op_decl: DeclId, op_args: ExtraSlice)` to `is_handler_closed` and check `h.op_decl == op_decl && op_args_equal(self.fcu, h.op_args, op_args)` (and only treat an inner handler as shadowing when it is exhaustive; partial inner handlers forward unmatched requests to the outer handler!).
2. In `eliminate_handler_requests` (`inline_effects.rs:841`), check `h.op_decl == hd.op_decl && op_args_equal(self.fcu, h.op_args, hd.op_args)`.
3. Add regression tests with nested generic `inline effect` handlers (`emit<i32>` outside `emit<u64>`, including via `for` loops / `builtin.iterator.emit_item` and non-closed inner handlers) at both `-O0` and `-O2`.
