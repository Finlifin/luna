# Issue 0163: In-Place Element-Dropping Mutators `Box.{set, replace}`, `Slice.{fill, fill_with, clone_from_slice}`, and `Array.{fill, fill_with}` Omit `outcomes kill(...)` — 100% Safe Heap Use-After-Free

- **Severity**: **Sev-0 (100% Safe Heap Use-After-Free in `builtin` & `std`)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `sound/fixes@77e1eeba` / `luna-s1-wave12` with `--sysroot library-s1-wave12`)
- **Affected Subsystem**:
  - `library/std/mem/boxed.fl:116–132` (`Box.replace`, `Box.set`)
  - `library/builtin/mem/slice.fl:811–880` (`Slice.fill`, `Slice.fill_with`, `Slice.clone_from_slice`)
  - `library/builtin/mem/array.fl:262–287` (`Array.fill`, `Array.fill_with`)
- **Authoritative Spec Citations**:
  - `docs/resource-management/memory-effects.md` & `docs/resource-management/reachability.md`:
    - Any operation that drops or frees interior heap allocations reachable through a borrowed view (`*T`, `str`, `Slice<T>`) must invalidate active derived views via `outcomes ... kill(...)`, causing subsequent uses to be rejected with `E7302`.
  - Compare `Vec.set` / `Vec.replace` (`library/std/collections/vec.fl:473–500`), which properly declare `outcomes modify(self) and read(.heap) and write(.heap) and kill(self.buffer()) and kill(.heap) and system()` and reject the identical pattern with `E7302`.

---

## Summary

