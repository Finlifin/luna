# Parameterized Code, Templates, and Rule Splicing

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/cmtt/quote-functions-and-templates.md)

## Introduction

A `quote fn` parameterizes a reusable runtime expression body. When applied at a call site, it evaluates and binds every ordinary runtime argument once, connects any contextual runtime inputs, and deterministically splices its body directly into the caller—eliminating call overhead by language contract rather than leaving expansion to an optimizer's inlining heuristic.

Templates complement `quote fn` with two distinct layers of abstraction:

- **Signature templates** factor out repeated function signatures while allowing each instance to remain an ordinary `fn`, `inline fn`, or `quote fn`.
- **Body-splicing templates** establish a controlled runtime setup and contextual interface, then splice each instance's body into that context via a `quote lambda` parameter.

Together with arm-splicing template attributes, these constructs also support extensible rule sets ("open code") whose match arms are assembled cleanly at compile time.

## Grammar

```text
quote_function -> quote fn id(parameter*) (-> result)? clauses? (block | (= expr))?
contextual_parameter -> implicit quote parameter
body_parameter -> quote lambda parameter
template_signature -> template fn id(parameter*) (-> result)? clauses?
template_quote_signature -> template quote fn id(parameter*) (-> result)? clauses?
template_instance -> fn id use expr block
    | quote fn id use expr block
    | quote fn id(parameter*) use expr block
arm_import -> use expr
```

Syntactic rules:

- A template signature without a body terminates with a semicolon (`;`).
- An `arm_import` (`use expr`) appears inside a `match` expression that consumes rule arms, separated from sibling arms by commas. The target `expr` must provide a valid arm-splicing protocol.

## Formal Specification

### Function Categories and Execution Stages

`quote fn` is **not** a `comptime fn`:

| Declaration Form | Body Execution Stage | Call-Site Semantics | Can Produce Runtime Call Frame? |
|---|---|---|---|
| `fn` | `runtime` | Ordinary runtime call | Yes |
| `inline fn` | `runtime` | Optimizer/inlining-eligible runtime call | Optional (semantic call boundary) |
| `quote fn` | `runtime` | Mandatory deterministic compile-time splice | **No** (no runtime entry point) |
| `comptime fn` returning `< Ψ \|- T >` | Generator runs at `comptime`; quoted body runs at `runtime` | Invoked at `comptime`, then spliced via `~<...>` | Generator has no runtime entry; spliced body executes in caller |

Additional stage-separation rules:

- When a `quote fn` carries `where` clauses or explicit `comptime` parameters, the outer compile-time instantiation and the resulting `quote fn` runtime body are checked in their respective stages.
- Ordinary runtime parameters, `comptime` parameters, and contextual (`implicit quote`) parameters each obey their own stage. The fact that a `quote fn` expands at compile time never permits its compile-time instantiation phase to read the future runtime values of ordinary parameters.

### Ordinary Arguments vs. Contextual Inputs

#### Ordinary Runtime Arguments

1. **Left-to-right single evaluation**: Every ordinary runtime argument is evaluated **exactly once** in source call order before the spliced body runs, binding a fresh parameter identity.
2. **No duplication on repeated use**: Referencing a parameter twice in the `quote fn` body reads the bound local twice and never re-evaluates the caller's argument expression.
3. **No elision of unused arguments**: Leaving a parameter unused in the body does not skip evaluating the argument expression or drop its side effects and resource cleanup obligations.

#### Contextual Inputs (`implicit quote`) vs. Ordinary `implicit`

- `implicit quote name: T` declares a **runtime contextual input**. At the call site, it connects through established binding correspondence (preserving runtime object identity, aliasing relationships, and dependent-type provenance) without requiring an extra copied value-parameter slot for every item.
- An ordinary `implicit` parameter (without `quote`) follows Flurry's standard implicit argument-supply protocol rather than contextual binding correspondence.

#### Mandatory Splicing and Termination

- Every application of a `quote fn` **must** succeed in splicing at compile time. If expansion fails (for example, due to missing contextual bindings, unsatisfied bounds, or exhausted recursion budget), the compiler reports a compile-time error and **never** falls back to emitting an ordinary runtime call to the `quote fn`.
- A `quote fn` body may still contain ordinary calls to regular `fn` functions; those remain normal runtime calls.
- Recursive `quote fn` expansion must actually terminate within compile-time budgets; marking a function `quote` never grants a promise that unbounded recursion will terminate.
- A `quote fn` cannot escape as an ordinary runtime function pointer (`fn(...) -> ...`).

### Logical Completion Boundary

