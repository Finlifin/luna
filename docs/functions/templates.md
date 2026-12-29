# Function Templates and Test Templates

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/functions/templates.md)

## Introduction

Software routinely exhibits two distinct tiers of structural reuse across functions and tests:

1. **Signature reuse**: Multiple functions share an identical parameter list, default values, return type, and behavioral contract, while each instance supplies its own implementation body.
2. **Body and context reuse**: Multiple functions or tests share common setup, validation, error propagation, local runtime bindings, and teardown scaffolding, while each instance supplies a tailored inner body spliced into that shared context.

Flurry separates these two tiers cleanly so simple signature sharing remains lightweight without introducing a full code-generation pipeline, while full body reuse builds directly on Flurry's typed CMTT (Contextual Modal Type Theory) quotation and splicing rules.

## Syntax

```text
template_signature -> template fn id(parameter*) (-> result)? clauses?
template_quote_signature -> template quote fn id(parameter*) (-> result)? clauses?
template_function -> template fn id(parameter*) (-> result)? clauses? block
template_instance -> fn id use expr block
    | inline fn id use expr block
    | quote fn id use expr block
body_parameter -> quote lambda parameter
template_test -> template test id clauses block
template_where -> template where id "{" where_template_item ("," where_template_item)* ","? "}"
where_template_item -> decl_clause | requires_clause | where_use
where_use -> use path clause_args? (as "{" (id "=" id) ("," id "=" id)* ","? "}")?
test_template_instance -> test id use expr block
contextual_expr_type -> < runtime_binding* |- expr >
splice_expr -> ~<expr>
case_param -> case pattern
```

### Scope of Template Reuse

- Templates may reuse interfaces of **any non-`comptime fn` function category** (plain `fn`, `inline fn`, `quote fn`, as well as effectful/verified variants).
- Each concrete instance must still satisfy the semantic requirements and contracts of its own function modifier (`fn`, `inline fn`, or `quote fn`).
- Bodyless signature-template declarations (`template_signature` and `template_quote_signature`) terminate with a semicolon (`;`).
- A template declaration itself has **no executable entry point** and CANNOT be called directly; callers always invoke concrete instances defined via `use`.

#### Template Forms at a Glance

| Template Form | Has Shared Body? | How Instance Supplies Body | Permitted Instance Modifiers |
|---|---|---|---|
| `template fn id(...) -> R;` | No (signature only) | `fn name use id { ... }` | `fn`, `inline fn`, `quote fn` (non-`comptime`) |
| `template quote fn id(...) -> R;` | No (open-code arm interface) | Distributed `quote fn` + `case` branches | `quote fn` |
| `template fn id(..., quote lambda body: <...>) -> R { ... ~<body> ... }` | Yes (CMTT splicing) | `fn name use id { ... }` binds `body` | `fn`, `inline fn`, `quote fn` (non-`comptime`) |
| `template test id where body: <...>, ... { ... ~<body> ... }` | Yes (test fixture) | `test name use id { ... }` binds `body` | `test` |
| `template where id { item, ... }` | No (clause sequence) | `where ..., use id<...>? as { ... }?` | Any declaration with a `where` clause |

## Formal Definition

### Signature Abstraction

A simple signature template factors out parameters, defaults, return types, and contracts; each `use` instance supplies its concrete body:

- **Direct interface binding**: Inside an instance body, parameter names and dependencies bind directly through the template's interface bindings—never via runtime lookup tables.
- **Function category preservation**: Reusing a signature template never alters the instance's own function category. A plain `fn` instance obeys ordinary call rules; an `inline fn` instance records inlining intent; a `quote fn` instance guarantees mandatory code splicing. Similarly, declaring a `comptime` parameter on a template does NOT turn instances into `comptime fn`s.
- **Per-instance independence**: Instances inherit parameters, result types, and contracts; parameter names inside each instance body resolve to that instance's own fresh bindings, while the function name belongs to the instance itself. Two instances of the same template may have completely different bodies, different internal effects (within the shared signature's bounds), and independently generated machine code.

#### Deferred (`defer`) Annotations in Signature Templates

A signature template may preserve explicit `defer` type annotations that depend on earlier `comptime` parameters:

- At template declaration time, the compiler checks the template's type computations, default expressions, and contracts.
- When an instance is called, `comptime` inputs are resolved first, and the deferred parameter and result types are formed from those concrete inputs.
- The template itself cannot be called directly.

```flurry
comptime fn Select(flag: bool) -> Type {
    if flag { bool } else { u8 }
}

template fn choose(
    comptime flag: bool,
    .value: defer Select(flag) = true,
) -> defer Select(flag);

fn first use choose { value }
quote fn second use choose { value }

fn run() -> bool {
    first(true) and second(false, .value = 9) == 9
}
```

Tracing the calls above:
- `first(true)` resolves `Select(true) = bool`, so the default `.value = true` matches `bool` and `first(true)` returns `true`.
- `second(false, .value = 9)` resolves `Select(false) = u8`; the caller supplies `.value = 9` (of type `u8`), and `second` splices and returns `9u8`.
- `first(false)` is **rejected**: `Select(false) = u8`, so the `bool` default `true` violates the formed `u8` domain.

