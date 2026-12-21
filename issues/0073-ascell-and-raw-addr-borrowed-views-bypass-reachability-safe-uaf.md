# Issue 0073: `type_may_carry_view` Hardcodes Only `"Slice"` and Ignores `AsCell`/Reachability-Annotated Views — `ArcRef<T>` and `CStr` Escape Dropped Owners for 100% Safe Heap UAF

- **Severity**: Critical (Sev-0 Memory Safety)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `dev@84a05d05`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs` (`type_may_carry_view_inner` `L8315–8358`, `type_can_hold_pointer_or_view_inner` `L9261–9310`, `verify_return_deps` `L2490`)
  - `library/std/ffi/c_str.fl` (`CStr` `L28–59`: missing `impl AsCell` and missing `&bytes` reachability annotation on `from_bytes_with_nul`)
- **Authoritative Spec Citations**:
  - `docs/resource-management/memory-views.md` (`AsCell` / `AsRange` / `MemoryView` protocol defines borrowed view types generically without hardcoding library names)
  - `docs/resource-management/reachability.md` & `docs/type/qualified-types/reachability-type-also.md` (any value returned with `&...` reachability must not outlive the referenced owner)
  - `AGENTS.md` §5 ("不得为 `Tuple`、`meta.List<Type>` 或其他具体库定义设计特异的语言规则")

---

## Summary

In `compiler/fcu_verify/src/memory_effects.rs`, both `type_may_carry_view_inner` (`L8315–8358`) and `type_can_hold_pointer_or_view_inner` (`L9261–9310`) determine whether a nominal struct can carry a memory view by:
1. Hardcoding `fcu.protocols.async_handle_type == Some(decl)` or **the literal string name `m.name == "Slice"`**, and
2. Otherwise walking only the struct's physical fields to look for `*T` / `str` / `Slice`.

They **completely ignore**:
- Whether the nominal type implements the memory-view protocol (`AsCell` / `AsRange` / `MemoryView` traits), and
- Whether a value was produced by a function with an explicit `&...` reachability contract (such as `Arc.as_ref(*self) -> &self.pointee() ArcRef<T>`).

Because `ArcRef<T>` (`library/std/mem/arc.fl:21–30`) represents its borrowed address as `raw_addr: usize` + `marker: TypeMarker<T>` and properly declares `impl AsCell for ArcRef<T>` and `Arc.as_ref(*self) -> &self.pointee() ArcRef<T>`:
- `type_may_carry_view(fcu, ArcRef<i32>)` evaluates to **`false`**!
- Consequently, `fcu_verify` **silently discards all `ViewDep`s** for `ArcRef<T>` at local assignment, parameter entry (`L643`), `Connect` propagation (`L5622`), and function/block return (`L1323`, `L2490`)!
- Returning a dangling `ArcRef<i32>` from a `do { ... }` block or even from a function (`fn make_dangling_arc_ref() -> ArcRef<i32>`) passes `luna check` with **zero errors** (whereas `Vec.as_slice()`, `Box.as_ptr()`, `Rc.as_ptr()`, and `Arc.get_mut()` are all rejected with `E7302`), and reads corrupted freed heap memory at both `--opt-level 0` and `--opt-level 2` in **100% safe single-threaded Flurry**!

The exact same gap also affects `std.ffi.CStr` (`library/std/ffi/c_str.fl:28–59`), which stores `raw_addr: usize, raw_len: usize`, does not implement `AsCell`, and omits `&bytes` on `CStr.from_bytes_with_nul(bytes: Slice<u8>) -> !FromBytesWithNulErr Self`, permitting a trivial 100%-safe heap UAF when constructed from a local `Vec<u8>`.

---

## Minimal Self-Contained Repros

### Repro 1: `ArcRef<i32>` Returned From Function After Local `Arc` Is Dropped (Safe Heap UAF)
File: `tmp/formals/deep-audit/round-84a05d05/w4_more/arc_ref_escape_from_fn_uaf.fl`
```flurry
use std.mem.Arc;
use std.mem.ArcRef;

fn make_dangling_arc_ref() -> ArcRef<i32> {
    let a = Arc<i32>.new(42i32);
    a.as_ref()
}

pub fn main() -> i32 {
    let dangling = make_dangling_arc_ref();
    let b1 = Arc<i32>.new(77i32);
    let b2 = Arc<i32>.new(77i32);
    let r = dangling.get();
    let _ = b1;
    let _ = b2;
    r
}
```

### Repro 2: `ArcRef<i32>` Escaping `do { ... }` Block (Direct and via `.clone()`)
Files:
- `tmp/formals/deep-audit/round-84a05d05/w4_more/arc_ref_escape_direct.fl`
- `tmp/formals/deep-audit/round-84a05d05/w4_more/arc_ref_escape_clone_uaf.fl`
```flurry
use std.mem.Arc;
use std.mem.ArcRef;

