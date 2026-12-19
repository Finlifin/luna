# Issue 0286: C ABI (`c_abi.rs`) Misclassifies Structs and Nested Unions Containing Float `union`s as INTEGER (`i64`) Instead of SSE (`double`/`xmm0`) — Silent FFI Corruption

- **Severity**: Sev-0 (Silent x86_64 SysV AMD64 & AArch64 AAPCS64 C FFI register-class mismatch: Flurry passes/returns structs and nested unions wrapping floating-point `union`s in `rdi`/`rax` while C reads/writes `xmm0`)
- **Status**: `Resolved` (fixed on `swarm/fix-backend`: `flatten_term_for_c_abi` recursively flattens semantic `TermId`s through structs, unions, newtypes, tuples, records, fixed arrays, and generic substitutions so nested float unions preserve `SSE` classification and never leak raw union `[N x i64]` storage via `Direct`; regression-tested in `fcu_iir::c_abi` and `fcu_abi_round4_volatile_and_cabi_e2e`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/c_abi.rs:694-737` (`classify_c_abi_type` only flattens `DeclKind::Union` fields at the top level, delegating nested unions inside `Struct` or `Union` to `lower_term_to_physical_type`)
  - `compiler/fcu_iir/src/llvm_emit.rs:1339-1355` (`lower_term_with_subst` lowers every `DeclKind::Union` to integer byte/word array `union_payload_physical_type` e.g. `[1 x i64]`, erasing floating-point `SSE` / HFA field classification)

## Authoritative Specification
- System V AMD64 ABI (§3.2.3 Parameter Passing — Aggregate Classification) & `docs/ffi/c-abi.md`:
  - Classification of a `struct` or `union` merges the classes of all fields recursively across each eightbyte: `union { double a; float b; }` has class `SSE`, and any `struct { union { double a; float b; } u; }` or `union { FloatUnion inner; float y; }` MUST likewise classify as `SSE` (`double` in `%xmm0`, never `INTEGER` in `%rdi`/`%rax`).
  - On AArch64 AAPCS64, the same bug breaks HFA detection for structs containing floating-point unions.

## Minimal Self-Contained Repro (`w86_5_c_abi_struct_union_sse_misclass.fl`)
```flurry
union FloatUnion {
    a: f64,
    b: f32,
}
impl Clone for FloatUnion {
    fn clone(*self) -> Self {
        unsafe { FloatUnion { a: self.a.* } }
    }
}
impl Copy for FloatUnion {}

struct WrapUnion {
    u: FloatUnion,
}

union OuterUnion {
    inner: FloatUnion,
    y: f32,
}

^attrs.abi(.c)
pub fn flurry_id_union(u: FloatUnion) -> FloatUnion {
    return u;
}

^attrs.abi(.c)
pub fn flurry_id_wrap_union(w: WrapUnion) -> WrapUnion {
    return w;
}

^attrs.abi(.c)
pub fn flurry_id_outer_union(o: OuterUnion) -> OuterUnion {
    return o;
}

fn main() -> i32 {
    let u = FloatUnion { a: 42.0f64 };
    let _ = flurry_id_union(u);
    let w = WrapUnion { u: FloatUnion { a: 42.0f64 } };
    let r = flurry_id_wrap_union(w);
    let o = OuterUnion { inner: FloatUnion { a: 42.0f64 } };
    let _ = flurry_id_outer_union(o);
    return unsafe { r.u.a }.as(i32);
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`) vs system `cc -O2 -S` (`x86_64-linux-gnu`):
- **Expected** (GCC SysV AMD64 reference: all three pass & return in `%xmm0`):
  ```asm
  c_add_union:       addsd .LC0(%rip), %xmm0 ; ret
  c_add_wrap_union:  addsd .LC0(%rip), %xmm0 ; ret
  c_add_outer_union: addsd .LC0(%rip), %xmm0 ; ret
  ```
  All three LLVM signatures MUST be `define double @flurry_id_*(double %0)`.
- **Actual** (`luna dump --emit llvm`):
  ```llvm
  define double @flurry_id_union(double %0) #1 {
  define { [1 x i64] } @flurry_id_wrap_union({ [1 x i64] } %0) #1 {
  define i64 @flurry_id_outer_union(i64 %0) #1 {
  ```
  Both `flurry_id_wrap_union` and `flurry_id_outer_union` pass and return in **integer registers (`%rdi`/`%rax`)** instead of **`%xmm0`**, silently corrupting every C FFI call exchanging structs or nested unions containing float unions!

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w86_wave26/verify_w86_soundness.py::verify_0286_c_abi_nested_float_union`:
- Counterexample: `[flattens_nested_union_recursively = False]` -> `flurry_class == INTEGER != SSE` (SAT).
- Fix soundness: `flattens_nested_union_recursively == True` proves ABI mismatch UNSAT.

## Root Cause Analysis
In `compiler/fcu_iir/src/c_abi.rs:694-737`:
1. Top-level `DeclKind::Union` (`line 694`) iterates over union fields and flattens each field's `lower_term_to_physical_type(fcu, fty)` at offset 0 — which works ONLY when the union field itself is not another `Union` (or a `Struct` containing a `Union`)!
2. When a `Union` appears inside a `Struct` (`WrapUnion`) or inside another `Union` (`OuterUnion`), `lower_term_to_physical_type` (`llvm_emit.rs:1339-1355`) erases the union's field types into `union_payload_physical_type(max_bytes, max_align)` (`[1 x i64]`), so `flatten_physical_type` sees only `LeafKind::Integer` instead of `LeafKind::Float64`/`Float32`!
3. Also note `c_abi.rs:706` substitutes only top-level `TermData::Bound` in generic unions instead of full `resolve_bound_term`.

## Recommended Fix
Add a recursive `flatten_term_for_c_abi(fcu, term, subst_args, base_offset, ptr_bits, out_leaves, depth)` directly over semantic `TermId`s (recursing into `Struct`, `Union` at `base_offset`, `Newtype`, `Array`, `Tuple`, etc., using full `resolve_bound_term` substitution) and call it from `classify_c_abi_type` (and HFA detection) so nested unions inside structs or other unions preserve exact `SSE` / `FLOAT` / `HFA` leaf classes.
