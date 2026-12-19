# Issue 0062: Struct Field Package-Private Visibility Unenforced Across Packages (Safe `Vec`/`Box` Memory Corruption & Sealed IIR Bypass) + Inline `mod` `private` Field Bypass

- **Severity**: Critical (Complete Memory Safety & Encapsulation Break — Arbitrary Memory Read/Write/Free in 4 Lines of Safe Flurry; Complete Bypass of `std` Invariants and `meta.compilation.IIR` Sealing)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (`dev@84a05d05`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs` (`check_struct_field_visibility` L19504-19540)
  - `compiler/fcu_elab/src/ingest.rs` (inline `mod` item `ModuleId` assignment L204, L481, L495)
- **Authoritative `docs/` Citations**:
  - [`docs/code-organization/visibility.md`](../docs/code-organization/visibility.md#L22-L30) (Three visibility tiers: unqualified default = **defining package only**; `private` = defining module and its submodules; `pub` = global)
  - [`docs/compilation/fcu-architecture/02-fcu-and-concurrency.md`](../docs/compilation/fcu-architecture/02-fcu-and-concurrency.md) & commit `3dba3116` (`meta.compilation.IIR.{Func, AccessToken}` sealing relies on non-public fields)

---

## Summary

Commit `0d9c08fe` introduced `check_struct_field_visibility` in `compiler/fcu_elab/src/exprs.rs:19504-19540`, but left **two severe visibility bypass holes**:

1. **Hole A — Package-private (`visibility == 0`, default) struct fields are NEVER checked across packages (`exprs.rs:19527`)**:
   ```rust
   if field_vis != Some(2) {
       return Ok(());
   }
   ```
   Per `docs/code-organization/visibility.md#L24-L30`, a field without `pub` or `private` has **`Package` visibility (`0`)** and MUST only be accessible inside the declaring package (`elab.pkg == meta.pkg`). Because `exprs.rs:19527` returns `Ok(())` for anything other than `Some(2)` (`Private`), **every external package can freely read, mutate, construct, and destructure ALL package-private fields of every struct in `std`, `builtin`, and `meta`**!
   - Every safety-critical `std` container (`Vec.raw_addr`, `Vec.raw_len`, `Vec.raw_cap`, `Box.raw_addr`, `Box.raw_layout`, `String`, `Arc`, `Mutex`, `Atomic`) and `meta.compilation.IIR.{Func, AccessToken}` (`raw_id`, `raw_is_verified`, `seal`) uses default package-private fields.
   - Result: **4 lines of 100% safe user code** can forge a `Box<i32>` or mutate `Vec.raw_addr` / `Vec.raw_len` to arbitrary addresses, causing immediate arbitrary memory read/write/free (`SIGSEGV`) without a single `unsafe` block!

2. **Hole B — Inline `mod` declarations do not create a child `ModuleId`, bypassing `private` (`visibility == 2`) fields (`ingest.rs:204, 481, 495`)**:
   - File-based submodules (`vault.fl`) receive a distinct child `ModuleId`, so `check_struct_field_visibility` catches `private` field accesses from outside.
   - Inline submodules (`pub mod inner { pub struct Secret { private key: i32 } }`) assign `Secret` the enclosing file's `mod_id` (`elab.module == meta.module`), so `is_module_within_subtree` trivially returns `true` — allowing code outside `mod inner` to read and mutate `s.key`, `s.ref.key.*`, and `w.ref.sec.key.*` with 0 diagnostics!

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: Arbitrary Memory Read/Free via Forged `std.mem.Box<i32>` in 100% Safe Flurry

File: [`tmp/formals/deep-audit/round-84a05d05/w2_confirm/forge_box_safe.fl`](../tmp/formals/deep-audit/round-84a05d05/w2_confirm/forge_box_safe.fl)

```flurry
use std.mem.{Box, Layout};

pub fn main() -> i32 {
    let lay? = Layout.of(i32) else { return 1i32; };
    -- Construct a forged Box<i32> pointing to arbitrary address 0x1234 in 100% SAFE code!
    let fake_box = Box<i32> { raw_addr: 0x1234usize, raw_layout: lay };
    fake_box.get()
}
```

- **Command**:
  ```bash
  tmp/formals/deep-audit/luna-current build tmp/formals/deep-audit/round-84a05d05/w2_confirm/forge_box_safe.fl \
    -o /tmp/forge_box --opt-level 0 --sysroot tmp/formals/deep-audit/round-84a05d05/library
  /tmp/forge_box
  ```
- **Expected**: `luna check` / `luna build` MUST reject constructing `Box<i32>` with package-private fields `raw_addr` / `raw_layout` from outside package `std` (diagnostic `E2271` / `E4012`).
- **Actual (`dev@84a05d05`)**:
  - `luna build`: **exit `0`** (0 diagnostics!)
  - Native execution: **`Segmentation fault (core dumped)` (`rc = 139`)** reading address `0x1234`!

### Repro 2: Mutating `std.collections.Vec` Internal Raw Pointer & Length in 100% Safe Flurry

File: [`tmp/formals/deep-audit/round-84a05d05/w2_confirm/vec_pkg_private_exploit.fl`](../tmp/formals/deep-audit/round-84a05d05/w2_confirm/vec_pkg_private_exploit.fl)

```flurry
use std.collections.Vec;

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.raw_len = 1000usize;
    v.raw_addr = 0x1000usize;
    if v.len() == 1000usize { 99i32 } else { 0i32 }
}
```

- **Expected**: Rejected at compile time (`raw_len` and `raw_addr` are package-private to `std`).
- **Actual (`dev@84a05d05`)**: `luna check` **exit `0`**; `luna build` **exit `0`**; native execution **`Segmentation fault (core dumped)` (`rc = 139`)**!

### Repro 3: Inline `mod` `private` Field Read & Mutation Bypass

Files:
- [`tmp/formals/deep-audit/round-84a05d05/w2_confirm/private_direct_test.fl`](../tmp/formals/deep-audit/round-84a05d05/w2_confirm/private_direct_test.fl)
- [`tmp/formals/deep-audit/round-84a05d05/w2_confirm/private_field_ptr_write.fl`](../tmp/formals/deep-audit/round-84a05d05/w2_confirm/private_field_ptr_write.fl)
- [`tmp/formals/deep-audit/round-84a05d05/w2_confirm/private_field_ptr_nested_read_write.fl`](../tmp/formals/deep-audit/round-84a05d05/w2_confirm/private_field_ptr_nested_read_write.fl)

```flurry
pub mod inner {
    pub struct Secret {
        private key: i32,
        pub tag: i32,
    }
    impl Secret {
        pub fn new() -> Secret = Secret { key: 10i32, tag: 1i32 };
        pub fn read_key(*self) -> i32 = self.key.*;
    }
}

pub fn main() -> i32 {
    var s = inner.Secret.new();
    let p = s.ref;
    p.key.* = 77i32;
    s.read_key()
}
```

- **Expected**: Rejected with `E2271` (`field 'key' of struct 'Secret' is private`).
- **Actual (`dev@84a05d05`)**: `luna check` **exit `0`**; `-O0` and `-O2` both exit with **`77`** (and `s.key` directly also passes with exit `0`; nested `w.ref.sec.key.* = 88i32` exits with **`88`**!).

---

## Root Cause Analysis & Recommended Fix

1. **`compiler/fcu_elab/src/exprs.rs:19527-19539` (`check_struct_field_visibility`)**:
   - Enforce all three tiers per `docs/code-organization/visibility.md`:
     - `Some(1)` (`Public`): always allowed.
     - `Some(0)` (`Package`, default): allowed iff `elab.pkg == meta.pkg`; otherwise emit `E2271` (`field '{field_name}' of struct '{struct_name}' is package-private to package '{pkg_name}'`).
     - `Some(2)` (`Private`): allowed iff `elab.pkg == meta.pkg && is_module_within_subtree(elab.pt.fcu, elab.module, meta.module)`; otherwise emit `E2271`.
   - Verify all field access paths — direct reads, writes, `PtrField` (`p.field`), `p.*.field`, struct literals, struct update syntax, and destructuring patterns — invoke `check_struct_field_visibility`.
2. **`compiler/fcu_elab/src/ingest.rs`**:
   - Register distinct child `ModuleId`s in `fcu.modules` (with parent pointing to the enclosing module) when ingesting inline `mod foo { ... }` blocks, and assign items inside inline `mod foo` to that child `ModuleId` so `is_module_within_subtree` accurately enforces `private` boundaries for inline modules as well as file-based modules.
