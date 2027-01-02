# Contracts, Inference, and Verification

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/resource-management/contracts-and-verification.md)

## Overview

A safe call requires knowing three things up front: what entry conditions must hold before the call begins, what memory and external behavior the call may perform, and what state, resource responsibilities, and preservation guarantees each exit path leaves behind. Callers verify themselves against this contract directly without repeatedly unfolding or re-analyzing the callee's implementation.

Everyday bounds checks, struct field separation, and affine resource delivery are checked automatically by the `safe` verifier. More intricate algebraic or structural invariants are supplied through explicit contracts and `verified` proofs, while properties that can be legally decided at runtime can be established ahead of use through checked `assumes` statements.

## Syntax

```text
verification_clause -> requires (':' id)? expr
    | ensures (':' id)? expr
    | invariant (':' id)? expr
    | decreases (':' id)? expr
outcome_clause -> outcomes outcome_expr
outcome_case -> case (':' id)? (expr | else) '=>' expr
assumes_statement -> assumes (':' id)? expr
asserts_statement -> asserts (':' id)? expr
spec_function -> spec fn id(parameter*) (-> expr)? clauses? (block | '=' expr)
program_predicate -> predicate id(parameter*) (-> expr)? clauses? block
verified_function -> verified fn id(parameter*) (-> result)? clauses? block
```

### Syntactic Rules and Clause Roles

- **Shared productions**: `parameter`, `result`, and `clauses` follow the global function grammar.
- **Specification-layer declarations**: Both `spec fn` and program `predicate` live strictly in the specification layer and are **never** annotated with `comptime`.
- **Diagnostic labels (`:label`)**: To make failed obligations pinpointable in diagnostics, `requires`, `ensures`, `case`, `asserts`, `assumes`, `invariant`, and `decreases` all accept an optional `:label` suffix—for example, `requires:non_empty`, `case:need_realloc`, or `invariant:sorted_prefix`.
- **Predicate folding/unfolding in `verified` bodies**: Inside a `verified fn` body, unfolding and folding abstract separation-logic predicates reuse the global postfix take-view syntax (`expr'unfold` and `expr'fold`).

| Construct | Layer / Tier | Evaluation Context | Primary Role |
|---|---|---|---|
| `requires (:label)? P` | Contract clause | Entry snapshot $\sigma_0$ | Precondition that every caller must discharge before invocation |
| `ensures (:label)? P` | Contract clause | Exit state $\sigma_1$ (with `'old` for $\sigma_0$) | Postcondition guaranteed by the callee on the corresponding exit |
| `invariant (:label)? P` | Loop clause | Loop header across iterations | Inductive invariant maintained by every loop iteration |
| `decreases (:label)? e` | Loop / recursion clause | Well-founded measure | Termination measure proving finite completion |
| `outcomes ...` | Contract clause | Entry snapshot $\sigma_0$ | Upper bound on memory effects (`read`, `write`, `kill`, `system`) and conditional `case` branches |
| `asserts (:label)? P` | Statement | Current program point | Static proof obligation that `P` already holds on all incoming paths |
| `assumes (:label)? P` | Statement | Current program point | Checked precondition: verified statically if already proved, otherwise checked synchronously at runtime |
| `spec fn` | Specification layer | Logical / view / effect abstraction | Pure specification helper (e.g., `MemoryView`, `MemoryEffect`, `reach_subset`) |
| `predicate` | Specification layer | Program-state predicate | Named boolean predicate over program values and observable state |
| `verified fn` | `verified` tier | Host pipeline IIR (instantiated) | Function whose full functional and OSL specification is formally proved per concrete instantiation |

## Formal Definition

### The Four Parts of a Contract

A complete call contract consists of four orthogonal components:

| Component | What the Caller Must Know or Obtain |
|---|---|
| **Entry requirements** | Preconditions for memory access, arithmetic legality, runtime environment, and responsibility transfer |
| **Behavior upper bound** | Upper bound on regions read, modified, or killed, plus externally observable effects |
| **Exit relations** | State facts, resource statuses, and region-preservation guarantees holding on normal and alternative exits |
| **Result delivery** | External reachability dependencies, initialization status, and affine responsibilities carried by return values and externally written outputs |

**Effect upper bounds never substitute for the other three components.** Knowing only what regions a function might touch does not establish its preconditions, postconditions, or preservation guarantees. In particular, two unknown callbacks sharing the exact same function type signature do not automatically share the same guarantees about preserving an outer buffer or maintaining an invariant.

