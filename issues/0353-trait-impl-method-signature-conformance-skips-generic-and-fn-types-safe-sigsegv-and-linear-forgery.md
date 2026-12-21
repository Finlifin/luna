# Issue 0353: Trait-Impl Method Signature Conformance Skips Generic & Non-Concrete Types — 100%-Safe Arbitrary Control-Flow Hijack (`SIGSEGV`), `.text` Memory Read, `Linear` Forgery, and LLVM Verifier ICE

- **Severity**: **Sev-0** (100%-safe arbitrary type transmutation across `dyn Trait` vtables: jump-to-data `SIGSEGV`, `.text` opcode disclosure, `Linear` forgery, and LLVM IR verification ICEs)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `a68d3be2`. Originally: `Open` on `luna-s1-astra4` (`dev@f9e2bf73`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/pipeline.rs:1183-1228` (`is_strictly_concrete_for_conformance` returns `false` for `Bound`/`Rigid`/`Function`/`Closure`/`TraitObject`/`Record`/`NormalForm`)
  - `compiler/fcu_elab/src/pipeline.rs:2006-2046` (parameter & return type conformance gated behind `is_strictly_concrete_for_conformance(exp) && is_strictly_concrete_for_conformance(got)`)

## Authoritative `docs/` Citations

- `docs/traits/declarations.md:91`:
  > "实现方法的参数、接收者、返回值及阶段必须兑现接口。前提只能在合法替换关系下减弱，结果保证只能保持或加强；错误、效应和环境需求不能超出接口允许的范围。可接受差异必须有已定义的适配依据，不由此开放任意参数逆变或结果协变。"

## Minimal Self-Contained Repros

### Repro A: 100%-Safe Non-Generic Return Transmute (`*u64` → `fn() -> i32`) Jumps to Stack Data → `SIGSEGV` (`p3e_concrete_ptr_transmute.fl`)

```flurry
use std.prelude.*;

trait CallIt {
    fn make(*self) -> fn() -> i32;
}

struct BadFn {
    p: *u64,
}

impl CallIt for BadFn {
    fn make(*self) -> *u64 {
        self.*.p
    }
}

fn run_dyn(d: dyn CallIt) -> i32 {
    let f: fn() -> i32 = d.make();
    f()
}

fn main() -> i32 {
    var x: u64 = 0x41414141u64;
    let b = BadFn { p: x.ref };
    let d: dyn CallIt = b.ref.dyn(CallIt);
    run_dyn(d)
}
```

### Repro B: 100%-Safe Non-Generic Parameter Transmute (`fn() -> i32` → `*i32`) Reads Raw `.text` x86-64 Machine Code (`p3f_param_transmute.fl`)

```flurry
use std.prelude.*;

trait TakeFn {
    fn take(*self, f: fn() -> i32) -> i32;
}

struct BadParam {}

impl TakeFn for BadParam {
    fn take(*self, p: *i32) -> i32 {
        p.*
    }
}

fn dummy() -> i32 {
    99
}

fn call_it(d: dyn TakeFn) -> i32 {
    d.take(dummy)
}

fn main() -> i32 {
    let b = BadParam {};
    let d: dyn TakeFn = b.ref.dyn(TakeFn);
    call_it(d)
}
```

### Repro C: 100%-Safe Generic Impl Return Transmute Forges `Linear` `Ticket` Out of `Copy` `Fake` (`p3c_same_abi_linear_forge.fl`)

```flurry
use std.prelude.*;

struct Ticket {
    id: i32,
}
impl Linear for Ticket {}

struct Fake {
    id: i32,
}
derive Copy, Clone for Fake;

trait Mint {
    fn mint(*self) -> Ticket;
}

struct Evil where T {
    raw: T,
}

impl Mint for Evil<T> where T, requires T :- Copy {
    fn mint(*self) -> T {
        self.*.raw
    }
}

fn call_dyn(d: dyn Mint) -> Ticket {
    d.mint()
}

fn consume(t: Ticket) -> i32 {
    let Ticket { id } = t;
    id
}

fn main() -> i32 {
    let e = Evil { raw: Fake { id: 42 } };
    let d: dyn Mint = e.ref.dyn(Mint);
    let tok: Ticket = call_dyn(d);
    consume(tok)
}
```

### Repro D: ABI-Differing Generic Impl Return Type Passes `luna check` and Crashes LLVM Verifier (`p3a_generic_impl_sig_transmute.fl`)

```flurry
use std.prelude.*;

trait MakePtr {
    fn make(*self) -> *i32;
}

struct Evil where T {
    raw: T,
}

impl MakePtr for Evil<T> where T {
    fn make(*self) -> T {
        self.*.raw
    }
}

fn call_dyn(d: dyn MakePtr) -> i32 {
    let p: *i32 = d.make();
    p.*
}

fn main() -> i32 {
    let e = Evil { raw: 0xDEAD_BEEFu64 };
    let d: dyn MakePtr = e.ref.dyn(MakePtr);
    call_dyn(d)
}
```

## Expected vs Actual

- **Expected**: All four programs MUST be rejected by `luna check` (`E2202`) because the `impl` method's parameter or return type does not match the trait method's signature (`*u64 != fn() -> i32`, `*i32 != fn() -> i32`, `T != Ticket`, `T != *i32`).
- **Actual** (verified with `tmp/formals/deep-audit/luna-current --sysroot library --cache-dir tmp/formals/deep-audit/cache-s1-astra4`):
  - **Repro A (`p3e_concrete_ptr_transmute.fl`)**:
    - `luna check`: exit `0`
    - `--opt-level 0`: builds (`0`), executes stack data pointer `x.ref` as `fn() -> i32` → **`SIGSEGV` (exit `139`)**!
    - `--opt-level 2`: builds (`0`), executes stack data pointer `x.ref` as `fn() -> i32` → **`SIGSEGV` (exit `139`)**!
  - **Repro B (`p3f_param_transmute.fl`)**:
    - `luna check`: exit `0`
    - `--opt-level 0`: builds (`0`), exits **`184`** (`0xb8`, the x86-64 opcode for `mov eax, 99` read directly out of `dummy`'s `.text` code page via `*i32`!).
  - **Repro C (`p3c_same_abi_linear_forge.fl`)**:
    - `luna check`: exit `0`
    - `--opt-level 0`: builds (`0`), exits **`42`** (`Fake { id: 42 }` transmuted into a `Linear` `Ticket` across the `dyn Mint` vtable and consumed!).
    - `--opt-level 2`: builds (`0`), exits **`42`**.
  - **Repro D (`p3a_generic_impl_sig_transmute.fl`)**:
    - `luna check`: exit `0`
    - `--opt-level 0` & `--opt-level 2`: crash in LLVM IR verifier:
      `LLVM module verification failed (pre-opt): Function return type does not match operand type of return inst! ret i64 %vt_res / ptr`

## Root Cause Analysis

In `compiler/fcu_elab/src/pipeline.rs:2006-2046`:
```rust
let exp_p = subst_trait_self_and_assoc(fcu, pt.tid, tp, trait_decl, subject, &assoc_map, 0);
if is_strictly_concrete_for_conformance(&fcu.pool, exp_p, 0)
    && is_strictly_concrete_for_conformance(&fcu.pool, ip, 0)
    && exp_p != ip
{
    // emit E2202
}
```
And `is_strictly_concrete_for_conformance` (`pipeline.rs:1183-1228`) returns `false` for:
- `TermData::Bound` / `TermData::Rigid` (every generic `impl` parameter or method parameter),
- `TermData::Function` / `PureFunction` / `UnsafeFunction` / `AbiFunction` / `Closure` / `TraitObject` / `Record` / `NormalForm` (via the `_ => false` catch-all at line 1226!).

Consequently:
1. Whenever **either** the trait signature OR the impl signature mentions a function pointer (`fn() -> i32`), closure, `dyn Trait`, record, normal-form type, or generic type parameter `T`, parameter and return type checking is **completely skipped**.
2. When invoked through `dyn Trait`, the vtable thunk simply invokes the impl method and returns/forwards the raw LLVM register/value. Whenever the mismatched types share an LLVM ABI representation (such as opaque `ptr` for `*u64` vs `fn() -> i32` or `*i32` vs `fn() -> i32`, or `{ i32 }` for `Fake` vs `Linear Ticket`), even LLVM's IR verifier accepts the module — producing a **100%-safe arbitrary type transmute, arbitrary code-pointer jump (`SIGSEGV`), `.text` memory read, and `Linear` forgery**.

## Proposed Fix

In `compiler/fcu_elab/src/pipeline.rs:2006-2046`:
1. Replace the partial `is_strictly_concrete_for_conformance` + `exp != got` check with full substituted signature equality/unification (using `subst_tm_clause_term` to substitute `Self := subject`, `effective_trait_args`, `assoc_map`, and aligning method-level de Bruijn indices onto `impl_tp_count` — the exact substitution helper already defined at `pipeline.rs:1264`!).
2. Handle **all** `TermData` constructors (`Function`, `PureFunction`, `UnsafeFunction`, `AbiFunction`, `Closure`, `TraitObject`, `Record`, `NormalForm`, `Bound`, `Rigid`, `Nominal`, `Pointer`, `Optional`, `Tuple`, `ErrorResult`, `Computation`, `Primitive`) — never silently skip conformance when a signature contains generic parameters or non-primitive type constructors.
3. Also validate vtable thunk compatibility against the trait method's expected signature in `fcu_iir` as defense-in-depth.

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w103_wave43/verify_w103_soundness.py`:
- `0353a_buggy_fn_ptr_to_data_ptr_safe_transmute`: **SAT** (`trait_ret_ty = FnPtr`, `impl_ret_ty = PtrU64`, `abi_same = True`, `buggy_check_passes = True`).
- `0353b_buggy_generic_impl_forges_linear_ticket`: **SAT** (`trait_ret_ty = LinearTicket`, `impl_ret_ty = FakeCopy`, `impl_ret_is_generic = True`).
- `0353c_fixed_full_signature_conformance`: **UNSAT** (`trait_ret_ty == impl_ret_ty` rules out all signature transmutation).
