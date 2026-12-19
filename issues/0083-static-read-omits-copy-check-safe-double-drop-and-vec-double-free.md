# Issue 0083: Reading a `static` Variable Omits the `Copy` Pointee Check (`E2225`) — 100% Safe Double-`Drop` and `Vec` Heap UAF + Double-Free

- **Severity**: Critical (Sev-0 Memory Safety & Double-Free)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `dev@84a05d05`)
- **Affected Subsystem**: `compiler/fcu_elab/src/exprs.rs` (`DeclKind::Static`, `L19472–19482`)
- **Authoritative Spec Citations**:
  - `docs/resource-management/once-clone-copy.md` (non-`Copy` values must be moved at most once; `Drop` must run at most once)
  - `docs/resource-management/pointers.md` (moving a non-`Copy` value out of a pointer/location requires `Copy` or an explicit swap/replace)

---

## Summary

Explicit pointer dereference `p.*` on a non-`Copy` type (`*Tracked`, `*Vec<i32>`) is properly rejected in `fcu_elab` with `[E2225] cannot move out of a pointer via '.*': pointee type 'Tracked' does not implement 'Copy'`.

However, reading a `static` variable by name in `compiler/fcu_elab/src/exprs.rs:19472–19482` lowers directly to `emit_read_ptr(addr_e, val_ty, range)` **without checking whether `st.ty` implements `Copy`**:

```rust
DeclKind::Static => {
    let st = *elab.pt.ensure_static_decl(decl, exec)?;
    let ptr_ty = TypeRef::from_closed(
        elab.pool()
            .intern_term(elab.tid(), &TermKey::Pointer(st.ty)),
    );
    let addr_e = elab.body.emit_static_address(decl, ptr_ty, range);
    let val_ty = TypeRef::from_closed(st.ty);
    let e = elab.body.emit_read_ptr(addr_e, val_ty, range);
    Ok((e, val_ty))
}
```

Because `static` storage is NOT moved-from or tracked as affine local state (and can be read repeatedly directly or via a helper function), EVERY direct read of a non-`Copy` `static` (`static SLOT: ?Tracked = null;` or `static VEC_SLOT: ?Vec<i32> = null;`) performs an **unchecked bitwise duplicate** of an owned `Drop` value in **100% safe Flurry code** — causing immediate **double-`Drop` (`GLOBAL_CTR.drops == 2`)** and **heap UAF + double-free (`run O0/O2: rc=99`)**!

---

## Minimal Self-Contained Repros

### Repro 1: 3-Line Safe Double-`Drop` Reading `static SLOT: ?Tracked` Twice
File: `tmp/formals/deep-audit/round-84a05d05/w8_probes/static_double_move_drop.fl`
```flurry
struct Counter { drops: i32 }
struct Tracked { ctr: *Counter }
impl Drop for Tracked {
    fn drop(*self) {
        self.ctr.*.drops.* = self.ctr.*.drops.* + 1i32;
    }
}

static GLOBAL_CTR: Counter = Counter { drops: 0i32 };
static SLOT: ?Tracked = null;

pub fn main() -> i32 {
    SLOT = Tracked { ctr: GLOBAL_CTR.ref };
    let a = SLOT;
    let b = SLOT;
    let _ = a;
    let _ = b;
    -- Expected: E2225 reject! Actual: DOUBLE DROP (drops == 2)!
    GLOBAL_CTR.drops
}
```

### Repro 2: Safe `Vec<i32>` Heap UAF + Double-Free via Helper Reading `static`
File: `tmp/formals/deep-audit/round-84a05d05/w8_probes/static_double_move_via_helper_vec_uaf.fl`
```flurry
use std.collections.Vec;

static VEC_SLOT: ?Vec<i32> = null;

fn take_it() -> ?Vec<i32> {
    VEC_SLOT
}

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(42i32);
    VEC_SLOT = v;
    let a? = take_it() else { return 1i32; };
    let b? = take_it() else { return 2i32; };
    do { let _ = a; }; -- frees Vec buffer!
    var v2 = Vec<i32>.new();
    v2.push(99i32);
    let r = b.get(0usize) match { n? => n, null => 0i32 };
    let _ = v2;
    r
}
```

### Formal Z3 Counterexample
Script: `tmp/formals/deep-audit/round-84a05d05/verify_w8_soundness.py`
```text
[Issue 0083: Static read omits Copy check -> safe double-drop] sat [drops_count = 2,
 reads_count = 2,
 static_ty_is_copy = False,
 read_static_checks_copy = False]
```

---

## Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current` (`dev@84a05d05`) and clean sysroot `tmp/formals/deep-audit/round-84a05d05/library`:

- **Expected**: Reading a non-`Copy` `static` by value (`let a = SLOT;` / `VEC_SLOT`) MUST be rejected with `E2225` (just like `p.*` on `*Tracked` / `*Vec<i32>`). Taking its address (`SLOT.ref`) or projecting `Copy` fields remains allowed subject to `static` concurrency rules (Issue 0084).
- **Actual**:
  - Repro 1 (`static_double_move_drop.fl`): `luna check` exits **`0`**; `run O0` exits **`2`**, `run O2` exits **`2`** (double-`Drop`!).
  - Repro 2 (`static_double_move_via_helper_vec_uaf.fl`): `luna check` exits **`0`**; `run O0` exits **`99`**, `run O2` exits **`99`** (reads freed & reallocated `Vec` buffer + double-frees!).

---

## Root Cause & Recommended Fix

In `compiler/fcu_elab/src/exprs.rs:19472–19482` (and any other `DeclKind::Static` by-value read paths, including field projections on non-`Copy` fields of `static` structs), enforce the exact same `Copy` pointee check (`E2225`) as `ExprView::Deref` (`p.*`) whenever a `static` value is read by value (as opposed to `.ref` address-of or target-directed field projection).
