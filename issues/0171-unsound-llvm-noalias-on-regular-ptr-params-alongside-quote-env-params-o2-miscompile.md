# Issue 0171: `finalize_param_contracts` Certifies Unsound LLVM `ptr noalias` on Regular Pointer Parameters Alongside `quote` Runtime-Dependent `env_params` — Live `-O2` Stale-Load & Dead-Store Miscompilation

- **Severity**: **Sev-0** (100%-Safe Silent `-O0` vs `-O2` Miscompilation: Stale Load Folding & Dead-Store Elimination via Unsound LLVM `noalias`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` on `sound/fixes@24b55826` (`luna-s1-wave13`, `--sysroot library-s1-wave13`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs`:
    - `finalize_param_contracts` (`lines 10528-10586`) — collects `ptr_params` ONLY across `(0..param_count)`, completely excluding `quote` runtime-dependent `env_params` (`param_count..param_count + env_count`, such as `quote .env_q: lift *i32` or `quote .allocator: lift *A`) AND non-direct-pointer parameters carrying views/pointers!
    - Meanwhile, reads/writes through `env_params` stay in `MemoryEffect::ArgMemReadWrite` (so `no_global_alias == true`), causing `separated_from_all_others && no_global_alias` (`line 10575`) to attach `PointerParamAttrs::NOALIAS` (`ptr noalias`) to regular pointer parameter `%0` even when `env_q` (`%1 = ptr nonnull`) legally aliases `%0`!

---

## 1. Authoritative Specification Citations

1. LLVM Language Reference (`noalias` parameter attribute):
   - Marking a pointer parameter `noalias` promises that no memory object modified through that parameter (or modified via any other pointer if read through that parameter) is accessed via any pointer not *based on* that parameter during the function call. Violating `noalias` is immediate LLVM IR UB.
2. Flurry Runtime-Dependent `quote` Parameters (`docs/type/runtime-dependent-types.md`, `AGENTS.md` §5):
   - A `quote .env_q: lift *T` environment parameter is a normal safe pointer argument passed alongside regular parameters (`p: *T` or `*self`). Unless an explicit `requires separated(p, env_q)` precondition is proven, `p` and `env_q` are legally permitted to alias the exact same variable/object (`x.ref`).
   - Note that this affects **every** runtime-dependent allocator container method (`Box`, `Vec`, `String`, `HashMap`, etc.) taking `(*self, ..., quote .allocator: lift *A)` as well as any user function taking `(p: *T, quote .env: lift *U)`!

---

## 2. Minimal Self-Contained Repros (100% Safe — Zero `unsafe`)

### Repro A: 4-line function — Live `-O2` Stale-Load Folding (`O0=42 | O2=20`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w45/w45_5e_noalias_two_envs_o2.fl`:
```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static G: AtomicU64 = static_atomic_u64(0u64);
const DEF_VAL: i32 = 0;

fn env_aliases_param(p: *i32) -> i32
where
    quote .env_q: lift *i32 = DEF_VAL.ref,
{
    let a: i32 = p.*;
    env_q.* = a + 32;
    let b: i32 = p.*;
    a + b
}

fn main() -> i32 {
    var x: i32 = 10;
    var y: i32 = 999;
    let flag: bool = G.load(AtomicOrdering.seq_cst) == 0u64;
    let p: *i32 = if flag { x.ref } else { y.ref };
    let q: *i32 = if flag { x.ref } else { y.ref };
    let r: i32 = env_aliases_param(p, .env_q = q);
    if r == 52 {
        return 42;
    }
    r
}
```

### Repro B: Both Stale-Load Folding AND Dead-Store Elimination (`O0=42 | O2=30`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w45/w45_5b_noalias_env_live.fl`:
```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static G: AtomicU64 = static_atomic_u64(0u64);
const DEF_VAL: i32 = 0;

fn read_write_env(p: *i32, n: i32) -> i32
where
    quote .env_q: lift *i32 = DEF_VAL.ref,
{
    var acc: i32 = 0;
    var i: i32 = 0;
    while i < n {
        let before: i32 = p.*;
        env_q.* = before + 32;
        let after: i32 = p.*;
        acc = acc + before + after;
        i = i + 1;
    }
    acc
}

fn dse_env(p: *i32, n: i32) -> i32
where
    quote .env_q: lift *i32 = DEF_VAL.ref,
{
    var acc: i32 = 0;
    var i: i32 = 0;
    while i < n {
        p.* = 42;
        acc = acc + env_q.*;
        p.* = 7;
        i = i + 1;
    }
    acc
}

fn main() -> i32 {
    var x: i32 = 10;
    let n: i32 = (G.load(AtomicOrdering.seq_cst) + 1u64).as(i32);
    var dummy: i32 = 999;
    let p_ptr: *i32 = if n == 1 { x.ref } else { dummy.ref };
    let q_ptr: *i32 = if n == 1 { x.ref } else { dummy.ref };
    let r1: i32 = read_write_env(p_ptr, n, .env_q = q_ptr);
    x = 10;
    let r2: i32 = dse_env(p_ptr, n, .env_q = q_ptr);
    if r1 == 52 and r2 == 42 {
        return 42;
    }
    r1 + r2
}
```

---

## 3. Observed vs Expected Output & Generated LLVM IR

Commands run against `tmp/formals/deep-audit/luna-current` (`sound/fixes@24b55826`) with `--sysroot tmp/formals/deep-audit/library-s1-wave13`:

| Repro | Expected | Actual `-O0` | Actual `-O2` |
|---|---|---|---|
| `w45_5e_noalias_two_envs_o2.fl` | `42` (`r==52`) | `42` | **`20`** (`10 + 10`, second load deleted!) |
| `w45_5b_noalias_env_live.fl` | `42` (`r1==52, r2==42`) | `42` | **`30`** (`r1=20` stale load + `r2=10` DSE deleted `p.* = 42`!) |

Emitted pre-opt LLVM IR (`w45_5e_noalias_two_envs_o2.fl`, `--opt-level 0`):
```llvm
define fastcc i32 @_FL3FP26_w45_5e_noalias_two_envs_o2N17_env_aliases_paramG1_eH...(
    ptr noalias readonly captures(none) %0,
    ptr nonnull %1
) #0
```
Emitted post-opt LLVM IR (`w45_5_noalias_env_o2.fl`, `--opt-level 2`):
```llvm
define fastcc range(i32 0, -1) i32 @read_write_env(
    ptr noalias readonly captures(none) %0,
    ptr nonnull writeonly captures(none) initializes((0, 4)) %1
) local_unnamed_addr #0 {
entry:
  %ptr_load = load i32, ptr %0, align 4
  store i32 42, ptr %1, align 4
  %ibin = shl i32 %ptr_load, 1   ; <-- second load `p.*` completely eliminated!
  ret i32 %ibin
}
```

---

## 4. Formal Z3 Proof

Script: `tmp/formals/deep-audit/round-84a05d05/w45/verify_w45_soundness.py`:
- **`[PASS 1 - 0171 Unsound noalias on env_params SAT]`**: `p_addr == env_q_addr, a = 10` yields `O0 = 52 != O2 = 20`.
- **`[PASS 2 - 0171 Unsound noalias DSE SAT]`**: `p_addr == env_q_addr, M[p] = 10` yields `O0 = 42 != O2_DSE = 10`.
- **`[PASS 3 - 0171 Fix (separate from env_params) UNSAT]`**: Requiring `p` to be separated from `env_q` (`p_addr != env_q_addr`) makes `-O0` vs `-O2` divergence `UNSAT`.

---

## 5. Root Cause Analysis

In `compiler/fcu_verify/src/memory_effects.rs:10528-10578`:
```rust
let param_count = (self.body.header.param_count as usize).min(self.body.locals.len());
let ptr_params: Vec<u16> = (0..param_count)
    .filter(|&i| type_is_pointer(self.pt.fcu, self.body.locals[i].ty.core))
    .map(|i| i as u16)
    .collect();
```
1. `finalize_param_contracts` only scans regular parameters `0..param_count` and completely ignores `env_params` (`param_count..(param_count + env_count)`), even though `verify_memory_effects` right below it (`lines 10820-10829`) explicitly recognizes `env_params` as direct pointer arguments (`TermData::Lift(inner)` where `type_is_pointer(inner)`).
2. Because reads/writes through `env_params` keep `self.output.memory_effect == MemoryEffect::ArgMemReadWrite`, `no_global_alias` is `true`, and `separated_from_all_others` checks only `ptr_params` (which omits all `env_params`), unconditionally certifying `PointerParamAttrs::NOALIAS` on `%0`.
3. Even if a function has two regular params `p, q` with `requires separated(p, q)` AND an unseparated `env_param`, both `p` and `q` still receive unsound `noalias` against `env_param`.

---

## 6. Recommended Fix

1. In `finalize_param_contracts` (`compiler/fcu_verify/src/memory_effects.rs:10528-10578`):
   - Collect all pointer-bearing parameters across **BOTH** regular parameters `0..param_count` **AND** `quote` `env_params` `param_count..(param_count + env_count)` (unwrapping `TermData::Lift(inner)` and checking both direct pointers and pointer/view-carrying aggregates!).
   - Also check whether any other regular parameter or `env_param` is a non-pointer aggregate that may transitively contain a pointer/view (`Slice`, `str`, `Holder { q: *T }`, `?*T`, `%c fn`, `dyn Trait`, opaque generic `T`); if any unseparated pointer/view-bearing parameter or `env_param` exists, **do NOT certify `PointerParamAttrs::NOALIAS`** on `param i` unless `separated(i, other)` is explicitly proven!
   - Also ensure `self.output.has_dynamic_call` / `self.output.has_effect_request` (any indirect call or effect handler that could access an aliasing pointer) clears `NOALIAS` too.
2. Add regression tests covering both stale-load (`env_aliases_param`) and DSE (`dse_env`) with `-O0` vs `-O2` execution and LLVM IR inspection confirming `noalias` is omitted on `%0`.
