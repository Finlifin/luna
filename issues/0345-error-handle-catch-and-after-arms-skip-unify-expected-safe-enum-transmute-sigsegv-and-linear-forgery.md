# Issue 0345 · `elaborate_error_handle_expr` (`expr! { ... }` / `after => ...`) never unifies catch-arm body types against `result_ty`, enabling 100%-safe universal enum transmute `SIGSEGV`, `Linear` forgery, and LLVM PHI ICEs

- **Severity**: Sev-0 (100%-safe universal type confusion / `SIGSEGV` at both `-O0` and `-O2`, 100%-safe `Linear` resource forgery, and LLVM pre-opt verifier ICEs)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `e8c9a978`. Originally: Open (reproduced on `luna-s1-astra4` / `dev@f9e2bf73`)
- **Affected Subsystem**: `compiler/fcu_elab/src/exprs.rs:8765-8771, 8980-9049, 9263-9271` (`elaborate_error_handle_expr`)
- **Authoritative Spec**:
  - `docs/algebraic-effect-and-delimited-continuation/error-handling.md`: error handler (`expr! { ... }` / `before` / `after`) catch arms that recover from an error must produce values whose type matches the success result type `T` (or a new error in the output error row).

---

## Root Cause Analysis

In [`compiler/fcu_elab/src/exprs.rs:8980-9049`](../compiler/fcu_elab/src/exprs.rs#L8980-L9049) (the `before`/`after` path) and [`compiler/fcu_elab/src/exprs.rs:9263-9271`](../compiler/fcu_elab/src/exprs.rs#L9263-L9271) (the ordinary `expr! { ... }` path), `elaborate_error_handle_expr` passes `Some(ok_ty)` as a contextual hint to `elaborate_expr` and runs `coerce_to_expected_wrapper`, **but discards the resulting arm type (`_body_ty`) and NEVER calls `unify_expected(elab, body_ty, result_ty, arm_span)`**:

```rust
// exprs.rs:8980-8984 (`after => ...`)
let (raw_post_e, raw_post_ty) =
    elaborate_expr(exec, elab, file, post.body, Some(ok_ty))?;
elab.locals.pop_scope();
let (post_body_e, _) =
    coerce_to_expected_wrapper(elab, raw_post_e, raw_post_ty, Some(ok_ty), range);

// exprs.rs:9263-9271 (ordinary `expr! { ... }` arms)
for (wrapped_pat, guard_e, raw_body_e, raw_body_ty) in raw_user_arms {
    let (body_e, _body_ty) =
        coerce_to_expected_wrapper(elab, raw_body_e, raw_body_ty, Some(result_ty), range);
    ir_arms.push(MatchArmRef {
        pattern: wrapped_pat,
        guard: guard_e,
        body: body_e,
    });
}
```

Because `elaborate_call_expr`, `LiteralConversion`, and empty `{}` do NOT self-unify their return type against `expected`, any catch arm (or `after =>` arm) returning a call `make_fake()`, a suffixed integer literal `0xDEAD_BEEFu64`, or `{}` completely bypasses type unification against `ok_ty` / `result_ty`:
1. When the arm's type has the **same LLVM representation** as `ok_ty` (e.g., `FakeEnum` vs `PtrEnum`, or `FakeTicket` vs `Linear Ticket`, or `u64` vs `i64`), the emitted LLVM PHI node passes the LLVM verifier at both `-O0` and `-O2`, yielding a **100%-safe universal transmute -> `SIGSEGV` at both `-O0` and `-O2`** and **100%-safe `Linear` resource forgery**!
2. When the LLVM types differ (e.g., `FakePtr` `{ i64 }` vs `RealPtr` `{ ptr }`, or `0xDEAD_BEEFu64` / `{}` vs `*i32`), `luna check` exits `0` and `luna build` crashes LLVM's pre-opt verifier (`PHI node operands are not the same type as the result!`).
3. Additionally, at `exprs.rs:8765-8771`, `!is_error_scrutinee` silently passes any non-error scrutinee straight through without checking whether it came from an eliminated empty error row `![] T`, accepting nonsensical `let x: i32 = 42; x! { MyErr.Boom => 0 }`.

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: 100%-Safe `SIGSEGV` at Both `-O0` and `-O2` via Enum Transmute (`w101_15f_err_handle_enum_sigsegv.fl`)
```flurry
enum MyErr {
    Boom,
}

enum PtrEnum {
    ptr(*i32),
    num(u64),
}

enum FakeEnum {
    raw(u64),
    num(u64),
}

fn make_fake_enum() -> FakeEnum {
    FakeEnum.raw(0xDEAD_BEEFu64)
}

fn fail_enum() -> !MyErr PtrEnum {
    error MyErr.Boom
}

fn main() -> i32 {
    let e: PtrEnum = fail_enum()! {
        MyErr.Boom => make_fake_enum(),
    };
    e match {
        PtrEnum.ptr(p) => p.*,
        PtrEnum.num(_) => 0,
    }
}
```
- **Expected**: Compile-time `E2202` type mismatch (`expected PtrEnum, found FakeEnum`).
- **Actual (`luna-s1-astra4`)**:
  - `luna check`: **exit 0** (zero diagnostics!)
  - `luna build --opt-level 0` & `--opt-level 2`: **both succeed (exit 0)**!
  - Native `-O0`: **exit 139 (`SIGSEGV`)**!
  - Native `-O2`: **exit 139 (`SIGSEGV`)**!

### Repro 2: 100%-Safe `Linear` Resource Forgery via Ordinary Catch & `after =>` (`w101_15b_err_handle_call_linear_forgery.fl` & `w101_15g_err_handle_after_linear.fl`)
```flurry
enum MyErr { Boom }
struct Ticket { code: i32 }
impl Linear for Ticket {}
struct FakeTicket { code: i32 }

fn make_fake_tok() -> FakeTicket { FakeTicket { code: 42 } }
fn consume(t: Ticket) -> i32 { let Ticket { code } = t; code }
fn fail_tok() -> !MyErr Ticket { error MyErr.Boom }

fn main() -> i32 {
    let tok: Ticket = fail_tok()! {
        MyErr.Boom => make_fake_tok(),  // also reproduces with: after => make_fake_tok(),
    };
    consume(tok)
}
```
- **Expected**: Compile-time `E2202` type mismatch (`expected Ticket, found FakeTicket`).
- **Actual (`luna-s1-astra4`)**:
  - Ordinary arm (`MyErr.Boom => make_fake_tok()`): **`CHECK=0 | B0=0 B2=0 | O0_RC=42 | O2_RC=42`**!
  - `after` arm (`after => make_fake_tok()`): **`CHECK=0 | B0=0 B2=0 | O0_RC=42 | O2_RC=42`**!

### Repro 3: LLVM PHI Verifier ICEs & Silent `u64`->`i64` Mismatch (`w101_10f`, `w101_11e`, `w101_12b`, `w101_15a`, `w101_15d`)
- `fail_ptr()! { MyErr.Boom => 0xDEAD_BEEFu64 }` / `fail_ptr()! { MyErr.Boom => {} }` / `fail_ptr()! { MyErr.Boom => make_fake() }` / `fail_ptr()! { after => make_fake() }`: **`CHECK=0`**, LLVM pre-opt verifier ICE: `PHI node operands are not the same type as the result!`.
- `fail_i64()! { MyErr.Boom => 42u64 }`: **`CHECK=0 | B0=0 B2=0 | O0_RC=42 | O2_RC=42`**.

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w101_wave41/verify_w101_soundness.py`:
- `0345`: **SAT** witness (`ok_ty=10, arm_ty=20, same_llvm_layout=True, arm_unified=False => transmute_succeeds=True`); **UNSAT** when every catch and `after` arm unifies against `result_ty`.

---

## Recommended Fix

In `compiler/fcu_elab/src/exprs.rs` (`elaborate_error_handle_expr`):
1. In the ordinary arm finalization loop (`9263-9271`), the `after =>` path (`8983-8985`), and the `before`-only final arms loop (`9042-9044`), call `unify_expected(elab, coerced_ty, target_ty, arm_body_span)?;` whenever `coerced_ty.core != TermId::NEVER` (and `!elab.undo.in_speculative_probe()`).
2. Check guard types in `before` / `after` arms (`8855`, `8917`, `8969`, `9028`) against `TermId::BOOL` just as ordinary arms already do at `9196`.
