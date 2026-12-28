# Interface Declarations and Contracts

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/traits/declarations.md)

## Overview

A trait declaration defines the exact contract that callers may rely upon without inspecting any concrete implementation. Within a trait body:

- **Methods** specify callable operations together with their receiver forms, execution stages, purity, safety, error rows, effect rows, and contracts.
- **Associated items** specify types or compile-time values that vary with each implementation and tie the trait's methods together.
- **Default members** place reusable implementations directly inside the interface so implementers only need to supply the minimal core operations.

The more precisely a trait states its contract, the less generic code needs to assume about concrete data layouts or implementation internals.

## Syntax

```text
trait_def -> (unsafe | pure comptime)? trait id (:- expr)? clauses? { (assoc_decl | definition | statement)* }
assoc_decl -> final? assoc id: expr (= default)? clauses?
impl_trait_def -> comptime? unsafe? final? impl not? expr for expr clauses? { (assoc_decl | definition | statement)* }
trait_bound_decl_clause -> id :- expr
normal_form_head_application -> expr<argument*>
for_type -> for<parameter_type*> expr
```

### Key Syntactic Rules

1. **Unsafe traits and implementations**:
   - `unsafe trait` declares an interface whose contract includes invariants that the compiler cannot prove from member signatures alone.
   - Implementing an `unsafe trait` requires `unsafe impl` (or `comptime unsafe impl` for the comptime phase). Named implementations (`impl:name`) assume this obligation at their definition site and carry it forward when mounted. Ordinary safe traits use ordinary `impl`.
   - Method invocation safety depends solely on the method's own signature. Writing `unsafe impl` neither makes its method bodies implicit `unsafe` blocks nor requires callers to use `unsafe` when invoking safe methods declared on the trait.

2. **Associated item syntax (`assoc`)**:
   - Associated items have exactly one declaration form: `assoc id: type_expr (= default_expr)? clauses?`. There is **no** parameterized-header form such as `assoc id<parameter*>: expr`.
   - When an associated type or value must be computed from parameters, declare `type_expr` as a pure compile-time function type or use the `for<parameter*> type_expr` syntax. The form `for<parameter*> type_expr` is syntax sugar for `pure comptime fn<parameter*> -> type_expr` and is valid in signatures, type positions, expression positions, and associated items (for example, `assoc Tmp: for<S: Type> Type;`).

3. **Abstract vs. default methods**:
   - Required methods without a default body end with a semicolon (`;`).
   - Methods with a default body use ordinary function definition syntax. Phase attributes and execution-stage rules are detailed in [Two-Phase Traits](../comptime/the-comptime-phases-of-traits.md).

4. **Comptime-only traits (`pure comptime trait`)**:
   - `pure comptime trait` restricts the entire interface to the comptime phase. Here `pure` means **only** (comptime-phase only), **not** mathematical purity or absence of side effects.
   - Associated items, methods, and default members inside a `pure comptime trait` do not need per-item phase attributes. Implementations are still written `comptime impl`, and methods intended to execute at compile time must still explicitly declare `comptime fn`.
   - An ordinary trait and a `pure comptime trait` may independently provide identically named methods for the same type. Unqualified comptime member lookup prioritizes legal sources from `pure comptime trait`; full rules and boundaries appear in [Two-Phase Traits](../comptime/the-comptime-phases-of-traits.md).

5. **Supertrait and bound conjunctions (`+`)**:
   - The expression on the right-hand side of `:-` in both supertrait declarations and trait bounds accepts `+` to combine multiple positive interface requirements: `trait Report :- Reading + Named` and `where T :- Reading + Named`.
   - Negative requirements are never written inside `:-` conjunctions; they are written as boolean type propositions in `requires` clauses, such as `requires not (T :- Disabled)`.

6. **Declaring vs. constraining type variables in `where`**:
   - There are two valid ways to introduce and constrain a type parameter:
     - Explicit separation: `where T, requires T :- Reading + Named` declares `T` and then constrains it with a type proposition in `requires`.
     - Combined shorthand: `where T :- Reading + Named` is syntax sugar that declares and constrains `T` in one clause.
   - `requires` never introduces a new parameter binding, and it is not an infix operator between a parameter name and a trait expression. Consequently, `where T requires Reading` is **syntactically and semantically illegal**. For example, an iterator adapter may write `where I :- Iterator, U` or `where I, U, requires I :- Iterator`, but never `where I requires Iterator, U`.

### Trait Declaration Modifiers and Matching Implementation Forms

The table below summarizes how trait-level modifiers pair with valid `impl` headers and member-level modifiers:

| Trait Declaration | Required `impl` Form | Member Phases Permitted | Effect on Method `unsafe fn` / `pure fn` |
|---|---|---|---|
| `trait Tr` | `impl Tr for T` (runtime), `comptime impl Tr for T` (comptime) | Runtime phase by default; `^attrs.comptime_phase` for comptime phase | Each method independently enforces its own `unsafe fn` and `pure fn` contract |
| `unsafe trait Tr` | `unsafe impl Tr for T` (runtime), `comptime unsafe impl Tr for T` (comptime) | Runtime phase by default; `^attrs.comptime_phase` for comptime phase | `unsafe impl` discharges only trait invariants; method `unsafe fn` / `pure fn` boundaries remain unchanged |
| `pure comptime trait Tr` | `comptime impl Tr for T` | Comptime phase only (runtime-phase members forbidden) | `pure` means comptime-phase **only**, not method purity; methods running at comptime still declare `comptime fn` |

## Formal Definition

### Identity, Parameters, and Legal Implementation Subjects

Every `trait` declaration establishes a unique nominal identity. A **complete interface instance** is uniquely determined by that declaration identity together with all of its semantic arguments. Interface parameters may be types (`Type`) or any other compile-time value permitted by the trait's contract (such as `bool`, `u32`, `Symbol`, or records). Associated items are *outputs* provided by a selected implementation; querying an associated item never turns it into an input parameter of the trait.

An implementation subject must be a type value eligible for user implementation, which includes qualifying runtime-dependent types. Ordinary runtime values use an interface via their type, implementation evidence, and environment; two values of the same type do not obtain distinct implementation identities merely because their runtime contents differ.

#### Prohibited User Implementation Subjects

Certain language-internal type families cannot serve as the subject of a user `impl`:

- Embedded-layer types such as reachability types;
- Contextual Modal Type Theory (CMTT) code/context types;
- Closure types (`%env fn(...) -> ...`).

This restriction is enforced against the **final resolved subject**:

- Both direct implementations (`impl Tr for Forbidden`) and generic/wildcard implementations (`impl Tr for T where T`) must check subject eligibility after substitution.
- A `typealias` never hides or bypasses the true underlying subject.
- A legal nominal wrapper (such as a `struct` or `newtype`) is checked independently according to its own nominal identity and resource contract; it is not blanket-rejected merely because it contains a field of a restricted type.

Language-provided invocation, code-splicing, and resource capabilities do not require users to write manual `impl` blocks for these restricted types. Likewise, the fact that a type can be passed as a first-class value does not entitle user code to fabricate the compiler-managed code items, bindings, or environments required by the language runtime.

```flurry
trait Tag {
    fn tag(*self) -> str;
}

typealias ClosureAlias = %{scale: u32} fn(u32) -> u32;

-- Rejected: `typealias` does not hide the underlying closure type, which is prohibited as a user impl subject.
-- impl Tag for ClosureAlias {
--     fn tag(*self) -> str { "closure" }
-- }

-- Valid: `ScaledAction` is a nominal struct with its own identity and resource contract.
struct ScaledAction {
    action: %{scale: u32} fn(u32) -> u32,
}

impl Tag for ScaledAction {
    fn tag(*self) -> str { "scaled_action" }
}
```

### Implementer-Assumed Invariants

An `unsafe trait` declares semantic invariants that safe callers may rely on, but that the compiler cannot mechanically verify from method signatures alone.

#### Obligations on Authors and Implementers

- **Trait authors** must clearly document the exact invariants that every implementation must uphold.
- **Implementers** write `unsafe impl` (or `comptime unsafe impl`), assuming legal responsibility for those invariants across *all* parameter instantiations permitted by the implementation's `where` and `requires` clauses.
- Named implementations, local implementations, and cross-package implementations are all checked against the resolved identity of the target trait.
- Inherent implementations (`impl MyType`) and implementations of ordinary safe traits **must not** be written with `unsafe impl`.

#### Preservation of Method-Level Safety and Purity

`unsafe impl` discharges only the trait-level invariants:

- Every member inside the implementation is still checked against its own declared signature.
- Callers only need an `unsafe` block when invoking a method declared `unsafe fn`, regardless of whether the enclosing trait is `unsafe trait`.
- An implementation cannot add or remove `unsafe fn` on a method relative to the trait declaration, nor can it drop a `pure fn` purity promise made by the trait.
- For two-phase traits, runtime-phase and comptime-phase members are verified independently against their respective phase contracts.

#### Standard Library Protocols Using `unsafe trait`

