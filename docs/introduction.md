# Flurry: Built for Next-Generation Systems Software

**Languages:** English · [简体中文](../i18n/zh-CN/docs/introduction.md)

Flurry is a systems programming language designed from first principles in programming language theory and systems engineering. Rather than layering incremental patches onto legacy abstractions, Flurry treats **program correctness, predictable performance, expressive abstraction, developer ergonomics, and semantic soundness** as co-equal constraints that shape a single, unified language design.

---

## The Problem Domain

Modern digital infrastructure—operating system kernels, network protocol stacks, storage engines, databases, virtual machines, compilers, and embedded firmware—places simultaneous demands on software: millisecond tail latency, multi-gigabyte-per-second throughput, predictable memory footprints, and zero unexpected crashes.

Achieving all of these properties in one language exposes three structural tensions in systems programming:

1. **Low-level control and formal correctness around `unsafe` boundaries:** Device drivers, hardware registers, FFI boundaries, custom allocators, and lock-free or intrusive data structures inevitably require operations that step outside default automatic memory-safety checks. When `unsafe` code is only an informal comment boundary without language-level contracts or formal verification support, correctness in the most critical layers of a system remains unverified.
2. **Fragmented generics, compile-time execution, and metaprogramming:** When generic type parameters, compile-time constants, conditional compilation, reflection, and code generation are designed as separate mechanisms with incompatible rules, abstractions break down at their boundaries. Errors surface late during instantiation, and library authors must duplicate logic across distinct syntactic and semantic layers.
3. **Friction between high-level abstraction and low-level optimization:** Systems programmers often need to write modular, composable code while guaranteeing specific memory layouts, zero hidden allocations, exact bit-level representations, or hardware-specific lowering. When the type system and optimizer cannot cooperate through explicit contracts, developers are forced to abandon abstractions and rewrite performance-critical paths by hand.

Flurry's core thesis is straightforward: **these three tensions are language design problems, not external library or toolchain afterthoughts**. Solving them cleanly requires a small set of orthogonal, theoretically sound language primitives that reinforce one another from source syntax down to native code generation.

---

## Flurry's Core Principles

### 1. Metaprogramming as Type Theory

Flurry unifies generics, compile-time computation, and typed metaprogramming through **Two-Level Type Theory (2LTT)**. Originating from type-theoretic phase separation, 2LTT partitions computation into two explicitly related universes governed by one coherent set of typing and evaluation rules:

- **`U₁` (the compile-time universe):** Types, `comptime` functions, normal forms, compile-time values (`Integer`, `Float`, `Type`, compile-time `str`, `Symbol`), and typed attributes live and evaluate in `U₁`.
- **`U₀` (the runtime universe):** Compiled machine code, fixed-width data representations, memory effects, and runtime values execute in `U₀`.

The two universes interact through three structured stage operations—**Lift**, **Quote**, and **Splice**—which are inferred automatically in ordinary code and available explicitly when writing staged libraries. Because generic parameterization and compile-time programming share the same universe and rules, writing a generic container, computing a static tensor shape, or inspecting type layout uses the exact same language model.

Complementing semantic `comptime` and reflection, Flurry provides three layered metaprogramming facilities with distinct architectural responsibilities:

- **Frontend template and construction macros** for syntactic token substitution and structured AST/PEG/raw-text source generation;
- **Semantic `comptime` evaluation and reflection** for type-level computation, layout queries, and trait-driven specialization;
- **Contextual Modal Type Theory (CMTT)** for composing typed runtime expressions, patterns, and match arms inside explicit, type-checked runtime contexts.

See [Compile-Time Computation Overview](comptime/index.md), [CMTT Overview](cmtt/index.md), [Template Macros](macro/template-macro.md), and [Construction Macros](macro/construction-macro.md).

### 2. Two-Phase Normalization and Instantiation

Compile-time evaluation and generic checking are structured into two explicit phases:

- **Normalization (definition site):** When a generic function, type, or trait implementation is *defined*, the compiler performs symbolic execution, type inference, and constraint checking against the declared interface contracts (using Propositional Type Constraints, PTC). Missing trait bounds, ill-typed projections, and contract violations are caught immediately at the definition site.
- **Instantiation (call site):** When a parameterized definition is applied to concrete arguments at a *use site*, the compiler substitutes those arguments, resumes compile-time evaluation on the remaining symbolic terms, checks instance-specific obligations, and produces specialized code.

