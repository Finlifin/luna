# PTC Combination, Proof, and Diagnostics

**Languages:** English · [简体中文](../../../i18n/zh-CN/docs/type/propositional-constraints/solver-protocol.md)

## Introduction

Real type-checking obligations rarely stay confined to a single semantic domain: one query may combine nominal type identity (`EUF`), structural fields (`TYPE`), integer bounds (`INT`), row membership (`ROW`), and trait evidence (`TRAIT`). The **combination protocol** specifies how independent theory solvers exchange facts, coordinate backtracking, validate joint models, and decide when a final verdict may be returned.

The single most important soundness boundary in the protocol is asymmetric:

- A sound proof of unsatisfiability (`UNSAT`) for `Γ and not Q` establishes `Entailed`.
- Failing to find a contradiction (`SAT` in the Boolean abstraction) does **not** by itself construct a valid source-language counterexample. Every candidate model must be validated against source semantics before reporting `NotEntailed`.

## Syntax

This document specifies the internal checking protocol and introduces no new Flurry surface syntax. Symbols such as `Γ`, `Q`, `SAT`, `UNSAT`, `activation guard`, and the pseudocode algorithm below are internal specification notation.

## Formal Specification

### Refutation-Based Entailment and Asymmetric Model Validation

To decide whether context `Γ` entails goal `Q`, PTC tests whether `Γ and not Q` is unsatisfiable:

| Refutation Outcome | Condition | Returned PTC Query Result |
|---|---|---|
| **Unsatisfiable at base level** | Every theory lemma and propagation used in the conflict is sound under `Γ` | `Entailed(proof)` |
| **Satisfiable & source-validated** | Complete assignment passes joint model validation as a realizable source witness | `NotEntailed(witness)` |
| **Satisfiable & unvalidated** | Assignment contains unverified abstract placeholders, missing interpretations, or unsupported fragments | `Unknown(residual)` |
| **Well-formedness failure** | Context `Γ`, goal `Q`, or a required observation violates its domain precondition | `IllFormed(diagnostic)` |

Query outcomes and phase-dependent handling (`ordinary` vs. `loose`, `assumes`) follow the [PTC Overview](index.md).

### Locality of Conclusions and Invalidation

Every local deduction holds **only** while its supporting premises and semantic dependencies remain valid. Whenever any of the following change:

- Active control-flow branch / activation guard;
- Concrete generic instantiation or staged arguments;
- Trait implementation environment (`world`);
- Target configuration (pointer width, endianness, alignment rules);

previously cached conclusions whose dependencies are invalidated must not be reused without re-verification.

### Discharge of User `ensures` Contracts

User-written `ensures` clauses on `comptime` functions may be used during normalization to prove downstream constraints on the call's result. However:

1. An `ensures` contract is **not** an unchecked axiom.
2. Its valid discharge—either by definition-time proof or by authorized concrete instantiation verification—must complete **before** any instance relying on that guarantee is delivered.
3. If both definition-time proof and authorized concrete verification fail, every downstream instance that relied on that unfulfilled guarantee is rejected and must never be delivered.

## Examples

### Finite-Domain Postcondition Discharging a Downstream `requires`

Consider a type factory whose `ensures` contract restricts its return type to two concrete possibilities, feeding into a consumer with a matching `requires` clause:

```flurry
enum StorageKind {
    integer,
    real,
}

pure comptime fn StorageType(kind: StorageKind) -> result: Type
where ensures result == u32 or result == f32
{
    kind match {
        .integer => u32,
        .real => f32,
    }
}

pure comptime fn supported_size(T: Type) -> usize
where requires T == u32 or T == f32
{
    Type.size_of(T)
}

pure comptime fn selected_size(kind: StorageKind) -> usize {
    let Selected = StorageType(kind);
    supported_size(Selected)
}

test {
    const INTEGER_SIZE = selected_size(.integer);
    const REAL_SIZE = selected_size(.real);
    println("integer size: {}", INTEGER_SIZE);
    println("real size: {}", REAL_SIZE);
}
```

Output prints the target-specific byte sizes of `u32` and `f32`.

When checking `selected_size`:

1. `StorageType(kind)` supplies the postcondition `Selected == u32 or Selected == f32` into `Γ`.
2. Calling `supported_size(Selected)` queries whether `Γ` entails `Selected == u32 or Selected == f32`.
3. Negating the goal adds `Selected != u32` and `Selected != f32`.
4. The Boolean coordination layer combines the finite-domain disjunction with both disequalities:

```text
Premise:             Selected = u32 OR Selected = f32
Negated Goal:        Selected != u32 AND Selected != f32
Combined Result:     Conflict (UNSAT) -> Entailed
```

