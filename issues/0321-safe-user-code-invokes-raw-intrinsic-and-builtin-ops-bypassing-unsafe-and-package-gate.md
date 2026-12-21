# Issue 0321: 100%-Safe User Code Can Directly Call Raw `'intrinsic` and `'builtin` Operations (`target.Memory.raw_read'intrinsic`, `ptr_write'intrinsic`, `zeroed'intrinsic`) Without `unsafe` or Builtin-Package Restriction

- **Severity**: **Sev-0** (Total bypass of Flurry's `unsafe` boundary, `let` immutability, memory safety, `Linear` resource invariants, and builtin-package encapsulation in 100% safe user code with zero `unsafe` and zero imports)
- **Status**: Resolved on `swarm/fix-elab` (enforced `unsafe` gate and explicit `.as(T)` output-type rule on `'intrinsic` calls, and restricted direct `.op'builtin(...)` calls to builtin packages)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:13012-13077` (`elaborate_call_expr` for `OwnedExprKind::TakeIntrinsic` and `OwnedExprKind::Builtin`: zero builtin-package check, zero `unsafe` check, zero argument/signature check, and unchecked `res_ty = expected.unwrap_or(ANY_TYPE)`)

## Authoritative `docs/` Citations

- `AGENTS.md` §5 & `docs/program-verification/safety.md`:
  - Raw compiler `'builtin` and `'intrinsic` operations are restricted exclusively to the centralized binding layer inside the six builtin packages; user code must NEVER invoke raw `'builtin` or `'intrinsic` directly.
  - Raw memory access (`raw_read`, `raw_write`, `ptr_write`, `raw_ptr`, `zeroed`, `uninit`, `volatile_read`, `volatile_write`, `ev_swap_ancestor`, etc.) requires `unsafe` and must never be callable in safe code.

## Minimal Self-Contained Repros

### Repro A — 100%-Safe Arbitrary Memory Read (`0xDEAD_BEEF`) + `SIGSEGV (139)` & `Linear` Forgery (`w95_2e_safe_user_intrinsic_r_w.fl`)

```flurry
struct Ticket {
    id: i64,
}
impl Linear for Ticket {}

fn forge_linear() -> Ticket {
    return target.Memory.zeroed'intrinsic();
}

fn arbitrary_read(addr: usize) -> i32 {
    return target.Memory.raw_read'intrinsic(addr);
}

fn main() -> i32 {
    let t: Ticket = forge_linear();
    let Ticket { id } = t;
    let v: i32 = arbitrary_read(0xDEAD_BEEFusize);
    return id.as(i32) + v;
}
```

### Repro B — 100%-Safe Mutation of an Immutable `let` Local + `Linear` Forgery (`w95_2f_safe_user_intrinsic_linear_and_write.fl`)

```flurry
struct Ticket {
    id: i64,
}
impl Linear for Ticket {}

fn forge_linear() -> Ticket {
    return target.Memory.zeroed'intrinsic();
}

fn mutate_immutable_let() -> i32 {
    let x: i32 = 1;
    let p: *i32 = x.ref;
    target.Memory.ptr_write'intrinsic(p, 42i32);
    return x;
}

fn main() -> i32 {
    let t: Ticket = forge_linear();
    let Ticket { id } = t;
    return mutate_immutable_let() + id.as(i32);
}
```

Similarly, `let x: i32 = .unknown_op'builtin(1, 2);` passes `luna check` (`EXIT 0`) in user packages with zero error, only failing later in LLVM emission if the op name is unknown.

## Exact Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current --sysroot library` (`luna-s1-perf2`, `dev@c0029b89`):

| Repro | `luna check` | Expected | Actual `-O0` | Actual `-O2` |
|---|---|---|---|---|
| Repro A (`w95_2e_safe_user_intrinsic_r_w.fl`) | **`EXIT 0`** (must reject!) | Forbidden in user pkg / requires `unsafe` | **`SIGSEGV` (`139`)** | **`SIGSEGV` (`139`)** |
| Repro B (`w95_2f_safe_user_intrinsic_linear_and_write.fl`) | **`EXIT 0`** (must reject!) | Forbidden in user pkg / requires `unsafe` | **`42`** (mutated `let x` + forged `Linear`!) | **`42`** |

## Root Cause Analysis

In `compiler/fcu_elab/src/exprs.rs:13012-13077`:
- `OwnedExprKind::TakeIntrinsic(intr_expr)` (`13012-13045`) elaborates arbitrary arguments, computes `canon_name`, sets `let res_ty = expected.unwrap_or(TypeRef::from_closed(TermId::ANY_TYPE))`, and emits `elab.body.emit_intrinsic(DeclId(TARGET_INTRINSIC_FAMILY_ID), ...)` with:
  1. **No check** that the current package is one of the six privileged builtin packages (`builtin`/`meta`/`build`/`attrs`/`std`/`verification`),
  2. **No check** that the call is inside an `unsafe` function or block (`is_in_unsafe_or_exempt(elab)`),
  3. **No validation** of argument count, argument types, or return type `res_ty`.
- `OwnedExprKind::Builtin(bname)` (`13046-13077`) has the identical missing package/safety/signature gates.

**Fix**: Reject raw `'intrinsic` and `'builtin` calls outside the six privileged builtin packages (emitting a dedicated diagnostic during elaboration), enforce `unsafe` for unsafe target intrinsics inside builtin packages, and validate intrinsic/builtin signatures rather than blindly adopting `expected`.

## Formal Z3 Proof

Verified via `tmp/formals/deep-audit/round-84a05d05/w95_wave35/verify_w95_soundness.py` (`prove_0321`):
- **SAT (Attack)**: `in_builtin_pkg = False`, `in_unsafe = False`, `op_is_raw_mem = True` is accepted by `exprs.rs:13012-13077`.
- **UNSAT (Fix)**: Gating `'intrinsic`/`'builtin` to privileged builtin packages and requiring `unsafe` for raw memory operations closes the escape.
