# PTC Atoms and Properties Catalog

**Languages:** English · [简体中文](../../../i18n/zh-CN/docs/type/propositional-constraints/atoms.md)

## Introduction

An **atom** represents a single elementary checking relation that cannot be decomposed further by Boolean connectives. In PTC, type equality (`Eq`) is an atom, whereas the type of a struct field is an **observation term**; asserting that "field `x` has type `u32`" is expressed by combining an observation term (`field_type(T, .x)`) with an equality atom (`Eq(Type, field_type(T, .x), u32)`). Decomposing constraints to atomic granularity lets the solver track exact premise dependencies and conflict origins for every elementary fact, enabling precise conflict explanations and sound backtracking.

This clean separation between **atoms** (relations) and **terms** (observations) allows the public query surface to grow steadily while keeping the solver core small and uniform. Adding a new public property name does not require duplicating equality, congruence, or integer comparison logic.

## Syntax

Public type and value properties use standard Flurry function call and pattern-matching expression syntax:

```text
application -> expr(argument*)
bool_matches -> expr matches pattern
```

Built-in property entry points live under namespaces such as `Type.predicates.is_tuple` and `Type.predicates.is_not_sized`.

The identifiers `A01`–`A19` listed in the compiler guidance section are **internal catalog labels** used to specify solver responsibilities. They are never public Flurry function names or surface syntax.

## Formal Specification

### Interpretation Boundaries for Properties

Every public property admitted into PTC must obey strict domain and negation rules:

1. **Defined domain and semantics**: Each query has an explicit input domain and an unambiguous mathematical meaning.
2. **Logical negation vs. incomplete checking**: `not P` represents the true logical negation of `P` within its domain. An unfinished or out-of-budget query (`Unknown`) must never masquerade as `not P`.
3. **Preconditioned observations**: Any structural or layout observation that requires a precondition (for example, querying the type of field `f` requires `HasSlot(T, field(f))`; querying `Type.size_of(T)` requires a runtime-representable type) does **not** return an arbitrary placeholder term when its precondition fails. Violated preconditions yield `IllFormed`.

#### Orthogonal Classification Axes

Type classification in Flurry is multi-axial rather than a single mutually exclusive enum. The following axes are observed independently:

- **Structural category** (tuple, struct, enum, union, newtype, function, pointer, module type);
- **Scalar category** (bool, integer, signed/unsigned, floating-point, `Symbol`);
- **Qualifiers** (optional `?T`, error `!E T`, effect `#E T`, closure `%c T`, reachability);
- **Representation properties** (fixed size vs. value-dependent size, alignment, bit width).

As a consequence:

- An unsigned integer (`u32`) satisfies both the unsigned-integer classification and the broader integer classification.
- A `struct` can simultaneously satisfy structural classification and fixed-size representation properties.
- A `newtype` over an integer (`newtype RegisterId = u32`) does **not** automatically inherit the integer scalar classification or integer interfaces; its nominal boundary isolates classification as well as methods.

#### Semantics of `is_not_sized`

Fixed-size vs. value-dependent size is strictly a **representation property**:

- For a type `T` that admits a valid runtime representation on target `target`, `Type.predicates.is_not_sized(T)` is **true** when the storage size of `T` depends on runtime value information in addition to the type and target configuration (for example, a dynamically sized slice or DST).
- `Type.predicates.is_not_sized(T)` is **false** when `T` has a fixed representation determined solely by type parameters and target configuration (even if some type parameters are still symbolic).
- **Unknown parameters are not `is_not_sized`**: If `T` is an unconstrained generic parameter or its size has not yet been computed, the query remains unresolved (`Unknown`/residual) rather than returning `true`.
- **Comptime-only types are out of domain**: Applying `is_not_sized` or layout size queries to a comptime-only type (such as `Type` or `Integer`) violates the domain precondition (`IllFormed`). The solver must never answer `true` or `false` to mask a domain violation.

### Public Property Coverage Map

The table below describes the semantic categories of public properties (the descriptions name semantic domains, not mandatory API spellings):

