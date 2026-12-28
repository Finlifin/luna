# Pattern Code and Quoted Arms

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/cmtt/patterns-and-arms.md)

## Introduction

In Flurry's Contextual Modal Type Theory (CMTT), expression code and pattern code play strictly dual roles across runtime binding contexts:

- **Expression code** (`< Ψ |- T >`) *consumes* a context of runtime bindings `Ψ` in order to evaluate to a runtime value of type `T`.
- **Pattern code** (`< T -| Ψ >`) *produces* a fresh context of runtime bindings `Ψ` whenever it successfully matches a scrutinee of type `T`.

Connecting a quoted pattern to a quoted expression body requires more than checking that their binding names and types happen to match: the compiler must know that the body is consuming the bindings produced by *this specific successful match*, rather than unrelated outer variables or bindings from an earlier match. A **quoted arm** preserves that match-to-body association as a single indivisible unit, keeping a rule's pattern, optional guard, control boundary, and success body coupled together so the entire rule can be composed and reused safely.

| Code Form | Contextual Interface / Notation | Role of Runtime Context `Ψ` | Runtime Trigger |
|---|---|---|---|
| Expression code | `< Ψ \|- T >` | Required input bindings supplied by the splice site | Executes when runtime control reaches the spliced expression |
| Pattern code | `< T -\| Ψ >` | Fresh output bindings delivered only when matching succeeds | Executes discrimination and guard when runtime matching reaches the spliced pattern |
| Quoted arm (`quote fn` clause) | `Arm(Γ; T; Ψ; U)` (analytical notation) | Internal success context connecting the arm's pattern to its guard and body under shared outer context `Γ` | Evaluates scrutinee once; runs body only if the arm's pattern and guard succeed |

Every quoted pattern is type-checked at **construction time** against its subject type and declared output interface. When spliced into a runtime construct, its exported bindings are **freshened** and lowered directly into the standard FCU/`BodyIr` pattern-matching pipeline. Pattern guards execute only when runtime matching actually tests the pattern—constructing a pattern quote never evaluates its guard. Exhaustiveness checking, failure-branch reachability, occurrence typing, and affine/drop resource checking all follow Flurry's ordinary pattern-matching rules (see [Pattern Matching](../control-flow/pattern-matching/index.md)). Exported output bindings never enter the subject expression's type scope prematurely, and internal binding names inside a quote never leak into the enclosing scope. Pattern splices and expression splices also share the same **single-hole restriction** inside any quotation body (see [Quoting Code and Controlling Generation Stages](quotation-and-stages.md)).

### Current Implementation Boundaries

Current `luna` supports pattern splicing for local pattern-code values, direct pattern quotes, and the foundational pattern-generator calls documented in the next section. The table below summarizes what is currently wired versus what belongs to the full specification contract that follows:

| Capability | Current Status | Normative Rule |
|---|---|---|
| Local pattern-code values (`const`), direct pattern quotes, basic `comptime fn` pattern generators | Wired | Checked at construction time; freshened on every splice into FCU/`BodyIr`. |
| Default output connection (`~<pattern>`) | Wired | Creates fresh success bindings using the interface names declared by the pattern code value. |
| Explicit output renaming (`~[left = first]<pattern>`) | Wired | May rename a subset of outputs while remaining outputs keep default connection; code aliases preserve interface names. |
| Duplicate splice target names (`~[left = x, right = x]<pattern>`) | Rejected | Always rejected; two distinct outputs are never silently merged into one binding. |
| Exporting one internal binding under multiple public names in quote substitution | Not yet supported | Current implementation rejects mapping one internal pattern binding to two public ports. |
| Paired directional checking (`< T -\| Ψ >` directly coupled to `< Ψ \|- U >`) | Pending | Full contract is specified below and governs final language semantics. |
| Runtime-dependent type rebinding across pattern freshening | Pending | Full contract requires dependent types exported by `Ψ` to rebind to each splice's fresh identities. |
| Full quoted arms (`quote fn` arm collections and dispatch protocols) | Pending | Full contract is specified below; current implementation boundaries never narrow the language specification. |

The full specification and examples in this chapter are preserved intact and are not pared back to match transitional implementation boundaries.

### Explicit Connection and Binding Freshening

The following executable example constructs a reusable pair pattern once and splices it twice with explicit output renamings:

```flurry
fn pair_check() -> bool {
    const pattern: < (bool, bool) -| left: bool, right: bool > = '<(left, right)>;
    let ~[left = first, right = second]<pattern> = (true, false);
    let ~[left = third, right = fourth]<pattern> = (false, true);
    first and not second and not third and fourth
}
```

Each splice creates completely independent runtime bindings (`first`/`second` for the first `let`, and `third`/`fourth` for the second `let`). Reusing `pattern` shares only the compile-time code structure; it never causes the two `let` declarations to alias or overwrite the same runtime storage.

At pattern-quote construction time, the compiler enforces four strict interface and capture invariants:

1. **Guaranteed output delivery**: Every public binding listed in the output interface `Ψ` must actually be produced on every successful match path of the pattern, and its inferred type must match the interface declaration.
2. **Explicit quote-level renaming**: An explicit quote substitution `'[public_name = internal_name]<pattern>` may expose an internal pattern binding under a different public interface name. (Exporting a single internal binding under multiple public names simultaneously is not yet supported in the current implementation.)
3. **No implicit outer runtime captures**: Standalone pattern code cannot implicitly capture outer runtime local variables. Data destructured by the pattern itself *is* in scope for the pattern's own `if` guard.
4. **Uniform structural coverage**: Nested pattern splices, disjunctive (`or`) patterns, and pattern aliases (`as`) all obey the same output-delivery, type, capture, and freshening checks.

The following counter-examples are rejected at construction or splice time:

```flurry
-- REJECTED: duplicate target name `same` cannot merge two distinct pattern outputs.
fn rejected_duplicate_target() -> bool {
    const pattern: < (bool, bool) -| left: bool, right: bool > = '<(left, right)>;
    let ~[left = same, right = same]<pattern> = (true, false);
    same
}

-- REJECTED: standalone pattern quote cannot implicitly capture outer runtime local `threshold`.
fn rejected_implicit_capture(threshold: u32) -> bool {
    const pattern: < u32 -| value: u32 > = '<value if value > threshold>;
    let ~<pattern> = 10u32 else { return false; };
    value > 0u32
}
```

### Default Connection, Shadowing, and Hygiene

Omitting the substitution brackets—or specifying only a subset of output ports—uses **default connection**, which introduces fresh bindings matching the remaining interface names:

| Splice Form on `pattern: < (bool, bool) -\| left: bool, right: bool >` | Bindings Introduced on Success | Behavior on Outer Same-Named Bindings |
|---|---|---|
| `let ~<pattern> = (true, false);` | `left: bool`, `right: bool` | Shadows any outer `left`/`right` in the inner scope without mutating them |
| `let ~[left = first]<pattern> = (true, false);` | `first: bool`, `right: bool` | Renames `left` to `first`; `right` uses default connection |
| `let ~[left = first, right = second]<pattern> = (true, false);` | `first: bool`, `second: bool` | Renames both outputs explicitly |

Hygiene guarantees that splicing a pattern never silently corrupts enclosing bindings or previously constructed code:

- **Shadowing without aliasing**: An outer binding with the same name as a spliced pattern output may be shadowed inside the success scope, but it never becomes a write target of the match. Once control leaves the inner scope, reads resolve to the original outer binding unchanged.
- **Stable provenance for earlier quotes**: An expression quote constructed *before* a pattern splice retains its original lexical binding identities and is never captured retroactively by a newly spliced pattern binding of the same name.
- **Failure-path isolation**: Subsequent arms of a `match` expression and the diverging `else` block of a `let ... else` statement cannot see any names from `Ψ`, because those bindings were never delivered on the failure path.

```flurry
fn hygiene_and_shadowing() -> bool {
    let left = true;
    const prior: < |- bool > = '(left);
    const pattern: < (bool, bool) -| left: bool, right: bool > = '<(left, right)>;
    let inner_ok = do {
        let ~<pattern> = (false, true);
        -- `left` is the fresh binding (`false`), while `~<prior>` still reads outer `left` (`true`).
        (not left) and right and ~<prior>
    };
    -- Outside the inner block, `left` still refers to the original outer `true`.
    inner_ok and left
}
```

### Direct Pattern Quotes, Disjunctions, and Aliases

