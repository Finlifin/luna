# Issue 0093: `ListPatternView` Has Safe Unchecked `list_pattern_view_get_element` OOB/NULL `SIGSEGV` and Drops `rest_view` Reachability Causing 100%-Safe `[_, ...rest]` Heap UAF

- **Severity**: Sev-0 (100%-Safe Arbitrary OOB/NULL Dereference + 100%-Safe `match [_, ...rest]` Heap Use-After-Free)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `sound/fixes@5992ce01`, `luna-s1-w12`, `--sysroot tmp/formals/deep-audit/library-s1-w12`)
- **Affected Subsystem**:
  - **Part A (Safe unchecked `list_pattern_view_get_element`)**:
    - `library/std/collections/vec.fl:881-883` (`impl ListPatternView for Vec`)
    - `library/builtin/mem/slice.fl:1217-1219` (`impl ListPatternView for Slice`)
    - `library/builtin/mem/array.fl:406-408` (`impl ListPatternView for Array`)
    - `library/std/collections/vec_deque.fl:545-552, 610-613` (`impl ListPatternView for VecDequeSlice`, `VecDeque`)
  - **Part B (`...rest` drops `&...` heap reachability)**:
    - `compiler/fcu_elab/src/sigs.rs:8048-8081` (`collect_sig_return_reachability` — does not resolve `Self.as(ListPatternView).rest_view(self)` or enforce/inherit trait return reachability on `impl` methods)
    - `library/std/collections/vec.fl:885`, `library/builtin/mem/slice.fl:1221`, `library/builtin/mem/array.fl:410`, `library/std/collections/vec_deque.fl:554, 615` (all 5 `list_pattern_view_rest` impl signatures omit `&self.buffer()` / `&self.*` / `&union_view(...)`)
- **Formal Z3 Proof**: `tmp/formals/deep-audit/round-84a05d05/verify_w11_soundness.py` (`0093A-buggy` SAT, `0093B-buggy` SAT / `0093B-fixed` UNSAT)
- **Design Review Cross-Reference**: See `tmp/flurry-design-review/DR-0010-stable-pattern-view-safe-marker-and-list-element-safety.md` for whether `list_pattern_view_get_element` should become `unsafe fn` or carry a verified `assumes index < self.list_pattern_view_get_len()` contract long-term.

## Authoritative `docs/` Citations

- `docs/program-verification/safety.md` (L9-L14): Safe Flurry code MUST NOT cause out-of-bounds reads, NULL pointer dereferences, or use-after-free.
- `docs/control-flow/pattern-matching/index.md` (L842, L892): `ListPatternView` methods are ordinary checked calls; ordinary call and resource contracts remain required, and views returned by `...rest` MUST preserve reachability into the backing container (`rest_view`).
- `library/builtin/protocols/patterns.fl:20-27`: `ListPatternView` explicitly declares:
  ```flurry
  spec fn rest_view(*self) -> MemoryView { self'refcell }
  fn list_pattern_view_get_element(*self, comptime index: usize) -> Element;
  fn list_pattern_view_rest(*self, comptime start: usize) -> &Self.as(ListPatternView).rest_view(self) Rest;
  ```

## Root Cause Analysis

### Part A: Unchecked Safe `list_pattern_view_get_element` Across All 5 Builtin/Std Implementations

`ListPatternView.list_pattern_view_get_element` is a **safe** public trait method. Every single builtin/std implementation assumes without checking that `index < len` (relying on the pattern-match compiler having checked `get_len` first):

- `Vec<T>` (`vec.fl:881-883`): `unsafe { builtin.mem.raw_read(T, slot_address(T, self.raw_addr.*, index)) }` — reads NULL (`0x0`) on an empty `Vec`, or arbitrary OOB heap memory.
- `Slice<T>` (`slice.fl:1217-1219`): `unsafe { raw_read(T, slot_address(T, self.raw_addr.*, index)) }` — reads NULL (`0x0`) on `Slice.empty()`, or arbitrary OOB memory.
- `Array<T, N>` (`array.fl:406-408`): `unsafe { raw.read(raw.ptr_add(self.as_ptr(), index)) }` — does not even check `comptime index < N`! Passing `100000usize` reads arbitrary stack memory.
- `VecDeque<T>` / `VecDequeSlice<T>` (`vec_deque.fl:545-552, 610-613`): `unsafe { builtin.mem.raw_read(...) }` — reads NULL (`0x0`) on an empty `VecDeque`.

Because the trait method is safe and public, any user can call `v.as(ListPatternView).list_pattern_view_get_element(0usize)` directly in safe code (and even inside `match`, stale DAG caches in Issue `0094` invoke it out-of-bounds!).

### Part B: `...rest` Drops Heap Buffer Reachability (`E7302` Completely Bypassed)