| Property Group | Observed Semantic Scope | Solver Integration Mechanism |
|---|---|---|
| **Scalars** | `bool`, integers, signed/unsigned, floating-point, `Symbol`; bit-width and precision classes | Classification (`Kind`) and parameter equalities (`Eq`) |
| **Structures** | `Tuple`, `struct`, `enum`, `union`, `newtype`, functions, pointers, module types | Classification (`Kind`) and preconditioned structural observations |
| **Type Descriptions** | `Type`, `Any`, `any`, defined meta/reflection descriptor objects | Universe membership (`InUniverse`), equality (`Eq`), compatibility (`Compatible`) |
| **Parameterization** | Preserved normal-form heads, argument positions, argument relations | Head shape (`HasHeadShape`), matching (`Matches`), equality (`Eq`) |
| **Qualifiers** | Optional (`?T`), error (`!E T`), effect (`#E T`), closure (`%c T`), reachability | Qualifier predicates (`Qualified`) and dedicated payload terms |
| **Fields and Variants** | Existence, arity/count, field/payload types, declaration positions, tuple elements | Slot predicates (`HasSlot`), sequence relations, and equality (`Eq`) |
| **Type Relations** | Equality, pattern matching, compatibility, subtyping, trait implementation | Distinct, non-collapsed atomic relations (`A01`, `A07`, `A08`, `A09`, `A10`) |
| **Functions** | Parameter count and types, return type, stage (`comptime`/`runtime`), rows, closure environment | Preconditioned signature observations |
| **Representation** | Fixed size (`is_not_sized`), size, alignment, field offsets, bit width, representation kind | Layout observations and integer relations (`LAYOUT`, `INT`) |
| **Shapes** | Rank/length, head/tail, indexing, concatenation, broadcasting contracts | Sequence theory (`SEQ`), integer theory (`INT`), and executable predicates (`PRED`) |
| **Rows** | Label membership, absence (`lacks`), row equality, error-row inclusion and disjointness | Row theory (`ROW`); effect routing supplied separately by operational evidence |
| **Bit Patterns** | Fixed bits, masks, value ranges, intersection (overlap), coverage (exhaustiveness) | Bitvector theory (`BV`) and combined Boolean queries |
| **Stage Boundaries** | Universes, defined proxies, `Splice` instances and their preconditions | Type observations and trait implementation evidence |
| **Capabilities** | `Copy`, `Clone`, `Drop`, `Deref`, `Reference`, and other defined interfaces | Trait implementation atoms (`Implements`) and operation contracts |

#### No Ad-Hoc Derivation of Undocumented Representation Properties

Properties such as "bitwise copyable," "all bit patterns are valid inhabitants," or "compatible with a specific calling-convention ABI" must be explicitly defined by the corresponding representation or resource specification. They can **never** be inferred merely from "the type has a known fixed size," nor invented by inserting a generic `PredicateCall` node where no language rule exists.

## Examples

### Checking Structural, Nominal, Representation, and Layout Properties Together

The following example combines type equality, nominal distinctness, classification, representation predicates, and layout observations on a concrete instruction-operand structure:

```flurry
typealias Word = u32;
newtype RegisterId = u32;

struct InstructionOperands {
    destination: RegisterId,
    sources: Tuple<u32, u32>,
}

comptime {
    assumes Word == u32;
    assumes RegisterId != u32;
    assumes Type.predicates.is_tuple(Tuple<u32, u32>);
    assumes not Type.predicates.is_tuple(u32);
    assumes not Type.predicates.is_not_sized(InstructionOperands);
    assumes Type.size_of(*InstructionOperands) == Type.size_of(usize);
}

test {
    let operands = InstructionOperands {
        destination: 1u32.as(RegisterId),
        sources: (2u32, 3u32),
    }
    let (left, right) = operands.sources;
    println("sources: {}, {}", left, right);
    println("operand storage: {}", Type.size_of(InstructionOperands));
}
```

Output prints `sources: 2, 3` followed by the target-dependent storage size of `InstructionOperands`.

Each compile-time assertion lowers into core atoms and observation terms as follows:

| Source-Level Check | Internal PTC Representation |
|---|---|
| `Word == u32` | `Eq(Type, Word, u32)` (transparent alias resolves to `u32`) |
| `RegisterId != u32` | `not Eq(Type, RegisterId, u32)` (nominal distinctness) |
| `Type.predicates.is_tuple(Tuple<u32, u32>)` | `Kind(Tuple<u32, u32>, tuple)` |
| `not Type.predicates.is_tuple(u32)` | `not Kind(u32, tuple)` (scalar and tuple are formally disjoint) |
| `not Type.predicates.is_not_sized(InstructionOperands)` | `not NotSized(InstructionOperands, target)` (valid runtime representation) |
| `Type.size_of(*InstructionOperands) == Type.size_of(usize)` | Two preconditioned layout observation terms compared via `Eq(Int, ...)` |

Notice that comparing two layout sizes does not require a specialized `SameSize` atom: once both `size_of` observation terms satisfy their domain preconditions, standard numeric `Eq` compares their values.

### Executable `comptime predicate` Entry Point

User-defined propositions enter PTC through `comptime predicate`:

```flurry
comptime predicate valid_slot(index: Integer, length: Integer) {
    0 <= index and index < length
}

pure comptime fn select_slot(index: Integer, length: Integer) -> Integer
where requires valid_slot(index, length)
{
    index
}

comptime {
    assumes select_slot(2, 4) == 2;
    assumes not valid_slot(4, 4);
}
```

A `PredicateCall` (`A19`) connects to the solver through its stable definition: unfolding `valid_slot(index, length)` yields a Boolean conjunction of integer comparisons (`IntLe`), without needing a bespoke atom schema for `valid_slot`. The second assertion (`not valid_slot(4, 4)`) holds because `4 < 4` is definitively false—not merely because a lookup failed to find a positive fact.

### Rejected Cases: Domain Violations and Nominal Isolation

```flurry
newtype Meter = u32;

-- Rejected (IllFormed): Type is comptime-only; is_not_sized is out of domain
comptime {
    assumes not Type.predicates.is_not_sized(Type);
}

-- Rejected (NotEntailed / compile-time failure): newtype does not inherit underlying scalar identity
comptime {
    assumes Meter == u32;
}
```

When a layout query receives an inapplicable comptime-only type such as `Type`, the compiler must report an observation precondition error (`IllFormed`) rather than letting `is_not_sized` evaluate to `true` or `false` and mask the domain error.

### Multi-Axial Classification and Parametric Observation Examples

Because Flurry classifies types along orthogonal axes rather than a single mutually exclusive enum, a single type simultaneously satisfies multiple `Kind` and representation predicates:

```flurry
struct Header {
    version: u8,
    flags: u8,
}

newtype Port = u16;

comptime {
    -- Pointer types have known fixed width even when pointee types vary
    assumes not Type.predicates.is_not_sized(*Header);
    assumes not Type.predicates.is_not_sized(*Port);
    assumes Type.size_of(*Header) == Type.size_of(*Port);

    -- Nominal newtype preserves storage size while staying distinct from u16
    assumes Port != u16;
    assumes Type.size_of(Port) == Type.size_of(u16);
    assumes not Type.predicates.is_not_sized(Port);

    -- Transparent typealias preserves both identity and structural classification
    typealias Pair = Tuple<u16, Port>;
    assumes Type.predicates.is_tuple(Pair);
    assumes Pair == Tuple<u16, Port>;
}
```

Each assertion maps cleanly to independent atoms (`A01` `Eq`, `A02` `Kind`, `A11` `NotSized`) and preconditioned observation terms (`size_of`). Notably:

- `Port != u16` prevents `Port` from inheriting integer scalar classification automatically.
- `Type.size_of(Port) == Type.size_of(u16)` holds through the `LAYOUT` theory's direct representation rule for `newtype`, without collapsing `Port` and `u16` in `EUF`.

### Observation Preconditions and Symbolic Unknowns

Consider a generic helper constrained only by an unconstrained `Type` parameter:

```flurry
pure comptime fn pointer_width(T: Type) -> usize {
    -- Valid: *T's own representation width depends only on target pointer size,
    -- not on T's complete layout.
    Type.size_of(*T)
}

-- Rejected in ordinary checking: T is unconstrained, so whether T has a fixed
-- runtime representation is Unknown (cannot assume not NotSized(T, target)).
pure comptime fn unchecked_value_size(T: Type) -> usize {
    Type.size_of(T)
}
```

The contrast between `Type.size_of(*T)` and `Type.size_of(T)` demonstrates why preconditions attach to individual observation terms:

| Observation Term | Required Precondition | Status When `T` Is Unconstrained |
|---|---|---|
| `Type.size_of(*T)` | Target pointer representation exists | Well-formed; resolves to `Type.size_of(usize)` |
| `Type.size_of(T)` | `T` is runtime-representable and `not NotSized(T, target)` | Precondition unresolved (`Unknown` / rejected in `ordinary` mode) |
| `Type.size_of(Type)` | `Type` is runtime-representable | Violated (`IllFormed`; `Type` is comptime-only) |
| `field_type(T, .x)` | `HasSlot(T, field(.x))` | Violated or unresolved unless `HasSlot` is entailed |

### Row Relations vs. Operational Routing Evidence

Error rows and effect rows illustrate why Boolean atoms alone are not sufficient for runtime lowering:

- `A17` (`RowSubset(error, R, S)`) proves that every unique error label in `R` appears in `S`. Lowering still needs a concrete discriminant/payload remapping plan to embed `!R T` into `!S T`.
- `A16` (`RowContains(effect, E, op)`) states only that effect row `E` contains at least one occurrence of `op`. Because scoped effect rows allow multiple nested occurrences (`#[op, op]`), dispatching `op()#` requires concrete **occurrence-routing evidence** pointing to the exact handler layer—not a bare Boolean membership fact.

## Design Comparison with Other Systems Languages