A `return` statement inside a `quote fn` completes **that `quote fn` application only**—it never returns from the enclosing caller function:

- **Zero-frame completion**: The compiler lowers this logical completion boundary using a structured result-join exit (such as an internal exit block or result slot), so no real runtime call frame is required.
- **Scoped temporaries and cleanup**: Argument temporaries, local variables created inside the `quote fn` body, error propagation (`!`), and exit cleanup all obey this logical boundary.
- **No lifetime extension or skipped drops**: Splicing a `quote fn` into its caller never extends the lifetime of the `quote fn`'s local objects into the caller's remaining statements and never cancels affine cleanup (`Drop`).

### Two Layers of Template Reuse

Templates address two orthogonal forms of repetition (see also [Templates](../functions/templates.md)):

1. **Signature-only templates (`template fn ...;` / `template quote fn ...;`)**:
   - Factor out a shared parameter list, return type, and `where` clauses.
   - Non-comptime instances (`fn`, `inline fn`, `quote fn`) supply the body via `use TemplateName { ... }` while **preserving their own declaration category** (`fn` remains an ordinary callable function; `quote fn` remains mandatorily spliced).
2. **Advanced body-splicing templates**:
   - An advanced `template fn` declares a `quote lambda` parameter (e.g., `quote lambda body: < adjusted: i32 |- i32 >`) that binds the instance's body block and splices it inside the template under an explicit contextual interface.
   - A `template test` binds its instance body through a unique anchored clause parameter.
   - **Explicit grant boundary**: Only the local bindings explicitly listed in the `quote lambda`'s contextual interface are exposed to the instance body. Other internal helper locals inside the template remain completely private and inaccessible to the instance.

### Quoted Arms and Open Code

Template arm-splicing attributes (`^attrs.quote_fn_template.for_match_arms`, `^attrs.quote_fn_template.allow_non_exhaustive_instance`) allow function-level pattern definitions (`quote fn rule(case pat) use template_name { ... }`) to be delivered as complete quoted arms:

- **Self-contained success bindings**: Each rule carries its own pattern, guard (if any), and success body as one cohesive unit; bindings introduced by one rule's pattern are visible strictly within that rule's body.
- **Consistent contextual wiring**: Any external contextual inputs are connected first at the splice site and then supplied consistently across the rule's pattern, result type, and body.
- **Non-exhaustive rules vs. exhaustive `match`**: When permitted by its template contract (`^attrs.quote_fn_template.allow_non_exhaustive_instance`), an individual rule need not cover every variant of the scrutinee type. However, the final assembled `match` expression where `use template_name` appears must still be exhaustive (or have a valid fallback/failure path).
- **Deterministic rule set and dispatch order**: Which rules belong to a template's arm set and how overlapping arms are ordered is determined exclusively by the arm-splicing protocol—never implicitly inferred from source-file discovery order.
- **Strict protocol consumption**: `use expr` inside `match` consumes a formal arm-splicing interface; it does not treat arbitrary compile-time containers as implicit rule sets.

### Parameter Role Reference for `quote fn` and Templates

Every parameter slot on a `quote fn` or `template fn` has a distinct stage, evaluation timing, and binding rule:

| Parameter Form | Stage | Evaluation Timing | Binding Rule |
|---|---|---|---|
| `x: T` (ordinary runtime parameter) | `runtime` | Evaluated once in source call order before body splices | Fresh runtime local binding; unused arguments still evaluate and drop |
| `.x: T = default` (optional runtime parameter) | `runtime` | Explicit args evaluated first; omitted defaults evaluated in declaration order | Default runs in callee parameter scope; sees earlier params only |
| `comptime c: T` | `comptime` | Evaluated and frozen at compile time before expansion | Substituted into types and body; creates no runtime slot |
| `implicit x: T` | `runtime` (or `comptime` if marked) | Standard implicit argument-supply protocol | Ordinary value supply; does **not** grant contextual port correspondence |
| `implicit quote x: T` | `runtime` contextual | Connected at splice site via established correspondence | Preserves runtime identity, aliasing, and dependent-type provenance |
| `quote lambda body: < Ψ \|- R >` | `comptime` code body | Bound to instance's body block on `use TemplateName { ... }` | Spliced at `~<body>` under explicit runtime context `Ψ` |
| `case pattern` (function-level pattern param) | `runtime` match input | Bound on match success inside arm dispatch | Exported bindings live strictly within that arm's body |

### Interaction with Contracts, Error Rows, and Algebraic Effects

Splicing a `quote fn` never weakens Flurry's verification, error, or effect contracts:

1. **Program contracts (`requires` / `ensures` / `'old`)**: Preconditions are checked after ordinary arguments are bound and before the spliced body runs; postconditions are checked on every normal completion path (both tail expressions and early `return`s) before exiting the logical completion boundary. Splicing never converts proof obligations into unchecked `assumes`.
2. **Error propagation (`!E`)**: If a `quote fn` returns `!E T`, an unhandled error inside its body exits the logical completion boundary as an error value of `!E T`, which the caller then propagates (`!`) or eliminates (`expr! { ... }`).
3. **Algebraic effects (`#Eff`)**: Ordinary arguments evaluate in the caller's effect environment, while the spliced body runs in its declared `#Eff` computation environment. A `return` inside a handler installed by the **caller** returns from the caller, whereas a `return` inside a handler installed **inside the `quote fn` body** completes only that `quote fn` application.
4. **Affine cleanup (`Once` / `Drop`)**: Local variables created inside the `quote fn` body are dropped in reverse initialization order at the logical completion boundary—whether exiting normally, via early `return`, or via error propagation. Values returned out of the `quote fn` transfer ownership cleanly to the caller without extra copies.

### Comparison: Signature Template vs. Body-Splicing Template vs. Arm Template

| Template Kind | Declaration Syntax | Instance Syntax | Primary Purpose |
|---|---|---|---|
| **Signature template** | `template fn name(...) -> R;` | `fn f use name { ... }` or `quote fn g use name { ... }` | Share signature and `where` clauses across multiple functions without altering each instance's category |
| **Body-splicing template** | `template fn name(..., quote lambda body: < Ψ \|- R >) -> U { ... ~<body> ... }` | `fn f use name { ... }` | Share surrounding setup/teardown code and grant an explicit contextual interface `Ψ` to each instance body |
| **Arm-splicing template** | `^attrs.quote_fn_template.for_match_arms` + `template quote fn rule(...) -> R;` | `quote fn r(case pat) use rule { ... }` + `use rule` inside `match` | Collect modular, individually checkable match arms into an open-code dispatch site |

## Common Examples

### Argument Referenced Twice Is Evaluated Exactly Once

```flurry
quote fn twice(value: i32) -> i32 { value + value }

fn produce_number() -> i32 {
    println("produce");
    21i32
}

test { println("{}", twice(produce_number())); }
```

Output: `produce`, followed by `42`. The spliced code evaluates `produce_number()` once, stores its result in a fresh binding, and adds that binding to itself.

### `return` Completes Only the `quote fn` Application

```flurry
quote fn clamp(value: u32) -> u32 {
    if value > 8u32 { return 8u32; }
    value
}

fn caller(value: u32) -> u32 {
    let bounded = clamp(value);
    bounded + 1u32
}

test { println("{} {}", caller(20u32), caller(3u32)); }
```

Output: `9 4`. The early `return 8u32` inside `clamp` completes only `clamp(value)`, delivering `8u32` to `bounded`, after which `caller` adds `1u32` and returns `9u32`.

### Signature Templates Preserve Each Instance's Category

```flurry
template fn unary(value: i32) -> i32;
fn ordinary use unary { value * 2i32 }
quote fn generated use unary { value * 2i32 }

test { println("{} {}", ordinary(21i32), generated(21i32)); }
```

Both calls evaluate to `42`. `ordinary` remains a normal runtime function that can be called or referenced as a function value, whereas `generated` is a `quote fn` that must be spliced at every call site.

### Contextual Input Supplied by an Enclosing Template

```flurry
quote fn add_current(value: u32, implicit quote current: u32) -> u32 {
    value + current
}

template fn with_current(
    value: u32,
    quote lambda body: < current: u32 |- u32 >,
) -> u32 {
    let current = value;
    ~<body>
}

fn adjusted use with_current { add_current(2u32) }

test { println("{}", adjusted(40u32)); }
```

Output: `42`. The body of `adjusted` is checked under the `current: u32` binding granted by `with_current`, and `add_current(2u32)` connects its `implicit quote current: u32` parameter to that same binding without attempting to read a runtime value at compile time.

### Splicing Multiple Open-Code Rules into a `match`

The following compact example mirrors how a compiler or router organizes extensible rewrite rules. Here the template's arm set contains `add_rule` and `multiply_rule`; their patterns are mutually disjoint, so dispatch does not depend on collection order:

```flurry
enum Operation {
    literal(u32),
    add(u32, u32),
    multiply(u32, u32),
}

^attrs.quote_fn_template.for_match_arms
^attrs.quote_fn_template.allow_non_exhaustive_instance
template quote fn evaluate_rule(operation: Operation) -> u32;

quote fn add_rule(case .add(left, right)) use evaluate_rule {
    left + right
}

quote fn multiply_rule(case .multiply(left, right)) use evaluate_rule {
    left * right
}

fn evaluate(operation: Operation) -> u32 {
    operation match {
        use evaluate_rule,
        .literal(value) => value,
    }
}

test { println("{}", evaluate(Operation.multiply(6u32, 7u32))); }
```

Output: `42`. Neither `add_rule` nor `multiply_rule` covers all variants of `Operation` alone; combined with `.literal(value) => value`, the `match` is exhaustive. Each rule's `left` and `right` bindings exist strictly inside its own success body.

### Rejected: Escaping a `quote fn` as a Runtime Function Pointer

The following standalone example is rejected:

```flurry
quote fn inc(value: i32) -> i32 { value + 1i32 }

fn take_fn(f: fn(i32) -> i32) -> i32 { f(41i32) }

fn bad_escape() -> i32 {
    take_fn(inc)
}
```

Because `inc` is a `quote fn`, it has no standalone runtime function entry point and cannot be converted into an ordinary runtime function value `fn(i32) -> i32`.

### Rejected: Accessing an Unexposed Template Internal Local

The following standalone example is rejected:

```flurry
template fn gated(
    value: i32,
    quote lambda body: < exposed: i32 |- i32 >,
) -> i32 {
    let secret = 100i32;
    let exposed = value + 1i32;
    ~<body>
}

fn leak use gated { exposed + secret }
```

`gated` grants only `exposed: i32` in the contextual interface of `body`. The internal local `secret` is not part of `< exposed: i32 |- i32 >` and cannot be referenced from `leak`.

### Unused Runtime Arguments Still Evaluate and Drop

Because ordinary arguments to a `quote fn` are evaluated once in source order before body splicing, an argument with observable side effects is never silently discarded even if the body ignores the parameter:

```flurry
quote fn ignore_second(first: u32, _second: u32) -> u32 {
    first
}

fn side_effect() -> u32 {
    println("evaluated");
    99u32
}

test {
    println("{}", ignore_second(42u32, side_effect()));
}
```

Output: `evaluated`, followed by `42`. Likewise, if `_second` were an affine resource implementing `Drop`, it would be constructed in call order and deterministically dropped at the logical completion boundary of `ignore_second`.

### Rejected: Two `quote fn` Applications Inside One Quotation

A `quote fn` application inside a quotation body counts as an implicit splice toward that quotation's single-hole limit:

```flurry
quote fn inc(x: i32) -> i32 { x + 1i32 }

pure comptime fn invalid_double_quote_call() -> < x: i32 |- i32 > {
    '(inc(x) + inc(x))
}
```

This is rejected because the quotation body contains two `quote fn` applications (`inc(x)` twice), exceeding the single-hole budget. By contrast, calling `inc(x) + inc(x)` inside an ordinary runtime `fn` body is completely valid because an ordinary function body is not a quotation.

### Rejected: Non-Exhaustive `match` After Importing Open-Code Arms

```flurry
fn incomplete_evaluate(operation: Operation) -> u32 {
    operation match {
        use evaluate_rule,
    }
}
```

Although `evaluate_rule` carries `^attrs.quote_fn_template.allow_non_exhaustive_instance` so that `add_rule` and `multiply_rule` need not each cover every variant, the assembled `match` inside `incomplete_evaluate` omits `.literal(_)` and provides no fallback arm, so exhaustiveness checking rejects it.

### Generic `quote fn` with Compile-Time Parameters and Contracts

A `quote fn` may combine `where` clauses, explicit `comptime` parameters, optional runtime parameters, and `requires` / `ensures` contracts without turning into a `comptime fn`:

```flurry
quote fn clamp_bounded(
    comptime max_val: u32,
    value: u32,
    .floor_val: u32 = 0u32,
) -> result: u32
where requires floor_val <= max_val,
      ensures result >= floor_val and result <= max_val
{
    if value < floor_val { return floor_val; }
    if value > max_val { return max_val; }
    value
}

fn clamp_percent(raw: u32) -> u32 {
    clamp_bounded(100u32, raw)
}

test {
    println("{} {} {}", clamp_percent(0u32), clamp_percent(42u32), clamp_percent(180u32));
}
```

Output: `0 42 100`. Here `max_val` is bound and frozen at compile time (producing no runtime parameter slot), `value` and `.floor_val` evaluate once in source/default order at runtime, both early `return` paths discharge the `ensures` postcondition at the logical completion boundary, and `clamp_bounded` leaves no standalone runtime function entry point.

