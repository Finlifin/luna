# Flurry Language Tutorial

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/README.md)

This tutorial is a progressive, example-driven guide to writing Flurry programs. It focuses on the Flurry source language and its built-in and standard libraries (`builtin`, `meta`, `build`, `attrs`, `std`, `verification`).

> **Scope note:** Command-line tooling, package manifests, and build flags are intentionally omitted from these chapters while the toolchain migrates to the self-hosting compiler. For formal specifications and compiler internals, see the [Flurry Documentation Index](../docs/README.md).

## How to Use This Tutorial

- **Start at Part 1 (L0)** if you are new to Flurry. Chapters 01–07 cover everything needed to read and write everyday programs without touching advanced staging, effects, or verification syntax.
- **Progress layer by layer:** Each layer builds directly on the previous one. Part 2 (L1) explains ownership, pointers, and memory views; Part 3 (L2) introduces generics, traits, closures, and allocator-parametric containers; Part 4 (L3) covers compile-time programming and metaprogramming; Part 5 (L4) covers algebraic effects, structured async, and formal verification.
- **Conventions used in examples:**
  - Every snippet uses real Flurry syntax and real `builtin` / `std` APIs.
  - Comments starting with `-- Compile-time error:` show patterns that the compiler rejects statically so you can see the exact boundary of each rule.
  - Each chapter ends with links to the authoritative specification chapters under `docs/`.

## Quick Orientation: Built-in Packages

Flurry organizes its core libraries into six built-in packages:

| Package | Role | Prelude Imported Automatically? |
|---|---|---|
| `builtin` | Primitives (`u32`, `bool`, `char`, `str`, `Array`, `Slice`, `Tuple`), core traits, and `math` | Yes (`builtin.prelude.*`) |
| `meta` | Compile-time reflection, `meta.List<T>`, AST/token types, macro interfaces | Yes (`meta.prelude.*`) |
| `build` | Active build-instance metadata (`build.mode`, `build.target`) | Yes (`build.prelude.*`) |
| `attrs` | Typed compiler attributes (`^attrs.abi(...)`, `^attrs.packed.*`, `^attrs.layout.*`) | Yes (`attrs.prelude.*`) |
| `verification` | Memory-view, memory-effect, and contract primitives (`MemoryView`, `MemoryEffect`, `read`/`write`/`modify`, `separated`) | Yes (`verification.prelude.*`) |
| `std` | Heap collections (`Vec`, `HashMap`), `String`, `mem` allocators, I/O, formatting, assertions | No (`use std.prelude.*;`) |

## The Five-Layer Learning Path

Flurry is organized into five layers so you can be productive immediately and adopt advanced guarantees only when a problem calls for them:

| Layer | Chapters | Focus |
|---|---|---|
| **L0 — Everyday Syntax & Data** | 01–07 | Bindings, expressions, structs/enums/tuples, postfix control flow, native `?T` and `!E T`, core collections & text, functions/methods/parameters, modules & tests |
| **L1 — Value Semantics & Memory** | 08–14 | Affine `Once`/`Copy`/`Clone`/`Drop`, sequential pointers & reachability, everyday `outcomes` & memory views, runtime purity (`P0`–`P5`), `BitVec<N>`, `unsafe`/`union`/C FFI, host I/O |
| **L2 — Abstraction & Allocators** | 15–20 | `where` generics, traits & `derive`, partial specialization & coherence, closures & `dyn Trait`, runtime-dependent `quote` allocators, allocator-aware containers |
| **L3 — Full-Stack Programmability** | 21–26 | `comptime` staging & value-ref `self`, normal-form heads & refinement, `^attrs.*` reflection & custom derivers, two-phase traits & `case` views, CMTT code construction, frontend macros |
| **L4 — Effects, Verification & Targets** | 27–32 | Algebraic effects & handlers, zero-overhead `direct_passing` & `inline effect`, delimited continuations & structured async, progressive `verified` contracts, pipeline projection & intrinsics, architecture index |

## Table of Contents

### Part 1 — L0: Everyday Syntax, Data, and Control Flow

1. [01. Values, Bindings, and Expressions](01-values-bindings-and-expressions.md) — `let`, `var`, `const`, comments, semicolon elision, whitespace-separated infix operators, `do { ... }`, and `.as(T)`.
2. [02. Structs, Enums, Tuples, and Type Aliases](02-structs-enums-and-tuples.md) — Named `struct` construction and evaluation order, `enum` variants and groups, `Tuple`, `typealias`, and `newtype`.
3. [03. Control Flow, Pattern Matching, and Jump Guards](03-control-flow-and-pattern-matching.md) — `if`, `when`, postfix `match`, `for`/`while`, labeled loops, `return`/`break`/`continue ... while`, `if`/`while ... is ... do`, and `let ... else`.
4. [04. Native Optionals and Error Handling](04-optionals-and-error-handling.md) — `?T` with `null`/`x?`/`pat?`, `!E T` and `![E1, E2] T` with `enum *Err`, `error`, `x!`, `! { ... }`, and leading/trailing `catch`.
5. [05. Arrays, Slices, Vectors, and Text](05-slices-arrays-vectors-and-strings.md) — `Array<T, N>`, `Slice<T>`, `Vec<T>`, `str` vs. `String`, structured formatting (`println`, `eprintln`, `format`), and `HashMap` preview.
6. [06. Functions, Methods, and Parameter Protocols](06-functions-methods-and-parameters.md) — `fn`, inherent `impl` (`self`/`*self`), receiver adaptation, optional `.name = default` parameters, extended `{ k: v }` calls, and variadics.
7. [07. Modules, Visibility, Built-in Packages, and Tests](07-modules-packages-and-tests.md) — Filesystem module trees, `use` and `pub use`, three-tier visibility, the six built-in packages, and named `test` blocks.

