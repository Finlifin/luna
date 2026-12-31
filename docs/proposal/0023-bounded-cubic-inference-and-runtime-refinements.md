# Proposal 0023 — Bounded cubic inference and runtime refinement types

**Languages**　English · [简体中文](../../i18n/zh-CN/docs/proposal/0023-bounded-cubic-inference-and-runtime-refinements.md)

**Experimental features · Discussion draft v0.1 · 2026-12-31 · Awaiting author approval · Disabled**

This document proposes a design only. Pending approval there is no implementation, switch or solver execution. Program acceptance, diagnostics, check elimination, caches, ABI and all six built-in packages stay unchanged. The examples describe proposed behavior and future acceptance tests. The current specification stands. Permission to implement an experiment and permission to enable it by default are separate decisions.

## 1. What should callers prove?

Consider an interface that takes a positive number and returns an index strictly below it.

```flurry
fn last_index(n: refines { itself > 0usize } usize) -> refines { itself < n } usize {
    n - 1usize
}

fn checked_last(n: usize) -> usize {
    assumes n > 0usize;
    let i = last_index(n);
    asserts i < n;
    i
}
```

A caller with an arbitrary `usize` writes an explicit `assumes`. Its success edge establishes `n > 0`. On entry to `last_index` that fact rules out subtraction underflow. The function proves on every normal exit that its result is below the incoming `n`. The caller obtains this fact from the public signature. The final `asserts` must hold statically. Moving the check below the call should produce an error at the call.

**Runtime** describes the value constrained by the predicate. The proof can take place entirely at compile time. This draft gives the refined signature above the same program obligations as the following signature. Both forms use the same evidence.

```flurry
fn last_index(n: usize) -> result: usize
where requires n > 0usize,
      ensures result < n
{
    n - 1usize
}
```

These definitions are alternative spellings of one interface. Refinements also describe local bindings and storage locations. Each new value delivered there must satisfy the constraint. Ordinary function contracts remain useful for relations across arguments, exits and state transitions.

## 2. Three distinct judgments

| Question | Example | Responsibility and evidence |
|---|---|---|
| What does the subject's type provide? | `refines { Itself :- Show } Any` for a declared trait `Show` | [Gradual descriptions](../type/comptime-gradual-dependent-type.md) and [PTC](../type/propositional-constraints/index.md) retain type requirements and implementation evidence |
| Which runtime object does the value depend on? | An allocator referenced through `quote` and `lift` | [Runtime-dependent types](../type/runtime-dependent-type.md) retain object identity, use-site substitution and environment delivery |
| What holds of a value here? | `refines { itself < n } usize` | Program verification proves a relation between a value version and a snapshot of its bound |

Reuse the [grammar](../grammar/syntax) and [subject bindings](../type/self-reference.md). Form the base first. Classify the predicate by resolved bindings, stage and read dependencies. Lexical `Self` is unchanged. `Itself` names the innermost scrutinized type. In a value context `itself` denotes the actual value being delivered. A type-only context cannot fabricate an instance. A reference to runtime parameter `n` creates a formal slot in a program predicate. Type formation never reads its contents or promotes it to a comptime argument.

- Preserve [existing refinements](../type/refined-type.md). A type-only predicate on a runtime parameter still goes to PTC. Mentioning `itself` on a comptime value does not select runtime reasoning. Existing callback and access specifications retain their own protocols.
- Independent conjuncts can create separate obligations. Check the type side first and pass established static constants to program verification. Preserve the full meaning of mixed disjunctions, negations and implications. Where static reduction cannot resolve them and no joint judgment exists, report an unsupported form. Never assume one alternative.
- Runtime facts cannot create a trait implementation, type equality, layout, ownership or liveness. An arithmetic predicate cannot grant arithmetic to an unformed `Any` domain. Refinement adds no structural specificity to implementation selection, leaves normal-form heads intact and introduces no value-based dispatch.
- The first experiment would cover integers of known width and signedness, `usize`, `isize`, Boolean combinations and authorized read-only length observations. Floating point, quantified nonlinear formulas and arbitrary heap predicates lie outside this initial numeric domain. Ill-formed predicates produce type or stage errors. `Unknown` applies to well-formed goals.

## 3. Introducing, using and invalidating refinements

Let `Γ` hold type and static evidence, `Σ` the versioned facts at a program point and `vₖ` the result of a single evaluation. `R(T,P)` is mathematical shorthand local to this document.

```text
Γ ⊢ vₖ : T       Γ, Σ ⊢ P[vₖ/itself] ✓
──────────────────────────────────────
Γ, Σ ⊢ vₖ : R(T,P)

Γ, Σ ⊢ vₖ : R(T,P)       Γ, Σ, P(vₖ) ⊢ Q(vₖ) ✓
──────────────────────────────────────────────
Γ, Σ ⊢ vₖ : R(T,Q)
```