Crucial declaration-time obligations:
1. Supplying explicit arguments at a call site never causes the declaration side to skip checking default-expression legality.
2. An unused template CANNOT hide malformed type annotations or invalid contracts—template declarations are checked eagerly.

#### Explicit Instance Annotations with `defer T`

If an explicit parameter annotation on an instance and the inherited template annotation both have the form `defer T` referencing the **same** earlier `comptime` input of that instance, they share the same deferred `Type` identity. Consistent alpha-renaming of parameters preserves this identity. Conversely, two distinct `comptime` inputs are NOT treated as equal at definition time merely because a particular call happens to pass the same `Type` to both. Compatibility proofs across arbitrary other deferred computations, as well as deferred interfaces on shared-body templates, remain unimplemented.

```flurry
template fn pass_deferred(comptime T: Type, value: defer T) -> defer T;

-- Valid: both annotations refer to the same earlier comptime input (even under alpha-renaming).
fn keep_deferred use pass_deferred { value }

-- Rejected: an unused template cannot hide an illegal type annotation or malformed default.
template fn broken_template(comptime flag: bool, .value: u8 = true) -> u8;
```

Even if zero functions ever write `use broken_template`, the compiler checks `broken_template` at declaration time and rejects the type mismatch between `u8` and `true`.

#### Default Callbacks and Tactic Lambdas in Reused Signatures

Default arguments—including default callbacks and tactic lambdas—are part of the reused template interface:

```flurry
fn apply(value: bool, lambda action: fn(bool) -> bool) -> bool {
    action(value)
}
fn always(value: bool) -> bool { true }

template fn choose(
    value: bool,
    .action: fn(bool) -> bool = |input: bool|
        apply(input, _0 and not apply(false, _0))
) -> bool;

fn first use choose { action(value) }
fn second use choose { action(value) }

fn run() -> bool {
    first(true) and not second(false) and first(false, .action = always)
}
```

`run()` evaluates to `true`. Observe how scoping and cloning work here:
1. The default `.action` constructs a callback; each instance's body invokes `action(value)` only when that instance is called.
2. Each `apply` call establishes its own tactic-lambda boundary: the inner `_0` refers to the `false` passed to the inner `apply`, never sharing a parameter with the outer `_0`.
3. Passing `.action = always` explicitly overrides the default callback for that call.
4. When cloning the template signature for `first` and `second`, tactic boundaries are preserved while template parameters and closure captures map cleanly to fresh bindings belonging to each instance.
5. Default expressions still require standard stability and termination evidence—reusing a signature through a template never waives default-value rules.

#### Quoted Code Inside Template Default Values

A template's default argument expression may itself construct a comptime code value and splice it against a runtime port:

```flurry
template fn invert(
    seed: bool,
    .value: bool = do {
        const code: <seed: bool |- bool> = '(not seed);
        ~<code>
    }
) -> bool;

fn first_invert use invert { value }
fn second_invert use invert { value }

fn check_invert() -> bool {
    first_invert(false) and not second_invert(true)
}
```

`check_invert()` returns `true`. Here:
- `code` is a comptime code value whose runtime context port is `seed: bool`.
- Implicit splicing follows the lexical association recorded in the template declaration, connecting `seed` directly to each instance's own `seed` parameter—it never re-resolves by name against a newly declared variable named `seed` inside an instance body.
- Cloning the signature creates fresh identities for contextual bindings, quote-internal bindings, and pattern-quote success outputs.
- Explicit substitutions and the CMTT single-hole restriction are checked identically to ordinary code.
- Only the default expression splices `code`; the function body itself is still supplied independently by `first_invert` and `second_invert`.

Always keep the two phases distinct: **defining** a function via `fn name use template` constructs the concrete function definition and its code, whereas **calling** `name(...)` supplies runtime arguments according to that instance's ordinary or `quote fn` call semantics.

### Supplying Clause Inputs at Definition Time

An instance may bind template `where`-clause inputs at definition time using `use template<...>`:

- Clause arguments are evaluated according to normal clause rules (positional or named).
- Missing optional clause inputs evaluate their defaults in the **template's definition environment**; later defaults may refer to earlier resolved clause inputs.
- Bound clause values propagate simultaneously into the instance's parameter types, return type, contracts, and body.

```flurry
template fn identity(value: T) -> T
where T;

fn keep_flag use identity<bool> { value }
fn keep_any use identity { value }

template fn configured(value: bool) -> bool
where .inverted: bool = false;

fn invert use configured<.inverted = true> { value != inverted }
fn retain use configured<> { value != inverted }

test {
    assumes keep_flag(true);
    assumes keep_any<bool>(true);
    assumes invert(false) and retain(true);
}
```

Notice the three instantiation forms:
1. **Partially or fully specialized (`use identity<bool>`)**: `keep_flag` fixes `T = bool` at definition time, so callers invoke `keep_flag(true)` without passing `<bool>`.
2. **Unapplied (`use identity`)**: `keep_any` leaves the template's clause open and inherits the generic interface `keep_any<T>(value: T) -> T`.
3. **Explicit empty application (`use configured<>`)**: `retain` triggers default evaluation for `.inverted` (`false`) and fixes that value into `retain`. Ordinary value clause inputs obey their declared domains and are not restricted to `Type`.

