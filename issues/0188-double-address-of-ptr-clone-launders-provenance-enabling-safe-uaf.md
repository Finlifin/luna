# Issue 0188: `AddressOf(AddressOf(local))` / `AddressOf(PtrField(...))` (`x.ref.clone()`, `s.ref.a.clone()`) Completely Launders Memory-View Provenance — 3-Line Safe Stack & Heap UAF + Cross-Thread Race

- **Severity**: Sev-0 (Critical Memory-Safety Unsoundness: 3 lines of 100%-safe code return a dangling stack pointer, cause heap use-after-free on `Vec<T>` and `Box<T>`, and cause unsynchronized cross-thread data races on `Arc<T>`)
- **Status**: Resolved on branch `swarm/fix-verify` (`eval_call` preserves direct provenance for rvalue `AddressOf` receivers and keeps existing `interior_generation`/`buffer_depth` across `DEREF_VALUE_PROVENANCE_FIELD` calls).
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:4120-4156` (`ExprView::AddressOf` non-local target branch)
  - `compiler/fcu_verify/src/memory_effects.rs:8791-8823` (`eval_call` `is_deref_elem` `continue;` dropping `adep`)
  - `compiler/fcu_verify/src/memory_effects.rs:13490-13507` (`is_rvalue_temp_target` returning `false` for `AddressOf`, `PtrField`, `PtrAnonField`)

## Authoritative Specification Citations
- `docs/resource-management/reachability.md` & `docs/resource-management/pointers.md`:
  - A pointer derived from a local variable or container buffer MUST retain its provenance through any safe operation (`Clone.clone`, `&self.*` methods) so that returning it out of the owner's scope (`E7306`), dereferencing it after reallocation/drop (`E7302`), or escaping it to another thread (`E7306`) is rejected.

## Minimal Self-Contained Repros

### Repro 1: 4-in-1 Safe Exploit — Stack UAF, `Vec` Heap UAF, `Box` Heap UAF, and `Arc` Cross-Thread Data Race (`w54_4d_all4_uaf_zero_day.fl`)
```flurry
use std.prelude.*;
use std.collections.Vec;
use std.mem.Box;
use std.mem.Arc;
use std.sync.thread;

-- Vector 1: 3-line 100%-SAFE dangling stack pointer return via `x.ref.clone()` (`address-of(address-of(x))`)!
^attrs.compilation.inline_never
fn return_dangling_stack_ptr() -> *i32 {
    var x: i32 = 12345;
    x.ref.clone()
}

^attrs.compilation.inline_never
fn smash_stack() -> i32 {
    var a: i32 = 99999;
    var b: i32 = 88888;
    var c: i32 = 77777;
    var d: i32 = 66666;
    a + b + c + d
}

-- Vector 2: 100%-SAFE `Vec<i32>` heap UAF via `v.ref.clone()`!
fn test_vec_uaf() -> i32 {
    var v = Vec<i32>.new();
    v.ref.push(111);
    let vp: *Vec<i32> = v.ref.clone(); -- LAUNDERS provenance of `v`!
    let sl = vp.as_slice();
    let p: *i32 = sl[0usize];
    var i: i32 = 0;
    while i < 128 {
        v.ref.push(i + 500); -- Reallocates & frees `p`!
        i = i + 1;
    }
    p.* -- 100%-SAFE HEAP USE-AFTER-FREE!
}

-- Vector 3: 100%-SAFE `Box<i32>` heap UAF via `b.ref.clone()` across scope exit!
fn test_box_uaf() -> i32 {
    var dummy: i32 = 0;
    var p: *i32 = dummy.ref;
    do {
        var b = Box<i32>.new(111);
        let bp: *Box<i32> = b.ref.clone(); -- LAUNDERS provenance of `b`!
        p = bp.as_ptr();
    }; -- `b` IS DROPPED & FREED HERE!
    let _p1 = Box<i32>.new(999);
    let _p2 = Box<i32>.new(888);
    let _p3 = Box<i32>.new(777);
    let _p4 = Box<i32>.new(666);
    p.* -- 100%-SAFE HEAP USE-AFTER-FREE!
}

-- Vector 4: 100%-SAFE `Arc<i32>` cross-thread data race + escape via `a1.ref.clone()`!
fn test_arc_race() -> i32 {
    let a1 = Arc<i32>.new(0);
    let p? = a1.ref.get_mut() else { return 1; };
    let ap: *Arc<i32> = a1.ref.clone(); -- LAUNDERS provenance of `a1`!
    let view = ap.as_ref();
    let _ = thread.scope(|s: *thread.ThreadScope| {
        let _h = s.spawn(|| {
            var acc: i32 = 0;
            var i: i32 = 0;
            while i < 10000 {
                acc = acc +% view.get();
                i = i + 1;
            }
            let _ = acc;
        });
        var j: i32 = 1;
        while j <= 10000 {
            p.* = j;
            j = j + 1;
        }
    });
    p.*
}

fn main() -> i32 {
    let dp = return_dangling_stack_ptr();
    let _ = smash_stack();
    let v1 = dp.*;
    let v2 = test_vec_uaf();
    let v3 = test_box_uaf();
    let v4 = test_arc_race();
    var hits: i32 = 0;
    if v1 != 12345 { hits = hits + 1; }
    if v2 != 111 { hits = hits + 2; }
    if v3 != 111 { hits = hits + 4; }
    if v4 == 10000 { hits = hits + 8; }
    if hits > 0 { return hits; }
    42
}
```

### Repro 2: `PtrField` variant (`s.ref.a.clone()`, `w54_4e_ptrfield_clone_launder.fl`)
```flurry
use std.prelude.*;
struct Pair { a: i32, b: i32 }