Eight 100%-safe standard-library / builtin element-overwriting methods overwrite existing elements in place and run `Drop` (`retire_value(old)` or `drop_in_place(slot)`) inside `unsafe` blocks, **without declaring any `outcomes ... kill(...)` clause** (so `fcu_verify` never bumps the container's interior generation or invalidates views borrowed from the stored elements!):

1. **`Box.set(*self, value: T)` & `Box.replace(*self, value: T) -> T`** (`library/std/mem/boxed.fl:116–132`):
   - `Box.as_ptr(*self) -> &self.pointee() *T` borrows `self.pointee()`.
   - When `T` owns a heap allocation (`Box<Box<i32>>`, `Box<String>`, `Box<Vec<i32>>`), `b.set(...)` reads out `old`, overwrites the slot, and drops `old` (freeing the inner heap allocation), while `b.replace(...)` moves out `old` so the caller/scope drops it.
   - Because `Box.set` and `Box.replace` declare **no `outcomes kill(self.pointee())`**, a live view borrowed through `b.as_ptr()` (`inner_p: *i32` or `view: str`) remains statically valid (`check` exit 0!) and dereferences **freed/reallocated heap memory** at both `-O0` and `-O2`!
   - Note: This is a direct library-level bypass of `0089` (which fixed raw `bp.* = ...` overwrites in `fcu_verify`).
2. **`Slice.fill(*self, value: T)`, `Slice.fill_with(*self, f)`, `Slice.clone_from_slice(*self, src)`** (`library/builtin/mem/slice.fl:811–880`):
   - All three run `unsafe { drop_in_place(slot); raw_write(...); }` on every element in the slice without declaring `outcomes ... kill(self.*) and kill(.heap)`.
   - Any view borrowed via `s.get_ref(0)` into an element's heap buffer (`Box<i32>`, `String`, `Vec<T>`) survives `s.fill(...)` / `s.fill_with(...)` / `s.clone_from_slice(...)` and reads **freed/reallocated heap memory** at `-O0` and `-O2`!
3. **`Array.fill(*self, value: T)` & `Array.fill_with(*self, f)`** (`library/builtin/mem/array.fl:262–287`):
   - Both run `unsafe { raw.drop_in_place(slot); raw.write(slot, ...); }` on every element without declaring `outcomes ... kill(self) / kill(.heap)`.
   - Any view borrowed from `arr.as_slice().get_ref(0)` survives `arr.fill(...)` / `arr.fill_with(...)` and reads **freed/reallocated heap memory** at `-O0` and `-O2`!

---

## Minimal Self-Contained Repros (All 8 Confirmed on `luna-s1-wave12` / `77e1eeba`)

### Repro 1 — `Box<Box<i32>>.set` Safe Heap UAF (`O0=88 | O2=88`)
File: `tmp/formals/deep-audit/round-84a05d05/w39/p8_box_set_nested_uaf.fl`

```flurry
use std.mem.Box;

fn main() -> i32 {
    var b = Box<Box<i32>>.new(Box<i32>.new(42));
    let outer_p: *Box<i32> = b.as_ptr();
    let inner_p: *i32 = outer_p.as_ptr();
    b.set(Box<i32>.new(99));
    let _s1 = Box<i32>.new(77);
    let _s2 = Box<i32>.new(77);
    let val = inner_p.*;
    if val == 42 { 42 } else { 88 }
}
```
- **Expected**: `luna check` rejects `inner_p.*` with `E7302`.
- **Actual (`luna-s1-wave12`)**: `check` exits `0`; `--opt-level 0` exits **`88`** (freed memory overwritten by `77`); `--opt-level 2` exits **`88`**.

### Repro 2 — `Box<Box<i32>>.replace` Safe Heap UAF (`O0=88 | O2=88`)
File: `tmp/formals/deep-audit/round-84a05d05/w39/p25_box_replace_nested_uaf.fl`
- `drop_box(b.replace(Box<i32>.new(99)));` -> `check` exits `0`; **`O0=88 | O2=88`**.

### Repro 3 — `Box<String>.set` Safe Dangling `str` Heap UAF (`O0=88 | O2=88`)
File: `tmp/formals/deep-audit/round-84a05d05/w39/p35_box_string_set_uaf.fl`
- `let view: str = b.as_ptr().as_str(); b.set(String.from_str("BBBB"));` -> `check` exits `0`; `view.byte(0u64)` reads `'Z'` from sprayed allocation -> **`O0=88 | O2=88`**.

### Repro 4 — `Slice.fill_with` Safe Heap UAF (`O0=88 | O2=88`)
File: `tmp/formals/deep-audit/round-84a05d05/w39/p11_slice_fill_uaf.fl`

```flurry
use std.collections.Vec;
use std.mem.Box;

fn main() -> i32 {
    var v = Vec<Box<i32>>.new();
    v.push(Box<i32>.new(42));
    var s = v.as_slice();
    let elem_p? = s.get_ref(0usize) else { return 1; };
    let inner_p: *i32 = elem_p.as_ptr();
    s.fill_with(|| Box<i32>.new(99));
    let _s1 = Box<i32>.new(77);
    let _s2 = Box<i32>.new(77);
    let val = inner_p.*;
    if val == 42 { 42 } else { 88 }
}
```
- **Expected**: `E7302` on `inner_p.*`.
- **Actual (`luna-s1-wave12`)**: `check` exits `0`; **`O0=88 | O2=88`**.

### Repro 5 & 6 — `Slice.fill` & `Slice.clone_from_slice` Safe Heap UAF (`O0=88 | O2=88`)
- `p18_slice_clone_from_uaf.fl` (`s.fill(Wrap { b: Box<i32>.new(99) })`): `check` exits `0`; **`O0=88 | O2=88`**.
- `p30_slice_clone_from_slice_uaf.fl` (`s_dst.clone_from_slice(v_src.as_slice())`): `check` exits `0`; **`O0=88 | O2=88`**.

### Repro 7 & 8 — `Array.fill_with` & `Array.fill` Safe Heap UAF (`O0=88 | O2=88`)
File: `tmp/formals/deep-audit/round-84a05d05/w39/p33_array_fill_with_uaf.fl`

```flurry
use std.mem.Box;

fn main() -> i32 {
    var arr: Array<Box<i32>, 1> = [Box<i32>.new(42)];
    let s = arr.as_slice();
    let elem_p? = s.get_ref(0usize) else { return 1; };
    let inner_p: *i32 = elem_p.as_ptr();
    arr.fill_with(|| Box<i32>.new(99));
    let _s1 = Box<i32>.new(77);
    let _s2 = Box<i32>.new(77);
    let val = inner_p.*;
    if val == 42 { 42 } else { 88 }
}
```
- `p33_array_fill_with_uaf.fl` (`Array.fill_with`): `check` exits `0`; **`O0=88 | O2=88`**.
- `p34_array_fill_uaf.fl` (`Array.fill`): `check` exits `0`; **`O0=88 | O2=88`**.

---

## Z3 Formal Proof

Verified by `tmp/formals/deep-audit/round-84a05d05/w39/verify_w39_soundness.py`:
- **`[0163-UAF]` SAT**: Without `outcomes kill(...)`, `gen_inner_at_use == gen_inner_at_borrow` holds while `inner_freed_at_mutator == True` -> safe heap UAF.
- **`[0163-FIX]` UNSAT**: Declaring interior `kill(...)` advances the generation epoch and eliminates all 8 UAF paths via `E7302`.

---

## Recommended Fix

1. **`library/std/mem/boxed.fl`**:
   - Add `outcomes modify(self) and read(.heap) and write(.heap) and kill(self.pointee()) and kill(.heap) and system()` to both `Box.replace` and `Box.set` (matching `Vec.replace`/`Vec.set` in `vec.fl:473–500`).
2. **`library/builtin/mem/slice.fl`**:
   - Add `outcomes modify(self) and read(.heap) and write(.heap) and kill(self.*) and kill(.heap) and system()` (and `read(.external) and write(.external) and kill(.external)` for `fill_with` taking closure `f`) to `Slice.fill`, `Slice.fill_with`, and `Slice.clone_from_slice`.
   - Note: Verify `fcu_verify/src/memory_effects.rs` propagates `kill(self.*)` on a `Slice<T>` back to the underlying `Vec`/`Array` backing view (or ensure `kill(self.*)` bumps the interior generation of every dependency carried by `self`, i.e., `state.local_deps[slice_local]`).
3. **`library/builtin/mem/array.fl`**:
   - Add `outcomes modify(self) and read(.heap) and write(.heap) and kill(self) and kill(.heap) and system()` (plus `.external` for `fill_with`) to `Array.fill` and `Array.fill_with` — ensuring interior/slice views derived from `arr` are invalidated with `E7302` without preventing subsequent use of `arr` itself (i.e., bumping `arr`'s `interior_generation`, matching `arr[i] = ...`).
4. Add E2E negative (`E7302`) and positive regression tests covering `Box.{set, replace}`, `Slice.{fill, fill_with, clone_from_slice}`, and `Array.{fill, fill_with}`.
