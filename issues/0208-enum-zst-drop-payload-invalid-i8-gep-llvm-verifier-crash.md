# Issue 0208: Enum With ZST `Drop` Payloads Triggers Invalid `getelementptr i8` LLVM Verifier Crash

- **Severity**: Sev-1 (100%-valid safe Flurry enum & `std.sync.{mpsc_channel, mpmc_channel}<ZstDrop>()` crash `luna build` with LLVM verifier failure)
- **Status**: `Resolved` (fixed on `swarm/fix-backend`: `IirInstView::PtrField`/`PtrAnonField` returns `ptr` directly for `ZeroSized`, `UnitTag`, `PatternEnum`, and non-struct `SingleVariantPayload` enum representations instead of emitting invalid 2-index GEPs on scalar integers; regression-tested in `fcu_backend_codegen_soundness_e2e`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/llvm_emit.rs:8408-8429` (`IirInstView::PtrField` / `IirInstView::PtrAnonField`)

## Authoritative Contract

Any valid enum whose variants carry zero-sized `Drop` payloads (such as `enum E { A(Zst), B(Zst) }` or `std.sync.TrySendErr<ZstDrop>`) must compile cleanly and run the active variant's `Drop` glue without producing malformed LLVM IR.

## Minimal Self-Contained Repro

File: `tmp/formals/deep-audit/round-84a05d05/w64_wave4/w64_1e_enum_zst_drop_gep.fl`

```flurry
struct Zst {}
impl Drop for Zst {
    fn drop(*self) {}
}

enum E {
    A(Zst),
    B(Zst),
}

pub fn main() -> i32 {
    let e = E.A(Zst {});
    e match {
        .A(_) => 1,
        .B(_) => 2,
    }
}
```

(Also crashes `std.sync.mpsc_channel<ZstDrop>()` and `std.sync.mpmc_channel<ZstDrop>()` via `TrySendErr<ZstDrop>` in `w64_1a_channel_zst_double_drop.fl` and `w64_1d_channel_zst_send.fl`.)

## Exact Expected vs Actual Output

Commands:
```bash
LUNA=tmp/formals/deep-audit/luna-s1-wave18
SYS=tmp/formals/deep-audit/library-s1-wave18
$LUNA check tmp/formals/deep-audit/round-84a05d05/w64_wave4/w64_1e_enum_zst_drop_gep.fl --sysroot $SYS
$LUNA build tmp/formals/deep-audit/round-84a05d05/w64_wave4/w64_1e_enum_zst_drop_gep.fl --sysroot $SYS --opt-level 0 -o /tmp/w64_1e
```

- **Expected**: `CHECK=0`, `BUILD0=0`, runs and exits `1` (calling `Zst.drop` once).
- **Actual**:
  - `CHECK=0`
  - `BUILD0=1`:
    ```text
    luna: error: CGU `pkg0_mod0_s0` direct LLVM-C emission failed: (emit-error sink "LLVM module verification failed (pre-opt): Invalid indices for GEP pointer type!
      %ptr_fld = getelementptr inbounds nuw i8, ptr %load_0, i32 0, i32 0
    Invalid indices for GEP pointer type!
      %ptr_fld2 = getelementptr inbounds nuw i8, ptr %load_01, i32 0, i32 1
    Invalid indices for GEP pointer type!
      %ptr_fld5 = getelementptr inbounds nuw i8, ptr %load_04, i32 0, i32 0
    Invalid indices for GEP pointer type!
      %ptr_fld9 = getelementptr inbounds nuw i8, ptr %load_08, i32 0, i32 1
    ")
    ```

## Root Cause Analysis

In `compiler/fcu_iir/src/llvm_emit.rs:8408-8429`:
```rust
IirInstView::PtrField { pointer, index, .. }
| IirInstView::PtrAnonField { pointer, index } => {
    ...
    let struct_ty = self.lower_type(pointee_term);
    Ok(self.sink.build_struct_gep(struct_ty, ptr, index, "ptr_fld"))
}
```
When `pointee_term` is an enum whose variants all have zero-sized payloads (so total payload size is `0`), `self.lower_type(pointee_term)` lowers the enum to a bare integer tag type (`i8`, NOT a struct `{ i8, [N x i8] }`). However, enum drop-glue / tag+payload projection still emits `PtrAnonField { index: 0 }` (tag) and `PtrAnonField { index: 1 }` (payload), causing `build_struct_gep(i8, ptr, 0|1, "ptr_fld")` to emit an invalid 2-index GEP into scalar `i8`.

## Recommended Fix

In `compiler/fcu_iir/src/llvm_emit.rs:8408-8429`, handle non-struct lowered enum representations (tag-only scalar integer `i8`/`i16`/`i32` when payload is zero-sized):
- `index == 0` (discriminant tag): return `ptr` directly (the enum pointer IS the tag pointer).
- `index == 1` (zero-sized payload): return `ptr` directly (any aligned non-null pointer is valid for a ZST `Drop` call; no struct GEP on `i8`).
Also check `LoadPlace` / `StorePlace` / drop-glue emission for the same tag-only enum case.
