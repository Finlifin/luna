# PTC: Propositional Type Constraints

**Languages:** English · [简体中文](../../../i18n/zh-CN/docs/type/propositional-constraints/index.md)

## Introduction

When a compiler type-checks an operation, it must verify that every precondition of that operation holds in the current checking context. Typical preconditions include whether a type exposes a particular field, whether an index stays within bounds, whether a type is fixed-size on the active target, or whether the current scope provides a valid trait implementation.

Flurry's **Propositional Type Constraints (PTC)** represent these preconditions and derived properties as logical propositions and combine facts originating from distinct semantic domains. This propositional architecture draws on the separation of concerns in Satisfiability Modulo Theories (SMT): Boolean reasoning (conjunction, disjunction, negation, branching, and quantifier scoping) is decoupled from domain-specific theory solvers (equality, structural types, integer arithmetic, bitvectors, sequences, rows, traits, and layout). As a result, the type checker can reason uniformly across structural, numeric, row, and implementation constraints—proving properties even when inputs remain symbolic or unknown, while explicitly preserving an `Unknown` status rather than guessing when a proof cannot be completed within the declared fragment and resource budget.

PTC handles **type-level and compile-time propositions** within type checking, normalization, and elaboration. Program state, mutable memory invariants, and runtime resource specifications belong to the program verification layer rather than PTC.

## Syntax

Propositional constraints enter surface Flurry source through contract clauses, refinement types, and pattern-matching predicates:

```text
requires_clause -> requires expr
ensures_clause -> ensures expr
refinement_type -> refines { expr } expr
bool_matches -> expr matches pattern
```

Boolean connectives (`and`, `or`, `not`), comparisons, and quantifiers follow the global expression grammar. Compile-time `assumes` statements, `inline` conditional forms, and phase-dependent checking rules are specified in [Normalization and Instantiation](../../comptime/normalization-and-instantiation.md).

Throughout this chapter and its companion solver specifications, uppercase identifiers (`Γ`, `Q`, `EUF`, `INT`, `BV`), Greek letters, logical arrows, and mathematical operators are **internal specification notation**. They are not Flurry library APIs or surface language syntax.

## Formal Specification

### Preconditions Before Operations; Contracts After Validation

PTC enforces a strict directional flow between preconditions (obligations) and postconditions (available facts):

1. **Structural and member access**: Before accessing a field, tuple slot, or variant payload, the context must supply valid structural information and applicable access evidence.
2. **Function invocation**: Before a call is accepted, every `requires` precondition of the callee must be discharged (or legitimately deferred under phase-specific rules).
3. **Result contracts**: Only after a call is well-formed and legally checked may the caller add the callee's `ensures` postconditions to the local fact context `Γ`.

PTC admits **only facts backed by well-defined language semantics**:

- Valid declarations and nominal/structural definitions;
- Already-established `requires` preconditions in scope;
- Language-defined structural and layout laws;
- Validated trait implementation evidence;
- Admissible branch conditions extracted by occurrence typing;
- Legitimate `ensures` guarantees from checked calls.

A property that lacks a language-level semantic definition never acquires meaning merely because a solver data structure can store or assert it.

#### Distinction Between Executable `bool` and Extractable Facts

An ordinary compile-time `bool` expression can execute during comptime evaluation, yet it is **not** automatically extractable into a stable logical fact for symbolic reasoning. An `inline if` or `if` condition whose predicate cannot be lowered into admissible PTC formulas executes normally when concrete, but does not synthesize new type-level facts in its branches.

### The Four Query Outcomes

Let `Γ` denote the set of currently active facts in scope and `Q` denote the target proposition to prove. Every PTC query produces one of four distinct outcomes:

| Outcome | Meaning | Operational Consequence |
|---|---|---|
| `Entailed` | `Γ` logically implies `Q`, supported by a sound proof derivation | The checking context may rely on `Q` and proceed with the guarded operation |
| `NotEntailed` | There exists a validated source-semantics counterexample satisfying `Γ` while falsifying `Q` | The current premises are insufficient to guarantee `Q`; report a failure or retain obligation only where phase rules allow |
| `Unknown` | Neither a sound proof nor a validated counterexample was completed within the declared capability fragment and resource budget | Reject or defer strictly according to phase rules (`ordinary` vs. `loose`) |
| `IllFormed` | The target `Q` or a required observation violates its domain or well-formedness preconditions | Diagnose and repair the malformed operation immediately; never treat it as an ordinary Boolean truth value |