- **Rust**: Models fixed-size types via the `Sized` auto-trait and adds an implicit `T: Sized` bound to most generic type parameters. See [Rust Sized](https://doc.rust-lang.org/reference/special-types-and-traits.html#sized).
- **C++**: Exposes unary and binary type traits (`std::is_integral`, `std::is_trivially_copyable`, etc.) in `<type_traits>`. See [C++ Type Properties](https://eel.is/c++draft/meta.unary.prop).
- **Zig**: Provides compile-time type reflection via `@typeInfo` and `@sizeOf`.
- **C**: Provides `sizeof`, `_Alignof`, and `_Static_assert`.

Flurry assigns fixed-size representation checks to PTC (`NotSized`) and explicitly separates "representation depends on runtime value information" from "type parameter is currently unknown" and from "type has no runtime representation." Implementations must not copy Rust's implicit `Sized` default onto Flurry's generic parameters.

## Runtime Implementation Guidance

- **Static elimination vs. layout-bearing terms**: Purely static boolean facts are erased before code generation. By contrast, values produced by layout observations (`size_of`, `align_of`, `offset_of`) feed directly into allocation, field addressing, and calling-convention lowering. They must therefore remain keyed by target configuration and any required environment dependencies—never reused across incompatible targets or distinct runtime-dependent contexts.
- **Facts are not operational handles**: A `HasSlot` fact is not a field byte offset or address; a `RowContains` fact is not an effect handler entry point. Every runtime-relevant operation must receive concrete operational evidence from elaboration alongside the PTC proof.

## Compiler Implementation Guidance

### Complete Core Atom Schema Catalog (`A01`–`A19`)

Parameter names below are internal logical notation. Logical sorts used by `Eq` do not introduce new language universes; `world` denotes the active, valid trait implementation environment for the query.

| ID | Schema | Semantic Meaning and Primary Theory | Negation and Residual Boundary |
|---|---|---|---|
| `A01` | `Eq(sort, a, b)` | Semantic equality within logical domain `sort`; `EUF` and specialized theories | Distinct AST/IR nodes do not imply semantic inequality |
| `A02` | `Kind(T, k)` | Defined type classification; `TYPE` | Only formally disjoint categories exclude one another |
| `A03` | `InUniverse(T, u)` | Membership in an existing language universe; `TYPE` | Two universes are not assumed mutually exclusive by default |
| `A04` | `Qualified(T, q)` | Canonical type description carries qualifier `q`; `TYPE` | Qualifier payload is a separate term; apply only that qualifier's elimination laws |
| `A05` | `HasSlot(T, s)` | Specified field, tuple index, or variant exists on `T`; `TYPE` / `SEQ` | Selector `s` distinguishes slot kinds; open/unknown types cannot assert absence |
| `A06` | `HasHeadShape(n, h)` | Preserved normal-form object `n` carries origin head `h`; `MATCH` | Not an arbitrary factory inverse; does not propagate blindly across semantic `Eq` |
| `A07` | `Matches(d, x, p)` | Value or type `x` in domain `d` satisfies pattern `p`; `MATCH` / `SEQ` / `BV` | Successful bindings are returned as operational evidence; negation yields no bindings |
| `A08` | `Compatible(d, a, b)` | Partial-information compatibility in type or value domain `d`; `REL` | Not an equality; never closed under transitivity |
| `A09` | `Subtype(A, B)` | Defined directional subtype relation; `REL` | Never derived from implicit convertibility; never invents automatic covariance |
| `A10` | `Implements(x, t, world)` | Subject `x` satisfies trait application `t` in `world`; `TRAIT` | Negation requires complete, valid candidate-space exclusion |
| `A11` | `NotSized(T, target)` | Applicable representation requires value information for size on `target`; `LAYOUT` | Unknown parameter does not yield true; invalid/comptime-only representation is `IllFormed` |
| `A12` | `IntLe(a, b)` | Mathematical integer less-than-or-equal; `INT` | Strictly separated from fixed-width machine integer overflow semantics |
| `A13` | `IntCongruent(a, r, m)` | Modular congruence `a ≡ r (mod m)` for positive constant modulus `m`; `INT` | Unknown or non-positive `m` is out of domain; lowerable via integer witness |
| `A14` | `BVUnsignedLe(a, b, w)` | Unsigned comparison on equal, known positive bit width `w`; `BV` | Unknown width or missing operation contract stays residual |
| `A15` | `BVSignedLe(a, b, w)` | Two's-complement signed comparison on equal width `w`; `BV` | Must never be mixed with unsigned interpretation |
| `A16` | `RowContains(k, R, l)` | Row `R` of kind `k` contains label `l`; `ROW` | Unknown open tail cannot assert absence; does not supply handler routing |
| `A17` | `RowSubset(error, R, S)` | Inclusion between unique error rows `R` and `S`; `ROW` | Does not synthesize value coercions; never used as a general effect-row embedding |
| `A18` | `RowDisjoint(error, R, S)` | Unique error rows `R` and `S` share no common label; `ROW` | Optional derived relation; never determines effect handler layering |
| `A19` | `PredicateCall(def, args, deps)` | Stable, admissible executable proposition; `PRED` | Resolved via facts, unfolding, or execution; absence of a rule is not `false` |

#### Design Notes on Redundancy and Scope

- `A13` (`IntCongruent`) and `A18` (`RowDisjoint`) are logically expressible using other formulas (`a - r = m * k` and negated shared membership). They are included in the catalog to keep solver module boundaries explicit and stable—not as a claim of logical irreducibility.
- `A17` (`RowSubset`) applies **exclusively** to unique error rows. Scoped effect rows preserve duplicate label occurrences and layer ordering, so effect embedding must be established through occurrence-preserving routing evidence rather than set inclusion.

### Terms vs. Operational Evidence

PTC distinguishes three kinds of compiler objects:

- **Atoms** (`A01`–`A19`): Boolean logical relations manipulated by the solver.
- **Observation Terms**: Value-producing projections such as field types, layout sizes, alignments, list lengths, qualifier payloads, and associated types. Every term carries formation preconditions and participates in `Eq` or other atoms only once well-formed.
- **Operations with Evidence**: Trait implementation selection, receiver adaptation, struct/enum construction, row splitting, and effect embedding. While these operations may emit Boolean facts into PTC, they must also produce concrete operational artifacts (chosen origin, substitution map, payload remapping, or handler route)—never a bare Boolean alone.

### Detailed Atom Grouping and Dependency Contracts

To keep theory ownership unambiguous during solver construction, the 19 core schemas partition cleanly across primary solver owners and dependency footprints:

| Primary Theory | Core Atoms Owned | Primary Semantic Dependencies | Key Soundness Guardrail |
|---|---|---|---|
| `EUF` | `A01` | Term identity, audited congruence tables | Never admit non-transitive `Any` compatibility or IEEE float `==` |
| `TYPE` | `A02`, `A03`, `A04`, `A05` | Canonical type descriptors, qualifier payloads | Never infer `not HasSlot` on open/abstract types |
| `MATCH` / `REL` | `A06`, `A07`, `A08`, `A09` | Preserved normal-form heads, pattern ASTs | Never propagate `HasHeadShape` blindly through arbitrary `Eq`; never take transitive closure of `Compatible` |
| `TRAIT` | `A10` | Active `world`, trait application args | Never equate failed lookup with `not Implements` under incomplete `world` |
| `LAYOUT` | `A11` | Active `target`, field representation graph | Classify by-value cycles as `IllFormed`, never as `NotSized` |
| `INT` | `A12`, `A13` | Mathematical `Integer` terms, positive constant moduli | Keep overflow-free mathematical integers separate from fixed-width machine arithmetic |
| `BV` | `A14`, `A15` | Known positive bit width `w`, legal `base_type` domain | Never mix signed and unsigned orderings; keep user guards outside pure-mask intersection |
| `ROW` | `A16`, `A17`, `A18` | Row heads, `lacks` evidence, rigid vs. metavariable tails | Restrict `A17`/`A18` to unique error rows; preserve scoped effect occurrence order |
| `PRED` | `A19` | Predicate `def`, concrete/symbolic `args`, semantic `deps` | Never treat missing unfolding rule or budget exhaustion as `false` |

### Atom Registration, Auditing, and Acceptance Criteria

Every core atom registered in the solver must declare:

1. Logical sorts of all operands;
2. Well-formedness domain preconditions;
3. Concrete interpretation;
4. Sound positive and negative propagation rules;
5. Semantic dependency identity (for caching and invalidation);
6. Minimal conflict explanation format;
7. Decided/complete fragment;
8. Explicit residual (`Unknown`) conditions.

Whenever a new public predicate is proposed, the compiler should first attempt to express it by expanding into existing atoms and observation terms. A new core atom schema should be added only when the underlying language semantics require an independent theory relation.

Acceptance test suites for every atom must exercise all six dimensions:

- Positive entailment;
- Validated negative / counterexample cases;
- Insufficient symbolic information (`Unknown`/residual);
- Precondition / domain violations (`IllFormed`);
- Lexical scope and branch activation changes;
- Decision-level backtracking and state restoration.

A single happy-path test that invokes a query once is never sufficient evidence that an atom implementation is sound.

#### Example Audit Checklist for a Core Atom (`A11`: `NotSized`)

| Audit Dimension | Concrete Test Case | Expected Verdict |
|---|---|---|
| Positive entailment | Dynamically sized slice/DST on active target | `Entailed` (`NotSized` holds) |
| Negative entailment | Concrete `struct InstructionOperands` or `u32` | `NotEntailed` (`not NotSized` holds) |
| Insufficient information | Unconstrained generic `T: Type` | `Unknown` (neither `NotSized` nor `not NotSized`) |
| Illegal domain | Comptime-only `Type` or `Integer`, or by-value recursive `struct` | `IllFormed` (never coerced to `true`/`false`) |
| Scope/branch guard | `inline if not Type.predicates.is_not_sized(T)` | Fact active in `then` arm only; inactive after join |
| Backtracking | Speculative branch assuming `T == u32` then backtracking | `NotSized` cache and `LAYOUT` state restored cleanly |
