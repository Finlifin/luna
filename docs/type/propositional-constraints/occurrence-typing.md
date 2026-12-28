# Occurrence Typing and Branch Facts

**Languages:** English · [简体中文](../../../i18n/zh-CN/docs/type/propositional-constraints/occurrence-typing.md)

## Introduction

A single variable or type parameter can carry different known properties along different control-flow paths. After a successful pattern match or a checked branch condition, the code inside that branch may rely on the facts established by the test; once control leaves the branch, those path-local facts cannot persist unconditionally.

In Flurry, **type joining** and **fact joining** are handled separately: the result type of a branching expression may join to a common type (or `Any`), while every operation inside each arm still requires sound proof evidence valid along its own path. This path-sensitive refinement model draws on *occurrence typing* (also known as flow-sensitive typing, systematized by Typed Racket), enabling control-flow checks to refine type and constraint knowledge without requiring redundant type declarations or casts.

## Syntax

The primary branch-fact entry points combine Boolean pattern predicates and conditional statements:

```text
bool_matches -> expr matches pattern
if_statement -> if expr block (else (block | if_statement))?
```

These productions cover the Boolean condition fragment. Complete conditional, pattern-conditional (`if ... is ... do`), and compile-time branching (`inline if`) syntax is specified in [Basic Control Flow](../../control-flow/basic.md) and [Inlining Comptime Code](../../comptime/inlining-comptime-code.md).

## Formal Specification

### Admissible Conditions and Fact Extraction

When control branches on a condition `C`:

- **Extractable conditions**: If `C` lowers into admissible PTC formulas (such as pattern matches, equality/inequality tests on types or compile-time values, integer comparisons, or admissible `comptime predicate` calls), the true branch receives the positive fact `C` and the false branch receives the negative fact `not C`.
- **Pattern bindings**: A successful pattern match contributes both the logical matching fact (`Matches(d, x, p)`) and the resulting local bindings for that branch. A failed pattern branch introduces the negated fact (`not Matches(d, x, p)`) and **never** introduces bindings from the failed pattern.
- **Opaque `comptime bool` expressions**: An arbitrary compile-time `bool` expression does not automatically yield extractable type-level facts. If the compiler cannot extract a sound logical formula from `C`, both branches are checked without synthesizing speculative facts from `C`.

### Lexical Scope, Activation Guards, and Join Points

Every branch fact is tagged with:

1. The inspected subject's semantic identity;
2. Any newly introduced bindings;
3. The lexical/control-flow scope in which the fact was established.

When multiple control-flow paths merge at a join point:

- Only conclusions entailed by **every reachable predecessor** may survive past the join point.
- If branch A establishes that `T` has field `x` while branch B establishes no such fact, code after the join point cannot unconditionally access `x`.
- Conversely, if branch A proves a conclusion `P` via one derivation and branch B proves the *same* conclusion `P` via a different derivation, `P` holds across the join even though the syntactic fact sets of the two branches differ.

### Boundary with Mutable Runtime State

Occurrence typing in PTC does **not** automatically track arbitrary mutable runtime state into type-level refinements. Whether a fact about a runtime object remains valid after a mutation, alias write, or effectful call is governed by Flurry's resource-management and program-verification contracts rather than implicit PTC branch propagation.

## Examples

### Type Pattern Matching Introduces Scoped Bindings and Constraints

Matching on a type parameter in an `inline if ... is do` expression binds `length` and refines the element type strictly inside the matching arm:

```flurry
pure comptime fn word_array_length(T: Type) -> ?usize {
    inline if T is do {
        Array<'u32, length> => length,
        _ => null,
    }
}

test {
    word_array_length(Array<u32, 3>) match {
        length? => println("length: {}", length),
        null => println("not a word array"),
    }

    word_array_length(Array<f32, 3>) match {
        length? => println("length: {}", length),
        null => println("not a word array"),
    }
}
```

Output:

```text
length: 3
not a word array
```

The binding `length` exists exclusively in the `Array<'u32, length>` arm; appearing in a match arm never promotes `length` to a function-wide binding, nor does the fallback `_` arm inherit the `u32` element-type fact.

### Numeric Conditions Refine Preconditions Without Leaking Across Branches

The next example shows how numeric branch conditions discharge downstream preconditions locally while preserving soundness after the join:

```flurry
pure comptime fn checked_positive(value: Integer) -> Integer
where requires 0 < value
{
    value
}

pure comptime fn positive_or_one(value: Integer) -> Integer {
    inline if value > 0 {
        checked_positive(value)
    } else {
        checked_positive(1)
    }
}

test {
    const FIRST: usize = positive_or_one(7).as(usize);
    const SECOND: usize = positive_or_one(-2).as(usize);
    println("positive values: {}, {}", FIRST, SECOND);
}
```

Output: `positive values: 7, 1`.

Trace of the proof obligations inside `positive_or_one`:

