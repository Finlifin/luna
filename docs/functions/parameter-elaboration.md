# Parameter Elaboration

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/functions/parameter-elaboration.md)

## Introduction

Beyond declaring parameter types and evaluation stages, Flurry parameters can also specify **how call-site source syntax is interpreted** before ordinary type checking and call preparation finish. A `lambda` parameter marker carves out a clear syntactic boundary for shorthand closures (`tactic lambda` and trailing `post do` routing), while an `implicit` parameter declares that an omitted input must be supplied by an elaboration protocol rather than written manually at every call site.

Parameter elaboration bridges surface call syntax and the callee's formal parameter interface. Once elaboration attaches each syntactic argument, shorthand closure, attribute bag, or protocol-supplied expression to its parameter slot, the resulting computation remains governed by Flurry's ordinary type, stage, ownership, and contract rules—elaboration never grants an exemption from static safety.

## Syntax

The surface grammar for parameter roles and call-site shorthand forms is:

~~~text
lambda_param -> lambda parameter
implicit_param -> implicit parameter
quote_param -> quote parameter
catch_param -> catch parameter
post_lambda -> expr do (lambda | block | expr)
named_arg -> .id = expr
lambda -> |anchored_parameter*| (-> expr)? expr
~~~

A **`tactic lambda`** uses indexed placeholders `_0`, `_1`, `_2`, ... directly inside an argument position whose target parameter carries the `lambda` marker. Placeholder indices are zero-based and refer to the positional parameters of the closure expected by that slot.

### Parameter Role Overview

| Parameter Role | Surface Syntax | Primary Responsibility | Stage Interaction |
|---|---|---|---|
| `lambda` | `lambda f: fn(...) -> R` | Designates preferred `post do` target and enables `tactic lambda` placeholders (`_0`, `_1`, ...) | Syntactic role only; not a new stage |
| `implicit` | `implicit x: T` | Supplies omitted inputs via elaboration protocol; bypassable via explicit `.x = expr` | Combines with `comptime` or `quote` while preserving slot stage |
| `quote` | `quote body: ...` | Receives unevaluated/contextual code rather than an already-evaluated runtime value | Code-level stage; see [Inline and Quote Functions](inline-and-quote.md) |
| `catch` | `catch k: builtin.Continuation` | Binds a delimited continuation in an effect-handling entry | Governed by handler/effect contracts, not ordinary closure rules |
| Trailing `post do` | `call(args) do ...` | Routes a trailing lambda, block, or expression to `lambda`-marked or final anchored slot | Routing only; target type dictates closure vs. code semantics |

## Formal Definition

### Lambda Markers and `post do`

A trailing `post do` clause attaches an additional argument outside the main argument list using a deterministic two-step routing rule:

1. **Marked target first**: If the callee signature declares a parameter with the `lambda` marker, `post do` routes to that marked parameter (even if other parameters follow it in the signature).
2. **Final anchored fallback**: If no parameter carries the `lambda` marker, `post do` routes to the **last anchored parameter** of the signature.

Routing is strictly unambiguous and non-destructive. The compiler rejects a `post do` call whenever:
- No eligible target parameter exists;
- Multiple viable targets exist (ambiguity); or
- The resolved target parameter has already been supplied positionally or by name (duplicate supply)—`post do` never silently overwrites an earlier argument.

Crucially, **routing only decides slot assignment**. The target parameter's actual type still determines whether the trailing body elaborates into a runtime closure, a generic callback, or a code value. Furthermore, merely being reachable by `post do` as the last anchored parameter does **not** grant a parameter the `lambda` marker required for `tactic lambda` placeholders.

The `lambda` keyword denotes a **syntactic parameter role**, not a new execution stage:
- A `lambda`-marked parameter continues to accept ordinary function values and explicit `|...|` lambdas alongside `tactic lambda` expressions and `post do`.
- When a call supplies a closure to a `lambda`-marked slot, **creating the closure environment** happens during argument preparation, whereas **executing the closure body** happens only when the callee actually invokes the callback.

| Call-Site Form | How Boundary Is Determined | When Closure/Code Body Executes |
|---|---|---|
| Ordinary function value | Existing callable value delivered directly to the target slot | When the receiver invokes it |
| Explicit lambda (`\|x\| ...`) | Pipe parameter list defines parameters and body boundary explicitly | When the receiver invokes it |
| `post do` | Routes to `lambda`-marked parameter first, otherwise last anchored parameter | Determined by whether target slot is a closure or code interface |
| `tactic lambda` (`_0 + 1`) | Active `lambda`-marked argument slot establishes the placeholder boundary | Closure is formed during prep; body runs when the receiver invokes it |

#### Complete Routing Decision Matrix for `post do` and `tactic lambda`

| Signature Shape | `post do \|x\| ...` | `post do { _0 + 1 }` | Inline `_0 + 1` in Slot | Normative Outcome |
|---|---|---|---|---|
| Single `lambda` param at end | Routes to `lambda` param | Routes & enables `_0` | Enables `_0` | Valid |
| Single `lambda` param before other anchored params | Routes to `lambda` param; remaining positional args bind other anchors | Routes & enables `_0` | Enables `_0` | Valid |
| No `lambda` param; last anchored param is `fn(T) -> R` | Routes to last anchored param | **Rejected** (no `lambda` marker) | **Rejected** (no `lambda` marker) | Routing does not synthesize `lambda` marker |
| Two `lambda`-marked params | **Rejected** (ambiguous `post do` target) | **Rejected** (ambiguous) | Valid when passed positionally or by name | `post do` requires a unique target |
| Target already supplied positionally or by `.name = ...` | **Rejected** (duplicate supply) | **Rejected** (duplicate supply) | N/A | `post do` never silently overwrites |
| Single `lambda` param + computed spread packet `...do { ... }` | Anchors `lambda` param first, then computes packet span | Anchors `lambda` param first, then checks `_0` | Enables `_0` | Anchor-first routing |

### Tactic Lambda

Inside an argument position targeting a `lambda`-marked parameter, any expression containing indexed placeholders (`_0`, `_1`, ...) elaborates into a closure body according to five strict rules:

1. **Signature-determined arity**: The closure's complete parameter list is determined solely by the target parameter's callable signature. The highest placeholder index referenced inside the expression never determines parameter count. Leaving a parameter unreferenced simply leaves it unused without shortening the closure's parameter list.
2. **Single-binding reuse (no argument duplication)**: Multiple occurrences of the same placeholder index (such as `_0 + _0`) refer to the **same already-acquired parameter** of the closure. If reusing that parameter would double-consume a non-`Copy` (`Once`) value, resource checking rejects it—elaboration never re-evaluates an external call argument to synthesize a second copy.
3. **Lexical boundary nesting**: Ordinary subexpressions (operators, `if`, blocks, plain calls) inherit the active placeholder boundary. However, **nested `lambda`-marked argument positions** and **explicit `|...|` lambdas** establish fresh inner boundaries: placeholders never implicitly reach across a nested boundary to capture outer placeholder parameters. Whenever inner code must refer to both outer and inner parameters simultaneously, write explicit named lambdas (`|outer| ... |inner| ...`).
4. **Explicit marker requirement**: A parameter without the `lambda` marker may accept explicit closures (`|x| x + 1` or `do |x| x + 1`), yet cannot independently enable `tactic lambda` placeholders.
5. **No guessing on unknown or out-of-bounds signatures**: An out-of-bounds placeholder (such as `_2` against a two-parameter callback) or an undetermined target callable signature is rejected rather than guessed into a fresh function type.

