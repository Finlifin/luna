# Issue 0219: Built-in `derive Eq`, `Clone`, `Debug` (and `Hash`/`Ord`) on `^attrs.packed.byte` Structs Take Unaligned Field Pointers via `meta.structs.field_ptr` -> 100%-Safe `SIGSEGV`

- **Severity**: Sev-0 (100%-safe `derive` on valid `^attrs.packed.byte` structs crashes with `SIGSEGV` at `-O0` and `-O2`, plus O0-vs-O2 divergence)
- **Status**: Resolved on `dev` (`fcu_elab` enforces `E2211` on safe `meta.structs.field_ptr` for misaligned packed fields, and `library/meta/deriving/runtime/` uses `read_unaligned` for packed struct derives)
- **Affected Subsystem**:
  - `library/meta/deriving/runtime/{eq.fl:17-19, clone.fl:21,63, debug.fl:82, hash.fl, ord.fl}`: every built-in `derive` calls `structs.field_ptr(self, sym)` on every struct field, including fields of `^attrs.packed.byte` / `^attrs.packed.bit` structs!
  - `library/meta/bindings.fl:440-449` & `compiler/fcu_iir/src/lower.rs:5785-5816`: `.field_ptr'builtin` emits `IirOp::PtrField` for packed struct fields with ZERO `E2211` alignment check!

## Authoritative Semantics (`docs/`)
- `docs/memory/layout.md` & Issue `0044`/`0096`: Taking an aligned `*T` pointer to a field of a `^attrs.packed.byte` struct whose required alignment exceeds the struct's alignment (`align_of(Field) > align_of(PackedStruct)`) is forbidden in safe code (`E2211`) because dereferencing `*T` emits aligned loads/stores (`vmovapd` / `movaps` on x86-64 -> `#GP` `SIGSEGV`).
- Compiler-provided `derive Eq`, `Clone`, `Debug`, `Hash`, `Ord` on `^attrs.packed.byte` structs MUST copy unaligned fields by value into aligned temporaries before invoking trait methods taking `*Field`, OR reject unsupported derives on non-`Copy` packed fields — never silently emit unaligned `*Field` pointers that `SIGSEGV`!

## Root Cause Analysis

In `library/meta/deriving/runtime/eq.fl:17-19` (and identically in `clone.fl:63`, `debug.fl:82`, `hash.fl`, `ord.fl`):
```flurry
let lhs = structs.field_ptr(self, sym);
let rhs = structs.field_ptr(other, sym);
if not lhs.as(Eq).eq(rhs) {
    return false;
}
```
1. `.field_ptr'builtin(self, sym)` (`lower.rs:5785-5816`) lowers directly to `IirOp::PtrField` without running the packed-field pointer prohibition (`E2211`).
2. For `^attrs.packed.byte struct PackedSimd { tag: u8, vec: Simd<f64, 4> }` (size 33 bytes, alignment 1 byte), `vec` sits at byte offset `1` (and in `Array<PackedSimd, 2>`, `arr[0].vec` is at `base + 1` and `arr[1].vec` is at `base + 34`).
3. Passing `structs.field_ptr(self, .vec)` as `*Simd<f64, 4>` to `Simd<f64, 4>.eq` / `.clone` / `.write_debug` causes LLVM to emit an aligned 32-byte vector load (`vmovapd` / `load <4 x double>, ptr %p, align 32`) on an unaligned address, crashing with `SIGSEGV` (`139`) in 100%-safe code!

## Formal Verification (Z3 SMT Proof)
Script: `tmp/formals/deep-audit/round-84a05d05/w68_wave8/verify_w68_soundness.py`
```text
[PASS] 0219 (packed derive Simd<f64,4> alignment): UNSAT for both aligned -> guaranteed misaligned pointer!
```
For ANY base address `base`, `(base + 1) % 32 == 0 ∧ (base + 34) % 32 == 0` is universally UNSAT because `34 - 1 = 33 ≡ 1 (mod 32)`.

## Minimal Self-Contained Repro (100% Safe Flurry)
Files: `tmp/formals/deep-audit/round-84a05d05/w68_wave8/w68_5e_packed_{eq, clone, debug}.fl`
```flurry
use std.simd.Simd;
use std.string.String;

^attrs.packed.byte
struct PackedSimd {
    tag: u8,
    vec: Simd<f64, 4>,
}

derive Clone, Copy, Eq, Debug for PackedSimd;

^attrs.compilation.inline_never
fn run_eq(a: *PackedSimd, b: *PackedSimd) -> i32 {
    if a.as(Eq).eq(b) { 0 } else { 1 }
}

pub fn main() -> i32 {
    let arr: Array<PackedSimd, 2> = [
        PackedSimd { tag: 1u8, vec: Simd<f64, 4>.splat(3.25f64) },
        PackedSimd { tag: 1u8, vec: Simd<f64, 4>.splat(3.25f64) },
    ];
    run_eq(arr[0usize], arr[1usize])
}
```

## Exact Observed vs Expected Output
Commands run against `tmp/formals/deep-audit/luna-s1-wave18 --sysroot tmp/formals/deep-audit/library-s1-wave18`:
- **`derive Eq` (`w68_5e_packed_eq.fl`)**: Expected `0`; Actual: **`CHECK=0 | O0=139 (SIGSEGV) | O2=139 (SIGSEGV)`**.
- **`derive Clone` (`w68_5e_packed_clone.fl`)**: Expected `0`; Actual: **`CHECK=0 | O0=139 (SIGSEGV) | O2=0`** (O0-vs-O2 divergence + `SIGSEGV`).
- **`derive Debug` (`w68_5e_packed_debug.fl`)**: Expected `0`; Actual: **`CHECK=0 | O0=139 (SIGSEGV) | O2=0`** (O0-vs-O2 divergence + `SIGSEGV`).

## Recommended Fix
1. Enforce `E2211` on `.field_ptr'builtin(ptr, name)` whenever `S` is packed (`^attrs.packed.byte` or `^attrs.packed.bit`) and `align_of(FieldType(S, name)) > align_of(S)`.
2. In `library/meta/deriving/runtime/{eq, clone, debug, hash, ord}.fl`: detect packed structs (via comptime reflection predicate, e.g., `Type.predicates.is_packed(Self)`) and copy each packed field by value into an aligned stack local (`let lhs_val = ...; let rhs_val = ...; lhs_val.ref.as(Eq).eq(rhs_val.ref)`) using unaligned load (`align 1`) before taking a `*Field` pointer (and for `^attrs.packed.byte`, reject deriving `Clone`/`Eq`/`Debug`/`Hash`/`Ord` if a non-`Copy` misaligned field cannot be copied out by value).