#### Anatomy of a Complete Four-Part Contract

```flurry
pub fn replace_at(buf: *Slice<i32>, index: usize, next: i32) -> i32
where
    -- 1. Entry requirements: index must be in bounds at entry snapshot σ0.
    requires:in_bounds index < buf.len.*,
    -- 2. Behavior upper bound: reads descriptor and slot `index`, writes only slot `index`.
    outcomes read(buf) and read(buf.data.*'refcell(index)) and write(buf.data.*'refcell(index)),
    -- 3. Exit relations: target slot holds `next`, and return value equals the entry value.
    ensures:updated buf.*[index] == next
{
    -- 4. Return delivery: returns an independent i32 (no external reachability dependency).
    let prev = buf.*[index];
    buf.*[index] = next;
    prev
}
```

Each part serves a distinct verification consumer:
- Callers check **entry requirements** against their pre-call state before issuing the call.
- Callers intersect **behavior upper bounds** against their own live views to decide which unrelated variables and facts survive across the call.
- Callers import **exit relations** into their post-call fact base $\mathcal{F}$ for downstream proofs.
- Callers attach **result delivery** obligations (reachability edges in $G_D$ and affine ownership in $G_R$) to the returned value.

### Default Inference and the Cubic Polynomial Fragment

#### Visibility and Inference Boundaries

