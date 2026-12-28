# Syntax Protocols and Capability Entry Points

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/traits/protocols.md)

## Overview

When syntactic sugar and operator overloading lack explicit interface contracts, program behavior quickly becomes opaque and unpredictable. Flurry binds syntactic operations—including binary and unary operators, literal suffixes, dereferencing, indexing, pattern views, splicing, and error/effect handlers—to nominal **trait protocols**. Every syntactic form therefore receives uniform type checking, coherence enforcement, and contract verification.

Each protocol maintains a strict separation of concerns:

- **The syntax rule** determines which capability is required and how control flow, operand evaluation order, scoping, and rows are structured.
- **The trait implementation** provides the concrete behavior and associated result types.

Finding a matching trait method never by itself proves that the surrounding control flow, row elimination, or resource lifetime is legal.

## Syntax

```text
literal_suffix -> (integer | float | char | str) id
handler_application -> expr.use(expr)
deref -> expr.*
refer -> expr.ref
normal_form_head_application -> expr<argument*>
```

Complete surface grammar productions for each syntactic construct live in its dedicated specification chapter. This chapter defines how syntactic operations connect to trait resolution; no single generic "call overload" rule replaces the evaluation semantics of individual constructs.

## Formal Definition

### Unified Protocol Query and Member Shorthand

Every protocol-backed syntax operation first constructs a standard trait query consisting of the compiler-bound protocol trait identity, the subject type, any statically known arguments, and fresh inference variables for open positions. It then invokes ordinary implementation resolution and substitution to locate the entry point.

Associated items returned by a protocol implementation may inform subsequent type checking (for example, `Output` for an arithmetic operator), but an ordinary user `impl` can **never** fabricate trusted compiler proofs of type equality, error/effect row elimination, or memory validity.

Ordinary member shorthand follows the exact same resolution pipeline:

- In `student.serialize<.json>()`, member projection resolves the interface source to parameterized `Serialize`, normal-form head application applies `.json` to `Serialize`'s open parameter, and the call invokes `serialize`.
- If the method itself declares additional clause parameters, those follow the method's own contract.
- Whenever the interface source is ambiguous, callers disambiguate with an explicit view (`student.as(Serialize<.json>).serialize()`); Flurry introduces no serialization-specific AST node.

### Literal Suffix Conversion

A suffixed literal—composed of literal subject `S` (such as `Integer`, `Float`, `Char`, or `Str`), suffix symbol `suffix` (such as `.px`), and target result type `R`—forms the query:

```text
LiteralInto<suffix, R> for S
```

- `R` may come from the surrounding expected-type context or be introduced as a fresh inference variable for the current expression.
- Speculative substitutions across competing candidates must remain strictly isolated.
- The same suffix may map to multiple distinct result types because each `(suffix, R)` pair produces a distinct complete trait instance.
- If the surrounding context cannot identify a unique valid `R`, the compiler reports an ambiguity diagnostic.
- The literal-suffix syntax itself does not validate numeric ranges or custom string formats; those constraints belong to the concrete `literal_into` method's contract.

### Handling Capabilities (Errors and Algebraic Effects)

Flurry's capability-based error and effect handling combines **trait protocols** with **elaboration**:

- The trait protocol declares the required handler entry signature.
- The concrete implementation supplies the handler behavior and any needed environment.
- Elaboration wires the resolved entry point and environment into the handler site while checking all row, control-flow, and resource invariants.

#### Error Handling Protocol Boundaries

- An error-handling entry receives a determined error type `E` and produces the result type `R` expected by the handler site.
- Any side effects, additional errors, or runtime dependencies incurred by the handler body enter the enclosing computation's summary.
- Handling one error `E` removes only `E` from the error row; unrelated errors propagate unchanged, and any *new* errors raised inside the handler enter the residual error row.

#### Algebraic Effect Handling Protocol Boundaries

- An effect-handling entry must preserve the complete operation instance, occurrence layer, and continuation resumption constraints.
- The operation's return type, the handled computation's return type, and the overall handler expression's return type are checked separately.
- Trait resolution supplies only the handler entry and its environment; it never replaces row decomposition, continuation wrapping, or resource cleanup verification.

