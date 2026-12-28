# Function-Level Patterns and Distributed Definitions

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/functions/pattern-functions.md)

## Introduction

When an operation handles distinct structural shapes of its input, Flurry lets authors attach each implementation body directly beside the parameter pattern that matches that shape. Callers continue to invoke a single uniform function interface; once a branch's parameter pattern matches, its body directly accesses the bindings extracted by that match.

Code generation requires an analogous capability at the staged level: reusing reusable "pattern plus body" rules (`arm` code) across distributed definitions. A spliceable rule MUST preserve the binding link between the bindings produced by its pattern and the references inside its body so that independently written branches can be assembled safely into a single target matching structure.

This specification defines both runtime function-level pattern dispatch (including package-closed distributed definitions, often referred to as `open fn`) and staged `quote fn` arms.

## Syntax

```text
function -> pure? comptime? inline? (unsafe | spec | verified | atomic)? fn id(parameter*) (-> result)? clauses? (block | (= expr))?
quote_function -> quote fn id(parameter*) (-> result)? clauses? (block | (= expr))?
case_param -> case pattern
template_quote_signature -> template quote fn id(parameter*) (-> result)? clauses?
```

- `pattern` reuses the complete pattern grammar from [Global Syntax](../grammar/syntax).
- An **`open fn`** denotes a package-closed collection of function-level pattern definitions attached to one common interface. Flurry expresses this directly using an ordinary bodyless `fn` signature declaration together with `case` parameters on branch definitions—it does **not** introduce a separate `open` keyword modifier.
- A bodyless public interface declaration terminates with a semicolon (`;`), while each branch definition supplies a body block or `= expr`.

### Role of `case` Parameters

| Declaration Element | Purpose | Effect on Call Signature |
|---|---|---|
| `fn f(x: T, y: U) -> R;` | Public interface declaration | Fixes parameter types, arity, return type, and contracts |
| `fn f(case p1, case p2) -> R { ... }` | Branch definition | Matches `p1` against `x` and `p2` against `y`; adds NO extra parameter |
| `quote fn q(x: T) -> R;` + `case` branches | Staged arm collection | Produces spliceable `arm` rules binding pattern outputs to each body |
| `template quote fn t(...) -> R;` | Template interface for open code | Defines shared signature and contextual contract for distributed rules |

## Formal Definition

### Public Interface and Branch Definitions

Every function-level pattern collection is anchored by a single public signature that governs all callers and all branches:

1. **Fixed call contract**: The public signature defines the parameter list, return type, error/effect rows, and pre/postconditions. Every branch body MUST fulfill the public return type and interface contracts.
2. **Anchored position matching**: A `case pattern` parameter matches against the value delivered at that exact anchored parameter position. `case` neither adds a new runtime parameter nor makes that parameter optional.
3. **Call-then-match evaluation**: At a call site, arguments are evaluated **once** according to standard call-by-value rules before any pattern matching occurs. Branch discrimination inspects the prepared arguments rather than re-evaluating argument expressions per branch.
4. **Branch-local success bindings**: Bindings introduced by a pattern are in scope **only** inside that branch's own body.
5. **No leakage from failed matches**: A failed pattern match delivers zero success bindings. Values extracted along one branch's success path cannot be observed by or carried into any other branch.
6. **Multi-parameter product coverage**: When a function has multiple parameters, each branch matches a tuple (Cartesian combination) of input shapes. Covering every value of a single parameter position in isolation does NOT imply that the combined multi-parameter input space is exhaustively covered.

#### Step-by-Step Call Execution Model

For a call `f(e1, e2)` targeting a function-level pattern definition:

1. Evaluate `e1`, then `e2` in source order (standard call preparation).
2. Inspect the prepared values against the compiled decision structure for `f`'s branch set.
3. Once a branch's pattern (and any pattern guard) succeeds, bind its extracted pattern variables into a fresh branch-local scope.
4. Execute that single matching branch body and deliver its result into the common return slot.
5. Clean up any remaining responsibilities from the branch locals and prepared parameters along the executed path.

#### Validation Rules for Branch Signatures

Every branch definition attached to a public interface is validated against six alignment rules before pattern coverage runs:

| Rule | Checked Against | Failure Condition |
|---|---|---|
| Interface resolution | Canonical public declaration in the same package | Branch references an undeclared, ambiguous, or foreign-package interface |
| Parameter arity & position | Anchored parameter list of the public interface | Branch supplies more or fewer parameters than the public interface |
| Pattern scrutinee type | Corresponding parameter type at that anchored index | Pattern cannot match the declared parameter type |
| Return type & rows | Public return type, error row, and effect row | Branch body returns an incompatible type or introduces undeclared errors/effects |
| Contract obligations | Public `requires`, `ensures`, and `outcomes` clauses | Branch body fails to establish a promised postcondition under its pattern-refined facts |
| Function category | `fn` vs. `quote fn` declaration kind | Mixing ordinary `fn` branches with a `quote fn` interface or vice versa |

### Boundary of the Definition Set

Distributed function-level definitions obey strict modularity and determinism boundaries:

1. **Package-closed extensibility**: The complete set of branches belonging to an `open fn` is **closed within its owning package**. Splitting branches across multiple source files inside that package allows modular organization (for example, grouping AST-node handlers by compiler pass or module), without granting external dependent packages the ability to inject arbitrary new branches after compilation.
2. **Name resolution and visibility**: Resolution of the public interface, visibility modifiers, and module provenance follow [Code Organization](../code-organization/index.md).
3. **No file-scan priority**: Source-file enumeration order NEVER defines pattern priority that programs are allowed to depend on. Distributed branch sets MUST partition inputs unambiguously (mutually exclusive and exhaustive patterns) rather than relying on one file being compiled before another to win overlapping matches.
4. **Guards and matching effects**: Pattern conditions and guards must still satisfy Flurry's pattern-matching rules. Attempting and rejecting a branch during dispatch MUST NOT be treated as having executed that branch's success body, and MUST NOT prematurely consume non-`Copy` resources needed by subsequent candidate branches.

#### Package-Closed vs. External-Open Comparison

| Property | Flurry `open fn` (Package-Closed) | Unbounded External Open Dispatch |
|---|---|---|
| Where branches may live | Any authorized module within the owning package | External downstream packages |
| Exhaustiveness checking | Complete and static at owning-package compilation | Deferred to link time or runtime failure |
| Priority order across files | Must not depend on file scan order | Fragile under link/load order |
| Interaction with verification | All branches visible to `fcu_verify` for contract & coverage checking | Requires conservative dynamic assumptions |

### Binding Direction of Quoted Arms

Flurry's CMTT code model distinguishes three categories of quoted code based on how they relate to contextual bindings:

| Code Category | Relationship to Bindings | What Splicing Must Verify |
|---|---|---|
| `expr` | **Consumes** runtime bindings supplied by its contextual interface | Expression result type, effects, and resource delivery |
| `pattern` | **Produces** fresh runtime bindings upon a successful match | Input scrutinee matching, exported success bindings, and failure paths |
| `arm` | **Pairs** a pattern with a body that consumes that pattern's exported success bindings | Pattern legality, success-path binding flow, result contract, and outer context |

Normative rules for quoted arms:

1. **Surface representation**: Flurry expresses `arm` code directly through `quote fn` combined with function-level `case` patterns, without inventing a separate `quote arm` surface keyword.
2. **Directional checking and joining**: Formal rules for pattern output contexts, directional checking, and arm splicing are specified in [CMTT Patterns and Arms](../cmtt/patterns-and-arms.md).
3. **Distinct binding identities across arms**: Even when two branches both introduce a pattern variable spelled `value` (or `slot`), each binding belongs strictly to its own branch match. Identical identifier spelling NEVER causes two arms to share an object identity or storage slot.

### Templates and Open Code

When combined with function templates, distributed `quote fn` arms form Flurry's **open code** mechanism:

- A **template** establishes the shared signature, contextual runtime bindings, and output contract.
- **Distributed definitions** supply individual concrete pattern-plus-body rules across the owning package.
- A **target site** splices and assembles the collected rules into a concrete matching construct.