#### Tactic Lambdas in Open Signatures

Open signatures—whose parameter or return types depend on `comptime` arguments or `defer` computations—follow the exact same boundary rules. At the call site, the compiler forms the callback's callable type first and then checks the `tactic lambda` against the resulting complete parameter list:

~~~flurry
comptime fn Select(flag: bool, T: Type) -> Type {
    if flag { T } else { bool }
}

fn apply(comptime flag: bool, lambda action: defer fn(T) -> T, value: T)
    -> defer Select(flag, T)
where T
{
    action(value)
}

fn run() -> bool {
    apply(true, false) do { not _0 }
}
~~~

Step-by-step elaboration of `apply(true, false) do { not _0 }`:
1. `value` (`false`) provides type evidence establishing `T = bool`.
2. `action`'s deferred callable domain resolves to `fn(bool) -> bool`.
3. Only after `action`'s callable type is formed does `_0` check against parameter 0 (`bool`), yielding `not _0 : bool`.
4. The same slot still accepts ordinary function values or explicit lambdas; nested `lambda` markers still create independent placeholder scopes; runtime arguments still evaluate once before entering `apply`.
5. Undetermined targets, out-of-bounds placeholders, duplicate supplies, and `post do` ambiguities are all rejected.
6. *Current wiring boundary*: Direct open-call `lambda` routing is connected; automatic default `implicit` protocol supply for open signatures is not yet implemented.

#### Combining Computed Positional Packets with `post do`

Computed positional argument packets (`...expr`) compose cleanly with `post do`, even when the `lambda`-marked parameter appears in the middle of the signature rather than at the end:

~~~flurry
fn apply_packet(comptime flag: bool, lambda action: fn(bool) -> bool, value: bool) -> bool {
    inline if flag { action(value) } else { false }
}

fn forward(comptime flag: bool) -> bool {
    apply_packet(...(flag,), ...do { (false,) }) do { not _0 }
}
~~~

Here, `post do` routing anchors `action` **first**, before determining the positional span of the remaining arguments. Consequently, `...do { (false,) }` unpacks exactly one runtime `bool` into `value`. This anchor-first routing applies identically to open calls with explicit or inferred type clauses. If a packet producer exits early, the callback is not invoked, yet the callback's type, placeholder bounds, and stage are still statically checked. Trailing `do` syntax does not lift the `lambda`-marker requirement for `tactic lambda`.

### Implicit Parameters and Explicit Supply

An `implicit` parameter indicates that when a caller omits that argument, elaboration supplies it via a deterministic protocol. `implicit` composes orthogonally with stage modifiers:

- `implicit x: T` — elaboration selects a supply protocol at compile time; if the protocol generates a runtime computation, that computation executes at runtime during missing-input preparation (not at compile time).
- `implicit comptime x: T` — elaboration supplies a compile-time value satisfying `comptime` stage rules.
- `implicit quote x: ...` — treats the input as a contextual `quote` binding (see [Inline and Quote Functions](inline-and-quote.md)). Marking a parameter `implicit` never authorizes automatically reading runtime object contents at compile time.

#### Direct Explicit Override (`.name = expr`)

Writing an explicit named argument `.name = expr` supplies the `implicit` parameter directly, bypassing the default supply protocol while subjecting `expr` to full stage, type, ownership, and contract checking.

Open signatures support explicit named supply as well, including explicitly providing a `comptime` implicit input to establish dependent parameter and return domains:

~~~flurry
fn identity(implicit comptime T: Type, value: defer T) -> defer T {
    value
}

fn use_identity() -> bool {
    identity(true, .T = bool)
}
~~~

#### Interaction with Computed Tuple Packets and Defaults

Computed tuple spreads never consume `implicit` slots—including `comptime implicit` parameters awaiting call-site supply:

~~~flurry
fn choose_packet(implicit comptime flag: bool, value: bool, implicit bias: bool) -> bool {
    inline if flag { value and not bias } else { false }
}

fn forward_packet(comptime flag: bool) -> bool {
    choose_packet(.flag = flag, ...do { (true,) }, .bias = false)
}
~~~

Key normative rules for explicit `implicit` supply in packet calls:
1. **Placement vs. evaluation order**: Explicit named supplies may appear before or after spread packets; runtime evaluation strictly follows source order.
2. **Unified preparation plan**: Explicit `implicit` supplies share the same call preparation plan as `post do` and defaults depending on earlier inputs. Defaults evaluate after explicit inputs; an explicit override skips default evaluation.
3. **No fallback to positional packets or local variables**: Omitting a required `implicit` argument reports a missing `implicit` input. Elaboration never steals a positional element from a spread packet and never degrades to looking up a same-named local variable in lexical scope.
4. **Reuse by later defaults**: Subsequent parameter defaults may read an explicitly supplied `implicit` input, subject to default stability and resource rules.
5. **Strict rejection boundaries**: Missing supply, duplicate supply, type mismatches, and supplying a runtime expression to an `implicit comptime` parameter are all rejected.

~~~flurry
-- Valid: explicit `.bias` appears AFTER the spread packet, yet runtime evaluation
-- still strictly follows source order; dependent default `.total` reads both `value` and `bias`.
fn make_offset(value: u32) -> u32 {
    println("value {}", value);
    value
}

fn make_bias() -> u32 {
    println("bias");
    5
}

fn add_with_default(value: u32, implicit bias: u32, .total: u32 = value + bias) -> u32 {
    total
}

test {
    let out = add_with_default(...do { (make_offset(10),) }, .bias = make_bias());
    println("total {}", out);
}
~~~

Observable output: `value 10`, `bias`, `total 15`. Even though `bias` is an `implicit` slot, supplying `.bias = make_bias()` enters the unified preparation plan in source order, and `.total`'s default evaluates strictly afterward using both acquired values.

~~~flurry
-- Rejected: omitting `implicit bias: u32` never falls back to picking a same-named
-- local variable `bias` from lexical scope, nor steals an element from a tuple packet.
fn bad_no_lexical_fallback() -> u32 {
    let bias: u32 = 5;
    add_with_default(10)
}
~~~

~~~flurry
-- Rejected: duplicate explicit supply to the same `implicit` slot.
fn bad_duplicate_implicit() -> u32 {
    add_with_default(10, .bias = 1, .bias = 2)
}
~~~

#### Open Closure Factories with Immediate Invocation

Explicit `implicit` supply also composes with open functions that return a runtime closure which the caller immediately invokes:

- When the factory's parameter and return domains are completely established, definition checking preserves the factory's ordinary call and stage metadata without prematurely resolving its `comptime` arguments solely to obtain the callee.
- Enclosing `inline` selection can continue forwarding unknown `comptime` inputs while delivering runtime `implicit` inputs by name; concrete instantiation selects the factory body.
- At runtime, explicit supply expressions evaluate first, then the selected factory executes to produce the closure, and finally the returned closure's call arguments prepare and execute.
- Explicit type clauses combine cleanly with computed argument packets—for example `factory<T>(flag, ...packet(value))`: once `T` is resolved, it is reused directly, `flag` may still await caller supply, and `packet` executes once at runtime. Both fixed slots and tuple variadic slots preserve this rule, and consecutive calls with different type arguments keep their substitutions isolated.
- Incomplete dependent signatures are never treated as completed signatures, and automatic `implicit` supply protocols remain unimplemented in the current wiring.

