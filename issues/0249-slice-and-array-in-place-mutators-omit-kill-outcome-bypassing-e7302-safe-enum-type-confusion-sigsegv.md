# Issue 0249 · `Slice` and `Array` in-place element mutators (`swap`, `reverse`, `rotate_left`/`right`, `swap_with_slice`, `copy_from_slice`, `sort*`) omit `outcomes kill(...)` -> bypass `E7302`/`E7303` for 100%-safe enum type-confusion `SIGSEGV` (`O0=139 | O2=139`)

- **Severity**: **Sev-0** (100%-safe enum variant type confusion & arbitrary pointer forgery `SIGSEGV` across `builtin.mem.Slice` and `builtin.mem.Array` — zero `unsafe`)
- **Status**: Resolved on branch `swarm/fix-stdlib` (commit `db1666f9`, merged to `dev@59fa191b`) — added `outcomes ... kill(self.*)` / `kill(other.*)` to all 13 `Slice` in-place mutators and `kill(self.*'cell)` to `Array.{swap, reverse}` so live interior views are invalidated (`E7302`).
- **Affected Subsystem**:
  - `library/builtin/mem/slice.fl:743-809, 858-875, 903-1075` (`Slice.swap`, `swap_with_slice`, `reverse`, `rotate_left`, `rotate_right`, `copy_from_slice`, `sort_unstable_by`, `sort_unstable`, `sort_unstable_by_key`, `sort_by`, `sort`, `sort_by_key`)
  - `library/builtin/mem/array.fl:239-261` (`Array.swap`, `Array.reverse`)

## Authoritative `docs/` Citations

- `docs/resource-management/memory-effects.md` & `docs/resource-management/memory-views.md`: Any operation that overwrites, swaps, or reorders elements in place within an `Array<T, N>` or `Slice<T>` can change the active discriminant of enum elements (invalidating active variant payload views) or overwrite/replace elements reached through interior pointers. Just like `Slice.fill` (`slice.fl:814`, `outcomes ... kill(self.*)`), `Array.fill` (`array.fl:266`, `outcomes ... kill(self.*'cell)`), `Vec.swap`, and `Vec.reverse`, every in-place element-reordering/overwriting method on `Slice<T>` and `Array<T, N>` MUST declare `kill(self.*)` / `kill(self.*'cell)` so live interior views are invalidated (`E7302`).

## Root Cause Analysis

Contrast the already-fixed methods with their unannotated siblings in the exact same files:
- `Vec.swap` and `Vec.reverse` (`library/std/collections/vec.fl:454, 530`) declare `outcomes ... kill(self.buffer())` -> `w77_7c` and `w77_7d` properly reject stale enum payload views with `E7302`!
- `Slice.fill` / `Slice.fill_with` (`library/builtin/mem/slice.fl:814, 837`) declare `outcomes ... kill(self.*)`!
- `Array.fill` / `Array.fill_with` (`library/builtin/mem/array.fl:266, 288`) declare `outcomes ... kill(self.*'cell)`!

**Yet every sibling in-place element mutator right next to them omits `outcomes kill(...)`:**
- `library/builtin/mem/slice.fl`:
  - `swap(*self, i, j)` (line 743)
  - `swap_with_slice(*self, other)` (line 760 — missing `kill(self.*) and kill(other.*)`)
  - `reverse(*self)` (line 791)
  - `rotate_left(*self, mid)` (line 795)
  - `rotate_right(*self, k)` (line 803)
  - `copy_from_slice(*self, src)` (line 858)
  - `sort_unstable_by` / `sort_unstable` / `sort_unstable_by_key` / `sort_by` / `sort` / `sort_by_key` (lines 903–1075)
- `library/builtin/mem/array.fl`:
  - `swap(*self, i, j)` (line 239)
  - `reverse(*self)` (line 250)

Because these methods perform raw pointer swaps/copies via `unsafe { raw.swap(...) }` / `unsafe { copy_bytes(...) }` without declaring `kill(self.*)` / `kill(self.*'cell)`, the memory-effects verifier does NOT bump interior/layout generations on the underlying `Array` or `Vec`! Matching `arr[1]` (or `v[1]` while holding `var s = v.as_slice()`) to obtain a payload pointer `q: **u64`, calling `s.swap(0, 1)` / `arr.swap(0, 1)` / `s.reverse()` / `arr.reverse()` / `s.rotate_left(1)`, and dereferencing `q.*.*` passes `luna check` (`check_rc=0`) and crashes with **`SIGSEGV` (`O0=139 | O2=139`)**!

