# Issue 0304: Comptime Tier-1 JIT Executes 57-Bit Unsigned Arithmetic on `IntDomain::Usize` Regardless of Target Pointer Width, Silently Overflowing 32-Bit `usize` (`wasm32`)

- **Severity**: Sev-0 (Default-on comptime JIT silently violates target `usize` range on 32-bit targets like `wasm32-unknown-unknown`, diverging from `LUNA_COMPTIME_JIT=off` and producing impossible `usize > u32::MAX` comptime values)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f9e2bf73`. Originally: Open on `luna-s1-upstream1` (`dev@6db02240`)
- **Affected Subsystem**:
  - `compiler/comptime_vm/src/jit/tier1.rs:167-173, 491-528` (`unsigned_small_tag` maps `IntDomain::Usize` to `IMM_USIZE_SMALL_TAG`, and `INT_ADD`/`INT_SUB`/`INT_MUL` perform 57-bit unsigned arithmetic without checking `target.pointer_bits == 64` or tainting `target_sensitive`)
  - `compiler/comptime_vm/src/jit/tier1.rs:162-164` (`is_signed_small_domain` similarly includes `IntDomain::Isize` without checking target pointer width)
  - `compiler/comptime_vm/src/arena.rs` (`IMM_USIZE_SMALL_TAG` holds 57-bit unsigned payloads regardless of target pointer width)

## Authoritative Specification
- `docs/type-system/primitives.md` & `docs/comptime/index.md`:
  - `usize` / `isize` are target-pointer-sized integers (`0..=2^32 - 1` on 32-bit targets such as `wasm32-unknown-unknown`, `i686`, `armv7`).
  - Checked comptime integer arithmetic (`+`, `-`, `*`) on `usize` MUST reject overflow beyond `target_usize_max` (`E2503`), and comptime execution MUST be bit-for-bit identical whether evaluated by the interpreter (`LUNA_COMPTIME_JIT=off`) or the comptime JIT (`LUNA_COMPTIME_JIT=auto`).

## Minimal Self-Contained Repro (`w91_1e_jit_32bit_usize_boom.fl`)
```flurry
pure comptime fn hot_usize_overflow() -> usize {
    var i: i64 = 0i64;
    var acc: usize = 4294967000usize;
    while i < 1000i64 {
        acc = acc + 1usize;
        i = i + 1i64;
    }
    acc
}

const BIG_U: usize = hot_usize_overflow();
-- `4294967295usize` is `u32::MAX` (max possible `usize` on wasm32)!
-- Yet at comptime under default JIT, `BIG_U > 4294967295usize` evaluates to TRUE!
const IMPOSSIBLE_U: bool = BIG_U > 4294967295usize;

fn main() -> i32 {
    if IMPOSSIBLE_U { 42 } else { 0 }
}
```

## Exact Expected vs Actual Output (`luna-s1-upstream1`, `dev@6db02240`)
Commands:
```bash
LUNA_COMPTIME_JIT=off  luna-s1-upstream1 check w91_1e_jit_32bit_usize_boom.fl --sysroot library-s1-upstream1 --target wasm32-unknown-unknown
LUNA_COMPTIME_JIT=auto luna-s1-upstream1 check w91_1e_jit_32bit_usize_boom.fl --sysroot library-s1-upstream1 --target wasm32-unknown-unknown
LUNA_COMPTIME_JIT=auto luna-s1-upstream1 dump --emit llvm w91_1e_jit_32bit_usize_boom.fl --sysroot library-s1-upstream1 --target wasm32-unknown-unknown
```
- **Expected** (both `JIT=off` and default `JIT=auto`): exit code `1` with `[E2503] Error: const evaluation failed for BIG_U: integer overflow during comptime evaluation`.
- **Actual**:
  - `LUNA_COMPTIME_JIT=off`: exit code `1` (`[E2503] const evaluation failed for BIG_U: integer overflow during comptime evaluation`).
  - **`LUNA_COMPTIME_JIT=auto` (DEFAULT)**: **exit code `0` (SILENT FALSE ACCEPT!)** — computes `BIG_U = 4294968000` (`> u32::MAX`), evaluates `IMPOSSIBLE_U = true`, and emits wasm32 LLVM IR:
    ```llvm
    define fastcc i32 @_FL3FP27_w91_1e_jit_32bit_usize_boomN4_main...() #0 {
    entry:
      ret i32 42
    }
    ```

## Root Cause Analysis
1. In `compiler/comptime_vm/src/jit/tier1.rs:167-173`, `unsigned_small_tag(IntDomain::Usize)` unconditionally returns `Some(layout::IMM_USIZE_SMALL_TAG)`.
2. At `tier1.rs:491-528`, `INT_ADD`, `INT_SUB`, and `INT_MUL` inline-fast-path `IMM_USIZE_SMALL_TAG` operands using 64-bit x86-64 instructions shifted by 7 tag bits, only bailing to `slow_lbl` on 57-bit carry/overflow (`>= 2^57`).
3. On 32-bit targets (`target.pointer_bits == 32`), `usize` overflows at `2^32`, which never trips the 57-bit carry flag. The JIT never checks `target.pointer_bits` and never marks `self.target_sensitive = true`, allowing `hot_usize_overflow()` to produce out-of-range `usize` values (`4294968000`) in comptime constants and fold `BIG_U > u32::MAX` to `true`.
4. **Fix**: Either exclude `IntDomain::Usize` / `IntDomain::Isize` from inline 57-bit JIT arithmetic whenever `target.pointer_bits != 64` (and taint `target_sensitive` on any pointer-sized op), or emit an explicit upper-bound check against `((1u64 << ptr_bits) - 1) << 7` on 32-bit targets.

## Formal Verification (`verify_w91_soundness.py`)
- **SAT (bug)**: `ptr_bits=32, a=2147483649, b=2147483648 => jit_res=4294967297 < 2^57` (accepted by Tier-1 JIT) while `a + b >= 2^32` (32-bit `usize` overflow).
- **UNSAT (fix)**: Gating `Usize` Tier-1 fast-path on `target.pointer_bits == 64` (or checking `< 2^ptr_bits`) eliminates all 32-bit overflow bypasses.