### Protocol Division of Responsibilities

Every protocol-backed operation splits cleanly between what the trait supplies and what the operation's own specification enforces:

| Syntactic Operation | Trait Protocol Connection | Enforced by the Operation's Own Specification |
|---|---|---|
| Arithmetic, comparison, concatenation, shifts, boolean combinations | Matching operator capability and substitution (`Add`/`Sub`/`Mul`/`Div`/`Rem`/`Lt`/`Gt` carry `.postfix: str`; empty-postfix `<`/`>` use `Ord`; see [Operators](../basics/operators.md)) | Operand evaluation order, short-circuiting, result contracts |
| `.*`, `.ref` | `Deref`, `Reference` | Memory access legality, target identity, adaptation order |
| Indexing and space application | `Index`, `SpaceApply` | Argument forms, precedence, failure propagation |
| Pattern views | Required phase (`runtime`/`comptime`), associated items, view entries | Variable bindings, dependency order, match failure, exhaustiveness |
| Variadic collection, implicit argument passing | Explicit collection/passing protocol and parameter provenance | Evaluation counts, temporary lifetimes, provenance tracking |
| Literal suffixes | `LiteralInto` | Literal range bounds and conversion function contracts |
| Cross-stage splicing | Matching `Splice` instance and stage | Cross-stage inputs, proxy rules, spliced result checking |
| Error and effect handlers | Branch handler capability and environment | Row elimination, lexical scoping, resumption legality, cleanup |

There is **no** generic fallback rule ("if the protocol implementation is missing, silently try a different syntactic interpretation"). Missing implementations, pending (`Unknown`) requirements, and runtime failures inside a selected method are distinct conditions and must be handled separately.

### Protocol Failure Categories

| Failure Category | When It Occurs | Required Compiler / Runtime Behavior |
|---|---|---|
| **Missing protocol implementation** | No candidate matches or applies for `(ProtocolTrait, Subject, Args)` | Emit missing-implementation diagnostic at compile time; never try an unrelated syntactic meaning |
| **Pending (`Unknown`) requirement** | Subject, trait args, or a `requires` bound cannot yet be decided | Defer in generic checking until instantiation; reject if still unresolved at final delivery |
| **Ambiguous candidate set** | Multiple distinct complete interface instances (e.g., multiple `.Rhs` or `LiteralInto` targets `R`) remain viable | Emit ambiguity diagnostic requiring explicit type context or `.as(...)`; never break ties by declaration order |
| **Runtime failure in selected method** | Protocol resolved cleanly, but the method raises an error, triggers an effect, or aborts at runtime | Propagate through normal error/effect rows and runtime control flow; never retry another implementation |

## Common Examples

### Arithmetic Protocol: Input Types and Associated Output

Binary arithmetic protocols specify the right-hand operand type via trait arguments and the result type via an associated `Output` type; neither is required to equal the left-hand operand type. Using `builtin`'s `Add` protocol:

```flurry
struct Flag {
    enabled: bool,
}

impl Add<.Rhs = bool> for Flag {
    assoc Output: Type = bool;

    fn add(self, rhs: bool) -> bool {
        self.enabled or rhs
    }
}

fn enabled() -> bool {
    Flag { enabled: false } + true
}
```

Here `+` queries `Add<.Rhs = bool>` (with default `.postfix = ""`) for subject `Flag` and derives the result type `bool` from `Output`. Both operands evaluate once in left-to-right source order before entering `add`. All method contracts, execution stages, and effects remain fully enforced; operator syntax grants no exemption. Protocol identity is fixed by the compiler environment—declaring an unrelated user trait named `Add` never attaches it to `+`.

### Whitespace-Separated Postfix Operators (`.postfix: str`)

The seven whitespace-separated binary operators (`<`, `>`, `+`, `-`, `*`, `/`, `%`) support an optional `0..=4`-character postfix drawn from the character set `<>-+/*%^&!#.|`. That postfix string is passed directly as the `.postfix: str` argument to the corresponding protocol trait:

- `++` queries `Add<.postfix = "+">` (replacing the former standalone `Concat` protocol);
- `+%` queries `Add<.postfix = "%">` (wrapping addition);
- `+|` queries `Add<.postfix = "|">` (saturating addition);
- `+.` queries `Add<.postfix = ".">` (broadcast addition);
- `<<`, `<<<`, `>>`, and `>>>` query the non-empty-postfix `Lt` and `Gt` protocols (while empty-postfix `<` and `>` continue to route through `Ord`).

Their compile-time counterparts—`ComptimeAdd`, `ComptimeSub`, `ComptimeMul`, `ComptimeDiv`, `ComptimeRem`, `ComptimeLt`, and `ComptimeGt`—carry the exact same `.postfix: str` parameter. Complete lexical and semantic rules appear in [Operators](../basics/operators.md).

| Operator Form | Runtime Protocol Query | Comptime Protocol Counterpart | Standard Meaning |
|---|---|---|---|
| `a + b` | `Add<.Rhs = R, .postfix = "">` | `ComptimeAdd<.Rhs = R, .postfix = "">` | Ordinary addition |
| `a ++ b` | `Add<.Rhs = R, .postfix = "+">` | `ComptimeAdd<.Rhs = R, .postfix = "+">` | Concatenation (replaces legacy `Concat`) |
| `a +% b` | `Add<.Rhs = R, .postfix = "%">` | `ComptimeAdd<.Rhs = R, .postfix = "%">` | Wrapping addition |
| `a +\| b` | `Add<.Rhs = R, .postfix = "\|">` | `ComptimeAdd<.Rhs = R, .postfix = "\|">` | Saturating addition |
| `a +. b` | `Add<.Rhs = R, .postfix = ".">` | `ComptimeAdd<.Rhs = R, .postfix = ".">` | Broadcast addition |
| `a -% b` / `a -\| b` / `a -. b` | `Sub<.Rhs = R, .postfix = "%">` / `Sub<.Rhs = R, .postfix = "\|">` / `Sub<.Rhs = R, .postfix = ".">` | `ComptimeSub` with matching `.postfix` | Wrapping / saturating / broadcast subtraction |
| `a *% b` / `a *\| b` / `a *. b` | `Mul<.Rhs = R, .postfix = "%">` / `Mul<.Rhs = R, .postfix = "\|">` / `Mul<.Rhs = R, .postfix = ".">` | `ComptimeMul` with matching `.postfix` | Wrapping / saturating / broadcast multiplication |
| `a < b` / `a > b` | `Ord` (empty postfix) | `ComptimeOrd` | Ordering comparison |
| `a << b` / `a <<< b` | `Lt<.Rhs = R, .postfix = "<">` / `Lt<.Rhs = R, .postfix = "<<">` | `ComptimeLt` with matching `.postfix` | Left shift / left rotate |
| `a >> b` / `a >>> b` | `Gt<.Rhs = R, .postfix = ">">` / `Gt<.Rhs = R, .postfix = ">>">` | `ComptimeGt` with matching `.postfix` | Right shift / right rotate |

### Member Shorthand with Parameterized Protocols

When a caller writes `student.serialize<.json>()`, the expression is elaborated strictly through standard member projection, normal-form application, and call resolution:

```flurry
trait Serialize where format: Symbol {
    fn serialize(*self) -> str;
}

struct Student {
    name: str,
}

impl Serialize<.json> for Student {
    fn serialize(*self) -> str { "{\"name\":\"student\"}" }
}

impl Serialize<.text> for Student {
    fn serialize(*self) -> str { "student" }
}

test {
    let student = Student { name: "Ada" }
    -- Shorthand: `.json` applies to `Serialize`'s open `format` parameter.
    let a = student.serialize<.json>();
    -- Equivalent explicit view (required if another trait also defines `serialize`).
    let b = student.as(Serialize<.text>).serialize();
    println("{} {}", a, b);
}
```

