# Issue 0283: `^attrs.packed.bit` Structs Crash LLVM on `*S` Field Deref & `newtype` Float Fields, and Silently Corrupt Adjacent Fields on `BitVec<0>` Writes

- **Severity**: Sev-0 (Silent memory/field corruption at both `-O0` and `-O2` when writing a `BitVec<0>` field inside `^attrs.packed.bit`, plus pre-opt LLVM module verifier crashes on valid `*BitPacked` pointer field reads and `newtype`-over-float fields)
- **Status**: `Resolved` (fixed on `swarm/fix-backend`: zero-width `BitVec<0>` fields are skipped/zero-returned across bit-packed struct init, field extraction, `ReadPtr`/`WritePtr`, `emit_const_term_val`, `emit_const_term_for_phys`, and pattern matching; `is_float_term` unwraps `DeclKind::Newtype` transitively; `*BitPacked` `PtrField` read/write verified at O0/O2 in `fcu_backend_codegen_soundness_e2e`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/llvm_emit.rs:5683, 7357` (`bit_w.max(1)` clamps zero-width `BitVec<0>` fields to 1-bit updates, corrupting bit 0 of the adjacent field)
  - `compiler/fcu_iir/src/llvm_emit.rs:5666, 7341, 7587` (`is_float_term` misses `DeclKind::Newtype` wrapping `f16`/`bf16`/`f32`/`f64`, emitting invalid `zext float`)
  - `compiler/fcu_elab/src/exprs.rs:19497-19507` & `compiler/fcu_iir/src/llvm_emit.rs:8418-8439` (`allow_packed_ptr` admits `p.val.*` through `p: *BitPacked`, emitting `PtrField` -> invalid `getelementptr i9, ptr, 0, 1`)

## Authoritative Specification
- `docs/type/user-defined-types/structs.md` (§紧凑布局, `^attrs.packed.bit`) & `docs/types/bitvec.md`:
  - Writing a zero-width `BitVec<0>` field MUST be a no-op and MUST NEVER modify adjacent bits in the bit-packed struct.
  - `newtype` wrappers over float primitives (`f16`/`bf16`/`f32`/`f64`) are valid bit-POD fields in `^attrs.packed.bit` structs and must bitcast to/from their bit-width integer representation.
  - Reading/writing a field through `*BitPacked` (`p.val.*` / `p.val.* = v`) must either lower via whole-integer bit extraction / read-modify-write (never an LLVM struct GEP on an integer type!) or be explicitly rejected with `E2211` before codegen.

## Minimal Self-Contained Repros

### Repro A — `BitVec<0>` Field Write Silently Corrupts Adjacent Field (`w86_1c_bit_packed_zero_field.fl`)
```flurry
^attrs.packed.bit
struct BitWithZero {
    flag: bool,
    empty: BitVec<0>,
    val: u8,
}

^attrs.compilation.inline_never
fn test_bit_packed_zero_field() -> u8 {
    let b1: BitVec<1> = 0b0;
    let z: BitVec<0> = b1[0..0];
    var s2 = BitWithZero { flag: true, empty: z, val: 0xFFu8 };
    -- Expected: `s2.val` remains 0xFF (255).
    -- Actual: `s2.empty = z` clears bit 0 of `s2.val` -> 0xFE (254)!
    s2.empty = z;
    return s2.val;
}

fn main() -> i32 {
    return test_bit_packed_zero_field().as(i32);
}
```

### Repro B — `newtype` Over `f32` Crashes LLVM Verifier (`w86_1b_bit_packed_newtype_float.fl`)
```flurry
newtype MyF32 = f32;

^attrs.packed.bit
struct BitWithNewtypeFloat {
    flag: bool,
    x: MyF32,
}

^attrs.compilation.inline_never
fn test_bit_packed_newtype_float() -> i32 {
    let s = BitWithNewtypeFloat { flag: true, x: MyF32(42.0f32) };
    let f: f32 = s.x.as(f32);
    return f.as(i32);
}

fn main() -> i32 {
    return test_bit_packed_newtype_float();
}
```

### Repro C — `p.val.*` Through `*BitPacked` Crashes LLVM Verifier (`w86_1_bit_packed_ptr_field.fl`)
```flurry
^attrs.packed.bit
struct BitFlags {
    flag: bool,
    val: u8,
}

^attrs.compilation.inline_never
fn test_ptr_field_on_bit_packed() -> u8 {
    var bf = BitFlags { flag: true, val: 42u8 };
    let p: *BitFlags = bf.ref;
    return p.val.*;
}

fn main() -> i32 {
    return test_ptr_field_on_bit_packed().as(i32);
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Repro A (`w86_1c`)**:
  - **Expected**: `O0=255 | O2=255`.
  - **Actual**: `check_rc=0`, **`O0=254 | O2=254`** — `s2.empty = z;` silently clobbers bit 0 of adjacent field `s2.val`!
- **Repro B (`w86_1b`)**:
  - **Expected**: `O0=42 | O2=42`.
  - **Actual**: `check_rc=0`, **build fails at both `-O0` and `-O2`** with:
    `LLVM module verification failed (pre-opt): ZExt only operates on integer: %bu_zext = zext float 4.200000e+01 to i33`
- **Repro C (`w86_1`)**:
  - **Expected**: Either `O0=42 | O2=42` (via bit extraction on `*p`) or `E2211` at `luna check`.
  - **Actual**: `check_rc=0`, **build fails at both `-O0` and `-O2`** with:
    `LLVM module verification failed (pre-opt): Invalid indices for GEP pointer type! %ptr_fld = getelementptr inbounds nuw i9, ptr %load_1, i32 0, i32 1`

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w86_wave26/verify_w86_soundness.py::verify_0283_bit_packed_zero_width_corruption`:
- Counterexample: `[val_before = 255, val_after = 254]` (SAT).
- Fix soundness: skipping `build_bit_update` when `bit_w == 0` proves `val_after != val_before` UNSAT.

## Root Cause Analysis
1. **Zero-width corruption (`llvm_emit.rs:5683, 7357`)**: `bit_packed_struct_fields` records `bit_w == 0` for `BitVec<0>`, placing the next field `val` at the exact same `bit_off` (`1`). Both struct construction (`7357`) and `StorePlace` (`5683`) pass `bit_w.max(1)` (`1`!) to `build_bit_update`, clearing and overwriting bit 0 of the following field!
2. **`newtype` float crash (`llvm_emit.rs:5666, 7341, 7587`)**: `term_bit_packed_width` unwraps `DeclKind::Newtype` to `f32` (`width = 32`), and `lower_type(MyF32)` lowers to LLVM `float`, yet `is_float_term` checks only `TermData::Primitive(F16|Bf16|F32|F64)` without unwrapping `DeclKind::Newtype`, skipping the `BitConvert` (`bitcast float -> i32`) before `build_bit_update` / after `build_bit_extract`.
3. **`PtrField` on `*BitPacked` (`exprs.rs:19497`, `llvm_emit.rs:8418-8439`)**: `elaborate_projection_inner` sets `allow_packed_ptr = true` for `p.val.*`, skipping `E2211` for `PackedMode::Bit` and emitting `IirInstView::PtrField`, which then calls `build_struct_gep` on the bit-packed LLVM integer `i9`.

## Recommended Fix
1. In `llvm_emit.rs:5680, 7354, 7584`, treat `bit_w == 0` as a no-op (return zero `i1` on extract, skip `build_bit_update` on insert/store).
2. Unwrap `DeclKind::Newtype` (transitively) in `is_float_term` (or check `matches!(lower_term_to_physical_type(self.fcu, ft), PhysicalLlvmType::Float16 | BFloat16 | Float32 | Float64)`).
3. Either handle `ReadPtr(PtrField)` / `WritePtr(PtrField)` on `PackedMode::Bit` via whole-integer bit extraction / read-modify-write (and never allow escaping `PtrField` on `PackedMode::Bit`), or reject `PtrField` on `PackedMode::Bit` with `E2211` in `elaborate_projection_inner` even when `allow_packed_ptr` is `true` (requiring `p.*.val`).
