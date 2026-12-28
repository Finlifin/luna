# Derivation and Strategies

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/traits/derivation.md)

## Overview

Many types fulfill common interfaces—such as equality, hashing, cloning, debugging, or serialization—according to systematic structural patterns. Writing those repetitive `impl` blocks manually is both tedious and error-prone. Flurry's **derivation** system separates *reusable generation strategies* (`derive fn`) from *application sites* (`derive ... for ...`), turning strategy invocations into ordinary trait implementations that pass the full checking pipeline.

A single trait may have multiple distinct derivation strategies (for example, different serialization layouts or hashing schemes). Selecting a strategy determines *how* the implementation is generated; once generated, callers interact solely through the trait and implementation without ever needing to know which strategy produced it.

## Syntax

```text
deriver_def -> derive fn id (parameter*)? for expr clauses? { (assoc_decl | definition | statement)* }
derive_def -> comptime? unsafe? derive (':' id)? expr (',' expr)* ','? for expr clauses?
handler_application -> expr.use(expr)
attr_def -> ^expr definition
```

### Key Syntactic Forms

- **Default strategy registration**: Annotate a strategy with `^attrs.derivation.default` to register it as a default strategy for its target trait expression.
- **Explicit strategy selection**: Write `derive TraitExpr.use(strategy) for TypeExpr`. This reuses the standard `.use(...)` application form rather than introducing a special member-projection parameter slot.
- **Multi-trait anonymous `derive`**: A single anonymous `derive` declaration may list multiple comma-separated interface expressions with an optional trailing comma—for example, `derive Copy, Eq, Clone, Debug for DeserializeErr;`. Each entry independently uses either its default strategy or an explicit `.use(strategy)`, shares the same target type and `where` clauses, and expands sequentially into independent derived implementations.
- **Named `derive:name`**: A named derivation (`derive:name`) produces a single named implementation (which can later be mounted with `impl use` or selected explicitly) and therefore accepts only a **single** interface expression.

## Formal Definition

### Strategies and Generated Products

A **deriver** (`derive fn`) is a compile-time definition that constructs associated items and methods for a target complete trait instance and subject type (available inside the strategy body as `Self`).

Four core rules govern strategies and their outputs:

1. **Generator stage vs. generated member phase**: Executing the strategy at compile time does **not** make the generated methods belong to the comptime phase or execute at compile time. Ordinary `derive` generates runtime-phase implementations; `comptime derive` generates comptime-phase implementations.
2. **Strategy parameter rules**: A `derive fn` may declare parameters following the exact same rules as `comptime fn` (see [Compile-Time Functions](../functions/comptime_fn.md)). Parameters may depend on clause parameters and earlier parameters in declaration order, supporting optional defaults, `implicit` parameters, `quote` inputs, `lambda` post-`do` callbacks, and variadic collection. These inputs serve compile-time generation only; they never become runtime parameters of the generated methods.
3. **Strategy identity is erased from the generated implementation**: The strategy used to generate an implementation does not become part of the implementation's interface identity. Applying two different strategies to the same subject, complete trait instance, and phase at the same structural specificity still produces a coherence conflict.
4. **Full ordinary implementation checking**: Every generated product must pass the complete standard implementation checking pipeline—package ownership, coherence/overlap, associated items, method contracts, phase consistency, and runtime dependency delivery—before becoming a usable fact in the implementation world. A strategy can never bypass language checks under the guise of code generation.

#### Strategy Preconditions and Postconditions

A strategy's own `where` / `requires` / `ensures` clauses guard whether the generation step itself is permitted:

```flurry
trait EnabledFlag {
    fn enabled() -> bool;
}

derive fn enabled_only(allowed: bool) for EnabledFlag
where requires allowed
{
    fn enabled() -> bool { true }
}

struct Enabled {}
derive EnabledFlag.use(enabled_only(true)) for Enabled;
-- Rejected at derivation time: `enabled_only(false)` violates `requires allowed`
-- and cannot publish a generated implementation.
```