### Context-Typed Operands on Both Sides

#### Left-Hand Operand Typed from Context

Protocol selection applies even when the left-hand operand receives its type from context. In `7 / right()`, if `right()` returns `i32`, the integer literal `7` adopts `i32` and then queries the bound division protocol; the resulting associated `Output` need not be `i32`. Literals produced by blocks, conditionals, and `match` expressions follow the same rule. Flurry makes no unstated assumption about signed division or remainder rounding: missing protocol implementations are rejected, built-in unsigned operations retain their contracts, and type resolution never evaluates either operand more than once.

```flurry
struct Ratio {
    numerator: i32,
    denominator: i32,
}

-- Custom right-hand operand receiving contextual type propagation on the left literal.
struct Divisor {
    value: i32,
}

impl Div<.Rhs = Divisor> for i32 {
    assoc Output: Type = Ratio;

    fn div(self, rhs: Divisor) -> Ratio {
        Ratio { numerator: self, denominator: rhs.value }
    }
}

fn make_divisor() -> Divisor {
    Divisor { value: 2 }
}

fn sample_ratio() -> Ratio {
    -- `7` adopts `i32` via `Div<.Rhs = Divisor> for i32`; `make_divisor()` evaluates once.
    7 / make_divisor()
}
```

#### Right-Hand Operand Typed from Protocol Context

When the right-hand expression requires an expected type, an established protocol constraint or a uniquely applicable implementation can supply it—including through blocks, branches, and generic calls:

```flurry
enum Choice { ready, other }

impl Add<.Rhs = Choice> for u8 {
    assoc Output: Type = bool;
    fn add(self, rhs: Choice) -> bool {
        self == 9 and (rhs match { .ready => true, .other => false })
    }
}

fn identity(value: T) -> T where T { value }

fn ready(value: u8) -> bool {
    value + identity(.ready)
}
```

Here `.ready` resolves using the `Choice` context supplied by `Add<.Rhs = Choice> for u8`. Rules governing contextual disambiguation:

- If multiple unexcluded `.Rhs` candidates exist, the caller must disambiguate via an explicit type annotation or qualified enum constructor; declaration order never breaks ties.
- Numeric literals in built-in arithmetic continue to derive context from scalar operands; only when an enum or closure expression is provably incompatible with the scalar context does resolution fall through to protocol-provided context.
- Retrying type-checking paths never causes duplicate runtime evaluation, and unknown names, contract failures, or solver budget exhaustion never authorize switching to another implementation.

### Unary Operations and Associated Results

Unary `-value` connects to `Neg.neg` and `not value` connects to `Not.invert`. Both take no RHS type parameter, receive `self` by value, and determine their result type through associated `Output`:

```flurry
use builtin.Not;

impl Not for Flag {
    assoc Output: Type = bool;
    fn invert(self) -> bool {
        not self.enabled
    }
}

fn disabled() -> bool {
    not Flag { enabled: false }
}
```

Continuing with `Flag` from above, `disabled()` returns `true` (`bool`). The operand evaluates once under normal call semantics, preserving method stage, preconditions, and effects. Built-in numeric negation and `bool` / `BitVec` `not` retain their existing contracts; negative numeric literals are checked as a whole against their target numeric type so minimum signed integers (such as `-128` for `i8`) are not prematurely rejected on their positive magnitude.

### Custom Literal Suffix (`LiteralInto`)

```flurry
struct Pixel {
    value: u32,

    fn new(value: u32) -> Self {
        Self { value: value }
    }
}

impl LiteralInto<.px, Pixel> for Integer {
    fn literal_into(comptime value: Integer) -> Pixel {
        Pixel.new(value.as(u32))
    }
}

test {
    let width: Pixel = 32px;
    println("{}", width.value);
}
```

This prints `32`. Expected-type context supplies `R = Pixel`, the suffix supplies `.px`, and the literal subject is `Integer`. `literal_into` is a runtime-phase method whose `comptime value: Integer` parameter instantiates the conversion at compile time while `Pixel.new` runs at the method's actual execution stage.

