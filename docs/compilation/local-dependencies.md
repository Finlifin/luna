# Local Dependencies and Suspension

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/compilation/local-dependencies.md)

## Overview

When checking a lambda argument, the compiler may not yet know its parameter types. Rather than halting the entire call—including sibling arguments that are ready to supply those very types—the elaborator suspends only the blocked sub-work and lets the rest of the call make progress.

Local dependency scheduling tracks these unfinished sub-obligations within a single elaboration region and resumes them when relevant facts change. It is purely an execution mechanism for resolving constraints: it never alters language legality rules or invents types when information is genuinely missing.

## Syntax

```text
application -> expr(argument*)
lambda -> |anchored_parameter*| (-> expr)? expr
```

Concepts such as `goal`, `wait ticket`, `region`, and `ready queue` are internal compiler mechanisms. They do not add suspension expressions, async keywords, or user-visible scheduling directives to the Flurry surface language.

## Formal Specification

### Core Scheduling Invariants

Four normative invariants govern local suspension inside an elaboration region:

1. **Schedule independence**: Given the same set of valid inference information, changing the order in which local checking tasks execute must never change the final inferred types, selected trait implementations, emitted diagnostics' logical causes, or runtime behavior of the generated program.
2. **Incomplete information is neither disproof nor proof**: Temporarily lacking an input does not mean the input cannot exist, nor does it mean an obligation has been satisfied.
3. **Zero side-effect leakage across suspension and resumption**:
   - Ordinary runtime expressions are never evaluated merely because type checking suspended or resumed.
   - Resuming a suspended checking task must never re-execute a `comptime` computation that the source program requested to run only once.
4. **Accountable waiting**: Every suspension must name a real pending producer. If checking stalls because an operation is unsupported, a solver resource budget is exhausted, or a required premise cannot be proved, the compiler must classify and report that actual cause rather than waiting for an input that will never arrive.

### Residuals vs. Local Wait Queues

Legally deferred definition-site residuals are strictly distinct from local wait queues:

- A language-permitted residual computation (such as a `defer` type depending on an open `comptime` parameter) is exported as an immutable frozen representation according to [Two-Stage Computation and Freezing](staging-and-freezing.md).
- An unresolved call-site inference variable or blocked local obligation can never become a valid result merely because the ready queue runs empty.

### Region Drain Classification Matrix

When the ready queue becomes empty inside a local region, every remaining obligation must fall into exactly one of five explicitly handled outcomes:

| Condition When Ready Queue Drains | Valid Resolution? | Required Compiler Action |
|---|---|---|
| All mandatory obligations settled; only language-permitted residuals remain | **Yes** | Freeze residuals into stable binders and export checked result |
| Obligation blocked on a failed producer | **No** | Propagate causal failure; suppress redundant "unknown type" noise |
| Mutual cycle among local obligations with no external producer | **No** | Diagnose concrete local inference/dependency cycle |
| Required inference variable still unconstrained (no producer exists) | **No** | Report missing type annotation / insufficient inference context |
| Solver step or depth budget reached | **No** | Report resource budget exhaustion explicitly (never fabricate a negative type fact) |

## Common Examples

### Suspending Sub-Work So a Sibling Producer Can Proceed

```flurry
use std.prelude.*;

fn apply_first(function: fn(T) -> U, value: T) -> U
where T, U
{
    function(value)
}

test suspend_and_resume {
    println("{}", apply_first(|item| item + 1, 41i32));
}
```

The table below shows one valid checking trace. The specification does not mandate this exact ordering; any valid interleaving must produce the exact same typed call.

| Step | Local Task Activity | Resulting State |
|---|---|---|
| 1 | Allocate fresh inference variables `?T`, `?U` for this call | Callee signature constraints connect `function`, `value`, and result |
| 2 | Begin checking `\|item\| item + 1`; observe `?T` is still unknown | Suspend the lambda-body goal on `(?T, gen=0)` and save local progress |
| 3 | Continue parent call and check sibling argument `41i32` | Unify `?T = i32`, bump `?T` to `gen=1`, enqueue waiting lambda goal |
| 4 | Resume lambda goal; re-observe `?T` as `i32` | Check `item + 1` as `i32`, unify `?U = i32` |
| 5 | Complete call elaboration | Emit runtime call printing `42` |

