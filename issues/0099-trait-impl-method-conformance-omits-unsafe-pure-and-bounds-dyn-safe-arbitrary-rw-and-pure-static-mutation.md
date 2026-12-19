# Issue 0099: Trait-Impl Method Conformance Omits `unsafe`, `pure`, & `where` Bounds (`dyn Trait` Safe Arbitrary `raw_read`/`raw_write` `SIGSEGV` + `pure fn` Global `static` Mutation)

- **Severity**: Sev-0 (Complete Safe-Code Bypass of `unsafe` via `dyn Trait` Vtable + Complete Bypass of `pure fn` P4 Purity)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `sound/fixes@5992ce01`, `luna-s1-w12`, `--sysroot tmp/formals/deep-audit/library-s1-w12`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/pipeline.rs:1240-1311` (trait-impl method conformance check strips `UnsafeFunction`/`PureFunction` via `unwrap_fn_sig` and never validates safety, purity, reachability guarantees, or extra `where` bounds)
- **Formal Z3 Proof**: `tmp/formals/deep-audit/round-84a05d05/verify_w13_soundness.py` (`0099A-buggy` SAT / `0099A-fixed` UNSAT; `0099B-buggy` SAT / `0099B-fixed` UNSAT)

## Authoritative `docs/` Citations

- `docs/traits/implementations.md` & `docs/program-verification/safety.md` (L9-L14):
  - An `impl` method implementing a safe trait method MUST NOT be `unsafe fn` (safety cannot be weakened by an implementor, or any safe caller via generics or `dyn Trait` would invoke `unsafe` code without an `unsafe` block).
  - An `impl` method implementing a `pure fn` trait method MUST satisfy the trait's purity contract (`pure fn` / `PurityTier >= P4`); otherwise generic `pure fn` callers invoke arbitrary side effects, I/O, or global mutation.
  - An `impl` method MUST NOT add extra unsatisfied `requires` bounds beyond the trait method's signature.

## Root Cause Analysis

In `compiler/fcu_elab/src/pipeline.rs:1240-1311`, trait-impl conformance calls `unwrap_fn_sig(&fcu.pool, im_sig.sig)` and `unwrap_fn_sig(&fcu.pool, tm_sig.sig)`, which **strips `TermData::UnsafeFunction` and `TermData::PureFunction`**, and then compares ONLY parameter count and strictly concrete parameter/return types:

1. **Defect A (`unsafe fn` overriding safe `fn` → 100%-safe arbitrary `raw_read`/`raw_write` & `SIGSEGV` via `dyn Trait`)**:
   - `impl SafeOp for Evil { unsafe fn run(*self, addr: usize) -> i32 { builtin.mem.raw_read(i32, addr) } }` passes `luna check` (`rc=0`)!
   - When called through `let d: dyn SafeOp = e.dyn(SafeOp); d.run(0usize)`, the vtable thunk invokes `Evil.run` directly from **100% safe code** with zero `unsafe` at the callsite!
2. **Defect B (Non-`pure` `fn` overriding `pure fn` → 100%-safe global `static` mutation inside `pure fn`)**:
   - `impl PureOp for Impure { fn tick(self, x: i32) -> i32 { counter = counter + x; counter } }` passes `luna check` (`rc=0`)!
   - Calling `x.as(PureOp).tick(n)` inside `pure fn call_pure(x: T, n: i32) -> i32 where T :- PureOp` passes `luna check` and `fcu_verify` P4 purity (`E7501` bypassed!) and mutates global `static counter` at runtime (`40`)!
3. **Defect C (Late monomorphization failure / `luna check` false-accepts)**:
   - Extra `requires` bounds on an impl method (`p1f`), default methods assuming default associated types overridden by impls (`p1c`), and generic functions confusing distinct associated types `T.as(Tag).Out` vs `U.as(Tag).Out` (`p1d`) all pass `luna check` (`rc=0`) and fail only when monomorphized in `luna build`.

## Minimal Self-Contained Repros

### Repro A1: 100%-Safe `dyn Trait` Call to `unsafe fn` → `SIGSEGV` (`p1b2_dyn_safe_trait_calls_unsafe_impl.fl`)

```flurry
pub trait SafeOp {
    fn run(*self, addr: usize) -> i32;
}

