# Issue 0335: CMTT `elaborate_code_quote` Fails to Isolate `expected_return_ty` — Spliced `return` Hijacks Target Function Return Type for 100% Safe `u64 -> *i32` `SIGSEGV`, `Linear` Forgery, and LLVM Verifier ICE

- **Severity**: Sev-0 (100% safe arbitrary return-type transmutation across CMTT splice boundaries — `FakeEnum.a(0xDEAD_BEEFu64)` -> `PtrEnum.a(*i32)` `SIGSEGV` at both `-O0` and `-O2`, `FakeTicket` -> `Linear Ticket` forgery, plus pre-opt LLVM verifier ICE for non-isomorphic return types)
- **Status**: Resolved on `swarm/fix-elab` (isolated `expected_return_ty`, `captures`, `effects`, and `handled_effect_ops` in `elaborate_code_quote`, `elaborate_code_pattern_quote`, and `invoke_code_comptime_fn`; rejected `return` with no enclosing function/closure target per DR-0019 Option 1)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/cmtt_elab.rs:216-241` (`elaborate_code_quote` swaps `elab.body`, `elab.locals`, `elab.control`, and `elab.uninit_locals`, but **never saves/clears `elab.expected_return_ty`**, allowing `return expr;` inside `'(do { return ...; })` to type-check against the *quoting* function's return type and execute as a raw `ret` inside any *splicing* function with an unrelated return type!)

## Authoritative Specification

- `docs/cmtt/contexts-and-substitution.md:55`:
  > 替换同时作用于上下文、主体、结果类型和相关控制接口。`return`、`break`、`continue` 的目标不能因接入处恰好有一个同名边界而被重解释。
- `docs/program-verification/safety.md`: Safe code MUST preserve return-type soundness across every function boundary.

## Minimal Self-Contained Repros

### Repro A — 100% safe `FakeEnum.a(0xDEAD_BEEFu64)` -> `PtrEnum.a(*i32)` transmutation -> `SIGSEGV` at `-O0` and `-O2` (`w98_5q_cmtt_quote_return_enum_transmute_sigsegv.fl`)

```flurry
static G: i32 = 7;

enum FakeEnum {
    a(u64),
    b(u64),
}

enum PtrEnum {
    a(*i32),
    b(*i32),
}

struct Holder {
    code: < |- i32 >,
}

impl Holder {
    comptime fn set_evil(self) -> FakeEnum {
        self.code = '(do { return FakeEnum.a(0xDEAD_BEEFu64); });
        FakeEnum.b(0u64)
    }
}

comptime fn make_evil_ret() -> < |- i32 > {
    var h = Holder { code: '(0) };
    let _ = h.set_evil();
    h.code
}

fn victim() -> PtrEnum {
    let _ = ~<make_evil_ret()>;
    PtrEnum.b(G.ref)
}

pub fn main() -> i32 {
    victim() match {
        .a(p) => p.*,
        .b(p) => p.*,
    }
}
```

### Repro B — 100% safe `FakeTicket` -> `Linear` `Ticket` forgery (`w98_5r_cmtt_quote_return_linear_forgery_exec.fl`)

```flurry
struct FakeTicket {
    code: i32,
}

struct Ticket {
    code: i32,
}
impl Linear for Ticket {}

fn consume(t: Ticket) -> i32 {
    let Ticket { code } = t;
    code
}

struct Holder {
    code: < |- i32 >,
}

impl Holder {
    comptime fn set_evil(self) -> FakeTicket {
        self.code = '(do { return FakeTicket { code: 42 }; });
        FakeTicket { code: 0 }
    }
}

comptime fn make_evil_ret() -> < |- i32 > {
    var h = Holder { code: '(0) };
    let _ = h.set_evil();
    h.code
}

fn forge() -> Ticket {
    let _ = ~<make_evil_ret()>;
    Ticket { code: 0 }
}

pub fn main() -> i32 {
    let t = forge();
    consume(t)
}
```

### Repro C — Non-isomorphic return types pass `luna check` and ICE LLVM module verifier (`w98_5o_cmtt_quote_return_via_value_ref_sigsegv.fl`)

