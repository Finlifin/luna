# Issue 0168: System V AMD64 C ABI Classification Ignores Remaining GP/SSE Register Budget, Splitting 2-Eightbyte Aggregates Across Registers and Stack — Live C FFI Data Corruption

- **Severity**: **Sev-0 (Live C FFI ABI Corruption & Uninitialized Register Reads When Interoperating with GCC/Clang)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `sound/fixes@77e1eeba` / `luna-s1-wave12` linked against `/usr/bin/clang`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/c_abi.rs`: `classify_physical_aggregate` (`L467–545`) & `classify_c_abi_type` (`L656`) — classifies each parameter in isolation without tracking remaining GP (`6`, or `5` when `sret` consumes `%rdi`) and SSE (`8`) registers!
  - `compiler/fcu_iir/src/llvm_emit.rs`: function signature emission (`L2114–2188`) and call-site lowering (`L3920–3990`) — unconditionally expands every `CAbiClass::Coerced` parameter into 2 separate scalar LLVM parameters!
- **Authoritative Spec Citations**:
  - System V Application Binary Interface AMD64 Architecture Processor Supplement (§3.2.3 Parameter Passing):
    > *"If there are no registers available for any eightbyte of an argument, the whole argument is passed on the stack. If registers have already been assigned for some eightbytes of such an argument, the assignments get reverted."*
  - `docs/ffi/` (`^attrs.abi(.c)` guarantees binary ABI compatibility with the platform C compiler).

---

## Summary

`c_abi.rs` classifies each `^attrs.abi(.c)` parameter independently without tracking the cumulative GP (`%rdi, %rsi, %rdx, %rcx, %r8, %r9` — 6 registers, minus 1 when hidden `sret` occupies `%rdi`) and SSE (`%xmm0..%xmm7` — 8 registers) register budget across the function signature.

Whenever a 2-eightbyte coerced aggregate (e.g., `TwoI64 { a: i64, b: i64 }`, `TwoF64 { a: f64, b: f64 }`, or mixed `Pair { a: i64, b: f64 }`) does not fit **completely** in the remaining registers:

1. **Real C compilers (Clang/GCC) follow System V AMD64 §3.2.3**: they pass the **entire** aggregate on the stack via `ptr byval(T)`, leaving any remaining single register (`%r9` or `%xmm7`) **unused** (available for subsequent scalar parameters like `p6: i64`!).
2. **Luna unconditionally flattens the aggregate into 2 separate LLVM scalar parameters** (`i64 %5, i64 %6` or `double %7, double %8`):
   - LLVM places the first half (`s.a`) in the last free register (`%r9` or `%xmm7`) and the second half (`s.b`) on the stack (`8(%rsp)`).
   - Every parameter from `s` onward is shifted and **corrupted** — reading uninitialized registers or the wrong parameter!

---

## Minimal Self-Contained Repro (Live Clang-Linked Proof on `luna-s1-wave12` / `77e1eeba`)

Flurry side (`tmp/formals/deep-audit/round-84a05d05/w43/fl_export_split.fl`):
```flurry
^attrs.abi(.c)
struct TwoI64 { a: i64, b: i64 }

^attrs.abi(.c)
struct TwoF64 { a: f64, b: f64 }

^attrs.abi(.c)
struct Big24 { a: u64, b: u64, c: u64 }

^attrs.abi(.c)
pub fn fl_gp_split(p0: i64, p1: i64, p2: i64, p3: i64, p4: i64, s: TwoI64, p6: i64) -> i64 {
    let _ = p0 + p1 + p2 + p3 + p4;
    s.a * 100i64 + s.b * 10i64 + p6
}

^attrs.abi(.c)
pub fn fl_sse_split(f0: f64, f1: f64, f2: f64, f3: f64, f4: f64, f5: f64, f6: f64, s: TwoF64) -> i64 {
    let _ = f0 + f1 + f2 + f3 + f4 + f5 + f6;
    s.a.as(i64) * 10i64 + s.b.as(i64)
}

