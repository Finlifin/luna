# Traits and Implementations

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/traits/index.md)

## Overview

A **trait** is a nominal interface abstraction in Flurry, drawing on the design experience of Haskell type classes and Rust traits. Unlike structural duck typing, where any type that happens to expose matching member names satisfies an interface, a nominal interface requires implementers to opt in explicitly. Explicit opt-in allows the compiler to verify interface conformance at the definition site rather than postponing incompatibility diagnostics to distant call sites.

A generic function can require its parameter types to support a specific set of operations without knowing which concrete types will eventually be supplied. The **trait** states that requirement as a named contract, while an **implementation** (`impl`) defines how a specific type—or family of types—fulfills that contract.

For developers coming from C, a trait can be understood initially as a named set of operations governed by explicit preconditions, postconditions, and resource contracts. Using a trait does not force every object to carry a vtable or table of function pointers: when the concrete type and implementation are statically known, the compiler resolves the target directly and emits a direct call. Only when concrete types must be chosen or mixed at runtime does a program opt into a [dynamic interface](dynamic-interfaces.md).

## Syntax

```text
trait_def -> (pure comptime)? trait id (:- expr)? clauses? { (assoc_decl | definition | statement)* }
impl_trait_def -> comptime? impl expr for expr clauses? { (assoc_decl | definition | statement)* }
impl_def -> comptime? impl expr clauses? { (definition | statement)* }
derive_def -> comptime? derive (':' id)? expr (',' expr)* ','? for expr clauses?
trait_bound_decl_clause -> id :- expr
type_cast -> expr.as(expr)
dyn_cast -> expr.dyn(expr)
```

Expressions (`expr`), parameter lists, and `where` / `requires` clauses follow the [global grammar](../grammar/syntax).

Key syntactic forms include:

- **Trait bounds**: `where T :- Reading` declares type parameter `T` and constrains it to implement `Reading`.
- **Explicit interface views**: `value.as(Reading)` selects `Reading` unambiguously as the interface source for subsequent member projection or associated-item access.
- **Dynamic erasure**: `value.dyn(Reading)` packages a value or pointer together with its resolved `Reading` implementation evidence into a dynamic interface value.
- **Positive capability conjunctions**: Both supertrait lists and trait bounds accept `A + B + C` to require multiple interfaces simultaneously, such as `trait Report :- Reading + Named` and `where T :- Reading + Named`.
- **Negative constraints**: Negative requirements belong in `requires` clauses—for example, `requires not (T :- Disabled)`—and are never placed inside the positive `+` capability conjunctions of supertrait lists or `:-` bounds.

> [!NOTE]
> The productions above summarize the core trait forms. Complete productions including `unsafe`, `final`, named implementations (`impl:name`), explicit negative implementations (`impl not ...`), and `impl use` mounting are specified in [Interface Declarations and Contracts](declarations.md) and [Package Ownership and Coherence](coherence.md).

## Formal Definition

### Three Distinct Semantic Objects

Flurry separates three objects that are often conflated in informal discussion:

| Semantic Object | Example | Meaning |
|---|---|---|
| **Trait declaration** | `Reading` | The nominal declaration identity of the interface, together with its parameter schema and member requirements |
| **Complete interface instance** | `Encode<.json>` | A trait declaration paired with all of its semantic arguments (type arguments, value arguments, symbols, etc.) |
| **Implementation instance** | `Reading for Gauge` | A concrete or parameterized implementation fulfilling a complete interface instance for a subject type, together with its parameter substitution |

Two rules follow directly from keeping these three objects distinct:

1. **Nominal identity is never inferred from structure**: Two traits that declare identically named methods with identical signatures remain distinct interfaces. Implementing one never satisfies the other, and calling a method from one cannot silently substitute for the other.
2. **Applicability is separate from dependency delivery**: Determining that an implementation instance applies to a query identifies the implementation declaration and its type-level substitution, but does not by itself guarantee that every runtime dependency required by its methods (such as a specific allocator handle or backing context) is already present. Resolution first establishes the implementation declaration, and then dependency delivery obtains the required runtime environment from explicit inputs or enclosing scope bindings.

