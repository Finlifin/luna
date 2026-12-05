# `lang.flurry.numerics` (Tier 2 Official Thin Protocol Package)

## Package Boundary

`numerics` provides the official Tier 2 thin algebraic protocol layer for the Flurry ecosystem:

- Runtime algebraic hierarchy: `Semigroup`, `Monoid`, `Group`, `AbelianGroup`, `Ring`, `CommutativeRing`, `EuclideanDomain`, `Field`, `OrderedField`, `RealField`.
- Linear and metric spaces: `Module`, `VectorSpace`, `InnerProductSpace`, `NormedSpace`, `MetricSpace`, `LinearMap`.
- Compile-time dual-phase protocols (`pure comptime trait` using `self` value-reference semantics and identical method names): `ComptimeSemigroup`, `ComptimeMonoid`, `ComptimeGroup`, `ComptimeAbelianGroup`, `ComptimeRing`, `ComptimeCommutativeRing`, `ComptimeField`, `ComptimeVectorSpace`, `ComptimeInnerProductSpace`, `ComptimeNormedSpace`.
- Unified domain error enum: `NumericErr`.

## Explicitly Excluded (Tier 1 / Tier 3 Boundary)

Per Flurry's three-tier ecosystem boundary:

- **Tier 1 (`builtin.math` / `meta.math`)**: scalar and SIMD LLVM intrinsic math wrappers (`sin`, `cos`, `sqrt`, `fma`, overflow/saturating integer ops) remain strictly in `builtin.math` and `meta.math`.
- **Tier 2 (`tensor_protocol`)**: heterogeneous tensor storage, backend kernel dispatch, autograd, and GPU pipeline projection live in `lang.flurry.tensor_protocol` (which depends on `numerics`).
- **Tier 3 (community/vendor implementations)**: concrete `BigInt`/`BigDecimal`, `Complex`/`Quaternion`, matrix/BLAS/LAPACK engines, FFTs, and numerical solvers live in Tier 3 packages and implement `numerics` protocols (or expose zero-cost `newtype` `.as(View)` adapters for foreign scalar types to respect Flurry coherence rules).

## Exported APIs

| Module | Public Exports |
|---|---|
| `errors` | `NumericErr` |
| `algebra` | `Semigroup`, `Monoid`, `Group`, `AbelianGroup`, `Ring`, `CommutativeRing`, `EuclideanDomain`, `Field`, `OrderedField`, `RealField` |
| `spaces` | `Module`, `VectorSpace`, `InnerProductSpace`, `NormedSpace`, `MetricSpace`, `LinearMap` |
| `comptime_algebra` | `ComptimeSemigroup`, `ComptimeMonoid`, `ComptimeGroup`, `ComptimeAbelianGroup`, `ComptimeRing`, `ComptimeCommutativeRing`, `ComptimeField`, `ComptimeVectorSpace`, `ComptimeInnerProductSpace`, `ComptimeNormedSpace` |

All public symbols are re-exported at the package root (`numerics.*`).

## Tier 3 Usage Sketch

```flurry
-- In a Tier 3 package `real_math` (respecting coherence via a local newtype):
use builtin.f64;
use builtin.math;
use numerics.{CommutativeRing, Field, NumericErr, Ring, VectorSpace};

pub newtype Real64 = f64;

impl Ring for Real64 {
    fn zero() -> Self { Real64(0.0f64) }
    fn one() -> Self { Real64(1.0f64) }
    fn ring_add(*self, rhs: *Self) -> Self { Real64(self.*.as(f64) + rhs.*.as(f64)) }
    fn ring_neg(*self) -> Self { Real64(-self.*.as(f64)) }
    fn ring_mul(*self, rhs: *Self) -> Self { Real64(self.*.as(f64) * rhs.*.as(f64)) }
}

impl CommutativeRing for Real64 {}

impl Field for Real64 {
    fn try_recip(*self) -> !NumericErr Self {
        let v = self.*.as(f64);
        if v == 0.0f64 {
            return error NumericErr.DivisionByZero;
        }
        Real64(1.0f64 / v)
    }
}

-- Generic algorithm over any VectorSpace<Scalar> works uniformly for CPU, SIMD, or GPU-backed vectors:
fn linear_combination(a: *V, b: *V, alpha: *S, beta: *S) -> V
where
    S :- Field,
    V :- VectorSpace<S>,
{
    let lhs = a.vscale(alpha);
    let rhs = b.vscale(beta);
    lhs.ref.vadd(rhs.ref)
}
```
