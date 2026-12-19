# Issue 0340 · `OptionSome` (`v?`), `OptionNull` (`null`), `ErrorOk` (`v!`), and `ErrorErr` (`error ...`) patterns skip scrutinee type & error-row membership checks, causing 100%-safe `SIGSEGV`, silent `Linear` leak, skipped `Drop`, LLVM verifier ICEs, and wrong-error-type matching

- **Severity**: Sev-0 (100%-safe memory corruption / `SIGSEGV` at `-O0` & UB at `-O2`, silent `Linear` resource leak, silent `Drop` skip, wrong error-row arm matching, and LLVM pre-opt verifier ICEs)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `e8c9a978`. Originally: Open (reproduced on `luna-s1-astra4` / `dev@f9e2bf73` and `luna-s1-perf2` / `dev@c0029b89`)
- **Affected Subsystem**: `compiler/fcu_elab/src/patterns.rs:480-706` (`OwnedPatternKind::OptionNull`, `OptionSome`, `ErrorOk`, `ErrorErr`)
- **Authoritative Spec**:
  - `docs/control-flow/pattern-matching/index.md` §Intro (L7): "`pat?` 对偶于 option 的消除/传播，`pat!` 对偶于错误成功值一侧，`error pat` 对偶于 `error expr` 构造。"
  - `docs/resource-management/once-clone-copy.md` §Linear (L111): "未消费离开作用域、条件分支仅一侧消费、用 `_` 或 `...` 丢弃、表达式语句丢弃返回值、以及覆写存活线性变量均在编译期以 `E7409` 拒绝。"
  - `docs/resource-management/drop-elaboration.md` §正式定义 (L20-34): values leaving scope must execute their `Drop.drop` cleanup in reverse declaration order unless ownership was genuinely transferred.

---

## Root Cause Analysis

