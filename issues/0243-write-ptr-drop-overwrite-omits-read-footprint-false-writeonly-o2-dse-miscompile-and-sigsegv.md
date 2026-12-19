# Issue 0243 · `ExprView::WritePtr` on `Drop`-owning pointees omits `FootprintKind::Read` -> false LLVM `ptr writeonly` -> live `-O2` DSE miscompilation (`O0=42 | O2=0`) and 100%-safe `SIGSEGV` (`O0=50 | O2=139`)

- **Severity**: **Sev-0** (100%-safe silent `-O2` miscompilation, dead-store elimination of live object fields, and live `-O2` `SIGSEGV` on uninitialized stack pointers; affects plain `Drop` structs, struct fields, `Drop` enums, and `std.collections.Vec<T>`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `84964898`. Originally: `Open` (reproduced on `luna-s1-wave18` / `dev@ba924ba9` with `--sysroot library-s1-wave18`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:4345-4456` (`ExprView::WritePtr`)
  - `compiler/fcu_iir/src/llvm_emit.rs` (LLVM parameter attribute emission deriving `ptr writeonly` from `param_written && !param_read`)

## Authoritative `docs/` Citations

- `docs/resource-management/drop-elaboration.md` & `docs/resource-management/memory-effects.md`: Overwriting a live slot through a pointer (`slot.* = fresh`, `slot.field = fresh`) executes `Drop.drop` on the previous value stored in `*slot` **before** storing `fresh`. Any `Drop` implementation reads the previous contents of `*slot` (e.g., to free backing buffers in `Vec<T>`/`Box<T>` or run destructor logic). Therefore, overwriting a `Drop`-owning pointee is a **read-modify-write** (`read(slot)` + `write(slot)` + `kill(slot.buffer())`), NEVER a pure write-only store.
- LLVM Language Reference (`writeonly` parameter attribute): *"On a parameter, `writeonly` indicates that the function may write to, but does not read from, memory reachable through the pointer."* Attaching `writeonly` to a function that invokes `Drop.drop(slot)` before storing is immediate UB under LLVM Dead Store Elimination (DSE).

## Root Cause Analysis

In `compiler/fcu_verify/src/memory_effects.rs:4345-4456` (`ExprView::WritePtr`):

```rust
let write_owns_drop = ...
    || (!self.provider.is_copy_type(self.pt, ptr_pointee_ty)
        && (self.provider.needs_drop_type(self.pt, ptr_pointee_ty)
            || type_may_own_drop_resource(self.pt.fcu, ptr_pointee_ty, 0)));
for dep in &ptr_deps {
    self.check_dep_valid(state, dep, expr);
    self.record_access_for_dep(state, dep, FootprintKind::Write, expr);
    ...
    if is_enum && ... {
        // records FootprintKind::Kill(INTERIOR_SUBVIEW_FIELD)
    } else if write_owns_drop {
        // records FootprintKind::Kill(INTERIOR_SUBVIEW_FIELD)
    }
}
```

`ExprView::WritePtr` records `FootprintKind::Write` (line 4351) and `FootprintKind::Kill(INTERIOR_SUBVIEW_FIELD)` (lines 4408/4437), **but NEVER records `FootprintKind::Read` on `dep` when `write_owns_drop` is true (or when `is_enum` owns a `Drop` payload)!**

Consequently, for ANY function whose only access to a pointer parameter `slot: *T` (where `T` implements or transitively contains `Drop`) is an overwrite (`slot.* = fresh;` or `slot.field = fresh;`), `memory_effects` concludes `param_written[0] == true` and **`param_read[0] == false`**, causing `fcu_iir` / LLVM emission to mark `%0` as **`ptr writeonly captures(none)`**.

Observed directly in `luna dump --emit llvm` on all four overwrite shapes (`w76_6d_writeonly_variants.fl`):
```llvm
define fastcc void @...overwrite_vec(ptr writeonly captures(none) %0, { i64, i64, i64 } %1)
define fastcc void @...overwrite_enum(ptr writeonly captures(none) %0, { i8, [1 x i64] } %1)
define fastcc void @...overwrite_field(ptr writeonly captures(none) %0, { i64 } %1)
define fastcc void @...overwrite_plain(ptr writeonly captures(none) %0, { i64 } %1)
```

Under `--opt-level 2`, LLVM DSE sees prior caller stores to `*slot` followed by a `writeonly` call followed by another store or scope exit, proves the prior stores are unread, and **deletes them** — silently dropping live values (`O0=42 | O2=0`) or leaving pointer fields inside `*slot` uninitialized so `Drop.drop` dereferences garbage stack memory and crashes with **`SIGSEGV` (`O0=50 | O2=139`)**!

*(Distinct from `issues/0239`: `0239` is implicit `Drop` on a local/temp omitting caller write/capture/kill -> false `readonly`; `0243` is `WritePtr` overwriting a `Drop`-owning pointee omitting `FootprintKind::Read` -> false `writeonly` -> LLVM DSE miscompile and `SIGSEGV`.)*

## Minimal Self-Contained Repros

### Repro 1 — 100%-Safe Live `-O2` `SIGSEGV` via Field & Enum Overwrites (`O0=50 | O2=139`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w76_wave16/w76_6f_writeonly_field_enum_dse.fl`:

```flurry
struct ReadOnDrop {
    val: i64,
    out: *i64,
}

impl Drop for ReadOnDrop {
    fn drop(*self) {
        self.out.*.* = self.out.*.* + self.val.*;
    }
}

struct Wrapper {
    inner: ReadOnDrop,
}

enum DropEnum {
    holding(ReadOnDrop),
    empty,
}

^attrs.compilation.inline_never
fn overwrite_field(slot: *Wrapper, fresh: ReadOnDrop) -> void {
    slot.inner = fresh;
}

^attrs.compilation.inline_never
fn overwrite_enum(slot: *DropEnum, fresh: DropEnum) -> void {
    slot.* = fresh;
}

^attrs.compilation.inline_never
fn make_val(n: i64) -> i64 {
    n
}

fn main() -> i32 {
    var obs1: i64 = 0i64;
    var obs2: i64 = 0i64;
    var dummy: i64 = 0i64;

    var w = Wrapper { inner: ReadOnDrop { val: 1i64, out: obs1.ref } };
    w.inner.val = make_val(20i64);
    overwrite_field(w.ref, ReadOnDrop { val: 0i64, out: dummy.ref });
    w.inner.val = 0i64;

    var e = DropEnum.holding(ReadOnDrop { val: make_val(30i64), out: obs2.ref });
    overwrite_enum(e.ref, DropEnum.empty);
    e = DropEnum.empty;

    (obs1 + obs2).as(i32)
}
```

### Repro 2 — 100%-Safe Live `-O2` Silent DSE Miscompile (`O0=42 | O2=0`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w76_wave16/w76_6b_writeonly_drop_dse_live.fl`:

```flurry
struct ReadOnDrop {
    val: i64,
    out: *i64,
}

impl Drop for ReadOnDrop {
    fn drop(*self) {
        self.out.*.* = self.val.*;
    }
}

^attrs.compilation.inline_never
fn overwrite_slot(slot: *ReadOnDrop, fresh: ReadOnDrop) -> void {
    slot.* = fresh;
}

^attrs.compilation.inline_never
fn make_val(n: i64) -> i64 {
    n
}

fn main() -> i32 {
    var observed: i64 = 0i64;
    var dummy: i64 = 0i64;
    var box_slot = ReadOnDrop { val: 1i64, out: observed.ref };
    box_slot.val = make_val(42i64);
    let fresh = ReadOnDrop { val: 99i64, out: dummy.ref };
    overwrite_slot(box_slot.ref, fresh);
    box_slot.val = 0i64;
    observed.as(i32)
}
```

## Exact Expected vs Actual Output

Commands:
```bash
luna-current check  <file> --sysroot library-s1-wave18
luna-current build  <file> --sysroot library-s1-wave18 --opt-level 0 -o out.o0
luna-current build  <file> --sysroot library-s1-wave18 --opt-level 2 -o out.o2
```

| Repro | `check` | Expected | Actual `-O0` | Actual `-O2` |
|---|---:|---:|---:|---:|
| `w76_6f_writeonly_field_enum_dse.fl` | `0` | `50` | `50` | **`139` (`SIGSEGV`)** |
| `w76_6b_writeonly_drop_dse_live.fl` | `0` | `42` | `42` | **`0` (DSE deleted store)** |
| `w76_6d_writeonly_variants.fl` (`dump --emit llvm`) | `0` | no `writeonly` on `Vec`/`enum`/`field`/`plain` | emits `ptr writeonly captures(none)` on all 4 | emits `ptr writeonly captures(none)` on all 4 |

## Formal Z3 Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w76_wave16/verify_w76_soundness.py`:
- Under the current rule (`write_owns_drop` omits `FootprintKind::Read`), `writeonly` permits LLVM DSE to replace pre-call `v0 = 42` with `undef`/`0` (**SAT** counterexample: `obs_flurry = 42 != obs_o2 = 0`).
- Requiring `FootprintKind::Read` whenever `write_owns_drop` (or `Drop`-owning enum/field) is true makes `(write_owns_drop && emit_writeonly)` **UNSAT**.

## Recommended Fix

In `compiler/fcu_verify/src/memory_effects.rs` (`ExprView::WritePtr`):
1. Whenever `write_owns_drop` is true (including `Drop`-owning structs, `Drop`-owning enums, generic `T` not proven `Copy`/no-drop, and `Drop`-owning fields overwritten through a pointer), record `FootprintKind::Read` on `dep` (and mark `param_read[p_idx] = true` / propagate `Drop.drop` read/write/capture effects just as for `issues/0239`).
2. Add regression tests verifying that `overwrite_plain`, `overwrite_field`, `overwrite_enum`, and `overwrite_vec` NEVER emit `ptr writeonly` and produce identical `-O0` and `-O2` results (`42` and `50`, no `SIGSEGV`).
