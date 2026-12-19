# Issue 0180: `ExprView::DynCall` Completely Skips `verify_separated` (`E7307`), Enabling 100%-Safe `-O2` `noalias` Miscompilation on Both `(p_i, p_j)` and `(self, p_i)`

- **Severity**: **Sev-0 (Live 100%-Safe `-O2` Miscompilation — Survives Wave 16 `0177` + `0178`!)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `sound/fixes@3cfbb86c`, `luna-s1-wave15`; root cause confirmed present in `tmp/soundness-wt/compiler/fcu_verify/src/memory_effects.rs:4745-4960`)
- **Affected Subsystems**:
  - `compiler/fcu_verify/src/memory_effects.rs:4745-4960` (`ExprView::DynCall` never loads `member`'s `separated_pairs` contract and never calls `self.verify_separated(...)`)

## Authoritative `docs/` Citations

- `docs/resource-management/memory-effects.md:236`:
  > 未证分离默认按可能重叠保守处理，仅在需要分离前提时按需查询 `separated(V1, V2)`。
- `docs/program-verification/design-vision.md:34`:
  > `separated(V1, V2)` | 分离合取 `P(V1) * Q(V2)`，启用 Frame Rule
- `docs/compilation/fcu-architecture/04-downstream-no-package.md:251, 266`:
  > `param_contracts` (including `separated(i, j)` for LLVM `noalias`) are enforced at call sites so callees may soundly emit LLVM `noalias`.

## Minimal Self-Contained Repro (`w49_11g_dyn_sep_self_alias_o2.fl`)

100% safe Flurry (zero `unsafe`). Notice that BOTH `SepOp.run` and `SepOp.touch_self` declare **all-pairs** `separated(...)` across every pointer parameter (`self`, `p0`, `p1`), so their LLVM `noalias` attributes remain **100% legitimately certified even after Wave 16 (`0177` + `0178`)**!

```flurry
trait SepOp {
    ^attrs.compilation.inline_never
    fn run(*self, p0: *i32, p1: *i32) -> i32
        where
            requires separated(self, p0),
            requires separated(self, p1),
            requires separated(p0, p1)
    {
        let before = p0.*;
        p1.* = 42;
        let after = p0.*;
        return after - before;
    }

    ^attrs.compilation.inline_never
    fn touch_self(*self, p0: *i32) -> i32
        where requires separated(self, p0)
    {
        let before = p0.*;
        self.write_val(42);
        let after = p0.*;
        return after - before;
    }

    fn write_val(*self, v: i32);
}

struct Adder {
    v: i32,
}

impl SepOp for Adder {
    ^attrs.compilation.inline_never
    fn write_val(*self, v: i32) {
        self.v.* = v;
    }
}

^attrs.compilation.inline_never
fn test_arg_alias() -> i32 {
    var x: i32 = 10;
    var a = Adder { v: 1 };
    let d: dyn SepOp = a.ref.dyn(SepOp);
    -- Vector 1: p0 and p1 alias the same local `x` (MUST fail with E7307!)
    return d.run(x.ref, x.ref);
}

^attrs.compilation.inline_never
fn test_self_alias() -> i32 {
    var a = Adder { v: 10 };
    let d: dyn SepOp = a.ref.dyn(SepOp);
    -- Vector 2: `self` (receiver `a`) and `p0` (`a.v.ref`) alias the same local `a` (MUST fail with E7307!)
    return d.touch_self(a.v.ref);
}

fn main() -> i32 {
    let r1 = test_arg_alias();
    let r2 = test_self_alias();
    var fails: i32 = 0;
    if r1 != 32 { fails = fails + 1; }
    if r2 != 32 { fails = fails + 2; }
    if fails == 0 { return 42; }
    return fails;
}
```

## Exact Expected vs Actual Output

- **Command**:
  ```bash
  luna check w49_11g_dyn_sep_self_alias_o2.fl --sysroot library
  luna build w49_11g_dyn_sep_self_alias_o2.fl --opt-level 0 -o /tmp/o0 --sysroot library && /tmp/o0
  luna build w49_11g_dyn_sep_self_alias_o2.fl --opt-level 2 -o /tmp/o2 --sysroot library && /tmp/o2
  ```
- **Expected**:
  - `luna check` **REJECTS BOTH** `d.run(x.ref, x.ref)` (Vector 1: `p0` vs `p1` alias local `x`) and `d.touch_self(a.v.ref)` (Vector 2: `self` vs `p0` alias local `a`) with **`[E7307]`** (just as direct/generic `t.run(x.ref, x.ref)` already emits `E7307`).
- **Actual**:
  - `luna check`: **EXIT 0 (0 diagnostics!)**
  - LLVM IR:
    ```llvm
    define fastcc i32 @...SepOp.run(ptr noalias captures(none) %0, ptr noalias readonly captures(none) %1, ptr noalias writeonly captures(none) %2) #3
    define fastcc i32 @...SepOp.touch_self(ptr noalias writeonly captures(none) %0, ptr noalias readonly captures(none) %1) #3
    ```
  - Native execution:
    - **`O0 = 42`** (`r1 == 32`, `r2 == 32`)
    - **`O2 = 3`** (`1 + 2`: **BOTH** Vector 1 (`r1 == 0`) AND Vector 2 (`r2 == 0`) silently miscompile at `-O2` because LLVM CSEs `after` to `before` under `noalias`!)

## Z3 Formal Proof

Verified via `tmp/formals/deep-audit/round-84a05d05/w49/verify_w49_soundness.py`:
- `0180 Z3 PROOF: SAT (O0_run=32 vs O2_run=0; O0_touch=32 vs O2_touch=0)`.

## Root Cause Analysis

1. For direct and generic trait calls (`ExprView::Call` / `ExprView::CallSimple`), `eval_call` (`compiler/fcu_verify/src/memory_effects.rs:7703-7725`) loops over `contract.separated_pairs` and enforces every pair via `self.verify_separated(state, la, rb, ...)`, emitting `E7307` whenever two arguments (or `self` and an argument) cannot be proven disjoint.
2. For trait-object calls (`ExprView::DynCall`, `compiler/fcu_verify/src/memory_effects.rs:4745-4960`), the verifier computes `recv_all_deps` and `arg_deps`, resolves `member_meta` and `member_sig`, and handles `param_read`/`param_written`/`param_captured` and invalidation — **but completely omits reading `member`'s `separated_pairs` (from `self.oracle.query_callee_contract(self.pt, member)` / `member_sig`) and NEVER calls `self.verify_separated(...)`!**
3. Meanwhile, the trait method itself (default body or implementing method inheriting the trait's `requires separated(...)` contract) legitimately certifies LLVM `noalias` on its parameters because all pointer parameters are declared mutually separated. Passing aliased pointers through `dyn Trait` (or `%c dyn Trait`) therefore violates LLVM `noalias` in 100%-safe code and triggers live `-O2` miscompilation!

## Recommended Fix

In `compiler/fcu_verify/src/memory_effects.rs` (`ExprView::DynCall`, right after collecting `recv_all_deps` and `arg_deps` around L4783):
1. Query the trait method's contract (`self.oracle.query_callee_contract(self.pt, member)` — and/or fallback to `member_sig`'s declared `separated_pairs` if summary is not yet populated).
2. Assemble the full parameter-indexed slice `full_arg_deps = [recv_all_deps, arg_deps[0], arg_deps[1], ...]` and `full_arg_exprs = [receiver, arg_exprs[0], arg_exprs[1], ...]` (matching slot 0 = `*self`, slot 1 = first explicit arg, etc.).
3. Enforce every `pair` in `separated_pairs` via `self.verify_separated(state, la, rb, expr, ...)` (using the exact same strict default-deny `verify_separated` fixed in Wave 16 `0178`), covering BOTH `(arg_i, arg_j)` AND `(self, arg_j)` aliasing on both `dyn Trait` and `%c dyn Trait`!
4. Also note a secondary hygiene nit at L4853-4858: `if member_is_pure` joins `MemoryEffect::ArgMemRead` even though a `dyn Trait` receiver is a fat `{ ptr, ptr }` struct (not a direct LLVM `ptr` arg); changing that to `MemoryEffect::ReadOnly` aligns with LLVM `argmem` non-transitivity.