In [`compiler/fcu_elab/src/patterns.rs:480-706`](../compiler/fcu_elab/src/patterns.rs#L480-L706), all four optional/error pattern elaborators fail to validate that `scrutinee_ty` actually has the required wrapper type (`Optional(_)` or `ErrorResult`/`DeferredErrorResult`), and `ErrorErr` fails to validate that a named error pattern belongs to the scrutinee's error row:

1. **`OwnedPatternKind::OptionNull` (`patterns.rs:480-484`)**:
   ```rust
   OwnedPatternKind::OptionNull => Ok(ElabPattern {
       pat_id: elab.body.pat_optional_absent(span),
       pa_pat: PaPattern::OptionalNull,
       structural_exact: matches!(elab.pool().view(scrutinee_ty.core), TermData::Optional(_)),
   }),
   ```
   Sets `structural_exact = false` on non-`Optional` scrutinees but **never emits a type error**. While `match` arms happen to trigger `pattern_automata` (`E2304`), `let null = f else { ... };` bypasses `pattern_automata` completely.

2. **`OwnedPatternKind::OptionSome` (`patterns.rs:485-508`)**:
   ```rust
   let inner_ty = match elab.pool().view(scrutinee_ty.core) {
       TermData::Optional(inner) => TypeRef::new(inner, scrutinee_ty.env),
       TermData::Pointer(pointee) => match elab.pool().view(pointee) {
           TermData::Optional(inner) => ...,
           _ => scrutinee_ty,
       },
       _ => scrutinee_ty,
   };
   ```
   When `scrutinee_ty` is NOT `?T` (e.g. `struct FakeOpt { present: bool, ptr: *i32 }`), `inner_ty` silently defaults to `scrutinee_ty` (`FakeOpt`, 16 bytes) and emits `pat_optional_present`. In `fcu_iir` / LLVM codegen, `pat_optional_present` extracts field `0` (`i1`) as the presence flag and field `1` (`ptr`, 8 bytes) as the payload, storing the 8-byte `ptr` into bytes `0..7` of `%local_2 = alloca { i1, ptr }` (16 bytes) — leaving bytes `8..15` (`v.ptr`) **uninitialized stack garbage**, which then passes the LLVM verifier and **segfaults on `v.ptr.*`**!
   Conversely, when `present == false`, control takes the `else` branch while `fcu_verify::affine_cleanup` assumes an absent `Optional` carries no live payload — **silently leaking any `Linear` field and skipping `Drop.drop` on any `Drop` field inside `FakeOpt`**!

3. **`OwnedPatternKind::ErrorOk` (`patterns.rs:509-531`)**:
   ```rust
   let ok_ty = match elab.pool().view(scrutinee_ty.core) {
       TermData::ErrorResult { result, .. }
       | TermData::DeferredErrorResult { result, .. } => TypeRef::new(result, scrutinee_ty.env),
       _ => scrutinee_ty,
   };
   ```
   Never rejects non-`ErrorResult` scrutinees (`let v! = 42 else { return 1; };` and `let v! = FakeRes { ... } else { ... };` both pass `luna check` and compile cleanly).

4. **`OwnedPatternKind::ErrorErr` (`patterns.rs:532-706`)**:
   - When `scrutinee_ty` is not an `ErrorResult`, `err_list` is empty and `inner_ty` silently becomes `TermId::ANY_TYPE` (`patterns.rs:676`), crashing LLVM's pre-opt verifier on `let error MyErr.Boom(p) = 0xDEAD_BEEFu64 else { ... }; p.*`.
   - When `err_list.len() == 1` (`patterns.rs:662`), `matched_err` unconditionally selects `err_list[0]` without checking whether the pattern's error type matches `err_list[0]`!
   - When `err_list.len() > 1` (`patterns.rs:660`), if the pattern's error type is NOT in `err_list`, `.or_else(|| err_list.first().copied())` **silently falls back to `err_list[0]`**! Thus `error UnrelatedErr.Boom(x)` against `![ErrA, ErrB] i32` passes `luna check` and silently matches `err_list[0]` at runtime.

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: 100%-Safe `SIGSEGV` via `let v? = FakeOpt` Partial Store (`w100_3d_opt_fake_struct.fl`)
```flurry
struct FakeOpt {
    present: bool,
    ptr: *i32,
}

fn main() -> i32 {
    let x: i32 = 42;
    let f = FakeOpt { present: true, ptr: x.ref };
    let v? = f else { return 0; };
    v.ptr.*
}
```
- **Expected**: Compile-time type error (`FakeOpt` is not an optional type `?T`).
- **Actual (`luna-s1-perf2`)**:
  - `luna check`: **exit 0** (zero diagnostics!)
  - `luna build --opt-level 0` & `--opt-level 2`: **both succeed (exit 0)**!
  - Native `-O0`: **exit 139 (`SIGSEGV`)**!
  - Native `-O2`: **exit 232** (UB from uninitialized stack read)!
  - Relevant LLVM IR (`luna dump --emit llvm`):
    ```llvm
    %local_2 = alloca { i1, ptr }, align 8
    ...
    opt_some_ok_2:
      %opt_pay = extractvalue { i1, ptr } %load_1, 1
      store ptr %opt_pay, ptr %local_2, align 8     ; writes bytes 0..7 only!
      br label %letpat_ok_1
    letpat_ok_1:
      %load_2 = load { i1, ptr }, ptr %local_2, align 8
      %fld = extractvalue { i1, ptr } %load_2, 1    ; loads UNINIT bytes 8..15!
      %ptr_load = load i32, ptr %fld, align 4       ; SIGSEGV!
    ```

### Repro 2: Silent `Linear` Leak via `let v? = FakeOpt` & `let null = FakeOpt` (`w100_4g_opt_fake_linear.fl` / `w100_5i_opt_null_leak_linear.fl`)
```flurry
struct Ticket {
    code: i32,
}
impl Linear for Ticket {}

struct FakeOpt {
    present: bool,
    t: Ticket,
}

fn main() -> i32 {
    let f = FakeOpt { present: false, t: Ticket { code: 42 } };
    let v? = f else { return 7; };
    let FakeOpt { present: _, t } = v;
    let Ticket { code } = t;
    code
}
```
- **Expected**: Compile-time type error (`FakeOpt` is not `?T`), and `Ticket` (`Linear`) must never be silently leaked.
- **Actual**:
  - On `luna-s1-perf2` (`dev@c0029b89`): `CHECK=0 | B0=0 B2=0 | O0_RC=7 | O2_RC=7` (`Ticket` silently leaked for both `let v? = f` and `let null = f`).
  - On `luna-s1-astra4` (`dev@f9e2bf73`): `E7409` now catches the `Linear` else-branch discard, **but** `OptionSome`/`OptionNull` STILL fail to reject non-`Optional` scrutinees (so Repro 1 `SIGSEGV`, Repro 3 silent `Drop` skip, Repro 4 wrong error-type match, and Repro 5 `ErrorOk` / LLVM ICEs all still reproduce on `luna-s1-astra4`).

### Repro 3: Silent `Drop.drop` Skip via `let v? = FakeOpt` (`w100_5o_opt_fake_skip_drop.fl`)
```flurry
struct Guard {
    out: *i32,
}

impl Drop for Guard {
    fn drop(*self) -> void {
        let p: *i32 = self.*.out;
        p.* = p.* + 42;
    }
}

struct FakeOpt {
    present: bool,
    g: Guard,
}

fn main() -> i32 {
    var dropped: i32 = 0;
    do {
        let f = FakeOpt { present: false, g: Guard { out: dropped.ref } };
        let v? = f else { return dropped; };
        let _ = v;
    };
    dropped
}
```
- **Expected**: Compile-time type error (and if `f` leaves scope, `Guard.drop` must add `42`).
- **Actual (`luna-s1-perf2`)**: `CHECK=0 | B0=0 B2=0 | O0_RC=0 | O2_RC=0` (`Guard.drop` NEVER executes!).

### Repro 4: Wrong Error-Type Pattern Matches Unrelated Error Row (`w100_3d2_err_wrong_type.fl` & `w100_5n_err_multi_fallback_false.fl`)
```flurry
enum ErrA { Boom(i32) }
enum ErrB { Boom(i32) }
enum UnrelatedErr { Boom(i32) }

fn fail_ab(flag: bool) -> ![ErrA, ErrB] i32 {
    if flag { error ErrA.Boom(42) } else { error ErrB.Boom(7) }
}

fn main() -> i32 {
    fail_ab(false) match {
        v! => v,
        error UnrelatedErr.Boom(x) => x,
        error _ => 99,
    }
}
```
- **Expected**: Compile-time type error (`UnrelatedErr` is not in error row `![ErrA, ErrB]`).
- **Actual (`luna-s1-perf2`)**: `CHECK=0 | B0=0 B2=0 | O0_RC=7 | O2_RC=7` (`error UnrelatedErr.Boom(x)` silently matches `ErrB.Boom(7)`! Single-error `fail_a() -> !ErrA i32` matched with `error ErrB.Boom(x)` likewise passes `CHECK=0` and returns `42`).

### Repro 5: `ErrorOk` on Non-Error & LLVM Verifier ICEs on Scalar Scrutinees
- `let v! = 42 else { return 1; }; v`: `CHECK=0 | O0_RC=42 | O2_RC=42`.
- `let v? = 42u64 else { return 1; };`: `CHECK=0`, LLVM pre-opt verifier ICE: `Branch condition is not 'i1' type! br i64 %load_0`.
- `let error MyErr.Boom(p) = 0xDEAD_BEEFu64 else { return 0; }; p.*`: `CHECK=0`, LLVM pre-opt verifier ICE: `Load operand must be a pointer`.

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w100_wave40/verify_w100_soundness.py`:
- `0340-A`: **SAT** witness (`scrut_size=16, payload_store_bytes=8, ptr_field_off=8 => uninit_deref=True`); **UNSAT** when `OptionSome` enforces `Optional<T>` so `local_alloc_bytes == payload_store_bytes`.
- `0340-B`: **SAT** witness (`is_opt=False, tag_present=False, holds_linear_when_false=True => linear_leaked=True`); **UNSAT** when `OptionSome`/`OptionNull` reject non-`Optional` scrutinees.
- `0340-C`: **SAT** witness (`err_row=[1, 2], pat_err_ty=99 => matched_err=1 != pat_err_ty`); **UNSAT** when `ErrorErr` enforces `pat_err_ty in err_row`.

---

## Recommended Fix

In `compiler/fcu_elab/src/patterns.rs`:
1. **`OptionNull` & `OptionSome` (`480-508`)**: Reject any non-symbolic, concrete `scrutinee_ty` that is neither `TermData::Optional(_)` nor `TermData::Pointer(Optional(_))` with `E2202` (unless in a speculative probe).
2. **`ErrorOk` & `ErrorErr` (`509-706`)**: Reject any concrete `scrutinee_ty` that is not `ErrorResult` / `DeferredErrorResult` (or pointer to one) with `E2202`.
3. **`ErrorErr` (`544-663`)**: For any non-catch-all error pattern with an explicit error type head (`owner_decl` or `pat_head_name`), ALWAYS verify membership in `err_list` (even when `err_list.len() == 1`) and emit `E2202` instead of falling back to `err_list.first()`.