Contract checking for strategies obeys strict boundaries:

- Once strategy arguments are supplied, **preconditions** are checked *before* evaluating the strategy body, and **postconditions** are checked when generation finishes. Clauses are never skipped even when a strategy takes no ordinary parameters or contains no statements.
- Inside strategy clauses, `Self` denotes the derivation subject, so type propositions such as `requires Self :- Bound` are proved using ordinary type evidence for that subject.
- Strategy preconditions govern **strategy execution only**; they are **not** automatically copied as runtime call preconditions onto every generated method. Each generated method declares and verifies its own contracts.
- Type propositions are routed to PTC, while boolean program conditions use ordinary `comptime` invocation contract checking and are never delegated to PTC.

#### Compile-Time Generation vs. Generated Implementation Responsibilities

| Aspect | Owned by `derive fn` (Generator Stage) | Owned by Generated `impl` (Product Stage) |
|---|---|---|
| Execution stage | Always runs at compile time | Runtime phase (`derive`) or comptime phase (`comptime derive`) |
| Parameters | `comptime fn` parameter rules (`implicit`, `.opt = default`, `lambda`, variadic) | Method signatures declared by the target trait |
| Preconditions (`requires`) | Guards whether generation may proceed | Guards individual method invocations (must satisfy trait contract) |
| Side effects & allocations | Compile-time evaluation within budget | Runtime allocations, environments, error rows, and algebraic effects |
| Identity in impl world | Erased after generation | Full nominal `(TraitInstance, Subject, Phase)` identity checked by coherence |

### Explicit vs. Default Strategy Selection

| Selection Form | Lookup Behavior | Failure / Conflict Handling |
|---|---|---|
| Explicit `TraitExpr.use(strategy)` | Uses **only** the named strategy and checks applicability to the complete trait and subject | Diagnoses immediately on failure; **never** falls back silently to a default strategy |
| Implicit `TraitExpr` (no `.use`) | Searches legally visible `^attrs.derivation.default` strategies matching interface and requirements | Must yield a **unique** applicable strategy; any pending competitor blocks commitment; multiple applicable defaults are rejected as ambiguous |

Two simultaneously applicable default strategies never break ties by import order, nor does Flurry repurpose implementation structural specificity as a strategy-priority algorithm.

#### Ownership Rules for Default Registration

Registering a strategy with `^attrs.derivation.default` requires a local ownership basis:

- Inspect the strategy's complete trait expression in order (trait head first, followed by semantic arguments).
- A local trait may always register a default strategy.
- For a foreign trait, the ordered traversal must encounter a local nominal identity before encountering any freely substitutable parameter.
- Regardless of how a strategy is registered or selected, the **generated implementation** independently undergoes full [Package Ownership and Coherence](coherence.md) verification. An explicit named strategy defined in another package may be invoked via `.use(...)`, but doing so never grants extra implementation ownership rights for the resulting `impl`.

#### Strategy Selection and Registration Decision Matrix

| Scenario | Result | Rationale |
|---|---|---|
| `^attrs.derivation.default` on local trait `MyTrait` | **Accepted** | Defining package owns `MyTrait` |
| `^attrs.derivation.default` on foreign `Codec<LocalFormat>` | **Accepted** | Ordered traversal reaches `LocalFormat` before any open parameter |
| `^attrs.derivation.default` on foreign `Codec<T> where T` | **Rejected** | Encounters open parameter `T` with no prior local nominal identity |
| `derive Tr.use(s) for S` where `s` fails applicability or preconditions | **Rejected** | Explicit `.use(...)` never falls back silently to a default strategy |
| `derive Tr for S` with two applicable default strategies visible | **Rejected** | No tie-breaking by import order or structural specificity |
| `derive Tr for S` where one default is applicable and another is `Pending` | **Deferred / Rejected if unresolved** | Pending competitor blocks premature commitment |
| Foreign named strategy `other.strat` invoked via `derive LocalTr.use(other.strat) for LocalType` | **Accepted** | Ownership is checked on the generated `impl` (`LocalTr` / `LocalType`), not on where `other.strat` lives |
| Foreign named strategy `other.strat` invoked via `derive ForeignTr.use(other.strat) for ForeignType` | **Rejected** | Strategy invocation confers no orphan-rule exemption on the generated `impl` |