### Reading Roadmap

The trait subsystem is organized across the following specification chapters:

| Question | Specification Chapter |
|---|---|
| How are traits, associated items, default methods, unsafe invariants, and supertrait requirements declared and checked? | [Interface Declarations and Contracts](declarations.md) |
| How are multiple implementations indexed, matched, ranked, and selected? | [Implementation Resolution and Structural Indexing](implementation-resolution.md) |
| Which package may declare an implementation, how does `impl use` work, and which overlaps conflict? | [Package Ownership and Coherence](coherence.md) |
| How are runtime-dependent implementations bound and delivered across calls? | [Substitution and Dependency Delivery](../type/substitution-inference.md) |
| How do member expressions pick an interface source and adapt receivers? | [Member Projection](../type/member-projection.md), [Receiver Adaptation](../type/receiver-adaptation.md) |
| How do two-phase traits, `pure comptime trait`, and same-named method phase priorities work? | [Two-Phase Traits](../comptime/the-comptime-phases-of-traits.md) |
| How are derivation strategies defined, selected, and verified? | [Derivation and Strategies](derivation.md) |
| How are concrete types erased while preserving callable interfaces and environments? | [Dynamic Interfaces and Environments](dynamic-interfaces.md) |
| How do operators, literal suffixes, pattern views, and handlers connect to traits? | [Syntax Protocols and Capability Entry Points](protocols.md) |

### Invocation Guarantees and Source Pinning

Flurry enforces three foundational invariants whenever code invokes a trait member:

#### 1. Substitutability of Implementations

If a caller satisfies every requirement stated by a trait declaration and its complete interface instance, the caller is entitled to invoke the interface's operations without knowing which concrete implementation will execute. Consequently:

- An implementation **must not** introduce preconditions that the trait does not require of the caller.
- An implementation **must not** demand error-handling capabilities or algebraic effect handlers beyond those allowed by the trait signature.
- An implementation **must not** weaken postconditions or result guarantees promised by the trait.
- Any additional dependencies needed internally by an implementation must either be legally closed over inside the implementation or obtained through environmental relationships explicitly expressed by the interface.

#### 2. Definition-Site Member Source Pinning

The interface source of every member access is fixed during definition checking, not deferred to instantiation:

- When a generic function checks `value.read()` under `where T :- Reading`, the compiler permanently records `Reading.read` as the member source.
- Later monomorphization or instantiation determines *which implementation* of `Reading` applies to the concrete `T` and resolves its associated items, but it **never** re-searches and switches to a different identically named trait (for example, an unrelated `Stream.read` that happens to be implemented for the concrete type).
- Structural specificity compares competing implementations *within* a single resolved trait query; it is never used to resolve name ambiguity *across* two different traits.

#### 3. Comptime Unqualified Lookup Priority

Unqualified member lookup in a compile-time evaluation context obeys an additional declaration-level layering rule:

- Legal implementation sources from `pure comptime trait` declarations form a priority layer ahead of ordinary traits.
- A source in the priority layer is selected only when it is unique within that layer; multiple competing `pure comptime trait` sources remain ambiguous and require disambiguation.
- This rule never alters explicit interface queries (`value.as(Trait).method()`), and it never uses implementation structural specificity to pick a winner between two distinct traits.

| Lookup Context | Explicit Source (`x.as(Tr).m()`) | Unqualified Lookup (`x.m()`) |
|---|---|---|
| Runtime expression | Uses `Tr` directly (runtime phase) | Searches legal runtime sources; ambiguity across distinct traits is rejected |
| Comptime expression | Uses `Tr` directly (comptime phase / execution stage) | Checks `pure comptime trait` layer first; falls back to ordinary traits only if the priority layer has no legal or pending source |