## Minimal Self-Contained Repros

### Repro 1 — `Slice.swap` Enum Type Confusion `SIGSEGV` (`O0=139 | O2=139`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w77_wave17/w77_7_slice_swap_enum_type_confusion_sigsegv.fl`:

```flurry
enum TagPtr {
    num(usize),
    ptr(*u64),
}

fn main() -> i32 {
    var x: u64 = 42u64;
    var arr = [TagPtr.num(0x4141414141414141usize), TagPtr.ptr(x.ref)];
    var s = arr.as_slice();
    arr[1] match {
        TagPtr.ptr(q) => {
            let _ = s.swap(0usize, 1usize);
            return q.*.*.as(i32);
        },
        TagPtr.num(_) => return 0,
    }
}
```

### Repro 2 — `Array.swap` Enum Type Confusion `SIGSEGV` (`O0=139 | O2=139`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w77_wave17/w77_7b_array_swap_enum_sigsegv.fl`:

```flurry
enum TagPtr {
    num(usize),
    ptr(*u64),
}

fn main() -> i32 {
    var x: u64 = 42u64;
    var arr = [TagPtr.num(0x4141414141414141usize), TagPtr.ptr(x.ref)];
    arr[1] match {
        TagPtr.ptr(q) => {
            let _ = arr.swap(0usize, 1usize);
            return q.*.*.as(i32);
        },
        TagPtr.num(_) => return 0,
    }
}
```

### Repro 3 — `Slice.reverse`, `Array.reverse`, and `Slice.rotate_left` Enum Type Confusion `SIGSEGV` (`O0=139 | O2=139`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w77_wave17/w77_7e_slice_array_reverse_rotate_sigsegv.fl`:
- All three (`s.reverse()`, `arr.reverse()`, `s.rotate_left(1usize)`) pass `luna check` (`check_rc=0`) and crash with **`O0=139 | O2=139`**!

## Exact Expected vs Actual Output

| Repro | Expected | Actual `check` | Actual `-O0` | Actual `-O2` |
|---|---|---:|---:|---:|
| `w77_7_slice_swap_enum_type_confusion_sigsegv.fl` (`Slice.swap`) | Reject `E7302` | **`0` (false accept)** | **`139` (`SIGSEGV`)** | **`139` (`SIGSEGV`)** |
| `w77_7b_array_swap_enum_sigsegv.fl` (`Array.swap`) | Reject `E7302` | **`0` (false accept)** | **`139` (`SIGSEGV`)** | **`139` (`SIGSEGV`)** |
| `w77_7e_slice_array_reverse_rotate_sigsegv.fl` (`reverse`/`rotate_left`) | Reject `E7302` | **`0` (false accept)** | **`139` (`SIGSEGV`)** | **`139` (`SIGSEGV`)** |

## Formal Z3 Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w77_wave17/verify_w77_soundness.py`:
- Swapping/reversing/rotating changes `tag_before = 1` to `tag_after = 0` at index 1 while `view_invalidated == False` (**SAT** type-confusion counterexample).
- Adding `kill(self.*)` / `kill(self.*'cell)` ensures `tag_before != tag_after => view_invalidated` (**UNSAT** for type confusion).

## Recommended Fix

1. Add `outcomes modify(self) and read(.heap) and write(.heap) and kill(self.*)` (and `kill(other.*)` for `swap_with_slice`, plus closure `.external` effects for `sort*_by`/`sort*_by_key`) to ALL in-place element-mutating methods in `library/builtin/mem/slice.fl`: `swap`, `swap_with_slice`, `reverse`, `rotate_left`, `rotate_right`, `copy_from_slice`, `sort_unstable_by`, `sort_unstable`, `sort_unstable_by_key`, `sort_by`, `sort`, `sort_by_key`.
2. Add `outcomes modify(self) and kill(self.*'cell)` (matching `Array.fill` at line 266) to `Array.swap` and `Array.reverse` in `library/builtin/mem/array.fl`.
3. Add regression tests asserting `E7302` rejection for `Slice.swap`, `Array.swap`, `Slice.reverse`, `Array.reverse`, `Slice.rotate_left`, `Slice.swap_with_slice`, `Slice.copy_from_slice`, and `Slice.sort*` when an interior enum view is live.
