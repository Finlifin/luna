# Normalization and Instantiation

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/comptime/normalization-and-instantiation.md)

## Overview

Generic and compile-time-parameterized languages traditionally navigate between two poles: deferring nearly all type checking until concrete instantiation (allowing flexible metaprogramming at the cost of late, call-site-dependent errors), or requiring exhaustive upfront bounds at every definition site (guaranteeing modular checking at the cost of restricting computed types and staged code).

Flurry adopts a principled two-phase checking architecture—**normalization** and **instantiation**—connected by **Propositional Type Constraints (PTC)** and explicit deferral (`defer`):

- At **definition time (`normalization`)**, the compiler validates every operation whose legality can be established from parameter constraints, path propositions, and operation contracts, and evaluates every required compile-time expression whose inputs are already concrete.
- At **call/specialization time (`instantiation`)**, the compiler substitutes concrete type, clause, and `comptime` inputs, drives remaining compile-time computations to completion, executes deferred PTC checks such as `assumes`, and finalizes the concrete instance.

Delaying the *concrete value* of a compile-time expression therefore never implies abandoning *type checking* of the code that consumes it.

---

## Syntax

This chapter uses the following local grammar forms. Non-terminals such as `expr`, `parameter`, `decl_clause`, and `block` reuse the [Global Grammar](../grammar/syntax).

```text
comptime_block       -> comptime { (definition | statement)* }
defer_expr           -> defer expr
requires_clause      -> requires expr
ensures_clause       -> ensures expr
assumes_statement    -> assumes expr
comptime_predicate   -> comptime predicate id(parameter*) block
optional_decl_clause -> .id : expr = expr
```

- `defer_expr` is an expression form permitted in positions that allow deferred compile-time computation, specifically deferred parameter/local types and optional clause parameter defaults.
- `requires`, `ensures`, and `assumes` accept well-formed PTC propositions that carry both logical meaning during normalization and executable semantics during instantiation.

---

## Normative Semantics

### Definition Time (`normalization`) vs. Instantiation Time (`instantiation`)

- **`normalization`** checks a declaration at its definition site and executes compile-time computations that are required immediately and whose inputs are already available. When a definition contains an internal call that supplies concrete `comptime` inputs, the compiler may evaluate that call in place during normalization.
- **`instantiation`** binds concrete type arguments, clause arguments, and `comptime` parameters to a normalized definition, resumes pending computations and checks, and produces a concrete runtime instance or compile-time value.

Both compilation processes apply universally across the language:

- **Runtime functions** are normalized once when defined and instantiated for each distinct specialization.
- **`comptime` functions** are also normalized when defined and instantiated/invoked when called with concrete inputs.

### Checking Regimes: `ordinary` vs. `loose`

Flurry separates **checking strength** (`ordinary` vs. `loose`) from **execution stage** (`comptime` vs. `runtime`):

| Context | Checking Regime | Normative Rules |
|---|---|---|
| Top-level or nested `runtime` functions and types | `ordinary` | Required operation legality checks must succeed during `normalization`. |
| `comptime fn` definitions and `comptime { ... }` blocks | `loose` | Specified constraint checks may wait until `instantiation`; errors already detectable at definition time are still rejected immediately. |
| `runtime` function defined inside a `loose` context | `ordinary` | Reverts to `ordinary` checking; the enclosing `loose` context never weakens checking inside a nested runtime function. |
| All other code | `ordinary` | Default checking regime. |

Key boundary interactions:

1. **No downward weakening into nested runtime definitions:** Entering a `loose` context does not lower the checking strength of surrounding definitions or nested `runtime` functions.
2. **Captured compile-time environment inside generated runtime functions:** When a `runtime` function defined inside a `loose` context references values from its enclosing `comptime` environment, those references are treated as deferred (`defer`) dependencies while the runtime function body itself continues to be checked under `ordinary` rules using all available contracts.
3. **Orthogonality of classification:** Checking strength is fixed syntactically by the enclosing construct; progress in type inference never silently reclassifies an `ordinary` context as `loose` or vice versa.

