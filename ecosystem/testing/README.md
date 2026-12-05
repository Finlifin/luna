# `testing` (`lang.flurry.testing`)

Official **Tier 2 thin protocol package** for property-based testing, counterexample shrinking, micro-benchmarking, structured test reporting, and `template test` integration.

## Dependencies

- **Tier 1**: `builtin`, `meta`, `std` (`std.mem`, `std.time.Duration`)
- **Tier 2**: `random` (`random.RngCore`, `random.ComptimeRngCore`)

## Package Boundary

Tier 1 provides core language syntax (`test {}` and `template test`). All higher-level property generation, shrinking, benchmarking, and structured reporting abstractions live in Tier 2 (`testing`), while concrete runners live in Tier 3.

### Explicitly Excluded (Tier 3 Responsibility)

- QuickCheck / PropTest / Hypothesis shrinking and fuzzing execution engines
- Criterion / statistical regression / warmup / sampling benchmark engines
- JUnit XML / TAP / JSON / ANSI terminal report formatters
- Concrete PRNG implementations (imported via Tier 2 `random.RngCore`)
- Implicit global heap allocation or hardcoded `SystemAllocator`

## Exported APIs

- **Errors**: `TestErr`
- **Value Descriptors**: `TestOutcome`, `TestCaseInfo`, `PropertyConfig`, `BenchSummary`
- **Runtime Traits**: `Arbitrary<strategy: Symbol>`, `AllocArbitrary<strategy: Symbol>`, `Shrink`, `Bencher`, `TestReporter`, `BenchReporter`
- **Compile-Time Duals**: `ComptimeArbitrary<strategy: Symbol>`, `ComptimeShrink`
- **Thin Effects**: `record_assertion`, `test_note`
- **Template Hook**: `template test property_case`
- **Domain Attributes** (`testing.attrs`, plain non-`__flurry_*` keys): `ignore`, `timeout_ms`, `tag`, `property_iterations`

## Tier 3 Usage Sketch

```flurry
use builtin.{bool, usize}
use testing.property_case;

test addition_identity use property_case<.iterations = 200usize> {
    -- `iteration: usize` and `config: PropertyConfig` are supplied by `property_case`;
    -- a Tier 3 runner draws inputs via `Arbitrary<.uniform>` and shrinks via `Shrink`.
    iteration < config.iterations
}
```
