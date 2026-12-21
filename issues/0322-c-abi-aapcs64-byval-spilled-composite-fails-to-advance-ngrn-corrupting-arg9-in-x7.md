# Issue 0322: ARM64 AAPCS64 C ABI Emits `ptr byval` Instead of `[2 x i64]` for Spilled 9–16B Composites — Fails to Advance `NGRN = 8` (Rule C.12/C.14), Corrupting Subsequent Register/Stack Arguments

- **Severity**: **Sev-0** (Silent cross-language C FFI argument corruption on `aarch64-unknown-linux-gnu`: 9th+ integer arguments read from uninitialized `x7` instead of `[sp, #16]`, shifting every subsequent stack argument by 8 bytes)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f9e2bf73`. Originally: `Open` (live-verified on `luna-current` / `luna-s1-perf2` built from `dev@c0029b89` against Clang 23.1.5 AArch64 LLVM IR & ASM)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/c_abi.rs:600-616, 905-914` (`classify_leaves_aggregate` & `classify_physical_signature` for `CAbiTarget::Aapcs64`: splits 9–16B composites into separate `(i64, i32/i64)` scalar parts and converts register-exhausted composites into `CAbiClass::Indirect { byval: true }` instead of atomic `[2 x i64]`)

## Authoritative Citations

- Procedure Call Standard for the Arm 64-bit Architecture (AAPCS64) §6.8.2 Rules C.11, C.12, C.14:
  - A non-HFA composite of size 9..=16 bytes requires 2 consecutive 64-bit GP registers.
  - When `NGRN + 2 > 8` (e.g., 7 GP arguments already occupy `x0..x6`, leaving only `x7`), the entire composite is passed on the stack (`[sp..sp+16]`) **AND `NGRN` is set to `8`**, so NO subsequent integer/pointer argument may use `x7` — argument 9 MUST be passed on the stack at `[sp, #16]`.
- `docs/compilation/iir-and-codegen.md`: `^attrs.abi(.c)` functions must conform exactly to the target C ABI.

## Minimal Self-Contained Repro

### Flurry (`w95_4b_aapcs64_split_extra.fl`)

```flurry
^attrs.abi(.c)
struct S12 {
    a: i32,
    b: i32,
    c: i32,
}

^attrs.abi(.c)
pub fn fl_split12_extra(
    a0: i64, a1: i64, a2: i64, a3: i64, a4: i64, a5: i64, a6: i64,
    s: S12,
    extra: i64,
) -> i64 {
    return a0 + a1 + a2 + a3 + a4 + a5 + a6
        + s.a.as(i64) + s.b.as(i64) + s.c.as(i64)
        + extra * 1000i64;
}

fn main() -> i32 {
    return 0;
}
```

### Reference C (`clang --target=aarch64-unknown-linux-gnu -O2`)

```c
typedef struct { int32_t a, b, c; } S12;
int64_t c_split12_extra(int64_t a0, int64_t a1, int64_t a2, int64_t a3,
                        int64_t a4, int64_t a5, int64_t a6, S12 s, int64_t extra) {
    return a0+a1+a2+a3+a4+a5+a6 + s.a + s.b + s.c + extra * 1000;
}
```

## Exact Expected vs Actual Output

Commands run with `clang --target=aarch64-unknown-linux-gnu` vs `tmp/formals/deep-audit/luna-current dump --emit llvm|asm --target aarch64-unknown-linux-gnu --sysroot library`:

- **Clang 23.1.5 LLVM IR**:
  ```llvm
  define dso_local i64 @c_split12_extra(i64 %0, i64 %1, i64 %2, i64 %3, i64 %4, i64 %5, i64 %6, [2 x i64] %7, i64 %8)
  ```
- **Clang 23.1.5 AArch64 ASM** (`extra` read from **`[sp, #16]`**, `x7` untouched per Rule C.14):
  ```asm
  ldr x8, [sp]
  ldr x12, [sp, #16]        // extra = [sp + 16]!
  mov w10, #1000
  madd x9, x12, x10, x9
  ldrsw x10, [sp, #8]
  ```
- **Actual `luna` LLVM IR**:
  ```llvm
  define i64 @fl_split12_extra(i64 %0, i64 %1, i64 %2, i64 %3, i64 %4, i64 %5, i64 %6, ptr byval({ i32, i32, i32 }) %7, i64 %8)
  ```
- **Actual `luna` AArch64 ASM** (`extra` read from **UNINITIALIZED `x7`** instead of `[sp, #16]`!):
  ```asm
  sub sp, sp, #80
  str x0, [sp] ... str x6, [sp, #48]
  ldr w10, [sp, #80]        // s.a
  ldr w9,  [sp, #84]        // s.b
  ldr w8,  [sp, #88]        // s.c
  str x7,  [sp, #72]        // BUG: reads `extra` from x7 instead of [sp + 96]!
  ```

## Root Cause Analysis

1. In `compiler/fcu_iir/src/c_abi.rs:607-611`, `classify_leaves_aggregate` coerces 9..=16B AAPCS64 composites into two separate scalar parameters (`[Int(64), Int(32/64)]`) instead of an atomic `[2 x i64]` array (matching Clang).
2. Because separate scalar parameters would split across `x7` and the stack when `gp_rem == 1`, `classify_physical_signature` (`c_abi.rs:905-914`) rewrites the overflowing parameter to `CAbiClass::Indirect { size, align, byval: true }` (`ptr byval({ i32, i32, i32 })`).
3. In LLVM's AArch64 backend, a `byval` stack parameter does **NOT** mark `NGRN = 8` (unlike `[2 x i64]`), so LLVM allocates the following `i64 %8` (`extra`) into **`x7`** instead of `[sp, #16]` — violating AAPCS64 Rule C.14 and shifting every subsequent argument on the stack.
4. **Fix**: For AAPCS64 non-HFA composites of size 9..=16B (with alignment `<= 8`), coerce to a single atomic `PhysicalLlvmType::Array { elem: Int(64), len: 2 }` (`[2 x i64]`), just like HFA `[N x float]` and Clang's AAPCS64 lowering (and `i128` for 16B alignment per Issue 0224). LLVM's AArch64 backend then handles both register allocation and atomic spilling with `NGRN = 8` automatically without ever emitting `byval`.

## Formal Z3 Proof

Verified via `tmp/formals/deep-audit/round-84a05d05/w95_wave35/verify_w95_soundness.py` (`prove_0322`):
- **SAT (Attack)**: With `ngrn_before = 7` and `comp_regs = 2`, `impl_extra_in_x7 = True != spec_extra_in_x7 = False`.
- **UNSAT (Fix)**: Emitting atomic `[2 x i64]` sets `NGRN = 8` on spill, matching AAPCS64 Rule C.14.