This mechanism is specifically designed for large multi-entry dispatch tables such as compiler IR passes, opcode decoders, or message routers. When a module only needs to share a single computation or unify a signature across a few functions, use an ordinary function or [Signature Abstraction](templates.md#signature-abstraction) instead.

Assembly of open code MUST preserve four components for every rule:
1. Its input pattern.
2. Its outer runtime contextual dependencies.
3. Its pattern-exported success bindings.
4. Its body expression/block.

At the target site, the compiler still performs complete type checking, control-flow analysis, exhaustiveness checking, and resource/cleanup verification over the assembled match. Code generation NEVER waives any soundness obligation. Quoted code itself lives at comptime, whereas the assembled target dispatch executes in the generated runtime program.

#### End-to-End Assembly Lifecycle for Open Code

| Stage | Artifact | Responsibility |
|---|---|---|
| 1. Template interface | `template quote fn ...;` | Declares shared scrutinee types, outer runtime context, and result contract |
| 2. Distributed rules | `quote fn ... (case ...) { ... }` across package modules | Each rule binds its own pattern outputs to its own body as a single `arm` |
| 3. Package-closed grouping | Collected rule set keyed by `(template_id, package)` | Rejects foreign-package injections and verifies per-rule signature alignment |
| 4. Target splicing | Assembled `match` / decision structure at target site | Verifies outer context satisfaction, exhaustiveness, effects, and unified exit cleanup |

## Common Examples

### Dispatching by Command Shape

```flurry
enum Command {
    idle,
    read { slot: u32 },
    write { slot: u32, value: u32 },
}

fn describe(command: Command) -> ?u32;

fn describe(case .idle) -> ?u32 {
    println("idle");
    null
}

fn describe(case .read { slot }) -> ?u32 {
    println("read {}", slot);
    slot
}

fn describe(case .write { slot, value }) -> ?u32 {
    println("write {} = {}", slot, value);
    slot
}

test {
    let target = describe(Command.write { slot: 2, value: 7 });
    target match {
        null => println("no target"),
        slot? => println("target {}", slot),
    }
}
```

**Output:** `write 2 = 7`, then `target 2`.

The call delivers a single `Command` value. The `.write` branch extracts `slot` and `value` from that value and computes the `?u32` required by the public signature. Neither `.idle` nor `.read` executes.

### Comparing Binding Relationships Against Local `match`

Continuing with `Command`, the equivalent monolithic function writes all arms inside one `match`:

```flurry
fn describe_local(command: Command) -> ?u32 {
    command match {
        .idle => {
            println("idle");
            null
        },
        .read { slot } => {
            println("read {}", slot);
            slot
        },
        .write { slot, value } => {
            println("write {} = {}", slot, value);
            slot
        },
    }
}
```

Both `describe` and `describe_local` expose extracted fields exclusively inside their matching arms. Function-level patterns decouple the source placement of those bodies without altering the caller's calling convention.

### Multi-Parameter Patterns Covering the Full Product Space

```flurry
fn smaller_present(first: ?u32, second: ?u32) -> u32;

fn smaller_present(case null, case null) -> u32 {
    0
}

fn smaller_present(case first?, case null) -> u32 {
    first
}

fn smaller_present(case null, case second?) -> u32 {
    second
}

fn smaller_present(case first?, case second?) -> u32 {
    if first < second {
        first
    } else {
        second
    }
}

test {
    println("{}", smaller_present(null, null));
    println("{}", smaller_present(7, null));
    println("{}", smaller_present(null, 9));
    println("{}", smaller_present(7, 9));
}
```

**Output:** `0`, `7`, `9`, `7`.

The four branches exhaustively cover the 2 × 2 product of absent/present inputs, and the fourth branch receives both `u32` values simultaneously.

Omitting the fourth branch is rejected even though `first` and `second` each match both `null` and `x?` in other branches:

```flurry
-- Rejected: the combination (first?, second?) is not covered.
fn incomplete_pair(first: ?u32, second: ?u32) -> u32;

fn incomplete_pair(case null, case null) -> u32 { 0 }
fn incomplete_pair(case first?, case null) -> u32 { first }
fn incomplete_pair(case null, case second?) -> u32 { second }
```

### Bindings Exist Only Within Their Own Branch

Continuing with `Command`, the following is a standalone rejected example:

```flurry
-- Rejected: .idle does not bind `slot`.
fn invalid(command: Command) -> u32;

fn invalid(case .idle) -> u32 {
    slot
}

fn invalid(case .read { slot }) -> u32 {
    slot
}

fn invalid(case .write { slot, value: _ }) -> u32 {
    slot
}
```

The `.idle` pattern produces no `slot` binding. The fact that `.read` and `.write` both introduce bindings named `slot` does not place `slot` in scope for `.idle`, and the compiler never synthesizes a binding from sibling rules.

### `case` Arity and Position Must Match the Public Signature

```flurry
-- Rejected: public interface takes one Command, not two parameters.
fn bad_arity(command: Command) -> u32;

fn bad_arity(case .idle, case 0u32) -> u32 {
    0
}
```

Because `case` patterns match existing anchored parameters rather than introducing new ones, every branch definition must align one-to-one with the public interface's parameter positions.

### Every Branch Must Fulfill the Public Contract

```flurry
fn bounded_value(command: Command) -> result: u32
where ensures result <= 100;

fn bounded_value(case .idle) -> u32 {
    0
}

fn bounded_value(case .read { slot }) -> u32 {
    if slot > 100 { 100 } else { slot }
}

-- Rejected: returning `value` unchecked can violate `ensures result <= 100`.
fn bounded_value(case .write { slot: _, value }) -> u32 {
    value
}
```

Pattern-refining the input shape does not relax the public interface's `ensures` clause; each branch must independently prove the contract under the facts established by its own pattern.

### Guarded Branches Must Partition Without Relying on File Order

```flurry
fn classify(value: u32) -> u32;

fn classify(case n if n < 10) -> u32 {
    1
}

fn classify(case n if n >= 10) -> u32 {
    2
}

test {
    println("{} {}", classify(4), classify(15));
}
```

**Output:** `1 2`.

Because `n < 10` and `n >= 10` form a mutually exclusive, exhaustive partition, the meaning of `classify` is completely independent of file or declaration scan order. Testing `n < 10` when `value == 15` evaluates to `false` without executing the first branch's body.

### Ownership and Cleanup Across Function-Level Branches

```flurry
struct Payload {
    tag: u32,
}

impl Drop for Payload {
    fn drop(*self) {
        println("drop payload {}", self.tag.*);
    }
}

enum Packet {
    empty,
    data { payload: Payload },
}

fn consume_packet(packet: Packet) -> u32;

fn consume_packet(case .empty) -> u32 {
    0
}

fn consume_packet(case .data { payload }) -> u32 {
    payload.tag
}

test {
    let tag = consume_packet(Packet.data { payload: Payload { tag: 5 } });
    println("tag {}", tag);
}
```

**Output:** `drop payload 5`, then `tag 5`.

In the `.data` branch, `payload` is extracted into the branch-local scope and dropped when that branch exits after reading `payload.tag`. On the `.empty` path, no `Payload` exists and no payload destructor runs.

### `quote fn` Preserving Pattern and Success Body

```flurry
quote fn value_or_zero(value: ?u32) -> u32;

quote fn value_or_zero(case null) -> u32 {
    0
}

quote fn value_or_zero(case value?) -> u32 {
    value
}

fn input() -> ?u32 {
    println("input");
    7
}

test {
    println("{}", value_or_zero(input()));
}
```

**Output:** `input`, then `7`.

Key properties demonstrated here:
1. Code splicing MUST complete at the call site—no runtime call to `value_or_zero` remains.
2. `input()` is evaluated exactly once according to ordinary call-by-value preparation.
3. In the `case value?` arm, `value` is the fresh success binding produced by the pattern; splicing retains both the pattern and the body's reference to that binding together as one `arm`. One CANNOT detach the body as a contextless expression and hope a same-named variable in the caller fills it in.

This example applies the full branch set directly through a `quote fn` interface. When distributed rules are instead spliced into a larger target matching structure, a template interface delivers any shared outer runtime context, and the target site performs full coverage and result verification.

### Distinct Pattern Bindings Across Distributed `quote fn` Arms

```flurry
enum Token {
    number { value: u32 },
    flag { value: bool },
}

quote fn score(token: Token) -> u32;

quote fn score(case .number { value }) -> u32 {
    value + 1
}

quote fn score(case .flag { value }) -> u32 {
    if value { 10 } else { 0 }
}

test {
    let a = score(Token.number { value: 4 });
    let b = score(Token.flag { value: true });
    println("{} {}", a, b);
}
```

**Output:** `5 10`.

Notice that both arms introduce a pattern binding spelled `value`, yet in `.number` its type is `u32` and in `.flag` its type is `bool`. Because each quoted `arm` owns its own isolated pattern-to-body binding scope, identical identifier spellings never collide or share storage across arms during splicing.

### Rejected: Overlapping Distributed Branches Depending on File Order

```flurry
-- Rejected: both branches match arbitrary `u32` inputs; file/declaration scan order
-- cannot be used as an implicit priority rule for distributed open fn definitions.
fn ambiguous_dispatch(x: u32) -> u32;

fn ambiguous_dispatch(case n) -> u32 {
    n + 1
}

fn ambiguous_dispatch(case n) -> u32 {
    n + 2
}
```

## Key Differences from Rust, Zig, C, and C++

- **Rust**: Rust expresses input-shape dispatch via `match` expressions inside a single function body ([Rust match](https://doc.rust-lang.org/reference/expressions/match-expr.html)). Flurry allows attaching each arm's body directly to function-level `case` parameter patterns—even across files inside the owning package—and extends the same surface syntax to spliceable `quote fn` arms.
- **Zig, C, and C++**: Zig (`switch`, [Zig switch](https://ziglang.org/documentation/master/#switch)), C, and C++ dispatch inside a function body and forward to helper functions. Function-level patterns in Flurry also differ fundamentally from C++ function overloading: C++ overloading selects a function solely by static parameter types at compile time, whereas Flurry's `case` branches dispatch on runtime (or staged) value structure against one shared signature.
- For how Flurry's template layer compares with C++ templates, C macros, Rust macros, and Zig `comptime`, see [Function Templates](templates.md#key-differences-from-rust-zig-c-and-c).

## Runtime Implementation Guide

1. **Unified decision structure**: Lower a package-closed set of ordinary function-level branches into a single matching decision tree or automaton (see also [Matching Automata](../program-synthesis/matching-automata.md)).
2. **Single argument acquisition**: Prepare all call arguments once before entering the decision structure.
3. **Shared discriminant tests without premature moves**: The decision structure may factor and share tag/discriminant inspections across branches, provided it NEVER re-evaluates source arguments and NEVER performs a destructive move on a payload while a branch or guard could still fail.
4. **Common result delivery and path-local cleanup**: Every branch writes its return value into the shared result location and executes cleanup exclusively for the bindings and residual responsibilities alive on that specific path.
5. **Spliced `quote fn` lowering**: Splicing a `quote fn` arm collection eliminates the standalone call frame while preserving the exact same single-argument preparation, branch-local scopes, control flow, and cleanup edges inside the caller.

## Compiler Implementation Guide

1. **Resolve interface and collect branches**: Identify the canonical public interface and its owning package, then gather every branch definition belonging to that interface across the package. Reject any branch declared outside the owning package.
2. **Align `case` parameters**: Supply each `case` parameter with its expected scrutinee type from the matching anchored position of the public signature, rejecting arity or positional mismatches.
3. **Check each branch independently**: Construct an isolated success-binding environment for each branch pattern, then type-check and contract-check the branch body against the public return type, effect row, error row, and postconditions.
4. **Analyze multi-parameter coverage**: Submit the combined parameter-pattern matrix to the pattern-matching checker to verify exhaustiveness, detect unreachable or order-dependent overlapping branches, record failure paths, and establish per-branch entry facts.
5. **Preserve quoted arm cohesion**: For every `quote fn` arm, store its pattern, outer contextual interface, exported success bindings, body, and source provenance together as one unit, performing consistent hygienic substitution across pattern and body during splicing.
6. **Re-verify assembled targets**: After splicing distributed rules into a target match, re-run result, effect, resource-state, and exit-cleanup verification over the complete assembled control flow.
7. **Lower decision structure**: Emit the unified decision automaton and call/splice lowering while guaranteeing each call argument is evaluated exactly once.

### Complexity, Soundness, and Diagnostics

- **Registration cost**: Collecting and indexing branch declarations scales linearly in the number of declarations; pattern exhaustiveness checking, guard verification, and code splicing are accounted separately.
- **Forbidden shortcuts**: The compiler MUST NEVER use source-file scan order as an implicit dispatch priority, and MUST NEVER merge or reuse success-binding environments between two branches merely because they happen to have the same number or types of bindings.
- **Required diagnostic precision**: Diagnostics must distinguish clearly among:
  1. Unresolved or ambiguous public interface for a branch.
  2. `case` parameter misaligned with anchored parameter positions.
  3. Reference to a binding not exported by the current branch's pattern.
  4. Branch body violating the public return type or contract.
  5. Uncovered input combination in the multi-parameter product space (with concrete counterexample).
  6. Quoted arm whose outer context cannot be satisfied at the target splice site.
  Every error report MUST retain source spans for both the offending branch definition and the public interface or aggregation site.
