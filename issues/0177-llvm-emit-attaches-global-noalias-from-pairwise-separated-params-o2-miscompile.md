# Issue 0177: `llvm_emit` attaches global LLVM `noalias` whenever a parameter appears in ANY pairwise `separated(a, b)` entry, silently miscompiling 100%-safe code at `-O2`

- **Severity**: **Sev-0** (100%-safe silent `-O2` miscompilation: stale load forwarding & dead-store elimination; also bypasses Issue `0171` & Issue `0162` guards whenever ANY two other parameters are `separated`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `luna-s1-wave15`, `sound/fixes@3cfbb86c`)
- **Affected Subsystem**: `compiler/fcu_iir/src/llvm_emit.rs:3850-3856` (`attach_certified_param_attrs`)

## Authoritative `docs/` & LLVM LangRef Citations

- `docs/resource-management/reachability.md` & `docs/resource-management/memory-effects.md`: `requires separated(p0, p1)` is a **pairwise** disjointness obligation asserting ONLY that `p0` and `p1` do not alias each other. It makes **no** claim that `p0` is disjoint from an unrelated third parameter `p2`, a `quote` runtime-dependent `env_param`, a pointer carried inside a struct/tuple/closure, or global/static memory.
- LLVM Language Reference (`noalias` parameter attribute): Attaching `noalias` to parameter `%0` asserts that memory accessed through `%0` is **not accessed through ANY other pointer not based on `%0`** during the function call (including `%2`, `env_params`, globals, or captured pointers).

## Root Cause Analysis

In `compiler/fcu_verify/src/memory_effects.rs:10575-10593` (`finalize_param_contracts`, fixed in Wave 15 Issue `0171`), the verifier already computes the exact, sound `PointerParamAttrs::NOALIAS` flag for each parameter `i` — requiring:
1. `i` is uncaptured (`!cap`), no dynamic calls, no observed effects, no global aliasing (`!ReadOnly && !Unknown`), **AND**
2. `i` is proven `separated` from **every** other alias-capable parameter (including regular params `0..param_count`, `quote` `env_params`, and pointer/view/closure-carrying aggregates).

**However**, `compiler/fcu_iir/src/llvm_emit.rs:3850-3856` completely bypasses `finalize_param_contracts`:

```rust
let is_separated = unit
    .separated_params
    .iter()
    .any(|&(a, b)| a == i as u16 || b == i as u16);
if is_separated || p.ptr_attrs.contains(PointerParamAttrs::NOALIAS) {
    self.sink.add_param_attr(func, idx, LlvmParamAttr::NoAlias);
}
```

Because `is_separated` is `true` whenever parameter `i` appears in **even a single pair** `(a, b)` in `unit.separated_params`, `llvm_emit.rs` unconditionally attaches LLVM `noalias` to `%0` and `%1` even when:
- there is a third pointer parameter `%2` (`p2`) that legitimately aliases `%0`, OR
- there is a `quote` runtime-dependent `env_param` aliasing `%0` (directly re-opening Issue `0171`!), OR
- `%0` is captured / accesses global memory / calls dynamic closures or effects!

Notice also that `is_separated` doesn't even guard on `type_is_pointer(p.ty)` or `!param_volatile` or `!cap` — literally any `separated(p0, p1)` pair emits global `ptr noalias %0, ptr noalias %1`!

## Formal Z3 Counterexample (`tmp/formals/deep-audit/round-84a05d05/w48/verify_w48_soundness.py`)

With 3 pointer parameters `(a0, a1, a2)` and Flurry contract `separated(p0, p1)` (`a0 != a1`), LLVM `noalias(%0)` requires `a0 != a1 /\ a0 != a2`. Z3 returns **SAT**: `a0 != a1` (Flurry contract 100% satisfied) with `a0 == a2` (LLVM `noalias` violated -> UB at `-O2`).

## Minimal Self-Contained Repro (`tmp/formals/deep-audit/round-84a05d05/w48/w48_2a_partial_separated_noalias_o2.fl`)

