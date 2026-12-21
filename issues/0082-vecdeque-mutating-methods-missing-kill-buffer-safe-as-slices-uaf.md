# Issue 0082: `VecDeque` and `String` Mutating Methods Omit `outcomes kill(self.buffer())` — `VecDeque.as_slices()` and `String.as_str()` Survive Reallocation for 100% Safe Heap UAF

- **Severity**: Critical (Sev-0 Heap Use-After-Free)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `dev@84a05d05`)
- **Affected Subsystem**:
  - `library/std/collections/vec_deque.fl` (`try_reserve` `L142`, `reserve` `L182`, `try_push_back` `L186`, `push_back` `L197`, `try_push_front` `L201`, `push_front` `L214`, `pop_front` `L218`, `pop_back` `L230`, `clear` `L240`)
  - `library/std/string/string.fl` (`try_reserve` `L222`, `reserve` `L226`, `try_shrink_to_fit`, `shrink_to_fit` `L234`, `try_push_char`, `push_char` `L307`, `pop`, `truncate` `L328`)
- **Authoritative Spec Citations**:
  - `docs/resource-management/memory-views.md` & `docs/resource-management/memory-effects.md` (reallocating or clearing a container's backing buffer must declare `outcomes kill(self.buffer())` so previously derived views are invalidated with `E7302`)

---

## Summary

Both `VecDeque<T>.as_slices(*self)` (`vec_deque.fl:572`, returning `&self.buffer() VecDequeSlice<T>`) and `String.as_str(*self)` (returning `&self.buffer() str`) properly attach their returned views to `self.buffer()`.

However:
1. **None** of `VecDeque<T>`'s reallocating or element-dropping methods (`try_reserve`, `reserve`, `try_push_back`, `push_back`, `try_push_front`, `push_front`, `pop_front`, `pop_back`, `clear`) declares `outcomes kill(self.buffer())`.
2. On `String`, while `push_str` and `clear` declare `outcomes kill(...)`, **`push_char` (`L307`), `try_push_char`, `reserve` (`L226`), `try_reserve`, `shrink_to_fit` (`L234`), `truncate` (`L328`), and `pop`** omit `outcomes kill(self.buffer())`!

Consequently, reallocating either container via `d.push_back(...)` or `s.push_char(...)` frees the old backing buffer without invalidating live views (`sl = d.as_slices()` / `view = s.as_str()`), passing `luna check` with **zero diagnostics** and reading corrupted freed heap memory at both `--opt-level 0` and `--opt-level 2` (`rc=99`).

---

## Minimal Self-Contained Repros

### Repro 1: `VecDeque.as_slices()` + `push_back` Safe Heap UAF
File: `tmp/formals/deep-audit/round-84a05d05/w7_probes/vecdeque_as_slices_realloc_uaf.fl`
```flurry
use std.collections.VecDeque;

pub fn main() -> i32 {
    var d = VecDeque<i32>.new();
    d.push_back(42i32);
    let sl = d.as_slices();
    var i: i32 = 0i32;
    while i < 1000i32 {
        d.push_back(i + 100i32);
        i = i + 1i32;
    }
    -- `sl` points into the FREED old ring buffer!
    let x = sl.first() match { v? => v, null => 0i32 };
    if x == 42i32 { 0i32 } else { 99i32 }
}
```

### Repro 2: `String.as_str()` + `push_char` Safe Heap UAF
File: `tmp/formals/deep-audit/round-84a05d05/w7_probes/string_as_str_push_char_uaf.fl`
```flurry
use std.string.String;

pub fn main() -> i32 {
    var s = String.new();
    s.push_char('A');
    let view: str = s.as_str();
    var i: i32 = 0i32;
    while i < 1000i32 {
        s.push_char('Z');
        i = i + 1i32;
    }
    if view == "A" { 0i32 } else { 99i32 }
}
```

### Formal Z3 Counterexample
Script: `tmp/formals/deep-audit/round-84a05d05/verify_w7_soundness.py`
```text
[Issue 0082: VecDeque.as_slices() survives push_back realloc UAF] sat [push_reallocates_and_frees_buffer = True,
 push_declares_kill_buffer = False]
```

---

## Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current` (`dev@84a05d05`) and clean sysroot `tmp/formals/deep-audit/round-84a05d05/library`:

- **Expected**: Both Repro 1 and Repro 2 MUST be rejected by `luna check` with `[E7302] use of invalidated memory view`.
- **Actual**:
  - Repro 1 (`vecdeque_as_slices_realloc_uaf.fl`): `luna check` exits **`0`**; `run O0` exits **`99`**, `run O2` exits **`99`**!
  - Repro 2 (`string_as_str_push_char_uaf.fl`): `luna check` exits **`0`**; `run O0` exits **`99`**, `run O2` exits **`99`**!

---

## Root Cause & Recommended Fix

Add explicit `outcomes ... and kill(self.buffer())` clauses (matching `Vec` in `library/std/collections/vec.fl` and `String.push_str` in `string.fl`) to all buffer-reallocating and element-removing methods on:
1. **`VecDeque` (`library/std/collections/vec_deque.fl`)**: `try_reserve`, `reserve`, `try_push_back`, `push_back`, `try_push_front`, `push_front`, `pop_front`, `pop_back`, `clear`, `replace`, `set`.
2. **`String` (`library/std/string/string.fl`)**: `try_reserve`, `reserve`, `try_shrink_to_fit`, `shrink_to_fit`, `try_push_char`, `push_char`, `pop`, `truncate` (and audit `try_push_str` / `try_push_string` / `push_string` as well so every mutating wrapper propagates `kill(self.buffer())`!).
