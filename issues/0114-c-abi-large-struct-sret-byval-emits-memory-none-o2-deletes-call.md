# Issue 0114: `^attrs.abi(.c)` Large Struct (>16B) `sret`/`byval` Functions Emit LLVM `memory(none)`, Causing `-O2` to Delete the Call and Return Uninitialized Stack Garbage (`O0=42 | O2=232`)

- **Severity**: Sev-0 (Catastrophic O0-vs-O2 miscompilation & uninitialized stack read on EVERY pure/side-effect-free `^attrs.abi(.c)` function returning a >16-byte struct via `sret` or taking >16-byte structs via `byval`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open on `dev@84a05d05` and verified open on `luna-s1-w34` (`sound/fixes@24530a89`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/llvm_emit.rs:3493-3498` (`attach_certified_fn_attrs` emits `LlvmMemoryAttr::from_memory_effect(b.memory_effect)` without accounting for hidden C ABI `sret` writes or `byval` reads!)

## Authoritative Specification

- `docs/ffi/` & `docs/resource-management/memory-effects.md`:
  - `^attrs.abi(.c)` functions returning/accepting C structs >16 bytes on x86-64 SysV ABI are lowered using LLVM `ptr noalias sret(T)` (caller-allocated return slot written by callee) and `ptr byval(T)` (caller-allocated argument slot read by callee).
  - By LLVM LangRef, a function that stores to a `ptr sret` parameter writes argument memory (`memory(argmem: write)` / `memory(argmem: readwrite)`), and a function that loads from a `ptr byval` parameter reads argument memory (`memory(argmem: read)`). Attaching `memory(none)` to such a function is immediate LLVM IR UB and instructs `-O2` DeadStoreElimination / InstCombine / EarlyCSE to delete the call completely!

## Minimal Self-Contained Repro

File: `tmp/formals/deep-audit/round-84a05d05/w18/abi1_large_c_struct.fl`

```flurry
^attrs.abi(.c)
struct BigC {
    a: u64,
    b: u64,
    c: u64,
    d: u64,
}
derive Clone, Copy for BigC;

^attrs.abi(.c)
fn add_big(x: BigC, y: BigC) -> BigC {
    BigC { a: x.a + y.a, b: x.b + y.b, c: x.c + y.c, d: x.d + y.d }
}

pub fn main() -> i32 {
    let r = add_big(
        BigC { a: 1u64, b: 2u64, c: 3u64, d: 4u64 },
        BigC { a: 10u64, b: 10u64, c: 10u64, d: 2u64 },
    );
    (r.a + r.b + r.c + r.d).as(i32)
}
```

## Expected vs Actual Output

- **Expected**: Exit **`42`** (`(1+10) + (2+10) + (3+10) + (4+2) = 42`) identically at `-O0` and `-O2`.
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` = `luna-s1-w34`, `--sysroot tmp/formals/deep-audit/library-s1-w34`):
  - `--opt-level 0`: exit **`42`**
  - `--opt-level 2`: exit **`232`** (LLVM `-O2` deleted `call void @add_big(...)` because `@add_big` carries `willreturn memory(none)`, and loaded uninitialized stack garbage from `%c_sret_slot`!)
  - Emitted pre-opt LLVM IR:
    ```llvm
    ; Function Attrs: nofree nosync nounwind willreturn memory(none)
    define void @add_big(ptr noalias sret({ i64, i64, i64, i64 }) %0, ptr byval({ i64, i64, i64, i64 }) %1, ptr byval({ i64, i64, i64, i64 }) %2) #0 {
    entry:
      ...
      store { i64, i64, i64, i64 } %agg_ins20, ptr %0, align 8
      ret void
    }
    attributes #0 = { nofree nosync nounwind willreturn memory(none) ... }
    ```
  - Formal Z3 proof in `tmp/formals/deep-audit/round-84a05d05/verify_w18_soundness.py` (T1, T2 PASS).

## Root Cause Analysis

1. `fcu_verify` computes `b.memory_effect = MemoryEffect::None` for `add_big` on the high-level Flurry by-value signature (`(BigC, BigC) -> BigC`).
2. `fcu_iir/src/llvm_emit.rs` lowers `^attrs.abi(.c)` `add_big` into SysV x86-64 `sret` + `byval` hidden pointer parameters (`ptr noalias sret(...) %0`, `ptr byval(...) %1`, `ptr byval(...) %2`), emitting `load` from `%1`/`%2` and `store` to `%0`.
3. `attach_certified_fn_attrs` (`compiler/fcu_iir/src/llvm_emit.rs:3493-3498`) blindly emits `LlvmMemoryAttr::from_memory_effect(b.memory_effect)` = `memory(none)` without checking whether C ABI lowering introduced `sret` (writes argmem) or `byval` (reads argmem)!

## Recommended Fix

In `attach_certified_fn_attrs` (`compiler/fcu_iir/src/llvm_emit.rs:3493-3498`):
- Compute `let mut mem = LlvmMemoryAttr::from_memory_effect(b.memory_effect);`
- If the lowered physical LLVM signature has an `sret` return parameter (or any other backend-synthesized out-pointer): promote `None | ArgMemRead => ArgMemReadWrite`, `ReadOnly => ReadWrite`.
- If the lowered physical LLVM signature has any `byval` parameter: promote `None => ArgMemRead`.
- (Verified UNSAT for LLVM memory-attribute violations in Z3 T2.)