#### Definition-Time Checking Rules

| Check | When Performed | Normative Rule |
|---|---|---|
| Template formation constraints (`requires`) | At instance definition time | Even an unused instance cannot bypass formation requirements |
| Comptime calls inside `use template<...>` args | In the enclosing environment | Cannot assume contracts of the not-yet-formed instance |
| Normal-form type arguments (e.g., `Identity<u32>`) | At binding time | Retain original head and type identity; never unfold bodies |
| Shared-body template clause specialization | Before body splicing | Fixed clause inputs form the contextual interface first; each instance then binds its body port and fresh locals |

#### Step-by-Step Clause Resolution for `use template<...>`

When elaborating `fn inst use tmpl<args...> { body }`:

1. **Evaluate explicit clause arguments**: Evaluate all positional and named arguments inside `<args...>` in the enclosing definition environment.
2. **Resolve missing optional defaults**: Evaluate any omitted optional clause defaults sequentially in the **template's definition environment**, allowing later defaults to reference earlier resolved clause values.
3. **Check formation requirements**: Verify every `requires` clause of the template immediately—even if `inst` is never called anywhere in the program.
4. **Substitute into interface and context**: Propagate fixed clause values into parameter types, return type, contracts, and (for shared-body templates) the contextual type `< runtime_binding* |- Result >`.
5. **Preserve normal-form identity and open clauses**: Normal-form arguments such as `Identity<u32>` keep their head without unfolding; if `<...>` was omitted entirely (`use tmpl`), unbound clauses stay open as generic parameters of `inst`.

```flurry
pure comptime fn Tag<T> -> Type { T }

template fn box_tag(value: T) -> T
where T;

-- Retains the normal-form head `Tag<u32>` rather than unfolding it to `u32`.
fn keep_tagged use box_tag<Tag<u32>> { value }

template fn positive_only(value: u32) -> u32
where limit: u32, requires limit > 0;

-- Rejected immediately at definition time even if `bad_instance` is never called.
fn bad_instance use positive_only<0> { value }
```

### CMTT-Based Body Reuse

An advanced `template fn` with a body block receives the instance's body through a `quote lambda` parameter (see [CMTT Template Splicing](../cmtt/quote-functions-and-templates.md) for the complete formal splicing rules):

- `quote` preserves the supplied body as a typed comptime code value.
- `lambda` marks that parameter as the instance's body entry slot (bound by the `block` after `fn name use template`).
- Inside the template body, the template establishes any shared setup and runtime bindings granted by the contextual type `< runtime_binding* |- Result >`, then splices the user body with `~<body>`.

#### Key Semantic Invariants of Body Reuse

1. **Runtime-only code contexts**: The context `< runtime_binding* |- Result >` may contain **runtime bindings only**. Comptime metadata belongs in comptime parameters or clauses—never stuffed into a runtime code context.
2. **Typed binding correspondence**: Splicing connects each contextual binding by identity, type, and dependency. Standard cases rely on valid implicit substitution so authors do not rewrite identical substitution maps manually.
3. **Instance isolation**: Two instances of the same shared-body template establish completely independent local identities. Having the same binding name in the contextual interface never shares runtime storage between instances.
4. **Post-splice statements are NOT automatic cleanup**: Ordinary statements written after `~<body>` run only if `~<body>` completes normally and falls through. If `~<body>` returns early, propagates `null` (`?`), propagates an error (`!`), or aborts via an effect, post-splice statements do NOT run. Cleanup that must cover every exit MUST use deterministic resource ownership (`Drop`).
5. **Definition-time binding of `quote lambda`**: The `quote lambda` body parameter binds once when defining `fn name use template { ... }`—callers of `name(...)` never pass code at runtime.
6. **Strict encapsulation of template locals**: Private local variables declared inside the template are NOT exposed to the instance body unless explicitly declared in the `quote lambda` contextual type.

#### Roles and Verification Responsibilities

| Participant | Supplies | Verified Against |
|---|---|---|
| Template declaration | Signature, shared control-flow body, and contextual interface of `quote lambda` | Parameter stages, local dependencies, single-hole and CMTT splicing rules |
| Instance (`fn name use template`) | Instance-specific body block (and optional clause arguments) | Template signature, formation constraints, and bindings explicitly granted by the contextual type |
| Instance caller | Runtime call arguments (and any remaining comptime/clause inputs) | Instantiated function signature, error/effect rows, and contracts |

#### Execution Trace: Normal Exit vs. Early Exit in Shared-Body Templates

When a shared-body template splices `~<body>` after acquiring local resources (such as `trace: RequestTrace`), every exit path traverses one unified cleanup graph:

| Path | Setup Runs? | Spliced Body Runs? | Post-Splice Statements Run? | Template `Drop` Locals Clean Up? |
|---|---|---|---|---|
| Normal completion of `~<body>` | Yes | Yes | Yes | Yes (reverse order) |
| Early exit before `~<body>` (e.g., `request?` is `null`) | Yes | No | No | Yes (for all initialized locals) |
| Early exit inside `~<body>` (`return`, `?`, `!`) | Yes | Partially (up to exit) | **No** | Yes (body locals first, then template locals) |

Because post-splice statements are bypassed whenever `~<body>` exits early, universal cleanup MUST be attached to owned local values implementing `Drop`.

The following standalone rejection highlights the runtime-only restriction on contextual code types:

```flurry
-- Rejected: CMTT code contexts hold runtime bindings only; comptime inputs belong
-- in ordinary comptime parameters or where clauses, never inside `< ... |- ... >`.
template fn invalid_comptime_context(
    quote lambda body: < comptime scale: u32 |- u32 >,
) -> u32 {
    ~<body>
}
```

### Test Bodies

A `template test` packages reusable test fixtures, initialization, and teardown around a test body:

- `template test` binds the instance's test body through **exactly one anchored clause parameter** (for example, `where body: < counter: *u32 |- void >`).
- Uniqueness applies specifically to this anchored body-parameter role; the template may freely declare additional non-body clause parameters (optional flags, variadic lists, requirements, etc.).
- The template establishes initialization and valid runtime context, checks the test body against that context, and cleans up resources along every actual exit path.
- An ordinary `test { ... }` block already has deterministic resource cleanup; turning a test into a template is solely for sharing fixture scaffolding, never a prerequisite for `Drop`.

#### Variadic `meta.List<T>` Clause Parameters on Test Templates

A `template test` may declare variadic `meta.List<T>` clause parameters accepting ordinary comptime values of any element domain `T` (not restricted to `Type` lists). Spreading preserves element order, and a complete list may be supplied directly by name:

```flurry
template test samples
where body: <|- void>, ...values: meta.List<u8>,
    .valid: bool = values.len() == 2 and values[0] == 7 and values[1] == 9,
    requires valid
{
    ~<body>;
}

test collected use samples<7, ...[9]> {}
test supplied use samples<.values = [7, 9]> {}
```

Normative rules for variadic list clauses on templates:
1. Dependent defaults (such as `.valid`) evaluate **after** variadic collection finishes and read the completed list.
2. An empty collection produces an empty `meta.List<T>` of the declared element domain `T`.
3. Nested lists are treated as ordinary elements of their domain rather than flattened implicitly.
4. Domain mismatches (e.g., passing a `bool` into `meta.List<u8>`) or simultaneously providing a named full list (`.values = ...`) AND positional collected elements are **rejected** without silent conversion or merging.

#### Test Template Clause Matrix

| Clause Feature on `template test` | Allowed? | Normative Rule |
|---|---|---|
| Exactly one anchored body parameter (`where body: <... \|- void>`) | Yes (required) | Binds the test instance's block body |
| Two anchored body parameters | **No** | Anchored test-body role is strictly unique |
| Additional optional / positional / variadic clauses (`...xs: meta.List<T>`) | Yes | Evaluated at test definition time; defaults see finished collection |
| Empty variadic collection (`use tmpl<>`) | Yes | Yields empty `meta.List<T>` with declared element domain `T` |
| Nested lists (`meta.List<meta.List<u8>>`) | Yes | Inner lists remain ordinary list elements without implicit flattening |
| Mixing `.values = [...]` with positional variadic elements | **No** | Rejected without silent merging |
| Element outside declared domain `T` | **No** | Rejected without silent coercion |

### Connecting to Distributed Definitions

A template's open-code capability can also organize multi-entry rule sets by combining `template quote fn` interfaces with `quote fn` + function-level `case` patterns (`quoted arm`):

- Each rule delivers its pattern, exported success bindings, and body together as one coherent unit.
- A same-named local variable in an enclosing scope never fabricates a pattern-to-body binding link.
- This pattern is intended for large rule sets such as compiler passes; see [Function-Level Patterns and Distributed Definitions](pattern-functions.md) for the complete specification of distributed arms and coverage checking.

## Common Examples

### Sharing Only a Signature

```flurry
template fn unary_u32(value: u32) -> u32;

fn doubled use unary_u32 {
    value + value
}

quote fn doubled_code use unary_u32 {
    value + value
}

test {
    println("{} {}", doubled(6), doubled_code(6));
}
```

**Output:** `12 12`.

`doubled_code` must expand via code splicing at its call site, while `doubled` remains an ordinary runtime function—using `unary_u32` never converts `doubled` into a `quote fn`.

### Plain and `inline` Instances Sharing a Contract

```flurry
template fn bounded(value: u32, limit: u32) -> result: u32
where ensures result <= limit;

fn clamp use bounded {
    if value > limit {
        limit
    } else {
        value
    }
}

inline fn zero use bounded {
    0
}

test {
    println("{} {}", clamp(20, 8), zero(20, 8));
}
```

**Output:** `8 0`.

Both `clamp` and `zero` inherit and must prove the postcondition `ensures result <= limit`. Marking `zero` as `inline fn` records inlining intent for that instance only. Replacing `clamp`'s body with `value` would be rejected because `value > limit` violates the shared postcondition.