`ListPatternView` declares `-> &Self.as(ListPatternView).rest_view(self) Rest` (`patterns.fl:27`), and `Vec`/`Slice`/`VecDeque`/`VecDequeSlice` override `spec fn rest_view(*self) -> MemoryView` (`self.buffer()`, `self.*`, `union_view(...)`). However:
1. All 5 impls write `fn list_pattern_view_rest(*self, comptime start: usize) -> Slice<T>` (or `VecDequeSlice<T>`), omitting the `&...` return reachability qualification on the impl signature.
2. `collect_sig_return_reachability` (`compiler/fcu_elab/src/sigs.rs:8048-8081`) does not evaluate trait-level `&Self.as(Trait).rest_view(self)` expressions, and `fcu_elab` neither inherits nor enforces trait return reachability on `impl` methods.
3. Consequently, when `fcu_verify/src/memory_effects.rs:6724-6742` (`PatView::Then`) evaluates `list_pattern_view_rest` for `[_, ...rest]`, `next_deps` has **zero buffer dependency** on `v.buffer()` / `d.buffer()` / `slice.*`. (Contrast `ConcatPatternView for str`, which repeated `-> &self.* ?str` on the impl method and properly triggers `E7302`.)

## Minimal Self-Contained Repros

### Repro A1 (`p1a_vec_list_pattern_oob.fl` — same for `Slice`, `Array`, `VecDeque`)

```flurry
use std.prelude.*;
use builtin.ListPatternView;

pub fn main() -> i32 {
    let v = Vec<i32>.new();
    v.as(ListPatternView).list_pattern_view_get_element(0usize)
}
```

### Repro A2 (`p1c_array_list_pattern_oob.fl`)

```flurry
use builtin.ListPatternView;

pub fn main() -> i32 {
    var arr: Array<i32, 2> = [11, 22];
    arr.as(ListPatternView).list_pattern_view_get_element(100000usize)
}
```

### Repro B1: 100%-Safe `Vec` `[_, ...rest]` Heap UAF (`p2e_vec_match_rest_poison_uaf.fl`)

```flurry
use std.prelude.*;

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(10);
    v.push(20);
    v.push(30);
    v match {
        [_, ...rest] => {
            var i: i32 = 0;
            while i < 64 {
                v.push(1);
                i = i + 1;
            }
            var p1 = Vec<i32>.with_capacity(4usize);
            p1.push(99); p1.push(99); p1.push(99); p1.push(99);
            var p2 = Vec<i32>.with_capacity(4usize);
            p2.push(99); p2.push(99); p2.push(99); p2.push(99);
            let got = rest.get(0usize) match {
                x? => x,
                null => 0,
            };
            let _ = p1.len() + p2.len();
            got
        },
        _ => 0,
    }
}
```

*(Identical 100%-safe heap UAF reproduced on `v.as_slice() match { [_, ...rest] => ... }` in `p2j_slice_match_rest_uaf.fl` and `VecDeque` in `p2i_vecdeque_match_rest_uaf.fl`.)*

## Exact Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current --sysroot tmp/formals/deep-audit/library-s1-w12 --cache-dir tmp/formals/deep-audit/cache-s1-w12`:

- **Repro A1 (`p1a_vec_list_pattern_oob.fl`, `p1b_slice_list_pattern_oob.fl`, `p1d_vecdeque_list_pattern_oob.fl`)**:
  - **Expected**: Either compile-time rejection (if `unsafe fn` or comptime-checked) or clean runtime bounds abort (never NULL deref UB).
  - **Actual**: `luna check` exits `0`; **O0 crashes with `SIGSEGV (-11)`**; **O2 exits `0`** (LLVM deletes NULL load as UB — O0-vs-O2 divergence!).
- **Repro A2 (`p1c_array_list_pattern_oob.fl`)**:
  - **Expected**: Compile-time error (`index >= N`) or clean bounds abort.
  - **Actual**: `luna check` exits `0`; **O0 `SIGSEGV (-11)`**, **O2 `SIGSEGV (-11)`**.
- **Repro B1 (`p2e_vec_match_rest_poison_uaf.fl`, `p2j_slice_match_rest_uaf.fl`, `p2i_vecdeque_match_rest_uaf.fl`)**:
  - **Expected**: `luna check` exits `1` with `[E7302]` (`use of invalidated memory view: backing storage of local v/d may have been reallocated or killed`).
  - **Actual**: All 3 pass `luna check` (`rc=0`) and read poisoned freed heap memory: **O0 exit code `99`**, **O2 exit code `99`** (instead of `20` or compile error)!

## Recommended Fix

1. **Compiler (`fcu_elab` + `fcu_verify`)**: Enforce/inherit trait return reachability (`&Self.as(Trait).rest_view(self)`) onto `impl` methods (resolving `rest_view` to the impl's concrete `spec fn rest_view`), so any `impl ListPatternView` / `ListPatternViewEndless` / `ConcatPatternView` cannot silently drop reachability on `rest`.
2. **Library (`vec.fl`, `slice.fl`, `array.fl`, `vec_deque.fl`)**:
   - Annotate `list_pattern_view_rest` explicitly with `-> &self.buffer() Slice<T>` (`Vec`), `-> &self.* Slice<T>` (`Slice`), `-> &self'refcell Slice<T>` (`Array`), `-> &self.buffer() VecDequeSlice<T>` (`VecDeque`), `-> &union_view(self.first_part.*, self.second_part.*) VecDequeSlice<T>` (`VecDequeSlice`).
   - Add bounds checks (`index < len` -> `runtime_abort()`, and compile-time `requires index < N` or bounds check for `Array<T, N>`) inside `list_pattern_view_get_element` immediately (unless/until author rules in `DR-0010` to make `list_pattern_view_get_element` an `unsafe fn`).
