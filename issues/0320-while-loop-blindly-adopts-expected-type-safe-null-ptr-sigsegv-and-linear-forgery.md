# Issue 0320: `OwnedExprKind::Loop` (`while false {}`, `while true { break; }`) Blindly Adopts Any `expected` Type — 3-Line Safe Null-Pointer `SIGSEGV` and Universal `Linear` Fabrication

- **Severity**: **Sev-0** (Universal 100%-safe fabrication of ANY type `T` — including `*T` null-pointer `SIGSEGV` and `Linear` resources — in 3 lines of safe Flurry with zero `unsafe` and zero casts)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f9e2bf73`. Originally: `Open` (live-verified on `luna-current` / `luna-s1-perf2` built from `dev@c0029b89`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:2348-2350` (`OwnedExprKind::Loop` sets `let ty = expected.unwrap_or(TypeRef::from_closed(TermId::VOID))` with zero validation that `expected` is `void` or that a value-carrying `break` exists)

## Authoritative `docs/` Citations

- `docs/control-flow/basic.md` & `docs/type/index.md`:
  - A `while` loop (and any `loop` with only bare `break;`) evaluates to `void`, never to an arbitrary expected type `T`.
  - Safe code must NEVER fabricate a `*T` pointer (yielding null/undef) or a `Linear` resource without constructing it.

## Minimal Self-Contained Repros

### Repro A — 3-Line 100%-Safe Null-Pointer Dereference `SIGSEGV` (`w95_1d_while_forges_null_ptr_sigsegv.fl`)

```flurry
fn forge_ptr() -> *i32 {
    while false {}
}

fn main() -> i32 {
    let p: *i32 = forge_ptr();
    return p.*;
}
```

### Repro B — 100%-Safe `Linear` Resource Fabrication (`w95_1c_while_forges_any_type.fl`)

```flurry
struct Ticket {
    id: i64,
}
impl Linear for Ticket {}

fn forge_via_while() -> Ticket {
    while false {
    }
}

fn main() -> i32 {
    let t: Ticket = forge_via_while();
    let Ticket { id } = t;
    return 42 + (id - id).as(i32);
}
```

Note: `while true { break; }` exhibits the exact same bug, whereas `for i in 0..0 {}` properly rejects with `[E2202] expected Ticket, found void`.

## Exact Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current --sysroot library` (`luna-s1-perf2`, `dev@c0029b89`):

| Repro | `luna check` | Expected | Actual `-O0` | Actual `-O2` |
|---|---|---|---|---|
| Repro A (`w95_1d_while_forges_null_ptr_sigsegv.fl`) | **`EXIT 0`** (must reject!) | `[E2202]` expected `*i32`, found `void` | **`SIGSEGV` (`139`)** | **`232`** (LLVM poison/UB!) |
| Repro B (`w95_1c_while_forges_any_type.fl`) | **`EXIT 0`** (must reject!) | `[E2202]` expected `Ticket`, found `void` | **`42`** (forged `Linear`!) | **`42`** |

## Root Cause Analysis

In `compiler/fcu_elab/src/exprs.rs:2347-2350`:
```rust
let (body_e, _) = body_res?;
let ty = expected.unwrap_or(TypeRef::from_closed(TermId::VOID));
let loop_e = elab.body.emit_loop(label_local, body_e, ty, range);
Ok((loop_e, ty))
```
`while cond { ... }` lowers to `OwnedExprKind::Loop` with a leading `if !cond { break; }`. `OwnedExprKind::Break` has no value operand (`emit_break(loop_local, NEVER)`), yet `OwnedExprKind::Loop` stamps `expected` directly as the loop expression's result type `ty`. When `llvm_emit` lowers `IirInstView::Loop`, it yields `const_null(inst_ty)` / `const_undef(inst_ty)` typed as `T`, forging null `*i32`, zeroed/undef `Linear` structs, or any other type.

**Fix**: Type `OwnedExprKind::Loop` as `void` (or `never` only if provably non-breaking without any `break` targeting `label_local`), and unify that inferred type against `expected` (emitting `E2202` when a non-`void` type is expected from a `while` / bare-`break` loop).

## Formal Z3 Proof

Verified via `tmp/formals/deep-audit/round-84a05d05/w95_wave35/verify_w95_soundness.py` (`prove_0320`):
- **SAT (Attack)**: `expected_ty = Ptr` with `has_typed_break = False` is accepted by `expected.unwrap_or(VOID)`.
- **UNSAT (Fix)**: Typing bare-`break` loops as `Void` and unifying against `expected` eliminates fabrication.