#### Critical Semantic Boundaries of the Four Outcomes

- **`NotEntailed` is not a proof of `not Q`**: `NotEntailed` proves only that `Γ` does not force `Q` to hold for *all* permitted inputs. For instance, if an abstract type parameter `T` has a field `x` for some instantiations and lacks it for others, a counterexample shows only that the current premises do not guarantee `x`'s presence—not that `T` can never have `x`.
- **`Unknown` is a checking status, not a third truth value**: Logical propositions remain two-valued in their semantics. `Unknown` reports a solver boundary (unsupported theory fragment, unvalidated abstract model, or exhausted budget). Mandatory checks in `ordinary` mode cannot pass on `Unknown`. Whether `loose` checking may defer an obligation until instantiation is governed strictly by the phase rules in [Normalization and Instantiation](../../comptime/normalization-and-instantiation.md).
- **`assumes` enforcement**: `assumes` statements execute at instantiation/comptime verification time. If an `assumes` condition evaluates to false (or fails to hold), compilation fails with a compile-time error.
- **`IllFormed` takes precedence over truth values**: Asking an out-of-domain question—such as querying runtime layout size for an inapplicable comptime-only type, or referencing a field whose existence is not established—must report `IllFormed` rather than silently collapsing to `false` or `NotEntailed`.

### Interaction with Checking Phases (`ordinary`, `loose`, and `assumes`)

How a PTC query outcome affects compilation depends on the active checking mode and construct:

| Query Outcome | `ordinary` Checking (Definition Site) | `loose` Checking (`comptime` Functions) | Concrete Instantiation / `assumes` |
|---|---|---|---|
| `Entailed` | Accepted; proof recorded and downstream `ensures` admitted | Accepted; no deferred obligation created | Accepted |
| `NotEntailed` | Compile-time error with validated counterexample | May defer obligation only if instantiation-time inputs can still satisfy it; violating concrete instance is rejected | Compile-time error |
| `Unknown` | Compile-time error reporting unsupported fragment or budget exhaustion | May retain structured residual obligation until concrete instantiation per phase rules | Compile-time error unless concrete evaluation discharges the obligation |
| `IllFormed` | Immediate compile-time error (domain or precondition violation) | Immediate compile-time error (never deferred as a benign residual) | Immediate compile-time error |

This table reflects two foundational invariants:

1. **No silent promotion of `Unknown` to `Entailed`**: Neither `ordinary` nor `loose` mode ever treats an unproved residual as a completed proof.
2. **Strict gate on delivery**: Even when `loose` checking defers an obligation at a `comptime` function's definition site, no concrete specialization or runtime artifact depending on that obligation may be delivered until every deferred check succeeds.

### Three-Tier Capability Commitment

PTC organizes its expressive surface into three cleanly separated tiers:

| Tier | Mechanism | Role and Decidability Boundary |
|---|---|---|
| **Tier 1: Core Atom Catalog** | Fixed set of internal atom schemas (`A01`–`A19`) | Defines the minimal, audited semantic relations manipulated directly by theory solvers (see [Atoms Catalog](atoms.md)) |
| **Tier 2: Public Predicates** | Built-in and standard type/shape/layout queries (e.g., `Type.predicates.is_tuple`) | Expand into combinations of Tier 1 atoms and observation terms without adding ad-hoc solver primitives |
| **Tier 3: User Predicates** | `comptime predicate` definitions | Enter PTC through a controlled, pure executable entry point; may be unfolded, matched against facts, or executed on concrete inputs |

Having a finite core catalog does **not** imply that all user programs are decidable.

#### Baseline Complete Fragment vs. Residual-Preserving Fragment

- **Baseline guaranteed capabilities**:
  - Propositional Boolean combinations (conjunction, disjunction, negation, implication);
  - Audited congruence closure over semantic equality (`EUF`);
  - Defined structural laws for closed nominal and composite types;
  - Mathematical integer difference logic (`a - b <= c`, single-variable bounds, strict-to-nonstrict integer adjustments).
- **Capabilities that may preserve residuals (`Unknown`)**:
  - General nonlinear integer arithmetic and unbounded linear integer search;
  - Recursive user `predicate` definitions;
  - Sequences of unknown/symbolic length and general concatenation equations;
  - Cross-theory combinations outside finite-domain or bridgeable fragments.

