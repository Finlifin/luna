# PTC Theory Solvers

**Languages:** English · [简体中文](../../../i18n/zh-CN/docs/type/propositional-constraints/theory-solvers.md)

## Introduction

Different semantic domains require fundamentally different reasoning algorithms. Integer bounds naturally map to weighted shortest-path graphs; type equality relies on nominal identity and congruence closure; rows require tracking open tails and scoped occurrence order; fixed-width bit patterns operate on masks and finite Boolean circuits.

In PTC, each theory solver interprets **only** the semantic domain assigned to it. The modules collaborate under the [combination protocol](solver-protocol.md) following the Nelson-Oppen paradigm of modular theory combination: each solver maintains its own soundness invariants and exchanges facts only through disciplined, sort-preserving equalities and explicit semantic bridges. Sharing an equality table never implies that arbitrary cross-theory combinations are decidable.

## Syntax

This chapter uses internal mathematical notation to specify solver algorithms and introduces no new Flurry grammar productions. Surface-level constraints use the predicates, `requires`/`ensures` clauses, `assumes`, and Boolean expressions defined in the [PTC Overview](index.md).

## Formal Specification

### Complete Baseline Fragments vs. Sound Incomplete Fragments

PTC divides theory capabilities into two clearly documented classes:

- **Complete baseline fragments**: Propositional Boolean combinations, audited congruence closure (`EUF`), closed structural laws (`TYPE`), and mathematical integer difference logic (`INT`). Within these fragments, the solver guarantees a definitive `Entailed` or `NotEntailed` answer (within budget).
- **Sound, residual-preserving fragments**: General linear/nonlinear integer arithmetic, symbolic sequence equations, open rows, guarded bit patterns, recursive executable predicates, and quantified formulas. Every extended operation must explicitly state its preconditions, covered fragment, and residual conditions.

### Universal Module Soundness Rules

Three invariants bind every theory module without exception:

1. **No silence-as-model**: Failing to detect a local conflict never constitutes a complete source-language counterexample model.
2. **No exhaustion-as-falsity**: Hitting a resource budget returns `Unknown` (residual), never `false` or `NotEntailed`.
3. **Explicit cross-domain bridges**: Facts cross between distinct semantic domains only through preconditioned, language-defined bridge rules—never through ad-hoc coercion of internal representations.

## Examples

### Combining Structural Head Matching, Element Equality, and Length (`MATCH` + `TYPE` + `EUF` + `INT`)

The following compile-time query inspects an `Array` type's preserved head, compares its element type, and checks its length:

```flurry
pure comptime fn has_four_words(T: Type) -> bool {
    inline if T is do {
        Array<'u32, length> => length == 4,
        _ => false,
    }
}

comptime {
    assumes has_four_words(Array<u32, 4>);
    assumes not has_four_words(Array<u32, 8>);
    assumes not has_four_words(Array<f32, 4>);
}
```

Checking progresses across three coordinated steps:

1. `MATCH` / `TYPE` observes the preserved `Array` normal-form head and extracts its two arguments.
2. `EUF` compares the element type against `u32` (rejecting `Array<f32, 4>`).
3. `INT` / `EUF` compares the bound `length` against `4` (accepting `Array<u32, 4>` and rejecting `Array<u32, 8>`).

An implementation must never collapse these steps into a single ad-hoc classification rule such as "an array is four words."

### Mathematical Integer Difference Reasoning (`INT`)

Integer bounds are checked independently in the mathematical integer domain:

```flurry
pure comptime fn checked_index(index: Integer, length: Integer) -> Integer
where requires 0 <= index and index < length
{
    index
}

pure comptime fn advance(index: Integer, length: Integer) -> Integer
where requires 0 <= index and index + 1 < length
{
    checked_index(index + 1, length)
}

test {
    const NEXT: usize = advance(2, 5).as(usize);
    println("next: {}", NEXT);
}
```

Output: `next: 3`.

Inside `advance`, `INT` encodes the strict inequality `index + 1 < length` as the mathematical integer difference edge `(index + 1) - length <= -1` (i.e., `index - length <= -2`), then proves both `0 <= index + 1` and `index + 1 < length`. All terms here are unbounded mathematical `Integer` values; applying the same arithmetic deductions to fixed-width machine integers (`u32`, `usize`) that may wrap or trap requires an explicit overflow/bridge contract.

### Fixed-Width Bit Patterns (`BV` + `MATCH`)

Fixed-width bitvector patterns feed directly into the `BV` solver:

```flurry
fn is_control_byte(value: u8) -> bool {
    value'bitvec match {
        0b1110 (_: u4) => true,
        _ => false,
    }
}

test {
    println("control: {}", is_control_byte(0xe3));
    println("control: {}", is_control_byte(0xd3));
}
```

Output:

```text
control: true
control: false
```

The fixed upper four bits (`0b1110`, mask `0xF0`, value `0xE0`) determine the accepted bit set; the lower four wildcard bits do not participate in discrimination. Enum mutual-exclusion and exhaustiveness checks reuse the same fixed-bit mask algebra at compile time, while this runtime function still inspects its runtime parameter `value`.

### Summary of Cross-Module Collaborations