This separation gives library authors early, localized diagnostics at definition time while retaining the full expressiveness of compile-time specialization and runtime-dependent types (such as allocator-parametric containers that carry zero overhead for the default global allocator). See [Normalization and Instantiation](comptime/normalization-and-instantiation.md).

### 3. Stratified Safety (`safe`, `unsafe`, `verified`)

Flurry organizes program safety into three explicit tiers that coexist seamlessly within a single project or module:

| Tier | Meaning and Obligations |
|------|-------------------------|
| `safe` | The default safe tier. The compiler enforces affine resource semantics (`Once`), reachability tracking, memory-view disjointness, and effect discipline to guarantee memory and concurrency safety statically. |
| `unsafe` | An explicit opt-out from specific static checks for hardware drivers, FFI, raw pointer manipulation, and low-level data structures. Callers and declarations must mark the unsafe boundary explicitly. |
| `verified` | A higher assurance tier requiring machine-checked logical specifications (such as `requires` / `ensures` contracts, invariants, and outcome specifications) to formally establish correctness properties. |

Because all three tiers share the same syntax, type system, and module boundaries, teams can write the majority of a system in the default safe tier, isolate low-level primitives in `unsafe`, and incrementally strengthen critical invariants to `verified` without rewriting their codebase. Cross-tier calls obey explicit boundary rules so that guarantees are never silently weakened. See [Safety Tiers](program-verification/safety.md) and [Resource Management Overview](resource-management/index.md).

### 4. Algebraic Effects and Dedicated Error Handling

Flurry models structured control effects—asynchronous I/O, iterators and generators, state injection, dependency injection, logging, and cooperative scheduling—through **algebraic effects and multi-prompt delimited continuations**.

Algebraic effects separate the *description* of an effect from its *interpretation*:

- A callee declares the effects it requires in its signature using an effect row (`#Effects T`).
- A caller installs a handler (via `.use(handler)` or scoped handler blocks) that defines how those operations execute, resume, or short-circuit.
- Direct-passing handlers allow read-only context and capability injection without continuation capture overhead.

Alongside algebraic effects, Flurry provides dedicated, first-class **error-qualified types** (`!E T` and `![E1, E2] T`) and **optional types** (`?T`) with compact value-level representations and a lightweight propagation ABI (`!`, `?`, `catch`), keeping recoverable failure paths fast and zero-overhead without conflating errors with general delimited continuations. See [Algebraic Effects Overview](algebraic-effect-and-delimited-continuation/index.md) and [Errors and `catch`](algebraic-effect-and-delimited-continuation/error-handling.md).

### 5. First-Class Pattern Matching and Bit-Level Destructuring

Pattern matching in Flurry is a core structural mechanism rather than an isolated control-flow statement. The same unified pattern language operates across:

- Postfix `match` expressions (`value match { ... }`);
- Conditional and loop bindings (`if expr is pat do ...`, `while expr is pat do ...`);
- Boolean predicates (`expr matches pat`);
- Function-level `case` dispatch;
- Custom user-defined `PatternView` abstractions;
- Fixed-width **BitVector patterns** (`'bitvec`) supporting segmented bit slicing, base types, and cross-element matching.

Because systems software spends a substantial fraction of its logic decoding packet headers, binary file formats, instruction encodings, and tagged state machines, elevating structural and bit-level pattern matching to first-class status replaces error-prone manual bitmasks and ad-hoc branching with exhaustively checked, optimizable specifications. See [Pattern Matching](control-flow/pattern-matching/index.md) and [BitVector Patterns](control-flow/pattern-matching/bitvec.md).

### 6. Program Synthesis and Pipeline Projection

Beyond general-purpose CPU execution, Flurry integrates two additional architectural pillars directly into the language and compiler:

- **Program Synthesis:** High-level algebraic domains—bit-vector transformations, ordered pattern matching automata, statically shaped tensor expressions, and push-based combinator streams—are represented with verified rewrite laws that synthesize tight, SIMD/SWAR-friendly machine code while falling back cleanly whenever a rewrite proof does not apply. See [Program Synthesis](README.md#program-synthesis).
- **Pipeline Projection:** Typed projection attributes bind source declarations and target-specific intrinsics (`expr'intrinsic(...)`) to external or specialized compilation pipelines (such as GPU kernels and domain accelerators) while preserving host-side type checking, validation, and build caching. See [Pipeline Projection Overview](pipeline-projection/index.md).

---

## Architectural Summary

The table below summarizes how Flurry's core mechanisms map onto systems-programming requirements:

| Requirement | Flurry Mechanism | Primary Specification |
|-------------|------------------|-----------------------|
| Default memory & resource safety | Affine `Once` semantics, reachability, memory views, drop elaboration | [Resource Management](resource-management/index.md) |
| Unified generics & compile-time code | Two-Level Type Theory (2LTT), normalization/instantiation, PTC | [Comptime](comptime/index.md), [Type System](type/index.md) |
| Staged code composition & syntax macros | Template macros, construction macros, rank-1 CMTT | [CMTT](cmtt/index.md), [Macros](macro/template-macro.md) |
| Composable side effects & errors | Algebraic effects, direct passing, native `!Errors T` and `?T` | [Algebraic Effects](algebraic-effect-and-delimited-continuation/index.md) |
| Gradual formal assurance | Coexisting `safe`, `unsafe`, and `verified` safety tiers | [Safety Tiers](program-verification/safety.md) |
| Data & bit-level decoding | First-class patterns, custom `PatternView`, `BitVec` patterns & synthesis | [Pattern Matching](control-flow/pattern-matching/index.md) |
| Heterogeneous target compilation | Typed pipeline projection declarations and intrinsics | [Pipeline Projection](pipeline-projection/index.md) |

---

## How the Pillars Reinforce One Another

Flurry's design avoids isolated, single-purpose features by ensuring that each architectural pillar directly strengthens the others:

1. **Runtime-dependent types and zero-overhead allocators:** Combining `U₁`/`U₀` staging with `quote` runtime-dependent parameters lets containers such as `Vec` and `String` carry an optional allocator identity (`std.mem.DefaultAllocator.default` by default) with zero extra fields in the default case, while automatically eliminating `AllocErr` from error rows for the default global allocator and preserving `![AllocErr]` for custom allocators.
2. **Purity tiers, pattern matching, and program synthesis:** Verified runtime purity (`P0`–`P5`) and `Stable*PatternView` contracts allow the compiler to compile custom pattern views into single-observation decision DAGs, hoist redundant calls safely, and lower `BitVec` and stream combinators through verified algebraic rewrite laws without changing observable behavior.
3. **Affine resources and algebraic effects:** Deterministic drop elaboration (`Once`, reverse-order cleanup, failure-path unwinding) integrates directly with one-shot delimited continuations and native `!Errors T` propagation, ensuring that neither early error returns nor non-resuming effect handlers can leak or double-free resources.
4. **Early checking via normalization and PTC:** Because propositional type constraints are solved during definition-site normalization rather than deferred solely to monomorphization, large generic libraries maintain crisp module boundaries, fast incremental builds, and localized diagnostics.

### A Compact Illustration of Flurry's Surface Style

```flurry
use std.prelude.*;

enum ParseErr {
    EmptyInput,
    InvalidHeader,
}

fn classify_header(raw: u16) -> !ParseErr str {
    raw'bitvec match {
        0b0000_0000_0000_0000 => error ParseErr.EmptyInput,
        0b1010 (version: u4) (_: u8) if version >= 1u4 => "v1_or_newer",
        _ => error ParseErr.InvalidHeader,
    }
}
```

In just a few lines, this function combines dot-separated module paths, native error-qualified return types (`!ParseErr str`), bit-level pattern matching (`'bitvec` with segmented binding), and guarded exhaustive dispatch—without external macros, wrapper enums, or manual bitmasks.

---

## Current Status

Flurry and its official compiler `luna` already provide an end-to-end frontend type system, compile-time evaluation (`comptime`, CMTT, and macros), affine resource and runtime-purity checking, incremental caching, and LLVM-based native code generation, together with six built-in sysroot packages, official Tier-2 protocol packages, and the `luna fmt` / `luna lsp` toolchain. Several advanced capabilities—including full reachability-qualified types, `where outcomes` separation-logic verification, async effect lowering, and STM lowering—are actively evolving.

This documentation set records the **authoritative language specification and intended design**. For current compiler capabilities and implementation milestones, consult the repository root [`README.md`](../README.md).
