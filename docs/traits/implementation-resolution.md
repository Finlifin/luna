# Implementation Resolution and Structural Indexing

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/traits/implementation-resolution.md)

## Overview

When multiple implementations of the same trait could apply to a query, a language must resolve the winner deterministically without relying on fragile heuristics such as source declaration order or ad-hoc priority annotations. Flurry selects implementations using **structural specificity**: the more concrete normalized type structure exposed by an implementation's head, the higher its priority.

A single interface can therefore provide a general implementation for an entire type family while simultaneously offering specialized implementations for more refined structural shapes. Resolution splits responsibilities cleanly:

- **Structural specificity** ranks competing implementations based strictly on exposed normalized type structure.
- **`requires` clauses** govern **applicability**, never priority.

Adding more `requires` constraints never makes an implementation more specific, and finding an applicable low-specificity implementation never authorizes the compiler to commit before ruling out every potentially applicable higher-specificity candidate.

## Syntax

```text
impl_trait_def -> comptime? unsafe? final? impl not? expr for expr clauses? { (assoc_decl | definition | statement)* }
impl_def -> comptime? impl expr clauses? { (definition | statement)* }
requires_clause -> requires expr
normal_form_head_application -> expr<argument*>
```

## Formal Definition

### Matching, Normal-Form Subjects, and Applicability

An implementation query consists of four components:

1. A **subject type** (normalized to its legal observable form);
2. A **complete trait instance** (declaration identity plus semantic arguments, some of which may still be inference variables);
3. A **required phase** (`runtime` or `comptime`);
4. The **legal implementation environment** (visible implementation world plus local generic bounds).

Resolution matches each candidate implementation's head against the query's known structure, then checks parameter relations and `requires` clauses. Quantified parameters belonging to the enclosing generic definition remain **rigid** (cannot be unified arbitrarily), whereas fresh inference variables created for the current query may be solved.

Matching observes only legal normalized forms and established type relations. Ordinary compile-time type factories are evaluated to their actual results; the compiler never treats an ordinary function name appearing in an implementation head as an invertible, injective type constructor.

#### Normal-Form Subjects Without a Structural View

Querying a member or trait on a **normal-form subject** (such as `Tuple<...>` or `List<T>`) does **not** require first proving its underlying storage representation:

- Without an explicit structural view, the compiler queries implementations directly using the original normal-form head and arguments, then checks candidate applicability.
- An unknown structural view is never treated as type equality, and the compiler never unfolds the normal-form function's body to inherit members from its return type.
- This rule applies identically to static members and by-value receivers.
- Operations that genuinely require field layout, pointer dereferencing, or resource permissions must still discharge their own proof obligations independently.

Inherent implementations of a normal-form type belong exclusively to the defining package of that normal-form head—for example, `meta` may declare `impl List<T> where T`. Passing a local type as an argument to a foreign normal-form head grants no implementation rights on that head, and unfolding a factory never grants access to the return type's inherent members.

#### Subject Eligibility and Three-Valued Applicability

Every candidate is checked against the user-implementable subject boundary defined in [Interface Declarations and Contracts](declarations.md):

- If a candidate's substituted subject falls outside the allowed user-implementation subjects (such as a closure type or CMTT type), that user candidate is **excluded**.
- If the subject is still unknown (an unbound parameter or unsolved inference variable), the compiler retains an explicit eligibility obligation; a blanket implementation (`impl Tr for T where T`) can never unconditionally prove that *every* type implements `Tr`.
- Language-built-in capabilities follow their own rules and never bypass prohibited user implementations.

Every candidate evaluates to one of three applicability states:

| Applicability State | Meaning | Effect on Selection |
|---|---|---|
| **Applicable** | Head matches, subject is eligible, and all `requires` obligations are proved | Eligible to win if no higher-specificity candidate is applicable or pending |
| **Excluded** | Head mismatch, ineligible subject, or a `requires` obligation is proved false | Eliminated from competition |
| **Pending (`Unknown`)** | Match, eligibility, or a `requires` obligation cannot yet be decided | Blocks committing any lower- or equal-specificity candidate |

Failing to prove a `requires` clause does **not** prove it false; it leaves the candidate `Pending`. Moreover, an open implementation whose runtime dependencies have not yet been supplied must still complete [Substitution and Dependency Delivery](../type/substitution-inference.md) after selection.

### Structural Specificity