## Common Examples

### Basic Static Polymorphism with a Nominal Trait

In the following example, two distinct device types implement the same `Reading` interface, and `show_reading` depends only on the interface contract:

```flurry
trait Reading {
    fn read(*self) -> u32;
}

struct Gauge {
    value: u32,
}

struct FixedReading {}

impl Reading for Gauge {
    fn read(*self) -> u32 {
        self.value.*
    }
}

impl Reading for FixedReading {
    fn read(*self) -> u32 {
        100
    }
}

fn show_reading(value: *T)
where T :- Reading
{
    println("reading: {}", value.read());
}

test {
    let gauge = Gauge { value: 27 }
    let fixed = FixedReading {}
    show_reading(gauge.ref);
    show_reading(fixed.ref);
}
```

Running the test prints `reading: 27` followed by `reading: 100`. The body of `show_reading` is type-checked strictly against `Reading`. When instantiated with `Gauge` and `FixedReading`, the compiler selects each concrete implementation directly without converting either value into a dynamic interface.

### Disambiguating Identically Named Methods with `.as(...)`

Because traits are nominal, two independent traits may declare a method named `read` with different contracts. When a type implements both, an unqualified `gauge.read()` is ambiguous and rejected by the compiler; the caller selects the intended contract explicitly via `.as(...)`:

```flurry
trait Reading {
    fn read(*self) -> u32;
}

trait DiagnosticReading {
    fn read(*self) -> u32;
}

struct Gauge {
    value: u32,
}

impl Reading for Gauge {
    fn read(*self) -> u32 {
        self.value.*
    }
}

impl DiagnosticReading for Gauge {
    fn read(*self) -> u32 {
        self.value.* + 1
    }
}

test {
    let gauge = Gauge { value: 27 }
    -- Rejected if written unqualified: `gauge.read()` is ambiguous between Reading and DiagnosticReading.
    let operational = gauge.as(Reading).read();
    let diagnostic = gauge.as(DiagnosticReading).read();
    println("{} {}", operational, diagnostic);
}
```

Sharing a method name (`read`) and even an identical signature (`fn read(*self) -> u32`) does not establish contract equivalence between `Reading` and `DiagnosticReading`. Explicit projection (`gauge.as(Reading).read()`) preserves nominal provenance.

### Complete Interface Instances Parameterized by Values

A single trait declaration can produce distinct complete interface instances by varying its compile-time arguments. Each complete interface instance has its own implementation space:

```flurry
trait Encode
where format: Symbol
{
    fn tag(*self) -> str;
}

struct Packet {
    seq: u32,
}

impl Encode<.json> for Packet {
    fn tag(*self) -> str {
        "json"
    }
}

impl Encode<.binary> for Packet {
    fn tag(*self) -> str {
        "binary"
    }
}

fn describe_json(packet: *T) -> str
where T :- Encode<.json>
{
    packet.as(Encode<.json>).tag()
}
```

Here `Encode` is the trait declaration, `Encode<.json>` and `Encode<.binary>` are two distinct complete interface instances, and `Encode<.json> for Packet` is a specific implementation instance. Implementing `Encode<.json>` for `Packet` neither conflicts with nor implies `Encode<.binary>` for `Packet`.

### Choosing Between Inherent `impl`, Static Trait Bounds, and `dyn Trait`

| Mechanism | Syntax | Dispatch Model | Typical Use Case |
|---|---|---|---|
| Inherent `impl` | `impl Gauge { ... }` | Always static, single concrete type | Type-specific constructors, helpers, and domain operations that do not abstract across types |
| Static trait bound | `fn f(x: *T) where T :- Reading` | Static (monomorphized / specialized) | Zero-overhead generic algorithms, associated-type programming, compile-time protocols |
| Dynamic interface | `fn f(x: *dyn Reading)` | Dynamic (dispatch table + optional `%c` environment) | Heterogeneous collections, runtime plugin registries, ABI/module boundaries hiding concrete types |