^attrs.compilation.inline_never
fn return_dangling_field_ptr() -> *i32 {
    var s = Pair { a: 55555, b: 66666 };
    s.ref.a.clone()
}
```

## Expected vs Actual Output
- **Expected**: All 5 vectors MUST be rejected by `luna check`:
  - `return_dangling_stack_ptr` & `return_dangling_field_ptr`: `E7306` (local address escapes function scope).
  - `test_vec_uaf` & `test_box_uaf`: `E7302` (use of invalidated memory view after reallocation / scope exit).
  - `test_arc_race`: `E7306` (local `a1` escapes into `thread.scope` spawn) and/or aliasing conflict with `get_mut()`.
- **Actual (`luna-s1-wave17` @ `caae69a5`)**:
  - `w54_4d_all4_uaf_zero_day.fl`: **`CHECK=0 | BUILD0=0 | BUILD2=0 | O0=15 | O2=15`** (`1 + 2 + 4 + 8`: all 4 memory-corruption / data-race exploits succeeded live!).
  - `w54_4e_ptrfield_clone_launder.fl`: **`CHECK=0 | BUILD0=0 | BUILD2=0 | O0=77 | O2=77`** (`p.*` read smashed stack memory!).

## Formal Verification (Z3)
`tmp/formals/deep-audit/round-84a05d05/w54/verify_w54_soundness.py`:
- `[0188] Z3 SAT (provenance laundering on x.ref.clone()): [x_in_local_deps_of_x = False, is_rvalue_temp = False, x_in_inner_deps = True]`

## Root Cause Analysis
1. In `compiler/fcu_verify/src/memory_effects.rs:13490-13507`, `is_rvalue_temp_target` returns **`false`** for `ExprView::AddressOf(_)`, `ExprView::PtrField { .. }`, and `ExprView::PtrAnonField { .. }`.
2. When elaborating `x.ref.clone()` (calling `impl Clone for *T::clone(*self) -> &self.* *T`), the receiver argument is `AddressOf(AddressOf(Local(x)))` (or `AddressOf(PtrField(AddressOf(Local(s)), 0))`).
   - `eval_expr(AddressOf(target))` (`memory_effects.rs:4121-4155`) sees `resolve_root_local(target) == None` and `is_rvalue_temp_target(target) == false`, so it returns `inner_deps = { ViewDep { node: Local(x) } }` directly as `arg_deps[0]`.
3. In `eval_call` (`memory_effects.rs:8791-8823`), when propagating `DEREF_VALUE_PROVENANCE_FIELD` (`&self.*`) or `PARAMETRIC_ELEM_PROVENANCE_FIELD` (`is_deref_elem == true`):
   ```rust
   if is_deref_elem {
       if let Some(node) = state.nodes.get(adep.node.0 as usize) {
           if let ResourceOrigin::Local(loc) = node.origin {
               if let Some(carried) = state.local_deps.get(loc.index()).cloned() {
                   for cdep in carried { ... insert_dep(&mut ret_deps, propagated); }
               }
               continue; // <--- DROPS `adep` EVEN WHEN `arg_expr` WAS NOT `AddressOf(Local(loc))`!
           }
       }
   }
   ```
   Because `eval_call` assumes every `ResourceOrigin::Local(loc)` in `arg_deps[slot]` is the **pointer-holding local `loc`** (whose value provenance lives in `state.local_deps[loc]`), it looks up `state.local_deps[x]` (which is **empty** for `var x: i32` / `var v: Vec<i32>` / `var b: Box<i32>` / `let a1: Arc<i32>`!), and hits `continue;`, **completely discarding `adep` (`Local(x)`)**!
   Thus `ret_deps` is empty (`{}`), completely laundering all provenance! (By contrast, `let p = x.ref; p.clone()` passes `AddressOf(Local(p))`, where `local_deps[p] = { Local(x) }`, so it is properly rejected.)

## Recommended Fix
1. In `compiler/fcu_verify/src/memory_effects.rs:8795-8823`, ONLY treat `ResourceOrigin::Local(loc)` as an indirection into `state.local_deps[loc]` when `arg_exprs[edge.param_slot]` actually addresses that local slot (i.e., `AddressOf(inner)` with `resolve_root_local(inner) == Some((loc, _))`)! When `arg_expr` is an rvalue pointer (`AddressOf(AddressOf(...))`, `AddressOf(PtrField(...))`, `AddressOf(PtrAnonField(...))`, or any non-local pointer expression), `adep` IS ALREADY the dereferenced value provenance (`&self.*`) and MUST be propagated directly into `ret_deps` (and NEVER discarded via `continue;`)!
2. Also audit `is_rvalue_temp_target` (`memory_effects.rs:13490-13507`): `AddressOf(_)`, `PtrField`, and `PtrAnonField` produce rvalue pointer values (taking their address materializes a temporary stack slot holding that pointer); ensure any temporary slot created for `AddressOf(rvalue_ptr)` neither leaks the temp slot's stack address nor drops `inner_deps` under `is_deref_elem`.
3. Add regression tests in `fcu_verify` & E2E covering `x.ref.clone()`, `s.ref.a.clone()`, `v.ref.clone().as_slice()[0]`, `b.ref.clone().as_ptr()`, and `a1.ref.clone().as_ref()` (plus positive `let p = x.ref; p.*` / `let q = static_var.ref.clone();` controls).
