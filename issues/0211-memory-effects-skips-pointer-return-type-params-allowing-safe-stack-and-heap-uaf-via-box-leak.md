# Issue 0211: `collect_value_type_params` Skips `TermData::Pointer(_)`, Allowing 100%-Safe Stack & Heap UAF via `Box.leak()` / `Box.into_raw()`

- **Severity**: Sev-0 (Compiler-wide reachability laundering: 100%-safe stack and heap use-after-free via any generic function returning `*T`, including `Box.leak()` and `Box.into_raw()`)
- **Status**: Resolved on branch `swarm/fix-verify` (`append_parametric_reachability` collects pointer-target type params in return types so by-value container parameters such as `Box.into_raw(self) -> *T` and `Box.leak(self) -> *T` propagate `PARAMETRIC_VALUE_PROVENANCE_FIELD` without affecting `classify_container_store`).
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:150-260` (`collect_value_type_params` skips `TermData::Pointer(_)` at lines 256-258)
  - `library/std/mem/boxed.fl:82-86, 100-102` (`Box.into_raw(self) -> *T`, `Box.leak(self) -> *T`)

## Authoritative Contract

- `docs/resource-management/reachability.md` & `docs/resource-management/memory-views.md`: Reachability dependencies inside a type parameter `T` (such as `T = *i32` pointing to a stack local, or `T = str` borrowing a local `String`) MUST be preserved when a generic function returns `*T` pointing to a heap allocation storing that `T`. Returning a pointer to a local stack variable or freed heap buffer from a function MUST be rejected with `E7306`.

## Minimal Self-Contained Repros

### Repro 1: 100%-safe Stack UAF reading dead stack frame (`w65_1d_box_leak_stack_uaf.fl`)
```flurry
use std.mem.Box;

fn make_dangling_stack() -> *(*i32) {
    var local_x = 12345;
    let b = Box<*i32>.new(local_x.ref);
    b.into_raw() -- or b.leak()
}

pub fn main() -> i32 {
    let pp = make_dangling_stack();
    let clobber = [0x41414141, 0x42424242, 0x43434343, 0x44444444];
    let _ = clobber[0usize].*;
    let v = pp.*.*;
    v
}
```

### Repro 2: 100%-safe Heap UAF reading freed `String` buffer (`w65_2d_box_leak_str_heap_uaf.fl`)
```flurry
use std.mem.Box;
use std.string.String;

fn launder_freed_str() -> *str {
    let s = String.from_str("hello_freed_heap_string_1234567890");
    let view: str = s.as_str();
    Box<str>.new(view).leak()
}

pub fn main() -> i32 {
    let dangling_str_ptr = launder_freed_str();
    let overwrite = String.from_str("ZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ");
    let _ = overwrite;
    let first = builtin.compiler.str_byte(dangling_str_ptr.*, 0) match {
        b? => b,
        null => 0u8,
    };
    first.as(i32)
}
```

## Exact Expected vs Actual Output

- **`w65_1d_box_leak_stack_uaf.fl`**:
  - Expected: Compile-time error `E7306` (local `local_x` escapes function scope).
  - Actual: **`CHECK=0 | O0=188 | O2=57`** (silently compiles and reads corrupted dead stack frame garbage instead of `12345`!).
- **`w65_2d_box_leak_str_heap_uaf.fl`**:
  - Expected: Compile-time error `E7306` (local `s` dropped while borrowed by returned `*str`).
  - Actual: **`CHECK=0 | O0=0 | O2=0`** (silently compiles and reads freed heap metadata byte `0` instead of `'h'` = `104`!).
- Control check (`w65_2b_reachability_launder.fl`): `Box.new(x.ref)`, `Box.into_inner()`, `Box.get()`, `Rc.get()`, `Rc.try_unwrap()`, `Vec.pop()`, `VecDeque.pop_front()`, and `HashMap.remove()` ALL properly reject with `E7306` — ONLY `*T`-returning `into_raw()` and `leak()` launder away the reachability dependency!

## Root Cause Analysis

In `compiler/fcu_verify/src/memory_effects.rs:150-260`:
```rust
/// Collect all polymorphic type parameters (`Bound` / `Rigid`) appearing in value positions of `ty`
/// (excluding targets of `TermData::Pointer(_)`, since returning `*T` / `?*T` borrows storage
/// rather than copying out a `T` value).
fn collect_value_type_params(...) {
    ...
    // Do NOT descend into `TermData::Pointer(_)` in return position: returning `*T` / `?*T`
    // creates a storage borrow that must be explicitly declared via `&self.buffer()`.
    _ => {}
}
```
This assumption is unsound: returning `*T` (a pointer to storage holding a `T`) gives the caller **full dereference access to the `T` inside that storage (`pp.*`)**! Even if the outer `*T` storage itself is leaked on the heap (and thus does not depend on `&self`), the inner `T` (e.g. `T = *i32` or `T = str`) STILL holds local reachability dependencies from the arguments (`Box<T>` / `value: T`). Because `collect_value_type_params` stops at `TermData::Pointer(_)`, parametric value provenance is completely stripped for any generic function returning `*T` or `?*T` (including `Box.into_raw` and `Box.leak`).

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w65_wave5/verify_w65_soundness.py`.

## Recommended Fix

1. In `compiler/fcu_verify/src/memory_effects.rs:153-260`, descend into `TermData::Pointer(inner)` inside `collect_value_type_params` when propagating **parametric value provenance** (`PARAMETRIC_VALUE_PROVENANCE_FIELD` — i.e., inner views stored inside `T`), while still requiring explicit `&self.buffer()` for borrowing the container's own storage (`self`). Note: be careful NOT to attach container storage borrows (`self` itself) to `*T` unless declared, only the **parametric inner dependencies** carried by `T` (e.g. `x.ref` inside `Box<*i32>` or `s.as_str()` inside `Box<str>`), so that `Box.leak(Box.new(42))` still works cleanly (`i32` has no local deps) while `Box.leak(Box.new(local_x.ref))` and `Box.leak(Box.new(s.as_str()))` are rejected with `E7306`!
2. Also cross-check `Box.leak` / `Box.into_raw` with custom allocators (`DR-0012`).