#### Same Suffix Targeting Multiple Result Types

Because `R` is part of the complete trait instance `LiteralInto<suffix, R>`, one suffix may legally convert into multiple distinct types without overlapping:

```flurry
struct Millis32 { value: u32 }
struct Millis64 { value: u64 }

impl LiteralInto<.ms, Millis32> for Integer {
    fn literal_into(comptime value: Integer) -> Millis32 {
        Millis32 { value: value.as(u32) }
    }
}

impl LiteralInto<.ms, Millis64> for Integer {
    fn literal_into(comptime value: Integer) -> Millis64 {
        Millis64 { value: value.as(u64) }
    }
}

test {
    -- Valid: surrounding type annotations select distinct complete trait instances.
    let short_timeout: Millis32 = 50ms;
    let long_timeout: Millis64 = 50ms;
    println("{} {}", short_timeout.value, long_timeout.value);

    -- Rejected: without expected-type context, `R` is ambiguous between Millis32 and Millis64.
    -- let ambiguous_timeout = 50ms;
}
```

### Recovering Errors Through a Handler Trait

The following complete example defines an error-handling protocol and connects it via `handles` and `.use(...)`:

```flurry
trait HandleError
where E, R
{
    fn handle_error(*self, value: E) -> R;
}

enum LimitErr {
    TooLarge(u32),
}

struct ClampTo {
    limit: u32,
}

impl HandleError<LimitErr, u32> for ClampTo {
    fn handle_error(*self, value: LimitErr) -> u32 {
        value match {
            .TooLarge(_) => self.limit,
        }
    }
}

fn checked_count(count: u32) -> !LimitErr u32 {
    if count <= 8 {
        count
    } else {
        error LimitErr.TooLarge(count)
    }
}

test {
    let handler handles LimitErr = ClampTo { limit: 8 }
    let result = checked_count(12).use(handler);
    println("count: {}", result);
}
```

This outputs `count: 8`. Here the expected return type `u32` allows reading the field pointer `self.limit`, without implying that `handle_error` could return an arbitrary `R`. Capability resolution selects `HandleError<LimitErr, u32> for ClampTo`: when `checked_count` raises `LimitErr`, execution routes through `handle_error`; when `checked_count` succeeds, the success value is returned directly without invoking the handler.

### Algebraic Effect Handling and Row Preservation

Effect handling similarly separates handler capability resolution from row decomposition and resumption verification:

```flurry
effect read_limit() -> u32;

fn clamped_value(input: u32) -> #read_limit u32 {
    let limit = read_limit()#;
    if input <= limit { input } else { limit }
}

test {
    let result = clamped_value(20)# {
        read_limit() => resume 10,
    };
    println("clamped: {}", result);
}
```

When an effect handler is supplied either inline (`expr# { ... }`) or through a handler capability, elaboration verifies that:

1. The handled operation matches the complete operation instance in the body's effect row;
2. Every `resume` value matches the operation's declared return type (`u32`), and the handler block's result matches the enclosing expression type;
3. Any unhandled effects or errors raised by the body or by the handler branch itself remain in the residual row.

### Dereferencing (`.*`) and Referencing (`.ref`) Protocol Boundaries

The unary postfix operators `expr.*` and `expr.ref` connect to `Deref` and `Reference` while keeping pointer validity, reachability, and receiver-adaptation order governed by Flurry's memory model:

```flurry
struct Wrapper {
    inner: u32,
}

fn read_wrapped(w: *Wrapper) -> u32 {
    -- Built-in pointer dereference reads through `*Wrapper`; custom smart-pointer
    -- wrappers resolve `.*` through their `Deref` protocol implementation while
    -- preserving pointer reachability and resource ownership obligations.
    w.inner.*
}
```

A custom `Deref` implementation supplies the target type and dereference entry point, but cannot bypass reachability checking, return a dangling pointer to a temporary, or mutate through an illegal memory view.

### Single-Trait Two-Phase Protocols vs. Dual-Track Comptime Protocols