Structural specificity is computed by **uniform-depth decomposition** of the normalized type IR. Each depth increment unfolds all non-leaf compound nodes at the current frontier simultaneously while preserving every concrete leaf already reached. Any unresolved parameter in the implementation head caps the uniform depth to which the entire head can be unfolded.

Using `◇` to denote an analysis wildcard slot (strictly an internal indexing symbol, not source-level `Any`):

```text
Implementation Head             Structural Key                  Specificity
T                               ◇                               0
Box<T>                          Box<◇>                          1
Box<Pair<T, U>>                 Box<Pair<◇, ◇>>                 2
Box<Pair<i32, u32>>             Box<Pair<i32, u32>>             3
Pair<Box<T>, U>                 Pair<◇, ◇>                      1
Pair<Box<T>, i32>               Pair<Box<◇>, i32>               2
```

Notice the critical uniform-depth property illustrated by the final two rows:

- In `Pair<Box<T>, U>`, the right child `U` is already an unresolved parameter at depth 1. Even though the left child `Box<T>` has additional structure underneath, that deeper branch cannot leap past `U`'s unknown slot to raise the whole head's specificity—its structural key stops at `Pair<◇, ◇>` with specificity `1`.
- In `Pair<Box<T>, i32>`, the right child is the concrete leaf `i32` (no unknown slot at depth 1), allowing the frontier to advance uniformly to depth 2: `Pair<Box<◇>, i32>` with specificity `2`.

Specificity preserves nominal declaration identities, argument positions, and concrete compile-time value leaves. By contrast, **repeated variables, logical refinements, and additional trait bounds never increase structural specificity**: `Pair<T, T>` and `Pair<T, U>` both yield `Pair<◇, ◇>` at specificity `1`. The extra equality `A == B` implied by `Pair<T, T>` constrains applicability only.

#### What Affects Structural Specificity vs. Applicability Only

| Feature in `impl` Header / Clauses | Increases Structural Specificity? | Role in Resolution |
|---|---|---|
| Concrete nominal type constructor at uniform depth (`Box<◇>` vs. `◇`) | **Yes** | Refines the structural key and increments depth |
| Concrete leaf type or value replacing an open parameter (`Sample<i32>` vs. `Sample<T>`) | **Yes** | Unlocks deeper uniform-depth expansion |
| Concrete structure hidden behind a shallower sibling open parameter (`Pair<Box<i32>, U>`) | **No** | Capped at depth `1` (`Pair<◇, ◇>`) by sibling `U`; checked during exact head matching |
| Repeated type parameter (`Pair<T, T>` vs. `Pair<A, B>`) | **No** | Adds an equality constraint affecting applicability only |
| Additional `requires` clauses or trait bounds (`where T :- Copy + Eq`) | **No** | Filters applicability; never outranks an unconstrained peer at the same depth |
| Logical refinements on value parameters | **No** | Checked by PTC / verification for applicability only |
| Source declaration order or `use` import order | **No** | Strictly irrelevant to candidate ranking |

### Selection, Pending Blocking, and Conflict Detection

For a fixed subject and complete interface instance:

1. **Highest specificity wins**: Among applicable candidates, the candidate with the strictly highest structural specificity is selected.
2. **Same-specificity overlap is a conflict**: Two independent implementations at the same structural specificity that share any common applicable instance are a coherence conflict. Two implementations that land in the same structural bucket (for example, `Pair<Box<i32>, U>` and `Pair<Vec<i32>, U>`, both in `Pair<◇, ◇>`) may coexist if their full heads or constraints are provably disjoint.
3. **Pending higher-specificity candidates block commitment**: If any candidate with higher specificity than the currently best applicable candidate remains `Pending`, the compiler **must not** commit the lower-specificity candidate. Likewise, all equal-specificity candidates must be resolved (either excluded or verified disjoint) before committing.
4. **Two-phase checking discipline**: Deferred resolution in `ordinary` vs. `loose` checking follows [Normalization and Instantiation](../comptime/normalization-and-instantiation.md). Deferral is permitted while generic inputs are still symbolic, but no unresolved selection may remain at final delivery.
5. **Isolated solving for unknown trait arguments**: When a query leaves interface arguments open as inference variables, each candidate's substitution must be solved in an isolated transaction. Ambiguity across distinct complete interface instances is an inference ambiguity, not an intra-instance implementation conflict; a first trial match must never permanently bind interface inference variables and hide valid competing solutions.

### Specialization Overridability and Summary Isolation (DR-0013 B1)

