# Issue 0080: Bodyless External C ABI Declarations (`^attrs.abi(.c) fn ...;`) Are Treated as `Safe` (and Trusted `pure`) — Arbitrary C FFI Callable Without `unsafe`

- **Severity**: Critical (Sev-0 Complete Safety & Purity Boundary Bypass)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `dev@84a05d05`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/sigs.rs` (`L1031–1059`: `safety_level` and `PureFunction` wrapping ignore whether the function is an external bodyless FFI declaration)
  - `compiler/fcu_elab/src/exprs.rs` (`L13242–13250`: call-site `unsafe` check relies only on `sig_data.safety_level` / `DeclFlags::IS_UNSAFE`)
  - `library/std/process/command.fl` (`L37–89`: `mod posix_c` declares raw C functions `fork`, `execvp`, `pipe`, `dup2`, `open`, `close`, `read`, `write`, `kill`, `setenv`, `clearenv`, `_exit` as safe `^attrs.abi(.c) pub fn`)
- **Authoritative Spec Citations**:
  - `docs/program-verification/safety.md` (FFI / C interoperability requires `unsafe`; `safe` and `pure` functions cannot invoke unverified foreign C symbols without an `unsafe` boundary)
  - `docs/resource-management/runtime-purity.md` (`pure` functions must have verified purity guarantees)

---

## Summary

In Flurry, external C ABI symbols are declared via bodyless `^attrs.abi(.c) fn name(...) -> ...;` declarations (e.g. `library/std/process/command.fl:37–89`). However, in `compiler/fcu_elab/src/sigs.rs:1031–1059`:

```rust
let safety_level = if fn_sig.modifiers.is_unsafe {
    SafetyLevel::Unsafe
} else if fn_sig.modifiers.is_verified {
    SafetyLevel::Verified
} else {
    SafetyLevel::Safe
};
```

Because `sigs.rs` checks **only** the explicit `unsafe` modifier and does **not** check whether the declaration is an unverified bodyless external FFI symbol:
1. **Any safe Flurry function** (zero `unsafe` blocks anywhere in the program!) can declare `^attrs.abi(.c) fn memset(dst: usize, val: i32, n: usize) -> usize;` (or `free`, `memcpy`, `strcpy`, `system`, etc.) and call `memset(0x1234usize, 0i32, 8usize)` directly → **`luna check` exits `0`**, native execution immediately crashes with **`SIGSEGV` (`rc=139`)** at both `--opt-level 0` and `--opt-level 2`!
2. Even worse, adding `pure` (`^attrs.abi(.c) pure fn memset(...);`) is accepted with **zero verification** and allows calling arbitrary memory-corrupting C functions directly from inside **`pure fn`** (and `verified fn`!) without `unsafe`!

---

## Minimal Self-Contained Repros

### Repro 1: Safe Call to Arbitrary External C `memset(0x1234, 0, 8)`
File: `tmp/formals/deep-audit/round-84a05d05/w7_probes/abi_c_extern_safe_call_bypass.fl`
```flurry
^attrs.abi(.c)
fn memset(dst: usize, val: i32, n: usize) -> usize;

pub fn main() -> i32 {
    let _ = memset(0x1234usize, 0i32, 8usize);
    0i32
}
```

### Repro 2: Calling Arbitrary External C `memset(0x1234, 0, 8)` Inside `pure fn`
File: `tmp/formals/deep-audit/round-84a05d05/w7_probes/abi_c_extern_in_pure_fn.fl`
```flurry
^attrs.abi(.c)
pure fn memset(dst: usize, val: i32, n: usize) -> usize;

pure fn fake_pure() -> i32 {
    let _ = memset(0x1234usize, 0i32, 8usize);
    0i32
}

pub fn main() -> i32 {
    fake_pure()
}
```

### Formal Z3 Counterexample
Script: `tmp/formals/deep-audit/round-84a05d05/verify_w7_soundness.py`
```text
[Issue 0080: Bodyless extern C FFI callable in safe/pure code] sat [explicit_unsafe_kw = False,
 has_body = False,
 callee_verified_by_luna = False,
 has_abi_c = True,
 safety_level_is_unsafe = False]
```

---

## Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current` (`dev@84a05d05`) and clean sysroot `tmp/formals/deep-audit/round-84a05d05/library`:

- **Expected**:
  - Bodyless external FFI declarations (`^attrs.abi(...) fn ...;` without a body) MUST require `unsafe` at declaration and/or unconditionally carry `SafetyLevel::Unsafe` so calling them from safe code (and `pure fn`) is rejected unless wrapped in an `unsafe` block / function.
- **Actual**:
  - Repro 1 (`abi_c_extern_safe_call_bypass.fl`): `luna check` exits **`0`**; `run O0`: **`SIGSEGV` (`rc=139`)**; `run O2`: **`SIGSEGV` (`rc=139`)**.
  - Repro 2 (`abi_c_extern_in_pure_fn.fl`): `luna check` exits **`0`**; `run O0`: **`SIGSEGV` (`rc=139`)**; `run O2`: **`SIGSEGV` (`rc=139`)**.

---

## Root Cause & Recommended Fix

1. **Compiler (`compiler/fcu_elab/src/sigs.rs`, `ingest.rs`, `exprs.rs`)**:
   - Mark every bodyless non-trait, non-intrinsic external function declaration (e.g. `^attrs.abi(...) fn ...;` with no body) as `SafetyLevel::Unsafe` + `DeclFlags::IS_UNSAFE` (and reject unverified `pure`/`verified` modifiers on bodyless extern FFI declarations unless explicitly paired with `unsafe` and treated as `unsafe` at call sites!).
   - Also check `sigs.rs:1031–1044`: `if is_pure { PureFunction } else if is_unsafe { UnsafeFunction }` drops `UnsafeFunction` from `sig_term` whenever both `pure` and `unsafe` are set; ensure `UnsafeFunction` is never masked by `PureFunction` when forming function pointer types or checking indirect calls.
2. **Standard library (`library/std/process/command.fl`, etc.)**:
   - Audit all bodyless `^attrs.abi(.c)` declarations across `library/` (such as `command.fl:37–89`) and mark them `unsafe fn`, wrapping their internal call sites in `unsafe { ... }` blocks with explicit safety preconditions.
