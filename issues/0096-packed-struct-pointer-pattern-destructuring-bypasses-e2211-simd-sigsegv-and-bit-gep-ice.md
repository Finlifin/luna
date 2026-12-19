# Issue 0096: Pattern Destructuring of `*PackedStruct` Bypasses `E2211` (`^attrs.packed.byte` → Safe Hardware `SIGSEGV` on `*Simd<u64, 4>` & Misaligned `*AtomicU64`/`*Box<i32>`; `^attrs.packed.bit` → LLVM GEP Verifier ICE)

- **Severity**: Sev-0 (100%-Safe Hardware `SIGSEGV` at O0 vs `42` at O2, Misaligned Atomics/Pointers, and LLVM Verifier ICE)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `sound/fixes@5992ce01`, `luna-s1-w12`, `--sysroot tmp/formals/deep-audit/library-s1-w12`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/patterns.rs:1484-1708` (`OwnedPatternKind::Struct` destructuring on `TermData::Pointer(pointee)` pointing to `^attrs.packed.byte` / `^attrs.packed.bit` structs)
- **Formal Z3 Proof**: `tmp/formals/deep-audit/round-84a05d05/verify_w12_soundness.py` (`0096-buggy` SAT / `0096-fixed` UNSAT)

## Authoritative `docs/` Citations

- `docs/resource-management/pointers.md` & `docs/type/layout.md`: Every safe Flurry pointer `*T` MUST satisfy `addr % align_of(T) == 0`. Taking an aligned pointer to a field of a `^attrs.packed.byte` or `^attrs.packed.bit` struct is forbidden (`E2211`).
- `compiler/fcu_elab/src/exprs.rs:2154, 18588, 22310, 28256` already enforce `E2211` (`cannot take an aligned pointer to a field of a packed struct`) on `.ref`, `p.field`, and auto-ref method calls `p.field.method()`.

## Root Cause Analysis

When elaborating `OwnedPatternKind::Struct` (`compiler/fcu_elab/src/patterns.rs:1484-1708`) against a pointer scrutinee `scrutinee_ty = *PackedStruct` (in BOTH `p.ref match { Packed { pad: _, field } => ... }` AND `let Packed { pad: _, field } = p.ref;`), `resolve_struct_or_variant_fields` unwraps `TermData::Pointer(pointee)` and wraps every field type in `Pointer(field_ty)` **without ever checking `hdr.packed_mode != PackedMode::None` (`E2211`)**.

As a result, pattern destructuring on `*PackedStruct` silently fabricates aligned `*FieldTy` pointers to misaligned byte-packed fields (or nonexistent bit-packed field addresses!):
1. **`^attrs.packed.byte` with `Simd<u64, 4>` (`p4d`)**: `vec` has type `*Simd<u64, 4>` (requires 32-byte alignment) pointing to `addr % 32 == 1`. Dereferencing `vec.*` emits an aligned 32-byte AVX/SSE load → **instant hardware `#GP` `SIGSEGV (-11)` at `-O0`**, while `-O2` folds/reloads cleanly and exits **`42`** (O0-vs-O2 divergence!).
2. **`^attrs.packed.byte` with `AtomicU64` (`p4h`)**: yields `*AtomicU64` at `addr % 8 == 1`, enabling split-cache-line misaligned atomic operations in 100% safe code!
3. **`^attrs.packed.byte` with `Box<i32>` (`p4f`)**: `p.b.as_ptr()` is properly rejected by `E2211`, yet `p.ref match { PackedBox { pad: _, b } => b.as_ptr().* }` compiles cleanly and invokes `Box.as_ptr(*self)` with `self` misaligned at `addr % 8 == 1`!
4. **`^attrs.packed.byte` via `let` destructuring (`p4g`)**: `let PackedU64 { pad: _, val } = p.ref;` binds `val: *u64` at `addr % 8 == 1`.
5. **`^attrs.packed.bit` (`p4e`)**: `s.ref match { Bits { a, b } => ... }` passes `luna check` (`rc=0`), then emits a struct GEP on an `i8` LLVM bit-packed integer and **crashes LLVM module verification at both O0 and O2**!

## Minimal Self-Contained Repros