pub fn main() -> i32 {
    let view: ArcRef<i32> = do {
        let a = Arc<i32>.new(42i32);
        let v = a.as_ref();
        v.clone()
    };
    let b1 = Arc<i32>.new(99i32);
    let b2 = Arc<i32>.new(99i32);
    let b3 = Arc<i32>.new(99i32);
    let r = view.get();
    let _ = b1;
    let _ = b2;
    let _ = b3;
    r
}
```

### Repro 3: `std.ffi.CStr` Escaping Dropped `Vec<u8>` (Safe Heap UAF)
File: `tmp/formals/deep-audit/round-84a05d05/w4_more/cstr_escape_uaf.fl`
```flurry
use std.collections.Vec;
use std.ffi.CStr;

fn make_dangling_cstr() -> ?CStr {
    var v = Vec<u8>.new();
    v.push(65u8);
    v.push(0u8);
    CStr.from_bytes_with_nul(v.as_slice()) match {
        c! => c,
        error _ => null,
    }
}

pub fn main() -> i32 {
    let cs? = make_dangling_cstr() else { return 1i32; };
    var v2 = Vec<u8>.new();
    v2.push(90u8);
    v2.push(0u8);
    let b = cs.to_bytes().get(0usize) match { x? => x.as(i32), null => 0i32 };
    let _ = v2;
    b
}
```

### Formal Z3 Counterexample
Script: `tmp/formals/deep-audit/round-84a05d05/verify_w4_soundness.py`
```text
[Issue 0073: AsCell/raw_addr view reachability bypass counterexample] sat [is_slice_by_name = False,
 has_pointer_field = False,
 impls_as_cell = True,
 returned_with_reach_annot = True]
```

---

## Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current` (`dev@84a05d05`) and clean sysroot `tmp/formals/deep-audit/round-84a05d05/library`:

- **Expected**:
  - Repros 1, 2, and 3 MUST all be rejected by `luna check` with `E7302` (use of invalidated memory view) / `E7306` (local address/view escapes function), just like `Box.as_ptr()` and `Vec.as_slice()`.
- **Actual**:
  - Repro 1 (`arc_ref_escape_from_fn_uaf.fl`): `luna check` exits **`0`**; `run O0` exits **`77`**, `run O2` exits **`77`** (freed `42i32` slot reused by `b1`/`b2` holding `77i32`!).
  - Repro 2 (`arc_ref_escape_clone_uaf.fl`): `luna check` exits **`0`**; `run O0` exits **`99`**, `run O2` exits **`99`**!
  - Repro 3 (`cstr_escape_uaf.fl`): `luna check` exits **`0`**; `run O0` exits **`90`** (`'Z'`), `run O2` exits **`90`** (freed `'A' = 65` slot reused by `v2`!).

---

## Root Cause & Recommended Fix

1. **Compiler (`compiler/fcu_verify/src/memory_effects.rs`)**:
   - Eliminate the string-name hardcode `m.name == "Slice"` in both `type_may_carry_view_inner` (`L8315–8358`) and `type_can_hold_pointer_or_view_inner` (`L9261–9310`).
   - Instead, treat any nominal type implementing a memory-view protocol (`AsCell`, `AsRange`, `AsMemoryView`, or carrying any `spec fn` returning `MemoryView` / explicit `&...` reachability contract) as a view carrier (`true`), so `Slice<T>`, `ArcRef<T>`, `CStr`, `Path`, `MutexGuard<T>`, `Entry<K, V>`, and **all user-defined borrowed view types** are verified uniformly by the same general mechanism.
   - Ensure `verify_return_deps` and call-site argument checking also verify `ViewDep`s on by-value receivers (e.g. `view.get(self)`) and on `Clone.clone(*self)` when the receiver implements `AsCell` / `clone_view`.
2. **Library (`library/std/ffi/c_str.fl`)**:
   - Implement `AsCell` / `AsRange` for `CStr`, annotate `CStr.from_bytes_with_nul(bytes: Slice<u8>) -> &bytes !FromBytesWithNulErr Self` and `CStr.from_ptr(ptr: *u8) -> &ptr Self`, and annotate `CStr.to_bytes(self) -> &self Slice<u8>` / `to_str(self) -> &self !Utf8Err str` so reachability propagates end-to-end across `Vec<u8>` -> `Slice<u8>` -> `CStr` -> `Slice<u8>`/`str`.
