# Issue 0182: `classify_static_read` Falsely Classifies Writable `static` Declarations as `StaticReadKind::Immutable`, Allowing `pure fn` (`P4`) to Observe Mutable Global State

- **Severity**: **Sev-1 (Unsound `pure fn` / P4 Referential Transparency Certification)**
- **Status**: Resolved (DR-0016 `static var` + `T :- Sync` immutable `static` in `f165f6d4`, plus `fcu_verify` 4-way `StaticReadKind` P4 purity & interprocedural `E7305` read-only enforcement in `swarm/fix-verify`)
- **Affected Subsystems**:
  - `compiler/fcu_verify/src/memory_effects.rs:2772-2783`, `10142-10167` (`classify_static_read`), `10189-10194` (`enforce_contract_boundaries`)
  - `compiler/fcu_elab/src/executor.rs:807-813` (`let is_mut = init.is_none() || volatile || is_c_abi;`)
- **Related Design Review**: `tmp/flurry-design-review/DR-0016-static-mutability-sync-and-pure-semantics.md` (for the underlying `static` mutability / `Sync` / concurrency design choice; regardless of how `DR-0016` is decided, `fcu_verify` MUST NOT certify a writable `static` as `StaticReadKind::Immutable` / `P4`!).

## Authoritative `docs/` Citations

- `docs/resource-management/runtime-purity.md:26, 38`:
  > **P4 值纯**：P3，且结果及完成行为只由显式输入的值语义和**不可变常量**决定；**不依赖另行变化的存储版本**，不产生可观察的新身份。
  > runtime `pure fn` 承诺 P4，其实现须兑现行为约束。
- `docs/resource-management/bindings.md:15, 42` & `docs/resource-management/memory-views.md:54-55`:
  > `static_def -> static id : expr (= expr)?` — Flurry currently has a single `static` declaration syntax (no `static mut`/`static var` modifier), and `static` storage is writable in safe code (`G = 42;` and `G.ref.* = 42;`).

## Minimal Self-Contained Repro (`w51_5a_immutable_static_mut.fl`)

```flurry
static G: i32 = 10;

^attrs.compilation.inline_never
pure fn read_g_pure() -> i32 {
    return G;
}

^attrs.compilation.inline_never
fn mutate_g_safe() {
    G = 20;
    G.ref.* = 42;
}

fn main() -> i32 {
    let a = read_g_pure();
    mutate_g_safe();
    let b = read_g_pure();
    -- `read_g_pure()` is certified as `pure fn` (P4) with zero arguments,
    -- yet returns `10` on the first call and `42` on the second call!
    return b - a;
}
```

## Exact Expected vs Actual Output

- **Command**:
  ```bash
  luna check w51_5a_immutable_static_mut.fl --sysroot library
  luna build w51_5a_immutable_static_mut.fl --opt-level 0 -o /tmp/o0 --sysroot library && /tmp/o0
  luna build w51_5a_immutable_static_mut.fl --opt-level 2 -o /tmp/o2 --sysroot library && /tmp/o2
  ```
- **Expected**:
  - `luna check` **REJECTS** `pure fn read_g_pure()` because reading a writable global `static G` violates `P4` purity (cannot depend on mutable global storage; only `const` / provably immutable read-only constants satisfy `P4`).
- **Actual**:
  - `luna check`: **EXIT 0 (0 diagnostics!)**
  - Native execution: **`O0=32 | O2=32`** (`read_g_pure()` returns `10` on first call and `42` on second call despite being accepted as a zero-argument `pure fn`!).

## Z3 Formal Proof

Verified via `tmp/formals/deep-audit/round-84a05d05/w51/verify_w51_soundness.py`:
- `0182 Z3 PROOF: SAT (pure_obs() accepted as P4 while G mutates 10 -> 42 in safe code)`.

## Root Cause Analysis

1. `compiler/fcu_elab/src/executor.rs:807`:
   ```rust
   let is_mut = init.is_none() || volatile || is_c_abi;
   ```
   Because Flurry's grammar (`bindings.md:15`) has only `static id : T = init`, every initialized non-volatile Flurry `static` gets `st.is_mut = false` — even though `fcu_elab` permits BOTH `G = 20;` (direct assignment) AND `G.ref.* = 42;` (pointer deref write) on it in 100%-safe code!
2. `compiler/fcu_verify/src/memory_effects.rs:10161-10166` (`classify_static_read`):
   ```rust
   match self.pt.fcu.decls.statics.get(decl.0) {
       Some(st) if !st.is_mut && !st.volatile && st.init != TermId::ANY_TYPE => {
           StaticReadKind::Immutable
       }
       _ => StaticReadKind::Mutable,
   }
   ```
3. `compiler/fcu_verify/src/memory_effects.rs:2772-2775` and `10189-10194` exempt `StaticReadKind::Immutable` from `PurityTier::P3` downgrade and `pure fn` (`E7301` / `E7302`) rejection!
4. Note also that `llvm_emit` (`symbol.rs:565` / static global emission) currently emits `@G = weak_odr global i32 10` (NOT `constant`), so `-O2` didn't constant-fold it yet — if any pass or future optimization relies on `PurityTier::P4` or `StaticReadKind::Immutable` to hoist/CSE `read_g_pure()` across `mutate_g_safe()`, it becomes an immediate `-O2` miscompilation!

## Recommended Fix

Until `DR-0016` decides whether Flurry introduces a genuinely immutable read-only `static` form (forbidding BOTH `G = ...` and writable `G.ref.* = ...`):
1. In `compiler/fcu_verify/src/memory_effects.rs:10161-10166` (`classify_static_read`), conservatively classify ALL writable `static` declarations as `StaticReadKind::Mutable` (downgrading `purity_tier` to at most `P3` and rejecting reads of `static` inside `pure fn` unless the static is truly read-only / immutable under the language rules!).
2. Keep `const` (compile-time constant) and `MemoryRootKind::Constant` (immutable rodata literals like `str` literals) as `P4` / `P5` pure.
3. Also audit `library/` (`builtin`, `std`) to verify no `pure fn` relies on reading mutable `static` storage (true compile-time constants should be `const`, or `static` tables that are genuinely read-only must be enforced non-writable!).
