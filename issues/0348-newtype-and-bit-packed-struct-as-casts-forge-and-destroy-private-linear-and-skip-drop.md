# Issue 0348 · `^attrs.packed.bit` struct and `newtype` `.as(...)` casts forge/destroy cross-module private `Linear` capability tokens and silently skip `Drop.drop` in 100%-safe code

- **Severity**: Sev-0 (100%-safe cross-module forging and destruction of private `Linear` capability tokens + silent `Drop.drop` bypass)
- **Status**: Resolved on `swarm/fix-elab` (`^attrs.packed.bit` fixed in `26f0acf0`; `newtype = pub Underlying` syntax, defining-module visibility, `Linear` cross-module encapsulation, and safe `Drop` unwrap rejection landed per DR-0021 Option A)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:23823-23912` (`is_valid_as_cast` & `bit_packed_struct_has_restricted_domain` for `^attrs.packed.bit` structs)
  - `compiler/fcu_elab/src/exprs.rs:23504-23516, 23838-23840` (`is_direct_newtype_cast` for `newtype`)
- **Authoritative Spec**:
  - `docs/resource-management/once-clone-copy.md` §Linear (L101-112): `Linear` resources must never be forged from arbitrary values or discarded without legal consumption.
  - `docs/resource-management/drop-elaboration.md` §正式定义 (L20-34): values implementing `Drop` must execute their `Drop.drop` cleanup when leaving scope.
  - Note: Distinct from fixed Issue `0036` (which covered arbitrary cross-type transmutes through unrelated newtypes, payload enums, and `char`). Here, even a **single direct** `newtype` or `^attrs.packed.bit` `.as(...)` edge bypasses `Linear`, `Drop`, and cross-module private-field encapsulation. See also design companion `tmp/flurry-design-review/DR-0021-newtype-as-cast-visibility-and-linear-drop-semantics.md` for `newtype` representation visibility rules.

---

## Root Cause Analysis

1. **`^attrs.packed.bit` struct `.as(...)` (`compiler/fcu_elab/src/exprs.rs:23823-23912`)**:
   ```rust
   if is_bit_packed_struct(src) && (is_int(dst) || is_bv(dst)) {
       return true;
   }
   if (is_int(src) || is_bv(src)) && is_bit_packed_struct(dst) {
       return in_unsafe || !bit_packed_struct_has_restricted_domain(fcu, dst, 0);
   }
   ```
   - `bit_packed_struct_has_restricted_domain` only inspects whether field types have restricted bit patterns (`char` or sparse pattern enums). It **never checks**:
     1. Whether `dst` (or any nested field) is **`Linear`** — allowing `42u8.as(secret.PackedToken)` to forge a `Linear` token out of thin air!
     2. Whether `dst` has **inaccessible private fields** at the cast site — allowing external callers to construct/extract private fields of a cross-module `^attrs.packed.bit` struct!
   - In the reverse direction (`is_bit_packed_struct(src) && (is_int(dst) || is_bv(dst))`), `is_valid_as_cast` unconditionally returns `true` — **never checking `Linear`, `Drop`, or private field visibility**! Thus `tok.as(u8)` destroys a cross-module private `Linear` token, and `PackedGuard { id: 42u8 }.as(u8)` **silently skips `PackedGuard.drop`**!

2. **`newtype` `.as(...)` (`compiler/fcu_elab/src/exprs.rs:23504-23516, 23838-23840`)**:
   - `is_direct_newtype_cast` unconditionally returns `true` for `Underlying -> Newtype` and `Newtype -> Underlying`, **without checking `Linear`, `Drop`, or module visibility**.
   - `42i32.as(secret.TxToken)` forges a cross-module `Linear` `newtype` token; `tok.as(i32)` destroys it; and `Guard(42).as(i32)` silently skips `Guard.drop` (even when `Guard.drop` calls `runtime_abort()`)!

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: Cross-Module Forgery & Destruction of Private `Linear` `^attrs.packed.bit` Struct (`w102_3d_bitpacked_as_private_linear.fl` & `w102_3h_bitpacked_as_destroys_linear.fl`)
```flurry
mod secret {
    ^attrs.packed.bit
    pub struct PackedToken {
        code: u8,
    }
    impl Linear for PackedToken {}