### Repro A: 100%-Safe Hardware `SIGSEGV` at O0 vs `42` at O2 (`p4d_packed_byte_pattern_simd_sigsegv.fl`)

```flurry
use std.simd.Simd;

^attrs.packed.byte
pub struct PackedSimd {
    pad: u8,
    vec: Simd<u64, 4>,
}

pub fn main() -> i32 {
    var p = PackedSimd {
        pad: 1u8,
        vec: Simd<u64, 4>.splat(42u64),
    };
    p.ref match {
        PackedSimd { pad: _, vec } => {
            let v = vec.*;
            v.to_array()[0].*.as(i32)
        },
    }
}
```

### Repro B: Misaligned `*AtomicU64` (`p4h_packed_byte_pattern_atomic_unaligned.fl`)

```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering};

^attrs.packed.byte
pub struct PackedAtomic {
    pad: u8,
    a: AtomicU64,
}

pub fn main() -> i32 {
    var p = PackedAtomic { pad: 1u8, a: AtomicU64.new(42u64) };
    p.ref match {
        PackedAtomic { pad: _, a } => {
            let addr = unsafe { builtin.mem.ptr_addr(a) };
            let v = a.load(AtomicOrdering.seq_cst).as(i32);
            if (addr % 8usize) != 0usize and v == 42 { 99 } else { 0 }
        },
    }
}
```

### Repro C: `^attrs.packed.bit` LLVM GEP Verifier ICE (`p4e_packed_bit_ptr_pattern_bypass.fl`)

```flurry
^attrs.packed.bit
pub struct Bits {
    a: BitVec<3>,
    b: BitVec<5>,
}

pub fn main() -> i32 {
    var s = Bits { a: 5u8'bitvec[0..3], b: 19u8'bitvec[0..5] };
    s.ref match {
        Bits { a, b } => a.*.as(u8).as(i32) + b.*.as(u8).as(i32),
    }
}
```

## Exact Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current --sysroot tmp/formals/deep-audit/library-s1-w12 --cache-dir tmp/formals/deep-audit/cache-s1-w12`:

- **Repro A (`p4d_packed_byte_pattern_simd_sigsegv.fl`)**:
  - **Expected**: `luna check` exits `1` with `[E2211] Error: cannot take an aligned pointer to a field of a packed struct`.
  - **Actual**: `luna check` exits **`0`**; **O0 crashes with `SIGSEGV (-11)`**; **O2 exits `42`**!
- **Repro B (`p4h_packed_byte_pattern_atomic_unaligned.fl`)**:
  - **Expected**: `luna check` exits `1` with `[E2211]`.
  - **Actual**: `luna check` exits **`0`**; **O0 exits `99`**, **O2 exits `99`** (`addr % 8 == 1`).
- **Repro C (`p4e_packed_bit_ptr_pattern_bypass.fl`)**:
  - **Expected**: `luna check` exits `1` with `[E2211]`.
  - **Actual**: `luna check` exits **`0`**; `build --opt-level 0` and `--opt-level 2` BOTH crash with exit code `1`:
    ```text
    LLVM module verification failed (pre-opt): Invalid indices for GEP pointer type!
      %pat_fptr = getelementptr inbounds nuw i8, ptr %local_0, i32 0, i32 0
    ```
- Also confirmed on `p4c` (`*u64`, `O0/O2=1`), `p4f` (`*Box<i32>`, `O0/O2=99`), and `p4g` (`let PackedU64 { pad: _, val } = p.ref;`, `O0/O2=42`).

## Recommended Fix

In `compiler/fcu_elab/src/patterns.rs` (`OwnedPatternKind::Struct` and any pointer-unwrapping pattern destructuring path): when `scrutinee_ty.core` is `TermData::Pointer(pointee)` and `pointee` is a nominal struct with `hdr.packed_mode != PackedMode::None as u8`, reject any non-wildcard field subpattern with `[E2211]` (`cannot take an aligned pointer to a field of a packed struct`) — for `^attrs.packed.bit`, reject all field pointer projections unconditionally; for `^attrs.packed.byte`, reject any field whose alignment may exceed 1 (or conservatively reject all non-wildcard field pointer bindings matching `exprs.rs:18588`).
