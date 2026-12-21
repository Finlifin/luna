# Issue 0088: Runtime-Dependent Allocator Containers Fail in Closures (`missing drop environment for hole 0`), Tuples (`unresolved-hole`), and Generic Structs/Enums (False `E2202`)

- **Severity**: High (Blocks Core Runtime-Dependent Allocator Composability in Closures, Tuples, and Generic Aggregates)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `sound/fixes@5992ce01` / `luna-s1-w12`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/llvm_emit.rs` (`L4399–4410`: `"missing drop environment for hole 0"`)
  - `compiler/fcu_iir/src/lower.rs` & `verify.rs` (`L520–530`: `(iir-error unresolved-hole "callee[2].type_arg" (index 0) (sort runtime))`)
  - `compiler/fcu_elab/src/exprs.rs` (generic nominal struct/enum instantiation stripping `RuntimeEnvId` on type arguments)
- **Authoritative Spec Citations**:
  - `docs/type/runtime-dependent-type.md` & `docs/compilation/runtime-dependent-types.md` (runtime-dependent types carrying `quote` allocator environments must compose seamlessly inside closures, tuples, generic structs, and enums with full `Drop` environment delivery)

---

## Summary

Three closely related bugs prevent runtime-dependent allocator containers (such as `Box<i32, .A = ArenaAllocator, .allocator = arena.ref>` or `Box<i32, .A = TrackAlloc, .allocator = tr.ref>`) from composing with closures, tuples, and user-defined generic structs/enums:

1. **Defect A — Capturing Runtime-Dependent `Drop` Container in Closure Crashes LLVM Emission (`llvm_emit.rs:4409`)**:
   - Capturing `b: Box<i32, .A = TrackAlloc, .allocator = tr.ref>` by value in a closure `let f = || -> i32 { b.get() };` passes `luna check` (`rc=0`), then aborts native codegen at both `--opt-level 0` and `--opt-level 2` with:
     `luna: error: CGU pkg6_mod0_s0 direct LLVM-C emission failed: (emit-error malformed-unit "missing drop environment for hole 0")`
2. **Defect B — Storing Runtime-Dependent `Drop` Container in Tuple Crashes IIR Lowering (`verify.rs:528`)**:
   - Placing `b: Box<i32, .A = ArenaAllocator, .allocator = arena.ref>` in a tuple `let pair = (b, 1i32);` and destructuring `pair match { (v, _) => v.get() }` passes `luna check` (`rc=0`), then crashes `fcu_iir` lowering with:
     `luna: error: fcu_iir lowering failed for rdep_box_in_tuple_drop.main: (iir-error unresolved-hole "callee[2].type_arg" (index 0) (sort runtime))`
3. **Defect C — Instantiating User Generic `struct` / `enum` With Runtime-Dependent Type False-Rejects (`E2202`)**:
   - `Wrap<Box<i32, .A = ArenaAllocator, .allocator = arena.ref>> { inner: b }` and `Hold<Box<i32, .A = ArenaAllocator, .allocator = arena.ref>>.some(b)` fail `luna check` with a self-contradictory diagnostic:
     `[E2202] Error: type mismatch: expected Box<i32, ArenaAllocator, _>, found Box<i32, ArenaAllocator, _>`
   - (Contrast: `?Box<...>` works end-to-end with `check=0`, `run O0=42`, whereas user generic `Wrap<Box<...>>` and `Hold<Box<...>>` lose the `RuntimeEnvId` on the type argument during field/variant instantiation!)

---

## Minimal Self-Contained Repros

### Repro 1: Closure Capturing Runtime-Dependent `Box` (`rdep_box_in_closure_drop.fl`)
File: `tmp/formals/deep-audit/round-84a05d05/w10_probes/rdep_box_in_closure_drop.fl`
```flurry
use std.mem.{Allocator, AllocErr, Box, DefaultAllocator, Layout, RawBlock};

