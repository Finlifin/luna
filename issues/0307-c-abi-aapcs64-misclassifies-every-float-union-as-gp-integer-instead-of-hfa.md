# Issue 0307: AArch64 AAPCS64 C ABI Misclassifies Every Floating-Point `union` as GP Integer (`i32`/`i64` in `w0`/`x0`) Instead of HFA (`[N x float/double]` in `s0`/`d0`) — Silent ARM64 FFI Corruption

- **Severity**: Sev-0 (Silent ARM64/AAPCS64 C FFI ABI mismatch: Flurry passes and returns all C-compatible floating-point `union`s in general-purpose registers `w0`/`x0` while C/Clang passes and returns them in SIMD/FP registers `s0`/`d0`/`s0, s1`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `a68d3be2`. Originally: Open on `luna-s1-upstream1` (`dev@6db02240`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/c_abi.rs:441-464` (`detect_aapcs64_hfa` assumes strictly non-overlapping struct leaves: `total_size == leaves.len() * elem_size` and `leaf.offset == idx * elem_size`)
  - `compiler/fcu_iir/src/c_abi.rs:694-726` (`classify_c_abi_type` for `DeclKind::Union` flattens all overlapping variants at offset `0` into a single `leaves` vec and delegates directly to `classify_leaves_aggregate` -> `detect_aapcs64_hfa`, which rejects every multi-variant float union)

## Authoritative Specification
- ARM AAPCS64 §4.3.5 / §5.9.5 (Homogeneous Floating-point Aggregates) & `docs/ffi/c-abi.md`:
  - A C `union` whose members are all of the same floating-point base type (or HFAs with that same base type) and whose total size is `k * sizeof(base_type)` for `1 <= k <= 4` IS an HFA of `k` elements of that base type, passed and returned in FP/SIMD registers `v0..v(k-1)` (`s0`/`d0`/`s0, s1`, etc.).
  - Examples:
    - `union { float a; float b; }` -> HFA `[1 x float]` (`s0`)
    - `union { double a; double b; }` -> HFA `[1 x double]` (`d0`)
    - `union { struct { float x, y; } v; float s; }` -> HFA `[2 x float]` (`s0, s1`)
- *(Note: distinct from Issue 0286, which concerned nested unions inside structs/unions being erased to `[N x i64]` by `lower_term_with_subst`; this bug breaks even top-level non-nested floating-point `union`s on AAPCS64.)*

## Minimal Self-Contained Repro (`w91_4_aapcs64_union_hfa.fl`)
```flurry
union FloatPairU {
    a: f32,
    b: f32,
}
impl Clone for FloatPairU {
    fn clone(*self) -> Self { unsafe { FloatPairU { a: self.a.* } } }
}
impl Copy for FloatPairU {}

union DoublePairU {
    a: f64,
    b: f64,
}
impl Clone for DoublePairU {
    fn clone(*self) -> Self { unsafe { DoublePairU { a: self.a.* } } }
}
impl Copy for DoublePairU {}

^attrs.abi(.c)
struct Vec2f {
    x: f32,
    y: f32,
}
impl Clone for Vec2f {
    fn clone(*self) -> Self { Vec2f { x: self.x.*, y: self.y.* } }
}
impl Copy for Vec2f {}

union Vec2OrScalarU {
    v: Vec2f,
    s: f32,
}
impl Clone for Vec2OrScalarU {
    fn clone(*self) -> Self { unsafe { Vec2OrScalarU { v: self.v.* } } }
}
impl Copy for Vec2OrScalarU {}

^attrs.abi(.c)
pub fn id_float_u(u: FloatPairU) -> FloatPairU { return u; }

^attrs.abi(.c)
pub fn id_double_u(u: DoublePairU) -> DoublePairU { return u; }

^attrs.abi(.c)
pub fn id_vec2_u(u: Vec2OrScalarU) -> Vec2OrScalarU { return u; }

^attrs.abi(.c)
pub fn id_vec2_s(v: Vec2f) -> Vec2f { return v; }
```

## Exact Expected vs Actual Output (`luna-s1-upstream1` vs `clang --target=aarch64-linux-gnu`)
Commands:
```bash
clang --target=aarch64-linux-gnu -O2 -S -emit-llvm -o - w91_4_clang_ref.c | grep '^define '
luna-s1-upstream1 dump --emit llvm w91_4_aapcs64_union_hfa.fl --sysroot library-s1-upstream1 --target aarch64-unknown-linux-gnu | grep '^define.*id_'
```
- **Expected (Clang AAPCS64 reference)**:
  ```llvm
  define dso_local %union.FloatPairU @id_float_u([1 x float] alignstack(8) %0)      ; s0 -> s0
  define dso_local %union.DoublePairU @id_double_u([1 x double] alignstack(8) %0)   ; d0 -> d0
  define dso_local %union.Vec2OrScalarU @id_vec2_u([2 x float] alignstack(8) %0)    ; s0,s1 -> s0,s1
  define dso_local %struct.Vec2f @id_vec2_s([2 x float] alignstack(8) %0)           ; s0,s1 -> s0,s1
  ```
- **Actual (Luna AAPCS64)**:
  ```llvm
  define i32 @id_float_u(i32 %0) #1               ; WRONG: w0 -> w0 (GP integer!)
  define i64 @id_double_u(i64 %0) #1              ; WRONG: x0 -> x0 (GP integer!)
  define i64 @id_vec2_u(i64 %0) #1                ; WRONG: x0 -> x0 (GP integer!)
  define [2 x float] @id_vec2_s([2 x float] %0)   ; struct works, every union broken!
  ```

## Root Cause Analysis
1. In `compiler/fcu_iir/src/c_abi.rs:694-725`, `classify_c_abi_type` handles `DeclKind::Union` by calling `flatten_physical_type(&fphys, 0, ptr_bits, &mut leaves)` for every variant at offset `0`. For `FloatPairU { a: f32, b: f32 }`, `total_size = 4` while `leaves = [(off=0, sz=4, F32), (off=0, sz=4, F32)]` (`leaves.len() == 2`).
2. `classify_leaves_aggregate` then calls `detect_aapcs64_hfa(leaves, total_size, unaligned)` (`c_abi.rs:441-464`), which enforces struct-only invariants:
   ```rust
   let count = leaves.len() as u64;
   if total_size != count * elem_size { return None; } // 4 != 2 * 4 -> fails!
   for (idx, leaf) in leaves.iter().enumerate() {
       if ... || leaf.offset != (idx as u64) * elem_size { return None; } // 0 != 4 -> fails!
   }
   ```
3. Consequently, EVERY multi-variant floating-point `union` (including `union { f32, f32 }`, `union { f64, f64 }`, and `union { Vec2f, f32 }`) returns `None` from `detect_aapcs64_hfa` and falls through to the integer fallback (`i32` / `i64` in `w0`/`x0`), silently corrupting all ARM64 C FFI calls passing or returning floating-point unions.
4. *(Note: `c_abi.rs:705-711` also only substitutes top-level `TermData::Bound` generic args, missing compound generic union fields like `Vec2<T>`.)*
5. **Fix**: Perform recursive AAPCS64 HFA analysis directly on the Flurry type tree (`Struct` concatenates contiguous same-base HFAs up to 4 elements; `Union` is an HFA iff every non-empty variant is an HFA of the exact same fundamental FP type and `total_size` is a multiple `k * elem_size` with `1 <= k <= 4`, yielding `count = total_size / elem_size`).

## Formal Verification (`verify_w91_soundness.py`)
- **SAT (bug)**: For `union { a: f32, b: f32 }` (`total_size=4, leaves=[(0,4,F32),(0,4,F32)]`), AAPCS64 §4.3.5 requires HFA `[1 x float]`, whereas `detect_aapcs64_hfa` returns `None` (misclassifying as GP `i32`).
- **UNSAT (fix)**: Recursive union-aware HFA classification matches AAPCS64 §4.3.5 / Clang.
