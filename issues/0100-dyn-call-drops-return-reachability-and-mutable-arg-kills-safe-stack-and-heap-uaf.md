# Issue 0100: `ExprView::DynCall` Drops Return Reachability (`DepSet::new()`) and Omits Mutable Pointer Argument Kills → 100%-Safe Stack UAF & Heap UAF

- **Severity**: Sev-0 (100%-Safe Stack UAF, Heap UAF via Escaped View, and Heap UAF via Unkilled Mutable Argument)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `sound/fixes@5992ce01`, `luna-s1-w12`, `--sysroot tmp/formals/deep-audit/library-s1-w12`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:3692-3722` (`ExprView::DynCall`)
- **Formal Z3 Proof**: `tmp/formals/deep-audit/round-84a05d05/verify_w13_soundness.py` (`0100A-buggy` SAT, `0100B-buggy` SAT)

## Authoritative `docs/` Citations

- `docs/resource-management/reachability.md` & `docs/resource-management/memory-effects.md`:
  - Dynamic interface (`dyn Trait`) calls MUST propagate return reachability dependencies declared on the trait method (or conservatively union receiver + argument dependencies when returning a pointer/view/closure-carrying type) so returned views cannot outlive a dropped receiver or local stack frame (`E7306` / `E7302`).
  - Impure dynamic interface calls MUST conservatively invalidate (`bump_interior_generation` / `invalidate_layout`) any mutable pointer arguments (and receiver views) just as `eval_call` does for unannotated indirect function calls (`memory_effects.rs:5310-5395`).

## Root Cause Analysis

`compiler/fcu_verify/src/memory_effects.rs:3692-3722` handles `ExprView::DynCall` by validating inputs and then unconditionally returning **`DepSet::new()`** without performing ANY invalidation on mutable pointer arguments or propagating ANY return reachability:

```rust
ExprView::DynCall { receiver, member, arguments, .. } => {
    let recv_deps = self.eval_expr(state, receiver);
    for dep in &recv_deps { self.check_dep_valid(state, dep, expr); }
    for arg in arguments.iter() {
        let adeps = self.eval_expr(state, arg.value);
        for dep in &adeps { self.check_dep_valid(state, dep, expr); }
    }
    ...
    DepSet::new()
}
```

This creates three immediate 100%-safe UAF vulnerabilities:
1. **Stack UAF (`p1e2`)**: Returning `d.get_ptr()` (`fn get_ptr(*self) -> &self *i32`) from a function returns a dangling pointer to local `d: dyn GetPtr` (`E7306` completely bypassed!).
2. **Heap UAF via dropped `dyn` receiver (`p1e`)**: `escaped = d2.get_slice()` (`fn get_slice(*self) -> &self Slice<i32>`) survives `d2`'s scope exit (`Vec<i32>` freed!), reading poisoned heap memory `99` (`E7302` completely bypassed!).
3. **Heap UAF via unkilled mutable pointer argument (`p1e3`)**: Unlike `IndirectCall` (`f(v.ref)` which properly triggers `E7302`), `d.grow(v.ref)` on `dyn Grower` NEVER bumps `v`'s `interior_generation`, allowing a live `sl = v.as_slice()` to read poisoned freed heap memory `99` after `d.grow(v.ref)` reallocates `v`!

## Minimal Self-Contained Repros

### Repro A: 100%-Safe Stack UAF (`p1e2_dyn_trait_escape_local_ptr.fl`)

```flurry
pub trait GetPtr {
    fn get_ptr(*self) -> &self *i32;
}

pub struct Box1 { x: i32 }
impl GetPtr for Box1 {
    fn get_ptr(*self) -> &self *i32 { self.x }
}

fn make_dangling_ptr() -> *i32 {
    let b = Box1 { x: 42 };
    let d: dyn GetPtr = b.dyn(GetPtr);
    d.get_ptr() -- escapes local `d` without E7306!
}

fn clobber() -> i32 {
    var a: Array<i32, 32> = [99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99,99];
    a[0].* + a[31].*
}

pub fn main() -> i32 {
    let p = make_dangling_ptr();
    let _ = clobber();
    p.*
}
```

### Repro B: 100%-Safe Heap UAF via Escaped `&self Slice<i32>` (`p1e_dyn_trait_return_view_uaf.fl`)

```flurry
use std.prelude.*;