### Directly Calling a Template Is Rejected

Continuing with `unary_u32`:

```flurry
-- Rejected: a template has no executable entry point and cannot be called directly.
fn invalid_direct_template_call() -> u32 {
    unary_u32(6)
}
```

### Template Establishing Local Context

```flurry
template fn with_adjusted(
    value: u32,
    quote lambda body: < adjusted: u32 |- u32 >,
) -> u32 {
    let adjusted = value + 1;
    ~<body>
}

fn doubled_adjusted use with_adjusted {
    adjusted * 2
}

test {
    println("{}", doubled_adjusted(20));
}
```

**Output:** `42`.

The body `adjusted * 2` is checked against the contextual interface `< adjusted: u32 |- u32 >`. Callers of `doubled_adjusted(20)` pass only the runtime parameter `value`—never a `body` code argument. Splicing connects `adjusted` to the `let adjusted = value + 1` created during that call.

### Two Instances Do Not Share Template Locals

Continuing with `with_adjusted`:

```flurry
fn keep_adjusted use with_adjusted {
    adjusted
}

test {
    let first = doubled_adjusted(20);
    let second = keep_adjusted(5);
    println("{} {}", first, second);
}
```

**Output:** `42 6`.

Each instance gets its own local `adjusted` binding; `keep_adjusted` never observes `doubled_adjusted`'s state.

### Shared Body with Early Failure and Deterministic Cleanup

This template creates a traced local resource for every request and binds `number` for the user body only when the optional input is present:

```flurry
struct RequestTrace {
    id: u32,
}

impl Drop for RequestTrace {
    fn drop(*self) {
        println("finish request {}", self.id.*);
    }
}

template fn checked_request(
    request: ?u32,
    quote lambda body: < number: u32 |- u32 >,
) -> ?u32 {
    let trace = RequestTrace { id: 1 }
    let number = request?;
    ~<body>
}

fn halve_request use checked_request {
    println("halve {}", number);
    number / 2
}

fn clamp_request use checked_request {
    if number > 10 {
        10
    } else {
        number
    }
}

test {
    halve_request(8) match {
        value? => println("result {}", value),
        null => println("absent"),
    }
    clamp_request(null) match {
        value? => println("result {}", value),
        null => println("absent"),
    }
}
```

**Output:**
1. `halve 8`
2. `finish request 1`
3. `result 4`
4. `finish request 1`
5. `absent`

On the second call (`clamp_request(null)`), `request?` propagates `null` before `~<body>` is reached: the user body never executes, yet `trace` still runs its `Drop` cleanly. Because `number` is only bound on the present path, the user body is structurally unreachable on the `null` path.

Notice also that this scenario needs only a single body entry point—there is no need to model `halve_request` and `clamp_request` as an open-code rule collection.

### Bodies May Access Only Exposed Context Bindings

Continuing with `checked_request`, the following is a standalone rejected example:

```flurry
-- Rejected: `trace` is a private local of checked_request, not in `< number: u32 |- u32 >`.
fn inspect_template_local use checked_request {
    trace.id
}
```

The existence of a local variable named `trace` inside `checked_request` does NOT expose it to instance bodies. Expanding what a body may see requires explicitly updating the contextual type and its delivered bindings—never bypassing hygiene via textual splicing.

### Test Template Providing Context

```flurry
template test with_counter
where body: < counter: *u32 |- void >
{
    let value: u32 = 0;
    let counter = value.ref;
    ~<body>;
    println("final {}", value);
}

test increment use with_counter {
    counter.* += 1;
}
```

**Output:** `final 1`.

Here `body` is the single anchored clause parameter, and `counter: *u32` is the runtime binding granted to the test body. Exit cleanup follows actual control flow: if a test body exits early (for example via `return` or `?`/`!`), the `println("final {}", value)` statement after `~<body>` is skipped and MUST NOT be relied upon as guaranteed teardown.

### Each Test Instance Gets Independent Initialization

Continuing with `with_counter`:

```flurry
test increment_twice use with_counter {
    counter.* += 1;
    counter.* += 1;
}
```

This test independently outputs `final 2`. Its `value` starts fresh at `0` without inheriting any state from `increment`. Overall test execution ordering is determined by the test runner, and neither test depends on running before the other.

### Test Templates Preserve Resource Cleanup

Continuing with `RequestTrace`:

```flurry
template test traced_test
where body: < |- void >
{
    let trace = RequestTrace { id: 2 }
    ~<body>;
}

test prints_message use traced_test {
    println("test body");
}
```

**Output:** `test body`, then `finish request 2`.

An empty contextual interface `< |- void >` means only that the test body needs no template-local bindings—it does NOT mean the body is pure or free of runtime effects. Teardown runs because `trace` owns a `Drop` responsibility, not because of an ordinary statement placed after `~<body>`.

### Rejected Variadic Clause Mixing on a Test Template

Continuing with `samples` from the Formal Definition section:

```flurry
-- Rejected: cannot combine named full-list `.values` with positional collected elements.
test mixed_invalid use samples<7, .values = [9]> {}

-- Rejected: `true` does not satisfy the `u8` element domain of `meta.List<u8>`.
test domain_invalid use samples<true, 9> {}
```

### Empty Collection and Nested Lists in `template test`

```flurry
template test matrix_case
where
    body: <|- void>,
    ...rows: meta.List<meta.List<u8>>,
    .row_count: usize = rows.len(),
{
    ~<body>;
}

-- Empty collection yields an empty `meta.List<meta.List<u8>>` (`row_count == 0`).
test empty_matrix use matrix_case<> {}

-- Nested lists are preserved as elements rather than flattened.
test two_rows use matrix_case<[1, 2], [3, 4]> {}
```

### Why Post-Splice Statements Are Not Guaranteed Teardown

Continuing with `RequestTrace`:

```flurry
template fn guarded_step(
    value: ?u32,
    quote lambda body: < n: u32 |- ?u32 >,
) -> ?u32 {
    let trace = RequestTrace { id: 9 }
    let n = value?;
    let out = ~<body>;
    println("after splice");
    out
}

fn bail_early use guarded_step {
    if n == 0 {
        return null;
    }
    n + 1
}

test {
    let _ = bail_early(0);
}
```

**Output:** `finish request 9`.

Because `bail_early(0)` executes `return null` inside the spliced body, `"after splice"` is skipped—yet `trace`'s `Drop` still runs unconditionally before `bail_early` returns.

### Rejected: Multiple Anchored Body Parameters on `template test`

```flurry
-- Rejected: `template test` permits only one anchored test-body clause parameter.
template test invalid_two_bodies
where
    first: <|- void>,
    second: <|- void>,
{
    ~<first>;
}
```

### Clause Specialization on a Shared-Body Template

When a shared-body template declares `where` clause parameters, `use template<...>` binds those clause values first, forms the contextual interface, and then splices each instance's body into its own fresh local bindings:

```flurry
template fn scaled_pipeline(
    value: u32,
    quote lambda body: < scaled: u32 |- u32 >,
) -> u32
where factor: u32, requires factor > 0
{
    let scaled = value * factor;
    ~<body>
}

fn triple_plus_one use scaled_pipeline<3> {
    scaled + 1
}

fn five_times_minus_two use scaled_pipeline<5> {
    scaled - 2
}

test {
    println("{} {}", triple_plus_one(4), five_times_minus_two(4));
}
```

**Output:** `13 18`.

Here `factor` is resolved and verified (`3 > 0`, `5 > 0`) at each instance's definition site. Neither caller supplies `<3>` or `<5>` at runtime, and each instance receives its own independent local `scaled` binding.

### Error Propagation (`!E T`) Inside Shared-Body Templates

When a shared-body template and its spliced instance body share an error row, both template-owned locals and user-body locals participate in one unified cleanup graph along both normal and error exits:

```flurry
enum ValidateErr {
    OutOfRange,
}

struct ScopeGuard {
    label: u32,
}

impl Drop for ScopeGuard {
    fn drop(*self) {
        println("drop guard {}", self.label.*);
    }
}

template fn checked_range(
    input: u32,
    quote lambda body: < valid: u32 |- !ValidateErr u32 >,
) -> !ValidateErr u32 {
    let outer = ScopeGuard { label: 1 }
    if input > 100 {
        error ValidateErr.OutOfRange
    }
    let valid = input;
    ~<body>
}

fn require_even use checked_range {
    let inner = ScopeGuard { label: 2 }
    if valid % 2 != 0 {
        error ValidateErr.OutOfRange
    }
    valid / 2
}

test {
    let a = require_even(10)! { ValidateErr.OutOfRange => 0 };
    let b = require_even(11)! { ValidateErr.OutOfRange => 0 };
    let c = require_even(120)! { ValidateErr.OutOfRange => 0 };
    println("{} {} {}", a, b, c);
}
```

**Output trace:**
1. `require_even(10)`: `drop guard 2`, then `drop guard 1` (normal completion returns `5`).
2. `require_even(11)`: `drop guard 2`, then `drop guard 1` (error raised inside spliced body unwinds `inner` first, then `outer`).
3. `require_even(120)`: `drop guard 1` only (error raised before `~<body>`; `inner` was never constructed).
4. `5 0 0`.

### Combining Default Arguments and Function Modifiers Across Instances

```flurry
template fn stepped(value: u32, .delta: u32 = 1) -> u32;

fn add_step use stepped {
    value + delta
}

inline fn sub_step use stepped {
    if value > delta { value - delta } else { 0 }
}

quote fn mul_step use stepped {
    value * delta
}

test {
    println("{} {} {}", add_step(10), sub_step(10, .delta = 3), mul_step(10, .delta = 4));
}
```

**Output:** `11 7 40`.

All three instances reuse the exact same parameter signature and default `.delta = 1` while preserving their distinct execution categories: `add_step` is an ordinary function, `sub_step` records inlining intent, and `mul_step` must splice at its call site.

### Rejected: `comptime fn` Cannot Instantiate a Function Template

Continuing with `stepped`:

```flurry
-- Rejected: templates reuse non-comptime function interfaces only;
-- a `comptime fn` cannot be defined via `use stepped`.
comptime fn bad_comptime_instance use stepped {
    value + delta
}
```

### Multi-Binding Contextual Interface in a Shared-Body Template

A shared-body template may grant multiple runtime bindings simultaneously in its `quote lambda` contextual type, preserving exact types and mutability/pointer contracts for every binding:

```flurry
template fn with_bounds(
    low: u32,
    high: u32,
    quote lambda body: < min_val: u32, max_val: u32 |- u32 >,
) -> u32 {
    let min_val = if low <= high { low } else { high };
    let max_val = if low <= high { high } else { low };
    ~<body>
}

fn span_width use with_bounds {
    max_val - min_val
}

fn midpoint use with_bounds {
    min_val + (max_val - min_val) / 2
}

test {
    println("{} {}", span_width(14, 4), midpoint(14, 4));
}
```

**Output:** `10 9`.

Both `span_width` and `midpoint` receive normalized `min_val` and `max_val` bindings established by `with_bounds`, while the raw template parameters `low` and `high` remain private unless explicitly exposed in the contextual type:

```flurry
-- Rejected: `low` is not listed in `< min_val: u32, max_val: u32 |- u32 >`.
fn bad_raw_param use with_bounds {
    low
}
```

## Key Differences from Rust, Zig, C, and C++