Every conforming compiler implementation must document its supported decision fragments and deterministic resource bounds so that diagnostics and proof outcomes remain reproducible across runs and platforms.

## Examples

### Discharging Symbolic Preconditions Without Concrete Values

The following example computes a checked compile-time index and passes the resulting constant to runtime output. Type-checking `next_checked_index` must discharge both preconditions of `checked_index` symbolically:

```flurry
pure comptime fn checked_index(index: Integer, length: Integer) -> Integer
where requires 0 <= index and index < length
{
    index
}

pure comptime fn next_checked_index(index: Integer, length: Integer) -> Integer
where requires 0 <= index and index + 1 < length
{
    checked_index(index + 1, length)
}

test {
    const INDEX: usize = next_checked_index(2, 4).as(usize);
    println("index: {}", INDEX);
}
```

Output: `index: 3`.

When checking the body of `next_checked_index`:

1. The context `Γ` contains `0 <= index` and `index + 1 < length`.
2. Calling `checked_index(index + 1, length)` generates two obligations: `0 <= index + 1` and `index + 1 < length`.
3. Integer difference reasoning derives `0 <= index + 1` from `0 <= index`; `index + 1 < length` matches an existing premise directly.
4. Both goals return `Entailed` without ever needing to know that `index` will later be instantiated to `2`.

### Counterexample (`NotEntailed`) vs. Valid Concrete Instantiation

Removing the caller's upper-bound precondition illustrates the distinction between `NotEntailed` at definition time and failure at concrete instantiation:

```flurry
pure comptime fn missing_upper_bound(index: Integer, length: Integer) -> Integer
where requires 0 <= index
{
    checked_index(index + 1, length)
}
```

At definition time, PTC cannot prove that the internal call is valid for all permitted inputs. The assignment `index = 3, length = 4` satisfies `0 <= index` while violating `index + 1 < length` (`4 < 4` is false), providing a valid source-semantics counterexample (`NotEntailed`).

Because `missing_upper_bound` is a `comptime` function, `loose` checking may defer the unproved obligation to instantiation sites—but no instance violating the precondition may ever be delivered:

```flurry
comptime {
    assumes missing_upper_bound(2, 4) == 3;
}
```

The instantiation `missing_upper_bound(2, 4)` discharges the deferred obligation (`0 <= 3` and `3 < 4`) and succeeds. In contrast, calling `missing_upper_bound(3, 4)` fails at compile time:

```flurry
-- Rejected at compile time: violates checked_index precondition (3 + 1 < 4 is false)
comptime {
    assumes missing_upper_bound(3, 4) == 4;
}
```

The definition-time counterexample proves that the stated precondition is too weak for universal validity; it does *not* claim that every concrete call must fail.

### Nonlinear Arithmetic and `Unknown` Residuals

Now consider a property outside the linear/difference integer fragment:

```flurry
pure comptime fn square_within(value: Integer, limit: Integer) -> bool {
    value * value < limit
}

comptime {
    assumes square_within(3, 16);
}
```

With concrete inputs (`3` and `16`), evaluation directly produces `true`. For a symbolic `value`, however, general nonlinear arithmetic lies outside the baseline complete fragment. Even when a nonlinear proposition holds for all integers (so no counterexample exists), an `ordinary` function cannot rely on `Unknown` to pass mandatory checking:

```flurry
pure comptime fn require_nonneg_square(value: Integer) -> Integer
where requires 0 <= value * value
{
    value
}

-- Rejected in ordinary checking: 0 <= value * value is nonlinear (no counterexample exists,
-- yet the baseline linear/difference fragment reports Unknown rather than Entailed).
fn unproved_nonlinear(comptime value: Integer) -> usize {
    require_nonneg_square(value).as(usize)
}
```

The solver uses all available facts and reports `Unknown` (never `NotEntailed`, because no integer violates `0 <= value * value`), and **never** treats incompleteness of the baseline fragment as a proof that the proposition is false—nor promotes `Unknown` to `Entailed` in `ordinary` mode.

### Preconditions Required Before Observation (`IllFormed`)

Querying a property outside its defined domain produces `IllFormed` rather than `NotEntailed`:

```flurry
-- Rejected as IllFormed: Type is a comptime-only type without a runtime storage size
comptime {
    assumes Type.size_of(Type) == 8usize;
}
```