| Branch | Active Branch Fact | Precondition of `checked_positive(...)` | Proof Basis |
|---|---|---|---|
| Then branch | `value > 0` | `0 < value` | Directly entailed by branch condition |
| Else branch | `not (value > 0)` (i.e., `value <= 0`) | `0 < 1` | Directly entailed by concrete literal `1` |
| After join | Neither `value > 0` nor `value <= 0` exclusively | Return value is positive, but `value` itself is unconstrained | Input `-2` remains a valid call |

Both branches return a positive integer, yet after the `inline if` joins, the solver **must not** conclude that the input parameter `value` is positive—`positive_or_one(-2)` is a legal call.

### Rejected Cases: Fact Leakage and Non-Extractable Conditions

#### 1. Branch Fact Must Not Leak Into Sibling Branch

```flurry
pure comptime fn leaked_else(value: Integer) -> Integer {
    inline if value > 0 {
        checked_positive(value)
    } else {
        -- Rejected: in the else branch, value <= 0; the then-branch fact (value > 0) is inactive
        checked_positive(value)
    }
}
```

Here the `else` branch has `value <= 0`, so `0 < value` fails (`NotEntailed` with counterexample `value = 0`). Keeping bindings and facts scoped together prevents facts learned inside the `then` branch from polluting the `else` branch.

#### 2. Post-Join Access Without Common Support

```flurry
pure comptime fn post_join_unproved(value: Integer) -> Integer {
    let _ = inline if value > 0 {
        checked_positive(value)
    } else {
        checked_positive(1)
    };
    -- Rejected: value > 0 holds only on one predecessor, not across the join
    checked_positive(value)
}
```

Even though the `inline if` expression produced a positive result on both paths, `value > 0` was established only in the first predecessor and is unavailable after the join.

#### 3. Same Conclusion Supported by Distinct Proofs

```flurry
pure comptime fn clamp_positive(value: Integer) -> result: Integer
where ensures 0 < result
{
    inline if value > 0 {
        checked_positive(value)
    } else {
        checked_positive(1)
    }
}
```

Here the postcondition `0 < result` is valid across the join because every reachable predecessor independently entails `0 < result` (by `value > 0` in the `then` arm and by `0 < 1` in the `else` arm), even though the two arms do not share identical syntactic premise sets.

## Design Comparison with Other Systems Languages

- **Rust**: Pattern matching (`match`, `if let`) introduces scoped bindings within arms, without general propositional fact extraction across arbitrary type/value predicates. See [Rust Patterns](https://doc.rust-lang.org/reference/patterns.html).
- **C / C++**: Conditional statements and `if constexpr` select control paths and discarded template branches, without a unified propositional solver extracting branch facts.
- **Zig**: Evaluates `comptime` conditionals directly during instantiation rather than extracting symbolic branch facts into a definition-time theorem prover.

Flurry combines scoped pattern bindings with PTC fact extraction on admissible conditions, while keeping ordinary runtime Boolean tests cleanly separated from arbitrary mutable-state refinement.

## Runtime Implementation Guidance

- **Control-flow fidelity**: Static path facts may be erased after checking or leveraged for sound lowering optimizations, provided every optimization corresponds to actual control flow executed at runtime.
- **No cross-path speculation**: A local assumption valid only inside a compile-time-pruned or sibling branch must never be applied to optimize a different runtime branch.

## Compiler Implementation Guidance

### Activation Guards and Backtracking

1. **Entering a branch**: Allocate a fresh **activation guard** `g` in the solver, attach all newly extracted facts and pattern bindings under `g`, and push a decision/scope frame.
2. **Checking the branch body**: Any conflict clause learned while `g` is active retains `g` as a guard literal (`g => learned_clause`).
3. **Exiting the branch**: Pop the scope frame and deactivate `g`. Deactivating `g` disables all branch-local assumptions and guarded clauses without forcing the solver to discard globally valid lemmas learned at outer levels.
4. **Backtracking consistency**: Restoring the parent environment must roll back **all** participating theory solvers (`EUF`, `TYPE`, `INT`, `SEQ`, `ROW`, `BV`, `TRAIT`, `LAYOUT`, `PRED`) together.

### Join-Point Semantics and Unreachable Arms

- **Semantic join, not syntactic intersection**: At a join point, retain conclusions provably entailed by all reachable predecessors rather than intersecting raw syntactic fact lists. Distinct proof trees can establish the same shared conclusion.
- **Unreachable paths**: A predecessor branch may be excluded from a join *only* when the solver has a sound proof of unreachability (i.e., the predecessor's path condition is provably inconsistent with `Γ`). An `Unknown` status never marks a path unreachable.
- **Cache keying**: Fact and query caches must include subject identity and active guard/scope identity so that cached results never escape their defining branch.

### Acceptance Criteria

Verification of occurrence typing must cover at least:

- Positive and negative branch extraction;
- Nested pattern bindings and shadowed/scoped names;
- Non-extractable `comptime bool` conditions (must not synthesize spurious facts);
- Distinct proofs supporting a shared post-join conclusion;
- Strict prevention of local fact leakage across sibling branches or past join points.
