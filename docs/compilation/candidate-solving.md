# Candidate Solving and Commitment

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/compilation/candidate-solving.md)

## Overview

Finding one working implementation is not enough to finish resolution: a more specific implementation may still be waiting on type information that has not arrived yet.

The compiler must therefore evaluate each candidate in isolation, preserving its evidence, substitution, and blockers until the language's precision and coherence rules permit a single unique commitment. Tentative conclusions reached during speculative candidate trials must never prematurely mutate the enclosing program context.

## Syntax

```text
impl_trait_def -> comptime? unsafe? final? impl (':' id)? not? expr for expr clauses? { (assoc_decl | definition | statement)* }
requires_clause -> requires expr
trait_bound_decl_clause -> id :- expr
```

The complete rules for implementation applicability, structural specificity, and overlap detection are specified in [Implementation Resolution and Structural Indexing](../traits/implementation-resolution.md). This chapter specifies how candidate trials, isolation, commitment, and the boundary with `comptime` execution realize those rules.

## Formal Specification

### Three-Valued Candidate States and Precision Selection

Every candidate retrieved for a resolution goal tracks a three-valued status along with its supporting provenance:

| Candidate Status | Meaning | May Exclude Other Candidates? | May Be Committed? |
|---|---|---|---|
| **Applicable** | Head, stage, eligibility, and all `requires`/trait bounds are proved under a consistent local substitution | Yes (if strictly more specific than broader candidates) | Only if no strictly more specific or equal-specificity candidate remains Applicable or Pending |
| **Excluded** | Provably incompatible (head mismatch, wrong stage, or provably false requirement) | No | Never |
| **Pending** | Not yet proved applicable or excluded because a real pending input (such as an unsolved type variable) blocks determination | Blocks strictly less specific candidates from committing prematurely | Never until resolved to Applicable |

Two foundational soundness boundaries protect this three-valued logic from false negatives:

- **Failure to prove is not disproof**: Failing to prove a `requires` clause does not prove that the clause is false.
- **Budget exhaustion is not non-implementation**: Exhausting a solver step, depth, or search budget never proves that a type does not implement a trait; it must be surfaced as budget exhaustion, never converted into a negative fact.

Resolution selects the applicable candidate with the **highest structural specificity** according to four strict rules:

1. **Pending higher-specificity candidates block commitment**: While any candidate with strictly higher structural specificity remains **Pending**, a broader applicable candidate cannot be committed.
2. **Equal-specificity competition must fully resolve**: Competing candidates of **equal** or **incomparable** structural specificity must finish exclusion or conflict analysis; an unresolved tie between two applicable candidates is an ambiguity/overlap error.
3. **Name-source separation precedes specificity**: Which trait or inherent container supplies a member name is decided first by name-resolution and receiver rules; same-named members from unrelated traits never compete solely on structural specificity.
4. **Isolated interface-argument inference**: When interface arguments (such as trait type parameters) are still unknown, each candidate maintains its own independent local substitution. The first candidate tested must never permanently bind shared call-site variables and thereby use its own speculative binding to exclude rival solutions.

### Visible Facts and Scoped Diagnostics

Fact visibility obeys strict transaction isolation across candidate trials:

- Speculative facts deduced while checking a candidate belong strictly to that candidate's local trial context.
- Branch assumptions (such as occurrence-typing refinements inside conditional blocks) retain their applicability premises and cannot escape their branch.
- Only the **committed** winning candidate's substitution, proof evidence, and term result may be published to the enclosing elaboration context.
- Checking failures encountered inside a candidate trial are recorded initially as **candidate rejection reasons**, not global program errors.
- If another candidate wins cleanly, discarded trial failures are suppressed; if no candidate succeeds, the compiler selects the most informative rejection reasons to explain why the call failed.

### Boundary with Compile-Time Execution

Speculative candidate checking imposes a strict replay-safety boundary on `comptime` execution:

- **Trial-safe work only**: Candidate trials may run only isolated, safely replayable checks and pure/permitted computations.
- **Defer non-replayable `comptime` work until commitment**: Any `comptime` operation that cannot be safely replayed or rolled back (such as emitting diagnostics, mutating external build state, or invoking non-idempotent host operations) is forbidden inside speculative trials and may run only **after** candidate selection has definitively committed.
- **Explicit disambiguation when applicability depends on non-replayable work**: If determining whether an uncommitted candidate applies would require executing a non-replayable `comptime` operation, the call must be resolved via explicit disambiguation or available static contracts; the compiler must neither speculatively fire external side effects nor wait indefinitely for an unobtainable resolution.
- **Non-pure `comptime` functions remain first-class**: This boundary does *not* require every `comptime` function to be `pure`. An ordinary `comptime` execution explicitly requested by the source program may legitimately run once and supply information to downstream checking; its control dependencies and exact required execution count must be preserved. When a suspended checking task resumes, it continues from recorded execution progress rather than treating re-checking as permission to replay already-completed `comptime` work.

| Operation Category | Allowed Inside Uncommitted Trial? | Replayable on Retry? | Execution Boundary |
|---|---|---|---|
| Pure type unification & structural head matching | **Yes** | Yes | Isolated inside trial snapshot |
| `pure comptime fn` without external effects | **Yes** | Yes (memoizable) | Result discarded if trial rolls back |
| PTC type-level constraint queries | **Yes** | Yes (activation-guarded) | Learned clauses stay guarded by premise |
| `meta.compilation.err` / diagnostics / host I/O | **No** | No | Deferred strictly until after unique commitment |
| Explicitly requested top-level `comptime { ... }` | N/A (not speculative) | Never replayed | Executes once; progress checkpointed across retries |

### Interface with Propositional Type Constraints (PTC)

The candidate solver interacts with PTC across a crisp semantic divide:

- **Domain separation**: PTC accepts **type-level propositions** exclusively. Memory views, runtime reachability relations, and program-state specifications belong to the program verification layer; even when those specifications accompany a type or trait interface delivery, they never enter PTC.
- **Typed `Unknown` reasons**: When PTC returns `Unknown`, it must preserve *why* it returned `Unknown`:
  - If a genuine pending input producer exists, the caller may register a dependency wait.
  - Budget exhaustion, unsupported formula fragments, and inability to construct a witness must never masquerade as a pending input wait, nor may they be coerced into a negated proposition.

| PTC Outcome | Candidate Solver Action |
|---|---|
| `Proved(evidence)` | Record evidence in the trial context and advance requirement checking |
| `Refuted(counter_evidence)` | Mark candidate as **Excluded** with recorded rejection reason |
| `Unknown(WaitingOn(input))` | Mark candidate as **Pending** and register watcher on `input` |
| `Unknown(BudgetExhausted)` | Abort trial with explicit resource-budget diagnostic (never Excluded) |
| `Unknown(UnsupportedFragment \| NoWitness)` | Mark requirement unprovable without fabricating negation or infinite wait |

## Common Examples

### A More Specific Implementation Determines the Actual Call

```flurry
use std.prelude.*;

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

test precision_selection {
    let signed = Sample<i32> { value: 7 }
    let flag = Sample<bool> { value: true }
    println("{}", signed.describe());
    println("{}", flag.describe());
}
```

This prints `signed sample` followed by `sample`. Now consider the intermediate state where the query subject is temporarily `Sample<?M>`, where `?M` is a fresh inference variable for the current call. The structural index **must** return both `Sample<T>` and the compatible more specific candidate `Sample<i32>`. Committing the blanket `Sample<T>` implementation eagerly while `Sample<i32>` is still compatible would silently miscompile the call if `?M` later resolves to `i32`.

| Subsequent Information | Resolution Decision |
|---|---|
| `?M` resolves to `i32` | `Sample<i32>` becomes **Applicable**; selected over `Sample<T>` by higher structural specificity |
| `?M` resolves to `bool` | `Sample<i32>` becomes **Excluded**; `Sample<T>` is now the unique highest-specificity applicable candidate and commits |
| `?M` remains unknown and `Sample<i32>` is not excluded | Keep the resolution obligation **Pending**; do not commit `Sample<T>` prematurely |

### Step-by-Step Trace of Delayed Commitment on `Sample<?M>`

Consider a helper call `fn show(s: *Sample<T>) where T, requires Sample<T> :- Describe` invoked before `?M` is known:

1. **Index retrieval**: Querying `Describe for Sample<?M>` returns both candidates: `C1 = impl Describe for Sample<T>` and `C2 = impl Describe for Sample<i32>`.
2. **Isolated trial on `C1`**: Head unifies trivially with local substitution `{ T ↦ ?M }`; status = **Applicable** (specificity rank: broad).
3. **Isolated trial on `C2`**: Head requires `?M == i32`; because `?M` is currently unsolved with a pending producer, `C2` cannot be proved or excluded; status = **Pending** (specificity rank: higher than `C1`). Trial rolls back without writing `?M = i32` to the outer region.
4. **Selection decision**: Because strictly higher-specificity `C2` is **Pending**, `C1` is held back and the goal suspends on `?M`.
5. **Wakeup and commitment**: Once a sibling argument binds `?M = bool`, the goal re-observes `C2` (now **Excluded** because `bool != i32`), revalidates `C1`'s dependencies, and atomically commits `C1` with `{ T ↦ bool }`.

### An Explicitly Requested `comptime` Execution

The following standalone example intentionally fails at compile time:

```flurry
comptime fn require_enabled(enabled: bool) {
    if not enabled {
        meta.compilation.err("feature is required");
    }
}

comptime {
    require_enabled(false);
}
```

Here `require_enabled(false)` is explicitly requested by the source program's top-level `comptime` block—not executed speculatively inside an uncommitted candidate trial. Its diagnostic is authoritative and must never be discarded merely because the compiler retries unrelated work elsewhere. This stands in direct contrast to a rejected candidate trial whose internal check failure is buffered and discarded once a winning candidate is selected.

### Isolated Interface-Argument Inference Across Competing Implementations

```flurry
trait Convert
where Target
{
    fn convert(*self) -> Target;
}

struct Meter {
    amount: i32,
}

impl Convert<i32> for Meter {
    fn convert(*self) -> i32 {
        self.amount.*
    }
}

impl Convert<i64> for Meter {
    fn convert(*self) -> i64 {
        self.amount.*.as(i64)
    }
}

test isolated_interface_args {
    let m = Meter { amount: 5 }
    let wide: i64 = m.convert();
    let _ = wide;
}
```

When probing `Convert<?Target> for Meter`:

- Testing `Convert<i32>` first binds `?Target ↦ i32` **only inside its own trial**.
- That trial fails against the outer expectation `i64` and rolls back cleanly without permanently writing `?Target = i32`.
- Testing `Convert<i64>` then succeeds in its own trial and commits `{ ?Target ↦ i64 }`.

### Rejected Example: Equal-Specificity Ambiguity Without Disambiguation

```flurry
trait Tag {
    fn tag(*self) -> u8;
}

struct Pair
where A, B
{
    left: A,
    right: B,
}

impl Tag for Pair<i32, B>
where B
{
    fn tag(*self) -> u8 { 1u8 }
}

impl Tag for Pair<A, i32>
where A
{
    fn tag(*self) -> u8 { 2u8 }
}

test ambiguous_pair {
    let p = Pair<i32, i32> { left: 1, right: 2 }
    -- Rejected: both `Pair<i32, B>` and `Pair<A, i32>` are applicable
    -- with incomparable structural specificity.
    let _ = p.tag();
}
```

Neither candidate strictly dominates the other under structural specificity. Both evaluate to **Applicable**, and commitment fails with a clear implementation conflict diagnostic listing both competing `impl` origins.

## Key Differences from Rust, Zig, C, and C++