Compiler protocols and user-facing operator protocols organize runtime and comptime phases according to whether users invoke their methods directly:

| Protocol Category | Phase Architecture | Examples |
|---|---|---|
| **User-facing dual-track protocols** | Separate runtime `trait` and `pure comptime trait` (same method names, no `comptime_` prefix; comptime lookup prioritizes `pure comptime trait`) | `Add` / `ComptimeAdd`, `Sub` / `ComptimeSub`, `Eq` / `ComptimeEq`, `Hash` / `ComptimeHash` |
| **Compiler-driven internal protocols** | Single trait with `^attrs.comptime_phase` members fulfilled via `impl` (runtime) and `comptime impl` (comptime) | Pattern views, variadic collectors, internal syntax-lowering hooks |

In both architectures, binding a syntactic construct to a protocol fixes its exact trait identity in the compiler environment—resolution never swaps between two distinct traits merely because their methods share a name.

### Rejected Example: No Generic Fallback on Missing Protocol

```flurry
struct OpaqueToken {
    raw: u32,
}

-- Rejected: `OpaqueToken` does not implement `Add` (for any `.Rhs`).
-- The compiler reports a missing protocol implementation rather than
-- attempting field-wise addition or another syntactic interpretation.
-- fn bad_add(a: OpaqueToken, b: OpaqueToken) -> OpaqueToken {
--     a + b
-- }
```

## Key Differences from Rust, Zig, C, and C++

Rust's operator traits and C++'s operator overloading also map syntactic forms to user-defined implementations, while leaving evaluation order, short-circuiting, and control-flow guarantees to each language's operation rules. Zig exposes explicit `comptime`-driven operations rather than operator overloading, and C relies on functions and macros. Sharing the concept of "trait-backed syntax" does not mean two languages share the same control-flow or row semantics. See [Rust operator expressions](https://doc.rust-lang.org/reference/expressions/operator-expr.html), [C++ operator overloading](https://eel.is/c++draft/over.oper), [Zig documentation](https://ziglang.org/documentation/master/), and [C11](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf).

## Runtime Implementation Design Guidance

- **Preserve operation control flow**: Lowering must preserve the exact evaluation order and branching structure of the syntactic construct. For error handling, the success path never invokes the handler, a matched error invokes the corresponding handler entry, and unhandled errors propagate along the residual row; the runtime must never eagerly invoke all candidates and pick a result afterward.
- **Account for handler effects and resources**: All memory reads/writes, allocations, residual errors, and effects performed by a protocol entry remain part of the enclosing computation's summary. Eliminating an error or effect tag from a row never erases the handler's own side effects.

## Compiler Implementation Guidance

Protocol elaboration follows a five-step pipeline:

1. **Form protocol query**: Derive the compiler-bound protocol trait query and known types from the syntactic construct without prematurely pinning open result inference variables.
2. **Resolve implementation**: Execute ordinary trait implementation selection, phase checking, and dependency substitution.
3. **Check remaining inputs**: Project protocol associated items to type-check remaining operands and maintain exact binding scopes.
4. **Verify operation-specific invariants**: Apply the construct's dedicated rules for control flow, error/effect row subsumption, memory effects, and resource/reachability obligations.
5. **Emit lowered call**: Generate a call solely for the selected entry point, retaining both the original syntax construct and resolved implementation source for diagnostics.

### Handler Elaboration and Distinct Inference Relations

- **Capability handler wiring**: Elaboration connects the resolved protocol entry and environment directly into handler branches: the success path delivers the normal value, the handled branch invokes the resolved entry, and residual branches forward remaining errors or effects according to row relations. For algebraic effects, elaboration additionally wires the operation result and continuation resumption path under the resumption contract—locating the trait implementation alone is never sufficient.
- **No ad-hoc type merging**: Literal-suffix result inference, handler return-type unification, and pattern-view variable binding each follow their own input/output type relation. Sharing the underlying trait resolution engine never authorizes collapsing them into an ad-hoc shared type-merging rule.