A check mark requires legal observations, defined operations and live proof dependencies. A value can forget its predicate and retain its base type. Weakening requires implication. Strengthening needs additional evidence. Sharing a representation establishes no logical equivalence. Interchangeability requires implication in both directions. Spelling and coincidentally equal runtime values are insufficient.

| Boundary | Obligation and publication point |
|---|---|
| Parameter | Evaluate each argument once in the usual order. After all preparation and before entry, prove requirements on actual values and current storage versions. A later argument can invalidate an earlier observation |
| Result | Check each normal exit including implicit cleanup before delivery. Error, effect and cancellation exits acquire no normal-result fact. A call cannot use its own postcondition to justify entry |
| Local | Prove the initializer. For assignment, evaluate the right side, establish the condition for the new version in the resulting state and only then make the fact available. Compound assignment also checks the underlying operation |
| Field and writable alias | Construction, replacement and writes through aliases must preserve the constraint. Writable positions are invariant in their refinement. An untracked writer cannot receive a refined location as freely writable base storage |
| Functions and implementations | An implementation must accept every input permitted by its interface and meet its result guarantees. Parameters are contravariant and results covariant. Check effects, resources, callbacks and reachability separately |

Initially a signature may reference earlier immutable value parameters, deliverable static constants and the current subject. In a result predicate an immutable parameter denotes its prepared entry value. Mutable content requires a distinction between entry snapshot and exit observation under the existing `'old` and reachability rules. Local evidence cannot escape with a hidden out-of-scope dependency. Restate and prove it over public slots or forget it.

```flurry
fn narrow(n: usize, i: usize) -> usize {
    assumes i < n;
    let accepted: refines { itself < n } usize = i;
    accepted
}
```

Without the check or another premise, reject the initializer. If `i` came from mutable storage, the copied integer has its own version. Writing to the source leaves this copy intact. A fact about the current length of a container expires at a call that may change its length. A saved length still describes the old state. Across callbacks or concurrency, require exclusive access, a lease or equivalent preservation evidence.

Start with parameters, normal results and immutable locals. Open mutable locals, fields, nested containers and indirect calls individually once all writes and substitutions can be checked. In the experiment explicitly reject unsupported new placements. Erasure cannot discharge an obligation. Existing legal PTC and callback refinements retain their current paths.

## 4. Bounded cubic inference

### 4.1 Why rebuild the solver?

At `dev@73fa86c47`, Rust FCU's `arith_prover` and Neo's `arith_domain` and `scalar_flow` have intervals, difference bounds and linear expressions. Multiplying two variables generally leaves only an interval. For three `u8` values below 6 this suffices to prove `a*b*c <= 125`. Given `v = a*b*c` and `v <= 100`, proving that recomputing `a*b*c + 155` is safe also needs the identity of the product.

At `dd96517c4`, the former `verification_core` had arbitrary precision coefficients, value versions, polynomial relations, budgets and replay tests. It left the workspace with the old NIR path in `3419eb775`. Use those algorithms and tests as references while rebuilding over FCU BodyIR program points. The historical 3D test with fixed height and width cannot establish the dynamic quotient bounds below.

### 4.2 Facts, canonical form and budgets

Reason over the mathematical integers ℤ. Key a monomial by zero to three value versions in stable order, retaining repetitions. The empty key represents a constant and `[x₀,x₀,y₁]` a square times another variable. Combine coefficients at equal keys and drop zero terms. Literals and element sizes known after instantiation affect coefficients only. A runtime dimension contributes degree one. Preserve units, target width, signedness and source operation with the obligation.

1. Track provenance through definitions, projections and content versions. A copy retains an equation to the old version. Assignment creates a fresh version. At a join retain only facts entailed by every reachable predecessor. Use bounded iteration, inductive invariants and conservative widening for loops.
2. Fold static constants first. Normalize sums, differences and products in stable order. Check degree and candidate work before distributing products. Stop that expansion on a fourth-degree term. After `ab = a*b` and `cd = c*d`, `ab*cd` still has degree four. Copies, equality substitutions and summary instantiation cannot reset provenance degree. A truncated expression keeps an opaque identity and reason. Queries requiring its expansion yield `Unknown`. Independent intervals can still establish the legality of individual machine operations.
3. Share finite limits on terms, work, coefficient bits and branches across a query. Proposed trial values are 1024 nonzero terms, 16384 steps, 4096 bits per coefficient and 32 branches. Charge candidate creation, coefficient arithmetic, substitution, closure relaxation and replay. Check growth before allocation. Recursive queries inherit the remaining allowance. Calibrate these values by measurement before adopting them as implementation defaults.
4. Fix rule order, tie breaking and work units so hash iteration, worker scheduling and cache warmth cannot change the verdict. On exhaustion discard incomplete derivations and retain only independently established facts. Exhausting the budget or exceeding the degree limit cannot establish unreachability.

