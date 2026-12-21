# Issue 0354: Trait-Impl Purity Tier Conformance Skipped When `impl` Method Omits `^attrs.purity` — Non-Terminating `pure fn` Satisfies `P5` and Mutating `P0` `fn` Satisfies `P3`

- **Severity**: **Sev-1** (Purity tier hierarchy & `P5` total-termination contract violation across trait/dyn-trait boundaries)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `a68d3be2`. Originally: `Open` on `luna-s1-astra4` (`dev@f9e2bf73`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/pipeline.rs:1806-1830` (`else if let (Some(req_t), Some(got_t)) = (tm_tier, im_tier)` ignores `tm_tier` whenever `im_tier` is `None`)

## Authoritative `docs/` Citations

- `docs/resource-management/runtime-purity.md:25-27`:
  > - **P5（总值纯）**：P4，且在已满足的入口条件下保证有限完成并交付声明的结果；无 trap、挂起或其他未交付控制转移
  > - **P4（值纯）**：P3，且结果及完成行为只由显式输入的值语义和不可变常量决定；不依赖另行变化的存储版本，不产生可观察的新身份
  > - **P3（稳定观测）**：P2，且读取对象、世代、内容版本及观察上下文，在声明的复用范围内保持有效；相同输入与这些依赖决定相同行为
- `docs/resource-management/runtime-purity.md:32`:
  > "这些层级具有保证的包含关系：P5 能用于要求 P4 的位置，P4 能用于要求 P3 的位置，依此类推。"
- `docs/resource-management/runtime-purity.md:38`:
  > "**P4 不保证终止。** runtime pure fn 承诺 P4，其实现须兑现行为约束。"
- `docs/traits/declarations.md:91`:
  > "实现方法的参数、接收者、返回值及阶段必须兑现接口。前提只能在合法替换关系下减弱，结果保证只能保持或加强；错误、效应和环境需求不能超出接口允许的范围。"

## Minimal Self-Contained Repro (`p4_purity_tier_bypass.fl`)

```flurry
use std.prelude.*;

trait Total {
    ^attrs.purity.p5
    fn compute(*self) -> i32;
}

trait ReadOnly {
    ^attrs.purity.p3
    fn peek(*self, p: *i32) -> i32;
}

struct Bad {}

impl Total for Bad {
    pure fn compute(*self) -> i32 {
        while true {}
        0
    }
}

impl ReadOnly for Bad {
    fn peek(*self, p: *i32) -> i32 {
        p.* = p.* + 1;
        p.*
    }
}

fn main() -> i32 {
    var x: i32 = 41;
    let b = Bad {};
    let d: dyn ReadOnly = b.ref.dyn(ReadOnly);
    d.peek(x.ref)
}
```

## Expected vs Actual

- **Expected**:
  - `impl Total for Bad` MUST be rejected (`E2202` / `E7501`): `Total.compute` requires `P5` (total termination & no-trap), whereas `Bad.compute` is only `pure fn` (`P4`) and diverges with `while true {}`.
  - `impl ReadOnly for Bad` MUST be rejected (`E2202` / `E7501`): `ReadOnly.peek` requires `P3` (read-only stable observation), whereas `Bad.peek` has no purity annotation (`P0`) and mutates `p.*`.
- **Actual** (verified with `tmp/formals/deep-audit/luna-current --sysroot library --cache-dir tmp/formals/deep-audit/cache-s1-astra4`):
  - `luna check`: exit **`0`** (zero diagnostics!)
  - `--opt-level 0`: builds (`0`), exits **`42`** (`d.peek(x.ref)` mutates `x` through a `P3` `dyn ReadOnly` interface!).
  - `--opt-level 2`: builds (`0`), exits **`42`**.

## Root Cause Analysis

In `compiler/fcu_elab/src/pipeline.rs:1806-1830`:
```rust
if tm_is_pure && !im_is_pure {
    // E2202: must be declared `pure`
} else if let (Some(req_t), Some(got_t)) = (tm_tier, im_tier)
    && (got_t as u8) < (req_t as u8)
{
    // E2202: lower purity tier than required
}
```
When the `impl` method omits an explicit `^attrs.purity.p*` attribute, `im_tier` is `None`:
1. **Trait `^attrs.purity.p5` + Impl `pure fn`**: `tm_is_pure` is `true`, `im_is_pure` is `true`, and `im_tier` is `None`, so the `if` branch is `false` and the `else if let (Some(req_t), Some(got_t))` branch **does not fire**! A non-terminating/trapping `P4` `pure fn` silently implements a `P5` trait method.
2. **Trait `^attrs.purity.p1..p3` + Impl plain `fn`**: `tm_is_pure` is `false` (since `tier < P4`), `im_tier` is `None`, so **neither branch fires**! An arbitrary `P0` mutating/IO/volatile method silently implements a `P1`/`P2`/`P3` trait method.

## Proposed Fix

In `compiler/fcu_elab/src/pipeline.rs:1806-1830`:
Compute the effective declared purity tier for both trait and impl methods:
- `eff_tier(is_pure, declared_tier) = declared_tier.unwrap_or(if is_pure { PurityTier::P4 } else { PurityTier::P0 })`
and emit `E2202` whenever `(im_eff_tier as u8) < (tm_eff_tier as u8)` (regardless of whether `im_tier` was explicitly written with `^attrs.purity.p*` or omitted). Furthermore, when `tm_tier == Some(PurityTier::P5)`, require `im_eff_tier == PurityTier::P5` (so `fcu_verify` also enforces P5 termination & no-trap on the `impl` body).

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w103_wave43/verify_w103_soundness.py`:
- `0354a_buggy_p5_trait_implemented_by_nonterminating_p4_pure`: **SAT** (`tm_tier = 5`, `im_actual_tier = 4`, `im_has_attr = False`, `buggy_reject = False`).
- `0354b_buggy_p3_trait_implemented_by_mutating_p0_fn`: **SAT** (`tm_tier = 3`, `im_actual_tier = 0`, `im_has_attr = False`, `buggy_reject = False`).
- `0354c_fixed_effective_purity_tier_conformance`: **UNSAT** (`im_eff >= tm_eff` forbids any tier downgrade).