~~~flurry
fn make_filter(comptime invert: bool, implicit threshold: u32) -> %{ threshold: u32 } fn(u32) -> bool {
    inline if invert {
        |x: u32| x < threshold
    } else {
        |x: u32| x >= threshold
    }
}

fn check_sample(comptime invert: bool, limit: u32, sample: u32) -> bool {
    make_filter(invert, .threshold = limit)(sample)
}
~~~

In `check_sample`:
1. Definition checking sees that `make_filter`'s parameter and result domains are completely established (`%{ threshold: u32 } fn(u32) -> bool`), so it preserves `invert` as an unresolved `comptime` dependency without forcing instantiation early.
2. At runtime (after instantiation picks the branch for `invert`), `limit` is evaluated and bound to `.threshold`, `make_filter` executes to construct the closure capturing `threshold`, and finally `sample` is evaluated and passed to the returned closure.

#### Deterministic Supply (Not Ad-Hoc Same-Type Lookup)

`implicit` **never** means "grab any value of matching type from the enclosing lexical scope." Every automatic supply must come from a deterministic source specified by the selected protocol or code interface:
- Missing candidates fail;
- Ambiguous multiple candidates fail;
- A supplied value failing to satisfy the slot's contract fails.

Explicit `.name = expr` eliminates source-selection ambiguity, yet never bypasses stage or type checking.

### Local Boundaries of Parameter Protocols

#### Bidirectional Constraint Sharing Within a Single Call

Within a single call expression, the callee's signature, the surrounding expected type, and valid type evidence from sibling arguments jointly constrain the call's inference variables—including later arguments providing parameter types for earlier lambdas. Branch assumptions, stage boundaries, and candidate transaction state continue to limit which facts are visible; critically, **the order in which type inference resolves constraints never alters runtime argument evaluation order**. See [Elaboration and Contextual Checking](../compilation/elaboration.md) for the solver protocol.

#### Protocol Ownership and Separation of Concerns

`implicit`, variadic collection, and extended variadics may be customized through trait protocols. Each protocol owns strictly its own parameter entry; the enclosing call retains unified ownership over argument binding and runtime source-order evaluation.

No protocol may:
- Implicitly reorder, duplicate, or swallow sibling arguments;
- Convert ordinary runtime argument evaluation into repeatable source-level macro substitution (unevaluated code requires an explicit `quote` or `lambda` parameter role);
- Bypass slot stage, type, resource, or contract checks. Name resolution and syntax analysis may run at compile time, while any generated runtime effects still execute once according to the call plan.

#### Default Attribute-Collection Protocol in Open Signatures

The default attribute-collection protocol operates on open signatures as well:
- When multiple variadic entries coexist, known tuple domains and record attribute domains route separately.
- Unformed domains remain candidates rather than forcing premature compile-time evaluation to pick an entry; if no unique attribute entry can be identified, ambiguity is reported.
- **Colon attributes vs. named arguments**: Colon attributes (`flag: value`) populate an attribute bag—they are **not** equivalent to named arguments (`.flag = value`) and cannot be used to supply `implicit` slots.
- Attribute bags, positional inputs, spread inputs, and trailing lambdas all enter the single source-order call preparation plan.

#### Open Result Types Preserve Known Input Domains

Having an open or deferred return type never erases already-known input parameter types:
- Spreading `do { (1, 2) }` or a conditional tuple propagates known positional parameter types into the packet as contextual expectations, so numeric literals targeting `u8` check as `u8` rather than defaulting prematurely to `i32`.
- Once an attribute entry is determined by explicit type clauses, remaining tuple entries likewise reuse that context.
- Unsolved clause parameters or dependent inputs are not forced onto packet expressions as resolved types, and call preparation never prematurely runs deferred type computations. Arity, bounds, and types continue to be checked normally.

#### Definition Checking: Forwarding Unknown `comptime` Inputs vs. Checking Runtime Packets

Definition checking cleanly separates forwarding an unresolved `comptime` input from type-checking runtime argument packets:

~~~flurry
fn select(comptime flag: bool, first: bool, second: bool) -> bool {
    inline if flag { first } else { second }
}

fn middle(comptime flag: bool) -> bool {
    select(flag, ...do { (true, false) })
}

fn outer(comptime flag: bool) -> bool {
    middle(flag)
}
~~~

Checking `middle`'s body does not require knowing `flag`'s value: the two elements inside `do { (true, false) }` check against `select`'s known `bool` parameter domains, and `select`'s `inline if` branch is chosen later at instantiation. Meanwhile, `outer` preserves its compile-time stage dependency through `middle`—having an ordinary `bool` return type on `middle` does not lose that dependency.

Normative scope and boundaries of this definition-checking path:
- **Supported entries**: Known parameter domains, fixed positional slots, `optional` slots, and known tuple-domain variadic entries receiving runtime packets. Unknown `comptime` inputs remain tracked as call dependencies without synthesizing placeholder constants.
- **Packet execution & early `return`**: Packet producers execute once in source order alongside other arguments; an early `return` inside a packet prevents subsequent producers and the callee from executing.
- **Deferred return domain (`defer`)**: When the enclosing function's return domain is still `defer`, definition checking permits `return` statements and verifies their operations and stages, postponing final return-domain conformance until instantiation (rather than prematurely inferring or fixing the entire function's return type from one `return`). Nested closures continue inferring their own return domains, and parameter defaults continue disallowing `return`.
- **Current path limits**: Combinations where a packet itself supplies unknown staged inputs, or where generic evidence remains insufficient after packet checking completes, are not yet fully supported by this path.
- **`Never`-typed packet producers**: If a packet producer definitely diverges (`Never`), the entire call evaluates to `Never`, so the unexecuted callee result does not need to match the outer expression's expected type. Input checking is **not** relaxed: subsequent arguments, spread widths, and field types must still pass static checking. If only some paths inside the producer exit early, the normal call result is still checked. Fixed-domain calls, function values, explicit generic calls, attribute collection, and enum construction all share this rule.

~~~flurry
-- Valid: the packet producer definitely returns early (`Never`), so the entire call
-- has type `Never` and satisfies `u32` even though `select` returns `bool`.
fn early_packet(comptime flag: bool) -> u32 {
    select(flag, ...do { return 42; })
}
~~~

~~~flurry
-- Rejected: even though the first packet diverges (`Never`), static checking still
-- validates the type and stage of every subsequent argument.
fn bad_after_never(comptime flag: bool) -> u32 {
    select(flag, ...do { return 42; }, 99u32)
}
~~~

#### Explicit Type Clauses and Mixed Literal/Computed Packets

Explicit type clauses (together with their defaults) can be resolved and used during definition checking without waiting to resolve forwarded `comptime` arguments:

~~~flurry
fn select(comptime flag: bool, first: T, second: T) -> T where T {
    inline if flag { first } else { second }
}

fn choose(comptime flag: bool) -> u8 {
    select<u8>(...(flag,), ...do { (7, 9) })
}
~~~

Here `7` and `9` check directly as `u8` while `flag` remains deferred until instantiation:
- **Element-by-element routing for literal packets**: `...(flag,)` routes element-by-element rather than materializing `(flag,)` into a runtime tuple, allowing it to mix freely with computed runtime packets, empty literal packets (`...()`), and ordinary arguments.
- **Stage boundary**: Only computed packet producers undergo whole-packet stage checking; mixing spreads can never promote a runtime value to `comptime`.
- **Caller type variables & isolation**: Explicit clauses may mention the caller's own type variables, with trait bounds discharged from caller evidence; type substitutions across distinct calls never leak into one another.
- **Inline selection inside packets**: Empty literal packets mix freely with computed packets, and `inline` selection inside a packet inherits the same element context while checking operations across all branches.

~~~flurry
-- Rejected: a computed runtime packet cannot supply a `comptime` parameter,
-- even when mixed with other valid spreads.
fn runtime_flag() -> bool { true }

fn bad_mixed_stage() -> u8 {
    select<u8>(...do { (runtime_flag(),) }, ...do { (7, 9) })
}
~~~

#### Contextual Inference When Explicit Type Clauses Are Omitted

When a call omits explicit type clauses, two independent sources of static evidence guide packet element checking before finalizing clause inference:

1. **Known expected result context**: Definition checking and concrete instantiation share the exact same contextual derivation so that definition checking does not check `7, 9` as `u8` while instantiation silently defaults them to `i32`:

~~~flurry
fn choose_inferred(comptime flag: bool) -> u8 {
    select(...(flag,), ...do { (7, 9) })
}
~~~