### Propositional Type Constraints (PTC): Operation Contracts

PTC expresses compile-time type-checking conditions as executable propositions. Every operation is governed by a contract consisting of preconditions and result guarantees:

1. **Precondition satisfaction (`requirement`):** Before an operation is accepted in `ordinary` context, the active logical context must entail its precondition.
2. **Result contract propagation (`ensures`):** Once an operation's precondition is satisfied, its result contract injects new propositions into the context for downstream checks.
3. **Decoupling contracts from concrete values:** Downstream code can rely on those propositions without waiting for the operation's concrete result to be computed.

For example, knowing via `ensures Type.predicates.is_tuple(R)` that an as-yet-uncomputed type `R` is a tuple suffices to satisfy the container-kind requirement of tuple iteration (`'tuple_enumerate`). However, that proposition does **not** simultaneously reveal the tuple's length, its individual element types, or which traits its elements implement; any operation requiring those stronger facts must have its own contract support.

Additional PTC rules:

- **`comptime predicate` vs. program verification predicates:** PTC supports user-defined `comptime predicate` declarations. Although they share surface notation with runtime program-verification predicates, they belong to distinct systems: PTC predicates govern type-level checking and carry definite executable `comptime` semantics.
- **Strict proof obligation in `ordinary`:** Propositions in `requires` and `ensures` must satisfy PTC well-formedness rules. In an `ordinary` context, an `"unknown"` solver outcome never counts as a valid proof; failure to discharge a required obligation is a compile-time error.
- **Interaction with `inline` conditions:** An `inline if` / `inline when` condition may be any `comptime bool` expression; proposition extraction rules for inline conditions are defined in [Comptime Blocks and Inline Control Flow](./inlining-comptime-code.md).
- **Associated-type normalization under specialization (DR-0013 B1):** During `ordinary` normalization, whenever a blanket or lower-specificity `impl` could still be overridden by a more specific implementation, any associated type not marked `final` must remain an abstract projection symbol `T.as(Tr).Assoc`. The compiler must **not** eagerly reduce it to the blanket `impl`'s concrete definition until instantiation completes final implementation selection.

```flurry
trait Storage {
    assoc Repr: Type;
    fn zero() -> Repr;
}

impl Storage for T where T {
    -- Not `final`: a more specific `impl Storage for u32` may override `Repr`.
    assoc Repr: Type = u64;
    fn zero() -> Repr { 0u64 }
}

-- During `ordinary` normalization of `generic_zero`, `T.as(Storage).Repr` stays
-- abstract and is NOT prematurely reduced to `u64`.
fn generic_zero() -> T.as(Storage).Repr where T :- Storage {
    T.as(Storage).zero()
}

-- Rejected during `ordinary` normalization: cannot assume `T.as(Storage).Repr == u64`
-- because a specialized `impl` for a concrete `T` might choose a different `Repr`.
-- fn bad_assume_blanket() -> u64 where T :- Storage {
--     T.as(Storage).zero()
-- }
```

This rule prevents a classic specialization unsoundness: if `generic_zero` had prematurely simplified `T.as(Storage).Repr` to `u64`, instantiating it with a type whose specialized `impl Storage` defines `assoc Repr: Type = u32` would violate type soundness.

### Worked Comparison: Checking Without Concrete Values

To make the separation between normalization and instantiation concrete, trace how a single operation progresses across both phases:

| Step | Available Information | Work Performed in `normalization` | Work Performed in `instantiation` |
|---|---|---|---|
| 1. Signature validation | Parameter clauses, `requires`, `ensures` | Validates parameter/result types and records `defer` nodes. | Substitutes concrete types and `comptime` arguments. |
| 2. Operation checking | Active PTC facts + operation contracts | Proves every `ordinary` operation's precondition from contracts; injects `ensures` facts. | Verifies any deferred checks that required concrete values. |
| 3. `assumes P;` | Symbolic proposition `P` | Adds `P` to downstream checking context; records executable check node. | Evaluates `P` with concrete inputs; aborts on `false`. |
| 4. `comptime` calls | Mix of concrete and symbolic inputs | Evaluates ready calls whose control dependencies hold; keeps pending calls as residual nodes. | Evaluates remaining calls once inputs arrive. |
| 5. Output artifact | Verified HIR + contracts + residual graph | Freezes immutable artifact (no mutable inference variables or waiter tables). | Emits concrete runtime IIR or compile-time return value. |

