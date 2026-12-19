# Issue 0060: `fcu_iir` `dyn Trait` Vtable Thunk Passes `NULL` Effect Evidence and `exec_ctx` (SIGSEGV on Effectful Trait Methods)

- **Severity**: Critical (Memory Safety — Null Pointer Dereference / `SIGSEGV` in Safe Flurry)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (`dev@84a05d05`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/llvm_emit.rs` (`IirInstView::DynCall` L5931-5984, `vtable_method_thunk_sig` L11736-11803, `emit_vtable_thunk` L11921-12008)
  - `compiler/fcu_iir/src/lower.rs` (`ExprView::DynCall` L4892-4918, `ExprView::DynCast` L4850-4866)
- **Authoritative `docs/` Citations**:
  - [`docs/traits/dynamic-interfaces.md`](../docs/traits/dynamic-interfaces.md#L174) (“生成入口描述和承载方案，保留方法效果与结果依赖摘要”)
  - [`docs/algebraic-effect-and-delimited-continuation/index.md`](../docs/algebraic-effect-and-delimited-continuation/index.md) (Algebraic effects and `^attrs.effects.direct_passing` evidence passing must be faithfully threaded across all call boundaries including indirect/dynamic dispatch)

---

## Summary

Wave 2C's `dyn Trait` / `%c dyn Trait` LLVM vtable lowering (`4dc5aee5`) never includes algebraic-effect evidence pointers or `exec_ctx` in the vtable method thunk ABI or `DynCall` callsite, and instead **hardcodes `const_null(ptr_ty)`** inside `emit_vtable_thunk` (`llvm_emit.rs:11963-11982`):

```rust
// Match any trailing evidence / exec_ctx params on the concrete impl method.
let callee_eff_row = unit
    .callee_effect_rows
    .get(*callee_idx as usize)
    .copied()
    .unwrap_or(TermId::EMPTY_ROW);
let callee_ev_slots = crate::unit::collect_evidence_slots(self.fcu, callee_eff_row);
for ev_slot in &callee_ev_slots {
    for _ in 0..ev_slot.param_count() {
        call_args.push(self.sink.const_null(ptr_ty));
    }
}
if unit
    .callee_takes_exec_ctx
    .get(*callee_idx as usize)
    .copied()
    .unwrap_or(false)
{
    call_args.push(self.sink.const_null(ptr_ty));
}
```

When ANY trait method declares an algebraic effect — whether `^attrs.effects.direct_passing` OR standard resumable OSDCU effects — `luna check` and `luna build` succeed cleanly, and invoking the method through `dyn Trait` immediately dereferences `NULL` inside the concrete method, crashing with **`SIGSEGV` (`rc = -11` / `139`)**!

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: `^attrs.effects.direct_passing` Effectful Trait Method (`SIGSEGV`)

File: [`tmp/formals/deep-audit/round-84a05d05/dyn2/dyn_trait_direct_effect_null_ev.fl`](../tmp/formals/deep-audit/round-84a05d05/dyn2/dyn_trait_direct_effect_null_ev.fl)

```flurry
^attrs.effects.direct_passing
effect get_bias() -> i32;

trait Worker {
    fn work(*self, v: i32) -> #get_bias i32;
}

struct Adder {
    k: i32,
}

impl Worker for Adder {
    fn work(*self, v: i32) -> #get_bias i32 {
        get_bias()# + self.k.* + v
    }
}

fn call_dyn(w: dyn Worker, v: i32) -> #get_bias i32 {
    w.work(v)#
}

pub fn main() -> i32 {
    let a = Adder { k: 10i32 };
    let r = do {
        call_dyn(a.ref.dyn(Worker), 5i32)#
    }# {
        get_bias() => 27i32,
    };
    if r == 42i32 { 0i32 } else { r }
}
```

- **Expected**: Returns `42` → exit code `0` at both `-O0` and `-O2`.
- **Actual (`dev@84a05d05`)**:
  - `luna check`: exit `0`
  - `-O0` native run: **crashes with `SIGSEGV` (`rc = -11` / `139`)**
  - `-O2` native run: exit `0` (only masked when LLVM inlines `call_dyn` and devirtualizes; any non-devirtualized dynamic dispatch crashes with `SIGSEGV` at `-O2` as well).

### Repro 2: Standard Resumable OSDCU Effectful Trait Method (`SIGSEGV`)

File: [`tmp/formals/deep-audit/round-84a05d05/dyn2/dyn_trait_osdc_effect_null_ctx.fl`](../tmp/formals/deep-audit/round-84a05d05/dyn2/dyn_trait_osdc_effect_null_ctx.fl)

```flurry
effect add_bias(x: i32) -> i32;

trait Worker {
    fn work(*self, v: i32) -> #add_bias i32;
}

struct Adder {
    k: i32,
}

impl Worker for Adder {
    fn work(*self, v: i32) -> #add_bias i32 {
        add_bias(self.k.* + v)#
    }
}

fn call_dyn(w: dyn Worker, v: i32) -> #add_bias i32 {
    w.work(v)#
}

pub fn main() -> i32 {
    let a = Adder { k: 10i32 };
    let r = do {
        call_dyn(a.ref.dyn(Worker), 5i32)#
    }# {
        add_bias(x) => resume(x + 27i32),
    };
    if r == 42i32 { 0i32 } else { r }
}
```

- **Expected**: Returns `42` → exit code `0` at both `-O0` and `-O2`.
- **Actual (`dev@84a05d05`)**:
  - `luna check`: exit `0`
  - `-O0` native run: **crashes with `SIGSEGV` (`rc = -11` / `139`)** (null `exec_ctx` dereference inside `add_bias` effect request!)

---

## Root Cause Analysis & Recommended Fix

1. In `compiler/fcu_iir/src/llvm_emit.rs`:
   - `vtable_method_thunk_sig` (L11736-11803) derives the thunk parameter list solely from explicit runtime parameters `params.iter().skip(1)`, omitting the trailing evidence slots (`collect_evidence_slots(fcu, method_eff_row)`) and `exec_ctx` (`method_takes_exec_ctx`) required by the trait method's declared effect row!
   - `IirInstView::DynCall` (L5931-5984) builds `call_args` with only `[data_ptr, env_ptr, args...]`, omitting the caller's active evidence pointers and `ctx.exec_ctx` (and also fails to pass `ctx.exec_ctx` when the trait method declares non-direct effects).
   - `emit_vtable_thunk` (L11963-11982) then papers over the missing thunk parameters by pushing `self.sink.const_null(ptr_ty)` for every evidence slot and `exec_ctx`!
2. **Fix**:
   - Extract the trait method's canonical effect row (with `interface_args` substituted) in `vtable_method_thunk_sig` and append the exact evidence pointer parameters and `exec_ctx` parameter (if needed) to the thunk's LLVM signature.
   - In `IirInstView::DynCall`, look up the active direct-passing evidence pointers from `ctx` and `ctx.exec_ctx` (matching the exact logic used by `CallDirect`) and pass them to the indirect vtable call.
   - In `emit_vtable_thunk`, forward the received evidence and `exec_ctx` parameters from `thunk_fn` into `call_args` instead of `const_null(ptr_ty)`.
   - Note also: `vtable_method_thunk_sig` (L11770-11779) builds `iface_env` from `interface_args` directly without accounting for whether `Bound(0)` in the trait method signature refers to `Self` vs the first trait parameter; verify De Bruijn index alignment for multi-parameter generic traits with aggregate arguments/returns alongside this fix.