2. **Typed sibling runtime arguments** (even when the callee's return type never mentions the generic variable `T`):

~~~flurry
fn seed() -> u8 { 3 }

fn accept(comptime flag: bool, value: T, callback: fn(T) -> T) -> bool where T {
    inline if flag {
        let ignored = callback(value);
        true
    } else {
        false
    }
}

fn with_peer(comptime flag: bool) -> bool {
    accept(flag, seed(), ...do { (|value| value,) })
}
~~~

Step-by-step rules for sibling-guided contextual inference:
- `seed()`'s `u8` return type supplies both parameter and return context for `|value| value` inside the packet.
- The sibling argument may appear **after** the packet as well as before it; inference order never changes runtime source evaluation order.
- Pre-checked argument code enters the unified preparation plan and executes **once** at runtime; early return in a packet prevents later producers from running.
- Staged arguments do not participate in this runtime pre-check pass and continue following their stage rules.
- **Associated-type parameter domains (`T.as(Source).Element`)**: Equations involving associated types may wait for later arguments to determine `T`; once `T` is established, parameter and return domains check through the same associated-type view as ordinary calls. Candidates must still solve these obligations upon completion—an ambiguous subject `T` cannot be invented backward from an `Element` type alone.

~~~flurry
trait Source {
    assoc Element: Type;
    fn read(*self) -> Self.Element;
}

fn map_first(
    comptime flag: bool,
    transform: fn(T.as(Source).Element) -> bool,
    source: T
) -> bool
where T, requires T :- Source
{
    inline if flag { transform(source.read()) } else { false }
}
~~~

In a call `map_first(flag, |elem| elem == 0, my_source)`, `my_source` determines `T`, the trait implementation for `Source` reduces `T.as(Source).Element` to a concrete type, and `|elem| elem == 0` is then checked against that reduced element type. Conversely, calling with an unannotated `source` while passing `|elem: u8| elem == 0` cannot guess `T` backward if multiple types implement `Source` with `Element = u8`.

- **Owning sibling arguments**: Non-`Copy` sibling arguments entering the preparation plan retain ordinary move and cleanup rules: values initialized prior to an early exit drop once, and unexecuted producers never construct resources.
- **Interaction with `defer` return domains & conflict recovery**: When the callee's return domain is still `defer`, it is excluded from this contextual hint step while concrete types inside packets (such as `bool`) still drive inference. No deferred type computation depending on unknown arguments is invoked, and callee value-binding indices are never treated as caller type evidence. Default clauses, trait bounds, and argument stages check after clauses finish. If a preliminary parameter context hint conflicts with the expected result type, candidates may rebuild without the result hint (without running source code)—this is candidate refinement, never acceptance of a type mismatch. Once packet completion is established, normally completing calls must satisfy result requirements, whereas definitely diverging packets need not deliver the callee result; later arguments' types and trait obligations still check unconditionally.

#### Summary: Contextual Evidence Sources for Open-Call Packets

| Evidence Source | When Available | Propagates Into Packet? | Constraints / Boundaries |
|---|---|---|---|
| Explicit type clauses (`f<u8>(...)`) | Before packet checking | Yes (including dependent default clauses) | Caller type vars allowed; trait bounds still checked |
| Expected outer return type | When return domain is non-`defer` | Yes (shared between def-check & instantiation) | Dropped and candidate rebuilt if preliminary hint conflicts |
| Sibling runtime arguments | Before or after the packet | Yes (reuses checked code once in source order) | Never reorders runtime execution; staged args skip runtime pre-check |
| Associated-type views (`T.as(Source).Element`) | After subject `T` is resolved | Yes, once reduced via established trait impl | Never guesses ambiguous `T` backward from `Element` |
| `defer` return domain | Only after instantiation | No (deferred) | Does not invoke unevaluated type computations |
| `Never` packet producer | Producer definitely diverges | Callee result unchecked as `Never` | All subsequent arguments, widths, and field types still checked |

#### Explicit Type Clauses on Ordinary Open Calls with Computed Spreads

Explicit type clauses (and any default type clauses that depend on them) also establish packet element context for ordinary open calls:

~~~flurry
typealias Byte = u8;
comptime fn Select(flag: bool, T: Type) -> Type { T }

fn first(comptime flag: bool, a: T, b: U) -> defer Select(flag, T)
    where T, .U: Type = T
{
    a
}

fn use_packet() -> Byte {
    first<Byte>(true, ...do { (1, 2) })
}
~~~

Here `.U: Type = T` resolves to `Byte`, so both `1` and `2` inside `do { (1, 2) }` check as `Byte`. The packet's runtime producer still runs once in source order, and an early return inside the packet prevents `first` from executing.

Two additional stage invariants hold for multi-packet open calls:
1. **Single frozen `comptime` packet**: When a single `comptime` packet supplies multiple staged inputs, dependent type formation reads each element directly from that single frozen packet value without re-evaluating temporary bindings. A packet containing runtime calls cannot supply `comptime` parameters via mixed spreads.
2. **Stage markers survive unformed dependent domains**: Unknown type does **not** mean runtime. Fixed parameters retain their `comptime` stage markers even while later dependent domains are still awaiting formation:

~~~flurry
comptime fn Select(flag: bool, T: Type) -> Type { T }
fn produce() -> bool { true }

fn identity(
    comptime flag: bool,
    comptime T: Type,
    value: defer Select(flag, T)
) -> defer Select(flag, T) {
    value
}

fn separate_packets() -> bool {
    identity(...do { (true, bool) }, ...do { (produce(),) })
}
~~~

Here the first packet supplies both compile-time inputs `(true, bool)` to form `Select(true, bool) == bool`, while the second packet executes `produce()` at runtime.

#### Partial Structural Context, `Tuple` Identity, and Variadic Collector Routing

Stage checking and partial structural context propagate independently across packet elements:
- An unformed element domain never erases known context for sibling elements inside the same packet or for other packets in the same call. Known `u8` fields still check as `u8`, unknown fields continue inferring, and `do` / conditional branches inherit that partial context.
- For language-defined `Tuple`, call preparation identifies fields and producers via its protocol description while preserving the original normal-form `Tuple` type identity. An opaque user type that merely resembles a tuple in layout is never destructured as a tuple packet.

**Single undetermined collector routing**: When a signature contains a collector whose domain is not yet resolved, if **exactly one** collector entry is undetermined and **every** spread packet has static width evidence, subtracting fixed anchors and other known entries uniquely assigns the remaining positions to that collector:

~~~flurry
fn collect(comptime flag: bool, ...items: Args, tail: bool) -> Args where Args {
    items
}

fn forward(comptime flag: bool) -> Tuple<bool, bool> {
    collect(flag, ...do { (true, false) }, true)
}
~~~

In `forward`:
- `flag` and `tail` are fixed anchors; the two elements from `do { (true, false) }` uniquely route to `items` (`Args = Tuple<bool, bool>`).
- Width evidence determines **routing only**; actual packet fields still participate in generic type inference and final domain checking—guessed partitioning is never allowed.
- Even if the callee returns `bool` rather than `Args`, a normally completing packet independently supplies complete type evidence for `Args`.
- Conversely, a definitely diverging (`Never`) producer yields no completion field types, so domain evidence must come from other inputs or expected result context rather than being fabricated from unreachable tail code. Harvesting static type evidence from a later argument never causes it to execute early.
- Signatures with multiple undetermined collectors or spread packets lacking width evidence require additional protocol support and are not guessed.

- **Multiple undetermined collectors vs. single undetermined collector**:

| Collector Configuration | Packet Width Evidence | Routing Outcome |
|---|---|---|
| Single undetermined collector + fixed anchors | Present on every spread packet | Uniquely routes remaining positions to that collector; fields still drive generic inference |
| Single undetermined collector + fixed anchors | Missing on any spread packet | Rejected / awaits protocol support (never guessed) |
| Two or more undetermined collectors | Even if width evidence is present | Rejected / ambiguous (never partitioned by heuristic) |
| Known tuple collector + known record attribute collector | Positional spreads vs. colon attributes | Cleanly separated: positional -> tuple collector, colon attrs -> record collector |
| Two record-domain attribute collectors | Colon attributes supplied | Rejected as ambiguous by default attribute protocol |

#### Interleaving Named Arguments with Tuple Collectors

Known tuple-domain collectors share the same spread path with ordinary anchors. Elements collected into the same variadic parameter may be separated in source by named arguments—runtime evaluation still strictly follows **source order**, never grouping by target parameter:

~~~flurry
fn first() -> bool { true }
fn last() -> bool { false }
fn bias() -> bool { true }

fn choose(comptime flag: bool, ...items: Tuple<bool, bool>, .bias: bool = false) -> bool {
    let (a, b) = items;
    inline if flag { a and bias } else { b }
}

fn forward(comptime flag: bool) -> bool {
    choose(flag, ...do { (first(),) }, .bias = bias(), ...do { (last(),) })
}
~~~

Execution trace:
1. Runtime calls execute in exact source order: `first()`, then `bias()`, then `last()`, each exactly once, before entering `choose`.
2. If the second packet (`...do { (last(),) }`) returns early, already completed inputs (`first()` and `bias()`) retain their normal cleanup obligations, and subsequent inputs plus `choose` do not run; arity, type, and stage requirements still check statically.
3. Supplying the entire collected value directly via `.items = value` reserves the entire collector entry first, leaving positional packets to bind remaining anchors.
4. Trailing `post do` callback anchors likewise reserve their slot first and never consume collector fields.

~~~flurry
-- Valid: `.items = pair` reserves the entire tuple collector first, so the remaining
-- positional argument `true` binds `flag` (or other remaining fixed anchors) cleanly.
fn supply_collector_directly(comptime flag: bool) -> bool {
    let pair: Tuple<bool, bool> = (first(), last());
    choose(flag, .items = pair, .bias = true)
}
~~~

#### Dependent Attribute-Bag Target Domains

An attribute bag's target record domain may depend on a `comptime` input supplied in the very same call:

~~~flurry
comptime fn schema(...properties: T) -> T where T {
    properties
}

const SAMPLE = schema { flag: true };
typealias Options = SAMPLE'type;

fn collect(comptime T: Type, ...properties: defer T) -> defer T {
    properties
}

fn use_properties() -> bool {
    let result = collect { Options, flag: true };
    result.flag
}
~~~

Elaboration first evaluates `Options` to form `properties`'s domain, then checks the attribute bag `{ flag: true }` against `Options`. Wrong field types, missing required fields, or a non-record target domain are all rejected.

~~~flurry
-- Rejected: two record-domain attribute collectors make colon-attribute routing
-- ambiguous under the default attribute protocol (never resolved by declaration order).
fn bad_ambiguous_records(...first: Options, ...second: Options) -> bool {
    first.flag and second.flag
}

fn call_ambiguous_records() -> bool {
    bad_ambiguous_records { flag: true }
}
~~~

Open calls instantiated with explicit type clauses likewise support attribute bags and `post do`, checking clause constraints and input stages without converting the open function into an ordinary function value. Attribute entry selection runs against the domains finalized after explicit clauses and their defaults: for example, if two variadic entries have domains `T` and `U`, and the call specifies `T` as a tuple and `U` as a record, the attribute bag unambiguously routes to `U`. The instantiation result flows cleanly through spread preparation and the final call without recomputing type clauses; if both entries resolve to records or both resolve to tuples, the default attribute protocol reports ambiguity rather than picking arbitrarily.

#### Summary: Protocol Authority vs. Enclosing Call Authority

| Responsibility | Owned By | Prohibited Protocol Behavior |
|---|---|---|
| Slot-local parsing/collection (`implicit`, variadic, attribute bag) | Parameter protocol (trait implementation) | Cannot touch or swallow sibling argument slots |
| Source-order runtime evaluation of explicit expressions | Enclosing call preparation plan | Cannot reorder or duplicate ordinary runtime arguments |
| Stage conformance (`comptime` / runtime / `quote`) | Enclosing call stage checker | Cannot promote runtime values to `comptime` or confuse code with values |
| Resource ownership, moves, and partial-failure cleanup | Enclosing call resource checker | Cannot waive drop obligations on early exit |
| Unevaluated code deferral | Explicit `quote` or `lambda` parameter role | Ordinary runtime parameters cannot be rewritten into repeatable source substitution |

### `catch` Parameters

A `catch` parameter binds a delimited continuation using `builtin.Continuation`. It is a distinct parameter role from `lambda`—the legality of copying, resuming (zero, one, or multiple times), or destroying a continuation depends on built-in primitives and effect handler contracts, never on ordinary closure capture rules.

The binding role is directly visible in trait interfaces:

~~~flurry
trait OperationHandler {
    fn handle(*self, value: u32, catch continuation: builtin.Continuation) -> u32;
}
~~~

In this interface declaration:
- `value` is an ordinary runtime argument.
- `continuation` is bound by the corresponding effect-handling entry rather than passed as a normal call argument.
- Declaring `catch continuation: builtin.Continuation` defines neither a user-callable constructor for continuations, nor an ordinary call method on continuations, nor permission for arbitrary multi-shot resumption.
- Error and effect handling capabilities are connected through trait protocols cooperating with elaboration; complete resumption contracts are specified in [Handler Contracts](../type/handlers.md).
- *Current implementation boundary*: HIR preserves `catch` as an independent parameter role, while continuation binding in function signatures is not yet connected; elaboration therefore explicitly rejects calls/definitions attempting to bind `catch` rather than silently degrading it into an ordinary callable parameter.

#### Contrasting `lambda`, `quote`, and `catch` Parameter Roles

| Parameter Role | Bound Artifact | Who Supplies It | Calling / Resuming Rules |
|---|---|---|---|
| `lambda` | Callable / closure value | Call site (inline expression, `tactic lambda`, or `post do`) | Ordinary closure invocation & environment rules |
| `quote` | Unevaluated / contextual code | Call site (contextual code argument) | Deterministic code splicing (`quote fn`) |
| `catch` | `builtin.Continuation` | Effect-handling entry point (not ordinary caller argument) | Built-in primitives and handler/effect contracts only |

~~~flurry
-- Rejected: a `catch` parameter cannot be treated as an ordinary callable slot
-- or satisfied by passing a regular user lambda at an ordinary call site.
fn bad_catch_call(handler: *OperationHandler) -> u32 {
    handler.handle(42, |x: u32| x + 1)
}
~~~

## Common Examples

### One Marker Serving Both Call Syntaxes

A single `lambda` marker enables both inline `tactic lambda` placeholders and trailing `post do` routing:

~~~flurry
fn compare_pair(first: u32, second: u32, lambda compare: fn(u32, u32) -> bool) -> bool {
    compare(first, second)
}

test {
    let ordered = compare_pair(2, 3, _0 < _1);
    let same_first = compare_pair(2, 3, _0 == _0);
    let explicit = compare_pair(2, 3) do |first, second| first < second;
    println("{} {} {}", ordered, same_first, explicit);
}
~~~

Observable output: `true true true`.

1. `_0 < _1` elaborates to `|p0: u32, p1: u32| p0 < p1`.
2. `_0 == _0` still elaborates to a **binary** closure `|p0: u32, _p1: u32| p0 == p0`; omitting `_1` leaves the second parameter unused without shortening the signature.
3. `post do |first, second| ...` routes directly to the `lambda`-marked parameter `compare`.

### Placing a `lambda` Marker Before the Last Anchored Parameter

Because `post do` checks for a `lambda` marker before falling back to the final anchored parameter, interfaces can place the callback first while keeping ergonomic trailing block syntax:

~~~flurry
fn inspect_with(lambda inspect: fn(u32) -> bool, value: u32, .fallback: bool = false) -> bool {
    if value == 0 {
        fallback
    } else {
        inspect(value)
    }
}

test {
    let accepted = inspect_with(7) do |value| value < 10;
    let absent = inspect_with(0, .fallback = true) do |value| value < 10;
    println("{} {}", accepted, absent);
}
~~~

Observable output: `true true`.

In both calls, `post do` binds `inspect`, the positional argument binds `value`, and `.fallback` supplies or defaults `fallback`. In the second call, `inspect` is still constructed during argument preparation, yet its body never executes because `value == 0` returns `fallback` directly.

### Explicit Lambdas Without a Marker (and Rejected `tactic lambda`)

Without a `lambda` marker, explicit closures and `post do` (targeting the last anchored parameter) remain valid, while `tactic lambda` placeholders are rejected:

~~~flurry
fn apply_plain(value: u32, action: fn(u32) -> u32) -> u32 {
    action(value)
}

test {
    let first = apply_plain(5, |value| value + 1);
    let second = apply_plain(5) do |value| value + 2;
    println("{} {}", first, second);
}
~~~

Observable output: `6 7`.

~~~flurry
-- Rejected: `action` in `apply_plain` does not carry the `lambda` marker,
-- so `_0` cannot trigger tactic lambda elaboration.
fn invalid_tactic() -> u32 {
    apply_plain(5, _0 + 1)
}
~~~

### Explicitly Overriding `implicit` Supply

~~~flurry
fn shifted(value: u32, implicit bias: u32) -> u32 {
    value + bias
}

test {
    println("{}", shifted(5, .bias = 3));
}
~~~

Observable output: `8`. Because `.bias = 3` explicitly supplies `bias`, elaboration skips searching for an automatic protocol source for `u32`. Any call omitting `bias` must have a valid, unambiguous supply protocol in scope.

### Forwarding `implicit` Inputs While Enforcing Stage

~~~flurry
fn choose_mode(first: u32, second: u32, implicit comptime use_first: bool) -> u32 {
    inline if use_first {
        first
    } else {
        second
    }
}

fn selected(first: u32, second: u32, implicit comptime use_first: bool) -> u32 {
    choose_mode(first, second, .use_first = use_first)
}

test {
    println("{}", selected(4, 9, .use_first = false));
}
~~~

Observable output: `9`. `selected` forwards its already-acquired `comptime` parameter explicitly to `choose_mode`, bypassing default supply at the inner layer. Automatic supply changes *where* an argument comes from, never its required *stage*—passing a runtime `bool` to `.use_first` is rejected:

~~~flurry
-- Rejected: runtime `flag` cannot supply `implicit comptime use_first: bool`.
fn bad_stage_forward(flag: bool) -> u32 {
    selected(4, 9, .use_first = flag)
}
~~~

### Repeated Placeholders Do Not Re-Evaluate External Arguments

~~~flurry
fn produce() -> u32 {
    println("produce");
    6
}

fn apply(value: u32, lambda action: fn(u32) -> u32) -> u32 {
    action(value)
}

test {
    println("{}", apply(produce(), _0 + _0));
}
~~~

Observable output:
~~~text
produce
12
~~~

`produce()` executes exactly once during argument preparation; inside the closure body, `_0 + _0` reads the single bound `u32` parameter twice. For a non-`Copy` (`Once`) parameter, referencing `_0` twice in consuming positions is rejected by ownership checking rather than re-evaluating the producer:

~~~flurry
-- Rejected: `Token` is non-Copy (`Once`); consuming `_0` twice inside the tactic lambda
-- violates single-move ownership rules.
struct Token {
    id: u32,
}

fn consume_pair(a: Token, b: Token) -> u32 {
    a.id + b.id
}

fn with_token(tok: Token, lambda f: fn(Token) -> u32) -> u32 {
    f(tok)
}

fn bad_double_use(tok: Token) -> u32 {
    with_token(tok, consume_pair(_0, _0))
}
~~~

### Nested Tactic Lambdas Have Independent Parameter Scopes

Continuing `apply` above:

~~~flurry
test {
    let result = apply(3, apply(_0, _0 + _0));
    println("{}", result);
}
~~~

Observable output: `6`.

Boundary scoping breakdown:
- The first argument to the inner `apply` (`_0`) is an ordinary non-`lambda` slot, so it inherits the **outer** placeholder boundary.
- The second argument to the inner `apply` (`_0 + _0`) sits inside a **new** `lambda`-marked slot, establishing a fresh inner placeholder boundary where both `_0` occurrences refer to the inner closure's parameter.

This expression has the exact same binding semantics as the standalone explicit version:

~~~flurry
test {
    let result = apply(3, |outer| apply(outer, |inner| inner + inner));
    println("{}", result);
}
~~~

Whenever an inner closure must reference both `outer` and `inner`, use explicit named lambdas (`|outer| ... |inner| ...`) and ensure the inner callback's complete type retains its capture environment (`%c fn(...) -> ...`). Placeholder indices never perform cross-boundary lookup.

### Target Parameter List Determines Valid Placeholder Indices

Continuing `compare_pair` above, the following standalone snippet is rejected:

~~~flurry
-- Rejected: `compare` takes 2 parameters (valid indices: `_0`, `_1`).
-- `_2` is out of bounds and cannot expand `compare` into a 3-argument function.
fn invalid_index() -> bool {
    compare_pair(2, 3, _2 == 0)
}
~~~

`compare` expects exactly two parameters (`_0` and `_1`). Mentioning `_2` neither widens the closure to arity 3 nor drops unreferenced lower indices.

### Additional Rejected Elaboration Boundaries

~~~flurry
-- Rejected: duplicate supply — `compare` is already given positionally,
-- so trailing `post do` cannot overwrite it.
fn bad_duplicate_post_do() -> bool {
    compare_pair(2, 3, _0 < _1) do |a, b| a > b
}
~~~

~~~flurry
-- Rejected: colon attribute `bias: 3` belongs to attribute-bag collection,
-- NOT named supply `.bias = 3`, so it cannot fill `implicit bias: u32`.
fn bad_attr_for_implicit() -> u32 {
    shifted { 5, bias: 3 }
}
~~~

## Key Differences from Rust, Zig, C, and C++

| Feature | Flurry | Rust | C++ | Zig / C |
|---|---|---|---|---|
| Shorthand callback syntax | `lambda` parameter marker defines call-site `tactic lambda` (`_0`, `_1`) and `post do` routing | Explicit closure syntax `\|args\| body` ([Rust closure](https://doc.rust-lang.org/reference/types/closure.html)) | Explicit lambda syntax `[captures](params) { body }` ([C++ lambda](https://eel.is/c++draft/expr.prim.lambda)) | C passes explicit function pointers; Zig passes functions or organizes interfaces via `comptime` ([Zig functions](https://ziglang.org/documentation/master/#Functions)) |
| Parameter elaboration protocols | `implicit`, variadic collectors, and attribute bags plug into call elaboration under unified source-order preparation | No `implicit` parameter protocols | Default arguments only (no trait-driven implicit supply protocols) | No equivalent parameter-protocol elaboration roles |

In summary: Rust and C++ provide explicit closure/lambda expression syntax ([Rust closure](https://doc.rust-lang.org/reference/types/closure.html), [C++ lambda](https://eel.is/c++draft/expr.prim.lambda)), whereas Flurry's `lambda` parameter marker additionally establishes a call-site placeholder boundary and preferred `post do` target. While C passes function pointers explicitly and Zig composes interfaces with `comptime` ([Zig functions](https://ziglang.org/documentation/master/#Functions)), neither uses Flurry's parameter-elaboration protocol model.

## Runtime Implementation Guidance

Parameter elaboration is strictly a **compile-time transformation**. Its output consists solely of ordinary function calls, closure constructions, or checked code splices—the runtime never searches trait candidate lists or inspects source ASTs to decide how arguments parse or bind.

Whenever an `implicit` supply protocol synthesizes a runtime expression:
1. Place that expression into the call's missing-input preparation plan alongside `optional` defaults.
2. Execute missing inputs in **parameter dependency order**, strictly after all explicit arguments have run in source order.
3. Unwind any preparation or resource-delivery failure along the exact same partial-cleanup edge used for ordinary calls.

The lowered runtime execution sequence therefore reduces cleanly to the standard call-preparation schedule:

~~~text
1. evaluate callee / acquire receiver
2. evaluate all explicit runtime inputs (positional, named, spread packets, attribute fields,
   explicit `.implicit = expr` overrides, and closure environment creation for `tactic lambda` / `post do`)
   strictly once in written source order
3. evaluate synthesized runtime expressions for omitted `implicit` and `optional` parameters
   in parameter declaration dependency order
4. transfer ownership and enter callee body (closure bodies run only when invoked by callee)
~~~

If any step in phases 2 or 3 exits early via `?`, `!`, `return`, `break`, or an effect transfer, only the live non-`Copy` values already initialized prior to that failure are cleaned up; unevaluated slots and uninvoked closure bodies never run.

## Compiler Implementation Guidance

### Core Elaboration Pipeline

Implement parameter elaboration for a call in six deterministic phases:

1. **Read coarse HIR parameter roles**: Inspect the resolved target definition's coarse HIR signature to extract parameter roles (`lambda`, `implicit`, `quote`, `catch`, `optional`, variadic) **without** requiring lambda bodies to be type-checked first.
2. **Establish argument ownership & routing**: Assign every explicit argument, resolve the unique target of any trailing `post do`, and reject missing targets, ambiguities, or duplicate supplies immediately.
3. **Construct placeholder scopes**: For every `lambda`-marked slot receiving a `tactic lambda`, allocate a placeholder scope populated with the full parameter list from the target signature.
4. **Resolve bindings inside bodies**: Walk the body to bind `_0`, `_1`, ...; reject out-of-bounds indices and isolate nested `lambda` / explicit-lambda boundaries cleanly.
5. **Run protocols in isolated candidate environments**: Execute `implicit`, variadic, and attribute protocols inside the active candidate's own substitution transaction; verify produced artifacts and dependencies, and roll back candidate state completely on failure.
6. **Finalize checking and execution plan**: Complete stage checking, type checking, and program verification to produce a unified source-order call preparation plan.

### Complexity, Budgets, and Delivery Records

- **Placeholder rewriting complexity**: Placeholder lowering rewrites binding references only and never duplicates external argument ASTs. A single traversal registers boundaries and placeholders in `O(s)` time, where `s` is the expression's AST size; protocol execution and type inference costs are accounted for separately.
- **Recursion limits and failure atomicity**: Protocol recursion and instantiation cycles must enforce strict resource budgets and report full provenance chains on exhaustion. Exhausting a budget is **never** treated as successful supply nor misinterpreted as proof that a trait implementation does not exist. Failed elaboration must never leave half-bound parameter records behind.
- **Unified protocol delivery record**: Both custom protocols and ordinary argument lowering communicate through a single delivery record containing:

| Field | Verification Check on Receipt |
|---|---|
| `target_param` | Matches an unassigned formal parameter slot |
| `artifact_kind` (`value` vs. `code`) | Mistaking a code description for an already-evaluated value is a stage error |
| `input_stage` (`comptime` / `runtime` / `quote`) | Promoting a runtime supply into a `comptime` slot is a stage error |
| `runtime_eval_slot` | Anchors exact position in the source-order or missing-input preparation plan |
| `result_type` | Conforms to the parameter's expected domain |
| `obligations` | Tracks move/cleanup/validity contracts |

Always re-verify this record upon receiving any protocol artifact.

### Element-Wise Contextual Inference in Collectors and Attribute Bags

To avoid forcing callers to bind intermediate expressions into local variables or write redundant annotations, the elaborator propagates type evidence element-by-element across tuple collectors, spread packets, and attribute bags:

#### 1. Incremental Evidence Inside Collector Entries

Known elements inside a collector entry contribute inference evidence immediately without waiting for the entire collected tuple to be formed:

~~~flurry
typealias Byte = u8;
fn seed() -> Byte { 9 }

fn accept(comptime flag: bool, ...items: Tuple<T, T>) -> bool where T {
    true
}

fn forward(comptime flag: bool) -> bool {
    accept(flag, seed(), ...do { (7,) })
}
~~~

Here `seed()`'s `Byte` domain constrains `T = Byte`, so `7` inside `...do { (7,) }` checks as `Byte`. Reordering the packet before `seed()` yields the same type inference while preserving source evaluation order:
- Pre-inferred inputs are retained inside the preparation plan so each runtime producer still executes **once** in source order.
- If an earlier packet returns early, a trailing `seed()` never executes.
- Partial collector domains exist strictly inside the active inference candidate and never leak unsolved inference variables into finalized IR.

#### 2. Propagating Field Evidence to Unannotated Closures and Associated Types

Field bindings formed from spread packets and explicit local bindings both constrain unannotated closures within the same collector entry:
- For `...items: Tuple<T, fn(T) -> U>`, if the first field establishes `T = bool` and the expected return type constrains `U = bool`, the second field `|value| not value` checks as `fn(bool) -> bool` (and a closure returning an integer is rejected). Open-definition checking and concrete calls apply identical field-evidence rules.
- If `U` is unconstrained by the outer return expectation, `U` can be inferred from the closure body once `T` supplies the closure's parameter context.
- If the closure parameter domain is an associated type `T.as(Source).Element`, once collected elements establish `T`, the elaborator reduces the associated type using established trait implementations before checking the closure body; missing implementations or invalid operations on the reduced parameter domain are rejected.

#### 3. Element-Wise Inference in Ordinary Generic Calls

Ordinary generic calls apply the same element-by-element refinement without requiring callers to hoist producers into temporary locals:

~~~flurry
fn seed() -> bool { false }

fn apply(...items: Tuple<T, fn(T) -> U>) -> U where T, U {
    let (value, action) = items;
    action(value)
}

fn run() -> bool {
    apply(seed(), |value| not value)
}
~~~

After checking `seed()`, its result domain constrains the closure parameter domain; each successfully checked item retains its checked result and re-drives inference on remaining elements. Default numeric literal typing (`i32`) triggers **only after independent evidence is exhausted**, so `(7, seed_byte())` checks `7` as `u8` when `seed_byte()` returns `u8`. Checked results pass cleanly across pre-inference, dependent parameter preparation, and final call lowering without ever re-evaluating producers. Interleaved named arguments preserve source evaluation order, and early exits skip subsequent execution without waiving static checks on remaining fields.

#### 4. Field-by-Field Evidence in Attribute Collection

Attribute collection preserves inference results field-by-field in both runtime calls and `comptime` invocations:
- Within a record domain containing `value: T` and `callback: fn(T) -> U`, checking `value: seed()` determines `T` and supplies parameter context for an unannotated `callback: |v| ...`.
- Field names still validate strictly against the record domain—an attribute bag is never treated as a positional tuple.
- Type checking may harvest type evidence from later fields first, while runtime producer expressions still execute strictly in source order with early-exit short-circuiting.

~~~flurry
struct PipelineSpec where T, U {
    value: T,
    callback: fn(T) -> U,
}

fn run_pipeline(...spec: PipelineSpec<T, U>) -> U where T, U {
    (spec.callback)(spec.value)
}

fn sample_attr_inference() -> bool {
    -- `value: seed()` establishes `T = bool`, guiding `|v| not v` as `fn(bool) -> bool`.
    -- Even if `callback:` were written before `value:`, type inference still resolves `T`,
    -- while runtime evaluation still strictly follows written source order.
    run_pipeline { value: seed(), callback: |v| not v }
}
~~~

#### 5. Colon Attributes and Mixed Collectors on Open Functions

- **Pre-routing colon attributes on open functions**: Colon attributes route to collector entries first before definition-side call checking. Dependency scanning distinguishes attribute names from named parameters and registers forwarded `comptime` dependencies. A single attribute entry—or an attribute entry uniquely distinguished by formed tuple vs. record domains—routes without executing producers.
- **Coexisting positional and attribute collectors**: Pre-dependency scanning applies the exact same entry-selection rule when both kinds of collectors coexist. Multiple entries that could still receive attributes remain ambiguous (never resolved by declaration order). Deferred return domains depending on unknown `comptime` inputs remain preserved rather than being prematurely evaluated to type closures inside attributes. Runtime attribute fields still contribute candidate evidence field-by-field while concrete instantiation produces the finalized signature.
- **Mixed collector domains disambiguated by explicit generic arguments**: When explicit generic arguments determine mixed collector domains—for example, positional entry `T` and attribute entry `U` invoked as `apply<Tuple<bool, bool>, Options> { ... }`—apply that substitution scope first to classify tuple vs. record entries. Pre-dependency scanning does not execute type arguments for this step; even while collector entries remain unclassified, fixed anchors before and after the collection region still deliver deterministic `comptime` forwarding dependencies. Explicit call stage checking remains unchanged: runtime bindings can never supply `comptime` anchors.

~~~flurry
fn dispatch_mixed(
    comptime flag: bool,
    ...positional: P,
    ...attrs: A
) -> bool
where P, A
{
    inline if flag { true } else { false }
}

fn use_disambiguated(comptime flag: bool) -> bool {
    -- Explicit generic arguments classify `P` as Tuple and `A` as Options (record),
    -- so positional inputs route to `positional` and `flag: true` routes to `attrs`.
    dispatch_mixed<Tuple<bool, bool>, Options> { flag, true, false, flag: true }
}
~~~

### Candidate Transaction and Rollback Invariants

Whenever parameter elaboration explores candidate implementations, protocol instances, or contextual-inference hints, every mutable compiler state change must stay confined inside a candidate transaction:

| Compiler State | Inside Active Candidate | On Candidate Failure | On Candidate Commit |
|---|---|---|---|
| Placeholder scopes & synthetic bindings | Candidate-local map | Discarded completely | Finalized into elaborated HIR/IIR |
| Partial collector / attribute element domains | Candidate-local inference vars | Discarded; never leaks to finalized IR | Unified and frozen into concrete call plan |
| Protocol artifacts & substitution tables | Isolated transaction snapshot | Rolled back atomically | Re-verified via delivery record and committed |
| Budget / recursion counters | Tracked with provenance chain | Reports budget-exhaustion diagnostic (never "missing trait") | Released |