### `assumes`: Checked Instantiation-Time Assumptions

In PTC, `assumes P;` introduces proposition `P` into the checking environment for subsequent statements within the same definition, and schedules an executable check of `P` during `instantiation`:

1. **During `normalization`:** `P` becomes available as an active fact for downstream type and contract checks.
2. **During `instantiation`:** The compiler evaluates `P` against concrete inputs. If `P` evaluates to `false`, instantiation fails with a compile-time error.

**Soundness boundary:** `assumes` is **not** an unchecked user axiom. Neither PTC nor Flurry's program verification layer permits arbitrary unverified user axioms. Every `assumes` statement represents a proof obligation discharged by concrete execution at instantiation time.

### `defer`: Explicit Computation Deferral

`defer expr` explicitly authorizes the compiler to withhold concrete evaluation of `expr` during `normalization` until the required `comptime` inputs arrive. Crucially, `defer` delays *computation*, **not** *type-checking accountability*.

| Permitted Position | Deferred Computation | Mandatory Work Retained in `ordinary` Normalization |
|---|---|---|
| Parameter or local variable type (`x: defer F(a)`) | Computing the concrete `Type` value | Checks all operations on the value against `Any` plus any known refinements/contracts. |
| Call to a function with deferred parameter types | Computing and substituting parameter types from `comptime` inputs | As soon as inputs are concrete, evaluates the deferred type in place and checks actual arguments against it. |
| Optional clause parameter default (`.p: T = defer expr`) | Computing the default value | Preserves the parameter's own type and constraint obligations; validates the default once inputs arrive. |

Normative boundaries for `defer`:

1. **Abstract checking via `Any` + refinements:** While a deferred type remains uncomputed, values of that type participate in `ordinary` checking as `Any` refined by any statically known propositions. Field projections, views, and method calls still require explicit contract support; the fact that the type will later be instantiated never justifies unchecked operations during normalization.
2. **Refinement proposition extraction:** Well-formed propositions extractable from a refinement contribute facts to current checking and execute at instantiation. Non-extractable expressions contribute no proof facts.
3. **No peeking at runtime data:** `defer` never reads future runtime values. For example, a formatted print call may pass runtime arguments while its parameter types are computed at compile time from a `comptime` format string (`defer std.fmt.Parse(format)`). Those are two distinct data dependencies and must never be conflated.

### Open Definitions and Coherence in `loose` Contexts

Inside a `loose` context (`comptime` functions or blocks):

- **Linear visibility:** `impl` and `derive` declarations generated inside a `loose` environment follow linear visibility within that environment.
- **Deferred global coherence:** When the enclosing `loose` environment is instantiated, all generated implementations are checked for coherence together with already-checked implementations in the relevant static scopes. If coherence fails, the instantiation is rejected.
- **No clause-parameterized scattered open definitions:** A `loose` context may not declare open scattered definitions that carry their own clause parameters.
- **Static scope roots:** Static scopes that anchor name resolution originate from clause-free `mod`, `struct`, `enum`, and `union` definitions. Full visibility rules are governed by the module specification in [Scope and Paths](../code-organization/scope-and-paths.md) and [Visibility](../code-organization/visibility.md).

#### Nesting Interaction Matrix (`ordinary` vs. `loose`)