### Type Adaptation, `unsafe derive`, and `comptime derive`

- **Foreign trait + foreign subject via local adapter**: When a foreign trait and foreign subject cannot satisfy orphan rules directly, define a local nominal type (such as a `newtype`), derive the implementation on that local type, and access it through an explicit receiver view. The view does not register a global implementation on the underlying foreign type.
- **Deriving an `unsafe trait`**: Deriving an [unsafe trait](declarations.md#implementer-assumed-invariants) requires `unsafe derive` to assume the trait's safety invariants explicitly. This requirement is checked independently for each target trait across explicit `.use(...)`, default selection, and multi-trait lists. The existence of a strategy—or the satisfaction of its own preconditions—never proves that the target type's representation satisfies the unsafe trait's invariants, and generated members must still respect the trait's safety and purity boundaries.
- **Two-phase derivation**: `comptime derive` generates a comptime-phase implementation (`comptime impl`), whereas ordinary `derive` generates a runtime-phase implementation (`impl`). Both share the exact same product verification pipeline.

## Common Examples

### Parameterized Traits Without Reflection

Strategies do not require reflection when the generated logic depends only on interface parameters or strategy arguments:

```flurry
trait FormatLabel
where format: Symbol
{
    fn label(*self) -> str;
}

derive fn json_label for FormatLabel<.json> {
    fn label(*self) -> str {
        "json"
    }
}

^attrs.derivation.default
derive fn text_label for FormatLabel<.text> {
    fn label(*self) -> str {
        "text"
    }
}

struct Record {
    id: u32,
}

derive FormatLabel<.json>.use(json_label) for Record;
derive FormatLabel<.text> for Record;

test {
    let record = Record { id: 7 }
    println("{}", record.label<.json>());
    println("{}", record.label<.text>());
}
```

This prints `json` and `text`. `label` itself takes no clause parameters; the angle brackets supply `format` to the resolved parameterized trait source `FormatLabel`. Because `FormatLabel<.json>` and `FormatLabel<.text>` are distinct complete interface instances, both derived implementations coexist without conflict.

### Compile-Time Strategy Parameters and Cross-Stage Splicing

A strategy may take compile-time inputs used during generation:

```flurry
derive fn label_from_text(text: str) for FormatLabel<.text> {
    fn label(*self) -> str {
        text
    }
}
```

Replacing the `.text` derivation above with:

```flurry
derive FormatLabel<.text>.use(label_from_text("record")) for Record;
```

delivers `"record"` to the strategy at compile time while generating an ordinary runtime `label` method that requires no extra runtime argument. Whenever generated runtime code captures a compile-time value from the strategy, it still obeys standard cross-stage `Splice` rules; strategy parameters never bypass stage conversion protocols.

### Optional Named Parameters and Dependent Defaults

Optional named parameters on a strategy follow ordinary function-call rules: omitted parameters evaluate their defaults during that derivation, explicitly provided parameters skip default evaluation, and earlier parameters may appear in later default expressions:

```flurry
derive fn label_with_default(.text: str = "record") for FormatLabel<.text> {
    fn label(*self) -> str { text }
}

struct DefaultRecord {}
struct CustomRecord {}
derive FormatLabel<.text>.use(label_with_default()) for DefaultRecord;
derive FormatLabel<.text>.use(label_with_default(.text = "custom")) for CustomRecord;
```

Argument evaluation order follows source order regardless of named parameter order. Duplicate arguments, unknown parameter names, and type mismatches are diagnosed identically to ordinary function calls.

### `implicit` Strategy Parameters

Marking a strategy parameter `implicit` does not change its stage; explicit named passing still uses `.name = value`, and an earlier `implicit` parameter can feed a later default expression:

```flurry
trait FeatureFlag {
    fn enabled() -> bool;
}

derive fn configured(implicit enabled: bool, .value: bool = enabled)
for FeatureFlag {
    fn enabled() -> bool { value }
}

struct Feature {}
derive FeatureFlag.use(configured(.enabled = true)) for Feature;
```

The generated method's use of `value` still satisfies standard `Splice` rules. Explicit named passing is always valid; an unsupplied `implicit` parameter is diagnosed by the ordinary call resolver rather than silently defaulting to `false` or being omitted.

### `lambda` Post-`do` Compile-Time Callbacks

A `lambda` parameter lets callers pass post-`do` compile-time logic directly to a strategy. The callback runs during implementation generation, and the generated runtime method captures only the computed result:

```flurry
derive fn transformed(value: bool, lambda action: comptime fn(bool) -> bool)
for FeatureFlag {
    let result = action(value);
    fn enabled() -> bool { result }
}

struct Transformed {}
derive FeatureFlag.use(transformed(false) do { not _0 }) for Transformed;
```

Callers may equally write `transformed(false, |value| not value)`. Callbacks execute lazily when invoked by the strategy; an unused callback is still type- and stage-checked, but its body is not executed merely for being passed. Ambiguity across multiple `lambda` parameters and runtime-stage invocation leakage are rejected under standard `comptime` call rules.

### Variadic Strategy Parameters

Variadic strategy parameters deliver a single collected compile-time value whose type retains its normal-form identity:

```flurry
trait PairFlags {
    fn enabled() -> bool;
}

derive fn from_flags(...flags: Tuple<bool, bool>) for PairFlags {
    let (enabled, blocked) = flags;
    let allowed = enabled and not blocked;
    fn enabled() -> bool { allowed }
}

struct Feature {}
derive PairFlags.use(from_flags(true, false)) for Feature;
```

This strategy can also be invoked with whole-collection passing (`from_flags(.flags = (true, false))`) or argument spreading (`from_flags(...(true, false))`). Empty collections, trailing fixed parameters, and extended-call property collection all follow [Calls and Returns](../functions/calls-and-returns.md).

### Multi-Trait Anonymous `derive` and `unsafe derive`

```flurry
enum DeserializeErr {
    UnexpectedToken,
    TruncatedInput,
}

-- Single anonymous derive expanding into independent implementations
-- sharing the same target type and clauses.
derive Copy, Eq, Clone, Debug for DeserializeErr;
```

When deriving an `unsafe trait` such as `std.sync.Send` and `std.sync.Sync`, the request explicitly uses `unsafe derive` (or standard compiler-verified structural derivation where authorized by the trait's rules):

```flurry
unsafe trait TrustedMarker {}

^attrs.derivation.default
derive fn marker_default for TrustedMarker {}

struct Handle {
    id: u32,
}

unsafe derive TrustedMarker for Handle;
-- Rejected if written without `unsafe`:
-- derive TrustedMarker for Handle;
```

### Rejected Example: Overlapping Implementations from Two Strategies

Choosing a different strategy name never creates a separate interface identity:

```flurry
-- Continuing FormatLabel and Record from earlier; adding the final line conflicts.
derive fn compact_json_label for FormatLabel<.json> {
    fn label(*self) -> str {
        "compact json"
    }
}

-- Rejected: Record already has a same-specificity impl of FormatLabel<.json>.
derive FormatLabel<.json>.use(compact_json_label) for Record;
```

### Parameterized Target Derivation, Named Derivation, and `comptime derive`

A `derive` declaration may include `where` clauses that propagate directly onto the generated implementation:

```flurry
trait Marker {
    fn is_marked(*self) -> bool;
}

^attrs.derivation.default
derive fn always_marked for Marker {
    fn is_marked(*self) -> bool { true }
}

struct Wrapper where T {
    inner: T,
}

-- Propagates `where T :- Marker` onto the generated `impl Marker for Wrapper<T>`.
derive Marker for Wrapper<T>
where T :- Marker;
```

Named derivations (`derive:name`) accept exactly one trait expression and remain package-private until explicitly selected or mounted via `impl use`:

```flurry
mod internal {
    use .Marker;
    use .always_marked;

    struct Token {}

    -- Valid: single trait expression for a named derivation.
    derive:token_marker Marker.use(always_marked) for Token;

    -- Rejected: named derivation `derive:name` accepts only a single trait expression.
    -- derive:bad_multi Copy, Marker for Token;
}
```

For `pure comptime trait` interfaces or the comptime phase of two-phase traits, use `comptime derive`:

```flurry
pure comptime trait StaticTag {
    comptime fn tag() -> str;
}

^attrs.derivation.default
derive fn default_static_tag for StaticTag {
    comptime fn tag() -> str { "static" }
}

struct Config {}

comptime derive StaticTag for Config;
-- Rejected: ordinary `derive` cannot generate an implementation for a `pure comptime trait`.
-- derive StaticTag for Config;
```

### Rejected Examples: Explicit Strategy Failure and Ambiguous Defaults

```flurry
trait CodeGen {
    fn version() -> u32;
}

^attrs.derivation.default
derive fn v1_gen for CodeGen {
    fn version() -> u32 { 1 }
}

derive fn gated_gen(ok: bool) for CodeGen
where requires ok
{
    fn version() -> u32 { 2 }
}

struct Artifact {}

-- Rejected: explicit `.use(gated_gen(false))` fails precondition `requires ok` directly;
-- the compiler does NOT silently fall back to `v1_gen`.
-- derive CodeGen.use(gated_gen(false)) for Artifact;
```

Likewise, if two distinct `^attrs.derivation.default` strategies both apply to `CodeGen`, an unqualified `derive CodeGen for Artifact;` is rejected as ambiguous regardless of which strategy was imported first; the caller must resolve the ambiguity explicitly with `.use(...)`.

### Strategy `Self` Bounds vs. Generated Method Contracts

Strategy clauses constrain the derivation subject via `Self` during code generation without copying those compile-time checks into every generated runtime method:

```flurry
trait HasDefaultCode {
    fn default_code() -> u32;
}

trait FallbackCode {
    fn fallback() -> u32;
}

-- `Self :- FallbackCode` is checked at derivation time using ordinary type evidence.
derive fn from_fallback(tag: u32) for HasDefaultCode
where requires Self :- FallbackCode,
    requires tag > 0
{
    fn default_code() -> u32 {
        Self.as(FallbackCode).fallback() + tag
    }
}

struct Endpoint {}
impl FallbackCode for Endpoint {
    fn fallback() -> u32 { 10 }
}

-- Valid: Endpoint implements FallbackCode and `tag > 0` holds at derivation time.
derive HasDefaultCode.use(from_fallback(5)) for Endpoint;

-- Rejected: `tag > 0` fails strategy precondition before body evaluation.
-- derive HasDefaultCode.use(from_fallback(0)) for Endpoint;
```

Here `requires tag > 0` is verified once at compile time during derivation; callers invoking `Endpoint.default_code()` at runtime do not supply `tag` or re-prove `tag > 0`.

### Adapting a Foreign Trait for a Foreign Type via Local `newtype` Derivation

When neither the trait nor the underlying type belongs to the current package, deriving on a local `newtype` preserves orphan rules while giving callers an explicit view:

```flurry
-- Assume `FormatLabel` and `text_label` are imported from a dependency package.
newtype LocalCounter = u32;

derive FormatLabel<.text>.use(text_label) for LocalCounter;

fn show_counter(raw: u32.as(LocalCounter)) {
    println("{}", raw.label<.text>());
}
```

This derives `FormatLabel<.text>` strictly for `LocalCounter` (owned by the current package) without registering a global implementation on `u32`.

### Reflection-Based Serialization Entry Points

Reflection-driven serialization uses the exact same strategy interface:

```flurry
-- Assume `Serialize`, `by_repr`, and `compact_repr` are imported from a serialization library.
struct Student {
    id: u32,
    name: str,
}

derive Serialize<.json>.use(by_repr) for Student;
derive Serialize<.binary>.use(compact_repr) for Student;
```

Here each strategy body inspects `Student`'s legal reflective structure at compile time to emit the corresponding serialization methods for two distinct complete trait instances (`Serialize<.json>` and `Serialize<.binary>`). Field encoding, wire-format conventions, allocator usage, and runtime error rows (such as `!EncodeErr`) remain governed strictly by `Serialize` and each strategy's contract—running reflection at compile time never erases the generated method's runtime failure modes.

## Key Differences from Rust, Zig, C, and C++

Rust attaches `#[derive(...)]` macros as attributes on type definitions; Flurry decouples derivation from the type declaration into standalone `derive ... for ...` items with first-class named strategy selection (`.use(strategy)`) and full compile-time parameter passing. See [Rust derive attributes](https://doc.rust-lang.org/reference/attributes/derive.html).

C relies on external code generators or preprocessor macros; Zig uses `comptime` functions to inspect types and construct code or wrapper types; C++ reuses implementations via class/function templates and CRTP. Flurry routes every derived product uniformly through the standard nominal implementation checker. See [C11](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf), [Zig comptime](https://ziglang.org/documentation/master/#comptime), and [C++ constraints](https://eel.is/c++draft/temp.constr).

## Runtime Implementation Design Guidance

The runtime retains only the generated methods and their actual runtime dependencies; no deriver execution engine exists at runtime. Generated runtime methods may allocate memory, access runtime environments, or trigger algebraic effects; executing the generator at compile time must never prematurely run or optimize away runtime side effects inside generated method bodies.

## Compiler Implementation Guidance

Derivation elaboration executes in seven steps:

1. **Parse interface expression**: Extract any explicit strategy identity from `.use(...)` operands (expanding multi-trait anonymous `derive` lists into independent per-trait derivation requests).
2. **Resolve subject and phase**: Resolve the target subject type and target phase (`runtime` vs. `comptime`); if no explicit strategy is specified, query legally visible default registrations.
3. **Isolate strategy selection**: Run isolated candidate inference over matching default strategies, verifying uniqueness and checking open constraints.
4. **Instantiate strategy**: Execute the selected strategy under `Self`, complete interface arguments, strategy arguments, and the legal reflection environment, checking strategy preconditions and postconditions.
5. **Run full implementation verification**: Attach generation provenance to the produced items and execute the entire ordinary implementation checker (ownership, coherence, associated items, contracts, phase, dependency delivery).
6. **Commit atomically**: Register the generated implementation in the implementation world only upon complete success; failure must leave zero partial or visible artifacts.
7. **Lower generated code**: Hand verified generated bodies to downstream instantiation while preserving all runtime dependencies, error rows, and effect rows.

### Recursion, Caching, and Diagnostics

- **Recursive derivation**: Track active `(target, strategy, substitution)` states to detect non-progressing cycles and enforce expansion resource budgets.
- **Cache keys**: Memoization keys must include the strategy body, input type, observed reflective structure, complete interface arguments, phase, and relevant implementation world; caching solely by strategy name conflates distinct products.
- **Diagnostic provenance**: Diagnostics on a failed derivation must report the `derive` use site, the strategy definition, and the specific failing generated member.
- **Deduplication boundary**: Repeatedly processing the exact same derivation request may be deduplicated by request identity, but two distinct `derive` declarations that produce overlapping implementations must **never** be deduplicated merely because their generated code text happens to be identical.