5. Independently, the body of `StorageType` must discharge its own `ensures` clause across both match arms (`.integer => u32` and `.real => f32`).

Notice why Boolean coordination is essential: if a naive solver merely registered `Selected`, `u32`, and `f32` into an equality table (`EUF`) while dropping the finite-domain disjunction, no individual theory module would see a conflict. Yet that missing conflict could never be promoted to a source counterexample, because `StorageType` has no execution path returning a third type.

### Rejected Example: Unsound `ensures` Contract Cannot Be Delivered

An `ensures` clause is never a blank check for the author to invent axioms. Consider an intentionally faulty factory:

```flurry
pure comptime fn BrokenStorageType(kind: StorageKind) -> result: Type
where ensures result == u32 or result == f32
{
    kind match {
        .integer => u32,
        .real => bool,
    }
}
```

Checking the `.real` arm detects that `bool` violates `result == u32 or result == f32`. Even if phase rules allow deferring verification to concrete instantiation, evaluating `BrokenStorageType(.real)` **must** fail at compile time, and no downstream instance depending on that violated `ensures` contract may ever be delivered.

### Abstract Model Placeholder vs. Source Witness

In contrast to a reproducible concrete failure like `BrokenStorageType(.real)`, suppose a query involves an uninterpreted pure `comptime` function call `f(x)` whose body was not unfolded:

```flurry
pure comptime fn opaque_step(x: Integer) -> Integer {
    -- Suppose body is outside the solver's unfolded fragment
    x * x + 1
}

pure comptime fn needs_positive(x: Integer) -> Integer
where requires 0 < opaque_step(x)
{
    x
}
```

An abstract `EUF` model might assign `opaque_step(x) = 0` because `opaque_step` is treated as an uninterpreted symbol. Because no legal source execution of `x * x + 1` on mathematical integers can return `0`, that abstract assignment fails joint source-model validation. The combination layer **must** return `Unknown` rather than reporting a fabricated counterexample (`NotEntailed`) with bogus placeholder values in user diagnostics.

### Worked Cross-Theory CDCL(T) Trace

Consider checking the following multi-domain function, which combines a finite-domain `ensures` contract (`TYPE` + Boolean disjunction), layout size observation (`LAYOUT`), and integer bounds (`INT`):

```flurry
enum ScalarChoice {
    byte,
    word,
}

pure comptime fn ScalarType(choice: ScalarChoice) -> result: Type
where ensures result == u8 or result == u32
{
    choice match {
        .byte => u8,
        .word => u32,
    }
}

pure comptime fn within_four_bytes(T: Type) -> usize
where requires not Type.predicates.is_not_sized(T) and Type.size_of(T) <= 4usize
{
    Type.size_of(T)
}

pure comptime fn checked_scalar_size(choice: ScalarChoice) -> usize {
    let T = ScalarType(choice);
    within_four_bytes(T)
}
```

Step-by-step execution of `prove(Γ, not NotSized(T, target) and size_of(T) <= 4)`:

1. **Well-formedness & initial formula**:
   - `Γ` holds `Eq(Type, T, u8) or Eq(Type, T, u32)`.
   - Negated goal splits into `NotSized(T, target) or size_of(T) > 4`.
2. **Decision branch 1 (`Eq(Type, T, u8)`)**:
   - `EUF` shares `T = u8` with `LAYOUT`.
   - `LAYOUT` propagates `not NotSized(T, target)` and `Eq(Int, size_of(T), 1)`.
   - `INT` receives `size_of(T) = 1` and `size_of(T) > 4`, deriving a contradiction (`1 > 4`).
   - CDCL learns the guarded clause `not Eq(Type, T, u8)` and backtracks `EUF`, `LAYOUT`, and `INT` in lockstep.
3. **Unit propagation (`Eq(Type, T, u32)`)**:
   - From `Eq(Type, T, u8) or Eq(Type, T, u32)` and `not Eq(Type, T, u8)`, Boolean propagation forces `Eq(Type, T, u32)`.
   - `EUF` shares `T = u32` with `LAYOUT`, which propagates `not NotSized(T, target)` and `Eq(Int, size_of(T), 4)`.
   - `INT` derives a contradiction against `size_of(T) > 4` (`4 > 4`).
4. **Base-level conflict**:
   - Both disjuncts of `Γ` are refuted at the query base level without any unvalidated model assumptions, returning `Entailed(proof)`.

### Rejected Case: Open Error Row Cannot Prove Inclusion From Visible Labels Alone