| Program Information Needed | Primary Collaborating Modules |
|---|---|
| `Array` head shape, parameter bindings, element type equality | `MATCH`, `TYPE`, `EUF` |
| Array/list lengths and index bounds | `INT`; concrete sequence observations validated by `SEQ` |
| Type representation, size, alignment, and pointer width | `LAYOUT`, `TYPE` |
| Acceptance, mutual exclusion, and coverage of fixed bit patterns | `BV`, `MATCH`, Boolean layer |
| Error propagation and effect handler entry routing | `ROW` plus operational routing evidence |

Complete domain-specific examples for layout, instruction encoding, and rows appear in [Type Reflection and Layout](../reflection-and-layout.md), [Fixed-Width Enum Example](../user-defined-types/fixed-width-enum-example.md#examples), and [Error Rows and Effect Rows](../rows.md).

## Design Comparison with Other Systems Languages

C and C++ provide `_Static_assert`/`static_assert` and `constexpr` evaluation; Rust provides trait solving and const evaluation; Zig provides compile-time execution. This chapter specifies the internal modular theory-solver architecture inside Flurry's PTC engine, which has no one-to-one surface equivalent in those languages. For surface-level constraint comparisons, see the [PTC Overview](index.md#design-comparison-with-other-systems-languages).

## Runtime Implementation Guidance

- **Proof erasure vs. lowering deliverables**: Static proofs produced by theory solvers are erased before code generation. By contrast, concrete artifacts computed alongside proofs—layout plans, resolved associated items, trait method origins, and effect handler routes—must be forwarded intact to lowering and code generation.
- **No unauthorized runtime checks**: Any runtime validation check emitted into generated code must originate from the source operation's own contract. A theory solver must never synthesize an extra runtime check that narrows or alters the source program's permitted behavior.

## Compiler Implementation Guidance

The ten core theory modules and the quantifier layer are specified below.

### 1. `EUF`: Equality and Audited Congruence

- **Inputs**: Positive and negative `A01` (`Eq`) literals and registered congruence-eligible terms.
- **Core data structures**: Backtrackable union-find (disjoint-set forest), term signature table, and proof/explanation forest.
- **Algorithm**:
  1. On `a = b`, merge the equivalence classes of `a` and `b` and record the justifying literal in the explanation forest.
  2. Recompute canonical argument signatures for all affected parent terms; merge parent terms that share the same head, equivalent canonical argument classes, and an audited congruence contract.
  3. Check active disequalities (`x != y`): if both endpoints now share a class, traverse the explanation forest to build a minimal equality-chain conflict clause.
  4. Notify sibling theory modules of newly derived shared equalities within the same sort.
  5. On backtracking, restore all class merges, signature table entries, and explanation edges atomically.
- **Soundness boundaries**:
  - Only **audited logical equalities** enter `EUF`. Compatibility with `Any`, arbitrary user-overloaded `==` methods, and IEEE-754 floating-point equality (`NaN != NaN`, `-0.0 == +0.0`) must **never** be installed as `EUF` equivalence rules.
  - `f(a) = f(b)` does **not** imply `a = b` unless `f` is explicitly certified as an injective constructor in the applicable domain.
  - **Normal-form heads do not unfold**: A normal-form application participates via its preserved head and arguments, never by unfolding its function body to manufacture equalities. Even if `Identity<T>` returns `T`, normalized IR never supplies `Identity<T> == T`; purity annotations, concrete arguments, and `typealias` definitions never authorize merging `Identity<T>` with `T`.
- **Complexity & backtracking note**: Union-find yields near-constant amortized lookup; full step cost also includes parent-list revisits and explanation traversal. Never use non-backtrackable path compression—use union-by-rank/size without destructive compression, or log every compressed parent pointer on the undo trail.
- **Concrete non-unfolding boundary**:

```flurry
pure comptime fn Identity<T: Type> -> Type {
    T
}

-- Rejected: Identity<u32> preserves its normal-form head; EUF never unfolds
-- Identity's body to equate Identity<u32> with u32.
comptime {
    assumes Identity<u32> == u32;
}
```

By contrast, `Identity<Word> == Identity<u32>` (where `typealias Word = u32`) **is** entailed by congruence closure: `Word == u32` in `EUF`, both terms share the preserved head `Identity`, and `Identity` obeys congruence over equal arguments.

- **Worked `EUF` congruence conflict trace**:
  Suppose `Γ` asserts `Eq(Type, A, B)` and `Eq(Type, Array<A, 4>, Array<B, 4>)` is negated as `not Eq(Type, Array<A, 4>, Array<B, 4>)`:
  1. `EUF` merges `A` and `B` with justification edge `e1: A = B`.
  2. Re-indexing parent signatures maps `Array<A, 4>` and `Array<B, 4>` to the same canonical signature `(Array, rep(A), 4)`.
  3. `EUF` merges `Array<A, 4>` and `Array<B, 4>` with congruence edge `e2: cong(Array, [e1, refl(4)])`.
  4. Checking active disequalities detects `Array<A, 4>` and `Array<B, 4>` in the same equivalence class and emits the minimal conflict clause `not (A = B) or (Array<A, 4> = Array<B, 4>)`.
  5. Conversely, asserting `Eq(Type, f(a), f(b))` for an arbitrary user `comptime fn f` never merges `a` and `b`, because `f` is not certified injective.

- **Audited equality admissibility matrix**:

| Relation | Admitted Into `EUF`? | Rationale |
|---|---|---|
| Transparent `typealias` (`Word == u32`) | Yes | Identical semantic type identity |
| Nominal distinctness (`RegisterId != u32`) | Yes (as disequality) | Distinct nominal declarations |
| `Any` compatibility (`T ≈ Any`) | **No** | Non-transitive; would unsoundly collapse arbitrary types |
| IEEE-754 floating-point `==` | **No** | Non-reflexive (`NaN != NaN`) and collapses signed zeros (`-0.0 == +0.0`) |
| User-defined `Eq` trait method | **No** | Arbitrary runtime/comptime implementation; not certified logical identity |
| Unfolding normal-form head body | **No** | Normal-form heads preserve identity by language specification |

### 2. `TYPE`: Classification, Qualifiers, and Structural Observations

- **Inputs**: `A02` (`Kind`), `A03` (`InUniverse`), `A04` (`Qualified`), `A05` (`HasSlot`), and type equalities. Structural descriptions may be complete (closed nominal/composite types) or partial (constrained abstract parameters).
- **Algorithm**:
  1. Validate observation applicability: struct fields, enum variants, tuple positions, and function parameters are distinct selector kinds and cannot be conflated.
  2. Derive positive classifications and concrete slot information from canonical type descriptors.
  3. Derive definite absence (`not HasSlot`) **only** from complete, closed descriptions; open or unknown types stay residual.
  4. Apply only formally defined category inclusions and mutual exclusions; never flatten multi-axial classifications into a single disjoint enum.
  5. Normalize qualifiers (`?T`, `!E T`, `#E T`, `%c T`) according to their own laws and hand qualifier payloads to their respective theories (`ROW` for error/effect rows; closure contexts are **never** handed to `ROW` as unordered sets).
- **Soundness boundaries**:
  - Structural existence (`HasSlot`) does not imply visibility, accessibility, or unambiguous member resolution; actual member operations check visibility and resolution separately.
  - Querying a field's type requires prior establishment of `HasSlot` and observation legality; an illegal observation must never become an unconstrained free term.
- **Complexity**: Indexed by name and position on finite structures, single slot lookup is $O(\log n)$ or amortized $O(1)$; materializing complete field metadata is $O(n)$ in the number of fields.
- **Selector discipline table**:

| Selector Kind | Applies To | Example Observation Term | Invalid Cross-Application (`IllFormed`) |
|---|---|---|---|
| Named struct field | `struct`, struct variant | `field_type(T, .x)` | Applying field selector to bare `Tuple<u32, u32>` |
| Positional tuple index | `Tuple<...>` | `tuple_elem(T, 0)` | Applying tuple index to nominal `struct Point { x: i32, y: i32 }` |
| Enum variant selector | `enum` | `variant_payload(T, .some)` | Applying variant selector to `union` or `struct` |
| Function parameter slot | `fn(...) -> ...` | `param_type(F, 1)` | Applying parameter slot to a non-function type |

### 3. `MATCH` / `REL`: Pattern Matching and Type Relations

- **Inputs**: `A06` (`HasHeadShape`), `A07` (`Matches`), `A08` (`Compatible`), and `A09` (`Subtype`).
- **Algorithm**:
  1. Perform structural matching against known canonical shapes.
  2. Produce scoped local bindings for pattern binder positions and emit relation checks for pinned/quoted expressions (e.g., `'u32`).
  3. Dispatch length, element, and bit-pattern sub-obligations to `SEQ`, `INT`, and `BV`.
  4. On success, return bindings together with proof justification; on failure, return exclusion evidence; on insufficient information, preserve the original pattern as residual.
  5. Apply only language-defined rules for `Compatible` and `Subtype`—never add general transitivity to `Compatible` (so `A ≈ Any` and `Any ≈ B` never merge `A` and `B`) and never synthesize automatic variance/covariance rules for `Subtype`.
- **Soundness boundary**: `HasHeadShape` observes a preserved normal-form object's syntactic/semantic origin head. Semantic type equality transfers type properties, but does not automatically transfer constructor origin; arbitrary pure type factories are not free injective constructors.
- **Anti-transitivity check for `Compatible` (`A08`)**:
  - `Compatible(Type, u32, Any)` holds and `Compatible(Type, Any, bool)` holds, yet `Compatible(Type, u32, bool)` is **false**. `REL` must never pass `Compatible` facts into `EUF` or compute their transitive closure.
  - Likewise, `Subtype(A, B)` (`A09`) is strictly antisymmetric/directional and never generated from implicit value conversions (such as widening an integer or injecting `T` into `?T`).

### 4. `TRAIT`: Trait Implementation Evidence

- **Inputs**: `A10` (`Implements(x, t, world)`). Identity includes the subject `x`, the complete trait application `t`, and the active implementation environment `world`.
- **Positive facts**: Originate either from active `where` / `requires` premises in scope or from an applicable `impl` verified by [Implementation Resolution](../../traits/implementation-resolution.md). Associated-item observations carry the chosen `impl` origin and parameter substitution; two associated items are never equated merely by sharing a name.
- **Negative facts**: Proving `not Implements(x, t, world)` requires a complete, valid proof excluding the entire candidate space. When type parameters are unknown, `world` is incomplete, or a candidate's preconditions remain unresolved, the absence of a currently succeeding candidate does **not** prove non-implementation.
- **Architectural boundaries**:
  - `TRAIT` consumes decisions from [Implementation Resolution](../../traits/implementation-resolution.md) and [Coherence](../../traits/coherence.md); it never invents its own overlap precedence or orphan rules.
  - Encountering a recursive goal repeats requires proper cycle/coinduction control and must never automatically count as success.
  - Every cached `TRAIT` result must key on both `world` and active premise assumptions.
- **Candidate-space outcome table**:

| Resolution State in `world` | `TRAIT` Solver Verdict | Operational Evidence Returned |
|---|---|---|
| Matching `where` / `requires` premise in scope | `Implements` (`Entailed`) | Local bound dictionary/witness reference |
| Unique applicable `impl` whose preconditions discharge | `Implements` (`Entailed`) | Resolved `impl` origin + concrete substitution map |
| Complete candidate space exhausted, every candidate provably excluded | `not Implements` | Complete candidate-exclusion explanation |
| Candidate precondition unresolved, `world` incomplete, or parameter symbolic | Residual (`Unknown`) | Missing premise or open candidate summary |
| Ambiguous overlapping candidates | Compile-time resolution error | Conflicting `impl` spans from resolution |

### 5. `LAYOUT`: Representation and Fixed-Size Predicates

- **Inputs**: `A11` (`NotSized(T, target)`), type representation descriptors, and preconditioned `size_of` / `align_of` / `offset_of` observation terms.
- **Dependency graph and cycle detection**:
  - Build the representation dependency graph: by-value fields depend on their field types' representations; pointer types (`*T`) depend only on target pointer representation, **not** on the pointee `T`'s full layout.
  - Detect direct and indirect by-value recursion cycles. An illegal by-value cycle is `IllFormed`—never classified as `NotSized`.
- **Three-way representation state table**:

| Representation State | Semantic Interpretation |
|---|---|
| Fixed representation, symbolic/unknown parameters | Retain symbolic layout terms; do **not** conclude `NotSized` |
| Size depends on runtime value information | `NotSized(T, target)` holds within the applicable domain |
| Representation inapplicable (e.g., comptime-only) or illegal (e.g., value cycle) | Report domain / layout precondition error (`IllFormed`) |

- **Complexity & caching**: Traversing a fixed dependency graph is $O(V + E)$ (excluding arithmetic or comptime type evaluation). Cross-target caches must key on `target`, and any change to dependent objects or layout attributes invalidates cached layout entries.
- **Worked layout-cycle vs. pointer-indirection contrast**:

```flurry
-- Valid: *Node depends only on target pointer layout, breaking any by-value cycle
struct Node {
    value: u32,
    next: ?*Node,
}

-- Rejected (IllFormed, NOT NotSized): direct by-value self-recursion has no finite layout
struct InfiniteNode {
    value: u32,
    next: InfiniteNode,
}
```

In `Node`, the dependency edge from `Node` to `*Node` terminates at the target pointer width (`usize`), so `Node` has a valid fixed-size layout. In `InfiniteNode`, the dependency graph contains a by-value cycle `InfiniteNode -> InfiniteNode`, which `LAYOUT` diagnoses immediately as `IllFormed`.

### 6. `INT`: Difference Logic, Linear Integer Arithmetic, and Congruence

- **Domain separation**: `INT` reasons over unbounded mathematical integers (`Integer`), which never overflow. Fixed-width machine integers enter `INT` only through explicit, contract-verified bridges.
- **Baseline difference logic fragment**:
  - Encode each difference constraint $a - b \le c$ as a directed edge $b \to a$ of weight $c$, using a dedicated zero vertex $z_0$ for single-variable bounds ($a \le c \iff a - z_0 \le c$, $b \ge c \iff z_0 - b \le -c$).
  - Strict inequalities on integers adjust exactly by 1 ($a < b \iff a - b \le -1$).
  - Propagate bounds with an explainable shortest-path algorithm; any negative-weight cycle produces a minimal unsatisfiability explanation. Full Bellman-Ford baseline runs in $O(VE)$, and integer edge weights guarantee integer solutions when feasible.
- **General linear integer fragment**:
  - Normalize expressions to sums of terms with integer coefficients; multiplication linearizes only when at least one factor is a known constant.
  - Solve an exact rational LP relaxation first: rational infeasibility soundly proves integer infeasibility. If the rational relaxation is feasible, check integrality; for any fractional assignment $x = r$, introduce sound branch disjunctions ($x \le \lfloor r \rfloor \lor x \ge \lceil r \rceil$) combined with valid integer cutting planes.
  - Exhausting budget returns `Unknown`; naive branch-and-bound does not guarantee termination.
- **Modular congruence (`A13`)**:
  - For a known positive constant modulus $m > 0$, $a \equiv r \pmod m$ lowers to $a - r = m \cdot k$ with fresh integer witness $k$.
  - Negating a congruence must exclude *all* integer witnesses (i.e., $a \not\equiv r \pmod m$), never just a single arbitrarily chosen $k$.
  - Unknown or non-positive moduli are outside `A13`'s domain (`IllFormed` or residual).
- **Unsupported/bridged operations**: Division, remainder, bit shifts, and overflow semantics must follow the source operation's contract; backend totalization (such as defining `x / 0 = 0` internally) must never make an illegal source operation valid. Nonlinear integer arithmetic executes on concrete inputs or remains residual; floating-point arithmetic is **never** lowered directly to real arithmetic.
- **Worked difference-graph & integrality examples**:
  - *Negative cycle proof*: Given `0 <= i`, `i + 1 < n`, and negated goal `0 > i + 1` (i.e., `i <= -2`), the difference edges are `z0 -> i` (weight `0` for `-i <= 0`) and `i -> z0` (weight `-2` for `i <= -2`). The cycle `z0 -> i -> z0` has total weight `-2 < 0`, yielding an immediate minimal conflict explaining `0 <= i + 1`.
  - *Rational vs. integer boundary*: Given `2 * x == 1` over `Integer`, the rational LP relaxation finds `x = 1/2`. `INT` detects that `1/2` is non-integral and splits on `x <= 0 or x >= 1`: both branches contradict `2 * x == 1`, proving unsatisfiability over `Integer` without ever leaking `1/2` as a counterexample.
  - *Modular congruence example*: `a ≡ 0 (mod 4)` and `a ≡ 2 (mod 4)` lower to `a = 4 * k1` and `a - 2 = 4 * k2`, yielding `4 * (k1 - k2) = 2`, which has no integer solution (`2 * (k1 - k2) = 1`), producing a sound integer conflict.
- **Arithmetic domain separation table**:

| Numeric Type | Solver Module | Overflow Semantics | Bridge to `INT`? |
|---|---|---|---|
| `Integer` (comptime mathematical integer) | `INT` | Never overflows | Native domain |
| `u8`..`u128`, `i8`..`i128`, `usize`, `isize` | `BV` (fixed width) | Defined by operation contract (trap/wrap/checked) | Only via explicit, contract-verified range bridge |
| `f16`, `bf16`, `f32`, `f64` | Not `INT` | IEEE-754 rounding, `NaN`, `±Inf` | Never lowered directly to mathematical real arithmetic |

### 7. `SEQ`: Finite Sequences and Tensor Shapes

- **Inputs**: Concrete lists/tuples, lengths, bounded indexing, head/tail projections, defined concatenations, and sequence equalities.
- **Algorithm**:
  1. Compare concrete sequences by length first, then elementwise.
  2. Require proof of non-emptiness (for `head`/`tail`) or index bounds (for `get(i)`) *before* forming the observation term.
  3. Register preconditioned length and element contracts; never use an operation's postcondition to prove its own precondition circularly.
  4. When sequence length is known and within budget, expand equality elementwise; expand disequality into a disjunction stating at least one position differs.
  5. Leave symbolic lengths, general concatenation equations (`xs ++ ys == zs`), and unrestricted extensionality as residuals.
- **Complexity & shape predicates**: Concrete list comparison is $O(n)$. An unknown-length sequence is never assumed complete merely because finitely many elements have been inspected. Domain-specific shape predicates (such as `broadcastable`) enter via `PRED` and expand solely from their definitions or contracts—the function name itself grants no special built-in proof power.
- **Sequence fragment summary**:

| Sequence Query Shape | Solver Handling | Result |
|---|---|---|
| Concrete lists `[u8, u16] == [u8, u16]` | Length check + elementwise `Eq` | Decided (`Entailed` / `NotEntailed`) |
| Known length `len(xs) == 2` and `xs[0] == a` | Bounded elementwise expansion within budget | Decided within budget |
| `head(xs)` without `0 < len(xs)` | Precondition failure | `IllFormed` (or unresolved precondition obligation) |
| Symbolic concatenation `xs ++ ys == zs` with unknown lengths | Preserved as residual | `Unknown` unless discharged by auxiliary length/element premises |

### 8. `ROW`: Unique Error Rows and Scoped Effect Rows

Complete algorithms for `A16`–`A18`, row equality, splitting, and embedding are specified in [Error Rows and Effect Rows](../rows.md). Key invariants enforced by `ROW`:

- **Error rows** have unique labels; strict extension carries explicit `lacks` evidence.
- **Effect rows** preserve occurrence order for duplicate labels; two different labels commute *only* when proven unequal.
- Unknown label identities are never hashed into permanently distinct keys.
- Call-site inference metavariables are kept strictly separate from definition-site rigid parameters; the unifier must never assign a rigid parameter.
- A Boolean `RowContains` or `RowSubset` fact never replaces operational occurrence-routing evidence for effects.
- Occurs checks and shared-tail guards together ensure only finite rows are admitted.

#### Comparison of Error-Row vs. Scoped Effect-Row Invariants in `ROW`

| Property | Error Rows (`!E T`) | Scoped Effect Rows (`#E T`) |
|---|---|---|
| Duplicate labels | Collapsed / unique (`lacks` enforced on strict extension) | Preserved in occurrence order (`#[a, a]` != `#[a]`) |
| Commutativity of `a` and `b` | Commutes freely (set semantics) | Commutes **only** when `a != b` is provably entailed |
| `A17` (`RowSubset`) | Valid inclusion relation | **Not** used for general effect embedding |
| `A18` (`RowDisjoint`) | Valid disjointness relation | **Not** used to determine handler layering |
| Operational artifact | Discriminant/payload remapping | Concrete occurrence-index handler route |

#### Rigid Parameters vs. Inference Metavariables in `ROW`

Consider checking a polymorphic function signature `fn forward(x: !AuthErr !R u32) -> !NetErr !R u32 where R: Type.vars.ErrorRow` (with distinct concrete error types `AuthErr` and `NetErr`):

- At the **definition site**, `R` is a **rigid parameter**—the `ROW` solver must never instantiate `R` to make `AuthErr` equal `NetErr` or to hide a missing `lacks` proof.
- At a **call site**, an unannotated row tail `?r` is an **inference metavariable** that the unifier may solve against concrete argument rows, subject to occurs checks (preventing cyclic tails such as `?r = !Err !?r`) and shared-tail guards.

### 9. `BV`: Fixed-Width Bitvectors and Pattern Sets

- **Inputs**: `A14` (`BVUnsignedLe`), `A15` (`BVSignedLe`), equal-width bitvector equalities, and fixed-width bit pattern matching. Width $w$ must be a known positive integer; legal value domains (e.g., `base_type` inhabitants) and user `if` guards are tracked separately.
- **Pure-mask fast path**:
  - Represent each pure bit-mask pattern by a same-width `(mask, value)` pair with unconstrained bits cleared in `value` (`value = value AND mask`).
  - Two pure masks `(m1, v1)` and `(m2, v2)` are mutually exclusive if and only if:

```text
((v1 XOR v2) AND (m1 AND m2)) != 0
```

  - *(Mathematical bit operations above are specification notation, not Flurry syntax.)*
  - Whenever an arm carries an additional user guard, mask compatibility does **not** prove non-empty pattern intersection; mask disjointness still soundly proves full-pattern disjointness.
- **Bit-blasting for general fixed-width queries**:
  - Admissible fixed-width operations may be bit-blasted into Boolean circuits: **overlap** queries whether any bitstring in the legal domain satisfies two patterns simultaneously; **coverage** queries whether any legal bitstring matches none of the patterns.
  - Every query must conjoin the legal encoding domain of the underlying `base_type` (for example, valid Unicode scalar values for `char`, or valid variants for a nested discrete enum).
- **Complexity & boundaries**: Single mask comparison is $O(w)$; naive pairwise overlap checking across $p$ patterns is $O(p^2 w)$. Bit-blasted SAT costs are budgeted separately—fixed width does not guarantee cheap solving. Unknown widths, arbitrary predicate guards, and cross-element binary stream parsing lie outside the complete `BV` fragment. See [SMT-LIB FixedSizeBitVectors](https://smt-lib.org/theories-FixedSizeBitVectors.shtml).
- **Worked pure-mask check**:
  - Pattern 1 (`0b1110xxxx`): `m1 = 0xF0`, `v1 = 0xE0`.
  - Pattern 2 (`0b1101xxxx`): `m2 = 0xF0`, `v2 = 0xD0`.
  - `((0xE0 XOR 0xD0) AND (0xF0 AND 0xF0)) = 0x30 != 0` $\implies$ **mutually exclusive**.
  - Pattern 3 (`0b11xx0001`): `m3 = 0xCF`, `v3 = 0xC1`.
  - `((0xE0 XOR 0xC1) AND (0xF0 AND 0xCF)) = (0x21 AND 0xC0) = 0x00` $\implies$ **masks overlap** (e.g., `0b1110_0001` matches both Pattern 1 and Pattern 3).
- **Guard interaction matrix for `BV` pattern queries**:

| Mask Comparison Result | Additional User Guard Present? | Mutual Exclusion Verdict | Intersection Verdict |
|---|---|---|---|
| Masks disjoint (`!= 0`) | No | `Entailed` (mutually exclusive) | Empty intersection |
| Masks disjoint (`!= 0`) | Yes | `Entailed` (guards can only shrink matched set) | Empty intersection |
| Masks compatible (`== 0`) | No | `NotEntailed` (concrete overlapping bitstring witness) | Non-empty intersection |
| Masks compatible (`== 0`) | Yes | `Unknown` unless guard itself is analyzed | Cannot assert non-empty intersection from mask alone |

### 10. `PRED`: Executable Propositions

- **Inputs**: `A19` (`PredicateCall(def, args, deps)`). Identity combines the predicate definition `def`, bound arguments `args`, and semantic dependencies `deps`. Identical semantic inputs denote the same proposition; arbitrary stateful runtime `bool` expressions never acquire this identity.
- **Resolution pipeline**:
  1. Match against active positive and negative facts in `Γ`.
  2. When preconditions hold, unfold the predicate according to its admissible definition or contract into core PTC formulas.
  3. Translate only supported operations within the predicate body; leave unsupported subexpressions uninterpreted.
  4. When permitted by checking phase and all inputs are concrete, execute the source predicate.
  5. Stop and preserve a residual whenever recursion, loops, or term creation exceed deterministic budgets.
- **Soundness boundaries**:
  - A `pure` annotation does **not** prove termination for the solver.
  - Being executable at comptime does **not** imply automatic SMT translatability.
  - Speculative SAT search branches must **never** execute impure source operations.
  - Defining a user `comptime predicate` never registers unproved algebraic axioms.
- **Unfolding vs. execution decision table**:

| Input State | Supported Body Fragment | `PRED` Action |
|---|---|---|
| Exact call already in `Γ` | Any | Discharge immediately from active fact (`Entailed` / conflict) |
| Symbolic arguments, unfolding budget available | Admissible PTC fragment | Unfold one step into core atoms (`INT`, `EUF`, `TYPE`, etc.) |
| Concrete arguments in authorized comptime phase | Executable Flurry code | Evaluate source predicate concretely |
| Recursive call depth or term count exceeds budget | Any | Stop unfolding and return structured residual (`Unknown`) |

### 11. Quantifier Layer

Quantifiers (`forall`, `exists`) live at the formula layer and introduce no new core atom schemas:

| Quantifier Scenario | Normative Rule |
|---|---|
| **Completely known finite domain** | Expand `forall` to a finite conjunction and `exists` to a finite disjunction; over an empty domain, `forall` is `true` and `exists` is `false` |
| **Universal goal (`forall x. P(x)`)** | Prove by introducing a fresh arbitrary (Skolem/eigen) parameter; never select only convenient concrete instances |
| **Existential goal (`exists x. P(x)`)** | Supply and validate a concrete or legal symbolic witness; failing to locate a witness is `Unknown`, not `false` |
| **Universal premise (`forall x. P(x)`)** | Instantiate legally while preserving preconditions and lexical scope guards |
| **Negation** | Dualize quantifiers accurately (`not (forall x. P)` $\leftrightarrow$ `exists x. not P`, `not (exists x. P)` $\leftrightarrow$ `forall x. not P`) while maintaining witness dependencies |
| **Budget exhaustion** | Preserve uncovered instantiations and the original quantified formula as residual |

#### Closed-World Fallacy Guard

The finite set of types that happen to appear in the current compilation unit is **never** the universe `Type`. Finite instantiation over observed types can never prove a universal claim over all `Type` inhabitants. Trigger/E-matching heuristics may guide instantiation search, but they never substitute for a sound proof and must never allow Skolem witnesses to escape their defining scope.

#### Worked Quantifier Reasoning Examples

- **Valid finite-domain universal**: Over `enum Bit { zero, one }`, `forall b: Bit. P(b)` expands exhaustively to `P(.zero) and P(.one)`. Proving both conjuncts yields `Entailed`.
- **Valid open-domain universal**: To prove `forall x: Integer. (0 <= x) => (0 <= x + 1)`, the quantifier layer introduces a fresh arbitrary constant `x_sk: Integer`, assumes `0 <= x_sk`, and proves `0 <= x_sk + 1` in `INT` without inspecting any concrete integer value.
- **Valid existential witness**: To prove `exists k: Integer. 4 * k == 12`, the solver supplies witness `k = 3`, checks `4 * 3 == 12` in `INT`, and validates that `3` is a genuine `Integer` inhabitant (`Entailed`).
- **Residual existential when witness search stalls**: For `exists x: Integer. x * x + x == n` with symbolic `n`, failing to synthesize a witness returns `Unknown`—never `NotEntailed` unless a proof shows no integer root exists (e.g., `x * x == 3`, proved unsatisfiable by ruling out `x <= 1` and `x >= 2`).
- **Invalid closed-world shortcut**: Checking that `u8`, `u16`, and `u32` all satisfy `Type.size_of(T) <= 4` does **not** prove `forall T: Type. Type.size_of(T) <= 4`—both because larger runtime types (`u64`) exist and because comptime-only types (`Type`) violate `size_of`'s domain precondition.
- **Quantifier negation duality check**: Negating `forall x: Integer. P(x)` produces `exists x: Integer. not P(x)`, which during refutation introduces a fresh witness constant `x_w` satisfying `not P(x_w)`. Any dependent inner universal inside `P` preserves its dependency on `x_w` so Skolemization never swaps quantifier alternation order (`forall x. exists y` vs. `exists y. forall x`).

### Worked Multi-Theory Negative Example: Why Separate Theories Cannot Fake Soundness Alone

Consider a type-checking query combining `TYPE`, `LAYOUT`, `INT`, and `BV` over a fixed-width pattern enum:

```flurry
^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
enum SmallOp {
    zero: 0b0000_0000,
    high: 0b1 (payload: u7),
}

pure comptime fn check_small_op() -> bool {
    Type.size_of(SmallOp) == 1usize
}

comptime {
    assumes check_small_op();
}
```

Checking this declaration exercises four modules in strict sequence:

1. **`TYPE`** verifies that `SmallOp` is a closed nominal `enum` with `base_type(u8)` and `discrete_tag`, classifying `zero` as a unit variant (singleton value set, no bindings) and `high` as a struct variant (`{ payload: u7 }`).
2. **`BV`** validates that each pattern sums to exactly `8` bits and discharges pairwise mutual exclusion via mask check (`((0x00 XOR 0x80) AND (0xFF AND 0x80)) = 0x80 != 0`).
3. **`LAYOUT`** confirms `SmallOp` has no by-value recursion cycle and derives `Type.size_of(SmallOp) == Type.size_of(u8) == 1usize` on the active target.
4. **`INT` / `EUF`** discharges the equality `1 == 1` in `assumes check_small_op()`.

If any single stage fails—for example, if `high` had width `9` bits or collided with `zero`—the offending theory reports the exact root cause (`IllFormed` width violation or `NotEntailed` overlap witness) before downstream layout queries ever execute.

### Summary of Module Decidability and Complexity Profiles

| Module | Baseline Decided Fragment | Typical Core Complexity | Primary Residual Triggers |
|---|---|---|---|
| `EUF` | Ground equalities & audited congruence | Near-$O(\alpha(n))$ lookup + parent revisit | Uninterpreted functions in candidate `SAT` models |
| `TYPE` | Closed nominal/composite structures | $O(1)$–$O(\log n)$ per slot lookup | Open/abstract type parameters |
| `MATCH`/`REL` | Ground/known-head patterns | Linear in pattern AST size | Unknown normal-form heads, general guards |
| `TRAIT` | Concrete `world` & finite non-cyclic impls | Resolution search bounded by depth | Unknown type args, incomplete `world`, recursive cycles |
| `LAYOUT` | Ground fixed-size types on known `target` | $O(V + E)$ dependency graph walk | Symbolic generic parameters |
| `INT` | Mathematical integer difference logic | $O(VE)$ Bellman-Ford baseline | Nonlinear arithmetic, deep integer branch-and-bound |
| `SEQ` | Concrete sequences & bounded known lengths | $O(n)$ concrete comparison | Symbolic lengths, general concatenation equations |
| `ROW` | Closed rows & known label inequalities | Linear in row length | Symbolic label equality, open row tails |
| `BV` | Pure fixed-width masks & small bit-blast | $O(w)$ per mask pair; $O(p^2 w)$ pairwise | Unknown widths, user guards, large SAT bit-blasts |
| `PRED` | Non-recursive admissible definitions & concrete calls | Bounded by unfolding/execution budget | Recursive predicates, unsupported body ops |
| Quantifiers | Completely known finite domains | Exponential in domain product if expanded | Infinite domains (`Type`, `Integer`), budget caps |

### Cross-Module Integration Checklist

When integrating all ten theory modules and the quantifier layer into the compiler's PTC engine, verify every boundary interaction below:

1. **Backtracking uniformity**: Pushing and popping a Boolean decision level restores undo trails in `EUF`, `TYPE`, `MATCH`/`REL`, `TRAIT`, `LAYOUT`, `INT`, `SEQ`, `ROW`, `BV`, and `PRED` atomically; no module may retain stale side-table state across a backtrack.
2. **Sort-disciplined equality exchange**: `EUF` broadcasts derived equalities strictly within the same logical sort (`Type`, `Integer`, `BV<w>`, `Row`, `Symbol`); cross-sort bridges (such as `size_of` producing an `Integer` from a `Type`) flow exclusively through preconditioned observation terms.
3. **Precondition-first term construction**: `TYPE` (`field_type`), `LAYOUT` (`size_of`, `align_of`, `offset_of`), `SEQ` (`head`, `tail`, `get`), and `TRAIT` (associated type projections) check their domain preconditions *before* registering the observation term in `EUF`, ensuring `IllFormed` queries never enter the equivalence graph as unconstrained symbols.
4. **Evidence co-delivery**: Whenever `MATCH`, `TRAIT`, `LAYOUT`, or `ROW` succeeds, the solver attaches its concrete operational artifact (pattern bindings, `impl` origin + substitution, layout offsets, or occurrence-routing map) so downstream IR lowering never re-runs ad-hoc resolution that could diverge from PTC.
5. **Exact finite-domain lifting**: For `BV`, bounded discrete enums, and closed `ensures` disjunctions, finite-domain completeness constraints are exported to the Boolean layer before declaring a joint model valid—preventing spurious `NotEntailed` reports caused by incomplete local views.
6. **Reproducible failure classification**: Every module tags residuals with the exact cause (unsupported fragment, missing premise, open symbol, or specific budget counter) so diagnostics stay deterministic and actionable.

### Worked Cross-Theory Negative Case: Unbridged Machine Arithmetic

To illustrate why `INT` and `BV` remain strictly separated without an explicit contract bridge:

```flurry
-- Rejected: u8 addition is fixed-width machine arithmetic (not unbounded Integer).
-- INT's difference-logic proof for mathematical integers does not transfer automatically
-- without a contract certifying no wrap/overflow on u8.
pure comptime fn require_greater(a: Integer, b: Integer) -> Integer
where requires a > b
{
    a
}
```

If a caller tries to pass fixed-width `u8` arithmetic directly into a mathematical `Integer` bound without an explicit range bridge (proving `x < 255u8` so `x + 1u8` neither traps nor wraps), `INT` refuses to import the `BV` equation `y = x + 1` as an unbounded integer edge. Keeping domains explicit prevents modular wraparound (`255u8 + 1u8 == 0u8`) from turning a sound mathematical proof into a runtime soundness bug.