A pattern quote may be spliced directly without first binding it to a named `const`:

- **Subject inference from scrutinee**: A direct pattern quote obtains its input subject type directly from the splice site's scrutinee—for example, `let ~<'<(left, right)>> = (true, false);` infers the subject type `(bool, bool)`.
- **Inferred vs. explicit output ports**:
  - When no quote substitution table is written, the pattern's own success bindings form its inferred output interface (`left: bool, right: bool`).
  - When a quote substitution table is provided, the ports in that table define the public outputs—for example, `let ~<'[flag = value]<value>> = true;` produces a single binding named `flag`.
- **Identical checking pipeline**: Direct pattern quotes undergo the exact same type checking, capture checking, and binding freshening as binding a `const` pattern first and splicing it afterward.
- **Standalone `const` declarations**: A standalone pattern `const` with no surrounding scrutinee cannot infer a subject type from context and therefore still requires an explicit `< T -| Ψ >` interface annotation.

```flurry
fn direct_quote_examples() -> bool {
    let ~<'<(left, right)>> = (true, false);
    let ~<'[flag = value]<value>> = true;
    left and not right and flag
}

-- Disjunctive (`or`) patterns and `as` aliases must deliver every declared output with matching types.
fn disjunctive_and_alias_pattern(pair: (bool, bool)) -> bool {
    const either: < (bool, bool) -| picked: bool > =
        '<((true, _ as picked) or (false, _ as picked))>;
    pair match {
        ~<either> => picked,
    }
}

-- REJECTED: standalone pattern `const` has no expected scrutinee and omits its interface annotation.
fn rejected_unannotated_const() {
    const missing_iface = '<(left, right)>;
}

-- REJECTED: second branch of `or` fails to bind the declared output `picked`.
fn rejected_inconsistent_or() {
    const broken: < (bool, bool) -| picked: bool > =
        '<((true, picked) or (false, _))>;
}
```

### Shared Execution-Stage Boundaries

Expression splices and pattern splices share the same two-stage execution discipline:

- Quoted runtime code may be spliced **only** in runtime positions (or inside a runtime quotation body, subject to the single-hole restriction).
- `comptime` functions, `comptime` callbacks, and required `comptime` evaluation contexts cannot execute a pattern splice directly against compile-time values.
- Constructing a pattern quote that splices another pattern code value inside its body (`'< (~<p>, right) >`) is valid at compile time because the splice lies inside a *future-executed runtime quotation* and obeys the normal single-hole rule.

```flurry
-- REJECTED: a runtime pattern quote cannot be spliced directly into comptime execution.
comptime fn rejected_comptime_splice() -> bool {
    const pattern: < bool -| flag: bool > = '<flag>;
    let ~<pattern> = true;
    flag
}
```

### Independent Control Boundaries

Both pattern quotes and expression quotes establish independent control boundaries during construction checking:

- **No escaping control transfers**: A `return`, `break`, or `continue` appearing inside a pattern guard cannot target an enclosing function or loop outside the quote—including an enclosing runtime lambda whose return type is still being inferred.
- **Local inner targets preserved**: Functions, lambdas, and loops declared *inside* the pattern guard retain their own local control targets normally.
- **State restoration after checking**: Once quote construction checking finishes, the outer environment's return-type inference state, enclosing loop targets, and capture set are fully restored. Checking a quoted code value must never alter the inferred type or control-flow semantics of subsequent outer statements.

```flurry
-- REJECTED: `return` inside a pattern guard cannot escape to the enclosing function `bad_guard`.
fn bad_guard(x: bool) -> bool {
    const pattern: < bool -| flag: bool > = '<flag if do { return false; }>;
    let ~<pattern> = x else { return true; };
    flag
}
```

---

## Pattern Generator Functions (Current Implementation and Contracts)

Compile-time functions (`comptime fn`) can compute, select, parameterize, and compose pattern code values. The subsections below specify the full set of currently wired generator mechanisms, their type-checking and evaluation rules, and the boundaries separating definition-site checking from invocation-time code construction.

### Basic Comptime Pattern Generators and Definition-Site Checking

An explicit `comptime fn` may declare a fixed contextual pattern interface `< T -| Ψ >` as its return type, accept positional data parameters, use local data bindings alongside `if` and `match` to pick a pattern, and forward to other pattern generators:

```flurry
comptime fn choose(enabled: bool) -> < bool -| flag: bool > {
    if enabled { '<true as flag> } else { '<false as flag> }
}

comptime fn forward(enabled: bool) -> < bool -| flag: bool > {
    choose(enabled)
}

fn selected_pattern() -> bool {
    const pattern = forward(true);
    true match {
        ~<pattern> => flag,
        _ => false,
    }
}
```

Every pattern generator obeys strict separation between **definition-site checking** and **invocation-time construction**:

1. **All-branch definition checking**: Every branch of a pattern generator is type-checked at definition time against the declared input subject and success-output interface, even if the generator is never called.
2. **Selected-branch invocation**: During an actual compile-time call, only the dynamically selected branch executes. Ordinary data expressions use the standard `comptime` evaluator and cannot read runtime arguments from callers.
3. **Isolated call frame and budget**: Each generator call executes in an isolated generator frame. Recursive pattern construction and template duplication consume the compiler's compile-time construction budget. Pattern generators emit no runtime entry point.
4. **Declaration pre-scanning of output names**: During declaration scanning, the compiler pre-collects the output binding names from function return pattern interfaces. Consequently, module-level forward calls, cross-file imports, and re-exports do not depend on HIR lowering order, and generic calls as well as local code aliases retain those output names. Pre-scanning collects *names only*; the actual pattern body, subject type, and every output type still undergo full elaboration checking.