```flurry
enum AuthErr { Denied, }
enum NetErr { Timeout, }

-- Rejected: open row variable E may contain NetErr or other unknown labels,
-- so RowSubset(error, extend(AuthErr, E), [AuthErr]) is not entailed.
fn shrink_error_row(res: !AuthErr !E u32) -> ![AuthErr] u32
where E: Type.vars.ErrorRow
{
    res
}
```

Even though `AuthErr` is the only concrete label currently visible in `!AuthErr !E u32`, the open tail `E` could be instantiated with `[NetErr]`. Joint model validation constructs a real source witness (`E = [NetErr]`, error value `error NetErr.Timeout`) and rejects the function with `NotEntailed`.

## Design Comparison with Other Systems Languages

This chapter specifies the internal proof and combination protocol of the Flurry compiler; there is no single corresponding source construct in C, C++, Rust, or Zig. The practical counterparts are each language's trait/concept constraint solver, `constexpr`/`comptime` evaluator, and diagnostic engine. Crucially, the internal `SAT`/`UNSAT` status of a third-party SMT or SAT backend must never be exposed directly as a language-level acceptance rule.

## Runtime Implementation Guidance

- **Contract-authorized check elimination**: If a PTC proof justifies eliminating a runtime check (such as a bounds check or unreachable branch), the compiler must verify that eliminating the check is explicitly authorized by the source operation's contract. Every dependency of the proof—target configuration, object environment, and call origin—must remain intact through code generation.
- **No linkable half-baked instances**: A compile-time verification failure must never leave behind a linkable partial instance. Instance caches must explicitly distinguish **in-progress (checking)** entries from **verified & delivered** entries so that cyclic or mutually recursive references cannot accidentally consume an unverified `ensures` guarantee.

## Compiler Implementation Guidance

### Boolean Coordination Layer (CDCL(T) / DPLL(T))

