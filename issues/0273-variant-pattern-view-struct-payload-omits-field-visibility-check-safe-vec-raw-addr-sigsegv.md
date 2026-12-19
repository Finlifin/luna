# Issue 0273: `elaborate_struct_payload_fields` (`VariantPatternView`) Omits `check_struct_field_visibility` — Safe Overwrite of Private `Vec.raw_addr` & `SIGSEGV`

- **Severity**: Sev-0 (2nd-order bypass of Issue `0062`: 10-line safe `VariantPatternView` extracts writable `*usize` pointers to cross-package package-private `Vec.raw_addr` / `Vec.raw_len`, causing 100%-safe arbitrary memory read/write `SIGSEGV` at both `-O0` and `-O2`)
- **Status**: Resolved on `swarm/fix-elab` (`elaborate_struct_payload_fields` now enforces `check_struct_pattern_access` including `E2271` field visibility, `E2272` union `unsafe` checks, and DR-0020 owning destructuring checks)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/patterns.rs:6715-6835` (`elaborate_struct_payload_fields` validates field existence at line `6772` but never calls `crate::exprs::check_struct_field_visibility`)

## Authoritative Specification
- `docs/code-organization/visibility.md`:
  - Package-private and `private` struct fields must not be readable, writable, or destructurable from outside their permitted package/module scope, including through `VariantPatternView` struct-payload patterns (`.tag { field, ... }`).

## Minimal Self-Contained Repro (`w83_5b_variant_view_struct_pattern_private_fields_sigsegv.fl`)
```flurry
use std.collections.Vec;

enum PeekTag {
    peek,
}

pure comptime fn peek_view(tag: Symbol) -> Type {
    return *Vec<u64>;
}

struct VecPeek {
    v: *Vec<u64>,
}

impl VariantPatternView for VecPeek {
    assoc Tag: Type = PeekTag;
    assoc View: pure comptime fn(Symbol) -> Type = peek_view;

    fn variant_pattern_view_tag(*self) -> PeekTag {
        return PeekTag.peek;
    }

    fn variant_pattern_view_payload(*self, comptime tag: Symbol) -> *Vec<u64> {
        return self.v.*;
    }
}

fn overwrite_private_vec_raw_addr() -> u64 {
    var v = Vec<u64>.new();
    v.push(42u64);
    let pk = VecPeek { v: v.ref };
    pk match {
        .peek { raw_addr, raw_len, ... } => {
            -- `raw_addr` and `raw_len` are package-private fields of `std.collections.Vec`!
            -- Must fail with E2271; instead yields writable `*usize` pointers directly into `v`!
            raw_addr.* = 1usize;
            raw_len.* = 1usize;
        },
        _ => {},
    };
    return v[0].*;
}

fn main() -> i32 {
    return overwrite_private_vec_raw_addr().as(i32);
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Expected**: `luna check` must reject `.peek { raw_addr, raw_len, ... }` with `E2271` because `raw_addr` and `raw_len` are package-private fields of `std.collections.Vec`.
- **Actual**: `luna check` exits `0` with zero diagnostics; compiled binary overwrites `v.raw_addr` to `1usize`, dereferences address `0x1`, and crashes with **`O0=139 (SIGSEGV) | O2=139 (SIGSEGV)`**!

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w83_wave23/verify_w83_soundness.py::verify_0273_variant_view_struct_pattern_field_visibility`:
- Counterexample: `[caller_pkg = 1, struct_pkg = 0, field_is_pub = False, variant_view_checks_vis = False]`.

## Root Cause Analysis
In `compiler/fcu_elab/src/patterns.rs:6770-6785`, `elaborate_struct_payload_fields` verifies that each field name `fp.name` exists in `ordered_fields`, but completely omits calling `crate::exprs::check_struct_field_visibility(exec, elab, decl, idx, &fp.name, fp.span)` (unlike `OwnedPatternKind::Struct` at `patterns.rs:1801`). Because `view_ty` can be any struct or pointer-to-struct (`*Vec<u64>`, `*Box<u64>`, `*OnceLock<T>`, `*meta.compilation.IIR.Func`), a user-defined `VariantPatternView` bypasses struct field encapsulation for every type in the program.

## Recommended Fix
In `compiler/fcu_elab/src/patterns.rs:6770-6785`, when `!is_enum` and `let Some(decl) = nom_decl`, call `crate::exprs::check_struct_field_visibility(exec, elab, decl, idx, &fp.name, fp.span)?;` for every field pattern `fp` in `fields` (matching `patterns.rs:1801`). Also audit any other struct-pattern destructuring paths in `patterns.rs` to ensure every nominal field destructure goes through `check_struct_field_visibility`.
