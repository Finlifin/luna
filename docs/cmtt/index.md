# CMTT: Contextual Code Generation

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/cmtt/index.md)

Contextual Modal Type Theory (CMTT) is Flurry's type-directed mechanism for staged, hygienic code generation. Rather than treating generated code as untyped token streams or raw syntax trees, Flurry attaches an explicit runtime context interface to every quoted code value. Generators manipulate code values at compile time (`comptime`), combine them through hygienic substitutions, and splice the finished code into runtime execution sites where it undergoes the same type, ownership, cleanup, effect, and contract checks as hand-written code.

This index serves two coordinated roles:

1. **Current Implementation Boundaries** documents the exact subset of CMTT, generator functions, type pre-inspection, `quote fn` expansion, contracts, effects, and method dispatch that is currently wired end-to-end in `luna`, including precise diagnostic and semantic boundaries.
2. **Full Language Specification & Implementation Guides** specifies the complete CMTT syntax, formal staging model, companion reading roadmap, generator method scope, neutral design comparisons, runtime model, and compiler architecture. The full specification defines the authoritative language contract and is never narrowed to fit partial implementation stages.

---

## Current Implementation Boundaries

The current `luna` compiler connects parsing, type checking, hygienic splicing, IIR instantiation, and reference interpretation for local `const` expression code, explicit `comptime fn` code generators, and `quote fn` templates. Quotations preserve runtime binding identity; their contextual interfaces can either be inferred from captured bindings or declared explicitly with `< Ψ |- T >`. Default correspondence, construction-time port exposure, simultaneous splice-time substitution, code aliasing, compile-time conditional selection, and single-hole composition are all exercised in source-level compiler tests.

### Local Expression Code, Bindings, Discards, and Aliases

A local `const` binding in a runtime function may hold an expression code value without constructing any runtime representation for that code value. Code value bindings support wildcard discard (`_`) and whole-value aliasing (`as`):

```flurry
fn same(flag: bool) -> bool {
    const _ = '(not flag);
    const (_ as first) as second: <x: bool |- bool> = '(x);
    ~[x = flag]<first> == ~[x = flag]<second>
}
```

#### Normative Rules for Discards and Aliases

1. **Discard executes the generator, never the quoted body.** Writing `const _ = expr;` omits storing the resulting code value in a local name, yet the compiler still evaluates the generator expression, validates its preconditions and postconditions, and checks any declared contextual code interface. The quoted runtime expression inside `'(...)` is **not** evaluated at discard time; it would only run if spliced into an executed runtime position.
2. **Aliases preserve identical code and context evidence.** Multiple `as` aliases attached to a code binding refer to the same underlying quoted code value and carry identical context-port and default-correspondence witnesses.
3. **Mutability follows binding kind inside generators.** Inside a generator body, `var first as second = '(false)` creates two independently reassignable local code bindings initialized to the same code value. Reassigning `first = '(true)` later does **not** mutate `second`. By contrast, `let` bindings and local `const` bindings (including all of their `as` aliases) remain non-reassignable.
4. **No structural code destructuring or reflection.** Binding patterns for code values only support whole-value identifiers, `_` discards, and `as` aliases. Destructuring the internal AST or inspecting subexpressions of a `< Ψ |- T >` code value through patterns is intentionally unsupported.

#### Hygiene and Capture Preservation

Quoted expressions capture the lexical binding identity visible at quotation time, not the textual name visible at splice time:

```flurry
fn selected(value: bool) -> bool {
    const original: < input: bool |- bool > = '(input);
    const combined = '(not ~[input = value]<original>);
    let value = false;
    not ~<combined>
}
```

Calling `selected(true)` returns `true`:

- Step 1: `original` declares an explicit open port `input: bool` and quotes `input`.
- Step 2: `combined` splices `original` by binding its virtual port `input` to the function parameter `value` (`bool`). That binding identity is fixed inside `combined`'s inferred context witness.
- Step 3: `let value = false;` introduces a new local binding that shadows the parameter name `value` in subsequent source text. It does **not** alter the binding identity already recorded in `combined`.
- Step 4: `not ~<combined>` splices `combined`, resolving its runtime dependency to the original parameter `true` rather than the shadowing local `false`. Therefore `~<combined>` evaluates to `not true` (`false`), and `not ~<combined>` yields `true`.

Creating `original` or `combined` neither reads nor consumes the parameter `value`. Each splice allocates fresh internal local identities and distinct expansion source locations, and the resulting expanded program remains subject to Flurry's ordinary move, cleanup (`Drop`), effect, and stage checks.

#### Binding Forms and Semantics Summary

| Binding Form | Where Permitted | Reassignable | Preserves Context Evidence | Evaluates Quoted Body |
|---|---|---|---|---|
| `const _ = '(...)` | Runtime & generator scopes | No | Checked, then discarded | No |
| `const a as b = '(...)` | Runtime & generator scopes | No | Shared by `a` and `b` | No |
| `let a as b = '(...)` | Generator bodies | No | Shared by `a` and `b` | No |
| `var a as b = '(...)` | Generator bodies | Yes (independently) | Copied into each slot | No |
| Pattern destructuring on `< Ψ \|- T >` | Nowhere | N/A | Rejected (not supported) | N/A |

#### Rejected Counter-Examples

```flurry
-- REJECTED: code values cannot be structurally destructured in bindings.
fn bad_destructure(flag: bool) -> bool {
    const (inner) = '(flag);
    ~<inner>
}

-- REJECTED: local `const` aliases cannot be reassigned.
comptime fn bad_reassign_const() -> <|- bool> {
    const first as second = '(true);
    first = '(false);
    second
}
```

---

### Explicit `comptime fn` Generators and Purity Rules

Explicit `comptime fn` definitions (with or without `pure`) can accept completed compile-time data alongside expression-code parameters that have concrete contextual interfaces, compose those inputs, and return expression code.

#### Supported Generator Data Domains

| Data Category | Supported as Generator Data Input | Identity & Representation Notes |
|---|---|---|
| Scalars (`bool`, integers, `char`, etc.) | Yes | Evaluated via comptime invocation and frozen before crossing into quotes |
| `Type` values | Yes | Stay in comptime; normal-form heads are preserved without expansion |
| `Tuple<...>` | Yes | Preserves the bound normal-form `Tuple` head rather than erasing to an ad-hoc form |
| Anonymous records | Yes | Preserves field names, field order, and per-field types |
| Nominal `struct` / `enum` / newtypes | Yes | Preserves full nominal type identity and instantiated field/variant layouts |
| Expression code `< Ψ \|- T >` | Yes (as code parameter) | Preserves context ports, fixed dependencies, and correspondence witnesses |

Inside a generator body, immutable locals, mutable locals (`var`), direct returns, early returns, and conditional expressions are supported. Data arguments are evaluated and frozen through the standard comptime invocation pipeline, while code arguments carry their context witnesses through composition:

```flurry
pure comptime fn invert(code: < x: bool |- bool >) -> < x: bool |- bool > {
    '(not ~<code>)
}

fn twice(value: bool) -> bool {
    const original: < x: bool |- bool > = '(x);
    const generated = invert(invert(original));
    ~[x = value]<generated>
}
```

Calling `twice(true)` returns `true`:

1. `original` has interface `< x: bool |- bool >`.
2. The inner `invert(original)` splices `original` by default correspondence (`x` matches `x`) into `'(not ~<code>)`, yielding code semantically equivalent to `'(not x)` with interface `< x: bool |- bool >`.
3. The outer `invert(...)` wraps it a second time, yielding `'(not (not x))`.
4. `~[x = value]<generated>` connects the open port `x` to the runtime parameter `value`.

#### Definition-Site Checking, Budgets, and Interface Re-Annotation

- **Uncalled generators are fully checked.** Every generator definition is type-checked and stage-checked at its declaration site, including branches that are never selected at any call site.
- **Recursion is budget-bounded.** Recursive code construction consumes a shared compilation budget; exceeding the budget terminates generation with a diagnostic rather than hanging or emitting partial code.
- **Compatible re-annotation and renaming.** Existing code can be re-annotated with a compatible contextual interface. Renaming open ports preserves the original binding correspondence. However, a **fixed runtime dependency** (captured directly without being exposed as a port) can **never** be converted into a free substitutable port merely by re-annotating the interface.

#### Non-Pure `comptime fn` Generators

Code generators do **not** have to be marked `pure`. An ordinary `comptime fn` generator may call same-stage comptime data functions, update its own compile-time data state, evaluate default parameters, and verify program contracts:

```flurry
comptime fn opposite(value: bool) -> bool { not value }

comptime fn build_opposite(value: bool) -> <|- bool> {
    let result = opposite(value);
    '(result)
}

fn generated() -> bool {
    const code = build_opposite(false);
    ~<code>
}
```

Purity follows the [comptime purity and normal-form rules](../comptime/purity-and-normal-form.md) as a trusted promise rather than a prerequisite for code generation:

- Omitting `pure` is **never** a reason to reject a code generator.
- Definition-site checking validates types, contracts, and stage boundaries without executing the generator body.
- Every actual invocation still completes its data inputs and resulting code value while respecting stage isolation, program contracts, and resource budgets.
- Omitting `pure` does **not** grant permission to read quoted runtime context variables, does **not** open runtime function calls during comptime execution, and does **not** turn a `quote fn` into a `comptime fn`.
- Method generators likewise follow comptime `self` value-reference semantics (no source-level comptime pointers).

#### Rejected Counter-Examples

```flurry
fn runtime_helper(x: bool) -> bool { not x }

-- REJECTED: non-pure `comptime fn` still cannot call a runtime function directly.
comptime fn bad_runtime_call(x: bool) -> <|- bool> {
    let y = runtime_helper(x);
    '(y)
}

-- REJECTED: non-pure `comptime fn` cannot read a quoted runtime port as comptime data.
comptime fn bad_read_port(code: <x: bool |- bool>) -> <|- bool> {
    if x { code } else { '(false) }
}

-- REJECTED: re-annotating a fixed capture cannot expose it as a free port.
fn bad_reannotate(flag: bool) -> bool {
    const captured = '(flag);
    const widened: <x: bool |- bool> = captured;
    ~[x = false]<widened>
}
```

---

### Comptime Callbacks, Runtime Function Identities, and Value-Clause Assembly

Generators can receive compile-time functions as data callbacks, including named `comptime fn` declarations, explicit generic instantiations, and capture-free lambdas:

```flurry
comptime fn invert(value: bool) -> bool { not value }

comptime fn build_with(
    action: comptime fn(bool) -> bool,
    value: bool,
) -> <|- bool> {
    let result = action(value);
    '(result)
}

fn generated_callback() -> bool {
    const code = build_with(invert, false);
    ~<code>
}
```

#### Rules Governing Callbacks and Declaration Identities

1. **Named callbacks and capture-free lambdas.** A named callback stores its declaration identity together with any instantiation arguments. A capture-free lambda stores its already type-checked body. Neither representation serializes an active capture graph.
2. **Forwarding and contract preservation.** Ordinary data operations, default expressions, and explicit `implicit` named supplies can forward callbacks freely. Executing a callback preserves both its program contracts and its comptime stage check.
3. **No comptime pointers.** The comptime stage has no source-level pointer types (`*T`, `.ref`, `.*`). When a caller's compile-time data must be mutated in place, it uses comptime method `self` value-reference semantics; an active value reference can never be frozen as a code constant or exported as a runtime result.
4. **Runtime named functions and static trait methods as declaration identities.** A generator may accept runtime named functions and static trait methods (including explicit generic instantiations) as compile-time data values representing their declaration identities. The generator **cannot** invoke them at compile time, but it **can** place calls to them inside a returned quotation so that the generated runtime code executes them.
5. **Explicit closure types and aggregate reconstruction.** Explicit closure types carry snapshot-verified owned capture environments; such callbacks may mutate their own captured state, but cannot transport active value references or cyclic capture graphs. Structural tuples, anonymous records, structs, enums, and newtypes can recursively store capture-free comptime callbacks, with each field crossing the generator data-reconstruction boundary independently. Structs and enums reconstruct according to their instantiated field layouts, newtypes reconstruct through their representation types, and all preserve their nominal type identities. None of this relaxes the rank-1 restriction on quoted-code interfaces.

#### Passing Runtime Function Identities into Quotes

The generator selects a runtime function at compile time while keeping the actual call strictly inside the quoted runtime expression:

```flurry
fn invert(value: bool) -> bool { not value }

comptime fn emit(action: fn(bool) -> bool) -> <|- bool> {
    '(action(false))
}

fn run() -> bool {
    const code = emit(invert);
    ~<code>
}
```

Function-identity reconstruction preserves both the declaration identity and all instantiation arguments; it does **not** collapse the function into an ordinary scalar normal term. Call-stage checks and function contracts remain enforced normally—passing a function by identity never erases its preconditions.

When receiving a function identity, **every** value clause of that function is domain-checked even if the value clause does not appear in the ordinary runtime parameter signature. If a value clause's domain depends on a preceding `Type` input, the domain is substituted first and checked afterward. Placing a function identity inside a tuple or other aggregate does not bypass this domain check, and static trait method identities obey the exact same rules.

#### Assembling Structured Data from Generator Value Clauses

A generator's own value clauses may be assembled into structured data and passed as instantiation arguments to a runtime function identity. Definition-site checking preserves the symbolic clause identity without attempting to read an uninstantiated local binding; actual code generation supplies the concrete instance value:

```flurry
struct Config { enabled: bool }

comptime fn config(enabled: bool) -> Config { Config { enabled: enabled } }

fn apply(value: bool) -> bool where config: Config {
    if config.enabled { not value } else { value }
}

comptime fn configured() -> <|- bool> where enabled: bool {
    emit(apply<config(enabled)>)
}

fn configured_result() -> bool {
    const yes = configured<true>();
    const no = configured<false>();
    ~<yes> and not ~<no>
}
```

This mechanism extends uniformly to nested structs, enum payloads, and function identities forwarded through read-only comptime closures. Constructor helpers such as `config` must remain in the comptime stage and satisfy their contracts; preserving a symbolic input during definition checking does **not** authorize branching on an unknown value.

#### Read-Only Comptime Closures Capturing Function Identities

A read-only comptime closure can capture a runtime function identity and deliver it to a generator. Capture validation recurses through nested closures, preserves function-instance and static-trait-method identities, and verifies that all instantiation arguments are either completed or within an authorized `Type`-parameter scope:

```flurry
typealias Selector = %{action: fn(bool) -> bool}
    comptime fn() -> fn(bool) -> bool;

comptime fn make_selector(action: fn(bool) -> bool) -> Selector {
    || action
}

comptime fn emit_selected(select: Selector) -> <|- bool> {
    let action = select();
    '(action(false))
}

fn selected_result() -> bool {
    const code = emit_selected(make_selector(invert));
    ~<code>
}
```

Here `select()` executes at compile time solely to return the function identity `action`, while `action(false)` executes at runtime inside the spliced quote. If the body of `select` attempted to call `action(false)` directly at compile time, the stage checker would reject it. Nor does this convert a comptime lambda into a runtime closure: pointers, disallowed live references, and unfinished instantiation arguments in the capture graph remain blocked by snapshot boundaries.

#### Value-Indexed Nominal Values in Read-Only Captures

Nominal values captured by read-only closures preserve both `Type` and value parameters with their distinct kinds. For instance, `true` in `Flag<true>` is a boolean value index and must never be frozen as a `Type` parameter:

```flurry
struct Flag where enabled: bool { value: bool }

typealias Reader = %{data: Flag<true>} comptime fn() -> bool;

comptime fn make_reader() -> Reader {
    let data = Flag<true> { value: true };
    || data.value
}

comptime fn emit_reader(read: Reader) -> <|- bool> {
    let value = read();
    '(value)
}

fn reader_result() -> bool { ~<emit_reader(make_reader())> }
```

The same preservation rule applies to value-indexed `enum` types, mixed `Type`/value parameter lists, and structured value indices. Function identities may likewise carry structured instantiation arguments such as `Config { enabled: true }`: instance formation validates field types, field counts, and fixed-width numeric bounds against the declared domain and nominal layout. Snapshot verification confirms only that already domain-checked inputs possess stable representations; it neither runs arbitrary argument computations nor alters type identity.

#### Rejected Counter-Examples

```flurry
fn runtime_invert(x: bool) -> bool { not x }

-- REJECTED: comptime closure body cannot directly invoke a captured runtime function.
comptime fn bad_selector(action: fn(bool) -> bool) -> comptime fn() -> bool {
    || action(false)
}

-- REJECTED: passing a closure with a non-empty capture environment to a capture-free slot.
comptime fn bad_env_mismatch(flag: bool) -> <|- bool> {
    build_with(|x| x and flag, false)
}
```

---

### Nominal Wrappers, Owned Captures, and Snapshot Sharing Boundaries

Comptime callbacks can be embedded inside nominal configuration objects such as structs and enums:

```flurry
struct Action { callback: comptime fn(bool) -> bool }

enum Choice { none, some(Action) }

comptime fn invert(value: bool) -> bool { not value }

comptime fn configured(choice: Choice) -> <|- bool> {
    let result = choice match {
        .some(action) => action.callback(false),
        .none => false,
    };
    '(result)
}

fn configured_result() -> bool {
    const code = configured(Choice.some(Action { callback: invert }));
    ~<code>
}
```

Such configuration objects live exclusively in comptime:

- A nominal type containing a comptime callback **cannot** appear in a quoted runtime interface (`< Ψ |- T >`).
- Wrapping a disallowed value inside a nominal struct or enum cannot hide pointers or unsupported mutable capture states.
- Storing a runtime function identity inside a comptime configuration object preserves its declaration identity without changing its runtime call stage.

#### Declaring Capture Environments Explicitly

Any closure that captures bindings must declare its capture environment in its closure type (`%{...}`); a capturing closure cannot be passed where a capture-free function type is expected:

```flurry
typealias Reader = %{flag: bool} comptime fn() -> bool;

comptime fn make_reader(flag: bool) -> Reader { || flag }

comptime fn read_twice(action: Reader) -> <|- bool> {
    let first = action();
    let second = action();
    '(first and second)
}

fn captured_result() -> bool {
    const yes = read_twice(make_reader(true));
    const no = read_twice(make_reader(false));
    ~<yes> and not ~<no>
}
```

Before a generator reconstructs a callback across a boundary, the compiler recursively validates both the captured data and the closure body:

- Captured read-only callbacks undergo the same recursive validation; forwarding a callback never re-reads the original variable from its creation site.
- Snapshot validation supports scalars, tuples, anonymous records, structs, enums, newtypes, and nested callbacks.
- Nominal type arguments are validated against the active `Type` scope, and all fields are checked recursively while preserving generic layouts and enum variant identities.
- Placing callbacks inside nominal wrappers and capturing nominal objects inside callbacks are both supported.

#### Owned-Capture Mutation and Snapshot Identity

Owned captures in a comptime closure can be mutated when invoked:

```flurry
typealias Toggle = %{flag: bool} comptime fn() -> bool;

comptime fn make_toggle() -> Toggle {
    var flag = false;
    || { flag = not flag; flag }
}

comptime fn build(action: Toggle) -> <|- bool> {
    let first = action();
    let second = action();
    '(first and not second)
}

fn run() -> bool {
    ~<build(make_toggle())>
}
```

In `build(make_toggle())`, the two calls to `action()` mutate the closure's private owned `flag` slot—the first returns `true`, the second returns `false`, and the generated expression evaluates to `true and not false` (`true`). Crucially, the closure owns its captured `flag`; it does **not** borrow the local storage at `make_toggle`'s creation site.

The sharing and isolation rules are strict:

1. **Intra-snapshot sharing.** Within a single snapshot or a single generation invocation, repeated references to the same closure node share identity: successive calls observe the same environment updates.
2. **Forwarding preserves live state.** Forwarding a closure from one generator to another during the same generation invocation preserves both its node identity and its current mutated environment; the compiler does **not** re-snapshot on every argument handoff and silently lose updates. Repeated references to the same closure inside an aggregate obey the same sharing rule.
3. **Independent constant materialization creates a fresh snapshot boundary.** Independently materialized constants each begin from the state recorded at their respective snapshot creation points and never bleed mutations into one another.
4. **`self` value-reference updates and non-escaping limits.** Mutating a captured object through a comptime `self` method follows the same owned-state rules, while active value references cannot escape through captures. Cyclic capture graphs remain unsupported.
5. **Mixed aggregates.** Aggregates may simultaneously hold runtime function identities or static trait method declaration identities alongside comptime data; every actual call continues to be checked against its execution stage.

#### Generic Nominal Objects Inside Captures

Factory functions can capture generic nominal configuration objects while preserving instantiated field types:

```flurry
struct Box where T { value: T }

comptime fn make_box_reader(value: T)
    -> %{data: Box<T>} comptime fn() -> T where T {
    let data = Box<T> { value: value };
    || data.value
}

comptime fn read_box(action: %{data: Box<T>} comptime fn() -> T)
    -> <|- T> where T {
    let value = action();
    '(value)
}

fn boxed_result() -> bool {
    const code = read_box(make_box_reader(true));
    ~<code>
}
```

Nested nominal wrappers are completely transparent to capture-graph validation: even if an outer closure invokes only one field of a captured struct, snapshot verification still inspects every callback stored inside the entire captured object. Any disallowed capture state, pointer, or cyclic graph inside a nested field causes the entire capture graph to be rejected.

#### Callback & Capture Boundary Matrix

| Construct | Allowed in Comptime Generator Data | Allowed Inside `< Ψ \|- T >` Interface | Notes |
|---|---|---|---|
| Capture-free `comptime fn` | Yes | No | Stores declaration identity or checked body |
| Owned-capture `%{...} comptime fn` | Yes (acyclic) | No | Shared within invocation; fresh per constant snapshot |
| Runtime `fn(...)` declaration identity | Yes (as data only) | No (cannot invoke at comptime; callable inside quote) | Preserves declaration, instance args, and value-clause domains |
| Cyclic capture graph | Rejected | Rejected | Snapshot boundary rejects cycles |
| Active comptime `self` value reference | Local method execution only | Rejected | Cannot freeze or escape via capture/return |
| Runtime pointer (`*T`) | Rejected in comptime data | Valid in runtime quote body/context | No comptime source-level pointers |

---

### Tactic Lambdas, Post-`do` Routing, and Partial Function Context

A comptime callback parameter annotated with `lambda` reuses Flurry's tactic-lambda and trailing `post do` routing, including positional argument placeholders such as `_0`:

```flurry
comptime fn build_with(
    value: bool,
    lambda action: comptime fn(bool) -> bool,
) -> <|- bool> {
    let result = action(value);
    '(result)
}

fn generated_tactic() -> bool {
    const code = build_with(false) do { not _0 };
    ~<code>
}
```

#### Call-Site Routing Rules for `lambda` Callbacks

1. **Uniform call-site acceptance.** The same `lambda`-annotated slot accepts trailing `do { not _0 }`, an inline tactic expression `build_with(false, not _0)`, an explicit lambda `|x| not x`, or a named comptime function value.
2. **Interaction with variadic packs and `implicit` supplies.** Computed variadic packs can combine with trailing `post do` and explicit `implicit` named arguments. The `lambda` callback parameter does not need to be declared last: the router resolves the trailing `post do` slot first and then derives the remaining pack width from the remaining positional slots.
3. **Rejection conditions.** A call is rejected if multiple `lambda` parameters leave the trailing `post do` target ambiguous, if a placeholder index (`_0`, `_1`, ...) exceeds the callback's parameter arity, or if a comptime callback body calls a runtime function.
4. **Definition-site body validation without execution.** Even if the generator chooses never to invoke the supplied callback, the compiler still type-checks and stage-checks the callback body. Checking never runs a non-terminating callback body.
5. **Current scope boundary.** Capture environments whose snapshot-preserving semantics cannot yet be proven, as well as `lambda`-marked quoted-code parameters, are not yet wired.

#### Partial Function Context and Return-Type Inference

A callback's parameter types may be determined before its return type; the return type is then inferred from the callback body without requiring an explicit full function-type annotation at the call site:

```flurry
comptime fn transform(
    lambda action: comptime fn(T) -> U,
    value: T,
) -> <|- U> where T, U {
    let result = action(value);
    '(result)
}

fn selected() -> char {
    const code = transform(if _0 { 'a' } else { 'b' }, true);
    ~<code>
}
```

In `selected()`:

- Step 1: The inherent literal `true` establishes `T = bool`.
- Step 2: With `T` known, the callback slot acquires partial context `comptime fn(bool) -> ?U`, binding `_0: bool`.
- Step 3: Checking `if _0 { 'a' } else { 'b' }` determines `U = char`.
- Step 4: Both arguments evaluate in strict source order during actual invocation; inference never executes the callback body, and even an uncalled body remains stage-checked.

The same partial function context applies to ordinary capture-free lambdas and to function-typed fields inside collected variadic packs such as `Tuple<comptime fn(bool) -> U, bool>`, as well as nested tuples and named full-packet supplies.

#### Progressive Element-by-Element Candidate Updates in Direct Variadic Collection

When a generator directly collects variadic arguments, each checked element immediately updates the active call candidate so subsequent elements receive the newly acquired type context:

```flurry
comptime fn narrow(value: bool) -> u8 {
    if value { 200 } else { 0 }
}

comptime fn collect(
    ...items: Tuple<comptime fn(bool) -> U, U>,
) -> <|- U> where U {
    let (action, value) = items;
    let result = action(true);
    '(value)
}

fn collected() -> u8 {
    const code = collect(|value| narrow(value), 200);
    ~<code>
}
```

Here the first element `|value| narrow(value)` determines `U = u8`, allowing the second element `200` to be type-checked directly against `u8`. Newly obtained `Type` evidence can also advance pending clause default computations and provide target types for later interleaved code arguments. Only the checked types of earlier elements are propagated—producers are never re-invoked and later arguments are never evaluated early.

#### Named Full-Packet Tuple Literals vs. Opaque Packet Expressions

When a variadic parameter is supplied by name with a tuple literal, such as `collect(.items = (|value| narrow(value), 200))`, the compiler applies the same element-by-element checking without introducing an extra wrapper tuple layer, while evaluating literal fields in source order. By contrast, a computed expression such as `collect(.items = packet())` or a statement-bearing `do` block preserves its whole-expression evaluation boundary: the compiler neither splits it nor calls `packet()` twice to extract per-field types.

---

### Static Type Evidence Pre-Inspection Across Expressions and Patterns

When a generic callback or a numeric-literal quotation appears **before** the argument that determines its type parameter, Flurry's type pre-inspector extracts already-available static type evidence from later arguments **without reordering runtime or comptime evaluation**.

#### 1. Inherent-Type Literals and Named Function Values

Inherent-type literals (`bool`, `char`, etc.) supply type evidence immediately:

```flurry
comptime fn transform(
    lambda action: comptime fn(T) -> T,
    value: T,
) -> <|- T> where T {
    let result = action(value);
    '(result)
}

fn transformed() -> bool {
    const code = transform(not _0, false);
    ~<code>
}
```

Named function values likewise provide their full function signature—including the `comptime` stage distinction—before argument preparation runs. Explicit generic function values and static `Type` defaults can be substituted into the signature during pre-inspection without executing arbitrary default computations:

```flurry
comptime fn narrow(value: u8) -> u8 { value }

comptime fn keep(
    code: <|- T>,
    action: comptime fn(T) -> T,
) -> <|- T> where T {
    code
}

fn narrow_code() -> u8 {
    const code = keep('(200), narrow);
    ~<code>
}
```

In `narrow_code()`, the trailing `narrow` establishes `T = u8` first so that `'(200)` checks `200` as `u8`. Reading a function's signature never invokes its body: even if `narrow` diverged, passing it uncalled does not diverge. All constraints, contracts, and stage rules on the function argument are still checked normally during actual argument preparation; pre-inspection never bypasses them.

#### 2. Built-In Owned Struct and Anonymous Record Field Layouts

Field projections on known owned struct or anonymous record types supply the same static evidence (reusing `narrow` and `keep` above):

```flurry
struct Config { action: comptime fn(u8) -> u8 }

comptime fn config() -> Config { Config { action: narrow } }

fn configured_code() -> u8 {
    const code = keep('(200), config().action);
    ~<code>
}
```

Pre-inspection reads the field layout of `Config` from `config`'s declared return type to type-check `'(200)`, while `config()` still evaluates exactly once in its original source position:

- Generic structs instantiate their field types using the supplied type arguments.
- Anonymous records resolve field types directly by field name.
- If the projected field is itself a tuple pack, pre-inspection can supply both pack width and element types for a spread.
- Pre-inspection inspects **built-in owned field layouts only**: it never invokes getter methods, dispatches trait methods, or dereferences pointers. Actual field evaluation retains all producer stage, constraint, and contract checks.

#### 3. Computed Function-Value Calls

When an expression has a known function type, calling it passes its declared return type as static evidence. Here `factory()()` supplies `Tuple<bool>` to resolve `T = bool` for the earlier tactic lambda:

```flurry
comptime fn packet() -> Tuple<bool> { (false,) }