Allowing structural-specificity specialization introduces a classic soundness hazard: generic code type-checked against a low-specificity wildcard implementation might later be instantiated with a concrete type that hits a higher-specificity override. Flurry closes this hazard with two mandatory isolation rules (DR-0013 B1):

1. **Symbolic associated types**: Unless an implementation or its specific `assoc` item is explicitly marked `final` (or the subject head is already closed at maximum specificity and cannot be specialized further), any overridable implementation's associated type **remains an abstract symbol** `T.as(Tr).Assoc` during generic definition-site `ordinary` normalization. It is never eagerly reduced to the wildcard implementation's right-hand type; expansion occurs only after specialization commits to a final implementation.
2. **No inheriting implicit summaries from overridable bodies**: Polymorphic call sites and cross-package boundaries may rely **only** on contracts explicitly promised by the `trait` declaration itself (explicit `pure`, error rows, effect rows, memory effects, and postconditions), or on summaries computed *after* monomorphization from a final non-overridable specialization body. The compiler must never leak incidental `pure`, `memory(none)`, or `willreturn` summaries inferred from an overridable wildcard implementation body to callers that could later dispatch to a more specific override.

### Interface Name Source Separation

Structural specificity operates strictly **within** a single already-identified trait source. If two distinct traits both define a method named `describe`, a more specific implementation head on `TraitA` never defeats a less specific head on `TraitB` during unqualified lookup.

In compile-time contexts, unqualified member lookup first applies the `pure comptime trait` source-priority layer defined in [Two-Phase Traits](../comptime/the-comptime-phases-of-traits.md). That layer is a cross-source phase rule, not a cross-trait specificity comparison: it never mixes a coarse `pure comptime trait` implementation and a fine ordinary trait implementation into one structural specificity ordering. Once the interface source is fixed, all pending, missing-phase, and conflict rules of this chapter apply normally. Receiver view and dereference adaptation order are specified in [Receiver Adaptation](../type/receiver-adaptation.md).

## Common Examples

### Specialization by Structural Specificity

A general implementation covers the whole `Sample<T>` family, while a more specific implementation specializes `Sample<i32>`:

```flurry
trait Describe {
    fn describe(*self) -> str;
}

struct Sample
where T
{
    value: T,
}

impl Describe for Sample<T>
where T
{
    fn describe(*self) -> str {
        "sample"
    }
}

impl Describe for Sample<i32> {
    fn describe(*self) -> str {
        "signed sample"
    }
}

test {
    let signed = Sample<i32> { value: 7 }
    let flag = Sample<bool> { value: true }
    println("{}", signed.describe());
    println("{}", flag.describe());
}
```

This prints `signed sample` and `sample`. `Sample<T>` has structural key `Sample<◇>` (specificity `1`), whereas `Sample<i32>` preserves the concrete `i32` leaf (specificity `2`). Both implementations reside in `Describe`'s defining package, so package ownership is satisfied.

### Rejected Example: Repeated Variables Do Not Increase Specificity

```flurry
trait Classify {
    fn classification(*self) -> u32;
}

struct Pair
where A, B
{
    first: A,
    second: B,
}

impl Classify for Pair<T, T>
where T
{
    fn classification(*self) -> u32 {
        1
    }
}

impl Classify for Pair<A, B>
where A, B
{
    fn classification(*self) -> u32 {
        2
    }
}
```

Both implementation heads map to `Pair<◇, ◇>` at specificity `1`, and `Pair<i32, i32>` satisfies both simultaneously. Repeating `T` adds an equality constraint (`A == B`), not structural depth, so the two implementations conflict and cannot coexist. Diagnostics must present a common witness instance (such as `Pair<i32, i32>`) rather than merely reporting that both fell into the same index bucket.

### Step-by-Step Resolution Walkthrough

Suppose the implementation world contains three implementations of `Describe`:

1. `impl Describe for T where T` — key `◇`, specificity `0`;
2. `impl Describe for Sample<T> where T` — key `Sample<◇>`, specificity `1`;
3. `impl Describe for Sample<i32>` — key `Sample<i32>`, specificity `2`.

Resolution behaves across four distinct query shapes as follows:

| Query Subject | Candidates Retrieved | Specificity-2 Result | Specificity-1 Result | Specificity-0 Result | Final Decision |
|---|---|---|---|---|---|
| `Sample<i32>` | `#3`, `#2`, `#1` | `#3` Applicable | (not needed) | (not needed) | Commits `#3` |
| `Sample<bool>` | `#3`, `#2`, `#1` | `#3` Excluded (`bool != i32`) | `#2` Applicable | (not needed) | Commits `#2` |
| `Sample<U>` (rigid generic `U`) | `#3`, `#2`, `#1` | `#3` **Pending** (`U` might instantiate to `i32`) | `#2` Applicable | `#1` Applicable | **Deferred** until instantiation (`#3` blocks committing `#2`) |
| `Sample<?X>` (open inference var) | `#3`, `#2`, `#1` | `#3` **Pending** (`?X` unconstrained) | `#2` Applicable | `#1` Applicable | **Pending** until `?X` is determined |

Notice the third row: inside a generic function `fn report(s: *Sample<U>) where U`, the compiler knows `Sample<U>` matches `#2`, yet `#3` (`Sample<i32>`) cannot be proved inapplicable for arbitrary `U`. Because `#3` has strictly higher specificity (`2 > 1`), the compiler refuses to eagerly commit `#2` or inline `#2`'s body at the generic definition site; instead, concrete selection occurs once `U` is instantiated.

### Same-Bucket Disjoint Implementations (Valid Coexistence)

Two implementations that share the same structural key and specificity coexist cleanly whenever their full heads are provably disjoint:

```flurry
trait Summary {
    fn tag(*self) -> str;
}

struct Alpha {}
struct Beta {}
struct Boxed where T { item: T }
struct Pair where A, B { first: A, second: B }

-- Both heads stop at key `Pair<◇, ◇>` (specificity 1) because `U` is open at depth 1.
-- However, their full heads `Pair<Boxed<Alpha>, U>` and `Pair<Boxed<Beta>, U>`
-- have an empty intersection (Alpha != Beta), so both coexist legally.
impl Summary for Pair<Boxed<Alpha>, U>
where U
{
    fn tag(*self) -> str { "alpha_pair" }
}

impl Summary for Pair<Boxed<Beta>, U>
where U
{
    fn tag(*self) -> str { "beta_pair" }
}

test {
    let a = Pair<Boxed<Alpha>, u32> { first: Boxed<Alpha> { item: Alpha {} }, second: 1 }
    let b = Pair<Boxed<Beta>, u32> { first: Boxed<Beta> { item: Beta {} }, second: 2 }
    println("{} {}", a.tag(), b.tag());
}
```

Both declarations reside in the same `Pair<◇, ◇>` index bucket, yet overlap checking proves unsatisfiability of `Boxed<Alpha> == Boxed<Beta>` and admits both implementations.

### Isolated Interface-Argument Inference vs. Overlap Conflicts

When a trait itself is parameterized and the query leaves the trait argument open, multiple matching implementations for *different* trait arguments constitute an inference ambiguity—never a coherence conflict:

```flurry
trait ParseInto where Target {
    fn parse(*self) -> Target;
}

struct RawText {
    text: str,
}

impl ParseInto<u32> for RawText {
    fn parse(*self) -> u32 { 42 }
}

impl ParseInto<bool> for RawText {
    fn parse(*self) -> bool { true }
}

test {
    let raw = RawText { text: "42" }
    -- Valid: explicit interface instance or expected type uniquely selects Target.
    let n: u32 = raw.as(ParseInto<u32>).parse();
    let flag: bool = raw.as(ParseInto<bool>).parse();
    println("{} {}", n, flag);
    -- Rejected as inference ambiguity (NOT a coherence conflict):
    -- let unknown = raw.parse();
}
```

Because each candidate solves its substitution in an isolated rollback frame, trying `ParseInto<u32>` never permanently binds the open `Target` inference variable to `u32` and hides `ParseInto<bool>`.

### Overridable vs. `final` Associated Types (DR-0013 B1)

```flurry
trait Tag {
    assoc Repr: Type;
}

struct Wrap where T {
    inner: T,
}

-- Overridable wildcard impl: `Wrap<T>.as(Tag).Repr` stays symbolic in generic code.
impl Tag for Wrap<T> where T {
    assoc Repr: Type = u32;
}

-- Specialized override changes `Repr` to `u64` for `Wrap<i32>`.
impl Tag for Wrap<i32> {
    assoc Repr: Type = u64;
}

-- Rejected at generic definition site: cannot assume `Wrap<T>.as(Tag).Repr == u32`
-- because `T = i32` overrides `Repr` to `u64`.
-- fn bad_generic(x: Wrap<T>.as(Tag).Repr) -> u32 where T { x }
```