Because `Type` is not a runtime-representable value type, `Type.size_of(Type)` fails its domain precondition before numerical equality is even evaluated.

### Chaining `requires` and `ensures` Across Pure Helpers

Result contracts (`ensures`) become part of `Γ` only after the call's own `requires` preconditions are checked:

```flurry
pure comptime fn clamp_index(index: Integer, length: Integer) -> result: Integer
where requires 0 < length,
      ensures 0 <= result and result < length
{
    inline if index < 0 {
        0
    } else {
        inline if index >= length {
            length - 1
        } else {
            index
        }
    }
}

pure comptime fn safe_read_slot(raw: Integer, length: Integer) -> Integer
where requires 0 < length
{
    let bounded = clamp_index(raw, length);
    checked_index(bounded, length)
}
```

Checking `safe_read_slot` follows a strict three-step flow:

1. Prove `clamp_index`'s precondition `0 < length` from `safe_read_slot`'s own `requires 0 < length` (`Entailed`).
2. Admit `clamp_index`'s postcondition `0 <= bounded and bounded < length` into `Γ`.
3. Discharge `checked_index(bounded, length)`'s precondition directly from those newly admitted facts (`Entailed`).

## Design Comparison with Other Systems Languages

- **Rust**: Uses trait bounds (`where T: Trait`) and const-generic expressions to constrain generic items. See [Rust Trait Bounds](https://doc.rust-lang.org/reference/trait-bounds.html).
- **C++**: Uses `requires` clauses, concepts, and `static_assert` for template constraint checking.
- **Zig**: Uses compile-time execution (`comptime`) and `@compileError` assertions evaluated upon instantiation.
- **C**: Relies on `_Static_assert` and explicit preprocessor or runtime checks.

Flurry's PTC integrates these constraint styles into a single propositional framework with four explicitly specified query outcomes (`Entailed`, `NotEntailed`, `Unknown`, `IllFormed`), modular theory solvers, and phase-aware discharge rules. The acceptance boundary of any other compiler's constraint checker is not a specification for PTC. For a broader cross-language perspective on the type system, see the [Type System Overview](../index.md).

## Runtime Implementation Guidance

- **Zero runtime solver requirement**: PTC operates purely at compile time. Static proofs are erased prior to code generation and require no runtime constraint engine.
- **Preserve operational evidence**: Erasing a proof must never erase the operational artifacts needed at runtime—such as trait method dispatch targets, closure or runtime-dependent environments, layout offsets, or effect handler routes.
- **Controlled concrete verification**: When a contract permits concrete compile-time execution for verification, only instances whose verification succeeds may be delivered to code generation. Verification must run strictly at the point defined by phase contracts; speculative branches inside the solver must never execute side-effecting source code.

## Compiler Implementation Guidance

A clean separation of internal data structures keeps the solver auditable, backtrackable, and modular:

| Component | Responsibility and Stored Information |
|---|---|
| **Term** | Logical sort, semantic identity, arguments, dependency set, and applicable observations |
| **Atom** | Core schema kind (`A01`–`A19`), operand terms, and well-formedness preconditions |
| **Formula** | Boolean combinations (`and`, `or`, `not`, implication) and quantifier bindings |
| **Operational Evidence** | Resolved member origin, signature, receiver adaptation, layout plan, or effect route |
| **Query** | Active context `Γ`, goal `Q`, checking phase, target configuration, semantic world, and deterministic budget |
| **Explanation** | Supporting premises, inference rule citations, validated counterexample witness, or structured residual |

### Reading Order for the PTC Specification

Read the remaining chapters of this specification in order:

1. [PTC Atoms and Properties Catalog](atoms.md) — defines the 19 core atom schemas, observation terms, and domain boundaries.
2. [PTC Theory Solvers](theory-solvers.md) — specifies the internal algorithms and invariants for all 10 theory modules and the quantifier layer.
3. [PTC Combination, Proof, and Diagnostics](solver-protocol.md) — defines the CDCL(T) coordination loop, cross-theory model validation, caching, and diagnostic classification.
4. [Occurrence Typing and Branch Facts](occurrence-typing.md) — specifies path-sensitive fact extraction, activation guards, and join-point merging.

These specifications work together as a single sound checking architecture; implementing one table in isolation without the surrounding protocol invariants does not guarantee soundness.