pub trait Viewable {
    fn get_slice(*self) -> &self Slice<i32>;
}
pub struct Holder { v: Vec<i32> }
impl Viewable for Holder {
    fn get_slice(*self) -> &self Slice<i32> { self.v.as_slice() }
}

pub fn main() -> i32 {
    var escaped: Slice<i32> = Slice<i32>.empty();
    do {
        var h2 = Holder { v: Vec<i32>.new() };
        h2.v.push(42);
        var d2: dyn Viewable = h2.dyn(Viewable);
        escaped = d2.get_slice();
    }; -- d2 and its Vec<i32> freed here!
    var p1 = Vec<i32>.with_capacity(4usize);
    p1.push(99); p1.push(99); p1.push(99); p1.push(99);
    var p2 = Vec<i32>.with_capacity(4usize);
    p2.push(99); p2.push(99); p2.push(99); p2.push(99);
    let got = escaped.get(0usize) match { x? => x, null => 0 };
    let _ = p1.len() + p2.len();
    got
}
```

### Repro C: 100%-Safe Heap UAF via Unkilled Mutable `*Vec<i32>` Argument (`p1e3_dyn_call_kills_vec_arg_uaf.fl`)

```flurry
use std.prelude.*;

pub trait Grower {
    fn grow(*self, v: *Vec<i32>);
}
pub struct MyGrower {}
impl Grower for MyGrower {
    fn grow(*self, v: *Vec<i32>) {
        var i: i32 = 0;
        while i < 64 { v.push(1); i = i + 1; }
    }
}

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(10); v.push(20);
    let sl = v.as_slice();
    let g = MyGrower {};
    let d: dyn Grower = g.dyn(Grower);
    d.grow(v.ref); -- reallocates v without killing sl!
    var p1 = Vec<i32>.with_capacity(4usize);
    p1.push(99); p1.push(99); p1.push(99); p1.push(99);
    var p2 = Vec<i32>.with_capacity(4usize);
    p2.push(99); p2.push(99); p2.push(99); p2.push(99);
    let got = sl.get(0usize) match { x? => x, null => 0 };
    let _ = p1.len() + p2.len();
    got
}
```

## Exact Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current --sysroot tmp/formals/deep-audit/library-s1-w12 --cache-dir tmp/formals/deep-audit/cache-s1-w12`:

- **Repro A (`p1e2_dyn_trait_escape_local_ptr.fl`)**:
  - **Expected**: `luna check` exits `1` with `[E7306]` (`local address escapes function scope`).
  - **Actual**: `luna check` exits **`0`**; **O0 exits `99`** (reads clobbered stack!), **O2 exits `232`** (UB!).
- **Repro B (`p1e_dyn_trait_return_view_uaf.fl`)**:
  - **Expected**: `luna check` exits `1` with `[E7302]` / `[E7306]`.
  - **Actual**: `luna check` exits **`0`**; **O0 exits `99`**, **O2 exits `99`** (reads poisoned freed heap!).
- **Repro C (`p1e3_dyn_call_kills_vec_arg_uaf.fl`)**:
  - **Expected**: `luna check` exits `1` with `[E7302]` (matching `p3b_indirect_call_kills_vec_arg_uaf.fl`).
  - **Actual**: `luna check` exits **`0`**; **O0 exits `99`**, **O2 exits `99`** (reads poisoned freed heap!).

## Recommended Fix

In `compiler/fcu_verify/src/memory_effects.rs:3692-3722` (`ExprView::DynCall`):
1. Apply the same conservative mutable-argument / receiver / unseparated-param / `GlobalStatic` invalidation (`bump_interior_generation` + `invalidate_layout`) used in `eval_call` (`memory_effects.rs:5310-5395`) for impure trait methods (and honor explicit `outcomes kill(...)` on the trait method signature `member`).
2. When the `DynCall` result type `type_may_carry_view(call_ret_ty)` or `type_may_contain_closure(call_ret_ty)`: propagate return reachability from the trait method's declared `&...` guarantees (or conservatively union `recv_deps` + `arg_deps` with `interior_generation: Some(node.interior_generation)` on alive nodes!) instead of returning `DepSet::new()`.