comptime fn factory() -> comptime fn() -> Tuple<bool> { packet }

comptime fn transform_packet(
    lambda action: comptime fn(T) -> T,
    value: T,
) -> <|- T> where T {
    let result = action(value);
    '(result)
}

fn packet_result() -> bool {
    const code = transform_packet(not _0, ...factory()());
    ~<code>
}
```

The same rule covers callbacks stored in configuration fields, closures returned by factories, and conditional branches sharing a common function type. Pre-inspection neither invokes the factory/callback nor selects a branch. If the function's return type still depends on ordinary argument values supplied at that call, it cannot be resolved statically from the function type alone; full argument, stage, and contract checking remain intact at actual call time.

#### 4. Tuple Spreads, Producer Signatures, and Numeric-Literal Restraint

Pre-inspection never invokes argument producers, never executes callbacks, and never prematurely picks a default numeric type (such as `Integer`) for unsuffixed numeric literals—leaving an explicit target code interface free to specify `u8` or another width. Literal tuples, existing local pack bindings, and producer signatures whose return types do not depend on uninstantiated parameters all supply element types before spreading:

```flurry
comptime fn packet() -> Tuple<bool> { (false,) }

fn from_packet() -> bool {
    const code = transform(not _0, ...packet());
    ~<code>
}
```

The same evidence works for ordinary data arguments and calls through function-valued parameters:

```flurry
comptime fn from_producer(producer: comptime fn() -> bool) -> <|- bool> {
    transform(not _0, producer())
}

fn generated() -> bool {
    const code = from_producer(|| false);
    ~<code>
}
```

If a generic producer returns a concrete type such as `bool` or `Tuple<bool>`, that concrete return type participates in inference; if the return type still contains an uninstantiated type parameter of the producer, it is not treated as caller evidence.

#### 5. Branch-Type Merging Across `if`, `when`, and `match`

When every branch of an `if`, `when`, or `match` expression produces the same statically known type (including branches producing spreadable tuple packs), pre-inspection merges that common type as evidence:

```flurry
comptime fn choose(flag: bool) -> <|- bool> {
    transform(not _0, ...if flag { packet() } else { packet() })
}
```

- Pre-inspection evaluates **no** condition, subject, guard, or branch body.
- Actual execution evaluates only the selected branch.
- Ordinary type checking still validates every branch, all stage boundaries, and pattern exhaustiveness.
- If any branch lacks static evidence or branches disagree in type, pre-inspection emits no evidence—it never skips an alternative branch merely because a condition appears constant-true.

#### 6. Explicit Clause Arguments, Type Aliases, Function Types, and Closure Qualifiers

When a producer call supplies complete explicit clause arguments, pre-inspection substitutes those arguments into the producer's return type:

```flurry
comptime fn identity(value: T) -> T where T { value }

comptime fn explicitly_typed() -> <|- bool> {
    let Flag = bool;
    transform(not _0, identity<Flag>(false))
}
```

Currently supported static type forms in pre-inspection include:

- Builtin types (`bool`, `u8`, `char`, etc.), pointer/tuple type syntax, ordinary `Type` parameters, and already-completed immutable local `Type` values, matched via standard positional and named clause rules.
- Non-generic, unconstrained `typealias` chains (e.g., `typealias Flag = bool; typealias Enabled = Flag;`), resolved recursively without executing `Type`-producing functions on the right-hand side.
- Function types, recursively reading ordinary positional parameter types and return types, preserving `fn` vs. `comptime fn` stage distinctions, and substituting both `Type` and value indices (for example, supplying `comptime fn(Flag<flag>) -> bool` lets an outer tactic lambda check `_0(Flag<flag> {})` without calling the function).
- Closure qualifiers such as `%{flag: bool} comptime fn() -> bool`, preserving environment field types and order. Consistent environment-binding renaming is permitted and empty environment qualifiers are elided, whereas non-empty environments cannot be dropped or altered in type. Environment source expressions or unsupported function-parameter protocols are not accepted early by pre-inspection and proceed through ordinary type checking.

#### 7. Producer Value Clauses and Static Normal-Form Applications

Producer value clauses also contribute static signature evidence. Pre-inspection reads literals, caller value clauses, and static defaults referencing earlier parameters in **declaration order** (regardless of named-argument source order):

```flurry
struct Flag where enabled: bool {}

comptime fn identity(value: Flag<flag>) -> Flag<flag>
    where .flag: bool = true {
    value
}

comptime fn build(
    lambda action: comptime fn(T) -> bool,
    value: T,
) -> <|- bool> where T {
    let result = action(value);
    '(result)
}

fn run() -> bool {
    const code = build(do { _0; true }, identity<.flag = true>(Flag<true> {}));
    ~<code>
}
```

Omitting `.flag` yields the same evidence via its static default `true`. If a value parameter's domain references a `Type` parameter still awaiting its default, the caller's value clause remains symbolic until that domain is completed—pre-inspection never evaluates uninstantiated caller parameters or arbitrary default computations, and complete domain, contract, input, and return checks always run at call time.

Static normal-form applications also supply type evidence:

- Ordinary normal-form heads accept mixed `Type`/value inputs, named optional inputs, and static defaults referencing preceding parameters in declaration order, with fixed-width numeric bounds checked against their declared domains.
- `Tuple` additionally supports type-list spreads and full-packet `.Es = ...` supplies. `Tuple<bool, char>` always preserves its `Tuple` normal-form head with a `TypeListValue` argument; it is never collapsed to a bare type based on body evaluation.
- Type lists may come from literals or completed immutable local lists; unknown list computations wait for normal invocation.
- When a generator forwards a call, normal-form parameter plans preserve symbolic values rather than reading uninstantiated local parameters. Omitted type slots may use static default types (including references to earlier parameters), while arbitrary `Type` producers are never executed and normal-form heads are never expanded during pre-inspection.

#### 8. Unannotated Generic Producers, Defaulted Clauses, Variadic Packs, and Property Collectors

Generic producers without explicit type arguments reuse the ordinary call type inferencer on existing parameter types, inherent-type literals, and nested calls:

```flurry
comptime fn inferred() -> <|- bool> {
    transform(not _0, identity(identity(false)))
}
```

Unsolved inference variables never leak into generator interfaces, and numeric literals remain un-defaulted during pre-inspection. Static defaults in optional `Type` or value clauses are fixed before inference, and defaults referencing an earlier parameter track that parameter's identity rather than inventing an independent choice:

```flurry
comptime fn second(first: T, second: U) -> U
    where T, .U: Type = T {
    second
}

fn defaulted() -> bool {
    const inferred = transform(not _0, second(true, false));
    const explicit = transform(not _0, second<bool>(true, false));
    ~<inferred> and ~<explicit>
}
```

In both calls, `U` follows `T` and cannot be inferred independently from `second`. For example, `.mirror: T = tag` preserves the pending identity of `tag: T`, and a fixed boolean default never flips to accommodate a conflicting argument. Supplying `.U = ...` explicitly skips the default expression completely—even if that default expression would diverge. Defaults requiring function execution remain in normal call checking and may require explicit interfaces.

Variadic collection producers and property collection producers likewise feed pre-inspection:

```flurry
comptime fn pack(...items: T) -> T where T { items }

comptime fn inspect(
    lambda action: comptime fn(T) -> bool,
    value: T,
) -> <|- bool> where T {
    let result = action(value);
    '(result)
}

fn packed() -> bool {
    const code = inspect(do {
        let (flag, letter) = _0;
        not flag and letter == 'x'
    }, pack(false, 'x'));
    ~<code>
}
```

For `transform(not _0, identity(...packet()))`, pre-inspection reads `Tuple<bool>` from `packet`'s signature, infers `identity`'s result as `bool`, and checks `not _0` without calling `packet`. Computed spreads with known element types compose in source order, while each spread evaluates once in its original source position. Unknown computed packs are never guessed.

Property collection produces an anonymous record type preserving field names and order:

```flurry
comptime fn schema(...properties: T) -> T where T { properties }

fn configured() -> bool {
    const code = inspect(
        _0.enabled and _0.letter == 'x',
        schema { enabled: true, letter: 'x' },
    );
    ~<code>
}
```

Property pre-inspection reads only already-known or inherent literal types without pre-evaluating property expressions; ordinary call checking still verifies duplicate properties, field access, contracts, and stage boundaries.

#### 9. Block-Tail Expressions, Local Annotations, and Pattern Destructuring

Pre-inspection reads the tail expression type of a `do { ... }` block and propagates known types through simple by-value local bindings, built-in tuple destructuring, and struct/anonymous-record field destructuring:

```flurry
comptime fn map_value(
    lambda action: comptime fn(T) -> T,
    value: T,
) -> <|- T> where T {
    let result = action(value);
    '(result)
}

fn annotated_block() -> u8 {
    const code = map_value(_0, do {
        let value: u8 = 200;
        value
    });
    ~<code>
}
```

- Static local annotations (`let value: u8 = 200;`) supply the target type for numeric literals; without an annotation, only existing evidence from the initializer is read, never a default numeric type.
- Initializers are still fully checked and evaluated along the normal path: changing `200` to `256` above is still rejected as out of range for `u8`.
- Nested blocks maintain isolated binding scopes, restoring the outer environment upon completion or error; no statements inside the block are executed during pre-inspection.
- Field destructuring preserves instantiated generic field types, renaming, and nested tuple patterns: `keep('(200), do { let {action: selected} = config(); selected })` determines `u8` for `'(200)` without running pattern protocols, guards, or `config()`. Unknown fields, duplicate fields, and invalid patterns remain rejected by normal pattern checking.
- Pack types that require generic instantiation or producer-parameter substitution may still require explicit type arguments or code interface annotations; pre-inspection is a deterministic evidence pass, not arbitrary full bidirectional inference scheduling.

#### 10. `match` Arms: Tuples, Records, Enums, `as`, `or`, and Guards

Inside a `match` expression with a known subject type, pre-inspection extracts binding types from built-in tuple, record, and enum variant patterns in each arm independently, emitting evidence only when every arm yields the same result type:

```flurry
comptime fn narrow_pair() -> Tuple<comptime fn(u8) -> u8, bool> {
    (narrow, true)
}

fn matched_callback() -> u8 {
    const code = keep('(200), narrow_pair() match {
        (action, true) => action,
        (action, false) => action,
    });
    ~<code>
}
```

Known enum types provide payload layouts including generic instantiations, named variant fields, contextual dot-variant resolution (`.direct`, `.configured`), and nested destructuring:

```flurry
enum Callback where T {
    direct(comptime fn(T) -> T),
    configured { action: comptime fn(T) -> T, enabled: bool },
}

comptime fn callback() -> Callback<u8> {
    Callback<u8>.configured { action: narrow, enabled: true }
}

fn enum_callback() -> u8 {
    const code = keep('(200), callback() match {
        .direct(action) => action,
        .configured { action } => action,
    });
    ~<code>
}
```

Pattern combinators preserve evidence with strict consistency checks:

- `as` patterns such as `(action, _) as whole` provide types for both the inner bindings and the entire matched tuple without altering matching semantics.
- `or` patterns evaluate each alternative in a temporary binding environment and export a binding's type only when every alternative agrees on that binding's type:

```flurry
fn combined_callback() -> u8 {
    const code = keep('(200), callback() match {
        .direct(action) or .configured { action } => action,
    });
    ~<code>
}
```

- When alternatives assign inconsistent types to a shared binding name, pre-inspection suppresses early evidence for that binding, and ordinary pattern checking rejects the type conflict or mismatched binding sets.
- Guarded patterns extract type evidence only from their inner structural pattern; guards are neither checked for truth nor executed during pre-inspection, and ordinary `match` checking enforces exhaustiveness, guard legality, and branch compatibility.

#### Summary of Static Pre-Inspection Capabilities and Invariants

| Expression / Pattern Source | Evidence Extracted | Side Effects or Calls Run? | Normal Checking Preserved? |
|---|---|---|---|
| Inherent literals (`true`, `'a'`) | Exact scalar type | None | Yes |
| Unsuffixed numeric literals (`200`) | None (never defaulted to `Integer`) | None | Yes (target width checked) |
| Named functions / explicit generics | Full signature + stage (`fn` vs `comptime fn`) | Never calls body or defaults | Yes (constraints & stage) |
| Owned struct / anonymous record field | Instantiated field type / pack width | Never runs producer/getter/deref | Yes |
| `if` / `when` / `match` branches | Common type iff all arms agree | Never runs condition/subject/guards | Yes (all arms & exhaustiveness) |
| `do { ... }` blocks & destructuring | Tail type via annotations & built-in layouts | Never runs statements or protocols | Yes |
| `or` / `as` / guarded `match` arms | Consensus binding types & whole types | Never runs guards or pattern logic | Yes |

---

### Implicit Parameters, Optional Defaults, Variadic Collection, and Property Calls

#### Explicit Named `implicit` Supply

Generator `implicit` parameters can be supplied explicitly by name using `.name = value` for both data and expression-code parameters. Ordinary positional arguments and tuple spreads never occupy `implicit` parameter slots, and generic spread target layouts exclude `implicit` slots. An explicit `comptime` marker may be written on generator parameters for clarity (all generator inputs are already required at construction time):

```flurry
pure comptime fn enabled_code(
    implicit comptime enabled: bool,
    .code: <|- bool> = '(enabled),
) -> <|- bool> {
    code
}

fn selected() -> bool {
    const code = enabled_code(.enabled = true);
    ~<code>
}
```

1. **Evaluation order.** Named supplies evaluate in source order, followed by missing default expressions and call contract verification.
2. **Scope boundary.** `implicit` is strictly a parameter supply mechanism; it does **not** grant capture or substitution authority over quoted runtime contexts.
3. **Rejections and current limit.** Missing `implicit` supplies, duplicate supplies, and runtime values crossing into comptime are rejected. Automatic ambient `implicit` resolution and other generator parameter protocols are not yet wired.

#### Optional Parameters and Comptime Default Expressions

Ordinary generator parameters support named optional entries (`.name: T = default`) for both data and expression code:

```flurry
pure comptime fn select(
    first: < x: T |- T >,
    .second: < x: T |- T > = first,
) -> < x: T |- T > where T {
    second
}

