# Proposal 0014 — Compile-Time Proof Framework Based on Matching μ-Logic

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/proposal/0014-comptime-matching-mu-logic.md)

2026-12-20 · **Approved for Stage A (Pure User-Space Standalone Replay Kernel and Reference Checker)** · Compile-time and runtime proof-checking framework for ordinary user-space Flurry packages ([packages/mml](../../packages/mml/README.md)), requiring zero compiler modifications and zero sysroot privileges. This document defines the architecture, trust boundaries, and staged acceptance criteria; it does not alter the language specification.

**Proposal.** Define formal languages, operational semantics, and proof-search strategies directly in Flurry using ordinary compile-time functions. Compile the output of proof construction into a finite sequence of derivation instructions executed by a small, independent replay kernel. Upon completion, the kernel answers a single precise question: *"Given these exact premises, does this derivation legitimately establish the specified proposition?"* For program verification, the compiler separately enforces that the proposition, premises, and monomorphized instance match the artifact being delivered.

**Review Decision.** Round 1 responsibilities and trust boundaries are frozen as specified below. Stage A delivers standalone replay for the global positive fragment together with an offline reference checker. V3 translation-correctness assumptions and downstream acceptance gates remain explicit; the approved scope excludes Stages B–D delivery. Section 8 preserves the decision rationale for review items R1–R6.

---

## 1. Starting from an Executable Proof

Let $T$ denote a set of fault states, let $\operatorname{Pre}(X)$ denote the set of states that can transition into $X$ in one step, and let $I$ be a candidate inductive upper bound. Consider the following two-premise reachability theorem:

$$
T \subseteq I,\quad \operatorname{Pre}(I) \subseteq I
\quad\vdash\quad
\bigl(\mu X.\,T\cup\operatorname{Pre}(X)\bigr) \subseteq I
$$

The two premises on the left state that $I$ contains all fault states and is closed under taking predecessors. By Knaster–Tarski least-fixed-point induction, every state capable of reaching a fault in finitely many steps belongs to $I$. To exclude fault executions starting from a program entry point, one must additionally prove that the entry state is disjoint from $I$.