If the wildcard implementation instead marked `final assoc Repr: Type = u32;`, then no specialization could override `Repr`, allowing generic `ordinary` normalization to reduce `Wrap<T>.as(Tag).Repr` to `u32` safely.

Similarly, under the second DR-0013 B1 rule (summary isolation), even if an overridable wildcard implementation happens to have an effect-free, read-only body, a generic caller parameterized over `T` cannot assume `pure` or `memory(none)` unless the `trait` declaration itself declares those guarantees:

```flurry
trait Compute {
    -- Note: not declared `pure fn`.
    fn run(*self) -> u32;
}

struct Job where T {
    payload: T,
}

-- Overridable wildcard body happens to perform no side effects.
impl Compute for Job<T> where T {
    fn run(*self) -> u32 { 0 }
}

-- Specialized override performs I/O or mutation allowed by `Compute.run`.
impl Compute for Job<i32> {
    fn run(*self) -> u32 {
        println("running i32 job");
        1
    }
}

-- Polymorphic callers of `job.run()` rely strictly on `Compute.run`'s declared contract,
-- never on an inferred purity summary leaked from `Job<T>`.
```

### Normal-Form Subject Resolution Without Structural Unfolding

Querying an inherent method or trait on a normal-form head uses that head's nominal identity and arguments directly rather than unfolding the underlying compile-time function body:

```flurry
-- Defined in package `containers`:
pub pure comptime fn TaggedList<T: Type> -> Type {
    -- Underlying storage representation is opaque to callers without a structural view.
    Tuple<T, u32>
}

-- Valid inside `containers` (the defining package of `TaggedList`):
impl TaggedList<T> where T {
    pub fn kind_name() -> str { "tagged_list" }
}

-- In a downstream package with local `struct LocalItem {}`:
-- Rejected: passing `LocalItem` as an argument to foreign normal-form head `TaggedList`
-- does NOT grant inherent implementation ownership on `TaggedList<LocalItem>`.
-- impl TaggedList<LocalItem> {
--     fn extra() -> u32 { 1 }
-- }
```

Callers holding `TaggedList<bool>` can invoke `TaggedList<bool>.kind_name()` without proving or exposing the internal `Tuple<bool, u32>` layout; conversely, they do not inherit inherent methods of `Tuple<bool, u32>` by unfolding `TaggedList`'s body.

### Recursive Query Cycles and Search-Budget Boundaries

A self-referential implementation clause never proves itself by circular recursion:

```flurry
trait Cyclic {}

-- Every query `T :- Cyclic` generates the identical subgoal `T :- Cyclic`.
impl Cyclic for T
where T, requires T :- Cyclic
{}

-- Rejected: encountering the same `(goal, substitution)` in progress detects a cycle
-- and fails proof search rather than treating the cycle as evidence.
-- fn use_cyclic(x: u32) where requires u32 :- Cyclic {}
```

When recursive trait bounds instead generate unboundedly growing goals (for example, `T :- Rec` requiring `Wrap<T> :- Rec`), the solver enforces a deterministic search budget. Reaching the budget limit produces a `Pending` / diagnostic outcome—it **never** concludes `not (T :- Rec)`.

## Key Differences from Rust, Zig, C, and C++