Standard library protocols that rely on implementer-guaranteed safety invariants use this uniform `unsafe trait` / `unsafe impl` mechanism:

| Standard Protocol | Reference | Core Invariant Assumed by Implementer |
|---|---|---|
| `std.mem.Allocator` | DR-0012 | Returned `RawBlock` values are valid, exclusively owned, properly aligned, and satisfy the requested layout size; pairs with `unsafe fn RawBlock.from_raw_parts` to guard the allocation boundary. |
| `std.sync.Send` and `std.sync.Sync` | DR-0014 | Cross-thread ownership transfer (`Send`) and shared cross-thread access (`Sync`) thread-safety contracts. User types should prefer compiler-verified structural derivation (`derive Send, Sync`, recursively checking every field); hand-written `unsafe impl` is reserved for low-level concurrency primitives (`Arc`, `Mutex`, `RwLock`, channels). Non-thread-safe types (`*T`, `Rc<T>`, `MutexGuard<T>`, `Continuation`, `Slice<T>`) declare explicit negative implementations (`impl not Send` / `impl not Sync`) to prevent downstream wrappers from forging positive implementations. |
| `builtin.OptionCase`, `std.runtime.StackPool`, stable pattern view protocols | Core / stdlib | Low-level layout, niche/tag, stack-lifetime, and view-stability invariants enforced across the language and runtime boundary. |

### Associated Items

An `assoc` declaration may have **any legal type**, not only `Type`—`assoc Element: Type` is simply the most common special case. Every associated item still obeys the rules of its type and phase; allowing arbitrary types does not allow runtime object contents to participate in arbitrary compile-time evaluation.

#### Resolution, Uniqueness, and Cycles

- Associated items are always projected through a specific complete interface instance (e.g., `Counter.as(SampleSource).Element`).
- Declaring `assoc Element: Type;` in two different traits does not imply equality between their `Element` projections.
- Any trait member whose signature references another associated item is re-checked after associated-item substitution.
- Cyclic associated-item definitions cannot be used as circular proof of their own validity.

#### Defaults, Required Items, and Specialization Overridability (DR-0013 B1)

- An associated item with a default definition (`= default_expr`) may be overridden by an implementation; if omitted, the default is used.
- An associated item without a default is mandatory and must be provided by the implementation. A missing item cannot be filled by a same-named member from another phase or another trait.
- **Specialization overridability (DR-0013 B1)**: Under structural-specificity specialization, if a wildcard or lower-specificity implementation can still be overridden by a more specific implementation, its associated type **remains an abstract symbol** `T.as(Tr).Assoc` during generic definition-site `ordinary` normalization. It is **not** eagerly reduced to the wildcard implementation's right-hand side unless the implementation or the specific `assoc` item is explicitly marked `final` (or the subject itself is closed and cannot be specialized further).

#### Generic Associated Value Initializers

The initializer of a generic associated value may depend on interface value parameters and invoke `comptime fn` helpers. The compiler checks the initializer symbolically at the definition site, and executes it only after a concrete implementation has been selected and its parameters substituted; unbound parameters are never evaluated as closed constants at the generic definition site:

```flurry
comptime fn invert(value: bool) -> bool { not value }

trait Flags where enabled: bool {
    assoc inverted: bool = invert(enabled);
}

struct Switch where enabled: bool {}
impl Flags<enabled> for Switch<enabled> where enabled: bool {}

fn check() -> bool {
    not Switch<true>.as(Flags<true>).inverted
        and Switch<false>.as(Flags<false>).inverted
}
```

Here `Switch<true>.as(Flags<true>).inverted` evaluates to `false`, while `Switch<false>.as(Flags<false>).inverted` evaluates to `true`. Initializer execution obeys all `comptime` preconditions, phase limits, and evaluation budgets. Initializers do not remain as runtime code inside concrete instances. Associated items may reference one another, but cyclic initialization never becomes valid merely because evaluation is deferred until instantiation.

#### Initializers Returning Runtime Function Values

An associated value initializer may also select and return a **runtime function value**:

- The frozen result preserves the function's declaration identity and generic arguments.
- For a trait method value, the frozen result also preserves the interface source, `Self`, and both interface and method arguments.
- The selector function executes at compile time, while the chosen runtime function body executes only when called at runtime.
- While ordinary callables cannot yet carry program verification contracts, converting a trait method value that carries program contracts into an ordinary callable is **explicitly rejected**; the compiler never degrades it to a raw implementation function to bypass the trait's contract.