struct TrackAlloc { pub allocs: i32, pub deallocs: i32 }
impl Allocator for TrackAlloc {
    fn allocate(*self, layout: Layout) -> !AllocErr RawBlock {
        self.allocs.* = self.allocs.* + 1i32;
        DefaultAllocator.default.allocate(layout)
    }
    fn allocate_zeroed(*self, layout: Layout) -> !AllocErr RawBlock {
        self.allocs.* = self.allocs.* + 1i32;
        DefaultAllocator.default.allocate_zeroed(layout)
    }
    unsafe fn deallocate(*self, block: RawBlock) {
        self.deallocs.* = self.deallocs.* + 1i32;
        DefaultAllocator.default.deallocate(block);
    }
    unsafe fn reallocate(*self, block: RawBlock, new_layout: Layout) -> !AllocErr RawBlock {
        DefaultAllocator.default.reallocate(block, new_layout)
    }
}

pub fn main() -> i32 {
    var tr = TrackAlloc { allocs: 0i32, deallocs: 0i32 };
    do {
        let b = Box<i32, .A = TrackAlloc, .allocator = tr.ref>.new(42i32)! { _ => return 99i32 };
        let f = || -> i32 { b.get() };
        let _ = f();
    };
    tr.deallocs
}
```

### Repro 2: Tuple Holding Runtime-Dependent `Box` (`rdep_box_in_tuple_drop.fl`)
File: `tmp/formals/deep-audit/round-84a05d05/w10_probes/rdep_box_in_tuple_drop.fl`
```flurry
use std.mem.{ArenaAllocator, Box};

pub fn main() -> i32 {
    var arena = ArenaAllocator.new();
    let b = Box<i32, .A = ArenaAllocator, .allocator = arena.ref>.new(42i32)! { _ => return 1i32 };
    let pair = (b, 1i32);
    pair match {
        (v, _) => v.get(),
    }
}
```

### Repro 3: Generic User Struct/Enum Holding Runtime-Dependent `Box` (`rdep_box_in_struct_drop.fl`, `rdep_box_in_enum_drop.fl`)
```flurry
use std.mem.{ArenaAllocator, Box};

struct Wrap where T { pub inner: T }

pub fn main() -> i32 {
    var arena = ArenaAllocator.new();
    let b = Box<i32, .A = ArenaAllocator, .allocator = arena.ref>.new(42i32)! { _ => return 1i32 };
    let w = Wrap<Box<i32, .A = ArenaAllocator, .allocator = arena.ref>> { inner: b };
    w.inner.get()
}
```

---

## Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current` (`luna-s1-w12`, `sound/fixes@5992ce01`) and `--sysroot tmp/formals/deep-audit/library-s1-w12`:

- **Expected**:
  - Repro 1: `check=0`, `build=0`, `run O0/O2` exits `1` (`tr.deallocs == 1`, properly passing `tr.ref` to `b`'s `Drop` when closure `f` drops).
  - Repro 2: `check=0`, `build=0`, `run O0/O2` exits `42`.
  - Repro 3: `check=0`, `build=0`, `run O0/O2` exits `42`.
- **Actual**:
  - Repro 1: `check=0`, `build O0/O2` fails with `(emit-error malformed-unit "missing drop environment for hole 0")`.
  - Repro 2: `check=0`, `build O0` fails with `(iir-error unresolved-hole "callee[2].type_arg" (index 0) (sort runtime))`.
  - Repro 3 (`struct` & `enum`): `check=1` with `[E2202] expected Box<i32, ArenaAllocator, _>, found Box<i32, ArenaAllocator, _>`.

---

## Root Cause & Recommended Fix

1. **Closure drop env delivery (`fcu_iir/src/lower.rs` & `llvm_emit.rs:4399–4410`)**: When synthesizing or emitting drop glue for a closure capturing runtime-dependent fields, carry the captured field's `RuntimeEnvId` holes into the closure's drop-env plan (so `resolve_drop_env` resolves hole 0 from the enclosing frame's local/env param rather than failing with `missing drop environment for hole 0`).
2. **Tuple lowering (`fcu_iir/src/lower.rs` & `verify.rs:520–530`)**: Preserve the callee's `env_shape` holes when lowering calls/drop-glue for tuple-projected runtime-dependent bindings (`callee[2].type_arg` hole 0).
3. **Generic struct/enum field instantiation (`fcu_elab/src/exprs.rs`)**: Preserve `RuntimeEnvId` on explicit generic type arguments (`Wrap<Box<..., .allocator = arena.ref>>`) when instantiating struct literal fields and enum variant payloads instead of dropping `arg.env` to `RuntimeEnvId::EMPTY`.