| Outer Context | Inner Construct | Effective Checking Regime of Inner Construct | How Enclosing `comptime` References Are Treated |
|---|---|---|---|
| `runtime fn` (`ordinary`) | `comptime { ... }` | `loose` | Can read outer `comptime` parameters/consts; cannot read runtime locals/params. |
| `comptime fn` (`loose`) | Nested `comptime fn` | `loose` | Normal `comptime` lexical/parameter rules. |
| `comptime fn` or `comptime { ... }` (`loose`) | Nested `runtime fn` | **`ordinary`** (never weakened) | References to enclosing `comptime` environment treated as `defer` dependencies; body checked under `ordinary` contracts. |
| `runtime fn` (`ordinary`) | Nested `runtime fn` | `ordinary` | Standard `ordinary` checking; no implicit access to uncaptured runtime locals. |

```flurry
comptime fn make_helper(comptime T: Type) -> bool {
    -- `make_helper` is `loose`, but `nested_id` is a `runtime fn` and therefore
    -- checked strictly under `ordinary` rules.
    fn nested_id(x: T) -> T {
        x
    }

    -- Rejected during normalization of `nested_bad`: the enclosing `loose` context
    -- does NOT waive `ordinary` checking inside a nested `runtime fn`.
    -- fn nested_bad(x: T) -> i32 {
    --     x + 1
    -- }

    true
}
```

### Error Attribution Matrix

Flurry distinguishes definition-site errors from instantiation-site errors deterministically:

| Failure Condition | Compilation Phase & Diagnostic Attribution |
|---|---|
| Mandatory operation precondition fails in `ordinary` context | `normalization` compile error, blamed directly on the definition. |
| Deferred computation fails after concrete inputs are supplied | `instantiation` compile error, reporting both the triggering call site and the deferred expression. |
| PTC `assumes` evaluates to `false` with concrete inputs | `instantiation` compile error, reporting the violated predicate and triggering call site. |
| Open definitions generated in `loose` fail coherence | `instantiation` failure for the triggering specialization. |
| Required `comptime` evaluation exhausts execution budget | Compile failure reporting the evaluation trace and resource budget context; never silently recovered. |

---

## Common Examples

### Decoupling Checking Completion from Evaluation Completion

```flurry
fn keep(value: T) -> T where T {
    value
}

fn use_keep() {
    let value: i32 = keep(23);
    println("{}", value);
}
```

Normalizing `keep` succeeds without knowing what concrete type `T` will eventually be: the signature already relates parameter and return types. When `use_keep` invokes `keep(23)`, instantiation supplies `T = i32` and emits the concrete instance.

### Executable PTC Predicates with `assumes`

```flurry
comptime predicate is_enabled(flag: bool) {
    flag
}

fn require_enabled(comptime enabled: bool) {
    assumes is_enabled(enabled);
}

fn use_enabled() {
    require_enabled(true);
}
```

`is_enabled` is a PTC predicate asserting that its boolean argument is `true`. During `use_enabled`, instantiating `require_enabled(true)` executes `is_enabled(true)` and succeeds. Changing the call to `require_enabled(false)` fails at instantiation when the predicate evaluates to `false`.

### Rejecting Unconstrained Operations on Deferred Types

```flurry
pure comptime fn pick_type(comptime flag: bool) -> Type {
    if flag { i32 } else { bool }
}

-- Rejected during ordinary normalization:
-- `x` has deferred type `defer pick_type(flag)`, which behaves as `Any`
-- until instantiated; no contract proves `x` supports integer addition.
-- fn bad_deferred(comptime flag: bool, x: defer pick_type(flag)) -> i32 {
--     x + 1
-- }
```

Even if every call site happened to pass `flag = true`, `bad_deferred` is rejected at normalization because `ordinary` checking forbids relying on unverified concrete instantiations.

By contrast, when the type-producing function declares an explicit PTC `ensures` contract—or when an `inline if` branch refines the type—`ordinary` normalization has the exact proof it needs:

```flurry
pure comptime fn make_pair_type(A: Type, B: Type) -> R: Type
where ensures Type.predicates.is_tuple(R)
{
    Tuple<A, B>
}

-- Accepted during `ordinary` normalization: `ensures Type.predicates.is_tuple(R)`
-- discharges the container-kind requirement of `'tuple_enumerate` before `A` and `B`
-- are instantiated.
fn touch_tuple(comptime A: Type, comptime B: Type, values: defer make_pair_type(A, B)) {
    inline for item in values'tuple_enumerate {
        let _ = item;
    }
}
```

Notice the sharp boundary of what `ensures Type.predicates.is_tuple(R)` grants: it enables `'tuple_enumerate`, but it does **not** prove `values` is non-empty, nor does it prove `item` implements `Display` or supports `+`. Any such operation inside the loop body would still fail `ordinary` normalization unless supported by additional contracts.

### Optional Clause Defaults With and Without `defer`

```flurry
pure comptime fn default_stride() -> usize {
    8usize
}

-- Valid: `default_stride()` has no dependency on unknown earlier parameters,
-- so it executes directly during normalization.
struct FixedBuffer where .stride: usize = default_stride() {
    len: usize,
}

-- Valid: `.aligned` depends on `.width`, so `defer` is written explicitly.
pure comptime fn AlignedSlot<
    .width: usize = 4usize,
    .aligned: usize = defer (width * 2usize)
> -> Type {
    u64
}

-- Rejected: depending on an earlier unknown parameter without `defer` does not
-- silently defer normalization of the default expression.
-- pure comptime fn BadSlot<
--     .width: usize = 4usize,
--     .aligned: usize = width * 2usize
-- > -> Type {
--     u64
-- }
```

### Deferred Parameter Types Driven by a Compile-Time Format String

A formatting API can declare its variadic or structured argument type as `defer std.fmt.Parse(format)`. Once the `comptime` format string is supplied at a call site, the compiler computes `std.fmt.Parse(format)` in place and checks the runtime arguments against the resulting type:

```flurry
fn show_name(name: str) {
    println("Hello, {}!", name);
}
```

Here `"Hello, {}!"` is a `comptime` input while `name` is a runtime parameter. Parsing the format string inspects only the compile-time string literal, never the runtime contents of `name`. The exact type returned by format parsing and its diagnostic wording belong to the formatting library contract.

---

## Design Comparison Across Systems Languages

| Language | Comparable Mechanism and Key Architectural Difference |
|---|---|
| Rust | Trait bounds validate constrained operations inside generic definitions; Flurry's PTC additionally bridges deferred compile-time computations and instantiation-time executable checks via `requires`, `ensures`, and `assumes`. ([Rust Trait Bounds](https://doc.rust-lang.org/reference/trait-bounds.html)) |
| Zig | `comptime` parameters check function bodies per concrete instantiation; Flurry's `ordinary` normalization additionally verifies contract-governed operations at definition time even when inputs remain symbolic. ([Zig Comptime Parameters](https://ziglang.org/documentation/master/#Compile-Time-Parameters)) |
| C11 | Lacks an open-definition type-checking mechanism; macros check code only after expansion and constant conditions rely on `_Static_assert`. ([C11 Draft §6.7.10, §6.10](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)) |
| C++ | Constraints govern overload applicability and `static_assert` checks template assertions; Flurry's PTC `assumes` both contributes logical facts for definition-site checking and executes at instantiation. ([C++ Constraints](https://eel.is/c++draft/temp.constr), [static_assert](https://eel.is/c++draft/dcl.pre)) |

---

## Runtime Implementation Guidelines

Both compilation phases must complete before any dependent runtime instance is delivered to execution:

1. Verify that every type, memory layout, and call target required by the runtime instance is fully resolved.
2. Verify that every compile-time check depending on concrete inputs (including `assumes`, deferred defaults, and coherence) has succeeded.
3. Erase all `comptime` parameters and executed PTC checks, retaining only runtime parameters and runtime operations.
4. Execute the residual runtime control flow without repeating type construction or PTC solving at runtime.

### Runtime Invariants

- A failed instantiation may never degrade into a "check again at runtime" fallback (explicit user-written runtime checks remain unaffected).
- Runtime work contained inside instantiated `Splice` methods is preserved according to the `Splice` contract.