PTC adopts a **CDCL(T) / DPLL(T)** architecture: a Boolean SAT core performs decision-making, unit propagation, and conflict-driven clause learning, while domain-specific theory modules receive assigned literals and emit explained propagations or minimal conflict explanations. Decoupling propositional search from domain theories allows new theories or refinements to integrate cleanly without altering the search framework, and does **not** require encoding all of Flurry into an external off-the-shelf SMT solver. See the [original DPLL(T) paper](https://homepage.cs.uiowa.edu/~tinelli/papers/NieOT-JACM-06.pdf).

```text
prove(context, goal):
    check_well_formed(context, goal)
    scoped_formula := context AND NOT goal
    initialize_boolean_abstraction(scoped_formula)

    loop:
        propagate_boolean_literals()
        distribute_new_literals_to_theories()
        collect_explained_propagations_and_conflicts()

        if conflict:
            learn_guarded_clause()
            if conflict_at_query_base:
                return Entailed(proof)
            backtrack_all_modules()
            continue

        if budget_exhausted:
            return Unknown(residual, dependency_summary)

        if assignment_complete:
            joint := validate_joint_model()
            if joint.is_source_witness:
                return NotEntailed(joint.witness)
            if joint.has_explained_conflict:
                add_lemma(joint.explanation)
                continue
            return Unknown(joint.missing_interpretations)

        make_boolean_decision()
```

#### Well-Formedness Checking Before Refutation

`check_well_formed(context, goal)` may itself generate domain preconditions (for example, proving `HasSlot(T, f)` before forming `field_type(T, f)`):

- An inapplicable or invalid operation immediately reports `IllFormed`.
- If a domain precondition cannot be decided solely because an input is symbolic/unknown, it is preserved according to legal phase deferral rules—never replaced by an illegal placeholder term inside the solver model.

### Uniform Interface Contract for Theory Modules

Every theory solver (`EUF`, `TYPE`, `MATCH`/`REL`, `TRAIT`, `LAYOUT`, `INT`, `SEQ`, `ROW`, `BV`, `PRED`) must implement the following interface and preserve every invariant:

| Interface Responsibility | Mandatory Soundness Invariant |
|---|---|
| **Term & Literal Registration** | Logical sort, domain preconditions, and semantic identity are explicit before registration |
| **Literal Assertion** | Positive and negative literals have symmetric semantic meaning; a negative literal is never treated as "lookup failed" |
| **Theory Propagation** | Every propagated literal is accompanied by its exact minimal set of supporting premise literals |
| **Conflict Explanation** | Returned conflict clause premises are jointly inconsistent under the current partial assignment |
| **Decision-Level Backtracking** | Term state, propagation queues, proof logs, and internal caches roll back in complete lockstep |
| **Model Fragment Export** | Clearly distinguishes completely interpreted ground values from abstract/uninterpreted placeholders |
| **Residual Reporting** | Identifies the originating operation, missing premises, restricted fragment boundary, and budget consumed |

#### Activation Guards on Learned Clauses

Every conflict clause learned while a branch-local assumption is active must include that branch's **activation guard** literal. Upon exiting the branch, the solver deactivates the guard rather than flushing the entire clause database. Omitting activation guards is a soundness bug because it allows branch-local lemmas to leak into sibling branches or outer scopes.

### Cross-Theory Communication and Joint Model Validation

#### Disciplined Equality Sharing

Shared equalities are exchanged **strictly within the same logical sort/domain**:

- Mathematical integers (`Integer`) and fixed-width bitvectors (`BV`) do not share bare equalities; crossing between them requires an explicit, contract-checked bridge (handling width, signedness, and overflow).
- Semantic type equality (`Eq(Type, A, B)`) and preserved head shape (`HasHeadShape`) are distinct relations and are bridged only under explicit constructor laws.
- Error-row inclusion (`RowSubset`) does not automatically synthesize runtime value conversions.

#### Finite-Domain and Non-Stably-Infinite Boundaries

For finite domains (such as bounded enums, `bool`, finite `BV<w>`, or closed `ensures` disjunctions), the relevant exhaustive domain disjunctions must be handed to the Boolean layer. Fixed-width bitvectors (`BV`) do **not** satisfy the classic Nelson-Oppen stably-infinite assumption; likewise, open rows, type constructors, and symbolic sequences cannot claim combination completeness merely by sharing a syntactic interface.

#### Six Mandatory Checks in `validate_joint_model()`

Before converting a complete Boolean assignment into `NotEntailed(witness)`, the joint model validator must verify all six conditions:

1. **Cross-theory agreement**: Every shared term receives a consistent interpretation across all participating theory modules.
2. **Partial-function preconditions**: Every observation term's domain preconditions hold in the candidate model.
3. **Finite-domain legality**: Every element assigned to a finite or constrained domain (e.g., `char`, discrete-tag enum, `uN`) satisfies its legal encoding constraints.
4. **Realizability of uninterpreted calls**: Any uninterpreted function or `comptime predicate` value in the model can actually be produced by a legal source-language execution.
5. **Quantifier and witness coverage**: Every existential witness and universal instantiation covers its claimed domain accurately.
6. **Environment consistency**: Runtime object identities, trait implementation environment (`world`), target configuration, and stage inputs are mutually consistent.

If any mandatory check cannot be completed, the validator **must** return `Unknown` (never `NotEntailed`). Summary rule:

- **Abstract `UNSAT`** is sound for proving `Entailed`, provided every abstraction and theory lemma is sound.
- **Abstract `SAT`** is **only** a candidate model until validated against source semantics.

### Contract Discharge and Proof Caching

#### Cache Key Requirements

Every memoized PTC query key must include:

- Target goal `Q`;
- Relevant premise set `Γ` (normalized with active guards);
- Actual type/value bindings;
- Active target configuration;
- Checking phase (`ordinary` vs. `loose`);
- Trait implementation environment (`world`) and any other semantic dependencies.

Cache entries store the **dependency-tracked proof or structured outcome**, never a bare `true`/`false` bit.

#### Cache Invalidation and Ordering Rules

- A cached `Unknown` records only that the proof did not complete under that specific configuration and budget; it is **never** a permanent negation.
- A cached `Entailed` proof may be reused while all of its recorded dependencies remain valid; any change to `world`, target, or lexical bindings requires re-validation of affected dependencies.
- Call-site lifecycle: prove `requires` *before* the call -> check the call -> admit `ensures` *after* the call -> execute `assumes` at its specified phase -> block delivery of all dependent instances if concrete verification of an `ensures` fails.

#### Cache Key Invalidation Matrix

| Environmental Change | Affected Cache Entries | Required Action |
|---|---|---|
| Entering/exiting a control-flow branch | Clauses/results guarded by branch activation guard `g` | Deactivate `g`; keep outer unguarded lemmas |
| Switching target architecture or pointer width | Any query touching `LAYOUT`, `usize`/`isize`, or C ABI unions | Re-key by new `target`; never reuse across targets |
| Changing visible `impl` set (`world`) | Any query touching `TRAIT` (`A10`) or associated types | Re-validate trait evidence under new `world` |
| Instantiating generic or staged parameters | Loose/deferred residuals and polymorphic `EUF`/`TYPE` terms | Re-query under concrete bindings; never reuse `Unknown` as permanent failure |
| Concrete `ensures` verification failure | All in-progress dependent instances | Abort delivery and evict unverified entries |

### Diagnostic Classification and Acceptance Matrix

Diagnostics must distinguish root causes accurately so users can fix the actual problem:

| Diagnostic Category | PTC Outcome | Typical Trigger | Required Diagnostic Content |
|---|---|---|---|
| **Illegal observation** | `IllFormed` | `Type.size_of(Type)`, missing `HasSlot` before field access | Failing observation term and violated domain precondition |
| **Validated counterexample** | `NotEntailed` | Missing `requires` bound (`index = 3, length = 4`) | Concrete source-valid witness values (never abstract placeholders) |
| **Missing premise** | `NotEntailed` / `Unknown` | Missing trait bound (`T :- Eq`) or field constraint in scope | Missing requirement and originating callee/operation span |
| **Unsupported fragment** | `Unknown` | Symbolic nonlinear arithmetic, general sequence concatenation | Unresolved residual formula and fragment boundary explanation |
| **Budget exhausted** | `Unknown` | Exceeded term, decision, instantiation, or unfolding limit | Specific deterministic counter that hit its cap |
| **Illegal layout cycle** | `IllFormed` | Direct or indirect by-value recursive struct/union | Minimal cycle of by-value fields forming the illegal representation |
| **Concrete contract failure** | Compile error | `assumes` or concrete `ensures` evaluated to `false` | Failing expression, concrete arguments, and contract location |

Non-termination of recursive comptime evaluation and failure to prove a goal involving a recursive `comptime predicate` are distinct errors and must not share a misleading diagnostic.

#### Mandatory Acceptance Test Matrix

| Acceptance Scenario | Required Sound Behavior |
|---|---|
| `a = b` and `f(a) != f(b)` with valid congruence | Conflict reported with explicit equality-chain explanation |
| `A ≈ Any` and `Any ≈ B` | Never merge `A` and `B` into the same equivalence class |
| `2 * x = 1` over `Integer` | Never deliver rational `1/2` as an integer counterexample model |
| Unknown pointee layout `*T` | Pointer's own width remains known (`size_of(usize)`) without requiring `T`'s layout |
| Two open rows with visible labels | Never prove full inclusion using only currently visible labels |
| Compatible bit masks with unresolved guard | Never claim full pattern intersection |
| Universal quantifier tested on finitely many instances | Never claim universal validity over the full domain |
| Branch-local conclusion reused in another branch | Reject reuse when activation guard is inactive |
| Concrete verification of `ensures` fails | No instance relying on that `ensures` may be delivered |

#### Deterministic Resource Budgets

Solver resource budgets must be measured in **reproducible deterministic counts**—such as created terms, quantifier instantiations, Boolean decisions, theory propagation steps, and predicate unfolding depth. Wall-clock timeouts may act only as an external safety guard and must **never** turn checking into an unexplained, non-deterministic acceptance policy.

| Budget Counter | Scope | Behavior When Cap Reached |
|---|---|---|
| **Term creation cap** | Per query | Halt new term/observation synthesis; emit `Unknown(residual)` naming the originating formula |
| **Boolean decision cap** | Per CDCL(T) solve | Terminate search cleanly without constructing an unvalidated model; emit `Unknown` |
| **Theory propagation cap** | Per theory module | Stop iterative fixed-point propagation; retain unpropagated literals in residual |
| **Predicate unfolding depth** | `PRED` recursive unfolding | Stop unfolding `A19`; allow concrete execution if phase and inputs permit, else `Unknown` |
| **Quantifier instantiation cap** | Quantifier layer | Preserve uncovered universal/existential formulas in residual without asserting truth |

Because every counter is deterministic with respect to the normalized query IR and target configuration, identical source inputs produce identical proof outcomes and diagnostics across machines and optimization builds.

#### Example Residual Report Structure

When a query terminates with `Unknown` (either from an unsupported theory fragment or a deterministic budget cap), the returned residual report carries structured diagnostic fields rather than an opaque failure string:

```text
ResidualReport {
    origin_span:       source location of the requires / assumes / observation,
    unresolved_goal:   normalized remaining proposition Q',
    missing_premises:  symbolic parameters or unproved trait/layout assumptions,
    fragment_boundary: e.g. "INT: nonlinear multiplication" or "ROW: open tail E",
    budget_consumed:   { terms: N, decisions: M, unfoldings: K, instantiations: J },
}
```

This structured report allows both `loose` checking (which stores the residual for later instantiation-time discharge) and `ordinary` diagnostics (which explain to the user which premise to strengthen) to operate on exact, reproducible compiler state.
