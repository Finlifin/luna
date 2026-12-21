# Issue 0152: Borrowed `x.ref.dyn(Trait)` Allows By-Value `self` Method Dispatch — 100% Safe Double/Triple-Drop, `Box` Double-Free/UAF (`O0/O2=92`), and `Linear` Double-Consumption (`O0/O2=84`)

- **Severity**: **Sev-0** (100% safe double-free, heap use-after-free, triple-drop of a single object, and double-consumption of `Linear` resources)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` (reproduced on `sound/fixes@90d3e8f2` / `luna-s1-w7`, `--sysroot library-s1-w7`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:16824-16875` (`ExprView::DynCall` blindly emits `by_value_receiver = !p0_is_ptr` without checking whether the `dyn Trait` receiver owns its concrete value vs borrows a pointer `x.ref.dyn(Trait)`)
  - `compiler/fcu_verify/src/affine_cleanup.rs` (moving `d` in `d.consume()` only marks `d` as moved, leaving the underlying borrowed local `x` completely live and unmoved)
  - `compiler/fcu_iir/src/lower.rs:5552-5599` (vtable dispatch for `by_value_receiver = true` bitwise-loads `Self` from the borrowed data pointer and runs by-value `consume(self)` + `Drop`)

---

## Authoritative Semantics

- **`docs/traits/dynamic-interfaces.md:19, 41`**:
  - "`dyn` 本身不意味着值已经转移，也不意味着指向对象自动获得更长生命。"
  - "封装已有指针时，动态视图保留对目标的依赖，不接管外部对象的清理责任。按值封装则按主体实际的移动、复制和清理契约交付。不能用同一种‘胖指针复制’解释所有 dyn 值。"
- **`docs/resource-management/index.md`**:
  - An affine (`Once`) or `Linear` object must never be moved/consumed/dropped more than once in safe code. Calling a by-value `fn consume(self)` method through a **borrowed** `x.ref.dyn(Trait)` fat pointer (without moving `x` or requiring `Self :- Copy`) violates both affine ownership and `Linear` exact-once semantics.

---

## Minimal Self-Contained Repros

### Repro A: 100% Safe `Linear` Resource Double-Consumption (`check=0`, `O0=84 | O2=84`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w34b/dyn6_dyn_linear_consume_twice.fl`:

```flurry
trait Runner {
    fn run(self) -> i32;
}

struct LinearTok {
    v: i32,
}
impl Linear for LinearTok {}

impl Runner for LinearTok {
    fn run(self) -> i32 {
        let LinearTok { v } = self;
        v
    }
}

fn main() -> i32 {
    var t = LinearTok { v: 42 };
    let d: dyn Runner = t.ref.dyn(Runner);
    let r = d.run();              -- 1st consumption of `t` via by-value `self`!
    let LinearTok { v } = t;      -- 2nd consumption of the SAME `LinearTok`!
    r + v                         -- Returns 84!
}
```

### Repro B: 100% Safe `Box<i32>` Heap Use-After-Free + Double-Drop / Double-Free (`check=0`, `O0=92 | O2=92`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w34b/dyn2b_byval_self_double_drop_and_uaf.fl`:

```flurry
use std.mem.Box;
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

trait Consumer {
    fn consume(self) -> i32;
}

struct Tracked {
    b: Box<i32>,
}

impl Drop for Tracked {
    fn drop(*self) {
        let _ = DROPS.fetch_add(1u64, AtomicOrdering.seq_cst);
    }
}

impl Consumer for Tracked {
    fn consume(self) -> i32 {
        self.b.as_ptr().*
    }
}

fn run_once() -> i32 {
    var t = Tracked { b: Box<i32>.new(10) };
    let d: dyn Consumer = t.ref.dyn(Consumer);
    -- 1st drop & free of `t` (and `t.b`!) via by-value `self`:
    let r = d.consume();
    let sp1 = Box<i32>.new(88);
    let sp2 = Box<i32>.new(88);
    let sp3 = Box<i32>.new(88);
    -- Safe read of already-freed `t.b`!
    let uaf_val = t.b.as_ptr().*;
    let _ = sp1.as_ptr().* + sp2.as_ptr().* + sp3.as_ptr().* + r;
    -- On return: `t` is dropped & `t.b` is freed a SECOND time!
    uaf_val
}

fn main() -> i32 {
    let uaf = run_once();
    let d = DROPS.load(AtomicOrdering.seq_cst).as(i32);
    if d >= 2 { 90 + d } else { uaf }
}
```

### Repro C: Single Object Dropped 3 Times via Two Borrowed `dyn` Views (`check=0`, `O0=3 | O2=3`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w34b/dyn2c_byval_self_drop_count_only.fl`:

```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

trait Consumer { fn consume(self) -> i32; }
struct NoHeapDrop { tag: i32 }
impl Drop for NoHeapDrop {
    fn drop(*self) { let _ = DROPS.fetch_add(1u64, AtomicOrdering.seq_cst); }
}
impl Consumer for NoHeapDrop {
    fn consume(self) -> i32 { self.tag }
}

fn work() -> i32 {
    var x = NoHeapDrop { tag: 10 };
    let d1: dyn Consumer = x.ref.dyn(Consumer);
    let d2: dyn Consumer = x.ref.dyn(Consumer);
    let _ = d1.consume();
    let _ = d2.consume();
    0
}

fn main() -> i32 {
    let _ = work();
    DROPS.load(AtomicOrdering.seq_cst).as(i32) -- Returns 3!
}
```

---

## Expected vs Actual Output

### Expected
- Calling a by-value `self` method (`fn run(self)` / `fn consume(self)`) through a borrowed pointer-backed `dyn Trait` (`x.ref.dyn(Trait)`) MUST be rejected at compile time (unless the trait/type is `Copy` or the `dyn Trait` actually owns its payload by value and moves `x` at `DynCast`).

### Actual (on `luna-s1-w7` / `sound/fixes@90d3e8f2`)
```text
dyn6_dyn_linear_consume_twice.fl:         check=0 | O0=84 | O2=84  (Linear consumed TWICE!)
dyn2b_byval_self_double_drop_and_uaf.fl:  check=0 | O0=92 | O2=92  (DROPS==2 + Box UAF/double-free!)
dyn2c_byval_self_drop_count_only.fl:      check=0 | O0=3  | O2=3   (Single object dropped 3 TIMES!)
```

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w34b/verify_w34b_soundness.py`:
- **SAT (unsound)**: `dyn_is_borrowed = True`, `method_by_value_self = True`, `call_allowed = True`, `owner_still_live = True` => `drops_count = 2 >= 2`.
- **UNSAT (soundness restored)**: forbidding by-value `self` `DynCall` on borrowed `dyn Trait` makes `drops_count >= 2` unsatisfiable.

---

## Root Cause Analysis

1. `x.ref.dyn(Trait)` creates a **borrowed** `dyn Trait` fat pointer (`by_pointer = true`) whose data pointer aliases stack local `x` without moving `x` (`docs/traits/dynamic-interfaces.md:41`).
2. However, the type `dyn Trait` does not distinguish borrowed vs owned `dyn Trait`, AND `compiler/fcu_elab/src/exprs.rs:16824-16875` allows **any** trait method with by-value `self` (`!p0_is_ptr == true`) to be invoked via `BodyIr::DynCall { by_value_receiver: true, .. }` on **any** `dyn Trait` value!
3. At runtime (`fcu_iir/src/lower.rs:5552` + LLVM vtable thunk), `by_value_receiver = true` loads the concrete `Self` value directly out of the borrowed data pointer and transfers it by value to the concrete method, which consumes and drops it — while the caller's original local `x` remains alive, accessible, and scheduled for `ScopeExitDrop` (or a second `d2 = x.ref.dyn(Trait); d2.consume()`!).

---

## Recommended Fix

1. **Enforce object-safety / receiver-ownership soundness on `dyn Trait` (`compiler/fcu_elab/src/exprs.rs:16824-16875` and `DynCast`)**:
   - Reject calling a by-value `self` trait method (`fn m(self, ...)`) on a pointer-borrowed `dyn Trait` (or on bare `dyn Trait` in general unless the trait guarantees `Self :- Copy` or Flurry distinguishes owned `dyn Trait` from borrowed `dyn Trait` views as specified in `docs/traits/dynamic-interfaces.md:41`!).
   - Specifically:
     - Since `x.ref.dyn(Trait)` produces bare `dyn Trait` (a borrowed view of `x` that does not own `x`), a bare `dyn Trait` value can ONLY safely dispatch `*self` methods (or by-value `self` methods ONLY if `Trait` has a `Copy` supertrait / `Self :- Copy` requirement guaranteeing bitwise duplication without double-drop or `Linear` violation).
     - Alternatively, if owned by-value `dyn Trait` is supported separately, its type/provenance MUST be distinct from pointer-borrowed `dyn Trait`, `x.dyn(Trait)` must move `x`, and `dyn Trait` drop glue must own the concrete value's single drop.
2. **Regression tests**:
   - Negative tests rejecting `dyn6_dyn_linear_consume_twice.fl`, `dyn2b_byval_self_double_drop_and_uaf.fl`, and `dyn2c_byval_self_drop_count_only.fl` at compile time.
   - Positive tests ensuring `*self` methods on `x.ref.dyn(Trait)` and `Self`-returning `*self` methods (`Duplicate.duplicate(*self) -> Self`) continue to work cleanly.