If Step 2 suspended the entire enclosing `apply_first(...)` call without scheduling Step 3, the implementation would create an artificial self-deadlock. The scheduler must suspend only the blocked child goal while keeping the parent free to dispatch sibling work.

### Multi-Stage Chained Unblocking Across Sibling Arguments

```flurry
use std.prelude.*;

fn pipe_two(
    first: fn(A) -> B,
    second: fn(B) -> C,
    seed: A,
) -> C
where A, B, C
{
    second(first(seed))
}

test chained_unblocking {
    let out = pipe_two(|x| x + 1, |y| y * 2, 20i32);
    println("{}", out);
}
```

In `chained_unblocking`, both lambdas initially block: `first` waits on `?A`, and `second` waits on `?B`. Checking `20i32` solves `?A = i32`, waking `first`; `first` checks `x + 1` and solves `?B = i32`, which in turn wakes `second`; `second` checks `y * 2` and solves `?C = i32`, producing `42`. Each step triggers purely from atomic fact publication without backtracking or guessing.

### Producer Failure Must Terminate Dependent Waits

Continuing with `apply_first`, the following function is a rejected example:

```flurry
fn missing_input() -> i32 {
    apply_first(|item| item + 1, unknown_value)
}
```

`unknown_value` has no binding in scope. Once checking the second argument fails, the failure propagates to `?T`, terminating or linking the waiting lambda goal to that root error. The compiler must diagnose the unresolved name `unknown_value` rather than hanging on a dead producer or reporting only an unhelpful "lambda parameter type unknown" error.

### Fine-Grained Dependencies Avoid Unnecessary Suspension

```flurry
struct Link {
    value: u32,
    next: ?*Link,
}

const POINTER_BYTES = Type.size_of(*Link);
const NODE_BYTES = Type.size_of(Link);
```

Computing the size of a pointer `*Link` does not require completing the by-value layout of `Link` itself. Observing the structural fact "this type is a pointer" and observing the full pointee layout are separate dependency queries:

1. `Type.size_of(*Link)` observes only the outer pointer head `*(_)` and resolves immediately to the target's pointer width without blocking on `Link`'s fields.
2. `Type.size_of(Link)` then inspects `value: u32` and `next: ?*Link`; because `?*Link` depends only on the pointer width (already resolved in step 1), `Link`'s layout completes cleanly with zero cycle.

By contrast, an actually recursive by-value struct has a genuine layout cycle and must be rejected:

```flurry
struct InfiniteNode {
    -- Rejected: computing by-value layout of `InfiniteNode` directly
    -- depends on the complete by-value layout of `InfiniteNode` itself.
    value: u32,
    next: InfiniteNode,
}
```

Distinguishing head-level structural queries from full-layout queries ensures valid pointer-recursive types never deadlock while genuinely infinite by-value types are diagnosed accurately as layout cycles.

### Rejected Example: Genuine Unconstrained Local Cycle

```flurry
fn unconstrained_chain() {
    -- Rejected: neither argument supplies a concrete type for `T`,
    -- and no outer expected type constrains `U`.
    let _ = apply_first(|item| item, |x| x);
}
```

When the ready queue drains, the lambda parameter types remain genuinely unconstrained because no sibling argument or outer expectation acts as a concrete producer. The region finalizer rejects the remaining required unknowns with a clear request for type annotations rather than treating an empty queue as success.

## Key Differences from Rust, Zig, C, and C++