| Generator Construct | Status in Pattern Generators | Notes |
|---|---|---|
| Positional and named optional data inputs | Supported | Evaluated in source order; defaults filled in declaration order. |
| Positional and named optional pattern-code inputs | Supported | Stored separately from ordinary interpreter data values. |
| Local data bindings, block tail results, explicit `return` | Supported | Early `return` checks interface and postconditions. |
| Complete `if` / `else`, `match` (with guards & destructuring), generator forwarding | Supported | All branches checked at definition time; only chosen branch constructed at call time. |
| Value-reference `self` methods (see [Mutable Comptime State](#mutable-comptime-state-value-reference-self-callbacks-and-segmented-snapshots)) | Supported (specific form) | Follows pointer-free `comptime` value-reference semantics. |
| General method forms beyond value-reference receivers, named code results, variadic pattern-code collections | Explicitly rejected (not yet wired) | Rejected cleanly with diagnostics rather than falling back to untyped behavior. |

### Immutable Value Clauses and Nominal Index Inference

Pattern generators support immutable value clauses (`.name: T = default` or `name: T` inside `where`) and may freely combine them with `Type` clauses and ordinary data parameters. Value clauses receive completed compile-time values at call sites, allowing the generator body to choose or parameterize patterns accordingly:

```flurry
comptime fn invert(flag: bool) -> bool { not flag }

comptime fn configured_pattern()
    -> < bool -| value: bool >
    where .enabled: bool = true,
          .wanted: bool = invert(enabled),
          ensures wanted != enabled
{
    '<value if value == wanted>
}

fn selected_value_pattern() -> bool {
    const p = configured_pattern<.enabled = false>();
    true match { ~<p> => value, _ => false }
}
```

Key rules governing value clauses in pattern generators:

- **Allowed domains**: A value parameter's type may depend on earlier `Type` parameters and may be any supported immutable nominal aggregate. Active mutable storage such as pointers cannot be supplied as value-clause arguments.
- **Dependent defaults and lazy completion**: A default value expression may call `comptime` functions and reference earlier clauses. If a default depends on type evidence that has not yet been inferred, it waits until inference completes; once completed, its value becomes available to later value or type defaults.
- **Override skipping vs. definition checking**: Supplying an explicit value-clause argument skips evaluating that clause's default expression at the call site, while definition-site checking still validates every default expression.
- **Nominal index inference vs. opaque normal-form heads**: Ordinary call arguments and result subjects can supply inference evidence for registered nominal indices. By contrast, opaque normal-form function heads possess no general invertibility rules; calls involving such heads may still require explicit value arguments, because the compiler never unfolds normal-form function bodies to reverse-engineer missing arguments.
- **Verification and freezing boundaries**: Value clauses enter the generator invocation's program-contract environment, so predicates referencing them proceed through the program-verification pipeline. Any value captured into a quoted pattern guard or discriminant must still be frozen—originating from a value clause never bypasses the stage boundary.

| Value-Clause Interaction | Rule |
|---|---|
| Dependent default waiting on `Type` inference | Defers evaluation until required type evidence resolves, then feeds subsequent clauses |
| Explicit named override (`.enabled = false`) | Skips runtime/comptime evaluation of the overridden default at the call site; definition check still verifies the default |
| Registered nominal index (e.g., `Flag<enabled>`) | Ordinary arguments and result subjects can contribute inference evidence for `enabled` |
| Opaque normal-form function head | Non-invertible; compiler never unfolds the function body to synthesize missing value arguments |
| Active mutable storage / pointers | Forbidden as value-clause arguments |
| Program contracts (`requires` / `ensures`) | Value clauses are visible inside entry/exit predicates of the generator |

```flurry
pure comptime fn Identity<T: Type> -> Type { T }

comptime fn exact_identity() -> < Identity<bool> -| value: Identity<bool> > {
    '<value>
}

-- REJECTED: normal-form head `Identity<bool>` does not unfold to `bool`.
fn rejected_nf_unfold() -> bool {
    const p: < bool -| value: bool > = exact_identity();
    let ~<p> = true;
    value
}
```

### Program Contracts (`requires`, `ensures`, and `'old`)

Data parameters of pattern generators may carry `requires` preconditions and `ensures` postconditions:

```flurry
comptime fn checked_binding(allowed: bool, .copy: bool = allowed)
    -> < T -| value: T >
    where T, requires allowed, ensures copy and allowed == allowed'old
{
    return '<value>;
}

fn checked_pattern() -> bool {
    let ~<checked_binding(true)> = true;
    value
}
```

Contract checking follows a strict lifecycle across definition time and invocation time:

| Phase / Event | Behavior |
|---|---|
| Definition-site checking | Validates predicate types and stage legality without executing predicates over unknown data. |
| Entry (after defaults complete) | Evaluates `requires` preconditions against the finalized argument values and captures `'old` entry snapshots. |
| Normal return or explicit early `return` | Evaluates `ensures` postconditions; early `return` never bypasses postcondition verification. |
| Diverging body | No return exit occurs, so postconditions do not execute. |
| Separation from type constraints | Program predicates reuse the program-verification and `comptime` evaluation paths; type propositions remain handled by the type-constraint system. |

Crucially, bindings exported in the pattern's output interface `Ψ` (such as `value` in `< T -| value: T >`) do **not** exist during the compile-time generator call—they are produced only when the generated pattern later matches a runtime scrutinee. Therefore, pattern outputs cannot appear in a generator's `requires` or `ensures` predicates:

```flurry
-- REJECTED: `value` is a future runtime pattern output, not an input to generator contracts.
comptime fn bad_contract(expected: bool)
    -> < bool -| value: bool >
    where ensures value == expected
{
    '<value if value == expected>
}
```

### Type Clauses, Type Defaults, Trait Bounds, and Bidirectional Inference

Pattern generators support `Type` clauses, default `Type` clauses, and trait bounds on `where` parameters. Type defaults follow Flurry's ordinary function type-argument completion rules:

- A default type expression may reference earlier type parameters, but self-references and forward references to later parameters are rejected.
- Dependent type defaults are filled in after type inference finishes and may be overridden by explicit named type arguments.
- Type defaults never unfold normal-form heads (for example, `Identity<bool>` is never equated to `bool` by expanding its body).
- Even if a generator is never called, definition-site checking validates all default type expressions.

```flurry
comptime fn default_binding(input: T)
    -> < U -| value: U > where T, .U: Type = T
{
    '<value>
}

fn default_pattern() -> bool {
    const p = default_binding(true);
    let ~<p> = true;
    value
}
```

Type arguments may be supplied explicitly or inferred from completed data arguments, completed pattern arguments, or surrounding result contexts:

```flurry
comptime fn binding_pattern() -> < T -| value: T > where T {
    '<value>
}

comptime fn pair_pattern(p: < T -| value: T >)
    -> < (T, bool) -| value: T, flag: bool > where T
{
    '<(~<p>, flag)>
}

fn use_generic_pattern() -> bool {
    const base = binding_pattern<bool>();
    const pair = pair_pattern(base);
    let ~<pair> = (true, false);
    value and not flag
}
```

#### Result-Context Inference and Subject-First Targeting

Internal type substitution and call-site type-application checking reuse the compiler's standard generic machinery, enforcing trait bounds after inference completes and keeping normal-form heads opaque. In addition to explicit arguments and completed argument values, type inference draws evidence from three **result contexts**:

1. **Direct splice subjects**: In `let ~<binding_pattern()> = true;`, the scrutinee `true` supplies `bool` as the pattern subject, inferring `T = bool`. Compound subjects (tuples, structs, enum payloads) participate recursively.
2. **Explicit pattern binding interfaces**: A `const p: < u8 -| value: u8 > = binding_pattern();` supplies both subject and output types.
3. **Outer pattern generator return interfaces**: Returning `binding_pattern()` from a generator whose return type is `< u8 -| value: u8 >` constrains `T` to `u8`.

Explicit type arguments must remain consistent with any known subject context, and trait bounds are always checked once inference settles. Crucially, these subject contexts participate **before** ordinary data arguments are checked: if the pattern subject is already known to be `u8` and a data parameter of the generator shares the same type variable `T`, an untyped integer literal passed to that data parameter receives `u8` as its target type. The same rule extends to variadic elements, spread packets, and attribute fields—without widening numeric ranges or bypassing consistency checks for explicit type arguments or trait bounds. Any type defaults completed early are reused by subsequent checks.

#### Side-Effect-Free Inter-Argument Type Probing

Arguments within a single generator call can also supply type evidence to one another. Before evaluating arguments in source order, the compiler probes known data-argument types and existing pattern-code interfaces so that a later known type can constrain an earlier untyped literal:

```flurry
comptime fn known_number() -> u8 { 42 }

comptime fn choose_numeric(first: T, second: T)
    -> < bool -| value: bool > where T
{
    '<value>
}

fn inferred_numeric_pattern() -> bool {
    const p = choose_numeric(17, known_number());
    let ~<p> = true;
    value
}
```

In `choose_numeric(17, known_number())`, the return signature of `known_number` establishes `T = u8` during probing, so `17` is checked against `u8`. During actual compile-time evaluation, however, argument execution strictly preserves **left-to-right source order** (`17` first, then `known_number()`). Probing never invokes packet producers or callbacks and never triggers argument side effects prematurely. Known elements inside variadics may provide partial tuple context, while every argument and the complete interface are still checked afterward.

Changing `17` to an out-of-range literal must be rejected:

```flurry
-- REJECTED: `known_number()` fixes `T = u8`, and `256` overflows `u8`.
fn rejected_numeric_overflow() -> bool {
    const p = choose_numeric(256, known_number());
    let ~<p> = true;
    value
}
```

A call that provides neither argument evidence nor any of the result contexts above still requires explicit type arguments or declared type defaults.

### Optional Parameters, Tuple Spread (`...packet`), Data Variadics, and Attribute Records

Pattern generators support the full compile-time parameter-routing surface for data and pattern arguments (see also [Parameters and Call Binding](../functions/parameters.md)):

#### Named Optional Parameters with Dependent Defaults

Named optional parameters (`.name: T = default`) may construct either data defaults or pattern-code defaults from earlier parameters:

```flurry
comptime fn choose_pattern(
    first: bool,
    .second: bool = first,
    .pattern: < bool -| value: bool > = '<value if value == second>,
) -> < bool -| value: bool > {
    pattern
}
```

#### Call-Site Tuple Spread (`...packet`)

At a call site, `...packet` distributes a compile-time tuple packet across fixed parameter slots and may be mixed with positional and named arguments:

```flurry
comptime fn settings() -> Tuple<bool, bool> { (true, false) }

comptime fn selected(first: bool, second: bool, .enabled: bool = true)
    -> < bool -| value: bool >
{
    '<value if value == (enabled and first and not second)>
}

fn expanded_pattern() -> bool {
    const p = selected(...settings());
    true match { ~<p> => value, _ => false }
}
```

Spread semantics enforce five strict guarantees:

- **Single evaluation in source order**: The packet producer evaluates exactly once at its source position—even when spreading a zero-element empty tuple.
- **Target checking and inference**: Known target parameter types check literals inside the packet, packet element types participate in generic type inference, and any omitted optional slots are filled afterward in declaration order.
- **Direct tuple literal vs. evaluated packet**: Each element of a direct tuple literal written at the call site is treated as an individual argument and may therefore contain pattern-code arguments. By contrast, a tuple packet produced by the ordinary data evaluator carries only data and cannot impersonate pattern-code evidence.
- **Strict rejections**: Non-tuple spread operands, arity mismatches, duplicate supply of an already-bound slot, and runtime packet producers are all rejected.
- **Declaration-side boundary**: Declaration-side variadic collection supports tuple data collections; variadic collections of pattern code remain pending.

#### Declaration-Side Data Variadics (`...items`)

A data variadic parameter `...items` collects remaining positional arguments into a single tuple input:

```flurry
comptime fn collected(...items: Tuple<bool, bool>, .copy: Tuple<bool, bool> = items)
    -> < bool -| value: bool >
{
    let (first, second) = copy;
    let wanted = first and not second;
    '<value if value == wanted>
}

fn collected_pattern() -> bool {
    const p = collected(true, false);
    true match { ~<p> => value, _ => false }
}
```

- The variadic parameter may declare either a fixed tuple type (providing per-element checking context) or a `Type` parameter that receives the inferred full tuple type. An empty variadic collection is still a valid empty tuple input.
- Subsequent default parameters (such as `.copy = items`) may reference the completed collected tuple.
- Supplying `.items = packet` by name provides the entire collection at once and cannot be combined with duplicate positional elements.
- When a `Tuple` constructor is registered, the collected result preserves that normal-form head.
- **Source-order evaluation preserved**: Collection never reorders side effects. Elements interspersed with named arguments still execute at their respective source positions before being assembled into one tuple input, preserving the object identity of any tracked handles or references within the collection.

#### Attribute Record Variadics (`{ name: value, ... }`)

Attribute-call syntax collects named fields into the unique available record variadic slot:

```flurry
pure comptime fn schema(...fields: T) -> T where T { fields }

const OPTIONS = schema { enabled: true };
typealias Options = OPTIONS'type;

comptime fn configured(...options: Options) -> < bool -| value: bool > {
    let enabled = options.enabled;
    '<value if value == enabled>
}

fn configured_pattern() -> bool {
    const p = configured { enabled: true };
    true match { ~<p> => value, _ => false }
}
```

- Explicit type arguments determine slot types first, allowing a single call to collect positional arguments into a tuple variadic and attribute fields into a record variadic simultaneously.
- Each field evaluates independently at its source position rather than jumping over intervening data or code arguments merely because the fields assemble into one record.
- A fixed record type provides per-field checking context; duplicate fields, unknown fields, missing required fields, and ambiguous record variadic slots are all rejected.
- Attribute collections participate in type inference and may be referenced by subsequent default parameters. The entire call still produces compile-time pattern code; using attribute-call syntax never promotes an ordinary compile-time record into a runtime value.

#### Summary of Call-Site Routing, Evaluation Order, and Rejections

| Call Mechanism | Evaluation Timing | Generic Inference Participation | Key Rejection Conditions |
|---|---|---|---|
| Positional & named arguments | Strictly left-to-right source order (after side-effect-free type probing) | Known argument types and pattern interfaces constrain type parameters | Missing required slot, duplicate slot supply, unknown named parameter |
| Call-site tuple spread `...packet` | Producer runs once at its source position (even if empty) | Packet element types participate in inference; target slot types check literals | Non-tuple packet, arity mismatch, duplicate slot, runtime packet producer, data packet impersonating pattern code |
| Tuple variadic `...items` | Interspersed positional arguments evaluate at their source positions before assembly | Infers full tuple type when parameter type is a `Type` variable; preserves registered `Tuple` head | Supplying both positional elements and `.items = packet` |
| Attribute record `{ k: v, ... }` | Each field evaluates at its own source position before assembly | Contributes record field types; visible to later default parameters | Duplicate field, unknown field, missing required field, ambiguous record variadic slot |
| Omitted optional defaults | Evaluated after all explicit arguments, in declaration order | Dependent defaults wait for inferred type/value evidence | Forward reference to later parameters; explicit override skips execution |

```flurry
-- REJECTED: supplying both positional arguments and `.items = ...` duplicates the variadic slot.
fn rejected_duplicate_variadic() -> bool {
    const p = collected(true, .items = (true, false));
    true match { ~<p> => value, _ => false }
}
```

### Mutable Comptime State, Value-Reference `self`, Callbacks, and Segmented Snapshots

Within a compile-time invocation, pattern-generator data parameters and value-reference receivers (`self`) may update compile-time data state and accept valid same-package `comptime` callbacks. Flurry's `comptime` stage has **no source-level pointers, `.ref`, or `.*`**: direct arguments, value-reference `self` methods, default parameters, generator forwarding, and spread packets all obey unified value and value-reference semantics.

```flurry
struct State { flag: bool }

impl State {
    comptime fn remember(self) -> < bool -| value: bool > {
        let wanted = self.flag;
        self.flag = not wanted;
        '<value if value == wanted>
    }
}
```

Key rules for mutable compile-time state and callbacks:

1. **Freezable capture boundary**: Entry and exit contracts may inspect this compile-time data. However, the returned pattern quote may ultimately capture only **freezable** data values; runtime pointers and invalid callbacks can never cross from `comptime` into runtime patterns.
2. **Value freezing in `remember`**: `remember` first reads the current `self.flag` into the immutable binding `wanted`, and then flips caller state through value-reference `self`. The returned pattern freezes the `bool` stored in `wanted`; subsequent mutations to `State` do not alter the predicate of the already-generated pattern.
3. **Rejection of live mutable receivers in guards**: Directly referencing an unread mutable receiver or invalid live `comptime` state inside a pattern quote's guard is rejected.
4. **Segmented data snapshots**: When a generator executes data computations in segments, each segment entry checks currently readable scalar and struct snapshots under the construction budget so subsequent computations observe the current values of the active invocation. Writes and calls invalidate stale facts according to program-verification rules rather than blindly carrying earlier segment conditions into later segments. Snapshots never grant `Copy` or ownership.
5. **Unified parameter evaluation and routing**: Across all generator calls, explicit arguments evaluate first in source order, and missing optional defaults are then computed in declaration order with visibility restricted to earlier parameters. Explicit overrides skip evaluating the overridden default, though definition checking still validates every default expression. `implicit` parameters currently support explicit named supply (automatic ambient provider search is not yet active here). Missing required inputs, duplicate supplies, and unknown named slots are all rejected.

```flurry
-- REJECTED: guard directly references live value-reference `self` instead of a frozen scalar value.
impl State {
    comptime fn bad_remember(self) -> < bool -| value: bool > {
        '<value if value == self.flag>
    }
}
```

### Local Code Bindings (`const` and `var`), Control Flow, and Conditional Code Construction

#### Local `const` Pattern Bindings and Aliases

Inside a generator, local `const` declarations can hold pattern code values, establish aliases, and return them. A direct pattern quote in a local binding requires an explicit pattern interface annotation, whereas generator calls and aliases inherit their interface automatically:

```flurry
comptime fn cached_matching(expected: bool) -> < bool -| value: bool > {
    const pattern: < bool -| value: bool > = '<value if value == expected>;
    const alias = pattern;
    alias
}
```

These compile-time code values never enter runtime storage. Bindings declared inside branches follow ordinary lexical scope, and returned pattern code retains both its checked interface and its completed structure. Expression-code generators may likewise bind local pattern code and splice it into constructed runtime quotes; patterns that still depend on abstract generator data participate in definition checking through interface evidence.

#### Statement Control Flow in Generators

Pattern generators share the full statement control-flow model of expression generators: data reassignment, struct field writes, `while` loops, supported `inline` range loops, `break`/`continue`, labeled loop transfers, and early `return` inside branches. A generator can iterate over ordinary compile-time data and construct its pattern from the final computed state:

```flurry
comptime fn parity_pattern(count: u8) -> < bool -| value: bool > {
    var remaining = count;
    var expected = true;
    while remaining > 0 {
        remaining -= 1;
        expected = not expected;
    }
    '<value if value == expected>
}
```

Definition checking traverses loop bodies and unreachable statements to validate every return interface without executing the loop. All reachable finite exits must return pattern code; infinite loops may pass definition checking, while actual invocation remains bounded by the construction budget. When multiple returns exist across branches, definition checking records only their common interface evidence and never infers exhaustiveness from the first candidate pattern. In `let ... else`, the failure branch may early-return a pattern, while success bindings enter only the success path.

#### Mutable Local `var` Pattern Bindings

Inside a generator, `var` may also store pattern code. Reassignment must preserve the declared subject and success-output interface, accepting direct quotes, other code bindings, or generator results. A `const` alias snapshots the code value present when the alias was created and does **not** track subsequent writes to the `var`:

```flurry
comptime fn selected_pattern(flag: bool) -> < bool -| value: bool > {
    var pattern: < bool -| value: bool > = '<false as value>;
    if flag { pattern = '<true as value>; }
    pattern
}
```

| Binding Kind | Context Allowed | Reassignment | Alias Behavior | Definition-Site Evidence After Write |
|---|---|---|---|---|
| `const` | Generator & runtime positions | Forbidden | Shares the exact code value & interface | Preserves known code structure or interface evidence |
| `var` | Generator (`comptime`) only | Allowed with identical `< T -\| Ψ >` | Earlier `const` alias keeps pre-write value | Conservatively degrades to interface evidence only; cannot prove irrefutability |

At invocation time, only writes along the actually executed path take effect. During definition checking, once a `var` pattern binding is written, the compiler conservatively retains only interface evidence rather than treating any single candidate write as proving irrefutability; such evidence may still be checked in pattern quotes and expression quotes, but never serves as finalized matching behavior. Pattern-code declarations in runtime positions always use `const`.

#### Conditional Code Construction (`if`, `match`, `when`, and Blocks)

Local pattern bindings with an explicit interface, assignments to existing `var` pattern bindings, and pattern-code call arguments may all construct code using `if`, `match`, `when`, or block expressions. The expected interface flows from the binding annotation, the existing `var` interface, or the callee parameter interface respectively:

```flurry
comptime fn conditional_pattern(flag: bool) -> < bool -| value: bool > {
    var pattern: < bool -| value: bool > =
        if flag { '<true as value> } else { '<false as value> };
    pattern = when {
        flag => '<true as value>,
        else => '<false as value>,
    };
    pattern
}
```

- A `when` expression returning pattern code **must** include an `else` arm.
- Definition checking validates all branches; invocation evaluates conditions in order and stops as soon as one branch matches without evaluating later conditions or constructing unselected code.
- `inline if`, `inline when`, and `inline match` follow the exact same construction rules.
- Local conditional initializers currently require an explicit pattern interface annotation; unannotated simple code aliases and direct generator calls still infer their interfaces.

#### Guarded `let ... else` Over Pattern Code

A guarded `let ... else` may bind an entire pattern-code value:

```flurry
comptime fn guarded_pattern(flag: bool) -> < bool -| value: bool > {
    const input: < bool -| value: bool > = '<true as value>;
    let chosen if flag = input else { return '<false as value>; };
    chosen
}
```

The initializer evaluates before the guard, each exactly once. If the guard fails, the failure path does not see `chosen` (and retains visibility of any outer binding with that name). The `else` block must diverge (for example, returning another pattern or breaking out of an enclosing loop). Definition checking validates the initializer, the guard, and the failure branch independently; the success binding's interface never substitutes for checking the result interface of the diverging failure exit.

### Pattern-Code Parameters, Abstract Pattern-Code Evidence, and Cross-Kind Composition

#### Passing Pattern Code as Parameters

Pattern code can be passed as a fixed-interface positional (or named optional) parameter accepting local pattern bindings, direct pattern quotes, or results of other pattern generators. Pattern-code parameters are stored separately from ordinary data inputs and are never encoded as ordinary interpreter data values:

```flurry
comptime fn select_pattern(
    flag: bool,
    yes: < bool -| value: bool >,
    no: < bool -| value: bool >,
) -> < bool -| value: bool > {
    if flag { yes } else { no }
}

fn selected_argument() -> bool {
    const pattern = select_pattern(true, '<true as value>, '<false as value>);
    true match { ~<pattern> => value, _ => false }
}
```

At every call site, the compiler checks the subject type, output names, and each output type; direct pattern quotes passed as arguments infer their subject type from the parameter's declared interface. Pattern parameters may be returned directly, bound to local aliases, or forwarded to other generators. At definition time, a pattern parameter carries only **interface evidence** and cannot claim concrete matching behavior or exhaustiveness. Finalized patterns returned from concrete invocations can be spliced into runtime positions.

#### Composing Abstract Pattern Parameters Inside Pattern Quotes

A pattern quote may splice a pattern parameter that carries only interface evidence in order to build larger composite patterns (tuples, enum payloads, struct destructurings, and guarded patterns):

```flurry
comptime fn pair_pattern(p: < bool -| value: bool >)
    -> < (bool, bool) -| left: bool, right: bool >
{
    '<(~[value = left]<p>, right)>
}
```

Definition checking tracks the unknown spliced component using dedicated **pattern-code evidence**:

| Property | Concrete Pattern | Wildcard `_` | Pattern-Code Evidence (Abstract Parameter / Unresolved Branch) |
|---|---|---|---|
| Delivers declared `Ψ` outputs for downstream guards and bodies | Yes | No | Yes (interface bindings only) |
| Contributes to `match` exhaustiveness or `let` irrefutability | Per pattern structure | Always exhaustive/irrefutable | **Never** (0 exhaustiveness contribution) |
| Allowed to enter runtime executor or materialized IR | Yes | Yes | **Never** (replaced by concrete pattern upon invocation) |
| Obeys single-hole rule when spliced inside a quote | Yes | N/A | Yes |

Additional composition rules for pattern parameters:

- A construction containing pattern-code evidence preserves only its checked interface at definition time. When an actual invocation supplies concrete pattern code, the compiler reconstructs a normal pattern and freshens all bindings.
- Pattern parameters support default connection (`~<p>` delivers the output names declared by the parameter interface, and aliases inherit the same interface).
- Explicit substitution may rename a subset of outputs while remaining outputs continue using default connection; if renaming and default connection collide on the same target name, the splice is rejected.
- Declaring a pattern parameter never injects its success outputs `Ψ` into the generator function's outer scope prematurely.

```flurry
-- REJECTED: violates the single-hole rule by splicing two pattern parameters inside one pattern quote.
comptime fn rejected_two_holes(
    p: < bool -| left: bool >,
    q: < bool -| right: bool >,
) -> < (bool, bool) -| left: bool, right: bool > {
    '< (~<p>, ~<q>) >
}

-- REJECTED: renaming `left` to `right` collides with the default-connected `right` output.
comptime fn rejected_default_collision(
    p: < (bool, bool) -| left: bool, right: bool >,
) -> < (bool, bool) -| right: bool > {
    '< ~[left = right]<p> >
}
```

#### Expression Generators Accepting Pattern-Code Parameters

Generators that return expression code (`< Γ |- R >`) can accept pattern-code parameters so callers supply custom matching rules:

```flurry
comptime fn accepts_pattern(p: < T -| value: T >)
    -> < input: T |- bool > where T
{
    '(input match { ~<p> => true, _ => false })
}
```

- Existing pattern-code subjects and output types participate in type-parameter inference (`T`).
- Pattern parameters share the expression-generator parameter-routing pipeline: named optional inputs, default patterns, earlier parameters referenced in later defaults, and explicit overrides. Default patterns are constructed only when omitted; overriding a default skips constructing it.
- Trait code methods preserve pattern-input kind and full contextual interfaces—ordinary data parameters cannot substitute for pattern-code parameters, and method forwarding checks subject, output names, and output types.
- Pattern-code variadic collections and spread inputs are not yet implemented.

#### `match` Inside Pattern Generators and Abstract Branch Conservatism

Pattern generators may dispatch on compile-time data using `match`, reusing Flurry's ordinary pattern-checking and exhaustiveness rules. Definition checking validates every arm; invocation evaluates the scrutinee once, tests arms and guards in order, and constructs only the selected arm's pattern code. Data destructured by the compile-time `match` can enter the generated pattern's guard:

```flurry
enum Mode { equal(bool), different(bool), all }

comptime fn choose_mode(mode: Mode) -> < bool -| value: bool > {
    mode match {
        .equal(expected) => '<value if value == expected>,
        .different(expected) => '<value if value != expected>,
        .all => '<value>,
    }
}

fn selected_mode() -> bool {
    const pattern = choose_mode(Mode.equal(true));
    true match { ~<pattern> => value, _ => false }
}
```

When an abstract input prevents definition checking from deciding which `if` or `match` arm will run, the compiler retains **only the shared interface**—never the matching behavior of the first candidate arm. For instance, if one branch returns an irrefutable binding pattern (`'<value>`) and another returns a refutable literal pattern (`'<true as value>`), definition checking must not rely on the first branch to approve a subsequent irrefutable `let` without an `else` clause.

#### Lifting Generator Data into Discriminants and Guards

Compile-time data computed inside a generator may be lifted into pattern guards or pinned as exact pattern discriminants via `< expr >`:

```flurry
comptime fn matching(expected: bool) -> < bool -| value: bool > {
    '<value if value == expected>
}

comptime fn literal(expected: char) -> < char -| > {
    '< < expected > >
}

fn matches_a() -> bool {
    const pattern = literal('a');
    'a' match { ~<pattern> => true, _ => false }
}
```

- At definition time, the compiler verifies the pattern structure and output types, but while parameter values remain unknown it keeps only interface evidence and never stores an executable pattern holding live generator locals.
- Actual invocation constructs the pattern with that specific call's completed data; discriminants and guard data from separate calls never leak into one another.
- Struct data may participate in guards through field reads, and runtime function declaration identities may be passed as guard callbacks whose actual invocation occurs during runtime matching. `comptime` callbacks cannot be invoked inside runtime guards through this mechanism.

```flurry
fn is_even(n: u32) -> bool { (n % 2u32) == 0u32 }

comptime fn guarded_by_runtime_fn(check: fn(u32) -> bool) -> < u32 -| value: u32 > {
    '<value if check(value)>
}

fn match_even(input: u32) -> u32 {
    const p = guarded_by_runtime_fn(is_even);
    input match {
        ~<p> => value,
        _ => 0u32,
    }
}

-- REJECTED: a `comptime` callback cannot be invoked inside a runtime pattern guard.
comptime fn ct_only(n: u32) -> bool { n > 0u32 }

comptime fn bad_ct_guard(check: comptime fn(u32) -> bool) -> < u32 -| value: u32 > {
    '<value if check(value)>
}
```

#### Expression Quotes Consuming Abstract Pattern-Code Evidence

An expression quote inside a generator can splice a pattern whose concrete body depends on abstract generator parameters, provided the surrounding runtime construct remains sound without relying on the unknown pattern's exhaustiveness:

```flurry
comptime fn matcher(expected: bool) -> < input: bool |- bool > {
    const pattern = matching(expected);
    '(input match {
        ~<pattern> => value,
        _ => false,
    })
}
```

Because `pattern` carries only interface evidence at definition time:

- The `_ => false` fallback satisfies `match` exhaustiveness, and a `let ~<pattern> = input else { ... };` with a diverging `else` block is likewise accepted.
- A plain `let ~<pattern> = input;` with no `else` branch is **rejected** at definition time because unknown pattern evidence can never prove irrefutability:

```flurry
-- REJECTED: `pattern` carries only abstract interface evidence at definition time
-- and cannot prove irrefutability for a `let` without `else`.
comptime fn bad_irrefutable(expected: bool) -> < input: bool |- bool > {
    const pattern = matching(expected);
    '( do {
        let ~<pattern> = input;
        value
    } )
}
```

At definition time, the compiler saves only the expression code's interface—never an executable body containing unresolved pattern evidence. During concrete invocation, the finalized pattern is spliced into the expression quote, and the resulting runtime program undergoes normal exhaustiveness, resource, and stage verification. Any lambda created inside the runtime quote belongs strictly to that runtime boundary and is never misclassified as a `comptime` callable simply because the enclosing generator is a `comptime fn`.

---

## Grammar

```text
contextual_pattern_type -> < expr -| runtime_binding* >
quote_pattern -> '<pattern> | '[ substitution* ] <pattern>
splice_pattern -> ~<expr> | ~[ substitution* ] <expr>
case_param -> case pattern
quote_function -> quote fn id(parameter*) (-> result)? clauses? (block | (= expr))?
```

### Precedence, Quoted Arms, and Delimiter Disambiguation

- **Pattern precedence and grouping**: Internal pattern structure, `or` alternation, `as` aliases, `if` guards, and grouping parentheses follow [Pattern Matching: Pattern Precedence, Grouping Parentheses, and Negation (`not`)](../control-flow/pattern-matching/index.md#pattern-precedence-grouping-parentheses-and-negation-not).
- **No separate arm-quoting keyword**: Quoted arms are expressed directly through `quote fn` declarations and function-level `case` parameters (`case_param`) rather than introducing a separate arm-quoting keyword (see also [Quote Functions and Templates](quote-functions-and-templates.md) and [Function-Level Patterns](../functions/pattern-functions.md)).
- **Disambiguating `-|` across contexts**: Inside the syntactic boundary of `contextual_pattern_type` (`< expr -| runtime_binding* >`), the token sequence `-|` is lexed and parsed exclusively as the CMTT pattern-context delimiter separating the subject type from the success output context `Ψ`. It is never confused with the expression-level saturating-subtraction separated operator `-|` (see [Operators and Suffix Protocols](../basics/operators.md)).

| Token Sequence | Syntactic Context | Meaning |
|---|---|---|
| `-\|` inside `< expr -\| runtime_binding* >` | Contextual pattern type | Separates subject type `T` (left) from exported success bindings `Ψ` (right) |
| `-\|` inside an ordinary expression (`a -\| b`) | Expression operator | Saturating subtraction separated operator |
| `\|-` inside `< runtime_binding* \|- expr >` | Contextual expression type | Separates required runtime input bindings `Ψ` (left) from result type `T` (right) |

---

## Formal Specification

### Input Subject and Success Output Context

The contextual pattern type `< T -| Ψ >` describes compile-time pattern code that matches a runtime scrutinee of type `T`:

- **Success vs. failure semantics**: When runtime matching succeeds, the pattern delivers a fresh instance of every binding declared in `Ψ`. When matching fails, none of the bindings in `Ψ` exist on the failure path.
- **Interface, not pre-allocated storage**: The context `Ψ` appearing in `< T -| Ψ >` is a compile-time *output interface*, not a set of runtime objects already allocated when the quoted pattern is constructed.
- **No hidden runtime local inputs**: The public interface of a standalone quoted pattern cannot secretly depend on additional runtime local variables from its construction site. Whenever a matching rule genuinely depends on external runtime thresholds, handles, or storage identities, that shared context `Γ` must be delivered explicitly in the enclosing rule interface and made available to both the pattern and its associated body.
- **Fresh identity per splice and dependent-type rebinding**: Every pattern splice `~<p>` or `~[...]<p>` allocates fresh runtime binding identities for all outputs in `Ψ`. Reusing the same pattern code value across two splice sites never causes two matches to share a runtime variable. Any runtime-dependent types exported by the pattern (for example, types indexed by a runtime allocator identity or dependent witness bound by the pattern) are simultaneously updated to refer to that splice site's newly freshened identities.

#### Construction-Time vs. Splice-Time Checking Flow

Elaborating a quoted pattern splits cleanly into two non-overlapping phases:

1. **At construction (`'<pat>` or `'[sub*]<pat>` against `< T -| Ψ >`)**:
   - Bindings introduced by `pat` are checked against subject type `T` without exposing `Ψ` to `T` or to the enclosing outer scope.
   - Any guard `if cond` inside `pat` is checked in an isolated control boundary with visibility limited to bindings destructured by `pat` and frozen compile-time data (no implicit outer runtime locals, no escaping `return`/`break`/`continue`).
   - Every public port declared in `Ψ` (mapped through `sub*` when present) is verified to be definitely bound on every successful path of `pat` with a compatible type.
2. **At splice (`~<p>` or `~[rename*]<p>` in a runtime construct)**:
   - The compiler verifies that the splice resides in a valid runtime stage (or inside a runtime quotation obeying the single-hole budget) and that the scrutinee matches subject type `T`.
   - Every port in `Ψ` receives a fresh internal runtime binding identity; target names are determined by `rename*` plus default connection for unrenamed ports, rejecting duplicate target names.
   - Dependent types mentioning bindings in `Ψ` are rebound simultaneously to the newly allocated identities.
   - The resulting pattern enters ordinary FCU/`BodyIr` checking for exhaustiveness, occurrence typing, failure-branch isolation, and move/drop resource safety.

### Paired Directional Checking

When a generator interface explicitly requires both a pattern `< T -| Ψ >` and an expression body `< Ψ |- U >` coupled on the same context `Ψ`, the elaborator performs **paired directional checking**:

1. **Determine the pattern output interface first**: Elaborate the pattern code against subject `T` to establish the exact success output context `Ψ` (names, types, and internal dependencies).
2. **Check the expression body in that virtual context**: Elaborate the expression code under the virtual input context `Ψ`. Every identifier in the body matching a binding in `Ψ` resolves to the interface-granted binding rather than any outer variable that happens to share the same spelling.

Two critical boundaries govern paired checking:

- **No accidental pairing in ordinary tuples**: Placing a pattern quote and an expression quote side by side inside an ordinary tuple literal (`('<x>, '(x + 1u32))`) never establishes paired directional checking automatically. Without a pairing interface, explicit substitution, or complete quoted arm, `'(x + 1u32)` resolves `x` in its own outer environment (or fails if no `x` is in scope) rather than silently inheriting the pattern's output context.
- **Resource cleanup for unused exports**: A pattern may legally export bindings in `Ψ` that the paired body does not consume. Those unused bindings remain owned runtime values on the success path and must still fulfill their normal affine/drop cleanup obligations (see [Drop Elaboration](../resource-management/drop-elaboration.md) and [Moves and Initialization](../resource-management/moves-and-initialization.md)).

| Pairing Mechanism | Establishes `< T -\| Ψ >` -> `< Ψ \|- U >` Coupling? | Notes |
|---|---|---|
| Target generator signature coupling `Ψ` across pattern and body parameters | Yes | Pattern interface determines `Ψ` first; body is checked under virtual `Ψ` |
| Complete quoted arm (`quote fn` with `case` parameter) | Yes | Pattern, guard, and body are checked and stored as one indivisible unit |
| Explicit splice connection (`~<pattern>` followed by `~<body>` in the same success scope) | Yes (at splice site) | Standard lexical/substitution connection after freshening |
| Ordinary tuple `('<x>, '(x + 1u32))` without a pairing interface | **No** | Elements are independent; no implicit cross-element context flow |

### Complete Arm Interface

Internally, the specification denotes a complete quoted arm using the four-part analytical form:

```text
Arm(Γ; T; Ψ; U)
```

This notation reads: under shared outer runtime context `Γ`, the arm matches a scrutinee of type `T`, produces a fresh local success context `Ψ` if the pattern and guard succeed, and evaluates its success body under the combined context `Γ, Ψ` to deliver a result of type `U`. `Arm` is an internal specification notation for reasoning about elaboration and soundness—it is **not** a public surface type factory.

A quoted arm enforces two structural invariants:

- **Indivisible preservation of pattern, guard, body, and control**: A quoted arm stores its pattern, guard, success body, and control-flow relationship as a single code unit. Callers cannot rip out the body as a standalone closed expression and attempt to patch its missing inputs with same-named ambient variables.
- **Per-arm existential `Ψ`**: Different arms belonging to the same rule collection or `quote fn` may declare completely different local binding contexts `Ψ_1`, `Ψ_2`, ..., `Ψ_k`. Only their shared outer interface `Γ`, scrutinee type `T`, and joined result type `U` (including error and effect rows) need to align with the target dispatch site.

| Component of `Arm(Γ; T; Ψ; U)` | Shared Across Arms in One Dispatch? | Visibility |
|---|---|---|
| Outer context `Γ` | Yes (or supplied per call contract) | Visible to pattern, guard, and success body |
| Scrutinee type `T` | Yes | Input subject matched by the pattern |
| Success bindings `Ψ` | **No** (private to each arm) | Visible only to this arm's guard and success body; absent from all other arms |
| Result type `U` | Yes (must join at target `match`) | Delivered by the arm's success body |

### Rule Collections

Template arm-splicing protocols provide finite collections of quoted arms together with an explicit dispatch contract:

- **Local non-exhaustiveness vs. global exhaustiveness**: An individual rule that is explicitly permitted to be non-exhaustive does not bear responsibility for covering every inhabitant of `T` on its own. Once assembled into a target `match` (or `quote fn` dispatch), however, the composed collection must satisfy the target construct's full exhaustiveness requirement.
- **Open code vs. generator-held finite graphs**: Open code collections are designed for large, modularly distributed sets of entries—such as rewrite passes, protocol handlers, or routing tables—maintained across modules. When a single generator already holds a complete finite decision graph in memory, there is no need to decompose it artificially into a scattered registration set first (see [Constructing Finite Programs at Compile Time](program-construction.md)).
- **Explicit provenance over incidental order**: The provenance and ordering contract of a rule collection must be specified explicitly. The compiler must never rely on filesystem enumeration order or link order as an implicit priority rule for overlapping patterns.

#### Choosing Between Pattern Code, Paired Code, and Quoted Arms

| Use Case | Recommended Form | Why |
|---|---|---|
| Reusable matching predicate or destructuring extractor whose consumers supply varied bodies | Standalone pattern code `< T -\| Ψ >` | Keeps pattern construction independent of downstream expressions |
| Generator customizing one branch from caller-supplied pattern + body | Paired `< T -\| Ψ >` and `< Ψ \|- U >` | Explicitly couples pattern outputs to body inputs while keeping both inspectable at the call interface |
| Extensible rule sets, protocol/AST dispatch, or arms with differing per-arm bindings `Ψ_i` | Quoted arms (`quote fn` with `case` parameters) | Bundles pattern, guard, body, and control boundary atomically; allows heterogeneous `Ψ_i` across arms |

---

## Common Examples

### Pattern Produces Bindings and Body Consumes Them

A function with `comptime` pattern and expression parameters can splice both into a `match` arm so the success body consumes the binding delivered by the pattern:

```flurry
fn matching_value(
    value: u32,
    comptime pattern: < u32 -| number: u32 >,
    comptime body: < number: u32 |- u32 >,
) -> u32 {
    value match {
        ~<pattern> => ~<body>,
        _ => 0u32,
    }
}

test {
    let first = matching_value(42u32, '<(20u32..100u32) as number>, '(number + 1u32));
    let second = matching_value(12u32, '<(20u32..100u32) as number>, '(number + 1u32));
    println("{} {}", first, second);
}
```

Output: `43 0`.

Two details are worth noting:

- When `value` is `12u32`, the range pattern fails and produces no `number` binding. Consequently, the fallback arm `_ => 0u32` cannot splice `~<body>`, because `number` is absent from the failure environment.
- `matching_value` is an ordinary runtime `fn`, not a quotation body, so containing two independent splices (`~<pattern>` and `~<body>`) does not violate the single-hole restriction.

### Two Splices Independently Produce Fresh Bindings

Splicing the same pattern code value twice with distinct explicit renamings produces two independent runtime bindings, each usable with its own expression splice:

```flurry
fn extract_twice(left: u32, right: u32) -> u32 {
    const pattern: < u32 -| number: u32 > = '<number>;
    const read: < number: u32 |- u32 > = '(number);
    let ~[number = first]<pattern> = left;
    let ~[number = second]<pattern> = right;
    ~[number = first]<read> + ~[number = second]<read>
}

test { println("{}", extract_twice(20u32, 22u32)); }
```

Output: `42`. `first` and `second` have distinct runtime binding identities; reusing `pattern` shares only the compile-time code structure.

### Tuple Pattern Exports Multiple Bindings

A composite pattern can export multiple bindings simultaneously and connect them to a multi-input expression body:

```flurry
fn add_pair(pair: Tuple<u32, u32>) -> u32 {
    const pattern: < Tuple<u32, u32> -| left: u32, right: u32 > = '<(left, right)>;
    const body: < left: u32, right: u32 |- u32 > = '(left + right);
    let ~<pattern> = pair;
    ~<body>
}

test { println("{}", add_pair((19u32, 23u32))); }
```

Output: `42`. The bindings `left` and `right` delivered by the single match supply `body` together. When exported bindings carry interdependent types, a caller cannot mix `left` from one match with `right` from a different match to fabricate an unchecked dependent context.

### `quote fn` Arms Preserve Match-to-Body Association

A `quote fn` with function-level `case` patterns packages each arm's pattern and success body together as an indivisible rule:

```flurry
enum Command { reset, add(u32), }
quote fn command_value(command: Command) -> u32;

quote fn command_value(case .reset) -> u32 { 0u32 }
quote fn command_value(case .add(number)) -> u32 { number + 1u32 }

fn request() -> Command {
    println("request");
    Command.add(41u32)
}

test { println("{}", command_value(request())); }
```

Output:

```text
request
42
```

`request()` executes exactly once. When `.add(number)` matches, its `number` binding splices strictly together with its own success body `number + 1u32`; the `.reset` arm never sees `number`.

### Summary of Rejected Boundary Cases

The table below collects the core rejection boundaries enforced across pattern quotes, pattern generators, and quoted arms:

| Rejected Construct | Checking Stage | Reason for Rejection |
|---|---|---|
| `~[left = x, right = x]<pattern>` | Splice checking | Duplicate target name cannot merge two distinct pattern outputs. |
| `'<value if value > outer_rt_local>` (standalone) | Quote construction | Standalone pattern code cannot implicitly capture outer runtime locals. |
| `'<flag if { return false; }>` | Quote construction | Escaping `return`/`break`/`continue` violates the closed control boundary. |
| Splicing `~<pattern>` directly in a `comptime fn` body | Stage checking | Runtime pattern code cannot execute during compile-time evaluation. |
| Two splices inside one pattern or expression quote | Quote construction | Violates the shared single-hole restriction (`'< (~<p1>, ~<p2>) >` is rejected). |
| `ensures value == expected` referencing pattern output `value` | Generator definition | Pattern outputs exist only at future runtime matching, not in generator contracts. |
| `choose_numeric(256, known_number())` where `known_number() -> u8` | Call type checking | Inter-argument probing sets `T = u8`; `256` overflows `u8`. |
| `let ~<abstract_pat> = x;` (without `else`) inside a quote | Generator definition | Abstract pattern-code evidence contributes zero exhaustiveness/irrefutability. |
| Guard referencing unread mutable `self` in a `comptime` method | Generator definition | Live mutable `comptime` state cannot cross the freezing boundary into runtime. |
| Using `~<body>` inside a fallback `_ => ...` arm | Splice checking | Failure environments never contain bindings from the failed pattern's `Ψ`. |

---

## Key Differences from Rust, Zig, C, and C++

Other systems languages offer compile-time mechanisms that construct or parameterize pattern-matching branches, but they do not encode the typed relationship between a pattern's exported success context `< T -| Ψ >` and a body's required input context `< Ψ |- U >` directly in the type system:

| Language | Mechanism for Pattern/Branch Generation | Relationship Between Pattern Bindings and Body Inputs |
|---|---|---|
| **Flurry** | Typed contextual pattern code `< T -\| Ψ >`, expression code `< Ψ \|- U >`, and quoted arms (`quote fn` / `Arm(Γ; T; Ψ; U)`) | Checked statically at construction and splice time with automatic binding freshening, single-hole verification, and failure-path isolation. |
| **Rust** | `macro_rules!` accepting `$p:pat` and `$e:expr` metavariable fragments ([Rust Macros by Example: Metavariables](https://doc.rust-lang.org/reference/macros-by-example.html#metavariables)) | Syntactic token-tree substitution checked after expansion; macro signatures do not express `< T -\| Ψ >` / `< Ψ \|- U >` contextual typing. |
| **C++** | Templates, overload resolution, and `if constexpr` dispatch | Generates branches via instantiation and specialization without first-class contextual pattern-code types. |
| **Zig** | `comptime` parameters and inline branch generation | Generates specialized branches at compile time without typed pattern-output / expression-input modal contexts. |
| **C** | Preprocessor macros | Untyped token replacement; authors must manually prevent name collisions and manage generated bindings. |

---

## Runtime Implementation Guidance

Once pattern code or a quoted arm is spliced and lowered into runtime IR, execution follows standard compiled pattern-matching mechanics with strict guarantees on initialization, resource preservation, and evaluation order:

1. **Conditional slot initialization**: Spliced patterns execute ordinary tag tests, value comparisons, guards, and field extractions. Exported output slots in `Ψ` are initialized *only* along the success path; any mismatch or guard failure transfers directly to the next arm or designated failure exit without exposing uninitialized slots.
2. **Non-destructive speculative matching**: Attempting a pattern—or failing in a pattern guard—must never prematurely move or consume runtime values that subsequent arms or failure exits still require. Any temporary bindings created before a guard fails must be cleaned up cleanly before transferring control.
3. **Single scrutinee evaluation for complete arms**: For a complete quoted arm collection or `quote fn` dispatch, the scrutinee evaluates **exactly once** per target construct, regardless of how many arms inspect it.
4. **Shared observations and delayed body execution**: Pure structural observations (such as reading a discriminant tag or shared sub-field) may be shared across arms according to the dispatch contract, but an arm's success body must never execute speculatively before both its pattern and its guard have succeeded.

#### Execution Trace of a Lowered Multi-Arm Dispatch

For a multi-arm `quote fn` or spliced `match` dispatch over a scrutinee `s` of type `T`:

1. **Evaluate `s` once** into an unnamed scrutinee temporary (preserving side-effect count and affine ownership).
2. **Test arm `i`'s structural pattern** via shared non-destructive observations (tag checks, constant comparisons, slice/tuple length checks).
3. **If arm `i` has a guard**, bind arm `i`'s pattern variables by non-consuming observation or temporary view, evaluate the guard expression, and if the guard returns `false`, clean up arm `i`'s temporary bindings without consuming `s` and proceed to arm `i + 1`.
4. **Commit on selection**: Once arm `i`'s pattern and guard succeed, initialize the exported slots of `Ψ_i` (moving owned payloads out of `s` only on this committed path), drop any unused exported resources according to standard drop order, and transfer control to arm `i`'s success body.

---

## Compiler Implementation Guidance

The compiler elaborates, checks, instantiates, and caches pattern code and quoted arms through a seven-stage pipeline:

1. **Recover code kind and input interface**: Determine the concrete code kind (`pattern` or `arm`) and its contextual interface (subject type `T`, outer context `Γ`, and declared output interface `Ψ`), verifying that any `Any`-widened value carries concrete compile-time evidence (see [`Any`, `any`, and Evidence for Code Splicing](any-and-code-evidence.md)).
2. **Substitute outer context `Γ` and check subject `T`**: Construct the simultaneous substitution for outer context `Γ` (preserving fixed lexical provenance and runtime identities; see [Contexts and Substitution](contexts-and-substitution.md)) and verify that the splice site's scrutinee matches subject `T`.
3. **Allocate a fresh success context `Ψ` and rebind dependencies**: Generate fresh internal binding identities for every output in `Ψ` at this specific splice site, simultaneously updating all runtime-dependent types exported by the pattern so they point to the newly freshened identities.
4. **Check success and failure environments separately**: Elaborate the success body (and guard, where applicable) inside the environment extended with the fresh `Ψ`. Strictly exclude `Ψ` from every failure environment (`else` blocks, later `match` arms, and loop-exit paths).
5. **Substitute complete arms atomically**: For a quoted arm `Arm(Γ; T; Ψ; U)`, apply substitution and freshening across the pattern, guard, success body, and control exits as one unified operation so internal bindings and control targets stay coupled.
6. **Assemble finite rule collections and run full target checks**: Combine all rules supplied by a finite collection or `quote fn` dispatch, then verify result-type joining (`U`), exhaustiveness, overlap policy, unhandled error/effect rows, `unsafe` capability propagation, and affine/drop resource obligations.
7. **Track provenance and collection contracts in compilation caches**: Record rule provenance, collection membership, and dispatch contracts as explicit cache dependencies for splicing and incremental recompilation.

### Core Soundness Invariant for Caching and Reuse

Type compatibility can **never** substitute for evidence that a given success binding belongs to *this specific match*. Compilation caches may share immutable rule templates and checked code structures across multiple splice sites, but every individual splice site must freshly instantiate binding identities and re-verify its local control, exhaustiveness, and resource obligations.

| Compiler Artifact | Shareable Across Splice Sites in Cache? | Per-Splice Requirement |
|---|---|---|
| Checked pattern/arm template AST & interface `< T -\| Ψ >` / `Arm(Γ; T; Ψ; U)` | Yes (keyed by declaration provenance and collection contract) | Must not bypass stage or `unsafe` capability checks |
| Exported binding identities in `Ψ` | **No** | Must allocate fresh internal identities at every splice site |
| Runtime-dependent types mentioning `Ψ` | **No** | Must rebind to the newly allocated identities of that splice |
| Exhaustiveness, occurrence typing, and move/drop verification | **No** (depends on surrounding arms and control flow) | Must re-verify inside the target FCU/`BodyIr` context |