---

## Compiler Implementation Guidelines

### Query Dependency Graph: Inputs, States, and Freezing

Normalization produces a **query computation graph** whose nodes represent checking or evaluation tasks and whose edges represent dependencies. Because elaboration and evaluation are interleaved, `comptime` evaluation may invoke queries, and queries may invoke `comptime` evaluation.

- **Freezing boundary:** Persistent artifacts store only stable bindings, verified contracts, and language-permitted residual computations. Mutable inference variables, waiter registries, and active continuations must **never** be persisted into cache artifacts. Instantiation creates fresh local inference state from the frozen artifact. See [Staging and Freezing](../compilation/staging-and-freezing.md).
- **Two dependency kinds:** Implementations must distinguish:
  - *Value dependencies*, which require a predecessor node's concrete value;
  - *Contract dependencies*, which require only the predecessor's validated result contract.
- **Per-node state:** Each node tracks at minimum its input dependencies, its current concrete result or contract, its checking regime (`ordinary`/`loose`), and its diagnostic provenance.
- **Internal scheduler states** (implementation states, not language keywords): `WaitingForInput`, `Ready`, `Completed`, `Failed`. Legality checking and concrete evaluation maintain separate state fields; a node may reach `Checked` while its concrete value remains `WaitingForInput`.

#### Query Node State Transitions and Freezing Boundary

| Current State | Trigger Event | Next State | Persisted in Frozen Artifact? |
|---|---|---|---|
| `WaitingForInput` | All required value/contract inputs become available | `Ready` | Residual dependency descriptor persisted; live waiter list **never** persisted. |
| `Ready` | Scheduler executes check or evaluation without error | `Completed` | Completed value/contract persisted if freezable. |
| `Ready` | Precondition failure, `assumes` violation, cycle, or budget exhaustion | `Failed` | Diagnostic record persisted (never masqueraded as success). |
| `WaitingForInput` | Required input enters `Failed` | `Failed` (propagated) | Propagated failure recorded; dependent runtime instance suppressed. |

What crosses the freezing boundary between `normalization` and `instantiation` is strictly controlled:

- **Frozen and persisted:** Verified declaration identities, stable type/value bindings, checked PTC contracts, preserved normal-form heads, and residual `defer`/`assumes`/`inline` computation nodes with symbolic input ports.
- **Discarded before freezing:** Active unification/inference variables, solver scratch arenas, coroutine/continuation frames, and transient waiter registrations. Each instantiation constructs fresh local solving state from the frozen graph.

### Normalization Algorithm

1. Tag HIR constructs with `ordinary` or `loose` strictly according to grammar rules; inference progress must never silently alter this classification.
2. Initialize the environment of parameters, bindings, path propositions, and operation contracts.
3. For each `ordinary` operation, discharge its precondition (`requirement`). On success, add its applicable result propositions to the active context; on failure, emit a definition-site error.
4. Distinguish ordinary `comptime` calls from normal-form applications:
   - Ready ordinary `comptime` calls execute when control dependencies permit.
   - Normal-form applications (`Head<...>`) preserve their head identity and arguments without unfolding the head's body.
   - Never trigger branch side effects eagerly while merely checking a branch.
5. For every legal `defer` position, record a residual evaluation node. Downstream nodes needing only contracts continue immediately; nodes needing concrete results record a value dependency.
6. For PTC `assumes`, inject the proposition into the applicable checking context and retain the statement for instantiation-time execution.
7. When descending into nested definitions, recompute `ordinary`/`loose` from the nested construct itself; never inherit `loose` into a nested `runtime` function.
8. Emit the frozen artifact containing completed checks, available contracts, and residual dependency edges (multiple passes may cooperate to compute this output).

### Instantiation Algorithm