- **C++ function templates**: C++ function templates instantiate parameterized definitions from template arguments ([C++ function templates](https://eel.is/c++draft/temp.fct)). Flurry separates signature-only reuse (`template fn ...;`), definition-time clause specialization (`use template<...>`), and typed CMTT body splicing (`quote lambda`), avoiding untyped post-instantiation name lookup.
- **C function-like macros**: C macros perform lexical token replacement before type checking ([C11 §6.10.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)). Flurry's templates check contextual types, hygiene, and contracts on the template itself before splicing.
- **Rust macros and Zig `comptime`**: Rust macros ([Rust macros](https://doc.rust-lang.org/reference/macros.html)) and Zig `comptime` ([Zig comptime](https://ziglang.org/documentation/master/#comptime)) each provide code-organization mechanisms within their own models. Flurry's function and test templates are governed specifically by CMTT's runtime-only contextual interfaces and single-hole splicing rules rather than token-tree expansion or general AST rewrites.

## Runtime Implementation Guide

1. **Zero runtime template overhead**: Every template instance delivers an ordinary compiled function or test body. The runtime never looks up template declarations and never parses or interprets body source text.
2. **Unified control-flow and cleanup graph**: After splicing, template-created locals and user-body locals inhabit one coherent control-flow and ownership graph. Early returns, error propagations, and normal exits run one unified reverse-order destructor plan rather than two mutually unaware cleanup regimes.
3. **Pattern branches and quoted arms**: Function-level branches lower to unified matching decision structures; spliced `quote arm` rules integrate directly into the target match. Code sharing or layout optimization MUST never expose bindings produced by one matched arm to an unmatched arm.

## Compiler Implementation Guide

### Signatures and Bodies

1. **Resolve template and instance category**: Resolve the template declaration and any `use template<...>` clause arguments, and verify that the instance's function category is a legal non-`comptime fn` kind.
2. **Build signature binding map**: Clone signature parameters, defaults, deferred annotations, and contracts with fresh identities; check the instance body against that mapped interface.
3. **Acquire `quote lambda` body code**: When the template carries a `quote lambda` body parameter, capture the instance body as a typed code value together with its declared contextual interface.
4. **Check contextual correspondence and holes**: At the template's splice site, match every required contextual binding against the template's live runtime bindings, checking types, dependencies, and the CMTT single-hole rule.
5. **Splice and verify unified CFG**: Substitute bindings hygienically to produce the complete instance control-flow graph, then run standard FCU elaboration, resource verification (`fcu_verify`), and contract checking over the unified body.

**Caching and diagnostics**:
- Template instantiation caches MUST key on `(template_def, instance_category, semantic_clause_inputs, contextual_interface)`—never on the raw source text of the body alone.
- Diagnostics MUST report three correlated spans whenever splicing or binding fails: the template splice point, the instance body site, and the mismatched binding relationship.

| Cache / Diagnostic Element | Why It Is Required |
|---|---|
| `template_def` | Distinguishes two templates that happen to share identical surface signatures |
| `instance_category` (`fn` / `inline fn` / `quote fn`) | Prevents conflating ordinary call lowering with mandatory `quote fn` splicing |
| `semantic_clause_inputs` | Preserves normal-form heads and value domains rather than collapsing by layout or text |
| `contextual_interface` | Tracks exact runtime binding identities, types, and dependencies |
| Three-span error reporting | Links the template's `~<body>` splice site, the instance's `use` body, and the failing binding/contract |

### Distributed Rules

- Group distributed instances first by canonical `(template_identity, owning_package)`, then deliver their bound `arm` rules to the target site.
- Keep template-instance formation cleanly separated from target-site exhaustiveness, effect, and resource verification (see [Compiler Implementation Guide for Pattern Functions](pattern-functions.md#compiler-implementation-guide)).
- During checking of an ordinary shared-body template, model the `~<body>` splice as a structured boundary node: entry provides the declared runtime bindings and their ownership states, and exit receives the body's result value plus post-execution state transitions. All local responsibilities originating from both template scaffolding and spliced user body are then verified together in one unified CFG so cleanup edges remain exact across every normal and abrupt exit.

#### Structured Boundary-Node Model for `~<body>`

| Boundary Edge | Information Carried Across the Node | Verification Invariant |
|---|---|---|
| Entry into `~<body>` | Live runtime bindings declared in `< runtime_binding* \|- Result >`, plus their current ownership/reachability states | Private template locals not listed in `< ... \|- ... >` remain inaccessible to the body |
| Normal exit from `~<body>` | Result value of type `Result`, plus updated post-body states of any referenced pointers or consumed context bindings | Result flows into template continuation; body locals have already finalized in reverse order |
| Abrupt exit from `~<body>` (`return`, `?`, `!`, effect abort) | Error/return payload plus residual live template locals | Post-splice template statements are skipped; body locals drop first, followed by live template locals in reverse order |
| Unreached `~<body>` (early exit before splice) | No body locals constructed | Only template locals initialized prior to the early exit are dropped |

Modeling `~<body>` in this way guarantees that hygienic name scoping, reachability tracking, and deterministic `Drop` elaboration remain completely uniform between handwritten functions and template-instantiated functions.

### Choosing the Right Reuse Mechanism

| Engineering Need | Recommended Construct | Why |
|---|---|---|
| Share only parameter types, defaults, return type, and contracts | `template fn id(...) -> R;` | Lightweight signature reuse with no code-splicing overhead |
| Share setup, validation, local bindings, and teardown across bodies | `template fn id(..., quote lambda body: <...>)` | Checked CMTT splicing into one unified control-flow and cleanup graph |
| Share reusable test fixtures and variadic comptime test matrices | `template test id where body: <...>` | Isolates initialization per test instance with deterministic `Drop` |
| Organize many distributed pattern-matching rules across one package | `template quote fn` + `quote fn (case ...)` | Keeps each rule's pattern, success bindings, and body cohesive as an `arm` |
| Guarantee call-site expansion of a single parameterized helper | `quote fn` | Enforces compile-time splicing without template scaffolding |
| Share an ordered sequence of `where` clauses (parameters, defaults, `quote` dependencies, `requires`) | `template where id { ... }` | Expands at host signature formation with fresh identities, optional specialization, and simultaneous renaming |

## Clause Templates (`template where`)

A clause template declares a reusable, ordered sequence of `where` clauses—declaration clauses, `requires` constraints checkable in the clause environment, and nested `where use` imports—without coupling them to a full function signature or body.

```flurry
pub template where alloc_params {
    .A: Type = DefaultAllocator,
    requires A :- Allocator,
    quote .allocator: lift *A = DefaultAllocator.default,
}

pub template where alloc_binding {
    A: Type,
    requires A :- Allocator,
    quote alloc: lift *A,
}
```

### Resolution, Specialization, and Renaming

1. **Definition-site resolution**: Clauses inside `template where` resolve in declaration order in the template's own definition environment. Free names retain their definition-site identities across packages (even if a consumer shadows the same spelling), and unbound names fail at the template definition even if a host has a local with the same spelling.
2. **Position and kind discipline**: A `template where` name denotes a clause sequence only; it has no value, type, or callable entry point. `where use p` requires a `template where`; `fn f use p`, `test t use p`, and `impl use p` reject `template where`.
3. **Explicit application vs. open import**: Presence of angle brackets is significant:
   - `use p` keeps open slots open in the host signature (evaluating defaults only when needed at host instantiation).
   - `use p<...>` (including empty `use p<>`) explicitly specializes the template, fixing all slots (using defaults for omitted optional slots and rejecting missing required slots). Fixed bindings remain visible inside the host, but callers cannot supply or override them.
   - Overridden optional defaults are skipped rather than evaluated.
4. **Simultaneous renaming (`as { Orig = New, ... }`)**: Renaming applies simultaneously to both host bindings and public argument labels for optional named slots (e.g. `use std.mem.alloc_params as { A = OA, allocator = out_alloc }` exposes `.OA` and `.out_alloc` and rejects obsolete `.A` / `.allocator`). Explicit specialization arguments still use the template's original labels. Unknown source names, repeated source mappings, duplicate final names, and host scope collisions are rejected.
5. **Definition-time validation and cycle detection**: Ordering, duplicate supply, variadic placement, stages, and every determined formation constraint are checked across the complete expanded host signature at definition time even without callers. Direct and indirect `template where` cycles are rejected on the active expansion stack while independent repeated uses (with distinct renamed bindings) remain legal.
6. **Interaction with allocator type inference**: Handwritten clauses and clauses imported via `template where` produce identical public signatures, type identities, error rows, environment delivery plans, and general allocator-type inference (see [Substitution and Runtime Dependency Delivery](../type/substitution-inference.md)).