### Diagnostic Boundary Summary

| Violation | Stage Detected | Diagnostic Expectation |
|---|---|---|
| Missing `implicit quote` binding at call site | `quote fn` splicing | Report missing contextual port and expansion site |
| Recursive `quote fn` exceeding expansion budget | Compile-time expansion | Report full expansion chain; never fall back to runtime call |
| Taking runtime function pointer to a `quote fn` | Expression / type elaboration | Reject escaping `quote fn` value |
| Instance reading private local of `template fn` | Template body elaboration | Reject unbound identifier outside `quote lambda` context `Ψ` |
| Second `quote fn` call or splice inside a `'(...)` body | Quotation hole counting | Point to second splice and enclosing quotation |
| `use expr` targeting a container without arm protocol | `match` elaboration | Reject invalid arm-splicing source |

## Key Differences from Rust, Zig, C, and C++

- **C++**: `inline` governs linkage and serves as an optimization hint without guaranteeing call elimination, while function templates specialize generic definitions into callable functions ([C++ inline](https://eel.is/c++draft/dcl.inline), [C++ Function Templates](https://eel.is/c++draft/temp.fct)).
- **C**: Preprocessor macros reuse code via textual token substitution, where repeated parameter mentions can re-evaluate arguments multiple times and hygiene is not enforced.
- **Rust and Zig**: Rust macros and Zig `comptime` also enable compile-time code generation and structural specialization using each language's own rules.
- **Flurry**: A `quote fn` combines mandatory compile-time splicing, guaranteed single evaluation of ordinary runtime arguments, structured logical `return` boundaries, and typed contextual `implicit quote` binding correspondence.

## Runtime Implementation Guidance

Spliced `quote fn` and template code executes as ordinary compiled instructions in the caller's body:

- Argument temporaries, local control exits, and affine resource obligations remain intact after expansion.
- A `quote fn`'s tail expression feeds directly into the call site's result slot, while any early `return` jumps to that application's local result-join exit.
- **Trailing template statements are not `finally` blocks**: If a `template fn`'s spliced body exits early (for example, via a `return` targeting the template's own function boundary when granted, or via error propagation `!`), only cleanup required by Flurry's resource protocol (`Drop`) is guaranteed to run. Ordinary statements placed after `~<body>` inside the template are skipped on early exit and must never be executed unconditionally as if they were a `finally` handler.

## Compiler Implementation Guidance

Lowering `quote fn` applications, templates, and arm imports proceeds in seven ordered steps:

1. **Category and Instantiation Resolution**: Determine the exact declaration category (`fn`, `quote fn`, `template`, arm rule), classify parameter roles (ordinary, `comptime`, `implicit`, `implicit quote`, `quote lambda`), and perform compile-time type/value instantiation.
2. **Single-Evaluation Argument Framing**: Emit fresh runtime bindings evaluating every ordinary argument exactly once in source order before splicing the body.
3. **Contextual Input Wiring**: Connect every `implicit quote` input through established binding correspondence, preserving runtime-dependent object identities and aliasing structure.
4. **Control-Boundary Splicing**: Establish a private logical completion boundary for `quote fn` applications and splice the body with fresh internal local identities; for `template fn`, connect the instance body to the control exit granted by the template.
5. **Simultaneous Arm Instantiation**: For quoted arms, instantiate the pattern, guard, and success body together, then verify exhaustiveness, overlap policy, and result type joining at the target `match`.
6. **Single-Hole Accounting**: Count every `quote fn` application or arm `use` appearing inside an enclosing quotation toward that quotation's single-hole limit; verify the callee's own body independently without waiving limits based on post-expansion node counts.
7. **Post-Splice Verification and Diagnostics**: Run full type, effect-row, error-row, reachability, and resource checks on the expanded caller. When an expansion fails or exhausts budgets, report the complete expansion chain and declaration provenance.

### Incremental Caching

Incremental cache keys must distinguish template interfaces, instance bodies, resolved rule sets, and active context substitutions. Local bindings that happen to share the same source name across distinct template instances must never share a runtime storage identity.

## Related Specifications

- [CMTT Overview](index.md)
- [Quotation and Generation Stages](quotation-and-stages.md)
- [Contexts, Binding Identity, and Substitution](contexts-and-substitution.md)
- [Pattern Code and Quoted Arms](patterns-and-arms.md)
- [Constructing Finite Programs at Compile Time](program-construction.md)
- [Inline and Quote Functions](../functions/inline-and-quote.md)
- [Templates](../functions/templates.md)
- [Pattern Functions](../functions/pattern-functions.md)