```flurry
fn inc(x: u32) -> u32 { x + 1 }
fn dec(x: u32) -> u32 { x - 1 }

comptime fn choose_op(up: bool) -> fn(u32) -> u32 {
    if up { inc } else { dec }
}

trait Stepper where up: bool {
    assoc step_fn: fn(u32) -> u32 = choose_op(up);
}

struct Counter where up: bool {}
impl Stepper<up> for Counter<up> where up: bool {}

fn apply_step(value: u32) -> u32 {
    -- `choose_op(true)` runs at compile time; `inc` runs at runtime.
    let f = Counter<true>.as(Stepper<true>).step_fn;
    f(value)
}
```

In this example, `choose_op` executes entirely at compile time when `Stepper<true>` is instantiated, freezing the runtime function identity `inc`. If a trait method additionally carries a program-level `requires` or `ensures` contract that an ordinary `fn(u32) -> u32` value cannot represent, projecting that method into an ordinary callable is rejected rather than silently stripping the contract.

### Default Methods

A default method body is type-checked strictly under the obligations declared by the trait itself:

- It may call sibling methods, access associated items of the same trait, and rely on capabilities guaranteed by declared supertraits.
- It **must not** rely on fields, inherent methods, or unstated traits that merely happen to exist on a particular implementing type.

When an implementation adopts a default method, the compiler substitutes `Self`, interface arguments, and associated items, and verifies all resulting obligations. Overriding a default method in an `impl` replaces the member within that single implementation; it never creates a second competing implementation, nor does it establish import-order overloading.

### Supertraits, Negative Requirements, and Contract Substitution

#### Positive Capability Conjunctions

`trait D :- A + B + C` requires every implementation subject of `D` to also satisfy `A`, `B`, and `C`. Likewise, `where T :- A + B + C` requires `T` to supply evidence for all three interfaces. Each term in a `+` conjunction may be any complete parameterized trait expression, not merely a bare trait identifier.

Conjunctions obey four strict rules:

1. Each interface requirement must hold independently.
2. Conjunction never merges the nominal identities of `A`, `B`, and `C`.
3. Left-to-right writing order never assigns name-resolution priority when two supertraits declare identically named members.
4. Defining a method inside `D` with the same name as a method in `A` does not automatically implement `A`.

Inside generic code that holds legal evidence for `D`, all capabilities from `A`, `B`, and `C` are available, and every resolved invocation preserves its true originating trait source.

#### Negative Requirements and Legal Negative Evidence (DR-0013 A1)

Both supertrait lists (`trait D :- ...`) and bound clauses (`where T :- ...`) are strictly for **positive** capability combinations. Negative requirements are written inside `requires` clauses, such as `where T :- A + B, requires not (T :- C)`.

Flurry **forbids open-world negation-as-failure (NAF)**: failing to find an implementation of `C`, or encountering a pending (`Unknown`) query, never proves `not (T :- C)`. Negative evidence may only be introduced through three sound rules (DR-0013 A1):

1. **Explicit negative implementations**: `impl not C for T where ...`, subject to the exact same orphan ownership and coherence overlap checks as positive `impl` declarations (strictly prohibited from overlapping with any positive `impl C`). This provides cross-package, open-world-stable negative evidence.
2. **Closed local orphan pairs**: The current package owns the defining package of *both* the subject `T` and the trait `C`. Because orphan rules forbid any downstream package from adding `impl C for T`, the absence of any applicable positive implementation inside the current package legally yields negative evidence.
3. **Built-in mutual exclusions and prohibited subjects**: Types explicitly forbidden from user implementation or governed by built-in mutual exclusions—such as closure types, the mutual exclusion between `Linear` and `Copy`, and standard library negative implementations on `*T`, `Rc<T>`, `MutexGuard<T>`, `Continuation`, and `Slice<T>`.

| Negative Evidence Source | Open-World Stable? | Requires Both `T` and `C` Local? | Example |
|---|---|---|---|
| Explicit `impl not C for T` | Yes | No (follows standard orphan rules) | `impl not Send for *T where T {}` |
| Closed local orphan pair | Yes | Yes | Local `MyHandle` + local `MyMarker` with no positive `impl` |
| Built-in exclusion / forbidden subject | Yes | No | `Linear` vs. `Copy`; closure types |
| "No positive `impl` found" on foreign pair | **No (Rejected)** | N/A | Forbidden open-world NAF |

#### Contract Substitution Rules

Every method in an `impl` must fulfill the contract declared by the trait across parameters, receiver, return value, and phase. The exact substitution direction for each contract dimension is summarized below:

| Contract Dimension | Trait Declares | Valid in `impl` | Rejected in `impl` |
|---|---|---|---|
| Preconditions (`requires`) | `P_trait` | Same or weaker (`P_trait => P_impl`) | Stronger precondition not implied by `P_trait` |
| Postconditions (`ensures`) | `Q_trait` | Same or stronger (`Q_impl => Q_trait`) | Weaker postcondition that fails to imply `Q_trait` |
| Error row (`!E`) | Row `R_err` | Subset of `R_err` (fewer or same errors) | Introducing any error tag outside `R_err` |
| Effect row (`#E`) | Row `R_eff` | Subset of `R_eff` (fewer or same effects) | Introducing any effect operation outside `R_eff` |
| Purity (`pure fn`) | `pure fn` | Must remain `pure fn` | Dropping `pure` on a trait-promised pure method |
| Safety (`unsafe fn`) | `unsafe fn` vs. safe `fn` | Exact match with trait method safety | Adding `unsafe` to a safe trait method or mismatching the boundary |
| Phase (`runtime` vs. `comptime`) | Member's declared phase | Must reside in matching `impl` / `comptime impl` | Filling a missing phase member from the other phase |
| Signature adaptation | Trait signature | Differences backed by defined adaptation rules | Arbitrary parameter contravariance or return-type covariance |

Any permitted difference between trait and implementation signatures must come from an explicitly defined adaptation rule; Flurry does not open arbitrary parameter contravariance or return-type covariance here.

## Common Examples

### Associated Type, Associated Constant, and Default Method

The following interface combines a required associated type, a defaulted associated integer value, a required method, and a default method:

```flurry
trait SampleSource {
    assoc Element: Type;
    assoc capacity: usize = 1;

    fn sample(*self) -> Element;

    fn declared_capacity(*self) -> usize {
        Self.as(SampleSource).capacity
    }
}

struct Counter {
    value: u32,
}

impl SampleSource for Counter {
    assoc Element: Type = u32;

    fn sample(*self) -> u32 {
        self.value.*
    }
}

test {
    let counter = Counter { value: 12 }
    let sample: Counter.as(SampleSource).Element = counter.sample();
    println("{} {}", sample, counter.declared_capacity());
}
```

This prints `12 1`. `Element` is an associated type (`Type`), while `capacity` is an associated `usize` value defaulting to `1` (which an implementation may override). Because `declared_capacity` never touches concrete fields of `Counter`, it is verified once at the trait definition site.

### Parameterized Associated Types Using `for<...>`

Because `assoc` has no angle-bracket header form, a parameterized associated type uses `for<parameter*> type_expr`:

```flurry
trait Mapper {
    -- Valid: `for<S: Type> Type` desugars to `pure comptime fn<S: Type> -> Type`.
    assoc Output: for<S: Type> Type;
}

-- Rejected syntax:
-- trait BadMapper {
--     assoc Output<S: Type>: Type;
-- }
```

### Multiple Supertraits and Capability Conjunctions

Multiple supertraits require independent implementations without generating duplicate code:

```flurry
trait Reading {
    fn read(*self) -> u32;
}

trait Named {
    fn name(*self) -> str;
}

trait Report :- Reading + Named {
    fn report(*self) {
        println("{}: {}", self.as(Named).name(), self.as(Reading).read());
    }
}

struct Meter {
    value: u32,
}

impl Reading for Meter {
    fn read(*self) -> u32 {
        self.value.*
    }
}

impl Named for Meter {
    fn name(*self) -> str {
        "meter"
    }
}

impl Report for Meter {}

fn show_reading(value: *T)
where T :- Reading + Named
{
    println("{}: {}", value.as(Named).name(), value.as(Reading).read());
}

test {
    let meter = Meter { value: 8 }
    meter.report();
    show_reading(meter.ref);
}
```

Both lines output `meter: 8`. Both `Report`'s supertrait list and `show_reading`'s parameter bound require `Reading` and `Named` to hold independently. Removing either `impl Reading for Meter` or `impl Named for Meter` causes `impl Report for Meter {}` to fail supertrait checking. Similarly, changing `Meter`'s `read` to return `str` fails signature conformance against `Reading`'s `u32` return type.

### Supertrait Diamonds and Explicit Disambiguation

Because conjunction never merges trait identities or assigns left-to-right precedence, a diamond hierarchy shares the single base implementation without duplication while still requiring explicit `.as(...)` views whenever sibling supertraits declare identically named members:

```flurry
trait Identifiable {
    fn id(*self) -> u32;
}

trait LeftChannel :- Identifiable {
    fn label(*self) -> str;
}

trait RightChannel :- Identifiable {
    fn label(*self) -> str;
}

trait DualChannel :- LeftChannel + RightChannel {
    fn summary(*self) -> u32 {
        -- `Identifiable` is shared unambiguously; `label` exists on both `LeftChannel`
        -- and `RightChannel`, so each call names its originating interface explicitly.
        let _ = self.as(LeftChannel).label();
        let _ = self.as(RightChannel).label();
        self.as(Identifiable).id()
    }
}

struct Bus {
    bus_id: u32,
}

impl Identifiable for Bus {
    fn id(*self) -> u32 { self.bus_id.* }
}

impl LeftChannel for Bus {
    fn label(*self) -> str { "left" }
}

impl RightChannel for Bus {
    fn label(*self) -> str { "right" }
}

impl DualChannel for Bus {}
```

Writing `self.label()` unqualified inside `DualChannel.summary` is rejected even though `LeftChannel` appears before `RightChannel` in `LeftChannel + RightChannel`.

### Associated Item Dependency Cycles (Rejected)

Associated items may reference sibling associated items in their defaults or signatures as long as the dependency graph is acyclic:

```flurry
trait ValidChain {
    assoc base: u32 = 4;
    assoc doubled: u32 = Self.as(ValidChain).base * 2;
}

-- Rejected: cyclic associated-item defaults cannot serve as proof of each other,
-- even if deferred until concrete instantiation.
-- trait CyclicChain {
--     assoc a: u32 = Self.as(CyclicChain).b;
--     assoc b: u32 = Self.as(CyclicChain).a;
-- }
```

### Negative Requirements in `requires` Clauses

Negative constraints are written in `requires` clauses rather than in `:-` conjunctions:

```flurry
-- Continuing Reading and Named from above.
trait Disabled {}

fn show_enabled(value: *T)
where T :- Reading + Named,
    requires not (T :- Disabled)
{
    show_reading(value);
}
```

A caller invoking `show_enabled` must supply positive evidence for `Reading` and `Named` and also establish valid negative evidence for `not (T :- Disabled)`.

### Rejected Example: Invalid Clause Syntax and Contract Strengthening

```flurry
-- Rejected: `requires` is not an operator between a type variable and a trait.
-- fn bad_clause(value: *T)
-- where T requires Reading
-- {
--     let _ = value.read();
-- }

-- Rejected: an implementation cannot demand an error or strengthen preconditions
-- beyond what the trait allows.
enum ReadErr {
    Disconnected,
}

trait SafeReading {
    fn read(*self) -> u32;
}

struct FaultySensor {}

-- Rejected: SafeReading.read promises no errors, so returning !ReadErr u32 violates contract substitution.
-- impl SafeReading for FaultySensor {
--     fn read(*self) -> !ReadErr u32 {
--         error ReadErr.Disconnected
--     }
-- }

-- Rejected: an implementation cannot drop `pure` promised by the trait
-- or add `unsafe` to a safe trait method.
trait PureMetric {
    pure fn metric(*self) -> u32;
}

-- impl PureMetric for FaultySensor {
--     fn metric(*self) -> u32 { 0 }          -- missing `pure`
-- }

-- Rejected: safe trait cannot be implemented with `unsafe impl`.
-- unsafe impl SafeReading for FaultySensor {
--     fn read(*self) -> u32 { 0 }
-- }
```

### Valid Example: `unsafe trait` with Safe Method Calls

```flurry
-- Invariant: `stride()` must return a non-zero alignment-compatible byte stride.
unsafe trait FixedStride {
    fn stride(*self) -> usize;
}

struct WordBlock {}

unsafe impl FixedStride for WordBlock {
    fn stride(*self) -> usize {
        8
    }
}

fn read_stride(block: *T) -> usize
where T :- FixedStride
{
    -- Calling `stride()` requires NO `unsafe` block because `stride` itself is a safe `fn`.
    block.stride()
}
```

## Key Differences from Rust, Zig, C, and C++