Inherent methods belong exclusively to the subject type's defining package, whereas trait implementations participate in cross-package abstraction, coherence checking, and dynamic encapsulation.

## Key Differences from Rust, Zig, C, and C++

| Language | Comparable Mechanism and Architectural Differences |
|---|---|
| **Rust** | Rust's `trait` and `impl` are the closest direct counterparts. Flurry extends this model so implementations can carry runtime dependencies (such as runtime-dependent allocators or contexts) and resolves overlapping implementations across different specificity levels via normalized structural specificity. See [Rust traits](https://doc.rust-lang.org/reference/items/traits.html). |
| **Zig** | Zig does not provide a nominal trait and implementation system; generic interfaces are typically structured through `comptime` parameters and compile-time duck-typed operation checks. See [Zig comptime](https://ziglang.org/documentation/master/#comptime). |
| **C** | C has no built-in trait mechanism; runtime polymorphism is built manually using function pointer tables and explicit context pointers, while static specialization is organized manually or with preprocessor macros. See [C11 Draft §6.7.6.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf). |
| **C++** | C++ separates interface constraints (`concepts`), static polymorphism (templates), and dynamic dispatch (`virtual` member functions). Flurry unifies static and dynamic interface fulfillment under standalone nominal `impl` blocks checked against a single trait contract. See [C++ constraints](https://eel.is/c++draft/temp.constr) and [C++ virtual functions](https://eel.is/c++draft/class.virtual). |

## Runtime Implementation Design Guidance

A checked trait invocation requires at minimum three pieces of runtime information when lowered to machine code:

1. **The concrete entry point** (resolved directly for static calls, or loaded through a dispatch table for dynamic calls).
2. **The receiver** (adapted to the value or pointer representation expected by the selected method).
3. **The runtime environment** actually referenced by the method or its implementation (if any).

Facts that serve solely to discharge compile-time type checking—such as marker traits, type-equality proofs, or purely compile-time associated types—occupy zero runtime storage and generate no runtime parameters.

Conversely, avoiding per-object vtables does **not** mean an operation needs no runtime dependency parameters. If an implementation depends on a particular runtime allocator or external store, that dependency must be obtainable at every use site through explicit passing or an enclosing environment delivery plan.

## Compiler Implementation Guidance

Every trait usage flows through a single, unified elaboration and checking pipeline:

1. **Parse and resolve interface identity**: Resolve the trait declaration and all semantic arguments to form a complete interface instance, identifying the subject type and required phase (`runtime` or `comptime`).
2. **Retrieve candidates**: Query the legal implementation world for applicable candidates, preserving each candidate's normalized subject head, `requires` clauses, and open parameters.
3. **Solve and rank candidates**: Isolate per-candidate inference transactions, rank applicable candidates by normalized structural specificity, and handle pending (`Unknown`) candidates or conflicts without premature commitment.
4. **Verify interface contracts**: Validate associated items, default member substitutions, safety/purity boundaries, and precondition/postcondition/effect/error obligations.
5. **Pin source and build delivery plan**: Permanently pin the resolved member source and substitution, and construct the runtime dependency delivery plan for any open environmental inputs.
6. **Check call site and lower**: Verify receiver adaptation, argument compatibility, and resource/reachability validity before lowering the call to its concrete target or dynamic dispatch entry.

Implementation evidence recorded by the compiler **must** retain:

- The implementation declaration identity;
- The complete interface instance;
- The resolved parameter substitution;
- The proof obligations justifying all `requires` and supertrait bounds;
- The environmental dependency relationships.

A bare boolean "type `T` implements `Tr`" is insufficient: downstream stages require full structured evidence to project associated items, construct dynamic interface dispatch tables, verify cross-stage freezing, and elaborate automatic cleanup (`Drop`).
