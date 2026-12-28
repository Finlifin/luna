# Code Style and High-Performance Engineering Guide

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/style/index.md)

This guide compiles the engineering conventions, idioms, and production patterns for writing clear, idiomatic, zero-overhead, and maintainable Flurry code. Every pattern documented here is grounded in Flurry's authoritative language design and validated against production implementations across `library/std`, `packages/simd`, and `packages/json_kit`.

For formal grammar productions, lexical tokens, operator precedence, and whitespace conventions, see [Grammar Style](../grammar/index.md) and the formal [syntax](../grammar/syntax) specification.

---

## Reading Guide

| Document | Scope and Key Topics |
| --- | --- |
| [Idiomatic Flurry](idiomatic-code.md) | Error elimination with `! { ... }` and reusable `HandleError` adapters (`.use(handler)!`); guard returns (`return expr while cond;`) and flat control flow; `?T` and `!E T` utility methods; `{}` as empty `meta.Object` vs. `do { ... }` and `comptime { ... }`; direct method calls without redundant `.as(Trait)`; syntax and naming hygiene |
| [High-Performance Systems Patterns](performance-patterns.md) | Register-promoted raw cursors (`JsonRawSink` / `JsonRawReader`) with comptime specialization; comptime SWAR `u64` framing and static lookup tables (LUTs); single upfront reserve and `*_into` buffer reuse; hybrid SWAR/SIMD fast paths and cold slow-path isolation; branchless dispatch and zero-`libc` syscall/numeric kernels; runtime-dependent allocators and `DecideAllocErr` |
| [API Design and Module Organization](api-and-modules.md) | Required positional `comptime T: Type` vs. clause parameters (`where` / `<...>`); separating orthogonal concepts (Struct SoA vs. Tuple SoA, dual-track vs. single-trait two-phase protocols); inherent methods, `newtype` views, and named derivation strategies; module layout; decoupling large implementations with `impl use`; Tier 1 / Tier 2 / Tier 3 ecosystem boundaries |

---

## Core Engineering Principles at a Glance

Five principles anchor day-to-day Flurry engineering across libraries, compilers, and applications:

1. **Use Flurry primitives directly; avoid foreign-language habits**:
   - Model optionality and typed failure exclusively with native `?T`, `!E T`, `![E1, E2] T`, `null`, `x?`, `x!`, and `error E.Variant`. Never define or introduce wrapper enums named `Option` or `Result`.
   - Separate module and type paths with dots (`a.b.c`), never `::`.
   - Never write `.symbol'builtin` or `.op'intrinsic` outside the centralized binding layer of the six builtin packages (`builtin`, `meta`, `build`, `attrs`, `std`, `verification`).

2. **Prefer flat control flow over nested pyramids**:
   - Combine guard returns (`return expr while cond;`), early exits (`return` / `continue`), inline error-elimination blocks (`! { ... }`), reusable `.use(handler)!` adapters, `inline when` multi-way dispatch, and single-purpose helper functions so the primary execution path remains at minimal indentation.

3. **Keep resource and allocation contracts explicit and zero-overhead**:
   - Parameterize allocating containers and APIs with Flurry's runtime-dependent allocator clause (`quote .allocator: lift *A = DefaultAllocator.default`) and combine `std.mem.{DecideAllocErr, is_default_allocator, deliver_alloc}` so default-allocator callers pay zero container storage overhead and encounter zero `AllocErr` boilerplate, while custom and arena allocators retain full fallibility and instance-identity type safety.
   - Annotate every returned borrowed pointer or slice with its exact reachability view (`&...`) so pointer lifetimes remain explicit and statically verified.

4. **Push static work to compile time; keep hot loops in registers**:
   - Use `pure comptime fn` to bake protocol frames, bitmasks, lookup tables, and fixed worst-case byte budgets at compile time.
   - Drive hot serialization, parsing, and scanning loops through compact register-promoted raw cursors paired with SWAR/SIMD fast paths, while isolating buffer growth, escape decoding, and rare error reporting in out-of-line cold slow paths.

5. **Separate orthogonal abstractions instead of forcing superficial unity**:
   - When two concepts differ fundamentally in indexing model, metaprogramming representation, or ownership shape (for example, field-named Struct SoA vs. index-addressed Tuple SoA), provide clean, focused interfaces for each and share only genuinely common low-level primitives.
   - Give every module and file one clear responsibility, keeping `lib.fl` focused on package documentation and curated `pub use` re-exports.

---

## Quick Pattern Index

Use this lookup table to jump directly to the relevant engineering convention:

| Common Engineering Task | Preferred Flurry Pattern | Where to Read |
| --- | --- | --- |
| Convert or early-return on an error without full `match` | `expr! { _ as e => return error ... }` or `.use(adapter)!` | [Idiomatic Flurry](idiomatic-code.md) |
| Flatten precondition checks and loop guards | `return expr while cond;` and early `continue` | [Idiomatic Flurry](idiomatic-code.md#2-guard-returns-and-flattening-control-flow) |
| Pass a mandatory non-inferable type argument | Positional `comptime T: Type` parameter | [API Design and Module Organization](api-and-modules.md#1-parameter-design-positional-for-mandatory-types-clauses-for-inferable-or-optional-ones) |
| Split large `impl` blocks without hurting incremental builds | Package-private `impl:name` + `impl use` | [API Design and Module Organization](api-and-modules.md#5-decoupling-large-implementations-with-impl-use) |
| Specialize a generic writer/reader hot path at zero cost | `inline if Type.predicates.eq(W, JsonRawSink)` + raw cursor | [High-Performance Systems Patterns](performance-patterns.md#1-register-promoted-raw-cursors) |
| Expose an allocating API with zero `AllocErr` on default allocator | `quote .allocator` + `DecideAllocErr(allocator)` + `deliver_alloc` | [High-Performance Systems Patterns](performance-patterns.md#6-runtime-dependent-allocators-and-default-allocator-zero-allocerr) |

---

## Choosing Where to Start

- **Writing everyday library or application logic**: Start with [Idiomatic Flurry](idiomatic-code.md) to internalize Flurry's control flow, error elimination, optional/error helpers, and naming conventions.
- **Designing public packages, traits, or multi-file modules**: Read [API Design and Module Organization](api-and-modules.md) before locking down parameter positions, trait phases, `impl use` boundaries, or Tier 2/Tier 3 splits.
- **Optimizing parsers, codecs, containers, or runtime kernels**: Study [High-Performance Systems Patterns](performance-patterns.md) for register cursors, comptime SWAR framing, SIMD dispatch, and allocator-parametric zero-overhead APIs.

---

## Related Authoritative Specifications

- [Grammar Style](../grammar/index.md) — postfix expressions, prefix type qualifiers, whitespace rules, and identifier casing conventions
- [Error Handling and `catch`](../algebraic-effect-and-delimited-continuation/error-handling.md) — error rows, elimination blocks, and the `HandleError` capability
- [Package Ownership and Implementation Coherence](../traits/coherence.md) — orphan rules, `newtype` views, and explicit `impl use` mounting
- [Code Organization](../code-organization/index.md) — package manifests, module-to-file mapping, and visibility rules
- [Two-Phase Traits](../comptime/the-comptime-phases-of-traits.md) — single-trait two-phase (`^attrs.comptime_phase`) vs. dual-track `pure comptime trait`