Rust also supports default methods, associated items, and supertraits, but separates associated types (`type Item;`) from associated constants (`const N: usize;`) syntactically. Flurry unifies all associated items under `assoc id: type_expr`, where associated types simply have type `Type`. See [Rust traits](https://doc.rust-lang.org/reference/items/traits.html).

Zig can inspect declarations on a type during `comptime`; C passes related constants and function tables explicitly in structs; C++ uses `concepts` for syntactic/semantic constraints and class templates (such as traits classes) for associated member types and implementations. None of these directly corresponds to a nominal trait implementation acting as a single verified source of associated items, phase-checked methods, and safety invariants. See [Zig comptime](https://ziglang.org/documentation/master/#comptime), [C11 §6.7.6.3](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf), and [C++ constraints](https://eel.is/c++draft/temp.constr).

## Runtime Implementation Design Guidance

- **Compile-time erasure**: Associated types and compile-time-known associated constants are erased during lowering and occupy no runtime memory.
- **Environment-backed values**: Any runtime value required by a trait operation is obtained through the environment channels explicitly permitted by the interface.
- **Direct sibling dispatch**: When a default method invokes a sibling method on `self`, the lowered call uses the entry point proven by the same implementation evidence rather than performing dynamic name lookup.
- **Supertrait dispatch**: Supertrait method calls may either inline/devirtualize statically or extract the supertrait entry point from the evidence carried inside a dynamic interface; in both cases, the supertrait's contract must be upheld.

## Compiler Implementation Guidance

Trait declaration and implementation checking proceeds in six stages:

1. **Build trait schema**: Assign declaration identity, parameter context, and member table; record each member's trait phase and function execution stage independently.
2. **Validate defaults and dependencies**: Type-check default associated-item values and default method bodies under the trait's own obligations; construct the associated-item dependency graph.
3. **Match implementation members**: Pair implementation members against trait requirements, inject defaults for omitted defaulted items, and diagnose missing required items or duplicate definitions.
4. **Substitute and verify contracts**: Substitute resolved associated items, then verify all types, phases, safety/purity modifiers, preconditions, postconditions, error rows, and effect rows.
5. **Decompose supertraits and bounds**: Split `A + B + C` conjunctions into per-trait proof obligations on the same subject, gather independent evidence while preserving original member provenance, and detect non-progressing cycles in recursive requirements.
6. **Commit verified evidence**: Emit the complete member table and implementation evidence only upon full success; a failed implementation must never be registered as valid.

### Verification Architecture Notes

- **Contract checking**: Implementation conformance can be structured around the internal verification obligations `trait precondition => impl precondition` and `impl postcondition => trait postcondition`, both conditioned on legal signature matching and receiver/argument adaptation.
- **Effect and error rows**: Error and effect compatibility is checked via the defined row-subsumption relations, not flattened into ordinary boolean implications.
- **Negative constraints**: `requires not (T :- C)` obligations are dispatched to the Propositional Type Constraint (PTC) negative query engine, preserving the implementation world and exact exclusion justification; a failed positive candidate search must never be flipped into negative evidence.
- **Complexity and diagnostics**: Dependency-graph cycle detection runs in `O(V + E)` on a fixed graph; concrete associated-item evaluation and PTC queries incur separate costs. Evaluation budget exhaustion and cyclic definitions are hard diagnostics, never justification for silently falling back to a default value.

### Definition-Site vs. Instantiation-Site Verification Matrix

| Verification Obligation | Checked at Trait / Generic Definition Site | Deferred to Concrete Instantiation |
|---|---|---|
| Trait signature & default method well-typedness | Yes (strictly against trait's own clauses and supertraits) | Re-instantiated with concrete `Self`, args, and associated items |
| `unsafe trait` / `unsafe impl` pairing & method `unsafe fn` / `pure fn` match | Yes | Preserved identically across all instantiations |
| Non-`final` overridable `assoc` type reduction (DR-0013 B1) | Kept symbolic as `T.as(Tr).Assoc` | Unfolded only after final specialization commits |
| Generic associated value initializer (`comptime fn` / lambda) | Type- and stage-checked symbolically under declared domains | Executed once concrete parameters are substituted |
| Negative constraints `requires not (T :- C)` | Checked via PTC negative introduction rules (DR-0013 A1); `Pending` if open | Must be definitively proved (never open-world NAF) |
| Supertrait formation conditions independent of `Self` | Established independently (never bootstrapped from assuming `Tr`) | Verified for concrete arguments |

## Staged Associated Values and Generic Domain Evidence

### Initializers Returning Anonymous Compile-Time Functions

An associated value initializer may evaluate to an anonymous compile-time callable. A captureless lambda preserves its type-checked body and parameter bindings; freezing the lambda neither invokes its body prematurely nor disguises it as a named top-level function. In the example below, the callback is selected once the concrete implementation is chosen, invoked at compile time, and its boolean result is passed to the runtime instance:

```flurry
comptime fn select(enabled: bool) -> comptime fn(bool) -> bool {
    if enabled { |value| not value } else { |value| value }
}
fn decide(comptime flag: bool) -> bool { flag }
trait Flags where enabled: bool {
    assoc callback: comptime fn(bool) -> bool = select(enabled);
    fn get() -> bool { decide(Self.as(Flags<enabled>).callback(true)) }
}
struct Holder where enabled: bool {}
impl Flags<enabled> for Holder<enabled> where enabled: bool {}
fn run() -> bool {
    not Holder<true>.as(Flags<true>).get()
        and Holder<false>.as(Flags<false>).get()
}
```

This staged associated-value freezing path supports captureless anonymous functions. Functions that capture an environment require full environment-graph transport; the compiler must never work around missing environment transport by discarding captures or eagerly executing the lambda body.

### Domain Evidence from Nominal Type Parameters

Value parameters of a nominal type may be forwarded directly to value parameters of a trait. Definition-site checking relies on each parameter's declared domain before matching implementations; it never infers that an unknown parameter has type `bool` merely because the target trait expects `bool`. Continuing with `Flags`, `select`, and `decide` from above:

```flurry
struct Switch where enabled: bool {
    pub fn get() -> bool {
        decide(Switch<enabled>.as(Flags<enabled>).callback(true))
    }
}
impl Flags<enabled> for Switch<enabled> where enabled: bool {}
```

Inside the generic definition of `Switch`, `enabled` does not yet hold a concrete boolean value, but its declaration identity and `bool` domain are already established. Upon instantiation, the associated initializer runs with the concrete argument. Two distinct parameters that happen to share the same domain are never equated on that basis alone, and value-domain evidence never substitutes for trait requirements or program specifications.

Trait bounds on nominal types also preserve the type-level guarantees promised by the trait, including guarantees inherited through supertraits. In the following example, `convert` can rely on `S == T` directly at the generic definition site without waiting for a concrete `bool` instantiation:

```flurry
trait Same where T, enabled: bool, requires Self == T {}
impl Same<T, enabled> for T where T, enabled: bool {}
struct Conversion where enabled: bool, T, S :- Same<T, enabled> {
    pub fn convert(value: S) -> T { value }
}
fn example() -> bool { Conversion<true, bool, bool>.convert(true) }
```

Removing the `S :- Same<T, enabled>` bound removes the justification for `S == T` inside `convert`, and instantiating `Conversion` with types that violate the guarantee is rejected. Formation conditions of a trait that constrain only its parameters (without involving `Self`) must still be established independently; the compiler must never bootstrap the well-formedness of a trait from assuming that the trait holds.

### Invoking Associated Compile-Time Callbacks with Captures

When all inputs to an associated compile-time callback invocation are determined at instantiation time and the call expression does not depend on runtime caller bindings, instantiation may execute both the associated initializer and the callback invocation within a **single compile-time invocation**, freezing only the final output value. The closure's captured environment stays live until the call returns, avoiding the need to freeze the closure itself as a standalone cross-stage value:

```flurry
typealias Callback = %{flag: bool} comptime fn() -> bool;
comptime fn make(flag: bool) -> Callback { || flag }
trait Flags where enabled: bool {
    assoc callback: Callback = make(enabled);
}
fn decide(comptime value: bool) -> bool { value }
struct Holder where enabled: bool {
    pub fn get() -> bool {
        decide(Holder<enabled>.as(Flags<enabled>).callback())
    }
}
impl Flags<enabled> for Holder<enabled> where enabled: bool {}
fn example() -> bool { Holder<true>.get() and not Holder<false>.get() }
```

Within that single invocation, nested closures and mutable captures retain their state, and all program preconditions and postconditions remain enforced. Two boundaries apply strictly:

- This single-invocation path does **not** grant general cross-stage transport for capturing closures; if a capturing closure escapes as a return value or standalone instance input, full environment transport is still required.
- Runtime callbacks never gain compile-time execution privileges through this mechanism.

Required arguments to the associated callback may establish local bindings and control flow before calling the callback. For instance, modifying the callback above to accept a boolean argument:

```flurry
typealias Callback = %{flag: bool} comptime fn(bool) -> bool;
comptime fn make(flag: bool) -> Callback { |value| flag and value }
comptime fn identity(value: bool) -> bool where requires value { value }

-- Inside Holder.get:
decide(do {
    let value = if enabled { identity(true) } else { false };
    Holder<enabled>.as(Flags<enabled>).callback(value)
})
```

While `enabled` remains symbolic, the entire argument expression is deferred until instantiation; local bindings, branches, and the callback call all evaluate together in one invocation, and `identity`'s `requires value` precondition is checked normally. Before an associated value finishes evaluating, the program verification layer knows only its declared type range—it never guesses concrete values by peeking inside the initializer, nor does it offload program-level conditions to PTC.
