# `lang.flurry.validation`

Official **Tier 2 thin protocol package** defining profile-parameterized declarative input validation (`Validate<profile: Symbol>`), multi-issue accumulator containers (`ValidationReport`, `ValidationIssue`), compile-time dual traits (`ComptimeValidate`), unified errors (`ValidationErr`), and domain attribute constructors (`validation.attrs`).

## Package Boundary

- **Tier**: Tier 2 (`tier2_protocol`), external to Flurry's six Tier 1 builtin packages.
- **Orthogonality to Type System & Formal Verification**: `validation` serves **runtime business/input data validation** (user forms, API payloads, config structs). It is strictly distinct from compiler PTC type propositions (`Type.predicates.*`) and formal program verification (`verification`); a runtime `validate()` call never injects static `requires` invariants into PTC.
- **Implicit prelude**: None (`implicit_prelude: false`).
- **Explicitly Excluded (Tier 3 Responsibilities)**:
  - Concrete validator derivation engines and field-rule evaluators (`validator_lib`).
  - Email/URL/UUID/credit-card/IP format parsers or regular expression matchers.
  - Localized i18n message catalogs or hardcoded global heap allocation.

## Exported API

- **Errors**: `ValidationErr`
- **Report Containers** (runtime-dependent allocator parameterized):
  - `ValidationIssue<.A, .allocator>` (`new`, `field_path`, `code`, `message`)
  - `ValidationReport<.A, .allocator>` (`new`, `is_valid`, `issue_count`, `push_issue`, `clear`, `into_result`)
- **Runtime Trait**:
  - `Validate<profile: Symbol>` (`validate`, allocator-parameterized `validate_into`, default `is_valid`)
- **Comptime Dual** (same method name, `self` value-reference semantics, zero comptime pointers):
  - `ComptimeValidate<profile: Symbol>`
- **Domain Attributes (`validation.attrs`)** (plain `validation_*` keys, zero `__flurry_*` keys):
  - `min_len(limit)`, `max_len(limit)`, `range_i64(low, high)`, `range_u64(low, high)`, `range_f64(low, high)`, `non_empty`, `nested`, `format(format_name)`, `pattern(expr)`, `custom_rule(rule_name)`

## Tier 3 Usage & Derivation Sketch

```flurry
use std.mem.{Allocator, DefaultAllocator}
use std.string.String;
use validation.{Validate, ValidationReport}

pub struct SignupForm
where
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.GLOBAL.ref,
{
    ^validation.attrs.non_empty
    ^validation.attrs.min_len(3usize)
    ^validation.attrs.max_len(64usize)
    username: String<.A = A, .allocator = allocator>,

    ^validation.attrs.range_i64(13i64, 150i64)
    age: i64,
}

derive Validate<.strict>.use(validator_lib.by_field_rules) for SignupForm<.A = A, .allocator = alloc>
where
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A;
```
