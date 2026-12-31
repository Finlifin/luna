# Flurry Language Documentation

**Languages:** English · [简体中文](../i18n/zh-CN/docs/README.md)

Flurry is a systems programming language designed to unify program correctness, predictable low-level performance, expressive abstraction, developer ergonomics, and semantic soundness within a single coherent design. This documentation set is the authoritative language specification for Flurry. It is organized around the core language foundation, eight architectural pillars, the compiler architecture, program synthesis, and idiomatic engineering practices.

→ [Language Vision and Positioning](introduction.md)

---

## How to Read This Documentation

Each chapter in this specification serves a distinct role in defining Flurry's static and dynamic semantics:

- **Starting with syntax and core semantics:** Begin with [Language Vision and Positioning](introduction.md), [Grammar Style](grammar/index.md), and the [Core Language](#core-language) section (lexical structure, literals, operators, primitive types, bindings, control flow, pattern matching, functions, traits, and code organization).
- **Understanding the type system and compile-time model:** Read [Compile-Time Computation Overview](comptime/index.md) alongside [Type System Overview](type/index.md). Flurry's two-level type theory (2LTT) links compile-time evaluation, normalization, instantiation, and propositional type constraints (PTC) into one unified framework.
- **Understanding memory, ownership, and verification:** Follow the reading path from [Resource Management Overview](resource-management/index.md) into affine move semantics (`Once`), reachability, memory views, memory effects, runtime purity, and [Safety Tiers](program-verification/safety.md).
- **Understanding effects, metaprogramming, and hardware projection:** Explore [Algebraic Effects Overview](algebraic-effect-and-delimited-continuation/index.md), [CMTT Overview](cmtt/index.md), [Template Macros](macro/template-macro.md), [Construction Macros](macro/construction-macro.md), and [Pipeline Projection Overview](pipeline-projection/index.md).
- **Understanding compiler internals and synthesis:** Consult the [Compilation](#compilation) and [Program Synthesis](#program-synthesis) sections for elaboration, candidate solving, staging, incremental queries, FCU/DOD parallelism, IIR lowering, and verified algebraic rewrite systems.
- **Writing idiomatic and high-performance Flurry code:** Refer to [Code Style and High-Performance Engineering](style/index.md) for practical idioms, API layout conventions, and optimization patterns.

---

## Core Language

The core language specification defines Flurry's surface grammar, lexical conventions, evaluation rules, control constructs, abstraction mechanisms, and module system.

### Lexical Structure, Literals, Operators, and Primitives

These chapters specify how Flurry source text is tokenized, how whitespace disambiguates infix operators from type arguments and unary prefixes, how compile-time arbitrary-precision literals splice into fixed-width runtime types, and how primitive and special syntactic values behave.

| Document | Coverage |
|----------|----------|
| [Lexical Structure](basics/lexical.md) | Identifiers, keywords, operator whitespace rules, comments, semicolon elision |
| [Operators and Suffix Protocols](basics/operators.md) | 7 classes of separated-op suffixes, precedence, shift/wrapping/saturating/broadcast/concatenation protocols |
| [Literals](basics/literals.md) | Integer, floating-point, character, string, boolean, and symbol literals; suffixes and comptime types |
| [Unit / `null` / `undefined`](basics/unit-null-undefined.md) | `()`, `null`, `_`, `undefined` (non-literal syntactic constructs) |
| [Primitive Types](basics/primitives.md) | Integers, floating-point numbers, `bool`, `char`, `void`, pointers, compile-time universe types |
| [Symbols](basics/symbols.md) | Entry redirect → "Symbols" section of [Literals](basics/literals.md) |
| [Variable Bindings](resource-management/bindings.md) | `let` / `var`, overwriting assignment, failure states, and shadowing |

### Control Flow and Pattern Matching

Flurry treats conditionals, loops, and pattern matching as expression-oriented constructs with explicit label scoping, occurrence-typing integration, and first-class structural and bit-level destructuring.

| Document | Coverage |
|----------|----------|
| [Control Flow](control-flow/index.md) | Overview of basic control flow and pattern matching |
| [Basic Control Flow](control-flow/basic.md) | `if` / `when`, `for` / `while`, labels, `break` / `continue` / `return` |
| [Pattern Matching](control-flow/pattern-matching/index.md) | Pattern syntax, `match` / `if is` / `while is`, views, exhaustiveness |
| [BitVector Patterns](control-flow/pattern-matching/bitvec.md) | `BitVec` segmented matching, base types, cross-element matching |

### Functions, Clauses, and Closures

Functions in Flurry support staged parameter clauses, named argument supply, implicit and tactic-lambda elaboration, explicit capture semantics, deterministic inlining, quoted code functions, and function-level pattern dispatch.

| Document | Coverage |
|----------|----------|
| [Functions and Closures](functions/index.md) | Calls, parameters, stages, captures, higher-order interfaces, `quote fn`, and templates |
| [Calls and Returns](functions/calls-and-returns.md) | Source evaluation order, method dispatch, failure preparation, and result delivery |
| [Parameters and Defaults](functions/parameters.md) | Named supply, tuple and attribute collection, default purity |
| [Parameter Elaboration](functions/parameter-elaboration.md) | `implicit`, post-`do`, tactic lambdas, and protocol boundaries |
| [Parameter Stages and Clauses](functions/comptime_fn.md) | Clause dependencies, comptime collection, `quote` inputs, and normal-form preservation |
| [Function Contracts and Effects](functions/contracts-and-effects.md) | Pre/postconditions, behavioral upper bounds, error/effect rows, and verification boundaries |
| [Lambdas and Captures](functions/lambdas.md) | Capture by value, pointer observation, minimal independent places |
| [Closure Environments](functions/closure-environments.md) | Call state, reverse-order cleanup, and escape analysis |
| [Higher-Order Interfaces](functions/higher-order-functions.md) | `%c fn`, environment passing, and callback contracts |
| [Inline and `quote fn`](functions/inline-and-quote.md) | Deterministic splicing, contextual substitution, and single evaluation of arguments |
| [Function and Test Templates](functions/templates.md) | Signature reuse, body integration, initialization, and teardown |
| [Where Templates (Proposal 0016)](proposal/0016-where-templates.md) | Discussion draft on reusing clause parameters, defaults, and constraints |
| [Function-Level Patterns](functions/pattern-functions.md) | `case` parameters, multi-input dispatch, and quoted arms |

### Traits, Implementations, and Dynamic Interfaces

Flurry's trait system combines structured implementation indexing, sound coherence with orphan rules, runtime-dependent substitution delivery, composable derivation strategies, and explicit dynamic interface erasure.

| Document | Coverage |
|----------|----------|
| [Traits and Implementations](traits/index.md) | Interfaces, associated items, structural precision, ownership, and dynamic delivery |
| [Implementation Resolution](traits/implementation-resolution.md) | Structural indexing, pending candidates, and coherence |
| [Substitution and Dependency Delivery](type/substitution-inference.md) | Open implementation bindings, environment acquisition, and propagation |
| [Derivation and Strategies](traits/derivation.md) | Named and default derivers, generated-artifact checking |
| [Dynamic Interfaces](traits/dynamic-interfaces.md) | Erased subjects, `Self` results, and dependent environments |

### Code Organization and Build Integration

Code organization defines how packages, umbrella workspaces, directory-mapped modules, dot-separated paths, visibility modifiers, the six built-in packages, and compile-time build configuration fit together inside the `luna` toolchain.

| Document | Coverage |
|----------|----------|
| [Code Organization](code-organization/index.md) | Complete reading roadmap for packages, umbrellas, modules, names, and builds |
| [Sources and Modules](code-organization/modules-and-sources.md) | Directory scanning, file mapping, `mod.fl`, and module attributes |
| [Paths and Shadowing](code-organization/scope-and-paths.md) | Unified namespace, enclosing static containers, package roots, and sequential bindings |
| [Imports and Re-exports](code-organization/imports-and-reexports.md) | Wildcards, aliases, origin identity, cycles, and ambiguity |
| [Visibility](code-organization/visibility.md) | Package-internal default, `private`, `pub`, and public entry points |
| [Built-in Packages](code-organization/builtin-packages.md) | Six built-in packages, preludes, attributes, and build contexts |
| [Configuration and Scripts](code-organization/configuration-and-scripts.md) | Comptime configuration, `luna` scheduling, macro preparation, and generated source |

---

## Eight Architectural Pillars

Flurry's design is organized into eight interacting pillars. Each pillar addresses a specific dimension of systems programming while maintaining clean boundaries with the others.

### 1. Compile-Time Computation (Comptime)

Compile-time computation determines values, types, and program structure before machine code generation. **Normalization** checks definitions at their declaration site against declared operation contracts; **instantiation** substitutes concrete inputs at use sites and continues evaluation and checking.

| Document | Coverage |
|----------|----------|
| [Compile-Time Computation Overview](comptime/index.md) | Mental model and reading roadmap |
| [Normalization and Instantiation](comptime/normalization-and-instantiation.md) | `ordinary` / `loose`, PTC, deferral, query graph, and executor |
| [Comptime Functions, Purity, and Normal Form](comptime/purity-and-normal-form.md) | Compile-time functions, clause parameters, defaults, `pure`, and caching |
| [Checked Comptime Purity (Proposal 0022)](proposal/0022-checked-comptime-purity.md) | Local mutation, tracked inputs and observable behavior across cache hits |
| [Comptime Blocks and `inline` Control Flow](comptime/inlining-comptime-code.md) | Branch checking, compile-time selection, unrolling, and runtime bodies |
| [Cross-Stage Value Passing](comptime/quoting-and-splicing.md) | Splice, proxy types, and `quote` / `lift` boundaries |
| [Independent comptime traits](comptime/the-comptime-phases-of-traits.md) | Declaration kind, execution stage, independent coherence, `Eq` / `Hash`, and `Splice` |
| [Statically Shaped Tensor Addition](comptime/static-shaped-tensors.md) | Case study in shape broadcasting and staged execution |
| [Attribute System](comptime/attribute.md) | Compile-time metadata, objects, and configuration |
| [Attribute Evaluation and Consumption (Proposal 0021)](proposal/0021-attribute-evaluation-and-consumption.md) | Local reflection, checked contracts and shared compiler queries |
| [Compilation Pipeline](compilation/phases.md) | Phase inputs/outputs and implementation boundaries |

### 2. Type System

Flurry separates type values, operational evidence, data representations, and runtime dependencies into well-defined layers. Begin with the [Type System Overview](type/index.md) for the complete reading path across all type-system specifications.

| Document | Coverage |
|----------|----------|
| [Type Values and Identity](type/type-identity.md) | Two levels, declaration identity, type factories, and type relations |
| [Modal Types (Proposal 0017)](proposal/0017-modal-types.md) | Calculus of error, effect, closure and reachability modalities |
| [Type ID (Unstable)](type/type_id.md) | Cross-session/cross-package/cross-version 128-bit Merkle ABI identity and `__flurry_stable_since` |
| [Parameterization and `Any`](type/comptime-gradual-dependent-type.md) | Contextual checking, branch merging, and instance delivery |
| [Propositional Type Constraints (PTC)](type/propositional-constraints/index.md) | 19 atom families, 11 solver modules, composition, and diagnostics |
| [Members and Adaptation](type/receiver-adaptation.md) | Projection sources, receivers, and implicit conversions |
| [Data Declarations](data-structures/index.md) | `struct`, `enum`, `union`, `newtype`, and `typealias` |
| [Error and Effect Rows](type/rows.md) | Unique labels, scoped labels, unification, and routing |
| [Handlers](type/handlers.md) | Error handling, direct return, deep resumption, and forwarding |
| [Runtime Dependencies and Environments](type/runtime-dependent-type.md) | `NodeIndex`, shared environments, and closure qualification |

### 3. Performance and Zero-Cost Abstraction

Begin with the [Resource Management Overview](resource-management/index.md) for the complete reading path covering consumption, copying, reference validity, automatic cleanup, and runtime purity. Static evidence eliminates redundant runtime checks and abstraction overhead while preserving observable program behavior.

| Document | Coverage |
|----------|----------|
| [`Once` / `Clone` / `Copy`](resource-management/once-clone-copy.md) | Affine consumption, explicit cloning, bitwise representation copying, and responsibilities |
| [Moves and Initialization](resource-management/moves-and-initialization.md) | Partial moves, re-initialization, self-references, and result delivery |
| [Drop Elaboration](resource-management/drop-elaboration.md) | Local and aggregate cleanup order, failure paths, and `Drop` environments |
| [Temporaries and Discards](resource-management/temporaries.md) | Full expressions, view lifetime extension, and wildcard patterns |
| [Pointers](resource-management/pointers.md) | Field pointers, sequential aliasing, and access qualification |
| [Reachability](resource-management/reachability.md) | Target identity, generations, content facts, and escape tracking |
| [Memory Views](resource-management/memory-views.md) | Field views, range slices, snapshots, and disjointness evidence |
| [Memory Effects](resource-management/memory-effects.md) | Six memory effects, behavioral upper bounds, and exit states |
| [Contracts and Verification](resource-management/contracts-and-verification.md) | Default inference, checked `assumes`, and `safe` / `verified` interfaces |
| [Runtime Purity](resource-management/runtime-purity.md) | Six layers of purity guarantees, obligations, and optimization preconditions |

### 4. Metaprogramming

Flurry stratifies metaprogramming into three distinct, composable mechanisms with clear architectural roles: **template macros** operate on syntactic token streams within a file; **construction macros** transform structured AST, PEG, token, or raw-text inputs; and **Contextual Modal Type Theory (CMTT)** composes typed expressions, patterns, and match arms inside explicit runtime contexts. Compile-time metadata is carried uniformly through the attribute system.

| Document | Coverage |
|----------|----------|
| [CMTT Overview](cmtt/index.md) | Two-stage, rank-1 contextual code, three code kinds, and reading roadmap |
| [Contexts and Substitution](cmtt/contexts-and-substitution.md) | Default bindings, explicit mappings, identity, and dependencies |
| [Patterns and Quoted Arms](cmtt/patterns-and-arms.md) | Success contexts and rule splicing |
| [`Any` and Code Evidence](cmtt/any-and-code-evidence.md) | Wildcard descriptions, stages, and actual splice evidence |
| [Constructing Finite Programs](cmtt/program-construction.md) | Single-hole composition and automaton generation case study |
| [Template Macros](macro/template-macro.md) | File-local capture, substitution, and grouped expansion |
| [Construction Macros](macro/construction-macro.md) | AST, PEG, token, and raw-text inputs |
| [Attribute System](comptime/attribute.md) | Attribute `Object`, configuration, and inspection |
| [Official Attribute Keys Specification](comptime/official-attribute-keys.md) | `__flurry_*` key naming, registry, and `attrs` wrapper conventions |

### 5. Algebraic Effects

Effect requests, handling capabilities, delimited continuations, and structured async work each establish explicit control contracts. Error results (`!Errors T`) preserve an independent, lightweight representation and propagation ABI rather than forcing exception-style stack unwinding.

| Document | Coverage |
|----------|----------|
| [Algebraic Effects Overview](algebraic-effect-and-delimited-continuation/index.md) | Complete reading roadmap, operations, and result boundaries |
| [Operations and Handling](algebraic-effect-and-delimited-continuation/algebraic-effect.md) | Operation groups, nesting, forwarding, and result contracts |
| [Handling Capabilities](algebraic-effect-and-delimited-continuation/handling-capability.md) | Traits, environments, and `.use` installation |
| [Errors and `catch`](algebraic-effect-and-delimited-continuation/error-handling.md) | Pre/post handling, result delivery, and retry |
| [Direct Passing](algebraic-effect-and-delimited-continuation/direct-passing.md) | Evaluation at installation, implicit supply, and overriding |
| [Multi-Prompt Delimited Continuations](algebraic-effect-and-delimited-continuation/multi-prompt-delimited-continuation.md) | One-shot continuations, tail resumption, escape, and cleanup |
| [Async Algebraic Effects](algebraic-effect-and-delimited-continuation/async-algebraic-effect.md) | Futures, runtimes, and structured exit |
| [Effect ABI](algebraic-effect-and-delimited-continuation/effect-abi.md) | Routing, pooled backends, abort semantics, and FFI boundaries |

→ [concurrency/](concurrency/) (includes design notes in `prompt.fl`)

### 6. Safety Tiers (`safe` · `unsafe` · `verified`)

Flurry organizes verification obligations into three explicit tiers that can coexist in the same codebase with clear cross-boundary contracts: safe-by-default static checking, explicit `unsafe` escape hatches for hardware and FFI boundaries, and `verified` code backed by formal specifications.

| Document | Coverage |
|----------|----------|
| [Safety Tiers](program-verification/safety.md) | Semantics of the three tiers, call boundary rules, and safety philosophy |
| [Program Verification and Structured Program Observation Vision](program-verification/design-vision.md) | OSL + host IIR, gradual verification, RV, and SPO (post-bootstrap vision) |
| [Lean Semantics and OSL Verification Design](program-verification/lean-osl.md) | Finite semantics, gradual verification, and asymptotic cost proofs |
| [Proposal 0014 · Matching μ-Logic Comptime Proof Framework](proposal/0014-comptime-matching-mu-logic.md) | Approved for Phase A; independent replay kernel and reference checker |

### 7. Pipeline Projection

Pipeline projection attributes connect Flurry source declarations to specialized target compilation pipelines (such as GPU kernels or accelerator stages). Source-level type interfaces, typed intrinsic operations, and host-side backend artifacts divide checking and code delivery responsibilities cleanly.

| Document | Coverage |
|----------|----------|
| [Pipeline Projection Overview](pipeline-projection/index.md) | Kernel declarations, explicit launch, and reading roadmap |
| [Projection Declarations and Type Interfaces](pipeline-projection/declarations-and-interfaces.md) | Upfront interfaces, parameter relations, host boundary, and package configuration |
| [Intrinsics and Output Types](pipeline-projection/intrinsics.md) | Open inputs, `.as` output typing, `void`, and rejection cases |
| [Target Validation and Assembly Wrapping](pipeline-projection/target-validation-and-assembly.md) | Helper closure, vector datapaths, target constraints, and optimization |
| [Host Backends and Artifact Delivery](pipeline-projection/backends-and-artifacts.md) | IIR handles, host compilers, diagnostics, and cache restoration |

For general phase inputs, checking rules, and instantiation boundaries, see [Compilation Pipeline](compilation/phases.md).

### 8. Pattern Matching

Patterns unify structural destructuring, bit-vector slicing, range tests, guards, and custom `PatternView` abstractions. Precedence and grouping parentheses determine exact combinator scope across `match`, `if is`, `while is`, `matches`, and function-level `case` dispatch.

→ [control-flow/pattern-matching/index.md](control-flow/pattern-matching/index.md)

---

## Compilation

Elaboration and compile-time evaluation interleave to drive type checking, trait resolution, and instantiation. Intermediate representations retain the types, runtime dependencies, and high-level structure required by downstream verification, optimization, and code generation.

| Document | Coverage |
|----------|----------|
| [Compilation Pipeline](compilation/phases.md) | Phase artifacts, interleaved elaboration and comptime, and IIR boundary |
| [Source Preparation, Parsing, and HIR](compilation/syntax-and-hir.md) | `multi` attribute chains, expression/pattern boundaries, dedicated `take view` nodes |
| [Elaboration and Contextual Checking](compilation/elaboration.md) | Sibling argument flow, rigid parameters, and call plans |
| [Local Dependencies and Suspension](compilation/local-dependencies.md) | Goals, wait tickets, wakeups, failure, and cancellation |
| [Candidate Solving and Commitment](compilation/candidate-solving.md) | Complete indexing, isolated probing, PTC, and execution boundaries |
| [Two-Stage Computation and Freezing](compilation/staging-and-freezing.md) | Interpretation, invocation, residuals, and instance states |
| [Representation of Runtime-Dependent Types](compilation/runtime-dependent-types.md) | Holed type structures, substitution, identity, and environments |
| [Incremental Queries and Diagnostics](compilation/incremental-queries.md) | Query granularity, invalidation, cycles, results, and diagnostic replay |
| [Incremental Acceleration and Language Constraints](compilation/incremental-architecture.md) | Hybrid push-pull, five-stage funnel, `glob import`, two-level orphan rules, and macro boundaries |
| [DOD Layout and Parallelism](compilation/dod-and-parallelism.md) | 64B cache-line SoA, `1+31` handles, isomorphic `mmap` snapshots, and function-level parallelism |
| [FCU Architecture Overview and Roadmap](compilation/fcu-architecture/00-overview-and-roadmap.md) | Replacing `nir::Package`, `SemanticPool`, `Fcu`/`PerThread`/`UnitElab`, `BodyIr`, direct Comptime VM, and 20x acceleration spec |
| [IIR and Code Delivery](compilation/iir-and-codegen.md) | High-level operations, type completion conditions, downstream transforms, and target delivery |
| [Symbol Mangling and Demangling (Proposal)](proposal/0009-symbol-mangling.md) | FL3 link names, monomorphic sharing, cross-package symbol resolution, and ABI conflicts |
| [Native Debug Information and Source Mapping (Proposal)](proposal/0010-debug-information.md) | Line tables, inline origins, variable liveness ranges, shared entry points, and split debug files |
| [Luna Agent CLI, Semantic Queries, and Native MCP (Proposal)](proposal/0011-luna-agent-cli-and-mcp.md) | Structured diagnostics, redesigned `luna test` output, virtual overlays, semantic query/inspect/eval/refactor, and `luna mcp` |
| [Hardware Descriptions and Optimization Costs (Proposal 0018)](proposal/0018-hardware-database.md) | Pure Flurry hardware models, target capabilities, tuning and measurement evidence |
| [Project Configuration and Incremental Builds (Proposal 0019)](proposal/0019-project-configuration-and-incremental-builds.md) | Typed manifests, per-build mounts and cache validation |

---

## Program Synthesis

Flurry's optimization and synthesis layer lifts structured domain operations—bit-vector algebra, ordered pattern matching, statically shaped tensors, and push-style combinator streams—into sound algebraic IRs with verified rewrite laws and deterministic fallback semantics.

| Document | Coverage |
|----------|----------|
| [BitVec Algebra and Program Synthesis](program-synthesis/bitvec-algebra.md) | Fixed-width values, slicing and write-back, conversions, baseline lowering, and equivalence optimizations |
| [Matching Automata and BitVector Synthesis](program-synthesis/matching-automata.md) | Deriving first-event, finite-window, and block-scan automata from ordered matches; boundary between mechanical optimization and posterior search |
| [Tensor Algebra and Static Fusion Synthesis](program-synthesis/tensor-algebra.md) | Static shape algebra, tensor IR, verified fusion rewrite laws (TF-R1..TF-R7), contraction cost model, and `Unknown` fallback |
| [Combinator Algebra and Stream Fusion Synthesis](program-synthesis/combinator-algebra.md) | Push-based `#emit_item` and CMTT stream fusion, combinator rewrite laws (CF-R1..CF-R6), resource conservation, and `Unknown` fallback |

---

## Code Style and Engineering Practices

These guides consolidate recommended Flurry coding idioms, zero-overhead optimization patterns, and package/API design conventions for both built-in libraries and user code.

| Document | Coverage |
|----------|----------|
| [Code Style and High-Performance Engineering Overview](style/index.md) | Core engineering principles and complete reading roadmap |
| [Idiomatic Code Style](style/idiomatic-code.md) | `! { ... }` / `.use(handler)`, guard returns and flattening, `?T` / `!E T` combinators, `do { ... }`, and direct dot-calls |
| [High-Performance and SOTA Optimization Patterns](style/performance-patterns.md) | Register raw cursors, comptime SWAR frames and LUTs, single upfront reservation, speculative SIMD/SWAR fast/slow path isolation, zero-`libc`, and `DecideAllocErr` |
| [API Design and Module Organization](style/api-and-modules.md) | Positional type parameters vs. clause parameters, orthogonal concept separation (Struct vs. Tuple SoA), file splitting, `impl use`, and three-tier ecosystem boundaries |

---

## Reference Material

The following references complement the normative chapters above:

- [Grammar Style](grammar/index.md) — Suffix expressions, prefix types, whitespace disambiguation rules, and naming conventions
- [grammar/syntax](grammar/syntax) — Working grammar production draft
- `prompt.fl` files in topic subdirectories — Design notes and illustrative snippets (non-normative)
- [docs/OLD-2024/](OLD-2024/SUMMARY.md) — Archived 2024 design documents (kept for historical reference; portions are superseded)

### Authority Hierarchy

When consulting multiple documents across the repository, resolve precedence strictly in the following order:

1. **Confirmed author design decisions** and **current normative specification chapters** under `docs/` (excluding `OLD-2024/` and `prompt.fl`).
2. **Approved proposals** under `docs/proposal/` whose scope is explicitly marked active or approved for implementation.
3. **Compiler source code (`luna`) and built-in packages (`library/`):** Reflect the current implementation state rather than defining or narrowing target language semantics.
4. **Historical and non-normative artifacts:** `docs/OLD-2024/`, `prompt.fl` notes, and generated tutorials (`flurry_tutorial/`) serve as background or learning aids and are never authoritative over the specification.

### Specification Maintenance Principle

Flurry's documentation and built-in packages (`builtin`, `meta`, `build`, `attrs`, `std`, `verification`) are written against the **target language design** rather than constrained to temporary compiler gaps. Where a chapter records an explicit implementation boundary (for example, an analysis budget, a fallback to sequential lowering, or an in-progress verification tier), that boundary is labeled distinctly as an implementation scope note rather than a permanent restriction on language semantics.

### Bilingual Mirror Policy

This English specification under `docs/` is the primary authoritative text, paired 1-to-1 with its Simplified Chinese counterpart under `i18n/zh-CN/docs/`. Every substantive chapter begins immediately under its H1 title with a language switcher linking directly to the corresponding translation so readers and auditors can cross-check any section, table, or code example in either language without drift.

### Quick Verification & Tooling Entry Points

Developers working inside the `luna` repository frequently cross-reference the specification with live compiler and library verification commands:

- **Compiler formatting & IDE support:** `luna fmt` formats source according to [Grammar Style](grammar/index.md); `luna lsp` provides semantic diagnostics, hover types, and completion.
- **Built-in sysroot & pattern verification:** `python3 -B development/library_check.py` exercises the six built-in packages (`builtin`, `meta`, `build`, `attrs`, `std`, `verification`) against real sysroot builds rather than isolated mock snippets.
- **Structured diagnostics & agent workflows:** See [Proposal 0011 · Luna Agent CLI and MCP](proposal/0011-luna-agent-cli-and-mcp.md) for JSON diagnostic schemas, semantic queries, and `luna mcp`.

### Directory Map of This Specification

```text
docs/
├── README.md                                   # Documentation hub and roadmaps
├── introduction.md                             # Language vision and core pillars
├── grammar/                                    # Surface syntax style and draft grammar
├── basics/                                     # Lexical rules, literals, operators, primitives
├── control-flow/                               # Basic control flow, pattern matching, BitVec patterns
├── data-structures/                            # Composite data declaration entry point
├── functions/                                  # Calls, clauses, closures, quote fn, templates
├── traits/                                     # Traits, resolution, coherence, derivation, dyn
├── type/                                       # 2LTT, PTC, rows, handlers, runtime-dependent types
├── resource-management/                        # Once/Clone/Copy, moves, drop, pointers, views, purity
├── comptime/                                   # Normalization/instantiation, inline, splicing, attrs
├── cmtt/                                       # Contextual Modal Type Theory staged code
├── macro/                                      # Template macros and construction macros
├── algebraic-effect-and-delimited-continuation/# Effects, direct passing, catch, OSDC ABI, async
├── program-verification/                       # Safety tiers, Lean/OSL, verification vision
├── pipeline-projection/                        # Target projection, intrinsics, host backends
├── compilation/                                # Elaboration, FCU/DOD, incremental queries, IIR
├── program-synthesis/                          # BitVec, matching automata, tensor, combinator IRs
├── code-organization/                          # Packages, modules, imports, visibility, sysroot
├── style/                                      # Idiomatic style, SOTA performance, API design
└── proposal/                                   # Numbered architectural proposals (0001–0023)
```

---

## Navigation Notes and Conventions

When reading across chapters of this specification, keep the following conventions in mind:

1. **Normative vs. illustrative material:** All chapters under `docs/` outside `OLD-2024/` and `prompt.fl` define the intended language specification. Files under `docs/proposal/` record approved or under-review architectural proposals whose status is noted explicitly in each document.
2. **Code example conventions:** All Flurry examples use dot-separated module paths (`std.prelude.*`, `std.io.IoErr`), native optional types (`?T`) and error-qualified types (`!E T` / `![E1, E2] T`), typed attributes (`^attrs.*`), and affine move semantics (`Once`).
3. **Cross-cutting references:** Because Flurry's pillars interact directly—for instance, `comptime` functions producing types checked by PTC, or algebraic effects interacting with drop elaboration and memory effects—each chapter links directly to its sibling specifications rather than duplicating normative rules.
4. **Implementation status:** The authoritative specification records target language semantics rather than temporary compiler limitations. For the current status of the `luna` compiler and built-in sysroot packages, see the repository root [`README.md`](../README.md).

---

## Core Terminology Quick Reference

Several foundational terms recur throughout the chapters above. Keeping their exact Flurry definitions in mind prevents confusion when moving between front-end, type-system, resource, and compiler chapters:

| Term | Meaning in Flurry | Primary Chapter |
|------|-------------------|-----------------|
| **`U₁` / `U₀`** | The compile-time universe (`U₁`, holding types, `comptime` values, normal forms, and attributes) and the runtime universe (`U₀`, holding machine-level values and effects). | [Compile-Time Computation Overview](comptime/index.md) |
| **Splice / Proxy** | Lowering a `U₁` value into `U₀`; types existing in both universes (such as `str` and `Symbol`) splice to their same-named runtime proxy. | [Cross-Stage Value Passing](comptime/quoting-and-splicing.md) |
| **Normalization / Instantiation** | Definition-site symbolic checking against declared contracts (`normalization`) vs. call-site substitution of concrete arguments (`instantiation`). | [Normalization and Instantiation](comptime/normalization-and-instantiation.md) |
| **Normal Form (NF)** | A canonical compile-time type/value head whose body is not unfolded during equality or identity checks (e.g., `Tuple<.Es = Es>`). | [Comptime Functions, Purity, and Normal Form](comptime/purity-and-normal-form.md) |
| **PTC** | Propositional Type Constraints—Flurry's modular solver for type-level propositions, equality, trait bounds, and occurrence typing. | [Propositional Type Constraints (PTC)](type/propositional-constraints/index.md) |
| **`Once` / `Clone` / `Copy`** | Default affine move-once discipline (`Once`), explicit programmatic duplication (`Clone`), and trivial bitwise duplication (`Copy`). | [`Once` / `Clone` / `Copy`](resource-management/once-clone-copy.md) |
| **`separated op`** | One of the seven whitespace-delimited binary operators (`< > + - * / %`) with `0..=4` postfix characters dispatched via `.postfix: str` protocol traits. | [Operators and Suffix Protocols](basics/operators.md) |
| **Take View (`'`)** | Postfix view operator (`expr'id`) projecting specialized semantic perspectives (`'type`, `'bitvec`, `'tag_name`, `'intrinsic`, etc.) without adding keywords. | [Grammar Style](grammar/index.md) |
| **CMTT** | Contextual Modal Type Theory—rank-1 typed code composition `< Ψ \|- R >` with explicit runtime contexts and hygienic substitution. | [CMTT Overview](cmtt/index.md) |
| **Direct Passing** | Effect-handling discipline where handlers supply read-only context or capabilities directly without delimited continuation capture overhead. | [Direct Passing](algebraic-effect-and-delimited-continuation/direct-passing.md) |
| **OSDC** | One-Shot Delimited Continuation—Flurry's zero-TLS continuation and unwinding runtime mechanism. | [Effect ABI](algebraic-effect-and-delimited-continuation/effect-abi.md) |
| **IIR** | Intermediate representation emitted after elaboration and comptime completion, preserving high-level structure for verification, synthesis, and LLVM/target lowering. | [IIR and Code Delivery](compilation/iir-and-codegen.md) |
| **FCU** | Function Compilation Unit—Flurry's fine-grained DOD/parallel compilation unit replacing monolithic package IR passes. | [FCU Architecture Overview](compilation/fcu-architecture/00-overview-and-roadmap.md) |

---

## Complete Architectural Reading Roadmaps

Because systems programmers, library authors, and compiler contributors approach the specification with different goals, the four curated roadmaps below trace the recommended chapter order for each domain.

### Roadmap A: Systems Application Developer

Follow this path to write safe, idiomatic, high-performance Flurry applications using the built-in packages and `std`:

1. [Language Vision and Positioning](introduction.md) — understand Flurry's design principles and safety tiers.
2. [Grammar Style](grammar/index.md), [Lexical Structure](basics/lexical.md), [Literals](basics/literals.md), and [Operators and Suffix Protocols](basics/operators.md) — master Flurry's postfix expressions, prefix types, and whitespace-separated operators.
3. [Primitive Types](basics/primitives.md), [Unit / `null` / `undefined`](basics/unit-null-undefined.md), and [Variable Bindings](resource-management/bindings.md) — learn value representations, `let` / `var`, and local inference.
4. [Basic Control Flow](control-flow/basic.md), [Pattern Matching](control-flow/pattern-matching/index.md), and [BitVector Patterns](control-flow/pattern-matching/bitvec.md) — write expressive, exhaustive branching and bit-level decoders.
5. [Data Declarations](data-structures/index.md) (`struct`, `enum`, `union`, `newtype`) and [Functions and Closures](functions/index.md).
6. [Once / Clone / Copy](resource-management/once-clone-copy.md), [Moves and Initialization](resource-management/moves-and-initialization.md), and [Drop Elaboration](resource-management/drop-elaboration.md) — understand affine ownership and deterministic cleanup.
7. [Errors and `catch`](algebraic-effect-and-delimited-continuation/error-handling.md) and [Algebraic Effects Overview](algebraic-effect-and-delimited-continuation/index.md) — handle recoverable failures and structured side effects.
8. [Code Style and High-Performance Engineering Overview](style/index.md) — apply Flurry's idiomatic patterns and SOTA optimization techniques.

### Roadmap B: Library and Protocol Author

Follow this path when designing generic containers, allocator-parametric APIs, custom traits, or compile-time metaprograms:

1. [Traits and Implementations](traits/index.md), [Implementation Resolution](traits/implementation-resolution.md), and [Derivation and Strategies](traits/derivation.md) — design coherent, composable interfaces.
2. [Compile-Time Computation Overview](comptime/index.md), [Normalization and Instantiation](comptime/normalization-and-instantiation.md), and [Independent comptime traits](comptime/the-comptime-phases-of-traits.md) — build generic libraries checked at definition time.
3. [Parameter Stages and Clauses](functions/comptime_fn.md) and [Runtime Dependencies and Environments](type/runtime-dependent-type.md) — use `quote` runtime-dependent parameters (such as allocator identity) with zero default overhead.
4. [CMTT Overview](cmtt/index.md), [Template Macros](macro/template-macro.md), [Construction Macros](macro/construction-macro.md), and [Attribute System](comptime/attribute.md) — choose the right metaprogramming layer for each task.
5. [Built-in Packages](code-organization/builtin-packages.md), [Visibility](code-organization/visibility.md), and [API Design and Module Organization](style/api-and-modules.md).

### Roadmap C: Verification, Safety, and Purity Engineer

Follow this path when auditing `unsafe` boundaries, specifying contracts, or verifying memory and purity guarantees:

1. [Safety Tiers](program-verification/safety.md) — boundary rules between `safe`, `unsafe`, and `verified`.
2. [Pointers](resource-management/pointers.md), [Reachability](resource-management/reachability.md), [Memory Views](resource-management/memory-views.md), and [Memory Effects](resource-management/memory-effects.md).
3. [Runtime Purity](resource-management/runtime-purity.md) and [Contracts and Verification](resource-management/contracts-and-verification.md).
4. [Propositional Type Constraints (PTC)](type/propositional-constraints/index.md) and [Function Contracts and Effects](functions/contracts-and-effects.md).
5. [Lean Semantics and OSL Verification Design](program-verification/lean-osl.md), [Program Verification Vision](program-verification/design-vision.md), and [Proposal 0014 · Matching μ-Logic](proposal/0014-comptime-matching-mu-logic.md).

### Roadmap D: Compiler, Synthesis, and Backend Contributor

Follow this path when working on `luna`, incremental queries, FCU/DOD parallelism, program synthesis, or pipeline projection:

1. [Compilation Pipeline](compilation/phases.md) and [Source Preparation, Parsing, and HIR](compilation/syntax-and-hir.md).
2. [Elaboration and Contextual Checking](compilation/elaboration.md), [Local Dependencies and Suspension](compilation/local-dependencies.md), and [Candidate Solving and Commitment](compilation/candidate-solving.md).
3. [Two-Stage Computation and Freezing](compilation/staging-and-freezing.md) and [Representation of Runtime-Dependent Types](compilation/runtime-dependent-types.md).
4. [Incremental Queries and Diagnostics](compilation/incremental-queries.md), [Incremental Acceleration](compilation/incremental-architecture.md), [DOD Layout and Parallelism](compilation/dod-and-parallelism.md), and [FCU Architecture Overview](compilation/fcu-architecture/00-overview-and-roadmap.md).
5. [IIR and Code Delivery](compilation/iir-and-codegen.md), [Effect ABI](algebraic-effect-and-delimited-continuation/effect-abi.md), [Pipeline Projection Overview](pipeline-projection/index.md), and the four [Program Synthesis](#program-synthesis) specifications.

---

## Built-In Packages and Ecosystem Overview

Flurry ships with **six built-in sysroot packages** that form the foundation of the language and compiler integration:

| Package | Default Prelude? | Responsibility |
|---------|------------------|----------------|
| `builtin` | Yes (`builtin.prelude`) | Primitive type bindings (`i8`..`usize`, `f32`/`f64`, `bool`, `char`, `void`, `str`, `Symbol`), `Tuple`, `math` intrinsics, `Once`/`Clone`/`Copy`/`Drop`, core operator and pattern protocols, `Iterator` / `IntoIterator` |
| `meta` | Yes (`meta.prelude`) | Compile-time values and collections (`meta.List<T>`), `Type` reflection, `Comptime*` operator and pattern protocols, CMTT helpers |
| `build` | Yes (`build.prelude`) | Compile-time build scripts, target queries, package and artifact configuration |
| `attrs` | Yes (`attrs.prelude`) | Official typed attribute constructors (`^attrs.layout.*`, `^attrs.purity.*`, `^attrs.abi(...)`, `^attrs.effects.*`, etc.) |
| `verification` | Yes (`verification.prelude`) | Specification predicates, outcomes, and verification protocol hooks |
| `std` | **No** (explicit `use std.prelude.*;`) | Runtime collections (`Vec`, `String`, `Slice`, `Box`, `HashMap`), `std.mem` allocator protocols (`DefaultAllocator`, `DecideAllocErr`, `Id`), `std.io`, `std.fmt`, OS and runtime services |

For complete rules on package roots, prelude de-duplication, and `'builtin` binding layers, see [Built-in Packages](code-organization/builtin-packages.md).

---

## Active Architectural Proposals Index

Proposals under `docs/proposal/` document major compiler, ABI, concurrency, verification, and tooling designs that extend or refine the core specification:

| Proposal | Topic |
|----------|-------|
| [0001 · Posterior Superoptimization and Rule Packages](proposal/0001-posterior-superoptimization-and-rule-packages.md) | Extensible rule packages and verified posterior superoptimization |
| [0002 · Meta Runtime Invoke and Layered Execution](proposal/0002-meta-runtime-invoke-and-layered-execution.md) | Layered execution boundaries for metaprogramming |
| [0003 · Pipeline Projection IR and Plugin Architecture](proposal/0003-pipeline-projection-ir-and-plugin-architecture.md) | Projection IR design and compiler plugin interfaces |
| [0004 · Zero-TLS Effect ABI and OSDC Unwinding](proposal/0004-zero-tls-effect-abi-and-osdc-unwinding.md) | Zero-TLS effect routing and one-shot delimited continuation unwinding |
| [0005 · Cooperative Async Control Chain and 1M Concurrency](proposal/0005-cooperative-async-control-chain-and-1m-concurrency.md) | Lightweight cooperative async control chains at high concurrency |
| [0006 · Silver Interruptible Async Control Chains](proposal/0006-silver-interruptible-async-control-chains.md) | Structured interruption and cancellation over async control chains |
| [0007 · BitVec and Matching Automata](proposal/0007-bitvec-and-matching-automata.md) | Automata compilation and bit-vector lowering synthesis |
| [0008 · SIMD Superoptimization](proposal/0008-simd-superoptimization.md) | Vectorized superoptimization over algebraic IRs |
| [0009 · Symbol Mangling](proposal/0009-symbol-mangling.md) | FL3 link names, monomorphic sharing, and ABI conflict detection |
| [0010 · Debug Information](proposal/0010-debug-information.md) | Native debug symbols, inline origins, and split debug files |
| [0011 · Luna Agent CLI and MCP](proposal/0011-luna-agent-cli-and-mcp.md) | Structured diagnostics, semantic queries, virtual overlays, and `luna mcp` |
| [0012 · HO-DOSL NIR Verification](proposal/0012-ho-dosl-nir-verification.md) | Higher-order separation logic verification over NIR |
| [0013 · Pipeline Projection and Native Compilation Stack](proposal/0013-pipeline-projection-and-native-compilation-stack.md) | Native compilation stack integration for pipeline projection |
| [0014 · Comptime Matching μ-Logic](proposal/0014-comptime-matching-mu-logic.md) | Compile-time proof framework with independent replay kernel |
| [0015 · Memory and Concurrency Model](proposal/0015-memory-and-concurrency-model.md) | Discussion draft on runtime memory, threads, and structured tasks |
| [0016 · Reusing Signature Clauses with `template where`](proposal/0016-where-templates.md) | Discussion draft on clause composition, specialization, and renaming |
| [0017 · A Calculus of Modal Types for Flurry](proposal/0017-modal-types.md) | Discussion draft on modal judgments, reductions and interactions |
| [0018 · Hardware Descriptions and Optimization Costs in Flurry](proposal/0018-hardware-database.md) | Discussion draft on hardware data, versioned costs and reproducible optimization decisions |
| [0019 · Flurry Project Configuration and Incremental Builds](proposal/0019-project-configuration-and-incremental-builds.md) | Discussion draft on comptime configuration, build instances and dependency tracking |
| [0020 · Independent Comptime Traits](proposal/0020-independent-comptime-traits.md) | Discussion draft on context-sensitive lookup, builtin protocol identities and migration from two-phase traits |
| [0021 · Attribute Evaluation and Consumption](proposal/0021-attribute-evaluation-and-consumption.md) | Discussion draft on one evaluation per attachment and shared checks across compiler stages |
| [0022 · Checked Purity for Comptime Functions](proposal/0022-checked-comptime-purity.md) | Discussion draft on checked function contracts, task outputs and deterministic reuse |

### Experimental features

| Proposal | Status |
|---|---|
| [0023 · Bounded Cubic Inference and Runtime Refinement Types](proposal/0023-bounded-cubic-inference-and-runtime-refinements.md) | Awaiting author approval · Design only · Disabled |
