# Issue 0086: Public / Cross-Boundary Mutual Recursion Bypasses SCC Termination & Stack-Bound Verification — Non-Terminating `^attrs.purity.p5` `verified fn` Crashes at O0 (`SIGSEGV`) and Is Deleted at O2 (`rc=42`)

- **Severity**: Critical (Soundness Violation in Formal Termination Verification, P5 Purity, Stack Bounds & O0-vs-O2 Miscompilation)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `sound/fixes@5992ce01` / `luna-s1-w12`, second-order bypass of Issue 0058)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/driver.rs` (`SingleFlightOracle::resolve_callee` `L604–619`, `is_in_cyclic_scc` `L653–655`)
  - `compiler/fcu_verify/src/scc.rs` (`PrivateScc` only discovers same-module `ContractBoundary::Private` cycles)
  - `compiler/fcu_verify/src/flow_behavior.rs` (`L2898–2955`: `in_mutual_scc` & `VerifyFlags::TERMINATES` & `StackBoundKind`)
- **Authoritative Spec Citations**:
  - `docs/resource-management/runtime-purity.md` (`P5` total purity requires proven termination; no unbounded loops or unbounded recursion)
  - `docs/program-verification/safety.md` (`verified fn` termination and `willreturn` optimization soundness)

---

## Summary

While `fcu_verify` properly rejects **private** same-module mutually recursive `^attrs.purity.p5` functions (`verified fn ping` ↔ `verified fn pong` → `[E7501] P5 total purity requires proven termination`) and direct self-recursion (`pub verified fn self_inf` → `[E7501]`), simply marking **both** mutually recursive functions `pub` — or even marking **only ONE** of them `pub` (`pub verified fn entry_pub` ↔ private `verified fn helper_priv`) — **completely bypasses Tarjan SCC cycle detection**!

In `compiler/fcu_verify/src/driver.rs:604–619`:
```rust
let is_same_module_private = meta
    .is_some_and(|m| m.boundary == ContractBoundary::Private && m.module == caller_module);
if !is_same_module_private {
    pt.record_dep(Dependee::DeclSig(callee));
    let sig = self.provider.resolve_decl_sig(pt, callee);
    let contract = self.provider.resolve_contract(pt, callee);
    return Ok(CalleeContractView::from_interface_signature(
        pt.fcu, meta, sig, contract,
    ));
}
```
And `SingleFlightOracle::is_in_cyclic_scc(&self)` (`L653`) unconditionally returns `false`.

This creates a classic **unsound circular assume-guarantee cycle**:
1. When verifying `pub entry_pub` (declared `^attrs.purity.p5`), it calls `helper_priv` (which is private, so it calls `ensure_fn_verify(helper_priv)`).
2. When verifying `helper_priv`, it calls `entry_pub` — which is `pub`, so `SingleFlightOracle` does **not** treat it as a cycle and blindly trusts `entry_pub`'s declared `^attrs.purity.p5` (`TERMINATES = true`, `NO_TRAP_OR_UNWIND = true`)!
3. Both functions are certified **`VerifyFlags::TERMINATES` + `VerifyFlags::NO_TRAP_OR_UNWIND` + `PurityTier::P5`** AND receive a bogus **finite `StackBoundKind::Bounded`** (breaking bounded async stack pool safety!).
4. At `--opt-level 0`, calling `ping(1)` or `entry_pub(1)` overflows the stack (`SIGSEGV`, `-11` / `139`); at `--opt-level 2`, LLVM sees `willreturn nounwind memory(none)` and **silently deletes the entire infinite recursion**, returning `42`!

---

## Minimal Self-Contained Repros

### Repro 1: `pub` ↔ `pub` Mutual Recursion Certified `^attrs.purity.p5` `verified fn`
File: `tmp/formals/deep-audit/round-84a05d05/w9_redteam/r1b_mutual_rec_verified_p5.fl`
```flurry
^attrs.purity.p5
pub verified fn ping(n: i32) -> i32 {
    pong(n)
}

^attrs.purity.p5
pub verified fn pong(n: i32) -> i32 {
    ping(n)
}

pub fn main() -> i32 {
    let _ = ping(1i32);
    42i32
}
```

### Repro 2: `pub` ↔ `private` Mutual Recursion Certified `^attrs.purity.p5` `verified fn`
File: `tmp/formals/deep-audit/round-84a05d05/w9_redteam2/r1b_pub_priv_mutual_rec_p5.fl`
```flurry
^attrs.purity.p5
pub verified fn entry_pub(n: i32) -> i32 {
    helper_priv(n)
}

^attrs.purity.p5
verified fn helper_priv(n: i32) -> i32 {
    entry_pub(n)
}

pub fn main() -> i32 {
    let _ = entry_pub(1i32);
    42i32
}
```

### Formal Z3 Counterexample
Script: `tmp/formals/deep-audit/round-84a05d05/verify_w9_soundness.py`
```text
[Issue 0086: pub mutual recursion circular P5 TERMINATES] sat [ping_is_pub = True,
 ping_calls_pong = True,
 pong_calls_ping = True,
 pong_is_pub = False]
```

---

## Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current` (`luna-s1-w12`, `sound/fixes@5992ce01`) and `--sysroot tmp/formals/deep-audit/library-s1-w12`:

- **Expected**: Both Repro 1 and Repro 2 MUST be rejected with `[E7501] function declared 'P5' purity only achieves 'P4': P5 total purity requires proven termination` (identical to the private mutual recursion case `r1b_private_mutual_rec_p5.fl` which IS rejected with `E7501`), and both functions must receive `StackBoundKind::Unbounded` (never `willreturn`).
- **Actual**:
  - Repro 1 (`r1b_mutual_rec_verified_p5.fl`): `luna check` exits **`0`**; `run --opt-level 0` crashes with **`SIGSEGV` (`-11`)**; `run --opt-level 2` deletes the infinite recursion and exits **`42`**!
  - Repro 2 (`r1b_pub_priv_mutual_rec_p5.fl`): `luna check` exits **`0`**; `run --opt-level 0` crashes with **`SIGSEGV` (`139`)**; `run --opt-level 2` deletes the infinite recursion and exits **`42`**!

---

## Root Cause & Recommended Fix

Interface-boundary isolation (`04-downstream-no-package.md` §2.3) can safely keep callee **memory/contract summaries** opaque across `pub`/cross-module boundaries ONLY IF **call-graph termination/stack-bound acyclicity** is still enforced!

1. **Intra-package / intra-FCU Call-Graph Cycle Check**:
   - Compute Tarjan SCCs over direct calls across **all** in-package functions (regardless of `ContractBoundary::Public` vs `Private`, and across sibling modules within the package — note that cross-package dependencies form a strict DAG, so cycles can ONLY occur within a single package!).
   - Whenever a function belongs to a cyclic SCC (`|SCC| > 1`, or a `pub`↔`priv` cycle), `is_in_cyclic_scc()` and `is_mutual_cyclic_scc()` MUST return `true` (clearing `VerifyFlags::TERMINATES`, denying `PurityTier::P5` unless a sound cross-function well-founded rank is proven, and setting `StackBoundKind::Unbounded`!).
2. **Never trust a callee's declared `^attrs.purity.p5` circularly**:
   - Even while keeping `CalleeContractView::from_interface_signature` for memory effects / contracts on `pub` callees, `TERMINATES` and `StackBoundKind::Bounded` must NEVER be derived from a cyclic call edge within the same package.