^attrs.abi(.c)
pub fn fl_sret_gp_split(p0: i64, p1: i64, p2: i64, p3: i64, s: TwoI64) -> Big24 {
    let _ = p0 + p1 + p2 + p3;
    Big24 { a: s.a.as(u64), b: s.b.as(u64), c: 0u64 }
}
```

### Observed LLVM IR Mismatch (Clang vs Luna)
- **Clang (`c_split_reg.c`)**:
  ```llvm
  define i64 @c_take_split(i64 %0, i64 %1, i64 %2, i64 %3, i64 %4, ptr byval(%struct.TwoI64) align 8 %5)
  ```
- **Luna (`fl_export_split.fl`)**:
  ```llvm
  define i64 @fl_gp_split(i64 %0, i64 %1, i64 %2, i64 %3, i64 %4, i64 %5, i64 %6, i64 %7)
  define i64 @fl_sse_split(double %0, double %1, double %2, double %3, double %4, double %5, double %6, double %7, double %8)
  define void @fl_sret_gp_split(ptr noalias sret({ i64, i64, i64 }) %0, i64 %1, i64 %2, i64 %3, i64 %4, i64 %5, i64 %6)
  ```

### Observed Live Execution (`c_driver.c` compiled with `clang`, linked against `fl_export_split.o`)
```text
fl_gp_split:   expected=427   actual=742
fl_sse_split:  expected=42    actual=4
fl_sret_split: expected=(4,2) actual=(4,4)
test_c_abi exit=99
```
- In `fl_gp_split(1,2,3,4,5, {4,2}, 7)`: C puts `7` in `%r9` and `{4,2}` at `[rsp+8], [rsp+16]`; Luna reads `%r9` as `s.a=7`, `[rsp+8]` as `s.b=4`, `[rsp+16]` as `p6=2` -> **`742`** instead of **`427`**!
- In `fl_sse_split(1..7, {4.0, 2.0})`: Luna reads uninitialized `%xmm7` (`0.0`) as `s.a` and `[rsp+8]` (`4.0`) as `s.b` -> **`4`** instead of **`42`**!
- In `fl_sret_gp_split(1..4, {4,2})`: hidden `sret` consumes `%rdi`, leaving only `%r9`; Luna reads garbage `%r9` as `s.a` and `[rsp+8]` (`4`) as `s.b` -> **`(4, 4)`** instead of **`(4, 2)`**!

*(Secondary note: For `struct F32F64 { a: f32, b: f64 }` (16B with 4B padding in eightbyte 0), `c_abi.rs:527–531` also checks `rem <= 4` on `total_size` instead of the max live byte offset inside that eightbyte, emitting `double` instead of Clang's `float` for eightbyte 0. Worth aligning in the same pass.)*

---

## Z3 Formal Proof

Verified by `tmp/formals/deep-audit/round-84a05d05/w43/verify_0168_sysv_abi.py`:
- **`[0168-GP-SPLIT]`**, **`[0168-SSE-SPLIT]`**, **`[0168-MIXED-SPLIT]`**: SAT counterexamples proving Luna diverges from SysV AMD64 §3.2.3 on GP exhaustion, SSE exhaustion, and mixed `{ i64, f64 }` partial exhaustion.
- **`[0168-FIX]`**: UNSAT once signature classification tracks `(gp_rem, sse_rem)` statefully.

---

## Recommended Fix

1. **Add stateful signature-level C ABI classification in `compiler/fcu_iir/src/c_abi.rs`**:
   - Introduce `classify_c_abi_signature(fcu, target_triple, call_conv, param_terms, ret_term) -> (CAbiClass, Vec<CAbiClass>)`.
   - For `CAbiTarget::SysVAmd64`:
     - Initialize `gp_rem: usize = if matches!(ret_class, CAbiClass::Indirect { .. }) { 5 } else { 6 }`, `sse_rem: usize = 8`.
     - For each parameter in order:
       - Direct scalar integer/pointer/enum: `gp_rem = gp_rem.saturating_sub(need_gp)` (`1`, or `2` for `i128`/`u128` — note `i128` also spills if `gp_rem < 2`!).
       - Direct scalar float/vector: `sse_rem = sse_rem.saturating_sub(1)`.
       - `CAbiClass::Coerced { parts, size, align }`: count `(need_gp, need_sse)` across `parts`. If `need_gp <= gp_rem && need_sse <= sse_rem`, keep `Coerced` and decrement `gp_rem -= need_gp; sse_rem -= need_sse;`. **Otherwise, downgrade to `CAbiClass::Indirect { size, align, byval: true }` WITHOUT decrementing `gp_rem`/`sse_rem`!**
       - `CAbiClass::Indirect { byval: true, .. }`: passes on stack, consumes `0` GP and `0` SSE registers!
   - Also check `CAbiTarget::Aapcs64` (`8` GP `x0..x7` + `8` FP `v0..v7`, all-or-nothing HFA / 2-GP composite spilling).
2. **Use `classify_c_abi_signature` at all 3 sites in `compiler/fcu_iir/src/llvm_emit.rs`**:
   - Defined `^attrs.abi(.c)` function emission (`L2114–2188`)
   - Direct `extern "C"` / `^attrs.abi(.c)` call sites (`L3920–3990`)
   - Indirect `^attrs.abi(.c) fn(...)` function-pointer call sites!
3. Add unit tests in `fcu_iir` (`c_abi.rs`) verifying `fl_gp_split`, `fl_sse_split`, `fl_sret_gp_split`, and mixed `{ i64, f64 }`, plus an E2E C-interop test in `compiler/luna/tests/`.