Contract inference follows the uniform visibility boundary shared with [Memory Effects](memory-effects.md) and [Reachability Dependencies and Validity](reachability.md#interface-boundaries-and-inference-boundaries):

- **Package-private functions and local closures**: The compiler automatically infers precise summaries directly from the body's state transitions, memory effects, and return dependencies.
- **Public and dispatch interfaces (`pub fn`, `case def`, `trait` interfaces)**: The compiler performs **no body-based inference**. Every entry requirement, memory-effect upper bound, and return reachability dependency must be self-contained in the interface signature.

#### The Cubic Multivariate Polynomial Algebraic Fragment in `safe`

Automatic arithmetic reasoning in `safe` is deliberately restricted to a **deterministic multivariate polynomial algebraic fragment of total degree at most 3**, bounded by hard limits on expanded monomial count and inference steps.

**Why a deterministic bounded fragment rather than a general SMT solver**:

- Over the mathematical integers $\mathbb{Z}$, permitting simultaneous quadratic equations already suffices to encode arbitrary higher-degree Diophantine equations, which is undecidable.
- Over the reals $\mathbb{R}$, Cylindrical Algebraic Decomposition (CAD) has doubly exponential worst-case complexity and discards integer divisibility properties needed for bounds and stride proofs.

Accordingly, `safe` does **not** invoke a black-box SMT solver in the compiler frontend. Instead, it runs a deterministic, polynomial-time layered algebraic pipeline:

1. **Canonical Normalization and Hard Gate**:
   - Expressions are expanded into canonical sums of monomials.
   - Compile-time known constants (such as `sizeof(T)` or literal strides) contribute only to monomial coefficients and do **not** increase polynomial degree. Each runtime dimension variable contributes degree 1.
   - Whenever any term reaches total degree $> 3$ or the expanded term count exceeds the fixed budget, the solver immediately truncates the subexpression to an opaque symbolic atom and returns `Unknown`. This hard gate prevents higher-degree nonlinear problems from being smuggled into the analyzer via chains of intermediate equalities.
2. **Machine-Overflow Pre-Gate**:
   - Every ordinary machine arithmetic operation must discharge its no-overflow, non-zero divisor, and target range preconditions over mathematical integers $\mathbb{Z}$ **before** executing.
   - A program may never execute a potentially overflowing multiplication first and then compare the wrapped machine result afterward to argue safety.
3. **Linear Layer (Degree 1)**:
   - Difference constraints, Octagon domains, and lightweight linear reasoning handle routine array indexing, slice splitting, loop offsets, and capacity invariants with minimal overhead.
4. **Restricted Degree 2–3 Algebraic Rules**:
   - **Quotient-remainder recovery**: From `h <= n / w` and `w > 0`, directly deduces `h * w <= n`.
   - **Non-negative monotone products and algebraic factoring**: Directly handles 2D matrix indexing (`y * width + x < height * width <= n`) and 3D tensor addressing (`(z * height + y) * width + x < depth * height * width <= n`).

| Degree / Property | Handled Automatically by `safe`? | Behavior on Exceeding Fragment or Budget |
|---|---|---|
| Degree 0 (compile-time constants, `sizeof(T)`) | Yes (coefficients only; adds 0 to degree) | N/A |
| Degree 1 (linear offsets, slice splits, capacities) | Yes (Difference / Octagon / linear layer) | Returns `Unknown` if budget exceeded |
| Degree 2 (2D grid/matrix addressing, `h <= n / w`) | Yes (quotient-remainder + monotone product rules) | Returns `Unknown` with simplified residual inequality |
| Degree 3 (3D tensor addressing `d * h * w <= n`) | Yes (chained quotient-remainder + factoring) | Returns `Unknown` with simplified residual inequality |
| Degree $\ge 4$ (4D products, general nonlinear) | No (truncated immediately to opaque atom) | Uniformly returns `Unknown`; never guesses or invokes SMT |

This restriction governs **only `safe`'s automatic prover**—it imposes no restriction on what computations a Flurry program can express or execute. Whenever a query exceeds degree 3 or exhausts its budget, the verifier uniformly reports `Unknown` and prints the simplified residual inequality in the diagnostic, guiding the author to add an intermediate precondition, insert a checked `assumes`, or prove the property in `verified`.

#### Step-by-Step Pipeline Trace on 3D Indexing

To see how the four pipeline stages cooperate deterministically on `offset = (z * height + y) * width + x < n`:

1. **Stage 1 (Normalization & Hard Gate)**: Expands `(z * height + y) * width + x` into `z * height * width + y * width + x`. Maximum monomial degree is `deg(z * height * width) = 3 <= 3`, and monomial count is `3` (within budget). Any `sizeof(i32) = 4` stride multiplier is a degree-0 coefficient and does not raise degree.
2. **Stage 2 (Machine-Overflow Pre-Gate)**: Before executing `plane = width * height`, checks `height <= n / width` and `width > 0` to prove `0 <= width * height <= n <= usize.MAX`. Before `row = z * height + y`, proves `z < depth` and `y < height` imply `row <= (depth - 1) * height + (height - 1) < depth * height`.
3. **Stage 3 (Linear Layer)**: Discharges `0 <= x < width`, `0 <= y < height`, `0 <= z < depth`, and strict positivity of dimensions.
4. **Stage 4 (Degree 2–3 Rules)**:
   - Quotient-remainder recovery on `height <= n / width` ($w > 0$) yields `plane = width * height <= n`.
   - Quotient-remainder recovery on `depth <= n / plane` ($\text{plane} > 0$) yields `depth * plane = depth * height * width <= n`.
   - Non-negative monotone product combines `row < depth * height` with `x < width` to yield `row * width + x < depth * height * width <= n`, discharging `offset < n`.
5. **Contrast at Degree 4**: Attempting to prove `a * b * c * d <= n` directly in a single `safe` query hits Stage 1's degree-3 hard gate immediately, truncating the monomial to an opaque atom and returning `Unknown` without exponential search.

### `asserts` and Program-Point Facts

An `asserts P` statement asserts a **static proof obligation**: every reachable control-flow path arriving at that program point must already satisfy `P`.

- **Forward-only justification**: Proof evidence comes strictly from the state and facts established prior to that point. A subsequent statement can never retroactively justify an earlier `asserts`.
- **Observation-only predicate (effect/purity whitelist)**: `P` in `asserts`, `requires`, `ensures`, `invariant`, and `decreases` is checked via an **effect/purity-system whitelist** rather than a local AST assignment blacklist. Only provably side-effect-free `pure` expressions and side-effect-free `Drop` cleanups are permitted; calls to impure or argument-mutating (`P2`) functions, unverified trait witness calls, effectful operations, and `resume` are rejected.
- **Fact publication**: Once `asserts P` is proved, subsequent statements may rely on `P` as long as none of the storage locations or state versions supporting `P` are invalidated.

```flurry
var x = 0i32;
asserts x == 0i32;
x = x + 1i32;
asserts x == 1i32;
```

If a later write mutates `x` (or mutates a region that cannot be proven separated from `P`'s dependencies), the earlier fact `x == 1i32` is immediately invalidated and cannot justify subsequent `asserts` without re-establishing it.

### `assumes` and Runtime Checks

An `assumes P` statement establishes a **checked precondition** at the current program point. Its semantics are strictly specified across all compiler configurations:

1. **Universal predicate legality**: Every build mode checks that `P` is a legal, side-effect-free program predicate over currently valid observable state.
2. **Static elimination only when independently proved**: The compiler may eliminate the runtime check for `assumes P` **only** if `P` has already been independently proved on all incoming paths *before* reaching the `assumes` statement.
3. **Mandatory synchronous runtime check when unknown**: Whenever `P` is statically `Unknown`, the compiler **must** emit a synchronous runtime evaluation of `P` immediately before any operation relying on `P`. If `P` lacks a legal executable decider, code depending on `P` cannot be delivered.
4. **Build-mode and optimization-level invariance**: `--build-mode`, `--package-build-mode`, and `-O0` through `-O3` **never** weaken this rule. If `assumes index < n` is the sole proof basis for a safe array index, the runtime check must remain intact even in release builds at `-O3`. Once an `assumes` check succeeds, redundant identical checks under the exact same unchanged state version may be eliminated.
5. **Strict separation from debug assertions and `unsafe` trust**:
   - Debug-only assertions may **never** supply facts to safety proofs.
   - Unchecked, unproved trust assumptions require an explicit `unsafe` boundary.
   - Neither behavior can ever be obtained by changing build flags on ordinary `assumes`.
6. **Exact scope of published facts**:
   - A passing check publishes **only** the mathematical/program fact it actually verified.
   - It can never create ownership, restore a moved-out value, or resurrect a pointer bound to an invalidated generation (`GenId`).
   - The failure path may never rely on the success fact, and a failing runtime check is **not** equivalent to evaluating the predicate to an ordinary boolean `false` return value.
7. **State-version binding and concurrency**:
   - Facts published by `assumes` are tagged with their target `MemoryView` origins and content versions. Any subsequent write, kill, or environment change that may overlap those origins invalidates the fact.
   - Under concurrency or reentrancy, a single point-in-time observation is insufficient without an ongoing preservation protocol (such as a lock, lease, or exclusive ownership).

| Mechanism | Checked at Runtime if Unknown? | Supplies Facts to `safe` Proofs? | Stripped by Release / `-O3`? | Requires `unsafe`? |
|---|---|---|---|---|
| `asserts P` | No (compile-time rejection if unproved) | Yes (re-affirms already proved fact) | N/A (static only) | No |
| `assumes P` | **Yes, mandatory** (must have legal decider) | **Yes** (on success path, version-bound) | **Never** (only eliminated if statically proved) | No |
| Debug-only assertion | Debug builds only | **Never** | Yes (in release) | No |
| Unchecked trust assumption | No | Yes (within trusted boundary) | N/A | **Yes (`unsafe`)** |

### `verified` and Call Boundaries

Flurry cleanly separates routine modular checking (`safe`) from full formal verification (`verified`) across call boundaries (see [Safety Tiers](../program-verification/safety.md)):

- **Caller isolation**: A `safe` function checks its own body strictly against the declared contract (`requires`, `outcomes`, `ensures`, return reachability) of any `verified fn` it calls. Calling a `verified fn` does not switch the caller into `verified` mode or require unfolding the callee's proof.
- **Formal foundation and IR carrier**: `verified` is grounded in **Outcome Logic + Separation Logic (OSL)** and discharges implementation proofs on **host pipeline IIR (concrete instantiated IR)**.
- **Per-instance checking of generics**: Generic `verified fn` declarations are verified at each concrete instantiation. Library authors write `test` cases to trigger instantiation verification for supported types. Any deliverable program that depends on `verified` functions can be produced **only** after every required instance proof in its dependency closure succeeds.
- **Effect boundary in `verified`**: `verified` supports **direct passing** algebraic effects exclusively; it does **not** support general resumable (non-direct-passing) algebraic effects. Code bridging `verified` components and general resumable effect handlers communicates via `assumes` (combining gradual verification with runtime verification). See [Program Verification and Structured Program Observation Vision](../program-verification/design-vision.md) for the complete architecture.
- **Higher-order callbacks**: Complex higher-order relationships are expressed through explicit contracts and user-supplied `assumes`. `safe` is not expected to synthesize a maximally strong global contract automatically for arbitrary callbacks.

### Boundaries of Dynamic Evidence

Dynamic verification is powerful for properties with concrete decision or enforcement mechanisms—such as bounds checks, generation tag comparisons, dynamic borrow leases, and state monitors. However, dynamic evidence has strict logical boundaries:

- Observing that a memory location holds the same value before and after a call does **not** prove that no write occurred during the call (ABA / silent write-restore).
- A wall-clock timeout does **not** constitute a proof that an arbitrary callback always terminates.
- Properties that lack a sound runtime decider or ongoing preservation protocol must be established via static contracts, `verified` proofs, or an explicitly audited `unsafe` boundary. Bare source declarations never become unconditional assumptions that the optimizer may exploit without proof.

| Claimed Property | Can a Point-in-Time Runtime Check Prove It? | Required Sound Mechanism |
|---|---|---|
| `index < len` at current snapshot | Yes (`assumes index < len`) | Synchronous runtime check or static proof |
| Handle generation matches live arena | Yes (generation tag check) | Concrete generation counter protocol |
| No intervening write occurred during an opaque callback | **No** (equal before/after values allow ABA write-restore) | Static `outcomes` contract or active write-blocking lease |
| Arbitrary callback always terminates | **No** (timeout does not prove total termination) | `decreases` measure, `verified` termination proof, or P5 contract |
| Unchecked safety assumption in performance-critical inner loop | **No** (never via stripping `assumes`) | Static proof, `verified` contract, or explicit audited `unsafe` boundary |

## Common Examples

### 1. Routine Bounds Checking via `predicate` and `assumes`

```flurry
predicate valid_index(index: usize, length: usize) {
    index < length
}

fn read_at(values: Array<i32, n>, index: usize) -> i32
where n: usize
{
    assumes valid_index(index, n);
    values[index]
}
```

Knowing the compile-time length `n` does not imply that runtime parameter `index` is in bounds. When `index < n` cannot be proved statically from caller context, the compiler emits the `valid_index` check synchronously before indexing `values[index]`—in every build mode including release.

### 2. 3D Tensor Addressing: Proving Machine Arithmetic Legality First

```flurry
fn read_3d(
    values: Array<i32, n>,
    width: usize,
    height: usize,
    depth: usize,
    x: usize,
    y: usize,
    z: usize,
) -> i32
where n: usize
{
    assumes:dims_pos width > 0usize and height > 0usize and depth > 0usize;
    assumes:coords_in_bounds x < width and y < height and z < depth;
    assumes:plane_fits height <= n / width;
    let plane = width * height;
    assumes:volume_fits depth <= n / plane;
    let row = z * height + y;
    let offset = row * width + x;
    values[offset]
}
```

Over mathematical integers $\mathbb{Z}$, the target inequality is:

$$((z \cdot \text{height} + y) \cdot \text{width} + x) < \text{depth} \cdot \text{height} \cdot \text{width} \le n$$

which has total degree 3. By checking positive dimensions and quotient bounds (`height <= n / width`, `depth <= n / plane`) *before* multiplying, every intermediate product (`plane`, `row`, `offset`) is also proved non-overflowing in machine `usize` arithmetic before execution.

If a particular degree-3 combination exceeds the step or term budget, the compiler reports the exact missing residual premise—it never claims that every degree-3 formula is guaranteed to solve automatically.

### 3. Higher-Degree Checks Can Still Have Safe, Overflow-Free Deciders

```flurry
predicate four_dimensions_fit(a: usize, b: usize, c: usize, d: usize, limit: usize) {
    if a == 0usize or b == 0usize or c == 0usize or d == 0usize {
        true
    } else {
        if b > limit / a {
            false
        } else {
            let ab = a * b;
            if c > limit / ab {
                false
            } else {
                let abc = ab * c;
                d <= limit / abc
            }
        }
    }
}

fn check_dimensions(a: usize, b: usize, c: usize, d: usize, limit: usize) {
    assumes four_dimensions_fit(a, b, c, d, limit);
}
```

This decider tests whether the mathematical product $a \cdot b \cdot c \cdot d \le \text{limit}$ without ever executing an unguarded four-way machine multiplication that could overflow. Notice two subtle soundness points:

1. Relating the executable decider to the full mathematical 4D specification requires a valid proof (for instance, inside `verified`), so `safe` callers do not need to re-derive degree-4 reasoning.
2. Even when the zero-dimension branch returns `true`, arbitrary reorderings of machine multiplications remain unsafe because multiplying non-zero factors before reaching the zero factor can still overflow.

### 4. `safe` Consuming a `verified` Result Contract

```flurry
verified fn checked_increment(value: u32) -> result: u32
where requires:no_overflow value < 4294967295u32,
    ensures:exact result == value + 1
{
    value + 1
}

fn increment_checked(value: u32) -> u32 {
    assumes value < 4294967295u32;
    checked_increment(value)
}
```

The `safe` caller discharges the entry bound via `assumes`, while the `verified` callee proves the exact postcondition `result == value + 1`. Concrete instantiation of `verified` generics fixes type arguments, never turning runtime parameters like `value` into compile-time constants.

### 5. Labeled Clauses and Fact Invalidation on Mutation

```flurry
pub fn clamp_and_verify(target: *u32, limit: u32) -> u32
where requires:positive_limit limit > 0u32,
    outcomes read(target) and write(target)
{
    if target.* > limit {
        target.* = limit;
    }
    asserts:bounded target.* <= limit;
    let saved = target.*;
    -- Modifying target.* invalidates the content fact `target.* <= limit` unless re-proved:
    target.* = 0u32;
    asserts:zeroed target.* == 0u32;
    saved
}
```

Each `:label` (`:positive_limit`, `:bounded`, `:zeroed`) identifies the exact obligation in compiler diagnostics. Writing `target.* = 0u32` advances the content version of `target'refcell`, revoking prior value facts about `target.*` and establishing the new fact `target.* == 0u32` (while leaving `saved`'s independent scalar value facts intact).

### 6. Rejected Pattern: Retroactive Justification and Unchecked Overflow

```flurry
-- Rejected: `assumes` cannot be placed *after* the operation that relies on it.
fn bad_order(values: Array<i32, n>, index: usize) -> i32
where n: usize
{
    let item = values[index]; -- Rejected: index < n is Unknown here
    assumes index < n;
    item
}

-- Rejected: executing `a * b` before proving `a * b <= usize.MAX` violates the overflow pre-gate.
fn bad_overflow_check(a: usize, b: usize, limit: usize) -> bool {
    let prod = a * b; -- Rejected: machine multiplication overflow not proved absent prior to execution
    prod <= limit
}
```

### 7. Predicate Folding/Unfolding in `verified` and the Resumable-Effect Bridge

Inside a `verified fn`, abstract separation-logic predicates are opened and closed explicitly via `'unfold` and `'fold`:

```flurry
struct Counter {
    value: u32,
}

predicate counter_inv(c: *Counter) {
    c.value.* < 1000u32
}

verified fn reset_counter(c: *Counter)
where requires counter_inv(c),
    outcomes write(c.value),
    ensures counter_inv(c) and c.value.* == 0u32
{
    counter_inv(c)'unfold;
    c.value.* = 0u32;
    counter_inv(c)'fold;
}
```

When a program invokes a general resumable (non-direct-passing) algebraic effect—which sits outside `verified`'s direct-passing effect boundary—the caller bridges back into `verified` preconditions by establishing the required post-effect fact through a checked `assumes`:

```flurry
effect next_sample() -> u32;

fn sample_and_increment() -> #next_sample u32 {
    let raw = next_sample()#;
    -- General resumable effect result is checked via `assumes` before calling `verified fn`.
    assumes:fits_u32 raw < 4294967295u32;
    checked_increment(raw)
}
```

## Key Differences from Rust, Zig, C, and C++

- **C and C++**: Runtime `assert` macros and library contract checks provide practical validation, though standard `assert` is commonly compiled out in release builds (`NDEBUG`) and is not integrated into a versioned state-fact verifier.
- **Rust**: Checked APIs (`checked_mul`, slice indexing) and `unsafe` abstraction boundaries enforce safety in library and language layers, while formal postcondition contracts and proof dependencies across `safe`/`verified` tiers are external to the core compiler.
- **Zig**: Built-in runtime safety checks protect operations in debug and ReleaseSafe modes and can be disabled in ReleaseFast/ReleaseSmall modes, whereas Flurry's `assumes` never disables a required safety check based on optimization level or build mode.
- **LLVM `assume`**: Flurry's `assumes` requires a real runtime check whenever statically unknown, and therefore must **never** be lowered directly to an unconditional backend assumption intrinsic when static proof is absent. See [LLVM assume intrinsic](https://llvm.org/docs/LangRef.html#llvm-assume-intrinsic).

## Runtime Implementation Guide

### Execution Sequence for Checked Conditions

Every runtime-checked `assumes P` must execute in a strict four-stage sequence:

1. **Establish observation eligibility**: All memory views and bindings read by `P` must already be proven `Alive`, initialized, and legally readable before `P` runs.
2. **Evaluate the decider synchronously**: Execute the side-effect-free decider for `P`.
3. **Branch on outcome**:
   - **Success path**: Publish the versioned fact `P` and proceed to the protected operation.
   - **Failure path**: Follow the real control flow for check failure, running cleanup (`Drop`) for all live temporaries and locals in reverse declaration order without ever executing the protected operation or assuming `P`.

### Stateful Dynamic Protocols

When a runtime invariant cannot be expressed as a stateless point-in-time check, the dynamic protocol must specify all three lifecycle phases explicitly:

- **Acquisition**: How the lease, lock, or generation token is obtained and what property it witnesses.
- **Preservation**: How the lease blocks conflicting mutations or detects concurrent external termination while held.
- **Release**: How normal exits, error exits, and cancellation paths deregister the lease cleanly.

A single transient `bool` check never substitutes for a stateful preservation protocol.

## Compiler Implementation Guide

### Two Verification Carriers

Flurry cleanly partitions verification across two IR stages and separates type-level proofs from program-state proofs:

- **`safe` verification on normalized IR (NIR)**: All `safe` checks run on normalized IR, which preserves affine responsibilities, semantic cleanup (`Drop`), call contracts, and runtime-dependent environments. Unresolved `safe` obligations are **never** deferred in the hope that some downstream concrete instantiation happens to make them provable.
- **`verified` verification on instantiated IR (IIR)**: Full OSL proofs run on host pipeline instantiated IR for concrete instantiations.
- **PTC vs. Program Verification Layer**: PTC (Propositional Type Constraints) supplies type equalities, layouts, and resolved trait/implementation evidence. The program verification layer independently tracks memory state, path conditions, bounded arithmetic, proof budgets, and runtime checks; program-state predicates are never encoded back into PTC type atoms.

### Budgeted Dataflow Propagation

Within each function body, the `safe` analyzer executes budgeted forward dataflow propagation:

```text
For each control-flow block:
  Join predecessor states: union possible effects, intersect guaranteed facts
  Apply operations and cleanup contracts sequentially
  Maintain view identities, content versions, affine responsibilities, and dependencies
  Attempt bounded interval, separation, and degree <= 3 polynomial deductions
  For each unknown precondition: discharge via explicit checked `assumes`, proved contract, or report gap
  Propagate exit states to each successor edge
```

- **Loops and recursion**: Analyzed via bounded fixpoint iteration and conservative summarization.
- **Three-valued proof outcomes**: The verifier strictly distinguishes `Proved`, `Refuted`, and `Unknown`. Exhausting the step or term budget yields `Unknown`—never `Proved`, and never a fabricated counterexample (`Refuted`).

| Outcome | Meaning | Compiler Action on `asserts P` | Compiler Action on `assumes P` |
|---|---|---|---|
| `Proved` | `P` holds on every reachable incoming state | Accepted; `P` stays in $\mathcal{F}$ | Redundant runtime check may be eliminated |
| `Refuted` | `not P` holds on incoming state (contradiction proved) | Compile-time error with counterexample/label | Compile-time warning/error or unconditional failure path |
| `Unknown` | Insufficient premises, degree $> 3$, or budget exhausted | Compile-time error reporting simplified residual inequality | Emits mandatory synchronous runtime check (if legal decider exists); rejected if no decider |

### Proof Dependencies and Fact Invalidation

- **Instance proof closure**: Whenever a `safe` or `verified` function relies on a `verified` callee's contract, the compiler records an instance proof dependency edge. Final artifact delivery succeeds only if every caller precondition is discharged and every depended-on instance proof in the closure holds.
- **Fact provenance and invalidation**: Each fact in $\mathcal{F}$ records its producing check or premise, the content versions of its dependent `MemoryView`s, and its valid scope.
- **Optimizer constraints**: An optimization pass may **never** rely on a fact established by an `assumes` check and subsequently delete that check while it remains the sole proof source for the fact. Any call or write that cannot be proven separated from a fact's dependencies invalidates that fact prior to subsequent uses.
- **Higher-order diagnostics**: When a higher-order call lacks required preservation or separation contracts, diagnostics pinpoint the concrete escaping view, invalidated old region, or duplicate responsibility obligation rather than attempting unbounded synthesis of higher-order conditional constraint networks.
