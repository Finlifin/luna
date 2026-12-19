# Issue 0061: Owned By-Value `x.dyn(Trait)` Causes Stack Use-After-Return, Loop Slot Aliasing Corruption, and Silent `Drop`/`Linear` Resource Leaks

- **Severity**: Critical (Memory Safety — Stack Use-After-Return, Silent Heap/Stack Corruption Across Loop Iterations, and Complete `Drop` / `Linear` Obligation Bypass in Safe Flurry)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (`dev@84a05d05`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/llvm_emit.rs` (`IirInstView::DynCast` L5876-5930, `IirInstView::DropTraitObject` L8135-8169)
  - `compiler/fcu_verify/src/memory_effects.rs` (`ExprView::DynCast` L5004-5006)
  - `compiler/fcu_verify/src/affine_cleanup.rs` (`ExprView::DynCast` L2140-2154)
- **Authoritative `docs/` Citations**:
  - [`docs/traits/dynamic-interfaces.md`](../docs/traits/dynamic-interfaces.md#L19) (“动态封装沿用对象、指针及环境原有的资源规则；dyn 本身不意味着值已经转移，也不意味着指向对象自动获得更长生命”)
  - [`docs/traits/dynamic-interfaces.md`](../docs/traits/dynamic-interfaces.md#L41) (“封装已有指针时，动态视图保留对目标的依赖，不接管外部对象的清理责任。按值封装则按主体实际的移动、复制和清理契约交付。”)
  - [`docs/traits/dynamic-interfaces.md`](../docs/traits/dynamic-interfaces.md#L166) (“只保存指针的动态视图不能析构被指向的外部对象。拥有主体的封装则必须在实际退出路径上兑现其清理责任。”)
  - [`docs/resource-management/linearity.md`](../docs/resource-management/linearity.md) (`Linear` types MUST be explicitly consumed and cannot be silently dropped or leaked)
  - Related design decision: [`tmp/flurry-design-review/DR-0007`](../tmp/flurry-design-review/DR-0007-dyn-trait-self-return-storage-and-ownership-conflation.md) (author confirmed Option A: borrowed `*dyn Trait` vs allocator-backed owned containers without compiler magic for `Box`).

---

## Summary

By-value `x.dyn(Trait)` (`by_pointer == false`) currently compiles and runs in safe Flurry with **three distinct critical memory-safety / resource-safety bugs**:

1. **Stack Use-After-Return (`llvm_emit.rs:5896-5903` + `memory_effects.rs:5004-5006`)**:
   - In `llvm_emit.rs:5896-5903`, when `by_pointer == false`, `IirInstView::DynCast` stack-allocates the concrete value in the **current function's stack frame** (`let slot = self.sink.build_alloca(subj_llvm, "dyn_box"); self.sink.build_store(val, slot);`) and packs that stack pointer as field `0` (`data_ptr`) of the returned `dyn Trait` fat pointer.
   - Meanwhile `memory_effects.rs:5004-5006` checks `ExprView::DynCast { value: e, .. } => self.eval_expr(state, e)`, which returns an **empty `DepSet`** for by-value `g.dyn(Reader)` (unlike `g.ref.dyn(Reader)` which gets `E7306`).
   - Result: A safe function `fn make_reader() -> dyn Reader { let g = Boxed { ... }; g.dyn(Reader) }` passes `luna check` and returns a **dangling stack pointer**! Reading through `r.read()` after another call clobbers the stack reads corrupted garbage (`-O0` returns `1` vs `-O2` returns `0`).

2. **Intra-Function Loop Slot Aliasing Corruption (`llvm_emit.rs:5900`)**:
   - Even WITHOUT escaping a function, `build_alloca` places `"dyn_box"` in the function's entry block (single stack slot). Creating two `dyn Trait` values in a `while` loop (`d1 = tmp.dyn(Reader)` on iter 0, `d2 = tmp.dyn(Reader)` on iter 1) causes BOTH `d1` and `d2` to point to the **exact same stack slot**!
   - Iteration 1 silently overwrites `d1`'s owned payload (`100` → `101`) at **BOTH `-O0` AND `-O2`**!

3. **Silent `Drop` AND `Linear` Obligation Leak (`affine_cleanup.rs:2140-2154`)**:
   - `g.dyn(Trait)` moves `g` in `affine_cleanup.rs:2145`, suppressing `g`'s own `Drop` and discharging `g`'s `Linear` obligation — YET the resulting `dyn Trait` local in the callee (`fn take_owned(p: dyn Ping)`) is **never scheduled for `DropTraitObject`** and **never inherits `Linear` obligation**!
   - Result:
     - Moving a `Drop` value into `t.dyn(Ping)` and letting the `dyn Ping` go out of scope **leaks the destructor completely (`ctr.drops == 0` at both `-O0` and `-O2`)**!
     - Moving a `Linear` value (`impl Linear for MustClose {}`) into `m.dyn(Ping)` and passing it to `fn swallow_dyn(p: dyn Ping) -> i32 { p.id() }` **passes `luna check` with 0 errors and silently discards the `Linear` resource**!

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: Stack Use-After-Return in Safe Flurry

File: [`tmp/formals/deep-audit/round-84a05d05/dyn2/dyn_owned_return_stack_uaf.fl`](../tmp/formals/deep-audit/round-84a05d05/dyn2/dyn_owned_return_stack_uaf.fl)

```flurry
trait Reader {
    fn read(*self) -> i64;
}

struct Boxed {
    a: i64, b: i64, c: i64, d: i64,
}

impl Reader for Boxed {
    fn read(*self) -> i64 = self.a.* + self.b.* + self.c.* + self.d.*;
}

fn make_reader() -> dyn Reader {
    let g = Boxed { a: 10i64, b: 20i64, c: 30i64, d: 40i64 };
    g.dyn(Reader)
}

fn clobber_stack(x: i64) -> i64 {
    var a1: i64 = x; var a2: i64 = x + 1i64; var a3: i64 = x + 2i64;
    var a4: i64 = x + 3i64; var a5: i64 = x + 4i64; var a6: i64 = x + 5i64;
    var a7: i64 = x + 6i64; var a8: i64 = x + 7i64; var a9: i64 = x + 8i64;
    var a10: i64 = x + 9i64;
    a1 + a2 + a3 + a4 + a5 + a6 + a7 + a8 + a9 + a10
}

pub fn main() -> i32 {
    let r = make_reader();
    let _ = clobber_stack(999999i64);
    let v = r.read();
    if v == 100i64 { 0i32 } else { 1i32 }
}
```

- **Expected**: Either compile-time rejection (`E7306` / disallow non-pointer escaping stack-backed `dyn Trait`), or valid non-dangling storage producing `v == 100i64` (exit `0`) at all opt levels.
- **Actual (`dev@84a05d05`)**:
  - `luna check`: **exit `0`**
  - `-O0` native run: **exit `1`** (`r.read()` reads clobbered stack memory!)
  - `-O2` native run: **exit `0`** (inlining masks the stack UAF!)

### Repro 2: Intra-Function Loop Slot Aliasing Corruption (Both `-O0` and `-O2`)

File: [`tmp/formals/deep-audit/round-84a05d05/confirm_w1/dyn_owned_loop_aliasing2.fl`](../tmp/formals/deep-audit/round-84a05d05/confirm_w1/dyn_owned_loop_aliasing2.fl)

```flurry
trait Reader {
    fn read(*self) -> i64;
}

struct Boxed { val: i64 }

impl Reader for Boxed {
    fn read(*self) -> i64 = self.val.*;
}

pub fn main() -> i32 {
    let g1 = Boxed { val: 10i64 };
    let g2 = Boxed { val: 20i64 };
    var d1: dyn Reader = g1.dyn(Reader);
    var d2: dyn Reader = g2.dyn(Reader);
    var i: i32 = 0i32;
    while i < 2i32 {
        let tmp = Boxed { val: 100i64 + i.as(i64) };
        let d = tmp.dyn(Reader);
        if i == 0i32 { d1 = d; } else { d2 = d; }
        i = i + 1i32;
    }
    let r1 = d1.read();
    let r2 = d2.read();
    if r1 == 100i64 and r2 == 101i64 { 0i32 } else { r1.as(i32) }
}
```

- **Expected**: Either rejected at compile time (local `dyn_box` cannot outlive loop iteration) or `r1 == 100, r2 == 101` (exit `0`).
- **Actual (`dev@84a05d05`)**:
  - `luna check`: **exit `0`**
  - `-O0` native run: **exit `101`** (`d1` was silently overwritten by iteration 1!)
  - `-O2` native run: **exit `101`** (same corruption at `-O2`!)

### Repro 3: Silent `Drop` Leak and `Linear` Bypass via `x.dyn(Trait)`

Files:
- [`tmp/formals/deep-audit/round-84a05d05/dyn2/dyn_owned_scope_drop.fl`](../tmp/formals/deep-audit/round-84a05d05/dyn2/dyn_owned_scope_drop.fl)
- [`tmp/formals/deep-audit/round-84a05d05/confirm_w1/dyn_owned_linear_leak.fl`](../tmp/formals/deep-audit/round-84a05d05/confirm_w1/dyn_owned_linear_leak.fl)

```flurry
struct MustClose { id: i32 }
impl Linear for MustClose {}

trait Ping { fn id(*self) -> i32; }
impl Ping for MustClose { fn id(*self) -> i32 = self.id.*; }

fn swallow_dyn(p: dyn Ping) -> i32 { p.id() }

pub fn main() -> i32 {
    let m = MustClose { id: 7i32 };
    swallow_dyn(m.dyn(Ping))
}
```

- **Expected**:
  - `dyn_owned_linear_leak.fl`: MUST be rejected at compile time (`E7409` / linear resource cannot be erased into non-linear `dyn Ping` without consuming it).
  - `dyn_owned_scope_drop.fl`: `Tracked.drop()` MUST run once (`ctr.drops == 1`) or by-value `t.dyn(Ping)` without owning storage must be rejected.
- **Actual (`dev@84a05d05`)**:
  - `dyn_owned_linear_leak.fl`: `luna check` **exit `0`**; `-O0` and `-O2` both exit `7` with the `Linear` resource silently dropped/leaked!
  - `dyn_owned_scope_drop.fl`: `luna check` **exit `0`**; `-O0` and `-O2` both exit **`0`** (`ctr.drops == 0` — destructor NEVER ran!).

---

## Root Cause Analysis & Recommended Fix

1. **Reachability (`compiler/fcu_verify/src/memory_effects.rs:5004-5006`)**:
   - When `ExprView::DynCast` has `by_pointer == false`, the lowered `dyn_box` `alloca` has stack-frame lifetime tied to the enclosing lexical block/loop iteration, NOT unlimited lifetime. Furthermore, `memory_effects.rs:5004` does not even walk `env_arguments`!
   - Either:
     - Reject by-value `x.dyn(Trait)` (requiring explicit pointer `x.ref.dyn(Trait)` per DR-0007 Option A where borrowed `dyn` is `*dyn Trait` and owned `dyn` is held in an explicit allocator-backed container), OR
     - If temporary stack-backed `x.dyn(Trait)` is retained for non-escaping local use, attach a synthetic block/iteration-scoped local dependency root in `memory_effects.rs` (preventing both function return escape AND loop-iteration escape into outer `var`s), walk `env_arguments` in `memory_effects.rs`, AND forbid moving `Linear` / `Drop` values into non-owning `dyn Trait` (or schedule `DropTraitObject` exclusively for owning trait objects while rejecting `Linear` erasure into non-`Linear` traits).
2. **Affine & Linear cleanup (`compiler/fcu_verify/src/affine_cleanup.rs:2140-2154`)**:
   - Reject coercing a `Linear` concrete type `T` into `dyn Trait` by value (`by_pointer == false`) unless `Trait` itself carries linear consumption semantics.
   - Ensure owned `dyn Trait` values cannot silently suppress `Drop` of the moved concrete value (`t.dyn(Ping)` currently moves `t` without transferring drop responsibility to `DropTraitObject`).