- **Rust**: `rustc` similarly separates local type-inference state from its demand-driven query engine ([Rust Type Inference](https://rustc-dev-guide.rust-lang.org/type-inference.html), [Rust Queries](https://rustc-dev-guide.rust-lang.org/query.html)). Flurry explicitly codifies this separation so that ephemeral local suspension queues and inference regions can never leak into or share mutable state with persistent cross-declaration caches.
- **C, C++, and Zig**: Local constraint scheduling has no direct surface-syntax counterpart in C, C++, or Zig; programmers supply types via annotations, template arguments, or `comptime` parameters. Likewise, in Flurry, how the compiler internally schedules local goals must remain invisible and never surface as a user-facing suspension protocol.

## Runtime Implementation Design Guidance

- **Not a source-level algebraic effect**: Compiler-internal suspension is completely unrelated to Flurry's runtime algebraic effects or delimited continuations. A compiler may implement local waiting via explicit state machines or one-shot continuations, but those internal control objects never appear as hidden runtime tasks or fibers in the generated binary.
- **Compiler parallelism does not parallelize user code**: The generated executable strictly follows the source program's own calls, closures, effects, and cleanup contracts. Using multiple worker threads inside the compiler never introduces implicit runtime concurrency into the compiled program.

## Compiler Implementation Guidance

### Goal Lifecycle State Machine

```mermaid
stateDiagram-v2
    [*] --> Runnable : Goal Created
    Runnable --> Completed : All Observations Known
    Runnable --> Blocked : Observe Returns Blocked(id, gen)
    Runnable --> Failed : Unsatisfiable Constraint / Producer Error
    Blocked --> Runnable : Watched Generation Advances or Merges
    Blocked --> Cancelled : Candidate Rollback or Region Abort
    Runnable --> Cancelled : Candidate Rollback or Region Abort
    Completed --> [*]
    Failed --> [*]
    Cancelled --> [*]
```

### Local Regions, Goals, and Incremental Observation

An elaboration **region** owns the fresh inference variables, scoped facts, active candidate transactions, and local goals for a single declaration or instantiation. Directly available AST/HIR fields and already-established signatures are read immediately, and sub-expressions that need no waiting complete along the normal recursive stack. A `goal` is allocated only when a sub-computation must preserve independent progress across suspension.

```text
observe(request, context):
    inspect facts whose premises are valid in context
    perform locally justified progress
    if established: return Known(result, evidence)
    if a required input has a pending producer:
        return Blocked(input_identity, observed_generation)
    return domain_specific_unresolved_or_failure
```

Two contracts apply to `observe` results:

- `Known(result, evidence)` certifies only that the **specific requested observation** is established (for example, the outer head of a type is `*Link`), not that the entire enclosing type or parent task has finished.
- `Blocked(input_identity, observed_generation)` describes a condition under which retrying is worthwhile; waking up does not guarantee completion on the very next attempt.

### Lossless Watcher Registration Protocol

To prevent lost wakeups, stale reactivations, and ABA bugs, watcher registration enforces six rules:

1. **Capture identity and generation on observation**: Every `Blocked` return records both the dependency's identity and its version/generation at the moment of observation.
2. **Register-then-recheck**: After inserting a watcher into the dependency's wait list, immediately re-read the dependency's current generation. If it has already advanced since step 1, enqueue the goal immediately.
3. **Generation-scoped deduplication**: Deduplicate wakeups per active task generation so multiple dependencies advancing in the same batch do not resume the same continuation twice.
4. **Re-observe on resumption**: Upon waking, the task re-checks its required premises from current state rather than blindly trusting values cached prior to suspension.
5. **Propagate merges, representative changes, and failures**: Whenever union-find merges two inference variables, replaces a canonical representative, or marks a producer as failed, migrate or forward all waiting watchers to the new representative or error state.
6. **Cleanup on exit, rollback, or cancellation**: When a task finishes, rolls back inside a candidate transaction, or is cancelled, detach its registrations and bump slot epochs so an obsolete ticket can never wake a newly allocated task reusing the same slot index.

Because even a single-threaded elaborator can trigger re-entrant updates between observation and registration, single-threaded execution alone does not eliminate lost wakeups. Multi-threaded regions additionally require proper synchronization across registration, generation reads, and publication.

#### Worked Trace: Why Register-Then-Recheck Prevents Lost Wakeups

Consider a single-threaded region where goal `G1` observes `?T`:

1. `G1` calls `observe(?T)` and receives `Blocked(?T, gen=0)`.
2. Before `G1` finishes returning through its call frame to register its watcher, a cleanup hook or sibling normalization callback resolves `?T = i32`, advancing `?T` to `gen=1` and waking existing watchers (which do not yet include `G1`).
3. `G1` registers its watcher on `?T` and executes the mandatory **recheck**: `current_gen(?T) == 1 != observed_gen(0)`.
4. Detecting the generation mismatch immediately places `G1` back onto the ready queue instead of parking it forever on an already-settled variable.

#### Worked Trace: Union-Find Representative Merge Forwarding

Suppose goal `G1` is blocked waiting on `?A`, while sibling unification equates `?A == ?B` and selects `?B` as the canonical union-find root:

1. During `publish(unify(?A, ?B))`, the solver migrates `G1`'s watcher from `?A`'s wait list onto `?B`'s wait list (or forwards notifications through `?A -> ?B`).
2. Later, a third argument binds `?B = i32`, bumping `?B`'s generation.
3. Because `G1`'s watcher was migrated on merge, `?B`'s notification immediately wakes `G1`, which re-observes `?A` (now resolving via `?B` to `i32`) and completes.

#### Worked Trace: Candidate Rollback Detaches Speculative Watchers

Suppose candidate trial `C1` allocates a temporary sub-goal `G_trial` that suspends on outer variable `?T`, and `C1` then fails another requirement and rolls back:

1. Rollback marks `G_trial` as `Cancelled`, detaches its watcher from `?T`, and increments `G_trial`'s slot epoch.
2. Later, when `?T` resolves to `i32` in the outer region, no stale ticket from `G_trial` fires—even if another new goal has since reused `G_trial`'s slot index.
3. The winning candidate `C2` commits cleanly without spurious wakeups or cross-trial interference.

### Diagnostic Boundaries at Region Finalization

When `finish(region)` detects unfinished required obligations, it must report the exact root cause rather than a generic "could not infer type" message:

| Unfinished Obligation Pattern | Diagnostic Class | Key Information Included |
|---|---|---|
| Watched producer transitioned to `Failed` | **Causal propagation** | Suppresses secondary noise; anchors error to the producer's root diagnostic |
| Closed ring `G1 -> ?A -> G2 -> ?B -> G1` with no external producer | **Local dependency cycle** | Prints the minimal cycle of expressions and type variables involved |
| Live variable `?T` has zero active producers and zero errors | **Missing type annotation** | Points to the exact unannotated lambda parameter or call argument needing annotation |
| Step / depth / fuel limit hit before queue drained | **Solver budget exhaustion** | States the specific budget exceeded; never claims a trait is unimplemented |
| Pending candidate blocked on higher-specificity rival | **Blocked specialization** | Identifies both the matched broad candidate and the unresolved more-specific candidate |

### Atomic Publication and Region Finalization

```text
publish(update):
    validate the complete update
    commit facts and their premises
    collect affected observations
    enqueue work without re-entering the partially updated solver

finish(region):
    drain runnable work
    classify every required unfinished obligation
    propagate failed producers and diagnose actual cycles
    export only language-permitted residual work
    reject remaining required unknowns
    end or cancel all local tasks before returning
```

Notice two crucial implementation safeguards:

- **No re-entrancy during commit**: `publish` enqueues newly runnable tasks only *after* committing the entire coherent update, preventing observers from reading half-applied solver state.
- **Progress vs. spurious wakeup**: When a task depends on multiple inputs, coarse-grained wakeups are permissible for simplicity, but the scheduler must distinguish genuine state progress from no-op wakeups to avoid infinite re-queueing loops.

### Acceptance Coverage and Cost Model

Verification tests for the local scheduler must cover all eight behavioral invariants:

| Acceptance Test Scenario | Invariant Verified |
|---|---|
| Sibling-argument supply (single-hop & multi-hop chains) | Blocked lambdas wake and solve in order-independent fashion |
| Update between `observe` and watcher registration | Register-then-recheck prevents lost wakeups even under single-threaded re-entrancy |
| Union-find representative merge | Watchers migrate or forward cleanly to the new canonical root |
| Multi-dependency batch update | Generation-scoped deduplication resumes a goal once per batch |
| Producer failure propagation | Dependent waits terminate cleanly; root producer error is reported |
| Explicit cancellation & slot reuse | Bumped slot epochs prevent ABA wakeups on recycled goal slots |
| Candidate-transaction rollback | Speculative watchers detach cleanly without firing on outer updates |
| Legal residual export | Frozen residuals cross the definition boundary with zero live local tasks |

Running the test suite under multiple valid ready-queue pop orders (FIFO, LIFO, randomized) confirms schedule independence; resource budget exhaustion must always be reported under its own diagnostic class rather than masquerading as a type disproof.

Scheduling cost is accounted by actual goals allocated, watcher registrations performed, and wakeups dispatched. Because elaboration dynamically creates goals and repeatedly re-observes evolving constraints, fixed-DAG `O(V + E)` traversal bounds cannot be claimed as the complexity of full elaboration.