### 4.3 Proof rules and machine operations

For each machine operation, build a mathematical goal from incoming facts. Establish target range before publishing an exact equation. Respect evaluation order and check intermediates even if terms cancel in the final expression. Check zero divisors and signed minimum divided by negative one for division and remainder. Check the target domain on conversion. Wrapping, saturating and checked operations keep their own semantics. Reuse integer equations only where equivalence holds.

| Layer | Replayable rules |
|---|---|
| Linear | Start with intervals and difference bounds `x − y ≤ c`. Add octagonal constraints `±x ±y ≤ c`, bounded linear substitution and cancellation as needed. Strict integer bounds admit adjacent non-strict bounds |
| Quotient and remainder | For `n ≥ 0, w > 0`, truncation yields `n = q·w + r, 0 ≤ r < w`. From `h ≤ q` derive `h·w ≤ n`. Floor division rules do not generally apply to negative truncating division |
| Products | `a ≤ b` and `k ≥ 0` imply `ak ≤ bk`. Preserving strict order and cancelling a positive factor require `k > 0`. Negative factors reverse order. An unknown sign supplies no direction |
| Degrees two and three | Within budget combine common terms, factor and compose established inequalities. Over finite integer intervals first differences can establish monotonicity. A cubic has at most a quadratic first difference. Interior extrema require covering every candidate integer. Sampling cannot certify a bound |

Record the rule, premises, versions and goal of each derivation. Independent replay checks the supplied steps. Evidence that fails replay cannot eliminate a check. Keep a linear fast path, creating nonlinear terms only for relevant goals. The fragment uses no black-box SMT solver and promises no completeness for arbitrary cubic integer formulas.

**Searching for a proof.** Start with an upper bound on an integer difference. For example, rewrite `x < y` as `x − y ≤ −1`. Follow the goal's value versions back to definitions, intervals and relations. Queue relevant premises in stable order. Try quotient recovery at division definitions. For products try only factors present in the goal or premises, establishing sign before combining inequalities. Normalize new relations and deduplicate by coefficients and versions. Keep the stronger upper bound for identical left sides and wake only rules using changed terms. Stop with a replayable proof of the goal or its negation. If the queue empties without a proof, return the residual relation and missing premises. Never enqueue the goal as an assumption.

For example, given `v = a*b*c` and `v ≤ 100` with all three inputs unchanged, simplify `a*b*c + 155 ≤ 255` to `a*b*c ≤ 100`. Substituting the defining equation once matches the premise. After a write to `a`, the old equation still describes `a₀*b₀*c₀`. The query about `a₁*b₀*c₀` requires fresh evidence. The retained bound `v ≤ 100` still proves that `v + 155` fits in `u8`.

### 4.4 Dynamic 3D indexing as an acceptance case

```flurry
fn offset_3d(
    n: usize, w: usize, h: usize, d: usize,
    x: usize, y: usize, z: usize,
) -> refines { itself < n } usize {
    assumes w > 0usize and h > 0usize and d > 0usize;
    assumes x < w and y < h and z < d;
    assumes h <= n / w;
    let plane = w * h;
    assumes d <= n / plane;
    let row = z * h + y;
    row * w + x
}
```

| Program point | Required evidence |
|---|---|
| Before the first product | `0 < w·h ≤ n ≤ usize.MAX`, so `plane` is representable and the second division is defined |
| After the volume check | `d·h·w ≤ n`. With `w ≥ 1` this gives `d·h ≤ n` |
| Before computing the row | `0 ≤ z·h ≤ z·h+y ≤ (d−1)·h+(h−1) = d·h−1` bounds the multiply and add separately |
| Before the last multiply and add | `0 ≤ row·w ≤ row·w+x ≤ (d·h−1)·w+(w−1) = d·h·w−1 < n` |

The intermediate terms in this proof require no extra machine multiplications. Retain each of the four input checks lacking independent evidence. Removing the volume premise should expose the residual goal at the first operation whose safety cannot be proved. With `w = h = 1, d = 2, n = 1, z = 1, x = y = 0`, all remaining premises hold yet the result equals `n`.

## 5. Unknown goals, dynamic checks and diagnostics

Use the three verdicts from [program verification](../resource-management/contracts-and-verification.md). `Refuted` requires proof of the negation on reachable incoming states. A single counterexample can disprove a universal guarantee without establishing inevitable failure at the program point.