### Part 2 — L1: Value Semantics, Pointers, Memory Views, and Bit-Level Control

8. [08. Affine Values, Copy, Clone, and Deterministic Drop](08-affine-values-copy-clone-and-drop.md) — `Once` move semantics, `Copy`, `Clone`, and deterministic reverse-order cleanup.
9. [09. Pointers, Sequential Aliasing, and Reachability](09-pointers-aliasing-and-reachability.md) — `*T`, `.ref`, `.*`, field pointers, sequential aliasing, and `&reach` provenance.
10. [10. Memory Views and Everyday outcomes Contracts](10-memory-views-and-outcomes.md) — `MemoryView`, `spec fn` views, and progressive `outcomes` annotations.
11. [11. Runtime Purity Tiers and pure fn](11-runtime-purity-and-pure-functions.md) — Purity tiers `P0` through `P5` and deterministic `pure fn` guarantees.
12. [12. BitVec and Bit-Level Pattern Matching](12-bitvec-and-bit-level-patterns.md) — `BitVec<N>`, `'bitvec` views, bit slicing/concatenation, and fixed-width bit patterns.
13. [13. Unsafe Boundaries, Unions, and C FFI](13-unsafe-boundaries-unions-and-c-ffi.md) — `unsafe` blocks, `union`, `^attrs.abi(.c)`, and safe wrapper boundaries.
14. [14. Practice: Host I/O, Formatting, and HashMap Indexing](14-working-with-host-io-and-files.md) — Files, buffered I/O, structured formatting, and `HashMap` indexing in practice.

### Part 3 — L2: Generic Abstraction, Traits, Closures, and Runtime-Dependent Allocators

15. [15. Generics and where Clauses](15-generics-and-where-clauses.md) — Type and value parameters via `where`, bounds, and definition-site checking.
16. [16. Traits, Implementations, and derive](16-traits-impls-and-derivation.md) — Defining traits, `assoc` types, supertraits `:-`, `impl`, and `derive`.
17. [17. Partial Specialization, Structural Specificity, and Coherence](17-specialization-and-coherence.md) — Specialization ordering, `final` items, negative impls, and orphan rules.
18. [18. Closures, Higher-Order Functions, and dyn Trait](18-closures-higher-order-functions-and-dyn.md) — Capture environments `%c fn`, higher-order APIs, and `dyn Trait` erasure.
19. [19. Runtime-Dependent Types and the Allocator Pattern](19-runtime-dependent-types-and-allocators.md) — `quote` allocator parameters, `DefaultAllocator`, `DecideAllocErr`, and `deliver_alloc`.
20. [20. Practice: Building an Allocator-Aware Container](20-building-an-allocator-aware-container.md) — Designing a custom allocator-parametric container with memory views and `Drop`.

### Part 4 — L3: Full-Stack Programmability: comptime, Reflection, CMTT, and Macros

21. [21. Compile-Time Computation and Stage Separation](21-compile-time-computation-and-staging.md) — `comptime fn`, `const`, cross-stage splicing, and value-reference `self`.
22. [22. Type Identity, Normal-Form Heads, and Branch Refinement](22-type-identity-normal-forms-and-refinement.md) — `pure comptime fn Name<...> -> Type`, opaque heads, and occurrence typing.
23. [23. Attributes, Structural Reflection, and Custom derive fn](23-attributes-reflection-and-custom-derivers.md) — `^attrs.*`, `Type.repr_of(T)`, and writing pluggable `derive fn` generators.
24. [24. Two-Phase Traits, Comptime Protocols, and Custom Views](24-two-phase-traits-and-comptime-protocols.md) — `^attrs.comptime_phase`, `comptime impl`, and user-defined `case` views.
25. [25. Typed Staged Code Construction with CMTT](25-typed-code-construction-with-cmtt.md) — Contextual code types `< Ψ |- R >`, quotation `'(...)`, and splicing `~<...>`.
26. [26. Frontend Macros and Choosing the Right Metaprogramming Tool](26-frontend-macros-and-metaprogramming-map.md) — `define`, `@define_macro1`, `@define_macro2`, and when to choose each metaprogramming layer.

### Part 5 — L4: Algebraic Effects, Structured Async, Progressive Verification, and Targets

27. [27. Algebraic Effects and Handlers](27-algebraic-effects-and-handlers.md) — `effect`, `op(...)#`, `expr# { ... }`, `resume`, and `.use(handler)`.
28. [28. Zero-Overhead Effects: Direct Passing and inline effect](28-zero-overhead-effects-direct-passing-and-inline.md) — `^attrs.effects.direct_passing`, `inline effect`, and static handler fusion.
29. [29. Delimited Continuations and Structured Async](29-delimited-continuations-and-structured-async.md) — Multi-prompt delimited continuations and cooperative structured concurrency.
30. [30. Progressive Contracts and Verified Code](30-progressive-contracts-and-verified-code.md) — `safe`, `unsafe`, and `verified` tiers with `requires`, `ensures`, `decreases`, and `'old`.
31. [31. Heterogeneous Pipeline Projection and Intrinsics](31-heterogeneous-pipeline-projection-and-intrinsics.md) — Multi-target pipeline projection and `'intrinsic(...)` operations.
32. [32. Architecture Patterns and Built-in / std Quick-Reference Index](32-architecture-patterns-and-stdlib-index.md) — End-to-end engineering idioms and quick-reference index to `builtin` and `std`.

---

**Start reading:** [01. Values, Bindings, and Expressions](01-values-bindings-and-expressions.md) · **Formal Reference:** [Flurry Documentation](../docs/README.md)