The snippet below is excerpted from the [executable prototype](https://github.com/Finlifin/luna/blob/5630a41977d20b4a931509c3bb8d951ba6f02c02/tmp/mml-design/demo.fl). The function builds a pattern containing a bound set variable whose enclosing $\mu$ binder is supplied by `Goal`. `prove_reach` searches the premise list for matching inclusions and assembles candidate proof code; `require_proof` invokes the kernel at compile time to verify that evidence.

```flurry
pure comptime fn reaches(seed: Pattern) -> Pattern {
    join(seed, prev([Op.bound]))
}
```

```flurry
let target = atom(0u32);
let region = atom(1u32);
let goal = Goal { body: reaches(target), upper: region };
let facts: meta.List<Inclusion> = [
    Inclusion { lhs: prev(region), rhs: region },
    Inclusion { lhs: target, rhs: region },
];
let code = prove_reach(target, region, facts);
require_proof(goal, facts, code);
```

### Why Proof Code Cannot Self-Certify Verification Success

Consider a two-state transition system with a single edge $0 \to 1$, entry state $0$, and sets $T = I = \{1\}$:

1. In this model, $\operatorname{Pre}(I) = \{0\}$, so the second mathematical premise $\operatorname{Pre}(I) \subseteq I$ is **false** ($\{0\} \not\subseteq \{1\}$).
2. If untrusted proof code is allowed to invent its own premise list and insert $\operatorname{Pre}(I) \subseteq I$ into `facts`, the kernel still legally validates the conditional derivation above — because the logical implication holds whenever its premises hold. Yet the actual program enters a fault in one step ($0 \to 1$).
3. Conversely, replacing $I$ with the universe $\{0, 1\}$ makes both inductive premises true, but the separate entry-disjointness obligation ($0 \notin I$) fails.

This simple model separates two orthogonal responsibilities that must never be conflated:
- **Logical Soundness (Kernel Responsibility)**: Given an authoritative task (fixed premises and root goal) and candidate derivation bytes, verify that the conclusion follows strictly by valid inference rules.
- **Task Provenance and Completeness (Compiler Responsibility)**: Derive the authoritative premises, goal formulas, and instance closure directly from the concrete program and its specification, ensuring proof strategies cannot fabricate axioms or omit fault edges.

#### Two-State Diagnostic Comparison

| Transition System | Fault Set $T$ | Candidate Bound $I$ | Entry $e$ | $T \subseteq I$ | $\operatorname{Pre}(I) \subseteq I$ | $e \notin I$ | Outcome |
|---|---|---|---|---|---|---|---|
| $0 \to 1$ | $\{1\}$ | $\{1\}$ | $0$ | True | **False** ($\operatorname{Pre}(I)=\{0\}$) | True | Conditional theorem holds logically, but second premise is false in the model |
| $0 \to 1$ | $\{1\}$ | $\{0, 1\}$ | $0$ | True | True | **False** | Inductive step holds, but entry disjointness fails (fault is reachable) |
| $0 \to 0$ | $\{1\}$ | $\{1\}$ | $0$ | True | True ($\operatorname{Pre}(I)=\varnothing$) | True | Both inductive premises and entry disjointness hold; fault is unreachable |

Both responsibilities can execute within the same compilation session while preserving a clean boundary between untrusted proof construction and trusted verification.

---

## 2. Two User Profiles and Three Authority Roles

The framework serves two distinct classes of users whose trust requirements differ in who authors the task:

| Usage Profile | Who Supplies Propositions and Premises | What Success Certifies |
|---|---|---|
| **Mathematical libraries, domain theories, standalone proofs** | The library author selects the signature, theory axioms, and target proposition | A conditional theorem $\Gamma \vdash \varphi$ may be published with its complete, replayable dependency list |
| **`verified` programs** | The compiler generates authoritative tasks from concrete instances and specifications; strategies receive read-only views | One designated obligation of that concrete instance is proved; final delivery still requires checking all obligations and transitive dependencies |

### Separation of the Three Authority Roles

Every interaction in the framework decomposes into three strictly separated operations (identifiers below convey role contracts rather than final API spellings):

- **Flurry strategy code proposes evidence** (`construct`);
- **The small replay kernel certifies derivations** (`replay`);
- **The task-issuing compiler discharges obligations** (`discharge`).

```text
construct(read_only_task, strategy) -> candidate
replay(authoritative_task, candidate) -> CheckedJudgment
discharge(instance, required_tasks, checked_judgments) -> delivery_decision
```

| Role | Trusted for Soundness? | Permitted Capabilities | Explicitly Prohibited Powers |
|---|---|---|---|
| **Strategy (`construct`)** | No (untrusted) | Compile-time loops, pattern matching, macros, reflection, approved external solvers/tools | Cannot mint `CheckedJudgment`, alter authoritative tasks, inject axioms, or discharge obligations via return values, diagnostics, cached success bits, or solver outputs |
| **Replay Kernel (`replay`)** | Yes (logical TCB) | Decodes wire bytes, checks bindings/polarity/rules, reconstructs exact used premise/theorem set | Cannot consult host callbacks, mutate tasks, or treat untrusted success flags as derivations |
| **Compiler (`discharge`)** | Yes (program delivery TCB) | Enumerates reachable instances, translates concrete host IIR to tasks, binds `CheckedJudgment`s to delivery | Cannot accept cross-theory unverified axioms or silently bypass missing obligations |

### Normative Rules Governing Strategies, Theories, and Program Tasks

1. **Untrusted Proof Search**: Proof strategies may freely use compile-time loops, pattern matching, macros, reflection, and authorized external tools. However, a strategy's return value, emitted diagnostics, cached success flags, or raw external solver answers **never** discharge an obligation on their own.
2. **Theory Isolation and Definitional Discipline**: A theory may introduce symbols, definitions, assumptions, and proved lemmas. Ordinary definitions must have checkable unfoldings; recursive definitions require a valid fixed-point interpretation or another proved foundation. Unproved rewrite rules remain explicit assumptions. Even if an independent user theory is inconsistent, its conclusions must never cross the theory boundary into a program verification task.
3. **Program Task Hygiene**: Program verification tasks admit only pinned-version base theories, explicitly declared external trusted premises, local path conditions belonging to the current scope, and verified dependencies. Local conditions apply strictly at their corresponding state and path. Cross-theory reuse must verify symbol mappings, used premises, and instantiations. Local assumptions must either be discharged before leaving scope or remain explicit in the exported judgment for downstream consumers to fulfill.

---

## 3. Compile-Time DSL and Kernel

### 3.1 What Users Write

Patterns, theories, and derivation combinators belong in ordinary user-space Flurry packages. Patterns describe sets of states; proof objects hold candidate derivations; strategies compose these values freely. The initial version builds strictly on ordinary [comptime functions](../functions/comptime_fn.md) and the standard module system; later iterations may layer mathematical notation atop [construction macros](../macro/construction-macro.md).

The snippet below illustrates the proposed high-level DSL. Compared with the Section 1 prototype, binder indices and proof row numbering are managed automatically by the library: `Pattern.mu` supplies a fresh set-variable handle to its trailing closure, `either` builds union, `prev` constructs the existential predecessor pattern, and `Proof.merge` / `Proof.park` compose candidate derivations before exporting shared DAG node indices.

```flurry
comptime fn reaches(seed: Pattern) -> Pattern {
    Pattern.mu() do |x| seed.either(x.pattern().prev())
}

comptime fn prove_reaches(seed: Pattern, region: Pattern, base: Proof, step: Proof) -> Proof {
    base.merge(step).park(reaches(seed), region)
}
```

#### Package Placement and Sysroot Dependency Boundary

The [verification built-in package](../../library/verification/README.md) precedes `meta` in Flurry's sysroot dependency order. Because the compile-time prototype depends on `meta.List`, placing the high-level DSL inside `library/verification` would introduce a forbidden reverse dependency. Accordingly:
- High-level DSLs, OSL domain theories, and proof strategies live in explicitly imported ordinary user-space packages (such as `packages/mml`).
- Only compiler-supported primitives (when eventually required in Stage C) enter the existing centralized binding layer.
- The six built-in packages, default prelude, and single-binary `luna` CLI boundary remain completely unchanged.

#### Lexical Scope Safety in Binder Construction

The construction layer assigns a fresh, monotonic scope identity to every opened binder (`open_set` / `open_elem` or `Pattern.mu`). Because a closure can capture or stash a placeholder handle into an outer variable, the builder validates at both closure and every reference that the placeholder's creating scope is still active on the current ancestor chain:

- **Allowed**: An inner scope referencing a placeholder created in an enclosing active ancestor scope (lexical nesting).
- **Rejected**: Escaping a placeholder from a closed scope and referencing it inside a sibling scope at the same nesting depth (`ReplayErr.LocalScope`).

```flurry
-- Conceptual illustration of binder scope discipline during compile-time DAG construction:
-- VALID: inner binder references outer active binder x
comptime fn nested_valid(seed: Pattern) -> Pattern {
    Pattern.mu() do |x|
        Pattern.mu() do |y|
            seed.either(x.pattern()).either(y.pattern().prev())
}

-- REJECTED: binder handle escaped from first closed mu-scope into a sibling scope at equal depth
-- The builder checks active ancestor scope IDs and rejects the stale handle before export;
-- independently, the kernel validates deserialized de Bruijn indices, binder depths, and sorts.
```

Closed values retain only pure bound syntax (de Bruijn indices). Independently of the builder, the replay kernel validates every deserialized index, binder depth, and sort from scratch.

#### Pointer-Free `comptime` Scope Management (`CtTheory`)

Because Flurry `comptime` methods operate via value-reference `self` semantics without comptime pointers, the Stage A/B builder (`CtTheory` in `packages/mml`) interns formulas directly in topological `meta.List` / `meta.Map` tables while tracking an active binder stack:
- Opening a set binder (`open_set`) or element binder (`open_elem`) pushes a unique monotonic scope token onto the active ancestor stack.
- Referencing a binder (`use_set`, `use_elem`) looks up the token in the active ancestor stack and computes its exact de Bruijn index relative to the current depth; if the token belongs to an already-closed sibling scope, construction fails immediately with `ReplayErr.LocalScope`.
- Closing the binder (`close_least`, `close_every`) pops the scope token and interns a closed DAG node carrying only normalized de Bruijn syntax.
- Compile-time proof gates (`require_derived`, `require_replayed_v1`) run the replay checker in `comptime` and invoke `meta.compilation.err` if verification fails, preventing unverified modules from compiling.

### 3.2 What the Kernel Checks

The first independently replayable fragment (Stage A) fixes a single state sort, nullary constant symbols, unary existential predecessor (`prev`), binary union (`join`), and a single outermost least fixed point (`mu`). Patterns denote sets of states. The open body $F$ may reference only this single bound set variable, while all premises and the upper bound $I$ must be closed. Every inclusion holds globally over the entire state domain, so all premises are global premises. Because union and existential predecessor are monotone operators, every well-formed open body $F$ in this fragment is monotone by construction.

The Section 1 derivation serializes in S-expression notation as follows:

```lisp
(task
  (facts (subset (prev I) I) (subset T I))
  (goal (subset (mu (join T (prev (set 0)))) I)))
(proof
  (fact 1)
  (fact 0)
  (merge 0 1)
  (park 2))
```

#### Stage A Instruction Semantics

| Instruction | Precondition Checked by Kernel | Resulting Row Judgment |
|---|---|---|
| `fact i` | `i` indexes an authorized premise in the authoritative task | Copies that premise judgment along with its premise dependency tag |
| `refl p` | `p` is a well-formed closed pattern | Derives $p \subseteq p$ (zero premise dependencies) |
| `merge i j` | Earlier rows `i` and `j` prove $A \subseteq I$ and $B \subseteq I$ with structurally identical upper bound $I$ | Derives $A \cup B \subseteq I$, taking the union of parent dependencies |
| `park i` | For the task root goal $\mu X.\, F(X) \subseteq I$, earlier row `i` equals $F(I) \subseteq I$ (computed by kernel substitution) | Closes the root goal via Knaster–Tarski least-fixed-point induction; instruction stream must end immediately |

**Step-by-Step Replay Trace of the Reachability Proof**:
1. Row `0`: `(fact 1)` copies $T \subseteq I$ with dependency `{fact 1}`.
2. Row `1`: `(fact 0)` copies $\operatorname{Pre}(I) \subseteq I$ with dependency `{fact 0}`.
3. Row `2`: `(merge 0 1)` verifies matching right-hand side $I$ and derives $T \cup \operatorname{Pre}(I) \subseteq I$ with dependencies `{fact 0, fact 1}`.
4. Row `3`: `(park 2)` substitutes the closed upper bound $I$ for `(set 0)` inside the task's root body $T \cup \operatorname{Pre}(X)$, verifies exact structural equality against Row `2`, confirms EOF, and returns `CheckedJudgment` recording `{fact 0, fact 1}`. Neither state enumeration nor program execution occurs.

**Zero-Premise Control Derivation**:
For $(\mu X.\, T \cup X) \subseteq T$, the proof sequence `refl T` (Row `0`: $T \subseteq T$), `merge 0 0` (Row `1`: $T \cup T \subseteq T$), `park 1` (Row `2`: closes goal since $F(T) = T \cup T$) succeeds with an empty premise set, demonstrating row reuse without external facts.

#### Stage A Wire Format v1 and Rejection Matrix

In the standalone Stage A binary wire format (little-endian `u32` fields, zero padding, zero trailing bytes, topological 0-based node indices):

```text
task        = "MMT1" n facts body upper node[n] (lhs rhs)[facts]
certificate = "MMP1" task-copy steps row[steps]
node        = tag a b
row         = opcode x y
```

- **Node tags**: `0 sym 0` (atomic nullary symbol), `1 0 0` (outermost $\mu$-bound set variable), `2 child 0` (existential predecessor), `3 left right` (binary union). Child indices must be strictly smaller than the current node index, and node encodings are structurally canonical.
- **Row opcodes**: `0 fact_id 0` (`fact`), `1 node_id 0` (`refl`), `2 row_a row_b` (`merge`), `3 row_id 0` (`park`).

| Malformed / Adversarial Input | Kernel Rejection Rule |
|---|---|
| `fact i` with `i >= facts` | Out-of-bounds premise index rejected |
| `merge i j` where `i >= cur` or `j >= cur` | Forward or self-referential row index rejected |
| `merge i j` with differing upper bounds $I_1 \neq I_2$ | Structural upper-bound mismatch rejected |
| `park i` followed by extra instructions | Non-terminal `park` rejected; `park` must close stream |
| `task-copy` differing from consumer's authoritative task | Tampered premise or swapped goal rejected |
| Truncated buffer or unconsumed trailing bytes | Framing / exact EOF check rejected |
| Node / step / substitution count exceeding `Limits` | Reports *incomplete* (never *proved* or *refuted*) |

#### Evolution from Stage A to Stage B

These four instructions cover only the Stage A fragment. Extensions follow [Chen and Roșu's Matching μ-Logic, Section IV and Figure 1](https://fsl.cs.illinois.edu/publications/chen-rosu-2019-lics.pdf), auditing propositional reasoning, quantifiers, symbol contexts, set substitution, and fixed-point rules group by group. Because full Matching μ-Logic validity is not generally decidable, proof search stays in untrusted strategies while the kernel remains a simple total checker.

- **Stage A**: Directly verifies all four instructions (`fact`, `refl`, `merge`, `park`).
- **Stage B**: Retains global premise lookup and Knaster–Tarski induction as primitive rules, while compiling `refl` and `merge` into derived sequences of propositional reasoning and Modus Ponens. Both designs are benchmarked on the same lemma suite across TCB code size, replay step count, and certificate byte size; keeping any dedicated shortcut rule long-term requires both an explicit soundness proof and demonstrated practical benefit.

### 3.3 Global Validity and Local Assumptions

To support both global theory axioms and path-sensitive program reasoning without unsound rule mixing, the calculus uses a two-layer sequent judgment:

$$
\Gamma;\,\Delta \vdash \varphi
$$

**Semantic Reading**: In every model satisfying all axioms in $\Gamma$ and under every variable valuation, every state that matches all patterns in $\Delta$ must also match $\varphi$. Every axiom in $\Gamma$ denotes the entire carrier of its sort under all valuations. By contrast, $\Delta$ tracks path conditions, local assumptions, and active scopes at the current state and **must never be promoted directly into $\Gamma$**. Stage A accepts strictly $\Delta = \varnothing$.

| Inference Category | Context Discipline and Side Conditions |
|---|---|
| **Local propositional reasoning & assumption discharge** | Local facts are valid only at the same state and within their active lexical scope. From $\Gamma;\, \Delta, H \vdash P$, deduction yields $\Gamma;\, \Delta \vdash H \to P$ |
| **Framing, `park`, and set-variable substitution** | Input rows must be derived under an **empty local context** ($\Delta = \varnothing$) and satisfy all substitution, positivity, and variable side conditions. Stripping local dependencies to relabel a local row as global is strictly prohibited |
| **Using global lemmas locally** | Global derivations ($\Gamma;\, \varnothing \vdash \psi$) may be weakened into any local context ($\Gamma;\, \Delta \vdash \psi$). Returning to a global judgment requires either a derivation using no local facts or discharging every local assumption into explicit implications |

#### Two-State Semantic Counterexamples (Why Empty-Δ Gates Are Mandatory)

Fix the two-state transition model with sole edge $0 \to 1$, and set $P = \{1\}$ and $Q = \varnothing$:

1. **Refuting Local Framing**: At state $0$, $0 \notin P$, so $P \to Q$ holds locally at state $0$. However, $\operatorname{Pre}(P) = \{0\}$ while $\operatorname{Pre}(Q) = \varnothing$, so $\operatorname{Pre}(P) \to \operatorname{Pre}(Q)$ is **false** at state $0$. Therefore, a local implication under $\Delta$ cannot be lifted across symbol contexts (`prev`).
2. **Refuting Local `park`**: In the same model, set $F(X) = P \cup \operatorname{Pre}(X)$ and $I = \varnothing$. Then $F(I) = P \cup \varnothing = \{1\}$. At state $0$, $F(I) \to I$ holds locally (since $0 \notin \{1\}$). Yet $\mu X.\, F(X) = \{0, 1\}$, which contains state $0$, so $(\mu X.\, F(X)) \to I$ is **false** at state $0$. Therefore, `park` requires an empty local context.
3. **Refuting Unconstrained Local Set Substitution**: Under local assumption $X$ we trivially have $\Gamma;\, X \vdash X$. Applying set substitution $[X \mapsto \neg X]$ to the conclusion alone while retaining the original local assumption $X$ would fabricate $\Gamma;\, X \vdash \neg X$, which is unsound.

#### Global Definedness vs. Local Truth

When a theory introduces the definedness symbol $\lceil \cdot \rceil$ and its axiom, the totality operator $\lfloor H \rfloor = \neg \lceil \neg H \rceil$ asserts that $H$ holds globally across the entire sort under the current valuation. **A fact $H$ holding at a single state never implies $\lfloor H \rfloor$.** [Chen and Roșu (Definition 6, Figure 1, and Theorem 14)](https://fsl.cs.illinois.edu/publications/chen-rosu-2019-lics.pdf#page=4) explicitly separate global validity from ordinary implication. Theorem 14 covers the base calculus with definedness axioms and closed premises; before generalizing deduction/discharge across $\mu$-bearing rule sets, the corresponding soundness theorems must be established separately. Phase 1 therefore retains explicit $\Gamma;\,\Delta$ contexts.

#### Closed Global Premises in Stage B v1

Stage B v1 requires all global premises in $\Gamma$ to be **closed**. Theory parameters are modeled as nullary symbols in the signature rather than free variables. Neither set substitution nor quantifier generalization may alter fixed premise parameters, and quantifier generalization must verify that the generalized variable does not occur free in any undischarged local assumption. If open global premises are permitted in a future extension, variable side conditions over actually referenced premises must be specified and enforced first.

### 3.4 Replay Results, Sharing, and Cross-Package Theorems

Every replay kernel implementation must enforce four structural invariants:

1. **Binding and Substitution**: Element variables and set variables occupy separate numbered index spaces and carry explicit sorts. Construction closures emit pure syntax; closed representations use de Bruijn indices, and the kernel independently verifies scopes, arities, and sorts. Substitution avoids variable capture, and an arbitrary set pattern must never substitute for an element variable that requires a singleton denotation.
2. **Monotonicity (Positivity)**: After expanding abbreviations, the kernel checks the polarity of every $\mu$-bound set variable recursively. Negation flips polarity. The kernel must reject $\mu X.\, \neg X$ and $\mu X.\, \mu Y.\, \neg X$, while accepting $\mu X.\, \neg\neg X$. Positivity results for an open subtree under one binding environment must never be reused under a different environment based on node ID alone.
3. **Derivation Closure**: Every row may reference only strictly earlier rows and currently permitted contexts. Certificates may never introduce new axioms or trigger host callbacks. The final row must match the externally supplied root goal. Candidate certificates carry only a task reference; the consumer supplies the authoritative task from its own context.
4. **Determinism and Resource Bounds**: The kernel checks wire version, array bounds, backward references, nesting depth, substitution work, and exact EOF. Unknown opcodes, truncated streams, and trailing bytes are rejected. Shared DAG nodes may be reused while still referenced; the executor retains rows that remain reachable. Exhausting any resource budget reports *incomplete* — the kernel reports *refuted* strictly when a verified counterexample exists.

#### DAG Representation and Complexity Metering

From Stage A onward, patterns and derivations are encoded as topologically ordered DAGs. For example, the chain $D_{i+1} = D_i \lor D_i$ requires only $d + 1$ DAG nodes at depth $d$, whereas tree expansion explodes to $2^d$ leaves.

To prevent exponential blowup while preserving soundness across shared nodes:
- **Substitution** is memoized by `(node_id, env_id)`, where `env_id` encapsulates binding depth, variable category, and substitution mapping.
- **Structural equality** is memoized by pairs of `(lhs_node, lhs_env, rhs_node, rhs_env)`.
- **Polarity checks** additionally track the current polarity sign (`positive` / `negative`).
- **Judgment reuse** verifies matching local context $\Delta$.
- **Session-Local Node IDs**: Node identifiers are meaningful only within a single replay session.
- **Independent Resource Meters**: Distinct budgets meter unique environments, materialized nodes, comparison steps, and memory allocation — because a compact input DAG can still trigger heavy expansion work under nested substitutions.

#### Polarity Check Matrix for μ-Bound Set Variables

| Pattern | Effective Polarity of Outer $X$ | Kernel Decision | Rationale |
|---|---|---|---|
| $\mu X.\, T \cup \operatorname{Pre}(X)$ | Positive (`+`) | Accepted | Union and existential predecessor are monotone |
| $\mu X.\, \neg X$ | Negative (`-`) | **Rejected** | Direct negative self-reference violates Knaster–Tarski monotonicity |
| $\mu X.\, \mu Y.\, \neg X$ | Negative (`-`) | **Rejected** | Outer $X$ occurs negatively inside nested $\mu Y$ body |
| $\mu X.\, \neg\neg X$ | Positive (`+`) | Accepted | Double negation restores positive polarity after polarity flip |
| Open node $N(X)$ shared under `+` and `-` contexts | Context-dependent | Checked per `(node_id, env_id, polarity)` | Memoizing on `node_id` alone would misclassify negative occurrences |

#### Canonical Output and Cross-Package Artifact Records

```text
CheckedJudgment = (canonical_task, conclusion, used_assumptions, used_theorems)
TheoremArtifact = (format_version, canonical_task, certificate, used_dependencies)
```

`replay` constructs `CheckedJudgment` inside the kernel via backward reachability from the conclusion row:
- Unions parent-row premise and theorem sets along referenced edges;
- Subtracts local assumptions discharged by deduction rules;
- Ignores unreferenced dead rows completely;
- Records direct lemma references by canonical identity and instantiation and traces transitive premise dependencies.

The resulting dependency set is the **exact set actually referenced by the derivation** (no search for a logically minimal premise subset is needed). Delivery checks inspect every dependency and require the root judgment to contain zero undischarged local assumptions.

#### Cross-Package Theorem Export and Consumer Re-Verification

Cross-package boundaries export strictly versioned `TheoremArtifact` records (proposed for an independent certificate section inside `.flimg` or a same-format cache). Before export, any required local assumptions are discharged into explicit implications. When a downstream package consumes an exported `TheoremArtifact`:
1. The consumer retrieves the authorized signature, theory versions, and permitted premises from **its own** import environment;
2. Verifies symbol mappings and instantiations;
3. Replays the certificate and its transitive dependencies locally;
4. Verifies that the reconstructed `used_assumptions` and `used_theorems` match the declared dependency set.

Missing evidence, forged dependency lists, unauthorized axioms, and cyclic theorem references are rejected. Mutually recursive theorem/function groups are validated atomically per Section 5.1. Neither [`pure` promises](../comptime/purity-and-normal-form.md), private constructors, nor serialized `CheckedJudgment` values passed across package boundaries ever substitute for local replay.

#### Cross-Package `TheoremArtifact` Consumer Audit Matrix

| Tampering / Failure Case | Detected By Consumer During Import | Result |
|---|---|---|
| Package B binds a colliding symbol name to a different sort or axiom | Consumer signature snapshot check | Import rejected |
| Package B injects an inconsistent axiom not in consumer's permitted premises | Authoritative premise lookup | Import rejected |
| Package B omits a used assumption from `used_dependencies` | Kernel backward dependency reconstruction mismatch | Import rejected |
| Package A and B form an unverified circular lemma dependency | Acyclic import / SCC gate | Import rejected |
| Package A changes proof strategy without altering task or valid proof steps | Local replay against unchanged canonical task | Import accepted |

---

## 4. Trusted Computing Base and Architectural Options

The architecture supports a deliberate progression across four trust-boundary levels:

| Level | Capability Gained | Remaining Trusted Components | Recommendation |
|---|---|---|---|
| **V1 · Online theorem handles** | Immediate interactive diagnostics on each combinator call | Session state, comptime VM values, and cache restoration preserving handle identity and scope | Keep for interactive authoring ergonomics |
| **V2 · Standalone certificate replay** | Consumers verify judgments without executing proof strategies | Replay kernel implementation, chosen logic rules, and authoritative premises | Build and verify first (Stage A–B) |
| **V3 · Compiler-determined tasks** | Binds verified judgments to concrete program instances and gates delivery | Additionally trusts instance enumeration, IIR-to-VC translation, and delivery checking | First program verification target (Stage C) |
| **V4 · Interpreting IIR inside the logic** | Verifies VC generation itself via general soundness theorems inside the logic | Still depends on program encoding, operational semantics fidelity, and execution correspondence | Benchmark cost on a closed fragment first (Stage D) |

### Scope of the Kernel TCB

Decoding, scope checking, capture-avoiding substitution, rule verification, context tracking, and conclusion comparison constitute the logical TCB. Strategies, macros, external solvers, and certificate generators may emit arbitrary malformed or adversarial bytes; the replay kernel must reject every invalid input independently.

The replay kernel is implemented entirely as an ordinary user-space Flurry library package ([packages/mml](../../packages/mml/README.md)) without entering sysroot or patching the compiler. It runs both at compile time (`comptime`) as a static proof gate and compiled natively to verify frozen byte streams offline. Its compiler and execution runtime remain implementation-layer dependencies. Because in-process module boundaries do not isolate arbitrary memory corruption, deployments requiring defense against in-process corruption must add process isolation and independent external re-checking.

### Scope of Program Guarantees (V3 vs. V4)

- **V3** must explicitly disclose its **translation-correctness assumption**: if the IIR-to-VC translator drops a fault edge from control flow, a mathematically sound replay kernel will still validate a proof of the wrong model.
- **V4** pins the root goal to *"this encoded program satisfies this contract under the stated operational semantics and layout,"* formalizing the VC-generation relation and its soundness theorem inside the logic and checking each instance derivation. Even in V4, an edge omitted during raw IIR-to-tree encoding must still be detected against the original frozen `IirUnit`.
- Neither V3 nor V4 alone claims formal verification of emitted native machine code (see Section 6.2 for backend transformation evidence).

### 4.1 Strategy Mounting and Post-Freeze Evaluation

Standalone mathematical proofs execute inside ordinary `comptime` calls. Program verification introduces a dedicated **one-way evaluation step executed after concrete host IIR freeze**:

1. **During Elaboration**: Strategy declarations are resolved, type-checked against the strategy signature, and stored by reference. No program proof search runs yet.
2. **After Instance Freeze and Task Registration**: Only once concrete host IIR instances are finalized and all root tasks are registered does the compiler invoke the mounted strategy.
3. **Strict Input/Output Isolation**: Inputs are restricted to a read-only task projection together with declared lemmas, hints, and layout summaries. Outputs are restricted to candidate certificate bytes and diagnostics.
4. **Prohibited Side Channels**: Strategies are forbidden from writing back types, layouts, instance selections, contracts, IR, or codegen configuration, and forbidden from re-invoking elaboration on the active instance via reflection. A strategy failure affects only proof/delivery status and never triggers an alternate semantic resolution pass.

#### Proposed Strategy Attribute Interface

```flurry
-- Proposed surface syntax (library/attrs does not yet provide attrs.verification)
^attrs.verification.strategy(my_proofs.solve)
verified fn update_slot(slot: *Slot, ok: bool) -> !WriteErr ()
where
    requires slot.is_valid(),
    outcomes modify(slot),
    ensures (ok and slot.value.* == 7u64)
        or (not ok and slot.value.* == slot.value.*'old),
{
    ...
}
```

- A function-level `^attrs.verification.strategy(...)` takes precedence over package-level build configuration defaults.
- When omitted, the driver tries built-in strategies or replays cached certificates.
- Conflicting strategy declarations at the same precedence level produce a compile error.
- Lemmas are imported through ordinary modules; `asserts`, `invariant`, `decreases`, and `'fold`/`'unfold` hints are delivered by source location. Swapping a strategy must never delete or weaken any semantic obligation.
- Note: `^attrs.verification.strategy` and associated build configuration are proposed interfaces; [`library/attrs`](../../library/attrs/README.md) does not yet provide `attrs.verification`.

#### Layered Execution Trust Model ([Proposal 0002](0002-meta-runtime-invoke-and-layered-execution.md))

| Tier | Role and Execution Boundary |
|---|---|
| **Tier 0** | Declarative rules and static certificates; zero external code executes during checking |
| **Tier 1** | Heavy strategy computation runs by default via `meta.runtime.invoke` inside a WASM sandbox with WASI I/O disabled and hard caps on fuel, memory, and return payload length |
| **Tier 2** | External subprocesses explicitly whitelisted by the project (such as standalone SMT solvers). Execution authorization grants **zero** logical axiom authority |

Cross-boundary calls copy only flat, versioned byte buffers — passing host pointers is prohibited. The host validates return lengths, decodes bytes, and runs local replay. If the sandbox is unavailable, hits a resource cap, or exits abnormally, the compiler must **never** silently fall back to host native execution. Isolation reports must separate ordinary `comptime` wrapper execution from WASM strategy body execution. Stage A also establishes an offline reference checker so CI and high-assurance builds can compare replay conclusions and actual dependencies on identical tasks and certificates (noting that offline reference replay still does not replace compiler task-provenance checking).

#### Boundary Fault Handling for Sandboxed Strategies

| Boundary Event | Required Host Behavior | Prohibited Fallback |
|---|---|---|
| Tier-1 WASM sandbox unavailable | Fail strategy execution cleanly with diagnostic | Silently running strategy as host native code |
| Fuel, memory, or return-length cap hit | Abort sandbox call and report proof *incomplete* | Treating partial buffer or timeout as verified |
| Malformed certificate bytes returned | Reject in host decoder/replay kernel with zero judgment | Trusting strategy exit code `0` as proof |
| Tier-2 whitelisted solver returns `unsat` without replayable proof | Cannot discharge MmL kernel proof alone unless explicitly disclosed in separate trust column | Granting solver implicit logical axiom authority |

---

## 5. Concrete Host IIR Verification and Delivery

Let $U$ denote a concrete monomorphized program, $C$ its specification contract, $A$ the set of permitted external premises, and $G(U, C)$ the complete set of root propositions issued by the compiler. V3 relies on translator soundness to guarantee the implication below; V4 requires a formal proof of this implication for its supported fragment:

$$
\left(\forall g \in G(U, C).\ A \models g\right)
\Longrightarrow A \models \operatorname{Satisfies}(U, C)
$$

Even when the replay kernel verifies every individual $g \in G(U, C)$ soundly, omitting a required obligation from $G(U, C)$ invalidates the implication. Acceptance testing must therefore audit task-generation coverage independently of kernel replay.

### 5.1 Task Generation and Completion

Program verification proceeds through five strictly ordered stages:

1. **Preserve Prior Verification Layers**: PTC continues handling type propositions exclusively. `safe` functions keep their existing automatic checks and budgets. [`compiler-neo` BodyIR verification](../../compiler-neo/verify/src/pipeline.fl) and [verification summaries](../../compiler-neo/fcu/src/verify_summary.fl) retain generic-phase responsibilities. Public callers observe only published contracts.
2. **Freeze Concrete Instances and Specifications**: Inputs freeze after structural validation of concrete host IIR and **before** [IIR optimization](../../compiler-neo/iir/src/pipeline.fl). Although [`IirUnit`](../../compiler-neo/iir/src/unit.fl) already records `verified_hash`, runtime checks, and `instance_drops`, it does not yet carry a complete instantiated specification side-table. Stage C retains a read-only side-table from elaboration and lowering indexed by logical instance and stable program points, attaching `requires`, `ensures`, `outcomes`, `asserts`, `assumes`, `invariant`, `decreases`, `'unfold`, `'fold`, `:label`, and source locations. Missing or dangling correspondence between source clauses and instantiated obligations leaves the task incomplete. Runtime inputs remain symbolic.
3. **Register the Full Delivery Closure First**: Starting from the main entry point, library exports, and selected test entry points, enumerate reachable **logical instances** across every dependency source listed below. Because `IirUnit.callees` stores physical keys, it cannot serve as the sole enumeration source. Every reachable `verified` instance registers its root obligations before any strategy runs. Any unclosed external target requires an authorized external contract and fulfillment basis or blocks delivery. Strategies can neither prune failure branches, swap contracts, nor evade obligations with empty returns.
4. **Handle Recursion by Obligation Modality**: Compute strongly connected components (SCCs) over the logical instance call graph. Intra-SCC coinductive hypotheses are permitted strictly for admissible safety or partial-correctness upper bounds. Existential witnesses, termination, and cost bounds follow separate rules below. Target conclusions may never be assumed directly as axioms. An SCC publishes atomically only after every member, every obligation, and every side condition passes.
5. **Enforce Delivery Gates**: When `safe` code invokes a `verified` callee, both entry checks and the callee's proof dependencies remain enforced. Missing certificates, budget exhaustion, search failures, or solver `unknown` results never discharge static proof obligations. Only language-authorized checked premises may take runtime fallback paths. Diagnostics pinpoint the concrete instance, specification label, source span, missing premises, and first invalid proof instruction.

#### Mandatory Dependency Sources in Closure Enumeration

| Dependency Source | Targets That Must Be Tracked |
|---|---|
| `call_direct`, `fn_ref`, `closure`, `call_indirect` | Direct callees, potentially called or escaping function values, closure bodies, and candidate indirect targets |
| `dyn_cast`, `dyn_call` | Concrete vtable entries, reachable trait implementations, and dynamic destructor entries |
| `cleanup_scope`, `drop_call`, `drop_call_ptr`, `drop_trait_object` | Cleanup plans for every applicable exit, drop glue, and concrete destructor methods |
| `effect_using` and direct passing | Selected effect providers, handler bodies, callbacks, and cleanup dependencies |

#### Dependency Discovery vs. Operational Semantics Support

Discovering a callee and possessing verified execution semantics for an instruction are two independent conditions. Stage C's V3 translator must explicitly declare support for every opcode in [`RawIirOp`](../../compiler-neo/iir/src/unit.fl):
- **Initial Two-Exit Supported Set**: `unit`, `lit_bool`, `lit_u64`, `local`, `block`, `let_local`, `if_op`, `return_op`, `read_ptr`, `write_ptr`, `error_wrap`, `cleanup_scope`, and resolved `drop_call`.
- **Payload Validation**: Even supported opcodes must pass checks on concrete payload, type, layout, and exit paths.
- **Explicit Incomplete Gate**: Unmodeled `intrinsic_op`, `effect_handle`, `effect_resume`, unsupported dynamic calls, and newly added unknown opcodes always evaluate to **incomplete**, even when all call targets are known. They must **never** be translated as no-op steps.

| `RawIirOp` Group | Stage C V3 Translator Status | Handling on Unsupported Payload or Variant |
|---|---|---|
| `unit`, `lit_bool`, `lit_u64`, `local`, `block`, `let_local` | Supported (initial two-exit set) | Reject if concrete type or layout is outside modeled scalar/slot subset |
| `if_op`, `return_op`, `error_wrap` | Supported (initial two-exit set) | Reject if exit tag or error-row structure mismatches task contract |
| `read_ptr`, `write_ptr` | Supported (initial two-exit set) | Require valid slot/footprint/generation ownership checks |
| `cleanup_scope`, resolved `drop_call` | Supported (initial two-exit set) | Track ordered cleanup events along every applicable exit |
| `intrinsic_op`, `effect_handle`, `effect_resume`, unsupported dynamic calls, unknown ops | **Explicitly Incomplete** | Block delivery as incomplete; never emit a no-op transition |

#### Recursion Counterexample and Modality-Specific Rules

Consider a diverging function `spin()` whose sole action is calling itself recursively. In an abstract semantics permitting divergence, `spin()` has no finite terminal states:
- `must (result == 42)` holds vacuously (there are zero finite terminal observations);
- `may (result == 42)` and `atom (result == 42)` are both **false** (no finite observation exists).

If a verifier blindly admitted the full self-contract as a recursive hypothesis, it could fabricate a spurious witness claiming `spin()` returns `42`. (Note: this example isolates outcome modalities; actual stack exhaustion or runtime aborts still require modeling.)

Accordingly, recursion is governed by three modality-specific rules:

| Obligation Modality | Admissible Recursion Rule | Forbidden Shortcut |
|---|---|---|
| **`must` upper bounds** | Monotone, admissible recursion rule proving base approximation, inductive preservation, and limit closure (or equivalent guarded coinduction) | Empty terminal set never waives fault-safety or progress obligations |
| **`may`, non-empty part of `atom`, and tight cost witnesses** | Actual finite execution witness, or SCC-level well-founded measure (e.g., `decreases`) verified to decrease strictly along **every recursive call relied upon by the witness** (presence of one finite path does not require all other paths to terminate) | Extracting existential witnesses from non-decreasing cyclic hypotheses |
| **`terminates` and all-execution finite total cost** | Well-founded descent across **all** relevant recursive paths (or equivalent finiteness proof); note [`budget`](../../formal/Flurry/Cost.lean) constrains only existing terminal traces as a universal upper bound and does not imply termination; `WorstCase` additionally requires an admissible input per problem size and an actual observation reaching the upper bound | Inferring termination from a partial-correctness `budget` upper bound |

### 5.2 Task Identity and Caching

The canonical logical task structure is defined by five orthogonal components (wire/disk encoding specified separately):

```text
subject   = package and declaration, type and value arguments, runtime identities and substitutions
target    = TargetSpec, effective ABI, layout, enabled target features
semantics = frozen IIR, instantiated specification, assumptions, InstanceDrop, selected impls,
            callee contracts, semantics version
context   = signature, theory versions, permitted premises, dependency judgments
request   = subject, target, semantics, context, expected root, rule version
```

#### Normalization and Physical-vs-Logical Key Isolation

1. **Complete Target Characterization**: [`TargetSpec`](../../compiler-neo/base/src/effects.fl) currently records architecture, OS, environment, object format, endianness, and pointer width. Task identity additionally includes effective ABI, data layout, and enabled `target_feature` flags.
2. **Canonical Drop and `quote` Normalization**: Instructions, methods, receiver types, and arguments inside [`InstanceDrop`](../../compiler-neo/iir/src/lower_drop.fl) must be canonicalized per instance without persisting session-local pool IDs. Runtime-dependent `quote` identities, equalities, and substitutions are preserved exactly, while semantically neutral binder alpha-renaming is permitted.
3. **Physical Key Sharing Must Not Collapse Logical Task Identity**: [`PhysicalCodegenKey`](../../compiler-neo/iir/src/keys.fl) uses [`EnvAbiKind`](../../compiler-neo/iir/src/keys.fl) and its [classification logic](../../compiler-neo/iir/src/mono.fl) to distinguish `empty_env` (no runtime environment delivery needed) from `pointer_slots` (runtime pointer slots required):
   - Both the default allocator (`std.mem.DefaultAllocator.default`) and a static custom allocator may omit physical environment slots (`empty_env`), yet their logical identities and error rows (`DecideAllocErr`) differ critically (see [`std.mem`](../../library/std/mem/allocator.fl)).
   - Cache-isolation tests must hold the declaration, erased ABI, `EnvAbiKind`, and dispatch summary fixed while varying contract-significant custom allocator identities or dependencies across two `pointer_slots` instances. Even when two instances share an identical `PhysicalCodegenKey`, their logical verification tasks remain strictly distinct. The same separation applies to instances sharing physical codegen while carrying distinct type invariants. Never assume two instances share a `PhysicalCodegenKey` solely because both classify as `pointer_slots`.

#### Physical Codegen Key vs. Logical Verification Task Isolation

| Instantiation Pair | `EnvAbiKind` | Can Share `PhysicalCodegenKey`? | Must Have Distinct Logical Task? | Reason |
|---|---|---|---|---|
| `DefaultAllocator.default` vs. static custom allocator | Both `empty_env` | Potentially same erased physical layout | **Yes** | Distinct `Id<allocator>` and `DecideAllocErr` error rows (`![] T` vs. `![AllocErr] T`) |
| Two `pointer_slots` custom allocators with different contract invariants | Both `pointer_slots` | Only if decl, erased ABI, env kind, and dispatch summary all match | **Yes** | Distinct runtime `quote` identity and allocator-dependent obligations |
| Two newtype instances with identical physical representation but different refinements | Same | Yes (erased representation) | **Yes** | Distinct type invariants in `semantics` |
4. **Replayable Cache Discipline**: Caches persist replayable candidate certificates rather than trusted pass bits. On cache lookup, the consumer rebuilds the current canonical task from scratch, uses digests solely as lookup indices, and verifies exact structural equality and dependencies via replay. Changing target features, cleanup plans, callee contracts, or premises rebuilds the task. Changing a strategy implementation invalidates only the construction cache — existing valid certificates still replay cleanly against unchanged tasks. Stale success flags never discharge an obligation alone.

---

## 6. Relationship to Existing Semantics and Sibling Proposals

### 6.1 OSL and Proposal 0012

Program verification follows the concrete host IIR and OSL semantics established in [Safety Tiers](../program-verification/safety.md), [Contracts and Verification](../resource-management/contracts-and-verification.md), and [Program Verification Design Vision](../program-verification/design-vision.md). Matching μ-Logic provides a candidate logical foundation for expressing and checking those rules; full semantic correspondence proofs for encoding OSL into MmL remain an open milestone.

#### Entry-Indexed Modal Encoding

Phase 1 adopts an **entry-indexed modal encoding**. Fix a concrete program $c$ and an entry state snapshot $h$, and let $R_c(h, o)$ denote that $c$ starting from $h$ can finitely produce observation $o$ (comprising exit tag, exit heap, and ordered event trace). At the fixed entry $h$, the three outcome modalities expand as:

$$
\begin{aligned}
\operatorname{must}_h(q) &\equiv \forall o.\ R_c(h, o) \to q(o) \\
\operatorname{may}_h(q)  &\equiv \exists o.\ R_c(h, o) \land q(o) \\
\operatorname{atom}_h(q) &\equiv \operatorname{must}_h(q) \land \operatorname{may}_h(q)
\end{aligned}
$$

These modalities quantify over reachable terminal observations along $R_c(h, \cdot)$ and are distinct from the global validity modality of Section 3.3. Phase 1 accepts only outcome-assertion fragments with proved equivalences and avoids introducing powerset or comprehension axioms for arbitrary outcome sets.

1. **Default Coverage**: Normal returns, optional absence (`null`), and permitted error exits default to universal coverage — every actual observation must satisfy the corresponding postcondition. Following `within (casesAt ...)` in [`Logic.lean`](../../formal/Flurry/Logic.lean), `outcomes case` selects the first matching effect upper bound at the same entry and checks events in order, including cleanup events. It does **not** automatically require two separate existential witnesses, and the outcome-splitting shorthand in [Proposal 0012](0012-ho-dosl-nir-verification.md) must respect this distinction. For example, when a buffer already has sufficient capacity and never allocates, permitting `AllocErr` in the error row does not demand an allocation-failure witness at that entry.
2. **Explicit Witnesses**: Existential reachability obligations are emitted only when the specification explicitly demands reachability, non-emptiness, or tightness. [`vc_split`](../../formal/Flurry/VC.lean) decomposes two `atom` outcomes at the same entry into safety, universal coverage, and individual reachability witnesses (witnesses are allowed to overlap). General outcome splitting requires a separate encoding proof and cannot apply this special case unconditionally.
3. **Spatial Permissions and Aliasing**: Disjoint resource splitting is justified only by fulfilled `separated` predicates, layout-proved non-overlapping ranges, independent local stack slots, or freshly allocated unshared exclusive blocks — checking footprints, generations, and permission fractions together. Ordinary Flurry pointers permit sequential aliasing: two pointer parameters never imply separation on their own, and holding exclusive ownership of one block does not alone prove another view cannot alias it. Applying the Frame Rule additionally requires safety, locality, and frame-preservation proofs. Sharing a DAG node inside a logical derivation never duplicates an affine `Once` resource.

Normal returns, optional absence, error returns, verification failures, invalid memory accesses, and runtime aborts are modeled as distinct exit categories, separating behavioral upper bounds, event ordering, resource delivery, and failure preservation. Universal claims over finite terminal states never rule out stuckness or infinite execution; fault reachability, progress, and termination require explicit individual obligations. Algebraic effects follow existing direct-passing and checked-premise boundaries.

#### Spatial Separation and Frame Rule Boundary Examples

```flurry
-- REJECTED for Frame Rule: ordinary pointer parameters p and q may alias sequentially;
-- exclusive ownership of p alone does not prove q points to a disjoint block
verified fn write_without_separation(p: *u64, q: *u64) -> () {
    p.* = 7u64;
    -- Cannot frame q.* unchanged without an established separation fact
}

-- VALID for Frame Rule: explicit separation premise justifies disjoint footprint splitting
verified fn write_with_separation(p: *u64, q: *u64) -> ()
where
    requires separated(p, q),
    ensures p.* == 7u64 and q.* == q'old.*,
{
    p.* = 7u64;
}
```

### 6.2 Proposal 0013 and Transformation Evidence

[Proposal 0013](0013-pipeline-projection-and-native-compilation-stack.md) imposes strict verification gates on post-IIR backend optimizations applied to `verified` functions. Initial root goals in Proposal 0014 cover only the frozen pre-optimization host IIR instance. Extending formal guarantees across an optimization pass requires explicitly binding:
- source and target IR units;
- applicability preconditions;
- active target features and ABI environment;
- the exact preserved observation relation —
accompanied by a proof that the transformation preserves that relation.

#### Disclosing `ProofCert` vs. Replayable Derivations

The existing [`ProofCert`](../../compiler-neo/egraph/src/proof_cert.fl) record stores rule identifiers, solver metadata, and digests; those fields alone are insufficient to reconstruct an MmL derivation. Two explicit trust paths are supported and **must always be reported separately** rather than collapsed into a single boolean "verified" flag:

| Delivery Report Column | Recorded Values | Trust Interpretation |
|---|---|---|
| `source_iir_proof` | e.g., `MmLReplayed` | Root host IIR obligations replayed by the standalone MmL kernel |
| `backend_transform_trust` (per transform) | `NotApplied` / `NamedDedicatedChecker(domain)` / `ReplayedRefinement` | Separates transforms that did not fire, transforms trusting an explicitly named solver/checker on its authorized domain, and transforms backed by a replayed refinement derivation |
| `reference_lowering_trust` | Explicit baseline lowering dependency | Discloses trust placed in the unoptimized reference lowering itself |

- On `verified` instances, optional rewrites failing applicability validation must not be applied; mandatory transformations missing required evidence block delivery of the corresponding post-transform guarantee.
- Before accepting transformation evidence, the consumer must reconstruct the canonical LHS, RHS, preconditions, applicability domain, target environment, preserved observation relation, and solver version/parameters directly from the actual transformation and match every field against the evidence (validating only the certificate's self-digest does not bind it to the active transform).
- Implementation prioritizes generating replayable proofs for pure structural transformations first, then evaluating translation costs for external solver proof traces.

#### Illustrative Multi-Column Delivery Report Comparison (R6)

```text
-- Case 1: Posterior rewrites disabled on verified fn update_slot
source_iir_proof        = MmLReplayed(task_digest=0x..., premises=[base_osl_v1])
backend_transform_trust = [ (egraph_posterior, NotApplied) ]
reference_lowering_trust = ReferenceLowering(target=x86_64_linux, version=v1)

-- Case 2: Posterior rewrite applied with SMT solver certificate (explicitly separated from MmL replay)
source_iir_proof        = MmLReplayed(task_digest=0x..., premises=[base_osl_v1])
backend_transform_trust = [
    (flow_structural_fold, ReplayedRefinement(cert_digest=0x...)),
    (egraph_bitvec_rule_42, NamedDedicatedChecker(solver=bitwuzla_0_7, domain=bv64_exact)),
]
reference_lowering_trust = ReferenceLowering(target=x86_64_linux, version=v1)
```

---

## 7. Evidence and Staged Acceptance

### Current Implementation and Experimental Evidence

1. **Stage A and Stage B Pure User-Space Library Implementation**: [`packages/mml`](../../packages/mml/README.md) is implemented as an ordinary user-space Flurry package with zero sysroot privileges and zero compiler modifications, providing:
   - Wire-format v1 global positive fragment standalone runtime replay (supporting Flurry's runtime-dependent `Allocator` and `DecideAllocErr` paradigm) plus offline Python reference differential checking;
   - Single-state-sort typed calculus and same-signature theorem import verification;
   - Pure compile-time pointer-free scoped DAG builder `CtTheory` (automatically computing de Bruijn indices and rejecting sibling-scope binder escapes) and static compile-time proof gates `require_derived` and `require_replayed_v1`.
2. **Stage C–D Offline Semantic and User-Space Model Experiments**: A two-exit single-slot program is modeled as a pure domain theory in [`packages/mml` user-space tests](../../packages/mml/src/deduction_tests.fl) without modifying the compiler driver; the [Stage D Lean comparison](../../formal/README.md#proposal-0014-阶段-d--两出口单槽片段) formalizes and benchmarks V3 vs. V4 trust boundaries, fault injection, and replay overhead over the shared post-order program `formal/slot-v1.sexp`. These experiments neither expand the approved Stage A delivery scope nor imply completion of compiler-side host IIR task issuance (Section 5) or full R1–R6 acceptance.

   In that Stage D Lean fault-injection matrix over the two-exit single-slot program:
   - **Valid program + complete certificate**: accepted by both V3 and V4.
   - **Injected extra write on failure exit (preserved in both program and VC)**: rejected by both V3 and V4.
   - **Injected write edge omitted only from the failure VC**: accepted by V3 (exposing V3's VC-translation trust assumption), **rejected by V4** (caught by replaying operational steps against the encoded program tree).
   - **Injected write edge omitted already during raw IIR-to-program-tree encoding**: accepted by both V3 and V4 (showing why raw frozen `IirUnit` encoding fidelity remains an explicit audit boundary in both versions).
   - **Valid program missing a terminal step in the path certificate**: inapplicable to V3 (no path certificate), **rejected by V4**.
3. **Early Prototype Experiment**: The [initial prototype and verification scripts](https://github.com/Finlifin/luna/blob/5630a41977d20b4a931509c3bb8d951ba6f02c02/tmp/mml-design/README.md) (commit `5630a419`) can be run from the root of a checkout of that commit using Stage-0 `luna` and the real sysroot.

```sh
python3 -B tmp/mml-design/verify.py
```

The prototype verified one conditional reachability theorem and one zero-premise theorem inside the same `comptime` VM, rejected all 13 adversarial mutations as expected, and proved a distinct conditional theorem with the same proof instructions after swapping both the goal and corresponding premises. Across all 256 independently enumerated two-state transition combinations, 112 satisfy the inductive premises and 32 also satisfy entry disjointness (see [experiment record](https://github.com/Finlifin/luna/blob/5630a41977d20b4a931509c3bb8d951ba6f02c02/tmp/mml-design/evidence.md)). Finite enumeration does not establish kernel soundness, and that early prototype lacked standalone replay, the general MmL calculus, and real program delivery integration.

### Staged Acceptance Matrix (Stages A–D)

| Stage | Independently Verifiable Deliverables | Mandatory Rejection / Detection Cases |
|---|---|---|
| **A · Standalone Replay** | Consume wire task and certificate bytes without loading strategies or the `comptime` VM; reconstruct both Section 3.2 judgment classes | Out-of-bounds references, tampered premises, swapped goal, truncated input, trailing bytes, resource budget exhaustion |
| **B · Extensible Logic** | Freeze supported rule list and side conditions; supply model-relative soundness argument; derive lemmas in Flurry | Variable capture, negative recursion, element/set variable confusion, local assumption leakage, cross-theory axiom smuggling |
| **C · Instance Delivery** | Concrete two-exit function writing an authorized slot on success and preserving old value & generation on failure; compare entry-by-entry against finite reference semantics and validate caller delivery | Dropped error exit, extra write on failure, duplicate cleanup, wrong allocator identity reuse, cyclic self-proof, missing dependency certificate |
| **D · Shrinking the TCB** | Compare V3 and V4 on the identical closed IIR fragment, publishing assumptions, certificate size, checking steps, peak memory, and runtime | Inject program-encoding dropped edge vs. VC-generation dropped edge separately and demonstrate which class each version catches |

### Review Contrast Acceptance Suite (R1–R6)

The following contrast scenarios distinguish design choices during review and define downstream acceptance requirements (distinct from the early prototype results above):

| ID | Adversarial Input and Expected Behavior |
|---|---|
| **R1** | Reject local Framing using the Section 3.3 two-state model. Separately reject `park` and set substitution from undischarged local assumptions. Verify rejection of nested negative polarity, multi-value substitution for element variables, sibling binder escape, and bounded replay metering on shared DAGs |
| **R2** | Inject strategy budget exhaustion, malformed return payloads, and omitted error or cleanup edges during translation. The first two must produce zero judgments; the latter two must be caught by coverage auditing or entry-by-entry comparison against [Lean finite semantics](../../formal/Flurry/Semantics.lean). Explicitly distinguish automatic rejection from differential-audit detection |
| **R3** | Package A exports a conditional theorem; Package B renames colliding symbols, adds inconsistent axioms, or forges dependencies; Package C rejects using Package B's artifact for the original task. Changing only the proof strategy while keeping judgment and evidence valid continues to replay cleanly |
| **R4** | Sufficient capacity requires no allocation-failure witness. Two potentially aliasing pointer parameters cannot invoke the Frame Rule without separation proof. Reject `spin` self-witnessing while permitting an independent finite witness to coexist with another diverging path |
| **R5** | Unproved instances reachable solely via function values, vtables, or destructors still block delivery. Identical `PhysicalCodegenKey` with distinct logical identity — or changes to postconditions, target features, or cleanup plans — invalidate stale cached success markers |
| **R6** | Compare multi-column delivery reports on the same function with posterior rewrites disabled vs. enabled. Changing LHS/RHS, premises, or target features prevents old evidence from certifying the new transform even if the record's own digest is recomputed |

**Roadmap Scope Summary**: Stages A through C form the recommended initial program-verification roadmap. Stage D currently has single-slot Lean benchmark data only and no compiler-wide performance conclusions yet. This proposal introduces **no** new syntax keywords, function ABIs, built-in packages, or standalone CLI tools.

---

## 8. Multi-Party Review Issues

The six review items below align 1-to-1 with the R1–R6 acceptance contrasts in Section 7. Round 1 review approved Stage A's architectural boundaries; subsequent stages remain subject to independent acceptance review.

| ID | Open Design Question | Proposal Leaning | Alignment with Staged Gates |
|---|---|---|---|
| **R1 · Logic** | Which of the four fragment instructions belong in the long-term kernel, and which should derive from a smaller base calculus? | Stage A checks all four directly; Stage B prefers deriving `refl` and `merge` from propositional reasoning + Modus Ponens | Benchmarked directly on TCB size, steps, and byte length in Stage B |
| **R2 · Trust Boundary** | Is V3's translation-correctness assumption acceptable for Phase 1? Is an independent process or second implementation required for re-checking? | Restrict V3 to an explicit supported opcode set, follow Proposal 0002 layered sandboxing for strategies, and pair with an offline reference checker | Verified via Stage A offline checker + Stage C coverage audits + Stage D V3/V4 fault injection |
| **R3 · Language & Libraries** | Are ordinary `comptime` functions sufficient to express theories with binders? How do cross-package lemmas carry context? | Explicit mounting, exporting versioned canonical tasks and certificates replayed locally by consumers against their own import environments | Verified via `CtTheory` scope checks and `GlobalTask.check_import` in Stages A–B |
| **R4 · Resources & Outcomes** | When does each outcome branch in Proposal 0012 require universal coverage vs. an existential reachability witness? Which facts justify separation and local reasoning? | Entry-indexed modal encoding; default universal coverage; emit witness obligations only when explicitly demanded by spec | Verified against `Logic.lean` / `VC.lean` and Stage C two-exit single-slot tests |
| **R5 · Compilation & Delivery** | How are missing instances, dropped exits, and recursive dependencies caught independently? Which input changes invalidate a task? | Separate verification of specification side-table and instance closure; modality-aware SCC recursion rules; logical task identity separate from `PhysicalCodegenKey` | Verified via Stage C instance closure, allocator identity isolation, and `spin` counterexamples |
| **R6 · Backend** | Should Proposal 0013's specialized transformation evidence translate into MmL derivations, or list dedicated trusted checkers separately? | Separate multi-column disclosure binding dedicated checkers to exact canonical transform fields, progressively translating pure structural transforms into replayable proofs | Verified via R6 multi-column delivery reports and tampered-transform rejection tests |