| Obligation | `Proved` | `Refuted` | `Unknown` |
|---|---|---|---|
| Refinement introduction, argument, result, `asserts` | Accept and record dependencies | Reject statically and show the conflict | Reject statically and show the missing condition |
| Explicit `assumes` | May remove redundant check | Report inevitable failure and publish no success fact | Check synchronously with a legal decider or reject |
| Precondition of ordinary machine arithmetic | Deliver operation | Reject illegal operation | Proposed strict experiment rejects and asks for prior evidence |

Refinement boundaries never insert an implicit `assumes`. A proved branch, a precondition or an explicit check can supply evidence. The check itself requires readable, live, initialized inputs, freedom from side effects and defined operations. `assumes a*b <= n` cannot justify its own multiplication. Success publishes only the tested versioned fact. Failure follows real cleanup paths, preserving reverse `Drop` order, evaluation count and sequencing. No optimization level can delete the sole source of evidence.

Show the obligation and refinement declaration spans, current premises and simplified residual inequality. Distinguish missing premises, degree overflow, exhausted budgets and invalidated versions. For example, report `h·w ≤ usize.MAX` at `h*w` if the quotient bound is missing. Given `w > 0`, suggest checking `h ≤ usize.MAX / w` beforehand. Never recommend executing the questionable product first.

In ordinary functions Neo can currently retain unknown `asserts` and unproved multiplication as runtime checks. The proposed strict behavior may change program acceptance. The scope of migration requires separate approval. This document changes no existing behavior.

## 6. FCU, memory views and module boundaries

- **Elaboration** retains the base type, subject slot, captured formals, stage, predicate and source span. Program predicates become BodyIR contract or binding obligations. Public interfaces export relocatable declarations and formal slots only. Exclude active inference variables, local addresses and particular execution versions.
- **Program verification** substitutes current versions on the CFG and consumes valid `requires`, branch facts and successful checks. Prove `ensures` per normal exit. At calls invalidate potentially overlapping facts according to `outcomes` before supplying applicable postconditions. Recursive groups cannot justify themselves using pending conclusions. Guarantees from `verified` still require the concrete instance proof closure.
- **Memory views** freeze the endpoint versions of [half-open intervals](../resource-management/memory-views.md). For the same live allocation and generation in comparable element units, `0 ≤ mid ≤ n` proves separation of `[0,mid)` and `[mid,n)`, including empty intervals. Byte mapping still checks element size, alignment and address and length overflow. Numeric facts cannot establish completion of an asynchronous transfer. A missing `Range` language item requires an earlier elaboration diagnostic.
- **Delivery** preserves base layout and calling ABI. Only validated evidence sets `flow_elisions`. IIR removes proved checks while retaining operand evaluation. An external declaration alone supplies no proved refinement. FFI requires an authorized trusted contract or prior checks in a wrapper. A consumer unable to understand an experimental obligation must not silently import the base type alone.
- **Caching** distinguishes experiment state, solver rules and budget version, target integer layout, public contracts and dependency summaries. Revalidate on premise or version changes. Relocate and replay reused evidence. Any new IR provides a stable S-expression `Display` showing residual goals, premises and invalidation reasons.

## 7. Approval and future acceptance

This sequence describes a possible experiment after approval. No phase automatically authorizes another.

1. **Isolated kernel.** Adapt historical properties independently of NIR. Compare against exhaustive small domains. Cover negative and zero factors, truncation, interior extrema, hidden fourth degree, budget exhaustion and recovery, and replay of invalid evidence.
2. **Observation only.** Compare Rust FCU and Neo proof traces in an explicitly selected experimental environment. Leave ordinary diagnostics, check bits, caches and artifacts untouched. Measure linear path cost, expansion, peak memory and worst latency.
3. **Isolated acceptance.** Check refinement and arithmetic obligations only in separately authorized experimental runs. Compare source, BodyIR, summary and IIR. Cover the dynamic 3D case, `bounded_area`, recomputed products, facts on one branch, writes, cross-package results, 32/64-bit limits, check failure cleanup and optimization levels. Cold and warm caches and different worker counts must agree.
4. **Default-off regression.** Check that new obligations do not affect unselected projects, the six built-in packages or bootstrap. Experimental products must stay isolated from ordinary builds. Default enablement, migration diagnostics and library changes require separate approval.

| Decision for the author | Recommendation |
|---|---|
| Syntax and judgment | Reuse `refines`, dispatch by semantic dependencies and keep PTC scoped to type propositions |
| Dynamic evidence | Require explicit `assumes` or checked branches for dynamic evidence. Conversions introduce no implicit checks |
| Initial coverage | Integer parameters, normal results and immutable locals, with version and cross-package tests |
| Solver and compatibility | Start with isolated checks and observation after approval. Approve strict rejection and default activation separately |
