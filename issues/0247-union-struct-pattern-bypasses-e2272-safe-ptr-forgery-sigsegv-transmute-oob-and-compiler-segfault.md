# Issue 0247 · `union` struct-pattern destructuring bypasses `E2272` (`unsafe` check) -> 100%-safe arbitrary pointer forgery `SIGSEGV` (`O0=139 | O2=139`), universal `Copy` transmute (`O0=42 | O2=42`), OOB stack GEP, and `luna build` compiler `SIGSEGV` (`exit 139`)

- **Severity**: **Sev-0** (Complete bypass of `unsafe` boundary on untagged `union` reads — 4-line 100%-safe arbitrary pointer forgery `SIGSEGV`, universal `Copy` bit-punning transmute, OOB stack read on field index `>= 1`, and compiler `SIGSEGV` crash on by-value union patterns)
- **Status**: Resolved — `fcu_elab` `E2272` `unsafe` check for union struct patterns (`swarm/fix-elab`) and `fcu_iir/src/llvm_emit.rs` offset-0 by-value & `*union` pattern lowering (`cac142b4`) both landed on `dev` with O0/O2 E2E regression tests.
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/patterns.rs:1683-1800, 5008-5059` (`OwnedPatternKind::Struct` & `resolve_struct_or_variant_fields` omit `DeclKind::Union` `IN_UNSAFE` / `E2272` check)
  - `compiler/fcu_iir/src/llvm_emit.rs` (by-value `DeclKind::Union` pattern lowering segfaults LLVM C emission; `*union` pattern for field `i >= 1` emits OOB GEP on 1-field `{ [N x i8] }` union representation)

## Authoritative `docs/` Citations

- `docs/type/` & `docs/program-verification/safety.md`: Reading any field of an untagged `union` performs unchecked bit-level reinterpretation of shared storage and MUST require an `unsafe` block or function (`E2272`), whether accessed via `.field` projection (`u.ptr`, `up.ptr`) or via pattern destructuring (`let U { ptr } = u`, `let U { ptr } = u.ref`, `u.ref match { U { ptr } => ... }`).
- Even inside `unsafe`, pattern destructuring a `union` MUST project byte offset `0` cast to the target field type (not struct field index `i` on the 1-field LLVM backing struct `{ [N x i8] }`) and MUST NEVER crash the compiler.

## Root Cause Analysis

1. **Missing `E2272` check in `patterns.rs`**:
   Field-projection elaboration (`compiler/fcu_elab/src/exprs.rs:19402-19421, 19515-19535`) explicitly checks `hdr.kind == DeclKind::Union && !elab.modal.contains(UnitModalFlags::IN_UNSAFE)` and rejects safe union field reads with `E2272`.
   However, `OwnedPatternKind::Struct` in `compiler/fcu_elab/src/patterns.rs:1683-1800` delegates to `resolve_struct_or_variant_fields` (`patterns.rs:5008-5059`), which treats `DeclKind::Union` identically to `DeclKind::Struct` without ANY `IN_UNSAFE` check!
   Thus `let EvilPtr { ptr } = u.ref;`, `u.ref match { EvilPtr { ptr } => ... }`, and by-value `let EvilPtr { ptr } = u;` all pass `luna check` (`check_rc=0`) in 100%-safe code!

2. **Codegen corruption & compiler `SIGSEGV` in `llvm_emit.rs`**:
   - For **`*union` field index `0`** (`union EvilPtr { ptr: *u64, addr: usize }`, `let EvilPtr { ptr } = u.ref;`), LLVM emits a GEP to offset `0` typed as `**u64`, compiling cleanly into a **100%-safe arbitrary pointer forgery (`0x4141414141414141 -> *u64 -> SIGSEGV`)** and **100%-safe universal `Copy` transmute (`1.0f64 -> 0x3FF0000000000000u64`, `*u64 -> usize`)**!
   - For **`*union` field index `i >= 1`** (`union BitPun { f: f64, bits: u64 }`, `let BitPun { bits } = u.ref;`), LLVM lowers `BitPun` as a 1-field byte-array struct `{ [8 x i8] }` and emits a GEP to field index `1` — **reading/writing 8 bytes PAST the union on the stack (OOB stack memory corruption)**!
   - For **by-value `let EvilPtr { ptr } = u;` / `u match { EvilPtr { ptr } => ... }`**, `luna build` itself **SEGFAULTS (`exit 139`, core dumped)** during LLVM C emission!

## Minimal Self-Contained Repros

### Repro 1 — 4-Line 100%-Safe Arbitrary Pointer Forgery `SIGSEGV` (`O0=139 | O2=139`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w77_wave17/w77_1g_union_ptr_pattern.fl`:

```flurry
union EvilPtr {
    ptr: *u64,
    addr: usize,
}

fn main() -> i32 {
    let u = EvilPtr { addr: 0x4141414141414141usize };
    let EvilPtr { ptr } = u.ref;
    return ptr.*.*.as(i32);
}
```

### Repro 2 — 100%-Safe Universal `Copy` Transmute (`f64 -> u64`) & Raw Address Leak (`*u64 -> usize`) (`O0=42 | O2=42`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w77_wave17/w77_1j_union_field0_bitpun.fl`:

```flurry
union BitPun0 {
    bits: u64,
    f: f64,
}

union PtrLeak0 {
    addr: usize,
    p: *u64,
}

fn main() -> i32 {
    let u = BitPun0 { f: 1.0f64 };
    let BitPun0 { bits } = u.ref;
    var x: u64 = 7u64;
    let pu = PtrLeak0 { p: x.ref };
    let addr = pu.ref match {
        PtrLeak0 { addr } => addr.*,
    };
    if bits.* == 0x3FF0000000000000u64 and addr != 0usize {
        return 42;
    }
    return 1;
}
```

### Repro 3 — By-Value Union Pattern Passes `check` (`0`) and Segfaults `luna build` (`exit 139`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w77_wave17/w77_1c_union_pattern_safe_transmute_sigsegv.fl`:
```flurry
union EvilPtr { addr: usize, ptr: *u64 }
fn main() -> i32 {
    let u = EvilPtr { addr: 0x4141414141414141usize };
    let EvilPtr { ptr } = u;
    return ptr.*.as(i32);
}
```

## Exact Expected vs Actual Output

| Repro | Expected | Actual `check` | Actual `build` & Run |
|---|---|---:|---|
| `w77_1g_union_ptr_pattern.fl` | Reject `E2272`: union field read requires `unsafe` | **`0` (false accept)** | **`O0=139 (SIGSEGV) \| O2=139 (SIGSEGV)`** |
| `w77_1j_union_field0_bitpun.fl` | Reject `E2272`: union field read requires `unsafe` | **`0` (false accept)** | **`O0=42 \| O2=42` (safe transmute!)** |
| `w77_1i_union_ptr_pattern_safe_transmute.fl` (field 1) | Reject `E2272` (and in `unsafe`, read offset `0`) | **`0` (false accept)** | `O0=1 \| O2=1` (read OOB garbage at offset +8!) |
| `w77_1c_union_pattern_safe_transmute_sigsegv.fl` | Reject `E2272` (and in `unsafe`, never crash compiler) | **`0` (false accept)** | **`luna build` SEGFAULT (`rc0=139, rc2=139`)** |

## Formal Z3 Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w77_wave17/verify_w77_soundness.py`:
- Spec requires `is_union => in_unsafe`; omitting the check for `via_pattern == True` admits a **SAT** counterexample (`is_union=True, in_unsafe=False, via_pattern=True`).
- On a 1-field LLVM union backing struct (`llvm_struct_fields == 1`), any `field_idx >= 1` yields `field_idx >= llvm_struct_fields` (**SAT** OOB GEP).

## Recommended Fix

1. In `compiler/fcu_elab/src/patterns.rs` (`OwnedPatternKind::Struct` / `resolve_struct_or_variant_fields`): if `hdr.kind == DeclKind::Union` and `!elab.modal.contains(UnitModalFlags::IN_UNSAFE)` and `!elab.modal.contains(UnitModalFlags::IN_SPEC)`, emit **`E2272`** (`reading field ... of union ... in pattern requires an unsafe block or function`), mirroring `exprs.rs:19402-19421` and `19515-19535` (and also enforce field visibility checks on union patterns!).
2. In `compiler/fcu_iir/src/llvm_emit.rs` (pattern field extraction for `DeclKind::Union` inside `unsafe`): lower EVERY union field pattern (both by-value and pointer) as a byte-offset-0 bitcast/load/pointer-cast to the target field's LLVM type, NEVER as struct field GEP/extractvalue at `field_idx`.