fn selected(value: bool) -> bool {
    const generated = select('[input = value](value));
    ~<generated>
}
```

- **Order and dependencies.** Explicit arguments evaluate once in source order. Missing optional parameters then evaluate sequentially in declaration order; each default may reference earlier parameters, never itself or later parameters.
- **Override skipping.** Explicitly overriding an optional parameter skips evaluating its default expression entirely—even if the omitted default would diverge and exhaust the compilation budget. Definition-site checking still validates the type and stage of every default expression.
- **Comptime default policy.** Generator default evaluation obeys the comptime invocation policy rather than the runtime default-parameter `P3` restriction.
- **Code defaults.** A default code expression such as `.second = first` inherits `first`'s binding correspondence without duplicating runtime resources. A default quotation may refer to virtual port names declared in its own contextual interface; those names are scoped exclusively to that default expression.

#### Variadic Data Collection and Tuple Spreads

Data variadic parameters (`...items: T`) collect positional arguments into a tuple following standard variadic rules, supporting empty packs, heterogeneous packs, and named full-packet supply (`.items = packet`) while preserving the bound `Tuple` normal-form head:

```flurry
pure comptime fn pack(...items: T) -> <|- T> where T { '(items) }

fn packed() -> bool {
    const code = pack(true, 'a');
    let (enabled, letter) = ~<code>;
    enabled and letter == 'a'
}
```

Computed tuple producers preserve the same collection semantics when spread with `...`:

```flurry
pure comptime fn packet() -> Tuple<bool, char> { (true, 'a') }

fn expanded() -> bool {
    const code = pack(...packet(), false);
    let (enabled, letter, extra) = ~<code>;
    enabled and letter == 'a' and not extra
}
```

Key variadic and spread rules:

1. **Whole-pack type constraint.** The declared parameter type constrains the **entire collected pack** (`pack(.items = (true, 'a'))` supplies the exact same pack without adding a nested tuple). Writing a single element type for a multi-element pack, or attempting to treat a collected tuple as a `Type` value, is rejected.
2. **Interleaved evaluation order.** When positional pack elements, spreads, and named code arguments interleave at a call site, every argument evaluates once in exact source order before final pack assembly.
3. **Literal spreads vs. computed spreads.** A literal tuple spread `...(a, b)` feeds its elements directly into normal argument checking and collection while preserving target types and interleaved order. A computed tuple spread `...packet()` runs one comptime invocation at its source site, freezes its elements, and supplies them sequentially; even an empty-pack producer is still checked and executed.
4. **Pack width determination.** Spread width comes from the pack's known tuple interface, or—when exactly one spread has unknown width and the target parameter count is uniquely fixed—from the target layout. Multiple unknown-width spreads cannot be partitioned arbitrarily, and open variadic targets require explicit pack interfaces.
5. **No cross-category smuggling.** Data inside a tuple pack can never masquerade as quoted-code evidence, and a runtime tuple producer cannot be executed at compile time merely because it appears behind `...`. Code containers and automatic supply protocols are not yet wired.

#### Direct Variadic Pre-Inspection and Partial Collection Evidence

When a generator collects variadic arguments directly, complete or partial element types supply context to earlier callbacks without requiring an intermediate `pack` helper:

```flurry
comptime fn inspect(
    lambda action: comptime fn(T) -> bool,
    ...items: T,
) -> <|- bool> where T {
    let result = action(items);
    '(result)
}

fn checked() -> bool {
    const code = inspect(
        do { let (flag, letter) = _0; flag and letter == 'a' },
        true,
        'a',
    );
    ~<code>
}
```

Empty packs, named full packets, property records, and spread packs with known return types all emit corresponding collection evidence while preserving the registered `Tuple` normal-form head. Partial collection evidence also participates in inference:

```flurry
comptime fn inspect_number(
    lambda action: comptime fn(T) -> bool,
    ...items: Tuple<T, u8>,
) -> <|- bool> where T {
    let (value, number) = items;
    let result = action(value) and number == 200;
    '(result)
}

fn checked_number() -> bool {
    const code = inspect_number(not _0, false, 200);
    ~<code>
}
```

Here `false` resolves `T = bool` inside `Tuple<T, u8>`, while `200` waits for the `u8` slot. Such partial evidence recurses through nested tuples and can unblock dependent defaults, while unknown inference parts remain strictly local to the active call candidate and are **never** published into `SemanticPool` as types containing unresolved inference variables. Types that cannot be determined from fields, parameter declarations, or target interfaces still require explicit annotations; arbitrary cyclic dependencies are not solved automatically.

#### Extended Property Calls (`name: value`)

Extended call syntax collects `name: value` properties into a generator's variadic data parameter as an anonymous record. Property names denote **record field names**, completely distinct from `.name = value` parameter-level full-packet supplies:

```flurry
pure comptime fn configure(...properties: T) -> <|- T> where T {
    '(properties)
}

fn configured() -> bool {
    const code = configure { enabled: true, letter: 'a' };
    let config = ~<code>;
    config.enabled and config.letter == 'a'
}
```

- Properties may interleave with ordinary positional arguments, tuple spreads, and code arguments; every expression evaluates once in exact source order (collection never hoists scattered properties to a single earlier evaluation point).
- Declared schema types, explicit `Type` arguments, and target code interfaces may all narrow property types and disambiguate the collector slot.
- Exactly one qualified record-collector parameter is required; duplicate property names or ambiguous multiple collectors are rejected.
- Generator property calls are restricted to compile-time code-construction positions and cannot execute at runtime via extended call syntax.

#### Unified Context-Interface Checking Across Control-Flow Branches

Across `if`, `when`, `match`, and early `return` paths inside a generator, all branches are checked uniformly for both result type and runtime context interface. A local code binding can never infer its interface solely from the first branch while silently concealing a runtime binding required by another branch; incompatible branches are rejected even when the generator is never called. Compatible port renaming follows existing correspondence rules and never promotes a fixed dependency into a substitutable port.

---

### Generator Type Clauses, Value Clauses, Dependent Domains, and Default Chains

Generators support `Type` generic clauses, trait and type-proposition constraints, named `Type` defaults, and freezable comptime value clauses.

#### Type Clauses and Normal-Form Preservation

- `where T` and `where T: Type` denote the identical type-parameter identity; an explicit domain may also be written through an alias of `Type`.
- Type parameters can be inferred from data arguments, input code result and context types, or the expected target code interface, or supplied explicitly with `<...>`.
- Instantiation substitutes input code interfaces, output code interfaces, and the generator body together. Nested generator invocations isolate their type environments, and normal-form heads are never expanded.

```flurry
pure comptime fn forward(code: < x: T |- T >) -> < x: T |- T > where T {
    code
}

pure comptime fn compose(code: < x: T |- T >) -> < x: T |- T > where T {
    forward(code)
}

fn original(value: bool) -> bool {
    const generated = compose('[input = value](value));
    let value = false;
    ~<generated>
}
```

`original(true)` returns `true`. Type inference grants no new binding correspondence: explicitly exposed ports adapt to renamed interfaces (`input` maps to `x`), whereas fixed dependencies remain immovable. Named `Type` clause defaults follow ordinary function rules and are never overwritten by call-site inference; all type constraints are verified before running the generator. Already-bound local code and data types participate in inference before argument evaluation, and completed earlier arguments propagate their type evidence to later code arguments and variadic elements without evaluating expressions early or reading runtime data. Context polymorphism and automatic `implicit quote` supply are not yet included in this tier.

#### Freezable Value Clauses in Explicit `comptime fn` Generators

Explicit `comptime fn` generators support value clauses over freezable comptime data, including scalars, aggregates, and dependent domains such as `where T, value: T`. Value clauses resolve at construction time to choose generation branches or lift constants into quoted bodies; they never introduce new runtime context ports:

```flurry
comptime fn configured() -> < input: bool |- bool >
    where .inverted: bool = false {
    if inverted {
        '(not input)
    } else {
        '(input)
    }
}

fn apply(value: bool) -> Tuple<bool, bool> {
    const direct = configured();
    const inverse = configured<.inverted = true>();
    (~[input = value]<direct>, ~[input = value]<inverse>)
}
```

1. **Supply and inference.** Positional value clauses may be supplied via `<...>` or inferred from nominal type indices in data arguments or code interfaces; named optional value clauses follow default-evaluation rules and may reference earlier clauses, with explicit overrides skipping default execution.
2. **Definition-site & stage discipline.** Uncalled generator definitions still check all defaults, all branches, and stage boundaries. Actual invocations enforce program contracts, freeze data before quoting, isolate nested invocation data environments, and reject runtime values attempting to cross via value clauses.

#### Waiting on Preceding Value Clauses and Data/Context-Port Value-Index Inference

A value default computation waits until any preceding value clause it depends on has been resolved—merely knowing the expression has type `bool` does not mean its boolean value is available:

```flurry
struct Flag where enabled: bool {}

comptime fn enabled(code: <|- Flag<flag>>) -> <|- bool>
    where flag: bool, .fallback: bool = flag {
    if fallback { '(true) } else { '(false) }
}

fn run() -> bool {
    const yes = enabled('(Flag<true> {}));
    const no = enabled('(Flag<false> {}));
    ~<yes> and not ~<no>
}
```

Here `flag` is inferred from the quoted code's result type `Flag<flag>` **without** executing the quoted body, and `fallback` is evaluated only afterward. If two inputs deduce conflicting values for the same value clause, the call is rejected.

Value indices inside ordinary data arguments—including values forwarded through generic comptime producers and computed packs—also feed value-clause inference:

```flurry
comptime fn make(value: Flag<flag>) -> Flag<flag> where flag: bool { value }

comptime fn enabled_data(value: Flag<flag>) -> <|- bool> where flag: bool {
    if flag { '(true) } else { '(false) }
}

fn run_data() -> bool {
    const code = enabled_data(make(Flag<true> {}));
    ~<code>
}
```

Pre-inspection preserves the distinction between `Type` and value parameters, reading static type identities, literal value indices, and existing clause bindings. Uninstantiated values inside generic wrappers retain their symbolic clause identity so successive invocations (`true` then `false`) never share stale bindings. Fixed-width integer indices are checked against their declared domains, while general value computations remain in ordinary call checking without extra producer calls.

Value indices can likewise be inferred from explicit code context ports (`x: Flag<flag>`): the port preserves its full indexed type identity so splicing cannot substitute a runtime binding with a mismatched index, and fixed captures still cannot be promoted into substitutable ports.

#### Dependent Value Domains and Multi-Step Default Chains

Later value clauses may declare domains that depend on earlier value indices, with their defaults checked inside the substituted domain:

```flurry
comptime fn witnessed() -> <|- bool>
    where flag: bool, .witness: Flag<flag> = (Flag<flag> {}) {
    if flag { '(true) } else { '(false) }
}
```

For `witnessed<true>()`, the default witness has type `Flag<true>`, and supplying `Flag<false> {}` is rejected. Earlier parameters are visible in declaration order only; a later value parameter cannot appear in an earlier parameter's domain.

Value defaults can also wait for an ordinary argument or the expected target code interface to resolve a `Type` clause, and subsequent `Type` defaults can consume that newly computed value default:

```flurry
trait Initial {
    comptime fn initial() -> Self;
}

impl Initial for bool {
    comptime fn initial() -> bool { true }
}

comptime fn build() -> <|- T>
    where T :- Initial, .value: T = T.as(Initial).initial() {
    '(value)
}

fn enabled() -> bool {
    const code: <|- bool> = build();
    ~<code>
}
```

Dependency inspection on default chains reads only types and binding identities without running producer functions. Once prerequisite `Type` evidence arrives, the default chain executes before checking subsequent arguments so numeric literals, quoted code arguments, and spreads receive the resulting target types, reusing each computed default within the same call:

```flurry
comptime fn is_bool(kind: Type) -> bool { kind == bool }

comptime fn Width(flag: bool) -> Type {
    if flag { u8 } else { u16 }
}

comptime fn choose(code: <|- U>, first: T) -> <|- U>
    where T, .flag: bool = is_bool(T), .U: Type = Width(flag) {
    code
}

fn widths() -> Tuple<u8, u16> {
    const narrow = choose('(200), true);
    const wide = choose('(500), 'a');
    (~<narrow>, ~<wide>)
}
```

In `widths()`:

1. `true` determines `T = bool`; the chain computes `flag = true` and `U = u8`; then `'(200)` checks `200` against `u8`.
2. `'a'` determines `T = char`; the chain computes `flag = false` and `U = u16`; then `'(500)` checks `500` against `u16`.
3. `choose('(256), true)` is **rejected**: the compiler never overrides a derived `U = u8` default to accommodate an out-of-range numeric literal.
4. Both uncalled generators and explicitly overridden defaults undergo stage checking so runtime calls can never hide inside an unused default.

General reverse inference for arbitrary value clauses is not provided: if an unfinished default itself determines the type or code interface needed to check arguments, explicit clause arguments may still be required. Value-clause support in `comptime fn` generators does not open value generic clauses on `quote fn`.

#### Rejected Counter-Examples

```flurry
-- REJECTED: out-of-range numeric literal cannot override the default chain `U = u8`.
fn bad_width_override() -> u8 {
    const code = choose('(256), true);
    ~<code>
}

-- REJECTED: conflicting value-clause inference for `flag` (`true` vs `false`).
comptime fn pair_flags(a: Flag<flag>, b: Flag<flag>) -> <|- bool>
    where flag: bool {
    '(flag)
}
fn bad_flag_conflict() -> bool {
    ~<pair_flags(Flag<true> {}, Flag<false> {})>
}

-- REJECTED: mismatched witness domain (`Flag<false>` supplied where `flag = true`).
fn bad_witness() -> bool {
    ~<witnessed<true, .witness = Flag<false> {}>>()
}
```

---

### Structured Data Destructuring, `match`, `var` Reassignment, and Loops in Generators

#### Irrefutable Destructuring and Enum Matching on Comptime Data

Structured configuration objects can guide code-generation branches or have their completed fields lifted directly into quotations:

```flurry
struct Options { invert: bool }

pure comptime fn configured(options: Options) -> < x: bool |- bool > {
    let {invert} = options;
    if invert { '(not x) } else { '(x) }
}

fn negate(value: bool) -> bool {
    const code = configured(Options { invert: true });
    ~[x = value]<code>
}
```

Irrefutable `let` patterns in generators reuse Flurry's standard pattern rules, including nested record and tuple destructuring, disjunction binding remapping, and sequential pattern computations (`and ... is ...`). Even uncalled generators check field names, types, exhaustiveness, and stage boundaries. Data computations cannot inspect quoted runtime contexts or invoke runtime functions; handing a runtime function identity to a comptime helper does not constitute calling it, and any data lifted into a quote must freeze through immutable values.

#### Control-Flow-Driving `match` in Generators

A generator's `match` expression can either produce expression code directly or drive imperative construction control flow (`return`, `break`, `continue`). The subject evaluates exactly once, patterns and guards reuse the ordinary matcher, bindings from the winning arm enter only that arm, and every unchosen arm still undergoes definition-site checking:

```flurry
enum Step { skip, wrap(bool), stop }

pure comptime fn generated(first: Step) -> < x: bool |- bool > {
    var step = first;
    var code: < x: bool |- bool > = '(x);
    while true {
        step match {
            .skip => { step = .wrap(true); continue; },
            .wrap(invert) => {
                const previous = code;
                code = if invert { '(not ~<previous>) } else { previous };
                step = .stop;
            },
            .stop => { return code; },
        };
    }
}
```

- `generated(.skip)` wraps `x` in `not` once and returns `'(not x)`; `generated(.stop)` returns `'(x)` unchanged.
- `return`, `break`, and `continue` inside generator `match` arms target the **generator** itself; control flow written inside a quotation `'(...)` targets the generated runtime program.
- When every finite path of a tail `match` returns code, no redundant trailing expression is required. Missing returns, incompatible result or context interfaces, insufficient exhaustiveness, or stage violations are rejected.
- Different arms may destructure different payload types; internal matcher types used to carry arm bindings are never published into runtime artifacts.

#### Mutable `var` Bindings and Whole-Value Reassignment

Both data locals and code locals inside generators support `var` declarations and whole-value reassignment, enabling iterative wrapping of quoted code:

```flurry
pure comptime fn twice() -> < x: bool |- bool > {
    var code: < x: bool |- bool > = '(x);
    const original = code;
    code = '(not ~<original>);
    code = '(not ~<code>);
    code
}
```

- **Snapshot aliasing.** Copying `code` into `const original = code;` preserves the value held at that moment; subsequent reassignments to `code` never modify `original`.
- **Interface stability.** Reassignment must preserve the variable's result type and contextual interface. Compatible port renamings adapt automatically, and default correspondences travel with the assigned code value.
- **No synthetic port promotion.** Inferred fixed runtime dependencies stay bound to their original correspondence—reassignment cannot inject new runtime inputs or turn a fixed dependency into an arbitrarily substitutable port. Ambiguous correspondences require explicit ports.
- **Block scoping.** Mutations to outer `var` bindings from nested construction blocks persist after the block exits, while locals declared inside the nested block never leak outward.

#### `while` Loops, Explicit Code-Block Annotations, and Reachability Analysis

`while` loops drive iterative code accumulation and support statement `if`, nested loops, labeled `break`/`continue`, early `return` from inside loops, and compound assignment on data locals:

```flurry
pure comptime fn invert_times(count: u8) -> < x: bool |- bool > {
    var remaining = count;
    var code: < x: bool |- bool > = '(x);
    while remaining > 0 {
        const previous = code;
        code = '(not ~<previous>);
        remaining -= 1;
    }
    code
}
```

Zero iterations leave the initial code untouched. Uncalled generators check the loop body without executing it. At invocation time, loop iterations, environment snapshots, and code copies all draw from the shared construction budget; exceeding the budget fails cleanly without emitting partial code. Runtime `while` loops inside quotations remain strictly isolated control targets from generator loops.

An explicit `< Ψ |- T >` annotation on a local code binding selects the code-construction checking path, allowing a `do` block to deliver code solely via `return` inside `while` or `inline for`:

```flurry
pure comptime fn build() -> <|- bool> {
    let code = do {
        inline for index in 0..1 { return '(true); }
    };
    code
}
```

The annotation identifies the expected code category without serving as a termination or return proof: empty ranges and loops that might execute zero times still require a fallback return. An explicit interface also allows definition-site checking of non-terminating construction blocks such as `let code: <|- bool> = do { while true {} };`—checking never executes the loop, while actual invocation fails upon exhausting the construction budget.

Control-flow analysis classifies every statement and expression across five distinct outcomes:

1. Normal fallthrough;
2. Generator `return`;
3. `break` targeting a specific enclosing loop label;
4. `continue` targeting a specific enclosing loop label;
5. Divergence (no finite exit).

Whenever every finite reachable path returns code (for example `while true { return '(true); }`), a trailing expression may be omitted; if any path can exit the loop without returning code, the generator is rejected. A non-terminating definition is not treated as a missing return, though invoking it hits the budget limit. The checker never runs the generator to prove termination: it performs only finite static reasoning over boolean literals combined with `not`, `and`, and `or`. Any condition lacking static proof retains both paths, and unreachable code is never skipped during type or stage checking.

#### Bounded `inline for` Ranges and `tuple_enumerate`

Protocol-driven ordinary `for` generation is not yet wired. Generators support `inline for` over bounded `Integer` ranges (`..` and `..=`) and over tuples via `'tuple_enumerate`:

```flurry
pure comptime fn invert_times(count: Integer) -> <|- bool> {
    var code = '(true);
    inline for index in 0..count {
        code = '(not ~<code>);
    }
    code
}

fn run() -> bool { ~<invert_times(3)> }
```

Normative rules for bounded `Integer` `inline for`:

- **Endpoints and direction.** Range bounds evaluate to completed comptime `Integer` values and iterate in ascending order (`..` exclusive, `..=` inclusive). Empty and reversed ranges execute zero iterations.
- **Per-iteration binding isolation.** The loop index and any bindings introduced by an irrefutable loop pattern are freshly created per iteration, cannot be reassigned, and do not leak outside the iteration.
- **Filtering and transfers.** Guards such as `inline for index if index != 1 in 0..count`, nested loops, labeled `break`/`continue`, and early `return` of code are supported.
- **Empty-range checking vs. execution.** Even for a statically empty range, definition-site checking validates the pattern, guard, and loop body—including stage checks on `and ... is ...` computations inside the pattern so runtime calls are rejected even in uncalled generators. During actual construction, an empty range does **not** run pattern computations, guards, or the body, so a valid non-terminating comptime pattern computation is never triggered by an empty range.
- **Non-emptiness evidence and budget.** Definition-site reachability derives non-emptiness exclusively from checked constant integer bounds (never by calling endpoint functions or fabricating sample values for abstract indices). Only when a range is proven non-empty, the guard is proven true, and every body path returns code may the trailing return be omitted (`inline for index in 0..1 { return '(true); }`). Otherwise—for empty ranges, unknown bounds, fallible guards, or fallthrough/`break`/`continue` paths—a subsequent code return is required; transfers to outer loops propagate to their target labels. Unrolling, endpoint arithmetic, pattern selection, and code copying share the construction budget, with a current cap of **100,000** unrolled iterations per range.

For tuples, `'tuple_enumerate` yields each element directly at its exact static type:

```flurry
pure comptime fn toggle_selected(values: Tuple<bool, bool, bool>) -> <|- bool> {
    var code = '(false);
    inline for element in values'tuple_enumerate {
        if element { code = '(not ~<code>); }
    }
    code
}
```

- The input tuple evaluates once during actual construction.
- Each element checks the loop body under its **own** individual type—heterogeneous tuples are never narrowed to a common supertype—and the element binding is non-reassignable.
- Definition-site checking never fabricates element values or calls input functions.
- Filtering, `continue`, `break`, outer-label transfers, and early returns mirror range-loop rules. Even elements skipped by filters, shadowed by earlier returns, or belonging to an empty tuple are still type- and stage-checked.
- An unfiltered non-empty tuple whose body unconditionally returns code may omit a trailing return; an empty tuple checks the pattern, guard, and body once against an abstract element type without unrolling any runtime iterations. All input and unrolling work counts against the shared construction budget.

#### `when`, `inline if`, and `inline when` in Generators

Generators support sequential `when` expressions and statements, as well as `inline if`, `inline when`, and `inline if value is do { ... }` for choosing code values, updating mutable locals, returning early, or branching inside generator loops:

```flurry
pure comptime fn choose(first: bool, second: bool) -> <|- bool> {
    let code = when {
        first => '(false),
        second => '(true),
        else => '(false),
    };
    code
}

pure comptime fn early(enabled: bool) -> <|- bool> {
    when {
        enabled => return '(true),
    }
    '(false)
}

fn run() -> bool { ~<choose(false, true)> }
```

- `let code = inline if enabled { '(true) } else { '(false) };` performs its decision strictly at comptime; the `inline` qualifier never skips type, stage, or contextual-interface checking on unselected branches.
- At invocation time, `when` evaluates conditions sequentially and stops at the first matching arm, leaving subsequent conditions and arm bodies unexecuted. Definition-site checking validates all conditions and arms regardless.
- Arm-local bindings stay scoped to their arm, while mutations to outer `var` bindings persist.
- A code-producing `when` expression **must** include an `else` arm; statement-form `when` without `else` falls through when no arm matches.
- When all finite reachable paths return code—such as `when { false => return '(false), true => return '(true) }`—a trailing expression may be omitted.
- `break` and `continue` inside a generator `while`'s `when` target the generator loop and never leak into quoted bodies.

#### Generator Control-Flow Constructs Summary

| Construct | Unselected Branches Checked? | Tail Return Omissible When All Finite Paths Return? | Budget & Limit Notes |
|---|---|---|---|
| `if` / `inline if` | Yes (types, stages, context interfaces) | Yes | Evaluates selected branch only |
| `when` / `inline when` | Yes | Yes (code-value form requires `else`) | Evaluates sequentially until first match |
| `match` | Yes (including payload & exhaustiveness) | Yes | Subject evaluated once; arms isolated |
| `while` | Yes | Yes (e.g., `while true { return ...; }`) | Iterations & copies draw from construction budget |
| `inline for` (range) | Yes (even empty ranges) | Only for constant non-empty range + true guard | Shared budget + max 100,000 iterations per range |
| `inline for` (`tuple_enumerate`) | Yes (per-element types; empty checks abstract elem) | Only for unfiltered non-empty tuple | Heterogeneous per-element typing; shared budget |

---

### Guarded Bindings, Comptime State Frames (`ComptimeSlots`), and Mutation Snapshots

#### `let-else`, `var-else`, and Guarded Whole-Code Bindings

Generators support `let-else` and `var-else` with pattern guards:

- Winning bindings enter the enclosing construction scope (`var` bindings remain reassignable).
- Candidate bindings from a failed match or failed guard never enter the `else` block.
- The `else` block must diverge (`return`, enclosing loop jump, or non-terminating loop) so execution cannot fall through to uses of unbound names.

Whole-value code bindings also support guarded bindings with identifiers, `_`, and `as` aliases:

```flurry
comptime fn choose(enabled: bool) -> <|- bool> {
    let selected if enabled = '(true)
        else { return '(false); };
    selected
}

fn yes() -> bool { ~<choose(true)> }
fn no() -> bool { ~<choose(false)> }
```

1. The initializer constructs the code value once (without executing its quoted runtime body), and the guard then evaluates at comptime.
2. If the guard evaluates to `false`, outer comptime mutations already performed by the initializer or guard are **not** rolled back; the candidate code binding stays out of `else`, and any shadowed outer name resolves to its original outer binding inside `else`.
3. On success, the code binding preserves all context ports and default correspondences (`var` is reassignable; `let` is not).
4. Definition-site checking validates the `else` branch's code interface, stage, and divergence even when the guard is the constant `true`. Structural pattern destructuring on code values remains unsupported.

#### Independent Comptime Data Frames (`ComptimeSlots`)

Generator local pattern matching, `match`, and `let ... else` execute inside an independent comptime data frame (`ComptimeSlots`). Initializers evaluate once; a failing pattern skips its guard, while a guard returning `false` leaves any outer data mutations visible to subsequent arms or `else`.

Because the comptime stage has no `.ref` or `.*` pointers, mutating generator local state uses `var` bindings, struct/record fields, or comptime methods with value-reference `self`:

```flurry
struct FlagState { enabled: bool }

impl FlagState {
    comptime fn enable(self) {
        self.enabled = true;
    }
}

comptime fn build(enabled: bool) -> <|- bool> {
    var state = FlagState { enabled: false };
    let true = enabled else { return '(false); };
    state.enable();
    let result = state.enabled;
    '(result)
}
```

Ordinary generator `match` shares the same active `ComptimeSlots` frame: candidate bindings never leak to sibling arms or failure branches, and any quotation captures a **frozen value snapshot** rather than a live storage slot.

Destructuring completed enum data with `let-else` works identically:

```flurry
enum Input { none, some(bool) }

pure comptime fn configured(input: Input) -> < x: bool |- bool > {
    let .some(enabled) = input else { return '(x); };
    '(x and enabled)
}
```

Here `.none` produces `'(x)`, and `.some(false)` produces `'(x and false)`. Uncalled definitions still check `else` for stage and result type without executing infinite loops; invoking a diverging `else` fails on construction budget. Only completed data is destructured—code witnesses are never disguised as matchable data objects.

#### Nested Field Updates, `BitVec` Writebacks, and Transactional Update Frames

Completed comptime data supports:

- Whole-value `var` reassignment;
- Nested `struct` and anonymous-record field assignment and compound assignment;
- `BitVec` field-view, index, slice, and nested-slice normal and compound writebacks.

Rules governing generator state mutation:

1. **Binding vs. field mutability.** Field writes on a `let` struct binding follow Flurry's [binding rules](../resource-management/bindings.md): `let` prevents rebinding the variable name, not mutating fields inside a mutable place. Attempting to write into a quoted runtime context is always rejected.
2. **No `.ref` or `.*` in comptime.** Comptime generator frames reject forming `.ref` addresses or dereferencing `.*`. All cross-statement and cross-method updates happen via `var` bindings, nested field paths, or comptime `self` value-reference methods.
3. **`BitVec` compound writeback order.** For `BitVec` index, slice, and nested-slice compound assignments, the target place and all selectors are prepared once in source order; the old bit-slice is read; the right-hand side and the selected operator protocol execute at comptime; and the resulting bits are written back to the original slice while preserving any mutations the right-hand side made to disjoint bits of the same object. `BitVec` does not automatically acquire `Integer` arithmetic merely by supporting writeback, dynamic indices remain bounds-checked, and active value references can never escape as runtime code or constants.
4. **Frozen quotation snapshots.** Updating generator state never mutates data snapshots already captured by previously created quotations:

```flurry
struct Flag { enabled: bool }

pure comptime fn choose(select: bool) -> <|- bool> {
    var first = Flag { enabled: false };
    var second = Flag { enabled: false };
    if select {
        first.enabled = true;
    } else {
        second.enabled = true;
    }
    '(first.enabled == select and second.enabled != select)
}

fn run() -> bool { ~<choose(true)> and ~<choose(false)> }
```

5. **Atomic transactional commit and rollback.** Every update frame captures all data roots referenced by both selectors and the right-hand side. The entire expression runs in ordinary evaluation order, and all modified roots are written back to the generator environment **only after every result freezes successfully**; any failure rolls back without publishing partial state:

```flurry
struct State { flag: bool }

pure comptime fn update_pair() -> <|- bool> {
    let first = State { flag: false };
    let second = State { flag: false };
    const before = '(not second.flag);
    first.flag = do {
        second.flag = true;
        second.flag
    };
    if first.flag and second.flag { before } else { '(false) }
}
```

After evaluating `update_pair()`, both `first.flag` and `second.flag` become `true`, while `before` retains the snapshot `true` (`not false`) captured before the update. The update frame copies only the data roots actually referenced by that expression, charges copying, execution, and freezing against the construction budget, and never lets nested right-hand-side writes bypass `let` rebinding restrictions or mutate quoted runtime contexts.

The same transactional state frame governs data initializers, `if`/`when`/`while` conditions, call arguments and spreads, `match` subjects, and `inline for` range endpoints:

```flurry
struct Counter { count: u8 }

pure comptime fn count_conditions() -> <|- bool> {
    let state = Counter { count: 0 };
    let ready = do { state.count += 1; true };
    while do { state.count += 1; state.count < 3 } {}
    '(ready and state.count == 3)
}
```

Short-circuit `and`/`or` right-hand sides, unselected branches, and later `when` arms still do not execute. Internally, adjacent data evaluations reuse local storage slots matching the current snapshot, verify known scalar and record-field snapshot facts upon entry so contract verification remains sound, and restore storage contents and ownership state on evaluation or freezing failure before committing updates atomically. Where internal evaluator storage frames track live references across statements or inside tuples, records, enum payloads, newtypes, variadic collections, property packs, and spread packs, original owners must remain alive throughout, pack producers still evaluate once in source order without duplicating targets, and no live reference or pointer may ever be embedded into runtime code or frozen constants. Definition-site checking still validates types and stages without executing updates, and ordinary local `const` closure-graph snapshots keep their dedicated freezing path.

---

### Local `Type` Evidence, Schema Projections, and `meta.List<Type>`

Immutable local bindings inside generators preserve statically determined `Type` values so they can serve as subsequent local type annotations and generic arguments. Nested tuple/record destructuring, whole-value aliases, and direct field projections on record literals or completed record constants all preserve this `Type` evidence:

```flurry
pure comptime fn identity(value: T) -> T where T { value }

pure comptime fn typed_code() -> <|- bool> {
    let (Word, Flag) = (u8, bool);
    let value: Word = 17;
    let copied = identity<Word>(value);
    let enabled: Flag = true;
    '(enabled and copied == 17)
}
```

Both `let {word: Word} = Description { word: u8 };` and `let Word = Description { word: u8 }.word;` deliver `Word = u8`, provided `Description` declares a `Type`-typed `word` field. Field mapping preserves nominal declaration identity and field indices (and checks field names for anonymous records). Extracting projected `Type` evidence never skips runtime construction checks—other fields' computations and contracts still execute during actual generation and may fail.

A fully known local schema object can be saved, aliased, and projected through nested fields:

```flurry
struct Description { word: Type, flag: Type }

comptime fn described_code() -> <|- bool> {
    let schema = Description { word: u8, flag: bool };
    let alias = schema;
    let Word = alias.word;
    let Flag = alias.flag;
    let value: Word = 17;
    let enabled: Flag = true;
    '(enabled and value == 17)
}
```

Important boundaries on local `Type` tracking:

1. **Conservative invalidation of mutable object snapshots.** Because a `let` struct binding's fields can still be mutated, definition-site checking conservatively discards schema field snapshots after any call, field write, or place mutation so stale field values can never justify later types. Independent immutable `Type` bindings retain their identity. Fine-grained place and alias invalidation analysis is not yet implemented, so unrelated calls cannot be assumed to preserve schema snapshots.
2. **No speculative evaluation or normal-form head expansion.** Only statically determined types from syntax/type checking are tracked—the checker never runs unknown `Type`-producing functions, never guesses the value of a `var` `Type` binding after control-flow joins, and never expands normal-form heads (`Identity<Word>` does not become equal to `Word` merely because its body returns `Word`).
3. **Known immutable `meta.List<Type>` propagation.** Completed immutable type lists travel through local bindings and aliases and feed `Tuple` spreads or full-packet `.Es = ...` supplies while keeping `Tuple`'s normal-form head intact:

```flurry
comptime fn typed_pair() -> <|- bool> {
    let fields: meta.List<Type> = [bool, u8];
    let Product = Tuple<.Es = fields>;
    let pair: Product = (true, 17);
    let (enabled, number) = pair;
    '(enabled and number == 17)
}
```

This relies on bound `meta.List` and `Tuple` constructors and also supports known empty type lists (noting that empty-type-list type construction does not imply empty-tuple loop-body verification). Definition-site checking reuses structured normal-form analysis without invoking unknown `Type` producers inside the list, while actual generation executes the original expressions and validates formation contracts.

4. **Strict comptime boundary for `Type` and data freezing.** `Type` values remain strictly in comptime (where they support type equality comparisons) and can never be delivered across a runtime interface—not even when wrapped inside a nominal struct or enum. Data freezing likewise rejects pointers, callable identities, and active storage even inside nominal wrappers, and never expands user normal-form heads to accept data. Refutable `let` patterns always require a diverging `else` branch.

---

### Quote Functions (`quote fn`): Templates, Expansion, Generics, Methods, Variadics, and Staged Comptime Parameters

#### Template Storage and Guaranteed Expansion

The checked body of a `quote fn` is stored separately in the FCU's `quote_templates` table and rendered in S-expression dumps inside `(quote-template ...)`. A quote template retains its generics, contracts, default expressions, and source origins:

- A `quote fn` has **no** runtime function entry point and **cannot** escape as a runtime function pointer (`fn(...) -> ...`).
- Direct applications of a `quote fn` inside another quote template may remain unexpanded until the outer template is instantiated; direct applications inside executable runtime functions **must** expand completely.
- Elaboration checks template bodies directly, rejecting identity conflicts and stage violations even before expansion.

#### Core Expansion, Evaluation Order, Logical Return Boundary, and `DR-0019`

Concrete ordinary-parameter `quote fn` applications expand directly into source-equivalent IR:

```flurry
quote fn choose(value: bool) -> bool {
    while true {
        if value { return true; }
        break;
    }
    false
}

fn inverted(value: bool) -> bool {
    not choose(value)
}
```

Normative expansion rules:

1. **Strict single evaluation of ordinary arguments.** Every ordinary argument evaluates exactly once in call-site order before entering the expanded body—including arguments that the body never uses.
2. **Fresh binding identities and zero runtime call.** The expanded body and its parameters receive fresh lexical identities, leaving no runtime function call behind.
3. **Closed logical return boundary (`DR-0019`).** `return true;` inside `choose` completes only that `quote fn` application (implemented via a private compiler-origin result enum and loop exit that leaves nested closures' own `return` intact), so `inverted(true)` evaluates `not true` and returns `false`. Unreturned local resources are cleaned up inside the expanded application, while the returned resource transfers ownership to the caller. By the same closed-boundary rule (`DR-0019`), ordinary expression quotations `'(...)` also enforce a closed control boundary: unclosed `return`, `break`, `continue`, or `resume` inside `'(...)` cannot hijack the outer splicing caller.
4. **Independent single-hole limit per quote or `quote fn` body.** Every quote body and every `quote fn` body enforces the single-hole rule independently: an explicit splice `~<...>` and a `quote fn` application cannot both appear inside the same quote/`quote fn` body. Ordinary runtime `fn` bodies are **not** quotes and may contain arbitrarily many `quote fn` applications. Generators may return expression code containing `quote fn` applications.
5. **Budgeted recursion with no runtime fallback.** Recursive `quote fn` expansion draws from the compilation budget; exhausting the budget fails compilation rather than silently falling back to a runtime call.

#### Default Parameters in `quote fn`

Default parameters on `quote fn` reuse ordinary call routing: all explicit arguments evaluate once in source order, and missing optional parameters then evaluate sequentially in the callee's parameter environment without re-evaluating earlier arguments or being captured by shadowing locals in the caller:

```flurry
fn opposite(value: bool) -> bool { not value }

quote fn choose(
    first: bool,
    .second: bool = opposite(first),
    .third: bool = opposite(second),
) -> bool {
    second and not third
}

fn selected() -> bool {
    choose(true, .second = true)
}
```

In `selected()`, `opposite` runs only once (for `.third`). Reading a `Copy` field directly from a preceding resource parameter does not require the whole resource object to be `Copy`, while move checking still enforces object availability; expressions that construct or call functions to project a field do not automatically obtain stability evidence just because their result is `Copy`. Default computations must satisfy stability and finite-completion evidence before the template exits the executable function table; expansion never relaxes default-parameter rules. The internal return wrapper carries a compiler-origin tag solely to prove structured cleanup runs no extra user destructor code—it never grants `Copy` to wrapped resources.

#### `Type` Generics, Constraints, and Named `Type` Defaults on `quote fn`

`quote fn` supports `where T`, `where T: Type`, `where T :- Trait`, `requires` type propositions, and named `Type` defaults:

```flurry
quote fn identity(value: T) -> T where T { value }

pure fn forward(value: T) -> T where T { identity(value) }

fn checked() -> bool {
    forward(true) and identity('a') == 'a'
}
```

```flurry
quote fn keep(value: T) -> T where .T: Type = bool { value }

fn defaults() -> bool {
    keep(true) and keep<.T = char>('a') == 'a'
}
```

- Instantiation substitutes types, default expressions, and ordinary call metadata before hygienic expansion, never expanding normal-form heads.
- Trait bounds and type-equality obligations must obtain valid proof evidence before expansion—eliminating the runtime call never bypasses constraints.
- Explicit instantiations like `identity<bool>(true)` still count as a splice hole inside a quote body.
- Inside a generic caller, the internal return storage retains the caller's type parameters and instantiates alongside the caller. Empty-slot overwrites and moved-out payloads carry independent cleanup evidence, so generic forwarding neither demands proving arbitrary `T` droppable nor grants extra `Copy` capabilities.
- Omitted named `Type` defaults take their declared default (potentially referencing earlier type parameters) and are never overwritten by call-site inference; explicit named arguments override them and undergo full constraint checks.

#### Inherent `quote` Methods (Runtime `*self` and `self`)

Inherent `quote` methods may be declared inside a `struct`/`enum` or an inherent `impl` block. Because a `quote fn` expands into **runtime** code, runtime pointer receivers (`*self`) are valid here:

```flurry
struct Flag { value: bool }

impl Flag {
    quote fn flip(*self) { self.value.* = not self.value.*; }
    quote fn read(self, .answer: bool = self.value) -> bool { answer }
}

fn changed() -> bool {
    var flag = Flag { value: false };
    flag.flip();
    flag.read()
}
```

- The receiver evaluates once before any remaining arguments and binds via ordinary parameter rules.
- `*self` preserves a reference to the caller's place without copying the target object.
- Both container and method type parameters instantiate together, and named optional defaults may observe the bound receiver.
- Inherent `quote` method calls count toward the single-hole rule, obey runtime stage requirements, clean up unused resource arguments, transfer ownership of by-value returned receivers without extra copies, and emit no runtime method entry.

#### Variadic, Property, `lambda`, and `implicit` Parameters on `quote fn`

Variadic `quote fn` reuses standard whole-pack collection, positional tuple spreads, and extended property calls:

```flurry
quote fn pack(...items: T) -> T where T { return items; }

fn configured() -> bool {
    let (enabled, letter) = pack(...(true, 'a'));
    let config = pack { enabled: enabled, letter: letter };
    config.enabled and config.letter == 'a'
}
```

Arguments build the parameter frame in source order before body expansion (including empty-pack producers); defaults observe the bound full pack; returned tuples/records obey normal move and cleanup rules; property names remain distinct from named parameter supplies; and inherent method receivers evaluate before packs and properties while preserving an independent return boundary.

Ordinary runtime `lambda` parameters (supporting tactic placeholders and trailing `do`) and ordinary `implicit` parameters (explicitly supplied via `.name = value`) likewise expand cleanly:

```flurry
quote fn apply(
    value: T,
    implicit enabled: bool,
    lambda action: fn(T) -> T,
) -> T where T {
    if enabled { return action(value); }
    value
}

fn transformed() -> bool {
    apply(false, .enabled = true) do { not _0 }
}
```

Here `action` is an ordinary runtime closure parameter and `enabled` is an ordinary by-value `implicit` parameter—neither grants contextual CMTT binding correspondence. The closure constructs once at its original argument position (after any earlier property producers), keeping its own `return`, parameter identities, and affine resource obligations intact. Missing `implicit` supplies currently report that automatic supply is not yet implemented, and multiple `lambda` slots reject ambiguous trailing `do` targets. Parameter markers on trait interfaces are routed before implementation selection and remain unaffected by late generic expansion.

#### Trait `quote` Methods and Current `quote fn` Feature Boundary

Trait `quote` method declarations, default bodies, and `quote` implementations are type-checked and expanded, preserving the `quote` category in method contracts and S-expression dumps:

- An ordinary `fn` implementation cannot satisfy a trait `quote fn` method's deterministic expansion requirement.
- Adapting a `quote` implementation to satisfy an ordinary non-`quote` trait method (callable adapter) is not yet wired.
- Other bodyless `quote` declarations may enter HIR without generating executable functions.
- Combining `quote` with `comptime` on the same function is rejected.
- Contextual parameters, value generic clauses, and arm/template convergence on `quote fn` are not yet wired.

#### Staged `comptime` Parameters on `quote fn`

Explicit `comptime` parameters on a `quote fn` follow ordinary staged-call semantics:

```flurry
quote fn identity(comptime T: Type, value: T) -> T { value }

comptime fn opposite(value: bool) -> bool { not value }

quote fn choose(
    comptime flag: bool,
    value: bool,
    comptime .enabled: bool = opposite(flag),
) -> bool {
    if enabled { return value; }
    false
}

fn checked() -> bool {
    identity(bool, true) and choose(false, true)
}
```

- Comptime inputs complete and freeze first; `Type` inputs may govern subsequent parameter and return types.
- Comptime parameters occupy no runtime slots, while the `quote fn` itself remains in the runtime code category and its ordinary arguments still evaluate once in source order.
- A caller may forward its own unfinished `comptime` parameter into a `quote fn`: FCU/`BodyIr` retains the checked template and stage-explicit call until the caller instantiates, at which point the shared staged binder completes inputs, defaults, and dependent types, re-verifies substituted type propositions, and hygienically expands the body (trait methods select the implementation and rebind interface default parameters first). No `quote` runtime entry remains in IIR.
- Comptime inputs cannot read future runtime parameters or call runtime functions; supported data domains and freeze boundaries match ordinary staged inputs (no live pointers or arbitrary closure graphs). Recursive expansion remains budget-bounded with no runtime fallback, and effect rows remain intact across expansion.

---

### Quote Function Program Contracts (`requires`, `ensures`, and `'old`)

`quote fn` supports Flurry's checkable program predicates—`requires`, `ensures`, and entry-state parameter snapshots (`param'old`). These predicates belong strictly to the **program verification layer**, not to PTC (Pure Type Checking):

- At every call site, the caller must discharge the precondition (`requires`).
- Along every normal return path of the expanded body, the body must discharge the postcondition (`ensures`).
- Expanding a `quote fn` never downgrades a proof obligation into an implicit `assumes`, and never routes program-state predicates through PTC.

```flurry
quote fn flip(value: bool) -> result: bool
    where requires value, ensures result == not value'old {
    value = not value;
    return value;
}

fn checked_flip() -> bool { not flip(true) }
```

#### Step-by-Step Contract Execution and Expansion Semantics

1. **Argument evaluation and entry snapshots.** Ordinary arguments evaluate once in source order and bind to fresh parameter identities. Immediately after parameter binding—and before any body statement executes—entry snapshots (`'old`) are captured. Taking an `'old` snapshot requires the corresponding parameter type to possess `Copy`.
2. **Precondition verification.** The `requires` predicate executes after ordinary arguments are prepared and before entering the expanded body. If a precondition check fails, all already-prepared argument resources are cleaned up according to standard ownership rules, and body-local resources are never constructed.
3. **Postcondition placement on every normal return.** Both explicit `return expr;` statements and the final tail expression evaluate the returned value once, check `ensures` while the return value is complete and before leaving the logical application scope, and then transfer ownership of the result to the caller. Observing the result inside `ensures` never consumes an affine return value. Any `return` inside a nested closure targets only that closure and does not trigger the outer `quote fn` postcondition.
4. **Explicit `assumes` failure cleanup.** If an explicit `assumes` check fails inside the expanded body, all live resources unwind along ordinary cleanup rules.
5. **Trait interface and implementation contract preservation.** When a trait `quote` method is expanded, **both** the trait interface's contracts and the selected implementation's contracts are retained. Parameter references, result bindings, and `'old` snapshots are rebound by parameter identity so that renaming parameters or weakening preconditions in an implementation can never erase the trait interface's obligations. Uncalled templates also verify their declared postconditions, and staged templates with `comptime` parameters follow the identical contract-expansion path after comptime inputs bind.

#### Internal IR Contract Representation

| IR Form | Role in Expanded `quote fn` | Runtime Check Semantics | Static Verification Status |
|---|---|---|---|
| `(snapshot ...)` | Captures `'old` entry state after arg binding | Copies `Copy` parameter value at entry | Establishes entry-value equality for `'old` |
| `(require-predicate ...)` | Encodes caller precondition obligation | Checked before body entry; cleans up args on failure | Proof obligation at call site (never a free assumption) |
| `(ensure-predicate ...)` | Encodes callee postcondition obligation | Checked after result completion, before scope exit | Proof obligation on every normal return path |

Memory-specification predicates remain bounded by the expressive and provable subset currently supported by the program verifier.

#### Rejected Counter-Examples

```flurry
struct NonCopy { flag: bool }

-- REJECTED: taking `'old` on a parameter requires `Copy`.
quote fn bad_old(item: NonCopy) -> bool
    where ensures item'old.flag {
    item.flag
}

-- REJECTED: calling `flip` without satisfying `requires value`.
fn bad_flip_call() -> bool {
    flip(false)
}
```

---

### Effect-Qualified Quote Functions, Resource Cleanup, Inline Effect Elimination, and Trait Quote Dispatch

#### Effect Rows and Computation Boundaries in `quote fn`

Effect-qualified results expand cleanly across `quote fn`, including applications with staged `comptime` parameters and trait implementation dispatch:

```flurry
effect read() -> bool;

quote fn subject(value: bool) -> #read bool {
    read()#;
    return value;
}

fn resumed() -> bool {
    subject(true)# { read() => resume false, }
}
```

Key effect-expansion invariants:

1. **Caller vs. callee effect environments.** Argument preparation stays in the **caller's** effect environment, while the expanded `quote fn` body executes inside its own declared computation environment. The internal return join storage holds only the completed return value—neither the effect row nor effect occurrence positions enter ordinary return storage.
2. **Handler control boundaries.** In `resumed()`, `resume false` delivers `false` as the result of `read()#`, after which `subject` continues and returns `true`. A `return` inside a handler installed by the **caller** exits that caller; a `return` inside a handler installed **inside the `quote fn` body** completes only that `quote fn` application.
3. **Direct and direct-passing ordering.** Existing `direct` and `direct-passing` execution paths preserve handler installation, argument evaluation, and effect-request order. A `direct-passing` provider evaluates **before** the handled expression's arguments, repeated requests never re-install a provider, and affine slot request-count checks remain fully enforced (expansion never makes an affine handler slot duplicable). Missing matching effect environments and runtime effectful `quote fn` applications inside comptime remain rejected.
4. **Named result bindings in effect-qualified signatures.** In a signature such as `-> result: #poll bool`, the named binding `result` refers to the `bool` value delivered upon normal completion of the computation—not to the effect environment. Ordinary `fn`, `quote fn`, staged parameters, and trait methods share this rule uniformly. Scalar and aggregate facts about the returned value propagate to the caller, whereas facts about external mutable storage that the handler could modify must be invalidated. An early `return` from a handler must discharge the contract of the enclosing caller it exits and cannot borrow unfinished guarantees from the interrupted callee.

#### Cleanup Scheduling Across `direct` Effects, `resume`, Early `return`, and Contract Failures

`direct` effect execution with deterministic resource cleanup is wired end-to-end through `quote fn` expansion, including generic `quote fn` templates with `comptime` parameters:

```flurry
trait Retire { fn drop(*self); }

struct Ticket { flag: bool }
struct Producer {}
struct Sink {}

impl Retire for Ticket { fn drop(*self) {} }
impl Retire for Producer { fn drop(*self) {} }
impl Retire for Sink { fn drop(*self) {} }

effect deliver(value: T) -> bool where T;

quote fn produce(comptime enabled: bool, item: T) -> #deliver<T> bool where T {
    let producer = Producer {};
    if enabled { return deliver<T>(item)#; }
    false
}

fn entry() -> bool {
    produce(true, Ticket { flag: true })# {
        deliver<Ticket>(ticket) => do {
            let sink = Sink {};
            resume ticket.flag;
        },
    }
}
```

When `Retire` is bound as the `Drop` protocol, `produce` has no runtime entry point, and every execution path enforces exact ownership transfer and deterministic reverse-order cleanup:

| Execution Scenario | Payload Transfer (`Ticket`) | Exact Cleanup Order | Control Target / Notes |
|---|---|---|---|
| `enabled = true`, handler executes `resume ticket.flag;` | Moved into handler | `Sink` -> `Ticket` -> `Producer` | `produce` returns `true` to `entry` |
| `enabled = true`, handler executes `return ticket.flag;` | Moved into handler | `Sink` -> `Ticket` -> `Producer` | Returns directly from `entry` after unwinding expanded body |
| `enabled = false` | Never moved into handler | `Producer` -> `Ticket` (no `Sink` created) | `Ticket` was still evaluated once as an ordinary argument and cleaned up by caller scope |
| Precondition failure (`requires` false) | Prepared, never entered body | `Ticket` only (no `Producer`, no `Sink`) | Fails after argument evaluation, before body execution |
| Postcondition failure (`ensures` false) | Depends on actual path taken | Remaining live owners only (never double-drops transferred `Ticket`) | Verified via reference-interpreter fault-injection regressions |

Additional scoping and ownership invariants:

- The outer scope created by binding staged `comptime` parameters preserves a distinct cleanup boundary from the original template body even when both map to the same source span.
- Repeated calls and nested `quote fn` forwarding track payload transfer state independently per invocation—never leaking a "transferred" flag from one call to another.
- Fault-injection regression tests inject failing predicates directly into checked IR to verify both pre-transfer and post-transfer cleanup paths without relaxing any static contract proof requirements on source programs.

#### Post-Expansion `inline effect` Elimination

When `deliver` is declared as `inline effect`, the materialization phase runs an additional closed-direct-handler elimination pass **after** comptime parameter binding, `quote fn` expansion, and type substitution complete:

- In the example above, the materialized IR contains neither a handler installation nor an effect request, while preserving the exact `Sink` -> `Ticket` -> `Producer` cleanup order for both `resume` and early `return`.
- Staged `quote fn` bodies that were not yet available during early elaboration no longer miss inline-effect elimination permanently.
- The pass reuses the standard inliner's eligibility rules and fallback safety: if unexpanded effect calls, unsupported routing, or unsupported control structures remain, the entire handler installation is preserved intact rather than partially stripped.
- Newly synthesized return storage layouts and source provenance enter the instance graph before resource checking and cleanup planning run.

The exact same pipeline covers **trait `quote` methods**:

1. Select the trait implementation and substitute associated types;
2. Bind staged `comptime` parameters and hygienically expand the method body;
3. Eliminate closed `inline effect` handlers;
4. Enforce ownership and cleanup across handler locals, moved payloads, method locals, by-value receivers, and caller locals on both normal completion and contract failure—including inherited trait-interface postconditions (explicitly regression-tested by injecting interface postcondition failures to confirm result rejection and remaining cleanup).

#### Trait `quote` Method Dispatch and Late Generic Expansion

Trait `quote` methods expand as soon as implementation-selection evidence is available: concrete calls expand during elaboration, while calls inside generic functions retain the interface call until IIR instantiation supplies concrete type arguments and selects the implementation body:

```flurry
trait Read { quote fn read(self) -> bool; }

struct Flag { value: bool }

impl Read for Flag {
    quote fn read(self) -> bool { return self.value; }
}

fn read(value: T) -> bool where T :- Read { value.as(Read).read() }

fn run() -> bool { read(Flag { value: true }) }
```

- The ordinary wrapper function `read` may remain a normal runtime call, whereas the trait `quote` method `.read()` **must** expand deterministically.
- Default trait bodies, generic `impl` blocks, method-level `Type` parameters, and reference receivers all share this selection path.
- Interface default parameter expressions remain scoped to the trait interface's parameter frame and map positionally to the selected implementation's fresh bindings during expansion, unaffected if the implementation renames parameters.
- Recursive expansion remains bounded by depth and work budgets; implementation selection failure or missing templates cause immediate rejection with no runtime dynamic-dispatch fallback.
- Late-generated return storage layouts and origins enter the active instance graph, and whenever destructor dependencies grow the instance graph, affected cleanup plans are recomputed.

---

### Generator Program Contracts (`requires`, `ensures`, Structural Destructuring, and `match` Predicates)

Code-generating `comptime fn` functions support program-level `requires` and `ensures` contracts over bound compile-time data inputs, including default parameters and `'old` entry snapshots.

#### Preconditions (`requires`) on Generators

```flurry
pure comptime fn build(allowed: bool, .flag: bool = allowed) -> <|- bool>
    where requires allowed and flag {
    '(flag)
}

fn run() -> bool { ~<build(true)> }
```

- Definition-site checking verifies that every predicate has type `bool`, is effect-free, and stays within the comptime stage—even for uncalled generators.
- At invocation time, `requires` runs **after** explicit arguments and default expressions complete and **before** the generator body executes. Failing `requires` (e.g., `build(false)` or `build(true, .flag = false)`) aborts generation immediately without executing the body and without routing the predicate into PTC.
- Predicates can never inspect quoted runtime context bindings.

#### Postconditions (`ensures`) and Entry Snapshots (`'old`) on Generators

```flurry
pure comptime fn checked(allowed: bool) -> <|- bool>
    where ensures allowed and allowed == allowed'old {
    return '(allowed);
}
```

- Both tail expressions and early `return` paths verify `ensures` after code construction finishes; failure rejects the invocation without delivering code to the caller.
- Uncalled definitions validate `ensures` without running the generator body, and a non-terminating invocation never prematurely checks postconditions.
- Snapshots apply only to frozen, immutable data parameters (and comptime `self` entry values, detailed in the Compiler Implementation Guide below)—never to quoted runtime contexts. Program-specification observations over the returned quoted code value itself are not yet wired.

#### Structured Inputs (`struct` and `enum`) in Generator Contracts

Contracts work identically over completed structs and enums, including field access and enum `'tag_name` observations:

```flurry
struct Input { flag: bool }

pure comptime fn checked_input(
    input: Input,
    .copy: Input = input,
) -> <|- bool>
    where requires input.flag,
          ensures copy.flag and copy'old.flag {
    '(true)
}
```

Supplying `.copy = Input { flag: false }` fails `ensures`, while omitting `.copy` preserves `input`'s completed field values. Enum `'tag_name` observations preserve nominal identity. Contracts are type-checked against the input's abstract type and then evaluated against the completed data—constant expansion into struct constructor nodes neither alters predicate validity nor re-runs argument producers.

#### Variadic Structural Destructuring and `and ... is ...` Computations in Contracts

After a variadic parameter finishes collection, generator contracts may inspect the entire collected pack through pure structural destructuring:

```flurry
pure comptime fn all_ready(...items: Tuple<bool, bool>) -> <|- bool>
    where requires do { let (first, second) = items; first and second } {
    '(true)
}

fn run() -> bool { ~<all_ready(...(true, true))> }
```

- Positional elements, tuple spreads, and named `.items = (true, true)` full-packet supplies all route through this same post-collection check; contracts never run before collection finishes.
- Tuples, structs, and anonymous records support structural destructuring.
- Proven-irrefutable `let` patterns in predicates also support effect-free `and ... is ...` computations such as `let flag and (not flag) is inverted = input;` or `let flag and (not flag, true) is (inverted, enabled) = input;`.
- The computation expression follows the same program-predicate checker as `match` patterns, and its bindings remap automatically during trait contract inheritance and `quote` method expansion.
- Exhaustiveness checks subsequent patterns against the computation's **result type** without executing the computation to prove exhaustiveness; the subsequent pattern must cover the entire result domain rather than relying on one concrete input matching.
- Standalone `let` guards and refutable `let-else` inside contract predicates remain unsupported, and destructuring cannot smuggle unsupported calls or control transfers.

#### Exhaustive `match`, `or`-Patterns, and Guards in Program Contracts

When preconditions depend on enum variants or conditional payloads, contracts may use exhaustive `match` expressions:

```flurry
enum State { ready(bool), closed }

pure comptime fn checked_state(input: State) -> <|- bool>
    where requires (input match {
        .ready(flag) if flag => true,
        .ready(_) => false,
        .closed => false,
    }) {
    '(true)
}
```

- Patterns may match literals, enum payloads, and record fields and introduce local bindings; guards and arm bodies each undergo program-predicate validation. Both `State.ready(false)` and `State.closed` fail `requires`.
- The same `match` predicate support works in ordinary functions and trait method contracts without entering PTC.
- Binding-consistent `or`-patterns (such as `.left(flag) or .right(flag)`) map every alternative's internal binding to a single unified exit binding read by subsequent guards and arm bodies; copying contracts into trait implementations or `quote` methods substitutes both alternative and exit bindings together.
- `and ... is ...` computations inside `match` patterns (such as `flag and (not flag) is inverted`) match their computed result against the subsequent pattern, exposing bindings to the arm only on success and falling through to the next candidate on failure—still rejecting unsupported calls, writes, or control transfers.
- Predicate classification inspects value dependencies deep inside patterns: even when the `match` subject is a constant, reading a function parameter inside a pattern guard or `and ... is ...` computation keeps the predicate in the program-verification layer rather than misclassifying it as a PTC proposition.
- Type patterns inside contract predicates are not yet wired.

#### Contract Layer Boundary Summary

| Predicate Construct | Program Verification Layer | Routed to PTC? | Notes |
|---|---|---|---|
| `requires` / `ensures` over comptime data or `quote fn` params | Yes | Never | Checked at definition site; enforced at call/return |
| `'old` entry snapshots | Yes | Never | Requires `Copy` on snapshotted parameter |
| Structural `let` / `match` / `or`-pattern / `and ... is ...` | Yes | Never | Exhaustive, effect-free; remapped across trait/quote expansion |
| Type equality (`T == U`) & trait bounds (`T :- Trait`) | N/A | Yes (PTC) | Normal-form heads never expanded |
| Quoted runtime context bindings inside generator predicates | Rejected | Rejected | Stage violation even in uncalled generators |
| Program observations over returned `< Ψ \|- T >` code value | Not yet wired | Never | Reserved for future specification layers |

---

### Explicit Unimplemented Boundaries (Not Yet Part of Complete CMTT)

The current `luna` implementation does **not** yet cover the full CMTT language specification. Code values currently reside in elaboration's code environment, and the following capabilities are explicitly **not yet wired** and must not be claimed as available:

| Capability | Current Status in `luna` | Authoritative Reference |
|---|---|---|
| Full value-clause reverse inference | Not wired (forward/signature inference only) | This chapter |
| Heterogeneous code containers & `Any`/`any` code evidence | Not wired | [Any and Code Evidence](any-and-code-evidence.md) |
| Rank-1 context polymorphism | Not wired | [Quotation and Stages](quotation-and-stages.md) |
| Runtime-identity-dependent type substitution in CMTT | Not wired | [Contexts and Substitution](contexts-and-substitution.md) |
| Full parameter & control-flow protocol for pattern generators | Partial (local pattern code, explicit interfaces, aliases, default/explicit success-output connection, and basic positional data-param pattern generators wired) | [Patterns and Quoted Arms](patterns-and-arms.md) |
| Quoted `arm` and template convergence | Not wired | [Patterns and Quoted Arms](patterns-and-arms.md), [Quote Functions and Templates](quote-functions-and-templates.md) |
| Automatic ambient `implicit` / `implicit quote` supply | Not wired (explicit `.name = value` only) | This chapter |
| Callable adapter for `quote` impl satisfying ordinary trait `fn` | Not wired | [Quote Functions and Templates](quote-functions-and-templates.md) |
| Program contracts observing returned code values | Not wired | This chapter |
| Cyclic closure capture graphs & external live pointers in `const` | Not wired | This chapter |
| Protocol-driven ordinary `for` loops in generators | Not wired (`while` and `inline for` wired) | [Constructing Finite Programs](program-construction.md) |

**Status of local `const` bindings:** Ordinary local `const` currently supports freezable data, `Type`, and irrefutable aggregate destructuring; data `const` patterns and guards can select at compile time and branch into a runtime diverging `else`; local `const` also preserves function declaration identities and owned closure environment snapshots with intra-graph node sharing. By contrast, quoted-code `const` bindings still require unconditional bindings, and external live pointers and cyclic closure graphs remain unsupported.

All sections below specify the **complete authoritative language contract** for Flurry's CMTT system. The specification is never reduced to match the current implementation subset.

---

## Introduction

Staging and code generation require more than storing a fragment of syntax: the compiler must know **which runtime bindings** a generated fragment depends on, **which runtime bindings** it introduces upon matching, and **what result type, safety tier, error row, and effect row** it delivers once spliced into a program.

Flurry's Contextual Modal Type Theory (CMTT) records this contract directly inside the type of every quoted code value. Because the runtime context is part of the type interface, compile-time generators can compose, transform, and pass around code fragments long before concrete runtime inputs exist, while guaranteeing hygiene, scope safety, and full type soundness at definition time rather than deferring errors to macro-expansion sites:

- **Expression code (`< Ψ |- T >`)** consumes a runtime context `Ψ` and produces a runtime expression of type `T`.
- **Pattern code (`< T -| Ψ >`)** matches a runtime subject of type `T` and, when matching succeeds, exports a runtime context `Ψ` of newly bound variables.
- **Arm code** bundles an ambient runtime context, a pattern, its success-output bindings, and a body expression that consumes those bindings into a single composable rule.

---

## Syntax

```text
contextual_expr_type -> unsafe? < runtime_binding* |- expr >
contextual_pattern_type -> < expr -| runtime_binding* >
quote_expr -> '(expr) | '[ substitution* ] (expr)
quote_pattern -> '<pattern> | '[ substitution* ] <pattern>
splice_expr -> ~<expr> | ~[ substitution* ] <expr>
splice_pattern -> ~<expr> | ~[ substitution* ] <expr>
substitution -> id = id
runtime_binding -> id : expr
```

### Syntactic Rules and Production Breakdown

1. **Comma-separated lists.** Multiple entries in `runtime_binding*` and `substitution*` are separated by commas (for example, `< x: i32, y: bool |- i32 >` and `~[x = lhs, y = flag]<code>`). An empty context is written with nothing to the left of `|-` (`< |- u32 >`) or nothing to the right of `-|` (`< bool -| >`).
2. **Optional `unsafe` safety qualifier on expression code.** Prefixing a contextual expression type with `unsafe` (`unsafe < Ψ |- R >`) records that the quoted expression performs `unsafe` runtime operations and may only be spliced into an `unsafe` runtime context (or inside another `unsafe < ... >` quotation). Safe expression code `< Ψ |- R >` may be spliced into either safe or `unsafe` contexts.
3. **Quotation forms (`quote_expr` and `quote_pattern`).**
   - `'(expr)` quotes a runtime expression with implicit capture or contextual-interface inference; `'[x = a, y = b](expr)` explicitly exposes virtual port names (`x`, `y`) mapped from lexical bindings (`a`, `b`) at quotation construction time.
   - `'<pattern>` quotes a runtime pattern; `'[p = out]<pattern>` explicitly connects pattern-exported bindings to interface port names.
   - CMTT quotations **always** use `'(...)` or `'<...>` (optionally with `[...]`). Block keywords such as `quote { ... }` are not Flurry quotation syntax; the `quote` keyword is reserved for `quote fn` templates and runtime-dependent `quote` parameter clauses.
4. **Splice forms (`splice_expr` and `splice_pattern`).**
   - `~<expr>` splices a code value using default name correspondence; `~[x = local]<expr>` supplies explicit simultaneous substitutions binding each port in the code's interface to a runtime binding visible at the splice site.
   - **Critical syntactic rule for `splice_pattern`:** Even when `~<expr>` or `~[...]<expr>` appears in a **pattern position**, its operand `expr` inside `<...>` is always a **comptime expression** that evaluates to a pattern-code value (`< T -| Ψ >`)—never a raw source-level pattern.
5. **Simultaneous substitution entries (`id = id`).** Each substitution entry binds a port identifier to a runtime binding identifier. All entries in `[ ... ]` take effect simultaneously rather than sequentially, preventing accidental cross-capture when swapping names (e.g., `~[x = y, y = x]<code>`).

### Syntax Reference Table

| Form | Syntax | Stage of Operand | Meaning |
|---|---|---|---|
| Closed expression code type | `< \|- T >` | Type position (comptime) | Expression code needing no open runtime ports, yielding `T` |
| Open expression code type | `< x: A, y: B \|- T >` | Type position (comptime) | Expression code requiring runtime ports `x: A` and `y: B`, yielding `T` |
| Unsafe expression code type | `unsafe < Ψ \|- T >` | Type position (comptime) | Expression code requiring an `unsafe` splice site |
| Pattern code type | `< T -\| x: A, y: B >` | Type position (comptime) | Pattern code matching `T` and exporting `x: A, y: B` on success |
| Expression quotation | `'(expr)` / `'[s*](expr)` | Quoted runtime expression | Constructs expression code without executing `expr` |
| Pattern quotation | `'<pat>` / `'[s*]<pat>` | Quoted runtime pattern | Constructs pattern code without matching `pat` |
| Expression splice | `~<e>` / `~[s*]<e>` | Comptime expr yielding expr code | Inserts expression code at runtime expression site |
| Pattern splice | `~<e>` / `~[s*]<e>` | Comptime expr yielding pattern code | Inserts pattern code at runtime pattern site |

---

## Formal Definition

### Two Stages, Three Code Categories

Flurry's CMTT separates program execution cleanly into two stages:

1. **Compile time (`comptime`):** All quoted code values live exclusively at compile time. Generators acquire, store, transform, and combine code values without ever reading the runtime contents of future objects. Referencing a runtime binding inside a quotation records a **lexical binding relationship**, never a runtime value load.
2. **Runtime:** Only the final spliced program executes at runtime. Once splicing completes, code values cease to exist as first-class objects, and the spliced AST/IR undergoes Flurry's complete static and runtime discipline—type checking, affine move checking (`Once`), deterministic cleanup (`Drop`), effect handling, error rows, and program verification.

#### The Three Code Categories

| Category | Interface Direction | Splice Position | Role in Program Composition |
|---|---|---|---|
| `expr` | Given runtime context `Ψ`, produces result `T` (`< Ψ \|- T >`) | Expression position | Computes runtime values, branches, loops, and effectful computations |
| `pattern` | Matches subject `T`; on success produces runtime context `Ψ` (`< T -\| Ψ >`) | Pattern position | Deconstructs runtime values and exports typed bindings to subsequent code |
| `arm` | Couples outer context, pattern, success bindings, and body expression | Function-level branch or match rule | Combines matching and body execution as one hygienically sealed unit |

#### Runtime-Only, Dependency-Ordered Contexts (`Ψ`)

A contextual interface `Ψ` contains **exclusively runtime bindings**. It may list zero, one, or multiple bindings, and those bindings preserve **dependency order** from left to right (allowing a later binding's type to depend on an earlier runtime binding's identity where runtime-dependent types apply).

Compile-time entities—including `Type` values, other quoted code values, and generator metadata—reside in the enclosing **comptime environment**, never inside `Ψ`. Keeping `Ψ` strictly runtime-only guarantees that splicing never leaks compile-time-only artifacts into runtime frames and that context substitution operates purely on runtime binding identities.

#### Rank-1 Context Polymorphism

Context polymorphism in Flurry is strictly **rank-1**:

- A generator function or template may quantify over a context variable at its outermost generic level, and every call site instantiates that context variable to a concrete runtime context.
- A first-class monomorphic code parameter **cannot** hold an uninstantiated universally quantified context-polymorphic scheme (i.e., higher-rank context polymorphism is excluded by design).

**Engineering rationale:** Rank-1 context polymorphism makes context inference, substitution verification, and monomorphic splicing decidable and predictable during elaboration, without requiring higher-rank unification over modal contexts or opaque runtime closures over contexts.

#### The Single-Hole Rule

Every individual quotation (`'(...)`, `'<...>`) and every `quote fn` body may contain **at most one code-insertion point (hole)**:

- Both an explicit splice (`~<...>` / `~[...]<...>`) and a `quote fn` application in runtime position count as one hole.
- An ordinary runtime `fn` body is **not** a quotation; it may contain any number of splices and `quote fn` applications.
- The single-hole limit is checked independently per quote body.

**Why single-hole does not restrict program expressiveness:**

A generator is never limited in how many statements, states, branches, or expressions it can assemble. Instead of splicing two independent sub-codes into the same syntactic quote literal in parallel, a generator sequences them cleanly by composing single-hole quotations step by step (for example, threading a state accumulator or binding intermediate results inside a loop). Keeping each quote single-holed ensures linear, predictable hygiene and substitution tracking while letting generators construct arbitrarily large finite programs, state machines, and decision trees.

#### Rejected Counter-Examples for Formal Rules

```flurry
-- REJECTED: two splice holes inside the same quotation body.
pure comptime fn bad_two_holes(
    a: <|- bool>,
    b: <|- bool>,
) -> <|- bool> {
    '(~<a> and ~<b>)
}

-- REJECTED: mixing an explicit splice and a `quote fn` application in one quote.
quote fn flip_rt(x: bool) -> bool { not x }

pure comptime fn bad_mixed_hole(a: <|- bool>) -> <|- bool> {
    '(flip_rt(~<a>))
}

-- REJECTED: `Type` value cannot appear inside runtime context `Ψ`.
pure comptime fn bad_comptime_in_psi(code: < T: Type |- bool >) -> <|- bool> {
    '(true)
}
```

---

### Reading Roadmap

The full CMTT specification is organized across six focused companion documents. Each document owns a specific pillar of the contextual code-generation system:

| Document | Core Specification Scope |
|---|---|
| [Quotation and Stages](quotation-and-stages.md) | Closed vs. open code, strict two-stage separation, rank-1 context polymorphism, safety propagation, closed control boundaries, and the single-hole rule |
| [Contexts and Substitution](contexts-and-substitution.md) | Default name correspondence, explicit port exposure and splice-time renaming, dependent context ordering, hygiene, and fresh internal bindings |
| [Patterns and Quoted Arms](patterns-and-arms.md) | Pattern code `< T -\| Ψ >`, success-output contexts, bidirectional pattern checking, and arm composition coupling patterns with bodies |
| [Any and Code Evidence](any-and-code-evidence.md) | Existential/wildcard code descriptions (`Any`/`any`), witnessing concrete runtime interfaces, and safe evidence-backed splicing |
| [Quote Functions and Templates](quote-functions-and-templates.md) | Parameterized `quote fn` templates, single argument evaluation, logical return boundaries (`DR-0019`), trait templates, and template bodies |
| [Constructing Finite Programs](program-construction.md) | Multi-step loop generation, state dispatch tables, finite-program construction patterns, and an end-to-end regular-expression automaton example |

---

## Common Examples

### 1. Closed Expression Code (`< |- T >`)

Closed expression code requires no runtime context bindings. The generator runs entirely at compile time and returns a code value that splices directly into a runtime function:

```flurry
pure comptime fn answer_code() -> < |- u32 > {
    '(42u32)
}

fn answer() -> u32 {
    ~<answer_code()>
}

test {
    println("{}", answer());
}
```

Step-by-step execution:

1. During elaboration of `answer()`, `answer_code()` runs in the comptime stage and produces the closed expression code `'(42u32)` with interface `< |- u32 >`.
2. `~<answer_code()>` splices the expression `42u32` directly into `answer()`'s runtime body.
3. No code object exists at runtime; `answer()` compiles to the exact same runtime code as `fn answer() -> u32 { 42u32 }`.

### 2. Open Expression Code with Explicit Splice Substitution (`< x: i32 |- i32 >`)

Open expression code declares the runtime inputs it expects in `Ψ` and receives concrete runtime bindings at the splice site via `~[port = binding]<code>`:

```flurry
fn increment(value: i32) -> i32 {
    const code: < x: i32 |- i32 > = '(x + 1i32);
    ~[x = value]<code>
}

test {
    println("{}", increment(41i32));
}
```

Here `x` is a virtual port in `code`'s interface `< x: i32 |- i32 >`, and `value` is the concrete runtime parameter supplied at `~[x = value]<code>`. Calling `increment(41i32)` produces `42i32`.

### 3. Composing Open Code Through a Parameterized Generator

Generators transform open code without inspecting or evaluating the runtime binding it will eventually receive:

```flurry
pure comptime fn add_steps(
    base: < x: i32 |- i32 >,
    steps: u8,
) -> < x: i32 |- i32 > {
    var acc = base;
    var remaining = steps;
    while remaining > 0 {
        const prev = acc;
        acc = '(~<prev> + 1i32);
        remaining -= 1;
    }
    acc
}

fn plus_three(value: i32) -> i32 {
    const start: < x: i32 |- i32 > = '(x);
    const expanded = add_steps(start, 3);
    ~[x = value]<expanded>
}
```

Notice how each iteration of the `while` loop constructs a single-hole quotation `'(~<prev> + 1i32)`, respecting the single-hole rule while unrolling an arbitrary compile-time number of additions. The port `x` propagates automatically through default correspondence until `plus_three` binds it to `value`.

### 4. Hygienic Capture vs. Lexical Shadowing

```flurry
fn hygienic_capture(flag: bool) -> bool {
    const captured = '(flag);
    let flag = false;
    ~<captured>
}
```

Calling `hygienic_capture(true)` returns `true`: the quotation `'(flag)` captured the binding identity of the parameter `flag`, so the later shadowing declaration `let flag = false;` has zero effect on `~<captured>`.

### 5. Common Rejected Counter-Examples

```flurry
-- REJECTED: open port `x` is missing a substitution and no `x` is in scope.
fn bad_missing_port(value: i32) -> i32 {
    const code: < x: i32 |- i32 > = '(x + 1i32);
    ~<code>
}

-- REJECTED: runtime value `value` cannot be passed as a comptime data argument.
pure comptime fn lift_num(n: i32) -> <|- i32> { '(n) }

fn bad_stage_cross(value: i32) -> i32 {
    const code = lift_num(value);
    ~<code>
}

-- REJECTED: unclosed `return` inside ordinary `'(...)` violates closed control boundary (DR-0019).
fn bad_unclosed_return() -> bool {
    const code: <|- bool> = '(return true);
    ~<code>
}
```

---

### Current Implementation Scope of Generator Methods

Beyond standalone `comptime fn` generators, `luna` supports generator methods declared in traits, inherent `impl` blocks, and generic containers, together with value-reference `self` receivers, method- and trait-level value clauses, contextual data-consumer methods, and definition-site contract compatibility verification.

#### 1. Trait Generator Methods, Default Bodies, and Supertrait Views

A trait may combine ordinary runtime methods with `comptime fn` generator methods (either with default bodies or bodyless semicolon declarations):

```flurry
trait CodeBuilder {
    comptime fn build(code: <x: bool |- bool>) -> <x: bool |- bool> {
        code
    }
    fn ready(self) -> bool;
}

struct Builder {}

impl CodeBuilder for Builder {
    fn ready(self) -> bool { true }
}

fn builder_ready() -> bool {
    Builder {}.as(CodeBuilder).ready()
}

fn builder_flag(value: bool) -> bool {
    const original: <x: bool |- bool> = '(x);
    const code = Builder.as(CodeBuilder).build(original);
    ~[x = value]<code>
}
```

Normative dispatch and compatibility rules for trait generator methods:

1. **Ordinary methods stay unaffected.** `ready` continues to dispatch through the ordinary trait-method path, while `Builder.as(CodeBuilder).build(original)` dispatches statically at compile time without creating any runtime code-object dispatch.
2. **Semicolon declarations and interface compatibility.** When a trait declares a generator method with `;` and no default body, every `impl` must provide a compatible implementation. Compatibility checks parameter category (data vs. code), contextual interfaces (ports, fixed dependencies, default connections), and result types. Default parameters and default bodies are always checked at definition time, even when never called.
3. **Public interface framing and renaming.** Static trait calls use the **trait declaration's** parameter names, default expressions, and public contracts. Prepared arguments then map to the selected implementation's parameter frame. An implementation may freely rename its internal parameters and code ports; its returned code maps back onto the public interface while preserving valid default context connections. Every input producer expression executes exactly once.
4. **Supertrait eligibility.** Looking up a generator member from a parent trait still requires the caller's requested subtrait view to hold—implementing only the parent trait never grants call eligibility through a subtrait view.
5. **Generic generators and default bodies.** Generic generators and trait default bodies type-check member calls against declared trait constraints and resolve the concrete implementation at actual invocation time.
6. **Current scope note.** Non-`self` pointer/reference receivers and program contracts observing returned code values retain explicit implementation limits that do not narrow the full CMTT contract.

#### 2. Inherent Static Generator Methods and Generic Containers

Inherent static generator methods can be called directly on concrete or generic types, whether declared inside the type definition or in a standalone `impl` block. Method-level `Type` parameters may be supplied explicitly or inferred:

```flurry
struct CodeBuilder {}

impl CodeBuilder {
    comptime fn forward(code: <input: T |- T>) -> <result: T |- T>
        where T {
        code
    }
}

fn forward_flag(value: bool) -> bool {
    const original: <x: bool |- bool> = '(x);
    const code = CodeBuilder.forward(original);
    ~[result = value]<code>
}
```

Container-level `Type` parameters substitute directly into code contexts, data parameters, method bodies, and method-level default `Type` clauses:

```flurry
struct TypedBuilder where T {}

impl TypedBuilder<T> where T {
    comptime fn build(code: <|- U>) -> <|- U>
        where .U: Type = T {
        code
    }
}

fn generated_flag() -> bool {
    const code = TypedBuilder<bool>.build('(true));
    ~<code>
}
```

Execution and scoping guarantees:

- Inherent dispatch selects the applicable inherent `impl`, validates visibility, and then enters the shared generator call pipeline (type inference, optional defaults, tuple spreads, and extended property calls).
- An unannotated local `const` automatically recognizes the resulting expression-code type.
- Data arguments must still evaluate at comptime (runtime values are rejected), and generator members cannot be reified as ordinary runtime function values.
- In `TypedBuilder<bool>.build('(true))`, `T = bool` comes from the selected container instantiation while `U` belongs to the method clause and defaults to `T`. Distinct container instantiations maintain isolated environments, and recursive calls never overwrite outer type bindings.
- Trait and `impl` parent value parameters can likewise be captured into generator environments.

#### 3. Comptime `self` Value-Reference Receivers

Generator methods can accept a comptime receiver object via `self` value-reference semantics. The receiver must belong to the supported comptime data domain; runtime objects cannot sneak into code generation via method-call syntax:

```flurry
struct FlagBuilder { flag: bool }

impl FlagBuilder {
    comptime fn build(self) -> <|- bool> {
        let flag = self.flag;
        '(flag)
    }
}

fn generated_value() -> bool {
    const code = FlagBuilder { flag: true }.build();
    ~<code>
}
```

Normative receiver rules for comptime generator methods:

1. **Single source-order receiver evaluation.** The receiver expression evaluates exactly once before any remaining explicit arguments.
2. **Inherent and trait dispatch parity.** Trait generator methods may declare `self` and dispatch via `builder.as(Build).build()`; trait default bodies forwarding `self` undergo the exact same interface checks.
3. **Value-reference semantics without pointers.** Comptime generator methods read and write `self` and its fields directly without `*self` or `self.*`, reflecting mutations synchronously into the caller's slot. Declaring a `*self` pointer receiver on a `comptime fn` generator method is always rejected.
4. **Protocol consistency.** Tuple spreads, extended property calls, and code-argument context connections all continue to follow standard generator rules.

#### 4. Method Value Clauses and Trait Value Parameters

Both generator methods and enclosing traits can declare compile-time value clauses. Trait calls always evaluate defaults from the **public trait declaration**, not from an implementation's private default override:

```flurry
trait EnabledBuilder {
    comptime fn build() -> <|- bool> where .enabled: bool = true;
}

struct SwitchBuilder {}

impl EnabledBuilder for SwitchBuilder {
    comptime fn build() -> <|- bool> where .flag: bool = false {
        '(flag)
    }
}

fn default_enabled() -> bool {
    ~<SwitchBuilder.as(EnabledBuilder).build()>
}
```

`default_enabled()` returns `true` because calling through `EnabledBuilder` binds the trait's `.enabled = true` default before mapping that value into `SwitchBuilder`'s `.flag` parameter. Additional rules:

- Method value domains may depend on preceding `Type` clauses (e.g., `where T, value: T`); an implementation must match the exact domain even if it ignores the value, and cannot substitute a `Type` parameter for a `bool` value parameter.
- Boolean preconditions referencing value clauses belong to the program-specification layer and are never routed to PTC; comparing value-indexed normal-form types remains a type proposition without expanding normal-form heads.

Trait-level value parameters participate directly in code generation and can serve as sources for method default clauses:

```flurry
trait ConfiguredBuilder where enabled: bool {
    comptime fn build() -> <|- bool> where .flag: bool = enabled {
        '(flag)
    }
}

struct ConfiguredSwitch {}

impl ConfiguredBuilder<true> for ConfiguredSwitch {}
impl ConfiguredBuilder<false> for ConfiguredSwitch {}

fn configured_flag() -> bool {
    ~<ConfiguredSwitch.as(ConfiguredBuilder<true>).build()>
}
```

Each trait instantiation (`ConfiguredBuilder<true>` vs. `ConfiguredBuilder<false>`) preserves its own isolated value binding; nested calls into another instantiation never clobber the outer binding. Supertrait inheritance retains parent value parameters. Default expressions are checked at definition time in the complete environment containing parent bindings, so supplying explicit arguments at a call site can never mask an invalid default.

#### 5. Precondition Non-Strengthening and Verifier-Backed Contract Compatibility

A generator method implementation can **never** strengthen the program precondition declared by its trait interface. This compatibility check runs at **definition time**, even when the method is never called:

```flurry
trait SizedBuilder {
    comptime fn build(count: u8) -> <|- bool>
        where requires count > 10;
}

struct SmallBuilder {}

impl SizedBuilder for SmallBuilder {
    comptime fn build(n: u8) -> <|- bool>
        where requires n > 0 {
        '(true)
    }
}
```

Here `count > 10` logically implies `n > 0` (after mapping `count` to `n` by parameter identity), so `SmallBuilder` is accepted; requiring `n > 20` would be rejected.

Step-by-step contract compatibility rules:

1. **Identity alignment and parent substitution.** Parent trait value arguments substitute first; ordinary data parameters and method value clauses align by parameter identity (allowing arbitrary renaming such as `count` -> `n`).
2. **Omitting an impl precondition.** If an implementation omits `requires`, trait calls still verify the public trait precondition.
3. **Well-definedness obligations.** Compatibility proofs also verify that the implementation's precondition itself is well-defined under the trait precondition (for example, proving a denominator is non-zero before division).
4. **Stage and PTC isolation.** Proofs inspect only comptime data; a code parameter's runtime context is never treated as an available program fact, and program contracts never enter PTC.
5. **Budget-bounded program verifier with conservative `Unknown` rejection.** If a predicate uses an unsupported construct, lacks required bounds, or exhausts verification budget, the verifier returns `Unknown` and **rejects** the compatibility proof while reporting the reason—`Unknown` is never treated as satisfied.
6. **Public postconditions and `'old`.** After the selected implementation returns, public trait postconditions check against the exit parameter state of that call, with `'old` referring to an independent entry snapshot captured at the public call boundary. Ordinary by-value parameter mutations inside an implementation do not write back to the caller's object, whereas comptime `self` value references preserve their writeback semantics. Expression generators, pattern generators, and contextual data consumers all share this dispatch boundary. Code-result binding contracts remain unimplemented.

#### 6. Contextual Data-Consumer Methods

Methods that accept quoted code parameters and return ordinary comptime data (rather than returning code) share the same `self` value-reference semantics and dispatch framing:

```flurry
struct Inspector { seen: bool }

impl Inspector {
    comptime fn inspect(self, code: <|- bool>) -> bool {
        self.seen = true;
        true
    }
}

comptime fn build_checked() -> <|- bool> {
    let reader = Inspector { seen: false };
    const accepted = reader.inspect('(true));
    let updated = reader.seen;
    '(accepted and updated)
}
```

- Inherent calls, explicit trait views, trait default forwarding, and explicit type calls (such as `Inspector.inspect(reader, '(true))`) all evaluate the receiver once first, followed by ordinary, named, or spread arguments in source order.
- Because the method accepts a contextual code parameter, it remains a **contextual method** and cannot have its code-parameter interface erased to store it as an ordinary function value.

#### 7. Arbitrary-Precision Integer Reasoning, Value Versioning, and Cubic Polynomial Provenance

Within the comptime program verifier backing generator contract proofs, Flurry tracks both one-sided inequalities and exact low-degree polynomial relations over arbitrary-precision `Integer` values:

| Verifier Mechanism | Normative Behavior | Soundness Guardrail |
|---|---|---|
| **One-sided inequalities** | `n > 10` implies `n > 0` without needing a finite upper bound | Bound strictly to the specific SSA/value version of `n` |
| **Interval synthesis** | Combining finite lower and upper bounds on the same value builds an interval for subsequent polynomial bounds | Never fabricates intervals from equalities alone |
| **Propagation across copies & destructuring** | Flows through local copies, arguments, return values, and tuple destructuring | Copy creates a fresh identity; mutating the original never invalidates the copy; mutating a local via `self` value-ref invalidates stale facts |
| **Branch joins** | Retains only inequalities/facts holding on **all** merged paths | Never retains single-branch assumptions after join |
| **Exact polynomial provenance (degree <= 3)** | Preserves exact expressions like `n + 1`, `n * n`, `x * y * z + x` across locals, returns, and tuple fields | Bound to the input version at computation time; mutating `n` prevents treating old result as `f(current n)` (use `n'old` for entry value) |
| **Common-term cancellation** | Proves `n + 1 > n` and `n * n + 1 > n * n` without finite bounds on `n` | Checks input version identity **before** cancelling terms so stale variables cannot cancel away |
| **Unsatisfiable path detection** | Conditions such as `n < n` mark that assumption branch unreachable | Never promises arbitrary unbounded polynomial solving; never skips overflow or div-by-zero checks |

`Integer` remains a comptime-only type: integer comparisons must finish in comptime before delivering runtime-compatible values such as `bool` into quoted expressions.

#### 8. Associated Scalar Observations in Generator Method Contracts

Generator method contracts can observe associated scalar constants through trait views, with trait instantiation arguments forming part of the observation identity:

```flurry
trait Flags where enabled: bool { assoc flag: bool = enabled; }

struct Holder where enabled: bool {}

trait Builder where enabled: bool {
    comptime fn build(code: <x: bool |- bool>) -> <x: bool |- bool>
        where requires Holder<enabled>.as(Flags<enabled>).flag,
              ensures Holder<enabled>.as(Flags<enabled>).flag {
        code
    }
}

impl Builder<enabled> for Holder<enabled> where enabled: bool {}
impl Flags<enabled> for Holder<enabled> where enabled: bool {}

fn invert(value: bool) -> bool {
    const original: <source: bool |- bool> = '(not source);
    const code = Holder<true>.as(Builder<true>).build(original);
    ~[x = value]<code>
}
```

- `Holder<true>.as(Builder<true>).build(original)` checks `Flags<true>.flag` (`true`) at generation time and delivers code still depending on the open runtime port `x`, which reads `value` only after splicing.
- Switching to `Holder<false>.as(Builder<false>).build(original)` fails the precondition—facts from `Flags<true>` can never substitute for `Flags<false>`.
- Implementations may rename data parameters and code ports without adding conditions unprovable from the public contract; postconditions are checked on code delivery.
- These contracts neither compare returned code objects for equality nor inject unverified assumptions into the generated runtime program.

#### Rejected Counter-Examples for Generator Methods

```flurry
-- REJECTED: comptime generator method cannot declare `*self` pointer receiver.
struct BadBuilder { flag: bool }
impl BadBuilder {
    comptime fn build(*self) -> <|- bool> { '(true) }
}

-- REJECTED: implementation strengthens trait precondition (`n > 20` not implied by `count > 10`).
struct TooStrictBuilder {}
impl SizedBuilder for TooStrictBuilder {
    comptime fn build(n: u8) -> <|- bool>
        where requires n > 20 {
        '(true)
    }
}

-- REJECTED: passing a runtime struct value as receiver to a comptime generator method.
fn bad_runtime_receiver(b: FlagBuilder) -> bool {
    const code = b.build();
    ~<code>
}

-- REJECTED: erasing a contextual consumer method's code parameter into an ordinary function value.
comptime fn bad_erase_consumer() -> comptime fn(Inspector, bool) -> bool {
    Inspector.inspect
}
```

---

## Key Differences from Rust, Zig, C, and C++

Compile-time metaprogramming systems in mainstream languages solve distinct slices of the code-generation problem with different trade-offs:

- **C preprocessor macros** operate on lexical text/token streams prior to parsing and type checking, providing lightweight syntactic substitution without lexical hygiene or type interfaces.
- **[Rust Declarative Macros](https://doc.rust-lang.org/reference/macros-by-example.html)** organize hygiene-aware token trees (`macro_rules!`) that expand into AST fragments prior to type checking; macro signatures describe syntactic fragment kinds (`expr`, `pat`, `ty`, `ident`) rather than typed runtime contexts.
- **C++ templates** specialize parameterized declarations at compile time, validating template bodies primarily upon instantiation against concrete template arguments.
- **[Zig comptime](https://ziglang.org/documentation/master/#comptime)** runs ordinary language expressions and type constructors at compile time, enabling compile-time branching and generic specialization over types and values without introducing a separate macro sublanguage.

None of these mechanisms directly combines **explicit runtime contexts inside first-class code types (`< Ψ |- T >`)** with **patterns that export typed runtime contexts (`< T -| Ψ >`)** and **definition-site hygienic composition** across separate generator functions.

### Architectural Comparison Matrix

| Dimension | C Preprocessor | Rust `macro_rules!` | C++ Templates | Zig `comptime` | Flurry CMTT |
|---|---|---|---|---|---|
| **Primary unit of abstraction** | Token/text stream | Token trees (`TokenStream`) | Parameterized AST/declarations | Comptime values & types | Typed contextual code (`expr`, `pattern`, `arm`) |
| **Runtime context in type signature** | None | None (syntactic fragment kinds) | Implicit in instantiation scope | Implicit in enclosing function | Explicit `< Ψ \|- T >` and `< T -\| Ψ >` |
| **Pattern code exporting bindings** | Unchecked text | Syntactic fragment capture | Not modeled as code value | Not modeled as code value | First-class `< T -\| Ψ >` with typed success context |
| **Hygiene & binding identity** | Non-hygienic | Mixed-site token hygiene | Two-phase lookup / ADL | Lexical scope per specialization | Lexical binding identity + simultaneous substitution |
| **When generator body is checked** | At expansion site | At expansion site | Primarily at instantiation | Per specialization | At definition site (including unselected branches) |
| **Post-generation safety checks** | Ordinary C compilation | Ordinary Rust borrow/type check | Ordinary C++ type check | Ordinary Zig semantic check | Full Flurry type, `Once`/move, `Drop`, effect, & contract checks |

### Relationship to Formal Modal Type Theory

Flurry's explicit runtime contexts (`Ψ`) and simultaneous substitutions (`~[x = v]<code>`) draw inspiration from [Contextual Modal Type Theory](https://www.cs.cmu.edu/~fp/papers/tocl07.pdf) and [Contextual Polymorphism Extensions](https://arxiv.org/abs/1801.09225). However, Flurry is a systems programming language with affine ownership, deterministic destructors, algebraic effects, and structured patterns; accordingly:

- Flurry's **pattern code** (`< T -| Ψ >`), **quoted arms**, **single-hole quotation rule**, **closed control boundaries (`DR-0019`)**, **`quote fn` templates**, and **`Any`/`any` code-evidence splicing** are defined exclusively by Flurry's own specification chapters in this directory.
- Flurry does **not** automatically inherit external metatheoretical theorems or side-conditions from those papers; every normative guarantee is established by the rules specified in `docs/cmtt/`.

---

## Runtime Implementation Design Guide

From the perspective of the compiled runtime binary, CMTT introduces **zero runtime representation overhead**:

1. **No runtime code objects or dynamic interpretation.** Quotations (`'(...)`, `'<...>`) exist solely at compile time. The runtime executes only the final spliced program—never allocating code objects, never serializing ASTs, and never invoking an interpreter or JIT compiler to evaluate `~<...>`.
2. **Ordinary runtime contracts remain unchanged.** After splicing, generated function calls, branches, struct/record field accesses, algebraic effect operations, error propagations, and deterministic `Drop` cleanups obey the exact same ABI, performance model, and safety semantics as equivalent hand-written code.
3. **Code sharing is not resource sharing or duplication.** Holding two aliases to the same quoted code value (or splicing the same code value at two different program points) duplicates the *syntax* at compile time; it **never** duplicates an affine (`Once`) runtime resource or bypasses move checking.

### Resource Semantics Under Multiple Splices

Consider a non-`Copy` affine resource `Token` bound at runtime:

```flurry
struct Token { id: u32 }

fn consume(token: Token) -> u32 { token.id }

-- VALID: two splices connect to two distinct affine owners.
fn valid_two_owners(a: Token, b: Token) -> u32 {
    const use_token: < t: Token |- u32 > = '(consume(t));
    ~[t = a]<use_token> + ~[t = b]<use_token>
}

-- REJECTED: splicing the same affine owner `a` twice violates `Once` move checking.
fn bad_double_move(a: Token) -> u32 {
    const use_token: < t: Token |- u32 > = '(consume(t));
    ~[t = a]<use_token> + ~[t = a]<use_token>
}
```

In `bad_double_move`, creating `use_token` neither moves nor reads `a`. At runtime lowering, however, the two splices expand to `consume(a) + consume(a)`, and Flurry's standard post-splice move checker rejects the second use of `a` because `a` was already moved by the first splice.

| Runtime Lowering Stage | What Exists | Invariants Enforced |
|---|---|---|
| **Pre-splice (Elaboration / Comptime)** | Code values `< Ψ \|- T >`, `quote_templates`, `ComptimeSlots` | Stage isolation, single-hole rule, closed control boundaries, generator contracts, construction budgets |
| **Splice & Template Expansion** | Fresh lexical bindings, substituted IR nodes, compiler-origin return wrappers | Port/type compatibility, `unsafe` site matching, simultaneous substitution, hygiene |
| **Post-splice IIR & Verification** | Pure runtime IR (zero code values, zero `quote fn` entries) | Full type checking, `Once` move checking, deterministic `Drop` scheduling, effect/error rows, runtime program contracts |
| **Codegen / Machine Code** | Standard lowered functions & control flow | Zero runtime metadata for CMTT quotations |

---

## Compiler Implementation Guide

This section documents the internal compiler architecture, IR representations, elaboration invariants, value-indexed nominal mechanics, abstract-value interpreter rules, and comptime `self` state-frame rules implemented in `luna`.

### Core Compiler Architecture, IR Entities, and Trait Dispatch Pipeline

The compiler keeps six orthogonal dimensions strictly separated throughout elaboration and lowering:

1. **Stage environment** (`comptime` vs. `runtime`);
2. **Runtime binding context (`Ψ`)** (open ports, fixed captures, and default correspondences);
3. **Code category** (`expr`, `pattern`, `arm`, or `quote fn` template);
4. **Safety tier** (including `unsafe < Ψ |- R >` propagation from quotation to splice site);
5. **Result contract** (result type `R`, error row `!E`, effect row `#Eff`, and program predicates);
6. **Control interface** (closed boundaries for `'(...)`, `'<...>`, and `quote fn`).

#### Quotation Construction vs. Splice Restoration

- **On quotation (`'(...)`, `'<...>`):** The compiler constructs the contextual interface, records fixed captures and explicitly exposed ports, propagates `unsafe` if any operation inside the body requires `unsafe`, and enforces the closed control boundary (`DR-0019`) by rejecting any unclosed `return`, `break`, `continue`, or `resume` targeting an outer scope. Error rows (`!E`) and effect rows (`#Eff`) remain part of the quoted expression's result type `R` rather than being stripped or prematurely handled.
- **On splice (`~<...>`, `~[...]<...>`):** The compiler recovers the code value's interface, verifies that splicing an `unsafe < Ψ |- R >` code value occurs inside an `unsafe` runtime context (or an enclosing `unsafe` quotation), validates the simultaneous substitution against all open ports and fixed dependencies, allocates fresh internal binding identities and distinct expansion spans for all body-local declarations, and inserts the resulting IR into the target program.
- **Post-splice verification:** The spliced program always passes through stage, type, effect, reachability, and affine resource checking. Ordinary `Splice`-trait data conversion (lifting comptime data into runtime constants) is an orthogonal mechanism and **never** substitutes for CMTT code-splice interface checking.

#### Key Internal Data Structures and Responsibilities

| Compiler Structure | Location / Layer | Responsibility & Invariants |
|---|---|---|
| `ExpressionCodeInterface` | `SemanticPool` / FCU | Stores expression-code result type `R`, safety tier, open port list, fixed runtime dependencies, and default correspondence table |
| `CodeFunctionSignature` | Elaboration / Signature DB | Full generator signature separating `CodeInput` entries into comptime data parameters vs. contextual code parameters |
| `CodeInput` | `CodeFunctionSignature` | Discriminates data inputs (evaluated via comptime invocation) from code inputs (passing context witnesses without collapsing code to its runtime result type) |
| `MethodSignature` | Trait & Inherent Method DB | Explicitly distinguishes ordinary callable methods from code-generator methods and preserves this category through generic substitution |
| `quote_templates` | FCU | Stores checked `quote fn` templates (dumped as `(quote-template ...)`) outside the executable runtime function table |
| `ComptimeSlots` | Comptime Generator Evaluator | Independent active data frame for generator locals, `var` updates, `let-else`/`match`, and `self` value-reference writebacks |

#### Instantiation, Substitution, and Copy Budgets

1. **Unified substitution entry point.** Generator instantiation substitutes all parameters and outputs through one unified entry point. A code parameter's runtime result type `R` is **never** mistaken for the parameter's own type `< Ψ |- R >`: both the result type and every binding type inside `Ψ` substitute together while preserving binding identities, open ports, and default connections.
2. **Atomic failure semantics.** If any substitution step fails, no half-completed `ExpressionCodeInterface` or signature is ever published into `SemanticPool`.
3. **Copy budget accounting.** Compilation budgets cover type-structure cloning, port-name tables, and connection tables alike, preventing exponential blowup in nested generic code generation.

#### Method Category Separation and Trait Compatibility Pipeline

- **Strict callable vs. generator separation.** Ordinary function summaries, protocol dispatch hooks, runtime interpreters, and IIR call lowering **must** obtain an ordinary callable `MethodSignature`; a generator method can never slip through these paths and have its contextual code interface erased.
- **Dedicated code-signature branch in trait compatibility.** When checking whether an `impl` method satisfies a trait generator method, the compatibility checker runs a dedicated branch:
  1. Compare data vs. code parameter categories for every parameter;
  2. Verify contextual-interface alignment (open ports, fixed dependencies, and default connections);
  3. Verify type equivalence across parameter, context, and result types while preserving normal-form heads (never expanding them).
  Context identities and connection tables are **never** sent to PTC.
- **Elaboration interface world vs. runtime artifacts.** Source-level static and value-receiver generator method declarations, implementation signature checks, and default body checks all support referencing `Self` and parent type parameters. Generation-stage members live exclusively in elaboration's interface world and are stripped from ordinary executable artifacts while leaving ordinary runtime and comptime methods on the same trait fully usable.
- **Invocation-local environments.** Inherent static generator methods reuse implementation selection, evidence verification, and the shared generator argument pipeline. Parent `Type` parameters bind in an invocation-local environment rather than mutating shared generator declarations; signature substitution travels with the body and default-expression environment and restores the prior environment cleanly upon completion or failure.
- **Static trait dispatch framing.** Static trait generator calls construct the public interface's input frame and check public `requires` first, map prepared inputs into the selected implementation's frame, run the implementation, remap the returned code back onto the public interface, and finally verify public `ensures`.
- **Value-receiver and value-clause handling.** A `self` value receiver enters as the first input through the shared comptime data-preparation pipeline (evaluating once before remaining arguments while pre-inspection reads only type evidence), mutating the caller's slot via `ComptimeSlots` value-reference semantics without `*self` or `self.*`. Method value-clause domains live in the shared code signature with `Type` vs. comptime-value kinds preserved; trait parent value parameters remain abstract data bindings at definition time and materialize against their declared domains at call time; only `Type` captures enter type-equality assumptions. Generic `impl` blocks forward parent value parameters inferred from nominal subjects directly into the generator invocation environment.

---

### Value-Indexed Nominal Types, Generic `impl` Inference, and Partial Open-Record Coherence

Modern Flurry code generation frequently dispatches on nominal types indexed by completed compile-time values (such as boolean flags, widths, or structured configuration records). `luna` integrates value-indexed nominal identities directly with inherent and trait generator selection, generic `impl` inference, and conservative coherence checking.

#### 1. Concrete Value-Indexed Nominal Types and Disjoint Inherent Implementations

Completed scalar and structured value indices form distinct nominal type identities. Two inherent `impl` blocks specializing a nominal type on distinct completed scalar indices do not overlap and can expose completely independent generator methods:

```flurry
struct Flag where tag: bool {}

impl Flag<true> {
    comptime fn build() -> <|- bool> { '(true) }
}

impl Flag<false> {
    comptime fn build() -> <|- bool> { '(false) }
}

fn run() -> bool {
    ~<Flag<true>.build()> and not ~<Flag<false>.build()>
}
```

Normative rules governing value-indexed nominal declarations:

1. **Mixed `Type` and value clauses.** Structs, enums, and newtypes support arbitrary mixes of `Type` parameters and value parameters, value domains that depend on earlier `Type` parameters (e.g., `where T, value: T`), named default clauses, and default field initializers.
2. **Concrete layout domain re-checking (no silent truncation).** Every concrete layout entry re-verifies every value argument against its declared domain. A fixed-width integer value index (such as `u8`) can **never** slip into its declared domain by truncating an out-of-range integer (`256` is rejected rather than silently wrapped to `0`).
3. **Disjointness without PTC pollution.** Distinct completed scalar indices on the same nominal head (`Flag<true>` vs. `Flag<false>`) prove concrete `impl` disjointness directly by value identity. This never delegates general arithmetic equations or program-state specifications to PTC.
4. **Newtype value parameters and nested parent capture.** Newtypes support their own value parameters, dependent domains, and default clauses, and nested nominal declarations capture their enclosing parent's `Type` and value parameters. Captured parent parameters participate in both nominal type identity and underlying layout specialization: member value domains and defaults may reference captured parent parameters, while explicit instantiation arguments still evaluate in the caller's environment. General program preconditions (`requires`) on nominal declarations retain implementation boundaries.

```flurry
-- Mixed Type + value clause with a default value.
struct Tagged where T, .tag: bool = false {
    payload: T,
}

-- Newtype carrying a value index that participates in nominal identity.
newtype Channel<active: bool> = u8;

-- REJECTED: fixed-width integer index cannot enter `u8` via silent truncation.
struct Lane where id: u8 {}
comptime fn bad_lane() -> <|- bool> {
    let _lane = Lane<256> {};
    '(true)
}

-- REJECTED: duplicate concrete value-indexed impl on identical index `true`.
impl Flag<true> {
    comptime fn build() -> <|- bool> { '(false) }
}
```

#### 2. Generic `impl` Inference from Nominal Subject Positions

A generic `impl` block may quantify over a value parameter and infer its completed value directly from the corresponding argument position of the nominal subject, then bind that value inside the generator's invocation environment:

```flurry
struct Flag where tag: bool {}

impl Flag<tag> where tag: bool {
    comptime fn build() -> <|- bool> {
        if tag { '(true) } else { '(false) }
    }
}

fn run() -> bool {
    ~<Flag<true>.build()> and not ~<Flag<false>.build()>
}
```

Step-by-step selection and replay protocol:

1. **Domain storage on `impl`.** The `impl` declaration records `tag`'s declared domain (`bool`) alongside its parameter kind (`value`, not `Type`).
2. **Subject matching.** Calling `Flag<true>.build()` matches `Flag<true>` against `Flag<tag>`, deducing `tag = true` and verifying that `true` inhabits `bool`.
3. **Ordered substitution for mixed `T, tag: T` clauses.** When an `impl` declares both type parameters and type-dependent value parameters (such as `where T, tag: T`), earlier parameters substitute in declaration order before later value domains are checked; value parameters are never treated as a uniform list of `Type` variables.
4. **Evidence replay and environment restoration.** Both inherent generator dispatch and trait generator dispatch consume this verified selection result. Evidence replay re-checks that every deduced value satisfies its substituted domain. Upon completion or error of each generator invocation, the captured parent value environment is restored cleanly so successive invocations (`Flag<true>` followed by `Flag<false>`) never leak bindings across calls.
5. **Consistency with ordinary instance methods.** Ordinary runtime and comptime instance methods on the same value-indexed `impl` preserve value-parameter kinds identically throughout signature substitution and materialization.

**Explicit boundary:** This inference matches direct value positions inside nominal type identities. It does **not** invert opaque normal-form type functions (e.g., it will not solve `SomeOpaqueTypeFn(tag) == T` for `tag`), and it never converts arithmetic or program-state assertions into PTC propositions.

```flurry
-- REJECTED: inference does not invert an opaque normal-form head to solve for `tag`.
pure comptime fn Wrap<x: bool> -> Type { Flag<x> }

trait Inspect { comptime fn check() -> <|- bool>; }

-- Impl matching an opaque normal-form application cannot reverse-infer `tag` from `Flag<true>`.
impl Inspect for Wrap<tag> where tag: bool {
    comptime fn check() -> <|- bool> { '(tag) }
}
```

#### 3. Trait-Argument Value Inference and Multi-Position Consistency

A value parameter does not have to appear inside the nominal subject at all—it may be inferred solely from the trait's own value arguments, and an entire completed record index may be captured as a single value:

```flurry
trait Build where flag: bool {
    comptime fn build() -> <|- bool>;
}

struct Host {}

impl Build<flag> for Host where flag: bool {
    comptime fn build() -> <|- bool> { '(flag) }
}

fn run() -> bool {
    ~<Host.as(Build<true>).build()>
        and not ~<Host.as(Build<false>).build()>
}
```

Normative matching rules for trait-argument and record-index inference:

- **Multi-position consistency.** When the same value parameter appears in multiple index positions (for example, in both the nominal subject `Flag<flag>` and the trait argument `Build<flag>`), **every** occurrence must match the exact same completed value; any discrepancy rejects the `impl` candidate.
- **Separation of value-field identity vs. `Type`-field proof.** When matching a structured record index containing both value fields and `Type` fields, value-field identity checks are kept distinct from `Type`-field type proofs. Type proofs remain attached to the selection evidence, and evidence replay re-verifies the original query rather than trusting only the final substitution list.
- **Deferred dependent-domain verification.** For mixed clauses like `where T, value: T`, the value domain `T` is verified immediately after type-input inference completes.

```flurry
trait MatchPair where a: bool, b: bool {
    comptime fn ok() -> <|- bool>;
}

struct PairHost {}

impl MatchPair<flag, flag> for PairHost where flag: bool {
    comptime fn ok() -> <|- bool> { '(flag) }
}

-- VALID: both positions agree (`flag = true`).
fn pair_ok() -> bool {
    ~<PairHost.as(MatchPair<true, true>).ok()>
}

-- REJECTED: `a = true` and `b = false` disagree for single parameter `flag`.
fn bad_pair() -> bool {
    ~<PairHost.as(MatchPair<true, false>).ok()>
}
```

#### 4. Conservative Coherence Checking and Partial Open-Record Disjointness

When checking coherence across multiple `impl` blocks whose value arguments contain unresolved value parameters, Flurry enforces strict soundness without pushing arbitrary value equations into PTC:

1. **Conservative overlap assumption.** For unresolved value relations, coherence conservatively assumes two value expressions *might* intersect unless proven disjoint by structure, and then attempts to prove disjointness using the nominal subject and type constraints. For example, two distinct structs `HostA` and `HostB` can each implement `Build<flag>` without needing any value equation, whereas two potentially overlapping `impl` blocks for the same `Host` are rejected.
2. **Partial open-record fixed-field disjointness.** The implementation-selection and coherence layer can prove two `impl` blocks disjoint using **fixed scalar fields inside partially open records**. Suppose two record indices both contain an uninstantiated `value` field, but their nested `tag` fields are concretely fixed to `true` and `false` respectively: the two implementations are provably disjoint and may coexist cleanly. Unknown fields remain conservatively overlapping, and opaque value computations are never treated as known constants. Both selection evidence and coherence proofs are reconstructed and verified from the original declarations.
3. **Open-record assembly in `impl` headers.** An `impl` header may invoke a comptime helper to assemble such a partially open record while carrying uninstantiated value parameters with their original declaration identities intact:

```flurry
comptime fn settings(...properties: T) -> T where T { properties }

typealias Settings = (settings { tag: true, enabled: true })'type;

trait Build where mode: Settings {
    comptime fn build() -> <|- bool>;
}

struct Host {}

impl Build<(settings { tag: true, enabled: flag })> for Host where flag: bool {
    comptime fn build() -> <|- bool> { '(flag) }
}

impl Build<(settings { tag: false, enabled: flag })> for Host where flag: bool {
    comptime fn build() -> <|- bool> { '(not flag) }
}

fn run() -> bool {
    ~<Host.as(Build<(settings { tag: true, enabled: true })>).build()>
        and ~<Host.as(Build<(settings { tag: false, enabled: false })>).build()>
}
```

Why this is sound and distinct from opaque inversion:

- Evaluating `settings { tag: true, enabled: flag }` performs **forward record assembly** using the abstract-value interpreter (preserving `flag`'s declaration identity inside the `enabled` field), rather than attempting to invert an opaque normal-form head.
- Nested record assembly and repeated appearances of the same parameter (`flag`) preserve identical parameter identity across fields; if two fields carrying the same `flag` receive conflicting concrete values at a lookup site, that `impl` does not match.

#### Coherence & Inference Decision Matrix

| Scenario | Coherence / Selection Result | Rationale |
|---|---|---|
| `impl Flag<true>` + `impl Flag<false>` | Disjoint (accepted) | Distinct completed scalar indices |
| `impl Build<flag> for HostA` + `impl Build<flag> for HostB` | Disjoint (accepted) | Distinct nominal subjects; no value equation needed |
| `impl Build<flag> for Host` + `impl Build<true> for Host` | Overlap (rejected) | Unresolved `flag` may equal `true` on same `Host` |
| `impl Build<(settings { tag: true, enabled: flag })>` + `impl Build<(settings { tag: false, enabled: flag })>` for `Host` | Disjoint (accepted) | Fixed field `tag` differs (`true` vs. `false`) inside partially open record |
| Two open records differing only in opaque comptime calls `f(flag)` vs. `g(flag)` | Conservative overlap (rejected) | Opaque value computations are never treated as known constants or inverted |
| Same `flag` in two record fields matched against `(true, false)` | Non-matching candidate | Multi-position identity check rejects inconsistent concrete bindings |

---

### Value-Indexed Materialization and Abstract-Value Invocation Infrastructure

#### 1. Value-Indexed Nominal Construction, Constant Materialization, and `comptime_vm` Execution

Value-indexed nominal types are not restricted to phantom marker tags—they can be constructed, returned from `comptime fn`, stored in module or local `const` declarations, projected by field, and executed inside `comptime_vm`:

```flurry
struct Flag where tag: bool { value: bool }

comptime fn make() -> Flag<true> { Flag<true> { value: true } }

const saved = make();
const result = saved.value;

comptime fn run() -> bool { result }
```

Unified layout-substitution and domain-validation guarantees across all three execution consumers:

1. **Shared kind-preserving layout substitution.** Constant materialization, generator field inference, and `comptime_vm` interpretation all share the same layout-substitution engine that preserves the exact distinction between `Type` arguments and comptime value arguments.
2. **Domain re-checking even on zero-field structs.** Whenever a concrete value-indexed nominal value enters the interpreter or constant materializer, every value argument is validated against its declared domain. Even if a struct has zero fields (empty runtime layout), an out-of-domain value index (such as an out-of-range integer for a `u8` index) is never masked by an empty layout.
3. **Definition-site abstract parameter tolerance.** During definition-site field inference inside a generic declaration (where `tag` is still an abstract value parameter), the checker permits valid abstract parameters without misclassifying them as completed concrete values.
4. **Enum payloads and value-parameterized trait dispatch.** The exact same substitution and domain-checking rules govern enum variants carrying value-indexed payloads and trait dispatch over value-indexed trait arguments.
5. **Runtime `Splice` boundary unchanged.** Materializing a value-indexed nominal constant in comptime does **not** waive the ordinary `Splice` protocol requirement when lifting that constant into runtime code.

```flurry
-- Value-indexed enum payload materialized and inspected at comptime.
enum Packet where compact: bool {
    empty,
    flag(Flag<compact>),
}

comptime fn make_packet() -> Packet<true> {
    Packet<true>.flag(Flag<true> { value: true })
}

comptime fn read_packet() -> <|- bool> {
    let pkt = make_packet();
    let ok = pkt match {
        .flag(inner) => inner.value,
        .empty => false,
    };
    '(ok)
}

-- REJECTED: empty layout does not hide an invalid value index domain.
struct EmptyIndexed where level: u8 {}

comptime fn bad_empty_index() -> EmptyIndexed<300> {
    EmptyIndexed<300> {}
}
```

#### 2. Abstract-Value Invocation Interpreter Host

To support open-record assembly inside `impl` headers and generic type computations that pass value parameters through comptime helpers without inspecting them, `luna` includes an abstract-value invocation host inside the comptime interpreter:

1. **Explicit authorization via declaration identity and domain.** The invocation host supplies each abstract input explicitly as a pair of `(declaration_identity, declared_type_domain)`. The interpreter accepts the input only as an opaque value inhabiting that domain.
2. **Permitted structural operations on opaque abstract values.** An abstract value may be:
   - Bound to local variables and passed across comptime function arguments;
   - Placed into tuples, structs, enums, or anonymous records (including `...properties` record collectors);
   - Projected back out of tuples or records while preserving its exact original declaration identity and domain;
   - Returned as a residual value to an authorized host caller.
3. **Strict rejection of unauthorized or invalid inputs.** The interpreter rejects:
   - Any abstract input whose supplied value violates its declared type domain;
   - Any reference to an unauthorized or undeclared identity;
   - Any attempt to pass a `Type` argument masquerading as an abstract data value (or vice versa).
4. **No observation of opaque data.** Operations that require inspecting the concrete runtime/comptime value—including `if`/`when` branching on an abstract condition, scalar equality or ordering comparisons, arithmetic, and discriminant `match` inspection—refuse to guess a result and report `AbstractValueUnresolved`.
5. **No leakage into completed constants.** Completed-constant export rejects any value containing residual abstract inputs. Diagnostic dumps preserve both the declaration identity and the type domain of every abstract value node.

#### 3. Source Elaboration Integration and `Type`-Result Scheduling

Source elaboration connects directly to the active declaration's value-parameter scope when evaluating comptime calls inside generic headers, type expressions, and `impl` clauses:

- Upon entering a scoped evaluation, the active declaration's value parameters are registered as authorized abstract inputs; upon completion or failure, the prior local environment is restored atomically.
- Residual abstract values may be returned **only** under explicit declaration-domain authorization—they can never escape through completed-constant materialization or ordinary invocation snapshot exports.
- Calls returning `Type` execute on the exact same scheduler: they may receive and forward abstract data arguments and return any `Type` accepted by normal type checking, while still refusing to branch on unknown data to select between types or perform arbitrary symbolic arithmetic.
- Open-record source acceptance (such as `impl Build<(settings { tag: true, enabled: flag })> for Host where flag: bool`) runs directly on this infrastructure.

#### 4. Short-Circuit Boolean Semantics with Abstract Inputs

When evaluating boolean `and` and `or` expressions involving abstract `bool` inputs, the interpreter strictly follows ordinary left-to-right short-circuit evaluation order without speculative lookahead:

| Expression (with abstract `flag: bool`) | Left Operand Known? | Right Operand Evaluated? | Interpreter Outcome | Rationale |
|---|---|---|---|---|
| `true and flag` | Yes (`true`) | Yes (returns `flag`) | Residual abstract `flag` | Identity law under left-to-right semantics; returns `flag` verbatim |
| `false or flag` | Yes (`false`) | Yes (returns `flag`) | Residual abstract `flag` | Identity law under left-to-right semantics; returns `flag` verbatim |
| `false and <expr>` | Yes (`false`) | **No** (short-circuited) | Concrete `false` | Right operand is never evaluated, even if it references `flag` or diverges |
| `true or <expr>` | Yes (`true`) | **No** (short-circuited) | Concrete `true` | Right operand is never evaluated, even if it references `flag` or diverges |
| `flag and false` | **No** (abstract LHS) | Not reached | `AbstractValueUnresolved` | Cannot peek at RHS constant to guess `false` when LHS is unknown |
| `flag or true` | **No** (abstract LHS) | Not reached | `AbstractValueUnresolved` | Cannot peek at RHS constant to guess `true` when LHS is unknown |
| `not flag` | **No** (abstract operand) | N/A | `AbstractValueUnresolved` | Logical negation observes the boolean value |
| `n + 1` (abstract `n`) | **No** | N/A | `AbstractValueUnresolved` | Arbitrary symbolic arithmetic is not performed by the abstract-value evaluator |
| `match` / `if` guard on `flag` | **No** | N/A | `AbstractValueUnresolved` | Never skips an unknown guard to fall through to a later `match` arm |

#### 5. Non-Observing vs. Observing Type Computations

A `Type`-producing comptime function is **not** rejected merely because an abstract value parameter is in scope or passed as an argument. If the function's execution never observes the abstract value, type checking succeeds at generic declaration time:

```flurry
comptime fn Payload(flag: bool) -> Type { bool }

struct Flag where tag: bool {
    value: Payload(tag),
}
```

Step-by-step comparison of non-observing vs. observing bodies:

1. **Accepted (non-observing):** In `Payload(tag)` above, `tag` is passed into `Payload` as an authorized abstract `bool`. The body immediately returns `bool` without branching on or comparing `flag`, so `Flag<tag>.value` resolves cleanly to `bool` during generic declaration checking.
2. **Rejected (observing, even with syntactically identical branches):** If `Payload` is rewritten as:

```flurry
-- REJECTED during generic declaration checking: observes abstract `flag`.
comptime fn ObservingPayload(flag: bool) -> Type {
    if flag { bool } else { bool }
}

struct BadFlag where tag: bool {
    value: ObservingPayload(tag),
}
```

the interpreter reports `AbstractValueUnresolved` upon reaching `if flag`. Even though both branches happen to contain the identical text `bool`, the evaluator never bypasses condition evaluation by comparing branch syntax.
3. **Invariant preservation:** This abstract-value entry point never relaxes open value-index checks inside `Type` descriptions and never expands normal-form heads (`PureHead<tag>` remains unexpanded).

#### Abstract-Value Infrastructure Summary Matrix

| Operation on Abstract Input `v` | Allowed? | Result / Error |
|---|---|---|
| Pass `v` to another `comptime fn` | Yes | Preserves `(decl_id, domain)` |
| Pack `v` into tuple / struct / anonymous record | Yes | Residual aggregate containing `v` |
| Project field `r.enabled` holding `v` | Yes | Recovers `v` with original `(decl_id, domain)` |
| `true and v` / `false or v` | Yes | Returns `v` unchanged |
| `false and v` / `true or v` | Yes | Short-circuits to `false` / `true` without touching `v` |
| `v and false` / `v or true` / `not v` | Rejected | `AbstractValueUnresolved` |
| `if v { ... } else { ... }` (even identical arms) | Rejected | `AbstractValueUnresolved` |
| Pattern discriminant / guard observing `v` | Rejected | `AbstractValueUnresolved` |
| Export residual `v` into finalized `const` | Rejected | Unresolved abstract value cannot freeze as final constant |
| Pass `Type` value into abstract data slot | Rejected | Kind mismatch (`Type` vs. data domain) |

---

### Comptime `self` Value-Reference Mutation, Snapshots, Entry `'old`, Budgets, and Data `'tuple_enumerate`

#### 1. Value-Reference `self` Mutation Returning Independent Quoted Code

In the comptime stage, generator methods mutate caller-owned compile-time objects through `self` value-reference semantics—never through `*self`, `.ref`, or `.*` pointers—and return an independent quoted code value capturing the frozen result:

```flurry
struct Builder { flag: bool }

impl Builder {
    comptime fn build(self) -> <|- bool> {
        self.flag = true;
        let flag = self.flag;
        '(flag)
    }
}

comptime fn build_code() -> <|- bool> {
    var builder = Builder { flag: false };
    let code = builder.build();
    if builder.flag { code } else { '(false) }
}

fn run() -> bool { ~<build_code()> }
```

Step-by-step execution trace of `run()`:

1. `var builder = Builder { flag: false };` allocates a comptime slot in `build_code`'s `ComptimeSlots` frame with `flag = false`.
2. `builder.build()` binds `self` by comptime value reference directly to `builder`'s active slot (evaluating the receiver expression once).
3. Inside `build`, `self.flag = true;` updates `builder.flag` directly in generation-stage storage.
4. `let flag = self.flag; '(flag)` reads the boolean `true`, freezes it as an immutable scalar snapshot inside the returned quotation `<|- bool>`, and returns that code value independently of `builder`'s storage.
5. Back in `build_code`, `if builder.flag` observes `true` (reflecting the writeback from `build`) and returns `code`, so `~<build_code()>` evaluates to `true` at runtime.

Nested field mutation and trait forwarding follow the identical place-forwarding rule:

```flurry
struct Inner { ready: bool }
struct Outer { inner: Inner }

trait Activator {
    comptime fn activate(self) -> <|- bool>;
}

impl Activator for Outer {
    comptime fn activate(self) -> <|- bool> {
        self.inner.ready = true;
        let ready = self.inner.ready;
        '(ready)
    }
}

comptime fn run_nested() -> <|- bool> {
    var outer = Outer { inner: Inner { ready: false } };
    let code = outer.as(Activator).activate();
    if outer.inner.ready { code } else { '(false) }
}
```

- Trait dispatch forwards the **exact same** receiver storage place by value reference while checking public `requires` and `ensures` contracts in the public trait interface's parameter environment.
- Runtime pointers (`*T`) can neither enter a generator as compile-time data nor be returned as the runtime result of a context-free quotation `<|- *T>`.

#### 2. Local Copy Snapshots vs. Mutable Place Updates

Assigning a comptime struct into a `let` local copies its current value into an independent snapshot; subsequent `self` value-reference updates to the original `var` place do not alter that snapshot:

```flurry
struct Flag { value: bool }

impl Flag {
    comptime fn enable(self) {
        self.value = true;
    }
}

comptime fn build_snapshot() -> <|- bool> {
    var flag = Flag { value: false };
    let saved = flag;
    flag.enable();
    let value = not saved.value and flag.value;
    '(value)
}
```

Here `saved.value` remains `false` while `flag.value` becomes `true`, so `build_snapshot()` produces `'(true)`.

#### Comptime Storage vs. Runtime Pointer Semantics Comparison

| Operation / Binding | Permitted in Comptime Generator Data? | Shares Live Storage with Source? | Notes |
|---|---|---|---|
| `var x = S { ... };` | Yes | Owns mutable slot | Reassignable; valid receiver for mutating `self` methods |
| `let saved = x;` | Yes | **No** (independent snapshot) | Subsequent mutations to `x` never change `saved` |
| `x.method()` (`comptime fn method(self)`) | Yes | **Yes** (value-reference writeback) | Directly updates `x` or nested fields in `ComptimeSlots` |
| `(x, y)` or `Wrapper { item: x }` | Yes (if data domain valid) | **No** (stores snapshot at construction) | To mutate in place across calls, pass target via `self` or invoke on `var` field |
| `x.ref` / `ptr.*` | **Rejected** in comptime evaluation | N/A | Legal only in runtime code or inside quoted runtime bodies `'(...)` |
| Nominal struct containing `*T` field | **Rejected** in generator data domain | N/A | Cannot enter comptime data or freeze into constants |
| Aggregate containing comptime callbacks | Yes (subject to capture-graph checks) | Shared closure node within invocation | Capture graph still recursively checked; rejects disallowed mutable/runtime leaks |

Notice the crucial consequence for aggregates:

- Placing a comptime value inside a tuple or struct captures only its snapshot at that instant—it does **not** create a hidden reference back to the original local. Whenever an object must be updated across helper calls, either invoke a `comptime fn(self)` method on a `var` binding (or `var` struct field) or return the updated value explicitly.
- Nominal types containing runtime pointer fields are never accepted into the generator data domain and never frozen into compile-time constants.
- When an aggregate combines data fields with comptime callbacks, capture-graph validation still traverses every callback inside the aggregate; wrapping a callback in a struct or tuple can never bypass mutable-capture or runtime-callback boundaries.

#### Rejected Counter-Examples for Comptime Value References and Pointers

```flurry
-- REJECTED: taking `.ref` or dereferencing `.*` during comptime generator evaluation.
comptime fn bad_comptime_ref() -> <|- bool> {
    var flag = Flag { value: false };
    let ptr = flag.ref;
    let v = ptr.*.value;
    '(v)
}

-- REJECTED: nominal data with a runtime pointer field cannot enter generator data domain.
struct PtrHolder { ptr: *bool }

comptime fn bad_ptr_data(h: PtrHolder) -> <|- bool> {
    '(true)
}

-- REJECTED: returning a runtime pointer as a context-free quote result from comptime data.
comptime fn bad_context_free_ptr() -> <|- *bool> {
    var local = true;
    '(local.ref)
}
```

#### 3. Entry `'old` Snapshots on Comptime `self` Receivers in Generator Postconditions

When a comptime generator method mutates its receiver via `self` value reference, postconditions (`ensures`) may inspect `self'old` to compare the receiver's exit state against its exact state upon entering that invocation:

```flurry
struct Flag { value: bool }

impl Flag {
    comptime fn build(self) -> <|- bool>
        where ensures self.value and not self'old.value {
        self.value = true;
        '(self.value)
    }
}

fn run() -> bool {
    const code = do { var f = Flag { value: false }; f.build() };
    ~<code>
}
```

In `run()`:

1. Upon entering `f.build()`, the evaluator captures an independent entry snapshot of `self` with `self'old.value == false`.
2. The method body updates `self.value = true;` and constructs `'(true)`.
3. Before returning `code`, `ensures self.value and not self'old.value` evaluates `true and not false`, succeeding cleanly.

Multi-level and aggregate `'old` guarantees:

- Aggregate parameters and receiver fields preserve their full entry field values in `'old` snapshots.
- Nested generator method calls and trait dispatches each maintain their own independent entry snapshot frame: an inner call's `self'old` never overwrites or aliases an outer call's `self'old`.
- Capturing an entry snapshot draws from the active invocation budget and verifies that the underlying storage slot still holds valid construction responsibility.

```flurry
struct CounterPair { low: u8, high: u8 }

impl CounterPair {
    comptime fn bump_low(self) -> <|- u8>
        where ensures self.low == self'old.low + 1 and self.high == self'old.high {
        self.low += 1;
        let current = self.low;
        '(current)
    }

    comptime fn bump_both(self) -> <|- u8>
        where ensures self.low == self'old.low + 1 and self.high == self'old.high + 1 {
        let _ = self.bump_low();
        self.high += 1;
        let total = self.low + self.high;
        '(total)
    }
}

-- REJECTED at invocation: `f` starts with `value: true`, violating `not self'old.value`.
fn bad_old_entry() -> bool {
    const code = do { var f = Flag { value: true }; f.build() };
    ~<code>
}
```

#### 4. Unified Invocation Budget and Atomic Rollback Accounting

Every operation that accesses or transforms live comptime state inside a generator invocation draws from a single unified invocation budget and respects strict storage-responsibility checks:

| Operation in Generator Invocation | Draws from Invocation Budget? | Preserves Shared Identity? | On Failure / Budget Exhaustion |
|---|---|---|---|
| Active-data reads from `ComptimeSlots` | Yes | Reads active slot | Aborts without partial publish |
| `self` value-reference place writebacks | Yes | Updates caller slot | Rolls back frame; no partial flush |
| Trait method forwarding (`self` & callbacks) | Yes | Preserves receiver place & callback node identity (not language-level `Copy`) | Restores outer frame & snapshots |
| Entry `'old` snapshot capture | Yes | Independent snapshot copy | Rejects if storage responsibility invalid |
| `while` / `inline for` iterations & code copies | Yes (plus 100,000 cap per range) | Per-iteration fresh bindings | Aborts without emitting partial IR |
| Type-structure, port-name, & connection-table cloning | Yes | Preserves port/correspondence witnesses | No half-completed interface published |

Crucial semantic boundary: forwarding a shared value-reference receiver or callback identity across nested generator or trait calls is **not** equivalent to granting language-level `Copy` to the underlying type. If the invocation budget is exhausted or storage responsibility becomes invalid at any step, the entire generation fails atomically without publishing partially flushed state snapshots.

#### 5. Data-Tuple `'tuple_enumerate` in Generators

In addition to enumerating tuples of booleans to conditionally wrap code, a generator's `inline for ... in tuple'tuple_enumerate` loop iterates directly over compile-time data tuples—supporting sequential state accumulation via local `var` bindings or `self` value-reference methods:

```flurry
struct Pair { first: bool, second: bool }

impl Pair {
    comptime fn flip(self, pick_first: bool) {
        if pick_first {
            self.first = not self.first;
        } else {
            self.second = not self.second;
        }
    }
}

comptime fn toggle() -> <|- bool> {
    var pair = Pair { first: false, second: false };
    let steps = (true, false, true);
    inline for pick_first in steps'tuple_enumerate {
        pair.flip(pick_first);
    }
    let result = not pair.first and pair.second;
    '(result)
}
```

Execution trace of `toggle()`:

1. `steps` evaluates once to `(true, false, true)`.
2. Iteration 0 (`pick_first = true`): `pair.first` flips `false -> true`.
3. Iteration 1 (`pick_first = false`): `pair.second` flips `false -> true`.
4. Iteration 2 (`pick_first = true`): `pair.first` flips `true -> false`.
5. After the loop, `not pair.first and pair.second` evaluates to `not false and true` (`true`), and `'(result)` freezes `true` into the returned code.

Normative guarantees for data-tuple `'tuple_enumerate`:

- Each iteration binds its element **by value** at that tuple position's exact static type (heterogeneous tuples are preserved per element rather than widened to a common supertype).
- The loop element binding itself is non-reassignable; mutable accumulation happens on outer `var` bindings or via `self` value-reference methods.
- Unrolling `'tuple_enumerate` never introduces comptime pointers for tuple elements and never allows runtime pointers to be exported through returned quotations.

```flurry
-- REJECTED: the `inline for` element binding cannot be reassigned.
comptime fn bad_reassign_elem() -> <|- bool> {
    let steps = (true, false);
    inline for pick_first in steps'tuple_enumerate {
        pick_first = false;
    }
    '(true)
}
```

---

### End-to-End CMTT Elaboration, Stage-Crossing, and Verification Matrices

To aid both compiler contributors implementing CMTT passes in `luna` and library authors writing generators and `quote fn` templates, this section consolidates the phase-by-phase compilation pipeline, stage-crossing boundaries, control-flow isolation rules, and call-routing interactions established throughout this chapter.

#### 1. Eight-Phase CMTT Compilation Pipeline

| Phase | Primary Inputs | Primary Outputs | Core Invariants & Failure Semantics |
|---|---|---|---|
| **1. Parsing & Syntactic Disambiguation** | Source tokens (`'(...)`, `'<...>`, `~<...>`, `~[...]<...>`, `< Ψ \|- T >`, `< T -\| Ψ >`, `quote fn`) | AST with distinct expression-quote, pattern-quote, splice, and `quote fn` nodes | Comma-separated bindings and simultaneous substitutions; pattern-splice operand parsed as a comptime expression; `quote` + `comptime` on the same declaration rejected |
| **2. Definition-Site Elaboration** | Uncalled `comptime fn` generators, generator trait/inherent methods, `quote fn` templates | Checked `CodeFunctionSignature`, `MethodSignature`, `ExpressionCodeInterface`, FCU `quote_templates` | Checks **all** branches (including unselected `if`/`when`/`match`, empty `inline for`, and overridden defaults), closed control boundaries (`DR-0019`), single-hole rule per quote/`quote fn` body, trait precondition non-strengthening, and `unsafe` propagation; never executes generator bodies |
| **3. Static Type Evidence Pre-Inspection** | Call-site argument lists (inherent literals, named fns, owned fields, blocks, `match` arms, spreads, properties, explicit clauses, NF apps) | Partial/complete candidate type & value-clause evidence | Evaluates **zero** producers, callbacks, conditions, guards, or defaults; never defaults unsuffixed numeric literals; never expands normal-form heads; never leaks inference variables into `SemanticPool` |
| **4. Comptime Invocation & `ComptimeSlots`** | Completed comptime data args, code witnesses, `self` value-ref slots, abstract-value host inputs | Frozen comptime values, updated `ComptimeSlots`, returned `< Ψ \|- T >` / `< T -\| Ψ >` code values | Evaluates explicit args once in source order, then sequential defaults; enforces generator `requires` before body and `ensures` (with `'old`) before delivery; atomic rollback on failure or budget exhaustion; `AbstractValueUnresolved` on opaque observation |
| **5. Hygienic Splicing & `quote fn` Expansion** | Code values at `~<...>`/`~[...]<...>`, checked `quote_templates` at direct/trait/staged call sites | Freshly renamed runtime IR with compiler-origin logical return wrappers and `(snapshot ...)` / `(require-predicate ...)` / `(ensure-predicate ...)` nodes | Validates `unsafe` splice sites, port correspondence, fixed dependencies, and trait/equality evidence before expansion; single evaluation of ordinary args; zero `quote fn` runtime entries; recursive expansion budget-bounded with no runtime fallback |
| **6. Post-Expansion `inline effect` Elimination** | Materialized IR after comptime binding, `quote fn` expansion, and trait impl selection | Inlined direct handlers with requests removed where eligible | Runs after staged `quote fn` bodies become concrete; preserves full handler installation on any unsupported routing/control/unexpanded request rather than partially stripping |
| **7. IIR Instantiation & Full Program Verification** | Pure runtime IR (all code values & `quote fn` entries eliminated) | Verified, cleanup-scheduled IIR | Recomputes instance graph & cleanup plans for late-expanded return storage/destructors; enforces `Once` move semantics, deterministic `Drop` order across `resume`/early `return`/contract failure, effect rows, and program contracts |
| **8. Runtime Codegen** | Verified IIR | Target executable code | Zero runtime representation for quotations, contexts, or `quote fn` templates |

#### 2. Complete Stage-Crossing and Freeze Boundary Matrix

Every Flurry value and declaration category has an exact, non-negotiable status across comptime inputs, frozen quote constants, local `const` bindings, and runtime contextual interfaces:

| Entity / Value Kind | Valid Generator Data Input? | Freezable into Quote Constant? | Valid in Local `const`? | Valid Inside `< Ψ \|- T >` Runtime Interface? | Special Boundary Conditions |
|---|---|---|---|---|---|
| **Scalars (`bool`, fixed-width ints, `char`)** | Yes | Yes | Yes | Yes | Fixed-width integer indices checked against declared domain without truncation |
| **`Integer` (arbitrary precision)** | Yes | Comptime-only (compare in comptime; deliver runtime-typed result) | Yes (comptime) | No | One-sided inequalities & degree <= 3 polynomial provenance tracked by verifier |
| **`Type` & `meta.List<Type>`** | Yes | **No** (stays in comptime) | Yes (comptime) | **No** | Normal-form heads (`Tuple`, `Identity<T>`) never expanded; cannot cross to runtime even inside structs/enums |
| **`Tuple<...>` / Anonymous records** | Yes (if all fields valid) | Yes (if all fields freezable) | Yes | Yes (if all fields runtime-valid) | Preserves bound `Tuple` NF head; anonymous records preserve field names & order |
| **Nominal `struct` / `enum` / `newtype`** | Yes (if fields valid & no `*T`) | Yes (if fields freezable) | Yes | Yes (if fields runtime-valid) | Preserves full nominal identity & value-index domains; cannot hide pointers or disallowed callbacks |
| **Capture-free `comptime fn`** | Yes | **No** | Yes (as identity/body) | **No** | Preserves declaration identity + instance args or checked body; stage-checked on call |
| **Owned-capture `%{...} comptime fn`** | Yes (if acyclic & valid captures) | **No** | Yes (owned snapshot) | **No** | Shared node identity within single invocation/snapshot; fresh snapshot per independent `const`; cycles rejected |
| **Runtime `fn(...)` / static trait method identity** | Yes (as declaration identity only) | Callable inside returned quote | Yes (as identity) | Call stays in quote body | Cannot invoke in comptime; all value-clause domains checked even if absent from ordinary signature |
| **Active comptime `self` value reference** | Receiver slot only | **No** | **No** | **No** | Updates caller `ComptimeSlots` synchronously; cannot escape via captures, returns, or constants |
| **Runtime pointer (`*T`, `.ref`, `.*`)** | **Rejected** | **Rejected** | **Rejected** (external live ptrs) | Valid inside runtime quote body / `Ψ` | Valid as `*self` on runtime `quote fn` methods; never permitted in comptime evaluation |
| **Expression code (`< Ψ \|- T >`)** | Yes (as `CodeInput`, not data) | Spliced via `~<...>` | Yes (unconditional) | N/A (meta-level code) | No structural pattern destructuring; aliases share witness; `var` aliases independent |
| **Unsafe expression code (`unsafe < Ψ \|- T >`)** | Yes (as `CodeInput`) | Spliced only in `unsafe` site | Yes (unconditional) | Requires `unsafe` splice site | `unsafe` propagates outward if spliced into another quotation |
| **Pattern code (`< T -\| Ψ >`)** | Partial (local + basic positional data-param generators) | Spliced via pattern `~<...>` | Yes (explicit interface/alias) | Exports `Ψ` on match | See [Patterns and Quoted Arms](patterns-and-arms.md) |
| **`quote fn` template** | **No** (not first-class value) | Expanded directly at call sites | **No** | **No** | Cannot escape as runtime function pointer; zero runtime entry |

#### 3. Control-Flow, Single-Hole, and Resource-Cleanup Interaction Matrix

| Construct | Target of `return` | Target of `break` / `continue` | Target of `resume` | Counts Toward Single-Hole Rule? | Resource Cleanup Boundary |
|---|---|---|---|---|---|
| **Ordinary `'(...)` expression quote** | Rejected if unclosed (`DR-0019`) | Rejected if unclosed (`DR-0019`) | Rejected if unclosed (`DR-0019`) | Outer quote owns max 1 hole (splice or `quote fn` call) | Cleaned up at spliced runtime scope; `!E` and `#Eff` stay in result type `R` |
| **`quote fn` template body** | Completes that `quote fn` application only (private return enum) | Targets loop inside `quote fn` body | Targets handler inside `quote fn` body (or caller handler if effect propagates) | Each `quote fn` body enforces max 1 hole independently | Unreturned locals & unused args cleaned up inside application; returned owner moves to caller; staged `comptime` binder keeps distinct scope |
| **Closure inside `quote fn` body** | Targets closure itself | Targets loop inside closure | Targets handler inside closure | Closure body checked inside enclosing quote | Closure retains its own `return`, positions, and affine resource obligations |
| **Generator `match` / `when` / `while` / `inline for`** | Exits enclosing `comptime fn` generator with code value | Targets enclosing generator loop (with optional label) | N/A (comptime generators are effect-free) | N/A (generator body constructs quotes; each quote enforces single-hole) | Atomic rollback of `ComptimeSlots` on failure/budget exhaustion |
| **Caller `direct` effect handler over `quote fn`** | Exits caller installing the handler | Targets caller loop | Resumes suspended `quote fn` computation | Handler sits in caller; `quote fn` call sits in handled expr | Handler locals -> moved payload -> expanded `quote fn` locals -> caller locals (reverse order) |
| **Internal `direct` effect handler inside `quote fn`** | Completes that `quote fn` application | Targets loop inside `quote fn` | Resumes inner handled expr | Same `quote fn` body | Unwinds inner handler before exiting `quote fn` application |

#### 4. Call-Routing, Pre-Inspection, Defaults, and Coherence Interaction Matrix

| Feature Combination | Exact Evaluation Order | Type / Value Evidence Flow | Key Rejection Conditions |
|---|---|---|---|
| **`lambda` callback + `post do` + variadic pack + `implicit`** | Trailing `do` routed to `lambda` slot first; remaining args & named `implicit` evaluate once in source order; missing defaults follow in declaration order | Later inherent literals / producers / spreads supply parameter types to earlier `lambda`; body infers return type | Multiple `lambda` slots (ambiguous `do`); out-of-bounds `_k`; runtime call in comptime callback; missing/duplicate `implicit` |
| **Direct variadic collection (`...items`) + interleaved named code args** | Every positional element, spread, and named code arg evaluates once in exact source order before pack assembly | Each checked element immediately updates call candidate for subsequent elements & clause defaults | Multiple unknown-width spreads; open variadic without unique width; writing element type instead of whole-pack type |
| **Named full-packet tuple literal `.items = (a, b)` vs. `.items = packet()`** | Tuple literal fields evaluate in source order; `packet()` evaluates once as whole expression | Literal enables element-by-element checking without extra wrapper; `packet()` keeps whole-expression boundary | Double-wrapping confusion; runtime producer behind `...` |
| **Extended property call `gen { k: v }` + positional/code args** | All properties, positional args, spreads, and code args evaluate once in exact source order (no hoisting) | Reads already-known or inherent types of properties to build anonymous-record schema | Duplicate property name; zero or multiple ambiguous record collectors; executing generator property call at runtime |
| **Dependent clause defaults (`where T, .flag: bool = f(T), .U: Type = g(flag)`)** | Explicit clause args first; defaults wait for prerequisite `Type`/value clauses, then run in declaration order before checking dependent args | Once `T` arrives (from args or target code interface), chain resolves `flag` and `U` to type-check numeric literals & quotes | Out-of-range literal cannot override derived `U`; circular/unresolvable defaults; runtime calls in overridden defaults |
| **Open-record `impl` headers (`impl Build<(settings { tag: true, enabled: flag })>`)** | Abstract-value host runs forward record assembly preserving `(decl_id, domain)` of `flag` | Coherence compares fixed fields (`tag: true` vs. `false`); lookup infers `flag` and checks multi-position consistency | Observing `flag` via `if`/comparison (`AbstractValueUnresolved`); overlapping unknown fields on same subject; inconsistent multi-position bindings |

---

### End-to-End Worked Walkthroughs

The following three end-to-end walkthroughs trace how multiple CMTT mechanisms—value-indexed traits, `self` value-reference state frames, `'old` entry snapshots, `'tuple_enumerate`, hygienic splicing, `quote fn` templates, `inline effect` elimination, and static pre-inspection—compose across all eight compiler phases.

#### Walkthrough A: Value-Indexed Trait Generator with `self` Mutation, `'old`, `'tuple_enumerate`, and Hygienic Splicing

```flurry
struct PipelineState {
    steps_applied: u8,
    inverted: bool,
}

trait StepEmitter where allow_invert: bool {
    comptime fn emit_chain(
        self,
        steps: Tuple<bool, bool, bool>,
        base: < input: bool |- bool >,
    ) -> < input: bool |- bool >
        where ensures self.steps_applied == self'old.steps_applied + 3;
}

impl StepEmitter<true> for PipelineState {
    comptime fn emit_chain(
        self,
        steps: Tuple<bool, bool, bool>,
        base: < input: bool |- bool >,
    ) -> < input: bool |- bool >
        where ensures self.steps_applied == self'old.steps_applied + 3 {
        var acc = base;
        inline for toggle in steps'tuple_enumerate {
            self.steps_applied += 1;
            if toggle {
                self.inverted = not self.inverted;
                const prev = acc;
                acc = '(not ~<prev>);
            }
        }
        acc
    }
}

impl StepEmitter<false> for PipelineState {
    comptime fn emit_chain(
        self,
        steps: Tuple<bool, bool, bool>,
        base: < input: bool |- bool >,
    ) -> < input: bool |- bool >
        where ensures self.steps_applied == self'old.steps_applied + 3 {
        inline for _ in steps'tuple_enumerate {
            self.steps_applied += 1;
        }
        base
    }
}

fn evaluate_pipeline(signal: bool) -> bool {
    const start: < input: bool |- bool > = '(input);
    const built = do {
        var state = PipelineState { steps_applied: 0, inverted: false };
        let chain = state.as(StepEmitter<true>).emit_chain((true, false, true), start);
        if state.steps_applied == 3 and not state.inverted {
            chain
        } else {
            '(not ~<chain>)
        }
    };
    let signal = false;
    ~[input = signal]<built>
}
```

Phase-by-phase compiler trace of `evaluate_pipeline(true)`:

1. **Phase 1 (Parsing):** Parses `< input: bool |- bool >`, `'(input)`, `'(not ~<prev>)`, `'(not ~<chain>)`, and `~[input = signal]<built>`. Confirms every quotation contains at most one splice hole (`~<prev>` in the loop quote; `~<chain>` in the `else` quote).
2. **Phase 2 (Definition-Site Elaboration & Coherence):**
   - Verifies that `impl StepEmitter<true>` and `impl StepEmitter<false>` for `PipelineState` are provably disjoint by completed scalar value indices (`true` vs. `false`), without sending value equations to PTC.
   - Checks both `impl` bodies and their `ensures` postconditions against `StepEmitter`'s `MethodSignature` (data vs. code `CodeInput` categories, `< input: bool |- bool >` context compatibility, and program-contract compatibility).
   - Verifies that `self` uses comptime value-reference semantics (no `*self`, `.ref`, or `.*`) and that both branches of `if state.steps_applied == 3 and not state.inverted` produce the identical contextual interface `< input: bool |- bool >`.
3. **Phase 3 (Pre-Inspection & Dispatch Selection):** Inside `evaluate_pipeline`, `state.as(StepEmitter<true>)` selects `impl StepEmitter<true> for PipelineState`, binds parent trait value `allow_invert = true` in an invocation-local environment, and verifies `start` carries `ExpressionCodeInterface` `< input: bool |- bool >`.
4. **Phase 4 (Comptime Invocation & `ComptimeSlots`):**
   - Allocates `state` in `ComptimeSlots` (`steps_applied = 0`, `inverted = false`).
   - Evaluates the receiver `state` once and captures an entry snapshot `self'old` (`steps_applied = 0`, `inverted = false`), charging the invocation budget.
   - Evaluates `steps = (true, false, true)` once and unrolls `inline for toggle in steps'tuple_enumerate`:
     - Iteration 0 (`toggle = true`): `self.steps_applied` becomes `1`, `self.inverted` becomes `true`, `acc` becomes `'(not input)`.
     - Iteration 1 (`toggle = false`): `self.steps_applied` becomes `2`, `self.inverted` stays `true`, `acc` stays `'(not input)`.
     - Iteration 2 (`toggle = true`): `self.steps_applied` becomes `3`, `self.inverted` becomes `false`, `acc` becomes `'(not (not input))`.
   - Verifies public `ensures self.steps_applied == self'old.steps_applied + 3` (`3 == 0 + 3`), succeeding and writing `state` back to the caller slot.
   - In the caller `do` block, `state.steps_applied == 3 and not state.inverted` is `true`, so `built` binds to `'(not (not input))` with open port `input: bool`.
5. **Phase 5 (Hygienic Splicing):**
   - Notice that `let signal = false;` directly precedes `~[input = signal]<built>`. Because `~[input = signal]<built>` explicitly references the lexical binding `signal` in scope at the **splice site**, `input` binds to the shadowing local `signal = false` (producing `not (not false)` -> `false`).
   - By contrast, if `start` had captured the original parameter `signal` **before** `let signal = false;` via `const start = '(signal);` (fixed capture, closed interface `<|- bool>`), then `~<built>` would retain the original parameter binding `true` regardless of the later `let signal = false;` shadowing declaration!
6. **Phases 7–8 (IIR & Codegen):** All `ComptimeSlots`, `StepEmitter` generator methods, and `PipelineState` compile-time data disappear completely from the runtime binary. Only the pure runtime boolean expression `not (not signal)` remains.

---

#### Walkthrough B: Staged Trait `quote fn` with `inline effect`, Contracts, and Deterministic Affine Cleanup

```flurry
trait Retire { fn drop(*self); }

struct Lease { active: bool }
struct StageGuard {}
struct HandlerAudit {}

impl Retire for Lease { fn drop(*self) {} }
impl Retire for StageGuard { fn drop(*self) {} }
impl Retire for HandlerAudit { fn drop(*self) {} }

inline effect dispatch_lease(lease: T) -> bool where T;

trait LeaseRunner {
    quote fn run_staged(
        self,
        comptime forward_effect: bool,
        enabled: bool,
        lease: T,
    ) -> #dispatch_lease<T> bool
        where T,
              requires enabled;
}

struct Runner {}

impl LeaseRunner for Runner {
    quote fn run_staged(
        self,
        comptime forward_effect: bool,
        enabled: bool,
        lease: T,
    ) -> #dispatch_lease<T> bool
        where T,
              requires enabled {
        let guard = StageGuard {};
        if forward_effect {
            return dispatch_lease<T>(lease)#;
        }
        false
    }
}

fn execute_runner(flag: bool) -> bool {
    let runner = Runner {};
    runner.as(LeaseRunner).run_staged(true, true, Lease { active: flag })# {
        dispatch_lease<Lease>(held) => do {
            let audit = HandlerAudit {};
            resume held.active;
        },
    }
}
```

Phase-by-phase compiler trace of `execute_runner(true)`:

1. **Phase 2 (Template Storage):** `Runner.as(LeaseRunner).run_staged` is checked and recorded in FCU `quote_templates` (dumped as `(quote-template ...)`), retaining its `comptime forward_effect: bool` staged parameter, type parameter `T`, `requires enabled` precondition inherited from `LeaseRunner`, effect row `#dispatch_lease<T>`, and source origins. No runtime function symbol is emitted for `run_staged`.
2. **Phase 4–5 (Trait Selection, Staged Binding & Hygienic Expansion):**
   - Trait dispatch selects `impl LeaseRunner for Runner` and substitutes `T = Lease`.
   - The shared staged binder freezes `forward_effect = true` and removes `forward_effect` from runtime slots while maintaining a distinct outer cleanup scope for the staged binding.
   - Ordinary arguments evaluate once in strict source order: first receiver `runner`, then `enabled`, then `Lease { active: flag }` (inside the caller's effect environment).
   - `(require-predicate enabled)` checks `enabled` after argument preparation and before entering the expanded body.
   - Inside the expanded body, `return dispatch_lease<Lease>(lease)#;` targets only `run_staged`'s private compiler-origin return enum (`DR-0019`), preserving a clean logical return boundary.
3. **Phase 6 (Post-Expansion `inline effect` Elimination):**
   - Because `dispatch_lease` is declared `inline effect` and `run_staged`'s body is now concrete after staged binding and expansion, materialization runs closed-direct-handler elimination.
   - The handler installation and `dispatch_lease<Lease>(lease)#` request are eliminated into direct control flow while preserving exact ownership transfer and cleanup scopes.
4. **Phase 7 (Ownership & Reverse-Order Cleanup Verification):**
   - **Normal `resume held.active;` path:** `Lease` moves into the handler (`held`), `audit` is constructed, `held.active` (`true`) is delivered back to `run_staged`, and cleanup runs in exact reverse lifetime order: `HandlerAudit` -> `Lease` -> `StageGuard` -> `Runner`.
   - **Early `return held.active;` inside handler:** Exits `execute_runner` directly while still unwinding `HandlerAudit` -> `Lease` -> `StageGuard` -> `Runner` with zero double-drops.
   - **Alternate call with `forward_effect = false`:** `Lease { active: flag }` still evaluates once as an ordinary argument, is never moved into the handler, creates no `HandlerAudit`, and unwinds in order `StageGuard` -> `Lease` -> `Runner`.
   - **Precondition failure (`enabled == false`):** Fails at `(require-predicate enabled)` before constructing `StageGuard` or `HandlerAudit`, cleaning up only the already-prepared `Lease` and `Runner`.

---

#### Walkthrough C: Static Type Pre-Inspection, Dependent Default Chain, and Partial Variadic Evidence

```flurry
comptime fn is_char(kind: Type) -> bool { kind == char }

comptime fn ByteOrWord(wide: bool) -> Type {
    if wide { u16 } else { u8 }
}

comptime fn build_checked(
    lambda check_num: comptime fn(U) -> bool,
    ...items: Tuple<T, U>,
) -> <|- Tuple<T, U>>
    where T,
          .wide: bool = is_char(T),
          .U: Type = ByteOrWord(wide) {
    let (tag, num) = items;
    let ok = check_num(num);
    if ok { '((tag, num)) } else { '((tag, num)) }
}

fn verify_narrow_and_wide() -> Tuple<Tuple<bool, u8>, Tuple<char, u16>> {
    const narrow = build_checked(_0 == 200, true, 200);
    const wide = build_checked(_0 == 500, 'a', 500);
    (~<narrow>, ~<wide>)
}
```

Deterministic type-evidence resolution trace (with zero out-of-order execution):

1. **For `build_checked(_0 == 200, true, 200)`:**
   - Pre-inspection sees the partial variadic slot `Tuple<T, U>` paired with `(true, 200)`.
   - `true` has inherent type `bool`, establishing `T = bool` while leaving `200` un-defaulted (never assuming `Integer`).
   - With `T = bool` ready, the dependent clause default chain executes in declaration order: `.wide = is_char(bool) = false`, then `.U = ByteOrWord(false) = u8`.
   - Now `U = u8` supplies the parameter type `u8` to the earlier tactic lambda `_0 == 200` (checking `200` as `u8`) **and** supplies the target type `u8` to the second variadic element `200`.
   - All arguments evaluate once in source order, and `~<narrow>` yields `(true, 200u8)`.
2. **For `build_checked(_0 == 500, 'a', 500)`:**
   - `'a'` establishes `T = char`; the default chain resolves `.wide = true` and `.U = u16`; both `_0 == 500` and `500` check cleanly against `u16`.
3. **If `build_checked(_0 == 256, true, 256)` were written:**
   - `T = bool` fixes `U = u8`; checking `256` against `u8` is **rejected** immediately rather than overriding the default chain to widen `U`.

---

### Consolidated Diagnostic and Rejection Quick-Reference

The five reference tables below map every major CMTT rejection condition to the exact specification rule violated, the phase in which `luna` reports it, and the valid Flurry pattern that satisfies the contract.

#### 1. Context, Hygiene, Re-Annotation, and Single-Hole Diagnostics

| Rejected Pattern / Symptom | Violated Invariant | Phase Caught | Valid Alternative |
|---|---|---|---|
| Splicing `< x: T \|- R >` with `~<code>` when `x` is not in scope | Unbound open context port | Splice checking | Supply explicit substitution `~[x = local]<code>` |
| Re-annotating fixed capture `'(flag)` as `< x: bool \|- bool >` | Fixed runtime dependencies cannot be promoted into free substitutable ports | Elaboration / re-annotation | Explicitly expose the port at quotation time: `'[x = flag](flag)` |
| Two `~<...>` splices inside one `'(...)` body | Single-hole rule (at most one hole per quotation) | Definition-site elaboration | Sequence single-hole quotes via intermediate bindings or a generator loop |
| Explicit `~<...>` plus a `quote fn` call in the same `'(...)` or `quote fn` body | Single-hole rule counts both explicit splices and runtime `quote fn` applications | Definition-site elaboration | Move one hole into a separate quotation or expand in an ordinary runtime `fn` body |
| Unclosed `return`, `break`, `continue`, or `resume` inside `'(...)` | Closed control boundary (`DR-0019`) | Definition-site elaboration | Keep loop/closure control closed inside the quote, or use `!E`/`#Eff` in result type `R` |
| Splicing `unsafe < Ψ \|- R >` inside a safe runtime function | Safety-tier propagation on contextual code types | Splice checking | Splice inside an `unsafe` block/function or an enclosing `unsafe < ... >` quotation |
| Destructuring `< Ψ \|- T >` with tuple/struct patterns (`const (inner) = '(x);`) | No structural pattern destructuring or AST reflection on code values | Elaboration | Use whole-value bindings, `_` discards, `as` aliases, or guarded whole-code `let` |
| Reassigning a `let` or local `const` code alias (`const a as b = '(true); a = '(false);`) | Only `var` bindings are reassignable | Elaboration | Declare `var first as second = '(true);` inside a generator |
| Branch mismatch in generator (`if c { '(x) } else { '(true) }` with conflicting contexts) | Unified context-interface checking across all branches | Definition-site elaboration | Align context interfaces across every branch (even in uncalled generators) |
| Substituting a binding of mismatched value index (`Flag<false>` into `x: Flag<true>`) | Context ports preserve full value-indexed nominal identity | Splice checking | Supply a runtime binding whose indexed type matches the port exactly |
| Writing `Type` or `< Ψ \|- T >` inside runtime context `Ψ` | `Ψ` holds runtime bindings exclusively | Elaboration | Pass `Type` and code values via comptime parameters or `where` clauses |
| Splicing the same `Once` owner twice (`~[t = a]<c> + ~[t = a]<c>`) | Code sharing never duplicates affine runtime resources | Post-splice move checking | Splice with distinct owners or borrow/copy where `Copy` is available |

#### 2. Stage-Crossing, Comptime Pointers, Closures, and Data-Freezing Diagnostics

| Rejected Pattern / Symptom | Violated Invariant | Phase Caught | Valid Alternative |
|---|---|---|---|
| Calling a runtime `fn` directly inside a `comptime fn` (even non-`pure`) | Stage isolation (omitting `pure` does not open runtime calls) | Definition-site elaboration | Pass runtime `fn` by declaration identity and emit its call inside `'(...)` |
| Passing a runtime variable as a comptime data arg or `self` receiver | Runtime values cannot cross backward into comptime | Call-site elaboration | Pass runtime values as quoted context ports (`< x: T \|- R >`) |
| Reading a quoted runtime port `x` inside generator data logic (`if x { ... }`) | Quoted runtime bindings represent binding identity, not readable comptime values | Definition-site elaboration | Keep runtime branching inside `'(if x { ... } else { ... })` |
| Declaring `*self` on a `comptime fn` method, or using `.ref` / `.*` in comptime | Comptime has no source-level pointer types | Definition-site elaboration | Use `comptime fn method(self)` value-reference semantics and `var` bindings |
| Passing a struct containing `*T` into generator data or freezing it | Runtime pointer fields cannot enter comptime data or freeze into constants | Data domain / freeze check | Keep pointers inside runtime code or runtime quote bodies |
| Returning `Type` or a struct holding `Type` across a runtime interface | `Type` stays strictly in comptime | Freeze / interface check | Compute runtime-compatible data (`bool`, integers, etc.) before quoting |
| Passing a capturing closure `\|x\| x and flag` to capture-free `comptime fn(bool) -> bool` | Closures with environments must declare `%{...}` explicitly | Type checking | Declare `%{flag: bool} comptime fn(bool) -> bool` |
| Capturing a cyclic closure graph or escaping an active `self` value reference | Cyclic capture graphs and escaping live value references are rejected by snapshots | Snapshot validation | Keep capture graphs acyclic and return frozen values rather than live slots |
| Hiding a disallowed mutable callback or pointer inside a nested nominal struct field | Snapshot validation traverses nominal wrappers recursively | Snapshot validation | Ensure every nested field in a captured object obeys snapshot boundaries |
| Returning a runtime pointer as a context-free quote result (`< \|- *bool >`) | Active comptime storage cannot escape as a runtime pointer | Stage / freeze checking | Quote a runtime binding from `Ψ` or return by-value frozen data |
| Invoking a captured runtime function inside a comptime selector closure | Capturing a runtime function identity never elevates it to comptime | Definition-site elaboration | Return the function identity from the selector and emit the call inside `'(...)` |
| Treating a generator or contextual consumer method as an ordinary `fn` value | `MethodSignature` forbids erasing contextual code parameters | Elaboration | Invoke the generator or contextual method directly at a code-construction site |

#### 3. Type Pre-Inspection, Call-Routing, Defaults, and Variadic/Property Diagnostics

| Rejected Pattern / Symptom | Violated Invariant | Phase Caught | Valid Alternative |
|---|---|---|---|
| Multiple `lambda` parameters with trailing `post do` | Ambiguous trailing `do` target | Call-site routing | Pass explicit lambdas or keep a single `lambda` slot for `post do` |
| Tactic placeholder `_2` when callback takes only 1 parameter | Out-of-bounds placeholder index | Call-site checking | Match placeholder indices (`_0` .. `_(k-1)`) to callback arity |
| Missing or duplicate explicit `.name = value` supply for an `implicit` generator parameter | Automatic ambient `implicit` supply is not yet wired; duplicates forbidden | Call-site routing | Supply each required `implicit` parameter once via `.name = value` |
| Relying on positional arg or `...spread` to fill an `implicit` slot | Positional args and spreads exclude `implicit` slots | Call-site routing | Supply `implicit` parameters explicitly by name |
| Writing element type `bool` on `...items: bool` expecting `(bool, bool)` | Variadic declared type constrains the **entire** collected pack | Type checking | Declare `...items: T where T` or `...items: Tuple<bool, bool>` |
| Multiple unknown-width tuple spreads in one call (`f(...a(), ...b())`) | Pack widths cannot be partitioned arbitrarily | Variadic layout resolution | Provide explicit tuple interfaces or leave at most one unknown spread on a fixed layout |
| Passing a runtime tuple producer behind `...` in a generator call | Spread syntax cannot promote runtime evaluation into comptime | Stage checking | Produce tuple packs with `comptime fn` |
| Duplicate property keys (`configure { a: true, a: false }`) or multiple ambiguous collectors | Extended property calls require unique keys and a unique record collector | Call-site routing | Deduplicate property names and ensure a single qualified collector |
| Executing a generator property call at runtime | Generator property calls are confined to compile-time code-construction sites | Stage checking | Bind the result in a `const` / splice position or use a runtime `quote fn` |
| Expecting an out-of-range numeric literal (`256`) to override derived `U = u8` default chain | Derived clause defaults are fixed and never widened to accommodate invalid literals | Argument checking | Supply an in-range literal or override `.U = u16` explicitly |
| Conflicting value-clause inference (`pair_flags(Flag<true> {}, Flag<false> {})`) | Single value clause cannot bind to two distinct concrete values | Clause inference | Use separate value clauses (`flag_a`, `flag_b`) or matching indices |
| Invalid runtime call hidden inside an overridden default or unselected `inline if` arm | Definition-site checking validates all defaults and all branches unconditionally | Definition-site elaboration | Keep every default expression and branch stage-valid |

#### 4. Generator Control-Flow, Method Dispatch, Value-Index, Coherence, and Abstract-Value Diagnostics

| Rejected Pattern / Symptom | Violated Invariant | Phase Caught | Valid Alternative |
|---|---|---|---|
| Code-producing `when` expression without an `else` arm | Expression-form `when` must be exhaustive | Definition-site elaboration | Add `else => ...` or use statement-form `when` followed by a tail code expression |
| Potentially zero-iteration `while` / empty `inline for` with no fallback return | Control-flow analysis requires every finite exit path to return code | Definition-site elaboration | Provide a fallback code return after the loop |
| `inline for` range exceeding 100,000 iterations or infinite `while` during invocation | Shared construction budget and per-range 100,000 unroll cap | Comptime invocation | Bound loop iterations within compilation budget |
| Reassigning an `inline for` range index or `'tuple_enumerate` element binding | Loop index and element bindings are immutable per iteration | Elaboration | Accumulate changes into an outer `var` binding or via `self` value-reference methods |
| `let ... else { ... }` where `else` falls through without diverging | Refutable `let-else` requires a diverging `else` (`return`, loop jump, or non-termination) | Definition-site elaboration | Return fallback code or jump to an enclosing loop in `else` |
| Out-of-range fixed-width value index (`Lane<256> {}` for `id: u8`, even on zero-field struct) | Concrete value indices never truncate to fit fixed-width domains | Domain checking | Supply an in-range index within `0..=255` |
| Overlapping `impl` blocks on same subject (`impl Build<flag>` + `impl Build<true>` for `Host`) | Conservative coherence assumes unresolved values may intersect | Coherence checking | Disambiguate via distinct nominal subjects or distinct fixed fields in open records |
| Trait `impl` strengthening generator `requires` (`n > 20` vs. trait `count > 10`) or verifier returning `Unknown` | Implementations cannot strengthen public trait preconditions; `Unknown` rejects proof | Definition-site verification | Weaken or match the trait precondition using verifier-supported bounds |
| Calling a supertrait generator method via a subtrait view without implementing the subtrait | Subtrait view must actually hold for the receiver/subject type | Trait lookup | Implement the subtrait or invoke through the parent trait view explicitly |
| Branching (`if flag`), negating (`not flag`), or comparing on an abstract value parameter | Abstract-value interpreter refuses to observe opaque inputs (`AbstractValueUnresolved`) | Abstract-value invocation | Pass abstract values structurally (records/tuples/forward calls) or instantiate concretely |
| Exporting a completed `const` containing a residual abstract value | Residual abstract values cannot escape into finalized constants | Constant export | Materialize constants only from concrete, fully resolved inputs |
| Inverting an opaque normal-form head inside an `impl` header (`impl T for Wrap<tag>`) | Impl inference matches nominal/open-record positions, never opaque NF inversion | `impl` matching / coherence | Index the nominal type or open record directly without wrapping behind an opaque head |
| Failing `ensures self.value and not self'old.value` on `self` value-reference method | Public and inherent postconditions check exit state against independent `'old` entry snapshot | Comptime invocation | Ensure entry preconditions establish the state required by the postcondition |

#### 5. `quote fn`, Effect, Contract, and Cleanup Diagnostics

| Rejected Pattern / Symptom | Violated Invariant | Phase Caught | Valid Alternative |
|---|---|---|---|
| Taking a `quote fn` as a runtime function pointer (`let f: fn(bool) -> bool = choose;`) | `quote fn` templates have zero runtime entries and cannot escape as pointers | Elaboration | Wrap the call inside a runtime closure or ordinary `fn` |
| Declaring `comptime quote fn` or `quote comptime fn` | `quote` (runtime template) and `comptime` (compile-time generator) cannot combine | Parsing / elaboration | Use `comptime fn` returning `< Ψ \|- T >` or `quote fn` with `comptime` parameters |
| Satisfying a trait `quote fn` method with an ordinary non-`quote` `fn` impl | Ordinary `fn` cannot satisfy deterministic template expansion | Trait compatibility | Implement the method as `quote fn` |
| Exceeding recursive `quote fn` expansion budget | Budget exhaustion fails cleanly without falling back to a runtime call | Template expansion | Break recursion with a `comptime` depth bound or use an ordinary runtime `fn` |
| Taking `'old` on a non-`Copy` parameter in a `quote fn` contract | Entry `'old` snapshots require `Copy` on the snapshotted parameter | Contract elaboration | Restrict `'old` snapshots to `Copy` parameters or `Copy` fields |
| Calling a `quote fn` with unsatisfied `requires` or exiting with failing `ensures` | Program contracts remain full proof obligations (never downgraded to `assumes`) | Verification / runtime check | Discharge `requires` at call site and `ensures` on every normal return path |
| Calling an effectful `quote fn` (`-> #read bool`) without a matching handler or in comptime | Effect rows survive expansion and cannot run inside comptime | Effect / stage checking | Handle `#read` at the runtime call site or propagate `#read` in the caller's return type |
| Relying on stale external-store facts after an effect handler runs | External mutable storage facts invalidate across handlers | Program verification | Re-establish external storage invariants after handling the effect |
| Expecting a handler's early `return` to borrow unfinished callee postconditions | Handler early `return` must discharge the enclosing caller's contract directly | Program verification | Prove the enclosing caller's `ensures` from facts valid at the handler's return point |
| Reading a function parameter inside a constant-subject `match` contract and expecting PTC | Deep value dependencies inside patterns classify the predicate in program verification, not PTC | Predicate classification | Use type propositions (`T == U`, `T :- Trait`) for PTC and `requires`/`ensures` for value contracts |

---

### Subtle Edge Cases and Interaction Deep Dives

Even experienced users of metaprogramming systems occasionally encounter subtle interactions where two individually simple rules meet. The ten edge cases below illustrate exact boundary behaviors governed by the normative rules of this chapter.

#### Edge Case 1: Simultaneous Substitution Without Cross-Capture

When a contextual interface declares two or more open ports, splice-time substitution `~[x = y, y = x]<code>` substitutes **all ports simultaneously**, never sequentially from left to right:

```flurry
fn swapped_difference(x: i32, y: i32) -> i32 {
    const diff: < x: i32, y: i32 |- i32 > = '(x - y);
    ~[x = y, y = x]<diff>
}
```

Tracing `swapped_difference(10i32, 3i32)`:

1. `diff`'s interface has two distinct port identities: `port_x: i32` and `port_y: i32`.
2. In `~[x = y, y = x]<diff>`, the left-hand names (`x`, `y`) select `port_x` and `port_y` in `diff`'s interface, while the right-hand names (`y`, `x`) both resolve in the **caller's lexical environment** (`y = 3i32`, `x = 10i32`).
3. Because substitution is simultaneous rather than sequential, binding `port_x -> caller_y` does **not** cause the subsequent entry `y = x` to read `caller_y`. Instead, `port_y` binds cleanly to `caller_x` (`10i32`), so `~[x = y, y = x]<diff>` evaluates `3i32 - 10i32` (`-7i32`).
4. For the same reason, writing `~[x = a, x = b]<diff>` (duplicate target port) is rejected, and omitting a port that does not have a compatible binding of the same name in scope is rejected.

#### Edge Case 2: `let` Field Mutation vs. Whole-Value `var` Rebinding and Frozen Quote Snapshots

Inside a `comptime fn` generator's `ComptimeSlots` frame, `let` and `var` obey Flurry's [binding rules](../resource-management/bindings.md):

- `let` prevents **rebinding the local name** (`s = ...`), **not** mutating fields of a struct value (`s.flag = true`).
- `var` permits both field mutation and whole-value reassignment (`s = ...`), and is required when invoking mutating `self` value-reference methods on the binding.
- Constructing a quotation `'(s.flag)` freezes a **value snapshot** at the exact point the quotation is evaluated; later mutations to `s.flag` never retroactively alter previously constructed quotations.

```flurry
struct Switch { flag: bool }

-- VALID: `let` allows field write; `before` keeps the pre-mutation snapshot.
comptime fn field_mutation_vs_snapshot() -> <|- bool> {
    let s = Switch { flag: false };
    const before = '(not s.flag);
    s.flag = true;
    if s.flag { before } else { '(false) }
}

-- REJECTED: whole-value reassignment requires `var`, not `let`.
comptime fn bad_let_rebind() -> <|- bool> {
    let s = Switch { flag: false };
    s = Switch { flag: true };
    '(s.flag)
}
```

In `field_mutation_vs_snapshot()`, `before` captures `true` (`not false`) before `s.flag = true;` executes, and returning `before` produces `'(true)`—completely unaffected by the subsequent write to `s.flag`. If `s.flag = do { ... };` fails partway through evaluating or freezing the right-hand side, the transactional update frame rolls back all referenced data roots atomically without publishing partial state.

#### Edge Case 3: Empty-Range `inline for` Definition Checking vs. Invocation Non-Execution

For `inline for` over bounded `Integer` ranges, definition-site checking and invocation-time execution maintain a deliberate, strict separation:

- **At definition time:** Even if the range is statically empty (`0..0`) and even if the generator is never called, the compiler type-checks and stage-checks the loop pattern, any `and ... is ...` computations inside the pattern, the guard, and the loop body. A runtime function call hidden inside an empty-range pattern computation is **always rejected**.
- **At invocation time:** When a range evaluates to empty (`count <= 0` or `0..0`), the evaluator executes **zero** iterations—skipping the pattern computation, guard, and loop body entirely. Consequently, a **stage-valid** comptime helper that happens to diverge is never triggered by an empty range.

```flurry
comptime fn spin(n: Integer) -> Integer { spin(n) }

-- VALID: `0..0` is empty at invocation, so `spin` never executes;
-- at definition site, `spin` is a stage-valid `comptime fn`.
comptime fn empty_range_skips_diverging_pattern() -> <|- bool> {
    inline for idx and spin(idx) is _ in 0..0 {
        return '(false);
    }
    '(true)
}

fn runtime_only(n: i64) -> bool { n == 0i64 }

-- REJECTED at definition site even though `0..0` is empty and generator is uncalled:
-- `runtime_only` violates the comptime stage boundary inside the loop pattern.
comptime fn bad_empty_range_runtime_pattern() -> <|- bool> {
    inline for idx and runtime_only(0i64) is _ in 0..0 {
        return '(false);
    }
    '(true)
}
```

Similarly, a non-empty constant range such as `0..1` with a provably true guard and an unconditionally returning body (`inline for index in 0..1 { return '(true); }`) allows omitting the trailing fallback return, whereas `0..count` (unknown bound) or `0..0` (empty bound) always requires a fallback return after the loop.

#### Edge Case 4: Trait `quote fn` Default Parameter Frame Rebinding Under Parameter Renaming

When a trait declares a `quote fn` method with default parameters and an implementation renames its parameters, default expressions **always** evaluate inside the **trait interface's** parameter frame and then bind positionally to the selected implementation's fresh runtime bindings—unaffected by either the implementation's local parameter names or shadowing locals at the call site:

```flurry
fn invert_rt(x: bool) -> bool { not x }

trait Selector {
    quote fn pick(
        first: bool,
        .second: bool = invert_rt(first),
    ) -> bool;
}

struct DefaultSelector {}

impl Selector for DefaultSelector {
    quote fn pick(
        lhs: bool,
        .rhs: bool = lhs,
    ) -> bool {
        lhs and not rhs
    }
}

fn check_rebind() -> bool {
    let first = false;
    DefaultSelector.as(Selector).pick(true)
}
```

Step-by-step evaluation of `check_rebind()`:

1. Explicit argument `true` evaluates once and binds to the interface's parameter 0 (`first = true`). The caller's shadowing local `let first = false;` is completely invisible to the trait's default expression.
2. Because `.second` was omitted, the trait interface's default `invert_rt(first)` evaluates once using `first = true`, yielding `false`. Notice that `DefaultSelector`'s own default `.rhs = lhs` is **not** used when calling through `Selector`.
3. Positional binding maps `(true, false)` onto fresh identities `(lhs = true, rhs = false)` in `DefaultSelector.pick`'s expanded body.
4. `lhs and not rhs` evaluates `true and not false`, returning `true` with zero runtime method call.

#### Edge Case 5: Overridden Diverging Defaults vs. Stage-Invalid Overridden Defaults

Explicitly overriding an optional parameter or optional `Type`/value clause skips executing the default expression at invocation time, **even if the default expression would diverge**. However, overriding a default **never** exempts it from definition-site type and stage checking:

```flurry
comptime fn diverge_bool() -> bool { diverge_bool() }

comptime fn guarded_default(.flag: bool = diverge_bool()) -> <|- bool> {
    '(flag)
}

-- VALID: overriding `.flag = true` skips `diverge_bool()` completely.
fn overridden_ok() -> bool {
    const code = guarded_default(.flag = true);
    ~<code>
}

-- REJECTED at invocation: omitting `.flag` evaluates `diverge_bool()` and exhausts budget.
fn omitted_diverges() -> bool {
    const code = guarded_default();
    ~<code>
}

fn runtime_flag() -> bool { true }

-- REJECTED at definition site even if every caller overrides `.flag = true`:
-- the default expression illegally calls a runtime function in comptime.
comptime fn bad_overridden_stage(.flag: bool = runtime_flag()) -> <|- bool> {
    '(flag)
}
```

The identical rule holds for named `Type` defaults (`where T, .U: Type = DivergingTypeFn(T)`) and generator value-clause defaults (`where .inverted: bool = diverge_bool()`): explicit overrides skip execution while preserving unconditional definition-site validation.

#### Edge Case 6: `BitVec` Compound Writeback Preserving Disjoint Right-Hand-Side Mutations

Inside a generator's `ComptimeSlots` frame, `BitVec` index, slice, and nested-slice compound assignments follow a strict four-step transactional sequence:

1. **Single source-order preparation.** The target `BitVec` place and all index/slice selectors evaluate once in source order (dynamic indices undergo bounds checking).
2. **Old slice read.** The targeted bit-slice is read from the prepared place.
3. **RHS & operator protocol evaluation.** The right-hand side executes in the same transactional update frame—meaning any writes the right-hand side performs to **other, disjoint bits** of the same `BitVec` object are recorded in the frame. The selected compound operator protocol then executes at comptime on the old slice and RHS value (`BitVec` does **not** automatically inherit `Integer` arithmetic unless the chosen operator protocol supports comptime execution).
4. **Targeted writeback & atomic commit.** Only the selected bit-slice is written back to the prepared target place, **preserving** any disjoint bit mutations performed during Step 3. All modified data roots freeze and commit atomically—or roll back entirely if bounds checking, operator evaluation, or freezing fails.

No `.ref` address or `.*` dereference is formed at any point during `BitVec` compound writeback, and no active value reference can escape into a quotation or frozen constant.

#### Edge Case 7: Conservative Schema-Snapshot Invalidation vs. Independent `Type` Bindings

When a generator stores `Type` values inside a local struct schema (`let schema = Description { word: u8, flag: bool };`), remember that `let` still permits field mutation (`schema.word = u16;`). Because `luna` does not yet perform fine-grained alias/place invalidation analysis for schema snapshots, any call, field write, or place mutation conservatively drops the schema object's cached field-type snapshot—whereas an **already-extracted immutable `Type` binding** (`let Word = schema.word;`) keeps its static `Type` identity unconditionally:

```flurry
struct Description { word: Type, flag: Type }

comptime fn noop() {}

-- VALID: `Word` is extracted into an independent immutable `Type` binding before `noop()`.
comptime fn extracted_before_call() -> <|- bool> {
    let schema = Description { word: u8, flag: bool };
    let Word = schema.word;
    noop();
    let value: Word = 17;
    '(value == 17)
}

-- CONSERVATIVELY REJECTED: `noop()` discards `schema`'s cached field-type snapshot
-- because `schema`'s fields are mutable under `let` and precise alias tracking is not yet active.
comptime fn projected_after_call() -> <|- bool> {
    let schema = Description { word: u8, flag: bool };
    noop();
    let Word = schema.word;
    let value: Word = 17;
    '(value == 17)
}
```

When writing comptime generators that combine schema structs with helper calls, extract needed `Type` fields into immutable local `Type` bindings (or destructure them via `let {word: Word, flag: Flag} = schema;`) **before** invoking helper functions or mutating state. Normal-form type heads (such as `Identity<Word>` or `Tuple<.Es = fields>`) remain unexpanded across both binding extraction and subsequent annotations.

#### Edge Case 8: Owned-Capture Closure Sharing Within an Invocation vs. Independent `const` Snapshots

A comptime closure with an owned capture environment (`%{flag: bool} comptime fn() -> bool`) preserves **shared node identity** whenever it is forwarded between generators or referenced twice inside the same generation invocation or aggregate—while establishing a **fresh, isolated snapshot boundary** whenever materialized independently into separate `const` bindings:

```flurry
typealias Counter = %{hits: u8} comptime fn() -> u8;

comptime fn make_counter() -> Counter {
    var hits: u8 = 0;
    || {
        hits += 1;
        hits
    }
}

comptime fn step_once(c: Counter) -> u8 { c() }

comptime fn share_across_helpers(c: Counter) -> <|- Tuple<u8, u8>> {
    let first = step_once(c);
    let second = step_once(c);
    '((first, second))
}

fn shared_vs_independent() -> bool {
    -- Within one invocation, forwarding `c` shares the same closure node: (1, 2).
    const same_node = share_across_helpers(make_counter());

    -- Two independent constant materializations start from separate snapshots.
    const snap_a = do { let c = make_counter(); let v = c(); '(v) };
    const snap_b = do { let c = make_counter(); let v = c(); '(v) };

    let (first, second) = ~<same_node>;
    first == 1 and second == 2 and ~<snap_a> == 1 and ~<snap_b> == 1
}
```

Key sharing invariants demonstrated here:

1. Forwarding `c` into `step_once(c)` twice does **not** re-snapshot `c` on each call boundary and discard the increment; both calls mutate the same closure node (`first == 1`, `second == 2`).
2. Storing two references to the same closure inside a tuple or struct within a single snapshot likewise shares the underlying closure node.
3. Separate constant materializations (`snap_a` and `snap_b`) never share mutable state.
4. Any cyclic capture graph or escaping active `self` value reference inside a capture environment is rejected unconditionally by snapshot validation.

#### Edge Case 9: Associated Scalar Identity Across Value-Indexed Trait Views

When a generator method contract observes an associated scalar constant through a trait view (`Holder<enabled>.as(Flags<enabled>).flag`), the trait's instantiation argument (`enabled`) is part of the observation identity:

- Facts established for `Holder<true>.as(Flags<true>).flag` **never** bleed into `Holder<false>.as(Flags<false>).flag`.
- Switching the trait view at a call site from `Builder<true>` to `Builder<false>` re-evaluates the precondition against `Flags<false>.flag` (`false`) and rejects the call before the generator body runs.
- An implementation may rename its data parameters and contextual code ports freely without breaking compatibility, provided it adds no precondition unprovable from the public trait contract.
- Checking these compile-time preconditions and postconditions never equates two returned code values and never injects extra runtime assumptions into the generated program.

#### Edge Case 10: Normal-Form `Tuple<.Es = fields>` Integrity vs. Type-List Spreads

In both pre-inspection and generator bodies, `Tuple` is a normal-form head receiving a single `meta.List<Type>` comptime value (`pub const Tuple: pure comptime fn<...Es: meta.List<Type>> -> Type = .Tuple'builtin;`):

1. **Prefer named full-list assignment when a list already exists.** Writing `let Product = Tuple<.Es = fields>;` passes the completed immutable `meta.List<Type>` directly rather than unpacking and re-collecting via `Tuple<...fields>`.
2. **Normal-form head never expands.** `Tuple<bool, char>` retains its `Tuple` normal-form head with a `TypeListValue` argument; neither pre-inspection, trait compatibility, nor data freezing ever expands a normal-form head to equate it with its body's return type.
3. **Empty type lists vs. empty tuple loops.** Passing an empty `meta.List<Type>` (`[]`) into `Tuple<.Es = empty_fields>` constructs the empty tuple type cleanly at definition and generation time; empty-tuple `inline for ... in values'tuple_enumerate` still checks the loop pattern, guard, and body once against an abstract element type without unrolling any iterations.

---

### Design Invariants Summary for Library and Compiler Authors

When designing new Flurry libraries or extending `luna`'s CMTT implementation, ten core architectural invariants hold across every stage and feature:

1. **Explicit interfaces over untyped syntax.** Every quoted fragment declares or infers its exact runtime context (`< Ψ |- T >` or `< T -| Ψ >`); runtime bindings never capture or shadow by textual accident.
2. **Strict two-stage separation.** Quotations live exclusively in `comptime`; runtime binaries contain zero code objects and zero `quote fn` entries.
3. **Definition-site soundness.** Uncalled generators, unselected branches, empty `inline for` loops, overridden defaults, and uncalled `quote fn` templates are all fully type-, stage-, contract-, and single-hole-checked at definition time.
4. **No comptime pointers.** Compile-time mutation uses `var` bindings, nested field paths, and `self` value-reference methods in `ComptimeSlots`; `.ref`, `.*`, and `*self` belong strictly to runtime code and runtime `quote fn` bodies.
5. **Pre-inspection without side effects.** Static type pre-inspection extracts already-available evidence without calling producers, selecting branches, defaulting numeric literals, or expanding normal-form heads.
6. **Normal-form head integrity.** User-defined and built-in normal-form heads (including `Tuple`) never expand during type checking, pre-inspection, trait compatibility, or data freezing.
7. **PTC vs. program-verification separation.** Type equalities and trait bounds live in PTC; `requires`, `ensures`, `'old`, arbitrary-precision integer inequalities, polynomial provenance, and structural `match` predicates live in the program-verification layer.
8. **Closed control boundaries (`DR-0019`).** Neither `'(...)` nor `quote fn` permits unclosed control transfers to hijack the caller; error rows (`!E`) and effect rows (`#Eff`) remain explicitly typed in the result.
9. **Code sharing never duplicates resources.** Spliced programs obey Flurry's full `Once` move semantics and deterministic reverse-order `Drop` scheduling across normal completion, `resume`, early handler `return`, and contract failures.
10. **Budgeted, atomic compilation.** Generator loops, snapshot copies, interface substitutions, and recursive template expansions all share explicit compilation budgets and roll back atomically on failure without publishing half-formed IR or falling back to unsound runtime paths.