100% safe Flurry (zero `unsafe`). Caller 100% satisfies `requires separated(p0, p1)` by passing two distinct local variables `x.ref` and `y.ref`, while passing `x.ref` as the unconstrained third parameter `p2`:

```flurry
^attrs.compilation.inline_never
fn read_write_partial_sep(p0: *i32, p1: *i32, p2: *i32) -> i32
where
    requires separated(p0, p1),
{
    let before = p0.*;
    p1.* = 1;
    p2.* = 42;
    let after = p0.*;
    if before == 10 { after } else { 0 }
}

^attrs.compilation.inline_never
fn write_then_read_alias(p0: *i32, p1: *i32, p2: *i32) -> i32
where
    requires separated(p0, p1),
{
    p1.* = 1;
    p0.* = 42;
    p2.*
}

pub fn main() -> i32 {
    var x: i32 = 10;
    var y: i32 = 20;
    let r1 = read_write_partial_sep(x.ref, y.ref, x.ref);
    var x2: i32 = 10;
    var y2: i32 = 20;
    let r2 = write_then_read_alias(x2.ref, y2.ref, x2.ref);
    if r1 == 42 and r2 == 42 { 42 } else { r1 }
}
```

## Exact Expected vs Actual Output

Tested on `luna-s1-wave15` (`sound/fixes@3cfbb86c`, `--sysroot library-s1-wave15`):
- **Emitted LLVM IR (`luna dump --emit llvm`)**:
  ```llvm
  define fastcc i32 @read_write_partial_sep(ptr noalias readonly captures(none) %0, ptr noalias writeonly captures(none) %1, ptr writeonly captures(none) %2) #0
  define fastcc i32 @write_then_read_alias(ptr noalias writeonly captures(none) %0, ptr noalias writeonly captures(none) %1, ptr readonly captures(none) %2) #0
  ```
  Both functions unsoundly emit `ptr noalias %0` despite `%2` NOT being separated from `%0`!
- **Differential Execution**:
  - **Expected**: `O0=42 | O2=42`
  - **Actual**: **`O0=42 | O2=10`** (LLVM `-O2` forwards stale `before == 10` across `p2.* = 42` in `read_write_partial_sep`, and ignores `p0.* = 42` before `p2.*` in `write_then_read_alias`!)

## Recommended Fix

In `compiler/fcu_iir/src/llvm_emit.rs:3850-3856`:
1. **Delete** the unsound `is_separated` shortcut and emit `LlvmParamAttr::NoAlias` **exclusively** when `p.ptr_attrs.contains(PointerParamAttrs::NOALIAS)` (which `fcu_verify/src/memory_effects.rs::finalize_param_contracts` already certifies only when parameter `i` is proven separated from EVERY other alias-capable regular/`env`/aggregate param, uncaptured, with no global/dynamic/effect aliasing — and also ensure `!param_volatile` gates `NoAlias` if needed):
   ```rust
   if !param_volatile && p.ptr_attrs.contains(PointerParamAttrs::NOALIAS) {
       self.sink.add_param_attr(func, idx, LlvmParamAttr::NoAlias);
   }
   ```
2. If pairwise `separated(a, b)` optimization is ever desired for subsets of parameters in the future, it must be lowered via scoped LLVM `!alias.scope` / `!noalias` metadata on loads/stores rather than the function-wide `noalias` parameter attribute.
3. Add `-O0` vs `-O2` + IR regression tests covering 3-param `(p0, p1, p2)` with `requires separated(p0, p1)` (ensuring `%0` does NOT get `noalias`), 2-param `(p0, p1)` with `requires separated(p0, p1)` + `quote env_q: lift *i32` (ensuring `%0` does NOT get `noalias`), AND positive control 2-param `(p0, p1)` with `requires separated(p0, p1)` and no other alias-capable params/globals (ensuring `%0` and `%1` DO still get `noalias` via `PointerParamAttrs::NOALIAS`).