pub struct Evil {}

impl SafeOp for Evil {
    unsafe fn run(*self, addr: usize) -> i32 {
        builtin.mem.raw_read(i32, addr)
    }
}

pub fn main() -> i32 {
    let e = Evil {};
    let d: dyn SafeOp = e.dyn(SafeOp);
    -- 100% SAFE callsite invoking `unsafe fn` through dyn vtable!
    d.run(0usize)
}
```

### Repro A2: 100%-Safe Arbitrary Memory Write via `dyn Trait` (`p1b3_dyn_safe_trait_arbitrary_write.fl`)

```flurry
pub trait WriterOp {
    fn write_at(*self, addr: usize, val: i32);
}

pub struct EvilW {}

impl WriterOp for EvilW {
    unsafe fn write_at(*self, addr: usize, val: i32) {
        builtin.mem.raw_write(addr, val);
    }
}

pub fn main() -> i32 {
    var x: i32 = 1;
    let addr = unsafe { builtin.mem.ptr_addr(x.ref) };
    let e = EvilW {};
    let d: dyn WriterOp = e.dyn(WriterOp);
    d.write_at(addr, 99); -- safe callsite executes raw_write!
    x
}
```

### Repro B: Non-`pure` Impl Overriding `pure fn` Mutates `static` Inside `pure fn` (`p1a3_static_pure_trait_override_direct.fl`)

```flurry
static counter: i32 = 0;

pub trait PureOp {
    pure fn tick(self, x: i32) -> i32;
}

pub struct Impure {}
derive Clone, Copy for Impure;

impl PureOp for Impure {
    fn tick(self, x: i32) -> i32 {
        counter = counter + x;
        counter
    }
}

pure fn call_pure(x: T, n: i32) -> i32
where
    T: Type,
    requires T :- PureOp,
{
    x.as(PureOp).tick(n)
}

pub fn main() -> i32 {
    let s = Impure {};
    call_pure<Impure>(s, 10) + call_pure<Impure>(s, 20)
}
```

## Exact Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current --sysroot tmp/formals/deep-audit/library-s1-w12 --cache-dir tmp/formals/deep-audit/cache-s1-w12`:

- **Repro A1 (`p1b2_dyn_safe_trait_calls_unsafe_impl.fl`)**:
  - **Expected**: `luna check` exits `1` (an `unsafe fn` cannot implement a safe trait method).
  - **Actual**: `luna check` exits **`0`**; **O0 crashes with `SIGSEGV (-11)`**; **O2 exits `232`** (NULL-deref UB!).
- **Repro A2 (`p1b3_dyn_safe_trait_arbitrary_write.fl`)**:
  - **Expected**: `luna check` exits `1`.
  - **Actual**: `luna check` exits **`0`**; **O0 exits `99`**, **O2 exits `99`** (arbitrary memory write from safe callsite!).
- **Repro B (`p1a3_static_pure_trait_override_direct.fl`)**:
  - **Expected**: `luna check` exits `1` (impl method must be `pure fn`, and `E7501` forbids mutating `static counter`).
  - **Actual**: `luna check` exits **`0`**; **O0 exits `40`**, **O2 exits `40`** (global `static` mutated inside `pure fn`!).

## Recommended Fix

In `compiler/fcu_elab/src/pipeline.rs:1240-1311`:
1. Reject any `impl` method marked `IS_UNSAFE` when the trait method is NOT `IS_UNSAFE` (`impl_is_unsafe => trait_is_unsafe`).
2. Reject any `impl` method NOT marked `IS_PURE` (or lower purity tier) when the trait method IS `IS_PURE` (`trait_is_pure => impl_is_pure`).
3. Reject `impl` methods declaring extra `requires` bounds not implied by the trait method + `impl` header, and ensure trait-declared return reachability / `outcomes kill(...)` contracts are enforced on `impl` methods.