Rust's stable trait system forbids overlapping implementations outright unless disjoint; Flurry defines a deterministic precedence order across different structural specificities while enforcing strict soundness isolation (DR-0013 B1) for overridable associated types and summaries. C++ supports partial template specialization and constrained overload partial ordering, but its constraint subsumption partial order differs from Flurry's uniform-depth structural specificity. See [Rust implementations](https://doc.rust-lang.org/reference/items/implementations.html) and [C++ constraints](https://eel.is/c++draft/temp.constr).

C has no built-in implementation selection mechanism; callers select functions explicitly or rely on code generation. Zig allows inspecting types and branching inside `comptime` code. Flurry standardizes candidate indexing, ranking, and conflict detection across the entire language. See [C11 §6.5.2.2](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf) and [Zig comptime](https://ziglang.org/documentation/master/#comptime).

## Runtime Implementation Design Guidance

Statically resolved trait invocations require zero runtime candidate enumeration. A `requires` clause guarding implementation applicability is a compile-time/instantiation-time obligation; it must never silently degrade into a runtime check that falls back to a less specific implementation when false.

Runtime dependency objects referenced by an implementation may influence method behavior at runtime, but their dynamic contents can never alter the identity of the selected implementation.

## Compiler Implementation Guidance

### Building Structural Keys

In the following pseudocode, `cut` operates exclusively on admitted normalized type IR:

```text
cut(term, depth):
    if depth == 0: return ◇
    if term is unresolved parameter: return ◇
    if term is concrete leaf: return term.identity
    return term.head(cut(child, depth - 1) for child in term.children)

index_depth(head):
    if head contains unresolved parameters:
        return minimum root distance of any unresolved parameter
    return maximum root distance of concrete leaves + 1
```

For an implementation head containing unresolved parameters, the index stores a single tightest uniform key `cut(head, index_depth(head))`, while storing the full normalized head separately for exact matching. For closed heads, duplicate terminal keys are deduplicated. Known opaque items behave as atomic identity leaves without unfolding private internals.

### Query Completeness

Consider decomposing a concrete query subject `Tuple<Vec<Tuple<i32, i32>>, i32>` across depths:

```text
Tuple<Vec<Tuple<i32, i32>>, i32>

0  ◇
1  Tuple<◇, ◇>
2  Tuple<Vec<◇>, i32>
3  Tuple<Vec<Tuple<◇, ◇>>, i32>
4  Tuple<Vec<Tuple<i32, i32>>, i32>
```

Notice that depth `2` retains the shallower concrete leaf `i32`. Omitting it would drop `Tuple<Vec<◇>, i32>` from the lookup chain and miss an implementation declared for `Tuple<Vec<T>, i32>`.

- **Concrete queries**: Retrieve candidates along all depth keys (`0..=max_depth`) plus universal-target candidates.
- **Queries with inference variables**: Must retrieve *both* ancestor keys and compatible finer descendant keys. For example, querying `Sample<?T>` must visit both `Sample<◇>` and `Sample<i32>`. Visiting only ancestor keys can discover candidate members, but cannot soundly exclude higher-specificity implementations.
- **Universal and open-trait indexing**: Blanket implementations (`impl Tr for T`) are partitioned by trait declaration or member name rather than piled into a single global `◇` bucket. Queries whose trait head itself is open consult a supplementary open-trait index so no valid candidate is missed.

**Completeness invariant**: For every legal substitution `σ`, if an implementation's full head can apply to the query, the structural index's retrieved candidate set **must** include that implementation. Over-retrieval (filtering false positives during exact matching) is always sound; under-retrieval is a soundness bug.

#### Index Retrieval Behavior by Query Kind

| Query Shape | Keys Queried in Structural Index | Why This Set Is Required |
|---|---|---|
| Concrete subject `Sample<i32>`, known trait `Describe` | Exact depth chain `◇`, `Sample<◇>`, `Sample<i32>` + universal `Describe` bucket | Covers blanket, partial, and exact heads in `O(h)` bucket lookups |
| Open subject `Sample<?T>`, known trait `Describe` | Ancestors `◇`, `Sample<◇>` **plus** all compatible descendants (`Sample<i32>`, `Sample<bool>`, ...) | Skipping descendants would fail to see pending higher-specificity overrides and could unsoundly commit `Sample<◇>` |
| Fully unknown subject `?T`, known trait `Describe` | All indexed implementations of `Describe` | Any head could unify with `?T`; exact matching and isolation filter candidates |
| Concrete subject `Sample<i32>`, open trait `?Tr` | Subject keys across traits **plus** supplementary open-trait index | Ensures blanket/parameterized trait heads are not missed when trait identity is still open |

#### Example of Under-Retrieval Hazard (Why Descendant Scanning Is Mandatory)

Suppose `Describe` has `impl Describe for Sample<T> where T` (depth 1) and `impl Describe for Sample<i32>` (depth 2). If a query arrives for `Sample<?T>` while `?T` is still unresolved:

1. Visiting only ancestors (`◇` and `Sample<◇>`) finds `Sample<T>` and misses `Sample<i32>`.
2. Without seeing `Sample<i32>`, the solver would mistakenly believe `Sample<T>` is the unique highest-specificity candidate and commit it prematurely.
3. If `?T` later unifies with `i32`, the program would silently dispatch to the wrong implementation.

By retrieving compatible finer keys (`Sample<i32>`) whenever an inference variable appears at a frontier, `Sample<i32>` enters the candidate set as `Pending` and soundly blocks premature commitment until `?T` is determined.

### Candidate Checking and Commitment

1. Retrieve the candidate set, grouped by interface-instance constraints, creating an independent rollback point per candidate.
2. Match each candidate's full head, solve assignable query inference variables, check final-subject user-implementation eligibility, and submit type relations and `requires` clauses to PTC. Retain an eligibility obligation whenever the subject remains unknown instead of treating blanket heads as unconditionally applicable.
3. Record each candidate as `Applicable`, `Excluded`, or `Pending` along with its justification, then roll back uncommitted speculative assignments.
4. Process buckets from highest specificity to lowest; advance to a lower specificity only after every candidate at higher specificities has been `Excluded`.
5. Commit a candidate only when it is uniquely `Applicable` at its specificity level and every peer at that level is `Excluded`. Any `Pending` candidate at an equal or higher specificity blocks commitment.
6. Construct full implementation evidence; all subsequent associated-item normalization and method calls must reuse the same pinned source and substitution.

Memory effects, runtime reachability relations, and program state specifications are routed to the program verification layer; even when carried alongside types or interfaces, they are never submitted to PTC as type propositions.

### List-Argument Deduction for Bound `Tuple`

An implementation head targeting the bound `Tuple` normal form can deduce its full `meta.List<Type>` parameter from a concrete subject:

```flurry
trait SingleBool {}
impl SingleBool for Tuple<.Es = Es>
where Es: meta.List<Type>, requires Tuple<.Es = Es> == Tuple<bool>
{}

fn only(value: T) -> T where T :- SingleBool { value }
```

When matching `Tuple<bool>`, `Es` resolves to the list value `[bool]`. Resolution then still verifies the original `Tuple` type relation, the declared domain of `Es`, and every `requires` clause—successfully collecting element types never bypasses constraints, so `Tuple<>` and `Tuple<bool, bool>` are rejected. This deduction relies specifically on the bound `Tuple` representation contract; it neither generalizes to arbitrary opaque normal-form heads nor unfolds `Tuple` into a structural type.

Both implementation selection and evidence replay depend on valid `meta.List<Type>` representation metadata. Missing, revoked, or duplicate metadata cannot authorize list arguments, and any metadata change invalidates cached selections. Package ownership checks still run independently: neither a local factory name nor successful argument deduction transfers ownership of a foreign trait.

```flurry
-- Continuing `SingleBool` and `only` from above:
test {
    -- Valid: `Es` deduces `[bool]`, satisfying `Tuple<.Es = [bool]> == Tuple<bool>`.
    let ok = only((true,));
    let _ = ok;

    -- Rejected: `Es` deduces `[]`, failing `Tuple<.Es = []> == Tuple<bool>`.
    -- let empty = only(());

    -- Rejected: `Es` deduces `[bool, bool]`, failing `Tuple<.Es = [bool, bool]> == Tuple<bool>`.
    -- let pair = only((true, false));
}
```

### Recursion, Cycle Detection, Cost, and Caching

Recursive trait queries track active `(goal, substitution)` states to detect cycles. Encountering an identical goal in progress is not a valid proof; unbounded generation of fresh goals is capped by a search budget whose exhaustion yields `Pending` or a diagnostic, never "does not implement."

- **Cost**: Precomputed structural keys share immutable subtrees and hashes to avoid re-copying trees per depth. Concrete queries visit `O(h)` depth layers and `k` retrieved candidates (excluding full matching/solving costs); queries with open inference variables may visit many compatible descendants and can degrade to scanning all candidates in the worst case.
- **Caching**: Candidate caches depend on the implementation world and normalized head; full selection caches additionally depend on interface arguments, phase, active constraints, and substitution. Adding candidates, altering associated items, or binding inference variables invalidates affected cache entries. Cache lookup equality (`Eq`/`Hash`) must never replace formal logical equality.

| Cache Layer | Key Inputs | Mandatory Invalidation Triggers |
|---|---|---|
| **Candidate retrieval cache** | Implementation world ID, normalized subject structural key, trait declaration ID | New/mounted `impl` or `derive` in world, `impl use` change, structural metadata change |
| **Selection decision cache** | Candidate key + complete trait args, required phase, active PTC constraint set, substitution | Inference variable binding, associated-item update, constraint set change, `meta.List<Type>` metadata change |
| **Evidence replay verification** | Pinned impl identity, substituted args, target context domain equalities | Context equality loss, phase mismatch, or revoked representation metadata |

### Value Parameters of Generic Callers and Inherent Methods

Inherent method resolution uses the declared domain of each caller value parameter. Caller parameters and implementation-head parameters retain distinct declaration identities; matching builds a per-query substitution and validates domains under that substitution rather than requiring both to originate from the same declaration. Dependent value domains follow the same rule:

```flurry
struct Tagged where T, tag: T {}
impl Tagged<T, tag> where T, tag: T {
    fn read() -> T { tag }
}
struct Caller where U, value: U {
    pub fn forward() -> U { Tagged<U, value>.read() }
}
fn example() -> bool { Caller<bool, true>.forward() }
```

During matching, `Tagged`'s value domain substitutes to `U`, matching the caller's `value: U`. Missing domain evidence or mismatched domains prevent selection. Member names filter candidate inherent blocks first; capturing a method as a function value preserves the exact same parameter-instance identity as a direct call. Domain evidence never fabricates extra members and never converts inherent methods into trait implementations.

### Value-Domain Compatibility via Type Equality

A value parameter's domain may depend on a type parameter. When the enclosing generic context already proves `T == U`, an input declared as `value: U` satisfies a trait query requiring `tag: T`:

```flurry
trait Read where T, tag: T { fn read() -> T; }
struct Tagged where T, tag: T {}
impl Read<T, tag> for Tagged<T, tag> where T, tag: T {
    fn read() -> T { tag }
}
struct Caller where T, U, value: U, requires T == U {
    pub fn forward() -> T { Tagged<U, value>.as(Read<T, value>).read() }
}
fn example() -> bool { Caller<bool, bool, true>.forward() }
```

Here the proof establishes equality of the `Type` domains while preserving the value's original declaration identity. Without an equality proof—or if the solver returns `Unknown` or exhausts its budget—the two domains cannot be equated. Evidence replay must re-establish domain equality in its target context, and domain equality never equates two distinct value indices.

### Record Indices with Symbolic Fields

Compile-time record arguments used as trait indices may contain fields whose values are still symbolic inside a generic definition, provided each field's declared domain is established:

```flurry
comptime fn settings(...properties: T) -> T where T { properties }
typealias Settings = (settings {enabled: true})'type;
trait Read where mode: Settings { fn read() -> bool; }
struct Host {}
impl Read<(settings {enabled: flag})> for Host where flag: bool {
    fn read() -> bool { flag }
}
struct Caller where enabled: bool {
    pub fn forward() -> bool {
        Host.as(Read<(settings {enabled: enabled})>).read()
    }
}
fn example() -> bool {
    Caller<true>.forward() and not Caller<false>.forward()
}
```

An implementation may alternatively bind the entire record as `mode: Settings` and read `mode.enabled` in its body. Both forms verify record shape, field names, and field domains; matching record shapes never fabricates concrete values for symbolic fields. Repeated index relations involving unknown fields may remain `Pending`, while repeated references to the same field declaration retain identical identity.

Partial unknowns still permit detecting concrete conflicts. For example, if two records have an unknown `enabled` field but known distinct tag fields `true` and `false`, they cannot satisfy an implementation head requiring the same record index in both positions. Where only unknown fields or unproved `Type` relations remain, resolution stays `Pending`; solver budget exhaustion is never treated as proof of inequality.

```flurry
comptime fn tagged_settings(...properties: T) -> T where T { properties }
typealias TaggedSettings = (tagged_settings {enabled: true, tag: true})'type;

trait SameConfig where a: TaggedSettings, b: TaggedSettings {
    fn matched() -> bool;
}

struct Endpoint {}

-- Applies only when both record indices are identical (`cfg` in both slots).
impl SameConfig<cfg, cfg> for Endpoint where cfg: TaggedSettings {
    fn matched() -> bool { true }
}

-- Even though `enabled` is unknown, the known fields `tag: true` vs. `tag: false`
-- statically refute `SameConfig<cfg, cfg>` -> candidate is Excluded (not Pending).
-- Querying `SameConfig<(tagged_settings {enabled: a, tag: true}), (tagged_settings {enabled: b, tag: true})>`
-- where `a, b: bool` are both unknown leaves the candidate `Pending` until instantiation.
```

| Record-Index Comparison State | Known Fields | Unknown Fields | Candidate State |
|---|---|---|---|
| Identical symbolic declaration on both sides | Match | Same declaration ID | **Applicable** |
| Distinct concrete values on any known field (`true` vs. `false`) | Conflict | Arbitrary | **Excluded** (concrete refutation) |
| All known fields match, distinct unknown field symbols remain | Match | Distinct symbolic vars | **Pending** (deferred to instantiation) |
| Solver budget exhausted before deciding equality | N/A | N/A | **Pending / Diagnostic** (never treated as unequal) |