1. Bind concrete types, clause arguments, and `comptime` parameters to the frozen definition.
2. Activate all residual computation nodes whose inputs are now ready, propagating newly produced values along dependency edges.
3. Evaluate reached PTC `assumes` and deferred constraint predicates; on failure, abort instantiation of dependent targets and emit attributed diagnostics.
4. Perform deferred type substitution, inline branch selection, inline loop unrolling, and recursive instantiation of callees.
5. Run coherence checks for any open definitions emitted from `loose` contexts.
6. Emit the concrete runtime instance (IIR) or compile-time return value only after all required computations and checks have completed.

Concrete instance IIR has finished all compile-time parts of its types while retaining legal runtime dependencies and high-level control flow (without prematurely lowering to SSA). Retaining a legal normal-form head is valid and does not represent an unfinished ordinary evaluation; see [IIR and Code Generation](../compilation/iir-and-codegen.md).

Never evaluate all branches eagerly upon parameter substitution before control dependencies are settled. Dependencies discovered dynamically during evaluation must be scheduled through the same query mechanism; never substitute a placeholder value for an uncomputed node.

### Two Execution Backends with Identical Semantics

| Execution Backend | Architectural Role |
|---|---|
| **Comptime interpretation** | Interprets relevant IR directly in mixed contexts (such as inside runtime definitions during elaboration). |
| **Comptime invocation** | Compiles standalone `comptime` functions to engine bytecode and executes them on call. |

Both backends obey **identical** evaluation, typing, value-reference, and side-effect semantics. Toolchains may assign distinct resource budgets to interpretation and invocation; a computation that fits within one budget and exceeds the other reflects a budget boundary, never a separate language subset.

#### Example: Identical Semantics Across Interpretation and Invocation

```flurry
pure comptime fn factorial(n: Integer) -> Integer {
    var acc: Integer = 1;
    var i: Integer = 2;
    while i <= n {
        acc = acc * i;
        i = i + 1;
    }
    acc
}

fn mixed_context_caller() -> bool {
    -- `factorial(6)` executes via standalone comptime invocation (bytecode VM),
    -- while the enclosing `const` expression (`+ 1`) evaluates in the mixed
    -- runtime-definition comptime interpretation context.
    const RESULT = factorial(6) + 1;
    RESULT == 721
}
```

Whether a subexpression runs inside the mixed-context interpreter or via standalone bytecode invocation, integer arithmetic, `ComptimeSlots` value-reference updates, `meta.List<T>` snapshots, and error/budget reporting follow one unified semantic specification.

#### Dual-Provenance Diagnostic Structure

When an instantiation-time failure occurs (such as a failed `assumes`, a failing deferred default, or budget exhaustion), diagnostics separate the two causal sites clearly:

```text
error[instantiation]: PTC `assumes` condition evaluated to `false`
  --> src/app.fl:14:5
   | call site triggers instantiation `require_enabled(enabled = false)`
  --> src/lib.fl:6:5
   | `assumes is_enabled(enabled)` failed here during instantiation
```

This dual provenance ensures developers immediately distinguish a bug in a generic definition (caught during `normalization`) from an invalid concrete argument supplied at a call site (caught during `instantiation`).

### Invariants, Complexity, and Failure Handling

- **Context scoping of contracts:** Contract dependencies must preserve their binding scope and path guards; local propositions must never leak onto paths where their guard does not hold.
- **Purity-aware caching:** Cache hits must restore both values and associated diagnostics. A query that performs impure evaluation cannot be cached purely because it runs behind a query interface.
- **Scheduling complexity:** On a fixed finite dependency DAG with $V$ nodes and $E$ edges, worklist scheduling itself runs in $O(V + E)$ time, excluding the cost of predicate solving, bytecode/IR execution, and instantiation expansion.
- **Termination and cycle rejection:** Because `comptime` supports general recursion and does not guarantee termination, budget exhaustion must always be diagnosed. Dependency cycles must never be broken by fabricating a placeholder success, nor may `"currently evaluating"` be treated as a proven fact.
- **Dual diagnostic provenance:** Failure diagnostics retain both the triggering call site and the original definition location, clearly separating call-site input failures from definition-site errors.
