# Issue 0224: C ABI Classifier Miscompiles SysV AMD64 `NO_CLASS` Aligned Structs, i686 Single-Field Struct Returns, and AAPCS64 16B-Aligned Composites

- **Severity**: **Sev-0 (Silent Cross-Language C ABI Corruption / Stack Corruption / SIGSEGV)**
- **Status**: `Resolved` (fixed on `swarm/fix-backend`: SysV AMD64 omits `NO_CLASS` eightbytes and tracks explicit `part_offsets` across coerced param/return packing & unpacking; `Generic32` passes/returns aggregates indirectly via `byval`/`sret`; AAPCS64 `WrapI128` lowers to `i128` operand; regression-tested in `fcu_iir::c_abi` and `fcu_abi_round4_volatile_and_cabi_e2e`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/c_abi.rs:510-568` (`classify_leaves_aggregate` — System V AMD64 `EightbyteClass::NoClass`)
  - `compiler/fcu_iir/src/c_abi.rs:647-656` (`classify_leaves_aggregate` — 32-bit `Generic32` single-field struct return)
  - `compiler/fcu_iir/src/c_abi.rs:600-617, 892-915` (`classify_leaves_aggregate` & `classify_physical_signature` — ARM64 AAPCS64 16-byte-aligned composites)
- **Authoritative Citations**:
  - `docs/compilation/iir-and-codegen.md` (target-aware C ABI lowering for `^attrs.abi(.c)`)
  - `docs/type/reflection-and-layout.md` (`^attrs.layout.align(N)` layout & C ABI alignment semantics)
  - System V Application Binary Interface AMD64 Architecture Processor Supplement §3.2.3 (`NO_CLASS` eightbyte omission)
  - System V ABI Intel386 Architecture Processor Supplement §2.2 (struct return via hidden `sret` pointer + `ret $4`)
  - Procedure Call Standard for the Arm 64-bit Architecture (AAPCS64) §5.4.2 C.3 / C.10 (16-byte naturally aligned composite even `NGRN` alignment)

---

## Summary

`compiler/fcu_iir/src/c_abi.rs` contains **three independent target-ABI classification bugs** verified directly against GCC 16 and Clang 23:

1. **System V AMD64 (`x86_64` Linux/Unix) — `NO_CLASS` padding eightbyte emitted as `i64` (`c_abi.rs:556`)**:
   - Any `^attrs.abi(.c)` struct with `^attrs.layout.align(16)` whose fields occupy only bytes `0..8` (e.g. `AlignedI32 { x: i32 }`, `AlignedF32 { x: f32 }`, `AlignedF64 { x: f64 }`, `AlignedPair { x: i32, y: i32 }`) has `total_size == 16`, `eb_classes[0] = Integer|Sse`, and `eb_classes[1] = EightbyteClass::NoClass`.
   - Per System V AMD64 §3.2.3, `NO_CLASS` eightbytes MUST be skipped (consuming 0 GP/SSE registers and 0 return slots).
   - `c_abi.rs:556` merges `EightbyteClass::NoClass` with `EightbyteClass::Integer`, emitting a spurious extra `i64` parameter and return field. This **shifts every subsequent GP argument by 1 register** (live-proven `O0_RC=7 | O2_RC=7` when linked against GCC 16!) and corrupts return registers (`{ float, i64 }` vs `float`).
2. **32-bit x86 (`i686` Linux, `CAbiTarget::Generic32`) — single-field `<= 4B` struct returned directly instead of `sret` (`c_abi.rs:648-650`)**:
   - Under the Linux System V i386 ABI, **all** structs (even 4-byte single-field `struct WrapI32 { int x; }` / `struct WrapF32 { float x; }`) are returned via a hidden `ptr sret(...)` first parameter and callee stack cleanup `ret $4`.
   - `c_abi.rs:648-650` returns `CAbiClass::Direct` for `leaves.len() == 1 && total_size <= 4 && !unaligned && single_field_nominal`, emitting `declare { i32 } @c_ret_wrap_i32(i32)` instead of `declare void @c_ret_wrap_i32(ptr sret(...), i32)` — causing immediate pointer-deref SIGSEGV and stack-pointer corruption at any C call boundary.
3. **ARM64 AAPCS64 (`aarch64` Linux, `CAbiTarget::Aapcs64`) — 16B-aligned composite (`WrapI128`) lacks even-register `NGRN` alignment (`c_abi.rs:607-611, 892-914`)**:
   - Per AAPCS64 §5.4.2 C.3/C.10, a 16-byte composite with natural alignment 16 (e.g. `struct WrapI128 { x: i128 }`) must round `NGRN` up to an even register (`i128` in LLVM IR: after `pad: i32` in `w0`, `w` goes in `x2:x3` and `k` in `w4`, skipping `x1`).
   - `c_abi.rs:607-611` coerces it to two unaligned `i64` parameters `(i64, i64)` without rounding `gp_rem` up to even (`c_abi.rs:892-914`), placing `w` in `x1:x2` and `k` in `w3` — shifting all subsequent arguments by 1 register.

---

## Minimal Self-Contained Repros

### Repro A (Live x86_64 C + Flurry Execution — SysV AMD64 `NO_CLASS` Bug)

`w71_4e_c.c`:
```c
#include <stdint.h>

struct __attribute__((aligned(16))) AlignedI32 { int32_t x; };
struct __attribute__((aligned(16))) AlignedF32 { float x; };
struct __attribute__((aligned(16))) AlignedF64 { double x; };

int32_t c_take_aligned_i32(struct AlignedI32 a, int32_t sentinel) {
    return (a.x == 3 && sentinel == 77) ? 0 : 10 + (sentinel & 7);
}
int32_t c_take_aligned_f32(struct AlignedF32 a, int32_t sentinel) {
    return (a.x == 4.0f && sentinel == 88) ? 0 : 20 + (sentinel & 7);
}
int32_t c_take_aligned_f64(struct AlignedF64 a, int32_t sentinel) {
    return (a.x == 5.0 && sentinel == 99) ? 0 : 30 + (sentinel & 7);
}
```

`w71_4e_fl.fl`:
```flurry
^attrs.abi(.c)
^attrs.layout.align(16)
pub struct AlignedI32 { x: i32 }

^attrs.abi(.c)
^attrs.layout.align(16)
pub struct AlignedF32 { x: f32 }

^attrs.abi(.c)
^attrs.layout.align(16)
pub struct AlignedF64 { x: f64 }

^attrs.abi(.c)
pub unsafe fn c_take_aligned_i32(a: AlignedI32, sentinel: i32) -> i32;

^attrs.abi(.c)
pub unsafe fn c_take_aligned_f32(a: AlignedF32, sentinel: i32) -> i32;

^attrs.abi(.c)
pub unsafe fn c_take_aligned_f64(a: AlignedF64, sentinel: i32) -> i32;

pub fn main() -> i32 {
    let r1 = unsafe { c_take_aligned_i32(AlignedI32 { x: 3 }, 77) };
    let r2 = unsafe { c_take_aligned_f32(AlignedF32 { x: 4.0f32 }, 88) };
    let r3 = unsafe { c_take_aligned_f64(AlignedF64 { x: 5.0f64 }, 99) };
    var mask = 0;
    if r1 != 0 { mask = mask + 1; }
    if r2 != 0 { mask = mask + 2; }
    if r3 != 0 { mask = mask + 4; }
    mask
}
```

### Repro B (32-bit x86 Linux `sret` Bug)

```flurry
^attrs.abi(.c)
pub struct WrapI32 { x: i32 }

^attrs.abi(.c)
pub struct WrapF32 { x: f32 }

^attrs.abi(.c)
pub unsafe fn c_ret_wrap_i32(x: i32) -> WrapI32;

^attrs.abi(.c)
pub unsafe fn c_ret_wrap_f32(x: f32) -> WrapF32;
```

### Repro C (ARM64 AAPCS64 `WrapI128` Register Alignment Bug)

```flurry
^attrs.abi(.c)
pub struct WrapI128 { x: i128 }

^attrs.abi(.c)
pub unsafe fn take_i128_wrap(pad: i32, w: WrapI128, k: i32) -> i64;
```

---

## Exact Expected vs Actual Output

### Repro A (Live GCC 16 + Luna Native Execution on `x86_64-pc-linux-gnu`)
```bash
gcc -O2 -c -o w71_4e_c.o w71_4e_c.c
luna build --emit object --opt-level 0 --sysroot library -o w71_4e_fl_o0.o w71_4e_fl.fl
luna build --emit object --opt-level 2 --sysroot library -o w71_4e_fl_o2.o w71_4e_fl.fl
gcc -o w71_4e_o0 w71_4e_fl_o0.o w71_4e_c.o && ./w71_4e_o0
gcc -o w71_4e_o2 w71_4e_fl_o2.o w71_4e_c.o && ./w71_4e_o2
```
- **Expected**: exit code `0` at both `-O0` and `-O2` (all 3 C functions receive exact `a.x` and `sentinel`).
  - Clang 23 LLVM IR:
    ```llvm
    define dso_local i32 @c_take_aligned_i32(i32 %0, i32 noundef %1)
    define dso_local i32 @c_take_aligned_f32(float %0, i32 noundef %1)
    define dso_local noundef float @c_ret_aligned_f32(float noundef returned %0)
    ```
- **Actual**: **`O0_RC=7`, `O2_RC=7`** (ALL 3 of 3 C functions received corrupted `sentinel`!).
  - Flurry LLVM IR (`luna dump --emit llvm`):
    ```llvm
    declare i32 @c_take_aligned_i32(i64, i64, i32)
    declare i32 @c_take_aligned_f32(float, i64, i32)
    declare { float, i64 } @c_ret_aligned_f32(float)
    ```

### Repro B (`--build-target x86 linux 32` vs Clang 23 `i686-unknown-linux-gnu`)
- **Expected** (`clang --target=i686-unknown-linux-gnu -O2 -S -emit-llvm`):
  ```llvm
  define dso_local void @c_ret_wrap_i32(ptr ... sret(%struct.WrapI32) align 4 %0, i32 noundef %1)
  define dso_local void @c_ret_wrap_f32(ptr ... sret(%struct.WrapF32) align 4 %0, float noundef %1)
  ```
- **Actual** (`luna dump --emit llvm --build-target x86 linux 32`):
  ```llvm
  declare { i32 } @c_ret_wrap_i32(i32)
  declare { float } @c_ret_wrap_f32(float)
  ```

### Repro C (`--build-target aarch64 linux 64` vs Clang 23 `aarch64-unknown-linux-gnu`)
- **Expected** (`clang --target=aarch64-unknown-linux-gnu -O2 -S -emit-llvm` & `-S`):
  ```llvm
  define dso_local i64 @take_i128_wrap(i32 noundef %0, i128 %1, i32 noundef %2)
  ```
  ```asm
  add x8, x2, w0, sxtw   ; pad in w0, w in x2:x3 (x1 skipped!), k in w4
  add x0, x8, w4, sxtw
  ret
  ```
- **Actual** (`luna dump --emit llvm --build-target aarch64 linux 64`):
  ```llvm
  declare i64 @take_i128_wrap(i32, i64, i64, i32)
  ```
  (`w` placed in `x1:x2`, `k` placed in `w3`!)

---

## Formal Z3 SMT Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w71_wave11/verify_w71_soundness.py`:
- `[0224-A SysV NoClass] SAT`: `spec_sentinel_gp=1` vs `impl_sentinel_gp=2` (shifted by +1 GP register).
- `[0224-B i686 sret] SAT`: `size=4, single_field=True -> spec_sret=True` vs `impl_sret=False`.
- `[0224-C AAPCS64 i128] SAT`: `spec w_reg=x2..x3 (k=w4)` vs `impl w_reg=x1..x2 (k=w3)`.

---

## Root Cause Analysis

1. **SysV AMD64 (`compiler/fcu_iir/src/c_abi.rs:545-561`)**:
   ```rust
   EightbyteClass::Integer | EightbyteClass::NoClass => {
       PhysicalLlvmType::Int((rem * 8) as u32)
   }
   ```
   When `eb_classes[eb] == EightbyteClass::NoClass`, the loop must NOT emit a coerced part (and for an `Integer` eightbyte whose `eb_end[eb] < rem`, e.g. `AlignedI32`, emitting `Int(eb_end * 8)` or `i64` for only live eightbytes matches SysV AMD64 §3.2.3). Also note `c_abi_pack_coerced` / `c_abi_unpack_coerced` in `llvm_emit.rs:4159-4193` currently assume part `idx` maps to byte offset `idx * 8`; if a leading eightbyte were `NoClass` (e.g. `{ [0 x u8], align(8) x: i32 }` or explicit padding), `CAbiClass::Coerced` should record `(byte_offset, PhysicalLlvmType)` per part rather than assuming contiguous `idx * 8`.
2. **Generic32 (`compiler/fcu_iir/src/c_abi.rs:647-656`)**:
   `if leaves.len() == 1 && total_size <= 4 && !unaligned && single_field_nominal { return CAbiClass::Direct; }` violates the System V i386 ABI for struct returns (and parameters expect `byval`). On `Generic32` Linux i386, nominal structs MUST return `CAbiClass::Indirect { byval: true }` for returns (hidden `sret`) and `byval` for parameters.
3. **AAPCS64 (`compiler/fcu_iir/src/c_abi.rs:600-617, 892-914`)**:
   When a non-HFA composite has `total_size == 16` and `total_align == 16` (natural alignment 16, e.g. `WrapI128`), AAPCS64 §5.4.2 C.3/C.10 requires coercing to `[PhysicalLlvmType::Int(128)]` (a single `i128` LLVM arg so the LLVM AArch64 backend enforces even-register `x0:x1`/`x2:x3`/`x4:x5`/`x6:x7` alignment!) and rounding `NGRN` (`8 - gp_rem`) up to even in `classify_physical_signature` before checking `gp_rem >= 2`.

---

## Recommended Fix

1. In `compiler/fcu_iir/src/c_abi.rs:545-561`, skip eightbytes with `eb_classes[eb] == EightbyteClass::NoClass`, and store explicit byte offsets on `CAbiClass::Coerced` parts so `c_abi_pack_coerced` / `c_abi_unpack_coerced` read/write each live eightbyte at its true offset.
2. In `compiler/fcu_iir/src/c_abi.rs:647-656`, remove the `single_field_nominal` `Direct` exemption on `CAbiTarget::Generic32` (at minimum for struct returns, and consistently for Linux i386 `byval` struct params).
3. In `compiler/fcu_iir/src/c_abi.rs:600-617, 892-914`, coerce 16-byte-naturally-aligned `<= 16B` non-HFA AAPCS64 composites to `Int(128)` and round `NGRN` up to even in `classify_physical_signature` when `align >= 16`.
4. Add cross-target C ABI regression tests comparing emitted signatures against System V AMD64, i686 Linux, and AAPCS64 (including live C-linked tests on host x86_64).