    pub fn mint() -> PackedToken { PackedToken { code: 42u8 } }
    pub fn consume(t: PackedToken) -> i32 {
        let PackedToken { code } = t;
        code.as(i32)
    }
}

fn main() -> i32 {
    // 1. Forge cross-module private Linear struct from raw u8:
    let forged: secret.PackedToken = 42u8.as(secret.PackedToken);
    let r = secret.consume(forged);
    // 2. Destroy minted Linear struct into raw u8:
    let tok = secret.mint();
    let _ = tok.as(u8);
    r
}
```
- **Expected**: Compile-time error (`E2269`) rejecting `.as(...)` bit-cast into/out of `Linear` or private-field `^attrs.packed.bit` structs.
- **Actual (`luna-s1-astra4`)**: Both `w102_3d` (forge) and `w102_3h` (destroy) pass **`CHECK=0 | B0=0 B2=0 | O0_RC=42 | O2_RC=42`**!

### Repro 2: Silent `Drop.drop` Skip on `^attrs.packed.bit` Struct & `newtype` (`w102_3c_bitpacked_as_skips_drop.fl` & `w102_3b_newtype_as_skips_drop.fl`)
```flurry
^attrs.packed.bit
struct PackedGuard { id: u8 }
impl Drop for PackedGuard {
    fn drop(*self) -> void { builtin.control.runtime_abort(); }
}

fn main() -> i32 {
    let g = PackedGuard { id: 42u8 };
    let v: u8 = g.as(u8);
    v.as(i32)
}
```
```flurry
newtype Guard = i32;
impl Drop for Guard {
    fn drop(*self) -> void { builtin.control.runtime_abort(); }
}

fn main() -> i32 {
    let g = Guard(42);
    g.as(i32)
}
```
- **Expected**: Compile-time error rejecting `.as(...)` unwrapping that bypasses `Drop` (or running `Drop.drop` / aborting).
- **Actual (`luna-s1-astra4`)**: Both pass **`CHECK=0 | B0=0 B2=0 | O0_RC=42 | O2_RC=42`** (`runtime_abort()` inside `Drop.drop` NEVER runs!).

### Repro 3: Cross-Module Forgery & Destruction of `Linear` `newtype` (`w102_3a_newtype_as_forges_private_linear.fl` & `w102_2b_newtype_as_destroys_private_linear.fl`)
- `let forged: secret.TxToken = 42i32.as(secret.TxToken); secret.consume(forged)`: **`CHECK=0 | B0=0 B2=0 | O0_RC=42 | O2_RC=42`**!
- `let tok = secret.mint(); tok.as(i32)`: **`CHECK=0 | B0=0 B2=0 | O0_RC=42 | O2_RC=42`**!

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w102_wave42/verify_w102_soundness.py`:
- `0348`: **SAT** witness (`is_linear=True, domain_restricted=False => cast_allowed=True`); **UNSAT** when `.as(...)` rejects `Linear`, `Drop`, and inaccessible private fields.

---

## Recommended Fix

1. In `compiler/fcu_elab/src/exprs.rs` (`is_valid_as_cast` / `bit_packed_struct_has_restricted_domain`):
   - Reject safe `int/BitVec <-> ^attrs.packed.bit` `.as(...)` casts whenever the struct is `Linear`, implements `Drop` (directly or transitively), or has any field not visible at the cast site.
2. For `newtype` `.as(...)`:
   - Reject `.as(Underlying)` in safe code when the `newtype` implements `Drop` (without consuming/discharging `Drop` legally) or is a cross-module `Linear` / private-representation `newtype` (coordinate final visibility semantics with `DR-0021`).