- **Rust**: `rustc`'s inference context supports `snapshot` and `rollback` for speculative trait and unification probing ([Rust Inference Snapshots](https://rustc-dev-guide.rust-lang.org/type-inference.html#snapshots)). Those snapshots manage internal inference state, not arbitrary compile-time side effects; Flurry additionally defines explicit non-replayable `comptime` execution boundaries around speculative candidate trials.
- **C++, Zig, and C**: C++ template deduction and concepts constrain overload/specialization applicability, Zig selects code via `comptime` branches, and C uses explicit function selection. For detailed comparisons of structural specificity and implementation resolution across these languages, see [Implementation Resolution](../traits/implementation-resolution.md#key-differences-from-rust-zig-c-and-c).

## Runtime Implementation Design Guidance

- **Static commitment eliminates runtime search**: An ordinary static trait call receives its already-committed implementation identity, concrete substitution, and required runtime environment delivery plan. Generated runtime code never enumerates candidate lists or tests `requires` clauses at runtime.
- **Fixed implementation identity despite runtime environments**: Objects carried inside a runtime environment still operate strictly according to their checked contracts; having a runtime environment never authorizes dynamically switching an already-committed static implementation identity. Dynamic interface dispatch follows its own explicit dynamic-interface protocol.

## Compiler Implementation Guidance

### Candidate Trial and Commitment Flow

```mermaid
flowchart TD
    A["Retrieve All Compatible Heads from Structural Index"] --> B["Run Isolated Trial per Candidate"]
    B --> C["Record Applicability, Local Substitution, Evidence & Blockers"]
    C --> D["Rollback All Uncommitted Trial Mutations"]
    D --> E{"Unique Highest-Specificity Winner?"}
    E -->|"Yes"| F["Revalidate Winner Dependencies"]
    F --> G["Atomically Commit Substitution, Evidence & Term Result"]
    G --> H["Enqueue Newly Unblocked Local Goals"]
    E -->|"No"| I["Return Ambiguity, Genuine Wait, Legal Residual, or Failure"]
```

### Retrieval Completeness

The structural candidate index exists purely to prune provably irrelevant implementations; it must **never** omit an implementation that could apply under a legal substitution. Whenever a query subject contains an unknown inference variable at a structural position, lookup must scan all compatible more-specific structural keys beneath that position. Exact key construction and depth rules are specified in [Compiler Implementation Guidance in Implementation Resolution](../traits/implementation-resolution.md#compiler-implementation-guidance).

```text
resolve(goal):
    candidates = retrieve_all_compatible_heads(goal)
    for candidate in candidates:
        state = isolated_trial(parent_context)
        check head, phase, implementation eligibility and requirements
        record applicability, substitution, evidence and blockers
        retain a stable trial result; discard uncommitted mutations
    winner = select_by_confirmed_precision_rules(results)
    if winner exists:
        revalidate the dependencies used by its trial
        commit substitution, evidence and term result together
        enqueue affected work
    else:
        return ambiguity, genuine wait, legal residual or failure
```

### Transaction Rollback Scope

Rolling back a candidate trial must atomically revert **all** speculative mutations across seven subsystems:

1. Type-variable assignments and union-find links;
2. Local candidate sets and nested obligation queues;
3. Term holes and provisional call-plan records;
4. Branch-scoped facts and premises;
5. Proof-search state;
6. Buffered trial diagnostics;
7. Temporary watcher registrations.

Learned clauses inside the PTC solver may be retained across rollbacks for search efficiency **only** if their activation guards remain attached so they never apply outside their proved premise scope.

Shared immutable type templates (`TypeCore`) may be reused freely across trials, but no candidate may mutate them in place. Trial substitutions are strictly local objects and become part of outer type references only upon atomic commitment.

Crucially, **snapshots cannot wrap non-replayable `comptime` calls**: rolling back a substitution table cannot undo external I/O or host effects. For retryable tasks outside speculative trials, the elaborator records already-committed `comptime` call results and execution progress so re-checking advances from the last committed checkpoint instead of replaying completed work.

### Pre-Commit Revalidation and Diagnostics

Because sibling tasks may advance between a candidate's trial and final selection, the solver must revalidate before committing that:

- The candidate world (visible implementations and traits) has not changed;
- The interface instance and stage (`phase`) still match;
- Every premise and dependency used by the winning trial still holds.

A prior trial success does not automatically remain valid after any dependency changes.

When selection cannot commit, diagnostics must distinguish five distinct failure modes:

| Failure Mode | Required Diagnostic Detail |
|---|---|
| **Name ambiguity** | Multiple traits or scopes supply the requested member name |
| **Implementation conflict** | Two or more applicable candidates compete with equal or incomparable specificity |
| **Unresolved higher-specificity candidate** | A broader candidate matched, but a more specific candidate remains blocked on an unsolved variable |
| **Missing environment** | Implementation applies statically, but a required `quote` runtime environment is unavailable at the call site |
| **Solver budget exhaustion** | Step/depth/fuel limit reached; cached with reason and version, **never** cached as "does not implement" |

### Acceptance Criteria and Instrumentation

Acceptance suites must verify at minimum:

1. A broad candidate completing first while a more specific candidate later applies once type information arrives;
2. Failed trials leaving zero residual type assignments or leaked substitutions;
3. Branch-local occurrence-typing facts never leaking outside their premise scope;
4. Repeated wakeups never replaying already-committed `comptime` operations;
5. Final failure diagnostics surfacing the relevant candidate rejection reasons cleanly.

Performance instrumentation should report index lookups, candidate counts, solver steps, and `comptime` execution cost separately.