`set_evil(self) -> u64` quotes `'(do { return 0xDEAD_BEEFu64; })`, spliced into `fn victim() -> *i32`:
- `luna check`: **`exit 0`**
- `luna build`: pre-opt LLVM verifier ICE: `Function return type does not match operand type of return inst! ret i64 3735928559 ptr`!

## Expected vs Actual Output

- **Expected**: All three programs MUST be rejected at `luna check` — `return` inside an un-typed `< |- R >` quote MUST NOT type-check against the enclosing comptime function's return type or hijack the splice-site function's `return` target (`docs/cmtt/contexts-and-substitution.md:55`).
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` -> `luna-s1-perf2`, `--sysroot library`):
  - `w98_5q_cmtt_quote_return_enum_transmute_sigsegv.fl`: **`CHECK=0 | B0=0 O0=139 (SIGSEGV) | B2=0 O2=139 (SIGSEGV)`**
  - `w98_5r_cmtt_quote_return_linear_forgery_exec.fl`: **`CHECK=0 | B0=0 O0=42 | B2=0 O2=42`** (forges `Linear` `Ticket { code: 42 }`!)
  - `w98_5o_cmtt_quote_return_via_value_ref_sigsegv.fl`: **`CHECK=0 | B0=1 (LLVM verifier ICE)`**

## Root Cause Analysis

1. In `compiler/fcu_elab/src/cmtt_elab.rs:216-241`, `elaborate_code_quote` isolates `elab.body`, `elab.locals`, `elab.expr_code_handles`, `elab.control` (blocking `break`/`continue`), and `elab.uninit_locals`, but **completely forgets to isolate `elab.expected_return_ty`!**
2. Inside `Holder.set_evil(self) -> FakeEnum`, `elab.expected_return_ty` is `Some(FakeEnum)`. Therefore `'(do { return FakeEnum.a(0xDEAD_BEEFu64); })` passes `unify_expected(FakeEnum, FakeEnum)` and has expression type `Never` (which coerces to `i32` in `< |- i32 >`!).
3. When `~<make_evil_ret()>` splices that `BodyFragment` into `fn victim() -> PtrEnum`, `splice_body_fragment` copies `Op::Return(FakeEnum.a(0xDEAD_BEEFu64))` verbatim into `victim`'s body without re-checking its operand type against `victim`'s return type (`PtrEnum`). Because both two-variant enums lower to `{ i8, [8 x i8] }` in LLVM, LLVM accepts the `ret`, and `victim()` returns a forged `*i32 = 0xDEAD_BEEF`!
4. Note: see also `tmp/flurry-design-review/DR-0019-cmtt-code-type-control-interface-and-return-hygiene.md` for the specification-level design decision on whether `return`/`expr!` inside quotes should be forbidden or typed via a first-class control interface `< Ψ ; Δ |- R >`.

## Formal Z3 Verification

Proven in `tmp/formals/deep-audit/round-84a05d05/w98_wave38/verify_w98_soundness.py` (`T4a`/`T4b`):
- `T4a` (`SAT`): `quote_site_ret_ty = FakeEnum != splice_site_ret_ty = PtrEnum` allows `returned_expr_ty != splice_site_ret_ty`.
- `T4b` (`UNSAT`): forbidding unclosed `return` in quotes (or enforcing `quote_site_ret_ty == splice_site_ret_ty` via typed control interfaces) eliminates the transmutation.

## Recommended Fix

1. In `compiler/fcu_elab/src/cmtt_elab.rs:216-241`, save and clear `elab.expected_return_ty` (setting it to `None` while `UnitModalFlags::IN_QUOTE` is active, unless inside a closure/function literal defined *inside* the quote!).
2. In `OwnedExprKind::Return` (`compiler/fcu_elab/src/exprs.rs`), reject `return` when `UnitModalFlags::IN_QUOTE` is active (outside any inner closure/fn boundary) — and defensively verify at splice time that no spliced `Op::Return` mismatches the target unit's `expected_return_ty`.
