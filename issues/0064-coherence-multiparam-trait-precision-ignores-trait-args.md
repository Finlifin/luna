# Issue 0064: `fcu_tyres` Multi-Parameter Trait Coherence & Precision Ignores `trait_args` (Both False Reject of Valid Specialization and False Accept of Overlap)

- **Severity**: High (Trait Coherence Soundness Violation — Accepts Equal-Precision Overlapping Impls AND Rejects Valid Multi-Parameter Specializations)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (`dev@84a05d05`)
- **Affected Subsystem**:
  - `compiler/fcu_tyres/src/coherence.rs` (`check_bucket_coherence` L587-593, L618-624, L705-760)
  - `compiler/fcu_tyres/src/impl_select.rs` (candidate structural precision ranking for multi-parameter traits)
- **Authoritative `docs/` Citations**:
  - [`docs/traits/coherence.md`](../docs/traits/coherence.md#L50) (“同一主体和**完整接口实例**的同精度实现，必须证明共同适用范围为空。”)
  - [`docs/traits/implementation-resolution.md`](../docs/traits/implementation-resolution.md#L63) (“对同一主体和**完整接口实例**，选择适用候选中结构精度最高者。同精度的独立实现若有共同适用实例，就是冲突；同桶但真实头互斥的实现可以共存。”)

---

## Summary

In `compiler/fcu_tyres/src/coherence.rs:587` and `:618`, `check_bucket_coherence` computes structural precision **solely over `hdr.subject`**, completely ignoring `clauses.trait_args`:

```rust
let prec_a = match compute_structural_precision(pool, hdr_a.subject, budget) {
    Ok(p) => p.depth,
    ...
};
...
let prec_b = match compute_structural_precision(pool, hdr_b.subject, budget) {
    Ok(p) => p.depth,
    ...
};
```

For ANY parameterized trait (`trait Convert where To: Type`), this violates `docs/traits/coherence.md#L50` & `docs/traits/implementation-resolution.md#L63` in **both directions**:

1. **False Reject (breaks valid specialization)**:
   - `impl Convert<T> for i32 where T: Type` (`(subject=i32, arg=T)`) vs `impl Convert<i32> for i32` (`(subject=i32, arg=i32)`).
   - Because both have `hdr.subject == i32`, both receive `prec = 1`! Coherence falsely rejects them with **`[E2601] [COHERENCE_OVERLAP] at precision 1`**, even though `(i32, i32)` is strictly more specific than `(i32, T)`!

2. **False Accept (soundness / coherence violation)**:
   - `impl Convert<i32> for T where T: Type` (`(subject=T, arg=i32)`) vs `impl Convert<U> for i32 where U: Type` (`(subject=i32, arg=U)`).
   - Both full heads `(T, i32)` and `(i32, U)` have identical uniform-depth structural precision (an open parameter at depth 1!) and unify on `(i32, i32)`, so they MUST be rejected with `COHERENCE_OVERLAP`.
   - Because `coherence.rs` only inspects `hdr.subject`, `Convert<i32> for T` gets `prec_a = 0` while `Convert<U> for i32` gets `prec_b = 1` (`prec_b > prec_a`). Coherence classifies them as `OrderedSpecialization`, **accepting the overlapping impls with 0 diagnostics** and silently picking `Convert<U> for i32` (`rc = 2`)!

---

## Formal Counterexample (Z3 4.16.0)

Script: [`tmp/formals/deep-audit/round-84a05d05/verify_dr0008_and_w2.py`](../tmp/formals/deep-audit/round-84a05d05/verify_dr0008_and_w2.py)

```text
[Issue 0064: Multi-param trait coherence mismatch] sat [subj_prec_b = 1,
 arg_prec_a = 1,
 subj_prec_a = 0,
 arg_prec_b = 0]
```

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: False Reject of Valid Multi-Parameter Specialization

File: [`tmp/formals/deep-audit/round-84a05d05/w2_probes/coherence_multiparam_spec.fl`](../tmp/formals/deep-audit/round-84a05d05/w2_probes/coherence_multiparam_spec.fl)

```flurry
pub trait Convert where To: Type {
    fn conv(*self) -> i32;
}

impl Convert<T> for i32 where T: Type {
    fn conv(*self) -> i32 = 1i32;
}

impl Convert<i32> for i32 {
    fn conv(*self) -> i32 = 2i32;
}
```

- **Expected**: Accepted as ordered specialization (`Convert<i32> for i32` strictly specializes `Convert<T> for i32`).
- **Actual (`dev@84a05d05`)**:
  ```text
  [E2601] Error: [COHERENCE_OVERLAP] overlapping implementations (decl 17754) and (decl 17756) for trait (decl 17752) at precision 1
  ```

### Repro 2: False Accept of Equal-Precision Overlapping Multi-Parameter Impls

File: [`tmp/formals/deep-audit/round-84a05d05/w2_confirm/coherence_multiparam_overlap_accept.fl`](../tmp/formals/deep-audit/round-84a05d05/w2_confirm/coherence_multiparam_overlap_accept.fl)

```flurry
pub trait Convert where To: Type {
    fn conv(*self) -> i32;
}

impl Convert<i32> for T where T: Type {
    fn conv(*self) -> i32 = 1i32;
}

impl Convert<U> for i32 where U: Type {
    fn conv(*self) -> i32 = 2i32;
}

fn run_conv(x: *A) -> i32
where A: Type, requires A :- Convert<i32>
{
    x.conv()
}

pub fn main() -> i32 {
    let x: i32 = 10i32;
    run_conv(x.ref)
}
```

- **Expected**: Rejected with `[E2601] [COHERENCE_OVERLAP]` (common witness `(subject = i32, To = i32)`).
- **Actual (`dev@84a05d05`)**: `luna check` **exits `0`**; `-O0` and `-O2` both execute and exit with **`2`**!

---

## Root Cause Analysis & Recommended Fix

1. Compute uniform-depth structural precision over the **full relation head** `(subject, trait_args...)` (i.e. treating the full trait application `Trait<subject, trait_args...>` as the root constructor node when `trait_args` is non-empty, or taking `min_open` across `subject` AND all `trait_args`, and `max_leaf + 1` when all of `subject` and `trait_args` are closed), consistently in BOTH:
   - `compiler/fcu_tyres/src/coherence.rs` (`check_bucket_coherence`), AND
   - `compiler/fcu_tyres/src/impl_select.rs` (candidate precision ranking).
2. With unified `(subject, trait_args...)` precision:
   - `Convert<i32> for i32` (closed: depth `2`) > `Convert<T> for i32` (open `T` at depth `1`: depth `1`) → valid specialization!
   - `Convert<i32> for T` (open `T` at depth `1`: depth `1`) == `Convert<U> for i32` (open `U` at depth `1`: depth `1`) → properly rejected with `COHERENCE_OVERLAP`!
   - For zero-arg traits (`trait_args.is_empty()`), precision reduces identically to `compute_structural_precision(subject)`.
